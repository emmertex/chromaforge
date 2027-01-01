//! A persistent library: a directory holding the catalog (op log + snapshot), user presets, last view state and
//! preview cache.
//!
//! ```text
//! <Name> Library/
//!   catalog.snap   catalog.log      (lcc-catalog journal)
//!   presets.json   view.json        (user presets + favourites; last source/sort/selection)
//!   prefs.json     (library preferences: XMP sidecars, import defaults, cache size, last export)
//!   thumbs/        (rendered thumbnail cache, safe to delete)
//!   Originals/     (photos imported with "copy into library")
//! ```
//!
//! Files live in [`Store`]s: a directory ([`FsStore`]) natively, or any implementation via [`Session::open_library_in`]
//! (the browser build uses OPFS or IndexedDB).
//!
//! Every top-level [`Session::execute`] persists the ops it produced: with `wait_for_catalog_log` set (the control
//! channel, the CLI) they are fsynced before it returns, so a crash loses at most the command in flight. Without it
//! (the UI) `execute` returns once the log thread has the bytes, so a crash or power cut can lose what is still queued
//! there; a failed write is learned at the next command or frame ([`Session::persist_if_dirty`]) and saved by a
//! snapshot. On write failure the command returns [`EngineError::NotSaved`]: the change stays applied and
//! queued, every later save retries the queue ([`Session::unsaved`] reports it meanwhile). The log is compacted into a
//! snapshot when it grows (see [`lcc_catalog::SnapshotPolicy`]; worker thread on native, see [`lcc_catalog::journal`])
//! and on [`Session::close_library`].

use std::path::{Path, PathBuf};

use lcc_catalog::{FsStore, Journal, LibraryLock, LoadReport, Store};
use lcc_develop::Preset;
use serde::{Deserialize, Serialize};

use crate::presets_save::Outcome;
// (the limit `profileEdits` has, for presets.json's hidden-profile list and camera-body map too)
use crate::profile_edits::MAX_ENTRIES as PROFILE_LIST_CAP;
use crate::{EngineError, LibrarySource, Result, Selection, Session};

/// The catalog migration (v3 → v4) running in this process, if any: what frontends show while
/// [`migrate_library`] runs on a worker thread.
pub fn migration_progress() -> Option<lcc_catalog::progress::MigrationProgress> {
    lcc_catalog::progress::migration()
}

/// How far the catalog being opened has come while its store is read (bytes, then photo records),
/// if one is being read: what frontends show while a library opens on a worker thread.
pub fn open_progress() -> Option<lcc_catalog::progress::OpenProgress> {
    lcc_catalog::progress::opening()
}

/// Whether opening the library in `dir` first upgrades its catalog (a one-time step that takes
/// tens of seconds for a library of hundreds of thousands of photos).
#[cfg(not(target_arch = "wasm32"))]
pub fn needs_migration(dir: &Path) -> bool {
    lcc_catalog::library::needs_migration(dir)
}

/// Upgrade the catalog of the library in `dir` without opening it in a session, so a frontend
/// can run it on a worker thread and show [`migration_progress`]; [`Session::open_library`] is
/// then a plain open. The library is locked meanwhile (another process using it: `LibraryInUse`).
/// `Ok(true)` when it was upgraded.
#[cfg(not(target_arch = "wasm32"))]
pub fn migrate_library(dir: &Path) -> Result<bool> {
    let _lock = LibraryLock::acquire(dir, &program_name()).map_err(|e| EngineError::LibraryInUse(e.to_string()))?;
    lcc_catalog::restore_apply::guard(dir)?;
    Ok(lcc_catalog::library::migrate(dir)?)
}

/// Prepare the library in `dir` for opening without a session, so a frontend can run it on a
/// worker thread and show [`migration_progress`] while its window is up: the v3 → v4 migration
/// ([`migrate_library`]), or a v4 store's format bump — the byte-verified backup copy after an
/// update, which over a store of gigabytes is most of the wait. [`Session::open_library`]
/// afterwards finds the current format and is quick. The library is locked meanwhile (another
/// process using it: `LibraryInUse`). `Ok(true)` when something was upgraded.
#[cfg(not(target_arch = "wasm32"))]
pub fn prepare_library(dir: &Path) -> Result<bool> {
    if needs_migration(dir) {
        return migrate_library(dir);
    }
    let _lock = lock_library(dir)?;
    Ok(lcc_catalog::library::prepare_upgrade(dir)?)
}

/// A library's catalog read and locked by [`load_catalog`], on a worker thread, for
/// [`Session::stage_catalog`]: the slow part of opening a large library (reading its store,
/// replaying the log), so the interface's thread only swaps it in (#979).
pub struct LoadedCatalog {
    dir: PathBuf,
    journal: Journal,
    catalog: lcc_catalog::Catalog,
    report: LoadReport,
    lock: LibraryLock,
}

impl LoadedCatalog {
    /// The library folder it was read from.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Its number of photos.
    pub fn len(&self) -> usize {
        self.catalog.len()
    }

    /// Whether it holds no photos.
    pub fn is_empty(&self) -> bool {
        self.catalog.len() == 0
    }
}

/// Read the catalog of the library in `dir` (creating it when there is none, as opening does)
/// and hold its lock, without touching any session: the part of [`Session::open_library`] that
/// takes time on a large library, for a worker thread. Run [`prepare_library`] first. A
/// Lightroom folder or a library in use is the same error the open gives.
pub fn load_catalog(dir: &Path) -> Result<LoadedCatalog> {
    if let Some(place) = crate::lightroom_folder::lightroom_catalog_at(dir) {
        return Err(EngineError::LightroomCatalog { path: dir.to_path_buf(), catalog: place.catalog });
    }
    let dir = resolve_dir(dir)?;
    let lock = lock_library(&dir)?;
    let store = FsStore::open(&dir).map_err(|e| EngineError::Other(format!("can't open catalog {}: {e}", dir.display())))?;
    let (journal, catalog, report) = Journal::open(Box::new(store))?;
    // the first view of a large library builds the catalog's indexes and the order of its photos
    // (kept in the catalog, valid until the photos change): built here, not in the open's frame
    let _ = catalog.query(&lcc_catalog::Filter::default(), &lcc_catalog::Sort::default());
    Ok(LoadedCatalog { dir, journal, catalog, report, lock })
}

/// Lock the library in `dir` for this process, creating the folder (and its parents) first: a library
/// folder that doesn't exist yet is a new library, opened as a first run is (issue #1941). Locking a
/// folder that isn't there would fail to create `catalog.lock` and open the library unprotected, with a
/// warning. A folder that can't be created is an error naming it and why; another program holding
/// the lock is [`EngineError::LibraryInUse`].
fn lock_library(dir: &Path) -> Result<LibraryLock> {
    std::fs::create_dir_all(dir).map_err(|e| EngineError::Other(format!("can't create the library folder {}: {e}", dir.display())))?;
    let lock = LibraryLock::acquire(dir, &program_name()).map_err(|e| EngineError::LibraryInUse(e.to_string()))?;
    // (after the lock, so that no other program finishes or starts a restore between the look and the open; the lock is
    // let go with the error: a restore's own finish and roll back take theirs themselves)
    #[cfg(not(target_arch = "wasm32"))]
    lcc_catalog::restore_apply::guard(dir)?;
    Ok(lock)
}

/// The library folder `path` names. A library is a folder; naming one of its own files
/// (`catalog.snap`, `catalog.log`, `catalog.lock`) means the folder that holds it. Any other
/// existing file is an error that says so, instead of the OS's "File exists" from creating the
/// folder.
pub fn resolve_dir(path: &Path) -> Result<PathBuf> {
    if !path.is_file() {
        return Ok(path.to_path_buf());
    }
    let own = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| [lcc_catalog::journal::SNAPSHOT, lcc_catalog::journal::LOG, lcc_catalog::lock::LOCK].contains(&n));
    if !own {
        return Err(EngineError::Other(format!("{} is a file; a catalog is a folder", path.display())));
    }
    Ok(match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(dir) => dir.to_path_buf(),
        None => PathBuf::from("."),
    })
}

/// A restore of the library in `dir` did not finish (or left a record that can't be read): its files are part one catalog's and
/// part another's, and nothing opens, reads or merges it until the restore is finished or rolled back. Never on the web.
pub fn restore_unfinished(dir: &Path) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        lcc_catalog::restore_journal::unfinished(dir)
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = dir;
        false
    }
}

/// Whether `dir` already holds a library (its catalog files).
pub fn is_library(dir: &Path) -> bool {
    // (a folder a restore left half done holds neither file for a moment, and is still the library: the open says why it won't)
    #[cfg(not(target_arch = "wasm32"))]
    if lcc_catalog::restore_journal::exists(dir) {
        return true;
    }
    dir.join(lcc_catalog::journal::SNAPSHOT).is_file() || dir.join(lcc_catalog::journal::LOG).is_file()
}

/// Library directory name inside the user's Pictures folder.
pub const DEFAULT_NAME: &str = lcc_brand::LIBRARY_DEFAULT;

/// The default library location: `{ENV_PREFIX}_LIBRARY` if set, else `~/Pictures/<`[`DEFAULT_NAME`]`>`
/// (`%USERPROFILE%\Pictures\…` on Windows; the host's [`lcc_brand::PlatformDirs::pictures`] on Android). When that folder doesn't exist but a library under a
/// previous default name does ([`lcc_brand::library_default_names`]), that one is used, so an
/// existing library keeps opening after a rename.
pub fn default_dir() -> Option<PathBuf> {
    if let Some(p) = lcc_brand::env_os("LIBRARY").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    // a host without a home folder (Android) says where pictures go
    if let Some(d) = lcc_brand::platform_dirs() {
        return Some(default_in(&d.pictures));
    }
    let home = if cfg!(windows) { std::env::var_os("USERPROFILE") } else { std::env::var_os("HOME") }?;
    Some(default_in(&PathBuf::from(home).join("Pictures")))
}

/// The default library folder inside `pictures`: the current name, unless only a previous one exists.
pub fn default_in(pictures: &Path) -> PathBuf {
    let current = pictures.join(DEFAULT_NAME);
    if current.exists() {
        return current;
    }
    lcc_brand::library_default_names().into_iter().skip(1).map(|n| pictures.join(n)).find(|p| p.is_dir()).unwrap_or(current)
}

pub struct Library {
    /// The library directory, or a descriptive pseudo-path when the library isn't on disk.
    pub dir: PathBuf,
    /// The library is a real directory: photos can be copied into `Originals/` and thumbnails are
    /// cached in `thumbs/`.
    pub on_disk: bool,
    pub(crate) journal: Journal,
    /// The number of the catalog's last change as it was opened.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) opened_seq: u64,
    /// The activity-stack row of the background compaction in flight (issue #448): held exactly
    /// while [`Journal::snapshot_running`], by [`Session::sync_compaction_row`].
    compaction_row: Option<crate::activity::TaskGuard>,
    /// presets.json, view.json, prefs.json (and the unfinished import, [`crate::finishing`]).
    pub(crate) files: Box<dyn Store>,
    /// What happened when the catalog was loaded.
    pub report: LoadReport,
    /// Last persistence error (shown by the UI; ops stay pending and are retried).
    pub last_error: Option<String>,
    /// Why the last append of queued ops failed; `None` once a save succeeds. While set, changes
    /// exist only in memory ([`Session::unsaved`]).
    pub unsaved_error: Option<String>,
    /// Why the last write of presets.json failed; `None` once it is written. While set, the preset
    /// changes exist only in memory and count as unsaved ([`Session::unsaved`], issue #2266).
    presets_error: Option<String>,
    /// When the frame loop may retry a failed append ([`Session::persist_if_dirty`] backs off).
    retry_at: Option<web_time::Instant>,
    /// What forgetting untouched Local records did when the library opened.
    pub forgot_local: Option<lcc_catalog::ForgetPlan>,
    /// What presets.json holds (see [`PresetsSaved`]).
    presets_saved: PresetsSaved,
    view_written: Vec<u8>,
    /// Settings files that were unreadable or damaged when the library opened (`library.info` →
    /// `settingsWarnings`; shown by the UI once, see [`Session::take_library_warnings`]).
    pub settings_warnings: Vec<String>,
    warnings_reported: usize,
    /// Settings files that couldn't be read or set aside: never overwritten this session.
    blocked: Vec<&'static str>,
    /// Keeps other processes out of this library while it's open (last: released after the
    /// journal's background snapshot has landed).
    lock: Option<LibraryLock>,
    /// The library keeps its own presets, profiles and habits (its prefs.json says so, or there is
    /// no app store); otherwise the app store holds them ([`crate::app_store`]).
    pub own_store: bool,
    /// The library asked to keep its own (`storeWithLibrary` in prefs.json).
    pub store_with_library: bool,
    /// While the app store holds them: the library's own copies of those prefs.json keys, as read,
    /// written back unchanged.
    frozen: serde_json::Map<String, serde_json::Value>,
}

/// Where a library's files live (see [`Session::open_library_in`]).
pub struct LibraryStores {
    /// Shown as the library's location (`library.info`).
    pub dir: PathBuf,
    /// The catalog journal (`catalog.snap`, `catalog.log`).
    pub catalog: Box<dyn Store>,
    /// presets.json, view.json, prefs.json.
    pub files: Box<dyn Store>,
    /// `dir` is a real directory (enables `Originals/` copies and the `thumbs/` disk cache).
    pub on_disk: bool,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct PresetsFile {
    pub user: Vec<Preset>,
    pub folders: Vec<String>,
    pub favorites: Vec<String>,
    /// Presets marked At Import, and those hidden from the panel and pickers (any preset, built-in too).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub at_import: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden: Vec<String>,
    /// Built-in presets renamed or moved to another group in the Presets Manager.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub builtin_names: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub builtin_groups: std::collections::BTreeMap<String, String>,
    /// Favourite profiles, and the recently applied ones (newest first).
    pub profile_favorites: Vec<String>,
    pub profile_recent: Vec<String>,
    /// Profiles the Profile Manager hides.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) profile_hidden: Vec<String>,
    /// The Profile Manager's renames, regroupings, order and removed looks.
    #[serde(skip_serializing_if = "crate::profile_edits::ProfileEdits::is_empty")]
    pub(crate) profile_edits: crate::profile_edits::ProfileEdits,
    /// Each camera body's camera profile.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub(crate) body_profiles: std::collections::BTreeMap<String, String>,
}

/// The state presets.json was last written (or read) from. Saving checks the preset list's
/// generation and the small profile lists before serializing anything: with a 10 000-preset
/// collection presets.json is ~40 MB, and serializing it after every command made each slider
/// tick take seconds.
#[derive(Default)]
pub(crate) struct PresetsSaved {
    generation: u64,
    folders: Vec<String>,
    profile_favorites: Vec<String>,
    profile_recent: Vec<String>,
    profile_hidden: Vec<String>,
    profile_edits: crate::profile_edits::ProfileEdits,
    body_profiles: std::collections::BTreeMap<String, String>,
    at_import: Vec<String>,
    hidden: Vec<String>,
    builtin_names: std::collections::BTreeMap<String, String>,
    builtin_groups: std::collections::BTreeMap<String, String>,
    /// Hash of the bytes written: a list borrowed mutably but left as it was isn't rewritten.
    hash: u64,
}

impl PresetsSaved {
    pub(crate) fn state_of(s: &Session) -> PresetsSaved {
        PresetsSaved {
            generation: s.presets.generation(),
            folders: s.preset_folders.clone(),
            profile_favorites: s.profile_favorites.clone(),
            profile_recent: s.profile_recent.clone(),
            profile_hidden: s.profile_hidden.clone(),
            profile_edits: s.profile_edits.clone(),
            body_profiles: s.body_profiles.clone(),
            at_import: s.preset_at_import.clone(),
            hidden: s.preset_hidden.clone(),
            builtin_names: s.preset_builtin_names.clone(),
            builtin_groups: s.preset_builtin_groups.clone(),
            hash: 0,
        }
    }

