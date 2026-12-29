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
//! | `meta` | `format`, `version`, `seq`, `generation` (up by one with each write of the store: tells whether the file is still the one a session read), `head` (ids counters, label names, browse times, the folders' records: colour labels and Custom Orders) |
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

pub use crate::library_files::DB_FILE;

/// What a restore reads of a photo ([`CatalogDb::scan_photo_facts`]): its id, what identifies its pixels and its regions. The
/// rest of the record (the settings, the history) is not decoded.
#[derive(Clone, Debug, serde::Deserialize)]
pub struct PhotoFacts {
    pub id: PhotoId,
    pub source: crate::model::Source,
    #[serde(default)]
    pub file_size: u64,
    #[serde(default)]
    pub content_hash: Option<String>,
    #[serde(default)]
    pub meta: FactsMeta,
    /// Browsed, not in the library; and its capture time, else its file's date: what tells a browsed photo without a
    /// hash from another file at its path (the engine's cache key).
    #[serde(default)]
    pub local: bool,
    #[serde(default)]
    pub captured: Option<String>,
    #[serde(default)]
    pub captured_fallback: Option<String>,
}

/// The regions of a photo's metadata.
#[derive(Clone, Debug, Default, serde::Deserialize)]
pub struct FactsMeta {
    #[serde(default)]
    pub regions: Vec<lcc_meta::Region>,
}

/// Where a store stands: see [`CatalogDb::standing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Standing {
    /// The `seq` of the last op the store holds.
    pub seq: u64,
    pub generation: u64,
    /// The catalog format the store holds.
    pub version: u32,
    /// The `next_photo` of the head record, if the store has one: the log can be ahead of it.
    pub head_next_photo: Option<u64>,
}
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
const T_IMPORT_HEADER: &str = "import_header";
const T_IMPORT_CHUNK: &str = "import_chunk";
const T_IMPORT_BEFORE: &str = "import_before";
const T_IMPORT_EXCEPTIONS: &str = "import_exceptions";
const PHOTOS: TableDefinition<u64, &[u8]> = TableDefinition::new(T_PHOTOS);
const SETTINGS: TableDefinition<u128, &[u8]> = TableDefinition::new(T_SETTINGS);
const COLLECTIONS: TableDefinition<u64, &[u8]> = TableDefinition::new(T_COLLECTIONS);
const STACKS: TableDefinition<u64, &[u8]> = TableDefinition::new(T_STACKS);
const PREVIEWS: TableDefinition<u64, &[u8]> = TableDefinition::new(T_PREVIEWS);
/// Flat-field maps by id (format 18; absent from older stores until their first checkpoint).
const VIGNETTING_CALIBRATION: TableDefinition<&str, &[u8]> = TableDefinition::new(T_VIGNETTING);
const REMOTE: TableDefinition<(u64, &str, &str), &[u8]> = TableDefinition::new(T_REMOTE);
/// The streamed imports' journal (format 33; absent from older stores until their first checkpoint): the header by
/// import, the rest by import and chunk number. Always written sealed.
const IMPORT_HEADER: TableDefinition<u128, &[u8]> = TableDefinition::new(T_IMPORT_HEADER);
type ByChunk = TableDefinition<'static, (u128, u64), &'static [u8]>;
const IMPORT_CHUNK: ByChunk = TableDefinition::new(T_IMPORT_CHUNK);
const IMPORT_BEFORE: ByChunk = TableDefinition::new(T_IMPORT_BEFORE);
const IMPORT_EXCEPTIONS: ByChunk = TableDefinition::new(T_IMPORT_EXCEPTIONS);
const T_REMOTE_BY_REMOTE: &str = "remote_identity_by_remote";
const REMOTE_BY_REMOTE: TableDefinition<(&str, &str, &str), u64> = TableDefinition::new(T_REMOTE_BY_REMOTE);
const T_FOLDERS: &str = "folders";
const T_KEYWORDS: &str = "keywords";
const T_IDX_CAMERA: &str = "idx_camera";
const T_IDX_DAY: &str = "idx_captured_day";
const FOLDERS: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new(T_FOLDERS);
const KEYWORDS: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new(T_KEYWORDS);
const IDX_CAMERA: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new(T_IDX_CAMERA);
const IDX_DAY: MultimapTableDefinition<&str, u64> = MultimapTableDefinition::new(T_IDX_DAY);
const STR_INDEXES: [MultimapTableDefinition<&str, u64>; 4] = [FOLDERS, KEYWORDS, IDX_CAMERA, IDX_DAY];
/// The tables whose values are sealed records ([`seal_unsealed`] seals each of them), by name. With [`INDEX_TABLES`] and
/// `meta`, every table of the store: the full rewrite ([`CatalogDb::write_tables`]) empties each of them, and
/// `every_table_of_the_store_is_sealed_and_rewritten` holds the three lists to the tables a store really has.
#[cfg(test)]
const RECORD_TABLES: [&str; 7] = [T_PHOTOS, T_SETTINGS, T_COLLECTIONS, T_STACKS, T_PREVIEWS, T_VIGNETTING, T_REMOTE];
/// The import journal's tables: records too, but written sealed from the start (format 33 > 28), so no upgrade seals them.
#[cfg(test)]
const IMPORT_TABLES: [&str; 4] = [T_IMPORT_HEADER, T_IMPORT_CHUNK, T_IMPORT_BEFORE, T_IMPORT_EXCEPTIONS];
/// The tables of keys to photo ids: [`REMOTE_BY_REMOTE`] and [`STR_INDEXES`] (rebuilt from the records, never sealed).
#[cfg(test)]
const INDEX_TABLES: [&str; 5] = [T_REMOTE_BY_REMOTE, T_FOLDERS, T_KEYWORDS, T_IDX_CAMERA, T_IDX_DAY];

mod imports_store;
use imports_store::ImportKey;

/// A failed call into redb as the catalog's error. Damage is told by redb's own typed error, never by its message:
/// [`redb::Error::Corrupted`] (a page that fails its checks, through every wrapping error type), and the
/// `InvalidData` I/O error redb raises for a file without its magic number ("Not a redb database"), which redb gives no
/// variant of its own. That is damage the user restores from a backup, not an I/O failure. (An error of this module's
/// own, such as an empty file, is not made with that kind: see [`empty_store`].)
pub(crate) fn dberr<E: Into<redb::Error> + std::fmt::Display>(e: E) -> CatalogError {
    let msg = format!("{DB_FILE}: {e}");
    let damaged = match e.into() {
        redb::Error::Corrupted(_) => true,
        // (told by the kind, never by the text)
        redb::Error::Io(io) if crate::is_drive_full(io.kind()) => return CatalogError::StorageFull(msg),
        redb::Error::Io(io) => io.kind() == std::io::ErrorKind::InvalidData,
        _ => false,
    };
    if damaged { CatalogError::Corrupt(format!("{msg} (restore it from a backup)")) } else { CatalogError::Io(msg) }
}

/// The error for a file with nothing in it: not a store (and not damage: nothing was ever written to it).
fn empty_store() -> CatalogError {
    CatalogError::Io(format!("{DB_FILE}: the file is empty, not a store"))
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
    /// The head of `c`. Every field of [`Head`] is named, so a field added to it is a compile error here and in
    /// [`Head::apply_to`] until it is written and read back.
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

    /// Put this head's values into `c` (what a load reads back, and the shadow of the close proof).
    fn apply_to(self, c: &mut Catalog) {
        let Head { next_photo, next_album, next_stack, label_names, browsed, keyword_list, folder_records, saved_locations } = self;
        c.next_photo = next_photo;
        c.next_album = next_album;
        c.next_stack = next_stack;
        c.label_names = label_names;
        c.browsed = browsed;
        c.keyword_list = keyword_list;
        c.folder_records = folder_records;
        c.saved_locations = saved_locations;
    }
}

/// The part of a catalog the store holds, borrowed: the one list of what a checkpoint writes (the tables and the
/// head), which [`same_stored`] compares and [`Baseline`] keeps. [`Stored::of`] names every field of [`Catalog`], so
/// a field added to it is a compile error there until it is stored here (or said not to be).
struct Stored<'a> {
    photos: &'a BTreeMap<PhotoId, Arc<Photo>>,
    albums: &'a BTreeMap<AlbumId, Album>,
    stacks: &'a BTreeMap<StackId, Stack>,
    previews: &'a BTreeMap<PhotoId, PreviewEntry>,
    remote: &'a RemoteTable,
    vignetting_maps: &'a BTreeMap<lcc_develop::VignettingMapId, Arc<crate::VignettingMapRecord>>,
    imports: &'a BTreeMap<crate::ImportId, Arc<crate::ImportRecord>>,
    head: Head,
}

