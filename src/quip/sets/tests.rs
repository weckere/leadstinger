//! Hosted sets against a mock QuipClipper that keeps sets as its docs/API.md "Hosted sets"
//! says: unpacked, media by content hash, a revision per change, 409 for a stale base,
//! the list's ETag.

use super::*;
use crate::quip::tests::{controller, response};
use std::io::{BufRead, BufReader, Cursor};
use std::net::TcpListener;
use std::time::{Duration, Instant};

/// A request as the mock saw it.
#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    headers: Vec<String>,
    body: Vec<u8>,
}

impl Req {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find_map(|h| {
            let (k, v) = h.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim())
        })
    }
}

/// One set the mock keeps.
#[derive(Clone)]
struct Kept {
    id: String,
    name: String,
    revision: u64,
    manifest: Value,
    media: HashMap<String, Vec<u8>>,
    /// The set file as it was sent, for `/lsset`.
    lsset: Vec<u8>,
}

#[derive(Default)]
pub(crate) struct State {
    sets: Vec<Kept>,
    /// Raised by every change, for the list's ETag.
    version: u64,
    made: u64,
    /// Serve media with the wrong bytes.
    corrupt: bool,
    /// What the next upload or replace warns about.
    warn: Option<String>,
    /// Answer a replace with a body that isn't JSON (after making the change).
    garble: bool,
    /// Every request: "METHOD path" and "304" for each revalidated list.
    pub(crate) log: Vec<String>,
    /// Hold each answer to `GET /api/sets` (worked out when it was asked) until cleared.
    pub(crate) hold_lists: bool,
    /// Hold each answer to a `PUT` (a push) until cleared.
    pub(crate) hold_puts: bool,
    /// Hold each answer to `GET /api/sets/{id}` (what a push asks first) until cleared.
    pub(crate) hold_set_reads: bool,
    /// Act as a server without `POST …/media` and `PUT …/manifest` (404, as for any
    /// route it doesn't have).
    old_server: bool,
    /// The same, answered 405 (the route exists for another method).
    not_allowed: bool,
    /// Answer `POST …/media` with a 500.
    fail_media: bool,
    /// Name what `POST …/media` got by another hash than its content's.
    misname: bool,
    /// Delete the set when a request to this endpoint (`media` or `manifest`) arrives.
    vanish: Option<&'static str>,
    /// Before answering the next manifest write, change the set as another editor would.
    pub(crate) sneak: bool,
}

/// Remove a hosted set from the mock, as if deleted on the server.
pub(crate) fn drop_hosted(state: &Shared, id: &str) {
    let mut s = state.lock().unwrap();
    s.sets.retain(|k| k.id != id);
    s.version += 1;
}

pub(crate) type Shared = Arc<Mutex<State>>;

fn summary(k: &Kept) -> Value {
    let bytes: usize = k.media.values().map(Vec::len).sum();
    json!({"id": k.id, "name": k.name, "revision": k.revision, "created": "2026-12-11T18:32:04Z", "updated": "2026-12-11T18:32:04Z",
           "tiles": k.manifest["sets"][0]["tiles"].as_array().map_or(0, Vec::len), "bytes": bytes, "format": "leadstinger-set", "version": 3})
}

fn json_answer(status: &str, v: Value) -> Vec<u8> {
    response(status, "Content-Type: application/json\r\n", v.to_string().as_bytes())
}

/// Unpack a set file as the server does: its one set, media renamed by content hash.
fn take_in(body: &[u8]) -> Result<(Value, HashMap<String, Vec<u8>>), String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(body)).map_err(|e| e.to_string())?;
    let mut read = |name: &str| -> Result<Vec<u8>, String> {
        let mut e = zip.by_name(name).map_err(|e| format!("{name}: {e}"))?;
        let mut out = Vec::new();
        e.read_to_end(&mut out).map_err(|e| e.to_string())?;
        Ok(out)
    };
    let mut manifest: Value = serde_json::from_slice(&read("manifest.json")?).map_err(|e| e.to_string())?;
    let mut media = HashMap::new();
    for t in manifest["sets"][0]["tiles"].as_array_mut().into_iter().flatten() {
        for key in ["file", "picture"] {
            let Some(f) = t[key].as_str().filter(|f| !f.is_empty()).map(str::to_owned) else { continue };
            let bytes = read(&f)?;
            let ext = f.rsplit('.').next().unwrap_or("bin").to_ascii_lowercase();
            let name = format!("{}.{ext}", hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref()));
            t[key] = json!(format!("media/{name}"));
            media.insert(name, bytes);
        }
    }
    manifest["app"] = json!("QuipClipper");
    // A set file's name is cut to 80 characters, as QuipClipper's `_name_of` does.
    let name: String = manifest["sets"][0]["name"].as_str().unwrap_or("").trim().chars().take(80).collect();
    manifest["sets"][0]["name"] = json!(if name.trim().is_empty() { "Set".to_owned() } else { name.trim().to_owned() });
    Ok((manifest, media))
}

/// A mock QuipClipper keeping hosted sets; its token is `tok`.
pub(crate) fn mock() -> (String, Shared) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let state: Shared = Arc::default();
    let st = state.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let st = st.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).ok();
                let mut headers = Vec::new();
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
                        break;
                    }
                    headers.push(line.trim().to_owned());
                }
                let mut parts = first.split_whitespace();
                let (method, path) = (parts.next().unwrap_or("").to_owned(), parts.next().unwrap_or("").to_owned());
                let mut req = Req { method, path, headers, body: Vec::new() };
                let len: usize = req.header("content-length").and_then(|l| l.parse().ok()).unwrap_or(0);
                req.body = vec![0; len];
                reader.read_exact(&mut req.body).ok();
                let out = handle(&mut st.lock().unwrap(), &req);
                let one_set = req.method == "GET" && req.path.starts_with("/api/sets/") && req.path.matches('/').count() == 3;
                let held = |s: &State| (req.method == "GET" && req.path == "/api/sets" && s.hold_lists) || (req.method == "PUT" && s.hold_puts) || (one_set && s.hold_set_reads);
                while held(&st.lock().unwrap()) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                stream.write_all(&out).ok();
            });
        }
    });
    (base, state)
}

