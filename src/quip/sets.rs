//! Hosted sets (D-310 to D-319): sets QuipClipper keeps on its server, which this app
//! lists, opens, pulls and pushes when asked, and never by itself.
//!
//! QuipClipper's contract is its `docs/API.md`, "Hosted sets"; this app's half is
//! docs/QUIPCLIPPER.md, "Hosted sets". A hosted set is one set file's worth of set kept
//! unpacked on the server, its clips named by content (`media/<sha256>.<ext>`), with a
//! revision that every change raises by one. A local set opened from one, or uploaded as
//! one, remembers it as [`Hosted`] in the library: the server, the set's id, the revision
//! it was last pulled or pushed at, and its content digest at that moment ([`digest`]).
//!
//! - **Open and pull** read the set (`GET /api/sets/{id}`), fetch each clip by its hash
//!   into a scratch pack folder (copying the ones the library already has), check every
//!   file against the hash in its name, and import the folder. A set with a theme comes as
//!   the whole set file (`/lsset`), since the theme travels only there. A pull replaces
//!   the local set's tiles in place ([`crate::setfile::replace`]).
//! - **Push** asks first (D-337): it reads the hosted set (`GET /api/sets/{id}`), and a
//!   revision other than the link's is error `conflict` before anything is sent, unless
//!   `overwrite` says to push over it. Then it sends only the clips and pictures the
//!   server's copy doesn't hold (`POST …/media`) and the manifest (`PUT …/manifest
//!   ?base_revision=`) (D-338). A library with a user theme in use sends the whole set file
//!   instead (`PUT ?base_revision=`), since the theme travels only there, and so does a
//!   server without those endpoints. A 409 on the write itself (someone pushed meanwhile)
//!   is `conflict` too.
//! - **Upload** exports the one set to a scratch set file and sends it whole (`POST`): a
//!   new hosted set holds no media yet, so there is nothing to leave out (D-339).
//!
//! Scripts are never asked anything (D-314): a conflict or unpushed local changes is an
//! error naming the flag that decides it. The safety rules of quip.rs hold: only connected
//! servers, tokens only in `quip-servers.json`, redirects only within the server (307/308
//! for a request with a body), size caps on everything read.

use super::{err, get_with, send_file, status_error, text, token_for, Timeouts, MAX_BYTES};
use crate::controller::{CmdError, Controller};
use crate::model::Hosted;
use crate::store::Store;
use crate::transcode::{Progress, CANCELLED};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use url::Url;
use uuid::Uuid;

/// The list of sets: small summaries, but a server may hold many.
const LIST_LIMIT: u64 = 8 << 20;
/// One set's JSON: its manifest (at most 16 MiB on the server) and its media list.
const SET_LIMIT: u64 = 40 << 20;
/// A write's reply: a summary and some warnings.
const REPLY_LIMIT: u64 = 1 << 20;
/// A whole set, as set files are capped (src/setfile.rs).
pub const MAX_SET_BYTES: u64 = 8 << 30;
/// Finished jobs kept for `jobs`.
const FINISHED_KEPT: usize = 20;

/// A transfer of a whole set: the server may take a while to unpack an upload.
fn long() -> Timeouts {
    Timeouts { connect: 10, response: 10 * 60, body: 2 * 60 * 60 }
}

// ── the server's answers ──────────────────────────────────────────────────────

/// A hosted set as the list and every write describe it.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Summary {
    pub id: String,
    pub name: String,
    pub revision: u64,
    pub created: String,
    pub updated: String,
    pub tiles: u64,
    pub bytes: u64,
}

/// A hosted set's id: 16 lower-case hex characters.
pub fn is_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn short(v: &Value, max: usize) -> String {
    let s: String = v.as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(max).collect();
    s.trim().to_owned()
}

impl Summary {
    fn parse(v: &Value) -> Result<Summary, String> {
        let id = v["id"].as_str().filter(|s| is_id(s)).ok_or("a hosted set without a usable id")?;
        let revision = v["revision"].as_u64().filter(|r| *r >= 1).ok_or_else(|| format!("hosted set {id} has no revision"))?;
        Ok(Summary {
            id: id.to_owned(),
            name: short(&v["name"], 200),
            revision,
            created: short(&v["created"], 40),
            updated: short(&v["updated"], 40),
            tiles: v["tiles"].as_u64().unwrap_or(0),
            bytes: v["bytes"].as_u64().unwrap_or(0),
        })
    }
}

/// One hosted set read whole: its summary, manifest and media list.
#[derive(Clone, Debug)]
pub struct Remote {
    pub summary: Summary,
    pub manifest: Value,
    /// (`<sha256>.<ext>`, size)
    pub media: Vec<(String, u64)>,
}

impl Remote {
    /// The manifest names a theme, which only the `/lsset` download carries.
    pub fn has_theme(&self) -> bool {
        self.manifest["theme_file"].as_str().is_some_and(|t| !t.is_empty())
    }
}

/// `media/<sha256>.<ext>` as a manifest names a clip or picture: the name after `media/`
/// and its hash.
fn media_name(file: &str) -> Option<(&str, &str)> {
    let name = file.strip_prefix("media/")?;
    let (hash, ext) = name.split_once('.')?;
    let ok = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && (1..=8).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric());
    ok.then_some((name, hash))
}

/// The media a hosted set's manifest names (`<sha256>.<ext>`, each once). A manifest with
/// other than one set, or a path that isn't `media/<sha256>.<ext>`, is refused.
pub fn manifest_media(manifest: &Value) -> Result<Vec<String>, String> {
    let sets = manifest["sets"].as_array().ok_or("its manifest has no sets")?;
    if sets.len() != 1 {
        return Err(format!("its manifest holds {} sets, not one", sets.len()));
    }
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for t in sets[0]["tiles"].as_array().map(Vec::as_slice).unwrap_or_default() {
        for key in ["file", "picture"] {
            let Some(f) = t[key].as_str().filter(|f| !f.is_empty()) else { continue };
            let (name, _) = media_name(f).ok_or_else(|| format!("its manifest names {f:?}, which isn't a clip by content hash"))?;
            if seen.insert(name.to_owned()) {
                names.push(name.to_owned());
            }
        }
    }
    Ok(names)
}

/// The sets each connected server listed last, with the list's ETag (`If-None-Match`)
/// when it sent one.
static LISTS: Mutex<Vec<Listed>> = Mutex::new(Vec::new());

/// (server, ETag, sets)
type Listed = (String, Option<String>, Vec<Summary>);

fn read_limited(resp: ureq::http::Response<ureq::Body>, limit: u64, server: &str) -> Result<Vec<u8>, String> {
    resp.into_body().with_config().limit(limit).read_to_vec().map_err(|e| format!("lost the connection to {server} while it answered: {}", super::describe(&e)))
}

fn api_error(status: u16, server: &str, what: &str, body: &[u8]) -> String {
    let detail = serde_json::from_slice::<Value>(body).ok().map(|v| short(&v["detail"], 300)).filter(|d| !d.is_empty());
    match (status, detail) {
        (404, _) if what == "hosted sets" => format!("the QuipClipper at {server} keeps no hosted sets (HTTP 404); QuipClipper 0.12 or later does"),
        (413, _) => format!("the QuipClipper at {server} takes no set this big (HTTP 413; its QC_SETS_MAX_MB)"),
        (503, _) => format!("the QuipClipper at {server} takes no set uploads (HTTP 503; QC_SETS_MAX_MB is 0)"),
        (400 | 415 | 422, Some(d)) => format!("the QuipClipper at {server} refused the {what}: {d} (HTTP {status})"),
        _ => status_error(status, server, what),
    }
}

