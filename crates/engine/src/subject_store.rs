//! The Subject model's selections kept with the library (`<library>/subject-masks/`), one small file per photo and
//! framing ([`lcc_pipeline::auto_mask::SubjectStore`]): an export, a 1:1 view and the next session reuse the selection
//! a preview build or the loupe found instead of running the model again for each photo. On a 261-photo export with a
//! Subject mask preset the model ran once more per photo, 10–38 s each on the processor behind one lock, after the
//! import's previews had found every subject already.
//!
//! A file is `LCSM`, a format version, the grid's width and height (u32 LE) and its `f32` samples (LE), deflated. A
//! file that doesn't read back as that is ignored (the model runs, and the file is written again).
//!
//! The folder has a size cap ([`budget_for`]), like the preview cache: past it, the selections used least recently go
//! first (the files not used this session by date, oldest first, then this session's by when they were last used),
//! down to four fifths of the cap. The selections of the photos that are open ([`hold`]: the photo on screen) never
//! go. A crop, a turn or a new lens correction makes a new selection under a new name; the old one stays until the
//! cap lets it go.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use lcc_raster::Plane;

const MAGIC: &[u8; 4] = b"LCSM";
const VERSION: u32 = 1;
/// The largest grid a file may hold (the model gives 1024 × 1024).
const MAX_SIDE: usize = 4096;
/// The folder in the library, named for the model whose selections it keeps.
pub const DIR: &str = "subject-masks";
/// The model the selections are of: a file of another model is never read.
const MODEL: &str = "birefnet-lite";
/// The file name's extension (and, with `.part` after it, a file being written).
pub(crate) const EXT: &str = "lcsm";
/// The cap of a library with few photos.
pub const BASE_BYTES: u64 = 512 << 20;
/// What one photo's selection takes (60 Canon R5 C photos measured 2.7–3.4 MB each, 3.1 MB median).
pub const PER_PHOTO_BYTES: u64 = 4 << 20;
/// A file not used for this long has its date brought forward when it is read (a read writes nothing otherwise).
const STALE: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// The cap for a library of `photos`: [`BASE_BYTES`], or room for every photo's selection when that is more (an
/// export of the whole library never lets go of the selections its previews found).
pub fn budget_for(photos: usize) -> u64 {
    BASE_BYTES.max((photos as u64).saturating_mul(PER_PHOTO_BYTES))
}

/// The selections kept in a folder.
pub struct DiskStore {
    dir: PathBuf,
    /// Bytes the folder may hold.
    budget: AtomicU64,
    /// Bytes in the folder (`None` until first counted, on the first write).
    total: Mutex<Option<u64>>,
    /// When each selection was last used in this session (a count, larger is later).
    used: Mutex<HashMap<u64, u64>>,
    clock: AtomicU64,
    /// The photos ([`lcc_pipeline::SourceIdentity::key`]) whose selections never go: the open ones.
    held: RwLock<Vec<u64>>,
}

/// A selection's file, as the folder lists it.
struct Kept {
    path: PathBuf,
    bytes: u64,
    modified: std::time::SystemTime,
    /// `(photo, key)` from the name (`None`: a name from before, or a file being written).
    name: Option<(u64, u64)>,
}

impl DiskStore {
    pub fn new(dir: PathBuf, budget: u64) -> DiskStore {
        DiskStore {
            dir,
            budget: AtomicU64::new(budget),
            total: Mutex::new(None),
            used: Mutex::new(HashMap::new()),
            clock: AtomicU64::new(0),
            held: RwLock::new(Vec::new()),
        }
    }

    fn file(&self, key: u64, photo: Option<u64>) -> PathBuf {
        self.dir.join(format!("{MODEL}-{:016x}-{key:016x}.{EXT}", photo.unwrap_or(0)))
    }

    /// The photos whose selections never go (the open ones).
    pub fn hold(&self, photos: &[u64]) {
        let mut held = self.held.write().unwrap_or_else(PoisonError::into_inner);
        if held.as_slice() != photos {
            *held = photos.to_vec();
        }
    }

    fn touch(&self, key: u64) {
        let at = self.clock.fetch_add(1, Ordering::Relaxed);
        self.used.lock().unwrap_or_else(PoisonError::into_inner).insert(key, at);
    }