fn handle(s: &mut State, r: &Req) -> Vec<u8> {
    s.log.push(format!("{} {}", r.method, r.path));
    if r.header("x-api-key") != Some("tok") {
        return json_answer("401 Unauthorized", json!({"detail": "bad token"}));
    }
    let (path, query) = r.path.split_once('?').unwrap_or((&r.path, ""));
    let param = |k: &str| url::form_urlencoded::parse(query.as_bytes()).find(|(n, _)| n == k).map(|(_, v)| v.into_owned());
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let etag = format!("\"v{}\"", s.version);
    let find = |s: &State, id: &str| s.sets.iter().position(|k| k.id == id);
    match (r.method.as_str(), parts.as_slice()) {
        ("GET", ["api", "sets"]) => {
            if r.header("if-none-match") == Some(etag.as_str()) {
                s.log.push("304".into());
                return response("304 Not Modified", &format!("ETag: {etag}\r\n"), b"");
            }
            let mut sets: Vec<&Kept> = s.sets.iter().collect();
            sets.sort_by(|a, b| a.name.cmp(&b.name));
            let body = json!({"sets": sets.iter().map(|k| summary(k)).collect::<Vec<_>>(), "etag": etag.trim_matches('"')});
            response("200 OK", &format!("Content-Type: application/json\r\nETag: {etag}\r\n"), body.to_string().as_bytes())
        }
        ("POST", ["api", "sets"]) => match take_in(&r.body) {
            Ok((mut manifest, media)) => {
                s.made += 1;
                let id = format!("{:016x}", 0xabc0 + s.made);
                let name = param("name").unwrap_or_else(|| manifest["sets"][0]["name"].as_str().unwrap_or("Set").to_owned());
                manifest["sets"][0]["name"] = json!(name);
                let k = Kept { id, name, revision: 1, manifest, media, lsset: r.body.clone() };
                let reply = json!({"sets": [summary(&k)], "warnings": s.warn.take().into_iter().collect::<Vec<_>>()});
                s.sets.push(k);
                s.version += 1;
                json_answer("200 OK", reply)
            }
            Err(e) => json_answer("422 Unprocessable Entity", json!({"detail": e})),
        },
        ("GET", ["api", "sets", id]) => match find(s, id) {
            Some(i) => {
                let k = &s.sets[i];
                let mut v = summary(k);
                v["manifest"] = k.manifest.clone();
                v["media"] = json!(k.media.iter().map(|(n, b)| json!({"name": n, "size": b.len()})).collect::<Vec<_>>());
                json_answer("200 OK", v)
            }
            None => json_answer("404 Not Found", json!({"detail": "no such set"})),
        },
        ("PUT", ["api", "sets", id]) => {
            let Some(i) = find(s, id) else { return json_answer("404 Not Found", json!({"detail": "no such set"})) };
            let base: Option<u64> = param("base_revision").and_then(|b| b.parse().ok());
            let now = s.sets[i].revision;
            if base != Some(now) {
                return json_answer("409 Conflict", json!({"detail": format!("Set {id} is at revision {now}, not {}", base.unwrap_or(0)), "revision": now}));
            }
            match take_in(&r.body) {
                Ok((manifest, media)) => {
                    let k = &mut s.sets[i];
                    k.name = manifest["sets"][0]["name"].as_str().unwrap_or("Set").to_owned();
                    (k.manifest, k.media, k.lsset, k.revision) = (manifest, media, r.body.clone(), now + 1);
                    let reply = json!({"sets": [summary(k)], "warnings": s.warn.take().into_iter().collect::<Vec<_>>()});
                    s.version += 1;
                    if s.garble {
                        return response("200 OK", "Content-Type: text/html\r\n", b"<html>proxy says hi</html>");
                    }
                    json_answer("200 OK", reply)
                }
                Err(e) => json_answer("422 Unprocessable Entity", json!({"detail": e})),
            }
        }
        (m, ["api", "sets", id, what @ ("media" | "manifest")]) if m != "GET" && s.vanish == Some(*what) => {
            s.sets.retain(|k| k.id != *id);
            s.version += 1;
            json_answer("404 Not Found", json!({"detail": "no such set"}))
        }
        (m, ["api", "sets", _, "media" | "manifest"]) if s.old_server && m != "GET" => {
            json_answer("404 Not Found", json!({"detail": "Not Found"}))
        }
        (m, ["api", "sets", _, "media" | "manifest"]) if s.not_allowed && m != "GET" => {
            json_answer("405 Method Not Allowed", json!({"detail": "Method Not Allowed"}))
        }
        ("POST", ["api", "sets", id, "media"]) => {
            let Some(i) = find(s, id) else { return json_answer("404 Not Found", json!({"detail": "no such set"})) };
            if s.fail_media {
                return json_answer("500 Internal Server Error", json!({"detail": "disk full"}));
            }
            let ext = param("ext").unwrap_or_else(|| "bin".into());
            let hashed = if s.misname { [r.body.as_slice(), b"x"].concat() } else { r.body.clone() };
            let name = format!("{}.{ext}", hex(ring::digest::digest(&ring::digest::SHA256, &hashed).as_ref()));
            s.sets[i].media.insert(name.clone(), r.body.clone());
            json_answer("200 OK", json!({"media": name, "file": format!("media/{name}"), "size": r.body.len(), "sha256": name.split('.').next()}))
        }
        ("PUT", ["api", "sets", id, "manifest"]) => {
            let Some(i) = find(s, id) else { return json_answer("404 Not Found", json!({"detail": "no such set"})) };
            if std::mem::take(&mut s.sneak) {
                // Another editor's write: a new revision, and the media it doesn't name gone.
                let k = &mut s.sets[i];
                k.revision += 1;
                let keep = manifest_media(&k.manifest).unwrap_or_default();
                k.media.retain(|n, _| keep.contains(n));
                s.version += 1;
            }
            let base: Option<u64> = param("base_revision").and_then(|b| b.parse().ok());
            let now = s.sets[i].revision;
            if base != Some(now) {
                return json_answer("409 Conflict", json!({"detail": format!("Set {id} is at revision {now}, not {}", base.unwrap_or(0)), "revision": now}));
            }
            let Ok(manifest) = serde_json::from_slice::<Value>(&r.body) else { return json_answer("422 Unprocessable Entity", json!({"detail": "not JSON"})) };
            // QuipClipper's check_name: a manifest's name is 1 to 80 characters, trimmed.
            let n = manifest["sets"][0]["name"].as_str().unwrap_or("").trim().chars().count();
            if !(1..=80).contains(&n) {
                return json_answer("422 Unprocessable Entity", json!({"detail": "name must be 1 to 80 characters"}));
            }
            let named = match manifest_media(&manifest) {
                Ok(n) => n,
                Err(e) => return json_answer("422 Unprocessable Entity", json!({"detail": e})),
            };
            if let Some(n) = named.iter().find(|n| !s.sets[i].media.contains_key(*n)) {
                return json_answer("422 Unprocessable Entity", json!({"detail": format!("the set has no media/{n}; upload it first")}));
            }
            let k = &mut s.sets[i];
            k.name = manifest["sets"][0]["name"].as_str().unwrap_or("Set").to_owned();
            k.media.retain(|n, _| named.contains(n));
            (k.manifest, k.revision, k.lsset) = (manifest, now + 1, Vec::new());
            let reply = summary(k);
            s.version += 1;
            if s.garble {
                return response("200 OK", "Content-Type: text/html\r\n", b"<html>proxy says hi</html>");
            }
            json_answer("200 OK", reply)
        }
        ("GET", ["api", "sets", id, "media", name]) => match find(s, id).and_then(|i| s.sets[i].media.get(*name)) {
            Some(b) if s.corrupt => response("200 OK", "Content-Type: audio/wav\r\n", &b.iter().rev().copied().collect::<Vec<u8>>()),
            Some(b) => response("200 OK", "Content-Type: audio/wav\r\n", b),
            None => json_answer("404 Not Found", json!({"detail": "no such media"})),
        },
        ("GET", ["api", "sets", id, "lsset"]) => match find(s, id) {
            Some(i) => response("200 OK", "Content-Type: application/x-leadstinger-set\r\n", &s.sets[i].lsset),
            None => json_answer("404 Not Found", json!({"detail": "no such set"})),
        },
        _ => json_answer("404 Not Found", json!({"detail": "Not Found"})),
    }
}

/// A controller connected to the mock, with a set `name` of tones (one per frequency).
pub(crate) fn with_set(base: &str, name: &str, freqs: &[f32]) -> (Controller, PathBuf) {
    let (mut c, root) = controller();
    // As the CLI runs it: each transfer waits (a window's run as jobs).
    c.has_window = false;
    c.execute("quip.connect", json!({"url": base, "token": "tok", "check": false})).unwrap();
    c.execute("set.create", json!({"name": name})).unwrap();
    let paths: Vec<PathBuf> = freqs
        .iter()
        .map(|hz| {
            let p = root.join(format!("Tone {hz}.wav"));
            crate::wav::write_tone(&p, 8000, 0.5, &[*hz], 0.3).unwrap();
            p
        })
        .collect();
    if !paths.is_empty() {
        c.execute("tile.add", json!({"paths": paths, "set": name})).unwrap();
    }
    c.store.finish_imports();
    (c, root)
}

/// A controller connected to the mock with nothing of its own.
pub(crate) fn empty(base: &str) -> (Controller, PathBuf) {
    let (mut c, root) = controller();
    c.has_window = false;
    c.execute("quip.connect", json!({"url": base, "token": "tok", "check": false})).unwrap();
    (c, root)
}

pub(crate) fn set_named<'a>(c: &'a Controller, name: &str) -> &'a crate::model::SoundSet {
    c.store.library.sets.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("no set {name}"))
}