/// Every hosted set on `server`, by name. The list's ETag is sent back, so an unchanged
/// list costs a `304`.
pub fn list(server: &str, token: &str) -> Result<Vec<Summary>, String> {
    let cached = LISTS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(s, _, _)| s == server).map(|(_, e, l)| (e.clone(), l.clone()));
    let mut headers = vec![("Accept", "application/json")];
    if let Some((Some(etag), _)) = &cached {
        headers.push(("If-None-Match", etag.as_str()));
    }
    let resp = get_with(&format!("{server}/api/sets"), token, &headers)?;
    let status = resp.status().as_u16();
    if status == 304 {
        if let Some((Some(_), sets)) = cached {
            return Ok(sets);
        }
    }
    let etag = resp.headers().get("etag").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let body = read_limited(resp, LIST_LIMIT, server)?;
    if status != 200 {
        return Err(api_error(status, server, "hosted sets", &body));
    }
    let v: Value = serde_json::from_slice(&body).map_err(|_| format!("the QuipClipper at {server} sent something other than its list of sets"))?;
    let sets = v["sets"].as_array().ok_or_else(|| format!("the QuipClipper at {server} sent no list of sets"))?.iter().map(Summary::parse).collect::<Result<Vec<_>, _>>()?;
    let etag = etag.or_else(|| v["etag"].as_str().map(|e| format!("\"{}\"", e.trim_matches('"'))));
    let mut lists = LISTS.lock().unwrap_or_else(|e| e.into_inner());
    lists.retain(|(s, _, _)| s != server);
    lists.push((server.to_owned(), etag, sets.clone()));
    Ok(sets)
}

/// The sets `server` listed when it was last asked, without asking it again; `None` when
/// it hasn't been asked since the app started (or since a write changed its list).
pub fn cached(server: &str) -> Option<Vec<Summary>> {
    LISTS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(s, _, _)| s == server).map(|(_, _, l)| l.clone())
}

/// Forget a server's cached list, so the next look reads it whole (after a write).
fn forget_list(server: &str) {
    LISTS.lock().unwrap_or_else(|e| e.into_inner()).retain(|(s, _, _)| s != server);
}

/// One hosted set, whole; `None` when the server has no such set (404).
pub fn fetch(server: &str, token: &str, id: &str) -> Result<Option<Remote>, String> {
    let resp = get_with(&format!("{server}/api/sets/{id}"), token, &[("Accept", "application/json")])?;
    let status = resp.status().as_u16();
    let body = read_limited(resp, SET_LIMIT, server)?;
    match status {
        200 => {}
        404 => return Ok(None),
        s => return Err(api_error(s, server, "hosted set", &body)),
    }
    let v: Value = serde_json::from_slice(&body).map_err(|_| format!("the QuipClipper at {server} sent something other than the set"))?;
    let summary = Summary::parse(&v)?;
    if summary.id != id {
        return Err(format!("the QuipClipper at {server} answered with set {} for {id}", summary.id));
    }
    let media = v["media"].as_array().map(Vec::as_slice).unwrap_or_default().iter().filter_map(|m| Some((m["name"].as_str()?.to_owned(), m["size"].as_u64().unwrap_or(0)))).collect();
    let manifest = v["manifest"].clone();
    if !manifest.is_object() {
        return Err(format!("the QuipClipper at {server} sent the set without its manifest"));
    }
    Ok(Some(Remote { summary, manifest, media }))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where one download stands in its job: the job's progress, the bytes fetched before it
/// and the job's total (0: unknown).
struct Share<'a> {
    progress: &'a Progress,
    done: u64,
    total: u64,
}

/// Stream a download into `dest`, at most `limit` bytes, returning its SHA-256 and size.
/// A failed download leaves nothing at `dest`.
fn download(url: &str, token: &str, server: &str, what: &str, dest: &Path, limit: u64, share: Share) -> Result<(String, u64), String> {
    let Share { progress, done, total } = share;
    let run = || -> Result<(String, u64), String> {
        let resp = get_with(url, token, &[])?;
        let status = resp.status().as_u16();
        if status != 200 {
            let body = read_limited(resp, REPLY_LIMIT, server).unwrap_or_default();
            return Err(api_error(status, server, what, &body));
        }
        let kind = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_ascii_lowercase();
        if kind.starts_with("text/html") || kind.starts_with("application/json") {
            return Err(format!("the QuipClipper at {server} sent a web page instead of the {what}"));
        }
        let too_big = || format!("the {what} is bigger than the {} MB limit", limit >> 20);
        if resp.body().content_length().is_some_and(|n| n > limit) {
            return Err(too_big());
        }
        let mut body = resp.into_body().into_reader();
        let mut out = std::fs::File::create(dest).map_err(|e| format!("saving the download: {e}"))?;
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        let mut buf = vec![0u8; 64 * 1024];
        let mut got: u64 = 0;
        loop {
            if progress.is_cancelled() {
                return Err(CANCELLED.to_owned());
            }
            let n = body.read(&mut buf).map_err(|e| format!("the download of the {what} broke off: {e}"))?;
            if n == 0 {
                break;
            }
            got += n as u64;
            if got > limit {
                return Err(too_big());
            }
            hash.update(&buf[..n]);
            out.write_all(&buf[..n]).map_err(|e| format!("saving the download: {e}"))?;
            if total > 0 {
                progress.set_fraction(Some((done + got) as f64 / total as f64));
            }
        }
        out.sync_all().map_err(|e| format!("saving the download: {e}"))?;
        Ok((hex(hash.finish().as_ref()), got))
    };
    let r = run();
    if r.is_err() {
        std::fs::remove_file(dest).ok();
    }
    r
}

/// Fetch a hosted set into `dir` as a pack folder: its manifest as the server keeps it,
/// and each clip and picture at the `media/<sha256>.<ext>` it names. Media in `have` (by
/// hash) are copied from the library instead of downloaded; every downloaded file must
/// hash to its name.
pub(crate) fn fetch_pack(server: &str, token: &str, remote: &Remote, dir: &Path, have: &HashMap<String, PathBuf>, progress: &Progress) -> Result<(), String> {
    let names = manifest_media(&remote.manifest)?;
    let size = |n: &str| remote.media.iter().find(|(m, _)| m == n).map_or(0, |(_, s)| *s);
    let hash_of = |n: &str| n.split_once('.').map_or(n, |(h, _)| h).to_owned();
    let total: u64 = names.iter().filter(|n| !have.contains_key(&hash_of(n))).map(|n| size(n)).sum();
    if total > MAX_SET_BYTES {
        return Err(format!("the set is bigger than the {} GB limit", MAX_SET_BYTES >> 30));
    }
    std::fs::create_dir_all(dir.join("media")).map_err(|e| format!("making a folder for the download: {e}"))?;
    progress.set_downloading(true);
    progress.set_fraction(if total > 0 { Some(0.0) } else { None });
    let mut done: u64 = 0;
    for name in &names {
        let hash = hash_of(name);
        let dest = dir.join("media").join(name);
        if let Some(local) = have.get(&hash) {
            if std::fs::hard_link(local, &dest).is_err() {
                std::fs::copy(local, &dest).map_err(|e| format!("copying {}: {e}", local.display()))?;
            }
            continue;
        }
        let what = format!("clip media/{name}");
        let url = format!("{server}/api/sets/{}/media/{name}", remote.summary.id);
        let (got, bytes) = download(&url, token, server, &what, &dest, MAX_BYTES, Share { progress, done, total })?;
        if got != hash {
            std::fs::remove_file(&dest).ok();
            return Err(format!("the {what} from QuipClipper doesn't match its name (its content hash); nothing was changed"));
        }
        remember(&dest, &hash);
        done += bytes;
        if done > MAX_SET_BYTES {
            return Err(format!("the set is bigger than the {} GB limit", MAX_SET_BYTES >> 30));
        }
    }
    let manifest = serde_json::to_vec(&remote.manifest).map_err(|e| e.to_string())?;
    std::fs::write(dir.join("manifest.json"), manifest).map_err(|e| format!("saving the download: {e}"))?;
    progress.set_downloading(false);
    Ok(())
}

/// Download a hosted set as one set file (`/lsset`), which also carries its theme.
pub(crate) fn fetch_lsset(server: &str, token: &str, id: &str, dest: &Path, total: u64, progress: &Progress) -> Result<(), String> {
    progress.set_downloading(true);
    let r = download(&format!("{server}/api/sets/{id}/lsset"), token, server, "set file", dest, MAX_SET_BYTES, Share { progress, done: 0, total });
    progress.set_downloading(false);
    r.map(|_| ())
}

/// What the server made of a set file sent to it.
#[derive(Clone, Debug, PartialEq)]
pub enum Sent {
    Done { summary: Summary, warnings: Vec<String> },
    /// 409: the set is at another revision now (the reply names it).
    Conflict { revision: Option<u64> },
    /// 404: the set is gone from the server.
    Gone,
}