    /// `s` changed its presets or profile lists since this state.
    pub(crate) fn differs(&self, s: &Session) -> bool {
        // (every field named: a field added to the struct fails to compile here until it is compared)
        let PresetsSaved {
            generation,
            folders,
            profile_favorites,
            profile_recent,
            profile_hidden,
            profile_edits,
            body_profiles,
            at_import,
            hidden,
            builtin_names,
            builtin_groups,
            hash: _,
        } = self;
        *generation != s.presets.generation()
            || *folders != s.preset_folders
            || *profile_favorites != s.profile_favorites
            || *profile_recent != s.profile_recent
            || *profile_hidden != s.profile_hidden
            || *profile_edits != s.profile_edits
            || *body_profiles != s.body_profiles
            || *at_import != s.preset_at_import
            || *hidden != s.preset_hidden
            || *builtin_names != s.preset_builtin_names
            || *builtin_groups != s.preset_builtin_groups
    }
}

pub(crate) fn bytes_hash(b: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    h.finish()
}

#[cfg(test)]
thread_local! {
    static PRESETS_SERIALIZED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many times this thread serialized the preset list (tests).
#[cfg(test)]
pub(crate) fn presets_serialized() -> usize {
    PRESETS_SERIALIZED.with(|c| c.get())
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ViewFile {
    source: LibrarySource,
    #[serde(skip_serializing_if = "String::is_empty")]
    memories_day: String,
    browse: Option<crate::Browse>,
    /// The folder a `libraryFolder` source shows.
    library_folder: Option<String>,
    /// Show Photos in Subfolders turned off (`false` is the default, so it is written only when off).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    folder_direct: bool,
    /// The sources shown together (`library.source {sources}`), `source` first; absent for one source.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    union: Vec<crate::UnionMember>,
    /// Lock Filters turned off (`true` is the default, so it is written only when off).
    #[serde(skip_serializing_if = "Option::is_none")]
    lock_filters: Option<bool>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    remember_filters: bool,
    // No filter: a library opens unfiltered. A date, keyword or person left over from the last session
    // would silently hide photos, with only a small badge to say so.
    sort: lcc_catalog::Sort,
    selection: Selection,
    /// The photos of the last export (the Previous Export source).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    previous_export: Vec<lcc_catalog::PhotoId>,
}

/// The error of a save that failed: a full drive is told by the catalog error's kind, never by its text.
fn not_saved(why: &lcc_catalog::CatalogError, reason: String) -> EngineError {
    if matches!(why, lcc_catalog::CatalogError::StorageFull(_)) { EngineError::DiskFull(reason) } else { EngineError::NotSaved(reason) }
}

impl Library {
    /// An import's chunk (or ending) is applied to the catalog and its checkpoint did not land: it counts as a lost change, which
    /// the engine's rescue snapshot saves, the chunk and its journal rows together, and nothing else can save a part of it: an
    /// append is refused while a change is lost ([`Journal::append`]), so an edit made meanwhile waits for that snapshot too.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn note_unsaved_chunk(&mut self, why: &str) {
        self.journal.note_unsaved(1);
        self.last_error = Some(why.to_string());
        self.unsaved_error = Some(why.to_string());
        self.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
    }

    /// An import's chunk is in the store: whatever was said of the last save no longer holds.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn note_chunk_saved(&mut self) {
        self.last_error = None;
        self.unsaved_error = None;
        self.retry_at = None;
    }

    /// A presets.json save failed (`why`): presets count as unsaved; the frame loop retries after a backoff. Arms both,
    /// for every writer of the file (saver thread, inline write).
    fn presets_failed(&mut self, why: impl std::fmt::Display) {
        self.presets_error = Some(format!("presets: {why}"));
        self.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
    }

    /// Take in what the catalog's log thread made durable since, and keep a write it failed as the library's unsaved
    /// error (the ops it lost count in [`Journal::lost`] until a snapshot saves them). Natively an append only hands
    /// its bytes over, so this is where a full disk or a dropped share is learned.
    fn poll_log(&mut self) {
        if let Err(e) = self.journal.check_log() {
            self.last_error = Some(e.to_string());
            self.unsaved_error = Some(e.to_string());
        }
    }

    /// A small file of the library's own (`people.json`): `None` when missing.
    pub(crate) fn read_file(&mut self, name: &str) -> std::io::Result<Option<Vec<u8>>> {
        self.files.read(name)
    }

    /// Replace a small file of the library's own atomically.
    pub(crate) fn write_file(&mut self, name: &str, data: &[u8]) -> std::io::Result<()> {
        self.files.write_atomic(name, data)
    }

    /// Make what was appended to the catalog log durable (a closing of a library that is not saved: what was appended
    /// before the tear is whole).
    pub(crate) fn flush_log(&mut self) -> lcc_catalog::Result<()> {
        self.journal.flush()
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }
    #[cfg(test)]
    pub(crate) fn journal_mut(&mut self) -> &mut Journal {
        &mut self.journal
    }
    /// presets.json is written at the next persist, whatever it holds.
    pub(crate) fn forget_presets_saved(&mut self) {
        self.presets_saved = PresetsSaved::default();
    }
    pub fn thumbs_dir(&self) -> PathBuf {
        self.dir.join("thumbs")
    }
    pub fn originals_dir(&self) -> PathBuf {
        self.dir.join("Originals")
    }
}

/// The library in `dir`'s stable id (its catalog settings' `libraryId`), made and saved the first
/// time. When it can't be saved, an id derived from the folder stands in (stable while that lasts).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn library_id(dir: &Path) -> String {
    use std::hash::{Hash, Hasher};
    match lcc_catalog::library::ensure_library_id(dir) {
        Ok(id) => id,
        Err(e) => {
            log::warn!("library id: {e}");
            let mut h = std::collections::hash_map::DefaultHasher::new();
            dir.hash(&mut h);
            format!("path-{:016x}", h.finish())
        }
    }
}

const FOLDER_STAMPS: &str = "folder-stamps.json";

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PrefsFile {
    xmp: crate::sidecar::XmpPrefs,
    /// Which metadata categories go into image files (`embeddedSync`; the library's own, never the app store's).
    embedded_sync: crate::embedded_sync::EmbeddedPrefs,
    /// Parameters of the last export (for Export with Previous).
    #[serde(alias = "last_export")]
    last_export: Option<serde_json::Value>,
    /// Options of the last Photo Merge, per command.
    last_merge: std::collections::BTreeMap<String, serde_json::Value>,
    export_presets: Vec<crate::export::ExportPreset>,
    /// The user's export preset groups, in order.
    export_groups: Vec<String>,
    /// What each naming box held when last used.
    naming_memory: std::collections::BTreeMap<String, crate::cmd::manage::NamingMemory>,
    /// Metadata presets.
    metadata_presets: Vec<crate::cmd::metadata::MetadataPreset>,
    /// Import presets (the Import tab's settings, by name).
    import_presets: Vec<crate::cmd::import_tab::ImportPreset>,
    filter_presets: Vec<crate::cmd::filters::FilterPreset>,
    curve_presets: Vec<crate::cmd::curves::CurvePreset>,
    /// Crop tool's saved and hidden aspect ratios (`CropAspects` reads a wrong-shaped value as an empty list and
    /// reports it: a damaged `cropAspects` never fails the whole file).
    crop_aspects: crate::cmd::crop_aspects::CropAspects,
    /// Mask effect presets.
    mask_effects: Vec<crate::cmd::mask_effects::MaskEffect>,
    /// The effect new masks of each kind start with.
    mask_tool_effects: std::collections::BTreeMap<String, String>,
    /// Colour-label name sets.
    label_sets: Vec<crate::cmd::manage::LabelSet>,
    /// File-name templates saved by name (Rename Photos, Export).
    naming_presets: Vec<crate::cmd::manage::NamingPreset>,
    lut_profiles: Vec<crate::cmd::lut_profiles::LutProfile>,
    /// Keyword sets, the one in use, recent keywords.
    keyword_sets: Vec<crate::cmd::keywords::KeywordSet>,
    keyword_set: Option<String>,
    recent_keywords: Vec<String>,
    /// The single keyword shortcut of older libraries; read, written empty.
    keyword_shortcut: Option<String>,
    keyword_shortcuts: Vec<String>,
    import: crate::import::ImportDefaults,
    /// The default camera profile per camera model (`""` = every camera; issue #723).
    camera_profile_defaults: std::collections::BTreeMap<String, String>,
    /// The raw decoder chosen per camera (absent = Auto, see [`crate::raw_decoder`]).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    raw_decoders: std::collections::BTreeMap<String, crate::raw_decoder::Decoder>,
    /// Thumbnail disk cache budget (MB, 0 = default).
    cache_mb: u32,
    /// This library's own background preparation settings (`None`: the app-wide ones, [`crate::prep`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    prep: Option<crate::prep::PrepSettings>,
    /// A background build of this library's previews was started and has not run to its end: the
    /// preparation takes it up again, also after a restart. Set and cleared by
    /// [`Session::prep_tick`] only; the rules are at [`crate::prep::PrepState::unfinished`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    prep_unfinished: bool,
    /// Folder for smart previews (default: `Smart Previews` in the library).
    smart_previews_dir: Option<String>,
    /// Days after which untouched Local records of unbrowsed folders are forgotten (missing =
    /// the default, 0 = never).
    forget_local_days: Option<u32>,
    /// Preview store settings (standard size, 1:1 discard, previews built at import).
    previews: crate::cmd::previews::PreviewPrefs,
    /// The retired slideshow settings and print dialog templates, kept as read ([`crate::slideshow_legacy`]); never
    /// made anew.
    #[serde(flatten)]
    legacy: crate::slideshow_legacy::LegacyStored,
    /// A view holds the photos it shows until it is refreshed (`library.holdView`).
    hold_view: bool,
    /// Folder polling (issue #123).
    folder_watch: crate::folder_watch::WatchPrefs,
    /// Keep presets, profiles and habits with this library instead of the app store
    /// ([`crate::app_store`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    store_with_library: bool,
    /// What dialogs remember (while the library keeps its own; else in the app store).
    #[serde(skip_serializing_if = "crate::app_store::DialogMemory::is_default", deserialize_with = "crate::app_store::lenient_dialogs")]
    dialogs: crate::app_store::DialogMemory,
}

impl Library {
    /// The retired slideshow and print-dialog values this library's own `prefs.json` held when it was opened, as read
    /// (while the app store holds them they are written back unchanged): [`Session::legacy_slideshow_sources`].
    pub(crate) fn frozen_legacy(&self) -> crate::slideshow_legacy::LegacyStored {
        crate::slideshow_legacy::LegacyStored::from_keys(&self.frozen)
    }
}

/// The keys of `store`'s prefs.json the app store holds, as they are on disk.
fn read_frozen(store: &mut dyn Store) -> serde_json::Map<String, serde_json::Value> {
    let mut frozen = serde_json::Map::new();
    if let Ok(Some(raw)) = store.read("prefs.json")
        && let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(&raw)
    {
        for k in crate::app_store::SHARED_PREFS_KEYS {
            if let Some(v) = map.get(k) {
                frozen.insert(k.to_string(), v.clone());
            }
        }
    }
    frozen
}

/// Text of presets.json. An error means don't write (never an empty file in its place).
pub(crate) fn presets_json(s: &Session) -> Result<String> {
    #[cfg(test)]
    PRESETS_SERIALIZED.with(|c| c.set(c.get() + 1));
    // (borrowed: the 10 000+ presets of an imported collection are not copied to be written)
    crate::presets_save::Snapshot::of(s).json().map_err(|e| EngineError::Other(format!("presets.json could not be serialized: {e}")))
}

/// Finish a background compaction that is done (cheap otherwise). A failed one lost nothing (the
/// log is kept whole) and is retried later; it is reported like other persistence errors.
fn poll_compaction(lib: &mut Library) {
    if let Err(e) = lib.journal.poll() {
        log::error!("library: compaction: {e}");
        lib.last_error = Some(format!("compaction: {e}"));
    }
}

/// How long the frame loop waits before retrying a failed append (commands retry at once).
const RETRY_BACKOFF: std::time::Duration = std::time::Duration::from_secs(2);

pub(crate) fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// This program, for the lock owner note (the app's display name, or the executable's name).
pub(crate) fn program_name() -> String {
    let exe = std::env::current_exe().ok().and_then(|p| p.file_stem().map(|s| s.to_string_lossy().to_string()));
    program_name_of(exe.as_deref(), marked_cli())
}

/// Whether the CLI marked this process as itself ([`lcc_updater::mark_command_line_tool`]).
#[cfg(not(target_arch = "wasm32"))]
fn marked_cli() -> bool {
    lcc_updater::is_command_line_tool()
}

/// No CLI in the browser.
#[cfg(target_arch = "wasm32")]
fn marked_cli() -> bool {
    false
}

/// [`program_name`] for the executable named `exe` (its stem), in a process marked as the CLI when
/// `cli`: the packages run the app's executable as the CLI, so the CLI is named by its mark.
fn program_name_of(exe: Option<&str>, cli: bool) -> String {
    match exe {
        _ if cli => lcc_brand::CLI_BINARY.into(),
        None => lcc_brand::DISPLAY_NAME.into(),
        Some(n) if n == lcc_brand::BINARY || n == crate::legacy::BINARY => lcc_brand::DISPLAY_NAME.into(),
        Some(other) => other.to_string(),
    }
}

/// Problems reading the settings files (`presets.json`, `prefs.json`, `view.json`) when the library
/// opened (issue #103). A missing file is not a problem (defaults). A file that doesn't parse is
/// kept as `<name>.corrupt-<unix time>` before the defaults are used (so the next save can't
/// lose it); a file that can't be read at all (locked by another program, I/O error) is never
/// written this session, so its content survives until the library is opened again.
#[derive(Default)]
struct SettingsLoad {
    warnings: Vec<String>,
    /// Files not to overwrite this session.
    blocked: Vec<&'static str>,
}

impl SettingsLoad {
    fn read<T: serde::de::DeserializeOwned>(&mut self, store: &mut dyn Store, name: &'static str) -> Option<T> {
        let bytes = match store.read(name) {
            Ok(b) => b?,
            Err(e) => {
                log::error!("library: {name}: {e}");
                self.blocked.push(name);
                self.warnings.push(format!(
                    "{name} couldn't be read ({e}). the app uses the defaults for now and won't overwrite the file; reopen the library to try again."
                ));
                return None;
            }
        };
        let err = match serde_json::from_slice(&bytes) {
            Ok(v) => return Some(v),
            Err(e) => e,
        };
        let secs = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let keep = format!("{name}.corrupt-{secs}");
        log::error!("library: {name} is damaged: {err}");
        match store.write_atomic(&keep, &bytes) {
            Ok(()) => self.warnings.push(format!("{name} is damaged ({err}). It was kept as {keep}, and the defaults are used.")),
            Err(w) => {
                self.blocked.push(name);
                self.warnings.push(format!(
                    "{name} is damaged ({err}) and couldn't be set aside ({w}). the app uses the defaults and won't overwrite the file."
                ));
            }
        }
        None
    }
}

/// The activity-stack row of [`Session::keep_edited_previews_last`]'s work.
pub const EDITED_PREVIEWS_LABEL: &str = lcc_brand::msgid("Finding edited photos");

/// Most photos [`Session::keep_edited_previews_last`] looks through as the library opens (some
/// 3 µs each, so under 10 ms; issue #979); a larger library is looked through in the background.
pub const INLINE_EDITED_PHOTOS: usize = 2_000;