pub(crate) fn title(c: &mut Controller, set: &str, n: usize, to: &str) {
    let tile = set_named(c, set).tiles[n].id;
    c.execute("tile.set", json!({"tile": tile.to_string(), "title": to})).unwrap();
}

#[test]
fn upload_open_push_pull_and_conflict_round_trip() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0, 660.0]);

    // Nothing hosted yet; the list is revalidated with its ETag.
    let l = a.execute("quip.sets.list", json!({})).unwrap();
    assert_eq!((l["count"].as_u64(), l["server"].as_str()), (Some(0), Some(base.as_str())));
    a.execute("quip.sets.list", json!({})).unwrap();
    assert!(state.lock().unwrap().log.contains(&"304".to_owned()), "the second look sent If-None-Match");
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap_err().code, "not_linked");

    // Upload: linked, in step, the server's warning passed on.
    state.lock().unwrap().warn = Some("1 action target pointed into another set and was dropped".into());
    let up = a.execute("quip.sets.upload", json!({"set": "Stage"})).unwrap();
    let hid = up["id"].as_str().unwrap().to_owned();
    assert!(is_id(&hid), "{up}");
    assert_eq!((up["revision"].as_u64(), up["warnings"][0].as_str().map(|w| w.contains("dropped"))), (Some(1), Some(true)));
    let link = set_named(&a, "Stage").hosted.clone().unwrap();
    assert_eq!((link.server.as_str(), link.id.as_str(), link.revision), (base.as_str(), hid.as_str(), 1));
    let l = a.execute("quip.sets.list", json!({})).unwrap();
    assert_eq!((l["sets"][0]["state"].as_str(), l["sets"][0]["local"]["name"].as_str()), (Some("in_step"), Some("Stage")));
    // Nothing changed: a push sends nothing.
    let n = state.lock().unwrap().log.len();
    assert_eq!(a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap()["pushed"], false);
    assert_eq!(state.lock().unwrap().log.len(), n);

    // Another library opens it: a linked set with the same tiles; again selects it.
    let (mut b, rb) = empty(&base);
    let l = b.execute("quip.sets.list", json!({})).unwrap();
    assert_eq!(l["sets"][0]["state"], "not_opened");
    let o = b.execute("quip.sets.open", json!({"id": hid})).unwrap();
    assert_eq!((o["opened"].as_bool(), o["tiles"].as_u64(), o["name"].as_str()), (Some(true), Some(2), Some("Stage")), "{o}");
    assert_eq!(b.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    assert_eq!(b.execute("quip.sets.open", json!({"id": hid})).unwrap()["already"], true);
    assert!(state.lock().unwrap().log.iter().any(|l| l.contains("/media/")), "fetched by hash");
    assert!(!state.lock().unwrap().log.iter().any(|l| l.ends_with("/lsset")), "no theme: no set file");

    // b renames a tile and pushes: revision 2; a sees the server newer and pulls.
    title(&mut b, "Stage", 0, "Doorbell");
    assert_eq!(b.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "local_changes");
    let p = b.execute("quip.sets.push", json!({"set": "Stage"})).unwrap();
    assert_eq!((p["pushed"].as_bool(), p["revision"].as_u64()), (Some(true), Some(2)));
    assert_eq!(b.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "server_newer");
    let (sid, kept_tile) = (set_named(&a, "Stage").id, set_named(&a, "Stage").tiles[1].id);
    let place = a.store.library.set_index(sid);
    let pulled = a.execute("quip.sets.pull", json!({"set": "Stage"})).unwrap();
    assert_eq!((pulled["pulled"].as_bool(), pulled["revision"].as_u64(), pulled["tiles"].as_u64(), pulled["kept"].as_u64()), (Some(true), Some(2), Some(2), Some(1)), "{pulled}");
    let set = set_named(&a, "Stage");
    assert_eq!((set.id, a.store.library.set_index(sid)), (sid, place), "same set, same place");
    assert_eq!(set.tiles[0].title, "Doorbell");
    assert_eq!(set.tiles[1].id, kept_tile, "the unchanged tile keeps its id");
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    // Pull is one undo step; undo leaves the link at the pulled revision.
    a.execute("edit.undo", json!({})).unwrap();
    assert_ne!(set_named(&a, "Stage").tiles[0].title, "Doorbell");
    assert_eq!(set_named(&a, "Stage").hosted.as_ref().unwrap().revision, 2);
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "local_changes");
    a.execute("edit.redo", json!({})).unwrap();
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    // In step: a pull fetches nothing.
    assert_eq!(a.execute("quip.sets.pull", json!({"set": "Stage"})).unwrap()["pulled"], false);

    // Both change: a's push is refused with both revisions, nothing sent; overwrite wins.
    title(&mut a, "Stage", 1, "Applause");
    title(&mut b, "Stage", 1, "Cheers");
    b.execute("quip.sets.push", json!({"set": "Stage"})).unwrap();
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "both_changed");
    let e = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap_err();
    assert_eq!(e.code, "conflict");
    assert!(e.message.contains("revision 3") && e.message.contains("yours is from 2") && e.message.contains("overwrite"), "{}", e.message);
    assert_eq!(set_named(&a, "Stage").hosted.as_ref().unwrap().revision, 2, "a refused push changes nothing");
    // A pull over local changes is refused unless discard says so.
    let e = a.execute("quip.sets.pull", json!({"set": "Stage"})).unwrap_err();
    assert_eq!(e.code, "local_changes");
    assert!(e.message.contains("discard"), "{}", e.message);
    let o = a.execute("quip.sets.push", json!({"set": "Stage", "overwrite": true})).unwrap();
    assert_eq!((o["revision"].as_u64(), o["overwrote"].as_bool()), (Some(4), Some(true)), "{o}");
    assert_eq!(state.lock().unwrap().sets[0].manifest["sets"][0]["tiles"][1]["title"], "Applause");
    // b discards its (none) changes and takes it.
    let d = b.execute("quip.sets.pull", json!({"set": "Stage", "discard": true})).unwrap();
    assert_eq!((d["revision"].as_u64(), d["discarded"].as_bool()), (Some(4), Some(false)));
    assert_eq!(set_named(&b, "Stage").tiles[1].title, "Applause");

    // Unlink forgets the link and nothing else; a second open is a new linked copy.
    let u = b.execute("quip.sets.unlink", json!({"set": "Stage"})).unwrap();
    assert_eq!(u["unlinked"], true);
    assert!(set_named(&b, "Stage").hosted.is_none());
    assert_eq!(state.lock().unwrap().sets.len(), 1);
    let again = b.execute("quip.sets.open", json!({"id": hid})).unwrap();
    assert_eq!(again["name"], "Stage 2");
    std::fs::remove_dir_all(ra).ok();
    std::fs::remove_dir_all(rb).ok();
}