/// What a 2xx write reply that can't be read is reported as: the server may well have
/// taken the set.
const UNREADABLE: &str = "took the set file (HTTP 2xx) but its reply couldn't be read";

fn sent(status: u16, v: Value, server: &str) -> Result<Sent, String> {
    sent_as(status, v, server, "set file")
}

fn sent_as(status: u16, v: Value, server: &str, what: &str) -> Result<Sent, String> {
    match status {
        200 | 201 => {
            let unreadable = || format!("the QuipClipper at {server} {UNREADABLE}");
            let first = v["sets"].as_array().and_then(|a| a.first()).ok_or_else(unreadable)?;
            let summary = Summary::parse(first).map_err(|_| unreadable())?;
            let warnings = v["warnings"].as_array().map(Vec::as_slice).unwrap_or_default().iter().map(|w| short(w, 500)).filter(|w| !w.is_empty()).collect();
            Ok(Sent::Done { summary, warnings })
        }
        409 => Ok(Sent::Conflict { revision: v["revision"].as_u64() }),
        404 => Ok(Sent::Gone),
        s => Err(api_error(s, server, what, &serde_json::to_vec(&v).unwrap_or_default())),
    }
}

fn check_size(file: &Path) -> Result<(), String> {
    let size = std::fs::metadata(file).map_err(|e| format!("reading {}: {e}", file.display()))?.len();
    if size > MAX_SET_BYTES {
        return Err(format!("the set file is bigger than the {} GB limit", MAX_SET_BYTES >> 30));
    }
    Ok(())
}

/// The fraction of a transfer gone, as bytes of one file arrive at the server: those
/// sent before it (`done`) and the transfer's whole (`total`).
fn share(progress: &Progress, done: u64, total: u64) -> impl Fn(u64) + '_ {
    move |n| {
        if total > 0 {
            progress.set_fraction(Some(((done + n) as f64 / total as f64).min(1.0)));
        }
    }
}

/// A file's size.
fn size_of(file: &Path) -> Result<u64, String> {
    Ok(std::fs::metadata(file).map_err(|e| format!("reading {}: {e}", file.display()))?.len())
}

/// `POST /api/sets?name=`: the set file as a new hosted set.
pub(crate) fn upload(server: &str, token: &str, file: &Path, name: Option<&str>, progress: &Progress) -> Result<Sent, String> {
    check_size(file)?;
    let mut url = Url::parse(&format!("{server}/api/sets")).map_err(|e| e.to_string())?;
    if let Some(n) = name {
        url.query_pairs_mut().append_pair("name", n);
    }
    let total = size_of(file)?;
    let (status, v) = send_file("POST", url.as_str(), token, file, long(), REPLY_LIMIT, Some(&share(progress, 0, total)))?;
    forget_list(server);
    sent(status, v, server).map_err(|e| if e.contains(UNREADABLE) { format!("{e}: it may be on the server now, unlinked (quip.sets.list shows it)") } else { e })
}

/// `PUT /api/sets/{id}?base_revision=`: the set file replaces the hosted set.
pub(crate) fn replace(server: &str, token: &str, id: &str, base: u64, file: &Path, progress: &Progress) -> Result<Sent, String> {
    check_size(file)?;
    let total = size_of(file)?;
    let (status, v) = send_file("PUT", &format!("{server}/api/sets/{id}?base_revision={base}"), token, file, long(), REPLY_LIMIT, Some(&share(progress, 0, total)))?;
    forget_list(server);
    read_back(sent(status, v, server), server, token, id)
}

/// A write the server took but whose reply couldn't be read: its new revision is in the
/// list.
fn read_back(r: Result<Sent, String>, server: &str, token: &str, id: &str) -> Result<Sent, String> {
    match r {
        Err(e) if e.contains(UNREADABLE) => match list(server, token).map(|l| l.into_iter().find(|s| s.id == id)) {
            Ok(Some(summary)) => Ok(Sent::Done { summary, warnings: vec!["QuipClipper's reply couldn't be read; the new revision was read from its list".into()] }),
            Ok(None) => Ok(Sent::Gone),
            Err(l) => Err(format!("{e}, and reading its list failed too ({l}); quip.sets.status shows where the set stands")),
        },
        r => r,
    }
}

/// How a push went: the server's answer, the revision it was based on, and what went.
#[derive(Debug)]
struct Pushed {
    sent: Sent,
    base: u64,
    /// "incremental" (clips and manifest), "whole" (the set file) or "" (nothing sent).
    mode: &'static str,
    /// Why the whole file went: "theme" or "server" (no media and manifest endpoints).
    whole_because: Option<&'static str>,
    /// Clips and pictures sent, and those the server held already (incremental only).
    media_sent: Option<usize>,
    media_held: Option<usize>,
    /// Bytes of clips, manifest or set file sent.
    bytes: u64,
}

impl Pushed {
    fn unsent(sent: Sent, base: u64) -> Pushed {
        Pushed { sent, base, mode: "", whole_because: None, media_sent: None, media_held: None, bytes: 0 }
    }
}

/// What a push sends: the set in its hosted form (clips and manifest, or, from a server
/// without those endpoints, a set file written from it), or, with a user theme in use,
/// a set file built with the theme (`themed`). Set files are written on the job thread,
/// after the server was asked (D-337), into scratch files in `data_dir`.
struct Outgoing {
    form: Form,
    themed: Option<crate::setfile::Built>,
    data_dir: PathBuf,
}

impl Outgoing {
    /// Write `built` into a scratch set file, removed when the guard drops.
    fn file(&self, built: &crate::setfile::Built) -> Result<Scratch, String> {
        let file = Scratch(scratch(&self.data_dir, "push").with_extension(crate::setfile::EXTENSION));
        crate::setfile::write(&self.form.media_dir, built, &file.0).map_err(|e| format!("couldn't write the set file to send: {e:#}"))?;
        Ok(file)
    }
}

/// Push `out` over hosted set `id` on `server`, the link's revision being `revision`
/// (D-337, D-338). The server is asked its revision first: a set gone is [`Sent::Gone`],
/// another revision [`Sent::Conflict`] with nothing sent, unless `overwrite`, which pushes
/// over that revision (and, if someone writes again before it lands, tries once more).
fn push(server: &str, token: &str, id: &str, revision: u64, overwrite: bool, out: &Outgoing, progress: &Progress) -> Result<Pushed, String> {
    let mut tries = 0;
    loop {
        tries += 1;
        let Some(remote) = fetch(server, token, id)? else { return Ok(Pushed::unsent(Sent::Gone, revision)) };
        let now = remote.summary.revision;
        if now != revision && !overwrite {
            return Ok(Pushed::unsent(Sent::Conflict { revision: Some(now) }, revision));
        }
        let r = match &out.themed {
            Some(built) => whole(server, token, id, now, &out.file(built)?.0, "theme", progress)?,
            None => incremental(server, token, &remote, out, progress)?,
        };
        if overwrite && tries < 2 && matches!(r.sent, Sent::Conflict { .. }) {
            continue;
        }
        return Ok(r);
    }
}

/// Send a set file over the hosted set at revision `base`.
fn whole(server: &str, token: &str, id: &str, base: u64, file: &Path, because: &'static str, progress: &Progress) -> Result<Pushed, String> {
    progress.set_fraction(Some(0.0));
    let sent = replace(server, token, id, base, file, progress)?;
    // It went, whatever the answer.
    let bytes = size_of(file).unwrap_or(0);
    Ok(Pushed { sent, base, mode: "whole", whole_because: Some(because), media_sent: None, media_held: None, bytes })
}