#[cfg(test)]
thread_local! {
    /// Photos [`edited_preview_keys`] looked at on this thread (tests: opening a library looks at
    /// none on the thread that opens it).
    pub(crate) static EDITED_LOOKED_AT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The latest-preview keys of the edited photos among `photos` ([`Session::keep_edited_previews_last`]):
/// `None` when `stop` said so. `stop` is asked, and `progress` told (done, of), every few thousand photos.
fn edited_preview_keys(
    photos: &[std::sync::Arc<lcc_catalog::Photo>],
    stop: &dyn Fn() -> bool,
    progress: &dyn Fn(usize, usize),
) -> Option<Vec<lcc_preview::Hash128>> {
    const STEP: usize = 4096;
    let mut keys = Vec::new();
    // (a camera is looked up by name once, not once per photo: most of the time this took)
    let mut relative: std::collections::HashMap<(bool, &str, &str, &str, &str), bool> = std::collections::HashMap::new();
    for (i, p) in photos.iter().enumerate() {
        if i % STEP == 0 {
            if stop() {
                return None;
            }
            progress(i, photos.len());
        }
        #[cfg(test)]
        EDITED_LOOKED_AT.with(|n| n.set(n.get().saturating_add(1)));
        let rel = *relative.entry(p.relative_wb_key()).or_insert_with(|| p.relative_wb());
        if !crate::import::looks_as_shot_given(p, p.camera_defaults_as(rel)) {
            keys.extend([crate::media::latest_view_key(p, true), crate::media::latest_thumb_key(p)]);
        }
    }
    progress(photos.len(), photos.len());
    Some(keys)
}

/// How long each stage of opening a library took: logged when the whole took a while (issue
/// #979: a large catalog spent a minute between being read and the library opening, with no
/// timings for that part), and always with `<PREFIX>_PROFILE` set.
struct OpenStages {
    at: web_time::Instant,
    start: web_time::Instant,
    took: Vec<(&'static str, f64)>,
}

impl OpenStages {
    /// Opening that took longer than this logs its stages.
    const SLOW_MS: f64 = 2000.0;

    fn start() -> Self {
        let now = web_time::Instant::now();
        OpenStages { at: now, start: now, took: Vec::new() }
    }

    fn mark(&mut self, stage: &'static str) {
        let now = web_time::Instant::now();
        self.took.push((stage, now.duration_since(self.at).as_secs_f64() * 1000.0));
        self.at = now;
    }

    fn report(&self) {
        let total = self.start.elapsed().as_secs_f64() * 1000.0;
        if total < Self::SLOW_MS && !lcc_pipeline::profiling() {
            return;
        }
        let parts: Vec<String> = self.took.iter().map(|(s, ms)| format!("{s} {ms:.1}")).collect();
        log::info!("library: opened in {total:.1} ms ({})", parts.join(", "));
    }
}

/// A revision range of its own for each catalog the session holds: caches keyed on the revision must not take one library
/// for the one before it.
pub(crate) fn next_load_revision() -> u64 {
    static LOADS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    LOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed).wrapping_add(1) << 32
}

impl Session {
    /// A library was opened: it is a new identity for the jobs that remember which library they
    /// started in, and what the previous library's Immich downloads were doing is forgotten (their
    /// photo ids mean other photos now).
    pub(crate) fn renew_library_identity(&mut self) {
        self.library_identity = std::sync::Arc::new(());
        // (a closed library takes nothing more from its job on image files, whose thread may still have one)
        self.embedded_run.library_changed();
        // The Immich download state lives in `remote`, which the web build does not have.
        #[cfg(not(target_arch = "wasm32"))]
        {
            // (a closed library takes no more chunks of the import that ran in it)
            self.end_import_run();
            self.remote.fetching.clear();
            self.remote.fetch_errors.clear();
            self.remote.versions.clear();
        }
    }

    /// For a window that switches libraries or renames the catalog by closing it and opening it again: `Err` while an import
    /// runs ([`crate::import_turn`]). The window asks before it closes anything, since closing is not refused and would stop
    /// the import. Always `Ok` on the web, which has no import run.
    pub fn library_change_refusal(&self) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        return self.refuse_while_importing(crate::import_turn::Refused::LibrarySwitch);
        #[cfg(target_arch = "wasm32")]
        Ok(())
    }

    /// Take over what the thumbnail cache wrote under its name of before (`.jpg` files, which
    /// photo galleries took for the person's photos: issues #610, #1066), once for a cache
    /// folder that was not made or tidied by this build yet. On a thread of its own, with a row
    /// in the activity stack that can stop it: a large cache is some 100 000 files to rename.
    fn tidy_thumbnail_cache(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::atomic::{AtomicBool, Ordering};
            let cache = self.media.rendered.clone();
            if !cache.disk().is_some_and(|d| d.needs_tidying()) {
                return;
            }
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let task = self.activity.start("cache", "Tidying the thumbnail cache", crate::activity::Cancel::Flag(stop.clone()));
            let spawned = std::thread::Builder::new().name("lc-thumbs-tidy".into()).spawn(move || {
                // the row stays while this runs (it is dropped with the closure, however that ends)
                let _row = task;
                if let Some(disk) = cache.disk() {
                    // (also given up when the library is closed or another is opened: the cache
                    // is retired then, and it is gone on with when this library opens again)
                    let stopped = || stop.load(Ordering::Relaxed) || cache.generation() == u64::MAX;
                    let taken = disk.take_over_old(&stopped, &|done, of| _row.progress(done as u64, of as u64));
                    log::info!("thumbnail cache: {taken} thumbnails taken over under their new name in {}", disk.dir().display());
                }
            });
            // (not started: the thumbnails are still found one by one, and it is tried at the next open)
            if let Err(e) = spawned {
                log::warn!("thumbnail cache: could not be tidied: {e}");
            }
        }
    }

    /// Check, without closing the library open now, that [`Session::open_library`] can be expected
    /// to open `dir`: not a Lightroom catalog, not some other file, a readable folder (or one not
    /// made yet), not locked by another program. Returns the library folder ([`resolve_dir`]).
    /// Nothing is created; a library folder that exists gets its lock taken and released again.
    /// Opening can still fail afterwards (a damaged catalog, a disk going away).
    pub fn check_library(&self, dir: impl AsRef<Path>) -> Result<PathBuf> {
        let dir = dir.as_ref().to_path_buf();
        if let Some(place) = crate::lightroom_folder::lightroom_catalog_at(&dir) {
            return Err(EngineError::LightroomCatalog { path: dir, catalog: place.catalog });
        }
        let dir = resolve_dir(&dir)?;
        if !dir.exists() {
            return Ok(dir);
        }
        if !dir.is_dir() {
            return Err(EngineError::Other(format!("{} is not a folder", dir.display())));
        }
        std::fs::read_dir(&dir).map_err(|e| EngineError::Other(format!("can't open catalog {}: {e}", dir.display())))?;
        // the library open in this session keeps its lock when reopened, as does a catalog of it
        // staged for the open ([`Session::stage_catalog`]); any other must be free
        let current = self.library.as_ref().is_some_and(|l| l.on_disk && same_dir(&l.dir, &dir))
            || self.staged_catalog.as_ref().is_some_and(|s| same_dir(&s.dir, &dir));
        // (and the library closed for a restore: the restore holds its lock, which a second take would find taken)
        #[cfg(not(target_arch = "wasm32"))]
        let current = current || self.restoring.as_deref().is_some_and(|r| same_dir(r, &dir));
        if !current && is_library(&dir) {
            drop(LibraryLock::acquire(&dir, &program_name()).map_err(|e| EngineError::LibraryInUse(e.to_string()))?);
        }
        Ok(dir)
    }

    /// Open (or create) the library at `dir` into this session, replacing its catalog. With
    /// `seed_demo`, a newly created library starts with the procedural demo photos.
    ///
    /// The library is locked for this session ([`lcc_catalog::lock`]): if another process
    /// has it open, this fails with [`EngineError::LibraryInUse`] and nothing is read or changed.
    /// Reopening the library this session already has open keeps its lock.
    ///
    /// A Lightroom Classic catalog folder, one of its `.lrdata` / `.lrcat-data` folders or an
    /// `.lrcat` file is refused with [`EngineError::LightroomCatalog`] before anything is
    /// created ([`crate::lightroom_folder`]); a library of the app always opens, whatever else
    /// its folder holds.
    pub fn open_library(&mut self, dir: impl AsRef<Path>, seed_demo: bool) -> Result<&LoadReport> {
        // (an import's remaining chunks would be committed into the new library)
        #[cfg(not(target_arch = "wasm32"))]
        self.refuse_while_importing(crate::import_turn::Refused::LibrarySwitch)?;
        let dir = dir.as_ref().to_path_buf();
        if let Some(place) = crate::lightroom_folder::lightroom_catalog_at(&dir) {
            return Err(EngineError::LightroomCatalog { path: dir, catalog: place.catalog });
        }
        let dir = resolve_dir(&dir)?;
        let open = || FsStore::open(&dir).map_err(|e| EngineError::Other(format!("can't open catalog {}: {e}", dir.display())));
        let stores = LibraryStores { catalog: Box::new(open()?), files: Box::new(open()?), on_disk: true, dir: dir.clone() };
        // the library open in this session (same directory): hand its lock over
        let reused = self.library.as_mut().filter(|l| same_dir(&l.dir, &dir)).and_then(|l| l.lock.take());
        let reusing = reused.is_some();
        // a catalog of this folder read on a worker ([`load_catalog`]) is opened as read, under
        // the lock it holds; one of another folder (or with the library already open here) is let go
        let staged = self.staged_catalog.take().filter(|s| !reusing && same_dir(&s.dir, &dir));
        let (mut lock, loaded) = match (reused, staged) {
            (Some(l), _) => (Some(l), None),
            (None, Some(s)) => (Some(s.lock), Some((s.journal, s.catalog, s.report))),
            (None, None) => (Some(lock_library(&dir)?), None),
        };
        if let Err(e) = self.open_stores(stores, seed_demo, &mut lock, loaded) {
            if reusing && let Some(lib) = self.library.as_mut() {
                lib.lock = lock.take();
            }
            return Err(e);
        }
        self.loaded_report()
    }

    /// Open (or create) a library whose files live in `stores` (e.g. browser storage), replacing
    /// this session's catalog. Not locked: the host guards against a second opener (see
    /// [`Session::open_library`] for directories).
    pub fn open_library_in(&mut self, stores: LibraryStores, seed_demo: bool) -> Result<&LoadReport> {
        #[cfg(not(target_arch = "wasm32"))]
        self.refuse_while_importing(crate::import_turn::Refused::LibrarySwitch)?;
        self.open_stores(stores, seed_demo, &mut None, None)?;
        self.loaded_report()
    }

    pub(crate) fn loaded_report(&self) -> Result<&LoadReport> {
        match &self.library {
            Some(lib) => Ok(&lib.report),
            None => Err(EngineError::Other("library closed while opening".into())),
        }
    }

    /// Hand a catalog read on a worker ([`load_catalog`]) to the next [`Session::open_library`]
    /// of its folder, which then doesn't read it again (a staged one before it is let go).
    pub fn stage_catalog(&mut self, loaded: LoadedCatalog) {
        self.staged_catalog = Some(loaded);
    }

    /// Open `stores`; the new library takes `lock` once nothing can fail any more. `loaded`: its
    /// catalog, already read ([`load_catalog`]).
    pub(crate) fn open_stores(
        &mut self,
        stores: LibraryStores,
        seed_demo: bool,
        lock: &mut Option<LibraryLock>,
        loaded: Option<(Journal, lcc_catalog::Catalog, LoadReport)>,
    ) -> Result<()> {
        // (a restore under way has the library's files: nothing else opens in this session until it has ended)
        #[cfg(not(target_arch = "wasm32"))]
        if self.restore.is_some() {
            return Err(EngineError::Other("the catalog is being restored; another can be opened when it has finished".into()));
        }
        // the old library's queued sidecar writes are made against its catalog; one still stuck (a share that stopped
        // answering) keeps this library open, with its retries, rather than lose or misplace its result. First, before
        // anything of the session changes.
        self.settle_queued_sidecar_writes()?;
        // (and what came of an image file being replaced is recorded in the library it is of)
        if !self.record_replaced_files(crate::embedded_sync::PATIENCE) {
            log::warn!("opening a library: an image file of the last one is still being replaced; what comes of it is not recorded");
        }
        let LibraryStores { dir, catalog, mut files, on_disk } = stores;
        self.media.smart_dir = on_disk.then(|| crate::smart::dir(&dir));
        self.media.thumb_dir = on_disk.then(|| crate::smart::thumb_dir(&dir));
        // a damaged catalog-settings.json is set aside here, before anything else reads it, so
        // the user is told (the defaults of a new library, backups on, stand in)
        #[cfg(not(target_arch = "wasm32"))]
        let catalog_settings_problem = if on_disk { lcc_catalog::library::CatalogSettings::load_checked(&dir).1 } else { None };
        // the current library may be these same files: let its background snapshot land first
        if let Some(old) = self.library.as_mut()
            && let Err(e) = old.journal.wait()
        {
            log::error!("library: {e}");
        }
        // Photo ids belong to one library; a folder's metadata job and denoise work must not carry into the next.
        self.folder_metadata = None;
        self.embedded_run.library_changed();
        self.denoise.library_changed();
        self.media.denoise.clear();
        // what was learned about the old library's faces and ML embeddings is saved, and none of it carries over (photo ids are per library)
        #[cfg(not(target_arch = "wasm32"))]
        self.faces.library_changed();
        self.ml.library_changed();
        // (written for the old library; the new one's is loaded at its first use)
        self.skips.library_changed();
        let mut stages = OpenStages::start();
        let (mut journal, mut catalog, report) = match loaded {
            Some(l) => l,
            None => Journal::open(catalog)?,
        };
        stages.mark("catalog");
        // A loaded catalog counts revisions from 0, like every other one. Caches (sidebar counts,
        // keyword tree, the grid's list…) are keyed on the revision, so give each library loaded
        // in this process its own range: otherwise an empty library opened after one that was
        // never edited this session would look unchanged and show the old library's numbers.
        catalog.revision = next_load_revision();
        // (read before anything else is applied to the catalog: what the device-sync replica may go with)
        #[cfg(not(target_arch = "wasm32"))]
        let opened_seq = journal.seq();
        #[cfg(not(target_arch = "wasm32"))]
        if on_disk {
            crate::device_sync::store::library_opening(self, &dir, opened_seq);
        }
        // (a sidecar waiting for a retry is a photo of the old library)
        self.unsaved_sidecars.clear();
        self.catalog = catalog;
        self.torn.library_opened();
        // (the run of an import belongs to the library it began in: a library opened under it, a reopen after a tear included,
        // ends it)
        #[cfg(not(target_arch = "wasm32"))]
        self.end_import_run();
        // (nothing of the list the last library showed is this one's)
        self.refresh_view();
        self.library_generation = crate::LIBRARY_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for entry in self.undo.iter_mut().chain(self.redo.iter_mut()) {
            self.pending_sidecar_repairs.append(&mut entry.retry_sidecars);
        }
        self.undo.clear();
        // a run of the old library no longer holds the new one's history
        self.undo_hold = std::sync::Weak::new();
        self.redo.clear();
        self.interaction = None;
        self.pending_log.clear();
        self.selection = Selection::default();
        self.previous_export.clear();
        self.source = LibrarySource::All;
        self.library_folder = None;
        // (collections are numbered within one library: another library's would name others)
        self.source_union.clear();
        self.union_checked = None;
        // today for this library (the view file may name the day it was left on)
        self.memories_day = crate::cmd::library::today_month_day(self);
        // what names albums and photos by number means others in another library: no filter
        // (as after a restart; the view file keeps none), no target album, no photo come from
        self.filter = Default::default();
        self.shelved_filter = None;
        self.target_album = None;
        self.previous_active = None;
        self.active_mask = None;
        self.active_spot = None;
        if report.created && seed_demo {
            crate::demo::load(self);
            journal.snapshot(&self.catalog)?;
        }
        // G19: the plug-in metadata field index (in memory only) from the plug-ins' own data, this
        // library's (plug-in data is kept per library: photo ids are per library)
        #[cfg(not(target_arch = "wasm32"))]
        {
            let id = if on_disk { library_id(&dir) } else { String::new() };
            self.plugin_library = id;
            crate::cmd::plugins::sync_fields_with(self, false);
        }
        stages.mark("plug-in fields");
        let mut settings = SettingsLoad::default();
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(p) = catalog_settings_problem {
            let file = lcc_catalog::library::SETTINGS_FILE.to_string();
            self.notify(match p {
                lcc_catalog::library::SettingsProblem::SetAside { kept } => crate::notice::Notice::SettingsSetAside { file, kept },
                lcc_catalog::library::SettingsProblem::Unreadable { reason } => crate::notice::Notice::SettingsUnreadable { file, reason },
            });
        }
        // preferences
        let prefs = settings.read::<PrefsFile>(files.as_mut(), "prefs.json").unwrap_or_default();
        self.xmp = prefs.xmp;
        self.embedded = prefs.embedded_sync;
        self.last_export = prefs.last_export;
        self.last_merge = prefs.last_merge;
        self.export_presets = prefs.export_presets;
        self.export_groups = prefs.export_groups;
        self.naming_memory = prefs.naming_memory;
        self.metadata_presets = prefs.metadata_presets;
        self.import_presets = prefs.import_presets;
        self.filter_presets = prefs.filter_presets;
        // saved lists as the commands could have made them: anything else a hand-edited/newer file holds is left out
        // and said (the next prefs.json save writes the lists without it)
        let curves = crate::cmd::curves::sanitize_presets(prefs.curve_presets);
        if !curves.dropped.is_empty() || curves.adjusted > 0 {
            let said = curves.dropped.iter().take(5).map(|d| format!("#{} {:?}: {}", d.index, d.name, d.reason)).collect::<Vec<_>>().join("; ");
            log::warn!("library: prefs.json: {} curve preset(s) left out, {} adjusted: {said}", curves.dropped.len(), curves.adjusted);
            settings.warnings.push(format!(
                "prefs.json: {} curve preset(s) were left out and {} adjusted ({said}); the next save writes the list without them.",
                curves.dropped.len(),
                curves.adjusted
            ));
        }
        self.curve_presets = curves.presets;
        let (aspects, dropped) = prefs.crop_aspects.sanitize();
        if !dropped.is_empty() {
            let said = dropped.iter().take(5).map(|d| format!("{} {:?}: {}", d.list, d.what, d.reason.describe())).collect::<Vec<_>>().join("; ");
            log::warn!("library: prefs.json: {} crop aspect entr(ies) left out: {said}", dropped.len());
            settings.warnings.push(format!(
                "prefs.json: {} crop aspect entr(ies) were left out ({said}); the next save writes the lists without them.",
                dropped.len()
            ));
        }
        self.crop_aspects = aspects;
        self.mask_effects = prefs.mask_effects;
        self.mask_tool_effects = prefs.mask_tool_effects;
        self.label_sets = prefs.label_sets;
        let naming_read = prefs.naming_presets.len();
        self.naming_presets =
            prefs.naming_presets.into_iter().filter(|p| !p.name.trim().is_empty()).take(crate::cmd::manage::MAX_NAMING_PRESETS).collect();
        if self.naming_presets.len() < naming_read {
            let cut = naming_read - self.naming_presets.len();
            log::warn!("library: prefs.json: {cut} file-name template(s) without a name or past the limit were left out");
            settings.warnings.push(format!(
                "prefs.json: {cut} file-name template(s) were left out (no name, or more than {}); the next save writes the list without them.",
                crate::cmd::manage::MAX_NAMING_PRESETS
            ));
        }
        self.lut_profiles = prefs.lut_profiles;
        self.lut_profiles_unloaded = crate::cmd::lut_profiles::register_all(self, on_disk.then(|| dir.join("Profiles")).as_deref());
        self.keyword_sets = prefs.keyword_sets;
        self.keyword_set = prefs.keyword_set;
        self.recent_keywords = prefs.recent_keywords;
        self.keyword_shortcut =
            if prefs.keyword_shortcuts.is_empty() { prefs.keyword_shortcut.into_iter().collect() } else { prefs.keyword_shortcuts };
        self.import_defaults = prefs.import;
        self.camera_profile_defaults = prefs.camera_profile_defaults;
        // photos with no camera-profile choice of their own start from these (issue #723)
        lcc_raw::dcp::install_user_defaults(self.camera_profile_defaults.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
        self.raw_decoders = prefs.raw_decoders;
        crate::raw_decoder::install_choices(&self.raw_decoders);
        self.cache_mb = prefs.cache_mb;
        self.prep.opened_library();
        // the lens database is read off this thread now, not by the first photo that needs it
        crate::lens_profiles::preload_in_background(&self.activity);
        self.prep.library = prefs.prep.map(crate::prep::PrepSettings::sanitized);
        self.prep.unfinished = prefs.prep_unfinished;
        self.preview_prefs = prefs.previews;
        #[cfg(not(target_arch = "wasm32"))]
        if on_disk {
            // the catalog's own settings hold them (catalog-settings.json); prefs.json only for
            // libraries written before they moved, migrated on the next save
            let cs = lcc_catalog::library::CatalogSettings::load(&dir);
            match cs.previews.map(serde_json::from_value) {
                Some(Ok(v)) => self.preview_prefs = v,
                Some(Err(e)) => {
                    log::warn!("library: catalog-settings.json: previews: {e}");
                    settings.warnings.push(format!(
                        "catalog-settings.json: the preview settings couldn't be read ({e}); the ones in prefs.json, or the defaults, are used, and the next save replaces them."
                    ));
                }
                None => {}
            }
        }
        // the Subject model's selections are kept with the library: an export reuses what the previews found
        crate::subject_store::install(on_disk.then_some(dir.as_path()), self.catalog.len());
        self.set_legacy_stored(prefs.legacy.clone());
        self.forget_local_days = prefs.forget_local_days.unwrap_or(lcc_catalog::DEFAULT_FORGET_DAYS);
        self.hold_view = prefs.hold_view;
        self.dialogs = prefs.dialogs.clone();
        self.folder_watch = prefs.folder_watch.sanitized();
        // (a damaged file only costs a fresh start: the next poll records the listings again)
        let watch: crate::folder_watch::WatchState = files
            .read(FOLDER_STAMPS)
            .ok()
            .flatten()
            .and_then(|b| serde_json::from_slice(&b).map_err(|e| log::warn!("library: {FOLDER_STAMPS}: {e}")).ok())
            .unwrap_or_default();
        self.folder_stamps = watch.stamps;
        self.folder_new = watch.new;
        self.refresh_view();
        self.smart_previews_dir = prefs.smart_previews_dir.filter(|_| on_disk).map(PathBuf::from);
        if let Some(d) = &self.smart_previews_dir {
            self.media.smart_dir = Some(d.clone());
        }
        self.start_smart_scan();
        // presets
        // Nothing of a previously closed library is this one's: the list starts from the built-in presets; a library
        // with no presets.json (new) or an unreadable one has the defaults, as its prefs.json does. (App-store mode:
        // the store's list replaces this one below.)
        self.presets = crate::presets::PresetList::new(crate::presets::builtin());
        let f = settings.read::<PresetsFile>(files.as_mut(), "presets.json").unwrap_or_default();
        self.preset_folders = f.folders;
        self.preset_at_import = f.at_import;
        self.preset_hidden = f.hidden;
        self.preset_builtin_names = f.builtin_names;
        self.preset_builtin_groups = f.builtin_groups;
        for p in &mut self.presets {
            p.favorite = p.builtin && f.favorites.contains(&p.id) || (!p.builtin && p.favorite);
        }
        let left_out = crate::presets::add_user_presets(&mut self.presets, f.user);
        if left_out > 0 {
            log::warn!("library: presets.json: {left_out} user preset(s) share the id of a built-in preset and are left out");
            settings.warnings.push(format!(
                "presets.json: {left_out} of your presets have the id of a built-in preset and were left out; the next save writes the list without them."
            ));
        }
        self.apply_builtin_edits();
        let known = |id: &String| crate::presets::profile(id).is_some() || self.lut_profiles.iter().any(|p| &p.id == id);
        self.profile_favorites = f.profile_favorites.into_iter().filter(known).collect();
        self.profile_recent = f.profile_recent.into_iter().filter(known).take(crate::presets::RECENT_PROFILES).collect();
        // (a hidden id this build doesn't know is kept: a LUT folder may come back)
        let (hidden, body_profiles) = (f.profile_hidden.len(), f.body_profiles.len());
        // (the limit `profileEdits` has: a hand-edited file can't grow these lists without bound either)
        self.profile_hidden = f.profile_hidden.into_iter().take(PROFILE_LIST_CAP).collect();
        let edits_read = f.profile_edits.clone();
        let edits = f.profile_edits.bounded();
        self.body_profiles = f.body_profiles.into_iter().take(PROFILE_LIST_CAP).collect();
        // (cut to the limits as before; said, since the next save writes the cut lists back)
        for (what, read, kept) in [("profileHidden", hidden, self.profile_hidden.len()), ("bodyProfiles", body_profiles, self.body_profiles.len())] {
            if read > kept {
                log::warn!("library: presets.json: {what} lists {read} entries; the first {kept} are kept");
                settings.warnings.push(format!("presets.json: {what} lists {read} entries; only the first {kept} are kept."));
            }
        }
        if edits != edits_read {
            log::warn!("library: presets.json: profileEdits held entries past its limits or without a name; they were dropped");
            settings.warnings.push(
                "presets.json: profileEdits held entries without a name, past its limit or out of order; they were left out, and the next save writes the list without them."
                    .to_string(),
            );
        }
        self.profile_edits = edits;
        stages.mark("settings + presets");
        // view state
        if let Some(v) = settings.read::<ViewFile>(files.as_mut(), "view.json") {
            self.source = v.source;
            self.memories_day =
                if crate::cmd::library::valid_memories_day(&v.memories_day) { v.memories_day } else { crate::cmd::library::today_month_day(self) };
            self.browse = v.browse;
            self.library_folder = v.library_folder.filter(|f| !f.trim().is_empty());
            self.folder_subfolders = !v.folder_direct;
            // (only a union whose first member is the source saved: `union` drops any other)
            self.source_union = crate::UnionMember::checked(v.union);
            self.union_checked = None;
            self.lock_filters = v.lock_filters.unwrap_or(true);
            self.remember_filters = v.remember_filters;
            // a union's members that are gone go first: a gone first folder leaves the others shown
            self.reconcile_union();
            if self.source == LibrarySource::LibraryFolder && self.union().is_none() {
                // a folder that is gone (or none): everything, not an empty grid
                let f = lcc_catalog::Filter { library_folder: self.library_folder.clone(), ..Default::default() };
                let any = self.library_folder.is_some() && !self.catalog.query(&f, &lcc_catalog::Sort::default()).is_empty();
                if !any {
                    self.source = LibrarySource::All;
                    self.library_folder = None;
                }
            }
            self.sort = v.sort;
            self.previous_export = v.previous_export.into_iter().filter(|id| self.catalog.photo(*id).is_some()).collect();
            self.selection = v.selection;
            // each photo once: the file is plain JSON, and a selection never repeats one
            let mut seen = std::collections::HashSet::new();
            self.selection.ids.retain(|id| self.catalog.photo(*id).is_some() && seen.insert(*id));
            self.selection.active = self.selection.active.filter(|id| self.catalog.photo(*id).is_some());
        }
        // the saved view may name an album the library no longer has
        self.reconcile_view();
        // not on Missing Photos: working that view out checks every original (minutes on a
        // sleeping NAS), and the app checks them in the background once it runs
        if self.selection.active.is_none()
            && self.source != LibrarySource::Missing
            && let Some(first) = self.visible_cloned().first()
        {
            self.selection = Selection::single(*first);
        }
        stages.mark("view");
        // presets.json is as read: saved again only after the list changes (hash 0 = unknown bytes)
        let presets_saved = PresetsSaved::state_of(self);
        // photo ids are per library: drop decoded sources of the previous one
        self.media.clear_sources();
        if on_disk {
            self.media.attach_disk_cache(&dir.join("thumbs"), self.cache_bytes_in(&dir.join("thumbs")));
            stages.mark("thumbnail cache");
            self.keep_edited_previews_last();
            stages.mark("edited previews");
            self.tidy_thumbnail_cache();
        }
        stages.mark("thumbnail cache tidy");
        let view_written = self.view_json();
        let store_with_library = prefs.store_with_library;
        let own_store = store_with_library || self.app_store.is_none();
        let frozen = if own_store { serde_json::Map::new() } else { read_frozen(files.as_mut()) };
        let upgraded = upgrade_notice(&report);
        let torn = torn_notice(&report);
        let damaged = damaged_log_notice(&report, &dir);
        let unreadable = unreadable_notice(&report);
        self.library = Some(Library {
            dir,
            on_disk,
            journal,
            #[cfg(not(target_arch = "wasm32"))]
            opened_seq,
            compaction_row: None,
            files,
            report,
            last_error: None,
            unsaved_error: None,
            presets_error: None,
            retry_at: None,
            forgot_local: None,
            presets_saved,
            view_written,
            settings_warnings: unlocked_warning(lock.as_ref())
                .into_iter()
                .chain(upgraded)
                .chain(torn)
                .chain(damaged)
                .chain(unreadable)
                .chain(settings.warnings)
                .collect(),
            warnings_reported: 0,
            blocked: settings.blocked,
            lock: lock.take(),
            own_store,
            store_with_library,
            frozen,
        });
        if !own_store {
            // the store's presets, profiles and habits (this library's joined it the first time)
            self.adopt_app_store(&self.library.as_ref().map(|l| l.dir.clone()).unwrap_or_default(), on_disk);
        }
        stages.mark("app store");
        // forget untouched Local records of folders not browsed for a while (journaled at once)
        if self.forget_local_days > 0 {
            let plan = self.forget_local(false, None);
            if !plan.evict.is_empty() {
                self.compact_soon();
            } else if let Err(e) = self.persist() {
                log::error!("library: {e}");
            }
            if let Some(lib) = self.library.as_mut() {
                lib.forgot_local = Some(plan);
            }
        }
        stages.mark("forget local");
        // keywords read whole from a list a line long (before they were split) become one each
        if self.split_multiline_keywords() > 0
            && let Err(e) = self.persist()
        {
            log::error!("library: {e}");
        }
        stages.mark("keywords");
        // smart previews written by an older camera-look fit are brought up to date in the background
        #[cfg(not(target_arch = "wasm32"))]
        if on_disk {
            crate::cmd::previews::refresh_stale_smart_previews(self);
        }
        stages.mark("smart previews");
        #[cfg(not(target_arch = "wasm32"))]
        {
            crate::cmd::publish::refresh_service_names(self);
            stages.mark("publish services");
        }
        // an import still being finished when the app closed picks up where it stopped
        self.load_finishing();
        stages.mark("unfinished import");
        self.renew_library_identity();
        stages.report();
        // a library is open: whatever the session was closed for is over
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.restoring = None;
            self.restore_left_closed = false;
        }
        Ok(())
    }

    /// Photos whose keywords hold line breaks (a camera preset's whole keyword list read as one
    /// keyword by an earlier version) get one keyword a line, journaled, not an undo step. Returns
    /// how many photos changed.
    pub fn split_multiline_keywords(&mut self) -> usize {
        let fix: Vec<(lcc_catalog::PhotoId, lcc_catalog::Meta)> = self
            .catalog
            .photos()
            .filter(|p| p.meta.keywords.iter().any(|k| k.contains(['\r', '\n', '\u{2028}', '\u{2029}'])))
            .map(|p| {
                let mut meta = p.meta.clone();
                meta.keywords = lcc_catalog::keywords::from_file(&meta.keywords, &[]);
                (p.id, meta)
            })
            .collect();
        let n = fix.len();
        for (id, meta) in fix {
            let op = lcc_catalog::Op::SetMeta { id, meta: Box::new(meta) };
            match self.catalog.apply(op.clone()) {
                Ok(_) => self.pending_log.push(op),
                Err(e) => log::warn!("split keywords: {e}"),
            }
        }
        if n > 0 {
            log::info!("split the line-separated keywords of {n} photo(s) into one keyword a line");
        }
        n
    }

    /// Write pending ops to the log (fsynced), compact when due, and save changed presets.
    /// Called after every top-level command; cheap when nothing changed. Fails (with
    /// [`EngineError::NotSaved`]) only when the queued ops couldn't be written; they stay queued.
    pub fn persist(&mut self) -> Result<()> {
        // diagnostics (issue #1363): at `detail`, since it runs after every command; listed while it runs
        lcc_diag::traced(lcc_diag::Level::Detail, lcc_diag::Subsystem::Catalog, "persist", &[], crate::diag_outcome, |_| self.persist_inner())
    }

    fn persist_inner(&mut self) -> Result<()> {
        // (a backup is copying the catalog's files: what changes meanwhile stays queued and is written when it has ended,
        // whatever made the change; closing the library stops the backup first, then writes)
        #[cfg(not(target_arch = "wasm32"))]
        if self.backup.is_some() {
            return Ok(());
        }
        // (a catalog an internal error left half changed is not saved; the library is opened again from what is on disk)
        if self.catalog.is_suspect() {
            return Err(self.torn_error(self.pending_state(), "it was not saved"));
        }
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        if !self.pending_log.is_empty() {
            let mut appended = lib.journal.append(&self.catalog, &self.pending_log);
            if appended.is_err() && lib.journal.lost() > 0 && self.interaction.is_none() {
                // a log write failed after earlier changes were handed over (natively the log is
                // written by a thread of its own): a snapshot now saves them and the queued ones
                // (counted as [`Session::live_seq`] does: a big change is several records)
                let queued: u64 = self.pending_log.iter().map(lcc_catalog::journal::record_count).sum();
                let before = lib.journal.seq().saturating_add(lib.journal.lost());
                let snapshot = lib.journal.snapshot_with_unlogged(&self.catalog, queued);
                // Once the snapshot is durable it holds the queued ops, even when resetting the log after it then
                // fails (that error is still returned): they are saved, and appending them again would give them
                // new numbers after the snapshot's, so the next open would replay them a second time (as
                // `close_library` already knew).
                if lib.journal.seq() == before.saturating_add(queued) && lib.journal.lost() == 0 {
                    match snapshot {
                        Ok(()) => log::warn!("library: a catalog log write failed; a snapshot saved every change"),
                        Err(e) => log::warn!(
                            "library: a catalog log write failed; a snapshot saved every change, but the log could not be reset after it ({e})"
                        ),
                    }
                    appended = Ok(());
                }
            }
            if let Err(e) = appended {
                // the ops stay queued (and applied in memory): the next persist retries them
                let reason = e.to_string();
                log::error!("library: {} change(s) not written to disk: {reason}", self.pending_log.len());
                lib.last_error = Some(reason.clone());
                lib.unsaved_error = Some(reason.clone());
                lib.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
                return Err(not_saved(&e, reason));
            }
            if lib.unsaved_error.take().is_some() {
                log::info!("library: queued changes written to disk");
            }
            lib.retry_at = None;
            self.logged_ops = self.logged_ops.wrapping_add(self.pending_log.len() as u64);
            self.pending_log.clear();
            lib.last_error = None;
        }
        if self.pending_log.is_empty() {
            // a log write on its thread may have failed: the snapshot below saves what it lost
            lib.poll_log();
        }
        poll_compaction(lib);
        // Never snapshot mid-interaction: the catalog then holds an uncommitted preview value.
        // The snapshot is written by a worker thread (natively); appends go on meanwhile.
        // A failed compaction loses nothing (the log is kept whole and compacted later): it is
        // reported (`library.info` → `lastError`), not returned.
        if lib.journal.wants_snapshot()
            && self.interaction.is_none()
            && let Err(e) = lib.journal.snapshot_in_background(&self.catalog)
        {
            log::error!("library: compaction: {e}");
            lib.last_error = Some(format!("compaction: {e}"));
        }
        if self.pending_log.is_empty() && lib.journal.lost() == 0 && lib.unsaved_error.is_some() && lib.retry_at.is_none() {
            // what a failed log write lost is in the snapshot now
            lib.unsaved_error = None;
        }
        self.sync_compaction_row();
        if self.uses_app_store() {
            // the presets live in the app store: the library's presets.json stays as it was
            if let Err(e) = self.save_app_store() {
                log::error!("store: {e}");
                if let Some(lib) = self.library.as_mut() {
                    lib.last_error = Some(e.to_string());
                }
            }
            return Ok(());
        }
        // background saves' outcome: a failed one makes presets unsaved (saved again below, backing off); only a write
        // that landed makes them saved again
        match self.presets_save_outcome() {
            Some(Outcome::Failed(e)) => {
                if let Some(lib) = self.library.as_mut() {
                    log::error!("library: presets: {e}");
                    lib.presets_failed(e);
                    lib.presets_saved = PresetsSaved::default();
                }
            }
            Some(Outcome::Saved) => {
                if let Some(lib) = self.library.as_mut()
                    && lib.presets_error.take().is_some()
                {
                    log::info!("library: presets written to disk");
                }
            }
            None => {}
        }
        let due = self.library.as_ref().is_some_and(|l| l.presets_saved.differs(self) && !l.blocked.contains(&"presets.json"));
        if !due {
            return Ok(());
        }
        // off the UI thread when it can be (`presets_save`): the bytes are made and compared there
        if let Some(lib) = self.library.take() {
            let known = lib.presets_saved.hash;
            let handed = self.save_presets_in_background(lib.files.as_ref(), known);
            self.library = Some(lib);
            if handed {
                let mut state = PresetsSaved::state_of(self);
                state.hash = known;
                if let Some(lib) = self.library.as_mut() {
                    // (`presets_error` stays: only the saver reporting a landed write clears it; a failure of this
                    // save sets it on the next persist)
                    lib.presets_saved = state;
                }
                return Ok(());
            }
        }
        let presets = match presets_json(self) {
            Ok(p) => p,
            Err(e) => {
                // never an empty file over the one on disk: unsaved, retried like a failed write
                log::error!("library: presets: {e}");
                if let Some(lib) = self.library.as_mut() {
                    lib.presets_failed(e);
                }
                return Ok(());
            }
        };
        let mut state = PresetsSaved::state_of(self);
        state.hash = bytes_hash(presets.as_bytes());
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        if state.hash == lib.presets_saved.hash {
            lib.presets_saved = state;
            lib.presets_error = None;
        } else if let Err(e) = lib.files.write_atomic("presets.json", presets.as_bytes()) {
            // the state stays stale: retried by the next command and the frame loop (backing off);
            // meanwhile the presets count as unsaved, so the UI warns and a backup refuses
            log::error!("library: presets: {e}");
            lib.presets_failed(e);
        } else {
            if lib.presets_error.take().is_some() {
                log::info!("library: presets written to disk");
            }
            lib.presets_saved = state;
            // the file now holds these bytes: the saver's cached hash of an earlier write is stale
            if let Some(saver) = self.presets_saver.as_ref() {
                saver.forget_hashes();
            }
        }
        Ok(())
    }

    /// Persist if commands left ops pending (cheap; frontends call it once per frame for state
    /// changed outside [`Session::execute`]).
    pub fn persist_if_dirty(&mut self) {
        // a catalog an internal error left half changed, whose reopen waited for a backup or for the command that was
        // running (the window learns of it by `take_torn_end`)
        if self.catalog.is_suspect() {
            self.reopen_torn_library();
            return;
        }
        let backing_off = self.library.as_ref().and_then(|l| l.retry_at).is_some_and(|t| web_time::Instant::now() < t);
        // A log write that failed on the log thread after the last command is learned here, not only by the next
        // command (after the user's last edit nothing else would poll it).
        if !backing_off
            && self.pending_log.is_empty()
            && let Some(lib) = self.library.as_mut()
        {
            lib.poll_log();
        }
        // ops a failed log write lost wait for a snapshot (written by `persist`)
        let log_lost = self.library.as_ref().is_some_and(|l| l.journal.lost() > 0);
        // (also when a background save has news: a failure must be seen without waiting for a command)
        let presets_unsaved = self.library.as_ref().is_some_and(|l| l.presets_error.is_some()) || self.presets_save_outcome_ready();
        if self.library.is_some() && (!self.pending_log.is_empty() || presets_unsaved || log_lost) && !backing_off {
            // (the pause of an earlier failed attempt at saving lost ops is over: a success must clear the error)
            if log_lost
                && self.pending_log.is_empty()
                && let Some(lib) = self.library.as_mut().filter(|l| l.presets_error.is_none())
            {
                lib.retry_at = None;
            }
            let _ = self.persist();
            // lost ops the snapshot could not save: retry after a pause, not on every frame (a snapshot of the whole
            // catalog)
            if let Some(lib) = self.library.as_mut()
                && lib.journal.lost() > 0
            {
                lib.retry_at = Some(web_time::Instant::now() + RETRY_BACKOFF);
            }
        } else if let Some(lib) = self.library.as_mut() {
            poll_compaction(lib);
        }
        self.sync_compaction_row();
    }

    /// Show a background compaction in the activity stack while it runs, and drop the row when
    /// it has landed (or failed). The snapshot itself is written on a worker thread.
    fn sync_compaction_row(&mut self) {
        let Some(lib) = self.library.as_mut() else { return };
        if !lib.journal.snapshot_running() {
            lib.compaction_row = None;
        } else if lib.compaction_row.is_none() {
            lib.compaction_row = Some(self.activity.start(
                "compaction",
                "Optimizing the catalog",
                crate::activity::Cancel::Drop("the snapshot is renamed into place only when whole, and closing the catalog writes one"),
            ));
        }
    }

    /// Changes applied in memory but not yet written to disk because saving failed: the number of
    /// queued ops (plus one for presets.json) and why (`None` when everything is saved, or no library
    /// is open). Retried by every command and by [`Session::persist_if_dirty`].
    pub fn unsaved(&self) -> Option<(usize, &str)> {
        let lib = self.library.as_ref()?;
        // ops a failed log write lost count too, until a snapshot saves them: their queue was already cleared
        let lost = usize::try_from(lib.journal.lost()).unwrap_or(usize::MAX);
        let ops = lib.unsaved_error.as_deref().filter(|_| !self.pending_log.is_empty() || lost > 0);
        let presets = lib.presets_error.as_deref();
        let n = ops.map_or(0, |_| self.pending_log.len().saturating_add(lost)).saturating_add(usize::from(presets.is_some()));
        ops.or(presets).map(|why| (n, why))
    }

    /// Flush everything and write a snapshot (on quit). Ends an open interaction first.
    ///
    /// The snapshot is written even when appending the queued ops fails: it is a fresh file
    /// holding everything in memory, so it saves those ops too (the log handle may be the only
    /// thing that's broken). Fails only if nothing could be saved; the ops then stay queued. Also fails, without
    /// closing anything (library stays open, log made durable), when a background presets.json save still runs after
    /// the wait: presets may not be on disk and a second write from here could publish a half-written file. Closing
    /// again once it ends works.
    pub fn close_library(&mut self) -> Result<()> {
        if self.library.is_none() {
            return Ok(());
        }
        // a backup in the making is of this library: it is stopped (a closing library is not held still for it)
        #[cfg(not(target_arch = "wasm32"))]
        self.abort_backup();
        // a catalog an internal error left half changed writes nothing (no sidecars, no replica, no checkpoint)
        if self.catalog.is_suspect() {
            return self.close_torn_library();
        }
        let _ = self.end_interaction();
        // what came of an image file being replaced is recorded while this library is still open
        if !self.record_replaced_files(crate::embedded_sync::PATIENCE) {
            log::warn!("closing the library: an image file is still being replaced; what comes of it is not recorded");
        }
        // the automatic sidecar writes and ML embeddings still queued are saved before the library goes
        self.flush_sidecar_writes();
        self.ml.save_store_now();
        // and what the background jobs learned they can't do (issue #2236)
        self.skips.save();
        let persisted = self.persist();
        // a presets.json save on its way finishes first (it is this library's), and a failed one
        // is made here, in the close
        let flushed = self.flush_presets();
        if self.presets_saver.is_some() && flushed {
            let saves = std::mem::replace(&mut self.background_saves, false);
            let _ = self.persist();
            self.background_saves = saves;
        } else if self.presets_saver.is_some() {
            // Still writing after the wait: no second write (could publish a half-written file); newest presets may not
            // be on disk: unsaved, and said. The library is NOT closed (no closing snapshot, identity stays, the
            // saver's cached hashes/outcome stay with it): callers read an error as "still open" (switching libraries,
            // renaming the catalog), and the outcome reaches this library's next persist, not the next library's. The
            // log is only made durable, as for an error at quit.
            let why = "presets: the background save was still running when the library closed; the newest presets may not be on disk";
            let mut text = why.to_string();
            if let Err(EngineError::NotSaved(e) | EngineError::DiskFull(e)) = &persisted {
                text = format!("{e}; {why}");
            }
            #[cfg(not(target_arch = "wasm32"))]
            crate::device_sync::flush(self);
            if let Some(lib) = self.library.as_mut() {
                lib.presets_error = Some(why.to_string());
                if let Err(e) = lib.journal.flush() {
                    log::error!("library: closing: the catalog log could not be flushed: {e}");
                }
            }
            return Err(EngineError::NotSaved(text));
        }
        if let Some(saver) = self.presets_saver.as_ref() {
            // the saver outlives this library: a library opened next must not trust what it cached
            saver.forget_hashes();
        }
        self.save_view();
        let unlogged: u64 = if persisted.is_err() { self.pending_log.iter().map(lcc_catalog::journal::record_count).sum() } else { 0 };
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        // (ops a failed log write lost count with the queued ones: the snapshot saves both)
        let before = lib.journal.seq().saturating_add(lib.journal.lost());
        // (a short log is only made durable, a catalog the store already holds writes nothing, else the closing snapshot)
        let snapshot = lib.journal.close_with_unlogged(&self.catalog, unlogged);
        if snapshot.is_err() {
            // at least everything handed to the log's thread is written and synced
            let _ = lib.journal.flush();
        }
        if unlogged > 0 && lib.journal.seq() == before + unlogged {
            // the snapshot holds the queued ops: they are saved, never append them again
            log::info!("library: {unlogged} queued change(s) saved in the closing snapshot");
            self.pending_log.clear();
            lib.unsaved_error = None;
            lib.retry_at = None;
            lib.last_error = None;
        }
        let result = match (persisted, snapshot) {
            (_, Ok(())) => Ok(()),
            // neither the log nor the snapshot took the queued ops
            (Err(EngineError::NotSaved(e) | EngineError::DiskFull(e)), Err(s)) if lib.journal.seq().saturating_add(lib.journal.lost()) == before => {
                Err(not_saved(&s, format!("{e}; snapshot: {s}")))
            }
            (_, Err(s)) => Err(s.into()),
        };
        if result.is_ok() {
            // the device-sync replica of this catalogue is written now, after the catalog, never saying more than it
            #[cfg(not(target_arch = "wasm32"))]
            crate::device_sync::flush(self);
            self.renew_library_identity();
        }
        result
    }

    /// Where the open library's sequence of changes stands, those still queued for the log included (`None`: no library).
    pub(crate) fn live_seq(&self) -> Option<u64> {
        let lib = self.library.as_ref()?;
        let queued: u64 = self.pending_log.iter().map(lcc_catalog::journal::record_count).sum();
        Some(lib.journal.seq().saturating_add(lib.journal.lost()).saturating_add(queued))
    }

    /// Whether changes are known not to be getting to disk: a save failed, and saving what waits again does not help.
    pub(crate) fn catalog_save_failing(&mut self) -> bool {
        let failing = |lib: &Library| lib.unsaved_error.is_some() || lib.journal.lost() > 0;
        let Some(lib) = self.library.as_mut() else { return false };
        lib.poll_log();
        if !failing(lib) {
            return false;
        }
        self.persist().is_err() || self.library.as_ref().is_some_and(failing)
    }

    /// Whether every change up to `mark` ([`Session::live_seq`] from right after it was made) is on disk, without waiting
    /// for the catalog log's thread: `false` while it is on its way. A change the log did not take is saved by a snapshot,
    /// made now; an error when that fails too.
    pub(crate) fn saved_up_to(&mut self, mark: u64) -> Result<bool> {
        if let Some(lib) = self.library.as_mut() {
            lib.poll_log();
            if lib.journal.lost() > 0 || !self.pending_log.is_empty() {
                self.persist()?;
            }
        }
        let Some(lib) = self.library.as_ref() else { return Ok(true) };
        if lib.journal.lost() > 0 {
            return Err(EngineError::NotSaved(lib.unsaved_error.clone().unwrap_or_default()));
        }
        Ok(self.pending_log.is_empty() && lib.journal.durable_seq() >= mark)
    }

    /// Wait until every change handed to the catalog log is durable (natively the log is written
    /// by a thread of its own). An error: a write failed and the changes it lost are saved by
    /// the next save (a snapshot). A no-op without a library.
    pub fn flush_catalog(&mut self) -> Result<()> {
        // diagnostics (issue #1363): waiting for the log writer, listed while it runs
        lcc_diag::traced(lcc_diag::Level::Detail, lcc_diag::Subsystem::Catalog, "flush_catalog", &[], crate::diag_outcome, |_| {
            self.flush_catalog_inner()
        })
    }

    fn flush_catalog_inner(&mut self) -> Result<()> {
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        lib.journal.flush().map_err(|e| {
            let reason = e.to_string();
            lib.last_error = Some(reason.clone());
            lib.unsaved_error = Some(reason.clone());
            not_saved(&e, reason)
        })
    }

    /// Let go of the open library's lock (and with it the owner note, `catalog.lock.owner`) while
    /// the library stays open in this session. For a host that ends the process without running
    /// destructors (`std::process::exit`), after [`Session::close_library`] has saved: the OS would
    /// free the lock anyway, but only the lock's `Drop` removes the note. Nothing else is
    /// protected after this, so call it only when the process is about to end. A no-op without a
    /// library or a lock.
    pub fn release_library_lock(&mut self) {
        drop(self.take_library_lock());
    }

    /// The open library's folder is on a file system that could not lock it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn library_lock_unsupported(&self) -> bool {
        self.library.as_ref().and_then(|l| l.lock.as_ref()).is_some_and(|l| !l.held())
    }

    /// The open library's lock, taken out of it (`None` without a library or a lock): a restore holds it while the library
    /// is closed, and the library is opened again with it ([`Session::close_for_restore`]).
    pub(crate) fn take_library_lock(&mut self) -> Option<LibraryLock> {
        self.library.as_mut().and_then(|l| l.lock.take())
    }

    fn view_json(&self) -> Vec<u8> {
        let view = ViewFile {
            source: self.source,
            // the day only while it is shown, as the folder is
            memories_day: if self.source == LibrarySource::Memories { self.memories_day.clone() } else { String::new() },
            browse: self.browse.clone(),
            // only while it is shown: a leftover would be a stale choice nobody made
            library_folder: self.library_folder.clone().filter(|_| self.source == LibrarySource::LibraryFolder),
            folder_direct: !self.folder_subfolders,
            union: self.union().map(<[crate::UnionMember]>::to_vec).unwrap_or_default(),
            lock_filters: (!self.lock_filters).then_some(false),
            remember_filters: self.remember_filters,
            sort: self.sort,
            selection: self.selection.clone(),
            previous_export: self.previous_export.clone(),
        };
        serde_json::to_vec_pretty(&view).unwrap_or_default()
    }

    /// Save the view state (source, sort, selection) if it changed since it was last
    /// written. Native hosts get this from [`Session::close_library`]; the browser host calls it
    /// periodically, since a tab can be closed without notice.
    pub fn save_view(&mut self) {
        if self.library.is_none() {
            return;
        }
        let v = self.view_json();
        let Some(lib) = self.library.as_mut() else { return };
        if v != lib.view_written && !lib.blocked.contains(&"view.json") {
            match lib.files.write_atomic("view.json", &v) {
                Ok(()) => lib.view_written = v,
                Err(e) => log::error!("library: view: {e}"),
            }
        }
    }

    /// Save the folder stamps of the last poll ([`crate::folder_watch`]; no-op for in-memory
    /// sessions).
    pub fn save_folder_stamps(&mut self) -> Result<()> {
        let v = serde_json::to_vec(&crate::folder_watch::WatchStateRef { stamps: &self.folder_stamps, new: &self.folder_new }).unwrap_or_default();
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        lib.files.write_atomic(FOLDER_STAMPS, &v).map_err(|e| EngineError::Other(format!("{FOLDER_STAMPS}: {e}")))
    }

    /// Save the library preferences (no-op for in-memory sessions). Both writes are made regardless of the first; if
    /// both fail the library's own file's error is returned and the app store's is logged.
    pub fn save_prefs(&mut self) -> Result<()> {
        let store = self.save_app_store();
        match (self.write_prefs_file(), store) {
            (Err(e), Err(s)) => {
                log::error!("store: {s}");
                Err(e)
            }
            (Err(e), Ok(())) => Err(e),
            (Ok(()), store) => store,
        }
    }

    /// prefs.json (and the previews in the catalog's settings) of the open library.
    fn write_prefs_file(&mut self) -> Result<()> {
        let prefs = PrefsFile {
            xmp: self.xmp,
            embedded_sync: self.embedded,
            last_export: self.last_export.clone(),
            last_merge: self.last_merge.clone(),
            export_presets: self.export_presets.clone(),
            export_groups: self.export_groups.clone(),
            naming_memory: self.naming_memory.clone(),
            metadata_presets: self.metadata_presets.clone(),
            import_presets: self.import_presets.clone(),
            filter_presets: self.filter_presets.clone(),
            curve_presets: self.curve_presets.clone(),
            crop_aspects: self.crop_aspects.clone(),
            mask_effects: self.mask_effects.clone(),
            mask_tool_effects: self.mask_tool_effects.clone(),
            label_sets: self.label_sets.clone(),
            naming_presets: self.naming_presets.clone(),
            lut_profiles: self.lut_profiles.clone(),
            keyword_sets: self.keyword_sets.clone(),
            keyword_set: self.keyword_set.clone(),
            recent_keywords: self.recent_keywords.clone(),
            keyword_shortcut: None,
            keyword_shortcuts: self.keyword_shortcut.clone(),
            import: self.import_defaults.clone(),
            camera_profile_defaults: self.camera_profile_defaults.clone(),
            raw_decoders: self.raw_decoders.clone(),
            cache_mb: self.cache_mb,
            prep: self.prep.library,
            prep_unfinished: self.prep.unfinished,
            smart_previews_dir: self.smart_previews_dir.as_ref().map(|d| d.to_string_lossy().to_string()),
            forget_local_days: Some(self.forget_local_days),
            // on disk they live in the catalog's settings (below)
            previews: if self.library.as_ref().is_some_and(|l| l.on_disk) { Default::default() } else { self.preview_prefs },
            legacy: self.legacy_stored(),
            hold_view: self.hold_view,
            folder_watch: self.folder_watch,
            store_with_library: self.library.as_ref().is_some_and(|l| l.store_with_library),
            dialogs: self.dialogs.clone(),
        };
        let serialize = |e: serde_json::Error| EngineError::Other(format!("prefs: couldn't be serialized: {e}"));
        let v = serde_json::to_value(prefs).map_err(serialize)?;
        // while the app store holds them, the library's own copies are written back as read
        let v = match (v, self.library.as_ref()) {
            (serde_json::Value::Object(mut map), Some(lib)) if !lib.own_store => {
                for k in crate::app_store::SHARED_PREFS_KEYS {
                    match lib.frozen.get(k) {
                        Some(old) => map.insert(k.to_string(), old.clone()),
                        None => map.remove(k),
                    };
                }
                // auto import stays with the library
                let mut import = lib.frozen.get("import").cloned().unwrap_or_else(|| serde_json::json!({}));
                if let serde_json::Value::Object(im) = &mut import {
                    im.insert("autoFolder".into(), serde_json::to_value(&self.import_defaults.auto_folder).map_err(serialize)?);
                    im.insert("autoCopy".into(), serde_json::Value::Bool(self.import_defaults.auto_copy));
                    im.insert("autoPaused".into(), serde_json::Value::Bool(self.import_defaults.auto_paused));
                    im.insert("autoOptions".into(), serde_json::to_value(&self.import_defaults.auto_options).map_err(serialize)?);
                    im.insert("autoAlbum".into(), serde_json::to_value(&self.import_defaults.auto_album).map_err(serialize)?);
                }
                map.insert("import".into(), import);
                serde_json::to_vec_pretty(&serde_json::Value::Object(map)).map_err(serialize)?
            }
            (v, _) => serde_json::to_vec_pretty(&v).map_err(serialize)?,
        };
        let Some(lib) = self.library.as_mut() else { return Ok(()) };
        #[cfg(not(target_arch = "wasm32"))]
        if lib.on_disk {
            let mut cs = lcc_catalog::library::CatalogSettings::load(&lib.dir);
            let v = Some(serde_json::to_value(self.preview_prefs).map_err(serialize)?);
            if cs.previews != v {
                cs.previews = v;
                cs.save(&lib.dir).map_err(|e| EngineError::Other(format!("catalog settings: {e}")))?;
            }
        }
        if lib.blocked.contains(&"prefs.json") {
            return Err(EngineError::Other(
                "prefs: prefs.json couldn't be read when the library opened, so it isn't overwritten; reopen the library to save preferences".into(),
            ));
        }
        lib.files.write_atomic("prefs.json", &v).map_err(|e| EngineError::Other(format!("prefs: {e}")))
    }

    /// Warnings about the open library not handed out yet: its settings files, and a lock that
    /// couldn't be taken (the UI shows each once; the CLI and MCP print them on stderr).
    pub fn take_library_warnings(&mut self) -> Vec<String> {
        let mut out = self.take_store_warnings();
        let Some(lib) = self.library.as_mut() else { return out };
        out.extend(lib.settings_warnings.get(lib.warnings_reported..).unwrap_or_default().iter().cloned());
        lib.warnings_reported = lib.settings_warnings.len();
        out
    }

    /// The edited photos' latest previews (their last loupe view and grid thumbnail) are the last
    /// pictures a full disk cache lets go: the only pictures of their edits (a photo as shot has its
    /// camera JPEG). A full cache otherwise lost every rendered edit, and the loupe had nothing but
    /// the unedited camera JPEG.
    ///
    /// Telling which photos are edited asks each photo's camera defaults, which look its camera up
    /// by name in the camera tables and profiles: most of a minute for 300 000 photos, which every
    /// opening of the library waited for (issue #979). It is worked out on a thread of its own with
    /// a row in the activity stack that can stop it; the cache prunes nothing until it is known.
    /// A library of up to [`INLINE_EDITED_PHOTOS`] photos is looked through at once (a moment).
    pub fn keep_edited_previews_last(&self) {
        let cache = self.media.rendered.clone();
        let Some(d) = cache.disk() else { return };
        // (shared, not copied: the photos are reference-counted)
        let photos: Vec<std::sync::Arc<lcc_catalog::Photo>> = self.catalog.photos().cloned().collect();
        if cfg!(target_arch = "wasm32") || photos.len() <= INLINE_EDITED_PHOTOS {
            d.keep_last(edited_preview_keys(&photos, &|| false, &|_, _| ()).unwrap_or_default());
            return;
        }
        d.keep_last_pending();
        #[cfg(not(target_arch = "wasm32"))]
        {
            use std::sync::atomic::{AtomicBool, Ordering};
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let task = self.activity.start("cache", EDITED_PREVIEWS_LABEL, crate::activity::Cancel::Flag(stop.clone()));
            let worker = cache.clone();
            let spawned = std::thread::Builder::new().name("lc-keep-edited".into()).spawn(move || {
                // the row stays while this runs (it is dropped with the closure, however that ends)
                let row = task;
                // (also given up when the library is closed or another is opened: the cache is retired then)
                let stopped = || stop.load(Ordering::Relaxed) || worker.generation() == u64::MAX;
                let Some(d) = worker.disk() else { return };
                match edited_preview_keys(&photos, &stopped, &|done, of| row.progress(done as u64, of as u64)) {
                    Some(keys) => d.keep_last(keys),
                    None => d.keep_last_unknown(),
                }
            });
            // (not started: worked out here, as before)
            if let Err(e) = spawned {
                log::warn!("thumbnail cache: edited photos looked through on this thread: {e}");
                let photos: Vec<std::sync::Arc<lcc_catalog::Photo>> = self.catalog.photos().cloned().collect();
                d.keep_last(edited_preview_keys(&photos, &|| false, &|_, _| ()).unwrap_or_default());
            }
        }
    }

    /// The thumbnail disk cache budget in bytes ([`Session::cache_mb`], else the default, which
    /// grows with the library: [`crate::media::default_disk_cache_bytes`]).
    pub fn cache_bytes(&self) -> u64 {
        match (self.cache_mb, self.media.rendered.disk()) {
            (0, Some(d)) => self.cache_bytes_in(d.dir()),
            (0, None) => crate::media::default_disk_cache_bytes(self.catalog.len()),
            (mb, _) => u64::from(mb) << 20,
        }
    }

    /// [`Self::cache_bytes`] for a cache in `dir`: Automatic is a share of its drive's free space
    /// ([`crate::media::automatic_disk_cache_bytes`]; looked up at most once a minute).
    pub fn cache_bytes_in(&self, dir: &std::path::Path) -> u64 {
        if self.cache_mb != 0 {
            return u64::from(self.cache_mb) << 20;
        }
        let used = self.media.rendered.disk().filter(|d| d.dir() == dir).and_then(|d| d.known_size()).unwrap_or(0);
        crate::media::automatic_disk_cache_bytes(self.catalog.len(), self.cache_drive_free(dir), used)
    }

    /// What Automatic would make the preview cache now (Settings shows it), whatever is chosen.
    pub fn automatic_cache_bytes(&self) -> u64 {
        match self.media.rendered.disk() {
            Some(d) => crate::media::automatic_disk_cache_bytes(self.catalog.len(), self.cache_drive_free(d.dir()), d.known_size().unwrap_or(0)),
            None => crate::media::default_disk_cache_bytes(self.catalog.len()),
        }
    }

    /// The free space of the drive holding `dir` (`None`: unknown), looked up again after a minute.
    fn cache_drive_free(&self, dir: &std::path::Path) -> Option<u64> {
        let mut known = self.cache_drive_free.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, d, free)) = known.as_ref()
            && d == dir
            && at.elapsed() < std::time::Duration::from_secs(60)
        {
            return *free;
        }
        let free = lcc_sysmem::free_disk_space(dir);
        *known = Some((web_time::Instant::now(), dir.to_path_buf(), free));
        free
    }

    /// Bring the disk cache's budget up to date with the library (photos were added since it was
    /// set): cheap, nothing is read or written. Called before previews are built.
    pub fn fit_disk_cache(&mut self) {
        let want = self.cache_bytes();
        if let Some(d) = self.media.rendered.disk()
            && d.budget() != want
        {
            d.set_budget(want);
        }
    }

    /// Change the thumbnail disk cache budget (MB, 0 = default) in place: the cached thumbnails
    /// stay (the next write trims to the new size), and so do the textures shown from them.
    /// Saved with the library preferences.
    pub fn set_cache_mb(&mut self, mb: u32) -> Result<()> {
        self.cache_mb = mb;
        if let Some(lib) = self.library.as_ref().filter(|l| l.on_disk) {
            let dir = lib.thumbs_dir();
            self.media.set_disk_cache_bytes(&dir, self.cache_bytes());
        }
        self.save_prefs()
    }

    /// Save, then start compacting in the background (natively; synchronously elsewhere): after
    /// a change that shrinks the catalog a lot, so the smaller snapshot replaces the old one.
    /// Errors are logged and reported like other persistence errors (nothing is lost).
    pub fn compact_soon(&mut self) {
        if let Err(e) = self.persist() {
            log::error!("library: {e}");
            return;
        }
        if self.interaction.is_some() {
            return;
        }
        let Some(lib) = self.library.as_mut() else { return };
        if let Err(e) = lib.journal.snapshot_in_background(&self.catalog) {
            log::error!("library: compaction: {e}");
            lib.last_error = Some(format!("compaction: {e}"));
        }
        self.sync_compaction_row();
    }

    /// Compact the log into a snapshot now. Natively the snapshot is written on a worker thread
    /// (as the automatic compaction is): serialising a large catalog on the calling thread — the
    /// UI's — froze the window for tens of seconds on a 28 000-photo library (issue #448). The
    /// compaction finishes through the frame loop's [`Session::persist_if_dirty`]; a failure
    /// loses nothing (the log is kept whole) and is retried once the log has grown again.
    pub fn compact_library(&mut self) -> Result<()> {
        self.persist()?;
        if self.interaction.is_some() {
            return Err(EngineError::Other("can't compact during an interaction".into()));
        }
        if let Some(lib) = self.library.as_mut()
            && let Err(e) = lib.journal.snapshot_in_background(&self.catalog)
        {
            log::error!("library: compaction: {e}");
            lib.last_error = Some(format!("compaction: {e}"));
        }
        self.sync_compaction_row();
        Ok(())
    }
}