#[test]
fn a_set_gone_from_the_server_keeps_its_link() {
    let (base, state) = mock();
    let (mut c, root) = with_set(&base, "Stage", &[440.0]);
    let hid = c.execute("quip.sets.upload", json!({"set": "Stage", "name": "Stage on QC"})).unwrap()["id"].as_str().unwrap().to_owned();
    assert_eq!(state.lock().unwrap().sets[0].name, "Stage on QC");
    state.lock().unwrap().sets.clear();
    state.lock().unwrap().version += 1;
    let s = c.execute("quip.sets.status", json!({"set": "Stage"})).unwrap();
    assert_eq!((s["state"].as_str(), &s["server_revision"]), (Some("gone"), &Value::Null));
    let l = c.execute("quip.sets.list", json!({})).unwrap();
    assert_eq!((l["count"].as_u64(), l["gone"][0]["id"].as_str()), (Some(0), Some(hid.as_str())));
    title(&mut c, "Stage", 0, "Changed");
    assert_eq!(c.execute("quip.sets.push", json!({"set": "Stage"})).unwrap_err().code, "gone");
    assert_eq!(c.execute("quip.sets.pull", json!({"set": "Stage", "discard": true})).unwrap_err().code, "gone");
    assert_eq!(set_named(&c, "Stage").hosted.as_ref().unwrap().id, hid, "the link stays");
    assert_eq!(c.execute("quip.sets.open", json!({"id": hid, "again": true})).unwrap_err().code, "gone");
    // Upload as new links it to the new set.
    let up = c.execute("quip.sets.upload", json!({"set": "Stage"})).unwrap();
    assert_ne!(up["id"].as_str(), Some(hid.as_str()));
    assert_eq!(c.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn a_clip_that_doesnt_match_its_hash_is_refused() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    state.lock().unwrap().corrupt = true;
    let (mut b, rb) = empty(&base);
    let before = b.store.library.sets.len();
    let e = b.execute("quip.sets.open", json!({"id": hid})).unwrap_err();
    assert!(e.message.contains("doesn't match its name"), "{}", e.message);
    assert_eq!(b.store.library.sets.len(), before, "nothing added");
    assert!(!std::fs::read_dir(&b.store.data_dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("quip-set-")), "no scratch left");
    // Ids are checked before anything is asked.
    assert_eq!(b.execute("quip.sets.open", json!({"id": "../../etc"})).unwrap_err().code, "bad_params");
    std::fs::remove_dir_all(ra).ok();
    std::fs::remove_dir_all(rb).ok();
}

#[test]
fn a_set_with_a_theme_comes_as_a_set_file() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Harbor night", &[440.0, 550.0]);
    let harbor = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/themes/harbor.lstheme");
    let installed = crate::themes::import(&a.store.data_dir, &harbor).unwrap();
    a.store.library.theme_name = Some(installed.theme.id.clone());
    let hid = a.execute("quip.sets.upload", json!({"set": "Harbor night"})).unwrap()["id"].as_str().unwrap().to_owned();
    assert!(state.lock().unwrap().sets[0].manifest["theme_file"].is_string(), "the push carried the theme");
    // The theme isn't part of the digest: switching it off changes nothing to push.
    a.store.library.theme_name = None;
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Harbor night"})).unwrap()["state"], "in_step");

    let (mut b, rb) = empty(&base);
    let o = b.execute("quip.sets.open", json!({"id": hid})).unwrap();
    assert_eq!((o["tiles"].as_u64(), o["theme"]["id"].as_str()), (Some(2), Some("harbor")), "{o}");
    let log = state.lock().unwrap().log.clone();
    assert!(log.iter().any(|l| l.ends_with("/lsset")) && !log.iter().any(|l| l.contains("/media/")), "{log:?}");
    assert_eq!(b.execute("quip.sets.status", json!({"set": "Harbor night"})).unwrap()["state"], "in_step");
    std::fs::remove_dir_all(ra).ok();
    std::fs::remove_dir_all(rb).ok();
}

#[test]
fn a_locked_set_is_not_pulled() {
    let (base, _state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    a.execute("quip.sets.upload", json!({})).unwrap();
    a.execute("set.lock", json!({"set": "Stage"})).unwrap();
    let e = a.execute("quip.sets.pull", json!({"set": "Stage", "discard": true})).unwrap_err();
    assert_eq!(e.code, "locked");
    // Locking is part of the set, so the lock itself is a change to push.
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "local_changes");
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn the_digest_comes_back_after_edit_then_undo() {
    let (base, _state) = mock();
    let (mut c, root) = with_set(&base, "Stage", &[440.0, 880.0]);
    let si = c.store.library.sets.iter().position(|s| s.name == "Stage").unwrap();
    let before = digest(&c.store, si).unwrap();
    assert_eq!(before.len(), 64);
    assert_eq!(digest(&c.store, si).unwrap(), before, "the same twice (hashes cached)");
    title(&mut c, "Stage", 0, "Something else");
    let edited = digest(&c.store, si).unwrap();
    assert_ne!(edited, before);
    c.execute("edit.undo", json!({})).unwrap();
    assert_eq!(digest(&c.store, si).unwrap(), before);
    // Moving a tile changes it; a copy of the set is unlinked.
    c.execute("quip.sets.upload", json!({"set": "Stage"})).unwrap();
    c.execute("set.duplicate", json!({"set": "Stage"})).unwrap();
    assert!(c.store.library.sets.last().unwrap().hosted.is_none());
    // The link is in the library file, and a library without one still loads.
    let saved = serde_json::to_value(&c.store.library).unwrap();
    assert!(saved["sets"].as_array().unwrap().iter().any(|s| s["hosted"]["id"].is_string()));
    assert!(saved["sets"].as_array().unwrap().iter().any(|s| s.get("hosted").is_none()));
    let old: crate::model::SoundSet = serde_json::from_value(json!({"name": "Old", "tiles": []})).unwrap();
    assert!(old.hosted.is_none());
    // A set file never carries it.
    let file = root.join("Stage.lsset");
    crate::setfile::export(&mut c.store, &[si], &file).unwrap();
    let un = crate::setfile::Unpacked::new(&file).unwrap();
    assert!(!std::fs::read_to_string(un.root().join("manifest.json")).unwrap().contains("hosted"));
    std::fs::remove_dir_all(root).ok();
}

#[test]
fn with_a_window_transfers_run_as_jobs() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0, 550.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    let (mut b, rb) = empty(&base);
    b.has_window = true;
    let r = b.execute("quip.sets.open", json!({"id": hid})).unwrap();
    assert_eq!((r["running"].as_bool(), r["op"].as_str()), (Some(true), Some("open")), "{r}");
    let deadline = Instant::now() + Duration::from_secs(10);
    while b.quip_sets.busy() > 0 && Instant::now() < deadline {
        b.tick(0.01);
        std::thread::sleep(Duration::from_millis(10));
    }
    let jobs = b.quip_sets.json();
    assert_eq!(jobs["finished"][0]["ok"], true, "{jobs}");
    assert_eq!(set_named(&b, "Stage").tiles.len(), 2);
    assert_eq!(b.history.undo_label(), Some("Open from QuipClipper"));
    // A pull in the background is one undo step of its own when it lands.
    title(&mut a, "Stage", 0, "Thunder");
    a.execute("quip.sets.push", json!({})).unwrap();
    b.execute("quip.sets.pull", json!({"set": "Stage"})).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while b.quip_sets.busy() > 0 && Instant::now() < deadline {
        b.tick(0.01);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(set_named(&b, "Stage").tiles[0].title, "Thunder");
    assert_eq!(b.history.undo_label(), Some("Pull from QuipClipper"));
    assert!(state.lock().unwrap().log.iter().any(|l| l.starts_with("PUT /api/sets/")));
    std::fs::remove_dir_all(ra).ok();
    std::fs::remove_dir_all(rb).ok();
}

#[test]
fn reads_summaries_and_media_names_strictly() {
    assert!(is_id("0f1e2d3c4b5a6978") && !is_id("0F1E2D3C4B5A6978") && !is_id("0f1e") && !is_id("../../etc/passwd"));
    let h = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    let m = json!({"sets": [{"tiles": [{"file": format!("media/{h}.flac"), "picture": format!("media/{h}.flac")}, {"file": ""}]}]});
    assert_eq!(manifest_media(&m).unwrap(), vec![format!("{h}.flac")]);
    for bad in ["../x.flac", "media/../../x.flac", "media/abc.flac", "Stage/01 Doorbell.flac"] {
        assert!(manifest_media(&json!({"sets": [{"tiles": [{"file": bad}]}]})).is_err(), "{bad}");
    }
    assert!(manifest_media(&json!({"sets": [{}, {}]})).is_err());
    assert!(Summary::parse(&json!({"id": "nope", "revision": 1})).is_err());
    assert_eq!(state(false, Some(3), 3), "in_step");
    assert_eq!(state(true, Some(4), 3), "both_changed");
    assert_eq!(state(false, None, 3), "gone");
}

/// A hosted set with a theme whose set file names a clip it doesn't hold ("Lost one"),
/// beside one that's there ("Here"): kept on the mock as id 00000000000000aa.
pub(crate) fn seed_incomplete(state: &Shared, root: &Path) -> String {
    let wav = root.join("here.wav");
    crate::wav::write_tone(&wav, 8000, 0.5, &[440.0], 0.3).unwrap();
    let bytes = std::fs::read(&wav).unwrap();
    let manifest = json!({"format": "leadstinger-set", "version": 3, "theme_file": "x.lstheme",
        "sets": [{"name": "Patchy", "tiles": [{"file": "Patchy/01 Here.wav", "title": "Here"}, {"file": "Patchy/02 Lost one.wav", "title": "Lost one"}]}]});
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("manifest.json", opts).unwrap();
    zip.write_all(manifest.to_string().as_bytes()).unwrap();
    zip.start_file("Patchy/01 Here.wav", opts).unwrap();
    zip.write_all(&bytes).unwrap();
    let lsset = zip.finish().unwrap().into_inner();
    let id = "00000000000000aa".to_owned();
    let hash = hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref());
    let stored = json!({"format": "leadstinger-set", "version": 3, "theme_file": "theme/x.lstheme",
        "sets": [{"name": "Patchy", "tiles": [{"file": format!("media/{hash}.wav"), "title": "Here"}, {"file": format!("media/{hash}.wav"), "title": "Lost one"}]}]});
    let mut s = state.lock().unwrap();
    s.sets.push(Kept { id: id.clone(), name: "Patchy".into(), revision: 1, manifest: stored, media: HashMap::from([(format!("{hash}.wav"), bytes)]), lsset });
    s.version += 1;
    id
}