/// The clips and pictures of `form` that `remote` doesn't hold, then its manifest at
/// `remote`'s revision. A server without those endpoints (404 for a set that is still
/// there, or 405) gets the whole set file instead, written from `form`.
fn incremental(server: &str, token: &str, remote: &Remote, out: &Outgoing, progress: &Progress) -> Result<Pushed, String> {
    let form = &out.form;
    let id = remote.summary.id.as_str();
    let base = remote.summary.revision;
    let held: HashSet<&str> = remote.media.iter().map(|(n, _)| n.as_str()).collect();
    let new: Vec<&Media> = form.media.iter().filter(|m| !held.contains(m.name.as_str())).collect();
    let manifest = serde_json::to_vec(&form.built.manifest).map_err(|e| e.to_string())?;
    // The size caps were checked over the whole set before anything was asked (caps).
    let total = new.iter().map(|m| m.size).sum::<u64>() + manifest.len() as u64;
    // Endpoints missing: the whole file, unless it is the set that went (then that).
    let fall_back = |status: u16| -> Result<Pushed, String> {
        if status == 404 && fetch(server, token, id)?.is_none() {
            return Ok(Pushed::unsent(Sent::Gone, base));
        }
        whole(server, token, id, base, &out.file(&form.built)?.0, "server", progress)
    };
    progress.set_fraction(Some(0.0));
    let mut done: u64 = 0;
    for m in &new {
        let ext = m.name.split_once('.').map_or("bin", |(_, e)| e);
        let url = format!("{server}/api/sets/{id}/media?ext={ext}");
        let (status, v) = send_file("POST", &url, token, &m.path, long(), REPLY_LIMIT, Some(&share(progress, done, total)))?;
        match status {
            200 | 201 => {}
            404 | 405 => return fall_back(status),
            s => return Err(api_error(s, server, "clip", &serde_json::to_vec(&v).unwrap_or_default())),
        }
        // The server names what it got by its content: a different name is a different file.
        if v["media"].as_str() != Some(m.name.as_str()) {
            return Err(format!("the QuipClipper at {server} kept {} as {:?}, not {}; nothing was changed", m.path.display(), short(&v["media"], 100), m.name));
        }
        done += m.size;
    }
    let url = format!("{server}/api/sets/{id}/manifest?base_revision={base}");
    let (status, v) = super::send("PUT", &url, token, Some(("application/json", &manifest)), long(), REPLY_LIMIT)?;
    forget_list(server);
    if matches!(status, 404 | 405) {
        return fall_back(status);
    }
    // The reply is the set's summary itself.
    let v = if (200..300).contains(&status) && v.is_object() { json!({"sets": [v]}) } else { v };
    let sent = read_back(sent_as(status, v, server, "set's manifest"), server, token, id)?;
    progress.set_fraction(Some(1.0));
    let bytes = total;
    Ok(Pushed { sent, base, mode: "incremental", whole_because: None, media_sent: Some(new.len()), media_held: Some(form.media.len() - new.len()), bytes })
}

// ── what a local set holds ────────────────────────────────────────────────────

/// File hashes, by path, size and modified time, so a digest doesn't read every clip again.
static HASHES: Mutex<Option<HashCache>> = Mutex::new(None);

/// path → (size, modified, SHA-256)
type HashCache = HashMap<PathBuf, (u64, SystemTime, String)>;

fn stamp(path: &Path) -> Option<(u64, SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

fn remember(path: &Path, hash: &str) {
    if let Some((size, at)) = stamp(path) {
        HASHES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(path.to_path_buf(), (size, at, hash.to_owned()));
    }
}

/// A file's SHA-256 (lower-case hex), from the cache while its size and modified time
/// haven't changed.
pub fn file_hash(path: &Path) -> Result<String, String> {
    let (size, at) = stamp(path).ok_or_else(|| format!("{} is missing", path.display()))?;
    if let Some((s, t, h)) = HASHES.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(path)) {
        if *s == size && *t == at {
            return Ok(h.clone());
        }
    }
    let mut f = std::fs::File::open(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("reading {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    let h = hex(hash.finish().as_ref());
    remember(path, &h);
    Ok(h)
}

/// A clip's hash in a pack folder: the one in its name for `<sha256>.<ext>` (checked when
/// it was downloaded), else read.
fn pack_hash(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    match media_name(&format!("media/{name}")) {
        Some((_, h)) => Some(h.to_owned()),
        None => file_hash(path).ok(),
    }
}

/// A media file's type as the digest names it, as it always has: its extension in lower
/// case, `bin` when it has none. Kept so that no linked set reads as changed after an
/// upgrade; only what is sent uses [`ext_of`].
fn digest_ext(media: &str) -> String {
    Path::new(media).extension().and_then(|e| e.to_str()).unwrap_or("bin").to_ascii_lowercase()
}

/// A media file's type as the server names it: its extension in lower case, or `bin`
/// when that isn't 1 to 8 letters and digits (QuipClipper's rule).
fn ext_of(media: &str) -> String {
    let ext = Path::new(media).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if (1..=8).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_alphanumeric()) { ext } else { "bin".into() }
}

/// One clip or picture of a set in its hosted form.
#[derive(Clone, Debug)]
struct Media {
    /// `<sha256>.<ext>`
    name: String,
    path: PathBuf,
    size: u64,
}

/// A set in the form a hosted set keeps it: the manifest `set.export` writes for it
/// alone, without the theme in use, its clips and pictures named `media/<sha256>.<ext>`
/// (and held in a set file written from it under those names), each once, and its name
/// cut to the 80 characters QuipClipper takes (as it cuts a set file's).
pub(crate) struct Form {
    built: crate::setfile::Built,
    media_dir: PathBuf,
    media: Vec<Media>,
    /// [`digest`]: its manifest's SHA-256, without `app`.
    digest: String,
}

fn form(store: &Store, si: usize) -> Result<Form, String> {
    let mut built = crate::setfile::build(store, &[si], false).map_err(|e| format!("{e:#}"))?;
    // zip path → the digest's name, and the digest's name → the server's.
    let mut digest_names: HashMap<String, String> = HashMap::new();
    let mut server_names: HashMap<String, String> = HashMap::new();
    let mut media = Vec::new();
    let mut files = Vec::new();
    for (zip, file) in &built.files {
        let path = store.media_dir.join(file);
        let hash = file_hash(&path)?;
        let name = format!("{hash}.{}", ext_of(file));
        let ours = format!("media/{hash}.{}", digest_ext(file));
        server_names.insert(ours.clone(), format!("media/{name}"));
        digest_names.insert(zip.clone(), ours);
        if !media.iter().any(|m: &Media| m.name == name) {
            files.push((format!("media/{name}"), file.clone()));
            media.push(Media { name, size: size_of(&path)?, path });
        }
    }
    built.files = files;
    let rename = |built: &mut crate::setfile::Built, names: &HashMap<String, String>| {
        for t in built.manifest.sets.iter_mut().flat_map(|s| s.tiles.iter_mut()) {
            if let Some(n) = names.get(&t.file) {
                t.file = n.clone();
            }
            if let Some(n) = t.picture.as_ref().and_then(|p| names.get(p)) {
                t.picture = Some(n.clone());
            }
        }
    };
    rename(&mut built, &digest_names);
    let app = built.manifest.app.take();
    let bytes = serde_json::to_vec(&built.manifest).map_err(|e| e.to_string())?;
    built.manifest.app = app;
    let digest = hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref());
    rename(&mut built, &server_names);
    for set in &mut built.manifest.sets {
        set.name = server_name(&set.name);
    }
    Ok(Form { built, media_dir: store.media_dir.clone(), media, digest })
}

/// A set's name as QuipClipper keeps one from a set file: trimmed, at most 80 characters,
/// `Set` when blank.
fn server_name(name: &str) -> String {
    let cut: String = name.trim().chars().take(80).collect();
    let cut = cut.trim_end();
    if cut.is_empty() { "Set".into() } else { cut.to_owned() }
}

/// What a push or upload may send (docs/QUIPCLIPPER.md, Safety): no clip or picture over
/// 1 GB, no set over 8 GB, counted over the whole set (what the server's copy holds after
/// the push, which an open must take). From the files' sizes, before anything is hashed.
fn caps(store: &Store, si: usize) -> Result<(), String> {
    let built = crate::setfile::build(store, &[si], false).map_err(|e| format!("{e:#}"))?;
    let mut seen = HashSet::new();
    let mut total: u64 = 0;
    for (_, file) in &built.files {
        if !seen.insert(file) {
            continue;
        }
        let size = std::fs::metadata(store.media_dir.join(file)).map(|m| m.len()).unwrap_or(0);
        if size > MAX_BYTES {
            return Err(format!("its clip {file} is bigger than the {} GB a clip may be; nothing was sent", MAX_BYTES >> 30));
        }
        total += size;
    }
    if total > MAX_SET_BYTES {
        return Err(format!("it is bigger than the {} GB a hosted set may be; nothing was sent", MAX_SET_BYTES >> 30));
    }
    Ok(())
}

