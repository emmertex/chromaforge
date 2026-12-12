//! Background work that can't succeed for a photo, remembered across launches (issue #2236).
//!
//! The library's background jobs (search indexing, the face scan, reading source colours, reading originals) each go
//! through the photos they have still to do. A photo whose original is on a drive that isn't connected, or whose
//! picture can't be decoded, fails every time; without a record of it every launch tried the same photos again (rows
//! that came back at every start, for the same photos). This record keeps, per library and per job, the photos that
//! failed for their own reasons (never a model or device fault), and the jobs leave them out of their automatic runs:
//!
//! - **until the photo changes:** each entry holds a fingerprint of the photo's content key
//!   ([`crate::media::content_key`]) and of where its original is; a photo whose file changed, that was relinked, or
//!   that is read for the first time has another one, and the entry no longer applies;
//! - **or its original comes back:** an entry made because the original wasn't there keeps its path. When the record
//!   is loaded (the library opens) those paths are looked at, a folder at a time (an unmounted drive answers for all
//!   its files at once), and entries whose file is there again are dropped.
//!
//! Reading the record, looking at those paths and writing it all happen on worker threads, never on the UI thread.
//! Until the record is loaded it leaves nothing out, so the jobs' automatic runs wait for [`SkipRecord::ready`] before
//! they list their photos (nothing is tried in vain while a drive is away).
//!
//! What a user asks for by name (a scan of a folder, `photo.readSourceColour {ids}`, the index of chosen photos) is
//! never held back by the record. The record lives beside the catalog (`background-skipped.json`); in a library that
//! isn't on disk it is kept in memory only. A damaged or unreadable file is an empty record (everything is tried once
//! more), never an error. The file written always fits what is read back ([`MAX_FILE`]): a record that would be larger
//! keeps fewer entries (the rest are tried at the next launch).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

// (std's clock is not there in the browser build)
use web_time::Instant;

use lcc_catalog::{Photo, PhotoId, Source};
use serde::{Deserialize, Serialize};

/// The record's file, in the library folder.
pub(crate) const FILE_NAME: &str = "background-skipped.json";
/// Format of the file; another one is an empty record.
const VERSION: u32 = 1;
/// The largest record file read, and so the largest written (several hundred thousand entries with paths).
const MAX_FILE: u64 = 128 << 20;
/// The most entries kept: a record that would grow past it keeps what it has (the rest are tried at each launch, as
/// before the record).
const MAX_ENTRIES: usize = 1_000_000;
/// The record is written at most this often while jobs run (and when the library closes).
const SAVE_EVERY: Duration = Duration::from_secs(5);
/// How long closing the library waits for the record to finish loading before writing what it learned.
const CLOSE_WAIT: Duration = Duration::from_secs(2);

/// The background jobs that keep entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Work {
    /// AI search indexing (`ml.pump`).
    Index,
    /// The face scan (`faces.pump`).
    Faces,
    /// Reading source colours (`sourceColour.pump`).
    SourceColour,
    /// Reading originals after a catalog import.
    Originals,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Stored {
    work: Work,
    photo: u64,
    /// Fingerprint of the photo's content key and original's path when it failed.
    content: u64,
    /// The original's path, when it wasn't there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offline: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct FileBody {
    version: u32,
    entries: Vec<Stored>,
}

/// [`FileBody`] as written (borrowing the entries, so it can be cut down to fit without copying).
#[derive(Serialize)]
struct FileOut<'a> {
    version: u32,
    entries: &'a [Stored],
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    content: u64,
    /// (shared, so a snapshot for the writing thread costs no string copies)
    offline: Option<Arc<str>>,
}

type Key = (Work, u64);

/// The fingerprint an entry is kept under for `photo`: its content and where its original is, so a photo relinked to
/// another file (whose content hash is kept) is tried again.
fn content_of(photo: &Photo) -> u64 {
    let place = match &photo.source {
        Source::File { path } => path.as_str(),
        _ => "",
    };
    lcc_ml::fingerprint(&format!("{}\n{place}", crate::media::content_key(photo)))
}

