//! Native catalog directory layout: entry point, v4 `redb` store, op log, settings, backups, and v3->v4 migration.
//!
//! ```text
//! My Catalog/
//!   My Catalog.<catalog_ext>   entry point (what File → Open Catalog… picks; JSON, see EntryFile)
//!   catalog.redb               the v4 store (crate::db)
//!   catalog.log                op log: undo journal, change feed, crash safety (crate::journal)
//!   catalog.snap               a stub that makes builds before v4 refuse the folder, untouched
//!   catalog-settings.json      backup schedule, backup folder, last backup
//!   prefs.json, presets.json,  what the app keeps in the library folder beside the catalog: the user's own work (kept in
//!   people.json, ... Profiles/ every backup and pre-upgrade copy, see [`LIBRARY_STATE_FILES`]) and caches and working
//!                              files (not kept, see [`LIBRARY_NOT_KEPT`]); [`library_entry`] says which a name is
//!   backups/                   default backup folder; `before-v<N> <time>/` keeps the library as it was
//!                              before an upgrade to format N (crate::upgrade_backup)
//! ```

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::db::{CatalogDb, DB_FILE};
use crate::journal::{LOG, SNAPSHOT, VERSION};
use crate::progress::{MigrationKind, MigrationPhase};
use crate::store::FsStore;
use crate::{Catalog, CatalogError, Journal, LoadReport, Result, Store};

pub const SETTINGS_FILE: &str = "catalog-settings.json";
pub const BACKUPS_DIR: &str = "backups";
/// What a pre-upgrade copy's folder name starts with (`before-v<N> <stamp>`): the one spelling naming, pruning and the
/// restore hint go by (issue #1588, entry 5).
pub const BEFORE_UPGRADE_PREFIX: &str = "before-v";

/// The catalog's own files: the v4 store, its op log and the stub snapshot (see [`crate::db`], [`crate::journal`]).
const STORE_FILES: [&str; 3] = [DB_FILE, LOG, SNAPSHOT];

/// The files the app (`lcc_engine`, `lcc_publish`) writes into a library's folder beside the catalog that are the
/// user's own work, so a restore needs them: `prefs.json` and `presets.json` (the library's settings, and the develop
/// presets, folders and favourites when it keeps its own store), `folder-stamps.json` (the watched folders' last
/// poll), `people.json` (named people, their roles, the examples they were taught from and the suggestions the user
/// accepted or refused: derived from faces, and not rebuilt without teaching it again), `concepts.json` (the objects the
/// user taught) and `publish.json` (the publish services and where each photo went). With [`LIBRARY_STATE_FOLDERS`]
/// they are what every copy of the library's files keeps (the scheduled backup, the pre-upgrade copy, the v3 migration
/// copy), and everything else the app writes there is in [`LIBRARY_NOT_KEPT`] with the reason: [`library_entry`] is the
/// one place that says which, and the engine's tests check it against what the engine writes.
pub const LIBRARY_STATE_FILES: [&str; 6] = ["prefs.json", "presets.json", "folder-stamps.json", "people.json", "concepts.json", "publish.json"];

/// The folders of the library that are the user's own work, kept like [`LIBRARY_STATE_FILES`]: the regular files
/// directly inside them (`Profiles/` holds the `.cube` looks the user imported, which `presets.json` refers to when the
/// library keeps its own store). A folder inside one is not kept.
pub const LIBRARY_STATE_FOLDERS: [&str; 1] = ["Profiles"];

/// What the app writes into a library's folder that a copy does not keep, and why. A name is exact, or has `*` for
/// "anything" (`face-embeddings-*.bin`, one per model). Together with the catalog's own files, the entry file, the
/// settings file, [`LIBRARY_STATE_FILES`] and [`LIBRARY_STATE_FOLDERS`] this is every name [`library_entry`] knows.
pub const LIBRARY_NOT_KEPT: [(&str, &str); 28] = [
    ("view.json", "where the user left off (source, sort, selection), not something set up; rewritten at every close"),
    ("import-finishing.json", "the plan of an import not yet finished, bound to this moment's photo ids; removed when it is done"),
    ("background-skipped.json", "which photos the background jobs found nothing to do for; they are tried again if it is lost"),
    ("focus-scanned.bin", "a cache: photos whose focus point was looked for; rebuilt by the focus scan"),
    ("face-scanned.bin", "a cache: photos the face scan has seen; rebuilt by the face scan"),
    ("face-embeddings-*.bin", "a cache: face embeddings per model; rebuilt by the face scan"),
    ("face-prototypes-*.json", "a cache: the per-person prototypes worked out from the examples; rebuilt from people.json"),
    ("ml-embeddings-*.bin", "a cache: the search index's embeddings per model; rebuilt by indexing"),
    ("thumbs", "a cache: thumbnails"),
    ("Smart Previews", "a cache: smart previews, built again from the originals"),
    ("fills", "a cache: spot-removal fills, computed again"),
    ("denoise", "a cache: denoised products, safe to delete, made again"),
    ("subject-masks", "a cache: the Subject model's selections, found again"),
    ("Originals", "the photo files the library copied in: the photos themselves, backed up as files, not with the catalog"),
    ("Synced", "copies of photos synced from other devices, which still have them"),
    ("Immich", "files downloaded from the Immich server, which still has them"),
    ("backups", "the backups themselves"),
    ("genfill", "generated fills (large); whether a backup keeps them is not decided"),
    ("Interop", "archives of imports from other programs; whether a backup keeps them is not decided"),
    ("sync", "device-sync state (the replica of the library); whether a backup keeps it is not decided"),
    ("catalog.lock", "the lock that keeps a second program out of the open library"),
    ("catalog.lock.owner", "a note of who holds the lock"),
    ("*.tmp", "a file being written, renamed into place when whole"),
    ("*.new", "a store being made, renamed into place when whole"),
    ("*.rewrite", "a store being rewritten, renamed into place when whole"),
    ("*.migrating", "a store being migrated, renamed into place when whole"),
    ("*.partial", "a backup or copy being made, renamed into place when whole"),
    ("*.corrupt-*", "a damaged settings file the app set aside, kept for the user to look at"),
];

/// What the library's folder holds under a name: see [`library_entry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryEntry {
    /// Part of every copy of the library's files.
    Kept,
    /// Left out of copies, for this reason ([`LIBRARY_NOT_KEPT`]).
    NotKept(&'static str),
    /// A name nobody classified: a file the app started writing without saying whether a copy keeps it.
    Unknown,
}

/// Whether `name` (an entry of a library's folder) is kept by the copies of the library, is left out on purpose, or has
/// not been classified.
pub fn library_entry(name: &str) -> LibraryEntry {
    let catalog_entry =
        Path::new(name).extension().and_then(|x| x.to_str()).is_some_and(|x| lcc_brand::catalog_exts().any(|c| c.eq_ignore_ascii_case(x)));
    if files_to_keep().contains(&name) || name == SETTINGS_FILE || catalog_entry {
        return LibraryEntry::Kept;
    }
    match LIBRARY_NOT_KEPT.iter().find(|(pattern, _)| name_matches(pattern, name)) {
        Some((_, why)) => LibraryEntry::NotKept(why),
        None => LibraryEntry::Unknown,
    }
}

/// `name` against `pattern`, in which `*` stands for any text (also none): the text before the first `*` starts the
/// name, the text after the last ends it (the two never overlap), and the pieces between come in order.
fn name_matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let (Some(first), Some(last)) = (parts.next(), parts.next_back()) else { return pattern == name };
    let Some(mut rest) = name.strip_prefix(first) else { return false };
    for middle in parts {
        let Some(at) = rest.find(middle) else { return false };
        rest = rest.get(at + middle.len()..).unwrap_or_default();
    }
    rest.ends_with(last)
}

/// The files of [`LIBRARY_STATE_FILES`] whose change makes a backup worth taking ([`Journal::backup_mark`]): the user's
/// own work, not the folder stamps, which change at every poll of a watched folder. Each with what a missing file adds
/// to the mark (`prefs.json` has always added `-`; the others nothing, so a library without them is marked as it was).
const MARKED_STATE_FILES: [(&str, &[u8]); 5] =
    [("prefs.json", b"-"), ("presets.json", b""), ("people.json", b""), ("concepts.json", b""), ("publish.json", b"")];

/// Everything of a library to keep before an upgrade or in a backup, except the entry file and the settings file
/// (each caller adds those): the catalog's own files, then [`LIBRARY_STATE_FILES`] and [`LIBRARY_STATE_FOLDERS`].
fn files_to_keep() -> Vec<&'static str> {
    STORE_FILES.iter().chain(&state_names()).copied().collect()
}

/// [`LIBRARY_STATE_FILES`] and [`LIBRARY_STATE_FOLDERS`]: what the app keeps beside the catalog.
fn state_names() -> Vec<&'static str> {
    LIBRARY_STATE_FILES.iter().chain(&LIBRARY_STATE_FOLDERS).copied().collect()
}

fn ioe(e: std::io::Error) -> CatalogError {
    CatalogError::Io(e.to_string())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryFile {
    /// `lcc_brand::CATALOG_MAGIC`, stable across product renames.
    pub magic: String,
    pub version: u32,
    pub store: String,
}

impl Default for EntryFile {
    fn default() -> Self {
        EntryFile { magic: lcc_brand::CATALOG_MAGIC.to_string(), version: VERSION, store: DB_FILE.to_string() }
    }
}

pub fn entry_path(dir: &Path) -> PathBuf {
    let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| "catalog".into());
    dir.join(format!("{name}.{}", lcc_brand::CATALOG_EXT))
}

pub fn find_entry(dir: &Path) -> Option<PathBuf> {
    let preferred = entry_path(dir);
    if preferred.is_file() {
        return Some(preferred);
    }
    let rd = std::fs::read_dir(dir).ok()?;
    rd.filter_map(|e| e.ok().map(|e| e.path()))
        .find(|p| p.is_file() && p.extension().and_then(|x| x.to_str()).is_some_and(|x| lcc_brand::catalog_exts().any(|c| c.eq_ignore_ascii_case(x))))
}

/// Resolve entry-point file or catalog directory to the catalog directory.
pub fn resolve(path: &Path) -> Result<PathBuf> {
    if path.is_file() {
        let ext_ok = path.extension().and_then(|x| x.to_str()).is_some_and(|x| lcc_brand::catalog_exts().any(|c| c.eq_ignore_ascii_case(x)));
        if !ext_ok {
            return Err(CatalogError::Invalid(format!("{} is not a catalog (expected a .{} file)", path.display(), lcc_brand::CATALOG_EXT)));
        }
        let bytes = read_entry_file(path)?;
        let e: EntryFile = serde_json::from_slice(&bytes).map_err(|e| CatalogError::Corrupt(format!("{}: {e}", path.display())))?;
        if e.magic != lcc_brand::CATALOG_MAGIC {
            return Err(CatalogError::Corrupt(format!("{}: not a catalog entry file", path.display())));
        }
        if e.version > VERSION {
            return Err(CatalogError::Newer(format!("{} is catalog format v{}", path.display(), e.version)));
        }
        return path.parent().map(Path::to_path_buf).ok_or_else(|| CatalogError::Invalid("catalog file without a folder".into()));
    }
    if path.is_dir() {
        let known = [DB_FILE, SNAPSHOT, LOG];
        if find_entry(path).is_some() || known.iter().any(|f| path.join(f).exists()) {
            return Ok(path.to_path_buf());
        }
        return Err(CatalogError::Invalid(format!("{} holds no catalog", path.display())));
    }
    Err(CatalogError::Io(format!("{} not found", path.display())))
}

