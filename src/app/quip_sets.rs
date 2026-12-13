//! Hosted sets in the window (docs/QUIPCLIPPER.md "Hosted sets"; D-323 to D-331): the Sets
//! list in the QuipClipper window, Push, Pull, Upload and Unlink in a set's menu, the mark
//! on a linked set's row, the three prompts, and the notices for transfers.
//!
//! Every action is a `quip.sets.*` command (src/quip/sets.rs). The window asks only about
//! transfers it started itself: one the CLI starts against the running app gets its
//! error, never a prompt (D-314). The list is read off the ui thread (the one request,
//! `GET /api/sets` with its ETag) and then answered by `quip.sets.list {cached}`, which
//! asks the server nothing; it is read when the window opens, on Refresh and after a
//! transfer the window started, never on a timer, and nothing is ever downloaded by
//! itself (plan question 3). The states are worked out again after the library changes,
//! the clips of linked sets hashed off the ui thread first.

use super::*;
use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{Receiver, TryRecvError};

/// The states are worked out again after a library change at most this often.
const RESTATE: Duration = Duration::from_secs(2);
const ROW_H: f32 = 46.0;

/// A set's link as a prompt saw it: (server, hosted id), `None` for an unlinked set.
pub type Link = Option<(String, String)>;

/// The hosted sets the window knows of, and the prompts.
#[derive(Default)]
pub(super) struct HostedView {
    /// Per server: the last `quip.sets.list {cached}` answer.
    lists: HashMap<String, Value>,
    /// Per server: a list request under way.
    fetching: HashMap<String, Receiver<Result<(), String>>>,
    /// Servers to ask again once the request under way is in (a write happened meanwhile,
    /// so its answer may be from before it).
    again: HashSet<String>,
    /// Servers whose list came in, for their states to be worked out.
    pending: HashSet<String>,
    /// The clips of linked sets being hashed off the ui thread, for these servers, at
    /// this library revision; their states are worked out when it's done.
    warming: Option<(Receiver<()>, HashSet<String>, u64)>,
    /// When the states were last worked out, and at which library revision.
    restated: Option<(Instant, u64)>,
    /// Per server: why the list couldn't be read.
    errors: HashMap<String, String>,
    /// The QuipClipper window was open last frame (its opening reads the list).
    was_open: bool,
    /// The Sets tab shows, not the clips.
    pub sets_tab: bool,
    /// Transfers the window started: their job ids, and what follows each.
    mine: HashMap<u64, Mine>,
    /// The prompts waiting, the one on screen first: a new one waits its turn.
    pub prompts: VecDeque<SetsPrompt>,
    /// The prompt on screen has given Cancel the focus.
    focused: bool,
    /// Prompts answered so far: each prompt's buttons get ids of their own, so nothing
    /// carries over from the last one.
    answered: u64,
}

/// A transfer the window started.
struct Mine {
    follow: Follow,
    /// The command as it was run (a retry carries its flags).
    inv: Invocation,
    /// The server it went to, whose list is read again when it ends.
    server: Option<String>,
}

/// What the window does when one of its own transfers ends.
#[derive(Clone, Debug, PartialEq)]
pub enum Follow {
    /// A push or a pull: a conflict or local changes bring up their prompt.
    Plain { set: Uuid },
    /// Open from the Sets list (tiles that can't come in ask whether to take the rest).
    Open { id: String, server: String },
    /// Keep Both opened the server's copy: unlink this set once it's in.
    UnlinkAfter(Uuid),
}

/// A send that waits for the first-send prompt, with the link the set had when asked.
#[derive(Clone, Debug, PartialEq)]
pub enum Send {
    Push { set: Uuid, link: Link, overwrite: bool, partial: bool },
    Upload { set: Uuid, server: String, link: Link },
}

/// The prompts. Cancel has the keyboard focus in each (as in the connect prompt), so a
/// key meant for the board never answers one. Each keeps the link the set had when it was
/// asked: answered after the set was removed, unlinked or linked elsewhere, it does
/// nothing and says so.
#[derive(Clone, Debug, PartialEq)]
pub enum SetsPrompt {
    /// The server refused a push (409). `targets`: action targets into other sets that
    /// Take Theirs loses; `partial`: the push left out tiles without audio, and Keep Mine
    /// does too.
    Conflict { set: Uuid, name: String, theirs: Option<u64>, mine: u64, targets: usize, link: Link, partial: bool },
    /// A pull would replace changes made here (`partial`: it was taking what it could).
    PullOver { set: Uuid, name: String, targets: usize, link: Link, partial: bool },
    /// The first set sent to a server: where the audio goes.
    FirstSend { server: String, name: String, send: Send },
    /// Tiles that can't come along (code incomplete or missing_audio): go on without them?
    /// `retry` is the command that failed, with `partial` added.
    Partial { name: String, message: String, retry: Invocation, follow: Follow, link: Link },
}

/// A set's menu items for hosted sets, worked out before the menu draws.
#[derive(Clone, Debug, Default)]
pub(super) struct HostedMenu {
    /// The set's link: the server and how it stands (when the list was read).
    pub linked: Option<(String, Option<String>)>,
    /// The connected servers, for Upload.
    pub servers: Vec<String>,
    /// A transfer for it is running.
    pub busy: bool,
}

/// What a set's menu asks the window to do.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum HostedAct {
    Push(Uuid),
    Pull(Uuid),
    Upload(Uuid, String),
}

/// Whether a server's list is being read or worked out.
fn in_flight(h: &HostedView, server: &str) -> bool {
    h.fetching.contains_key(server) || h.pending.contains(server) || h.warming.as_ref().is_some_and(|(_, s, _)| s.contains(server))
}

/// Whether a server's list has never been read (nor is being, nor failed): the Sets tab
/// reads it once when it first shows that server.
pub(super) fn needs_read(h: &HostedView, server: &str) -> bool {
    !h.lists.contains_key(server) && !in_flight(h, server) && !h.errors.contains_key(server)
}

/// A command with `partial: true` added to its own flags (the retry of one that failed
/// with incomplete or missing_audio).
fn with_partial(inv: &Invocation) -> Invocation {
    let mut params = inv.params.clone();
    params["partial"] = json!(true);
    Invocation { id: inv.id, params }
}

