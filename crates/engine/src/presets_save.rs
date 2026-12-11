//! `presets.json` saved off the UI thread.
//!
//! A whole Lightroom collection import is 10 000+ presets / ~40 MB JSON; every preset-list, favourite-profile or
//! recently-applied change used to serialize, hash and write all of it on the UI thread (10 s frame, TEST-NOTES
//! 2026-10-16). Now the session hands a snapshot (list shared copy-on-write: no copy) to one background thread, which
//! writes the newest (older waiting ones dropped) and skips a write whose bytes are already on disk.
//!
//! Only for stores writable from another thread ([`Store::background_writer`]) and sessions that ask
//! ([`crate::Session::background_saves`], desktop app); everything else saves at once. Closing the library/dropping
//! the session waits for the save in progress. A failed background save is reported to the next persist, which marks
//! presets unsaved (warning, backups refuse) and saves again; they stay unsaved until the saver reports a landed write
//! ([`Saver::take_outcome`]), not merely a hand-off. A worker panic is a failed save too (caught; worker continues).
//!
//! Ported from OneSlips' fork (PERF-UI-STALL).

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use lcc_catalog::Store;
use lcc_develop::Preset;
use serde::Serialize;

/// What `presets.json` holds at a moment (cheap: the list is shared).
pub(crate) struct Snapshot {
    items: Arc<Vec<Preset>>,
    folders: Vec<String>,
    profile_favorites: Vec<String>,
    profile_recent: Vec<String>,
    at_import: Vec<String>,
    hidden: Vec<String>,
    builtin_names: std::collections::BTreeMap<String, String>,
    builtin_groups: std::collections::BTreeMap<String, String>,
    profile_hidden: Vec<String>,
    profile_edits: crate::profile_edits::ProfileEdits,
    body_profiles: std::collections::BTreeMap<String, String>,
}

/// `presets.json`'s shape, borrowed (same JSON as `library::PresetsFile`, field for field).
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct FileRef<'a> {
    user: Vec<&'a Preset>,
    folders: &'a [String],
    favorites: Vec<&'a str>,
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    at_import: &'a [String],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    hidden: &'a [String],
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    builtin_names: &'a std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    builtin_groups: &'a std::collections::BTreeMap<String, String>,
    profile_favorites: &'a [String],
    profile_recent: &'a [String],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    profile_hidden: &'a [String],
    #[serde(skip_serializing_if = "crate::profile_edits::ProfileEdits::is_empty")]
    profile_edits: &'a crate::profile_edits::ProfileEdits,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    body_profiles: &'a std::collections::BTreeMap<String, String>,
}

impl Snapshot {
    pub(crate) fn of(s: &crate::Session) -> Snapshot {
        Snapshot {
            items: s.presets.snapshot(),
            folders: s.preset_folders.clone(),
            profile_favorites: s.profile_favorites.clone(),
            profile_recent: s.profile_recent.clone(),
            at_import: s.preset_at_import.clone(),
            hidden: s.preset_hidden.clone(),
            builtin_names: s.preset_builtin_names.clone(),
            builtin_groups: s.preset_builtin_groups.clone(),
            profile_hidden: s.profile_hidden.clone(),
            profile_edits: s.profile_edits.clone(),
            body_profiles: s.body_profiles.clone(),
        }
    }

    /// The file's text. An error means the save must not happen (never an empty file in its place).
    pub(crate) fn json(&self) -> Result<String, serde_json::Error> {
        let f = FileRef {
            user: self.items.iter().filter(|p| !p.builtin).collect(),
            folders: &self.folders,
            favorites: self.items.iter().filter(|p| p.builtin && p.favorite).map(|p| p.id.as_str()).collect(),
            at_import: &self.at_import,
            hidden: &self.hidden,
            builtin_names: &self.builtin_names,
            builtin_groups: &self.builtin_groups,
            profile_favorites: &self.profile_favorites,
            profile_recent: &self.profile_recent,
            profile_hidden: &self.profile_hidden,
            profile_edits: &self.profile_edits,
            body_profiles: &self.body_profiles,
        };
        serde_json::to_string_pretty(&f)
    }
}

struct Job {
    snapshot: Snapshot,
    store: Box<dyn Store>,
    name: &'static str,
    /// Target (store place + file name); the last hash is kept per target.
    target: String,
}