/// The set's content digest (D-311, D-318): the SHA-256 of the manifest `set.export`
/// writes for it alone, its clips and pictures named `media/<sha256>.<ext>` as the server
/// keeps them, without `app` and without the theme in use. Equal digests mean nothing to
/// push; an edit undone gives the digest back.
pub fn digest(store: &Store, si: usize) -> Result<String, String> {
    form(store, si).map(|f| f.digest)
}

/// How a local set stands against its server copy.
pub fn state(local_changed: bool, server_revision: Option<u64>, revision: u64) -> &'static str {
    match server_revision {
        None => "gone",
        Some(r) if r == revision && local_changed => "local_changes",
        Some(r) if r == revision => "in_step",
        Some(_) if local_changed => "both_changed",
        Some(_) => "server_newer",
    }
}

/// Media the library has whose hash is already known (cached), with those of the set at
/// `si` (read if need be): what an open or pull copies instead of downloading.
fn library_media(store: &Store, si: Option<usize>) -> HashMap<String, PathBuf> {
    let mut have = HashMap::new();
    if let Some(si) = si {
        for t in &store.library.sets[si].tiles {
            for f in t.file.iter().chain(&t.image) {
                let p = store.media_dir.join(f);
                if let Ok(h) = file_hash(&p) {
                    have.insert(h, p);
                }
            }
        }
    }
    let cache = HASHES.lock().unwrap_or_else(|e| e.into_inner());
    for (p, (size, at, h)) in cache.iter().flatten() {
        if p.starts_with(&store.media_dir) && stamp(p) == Some((*size, *at)) {
            have.entry(h.clone()).or_insert_with(|| p.clone());
        }
    }
    have
}

// ── jobs ──────────────────────────────────────────────────────────────────────

/// What a finished transfer does on the controller's thread.
type Lander = Box<dyn FnOnce(&mut Controller) -> Result<Value, CmdError> + Send>;

/// Transfers under way off the ui thread (with a window; without one, a command waits for
/// its own). The controller polls it every tick.
#[derive(Default)]
pub struct Jobs {
    running: Vec<Job>,
    finished: Vec<Value>,
    next: u64,
}

struct Job {
    id: u64,
    op: &'static str,
    set: Option<Uuid>,
    /// The hosted set it reads or writes (server, id), when known.
    hosted: Option<(String, String)>,
    name: String,
    progress: Arc<Progress>,
    rx: Receiver<Lander>,
}

impl Jobs {
    /// Transfers still running.
    pub fn busy(&self) -> usize {
        self.running.len()
    }

    /// The running jobs (with their progress) and the last ones finished, for `jobs` in
    /// quip.sets.list and quip.sets.status.
    pub fn json(&self) -> Value {
        json!({
            "running": self.running.iter().map(|j| json!({
                "job": j.id, "op": j.op, "set": j.set, "name": j.name,
                "fraction": j.progress.fraction(), "downloading": j.progress.is_downloading(),
            })).collect::<Vec<_>>(),
            "finished": self.finished,
        })
    }

    /// "Downloading “Bridge” 45% (+1)" while transfers run, for the status bar.
    pub fn summary(&self) -> Option<String> {
        let j = self.running.first()?;
        let verb = match (j.op, j.progress.is_downloading()) {
            ("push", _) => "Pushing",
            ("upload", _) => "Uploading",
            (_, true) => "Downloading",
            ("pull", false) => "Pulling",
            _ => "Opening",
        };
        let pct = j.progress.fraction().map(|f| format!(" {:.0}%", f * 100.0)).unwrap_or_default();
        let more = if self.running.len() > 1 { format!(" (+{})", self.running.len() - 1) } else { String::new() };
        Some(format!("{verb} “{}”{pct}{more}", j.name))
    }

    /// The job running for this set, if any.
    fn for_set(&self, set: Uuid) -> Option<&Job> {
        self.running.iter().find(|j| j.set == Some(set))
    }

    /// The job running for this hosted set, if any.
    fn for_hosted(&self, server: &str, id: &str) -> Option<&Job> {
        self.running.iter().find(|j| j.hosted.as_ref().is_some_and(|(s, i)| s == server && i == id))
    }
}

/// Run `work` (the network part) and then what it hands back (on this thread): at once
/// without a window, else on a thread, landing when [`poll`] finds it done.
fn run_job(c: &mut Controller, op: &'static str, set: Option<Uuid>, hosted: Option<(String, String)>, name: String, work: impl FnOnce(&Progress) -> Lander + Send + 'static) -> Result<Value, CmdError> {
    let progress = Arc::new(Progress::default());
    if !c.has_window {
        return work(&progress)(c);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let p = progress.clone();
    std::thread::Builder::new()
        .name(format!("quip-{op}"))
        .spawn(move || {
            tx.send(work(&p)).ok();
            super::wake();
        })
        .map_err(|e| err("failed", format!("couldn't start the transfer: {e}")))?;
    c.quip_sets.next += 1;
    let id = c.quip_sets.next;
    c.quip_sets.running.push(Job { id, op, set, hosted, name: name.clone(), progress, rx });
    Ok(json!({"job": id, "op": op, "set": set, "name": name, "running": true}))
}

/// Land the transfers that are done.
pub fn poll(c: &mut Controller) {
    let mut i = 0;
    while i < c.quip_sets.running.len() {
        let lander = match c.quip_sets.running[i].rx.try_recv() {
            Ok(l) => l,
            Err(TryRecvError::Empty) => {
                i += 1;
                continue;
            }
            Err(TryRecvError::Disconnected) => Box::new(|_: &mut Controller| Err(err("failed", "the transfer stopped without an answer"))) as Lander,
        };
        let job = c.quip_sets.running.remove(i);
        let outcome = match lander(c) {
            Ok(v) => json!({"job": job.id, "op": job.op, "set": job.set, "ok": true, "result": v}),
            Err(e) => {
                c.report(&e);
                json!({"job": job.id, "op": job.op, "set": job.set, "ok": false, "error": crate::control::error_json(&e)})
            }
        };
        let f = &mut c.quip_sets.finished;
        f.push(outcome);
        if f.len() > FINISHED_KEPT {
            f.remove(0);
        }
    }
}

// ── commands ──────────────────────────────────────────────────────────────────

fn bad(message: impl Into<String>) -> CmdError {
    err("bad_params", message)
}

fn flag(params: &Value, key: &str, id: &str) -> Result<bool, CmdError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(Value::String(s)) if matches!(s.as_str(), "true" | "1" | "yes" | "on") => Ok(true),
        Some(Value::String(s)) if matches!(s.as_str(), "false" | "0" | "no" | "off") => Ok(false),
        Some(_) => Err(bad(format!("{id}: {key} must be true or false"))),
    }
}

/// A scratch file or folder in the data dir, for one transfer.
fn scratch(data_dir: &Path, what: &str) -> PathBuf {
    data_dir.join(format!("quip-{what}-{}", Uuid::new_v4()))
}

/// The linked set a command means (`set`, default current), its link, and the token of
/// its server (which must still be connected).
fn linked(c: &Controller, params: &Value, id: &str) -> Result<(usize, Hosted, String), CmdError> {
    let si = c.resolve_set(text(params, "set", id)?)?;
    let set = &c.store.library.sets[si];
    let hosted = set.hosted.clone().ok_or_else(|| err("not_linked", format!("“{}” isn't linked to a hosted set; open one (quip.sets.open) or upload it (quip.sets.upload)", set.name)))?;
    let token = token_for(&c.store.data_dir, &hosted.server)
        .map_err(|e| err("failed", e))?
        .ok_or_else(|| err("not_connected", super::not_connected_message(&hosted.server)))?;
    Ok((si, hosted, token))
}

fn set_index(c: &Controller, set: Uuid) -> Option<usize> {
    c.store.library.set_index(set)
}

/// Whether the set changed since its last pull or push, and its digest now.
fn changed(c: &Controller, si: usize, hosted: &Hosted) -> Result<(bool, String), CmdError> {
    let d = digest(&c.store, si).map_err(|e| err("failed", format!("Couldn't read “{}”: {e}", c.store.library.sets[si].name)))?;
    Ok((d != hosted.synced, d))
}

