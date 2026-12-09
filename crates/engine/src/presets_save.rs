//! `presets.json` saved off the UI thread.
//!
//! A Lightroom collection imported whole is 10 000+ presets and ~40 MB of JSON. Every change to
//! the preset list, the favourite profiles or the recently applied ones (each profile applied
//! from the console or the browser) serialized, hashed and wrote all of it on the UI thread
//! before the next frame: the app froze for the length of a 40 MB save (TEST-NOTES 2026-10-16,
//! the 10 s frame). Now the session hands a snapshot (the list is shared copy-on-write: no copy)
//! to one background thread, which writes the newest one it has (older ones still waiting are
//! dropped) and skips a write whose bytes are those already on disk.
//!
//! Only for stores that can be written from another thread ([`Store::background_writer`]) and
//! sessions that ask for it ([`crate::Session::background_saves`], the desktop app); everything
//! else saves as before, at once. Closing the library and dropping the session wait for the
//! save in progress. A failed background save is reported to the next persist, which marks the
//! presets unsaved (warning, backups refuse) and saves them again; the presets stay unsaved until
//! the saver reports a write that landed ([`Saver::take_outcome`]), not merely a hand-off. A panic
//! in the worker is a failed save too (it is caught; the worker goes on).
//!
//! Ported from OneSlips' fork (PERF-UI-STALL).

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use lcc_catalog::Store;
use lcc_develop::Preset;
use serde::Serialize;

/// What `presets.json` holds, as of a moment (cheap to take: the list is shared).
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

/// `presets.json`'s shape, borrowed (the same JSON as `library::PresetsFile`, field for field).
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

    /// The file's text. An error is a save that must not happen: never an empty file in its place.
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
    /// Where it goes (the store's place and the file's name): the last hash is kept per target.
    target: String,
}

#[derive(Default)]
struct State {
    next: Option<Job>,
    busy: bool,
    stop: bool,
    /// Hash of what each target holds (written by this saver, or known when it started).
    hashes: HashMap<String, u64>,
    /// The first save that failed since the caller last looked (taken by [`Saver::take_outcome`]);
    /// a write that lands after it clears it (what is on disk is then the newest).
    error: Option<String>,
    /// The newest save handed over is on disk and nothing is waiting (until taken).
    confirmed: bool,
    /// Files written so far (tests).
    writes: u64,
}

impl State {
    /// The newest save handed over is on disk and nothing is waiting or being written (the one rule for
    /// [`Saver::take_outcome`] and [`Saver::outcome_ready`]).
    fn settled(&self) -> bool {
        self.confirmed && !self.busy && self.next.is_none()
    }
}

struct Shared {
    state: Mutex<State>,
    cv: Condvar,
}

/// The background saver (one per session, started on its first save).
pub(crate) struct Saver {
    shared: Arc<Shared>,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// How long closing waits for a save in progress.
const FLUSH_WAIT: Duration = Duration::from_secs(20);

/// How long closing waits (tests shorten it on their own thread).
pub(crate) fn flush_wait() -> Duration {
    #[cfg(test)]
    if let Some(d) = tests::FLUSH_WAIT_OVERRIDE.with(std::cell::Cell::get) {
        return d;
    }
    FLUSH_WAIT
}

impl Saver {
    /// A saver with its thread, or `None` when no thread can start (the caller saves at once).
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

    /// Save `snapshot` as `name` through `store` (a handle a worker may write through); `known` is
    /// the hash of what the file holds, when the caller knows it. Replaces a save still waiting. A
    /// worker that is gone (it can only die by a panic outside a save) leaves the save to this
    /// thread: it is written here, at once, and its outcome is reported like any other.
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

    /// What became of the saves since the last call, once: `Failed` (the first reason), or `Saved`
    /// when the newest handed over is on disk and nothing waits. `None`: nothing new (still
    /// writing, or already reported). The caller keeps the presets unsaved until `Saved`.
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

    /// Forget what the files hold (a library closed, or the file was written some other way): the
    /// next save is compared only against the `known` hash it brings, never a cached one.
    pub(crate) fn forget_hashes(&self) {
        self.lock().hashes.clear();
    }

