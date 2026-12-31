//! Tethered capture, first stage: studio capture (LRC-LIB-TETHER; model in `lcc-tether`). A
//! watched folder written by the camera's app or a vendor tool; every new shot is imported with
//! the session's develop preset, metadata preset, keywords, naming and collection, and becomes the
//! selection so the loupe shows it. The app calls `tether.scan` every couple of seconds while a
//! session is active.
//!
//! Native tethering (`tether.connect`, `tether.capture`, `tether.camera*`, `tether.liveView`): a
//! PTP camera over USB or PTP/IP (`lcc_tether::link`). Its shots download into the session's
//! watched folder, so the scan imports them like any other; connecting without a session starts
//! one in `<library>/Tethered/<session>`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::PhotoId;
use lcc_tether::StudioSession;
use serde_json::{Value, json};

use super::{CommandSpec, always, bad, bool_or, cmd, str_param};
use crate::activity::{Cancel, TaskGuard};
use crate::{Result, Session, view::Selection};

/// The connected camera's row in the activity stack: held for the whole connection, its ✕
/// (`activity.cancel`) disconnects at the next scan.
struct Connection {
    guard: TaskGuard,
    cancel: Arc<AtomicBool>,
}

static CONNECTION: Mutex<Option<Connection>> = Mutex::new(None);

fn connection() -> std::sync::MutexGuard<'static, Option<Connection>> {
    CONNECTION.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Disconnect the camera and drop its activity row.
fn hang_up() {
    lcc_tether::link::disconnect();
    *connection() = None;
}

/// The row's detail: shots downloaded so far. A cancelled row disconnects (true).
fn connection_tick() -> bool {
    let cancelled = connection().as_ref().is_some_and(|c| c.cancel.load(Ordering::Relaxed));
    if cancelled || !lcc_tether::link::connected() {
        hang_up();
        return cancelled;
    }
    let n = lcc_tether::link::status().get("downloaded").and_then(Value::as_u64).unwrap_or(0);
    if let Some(c) = connection().as_ref() {
        c.guard.name("n", &n.to_string());
        c.guard.detail("{n} downloaded");
    }
    false
}

fn lib_dir(s: &Session, c: &str) -> Result<PathBuf> {
    s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone()).ok_or_else(|| bad(c, "studio capture needs a catalog on disk"))
}

fn load(s: &Session, c: &str) -> Result<(PathBuf, Option<StudioSession>)> {
    let dir = lib_dir(s, c)?;
    let ses = StudioSession::load(&dir).map_err(|e| bad(c, e))?;
    Ok((dir, ses))
}

fn opt_str(p: &Value, key: &str) -> Option<Option<String>> {
    let v = p.get(key)?;
    Some(v.as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string))
}

/// Apply the settings in `p` to a session, checking presets exist.
fn configure(s: &Session, ses: &mut StudioSession, p: &Value, c: &str) -> Result<()> {
    if let Some(n) = str_param(p, "session").map(str::trim).filter(|n| !n.is_empty()) {
        ses.name = lcc_tether::safe_session_name(n);
    }
    if let Some(c2) = p.get("copy").and_then(Value::as_bool) {
        ses.copy = c2;
    }
    if let Some(x) = opt_str(p, "preset") {
        if let Some(id) = &x
            && !s.presets.iter().any(|q| &q.id == id)
        {
            return Err(bad(c, format!("unknown develop preset `{id}`")));
        }
        ses.preset = x;
    }
    if let Some(x) = opt_str(p, "metadataPreset") {
        if let Some(n) = &x
            && !s.metadata_presets.iter().any(|m| m.name.eq_ignore_ascii_case(n))
        {
            return Err(bad(c, format!("unknown metadata preset `{n}`")));
        }
        ses.metadata_preset = x;
    }
    if let Some(k) = p.get("keywords") {
        ses.keywords = match k {
            Value::Array(a) => a.iter().filter_map(Value::as_str).map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect(),
            Value::String(t) => t.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_string).collect(),
            _ => Vec::new(),
        };
    }
    if let Some(x) = opt_str(p, "naming") {
        ses.naming = x;
    }
    if let Some(x) = opt_str(p, "collection") {
        ses.collection = x;
    }
    if let Some(b) = p.get("sameAsPrevious").and_then(Value::as_bool) {
        ses.same_as_previous = b;
    }
    Ok(())
}