/// Catalog-level operations (native: a catalog is a folder with a v4 store).
impl Session {
    /// Whether JPEGs beside raws import as the raw's companions (issue #1692): the open
    /// catalog's setting (`CatalogSettings::raw_jpeg_companions`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn raw_jpeg_companions(&self) -> bool {
        self.catalog_settings().raw_jpeg_companions
    }

    /// Whether JPEGs beside raws import as the raw's companions (issue #1692). The browser keeps
    /// no catalog settings file, so it is what a library without one has: on.
    #[cfg(target_arch = "wasm32")]
    pub fn raw_jpeg_companions(&self) -> bool {
        true
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Session {
    /// The open catalog's folder, when it is one on disk with a v4 store (backup, integrity
    /// test, optimise, catalog settings need it).
    pub fn catalog_dir(&self) -> Option<&Path> {
        self.library.as_ref().filter(|l| l.on_disk && l.journal.has_db()).map(|l| l.dir.as_path())
    }

    /// Run `f` on the open catalog's journal and catalog, after the queued ops are written (so a
    /// checkpoint holds them).
    fn with_catalog_journal<T>(&mut self, f: impl FnOnce(&mut Journal, &lcc_catalog::Catalog) -> lcc_catalog::Result<T>) -> Result<T> {
        if self.interaction.is_some() {
            return Err(EngineError::Other("finish the edit in progress first".into()));
        }
        self.persist()?;
        let lib = self.library.as_mut().filter(|l| l.on_disk && l.journal.has_db());
        let lib = lib.ok_or_else(|| EngineError::Other("no catalog on disk is open (an in-memory or browser library has no backups)".into()))?;
        Ok(f(&mut lib.journal, &self.catalog)?)
    }

    /// The open catalog's settings (`catalog-settings.json`); the defaults when none is on disk.
    pub fn catalog_settings(&self) -> lcc_catalog::library::CatalogSettings {
        self.catalog_dir().map(lcc_catalog::library::CatalogSettings::load).unwrap_or_default()
    }

    /// Save the open catalog's settings.
    pub fn set_catalog_settings(&mut self, settings: &lcc_catalog::library::CatalogSettings) -> Result<()> {
        let dir = self.catalog_dir().ok_or_else(|| EngineError::Other("no catalog on disk is open".into()))?.to_path_buf();
        settings.save(&dir)?;
        Ok(())
    }

    /// Back up the catalog into `root` (default: the catalog settings' backup folder). Returns
    /// the backup's folder.
    pub fn backup_catalog(&mut self, root: Option<&Path>) -> Result<PathBuf> {
        let settings = self.catalog_settings();
        let dir = self.catalog_dir().map(Path::to_path_buf).unwrap_or_default();
        let root = root.map(Path::to_path_buf).unwrap_or_else(|| settings.backup_root(&dir));
        self.quiesce_for_backup()?;
        self.with_catalog_journal(|j, c| j.backup(c, &root, settings.keep_backups))
    }

    /// The library's files a backup reads through a link, which a restore would refuse to replace
    /// ([`lcc_catalog::library::linked_into_backup`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn linked_into_backup(&self) -> Vec<String> {
        self.catalog_dir().map(lcc_catalog::library::linked_into_backup).unwrap_or_default()
    }

    /// Test the catalog's integrity (a checkpoint first).
    pub fn check_catalog_integrity(&mut self) -> Result<lcc_catalog::library::IntegrityReport> {
        self.with_catalog_journal(|j, c| j.check_integrity(c))
    }

    /// Optimise the catalog: its store rewritten, indexes rebuilt, compacted.
    pub fn optimize_catalog(&mut self) -> Result<lcc_catalog::library::OptimizeReport> {
        self.with_catalog_journal(|j, c| j.optimize(c))
    }

    /// Whether quitting should back the catalog up: its schedule says one is due and something
    /// changed since the last backup (ops waiting to be written count as a change). A library
    /// opened, looked through and closed again is not backed up, and its user isn't asked to.
    pub fn catalog_backup_wanted(&self) -> bool {
        if self.catalog_dir().is_none() {
            return false;
        }
        let settings = self.catalog_settings();
        let now = lcc_catalog::library::now_secs();
        if !self.pending_log.is_empty() || self.interaction.is_some() {
            return settings.backup_due(now);
        }
        let mark = self.library.as_ref().and_then(|l| l.journal.backup_mark().ok());
        settings.backup_wanted(now, mark.as_deref())
    }

    /// The exit-time backup: when the catalog's schedule says one is due (with the integrity
    /// test and optimise when set). `Ok(None)`: not due, or no catalog on disk.
    pub fn backup_catalog_if_due(&mut self) -> Result<Option<PathBuf>> {
        if self.catalog_dir().is_none() || !self.catalog_settings().backup_due(lcc_catalog::library::now_secs()) {
            return Ok(None);
        }
        let _ = self.end_interaction();
        self.quiesce_for_backup()?;
        self.with_catalog_journal(|j, c| j.backup_if_due(c))
    }

    /// Start a backup of the open library (into `root`, default the catalog settings' backup folder) on a thread of its own,
    /// with a row in the activity stack that shows the bytes and stops it. It returns at once; the app calls
    /// [`Session::poll_backup`] every frame and the backup is over when that says so. Until then the library holds still
    /// ([`Session::backup_running`]): a command that changes it is refused.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn start_backup(&mut self, root: Option<&Path>, reason: lcc_catalog::manifest::Reason) -> Result<()> {
        if self.backup.is_some() {
            return Err(EngineError::Other("a backup of the catalog is already being made".into()));
        }
        let settings = self.catalog_settings();
        let dir = self.catalog_dir().map(Path::to_path_buf).unwrap_or_default();
        let root = root.map(Path::to_path_buf).unwrap_or_else(|| settings.backup_root(&dir));
        self.quiesce_for_backup()?;
        // (the backup made when the app quits is preceded by the integrity test, as `catalog.backupIfDue` is)
        if reason == lcc_catalog::manifest::Reason::Exit {
            self.with_catalog_journal(|j, c| j.test_records_before_backup(c, &settings))?;
        }
        let keep = settings.keep_backups;
        let job = self.with_catalog_journal(|j, c| j.backup_prepare(c, &root, keep, reason))?;
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let guard = self.activity.start("backup", "Backing up the catalog", crate::activity::Cancel::Flag(cancel.clone()));
        match crate::backup_task::BackupTask::start(job, reason, guard, cancel, std::sync::Arc::clone(&self.backup_start_held)) {
            Ok(task) => {
                self.backup = Some(task);
                Ok(())
            }
            Err(why) => Err(EngineError::Other(why)),
        }
    }

    /// For tests: while held, the thread of a backup started from now on waits before it begins, so that the test can act
    /// (cancel, read the status) with the backup certain to be running. Release it, or cancel, and the thread goes on.
    #[doc(hidden)]
    #[cfg(not(target_arch = "wasm32"))]
    pub fn hold_backup_start(&self, held: bool) {
        self.backup_start_held.store(held, std::sync::atomic::Ordering::Relaxed);
    }

    /// A backup is being built: the library holds still.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn backup_running(&self) -> bool {
        self.backup.is_some()
    }

    /// How far the running backup is, if one is.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn backup_status(&self) -> Option<crate::backup_task::BackupStatus> {
        self.backup.as_ref().map(crate::backup_task::BackupTask::status)
    }

    /// Stop the running backup: nothing is published and nothing is left hidden. It ends within a chunk; the app sees it
    /// in [`Session::poll_backup`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn cancel_backup(&self) {
        if let Some(task) = &self.backup {
            task.cancel();
        }
    }

    /// Once a frame while a backup runs: keeps its row in the activity stack up to date and, when the thread is done,
    /// ends the task (a built backup is finished: older ones pruned, the library told when it was made) and says how it
    /// ended. `None` while it runs and when none does.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_backup(&mut self) -> Option<crate::backup_task::BackupEvent> {
        let task = self.backup.as_ref()?;
        task.report();
        if !task.finished() {
            return None;
        }
        let reason = task.status().reason;
        let event = self.backup.take().map(crate::backup_task::BackupTask::end)?;
        if reason == lcc_catalog::manifest::Reason::Exit && matches!(event, crate::backup_task::BackupEvent::Done(..)) {
            let settings = self.catalog_settings();
            // (the backup is made whatever becomes of the optimise: a failure is logged, as at the exit hook)
            if let Err(e) = self.with_catalog_journal(|j, c| j.optimize_after_backup(c, &settings)) {
                log::warn!("catalog: the backup was made, but the catalog could not be optimised: {e}");
            }
        }
        Some(event)
    }

    /// Stop a running backup and wait for its thread (the library is closing or being replaced).
    #[cfg(not(target_arch = "wasm32"))]
    fn abort_backup(&mut self) {
        if let Some(task) = self.backup.take() {
            task.cancel();
            // (dropping it joins the thread, which stops within a chunk, and removes its hidden folder)
            drop(task);
        }
    }

    /// What a copy of the library takes from the engine's stores is on disk, and stays as it is while the copy is read back.
    ///
    /// A copy is checked by reading each file back against the source: a file that changes between the two fails the
    /// check and the whole backup is discarded. The stores that write their own files are therefore settled first:
    /// - a `presets.json` save on its way finishes (an error if it is still running after the wait: a copy would be of a
    ///   file being replaced);
    /// - the face scan's and the focus scan's records of the photos they have been through are appended to in place, from
    ///   what the scan holds in memory; they are written now, so the copy holds every photo the catalog's results are for.
    ///
    /// The copy runs on this thread and so does everything that writes these files, so nothing writes them while it runs.
    pub(crate) fn quiesce_for_backup(&mut self) -> Result<()> {
        if !self.flush_presets() {
            return Err(EngineError::Other(
                "the presets are still being saved; the backup would copy a file that is being replaced. Try again in a moment".into(),
            ));
        }
        if let Err(e) = self.faces.scanned.save() {
            // (the ids stay pending: the copy then holds the record as it was last saved, which is behind, never ahead)
            log::warn!("backup: the face scan's record could not be saved first: {e}");
        }
        crate::focus_scan::save_record(self);
        // the face embeddings and the search index are held in memory between saves (a failed save leaves the file as
        // it was, so the copy is behind, never wrong)
        if let Err(e) = self.faces.index.save() {
            log::warn!("backup: the face embeddings could not be saved first: {e}");
        }
        self.ml.save_store_now();
        Ok(())
    }
}

