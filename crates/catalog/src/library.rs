//! Native catalog directory layout: entry point, v4 `redb` store, op log, settings, backups, and v3->v4 migration.
//!
//! ```text
//! My Catalog/
//!   My Catalog.<catalog_ext>   entry point (what File → Open Catalog… picks; JSON, see EntryFile)
//!   catalog.redb               the v4 store (crate::db)
//!   catalog.log                op log: undo journal, change feed, crash safety (crate::journal)
//!   catalog.snap               a stub that makes builds before v4 refuse the folder, untouched
//!   catalog-settings.json      backup schedule, backup folder, last backup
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
    use std::io::Read;
    if dir.join(DB_FILE).exists() {
        return false;
    }
    let mut head = [0u8; 64];
    let snap = std::fs::File::open(dir.join(SNAPSHOT)).ok().and_then(|mut f| f.read(&mut head).ok()).map(|n| head.get(..n).unwrap_or(&[]).to_vec());
    match snap {
        // Never upgrade another app's catalog in place.
        Some(start) => !start.starts_with(STUB.trim_end().as_bytes()) && foreign_format(dir).is_none(),
        None => std::fs::metadata(dir.join(LOG)).is_ok_and(|m| m.len() > 0),
    }
}

/// Returns foreign `"format"` string if `catalog.snap` belongs to another app; `None` otherwise.
pub fn foreign_format(dir: &Path) -> Option<String> {
    use std::io::Read;
    let mut head = vec![0u8; 512];
    let n = std::fs::File::open(dir.join(SNAPSHOT)).ok()?.read(&mut head).ok()?;
    let head = String::from_utf8_lossy(head.get(..n)?).into_owned();
    let rest = head.split_once("\"format\"")?.1.trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let format = rest.split_once('"')?.0;
    (format != crate::journal::FORMAT && format != crate::journal::V4_FORMAT).then(|| format.to_string())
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
    prepare_upgrade_inner(dir).map_err(|e| match e {
        CatalogError::Corrupt(m) => CatalogError::Corrupt(format!("{m}. {}", backup_hint(dir))),
        e => e,
    })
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
    if log_path.exists() {
        let file = std::fs::File::open(&log_path).map_err(ioe)?;
        crate::journal::refuse_newer_records_in(std::io::BufReader::new(file))?;
    }
    let _running = crate::progress::Running::start(MigrationKind::FormatBump, dir.display().to_string());
    // Close db before copying so on-disk file is quiescent.
    drop(db);
    crate::upgrade_backup::keep_copy(dir, stored, crate::journal::VERSION, &[DB_FILE, LOG, SNAPSHOT])?;
    db = CatalogDb::open(&db_path)?;
    crate::progress::phase(MigrationPhase::Finishing, 0, 0);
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
        Self::open_v4_inner(store, dir).map_err(|e| match e {
            CatalogError::Corrupt(m) => CatalogError::Corrupt(format!("{m}. {}", backup_hint(dir))),
            e => e,
        })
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
            let kept = crate::upgrade_backup::keep_copy(dir, stored, crate::journal::VERSION, &[DB_FILE, LOG, SNAPSHOT])?;
            report.upgrade_backup = Some(kept);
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
    let settings = CatalogSettings::load(dir);
    let root = settings.backup_root(dir);
    let id = settings.library_id.as_deref().filter(|id| !id.is_empty());
    let own_root = root == dir.join(BACKUPS_DIR);
    std::fs::read_dir(&root)
        .ok()?
        .take(MAX_BACKUP_SCAN)
        .filter_map(|e| e.ok().map(|e| e.path()))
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
    const MAX_SETTINGS: u64 = 16 << 20;
    let file = folder.join(SETTINGS_FILE);
    if std::fs::metadata(&file).ok()?.len() > MAX_SETTINGS {
        return None;
    }
    let named: Named = serde_json::from_slice(&std::fs::read(&file).ok()?).ok()?;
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

fn read_settings<T: serde::de::DeserializeOwned>(file: &Path) -> std::result::Result<Option<T>, (bool, String)> {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err((false, e.to_string())),
    };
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
    let from = std::fs::read(dir.join(SNAPSHOT)).ok().and_then(|b| serde_json::from_slice::<Header>(&b).ok()).map_or(0, |h| h.version);
    // copy first: the v3 files, checked, before anything of the library is written
    let backup = crate::upgrade_backup::keep_copy(dir, from, VERSION, &[SNAPSHOT, LOG])?;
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
            (Some(every), Some(last)) => now.saturating_sub(last) >= every,
        }
    }
    pub fn backup_wanted(&self, now: i64, mark: Option<&str>) -> bool {
        self.backup_due(now) && (mark.is_none() || self.backup_mark.as_deref() != mark)
    }
    pub fn backup_root(&self, dir: &Path) -> PathBuf {
        self.backup_dir.clone().unwrap_or_else(|| dir.join(BACKUPS_DIR))
    }
}