fn start(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "tether.start";
    let (dir, old) = load(s, C)?;
    let folder =
        str_param(p, "folder").map(str::trim).filter(|f| !f.is_empty()).map(str::to_string).or_else(|| old.as_ref().map(|o| o.folder.clone()));
    let folder = folder.ok_or_else(|| bad(C, "missing `folder` (the folder the camera software writes to)"))?;
    if !Path::new(&folder).is_dir() {
        return Err(bad(C, format!("`{folder}` is not a folder")));
    }
    // a new session unless this continues the stopped one (same folder, no new name)
    let named = str_param(p, "session").map(lcc_tether::safe_session_name);
    let resume = old.as_ref().is_some_and(|o| o.folder == folder && named.as_ref().is_none_or(|n| *n == o.name));
    let mut ses = match old {
        Some(o) if resume => o,
        _ => {
            let mut n = StudioSession::new(str_param(p, "session").unwrap_or("Studio Session"), &folder);
            n.collection = Some(n.name.clone());
            n
        }
    };
    configure(s, &mut ses, p, C)?;
    ses.active = true;
    if !resume && bool_or(p, "skipExisting", true) {
        let listing = list_session_folder(&folder).map_err(|e| bad(C, e))?;
        ses.skip_existing(&listing);
    }
    StudioSession::save(Some(&ses), &dir).map_err(|e| bad(C, e))?;
    Ok(ses.to_json())
}

fn set(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "tether.settings";
    let (dir, ses) = load(s, C)?;
    let mut ses = ses.ok_or_else(|| bad(C, "no studio session (tether.start)"))?;
    configure(s, &mut ses, p, C)?;
    StudioSession::save(Some(&ses), &dir).map_err(|e| bad(C, e))?;
    Ok(ses.to_json())
}

fn stop(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "tether.stop";
    let (dir, ses) = load(s, C)?;
    let Some(mut ses) = ses else { return Ok(Value::Null) };
    if bool_or(p, "end", false) {
        StudioSession::save(None, &dir).map_err(|e| bad(C, e))?;
        return Ok(Value::Null);
    }
    ses.active = false;
    StudioSession::save(Some(&ses), &dir).map_err(|e| bad(C, e))?;
    Ok(ses.to_json())
}

/// The session folder's shots, hidden by the rule Auto Import's top-level listing uses (the same
/// function: [`crate::walk::is_hidden_listed`], a name starting with `.` or the operating system's
/// hidden attribute, read for a regular file as well).
pub(crate) fn list_session_folder(folder: &str) -> std::result::Result<lcc_tether::Listing, String> {
    lcc_tether::list_folder_with(Path::new(folder), crate::walk::is_hidden_listed)
}