/// What loading found: the entries, and how many were dropped because their original is back.
#[derive(Default)]
struct Loaded {
    entries: HashMap<Key, Entry>,
    back: usize,
}

/// Read the record at `path` and drop the entries whose original is there again. Runs on the loading thread.
fn load_and_check(path: &Path) -> Loaded {
    let mut entries = read_file(path);
    let paths: Vec<String> = entries.values().filter_map(|e| e.offline.as_deref().map(str::to_string)).collect();
    if paths.is_empty() {
        return Loaded { entries, back: 0 };
    }
    let there = present(paths);
    let before = entries.len();
    entries.retain(|_, e| e.offline.as_deref().is_none_or(|p| !there.contains(p)));
    let back = before.saturating_sub(entries.len());
    Loaded { entries, back }
}

fn read_file(path: &Path) -> HashMap<Key, Entry> {
    let mut out = HashMap::new();
    let bytes = match crate::bounded_read::read_bounded(path, MAX_FILE) {
        Ok(b) => b,
        Err(e) => {
            if path.exists() {
                log::warn!("background skips: cannot read {}: {e}; everything is tried again", path.display());
            }
            return out;
        }
    };
    let body: FileBody = match serde_json::from_slice(&bytes) {
        Ok(b) => b,
        Err(e) => {
            log::warn!("background skips: {} is damaged ({e}); everything is tried again", path.display());
            return out;
        }
    };
    if body.version != VERSION {
        return out;
    }
    for s in body.entries.into_iter().take(MAX_ENTRIES) {
        out.insert((s.work, s.photo), Entry { content: s.content, offline: s.offline.map(Arc::from) });
    }
    out
}

/// Which of `paths` are there: a folder that isn't is not looked into (all of an unmounted drive's files answer at
/// once). Runs on the loading thread.
fn present(mut paths: Vec<String>) -> HashSet<String> {
    paths.sort();
    paths.dedup();
    let mut folders: HashMap<PathBuf, bool> = HashMap::new();
    let mut out = HashSet::new();
    for path in paths {
        let p = Path::new(&path);
        let folder_there = match p.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => *folders.entry(dir.to_path_buf()).or_insert_with(|| dir.is_dir()),
            _ => true,
        };
        if folder_there && p.exists() {
            out.insert(path);
        }
    }
    out
}

/// A copy of the entries to write.
type Snapshot = Vec<(Key, Entry)>;

/// The file's bytes for `snapshot`, cut down so they fit [`MAX_FILE`] (what doesn't fit is tried again at the next
/// launch). `None`: it can't be written.
fn encode(snapshot: Snapshot) -> Option<Vec<u8>> {
    encode_within(snapshot, MAX_FILE)
}

/// [`encode`] within `max` bytes.
fn encode_within(snapshot: Snapshot, max: u64) -> Option<Vec<u8>> {
    let mut entries: Vec<Stored> = snapshot
        .into_iter()
        .map(|((work, photo), e)| Stored { work, photo, content: e.content, offline: e.offline.as_deref().map(str::to_string) })
        .collect();
    // (entries without a path are the smallest: kept first when the record must be cut down)
    entries.sort_by_key(|s| (s.offline.is_some(), s.photo, s.work as u8));
    let total = entries.len();
    for _ in 0..8 {
        let bytes = match serde_json::to_vec(&FileOut { version: VERSION, entries: &entries }) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("background skips: cannot write the record: {e}");
                return None;
            }
        };
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if len <= max {
            if entries.len() < total {
                log::warn!("background skips: the record keeps {} of {total} photos; the rest are tried again", entries.len());
            }
            return Some(bytes);
        }
        // keep the share that fits, with a margin
        let keep = u128::try_from(entries.len()).unwrap_or(u128::MAX).saturating_mul(u128::from(max)).saturating_mul(9)
            / u128::from(len).saturating_mul(10).max(1);
        entries.truncate(usize::try_from(keep).unwrap_or(0).min(entries.len().saturating_sub(1)));
    }
    None
}

