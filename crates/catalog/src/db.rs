//! Catalog storage v4 (native): a [redb](https://docs.rs/redb) database, `catalog.redb`.
//!
//! The op log (`catalog.log`, see [`crate::journal`]) is unchanged: it is still the undo journal,
//! the change feed and the crash-safe record of every op. What changes is the snapshot: instead
//! of rewriting the whole catalog as one JSON file, a **checkpoint** writes only what changed
//! since the last one (photos whose `Arc` changed, albums, stacks, links and preview entries that
//! differ) in one ACID transaction, together with the `seq` of the last op it holds. Loading reads
//! the tables in parallel and replays the log records after that `seq`.
//!
//! Tables:
//!
//! | table | key → value |
//! |---|---|
//! | `meta` | `format`, `version`, `seq`, `head` (ids counters, label names, browse times, the folders' records: colour labels and Custom Orders) |
//! | `photos` | photo id → photo JSON, develop settings as references ([`crate::settings_ref`]) |
//! | `develop_settings` | settings hash → settings JSON (develop, History steps, Versions; shared) |
//! | `collections` | album id → album JSON (albums, smart albums, folders of albums) |
//! | `stacks` | stack id → stack JSON |
//! | `previews` | photo id → [`PreviewEntry`] JSON |
//! | `vignetting_maps` | vignetting map id → [`crate::VignettingMapRecord`] JSON (only added to; a map can be withdrawn, format 18) |
//! | `remote_identity` | (photo id, service, account) → [`RemoteIdentity`] JSON |
//! | `remote_identity_by_remote` | (service, account, remote id) → photo id |
//! | `folders`, `keywords`, `idx_camera`, `idx_captured_day` | value → photo ids (multimap): secondary indexes (rating and flag have too few values for an index to beat a scan) |
//!
//! [`CatalogDb`] also reads single photos and pages of ids straight from the file (lazily,
//! without loading the catalog), for tools and the paging grid.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use lcc_develop::DevelopSettings;
use redb::{Database, MultimapTableDefinition, ReadableDatabase, ReadableTable, ReadableTableMetadata, TableDefinition};

use crate::remote::{PreviewEntry, RemoteIdentity, RemoteTable};
use crate::sealed;
use crate::settings_ref::{self, Resolver};
use crate::{Album, AlbumId, Catalog, CatalogError, ColorLabel, Photo, PhotoId, Result, Stack, StackId};

pub const DB_FILE: &str = "catalog.redb";
pub(crate) const FORMAT: &str = crate::journal::V4_FORMAT;
/// The largest store that "is this really another app's, or damaged?" copies to check (see `CatalogDb::damage_behind`):
/// a bigger one is refused with what it says about itself, so a failed open never fills the temporary folder.
const DAMAGE_CHECK_MAX_BYTES: u64 = 16 << 30;

const T_META: &str = "meta";
pub(crate) const META: TableDefinition<&str, &[u8]> = TableDefinition::new(T_META);
const T_PHOTOS: &str = "photos";
const T_SETTINGS: &str = "develop_settings";
const T_COLLECTIONS: &str = "collections";
const T_STACKS: &str = "stacks";
const T_PREVIEWS: &str = "previews";
const T_VIGNETTING: &str = "vignetting_maps";
const T_REMOTE: &str = "remote_identity";
const PHOTOS: TableDefinition<u64, &[u8]> = TableDefinition::new(T_PHOTOS);
const SETTINGS: TableDefinition<u128, &[u8]> = TableDefinition::new(T_SETTINGS);
const COLLECTIONS: TableDefinition<u64, &[u8]> = TableDefinition::new(T_COLLECTIONS);
const STACKS: TableDefinition<u64, &[u8]> = TableDefinition::new(T_STACKS);
const PREVIEWS: TableDefinition<u64, &[u8]> = TableDefinition::new(T_PREVIEWS);
/// Flat-field maps by id (format 18; absent from older stores until their first checkpoint).
const VIGNETTING_CALIBRATION: TableDefinition<&str, &[u8]> = TableDefinition::new(T_VIGNETTING);
const REMOTE: TableDefinition<(u64, &str, &str), &[u8]> = TableDefinition::new(T_REMOTE);
const REMOTE_BY_REMOTE: TableDefinition<(&str, &str, &str), u64> = TableDefinition::new("remote_identity_by_remote");
const FOLDERS: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new("folders");
const KEYWORDS: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new("keywords");
const IDX_CAMERA: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new("idx_camera");
const IDX_DAY: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new("idx_captured_day");
const STR_INDEXES: [MultimapTableDefinition<&str, u64>; 4] = [FOLDERS, KEYWORDS, IDX_CAMERA, IDX_DAY];

pub(crate) fn dberr(e: impl std::fmt::Display) -> CatalogError {
    let msg = format!("{DB_FILE}: {e}");
    // redb reports a damaged file (`StorageError::Corrupted`, through every wrapping error type)
    // as "DB corrupted: …", a garbled header as "Not a redb database": that is damage the user restores from a backup, not an I/O failure
    if msg.contains("DB corrupted") || msg.contains("Not a redb database") {
        CatalogError::Corrupt(format!("{msg} (restore it from a backup)"))
    } else {
        CatalogError::Io(msg)
    }
}

fn corrupt(what: impl std::fmt::Display) -> CatalogError {
    CatalogError::Corrupt(format!("{DB_FILE}: {what}"))
}

/// The small, catalog-wide part (one record).
#[derive(serde::Serialize, serde::Deserialize, Default, PartialEq, Clone)]
struct Head {
    next_photo: u64,
    next_album: u64,
    next_stack: u64,
    #[serde(default)]
    label_names: BTreeMap<ColorLabel, String>,
    #[serde(default)]
    browsed: BTreeMap<String, String>,
    /// Keywords listed on their own or given attributes (format version 5).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keyword_list: BTreeMap<String, crate::keywords::ListedKeyword>,
    /// What the library keeps about its folders (format version 5): colour labels, and from
    /// format version 23 the Custom Order of each folder's photos, which can run to many ids.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    folder_records: BTreeMap<String, crate::FolderRecord>,
    /// The Map module's saved locations (format version 6).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    saved_locations: BTreeMap<String, lcc_geo::SavedLocation>,
}

impl Head {
    fn of(c: &Catalog) -> Head {
        Head {
            next_photo: c.next_photo,
            next_album: c.next_album,
            next_stack: c.next_stack,
            label_names: c.label_names.clone(),
            browsed: c.browsed.clone(),
            keyword_list: c.keyword_list.clone(),
            folder_records: c.folder_records.clone(),
            saved_locations: c.saved_locations.clone(),
        }
    }
}

/// Whether two photo records are the same as far as the store holds them: the very `Arc`, or the same serialised record
/// (what is not serialised, such as a plug-in field index built after the open, makes no difference to the store).
fn photo_same(a: &Arc<Photo>, b: &Arc<Photo>) -> bool {
    Arc::ptr_eq(a, b) || serde_json::to_vec(a.as_ref()).ok().is_some_and(|x| serde_json::to_vec(b.as_ref()).ok().is_some_and(|y| x == y))
}

/// A secondary index to look photos up by.
#[derive(Clone, Debug, PartialEq)]
pub enum Index<'a> {
    /// Photos directly in this folder (as [`crate::folder_of`] gives it).
    Folder(&'a str),
    /// A keyword, exactly (case-insensitive).
    Keyword(&'a str),
    /// Camera model, case-insensitive.
    Camera(&'a str),
    /// Capture date prefix (`2026`, `2026-04`, `2026-04-12`).
    Captured(&'a str),
}

/// Index entries of one photo: (table, key).
fn str_keys(p: &Photo) -> Vec<(usize, String)> {
    let mut v = Vec::with_capacity(4 + p.meta.keywords.len());
    if let Some(f) = crate::folder_of(p) {
        v.push((0, f));
    }
    for k in &p.meta.keywords {
        v.push((1, k.to_lowercase()));
    }
    if !p.meta.camera.is_empty() {
        v.push((2, p.meta.camera.to_lowercase()));
    }
    if let Some(day) = p.captured.as_deref().and_then(|c| c.get(..10)) {
        v.push((3, day.to_string()));
    }
    v
}

/// Run `f` over `items` on up to 16 worker threads, in order (on this thread below `min` items).
pub(crate) fn par_map<T: Sync, R: Send>(items: &[T], min: usize, f: impl Fn(&T) -> R + Sync) -> Result<Vec<R>> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16);
    if items.len() < min.max(2) || threads == 1 {
        return Ok(items.iter().map(&f).collect());
    }
    let chunk = items.len().div_ceil(threads);
    let f = &f;
    std::thread::scope(|s| {
        let handles: Vec<_> = items.chunks(chunk).map(|c| s.spawn(move || c.iter().map(f).collect::<Vec<R>>())).collect();
        let mut out = Vec::with_capacity(items.len());
        for h in handles {
            out.extend(h.join().map_err(|_| CatalogError::Io("catalog worker thread panicked".into()))?);
        }
        Ok(out)
    })
}

/// What the store holds as of the last checkpoint (to find what changed since).
#[derive(Default)]
struct Baseline {
    photos: HashMap<PhotoId, Arc<Photo>>,
    albums: BTreeMap<AlbumId, Album>,
    stacks: BTreeMap<StackId, Stack>,
    previews: BTreeMap<PhotoId, PreviewEntry>,
    remote: RemoteTable,
    /// The vignetting maps written (the table only grows; a record changes when it is withdrawn or put in use again,
    /// which [`Arc::ptr_eq`] tells: an op replaces the record it changes).
    vignetting_maps: BTreeMap<lcc_develop::VignettingMapId, Arc<crate::VignettingMapRecord>>,
    head: Head,
}

/// The v4 store of a library. The file is opened for each load, checkpoint or read and closed
/// right after (cheap for redb): a session never holds it between writes, so reopening a library
/// in the same process works as with the JSON snapshot, and one session per library stays the
/// job of [`crate::LibraryLock`]. Checkpoints check a generation number, so a store that another
/// writer changed since is rewritten whole rather than patched.
pub struct CatalogDb {
    path: PathBuf,
    /// The store's generation as of the last load or checkpoint.
    generation: u64,
    /// The catalog format the store says it holds (`meta.version`; 0 when missing), as of the
    /// last open, load, checkpoint or [`CatalogDb::mark_version`].
    version: u32,
    /// Settings hashes already in `develop_settings`.
    known: Arc<RwLock<HashSet<u128>>>,
    base: Baseline,
    last: CheckpointStats,
    /// Records the last load could not decode (see [`CatalogDb::unreadable`]).
    unreadable: usize,
    /// Of those, the photos, collections and stacks filed under a key other than their own id.
    misfiled: usize,
    /// Of those, the records that failed their checksum ([`crate::sealed`]).
    damaged: usize,
    /// Whether the last load moved an id counter past the keys in the store.
    counters_lifted: bool,
    /// Whether the head record on disk is still behind the counters in memory (the load lifted them and no checkpoint has
    /// written the head since). The baseline's head is the lifted one, so without this a checkpoint that does not move the
    /// counters leaves the stale head behind, and a removed top id is handed out again after the next open.
    head_behind: bool,
    /// The `seq` the store holds (`meta.seq`) as of the last open, load or checkpoint.
    stored_seq: u64,
    /// The largest store a load reads into memory first, set by tests (otherwise [`load_memory_max`]).
    memory_max: Option<u64>,
}

/// What a checkpoint wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CheckpointStats {
    pub photos_written: usize,
    pub photos_removed: usize,
    pub settings_written: usize,
    pub encode_ms: f64,
    pub commit_ms: f64,
    /// Size of the store file afterwards.
    pub bytes: u64,
}

