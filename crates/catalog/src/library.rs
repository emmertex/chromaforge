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
//!   people.json, ... Profiles/ every backup and pre-upgrade copy) and caches and working files (not kept): the table
//!                              [`LIBRARY_FILES`] says which each is, and [`library_entry`] which a name is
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

pub use crate::library_files::{BACKUPS_DIR, Class, LIBRARY_FILES, LibraryEntry, SETTINGS_FILE, library_entry};
use crate::library_files::{entry_for, files_to_keep, marked_files, name_matches, stamped_files};
use crate::manifest::CachesLeftOut;
use crate::manifest::{Point, Reason};
use crate::upgrade_backup::CopyControl;
/// What a pre-upgrade copy's folder name starts with (`before-v<N> <stamp>`): the one spelling naming, pruning and the
/// restore hint go by (issue #1588, entry 5).
pub const BEFORE_UPGRADE_PREFIX: &str = "before-v";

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
    let listing = lcc_readcap::list_dir_capped(dir, MAX_FIND_ENTRY_SCAN).ok()?;
    let found = listing.entries.iter().map(std::fs::DirEntry::path).find(|p| {
        p.is_file() && p.extension().and_then(|x| x.to_str()).is_some_and(|x| lcc_brand::catalog_exts().any(|c| c.eq_ignore_ascii_case(x)))
    });
    if found.is_none() && listing.truncated {
        log::warn!(
            "catalog: {} holds more than {MAX_FIND_ENTRY_SCAN} entries; the catalog file was not found among the first of them",
            dir.display()
        );
    }
    found
}

/// Most entries of a folder looked at to find its catalog file.
const MAX_FIND_ENTRY_SCAN: usize = 100_000;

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
    // (the file the user picked, so a link to it is followed; a FIFO or a device swapped in for it is not opened)
    lcc_readcap::read(path, MAX_ENTRY_FILE).map_err(|e| match e {
        lcc_readcap::ReadError::TooLarge(_) => CatalogError::Corrupt(format!("{}: too large to be a catalog entry file", path.display())),
        lcc_readcap::ReadError::Io(e) => ioe(e),
        lcc_readcap::ReadError::NotAFile => CatalogError::Corrupt(format!("{}: not a regular file", path.display())),
    })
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
    // (a half restored folder with no store and a log would be migrated as a v3 library: the restore's own end decides)
    if dir.join(DB_FILE).exists() || crate::restore_journal::unfinished(dir) {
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
    crate::restore_apply::guard(dir)?;
    if !needs_migration(dir) {
        return Ok(false);
    }
    let store = FsStore::open(dir).map_err(ioe)?;
    migrate_v3(Box::new(store), dir)?;
    Ok(true)
}

/// Upgrade v4 store to current `VERSION` with pre-upgrade backup; caller must hold `crate::lock`.
pub fn prepare_upgrade(dir: &Path) -> Result<bool> {
    crate::restore_apply::guard(dir)?;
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
fn keep_before_upgrade(dir: &Path, stored: u32, point: Point) -> Result<PathBuf> {
    // (a lineage is minted in the folder if it has none, so that a later rollback is not "unproven": the upgrade open
    // writes the folder anyway; one that can't be written is no reason to stop the upgrade)
    if let Err(why) = crate::lineage::ensure(dir, point.next_photo.unwrap_or(0)) {
        log::warn!("upgrade: no lineage for {}: {why}", dir.display());
    }
    crate::upgrade_backup::keep_copy(dir, stored, crate::journal::VERSION, &names_to_keep(dir).map_err(ioe)?, point)
}

/// What a backup of the library in `dir` takes with the user's `options`: the names of [`names_to_keep`] and the
/// entries only a backup keeps.
fn backup_names(dir: &Path, options: &crate::library_files::BackupOptions) -> std::io::Result<Vec<String>> {
    let mut names = names_to_keep(dir)?;
    names.extend(expand_names(dir, crate::library_files::backup_files(options).filter(|f| f.backups_only).map(|f| f.name))?);
    Ok(names)
}

/// The files and folders of the library in `dir` that a backup copies through a link to somewhere else. A restore moves
/// nothing through a link, so it is refused until each is the real file or folder again: said when the backup is made,
/// not only then.
pub fn linked_into_backup(dir: &Path) -> Vec<String> {
    let options = CatalogSettings::load(dir).backup_options();
    // (a folder that can't be listed fails the backup itself, which says so)
    let Ok(names) = backup_names(dir, &options) else { return Vec::new() };
    crate::upgrade_backup::with_entry_and_settings(dir, &names)
        .into_iter()
        .filter(|name| {
            let path = dir.join(name);
            // (a folder taken whole that is a link is not copied, and is named as left out)
            !crate::library_files::entry_for(name).is_some_and(|f| f.tree)
                && std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink())
                && path.try_exists().unwrap_or(false)
        })
        .collect()
}

/// The bytes the files in the tree `folder` take, or `None` when there are too many to count at a glance (or it is
/// not there): for showing what a backup would add.
pub fn tree_bytes(folder: &Path) -> Option<u64> {
    const COUNT_AT_MOST: usize = 200_000;
    let files = crate::upgrade_backup::files_in_tree(folder, COUNT_AT_MOST).ok()?;
    Some(files.iter().map(|(_, p)| p.metadata().map_or(0, |m| m.len())).sum())
}

/// [`files_to_keep`] for the library in `dir`: a pattern (`face-prototypes-*.json`, one file per model) becomes the names
/// the folder has that match it, and the rest stay as they are (the copy skips one the library lacks). A folder with
/// more entries than a copy scans is an error: a copy that left some out would be no copy of it.
fn names_to_keep(dir: &Path) -> std::io::Result<Vec<String>> {
    expand_names(dir, files_to_keep())
}

/// `wanted` for the library in `dir`, patterns expanded (see [`names_to_keep`]).
fn expand_names(dir: &Path, wanted: impl IntoIterator<Item = &'static str>) -> std::io::Result<Vec<String>> {
    let mut names = Vec::new();
    let mut listing: Option<Vec<String>> = None;
    for name in wanted {
        if !name.contains('*') {
            names.push(name.to_string());
            continue;
        }
        if listing.is_none() {
            let mut found = Vec::new();
            for (n, entry) in std::fs::read_dir(dir)?.enumerate() {
                if n >= crate::upgrade_backup::MAX_SCAN {
                    return Err(std::io::Error::other(format!("{} holds more than {} entries", dir.display(), crate::upgrade_backup::MAX_SCAN)));
                }
                found.push(entry?.file_name().to_string_lossy().into_owned());
            }
            found.sort();
            listing = Some(found);
        }
        names.extend(listing.iter().flatten().filter(|n| name_matches(name, n)).cloned());
    }
    Ok(names)
}

/// Mark the store with this build's format; a write that fails says the catalog was left unchanged.
fn mark_upgraded(db: &mut CatalogDb, db_path: &Path, stored: u32) -> Result<()> {
    db.mark_version().map_err(|e| upgrade_failed(e, db_path, stored))?;
    log::info!("catalog: upgraded {} from format v{stored} to v{}", db_path.display(), crate::journal::VERSION);
    Ok(())
}

#[cfg(test)]
pub(crate) fn upgrade_failed_for_test(e: CatalogError, db_path: &Path, stored: u32) -> CatalogError {
    upgrade_failed(e, db_path, stored)
}