    /// The selection files in the folder (only names of the store's own shape: nothing else is ever deleted).
    fn list(&self) -> Vec<Kept> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut out = Vec::new();
        for e in entries.flatten() {
            let Ok(name) = e.file_name().into_string() else { continue };
            let Some(parsed) = parse_name(&name) else { continue };
            // (a link is never followed, nor a folder deleted)
            let Ok(m) = std::fs::symlink_metadata(e.path()) else { continue };
            if !m.is_file() {
                continue;
            }
            out.push(Kept { path: e.path(), bytes: m.len(), modified: m.modified().unwrap_or(std::time::UNIX_EPOCH), name: parsed });
        }
        out
    }

    /// Bytes in the folder now (counts it).
    pub fn size(&self) -> u64 {
        self.list().iter().map(|k| k.bytes).sum()
    }

    /// Change the cap; a folder over a lower one is pruned now.
    pub fn set_budget(&self, bytes: u64) {
        if self.budget.swap(bytes, Ordering::Relaxed) <= bytes {
            return;
        }
        let mut total = self.total.lock().unwrap_or_else(PoisonError::into_inner);
        if total.is_some_and(|t| t > bytes) {
            *total = Some(self.prune(None));
        }
    }

    /// Let go of the least recently used selections down to four fifths of the cap, never one of an open photo nor
    /// `keep` (the one just written). Answers the bytes left. Called with [`Self::total`] held.
    fn prune(&self, keep: Option<u64>) -> u64 {
        let mut files = self.list();
        let mut total: u64 = files.iter().map(|k| k.bytes).sum();
        let target = self.budget.load(Ordering::Relaxed) / 5 * 4;
        if total <= target {
            return total;
        }
        let held = self.held.read().unwrap_or_else(PoisonError::into_inner).clone();
        let used = self.used.lock().unwrap_or_else(PoisonError::into_inner).clone();
        // not used this session first (oldest date first), then this session's (least recently used first)
        files.sort_by_key(|k| (k.name.and_then(|(_, key)| used.get(&key).copied()), k.modified));
        let mut gone = Vec::new();
        for k in files {
            if total <= target {
                break;
            }
            if let Some((photo, key)) = k.name
                && (Some(key) == keep || (photo != 0 && held.contains(&photo)))
            {
                continue;
            }
            if std::fs::remove_file(&k.path).is_ok() {
                total = total.saturating_sub(k.bytes);
                gone.extend(k.name.map(|(_, key)| key));
            }
        }
        if !gone.is_empty() {
            log::info!("subject masks: let {} selection(s) go to stay under the cap", gone.len());
            let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
            for key in gone {
                used.remove(&key);
            }
        }
        total
    }
}

/// `(photo, key)` of a file named by [`DiskStore::file`]; `Some(None)` for the store's other files (a name from before
/// the photo was in it, or a file being written), `None` for a file that is not the store's.
fn parse_name(name: &str) -> Option<Option<(u64, u64)>> {
    let rest = name.strip_prefix(MODEL)?.strip_prefix('-')?;
    let hex = |s: &str| (s.len() == 16).then(|| u64::from_str_radix(s, 16).ok()).flatten();
    if let Some(stem) = rest.strip_suffix(".lcsm.part").or_else(|| rest.strip_suffix(".lcsm.tmp")) {
        return stem.split('-').all(|p| hex(p).is_some()).then_some(None);
    }
    let stem = rest.strip_suffix(".lcsm")?;
    match stem.split_once('-') {
        Some((photo, key)) => Some(Some((hex(photo)?, hex(key)?))),
        // (named by key alone, before)
        None => hex(stem).map(|_| None),
    }
}

/// `plane` as a file's bytes.
fn encode(plane: &Plane) -> Vec<u8> {
    let mut raw = Vec::with_capacity(plane.data.len().saturating_mul(4));
    for v in &plane.data {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    let packed = miniz_oxide::deflate::compress_to_vec(&raw, 1);
    let mut out = Vec::with_capacity(packed.len() + 16);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&u32::try_from(plane.width).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&u32::try_from(plane.height).unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&packed);
    out
}

/// A file's bytes as a plane, if they are one.
fn decode(bytes: &[u8]) -> Option<Plane> {
    let word = |at: usize| bytes.get(at..at.checked_add(4)?).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes);
    if bytes.get(..4)? != MAGIC || word(4)? != VERSION {
        return None;
    }
    let (w, h) = (usize::try_from(word(8)?).ok()?, usize::try_from(word(12)?).ok()?);
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    let n = w.checked_mul(h)?;
    let raw = miniz_oxide::inflate::decompress_to_vec_with_limit(bytes.get(16..)?, n.checked_mul(4)?).ok()?;
    if raw.len() != n.checked_mul(4)? {
        return None;
    }
    let data: Vec<f32> = raw.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
    if data.len() != n || !data.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(Plane { width: w, height: h, data })
}