pub(crate) const MAX_ENTRY_FILE: u64 = 64 << 10;

fn read_entry_file(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    // (the file the user picked, so a link to it is followed; `resolve` only gets here for a regular file)
    let file = std::fs::File::open(path).map_err(ioe)?;
    let mut bytes = Vec::new();
    file.take(MAX_ENTRY_FILE.saturating_add(1)).read_to_end(&mut bytes).map_err(ioe)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_ENTRY_FILE {
        return Err(CatalogError::Corrupt(format!("{}: too large to be a catalog entry file", path.display())));
    }
    Ok(bytes)
}

pub fn create(parent: &Path, name: &str) -> Result<PathBuf> {
    let dir = create_folder(parent, name)?;
    let (j, _, _) = Journal::open(Box::new(FsStore::open(&dir).map_err(ioe)?))?;
    drop(j);
    Ok(entry_path(&dir))
}

pub fn create_folder(parent: &Path, name: &str) -> Result<PathBuf> {
    let name = name.trim();
    if name.is_empty() || name.contains(['/', '\\']) || name == "." || name == ".." {
        return Err(CatalogError::Invalid(format!("not a catalog name: {name:?}")));
    }
    let dir = parent.join(name);
    if dir.exists() && std::fs::read_dir(&dir).map_err(ioe)?.next().is_some() {
        return Err(CatalogError::Invalid(format!("{} exists and is not empty", dir.display())));
    }
    std::fs::create_dir_all(&dir).map_err(ioe)?;
    Ok(dir)
}

/// True if `dir` holds a v3 JSON catalog needing migration to v4 (reads only snapshot header).
pub fn needs_migration(dir: &Path) -> bool {
    if dir.join(DB_FILE).exists() {
        return false;
    }
    let snap = snapshot_head(dir, 64);
    match snap {
        // Never upgrade another app's catalog in place.
        Some(start) => !start.starts_with(STUB.trim_end().as_bytes()) && foreign_format(dir).is_none(),
        None => std::fs::metadata(dir.join(LOG)).is_ok_and(|m| m.len() > 0),
    }
}

/// Returns foreign `"format"` string if `catalog.snap` belongs to another app; `None` otherwise.
pub fn foreign_format(dir: &Path) -> Option<String> {
    let head = String::from_utf8_lossy(&snapshot_head(dir, 512)?).into_owned();
    let rest = head.split_once("\"format\"")?.1.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let format = rest.split_once('"')?.0;
    (format != crate::journal::FORMAT && format != crate::journal::V4_FORMAT).then(|| format.to_string())
}

/// The first `n` bytes of the library's `catalog.snap` (a v3 snapshot can be gigabytes), opened as the store opens it:
/// never through a link, a FIFO or a device. `None` when it is missing or can't be read that way.
fn snapshot_head(dir: &Path, n: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = crate::safe_file::open_regular(&dir.join(SNAPSHOT), std::fs::OpenOptions::new().read(true)).ok()??;
    let mut head = Vec::new();
    file.take(u64::try_from(n).unwrap_or(u64::MAX)).read_to_end(&mut head).ok()?;
    Some(head)
}

/// Migrate v3 -> v4 if needed; returns `Ok(true)` if migrated.
pub fn migrate(dir: &Path) -> Result<bool> {
    if !needs_migration(dir) {
        return Ok(false);
    }
    let store = FsStore::open(dir).map_err(ioe)?;
    migrate_v3(Box::new(store), dir)?;
    Ok(true)
}

/// Upgrade v4 store to current `VERSION` with pre-upgrade backup; caller must hold `crate::lock`.
pub fn prepare_upgrade(dir: &Path) -> Result<bool> {
    prepare_upgrade_inner(dir).map_err(|e| with_backup_hint(dir, e))
}

/// A damaged store's error names where its newest backup is (every other kind of error stays as it is).
fn with_backup_hint(dir: &Path, e: CatalogError) -> CatalogError {
    match e {
        CatalogError::Corrupt(m) => CatalogError::Corrupt(format!("{m}. {}", backup_hint(dir))),
        e => e,
    }
}

/// Keep the library as it is before its catalog is upgraded from format `stored` (the one copy of the file list).
fn keep_before_upgrade(dir: &Path, stored: u32) -> Result<PathBuf> {
    crate::upgrade_backup::keep_copy(dir, stored, crate::journal::VERSION, &files_to_keep())
}

/// Mark the store with this build's format; a write that fails says the catalog was left unchanged.
fn mark_upgraded(db: &mut CatalogDb, db_path: &Path, stored: u32) -> Result<()> {
    db.mark_version().map_err(|e| match e {
        CatalogError::Io(e) => CatalogError::Io(format!(
            "can't upgrade {} from catalog format v{stored} to v{} ({e}). The catalog was left unchanged: make sure the library's folder can be written to and has free space, then try again",
            db_path.display(),
            crate::journal::VERSION
        )),
        // a damaged store keeps its kind (and gets the backup hint)
        e => e,
    })?;
    log::info!("catalog: upgraded {} from format v{stored} to v{}", db_path.display(), crate::journal::VERSION);
    Ok(())
}

fn prepare_upgrade_inner(dir: &Path) -> Result<bool> {
    let db_path = dir.join(DB_FILE);
    if !db_path.is_file() {
        return Ok(false);
    }
    let mut db = CatalogDb::open(&db_path)?;
    let stored = db.version();
    if stored >= crate::journal::VERSION {
        return Ok(false);
    }
    // (as the open reads it: a missing log is an empty one)
    let log_path = dir.join(LOG);
    if let Some(file) = crate::safe_file::open_regular(&log_path, std::fs::OpenOptions::new().read(true)).map_err(ioe)? {
        crate::journal::refuse_newer_records_in(std::io::BufReader::new(file))?;
    }
    let _running = crate::progress::Running::start(MigrationKind::FormatBump, dir.display().to_string());
    // Close db before copying so on-disk file is quiescent.
    drop(db);
    keep_before_upgrade(dir, stored)?;
    db = CatalogDb::open(&db_path)?;
    crate::progress::phase(MigrationPhase::Finishing, 0, 0);
    mark_upgraded(&mut db, &db_path, stored)?;
    Ok(true)
}

pub fn open(path: &Path) -> Result<(Journal, Catalog, LoadReport)> {
    let dir = resolve(path)?;
    Journal::open(Box::new(FsStore::open(&dir).map_err(ioe)?))
}

fn write_entry_if_missing(dir: &Path) {
    if find_entry(dir).is_some() {
        return;
    }
    let body = serde_json::to_vec_pretty(&EntryFile::default()).unwrap_or_default();
    if let Err(e) = crate::safe_file::write_atomic(&entry_path(dir), &body) {
        log::warn!("catalog: can't write the entry point in {}: {e}", dir.display());
    }
}

/// Stub `catalog.snap` in v4 folders to make pre-v4 builds refuse the directory.
const STUB: &str = "{\"format\":\"lcc-catalog-db\",\"version\":4,\"store\":\"catalog.redb\"}\n";

impl Journal {
    /// Open or create v4 store in `dir` (migrating v3 if needed); attaches backup hint to `Corrupt` errors.
    pub fn open_v4(store: Box<dyn Store>, dir: &Path) -> Result<(Journal, Catalog, LoadReport)> {
        Self::open_v4_inner(store, dir).map_err(|e| with_backup_hint(dir, e))
    }

    fn open_v4_inner(mut store: Box<dyn Store>, dir: &Path) -> Result<(Journal, Catalog, LoadReport)> {
        let db_path = dir.join(DB_FILE);
        let mut report = LoadReport::default();
        // (a v3 snapshot can be gigabytes: only its start is looked at, and not kept)
        let snap_state = if db_path.exists() { None } else { store.read(SNAPSHOT).map_err(ioe)?.map(|s| s.starts_with(STUB.trim_end().as_bytes())) };
        let mut db = if db_path.exists() {
            CatalogDb::open(&db_path)?
        } else if snap_state == Some(true) {
            // the stub without its store: the store was lost
            return Err(CatalogError::Corrupt(format!("{} is missing (restore it from a backup)", db_path.display())));
        } else if snap_state.is_some() || store.read(LOG).map_err(ioe)?.is_some_and(|l| !l.is_empty()) {
            let (s, db, from, kept) = migrate_v3(store, dir)?;
            store = s;
            report.upgraded_from = Some(from);
            report.upgrade_backup = Some(kept);
            db
        } else {
            report.created = true;
            let tmp = dir.join(format!("{DB_FILE}.new"));
            let _ = std::fs::remove_file(&tmp);
            drop(CatalogDb::create(&tmp)?);
            std::fs::rename(&tmp, &db_path).map_err(ioe)?;
            CatalogDb::open(&db_path)?
        };
        let t = web_time::Instant::now();
        let (catalog, seq, bad) = db.load()?;
        log::info!("catalog: loaded {} photos from {} in {:.0} ms", catalog.len(), db_path.display(), t.elapsed().as_secs_f64() * 1e3);
        report.failed += bad;
        report.unreadable = bad;
        // The store is used as it was read: nothing of it is repaired, renumbered or pruned on opening, since a repair
        // that is wrong for one store (a record the load couldn't read, an old log written against the unrepaired state,
        // History a user is deep in) loses data for good, and none of the damage it would fix arises in normal use. What
        // the load did is protective: the id counters lie past every key in the store, unreadable records included.
        // What a repair WOULD change is found on a copy and reported.
        report.misfiled = db.misfiled();
        report.checksum_failed = db.damaged();
        report.damage_found = catalog.damage_found();
        if db.counters_lifted() {
            report.damage_found.push(crate::RepairNote {
                kind: crate::RepairKind::Counters,
                message: "id counters behind the ids in the store: moved past them".into(),
            });
        }
        for r in &report.damage_found {
            log::warn!("{}: {}", db_path.display(), r.message);
        }
        let log = store.read(LOG).map_err(ioe)?;
        let stored = db.version();
        if stored < crate::journal::VERSION {
            crate::journal::refuse_newer_records(log.as_deref().unwrap_or_default())?;
            // Backup before bumping version; keep loaded `db` so checkpoint retains its baseline.
            let kept = keep_before_upgrade(dir, stored)?;
            report.upgrade_backup = Some(kept);
            mark_upgraded(&mut db, &db_path, stored)?;
            report.upgraded_from.get_or_insert(stored);
        }
        if store.read(SNAPSHOT).map_err(ioe)?.as_deref() != Some(STUB.as_bytes()) {
            store.write_atomic(SNAPSHOT, STUB.as_bytes()).map_err(ioe)?;
        }
        write_entry_if_missing(dir);
        Self::open_from_db(store, log, catalog, seq, report, db)
    }
}

pub fn latest_backup(dir: &Path) -> Option<PathBuf> {
    latest_backup_scanning(dir, MAX_BACKUP_SCAN)
}