impl<'a> Stored<'a> {
    fn of(c: &'a Catalog) -> Stored<'a> {
        let Catalog {
            photos,
            albums,
            stacks,
            previews,
            remote,
            vignetting_maps,
            imports,
            // (in the head: see `Head::of`)
            next_photo: _,
            next_album: _,
            next_stack: _,
            label_names: _,
            browsed: _,
            keyword_list: _,
            folder_records: _,
            saved_locations: _,
            // (derived or kept for the session, never saved)
            revision: _,
            sort_cache: _,
            prepared: _,
            changes: _,
            index: _,
            smart_previews: _,
            publish_services: _,
            suspect: _,
            damaged_imports: _,
        } = c;
        Stored { photos, albums, stacks, previews, remote, vignetting_maps, imports, head: Head::of(c) }
    }
}

/// Whether two catalogs are the same as far as the store holds them: every photo is the very `Arc` or serialises as the
/// same record, and the collections, stacks, previews, remote links, flat-field maps and the head record are equal.
/// The one comparison behind both [`CatalogDb::matches_baseline`] and the close proof ([`CatalogDb::log_carries_every_change`]).
fn same_stored(a: &Stored<'_>, b: &Stored<'_>) -> bool {
    let Stored { photos, albums, stacks, previews, remote, vignetting_maps, imports, head } = a;
    photos.len() == b.photos.len()
        && photos.iter().all(|(id, p)| b.photos.get(id).is_some_and(|q| photo_same(p, q)))
        && *albums == b.albums
        && *stacks == b.stacks
        && *previews == b.previews
        && *remote == b.remote
        && vignetting_maps.len() == b.vignetting_maps.len()
        && vignetting_maps.iter().all(|(id, r)| b.vignetting_maps.get(id).is_some_and(|q| Arc::ptr_eq(q, r) || **q == **r))
        && imports.len() == b.imports.len()
        && imports.iter().all(|(id, r)| b.imports.get(id).is_some_and(|q| Arc::ptr_eq(q, r) || **q == **r))
        && *head == b.head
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

/// How many worker threads a parallel pass over the catalog uses: the computer's cores, at most 16 (4 when not known).
pub(crate) fn worker_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 16)
}

/// Run `f` over `items` on up to 16 worker threads, in order (on this thread below `min` items).
pub(crate) fn par_map<T: Sync, R: Send>(items: &[T], min: usize, f: impl Fn(&T) -> R + Sync) -> Result<Vec<R>> {
    let threads = worker_threads();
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
    photos: BTreeMap<PhotoId, Arc<Photo>>,
    albums: BTreeMap<AlbumId, Album>,
    stacks: BTreeMap<StackId, Stack>,
    previews: BTreeMap<PhotoId, PreviewEntry>,
    remote: RemoteTable,
    /// The vignetting maps written (the table only grows; a record changes when it is withdrawn or put in use again,
    /// which [`Arc::ptr_eq`] tells: an op replaces the record it changes).
    vignetting_maps: BTreeMap<lcc_develop::VignettingMapId, Arc<crate::VignettingMapRecord>>,
    imports: BTreeMap<crate::ImportId, Arc<crate::ImportRecord>>,
    head: Head,
}

impl Baseline {
    /// What `cat` holds as far as the store keeps it.
    fn of(cat: &Catalog) -> Baseline {
        let Stored { photos, albums, stacks, previews, remote, vignetting_maps, imports, head } = Stored::of(cat);
        Baseline {
            photos: photos.clone(),
            albums: albums.clone(),
            stacks: stacks.clone(),
            previews: previews.clone(),
            remote: remote.clone(),
            vignetting_maps: vignetting_maps.clone(),
            imports: imports.clone(),
            head,
        }
    }

    fn view(&self) -> Stored<'_> {
        let Baseline { photos, albums, stacks, previews, remote, vignetting_maps, imports, head } = self;
        Stored { photos, albums, stacks, previews, remote, vignetting_maps, imports, head: head.clone() }
    }

    /// A catalog holding what this baseline holds (nothing else): the start of the close proof's replay.
    fn to_catalog(&self) -> Catalog {
        let Baseline { photos, albums, stacks, previews, remote, vignetting_maps, imports, head } = self;
        let mut c = Catalog::new();
        c.photos = photos.clone();
        c.albums = albums.clone();
        c.stacks = stacks.clone();
        c.previews = previews.clone();
        c.remote = remote.clone();
        c.vignetting_maps = vignetting_maps.clone();
        c.imports = imports.clone();
        head.clone().apply_to(&mut c);
        c
    }
}

/// The v4 store of a library. The file is opened for each load, checkpoint or read and closed
/// right after (cheap for redb): a session never holds it between writes, so reopening a library
/// in the same process works as with the JSON snapshot, and one session per library stays the
/// job of [`crate::LibraryLock`]. Checkpoints check a generation number, so a store that another
/// writer changed since is refused rather than patched or overwritten.
pub struct CatalogDb {
    path: PathBuf,
    /// The store's generation as of the last load or checkpoint.
    generation: u64,
    /// The generation of a checkpoint whose commit reported an error. It may have landed all the same: a store found
    /// there is this session's own, not another writer's.
    unconfirmed: Option<u64>,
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
    /// The import journal's values the last load could not read, by table, import and chunk number, each with whether it
    /// failed its checksum (so is counted in `damaged` too). The checkpoint of an import's end lowers `unreadable` (and
    /// `damaged`) by the ones it deletes.
    import_bad: BTreeMap<ImportKey, bool>,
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
    /// Values of the import journal's tables written (a header, a chunk's rows, its before-images or exceptions).
    pub import_values_written: usize,
    pub encode_ms: f64,
    pub commit_ms: f64,
    /// Size of the store file afterwards.
    pub bytes: u64,
}

fn open_database(path: &Path, create: bool) -> Result<Database> {
    let mut b = Database::builder();
    // redb's own page cache (default 1 GiB): the catalog lives in RAM already
    b.set_cache_size(64 << 20);
    // (`create_new`: a creator that lost a race to another one gets `AlreadyExists`, and never opens, and then rewrites,
    // the other's file)
    let file = std::fs::OpenOptions::new().read(true).write(true).create_new(create).open(path).map_err(dberr)?;
    // (as redb's own `open`: an empty file is not a store, and only a create makes one in it)
    if !create && file.metadata().map_err(dberr)?.len() == 0 {
        return Err(empty_store());
    }
    b.create_with_backend(SyncedFile::new(file).map_err(dberr)?).map_err(dberr)
}

/// The store for a load, read through [`ChunkedFile`] (up to `budget` bytes of it kept), and what is read of it. The file
/// is opened for reading only, under an [`Unwritten`] layer: redb marks a store open (and a store that wasn't closed
/// cleanly is repaired) by writing, and those writes stay in memory and go with the handle, so a load of the largest
/// libraries leaves the file as it was (nothing for a backup to copy again, and a store on read-only media loads).
fn open_database_chunked(path: &Path, budget: u64) -> Result<(Database, Arc<FileReads>)> {
    let mut b = Database::builder();
    b.set_cache_size(64 << 20);
    let chunked = ChunkedFile::new(unwritten_backend(path)?, budget).map_err(dberr)?;
    let reads = chunked.file_reads();
    Ok((b.create_with_backend(chunked).map_err(dberr)?, reads))
}

/// The store opened for reading with redb's full machinery (a store that wasn't closed cleanly is repaired in memory)
/// without writing to the file: see [`Unwritten`]. The repair is kept nowhere: until a checkpoint writes the store, every
/// open of it makes the repair again (the trade for an open that writes nothing).
fn open_database_unwritten(path: &Path) -> Result<Database> {
    let mut b = Database::builder();
    b.set_cache_size(64 << 20);
    b.create_with_backend(unwritten_backend(path)?).map_err(dberr)
}

fn unwritten_backend(path: &Path) -> Result<Unwritten<redb::backends::FileBackend>> {
    let file = std::fs::OpenOptions::new().read(true).open(path).map_err(dberr)?;
    if file.metadata().map_err(dberr)?.len() == 0 {
        return Err(empty_store());
    }
    Unwritten::new(redb::backends::FileBackend::new(file).map_err(dberr)?, unwritten_cap_for(lcc_sysmem::total_memory())).map_err(dberr)
}

/// The block [`Unwritten`] keeps writes in.
const UNWRITTEN_BLOCK: u64 = 4096;

/// The most memory [`Unwritten`] keeps of what redb writes, for a computer with `total` bytes of memory: a quarter of what
/// a load may use ([`load_memory_for`], half the computer's memory), so an eighth of it. It follows the machine, not a
/// fixed size: a repair of a sound-but-unclean store writes a few pages, and a store so damaged that redb would rewrite
/// far more than that is stopped with an error, not allowed to take the memory the load's own read of the file needs.
pub(crate) fn unwritten_cap_for(total: Option<u64>) -> u64 {
    load_memory_for(total) / 4
}

/// redb's storage over a file that is only read: what redb writes while it has the store open stays in memory (in blocks
/// of [`UNWRITTEN_BLOCK`]) and is read back from there, and the file is never written to. Like [`MemFile`] for a store too
/// large to copy. It takes no file locks (a `MemFile` copy takes none either: one session per library is the job of
/// [`crate::LibraryLock`]), because a lock for writing can't be had on a file opened for reading.
pub(crate) struct Unwritten<B: redb::StorageBackend> {
    inner: B,
    /// The most bytes of blocks kept (see [`unwritten_cap_for`]): a write that would keep more fails, changing nothing.
    cap: u64,
    state: std::sync::Mutex<UnwrittenState>,
}

#[derive(Debug, Default)]
struct UnwrittenState {
    /// The length redb sees (it grows and shrinks the file).
    len: u64,
    /// Of the file's own bytes, how many are still visible (a shrink hides the rest, even when the length grows again).
    visible: u64,
    blocks: HashMap<u64, Vec<u8>>,
}

impl<B: redb::StorageBackend> std::fmt::Debug for Unwritten<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = self.state();
        f.debug_struct("Unwritten").field("len", &st.len).field("blocks", &st.blocks.len()).finish()
    }
}

impl<B: redb::StorageBackend> Unwritten<B> {
    pub(crate) fn new(inner: B, cap: u64) -> std::io::Result<Unwritten<B>> {
        let len = inner.len()?;
        Ok(Unwritten { inner, cap, state: std::sync::Mutex::new(UnwrittenState { len, visible: len, blocks: HashMap::new() }) })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, UnwrittenState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `offset..offset + len` as a range of a buffer of `total` bytes, if it lies inside it.
    fn end_of(offset: u64, len: usize, total: u64) -> Option<u64> {
        offset.checked_add(len as u64).filter(|end| *end <= total)
    }
}

impl<B: redb::StorageBackend> redb::StorageBackend for Unwritten<B> {
    fn len(&self) -> std::io::Result<u64> {
        Ok(self.state().len)
    }

