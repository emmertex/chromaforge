//! The app-wide store: develop presets (with At Import / hidden marks), imported LUT profiles, local adjustment (mask
//! effect) presets, import develop defaults and the user's way of working ([`Habits`]: export presets, print
//! templates, metadata / filter / curve / label / keyword-set presets, slideshow settings, last export), shared by
//! every library on this computer (LR-PREF-SHARED, LR-PREF-HABITS).
//!
//! ```text
//! <settings folder>/Library Store/
//!   shared.json    (everything but the develop presets, plus the preset marks and the merge record)
//!   presets.json   (develop presets, folders, favourites, profile favourites and recents)
//!   Profiles/      (the LUT profiles' .cube files)
//! ```
//!
//! A host turns it on ([`Session::with_default_app_store`]: desktop app; CLI when it opens a library or runs with
//! `--shared-settings`); a bare [`Session`] keeps everything with its library (hermetic tests). A library can keep its
//! own (`store.useLibrary {keep: true}`, `storeWithLibrary` in its `prefs.json`).
//!
//! **Migration.** Each library is merged once: on open, and on request for any library folder
//! (`store.mergeLibraries`). Profile files are copied into `Profiles/`; presets, effects and named habits are added
//! (same one twice kept once, same name with other content as "name 2"); At Import / hidden marks join the store's
//! (they lived in each library's `presets.json` before); nothing in the library is written. A profile or preset id the
//! store already uses for something else gets a new id; the library's photos follow a profile's new id on open
//! ([`Merged::remap`]).
//!
//! While a library uses the store its own copies stay as read: `prefs.json` keeps those keys unchanged (older builds)
//! and `presets.json` is not written.
//!
//! **Never a crash.** A store file that doesn't parse is kept as `<name>.corrupt-<time>` and defaults are used, with a
//! warning naming the file; one that can't be read is never overwritten this session. Every write is atomic
//! ([`Store::write_atomic`]).

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use lcc_catalog::{FsStore, Store};
use lcc_develop::Preset;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::cmd::lut_profiles::LutProfile;
use crate::cmd::mask_effects::MaskEffect;
use crate::import::ImportDefaults;
use crate::library::{PresetsFile, PresetsSaved};
use crate::{EngineError, Result, Session};

/// The store's folder in the settings folder.
pub const DIR_NAME: &str = "Library Store";
/// Everything but the develop presets.
pub const SHARED: &str = "shared.json";
/// Develop presets (a library's `presets.json` format).
pub const PRESETS: &str = "presets.json";
/// The profile files.
pub const PROFILES_DIR: &str = "Profiles";
/// Largest library `presets.json` read by a merge (an 11 000-preset collection is ~40 MB).
const MAX_PRESETS_FILE: u64 = 512 << 20;
/// Largest library `prefs.json` read.
const MAX_PREFS_FILE: u64 = 64 << 20;
/// Largest profile file copied.
const MAX_PROFILE_FILE: u64 = 64 << 20;
/// Most backup folders read per library by `store.gatherPresets`.
const MAX_BACKUPS: usize = 200;
const SHARED_VERSION: u32 = 1;

/// The user's way of working beyond develop presets and profiles: same in every library. Also in a library's
/// `prefs.json` under the same keys (older builds, libraries keeping their own). What belongs to a library's photos
/// and disk (XMP writing, cache size, smart-preview folder, recent keywords, auto import, folder watching…) stays with
/// the library.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Habits {
    pub export_presets: Vec<crate::export::ExportPreset>,
    /// Parameters of the last export (Export with Previous).
    #[serde(alias = "last_export")]
    pub last_export: Option<Value>,
    /// Options of the last Photo Merge, per command.
    pub last_merge: BTreeMap<String, Value>,
    pub metadata_presets: Vec<crate::cmd::metadata::MetadataPreset>,
    pub filter_presets: Vec<crate::cmd::filters::FilterPreset>,
    pub curve_presets: Vec<crate::cmd::curves::CurvePreset>,
    pub label_sets: Vec<crate::cmd::manage::LabelSet>,
    pub keyword_sets: Vec<crate::cmd::keywords::KeywordSet>,
    pub keyword_set: Option<String>,
    /// The retired slideshow settings and the retired print dialog's templates and folders, kept as read
    /// ([`crate::slideshow_legacy`]; `Session::legacy_stored`).
    #[serde(flatten)]
    pub legacy: crate::slideshow_legacy::LegacyStored,
    pub hold_view: bool,
    /// The grid's sort (while the store is in use; a library keeping its own has it in view.json).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grid_sort: Option<lcc_catalog::Sort>,
    /// What Copy Settings, Sync and New Preset tick, New Preset's group, and the other dialogs' last answers
    /// (LR-PRE-CREATE).
    #[serde(skip_serializing_if = "DialogMemory::is_default", deserialize_with = "lenient_dialogs")]
    pub dialogs: DialogMemory,
}

/// The group a new preset goes in unless another is chosen.
pub const DEFAULT_PRESET_GROUP: &str = "User Presets";
/// Most dialogs remembered in [`DialogMemory::other`] (a hand-edited file can't grow it without end).
pub const MAX_REMEMBERED_DIALOGS: usize = 64;
/// Largest remembered answer of one dialog (bytes of JSON).
pub const MAX_REMEMBERED_BYTES: usize = 64 << 10;

/// What the dialogs with choices remember, across uses, restarts and libraries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct DialogMemory {
    /// Copy Settings (Paste Selected offers what was copied; tethering's Same as Previous).
    pub copy: lcc_develop::SettingsPick,
    /// Sync Settings.
    pub sync: lcc_develop::SettingsPick,
    /// New Preset's ticks (White Balance left out until it is ticked).
    pub new_preset: lcc_develop::SettingsPick,
    /// The group New Preset put the last preset in.
    pub preset_group: String,
    /// The other dialogs' last choices by dialog id (`dialog.remember`).
    pub other: BTreeMap<String, Value>,
}

impl Default for DialogMemory {
    fn default() -> Self {
        use lcc_develop::{SettingsGroup, SettingsPick};
        DialogMemory {
            copy: SettingsPick::of_groups(SettingsGroup::default_copy()),
            sync: SettingsPick::of_groups(SettingsGroup::default_copy()),
            new_preset: SettingsPick::of_groups(SettingsGroup::default_preset()),
            preset_group: DEFAULT_PRESET_GROUP.into(),
            other: BTreeMap::new(),
        }
    }
}

/// Remembered choices that can't be read (a hand-edited file) are the defaults, never a damaged store.
pub(crate) fn lenient_dialogs<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<DialogMemory, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value::<DialogMemory>(v)
        .map_err(|e| log::warn!("the remembered dialog choices can't be read ({e}); the defaults are used"))
        .unwrap_or_default()
        .sanitized())
}

impl DialogMemory {
    pub fn is_default(&self) -> bool {
        *self == DialogMemory::default()
    }

    /// Picks normalized, the map and its answers capped.
    pub(crate) fn sanitized(mut self) -> DialogMemory {
        self.copy = self.copy.normalized();
        self.sync = self.sync.normalized();
        self.new_preset = self.new_preset.normalized();
        if self.preset_group.trim().is_empty() {
            self.preset_group = DEFAULT_PRESET_GROUP.into();
        }
        self.other.retain(|k, v| k.len() <= 64 && serde_json::to_vec(v).is_ok_and(|b| b.len() <= MAX_REMEMBERED_BYTES));
        while self.other.len() > MAX_REMEMBERED_DIALOGS {
            let Some(k) = self.other.keys().next_back().cloned() else { break };
            self.other.remove(&k);
        }
        self
    }

    /// Take `other`'s choices where this has only the defaults (a library merged into the store).
    fn merge(&mut self, other: DialogMemory) {
        let d = DialogMemory::default();
        if self.copy == d.copy {
            self.copy = other.copy;
        }
        if self.sync == d.sync {
            self.sync = other.sync;
        }
        if self.new_preset == d.new_preset {
            self.new_preset = other.new_preset;
        }
        if self.preset_group == d.preset_group {
            self.preset_group = other.preset_group;
        }
        for (k, v) in other.other {
            if self.other.len() < MAX_REMEMBERED_DIALOGS {
                self.other.entry(k).or_insert(v);
            }
        }
    }
}

/// The `prefs.json` keys the store holds while a library uses it (kept there as read).
pub(crate) const SHARED_PREFS_KEYS: [&str; 22] = [
    "gridSort",
    "dialogs",
    "lutProfiles",
    "maskEffects",
    "maskToolEffects",
    "import",
    "exportPresets",
    "lastExport",
    "lastMerge",
    "metadataPresets",
    "filterPresets",
    "curvePresets",
    "labelSets",
    "keywordSets",
    "keywordSet",
    "slideshow",
    "slideLayout",
    "slideOverlays",
    "slideTitles",
    "printTemplates",
    "printTemplateFolders",
    "holdView",
];

/// Presets marked At Import, and those hidden from the panel and pickers.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PresetMarks {
    pub at_import: Vec<String>,
    pub hidden: Vec<String>,
    /// Built-in presets renamed (id → name) and moved to another group (id → group).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub names: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub groups: BTreeMap<String, String>,
}

impl PresetMarks {
    /// The session's marks.
    pub(crate) fn of(s: &Session) -> PresetMarks {
        PresetMarks {
            at_import: s.preset_at_import.clone(),
            hidden: s.preset_hidden.clone(),
            names: s.preset_builtin_names.clone(),
            groups: s.preset_builtin_groups.clone(),
        }
    }
}

/// A library merged into the store.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Merged {
    /// The library folder, as it was named.
    pub library: String,
    /// When (the session clock).
    pub at: String,
    /// What it added.
    pub presets: usize,
    pub profiles: usize,
    pub effects: usize,
    /// Profile ids of the library the store gave a new id: its photos move to it when it opens.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub remap: BTreeMap<String, String>,
    /// The remap was applied to the library's photos.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub remapped: bool,
    /// An older install's camera profiles installed (`None`: not taken, or merged by a build that didn't take them:
    /// the next import takes them, once).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub camera_profiles: Option<usize>,
}

/// `shared.json`.
#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SharedFile {
    version: u32,
    lut_profiles: Vec<LutProfile>,
    mask_effects: Vec<MaskEffect>,
    mask_tool_effects: BTreeMap<String, String>,
    /// Develop defaults for imports (auto import stays with each library).
    import: ImportDefaults,
    preset_marks: PresetMarks,
    #[serde(flatten)]
    habits: Habits,
    merged: Vec<Merged>,
    /// Library folders whose named presets `store.gatherPresets` took already.
    gathered: Vec<String>,
    /// Preparing photos in the background ([`crate::prep`]): the app-wide settings.
    prep: crate::prep::PrepSettings,
}

/// The store-held parts of a library's `prefs.json` (read only).
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct LibraryPrefs {
    pub lut_profiles: Vec<LutProfile>,
    pub mask_effects: Vec<MaskEffect>,
    pub mask_tool_effects: BTreeMap<String, String>,
    pub import: ImportDefaults,
    #[serde(flatten)]
    pub habits: Habits,
    pub store_with_library: bool,
}

/// Everything the store holds, as plain data (a library's, the session's or the store's).
#[derive(Default)]
pub(crate) struct Content {
    pub lut_profiles: Vec<LutProfile>,
    pub mask_effects: Vec<MaskEffect>,
    pub mask_tool_effects: BTreeMap<String, String>,
    pub import: ImportDefaults,
    pub habits: Habits,
    pub marks: PresetMarks,
    /// User presets.
    pub presets: Vec<Preset>,
    pub folders: Vec<String>,
    /// Built-in presets marked favourite.
    pub favorites: Vec<String>,
    pub profile_favorites: Vec<String>,
    pub profile_recent: Vec<String>,
    /// The Profile Manager's lists (hidden profiles, renames and regroupings, each camera body's profile): written to
    /// presets.json with the other profile lists, so read back with them.
    pub profile_hidden: Vec<String>,
    pub profile_edits: crate::profile_edits::ProfileEdits,
    pub body_profiles: BTreeMap<String, String>,
}

impl Content {
    fn from_files(prefs: LibraryPrefs, presets: Option<PresetsFile>) -> Content {
        let p = presets.unwrap_or_default();
        Content {
            lut_profiles: prefs.lut_profiles,
            mask_effects: prefs.mask_effects,
            mask_tool_effects: prefs.mask_tool_effects,
            import: prefs.import,
            habits: prefs.habits,
            marks: PresetMarks { at_import: p.at_import, hidden: p.hidden, names: p.builtin_names, groups: p.builtin_groups },
            presets: p.user.into_iter().filter(|q| !q.builtin).collect(),
            folders: p.folders,
            favorites: p.favorites,
            profile_favorites: p.profile_favorites,
            profile_recent: p.profile_recent,
            profile_hidden: p.profile_hidden,
            profile_edits: p.profile_edits,
            body_profiles: p.body_profiles,
        }
    }
}