/// [`latest_backup`] looking at no more than `scan_cap` entries of the backup folder.
fn latest_backup_scanning(dir: &Path, scan_cap: usize) -> Option<PathBuf> {
    let settings = CatalogSettings::load(dir);
    let root = settings.backup_root(dir);
    let id = settings.library_id.as_deref().filter(|id| !id.is_empty());
    let own_root = root == dir.join(BACKUPS_DIR);
    list_capped(&root, scan_cap)?
        .into_iter()
        .filter(|p| match backup_folder(p, id, own_root) {
            Some(BackupFolder::Scheduled) => true,
            Some(BackupFolder::BeforeUpgrade) => own_root,
            None => false,
        })
        // the newest by the time in its name: a pre-upgrade copy (`before-v…`) sorts by its own time, not after every
        // scheduled backup, so months later the hint names last night's backup, not the copy from the upgrade
        // (issue #1588, entry 5)
        .max_by_key(|p| backup_time(p))
}

/// The time a backup folder's name states, with its `-N` suffix, for ordering (`None` sorts first).
fn backup_time(folder: &Path) -> Option<(String, u32)> {
    let name = folder.file_name()?.to_str()?;
    let stamped = match name.strip_prefix(BEFORE_UPGRADE_PREFIX) {
        Some(rest) => rest.split_once(' ')?.1,
        None => name,
    };
    stamp_order(stamped).map(|(t, n)| (t.to_string(), n))
}

const MAX_BACKUP_SCAN: usize = 100_000;

/// The paths in `root`, at most `cap` of them; a folder with more says so in the log (the rest are not looked at, so
/// the newest backup or the oldest to prune may be among them). `None` if the folder can't be listed.
fn list_capped(root: &Path, cap: usize) -> Option<Vec<PathBuf>> {
    let mut entries = std::fs::read_dir(root).ok()?.filter_map(|e| e.ok().map(|e| e.path()));
    let listed: Vec<PathBuf> = entries.by_ref().take(cap).collect();
    if entries.next().is_some() {
        log::warn!("backups: {} holds more than {cap} entries; only the first {cap} were looked at", root.display());
    }
    Some(listed)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BackupFolder {
    /// Scheduled backup (`<stamp>[-N]`); pruned to `keep`.
    Scheduled,
    /// Pre-upgrade backup (`before-v<N> <stamp>`); never pruned.
    BeforeUpgrade,
}

/// Classify `folder` as a backup of library `id` (`None` if foreign, symlink, or invalid).
pub(crate) fn backup_folder(folder: &Path, id: Option<&str>, own_root: bool) -> Option<BackupFolder> {
    let meta = std::fs::symlink_metadata(folder).ok()?;
    if !meta.is_dir() || !(folder.join(DB_FILE).is_file() || folder.join(SNAPSHOT).is_file()) {
        return None;
    }
    let name = folder.file_name()?.to_str()?;
    if let Some(rest) = name.strip_prefix(BEFORE_UPGRADE_PREFIX) {
        let (version, time) = rest.split_once(' ')?;
        let numbered = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit());
        return (numbered && is_stamp(time)).then_some(BackupFolder::BeforeUpgrade);
    }
    if !is_stamp(name) {
        return None;
    }
    match (backup_library_id(folder), id) {
        (Some(theirs), Some(ours)) if theirs == ours => Some(BackupFolder::Scheduled),
        (None, _) if own_root => Some(BackupFolder::Scheduled),
        _ => None,
    }
}

pub(crate) fn is_stamp(name: &str) -> bool {
    const LEN: usize = "2026-10-10 153005".len();
    let (Some(time), Some(rest)) = (name.get(..LEN), name.get(LEN..)) else { return false };
    let suffix_ok = rest.is_empty() || rest.strip_prefix('-').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    suffix_ok && chrono::NaiveDateTime::parse_from_str(time, "%Y-%m-%d %H%M%S").is_ok()
}

pub(crate) fn stamp_order(name: &str) -> Option<(&str, u32)> {
    const LEN: usize = "2026-10-10 153005".len();
    if !is_stamp(name) {
        return None;
    }
    let (time, rest) = (name.get(..LEN)?, name.get(LEN..)?);
    let n = if rest.is_empty() { 1 } else { rest.strip_prefix('-')?.parse().ok()? };
    Some((time, n))
}

fn backup_library_id(folder: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Named {
        #[serde(rename = "libraryId")]
        library_id: Option<String>,
    }
    // (a backup is read as the store reads files: never through a link, a FIFO or a device, and capped)
    let bytes = crate::safe_file::read_no_follow_max(&folder.join(SETTINGS_FILE), MAX_SETTINGS_BYTES).ok()?;
    let named: Named = serde_json::from_slice(&bytes).ok()?;
    named.library_id.filter(|id| !id.is_empty())
}