/// What a failed mark of the store's format says: the catalog was left as it was, and what to do about it.
fn upgrade_failed(e: CatalogError, db_path: &Path, stored: u32) -> CatalogError {
    let said = |e: String| {
        format!(
            "can't upgrade {} from catalog format v{stored} to v{} ({e}). The catalog was left unchanged: make sure the library's folder can be written to and has free space, then try again",
            db_path.display(),
            crate::journal::VERSION
        )
    };
    match e {
        CatalogError::Io(e) => CatalogError::Io(said(e)),
        // (a full drive keeps its kind, and the advice to free space is what it needs most)
        CatalogError::StorageFull(e) => CatalogError::StorageFull(said(e)),
        // a damaged store keeps its kind (and gets the backup hint)
        e => e,
    }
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
    // (the head record's counter can lag the log: a lower bound, never over)
    let point = db.standing().map_or_else(
        |_| Point::default(),
        |s| Point { seq: Some(s.seq), generation: Some(s.generation), next_photo: s.head_next_photo, next_photo_exact: false },
    );
    drop(db);
    keep_before_upgrade(dir, stored, point)?;
    db = CatalogDb::open(&db_path)?;
    crate::progress::phase(MigrationPhase::Finishing, 0, 0);
    mark_upgraded(&mut db, &db_path, stored)?;
    Ok(true)
}

pub fn open(path: &Path) -> Result<(Journal, Catalog, LoadReport)> {
    let dir = resolve(path)?;
    crate::restore_apply::guard(&dir)?;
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
pub(crate) const STUB: &str = "{\"format\":\"lcc-catalog-db\",\"version\":4,\"store\":\"catalog.redb\"}\n";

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
            crate::safe_file::rename_into_place(&tmp, &db_path).map_err(ioe)?;
            crate::safe_file::try_sync_dir(dir).map_err(ioe)?;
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
            let point = Point {
                seq: Some(seq),
                generation: db.standing().ok().map(|s| s.generation),
                next_photo: Some(catalog.next_photo_id()),
                // (the log, copied with the store and not yet replayed here, may hold photos past this)
                next_photo_exact: log.as_ref().is_none_or(Vec::is_empty),
            };
            let kept = keep_before_upgrade(dir, stored, point)?;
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
    let mut found: Vec<PathBuf> = list_capped(&root, scan_cap)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| match backup_folder(p, id, own_root) {
            Some(BackupFolder::Scheduled) => true,
            Some(BackupFolder::BeforeUpgrade) => own_root,
            None => false,
        })
        .collect();
    if !own_root {
        found.extend(upgrade_copies(dir, id, scan_cap));
    }
    found
        .into_iter()
        // the newest by the time in its name: a pre-upgrade copy (`before-v…`) sorts by its own time, not after every
        // scheduled backup, so months later the hint names last night's backup, not the copy from the upgrade
        // (issue #1588, entry 5)
        .max_by_key(|p| backup_time(p))
}

/// The copies kept before an upgrade of the library in `dir`: they are always in its own backup folder, wherever its
/// backups go.
fn upgrade_copies(dir: &Path, id: Option<&str>, scan_cap: usize) -> Vec<PathBuf> {
    let own = dir.join(BACKUPS_DIR);
    if !own.is_dir() {
        return Vec::new();
    }
    list_capped(&own, scan_cap).unwrap_or_default().into_iter().filter(|p| backup_folder(p, id, true) == Some(BackupFolder::BeforeUpgrade)).collect()
}

/// What kind of copy a backup folder is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackupKind {
    /// Made by a backup: `<stamp>`.
    Scheduled,
    /// Kept before the catalog was upgraded: `before-v<N> <stamp>`.
    BeforeUpgrade,
}

/// One backup of a library, as the restore's chooser lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct BackupInfo {
    pub path: PathBuf,
    pub name: String,
    pub kind: BackupKind,
    /// Seconds since the epoch: when the manifest says it was made, else the time its name states (`None` when neither).
    pub created: Option<i64>,
    /// Why it was made, from its manifest.
    pub reason: Option<crate::manifest::Reason>,
    /// The catalog format it holds, and where the catalog stood: from its manifest.
    pub catalog_format: Option<u32>,
    pub seq: Option<u64>,
    pub next_photo: Option<u64>,
    /// The bytes of what it holds, from its manifest (`None` for a backup made before manifests).
    pub bytes: Option<u64>,
    /// It has a manifest: what it holds is checksummed. Without one it is restored as it is, nothing verified.
    pub has_manifest: bool,
    /// Why a restore from it is not possible as it is (its manifest can't be read, or is a newer format's).
    pub problem: Option<String>,
}