fn open_database(path: &Path, create: bool) -> Result<Database> {
    let mut b = Database::builder();
    // redb's own page cache (default 1 GiB): the catalog lives in RAM already
    b.set_cache_size(64 << 20);
    let file = std::fs::OpenOptions::new().read(true).write(true).create(create).truncate(false).open(path).map_err(dberr)?;
    // (as redb's own `open`: an empty file is not a store, and only a create makes one in it)
    if !create && file.metadata().map_err(dberr)?.len() == 0 {
        return Err(dberr(std::io::Error::new(std::io::ErrorKind::InvalidData, "the file is empty, not a store")));
    }
    b.create_with_backend(SyncedFile::new(file).map_err(dberr)?).map_err(dberr)
}

/// The store for a load, read through [`ChunkedFile`] (up to `budget` bytes of it kept), and what is read of it.
fn open_database_chunked(path: &Path, budget: u64) -> Result<(Database, Arc<FileReads>)> {
    let mut b = Database::builder();
    b.set_cache_size(64 << 20);
    let file = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(dberr)?;
    if file.metadata().map_err(dberr)?.len() == 0 {
        return Err(dberr(std::io::Error::new(std::io::ErrorKind::InvalidData, "the file is empty, not a store")));
    }
    let chunked = ChunkedFile::new(SyncedFile::new(file).map_err(dberr)?, budget).map_err(dberr)?;
    let reads = chunked.file_reads();
    Ok((b.create_with_backend(chunked).map_err(dberr)?, reads))
}

/// The store file as redb's storage: redb's own file backend (its reads, writes and locks), with
/// each flush made by [`crate::safe_file::sync_file`]. redb flushes on every commit and every
/// writable open; macOS makes that a full flush (`F_FULLFSYNC`), which an SMB share refuses while a
/// plain `fsync` works there (issue #1407), so without the fallback a library on such a share could
/// not be created, opened or saved.
#[derive(Debug)]
struct SyncedFile {
    inner: redb::backends::FileBackend,
    /// The same file, for the flush (a flush is of the file, whichever handle asks).
    file: std::fs::File,
}

impl SyncedFile {
    fn new(file: std::fs::File) -> std::result::Result<SyncedFile, redb::DatabaseError> {
        let handle = file.try_clone()?;
        Ok(SyncedFile { inner: redb::backends::FileBackend::new(file)?, file: handle })
    }
}

impl redb::StorageBackend for SyncedFile {
    fn len(&self) -> std::io::Result<u64> {
        self.inner.len()
    }
    fn read(&self, offset: u64, out: &mut [u8]) -> std::io::Result<()> {
        self.inner.read(offset, out)
    }
    fn set_len(&self, len: u64) -> std::io::Result<()> {
        self.inner.set_len(len)
    }
    fn sync_data(&self) -> std::io::Result<()> {
        crate::safe_file::sync_file(&self.file, true)
    }
    fn write(&self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        self.inner.write(offset, data)
    }
    fn close(&self) -> std::io::Result<()> {
        self.inner.close()
    }
    fn try_lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<bool, redb::BackendError> {
        self.inner.try_lock_range(start, end)
    }
    fn try_lock_shared_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<bool, redb::BackendError> {
        self.inner.try_lock_shared_range(start, end)
    }
    fn lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<(), redb::BackendError> {
        self.inner.lock_range(start, end)
    }
    fn lock_shared_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<(), redb::BackendError> {
        self.inner.lock_shared_range(start, end)
    }
    fn unlock_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<(), redb::BackendError> {
        self.inner.unlock_range(start, end)
    }
    fn query_lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<bool, redb::BackendError> {
        self.inner.query_lock_range(start, end)
    }
}

/// The largest store [`CatalogDb::load`] reads into memory first when the computer's memory isn't known (and always on a
/// 32-bit system); a larger one is read in pieces ([`ChunkedFile`]).
const MEMORY_LOAD_MAX: u64 = if cfg!(target_pointer_width = "64") { 4 << 30 } else { 256 << 20 };

/// The least [`load_memory_for`] gives a load, however little memory the computer has.
const MEMORY_LOAD_MIN: u64 = 256 << 20;

/// The largest store a load reads into memory first on this computer ([`load_memory_for`]).
fn load_memory_max() -> u64 {
    load_memory_for(lcc_sysmem::total_memory())
}

/// The largest store a load reads into memory first (and the most a larger one keeps of its pieces), for a computer with
/// `total` bytes of memory: half of it. A library of 386,000 photos has a 5 GB store (issue #2244): on a computer of 16
/// GB or more it is read front to back in one pass, the quickest read there is on a hard disk or a share, where a fixed
/// 4 GiB left it to pieces, part of them read a page at a time. The memory is the load's only, let go when it ends.
/// Unknown memory, or a 32-bit system: [`MEMORY_LOAD_MAX`].
pub(crate) fn load_memory_for(total: Option<u64>) -> u64 {
    match total {
        Some(total) if cfg!(target_pointer_width = "64") => (total / 2).max(MEMORY_LOAD_MIN),
        _ => MEMORY_LOAD_MAX,
    }
}

/// The store file's bytes in memory, as redb's storage for one load.
///
/// redb reads a file one page (4 KiB) at a time, in key order, which is anywhere in the file: on a
/// network share or a hard disk each of those reads is a round trip or a seek, and a library of
/// 300,000 photos took minutes to load (issue #979). The file read front to back in large pieces
/// takes seconds there. Whatever redb writes while it has the copy open (it marks a store as open)
/// stays in the copy and is dropped with it: the file is not touched.
#[derive(Default)]
pub(crate) struct MemFile(RwLock<Vec<u8>>);

impl std::fmt::Debug for MemFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemFile").field("len", &self.bytes().len()).finish()
    }
}

impl MemFile {
    /// [`MemFile::read_reporting`] with nothing told (tests).
    #[cfg(test)]
    pub(crate) fn read(path: &Path, max: u64) -> std::io::Result<MemFile> {
        Self::read_reporting(path, max, &|_, _| ())
    }

    /// Read the file at `path` whole, telling `progress` (bytes read, bytes in all) after each piece. An error when it
    /// is larger than `max` bytes, can't be read or doesn't fit in memory (the caller then reads it from the file).
    fn read_reporting(path: &Path, max: u64, progress: &dyn Fn(u64, u64)) -> std::io::Result<MemFile> {
        use std::io::Read;
        let mut file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        let too_big = || std::io::Error::other(format!("{len} bytes: more than is read into memory"));
        if len > max {
            return Err(too_big());
        }
        let mut buf: Vec<u8> = Vec::new();
        buf.try_reserve_exact(usize::try_from(len).map_err(|_| too_big())?).map_err(std::io::Error::other)?;
        // in pieces of 8 MiB, and never past `max` should the file grow meanwhile
        loop {
            let left = max.saturating_sub(buf.len() as u64);
            if left == 0 || (&mut file).take(left.min(8 << 20)).read_to_end(&mut buf)? == 0 {
                break;
            }
            progress(buf.len() as u64, len);
        }
        Ok(MemFile(RwLock::new(buf)))
    }

    fn bytes(&self) -> std::sync::RwLockReadGuard<'_, Vec<u8>> {
        self.0.read().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn bytes_mut(&self) -> std::sync::RwLockWriteGuard<'_, Vec<u8>> {
        self.0.write().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `offset..offset + len` as a range of a buffer of `total` bytes, if it lies inside it.
    fn range(offset: u64, len: usize, total: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(offset).ok()?;
        let end = start.checked_add(len)?;
        (end <= total).then_some(start..end)
    }
}

impl redb::StorageBackend for MemFile {
    fn len(&self) -> std::io::Result<u64> {
        Ok(self.bytes().len() as u64)
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> std::io::Result<()> {
        let bytes = self.bytes();
        let from = Self::range(offset, out.len(), bytes.len()).and_then(|r| bytes.get(r));
        let from = from.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "read past the end of the store"))?;
        out.copy_from_slice(from);
        Ok(())
    }

    fn set_len(&self, len: u64) -> std::io::Result<()> {
        let mut bytes = self.bytes_mut();
        // (twice what it holds, or of the fixed limit: a copy read on a computer with much memory may be larger than that)
        let most = MEMORY_LOAD_MAX.max(bytes.len() as u64).saturating_mul(2);
        let len = usize::try_from(len).ok().filter(|l| *l as u64 <= most);
        let len = len.ok_or_else(|| std::io::Error::other("the store's copy in memory can't grow that far"))?;
        let more = len.saturating_sub(bytes.len());
        bytes.try_reserve(more).map_err(std::io::Error::other)?;
        bytes.resize(len, 0);
        Ok(())
    }

    fn sync_data(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn write(&self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        let mut bytes = self.bytes_mut();
        let total = bytes.len();
        let to = Self::range(offset, data.len(), total).and_then(|r| bytes.get_mut(r));
        let to = to.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "write past the end of the store"))?;
        to.copy_from_slice(data);
        Ok(())
    }
}