/// The warning for a library opened without its one-program-at-a-time lock (issue #171): its
/// file system can't lock `catalog.lock` (some network shares). It opens anyway, as documented —
/// refusing would lock the user out — but the user must learn that a second program could open it.
/// What an upgrade of the library's catalog did and how to go back (`None` when it wasn't
/// upgraded, or no copy was kept: a new or in-memory library).
pub const UPGRADE_NOTICE_START: &str = "This catalog was upgraded";

/// See [`UPGRADE_NOTICE_START`]: the text always begins with it, so the UI can title it as news, not a problem.
fn upgrade_notice(report: &LoadReport) -> Option<String> {
    let (from, kept) = (report.upgraded_from?, report.upgrade_backup.as_ref()?);
    Some(format!(
        "{UPGRADE_NOTICE_START} from format v{from} to v{}, so older versions of the app can't open the library \
         itself any more. A copy of it as it was is kept, unchanged, in {}: to go back to an older version, quit and open that \
         folder in the older version. Don't copy its files over the library's own: what you then did in the older version would be \
         lost when this one next opened the library. Changes made since the upgrade are not in the copy.",
        lcc_catalog::journal::VERSION,
        kept.display()
    ))
}

/// What a library that lost the end of its catalog log must tell the user (issue #1359): the app stopped (a crash,
/// a power cut, the app killed) while it was writing its last change, so that change was dropped when the library
/// opened. Only a large one is worth a word: a small torn record is a moment's edit, a large one an import or a paste
/// to many photos, which the user must do again.
fn torn_notice(report: &LoadReport) -> Option<String> {
    const WORTH_TELLING: u64 = 1 << 20;
    (report.torn_bytes >= WORTH_TELLING).then(|| {
        let mb = report.torn_bytes as f64 / 1_000_000.0;
        let size = if mb >= 1000.0 { format!("{:.1} GB", mb / 1000.0) } else { format!("{mb:.0} MB") };
        format!(
            "The app stopped while it was saving the library's last change ({size}), so that change was not saved. If you \
             were importing photos or changing many at once at the time, those photos are not in the library or not \
             changed: import them, or make the change, again."
        )
    })
}