    fn read(&self, offset: u64, out: &mut [u8]) -> std::io::Result<()> {
        let st = self.state();
        let end = Self::end_of(offset, out.len(), st.len)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "read past the end of the store"))?;
        if out.is_empty() {
            return Ok(());
        }
        // the file's own bytes where they are still visible, zeros past them
        let from_file = end.min(st.visible).saturating_sub(offset);
        let (file_part, rest) = out.split_at_mut(usize::try_from(from_file).unwrap_or(0).min(out.len()));
        if !file_part.is_empty() {
            self.inner.read(offset, file_part)?;
        }
        rest.fill(0);
        // then what redb wrote over them
        for n in (offset / UNWRITTEN_BLOCK)..=((end - 1) / UNWRITTEN_BLOCK) {
            let Some(block) = st.blocks.get(&n) else { continue };
            let block_start = n * UNWRITTEN_BLOCK;
            let (from, to) = (offset.max(block_start), end.min(block_start + UNWRITTEN_BLOCK));
            let (Some(src), Some(dst)) = (
                block.get(usize::try_from(from - block_start).unwrap_or(0)..usize::try_from(to - block_start).unwrap_or(0)),
                out.get_mut(usize::try_from(from - offset).unwrap_or(0)..usize::try_from(to - offset).unwrap_or(0)),
            ) else {
                continue;
            };
            dst.copy_from_slice(src);
        }
        Ok(())
    }

    fn set_len(&self, len: u64) -> std::io::Result<()> {
        let mut st = self.state();
        if len < st.len {
            st.visible = st.visible.min(len);
            st.blocks.retain(|n, _| n * UNWRITTEN_BLOCK < len);
            // (the part of the last block past the new end is zeros if the length grows again)
            let (n, within) = (len / UNWRITTEN_BLOCK, usize::try_from(len % UNWRITTEN_BLOCK).unwrap_or(0));
            if let Some(tail) = st.blocks.get_mut(&n).and_then(|b| b.get_mut(within..)) {
                tail.fill(0);
            }
        }
        st.len = len;
        Ok(())
    }

    fn sync_data(&self) -> std::io::Result<()> {
        Ok(())
    }

    fn write(&self, offset: u64, data: &[u8]) -> std::io::Result<()> {
        let mut st = self.state();
        let end = offset
            .checked_add(data.len() as u64)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "write past the end of the store"))?;
        if data.is_empty() {
            return Ok(());
        }
        // the blocks this write adds to the kept ones, counted before any is made: a write over the cap changes nothing
        let added = ((offset / UNWRITTEN_BLOCK)..=((end - 1) / UNWRITTEN_BLOCK)).filter(|n| !st.blocks.contains_key(n)).count() as u64;
        let kept = (st.blocks.len() as u64).saturating_add(added).saturating_mul(UNWRITTEN_BLOCK);
        if kept > self.cap {
            return Err(std::io::Error::new(
                std::io::ErrorKind::OutOfMemory,
                format!(
                    "reading the store needs more than {} MiB of memory for the repair redb makes of it in memory: free memory and open the library again, or restore it from a backup",
                    self.cap >> 20
                ),
            ));
        }
        for n in (offset / UNWRITTEN_BLOCK)..=((end - 1) / UNWRITTEN_BLOCK) {
            let block_start = n * UNWRITTEN_BLOCK;
            if !st.blocks.contains_key(&n) {
                // a block is first made as the file has it (a write may cover only part of it)
                let mut block = vec![0u8; UNWRITTEN_BLOCK as usize];
                let have = st.visible.saturating_sub(block_start).min(UNWRITTEN_BLOCK);
                if let Some(head) = block.get_mut(..usize::try_from(have).unwrap_or(0)).filter(|h| !h.is_empty()) {
                    self.inner.read(block_start, head)?;
                }
                st.blocks.insert(n, block);
            }
            let (from, to) = (offset.max(block_start), end.min(block_start + UNWRITTEN_BLOCK));
            let (Some(dst), Some(src)) = (
                st.blocks
                    .get_mut(&n)
                    .and_then(|b| b.get_mut(usize::try_from(from - block_start).unwrap_or(0)..usize::try_from(to - block_start).unwrap_or(0))),
                data.get(usize::try_from(from - offset).unwrap_or(0)..usize::try_from(to - offset).unwrap_or(0)),
            ) else {
                return Err(std::io::Error::other("a write is out of its block"));
            };
            dst.copy_from_slice(src);
        }
        st.len = st.len.max(end);
        Ok(())
    }

    fn close(&self) -> std::io::Result<()> {
        Ok(())
    }
    fn try_lock_range(&self, _: Bound<u64>, _: Bound<u64>) -> std::result::Result<bool, redb::BackendError> {
        Ok(true)
    }
    fn try_lock_shared_range(&self, _: Bound<u64>, _: Bound<u64>) -> std::result::Result<bool, redb::BackendError> {
        Ok(true)
    }
    fn lock_range(&self, _: Bound<u64>, _: Bound<u64>) -> std::result::Result<(), redb::BackendError> {
        Ok(())
    }
    fn lock_shared_range(&self, _: Bound<u64>, _: Bound<u64>) -> std::result::Result<(), redb::BackendError> {
        Ok(())
    }
    fn unlock_range(&self, _: Bound<u64>, _: Bound<u64>) -> std::result::Result<(), redb::BackendError> {
        Ok(())
    }
    fn query_lock_range(&self, _: Bound<u64>, _: Bound<u64>) -> std::result::Result<bool, redb::BackendError> {
        Ok(false)
    }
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
/// how much larger than the budget the store is; the log line at the end of the load says what was read. Writes (redb marks a store open) go to
/// the layer below and the pieces they touch are let go, so a read never sees old bytes.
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
            unconfirmed: None,
            version: 0,
            known: Arc::default(),
            base: Baseline::default(),
            last: CheckpointStats::default(),
            unreadable: 0,
            misfiled: 0,
            damaged: 0,
            import_bad: BTreeMap::new(),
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
        // backup media copy again) even when nothing is written to it. A store redb won't read as it is (it wasn't closed
        // cleanly and needs its repair, or it is damaged: what is wrong with a damaged one is then reported by that open)
        // is opened under [`Unwritten`], which keeps the repair in memory: this read of the store file writes nothing.
        // (Marking an older store's version, the log and the settings file are written, when they need it, by the opens of
        // their own: see `Journal::open`.)
        let read = match redb::ReadOnlyDatabase::open(&self.path) {
            Ok(db) => db.begin_read().map_err(dberr).and_then(|r| Self::format_of(&r)),
            // (the database is held until the read is done: redb closes the file when it is dropped, and what it had not
            // read by then fails as "Database has been closed")
            Err(_) => open_database_unwritten(&self.path).and_then(|db| Self::format_of(&db.begin_read().map_err(dberr)?)),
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
        let version: u32 = meta_number(&t, "version")?;
        if version > crate::journal::VERSION {
            return Err(CatalogError::Newer(format!("{DB_FILE} is catalog format v{version}")));
        }
        let seq = meta_number(&t, "seq")?;
        let generation = meta_number(&t, "generation")?;
        Ok((seq, generation, version))
    }

    /// The `seq` of the last op the store holds.
    pub fn seq(&self) -> Result<u64> {
        guarded("check format", || self.check_format()).map(|(seq, ..)| seq)
    }

    /// Where the store stands, read as [`CatalogDb::seq`] reads it, without writing: its `seq`, generation and format,
    /// and the `next_photo` of its head record, which can lag the log (a lower bound of the id counter).
    pub fn standing(&self) -> Result<Standing> {
        let read = match redb::ReadOnlyDatabase::open(&self.path) {
            Ok(db) => db.begin_read().map_err(dberr).and_then(|r| Self::standing_of(&r)),
            // (the database is held until the read is done: redb closes the file when it is dropped, and what it had not
            // read by then fails as "Database has been closed")
            Err(_) => open_database_unwritten(&self.path).and_then(|db| Self::standing_of(&db.begin_read().map_err(dberr)?)),
        };
        match read {
            Err(said @ (CatalogError::Foreign(_) | CatalogError::Newer(_))) => {
                Err(damage_behind(&self.path, said, &std::env::temp_dir(), DAMAGE_CHECK_MAX_BYTES))
            }
            other => other,
        }
    }

    /// The catalog that the store and `log` add up to, as the next open would load them, and its sequence number: for a copy
    /// of a library whose log had not been folded into its store. The whole catalog is loaded; nothing is written. The log is
    /// followed as far as it goes in order.
    pub(crate) fn load_with_log(&mut self, log: &[u8]) -> Result<(Catalog, u64)> {
        let (mut catalog, mut seq, _) = self.load()?;
        for line in log.split(|b| *b == b'\n') {
            let Ok(line) = std::str::from_utf8(line) else { break };
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() {
                continue;
            }
            let Some((n, op)) = crate::journal::decode_record(line) else { break };
            if n <= seq {
                continue;
            }
            if n != seq.saturating_add(1) || catalog.apply(op).is_err() {
                break;
            }
            seq = n;
        }
        Ok((catalog, seq))
    }

    /// What a restore asks of each photo of the store, read one record at a time without loading the catalog and without writing:
    /// `f` is called for each photo that reads, in id order; the number of records that could not be read is returned (they are
    /// not shown to `f`, and counted, never skipped silently). The store is read as [`CatalogDb::standing`] reads it.
    pub fn scan_photo_facts(&self, f: &mut dyn FnMut(&PhotoFacts)) -> Result<u64> {
        match self.scan_photo_facts_inner(f) {
            Err(said @ (CatalogError::Foreign(_) | CatalogError::Newer(_))) => {
                Err(damage_behind(&self.path, said, &std::env::temp_dir(), DAMAGE_CHECK_MAX_BYTES))
            }
            other => other,
        }
    }

    fn scan_photo_facts_inner(&self, f: &mut dyn FnMut(&PhotoFacts)) -> Result<u64> {
        let db = match redb::ReadOnlyDatabase::open(&self.path) {
            Ok(db) => return self.scan_rows(&db.begin_read().map_err(dberr)?, f),
            Err(_) => open_database_unwritten(&self.path)?,
        };
        self.scan_rows(&db.begin_read().map_err(dberr)?, f)
    }

    fn scan_rows(&self, r: &redb::ReadTransaction, f: &mut dyn FnMut(&PhotoFacts)) -> Result<u64> {
        let strict = self.version >= sealed::SEALED_SINCE;
        let mut unreadable = 0u64;
        for row in r.open_table(PHOTOS).map_err(dberr)?.iter().map_err(dberr)? {
            let (k, v) = row.map_err(dberr)?;
            let id = k.value();
            let facts = sealed::open_at::<u64>(T_PHOTOS, &id, v.value(), strict)
                .map_err(|b| b.to_string())
                .and_then(|json| serde_json::from_slice::<PhotoFacts>(json).map_err(|e| e.to_string()));
            match facts {
                Ok(p) if p.id.0 == id => f(&p),
                Ok(_) => {
                    log::warn!("catalog: photo record {id} holds another id; not read");
                    unreadable += 1;
                }
                Err(e) => {
                    log::warn!("catalog: unreadable photo record {id}: {e}");
                    unreadable += 1;
                }
            }
        }
        Ok(unreadable)
    }

    fn standing_of(r: &redb::ReadTransaction) -> Result<Standing> {
        let (seq, generation, version) = Self::format_of(r)?;
        let t = r.open_table(META).map_err(dberr)?;
        let head_next_photo = match t.get("head").map_err(dberr)? {
            Some(h) => {
                #[derive(serde::Deserialize)]
                struct Next {
                    next_photo: u64,
                }
                let strict = version >= sealed::SEALED_SINCE;
                let json = sealed::open_at::<&str>(T_META, &"head", h.value(), strict).map_err(|b| corrupt(format!("head: {b}")))?;
                Some(serde_json::from_slice::<Next>(json).map_err(|e| corrupt(format!("head: {e}")))?.next_photo)
            }
            None => None,
        };
        Ok(Standing { seq, generation, version, head_next_photo })
    }

    /// The catalog format the store says it holds, as of the last open or load: below
    /// [`crate::journal::VERSION`] when an older build wrote it.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// Mark the store as holding this build's format (`meta.version`), in one transaction that changes
    /// nothing else but the generation, and (for a store from before format 28) the checksums of its records, which are
    /// sealed in the same transaction ([`seal_unsealed`]: every record is rewritten). Its records were written by an
    /// older build, which this one reads as they are. Done on opening an older store, before anything is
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
            head.apply_to(&mut cat);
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
        let mut unread = imports_store::Unread::default();
        imports_store::load(&r, &mut cat, strict, &mut bad, &mut damaged, &mut unread)?;
        self.import_bad = unread.values;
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
        self.base = Baseline::of(&cat);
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
        let threads = worker_threads();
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
        same_stored(&self.base.view(), &Stored::of(cat))
    }

    /// Whether the store file is still the one this session read or last wrote: its generation is the one held. A store that
    /// something else replaced or changed (a restore, a sync tool) is not what the baseline describes.
    pub(crate) fn is_as_left(&self) -> bool {
        guarded("check format", || self.check_format()).is_ok_and(|(_, generation, _)| generation == self.generation)
    }

    /// Whether `live` holds no change that the records of `log` (as appended after the store's `seq`) do not carry: the
    /// store's baseline with those records applied is `live`, as far as a checkpoint writes it. This is what lets a close
    /// leave the store alone and rely on the log: every change since the last checkpoint is in the log, the id counters
    /// included (an id handed out and never used is a change the log does not hold, so it is not skipped). `false` when
    /// the log can't be followed (a record out of order, one that doesn't apply, one that stops short of `last_seq`).
    pub(crate) fn log_carries_every_change(&self, log: &[u8], last_seq: u64, live: &Catalog) -> bool {
        let mut shadow = self.base.to_catalog();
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
        same_stored(&Stored::of(&shadow), &Stored::of(live))
    }

    fn write_tables(&mut self, cat: &Catalog, seq: u64, full: bool) -> Result<CheckpointStats> {
        let t0 = web_time::Instant::now();
        let mut stats = CheckpointStats::default();
        let (current, stored_version) = match self.check_format() {
            Ok((_, g, v)) => (g, v),
            Err(e) if !full => return Err(e),
            Err(_) => (0, crate::journal::VERSION),
        };
        // (rewritten whole, since the baseline is behind it; with records the load left out, that would delete them)
        let full = full || (self.unconfirmed == Some(current) && self.unreadable == 0);
        if !full && current != self.generation {
            // written by someone else since we read it: our baseline says nothing about it, and writing this session's
            // catalog whole would discard what they wrote. Refused; the changes stay in the log, and opening the
            // library again loads the store as it is now
            let lost = if self.unreadable > 0 { format!(", deleting {}", self.unreadable_records()) } else { String::new() };
            return Err(CatalogError::Corrupt(format!(
                "{} was changed by another program since it was loaded, and saving would replace what it wrote{lost}; \
                 nothing was written to it and the changes are kept in the log. Close the library and open it again",
                self.path.display()
            )));
        }
        // Nothing changed since the store was read or last written, and it already holds this `seq`: there is nothing to
        // write. (A commit would still rewrite `meta.seq` and `meta.generation` and so change the file, which every backup
        // of it copies again; this is what makes a close with no edit, or a backup of an unchanged catalog, leave the
        // file alone. An integrity test does not: redb's check opens the store writable and rewrites it, see
        // `damage_behind`.)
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
        #[cfg(any(test, feature = "test-support"))]
        crate::fault::io("checkpoint.encoded").map_err(dberr)?;

        let db = self.handle()?;
        let txn = db.begin_write().map_err(dberr)?;
        if full {
            // start from empty tables (a rewrite of a store someone else changed)
            for t in [PHOTOS, COLLECTIONS, STACKS, PREVIEWS] {
                txn.delete_table(t).map_err(dberr)?;
            }
            txn.delete_table(SETTINGS).map_err(dberr)?;
            txn.delete_table(VIGNETTING_CALIBRATION).map_err(dberr)?;
            txn.delete_table(IMPORT_HEADER).map_err(dberr)?;
            for t in [IMPORT_CHUNK, IMPORT_BEFORE, IMPORT_EXCEPTIONS] {
                txn.delete_table(t).map_err(dberr)?;
            }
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
        let cleared: Vec<ImportKey>;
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
            // (the transaction holds the photos and not yet the import's rows: dropped, it holds neither)
            #[cfg(any(test, feature = "test-support"))]
            crate::fault::io("checkpoint.half").map_err(dberr)?;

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
            let written = imports_store::write(&txn, &self.base.imports, cat, full)?;
            stats.import_values_written = written.values;
            cleared = written.cleared;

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
        #[cfg(any(test, feature = "test-support"))]
        crate::fault::io("checkpoint.before-commit").map_err(dberr)?;
        let committed = txn.commit().map_err(dberr);
        #[cfg(any(test, feature = "test-support"))]
        let committed = committed.and_then(|()| crate::fault::io("checkpoint.after-commit").map_err(dberr));
        if let Err(e) = committed {
            self.unconfirmed = Some(generation);
            return Err(e);
        }
        self.unconfirmed = None;
        drop(db);
        // the values of an import's end that were deleted were unreadable ones too: the store no longer holds them
        for key in cleared {
            if let Some(checksum_failed) = self.import_bad.remove(&key) {
                self.unreadable = self.unreadable.saturating_sub(1);
                if checksum_failed {
                    self.damaged = self.damaged.saturating_sub(1);
                }
            }
        }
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
        self.base.imports.clone_from(&cat.imports);
        self.base.head = Head::of(cat);
        self.last = stats;
        // (the store holds it, and this struct knows it: whatever the call returns now, it landed)
        #[cfg(any(test, feature = "test-support"))]
        crate::fault::io("checkpoint.landed").map_err(dberr)?;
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
        // (the `Photo` fields that are settings references: `develop`, `import_look`, `import_state` and `before`, and in
        // `history` and `versions` each step's `settings`; `a_photo_with_every_settings_reference_reads_back` holds the
        // list to the struct)
        for key in ["develop", "import_look", "import_state", "before"] {
            take(value.get(key));
        }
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

/// A number of the `meta` table (`version`, `seq`, `generation`): 0 when the store has none (a store from before the
/// value was kept), an error when it has one that doesn't read. These small values carry no checksum of their own
/// ([`crate::sealed`] seals the head only), so a damaged one must not pass for "missing": a `seq` read as 0 would make
/// every log record a gap, and a `version` read as 0 would take the store for one from before checksums and seal it
/// as it is, damaged records included.
fn meta_number<T: std::str::FromStr + Default>(t: &impl ReadableTable<&'static str, &'static [u8]>, key: &str) -> Result<T> {
    let Some(v) = t.get(key).map_err(dberr)? else { return Ok(T::default()) };
    std::str::from_utf8(v.value())
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| corrupt(format!("`{key}` of its meta table doesn't read as a number (restore it from a backup)")))
}

/// How the private copies of [`damage_behind`] are named: `<prefix><unix seconds>-<process>-<number>.redb`.
pub(crate) const CHECK_COPY_PREFIX: &str = "catalog-check-";
/// What a check copy leaves free on the temporary folder's drive.
pub(crate) const CHECK_COPY_LEAVES_FREE: u64 = 1 << 30;
/// How old a check copy is before it is taken for one a killed process left behind.
const CHECK_COPY_STALE_SECS: i64 = 24 * 60 * 60;

/// Remove the check copies in `tmp` that a process which was killed during a check left behind. The age is read from the
/// name: a copy can carry the times of the store it is of.
fn sweep_check_copies(tmp: &Path, now: i64) {
    let Ok(entries) = std::fs::read_dir(tmp) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let made = name.to_str().and_then(|n| n.strip_prefix(CHECK_COPY_PREFIX)?.strip_suffix(".redb")).and_then(|n| {
            let mut parts = n.split('-');
            match (parts.next(), parts.next(), parts.next(), parts.next()) {
                (Some(made), Some(_), Some(_), None) => made.parse::<i64>().ok(),
                _ => None,
            }
        });
        if made.is_some_and(|made| now.saturating_sub(made) > CHECK_COPY_STALE_SECS)
            && let Err(e) = std::fs::remove_file(entry.path())
        {
            log::warn!("catalog: can't remove the old check copy {}: {e}", entry.path().display());
        }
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
    let len = std::fs::metadata(path).ok()?.len();
    if len > max_bytes {
        return None;
    }
    let now = chrono::Utc::now().timestamp();
    sweep_check_copies(tmp, now);
    // the copy must not fill the drive the temporary folder is on (a drive that can't say is tried)
    if crate::upgrade_backup::free_space(tmp).is_some_and(|free| free < len.saturating_add(CHECK_COPY_LEAVES_FREE)) {
        log::warn!("catalog: not enough room in {} to check {} for damage", tmp.display(), path.display());
        return None;
    }
    let copy =
        Copy(tmp.join(format!("{CHECK_COPY_PREFIX}{now}-{}-{}.redb", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))));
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
    seal_unsealed_in_passes(txn, SEAL_PASS_BYTES)
}

