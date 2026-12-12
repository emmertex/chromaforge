//! Background work that can't succeed for a photo, remembered across launches (issue #2236).
//!
//! The library's background jobs (search indexing, the face scan, reading source colours, reading originals) each go
//! through the photos they have still to do. A photo whose original is on a drive that isn't connected, or whose
//! picture can't be decoded, fails every time; without a record of it every launch tried the same photos again (rows
//! that came back at every start, for the same photos). This record keeps, per library and per job, the photos that
//! failed for their own reasons (never a model or device fault), and the jobs leave them out of their automatic runs:
//!
//! - **until the photo changes:** each entry holds a fingerprint of the photo's content key
//!   ([`crate::media::content_key`]); a photo reloaded, relinked, or read for the first time has another one, and the
//!   entry no longer applies;
//! - **or its original comes back:** an entry made because the original wasn't there keeps its path. When the record
//!   is loaded (the library opens) those paths are looked at on a worker thread, a folder at a time (an unmounted drive
//!   answers for all its files at once), and entries whose file is there again are dropped. Until that look is done
//!   such photos still count as skipped, so nothing is tried in vain while the drive is away.
//!
//! What a user asks for by name (a scan of a folder, `photo.readSourceColour {ids}`, the index of chosen photos) is
//! never held back by the record. The record lives beside the catalog (`background-skipped.json`); in a library that
//! isn't on disk it is kept in memory only. A damaged or unreadable file is an empty record (everything is tried once
//! more), never an error.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::time::Duration;

// (std's clock is not there in the browser build)
use web_time::Instant;

use lcc_catalog::{Photo, PhotoId};
use serde::{Deserialize, Serialize};

/// The record's file, in the library folder.
pub(crate) const FILE_NAME: &str = "background-skipped.json";
/// Format of the file; another one is an empty record.
const VERSION: u32 = 1;
/// The largest record file read (a few hundred thousand entries).
const MAX_FILE: u64 = 64 << 20;
/// The most entries kept: a record that would grow past it keeps what it has (the rest are tried at each launch, as
/// before the record).
const MAX_ENTRIES: usize = 1_000_000;
/// The record is written at most this often while jobs run (and when the library closes).
const SAVE_EVERY: Duration = Duration::from_secs(5);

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
    /// Fingerprint of the photo's content key when it failed.
    content: u64,
    /// The original's path, when it wasn't there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offline: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct FileBody {
    version: u32,
    entries: Vec<Stored>,
}

#[derive(Clone, Debug, PartialEq)]
struct Entry {
    content: u64,
    offline: Option<String>,
}

/// The fingerprint an entry is kept under for `photo`.
fn content_of(photo: &Photo) -> u64 {
    lcc_ml::fingerprint(&crate::media::content_key(photo))
}

/// The look at the originals that were away: the paths found there again.
type Check = Receiver<HashSet<String>>;

/// The record ([`self`]).
#[derive(Default)]
pub(crate) struct SkipRecord {
    /// Loaded for the open library ([`SkipRecord::library_changed`] unbinds it).
    bound: bool,
    path: Option<PathBuf>,
    entries: HashMap<(Work, u64), Entry>,
    dirty: bool,
    saved_at: Option<Instant>,
    /// The look at the originals that were away, while it runs.
    check: Option<Check>,
    /// Bumped when entries are dropped because their original came back (jobs that list once look again).
    generation: u64,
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

/// Which of `paths` are there: a folder that isn't is not looked into (all of an unmounted drive's files answer at
/// once). Runs on the checking thread.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn present(paths: Vec<String>) -> HashSet<String> {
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

impl SkipRecord {
    /// Another library is opening (or the open one closes): what was learned is written, and the record is loaded
    /// again for the next library at its first use.
    pub(crate) fn library_changed(&mut self) {
        self.save();
        self.bound = false;
        self.path = None;
        self.entries.clear();
        self.dirty = false;
        self.saved_at = None;
        self.check = None;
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
        if let Some(p) = self.path.clone() {
            self.load(&p);
        }
        self.start_check();
    }