/// prefs.json larger than this counts by its size in [`Journal::backup_mark`] (ours are far smaller).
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

    /// Stable mark of `(seq, prefs.json)` to detect changes since last backup.
    pub fn backup_mark(&self) -> Result<String> {
        let dir = self.db_dir()?;
        let mut h = Fnv::default();
        h.write(&self.seq().to_le_bytes());
        // (a file too large to be one of ours, or unreadable, counts by its size)
        let prefs = dir.join("prefs.json");
        match std::fs::metadata(&prefs) {
            Ok(m) if m.len() <= MAX_MARKED_FILE => h.write(&std::fs::read(&prefs).unwrap_or_default()),
            Ok(m) => h.write(&m.len().to_le_bytes()),
            Err(_) => h.write(b"-"),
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
        let dest = new_backup_folder(root, &stamp(now_secs()))?;
        // (the library's prefs.json too, where the app keeps its presets: gathered back from a backup)
        let mut files = vec![DB_FILE.to_string(), LOG.to_string(), SNAPSHOT.to_string(), SETTINGS_FILE.to_string(), "prefs.json".to_string()];
        if let Some(e) = find_entry(&dir).and_then(|e| e.file_name().map(|n| n.to_string_lossy().into_owned())) {
            files.push(e);
        }
        // each file synced and read back, and the folder synced: older backups are pruned, and the
        // restore hint names this one, only once it is on disk whole. A backup that fails is removed,
        // so it is never taken for the newest.
        let made = crate::upgrade_backup::copy_synced(&dir, &dest, &files).map_err(|e| CatalogError::Io(e.to_string())).and_then(|()| {
            let mut copy = CatalogDb::open(&dest.join(DB_FILE))?;
            if !copy.check_integrity()? {
                return Err(CatalogError::Corrupt(format!("the backup in {} failed its integrity test", dest.display())));
            }
            Ok(())
        });
        if let Err(e) = made {
            if let Err(rm) = std::fs::remove_dir_all(&dest) {
                log::warn!("catalog: can't remove the failed backup {}: {rm}", dest.display());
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

/// Create unique `root/<time>[-N]` folder sorting after all existing backups for `time`.
fn new_backup_folder(root: &Path, time: &str) -> Result<PathBuf> {
    let first = std::fs::read_dir(root)
        .ok()
        .into_iter()
        .flatten()
        .take(MAX_BACKUP_SCAN)
        .filter_map(|e| e.ok().and_then(|e| e.file_name().to_str().and_then(stamp_order).filter(|(t, _)| *t == time).map(|(_, n)| n)))
        .max()
        .map_or(1, |n| n.saturating_add(1));
    for n in first..first.saturating_add(1000) {
        let dest = root.join(if n == 1 { time.to_string() } else { format!("{time}-{n}") });
        match std::fs::create_dir(&dest) {
            Ok(()) => return Ok(dest),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(CatalogError::Io(format!("backup folder {}: {e}", dest.display()))),
        }
    }
    Err(CatalogError::Io(format!("no free backup folder name for {time} in {}", root.display())))
}

/// Delete oldest scheduled backups of `id` beyond `keep`; leaves pre-upgrade and foreign backups untouched.
fn prune_backups(root: &Path, keep: usize, id: &str, own_root: bool) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    let mut dirs: Vec<PathBuf> = rd
        .take(MAX_BACKUP_SCAN)
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| backup_folder(p, Some(id), own_root) == Some(BackupFolder::Scheduled))
        .collect();
    // oldest first: by time, then by the `-<n>` of backups made in one second (`-10` after `-9`)
    dirs.sort_by_cached_key(|p| p.file_name().and_then(|n| n.to_str()).and_then(stamp_order).map(|(t, n)| (t.to_string(), n)));
    let excess = dirs.len().saturating_sub(keep);
    for d in dirs.into_iter().take(excess) {
        if let Err(e) = std::fs::remove_dir_all(&d) {
            log::warn!("catalog: can't remove old backup {}: {e}", d.display());
        }
    }
}