/// [`seal_unsealed`] in passes of about `pass_bytes` per table.
fn seal_unsealed_in_passes(txn: &redb::WriteTransaction, pass_bytes: usize) -> Result<usize> {
    let mut n = seal_table(txn, PHOTOS, T_PHOTOS, pass_bytes)?;
    n += seal_table(txn, SETTINGS, T_SETTINGS, pass_bytes)?;
    n += seal_table(txn, COLLECTIONS, T_COLLECTIONS, pass_bytes)?;
    n += seal_table(txn, STACKS, T_STACKS, pass_bytes)?;
    n += seal_table(txn, PREVIEWS, T_PREVIEWS, pass_bytes)?;
    n += seal_table(txn, VIGNETTING_CALIBRATION, T_VIGNETTING, pass_bytes)?;
    n += seal_table(txn, REMOTE, T_REMOTE, pass_bytes)?;
    let mut meta = txn.open_table(META).map_err(dberr)?;
    let head = meta.get("head").map_err(dberr)?.map(|v| v.value().to_vec());
    if let Some(head) = head.filter(|h| !sealed::is_sealed(h)) {
        meta.insert("head", sealed::seal(T_META, b"head", &head).as_slice()).map_err(dberr)?;
        n += 1;
    }
    log::info!("catalog: checksummed {n} records");
    Ok(n)
}