#[test]
fn tiles_that_cant_come_in_refuse_the_open_unless_partial() {
    let (base, state) = mock();
    let (mut b, rb) = empty(&base);
    let hid = seed_incomplete(&state, &rb);
    let before = b.store.library.sets.clone();
    let e = b.execute("quip.sets.open", json!({"id": hid})).unwrap_err();
    assert_eq!(e.code, "incomplete");
    assert!(e.message.contains("“Lost one”") && e.message.contains("partial"), "{}", e.message);
    assert_eq!(b.store.library.sets, before, "nothing added");
    let o = b.execute("quip.sets.open", json!({"id": hid, "partial": true})).unwrap();
    assert_eq!((o["tiles"].as_u64(), o["skipped"].clone()), (Some(1), json!(["Lost one"])), "{o}");
    // It lost a tile on the way in, so it never reads as in step with the server's copy.
    assert_eq!(b.execute("quip.sets.status", json!({"set": "Patchy"})).unwrap()["state"], "local_changes");
    // A pull without partial is refused the same way, and changes nothing.
    let e = b.execute("quip.sets.pull", json!({"set": "Patchy", "discard": true})).unwrap_err();
    assert_eq!(e.code, "incomplete");
    assert_eq!(set_named(&b, "Patchy").tiles.len(), 1);
    std::fs::remove_dir_all(rb).ok();
}

#[test]
fn a_push_with_missing_audio_is_refused_unless_partial() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0, 550.0]);
    a.execute("quip.sets.upload", json!({})).unwrap();
    let file = set_named(&a, "Stage").tiles[1].file.clone().unwrap();
    let gone_title = set_named(&a, "Stage").tiles[1].title.clone();
    std::fs::remove_file(a.store.media_dir.join(&file)).unwrap();
    title(&mut a, "Stage", 0, "Changed");
    let e = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap_err();
    assert_eq!(e.code, "missing_audio");
    assert!(e.message.contains(&gone_title), "{}", e.message);
    assert_eq!(state.lock().unwrap().sets[0].revision, 1, "nothing sent");
    assert_eq!(a.execute("quip.sets.upload", json!({"set": "Stage"})).unwrap_err().code, "missing_audio");
    // Refused before anything is sent: a confirmation given with it isn't kept.
    assert_eq!(a.execute("quip.sets.push", json!({"set": "Stage", "confirmed": true})).unwrap_err().code, "missing_audio");
    assert_eq!(a.execute("quip.sets.upload", json!({"set": "Stage", "confirmed": true})).unwrap_err().code, "missing_audio");
    assert!(!crate::quip::sets_confirmed(&a.store.data_dir, &base).unwrap(), "nothing sent, nothing confirmed");
    let p = a.execute("quip.sets.push", json!({"set": "Stage", "partial": true})).unwrap();
    assert_eq!((p["revision"].as_u64(), p["left_out"].as_array().map(Vec::len)), (Some(2), Some(1)), "{p}");
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn an_unreadable_reply_to_a_push_reads_the_revision_from_the_list() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    a.execute("quip.sets.upload", json!({})).unwrap();
    title(&mut a, "Stage", 0, "Changed");
    state.lock().unwrap().garble = true;
    let p = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap();
    assert_eq!(p["revision"].as_u64(), Some(2), "{p}");
    assert!(p["warnings"][0].as_str().unwrap().contains("couldn't be read"), "{p}");
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    std::fs::remove_dir_all(ra).ok();
}

fn settle_jobs(c: &mut Controller) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while c.quip_sets.busy() > 0 && Instant::now() < deadline {
        c.tick(0.01);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(c.quip_sets.busy(), 0, "timed out");
}

#[test]
fn background_transfers_recheck_when_they_land() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0, 550.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    let (mut b, rb) = empty(&base);
    b.execute("quip.sets.open", json!({"id": hid})).unwrap();
    b.has_window = true;

    // A second open of the same hosted set while the first runs is refused.
    let seeded = seed_incomplete(&state, &rb);
    b.execute("quip.sets.open", json!({"id": seeded})).unwrap();
    assert_eq!(b.execute("quip.sets.open", json!({"id": seeded})).unwrap_err().code, "busy");
    // That open fails when it lands (a tile is missing): no undo step, redo kept.
    b.execute("set.create", json!({"name": "Scratch"})).unwrap();
    b.execute("edit.undo", json!({})).unwrap();
    let (undo, redo) = (b.history.undo_label(), b.history.redo_label());
    assert!(redo.is_some());
    settle_jobs(&mut b);
    assert_eq!(b.quip_sets.json()["finished"][0]["error"]["code"], "incomplete");
    assert_eq!((b.history.undo_label(), b.history.redo_label()), (undo, redo));
    assert!(!b.store.library.sets.iter().any(|s| s.name == "Patchy"));

    // Edits made while a pull downloads aren't overwritten without discard.
    title(&mut a, "Stage", 0, "Theirs");
    a.execute("quip.sets.push", json!({})).unwrap();
    b.execute("quip.sets.pull", json!({"set": "Stage"})).unwrap();
    title(&mut b, "Stage", 1, "Mine, meanwhile");
    settle_jobs(&mut b);
    let f = b.quip_sets.json()["finished"].as_array().unwrap().last().unwrap().clone();
    assert_eq!(f["error"]["code"], "local_changes", "{f}");
    assert_eq!(set_named(&b, "Stage").tiles[1].title, "Mine, meanwhile");
    assert_ne!(set_named(&b, "Stage").tiles[0].title, "Theirs");
    std::fs::remove_dir_all(ra).ok();
    std::fs::remove_dir_all(rb).ok();
}