/// What one merge added.
#[derive(Default, Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeReport {
    pub library: String,
    pub presets: usize,
    pub profiles: usize,
    pub effects: usize,
    /// Camera profiles (`.dcp`) installed (an older install's).
    #[serde(skip_serializing_if = "is_zero")]
    pub camera_profiles: usize,
    /// The file names of camera profiles that were there already.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub camera_already: Vec<String>,
    /// Camera bodies that start with one of those camera profiles now.
    #[serde(skip_serializing_if = "is_zero")]
    pub camera_bodies: usize,
    /// Retired print dialog templates and folders that were new but not added: the shared list is at its limit
    /// ([`MAX_LEGACY_PRINT_ENTRIES`]). The library keeps its own in its file (also said in `problems`).
    #[serde(skip_serializing_if = "is_zero")]
    pub print_entries_left_out: usize,
    /// The retired slideshow sections (file keys: `slideshow`, `slideLayout`, `slideOverlays`, `slideTitles`) the
    /// library holds that differ from the ones the store kept from an earlier library: they stay in the library's
    /// file, and the Slideshow brings them over from there ([`Session::legacy_slideshow_sources`]). Not a problem.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub slideshow_kept_apart: Vec<String>,
    /// Problems (a profile file that couldn't be read…); nothing is lost: the library keeps its copy.
    pub problems: Vec<String>,
    /// Merged before: nothing done.
    pub skipped: bool,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// The store on disk.
pub struct AppStore {
    /// Its folder.
    pub dir: PathBuf,
    files: Box<dyn Store>,
    /// `shared.json` as last written or read (written again only when it changes).
    shared_written: Vec<u8>,
    /// What `presets.json` was last written from.
    presets_saved: PresetsSaved,
    pub merged: Vec<Merged>,
    gathered: Vec<String>,
    /// Files that couldn't be read: never overwritten this session.
    blocked: Vec<&'static str>,
    /// Problems to show once.
    warnings: Vec<String>,
    warnings_reported: usize,
}

impl AppStore {
    /// The store in `dir` (created when missing).
    pub fn open(dir: &Path) -> std::io::Result<AppStore> {
        Ok(AppStore {
            dir: dir.to_path_buf(),
            files: Box::new(FsStore::open(dir)?),
            shared_written: Vec::new(),
            presets_saved: PresetsSaved::default(),
            merged: Vec::new(),
            gathered: Vec::new(),
            blocked: Vec::new(),
            warnings: Vec::new(),
            warnings_reported: 0,
        })
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.dir.join(PROFILES_DIR)
    }

    /// `library` (a folder) was merged already.
    pub fn has_merged(&self, library: &Path) -> bool {
        self.merged.iter().any(|m| same_path(Path::new(&m.library), library))
    }

    /// Older install `store` was merged already, its camera profiles too.
    fn has_merged_cameras(&self, store: &Path) -> bool {
        self.merged.iter().any(|m| m.camera_profiles.is_some() && same_path(Path::new(&m.library), store))
    }