/// The backups of the library in `dir` that a restore may take, newest first: the scheduled and manual backups of its backup
/// folder and the copies kept before an upgrade (in the library's own backup folder, wherever the backups go). Nothing is
/// read but each folder's manifest.
pub fn list_backups(dir: &Path) -> Vec<BackupInfo> {
    let settings = CatalogSettings::load(dir);
    let root = settings.backup_root(dir);
    let id = settings.library_id.as_deref().filter(|id| !id.is_empty());
    let own_root = root == dir.join(BACKUPS_DIR);
    let mut listed = list_capped(&root, MAX_BACKUP_SCAN).unwrap_or_default();
    if !own_root {
        listed.extend(upgrade_copies(dir, id, MAX_BACKUP_SCAN));
    }
    let mut found: Vec<BackupInfo> = Vec::new();
    for path in listed {
        let kind = match backup_folder(&path, id, own_root) {
            Some(BackupFolder::Scheduled) => BackupKind::Scheduled,
            // (only the library's own folder's: such a copy names no library, and a backup folder may be shared)
            Some(BackupFolder::BeforeUpgrade) if path.parent() == Some(dir.join(BACKUPS_DIR).as_path()) => BackupKind::BeforeUpgrade,
            _ => continue,
        };
        let Some(name) = path.file_name().and_then(|n| n.to_str()).map(str::to_string) else { continue };
        let (manifest, problem) = match crate::manifest::read_typed(&path) {
            Ok(m) => (m, None),
            Err(e) => (None, Some(e.to_string())),
        };
        let from_name =
            backup_time(&path).and_then(|(t, _)| chrono::NaiveDateTime::parse_from_str(&t, "%Y-%m-%d %H%M%S").ok()).map(|t| t.and_utc().timestamp());
        found.push(BackupInfo {
            path,
            name,
            kind,
            created: manifest.as_ref().map(|m| m.created).or(from_name),
            reason: manifest.as_ref().map(|m| m.reason),
            catalog_format: manifest.as_ref().map(|m| m.catalog_format),
            seq: manifest.as_ref().and_then(|m| m.seq),
            next_photo: manifest.as_ref().and_then(|m| m.next_photo),
            bytes: manifest.as_ref().map(|m| m.files.iter().fold(0u64, |a, f| a.saturating_add(f.bytes))),
            has_manifest: manifest.is_some(),
            problem,
        });
    }
    found.sort_by_key(|b| std::cmp::Reverse(backup_time(&b.path)));
    found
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
    let listing = lcc_readcap::list_dir_capped(root, cap).ok()?;
    if listing.truncated {
        log::warn!("backups: {} holds more than {cap} entries; only the first {cap} were looked at", root.display());
    }
    if listing.unreadable > 0 {
        log::warn!("backups: {} entries of {} could not be read", listing.unreadable, root.display());
    }
    Some(listing.entries.iter().map(std::fs::DirEntry::path).collect())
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
    // (a link to the file is followed, as a settings folder kept by a dotfile manager has them; a FIFO or a device
    // would block the read, and a huge file would fill memory)
    let bytes = match lcc_readcap::read(file, MAX_SETTINGS_BYTES) {
        Ok(b) => b,
        Err(lcc_readcap::ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(lcc_readcap::ReadError::NotAFile) => return Err((false, format!("{} is not a regular file", file.display()))),
        Err(lcc_readcap::ReadError::TooLarge(_)) => return Err((false, format!("{} is more than {MAX_SETTINGS_BYTES} bytes", file.display()))),
        Err(lcc_readcap::ReadError::Io(e)) => return Err((false, e.to_string())),
    };
    serde_json::from_slice(&bytes).map(Some).map_err(|e| (true, e.to_string()))
}

/// Loads a settings file, moving it aside when it doesn't parse ([`set_aside`]).
/// The library settings in `dir`: `None` when there is none, an error with the reason when the file is there and can't be
/// used (the settings are never repaired or set aside by this read).
pub(crate) fn settings_in(dir: &Path) -> std::result::Result<Option<CatalogSettings>, String> {
    read_settings::<CatalogSettings>(&dir.join(SETTINGS_FILE)).map_err(|(_, why)| why)
}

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

/// The format version a v3 JSON snapshot says it has (0: none is there, it can't be read or it says none).
#[cfg(test)]
fn snapshot_version(snapshot: &Path) -> u32 {
    snapshot_header(snapshot).and_then(std::result::Result::ok).unwrap_or(0)
}

/// The version in the header of the v3 JSON snapshot, or why the header doesn't parse; `None` when there is no file that
/// could be read. Only the header is wanted, and the catalog in the file is skipped, not built: the file is read as a
/// stream, so a snapshot of gigabytes is never held in memory by this step (the upgrade then reads the library whole). A
/// plain file, never a link: `open_regular`.
fn snapshot_header(snapshot: &Path) -> Option<std::result::Result<u32, serde_json::Error>> {
    #[derive(Deserialize)]
    struct Header {
        #[serde(default)]
        version: u32,
    }
    let file = crate::safe_file::open_regular(snapshot, std::fs::OpenOptions::new().read(true)).ok().flatten()?;
    let mut de = serde_json::Deserializer::from_reader(std::io::BufReader::new(file));
    // (the whole document must be one value, as when it was parsed from the bytes: `{"version":9}garbage` has none)
    match Header::deserialize(&mut de).and_then(|h| de.end().map(|()| h)) {
        Ok(h) => Some(Ok(h.version)),
        // (a read that failed says nothing about what the file holds: the open reports it)
        Err(e) if e.is_io() => None,
        Err(e) => Some(Err(e)),
    }
}

/// Refuse a folder whose log starts past its first change and has no snapshot before it. A v3 log starts at 1 until its
/// first snapshot is written, so this is the log of a library whose [`DB_FILE`] and [`SNAPSHOT`] are gone: replayed
/// alone it would be migrated into a nearly empty library. The first record that reads says where the log starts: a
/// line before it that is empty or damaged says nothing.
pub(crate) fn refuse_log_without_its_start(dir: &Path) -> Result<()> {
    use std::io::{BufRead, Read};
    if dir.join(SNAPSHOT).exists() {
        return Ok(());
    }
    let Some(log) = crate::safe_file::open_regular(&dir.join(LOG), std::fs::OpenOptions::new().read(true)).map_err(ioe)? else {
        return Ok(());
    };
    let mut log = std::io::BufReader::new(log);
    let mut line = Vec::new();
    loop {
        line.clear();
        if log.by_ref().take(crate::journal::MAX_CHECKED_LINE as u64).read_until(b'\n', &mut line).map_err(ioe)? == 0 {
            return Ok(());
        }
        // (a line longer than is checked says nothing here: the replay reads it)
        if line.len() >= crate::journal::MAX_CHECKED_LINE && line.last() != Some(&b'\n') {
            return Ok(());
        }
        // (a torn start of a failed append and its retry on one line read as the retry, as the replay reads them)
        let Some((seq, _)) = crate::journal::decode_line_or_resync(line.strip_suffix(b"\n").unwrap_or(&line), 0) else {
            continue;
        };
        if seq <= 1 {
            return Ok(());
        }
        return Err(CatalogError::Corrupt(format!(
            "{LOG} starts at change {seq}, but neither {DB_FILE} nor {SNAPSHOT} is here to hold the ones before it; \
             put {DB_FILE} back, or restore the library from a backup"
        )));
    }
}

/// Migrate v3 JSON snapshot+log -> v4 `redb` store with backup.
fn migrate_v3(store: Box<dyn Store>, dir: &Path) -> Result<(Box<dyn Store>, CatalogDb, u32, PathBuf)> {
    if let Some(f) = foreign_format(dir) {
        return Err(CatalogError::Foreign(format!("{SNAPSHOT}: format {f:?}")));
    }
    let _running = crate::progress::Running::start(MigrationKind::V3ToV4, dir.display().to_string());
    // a snapshot whose header doesn't parse is refused here, as the open would refuse it (it may be a newer build's), so
    // that an open that can't succeed copies nothing into the library
    let from = match snapshot_header(&dir.join(SNAPSHOT)) {
        Some(Ok(version)) => version,
        Some(Err(e)) => {
            return Err(CatalogError::Corrupt(format!("{SNAPSHOT}: {e}")));
        }
        None => 0,
    };
    // a library a newer build wrote is refused before anything is copied, as the open refuses it (journal.rs: "a newer
    // format is refused, untouched")
    if from > VERSION {
        return Err(CatalogError::Newer(format!("{SNAPSHOT} is catalog format v{from}; this version reads catalog format v{VERSION} and older")));
    }
    if let Some(log) = crate::safe_file::open_regular(&dir.join(LOG), std::fs::OpenOptions::new().read(true)).map_err(ioe)? {
        crate::journal::refuse_newer_records_in(std::io::BufReader::new(log))?;
    }
    refuse_log_without_its_start(dir)?;
    // copy first: the v3 files, checked, before anything of the library is written
    // (the same list as every copy: this library has no `catalog.redb` yet, and a copy skips a name the library lacks)
    let v3_files = names_to_keep(dir).map_err(ioe)?;
    // (a v3 library is not parsed before its copy: the id counter is not known, and the copy says so)
    let backup = crate::upgrade_backup::keep_copy(dir, from, VERSION, &v3_files, Point::default())?;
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
    // (the folder is flushed, and a failure said, by the stub's write below)
    crate::safe_file::rename_into_place(&tmp, &dir.join(DB_FILE)).map_err(ioe)?;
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

pub use crate::backup_schedule::BackupSchedule;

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
    /// Whether a backup holds the generative fills (`genfill/`); on unless the user turned it off.
    pub backup_genfill: bool,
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
    /// The widths of this catalog's side columns, one per module and side. Interface-owned and kept opaque, like
    /// [`CatalogSettings::windows`] and for the same reason (a dragged column is not a change to back up).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panels: Option<serde_json::Value>,
}

impl Default for CatalogSettings {
    fn default() -> Self {
        CatalogSettings { raw_jpeg_companions: true, backup_genfill: true, ..CatalogSettings::empty() }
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
            backup_genfill: false,
            windows: None,
            panels: None,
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

    /// What a backup of this library holds: everything the table keeps, less what the user switched off.
    pub fn backup_options(&self) -> crate::library_files::BackupOptions {
        crate::library_files::BackupOptions { genfill: self.backup_genfill }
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

/// Mix the size and modification time of the file at `path` into `h` (nothing when there is none, so a library without
/// the file is marked as it was; a link, a FIFO or a device counts as a fixed `!`, as in [`mix_file`]).
fn mix_stamp(h: &mut Fnv, path: &Path) {
    let file = match crate::safe_file::open_regular(path, std::fs::OpenOptions::new().read(true)) {
        Ok(Some(f)) => f,
        Ok(None) => return,
        Err(_) => return h.write(b"!"),
    };
    let Ok(meta) = file.metadata() else { return h.write(b"!") };
    h.write(&meta.len().to_le_bytes());
    let since = meta.modified().ok().and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
    h.write(&since.as_secs().to_le_bytes());
    h.write(&since.subsec_nanos().to_le_bytes());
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
    /// Records of the store the load could not read (of any kind: photos, collections, stacks, previews, import journal), as counted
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
        self.check_records(catalog, store_ok)
    }

    /// The part of [`Journal::check_integrity`] after the store's own check of its pages: counts and references.
    fn check_records(&mut self, catalog: &Catalog, store_ok: bool) -> Result<IntegrityReport> {
        let db = self.db.as_mut().ok_or_else(no_db)?;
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

    /// Stable mark of the log's `seq` and the files of [`marked_files`], to detect changes since the last backup.
    pub fn backup_mark(&self) -> Result<String> {
        let dir = self.db_dir()?;
        let mut h = Fnv::default();
        h.write(&self.seq().to_le_bytes());
        for (name, absent) in marked_files() {
            mix_file(&mut h, &dir.join(name), MAX_MARKED_FILE, absent);
        }
        for name in expand_names(&dir, stamped_files()).map_err(ioe)? {
            mix_stamp(&mut h, &dir.join(name));
        }
        Ok(format!("{}:{:016x}", self.seq(), h.0))
    }

    /// Backup catalog to `root/<stamp>[-N]/`, verify integrity, and prune to `keep` (0 = keep all). A backup the user
    /// asked for ([`Reason::Manual`]); the schedule's is [`Journal::backup_if_due`].
    pub fn backup(&mut self, catalog: &Catalog, root: &Path, keep: usize) -> Result<PathBuf> {
        self.backup_as(catalog, root, keep, Reason::Manual)
    }

    fn backup_as(&mut self, catalog: &Catalog, root: &Path, keep: usize, reason: Reason) -> Result<PathBuf> {
        let job = self.backup_prepare(catalog, root, keep, reason)?;
        match job.run(&CopyControl::NONE) {
            Ok(()) => {}
            Err(BackupStop::Failed(e)) => return Err(e),
            // (nothing cancels a copy that has no flag to set)
            Err(BackupStop::Cancelled) => return Err(CatalogError::Io("the backup was cancelled".into())),
        }
        self.backup_finish(&job)
    }

    /// The first third of a backup, on the thread that owns the journal: the catalog is checkpointed, the library's id and
    /// lineage are settled, the files a backup takes are listed and the hidden folder it is built in is made. What
    /// remains, [`BackupJob::run`], reads and writes only files, so it can run on a thread of its own while the caller
    /// keeps the library still (the engine's backup task does); [`Journal::backup_finish`] is the last third.
    ///
    /// The library must not change from here until the copy has been read back: a file that changes meanwhile fails the
    /// read-back and the whole backup is discarded.
    pub fn backup_prepare(&mut self, catalog: &Catalog, root: &Path, keep: usize, reason: Reason) -> Result<BackupJob> {
        self.snapshot(catalog)?;
        let dir = self.db_dir()?;
        let mark = self.backup_mark().ok();
        let id = ensure_library_id(&dir)?;
        // which library this is, and the id counter at this backup (best effort: a backup without a lineage is still a
        // backup, a restore then calls it unproven)
        let lineage = match crate::lineage::ensure(&dir, catalog.next_photo_id()) {
            Ok(l) => Some(l),
            Err(why) => {
                log::warn!("backup: no lineage for {}: {why}", dir.display());
                None
            }
        };
        let standing = self.db.as_ref().and_then(|d| d.standing().ok());
        let point = Point {
            seq: standing.map(|s| s.seq),
            generation: standing.map(|s| s.generation),
            next_photo: Some(catalog.next_photo_id()),
            next_photo_exact: true,
        };
        let catalog_format = standing.map_or(VERSION, |s| s.version);
        std::fs::create_dir_all(root).map_err(ioe)?;
        remove_stale_partials(root, &id);
        let (staging, dest) = new_backup_folder(root, &stamp(now_secs()), &id)?;
        // (everything of the library: its catalog, settings, entry file and what the app keeps beside them, so a
        // restore brings back the presets, people and profiles too)
        let options = CatalogSettings::load(&dir).backup_options();
        let names = match backup_names(&dir, &options) {
            Ok(listed) => listed,
            Err(e) => {
                let _ = std::fs::remove_dir(&staging);
                return Err(ioe(e));
            }
        };
        let files = crate::upgrade_backup::with_entry_and_settings(&dir, &names);
        Ok(BackupJob {
            own_root: root == dir.join(BACKUPS_DIR),
            dir,
            root: root.to_path_buf(),
            staging,
            dest,
            files,
            reason,
            id,
            lineage,
            point,
            catalog_format,
            mark,
            keep,
            left_out: Default::default(),
            unflushed: Default::default(),
        })
    }

    /// The last third of a backup, after [`BackupJob::run`] published it: older backups are pruned once the new one's
    /// name is durable, and the settings say when it was made. Returns the backup's folder.
    pub fn backup_finish(&mut self, job: &BackupJob) -> Result<PathBuf> {
        job.finish()
    }
}

impl BackupJob {
    /// What [`Journal::backup_finish`] does; it needs no journal, so a task that has let go of it can do it.
    pub fn finish(&self) -> Result<PathBuf> {
        let job = self;
        // The new backup is whole; the older ones go only once its name is durable (a power cut before that could
        // otherwise leave neither). A folder that can't be flushed keeps them until the next backup. Pruning does not
        // wait for the settings below: a settings file that can't be saved must not make every attempt add a copy that
        // is never pruned.
        let inside = job.unflushed.get().cloned().map_or(Ok(()), |why| Err(std::io::Error::other(why)));
        match inside.and_then(|()| crate::safe_file::try_sync_dir(&job.root)) {
            Ok(()) if job.keep > 0 => prune_backups(&job.root, job.keep, &job.id, job.own_root),
            Ok(()) => {}
            Err(e) => log::warn!("catalog: the backup folder {} couldn't be flushed ({e}); older backups are kept for now", job.root.display()),
        }
        let mut settings = CatalogSettings::load(&job.dir);
        settings.last_backup = Some(now_secs());
        settings.backup_mark = job.mark.clone();
        settings.save(&job.dir).map_err(|e| {
            CatalogError::Io(format!(
                "the backup was made, in {}, but the settings that say when it was made could not be saved, so the next one is due again: {e}",
                job.dest.display()
            ))
        })?;
        Ok(job.dest.clone())
    }
}

impl Journal {
    pub fn backup_if_due(&mut self, catalog: &Catalog) -> Result<Option<PathBuf>> {
        let dir = self.db_dir()?;
        let s = CatalogSettings::load(&dir);
        if !s.backup_wanted(now_secs(), self.backup_mark().ok().as_deref()) {
            return Ok(None);
        }
        self.test_before_backup(catalog, &s)?;
        let out = self.backup_as(catalog, &s.backup_root(&dir), s.keep_backups, Reason::Exit)?;
        self.optimize_after_backup(catalog, &s)?;
        Ok(Some(out))
    }

    /// What comes before the backup made when the app quits, however it is made: the integrity test, when the catalog's
    /// settings ask for it. A catalog that fails it is not backed up, so the earlier backups are not pruned for it.
    pub fn test_before_backup(&mut self, catalog: &Catalog, s: &CatalogSettings) -> Result<()> {
        if !s.test_integrity {
            return Ok(());
        }
        let r = self.check_integrity(catalog)?;
        Self::refuse_failed(r)
    }

    /// [`Journal::test_before_backup`] for a backup built beside the app: the counts and references here, on the caller's
    /// thread, where they are quick; the store's pages are checked on the copy by the backup's job, which is not.
    pub fn test_records_before_backup(&mut self, catalog: &Catalog, s: &CatalogSettings) -> Result<()> {
        if !s.test_integrity {
            return Ok(());
        }
        self.snapshot(catalog)?;
        let r = self.check_records(catalog, true)?;
        Self::refuse_failed(r)
    }

    fn refuse_failed(r: IntegrityReport) -> Result<()> {
        if !r.ok() {
            return Err(CatalogError::Corrupt(format!(
                "integrity test failed before the backup, so none was made and the earlier backups are kept: {r:?}"
            )));
        }
        Ok(())
    }

    /// What comes after that backup: the optimise, when the settings ask for it. Not over records the load could not read:
    /// the optimise would delete them (the user was told when the library opened).
    pub fn optimize_after_backup(&mut self, catalog: &Catalog, s: &CatalogSettings) -> Result<()> {
        if !s.optimize {
            return Ok(());
        }
        let unreadable = self.db.as_ref().map_or(0, CatalogDb::unreadable);
        if unreadable > 0 {
            log::warn!("catalog: optimise after the backup left out: {unreadable} records in the store could not be read");
            return Ok(());
        }
        self.optimize(catalog)?;
        Ok(())
    }
}

/// Why [`BackupJob::run`] stopped without publishing a backup.
#[derive(Debug)]
pub enum BackupStop {
    /// The flag of the [`CopyControl`] was set: nothing was published and the hidden folder is gone.
    Cancelled,
    Failed(CatalogError),
}

/// A backup that is prepared ([`Journal::backup_prepare`]) and waits to be built. It holds only paths and names, so it
/// can be built on any thread.
#[derive(Debug)]
pub struct BackupJob {
    dir: PathBuf,
    root: PathBuf,
    own_root: bool,
    staging: PathBuf,
    dest: PathBuf,
    files: Vec<String>,
    reason: Reason,
    id: String,
    lineage: Option<crate::lineage::Lineage>,
    point: Point,
    catalog_format: u32,
    mark: Option<String>,
    keep: usize,
    /// What [`BackupJob::run`] left out of the caches.
    left_out: std::sync::OnceLock<CachesLeftOut>,
    /// Why [`BackupJob::run`] could not flush a folder of the copy.
    unflushed: std::sync::OnceLock<String>,
}

impl BackupJob {
    /// Remove the hidden folder of a backup that will not be run (the thread for it could not be started).
    pub fn discard(&self) {
        match std::fs::remove_dir_all(&self.staging) {
            Ok(()) => {}
            // (a backup that ran removes its own folder when it fails)
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("catalog: can't remove the unused backup folder {}: {e}", self.staging.display()),
        }
    }

    /// What the backup left out of the caches; `None` when it holds them all (or has not run).
    pub fn caches_left_out(&self) -> Option<CachesLeftOut> {
        self.left_out.get().copied()
    }

    /// The folder the backup is built in and, once it is whole, takes its name from.
    pub fn staging(&self) -> &Path {
        &self.staging
    }

    /// The folder the backup will be (and, after [`BackupJob::run`], is).
    pub fn dest(&self) -> &Path {
        &self.dest
    }

    /// Build the backup: each file copied, synced and read back, the copy tested for integrity, `backup.json` written
    /// last, and the hidden folder renamed to its name. It is built under a hidden `.partial` name that no backup listing
    /// takes for a backup, and takes its own only by the rename at the end: a crash, a power loss or a cancel part-way
    /// leaves nothing that looks like the newest backup. A backup that fails or is cancelled is removed.
    pub fn run(&self, ctl: &CopyControl) -> std::result::Result<(), BackupStop> {
        let made = crate::upgrade_backup::copy_synced_trees(&self.dir, &self.staging, &self.files, ctl)
            .map_err(|e| {
                if crate::upgrade_backup::is_cancelled(&e) { BackupStop::Cancelled } else { BackupStop::Failed(CatalogError::Io(e.to_string())) }
            })
            .and_then(|not_copied| {
                let left_out = not_copied.caches;
                #[cfg(test)]
                after_copy(&self.staging);
                let mut copy = CatalogDb::open(&self.staging.join(DB_FILE)).map_err(BackupStop::Failed)?;
                if !copy.check_integrity().map_err(BackupStop::Failed)? {
                    return Err(BackupStop::Failed(CatalogError::Corrupt(format!(
                        "the backup in {} failed its integrity test",
                        self.dest.display()
                    ))));
                }
                drop(copy);
                // the manifest goes in last, after the integrity test (which opens the copy writable and may rewrite
                // it): what it checksums is what the folder holds when it is published
                let mut manifest = crate::manifest::Manifest::of_copy(
                    &self.staging,
                    self.reason,
                    Some(self.id.clone()),
                    self.catalog_format,
                    self.point,
                    self.lineage.clone(),
                    ctl,
                )
                .map_err(|e| if crate::upgrade_backup::is_cancelled(&e) { BackupStop::Cancelled } else { BackupStop::Failed(ioe(e)) })?;
                manifest.caches_left_out = (left_out != Default::default()).then_some(left_out);
                manifest.linked_left_out = not_copied.linked;
                if let Some(why) = not_copied.unflushed {
                    let _ = self.unflushed.set(why);
                }
                if let Some(left) = manifest.caches_left_out {
                    let _ = self.left_out.set(left);
                }
                crate::manifest::write(&self.staging, &manifest).map_err(|e| BackupStop::Failed(ioe(e)))?;
                #[cfg(test)]
                before_publish(&self.staging);
                if ctl.cancelled() {
                    return Err(BackupStop::Cancelled);
                }
                // (its folder is flushed by the caller, who keeps the older backups if it can't be)
                crate::safe_file::rename_into_place(&self.staging, &self.dest).map_err(|e| BackupStop::Failed(ioe(e)))
            });
        if made.is_err()
            && let Err(rm) = std::fs::remove_dir_all(&self.staging)
        {
            log::warn!("catalog: can't remove the failed backup {}: {rm}", self.staging.display());
        }
        made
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
    let mut doomed: Vec<PathBuf> = dirs.drain(..excess).collect();
    spare_the_last_with_caches(&mut doomed, &mut dirs);
    spare_the_last_with_linked(&mut doomed, &dirs);
    for d in doomed {
        if let Err(e) = std::fs::remove_dir_all(&d) {
            log::warn!("catalog: can't remove old backup {}: {e}", d.display());
        }
    }
}

/// Where the newest of the backups kept (`kept`, oldest first) left caches out and none of them holds any, the newest
/// of those to be deleted that does hold them stays instead of the oldest kept one that lacks them. The newest backup
/// itself always stays.
fn spare_the_last_with_caches(doomed: &mut [PathBuf], kept: &mut [PathBuf]) {
    let manifest = |d: &Path| crate::manifest::read(d).ok().flatten();
    let lacks = |d: &Path| manifest(d).is_some_and(|m| m.caches_left_out.is_some());
    let holds =
        |d: &Path| manifest(d).is_some_and(|m| m.caches_left_out.is_none() && m.files.iter().any(|f| entry_for(&f.name).is_some_and(|e| e.remade)));
    let Some((newest, older)) = kept.split_last_mut() else { return };
    if !lacks(newest) || older.iter().any(|d| holds(d)) {
        return;
    }
    if let Some(spared) = doomed.iter_mut().rev().find(|d| holds(d))
        && let Some(given_up) = older.iter_mut().find(|d| lacks(d))
    {
        std::mem::swap(spared, given_up);
    }
}

/// Where the newest backup lacks files of the user's because they are behind a link, and none of the others kept
/// holds them, the newest of those to be deleted that does is not deleted: it may be the only copy there is.
fn spare_the_last_with_linked(doomed: &mut Vec<PathBuf>, kept: &[PathBuf]) {
    let manifest = |d: &Path| crate::manifest::read(d).ok().flatten();
    // (the manifest lists a folder of the copy once: a name inside one is asked about on disk)
    let holds = |d: &Path, name: &str| {
        manifest(d).is_some_and(|m| {
            m.files.iter().any(|f| {
                f.name == name
                    || f.name.strip_prefix(name).is_some_and(|rest| rest.starts_with('/'))
                    || name.strip_prefix(&f.name).is_some_and(|rest| rest.starts_with('/')) && has_content(&d.join(name))
            })
        })
    };
    let Some(lacked) = kept.last().and_then(|newest| manifest(newest)).map(|m| m.linked_left_out) else { return };
    for name in lacked {
        if kept.iter().any(|d| holds(d, &name)) {
            continue;
        }
        if let Some(at) = doomed.iter().rposition(|d| holds(d, &name)) {
            doomed.remove(at);
        }
    }
}

/// A file, or a folder with something in it, at `path` itself (a link is neither).
fn has_content(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_some()),
        Ok(m) => m.is_file(),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::library_files::GENFILL_DIR;
    use crate::library_files::{INTEROP_DIR, LIGHTROOM_INDEX, kept_state};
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

    /// The kept files that are not the catalog's own, and the kept folders: what the app keeps beside the catalog.
    /// (a pattern as a name it matches, one file per model: `face-prototypes-model.json`)
    fn state_files() -> impl Iterator<Item = String> {
        kept_state().filter(|f| !f.folder).map(|f| f.name.replace('*', "model"))
    }

    fn state_folders() -> impl Iterator<Item = &'static str> {
        kept_state().filter(|f| f.folder).map(|f| f.name)
    }

    /// A distinct body for each state file (and a folder of them), so a copy that mixes them up is caught.
    fn write_state_files(dir: &Path) {
        for (i, name) in state_files().enumerate() {
            if let Some(parent) = Path::new(&name).parent() {
                std::fs::create_dir_all(dir.join(parent)).unwrap();
            }
            std::fs::write(dir.join(&name), format!("{{\"file\":{i}}}")).unwrap();
        }
        for name in state_folders() {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("warm.cube"), b"LUT_3D_SIZE 2\n").unwrap();
            std::fs::write(dir.join(name).join("cool.cube"), b"LUT_3D_SIZE 3\n").unwrap();
        }
    }

    fn assert_state_files_in(folder: &Path) {
        for (i, name) in state_files().enumerate() {
            let kept = std::fs::read(folder.join(&name)).unwrap_or_else(|e| panic!("{name} is not in {}: {e}", folder.display()));
            assert_eq!(kept, format!("{{\"file\":{i}}}").into_bytes(), "{name}");
        }
        for name in state_folders() {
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
        for f in LIBRARY_FILES.iter().filter(|f| f.class == Class::Catalog).map(|f| f.name).chain([SETTINGS_FILE]) {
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

    /// A library that was only indexed since its last backup is one the user would be sorry to lose the index of.
    #[test]
    fn a_library_that_was_only_indexed_is_marked_as_changed() {
        let (_s, dir, j, _c) = library("k3-mark-index");
        let before = j.backup_mark().unwrap();
        std::fs::write(dir.join("ml-embeddings-clip.bin"), b"one record").unwrap();
        let indexed = j.backup_mark().unwrap();
        assert_ne!(indexed, before, "the index is new");
        std::fs::write(dir.join("ml-embeddings-clip.bin"), b"two records..").unwrap();
        assert_ne!(j.backup_mark().unwrap(), indexed, "and changes");
        std::fs::write(dir.join("ml-embeddings-other.bin"), b"a second model's").unwrap();
        assert_ne!(j.backup_mark().unwrap(), indexed, "one file per model");
    }

    /// The backup says what it left out of the caches, in its manifest and to whoever asked for it.
    #[test]
    fn a_backup_made_without_room_for_its_caches_says_so() {
        let (s, dir, mut j, c) = library("k3-left-out");
        std::fs::create_dir_all(dir.join("denoise")).unwrap();
        std::fs::write(dir.join("denoise/k.lcdn"), b"a denoised picture").unwrap();
        let root = s.path().join("backups");
        crate::upgrade_backup::FREE_SPACE.with(|f| f.set(Some(Some(0))));
        let job = j.backup_prepare(&c, &root, 0, Reason::Manual).unwrap();
        job.run(&CopyControl::NONE).map_err(|_| "the backup").unwrap();
        crate::upgrade_backup::FREE_SPACE.with(|f| f.set(None));
        let said = Some(CachesLeftOut { no_room: true, failed: 0 });
        assert_eq!(job.caches_left_out(), said);
        let made = job.finish().unwrap();
        assert_eq!(crate::manifest::read(&made).unwrap().unwrap().caches_left_out, said);
        assert!(!made.join("denoise").exists() && made.join(DB_FILE).is_file(), "the catalog is there, the cache is not");
        // and one made with room says nothing
        let whole = j.backup(&c, &root, 0).unwrap();
        assert_eq!(crate::manifest::read(&whole).unwrap().unwrap().caches_left_out, None);
    }

    /// Backups made without their caches never push out the last one that holds them.
    #[test]
    fn pruning_spares_the_newest_backup_that_holds_the_caches_when_the_newer_ones_do_not() {
        for (keep, expected_kept) in [(2usize, vec![0usize, 2]), (1, vec![2]), (3, vec![0, 1, 2])] {
            let (s, dir, mut j, c) = library(&format!("k3-spare-{keep}"));
            std::fs::create_dir_all(dir.join("denoise")).unwrap();
            std::fs::write(dir.join("denoise/k.lcdn"), b"a denoised picture").unwrap();
            let root = s.path().join("backups");
            let made: Vec<PathBuf> = (0..3).map(|_| j.backup(&c, &root, 0).unwrap()).collect();
            for later in &made[1..] {
                let mut m = crate::manifest::read(later).unwrap().unwrap();
                assert!(m.caches_left_out.is_none() && m.files.iter().any(|f| f.name == "denoise"), "made with its caches");
                m.caches_left_out = Some(CachesLeftOut { no_room: true, failed: 0 });
                crate::manifest::write(later, &m).unwrap();
            }
            let id = CatalogSettings::load(&dir).library_id.unwrap();
            prune_backups(&root, keep, &id, false);
            let kept: Vec<usize> = (0..3).filter(|i| made[*i].exists()).collect();
            assert_eq!(kept, expected_kept, "keep {keep}");
        }
    }

    #[test]
    fn the_marked_files_are_among_the_files_kept() {
        let backed_up: Vec<&str> = crate::library_files::backup_files(&Default::default()).map(|f| f.name).collect();
        for f in marked_files().map(|(f, _)| f).chain(stamped_files()) {
            assert!(state_files().any(|k| k == f) || backed_up.contains(&f), "{f} marks a change but is not kept");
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

    /// One file per model: the pattern takes each that is there, and nothing that only looks like one.
    #[test]
    fn a_backup_holds_a_prototypes_file_for_each_model_and_nothing_that_only_looks_like_one() {
        let (_s, dir, mut j, c) = library("bk1-prototypes");
        for name in
            ["face-prototypes-a.json", "face-prototypes-b.json", "face-prototypes-a.json.tmp", "face-prototypes.json", "my-face-prototypes-a.json"]
        {
            std::fs::write(dir.join(name), name).unwrap();
        }
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        for held in ["face-prototypes-a.json", "face-prototypes-b.json"] {
            assert_eq!(std::fs::read_to_string(made.join(held)).unwrap(), held);
        }
        for not_held in ["face-prototypes-a.json.tmp", "face-prototypes.json", "my-face-prototypes-a.json"] {
            assert!(!made.join(not_held).exists(), "{not_held}");
        }
    }

    /// Of the folder the importer of another program's catalog keeps, the index is in a copy and the archives are not.
    #[test]
    fn a_backup_holds_the_import_index_and_not_the_archives_beside_it() {
        let (_s, dir, mut j, c) = library("bk1-interop");
        std::fs::create_dir_all(dir.join(INTEROP_DIR)).unwrap();
        std::fs::write(dir.join(LIGHTROOM_INDEX), b"{\"photos\":{},\"collections\":{}}").unwrap();
        std::fs::write(dir.join(INTEROP_DIR).join("lightroom-import-0.lca"), b"an archive").unwrap();
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        assert_eq!(std::fs::read(made.join(LIGHTROOM_INDEX)).unwrap(), b"{\"photos\":{},\"collections\":{}}");
        let inside: Vec<String> =
            std::fs::read_dir(made.join(INTEROP_DIR)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(inside, ["lightroom-index.json"], "the archive is left out");
    }

    /// A library with no import index is backed up without an `Interop` folder, and one whose `Interop` is a link to
    /// somewhere else is not followed there: the file it leads to is not the library's.
    #[test]
    fn a_missing_import_index_leaves_no_folder_and_a_linked_one_is_not_followed() {
        let (_s, dir, mut j, c) = library("bk1-interop-none");
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        assert!(!made.join(INTEROP_DIR).exists());
        #[cfg(unix)]
        {
            let (_s2, dir2, mut j2, c2) = library("bk1-interop-link");
            let elsewhere = dir2.join("elsewhere");
            std::fs::create_dir_all(&elsewhere).unwrap();
            std::fs::write(elsewhere.join("lightroom-index.json"), b"not the library's").unwrap();
            std::os::unix::fs::symlink(&elsewhere, dir2.join(INTEROP_DIR)).unwrap();
            let made2 = j2.backup(&c2, &dir2.join(BACKUPS_DIR), 0).unwrap();
            assert!(!made2.join(INTEROP_DIR).exists(), "the link was not followed");
            assert_eq!(crate::manifest::read(&made2).unwrap().unwrap().linked_left_out, [LIGHTROOM_INDEX], "and the backup says so");
        }
    }

    /// The fills moved elsewhere and linked back are not in a backup: it says so, and the last backup that holds them
    /// is not pruned away.
    #[cfg(unix)]
    #[test]
    fn linked_fills_are_said_to_be_left_out_and_their_last_backup_stays() {
        for keep in [1usize, 2, 3] {
            let (s, dir, mut j, c) = library(&format!("rsd-linked-fills-{keep}"));
            write_fills(&dir);
            let root = s.path().join("backups");
            let whole = j.backup(&c, &root, 0).unwrap();
            assert!(crate::manifest::read(&whole).unwrap().unwrap().linked_left_out.is_empty());
            let elsewhere = s.path().join("elsewhere");
            std::fs::rename(dir.join(GENFILL_DIR), &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, dir.join(GENFILL_DIR)).unwrap();
            let later: Vec<PathBuf> = (0..3).map(|_| j.backup(&c, &root, keep).unwrap()).collect();
            let manifest = crate::manifest::read(later.last().unwrap()).unwrap().unwrap();
            assert_eq!(manifest.linked_left_out, [GENFILL_DIR], "keep {keep}");
            assert_eq!(manifest.caches_left_out, None, "the fills are no cache");
            assert!(whole.join("genfill/7/ab12-0.lcpatch").is_file(), "keep {keep}: the only copy of the fills stays");
            let kept = later.iter().filter(|b| b.exists()).count();
            assert_eq!(kept, keep.min(3), "keep {keep}: the others are pruned as usual");
        }
    }

    /// The same for a file inside a folder of the copy (the import index, which the manifest lists as its folder): the
    /// last backup with the file stays, and a later one whose folder holds other things does not stand for it.
    #[cfg(unix)]
    #[test]
    fn a_linked_import_index_is_not_pruned_out_of_its_last_backup() {
        for keep in [1usize, 2, 3] {
            let (s, dir, mut j, c) = library(&format!("rsd-linked-index-{keep}"));
            std::fs::create_dir_all(dir.join(INTEROP_DIR)).unwrap();
            std::fs::write(dir.join(LIGHTROOM_INDEX), b"{}").unwrap();
            let root = s.path().join("backups");
            let whole = j.backup(&c, &root, 0).unwrap();
            let elsewhere = s.path().join("elsewhere");
            std::fs::rename(dir.join(INTEROP_DIR), &elsewhere).unwrap();
            std::os::unix::fs::symlink(&elsewhere, dir.join(INTEROP_DIR)).unwrap();
            let later: Vec<PathBuf> = (0..3).map(|_| j.backup(&c, &root, keep).unwrap()).collect();
            assert_eq!(crate::manifest::read(later.last().unwrap()).unwrap().unwrap().linked_left_out, [LIGHTROOM_INDEX], "keep {keep}");
            assert!(whole.join(LIGHTROOM_INDEX).is_file(), "keep {keep}: the only copy of the index stays");
            assert_eq!(later.iter().filter(|b| b.exists()).count(), keep.min(3), "keep {keep}: the others are pruned as usual");
        }
    }

    /// What stands for a name inside a folder of a copy is a file, or a folder with something in it.
    #[test]
    fn a_name_inside_a_copy_is_held_only_when_something_is_there() {
        let s = lcc_testkit::TempDir::new("lcc-catalog-has-content");
        std::fs::create_dir_all(s.path().join("empty")).unwrap();
        std::fs::create_dir_all(s.path().join("full")).unwrap();
        std::fs::write(s.path().join("full").join("a"), b"").unwrap();
        assert!(has_content(&s.path().join("full")) && has_content(&s.path().join("full").join("a")));
        assert!(!has_content(&s.path().join("empty")) && !has_content(&s.path().join("missing")));
    }

    /// A library file that is a link is copied through it, and named, since a restore will not replace a link.
    #[cfg(unix)]
    #[test]
    fn a_library_file_that_is_a_link_is_named_at_backup_time() {
        let (s, dir, _j, _c) = library("rsd-linked-file");
        assert!(linked_into_backup(&dir).is_empty());
        std::fs::write(s.path().join("shared-presets.json"), b"{}").unwrap();
        std::os::unix::fs::symlink(s.path().join("shared-presets.json"), dir.join("presets.json")).unwrap();
        // (one that leads nowhere is left out of the copy, and said to be by the backup itself)
        std::os::unix::fs::symlink(s.path().join("nothing"), dir.join("people.json")).unwrap();
        assert_eq!(linked_into_backup(&dir), ["presets.json"]);
        // the settings file is copied too, though it is not one of the listed library files
        std::fs::write(s.path().join("shared-settings.json"), b"{}").unwrap();
        let _ = std::fs::remove_file(dir.join(SETTINGS_FILE));
        std::os::unix::fs::symlink(s.path().join("shared-settings.json"), dir.join(SETTINGS_FILE)).unwrap();
        assert_eq!(linked_into_backup(&dir), ["presets.json", SETTINGS_FILE]);
    }

    /// A linked folder with nothing of the backup's behind it leaves nothing out.
    #[cfg(unix)]
    #[test]
    fn a_linked_folder_without_the_file_is_not_said_to_be_left_out() {
        let (s, dir, mut j, c) = library("rsd-linked-empty");
        let elsewhere = s.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.join(INTEROP_DIR)).unwrap();
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        assert!(crate::manifest::read(&made).unwrap().unwrap().linked_left_out.is_empty());
    }

    /// The copies kept before an upgrade are in the library's own folder wherever its backups go: both the chooser and
    /// the hint still find them.
    #[test]
    fn an_upgrade_copy_is_found_when_the_backups_go_elsewhere() {
        let (s, dir, _j, _c) = library("rsd-custom-root");
        let names = names_to_keep(&dir).unwrap();
        let kept = crate::upgrade_backup::keep_copy(&dir, 4, 5, &names, Point::default()).unwrap();
        let mut settings = CatalogSettings::load(&dir);
        settings.backup_dir = Some(s.path().join("elsewhere"));
        settings.save(&dir).unwrap();
        let listed = list_backups(&dir);
        assert_eq!(listed.iter().map(|b| (b.path.clone(), b.kind)).collect::<Vec<_>>(), [(kept.clone(), BackupKind::BeforeUpgrade)]);
        assert_eq!(latest_backup(&dir), Some(kept.clone()));
        // one in a shared backup folder names no library, so it is not taken for this one's
        let shared = s.path().join("elsewhere").join(kept.file_name().unwrap());
        std::fs::create_dir_all(&shared).unwrap();
        std::fs::write(shared.join(DB_FILE), b"another library's").unwrap();
        assert_eq!(list_backups(&dir).len(), 1);
        assert_eq!(latest_backup(&dir), Some(kept));
    }

    fn write_fills(dir: &Path) {
        std::fs::create_dir_all(dir.join("genfill").join("7").join("edge")).unwrap();
        std::fs::write(dir.join("genfill/7/ab12-0.lcpatch"), vec![3u8; 4000]).unwrap();
        std::fs::write(dir.join("genfill/7/ab12.json"), b"{\"made\":1}").unwrap();
        std::fs::write(dir.join("genfill/7/edge/cd34-0.lcpatch"), b"edge fill").unwrap();
    }

    /// The generative fills are in a backup whole, every level, unless the user switched them off.
    #[test]
    fn a_backup_holds_the_generative_fills_whole_unless_switched_off() {
        let (_s, dir, mut j, c) = library("bk1-genfill");
        write_fills(&dir);
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        assert_eq!(std::fs::read(made.join("genfill/7/ab12-0.lcpatch")).unwrap(), vec![3u8; 4000]);
        assert_eq!(std::fs::read(made.join("genfill/7/ab12.json")).unwrap(), b"{\"made\":1}");
        assert_eq!(std::fs::read(made.join("genfill/7/edge/cd34-0.lcpatch")).unwrap(), b"edge fill");
        let mut settings = CatalogSettings::load(&dir);
        assert!(settings.backup_genfill, "on unless turned off");
        settings.backup_genfill = false;
        settings.save(&dir).unwrap();
        let off = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        assert!(!off.join("genfill").exists(), "switched off");
        assert!(off.join(DB_FILE).is_file(), "and the rest is there");
    }

    /// The copy kept before an upgrade does not carry the fills: the upgrade does not touch them.
    #[test]
    fn the_copy_kept_before_an_upgrade_leaves_the_generative_fills_out() {
        let s = older_store("bk1-upgrade-fills", Some("11"));
        write_fills(s.path());
        let (_j, _c, report) = open(s.path());
        let kept = report.upgrade_backup.expect("an older store is kept before it is upgraded");
        assert!(kept.join(DB_FILE).is_file() && !kept.join("genfill").exists());
    }

    /// A settings file from before the switch existed has the fills on, and the choice is kept when saved.
    #[test]
    fn the_generative_fills_switch_is_on_by_default_and_is_kept() {
        let s = Scratch::new("bk1-switch");
        std::fs::write(s.path().join(SETTINGS_FILE), b"{\"keepBackups\":3}").unwrap();
        let mut settings = CatalogSettings::load(s.path());
        assert!(settings.backup_genfill && settings.backup_options().genfill);
        settings.backup_genfill = false;
        settings.save(s.path()).unwrap();
        let again = CatalogSettings::load(s.path());
        assert!(!again.backup_genfill && !again.backup_options().genfill && again.keep_backups == 3);
        assert!(CatalogSettings::new_library().backup_genfill, "a new library has them on");
    }

    /// A restore needs every kept name, folder or file; a library that has none of the optional ones is backed up as
    /// it always was, without them.
    #[test]
    fn a_library_without_the_optional_state_is_backed_up_without_it() {
        let (_s, dir, mut j, c) = library("k3-backup-absent");
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        for name in kept_state().map(|f| f.name.replace('*', "model")) {
            assert!(!made.join(&name).exists(), "{name} was not there to keep");
        }
        assert!(made.join(DB_FILE).is_file());
    }

    /// What a backup holds is all `Kept`: files left out of copies are not in one, whatever sits in the library folder.
    #[test]
    fn a_backup_holds_only_what_is_kept() {
        let (_s, dir, mut j, c) = library("k3-backup-only-kept");
        write_state_files(&dir);
        for left_out in ["view.json", "background-skipped.json", "import-finishing.json", "mystery.json"] {
            std::fs::write(dir.join(left_out), b"x").unwrap();
        }
        std::fs::create_dir_all(dir.join("thumbs")).unwrap();
        std::fs::write(dir.join("thumbs").join("a.jpg"), b"x").unwrap();
        std::fs::write(dir.join(INTEROP_DIR).join("lightroom-import-0.lca"), b"an archive").unwrap();
        let made = j.backup(&c, &dir.join(BACKUPS_DIR), 0).unwrap();
        let held: Vec<String> = std::fs::read_dir(&made).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        assert!(held.len() > state_files().count(), "{held:?}");
        for name in &held {
            // (`backup.json` is the backup's own: it says what the copy holds, and is not a file of the library)
            if name == crate::manifest::MANIFEST_FILE {
                continue;
            }
            match library_entry(name) {
                LibraryEntry::Kept => {}
                // a folder the copy takes one file of (`Interop/`): what it holds is named, and kept, one by one
                LibraryEntry::NotKept(_) => {
                    let inside: Vec<String> =
                        std::fs::read_dir(made.join(name)).unwrap().map(|e| format!("{name}/{}", e.unwrap().file_name().to_string_lossy())).collect();
                    assert!(
                        !inside.is_empty() && inside.iter().all(|f| files_to_keep().contains(&f.as_str())),
                        "{name} is in the backup: {inside:?}"
                    );
                }
                LibraryEntry::Unknown => panic!("{name} is unclassified"),
            }
        }
    }

    /// A cancel that arrives after the copy is checked and its manifest written, before the rename, still stops the backup:
    /// the flag is read once more last.
    #[test]
    fn a_cancel_that_comes_just_before_the_rename_stops_the_backup() {
        let (_s, dir, mut j, c) = library("bk23-late");
        let root = dir.join(BACKUPS_DIR);
        let job = j.backup_prepare(&c, &root, 0, Reason::Manual).unwrap();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = cancel.clone();
        BEFORE_PUBLISH.with(|h| *h.borrow_mut() = Some(Box::new(move |_| flag.store(true, std::sync::atomic::Ordering::Relaxed))));
        let r = job.run(&CopyControl { cancel: Some(&cancel), progress: None });
        BEFORE_PUBLISH.with(|h| *h.borrow_mut() = None);
        assert!(matches!(r, Err(BackupStop::Cancelled)), "{r:?}");
        assert!(!job.dest().exists() && !job.staging().exists());
        assert_eq!(latest_backup(&dir), None);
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

    #[test]
    fn the_snapshot_version_is_read_from_the_header_and_a_huge_body_is_streamed_past() {
        let s = Scratch::new("snap-version");
        let snap = s.path().join(SNAPSHOT);
        assert_eq!(snapshot_version(&snap), 0, "no file");
        std::fs::write(&snap, "").unwrap();
        assert_eq!(snapshot_version(&snap), 0, "empty");
        std::fs::write(&snap, "not json").unwrap();
        assert_eq!(snapshot_version(&snap), 0, "not a snapshot");
        std::fs::write(&snap, "{\"catalog\":{}}").unwrap();
        assert_eq!(snapshot_version(&snap), 0, "a header with no version says none");
        std::fs::write(&snap, "{\"version\":3,\"catalog\":{}}\n").unwrap();
        assert_eq!(snapshot_version(&snap), 3);
        // the version after a body of some megabytes: read through it, with nothing but the buffer held
        let body = format!("{{\"catalog\":{{\"photos\":[{}0]}},\"version\":4}}", "0,".repeat(4 << 20));
        std::fs::write(&snap, body).unwrap();
        assert_eq!(snapshot_version(&snap), 4);
        // anything after the document makes it no snapshot, as before it was read as a stream; blanks after it do not
        std::fs::write(&snap, "{\"version\":9}garbage").unwrap();
        assert_eq!(snapshot_version(&snap), 0, "trailing bytes");
        std::fs::write(&snap, "{\"version\":9} \n\n").unwrap();
        assert_eq!(snapshot_version(&snap), 9, "trailing blanks");
        std::fs::write(&snap, "{\"version\":9").unwrap();
        assert_eq!(snapshot_version(&snap), 0, "cut short");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_or_a_link_for_the_snapshot_says_no_version_and_is_not_opened() {
        let s = Scratch::new("snap-version-fifo");
        let snap = s.path().join(SNAPSHOT);
        if !fifo(&snap) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let at = snap.clone();
        assert_eq!(within_five_seconds(move || snapshot_version(&at)), 0);
        std::fs::remove_file(&snap).unwrap();
        let real = s.path().join("real.snap");
        std::fs::write(&real, "{\"version\":9}").unwrap();
        std::os::unix::fs::symlink(&real, &snap).unwrap();
        assert_eq!(snapshot_version(&snap), 0, "a link is never followed for the app's own file");
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_for_the_entry_file_is_refused_and_a_file_at_the_cap_is_read() {
        let s = Scratch::new("entry-file");
        let entry = s.path().join("entry.lcc");
        if !fifo(&entry) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let at = entry.clone();
        assert!(within_five_seconds(move || read_entry_file(&at).is_err()));
        std::fs::remove_file(&entry).unwrap();
        for (len, ok) in [(MAX_ENTRY_FILE - 1, true), (MAX_ENTRY_FILE, true), (MAX_ENTRY_FILE + 1, false)] {
            std::fs::write(&entry, vec![b' '; usize::try_from(len).unwrap()]).unwrap();
            assert_eq!(read_entry_file(&entry).is_ok(), ok, "{len} bytes");
        }
    }
}