fn scan(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "tether.scan";
    let (dir, ses) = load(s, C)?;
    let Some(mut ses) = ses.filter(|x| x.active) else { return Ok(json!({"active": false, "imported": []})) };
    // a connected camera: shots taken on its body download into the watched folder first
    let mut camera_error = None;
    if connection_tick() {
        camera_error = Some("camera: disconnected (cancelled)".to_string());
    }
    if lcc_tether::link::connected() {
        match lcc_tether::link::poll(Path::new(&ses.folder)) {
            Ok(downloaded) => ses.vouch(&downloaded),
            Err(e) => camera_error = Some(format!("camera: {e}")),
        }
    }
    // files a caller knows are complete (the camera link's own downloads of `tether.capture`)
    if let Some(done) = p.get("complete").and_then(Value::as_array) {
        let done: Vec<String> = done.iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
        ses.vouch(&done);
    }
    // the folder as a caller lists it (the one parser `library.autoImportScan` reads its `listing` with), or as listed here
    let listing = match crate::walk::parse_listing(p.get("listing")) {
        Some(l) => l,
        None => match list_session_folder(&ses.folder) {
            Ok(l) => l,
            // the card or share went away: say so, keep the session
            Err(e) => return Ok(json!({"active": true, "imported": [], "error": e})),
        },
    };
    let previous = ses.newest.map(PhotoId);
    let fresh = ses.fresh(&listing);
    let mut imported: Vec<u64> = Vec::new();
    let mut error = None;
    let mut report = json!({});
    if !fresh.is_empty() {
        let originals = s.library.as_ref().map(|l| l.originals_dir());
        let params = ses.import_params(&fresh, originals.as_deref());
        let outcome = match s.execute("library.import", &params) {
            Ok(r) => {
                imported = ["imported", "restored"].iter().flat_map(|k| r[*k].as_array().into_iter().flatten().filter_map(Value::as_u64)).collect();
                // the shots still being copied or kept out by a drive that stopped responding are offered again
                Outcome::imported(&r, super::library::retryable_files(&r))
            }
            Err(e) => {
                // an import that failed as a whole: the shots the library already has (it can fail
                // after the photos went in, creating the collection) are in; the others are offered again
                let known = super::library::known_paths(&s.catalog);
                let have: Vec<String> = fresh.iter().filter(|f| known.contains_key(*f)).cloned().collect();
                imported = have.iter().filter_map(|f| known.get(f).copied()).collect();
                let retry: Vec<String> = fresh.iter().filter(|f| !known.contains_key(*f)).cloned().collect();
                Outcome::failed_as_a_whole(&e.to_string(), retry)
            }
        };
        let gave_up = ses.retry(&outcome.retry);
        ses.done(&fresh.iter().filter(|f| !outcome.retry.contains(f)).cloned().collect::<Vec<_>>());
        error = outcome.message(&ses, &gave_up);
        report = outcome.fields(&gave_up);
        ses.imported(&imported);
        if ses.same_as_previous
            && let Some(prev) = previous
        {
            same_as_previous(s, prev, &imported);
        }
        if let Some(n) = ses.newest.filter(|_| !imported.is_empty()).map(PhotoId)
            && s.catalog.photo(n).is_some()
        {
            // the newest shot is what the loupe shows
            s.selection = Selection::single(n);
        }
    }
    // the session file holds what was taken: saved every scan that saw something change
    StudioSession::save(Some(&ses), &dir).map_err(|e| bad(C, e))?;
    let error = [error, camera_error].into_iter().flatten().reduce(|a, b| format!("{a}; {b}"));
    let mut reply = json!({"active": true, "imported": imported, "newest": ses.newest, "shots": ses.shots, "error": error});
    if let (Some(o), Some(r)) = (reply.as_object_mut(), report.as_object()) {
        o.extend(r.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    Ok(reply)
}

/// What one `library.import` of a scan's new shots came to, as tethered capture says it: what the
/// report held besides the photos that got in, and the shots to offer again.
struct Outcome {
    /// The report's [`super::library::WATCHED_REPORT_KEYS`] that it held (as `library.autoImportScan` passes them on).
    report: Vec<(&'static str, Value)>,
    /// Shots whose import didn't run or finish: offered again after a wait.
    retry: Vec<String>,
    /// Shots that failed for their own reasons: `(path, why)`; not tried again (they would fail again).
    failed: Vec<(String, String)>,
    /// The error of an import that failed as a whole.
    whole: Option<String>,
}

impl Outcome {
    fn imported(r: &Value, retry: Vec<String>) -> Outcome {
        let report = super::library::WATCHED_REPORT_KEYS.iter().filter_map(|k| r.get(*k).map(|v| (*k, v.clone()))).collect();
        let failed = r
            .get("failed")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|f| Some((f.get(0)?.as_str()?.to_string(), f.get(1)?.as_str()?.to_string())))
            .filter(|(p, _)| !retry.contains(p))
            .collect();
        Outcome { report, retry, failed, whole: None }
    }

    fn failed_as_a_whole(why: &str, retry: Vec<String>) -> Outcome {
        Outcome { report: Vec::new(), retry, failed: Vec::new(), whole: Some(why.to_string()) }
    }

    /// What to tell the user, once: a failure of the whole import on its first try and when the last
    /// is made (not at every retry in between), shots that failed on their own, shots given up on.
    fn message(&self, ses: &StudioSession, gave_up: &[String]) -> Option<String> {
        let name = |p: &str| Path::new(p).file_name().map_or_else(|| p.to_string(), |n| n.to_string_lossy().to_string());
        let mut parts: Vec<String> = Vec::new();
        if let Some(why) = &self.whole {
            let first = self.retry.iter().any(|p| ses.attempts(p) == 1);
            if !gave_up.is_empty() {
                parts.push(format!("{why} (given up on {} shots after {} tries: import them by hand)", gave_up.len(), lcc_watch::MAX_ATTEMPTS));
            } else if self.retry.is_empty() {
                // (it failed after the shots went in, creating the collection, say: nothing is left to try again)
                parts.push(why.clone());
            } else if first {
                parts.push(format!("{why} (tried again by the next scans)"));
            }
        } else if !gave_up.is_empty() {
            let names: Vec<String> = gave_up.iter().take(3).map(|p| name(p)).collect();
            let more = gave_up.len().saturating_sub(names.len());
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            parts.push(format!(
                "given up on {}{more} after {} tries (still being copied, or a drive that stopped responding): import them by hand",
                names.join(", "),
                lcc_watch::MAX_ATTEMPTS
            ));
        }
        if !self.failed.is_empty() {
            let shown: Vec<String> = self.failed.iter().take(3).map(|(p, why)| format!("{}: {why}", name(p))).collect();
            let more = self.failed.len().saturating_sub(shown.len());
            let more = if more > 0 { format!(" and {more} more") } else { String::new() };
            parts.push(format!("{} shot(s) could not be imported ({}{more})", self.failed.len(), shown.join("; ")));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    /// The reply's parts: the report's, the shots waiting for another try and those given up on.
    fn fields(&self, gave_up: &[String]) -> Value {
        let mut o = serde_json::Map::new();
        for (k, v) in &self.report {
            o.insert((*k).to_string(), v.clone());
        }
        let waiting = self.retry.iter().filter(|p| !gave_up.contains(p)).count();
        if waiting > 0 {
            o.insert("retrying".into(), json!(waiting));
        }
        if !gave_up.is_empty() {
            o.insert("gaveUp".into(), json!(gave_up));
        }
        Value::Object(o)
    }
}

/// Give the new shots `ids` the develop settings (the copy groups) of shot `prev`.
fn same_as_previous(s: &mut Session, prev: PhotoId, ids: &[u64]) {
    let Some(from) = s.develop_of(prev).filter(|_| s.catalog.photo(prev).is_some_and(|p| !p.deleted)) else { return };
    let partial = s.dialogs.copy.extract(&from);
    let ops: Vec<_> = ids
        .iter()
        .map(|i| PhotoId(*i))
        .filter(|id| *id != prev)
        .filter_map(|id| s.develop_of(id).map(|d| (id, d)))
        .filter_map(|(id, d)| s.develop_op(id, lcc_develop::apply_partial(&d, &partial, 1.0), "Same as Previous"))
        .collect();
    if !ops.is_empty()
        && let Err(e) = s.commit("Same as Previous", lcc_catalog::Op::Batch { ops })
    {
        log::warn!("same as previous: {e}");
    }
}

/// The folder captures download into: the active session's, or a new session's in
/// `<library>/Tethered/<session>`.
fn capture_folder(s: &mut Session, p: &Value, c: &str) -> Result<PathBuf> {
    if let (_, Some(ses)) = load(s, c)?
        && ses.active
    {
        return Ok(PathBuf::from(ses.folder));
    }
    let dir = lib_dir(s, c)?;
    let name = lcc_tether::safe_session_name(str_param(p, "session").unwrap_or("Tethered Session"));
    let folder = dir.join("Tethered").join(&name);
    std::fs::create_dir_all(&folder).map_err(|e| bad(c, format!("{}: {e}", folder.display())))?;
    let mut sp = json!({"folder": folder.to_string_lossy(), "session": name});
    for k in ["preset", "metadataPreset", "keywords", "collection", "sameAsPrevious"] {
        if let Some(v) = p.get(k) {
            sp[k] = v.clone();
        }
    }
    s.execute("tether.start", &sp)?;
    Ok(folder)
}

/// A simulated shot: a small JPEG, different for each shot.
fn sim_shot(n: u32) -> Vec<u8> {
    let (w, h) = (96usize, 64usize);
    let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 2) as u8, (i / w * 3) as u8, (n.wrapping_mul(40) % 256) as u8]).collect();
    let img = lcc_codecs::EncodeImage::new(w as u32, h as u32, 3, lcc_codecs::Samples::U8(&px));
    lcc_codecs::encode_jpeg(&img, 85, lcc_codecs::ChromaSubsampling::S420, &lcc_codecs::EncodeMeta::default()).unwrap_or_default()
}

fn connect(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "tether.connect";
    let device = str_param(p, "device").map(str::trim).filter(|d| !d.is_empty()).unwrap_or("usb");
    // a library on disk first: shots need somewhere to land
    lib_dir(s, C)?;
    let make: Option<lcc_tether::ptp::sim::ShotMaker> = Some(Box::new(sim_shot));
    let cam =
        lcc_tether::link::connect(device, bool_or(p, "deleteFromCard", false), make).map_err(|e| bad(C, lcc_tether::link::fallback_message(&e)))?;
    match capture_folder(s, p, C) {
        Ok(folder) => lcc_tether::link::set_folder(&folder),
        Err(e) => {
            hang_up();
            return Err(e);
        }
    }
    let name = cam.get("name").and_then(Value::as_str).unwrap_or("camera");
    let cancel = Arc::new(AtomicBool::new(false));
    let guard = s.activity.start("tether", "Tethered: {camera}", Cancel::Flag(cancel.clone()));
    guard.name("camera", name);
    *connection() = Some(Connection { guard, cancel });
    Ok(cam)
}

fn capture(s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "tether.capture";
    if !lcc_tether::link::connected() {
        return Err(bad(C, "no camera connected (tether.connect); with studio capture, fire the camera from its own app"));
    }
    let folder = capture_folder(s, p, C)?;
    lcc_tether::link::set_folder(&folder);
    let files = lcc_tether::link::capture(&folder).map_err(|e| bad(C, e.to_string()))?;
    connection_tick();
    // downloaded files are complete: two scans import them now
    s.execute("tether.scan", &json!({"complete": files}))?;
    let r = s.execute("tether.scan", &json!({}))?;
    Ok(json!({"files": files, "imported": r["imported"], "newest": r["newest"], "error": r["error"]}))
}

fn set_camera(_s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "tether.camera.set";
    if let Some(b) = p.get("deleteFromCard").and_then(Value::as_bool) {
        lcc_tether::link::set_delete_from_card(b);
    }
    let Some(name) = str_param(p, "setting") else { return Ok(lcc_tether::link::status()) };
    let value = match p.get("value") {
        Some(Value::String(v)) => v.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return Err(bad(C, "missing `value`")),
    };
    lcc_tether::link::set(name, &value).map_err(|e| bad(C, e.to_string()))
}

/// One live view frame, decoded (RGBA, fitted within `max_edge`).
pub fn live_view_rgba(max_edge: u32) -> std::result::Result<lcc_raster::Rgba8, String> {
    let jpeg = lcc_tether::link::live_view_frame().map_err(|e| e.to_string())?;
    lcc_codecs::decode_thumbnail(&jpeg, max_edge).map(|t| t.image).map_err(|e| e.to_string())
}

fn live_view(_s: &mut Session, p: &Value) -> Result<Value> {
    const C: &str = "tether.liveView";
    if bool_or(p, "stop", false) {
        lcc_tether::link::stop_live_view();
        return Ok(json!({"live": false}));
    }
    let img = live_view_rgba(1024).map_err(|e| bad(C, e))?;
    Ok(json!({"live": true, "width": img.width, "height": img.height}))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            "tether.start",
            "Start Tethered Capture…",
            ["File", "Tethered Capture"],
            None,
            "{folder: the folder the camera software writes to, session?: name (default \"Studio Session\"; a new name starts a new session), copy?: bool (copy into Originals/<session>), preset?: develop preset id, metadataPreset?: name, keywords?: [..] | \"a, b\", naming?: template with {session} and rename tokens ({seq:4}, …; copy only), collection?: album name (default: the session name), skipExisting?: bool (default true)} → the session",
            always,
            start
        ),
        cmd!(
            "tether.settings",
            "Tethered Capture Settings",
            [],
            None,
            "{session?, copy?, preset?, metadataPreset?, keywords?, naming?, collection?, sameAsPrevious?: bool} (null clears) → the session",
            always,
            set
        ),
        cmd!(
            "tether.stop",
            "Stop Tethered Capture",
            ["File", "Tethered Capture"],
            None,
            "{end?: bool (forget the session)} → the session (inactive) or null",
            always,
            stop
        ),
        cmd!(query "tether.status", "Tethered Capture Status", [], None,
            "{} → the session {name, folder, copy, preset, metadataPreset, keywords, naming, collection, nextSeq, active, newest, shots} or null",
            always, |s, _| Ok(load(s, "tether.status")?.1.map(|x| x.to_json()).unwrap_or(Value::Null))),
        cmd!(
            "tether.connect",
            "Connect Camera…",
            ["File", "Tethered Capture"],
            None,
            "{device?: \"usb\" (first PTP camera, default) | \"usb:<bus>:<addr>\" | \"ptpip:<host>[:port]\" (Wi-Fi) | \"sim\" | \"sim-nikon\" (simulated), deleteFromCard?: bool, session?, preset?, metadataPreset?, keywords?, collection?, sameAsPrevious?}: shots download into the studio session's folder (a new session in <library>/Tethered/<session> when none is active) → the camera {name, vendor, link, canCapture, liveView, readouts}. A camera that can't be tethered natively is an error that says to use studio capture",
            always,
            connect
        ),
        cmd!("tether.disconnect", "Disconnect Camera", ["File", "Tethered Capture"], None, "{} → null", always, |_s, _p| {
            hang_up();
            Ok(Value::Null)
        }),
        cmd!(query "tether.cameras", "Tethered Cameras", [], None,
            "{simulated?: bool} → {cameras: [{id, name, vendor, kind}], error?}",
            always, |_s, p| Ok(lcc_tether::link::cameras(bool_or(p, "simulated", false)))),
        cmd!(query "tether.camera", "Tethered Camera Status", [], None,
            "{} → the connected camera {id, name, vendor, link, canCapture, liveView, deleteFromCard, downloaded, readouts: [{name: shutter|aperture|iso|wb|ev|battery, value, label, writable, choices}], note} or null",
            always, |_s, _p| Ok(lcc_tether::link::status())),
        cmd!(
            "tether.camera.set",
            "Set Camera Setting",
            [],
            None,
            "{setting: shutter|aperture|iso|wb|ev, value: a label from the readout's choices (\"1/250\", \"f/8\", \"ISO 400\", \"Daylight\", \"+0.3 EV\") or the raw PTP value} | {deleteFromCard: bool} → the camera",
            always,
            set_camera
        ),
        cmd!(
            "tether.capture",
            "Capture",
            ["File", "Tethered Capture"],
            None,
            "{}: fires the connected camera, downloads the shot into the session folder and imports it (the newest becomes the selection) → {files, imported, newest, error?}",
            always,
            capture
        ),
        cmd!(
            "tether.liveView",
            "Live View Frame",
            [],
            None,
            "{stop?: bool}: grabs one live view frame where the camera supports it → {live, width, height}",
            always,
            live_view
        ),
        cmd!(
            "tether.simShoot",
            "Press Simulated Shutter",
            [],
            None,
            "{}: the simulated camera (device \"sim\") takes a shot on its own, as if its shutter button was pressed → {handle} or null",
            always,
            |_s, _p| Ok(lcc_tether::link::sim_shoot().map(|h| json!({"handle": h})).unwrap_or(Value::Null))
        ),
        cmd!(
            "tether.scan",
            "Import New Shots",
            [],
            None,
            "{listing?: [[path, size, modified?: nanoseconds since 1970]], complete?: [path] (files the caller knows are finished)}: imports the watched folder's new shots (a file whose size and modification time held still since the last scan and that was left alone for 2 seconds; the camera link's own downloads need no wait); the newest becomes the selection → {active, imported: ids, newest, shots, error?: what the user is told (once): an import that failed as a whole (on its first try and when given up on), shots that failed on their own, shots given up on, the camera, warnings?, failed?, duplicates?, interrupted?, still_copying?, skippedByPlugin? (as library.import reports them), retrying?: n (shots offered again after a wait: the first retry is at once, then 4 s, 8 s, ... up to 5 minutes; the 8th failure of a shot gives up), gaveUp?: [path] (shots left alone: import them by hand)}",
            always,
            scan
        ),
    ]
}

#[cfg(test)]
#[path = "tether_tests.rs"]
mod tests;
