//! A failed save is an error, not a silent success: a command whose journal append fails returns
//! [`EngineError::NotSaved`]; its change stays applied and queued, and the next save writes it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use lcc_catalog::{Flag, MemStore, SnapshotPolicy, Store};
use serde_json::json;

use crate::library::LibraryStores;
use crate::{EngineError, Session};

/// A store whose writes fail while `fail` is set (a full or unplugged disk).
#[derive(Clone, Default)]
struct Flaky {
    files: MemStore,
    fail: Arc<AtomicBool>,
    /// Only snapshots fail (appends work).
    snapshots_only: bool,
    /// Only appends fail (a dead log handle; fresh files can still be written).
    appends_only: bool,
    /// Offer a background writer (the handle the presets saver writes through).
    background: bool,
    /// While set, writing `presets.json` waits (a share that answers slowly).
    hold: Arc<AtomicBool>,
    /// The failures are those of a full drive (told by the I/O error's kind), not another error.
    full: bool,
}

impl Flaky {
    fn failure(&self) -> std::io::Error {
        std::io::Error::new(if self.full { std::io::ErrorKind::StorageFull } else { std::io::ErrorKind::Other }, "disk full")
    }
    fn failing(&self) -> bool {
        self.fail.load(Ordering::SeqCst)
    }
    fn set_failing(&self, on: bool) {
        self.fail.store(on, Ordering::SeqCst);
    }
    /// The files as a crash at this moment would leave them.
    fn crash_copy(&self) -> Flaky {
        let m = MemStore::new();
        *m.files.lock().unwrap() = self.files.files.lock().unwrap().clone();
        Flaky { files: m, ..Default::default() }
    }
}

impl Store for Flaky {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        while name == "presets.json" && self.hold.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        if self.failing() && !self.appends_only {
            return Err(self.failure());
        }
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if self.failing() && !self.snapshots_only {
            return Err(self.failure());
        }
        self.files.append(name, data)
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)
    }
    fn describe(&self) -> String {
        "flaky".into()
    }
    fn background_writer(&self) -> Option<Box<dyn Store>> {
        self.background.then(|| Box::new(self.clone()) as Box<dyn Store>)
    }
}

fn open(store: &Flaky, seed: bool) -> Session {
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    s.open_library_in(stores, seed).unwrap();
    s
}

#[test]
fn failed_append_fails_the_command_and_is_retried() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    store.set_failing(true);

    let e = s.execute("photo.rate", &json!({"rating": 4})).unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)), "{e:?}");
    let msg = e.to_string();
    assert!(
        msg.starts_with("saved in memory but not written to disk: ") && msg.contains("disk full") && msg.ends_with("the app will retry"),
        "{msg}"
    );
    // applied in memory, undoable, queued
    assert_eq!(s.catalog.photo(id).unwrap().rating, 4);
    assert!(!s.undo.is_empty());
    assert_eq!(s.unsaved().map(|u| u.0), Some(1));
    // queries and commands that change nothing are unaffected (they retry the queue but report their own result)
    let info = s.execute("library.info", &json!({})).unwrap();
    assert_eq!(info["unsavedOps"], 1, "{info}");
    assert!(info["unsavedError"].as_str().unwrap().contains("disk full"), "{info}");
    s.execute("library.select", &json!({"ids": [id.0]})).unwrap();
    // a second change fails too; both stay queued, in order
    let e = s.execute("photo.flag", &json!({"flag": "pick"})).unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)));
    assert_eq!(s.unsaved().map(|u| u.0), Some(2));
    // the frame loop backs off instead of retrying every frame
    s.persist_if_dirty();
    assert_eq!(s.unsaved().map(|u| u.0), Some(2));
    // a crash now loses only the unsaved changes; the earlier ones are on disk
    assert_eq!(open(&store.crash_copy(), true).catalog.photo(id).unwrap().rating, 1);

    // the disk comes back: the next save writes the whole queue
    store.set_failing(false);
    s.execute("library.info", &json!({})).unwrap();
    assert_eq!(s.unsaved(), None);
    assert!(s.library.as_ref().unwrap().last_error.is_none());
    let expect = s.catalog.to_snapshot();
    drop(s); // no close: like a crash
    let s2 = open(&store, true);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    let p = s2.catalog.photo(id).unwrap();
    assert_eq!((p.rating, p.flag), (4, Flag::Pick));
}

/// Undo is a command like any other: a failed write of its op is reported, and retried.
#[test]
fn failed_append_of_undo_is_reported_and_retried() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    let before = s.catalog.photo(id).unwrap().rating;
    s.execute("photo.rate", &json!({"rating": 3})).unwrap();
    store.set_failing(true);
    assert!(matches!(s.execute("edit.undo", &json!({})), Err(EngineError::NotSaved(_))));
    assert_eq!(s.catalog.photo(id).unwrap().rating, before);
    store.set_failing(false);
    s.persist().unwrap();
    drop(s);
    assert_eq!(open(&store, true).catalog.photo(id).unwrap().rating, before);
}