/// The piece [`ChunkedFile`] reads at a time: large enough that a hard disk's seek is a small part of it.
const CHUNK: u64 = 4 << 20;

/// A store too large for [`MemFile`], as redb's storage for one load: read from the file in [`CHUNK`]-sized pieces,
/// each kept once read (up to `budget` bytes in all), instead of the 4 KiB pages redb asks for.
///
/// redb walks a table in key order, and the pages of a large store's tables lie all over its file: asked one page at a
/// time, every page is a seek on a hard disk and a round trip on a network share. A library of 386,000 photos in a
/// 5 GB store on an external hard disk took 38 minutes to open that way (issue #2244). In pieces, each part of the file
/// that the load needs is read once, in one go, while the pieces fit in `budget`: only the parts the load touches are
/// read (not the secondary indexes, nor the free space of a store that has shrunk). A store is read this way only when
/// it is larger than the budget ([`load_memory_for`]: half the computer's memory), so the pieces can run out: from then
/// on a page in a piece not held is read as asked, a page at a time, as before. How much of the load that is depends on
/// how much larger than the budget the store is; the log line at the end of the load says what was read. Writes go to the file (redb marks a store open), and the pieces they touch are
/// let go, so a read never sees old bytes.
pub(crate) struct ChunkedFile<B: redb::StorageBackend> {
    inner: B,
    budget: u64,
    chunk: u64,
    held: std::sync::Mutex<Chunks>,
    /// What was asked of the file: kept apart from the pieces, so it can be read after the load let them go.
    reads: Arc<FileReads>,
}

/// Reads asked of the file and the bytes they read ([`ChunkedFile`]).
#[derive(Debug, Default)]
pub(crate) struct FileReads {
    pub(crate) reads: std::sync::atomic::AtomicU64,
    pub(crate) bytes: std::sync::atomic::AtomicU64,
}

impl FileReads {
    fn note(&self, bytes: u64) {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.bytes.fetch_add(bytes, std::sync::atomic::Ordering::Relaxed);
    }

    /// (reads, bytes)
    pub(crate) fn get(&self) -> (u64, u64) {
        (self.reads.load(std::sync::atomic::Ordering::Relaxed), self.bytes.load(std::sync::atomic::Ordering::Relaxed))
    }
}

#[derive(Debug, Default)]
struct Chunks {
    /// Piece number → its bytes (the last piece of the file is shorter).
    pieces: HashMap<u64, Vec<u8>>,
    /// Bytes held in `pieces`.
    bytes: u64,
    /// The file's length as of the last `set_len` (or the start).
    len: u64,
}

impl<B: redb::StorageBackend> std::fmt::Debug for ChunkedFile<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = self.state();
        f.debug_struct("ChunkedFile").field("len", &st.len).field("held", &st.bytes).field("reads", &self.reads.get()).finish()
    }
}

impl<B: redb::StorageBackend> ChunkedFile<B> {
    pub(crate) fn new(inner: B, budget: u64) -> std::io::Result<ChunkedFile<B>> {
        Self::with_chunk(inner, budget, CHUNK)
    }