#[derive(Default)]
struct State {
    next: Option<Job>,
    busy: bool,
    stop: bool,
    /// Hash of what each target holds (written by this saver, or known at start).
    hashes: HashMap<String, u64>,
    /// First failure since the caller last looked ([`Saver::take_outcome`]); a later landed write clears it (disk is
    /// then newest).
    error: Option<String>,
    /// Newest handed-over save is on disk, nothing waiting (until taken).
    confirmed: bool,
    /// Files written so far (tests).
    writes: u64,
}

impl State {
    /// Newest handed-over save is on disk and nothing is waiting or being written (the one rule for
    /// [`Saver::take_outcome`] and [`Saver::outcome_ready`]).
    fn settled(&self) -> bool {
        self.confirmed && !self.busy && self.next.is_none()
    }
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
}

/// Background saver (one per session, started on first save).
pub(crate) struct Saver {
    shared: Arc<Shared>,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// How long closing waits for a save in progress.
const FLUSH_WAIT: Duration = Duration::from_secs(20);

/// Same, tests shorten it on their own thread.
pub(crate) fn flush_wait() -> Duration {
    #[cfg(test)]
    if let Some(d) = tests::FLUSH_WAIT_OVERRIDE.with(std::cell::Cell::get) {
        return d;
    }
    FLUSH_WAIT
}

impl Saver {
    /// Saver with its thread, or `None` if none can start (caller saves at once).
    pub(crate) fn start() -> Option<Saver> {
        let shared = Arc::new(Shared { state: Mutex::new(State::default()), cv: Condvar::new() });
        let worker = {
            let shared = Arc::clone(&shared);
            std::thread::Builder::new().name("presets-save".into()).spawn(move || run(&shared)).ok()?
        };
        Some(Saver { shared, worker: Some(worker) })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Save `snapshot` as `name` through `store` (a handle a worker may write through); `known` = hash of what the
    /// file holds, if the caller knows. Replaces a still-waiting save. A dead worker (only by a panic outside a save)
    /// leaves the save to this thread: written here at once, outcome reported as usual.
    pub(crate) fn save(&self, snapshot: Snapshot, store: Box<dyn Store>, name: &'static str, known: u64) {
        let target = format!("{}/{name}", store.describe());
        let mut st = self.lock();
        if known != 0 {
            st.hashes.entry(target.clone()).or_insert(known);
        }
        st.confirmed = false;
        let job = Job { snapshot, store, name, target };
        if self.worker.as_ref().is_none_or(std::thread::JoinHandle::is_finished) {
            st.next = None;
            drop(st);
            log::error!("presets: the saver thread is gone; {name} is written on the calling thread");
            execute(&self.shared, job);
            return;
        }
        st.next = Some(job);
        drop(st);
        self.shared.cv.notify_all();
    }

    /// Saves since the last call, once: `Failed` (first reason), or `Saved` when the newest handed over is on disk and
    /// nothing waits; `None`: nothing new. The caller keeps presets unsaved until `Saved`.
    pub(crate) fn take_outcome(&self) -> Option<Outcome> {
        let mut st = self.lock();
        if let Some(e) = st.error.take() {
            return Some(Outcome::Failed(e));
        }
        if st.settled() {
            st.confirmed = false;
            return Some(Outcome::Saved);
        }
        None
    }

    /// [`Saver::take_outcome`] has something to report (cheap: the frame loop asks).
    pub(crate) fn outcome_ready(&self) -> bool {
        let st = self.lock();
        st.error.is_some() || st.settled()
    }

    /// Forget what files hold (library closed, or file written otherwise): the next save compares only against the
    /// `known` hash it brings, never a cached one.
    pub(crate) fn forget_hashes(&self) {
        self.lock().hashes.clear();
    }

    /// Waits up to `timeout` until nothing waits or is being written; whether that happened.
    /// `web_time`, not `std::time`: `Drop` calls this on the web, where `std::time::Instant::now` panics; an idle saver
    /// never reads the clock.
    pub(crate) fn flush(&self, timeout: Duration) -> bool {
        let mut st = self.lock();
        if !(st.busy || st.next.is_some()) {
            return true;
        }
        let deadline = web_time::Instant::now() + timeout;
        while st.busy || st.next.is_some() {
            let Some(left) = deadline.checked_duration_since(web_time::Instant::now()).filter(|d| !d.is_zero()) else { return false };
            st = self.shared.cv.wait_timeout(st, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }

    /// Targets whose hashes are cached (tests).
    #[cfg(test)]
    pub(crate) fn cached_hashes(&self) -> usize {
        self.lock().hashes.len()
    }

    /// Files written so far (tests).
    #[cfg(test)]
    pub(crate) fn writes(&self) -> u64 {
        self.lock().writes
    }
}

/// Outcome of saves ([`Saver::take_outcome`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Newest save is on disk.
    Saved,
    /// A save failed: the first reason since the caller last looked.
    Failed(String),
}

/// Records a reason and clears busy if the saver's thread unwinds outside a save; `save` then writes on the caller's
/// thread instead of queueing for a dead one.
struct DeadGuard<'a>(&'a Shared);

impl Drop for DeadGuard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut st = self.0.state.lock().unwrap_or_else(PoisonError::into_inner);
            st.busy = false;
            st.error.get_or_insert_with(|| "presets: the saver stopped unexpectedly".to_string());
            drop(st);
            self.0.cv.notify_all();
        }
    }
}