/// A failed compaction is not a failed command: the command's own records were appended.
#[test]
fn failed_snapshot_does_not_fail_the_command() {
    let store = Flaky { snapshots_only: true, ..Default::default() };
    let mut s = open(&store, false);
    s.library.as_mut().unwrap().journal_mut().policy = SnapshotPolicy { max_records: 1, max_bytes: u64::MAX };
    store.set_failing(true);
    s.execute("album.create", &json!({"name": "A"})).unwrap();
    s.execute("album.create", &json!({"name": "B"})).unwrap();
    assert_eq!(s.unsaved(), None);
    assert!(s.library.as_ref().unwrap().last_error.is_some(), "the compaction failure is reported");
    drop(s);
    store.set_failing(false);
    assert_eq!(open(&store, false).catalog.albums().count(), 2);
}

/// Issue #101: quitting while the log can't be appended still saves the queued changes in the closing snapshot (fresh
/// file) and reports success; they are not appended again later.
#[test]
fn close_saves_queued_changes_in_the_snapshot_when_appends_fail() {
    let store = Flaky { appends_only: true, ..Default::default() };
    let mut s = open(&store, true);
    let id = s.selection.active.unwrap();
    store.set_failing(true);
    assert!(matches!(s.execute("photo.rate", &json!({"rating": 4})), Err(EngineError::NotSaved(_))));
    assert!(matches!(s.execute("photo.flag", &json!({"flag": "pick"})), Err(EngineError::NotSaved(_))));
    assert_eq!(s.unsaved().map(|u| u.0), Some(2));
    s.close_library().unwrap();
    assert_eq!(s.unsaved(), None);
    assert!(s.pending_log.is_empty());
    let expect = s.catalog.to_snapshot();
    drop(s);
    store.set_failing(false);
    let mut s2 = open(&store, true);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    let p = s2.catalog.photo(id).unwrap();
    assert_eq!((p.rating, p.flag), (4, Flag::Pick));
    // later edits continue after the absorbed ops
    s2.execute("photo.rate", &json!({"rating": 2})).unwrap();
    let expect = s2.catalog.to_snapshot();
    drop(s2);
    assert_eq!(open(&store, true).catalog.to_snapshot(), expect);
}

/// With neither log nor snapshot writable, closing fails with `NotSaved`; changes stay queued (a later retry can save).
#[test]
fn close_fails_when_nothing_can_be_saved() {
    let store = Flaky::default();
    let mut s = open(&store, true);
    store.set_failing(true);
    assert!(s.execute("photo.rate", &json!({"rating": 4})).is_err());
    let e = s.close_library().unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)), "{e:?}");
    assert_eq!(s.unsaved().map(|u| u.0), Some(1));
    store.set_failing(false);
    s.close_library().unwrap();
    assert_eq!(s.unsaved(), None);
}

/// Issue #2266: an unwritable presets.json is not only logged: the preset counts as unsaved (top bar warns, web backup
/// refuses) until a later save writes it.
#[test]
fn a_preset_that_cannot_be_written_counts_as_unsaved_until_it_is() {
    let files = Flaky::default();
    let mut s = Session::new();
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    assert!(s.unsaved().is_none());
    files.set_failing(true);
    s.execute("preset.create", &json!({"name": "Mine"})).unwrap();
    let (n, why) = s.unsaved().expect("the preset is unsaved");
    assert_eq!(n, 1);
    assert!(why.contains("presets") && why.contains("disk full"), "{why}");
    let stored = |f: &Flaky| f.files.files.lock().unwrap().get("presets.json").cloned().unwrap_or_default();
    assert!(!String::from_utf8_lossy(&stored(&files)).contains("Mine"));
    // still failing: still unsaved
    s.persist().unwrap();
    assert!(s.unsaved().is_some());
    files.set_failing(false);
    s.persist().unwrap();
    assert!(s.unsaved().is_none(), "written once the disk works again");
    assert!(String::from_utf8_lossy(&stored(&files)).contains("Mine"));
}