/// Write `snapshot` to `path`; whether it was written.
fn write(path: &Path, snapshot: Snapshot) -> bool {
    let Some(bytes) = encode(snapshot) else { return false };
    match lcc_catalog::safe_file::write_atomic_nosync(path, &bytes) {
        Ok(()) => true,
        Err(e) => {
            log::warn!("background skips: cannot write {}: {e}", path.display());
            false
        }
    }
}

/// The record ([`self`]).
#[derive(Default)]
pub(crate) struct SkipRecord {
    /// Loaded for the open library ([`SkipRecord::library_changed`] unbinds it).
    bound: bool,
    path: Option<PathBuf>,
    entries: HashMap<Key, Entry>,
    /// The record being read (and its originals that were away looked at) on a worker thread.
    loading: Option<Receiver<Loaded>>,
    /// While loading: the entries let go meanwhile, and the jobs cleared meanwhile (what is read doesn't bring them
    /// back).
    forgotten: HashSet<Key>,
    cleared: HashSet<Work>,
    dirty: bool,
    saved_at: Option<Instant>,
    /// The record being written on a worker thread: whether it was.
    #[cfg(not(target_arch = "wasm32"))]
    writer: Option<std::thread::JoinHandle<bool>>,
    /// Bumped when what was read is taken in (jobs that list once look again).
    generation: u64,
    /// Bumped whenever an entry is added, removed or cleared (cached counts made from the record look again).
    changes: u64,
}

impl std::fmt::Debug for SkipRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkipRecord").field("path", &self.path).field("entries", &self.entries.len()).finish_non_exhaustive()
    }
}

impl Drop for SkipRecord {
    fn drop(&mut self) {
        self.save();
    }
}