    /// Wait (up to `timeout`) until nothing is waiting or being written. Whether that happened.
    pub(crate) fn flush(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut st = self.lock();
        while st.busy || st.next.is_some() {
            let Some(left) = deadline.checked_duration_since(std::time::Instant::now()).filter(|d| !d.is_zero()) else { return false };
            st = self.shared.cv.wait_timeout(st, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        true
    }

    /// How many targets' hashes are cached (tests).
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

/// What the saves came to ([`Saver::take_outcome`]).
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// The newest save is on disk.
    Saved,
    /// A save failed: why (the first reason since the caller last looked).
    Failed(String),
}

/// Records a reason if the saver's thread unwinds outside a save, and that it is no longer busy;
/// `save` then writes on the caller's thread instead of queueing for a thread that is gone.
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

/// Make `job`'s bytes, compare them with what the target holds, write them if they differ, and
/// record the outcome. A panic (a store's writer, the serializer) is a failed save, caught here.
fn execute(shared: &Shared, job: Job) {
    let Job { snapshot, mut store, name, target } = job;
    // (`guard::catch` logs the panic's message and words the failure: "<name>: the save failed unexpectedly: <message>")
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
            // the newest state is on disk: an earlier failure no longer matters
            st.error = None;
            st.confirmed = true;
        }
        Err(e) => {
            log::error!("presets: not saved: {e}");
            st.hashes.remove(&target);
            // the first reason stays until it is taken (a second failure doesn't replace it)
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

    /// A store that can fail or panic on demand and shares its files with its clones (what a background
    /// writer is), counting write attempts.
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

    /// The borrowed form writes what the owned file type reads back: every one of the file's fields, filled in, goes
    /// through [`Snapshot::json`] and comes back from [`PresetsFile`] unchanged. `PresetsFile` is built with every
    /// field named (no `..Default`), so a field added to it stops this compiling until the fixture (and with it the
    /// writer) covers it; the fixture check fails on a field left empty.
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
        // the session's view of the same file: the user's presets and the favourite built-in ones in one list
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
        // the empty optional fields are left out, as the file type leaves them out
        let bare = snapshot(1, &[]);
        let written: serde_json::Value = serde_json::from_str(&bare.json().unwrap()).unwrap();
        let bare_file: PresetsFile = serde_json::from_str(&bare.json().unwrap()).unwrap();
        assert_eq!(written, serde_json::to_value(&bare_file).unwrap());
        assert!(written.get("profileEdits").is_none() && written.get("bodyProfiles").is_none() && written.get("hidden").is_none());
    }

    /// Saves run on the worker, the newest wins, a save of the same bytes writes nothing, and the outcome is reported
    /// once: saved.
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

    /// The hash the caller knows seeds the comparison: bytes the file already holds are not written.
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
        // (the first hash told stays: the saver's own record wins over a later `known`)
        assert_eq!(saver.writes(), 0);
        saver.save(snapshot(4, &["other"]), Box::new(mem.clone()), "presets.json", known);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.writes(), 1);
        assert!(mem.get("presets.json").is_some());
    }

    /// A failed write is an outcome the caller sees (with its reason), leaves the file alone, is not a "same bytes"
    /// skip when tried again, and a write that lands after it is `Saved`.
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

    /// Two failures before anyone looks: the first reason is the one kept. A later write that lands clears an
    /// unreported failure (the newest state is on disk, nothing is left to retry).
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

    /// A panic in the writer is a failed save: reported, the worker is not left busy, and it saves the next one.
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

    /// Without its thread the saver writes on the caller's thread, rather than queue for nobody.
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

    /// What the saver cached of a file is not trusted after `forget_hashes` (a library closed and another opened, the
    /// file written another way): bytes equal to the stale hash are written when the file holds something else.
    #[test]
    fn forgetting_the_cached_hash_makes_the_next_save_compare_afresh() {
        let mem = MemStore { background: true, ..Default::default() };
        let saver = Saver::start().unwrap();
        saver.save(snapshot(3, &["a"]), Box::new(mem.clone()), "presets.json", 0);
        assert!(saver.flush(WAIT));
        assert_eq!(saver.writes(), 1);
        // the file is changed behind the saver's back, and the same snapshot saved again is "unchanged" to it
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

    /// A thread that unwinds with the guard alive (outside a save, where `execute` catches) is no longer busy and left a
    /// reason, and `save` then writes on the caller's thread; one that returns normally leaves the state alone.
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
