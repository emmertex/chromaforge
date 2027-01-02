//! State changes only via [`Op`]s; [`Catalog::apply`] returns the inverse op (undo/redo, JSON-lines op log, deterministic replay).
//! Format version: [`journal::VERSION`]. Bump on any new [`Op`] or serialized field; newer builds upgrade on open, older builds return [`CatalogError::Newer`].
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub mod advanced_search;
pub mod backup_schedule;
pub mod dates;
#[cfg(not(target_arch = "wasm32"))]
pub mod db;
pub mod embedded_state;
pub mod facets;
#[cfg(any(test, feature = "test-support"))]
pub mod fault;
mod finite;
pub mod folders;
pub mod imports;
pub mod incoming;
mod index;
pub mod journal;
pub mod keywords;
#[cfg(not(target_arch = "wasm32"))]
pub mod legacy;
#[cfg(not(target_arch = "wasm32"))]
pub mod library;
pub mod library_files;
mod lightroom_labels;
pub use lightroom_labels::{is_lightroom_label_name, label_key, names_to_adopt};
#[cfg(not(target_arch = "wasm32"))]
pub mod lineage;
pub mod local;
pub mod lock;
#[cfg(not(target_arch = "wasm32"))]
mod log_writer;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub use log_writer::{LogWriteFault, LogWriteHold, fail_log_writes_under, hold_log_writes_under};
#[cfg(not(target_arch = "wasm32"))]
pub mod manifest;
pub mod model;
pub mod names;
#[cfg(not(target_arch = "wasm32"))]
pub mod restore;
#[cfg(not(target_arch = "wasm32"))]
pub mod restore_apply;
#[cfg(not(target_arch = "wasm32"))]
pub mod restore_caches;
#[cfg(not(target_arch = "wasm32"))]
pub mod restore_journal;
#[cfg(not(target_arch = "wasm32"))]
pub mod restore_lineage;
// Migration progress is reported from the native migration paths (library.rs, upgrade_backup.rs,
// db.rs); on wasm32 nothing starts a migration, so its internals are unreached.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub mod progress;
pub mod query;
pub mod record;
mod record_hash;
pub mod remote;
pub mod rules;
pub mod safe_file;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod sealed;
pub(crate) mod settings_ref;
pub mod stacks;
pub mod store;
pub mod tally;
#[cfg(not(target_arch = "wasm32"))]
pub mod transfer;
#[cfg(not(target_arch = "wasm32"))]
pub mod upgrade_backup;
pub mod vignetting_maps;
pub mod xmp_state;

use std::collections::BTreeMap;
use std::sync::Arc;

pub use dates::{DateRun, GroupBy};
pub use embedded_state::{EmbeddedCategoryState, EmbeddedPrints, EmbeddedProblem, EmbeddedSnapshot, EmbeddedStamp, EmbeddedState};
pub use facets::FacetPick;
pub use folders::{FolderNode, FolderRecord};
pub use imports::{
    AlbumRow, BeforeChunk, BeforeGroup, ChunkNo, ChunkRows, Cursor, ExceptionChunk, ExceptionCounter, ExceptionKind, ExceptionLine, FailKind,
    ImportBegin, ImportChunk, ImportHeader, ImportId, ImportKind, ImportRecord, ImportRefusal, ImportStatus, Packed, Phase, PhotoRow, SourceStamp,
    StackRow, WalStamp,
};
use index::file_path;
pub use index::{file_name_index_key, folder_index_key, photo_folder_index_key};
pub use journal::{Journal, LoadReport, PersistStats, SnapshotPolicy, SnapshotTiming};
pub use keywords::KeywordNode;
use lcc_develop::DevelopSettings;
pub use local::{DEFAULT_FORGET_DAYS, ForgetPlan, LocalRecords, folder_of};
pub use lock::{LibraryLock, LockError, LockOwner};
pub use model::*;
pub use query::{DateGroup, Filter, MatchOp, Person, RatingOp, Sort, SortKey, SourceTerm, Tally, date_groups_from, mix64, valid_month_day};
pub use remote::{PreviewEntry, RemoteIdentity, RemoteKey, RemoteTable, SyncState};
pub use rules::{Match, Rule, RuleSet};
use serde::{Deserialize, Serialize};
pub use stacks::StackTop;
pub use store::{FsStore, MemStore, Store};
pub use vignetting_maps::{ReferenceState, VignettingMapRecord, reference_photo};
pub use xmp_state::{SidecarStat, XmpStamp, XmpStatus};