#[test]
fn cached_lists_ask_nothing_and_confirmation_is_kept_beside_the_token() {
    let (base, state) = mock();
    let (mut a, _ra) = with_set(&base, "Stage", &[440.0]);
    // Not read yet: cached is refused, and nothing went to the server.
    assert_eq!(a.execute("quip.sets.list", json!({"cached": true})).unwrap_err().code, "not_read");
    assert!(state.lock().unwrap().log.is_empty());
    a.execute("quip.sets.upload", json!({"set": "Stage"})).unwrap();
    let read = a.execute("quip.sets.list", json!({})).unwrap();
    let n = state.lock().unwrap().log.len();
    let cached = a.execute("quip.sets.list", json!({"cached": true})).unwrap();
    assert_eq!(state.lock().unwrap().log.len(), n, "cached asks the server nothing");
    assert_eq!((cached["sets"].clone(), cached["count"].clone()), (read["sets"].clone(), read["count"].clone()));
    // A confirmed push with nothing to send keeps no confirmation: nothing went.
    let pushed = a.execute("quip.sets.push", json!({"set": "Stage", "confirmed": true})).unwrap();
    assert_eq!(pushed["pushed"], false);
    assert!(!crate::quip::sets_confirmed(&a.store.data_dir, &base).unwrap(), "nothing sent, nothing confirmed");
    // A local change shows in the cached answer too: states are worked out each time.
    title(&mut a, "Stage", 0, "Doorbell");
    assert_eq!(a.execute("quip.sets.list", json!({"cached": true})).unwrap()["sets"][0]["state"], "local_changes");

    // The first-send confirmation: off until a send says confirmed; kept in the 0600
    // servers file, never in the library; kept by a reconnect, forgotten by Disconnect.
    let dir = a.store.data_dir.clone();
    assert!(!crate::quip::sets_confirmed(&dir, &base).unwrap());
    assert_eq!(a.execute("quip.list", json!({})).unwrap()[0]["sets_confirmed"], false);
    a.execute("quip.sets.push", json!({"set": "Stage", "confirmed": true})).unwrap();
    assert!(crate::quip::sets_confirmed(&dir, &base).unwrap());
    assert_eq!(a.execute("quip.list", json!({})).unwrap()[0]["sets_confirmed"], true);
    a.store.save_now().unwrap();
    assert!(!std::fs::read_to_string(dir.join("Library.json")).unwrap().contains("confirmed"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join(crate::quip::SERVERS_FILE)).unwrap().permissions().mode() & 0o777, 0o600);
    }
    a.execute("quip.connect", json!({"url": base, "token": "tok", "check": false})).unwrap();
    assert!(crate::quip::sets_confirmed(&dir, &base).unwrap(), "a new token keeps it");
    a.execute("quip.disconnect", json!({"url": base})).unwrap();
    a.execute("quip.connect", json!({"url": base, "token": "tok", "check": false})).unwrap();
    assert!(!crate::quip::sets_confirmed(&dir, &base).unwrap(), "Disconnect forgets it");
    assert_eq!(a.execute("quip.sets.push", json!({"set": "Stage", "confirmed": "maybe"})).unwrap_err().code, "bad_params");
}

#[test]
fn view_quip_opens_on_the_sets_tab() {
    let (mut c, _root) = controller();
    c.execute("view.quip", json!({"tab": "sets"})).unwrap();
    assert!(c.show_quip);
    assert_eq!(c.quip_goto.take().and_then(|g| g.sets), Some(true));
    // A folder or a search is on the clips tab.
    c.execute("view.quip", json!({"folder": "Heat"})).unwrap();
    assert_eq!(c.quip_goto.take().and_then(|g| g.sets), Some(false));
    assert_eq!(c.execute("view.quip", json!({"tab": "files"})).unwrap_err().code, "bad_params");
    assert_eq!(Jobs::default().summary(), None, "nothing running, nothing in the status bar");
}

// ── lane 4: ask before sending, and only what the server lacks (D-337, D-338) ──────

/// The requests the mock saw after the first `n`, without their queries.
fn since(state: &Shared, n: usize) -> Vec<String> {
    state.lock().unwrap().log[n..].iter().map(|l| l.split('?').next().unwrap_or(l).to_owned()).collect()
}

fn log_len(state: &Shared) -> usize {
    state.lock().unwrap().log.len()
}

/// Add a tile playing a new tone to `set`.
fn add_tone(c: &mut Controller, root: &Path, set: &str, hz: f32) {
    let p = root.join(format!("Extra {hz}.wav"));
    crate::wav::write_tone(&p, 8000, 0.5, &[hz], 0.3).unwrap();
    c.execute("tile.add", json!({"paths": [p], "set": set})).unwrap();
    c.store.finish_imports();
}

#[test]
fn a_stale_push_is_refused_before_anything_is_sent_and_overwrite_uses_the_servers_revision() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0, 550.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    let (mut b, rb) = empty(&base);
    b.execute("quip.sets.open", json!({"id": hid})).unwrap();
    title(&mut b, "Stage", 0, "Theirs");
    b.execute("quip.sets.push", json!({"set": "Stage"})).unwrap();

    // a changed too, and added a clip: one GET answers, nothing goes up.
    title(&mut a, "Stage", 1, "Mine");
    add_tone(&mut a, &ra, "Stage", 990.0);
    let n = log_len(&state);
    let e = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap_err();
    assert_eq!(e.code, "conflict");
    assert!(e.message.contains("revision 2") && e.message.contains("yours is from 1"), "{}", e.message);
    assert_eq!(since(&state, n), vec![format!("GET /api/sets/{hid}")], "asked, sent nothing");
    assert_eq!(set_named(&a, "Stage").hosted.as_ref().unwrap().revision, 1);

    // Overwrite pushes over the revision it read: 3, based on 2.
    let o = a.execute("quip.sets.push", json!({"set": "Stage", "overwrite": true})).unwrap();
    assert_eq!((o["revision"].as_u64(), o["base_revision"].as_u64(), o["overwrote"].as_bool()), (Some(3), Some(2), Some(true)), "{o}");
    assert_eq!((o["mode"].as_str(), o["media_sent"].as_u64(), o["media_held"].as_u64()), (Some("incremental"), Some(1), Some(2)), "{o}");
    let kept = state.lock().unwrap().sets[0].clone();
    assert_eq!((kept.manifest["sets"][0]["tiles"][1]["title"].as_str(), kept.media.len()), (Some("Mine"), 3));
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    // b takes it whole and reads as in step: the server's copy is what a sent.
    b.execute("quip.sets.pull", json!({"set": "Stage", "discard": true})).unwrap();
    assert_eq!(set_named(&b, "Stage").tiles.len(), 3);
    assert_eq!(b.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    std::fs::remove_dir_all(ra).ok();
    std::fs::remove_dir_all(rb).ok();
}

#[test]
fn a_push_sends_only_the_media_the_server_lacks() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0, 550.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();

    // No new media: the manifest alone.
    title(&mut a, "Stage", 0, "Doorbell");
    let n = log_len(&state);
    let p = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap();
    assert_eq!(since(&state, n), vec![format!("GET /api/sets/{hid}"), format!("PUT /api/sets/{hid}/manifest")]);
    assert_eq!((p["revision"].as_u64(), p["mode"].as_str(), p["media_sent"].as_u64(), p["media_held"].as_u64()), (Some(2), Some("incremental"), Some(0), Some(2)), "{p}");
    let manifest_bytes = p["bytes_sent"].as_u64().unwrap();
    assert!(manifest_bytes > 0 && manifest_bytes < 10_000, "{p}");
    assert_eq!(state.lock().unwrap().sets[0].manifest["sets"][0]["tiles"][0]["title"], "Doorbell");
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");

    // One new clip: that one goes up, then the manifest; the progress counts what went.
    add_tone(&mut a, &ra, "Stage", 770.0);
    let added = set_named(&a, "Stage").tiles[2].file.clone().unwrap();
    let size = std::fs::metadata(a.store.media_dir.join(&added)).unwrap().len();
    let n = log_len(&state);
    let p = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap();
    assert_eq!(since(&state, n), vec![format!("GET /api/sets/{hid}"), format!("POST /api/sets/{hid}/media"), format!("PUT /api/sets/{hid}/manifest")]);
    assert_eq!((p["media_sent"].as_u64(), p["media_held"].as_u64()), (Some(1), Some(2)), "{p}");
    assert!(p["bytes_sent"].as_u64().unwrap() > size, "{p}");
    assert!(state.lock().unwrap().log.iter().any(|l| l.contains("/media?ext=wav")), "the type is named");

    // A tile removed: its clip goes from the server with the manifest that drops it.
    let first = set_named(&a, "Stage").tiles[0].id;
    a.execute("tile.remove", json!({"tile": first.to_string()})).unwrap();
    a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap();
    assert_eq!(state.lock().unwrap().sets[0].media.len(), 2);

    // What went up opens elsewhere, in step.
    let (mut b, rb) = empty(&base);
    let o = b.execute("quip.sets.open", json!({"id": hid})).unwrap();
    assert_eq!(o["tiles"].as_u64(), Some(2), "{o}");
    assert_eq!(b.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    std::fs::remove_dir_all(ra).ok();
    std::fs::remove_dir_all(rb).ok();
}