fn busy(c: &Controller, set: Uuid) -> Result<(), CmdError> {
    match c.quip_sets.for_set(set) {
        Some(j) => Err(err("busy", format!("“{}” is still being {}", j.name, match j.op { "push" | "upload" => "sent", _ => "downloaded" }))),
        None => Ok(()),
    }
}

/// `quip.sets.*` (src/commands.rs).
pub fn command(c: &mut Controller, id: &str, params: &Value) -> Result<Value, CmdError> {
    let res = match id {
        "quip.sets.list" => list_command(c, id, params),
        "quip.sets.status" => status_command(c, id, params),
        "quip.sets.open" => open_command(c, id, params),
        "quip.sets.pull" => pull_command(c, id, params),
        "quip.sets.push" => push_command(c, id, params),
        "quip.sets.upload" => upload_command(c, id, params),
        "quip.sets.unlink" => {
            let si = c.resolve_set(text(params, "set", id)?)?;
            let set = &mut c.store.library.sets[si];
            let was = set.hosted.take();
            let (sid, name) = (set.id, set.name.clone());
            if was.is_some() {
                c.store.mark_dirty();
                c.notify(format!("“{name}” is no longer linked to QuipClipper"));
            }
            Ok(json!({"set": sid, "name": name, "unlinked": was.is_some(), "server": was.as_ref().map(|h| &h.server), "id": was.as_ref().map(|h| &h.id)}))
        }
        _ => Err(err("unknown_command", format!("no command {id:?}"))),
    };
    if let Err(e) = &res {
        if !matches!(id, "quip.sets.list" | "quip.sets.status") {
            c.report(e);
        }
    }
    res
}

fn list_command(c: &mut Controller, id: &str, params: &Value) -> Result<Value, CmdError> {
    let (server, token) = super::clips::server_for(&c.store.data_dir, text(params, "server", id)?)?;
    let sets = if flag(params, "cached", id)? {
        cached(&server).ok_or_else(|| err("not_read", format!("QuipClipper at {server} hasn't been asked for its sets yet; list them without cached first")))?
    } else {
        list(&server, &token).map_err(|e| err("failed", super::sentence_case(&e)))?
    };
    let lib = &c.store.library;
    let linked: Vec<(usize, &Hosted)> = lib.sets.iter().enumerate().filter_map(|(i, s)| s.hosted.as_ref().filter(|h| h.server == server).map(|h| (i, h))).collect();
    let mut digests: HashMap<usize, bool> = HashMap::new();
    let mut local_changed = |si: usize, h: &Hosted| *digests.entry(si).or_insert_with(|| digest(&c.store, si).map(|d| d != h.synced).unwrap_or(true));
    let mut out = Vec::new();
    for s in &sets {
        let mut v = json!(s);
        match linked.iter().find(|(_, h)| h.id == s.id) {
            Some(&(si, h)) => {
                let ch = local_changed(si, h);
                let set = &lib.sets[si];
                v["local"] = json!({"set": set.id, "name": set.name, "revision": h.revision, "local_changed": ch});
                v["state"] = json!(state(ch, Some(s.revision), h.revision));
            }
            None => {
                v["local"] = Value::Null;
                v["state"] = json!("not_opened");
            }
        }
        out.push(v);
    }
    let gone: Vec<Value> = linked
        .iter()
        .filter(|(_, h)| !sets.iter().any(|s| s.id == h.id))
        .map(|&(si, h)| json!({"set": lib.sets[si].id, "name": lib.sets[si].name, "id": h.id, "revision": h.revision, "state": "gone"}))
        .collect();
    Ok(json!({"server": server, "sets": out, "count": sets.len(), "gone": gone, "jobs": c.quip_sets.json()}))
}

fn status_command(c: &mut Controller, id: &str, params: &Value) -> Result<Value, CmdError> {
    let (si, hosted, token) = linked(c, params, id)?;
    let sets = list(&hosted.server, &token).map_err(|e| err("failed", super::sentence_case(&e)))?;
    let remote = sets.iter().find(|s| s.id == hosted.id);
    let (ch, _) = changed(c, si, &hosted)?;
    let set = &c.store.library.sets[si];
    Ok(json!({
        "set": set.id, "name": set.name, "server": hosted.server, "id": hosted.id, "revision": hosted.revision,
        "server_revision": remote.map(|s| s.revision), "server_name": remote.map(|s| &s.name),
        "local_changed": ch, "state": state(ch, remote.map(|s| s.revision), hosted.revision),
        "jobs": c.quip_sets.json(),
    }))
}

/// The set's tiles with action targets in other sets: a pull loses those (D-315).
pub(crate) fn targets_elsewhere(c: &Controller, si: usize) -> usize {
    let set = &c.store.library.sets[si];
    let own = |t: &crate::model::Target| t.set.is_some_and(|s| s == set.id) || t.tile.is_some_and(|x| set.tiles.iter().any(|tt| tt.id == x));
    set.tiles.iter().filter_map(|t| t.action.as_ref()).flat_map(|a| &a.targets).filter(|t| !own(t)).count()
}

fn open_command(c: &mut Controller, id: &str, params: &Value) -> Result<Value, CmdError> {
    let hid = text(params, "id", id)?.map(str::trim).ok_or_else(|| bad("quip.sets.open: give the hosted set's id (quip.sets.list shows them)"))?.to_ascii_lowercase();
    if !is_id(&hid) {
        return Err(bad(format!("quip.sets.open: {hid:?} isn't a hosted set's id (16 hex characters)")));
    }
    let (server, token) = super::clips::server_for(&c.store.data_dir, text(params, "server", id)?)?;
    let again = flag(params, "again", id)?;
    let partial = flag(params, "partial", id)?;
    if !again {
        if let Some(set) = c.store.library.sets.iter().find(|s| s.hosted.as_ref().is_some_and(|h| h.server == server && h.id == hid)) {
            let (sid, name) = (set.id, set.name.clone());
            c.store.library.selected_set = Some(sid);
            c.notify(format!("“{name}” is open already"));
            return Ok(json!({"set": sid, "name": name, "server": server, "id": hid, "opened": false, "already": true}));
        }
        if c.quip_sets.for_hosted(&server, &hid).is_some() {
            return Err(err("busy", format!("Hosted set {hid} is being opened already")));
        }
    }
    let have = library_media(&c.store, None);
    let data_dir = c.store.data_dir.clone();
    let background = c.has_window;
    c.notify(format!("Opening hosted set {hid} from QuipClipper"));
    let (srv, tok, h) = (server.clone(), token, hid.clone());
    run_job(c, "open", None, Some((server, hid.clone())), hid.clone(), move |progress| {
        let got = download_set(&srv, &tok, &h, &data_dir, &have, progress);
        Box::new(move |c: &mut Controller| {
            let (remote, path) = got?;
            let guard = Scratch(path);
            let point = background.then(|| c.undo_point());
            let set = crate::model::SoundSet::named(remote.summary.name.clone());
            let sid = set.id;
            c.store.library.sets.push(set);
            let si = c.store.library.sets.len() - 1;
            let what = format!("open “{}”", remote.summary.name);
            let landed = land(c, si, guard, partial, &what);
            let r = match landed {
                Ok(r) => r,
                Err(e) => {
                    if let Some(i) = set_index(c, sid) {
                        c.store.library.sets.remove(i);
                    }
                    if point.is_some() {
                        c.drop_undo_point();
                    }
                    return Err(e);
                }
            };
            let si = set_index(c, sid).ok_or_else(|| err("failed", "the opened set went away"))?;
            let synced = synced_after(c, si, &r);
            c.store.library.sets[si].hosted = Some(Hosted { server: srv.clone(), id: h.clone(), revision: remote.summary.revision, synced });
            c.store.library.selected_set = Some(sid);
            c.store.mark_dirty();
            if let Some(p) = point {
                c.record_undo("Open from QuipClipper", p);
            }
            let name = c.store.library.sets[si].name.clone();
            report_skipped(c, &name, &r.skipped, "Opened");
            Ok(json!({
                "set": sid, "name": name, "server": srv, "id": h, "revision": remote.summary.revision, "tiles": r.tiles,
                "opened": true, "skipped": r.skipped, "theme": theme_json(&r),
            }))
        })
    })
}