impl lcc_pipeline::auto_mask::SubjectStore for DiskStore {
    fn get(&self, key: u64, photo: Option<u64>) -> Option<Plane> {
        let path = self.file(key, photo);
        let bytes = std::fs::read(&path).ok()?;
        let p = decode(&bytes);
        if p.is_none() {
            log::info!("subject masks: {} is damaged; the subject is found again", path.display());
            return None;
        }
        // recency for the cap without a write for every read: remembered for this session, and a file not used for a
        // long while has its date brought forward (for the sessions after)
        self.touch(key);
        let now = std::time::SystemTime::now();
        let unused = std::fs::metadata(&path).and_then(|m| m.modified()).ok().and_then(|at| now.duration_since(at).ok());
        if unused.is_some_and(|d| d > STALE)
            && let Ok(f) = std::fs::File::options().write(true).open(&path)
        {
            let _ = f.set_modified(now);
        }
        p
    }

    fn put(&self, key: u64, photo: Option<u64>, plane: &Plane) {
        let path = self.file(key, photo);
        let tmp = path.with_extension("lcsm.part");
        let bytes = encode(plane);
        // (held across the write: two workers' writes and a prune keep one count)
        let mut total = self.total.lock().unwrap_or_else(PoisonError::into_inner);
        let before = std::fs::symlink_metadata(&path).map_or(0, |m| m.len());
        let written = std::fs::create_dir_all(&self.dir).and_then(|()| std::fs::write(&tmp, &bytes)).and_then(|()| std::fs::rename(&tmp, &path));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            log::info!("subject masks: could not keep {}: {e}", path.display());
            return;
        }
        self.touch(key);
        let now = match *total {
            Some(t) => t.saturating_sub(before).saturating_add(bytes.len() as u64),
            // the first write of the session counts the folder
            None => self.size(),
        };
        *total = Some(if now > self.budget.load(Ordering::Relaxed) { self.prune(Some(key)) } else { now });
    }
}

/// The store installed for the open library (for [`hold`]).
static CURRENT: RwLock<Option<Arc<DiskStore>>> = RwLock::new(None);

/// The open library has `photos` now: the cap grows with it ([`budget_for`]; it never shrinks while the library is open).
pub fn library_grew(photos: usize) {
    if let Some(store) = CURRENT.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
        let cap = budget_for(photos);
        if cap > store.budget.load(Ordering::Relaxed) {
            store.set_budget(cap);
        }
    }
}

/// The photos ([`lcc_pipeline::SourceIdentity::key`]) whose selections the cap never lets go: the open ones.
pub fn hold(photos: &[u64]) {
    if let Some(store) = CURRENT.read().unwrap_or_else(PoisonError::into_inner).as_ref() {
        store.hold(photos);
    }
}

/// Keep the Subject model's selections with the library at `dir` (`None`: a library not on disk, in memory only), in at
/// most [`budget_for`] `photos`. Not in the engine's unit tests: their libraries come and go side by side, and the
/// store is one for the process.
pub fn install(dir: Option<&Path>, photos: usize) {
    if cfg!(test) {
        return;
    }
    let store = dir.map(|d| Arc::new(DiskStore::new(d.join(DIR), budget_for(photos))));
    *CURRENT.write().unwrap_or_else(PoisonError::into_inner) = store.clone();
    lcc_pipeline::auto_mask::set_subject_store(store.map(|s| s as Arc<dyn lcc_pipeline::auto_mask::SubjectStore>));
}