/// Makes `job`'s bytes, compares with the target, writes if different, records the outcome. A panic (store writer,
/// serializer) is a failed save, caught here.
fn execute(shared: &Shared, job: Job) {
    let Job { snapshot, mut store, name, target } = job;
    // `guard::catch` logs the panic message and words the failure: "<name>: the save failed unexpectedly: <message>"
    let result = crate::guard::catch(&format!("{name}: the save"), || -> Result<(u64, bool), String> {
        let json = snapshot.json().map_err(|e| format!("{name}: not serialized: {e}"))?;
        drop(snapshot);
        let hash = crate::library::bytes_hash(json.as_bytes());
        let same = shared.state.lock().unwrap_or_else(PoisonError::into_inner).hashes.get(&target) == Some(&hash);
        if same {
            return Ok((hash, false));
        }
        store.write_atomic(name, json.as_bytes()).map_err(|e| format!("{name}: {e}"))?;
        Ok((hash, true))
    })
    .and_then(|r| r);
    let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
    match result {
        Ok((hash, wrote)) => {
            st.hashes.insert(target, hash);
            st.writes += u64::from(wrote);
            // newest state on disk: an earlier failure no longer matters
            st.error = None;
            st.confirmed = true;
        }
        Err(e) => {
            log::error!("presets: not saved: {e}");
            st.hashes.remove(&target);
            // first reason stays until taken (a second failure doesn't replace it)
            st.error.get_or_insert(e);
            st.confirmed = false;
        }
    }
}