    fn load(&mut self, path: &Path) {
        let bytes = match crate::bounded_read::read_bounded(path, MAX_FILE) {
            Ok(b) => b,
            Err(e) => {
                if path.exists() {
                    log::warn!("background skips: cannot read {}: {e}; everything is tried again", path.display());
                }
                return;
            }
        };
        let body: FileBody = match serde_json::from_slice(&bytes) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("background skips: {} is damaged ({e}); everything is tried again", path.display());
                return;
            }
        };
        if body.version != VERSION {
            return;
        }
        for s in body.entries.into_iter().take(MAX_ENTRIES) {
            self.entries.insert((s.work, s.photo), Entry { content: s.content, offline: s.offline });
        }
    }

    /// Look at the originals that were away, on a worker thread.
    fn start_check(&mut self) {
        let mut paths: Vec<String> = self.entries.values().filter_map(|e| e.offline.clone()).collect();
        if paths.is_empty() {
            return;
        }
        paths.sort();
        paths.dedup();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let (tx, rx) = std::sync::mpsc::channel();
            let spawned = std::thread::Builder::new().name("background-skips".into()).spawn(move || {
                let back = crate::guard::catch("checking originals that were away", || present(paths)).unwrap_or_default();
                let _ = tx.send(back);
            });
            match spawned {
                Ok(_) => self.check = Some(rx),
                Err(e) => {
                    // nothing can say which came back: try them all, as before the record
                    log::warn!("background skips: could not start checking originals ({e}); they are tried again");
                    self.entries.retain(|_, e| e.offline.is_none());
                    self.dirty = true;
                }
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            // no file system: nothing is ever away
            let _ = paths;
            self.entries.retain(|_, e| e.offline.is_none());
        }
    }

    /// Take in the look at the originals that were away, when it is done. Cheap: call it before using the record.
    pub(crate) fn poll(&mut self) {
        let Some(rx) = &self.check else { return };
        let back = match rx.try_recv() {
            Ok(back) => back,
            Err(TryRecvError::Empty) => return,
            // the thread ended without an answer: nothing can say which came back, so all are tried again
            Err(TryRecvError::Disconnected) => self.entries.values().filter_map(|e| e.offline.clone()).collect(),
        };
        self.check = None;
        let before = self.entries.len();
        self.entries.retain(|_, e| e.offline.as_ref().is_none_or(|p| !back.contains(p)));
        if self.entries.len() != before {
            log::info!("background skips: {} photo(s) whose original is back are tried again", before - self.entries.len());
            self.dirty = true;
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Whether the look at the originals that were away is done (a job that lists its photos once waits for it).
    pub(crate) fn ready(&self) -> bool {
        self.bound && self.check.is_none()
    }

    /// Changes when photos are let go because their originals came back.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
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
        let offline = if offline { crate::cmd::missing::checked_path(photo).map(str::to_string) } else { None };
        let entry = Entry { content: content_of(photo), offline };
        if self.entries.get(&(work, photo.id.0)) == Some(&entry) {
            return;
        }
        if self.entries.len() >= MAX_ENTRIES && !self.entries.contains_key(&(work, photo.id.0)) {
            return;
        }
        self.entries.insert((work, photo.id.0), entry);
        self.dirty = true;
    }

    /// `work` succeeded for photo `id` (or is asked to try it again).
    pub(crate) fn forget(&mut self, work: Work, id: PhotoId) {
        if self.entries.remove(&(work, id.0)).is_some() {
            self.dirty = true;
        }
    }

    /// Every photo is tried again by `work` (its index or scan was cleared).
    pub(crate) fn clear(&mut self, work: Work) {
        let before = self.entries.len();
        self.entries.retain(|(w, _), _| *w != work);
        self.dirty |= self.entries.len() != before;
    }

    /// How many photos `work` leaves out (tests, status).
    #[cfg(test)]
    pub(crate) fn len(&self, work: Work) -> usize {
        self.entries.keys().filter(|(w, _)| *w == work).count()
    }

    /// Write the record when it changed and [`SAVE_EVERY`] has passed.
    pub(crate) fn save_if_due(&mut self) {
        if self.dirty && self.saved_at.is_none_or(|t| t.elapsed() >= SAVE_EVERY) {
            self.save();
        }
    }

    /// Write the record now if it changed (atomically; a failure is logged and tried again later).
    pub(crate) fn save(&mut self) {
        if !self.dirty {
            return;
        }
        self.saved_at = Some(Instant::now());
        let Some(path) = self.path.clone() else {
            self.dirty = false;
            return;
        };
        let mut entries: Vec<Stored> = self
            .entries
            .iter()
            .map(|((work, photo), e)| Stored { work: *work, photo: *photo, content: e.content, offline: e.offline.clone() })
            .collect();
        entries.sort_by_key(|s| (s.photo, s.work as u8));
        let body = FileBody { version: VERSION, entries };
        let bytes = match serde_json::to_vec(&body) {
            Ok(b) => b,
            Err(e) => {
                log::warn!("background skips: cannot write the record: {e}");
                return;
            }
        };
        match lcc_catalog::safe_file::write_atomic_nosync(&path, &bytes) {
            Ok(()) => self.dirty = false,
            Err(e) => log::warn!("background skips: cannot write {}: {e}", path.display()),
        }
    }
}

impl crate::Session {
    /// The record of photos the background jobs leave out, loaded for the open library ([`SkipRecord::bind`]) with
    /// what the look at originals that were away found taken in.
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
        assert!(r.skips(Work::Faces, &b) && r.skips(Work::Faces, &c), "held back while the look runs");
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