/// A store whose log is written "by a thread of its own" as natively: an append is handed over at once, a failed write
/// shows later in [`Store::log_progress`]. Log writes and the post-snapshot log reset can be made to fail.
#[derive(Clone, Default)]
struct ThreadedLog {
    files: MemStore,
    /// The next log writes fail (a full disk); what was handed over is left out.
    log_fails: Arc<AtomicBool>,
    /// Replacing the log (its reset after a snapshot) fails.
    reset_fails: Arc<AtomicBool>,
    /// Writing a snapshot (any file but the log) fails.
    snapshot_fails: Arc<AtomicBool>,
    /// (durable length of the log, why a write failed)
    progress: Arc<std::sync::Mutex<(u64, Option<String>)>>,
    /// A failed write the thread hasn't reported yet.
    unreported: Arc<std::sync::Mutex<Option<String>>>,
}

impl ThreadedLog {
    /// The thread gets round to reporting its failed write.
    fn report_failure(&self) {
        let why = self.unreported.lock().unwrap().take();
        self.progress.lock().unwrap().1 = why;
    }
}

impl Store for ThreadedLog {
    fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }
    fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if name == lcc_catalog::journal::LOG {
            if self.reset_fails.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("share unavailable"));
            }
            *self.progress.lock().unwrap() = (data.len() as u64, None);
        } else if self.snapshot_fails.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("share unavailable"));
        }
        self.files.write_atomic(name, data)
    }
    fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        if name != lcc_catalog::journal::LOG {
            return self.files.append(name, data);
        }
        let mut p = self.progress.lock().unwrap();
        let mut unreported = self.unreported.lock().unwrap();
        if p.1.is_some() || unreported.is_some() {
            return Ok(()); // left out until the log is cut back or replaced, as the thread does
        }
        if self.log_fails.load(Ordering::SeqCst) {
            *unreported = Some("no space left on the device".into());
            return Ok(());
        }
        self.files.append(name, data)?;
        p.0 += data.len() as u64;
        Ok(())
    }
    fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
        self.files.truncate(name, len)?;
        if name == lcc_catalog::journal::LOG {
            let mut p = self.progress.lock().unwrap();
            *p = (p.0.min(len), None);
        }
        Ok(())
    }
    fn describe(&self) -> String {
        "threaded log".into()
    }
    fn log_progress(&self, name: &str) -> Option<lcc_catalog::store::LogProgress> {
        (name == lcc_catalog::journal::LOG).then(|| {
            let p = self.progress.lock().unwrap();
            lcc_catalog::store::LogProgress {
                durable_len: p.0,
                failed: p.1.clone().map(|why| lcc_catalog::store::LogFailure::new(std::io::ErrorKind::Other, why)),
            }
        })
    }
}

fn open_threaded(store: &ThreadedLog, seed: bool) -> (Session, lcc_catalog::LoadReport) {
    let mut s = Session::new();
    let stores = LibraryStores { dir: "threaded".into(), catalog: Box::new(store.clone()), files: Box::new(MemStore::new()), on_disk: false };
    let report = s.open_library_in(stores, seed).unwrap().clone();
    (s, report)
}

/// A log write fails, the snapshot saving what it lost is durable, then the post-snapshot log reset fails (stalled
/// share): the command succeeds and the change is never appended again (it used to be appended under a new number and
/// replayed twice on open: duplicate History step, or a duplicate added photo counted as a failure).
#[test]
fn a_change_a_durable_snapshot_saved_is_not_appended_again_when_the_log_reset_fails() {
    let store = ThreadedLog::default();
    let (mut s, _) = open_threaded(&store, true);
    let id = s.selection.active.unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    store.log_fails.store(true, Ordering::SeqCst);
    s.execute("photo.rate", &json!({"rating": 4})).unwrap(); // handed over; its write fails afterwards
    store.log_fails.store(false, Ordering::SeqCst);
    store.report_failure();
    store.reset_fails.store(true, Ordering::SeqCst);
    // the next append finds the lost one and is refused; a snapshot saves both, then the log reset fails
    let journal = |s: &Session| (s.library.as_ref().unwrap().journal().seq(), s.library.as_ref().unwrap().journal().lost());
    let (seq, lost) = journal(&s);
    let flagged = s.execute("photo.flag", &json!({"flag": "pick"}));
    assert_eq!(journal(&s), (seq + lost + 1, 0), "the snapshot holds the lost and the queued change");
    assert!(flagged.is_ok(), "the change is saved: {flagged:?}");
    assert!(s.pending_log.is_empty(), "so it is not queued for the log any more");
    assert_eq!(s.unsaved(), None);
    store.reset_fails.store(false, Ordering::SeqCst);
    s.execute("photo.rate", &json!({"rating": 2})).unwrap();
    s.flush_catalog().unwrap();
    let expect = s.catalog.to_snapshot();
    drop(s);
    let (s2, r) = open_threaded(&store, true);
    assert_eq!(s2.catalog.to_snapshot(), expect);
    let p = s2.catalog.photo(id).unwrap();
    assert_eq!((p.rating, p.flag), (2, Flag::Pick));
    assert_eq!((r.replayed, r.failed), (1, 0), "only the change after the snapshot replays: {r:?}");
}