#[cfg(test)]
mod tests {
    use lcc_pipeline::auto_mask::SubjectStore;

    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lcc-subject-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// A grid whose samples differ for every `n` (deflate can't fold one into another).
    fn plane(n: u64) -> Plane {
        let mut p = Plane::new(64, 48);
        let mut x = n.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        for v in p.data.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *v = (x % 1000) as f32 / 999.0;
        }
        p
    }

    #[test]
    fn a_kept_selection_reads_back_as_it_was() {
        let dir = temp("read");
        let store = DiskStore::new(dir.clone(), BASE_BYTES);
        let p = plane(1);
        assert!(store.get(7, Some(3)).is_none(), "nothing kept yet");
        store.put(7, Some(3), &p);
        let back = store.get(7, Some(3)).expect("kept");
        assert_eq!((back.width, back.height), (64, 48));
        assert_eq!(back.data, p.data, "exactly the model's grid");
        // a damaged file is ignored, never trusted
        std::fs::write(store.file(7, Some(3)), b"LCSM\x01\0\0\0garbage").unwrap();
        assert!(store.get(7, Some(3)).is_none());
        let mut huge = encode(&p);
        huge[8..12].copy_from_slice(&100_000u32.to_le_bytes());
        assert!(decode(&huge).is_none(), "a size past the limit");
        assert!(decode(b"").is_none() && decode(b"LCSM").is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_cap_grows_with_the_library() {
        assert_eq!(budget_for(0), BASE_BYTES);
        assert_eq!(budget_for(100), BASE_BYTES);
        assert_eq!(budget_for(3000), 3000 * PER_PHOTO_BYTES, "a 3,000-photo wedding keeps every photo's selection");
        assert_eq!(budget_for(usize::MAX), u64::MAX, "no overflow");
    }

    #[test]
    fn only_the_stores_own_names_are_listed() {
        assert_eq!(parse_name("birefnet-lite-00000000000000ab-00000000000000cd.lcsm"), Some(Some((0xab, 0xcd))));
        assert_eq!(parse_name("birefnet-lite-00000000000000cd.lcsm"), Some(None), "a name from before");
        assert_eq!(parse_name("birefnet-lite-00000000000000ab-00000000000000cd.lcsm.part"), Some(None), "a file being written");
        for other in
            ["notes.txt", "birefnet-lite-zz.lcsm", "other-00000000000000cd.lcsm", "birefnet-lite-00000000000000cd.jpg", "birefnet-lite-.lcsm"]
        {
            assert_eq!(parse_name(other), None, "{other}");
        }
    }

    /// Past the cap the least recently used selections go first, down to four fifths of it; the open photo's never go,
    /// nor does a file that is not the store's.
    #[test]
    fn past_the_cap_the_least_recently_used_go_first_and_the_open_photos_stay() {
        let dir = temp("cap");
        let one = encode(&plane(0)).len() as u64;
        // room for 10 selections: the 11th write prunes to 8
        let store = DiskStore::new(dir.clone(), one * 10 + one / 2);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("notes.txt"), vec![b'x'; (one * 20) as usize]).unwrap();
        // photo 100's selection, written first, is the open photo's
        store.hold(&[100]);
        store.put(1, Some(100), &plane(1));
        for key in 2..=10 {
            store.put(key, Some(key), &plane(key));
        }
        assert_eq!(store.list().len(), 10, "under the cap nothing goes");
        // photo 2's selection is used again: it is now more recent than 3..=10
        assert!(store.get(2, Some(2)).is_some());
        store.put(11, Some(11), &plane(11));
        let left: Vec<u64> = {
            let mut k: Vec<u64> = store.list().iter().filter_map(|k| k.name.map(|(_, key)| key)).collect();
            k.sort_unstable();
            k
        };
        assert!(store.size() <= store.budget.load(Ordering::Relaxed) / 5 * 4, "pruned to four fifths of the cap");
        assert!(left.contains(&1), "the open photo's selection stays, though it was used least recently: {left:?}");
        assert!(left.contains(&11), "the one just written stays: {left:?}");
        assert!(left.contains(&2), "the one read again stays: {left:?}");
        assert!(!left.contains(&3) && !left.contains(&4), "the least recently used went first: {left:?}");
        assert!(dir.join("notes.txt").is_file(), "a file that is not the store's is never deleted");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The selections from an earlier session (not used in this one) go before this session's, oldest date first.
    #[test]
    fn last_sessions_selections_go_before_this_sessions() {
        let dir = temp("session");
        let one = encode(&plane(0)).len() as u64;
        let earlier = DiskStore::new(dir.clone(), u64::MAX);
        for key in 1..=4 {
            earlier.put(key, Some(key), &plane(key));
        }
        // dated: 1 is the oldest
        for key in 1..=4u64 {
            let f = std::fs::File::options().write(true).open(earlier.file(key, Some(key))).unwrap();
            f.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600 * (10 - key))).unwrap();
        }
        let store = DiskStore::new(dir.clone(), one * 5 + one / 2);
        store.put(5, Some(5), &plane(5));
        store.put(6, Some(6), &plane(6));
        let left: Vec<u64> = store.list().iter().filter_map(|k| k.name.map(|(_, key)| key)).collect();
        assert!(!left.contains(&1) && !left.contains(&2), "the oldest of the earlier session went: {left:?}");
        assert!(left.contains(&5) && left.contains(&6), "this session's stay: {left:?}");
        // a lower cap prunes at once
        store.set_budget(one + one / 2);
        assert!(store.size() <= one + one / 2);
        let _ = std::fs::remove_dir_all(dir);
    }
}