/// What a library whose log of recent changes was damaged part-way must tell the user: the open replays the log up to the
/// damaged record and stops there, since the records after it cannot follow a missing one, and the whole log is kept
/// untouched as `catalog.log.damaged-<n>` while the library carries on from the last good record. The changes after the
/// damage are therefore not in the library the user sees, which is exactly what they must be told (a log can hold weeks of
/// edits: closing a library no longer rewrites it). Always worth a word, however few records follow.
fn damaged_log_notice(report: &LoadReport, dir: &std::path::Path) -> Option<String> {
    let name = report.damaged.as_deref()?;
    // changes that were read but refused (`failed` counts the unreadable records too)
    let refused = report.failed.saturating_sub(report.unreadable);
    if refused > 0 {
        let what = if refused == 1 { "1 of the recent changes".to_string() } else { format!("{refused} of the recent changes") };
        return Some(format!(
            "{what} to this catalog could not be applied, so the library does not show all that was done. Nothing was \
             deleted: the list of recent changes is kept in the file {name} in {}. Keep that file. To get those changes \
             back, restore the library's catalog files from a backup made before this happened, or report the problem and \
             attach that file. If you only want to carry on, nothing needs to be done.",
            dir.display()
        ));
    }
    Some(format!(
        "The library's list of recent changes was damaged part-way, so only the changes made before the damage are in the \
         library now. The changes made after it (ratings, flags, keywords, collections and other edits) are not in what \
         you see, but nothing was deleted: they are kept in the file {name} in {}. Keep that file. To get those changes \
         back, restore the library's catalog files from a backup made before this happened, or report the problem and \
         attach that file. If you only want to carry on, nothing needs to be done.",
        dir.display()
    ))
}