/// Whether an I/O error of this kind means there is no room to write: the drive is full, or the account's share of it is.
/// The one rule for every writer, so that the same condition is not "drive full" in one place and another failure elsewhere.
pub fn is_drive_full(kind: std::io::ErrorKind) -> bool {
    matches!(kind, std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded)
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum CatalogError {
    #[error("no such photo {0:?}")]
    NoPhoto(PhotoId),
    #[error("no such collection {0:?}")]
    NoAlbum(AlbumId),
    #[error("no such stack {0:?}")]
    NoStack(StackId),
    #[error("invalid: {0}")]
    Invalid(String),
    /// Keyword already exists; moving/renaming onto it would merge.
    #[error("there is a keyword “{0}” already")]
    KeywordExists(String),
    #[error("corrupt catalog data: {0}")]
    Corrupt(String),
    #[error("catalog storage: {0}")]
    Io(String),
    /// The drive is full. Told by the I/O error's kind ([`is_drive_full`]), never by its text.
    #[error("catalog storage: the drive is full ({0})")]
    StorageFull(String),
    /// A catalog in memory that an internal error left half changed ([`Catalog::is_suspect`]) is not written to the
    /// store, the log, a sidecar or a replica. Nothing was written.
    #[error("the catalog in memory is not whole after an internal error, so it was not saved")]
    Suspect,
    /// An op of the import journal was refused ([`imports`]); nothing changed.
    #[error("import journal: {0}")]
    Import(ImportRefusal),
    /// Written by a newer app version; nothing read or modified.
    #[error("this catalog was written by a newer version of the app ({0}); update the app to open it. The catalog was left unchanged.")]
    Newer(String),
    /// Written by another app; nothing read or modified.
    #[error("this catalog was made by another app ({0}); it can't be opened here. It was left unchanged.")]
    Foreign(String),
    /// A restore of the library was begun and did not finish (or its record can't be read): the folder is half restored and
    /// is not opened until the restore is finished or rolled back ([`restore_apply::pending_restore`]).
    #[error("{0}")]
    RestorePending(String),
}

pub type Result<T> = std::result::Result<T, CatalogError>;

pub const HISTORY_LIMIT: usize = 200;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Op {
    AddPhoto {
        photo: Box<Photo>,
    },
    RemovePhoto {
        id: PhotoId,
    },
    SetRating {
        id: PhotoId,
        rating: u8,
    },
    SetFlag {
        id: PhotoId,
        flag: Flag,
    },
    SetLabel {
        id: PhotoId,
        label: Option<ColorLabel>,
    },
    SetDevelop {
        id: PhotoId,
        settings: Arc<DevelopSettings>,
        label: String,
        edited: Option<String>,
    },
    SetMeta {
        id: PhotoId,
        meta: Box<Meta>,
    },
    SetDeleted {
        id: PhotoId,
        deleted: bool,
    },
    /// Browsed-only (`true`) or in library.
    SetLocal {
        id: PhotoId,
        local: bool,
    },
    SetVersions {
        id: PhotoId,
        versions: Vec<Version>,
    },
    SetHistory {
        id: PhotoId,
        history: Vec<HistoryStep>,
    },
    /// Append one History entry (drops oldest beyond [`HISTORY_LIMIT`]); cheaper than `SetHistory` in op log.
    PushHistory {
        id: PhotoId,
        step: HistoryStep,
    },
    /// Before-view settings (`None` = import state). Format v16.
    SetBefore {
        id: PhotoId,
        #[serde(default)]
        before: Option<Arc<DevelopSettings>>,
    },
    /// Last export timestamp (`None` = never/reset). Format v17.
    SetExported {
        id: PhotoId,
        #[serde(default)]
        exported: Option<String>,
    },
    /// Pixel-shift merge sources (`None` = not a merge/cleared). Format v19.
    SetMergeSources {
        id: PhotoId,
        #[serde(default)]
        sources: Option<Box<MergeSources>>,
    },
    /// Companion JPEG path for raw (`None` = none/cleared). Format v23.
    SetCompanion {
        id: PhotoId,
        #[serde(default)]
        companion: Option<String>,
    },
    /// Move History cursor without changing steps.
    SetHistoryCursor {
        id: PhotoId,
        #[serde(default)]
        cursor: Option<usize>,
    },
    AddAlbum {
        album: Album,
    },
    /// Removes a collection. The smart albums that test it are left as they are: "in it" is then no for every photo,
    /// and "isn't in it" is unknown, not yes ([`RuleSet::matches`]), so "rated 3+ and not in Excluded" lists nothing
    /// instead of the photos Excluded held. Undo brings the collection back, and with it what they list. The removal
    /// is never refused for them, so that an undo, a replayed log and the commands that remove several collections at
    /// once end the same way.
    RemoveAlbum {
        id: AlbumId,
    },
    RenameAlbum {
        id: AlbumId,
        name: String,
    },
    MoveAlbum {
        id: AlbumId,
        parent: Option<AlbumId>,
    },
    /// Sibling order (`None` = by name). Format v3.
    SetAlbumOrder {
        id: AlbumId,
        order: Option<u32>,
    },
    /// Colour label (`None` takes it off). Format v37.
    SetAlbumLabel {
        id: AlbumId,
        label: Option<ColorLabel>,
    },
    SetAlbumPhotos {
        id: AlbumId,
        photos: Vec<PhotoId>,
    },
    /// Custom Order (`empty` clears; non-members/dupes dropped). Format v9.
    SetAlbumPhotoOrder {
        id: AlbumId,
        order: Vec<PhotoId>,
    },
    SetAlbumCover {
        id: AlbumId,
        cover: Option<PhotoId>,
    },
    /// Saved-creation layout. Format v7.
    SetAlbumCreation {
        id: AlbumId,
        creation: Option<Creation>,
    },
    SetAlbumRules {
        id: AlbumId,
        rules: Box<Filter>,
    },
    AddStack {
        stack: Stack,
    },
    RemoveStack {
        id: StackId,
    },
    /// `photos[0]` = top.
    SetStack {
        id: StackId,
        photos: Vec<PhotoId>,
        collapsed: bool,
    },
    /// ISO 8601 local time (`None` = unknown).
    SetCaptured {
        id: PhotoId,
        captured: Option<String>,
    },
    SetAnalysis {
        id: PhotoId,
        analysis: Option<crate::Analysis>,
    },
    SetCullReport {
        id: PhotoId,
        report: Option<Box<crate::CullReport>>,
    },
    SetFile {
        id: PhotoId,
        file_name: String,
        source: Source,
    },
    /// Point photo at moved/renamed file; undo/redo never move files.
    Relink {
        id: PhotoId,
        file_name: String,
        source: Source,
        /// Set when format also changes (Convert to DNG).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<String>,
    },
    /// Update file metadata after Reload.
    SetContent {
        id: PhotoId,
        width: u32,
        height: u32,
        file_size: u64,
        #[serde(default)]
        content_hash: Option<String>,
        /// Embedded-preview-only reason (`None` = decodes).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview_only: Option<String>,
        /// App version that decided `preview_only`. Format v12.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        preview_checked: String,
    },
    SetEmbeddedLens {
        id: PhotoId,
        lens: Option<Box<lcc_develop::EmbeddedLens>>,
    },
    /// Raw sensor noise measured by a decode (`Photo::sensor_noise`); bookkeeping only, not an undo step. Format v30.
    SetSensorNoise {
        id: PhotoId,
        noise: Option<SensorNoiseRecord>,
    },
    /// Raw as-shot WB (Kelvin, tint) from decode/Reload; bookkeeping only.
    SetAsShotWb {
        id: PhotoId,
        wb: Option<(f64, f64)>,
    },
    /// Probed video facts, trim, poster. Format v10.
    SetVideoMeta {
        id: PhotoId,
        meta: Option<VideoMeta>,
    },
    /// Video trim in seconds (`trim_out: None` = end); requires [`Photo::video`]. Format v10.
    SetVideoTrim {
        id: PhotoId,
        trim_in: f64,
        trim_out: Option<f64>,
    },
    /// Video poster time (`None` = 10% in). Format v10.
    SetVideoPoster {
        id: PhotoId,
        time: Option<f64>,
    },
    /// Colour label display name (`None` = default).
    SetLabelName {
        label: ColorLabel,
        name: Option<String>,
    },
    /// Last-browsed ISO 8601 time for Local folder (`None` = forget); not an undo step.
    SetBrowsed {
        folder: String,
        at: Option<String>,
    },
    /// Update media kind/format when backing file changes (e.g. Immich link -> raw). Format v4.
    SetKind {
        id: PhotoId,
        kind: MediaKind,
        format: String,
    },
    /// Original file SHA-1 (40 hex digits). Format v4.
    SetSha1 {
        id: PhotoId,
        sha1: Option<String>,
    },
    /// Last XMP read/write state. Format v4.
    SetXmpStamp {
        id: PhotoId,
        stamp: Option<xmp_state::XmpStamp>,
    },
    /// The embedded-metadata sync baseline (issue #2258); bookkeeping, not an undo step of its own. Format v34.
    SetEmbeddedStamp {
        id: PhotoId,
        stamp: Option<embedded_state::EmbeddedStamp>,
    },
    /// The app wrote metadata into the photo's file ([`Photo::rewritten`]); bookkeeping that goes with a
    /// [`Op::SetContent`]. Format v34.
    SetRewritten {
        id: PhotoId,
        rewritten: Option<Box<Rewritten>>,
    },
    /// Link/unlink remote asset (`record: Some` replaces account link). Format v4.
    SetRemote {
        photo: PhotoId,
        service: String,
        account_id: String,
        record: Option<Box<RemoteIdentity>>,
    },
    /// Preview index entry (`None` = no preview); not an undo step. Format v4.
    SetPreview {
        id: PhotoId,
        entry: Option<PreviewEntry>,
    },
    /// Add/update/remove keyword in library list (`None` removes from list; photos keep it). Format v5.
    SetKeyword {
        path: String,
        info: Option<keywords::KeywordInfo>,
    },
    /// Folder metadata under [`query::folder_key`] (`None` or empty = clear).
    SetFolderRecord {
        folder: String,
        record: Option<FolderRecord>,
    },
    /// Map saved location by name (case-insensitive; `None` = delete). Format v6.
    SetSavedLocation {
        name: String,
        location: Option<lcc_geo::SavedLocation>,
    },
    /// Undo applies inverses in reverse.
    Batch {
        ops: Vec<Op>,
    },
    /// Append-only vignetting map; no-op if id exists, inverse is empty batch. Format v18.
    AddVignettingMap {
        id: lcc_develop::VignettingMapId,
        record: Box<VignettingMapRecord>,
    },
    /// Withdraw/restore vignetting map reference (existing users keep it). Format v18.
    SetVignettingMapState {
        id: lcc_develop::VignettingMapId,
        withdrawn: bool,
    },
    /// A streamed import's chunk: its rows, before-images and exceptions, and where the import stands after it. Never
    /// logged (its chunk's checkpoint writes it) and never an undo step; its inverse is [`Op::ImportUnchunk`]. Format v33.
    ImportChunk {
        chunk: Box<ImportChunk>,
    },
    /// The inverse of [`Op::ImportChunk`], for a batch's rollback only (`header: None` removes the record the chunk
    /// created). Never logged. Format v33.
    ImportUnchunk {
        import: ImportId,
        header: Option<Arc<ImportHeader>>,
        chunk: Option<ChunkNo>,
    },
    /// An import's status. `Complete` and `Forgotten` also drop its before-images and exceptions: applied alone, never
    /// logged, no inverse, refused in a batch. Format v33.
    ImportStatus {
        import: ImportId,
        status: ImportStatus,
    },
    /// Removes an import's record: applied alone, never logged, no inverse, refused in a batch. Format v33.
    ImportDrop {
        import: ImportId,
    },
}

/// A catalog's names of the colour labels ([`Catalog::label_names`]), which mean what they do there.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LabelNames(BTreeMap<ColorLabel, String>);

impl LabelNames {
    /// The catalog's own names; a colour without one keeps its English name.
    pub fn new(names: impl IntoIterator<Item = (ColorLabel, String)>) -> LabelNames {
        LabelNames(names.into_iter().collect())
    }
    /// The own name of a colour: [`Catalog::custom_label_name`].
    pub fn custom(&self, l: ColorLabel) -> Option<&str> {
        self.0.get(&l).map(String::as_str)
    }
    /// [`Catalog::label_name`].
    pub fn name(&self, l: ColorLabel) -> String {
        label_name_in(&self.0, l)
    }
    /// [`Catalog::label_from_file`].
    pub fn label(&self, name: &str) -> Option<ColorLabel> {
        label_from_file_in(&self.0, name)
    }
    /// [`Catalog::keeps_label_name`].
    pub fn keeps(&self, name: &str, label: ColorLabel) -> bool {
        keeps_label_name_in(&self.0, name, label)
    }
}

fn label_name_in(custom: &BTreeMap<ColorLabel, String>, l: ColorLabel) -> String {
    custom.get(&l).cloned().unwrap_or_else(|| format!("{l:?}"))
}

fn label_from_name_in(custom: &BTreeMap<ColorLabel, String>, name: &str) -> Option<ColorLabel> {
    let name = name.trim();
    // any case, accents included (Été / été), as rules compare names
    let name_lower = name.to_lowercase();
    custom.iter().find(|(_, n)| n.trim().to_lowercase() == name_lower).map(|(l, _)| *l).or_else(|| ColorLabel::parse(name))
}

fn label_from_file_in(custom: &BTreeMap<ColorLabel, String>, name: &str) -> Option<ColorLabel> {
    label_from_name_in(custom, name).or_else(|| lightroom_labels::default_label(name))
}

fn keeps_label_name_in(custom: &BTreeMap<ColorLabel, String>, name: &str, label: ColorLabel) -> bool {
    !custom.contains_key(&label) && label_from_name_in(custom, name).is_none() && lightroom_labels::default_label(name) == Some(label)
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    photos: BTreeMap<PhotoId, Arc<Photo>>,
    albums: BTreeMap<AlbumId, Album>,
    next_photo: u64,
    next_album: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    stacks: BTreeMap<StackId, Stack>,
    #[serde(default)]
    next_stack: u64,
    /// Custom colour label names.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    label_names: BTreeMap<ColorLabel, String>,
    /// When each Local folder was last browsed (folder path → ISO 8601), see [`local`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    browsed: BTreeMap<String, String>,
    /// Links to assets on remote services (see [`remote`]).
    #[serde(default, skip_serializing_if = "RemoteTable::is_empty")]
    remote: RemoteTable,
    /// The previews index.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    previews: BTreeMap<PhotoId, PreviewEntry>,
    /// Keywords listed on their own or given attributes, by lower-case path (see [`keywords`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keyword_list: BTreeMap<String, keywords::ListedKeyword>,
    /// What the library keeps about its folders (folder identity → record), see [`folders`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    folder_records: BTreeMap<String, FolderRecord>,
    /// The Map module's saved locations, by lower-case name (format version 6).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    saved_locations: BTreeMap<String, lcc_geo::SavedLocation>,
    /// Flat-field maps by id, each once ([`vignetting_maps`]; format version 18). Append-only.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty", deserialize_with = "vignetting_maps::de_table")]
    vignetting_maps: BTreeMap<lcc_develop::VignettingMapId, Arc<VignettingMapRecord>>,
    /// Increments on every applied op, and when a batch fails and its rollback cannot undo it whole (the catalog
    /// changed, so what is keyed by the revision is out of date).
    #[serde(skip)]
    pub revision: u64,
    /// Whole-catalog sort orders kept between queries (see [`query::SortCache`]).
    #[serde(skip)]
    sort_cache: query::SortCache,
    /// How smart albums' rules were read for a pass, kept per revision ([`query::PreparedCache`]).
    #[serde(skip)]
    prepared: query::PreparedCache,
    /// Which photos the latest ops touched ([`Catalog::touched_since`]).
    #[serde(skip)]
    changes: Changes,
    /// Lookups derived from the above (never saved), see [`index`].
    #[serde(skip)]
    index: index::Indexes,
    /// The photos that have a smart preview on disk, as the engine last listed them (never saved; empty until it
    /// does), for the Has Smart Preview rule.
    #[serde(skip)]
    smart_previews: SmartPreviewSet,
    /// The names of the publish services, by service id, as the engine last listed them (never saved; empty until it
    /// does), for the Published Via rule: the names live in `publish.json`, which the catalog never reads.
    #[serde(skip)]
    publish_services: PublishServiceNames,
    /// Whether an apply left the records half changed ([`Catalog::is_suspect`]). Never saved.
    #[serde(skip)]
    suspect: Suspect,
    /// The journal of streamed imports ([`imports`]; format version 33). Kept in the store's own tables, not in the JSON
    /// form of a catalog (only a library in a folder has any).
    #[serde(skip)]
    imports: BTreeMap<ImportId, Arc<ImportRecord>>,
    /// The imports found damaged when the library was opened ([`Catalog::import_is_damaged`]). Never saved.
    #[serde(skip)]
    damaged_imports: imports::DamagedImports,
}

/// The two ways a catalog in memory stops being whole ([`Catalog::is_suspect`]). Compares equal whatever it holds, like
/// [`Changes`]: two catalogs are the same catalog whatever each remembers of how it got there. Carried by `Clone`: a copy
/// of a half-changed catalog is half changed.
#[derive(Clone, Copy, Debug, Default)]
struct Suspect {
    /// An apply is under way, or was left under way by a panic: set before the op is applied and cleared after, so a panic
    /// (caught by whoever runs the command) leaves it set.
    applying: bool,
    /// A batch failed and the rollback of what it had applied failed too: some of its ops stayed.
    torn_seen: bool,
}

impl PartialEq for Suspect {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// [`Catalog::set_publish_services`]'s names. Compares equal whatever it holds, like [`SmartPreviewSet`].
#[derive(Clone, Debug, Default)]
struct PublishServiceNames(Arc<BTreeMap<String, String>>);

impl PartialEq for PublishServiceNames {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// [`Catalog::set_smart_previews`]'s photos. Compares equal whatever it holds, like [`index::Indexes`]: it is
/// what the disk holds, not part of the library.
#[derive(Clone, Debug, Default)]
struct SmartPreviewSet(Arc<std::collections::HashSet<PhotoId>>);

impl PartialEq for SmartPreviewSet {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

/// What of a photo an op changed: enough to tell which tallies of the library an edit leaves as they were (a
/// rating changes no folder's count; a slider changes none at all).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Aspects(u16);

impl Aspects {
    pub const NONE: Aspects = Aspects(0);
    pub const RATING: Aspects = Aspects(1);
    pub const FLAG: Aspects = Aspects(1 << 1);
    pub const LABEL: Aspects = Aspects(1 << 2);
    /// Develop settings, versions and history (and a video's trim and poster).
    pub const DEVELOP: Aspects = Aspects(1 << 3);
    /// Title, caption, keywords, people, place and the rest of the metadata (and what remote services and the
    /// sidecar know of the photo, plug-in fields).
    pub const META: Aspects = Aspects(1 << 4);
    pub const CAPTURED: Aspects = Aspects(1 << 5);
    /// Where its file is (and what the file is: its hash, its preview).
    pub const FILE: Aspects = Aspects(1 << 6);
    pub const ANALYSIS: Aspects = Aspects(1 << 7);
    /// Whether it is in the library at all: added, removed, deleted, restored, taken in from Local.
    pub const PRESENCE: Aspects = Aspects(1 << 8);
    /// The keyword list (keywords on their own and their attributes): of no photo, and read by no rule, filter or
    /// sort, only by what lists keywords (the keyword tree, export names).
    pub const KEYWORD_LIST: Aspects = Aspects(1 << 9);
    /// Everything: the photo may count differently for any tally.
    pub const ALL: Aspects = Aspects(u16::MAX);

    pub const fn with(self, other: Aspects) -> Aspects {
        Aspects(self.0 | other.0)
    }

    /// Whether any of `other` is among these.
    pub const fn any_of(self, other: Aspects) -> bool {
        self.0 & other.0 != 0
    }
}

/// The most photos remembered as touched; older changes are then answered with "anything may have changed".
const MAX_TOUCHED: usize = 8192;

/// A short memory of what the latest ops changed, so that what is derived from the catalog (the grid's list) can
/// follow a small edit without being worked out again from every photo.
#[derive(Clone, Debug, Default)]
struct Changes {
    /// The photos ops changed, each with the revision the op made and what of the photo it changed. Oldest first.
    touched: std::collections::VecDeque<(u64, PhotoId, Aspects)>,
    /// What the op being applied changes of its photo.
    now: Aspects,
    /// The latest revision made by an op that changed more than photos of its own (an album, a stack…): what it
    /// changed for which photos is not known.
    broad: u64,
    /// The same, leaving out the ops that only change albums (what is in them, their names, order or rules).
    beyond_albums: u64,
    /// The latest revision made by an op that changed the keyword list ([`Aspects::KEYWORD_LIST`]).
    keyword_list: u64,
    /// The latest revision made by an op that gave a photo that is there another file.
    files: u64,
    /// Changes up to this revision are no longer all in `touched`.
    floor: u64,
    /// The revision the last op recorded here made. When the catalog's revision is another, it was set from
    /// outside (a library just loaded takes a range of its own, so that nothing kept from another library is
    /// taken for this one's): nothing is known of how the catalog got to where it is.
    seen: u64,
    /// A batch that failed could not be rolled back whole: what it changed stays, so what it noted must too.
    torn: bool,
}

impl PartialEq for Changes {
    /// Two catalogs are the same catalog whatever each remembers of how it got there.
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Catalog {
    /// The Map module's saved locations, by name.
    pub fn saved_locations(&self) -> impl Iterator<Item = &lcc_geo::SavedLocation> {
        self.saved_locations.values()
    }

    pub fn saved_location(&self, name: &str) -> Option<&lcc_geo::SavedLocation> {
        self.saved_locations.get(&name.trim().to_lowercase())
    }

    /// Is a photo position inside a private saved location (its location is left out on export)?
    pub fn is_private_location(&self, gps: (f64, f64)) -> bool {
        self.saved_locations.values().any(|l| l.private && l.contains(lcc_geo::LatLon::new(gps.0, gps.1)))
    }

    pub fn new() -> Catalog {
        Catalog { next_photo: 1, next_album: 1, next_stack: 1, ..Default::default() }
    }

    // ---- ids

    /// The id the next photo gets: every photo id given out so far is below it.
    pub fn next_photo_id(&self) -> u64 {
        self.next_photo
    }

    pub fn alloc_photo_id(&mut self) -> PhotoId {
        let id = PhotoId(self.next_photo.max(1));
        self.next_photo = id.0.saturating_add(1);
        id
    }
    pub fn alloc_album_id(&mut self) -> AlbumId {
        let id = AlbumId(self.next_album.max(1));
        self.next_album = id.0.saturating_add(1);
        id
    }
    pub fn alloc_stack_id(&mut self) -> StackId {
        let id = StackId(self.next_stack.max(1));
        self.next_stack = id.0.saturating_add(1);
        id
    }

    // ---- reads

    pub fn photo(&self, id: PhotoId) -> Option<&Arc<Photo>> {
        self.photos.get(&id)
    }
    /// The vignetting map stored under `id`.
    pub fn vignetting_map(&self, id: &lcc_develop::VignettingMapId) -> Option<&Arc<VignettingMapRecord>> {
        self.vignetting_maps.get(id)
    }

    /// Every vignetting map in the catalog, by id.
    pub fn vignetting_maps(&self) -> impl Iterator<Item = (&lcc_develop::VignettingMapId, &Arc<VignettingMapRecord>)> {
        self.vignetting_maps.iter()
    }

    pub fn photos(&self) -> impl Iterator<Item = &Arc<Photo>> {
        self.photos.values()
    }
    /// The photos from id `from` on, in id order: a walk over a large library a stretch at a time.
    pub fn photos_from(&self, from: PhotoId) -> impl Iterator<Item = &Arc<Photo>> {
        self.photos.range(from..).map(|(_, p)| p)
    }
    pub fn len(&self) -> usize {
        self.photos.len()
    }
    pub fn is_empty(&self) -> bool {
        self.photos.is_empty()
    }
    /// Every remote link (see [`remote`]).
    pub fn remote_links(&self) -> &RemoteTable {
        &self.remote
    }
    /// A photo's remote links.
    pub fn remote_of(&self, id: PhotoId) -> impl Iterator<Item = &RemoteIdentity> {
        self.remote.of_photo(id)
    }
    /// The photo linked to a remote asset.
    pub fn photo_of_remote(&self, service: &str, account_id: &str, remote_id: &str) -> Option<PhotoId> {
        self.remote.photo_of(service, account_id, remote_id)
    }
    /// The op that links (or relinks) a photo to a remote asset.
    pub fn link_remote_op(r: RemoteIdentity) -> Op {
        Op::SetRemote { photo: r.photo_id, service: r.service.clone(), account_id: r.account_id.clone(), record: Some(Box::new(r)) }
    }
    /// The previews index entry of a photo.
    pub fn preview_entry(&self, id: PhotoId) -> Option<&PreviewEntry> {
        self.previews.get(&id)
    }
    /// Photos with a given SHA-1 (hex, any case).
    pub fn photos_with_sha1(&self, sha1: &str) -> Vec<PhotoId> {
        self.photos.values().filter(|p| p.sha1.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(sha1))).map(|p| p.id).collect()
    }
    pub fn album(&self, id: AlbumId) -> Option<&Album> {
        self.albums.get(&id)
    }
    pub fn albums(&self) -> impl Iterator<Item = &Album> {
        self.albums.values()
    }
    /// The albums and folders directly inside `parent` (`None`: the top level), in the order the
    /// sidebar lists them: folders first, then by their place if the user ordered them (those
    /// without one after, by name), else by name.
    pub fn album_children(&self, parent: Option<AlbumId>) -> Vec<&Album> {
        let mut kids: Vec<&Album> = self.albums.values().filter(|a| a.parent == parent).collect();
        kids.sort_by_cached_key(|a| album_order_key(a));
        kids
    }
    /// [`Self::album_children`] of every folder (and of the top level, under `None`) in one pass:
    /// what a tree view that draws all of them wants each frame.
    pub fn album_children_by_parent(&self) -> std::collections::HashMap<Option<AlbumId>, Vec<&Album>> {
        let mut map: std::collections::HashMap<Option<AlbumId>, Vec<&Album>> = std::collections::HashMap::new();
        for a in self.albums.values() {
            map.entry(a.parent).or_default().push(a);
        }
        map.values_mut().for_each(|kids| kids.sort_by_cached_key(|a| album_order_key(a)));
        map
    }
    /// Whether anything inside `parent` has a place of its own (the folder is ordered by hand).
    pub fn album_children_are_ordered(&self, parent: Option<AlbumId>) -> bool {
        self.albums.values().any(|a| a.parent == parent && a.order.is_some())
    }
    /// The Quick Collection, once something was added to it.
    pub fn quick_collection(&self) -> Option<AlbumId> {
        self.albums.values().find(|a| a.quick).map(|a| a.id)
    }

    /// Albums (regular and smart) that contain the photo.
    pub fn albums_of(&self, id: PhotoId) -> Vec<AlbumId> {
        let Some(p) = self.photos.get(&id) else { return Vec::new() };
        self.albums.values().filter(|a| !a.folder && self.album_contains(a.id, p)).map(|a| a.id).collect()
    }

    /// The collections inside folder `id`, at any depth (not the folders themselves), worked out
    /// for every folder on first use and kept until an album comes, goes, moves or gets other rules. A saved loop of
    /// parents ends the walk: each folder is visited once, and the depth is bounded.
    fn folder_collections(&self, id: AlbumId) -> &[AlbumId] {
        const MAX_DEPTH: usize = 64;
        let all = self.index.folder_collections.get_or_init(|| {
            let mut kids: std::collections::HashMap<AlbumId, Vec<&Album>> = std::collections::HashMap::new();
            for a in self.albums.values() {
                if let Some(p) = a.parent {
                    kids.entry(p).or_default().push(a);
                }
            }
            let mut all = std::collections::HashMap::new();
            for f in self.albums.values().filter(|a| a.folder) {
                let mut seen: std::collections::HashSet<AlbumId> = std::collections::HashSet::from([f.id]);
                let mut out = Vec::new();
                let mut level = vec![f.id];
                for _ in 0..MAX_DEPTH {
                    let mut next = Vec::new();
                    for a in level.iter().filter_map(|l| kids.get(l)).flatten() {
                        if !seen.insert(a.id) {
                            continue;
                        }
                        if a.folder {
                            next.push(a.id);
                        } else {
                            out.push(a.id);
                        }
                    }
                    if next.is_empty() {
                        break;
                    }
                    level = next;
                }
                out.sort_unstable();
                all.insert(f.id, out);
            }
            all
        });
        all.get(&id).map_or(&[], Vec::as_slice)
    }

    /// Whether album `id` contains `p` (a smart album evaluates its rules; deleted photos are in
    /// no smart album; a collection set holds what the collections inside it hold, at any depth).
    pub fn album_contains(&self, id: AlbumId, p: &Photo) -> bool {
        self.album_test(id)(p)
    }

    /// [`Catalog::album_contains`] asked once for many photos: the smart album's rules are read once, here (and kept
    /// for the revision, so asking for one photo after another does not read them again).
    pub(crate) fn album_test(&self, id: AlbumId) -> impl Fn(&Photo) -> bool + '_ {
        let smart = match self.albums.get(&id) {
            Some(Album { smart: Some(rules), .. }) => {
                // (what is read inside an evaluation counts from the depth it is at: that reading is not kept)
                let prepared = if rules::evaluating_depth() == 0 {
                    self.prepared.get((self.revision, rules::numeric_fields_generation()), id, || rules.prepare_album_one(self))
                } else {
                    std::sync::Arc::new(rules.prepare_album_one(self))
                };
                Some((&**rules, prepared))
            }
            _ => None,
        };
        move |p| match &smart {
            Some((rules, prepared)) => self.smart_album_has(id, rules, prepared, p),
            None => self.album_contains_nested(id, p),
        }
    }

    /// [`Catalog::album_contains`] for the Album rule of a rule set whose rules were read as a whole already
    /// ([`rules::Walk`] looks through the smart albums they test, and reads the ones that can't be read as a whole
    /// apart): a smart album here is one that can be.
    pub(crate) fn album_contains_nested(&self, id: AlbumId, p: &Photo) -> bool {
        match self.albums.get(&id) {
            Some(Album { smart: Some(rules), .. }) => self.smart_album_has(id, rules, &rules.prepare_nested(), p),
            // a folder (a collection set) holds what its collections hold, at any depth
            Some(a) if a.folder => self.folder_collections(a.id).iter().any(|c| self.album_contains(*c, p)),
            Some(a) => self.album_lists(a.id, p.id),
            None => false,
        }
    }

    /// Whether smart album `id`, which can't be read as a whole, lists `p` (its rules answered in three values; only
    /// a yes lists). `nested` has the filters of such albums, prepared with the rules that test them.
    pub(crate) fn member_of_unreadable(&self, id: AlbumId, p: &Photo, nested: &rules::Nested) -> bool {
        let (Some(Album { smart: Some(filter), .. }), Some(prepared)) = (self.albums.get(&id), nested.get(&id)) else { return false };
        // (through the same memo as a readable album: an album tested twice by each of many albums is asked once)
        !p.deleted && rules::smart_album_holds(id, p.id, || filter.matches_in_with(p, self, prepared, nested))
    }

    /// Whether smart album `id` with `rules` (as [`Filter::prepare`]d) holds `p`.
    fn smart_album_has(&self, id: AlbumId, rules: &Filter, prepared: &query::Prepared, p: &Photo) -> bool {
        // guarded: a smart album testing smart albums can't loop or recurse without end
        !p.deleted && rules::smart_album_holds(id, p.id, || rules.matches_in(p, self, prepared))
    }

    /// Whether smart album `from` tests `to`, directly or through the smart albums it tests (the
    /// rules of `from` would then change when those of `to` do). Loops in saved rules end the
    /// search, they don't repeat it.
    pub fn album_reaches(&self, from: AlbumId, to: AlbumId) -> bool {
        let mut seen: std::collections::HashSet<AlbumId> = std::collections::HashSet::new();
        let mut next = vec![from];
        while let Some(a) = next.pop() {
            if !seen.insert(a) {
                continue;
            }
            let tested = self.albums.get(&a).and_then(|al| al.smart.as_deref()).map(Filter::albums_tested).unwrap_or_default();
            if tested.contains(&to) {
                return true;
            }
            next.extend(tested);
        }
        false
    }

    /// What is wrong with a saved smart album's rules now (`RuleSet::check`, after
    /// `RuleSet::upgrade`): typically a rule testing an album that has since been deleted. Empty
    /// for a sound smart album, a plain album or no album.
    pub fn smart_album_problems(&self, id: AlbumId) -> Vec<rules::Problem> {
        let Some(filter) = self.albums.get(&id).and_then(|a| a.smart.as_deref()) else { return Vec::new() };
        let mut out: Vec<rules::Problem> = self.album_filter_problem(filter, Some(id)).into_iter().collect();
        if let Some(message) = filter.memories_problem() {
            out.push(rules::Problem { path: Vec::new(), field: None, issue: rules::Issue::BadMemoriesDay, message: message.into() });
        }
        if let Some(mut rules) = filter.rule_set.clone() {
            rules.upgrade();
            out.extend(rules.check_for(self, Some(id)));
        }
        // a smart collection one of its rules tests that needs fixing makes this one list less than it was meant to:
        // said at that rule, unless the rule already has a problem of its own. (A collection filter on a smart
        // collection is refused when it is saved, so only the rules are looked at.)
        let mut nested = Vec::new();
        if let Some(mut rules) = filter.rule_set.clone() {
            rules.upgrade();
            nested.extend(rules.nested_problems(self));
        }
        let fresh: Vec<rules::Problem> = nested.into_iter().filter(|n| !out.iter().any(|p| p.path == n.path && p.field == n.field)).collect();
        out.extend(fresh);
        out
    }

    /// Whether smart album `id`, or a smart album it tests (to the depth [`rules::MAX_ALBUM_DEPTH`] allows), has
    /// something wrong with its own rules: [`Catalog::smart_album_problems`] without the problems that come from the
    /// albums it tests. A loop ends the walk (the album that closes it is reported on its own).
    pub(crate) fn smart_album_needs_fixing(&self, id: AlbumId) -> bool {
        let mut seen: std::collections::HashSet<AlbumId> = std::collections::HashSet::new();
        let mut level = vec![id];
        for _ in 0..=rules::MAX_ALBUM_DEPTH {
            let mut next = Vec::new();
            for a in level {
                if !seen.insert(a) {
                    continue;
                }
                let Some(filter) = self.albums.get(&a).and_then(|al| al.smart.as_deref()) else { continue };
                let mut own = self.album_filter_problem(filter, Some(a)).is_some() || filter.memories_problem().is_some();
                if !own && let Some(mut rules) = filter.rule_set.clone() {
                    rules.upgrade();
                    own = !rules.check_for(self, Some(a)).is_empty();
                }
                if own {
                    return true;
                }
                next.extend(filter.albums_tested());
            }
            if next.is_empty() {
                break;
            }
            level = next;
        }
        false
    }

    /// What is wrong with `filter`'s own album field (not its rules): it names an album that is
    /// gone (a view of an album, saved as a smart album, after that album was deleted), or, for
    /// smart album `owner`, itself or an album that leads back to it.
    pub fn album_filter_problem(&self, filter: &Filter, owner: Option<AlbumId>) -> Option<rules::Problem> {
        let a = filter.album?;
        let problem = |issue, message| rules::Problem { path: Vec::new(), field: Some("album".into()), issue, message };
        if !self.albums.contains_key(&a) {
            return Some(problem(rules::Issue::NoSuchAlbum, format!("its collection filter names collection {}, which is gone", a.0)));
        }
        let owner = owner?;
        (a == owner || self.album_reaches(a, owner)).then(|| {
            problem(rules::Issue::AlbumLoop, format!("its collection filter (collection {}) would make this collection include itself", a.0))
        })
    }

    /// The photos a smart album with `filter` as its rules would hold (deleted ones left out), without making the
    /// album: what [`Catalog::album_photos`] lists for it once made. Rules no album holds yet can't be tested by
    /// another album, so they need no guard against a loop through themselves.
    pub fn smart_photos(&self, filter: &Filter) -> Vec<PhotoId> {
        let prepared = filter.prepare_album(self);
        self.photos.values().filter(|p| !p.deleted && filter.matches_in(p, self, &prepared)).map(|p| p.id).collect()
    }

    /// The photos of an album: the stored list, or a smart album's current matches (id order).
    pub fn album_photos(&self, id: AlbumId) -> Vec<PhotoId> {
        match self.albums.get(&id) {
            Some(Album { smart: Some(rules), .. }) => {
                let prepared = rules.prepare_album(self);
                self.photos.values().filter(|p| self.smart_album_has(id, rules, &prepared, p)).map(|p| p.id).collect()
            }
            Some(a) if a.folder => {
                // each photo once, in id order
                let held: std::collections::BTreeSet<PhotoId> = self.folder_collections(a.id).iter().flat_map(|c| self.album_photos(*c)).collect();
                held.into_iter().collect()
            }
            Some(a) => a.photos.clone(),
            None => Vec::new(),
        }
    }

    /// Number of photos shown for an album in the sources list (excludes deleted photos). A collection set counts the
    /// photos of the collections in it, each once: that works every smart collection in it out again, so the
    /// sidebar's counts ([`tally::AlbumTally`]) leave sets out.
    pub fn album_count(&self, id: AlbumId) -> usize {
        match self.albums.get(&id) {
            // counted in place: no id list is built just for its length
            Some(Album { smart: Some(rules), .. }) => {
                let prepared = rules.prepare_album(self);
                self.photos.values().filter(|p| self.smart_album_has(id, rules, &prepared, p)).count()
            }
            // a collection set holds the photos of the collections in it, each once (as its list and grid show them)
            Some(a) if a.folder => self.album_photos(id).iter().filter(|p| self.photos.get(p).is_some_and(|p| !p.deleted)).count(),
            Some(a) => a.photos.iter().filter(|p| self.photos.get(p).is_some_and(|p| !p.deleted)).count(),
            None => 0,
        }
    }

    /// Smart-album rules must not reference another smart album (no recursion) or deleted photos.
    fn validate_rules(&self, rules: &Filter) -> Result<()> {
        if rules.deleted {
            return Err(CatalogError::Invalid("smart collection rules can't select deleted photos".into()));
        }
        if let Some(rs) = &rules.rule_set
            && rs.nesting() > rules::MAX_RULE_NESTING
        {
            return Err(CatalogError::Invalid(format!("smart collection rules nest more than {} groups deep", rules::MAX_RULE_NESTING)));
        }
        if let Some(a) = rules.album
            && self.albums.get(&a).is_some_and(Album::is_smart)
        {
            return Err(CatalogError::Invalid("smart collection rules can't reference another smart collection".into()));
        }
        Ok(())
    }

    /// Tell the catalog which photos have a smart preview on disk (the engine lists them: the catalog never
    /// reads files). Changes what the Has Smart Preview rule matches, so it counts as a change for what is
    /// keyed by [`Catalog::revision`].
    pub fn set_smart_previews(&mut self, ids: std::collections::HashSet<PhotoId>) {
        if *self.smart_previews.0 != ids {
            self.smart_previews = SmartPreviewSet(Arc::new(ids));
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// Whether `id` is among the photos last given to [`Catalog::set_smart_previews`].
    pub fn has_smart_preview(&self, id: PhotoId) -> bool {
        self.smart_previews.0.contains(&id)
    }

    /// Tell the catalog the name of each publish service, by service id (the engine reads them from `publish.json`:
    /// the catalog never reads files). Changes what the Published Via rule matches, so it counts as a change for what
    /// is keyed by [`Catalog::revision`].
    pub fn set_publish_services(&mut self, names: BTreeMap<String, String>) {
        if *self.publish_services.0 != names {
            self.publish_services = PublishServiceNames(Arc::new(names));
            self.revision = self.revision.wrapping_add(1);
        }
    }

    /// The name of publish service `id`, as last given to [`Catalog::set_publish_services`].
    pub fn publish_service_name(&self, id: &str) -> Option<&str> {
        self.publish_services.0.get(id).map(String::as_str)
    }

    /// The name of a colour label: its custom name, else the colour (`Red`).
    pub fn label_name(&self, l: ColorLabel) -> String {
        label_name_in(&self.label_names, l)
    }
    /// The label names as they are now, for work that goes on without the catalog.
    pub fn label_names(&self) -> LabelNames {
        LabelNames(self.label_names.clone())
    }
    /// A listed keyword's attributes (any case), `None` when it isn't listed.
    pub fn keyword_info(&self, path: &str) -> Option<&keywords::KeywordInfo> {
        self.keyword_list.get(&keywords::clean(path).to_lowercase()).map(|k| &k.info)
    }
    /// How the keyword list spells a listed keyword (any case), `None` when it isn't listed.
    pub fn listed_path(&self, path: &str) -> Option<&str> {
        self.keyword_list.get(&keywords::clean(path).to_lowercase()).map(|k| k.path.as_str())
    }
    /// The keyword list: keywords listed on their own or given attributes, by path.
    pub fn listed_keywords(&self) -> impl Iterator<Item = &keywords::ListedKeyword> {
        self.keyword_list.values()
    }
    /// The custom name of a colour label, if any.
    pub fn custom_label_name(&self, l: ColorLabel) -> Option<&str> {
        self.label_names.get(&l).map(String::as_str)
    }
    /// The label a name stands for: a custom name first, then a colour's own name (any case).
    pub fn label_from_name(&self, name: &str) -> Option<ColorLabel> {
        label_from_name_in(&self.label_names, name)
    }
    /// The label a name read from a file or another app's catalog stands for: as [`Catalog::label_from_name`], else
    /// Lightroom's default name for a colour in any of its languages.
    pub fn label_from_file(&self, name: &str) -> Option<ColorLabel> {
        label_from_file_in(&self.label_names, name)
    }
    /// Whether a save of a photo labelled `label` leaves `name` in a file: Lightroom's default name for that colour in
    /// another language, where the library has no name of its own for it.
    pub fn keeps_label_name(&self, name: &str, label: ColorLabel) -> bool {
        keeps_label_name_in(&self.label_names, name, label)
    }

    // ---- writes

    fn photo_mut(&mut self, id: PhotoId) -> Result<&mut Photo> {
        self.touch(id);
        self.photos.get_mut(&id).map(Arc::make_mut).ok_or(CatalogError::NoPhoto(id))
    }

    /// The op being applied changes photo `id` (or adds or removes it).
    fn touch(&mut self, id: PhotoId) {
        self.index.photo_touched(id, self.photos.len());
        // (the revision the op will make: `apply` counts up once it is done)
        self.changes.touched.push_back((self.revision.saturating_add(1), id, self.changes.now));
        while self.changes.touched.len() > MAX_TOUCHED {
            if let Some((revision, _, _)) = self.changes.touched.pop_front() {
                self.changes.floor = revision;
            }
        }
    }

    /// What of its photos the ops since `revision` changed, taken together ([`Aspects::NONE`] when there were
    /// none). `None` when that is not known ([`Catalog::touched_since`]). A tally of the library that reads only
    /// other things of a photo is still right.
    pub fn aspects_since(&self, revision: u64) -> Option<Aspects> {
        if !self.remembers(revision) {
            return None;
        }
        let photos = self.changes.touched.iter().filter(|(r, _, _)| *r > revision).fold(Aspects::NONE, |all, (_, _, a)| all.with(*a));
        Some(if self.changes.keyword_list > revision { photos.with(Aspects::KEYWORD_LIST) } else { photos })
    }

    /// The latest revision at which a photo that was in the library got another file (moved, renamed, relinked): what looks photos
    /// up by path, and is kept while the library changes, is out of date when this is another number than when it was made.
    pub fn files_changed_at(&self) -> u64 {
        self.changes.files
    }

    /// Whether every change since the catalog was at `revision` is remembered photo by photo.
    fn remembers(&self, revision: u64) -> bool {
        self.lists_since(revision) && self.changes.broad <= revision
    }

    /// Whether every photo changed since the catalog was at `revision` is still listed.
    fn lists_since(&self, revision: u64) -> bool {
        self.changes.seen == self.revision && revision <= self.revision && revision >= self.changes.floor
    }

    /// [`Catalog::touched_since`] for what reads the photos themselves and looks at the albums on its own: ops that
    /// only change albums don't make the answer unknown.
    pub fn photos_touched_since(&self, revision: u64) -> Option<Vec<PhotoId>> {
        (self.lists_since(revision) && self.changes.beyond_albums <= revision).then(|| self.listed_since(revision))
    }

    fn listed_since(&self, revision: u64) -> Vec<PhotoId> {
        let mut ids: Vec<PhotoId> = self.changes.touched.iter().filter(|(r, _, _)| *r > revision).map(|(_, id, _)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// The photos changed, added or removed since the catalog was at `revision`, each once. `None` when that is not
    /// known: an op since then changed more than photos of its own, or it was too long ago. Then anything may
    /// have changed.
    pub fn touched_since(&self, revision: u64) -> Option<Vec<PhotoId>> {
        self.remembers(revision).then(|| self.listed_since(revision))
    }

    /// What is remembered of the latest changes is of another past when the revision was set from outside.
    fn forget_other_past(&mut self) {
        self.prepared.clear();
        if self.changes.seen != self.revision {
            self.changes = Changes { floor: self.revision, seen: self.revision, ..Default::default() };
        }
    }

    /// Replace photo `id`'s in-memory plug-in field index ([`Photo::plugin_fields`]): not an op, not
    /// journaled or undoable (the plug-ins' data is the source); smart albums and filters see it at once.
    pub fn set_plugin_fields(&mut self, id: PhotoId, fields: std::collections::BTreeMap<String, serde_json::Value>) -> Result<()> {
        if !self.photos.contains_key(&id) {
            return Err(CatalogError::NoPhoto(id));
        }
        // (the same index again changes nothing: the photo keeps its record, which a checkpoint tells from an edited one)
        if self.photos.get(&id).is_some_and(|p| p.plugin_fields == fields) {
            return Ok(());
        }
        self.forget_other_past();
        // (rules can test plug-in fields: followed like a metadata edit)
        self.changes.now = Aspects::META;
        self.photo_mut(id)?.plugin_fields = fields;
        self.revision += 1;
        self.changes.seen = self.revision;
        Ok(())
    }
    fn album_mut(&mut self, id: AlbumId) -> Result<&mut Album> {
        self.albums.get_mut(&id).ok_or(CatalogError::NoAlbum(id))
    }

    /// Apply an op; returns its inverse. On error the catalog is as it was, the revision included, and nothing is
    /// remembered of the op in what the latest ops touched. The one exception is a batch whose rollback fails: the
    /// catalog did change, so the revision advances and anything may be taken to have changed.
    pub fn apply(&mut self, op: Op) -> Result<Op> {
        // JSON can't hold NaN or infinity: refused before anything changes, so no writer meets it (the log refuses
        // such a record, and a snapshot or checkpoint would write `null`, which drops the photo at the next open)
        if let Some(field) = finite::non_finite_field(&op) {
            return Err(CatalogError::Invalid(format!("an edit holds a value that can't be saved (`{field}` is not a finite number)")));
        }
        // the revision was set from outside: what is remembered is of another past
        self.forget_other_past();
        let broad = self.changes.broad;
        let beyond_albums = self.changes.beyond_albums;
        let keyword_list = self.changes.keyword_list;
        let files = self.changes.files;
        self.changes.torn = false;
        // (left set when the apply panics: the records are then half changed, whoever catches the panic; an op that goes
        // through afterwards does not make them whole, so what an earlier one left set is remembered)
        self.suspect.torn_seen |= self.suspect.applying;
        self.suspect.applying = true;
        #[cfg(any(test, feature = "test-support"))]
        fault::panic_in_apply();
        let applied = self.apply_inner(op);
        self.suspect.applying = false;
        let inv = match applied {
            Ok(inv) => inv,
            Err(e) => {
                let made = self.revision.saturating_add(1);
                if self.changes.torn {
                    self.suspect.torn_seen = true;
                    // (a batch the rollback of which failed changed something and says not what: it makes a
                    // revision, so what is kept for the one before is dropped, and anything may have changed, as
                    // after an op of a wider reach)
                    self.changes.torn = false;
                    self.changes.broad = made;
                    self.changes.beyond_albums = made;
                    self.revision = made;
                    self.changes.seen = made;
                } else {
                    // (everything the failed op, or the rollback of a batch, noted was made for the revision it
                    // would have made: nothing earlier has that one. A note the cap already dropped stays
                    // dropped, which only says less than is known, as the cap does.)
                    while self.changes.touched.back().is_some_and(|(r, _, _)| *r == made) {
                        self.changes.touched.pop_back();
                    }
                    self.changes.broad = broad;
                    self.changes.beyond_albums = beyond_albums;
                    self.changes.keyword_list = keyword_list;
                    self.changes.files = files;
                }
                return Err(e);
            }
        };
        self.revision += 1;
        self.changes.seen = self.revision;
        Ok(inv)
    }

    /// Whether the records in memory may be half changed: an apply panicked, or a batch failed and could not be taken back
    /// whole. Such a catalog is never written to the store, the log, a sidecar or a replica (the journal's writers refuse
    /// it with [`CatalogError::Suspect`]); the library is opened again from what is on disk. Cleared by loading, never by
    /// a later success.
    pub fn is_suspect(&self) -> bool {
        self.suspect.applying || self.suspect.torn_seen
    }

    /// Say that the records are half changed: for a caller that applied something and then could not take it back (an
    /// inverse that failed, a panic between an apply and its inverse). The same state a failed rollback leaves.
    pub fn mark_torn(&mut self) {
        self.suspect.torn_seen = true;
    }

    /// The catalog was just loaded from what is saved, and replay tolerated a record that failed (as ever): it is what the
    /// library now is.
    pub(crate) fn clear_suspect(&mut self) {
        self.suspect = Suspect::default();
    }

    /// [`Self::apply`] for a new edit (not an undo, a redo or the replay of a saved log, which bring
    /// back what was): refused when it would put a smart album on a loop, one that includes itself
    /// through the albums it tests. THE place that rule is kept, whichever command, importer or
    /// task makes the edit, alone or in a batch. A library that already holds a loop still opens,
    /// and an edit that puts no album on one it was not on goes through, also to an album on a loop.
    ///
    /// The check is made on what the edit would do to the albums, before it is done: a refused
    /// edit never touched the library, so there is nothing to take back.
    pub fn apply_new(&mut self, op: Op) -> Result<Op> {
        if let Some((id, name)) = self.would_put_on_a_loop(&op) {
            return Err(CatalogError::Invalid(format!(
                "smart collection “{name}” (collection {}) would include itself: its rules lead back to it through the collections they test",
                id.0
            )));
        }
        self.apply(op)
    }

    /// The album `op` would newly put on a loop, as its id and name: the album the op is about
    /// when that is one of them. `None` when it makes none (or changes no album's rules).
    fn would_put_on_a_loop(&self, op: &Op) -> Option<(AlbumId, String)> {
        if !changes_what_albums_test(op) {
            return None;
        }
        let mut graph = AlbumGraph::of(self.albums.values());
        let now = graph.on_a_loop();
        let mut edited = Vec::new();
        foresee(&mut graph, op, &mut edited);
        let then = graph.on_a_loop();
        let name_of = |id: AlbumId| self.albums.get(&id).map(|a| a.name.clone()).unwrap_or_default();
        let new_edited = edited.iter().find(|(id, _)| then.contains(id) && !now.contains(id));
        match new_edited {
            Some((id, name)) => Some((*id, name.map_or_else(|| name_of(*id), str::to_string))),
            // an album the edit is not about (it tests one that now leads back to it)
            None => then.difference(&now).next().map(|id| (*id, name_of(*id))),
        }
    }

    fn apply_inner(&mut self, op: Op) -> Result<Op> {
        // a photo that comes, goes, is deleted or restored, is imported from Local or gets other content can change
        // whether the photos with its content have the same content as another one (`index::content_key`), when
        // anything asks
        let photo = match &op {
            Op::AddPhoto { photo } => Some(photo.id),
            Op::RemovePhoto { id } | Op::SetDeleted { id, .. } | Op::SetLocal { id, .. } | Op::SetContent { id, .. } => Some(*id),
            _ => None,
        }
        .filter(|_| self.follows_contents());
        let albums = matches!(op, Op::AddAlbum { .. } | Op::RemoveAlbum { .. } | Op::MoveAlbum { .. } | Op::SetAlbumRules { .. });
        let before = photo.and_then(|id| self.content_of(id));
        let inv = self.apply_op(op)?;
        if let Some(id) = photo {
            let after = self.content_of(id);
            self.content_moved(id, before, after);
        }
        if albums {
            self.index.albums_changed();
        }
        Ok(inv)
    }

    fn apply_op(&mut self, op: Op) -> Result<Op> {
        self.index.op_applied(&op);
        // An op that changes one photo says which (`photo_mut`, and adding or removing it below). Most other kinds
        // can change what any photo matches or where it sorts: an album's photos or rules, a stack. The keyword
        // list changes only lists of keywords. Listed kind by kind, so a new one has to be put on one side.
        if matches!(op, Op::SetFile { .. } | Op::Relink { .. }) {
            self.changes.files = self.revision.saturating_add(1);
        }
        match &op {
            // (a photo that comes, goes, or changes what it is to the library counts for every tally; so do the
            // rare kinds whose reach nobody has to think about)
            Op::AddPhoto { photo } => {
                self.changes.now = Aspects::ALL;
                self.touch(photo.id);
            }
            Op::RemovePhoto { id } => {
                self.changes.now = Aspects::ALL;
                self.touch(*id);
            }
            Op::SetDeleted { .. }
            | Op::SetLocal { .. }
            | Op::SetContent { .. }
            | Op::SetEmbeddedLens { .. }
            | Op::SetAsShotWb { .. }
            | Op::SetKind { .. }
            | Op::SetVideoMeta { .. } => self.changes.now = Aspects::ALL,
            Op::SetRating { .. } => self.changes.now = Aspects::RATING,
            Op::SetFlag { .. } => self.changes.now = Aspects::FLAG,
            Op::SetLabel { .. } => self.changes.now = Aspects::LABEL,
            Op::SetMeta { .. } | Op::SetXmpStamp { .. } | Op::SetEmbeddedStamp { .. } => self.changes.now = Aspects::META,
            Op::SetCaptured { .. } => self.changes.now = Aspects::CAPTURED,
            Op::SetFile { .. }
            | Op::Relink { .. }
            | Op::SetSha1 { .. }
            | Op::SetRewritten { .. }
            | Op::SetSensorNoise { .. }
            | Op::SetExported { .. }
            | Op::SetMergeSources { .. }
            | Op::SetCompanion { .. } => self.changes.now = Aspects::FILE,
            Op::SetAnalysis { .. } | Op::SetCullReport { .. } => self.changes.now = Aspects::ANALYSIS,
            Op::SetDevelop { .. }
            | Op::SetVersions { .. }
            | Op::SetHistory { .. }
            | Op::PushHistory { .. }
            | Op::SetHistoryCursor { .. }
            | Op::SetBefore { .. }
            | Op::SetVideoTrim { .. }
            | Op::SetVideoPoster { .. } => self.changes.now = Aspects::DEVELOP,
            // (not the photo itself, but what is kept beside it: filters test a photo's remote link state)
            Op::SetRemote { photo, .. } => {
                self.changes.now = Aspects::META;
                self.touch(*photo);
            }
            Op::SetPreview { id, .. } => {
                self.changes.now = Aspects::FILE;
                self.touch(*id);
            }
            // (its ops say for themselves, one by one)
            Op::Batch { .. } => {}
            Op::AddAlbum { .. }
            | Op::RemoveAlbum { .. }
            | Op::RenameAlbum { .. }
            | Op::MoveAlbum { .. }
            | Op::SetAlbumOrder { .. }
            | Op::SetAlbumLabel { .. }
            | Op::SetAlbumPhotos { .. }
            | Op::SetAlbumPhotoOrder { .. }
            | Op::SetAlbumCover { .. }
            | Op::SetAlbumCreation { .. }
            | Op::SetAlbumRules { .. } => self.changes.broad = self.revision.saturating_add(1),
            Op::AddStack { .. }
            | Op::RemoveStack { .. }
            | Op::SetStack { .. }
            | Op::SetLabelName { .. }
            | Op::SetBrowsed { .. }
            | Op::SetFolderRecord { .. }
            | Op::SetSavedLocation { .. } => {
                self.changes.broad = self.revision.saturating_add(1);
                self.changes.beyond_albums = self.changes.broad;
            }
            // (the import journal: nothing a filter, tally or sort reads)
            Op::ImportChunk { .. } | Op::ImportUnchunk { .. } | Op::ImportStatus { .. } | Op::ImportDrop { .. } => {}
            // (no photo matches, counts or sorts by it: only lists of keywords change)
            Op::SetKeyword { .. } => self.changes.keyword_list = self.revision.saturating_add(1),
            // (its reference photo matches the library filter and the smart-collection rule by it; the photos that
            // use the map say so with their settings)
            Op::AddVignettingMap { record, .. } => {
                if let Some(p) = vignetting_maps::reference_of_record(self, record) {
                    self.changes.now = Aspects::DEVELOP;
                    self.touch(p);
                }
            }
            Op::SetVignettingMapState { id, .. } => {
                if let Some(p) = reference_photo(self, id) {
                    self.changes.now = Aspects::DEVELOP;
                    self.touch(p);
                }
            }
        }
        match &op {
            // (a file name breaks every key's ties)
            Op::AddPhoto { .. } | Op::RemovePhoto { .. } | Op::SetCaptured { .. } | Op::SetFile { .. } | Op::Relink { .. } => {
                self.sort_cache.bump(true)
            }
            Op::SetRating { .. } | Op::SetDevelop { .. } | Op::SetContent { .. } => self.sort_cache.bump(false),
            // (a scan scores photos by the thousand: the Quality order only, not the rating, edit-time or size orders)
            Op::SetAnalysis { .. } => self.sort_cache.bump_quality(),
            _ => {}
        }
        Ok(match op {
            Op::AddPhoto { mut photo } => {
                if self.photos.contains_key(&photo.id) {
                    return Err(CatalogError::Invalid(format!("photo {:?} exists", photo.id)));
                }
                photo.trim_history();
                let id = photo.id;
                // the largest id would leave no next one (a damaged log or a hostile op)
                let next = id.0.checked_add(1).ok_or_else(|| CatalogError::Invalid(format!("photo id {} is out of range", id.0)))?;
                self.next_photo = self.next_photo.max(next);
                self.index.file_changed(id, None, file_path(&photo.source));
                self.index.copy_changed(id, photo.copy_of, true);
                self.photos.insert(id, Arc::new(*photo));
                Op::RemovePhoto { id }
            }
            Op::RemovePhoto { id } => {
                let p = self.photos.remove(&id).ok_or(CatalogError::NoPhoto(id))?;
                self.index.file_changed(id, file_path(&p.source), None);
                self.index.copy_changed(id, p.copy_of, false);
                // album membership is restored by the batch the engine builds (see `delete_permanently`)
                Op::AddPhoto { photo: Box::new((*p).clone()) }
            }
            Op::SetRating { id, rating } => {
                if rating > 5 {
                    return Err(CatalogError::Invalid("rating must be 0..=5".into()));
                }
                let p = self.photo_mut(id)?;
                let old = std::mem::replace(&mut p.rating, rating);
                Op::SetRating { id, rating: old }
            }
            Op::SetFlag { id, flag } => {
                let p = self.photo_mut(id)?;
                Op::SetFlag { id, flag: std::mem::replace(&mut p.flag, flag) }
            }
            Op::SetLabel { id, label } => {
                let p = self.photo_mut(id)?;
                Op::SetLabel { id, label: std::mem::replace(&mut p.label, label) }
            }
            Op::SetDevelop { id, settings, label, edited } => {
                // every edit lands here, also settings built in code (a mask added a command at a
                // time): none keeps a list past its limit (issue #2121)
                let settings = if settings.over_list_limits() {
                    let mut s = (*settings).clone();
                    s.cap_lists();
                    std::sync::Arc::new(s)
                } else {
                    settings
                };
                let p = self.photo_mut(id)?;
                let old = std::mem::replace(&mut p.develop, settings);
                let old_edit = std::mem::replace(&mut p.edited, edited);
                Op::SetDevelop { id, settings: old, label, edited: old_edit }
            }
            Op::SetMeta { id, mut meta } => {
                let p = self.photo_mut(id)?;
                meta.gps_removed = Meta::gps_removed_after(p.meta.gps, meta.gps, p.meta.gps_removed);
                Op::SetMeta { id, meta: Box::new(std::mem::replace(&mut p.meta, *meta)) }
            }
            Op::SetDeleted { id, deleted } => {
                let p = self.photo_mut(id)?;
                Op::SetDeleted { id, deleted: std::mem::replace(&mut p.deleted, deleted) }
            }
            Op::SetLocal { id, local } => {
                let p = self.photo_mut(id)?;
                Op::SetLocal { id, local: std::mem::replace(&mut p.local, local) }
            }
            Op::SetVersions { id, versions } => {
                let p = self.photo_mut(id)?;
                Op::SetVersions { id, versions: std::mem::replace(&mut p.versions, versions) }
            }
            Op::SetHistory { id, history } => {
                let p = self.photo_mut(id)?;
                let old = std::mem::replace(&mut p.history, history);
                let old_cursor = p.history_cursor;
                p.trim_history();
                if p.history_cursor == old_cursor {
                    Op::SetHistory { id, history: old }
                } else {
                    Op::Batch { ops: vec![Op::SetHistory { id, history: old }, Op::SetHistoryCursor { id, cursor: old_cursor }] }
                }
            }
            Op::PushHistory { id, step } => {
                let p = self.photo_mut(id)?;
                let old = p.history.clone();
                let old_cursor = p.history_cursor.take();
                // a new edit made from an earlier step drops the steps after it
                if let Some(c) = old_cursor {
                    p.history.truncate(c.saturating_add(1));
                }
                p.history.push(step);
                if p.history.len() > HISTORY_LIMIT {
                    let n = p.history.len() - HISTORY_LIMIT;
                    p.history.drain(..n);
                }
                if old_cursor.is_none() {
                    Op::SetHistory { id, history: old }
                } else {
                    Op::Batch { ops: vec![Op::SetHistory { id, history: old }, Op::SetHistoryCursor { id, cursor: old_cursor }] }
                }
            }
            Op::SetBefore { id, before } => {
                let p = self.photo_mut(id)?;
                Op::SetBefore { id, before: std::mem::replace(&mut p.before, before) }
            }
            Op::SetExported { id, exported } => {
                let p = self.photo_mut(id)?;
                Op::SetExported { id, exported: std::mem::replace(&mut p.exported, exported) }
            }
            Op::SetMergeSources { id, sources } => {
                let p = self.photo_mut(id)?;
                Op::SetMergeSources { id, sources: std::mem::replace(&mut p.merge_sources, sources) }
            }
            Op::SetCompanion { id, companion } => {
                let p = self.photo_mut(id)?;
                Op::SetCompanion { id, companion: std::mem::replace(&mut p.companion_jpeg, companion) }
            }
            Op::SetHistoryCursor { id, cursor } => {
                let p = self.photo_mut(id)?;
                Op::SetHistoryCursor { id, cursor: std::mem::replace(&mut p.history_cursor, cursor) }
            }
            Op::AddAlbum { album } => {
                if self.albums.contains_key(&album.id) {
                    return Err(CatalogError::Invalid(format!("collection {:?} exists", album.id)));
                }
                if let Some(parent) = album.parent
                    && !self.albums.get(&parent).is_some_and(|a| a.folder)
                {
                    return Err(CatalogError::Invalid("parent must be an existing folder".into()));
                }
                if let Some(rules) = &album.smart {
                    if album.folder || !album.photos.is_empty() {
                        return Err(CatalogError::Invalid("a smart collection holds rules, not photos".into()));
                    }
                    self.validate_rules(rules)?;
                }
                let id = album.id;
                // the largest id would leave no next one (a damaged log or a hostile op)
                let next = id.0.checked_add(1).ok_or_else(|| CatalogError::Invalid(format!("collection id {} is out of range", id.0)))?;
                self.next_album = self.next_album.max(next);
                self.index.album_changed(id, Some(&album.photos));
                self.albums.insert(id, album);
                Op::RemoveAlbum { id }
            }
            Op::RemoveAlbum { id } => {
                if self.albums.values().any(|a| a.parent == Some(id)) {
                    return Err(CatalogError::Invalid("folder is not empty".into()));
                }
                let a = self.albums.remove(&id).ok_or(CatalogError::NoAlbum(id))?;
                self.index.album_changed(id, None);
                Op::AddAlbum { album: a }
            }
            Op::RenameAlbum { id, name } => {
                let a = self.album_mut(id)?;
                Op::RenameAlbum { id, name: std::mem::replace(&mut a.name, name) }
            }
            Op::MoveAlbum { id, parent } => {
                if let Some(p) = parent {
                    if p == id || !self.albums.get(&p).is_some_and(|a| a.folder) {
                        return Err(CatalogError::Invalid("parent must be another folder".into()));
                    }
                    // no cycles (bounded: a loop elsewhere in a damaged catalog must not hang this)
                    let mut cur = Some(p);
                    let mut steps = 0usize;
                    while let Some(c) = cur {
                        if c == id || steps > self.albums.len() {
                            return Err(CatalogError::Invalid("cannot move a folder into itself".into()));
                        }
                        cur = self.albums.get(&c).and_then(|a| a.parent);
                        steps += 1;
                    }
                }
                let a = self.album_mut(id)?;
                if a.parent == parent {
                    return Ok(Op::MoveAlbum { id, parent });
                }
                // its place belonged to the old neighbours: the undo gives it back with the folder
                let old_order = a.order.take();
                let old_parent = std::mem::replace(&mut a.parent, parent);
                match old_order {
                    Some(_) => Op::Batch { ops: vec![Op::MoveAlbum { id, parent: old_parent }, Op::SetAlbumOrder { id, order: old_order }] },
                    None => Op::MoveAlbum { id, parent: old_parent },
                }
            }
            Op::SetAlbumOrder { id, order } => {
                let a = self.album_mut(id)?;
                Op::SetAlbumOrder { id, order: std::mem::replace(&mut a.order, order) }
            }
            Op::SetAlbumLabel { id, label } => {
                let a = self.album_mut(id)?;
                Op::SetAlbumLabel { id, label: std::mem::replace(&mut a.label, label) }
            }
            Op::SetAlbumPhotos { id, photos } => {
                // the field, not `album_mut`: the index is updated while the album is borrowed
                let a = self.albums.get_mut(&id).ok_or(CatalogError::NoAlbum(id))?;
                if (a.folder || a.smart.is_some()) && !photos.is_empty() {
                    return Err(CatalogError::Invalid(
                        if a.folder { "folders can't hold photos" } else { "smart collections update automatically" }.into(),
                    ));
                }
                // photos taken out leave the custom order: added again, they go at the end
                let kept: Vec<PhotoId> = {
                    let members: std::collections::HashSet<PhotoId> = photos.iter().copied().collect();
                    a.photo_order.iter().copied().filter(|p| members.contains(p)).collect()
                };
                let old_photos = std::mem::replace(&mut a.photos, photos);
                self.index.album_changed(id, Some(&a.photos));
                if kept.len() == a.photo_order.len() {
                    Op::SetAlbumPhotos { id, photos: old_photos }
                } else {
                    let old_order = std::mem::replace(&mut a.photo_order, kept);
                    Op::Batch { ops: vec![Op::SetAlbumPhotos { id, photos: old_photos }, Op::SetAlbumPhotoOrder { id, order: old_order }] }
                }
            }
            Op::SetAlbumPhotoOrder { id, order } => {
                let a = self.album_mut(id)?;
                if (a.folder || a.smart.is_some()) && !order.is_empty() {
                    return Err(CatalogError::Invalid("only regular collections have a custom order".into()));
                }
                let members: std::collections::HashSet<PhotoId> = a.photos.iter().copied().collect();
                let mut seen = std::collections::HashSet::new();
                let order: Vec<PhotoId> = order.into_iter().filter(|p| members.contains(p) && seen.insert(*p)).collect();
                Op::SetAlbumPhotoOrder { id, order: std::mem::replace(&mut a.photo_order, order) }
            }
            Op::SetAlbumCover { id, cover } => {
                let a = self.album_mut(id)?;
                Op::SetAlbumCover { id, cover: std::mem::replace(&mut a.cover, cover) }
            }
            Op::SetAlbumCreation { id, creation } => {
                if let Some(c) = &creation {
                    if !CREATION_KINDS.contains(&c.kind.as_str()) {
                        return Err(CatalogError::Invalid(format!("unknown creation kind {:?}", c.kind)));
                    }
                    if c.document.len() > MAX_CREATION_BYTES {
                        return Err(CatalogError::Invalid("the layout document is too large".into()));
                    }
                }
                let a = self.album_mut(id)?;
                if creation.is_some() && (a.folder || a.smart.is_some()) {
                    return Err(CatalogError::Invalid("folders and smart collections can't hold a creation".into()));
                }
                Op::SetAlbumCreation { id, creation: std::mem::replace(&mut a.creation, creation) }
            }
            Op::SetAlbumRules { id, rules } => {
                self.validate_rules(&rules)?;
                let a = self.album_mut(id)?;
                let Some(old) = a.smart.as_mut() else {
                    return Err(CatalogError::Invalid("not a smart collection".into()));
                };
                Op::SetAlbumRules { id, rules: std::mem::replace(old, rules) }
            }
            Op::AddStack { stack } => {
                if self.stacks.contains_key(&stack.id) {
                    return Err(CatalogError::Invalid(format!("stack {:?} exists", stack.id)));
                }
                self.validate_stack(stack.id, &stack.photos)?;
                let id = stack.id;
                // the largest id would leave no next one (a damaged log or a hostile op)
                let next = id.0.checked_add(1).ok_or_else(|| CatalogError::Invalid(format!("stack id {} is out of range", id.0)))?;
                self.next_stack = self.next_stack.max(next);
                self.index.stack_changed(id, &[], &stack.photos);
                self.stacks.insert(id, stack);
                Op::RemoveStack { id }
            }
            Op::RemoveStack { id } => {
                let s = self.stacks.remove(&id).ok_or(CatalogError::NoStack(id))?;
                self.index.stack_changed(id, &s.photos, &[]);
                Op::AddStack { stack: s }
            }
            Op::SetStack { id, photos, collapsed } => {
                if !self.stacks.contains_key(&id) {
                    return Err(CatalogError::NoStack(id));
                }
                self.validate_stack(id, &photos)?;
                let s = self.stacks.get_mut(&id).ok_or(CatalogError::NoStack(id))?;
                let old_photos = std::mem::replace(&mut s.photos, photos);
                self.index.stack_changed(id, &old_photos, &s.photos);
                let old = Op::SetStack { id, photos: old_photos, collapsed: s.collapsed };
                s.collapsed = collapsed;
                old
            }
            Op::SetAnalysis { id, analysis } => {
                let p = self.photo_mut(id)?;
                Op::SetAnalysis { id, analysis: std::mem::replace(&mut p.analysis, analysis) }
            }
            Op::SetCullReport { id, report } => {
                let p = self.photo_mut(id)?;
                Op::SetCullReport { id, report: std::mem::replace(&mut p.cull_report, report) }
            }
            Op::SetCaptured { id, captured } => {
                if let Some(c) = &captured
                    && !dates::is_capture_time(c)
                {
                    return Err(CatalogError::Invalid(format!("not a date: {c}")));
                }
                let p = self.photo_mut(id)?;
                Op::SetCaptured { id, captured: std::mem::replace(&mut p.captured, captured) }
            }
            Op::Relink { id, file_name, source, format } => {
                if let Some(p) = self.photos.get(&id) {
                    self.index.file_changed(id, file_path(&p.source), file_path(&source));
                }
                let p = self.photo_mut(id)?;
                let old_name = std::mem::replace(&mut p.file_name, file_name);
                let old_format = format.map(|f| std::mem::replace(&mut p.format, f));
                Op::Relink { id, file_name: old_name, source: std::mem::replace(&mut p.source, source), format: old_format }
            }
            Op::SetContent { id, width, height, file_size, content_hash, preview_only, preview_checked } => {
                let p = self.photo_mut(id)?;
                Op::SetContent {
                    id,
                    width: std::mem::replace(&mut p.width, width),
                    height: std::mem::replace(&mut p.height, height),
                    file_size: std::mem::replace(&mut p.file_size, file_size),
                    content_hash: std::mem::replace(&mut p.content_hash, content_hash),
                    preview_only: std::mem::replace(&mut p.preview_only, preview_only),
                    preview_checked: std::mem::replace(&mut p.preview_checked, preview_checked),
                }
            }
            Op::SetEmbeddedLens { id, lens } => {
                let p = self.photo_mut(id)?;
                Op::SetEmbeddedLens { id, lens: std::mem::replace(&mut p.embedded_lens, lens) }
            }
            Op::SetSensorNoise { id, noise } => {
                if noise.is_some_and(|n| !n.is_valid()) {
                    return Err(CatalogError::Invalid("sensor noise is not a measurement".into()));
                }
                let p = self.photo_mut(id)?;
                Op::SetSensorNoise { id, noise: std::mem::replace(&mut p.sensor_noise, noise) }
            }
            Op::SetAsShotWb { id, wb } => {
                if wb.is_some_and(|(t, tint)| !(t.is_finite() && tint.is_finite())) {
                    return Err(CatalogError::Invalid("as-shot white balance is not a number".into()));
                }
                let p = self.photo_mut(id)?;
                Op::SetAsShotWb { id, wb: std::mem::replace(&mut p.as_shot_wb, wb) }
            }
            Op::SetVideoMeta { id, meta } => {
                if let Some(m) = &meta {
                    m.validate().map_err(CatalogError::Invalid)?;
                }
                let p = self.photo_mut(id)?;
                Op::SetVideoMeta { id, meta: std::mem::replace(&mut p.video, meta) }
            }
            Op::SetVideoTrim { id, trim_in, trim_out } => {
                let p = self.photo_mut(id)?;
                let Some(v) = p.video.as_mut() else { return Err(CatalogError::Invalid("not a video clip".into())) };
                model::validate_trim(v.duration, trim_in, trim_out).map_err(CatalogError::Invalid)?;
                Op::SetVideoTrim { id, trim_in: std::mem::replace(&mut v.trim_in, trim_in), trim_out: std::mem::replace(&mut v.trim_out, trim_out) }
            }
            Op::SetVideoPoster { id, time } => {
                let p = self.photo_mut(id)?;
                let Some(v) = p.video.as_mut() else { return Err(CatalogError::Invalid("not a video clip".into())) };
                model::validate_poster(v.duration, time).map_err(CatalogError::Invalid)?;
                Op::SetVideoPoster { id, time: std::mem::replace(&mut v.poster_time, time) }
            }
            Op::SetFile { id, file_name, source } => {
                if file_name.trim().is_empty() {
                    return Err(CatalogError::Invalid("empty file name".into()));
                }
                if let Some(p) = self.photos.get(&id) {
                    self.index.file_changed(id, file_path(&p.source), file_path(&source));
                }
                let p = self.photo_mut(id)?;
                let old_name = std::mem::replace(&mut p.file_name, file_name);
                Op::SetFile { id, file_name: old_name, source: std::mem::replace(&mut p.source, source) }
            }
            Op::SetLabelName { label, name } => {
                let name = name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
                let old = match name {
                    Some(n) => self.label_names.insert(label, n),
                    None => self.label_names.remove(&label),
                };
                Op::SetLabelName { label, name: old }
            }
            Op::SetKeyword { path, info } => {
                let path = keywords::clean(&path);
                if path.is_empty() {
                    return Err(CatalogError::Invalid("keyword names can't be empty".into()));
                }
                let key = path.to_lowercase();
                let old = match info {
                    Some(info) => self.keyword_list.insert(key, keywords::ListedKeyword { path: path.clone(), info }),
                    None => self.keyword_list.remove(&key),
                };
                match old {
                    Some(old) => Op::SetKeyword { path: old.path, info: Some(old.info) },
                    None => Op::SetKeyword { path, info: None },
                }
            }
            Op::SetBrowsed { folder, at } => {
                let folder = crate::query::folder_key(&folder);
                let old = match at {
                    Some(t) => self.browsed.insert(folder.clone(), t),
                    None => self.browsed.remove(&folder),
                };
                Op::SetBrowsed { folder, at: old }
            }
            Op::SetKind { id, kind, format } => {
                let p = self.photo_mut(id)?;
                Op::SetKind { id, kind: std::mem::replace(&mut p.kind, kind), format: std::mem::replace(&mut p.format, format) }
            }
            Op::SetSha1 { id, sha1 } => {
                if let Some(s) = &sha1
                    && !model::is_sha1_hex(s)
                {
                    return Err(CatalogError::Invalid(format!("not a SHA-1: {s}")));
                }
                let sha1 = sha1.map(|s| s.to_ascii_lowercase());
                let p = self.photo_mut(id)?;
                Op::SetSha1 { id, sha1: std::mem::replace(&mut p.sha1, sha1) }
            }
            Op::SetXmpStamp { id, stamp } => {
                let p = self.photo_mut(id)?;
                Op::SetXmpStamp { id, stamp: std::mem::replace(&mut p.xmp, stamp) }
            }
            Op::SetEmbeddedStamp { id, stamp } => {
                let p = self.photo_mut(id)?;
                Op::SetEmbeddedStamp { id, stamp: std::mem::replace(&mut p.embedded, stamp) }
            }
            Op::SetRewritten { id, rewritten } => {
                let p = self.photo_mut(id)?;
                Op::SetRewritten { id, rewritten: std::mem::replace(&mut p.rewritten, rewritten) }
            }
            Op::SetRemote { photo, service, account_id, record } => {
                let key = (photo, service, account_id);
                let old = match record {
                    Some(r) => {
                        if r.key() != key {
                            return Err(CatalogError::Invalid("remote link doesn't match its key".into()));
                        }
                        if r.service.is_empty() || r.remote_id.is_empty() {
                            return Err(CatalogError::Invalid("remote link without a service or remote id".into()));
                        }
                        if !self.photos.contains_key(&photo) {
                            return Err(CatalogError::NoPhoto(photo));
                        }
                        self.remote.upsert(*r).map_err(CatalogError::Invalid)?
                    }
                    None => self.remote.remove(&key),
                };
                let (photo, service, account_id) = key;
                Op::SetRemote { photo, service, account_id, record: old.map(Box::new) }
            }
            Op::SetPreview { id, entry } => {
                let old = match entry {
                    Some(e) => {
                        if !self.photos.contains_key(&id) {
                            return Err(CatalogError::NoPhoto(id));
                        }
                        self.previews.insert(id, e)
                    }
                    None => self.previews.remove(&id),
                };
                Op::SetPreview { id, entry: old }
            }
            Op::SetFolderRecord { folder, record } => {
                let key = folders::record_key(&folder).ok_or_else(|| CatalogError::Invalid(format!("not a folder: {folder}")))?;
                let old = match record.filter(|r| !r.is_empty()) {
                    Some(r) => self.folder_records.insert(key.clone(), r),
                    None => self.folder_records.remove(&key),
                };
                Op::SetFolderRecord { folder: key, record: old }
            }
            Op::SetSavedLocation { name, location } => {
                let key = name.trim().to_lowercase();
                if key.is_empty() {
                    return Err(CatalogError::Invalid("a saved location needs a name".into()));
                }
                let old = match location {
                    Some(l) => {
                        let l = lcc_geo::SavedLocation::new(&l.name, l.lat, l.lon, l.radius, l.private)
                            .map_err(|e| CatalogError::Invalid(e.to_string()))?;
                        self.saved_locations.insert(key, l)
                    }
                    None => self.saved_locations.remove(&key),
                };
                Op::SetSavedLocation { name, location: old }
            }
            Op::AddVignettingMap { id, mut record } => {
                if !record.fits(&id) {
                    return Err(CatalogError::Invalid(format!("vignetting map {} isn't a valid map with that id", id.short())));
                }
                if !self.vignetting_maps.contains_key(&id) {
                    // (a link to a photo that isn't here is no link)
                    record.photo = record.photo.filter(|p| self.photos.contains_key(p));
                    self.vignetting_maps.insert(id, Arc::new(*record));
                }
                // the table only grows: undo never takes a map away from the photos that use it
                Op::Batch { ops: Vec::new() }
            }
            Op::SetVignettingMapState { id, withdrawn } => match self.vignetting_maps.get_mut(&id) {
                Some(r) => {
                    let old = r.withdrawn;
                    if old != withdrawn {
                        Arc::make_mut(r).withdrawn = withdrawn;
                    }
                    Op::SetVignettingMapState { id, withdrawn: old }
                }
                None => Op::Batch { ops: Vec::new() },
            },
            Op::ImportChunk { chunk } => self.import_chunk(*chunk)?,
            Op::ImportUnchunk { import, header, chunk } => self.import_unchunk(import, header, chunk)?,
            Op::ImportStatus { import, status } => self.import_status(import, status)?,
            Op::ImportDrop { import } => self.import_drop(import)?,
            Op::Batch { ops } => {
                // (no inverse could bring back what these drop: refused before anything is applied)
                if ops.iter().any(Op::ends_an_import) {
                    return Err(ImportRefusal::EndInBatch.into());
                }
                let mut inverses = Vec::with_capacity(ops.len());
                for op in ops {
                    match self.apply_inner(op) {
                        Ok(inv) => inverses.push(inv),
                        Err(e) => {
                            // roll back what was applied
                            for inv in inverses.into_iter().rev() {
                                #[cfg(any(test, feature = "test-support"))]
                                if fault::rollback_fails() {
                                    self.changes.torn = true;
                                    continue;
                                }
                                if self.apply_inner(inv).is_err() {
                                    self.changes.torn = true;
                                }
                            }
                            return Err(e);
                        }
                    }
                }
                inverses.reverse();
                Op::Batch { ops: inverses }
            }
        })
    }

    /// Ops that remove a photo permanently including album and stack memberships (one undoable
    /// batch).
    pub fn delete_permanently_ops(&self, id: PhotoId) -> Op {
        let mut ops: Vec<Op> = self
            .albums
            .values()
            .filter(|a| a.photos.contains(&id))
            .map(|a| Op::SetAlbumPhotos { id: a.id, photos: a.photos.iter().copied().filter(|p| *p != id).collect() })
            .collect();
        ops.extend(self.remove_from_stacks_ops(&[id]));
        for (photo, service, account_id) in self.remote.keys_of(id) {
            ops.push(Op::SetRemote { photo, service, account_id, record: None });
        }
        if self.previews.contains_key(&id) {
            ops.push(Op::SetPreview { id, entry: None });
        }
        ops.push(Op::RemovePhoto { id });
        Op::Batch { ops }
    }

    /// Batch [`Self::delete_permanently_ops`] for multiple photos.
    pub fn delete_photos_permanently_ops(&self, ids: &[PhotoId]) -> Op {
        let gone: std::collections::HashSet<PhotoId> = ids.iter().copied().collect();
        let mut ops: Vec<Op> = self
            .albums
            .values()
            .filter(|a| a.photos.iter().any(|p| gone.contains(p)))
            .map(|a| Op::SetAlbumPhotos { id: a.id, photos: a.photos.iter().copied().filter(|p| !gone.contains(p)).collect() })
            .collect();
        ops.extend(self.remove_from_stacks_ops(ids));
        for id in ids {
            for (photo, service, account_id) in self.remote.keys_of(*id) {
                ops.push(Op::SetRemote { photo, service, account_id, record: None });
            }
            if self.previews.contains_key(id) {
                ops.push(Op::SetPreview { id: *id, entry: None });
            }
        }
        ops.extend(gone.iter().map(|id| Op::RemovePhoto { id: *id }));
        Op::Batch { ops }
    }

    // ---- persistence

    /// Full snapshot as JSON.
    pub fn to_snapshot(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_snapshot(s: &str) -> Result<Catalog> {
        let mut c: Catalog = serde_json::from_str(s).map_err(|e| CatalogError::Corrupt(e.to_string()))?;
        c.repair();
        Ok(c)
    }

    /// Repair snapshot invariants: map keys match struct ids, id counters > max used, stacks deduped/trimmed (>=2 members), invalid album parents moved to root, history <= [`HISTORY_LIMIT`].
    pub fn repair(&mut self) -> Vec<String> {
        self.repair_inner(true).into_iter().map(|n| n.message).collect()
    }

    /// [`Catalog::repair`] without the History trim: what a catalog read only to be imported from needs to hold together
    /// (nothing is written back to it, and the photos' own History is theirs to keep).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] // read by `transfer`, which is native-only
    pub(crate) fn repair_structure(&mut self) -> Vec<String> {
        self.repair_inner(false).into_iter().map(|n| n.message).collect()
    }

    /// What [`Catalog::repair`] would change, found on a copy: the catalog itself is not touched. For a store that is
    /// opened as it is (the v4 load) and reports the damage instead of putting it right.
    pub fn damage_found(&self) -> Vec<RepairNote> {
        self.clone().repair_inner(true)
    }

    fn repair_inner(&mut self, trim_history: bool) -> Vec<RepairNote> {
        let mut changed: Vec<RepairNote> = Vec::new();
        for (id, p) in self.photos.iter_mut() {
            if p.id != *id {
                changed.push(RepairNote::new(RepairKind::FiledAs, format!("photo {} was filed as {}", p.id.0, id.0)));
                Arc::make_mut(p).id = *id;
            }
            if trim_history && p.history.len() > HISTORY_LIMIT {
                let n = Arc::make_mut(p).trim_history();
                changed.push(RepairNote::new(
                    RepairKind::History,
                    format!("photo {}: {n} History step(s) beyond the newest {HISTORY_LIMIT} dropped", id.0),
                ));
            }
        }
        for (id, a) in self.albums.iter_mut() {
            if a.id != *id {
                changed.push(RepairNote::new(RepairKind::FiledAs, format!("collection {} was filed as {}", a.id.0, id.0)));
                a.id = *id;
            }
        }
        for (id, st) in self.stacks.iter_mut() {
            if st.id != *id {
                changed.push(RepairNote::new(RepairKind::FiledAs, format!("stack {} was filed as {}", st.id.0, id.0)));
                st.id = *id;
            }
        }
        let photos = &self.photos;
        self.stacks.retain(|id, st| {
            let mut seen = std::collections::HashSet::new();
            let before = st.photos.len();
            st.photos.retain(|p| photos.contains_key(p) && seen.insert(*p));
            if st.photos.len() != before {
                changed.push(RepairNote::new(
                    RepairKind::StackMembers,
                    format!("stack {}: {} missing or repeated photo(s) left out", id.0, before - st.photos.len()),
                ));
            }
            let keep = st.photos.len() >= 2;
            if !keep {
                changed.push(RepairNote::new(RepairKind::StackRemoved, format!("stack {} had fewer than two photos: removed", id.0)));
            }
            keep
        });
        // a photo in two stacks stays in the first
        let mut stacked = std::collections::HashSet::new();
        self.stacks.retain(|id, st| {
            let before = st.photos.len();
            st.photos.retain(|p| stacked.insert(*p));
            if st.photos.len() != before {
                changed.push(RepairNote::new(
                    RepairKind::StackShared,
                    format!("stack {}: {} photo(s) already in another stack left out", id.0, before - st.photos.len()),
                ));
            }
            st.photos.len() >= 2
        });
        // Which albums' folder link must go: the folder is missing or not a folder, or the link is on a loop of folders
        // (every album on a loop goes, so the result doesn't depend on which one a walk reached first). Each album is
        // walked up once and then counts as judged for every walk that reaches it, so this is linear in the number of
        // albums however the chains are arranged or numbered (CWE-407); an album that only hangs below a loop or a
        // missing folder stays under its own folder, which is then right.
        let mut cut: Vec<AlbumId> = Vec::new();
        let mut judged: std::collections::HashSet<AlbumId> = std::collections::HashSet::with_capacity(self.albums.len());
        for start in self.albums.keys().copied() {
            let mut path: Vec<AlbumId> = Vec::new();
            let mut at: std::collections::HashMap<AlbumId, usize> = std::collections::HashMap::new();
            let mut cur = start;
            while !judged.contains(&cur) {
                if let Some(first) = at.get(&cur) {
                    // back on the walk's own path: a loop
                    cut.extend(path.get(*first..).unwrap_or_default().iter().copied());
                    break;
                }
                at.insert(cur, path.len());
                path.push(cur);
                let Some(parent) = self.albums.get(&cur).and_then(|a| a.parent) else { break };
                if self.albums.get(&parent).is_some_and(|f| f.folder) {
                    cur = parent;
                } else {
                    cut.push(cur);
                    break;
                }
            }
            judged.extend(path);
        }
        cut.sort_unstable();
        for id in cut {
            if let Some(a) = self.albums.get_mut(&id)
                && let Some(p) = a.parent.take()
            {
                changed.push(RepairNote::new(
                    RepairKind::FolderLink,
                    format!("collection {}: its folder {} is missing, not a folder or inside it: moved to the top level", id.0, p.0),
                ));
            }
        }
        let past = |last: Option<u64>| last.map_or(1, |v| v.saturating_add(1));
        let (photo, album, stack) = (
            past(self.photos.keys().last().map(|k| k.0)),
            past(self.albums.keys().last().map(|k| k.0)),
            past(self.stacks.keys().last().map(|k| k.0)),
        );
        if self.next_photo < photo || self.next_album < album || self.next_stack < stack {
            changed.push(RepairNote::new(RepairKind::Counters, "id counters behind the ids in use: moved past them".into()));
            self.next_photo = self.next_photo.max(photo);
            self.next_album = self.next_album.max(album);
            self.next_stack = self.next_stack.max(stack);
        }
        if !changed.is_empty() {
            // stacks and albums changed outside `apply`: the lookups are built again when asked
            self.index = index::Indexes::default();
        }
        changed
    }

    /// Replay an op log (JSON lines) on top of `self`. A torn final line (crash mid-write) is ignored.
    pub fn replay(&mut self, log: &str) -> Result<usize> {
        let lines: Vec<&str> = log.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut n = 0;
        for (i, line) in lines.iter().enumerate() {
            match serde_json::from_str::<Op>(line) {
                Ok(op) => {
                    self.apply(op)?;
                    n += 1;
                }
                Err(e) if i + 1 == lines.len() => {
                    let _ = e;
                    break;
                }
                Err(e) => return Err(CatalogError::Corrupt(format!("log line {}: {e}", i + 1))),
            }
        }
        Ok(n)
    }

    pub fn op_to_log_line(op: &Op) -> String {
        let mut s = serde_json::to_string(op).unwrap_or_default();
        s.push('\n');
        s
    }
}

/// Whether `op` changes which albums a smart album tests: it adds or removes an album, or changes
/// rules (alone or in a batch).
fn changes_what_albums_test(op: &Op) -> bool {
    // listed kind by kind (as in `apply_inner`), so a new kind has to be put on one side
    match op {
        Op::AddAlbum { .. } | Op::RemoveAlbum { .. } | Op::SetAlbumRules { .. } => true,
        Op::Batch { ops } => ops.iter().any(changes_what_albums_test),
        Op::AddPhoto { .. }
        | Op::RemovePhoto { .. }
        | Op::SetDeleted { .. }
        | Op::SetLocal { .. }
        | Op::SetContent { .. }
        | Op::SetEmbeddedLens { .. }
        | Op::SetAsShotWb { .. }
        | Op::SetSensorNoise { .. }
        | Op::SetRating { .. }
        | Op::SetFlag { .. }
        | Op::SetLabel { .. }
        | Op::SetMeta { .. }
        | Op::SetCaptured { .. }
        | Op::SetFile { .. }
        | Op::Relink { .. }
        | Op::SetCompanion { .. }
        | Op::SetAnalysis { .. }
        | Op::SetCullReport { .. }
        | Op::SetDevelop { .. }
        | Op::SetVersions { .. }
        | Op::SetHistory { .. }
        | Op::PushHistory { .. }
        | Op::SetHistoryCursor { .. }
        | Op::SetBefore { .. }
        | Op::SetExported { .. }
        | Op::SetMergeSources { .. }
        | Op::RenameAlbum { .. }
        | Op::MoveAlbum { .. }
        | Op::SetAlbumOrder { .. }
        | Op::SetAlbumLabel { .. }
        | Op::SetAlbumPhotos { .. }
        | Op::SetAlbumCover { .. }
        | Op::AddStack { .. }
        | Op::RemoveStack { .. }
        | Op::SetStack { .. }
        | Op::SetLabelName { .. }
        | Op::SetBrowsed { .. }
        | Op::SetKeyword { .. }
        | Op::SetFolderRecord { .. }
        | Op::SetAlbumCreation { .. }
        | Op::SetAlbumPhotoOrder { .. }
        | Op::SetKind { .. }
        | Op::SetPreview { .. }
        | Op::SetRemote { .. }
        | Op::SetSavedLocation { .. }
        | Op::SetVideoMeta { .. }
        | Op::SetVideoPoster { .. }
        | Op::SetVideoTrim { .. }
        | Op::SetXmpStamp { .. }
        | Op::SetEmbeddedStamp { .. }
        | Op::SetRewritten { .. }
        | Op::SetSha1 { .. }
        | Op::AddVignettingMap { .. }
        | Op::SetVignettingMapState { .. }
        | Op::ImportChunk { .. }
        | Op::ImportUnchunk { .. }
        | Op::ImportStatus { .. }
        | Op::ImportDrop { .. } => false,
    }
}

/// What `op` would do to `graph`, as far as loops go (which album tests which), without the
/// checks `apply` makes: an op it would refuse is refused there. `edited` gets the albums the op
/// is about, with their name when the op brings it.
fn foresee<'a>(graph: &mut AlbumGraph, op: &'a Op, edited: &mut Vec<(AlbumId, Option<&'a str>)>) {
    match op {
        Op::AddAlbum { album } => {
            // an id that is taken stays as it is: `apply` refuses the add
            if let std::collections::hash_map::Entry::Vacant(slot) = graph.leads_to.entry(album.id) {
                slot.insert(album.smart.as_deref().map(Filter::albums_tested));
                edited.push((album.id, Some(album.name.as_str())));
            }
        }
        Op::RemoveAlbum { id } => {
            graph.leads_to.remove(id);
        }
        Op::SetAlbumRules { id, rules } => {
            // only a smart album has rules: `apply` refuses them for another
            if let Some(tested) = graph.leads_to.get_mut(id).filter(|t| t.is_some()) {
                *tested = Some(rules.albums_tested());
                edited.push((*id, None));
            }
        }
        Op::Batch { ops } => ops.iter().for_each(|op| foresee(graph, op, edited)),
        _ => {}
    }
}

/// What a repair changes (or, for [`Catalog::damage_found`], would change), by kind, so that whoever shows it needs no
/// reading of the message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RepairKind {
    /// A photo, collection or stack filed under an id that isn't its own.
    FiledAs,
    /// A photo with more History steps than [`HISTORY_LIMIT`].
    History,
    /// A stack naming a photo that isn't there, or naming one twice.
    StackMembers,
    /// A stack with fewer than two photos.
    StackRemoved,
    /// A photo in more than one stack.
    StackShared,
    /// A collection whose folder is missing, not a folder, or inside itself.
    FolderLink,
    /// An id counter behind the ids in use.
    Counters,
}

/// One change of a repair: what kind, and the sentence for a log or a message.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct RepairNote {
    pub kind: RepairKind,
    pub message: String,
}

impl RepairNote {
    fn new(kind: RepairKind, message: String) -> RepairNote {
        RepairNote { kind, message }
    }
}

/// Which album tests which: what a smart album's photos depend on beyond its own rules. Made in
/// one look at the albums, for questions about all of them.
struct AlbumGraph {
    /// Every album; `Some(albums its rules test)` for a smart album, `None` for any other.
    leads_to: std::collections::HashMap<AlbumId, Option<Vec<AlbumId>>>,
}

impl AlbumGraph {
    fn of<'a>(albums: impl Iterator<Item = &'a Album>) -> AlbumGraph {
        AlbumGraph { leads_to: albums.map(|a| (a.id, a.smart.as_deref().map(Filter::albums_tested))).collect() }
    }

    /// The smart albums that lead back to themselves: those in a ring of albums leading to one
    /// another (a strongly connected part of more than one album), or testing themselves. One
    /// walk over the albums (Tarjan's, with its own stack rather than recursion: a chain of
    /// thousands of albums must not overflow the call stack).
    fn on_a_loop(&self) -> std::collections::BTreeSet<AlbumId> {
        // only what tests an album can be on a ring: number those
        let testing: Vec<(AlbumId, &[AlbumId])> =
            self.leads_to.iter().filter_map(|(id, tested)| tested.as_deref().filter(|t| !t.is_empty()).map(|t| (*id, t))).collect();
        let number: std::collections::HashMap<AlbumId, usize> = testing.iter().enumerate().map(|(i, (id, _))| (*id, i)).collect();
        let leads: Vec<Vec<usize>> = testing.iter().map(|(_, t)| t.iter().filter_map(|to| number.get(to).copied()).collect()).collect();
        const UNSEEN: usize = usize::MAX;
        let n = testing.len();
        // when each was first reached, the earliest still-open album it leads back to, the open
        // ones in the order reached, and whether each ended up on a ring
        let (mut reached, mut back) = (vec![UNSEEN; n], vec![0usize; n]);
        let (mut open, mut is_open, mut ringed) = (Vec::new(), vec![false; n], vec![false; n]);
        let mut clock = 0usize;
        for root in 0..n {
            if reached[root] != UNSEEN {
                continue;
            }
            // (album, how many of its leads were followed)
            let mut walk: Vec<(usize, usize)> = vec![(root, 0)];
            while let Some(&(v, followed)) = walk.last() {
                if followed == 0 && reached[v] == UNSEEN {
                    reached[v] = clock;
                    back[v] = clock;
                    clock += 1;
                    open.push(v);
                    is_open[v] = true;
                }
                if let Some(&w) = leads[v].get(followed) {
                    if let Some(top) = walk.last_mut() {
                        top.1 += 1;
                    }
                    if reached[w] == UNSEEN {
                        walk.push((w, 0));
                    } else if is_open[w] {
                        back[v] = back[v].min(reached[w]);
                    }
                    continue;
                }
                // every lead of `v` followed: it closes, and with it the ring it is the first of
                walk.pop();
                if let Some(&(parent, _)) = walk.last() {
                    back[parent] = back[parent].min(back[v]);
                }
                if back[v] == reached[v] {
                    let mut ring = Vec::new();
                    while let Some(w) = open.pop() {
                        is_open[w] = false;
                        ring.push(w);
                        if w == v {
                            break;
                        }
                    }
                    if ring.len() > 1 || leads[v].contains(&v) {
                        ring.into_iter().for_each(|w| ringed[w] = true);
                    }
                }
            }
        }
        testing.iter().zip(&ringed).filter(|(_, ringed)| **ringed).map(|((id, _), _)| *id).collect()
    }
}

/// How siblings are listed: folders first, then the ones with a place of their own by it, then by
/// name; the id settles any tie.
fn album_order_key(a: &Album) -> (bool, bool, u32, String, AlbumId) {
    (!a.folder, a.order.is_none(), a.order.unwrap_or(0), a.name.to_lowercase(), a.id)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_album_loops;
#[cfg(test)]
mod tests_album_order;
#[cfg(test)]
mod tests_any_of;
#[cfg(test)]
mod tests_background;
#[cfg(test)]
mod tests_backup_prune;
#[cfg(test)]
mod tests_checksums;
#[cfg(test)]
mod tests_close;
#[cfg(test)]
mod tests_copies_of;
#[cfg(test)]
mod tests_cull;
#[cfg(test)]
mod tests_custom_order;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_damaged_format;
#[cfg(test)]
mod tests_embedded_state;
#[cfg(test)]
mod tests_folder_index;
#[cfg(test)]
mod tests_folder_moves;
#[cfg(test)]
mod tests_folder_records;
#[cfg(test)]
mod tests_folder_union;
#[cfg(test)]
mod tests_folders;
#[cfg(test)]
mod tests_follow;
#[cfg(test)]
mod tests_format_version;
#[cfg(test)]
mod tests_id_guards;
#[cfg(test)]
mod tests_import_remap;
#[cfg(test)]
mod tests_imports;
#[cfg(test)]
mod tests_index;
#[cfg(test)]
mod tests_journal;
#[cfg(test)]
mod tests_large_batch;
#[cfg(test)]
mod tests_local;
#[cfg(test)]
mod tests_lock;
#[cfg(test)]
mod tests_log_thread;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_manifest;
#[cfg(test)]
mod tests_non_finite;
#[cfg(test)]
mod tests_open_writes_nothing;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_publish;
#[cfg(test)]
mod tests_quality;
#[cfg(test)]
mod tests_random_worlds;
#[cfg(test)]
mod tests_record;
#[cfg(test)]
mod tests_repair;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_replay;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_restore;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_restore_journal;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_restore_lineage;
#[cfg(test)]
mod tests_robust;
#[cfg(test)]
mod tests_rule_readability;
#[cfg(test)]
mod tests_search_text;
#[cfg(test)]
mod tests_sort_cache;
#[cfg(test)]
mod tests_tally;
#[cfg(test)]
mod tests_torn;
#[cfg(test)]
mod tests_torn_append;
#[cfg(test)]
mod tests_unreadable;
#[cfg(test)]
mod tests_upgrade_backup;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_v4;
#[cfg(test)]
mod tests_video;
#[cfg(test)]
mod tests_volume_key;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_writer_guards;