impl SkipRecord {
    /// Another library is opening (or the open one closes): what was learned is written, and the record is loaded
    /// again for the next library at its first use.
    pub(crate) fn library_changed(&mut self) {
        self.save();
        self.bound = false;
        self.path = None;
        self.entries.clear();
        self.loading = None;
        self.forgotten.clear();
        self.cleared.clear();
        self.dirty = false;
        self.saved_at = None;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Load the record at `path` (`None`: a library kept in memory), unless it is the one loaded.
    pub(crate) fn bind(&mut self, path: Option<PathBuf>) {
        if self.bound && self.path == path {
            return;
        }
        self.library_changed();
        self.bound = true;
        self.path = path;
        let Some(path) = self.path.clone() else { return };
        // (no record yet, as in a new library: nothing to read, ready at once)
        if !path.exists() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let file = path.clone();
            let spawned = std::thread::Builder::new().name("background-skips".into()).spawn(move || {
                // (a failure is an empty record: everything is tried again)
                let loaded = crate::guard::catch("reading the background skips", || load_and_check(&file)).unwrap_or_default();
                let _ = tx.send(loaded);
            });
            match spawned {
                Ok(_) => self.loading = Some(rx),
                Err(e) => {
                    log::warn!("background skips: could not start reading the record ({e}); reading it here");
                    let loaded = load_and_check(&path);
                    self.take_in(loaded);
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            // no threads: read here (a browser library is kept in memory, so there is nothing to read)
            let loaded = load_and_check(&path);
            self.take_in(loaded);
        }
    }

    /// Take in what loading found, under what was learned meanwhile.
    fn take_in(&mut self, loaded: Loaded) {
        for (key, entry) in loaded.entries {
            if self.cleared.contains(&key.0) || self.forgotten.contains(&key) || self.entries.contains_key(&key) {
                continue;
            }
            if self.entries.len() >= MAX_ENTRIES {
                break;
            }
            self.entries.insert(key, entry);
        }
        self.forgotten.clear();
        self.cleared.clear();
        if loaded.back > 0 {
            log::info!("background skips: {} photo(s) whose original is back are tried again", loaded.back);
            self.dirty = true;
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// Take in the loaded record, when it is. Cheap: call it before using the record.
    pub(crate) fn poll(&mut self) {
        let Some(rx) = &self.loading else { return };
        let loaded = match rx.try_recv() {
            Ok(loaded) => loaded,
            Err(TryRecvError::Empty) => return,
            // the thread ended without an answer: an empty record, everything is tried again
            Err(TryRecvError::Disconnected) => Loaded::default(),
        };
        self.loading = None;
        self.take_in(loaded);
    }

    /// Whether the record is loaded (with the originals that were away looked at): the jobs' automatic runs wait for
    /// it before they list their photos.
    pub(crate) fn ready(&self) -> bool {
        self.bound && self.loading.is_none()
    }

    /// Changes when the record is loaded (and so when photos whose originals came back are let go).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Changes with anything [`Self::skips`] answers: the generation and every entry added or removed.
    pub(crate) fn stamp(&self) -> (u64, u64) {
        (self.generation, self.changes)
    }

    /// Whether `work` leaves `photo` out of its automatic runs: it failed for it, and the photo is as it was then.
    pub(crate) fn skips(&self, work: Work, photo: &Photo) -> bool {
        self.entries.get(&(work, photo.id.0)).is_some_and(|e| e.content == content_of(photo))
    }

    /// The photos `work` leaves out ([`SkipRecord::skips`]) among `photos`.
    pub(crate) fn skipped<'a>(&self, work: Work, photos: impl Iterator<Item = &'a Photo>) -> HashSet<PhotoId> {
        if !self.entries.keys().any(|(w, _)| *w == work) {
            return HashSet::new();
        }
        photos.filter(|p| self.skips(work, p)).map(|p| p.id).collect()
    }

    /// `work` failed for `photo` for the photo's own reasons; `offline`: because its original wasn't there.
    pub(crate) fn remember(&mut self, work: Work, photo: &Photo, offline: bool) {
        let offline = if offline { crate::cmd::missing::checked_path(photo).map(Arc::from) } else { None };
        let entry = Entry { content: content_of(photo), offline };
        let key = (work, photo.id.0);
        if self.entries.get(&key) == Some(&entry) {
            return;
        }
        if self.entries.len() >= MAX_ENTRIES && !self.entries.contains_key(&key) {
            return;
        }
        self.forgotten.remove(&key);
        self.entries.insert(key, entry);
        self.dirty = true;
        self.changes = self.changes.wrapping_add(1);
    }

    /// `work` succeeded for photo `id` (or is asked to try it again).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn forget(&mut self, work: Work, id: PhotoId) {
        let key = (work, id.0);
        if self.loading.is_some() {
            self.forgotten.insert(key);
            self.dirty = true;
        }
        if self.entries.remove(&key).is_some() {
            self.dirty = true;
            self.changes = self.changes.wrapping_add(1);
        }
    }

    /// Every photo is tried again by `work` (its index or scan was cleared).
    pub(crate) fn clear(&mut self, work: Work) {
        if self.loading.is_some() {
            self.cleared.insert(work);
            self.dirty = true;
        }
        let before = self.entries.len();
        self.entries.retain(|(w, _), _| *w != work);
        if self.entries.len() != before {
            self.dirty = true;
            self.changes = self.changes.wrapping_add(1);
        }
    }

    /// How many photos `work` leaves out (tests, status).
    #[cfg(test)]
    pub(crate) fn len(&self, work: Work) -> usize {
        self.entries.keys().filter(|(w, _)| *w == work).count()
    }

    fn snapshot(&self) -> Snapshot {
        self.entries.iter().map(|(k, e)| (*k, e.clone())).collect()
    }

    /// Take in the last write when it is done (a failed one is tried again); whether none is running.
    fn writer_done(&mut self, wait: bool) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let Some(h) = &self.writer else { return true };
            if !wait && !h.is_finished() {
                return false;
            }
            let Some(h) = self.writer.take() else { return true };
            if !h.join().unwrap_or(false) {
                self.dirty = true;
            }
        }
        let _ = wait;
        true
    }