/// Return or generate+persist `libraryId` in `catalog-settings.json`.
pub fn ensure_library_id(dir: &Path) -> Result<String> {
    use std::hash::{Hash, Hasher};
    let mut settings = CatalogSettings::load(dir);
    if let Some(id) = settings.library_id.as_ref().filter(|s| !s.is_empty()) {
        return Ok(id.clone());
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    dir.hash(&mut h);
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default().hash(&mut h);
    std::process::id().hash(&mut h);
    let id = format!("{:016x}", h.finish());
    settings.library_id = Some(id.clone());
    settings.save(dir)?;
    Ok(id)
}

pub fn backup_hint(dir: &Path) -> String {
    match latest_backup(dir) {
        Some(b) => format!("The newest backup of this catalog is in {}", b.display()),
        None => format!("No backup of this catalog was found in {}", CatalogSettings::load(dir).backup_root(dir).display()),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsProblem {
    SetAside { kept: String },
    Unreadable { reason: String },
}

/// No settings file of ours is anywhere near this: one larger is not read (never into memory) and is never replaced.
const MAX_SETTINGS_BYTES: u64 = 16 << 20;

/// `Ok(None)`: no such file. `Err((true, _))`: it was read and doesn't parse; `Err((false, _))`: it can't be used as
/// it is (unreadable, not a regular file, or past [`MAX_SETTINGS_BYTES`]) and is left alone.
fn read_settings<T: serde::de::DeserializeOwned>(file: &Path) -> std::result::Result<Option<T>, (bool, String)> {
    use std::io::Read;
    // (a link to the file is followed, as a settings folder kept by a dotfile manager has them; a FIFO or a device
    // would block the read, and a huge file would fill memory)
    match std::fs::metadata(file) {
        Ok(m) if !m.is_file() => return Err((false, format!("{} is not a regular file", file.display()))),
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err((false, e.to_string())),
    }
    let mut bytes = Vec::new();
    match std::fs::File::open(file) {
        Ok(f) => f.take(MAX_SETTINGS_BYTES.saturating_add(1)).read_to_end(&mut bytes).map_err(|e| (false, e.to_string()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err((false, e.to_string())),
    };
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_SETTINGS_BYTES {
        return Err((false, format!("{} is more than {MAX_SETTINGS_BYTES} bytes", file.display())));
    }
    serde_json::from_slice(&bytes).map(Some).map_err(|e| (true, e.to_string()))
}

/// Loads a settings file, moving it aside when it doesn't parse ([`set_aside`]).
fn load_settings<T: serde::de::DeserializeOwned>(file: &Path) -> (Option<T>, Option<SettingsProblem>) {
    match read_settings(file) {
        Ok(v) => (v, None),
        Err((false, reason)) => (None, Some(SettingsProblem::Unreadable { reason })),
        Err((true, err)) => match set_aside(file) {
            Ok(kept) => {
                (None, Some(SettingsProblem::SetAside { kept: kept.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }))
            }
            Err(w) => (None, Some(SettingsProblem::Unreadable { reason: format!("{err}; couldn't be moved aside: {w}") })),
        },
    }
}

/// Writes settings; refuses if existing file is unreadable/unparseable (never overwrites user data with defaults).
fn save_settings<T: serde::de::DeserializeOwned>(file: &Path, body: &[u8]) -> Result<()> {
    if let Err((_, why)) = read_settings::<T>(file) {
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        return Err(CatalogError::Io(format!("{name} couldn't be read ({why}), so it isn't overwritten; repair or remove it, then try again")));
    }
    crate::safe_file::write_atomic(file, body).map_err(ioe)
}

fn set_aside(file: &Path) -> std::io::Result<PathBuf> {
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let base = format!("{name}.corrupt-{}", now_secs());
    for n in 1..100u32 {
        let candidate = file.with_file_name(if n == 1 { base.clone() } else { format!("{base}-{n}") });
        if !candidate.exists() {
            std::fs::rename(file, &candidate)?;
            return Ok(candidate);
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "too many damaged copies already kept"))
}

pub fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

pub(crate) fn stamp(secs: i64) -> String {
    crate::dates::civil(secs).replace('T', " ").replace(':', "")
}

/// Migrate v3 JSON snapshot+log -> v4 `redb` store with backup.
fn migrate_v3(store: Box<dyn Store>, dir: &Path) -> Result<(Box<dyn Store>, CatalogDb, u32, PathBuf)> {
    if let Some(f) = foreign_format(dir) {
        return Err(CatalogError::Foreign(format!("{SNAPSHOT}: format {f:?}")));
    }
    let _running = crate::progress::Running::start(MigrationKind::V3ToV4, dir.display().to_string());
    #[derive(Deserialize)]
    struct Header {
        #[serde(default)]
        version: u32,
    }
    // the header only (the catalog in it is skipped, not built)
    let from =
        crate::safe_file::read_no_follow(&dir.join(SNAPSHOT)).ok().and_then(|b| serde_json::from_slice::<Header>(&b).ok()).map_or(0, |h| h.version);
    // a library a newer build wrote is refused before anything is copied, as the open refuses it (journal.rs: "a newer
    // format is refused, untouched")
    if from > VERSION {
        return Err(CatalogError::Newer(format!("{SNAPSHOT} is catalog format v{from}; this version reads catalog format v{VERSION} and older")));
    }
    if let Some(log) = crate::safe_file::open_regular(&dir.join(LOG), std::fs::OpenOptions::new().read(true)).map_err(ioe)? {
        crate::journal::refuse_newer_records_in(std::io::BufReader::new(log))?;
    }
    // copy first: the v3 files, checked, before anything of the library is written
    let v3_files: Vec<&str> = [SNAPSHOT, LOG].into_iter().chain(state_names()).collect();
    let backup = crate::upgrade_backup::keep_copy(dir, from, VERSION, &v3_files)?;
    crate::progress::phase(MigrationPhase::Reading, 0, 0);
    let (mut j, catalog, rep) = Journal::open_json(store, false)?;
    crate::progress::phase(MigrationPhase::Encoding, 0, catalog.len() as u64);
    if rep.damaged.is_some() {
        log::warn!("catalog: the v3 log was damaged; migrating the state recovered up to op {}", j.seq());
    }
    let seq = j.seq();
    let mut store = j.take_store();
    drop(j);
    let tmp = dir.join(format!("{DB_FILE}.migrating"));
    let _ = std::fs::remove_file(&tmp);
    let t = web_time::Instant::now();
    let mut db = CatalogDb::create(&tmp)?;
    db.checkpoint(&catalog, seq)?;
    drop(db);
    crate::progress::phase(MigrationPhase::Finishing, catalog.len() as u64, catalog.len() as u64);
    std::fs::rename(&tmp, dir.join(DB_FILE)).map_err(ioe)?;
    log::info!(
        "catalog: migrated {} photos to the v4 store in {:.0} ms (v3 files kept in {})",
        catalog.len(),
        t.elapsed().as_secs_f64() * 1e3,
        backup.display()
    );
    // Store holds all ops up to `seq`; clear v3 log and write v4 stub.
    store.write_atomic(SNAPSHOT, STUB.as_bytes()).map_err(ioe)?;
    store.write_atomic(LOG, b"").map_err(ioe)?;
    Ok((store, CatalogDb::open(&dir.join(DB_FILE))?, from, backup))
}

// ---- recent catalogs

/// Legacy `recent-catalogs.json` (issue #871).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RecentCatalogs {
    pub paths: Vec<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<PathBuf>,
    #[serde(default)]
    pub prompt_at_startup: bool,
}

pub const RECENT_MAX: usize = 10;

impl RecentCatalogs {
    pub fn file_in(settings: &Path) -> PathBuf {
        settings.join("recent-catalogs.json")
    }
    pub fn load(file: &Path) -> RecentCatalogs {
        let (r, problem) = RecentCatalogs::load_checked(file);
        if let Some(p) = problem {
            log::warn!("recent catalogs: {p:?}");
        }
        r
    }
    pub fn load_checked(file: &Path) -> (RecentCatalogs, Option<SettingsProblem>) {
        let (r, problem) = load_settings(file);
        (r.unwrap_or_default(), problem)
    }
    pub fn save(&self, file: &Path) -> Result<()> {
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(ioe)?;
        }
        let body = serde_json::to_vec_pretty(self).map_err(|e| CatalogError::Io(e.to_string()))?;
        save_settings::<RecentCatalogs>(file, &body)
    }
    pub fn touch(&mut self, path: &Path) {
        self.paths.retain(|p| p != path);
        self.paths.insert(0, path.to_path_buf());
        self.paths.truncate(RECENT_MAX);
    }
    pub fn remove(&mut self, path: &Path) {
        self.paths.retain(|p| p != path);
    }
    pub fn existing(&self) -> Vec<PathBuf> {
        self.paths.iter().filter(|p| p.exists()).cloned().collect()
    }
    pub fn startup(&self, alt_held: bool) -> Option<PathBuf> {
        if alt_held || self.prompt_at_startup {
            return None;
        }
        self.default.clone().filter(|p| p.exists()).or_else(|| self.existing().into_iter().next())
    }
}

// ---- backup, integrity, optimise

/// When to back up (checked on exit, as Lightroom does).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BackupSchedule {
    Never,
    EveryExit,
    Daily,
    #[default]
    Weekly,
    Monthly,
}

impl BackupSchedule {
    fn interval_secs(self) -> Option<i64> {
        match self {
            BackupSchedule::Never => None,
            BackupSchedule::EveryExit => Some(0),
            BackupSchedule::Daily => Some(86_400),
            BackupSchedule::Weekly => Some(7 * 86_400),
            BackupSchedule::Monthly => Some(30 * 86_400),
        }
    }
}

/// `catalog-settings.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CatalogSettings {
    pub backup: BackupSchedule,
    pub backup_dir: Option<PathBuf>,
    /// 0 = keep all.
    pub keep_backups: usize,
    pub last_backup: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backup_mark: Option<String>,
    pub test_integrity: bool,
    pub optimize: bool,
    /// Treat sidecar JPEGs as raw companions rather than separate photos (issue #1692; default true).
    pub raw_jpeg_companions: bool,
    /// Opaque preview settings owned by `lcc_engine`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previews: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub library_id: Option<String>,
    /// How this catalog's windows were last left (Primary and Secondary Display size, place, screen mode), to reopen
    /// them so. Interface-owned, kept opaque (any JSON reads, so a value of another shape never costs other settings).
    /// Here, not in the library's `prefs.json` that [`Journal::backup_mark`] reads: a moved window is not a change to
    /// back up.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows: Option<serde_json::Value>,
}

impl Default for CatalogSettings {
    fn default() -> Self {
        CatalogSettings { raw_jpeg_companions: true, ..CatalogSettings::empty() }
    }
}

impl CatalogSettings {
    fn empty() -> Self {
        CatalogSettings {
            backup: BackupSchedule::default(),
            backup_dir: None,
            keep_backups: 0,
            last_backup: None,
            backup_mark: None,
            test_integrity: false,
            optimize: false,
            previews: None,
            library_id: None,
            raw_jpeg_companions: false,
            windows: None,
        }
    }

    pub fn load(dir: &Path) -> CatalogSettings {
        match read_settings(&dir.join(SETTINGS_FILE)) {
            Ok(s) => s.unwrap_or_else(CatalogSettings::new_library),
            Err((_, why)) => {
                log::warn!("catalog settings: {SETTINGS_FILE} can't be used ({why}); the defaults stand in");
                CatalogSettings::new_library()
            }
        }
    }

    pub fn new_library() -> CatalogSettings {
        CatalogSettings { keep_backups: 10, test_integrity: true, raw_jpeg_companions: true, ..CatalogSettings::default() }
    }

    pub fn load_checked(dir: &Path) -> (CatalogSettings, Option<SettingsProblem>) {
        let (s, problem) = load_settings(&dir.join(SETTINGS_FILE));
        (s.unwrap_or_else(CatalogSettings::new_library), problem)
    }
    pub fn save(&self, dir: &Path) -> Result<()> {
        let body = serde_json::to_vec_pretty(self).map_err(|e| CatalogError::Io(e.to_string()))?;
        save_settings::<CatalogSettings>(&dir.join(SETTINGS_FILE), &body)
    }
    pub fn backup_due(&self, now: i64) -> bool {
        match (self.backup.interval_secs(), self.last_backup) {
            (None, _) => false,
            (Some(_), None) => true,
            // a last backup in the future (a clock that was wrong once) is due: waiting for real time to pass it would
            // skip every backup until then; the backup rewrites `last_backup`
            (Some(every), Some(last)) => last > now || now.saturating_sub(last) >= every,
        }
    }
    pub fn backup_wanted(&self, now: i64, mark: Option<&str>) -> bool {
        self.backup_due(now) && (mark.is_none() || self.backup_mark.as_deref() != mark)
    }
    pub fn backup_root(&self, dir: &Path) -> PathBuf {
        self.backup_dir.clone().unwrap_or_else(|| dir.join(BACKUPS_DIR))
    }
}

/// A state file larger than this counts by its size in [`Journal::backup_mark`] (ours are far smaller).
const MAX_MARKED_FILE: u64 = 256 << 20;

/// Stable 64-bit FNV-1a hash for `Journal::backup_mark`.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Self {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for b in bytes {
            self.0 = (self.0 ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
        }
    }
}