    /// With pieces of `chunk` bytes (at least one page).
    pub(crate) fn with_chunk(inner: B, budget: u64, chunk: u64) -> std::io::Result<ChunkedFile<B>> {
        let len = inner.len()?;
        let held = std::sync::Mutex::new(Chunks { len, ..Chunks::default() });
        Ok(ChunkedFile { inner, budget, chunk: chunk.max(4096), held, reads: Arc::default() })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Chunks> {
        self.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What is asked of the file, from now on (also after the store is dropped).
    pub(crate) fn file_reads(&self) -> Arc<FileReads> {
        Arc::clone(&self.reads)
    }

    /// Piece `n` read and kept, if it fits in the budget (and in memory): whether it is held now.
    fn fetch(&self, st: &mut Chunks, n: u64) -> std::io::Result<bool> {
        if st.pieces.contains_key(&n) {
            return Ok(true);
        }
        let Some(start) = n.checked_mul(self.chunk).filter(|s| *s < st.len) else { return Ok(false) };
        let size = self.chunk.min(st.len - start);
        if st.bytes.saturating_add(size) > self.budget {
            return Ok(false);
        }
        let Ok(size_usize) = usize::try_from(size) else { return Ok(false) };
        let mut buf: Vec<u8> = Vec::new();
        if buf.try_reserve_exact(size_usize).is_err() {
            return Ok(false);
        }
        buf.resize(size_usize, 0);
        self.inner.read(start, &mut buf)?;
        self.reads.note(size);
        st.bytes = st.bytes.saturating_add(size);
        st.pieces.insert(n, buf);
        Ok(true)
    }
}

impl<B: redb::StorageBackend> redb::StorageBackend for ChunkedFile<B> {
    fn len(&self) -> std::io::Result<u64> {
        self.inner.len()
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> std::io::Result<()> {
        let mut st = self.state();
        // past the end as last known: the file itself says what is wrong
        if offset.checked_add(out.len() as u64).is_none_or(|end| end > st.len) {
            drop(st);
            self.reads.note(out.len() as u64);
            return self.inner.read(offset, out);
        }
        let mut done = 0usize;
        while done < out.len() {
            let at = offset.saturating_add(done as u64);
            let n = at / self.chunk;
            let within = at - n * self.chunk;
            // (within < chunk, so this fits)
            let take = (out.len() - done).min(usize::try_from(self.chunk - within).unwrap_or(usize::MAX));
            let Some(to) = out.get_mut(done..done + take) else { break };
            let piece = if self.fetch(&mut st, n)? { st.pieces.get(&n) } else { None };
            let from = piece.and_then(|p| usize::try_from(within).ok().and_then(|w| p.get(w..w.checked_add(take)?)));
            match from {
                Some(from) => to.copy_from_slice(from),
                None => {
                    self.inner.read(at, to)?;
                    self.reads.note(take as u64);
                }
            }
            done += take;
        }
        Ok(())
    }

    fn set_len(&self, len: u64) -> std::io::Result<()> {
        let mut st = self.state();
        self.inner.set_len(len)?;
        st.pieces.clear();
        st.bytes = 0;
        st.len = len;
        Ok(())
    }

    fn sync_data(&self) -> std::io::Result<()> {
        self.inner.sync_data()
    }

    fn write(&self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        let mut st = self.state();
        self.inner.write(offset, data)?;
        if data.is_empty() {
            return Ok(());
        }
        let first = offset / self.chunk;
        let last = offset.saturating_add(data.len() as u64 - 1) / self.chunk;
        // (only the pieces held: a write can name a range far larger than what is kept)
        let stale: Vec<u64> = st.pieces.keys().copied().filter(|n| (first..=last).contains(n)).collect();
        for n in stale {
            if let Some(p) = st.pieces.remove(&n) {
                st.bytes = st.bytes.saturating_sub(p.len() as u64);
            }
        }
        st.len = st.len.max(offset.saturating_add(data.len() as u64));
        Ok(())
    }

    fn close(&self) -> std::io::Result<()> {
        self.inner.close()
    }
    fn try_lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<bool, redb::BackendError> {
        self.inner.try_lock_range(start, end)
    }
    fn try_lock_shared_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<bool, redb::BackendError> {
        self.inner.try_lock_shared_range(start, end)
    }
    fn lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<(), redb::BackendError> {
        self.inner.lock_range(start, end)
    }
    fn lock_shared_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<(), redb::BackendError> {
        self.inner.lock_shared_range(start, end)
    }
    fn unlock_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<(), redb::BackendError> {
        self.inner.unlock_range(start, end)
    }
    fn query_lock_range(&self, start: Bound<u64>, end: Bound<u64>) -> std::result::Result<bool, redb::BackendError> {
        self.inner.query_lock_range(start, end)
    }
}

impl CatalogDb {
    /// Create a new, empty store at `path` (replacing nothing: fails if it exists).
    pub fn create(path: &Path) -> Result<CatalogDb> {
        guarded("create", || CatalogDb::create_inner(path))
    }

    fn create_inner(path: &Path) -> Result<CatalogDb> {
        if path.exists() {
            return Err(CatalogError::Invalid(format!("{} exists", path.display())));
        }
        drop(open_database(path, true)?);
        let mut me = CatalogDb::at(path);
        me.write_tables(&Catalog::new(), 0, true)?;
        Ok(me)
    }

    fn at(path: &Path) -> CatalogDb {
        CatalogDb {
            path: path.to_path_buf(),
            generation: 0,
            version: 0,
            known: Arc::default(),
            base: Baseline::default(),
            last: CheckpointStats::default(),
            unreadable: 0,
            misfiled: 0,
            damaged: 0,
            counters_lifted: false,
            head_behind: false,
            stored_seq: 0,
            memory_max: None,
        }
    }

    /// Open an existing store (without loading the catalog: see [`CatalogDb::load`]).
    fn open_inner(path: &Path) -> Result<CatalogDb> {
        let mut me = CatalogDb::at(path);
        (me.stored_seq, me.generation, me.version) = me.check_format()?;
        Ok(me)
    }

    /// The file, opened for one operation.
    fn handle(&self) -> Result<Database> {
        open_database(&self.path, false)
    }

    /// The store opened for a load: its bytes read in one pass and opened from memory ([`MemFile`]) when they fit,
    /// otherwise the file read in large pieces ([`ChunkedFile`]), which also tells what it read. Reports the bytes read
    /// into memory to `report`.
    fn load_handle(&self, report: &crate::progress::Opening) -> Result<(Database, Option<Arc<FileReads>>)> {
        let t = web_time::Instant::now();
        let memory_max = self.memory_max.unwrap_or_else(load_memory_max);
        let opened = MemFile::read_reporting(&self.path, memory_max, &|done, total| report.set(crate::progress::OpenPhase::Reading, done, total))
            .map_err(dberr)
            .and_then(|mem| {
                let bytes = mem.bytes().len();
                let mut b = Database::builder();
                b.set_cache_size(64 << 20);
                b.create_with_backend(mem).map(|db| (db, bytes)).map_err(dberr)
            });
        match opened {
            Ok((db, bytes)) => {
                log::info!("catalog: read {} ({bytes} bytes) in {:.0} ms", self.path.display(), t.elapsed().as_secs_f64() * 1e3);
                Ok((db, None))
            }
            Err(e) => {
                // (whatever the reason, the file is opened as itself next: what is wrong with it is said by that open)
                log::info!(
                    "catalog: reading {} in pieces of {} MiB, up to {} MiB of them kept ({e})",
                    self.path.display(),
                    CHUNK >> 20,
                    memory_max >> 20
                );
                let (db, reads) = open_database_chunked(&self.path, memory_max)?;
                Ok((db, Some(reads)))
            }
        }
    }

    /// Make the largest store a load reads into memory first `max` bytes (tests: a small store is then read in pieces).
    #[cfg(test)]
    pub(crate) fn set_memory_max(&mut self, max: u64) {
        self.memory_max = Some(max);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Check the store is a catalog this version reads; its `seq`, generation and format version
    /// (0 when the store has none).
    fn check_format(&self) -> Result<(u64, u64, u32)> {
        // Read without writing: a writable open makes redb flush (and so change the file's modification time, which the
        // backup media copy again) even when nothing is written to it. The store is opened writable only when it can't be
        // read as it is (it wasn't closed cleanly and needs redb's own repair, or it is damaged: what is wrong with it is
        // then reported by that open).
        let read = match redb::ReadOnlyDatabase::open(&self.path) {
            Ok(db) => db.begin_read().map_err(dberr).and_then(|r| Self::format_of(&r)),
            Err(_) => self.handle().and_then(|db| db.begin_read().map_err(dberr)).and_then(|r| Self::format_of(&r)),
        };
        match read {
            // a store that says it is another app's, or a newer format, may be a damaged one: a flipped bit in the
            // format or version value reads as exactly that
            Err(said @ (CatalogError::Foreign(_) | CatalogError::Newer(_))) => {
                Err(damage_behind(&self.path, said, &std::env::temp_dir(), DAMAGE_CHECK_MAX_BYTES))
            }
            other => other,
        }
    }

    fn format_of(r: &redb::ReadTransaction) -> Result<(u64, u64, u32)> {
        let t = r.open_table(META).map_err(dberr)?;
        let format = t.get("format").map_err(dberr)?.map(|v| v.value().to_vec()).unwrap_or_default();
        if format != FORMAT.as_bytes() {
            return Err(CatalogError::Foreign(format!("{DB_FILE}: format {:?}", String::from_utf8_lossy(&format))));
        }
        let version: u32 =
            t.get("version").map_err(dberr)?.and_then(|v| std::str::from_utf8(v.value()).ok().and_then(|s| s.parse().ok())).unwrap_or(0);
        if version > crate::journal::VERSION {
            return Err(CatalogError::Newer(format!("{DB_FILE} is catalog format v{version}")));
        }
        let seq = t.get("seq").map_err(dberr)?.and_then(|v| std::str::from_utf8(v.value()).ok().and_then(|s| s.parse().ok())).unwrap_or(0);
        let generation =
            t.get("generation").map_err(dberr)?.and_then(|v| std::str::from_utf8(v.value()).ok().and_then(|s| s.parse().ok())).unwrap_or(0);
        Ok((seq, generation, version))
    }

    /// The `seq` of the last op the store holds.
    pub fn seq(&self) -> Result<u64> {
        self.check_format().map(|(seq, ..)| seq)
    }

    /// The catalog format the store says it holds, as of the last open or load: below
    /// [`crate::journal::VERSION`] when an older build wrote it.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Mark the store as holding this build's format (`meta.version`), in one small transaction
    /// that changes nothing else but the generation: its records were written by an older build,
    /// which this one reads as they are. Done on opening an older store, before anything is
    /// appended to the log, so the older build refuses the library from then on.
    fn mark_version_inner(&mut self) -> Result<()> {
        let version = crate::journal::VERSION.to_string();
        if crate::safe_file::injected_fault(version.len() as u64) {
            return Err(CatalogError::Io(format!("{DB_FILE}: write failed (injected fault)")));
        }
        let (_, current, _) = self.check_format()?;
        let generation = current.wrapping_add(1);
        let db = self.handle()?;
        let txn = db.begin_write().map_err(dberr)?;
        // (a store from before format 28 gets its records checksummed in the same transaction: from then on a record
        // without one is damage, see `crate::sealed`)
        if self.version < sealed::SEALED_SINCE {
            seal_unsealed(&txn)?;
        }
        {
            let mut meta = txn.open_table(META).map_err(dberr)?;
            meta.insert("version", version.as_bytes()).map_err(dberr)?;
            meta.insert("generation", generation.to_string().as_bytes()).map_err(dberr)?;
        }
        txn.commit().map_err(dberr)?;
        // a store someone else changed since the load stays "changed": the next checkpoint rewrites it whole
        if current == self.generation {
            self.generation = generation;
        }
        self.version = crate::journal::VERSION;
        Ok(())
    }

    /// Load the whole catalog (and remember it as the checkpoint baseline). Returns it, its `seq`
    /// and how many records could not be read (skipped, logged).
    fn load_inner(&mut self) -> Result<(Catalog, u64, usize)> {
        let (seq, generation, version) = self.check_format()?;
        (self.generation, self.version) = (generation, version);
        // (the check above opened the file itself: a store that was not closed cleanly is repaired there)
        let report = crate::progress::Opening::start(self.path.display().to_string());
        let (db, file_reads) = self.load_handle(&report)?;
        let r = db.begin_read().map_err(dberr)?;
        let mut bad = 0usize;
        // (of `bad`, the records that failed their checksum: see `crate::sealed`)
        let mut damaged = 0usize;
        let strict = version >= sealed::SEALED_SINCE;
        let mut cat = Catalog::new();

        let meta = r.open_table(META).map_err(dberr)?;
        if let Some(h) = meta.get("head").map_err(dberr)? {
            let json = sealed::open_at::<&str>(T_META, &"head", h.value(), strict).map_err(|b| corrupt(format!("head: {b}")))?;
            let head: Head = serde_json::from_slice(json).map_err(|e| corrupt(format!("head: {e}")))?;
            cat.next_photo = head.next_photo;
            cat.next_album = head.next_album;
            cat.next_stack = head.next_stack;
            cat.label_names = head.label_names;
            cat.browsed = head.browsed;
            cat.keyword_list = head.keyword_list;
            cat.folder_records = head.folder_records;
            cat.saved_locations = head.saved_locations;
        }

        // settings first: photos refer to them
        let st = r.open_table(SETTINGS).map_err(dberr)?;
        // (the count a store gives is only a hint: a damaged one can say billions, and reserving that much aborts)
        let mut raw: Vec<(u128, Vec<u8>)> = Vec::with_capacity((st.len().map_err(dberr)? as usize).min(1 << 16));
        for e in st.iter().map_err(dberr)? {
            let (k, v) = e.map_err(dberr)?;
            let h = k.value();
            match sealed::open_at::<u128>(T_SETTINGS, &h, v.value(), strict) {
                Ok(json) => raw.push((h, json.to_vec())),
                Err(b) => {
                    log::warn!("catalog: develop settings {h:032x} left out: {b}");
                    bad += 1;
                    damaged += 1;
                }
            }
        }
        let decoded = par_map(&raw, 256, |(h, json)| (*h, serde_json::from_slice::<DevelopSettings>(json)))?;
        drop(raw);
        let mut settings: HashMap<u128, Arc<DevelopSettings>> = HashMap::with_capacity(decoded.len());
        for (h, s) in decoded {
            match s {
                Ok(s) => {
                    settings.insert(h, Arc::new(s));
                }
                Err(e) => {
                    log::warn!("catalog: unreadable develop settings {h:032x}: {e}");
                    bad += 1;
                }
            }
        }
        *self.known.write().unwrap_or_else(std::sync::PoisonError::into_inner) = settings.keys().copied().collect();
        let resolver: Resolver = Arc::new(settings);

        // photos, in batches decoded in parallel (bounded extra memory)
        let pt = r.open_table(PHOTOS).map_err(dberr)?;
        // (only for the progress shown: a damaged count is never trusted for anything else)
        let photo_count = pt.len().unwrap_or(0);
        let mut seen = 0u64;
        report.set(crate::progress::OpenPhase::Photos, 0, photo_count);
        let mut batch: Vec<(u64, Vec<u8>)> = Vec::new();
        let mut misfiled = 0usize;
        let mut last_photo: Option<u64> = None;
        let flush = |batch: &mut Vec<(u64, Vec<u8>)>, cat: &mut Catalog, bad: &mut usize, misfiled: &mut usize| -> Result<()> {
            let res = resolver.clone();
            let out = par_map(batch, 2048, |(id, json)| (*id, settings_ref::decode_scope(res.clone(), || serde_json::from_slice::<Photo>(json))))?;
            for (id, p) in out {
                match p {
                    Ok(p) if p.id.0 == id => {
                        cat.photos.insert(p.id, Arc::new(p));
                    }
                    Ok(_) => {
                        log::warn!("catalog: photo record {id} holds another id; skipped");
                        *bad += 1;
                        *misfiled += 1;
                    }
                    Err(e) => {
                        log::warn!("catalog: unreadable photo record {id}: {e}");
                        *bad += 1;
                    }
                }
            }
            batch.clear();
            Ok(())
        };
        for e in pt.iter().map_err(dberr)? {
            let (k, v) = e.map_err(dberr)?;
            // (the largest key counts whether or not the record reads: its id is in use)
            let id = k.value();
            last_photo = last_photo.max(Some(id));
            match sealed::open_at::<u64>(T_PHOTOS, &id, v.value(), strict) {
                Ok(json) => batch.push((id, json.to_vec())),
                Err(b) => {
                    log::warn!("catalog: photo record {id} left out: {b}");
                    bad += 1;
                    damaged += 1;
                }
            }
            if batch.len() >= 65_536 {
                flush(&mut batch, &mut cat, &mut bad, &mut misfiled)?;
            }
            seen += 1;
            if seen.is_multiple_of(4096) {
                report.set(crate::progress::OpenPhase::Photos, seen, photo_count.max(seen));
            }
        }
        flush(&mut batch, &mut cat, &mut bad, &mut misfiled)?;
        report.set(crate::progress::OpenPhase::Photos, seen, photo_count.max(seen));
        // (the tables after the photos aren't counted: the window says what is read and keeps moving)
        report.set(crate::progress::OpenPhase::Rest, 0, 0);

        /// Read the records of `t`; `put` gets each one with its key and says whether it is filed under the id it holds
        /// (a record that isn't is left alone in the store and counted, never put over the record of the real key).
        /// Returns the largest key, read or not.
        #[allow(clippy::too_many_arguments)]
        fn each<V: serde::de::DeserializeOwned>(
            t: &impl ReadableTable<u64, &'static [u8]>,
            (table, strict): (&str, bool),
            what: &str,
            bad: &mut usize,
            misfiled: &mut usize,
            damaged: &mut usize,
            mut put: impl FnMut(u64, V) -> bool,
        ) -> Result<Option<u64>> {
            let mut last: Option<u64> = None;
            for e in t.iter().map_err(dberr)? {
                let (k, v) = e.map_err(dberr)?;
                let key = k.value();
                last = last.max(Some(key));
                let json = match sealed::open_at::<u64>(table, &key, v.value(), strict) {
                    Ok(json) => json,
                    Err(b) => {
                        log::warn!("catalog: {what} record {key} left out: {b}");
                        *bad += 1;
                        *damaged += 1;
                        continue;
                    }
                };
                match serde_json::from_slice::<V>(json) {
                    Ok(x) => {
                        if !put(k.value(), x) {
                            log::warn!("catalog: {what} record {} holds another id; skipped", k.value());
                            *bad += 1;
                            *misfiled += 1;
                        }
                    }
                    Err(err) => {
                        log::warn!("catalog: unreadable {what} record {}: {err}", k.value());
                        *bad += 1;
                    }
                }
            }
            Ok(last)
        }
        let last_album = each::<Album>(
            &r.open_table(COLLECTIONS).map_err(dberr)?,
            (T_COLLECTIONS, strict),
            "collection",
            &mut bad,
            &mut misfiled,
            &mut damaged,
            |key, a| {
                let ok = a.id.0 == key;
                if ok {
                    cat.albums.insert(a.id, a);
                }
                ok
            },
        )?;
        let last_stack =
            each::<Stack>(&r.open_table(STACKS).map_err(dberr)?, (T_STACKS, strict), "stack", &mut bad, &mut misfiled, &mut damaged, |key, s| {
                let ok = s.id.0 == key;
                if ok {
                    cat.stacks.insert(s.id, s);
                }
                ok
            })?;
        let pv = r.open_table(PREVIEWS).map_err(dberr)?;
        for e in pv.iter().map_err(dberr)? {
            let (k, v) = e.map_err(dberr)?;
            let Ok(json) = sealed::open_at::<u64>(T_PREVIEWS, &k.value(), v.value(), strict) else {
                bad += 1;
                damaged += 1;
                continue;
            };
            match serde_json::from_slice::<PreviewEntry>(json) {
                Ok(x) => {
                    cat.previews.insert(PhotoId(k.value()), x);
                }
                Err(_) => bad += 1,
            }
        }
        // (a store from before format 18 has no such table)
        match r.open_table(VIGNETTING_CALIBRATION) {
            Ok(t) => {
                for e in t.iter().map_err(dberr)? {
                    let (k, v) = e.map_err(dberr)?;
                    let opened = sealed::open_at::<&str>(T_VIGNETTING, &k.value(), v.value(), strict);
                    if opened.is_err() {
                        damaged += 1;
                    }
                    let row = opened
                        .ok()
                        .and_then(|json| serde_json::from_slice::<serde_json::Value>(json).ok())
                        .and_then(|j| crate::vignetting_maps::read_row(k.value(), &j));
                    match row {
                        Some((id, rec)) => {
                            cat.vignetting_maps.insert(id, Arc::new(rec));
                        }
                        None => {
                            log::warn!("catalog: vignetting map {} is damaged and was left out", k.value().get(..8).unwrap_or(k.value()));
                            bad += 1;
                        }
                    }
                }
            }
            Err(redb::TableError::TableDoesNotExist(_)) => {}
            Err(e) => return Err(dberr(e)),
        }
        let rt = r.open_table(REMOTE).map_err(dberr)?;
        let mut links = Vec::new();
        for e in rt.iter().map_err(dberr)? {
            let (k, v) = e.map_err(dberr)?;
            let Ok(json) = sealed::open_at::<(u64, &str, &str)>(T_REMOTE, &k.value(), v.value(), strict) else {
                bad += 1;
                damaged += 1;
                continue;
            };
            match serde_json::from_slice::<RemoteIdentity>(json) {
                Ok(x) => links.push(x),
                Err(_) => bad += 1,
            }
        }
        cat.remote = links.into_iter().collect();
        // No id counter lies at or below a key in the store: the next id issued must not be that of a record, one the load
        // couldn't read included (the next save would write over it). The head record is the counters' own place, and a
        // stale one is the damage this protects against.
        let as_stored = (cat.next_photo, cat.next_album, cat.next_stack);
        cat.next_photo = cat.next_photo.max(cat.photos.keys().next_back().map_or(1, |k| k.0.saturating_add(1)));
        let before = (cat.next_photo, cat.next_album, cat.next_stack);
        let past = |last: Option<u64>| last.map_or(0, |k| k.saturating_add(1));
        cat.next_photo = cat.next_photo.max(past(last_photo));
        cat.next_album = cat.next_album.max(past(last_album));
        cat.next_stack = cat.next_stack.max(past(last_stack));
        self.counters_lifted = (cat.next_photo, cat.next_album, cat.next_stack) != before;
        // (the baseline's head is the lifted one: what is on disk is what the head record said)
        self.head_behind = (cat.next_photo, cat.next_album, cat.next_stack) != as_stored;
        self.unreadable = bad;
        self.misfiled = misfiled;
        self.damaged = damaged;
        self.stored_seq = seq;
        self.base = Baseline {
            photos: cat.photos.iter().map(|(k, v)| (*k, v.clone())).collect(),
            albums: cat.albums.clone(),
            stacks: cat.stacks.clone(),
            previews: cat.previews.clone(),
            remote: cat.remote.clone(),
            vignetting_maps: cat.vignetting_maps.clone(),
            head: Head::of(&cat),
        };
        if let Some(reads) = file_reads {
            let (n, bytes) = reads.get();
            log::info!("catalog: read {} MiB of {} in {n} reads", bytes >> 20, self.path.display());
        }
        Ok((cat, seq, bad))
    }

    /// Write everything that changed since the last checkpoint (or load) in one transaction,
    /// as the state after op `seq`.
    fn checkpoint_inner(&mut self, cat: &Catalog, seq: u64) -> Result<CheckpointStats> {
        self.write_tables(cat, seq, false)
    }

    /// Encode photos with settings references; returns the records and the new settings.
    fn encode(&self, photos: &[&Arc<Photo>]) -> Result<(Vec<(u64, Vec<u8>)>, HashMap<u128, Vec<u8>>)> {
        let known = self.known.clone();
        let is_known: Arc<dyn Fn(u128) -> bool + Send + Sync> = Arc::new(move |h| known.read().map(|k| k.contains(&h)).unwrap_or(false));
        // each worker encodes a chunk in its own scope
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16);
        let chunk = photos.len().div_ceil(threads).max(1024);
        let chunks: Vec<&[&Arc<Photo>]> = photos.chunks(chunk).collect();
        let parts = par_map(&chunks, 2, |c| {
            settings_ref::encode_scope(is_known.clone(), || {
                c.iter()
                    .map(|p| {
                        // a NaN or infinity is written as `null`, which the next load can't read: the photo
                        // would be skipped (and with it its edits), so the checkpoint is refused instead. (In
                        // this scope develop settings are references: each distinct one is checked once, as it
                        // is first written, by `settings_ref`.)
                        if let Some(field) = crate::finite::non_finite_field(p.as_ref()) {
                            return Err(CatalogError::Invalid(format!(
                                "photo {} holds a value that can't be saved (`{field}` is not a finite number); nothing was written",
                                p.id.0
                            )));
                        }
                        sealed::seal_json(T_PHOTOS, &p.id.0.to_le_bytes(), p.as_ref())
                            .map(|j| (p.id.0, j))
                            .map_err(|e| CatalogError::Io(format!("encode photo: {e}")))
                    })
                    .collect::<Result<Vec<_>>>()
            })
        })?;
        let mut records = Vec::with_capacity(photos.len());
        let mut settings = HashMap::new();
        for (recs, new) in parts {
            records.extend(recs?);
            settings.extend(new);
        }
        Ok((records, settings))
    }

    /// Whether `cat` is what the store holds as of the last load or checkpoint, as far as a checkpoint writes it: every
    /// photo is the very `Arc` that was read or written (or serialises as the same record), and the collections, stacks,
    /// previews, remote links, flat-field maps and the head record are equal.
    fn matches_baseline(&self, cat: &Catalog) -> bool {
        cat.photos.len() == self.base.photos.len()
            && cat.photos.iter().all(|(id, p)| self.base.photos.get(id).is_some_and(|b| photo_same(b, p)))
            && self.base.albums == cat.albums
            && self.base.stacks == cat.stacks
            && self.base.previews == cat.previews
            && self.base.remote == cat.remote
            && self.base.vignetting_maps.len() == cat.vignetting_maps.len()
            && cat.vignetting_maps.iter().all(|(id, r)| self.base.vignetting_maps.get(id).is_some_and(|b| Arc::ptr_eq(b, r) || **b == **r))
            && self.base.head == Head::of(cat)
    }

    /// Whether the store file is still the one this session read or last wrote: its generation is the one held. A store that
    /// something else replaced or changed (a restore, a sync tool) is not what the baseline describes.
    pub(crate) fn is_as_left(&self) -> bool {
        self.check_format().is_ok_and(|(_, generation, _)| generation == self.generation)
    }

    /// Whether `live` holds no change that the records of `log` (as appended after the store's `seq`) do not carry: the
    /// store's baseline with those records applied is `live`, as far as a checkpoint writes it. This is what lets a close
    /// leave the store alone and rely on the log: every change since the last checkpoint is in the log, the id counters
    /// included (an id handed out and never used is a change the log does not hold, so it is not skipped). `false` when
    /// the log can't be followed (a record out of order, one that doesn't apply, one that stops short of `last_seq`).
    pub(crate) fn log_carries_every_change(&self, log: &[u8], last_seq: u64, live: &Catalog) -> bool {
        let mut shadow = Catalog::new();
        shadow.photos = self.base.photos.iter().map(|(k, v)| (*k, v.clone())).collect();
        shadow.albums = self.base.albums.clone();
        shadow.stacks = self.base.stacks.clone();
        shadow.previews = self.base.previews.clone();
        shadow.remote = self.base.remote.clone();
        shadow.vignetting_maps = self.base.vignetting_maps.clone();
        let h = self.base.head.clone();
        (shadow.next_photo, shadow.next_album, shadow.next_stack) = (h.next_photo, h.next_album, h.next_stack);
        shadow.label_names = h.label_names;
        shadow.browsed = h.browsed;
        shadow.keyword_list = h.keyword_list;
        shadow.folder_records = h.folder_records;
        shadow.saved_locations = h.saved_locations;
        let mut next = self.stored_seq.saturating_add(1);
        for line in log.split(|b| *b == b'\n') {
            let Ok(line) = std::str::from_utf8(line) else { return false };
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() {
                continue;
            }
            let Some((seq, op)) = crate::journal::decode_record(line) else { return false };
            if seq < next {
                // (already in the store: a crash between a checkpoint and the log's reset)
                continue;
            }
            if seq != next || shadow.apply(op).is_err() {
                return false;
            }
            next = next.saturating_add(1);
        }
        if next.saturating_sub(1) != last_seq {
            return false;
        }
        shadow.photos.len() == live.photos.len()
            && shadow.photos.iter().all(|(id, p)| live.photos.get(id).is_some_and(|q| photo_same(p, q)))
            && shadow.albums == live.albums
            && shadow.stacks == live.stacks
            && shadow.previews == live.previews
            && shadow.remote == live.remote
            && shadow.vignetting_maps.len() == live.vignetting_maps.len()
            && live.vignetting_maps.iter().all(|(id, r)| shadow.vignetting_maps.get(id).is_some_and(|b| Arc::ptr_eq(b, r) || **b == **r))
            && Head::of(&shadow) == Head::of(live)
    }

    fn write_tables(&mut self, cat: &Catalog, seq: u64, mut full: bool) -> Result<CheckpointStats> {
        let t0 = web_time::Instant::now();
        let mut stats = CheckpointStats::default();
        let (current, stored_version) = match self.check_format() {
            Ok((_, g, v)) => (g, v),
            Err(e) if !full => return Err(e),
            Err(_) => (0, crate::journal::VERSION),
        };
        if !full && current != self.generation {
            // written by someone else since we read it: our baseline says nothing about it. Rewritten whole from
            // memory, which deletes whatever the load left out: refused while that is anything (the changes stay in
            // the log; opening the library again loads the store as it is now)
            if self.unreadable > 0 {
                return Err(CatalogError::Corrupt(format!(
                    "{} was changed by another program since it was loaded, and saving would rewrite it whole, deleting {}; \
                     nothing was written and the changes are kept in the log. Close the library and open it again",
                    self.path.display(),
                    self.unreadable_records()
                )));
            }
            log::warn!("catalog: {} changed since it was loaded; rewriting it whole", self.path.display());
            full = true;
        }
        // Nothing changed since the store was read or last written, and it already holds this `seq`: there is nothing to
        // write. (A commit would still rewrite `meta.seq` and `meta.generation` and so change the file, which every backup
        // of it copies again; this is what makes a close with no edit, a backup or an integrity test of an unchanged catalog
        // leave the file alone.)
        if !full && seq == self.stored_seq && self.matches_baseline(cat) {
            stats.bytes = std::fs::metadata(&self.path).map_or(0, |m| m.len());
            self.last = stats;
            return Ok(stats);
        }
        if full {
            self.base = Baseline::default();
            if let Ok(mut k) = self.known.write() {
                k.clear();
            }
        }
        // photos that changed (new Arc) or are new, and the ones gone
        let changed: Vec<&Arc<Photo>> = if full {
            cat.photos.values().collect()
        } else {
            cat.photos.iter().filter(|(id, p)| self.base.photos.get(id).is_none_or(|b| !Arc::ptr_eq(b, p))).map(|(_, p)| p).collect()
        };
        let removed: Vec<Arc<Photo>> =
            if full { Vec::new() } else { self.base.photos.iter().filter(|(id, _)| !cat.photos.contains_key(id)).map(|(_, p)| p.clone()).collect() };
        let (records, new_settings) = self.encode(&changed)?;
        stats.encode_ms = t0.elapsed().as_secs_f64() * 1e3;
        let t1 = web_time::Instant::now();

        let db = self.handle()?;
        let txn = db.begin_write().map_err(dberr)?;
        if full {
            // start from empty tables (a rewrite of a store someone else changed)
            for t in [PHOTOS, COLLECTIONS, STACKS, PREVIEWS] {
                txn.delete_table(t).map_err(dberr)?;
            }
            txn.delete_table(SETTINGS).map_err(dberr)?;
            txn.delete_table(VIGNETTING_CALIBRATION).map_err(dberr)?;
            txn.delete_table(REMOTE).map_err(dberr)?;
            txn.delete_table(REMOTE_BY_REMOTE).map_err(dberr)?;
            for t in STR_INDEXES {
                txn.delete_multimap_table(t).map_err(dberr)?;
            }
        }
        // (this write sets the store's version to this build's: records an older build left as they were get their
        // checksums now, or the next load would take them for damaged ones)
        if !full && stored_version < sealed::SEALED_SINCE {
            seal_unsealed(&txn)?;
        }
        let generation = current.wrapping_add(1);
        {
            let mut meta = txn.open_table(META).map_err(dberr)?;
            meta.insert("format", FORMAT.as_bytes()).map_err(dberr)?;
            meta.insert("version", crate::journal::VERSION.to_string().as_bytes()).map_err(dberr)?;
            meta.insert("seq", seq.to_string().as_bytes()).map_err(dberr)?;
            meta.insert("generation", generation.to_string().as_bytes()).map_err(dberr)?;
            let head = Head::of(cat);
            // (a stale head is written by the first checkpoint that happens anyway; one that would write nothing is
            // not made for it, so opening and closing a library still touch no file)
            if full || head != self.base.head || self.head_behind {
                // (a head record the load can't read refuses the whole library)
                if let Some(field) = crate::finite::non_finite_field(&head) {
                    return Err(CatalogError::Invalid(format!(
                        "the catalog holds a value that can't be saved (`{field}` is not a finite number); nothing was written"
                    )));
                }
                let j = sealed::seal_json(T_META, b"head", &head).map_err(|e| CatalogError::Io(e.to_string()))?;
                meta.insert("head", j.as_slice()).map_err(dberr)?;
            }

            let mut st = txn.open_table(SETTINGS).map_err(dberr)?;
            for (h, json) in &new_settings {
                st.insert(*h, sealed::seal_at::<u128>(T_SETTINGS, h, json).as_slice()).map_err(dberr)?;
            }
            stats.settings_written = new_settings.len();

            let mut pt = txn.open_table(PHOTOS).map_err(dberr)?;
            let mut tables = Vec::with_capacity(4);
            for def in STR_INDEXES {
                tables.push(txn.open_multimap_table(def).map_err(dberr)?);
            }
            let unindex = |p: &Photo, tables: &mut Vec<redb::MultimapTable<&str, u64>>| -> Result<()> {
                for (def, k) in str_keys(p) {
                    if let Some(t) = tables.get_mut(def) {
                        t.remove(k.as_str(), p.id.0).map_err(dberr)?;
                    }
                }
                Ok(())
            };
            for p in &removed {
                pt.remove(p.id.0).map_err(dberr)?;
                unindex(p, &mut tables)?;
            }
            for p in &changed {
                if let Some(old) = self.base.photos.get(&p.id).cloned() {
                    unindex(&old, &mut tables)?;
                }
            }
            let report = crate::progress::active();
            let total = records.len() as u64;
            for (i, ((id, json), p)) in records.iter().zip(&changed).enumerate() {
                if report && i % 4096 == 0 {
                    crate::progress::phase(crate::progress::MigrationPhase::Writing, i as u64, total);
                }
                pt.insert(*id, json.as_slice()).map_err(dberr)?;
                for (def, k) in str_keys(p) {
                    if let Some(t) = tables.get_mut(def) {
                        t.insert(k.as_str(), p.id.0).map_err(dberr)?;
                    }
                }
            }
            stats.photos_written = records.len();
            stats.photos_removed = removed.len();

            sync_map(&mut txn.open_table(COLLECTIONS).map_err(dberr)?, T_COLLECTIONS, &self.base.albums, &cat.albums, |k| k.0, full)?;
            sync_map(&mut txn.open_table(STACKS).map_err(dberr)?, T_STACKS, &self.base.stacks, &cat.stacks, |k| k.0, full)?;
            sync_map(&mut txn.open_table(PREVIEWS).map_err(dberr)?, T_PREVIEWS, &self.base.previews, &cat.previews, |k| k.0, full)?;
            // vignetting maps: added or changed (withdrawn, in use again), never removed (the table only grows)
            let mut ff = txn.open_table(VIGNETTING_CALIBRATION).map_err(dberr)?;
            for (id, rec) in &cat.vignetting_maps {
                if full || !self.base.vignetting_maps.get(id).is_some_and(|b| Arc::ptr_eq(b, rec)) {
                    let j = sealed::seal_json(T_VIGNETTING, id.as_str().as_bytes(), rec.as_ref()).map_err(|e| CatalogError::Io(e.to_string()))?;
                    ff.insert(id.as_str(), j.as_slice()).map_err(dberr)?;
                }
            }
            drop(ff);

            let mut rt = txn.open_table(REMOTE).map_err(dberr)?;
            let mut rr = txn.open_table(REMOTE_BY_REMOTE).map_err(dberr)?;
            if full || self.base.remote != cat.remote {
                for old in self.base.remote.iter() {
                    if cat.remote.get(&old.key()) != Some(old) {
                        rt.remove((old.photo_id.0, old.service.as_str(), old.account_id.as_str())).map_err(dberr)?;
                        rr.remove((old.service.as_str(), old.account_id.as_str(), old.remote_id.as_str())).map_err(dberr)?;
                    }
                }
                for new in cat.remote.iter() {
                    if full || self.base.remote.get(&new.key()) != Some(new) {
                        let key = (new.photo_id.0, new.service.as_str(), new.account_id.as_str());
                        let j = sealed::seal_json(T_REMOTE, <(u64, &str, &str) as redb::Value>::as_bytes(&key).as_ref(), new)
                            .map_err(|e| CatalogError::Io(e.to_string()))?;
                        rt.insert(key, j.as_slice()).map_err(dberr)?;
                        rr.insert((new.service.as_str(), new.account_id.as_str(), new.remote_id.as_str()), new.photo_id.0).map_err(dberr)?;
                    }
                }
            }
        }
        txn.commit().map_err(dberr)?;
        drop(db);
        self.generation = generation;
        self.version = crate::journal::VERSION;
        self.stored_seq = seq;
        self.head_behind = false;
        stats.bytes = std::fs::metadata(&self.path).map_or(0, |m| m.len());
        stats.commit_ms = t1.elapsed().as_secs_f64() * 1e3;

        // the store now holds `cat`
        if let Ok(mut k) = self.known.write() {
            k.extend(new_settings.keys().copied());
        }
        for p in &removed {
            self.base.photos.remove(&p.id);
        }
        for p in &changed {
            self.base.photos.insert(p.id, (*p).clone());
        }
        self.base.albums.clone_from(&cat.albums);
        self.base.stacks.clone_from(&cat.stacks);
        self.base.previews.clone_from(&cat.previews);
        self.base.remote.clone_from(&cat.remote);
        self.base.vignetting_maps.clone_from(&cat.vignetting_maps);
        self.base.head = Head::of(cat);
        self.last = stats;
        Ok(stats)
    }

    /// Replace the whole content with `cat` (a fresh file next to this one, renamed over it): the
    /// optimise step, which also drops develop settings nothing refers to any more and rebuilds
    /// every index. On an error the old file is left as it was. Refused while the store holds
    /// records the load could not decode ([`CatalogDb::unreadable`]): `cat` doesn't have them, so
    /// the rewrite would delete them for good.
    pub fn rewrite(&mut self, cat: &Catalog, seq: u64) -> Result<()> {
        if self.unreadable > 0 {
            return Err(CatalogError::Corrupt(format!(
                "{} holds {}, and optimising rewrites it from what was read, which would delete them; nothing was changed. \
                 Open the library in the version of the app that last worked with it, or restore it from a backup",
                self.path.display(),
                self.unreadable_records()
            )));
        }
        let tmp = self.path.with_extension("redb.rewrite");
        let _ = std::fs::remove_file(&tmp);
        let written = CatalogDb::create(&tmp).and_then(|mut fresh| guarded("rewrite", || fresh.write_tables(cat, seq, true)).map(|_| fresh));
        let fresh = match written.and_then(|f| {
            std::fs::rename(&tmp, &self.path).map(|()| f).map_err(|e| CatalogError::Io(format!("replace {}: {e}", self.path.display())))
        }) {
            Ok(f) => f,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
        };
        let CatalogDb { generation, version, known, base, last, .. } = fresh;
        (self.generation, self.version, self.known, self.base, self.last) = (generation, version, known, base, last);
        // (the new file's head is `cat`'s)
        self.head_behind = false;
        Ok(())
    }

    /// redb's own consistency check (checksums of every page). `Ok(true)`: intact.
    fn check_integrity_inner(&mut self) -> Result<bool> {
        self.handle()?.check_integrity().map_err(dberr)
    }

    /// Give free pages back to the file system.
    fn compact_inner(&mut self) -> Result<bool> {
        self.handle()?.compact().map_err(dberr)
    }

    // ---- lazy reads straight from the file

    /// Number of photos stored.
    fn photo_count_inner(&self) -> Result<u64> {
        let db = self.handle()?;
        let r = db.begin_read().map_err(dberr)?;
        r.open_table(PHOTOS).map_err(dberr)?.len().map_err(dberr)
    }

    /// One photo, read from the file (its develop settings resolved).
    fn read_photo_inner(&self, id: PhotoId) -> Result<Option<Photo>> {
        let db = self.handle()?;
        let r = db.begin_read().map_err(dberr)?;
        let strict = self.version >= sealed::SEALED_SINCE;
        let Some(v) = r.open_table(PHOTOS).map_err(dberr)?.get(id.0).map_err(dberr)? else { return Ok(None) };
        let json = sealed::open_at::<u64>(T_PHOTOS, &id.0, v.value(), strict).map_err(|b| corrupt(format!("photo {}: {b}", id.0)))?;
        let value: serde_json::Value = serde_json::from_slice(json).map_err(|e| corrupt(format!("photo {}: {e}", id.0)))?;
        // the settings it refers to
        let mut refs = Vec::new();
        let mut take = |v: Option<&serde_json::Value>| {
            if let Some(s) = v.and_then(|v| v.as_str()).and_then(|s| u128::from_str_radix(s, 16).ok()) {
                refs.push(s);
            }
        };
        take(value.get("develop"));
        take(value.get("import_look"));
        for key in ["history", "versions"] {
            for step in value.get(key).and_then(|v| v.as_array()).into_iter().flatten() {
                take(step.get("settings"));
            }
        }
        let st = r.open_table(SETTINGS).map_err(dberr)?;
        let mut map = HashMap::new();
        for h in refs {
            if let Some(j) = st.get(h).map_err(dberr)? {
                let json = sealed::open_at::<u128>(T_SETTINGS, &h, j.value(), strict).map_err(|b| corrupt(format!("settings {h:032x}: {b}")))?;
                let s: DevelopSettings = serde_json::from_slice(json).map_err(|e| corrupt(format!("settings {h:032x}: {e}")))?;
                map.insert(h, Arc::new(s));
            }
        }
        let p = settings_ref::decode_scope(Arc::new(map), || serde_json::from_value::<Photo>(value))
            .map_err(|e| corrupt(format!("photo {}: {e}", id.0)))?;
        Ok(Some(p))
    }

    /// Photo ids in id order after `after` (`None`: from the start), at most `limit`: pages for a
    /// grid that loads photos as they scroll into view.
    fn page_ids_inner(&self, after: Option<PhotoId>, limit: usize) -> Result<Vec<PhotoId>> {
        let db = self.handle()?;
        let r = db.begin_read().map_err(dberr)?;
        let t = r.open_table(PHOTOS).map_err(dberr)?;
        let start = after.map_or(0, |a| a.0.saturating_add(1));
        let mut out = Vec::with_capacity(limit.min(1 << 16));
        for e in t.range(start..).map_err(dberr)?.take(limit) {
            out.push(PhotoId(e.map_err(dberr)?.0.value()));
        }
        Ok(out)
    }

    /// Photos by a secondary index, in id order.
    fn ids_where_inner(&self, index: Index<'_>) -> Result<Vec<PhotoId>> {
        let db = self.handle()?;
        let r = db.begin_read().map_err(dberr)?;
        let mut out = Vec::new();
        let mut collect = |vals: redb::MultimapValue<'static, u64>| -> Result<()> {
            for v in vals {
                out.push(PhotoId(v.map_err(dberr)?.value()));
            }
            Ok(())
        };
        match index {
            Index::Folder(f) => collect(r.open_multimap_table(FOLDERS).map_err(dberr)?.get(f).map_err(dberr)?)?,
            Index::Keyword(k) => collect(r.open_multimap_table(KEYWORDS).map_err(dberr)?.get(k.to_lowercase().as_str()).map_err(dberr)?)?,
            Index::Camera(c) => collect(r.open_multimap_table(IDX_CAMERA).map_err(dberr)?.get(c.to_lowercase().as_str()).map_err(dberr)?)?,
            Index::Captured(prefix) => {
                let t = r.open_multimap_table(IDX_DAY).map_err(dberr)?;
                for e in t.range(prefix..).map_err(dberr)? {
                    let (k, vals) = e.map_err(dberr)?;
                    if !k.value().starts_with(prefix) {
                        break;
                    }
                    collect(vals)?;
                }
            }
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    /// The photo linked to a remote asset, read from the file.
    fn photo_of_remote_inner(&self, service: &str, account_id: &str, remote_id: &str) -> Result<Option<PhotoId>> {
        let db = self.handle()?;
        let r = db.begin_read().map_err(dberr)?;
        let t = r.open_table(REMOTE_BY_REMOTE).map_err(dberr)?;
        Ok(t.get((service, account_id, remote_id)).map_err(dberr)?.map(|v| PhotoId(v.value())))
    }

    /// A photo's remote links, read from the file.
    fn remote_of_photo_inner(&self, id: PhotoId) -> Result<Vec<RemoteIdentity>> {
        let db = self.handle()?;
        let r = db.begin_read().map_err(dberr)?;
        let t = r.open_table(REMOTE).map_err(dberr)?;
        let strict = self.version >= sealed::SEALED_SINCE;
        let mut out = Vec::new();
        for e in t.range((id.0, "", "")..).map_err(dberr)? {
            let (k, v) = e.map_err(dberr)?;
            if k.value().0 != id.0 {
                break;
            }
            let json =
                sealed::open_at::<(u64, &str, &str)>(T_REMOTE, &k.value(), v.value(), strict).map_err(|b| corrupt(format!("remote link: {b}")))?;
            out.push(serde_json::from_slice(json).map_err(|e| corrupt(format!("remote link: {e}")))?);
        }
        Ok(out)
    }
}

/// What a store that claims to be another app's, or a newer format, really is. redb checks page checksums only on a
/// writable handle, which rewrites the file (even a healthy one), and opening must leave the store as it is: so the check
/// runs on a private copy in `tmp`, removed again. A copy that fails its checksums makes the store damaged (restore it
/// from a backup), whatever it says about itself; a copy that passes, or that can't be made or checked (no room, too
/// large, an I/O error), leaves what the store said.
pub(crate) fn damage_behind(path: &Path, said: CatalogError, tmp: &Path, max_bytes: u64) -> CatalogError {
    match copy_fails_checksums(path, tmp, max_bytes) {
        Some(true) => CatalogError::Corrupt(format!(
            "{DB_FILE}: its pages fail their checksums, so what it says about itself can't be trusted (restore it from a backup)"
        )),
        Some(false) | None => said,
    }
}

/// Whether a private copy of the store at `path` fails redb's checksum check; `None` when that couldn't be found out.
fn copy_fails_checksums(path: &Path, tmp: &Path, max_bytes: u64) -> Option<bool> {
    /// The copy, removed on drop.
    struct Copy(PathBuf);
    impl Drop for Copy {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    if std::fs::metadata(path).ok()?.len() > max_bytes {
        return None;
    }
    let copy = Copy(tmp.join(format!("catalog-check-{}-{}.redb", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))));
    std::fs::copy(path, &copy.0).ok()?;
    let checked = guarded("integrity check of a copy", || {
        let mut db = open_database(&copy.0, false)?;
        let intact = db.check_integrity().map_err(dberr)?;
        // (the handle is closed before the copy goes)
        drop(db);
        Ok(intact)
    });
    match checked {
        Ok(intact) => Some(!intact),
        Err(CatalogError::Corrupt(_)) => Some(true),
        Err(_) => None,
    }
}

/// redb panics on some damaged files (an index out of range while reading its allocator state,
/// for one): every call into it goes through here, so a damaged catalog is an error the user can
/// act on (restore a backup), never a crash.
fn guarded<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err(CatalogError::Corrupt(format!("{DB_FILE}: {what} failed: the store is damaged (restore it from a backup)"))))
}

/// The public face of [`CatalogDb`]: each call guarded (see [`guarded`]).
impl CatalogDb {
    /// Open an existing store (without loading the catalog: see [`CatalogDb::load`]).
    pub fn open(path: &Path) -> Result<CatalogDb> {
        guarded("open", || CatalogDb::open_inner(path))
    }
    /// Load the whole catalog (and remember it as the checkpoint baseline). Returns it, its `seq`
    /// and how many records could not be read (skipped, logged).
    pub fn load(&mut self) -> Result<(Catalog, u64, usize)> {
        guarded("load", || self.load_inner())
    }
    /// Mark the store as holding this build's format (see [`CatalogDb::version`]).
    pub fn mark_version(&mut self) -> Result<()> {
        guarded("mark version", || self.mark_version_inner())
    }
    /// Write everything that changed since the last checkpoint (or load) in one transaction,
    /// as the state after op `seq`.
    pub fn checkpoint(&mut self, cat: &Catalog, seq: u64) -> Result<CheckpointStats> {
        guarded("checkpoint", || self.checkpoint_inner(cat, seq))
    }
    /// redb's own consistency check (checksums of every page). `Ok(true)`: intact.
    pub fn check_integrity(&mut self) -> Result<bool> {
        guarded("integrity check", || self.check_integrity_inner())
    }
    /// Give free pages back to the file system.
    pub fn compact(&mut self) -> Result<bool> {
        guarded("compact", || self.compact_inner())
    }
    /// Number of photos stored.
    pub fn photo_count(&self) -> Result<u64> {
        guarded("count", || self.photo_count_inner())
    }
    /// One photo, read from the file (its develop settings resolved).
    pub fn read_photo(&self, id: PhotoId) -> Result<Option<Photo>> {
        guarded("read", || self.read_photo_inner(id))
    }
    /// Photo ids in id order after `after` (`None`: from the start), at most `limit`: pages for a
    /// grid that loads photos as they scroll into view.
    pub fn page_ids(&self, after: Option<PhotoId>, limit: usize) -> Result<Vec<PhotoId>> {
        guarded("page", || self.page_ids_inner(after, limit))
    }
    /// Photos by a secondary index, in id order.
    pub fn ids_where(&self, index: Index<'_>) -> Result<Vec<PhotoId>> {
        guarded("index lookup", || self.ids_where_inner(index))
    }
    /// The photo linked to a remote asset, read from the file.
    pub fn photo_of_remote(&self, service: &str, account_id: &str, remote_id: &str) -> Result<Option<PhotoId>> {
        guarded("remote lookup", || self.photo_of_remote_inner(service, account_id, remote_id))
    }
    /// A photo's remote links, read from the file.
    pub fn remote_of_photo(&self, id: PhotoId) -> Result<Vec<RemoteIdentity>> {
        guarded("remote lookup", || self.remote_of_photo_inner(id))
    }
    /// What the last checkpoint wrote.
    pub fn last_checkpoint(&self) -> CheckpointStats {
        self.last
    }
    /// Records the last load could not decode: left out of the catalog it returned, kept as they
    /// are in the store (a checkpoint writes only what changed), and the reason nothing rewrites
    /// the store whole from memory ([`CatalogDb::rewrite`], the rewrite after another writer).
    pub fn unreadable(&self) -> usize {
        self.unreadable
    }

    /// Of [`CatalogDb::unreadable`], the records filed under a key other than their own id (left in the store).
    pub fn misfiled(&self) -> usize {
        self.misfiled
    }

    /// Of [`CatalogDb::unreadable`], the records that failed their checksum: damaged on disk ([`crate::sealed`]).
    pub fn damaged(&self) -> usize {
        self.damaged
    }

    /// Whether the last load moved an id counter past the keys in the store (the head record was behind them).
    pub fn counters_lifted(&self) -> bool {
        self.counters_lifted
    }
    /// "N records … could not be read", for the refusals.
    fn unreadable_records(&self) -> String {
        let n = self.unreadable;
        format!("{n} record{} that could not be read when the library was opened", if n == 1 { "" } else { "s" })
    }
}

/// Seal every record of the store that an older build wrote as plain JSON ([`crate::sealed`]), in `txn`: done in the
/// transaction that moves the store to format 28 or later. Records are rewritten as they are (an undecodable one too: it
/// stays in the store, now with a checksum of what it holds). Returns how many were sealed.
fn seal_unsealed(txn: &redb::WriteTransaction) -> Result<usize> {
    let mut n = seal_table(txn, PHOTOS, T_PHOTOS)?;
    n += seal_table(txn, SETTINGS, T_SETTINGS)?;
    n += seal_table(txn, COLLECTIONS, T_COLLECTIONS)?;
    n += seal_table(txn, STACKS, T_STACKS)?;
    n += seal_table(txn, PREVIEWS, T_PREVIEWS)?;
    n += seal_table(txn, VIGNETTING_CALIBRATION, T_VIGNETTING)?;
    n += seal_table(txn, REMOTE, T_REMOTE)?;
    let mut meta = txn.open_table(META).map_err(dberr)?;
    let head = meta.get("head").map_err(dberr)?.map(|v| v.value().to_vec());
    if let Some(head) = head.filter(|h| !sealed::is_sealed(h)) {
        meta.insert("head", sealed::seal(T_META, b"head", &head).as_slice()).map_err(dberr)?;
        n += 1;
    }
    log::info!("catalog: checksummed {n} records");
    Ok(n)
}

/// [`seal_unsealed`] for one table, in passes of about 32 MiB (so a large store isn't held in memory twice).
fn seal_table<K: redb::Key + 'static>(txn: &redb::WriteTransaction, def: TableDefinition<K, &'static [u8]>, name: &str) -> Result<usize> {
    const PASS_BYTES: usize = 32 << 20;
    let mut t = txn.open_table(def).map_err(dberr)?;
    let report = crate::progress::active();
    let total = if report { t.len().map_err(dberr)? } else { 0 };
    let (mut sealed_n, mut seen) = (0usize, 0u64);
    let mut after: Option<Vec<u8>> = None;
    loop {
        let mut pass: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
        let (mut bytes, mut more) = (0usize, false);
        {
            let range = match &after {
                None => t.range::<K::SelfType<'_>>(..),
                Some(k) => t.range::<K::SelfType<'_>>((Bound::Excluded(K::from_bytes(k)), Bound::Unbounded)),
            }
            .map_err(dberr)?;
            for e in range {
                let (k, v) = e.map_err(dberr)?;
                let key = K::as_bytes(&k.value()).as_ref().to_vec();
                seen = seen.saturating_add(1);
                if !sealed::is_sealed(v.value()) {
                    bytes = bytes.saturating_add(v.value().len());
                    pass.push((key.clone(), sealed::seal(name, &key, v.value())));
                }
                after = Some(key);
                if bytes >= PASS_BYTES {
                    more = true;
                    break;
                }
            }
        }
        for (k, v) in &pass {
            t.insert(K::from_bytes(k), v.as_slice()).map_err(dberr)?;
        }
        sealed_n += pass.len();
        if report {
            crate::progress::phase(crate::progress::MigrationPhase::Writing, seen, total);
        }
        if !more {
            return Ok(sealed_n);
        }
    }
}

/// Bring a table keyed by id in line with `now` (only the entries that differ from `before`).
fn sync_map<K: Ord + Copy, V: PartialEq + serde::Serialize>(
    t: &mut redb::Table<u64, &[u8]>,
    table: &str,
    before: &BTreeMap<K, V>,
    now: &BTreeMap<K, V>,
    key: impl Fn(&K) -> u64,
    full: bool,
) -> Result<()> {
    for k in before.keys() {
        if !now.contains_key(k) {
            t.remove(key(k)).map_err(dberr)?;
        }
    }
    for (k, v) in now {
        if full || before.get(k) != Some(v) {
            let id = key(k);
            let j = sealed::seal_json(table, &id.to_le_bytes(), v).map_err(|e| CatalogError::Io(e.to_string()))?;
            t.insert(id, j.as_slice()).map_err(dberr)?;
        }
    }
    Ok(())
}