/// What a library whose catalog store holds records this version could not read must tell the user: they are left
/// out of what the library shows, kept as they are in the store, and the store is not optimised meanwhile (that would
/// delete them). The likely cause is a version of the app that wrote something this one can't read.
fn unreadable_notice(report: &LoadReport) -> Option<String> {
    let n = report.unreadable;
    // records that failed their checksum were damaged on disk (or by a copy): no other version of the app reads them
    if report.checksum_failed > 0 {
        let d = report.checksum_failed;
        let what = if n == 1 { "1 record".to_string() } else { format!("{n} records") };
        let damaged = if d == n {
            if d == 1 { "It failed its checksum".to_string() } else { "They failed their checksums".to_string() }
        } else {
            format!("{d} of them failed {} checksum{}", if d == 1 { "its" } else { "their" }, if d == 1 { "" } else { "s" })
        };
        return Some(format!(
            "{what} in this library's catalog could not be read, so the photos, collections or other items {} are left out \
             of what the library shows. {damaged}: the catalog file was damaged on disk, so what {} would be wrong. \
             Nothing was repaired or deleted, and the catalog is not optimised while this lasts. Restore the catalog \
             from a backup (and check the disk it is on); importing from this library into a new one also brings across \
             everything that can still be read.",
            if n == 1 { "it holds" } else { "they hold" },
            if d == 1 { "it holds" } else { "they hold" },
        ));
    }
    (n > 0).then(|| {
        let what = if n == 1 { "1 record".to_string() } else { format!("{n} records") };
        format!(
            "{what} in this library's catalog could not be read, so the photos, collections or other items {} are \
             left out of what the library shows. {} kept in the catalog as {}, and the catalog is not optimised \
             while this lasts, because optimising would delete {}. If another version of the app opened this library \
             recently, open it in that version; otherwise restore the catalog from a backup.",
            if n == 1 { "it holds" } else { "they hold" },
            if n == 1 { "It is" } else { "They are" },
            if n == 1 { "it is" } else { "they are" },
            if n == 1 { "it" } else { "them" },
        )
    })
}