/// The user's last edit is handed to the log thread, whose write then fails: nothing runs a command after it, so only
/// the frame loop (`persist_if_dirty`) can learn of it. It must say the change is unsaved while the snapshot that
/// would save it fails too, and not by every frame (it backs off).
#[test]
fn a_log_write_that_fails_after_the_last_command_is_reported_by_the_frame_loop() {
    let store = ThreadedLog::default();
    let (mut s, _) = open_threaded(&store, true);
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    store.log_fails.store(true, Ordering::SeqCst);
    s.execute("photo.rate", &json!({"rating": 4})).unwrap(); // handed over; its write fails afterwards
    store.log_fails.store(false, Ordering::SeqCst);
    store.report_failure();
    store.snapshot_fails.store(true, Ordering::SeqCst);
    assert_eq!(s.unsaved(), None, "nothing has looked at the log thread yet");
    s.persist_if_dirty();
    let (n, why) = s.unsaved().expect("the lost change is reported as unsaved");
    assert!(n >= 1 && !why.is_empty(), "{n} {why}");
    // a second frame is within the pause: no new snapshot attempt, still unsaved
    let lost = s.library.as_ref().unwrap().journal().lost();
    s.persist_if_dirty();
    assert_eq!((s.library.as_ref().unwrap().journal().lost(), s.unsaved().map(|u| u.0)), (lost, Some(n)));
}

/// The same failure with a working disk: the frame loop alone gets the lost change saved (a snapshot), with no
/// further command, and the library reports nothing unsaved afterwards.
#[test]
fn the_frame_loop_saves_a_change_the_log_thread_failed_to_write() {
    let store = ThreadedLog::default();
    let (mut s, _) = open_threaded(&store, true);
    let id = s.selection.active.unwrap();
    s.execute("photo.rate", &json!({"rating": 1})).unwrap();
    store.log_fails.store(true, Ordering::SeqCst);
    s.execute("photo.rate", &json!({"rating": 4})).unwrap();
    store.log_fails.store(false, Ordering::SeqCst);
    store.report_failure();
    s.persist_if_dirty();
    assert_eq!(s.unsaved(), None);
    assert_eq!(s.library.as_ref().unwrap().journal().lost(), 0);
    drop(s);
    let (s2, _) = open_threaded(&store, true);
    assert_eq!(s2.catalog.photo(id).unwrap().rating, 4, "the change reached the disk without another command");
}