    /// A store file, parsed; `None` when missing or unusable. One that doesn't parse whole is kept as
    /// `<name>.corrupt-<time>` and read again part by part with `by_parts` (what can't be taken is left out and named
    /// in the warning); one that can't be read is never written this session.
    fn read<T>(&mut self, name: &'static str, by_parts: impl FnOnce(Value, &mut Vec<String>) -> T) -> Option<T>
    where
        T: DeserializeOwned,
    {
        let bytes = match self.files.read(name) {
            Ok(b) => b?,
            Err(e) => {
                log::error!("store: {name}: {e}");
                self.blocked.push(name);
                self.warnings.push(format!(
                    "The shared {name} in {} couldn't be read ({e}); it isn't overwritten this session. Check the file's permissions and restart.",
                    self.dir.display()
                ));
                return None;
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(v) => Some(v),
            Err(err) => {
                let keep = format!("{name}.corrupt-{}", unix_secs());
                // (valid JSON that doesn't fit: the parts that do are used; not JSON at all: the defaults)
                let mut problems = Vec::new();
                let partial = serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object).map(|v| by_parts(v, &mut problems));
                match self.files.write_atomic(&keep, &bytes) {
                    Ok(()) if partial.is_some() => {
                        self.warnings.push(format!(
                            "The shared {name} in {} is damaged ({err}). It was kept as {keep}; the parts that could be read are used ({}).",
                            self.dir.display(),
                            if problems.is_empty() { "nothing was left out".to_string() } else { problems.join("; ") }
                        ));
                        return partial;
                    }
                    Ok(()) => self.warnings.push(format!(
                        "The shared {name} in {} is damaged ({err}). It was kept as {keep} and the defaults are used.",
                        self.dir.display()
                    )),
                    Err(w) => {
                        self.blocked.push(name);
                        self.warnings.push(format!(
                            "The shared {name} in {} is damaged ({err}) and couldn't be set aside ({w}); it isn't overwritten. Move it away and restart.",
                            self.dir.display()
                        ));
                    }
                }
                None
            }
        }
    }

    fn write(&mut self, name: &'static str, bytes: &[u8]) -> Result<()> {
        if self.blocked.contains(&name) {
            return Err(EngineError::Other(format!(
                "the shared {name} in {} couldn't be used when the app started (damaged, unreadable or from a newer version), so it isn't overwritten",
                self.dir.display()
            )));
        }
        self.files.write_atomic(name, bytes).map_err(|e| EngineError::Other(format!("shared {name} in {}: {e}", self.dir.display())))
    }

    /// Warnings not handed out yet.
    pub fn take_warnings(&mut self) -> Vec<String> {
        let new = self.warnings.get(self.warnings_reported..).map(<[String]>::to_vec).unwrap_or_default();
        self.warnings_reported = self.warnings.len();
        new
    }
}

/// Folders that may hold backups of the library in `dir` (each backup its own folder): `Backups/` and `backups/` in
/// it, and the backup folder its catalog settings name (maybe another drive, maybe keeping each library's backups
/// under the library's name).
fn backup_roots(dir: &Path) -> Vec<PathBuf> {
    #[allow(unused_mut)]
    let mut roots: Vec<PathBuf> = lcc_catalog::library_files::backup_root_names().map(|name| dir.join(name)).collect();
    // (the catalog's backup settings exist natively only; the web build has no folders to read)
    #[cfg(not(target_arch = "wasm32"))]
    {
        let custom = lcc_catalog::library::CatalogSettings::load(dir).backup_root(dir);
        if let Some(name) = dir.file_name() {
            roots.push(custom.join(name));
        }
        roots.push(custom);
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for r in roots {
        if !out.iter().any(|o| same_path(o, &r)) {
            out.push(r);
        }
    }
    out
}

fn unix_secs() -> u64 {
    web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// `settings` with its camera profile id moved through `remap` (old id to new id, [`Session::library_profile_remap_since`]): `None`
/// when it names none of the ids the store renamed. The one place that moves a profile id, for the photos of a library and for
/// a record put back from an older copy.
pub(crate) fn moved_profile(settings: &lcc_develop::DevelopSettings, remap: &BTreeMap<String, String>) -> Option<lcc_develop::DevelopSettings> {
    let to = remap.get(&settings.profile.id)?;
    let mut d = settings.clone();
    d.profile.id = to.clone();
    Some(d)
}

/// `a` and `b` name the same folder.
pub fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => {
            let norm = |p: &Path| {
                let s = p.to_string_lossy().replace('\\', "/").trim_end_matches('/').to_string();
                if cfg!(windows) { s.to_lowercase() } else { s }
            };
            norm(a) == norm(b)
        }
    }
}

/// A file of at most `max` bytes (`None` when missing).
fn read_capped(path: &Path, max: u64) -> std::result::Result<Option<Vec<u8>>, String> {
    use lcc_readcap::ReadError;
    // (an old install's files are read as they are: a link in their place is not one of them)
    match lcc_readcap::read_no_follow(path, max) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(ReadError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn parse_capped<T: DeserializeOwned + Default>(path: &Path, max: u64) -> std::result::Result<Option<T>, String> {
    match read_capped(path, max)? {
        Some(b) => serde_json::from_slice(&b).map(Some).map_err(|e| format!("{}: {e}", path.display())),
        None => Ok(None),
    }
}

/// A library folder's store-held content (read only).
pub(crate) fn read_library(dir: &Path) -> std::result::Result<Content, String> {
    let prefs: LibraryPrefs = parse_capped(&dir.join("prefs.json"), MAX_PREFS_FILE)?.unwrap_or_default();
    let presets: Option<PresetsFile> = parse_capped(&dir.join("presets.json"), MAX_PRESETS_FILE)?;
    Ok(Content::from_files(prefs, presets))
}

/// Whether `dir` holds an app store: an older install's `Library Store`, with its develop presets or
/// its shared file.
pub fn is_store_folder(dir: &Path) -> bool {
    dir.join(PRESETS).is_file() || dir.join(SHARED).is_file()
}

/// The stores of this computer's older installs, under the app's earlier names: each earlier settings
/// folder's `Library Store` that holds one (`[legacy] settings_dirs` in `brand.toml`).
pub fn older_install_stores() -> Vec<PathBuf> {
    stores_in(lcc_brand::legacy_settings_dirs())
}

/// The `Library Store` folders of `settings_dirs` that hold a store.
pub(crate) fn stores_in(settings_dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    settings_dirs.into_iter().map(|d| d.join(DIR_NAME)).filter(|d| is_store_folder(d)).collect()
}

/// `v` as a `T`, the parts that read: a key `T` can't take is left out and named in `problems`, so one
/// list another build wrote differently costs only itself.
fn lenient<T: DeserializeOwned + Default>(v: &Value, what: &str, problems: &mut Vec<String>) -> T {
    if let Ok(t) = serde_json::from_value::<T>(v.clone()) {
        return t;
    }
    let Some(o) = v.as_object() else {
        if !v.is_null() {
            problems.push(format!("{what}: not an object; left out"));
        }
        return T::default();
    };
    let mut kept = serde_json::Map::new();
    for (k, x) in o {
        let one: serde_json::Map<String, Value> = std::iter::once((k.clone(), x.clone())).collect();
        if serde_json::from_value::<T>(Value::Object(one)).is_ok() {
            kept.insert(k.clone(), x.clone());
        } else {
            problems.push(format!("{what}: {k} couldn't be read; left out"));
        }
    }
    serde_json::from_value(Value::Object(kept)).unwrap_or_default()
}

/// A JSON file of at most `max` bytes (`Null` when missing); one that can't be read or parsed is named
/// in `problems`.
fn json_file(path: &Path, max: u64, problems: &mut Vec<String>) -> Value {
    match read_capped(path, max) {
        Ok(Some(b)) => serde_json::from_slice(&b).unwrap_or_else(|e| {
            problems.push(format!("{}: {e}", path.display()));
            Value::Null
        }),
        Ok(None) => Value::Null,
        Err(e) => {
            problems.push(e);
            Value::Null
        }
    }
}

/// A `presets.json` as far as it reads: a key it can't take, or a preset that doesn't read, is left out and named in
/// `problems`, so one entry another build wrote differently costs only itself.
fn presets_file_lenient(v: Value, problems: &mut Vec<String>) -> PresetsFile {
    let Value::Object(mut o) = v else {
        problems.push(format!("{PRESETS}: not an object; left out"));
        return PresetsFile::default();
    };
    let user = o.remove("user");
    let mut file: PresetsFile = lenient(&Value::Object(o), PRESETS, problems);
    let items = match user {
        Some(Value::Array(a)) => a,
        Some(Value::Null) | None => Vec::new(),
        Some(_) => {
            problems.push(format!("{PRESETS}: user is not a list; left out"));
            Vec::new()
        }
    };
    let mut unread: Vec<String> = Vec::new();
    let mut unread_count = 0usize;
    for item in items {
        match Preset::deserialize(&item) {
            Ok(p) => file.user.push(p),
            Err(_) => {
                unread_count += 1;
                if unread.len() < 5 {
                    let text = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("?").to_string();
                    unread.push(format!("{:?} ({})", text("name"), text("id")));
                }
            }
        }
    }
    if unread_count > 0 {
        problems.push(format!("{PRESETS}: {unread_count} preset(s) couldn't be read; left out: {}", unread.join(", ")));
    }
    file
}

/// The Presets Manager's choices as an older install's store keeps them (`presetState` in its
/// `shared.json`).
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct OlderPresetState {
    hidden: Vec<String>,
    names: BTreeMap<String, String>,
    groups: BTreeMap<String, String>,
    for_import: Vec<String>,
}

/// An older install's store folder `dir`, read only: develop presets with favourites and At Import / hidden marks,
/// local adjustment presets, LUT profiles, import defaults and habits. What can't be read is left out and named in
/// `problems` (a preset that doesn't read costs only itself).
pub(crate) fn read_store_folder(dir: &Path, problems: &mut Vec<String>) -> Content {
    let shared = json_file(&dir.join(SHARED), MAX_PREFS_FILE, problems);
    let prefs: LibraryPrefs = lenient(&shared, SHARED, problems);
    let mut presets = match json_file(&dir.join(PRESETS), MAX_PRESETS_FILE, problems) {
        Value::Null => PresetsFile::default(),
        v => presets_file_lenient(v, problems),
    };
    // the marks: in `presetMarks` (this app's store), or in `presetState` (an older install's Presets Manager)
    let marks: PresetMarks = shared.get("presetMarks").map(|v| lenient(v, "presetMarks", problems)).unwrap_or_default();
    let state: OlderPresetState = shared.get("presetState").map(|v| lenient(v, "presetState", problems)).unwrap_or_default();
    for id in marks.at_import.into_iter().chain(state.for_import) {
        if !presets.at_import.contains(&id) {
            presets.at_import.push(id);
        }
    }
    for id in marks.hidden.into_iter().chain(state.hidden) {
        if !presets.hidden.contains(&id) {
            presets.hidden.push(id);
        }
    }
    for (id, n) in marks.names.into_iter().chain(state.names) {
        presets.builtin_names.entry(id).or_insert(n);
    }
    for (id, g) in marks.groups.into_iter().chain(state.groups) {
        presets.builtin_groups.entry(id).or_insert(g);
    }
    Content::from_files(prefs, Some(presets))
}

/// A free id: `base`, else `base-2`, `base-3`…
pub(crate) fn free_id(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut id = base.to_string();
    let mut n = 2u32;
    while taken(&id) && n < 100_000 {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

/// A name not taken: `base`, else "base 2", "base 3"…
fn free_name(base: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut name = base.to_string();
    let mut n = 2u32;
    while taken(&name) && n < 10_000 {
        name = format!("{base} {n}");
        n += 1;
    }
    name
}

/// What one merge of a list by name did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct NamedMerge {
    /// Items added (a clash under a new name counts).
    added: usize,
    /// Items that were new but not added: the list was at its limit, or the item could not be turned to or from JSON.
    left_out: usize,
}

/// A name without the " 2", " 3"… a clash got: "Wedding 2" is "Wedding" (the same preset again is still a duplicate).
fn base_name(n: &str) -> &str {
    match n.rsplit_once(' ') {
        Some((b, d)) if !b.is_empty() && !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()) => b,
        _ => n,
    }
}

/// What a list of named items holds, for the merge by name ([`merge_named`]): looked up in constant time, so a merge
/// costs the size of what is merged, not of both lists multiplied.
///
/// An item is *named* when it is a JSON object with a string `name`, else *nameless*. The rules, all pinned by tests:
/// - a named item is a duplicate of one held when their names have the same [`base_name`] (compared as written: the
///   case matters here) and the rest of the object (every key but `name`, compared as JSON) is equal: it is skipped;
/// - else, when a held item's name equals its name ignoring ASCII case, it is added as "name 2", "name 3"… (the first
///   not taken, ignoring ASCII case; up to 10 000 tries, then as it is);
/// - a nameless item is a duplicate of an equal one and never renamed.
#[derive(Default)]
struct NameIndex {
    /// (base name, the rest of the object as JSON text) of the named items.
    named: HashSet<(String, String)>,
    /// The names, ASCII-lowercased.
    names: HashSet<String>,
    /// The nameless items as JSON text.
    nameless: HashSet<String>,
}

impl NameIndex {
    /// An item's name, when it has one.
    fn name_of(v: &Value) -> Option<&str> {
        v.get("name").and_then(Value::as_str)
    }

    /// The rest of a named item: the object without its `name`, as JSON text (`serde_json` writes the keys in order, so
    /// the same object is the same text whatever order a file listed them in).
    fn rest_of(v: &Value) -> String {
        match v {
            Value::Object(o) => {
                let mut o = o.clone();
                o.remove("name");
                Value::Object(o).to_string()
            }
            other => other.to_string(),
        }
    }

    fn insert(&mut self, v: &Value) {
        match Self::name_of(v) {
            Some(n) => {
                self.names.insert(n.to_ascii_lowercase());
                self.named.insert((base_name(n).to_string(), Self::rest_of(v)));
            }
            None => {
                self.nameless.insert(v.to_string());
            }
        }
    }

    /// `v` as it would be added (renamed when its name is taken), or `None` when it is a duplicate.
    fn admit(&self, v: &Value) -> Option<Value> {
        let Some(name) = Self::name_of(v) else {
            return (!self.nameless.contains(&v.to_string())).then(|| v.clone());
        };
        if self.named.contains(&(base_name(name).to_string(), Self::rest_of(v))) {
            return None;
        }
        let mut v = v.clone();
        if self.names.contains(&name.to_ascii_lowercase()) {
            let fresh = free_name(name, |c| self.names.contains(&c.to_ascii_lowercase()));
            if let Some(o) = v.as_object_mut() {
                o.insert("name".into(), Value::String(fresh));
            }
        }
        Some(v)
    }
}

/// Add `theirs` to `mine` by `name` ([`NameIndex`]): the same item twice is kept once; the same name with other content
/// is kept as "name 2" (nothing lost). Items compared as JSON, so no type needs `PartialEq`. In `theirs`' order, after
/// `mine`'s. `mine` is never cut: at `max` items nothing more is added, and the new ones are counted in `left_out`.
fn merge_named_capped<T: Serialize + DeserializeOwned>(mine: &mut Vec<T>, theirs: Vec<T>, max: usize) -> NamedMerge {
    let mut index = NameIndex::default();
    for t in mine.iter() {
        if let Ok(v) = serde_json::to_value(t) {
            index.insert(&v);
        }
    }
    let mut out = NamedMerge::default();
    for t in theirs {
        let Ok(v) = serde_json::to_value(&t) else {
            out.left_out += 1;
            continue;
        };
        let Some(v) = index.admit(&v) else { continue };
        if mine.len() >= max {
            out.left_out += 1;
            continue;
        }
        // (a clash's new name has to fit the type too: a value its own checks refuse is counted, not lost silently)
        let Ok(t) = serde_json::from_value::<T>(v.clone()) else {
            out.left_out += 1;
            continue;
        };
        index.insert(&v);
        mine.push(t);
        out.added += 1;
    }
    out
}

/// [`merge_named_capped`] with no limit on the list → how many were added.
fn merge_named<T: Serialize + DeserializeOwned>(mine: &mut Vec<T>, theirs: Vec<T>) -> usize {
    merge_named_capped(mine, theirs, usize::MAX).added
}

/// Most entries kept in the retired print dialog's list of templates (and, apart, of folders) in the shared store. A
/// merge adds nothing past it and says how many it left out ([`MergeReport::print_entries_left_out`]); a list already
/// longer is never cut.
pub const MAX_LEGACY_PRINT_ENTRIES: usize = 2000;

/// The retired print dialog's templates (a JSON list kept as read): `theirs` added to `mine` by name like the other
/// presets ([`merge_named_capped`]; the rules are [`NameIndex`]'s), each one kept as it was but for a clash's new
/// name, in `theirs`' order after `mine`'s, up to [`MAX_LEGACY_PRINT_ENTRIES`] in all. A value that isn't a list is
/// nobody's template and is left out. → how many were added, and how many new ones the limit left out.
fn merge_legacy_templates(mine: &mut Option<Value>, theirs: Option<Value>) -> NamedMerge {
    let Some(Value::Array(theirs)) = theirs else { return NamedMerge::default() };
    let mut list = match mine.take() {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    let out = merge_named_capped(&mut list, theirs, MAX_LEGACY_PRINT_ENTRIES);
    *mine = (!list.is_empty()).then_some(Value::Array(list));
    out
}

/// The retired print dialog's template folders (a JSON list of names kept as read): the ones of `theirs` that `mine`
/// lacks (names compared ignoring case; anything else, as JSON) added after it, up to [`MAX_LEGACY_PRINT_ENTRIES`]
/// → how many the limit left out.
fn merge_legacy_folders(mine: &mut Option<Value>, theirs: Option<Value>) -> usize {
    let Some(Value::Array(theirs)) = theirs else { return 0 };
    let mut list = match mine.take() {
        Some(Value::Array(a)) => a,
        _ => Vec::new(),
    };
    let key = |v: &Value| match v.as_str() {
        Some(s) => format!("s{}", s.to_lowercase()),
        None => format!("v{v}"),
    };
    let mut have: HashSet<String> = list.iter().map(key).collect();
    let mut left_out = 0;
    for v in theirs {
        if have.contains(&key(&v)) {
            continue;
        }
        if list.len() >= MAX_LEGACY_PRINT_ENTRIES {
            left_out += 1;
            continue;
        }
        have.insert(key(&v));
        list.push(v);
    }
    *mine = (!list.is_empty()).then_some(Value::Array(list));
    left_out
}

/// The said-once text of print dialog entries the limit left out (what a merge's `problems` and `store.gatherPresets` carry).
fn print_left_out_text(n: usize) -> String {
    format!(
        "{n} template(s) or folder(s) of the old Print dialog were not added to the shared ones: it holds {MAX_LEGACY_PRINT_ENTRIES} already; the library keeps its own"
    )
}

/// What merging one library's habits into the store's did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct HabitsMerge {
    /// Presets added (the retired print dialog's templates among them, its folders not).
    presets: usize,
    /// Retired print dialog templates and folders the limit left out.
    print_left_out: usize,
    /// The retired slideshow sections ([`crate::slideshow_legacy::LegacyStored`]'s file keys) the library holds that
    /// differ from the store's, which keeps its own: they stay in the library's file, and
    /// [`Session::legacy_slideshow_sources`] offers them.
    slideshow_kept_apart: Vec<&'static str>,
}

impl Habits {
    /// Add `other`'s named presets ([`merge_named`]), the retired print dialog's templates among them → how many were
    /// added, and how many print dialog entries the limit left out.
    fn merge_named_presets(&mut self, other: Habits) -> (usize, usize) {
        let mut n = merge_named(&mut self.export_presets, other.export_presets);
        let templates = merge_legacy_templates(&mut self.legacy.print_templates, other.legacy.print_templates);
        n += templates.added;
        let folders_left_out = merge_legacy_folders(&mut self.legacy.print_template_folders, other.legacy.print_template_folders);
        n += merge_named(&mut self.metadata_presets, other.metadata_presets);
        n += merge_named(&mut self.filter_presets, other.filter_presets);
        n += merge_named(&mut self.curve_presets, other.curve_presets);
        n += merge_named(&mut self.label_sets, other.label_sets);
        n += merge_named(&mut self.keyword_sets, other.keyword_sets);
        (n, templates.left_out + folders_left_out)
    }

    /// Add what a library's `other` has: named presets by name; a single setting (last export, slideshow's…) only where
    /// this has none of its own. A retired slideshow section the store has and the library has differently stays
    /// the store's (and is named in the result: the library keeps its own in its file).
    fn merge(&mut self, other: Habits) -> HabitsMerge {
        if self.last_export.is_none() {
            self.last_export = other.last_export.clone();
        }
        for (k, v) in &other.last_merge {
            self.last_merge.entry(k.clone()).or_insert_with(|| v.clone());
        }
        // the retired slideshow settings: a library's only where the store has none (the print dialog's templates are
        // named presets: merged by name in `merge_named_presets`)
        let mut kept_apart = Vec::new();
        for (key, mine, theirs) in [
            ("slideshow", &mut self.legacy.playback, &other.legacy.playback),
            ("slideLayout", &mut self.legacy.layout, &other.legacy.layout),
            ("slideOverlays", &mut self.legacy.overlays, &other.legacy.overlays),
            ("slideTitles", &mut self.legacy.titles, &other.legacy.titles),
        ] {
            if mine.is_none() {
                mine.clone_from(theirs);
            } else if theirs.as_ref().is_some_and(|t| mine.as_ref() != Some(t)) {
                kept_apart.push(key);
            }
        }
        self.hold_view |= other.hold_view;
        if self.grid_sort.is_none() {
            self.grid_sort = other.grid_sort;
        }
        self.dialogs.merge(other.dialogs.clone());
        let keyword_set = other.keyword_set.clone();
        let (presets, print_left_out) = self.merge_named_presets(other);
        if self.keyword_set.is_none() {
            self.keyword_set = keyword_set.filter(|k| self.keyword_sets.iter().any(|s| &s.name == k));
        }
        HabitsMerge { presets, print_left_out, slideshow_kept_apart: kept_apart }
    }
}

/// Compare settings of different types as JSON.
mod erased {
    pub trait Json {
        fn json(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Json for T {
        fn json(&self) -> serde_json::Value {
            serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
        }
    }
}

/// Merge library content `theirs` into `mine`. `their_profiles` is the library's `Profiles/` folder
/// (its LUT files), `profiles_dir` the store's (copies go there; `None`: the lists only). → report
/// and the library's profile id remap.
pub(crate) fn merge_content(
    mine: &mut Content,
    theirs: Content,
    their_profiles: Option<&Path>,
    profiles_dir: Option<&Path>,
) -> (MergeReport, BTreeMap<String, String>) {
    let mut report = MergeReport::default();
    let mut remap: BTreeMap<String, String> = BTreeMap::new();
    if let Some(d) = profiles_dir
        && let Err(e) = std::fs::create_dir_all(d)
    {
        report.problems.push(format!("{}: {e}", d.display()));
    }
    // LUT profiles: the same file once; an id taken by another file gets a new id
    for mut l in theirs.lut_profiles {
        let src = their_profiles.and_then(|d| Path::new(&l.file).file_name().map(|n| d.join(n)));
        let bytes = match src.as_deref().map(|f| read_capped(f, MAX_PROFILE_FILE)) {
            Some(Ok(Some(b))) => Some(b),
            Some(Ok(None)) | None => {
                report.problems.push(format!("{}: the profile file is missing; kept as listed", l.file));
                None
            }
            Some(Err(e)) => {
                report.problems.push(e);
                None
            }
        };
        let same_file = |p: &LutProfile| {
            let mine_file = profiles_dir.and_then(|d| Path::new(&p.file).file_name().map(|n| d.join(n)));
            match (&bytes, mine_file) {
                (Some(b), Some(f)) => std::fs::read(f).is_ok_and(|have| have == *b),
                _ => p.file == l.file,
            }
        };
        if let Some(p) = mine.lut_profiles.iter().find(|p| p.name == l.name && p.group == l.group && same_file(p)) {
            if p.id != l.id {
                remap.insert(l.id.clone(), p.id.clone());
            }
            continue;
        }
        let id = free_id(&l.id, |id| mine.lut_profiles.iter().any(|p| p.id == id));
        if id != l.id {
            remap.insert(l.id.clone(), id.clone());
        }
        if let (Some(b), Some(d)) = (&bytes, profiles_dir) {
            let stem = crate::presets::slug(id.trim_start_matches("lut:"));
            let stem = if stem.is_empty() { "profile".to_string() } else { stem };
            // (the probe checks the file name that is written: "stem 2" is the file "stem-2.cube")
            let file_of = |name: &str| d.join(format!("{name}.cube").replace(' ', "-"));
            let name = free_name(&stem, |c| file_of(c).exists());
            let to = file_of(&name);
            match lcc_catalog::safe_file::write_atomic(&to, b) {
                Ok(()) => l.file = to.to_string_lossy().to_string(),
                Err(e) => report.problems.push(format!("{}: {e}; the library's copy is used", to.display())),
            }
        }
        l.id = id;
        mine.lut_profiles.push(l);
        report.profiles += 1;
    }
    // local adjustment presets: by name and folder; other content with the same name as "name 2"
    for mut fx in theirs.mask_effects {
        let same = |a: &MaskEffect, b: &MaskEffect| erased::Json::json(a) == erased::Json::json(b);
        if mine.mask_effects.iter().any(|m| same(m, &fx)) {
            continue;
        }
        if mine.mask_effects.iter().any(|m| m.name == fx.name && m.group == fx.group) {
            let group = fx.group.clone();
            fx.name = free_name(&fx.name, |c| mine.mask_effects.iter().any(|m| m.name == c && m.group == group));
        }
        mine.mask_effects.push(fx);
        report.effects += 1;
    }
    for (k, v) in theirs.mask_tool_effects {
        mine.mask_tool_effects.entry(k).or_insert(v);
    }
    // import develop defaults: the library's when the store has none yet (auto import stays)
    let plain = |d: &ImportDefaults| ImportDefaults {
        auto_folder: None,
        auto_copy: false,
        auto_album: None,
        auto_paused: false,
        auto_options: Default::default(),
        ..d.clone()
    };
    if plain(&mine.import) == ImportDefaults::default() {
        mine.import = plain(&theirs.import);
    }
    let habits = mine.habits.merge(theirs.habits);
    report.presets += habits.presets;
    report.print_entries_left_out += habits.print_left_out;
    if habits.print_left_out > 0 {
        report.problems.push(print_left_out_text(habits.print_left_out));
    }
    report.slideshow_kept_apart = habits.slideshow_kept_apart.iter().map(|k| k.to_string()).collect();
    // develop presets: the same (name, group, settings) once; a taken id gets a new one
    let mut preset_remap: BTreeMap<String, String> = BTreeMap::new();
    let builtin: HashSet<String> = crate::presets::builtin().into_iter().map(|p| p.id).collect();
    for mut p in theirs.presets {
        if let Some(q) = mine.presets.iter().find(|q| q.name == p.name && q.group == p.group && q.settings == p.settings) {
            if q.id != p.id {
                preset_remap.insert(p.id.clone(), q.id.clone());
            }
            continue;
        }
        let taken = |id: &str| builtin.contains(id) || mine.presets.iter().any(|q| q.id == id);
        if p.id.trim().is_empty() || taken(&p.id) {
            let base = format!("user.{}", crate::presets::slug(&format!("{}-{}", p.group, p.name)));
            let id = free_id(&base, taken);
            preset_remap.insert(p.id.clone(), id.clone());
            p.id = id;
        }
        mine.presets.push(p);
        report.presets += 1;
    }
    for f in theirs.folders {
        if !mine.folders.contains(&f) {
            mine.folders.push(f);
        }
    }
    let union = |mine: &mut Vec<String>, theirs: Vec<String>, map: &BTreeMap<String, String>| {
        for id in theirs.into_iter().map(|id| map.get(&id).cloned().unwrap_or(id)) {
            if !mine.contains(&id) {
                mine.push(id);
            }
        }
    };
    union(&mut mine.favorites, theirs.favorites, &preset_remap);
    union(&mut mine.marks.at_import, theirs.marks.at_import, &preset_remap);
    union(&mut mine.marks.hidden, theirs.marks.hidden, &preset_remap);
    for (id, n) in theirs.marks.names {
        mine.marks.names.entry(id).or_insert(n);
    }
    for (id, g) in theirs.marks.groups {
        mine.marks.groups.entry(id).or_insert(g);
    }
    union(&mut mine.profile_favorites, theirs.profile_favorites, &remap);
    let mut recent = std::mem::take(&mut mine.profile_recent);
    union(&mut recent, theirs.profile_recent, &remap);
    recent.truncate(crate::presets::RECENT_PROFILES);
    mine.profile_recent = recent;
    // the Profile Manager's lists: hidden profiles and each body's profile join (the store's own entry wins a clash);
    // renames, regroupings, order and removed looks join the same way
    union(&mut mine.profile_hidden, theirs.profile_hidden, &remap);
    for (body, id) in theirs.body_profiles {
        mine.body_profiles.entry(body).or_insert_with(|| remap.get(&id).cloned().unwrap_or(id));
    }
    let (m, t) = (&mut mine.profile_edits, theirs.profile_edits);
    for (id, n) in t.names {
        m.names.entry(remap.get(&id).cloned().unwrap_or(id)).or_insert(n);
    }
    for (id, g) in t.groups {
        m.groups.entry(remap.get(&id).cloned().unwrap_or(id)).or_insert(g);
    }
    union(&mut m.order, t.order, &remap);
    union(&mut m.removed, t.removed, &remap);
    union(&mut m.group_order, t.group_order, &BTreeMap::new());
    (report, remap)
}

impl Session {
    /// Keep presets, profiles and habits in the settings folder (`<settings>/Library Store`), shared by every
    /// library. Not with `<PREFIX>_NO_PREFS` (tests, scripts) or without a settings folder.
    pub fn with_default_app_store(self) -> Self {
        if lcc_brand::env_is_set("NO_PREFS") {
            return self;
        }
        match crate::config::config_dir() {
            Some(d) => self.with_app_store(&d.join(DIR_NAME)),
            None => self,
        }
    }

    /// [`Session::with_default_app_store`] on a session that exists already.
    pub fn use_default_app_store(&mut self) {
        let s = std::mem::take(self);
        *self = s.with_default_app_store();
    }

    /// Keep the shared settings in `dir` ([`AppStore`]). A folder that can't be made leaves every
    /// library keeping its own (logged and reported).
    pub fn with_app_store(mut self, dir: &Path) -> Self {
        match AppStore::open(dir) {
            Ok(st) => self.app_store = Some(st),
            Err(e) => log::error!("store: {}: {e}; libraries keep their own presets and profiles", dir.display()),
        }
        if self.uses_app_store() {
            let c = self.read_store();
            self.set_content(c);
            self.mark_store_saved();
        }
        self
    }

    /// The shared settings live in the app store now (not in the open library).
    pub fn uses_app_store(&self) -> bool {
        self.app_store.is_some() && !self.library.as_ref().is_some_and(|l| l.own_store)
    }

    /// Where imported profile files go: the store's `Profiles/`, else the open library's.
    pub fn profiles_dir(&self) -> Option<PathBuf> {
        if self.uses_app_store() {
            return self.app_store.as_ref().map(AppStore::profiles_dir);
        }
        self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("Profiles"))
    }

    /// The store's content as on disk (defaults for a missing or damaged file).
    pub(crate) fn read_store(&mut self) -> Content {
        let Some(st) = self.app_store.as_mut() else { return Content::default() };
        let shared: SharedFile = st.read(SHARED, |v, problems| lenient(&v, SHARED, problems)).unwrap_or_default();
        let presets: PresetsFile = st.read(PRESETS, presets_file_lenient).unwrap_or_default();
        if shared.version > SHARED_VERSION && !st.blocked.contains(&SHARED) {
            // written by a newer build: read as far as this one knows it, never written over (would lose what the
            // newer one added), like a newer concepts.json
            st.blocked.push(SHARED);
            st.warnings.push(format!(
                "The shared {SHARED} in {} was written by a newer version (format {}, this one reads {SHARED_VERSION}); it isn't overwritten this session.",
                st.dir.display(),
                shared.version
            ));
        }
        st.merged = shared.merged;
        st.gathered = shared.gathered;
        // (the app-wide background preparation settings: the session's own, not a library's content)
        self.prep.app = shared.prep.sanitized();
        let mut marks = shared.preset_marks;
        // (read-old: marks a presets.json still carries join the store's)
        for id in presets.at_import.iter() {
            if !marks.at_import.contains(id) {
                marks.at_import.push(id.clone());
            }
        }
        for id in presets.hidden.iter() {
            if !marks.hidden.contains(id) {
                marks.hidden.push(id.clone());
            }
        }
        for (id, n) in &presets.builtin_names {
            marks.names.entry(id.clone()).or_insert_with(|| n.clone());
        }
        for (id, g) in &presets.builtin_groups {
            marks.groups.entry(id.clone()).or_insert_with(|| g.clone());
        }
        Content {
            lut_profiles: shared.lut_profiles,
            mask_effects: shared.mask_effects,
            mask_tool_effects: shared.mask_tool_effects,
            import: shared.import,
            habits: shared.habits,
            marks,
            presets: presets.user.into_iter().filter(|p| !p.builtin).collect(),
            folders: presets.folders,
            favorites: presets.favorites,
            profile_favorites: presets.profile_favorites,
            profile_recent: presets.profile_recent,
            profile_hidden: presets.profile_hidden,
            profile_edits: presets.profile_edits,
            body_profiles: presets.body_profiles,
        }
    }

    /// What the session holds of the store's content.
    pub(crate) fn content(&self) -> Content {
        #[cfg(test)]
        CONTENT_COPIES.with(|c| c.set(c.get() + 1));
        Content {
            lut_profiles: self.lut_profiles.clone(),
            mask_effects: self.mask_effects.clone(),
            mask_tool_effects: self.mask_tool_effects.clone(),
            import: self.store_import_defaults(),
            habits: self.habits(),
            marks: PresetMarks::of(self),
            presets: self.presets.iter().filter(|p| !p.builtin).cloned().collect(),
            folders: self.preset_folders.clone(),
            favorites: self.presets.iter().filter(|p| p.builtin && p.favorite).map(|p| p.id.clone()).collect(),
            profile_favorites: self.profile_favorites.clone(),
            profile_recent: self.profile_recent.clone(),
            profile_hidden: self.profile_hidden.clone(),
            profile_edits: self.profile_edits.clone(),
            body_profiles: self.body_profiles.clone(),
        }
    }

    /// The import defaults the store keeps (auto import stays with each library).
    fn store_import_defaults(&self) -> ImportDefaults {
        ImportDefaults {
            auto_folder: None,
            auto_copy: false,
            auto_album: None,
            auto_paused: false,
            auto_options: Default::default(),
            ..self.import_defaults.clone()
        }
    }

    pub(crate) fn habits(&self) -> Habits {
        Habits {
            export_presets: self.export_presets.clone(),
            last_export: self.last_export.clone(),
            last_merge: self.last_merge.clone(),
            metadata_presets: self.metadata_presets.clone(),
            filter_presets: self.filter_presets.clone(),
            curve_presets: self.curve_presets.clone(),
            label_sets: self.label_sets.clone(),
            keyword_sets: self.keyword_sets.clone(),
            keyword_set: self.keyword_set.clone(),
            legacy: self.legacy_stored(),
            hold_view: self.hold_view,
            grid_sort: self.uses_app_store().then_some(self.sort),
            dialogs: self.dialogs.clone(),
        }
    }

    /// Put `c` in the session (checked like a library's own settings), its LUTs registered.
    pub(crate) fn set_content(&mut self, c: Content) {
        let h = c.habits;
        self.export_presets = h.export_presets;
        self.last_export = h.last_export;
        self.last_merge = h.last_merge;
        self.metadata_presets = h.metadata_presets;
        self.filter_presets = h.filter_presets;
        // as the commands could have made them (same rules as a library's own prefs.json); what's left out is said
        // once, like the store's other load problems
        let curves = crate::cmd::curves::sanitize_presets(h.curve_presets);
        if !curves.dropped.is_empty() || curves.adjusted > 0 {
            let first = curves.dropped.iter().take(5).map(|d| format!("#{} {:?}: {}", d.index, d.name, d.reason)).collect::<Vec<_>>().join("; ");
            log::warn!("store: {SHARED}: {} curve preset(s) left out, {} adjusted: {first}", curves.dropped.len(), curves.adjusted);
            if let Some(st) = self.app_store.as_mut() {
                st.warnings.push(format!(
                    "The shared {SHARED} in {} held curve presets the app could not have made: {} left out, {} adjusted ({first}). The next save writes the list without them.",
                    st.dir.display(),
                    curves.dropped.len(),
                    curves.adjusted
                ));
            }
        }
        self.curve_presets = curves.presets;
        self.label_sets = h.label_sets;
        self.keyword_sets = h.keyword_sets;
        self.keyword_set = h.keyword_set;
        self.set_legacy_stored(h.legacy);
        self.hold_view = h.hold_view;
        if let Some(sort) = h.grid_sort {
            self.sort = sort;
        }
        self.dialogs = h.dialogs.sanitized();
        self.lut_profiles = c.lut_profiles;
        let dir = self.profiles_dir();
        self.lut_profiles_unloaded = crate::cmd::lut_profiles::register_all(self, dir.as_deref());
        self.mask_effects = c.mask_effects;
        self.mask_tool_effects = c.mask_tool_effects;
        let (auto_folder, auto_copy, auto_album, auto_paused) = (
            self.import_defaults.auto_folder.take(),
            self.import_defaults.auto_copy,
            self.import_defaults.auto_album.take(),
            self.import_defaults.auto_paused,
        );
        let auto_options = std::mem::take(&mut self.import_defaults.auto_options);
        self.import_defaults = ImportDefaults { auto_folder, auto_copy, auto_album, auto_paused, auto_options, ..c.import };
        let mut list = crate::presets::builtin();
        for p in &mut list {
            p.favorite = c.favorites.contains(&p.id);
        }
        crate::presets::add_user_presets(&mut list, c.presets);
        self.presets = crate::presets::PresetList::new(list);
        self.preset_folders = c.folders;
        self.preset_at_import = c.marks.at_import;
        self.preset_hidden = c.marks.hidden;
        self.preset_builtin_names = c.marks.names;
        self.preset_builtin_groups = c.marks.groups;
        self.apply_builtin_edits();
        let known = |s: &Session, id: &String| crate::presets::profile(id).is_some() || s.lut_profiles.iter().any(|p| &p.id == id);
        let favs: Vec<String> = c.profile_favorites.into_iter().filter(|id| known(self, id)).collect();
        let recent: Vec<String> = c.profile_recent.into_iter().filter(|id| known(self, id)).take(crate::presets::RECENT_PROFILES).collect();
        self.profile_favorites = favs;
        self.profile_recent = recent;
        // (a hidden id this build doesn't know is kept: a LUT folder may come back)
        let (hidden, bodies) = (c.profile_hidden.len(), c.body_profiles.len());
        self.profile_hidden = c.profile_hidden.into_iter().take(crate::profile_edits::MAX_ENTRIES).collect();
        self.body_profiles = c.body_profiles.into_iter().take(crate::profile_edits::MAX_ENTRIES).collect();
        let edits = c.profile_edits.clone().bounded();
        let mut cut = Vec::new();
        for (what, read, kept) in [("profileHidden", hidden, self.profile_hidden.len()), ("bodyProfiles", bodies, self.body_profiles.len())] {
            if read > kept {
                cut.push(format!("{what} lists {read} entries; only the first {kept} are kept"));
            }
        }
        if edits != c.profile_edits {
            cut.push("profileEdits held entries past its limits or without a name; they were dropped".into());
        }
        self.profile_edits = edits;
        if let Some(st) = self.app_store.as_mut() {
            for what in cut {
                log::warn!("store: {PRESETS}: {what}");
                st.warnings.push(format!("The shared {PRESETS} in {}: {what}.", st.dir.display()));
            }
        }
        self.refresh_view();
    }

    /// shared.json's bytes. An error is a file not to write (never an empty one in its place).
    fn shared_json(&self) -> Result<Vec<u8>> {
        let (merged, gathered) = self.app_store.as_ref().map(|s| (s.merged.clone(), s.gathered.clone())).unwrap_or_default();
        // only what shared.json holds: never `content()`, which copies every preset (runs after every command; 250 ms
        // each with a ten-thousand-preset collection)
        let f = SharedFile {
            version: SHARED_VERSION,
            lut_profiles: self.lut_profiles.clone(),
            mask_effects: self.mask_effects.clone(),
            mask_tool_effects: self.mask_tool_effects.clone(),
            import: self.store_import_defaults(),
            preset_marks: PresetMarks::of(self),
            habits: self.habits(),
            merged,
            gathered,
            prep: self.prep.app,
        };
        serde_json::to_vec_pretty(&f).map_err(|e| EngineError::Other(format!("{SHARED} could not be serialized: {e}")))
    }

    /// What the session holds now counts as on disk (just read).
    fn mark_store_saved(&mut self) {
        // (a file that can't be serialized counts as unknown on disk: the next save tries it again and reports)
        let shared = self.shared_json().unwrap_or_else(|e| {
            log::error!("store: {e}");
            Vec::new()
        });
        let state = PresetsSaved::state_of(self);
        if let Some(st) = self.app_store.as_mut() {
            st.shared_written = shared;
            st.presets_saved = state;
        }
    }

    /// Write what changed of the store (no-op without one, or while the library keeps its own).
    /// Both files are replaced atomically.
    pub(crate) fn save_app_store(&mut self) -> Result<()> {
        if !self.uses_app_store() {
            return Ok(());
        }
        let shared = self.shared_json()?;
        let presets_due = self.app_store.as_ref().is_some_and(|st| st.presets_saved.differs(self));
        let presets = if presets_due {
            // the marks live in shared.json
            let mut json = crate::library::presets_json(self)?;
            if let Ok(Value::Object(mut o)) = serde_json::from_str::<Value>(&json) {
                o.remove("atImport");
                o.remove("hidden");
                o.remove("builtinNames");
                o.remove("builtinGroups");
                // (the marks stay in this file when it can't be rewritten without them: shared.json holds them too)
                if let Ok(without) = serde_json::to_string_pretty(&o) {
                    json = without;
                }
            }
            Some((json, PresetsSaved::state_of(self)))
        } else {
            None
        };
        let Some(st) = self.app_store.as_mut() else { return Ok(()) };
        if shared != st.shared_written {
            st.write(SHARED, &shared)?;
            st.shared_written = shared;
        }
        if let Some((json, state)) = presets {
            st.write(PRESETS, json.as_bytes())?;
            st.presets_saved = state;
        }
        Ok(())
    }

    /// The library just opened (its own settings read into the session) takes the store's: merged
    /// into it first when it never was. `dir`'s `Profiles/` holds its LUT files.
    pub(crate) fn adopt_app_store(&mut self, dir: &Path, on_disk: bool) {
        let theirs = self.content();
        let mut mine = self.read_store();
        let first = on_disk && !self.app_store.as_ref().is_some_and(|s| s.has_merged(dir));
        if first {
            let store_profiles = self.app_store.as_ref().map(AppStore::profiles_dir);
            let (mut r, remap) = merge_content(&mut mine, theirs, Some(&dir.join("Profiles")), store_profiles.as_deref());
            r.library = dir.display().to_string();
            self.record_merge(dir, &r, remap);
            log::info!("store: {} merged: {} presets, {} profiles, {} effects", dir.display(), r.presets, r.profiles, r.effects);
            // (this merge has no reply to carry them, and runs once: said here, with the store's other notices)
            if let Some(st) = self.app_store.as_mut() {
                for p in &r.problems {
                    st.warnings.push(format!("Merging {} into the shared store: {p}", dir.display()));
                }
            }
        }
        self.set_content(mine);
        // what the library holds of the store was read into the session first: keep it as on disk
        // only after the store is saved below
        if let Some(st) = self.app_store.as_mut() {
            st.presets_saved = PresetsSaved::default();
            st.shared_written = Vec::new();
        }
        if first {
            crate::profile_refs::refresh(self);
        }
        self.apply_store_remap();
        if let Err(e) = self.save_app_store() {
            log::error!("store: {e}");
            if let Some(st) = self.app_store.as_mut() {
                st.warnings.push(e.to_string());
            }
        }
    }

    fn record_merge(&mut self, dir: &Path, r: &MergeReport, remap: BTreeMap<String, String>) {
        let at = (self.clock)();
        let Some(st) = self.app_store.as_mut() else { return };
        st.merged.retain(|m| !same_path(Path::new(&m.library), dir));
        st.merged.push(Merged {
            library: dir.display().to_string(),
            at,
            presets: r.presets,
            profiles: r.profiles,
            effects: r.effects,
            remap,
            remapped: false,
            camera_profiles: None,
        });
        for p in &r.problems {
            log::warn!("store: merging {}: {p}", dir.display());
        }
    }

    /// Merge library folders `dirs` into the store, those not merged yet (`force`: again). Reads
    /// them only; saves the store.
    pub fn merge_libraries(&mut self, dirs: &[PathBuf], force: bool) -> Result<Vec<MergeReport>> {
        self.check_store()?;
        let mut mine = self.content();
        let store_profiles = self.app_store.as_ref().map(AppStore::profiles_dir);
        let mut out = Vec::new();
        for dir in dirs {
            let mut r = MergeReport { library: dir.display().to_string(), ..Default::default() };
            if !force && self.app_store.as_ref().is_some_and(|s| s.has_merged(dir)) {
                r.skipped = true;
            } else if !crate::library::is_library(dir) {
                r.problems.push(format!("{} is not a catalog folder", dir.display()));
            } else if crate::library::restore_unfinished(dir) {
                // (a half restored library's presets are two libraries' mixed: merged once, they would stay in the store)
                r.problems.push(format!("{} is a library whose restore did not finish, so it was not merged", dir.display()));
            } else {
                match read_library(dir) {
                    Ok(theirs) => {
                        let (mut rr, remap) = merge_content(&mut mine, theirs, Some(&dir.join("Profiles")), store_profiles.as_deref());
                        rr.library = r.library.clone();
                        self.record_merge(dir, &rr, remap);
                        r = rr;
                    }
                    Err(e) => r.problems.push(e),
                }
            }
            out.push(r);
        }
        self.set_content(mine);
        crate::profile_refs::refresh(self);
        self.apply_store_remap();
        self.save_app_store()?;
        Ok(out)
    }

    /// `store.importOlderInstalls`: presets of older installs' stores (`dirs`; none given: every one on this computer,
    /// [`older_install_stores`]) join the shared store, each folder once unless `force`: develop presets with
    /// favourites and At Import / hidden marks, local adjustment presets, LUT profiles, import defaults and habits, and
    /// camera profiles (`.dcp`) of their `Profiles/` with the bodies they were bound to
    /// ([`crate::cmd::dcp_profiles::import_older`]). Same preset or camera profile twice kept once. Reads the folders
    /// only; saves the store.
    pub fn merge_older_installs(&mut self, dirs: &[PathBuf], force: bool) -> Result<Vec<MergeReport>> {
        self.merge_older_installs_in(dirs, force, None)
    }

    /// [`Self::merge_older_installs`] with the camera profiles going to `camera` (the camera-profiles
    /// folder and its library; `None`: this computer's).
    pub(crate) fn merge_older_installs_in(&mut self, dirs: &[PathBuf], force: bool, camera: Option<(&Path, &Path)>) -> Result<Vec<MergeReport>> {
        self.check_store()?;
        let dirs = if dirs.is_empty() { older_install_stores() } else { dirs.to_vec() };
        if dirs.is_empty() {
            let looked: Vec<String> = lcc_brand::legacy_settings_dirs().iter().map(|d| d.join(DIR_NAME).display().to_string()).collect();
            return Err(EngineError::Other(format!("no older install's presets on this computer (looked in {})", looked.join(", "))));
        }
        let own = self.app_store.as_ref().map(|s| s.dir.clone());
        let mut mine = self.content();
        let store_profiles = self.app_store.as_ref().map(AppStore::profiles_dir);
        let mut out = Vec::new();
        let mut bound = 0usize;
        for dir in &dirs {
            let mut r = MergeReport { library: dir.display().to_string(), ..Default::default() };
            if own.as_deref().is_some_and(|o| same_path(o, dir)) {
                r.problems.push(format!("{} is this app's own store", dir.display()));
            } else if !force && self.app_store.as_ref().is_some_and(|s| s.has_merged_cameras(dir)) {
                r.skipped = true;
            } else if !force && self.app_store.as_ref().is_some_and(|s| s.has_merged(dir)) {
                // merged by a build that left the camera profiles: those only, once
                let cams = crate::cmd::dcp_profiles::import_older(self, dir, camera);
                (r.camera_profiles, r.camera_already, r.camera_bodies, r.problems) = (cams.added, cams.already, cams.bound, cams.problems);
                bound += cams.bound;
                if let Some(m) = self.app_store.as_mut().and_then(|s| s.merged.iter_mut().find(|m| same_path(Path::new(&m.library), dir))) {
                    m.camera_profiles = Some(cams.added);
                }
            } else if !is_store_folder(dir) {
                r.problems.push(format!("{} holds no presets ({PRESETS} or {SHARED})", dir.display()));
            } else {
                let mut problems = Vec::new();
                let theirs = read_store_folder(dir, &mut problems);
                let (mut rr, remap) = merge_content(&mut mine, theirs, Some(&dir.join(PROFILES_DIR)), store_profiles.as_deref());
                problems.append(&mut rr.problems);
                // the camera profiles: installed now, with their bodies
                let cams = crate::cmd::dcp_profiles::import_older(self, dir, camera);
                problems.extend(cams.problems);
                rr.problems = problems;
                rr.camera_profiles = cams.added;
                rr.camera_already = cams.already;
                rr.camera_bodies = cams.bound;
                bound += cams.bound;
                rr.library = r.library.clone();
                self.record_merge(dir, &rr, remap);
                if let Some(m) = self.app_store.as_mut().and_then(|s| s.merged.last_mut()) {
                    m.camera_profiles = Some(rr.camera_profiles);
                }
                r = rr;
            }
            out.push(r);
        }
        // the bodies the camera profiles were just bound to are in the session, not in `mine` (taken before): keep them
        for (body, id) in std::mem::take(&mut self.body_profiles) {
            mine.body_profiles.entry(body).or_insert(id);
        }
        self.set_content(mine);
        crate::profile_refs::refresh(self);
        self.save_app_store()?;
        if bound > 0
            && let Err(e) = self.save_prefs()
        {
            log::error!("store: the camera bodies' profiles weren't saved: {e}");
            if let Some(r) = out.iter_mut().rev().find(|r| r.camera_bodies > 0) {
                r.problems.push(format!("the camera bodies' profiles weren't saved: {e}"));
            }
        }
        Ok(out)
    }

    fn check_store(&self) -> Result<()> {
        if self.app_store.is_none() {
            return Err(EngineError::Other("there is no shared store (the settings folder isn't available, or NO_PREFS is set)".into()));
        }
        if !self.uses_app_store() {
            return Err(EngineError::Other(
                "the open catalog keeps its own presets and profiles; run store.useLibrary {\"keep\": false} first".into(),
            ));
        }
        Ok(())
    }

    /// `store.gatherPresets`: named presets (export presets, print templates, filter / metadata / curve / label /
    /// keyword-set presets) of library folders `dirs` (the open one and every one merged before), read from each
    /// library's `prefs.json` and its backups' (`Backups/*/prefs.json`), join the store, once per library (`force`:
    /// again). Nothing in the libraries is written.
    pub fn gather_presets(&mut self, dirs: &[PathBuf], force: bool) -> Result<Value> {
        self.check_store()?;
        let mut all: Vec<PathBuf> = dirs.to_vec();
        if let Some(l) = self.library.as_ref().filter(|l| l.on_disk) {
            all.push(l.dir.clone());
        }
        if let Some(st) = self.app_store.as_ref() {
            all.extend(st.merged.iter().map(|m| PathBuf::from(&m.library)));
        }
        let mut seen: Vec<PathBuf> = Vec::new();
        let mut habits = self.habits();
        let (mut libraries, mut files, mut count, mut skipped, mut print_left_out) = (0usize, 0usize, 0usize, 0usize, 0usize);
        let mut problems: Vec<String> = Vec::new();
        let mut gathered: Vec<String> = Vec::new();
        for dir in all {
            if seen.iter().any(|d| same_path(d, &dir)) {
                continue;
            }
            seen.push(dir.clone());
            let done = self.app_store.as_ref().is_some_and(|s| s.gathered.iter().any(|g| same_path(Path::new(g), &dir)));
            if done && !force {
                skipped += 1;
                continue;
            }
            if !dir.is_dir() {
                // a disconnected drive: asked again next time
                problems.push(format!("{}: not found", dir.display()));
                continue;
            }
            libraries += 1;
            let mut sources = vec![dir.join("prefs.json")];
            // a source that failed to read keeps the library from counting as gathered (the next run tries it again)
            let mut complete = true;
            for root in backup_roots(&dir) {
                // (most of the candidate roots don't exist: only another failure is a problem)
                match std::fs::read_dir(&root) {
                    Ok(rd) => {
                        let mut b: Vec<PathBuf> = Vec::new();
                        for e in rd {
                            match e {
                                Ok(e) => b.push(e.path().join("prefs.json")),
                                Err(err) => {
                                    problems.push(format!("{}: {err}", root.display()));
                                    complete = false;
                                }
                            }
                        }
                        b.sort();
                        if b.len() > MAX_BACKUPS {
                            problems.push(format!(
                                "{}: {} older backup(s) past the newest {MAX_BACKUPS} were not read",
                                root.display(),
                                b.len() - MAX_BACKUPS
                            ));
                        }
                        sources.extend(b.into_iter().rev().take(MAX_BACKUPS));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => {
                        problems.push(format!("{}: {e}", root.display()));
                        complete = false;
                    }
                }
            }
            sources.dedup();
            for f in sources {
                match parse_capped::<LibraryPrefs>(&f, MAX_PREFS_FILE) {
                    Ok(Some(p)) => {
                        files += 1;
                        let (added, left_out) = habits.merge_named_presets(p.habits);
                        count += added;
                        print_left_out += left_out;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        problems.push(e);
                        complete = false;
                    }
                }
            }
            if complete {
                gathered.push(dir.display().to_string());
            }
        }
        if print_left_out > 0 {
            problems.push(print_left_out_text(print_left_out));
        }
        let mut c = self.content();
        c.habits = habits;
        self.set_content(c);
        if let Some(st) = self.app_store.as_mut() {
            for g in gathered {
                if !st.gathered.iter().any(|h| same_path(Path::new(h), Path::new(&g))) {
                    st.gathered.push(g);
                }
            }
        }
        self.save_app_store()?;
        Ok(
            serde_json::json!({"libraries": libraries, "files": files, "count": count, "skipped": skipped, "printEntriesLeftOut": print_left_out, "problems": problems}),
        )
    }

    /// The record of the merge of the open library into the shared store, when the library uses the store.
    fn library_merge(&self) -> Option<Merged> {
        let dir = self.library.as_ref().filter(|_| self.uses_app_store()).map(|l| l.dir.clone())?;
        self.app_store.as_ref().and_then(|s| s.merged.iter().find(|m| same_path(Path::new(&m.library), &dir)).cloned())
    }

    /// The profile ids that the shared store renamed when the open library was merged into it, old id to new id, for a record
    /// that was copied at `copied` or later (ISO 8601) and is put back now ([`moved_profile`]; the photos of the library were
    /// moved once, by [`Session::apply_store_remap`]). `None`: the library keeps its own store, the merge renamed none, or
    /// **the library was merged at `copied` or before it**. The store gives an id away only because it has a profile of its own
    /// under it, so a record copied after the merge that names the old id means the store's profile, and moving it would
    /// change how the photo looks. `None` too when a time cannot be read: the record is put back as it was.
    pub(crate) fn library_profile_remap_since(&self, copied: &str) -> Option<BTreeMap<String, String>> {
        let m = self.library_merge()?;
        let after = lcc_catalog::dates::instant(&m.at)? > lcc_catalog::dates::instant(copied)?;
        (after && !m.remap.is_empty()).then_some(m.remap)
    }

    /// The open library's photos that name a profile id the store changed when it was merged move to
    /// the new id (once; not an undo step, saved with the library).
    pub(crate) fn apply_store_remap(&mut self) {
        let Some(dir) = self.library.as_ref().filter(|_| self.uses_app_store()).map(|l| l.dir.clone()) else { return };
        let Some(m) = self.library_merge() else { return };
        if m.remapped || m.remap.is_empty() {
            return;
        }
        let changes: Vec<lcc_catalog::Op> = self
            .catalog
            .photos()
            .filter_map(|p| {
                let d = moved_profile(&p.develop, &m.remap)?;
                Some(lcc_catalog::Op::SetDevelop {
                    id: p.id,
                    settings: std::sync::Arc::new(d),
                    label: "Shared profile".into(),
                    edited: p.edited.clone(),
                })
            })
            .collect();
        let mut failed = 0usize;
        for op in changes {
            if let Err(e) = self.apply_unrecorded(op) {
                log::error!("store: moving a photo to its profile's new id: {e}");
                failed += 1;
            }
        }
        if failed > 0 {
            // (not recorded as done: the photos that kept the old id are moved the next time the library opens)
            return;
        }
        if let Some(rec) = self.app_store.as_mut().and_then(|s| s.merged.iter_mut().find(|r| same_path(Path::new(&r.library), &dir))) {
            rec.remapped = true;
        }
    }

    /// `store.useLibrary`: `keep` = the open library keeps its own copy of the store's content
    /// (profile files included) from now on; `!keep` = it uses the store again (its content merged
    /// in first).
    pub fn store_use_library(&mut self, keep: bool) -> Result<Value> {
        if self.app_store.is_none() {
            return Err(EngineError::Other("there is no shared store (the settings folder isn't available)".into()));
        }
        let Some(lib) = self.library.as_ref() else { return Err(EngineError::Other("no catalog is open".into())) };
        let (dir, on_disk, own) = (lib.dir.clone(), lib.on_disk, lib.own_store);
        if keep == own {
            return Ok(self.store_info());
        }
        if keep {
            // the library's own copies: profile files into its Profiles/, every list into its files
            let mut problems = Vec::new();
            if on_disk {
                let to = dir.join("Profiles");
                let from = self.profiles_dir();
                if let Err(e) = std::fs::create_dir_all(&to) {
                    problems.push(format!("{}: {e}", to.display()));
                }
                for p in &mut self.lut_profiles {
                    let Some(name) = Path::new(&p.file).file_name().map(|n| n.to_os_string()) else { continue };
                    let Some(src) = from.as_ref().map(|d| d.join(&name)) else { continue };
                    let dst = to.join(&name);
                    // (a file that was not copied leaves the profile pointing where it was, and is named in the reply)
                    match read_capped(&src, MAX_PROFILE_FILE).and_then(|b| match b {
                        Some(b) => lcc_catalog::safe_file::write_atomic(&dst, &b).map_err(|e| format!("{}: {e}", dst.display())),
                        None => Err(format!("{}: the profile file is missing; not copied", src.display())),
                    }) {
                        Ok(()) => p.file = dst.to_string_lossy().to_string(),
                        Err(e) => problems.push(e),
                    }
                }
            }
            if let Some(lib) = self.library.as_mut() {
                lib.own_store = true;
                lib.store_with_library = true;
                lib.forget_presets_saved();
            }
            self.save_prefs()?;
            self.persist()?;
            for p in &problems {
                log::warn!("store: {p}");
            }
            let mut info = self.store_info();
            if !problems.is_empty()
                && let Some(o) = info.as_object_mut()
            {
                o.insert("problems".into(), serde_json::json!(problems));
            }
            return Ok(info);
        } else {
            if let Some(lib) = self.library.as_mut() {
                lib.own_store = false;
                lib.store_with_library = false;
            }
            // its content joins the store (again), the session takes the store's
            if let Some(st) = self.app_store.as_mut() {
                st.merged.retain(|m| !same_path(Path::new(&m.library), &dir));
            }
            self.adopt_app_store(&dir, on_disk);
            self.save_prefs()?;
        }
        Ok(self.store_info())
    }

    /// `store.info`: where the shared settings live and what they hold.
    pub fn store_info(&self) -> Value {
        let st = self.app_store.as_ref();
        serde_json::json!({
            "available": st.is_some(),
            "dir": st.map(|s| s.dir.display().to_string()),
            "inUse": self.uses_app_store(),
            "libraryKeepsOwn": self.library.as_ref().is_some_and(|l| l.own_store),
            "presets": self.presets.iter().filter(|p| !p.builtin).count(),
            "exportPresets": self.export_presets.len(),
            "lutProfiles": self.lut_profiles.len(),
            "effects": self.mask_effects.len(),
            "merged": st.map(|s| s.merged.clone()).unwrap_or_default(),
        })
    }

    /// Store warnings not handed out yet.
    pub(crate) fn take_store_warnings(&mut self) -> Vec<String> {
        self.app_store.as_mut().map(AppStore::take_warnings).unwrap_or_default()
    }
}

#[cfg(test)]
thread_local! {
    static CONTENT_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How often this thread copied the store's whole content (every preset) since the last call.
#[cfg(test)]
pub(crate) fn content_copies() -> usize {
    CONTENT_COPIES.with(|c| c.replace(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::slideshow_legacy::LegacyStored;

    /// Keys shared.json holds that are not `prefs.json` keys the store freezes (merge record, marks that live in
    /// presets.json too, format version, prep settings kept per app): the one list to extend when shared.json grows a
    /// key that must NOT be frozen. Every other key is in [`SHARED_PREFS_KEYS`].
    const NOT_FROZEN: [&str; 5] = ["version", "presetMarks", "merged", "gathered", "prep"];

    /// `SHARED_PREFS_KEYS` decides which `prefs.json` keys a library keeps as read while the store holds them. Checked
    /// against what shared.json really serializes (every `Habits` field and other shared sections, optional ones on),
    /// so a field added to `Habits` or `SharedFile` and left out of the list fails here unless named in [`NOT_FROZEN`].
    #[test]
    fn every_key_the_store_holds_is_frozen_in_a_libraries_prefs_or_named_as_excluded() {
        let habits = Habits {
            grid_sort: Some(lcc_catalog::Sort::default()),
            dialogs: DialogMemory { preset_group: "x".into(), ..DialogMemory::default() },
            // the retired slideshow sections are only written when a store holds them
            legacy: LegacyStored {
                playback: Some(serde_json::json!({})),
                layout: Some(serde_json::json!({})),
                overlays: Some(serde_json::json!({})),
                titles: Some(serde_json::json!({})),
                print_templates: Some(serde_json::json!([])),
                print_template_folders: Some(serde_json::json!([])),
            },
            ..Habits::default()
        };
        let f = SharedFile { habits, ..SharedFile::default() };
        let Value::Object(map) = serde_json::to_value(&f).unwrap() else { panic!("shared.json is not an object") };
        let held: std::collections::BTreeSet<&str> = map.keys().map(String::as_str).filter(|k| !NOT_FROZEN.contains(k)).collect();
        let frozen: std::collections::BTreeSet<&str> = SHARED_PREFS_KEYS.iter().copied().collect();
        assert_eq!(frozen.len(), SHARED_PREFS_KEYS.len(), "a key listed twice");
        assert_eq!(
            held.difference(&frozen).collect::<Vec<_>>(),
            Vec::<&&str>::new(),
            "held by the store but not frozen in a library's prefs.json: add to SHARED_PREFS_KEYS, or to NOT_FROZEN if deliberate"
        );
        assert_eq!(frozen.difference(&held).collect::<Vec<_>>(), Vec::<&&str>::new(), "frozen but no longer held by the store");
        for k in NOT_FROZEN {
            assert!(map.contains_key(k), "{k} is named as excluded but shared.json has no such key");
        }
    }

    fn habits_with(templates: Option<Value>, folders: Option<Value>) -> Habits {
        Habits {
            legacy: LegacyStored { print_templates: templates, print_template_folders: folders, ..LegacyStored::default() },
            ..Habits::default()
        }
    }

    /// The retired print dialog's lists merge by name and folder, and empty, missing and damaged sides lose nothing.
    #[test]
    fn merging_retired_print_lists_keeps_both_sides_and_loses_nothing_on_empty_or_damaged_ones() {
        use serde_json::json;
        let (a, b) = (json!({"name": "A", "p": 1}), json!({"name": "B", "p": 2}));
        // both sides: by name, the same one once, a clash as "A 2", counted in the presets added
        let mut mine = habits_with(Some(json!([a])), Some(json!(["X"])));
        let n = mine.merge(habits_with(Some(json!([a, b, {"name": "A", "p": 3}])), Some(json!(["x", "Y"])))).presets;
        assert_eq!(mine.legacy.print_templates, Some(json!([a, b, {"name": "A 2", "p": 3}])));
        assert_eq!(n, 2);
        assert_eq!(mine.legacy.print_template_folders, Some(json!(["X", "Y"])), "a folder once, whatever its case");
        // an empty or missing side on either end
        for (m, t, want) in [
            (None, Some(json!([a])), Some(json!([a]))),
            (Some(json!([a])), None, Some(json!([a]))),
            (Some(json!([a])), Some(json!([])), Some(json!([a]))),
            (Some(json!([])), Some(json!([a])), Some(json!([a]))),
            (None, None, None),
            (Some(json!([a])), Some(json!({"name": "B"})), Some(json!([a]))),
            (Some(json!([a])), Some(json!([{"p": 9}, {"p": 9}, 5])), Some(json!([a, {"p": 9}, 5]))),
        ] {
            let mut mine = habits_with(m.clone(), m.clone());
            mine.merge(habits_with(t.clone(), t.clone()));
            assert_eq!(mine.legacy.print_templates, want, "{m:?} + {t:?}");
        }
        // gathering from a library's backups merges them too (as `store.gatherPresets` says)
        let mut mine = habits_with(Some(json!([a])), None);
        assert_eq!(mine.merge_named_presets(habits_with(Some(json!([b])), Some(json!(["F"])))), (1, 0));
        assert_eq!(mine.legacy.print_template_folders, Some(json!(["F"])));
    }

    /// A single retired setting a library has comes over only where the store has none (and a store's own is never
    /// replaced); an object that is empty is still a value.
    #[test]
    fn merging_retired_slideshow_sections_takes_the_librarys_only_where_the_store_has_none() {
        use serde_json::json;
        let mut mine = Habits {
            legacy: LegacyStored { layout: Some(json!({"m": 1})), titles: Some(json!({})), ..LegacyStored::default() },
            ..Habits::default()
        };
        let theirs = Habits {
            legacy: LegacyStored {
                playback: Some(json!({"d": 6})),
                layout: Some(json!({"m": 2})),
                overlays: Some(json!({"o": 1})),
                titles: Some(json!({"t": 1})),
                ..LegacyStored::default()
            },
            ..Habits::default()
        };
        let r = mine.merge(theirs);
        assert_eq!(mine.legacy.playback, Some(json!({"d": 6})));
        assert_eq!(mine.legacy.layout, Some(json!({"m": 1})), "the store's is kept");
        assert_eq!(mine.legacy.overlays, Some(json!({"o": 1})));
        assert_eq!(mine.legacy.titles, Some(json!({})), "an empty object is the store's value");
        assert_eq!(r.slideshow_kept_apart, ["slideLayout", "slideTitles"], "the two the library has differently are named, the one taken is not");
    }

    /// What the session keeps of the retired settings goes to shared.json and comes back whole; an empty list or a
    /// value of another shape is not kept, an empty object is.
    #[test]
    fn the_stores_retired_settings_round_trip_through_the_session_and_drop_only_what_is_damaged() {
        use serde_json::json;
        let mut s = Session::new();
        let h = Habits {
            legacy: LegacyStored {
                playback: Some(json!({"d": 6})),
                layout: Some(json!({})),
                overlays: Some(json!(7)),
                titles: Some(json!({"t": 1})),
                print_templates: Some(json!([{"name": "A"}])),
                print_template_folders: Some(json!([])),
            },
            ..Habits::default()
        };
        s.set_content(Content { habits: h, ..Content::default() });
        let back = s.habits();
        assert_eq!(back.legacy.playback, Some(json!({"d": 6})));
        assert_eq!(back.legacy.layout, Some(json!({})), "an empty object is kept");
        assert_eq!(back.legacy.overlays, None, "not an object");
        assert_eq!(back.legacy.titles, Some(json!({"t": 1})));
        assert_eq!(back.legacy.print_templates, Some(json!([{"name": "A"}])));
        assert_eq!(back.legacy.print_template_folders, None, "an empty list holds nothing");
    }

    fn names_of(v: &Option<Value>) -> Vec<String> {
        v.as_ref().and_then(Value::as_array).unwrap().iter().map(|t| t["name"].as_str().unwrap_or("?").to_string()).collect()
    }

    fn merged(mine: Vec<Value>, theirs: Vec<Value>) -> (Option<Value>, NamedMerge) {
        let mut m = Some(Value::Array(mine));
        let r = merge_legacy_templates(&mut m, Some(Value::Array(theirs)));
        (m, r)
    }

    /// What merging by name does, rule by rule (the sentence in docs/whats-new/2026-12-12-old-print-templates-merge-by-name.md).
    #[test]
    fn print_templates_merge_by_name_rules_are_pinned() {
        use serde_json::json;
        // the same template (equal but for its name's " 2") once; a clash is renamed, whatever the ASCII case
        let (m, r) = merged(
            vec![json!({"name": "Proof", "p": 1})],
            vec![
                json!({"name": "Proof", "p": 1}),
                json!({"name": "Proof 2", "p": 1}),
                json!({"name": "Proof", "p": 2}),
                json!({"name": "proof", "p": 3}),
                json!({"name": "PROOF", "p": 4}),
            ],
        );
        assert_eq!(names_of(&m), ["Proof", "Proof 2", "proof 3", "PROOF 4"]);
        assert_eq!(r, NamedMerge { added: 3, left_out: 0 });
        // the digit suffix is not looked at when it is the only difference ("Print 4" and "Print 5" with the same
        // content are one template: a pinned consequence of treating "name 2" as the clash's rename)
        let (m, r) = merged(vec![json!({"name": "Print 4", "p": 1})], vec![json!({"name": "Print 5", "p": 1})]);
        assert_eq!((names_of(&m), r.added), (vec!["Print 4".to_string()], 0));
        // the case of the name matters to "the same template" (a different case is a clash, kept under a new name)...
        let (m, _) = merged(vec![json!({"name": "A", "p": 1})], vec![json!({"name": "a", "p": 1})]);
        assert_eq!(names_of(&m), ["A", "a 2"]);
        // ...and only ASCII case folds for a clash: "É" and "é" are two names
        let (m, _) = merged(vec![json!({"name": "É", "p": 1})], vec![json!({"name": "é", "p": 2})]);
        assert_eq!(names_of(&m), ["É", "é"]);
        // a name that is not a string, or no name, is nameless: kept once as read, never renamed, in the file's order
        let (m, r) = merged(
            vec![json!({"name": "A"}), json!(5)],
            vec![json!({"p": 9}), json!({"name": "B"}), json!(5), json!({"name": 7}), json!({"p": 9}), json!({"name": 7})],
        );
        assert_eq!(m, Some(json!([{"name": "A"}, 5, {"p": 9}, {"name": "B"}, {"name": 7}])), "{m:?}");
        assert_eq!(r.added, 3);
        // the same object with its keys in another order is the same template
        let a: Value = serde_json::from_str(r#"{"name":"K","x":1,"y":{"b":2,"a":1}}"#).unwrap();
        let b: Value = serde_json::from_str(r#"{"y":{"a":1,"b":2},"x":1,"name":"K 2"}"#).unwrap();
        assert_eq!(merged(vec![a], vec![b]).1.added, 0);
        // a clash takes the first free "name N" (the ones already held skipped)
        let (m, _) = merged(
            vec![json!({"name": "T", "p": 1}), json!({"name": "T 2", "p": 2}), json!({"name": "t 3", "p": 3})],
            vec![json!({"name": "T", "p": 4})],
        );
        assert_eq!(names_of(&m), ["T", "T 2", "t 3", "T 4"]);
        // an empty result is no list at all, and a value that is not a list adds nothing
        let mut m = None;
        assert_eq!(merge_legacy_templates(&mut m, Some(json!({"name": "A"}))), NamedMerge::default());
        assert_eq!(m, None);
    }

    fn distinct(from: usize, n: usize) -> Vec<Value> {
        (from..from + n).map(|i| serde_json::json!({"name": format!("T{i}"), "i": i})).collect()
    }

    /// The shared list holds at most `MAX_LEGACY_PRINT_ENTRIES`: at, just under and just over the limit, a merge adds
    /// what fits, counts the rest as left out (a duplicate is not "left out"), and never cuts a list that is longer.
    #[test]
    fn print_templates_merge_stops_at_the_limit_and_counts_what_it_left_out() {
        use serde_json::json;
        let max = MAX_LEGACY_PRINT_ENTRIES;
        for (held, room) in [(max - 2, 2), (max - 1, 1), (max, 0), (max + 1, 0)] {
            let mine = distinct(0, held);
            let mut theirs = distinct(1_000_000, 3);
            theirs.push(mine[0].clone()); // a duplicate of one held: neither added nor left out
            let (m, r) = merged(mine, theirs);
            let len = m.as_ref().and_then(Value::as_array).map_or(0, Vec::len);
            assert_eq!((r.added, r.left_out), (room.min(3), 3 - room.min(3)), "held {held}");
            assert_eq!(len, held + room.min(3), "held {held}: a list is never cut, only not grown past the limit");
        }
        // the folders: same limit, same counting, a name once whatever its case
        let mut m = Some(Value::Array((0..max - 1).map(|i| json!(format!("F{i}"))).collect()));
        let left = merge_legacy_folders(&mut m, Some(json!(["f0", "NEW1", "NEW2", "new1"])));
        assert_eq!(left, 1, "NEW1 fits, NEW2 does not, f0 and new1 are held");
        assert_eq!(m.as_ref().and_then(Value::as_array).map(Vec::len), Some(max));
        // a merge into the store reports it, once, with the counts (a library keeps its own in its file)
        let mut mine = Content {
            habits: Habits {
                legacy: LegacyStored { print_templates: Some(Value::Array(distinct(0, max))), ..Default::default() },
                ..Habits::default()
            },
            ..Content::default()
        };
        let theirs = Content {
            habits: Habits {
                legacy: LegacyStored {
                    print_templates: Some(Value::Array(distinct(max, 5))),
                    print_template_folders: Some(json!(["F"])),
                    ..Default::default()
                },
                ..Habits::default()
            },
            ..Content::default()
        };
        let (report, _) = merge_content(&mut mine, theirs, None, None);
        assert_eq!(report.print_entries_left_out, 5);
        assert_eq!(report.presets, 0, "nothing was added");
        assert!(report.problems.iter().any(|p| p.contains("5 template(s)")), "{:?}", report.problems);
        assert_eq!(names_of(&mine.habits.legacy.print_templates).len(), max);
    }

    /// A hostile prefs.json (a huge list of templates) costs time in proportion to its size, not its square: 200 000
    /// nameless entries and 200 000 named ones against a full list finish at once (they were O(n*m) with a clone per pair).
    #[test]
    fn a_huge_list_of_print_templates_is_merged_in_linear_time() {
        use serde_json::json;
        let started = std::time::Instant::now();
        let mut mine = Some(Value::Array(distinct(0, MAX_LEGACY_PRINT_ENTRIES)));
        let mut theirs: Vec<Value> = (0..200_000).map(|i| json!({"i": i})).collect();
        theirs.extend(distinct(5_000_000, 200_000));
        let r = merge_legacy_templates(&mut mine, Some(Value::Array(theirs)));
        // (nameless ones are kept as read until the list is full, then counted)
        assert_eq!(r.added, 0, "the list was full");
        assert_eq!(r.left_out, 400_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "took {:?}", started.elapsed());
        // the other presets take the same index: 5 000 against 5 000
        let mut export: Vec<crate::export::ExportPreset> =
            (0..5_000).map(|i| serde_json::from_value(json!({"name": format!("E{i}"), "params": {"quality": i}})).unwrap()).collect();
        let more: Vec<crate::export::ExportPreset> =
            (2_500..7_500).map(|i| serde_json::from_value(json!({"name": format!("E{i}"), "params": {"quality": i}})).unwrap()).collect();
        assert_eq!(merge_named(&mut export, more), 2_500);
    }

    fn temp(tag: &str) -> lcc_testkit::TempDir {
        lcc_testkit::TempDir::new(&format!("lc-engine-store-q2-{tag}"))
    }

    /// A preset with `points` points on the master channel (a bend, not the identity: those are stored as empty).
    fn curve(name: &str, points: usize) -> serde_json::Value {
        let n = points.max(2) - 1;
        let pts: Vec<[f64; 2]> = (0..points).map(|i| [i as f64 / n as f64, (i as f64 / n as f64).powi(2)]).collect();
        let bend = [[0.0, 0.0], [0.5, 0.25], [1.0, 1.0]];
        serde_json::json!({"name": name, "master": pts, "red": bend, "green": bend, "blue": bend})
    }

    /// The store's curve presets are cut to what the commands could have made, like a library's own prefs.json
    /// ones: over the cap, a built-in's name, a duplicate, a channel with too many points; and the warning names it.
    #[test]
    fn a_store_with_hand_edited_curve_presets_loads_only_what_the_commands_could_have_made() {
        use crate::cmd::curves::{MAX_POINTS_PER_CURVE, MAX_USER_PRESETS};
        let root = temp("curves");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let mut list: Vec<serde_json::Value> = vec![curve("Linear", 2), curve("Mine", 2), curve("mine", 2), curve("Huge", MAX_POINTS_PER_CURVE + 1)];
        list.extend((0..MAX_USER_PRESETS + 20).map(|i| curve(&format!("P{i}"), 2)));
        std::fs::write(store.join(SHARED), serde_json::to_vec(&serde_json::json!({"version": 1, "curvePresets": list})).unwrap()).unwrap();
        let mut s = Session::new().with_app_store(&store);
        assert!(s.curve_presets.len() <= MAX_USER_PRESETS, "{} presets loaded", s.curve_presets.len());
        let names: Vec<&str> = s.curve_presets.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"Mine") && !names.contains(&"mine"), "duplicate kept: {names:?}");
        assert!(!names.contains(&"Linear") && !names.contains(&"Huge"), "{names:?}");
        let warnings = s.take_store_warnings().join("\n");
        assert!(warnings.contains("curve preset"), "no warning about the left-out presets: {warnings:?}");
        // a clean list loads whole and says nothing
        let clean: Vec<serde_json::Value> = (0..3).map(|i| curve(&format!("Ok{i}"), 3)).collect();
        std::fs::write(store.join(SHARED), serde_json::to_vec(&serde_json::json!({"version": 1, "curvePresets": clean})).unwrap()).unwrap();
        let mut s = Session::new().with_app_store(&store);
        assert_eq!(s.curve_presets.len(), 3);
        let quiet = s.take_store_warnings();
        assert!(quiet.is_empty(), "{quiet:?}");
    }

    /// The Profile Manager's hidden profiles, renames and camera-body bindings are written to the store's
    /// presets.json while the store holds them, so a new session on the same store has to read them back.
    #[test]
    fn profile_manager_lists_saved_in_the_store_are_read_back_by_the_next_session() {
        let root = temp("profile-lists");
        let (store, lib) = (root.join("store"), root.join("lib"));
        let mut s = Session::new().with_app_store(&store);
        s.open_library(&lib, false).unwrap();
        assert!(s.uses_app_store());
        s.profile_hidden = vec!["lut:hide-me".into()];
        s.profile_edits.names.insert("lut:look".into(), "My look".into());
        s.profile_edits.removed.push("builtin.removed".into());
        s.body_profiles.insert("Canon EOS R5|123".into(), "lut:look".into());
        s.persist().unwrap();
        drop(s);
        let mut s = Session::new().with_app_store(&store);
        s.open_library(&lib, false).unwrap();
        assert_eq!(s.profile_hidden, vec!["lut:hide-me".to_string()]);
        assert_eq!(s.profile_edits.names.get("lut:look").map(String::as_str), Some("My look"));
        assert_eq!(s.profile_edits.removed, vec!["builtin.removed".to_string()]);
        assert_eq!(s.body_profiles.get("Canon EOS R5|123").map(String::as_str), Some("lut:look"));
        // a second library sees the same lists (they are per machine, like the store's other profile lists)
        drop(s);
        let mut s = Session::new().with_app_store(&store);
        s.open_library(root.join("other"), false).unwrap();
        assert_eq!(s.profile_hidden, vec!["lut:hide-me".to_string()]);
        assert_eq!(s.body_profiles.len(), 1);
    }

    fn lut(id: &str, file: &Path) -> LutProfile {
        LutProfile { id: id.into(), name: "Warm".into(), group: "G".into(), file: file.to_string_lossy().into() }
    }

    /// A free file name is probed under the name it is written as ("warm 2" is the file `warm-2.cube`), so a
    /// profile file already there is never replaced.
    #[test]
    fn merging_a_profile_never_overwrites_a_store_file_with_the_next_free_name() {
        let root = temp("free-name");
        let (their, store) = (root.join("their"), root.join("store"));
        std::fs::create_dir_all(&their).unwrap();
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(their.join("warm.cube"), "THEIRS").unwrap();
        std::fs::write(store.join("warm.cube"), "STORE-1").unwrap();
        std::fs::write(store.join("warm-2.cube"), "STORE-2").unwrap();
        let theirs = Content { lut_profiles: vec![lut("lut:warm", &their.join("warm.cube"))], ..Content::default() };
        let mut mine = Content::default();
        let (report, _) = merge_content(&mut mine, theirs, Some(&their), Some(&store));
        assert_eq!(report.profiles, 1, "{:?}", report.problems);
        assert_eq!(std::fs::read_to_string(store.join("warm.cube")).unwrap(), "STORE-1");
        assert_eq!(std::fs::read_to_string(store.join("warm-2.cube")).unwrap(), "STORE-2");
        let landed = mine.lut_profiles.first().map(|p| p.file.clone()).unwrap_or_default();
        assert_eq!(std::fs::read_to_string(&landed).unwrap(), "THEIRS", "{landed}");
    }

    /// `store.useLibrary` keep: a profile file that could not be copied is named in the reply and the profile keeps
    /// pointing where it was (not at a file that was never written).
    #[test]
    fn keeping_a_copy_names_a_profile_file_that_was_not_copied() {
        let root = temp("keep-copy");
        let (store, lib) = (root.join("store"), root.join("lib"));
        let mut s = Session::new().with_app_store(&store);
        s.open_library(&lib, false).unwrap();
        let there = store.join(PROFILES_DIR).join("here.cube");
        let gone = store.join(PROFILES_DIR).join("gone.cube");
        std::fs::create_dir_all(there.parent().unwrap()).unwrap();
        std::fs::write(&there, "LUT_3D_SIZE 2\n").unwrap();
        s.lut_profiles.push(lut("lut:here", &there));
        s.lut_profiles.push(lut("lut:gone", &gone));
        let reply = s.store_use_library(true).unwrap();
        let problems = reply.get("problems").and_then(Value::as_array).cloned().unwrap_or_default();
        assert_eq!(problems.len(), 1, "{reply}");
        assert!(problems[0].as_str().unwrap_or_default().contains("gone.cube"), "{reply}");
        let file_of = |id: &str| s.lut_profiles.iter().find(|p| p.id == id).map(|p| p.file.clone()).unwrap_or_default();
        assert_eq!(file_of("lut:gone"), gone.to_string_lossy(), "a file that was not written is not pointed at");
        assert!(Path::new(&file_of("lut:here")).starts_with(&lib), "the copied file is the library's: {}", file_of("lut:here"));
        assert!(Path::new(&file_of("lut:here")).is_file());
    }

    /// One entry or key this version can't read costs only itself (the file is kept aside and named), not every LUT
    /// profile, preset and habit in the store.
    #[test]
    fn one_unreadable_entry_in_the_store_files_leaves_out_only_that_entry() {
        let root = temp("partial");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let good = serde_json::json!({"id": "user.good", "name": "Good", "group": "Mine", "settings": {}});
        let bad = serde_json::json!({"id": "user.bad", "name": "Bad", "group": "Mine", "settings": {}, "favorite": "yes"});
        std::fs::write(store.join(PRESETS), serde_json::to_vec(&serde_json::json!({"user": [good, bad]})).unwrap()).unwrap();
        let export = serde_json::json!({"name": "Web", "params": {"quality": 80}});
        std::fs::write(
            store.join(SHARED),
            serde_json::to_vec(&serde_json::json!({"version": 1, "exportPresets": [export], "holdView": "yes"})).unwrap(),
        )
        .unwrap();
        let mut s = Session::new().with_app_store(&store);
        assert!(s.presets.iter().any(|p| p.id == "user.good"));
        assert!(!s.presets.iter().any(|p| p.id == "user.bad"));
        assert!(s.export_presets.iter().any(|p| p.name == "Web"), "the readable key is used");
        let warnings = s.take_store_warnings().join("\n");
        assert!(warnings.contains("user.bad") && warnings.contains("holdView"), "{warnings}");
        let kept =
            std::fs::read_dir(&store).unwrap().filter_map(|e| e.ok()).filter(|e| e.file_name().to_string_lossy().contains(".corrupt-")).count();
        assert_eq!(kept, 2, "both files kept aside whole");
    }

    /// A shared.json from a newer format is read as far as it goes and never written over.
    #[test]
    fn a_shared_file_from_a_newer_format_is_not_overwritten() {
        let root = temp("newer");
        let (store, lib) = (root.join("store"), root.join("lib"));
        std::fs::create_dir_all(&store).unwrap();
        let export = serde_json::json!({"name": "Web", "params": {"quality": 80}});
        let body =
            serde_json::to_vec(&serde_json::json!({"version": SHARED_VERSION + 1, "exportPresets": [export], "somethingNew": [1, 2, 3]})).unwrap();
        std::fs::write(store.join(SHARED), &body).unwrap();
        let mut s = Session::new().with_app_store(&store);
        s.open_library(&lib, false).unwrap();
        assert!(s.export_presets.iter().any(|p| p.name == "Web"));
        s.export_presets.push(serde_json::from_value(serde_json::json!({"name": "Print", "params": {}})).unwrap());
        s.persist().unwrap();
        assert_eq!(std::fs::read(store.join(SHARED)).unwrap(), body, "the newer file is untouched");
        let warnings = s.take_store_warnings().join("\n");
        assert!(warnings.contains("newer version"), "{warnings}");
    }

    /// Built-in names and groups a presets.json still carries join the marks like its At Import and hidden lists.
    #[test]
    fn a_store_presets_file_carrying_builtin_names_and_groups_keeps_them() {
        let root = temp("legacy-marks");
        let store = root.join("store");
        std::fs::create_dir_all(&store).unwrap();
        let id = crate::presets::builtin().first().map(|p| p.id.clone()).unwrap_or_default();
        let json = serde_json::json!({"builtinNames": {id.clone(): "Renamed"}, "builtinGroups": {id.clone(): "Moved"}});
        std::fs::write(store.join(PRESETS), serde_json::to_vec(&json).unwrap()).unwrap();
        let s = Session::new().with_app_store(&store);
        assert_eq!(s.preset_builtin_names.get(&id).map(String::as_str), Some("Renamed"));
        assert_eq!(s.preset_builtin_groups.get(&id).map(String::as_str), Some("Moved"));
    }

    /// `store.gatherPresets`: a library whose sources did not all read is not recorded as gathered (the next run tries
    /// again), and backups past the limit are counted in the reply.
    #[test]
    fn gathering_reports_what_it_skipped_and_retries_a_library_that_did_not_read() {
        let root = temp("gather");
        let (store, lib, other) = (root.join("store"), root.join("lib"), root.join("other"));
        let mut s = Session::new().with_app_store(&store);
        s.open_library(&lib, false).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("prefs.json"), "{not json").unwrap();
        for i in 0..MAX_BACKUPS + 3 {
            std::fs::create_dir_all(other.join("Backups").join(format!("b{i:04}"))).unwrap();
        }
        let r = s.gather_presets(std::slice::from_ref(&other), false).unwrap();
        let problems = r["problems"].to_string();
        assert!(problems.contains("older backup(s)") && problems.contains("3 older"), "{problems}");
        let again = s.gather_presets(std::slice::from_ref(&other), false).unwrap();
        assert_eq!(again["libraries"], 1, "a library with an unreadable source is tried again: {again}");
        // one whose sources all read is recorded, and skipped the next time
        std::fs::write(other.join("prefs.json"), "{}").unwrap();
        s.gather_presets(std::slice::from_ref(&other), false).unwrap();
        let third = s.gather_presets(std::slice::from_ref(&other), false).unwrap();
        assert_eq!(third["libraries"], 0, "one whose sources all read is not read again: {third}");
    }
}