fn run(shared: &Shared) {
    let _guard = DeadGuard(shared);
    loop {
        let job = {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(j) = st.next.take() {
                    st.busy = true;
                    break j;
                }
                if st.stop {
                    return;
                }
                st = shared.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        };
        execute(shared, job);
        shared.state.lock().unwrap_or_else(PoisonError::into_inner).busy = false;
        shared.cv.notify_all();
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        let done = self.flush(flush_wait());
        self.lock().stop = true;
        self.shared.cv.notify_all();
        if done && let Some(w) = self.worker.take() {
            if w.join().is_err() {
                log::error!("presets: the saver thread panicked");
            }
        } else if !done {
            log::warn!("presets: a save was still running when the session closed");
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::library::PresetsFile;
    use crate::profile_edits::ProfileEdits;
    use lcc_catalog::MemStore;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    thread_local! {
        /// Shortens [`flush_wait`] for a test (this thread only).
        pub(crate) static FLUSH_WAIT_OVERRIDE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
    }

    fn preset(i: usize) -> Preset {
        Preset {
            id: format!("user.p{i}"),
            name: format!("P{i}"),
            group: "G".into(),
            settings: serde_json::json!({"light": {"exposure": i as f64 / 10.0}}),
            favorite: i.is_multiple_of(3),
            builtin: false,
        }
    }

    fn snapshot(n: usize, recent: &[&str]) -> Snapshot {
        Snapshot {
            items: Arc::new((0..n).map(preset).collect()),
            folders: vec!["F".into()],
            profile_favorites: vec!["a".into()],
            profile_recent: recent.iter().map(|s| s.to_string()).collect(),
            at_import: Vec::new(),
            hidden: Vec::new(),
            builtin_names: Default::default(),
            builtin_groups: Default::default(),
            profile_hidden: Vec::new(),
            profile_edits: Default::default(),
            body_profiles: Default::default(),
        }
    }

    fn map(k: &str, v: &str) -> std::collections::BTreeMap<String, String> {
        [(k.to_string(), v.to_string())].into()
    }

    /// Store that fails or panics on demand and shares files with its clones (as a background writer does), counting
    /// write attempts.
    #[derive(Clone, Default)]
    struct Faulty {
        files: MemStore,
        fail: Arc<AtomicBool>,
        panic: Arc<AtomicBool>,
        attempts: Arc<AtomicUsize>,
    }

    impl Store for Faulty {
        fn read(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
            self.files.read(name)
        }
        fn write_atomic(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            let n = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
            if self.panic.swap(false, Ordering::SeqCst) {
                panic!("the writer broke");
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err(std::io::Error::other(format!("disk full (attempt {n})")));
            }
            self.files.write_atomic(name, data)
        }
        fn append(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
            self.files.append(name, data)
        }
        fn truncate(&mut self, name: &str, len: u64) -> std::io::Result<()> {
            self.files.truncate(name, len)
        }
        fn describe(&self) -> String {
            "faulty".into()
        }
        fn background_writer(&self) -> Option<Box<dyn Store>> {
            Some(Box::new(self.clone()))
        }
    }

    const WAIT: Duration = Duration::from_secs(10);

    /// Borrowed form writes what the owned file type reads back: every filled field round-trips through
    /// [`Snapshot::json`] and [`PresetsFile`] unchanged. `PresetsFile` names every field (no `..Default`), so an added
    /// field breaks compilation until the fixture (and writer) covers it; the fixture check fails on an empty field.
    #[test]
    fn a_snapshot_writes_every_field_of_the_presets_file() {
        let file = PresetsFile {
            user: vec![preset(1), preset(2)],
            folders: vec!["F".into(), "G".into()],
            favorites: vec!["builtin.fav".into()],
            at_import: vec!["user.p1".into()],
            hidden: vec!["user.p2".into(), "builtin.fav".into()],
            builtin_names: map("builtin.fav", "Renamed"),
            builtin_groups: map("builtin.fav", "Moved"),
            profile_favorites: vec!["pf".into()],
            profile_recent: vec!["pr1".into(), "pr2".into()],
            profile_hidden: vec!["ph".into()],
            profile_edits: ProfileEdits {
                names: map("pe", "Name"),
                groups: map("pe", "Group"),
                order: vec!["pe".into()],
                removed: vec!["gone".into()],
                group_order: vec!["Group".into()],
            },
            body_profiles: map("Camera Body", "profile"),
        };
        let expected = serde_json::to_value(&file).unwrap();
        for (k, v) in expected.as_object().unwrap() {
            let empty = v.is_null() || v.as_array().is_some_and(Vec::is_empty) || v.as_object().is_some_and(|o| o.is_empty());
            assert!(!empty, "the fixture leaves `{k}` empty: fill it so the writer is checked for it");
        }
        // session's view of the same file: user presets and favourite built-ins in one list
        let mut items = file.user.clone();
        items.push(Preset {
            id: "builtin.fav".into(),
            name: "Fav".into(),
            group: "B".into(),
            settings: serde_json::json!({}),
            favorite: true,
            builtin: true,
        });
        items.push(Preset {
            id: "builtin.plain".into(),
            name: "Plain".into(),
            group: "B".into(),
            settings: serde_json::json!({}),
            favorite: false,
            builtin: true,
        });
        let snap = Snapshot {
            items: Arc::new(items),
            folders: file.folders.clone(),
            profile_favorites: file.profile_favorites.clone(),
            profile_recent: file.profile_recent.clone(),
            at_import: file.at_import.clone(),
            hidden: file.hidden.clone(),
            builtin_names: file.builtin_names.clone(),
            builtin_groups: file.builtin_groups.clone(),
            profile_hidden: file.profile_hidden.clone(),
            profile_edits: file.profile_edits.clone(),
            body_profiles: file.body_profiles.clone(),
        };
        let text = snap.json().unwrap();
        let written: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(written, expected, "the saver's file differs from the file type's own");
        let back: PresetsFile = serde_json::from_str(&text).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), expected, "what the saver wrote is not read back whole");
        // empty optional fields are left out, as the file type leaves them out
        let bare = snapshot(1, &[]);
        let written: serde_json::Value = serde_json::from_str(&bare.json().unwrap()).unwrap();
        let bare_file: PresetsFile = serde_json::from_str(&bare.json().unwrap()).unwrap();
        assert_eq!(written, serde_json::to_value(&bare_file).unwrap());
        assert!(written.get("profileEdits").is_none() && written.get("bodyProfiles").is_none() && written.get("hidden").is_none());
    }

    /// Saves run on the worker, newest wins, same bytes write nothing, outcome reported once: saved.
    #[test]
    fn saves_happen_in_the_background_newest_first_and_skip_unchanged_bytes() {
        let mem = MemStore { background: true, ..Default::default() };
        let saver = Saver::start().unwrap();
        saver.save(snapshot(5, &["one"]), Box::new(mem.clone()), "presets.json", 0);
        saver.save(snapshot(6, &["two"]), Box::new(mem.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        let text = String::from_utf8(mem.get("presets.json").unwrap()).unwrap();
        assert!(text.contains("\"two\""), "the newest snapshot is on disk");
        assert_eq!(saver.take_outcome(), Some(Outcome::Saved));
        assert_eq!(saver.take_outcome(), None, "reported once");
        let written = saver.writes();
        saver.save(snapshot(6, &["two"]), Box::new(mem.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.writes(), written, "the same bytes again are not written");
        assert_eq!(saver.take_outcome(), Some(Outcome::Saved), "(unchanged bytes are on disk too)");
    }

    /// The caller's known hash seeds the comparison: bytes the file already holds are not written.
    #[test]
    fn a_known_hash_skips_a_write_of_those_bytes_and_another_does_not() {
        let mem = MemStore { background: true, ..Default::default() };
        let saver = Saver::start().unwrap();
        let known = crate::library::bytes_hash(snapshot(4, &["k"]).json().unwrap().as_bytes());
        saver.save(snapshot(4, &["k"]), Box::new(mem.clone()), "presets.json", known);
        assert!(saver.flush(WAIT));
        assert_eq!((saver.writes(), mem.get("presets.json")), (0, None), "the file is said to hold these bytes already");
        saver.save(snapshot(4, &["k"]), Box::new(mem.clone()), "presets.json", known ^ 1);
        assert!(saver.flush(WAIT));
        // first hash told stays (saver's own record wins over a later `known`)
        assert_eq!(saver.writes(), 0);
        saver.save(snapshot(4, &["other"]), Box::new(mem.clone()), "presets.json", known);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.writes(), 1);
        assert!(mem.get("presets.json").is_some());
    }

    /// A failed write is a visible outcome (with reason), leaves the file alone, isn't a "same bytes" skip on retry;
    /// a later landed write is `Saved`.
    #[test]
    fn a_failed_save_is_reported_and_the_retry_writes() {
        let store = Faulty::default();
        let saver = Saver::start().unwrap();
        store.fail.store(true, Ordering::SeqCst);
        saver.save(snapshot(3, &["x"]), Box::new(store.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        assert!(saver.outcome_ready());
        let Some(Outcome::Failed(why)) = saver.take_outcome() else { panic!("a failed save is reported") };
        assert!(why.contains("presets.json") && why.contains("disk full"), "{why}");
        assert!(store.files.get("presets.json").is_none(), "nothing was written");
        assert_eq!(saver.take_outcome(), None, "reported once");
        store.fail.store(false, Ordering::SeqCst);
        saver.save(snapshot(3, &["x"]), Box::new(store.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.take_outcome(), Some(Outcome::Saved));
        assert_eq!(saver.writes(), 1);
        assert!(store.files.get("presets.json").is_some());
    }

    /// Two failures before anyone looks: the first reason is kept; a later landed write clears an unreported failure
    /// (newest state is on disk).
    #[test]
    fn the_first_failure_is_kept_and_a_later_write_clears_it() {
        let store = Faulty::default();
        let saver = Saver::start().unwrap();
        store.fail.store(true, Ordering::SeqCst);
        saver.save(snapshot(3, &["a"]), Box::new(store.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        saver.save(snapshot(3, &["b"]), Box::new(store.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        let Some(Outcome::Failed(why)) = saver.take_outcome() else { panic!("failed") };
        assert!(why.contains("attempt 1"), "the first failure was overwritten: {why}");
        saver.save(snapshot(3, &["c"]), Box::new(store.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        saver.save(snapshot(3, &["d"]), Box::new(store.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        store.fail.store(false, Ordering::SeqCst);
        saver.save(snapshot(3, &["e"]), Box::new(store.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.take_outcome(), Some(Outcome::Saved), "the landed write replaces the failures nobody took");
    }

    /// A writer panic is a failed save: reported, worker not left busy, saves the next one.
    #[test]
    fn a_panicking_writer_is_a_failed_save_and_the_worker_goes_on() {
        let store = Faulty::default();
        let saver = Saver::start().unwrap();
        store.panic.store(true, Ordering::SeqCst);
        saver.save(snapshot(3, &["a"]), Box::new(store.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT), "a panic must not leave the saver busy for ever");
        let Some(Outcome::Failed(why)) = saver.take_outcome() else { panic!("a panic is a failed save") };
        assert!(why.contains("failed unexpectedly") && why.contains("the writer broke"), "{why}");
        saver.save(snapshot(3, &["b"]), Box::new(store.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.take_outcome(), Some(Outcome::Saved));
        assert!(store.files.get("presets.json").is_some(), "the worker survived the panic");
    }

    /// An idle saver flushes at once, even with no time to wait, and drops without waiting (the web build's path).
    #[test]
    fn an_idle_saver_flushes_and_drops_at_once() {
        let saver = Saver::start().unwrap();
        assert!(saver.flush(Duration::ZERO));
        drop(saver);
    }

    /// Without its thread the saver writes on the caller's thread rather than queue for nobody.
    #[test]
    fn a_saver_whose_thread_is_gone_writes_on_the_calling_thread() {
        let store = Faulty::default();
        let saver = Saver::start().unwrap();
        saver.lock().stop = true;
        saver.shared.cv.notify_all();
        let t = std::time::Instant::now();
        while !saver.worker.as_ref().unwrap().is_finished() {
            assert!(t.elapsed() < WAIT, "the worker did not stop");
            std::thread::sleep(Duration::from_millis(2));
        }
        saver.save(snapshot(3, &["a"]), Box::new(store.clone()), "presets.json", 0);
        assert!(store.files.get("presets.json").is_some(), "written, not queued for a dead thread");
        assert_eq!(saver.take_outcome(), Some(Outcome::Saved));
        store.fail.store(true, Ordering::SeqCst);
        saver.save(snapshot(3, &["b"]), Box::new(store.clone()), "presets.json", 0);
        assert!(matches!(saver.take_outcome(), Some(Outcome::Failed(_))), "and a failure there is reported too");
    }

    /// Cached file state is not trusted after `forget_hashes` (library switch, file written otherwise): bytes equal to
    /// the stale hash are written when the file holds something else.
    #[test]
    fn forgetting_the_cached_hash_makes_the_next_save_compare_afresh() {
        let mem = MemStore { background: true, ..Default::default() };
        let saver = Saver::start().unwrap();
        saver.save(snapshot(3, &["a"]), Box::new(mem.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.writes(), 1);
        // file changed behind the saver's back: the same snapshot saved again looks "unchanged" to it
        mem.set("presets.json", b"{}".to_vec());
        saver.save(snapshot(3, &["a"]), Box::new(mem.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.writes(), 1);
        assert_eq!(saver.cached_hashes(), 1);
        saver.forget_hashes();
        assert_eq!(saver.cached_hashes(), 0);
        saver.save(snapshot(3, &["a"]), Box::new(mem.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.writes(), 2, "written again once the cache is forgotten");
        assert_ne!(mem.get("presets.json").unwrap(), b"{}".to_vec());
    }

    /// A thread unwinding with the guard alive (outside a save, where `execute` catches) is no longer busy and left a
    /// reason, so `save` writes on the caller's thread; a normal return leaves the state alone.
    #[test]
    fn a_worker_that_unwinds_outside_a_save_leaves_a_reason_and_is_not_busy() {
        let shared = Arc::new(Shared { state: Mutex::new(State { busy: true, ..Default::default() }), cv: Condvar::new() });
        let s = Arc::clone(&shared);
        std::thread::spawn(move || {
            let _guard = DeadGuard(&s);
        })
        .join()
        .expect("a normal end");
        {
            let st = shared.state.lock().unwrap();
            assert!(st.busy && st.error.is_none(), "a normal end is not a failure");
        }
        let s = Arc::clone(&shared);
        let joined = std::thread::spawn(move || {
            let _guard = DeadGuard(&s);
            panic!("outside a save");
        })
        .join();
        assert!(joined.is_err());
        let st = shared.state.lock().unwrap();
        assert!(!st.busy, "a thread that is gone is not busy");
        assert_eq!(st.error.as_deref(), Some("presets: the saver stopped unexpectedly"));
    }
}