/// The bytes of a pass of [`seal_table`] (so a large store isn't held in memory twice).
const SEAL_PASS_BYTES: usize = 32 << 20;

/// [`seal_unsealed`] for one table, in passes of about `pass_bytes` (32 MiB: [`SEAL_PASS_BYTES`]).
fn seal_table<K: redb::Key + 'static>(
    txn: &redb::WriteTransaction,
    def: TableDefinition<K, &'static [u8]>,
    name: &str,
    pass_bytes: usize,
) -> Result<usize> {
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
                if bytes >= pass_bytes {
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

#[cfg(test)]
mod tests_store {
    use std::collections::BTreeSet;

    use lcc_develop::{EmbeddedVignettingMap, VignettingMapId, VignettingMapOrigin};
    use redb::{MultimapTableHandle, ReadableDatabase, ReadableTableMetadata, TableHandle};

    use super::*;
    use crate::tests_open_writes_nothing::state;
    use crate::tests_v4::{Scratch, fill, mark_older, photo};
    use crate::{FsStore, HistoryStep, Journal, Op, Version};

    fn open(dir: &Path) -> (Journal, Catalog, crate::LoadReport) {
        Journal::open(Box::new(FsStore::open(dir).unwrap())).unwrap()
    }

    fn vignetting_op() -> Op {
        let source = VignettingMapOrigin {
            sha1: Some("a9993e364706816aba3e25717850c26c9cd0d89d".into()),
            file_name: Some("REF.NEF".into()),
            ..Default::default()
        };
        let map = EmbeddedVignettingMap::from_ev([40, 30], [4, 3], None, source, &(0..12).map(|i| f64::from(i) / 11.0).collect::<Vec<_>>()).unwrap();
        let record = crate::VignettingMapRecord { map: map.clone(), photo: None, added: "2026-11-11T00:00:00".into(), withdrawn: false };
        Op::AddVignettingMap { id: VignettingMapId::of(&map), record: Box::new(record) }
    }

    /// A closed library whose store holds a record in every table (and the head), checkpointed.
    fn library(tag: &str) -> (Scratch, Catalog) {
        let s = Scratch::new(tag);
        let (mut j, mut c, _) = open(s.path());
        fill(&mut j, &mut c, 12);
        let op = vignetting_op();
        c.apply(op.clone()).unwrap();
        j.append(&c, &[op]).unwrap();
        // (a chunk with a row in each of the import journal's tables)
        c.apply(import_op(7)).unwrap();
        j.snapshot_with_unlogged(&c, 1).unwrap();
        (s, c)
    }

    fn import_op(id: u128) -> Op {
        Op::ImportChunk { chunk: Box::new(import_chunk(id)) }
    }

    fn import_chunk(id: u128) -> crate::imports::ImportChunk {
        use crate::imports::*;
        let row = PhotoRow { identity: "/p/1".into(), source_id: 1, photo: Some(PhotoId(1)), added: true, skipped: false, fp: Some(u64::MAX) };
        let line = ExceptionLine { kind: ExceptionKind::ApplyRejected, source_id: 2, name: "b".into(), reason: "no".into() };
        ImportChunk {
            import: ImportId(id),
            begin: Some(ImportBegin {
                source: "s".into(),
                source_stamp: SourceStamp { len: 1, head: Packed(vec![1]), wal: None },
                update_existing: true,
                started: "t".into(),
            }),
            kind: ImportKind::Import,
            cursor: Cursor::Masters { after: Some(1) },
            rows: ChunkRows { photos: vec![row], ..Default::default() },
            before: BeforeChunk { groups: vec![BeforeGroup { photos: vec![PhotoId(1)], packed: Packed(vec![0, 127, 255]) }], albums: vec![] },
            exceptions: ExceptionChunk { lines: vec![line], ..Default::default() },
        }
    }

    fn rewrite_in(path: &Path, f: impl FnOnce(&redb::WriteTransaction)) {
        let db = redb::Database::open(path).unwrap();
        let w = db.begin_write().unwrap();
        f(&w);
        w.commit().unwrap();
    }

    /// Make every record of the store plain JSON again, as a build before format 28 wrote it (the head record too when `head`).
    /// Returns the records of the record tables.
    fn unseal_all(path: &Path, head: bool) -> usize {
        fn unseal<K: redb::Key + 'static>(w: &redb::WriteTransaction, def: TableDefinition<K, &'static [u8]>) -> usize {
            let mut t = w.open_table(def).unwrap();
            let all: Vec<(Vec<u8>, Vec<u8>)> =
                t.iter().unwrap().map(|e| e.unwrap()).map(|(k, v)| (K::as_bytes(&k.value()).as_ref().to_vec(), v.value().to_vec())).collect();
            for (k, v) in &all {
                t.insert(K::from_bytes(k), sealed::json_of(v)).unwrap();
            }
            all.len()
        }
        let mut n = 0;
        rewrite_in(path, |w| {
            n += unseal(w, PHOTOS) + unseal(w, SETTINGS) + unseal(w, COLLECTIONS) + unseal(w, STACKS) + unseal(w, PREVIEWS);
            n += unseal(w, VIGNETTING_CALIBRATION) + unseal(w, REMOTE);
            if head {
                unseal(w, META);
            }
        });
        n
    }

    /// (records, records that are sealed) of a table, by its name in [`RECORD_TABLES`] (a table the store has and this
    /// doesn't know panics, so a new one can't pass unnoticed).
    fn sealed_rows(path: &Path, name: &str) -> (usize, usize) {
        fn rows<K: redb::Key + 'static>(r: &redb::ReadTransaction, def: TableDefinition<K, &'static [u8]>) -> (usize, usize) {
            let t = r.open_table(def).unwrap();
            let all: Vec<bool> = t.iter().unwrap().map(|e| sealed::is_sealed(e.unwrap().1.value())).collect();
            (all.len(), all.iter().filter(|s| **s).count())
        }
        let db = redb::Database::open(path).unwrap();
        let r = db.begin_read().unwrap();
        match name {
            T_PHOTOS => rows(&r, PHOTOS),
            T_SETTINGS => rows(&r, SETTINGS),
            T_COLLECTIONS => rows(&r, COLLECTIONS),
            T_STACKS => rows(&r, STACKS),
            T_PREVIEWS => rows(&r, PREVIEWS),
            T_VIGNETTING => rows(&r, VIGNETTING_CALIBRATION),
            T_REMOTE => rows(&r, REMOTE),
            T_IMPORT_HEADER => rows(&r, IMPORT_HEADER),
            T_IMPORT_CHUNK => rows(&r, IMPORT_CHUNK),
            T_IMPORT_BEFORE => rows(&r, IMPORT_BEFORE),
            T_IMPORT_EXCEPTIONS => rows(&r, IMPORT_EXCEPTIONS),
            other => panic!("table {other}: tell this test how to read it"),
        }
    }

    // ---- the tables

    /// The tables of a store are listed in three places that must agree (the full rewrite's deletes, the sealing, and the
    /// load/checkpoint code): this holds them to the tables a store really has, and each of them to its job.
    #[test]
    fn every_table_of_the_store_is_sealed_and_rewritten() {
        let (s, _) = library("tables");
        let path = s.path().join(DB_FILE);
        let names = |r: &redb::ReadTransaction| -> BTreeSet<String> {
            let mut all: BTreeSet<String> = r.list_tables().unwrap().map(|h| h.name().to_string()).collect();
            all.extend(r.list_multimap_tables().unwrap().map(|h| h.name().to_string()));
            all
        };
        let want: BTreeSet<String> =
            RECORD_TABLES.iter().chain(IMPORT_TABLES.iter()).chain(INDEX_TABLES.iter()).chain([&T_META]).map(|n| n.to_string()).collect();
        {
            let db = redb::Database::open(&path).unwrap();
            assert_eq!(names(&db.begin_read().unwrap()), want, "the store has a table that RECORD_TABLES / INDEX_TABLES don't list, or the reverse");
        }
        // the journal's tables hold records, written sealed
        for name in IMPORT_TABLES {
            let (n, sealed_n) = sealed_rows(&path, name);
            assert!(n > 0, "{name}: the test library should hold a record in every table");
            assert_eq!(n, sealed_n, "{name}: a build writes sealed records");
        }
        // sealing: every record table holds records, and the upgrade of a store from before format 28 seals all of them
        for name in RECORD_TABLES {
            let (n, sealed_n) = sealed_rows(&path, name);
            assert!(n > 0, "{name}: the test library should hold a record in every table");
            assert_eq!(n, sealed_n, "{name}: a build writes sealed records");
        }
        assert!(unseal_all(&path, true) > 0);
        mark_older(s.path(), Some("27"));
        for name in RECORD_TABLES {
            assert_eq!(sealed_rows(&path, name).1, 0, "{name}: unsealed for the test");
        }
        let (j, c, r) = open(s.path());
        assert_eq!((r.upgraded_from, r.unreadable), (Some(27), 0), "{r:?}");
        drop(j);
        for name in RECORD_TABLES {
            let (n, sealed_n) = sealed_rows(&path, name);
            assert_eq!(n, sealed_n, "{name}: the upgrade must seal every record of every table");
        }
        // and the next open, which checks every record, finds nothing damaged
        let (_j, again, r) = open(s.path());
        assert_eq!((r.unreadable, r.checksum_failed), (0, 0), "{r:?}");
        assert_eq!(again.to_snapshot(), c.to_snapshot());
        // the full rewrite (a store another writer changed) empties every table before it fills them
        let mut db = CatalogDb::open(&path).unwrap();
        db.load().unwrap();
        db.write_tables(&Catalog::new(), 1, true).unwrap();
        let raw = redb::Database::open(&path).unwrap();
        let r = raw.begin_read().unwrap();
        for h in r.list_tables().unwrap() {
            let name = h.name().to_string();
            assert_eq!(
                r.open_untyped_table(h).unwrap().len().unwrap(),
                if name == T_META { 5 } else { 0 },
                "{name} after the full rewrite (meta keeps format, version, seq, generation and head)"
            );
        }
        for h in r.list_multimap_tables().unwrap() {
            let name = h.name().to_string();
            assert_eq!(r.open_untyped_multimap_table(h).unwrap().len().unwrap(), 0, "{name} still holds entries after the full rewrite");
        }
    }

    /// A store marked 27 holds plain records that read as they are and are sealed by the upgrade; one marked 28, the first
    /// format that checks, takes a plain record for damage, and nothing seals it (a seal would give damage a valid
    /// checksum): the boundary of `SEALED_SINCE` is 28, at, below and above.
    #[test]
    fn records_are_checked_from_format_28_and_sealed_below_it() {
        assert_eq!(sealed::SEALED_SINCE, 28, "the cases below name the versions at and around the boundary");
        for (version, damaged) in [("27", false), ("28", true), ("29", true)] {
            let (s, c) = library("boundary");
            let path = s.path().join(DB_FILE);
            unseal_all(&path, !damaged);
            mark_older(s.path(), Some(version));
            let (j, loaded, r) = open(s.path());
            drop(j);
            if damaged {
                assert!(r.checksum_failed > 0 && r.unreadable == r.checksum_failed, "format {version}: plain records are damage: {r:?}");
                assert!(loaded.len() < c.len());
                // not laundered: the next open still finds them, with no checksum sealed over what is there
                let (_j, _, again) = open(s.path());
                assert_eq!(again.checksum_failed, r.checksum_failed, "format {version}: {again:?}");
                assert_eq!(sealed_rows(&path, T_PHOTOS).1, 0, "format {version}: nothing was sealed");
            } else {
                assert_eq!((r.unreadable, r.upgraded_from), (0, Some(27)), "format {version}: {r:?}");
                assert_eq!(loaded.to_snapshot(), c.to_snapshot());
                let (_j, _, again) = open(s.path());
                assert_eq!(again.checksum_failed, 0, "{again:?}");
            }
        }
    }

    /// The sealing runs in passes (resuming after the last key), and every pass seals what it saw.
    #[test]
    fn sealing_in_many_passes_seals_every_record_once() {
        let (s, _) = library("passes");
        let path = s.path().join(DB_FILE);
        let total = unseal_all(&path, false);
        assert!(total > 0);
        let (photos, _) = sealed_rows(&path, T_PHOTOS);
        let mut sealed_n = 0;
        // a pass of one byte: each record is a pass of its own
        rewrite_in(&path, |w| sealed_n = seal_unsealed_in_passes(w, 1).unwrap());
        assert_eq!(sealed_n, total, "every record sealed once, none twice");
        assert_eq!(sealed_rows(&path, T_PHOTOS), (photos, photos));
        for name in RECORD_TABLES {
            let (n, s) = sealed_rows(&path, name);
            assert_eq!(n, s, "{name}");
        }
    }

    // ---- the head, and what a checkpoint compares

    fn every_field_set(c: &mut Catalog) {
        c.label_names.insert(ColorLabel::Blue, "Blue".into());
        c.browsed.insert("/x".into(), "2026-01-01T00:00:00".into());
        c.keyword_list.insert("a".into(), crate::keywords::ListedKeyword { path: "a".into(), info: Default::default() });
        c.folder_records.insert("/f".into(), crate::FolderRecord { kept: Some("/F".into()), ..Default::default() });
        c.saved_locations.insert("home".into(), lcc_geo::SavedLocation::new("Home", 1.0, 2.0, 3.0, false).unwrap());
    }

    /// Every part of a catalog the store keeps is read back and is compared by the close proof and the no-op checkpoint:
    /// changing any one of them is a difference, and a checkpoint and load return all of them.
    #[test]
    fn every_stored_part_of_a_catalog_is_compared_and_read_back() {
        let (s, mut c) = library("stored");
        every_field_set(&mut c);
        let path = s.path().join(DB_FILE);
        let mut db = CatalogDb::open(&path).unwrap();
        db.load().unwrap();
        db.checkpoint(&c, 99).unwrap();
        // read back whole
        let mut db2 = CatalogDb::open(&path).unwrap();
        let (back, seq, bad) = db2.load().unwrap();
        assert_eq!((seq, bad), (99, 0));
        assert!(same_stored(&Stored::of(&c), &Stored::of(&back)), "a part of the catalog was not stored, or not read back");
        assert_eq!(back.to_snapshot(), c.to_snapshot());
        // the baseline (what the next checkpoint compares to) holds the same, and a checkpoint of it writes nothing
        assert!(db2.matches_baseline(&c));
        // each part, changed alone, is a difference
        type Change = (&'static str, Box<dyn Fn(&mut Catalog)>);
        let changes: Vec<Change> = vec![
            (
                "a photo",
                Box::new(|c: &mut Catalog| {
                    let id = *c.photos.keys().next().unwrap();
                    let mut p = (**c.photos.get(&id).unwrap()).clone();
                    p.rating = (p.rating + 1) % 6;
                    c.photos.insert(id, Arc::new(p));
                }),
            ),
            (
                "a photo removed",
                Box::new(|c: &mut Catalog| {
                    c.photos.pop_first();
                }),
            ),
            (
                "an album",
                Box::new(|c: &mut Catalog| {
                    c.albums.pop_first();
                }),
            ),
            (
                "a stack",
                Box::new(|c: &mut Catalog| {
                    c.stacks.pop_first();
                }),
            ),
            (
                "a preview",
                Box::new(|c: &mut Catalog| {
                    c.previews.pop_first();
                }),
            ),
            (
                "a remote link",
                Box::new(|c: &mut Catalog| {
                    let l = c.remote.iter().next().unwrap().clone();
                    c.remote.remove(&l.key());
                }),
            ),
            (
                "a vignetting map",
                Box::new(|c: &mut Catalog| {
                    c.vignetting_maps.pop_first();
                }),
            ),
            (
                "an import",
                Box::new(|c: &mut Catalog| {
                    c.imports.pop_first();
                }),
            ),
            (
                "an import's chunk",
                Box::new(|c: &mut Catalog| {
                    let id = *c.imports.keys().next().unwrap();
                    let more = crate::imports::ImportChunk { begin: None, ..import_chunk(id.0) };
                    c.apply(Op::ImportChunk { chunk: Box::new(more) }).unwrap();
                }),
            ),
            (
                "an import removed",
                Box::new(|c: &mut Catalog| {
                    c.imports.clear();
                }),
            ),
            (
                "an import added",
                Box::new(|c: &mut Catalog| {
                    let first = c.imports.values().next().unwrap().clone();
                    c.imports.insert(crate::imports::ImportId(0xADDED), first);
                }),
            ),
            ("next_photo", Box::new(|c: &mut Catalog| c.next_photo += 1)),
            ("next_album", Box::new(|c: &mut Catalog| c.next_album += 1)),
            ("next_stack", Box::new(|c: &mut Catalog| c.next_stack += 1)),
            (
                "label_names",
                Box::new(|c: &mut Catalog| {
                    c.label_names.clear();
                }),
            ),
            (
                "browsed",
                Box::new(|c: &mut Catalog| {
                    c.browsed.clear();
                }),
            ),
            (
                "keyword_list",
                Box::new(|c: &mut Catalog| {
                    c.keyword_list.clear();
                }),
            ),
            (
                "folder_records",
                Box::new(|c: &mut Catalog| {
                    c.folder_records.clear();
                }),
            ),
            (
                "saved_locations",
                Box::new(|c: &mut Catalog| {
                    c.saved_locations.clear();
                }),
            ),
        ];
        for (what, change) in &changes {
            let mut other = c.clone();
            change(&mut other);
            assert!(!same_stored(&Stored::of(&c), &Stored::of(&other)), "{what}: a change goes unnoticed by the comparison");
            assert!(!db2.matches_baseline(&other), "{what}: a checkpoint would skip the change");
        }
        // and the baseline rebuilt as the close proof's shadow is the catalog it was made from
        assert!(same_stored(&Stored::of(&db2.base.to_catalog()), &Stored::of(&c)));
    }

    // ---- reading

    /// Every `Photo` field that holds develop settings is a reference into `develop_settings`: a photo read straight from the
    /// file needs each of them resolved (a list that missed one made the read fail as "unknown settings reference").
    #[test]
    fn a_photo_with_every_settings_reference_reads_back() {
        let s = Scratch::new("refs");
        let mut c = Catalog::new();
        let s_at = |x: f64| {
            let mut d = DevelopSettings::default();
            d.light.exposure = x;
            Arc::new(d)
        };
        let mut p = photo(&mut c, 1);
        p.develop = s_at(0.1);
        p.import_look = Some(s_at(0.2));
        p.import_state = Some(s_at(0.3));
        p.before = Some(s_at(0.4));
        p.history = vec![HistoryStep { label: "h".into(), settings: s_at(0.5), batch: None }];
        p.versions = vec![Version { name: "v".into(), created: "2026-01-02T00:00:00".into(), settings: s_at(0.6), auto: false }];
        let id = p.id;
        c.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let path = s.path().join(DB_FILE);
        let mut db = CatalogDb::create(&path).unwrap();
        db.checkpoint(&c, 1).unwrap();
        let read = db.read_photo(id).unwrap().expect("the photo is there");
        assert_eq!(&read, c.photo(id).unwrap().as_ref());
    }

    // ---- the meta values

    fn set_meta(path: &Path, key: &str, value: Option<&[u8]>) {
        rewrite_in(path, |w| {
            let mut meta = w.open_table(META).unwrap();
            match value {
                Some(v) => meta.insert(key, v).unwrap(),
                None => meta.remove(key).unwrap(),
            };
        });
    }

    /// `meta.version`, `seq` and `generation` carry no checksum: one that doesn't read as a number is damage, said so,
    /// never taken for "none" (0): a `seq` of 0 makes every log record a gap, a `version` of 0 takes the store for one from
    /// before checksums. One that is absent (a store from before it was kept) is still 0.
    #[test]
    fn a_damaged_meta_value_is_refused_not_read_as_zero() {
        for key in ["version", "seq", "generation"] {
            for bad in [&b"x7"[..], b"\xff\xfe", b"", b"-1", b"1.5", b" 7"] {
                let (s, _) = library("meta");
                let path = s.path().join(DB_FILE);
                set_meta(&path, key, Some(bad));
                let before = state(s.path());
                assert!(matches!(CatalogDb::open(&path), Err(CatalogError::Corrupt(_))), "{key} = {bad:?} was accepted");
                let journal = Journal::open(Box::new(FsStore::open(s.path()).unwrap()));
                assert!(matches!(journal, Err(CatalogError::Corrupt(_))), "{key} = {bad:?}: the library opened");
                assert_eq!(state(s.path()), before, "{key} = {bad:?}: a refused open changed the library");
            }
        }
        // absent: 0
        let (s, _) = library("meta-absent");
        let path = s.path().join(DB_FILE);
        set_meta(&path, "seq", None);
        assert_eq!(CatalogDb::open(&path).unwrap().seq().unwrap(), 0);
    }

    // ---- redb's errors

    #[test]
    fn damage_is_told_by_redb_s_error_kind_not_its_wording() {
        let damaged = |e: CatalogError| matches!(e, CatalogError::Corrupt(_));
        assert!(damaged(dberr(redb::StorageError::Corrupted("any words at all".into()))));
        assert!(damaged(dberr(redb::DatabaseError::Storage(redb::StorageError::Corrupted("other words".into())))));
        assert!(damaged(dberr(redb::TableError::Storage(redb::StorageError::Corrupted(String::new())))));
        assert!(!damaged(dberr(redb::StorageError::Io(std::io::Error::other("the disk went away")))));
        assert!(!damaged(dberr(std::io::Error::from(std::io::ErrorKind::PermissionDenied))));
        // a file that is not a store (redb's magic number check: an invalid-data I/O error)
        let s = Scratch::new("garbled");
        let path = s.path().join(DB_FILE);
        std::fs::write(&path, vec![0x5a; 16 << 10]).unwrap();
        assert!(matches!(open_database(&path, false), Err(CatalogError::Corrupt(_))));
        assert!(matches!(CatalogDb::open(&path), Err(CatalogError::Corrupt(_))));
        // an empty file is nothing written, not damage
        std::fs::write(&path, b"").unwrap();
        assert!(matches!(open_database(&path, false), Err(CatalogError::Io(_))));
    }

    #[test]
    fn creating_a_store_never_opens_one_that_is_there() {
        let s = Scratch::new("create-race");
        let path = s.path().join(DB_FILE);
        drop(CatalogDb::create(&path).unwrap());
        let before = state(s.path());
        // the check in `create` can be passed by a creator that lost a race: the open itself refuses a file that exists
        let raced = open_database(&path, true);
        assert!(matches!(raced, Err(CatalogError::Io(_))), "an existing store was opened for creation");
        assert!(matches!(CatalogDb::create(&path), Err(CatalogError::Invalid(_))));
        assert_eq!(state(s.path()), before);
    }

    // ---- loading a large store without writing to it

    /// A store too large to read into memory is read in pieces from the file opened for reading: its bytes and modification
    /// time are as they were, and a file that can't be written (read-only media) loads.
    #[test]
    fn a_load_in_pieces_writes_nothing_to_the_store() {
        let (s, c) = library("pieces-readonly");
        let path = s.path().join(DB_FILE);
        let before = state(s.path());
        let mut db = CatalogDb::open(&path).unwrap();
        db.set_memory_max(0);
        let (got, _, bad) = db.load().unwrap();
        assert_eq!((bad, got.to_snapshot()), (0, c.to_snapshot()));
        drop(db);
        assert_eq!(state(s.path()), before, "the load changed the store");
        // read-only media: loaded in pieces, and (the common case) whole
        let original = std::fs::metadata(&path).unwrap().permissions();
        let mut read_only = original.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&path, read_only).unwrap();
        // (as root the permission bit doesn't bind, and the loads below would prove nothing)
        let binds = std::fs::OpenOptions::new().write(true).open(&path).is_err();
        let loaded = binds.then(|| {
            let mut pieces = CatalogDb::open(&path).unwrap();
            pieces.set_memory_max(0);
            let in_pieces = pieces.load();
            let whole = CatalogDb::open(&path).unwrap().load();
            (in_pieces, whole)
        });
        std::fs::set_permissions(&path, original).unwrap();
        let Some((in_pieces, whole)) = loaded else {
            lcc_testkit::skip!(System, "the read-only permission doesn't bind here (running as root?)");
            return;
        };
        for (what, loaded) in [("in pieces", in_pieces), ("whole", whole)] {
            let (got, _, bad) = loaded.unwrap_or_else(|e| panic!("a store that can't be written loads {what}: {e}"));
            assert_eq!((bad, got.to_snapshot()), (0, c.to_snapshot()), "{what}");
        }
    }

    /// A store that wasn't closed cleanly (redb's "recovery required" flag is set in its header, as a crash leaves it) is
    /// repaired by redb, which writes to the file. Opening it, reading its format and loading it do that repair in memory
    /// ([`Unwritten`]) and write nothing: the file's bytes and modification time are as they were (a backup copies a
    /// changed file again), and what is read is the library.
    #[test]
    fn a_store_that_was_not_closed_cleanly_is_read_without_writing_to_it() {
        use std::io::{Read, Seek, SeekFrom, Write};
        // redb's header: its 9-byte magic number, then a byte of flags whose bit 1 is "recovery required"
        const FLAGS_AT: u64 = 9;
        const RECOVERY_REQUIRED: u8 = 2;
        fn mark_unclean(path: &Path) {
            let mut f = std::fs::OpenOptions::new().read(true).write(true).open(path).unwrap();
            let mut flags = [0u8; 1];
            f.seek(SeekFrom::Start(FLAGS_AT)).unwrap();
            f.read_exact(&mut flags).unwrap();
            flags[0] |= RECOVERY_REQUIRED;
            f.seek(SeekFrom::Start(FLAGS_AT)).unwrap();
            f.write_all(&flags).unwrap();
        }
        let (s, c) = library("unclean");
        let path = s.path().join(DB_FILE);
        mark_unclean(&path);
        // the fixture is what it says: redb won't read this store as it is, and a writable open repairs it by writing
        assert!(redb::ReadOnlyDatabase::open(&path).is_err(), "the store reads as it is: it isn't marked unclean");
        let probe = Scratch::new("unclean-probe");
        let copy = probe.path().join(DB_FILE);
        std::fs::copy(&path, &copy).unwrap();
        let unrepaired = std::fs::read(&copy).unwrap();
        drop(redb::Database::open(&copy).unwrap());
        assert_ne!(std::fs::read(&copy).unwrap(), unrepaired, "a writable open of the store doesn't write: nothing proves the open below doesn't");

        let before = state(s.path());
        let mut db = CatalogDb::open(&path).expect("an unclean store opens");
        let want = CatalogDb::open(&path).unwrap().seq().unwrap();
        assert_eq!(db.seq().unwrap(), want);
        assert!(want > 0, "the repaired store is read: it holds the library's ops");
        let (got, _, bad) = db.load().unwrap();
        assert_eq!((bad, got.to_snapshot()), (0, c.to_snapshot()), "the repaired store holds the library");
        db.set_memory_max(0);
        let (got, _, bad) = db.load().unwrap();
        assert_eq!((bad, got.to_snapshot()), (0, c.to_snapshot()), "and in pieces");
        drop(db);
        assert_eq!(state(s.path()), before, "reading an unclean store wrote to it");
    }

    /// The store as a kill right after a checkpoint's commit leaves it (the file while redb still has it open) opens: the
    /// read of its format goes through a database that is still there, whatever of the file redb had not read by then.
    #[test]
    fn a_store_left_by_a_kill_after_a_commit_opens() {
        use std::io::{Read, Seek, SeekFrom};
        let (s, c) = library("killed");
        let path = s.path().join(DB_FILE);
        let probe = Scratch::new("killed-probe");
        let copy = probe.path().join(DB_FILE);
        // redb's lock on the open store keeps every other handle from reading it on Windows, so the copy is read through a
        // clone of redb's own handle, which shares its lock
        let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        let mut reader = file.try_clone().unwrap();
        let db = redb::Database::builder().create_file(file).unwrap();
        for n in 0..8u64 {
            let txn = db.begin_write().unwrap();
            txn.open_table(META).unwrap().insert("generation", (100 + n).to_string().as_bytes()).unwrap();
            txn.commit().unwrap();
            let mut bytes = Vec::new();
            reader.seek(SeekFrom::Start(0)).unwrap();
            reader.read_to_end(&mut bytes).unwrap();
            std::fs::write(&copy, &bytes).unwrap();
            let mut killed = CatalogDb::open(&copy).unwrap_or_else(|e| panic!("after commit {n}: {e}"));
            assert_eq!(killed.standing().unwrap().generation, 100 + n);
            let (got, _, bad) = killed.load().unwrap();
            assert_eq!((bad, got.to_snapshot()), (0, c.to_snapshot()), "after commit {n}");
        }
    }

    /// What redb writes while it has a store open stays in memory: read back as written, over the file's own bytes, with the
    /// file untouched; a store that shrinks and grows reads zeros past the cut.
    #[test]
    fn writes_over_an_unwritten_file_are_read_back_and_never_reach_it() {
        use redb::StorageBackend;
        let mem = MemFile::default();
        let base: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        mem.set_len(base.len() as u64).unwrap();
        mem.write(0, &base).unwrap();
        let over = Unwritten::new(mem, 1 << 20).unwrap();
        assert_eq!(over.len().unwrap(), 10_000);
        // a write across two blocks, unaligned
        over.write(4090, &[7; 20]).unwrap();
        let mut got = vec![0u8; 40];
        over.read(4080, &mut got).unwrap();
        let mut want = base[4080..4120].to_vec();
        want[10..30].fill(7);
        assert_eq!(got, want);
        // growing: new bytes are zeros; shrinking then growing hides what was cut
        over.set_len(12_000).unwrap();
        let mut tail = vec![1u8; 100];
        over.read(11_900, &mut tail).unwrap();
        assert!(tail.iter().all(|b| *b == 0));
        over.set_len(5000).unwrap();
        over.set_len(9000).unwrap();
        let mut again = vec![1u8; 100];
        over.read(8900, &mut again).unwrap();
        assert!(again.iter().all(|b| *b == 0), "bytes cut off came back");
        let mut kept = vec![0u8; 10];
        over.read(100, &mut kept).unwrap();
        assert_eq!(kept, base[100..110]);
        // the block the cut falls in (kept: the write at 4090 made it) holds what was written before the cut, and zeros
        // after it, not the file's bytes that were cut off
        let mut before_cut = vec![0u8; 5000 - 4096];
        over.read(4096, &mut before_cut).unwrap();
        let mut want = base[4096..5000].to_vec();
        want[..14].fill(7);
        assert_eq!(before_cut, want, "what the cut left");
        let mut after_cut = vec![1u8; 8192 - 5000];
        over.read(5000, &mut after_cut).unwrap();
        assert!(after_cut.iter().all(|b| *b == 0), "the rest of the block the cut fell in kept the bytes cut off");
        // past the end is an error, not a panic
        assert!(over.read(8995, &mut [0u8; 10]).is_err());
        assert!(over.read(u64::MAX - 2, &mut [0u8; 10]).is_err());
        assert!(over.write(u64::MAX - 2, &[0u8; 10]).is_err());
        // the file itself was not written to
        let mut file = vec![0u8; 10_000];
        over.inner.read(0, &mut file).unwrap();
        assert_eq!(file, base);
    }
    /// What [`Unwritten`] keeps is capped, and the cap follows the computer's memory: at the cap a write goes through, one
    /// block over it fails and changes nothing, and a write over blocks already kept adds none.
    #[test]
    fn what_an_unwritten_file_keeps_is_capped_and_a_refused_write_changes_nothing() {
        use redb::StorageBackend;
        const B: usize = UNWRITTEN_BLOCK as usize;
        let mem = MemFile::default();
        let base: Vec<u8> = (0..(8 * B) as u32).map(|i| (i % 251) as u8).collect();
        mem.set_len(base.len() as u64).unwrap();
        mem.write(0, &base).unwrap();
        let over = Unwritten::new(mem, 3 * UNWRITTEN_BLOCK).unwrap();
        // two blocks kept: below the cap
        over.write(0, &vec![1u8; 2 * B]).unwrap();
        // a third, exactly at the cap
        over.write(2 * UNWRITTEN_BLOCK, &[2u8; 10]).unwrap();
        // a write over blocks already kept adds none, even across all three
        over.write(B as u64 - 5, &vec![3u8; B + 10]).unwrap();
        // one more block is over the cap (a write of one byte into a fourth), and so is one that straddles into it
        let before = over.len().unwrap();
        assert_eq!(over.write(3 * UNWRITTEN_BLOCK, &[9u8]).unwrap_err().kind(), std::io::ErrorKind::OutOfMemory);
        assert_eq!(over.write(3 * UNWRITTEN_BLOCK - 1, &[9u8; 2]).unwrap_err().kind(), std::io::ErrorKind::OutOfMemory);
        // refused: the length and every byte are as they were (nothing of a straddling write got into its first block)
        assert_eq!(over.len().unwrap(), before);
        let mut got = vec![0u8; 5 * B];
        over.read(0, &mut got).unwrap();
        let mut want = base[..5 * B].to_vec();
        want[..2 * B].fill(1);
        want[2 * B..2 * B + 10].fill(2);
        want[B - 5..2 * B + 5].fill(3);
        assert_eq!(got, want);
        // the message says what to do, and a cap of the largest number is not an overflow
        let msg = over.write(4 * UNWRITTEN_BLOCK, &[0u8]).unwrap_err().to_string();
        assert!(msg.contains("free memory") && msg.contains("backup"), "{msg}");
        let wide = Unwritten::new(MemFile::default(), u64::MAX).unwrap();
        wide.set_len(8 * UNWRITTEN_BLOCK).unwrap();
        wide.write(0, &[1u8; 16]).unwrap();
    }

    /// The cap is an eighth of the computer's memory (a quarter of what a load may use), at least a quarter of the least a
    /// load gets, and a computer whose memory isn't known gets a quarter of the load's fallback.
    #[test]
    fn the_unwritten_cap_follows_the_computers_memory() {
        let gib = 1u64 << 30;
        if cfg!(target_pointer_width = "64") {
            assert_eq!(unwritten_cap_for(Some(64 * gib)), 8 * gib);
            assert_eq!(unwritten_cap_for(Some(16 * gib)), 2 * gib);
            // the load's floor (256 MiB) applies below 512 MiB of memory: the cap is a quarter of it
            assert_eq!(unwritten_cap_for(Some(512 << 20)), 64 << 20);
            assert_eq!(unwritten_cap_for(Some((512 << 20) - 1)), 64 << 20);
            assert_eq!(unwritten_cap_for(Some((512 << 20) + 8)), (64 << 20) + 1);
            assert_eq!(unwritten_cap_for(Some(0)), 64 << 20);
        }
        assert_eq!(unwritten_cap_for(None), MEMORY_LOAD_MAX / 4);
    }
}