fn unlocked_warning(lock: Option<&LibraryLock>) -> Option<String> {
    lock.filter(|l| !l.held()).map(|_| {
        "This library could not be locked (its catalog.lock file can't be locked where it is stored, e.g. on some network \
         shares), so it is open without protection against a second program: use it in one app or command at \
         a time, or changes made in one of them can be lost."
            .to_string()
    })
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    /// Issue #1359: a command that saves its own changes while it runs (an import, batch by batch) still counts as
    /// having changed something, so the end of the command waits for the log as any other does: its record is on
    /// disk when it reports success.
    #[test]
    fn a_command_that_saved_as_it_ran_is_on_disk_when_it_returns() {
        let dir = std::env::temp_dir().join(format!("lc-saved-as-it-ran-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Session::new().with_fs();
        s.open_library(&dir, false).unwrap();
        let before = s.logged_ops;
        s.execute_fn("test.import", |s| {
            let p = lcc_catalog::Photo::new(
                lcc_catalog::PhotoId(77),
                lcc_catalog::Source::File { path: "/x/a.jpg".into() },
                "a.jpg",
                "JPEG",
                6,
                4,
                "2026-01-01",
            );
            s.apply_system(lcc_catalog::Op::AddPhoto { photo: Box::new(p) })?;
            s.persist()?;
            Ok(serde_json::Value::Null)
        })
        .unwrap();
        assert!(s.logged_ops > before);
        let log = std::fs::read_to_string(dir.join(lcc_catalog::journal::LOG)).unwrap_or_default();
        assert!(log.contains("a.jpg"), "the record is on disk: {log}");
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #1359: a large torn record (an import cut short) is said in plain words; a small one is not.
    #[test]
    fn a_large_dropped_record_is_said_in_plain_words() {
        let r = |torn_bytes| LoadReport { torn_bytes, ..Default::default() };
        assert!(torn_notice(&r(0)).is_none());
        assert!(torn_notice(&r(4096)).is_none());
        let big = torn_notice(&r(6_442_450_941)).unwrap();
        assert!(big.contains("6.4 GB") && big.contains("import them"), "{big}");
        assert!(torn_notice(&r(49_000_000)).unwrap().contains("49 MB"));
    }

    /// A log damaged part-way is said at open, with the name of the file that keeps what came after the damage; a sound log
    /// says nothing.
    #[test]
    fn a_damaged_log_is_said_in_plain_words_with_the_file_that_keeps_the_rest() {
        let dir = std::path::Path::new("/lib");
        assert!(damaged_log_notice(&LoadReport::default(), dir).is_none());
        let r = LoadReport { damaged: Some("catalog.log.damaged-119".into()), ..Default::default() };
        let n = damaged_log_notice(&r, dir).unwrap();
        assert!(n.contains("catalog.log.damaged-119") && n.contains("/lib") && n.contains("nothing was deleted") && n.contains("backup"), "{n}");
        // changes that were read and refused are said as that; unreadable records are counted apart
        let said = |failed, unreadable| damaged_log_notice(&LoadReport { failed, unreadable, ..r.clone() }, dir).unwrap();
        let n = said(3, 1);
        assert!(n.contains("2 of the recent changes") && n.contains("could not be applied") && n.contains("catalog.log.damaged-119"), "{n}");
        assert!(said(1, 1).contains("damaged part-way"));
    }

    /// Records the catalog store could not decode are said in plain words at open; a library read whole says nothing.
    #[test]
    fn unreadable_catalog_records_are_said_in_plain_words() {
        let r = |unreadable| LoadReport { unreadable, ..Default::default() };
        assert!(unreadable_notice(&r(0)).is_none());
        let one = unreadable_notice(&r(1)).unwrap();
        assert!(one.starts_with("1 record ") && one.contains("not optimised") && one.contains("backup"), "{one}");
        let many = unreadable_notice(&r(12)).unwrap();
        assert!(many.starts_with("12 records ") && many.contains("delete them"), "{many}");
    }

    /// Issue #1903: records that failed their checksum are said as damage on disk (not another version of the app), with
    /// the way out: a backup, or importing what can still be read.
    #[test]
    fn records_that_failed_their_checksum_are_said_as_damage_on_disk() {
        let r = |unreadable, checksum_failed| LoadReport { unreadable, checksum_failed, ..Default::default() };
        let one = unreadable_notice(&r(1, 1)).unwrap();
        assert!(one.starts_with("1 record ") && one.contains("It failed its checksum") && one.contains("damaged on disk"), "{one}");
        assert!(one.contains("backup") && one.contains("importing") && !one.contains("another version"), "{one}");
        let some = unreadable_notice(&r(5, 2)).unwrap();
        assert!(some.starts_with("5 records ") && some.contains("2 of them failed their checksums"), "{some}");
    }

    /// `--library <dir>/catalog.snap` failed with the OS's "File exists" (creating a folder over
    /// the file); it opens the library that file belongs to.
    #[test]
    fn a_librarys_own_file_opens_its_folder_and_any_other_file_is_a_clear_error() {
        let dir = std::env::temp_dir().join(format!("lc-resolve-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&dir, false).unwrap();
        s.close_library().unwrap();
        drop(s);
        assert!(is_library(&dir));
        let snap = dir.join(lcc_catalog::journal::SNAPSHOT);
        assert_eq!(resolve_dir(&snap).unwrap(), dir);
        let mut s = Session::new().with_fs();
        s.open_library(&snap, false).unwrap();
        assert_eq!(s.library.as_ref().map(|l| l.dir.clone()), Some(dir.clone()));
        drop(s);

        let other = dir.join("notes.txt");
        std::fs::write(&other, b"x").unwrap();
        let e = Session::new().with_fs().open_library(&other, false).err().unwrap().to_string();
        assert!(e.contains("is a file"), "{e}");
        assert!(!e.contains("File exists"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A catalog read on a worker thread ([`load_catalog`]) and staged opens as read, under the
    /// lock it holds; one staged for another folder is let go and the open reads its own (#979).
    #[test]
    fn a_staged_catalog_read_on_a_worker_is_what_the_open_uses() {
        let dir = std::env::temp_dir().join(format!("lc-staged-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, b) = (dir.join("a"), dir.join("b"));
        for (d, demo) in [(&a, true), (&b, false)] {
            let mut s = Session::new().with_fs();
            s.open_library(d, demo).unwrap();
            s.close_library().unwrap();
            s.release_library_lock();
        }
        let demo_photos = {
            let worker = a.clone();
            let loaded = std::thread::spawn(move || load_catalog(&worker)).join().unwrap().unwrap();
            assert!(!loaded.is_empty());
            assert!(matches!(LibraryLock::acquire(&a, "other"), Err(lcc_catalog::lock::LockError::InUse(_))), "it holds the lock");
            let n = loaded.len();
            let mut s = Session::new().with_fs();
            s.stage_catalog(loaded);
            assert_eq!(s.check_library(&a).unwrap(), a, "the staged catalog's lock is this session's");
            s.open_library(&a, false).unwrap();
            assert_eq!(s.catalog.len(), n);
            assert!(s.staged_catalog.is_none());
            assert!(matches!(LibraryLock::acquire(&a, "other"), Err(lcc_catalog::lock::LockError::InUse(_))), "the library keeps it");
            n
        };
        // (the session above is gone with its lock) a catalog staged for another folder is not used
        let mut s = Session::new().with_fs();
        s.stage_catalog(load_catalog(&a).unwrap());
        s.open_library(&b, false).unwrap();
        assert_eq!(s.catalog.len(), 0, "b's own (empty) catalog, not a's {demo_photos} photos");
        assert!(s.staged_catalog.is_none());
        drop(LibraryLock::acquire(&a, "other").unwrap());
        // a library in use is refused by the worker as by the open
        assert!(matches!(load_catalog(&b), Err(EngineError::LibraryInUse(_))));
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Issue #1941: the app's open of a library folder that doesn't exist yet (`--library` naming a new folder) runs
    /// [`prepare_library`] and [`load_catalog`] on a worker. Both took the lock before anything created the folder,
    /// so `catalog.lock` couldn't be made and the library opened unprotected behind the "Settings file problem"
    /// warning. The folder is now created first: a new empty library, locked, with nothing to tell the user. A
    /// folder that can't be created is an error naming it; a library another program holds is still refused.
    #[test]
    fn a_library_folder_not_made_yet_opens_locked_with_no_warning() {
        let dir = std::env::temp_dir().join(format!("lc-new-lib-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let lib = dir.join("not").join("made").join("yet");
        let worker = lib.clone();
        let loaded = std::thread::spawn(move || {
            prepare_library(&worker)?;
            load_catalog(&worker)
        })
        .join()
        .unwrap()
        .unwrap();
        assert!(loaded.is_empty());
        assert!(lib.is_dir(), "the folder and its parents are made");
        assert!(matches!(LibraryLock::acquire(&lib, "other"), Err(lcc_catalog::lock::LockError::InUse(_))), "it holds the lock");
        let mut s = Session::new().with_fs();
        s.stage_catalog(loaded);
        s.open_library(&lib, false).unwrap();
        assert!(s.take_library_warnings().is_empty(), "a new library is a normal first run");
        assert!(matches!(load_catalog(&lib), Err(EngineError::LibraryInUse(_))), "a second opener is still refused");
        drop(s);
        // a folder that can't be made (its parent is a file) says which and why
        std::fs::write(dir.join("a-file"), b"x").unwrap();
        let bad = dir.join("a-file").join("lib");
        let e = load_catalog(&bad).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(e.contains("can't create the library folder") && e.contains("a-file"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A host that ends the process without destructors releases the lock by hand: the owner note
    /// goes and another opener is let in, while the session keeps its library.
    #[test]
    fn release_library_lock_removes_the_owner_note() {
        let dir = std::env::temp_dir().join(format!("lc-release-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&dir, false).unwrap();
        s.close_library().unwrap();
        assert!(dir.join(lcc_catalog::lock::OWNER).exists(), "close_library keeps the lock");
        assert!(matches!(LibraryLock::acquire(&dir, "other"), Err(lcc_catalog::lock::LockError::InUse(_))));
        s.release_library_lock();
        assert!(!dir.join(lcc_catalog::lock::OWNER).exists());
        drop(LibraryLock::acquire(&dir, "other").unwrap());
        s.release_library_lock();
        assert!(s.library.is_some(), "the library stays open");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `check_library` refuses what `open_library` would, without touching the open library.
    #[test]
    fn check_library_refuses_locked_libraries_files_and_lightroom_catalogs() {
        let dir = std::env::temp_dir().join(format!("lc-check-lib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (a, b) = (dir.join("a"), dir.join("b"));
        std::fs::create_dir_all(&b).unwrap();
        let mut s = Session::new().with_fs();
        s.open_library(&b, false).unwrap();
        s.close_library().unwrap();
        s.open_library(&a, false).unwrap();
        assert_eq!(s.check_library(&a).unwrap(), a, "the open library keeps its lock");
        assert_eq!(s.check_library(&b).unwrap(), b);
        assert_eq!(s.check_library(dir.join("new")).unwrap(), dir.join("new"));
        assert!(!dir.join("new").exists(), "nothing created");
        let held = LibraryLock::acquire(&b, "other").unwrap();
        assert!(matches!(s.check_library(&b), Err(EngineError::LibraryInUse(_))));
        drop(held);
        assert!(s.check_library(&b).is_ok(), "the probe released its lock");
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        assert!(s.check_library(dir.join("notes.txt")).is_err());
        std::fs::write(dir.join("Cat.lrcat"), b"x").unwrap();
        assert!(matches!(s.check_library(dir.join("Cat.lrcat")), Err(EngineError::LightroomCatalog { .. })));
        assert!(s.library.as_ref().is_some_and(|l| l.dir == a));
        drop(s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod program_name_tests {
    use super::program_name_of;

    /// The packages run the app's executable as the CLI: a library it holds is "in use by" the CLI,
    /// so the user quits the right program.
    #[test]
    fn a_process_marked_as_the_cli_names_the_cli_in_its_lock() {
        assert_eq!(program_name_of(Some(lcc_brand::BINARY), true), lcc_brand::CLI_BINARY);
        assert_eq!(program_name_of(None, true), lcc_brand::CLI_BINARY);
        assert_eq!(program_name_of(Some(lcc_brand::BINARY), false), lcc_brand::DISPLAY_NAME, "the app is named by its display name");
        assert_eq!(program_name_of(Some("other"), false), "other");
    }
}