/// Mix the file at `path` into `h`: its bytes, or (a file past `max`, or one that can't be read) its size; `absent`
/// when there is none. The file is opened as the store opens it, never through a link, a FIFO or a device (which would
/// block the quit that asks for the mark): what is there but is not a regular file counts as a fixed `!`.
fn mix_file(h: &mut Fnv, path: &Path, max: u64, absent: &[u8]) {
    use std::io::Read;
    let file = match crate::safe_file::open_regular(path, std::fs::OpenOptions::new().read(true)) {
        Ok(Some(f)) => f,
        Ok(None) => return h.write(absent),
        Err(_) => return h.write(b"!"),
    };
    let len = file.metadata().map_or(0, |m| m.len());
    let mut bytes = Vec::new();
    if len <= max && file.take(max).read_to_end(&mut bytes).is_ok() {
        h.write(&bytes);
    } else {
        h.write(&len.to_le_bytes());
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IntegrityReport {
    pub store_ok: bool,
    pub stored_photos: u64,
    pub photos: u64,
    pub dangling_refs: usize,
    /// Records of the store the load could not read (of any kind: photos, collections, stacks, previews), as counted
    /// when the library opened. They are left out of what the library shows and kept as they are in the store.
    pub unreadable_records: usize,
}

impl IntegrityReport {
    /// The store and the catalog in memory hold together. Not about unreadable records ([`Self::unreadable_records`]):
    /// the backup's integrity test goes by this, and counting them here would stop the backup of a library whose only
    /// damage is a collection or a stack it can't read, which is the library that most needs one.
    pub fn ok(&self) -> bool {
        self.store_ok && self.stored_photos == self.photos && self.dangling_refs == 0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OptimizeReport {
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub ms: f64,
}

fn no_db() -> CatalogError {
    CatalogError::Invalid("this library has no v4 store (memory or web library)".into())
}

fn file_len(p: &Path) -> u64 {
    std::fs::metadata(p).map_or(0, |m| m.len())
}

impl Journal {
    fn db_dir(&self) -> Result<PathBuf> {
        let db = self.db.as_ref().ok_or_else(no_db)?;
        db.path().parent().map(Path::to_path_buf).ok_or_else(no_db)
    }

    /// Checkpoint, then test the store's integrity and the catalog's references.
    pub fn check_integrity(&mut self, catalog: &Catalog) -> Result<IntegrityReport> {
        self.snapshot(catalog)?;
        let db = self.db.as_mut().ok_or_else(no_db)?;
        let store_ok = db.check_integrity()?;
        let stored_photos = db.photo_count()?;
        let dangling_refs = catalog
            .albums()
            .flat_map(|a| a.photos.iter())
            .chain(catalog.stacks().flat_map(|s| s.photos.iter()))
            .filter(|id| catalog.photo(**id).is_none())
            .count();
        let unreadable_records = db.unreadable();
        Ok(IntegrityReport { store_ok, stored_photos, photos: catalog.len() as u64, dangling_refs, unreadable_records })
    }

    /// Optimise: rewrite the store from `catalog` (drops develop settings nothing uses, rebuilds
    /// every index) and compact it.
    pub fn optimize(&mut self, catalog: &Catalog) -> Result<OptimizeReport> {
        let t = web_time::Instant::now();
        self.snapshot(catalog)?;
        let seq = self.seq();
        let db = self.db.as_mut().ok_or_else(no_db)?;
        let path = db.path().to_path_buf();
        let before = file_len(&path);
        // on an error the old store is intact and still matches the baseline
        db.rewrite(catalog, seq)?;
        let _ = db.compact();
        Ok(OptimizeReport { bytes_before: before, bytes_after: file_len(&path), ms: t.elapsed().as_secs_f64() * 1e3 })
    }

    /// Stable mark of the log's `seq` and the files of [`MARKED_STATE_FILES`], to detect changes since the last backup.
    pub fn backup_mark(&self) -> Result<String> {
        let dir = self.db_dir()?;
        let mut h = Fnv::default();
        h.write(&self.seq().to_le_bytes());
        for (name, absent) in MARKED_STATE_FILES {
            mix_file(&mut h, &dir.join(name), MAX_MARKED_FILE, absent);
        }
        Ok(format!("{}:{:016x}", self.seq(), h.0))
    }

    /// Backup catalog to `root/<stamp>[-N]/`, verify integrity, and prune to `keep` (0 = keep all).
    pub fn backup(&mut self, catalog: &Catalog, root: &Path, keep: usize) -> Result<PathBuf> {
        self.snapshot(catalog)?;
        let dir = self.db_dir()?;
        let mark = self.backup_mark().ok();
        let id = ensure_library_id(&dir)?;
        std::fs::create_dir_all(root).map_err(ioe)?;
        remove_stale_partials(root, &id);
        let (staging, dest) = new_backup_folder(root, &stamp(now_secs()), &id)?;
        // (everything of the library: its catalog, settings, entry file and what the app keeps beside them, so a
        // restore brings back the presets, people and profiles too)
        let files = crate::upgrade_backup::with_entry_and_settings(&dir, &files_to_keep());
        // each file synced and read back, and the folder synced: older backups are pruned, and the
        // restore hint names this one, only once it is on disk whole. It is built under a hidden `.partial` name that
        // no backup listing takes for a backup, and takes its own only by the rename at the end: a crash or power
        // loss part-way leaves nothing that looks like the newest backup. A backup that fails is removed.
        let made = crate::upgrade_backup::copy_synced(&dir, &staging, &files).map_err(|e| CatalogError::Io(e.to_string())).and_then(|()| {
            #[cfg(test)]
            after_copy(&staging);
            let mut copy = CatalogDb::open(&staging.join(DB_FILE))?;
            if !copy.check_integrity()? {
                return Err(CatalogError::Corrupt(format!("the backup in {} failed its integrity test", dest.display())));
            }
            drop(copy);
            #[cfg(test)]
            before_publish(&staging);
            std::fs::rename(&staging, &dest).map_err(ioe)
        });
        if let Err(e) = made {
            if let Err(rm) = std::fs::remove_dir_all(&staging) {
                log::warn!("catalog: can't remove the failed backup {}: {rm}", staging.display());
            }
            return Err(e);
        }
        // The new backup is whole; the older ones go only once its name is durable (a power cut before that could
        // otherwise leave neither). A folder that can't be flushed keeps them until the next backup. Pruning does not
        // wait for the settings below: a settings file that can't be saved must not make every attempt add a copy that
        // is never pruned.
        match crate::safe_file::try_sync_dir(root) {
            Ok(()) if keep > 0 => prune_backups(root, keep, &id, root == dir.join(BACKUPS_DIR)),
            Ok(()) => {}
            Err(e) => log::warn!("catalog: the backup folder {} couldn't be flushed ({e}); older backups are kept for now", root.display()),
        }
        let mut settings = CatalogSettings::load(&dir);
        settings.last_backup = Some(now_secs());
        settings.backup_mark = mark;
        settings.save(&dir).map_err(|e| {
            CatalogError::Io(format!(
                "the backup was made, in {}, but the settings that say when it was made could not be saved, so the next one is due again: {e}",
                dest.display()
            ))
        })?;
        Ok(dest)
    }

    pub fn backup_if_due(&mut self, catalog: &Catalog) -> Result<Option<PathBuf>> {
        let dir = self.db_dir()?;
        let s = CatalogSettings::load(&dir);
        if !s.backup_wanted(now_secs(), self.backup_mark().ok().as_deref()) {
            return Ok(None);
        }
        if s.test_integrity {
            let r = self.check_integrity(catalog)?;
            if !r.ok() {
                return Err(CatalogError::Corrupt(format!("integrity test failed before the backup: {r:?}")));
            }
        }
        let out = self.backup(catalog, &s.backup_root(&dir), s.keep_backups)?;
        // (not over records the load could not read: the optimise would delete them, and the backup
        // is made; the user was told when the library opened)
        let unreadable = self.db.as_ref().map_or(0, CatalogDb::unreadable);
        if s.optimize && unreadable > 0 {
            log::warn!("catalog: optimise after the backup left out: {unreadable} records in the store could not be read");
        } else if s.optimize {
            self.optimize(catalog)?;
        }
        Ok(Some(out))
    }
}

const PARTIAL_SUFFIX: &str = ".partial";

/// `id` as one path component: a libraryId is read from a settings file anyone can edit, so a `/`, a `..` or a very long
/// one must not decide where a backup is built (or make it fail).
fn id_component(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).take(64).collect()
}

/// The hidden folder a backup of library `id` is built in until it is whole: `.<name>.<id>.partial`.
fn partial_name(name: &str, id: &str) -> String {
    format!(".{name}.{}{PARTIAL_SUFFIX}", id_component(id))
}

/// Remove the unfinished backups of library `id` a crash or power loss left in `root` (another library's, in a
/// backup folder they share, are not ours to remove).
fn remove_stale_partials(root: &Path, id: &str) {
    let ours = format!(".{}{PARTIAL_SUFFIX}", id_component(id));
    for p in list_capped(root, MAX_BACKUP_SCAN).unwrap_or_default() {
        let is_ours = p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with('.') && n.ends_with(&ours));
        if is_ours && std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            match std::fs::remove_dir_all(&p) {
                Ok(()) => log::info!("backups: removed the unfinished backup {}", p.display()),
                Err(e) => log::warn!("backups: can't remove the unfinished backup {}: {e}", p.display()),
            }
        }
    }
}

#[cfg(test)]
thread_local! {
    /// Test hook: called with the staging folder of a backup whose copy is whole, just before it is published.
    pub(crate) static BEFORE_PUBLISH: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn before_publish(staging: &Path) {
    BEFORE_PUBLISH.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(staging);
        }
    });
}