#[test]
fn a_server_without_the_endpoints_gets_the_whole_file() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    state.lock().unwrap().old_server = true;

    // A new clip: its POST is a 404, the set is still there, so the whole file goes.
    add_tone(&mut a, &ra, "Stage", 660.0);
    let n = log_len(&state);
    let p = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap();
    assert_eq!(
        since(&state, n),
        vec![format!("GET /api/sets/{hid}"), format!("POST /api/sets/{hid}/media"), format!("GET /api/sets/{hid}"), format!("PUT /api/sets/{hid}")]
    );
    assert_eq!((p["revision"].as_u64(), p["mode"].as_str(), p["whole_because"].as_str()), (Some(2), Some("whole"), Some("server")), "{p}");
    assert_eq!(state.lock().unwrap().sets[0].media.len(), 2);
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    // No new clip: the manifest's 404 does the same.
    title(&mut a, "Stage", 0, "Renamed");
    let n = log_len(&state);
    let p = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap();
    assert_eq!(since(&state, n).last().map(String::as_str), Some(format!("PUT /api/sets/{hid}").as_str()));
    assert_eq!((p["revision"].as_u64(), p["mode"].as_str()), (Some(3), Some("whole")), "{p}");
    assert!(!std::fs::read_dir(&a.store.data_dir).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("quip-push-")), "no scratch left");
    // The whole file opens as the set.
    let (mut b, rb) = empty(&base);
    b.execute("quip.sets.open", json!({"id": hid})).unwrap();
    assert_eq!(set_named(&b, "Stage").tiles[0].title, "Renamed");
    assert_eq!(b.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    std::fs::remove_dir_all(ra).ok();
    std::fs::remove_dir_all(rb).ok();
}

#[test]
fn a_library_with_a_user_theme_pushes_the_whole_file_after_asking() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Harbor night", &[440.0]);
    let harbor = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/themes/harbor.lstheme");
    let installed = crate::themes::import(&a.store.data_dir, &harbor).unwrap();
    a.store.library.theme_name = Some(installed.theme.id.clone());
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    title(&mut a, "Harbor night", 0, "Foghorn");
    let n = log_len(&state);
    let p = a.execute("quip.sets.push", json!({})).unwrap();
    assert_eq!(since(&state, n), vec![format!("GET /api/sets/{hid}"), format!("PUT /api/sets/{hid}")]);
    assert_eq!((p["mode"].as_str(), p["whole_because"].as_str(), p["media_sent"].clone()), (Some("whole"), Some("theme"), Value::Null), "{p}");
    assert!(state.lock().unwrap().sets[0].manifest["theme_file"].is_string(), "the theme went along");
    // Stale: refused after the GET; the set file is written only after the answer, so a
    // stale push writes none. With a window, held at the GET: no set file yet.
    let scratch_files = |c: &Controller| std::fs::read_dir(&c.store.data_dir).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("quip-push-")).count();
    state.lock().unwrap().sets[0].revision += 1;
    title(&mut a, "Harbor night", 0, "Bell");
    a.has_window = true;
    state.lock().unwrap().hold_set_reads = true;
    let n = log_len(&state);
    a.execute("quip.sets.push", json!({})).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while log_len(&state) == n && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(scratch_files(&a), 0, "nothing exported before the server answered");
    state.lock().unwrap().hold_set_reads = false;
    settle_jobs(&mut a);
    assert_eq!(a.quip_sets.json()["finished"].as_array().unwrap().last().unwrap()["error"]["code"], "conflict");
    let sets_only: Vec<String> = since(&state, n).into_iter().filter(|l| l.contains("/api/sets")).collect();
    assert_eq!(sets_only, vec![format!("GET /api/sets/{hid}")]);
    assert_eq!(scratch_files(&a), 0, "no scratch left");
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn a_write_between_the_ask_and_the_manifest_is_a_conflict() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    let link = set_named(&a, "Stage").hosted.clone().unwrap();
    add_tone(&mut a, &ra, "Stage", 880.0);

    // The clip goes up, then someone else writes: the manifest's 409 is a conflict and
    // the link stays as it was.
    state.lock().unwrap().sneak = true;
    let n = log_len(&state);
    let e = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap_err();
    assert_eq!(e.code, "conflict");
    assert!(e.message.contains("revision 2") && e.message.contains("yours is from 1"), "{}", e.message);
    assert_eq!(since(&state, n), vec![format!("GET /api/sets/{hid}"), format!("POST /api/sets/{hid}/media"), format!("PUT /api/sets/{hid}/manifest")]);
    assert_eq!(set_named(&a, "Stage").hosted.as_ref(), Some(&link));

    // With overwrite, the same race costs one more round: read again, send the clip the
    // other write removed, write the manifest.
    let r2 = state.lock().unwrap().sets[0].revision;
    state.lock().unwrap().sneak = true;
    let n = log_len(&state);
    let o = a.execute("quip.sets.push", json!({"set": "Stage", "overwrite": true})).unwrap();
    let posts = since(&state, n).iter().filter(|l| l.ends_with("/media")).count();
    assert_eq!((posts, o["revision"].as_u64(), o["base_revision"].as_u64()), (2, Some(r2 + 2), Some(r2 + 1)), "{o}");
    assert_eq!(state.lock().unwrap().sets[0].media.len(), 2);
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "in_step");
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn a_failed_media_upload_leaves_the_link_unchanged() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    let link = set_named(&a, "Stage").hosted.clone().unwrap();
    add_tone(&mut a, &ra, "Stage", 330.0);
    state.lock().unwrap().fail_media = true;
    let n = log_len(&state);
    let e = a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap_err();
    assert_eq!(e.code, "failed");
    assert!(e.message.contains("HTTP 500"), "{}", e.message);
    assert_eq!(since(&state, n), vec![format!("GET /api/sets/{hid}"), format!("POST /api/sets/{hid}/media")], "no manifest after a failed clip");
    assert_eq!(set_named(&a, "Stage").hosted.as_ref(), Some(&link));
    assert_eq!(state.lock().unwrap().sets[0].revision, 1);
    assert_eq!(a.execute("quip.sets.status", json!({"set": "Stage"})).unwrap()["state"], "local_changes");
    // Once the server takes clips again, the push goes through.
    state.lock().unwrap().fail_media = false;
    assert_eq!(a.execute("quip.sets.push", json!({"set": "Stage"})).unwrap()["revision"], 2);
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn with_a_window_a_push_shows_its_progress() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    a.execute("quip.sets.upload", json!({})).unwrap();
    add_tone(&mut a, &ra, "Stage", 330.0);
    a.has_window = true;
    state.lock().unwrap().hold_puts = true;
    a.execute("quip.sets.push", json!({})).unwrap();
    // Held at the manifest: the clip has gone, so the fraction is past half.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !state.lock().unwrap().log.iter().any(|l| l.contains("/manifest")) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let running = a.quip_sets.json()["running"][0].clone();
    assert!(running["fraction"].as_f64().is_some_and(|f| f > 0.5), "{running}");
    assert!(a.quip_sets.summary().unwrap().starts_with("Pushing “Stage” "), "{:?}", a.quip_sets.summary());
    state.lock().unwrap().hold_puts = false;
    settle_jobs(&mut a);
    assert_eq!(a.quip_sets.json()["finished"].as_array().unwrap().last().unwrap()["result"]["mode"], "incremental");
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn media_types_are_named_as_quipclipper_names_them() {
    assert_eq!(ext_of("abc/Clip.FLAC"), "flac");
    assert_eq!(ext_of("abc/Clip"), "bin");
    assert_eq!(ext_of("abc/Clip.toolongext"), "bin");
    assert_eq!(ext_of("abc/Clip.mp-3"), "bin");
}