    /// Write the record when it changed and [`SAVE_EVERY`] has passed, on a worker thread. Cheap to call often.
    pub(crate) fn save_if_due(&mut self) {
        // (never over the file before it is read: what it holds would be lost)
        if self.loading.is_some() || !self.writer_done(false) {
            return;
        }
        if !self.dirty || self.saved_at.is_some_and(|t| t.elapsed() < SAVE_EVERY) {
            return;
        }
        self.saved_at = Some(Instant::now());
        self.dirty = false;
        let Some(path) = self.path.clone() else { return };
        let snapshot = self.snapshot();
        #[cfg(not(target_arch = "wasm32"))]
        {
            // the copy is shared and the entries are small; encoding and writing are left to the thread
            let (tx, rx) = std::sync::mpsc::channel::<Snapshot>();
            let spawned = std::thread::Builder::new().name("background-skips-save".into()).spawn(move || {
                let Ok(snapshot) = rx.recv() else { return false };
                crate::guard::catch("writing the background skips", || write(&path, snapshot)).unwrap_or(false)
            });
            match spawned {
                Ok(h) => {
                    if tx.send(snapshot).is_err() {
                        self.dirty = true;
                    }
                    self.writer = Some(h);
                }
                Err(e) => {
                    log::warn!("background skips: could not start writing the record ({e}); tried again later");
                    self.dirty = true;
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            if !write(&path, snapshot) {
                self.dirty = true;
            }
        }
    }

    /// Write the record now if it changed (the library closes): waits for a write already running, and briefly for the
    /// record to finish loading. A failure is logged.
    pub(crate) fn save(&mut self) {
        if let Some(rx) = &self.loading {
            match rx.recv_timeout(CLOSE_WAIT) {
                Ok(loaded) => {
                    self.loading = None;
                    self.take_in(loaded);
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    self.loading = None;
                    self.take_in(Loaded::default());
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    // still reading (a slow drive): the file keeps what it had rather than only what was learned now
                    log::warn!("background skips: the record is still being read; what was learned since is not kept");
                    return;
                }
            }
        }
        self.writer_done(true);
        if !self.dirty {
            return;
        }
        self.saved_at = Some(Instant::now());
        let Some(path) = self.path.clone() else {
            self.dirty = false;
            return;
        };
        if write(&path, self.snapshot()) {
            self.dirty = false;
        }
    }
}

impl crate::Session {
    /// The record of photos the background jobs leave out, loaded for the open library ([`SkipRecord::bind`]) with
    /// what was read taken in when it is.
    pub(crate) fn skip_record(&mut self) -> &mut SkipRecord {
        let path = self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join(FILE_NAME));
        self.skips.bind(path);
        self.skips.poll();
        &mut self.skips
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_catalog::Source;

    fn photo(id: u64, path: &str) -> Photo {
        let name = path.rsplit('/').next().unwrap_or(path);
        let mut p = Photo::new(PhotoId(id), Source::File { path: path.to_string() }, name, "jpeg", 10, 10, "2026-12-12T00:00:00Z");
        p.file_size = 100;
        p
    }

    /// A fresh scratch folder for one test.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lc-skips-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wait_ready(r: &mut SkipRecord) {
        for _ in 0..500 {
            r.poll();
            if r.ready() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the look at the originals never finished");
    }

    #[test]
    fn failures_survive_a_restart_until_the_photo_changes() {
        let dir = scratch("restart");
        let file = dir.join(FILE_NAME);
        let present = dir.join("a.jpg");
        std::fs::write(&present, b"x").unwrap();
        let mut a = photo(1, &present.to_string_lossy());
        {
            let mut r = SkipRecord::default();
            r.bind(Some(file.clone()));
            r.remember(Work::Index, &a, false);
            assert!(r.skips(Work::Index, &a));
            assert!(!r.skips(Work::Faces, &a), "one job's failure holds back no other job");
        }
        let mut r = SkipRecord::default();
        r.bind(Some(file.clone()));
        wait_ready(&mut r);
        assert!(r.skips(Work::Index, &a), "remembered across a restart");
        a.content_hash = Some("new content".into());
        assert!(!r.skips(Work::Index, &a), "a changed photo is tried again");
        r.forget(Work::Index, a.id);
        assert_eq!(r.len(Work::Index), 0);
    }

    #[test]
    fn a_relinked_photo_is_tried_again_though_its_content_hash_is_kept() {
        let dir = scratch("relink");
        let file = dir.join(FILE_NAME);
        let mut a = photo(1, "/Volumes/Photos/a.raw");
        a.content_hash = Some("hash of a".into());
        {
            let mut r = SkipRecord::default();
            r.bind(Some(file.clone()));
            for work in [Work::Index, Work::Faces, Work::SourceColour] {
                r.remember(work, &a, true);
            }
        }
        let mut r = SkipRecord::default();
        r.bind(Some(file));
        wait_ready(&mut r);
        assert!(r.skips(Work::Faces, &a), "the drive is still away");
        // the drive comes back under another name, and the photo is relinked there: same content hash, another path
        a.source = Source::File { path: "/Volumes/Photos 1/a.raw".into() };
        for work in [Work::Index, Work::Faces, Work::SourceColour] {
            assert!(!r.skips(work, &a), "{work:?}: a relinked photo is tried again");
        }
    }

    #[test]
    fn what_is_let_go_while_the_record_loads_stays_let_go() {
        let dir = scratch("while-loading");
        let file = dir.join(FILE_NAME);
        let (a, b, c) = (photo(1, "/nowhere/a.jpg"), photo(2, "/nowhere/b.jpg"), photo(3, "/nowhere/c.jpg"));
        {
            let mut r = SkipRecord::default();
            r.bind(Some(file.clone()));
            r.remember(Work::Index, &a, false);
            r.remember(Work::Index, &b, false);
            r.remember(Work::Faces, &c, false);
        }
        let mut r = SkipRecord::default();
        r.bind(Some(file.clone()));
        // (whether or not the reading is done yet)
        r.forget(Work::Index, a.id);
        r.clear(Work::Faces);
        wait_ready(&mut r);
        assert!(!r.skips(Work::Index, &a), "forgotten");
        assert!(r.skips(Work::Index, &b), "kept");
        assert!(!r.skips(Work::Faces, &c), "cleared");
        drop(r);
        let mut r = SkipRecord::default();
        r.bind(Some(file));
        wait_ready(&mut r);
        assert!(!r.skips(Work::Index, &a) && r.skips(Work::Index, &b) && !r.skips(Work::Faces, &c), "and so is the file");
    }

    #[test]
    fn a_save_while_jobs_run_is_written_off_the_calling_thread_and_read_back() {
        let dir = scratch("async-save");
        let file = dir.join(FILE_NAME);
        let a = photo(1, "/nowhere/a.jpg");
        let mut r = SkipRecord::default();
        r.bind(Some(file.clone()));
        wait_ready(&mut r);
        r.remember(Work::SourceColour, &a, true);
        r.save_if_due();
        for _ in 0..500 {
            if r.writer.as_ref().is_none_or(|h| h.is_finished()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let mut again = SkipRecord::default();
        again.bind(Some(file));
        wait_ready(&mut again);
        assert!(again.skips(Work::SourceColour, &a));
        assert!(!again.dirty, "the original is still away: nothing to write");
    }

    #[test]
    fn the_file_written_always_fits_what_is_read_back() {
        let snapshot: Snapshot = (0..5000u64)
            .map(|i| ((Work::Index, i), Entry { content: i, offline: Some(Arc::from(format!("/Volumes/Photos/{i:0>200}.raw"))) }))
            .collect();
        let max = 64 * 1024;
        let bytes = encode_within(snapshot, max).expect("cut down to fit");
        assert!(u64::try_from(bytes.len()).unwrap() <= max);
        let body: FileBody = serde_json::from_slice(&bytes).unwrap();
        assert!(!body.entries.is_empty() && body.entries.len() < 5000, "{}", body.entries.len());
        // nothing fits at all: written empty, never a panic
        let tiny: Snapshot = vec![((Work::Faces, 1), Entry { content: 1, offline: None })];
        let bytes = encode_within(tiny, 30).expect("an empty record fits");
        assert!(serde_json::from_slice::<FileBody>(&bytes).unwrap().entries.is_empty());
        assert!(encode_within(Vec::new(), 1).is_none(), "not even an empty record fits: nothing is written");
    }

    #[test]
    fn a_photo_whose_original_comes_back_is_tried_again_at_the_next_opening() {
        let dir = scratch("back");
        let file = dir.join(FILE_NAME);
        let drive = dir.join("drive");
        let original = drive.join("b.raw");
        let b = photo(2, &original.to_string_lossy());
        let c = photo(3, &dir.join("gone/c.raw").to_string_lossy());
        {
            let mut r = SkipRecord::default();
            r.bind(Some(file.clone()));
            r.remember(Work::Faces, &b, true);
            r.remember(Work::Faces, &c, true);
        }
        // still away: both stay out, before and after the look
        let mut r = SkipRecord::default();
        r.bind(Some(file.clone()));
        wait_ready(&mut r);
        assert!(r.skips(Work::Faces, &b) && r.skips(Work::Faces, &c));
        drop(r);
        // the drive is back with b's original
        std::fs::create_dir_all(&drive).unwrap();
        std::fs::write(&original, b"raw").unwrap();
        let mut r = SkipRecord::default();
        r.bind(Some(file));
        let generation = r.generation();
        wait_ready(&mut r);
        assert!(!r.skips(Work::Faces, &b), "its original is back");
        assert!(r.skips(Work::Faces, &c), "still away");
        assert_ne!(r.generation(), generation);
    }

    #[test]
    fn a_damaged_or_foreign_record_is_empty_and_never_panics() {
        let dir = scratch("damaged");
        let file = dir.join(FILE_NAME);
        let p = photo(1, "/nowhere/a.jpg");
        let cases: [&[u8]; 6] = [
            b"",
            b"{",
            b"\xff\xfe\x00garbage",
            br#"{"version": 99, "entries": [{"work": "index", "photo": 1, "content": 0}]}"#,
            br#"{"version": 1, "entries": [{"work": "nonsense", "photo": -1}]}"#,
            br#"[1, 2, 3]"#,
        ];
        for bytes in cases {
            std::fs::write(&file, bytes).unwrap();
            let mut r = SkipRecord::default();
            r.bind(Some(file.clone()));
            wait_ready(&mut r);
            assert!(!r.skips(Work::Index, &p));
            // and it can be written over
            r.remember(Work::Index, &p, false);
            r.save();
            let mut again = SkipRecord::default();
            again.bind(Some(file.clone()));
            wait_ready(&mut again);
            assert!(again.skips(Work::Index, &p));
        }
    }

    #[test]
    fn a_library_in_memory_keeps_the_record_in_memory() {
        let p = photo(1, "/nowhere/a.jpg");
        let mut r = SkipRecord::default();
        r.bind(None);
        r.remember(Work::SourceColour, &p, true);
        r.save();
        assert!(r.skips(Work::SourceColour, &p));
        r.library_changed();
        r.bind(None);
        assert!(!r.skips(Work::SourceColour, &p), "another library starts empty");
    }
}
