//! Native catalog directory layout: entry point, v4 `redb` store, op log, settings, backups, and v3->v4 migration.
//!
//! ```text
//! My Catalog/
//!   My Catalog.<catalog_ext>   entry point (what File → Open Catalog… picks; JSON, see EntryFile)
//!   catalog.redb               the v4 store (crate::db)
//!   catalog.log                op log: undo journal, change feed, crash safety (crate::journal)
//!   catalog.snap               a stub that makes builds before v4 refuse the folder, untouched
//!   catalog-settings.json      backup schedule, backup folder, last backup
//!   prefs.json, presets.json,  what the app keeps in the library folder when the library keeps its own store
//!   folder-stamps.json         (see [`LIBRARY_STATE_FILES`]; written by the engine, kept and restored with the catalog)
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

/// What the app (`lcc_engine`) writes into a library's folder beside the catalog: the library's `prefs.json`, the
/// develop presets/folders/favourites in `presets.json` (written when the library keeps its own store, and in every
/// session without an app store), and the watched folders' last poll in `folder-stamps.json`. THE list of them:
/// every copy of "the library's files" (the scheduled backup, the pre-upgrade copy, the change mark) consumes it, so
/// a restore brings back what the user set up, not just the catalog. (`view.json`, the last source/sort/selection, is
/// left out on purpose: it is where the user left off, not something set up, and it is rewritten on every close.)
pub const LIBRARY_STATE_FILES: [&str; 3] = ["prefs.json", "presets.json", "folder-stamps.json"];

/// The files of [`LIBRARY_STATE_FILES`] whose change makes a backup worth taking ([`Journal::backup_mark`]). Not the
/// folder stamps: they change at every poll of a watched folder, which is not the user's work.
const MARKED_STATE_FILES: [&str; 2] = ["prefs.json", "presets.json"];

/// Everything of a library to keep before an upgrade or in a backup, except the entry file and the settings file
/// (each caller adds those).
fn files_to_keep() -> Vec<&'static str> {
    STORE_FILES.iter().chain(LIBRARY_STATE_FILES.iter()).copied().collect()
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
    let v3_files: Vec<&str> = [SNAPSHOT, LOG].into_iter().chain(LIBRARY_STATE_FILES).collect();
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
/// when there is none.
fn mix_file(h: &mut Fnv, path: &Path, max: u64, absent: &[u8]) {
    match std::fs::metadata(path) {
        Ok(m) if m.len() <= max => match std::fs::read(path) {
            Ok(bytes) => h.write(&bytes),
            Err(_) => h.write(&m.len().to_le_bytes()),
        },
        Ok(m) => h.write(&m.len().to_le_bytes()),
        Err(_) => h.write(absent),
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

    /// Stable mark of `(seq, prefs.json, presets.json)` to detect changes since last backup.
    pub fn backup_mark(&self) -> Result<String> {
        let dir = self.db_dir()?;
        let mut h = Fnv::default();
        h.write(&self.seq().to_le_bytes());
        for (i, name) in MARKED_STATE_FILES.iter().enumerate() {
            // (a library without prefs.json is marked as it always was; one without presets.json adds nothing)
            mix_file(&mut h, &dir.join(name), MAX_MARKED_FILE, if i == 0 { b"-" } else { b"" });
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
        // restore brings back the presets and folder stamps too)
        let mut files: Vec<String> = files_to_keep().into_iter().map(str::to_string).collect();
        files.push(SETTINGS_FILE.to_string());
        if let Some(e) = find_entry(&dir).and_then(|e| e.file_name().map(|n| n.to_string_lossy().into_owned())) {
            files.push(e);
        }
        // each file synced and read back, and the folder synced: older backups are pruned, and the
        // restore hint names this one, only once it is on disk whole. It is built under a hidden `.partial` name that
        // no backup listing takes for a backup, and takes its own only by the rename at the end: a crash or power
        // loss part-way leaves nothing that looks like the newest backup. A backup that fails is removed.
        let made = crate::upgrade_backup::copy_synced(&dir, &staging, &files).map_err(|e| CatalogError::Io(e.to_string())).and_then(|()| {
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
        crate::safe_file::sync_dir(root);
        let mut settings = CatalogSettings::load(&dir);
        settings.last_backup = Some(now_secs());
        settings.backup_mark = mark;
        settings.save(&dir)?;
        if keep > 0 {
            prune_backups(root, keep, &id, root == dir.join(BACKUPS_DIR));
        }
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

/// The hidden folder a backup of library `id` is built in until it is whole: `.<name>.<id>.partial`.
fn partial_name(name: &str, id: &str) -> String {
    format!(".{name}.{id}{PARTIAL_SUFFIX}")
}

/// Remove the unfinished backups of library `id` a crash or power loss left in `root` (another library's, in a
/// backup folder they share, are not ours to remove).
fn remove_stale_partials(root: &Path, id: &str) {
    let ours = format!(".{id}{PARTIAL_SUFFIX}");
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

    /// What the engine writes into a library folder (engine library.rs, app_store.rs, folder_watch.rs: these are its names,
    /// spelled out here on purpose: the test is that the backup holds what the engine writes), each with its own bytes.
    const ENGINE_FILES: [&str; 3] = ["prefs.json", "presets.json", "folder-stamps.json"];

    fn write_state_files(dir: &Path) {
        for (i, name) in ENGINE_FILES.iter().enumerate() {
            std::fs::write(dir.join(name), format!("{{\"file\":{i}}}")).unwrap();
        }
    }

    fn assert_state_files_in(folder: &Path) {
        for (i, name) in ENGINE_FILES.iter().enumerate() {
            let kept = std::fs::read(folder.join(name)).unwrap_or_else(|e| panic!("{name} is not in {}: {e}", folder.display()));
            assert_eq!(kept, format!("{{\"file\":{i}}}").into_bytes(), "{name}");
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
        for f in MARKED_STATE_FILES {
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
        // the snapshot head and a backup's settings
        let snap = s.path().join(SNAPSHOT);
        assert!(fifo(&snap));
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