/// Put a downloaded hosted set (pack folder or set file) into the set at `si` with
/// [`crate::setfile::replace`], keeping the download until its clips are in. Tiles that
/// couldn't come in refuse it with code `incomplete`, naming them, unless `partial`.
fn land(c: &mut Controller, si: usize, guard: Scratch, partial: bool, what: &str) -> Result<crate::setfile::Replaced, CmdError> {
    let r = crate::setfile::replace(&mut c.store, &guard.0, si, partial, &pack_hash, &|s: &Store, f: &str| file_hash(&s.media_dir.join(f)).ok())
        .map_err(|e| err("failed", format!("Couldn't {what}: {e:#}")))?;
    c.store.keep_until_imported(guard);
    if !r.applied {
        return Err(err(
            "incomplete",
            format!("Couldn't {what}: {} of its tiles can't be read here ({}); nothing was changed. Give partial to take the rest", r.skipped.len(), names(&r.skipped)),
        ));
    }
    c.store.finish_imports();
    c.settle();
    Ok(r)
}

fn names(list: &[String]) -> String {
    let quoted: Vec<String> = list.iter().take(10).map(|n| format!("“{n}”")).collect();
    let more = list.len().saturating_sub(10);
    if more > 0 { format!("{} and {more} more", quoted.join(", ")) } else { quoted.join(", ") }
}

/// The digest to record as `synced` after an open or pull: the set's own, unless tiles of
/// the server's copy are missing here (skipped, or their clip didn't arrive), when it is
/// left empty so the set never reads as in step with it (D-321).
fn synced_after(c: &Controller, si: usize, r: &crate::setfile::Replaced) -> String {
    let set = &c.store.library.sets[si];
    let lost = set.tiles.iter().any(|t| t.file.as_deref().is_some_and(|f| !c.store.media_dir.join(f).is_file()));
    if !r.skipped.is_empty() || lost {
        return String::new();
    }
    digest(&c.store, si).unwrap_or_default()
}

fn report_skipped(c: &mut Controller, name: &str, skipped: &[String], verb: &str) {
    if !skipped.is_empty() {
        c.notify_error(format!("{verb} “{name}” without {} tile{} that can't be read here: {}", skipped.len(), if skipped.len() == 1 { "" } else { "s" }, names(skipped)));
    }
}

fn theme_json(r: &crate::setfile::Replaced) -> Value {
    match &r.theme {
        None => Value::Null,
        Some(Ok(t)) => json!({"id": t.theme.id, "name": t.theme.name, "used": false}),
        Some(Err(e)) => json!({"error": e}),
    }
}

/// A scratch file or folder, removed when dropped (kept until the import copied its clips).
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        if self.0.as_os_str().is_empty() {
            // Handed on (export_one).
        } else if self.0.is_dir() {
            std::fs::remove_dir_all(&self.0).ok();
        } else {
            std::fs::remove_file(&self.0).ok();
        }
    }
}

/// Read a hosted set and fetch it into a scratch pack folder (or, with a theme, a set
/// file). `Err` with code `gone` when the server has no such set.
fn download_set(server: &str, token: &str, id: &str, data_dir: &Path, have: &HashMap<String, PathBuf>, progress: &Progress) -> Result<(Remote, PathBuf), CmdError> {
    let failed = |e: String| err("failed", super::sentence_case(&e));
    let remote = fetch(server, token, id).map_err(failed)?.ok_or_else(|| err("gone", format!("QuipClipper at {server} has no hosted set {id} any more")))?;
    let r = if remote.has_theme() {
        let file = scratch(data_dir, "set").with_extension(crate::setfile::EXTENSION);
        fetch_lsset(server, token, id, &file, remote.summary.bytes, progress).map(|()| file)
    } else {
        let dir = scratch(data_dir, "set");
        fetch_pack(server, token, &remote, &dir, have, progress).map(|()| dir.clone()).inspect_err(|_| {
            std::fs::remove_dir_all(&dir).ok();
        })
    };
    let path = r.map_err(|e| failed(format!("couldn't download “{}”: {e}", remote.summary.name)))?;
    Ok((remote, path))
}

fn pull_command(c: &mut Controller, id: &str, params: &Value) -> Result<Value, CmdError> {
    let (si, hosted, token) = linked(c, params, id)?;
    let discard = flag(params, "discard", id)?;
    let partial = flag(params, "partial", id)?;
    let set = &c.store.library.sets[si];
    let (sid, name) = (set.id, set.name.clone());
    if set.locked {
        return Err(err("locked", format!("“{name}” is locked: unlock it first (set.unlock, or the lock in its settings)")));
    }
    busy(c, sid)?;
    let (ch, _) = changed(c, si, &hosted)?;
    if ch && !discard {
        return Err(local_changes(&name, false));
    }
    let lost = targets_elsewhere(c, si);
    let have = library_media(&c.store, Some(si));
    let data_dir = c.store.data_dir.clone();
    let background = c.has_window;
    c.notify(format!("Pulling “{name}” from QuipClipper"));
    let key = Some((hosted.server.clone(), hosted.id.clone()));
    run_job(c, "pull", Some(sid), key, name.clone(), move |progress| {
        // Already at the server's revision with nothing to replace: nothing to fetch.
        let current = list(&hosted.server, &token).ok().and_then(|l| l.into_iter().find(|s| s.id == hosted.id));
        let got = if current.as_ref().is_some_and(|s| s.revision == hosted.revision) && !ch {
            Ok(None)
        } else {
            download_set(&hosted.server, &token, &hosted.id, &data_dir, &have, progress).map(Some)
        };
        Box::new(move |c: &mut Controller| {
            let Some((remote, path)) = got? else {
                c.notify(format!("“{name}” is in step with QuipClipper"));
                return Ok(json!({"set": sid, "name": name, "pulled": false, "revision": hosted.revision, "state": "in_step"}));
            };
            let guard = Scratch(path);
            let si = set_index(c, sid).filter(|&i| c.store.library.sets[i].hosted.as_ref() == Some(&hosted)).ok_or_else(|| err("failed", format!("“{name}” was removed, unlinked or pulled meanwhile; nothing pulled")))?;
            if c.store.library.sets[si].locked {
                return Err(err("locked", format!("“{name}” was locked meanwhile; nothing pulled")));
            }
            // Edits made while it downloaded are local changes too.
            if !discard && changed(c, si, &hosted)?.0 {
                return Err(local_changes(&name, true));
            }
            let point = background.then(|| c.undo_point());
            let r = match land(c, si, guard, partial, &format!("pull “{name}”")) {
                Ok(r) => r,
                Err(e) => {
                    if point.is_some() {
                        c.drop_undo_point();
                    }
                    return Err(e);
                }
            };
            let synced = synced_after(c, si, &r);
            let set = &mut c.store.library.sets[si];
            set.hosted = Some(Hosted { synced, revision: remote.summary.revision, ..hosted.clone() });
            let now = set.name.clone();
            c.store.mark_dirty();
            if let Some(p) = point {
                c.record_undo("Pull from QuipClipper", p);
            }
            if r.skipped.is_empty() {
                c.notify(format!("Pulled “{now}” from QuipClipper (revision {})", remote.summary.revision));
            }
            report_skipped(c, &now, &r.skipped, "Pulled");
            Ok(json!({
                "set": sid, "name": now, "pulled": true, "revision": remote.summary.revision, "tiles": r.tiles, "kept": r.kept,
                "discarded": ch, "targets_lost": lost, "skipped": r.skipped, "theme": theme_json(&r),
            }))
        })
    })
}

fn local_changes(name: &str, meanwhile: bool) -> CmdError {
    let when = if meanwhile { "was changed while it downloaded" } else { "has changes since it was last pulled or pushed" };
    err("local_changes", format!("“{name}” {when}; pull with discard to replace them with QuipClipper's copy, or push them first"))
}

/// Export the set at `si` alone to a scratch set file, with its digest as it goes. Tiles
/// whose audio is missing here would vanish from the server's copy: refused with code
/// `missing_audio`, naming them, unless `partial`.
fn export_one(c: &mut Controller, si: usize, partial: bool) -> Result<(PathBuf, String, Vec<String>), CmdError> {
    let name = c.store.library.sets[si].name.clone();
    let file = scratch(&c.store.data_dir, "push").with_extension(crate::setfile::EXTENSION);
    let out = crate::setfile::export(&mut c.store, &[si], &file).map_err(|e| err("failed", format!("Couldn't export “{name}”: {e:#}")))?;
    let mut guard = Scratch(file);
    missing_audio(&name, &out.skipped, partial)?;
    let d = digest(&c.store, si).map_err(|e| err("failed", e))?;
    Ok((std::mem::take(&mut guard.0), d, out.skipped))
}