#[cfg(test)]
thread_local! {
    /// Test hook: called with the staging folder of a backup just after its files were copied, before the copy is opened
    /// and tested.
    pub(crate) static AFTER_COPY: std::cell::RefCell<Option<Box<dyn Fn(&Path)>>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn after_copy(staging: &Path) {
    AFTER_COPY.with(|h| {
        if let Some(f) = h.borrow().as_ref() {
            f(staging);
        }
    });
}

/// Reserve a unique `root/<time>[-N]` name sorting after all existing backups for `time`: returns the hidden folder
/// to build the backup in and the name it takes when it is whole.
fn new_backup_folder(root: &Path, time: &str, id: &str) -> Result<(PathBuf, PathBuf)> {
    let first = list_capped(root, MAX_BACKUP_SCAN)
        .unwrap_or_default()
        .iter()
        .filter_map(|p| p.file_name().and_then(|n| n.to_str()).and_then(stamp_order).filter(|(t, _)| *t == time).map(|(_, n)| n))
        .max()
        .map_or(1, |n| n.saturating_add(1));
    for n in first..first.saturating_add(1000) {
        let name = if n == 1 { time.to_string() } else { format!("{time}-{n}") };
        let dest = root.join(&name);
        let staging = root.join(partial_name(&name, id));
        if dest.exists() {
            continue;
        }
        match std::fs::create_dir(&staging) {
            Ok(()) => return Ok((staging, dest)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(CatalogError::Io(format!("backup folder {}: {e}", staging.display()))),
        }
    }
    Err(CatalogError::Io(format!("no free backup folder name for {time} in {}", root.display())))
}

/// Delete oldest scheduled backups of `id` beyond `keep`; leaves pre-upgrade and foreign backups untouched.
fn prune_backups(root: &Path, keep: usize, id: &str, own_root: bool) {
    prune_backups_scanning(root, keep, id, own_root, MAX_BACKUP_SCAN);
}

/// [`prune_backups`] looking at no more than `scan_cap` entries of the backup folder.
fn prune_backups_scanning(root: &Path, keep: usize, id: &str, own_root: bool, scan_cap: usize) {
    let Some(listed) = list_capped(root, scan_cap) else { return };
    let mut dirs: Vec<PathBuf> = listed.into_iter().filter(|p| backup_folder(p, Some(id), own_root) == Some(BackupFolder::Scheduled)).collect();
    // oldest first: by time, then by the `-<n>` of backups made in one second (`-10` after `-9`)
    dirs.sort_by_cached_key(|p| p.file_name().and_then(|n| n.to_str()).and_then(stamp_order).map(|(t, n)| (t.to_string(), n)));
    let excess = dirs.len().saturating_sub(keep);
    for d in dirs.into_iter().take(excess) {
        if let Err(e) = std::fs::remove_dir_all(&d) {
            log::warn!("catalog: can't remove old backup {}: {e}", d.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_v4::{Scratch, fill, older_store};

    fn open(dir: &Path) -> (Journal, Catalog, LoadReport) {
        Journal::open(Box::new(FsStore::open(dir).unwrap())).unwrap()
    }

    fn library(tag: &str) -> (Scratch, PathBuf, Journal, Catalog) {
        let s = Scratch::new(tag);
        let dir = s.path().join("lib");
        std::fs::create_dir_all(&dir).unwrap();
        let (mut j, mut c, _) = open(&dir);
        fill(&mut j, &mut c, 3);
        (s, dir, j, c)
    }

    /// A distinct body for each state file (and a folder of them), so a copy that mixes them up is caught.
    fn write_state_files(dir: &Path) {
        for (i, name) in LIBRARY_STATE_FILES.iter().enumerate() {
            std::fs::write(dir.join(name), format!("{{\"file\":{i}}}")).unwrap();
        }
        for name in LIBRARY_STATE_FOLDERS {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("warm.cube"), b"LUT_3D_SIZE 2\n").unwrap();
            std::fs::write(dir.join(name).join("cool.cube"), b"LUT_3D_SIZE 3\n").unwrap();
        }
    }

    fn assert_state_files_in(folder: &Path) {
        for (i, name) in LIBRARY_STATE_FILES.iter().enumerate() {
            let kept = std::fs::read(folder.join(name)).unwrap_or_else(|e| panic!("{name} is not in {}: {e}", folder.display()));
            assert_eq!(kept, format!("{{\"file\":{i}}}").into_bytes(), "{name}");
        }
        for name in LIBRARY_STATE_FOLDERS {
            assert_eq!(std::fs::read(folder.join(name).join("warm.cube")).unwrap(), b"LUT_3D_SIZE 2\n", "{name}/warm.cube");
            assert_eq!(std::fs::read(folder.join(name).join("cool.cube")).unwrap(), b"LUT_3D_SIZE 3\n", "{name}/cool.cube");
        }
    }

    // ---- #001 / #104: one list of the library's files

    #[test]
    fn a_backup_holds_everything_the_app_keeps_in_the_library_folder() {
        let (_s, dir, mut j, c) = library("k3-backup-files");
        write_state_files(&dir);
        let root = dir.join(BACKUPS_DIR);
        let made = j.backup(&c, &root, 0).unwrap();
        assert_state_files_in(&made);
        for f in STORE_FILES.iter().chain([&SETTINGS_FILE]) {
            assert!(made.join(f).is_file(), "{f}");
        }
        assert!(find_entry(&made).is_some(), "the entry file");
    }

    #[test]
    fn the_copy_kept_before_an_upgrade_holds_them_too() {
        let s = older_store("k3-upgrade-files", Some("11"));
        write_state_files(s.path());
        let (_j, _c, report) = open(s.path());
        assert_state_files_in(&report.upgrade_backup.expect("an older store is kept before it is upgraded"));
    }

    #[test]
    fn the_marked_files_are_among_the_files_kept() {
        for (f, _) in MARKED_STATE_FILES {
            assert!(LIBRARY_STATE_FILES.contains(&f), "{f} marks a change but is not kept");
        }
    }

    #[test]
    fn a_presets_only_change_marks_the_library_as_changed_and_a_folder_poll_does_not() {
        let (_s, dir, j, _c) = library("k3-mark");
        let before = j.backup_mark().unwrap();
        std::fs::write(dir.join("folder-stamps.json"), b"{\"polled\":1}").unwrap();
        assert_eq!(j.backup_mark().unwrap(), before, "a folder poll is not the user's work");
        std::fs::write(dir.join("presets.json"), b"{\"user\":[]}").unwrap();
        let with_presets = j.backup_mark().unwrap();
        assert_ne!(with_presets, before, "presets are the user's work");
        std::fs::write(dir.join("presets.json"), b"{\"user\":[{}]}").unwrap();
        assert_ne!(j.backup_mark().unwrap(), with_presets);
        std::fs::write(dir.join("prefs.json"), b"{}").unwrap();
        assert_ne!(j.backup_mark().unwrap(), with_presets, "and so are the prefs");
    }

    #[test]
    fn a_state_file_past_the_cap_counts_by_its_size() {
        let dir = Scratch::new("k3-mix");
        let f = dir.path().join("prefs.json");
        let mark = |max: u64, bytes: &[u8]| {
            std::fs::write(&f, bytes).unwrap();
            let mut h = Fnv::default();
            mix_file(&mut h, &f, max, b"-");
            h.0
        };
        // at the cap the bytes count; one over, only the size does
        assert_ne!(mark(4, b"abcd"), mark(4, b"abce"), "at the cap: the bytes");
        assert_eq!(mark(4, b"abcde"), mark(4, b"abcdf"), "one over: the size");
        assert_ne!(mark(4, b"abcde"), mark(4, b"abcdef"), "one over: different sizes differ");
        let mut gone = Fnv::default();
        mix_file(&mut gone, &dir.path().join("none.json"), 4, b"-");
        assert_ne!(gone.0, Fnv::default().0, "a missing file is marked, so deleting it is a change");
    }

    // ---- #011: a backup is whole or not there

    #[test]
    fn a_backup_being_copied_is_not_a_backup_until_it_is_whole() {
        let (_s, dir, mut j, c) = library("k3-staging");
        let root = dir.join(BACKUPS_DIR);
        let seen = std::rc::Rc::new(std::cell::RefCell::new(None));
        let (spy, lib) = (seen.clone(), dir.clone());
        BEFORE_PUBLISH.with(|h| {
            *h.borrow_mut() = Some(Box::new(move |staging: &Path| {
                let hidden = staging.file_name().unwrap().to_string_lossy().starts_with('.');
                *spy.borrow_mut() = Some((hidden, staging.join(DB_FILE).is_file(), latest_backup(&lib)));
            }))
        });
        let made = j.backup(&c, &root, 0);
        BEFORE_PUBLISH.with(|h| *h.borrow_mut() = None);
        let made = made.unwrap();
        let (hidden, copied, newest) = seen.borrow_mut().take().expect("the hook ran");
        assert!(hidden && copied, "the copy is built under a hidden name");
        assert_eq!(newest, None, "and nothing names it the newest backup meanwhile");
        assert_eq!(latest_backup(&dir), Some(made.clone()));
        let left: Vec<_> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![made.file_name().unwrap().to_owned()], "no staging folder is left");
    }

    #[test]
    fn a_torn_backup_a_crash_left_behind_is_not_counted_and_is_cleaned_up() {
        let (_s, dir, mut j, c) = library("k3-torn");
        let root = dir.join(BACKUPS_DIR);
        let first = j.backup(&c, &root, 1).unwrap();
        let id = ensure_library_id(&dir).unwrap();
        // what a kill part-way through a copy leaves: a truncated store, the settings not reached
        let torn = root.join(partial_name("2999-01-01 000000", &id));
        std::fs::create_dir_all(&torn).unwrap();
        std::fs::write(torn.join(DB_FILE), b"torn").unwrap();
        // another library's unfinished backup in a shared folder is not ours to remove
        let theirs = root.join(partial_name("2999-01-01 000000", "ffffffffffffffff"));
        std::fs::create_dir_all(&theirs).unwrap();
        assert_eq!(latest_backup(&dir), Some(first.clone()), "the torn copy is not the newest backup");
        let second = j.backup(&c, &root, 1).unwrap();
        assert!(!torn.exists(), "the next backup removes it");
        assert!(theirs.exists(), "another library's is left");
        assert!(second.exists() && !first.exists(), "and it was not counted toward the backups kept");
    }

    // ---- #001 / #070 / #071 / #174: what the app keeps in a library folder is classified, once

    /// Every list is one table: a name is kept, left out for a reason, or unknown, and a restore needs the first.
    #[test]
    fn a_name_in_the_library_folder_is_kept_left_out_with_a_reason_or_unknown() {
        for name in LIBRARY_STATE_FILES.iter().chain(&LIBRARY_STATE_FOLDERS).chain(&STORE_FILES).chain([&SETTINGS_FILE]) {
            assert_eq!(library_entry(name), LibraryEntry::Kept, "{name}");
        }
        assert_eq!(
            library_entry(&format!("My Library.{}", lcc_brand::CATALOG_EXT)),
            LibraryEntry::Kept,
            "the entry file, whatever the library is called"
        );
        for (pattern, why) in LIBRARY_NOT_KEPT {
            assert!(!why.is_empty(), "{pattern}: a name left out says why");
            let sample = pattern.replace('*', "x");
            assert_eq!(library_entry(&sample), LibraryEntry::NotKept(why), "{sample}");
        }
        // what the engine writes that is the user's work, and what it only caches, by name
        for kept in ["people.json", "concepts.json", "publish.json", "Profiles"] {
            assert_eq!(library_entry(kept), LibraryEntry::Kept, "{kept}");
        }
        for left_out in ["view.json", "thumbs", "face-embeddings-clip.bin", "ml-embeddings-a.bin", "catalog.lock", "catalog.redb.rewrite"] {
            assert!(matches!(library_entry(left_out), LibraryEntry::NotKept(_)), "{left_out}");
        }
        // a name nobody classified is unknown, never kept or left out by default (and the spelling is exact)
        for unknown in ["mystery.json", "profiles", "People.json", "people.json.bak", "", "face-embeddings.bin"] {
            assert_eq!(library_entry(unknown), LibraryEntry::Unknown, "{unknown:?}");
        }
    }

    /// No pattern of what is left out can match a name that is kept, so the order of the checks decides nothing.
    #[test]
    fn nothing_kept_is_matched_by_a_pattern_of_what_is_left_out() {
        for kept in files_to_keep().into_iter().chain([SETTINGS_FILE]) {
            for (pattern, _) in LIBRARY_NOT_KEPT {
                assert!(!name_matches(pattern, kept), "{pattern} matches {kept}");
            }
        }
    }

    /// `*` is any text, also none; the text before the first and after the last never share a character.
    #[test]
    fn a_star_matches_any_text_and_the_ends_never_overlap() {
        assert!(name_matches("a*b", "ab"), "none between");
        assert!(name_matches("a*b", "axxb"), "some between");
        assert!(!name_matches("a*b", "a"), "one below: no end");
        assert!(!name_matches("a*b", "b"), "one below: no start");
        assert!(!name_matches("ab*ba", "aba"), "the ends would share the middle a");
        assert!(name_matches("ab*ba", "abba"), "at the length where they just meet");
        assert!(name_matches("ab*ba", "abxba"), "one above");
        assert!(name_matches("*.corrupt-*", "x.corrupt-"), "two stars, the last empty");
        assert!(!name_matches("*.corrupt-*", "x.corrupt"), "the middle piece is needed");
        assert!(name_matches("a*b*c", "abc") && name_matches("a*b*c", "aXbYc") && !name_matches("a*b*c", "acb"), "pieces in order");
        assert!(name_matches("exact", "exact") && !name_matches("exact", "exact2") && !name_matches("exact", "exac"), "no star: equal");
        assert!(!name_matches("exact", ""), "an empty name");
    }

    /// A restore needs every kept name, folder or file; a library that has none of the optional ones is backed up as
    /// it always was, without them.
    #[test]
    fn a_library_without_the_optional_state_is_backed_up_without_it() {
        let (_s, dir, mut j, c) = library("k3-backup-absent");
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        for name in LIBRARY_STATE_FILES.iter().chain(&LIBRARY_STATE_FOLDERS) {
            assert!(!made.join(name).exists(), "{name} was not there to keep");
        }
        assert!(made.join(DB_FILE).is_file());
    }

    /// What a backup holds is all `Kept`: files left out of copies are not in one, whatever sits in the library folder.
    #[test]
    fn a_backup_holds_only_what_is_kept() {
        let (_s, dir, mut j, c) = library("k3-backup-only-kept");
        write_state_files(&dir);
        for left_out in ["view.json", "face-scanned.bin", "background-skipped.json", "import-finishing.json", "mystery.json"] {
            std::fs::write(dir.join(left_out), b"x").unwrap();
        }
        std::fs::create_dir_all(dir.join("thumbs")).unwrap();
        std::fs::write(dir.join("thumbs").join("a.jpg"), b"x").unwrap();
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        let held: Vec<String> = std::fs::read_dir(&made).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(held.len() > LIBRARY_STATE_FILES.len(), "{held:?}");
        for name in &held {
            assert_eq!(library_entry(name), LibraryEntry::Kept, "{name} is in the backup");
        }
    }

    /// The v3 migration's own copy goes through the same list as the pre-upgrade copy of a v4 store.
    #[test]
    fn the_copy_kept_before_a_v3_migration_holds_the_state_files_too() {
        let s = Scratch::new("k3-v3-state");
        let snap = format!("{{\"format\":\"lcc-catalog\",\"version\":3,\"seq\":0,\"catalog\":{}}}\n", Catalog::new().to_snapshot());
        std::fs::write(s.path().join(SNAPSHOT), &snap).unwrap();
        write_state_files(s.path());
        assert!(needs_migration(s.path()));
        assert!(migrate(s.path()).unwrap());
        let copies: Vec<PathBuf> = std::fs::read_dir(s.path().join(BACKUPS_DIR))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(BEFORE_UPGRADE_PREFIX))
            .collect();
        assert_eq!(copies.len(), 1, "{copies:?}");
        assert_state_files_in(&copies[0]);
        assert_eq!(std::fs::read_to_string(copies[0].join(SNAPSHOT)).unwrap(), snap, "and the v3 snapshot as it was");
    }

    /// A change to the user's own work marks the library changed, and the new files do (the folder poll does not).
    #[test]
    fn people_concepts_and_publish_changes_mark_the_library_as_changed() {
        let (_s, dir, j, _c) = library("k3-mark-new");
        let mut last = j.backup_mark().unwrap();
        for name in ["people.json", "concepts.json", "publish.json"] {
            std::fs::write(dir.join(name), b"{\"a\":1}").unwrap();
            let marked = j.backup_mark().unwrap();
            assert_ne!(marked, last, "{name} appears");
            std::fs::write(dir.join(name), b"{\"a\":2}").unwrap();
            assert_ne!(j.backup_mark().unwrap(), marked, "{name} changes");
            last = j.backup_mark().unwrap();
        }
    }

    /// A library that has none of the new files is marked exactly as before they were kept (no backup is asked for
    /// because a build learned about them): a missing `prefs.json` adds `-`, any other missing file nothing.
    #[test]
    fn a_library_without_the_newer_files_is_marked_as_it_was() {
        let (_s, dir, j, _c) = library("k3-mark-same");
        let expected = |parts: &[&[u8]]| {
            let mut h = Fnv::default();
            h.write(&j.seq().to_le_bytes());
            parts.iter().for_each(|p| h.write(p));
            format!("{}:{:016x}", j.seq(), h.0)
        };
        assert_eq!(j.backup_mark().unwrap(), expected(&[b"-"]), "nothing there");
        std::fs::write(dir.join("prefs.json"), b"{}").unwrap();
        assert_eq!(j.backup_mark().unwrap(), expected(&[b"{}"]), "prefs only");
        std::fs::write(dir.join("presets.json"), b"{\"user\":[]}").unwrap();
        assert_eq!(j.backup_mark().unwrap(), expected(&[b"{}", b"{\"user\":[]}"]), "prefs and presets");
    }

    /// A FIFO, a link or a folder where a marked file belongs is not read (the quit that asks for the mark would block),
    /// and counts as what it is: neither as absent nor as the file.
    #[cfg(unix)]
    #[test]
    fn a_fifo_or_link_named_as_a_marked_file_is_not_read_for_the_mark() {
        let s = Scratch::new("k3-mark-fifo");
        let mark = |path: PathBuf| {
            within_five_seconds(move || {
                let mut h = Fnv::default();
                mix_file(&mut h, &path, 1 << 20, b"-");
                h.0
            })
        };
        let absent = mark(s.path().join("none"));
        assert_eq!(absent, mark(s.path().join("none2")), "a missing file adds its absent token, whatever its name");
        let fifo_at = s.path().join("prefs.json");
        if !fifo(&fifo_at) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let blocked = mark(fifo_at);
        assert_ne!(blocked, absent, "a FIFO is there, not absent");
        let target = s.path().join("real.json");
        std::fs::write(&target, b"{}").unwrap();
        let link = s.path().join("presets.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert_eq!(mark(link), blocked, "a link is not read through, as the store does not read through one");
        std::fs::create_dir(s.path().join("people.json")).unwrap();
        assert_eq!(mark(s.path().join("people.json")), blocked, "nor is a folder");
    }

    // ---- #020 / #031 / #175 / #177: the order and the gates of a backup

    fn scheduled_in(root: &Path) -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir() && !p.file_name().unwrap().to_string_lossy().starts_with('.'))
            .collect();
        v.sort();
        v
    }

    /// A backup that is made but whose settings can't be saved is reported as that, names its folder, and is pruned
    /// like any other: a settings file that never saves must not make every attempt add a copy nothing removes.
    #[test]
    fn a_backup_whose_settings_cannot_be_saved_says_so_and_still_prunes() {
        let (_s, dir, mut j, c) = library("k3-settings-unsaved");
        let root = dir.join(BACKUPS_DIR);
        let older = j.backup(&c, &root, 1).unwrap();
        let file = dir.join(SETTINGS_FILE);
        let garbage = b"{ not json".to_vec();
        BEFORE_PUBLISH.with(|h| {
            let (file, garbage) = (file.clone(), garbage.clone());
            *h.borrow_mut() = Some(Box::new(move |_| std::fs::write(&file, &garbage).unwrap()));
        });
        let made = j.backup(&c, &root, 1);
        BEFORE_PUBLISH.with(|h| *h.borrow_mut() = None);
        let e = made.expect_err("the settings could not be saved").to_string();
        let left = scheduled_in(&root);
        assert_eq!(left.len(), 1, "the older backup is pruned though the settings failed: {left:?}");
        assert!(!older.exists());
        assert!(e.contains("the backup was made") && e.contains(&left[0].display().to_string()), "names the backup that was made: {e}");
        assert_eq!(std::fs::read(&file).unwrap(), garbage, "a settings file that can't be read is not overwritten");
        assert!(left[0].join(DB_FILE).is_file(), "and the backup is whole");
    }

    /// The older backups go only once the new one's name is durable: a folder that can't be flushed keeps them.
    #[test]
    fn a_backup_folder_that_cannot_be_flushed_keeps_the_older_backups() {
        let (_s, dir, mut j, c) = library("k3-unflushed-root");
        let root = dir.join(BACKUPS_DIR);
        let first = j.backup(&c, &root, 1).unwrap();
        let guard = crate::safe_file::fail_dir_syncs();
        let second = j.backup(&c, &root, 1);
        drop(guard);
        let second = second.expect("the backup itself was made");
        assert!(first.exists() && second.exists(), "nothing is pruned on a rename that may not survive a power cut");
        let third = j.backup(&c, &root, 1).unwrap();
        assert_eq!(scheduled_in(&root), vec![third], "flushed again: pruned to `keep`");
    }

    /// The rename is followed by a sync of the backup folder, and the older backups wait for it (the order a power cut
    /// relies on): the folder is synced after the copy was made whole, not before.
    #[test]
    fn the_backup_folder_is_synced_after_the_rename() {
        use crate::safe_file::trace::{self, Step};
        let (_s, dir, mut j, c) = library("k3-sync-root");
        let root = dir.join(BACKUPS_DIR);
        let count = |root: &Path| trace::under(root).into_iter().filter(|s| *s == Step::SyncDir).count();
        let at_publish = std::rc::Rc::new(std::cell::Cell::new(usize::MAX));
        let (spy, r) = (at_publish.clone(), root.clone());
        BEFORE_PUBLISH.with(|h| *h.borrow_mut() = Some(Box::new(move |_| spy.set(count(&r)))));
        let made = j.backup(&c, &root, 0);
        BEFORE_PUBLISH.with(|h| *h.borrow_mut() = None);
        made.unwrap();
        assert!(at_publish.get() >= 1, "the staging folder was synced as the files were copied");
        assert_eq!(count(&root), at_publish.get() + 1, "and the backup folder once more, after the rename");
    }

    /// Flip bytes of the staged store at a place where it still opens but its integrity test fails.
    fn damage_staged_store(staging: &Path) {
        let file = staging.join(DB_FILE);
        let good = std::fs::read(&file).unwrap();
        let probe = staging.join("probe.redb");
        for at in (4096..good.len().saturating_sub(200)).step_by(4096) {
            let mut bad = good.clone();
            for b in bad.iter_mut().skip(at + 100).take(8) {
                *b ^= 0xff;
            }
            std::fs::write(&probe, &bad).unwrap();
            if CatalogDb::open(&probe).is_ok_and(|mut db| db.check_integrity().is_err()) {
                std::fs::remove_file(&probe).unwrap();
                std::fs::write(&file, bad).unwrap();
                return;
            }
        }
        panic!("no place in the store where it opens but fails its integrity test");
    }

    /// A copy that fails the integrity test is never published, never becomes the newest backup, and prunes nothing.
    #[test]
    fn a_backup_that_fails_its_integrity_test_is_removed_and_the_older_ones_stay() {
        let (_s, dir, mut j, c) = library("k3-integrity");
        let root = dir.join(BACKUPS_DIR);
        let older = j.backup(&c, &root, 1).unwrap();
        AFTER_COPY.with(|h| *h.borrow_mut() = Some(Box::new(damage_staged_store)));
        let made = j.backup(&c, &root, 1);
        AFTER_COPY.with(|h| *h.borrow_mut() = None);
        assert!(made.is_err(), "a damaged copy is not a backup");
        let listing: Vec<_> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().path()).collect();
        assert_eq!(listing, vec![older.clone()], "no folder of the failed one is left, the older one stays");
        assert_eq!(latest_backup(&dir), Some(older));
        // the next backup is made and replaces it as usual
        let next = j.backup(&c, &root, 1).unwrap();
        assert_eq!(scheduled_in(&root), vec![next]);
    }

    // ---- #032: a hand-edited library id never decides where a backup is built

    #[test]
    fn a_library_id_that_is_not_a_file_name_still_gets_a_backup_in_the_backup_folder() {
        let (_s, dir, mut j, c) = library("k3-odd-id");
        let root = dir.join(BACKUPS_DIR);
        for id in ["a/b", "../../escape", "..", &"x".repeat(300), "tab\there", "é"] {
            let mut settings = CatalogSettings::load(&dir);
            settings.library_id = Some(id.to_string());
            settings.save(&dir).unwrap();
            // what a crash left under the same id is found again, by the same name the backup builds under
            let torn = root.join(partial_name("2999-01-01 000000", id));
            std::fs::create_dir_all(&torn).unwrap();
            let made = j.backup(&c, &root, 0).unwrap_or_else(|e| panic!("id {id:?}: {e}"));
            assert_eq!(made.parent(), Some(root.as_path()), "id {id:?}");
            assert!(!torn.exists(), "id {id:?}: the torn copy of this library is swept");
            assert!(!root.parent().unwrap().join("escape").exists());
        }
        // the cap on the component is at 64 characters and the name still tells libraries apart
        assert_eq!(id_component(&"y".repeat(64)).len(), 64);
        assert_eq!(id_component(&"y".repeat(65)).len(), 64);
        assert_eq!(id_component("0123456789abcdef"), "0123456789abcdef", "an id the app made is used as it is");
        assert_ne!(partial_name("t", "aaaaaaaaaaaaaaaa"), partial_name("t", "bbbbbbbbbbbbbbbb"));
    }

    // ---- #194 / #051: the schedule

    #[test]
    fn each_schedule_is_due_at_its_interval_and_not_a_second_before() {
        let last = 1_000_000i64;
        for (schedule, every) in [
            (BackupSchedule::Daily, 86_400),
            (BackupSchedule::Weekly, 7 * 86_400),
            (BackupSchedule::Monthly, 30 * 86_400),
            (BackupSchedule::EveryExit, 0),
        ] {
            let s = CatalogSettings { backup: schedule, last_backup: Some(last), ..CatalogSettings::default() };
            assert!(s.backup_due(last - 1), "{schedule:?}: a last backup one second ahead is due (a clock that was wrong)");
            assert_eq!(s.backup_due(last), every == 0, "{schedule:?}: at the very second of the last backup only every-exit is due");
            assert!(s.backup_due(last + every), "{schedule:?} at its interval");
            assert!(s.backup_due(last + every + 1), "{schedule:?} just after");
            if every > 0 {
                assert!(!s.backup_due(last + every - 1), "{schedule:?} one second before");
            }
        }
        let never = CatalogSettings { backup: BackupSchedule::Never, last_backup: None, ..CatalogSettings::default() };
        assert!(!never.backup_due(i64::MAX));
        let first = CatalogSettings { backup: BackupSchedule::Monthly, last_backup: None, ..CatalogSettings::default() };
        assert!(first.backup_due(0), "never backed up: due");
    }

    #[test]
    fn a_last_backup_in_the_future_does_not_hold_back_every_backup_until_then() {
        for schedule in [BackupSchedule::EveryExit, BackupSchedule::Daily, BackupSchedule::Weekly, BackupSchedule::Monthly] {
            let s = CatalogSettings { backup: schedule, last_backup: Some(2_000_000), ..CatalogSettings::default() };
            assert!(s.backup_due(1_000_000), "{schedule:?}: a clock that was ahead once");
            assert!(s.backup_due(i64::MIN), "{schedule:?}: no overflow either");
        }
        let never = CatalogSettings { backup: BackupSchedule::Never, last_backup: Some(2_000_000), ..CatalogSettings::default() };
        assert!(!never.backup_due(1_000_000), "never stays never");
    }

    // ---- #202: the caps

    #[test]
    fn the_recent_list_keeps_ten_and_drops_the_oldest() {
        let mut r = RecentCatalogs::default();
        for i in 0..RECENT_MAX {
            r.touch(Path::new(&format!("/c/{i}")));
        }
        assert_eq!(r.paths.len(), RECENT_MAX, "at the limit nothing is dropped");
        assert_eq!(r.paths.last().unwrap(), Path::new("/c/0"));
        r.touch(Path::new("/c/0"));
        assert_eq!(r.paths.len(), RECENT_MAX, "touching one already there");
        assert_eq!(r.paths[0], Path::new("/c/0"));
        r.touch(Path::new("/c/new"));
        assert_eq!(r.paths.len(), RECENT_MAX, "one over the limit");
        assert_eq!(r.paths[0], Path::new("/c/new"));
        assert!(!r.paths.contains(&PathBuf::from("/c/1")), "the oldest went");
    }

    fn stamped_backup(root: &Path, name: &str, id: &str) -> PathBuf {
        let d = root.join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join(DB_FILE), b"x").unwrap();
        std::fs::write(d.join(SETTINGS_FILE), format!("{{\"libraryId\":\"{id}\"}}")).unwrap();
        d
    }

    #[test]
    fn a_backup_folder_listing_stops_at_its_cap_and_says_so() {
        let s = Scratch::new("k3-scan");
        for i in 0..5 {
            std::fs::create_dir(s.path().join(format!("d{i}"))).unwrap();
        }
        assert_eq!(list_capped(s.path(), 4).unwrap().len(), 4, "one under the folder's size");
        assert_eq!(list_capped(s.path(), 5).unwrap().len(), 5, "at its size");
        assert_eq!(list_capped(s.path(), 6).unwrap().len(), 5, "over");
        assert_eq!(list_capped(s.path(), 0).unwrap().len(), 0);
        assert!(list_capped(&s.path().join("missing"), 5).is_none());
    }

    #[test]
    fn the_scan_cap_bounds_what_the_hint_and_the_pruning_look_at() {
        let (_s, dir, mut j, c) = library("k3-scan-cap");
        let root = dir.join(BACKUPS_DIR);
        let id = ensure_library_id(&dir).unwrap();
        let _ = (&mut j, &c);
        let old = stamped_backup(&root, "2020-01-01 000000", &id);
        let newer = stamped_backup(&root, "2021-01-01 000000", &id);
        // with room for both, the newest is named and the oldest pruned
        assert_eq!(latest_backup_scanning(&dir, 100), Some(newer.clone()));
        // with room for one entry only, the other is not looked at: the hint never names a folder it didn't list
        let one = latest_backup_scanning(&dir, 1).expect("one is listed");
        assert_eq!(Some(&one), list_capped(&root, 1).unwrap().first(), "exactly the one that was listed");
        assert!(one == old || one == newer);
        prune_backups_scanning(&root, 1, &id, true, 1);
        assert!(old.exists() && newer.exists(), "one entry looked at: nothing is beyond `keep`");
        prune_backups_scanning(&root, 1, &id, true, 2);
        assert!(!old.exists() && newer.exists(), "both looked at: the oldest goes");
    }

    fn entry_of_len(dir: &Path, len: u64) -> PathBuf {
        let path = dir.join(format!("c.{}", lcc_brand::CATALOG_EXT));
        let mut body = serde_json::to_vec(&EntryFile::default()).unwrap();
        body.resize(usize::try_from(len).unwrap(), b' ');
        std::fs::write(&path, body).unwrap();
        path
    }

    #[test]
    fn an_entry_file_is_read_up_to_its_cap_and_not_a_byte_more() {
        let s = Scratch::new("k3-entry");
        assert!(resolve(&entry_of_len(s.path(), MAX_ENTRY_FILE - 1)).is_ok(), "one under");
        assert!(resolve(&entry_of_len(s.path(), MAX_ENTRY_FILE)).is_ok(), "at the cap");
        let e = resolve(&entry_of_len(s.path(), MAX_ENTRY_FILE + 1)).unwrap_err();
        assert!(matches!(e, CatalogError::Corrupt(_)), "{e:?}");
    }

    /// A call that would block forever on a FIFO runs in a thread, so a regression fails instead of hanging.
    #[cfg(unix)]
    fn within_five_seconds<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(5)).expect("it blocked on a FIFO")
    }

    #[cfg(unix)]
    fn fifo(path: &Path) -> bool {
        std::process::Command::new("mkfifo").arg(path).status().is_ok_and(|s| s.success())
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_where_a_library_file_belongs_is_refused_not_waited_on() {
        let s = Scratch::new("k3-fifo");
        // a settings file: not read, not replaced
        let settings = s.path().join(SETTINGS_FILE);
        if !fifo(&settings) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let (loaded, problem) = within_five_seconds({
            let dir = s.path().to_path_buf();
            move || CatalogSettings::load_checked(&dir)
        });
        assert_eq!(loaded, CatalogSettings::new_library());
        assert!(matches!(problem, Some(SettingsProblem::Unreadable { .. })), "{problem:?}");
        let saved = within_five_seconds({
            let dir = s.path().to_path_buf();
            move || CatalogSettings::new_library().save(&dir)
        });
        assert!(saved.is_err(), "a file that can't be read is never overwritten with defaults");
        // the snapshot head
        let snap = s.path().join(SNAPSHOT);
        assert!(fifo(&snap), "mkfifo made the first one");
        let d = s.path().to_path_buf();
        assert_eq!(within_five_seconds(move || foreign_format(&d)), None);
        let d = s.path().to_path_buf();
        assert!(!within_five_seconds(move || needs_migration(&d)));
    }

    #[test]
    fn a_settings_file_is_read_up_to_its_cap_and_not_a_byte_more() {
        let s = Scratch::new("k3-settings-cap");
        let file = s.path().join(SETTINGS_FILE);
        let sized = |len: u64| {
            let mut body = br#"{"keepBackups":3}"#.to_vec();
            body.resize(usize::try_from(len).unwrap(), b' ');
            std::fs::write(&file, body).unwrap();
            read_settings::<CatalogSettings>(&file)
        };
        assert_eq!(sized(MAX_SETTINGS_BYTES - 1).unwrap().unwrap().keep_backups, 3, "one under");
        assert_eq!(sized(MAX_SETTINGS_BYTES).unwrap().unwrap().keep_backups, 3, "at the cap");
        let over = sized(MAX_SETTINGS_BYTES + 1).unwrap_err();
        assert!(!over.0, "unusable, not damaged: it is not moved aside as if it were a parse failure");
    }

    #[test]
    fn a_directory_named_as_the_settings_file_is_unusable_not_damaged() {
        let s = Scratch::new("k3-settings-dir");
        std::fs::create_dir(s.path().join(SETTINGS_FILE)).unwrap();
        let (_, problem) = CatalogSettings::load_checked(s.path());
        assert!(matches!(problem, Some(SettingsProblem::Unreadable { .. })), "{problem:?}");
        assert!(s.path().join(SETTINGS_FILE).is_dir(), "left where it is");
    }

    #[cfg(unix)]
    #[test]
    fn a_backup_whose_settings_file_is_a_link_names_no_library() {
        let s = Scratch::new("k3-link");
        let real = s.path().join("elsewhere.json");
        std::fs::write(&real, br#"{"libraryId":"abc"}"#).unwrap();
        let folder = s.path().join("2026-01-01 000000");
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(&real, folder.join(SETTINGS_FILE)).unwrap();
        assert_eq!(backup_library_id(&folder), None);
        std::fs::remove_file(folder.join(SETTINGS_FILE)).unwrap();
        std::fs::copy(&real, folder.join(SETTINGS_FILE)).unwrap();
        assert_eq!(backup_library_id(&folder).as_deref(), Some("abc"));
    }

    /// The settings of a backup are read up to the same cap as the library's own, and not a byte more.
    #[test]
    fn a_backups_settings_are_read_up_to_the_cap_and_not_a_byte_more() {
        let s = Scratch::new("k3-backup-id-cap");
        let sized = |len: u64| {
            let mut body = br#"{"libraryId":"abc"}"#.to_vec();
            body.resize(usize::try_from(len).unwrap(), b' ');
            std::fs::write(s.path().join(SETTINGS_FILE), body).unwrap();
            backup_library_id(s.path())
        };
        assert_eq!(sized(MAX_SETTINGS_BYTES - 1).as_deref(), Some("abc"), "one under");
        assert_eq!(sized(MAX_SETTINGS_BYTES).as_deref(), Some("abc"), "at the cap");
        assert_eq!(sized(MAX_SETTINGS_BYTES + 1), None, "one over names no library");
    }

    /// A link as `catalog.snap` is not read, as the store does not read through one: the folder is not taken for a v3
    /// library by what the link points at.
    #[cfg(unix)]
    #[test]
    fn a_link_as_the_snapshot_is_not_read_for_a_v3_library() {
        let s = Scratch::new("k3-snap-link");
        let real = s.path().join("elsewhere.snap");
        std::fs::write(&real, "{\"format\":\"lcc-catalog\",\"version\":3,\"seq\":0,\"catalog\":{}}\n").unwrap();
        std::os::unix::fs::symlink(&real, s.path().join(SNAPSHOT)).unwrap();
        assert!(!needs_migration(s.path()), "no log and a snapshot that is read through a link: nothing to migrate");
        assert_eq!(foreign_format(s.path()), None);
        std::fs::remove_file(s.path().join(SNAPSHOT)).unwrap();
        std::fs::copy(&real, s.path().join(SNAPSHOT)).unwrap();
        assert!(needs_migration(s.path()), "the same bytes as a regular file are a v3 library");
    }

    // ---- #125: a newer v3 library is refused before anything is copied

    #[test]
    fn a_newer_v3_library_is_refused_before_a_copy_of_it_is_made() {
        let s = Scratch::new("k3-v3-newer");
        let snap = format!("{{\"format\":\"lcc-catalog\",\"version\":{},\"seq\":0,\"catalog\":{{}}}}\n", VERSION + 1);
        std::fs::write(s.path().join(SNAPSHOT), &snap).unwrap();
        assert!(needs_migration(s.path()));
        let e = migrate(s.path()).unwrap_err();
        assert!(matches!(e, CatalogError::Newer(_)), "{e:?}");
        assert!(!s.path().join(BACKUPS_DIR).exists(), "no copy was made");
        assert!(!s.path().join(DB_FILE).exists());
        assert_eq!(std::fs::read_to_string(s.path().join(SNAPSHOT)).unwrap(), snap, "untouched");
        // the newest this build reads is not refused by that check
        let ok = format!("{{\"format\":\"lcc-catalog\",\"version\":{VERSION},\"seq\":0,\"catalog\":{{}}}}\n");
        std::fs::write(s.path().join(SNAPSHOT), ok).unwrap();
        assert!(!matches!(migrate(s.path()), Err(CatalogError::Newer(_))));
    }
}