/// How a state reads in the Sets list, the set menu and the mark's hover text.
pub fn state_words(state: &str) -> &'static str {
    match state {
        "not_opened" => "not opened",
        "in_step" => "in step",
        "local_changes" => "changes to push",
        "server_newer" => "newer on the server",
        "both_changed" => "both changed",
        "gone" => "gone from the server",
        _ => "not checked yet",
    }
}

/// Whether a state wants the user's attention (the mark is drawn in the accent colour).
pub fn needs_attention(state: &str) -> bool {
    matches!(state, "server_newer" | "both_changed" | "gone")
}

/// "4.2 MB", "820 KB".
pub fn size_words(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1} GB", b as f64 / (1u64 << 30) as f64),
        b if b >= 1 << 20 => format!("{:.1} MB", b as f64 / (1u64 << 20) as f64),
        b if b >= 1 << 10 => format!("{} KB", b >> 10),
        b => format!("{b} bytes"),
    }
}

/// Seconds since 1970 for an ISO time QuipClipper writes (`2026-12-11T18:32:04Z`, a
/// fraction or an offset after the seconds ignored as UTC).
pub fn unix_time(iso: &str) -> Option<i64> {
    let b = iso.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| iso.get(r)?.parse::<i64>().ok();
    let (y, m, d, h, mi, s) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from civil (Howard Hinnant's algorithm, public domain).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400 + h * 3600 + mi * 60 + s)
}

/// "5 minutes ago", "yesterday", "on 2026-12-01": when a hosted set changed, from `now`.
pub fn changed_words(iso: &str, now: i64) -> String {
    let Some(at) = unix_time(iso) else { return "at an unknown time".to_owned() };
    let ago = now - at;
    let plural = |n: i64, unit: &str| if n == 1 { format!("1 {unit} ago") } else { format!("{n} {unit}s ago") };
    match ago {
        a if a < 60 => "just now".to_owned(),
        a if a < 3600 => plural(a / 60, "minute"),
        a if a < 86_400 => plural(a / 3600, "hour"),
        a if a < 2 * 86_400 => "yesterday".to_owned(),
        a if a < 7 * 86_400 => format!("{} days ago", a / 86_400),
        _ => format!("on {}", iso.get(0..10).unwrap_or(iso)),
    }
}

fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// A core error as the window says it: the hints that name CLI flags and commands become
/// what to click (every code `quip.sets.*` returns).
pub fn gui_message(code: &str, message: &str) -> String {
    let before = |m: &str, at: &str| m.find(at).map_or(m, |i| &m[..i]).trim_end().to_owned();
    match code {
        "local_changes" => format!("{}: Pull asks what to do with them", before(message, "; pull with discard")),
        "conflict" => format!("{}: Push asks which to keep", before(message, ". Push with overwrite")),
        "gone" => format!("{}: Upload as New in the set's menu puts it back", before(message, "; upload")),
        "incomplete" | "missing_audio" => before(message, ". Give partial"),
        "locked" => format!("{}: unlock it first", before(message, ": unlock it first")),
        "not_linked" => format!("{}: Upload in its menu puts it on QuipClipper", before(message, "; open one")),
        "not_connected" => {
            let what = before(&before(&before(message, "; nothing"), ". Connect"), ", or:");
            format!("{what}: connect {} in Settings ▸ QuipClipper", if message.starts_with("No ") { "one" } else { "it" })
        }
        "busy" => message.to_owned(),
        _ => message.replace(" (quip.sets.list shows it)", " (the Sets list shows it)").replace("; quip.sets.status shows where the set stands", ""),
    }
}

/// "revision 4" out of a conflict's message, which names the server's revision first.
fn theirs_from(message: &str) -> Option<u64> {
    let at = message.find("(revision ")? + "(revision ".len();
    message[at..].chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()
}

/// The set's menu items for its QuipClipper link: Push, Pull and Unlink for a linked set
/// (Upload as New once the server has lost it), Upload for one that isn't.
pub(super) fn menu_items(ui: &mut Ui, set: Uuid, locked: bool, m: &HostedMenu, actions: &mut Vec<Action>) {
    if m.linked.is_none() && m.servers.is_empty() {
        return;
    }
    ui.separator();
    let busy_why = "It's being sent or downloaded";
    match &m.linked {
        Some((server, state)) => {
            let host = crate::quip::host_of(server);
            let state = state.as_deref();
            if state == Some("gone") {
                let up = ui.add_enabled(!m.busy, egui::Button::new("Upload as New to QuipClipper"));
                let tip = format!("QuipClipper at {host} no longer has this set: send it as a new hosted set and link it to that");
                if theme::hint_or(up, tip, busy_why).clicked() {
                    actions.push(Action::Hosted(HostedAct::Upload(set, server.clone())));
                }
            } else {
                let push = ui.add_enabled(!m.busy, egui::Button::new("Push to QuipClipper"));
                let tip = format!("Send this set to QuipClipper at {host} as its new revision. If it changed there since your last pull or push, nothing is sent and you're asked which to keep");
                if theme::hint_or(push, tip, busy_why).clicked() {
                    actions.push(Action::Hosted(HostedAct::Push(set)));
                }
            }
            let pull = ui.add_enabled(!m.busy && !locked && state != Some("gone"), egui::Button::new("Pull from QuipClipper"));
            let why = if m.busy { busy_why } else if locked { tips::LOCKED_WHY } else { "QuipClipper no longer has this set" };
            let tip = "Take QuipClipper's copy into this set, in place (one undo step). If you changed the set since your last pull or push, you're asked first";
            if theme::hint_or(pull, tip, why).clicked() {
                actions.push(Action::Hosted(HostedAct::Pull(set)));
            }
            let unlink = ui.add_enabled(!m.busy, egui::Button::new("Unlink from QuipClipper"));
            if theme::hint_or(unlink, format!("Forget that this set came from QuipClipper at {host}; nothing is deleted here or there, and Undo doesn't link it again"), busy_why).clicked() {
                actions.push(inv!("quip.sets.unlink", {"set": set}).into());
            }
        }
        None if m.servers.len() == 1 => {
            let host = crate::quip::host_of(&m.servers[0]);
            let up = ui.add_enabled(!m.busy, egui::Button::new("Upload to QuipClipper"));
            if theme::hint_or(up, format!("Send this set to QuipClipper at {host} as a new hosted set, linked to this one so you can push and pull it"), busy_why).clicked() {
                actions.push(Action::Hosted(HostedAct::Upload(set, m.servers[0].clone())));
            }
        }
        None => {
            let menu = ui.add_enabled_ui(!m.busy, |ui| {
                ui.menu_button("Upload to QuipClipper", |ui| {
                    for s in &m.servers {
                        let item = theme::name(ui.button(crate::quip::host_of(s)), &format!("Upload to QuipClipper at {}", crate::quip::host_of(s)));
                        if theme::hint(item, format!("Send this set to {s} as a new hosted set, linked to this one")).clicked() {
                            actions.push(Action::Hosted(HostedAct::Upload(set, s.clone())));
                            ui.close();
                        }
                    }
                })
            });
            theme::hint_or(menu.inner.response, "Send this set to a connected QuipClipper as a new hosted set, linked to this one", busy_why);
        }
    }
}

/// A chain link: a set linked to a hosted copy, beside its lock and window marks.
pub fn paint_link_mark(p: &egui::Painter, c: Pos2, size: f32, color: Color32) {
    let s = size;
    let stroke = Stroke::new((s * 0.11).max(1.3), color);
    let r = s * 0.2;
    let left = Rect::from_center_size(c + vec2(-s * 0.17, s * 0.08), vec2(s * 0.55, s * 0.36));
    let right = Rect::from_center_size(c + vec2(s * 0.17, -s * 0.08), vec2(s * 0.55, s * 0.36));
    p.rect_stroke(left, r, stroke, StrokeKind::Middle);
    p.rect_stroke(right, r, stroke, StrokeKind::Middle);
}

impl StingerApp {
    /// The link of the set with this id, as its row's mark and hover text say it: the
    /// server's host, the state (when known) and the hover text.
    pub(super) fn link_text(&self, set: &crate::model::SoundSet) -> Option<(String, bool)> {
        let h = set.hosted.as_ref()?;
        let host = crate::quip::host_of(&h.server);
        let state = self.hosted_state(set.id, &h.server);
        let how = match state.as_deref() {
            Some(s) => format!(": {}", state_words(s)),
            None => " (the QuipClipper window's Sets list says how it stands)".to_owned(),
        };
        let attention = state.as_deref().is_some_and(needs_attention);
        Some((format!("Linked to QuipClipper at {host}, revision {}{how}. Push, Pull and Unlink are in its menu", h.revision), attention))
    }

    /// How a linked set stands, from the list last read from its server.
    fn hosted_state(&self, set: Uuid, server: &str) -> Option<String> {
        let v = self.hosted.lists.get(server)?;
        let mine = |l: &Value| l["set"].as_str() == Some(set.to_string().as_str());
        let row = v["sets"].as_array()?.iter().find(|s| mine(&s["local"])).or_else(|| v["gone"].as_array()?.iter().find(|s| mine(s)))?;
        row["state"].as_str().map(str::to_owned)
    }

    /// The set menu's hosted items for one set (built only while its menu is open: it
    /// reads the servers file).
    pub(super) fn hosted_menu(&self, set: &crate::model::SoundSet) -> HostedMenu {
        let busy = self.ctl.quip_sets.json()["running"].as_array().is_some_and(|r| r.iter().any(|j| j["set"].as_str() == Some(set.id.to_string().as_str())));
        let servers = crate::quip::list(&self.ctl.store.data_dir).map(|l| l.into_iter().map(|(s, _)| s).collect()).unwrap_or_default();
        let linked = set.hosted.as_ref().map(|h| (h.server.clone(), self.hosted_state(set.id, &h.server)));
        HostedMenu { linked, servers, busy }
    }

    /// When the states were last worked out, and at which library revision.
    #[cfg(test)]
    pub(super) fn restated(&self) -> Option<(Instant, u64)> {
        self.hosted.restated
    }

    /// The link of the set with this id now: `None` when there's no such set.
    fn link_now(&self, set: Uuid) -> Option<Link> {
        self.ctl.store.library.sets.iter().find(|s| s.id == set).map(|s| s.hosted.as_ref().map(|h| (h.server.clone(), h.id.clone())))
    }

    /// Every frame: read the list when the window opens, take lists and transfers that
    /// have finished, and show a prompt.
    pub(super) fn hosted_frame(&mut self, ctx: &egui::Context) {
        let open = self.ctl.show_quip;
        if open && !self.hosted.was_open {
            if let Some(s) = self.quip_browser_server() {
                self.read_sets(&s, ctx, false);
            }
        }
        self.hosted.was_open = open;
        self.take_lists(ctx);
        self.take_finished(ctx);
        if self.ctl.quip_sets.busy() > 0 {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        self.sets_prompt_window(ctx);
    }

    /// Ask a server for its list off the ui thread: one `GET /api/sets` with its ETag.
    /// With one under way already, `again` asks once more when it's in (after a write,
    /// whose change the answer under way may not have).
    pub(super) fn read_sets(&mut self, server: &str, ctx: &egui::Context, again: bool) {
        if self.hosted.fetching.contains_key(server) {
            if again {
                self.hosted.again.insert(server.to_owned());
            }
            return;
        }
        let Ok(Some(token)) = crate::quip::token_for(&self.ctl.store.data_dir, server) else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let (s, wake) = (server.to_owned(), ctx.clone());
        let spawned = std::thread::Builder::new().name("quip-sets-list".into()).spawn(move || {
            tx.send(crate::quip::sets::list(&s, &token).map(|_| ())).ok();
            wake.request_repaint();
        });
        match spawned {
            Ok(_) => {
                self.hosted.fetching.insert(server.to_owned(), rx);
            }
            Err(e) => {
                self.hosted.errors.insert(server.to_owned(), format!("Couldn't ask QuipClipper: {e}"));
            }
        }
    }

    /// Lists that arrived, and the states worked out again: for a list that came in, and
    /// after the library changed (at most every [`RESTATE`]). The clips of the linked sets
    /// are hashed off the ui thread first, so working the states out here only reads
    /// hashes already known.
    fn take_lists(&mut self, ctx: &egui::Context) {
        let mut done = Vec::new();
        self.hosted.fetching.retain(|s, rx| match rx.try_recv() {
            Ok(r) => {
                done.push((s.clone(), r));
                false
            }
            Err(TryRecvError::Empty) => true,
            Err(TryRecvError::Disconnected) => {
                done.push((s.clone(), Err("the request stopped without an answer".into())));
                false
            }
        });
        for (server, r) in done {
            match r {
                Ok(()) => {
                    self.hosted.errors.remove(&server);
                    self.hosted.pending.insert(server.clone());
                }
                Err(e) => {
                    self.hosted.errors.insert(server.clone(), crate::quip::sentence_case(&e));
                }
            }
            if self.hosted.again.remove(&server) {
                self.read_sets(&server, ctx, false);
            }
        }
        if let Some((rx, _, _)) = &self.hosted.warming {
            if !matches!(rx.try_recv(), Err(TryRecvError::Empty)) {
                if let Some((_, servers, revision)) = self.hosted.warming.take() {
                    for s in &servers {
                        self.restate(s);
                    }
                    self.hosted.restated = Some((Instant::now(), revision));
                }
            }
        }
        if self.hosted.warming.is_some() {
            return;
        }
        let revision = self.ctl.store.revision;
        match self.hosted.restated {
            Some((_, r)) if r == revision => {}
            Some((at, _)) if at.elapsed() < RESTATE => ctx.request_repaint_after(RESTATE - at.elapsed()),
            _ => {
                let listed: Vec<String> = self.hosted.lists.keys().cloned().collect();
                self.hosted.pending.extend(listed);
            }
        }
        if self.hosted.pending.is_empty() {
            return;
        }
        let servers = std::mem::take(&mut self.hosted.pending);
        let store = &self.ctl.store;
        let paths: Vec<std::path::PathBuf> = store
            .library
            .sets
            .iter()
            .filter(|x| x.hosted.as_ref().is_some_and(|h| servers.contains(&h.server)))
            .flat_map(|x| &x.tiles)
            .flat_map(|t| t.file.iter().chain(&t.image))
            .map(|f| store.media_dir.join(f))
            .collect();
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = ctx.clone();
        let spawned = std::thread::Builder::new().name("quip-sets-hash".into()).spawn(move || {
            for p in paths {
                crate::quip::sets::file_hash(&p).ok();
            }
            tx.send(()).ok();
            wake.request_repaint();
        });
        if spawned.is_err() {
            // No thread: work them out here.
            for s in &servers {
                self.restate(s);
            }
            self.hosted.restated = Some((Instant::now(), revision));
            return;
        }
        self.hosted.warming = Some((rx, servers, revision));
    }

    /// Work out the states from the list last read (`quip.sets.list {cached}`).
    fn restate(&mut self, server: &str) {
        match self.ctl.execute("quip.sets.list", json!({"server": server, "cached": true})) {
            Ok(v) => {
                self.hosted.lists.insert(server.to_owned(), v);
            }
            Err(e) => {
                // Forgotten after a write, or the server was disconnected.
                self.hosted.lists.remove(server);
                if e.code != "not_read" {
                    self.hosted.errors.insert(server.to_owned(), gui_message(e.code, &e.message));
                }
            }
        }
    }

    /// The window's own transfers that ended: a prompt for a conflict, local changes or
    /// tiles that can't come along, the follow-up for Keep Both, notices in the window's
    /// words, and the list read again.
    fn take_finished(&mut self, ctx: &egui::Context) {
        if self.hosted.mine.is_empty() {
            return;
        }
        let jobs = self.ctl.quip_sets.json();
        let finished: Vec<Value> = jobs["finished"].as_array().cloned().unwrap_or_default();
        let mut servers = Vec::new();
        for f in finished {
            let Some(job) = f["job"].as_u64() else { continue };
            let Some(mine) = self.hosted.mine.remove(&job) else { continue };
            if let Some(s) = mine.server.clone().or_else(|| f["result"]["server"].as_str().map(str::to_owned)) {
                servers.push(s);
            }
            if f["ok"].as_bool() == Some(true) {
                if let Follow::UnlinkAfter(set) = mine.follow {
                    // Still linked to the hosted set whose copy just came in.
                    let opened = (f["result"]["server"].as_str().unwrap_or_default().to_owned(), f["result"]["id"].as_str().unwrap_or_default().to_owned());
                    if self.link_now(set) == Some(Some(opened)) {
                        self.run(inv!("quip.sets.unlink", {"set": set}));
                    }
                }
                continue;
            }
            let code = f["error"]["code"].as_str().unwrap_or("failed").to_owned();
            let message = f["error"]["message"].as_str().unwrap_or_default().to_owned();
            self.answer_error(&mine.inv, &mine.follow, &code, &message);
        }
        for s in servers {
            self.read_sets(&s, ctx, true);
        }
    }

    /// Put a prompt up, after any already waiting; the error's notice gives way to it.
    fn ask(&mut self, p: SetsPrompt) {
        self.ctl.notice = None;
        self.hosted.prompts.push_back(p);
    }

    /// A transfer's error, for a set the window asked about: a prompt where one decides
    /// it, otherwise the notice in the window's words.
    fn answer_error(&mut self, inv: &Invocation, follow: &Follow, code: &str, message: &str) {
        let op = inv.id.rsplit('.').next().unwrap_or("");
        let partial = inv.params["partial"].as_bool().unwrap_or(false);
        let set = match follow {
            Follow::Plain { set } | Follow::UnlinkAfter(set) => Some(*set),
            Follow::Open { .. } => None,
        };
        let found = set.and_then(|set| {
            let si = self.ctl.store.library.set_index(set)?;
            let s = &self.ctl.store.library.sets[si];
            Some((set, si, s.name.clone(), s.hosted.as_ref().map(|h| (h.server.clone(), h.id.clone(), h.revision))))
        });
        let link = |h: &Option<(String, String, u64)>| h.as_ref().map(|(s, i, _)| (s.clone(), i.clone()));
        match (code, found, follow) {
            ("conflict", Some((set, si, name, h)), Follow::Plain { .. }) => {
                let targets = crate::quip::sets::targets_elsewhere(&self.ctl, si);
                let mine = h.as_ref().map_or(0, |h| h.2);
                self.ask(SetsPrompt::Conflict { set, name, theirs: theirs_from(message), mine, targets, link: link(&h), partial });
            }
            ("local_changes", Some((set, si, name, h)), Follow::Plain { .. }) => {
                let targets = crate::quip::sets::targets_elsewhere(&self.ctl, si);
                self.ask(SetsPrompt::PullOver { set, name, targets, link: link(&h), partial });
            }
            ("incomplete" | "missing_audio", Some((_, _, name, h)), _) if op != "upload" => {
                self.ask(SetsPrompt::Partial { name, message: gui_message(code, message), retry: with_partial(inv), follow: follow.clone(), link: link(&h) });
            }
            ("incomplete", None, Follow::Open { id, server }) => {
                let listed = self.hosted.lists.get(server).and_then(|v| v["sets"].as_array()?.iter().find(|s| s["id"] == id.as_str())?["name"].as_str().map(str::to_owned));
                let name = listed.unwrap_or_else(|| id.clone());
                self.ask(SetsPrompt::Partial { name, message: gui_message(code, message), retry: with_partial(inv), follow: follow.clone(), link: None });
            }
            // Nothing here to upload: the list (read again now) shows what it has.
            ("gone", None, Follow::Open { .. }) => self.ctl.notify_error(format!("{}: Refresh shows what it has now", crate::quip::sentence_case(message))),
            _ => self.ctl.notify_error(gui_message(code, message)),
        }
    }

    /// Whether the set a prompt was about still has the link it had then; if not, nothing
    /// is done and the notice says why.
    fn still_linked(&mut self, set: Uuid, name: &str, link: &Link) -> bool {
        let what = match self.link_now(set) {
            Some(now) if now == *link => return true,
            None => "removed",
            Some(None) => "unlinked",
            Some(Some(_)) if link.is_none() => "linked to QuipClipper",
            Some(Some(_)) => "linked to another hosted set",
        };
        self.ctl.notify_error(format!("“{name}” was {what} meanwhile, so nothing was done"));
        false
    }

    /// Run a transfer command and keep its job, so its end is followed up; an error at
    /// once is answered as one at the end would be.
    fn run_transfer(&mut self, inv: Invocation, follow: Follow) {
        let set_server = match &follow {
            Follow::Plain { set } | Follow::UnlinkAfter(set) => self.link_now(*set).flatten().map(|(s, _)| s),
            Follow::Open { server, .. } => Some(server.clone()),
        };
        let server = inv.params["server"].as_str().map(str::to_owned).or(set_server);
        match self.ctl.execute(inv.id, inv.params.clone()) {
            Ok(v) => {
                if let Some(job) = v["job"].as_u64() {
                    self.hosted.mine.insert(job, Mine { follow, inv, server });
                }
            }
            Err(e) => self.answer_error(&inv, &follow, e.code, &e.message),
        }
    }

    /// A set menu's Push, Pull or Upload: the first send to a server asks first.
    pub(super) fn hosted_act(&mut self, act: HostedAct) {
        match act {
            HostedAct::Pull(set) => self.run_transfer(inv!("quip.sets.pull", {"set": set}), Follow::Plain { set }),
            HostedAct::Push(set) => {
                let link = self.link_now(set).flatten();
                self.send(Send::Push { set, link, overwrite: false, partial: false }, false);
            }
            HostedAct::Upload(set, server) => {
                let link = self.link_now(set).flatten();
                self.send(Send::Upload { set, server, link }, false);
            }
        }
    }

    /// Push or upload, unless this server hasn't been sent a set before: then ask.
    fn send(&mut self, send: Send, confirmed: bool) {
        let (set, server) = match &send {
            Send::Push { set, link: Some((server, _)), .. } | Send::Upload { set, server, .. } => (*set, server.clone()),
            Send::Push { .. } => return,
        };
        let Some(name) = self.ctl.store.library.sets.iter().find(|s| s.id == set).map(|s| s.name.clone()) else { return };
        if !confirmed && !crate::quip::sets_confirmed(&self.ctl.store.data_dir, &server).unwrap_or(false) {
            self.ask(SetsPrompt::FirstSend { server, name, send });
            return;
        }
        let inv = match send {
            Send::Push { set, overwrite, partial, .. } => inv!("quip.sets.push", {"set": set, "overwrite": overwrite, "partial": partial, "confirmed": confirmed}),
            Send::Upload { set, server, .. } => inv!("quip.sets.upload", {"set": set, "server": server, "confirmed": confirmed}),
        };
        self.run_transfer(inv, Follow::Plain { set });
    }

    /// Keep Both: open the server's copy as a second local set, and unlink this one once
    /// it's in.
    fn keep_both(&mut self, set: Uuid) {
        let Some(h) = self.ctl.store.library.sets.iter().find(|s| s.id == set).and_then(|s| s.hosted.clone()) else { return };
        self.run_transfer(inv!("quip.sets.open", {"id": h.id, "server": h.server, "again": true}), Follow::UnlinkAfter(set));
    }

    /// The server the QuipClipper window shows (the first connected one until it has
    /// chosen).
    fn quip_browser_server(&self) -> Option<String> {
        self.quip_browser.server().or_else(|| crate::quip::list(&self.ctl.store.data_dir).ok()?.into_iter().next().map(|(s, _)| s))
    }

    /// The prompt on screen, while one waits.
    fn sets_prompt_window(&mut self, ctx: &egui::Context) {
        let Some(p) = self.hosted.prompts.front().cloned() else { return };
        let t = Tokens::get(ctx);
        let (title, choices): (String, Vec<(&str, String)>) = match &p {
            SetsPrompt::Conflict { name, .. } => (
                format!("“{name}” changed on QuipClipper"),
                vec![
                    ("Keep Mine", "Send your set over QuipClipper's copy (theirs is replaced)".to_owned()),
                    ("Take Theirs", "Pull QuipClipper's copy into this set; your changes are replaced (one undo step)".to_owned()),
                    ("Keep Both", "Open QuipClipper's copy as a second set; yours stays as it is, unlinked".to_owned()),
                ],
            ),
            SetsPrompt::PullOver { name, .. } => (
                format!("Pull over your changes to “{name}”?"),
                vec![
                    ("Pull and Discard Mine", "Replace this set with QuipClipper's copy; Undo brings yours back".to_owned()),
                    ("Keep Both", "Open QuipClipper's copy as a second set; yours stays as it is, unlinked".to_owned()),
                ],
            ),
            SetsPrompt::FirstSend { server, send, .. } => {
                let verb = if matches!(send, Send::Push { .. }) { "Push" } else { "Upload" };
                (format!("Send sets to QuipClipper at {}?", crate::quip::host_of(server)), vec![(verb, format!("Send the set and its audio to {server}; you aren't asked again for this server"))])
            }
            SetsPrompt::Partial { retry, .. } => {
                let (verb, tip) = if retry.id == "quip.sets.push" { ("Push Without Them", "Send the set without those tiles; the server's copy won't have them") } else { ("Take the Rest", "Bring in the tiles that can be read; the set won't read as in step") };
                ("Some tiles can't come along".to_owned(), vec![(verb, tip.to_owned())])
            }
        };
        let lost = |targets: usize| {
            let what = if targets == 1 { "1 action target in another set".to_owned() } else { format!("{targets} action targets in other sets") };
            format!("Its tiles' {what} will be lost: QuipClipper's copy doesn't keep them.")
        };
        let mut answer: Option<Option<usize>> = None;
        let take_focus = !self.hosted.focused;
        let modal = egui::Modal::new(egui::Id::unique(("quip-sets-prompt", self.hosted.answered))).show(ctx, |ui| {
            ui.set_max_width(420.0);
            theme::name_dialog(ui, &title);
            ui.label(RichText::new(&title).font(theme::bold(16.0)).color(t.text));
            ui.add_space(6.0);
            match &p {
                SetsPrompt::Conflict { name, theirs, mine, targets, .. } => {
                    let theirs = theirs.map_or_else(|| "a newer revision".to_owned(), |r| format!("revision {r}"));
                    ui.add(egui::Label::new(format!("QuipClipper's copy of “{name}” changed ({theirs}; yours is from revision {mine}), so nothing was sent.")).wrap());
                    ui.add(egui::Label::new(RichText::new("Which do you want to keep?").color(t.text_dim)).wrap());
                    if *targets > 0 {
                        ui.add(egui::Label::new(RichText::new(format!("Take Theirs: {}", lost(*targets))).color(t.error)).wrap());
                    }
                }
                SetsPrompt::PullOver { name, targets, .. } => {
                    ui.add(egui::Label::new(format!("“{name}” has changes since it was last pulled or pushed. Pulling replaces them with QuipClipper's copy.")).wrap());
                    if *targets > 0 {
                        ui.add(egui::Label::new(RichText::new(lost(*targets)).color(t.error)).wrap());
                    }
                }
                SetsPrompt::FirstSend { server, name, .. } => {
                    let place = crate::quip::Whereabouts::of(server);
                    ui.add(egui::Label::new(format!("“{name}” and all its audio will be sent to QuipClipper at {}, which keeps a copy that anyone with access to it can open.", crate::quip::host_of(server))).wrap());
                    ui.label(RichText::new(format!("{} · {server}", place.describe())).small().color(t.text_dim));
                    if crate::quip::unencrypted_on_internet(server) {
                        ui.label(RichText::new("Not encrypted (http) and on the internet: anyone on the way can see what's sent.").small().color(t.error));
                    }
                    ui.add(egui::Label::new(RichText::new("You're asked this once for each server.").small().color(t.text_dim)).wrap());
                }
                SetsPrompt::Partial { message, .. } => {
                    ui.add(egui::Label::new(message.as_str()).wrap());
                }
            }
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                let cancel = theme::hint_keys(ui.button("Cancel"), "Do nothing; the set stays as it is", "Esc");
                // Cancel takes the focus as each prompt comes up: a key meant for the
                // board, or the last prompt's button, mustn't answer this one.
                if take_focus || ui.memory(|m| m.focused().is_none()) {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    answer = Some(None);
                }
                for (i, (label, tip)) in choices.iter().enumerate() {
                    if theme::hint(ui.button(*label), tip).clicked() {
                        answer = Some(Some(i));
                    }
                }
            });
        });
        self.hosted.focused = true;
        if answer.is_none() && modal.should_close() {
            answer = Some(None);
        }
        let Some(choice) = answer else { return };
        self.hosted.prompts.pop_front();
        self.hosted.focused = false;
        self.hosted.answered += 1;
        ctx.memory_mut(|m| m.surrender_focus(m.focused().unwrap_or(egui::Id::NULL)));
        let Some(i) = choice else { return };
        match p {
            SetsPrompt::Conflict { set, name, link, partial, .. } => {
                if !self.still_linked(set, &name, &link) {
                    return;
                }
                match i {
                    0 => self.send(Send::Push { set, link, overwrite: true, partial }, false),
                    1 => self.run_transfer(inv!("quip.sets.pull", {"set": set, "discard": true}), Follow::Plain { set }),
                    _ => self.keep_both(set),
                }
            }
            SetsPrompt::PullOver { set, name, link, partial, .. } => {
                if !self.still_linked(set, &name, &link) {
                    return;
                }
                match i {
                    0 => self.run_transfer(inv!("quip.sets.pull", {"set": set, "discard": true, "partial": partial}), Follow::Plain { set }),
                    _ => self.keep_both(set),
                }
            }
            SetsPrompt::FirstSend { name, send, .. } => {
                let (set, link) = match &send {
                    Send::Push { set, link, .. } | Send::Upload { set, link, .. } => (*set, link.clone()),
                };
                if self.still_linked(set, &name, &link) {
                    self.send(send, true);
                }
            }
            SetsPrompt::Partial { name, retry, follow, link, .. } => {
                if let Follow::Plain { set } | Follow::UnlinkAfter(set) = follow {
                    if !self.still_linked(set, &name, &link) {
                        return;
                    }
                }
                self.run_transfer(retry, follow);
            }
        }
    }

    /// The Sets tab of the QuipClipper window: the server's hosted sets, how each stands
    /// against its local copy, and Open (or Show, for one opened already).
    pub(super) fn quip_sets_tab(&mut self, ui: &mut Ui, server: &str, actions: &mut Vec<Action>) {
        let t = Tokens::get(ui.ctx());
        let reading = in_flight(&self.hosted, server);
        let listed = self.hosted.lists.get(server).cloned();
        let error = self.hosted.errors.get(server).cloned();
        let sets: Vec<Value> = listed.as_ref().and_then(|v| v["sets"].as_array().cloned()).unwrap_or_default();
        let gone: Vec<Value> = listed.as_ref().and_then(|v| v["gone"].as_array().cloned()).unwrap_or_default();
        let status = match (&listed, reading) {
            (None, true) => "Asking QuipClipper…".to_owned(),
            (None, false) if error.is_some() => String::new(),
            (None, false) => "Not asked yet: Refresh asks".to_owned(),
            (Some(_), _) if sets.is_empty() && gone.is_empty() => "No hosted sets yet: Upload in a set's menu puts one here".to_owned(),
            (Some(_), _) => format!("{} hosted set{}", sets.len(), if sets.len() == 1 { "" } else { "s" }),
        };
        ui.horizontal(|ui| {
            if reading {
                ui.spinner();
            }
            ui.label(RichText::new(&status).small().color(t.text_dim));
            if let Some(what) = self.ctl.quip_sets.summary() {
                ui.label(RichText::new(format!("· {what}")).small().color(t.text_dim));
            }
        });
        if let Some(e) = &error {
            ui.add(egui::Label::new(RichText::new(e).small().color(t.error)).wrap());
        }
        let now = now_unix();
        let running = self.ctl.quip_sets.json();
        let busy_for = |set: &str| running["running"].as_array().is_some_and(|r| r.iter().any(|j| j["set"].as_str() == Some(set)));
        let opening = |id: &str| running["running"].as_array().is_some_and(|r| r.iter().any(|j| j["op"] == "open" && j["name"].as_str() == Some(id)));
        let mut open: Option<(String, bool)> = None;
        egui::ScrollArea::vertical().auto_shrink(false).id_salt("quip-sets-rows").show(ui, |ui| {
            ui.ctx().accesskit_node_builder(ui.unique_id(), |n| {
                n.set_role(AxRole::List);
                n.set_label("Hosted sets");
            });
            ui.spacing_mut().item_spacing.y = 2.0;
            for s in sets.iter().chain(gone.iter()) {
                let is_gone = s["state"] == "gone";
                let id = s["id"].as_str().unwrap_or_default().to_owned();
                let local = if is_gone { Some(s) } else { s.get("local").filter(|l| !l.is_null()) };
                let local_set: Option<Uuid> = local.and_then(|l| l["set"].as_str()?.parse().ok());
                let name = if is_gone { s["name"].as_str() } else { s["name"].as_str().filter(|n| !n.is_empty()) }.unwrap_or("Untitled").to_owned();
                let state = s["state"].as_str().unwrap_or("").to_owned();
                let mut sub = Vec::new();
                if !is_gone {
                    let tiles = s["tiles"].as_u64().unwrap_or(0);
                    sub.push(format!("{tiles} tile{}", if tiles == 1 { "" } else { "s" }));
                    sub.push(size_words(s["bytes"].as_u64().unwrap_or(0)));
                    sub.push(format!("changed {}", changed_words(s["updated"].as_str().unwrap_or(""), now)));
                }
                if let Some(l) = local {
                    let local_name = l["name"].as_str().unwrap_or_default();
                    if local_name != name {
                        sub.push(format!("here as “{local_name}”"));
                    }
                }
                let busy = local_set.is_some_and(|u| busy_for(&u.to_string())) || opening(&id);
                let state_text = if busy { "transferring…".to_owned() } else { state_words(&state).to_owned() };

                let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
                let resp = ui.interact(rect, egui::Id::unique(("quip-set-row", id.as_str(), local_set)), Sense::click());
                let label = format!("{name}, {}, {state_text}", if sub.is_empty() { "kept here only".to_owned() } else { sub.join(", ") });
                let resp = theme::role(resp, AxRole::ListItem, label, None);
                let tip = match (&local_set, is_gone) {
                    (_, true) => format!("{name}\nQuipClipper no longer has this set. Its menu (right-click) has Upload as New and Unlink"),
                    (Some(_), _) => format!("{name}: {}\nOpened here. Right-click for Pull, Push and Unlink", state_words(&state)),
                    (None, _) => format!("{name}\nNot opened here yet: Open downloads it as a new set, linked to this one"),
                };
                let resp = theme::hint(resp, tip);
                if let Some(set) = local_set {
                    // Worked out only while the menu is open.
                    resp.context_menu(|ui| {
                        if let Some(x) = self.ctl.store.library.sets.iter().find(|x| x.id == set) {
                            menu_items(ui, set, x.locked, &self.hosted_menu(x), actions);
                        }
                    });
                }
                if resp.double_clicked() {
                    open = Some((id.clone(), local_set.is_some()));
                }

                if ui.is_rect_visible(rect) && resp.hovered() {
                    ui.painter().rect_filled(rect, 4.0, t.panel2);
                }
                // Open or Show, on the row's right.
                let buttons = Rect::from_min_max(pos2(rect.right() - 90.0, rect.top()), rect.right_bottom());
                let mut text_right = buttons.left() - 6.0;
                ui.scope_builder(egui::UiBuilder::new().max_rect(buttons).layout(egui::Layout::right_to_left(Align::Center)), |ui| {
                    let (word, tip) = if local_set.is_some() { ("Show", "Show the set opened from it") } else { ("Open", "Download it as a new set, linked to this hosted set") };
                    let b = ui.add_enabled(!busy || local_set.is_some(), egui::Button::new(word));
                    let b = theme::name(b, &format!("{word} {name}"));
                    if theme::hint_or(b, tip, "It's being opened").clicked() {
                        open = Some((id.clone(), local_set.is_some()));
                    }
                    text_right = ui.min_rect().left() - 8.0;
                });
                if ui.is_rect_visible(rect) {
                    let p = ui.painter();
                    // The state, right-aligned before the button.
                    let color = if busy { t.text_dim } else if needs_attention(&state) { t.accent } else if state == "local_changes" { t.text } else { t.text_dim };
                    let g = p.layout_no_wrap(state_text.clone(), theme::semibold(11.0), color);
                    let chip = Rect::from_min_size(pos2(text_right - g.size().x - 10.0, rect.center().y - 9.0), vec2(g.size().x + 10.0, 18.0));
                    p.rect_stroke(chip, 9.0, Stroke::new(1.0_f32, color), StrokeKind::Inside);
                    p.galley(chip.center() - g.size() / 2.0, g, color);
                    let left = rect.left() + 10.0;
                    let width = (chip.left() - 8.0 - left).max(20.0);
                    let sub_text = if sub.is_empty() { "Kept here; QuipClipper no longer has it".to_owned() } else { sub.join(" · ") };
                    for (text, font, color, y) in [(name.clone(), theme::semibold(14.0), t.text, 13.0), (sub_text, theme::regular(12.0), t.text_dim, 32.0)] {
                        let mut job = egui::text::LayoutJob::simple_singleline(text, font, color);
                        job.wrap = egui::text::TextWrapping::truncate_at_width(width);
                        let g = p.layout_job(job);
                        p.galley(pos2(left, rect.top() + y - g.size().y / 2.0), g, color);
                    }
                }
            }
        });
        if let Some((id, opened)) = open {
            if opened {
                // Opened already: the command selects the local copy.
                actions.push(inv!("quip.sets.open", {"id": id, "server": server}).into());
            } else {
                self.run_transfer(inv!("quip.sets.open", {"id": id, "server": server}), Follow::Open { id: id.clone(), server: server.to_owned() });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_sizes_and_states_read_as_words() {
        let at = unix_time("2026-12-11T18:32:04Z").unwrap();
        assert_eq!(at, 1_797_013_924);
        assert_eq!(unix_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_time("2026-12-11T18:32:04.123+00:00"), Some(at));
        assert_eq!(unix_time("yesterday"), None);
        assert_eq!(changed_words("2026-12-11T18:32:04Z", at + 30), "just now");
        assert_eq!(changed_words("2026-12-11T18:32:04Z", at + 60), "1 minute ago");
        assert_eq!(changed_words("2026-12-11T18:32:04Z", at + 7200), "2 hours ago");
        assert_eq!(changed_words("2026-12-11T18:32:04Z", at + 90_000), "yesterday");
        assert_eq!(changed_words("2026-12-11T18:32:04Z", at + 4 * 86_400), "4 days ago");
        assert_eq!(changed_words("2026-12-11T18:32:04Z", at + 30 * 86_400), "on 2026-12-11");
        assert_eq!(changed_words("", at), "at an unknown time");
        assert_eq!((size_words(512), size_words(4096), size_words(4_404_019), size_words(3 << 30)), ("512 bytes".into(), "4 KB".into(), "4.2 MB".into(), "3.0 GB".into()));
        for s in ["not_opened", "in_step", "local_changes", "server_newer", "both_changed", "gone"] {
            assert_ne!(state_words(s), "not checked yet", "{s}");
        }
        assert!(needs_attention("server_newer") && needs_attention("gone") && !needs_attention("in_step") && !needs_attention("local_changes"));
    }

    #[test]
    fn core_errors_read_as_what_to_click() {
        let cases = [
            ("local_changes", "“Bridge” has changes since it was last pulled or pushed; pull with discard to replace them with QuipClipper's copy, or push them first", "“Bridge” has changes since it was last pulled or pushed: Pull asks what to do with them"),
            ("conflict", "QuipClipper's copy of “Bridge” changed (revision 4; yours is from 3). Push with overwrite to replace it, or pull with discard to take it", "QuipClipper's copy of “Bridge” changed (revision 4; yours is from 3): Push asks which to keep"),
            ("gone", "QuipClipper at http://q has no hosted set 0123456789abcdef any more; upload “Bridge” as a new one (quip.sets.upload)", "QuipClipper at http://q has no hosted set 0123456789abcdef any more: Upload as New in the set's menu puts it back"),
            ("incomplete", "Couldn't open “B”: 2 of its tiles can't be read here (“a”, “b”); nothing was changed. Give partial to take the rest", "Couldn't open “B”: 2 of its tiles can't be read here (“a”, “b”); nothing was changed"),
            ("missing_audio", "1 tile of “B” has no audio here (“a”); nothing was sent. Give partial to send the set without them", "1 tile of “B” has no audio here (“a”); nothing was sent"),
            ("locked", "“B” is locked: unlock it first (set.unlock, or the lock in its settings)", "“B” is locked: unlock it first"),
            ("not_linked", "“B” isn't linked to a hosted set; open one (quip.sets.open) or upload it (quip.sets.upload)", "“B” isn't linked to a hosted set: Upload in its menu puts it on QuipClipper"),
            ("busy", "“B” is still being sent", "“B” is still being sent"),
            ("not_connected", &crate::quip::not_connected_message("http://q"), "Not connected to QuipClipper at http://q: connect it in Settings ▸ QuipClipper"),
            ("not_connected", "No QuipClipper is connected. Connect one: leadstinger-cli quip.connect https://quip.example --token <API token>", "No QuipClipper is connected: connect one in Settings ▸ QuipClipper"),
            ("failed", "the QuipClipper at http://q took the set file (HTTP 2xx) but its reply couldn't be read: it may be on the server now, unlinked (quip.sets.list shows it)", "the QuipClipper at http://q took the set file (HTTP 2xx) but its reply couldn't be read: it may be on the server now, unlinked (the Sets list shows it)"),
        ];
        for (code, core, gui) in cases {
            let said = gui_message(code, core);
            assert_eq!(said, gui, "{code}");
            assert!(!said.contains("quip.") && !said.contains("leadstinger-cli") && !said.contains("partial") && !said.contains("discard") && !said.contains("overwrite"), "{code}: {said}");
        }
        assert_eq!(theirs_from(cases[1].1), Some(4));
        assert_eq!(theirs_from("QuipClipper's copy of “B” changed (revision newer; yours is from 3)"), None);
    }
}