/// Tiles left out for missing audio refuse a send with code `missing_audio`, naming them,
/// unless `partial`.
fn missing_audio(name: &str, skipped: &[String], partial: bool) -> Result<(), CmdError> {
    if skipped.is_empty() || partial {
        return Ok(());
    }
    let titles: Vec<String> = skipped.iter().map(|s| s.split_once(" / ").map_or(s.as_str(), |(_, t)| t).to_owned()).collect();
    Err(err(
        "missing_audio",
        format!("{} tile{} of “{name}” ha{} no audio here ({}); nothing was sent. Give partial to send the set without them", titles.len(), if titles.len() == 1 { "" } else { "s" }, if titles.len() == 1 { "s" } else { "ve" }, names(&titles)),
    ))
}

/// What a push of the set at `si` sends (D-338), checked as [`export_one`] checks an
/// export (imports done, something to send, missing audio) but nothing written yet: its
/// hosted form, and with a user theme in use the set file's contents with the theme.
fn prepare(c: &mut Controller, si: usize, partial: bool) -> Result<(Outgoing, Vec<String>), CmdError> {
    let name = c.store.library.sets[si].name.clone();
    let failed = |e: String| err("failed", format!("Couldn't export “{name}”: {e}"));
    crate::setfile::ready(&mut c.store).map_err(|e| failed(format!("{e:#}")))?;
    let form = form(&c.store, si).map_err(failed)?;
    if form.built.tiles_written == 0 {
        return Err(failed("there is nothing to export: no tile has its audio".into()));
    }
    missing_audio(&name, &form.built.skipped, partial)?;
    let skipped = form.built.skipped.clone();
    // A user theme travels only in a set file.
    let themed = match crate::setfile::user_theme(&c.store) {
        Some(_) => Some(crate::setfile::build(&c.store, &[si], true).map_err(|e| failed(format!("{e:#}")))?),
        None => None,
    };
    Ok((Outgoing { form, themed, data_dir: c.store.data_dir.clone() }, skipped))
}

/// The size caps, as error `too_big`.
fn check_caps(c: &Controller, si: usize, verb: &str) -> Result<(), CmdError> {
    caps(&c.store, si).map_err(|e| err("too_big", format!("Couldn't {verb} “{}”: {e}", c.store.library.sets[si].name)))
}

/// `confirmed: true`: the window's "first time sending sets to this server" prompt was
/// answered yes; remembered beside the server's token (D-323), so it isn't asked again.
/// Recorded when the transfer lands and only if some of the set really went to the
/// server (D-340): not for a busy set, one with nothing to push, one refused for missing
/// audio or size, or a push refused as stale or gone before it sent anything. A failure
/// to record it is a notice; the transfer stands.
fn confirmed(c: &mut Controller, confirm: bool, server: &str) {
    if confirm {
        if let Err(e) = super::confirm_sets(&c.store.data_dir, server) {
            c.notify_error(format!("Couldn't remember that sending sets to {server} was confirmed: {e}"));
        }
    }
}

fn push_command(c: &mut Controller, id: &str, params: &Value) -> Result<Value, CmdError> {
    let (si, hosted, token) = linked(c, params, id)?;
    let overwrite = flag(params, "overwrite", id)?;
    let confirm = flag(params, "confirmed", id)?;
    let set = &c.store.library.sets[si];
    let (sid, name) = (set.id, set.name.clone());
    busy(c, sid)?;
    check_caps(c, si, "push")?;
    let (ch, _) = changed(c, si, &hosted)?;
    if !ch && !overwrite {
        c.notify(format!("“{name}” has nothing to push"));
        return Ok(json!({"set": sid, "name": name, "pushed": false, "revision": hosted.revision, "warnings": []}));
    }
    let (out, left_out) = prepare(c, si, flag(params, "partial", id)?)?;
    let synced = out.form.digest.clone();
    c.notify(format!("Pushing “{name}” to QuipClipper"));
    run_job(c, "push", Some(sid), Some((hosted.server.clone(), hosted.id.clone())), name.clone(), move |progress| {
        let r = push(&hosted.server, &token, &hosted.id, hosted.revision, overwrite, &out, progress);
        drop(out);
        Box::new(move |c: &mut Controller| {
            let p = r.map_err(|e| err("failed", format!("Couldn't push “{name}”: {e}")))?;
            if p.bytes > 0 {
                confirmed(c, confirm, &hosted.server);
            }
            let base = p.base;
            match p.sent {
                Sent::Conflict { revision } => Err(err(
                    "conflict",
                    format!(
                        "QuipClipper's copy of “{name}” changed (revision {}; yours is from {}). Push with overwrite to replace it, or pull with discard to take it",
                        revision.map_or_else(|| "newer".to_owned(), |r| r.to_string()),
                        hosted.revision
                    ),
                )),
                Sent::Gone => Err(err("gone", format!("QuipClipper at {} has no hosted set {} any more; upload “{name}” as a new one (quip.sets.upload)", hosted.server, hosted.id))),
                Sent::Done { summary, warnings } => {
                    let still = set_index(c, sid).filter(|&i| c.store.library.sets[i].hosted.as_ref().is_some_and(|h| h.id == hosted.id && h.server == hosted.server));
                    if let Some(si) = still {
                        c.store.library.sets[si].hosted = Some(Hosted { revision: summary.revision, synced, ..hosted.clone() });
                        c.store.mark_dirty();
                    }
                    let note = format!("Pushed “{name}” to QuipClipper (revision {})", summary.revision);
                    if warnings.is_empty() {
                        c.notify(note);
                    } else {
                        c.notify_error(format!("{note}: {}", warnings.join("; ")));
                    }
                    Ok(json!({
                        "set": sid, "name": name, "pushed": true, "revision": summary.revision, "base_revision": base, "overwrote": base != hosted.revision,
                        "warnings": warnings, "left_out": left_out,
                        "mode": p.mode, "whole_because": p.whole_because, "media_sent": p.media_sent, "media_held": p.media_held, "bytes_sent": p.bytes,
                    }))
                }
            }
        })
    })
}

fn upload_command(c: &mut Controller, id: &str, params: &Value) -> Result<Value, CmdError> {
    let si = c.resolve_set(text(params, "set", id)?)?;
    let (server, token) = super::clips::server_for(&c.store.data_dir, text(params, "server", id)?)?;
    let given = text(params, "name", id)?.map(|n| super::check_name(n, "name", 80)).transpose().map_err(bad)?;
    let confirm = flag(params, "confirmed", id)?;
    let set = &c.store.library.sets[si];
    let (sid, name) = (set.id, set.name.clone());
    busy(c, sid)?;
    check_caps(c, si, "upload")?;
    let (file, synced, left_out) = export_one(c, si, flag(params, "partial", id)?)?;
    c.notify(format!("Uploading “{name}” to QuipClipper"));
    run_job(c, "upload", Some(sid), None, name.clone(), move |progress| {
        let guard = Scratch(file);
        let r = upload(&server, &token, &guard.0, given.as_deref(), progress);
        drop(guard);
        Box::new(move |c: &mut Controller| {
            let r = r.map_err(|e| err("failed", format!("Couldn't upload “{name}”: {e}")))?;
            let Sent::Done { summary, warnings } = r else {
                return Err(err("failed", format!("Couldn't upload “{name}”: the server didn't keep it")));
            };
            confirmed(c, confirm, &server);
            if let Some(si) = set_index(c, sid) {
                c.store.library.sets[si].hosted = Some(Hosted { server: server.clone(), id: summary.id.clone(), revision: summary.revision, synced });
                c.store.mark_dirty();
            }
            let note = format!("Uploaded “{name}” to QuipClipper as “{}”", summary.name);
            if warnings.is_empty() {
                c.notify(note);
            } else {
                c.notify_error(format!("{note}: {}", warnings.join("; ")));
            }
            Ok(json!({"set": sid, "name": name, "server": server, "id": summary.id, "server_name": summary.name, "revision": summary.revision, "warnings": warnings, "left_out": left_out}))
        })
    })
}

#[cfg(test)]
pub(crate) mod tests;