/// A session saving in the background, its presets store, and the handle on that store.
fn background_session() -> (Session, Flaky) {
    let files = Flaky { background: true, ..Default::default() };
    let mut s = Session::new();
    s.background_saves = true;
    let stores = LibraryStores { dir: "flaky".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    (s, files)
}

fn stored_presets(f: &Flaky) -> String {
    String::from_utf8_lossy(&f.files.files.lock().unwrap().get("presets.json").cloned().unwrap_or_default()).into_owned()
}

/// Issue #2266 for the desktop app (presets.json written on the saver's thread): handing over the save is not saving.
/// A failed write keeps the presets unsaved (top bar warns, backup refuses), also during the retry, until the saver
/// reports a write that landed.
#[test]
fn a_background_presets_save_that_fails_keeps_the_presets_unsaved_until_a_write_lands() {
    let (mut s, files) = background_session();
    assert!(s.unsaved().is_none());
    files.set_failing(true);
    s.execute("preset.create", &json!({"name": "Mine"})).unwrap();
    // the hand-off is not a save: nothing says saved before the saver answers; a later failure is seen by the frame
    // loop without another command
    s.flush_presets();
    s.persist_if_dirty();
    let (n, why) = s.unsaved().expect("the failed background save is unsaved");
    assert_eq!(n, 1);
    assert!(why.contains("presets") && why.contains("disk full"), "{why}");
    s.flush_presets();
    // the retry handed over after the failure fails too: still unsaved (it was reset at the hand-off before)
    s.persist().unwrap();
    s.flush_presets();
    s.persist().unwrap();
    assert!(s.unsaved().is_some(), "still failing: still unsaved");
    assert!(!stored_presets(&files).contains("Mine"));
    files.set_failing(false);
    s.flush_presets();
    // the saver reports the failure it has, the presets are handed over again, and only the write landing clears it
    s.persist().unwrap();
    s.flush_presets();
    s.persist().unwrap();
    assert!(stored_presets(&files).contains("Mine"), "the retry wrote the file");
    assert!(s.unsaved().is_none(), "written once the disk works again");
}

/// Closing while the presets save still runs past the wait: the newest presets may not be on disk, so closing says so
/// (error, presets count as unsaved) instead of only logging; no second write of the same file starts meanwhile.
#[test]
fn closing_while_the_presets_save_is_still_running_says_so() {
    let (mut s, files) = background_session();
    files.hold.store(true, Ordering::SeqCst);
    crate::presets_save::tests::FLUSH_WAIT_OVERRIDE.with(|c| c.set(Some(std::time::Duration::from_millis(50))));
    s.execute("preset.create", &json!({"name": "Slow"})).unwrap();
    let identity = s.library_identity.clone();
    let e = s.close_library().unwrap_err();
    assert!(matches!(e, EngineError::NotSaved(_)), "{e:?}");
    assert!(e.to_string().contains("still running"), "{e}");
    assert!(s.unsaved().is_some(), "counts as unsaved");
    // an error says "still open" to the callers (switching libraries, renaming the catalog): nothing was closed
    assert!(s.library.is_some() && Arc::ptr_eq(&identity, &s.library_identity), "the library was closed under a refused close");
    // the share answers at last: the write the saver had lands, and the library, still open, closes cleanly
    files.hold.store(false, Ordering::SeqCst);
    crate::presets_save::tests::FLUSH_WAIT_OVERRIDE.with(|c| c.set(None));
    s.close_library().unwrap();
    assert!(!Arc::ptr_eq(&identity, &s.library_identity), "the second close closed it");
    assert!(stored_presets(&files).contains("Slow"), "the save that was running finished");
    assert!(s.unsaved().is_none(), "and the presets count as saved");
}

/// A failed write at close is made again in the close (the saver's failure is not lost with the session).
#[test]
fn closing_after_a_failed_background_presets_save_writes_them_in_the_close() {
    let (mut s, files) = background_session();
    files.set_failing(true);
    s.execute("preset.create", &json!({"name": "Late"})).unwrap();
    s.flush_presets();
    files.set_failing(false);
    s.close_library().unwrap();
    assert!(stored_presets(&files).contains("Late"));
    assert!(s.unsaved().is_none());
}

/// A prefs.json whose `cropAspects` isn't an object (hand-edited or newer file) still opens: that list is the default,
/// every other preference is read, the file is not set aside as damaged.
#[test]
fn a_crop_aspects_value_of_the_wrong_kind_does_not_discard_the_other_preferences() {
    for bad in [json!(5), json!("wide"), json!([1, 2]), json!(null), json!({"custom": 3, "hidden": "all"})] {
        let files = MemStore::new();
        files.set("prefs.json", serde_json::to_vec(&json!({"holdView": true, "cropAspects": bad})).unwrap());
        let mut s = Session::new();
        let stores = LibraryStores { dir: "prefs".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
        s.open_library_in(stores, true).unwrap();
        assert!(s.hold_view, "the other preferences are read ({bad})");
        assert_eq!(s.crop_aspects, Default::default(), "{bad}");
        let keys: Vec<String> = files.files.lock().unwrap().keys().cloned().collect();
        assert!(!keys.iter().any(|k| k.contains("corrupt")), "prefs.json was set aside as damaged ({bad}): {keys:?}");
    }
}

/// Lists in presets.json cut to their limit say so (the next save writes the cut list back).
#[test]
fn a_profile_list_cut_to_its_limit_on_load_is_reported() {
    let ids: Vec<String> = (0..10_001).map(|i| format!("lut:{i}")).collect();
    let files = MemStore::new();
    files.set("presets.json", serde_json::to_vec(&json!({"profileHidden": ids})).unwrap());
    let mut s = Session::new();
    let stores = LibraryStores { dir: "cut".into(), catalog: Box::new(MemStore::new()), files: Box::new(files), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    assert_eq!(s.profile_hidden.len(), 10_000);
    let w = s.take_library_warnings();
    assert!(w.iter().any(|m| m.contains("profileHidden") && m.contains("10001")), "{w:?}");
    // within the limit: nothing to say
    let files = MemStore::new();
    files.set("presets.json", serde_json::to_vec(&json!({"profileHidden": ["a", "b"]})).unwrap());
    let mut s = Session::new();
    let stores = LibraryStores { dir: "kept".into(), catalog: Box::new(MemStore::new()), files: Box::new(files), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    assert!(s.take_library_warnings().is_empty());
}

/// A new session over a library whose presets.json is `presets` and prefs.json is `prefs`.
fn open_with(prefs: Option<serde_json::Value>, presets: Option<serde_json::Value>) -> Session {
    let files = MemStore::new();
    if let Some(p) = prefs {
        files.set("prefs.json", serde_json::to_vec(&p).unwrap());
    }
    if let Some(p) = presets {
        files.set("presets.json", serde_json::to_vec(&p).unwrap());
    }
    let mut s = Session::new();
    let stores = LibraryStores { dir: "load".into(), catalog: Box::new(MemStore::new()), files: Box::new(files), on_disk: false };
    s.open_library_in(stores, true).unwrap();
    s
}

/// Camera-body map and hidden-profile list are cut at 10 000 entries: at the limit nothing is said, one past says so
/// (keeps the first 10 000).
#[test]
fn the_profile_lists_are_cut_past_exactly_ten_thousand_and_only_then_reported() {
    let ids = |n: usize| (0..n).map(|i| format!("lut:{i}")).collect::<Vec<_>>();
    let bodies = |n: usize| (0..n).map(|i| (format!("Body {i:05}"), json!(format!("lut:{i}")))).collect::<serde_json::Map<_, _>>();
    for (n, said) in [(9_999, false), (10_000, false), (10_001, true)] {
        let s_body = {
            let mut s = open_with(None, Some(json!({"bodyProfiles": bodies(n)})));
            let w = s.take_library_warnings();
            assert_eq!(s.body_profiles.len(), n.min(10_000), "bodyProfiles of {n}");
            w
        };
        assert_eq!(s_body.iter().any(|m| m.contains("bodyProfiles") && m.contains(&n.to_string())), said, "bodyProfiles of {n}: {s_body:?}");
        let mut s = open_with(None, Some(json!({"profileHidden": ids(n)})));
        let w = s.take_library_warnings();
        assert_eq!(s.profile_hidden.len(), n.min(10_000), "profileHidden of {n}");
        assert_eq!(w.iter().any(|m| m.contains("profileHidden")), said, "profileHidden of {n}: {w:?}");
    }
}

/// What the profile-edits limits cut is said too (the next save writes the cut set back).
#[test]
fn profile_edits_cut_on_load_are_reported() {
    let mut s = open_with(None, Some(json!({"profileEdits": {"names": {"": "Nameless", "lut:a": "Kept"}}})));
    assert_eq!(s.profile_edits.names.keys().collect::<Vec<_>>(), ["lut:a"]);
    let w = s.take_library_warnings();
    assert!(w.iter().any(|m| m.contains("profileEdits")), "{w:?}");
    let mut s = open_with(None, Some(json!({"profileEdits": {"names": {"lut:a": "Kept"}}})));
    assert!(s.take_library_warnings().is_empty(), "nothing cut: nothing said");
}

/// Curve presets and crop aspects the load leaves out are said (library warnings), not only logged; the next save
/// writes the lists without them.
#[test]
fn curve_presets_and_crop_aspects_left_out_on_load_are_reported() {
    let long: Vec<[f64; 2]> = (0..300).map(|i| [f64::from(i) / 300.0, 0.5]).collect();
    let prefs = json!({
        "curvePresets": [
            {"name": "Good", "master": [[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]},
            {"name": "Too long", "master": long}
        ],
        "cropAspects": {"custom": [{"name": "Wide", "aspect": [0.0, 1.0]}], "hidden": ["not-a-ratio"]}
    });
    let mut s = open_with(Some(prefs), None);
    assert_eq!(s.curve_presets.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Good"]);
    let w = s.take_library_warnings();
    assert!(w.iter().any(|m| m.contains("curve preset") && m.contains("Too long")), "{w:?}");
    assert!(w.iter().any(|m| m.contains("crop aspect")), "{w:?}");
    // a clean file says nothing
    let clean = json!({"curvePresets": [{"name": "Good", "master": [[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]]}]});
    let mut s = open_with(Some(clean), None);
    assert_eq!(s.curve_presets.len(), 1);
    assert!(s.take_library_warnings().is_empty());
}

/// PINNED current behaviour (design question open: per-entry tolerance for prefs.json's typed lists): one wrong-typed
/// curve preset fails the whole prefs.json: set aside as `.corrupt-*`, said, every preference default this session
/// (unlike `cropAspects`, which never costs the file).
#[test]
fn a_curve_preset_of_the_wrong_type_sets_the_whole_prefs_file_aside() {
    for bad in [json!([{"name": 5}]), json!([{"name": "x", "master": "s"}]), json!({}), json!([7])] {
        let files = MemStore::new();
        files.set("prefs.json", serde_json::to_vec(&json!({"holdView": true, "curvePresets": bad})).unwrap());
        let mut s = Session::new();
        let stores = LibraryStores { dir: "bad".into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
        s.open_library_in(stores, true).unwrap();
        assert!(!s.hold_view, "the other preferences are the defaults ({bad})");
        assert!(s.curve_presets.is_empty());
        let keys: Vec<String> = files.files.lock().unwrap().keys().cloned().collect();
        assert!(keys.iter().any(|k| k.starts_with("prefs.json.corrupt-")), "kept for the person: {keys:?}");
        let w = s.take_library_warnings();
        assert!(w.iter().any(|m| m.contains("prefs.json") && m.contains("damaged")), "{w:?}");
    }
}

/// File-name templates without a name, and user presets that cannot be kept, are said when the load leaves them out.
#[test]
fn naming_presets_and_user_presets_left_out_on_load_are_reported() {
    let builtin_id = crate::presets::builtin()[0].id.clone();
    let prefs = json!({"namingPresets": [{"name": "  ", "template": "{n}"}, {"name": "Kept", "template": "{n}"}]});
    let presets = json!({"user": [
        {"id": builtin_id, "name": "Shadow", "group": "G", "settings": {}},
        {"id": "user.marked", "name": "Marked built-in", "group": "G", "settings": {}, "builtin": true},
    ]});
    let mut s = open_with(Some(prefs), Some(presets));
    assert_eq!(s.naming_presets.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Kept"]);
    let w = s.take_library_warnings();
    assert!(w.iter().any(|m| m.contains("file-name template")), "{w:?}");
    assert!(w.iter().any(|m| m.contains("built-in preset") && m.contains("left out")), "{w:?}");
    // the entry marked built-in by hand is a user preset, so the next save keeps it
    let marked = s.presets.iter().find(|p| p.id == "user.marked").expect("kept");
    assert!(!marked.builtin);
    let text = crate::library::presets_json(&s).unwrap();
    assert!(text.contains("Marked built-in"), "the next save writes it");
}

/// A malformed `previews` value in catalog-settings.json is said; preview settings are the others'. On-disk libraries
/// only (runs the on-disk open).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_malformed_previews_setting_in_the_catalog_settings_is_reported() {
    let dir = std::env::temp_dir().join(format!("lcc-q1-previews-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    {
        let mut s = Session::new();
        s.open_library(&dir, false).unwrap();
        s.close_library().unwrap();
    }
    let mut cs = lcc_catalog::library::CatalogSettings::load(&dir);
    cs.previews = Some(json!({"standardEdge": "huge"}));
    cs.save(&dir).unwrap();
    let mut s = Session::new();
    s.open_library(&dir, false).unwrap();
    let w = s.take_library_warnings();
    s.close_library().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(w.iter().any(|m| m.contains("preview settings")), "{w:?}");
}

/// An inline write of presets.json (no background saving, or a store that cannot) tells the saver what the file holds
/// now: bytes cached from an earlier write must not be taken for the file's content, else the next background save of
/// those older bytes is "unchanged" and never written.
#[test]
fn an_inline_presets_write_makes_the_saver_forget_what_it_cached() {
    let (mut s, files) = background_session();
    let a = s.execute("preset.create", &json!({"name": "A"})).unwrap()["id"].as_str().unwrap().to_string();
    s.flush_presets();
    s.persist().unwrap();
    assert!(stored_presets(&files).contains("\"A\"") && !stored_presets(&files).contains("\"B\""));
    // an inline write of another state: the file holds it, the saver's cache still says "A only"
    s.background_saves = false;
    let b = s.execute("preset.create", &json!({"name": "B"})).unwrap()["id"].as_str().unwrap().to_string();
    assert!(stored_presets(&files).contains("\"B\""), "written inline");
    // back to "A only", saved by the saver: those bytes differ from the file, so they are written
    s.background_saves = true;
    s.execute("preset.delete", &json!({"id": b})).unwrap();
    s.flush_presets();
    s.persist().unwrap();
    let on_disk = stored_presets(&files);
    assert!(on_disk.contains(&a) && !on_disk.contains("\"B\""), "the file still holds the inline write: {on_disk}");
}

/// Closing the library tells the saver (which outlives it) to forget its cache, so the next library in the session
/// compares its first save with its own file.
#[test]
fn closing_the_library_makes_the_saver_forget_what_it_cached() {
    let (mut s, _files) = background_session();
    s.execute("preset.create", &json!({"name": "A"})).unwrap();
    s.flush_presets();
    s.persist().unwrap();
    let cached = |s: &Session| s.presets_saver.as_ref().expect("the saver started").cached_hashes();
    assert_eq!(cached(&s), 1, "the saver remembers what it wrote");
    s.close_library().unwrap();
    assert_eq!(cached(&s), 0, "the closed library's file is not trusted by the next one");
}

/// So does closing one whose catalog an internal error left half changed: its presets are sound, and are on disk.
#[test]
fn closing_a_torn_library_saves_its_presets_and_makes_the_saver_forget_them() {
    let (mut s, files) = background_session();
    s.execute("preset.create", &json!({"name": "A"})).unwrap();
    lcc_catalog::fault::arm(lcc_catalog::fault::Fault::PanicInApply);
    let op = lcc_catalog::Op::SetRating { id: lcc_catalog::PhotoId(1), rating: 1 };
    let torn = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| s.catalog.apply(op)));
    lcc_catalog::fault::disarm();
    assert!(torn.is_err() && s.is_torn());
    s.close_library().unwrap();
    assert!(stored_presets(&files).contains("\"A\""));
    assert_eq!(s.presets_saver.as_ref().expect("the saver started").cached_hashes(), 0);
}

/// A library whose own presets.json (`presets`, or none) is read by a session that had another library open.
fn switch_to(s: &mut Session, name: &str, presets: Option<serde_json::Value>) -> MemStore {
    s.close_library().unwrap();
    let files = MemStore::new();
    if let Some(p) = presets {
        files.set("presets.json", serde_json::to_vec(&p).unwrap());
    }
    let stores = LibraryStores { dir: name.into(), catalog: Box::new(MemStore::new()), files: Box::new(files.clone()), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    files
}

fn user_names(s: &Session) -> Vec<String> {
    s.presets.iter().filter(|p| !p.builtin).map(|p| format!("{}={}", p.id, p.name)).collect()
}

/// In a library's own store (session has no app store), switching libraries shows only the new library's user presets:
/// the old library's are not carried over nor written into the new presets.json on the next save. (The settings panel
/// switches libraries on the same session.)
#[test]
fn a_library_switch_shows_only_the_new_librarys_own_presets() {
    let preset = |id: &str, name: &str| json!({"id": id, "name": name, "group": "G", "settings": {}});
    let mut s = Session::new();
    let a = MemStore::new();
    a.set("presets.json", serde_json::to_vec(&json!({"user": [preset("a-only", "From A"), preset("same", "A's same")]})).unwrap());
    let stores = LibraryStores { dir: "a".into(), catalog: Box::new(MemStore::new()), files: Box::new(a), on_disk: false };
    s.open_library_in(stores, false).unwrap();
    assert!(!s.uses_app_store());
    assert_eq!(user_names(&s), ["a-only=From A", "same=A's same"]);

    // a library with no presets.json of its own (a new one): no user presets at all
    let b = switch_to(&mut s, "b", None);
    assert_eq!(user_names(&s), Vec::<String>::new(), "library B has none of its own");
    s.presets.iter_mut().for_each(|_| {});
    s.persist().unwrap();
    s.flush_presets();
    let written = String::from_utf8_lossy(&b.get("presets.json").unwrap_or_default()).into_owned();
    assert!(!written.contains("From A") && !written.contains("a-only"), "A's presets were written into B's presets.json: {written}");

    // a library whose own preset has the id of one A had: B's is the one shown, without a warning about a built-in id
    let a = switch_to(&mut s, "a-again", Some(json!({"user": [preset("a-only", "From A"), preset("same", "A's same")]})));
    drop(a);
    let b = switch_to(&mut s, "b2", Some(json!({"user": [preset("same", "From B")]})));
    assert_eq!(user_names(&s), ["same=From B"]);
    let warnings = s.take_library_warnings();
    assert!(!warnings.iter().any(|w| w.contains("presets.json")), "{warnings:?}");
    s.presets.iter_mut().for_each(|_| {});
    s.persist().unwrap();
    s.flush_presets();
    let written = String::from_utf8_lossy(&b.get("presets.json").unwrap_or_default()).into_owned();
    assert!(written.contains("From B"), "{written}");
    assert!(!written.contains("From A") && !written.contains("A's same") && !written.contains("a-only"), "{written}");
}

/// A full drive is told by the kind of the I/O error, through the log writer's and the journal's errors to the command: it is
/// `DiskFull` where another write failure is `NotSaved`, and both are the same kind of reply (`notSaved`).
#[test]
fn a_full_drive_is_told_by_its_kind_and_another_failure_is_not() {
    for (full, wanted_full) in [(true, true), (false, false)] {
        let store = Flaky { full, ..Default::default() };
        let mut s = open(&store, true);
        store.set_failing(true);
        let e = s.execute("photo.rate", &json!({"rating": 4})).unwrap_err();
        assert_eq!(matches!(e, EngineError::DiskFull(_)), wanted_full, "{e:?}");
        assert_eq!(matches!(e, EngineError::NotSaved(_)), !wanted_full, "{e:?}");
        assert_eq!(e.kind(), crate::ErrorKind::NotSaved);
        // the text of an error says nothing: a message that merely mentions a full disk is not one
        assert!(e.to_string().contains("disk full"));
        // once there is room the queued change is written
        store.set_failing(false);
        s.persist().unwrap();
    }
}