#[test]
fn a_long_name_is_cut_as_quipclipper_cuts_it() {
    let (base, state) = mock();
    let long = "Abcdefghij".repeat(10);
    let (mut a, ra) = with_set(&base, &long, &[440.0]);
    a.execute("quip.sets.upload", json!({})).unwrap();
    assert_eq!(state.lock().unwrap().sets[0].name.chars().count(), 80, "the set file's name is cut");
    title(&mut a, &long, 0, "Changed");
    let p = a.execute("quip.sets.push", json!({})).unwrap();
    assert_eq!((p["revision"].as_u64(), p["mode"].as_str()), (Some(2), Some("incremental")), "{p}");
    let kept = state.lock().unwrap().sets[0].name.clone();
    assert_eq!(kept, long.trim().chars().take(80).collect::<String>().trim_end());
    // The local set keeps its own name, and reads as in step.
    assert_eq!(set_named(&a, &long).name, long);
    assert_eq!(a.execute("quip.sets.status", json!({})).unwrap()["state"], "in_step");
    assert_eq!(server_name("   "), "Set");
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn the_size_caps_count_the_whole_set_before_anything_is_hashed_or_sent() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0, 550.0]);
    a.execute("quip.sets.upload", json!({})).unwrap();
    title(&mut a, "Stage", 0, "Changed");
    let files: Vec<String> = set_named(&a, "Stage").tiles.iter().map(|t| t.file.clone().unwrap()).collect();
    // Sparse files: their sizes are what the caps read, and nothing reads their bytes.
    let media = a.store.media_dir.clone();
    let grow = |f: &str, len: u64| std::fs::OpenOptions::new().write(true).open(media.join(f)).unwrap().set_len(len).unwrap();
    grow(&files[0], MAX_BYTES + 1);
    let n = log_len(&state);
    let e = a.execute("quip.sets.push", json!({})).unwrap_err();
    assert_eq!(e.code, "too_big");
    assert!(e.message.contains("1 GB a clip"), "{}", e.message);
    assert_eq!(a.execute("quip.sets.upload", json!({})).unwrap_err().code, "too_big");
    // Clips of 1 GB each are allowed one by one, but nine make a set over 8 GB, however
    // many of them the server holds already.
    grow(&files[0], MAX_BYTES);
    grow(&files[1], MAX_BYTES);
    for i in 0..7 {
        add_tone(&mut a, &ra, "Stage", 1000.0 + i as f32);
    }
    let all: Vec<String> = set_named(&a, "Stage").tiles.iter().map(|t| t.file.clone().unwrap()).collect();
    for f in &all[2..] {
        grow(f, MAX_BYTES);
    }
    let e = a.execute("quip.sets.push", json!({})).unwrap_err();
    assert_eq!(e.code, "too_big");
    assert!(e.message.contains("8 GB a hosted set"), "{}", e.message);
    assert_eq!(since(&state, n), Vec::<String>::new(), "nothing asked or sent");
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn a_clip_the_server_names_otherwise_stops_the_push() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    let link = set_named(&a, "Stage").hosted.clone().unwrap();
    add_tone(&mut a, &ra, "Stage", 330.0);
    state.lock().unwrap().misname = true;
    let n = log_len(&state);
    let e = a.execute("quip.sets.push", json!({})).unwrap_err();
    assert!(e.message.contains("nothing was changed"), "{}", e.message);
    assert_eq!(since(&state, n), vec![format!("GET /api/sets/{hid}"), format!("POST /api/sets/{hid}/media")], "no manifest");
    assert_eq!(set_named(&a, "Stage").hosted.as_ref(), Some(&link));
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn a_405_falls_back_and_a_404_for_a_set_that_went_is_gone() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    let hid = a.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
    state.lock().unwrap().not_allowed = true;
    title(&mut a, "Stage", 0, "Changed");
    let n = log_len(&state);
    let p = a.execute("quip.sets.push", json!({})).unwrap();
    assert_eq!(since(&state, n), vec![format!("GET /api/sets/{hid}"), format!("PUT /api/sets/{hid}/manifest"), format!("PUT /api/sets/{hid}")], "a 405 asks nothing more");
    assert_eq!((p["mode"].as_str(), p["whole_because"].as_str()), (Some("whole"), Some("server")), "{p}");
    state.lock().unwrap().not_allowed = false;

    // Deleted while the push sends a clip, or the manifest: gone, link kept.
    for at in ["media", "manifest"] {
        let (mut c, rc) = with_set(&base, "Gig", &[440.0]);
        let id = c.execute("quip.sets.upload", json!({})).unwrap()["id"].as_str().unwrap().to_owned();
        add_tone(&mut c, &rc, "Gig", 220.0);
        state.lock().unwrap().vanish = Some(at);
        let n = log_len(&state);
        let e = c.execute("quip.sets.push", json!({})).unwrap_err();
        state.lock().unwrap().vanish = None;
        assert_eq!(e.code, "gone", "{at}: {}", e.message);
        assert_eq!(since(&state, n).last(), Some(&format!("GET /api/sets/{id}")), "{at}: checked, no whole file sent");
        assert_eq!(set_named(&c, "Gig").hosted.as_ref().map(|h| h.id.clone()), Some(id));
        std::fs::remove_dir_all(rc).ok();
    }
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn the_digest_keeps_its_old_name_for_odd_extensions() {
    // An extension QuipClipper wouldn't take is sent as bin but hashed as before, so a
    // set linked before the change doesn't read as changed after it.
    assert_eq!(digest_ext("abc/Clip.mp-3"), "mp-3");
    assert_eq!(ext_of("abc/Clip.mp-3"), "bin");
    assert_eq!(digest_ext("abc/Clip"), "bin");
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    let file = set_named(&a, "Stage").tiles[0].file.clone().unwrap();
    let odd = file.replace(".wav", ".wav-x");
    std::fs::rename(a.store.media_dir.join(&file), a.store.media_dir.join(&odd)).unwrap();
    let tile = set_named(&a, "Stage").tiles[0].id;
    a.store.library.sets.iter_mut().flat_map(|s| s.tiles.iter_mut()).find(|t| t.id == tile).unwrap().file = Some(odd);
    a.execute("quip.sets.upload", json!({})).unwrap();
    title(&mut a, "Stage", 0, "Changed");
    a.execute("quip.sets.push", json!({})).unwrap();
    assert!(state.lock().unwrap().sets[0].media.keys().all(|n| n.ends_with(".bin")), "sent as bin");
    assert_eq!(a.execute("quip.sets.status", json!({})).unwrap()["state"], "in_step");
    std::fs::remove_dir_all(ra).ok();
}

#[test]
fn a_confirmation_is_kept_only_when_something_went() {
    let (base, state) = mock();
    let (mut a, ra) = with_set(&base, "Stage", &[440.0]);
    a.execute("quip.sets.upload", json!({})).unwrap();
    // A stale push sends nothing: the confirmation it carried isn't kept.
    state.lock().unwrap().sets[0].revision += 1;
    title(&mut a, "Stage", 0, "Changed");
    assert_eq!(a.execute("quip.sets.push", json!({"confirmed": true})).unwrap_err().code, "conflict");
    assert!(!crate::quip::sets_confirmed(&a.store.data_dir, &base).unwrap());
    // One that sent its manifest and then met a 409 did send: kept.
    let r = state.lock().unwrap().sets[0].revision;
    a.store.library.sets.iter_mut().find(|s| s.name == "Stage").unwrap().hosted.as_mut().unwrap().revision = r;
    state.lock().unwrap().sneak = true;
    assert_eq!(a.execute("quip.sets.push", json!({"confirmed": true})).unwrap_err().code, "conflict");
    assert!(crate::quip::sets_confirmed(&a.store.data_dir, &base).unwrap(), "the manifest went");
    // An upload keeps it once the server took the set.
    let (mut b, rb) = with_set(&base, "Other", &[440.0]);
    b.execute("quip.sets.upload", json!({"confirmed": true})).unwrap();
    assert!(crate::quip::sets_confirmed(&b.store.data_dir, &base).unwrap());
    std::fs::remove_dir_all(ra).ok();
    std::fs::remove_dir_all(rb).ok();
}
