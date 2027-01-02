//! The the app engine façade.
//!
//! Every user-visible action is a command with a stable id (`photo.rate`, `develop.set`,
//! `album.create`, `mask.add`…) and JSON parameters. The egui UI, the CLI, the control channel and
//! the MCP server all go through [`Session::execute`].
//!
//! State: a [`Catalog`] (mutated only by ops, so every change is undoable and journaled), the
//! library view (filter/sort/source), the selection, the develop clipboard, presets, and caches
//! of decoded source proxies. Rendering is done by [`RenderJob`]s that are `Send` so frontends can
//! run them off the UI thread.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

// Model/cache types remain available without linking the optional inference crate.
#[cfg(not(feature = "denoise"))]
extern crate lcc_denoise_core as lcc_denoise;

pub mod activity;
#[cfg(any(feature = "sam", test))]
mod analysis_pool;
pub mod app_store;
#[cfg(not(target_arch = "wasm32"))]
pub mod apple_photos;
pub mod availability;
mod background_merge;
#[cfg(not(target_arch = "wasm32"))]
pub mod backup_task;
pub mod base64;
pub mod base_curves;
pub mod before_group;
pub(crate) mod bg_refresh;
pub mod bounded_read;
pub(crate) mod camera_preview;
pub mod camera_profiles;
pub mod capture_one_catalog;
pub mod capture_one_develop;
pub mod change_report;
pub mod chart_profiling;
pub mod cmd;
pub mod colour_export;
pub mod concepts_store;
pub mod config;
pub mod control_auth;
pub mod creations;
pub mod crs;
pub mod crs_masks;
pub mod crs_point_color;
pub(crate) mod decode_share;
pub mod demo;
pub mod denoise;
pub mod desktop;
#[cfg(not(target_arch = "wasm32"))]
pub mod device_sync;
pub mod devices;
pub mod disk_delete;
pub mod display;
pub mod dng_update;
pub mod dng_validate;
pub mod doc_path;
pub mod duplicates;
pub mod dust_map;
pub mod email;
pub mod embedded_sync;
pub mod enhance;
mod errors;
pub mod expand;
pub mod export;
pub mod export_hdr_preview;
mod export_jpeg_meta;
pub mod export_video;
pub mod export_warnings;
pub mod eye_cull;
pub mod eye_prep;
pub mod eye_store;
pub mod eyes;
pub mod face_download;
#[cfg(not(target_arch = "wasm32"))]
mod face_gallery;
#[cfg(not(target_arch = "wasm32"))]
mod face_prototypes;
#[cfg(not(target_arch = "wasm32"))]
mod face_suggestions;
pub mod face_thumbs;
pub mod face_tiles;
#[cfg(not(target_arch = "wasm32"))]
mod faces_cluster;
#[cfg(not(target_arch = "wasm32"))]
mod faces_index;
#[cfg(not(target_arch = "wasm32"))]
mod faces_worker;
pub mod files;
pub mod filter_plugins;
pub mod finishing;
#[cfg(not(target_arch = "wasm32"))]
mod focus_scan;
#[cfg(not(target_arch = "wasm32"))]
pub mod folder_notify;
pub mod folder_watch;
pub mod fonts;
pub mod genfill;
#[cfg(not(target_arch = "wasm32"))]
mod genfill_records;
pub mod genfill_send;
#[cfg(not(target_arch = "wasm32"))]
mod genfill_upload;
pub mod guard;
pub mod hdr_texture;
pub mod history_groups;
pub mod identity;
pub mod import;
mod import_move;
pub mod import_question;
#[cfg(not(target_arch = "wasm32"))]
pub mod import_run;
#[cfg(not(target_arch = "wasm32"))]
pub mod import_turn;
#[cfg(not(target_arch = "wasm32"))]
pub mod instance;
mod io_sched;
pub mod job_memory;
pub mod legacy;
pub mod lens_download;
pub mod lens_profiles;
pub mod library;
mod lightroom_albums;
mod lightroom_archive;
pub mod lightroom_catalog;
pub mod lightroom_folder;
pub mod lightroom_import;
pub mod lightroom_job;
pub(crate) mod lightroom_labels;
mod lightroom_map;
mod lightroom_print;
#[cfg(not(target_arch = "wasm32"))]
pub mod lightroom_publish;
mod lightroom_smart;
mod lightroom_sqlite;
#[cfg(not(target_arch = "wasm32"))]
mod lightroom_stream;
pub mod linear_dng;
pub mod link;
pub mod logging;
pub mod machine_test;
pub mod mask_coverage;
pub mod media;
pub mod memory;
pub mod merge;
pub mod merge_layers;
mod merge_pixel_shift;
pub mod midi;
/// The shared AI backend's queue and activity row (#491).
pub mod ml;
mod model_download;
pub mod notice;
pub mod open_path;
pub mod originals;
mod people_smart;
pub mod people_store;
pub mod phash;
pub mod phash_store;
pub mod placement;
#[cfg(not(target_arch = "wasm32"))]
pub mod plugin_background;
pub mod prep;
pub mod preset_import;
pub mod preset_luminar;
pub mod preset_xmp;
pub mod presets;
mod presets_save;
pub mod presets_smart;
pub mod pressure_watch;
pub mod profile_bodies;
pub mod profile_edits;
pub mod profile_refs;
pub mod proof;
pub mod quality_scan;
pub mod raw_decoder;
pub mod refusal;
#[cfg(not(target_arch = "wasm32"))]
pub mod remote;
pub mod rename;
pub mod render_dng;
#[cfg(not(target_arch = "wasm32"))]
pub mod restore_caches;
#[cfg(not(target_arch = "wasm32"))]
pub mod restore_session;
#[cfg(not(target_arch = "wasm32"))]
pub mod restore_task;
pub mod run_presets;
pub mod said;
pub mod scene_disk;
pub mod sched;
pub mod segment;
pub mod sensor_maps;
pub mod sidecar;
mod sidecar_owner;
pub use sidecar_owner::path_key;
#[cfg(not(target_arch = "wasm32"))]
mod sidecar_writer;
mod skip_record;
pub mod slideshow_legacy;
pub mod smart;
pub mod smart_masks;
mod source_colour;
#[cfg(not(target_arch = "wasm32"))]
mod source_colour_scan;
pub mod source_report;
pub mod source_rules;
pub mod sparse_read;
pub mod spill;
pub mod subject_store;
pub mod sync;
mod sync_same;
pub mod template_folders;
pub mod text;
pub mod timelapse;
pub mod torn;
pub mod ui_languages;
#[cfg(not(target_arch = "wasm32"))]
pub mod update;
pub mod upright_jobs;
pub mod video;
mod view;
mod view_undo;
pub use view_undo::ViewState;
pub mod vignetting_calibration_io;
pub mod vignetting_calibration_library;
pub mod vignetting_calibration_placement;
pub mod walk;
pub mod xmp_look;

use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
pub use cmd::catalog::caches_left_out as catalog_backup_left_out;
#[cfg(not(target_arch = "wasm32"))]
pub use cmd::catalog::linked_left_out as catalog_backup_linked_left_out;
pub use cmd::plugin_filters::ROLL_KEY;
pub use cmd::{CommandInfo, CommandSpec, canonical_id, command_specs, find_command};
pub use errors::{AiModel, ErrorKind, add_error_fields};
pub use fonts::{CraftFont, craft_fonts};
use lcc_catalog::{Catalog, Filter, Op, PhotoId, Sort};
use lcc_develop::DevelopSettings;
/// A measurement's status line (`_status`, ABI v1.1, #1398), for the Plug-in Filters panel.
pub use lcc_filters::analysis_status as plugin_analysis_status;
/// A filter parameter's key as a label, for a parameter that declares none.
pub use lcc_filters::humanise as plugin_param_label;
pub use media::{RenderJob, SourceLevel};
use serde_json::Value;
pub use view::{Browse, CustomOrderSource, FilterChip, LibrarySource, Selection, SelectionState, UnionMember, filter_chips};
pub use {lcc_catalog as catalog, lcc_develop as develop, lcc_gpu as gpu, lcc_pipeline as pipeline};

/// [`Session::before_step`]: the commit count and the length of the queue of ops not yet written to the library's log.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BeforeStep {
    commits: u64,
    log: usize,
}

/// One step a command has just committed ([`Session::committed_step`]), to take back if the command then fails.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CommittedStep {
    commits: u64,
    /// The undo stack's length with the step on top.
    undo_len: usize,
    /// Where the step's op waits in the queue for the library's log, while it hasn't been written.
    pending: Option<usize>,
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("unknown command `{0}`")]
    UnknownCommand(String),
    #[error("command `{0}` is not available right now: {1}")]
    Disabled(String, String),
    #[error("invalid parameters for `{cmd}`: {msg}")]
    BadParams { cmd: String, msg: String },
    #[error("{0}")]
    Catalog(#[from] lcc_catalog::CatalogError),
    /// The command's change is applied (in memory, undoable) but its journal records could not
    /// be written. They stay queued and are written by the next successful save.
    #[error("saved in memory but not written to disk: {0}; the app will retry")]
    NotSaved(String),
    /// Another process (the app, the CLI, another computer) has the library open.
    #[error("{0}")]
    LibraryInUse(String),
    /// The folder (or file) asked for is a Lightroom Classic or Capture One catalog or part of one, not a
    /// library of the app (issue #891): nothing was created or opened. `catalog`: the `.lrcat` or `.cocatalogdb`
    /// to import with `library.importLightroom`, when one was found.
    #[error("{}", lightroom_folder::refusal(path, catalog.as_deref()))]
    LightroomCatalog { path: std::path::PathBuf, catalog: Option<std::path::PathBuf> },
    /// The work was cancelled (by the person, an agent or a newer request): not a failure.
    #[error("{0}")]
    Cancelled(String),
    /// The feature needs `model`, which is not installed (or still downloading): a frontend
    /// offers its download (terms first) on [`ErrorKind::ModelMissing`], not on the message.
    #[error("{msg}")]
    ModelMissing { model: AiModel, msg: String },
    /// The job needs more than this computer can give it; `refusal` has the figures.
    #[error("{msg}")]
    ResourceLimit { refusal: refusal::Refusal, msg: String },
    /// The command asks before it goes on (a large print, an import that updates photos …); nothing ran.
    #[error("{msg}")]
    NeedsConfirmation { question: import_question::Question, msg: String },
    /// An import (or the taking back of one) began and did not come to its end. What it had done stays, and it can go on;
    /// `report` is the result it would have returned, as far as it got.
    #[error("{msg}")]
    ImportStopped { how: import_question::StoppedHow, report: Box<Value>, msg: String },
    /// An Apple Photos import reached Photos and failed, perhaps partway. `job` is what `export.photosImports` tells of
    /// it (its number, and what Photos had added): a one-shot process can't ask afterwards.
    #[error("{msg}")]
    PhotosImportFailed { job: Box<Value>, msg: String },
    /// The catalog in memory was left half changed by an internal error and was not saved ([`torn`]). `state` says what
    /// became of the library: a frontend decides on it, not on the message.
    #[error("{msg}")]
    LibraryTorn { state: torn::TornState, msg: String },
    /// The drive is full: the change is applied in memory and queued, as for [`EngineError::NotSaved`], and the app will
    /// retry. Told by the I/O error's kind, never by its text.
    #[error("saved in memory but not written to disk: {0}; the app will retry")]
    DiskFull(String),
    #[error("{0}")]
    Other(String),
}

/// The diagnostics outcome of an engine error (issue #1363): a cancel, or a job that waits for a yes, is
/// `cancelled` (nothing ran); anything else `failed`.
pub(crate) fn diag_outcome(e: &EngineError) -> lcc_diag::Outcome {
    let cancelled = |how: &import_question::StoppedHow| *how == import_question::StoppedHow::Cancelled;
    if matches!(e, EngineError::Cancelled(_) | EngineError::NeedsConfirmation { .. })
        || matches!(e, EngineError::ImportStopped { how, .. } if cancelled(how))
    {
        lcc_diag::Outcome::Cancelled
    } else {
        lcc_diag::Outcome::Failed
    }
}

pub type Result<T> = std::result::Result<T, EngineError>;

/// Why [`Session::analysis_frame`] / [`Session::attach_masks`] have no frame to convert positions through: a closed
/// list, so callers branch on the reason instead of on a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameRefusal {
    /// The photo is not in the catalog.
    NoPhoto,
    /// The catalog holds no size for the photo, so no frame can be drawn.
    NoSize,
    /// The photo's automatic Upright (Auto, Level, Vertical, Full) has no stored analysis: the render solves it per
    /// photo, and a frame built here would carry none of it.
    UprightPending,
}

impl std::fmt::Display for FrameRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FrameRefusal::NoPhoto => "no such photo",
            FrameRefusal::NoSize => "the library holds no size for this photo (reload its file first)",
            FrameRefusal::UprightPending => {
                "this photo's automatic Upright has not been analysed yet, so positions on it cannot be placed; let the Upright analysis finish (or set Upright to Off) and run this again"
            }
        })
    }
}

/// One undo step: the inverse op and a label.
#[derive(Clone, Debug)]
pub struct UndoEntry {
    pub label: String,
    pub op: Op,
    /// A folder to rename on disk (`from` → `to`) before `op` is applied: Rename / Move Folder
    /// (whose `op` relinks the photos inside). Never overwrites; refused when `to` exists. An
    /// empty `to` removes the (empty) folder `from`, an empty `from` creates `to` (Create Folder).
    pub folder: Option<FolderMove>,
    /// A camera profile file to put back (Replace Camera Profile): its bytes before the step.
    pub profile: Option<chart_profiling::ProfileSwap>,
    /// Inverses of logged path corrections from a partially failed history step.
    pub(crate) retry_inverse: Vec<Op>,
    /// Sidecars still separated from their photo after a failed move or rollback.
    pub(crate) retry_sidecars: Vec<rename::SidecarMove>,
    /// The step moves files (Rename Photos, Move to Folder): its `SetCompanion` ops are moves of the companion JPEG
    /// files, also in a step where no photo file changes its name. A folder rename, move or relink, and an import,
    /// re-point records at companions that are already there and move nothing ([`Session::file_moves`]).
    pub(crate) moves_companions: bool,
    /// The photos the step pointed at a written copy of their file, whose record of the file it left it holds
    /// ([`embedded_sync::repoint_written_copy`]): a later write into the copy does not take that out of the step.
    pub(crate) repointed: Vec<PhotoId>,
    /// Destination sidecars (an XMP packet) that the step this one reverses found holding its source sidecar's packet
    /// already, and so dropped the source beside it. A packet that was there before may be another file's, so applying
    /// this step copies those back to the source's name rather than moving them, and the world is as it was before the
    /// step ([`rename::move_all_keeping`]). Replaced by the same list for the step that reverses this one.
    pub(crate) kept_sidecars: Vec<std::path::PathBuf>,
    /// A navigation step (a new source, filter or selection): the view to put back, and the one
    /// that undoes that. `op` is then empty: nothing in the catalog changes ([`view_undo`]).
    pub(crate) view: Option<view_undo::ViewStep>,
    /// The selection an edit was made on, put back by its Undo ([`view_undo::SelectionMemo`]).
    pub(crate) selection: Option<view_undo::SelectionMemo>,
}

/// `step` with `first` ahead of it, as one op; `step` itself where there is nothing to put ahead.
fn after(first: Vec<Op>, step: Op) -> Op {
    if first.is_empty() {
        return step;
    }
    let mut ops = first;
    match step {
        Op::Batch { ops: rest } => ops.extend(rest),
        step => ops.push(step),
    }
    Op::Batch { ops }
}

/// The one photo an undo step changes, when it changes exactly one through its edit, rating, flag,
/// label, metadata or versions (`depth` bounds nested batches).
fn single_photo(op: &Op, depth: usize) -> Option<PhotoId> {
    match op {
        Op::SetDevelop { id, .. }
        | Op::SetRating { id, .. }
        | Op::SetFlag { id, .. }
        | Op::SetLabel { id, .. }
        | Op::SetMeta { id, .. }
        | Op::SetVersions { id, .. }
        | Op::SetHistory { id, .. }
        | Op::PushHistory { id, .. }
        | Op::SetHistoryCursor { id, .. }
        | Op::SetBefore { id, .. } => Some(*id),
        Op::Batch { ops } if depth < 8 => {
            let mut ids = ops.iter().map(|o| single_photo(o, depth + 1));
            let first = ids.next()??;
            ids.all(|id| id == Some(first)).then_some(first)
        }
        _ => None,
    }
}

/// A folder renamed or moved on disk as part of an undo step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderMove {
    pub from: String,
    pub to: String,
}

impl FolderMove {
    fn reversed(&self) -> Self {
        Self { from: self.to.clone(), to: self.from.clone() }
    }
}

/// An in-progress slider drag / brush stroke: one undo step when it ends.
#[derive(Clone, Debug)]
pub struct Interaction {
    /// Which interaction this is: each one begun gets its own number, so whoever began it can tell it from another
    /// of the same name on the same photo.
    pub serial: u64,
    pub label: String,
    pub photo: PhotoId,
    pub original: Arc<DevelopSettings>,
    /// Whether an edit during the interaction changed the crop itself. If none did, the crop the
    /// photo shows was fitted by Constrain Crop, and the final commit starts again from the original
    /// crop, so Auto Sync carries the edit and not the active photo's fitted crop.
    pub crop_edited: bool,
    /// Other photos edited live along with the active one (a multi-photo edit: each nudged from
    /// its own value as it goes), with their settings before. They join the same undo step.
    pub others: Vec<(PhotoId, Arc<DevelopSettings>)>,
    /// With Auto Sync on, the other selected photos and their settings when the interaction began:
    /// they follow the active photo live (each set to its value, as at the commit) and go back with it.
    pub along: Vec<(PhotoId, Arc<DevelopSettings>)>,
}

/// The photos of the current source, counted ([`Session::source_total`]).
struct SourceTotal {
    key: String,
    tally: lcc_catalog::tally::FilterTally,
    /// The clock's minute the count is of, for a source whose rules read the clock.
    minute: Option<String>,
}

/// The most photos an edit may touch for the view to follow it photo by photo; a larger edit is worked out whole.
const MAX_FOLLOWED: usize = 256;

/// The established clock precision for relative-date views and sidebar counts.
fn clock_minute(now: &str) -> &str {
    now.get(..16).unwrap_or(now)
}

/// Whether a query can change membership without a catalog edit, including the smart albums it tests.
fn filter_depends_on_clock(filter: &Filter, catalog: &Catalog) -> bool {
    filter.depends_on_now() || albums_depend_on_clock(catalog, filter.albums_tested())
}

/// Whether any of `albums` is a smart album whose rules use today's date, or test a smart album whose rules do.
fn albums_depend_on_clock(catalog: &Catalog, albums: Vec<lcc_catalog::AlbumId>) -> bool {
    let mut pending = albums;
    let mut seen = std::collections::HashSet::new();
    while let Some(id) = pending.pop() {
        if !seen.insert(id) {
            continue;
        }
        let Some(smart) = catalog.album(id).and_then(|album| album.smart.as_deref()) else { continue };
        if smart.depends_on_now() {
            return true;
        }
        pending.extend(smart.albums_tested());
    }
    false
}

/// Source of [`Session::visible_shared`] generations (process-wide, so two sessions never share one).
static VISIBLE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static INTERACTION_SERIAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static LIBRARY_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub struct Session {
    library_generation: u64,
    /// Auto Sync: edits to the active photo also change the other selected photos (the settings
    /// that changed, nothing else).
    pub auto_sync: bool,
    /// How many edits Auto Sync has carried to the other selected photos outside a slider drag (a
    /// click on a slider track, a typed value, a key step). A frontend that sees it change knows the
    /// other photos' pictures are out of date and waits for the edits to pause before rendering them.
    pub synced_edits: u64,
    /// The values Auto (`develop.auto`) last set on each photo this session: while a photo's tone
    /// sliders still hold them, Auto is shown as applied ([`Session::auto_is_current`]). Not saved.
    pub auto_applied: std::collections::HashMap<PhotoId, [f64; 8]>,
    pub catalog: Catalog,
    pub source: LibrarySource,
    /// The sources shown together (`library.source {sources}`), the one [`Session::source`] names first; empty when
    /// one source is shown. Only read through [`Session::union`], which drops it once something else changed
    /// `source` (another command showing a folder on disk, an import).
    pub(crate) source_union: Vec<UnionMember>,
    /// The catalog revision [`Session::source_union`]'s members were last found to exist at.
    union_checked: Option<u64>,
    /// The month/day shown by Memories, as `MM-DD`; choosing a Memories source updates this.
    pub(crate) memories_day: String,
    /// The sources `library.source` showed, for Go Back / Go Forward (`library.sourceBack`); not saved.
    pub(crate) source_history: view::SourceHistory,
    pub filter: Filter,
    /// The filter `library.toggleFilters` put aside (Library > Enable Filters off); not persisted.
    pub(crate) shelved_filter: Option<Filter>,
    pub sort: Sort,
    /// The sort the view had before it opened a collection or folder in its own Custom Order
    /// ([`Session::follow_custom_order`]): put back when the view leaves for a source with none,
    /// unless a sort was chosen meanwhile. Not saved.
    pub(crate) sort_before_custom: Option<Sort>,
    pub selection: Selection,
    /// Whether a change of the view is a step of the history (off while the app moves the view by
    /// itself: an import showing its photos).
    record_view_steps: bool,
    /// The module on screen, as the app reports it ([`Session::module_switched`]).
    pub module: String,
    /// The module an Undo or Redo brought back, until the app has switched to it.
    module_request: Option<String>,
    /// The grid order for the current source/filter/sort (cached by catalog revision).
    /// Shared, so frontends can hold it across frames without copying ([`Session::visible_shared`]).
    visible: Arc<[PhotoId]>,
    visible_key: Option<(u64, String)>,
    /// The minute used for a cached view whose rules depend on the session clock.
    visible_clock_minute: Option<String>,
    /// A view holds the photos it shows until it is refreshed (`library.holdView`): an edit that makes a photo stop
    /// matching a smart album's rules, Picks or the filter bar leaves it where it is. Off: the photo goes at once.
    pub hold_view: bool,
    /// The view last worked out, the catalog's revision then, and the photos in it before stacks are arranged.
    /// A small edit is followed from it: only the photos the edit touched are asked about again and put at their
    /// place in the order ([`Session::visible`]). It is also what a held view holds ([`Session::hold_view`]).
    /// Another source, filter or sort is another view, and so is a smart album whose rules were changed.
    base: Option<(String, u64, Vec<PhotoId>)>,
    /// Select All (`library.selectAll`) was the last change to the selection, in the view named here: while the
    /// selection is still exactly what the view shows, photos that join the view (an import still adding them)
    /// join the selection too.
    pub(crate) all_selected: Option<String>,
    /// Show Alternatives is on: the original photo, and the view to go back to.
    pub alternatives: Option<cmd::alternatives::Alternatives>,
    /// How many times the view followed an edit from the list it had, and how many times it was worked out from
    /// every photo (`ui.inspect` → `perf`): what tells a slow library from a slow edit.
    pub view_followed: u64,
    pub view_worked_out: u64,
    /// Publish counts kept between asks ([`cmd::publish::counted`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) publish_counts: cmd::publish::PublishCounts,
    /// Each published collection's album and its service id, from `publish.json` ([`cmd::publish::is_published_collection`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) publish_albums: std::collections::HashMap<lcc_catalog::AlbumId, String>,
    /// The publish services that send only the top photo of each stack (`ServiceConfig::stack_tops_only`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) publish_stack_tops: std::collections::HashSet<String>,
    /// Tests: work the view out whole every time (what following has to equal).
    #[cfg(test)]
    never_follow: bool,
    /// Identifies the current `visible` list: a new value (unique in the process) every time it
    /// is recomputed, so frontends can key their per-view caches on it instead of hashing the ids.
    visible_gen: u64,
    /// Photos in the current source with no filter on: kept up to date from what each edit touched, like the view.
    total: Option<SourceTotal>,
    /// How many times [`Session::source_total`] followed an edit photo by photo, took the count from the pass that
    /// built the view, and counted every photo (`ui.inspect` → `perf`, tests).
    pub total_followed: u64,
    pub total_from_view: u64,
    pub total_counted: u64,
    pub undo: Vec<UndoEntry>,
    /// While a long run (a synchronize) is still putting its steps into the history, the run's
    /// token: the history keeps every step then, so the run can fold them into one whole step
    /// before the bound applies ([`Session::hold_undo`]). Dead (or never set) when no run holds it.
    undo_hold: std::sync::Weak<()>,
    /// Set while a run puts one of its own steps into the history ([`Session::run_step`]).
    in_run_step: bool,
    /// A run has put a step into the history under the current hold: from then on any other
    /// commit (an edit between its steps) ends the hold at once, as the steps can't be folded.
    hold_stepped: bool,
    /// Undo steps committed in this session, ever (the history drops its oldest past 1000, so
    /// its length can't tell how many steps a command just made; see [`Session::commits`]).
    commits: u64,
    /// Undo steps the history has dropped past its 1000 ([`Session::undo_mark`]).
    undo_dropped: u64,
    pub redo: Vec<UndoEntry>,
    /// Exact filesystem repairs from discarded history; catalog inverses stay discarded.
    pub(crate) pending_sidecar_repairs: Vec<rename::SidecarMove>,
    pub interaction: Option<Interaction>,
    /// What the last command changed, for the on-screen overlay ([`change_report`]).
    pub last_change: Option<change_report::ChangeReport>,
    change_seq: u64,
    /// Live changes applied without an undo step (a drag in progress): counted, so the command
    /// that made one reports it.
    silent_changes: u64,
    /// Set by a command whose change must not rewrite the photo's XMP sidecar even with auto-write on
    /// (a catalog-only edit of data the sidecar writer does not emit); consumed when the command ends.
    pub(crate) skip_auto_write: bool,
    /// The import run that holds the library, while there is one ([`import_turn::ImportRun`]): in memory only, never stored. It is
    /// what refuses a restore, a library switch and a second import; it ends when the run is dropped, or when a library is
    /// opened (a reopen after a tear included).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) import_run: std::sync::Weak<import_turn::RunToken>,
    /// Photos whose sidecar the command's automatic write leaves out: a sidecar was just read onto them (their own
    /// ones: [`Session::commit_sidecar_reads`]), where `skip_auto_write` leaves out every photo of the command; consumed
    /// when the command ends.
    pub(crate) skip_auto_write_of: Vec<PhotoId>,
    /// The library's `people.json` (roles, appearance examples), loaded when first needed.
    pub(crate) people: people_smart::PeopleState,
    pub(crate) concepts: concepts_store::ConceptState,
    pub(crate) appearance: identity::Appearance,
    /// The folder metadata save or read waiting for `folder.metadataPump` ([`cmd::folder_metadata`]); dropped when another library opens.
    pub(crate) folder_metadata: Option<cmd::folder_metadata::FolderMetadataJob>,
    /// Which metadata categories go into image files, and whether pending changes are written when quitting ([`embedded_sync`]).
    pub embedded: embedded_sync::EmbeddedPrefs,
    /// The image-file metadata job waiting for its pump; dropped when another library opens.
    pub embedded_run: embedded_sync::Run,
    /// Where the app runs: what can be done with image files there ([`embedded_sync::Host`]).
    pub host: embedded_sync::Host,
    /// A catalog read off the interface's thread ([`library::load_catalog`]) waiting for the
    /// next [`Session::open_library`] of its folder, which takes it instead of reading it again.
    pub(crate) staged_catalog: Option<library::LoadedCatalog>,
    /// The order of Reload from Disk runs, so an older one finishing late is dropped ([`cmd::reload`]).
    pub(crate) reload_tickets: cmd::reload::Tickets,
    /// Photos whose automatic XMP sidecar write failed (their folder offline, read-only or full), written again by
    /// [`Session::retry_unsaved_sidecars`] once their file is reachable.
    pub(crate) unsaved_sidecars: std::collections::BTreeSet<PhotoId>,
    /// The background sidecar writer, when the host turned it on ([`Session::set_background_sidecar_writes`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) sidecar_writer: Option<sidecar_writer::Writer>,
    /// Writers set aside because a write of theirs had not returned when a torn library was let go ([`torn`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) stuck_sidecars: Vec<torn::StuckSidecar>,
    /// How long a file operation waits for the background sidecar writes queued before it ([`Session::settle_sidecar_writes`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) sidecar_flush_limit: std::time::Duration,
    /// AI denoise: the model in use, the photos that have their picture and the work in progress.
    pub(crate) denoise: denoise::State,
    /// The shared AI job queue (#491), made on its first job.
    pub(crate) ml: ml::State,
    /// Plug-in filter measurements (`develop.pluginFilter.analyze`) running in the background.
    pub(crate) filter_analyses: cmd::plugin_filters::Analyses,
    /// Where the host keeps face models (one folder each); `None` where there is no file system (the web).
    pub face_models_dir: Option<std::path::PathBuf>,
    /// Commands run on a thread that draws a window: a status of the graphics cards answers with what is known and has
    /// them listed in the background, instead of waiting for a driver that may never answer.
    pub draws_a_window: bool,
    /// Where the host keeps shared AI / ML models (CLIP embeddings, scoring/culling/orientation heads); `None` on the web.
    pub ml_models_dir: Option<std::path::PathBuf>,
    /// Face model downloads started this session (the staged files wait in `<face_models_dir>/.downloads`).
    pub face_downloads: face_download::Downloads,
    /// Settings ▸ Lens profiles: the lens database folder and its download ([`lens_download`]).
    pub lens_db: lens_download::LensSettings,
    /// The lens database generation ([`lens_profiles::generation`]) each photo's lens data was last looked up with.
    pub(crate) lens_seen: std::collections::HashMap<PhotoId, u64>,
    /// Whether each photo looked up this session carries its file\'s own lens correction (not a database profile).
    pub(crate) lens_from_file: std::collections::HashMap<PhotoId, bool>,
    /// The lens picked for each photo ([`lcc_develop::Optics::lens`]) when its lens data was last looked up.
    pub(crate) lens_chosen_seen: std::collections::HashMap<PhotoId, Option<lcc_develop::ChosenLens>>,
    /// Reverse geocoding: the parsed place names and their download (`metadata.*PlaceNames`).
    pub place_names: cmd::geocode::PlaceNames,
    /// The user's own list of models to download (`catalog.json` in the models folder), as last read.
    pub(crate) face_catalog: lcc_faces::catalog::Catalog,
    /// The loaded recognition model and the face embeddings made with it.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) faces: faces_index::FacesState,
    /// Remote services: SHA-1 back-fill and Immich jobs ([`remote`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub remote: remote::State,
    /// Sync with the app on other devices ([`device_sync`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub device_sync: device_sync::State,
    notices: Vec<notice::Notice>,
    /// Auto updates: the last check, the download in flight, and the settings ([`update`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub updater: update::Updater,
    /// Showing files in the file manager and starting other programs ([`desktop`]); headless
    /// harnesses swap in a [`desktop::Recorder`] so tests never open desktop windows.
    pub desktop: std::sync::Arc<dyn desktop::Desktop>,
    /// A backup of the open library being built on a thread of its own ([`Session::start_backup`]): while it is there
    /// the library holds still.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) backup: Option<backup_task::BackupTask>,
    /// See [`Session::hold_backup_start`].
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) backup_start_held: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The folder of the library this session closed for a restore ([`Session::close_for_restore`]) and has not reopened: the
    /// session holds no library, its stores forgot what they held, and no command but the restore's own runs.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) restoring: Option<std::path::PathBuf>,
    /// The library of [`Session::restoring`] was left closed: nothing is restoring it any more.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) restore_left_closed: bool,
    /// The restore under way is of a library that was not open: one that does not happen leaves it closed.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) restore_of_closed: bool,
    /// A restore being made on a thread of its own ([`Session::start_restore`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) restore: Option<restore_task::RestoreTask>,
    /// What tears of the catalog left, and whether the user has seen them ([`torn`]).
    pub(crate) torn: torn::Torn,
    /// Reading focus points for photos imported before they were read (`photo.readFocusPoints`, `focus.pump`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) focus_scan: focus_scan::FocusScan,
    /// Reading the source colour of photos imported before it was read (`photo.readSourceColour`, `sourceColour.pump`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) colour_scan: source_colour_scan::ColourScan,
    /// Photos the background jobs failed for on their own account (an original that is away, a picture that can't be
    /// decoded), remembered across launches so they are not tried at every start ([`skip_record`], issue #2236).
    pub(crate) skips: skip_record::SkipRecord,
    /// Photo ▸ Enhance jobs on worker threads (`enhance.rawDetails`, `enhance.superResolution`, `enhance.pump`).
    pub(crate) enhance: enhance::EnhanceJobs,
    /// Copied develop settings for Paste: the copied photo's whole settings (JSON, portable: a flat-field
    /// map goes with them), so Paste Selected Settings can paste any group, also one the copy left out (crop,
    /// Remove, masks; upstream #3148); a plain Paste applies what Copy ticked (`dialogs.copy`).
    pub clipboard: Option<Value>,
    /// The copied photo's frame (width, height as oriented), to refit a pasted crop to a photo of another
    /// shape; `None` when unknown (the crop is then pasted as it is).
    pub clipboard_dims: Option<(f64, f64)>,
    /// Flat-field maps that came in with settings (a paste, a preset, an agent's partial) and wait for the edit that
    /// uses them to store them ([`vignetting_calibration_io`]).
    pub(crate) incoming_vignetting_maps: std::collections::BTreeMap<lcc_develop::VignettingMapId, lcc_develop::EmbeddedVignettingMap>,
    /// Where each raw's picture sits on its sensor, read from its header for flat-field matching
    /// ([`Session::photo_placement`]); in the app, by a worker thread ([`vignetting_calibration_placement`]).
    pub vignetting_calibration_placements: vignetting_calibration_placement::Placements,
    /// The flat-field library's folder when it isn't the usual one ([`vignetting_calibration_library::dir`]): `Some(None)` for
    /// none (tests, tools).
    pub vignetting_calibration_dir_override: Option<Option<std::path::PathBuf>>,
    /// The photo [`Session::clipboard`] was copied from: Paste links its masks with the pasted
    /// copies.
    pub clipboard_from: Option<PhotoId>,
    /// The folder on disk the [`LibrarySource::Folder`] view browses.
    pub browse: Option<Browse>,
    /// The folder the [`LibrarySource::LibraryFolder`] view shows: the library's photos imported
    /// from it and from the folders inside it.
    pub library_folder: Option<String>,
    /// Whether the [`LibrarySource::LibraryFolder`] view also shows the photos of the folders
    /// inside the chosen one (Show Photos in Subfolders, on by default).
    pub folder_subfolders: bool,
    /// Lock Filters (on by default): the filter bar's filter stays when another source is chosen.
    /// Off, choosing a source starts from the filter that source had (see `remember_filters`) or none.
    pub lock_filters: bool,
    /// Remember Each Source's Filters Separately: with `lock_filters` off, each source gets back
    /// the filter it had when it was left.
    pub remember_filters: bool,
    /// The filter each source had when it was left (key: [`Session::source_key`]); not saved.
    pub source_filters: std::collections::HashMap<String, Filter>,
    /// Copied metadata (`photo.copyMetadata`): photo.setMeta params.
    pub meta_clipboard: Option<Value>,
    /// The photo that was active before the current one (Paste Settings from Previous).
    pub previous_active: Option<PhotoId>,
    /// Groups last used for Copy (Lightroom remembers them).
    /// What dialogs remember app-wide: Copy / Sync / New Preset ticks, New Preset's group, other
    /// dialogs' last choices ([`app_store::DialogMemory`]; kept in the app store, else the library).
    pub dialogs: app_store::DialogMemory,
    /// The settings the last `preset.update` replaced (`preset.undoUpdate`).
    pub preset_undo: Option<(String, serde_json::Value)>,
    /// Built-in then user presets; its generation tells savers and caches when it changed.
    pub presets: presets::PresetList,
    /// User-created preset folders (subfolders separated by `/`); empty ones stay until deleted.
    pub preset_folders: Vec<String>,
    /// Favourite profile ids (persisted with the library, like preset favourites).
    pub profile_favorites: Vec<String>,
    /// Presets marked At Import (`preset.forImport`): the import pickers list them first (LR-PRE-ONIMPORT).
    /// Changing it bumps the preset list's generation, so it is saved and the pickers rebuild.
    pub preset_at_import: Vec<String>,
    /// Presets hidden from the Presets panel and the pickers (`preset.hide`), kept in the Presets
    /// Manager (LR-PRE-MANAGE). Changing it bumps the preset list's generation.
    pub preset_hidden: Vec<String>,
    /// Built-in presets the user renamed (id → name) or put in another group (id → group) in the
    /// Presets Manager (LR-PRE-MANAGE); `preset.restoreBuiltins` lets go of both. Changing them
    /// bumps the preset list's generation.
    pub preset_builtin_names: std::collections::BTreeMap<String, String>,
    pub preset_builtin_groups: std::collections::BTreeMap<String, String>,
    /// Recently applied profile ids, newest first (at most [`presets::RECENT_PROFILES`]).
    pub profile_recent: Vec<String>,
    /// Profiles hidden from the menus and the browser by the Profile Manager (still listed there and in
    /// `profiles.list {all}`; photos using one keep it).
    pub profile_hidden: Vec<String>,
    /// The Profile Manager's renames, regroupings, order and removed built-in looks.
    pub profile_edits: profile_edits::ProfileEdits,
    /// The camera profile each camera body starts with (`profile_bodies::key` → `dcp:…`, `cal:…` or `lc`),
    /// applied to that body's raws at import ([`profile_bodies`]).
    pub body_profiles: std::collections::BTreeMap<String, String>,
    /// Serial numbers read from raws catalogued without one ([`profile_bodies::FileSerials`]).
    pub(crate) file_serials: std::sync::Arc<profile_bodies::FileSerials>,
    /// Browsed photos as they render with their body's camera profile ([`Session::rendered_photo`]).
    pub(crate) browse_renders: profile_bodies::BrowseRenders,
    /// The app-wide store of presets, profiles and habits shared by every library (`None`: each
    /// library keeps its own; see [`app_store`]).
    pub app_store: Option<app_store::AppStore>,
    /// Executed commands (actions / debugging / replay).
    pub journal: Vec<(String, Value)>,
    /// Actions and Edit In presets (P4.4/P4.5, [`cmd::actions`]).
    pub workflow: cmd::actions::Workflow,
    /// Ops applied since the last `drain_log` (for persistence).
    pending_log: Vec<Op>,
    /// While a batch from another device is applied: the inverses of its changes ([`device_sync::store::receive`]).
    #[cfg(not(target_arch = "wasm32"))]
    sync_undo: Option<Vec<Op>>,
    /// Ops handed to the catalog log so far (a running count): a command that saved its own changes while it ran
    /// (an import commits in batches) still waits for them to reach the disk before it reports success (#1359).
    logged_ops: u64,
    /// What the running command saved before it ended ([`embedded_sync`]), for the report of what it changed.
    saved_early: Vec<Op>,
    pub media: media::MediaCache,
    /// Current time provider (ISO 8601); injectable for tests and wasm.
    pub clock: Box<dyn Fn() -> String + Send>,
    depth: u32,
    /// A top-level command waits until its catalog records are durable before it returns (the
    /// default: an agent or script is told "done" only for what is on disk). The desktop UI turns
    /// it off for its own commands, so a flag or a step never waits for the drive; the control
    /// channel then waits ([`Session::flush_catalog`]) before it replies.
    pub wait_for_catalog_log: bool,
    /// Selected mask (Masking panel), by mask id.
    pub active_mask: Option<u32>,
    /// AI masks (SAM 3): the model and the last photo prepared for it.
    pub segmenter: segment::Segmenter,
    /// Selected spot (Remove panel), by index into the active photo's spots.
    pub active_spot: Option<usize>,
    /// The spot last picked with `spot.select`; a spot just made is selected without being picked
    /// ([`Session::picked_spot`]).
    pub spot_picked: Option<usize>,
    /// The persistent library this session writes to (`None` = in-memory only).
    pub library: Option<library::Library>,
    /// Identity of current library opening; refreshed only after a successful open.
    pub(crate) library_identity: Arc<()>,
    /// The stable id of the open library as plug-ins' data is kept (`""`: none). The plug-in
    /// manager is process-wide; each call made for this session points it at this library first.
    pub(crate) plugin_library: String,
    /// The UI is running a plug-in command the user started (`plugin.run`): what it needs that the
    /// user was never asked about goes in `plugin_asks`, instead of an error that says to go to
    /// the Plug-in Manager. Set by the UI only, around its own runs; never by a request.
    #[cfg(not(target_arch = "wasm32"))]
    pub plugin_ask_user: bool,
    /// Permissions plug-in commands the user started need, for the UI to ask about (Allow runs the
    /// command again).
    #[cfg(not(target_arch = "wasm32"))]
    pub plugin_asks: Vec<cmd::plugins::PluginAsk>,
    /// XMP sidecar preferences (persisted with the library).
    pub xmp: sidecar::XmpPrefs,
    /// The library's shared-stem owners with the catalog revision they were built at
    /// ([`Session::stem_owners`]): one pass per catalog change, a hash lookup per photo
    /// otherwise. Not saved.
    pub(crate) stems: std::sync::Mutex<Option<(u64, std::sync::Arc<sidecar::StemOwners>)>>,
    /// Parameters of the last export (`app.export` params, minus targets), persisted in prefs.json.
    pub last_export: Option<serde_json::Value>,
    /// The photos of the last export (the Previous Export source), persisted in view.json.
    pub previous_export: Vec<PhotoId>,
    /// The options of the last Photo Merge started, per command (`merge.hdr`, `merge.panorama`,
    /// `merge.hdrPanorama`): the merge dialog opens with them and "… with Last Settings" uses
    /// them. Persisted in prefs.json.
    pub last_merge: std::collections::BTreeMap<String, serde_json::Value>,
    /// The user's export presets (built-ins: [`export::builtin_presets`]), persisted in prefs.json.
    pub export_presets: Vec<export::ExportPreset>,
    /// The user's export preset groups, in the order shown (empty ones included). A preset whose
    /// group is not listed here still shows, after these. Persisted in prefs.json.
    pub export_groups: Vec<String>,
    /// What each naming box (`rename`, `export`) held when it was last used: the template, the
    /// start number and the typed texts. Persisted in prefs.json.
    pub naming_memory: std::collections::BTreeMap<String, cmd::manage::NamingMemory>,
    /// Metadata presets (`metadata.*`), persisted in prefs.json.
    pub metadata_presets: Vec<cmd::metadata::MetadataPreset>,
    /// Import presets: named sets of the Import tab's settings (persisted in prefs.json).
    pub import_presets: Vec<cmd::import_tab::ImportPreset>,
    /// Saved filter-bar settings (`filter.*`), persisted in prefs.json.
    pub filter_presets: Vec<cmd::filters::FilterPreset>,
    /// The user's point-curve presets (`curve.*`; built-ins: [`cmd::curves::builtin_presets`]),
    /// persisted in prefs.json.
    pub curve_presets: Vec<cmd::curves::CurvePreset>,
    /// The crop tool's saved and hidden aspect ratios (`crop.saveAspect`…), persisted in prefs.json.
    pub crop_aspects: cmd::crop_aspects::CropAspects,
    /// What the last X on each photo went between (`crop.rotateAspect`), this session only.
    pub(crate) crop_swaps: std::collections::HashMap<PhotoId, cmd::develop::CropSwap>,
    /// Mask effect presets (the Masking panel's Effect menu).
    pub mask_effects: Vec<cmd::mask_effects::MaskEffect>,
    /// The effect a new mask of each kind (`brush`, `linear`…) starts with: the one last applied
    /// to a mask of that kind.
    pub mask_tool_effects: std::collections::BTreeMap<String, String>,
    /// The adjustments the next new mask starts with, whatever its tool: what was dialed in the
    /// Masking panel while no mask was selected (or a tool armed before its first stroke), as
    /// Lightroom Classic does. Edits of existing masks never change it. Kept across photos.
    pub mask_next: lcc_develop::LocalAdjustments,
    /// [`mask_next`](Self::mask_next) was dialed in since it was last zeroed.
    pub mask_next_set: bool,
    /// The highest id of a mask deleted on each photo this session: a new mask is numbered past it, so it never takes
    /// the id of one deleted a moment ago (a pending AI click or a copy's link may still name that).
    mask_ids_issued: std::collections::HashMap<u64, u32>,
    /// Reset Settings on New Mask: once a new mask took [`mask_next`](Self::mask_next), it goes back
    /// to zero, so the next one starts at zero unless something is dialed in again.
    pub mask_reset_new: bool,
    /// The crop tool's remembered choice is free (no lock): the app mirrors it here so that a
    /// Constrain Crop fit of an untouched crop ([`Self::fit_constrained_crop`]) does not lock it.
    pub crop_default_free: bool,
    /// Saved colour-label name sets.
    pub label_sets: Vec<cmd::manage::LabelSet>,
    /// File-name templates saved by name (Rename Photos, Export), kept with the library's preferences.
    pub naming_presets: Vec<cmd::manage::NamingPreset>,
    /// Reject Closed and Blurry Eyes running in the background, and what it has finished so far.
    pub(crate) eye_cull: Option<Arc<eye_cull::EyeCullRun>>,
    pub(crate) eye_cull_results: Vec<(PhotoId, std::result::Result<Arc<eyes::EyeReport>, String>)>,
    /// Detect Faces running in the background, and what it has finished so far.
    pub(crate) face_detect: Option<Arc<cmd::face_detect::DetectRun>>,
    pub(crate) face_detect_results: Vec<(PhotoId, std::result::Result<Vec<lcc_faces::yunet::Face>, String>)>,
    /// The last `eyes.analyze` run in the background.
    pub(crate) eye_prep: Option<Arc<eye_prep::EyePrep>>,
    /// The last `faces.buildThumbnails` run in the background.
    pub(crate) face_thumbs: Option<Arc<face_thumbs::FaceThumbs>>,
    pub signatures: std::collections::HashMap<String, [f32; 64]>,
    pub lut_profiles: Vec<cmd::lut_profiles::LutProfile>,
    /// The imported profiles whose table is not registered (so they do nothing when applied), with
    /// why; set when a library or the app store is opened. Not saved: it is recomputed on open.
    pub lut_profiles_unloaded: Vec<cmd::lut_profiles::UnloadedLut>,
    /// The target album B adds to (`None` = the Quick Collection).
    pub target_album: Option<lcc_catalog::AlbumId>,
    /// Auto import: files of the watched folder not yet settled (the watched-folder rule shared with
    /// tethered capture and plug-in watch folders, [`lcc_watch`]).
    pub auto_import_settle: lcc_watch::Settle<String>,
    /// Auto import: files handed to an import and their size then. Such a file is not tried again
    /// while its size stays the same (a non-photo isn't retried every scan), but one that changes
    /// (a partial copy that went on growing, issue #1302) or is released by
    /// [`Session::auto_import_retry`] is.
    pub auto_import_tried: std::collections::HashMap<String, u64>,
    /// Auto import: the tries made at files whose import didn't run or didn't finish
    /// ([`Session::auto_import_retry`]): each wait is longer and the last gives up, so a batch that
    /// always fails is not tried (and toasted) for ever.
    pub auto_import_retries: lcc_watch::Retries<String>,
    /// Auto import: the last listing stopped at a limit (said once when that changes, not every scan).
    pub auto_import_limited: bool,
    /// Keyword sets (⌥1–⌥9 apply the current set's keywords), the one in use (`None` = Recent
    /// Keywords) and the recently added keywords, newest first.
    pub keyword_sets: Vec<cmd::keywords::KeywordSet>,
    pub keyword_set: Option<String>,
    pub recent_keywords: Vec<String>,
    /// The keywords ⇧K adds to or removes from the selected photos (Set Keyword Shortcut…).
    pub keyword_shortcut: Vec<String>,
    /// Keyword attributes (synonyms, export options, person) and keywords created before any
    /// photo has them, by keyword path (Keyword List).
    /// File probes from the last import review (`library.importPreview`), reused by the import.
    pub import_probes: std::collections::HashMap<String, media::ProbeInfo>,
    /// The last Synchronize Folder scan, which `folder.synchronize` acts on while it is current
    /// (see [`Session::take_folder_changes`]).
    pub folder_changes: Option<sync::FolderChanges>,
    /// Folder polling preferences (persisted with the library; see [`folder_watch`]).
    pub folder_watch: folder_watch::WatchPrefs,
    /// What the library's folders' listings looked like at the last poll (`folder-stamps.json`).
    pub folder_stamps: folder_watch::Stamps,
    /// New files a poll found and the person hasn't added yet, by folder (the "N new" badge).
    pub folder_new: std::collections::BTreeMap<String, usize>,
    /// Background tasks in flight (imports, exports, preview builds…), for the activity stack and
    /// `activity.list` / `activity.cancel`.
    pub activity: activity::Activity,
    /// The Image Quality Scanner's run in flight, when one is (issue #1313): its scores are
    /// written as one undo step when it ends, and the frame it ends on answers with its summary
    /// (`photo.qualityScanPump`).
    pub quality_scan: Option<quality_scan::QualityScanRun>,
    /// Assisted Culling's background scan (`photo.analyze` / `photo.analyzePump`), when one runs.
    pub cull_analyze: Option<cmd::cull::CullAnalyzeRun>,
    /// Assisted Culling's background burst-stacking run (`cull.stackBursts` / `cull.stackBurstsPump`), when one runs.
    pub cull_stack: Option<cmd::cull::CullStackRun>,
    /// Pending Find Similar Photos results, consumed by the next UI pump.
    pub similar: Option<cmd::cull::SimilarRun>,
    /// Video playback, trim and poster (M14.4/M14.6): the decoder backend and the player.
    pub video: video::VideoState,
    /// Upright analysed on each photo an automatic mode reaches without its own correction ([`upright_jobs`]).
    pub upright_jobs: upright_jobs::UprightJobs,
    /// Generative fill: keys, consent, the running generation, the patch cache ([`genfill`]).
    pub genfill: genfill::GenfillState,
    /// Crop ▸ Fill Edges: the running fill of a crop's area past the photo ([`expand`]).
    pub edge_fill: expand::EdgeFillState,
    /// The last (or running) Build Previews.
    pub preview_build: Option<std::sync::Arc<cmd::previews::PreviewBuild>>,
    /// The listing of the smart previews folder that is running on a worker thread, and the background smart preview
    /// build whose end starts the next one ([`cmd::previews`]): what the Has Smart Preview rule matches.
    pub smart_scan: cmd::previews::SmartScan,
    /// Builds asked for while one was already running, waiting for their turn
    /// ([`cmd::previews::drain_queue`] starts the next one when the running build ends).
    pub preview_queue: std::collections::VecDeque<cmd::previews::QueuedPreview>,
    /// Preparing photos in the background: settings (app-wide and this library's) and the build
    /// it runs ([`prep`]).
    pub prep: prep::PrepState,
    /// The long edge (px) the loupe renders at on this screen, as the frontend last said (0: not
    /// known). The background preparation builds standard previews at least this big, so the
    /// loupe can use them.
    pub loupe_edge: usize,
    /// Finishing an import, kept in the library until it is done ([`finishing`]).
    pub finishing: Option<finishing::Finishing>,
    /// An unfinished plan the library kept, taken up by the next [`Session::finishing_tick`].
    pub finish_pending: Option<finishing::FinishPlan>,
    /// The camera sensor map build or batch Remove Dust running in the background, or the last one.
    pub sensor_job: Option<std::sync::Arc<cmd::sensor::SensorJob>>,
    /// The preview cache drive's free space as last looked up: (when, cache folder, bytes).
    pub(crate) cache_drive_free: std::sync::Mutex<Option<(web_time::Instant, std::path::PathBuf, Option<u64>)>>,
    /// Develop defaults applied on import (persisted in prefs.json).
    pub import_defaults: import::ImportDefaults,
    /// The default camera profile per camera model (`""` = every camera; persisted in prefs.json,
    /// issue #723): the `profile.camera` choice photos of that camera start from when they choose
    /// none. `lc` = the app's own colour, `dcp:<id>` an imported profile, `cal:<id>` a look.
    pub camera_profile_defaults: std::collections::BTreeMap<String, String>,
    /// The raw decoder per camera (library label → Auto / lcc-raw / LibRaw; persisted in prefs.json, absent =
    /// Auto). Installed into [`raw_decoder`], which every raw decode asks.
    pub raw_decoders: std::collections::BTreeMap<String, raw_decoder::Decoder>,
    /// Disk budget of the library's thumbnail cache in MB (0 = default; persisted in prefs.json).
    pub cache_mb: u32,
    /// The retired slideshow settings as `prefs.json` / the app store hold them, kept unchanged
    /// for the Slideshow module to bring over once ([`slideshow_legacy`], #2065).
    pub legacy_slideshow: slideshow_legacy::LegacySlideshow,
    /// Templates and folders of the retired File ▸ Print dialog (`printTemplates`,
    /// `printTemplateFolders`), kept exactly as read and written back unchanged (#2065): the
    /// Print module doesn't use them, but a person's saved work is never dropped by a save.
    pub legacy_print: [Option<serde_json::Value>; 2],
    /// Where smart previews are kept when not in the library folder (persisted in prefs.json).
    pub smart_previews_dir: Option<std::path::PathBuf>,
    /// Untouched Local records of folders not browsed for this many days are forgotten when the
    /// library opens (0 = never; persisted in prefs.json). See `cmd/browse.rs`.
    pub forget_local_days: u32,
    /// The preview store settings (persisted in prefs.json).
    pub preview_prefs: cmd::previews::PreviewPrefs,
    /// Adds exported files to Apple Photos ([`apple_photos`]): `/usr/bin/osascript`, installed by
    /// [`Session::with_fs`] on macOS; `None` elsewhere and in sessions without a file system. Tests
    /// put a fake here.
    #[cfg(not(target_arch = "wasm32"))]
    pub apple_photos: Option<apple_photos::Runner>,
    /// This session's Apple Photos imports, running or finished (`export.photosImports`).
    #[cfg(not(target_arch = "wasm32"))]
    pub apple_photos_imports: apple_photos::Imports,
    /// Apple Photos imports run on a worker by default (`export.addToPhotos` without `wait`,
    /// `app.export` without `background`): set by the desktop app, which answers control requests
    /// on its UI thread. Off (the default), they wait for Photos, so a one-shot process
    /// (lcc-cli, a script) never ends in the middle of one.
    #[cfg(not(target_arch = "wasm32"))]
    pub apple_photos_background: bool,
    /// Save `presets.json` on a background thread ([`presets_save`]), where the library's store
    /// allows it: set by the desktop app (a 40 MB preset collection froze the UI for each save).
    /// Off (the default): saves happen inside the command that changed the presets.
    pub background_saves: bool,
    /// The background saver, once started.
    presets_saver: Option<presets_save::Saver>,
    /// Moves a file to the system trash (`photo.deleteFromDisk`). `None` in wasm and sessions without a filesystem.
    pub trash: Option<disk_delete::TrashFn>,
    /// What `app.jobMemoryOverride` set for renders (bytes), for this session.
    pub job_memory_override: Option<u64>,
    /// The paper a print may use before it is asked about (mm², `app.printConfirmArea`).
    pub print_confirm_area_mm2: u64,
    /// Where a print too large for memory keeps its renders ([`spill`]); `None` where there is no such folder.
    pub scratch_dir: Option<std::path::PathBuf>,
}

impl Default for Session {
    fn default() -> Self {
        Session::new()
    }
}

impl Session {
    /// The selected spot when the user picked it, to change it on purpose. A spot just painted stays
    /// selected (Add grows it, Delete removes it), but the brush's settings are for the next stroke.
    pub fn picked_spot(&self) -> Option<usize> {
        self.active_spot.filter(|i| self.spot_picked == Some(*i))
    }

    /// What the next Auto Import listing looks at (`None`: no active watched folder).
    pub fn auto_import_scope(&self) -> Option<cmd::library::AutoImportScope> {
        let folder = self.import_defaults.auto_active_folder()?.clone();
        Some(cmd::library::AutoImportScope {
            folder,
            subfolders: self.import_defaults.auto_options.subfolders,
            skip: self.library.as_ref().map(|l| l.dir.clone()),
        })
    }

    /// Auto Import handed `paths` to an import that never ran them for a reason that is no
    /// failure (it was cancelled, or another import was running): those the library still doesn't
    /// have are tried again by the next scans, at once and as often as it takes.
    pub fn auto_import_release(&mut self, paths: &[String]) {
        let known = cmd::library::known_paths(&self.catalog);
        for p in paths.iter().filter(|p| !known.contains_key(p.as_str())) {
            self.auto_import_tried.remove(p);
            self.auto_import_settle.forget(p);
        }
    }

    /// Auto Import handed `paths` to an import that failed to run them (it failed to start or as a
    /// whole) or left them undone (still being copied, a drive that stopped responding): those the
    /// library still doesn't have are tried again by the next scans, the first retry at once, then
    /// after a longer wait each time ([`lcc_watch::Retries`]). A file that fails
    /// [`lcc_watch::MAX_ATTEMPTS`] times is given up on (it is tried again only once it changes, or
    /// after a restart) and returned here, for the caller to say so.
    pub fn auto_import_retry(&mut self, paths: &[String]) -> Vec<String> {
        let known = cmd::library::known_paths(&self.catalog);
        let mut gave_up = Vec::new();
        for p in paths.iter().filter(|p| !known.contains_key(p.as_str())) {
            match self.auto_import_retries.failed(p) {
                lcc_watch::Retry::After(_) => {
                    self.auto_import_tried.remove(p);
                    self.auto_import_settle.forget(p);
                }
                lcc_watch::Retry::GaveUp => {
                    log::warn!(
                        "auto import: gave up on {p} after {} tries; it is tried again when it changes or the app restarts",
                        lcc_watch::MAX_ATTEMPTS
                    );
                    gave_up.push(p.clone());
                }
            }
        }
        gave_up
    }

    pub fn library_generation(&self) -> u64 {
        self.library_generation
    }

    /// The sliders Auto sets, in [`lcc_pipeline::auto::AutoTone`] order.
    pub fn auto_values(d: &DevelopSettings) -> [f64; 8] {
        let (l, c) = (&d.light, &d.color);
        [l.exposure, l.contrast, l.highlights, l.shadows, l.whites, l.blacks, c.vibrance, c.saturation]
    }

    /// Whether `id`'s tone sliders still hold what Auto set on it this session (any edit to them
    /// makes Auto available again).
    pub fn auto_is_current(&self, id: PhotoId) -> bool {
        let Some(applied) = self.auto_applied.get(&id) else { return false };
        self.develop_of(id).is_some_and(|d| Self::auto_values(&d) == *applied)
    }

    pub fn new() -> Session {
        // installed pixel-filter plug-ins become the renders' filter host
        let _ = filter_plugins::registry();
        Session {
            library_generation: LIBRARY_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            auto_sync: false,
            auto_applied: Default::default(),
            catalog: Catalog::new(),
            source: LibrarySource::All,
            memories_day: "09-30".to_string(),
            synced_edits: 0,
            source_history: Default::default(),
            filter: Filter::default(),
            shelved_filter: None,
            sort: Sort::default(),
            sort_before_custom: None,
            selection: Selection::default(),
            visible: Vec::new().into(),
            visible_key: None,
            visible_clock_minute: None,
            hold_view: false,
            base: None,
            all_selected: None,
            alternatives: None,
            view_followed: 0,
            view_worked_out: 0,
            #[cfg(not(target_arch = "wasm32"))]
            publish_counts: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            publish_albums: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            publish_stack_tops: Default::default(),
            #[cfg(test)]
            never_follow: false,
            visible_gen: 0,
            total: None,
            total_followed: 0,
            total_from_view: 0,
            total_counted: 0,
            undo: Vec::new(),
            undo_hold: std::sync::Weak::new(),
            in_run_step: false,
            hold_stepped: false,
            commits: 0,
            undo_dropped: 0,
            redo: Vec::new(),
            pending_sidecar_repairs: Vec::new(),
            interaction: None,
            last_change: None,
            change_seq: 0,
            silent_changes: 0,
            skip_auto_write: false,
            #[cfg(not(target_arch = "wasm32"))]
            import_run: std::sync::Weak::new(),
            skip_auto_write_of: Vec::new(),
            people: Default::default(),
            concepts: Default::default(),
            appearance: Default::default(),
            stems: Default::default(),
            folder_metadata: None,
            embedded: Default::default(),
            embedded_run: Default::default(),
            host: Default::default(),
            staged_catalog: None,
            reload_tickets: Default::default(),
            unsaved_sidecars: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            sidecar_writer: None,
            #[cfg(not(target_arch = "wasm32"))]
            stuck_sidecars: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            sidecar_flush_limit: std::time::Duration::from_secs(30),
            denoise: Default::default(),
            ml: Default::default(),
            filter_analyses: Default::default(),
            face_models_dir: None,
            draws_a_window: false,
            ml_models_dir: None,
            face_downloads: Default::default(),
            lens_db: Default::default(),
            lens_seen: Default::default(),
            lens_from_file: Default::default(),
            lens_chosen_seen: Default::default(),
            place_names: Default::default(),
            face_catalog: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            faces: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            remote: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            device_sync: Default::default(),
            notices: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            updater: Default::default(),
            desktop: desktop::default_desktop(),
            #[cfg(not(target_arch = "wasm32"))]
            backup: None,
            #[cfg(not(target_arch = "wasm32"))]
            backup_start_held: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            restoring: None,
            #[cfg(not(target_arch = "wasm32"))]
            restore_left_closed: false,
            #[cfg(not(target_arch = "wasm32"))]
            restore_of_closed: false,
            #[cfg(not(target_arch = "wasm32"))]
            restore: None,
            torn: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            focus_scan: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            colour_scan: Default::default(),
            skips: Default::default(),
            enhance: Default::default(),
            clipboard: None,
            clipboard_dims: None,
            incoming_vignetting_maps: Default::default(),
            vignetting_calibration_placements: Default::default(),
            vignetting_calibration_dir_override: None,
            clipboard_from: None,
            meta_clipboard: None,
            browse: None,
            library_folder: None,
            folder_subfolders: true,
            source_union: Vec::new(),
            union_checked: None,
            lock_filters: true,
            remember_filters: false,
            source_filters: Default::default(),
            previous_active: None,
            dialogs: Default::default(),
            preset_undo: None,
            presets: presets::PresetList::new(presets::builtin()),
            preset_folders: Vec::new(),
            profile_favorites: Vec::new(),
            preset_at_import: Vec::new(),
            preset_hidden: Vec::new(),
            preset_builtin_names: Default::default(),
            preset_builtin_groups: Default::default(),
            profile_recent: Vec::new(),
            profile_hidden: Vec::new(),
            profile_edits: Default::default(),
            body_profiles: Default::default(),
            file_serials: Default::default(),
            browse_renders: Default::default(),
            app_store: None,
            journal: Vec::new(),
            workflow: Default::default(),
            pending_log: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            sync_undo: None,
            logged_ops: 0,
            saved_early: Vec::new(),
            media: media::MediaCache::default(),
            clock: Box::new(|| "2026-09-30T12:00:00".to_string()),
            depth: 0,
            wait_for_catalog_log: true,
            active_mask: None,
            record_view_steps: true,
            module: "library".to_string(),
            module_request: None,
            segmenter: segment::Segmenter::default(),
            active_spot: None,
            spot_picked: None,
            library: None,
            library_identity: Arc::new(()),
            plugin_library: String::new(),
            #[cfg(not(target_arch = "wasm32"))]
            plugin_ask_user: false,
            #[cfg(not(target_arch = "wasm32"))]
            plugin_asks: Vec::new(),
            xmp: sidecar::XmpPrefs::default(),
            last_export: None,
            previous_export: Vec::new(),
            last_merge: Default::default(),
            export_presets: Vec::new(),
            export_groups: Vec::new(),
            naming_memory: Default::default(),
            metadata_presets: Vec::new(),
            import_presets: Vec::new(),
            filter_presets: Vec::new(),
            curve_presets: Vec::new(),
            crop_aspects: Default::default(),
            crop_swaps: Default::default(),
            mask_effects: Vec::new(),
            mask_tool_effects: Default::default(),
            mask_next: Default::default(),
            mask_next_set: false,
            mask_ids_issued: Default::default(),
            mask_reset_new: false,
            crop_default_free: false,
            label_sets: Vec::new(),
            naming_presets: Vec::new(),
            eye_cull: None,
            eye_cull_results: Vec::new(),
            face_detect: None,
            face_detect_results: Vec::new(),
            eye_prep: None,
            face_thumbs: None,
            signatures: Default::default(),
            lut_profiles: Vec::new(),
            lut_profiles_unloaded: Vec::new(),
            target_album: None,
            auto_import_settle: Default::default(),
            auto_import_tried: Default::default(),
            auto_import_retries: Default::default(),
            auto_import_limited: false,
            keyword_sets: Vec::new(),
            keyword_set: None,
            recent_keywords: Vec::new(),
            keyword_shortcut: Vec::new(),
            import_probes: Default::default(),
            folder_changes: None,
            folder_watch: Default::default(),
            folder_stamps: Default::default(),
            folder_new: Default::default(),
            activity: Default::default(),
            quality_scan: None,
            cull_analyze: None,
            cull_stack: None,
            similar: None,
            video: Default::default(),
            genfill: Default::default(),
            edge_fill: Default::default(),
            upright_jobs: Default::default(),
            preview_build: None,
            smart_scan: Default::default(),
            preview_queue: Default::default(),
            prep: Default::default(),
            loupe_edge: 0,
            finishing: None,
            finish_pending: None,
            cache_drive_free: std::sync::Mutex::new(None),
            sensor_job: None,
            import_defaults: import::ImportDefaults::default(),
            camera_profile_defaults: Default::default(),
            raw_decoders: Default::default(),
            cache_mb: 0,
            legacy_slideshow: Default::default(),
            legacy_print: Default::default(),
            smart_previews_dir: None,
            forget_local_days: lcc_catalog::DEFAULT_FORGET_DAYS,
            preview_prefs: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            apple_photos: None,
            #[cfg(not(target_arch = "wasm32"))]
            apple_photos_imports: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            apple_photos_background: false,
            background_saves: false,
            presets_saver: None,
            trash: None,
            job_memory_override: None,
            print_confirm_area_mm2: lcc_print::review::CONFIRM_AREA_MM2,
            scratch_dir: spill::default_root(),
        }
    }

    /// A session with the procedurally generated demo library loaded.
    /// The open library's id as plug-in data is kept (`""`: none); see [`cmd::plugins::export_hooks`].
    pub fn plugin_library(&self) -> &str {
        &self.plugin_library
    }

    pub fn with_demo() -> Session {
        let mut s = Session::new();
        demo::load(&mut s);
        s
    }

    /// Commands that are not journaled but write the library's files or its catalog all the same (a scan's record, a job's
    /// results, another device's changes): a backup in the making holds them too.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) const WRITES_BESIDE_THE_JOURNAL: &'static [&'static str] = &[
        "denoise.pump",
        "enhance.pump",
        "faces.pump",
        "focus.pump",
        "folder.metadataPump",
        "genfill.applyRecord",
        "genfill.fetch",
        "immich.setSync",
        "immich.sync",
        "photo.embeddedMetadataPump",
        "remote.pump",
        "sync.answer",
        "sync.now",
        "sync.take",
    ];

    /// Whether an import of this library runs or is not over (interrupted, cancelled, failed, damaged). What fills in by
    /// itself anything of a photo that the import compares waits until it is: a photo that has changed since the import touched it is not put back when the import is taken
    /// back, and one that was added would be reported as changed by the user.
    pub fn photos_wait_for_import(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        return self.import_active() || !self.unfinished_imports().is_empty();
        #[cfg(target_arch = "wasm32")]
        false
    }

    /// The web build builds no backup beside the session and restores through its host.
    #[cfg(target_arch = "wasm32")]
    pub fn backup_running(&self) -> bool {
        false
    }
    #[cfg(target_arch = "wasm32")]
    pub fn restore_running(&self) -> bool {
        false
    }

    /// The web build has no device sync, so no photo's original is on another device and no picture is on its way.
    #[cfg(target_arch = "wasm32")]
    pub fn original_elsewhere(&self, _: PhotoId) -> bool {
        false
    }
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn awaits_original(&self, _: PhotoId) -> bool {
        false
    }
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn sync_read_for_import(&mut self) {}
    #[cfg(target_arch = "wasm32")]
    pub(crate) fn waiting_for_original(&self) -> import::Waiting {
        Default::default()
    }
    #[cfg(target_arch = "wasm32")]
    pub fn sync_picture_coming(&self, _: PhotoId) -> bool {
        false
    }
    #[cfg(target_arch = "wasm32")]
    pub fn sync_in_group(&self) -> bool {
        false
    }
    #[cfg(target_arch = "wasm32")]
    pub fn original_offline(&self, id: PhotoId) -> bool {
        matches!(self.catalog.photo(id).map(|p| &p.source), Some(lcc_catalog::Source::File { path }) if self.media.availability.is_offline(path))
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn closed_for_restore(&self, id: &str) -> EngineError {
        // (closed by an internal error, not by a restore: its own words, and a typed error)
        if self.torn_closed().is_some() && self.restore_stopped().is_some() {
            return self.torn_error(torn::TornState::LeftClosed, &format!("`{id}` was not run"));
        }
        EngineError::Other(if self.restore_stopped().is_some() {
            format!("the library is closed: its restore did not leave it open. Open it again before `{id}` can run")
        } else {
            format!("the library is being restored; `{id}` can run when it is open again")
        })
    }

    /// Run a command by id. THE entry point for every frontend.
    pub fn execute(&mut self, id: &str, params: &Value) -> Result<Value> {
        let id = &*cmd::canonical_id(id);
        #[cfg(any(test, feature = "test-support"))]
        if id == refusal::TEST_COMMAND {
            return Err(refusal::test_error(params));
        }
        let spec = find_command(id).ok_or_else(|| EngineError::UnknownCommand(id.to_string()))?;
        self.command_from_outside();
        // (a catalog that an internal error left half changed runs nothing until the library is open again)
        self.refuse_while_torn(id)?;
        // a backup being built is of the library as it was when it started: nothing that changes it runs meanwhile
        #[cfg(not(target_arch = "wasm32"))]
        if self.backup.is_some()
            && (spec.journal || id.starts_with("catalog.") || Self::WRITES_BESIDE_THE_JOURNAL.contains(&id))
            && !matches!(id, "catalog.info" | "activity.cancel")
        {
            return Err(EngineError::Other(format!("a backup of the catalog is being made; `{id}` can run when it is finished")));
        }
        // the library is closed for a restore, which is the only thing that runs until it is open again
        #[cfg(not(target_arch = "wasm32"))]
        // (a library a restore left closed can still be asked what backups it has)
        if self.restoring.is_some()
            && !id.starts_with("catalog.restore")
            && id != "activity.cancel"
            && !(id == "catalog.backups" && self.restore_stopped().is_some())
        {
            return Err(self.closed_for_restore(id));
        }
        // a command that validates the photos a call names isn't held back by the selection
        cmd::video_gate_call(self, id, params).map_err(|why| EngineError::Disabled(id.to_string(), why))?;
        if !(spec.explicit_targets && cmd::names_photos(params)) {
            (spec.enabled)(self).map_err(|why| EngineError::Disabled(id.to_string(), why))?;
        }
        let empty = Value::Object(Default::default());
        let params = if params.is_null() { &empty } else { params };
        self.run_command(id, spec.journal.then_some(params), |s| (spec.run)(s, params)).map_err(|e| match e {
            // a shared parameter check ([`Session::targets`]) names the command it ran for
            EngineError::BadParams { cmd, msg } if cmd.is_empty() => EngineError::BadParams { cmd: id.to_string(), msg },
            e => e,
        })
    }

    /// Run `f` as command `id` with what [`Session::execute`] does around every command: the
    /// panic guard, auto versions, XMP sidecar auto-write and the durable save (a failed save is
    /// `NotSaved`). Not journaled. The app's import task commits its batches this way.
    pub fn execute_fn(&mut self, id: &str, f: impl FnOnce(&mut Session) -> Result<Value>) -> Result<Value> {
        self.command_from_outside();
        self.refuse_while_torn(id)?;
        #[cfg(not(target_arch = "wasm32"))]
        if self.backup.is_some() {
            return Err(EngineError::Other(format!("a backup of the catalog is being made; `{id}` can run when it is finished")));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if self.restoring.is_some() && !id.starts_with("catalog.restore") {
            return Err(self.closed_for_restore(id));
        }
        self.run_command(id, None, f)
    }

    fn run_command(&mut self, id: &str, journal: Option<&Value>, f: impl FnOnce(&mut Session) -> Result<Value>) -> Result<Value> {
        let log_start = self.pending_log.len();
        let logged_before = self.logged_ops;
        let was_active = self.active();
        // (a command that runs while the catalog is already suspect is one that changes nothing of it: see `torn`)
        let suspect_before = self.catalog.is_suspect();
        let (commits_before, silent_before) = (self.commits, self.silent_changes);
        // where the view stood, and the history: a command that changes the view and leaves the history as it was is navigation
        let navigating = (self.depth == 0 && self.record_view_steps).then(|| (self.view_state(), self.undo_mark(), self.redo.len()));
        if self.depth == 0 {
            self.saved_early.clear();
        }
        self.depth += 1;
        // last-resort guard: a panic in a command is that command's error, not a crash
        let r = guard::catch(&format!("`{id}`"), || f(self)).unwrap_or_else(|e| Err(EngineError::Other(e)));
        self.depth -= 1;
        // (a command can save what it changed while it runs, which takes it off the queue: `log_start` is where what is
        // still queued of this command begins, `queued_start` where it began when the command did)
        let queued_start = log_start;
        let saved = usize::try_from(self.logged_ops.wrapping_sub(logged_before)).unwrap_or(usize::MAX);
        let log_start = queued_start.saturating_sub(saved);
        // A torn or panicked apply left the records half changed: nothing of them is saved, written beside the originals
        // (the automatic version and the sidecar auto-write below would) or sent anywhere. The library is opened again
        // from what is on disk, if it can be now, and the command did not succeed whatever it said.
        if self.depth == 0 && self.catalog.is_suspect() && !suspect_before {
            // (they are of this command: the next one, after the reopen, writes its sidecars as ever)
            self.skip_auto_write = false;
            self.skip_auto_write_of.clear();
            return Err(self.command_tore_the_catalog(id, &r));
        }
        // what it changed, for the overlay (before auto versions and follow-ups add their own)
        if self.depth == 0
            && let (Ok(v), Some(params)) = (&r, journal)
        {
            self.report_change(id, params, v, log_start, commits_before, silent_before);
        }
        if self.depth == 0 && was_active.is_some() && self.active() != was_active {
            self.previous_active = was_active;
            // Undo and Redo change only what they take back: showing the photos they changed (a whole range, one after another)
            // must not write an automatic version of the photo they leave
            if let Some(left) = was_active
                && !matches!(id, "edit.undo" | "edit.redo")
            {
                self.auto_version(left);
            }
        }
        if r.is_ok()
            && let Some(params) = journal
            && self.depth == 0
        {
            self.journal.push((id.to_string(), params.clone()));
            if self.journal.len() > 10_000 {
                self.journal.drain(..1000);
            }
        }
        if self.depth == 0 {
            let skip = std::mem::take(&mut self.skip_auto_write);
            let skip_photos = std::mem::take(&mut self.skip_auto_write_of);
            if r.is_ok() && !skip && self.xmp.auto_write && self.interaction.is_none() && self.pending_log.len() > log_start {
                self.auto_write_sidecars_since(log_start, &skip_photos);
            }
        }
        if self.depth == 0 {
            // whatever the command changed, and however it ended: the view points at what is there
            self.reconcile_view();
            // an edit remembers the selection it was made on, which its Undo shows again
            if let Some((view, undone, _)) = &navigating
                && !matches!(id, "edit.undo" | "edit.redo")
            {
                self.remember_selection(&view.selection, *undone);
            }
            if let Some((view, undone, redone)) = navigating
                && self.commits == commits_before
                && (self.undo_mark(), self.redo.len()) == (undone, redone)
            {
                self.view_changed(id, view);
            }
        }
        if self.depth == 0 && self.library.is_none() && self.app_store.is_some() {
            // no library (`run --shared-settings`): the store is saved after each command
            if let Err(e) = self.save_app_store() {
                log::error!("store: {e}");
                if r.is_ok() {
                    return Err(e);
                }
            }
        }
        if self.depth == 0 && self.library.is_some() {
            // Make the command durable before reporting success. When the command's own records
            // can't be appended, it fails with `NotSaved`: the change stays applied in memory and
            // queued, and the next save (any later command, or the frame loop) retries it. Other
            // persistence trouble (a failed compaction, an older queued change still unwritten by
            // a command that changed nothing) doesn't fail the command; `library.info` reports it.
            // (ops it saved while it ran count too: an import hands its batches to the log as it goes, which left
            // nothing queued here and skipped the wait, reporting success before the import was on disk, #1359)
            let produced = self.pending_log.len() > queued_start || self.logged_ops != logged_before;
            let mut persisted = self.persist();
            if persisted.is_ok() && produced && self.wait_for_catalog_log {
                persisted = self.flush_catalog();
            }
            if let Err(e @ (EngineError::NotSaved(_) | EngineError::DiskFull(_))) = persisted
                && produced
                && r.is_ok()
            {
                return Err(e);
            }
        }
        r
    }

    /// Fill [`Session::last_change`] when command `id` changed something the user sees: the ops
    /// it logged since `log_start`, or live (undo-less) changes inside an interaction.
    fn report_change(&mut self, id: &str, params: &Value, result: &Value, log_start: usize, commits_before: u64, silent_before: u64) {
        if change_report::is_background(id) {
            return;
        }
        // (with what the command saved while it ran)
        let mut logged = std::mem::take(&mut self.saved_early);
        logged.extend_from_slice(self.pending_log.get(log_start..).unwrap_or_default());
        let (photos, kind, live) = match change_report::summarize(&logged) {
            Some((n, k)) => (n, k, false),
            None if self.silent_changes != silent_before => {
                // a drag or a turning dial: the active photo, and the ones moving along
                let n = self.interaction.as_ref().map_or(1, |i| 1 + i.others.len() + i.along.len());
                (n, change_report::ChangeKind::Develop, self.interaction.is_some())
            }
            None => return,
        };
        let label = if self.commits != commits_before {
            self.undo.last().map(|e| e.label.clone())
        } else if live {
            self.interaction.as_ref().map(|i| i.label.clone())
        } else {
            None
        };
        let label = label.or_else(|| find_command(id).map(|c| c.label.to_string())).unwrap_or_else(|| id.to_string());
        let detail = ["undone", "redone"].iter().find_map(|k| result.get(*k).and_then(Value::as_str)).map(str::to_string);
        // the end of a drag commits the value it was moving: still that value
        let control = change_report::control_of(id, params).or_else(|| {
            (id == "develop.endInteraction").then(|| self.last_change.as_ref().filter(|c| c.live).and_then(|c| c.control.clone())).flatten()
        });
        self.change_seq = self.change_seq.wrapping_add(1);
        self.last_change = Some(change_report::ChangeReport {
            seq: self.change_seq,
            command: id.to_string(),
            params: params.clone(),
            label,
            photos,
            kind,
            control,
            detail,
            live,
        });
    }

    /// Hand `presets.json` to the background saver ([`presets_save`]) when this session saves
    /// in the background and `store` can be written from another thread; `known` is the hash
    /// of what the file holds (0: unknown). Whether it was handed over (else: save it now).
    pub(crate) fn save_presets_in_background(&mut self, store: &dyn lcc_catalog::Store, known: u64) -> bool {
        if !self.background_saves {
            return false;
        }
        let Some(writer) = store.background_writer() else { return false };
        if self.presets_saver.is_none() {
            self.presets_saver = presets_save::Saver::start();
        }
        let Some(saver) = self.presets_saver.as_ref() else { return false };
        saver.save(presets_save::Snapshot::of(self), writer, "presets.json", known);
        true
    }

    /// Outcome of background `presets.json` saves since the last call (once): failure reason, or the newest save
    /// landing ([`presets_save::Saver::take_outcome`]).
    pub(crate) fn presets_save_outcome(&self) -> Option<presets_save::Outcome> {
        self.presets_saver.as_ref().and_then(presets_save::Saver::take_outcome)
    }

    /// [`Session::presets_save_outcome`] has something to report (cheap).
    pub(crate) fn presets_save_outcome_ready(&self) -> bool {
        self.presets_saver.as_ref().is_some_and(presets_save::Saver::outcome_ready)
    }

    /// Wait (bounded) for a background `presets.json` save; true when none still runs (always without a saver).
    pub(crate) fn flush_presets(&self) -> bool {
        let Some(s) = &self.presets_saver else { return true };
        let done = s.flush(presets_save::flush_wait());
        if !done {
            log::warn!("presets: the background save is taking long; not waiting for it");
        }
        done
    }

    pub fn commands(&self) -> Vec<CommandInfo> {
        command_specs().iter().map(|c| c.info(self)).collect()
    }

    /// Apply an op as one undoable step. A new edit: one that would make a smart album include
    /// itself is refused here, whichever command, task or caller asked ([`Catalog::apply_new`]);
    /// undo, redo and opening a library bring back what was and are not held to that.
    pub fn commit(&mut self, label: &str, op: Op) -> Result<()> {
        self.commit_with(label, op, true, Vec::new())
    }

    /// [`Session::commit`] for a step that points the photos `repointed` at written copies of their files
    /// ([`UndoEntry::repointed`]).
    pub(crate) fn commit_repointing(&mut self, label: &str, op: Op, repointed: Vec<PhotoId>) -> Result<()> {
        self.commit_with(label, op, true, repointed)
    }

    /// [`Session::commit`] for records whose files are already in the system trash: they follow even while sidecar
    /// writes are stuck (the most such a write can leave behind is an `.xmp` with no photo).
    pub(crate) fn commit_files_gone(&mut self, label: &str, op: Op) -> Result<()> {
        self.flush_sidecar_writes();
        self.commit_with(label, op, false, Vec::new())
    }

    fn commit_with(&mut self, label: &str, op: Op, settle: bool, repointed: Vec<PhotoId>) -> Result<()> {
        // (an import's chunk or ending is saved by its own checkpoint turn, never as an undo step)
        op.check_recordable()?;
        // the flat-field maps the edit's settings came with go in first (`vignetting_calibration_io`)
        let mut op = self.with_vignetting_maps(op);
        self.mark_batch(&mut op);
        let fwd = op.clone();
        let inv = self.apply_through(op, Catalog::apply_new, settle)?;
        let edit = fwd.clone();
        self.pending_log.push(fwd);
        self.undo.push(UndoEntry {
            label: label.to_string(),
            op: inv,
            folder: None,
            profile: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            moves_companions: false,
            repointed,
            kept_sidecars: Vec::new(),
            view: None,
            selection: None,
        });
        self.commits = self.commits.wrapping_add(1);
        if self.hold_stepped && !self.in_run_step {
            // an edit between a run's steps: they can't be folded any more (the run sees it on
            // its next step or at its end), so the history is cut now, not when the next step comes
            self.undo_hold = std::sync::Weak::new();
            self.hold_stepped = false;
        }
        self.trim_undo();
        for mut dropped in self.redo.drain(..) {
            self.pending_sidecar_repairs.append(&mut dropped.retry_sidecars);
        }
        // after the undo step, so a correction worked out now is journalled after the edit it completes
        self.follow_ups_of(&edit);
        Ok(())
    }

    /// The background work that an edit asks for: an Upright analysis, the search for the skin that Smooth Skin wants, what goes
    /// with a flat-field map that is withdrawn. An import asks for it too, from its photos' settings.
    fn follow_ups_of(&mut self, edit: &Op) {
        self.upright_after(edit);
        self.skin_after(edit);
        self.vignetting_after(edit);
    }

    /// [`Catalog::apply`] for what brings back what was (an undo or a redo).
    fn apply_catalog(&mut self, op: Op) -> Result<Op> {
        self.apply_through(op, Catalog::apply, true)
    }

    /// Apply `op` with `apply` (the catalog's way in for a new edit or for bringing back what
    /// was), then forget what the session cached of the photos it replaced.
    fn apply_through(
        &mut self,
        op: Op,
        apply: fn(&mut Catalog, Op) -> std::result::Result<Op, lcc_catalog::CatalogError>,
        settle: bool,
    ) -> Result<Op> {
        let seen = self.before_apply(&op, settle)?;
        let inv = apply(&mut self.catalog, op)?;
        self.after_apply(seen);
        Ok(inv)
    }

    /// What `apply_through` does before the catalog takes an op: settle the sidecar writes that the op could race, and note
    /// which photos' caches the op will leave stale. (Split from the rest so that an import's chunk can say that it is applied
    /// between the two: [`import_turn`].)
    fn before_apply(&mut self, op: &Op, settle: bool) -> Result<Applying> {
        // a sidecar write still queued for a photo whose file moves, goes or changes would land at the old place
        if settle && op_moves_files(op) {
            self.settle_sidecar_writes()?;
        }
        // Retain only cache IDs while the catalog consumes the operation. Cloning an import
        // batch here also cloned every photo, although commit already keeps the journal copy.
        let mut seen = Applying::default();
        let mut pending = vec![op];
        while let Some(op) = pending.pop() {
            match op {
                Op::SetContent { id, .. } => {
                    seen.invalidated.push(*id);
                    let before = self.catalog.photo(*id);
                    seen.replaced.push(ReplacedFile {
                        id: *id,
                        hash: before.and_then(|p| p.content_hash.clone()),
                        pixels: before.map(|p| media::content_key(p)),
                    });
                }
                Op::SetFile { id, .. } => {
                    seen.invalidated.push(*id);
                    seen.moved.push(*id);
                    seen.renamed.push(*id);
                }
                Op::Relink { id, .. } => {
                    seen.invalidated.push(*id);
                    seen.moved.push(*id);
                }
                Op::RemovePhoto { id } => seen.invalidated.push(*id),
                // a video's decoded source is its poster frame: a new poster time (or new stream facts) needs a new
                // one, and so does a trim, which moves the default poster into the trimmed range
                Op::SetVideoPoster { id, .. } | Op::SetVideoMeta { id, .. } | Op::SetVideoTrim { id, .. } => seen.invalidated.push(*id),
                Op::AddPhoto { photo } => {
                    seen.invalidated.push(photo.id);
                    seen.added_photo = true;
                }
                Op::Batch { ops } => pending.extend(ops),
                _ => {}
            }
        }
        // metadata is not written any more into a file that the photo leaves or that was replaced (whoever moves files on
        // disk has waited for that before: `settle_embedded_write`)
        self.call_off_embedded_write(|id| seen.invalidated.contains(&id));
        Ok(seen)
    }

    /// What `apply_through` does after the catalog took an op: forget what the session cached of the photos it replaced.
    fn after_apply(&mut self, seen: Applying) {
        let Applying { invalidated, replaced, moved, renamed, added_photo } = seen;
        // (the app renamed or moved these files itself: a running job over image files reads them where they are now)
        if !renamed.is_empty() {
            let (renamed, cat) = (renamed.into_iter().collect::<std::collections::HashSet<_>>(), &self.catalog);
            self.embedded_run
                .follow(|id, _| renamed.contains(&id).then(|| cat.photo(id).and_then(|p| sidecar::file_path(p)).map(str::to_string)).flatten());
        }
        for id in invalidated {
            self.media.forget(id);
        }
        if !moved.is_empty() {
            crate::cmd::previews::refresh_jobs_of(self, &moved);
        }
        if added_photo {
            self.ml.photo_added();
            // the cap of `subject-masks/` grows with the library: an import's export keeps what its previews found
            crate::subject_store::library_grew(self.catalog.len());
        }
        for ReplacedFile { id, hash, pixels } in replaced {
            // (the app wrote metadata into the file: other bytes, the same picture)
            if self.catalog.photo(id).is_some_and(|p| p.content_hash != hash && pixels.is_some_and(|key| media::content_key(p) == key)) {
                continue;
            }
            self.ml.content_replaced(id);
            #[cfg(not(target_arch = "wasm32"))]
            self.faces.content_replaced(id);
        }
    }

    /// [`Session::commit`] for an op that goes with a folder already renamed on disk; the undo
    /// step renames it back (`folder` is the undo direction: current place → old place).
    pub(crate) fn commit_with_folder(&mut self, label: &str, op: Op, folder: FolderMove) -> Result<()> {
        self.commit(label, op)?;
        if let Some(e) = self.undo.last_mut() {
            e.folder = Some(folder);
        }
        Ok(())
    }

    /// The box to cut a face's picture from: the detector's, when the scan has looked at the face (every face is then shown
    /// equally close, however loosely or tightly its own region was drawn), else the region's own box.
    pub fn face_view(&self, id: PhotoId, rect: lcc_geom::Rect) -> lcc_geom::Rect {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(v) = self.faces.index.view(id.0, &rect) {
            return v;
        }
        let _ = id;
        rect
    }

    /// Where things stand before a command commits a step it may have to take back if it then fails
    /// ([`Session::committed_step`]).
    pub(crate) fn before_step(&self) -> BeforeStep {
        BeforeStep { commits: self.commits, log: self.pending_log.len() }
    }

    /// The one step committed since `before`, for [`Session::take_back`]; `None` when no step, or more than one, was
    /// committed since.
    pub(crate) fn committed_step(&self, before: BeforeStep) -> Option<CommittedStep> {
        (self.commits == before.commits.wrapping_add(1) && !self.undo.is_empty()).then(|| CommittedStep {
            commits: self.commits,
            undo_len: self.undo.len(),
            pending: (self.pending_log.len() == before.log.saturating_add(1)).then_some(before.log),
        })
    }

    /// Take back `step`, the step a command committed before it failed, as an undo would, with nothing left to redo.
    /// Only that step: when anything was committed, undone or merged ([`Session::merge_undo`]) since it, the top of the
    /// undo stack may be a step that isn't the command's, and this refuses instead. When the step isn't written to the
    /// library's log yet, it leaves the queue, so neither it nor its reversal reaches the disk; otherwise the reversal
    /// is logged like an undo. A step that can't be taken back stays on the undo stack, and the error says why.
    pub(crate) fn take_back(&mut self, step: CommittedStep) -> Result<()> {
        // A later commit changes the count; an undo, a redo or a merge changes the stack's length (at the cap a commit
        // leaves the length as it was, but changes the count).
        if self.commits != step.commits || self.undo.len() != step.undo_len {
            return Err(EngineError::Other("the step to take back is no longer the last one".into()));
        }
        let mut e = self.undo.pop().ok_or_else(|| EngineError::Other("nothing to take back".into()))?;
        if let Err(err) = self.apply_with_files(&mut e, &rename::RealFs) {
            self.undo.push(e);
            return Err(err);
        }
        self.drop_gone_from_selection();
        self.reconcile_view();
        self.vignetting_after(&e.op);
        // Dropping the queued step, rather than logging its reversal after it, keeps a write cut short (a crash, a full
        // disk) from saving the step without its reversal: each op is its own record in the log.
        match step.pending.filter(|at| at.saturating_add(1) == self.pending_log.len()) {
            Some(at) => self.pending_log.truncate(at),
            None => self.pending_log.push(e.op),
        }
        Ok(())
    }

    /// Apply an op that is the app's own bookkeeping rather than something the user did (faces found by the background
    /// scan, a raw's as-shot white read by a decode, raws rechecked after an update): journaled like any op, but not
    /// an undo step, and it leaves the redo stack alone.
    pub(crate) fn apply_system(&mut self, op: Op) -> Result<()> {
        op.check_recordable()?;
        let fwd = op.clone();
        let inverse = self.catalog.apply(op)?;
        self.pending_log.push(fwd);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(undo) = &mut self.sync_undo {
            undo.push(inverse);
        }
        #[cfg(target_arch = "wasm32")]
        drop(inverse);
        Ok(())
    }

    /// Leaving photo `id` after editing it: keep its settings as an automatic version (when they
    /// differ from its latest version; at most [`AUTO_VERSIONS`] auto versions, oldest dropped).
    /// Saved with the library but not an undo step.
    pub fn auto_version(&mut self, id: PhotoId) {
        let Some(p) = self.catalog.photo(id) else { return };
        if !p.is_edited() || p.versions.last().is_some_and(|v| v.settings.same_ignoring_analyses(&p.develop)) || self.interaction.is_some() {
            return;
        }
        let mut versions = p.versions.clone();
        let created = (self.clock)();
        let name = lcc_catalog::dates::display_time(&created);
        // (a version keeps no analyses either: every automatic version is written again with each change of the list)
        versions.push(lcc_catalog::Version { name, created, settings: DevelopSettings::lean(&p.develop), auto: true });
        let autos = versions.iter().filter(|v| v.auto).count();
        if autos > AUTO_VERSIONS
            && let Some(i) = versions.iter().position(|v| v.auto)
        {
            versions.remove(i);
        }
        let op = Op::SetVersions { id, versions };
        if self.catalog.apply(op.clone()).is_ok() {
            self.pending_log.push(op);
        }
    }

    /// Fold the last `n` undo steps into one (commands that commit step by step because each op
    /// depends on the state the previous one left).
    /// How many undo steps were committed in this session so far: what a command that commits
    /// several steps compares before and after to merge them ([`Session::merge_undo`]).
    pub fn commits(&self) -> u64 {
        self.commits
    }

    /// Drop the oldest undo steps past [`UNDO_STEPS`], keeping the sidecar repairs they owed;
    /// nothing while a run holds the history ([`Session::hold_undo`]).
    pub(crate) fn trim_undo(&mut self) {
        if self.undo_hold.strong_count() > 0 {
            return;
        }
        let excess = self.undo.len().saturating_sub(UNDO_STEPS);
        for mut dropped in self.undo.drain(..excess) {
            self.undo_dropped = self.undo_dropped.wrapping_add(1);
            self.pending_sidecar_repairs.append(&mut dropped.retry_sidecars);
        }
    }

    /// Do `f`, a run's own step ([`Session::hold_undo`]): the commits it makes keep the hold, and
    /// any other commit after the run's first one ends it. Every commit a run makes for the hold
    /// goes through here.
    pub(crate) fn run_step<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let (was, commits) = (std::mem::replace(&mut self.in_run_step, true), self.commits);
        // a panic in `f` (caught further up, at the command) must not leave the flag set
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.in_run_step = was;
        self.hold_stepped |= self.commits != commits;
        match out {
            Ok(out) => out,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    /// Let a long run that commits many steps (a synchronize) fold them into one step: while the
    /// returned token lives, the history is not cut to [`UNDO_STEPS`], so the run's first steps
    /// are still there when it merges them ([`Session::merge_undo`]) and one Undo takes back the
    /// whole run. The run drops the token when it is done (or abandoned) and calls
    /// [`Session::trim_undo`]; a commit after the token died does it too. Runs that overlap
    /// share one token: the history is cut once the last of them lets go.
    pub(crate) fn hold_undo(&mut self) -> std::sync::Arc<()> {
        if let Some(token) = self.undo_hold.upgrade() {
            return token;
        }
        let token = std::sync::Arc::new(());
        self.undo_hold = std::sync::Arc::downgrade(&token);
        self.hold_stepped = false;
        token
    }

    /// Where the undo history stands, counting the steps it dropped past its cap: the difference
    /// between two marks is how many undo steps were added in between, after any a command folded
    /// into one ([`Session::merge_undo`]), which [`Session::commits`] still counts apart.
    pub(crate) fn undo_mark(&self) -> u64 {
        (self.undo.len() as u64).wrapping_add(self.undo_dropped)
    }

    pub fn merge_undo(&mut self, n: usize, label: &str) {
        if n < 2 || n > self.undo.len() {
            return;
        }
        let Some(entries) = self.undo.get(self.undo.len() - n..) else { return };
        // Steps that only moved the view (the person navigated while a long run committed its steps) stay as they are,
        // above the folded step; the run's own steps are the ones that fold.
        if entries.iter().filter(|e| !e.is_navigation()).count() < 2 {
            return;
        }
        // Folder moves and partially applied file steps stay on their own.
        if entries.iter().any(|e| {
            e.folder.is_some() || e.profile.is_some() || !e.retry_inverse.is_empty() || !e.retry_sidecars.is_empty() || !e.kept_sidecars.is_empty()
        }) {
            return;
        }
        let moves_companions = entries.iter().any(|e| e.moves_companions);
        let repointed = entries.iter().flat_map(|e| e.repointed.iter().copied()).collect();
        let (moves, tail): (Vec<_>, Vec<_>) = self.undo.split_off(self.undo.len() - n).into_iter().partition(UndoEntry::is_navigation);
        // the folded step puts back the selection the first of them was made on, and Redo the last one's
        let selection = match (tail.first().and_then(|e| e.selection.as_ref()), tail.last().and_then(|e| e.selection.as_ref())) {
            (Some(first), Some(last)) => Some(view_undo::SelectionMemo { restore: first.restore.clone(), other: last.other.clone() }),
            _ => None,
        };
        let ops = tail.into_iter().rev().map(|e| e.op).collect();
        self.undo.push(UndoEntry {
            label: label.to_string(),
            op: Op::Batch { ops },
            folder: None,
            profile: None,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            moves_companions,
            repointed,
            kept_sidecars: Vec::new(),
            view: None,
            selection,
        });
        self.undo.extend(moves);
    }

    /// Apply and journal (so it is saved) without an undo step: a change the app made by itself, not the user.
    pub(crate) fn apply_unrecorded(&mut self, op: Op) -> Result<()> {
        op.check_recordable()?;
        let fwd = op.clone();
        self.catalog.apply(op)?;
        self.pending_log.push(fwd);
        Ok(())
    }

    /// Apply without recording undo (interactive previews).
    fn apply_silent(&mut self, op: Op) -> Result<()> {
        self.catalog.apply(op)?;
        self.silent_changes = self.silent_changes.wrapping_add(1);
        Ok(())
    }

    pub fn undo_step(&mut self) -> Result<String> {
        self.undo_step_with(&rename::RealFs)
    }

    pub(crate) fn undo_step_with(&mut self, fs: &dyn rename::MoveFs) -> Result<String> {
        let mut e = self.undo.pop().ok_or_else(|| EngineError::Other("nothing to undo".into()))?;
        if e.view.is_some() {
            return Ok(self.take_view_step(e, true));
        }
        if let Err(err) = self.record_embedded_write_before(&e.op) {
            self.undo.push(e);
            return Err(err);
        }
        // a replaced camera profile's file goes back first (nothing else changes when that fails)
        let swapped = match e.profile.as_ref().map(|sw| chart_profiling::apply_swap(self, sw)) {
            Some(Err(err)) => {
                self.undo.push(e);
                return Err(err);
            }
            Some(Ok(back)) => Some(back),
            None => None,
        };
        let redo = match self.apply_with_files(&mut e, fs) {
            Ok(r) => r,
            Err(err) => {
                // (the profile file goes back as it was)
                if let Some(back) = &swapped {
                    let _ = chart_profiling::apply_swap(self, back);
                }
                self.undo.push(e);
                return Err(err);
            }
        };
        self.drop_gone_from_selection();
        if !self.restore_selection(e.selection.as_ref(), single_photo(&e.op, 0)) {
            self.show_undone(&e.op);
        }
        self.reconcile_view();
        let applied = e.op.clone();
        // AI masks still computing for what was undone stop
        self.segmenter.cancel_recompute(single_photo(&e.op, 0));
        self.pending_log.push(e.op);
        let rechecked = if e.folder.is_none() { self.recheck_repointed(&applied) } else { Vec::new() };
        let redo = after(rechecked, redo);
        self.redo.push(UndoEntry {
            label: e.label.clone(),
            op: redo,
            folder: e.folder.as_ref().map(FolderMove::reversed),
            profile: swapped,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            moves_companions: e.moves_companions,
            repointed: std::mem::take(&mut e.repointed),
            kept_sidecars: std::mem::take(&mut e.kept_sidecars),
            view: None,
            selection: e.selection.as_ref().map(view_undo::SelectionMemo::reversed),
        });
        // a step that brings back Smooth Skin without its skin gets it again (kept for the session: no model runs)
        self.skin_after(&applied);
        self.vignetting_after(&applied);
        Ok(e.label)
    }

    pub fn redo_step(&mut self) -> Result<String> {
        self.redo_step_with(&rename::RealFs)
    }

    pub(crate) fn redo_step_with(&mut self, fs: &dyn rename::MoveFs) -> Result<String> {
        let mut e = self.redo.pop().ok_or_else(|| EngineError::Other("nothing to redo".into()))?;
        if e.view.is_some() {
            return Ok(self.take_view_step(e, false));
        }
        if let Err(err) = self.record_embedded_write_before(&e.op) {
            self.redo.push(e);
            return Err(err);
        }
        // a replaced camera profile's file goes back first (nothing else changes when that fails)
        let swapped = match e.profile.as_ref().map(|sw| chart_profiling::apply_swap(self, sw)) {
            Some(Err(err)) => {
                self.redo.push(e);
                return Err(err);
            }
            Some(Ok(back)) => Some(back),
            None => None,
        };
        let undo = match self.apply_with_files(&mut e, fs) {
            Ok(r) => r,
            Err(err) => {
                // (the profile file goes back as it was)
                if let Some(back) = &swapped {
                    let _ = chart_profiling::apply_swap(self, back);
                }
                self.redo.push(e);
                return Err(err);
            }
        };
        self.drop_gone_from_selection();
        if !self.restore_selection(e.selection.as_ref(), single_photo(&e.op, 0)) {
            self.show_undone(&e.op);
        }
        self.reconcile_view();
        let applied = e.op.clone();
        // a redone preset or paste computes the AI masks it brings again
        if let Some(id) = single_photo(&e.op, 0) {
            self.want_missing_masks(id);
        }
        self.pending_log.push(e.op);
        let rechecked = if e.folder.is_none() { self.recheck_repointed(&applied) } else { Vec::new() };
        let undo = after(rechecked, undo);
        self.undo.push(UndoEntry {
            label: e.label.clone(),
            op: undo,
            folder: e.folder.as_ref().map(FolderMove::reversed),
            profile: swapped,
            retry_inverse: Vec::new(),
            retry_sidecars: Vec::new(),
            moves_companions: e.moves_companions,
            repointed: std::mem::take(&mut e.repointed),
            kept_sidecars: std::mem::take(&mut e.kept_sidecars),
            view: None,
            selection: e.selection.as_ref().map(view_undo::SelectionMemo::reversed),
        });
        // a step that brings back Smooth Skin without its skin gets it again (kept for the session: no model runs)
        self.skin_after(&applied);
        self.vignetting_after(&applied);
        Ok(e.label)
    }

    /// An undo or redo that removes photos from the library (undoing an import, a virtual copy, a
    /// duplicate…) takes them out of the selection too: a selection never names photos that don't
    /// exist (found by the SIL harness, docs/testing-sil.md).
    fn drop_gone_from_selection(&mut self) {
        let catalog = &self.catalog;
        self.selection.ids.retain(|&id| catalog.photo(id).is_some());
        if self.selection.active.is_some_and(|a| !self.selection.ids.contains(&a)) {
            self.selection.active = self.selection.ids.first().copied();
            self.active_mask = None;
            self.active_spot = None;
        }
    }

    /// After an undo or redo that changed one photo (its edit, rating, flag, label, metadata or
    /// versions), that photo becomes the active one, as in Lightroom Classic, so the change is on
    /// screen (issue #293). It joins the selection if it isn't in it; nothing changes for steps
    /// that touch several photos, albums or files, or for a photo not in the current view.
    fn show_undone(&mut self, op: &Op) {
        let Some(id) = single_photo(op, 0) else { return };
        if self.selection.active == Some(id) || !self.visible().contains(&id) {
            return;
        }
        if !self.selection.contains(id) {
            self.selection = Selection { ids: vec![id], active: Some(id) };
        } else {
            self.selection.active = Some(id);
        }
        self.active_mask = None;
        self.active_spot = None;
    }

    /// Apply an undo/redo op, first renaming the step's folder and moving the files its renames
    /// imply (all or nothing). Files that can't be moved back after a failure are reported and the
    /// library follows them (a logged change outside the undo history), so none goes missing; the
    /// folder is only moved back when no file was left behind at its new path.
    fn apply_with_files(&mut self, entry: &mut UndoEntry, fs: &dyn rename::MoveFs) -> Result<Op> {
        // The entry is detached from self.undo/self.redo: include it before any global
        // repair can retire, then retry revalidates it before moving its own packets.
        rename::validate_sidecars(fs, &entry.retry_sidecars).map_err(|e| EngineError::Other(format!("can't move the files back: {e}")))?;
        // Repair discarded file steps before another path change can stale their exact paths.
        // Unrelated metadata history must remain usable while a sidecar is still unwritable.
        if entry.folder.is_some() || !entry.retry_sidecars.is_empty() || !self.file_moves_of(entry).is_empty() {
            self.repair_sidecars_with(fs).map_err(|e| EngineError::Other(format!("can't move the files back: {e}")))?;
        }
        if entry.folder.is_some() {
            self.settle_embedded_folders().map_err(|e| EngineError::Other(format!("can't move the folder back: {e}")))?;
        }
        rename::retry_sidecars(fs, &mut entry.retry_sidecars).map_err(|e| EngineError::Other(format!("can't move the files back: {e}")))?;
        let op = &entry.op;
        let folder = entry.folder.as_ref();
        if let Some(f) = folder {
            cmd::folders::folder_on_disk(&f.from, &f.to).map_err(|e| EngineError::Other(format!("can't move the folder back: {e}")))?;
        }
        let undo_folder = || {
            if let Some(f) = folder {
                let _ = cmd::folders::folder_on_disk(&f.to, &f.from);
            }
        };
        let moves = self.file_moves_of(entry);
        let retired = match rename::move_all_keeping(fs, &moves, &entry.kept_sidecars) {
            Ok(retired) => retired,
            Err(mut e) => {
                entry.retry_sidecars.append(&mut e.pending_sidecars);
                if e.stuck.is_empty() {
                    undo_folder();
                }
                let (message, mut inverses) = self.follow_stuck(op, e, false);
                // A later successful retry observes the corrected paths. Retain their old paths
                // now, so the opposite history direction still restores the entire original step.
                inverses.append(&mut entry.retry_inverse);
                entry.retry_inverse = inverses;
                return Err(EngineError::Other(format!("can't move the files back: {message}")));
            }
        };
        match self.apply_catalog(op.clone()) {
            Ok(inv) => {
                if let Some(f) = folder.filter(|f| !f.from.is_empty() && !f.to.is_empty()) {
                    cmd::browse::follow_folder(self, &f.from, &f.to);
                    cmd::browse::follow_moved_files(self, &f.from, &f.to);
                }
                // the step that reverses this one copies back what this one dropped sources beside
                entry.kept_sidecars = retired;
                if entry.retry_inverse.is_empty() {
                    Ok(inv)
                } else {
                    let mut ops = match inv {
                        Op::Batch { ops } => ops,
                        op => vec![op],
                    };
                    ops.append(&mut entry.retry_inverse);
                    Ok(Op::Batch { ops })
                }
            }
            Err(e) => {
                let back: Vec<(String, String)> = moves.iter().rev().map(|(a, b)| (b.clone(), a.clone())).collect();
                if let Err(mut be) = rename::move_all_keeping(fs, &back, &retired) {
                    entry.retry_sidecars.append(&mut be.pending_sidecars);
                    return Err(EngineError::Other(format!("{e}; the files could not all be moved back: {}", be.message)));
                }
                undo_folder();
                Err(e)
            }
        }
    }

    /// Ops applied since the last call, for the op-log store.
    pub fn drain_log(&mut self) -> Vec<Op> {
        std::mem::take(&mut self.pending_log)
    }

    pub fn active(&self) -> Option<PhotoId> {
        self.selection.active.filter(|id| self.catalog.photo(*id).is_some())
    }

    pub fn develop_of(&self, id: PhotoId) -> Option<Arc<DevelopSettings>> {
        self.catalog.photo(id).map(|p| p.develop.clone())
    }

    /// Change a photo's develop settings. During an interaction the change is previewed without an
    /// undo step; otherwise it is committed with a history entry.
    pub fn set_develop(&mut self, id: PhotoId, settings: DevelopSettings, label: &str) -> Result<()> {
        let now = (self.clock)();
        // Auto Sync carries the edit as asked; each photo then fits its own crop (review of #1990)
        let mut requested = settings;
        // an edit of a preset's provisional masks makes them the photographer's own
        if let Some(before) = self.develop_of(id) {
            lcc_develop::presets::settle_provisional(&before, &mut requested);
        }
        let settings = Arc::new(self.fit_constrained_crop(id, requested.clone()));
        let crop_edited = self.develop_of(id).is_some_and(|d| d.crop.geometry != requested.crop.geometry);
        if let Some(i) = &mut self.interaction
            && i.photo == id
        {
            i.crop_edited |= crop_edited;
            let (original, along) = (i.original.clone(), i.along.clone());
            self.apply_silent(Op::SetDevelop { id, settings, label: label.into(), edited: Some(now) })?;
            if !along.is_empty() {
                self.live_sync(id, &original, &requested, label, &along)?;
            }
            return Ok(());
        }
        // masks Auto Sync carries to the other selected photos are linked with their copies there
        let mut settings = settings;
        if self.auto_sync_applies(id, label) {
            let links = self.link_edited_masks(id, &mut requested);
            if !links.is_empty() {
                let mut s = (*settings).clone();
                for m in &mut s.masks {
                    if let Some((_, l)) = links.iter().find(|(mid, _)| *mid == m.id) {
                        m.link = l.clone();
                    }
                }
                settings = Arc::new(s);
            }
        }
        let own_auto = self.own_auto_wb(id, &requested, label);
        let mut ops = vec![self.develop_op(id, (*settings).clone(), label).ok_or(lcc_catalog::CatalogError::NoPhoto(id))?];
        let (synced, compute) = self.auto_sync_ops(id, &requested, label, &own_auto);
        ops.extend(synced);
        let carried = ops.len() > 1;
        let op = if ops.len() == 1 { ops.remove(0) } else { Op::Batch { ops } };
        self.commit(label, op)?;
        if carried {
            self.synced_edits = self.synced_edits.wrapping_add(1);
        }
        // AI masks Auto Sync carried over are computed on each photo from its own pixels
        for x in compute {
            let _ = if self.segmenter.background { self.compute_masks_later(x, false).map(|_| ()) } else { self.compute_masks(x, false).map(|_| ()) };
        }
        Ok(())
    }

    /// "Constrain Crop" keeps the stored crop inside the warped photo, as Lightroom does (issue
    /// #1927): turning it on, or an edit that changes the warp (Geometry, Upright, lens corrections,
    /// their sections' eyes) while it is on, shrinks the crop about its centre until no blank corner
    /// is left, so the Crop tool shows what the render keeps. An edit of the crop itself is left as
    /// drawn (the render still constrains it).
    fn fit_constrained_crop(&self, id: PhotoId, mut d: DevelopSettings) -> DevelopSettings {
        if !d.geometry.constrain_crop {
            return d;
        }
        let Some(photo) = self.catalog.photo(id) else { return d };
        let before = &photo.develop;
        let turned_on = !before.geometry.constrain_crop;
        let warp_changed = before.geometry != d.geometry
            || before.optics != d.optics
            || before.orientation != d.orientation
            || ["geometry", "optics"].iter().any(|s| before.section_enabled(s) != d.section_enabled(s));
        let crop_edited = before.crop.geometry != d.crop.geometry;
        if !(turned_on || (warp_changed && !crop_edited)) {
            return d;
        }
        let frame = lcc_pipeline::geometry::Frame::with_lens(
            photo.width.max(1) as usize,
            photo.height.max(1) as usize,
            &d,
            true,
            crate::media::render_lens(photo),
        );
        d.crop.geometry.rect = frame.crop.rect;
        // The crop tool shows an untouched photo's crop locked to the photo's shape (until the lock
        // is turned off). This fit is the first edit of that crop, so it keeps the lock: the box
        // the tool shows after an Upright, a Transform slider or a lens correction stays locked, at
        // the ratio it has now.
        if before.crop == lcc_develop::Crop::default() && d.crop.aspect.is_none() && !self.crop_default_free {
            let (pw, ph) = (f64::from(photo.width.max(1)), f64::from(photo.height.max(1)));
            let (w, h) = if d.orientation.swaps_axes() { (ph, pw) } else { (pw, ph) };
            let r = d.crop.geometry.rect_px(w, h);
            if r.width() > 0.0 && r.height() > 0.0 && d.crop.geometry.rect != before.crop.geometry.rect {
                d.crop.aspect = Some(((r.width() * 100.0).round().max(1.0) as u32, (r.height() * 100.0).round().max(1.0) as u32));
            }
        }
        d
    }

    /// With Auto Sync on, the ops that carry an edit of the active photo `id` (to `new`, as asked,
    /// before its crop is fitted) over to the other selected photos: only the settings that changed;
    /// never spot removal or red eye (they belong to one photo's pixels), nor the rendering process
    /// (Sync doesn't carry it either), nor history / snapshot restores. Constrain Crop then fits each
    /// photo's own crop: the active photo's fitted crop is never copied over another's. Masks are
    /// merged into each photo's own ([`lcc_develop::recipe::sync_masks`]): AI selections travel as
    /// recipes, never as the active photo's pixels. Also returns the photos whose AI masks now
    /// need computing.
    ///
    /// White balance goes on each photo as the active photo's mode or value on the photo's own
    /// scale ([`sync_same`]): As Shot its own camera white, Auto its own (`own_auto`, worked out
    /// on its pixels), a Temp or Tint the same number, only the slider that moved.
    fn auto_sync_ops(
        &self,
        id: PhotoId,
        new: &DevelopSettings,
        label: &str,
        own_auto: &std::collections::HashMap<PhotoId, (f64, f64)>,
    ) -> (Vec<Op>, Vec<PhotoId>) {
        let Some(old) = self.develop_of(id) else { return (Vec::new(), Vec::new()) };
        self.auto_sync_ops_from(id, &old, new, label, own_auto)
    }

    /// A live frame of an Auto Sync interaction (LR-AUTOSYNC-LIVE): the other selected photos go
    /// back to their settings at the start and take the edit from `original` to `new` as the
    /// commit will, previewed without an undo step.
    fn live_sync(
        &mut self,
        id: PhotoId,
        original: &DevelopSettings,
        new: &DevelopSettings,
        label: &str,
        along: &[(PhotoId, Arc<DevelopSettings>)],
    ) -> Result<()> {
        for (x, d) in along {
            self.apply_silent(Op::SetDevelop { id: *x, settings: d.clone(), label: label.into(), edited: None })?;
        }
        let (ops, _) = self.auto_sync_ops_from(id, original, new, label, &std::collections::HashMap::new());
        let mut sets = Vec::new();
        let mut stack = ops;
        while let Some(op) = stack.pop() {
            match op {
                Op::Batch { ops } => stack.extend(ops),
                op @ Op::SetDevelop { .. } => sets.push(op),
                _ => {}
            }
        }
        for op in sets {
            self.apply_silent(op)?;
        }
        Ok(())
    }

    fn auto_sync_ops_from(
        &self,
        id: PhotoId,
        old: &DevelopSettings,
        new: &DevelopSettings,
        label: &str,
        own_auto: &std::collections::HashMap<PhotoId, (f64, f64)>,
    ) -> (Vec<Op>, Vec<PhotoId>) {
        if !self.auto_sync_applies(id, label) {
            return (Vec::new(), Vec::new());
        }
        let masks_changed = old.masks != new.masks;
        let mut old_json = old.to_json();
        let mut new_json = new.to_json();
        // False is omitted from stored profile JSON. Keep it explicit for this comparison so
        // switching camera local tone mapping off is a change without copying untouched values.
        old_json["profile"]["camera_local_tone"] = Value::Bool(old.profile.camera_local_tone);
        new_json["profile"]["camera_local_tone"] = Value::Bool(new.profile.camera_local_tone);
        // Compare actual HDR leaves even when persisted defaults omit the whole HDR object.
        old_json["hdr"] = serde_json::json!(old.hdr);
        new_json["hdr"] = serde_json::json!(new.hdr);
        let mut delta = json_delta(&old_json, &new_json).unwrap_or_else(|| Value::Object(Default::default()));
        if let Some(o) = delta.as_object_mut() {
            for k in ["spots", "red_eye", "version", "process", "masks"] {
                o.remove(k);
            }
            // White balance travels whole (mode, temperature, tint and the scale they were written on), as
            // Sync copies it: a lone `temp` landing on a photo still on the legacy relative scale (6500 K = as
            // shot) would be read relative to that photo's own as-shot white and show a different Kelvin (#425).
            if o.contains_key("wb") {
                o.insert("wb".into(), serde_json::json!(new.wb));
            }
        }
        let settings_changed = delta.as_object().is_some_and(|o| !o.is_empty());
        if !settings_changed && !masks_changed {
            return (Vec::new(), Vec::new());
        }
        let wb_changed = delta.get("wb").is_some();
        // a crop goes on each photo fitted to its own frame (its tightness and place, in its own
        // orientation), never the active photo's rectangle on a frame of another shape
        // (the lock a Constrain Crop fit puts on an untouched crop with a warp edit is the active photo's own
        // view of its crop, not something to hand to the others: each photo gets its own, as a fit of its own)
        let warp_edit = old.geometry != new.geometry || old.optics != new.optics || old.orientation != new.orientation;
        let fit_lock = warp_edit && new.geometry.constrain_crop && old.crop.aspect.is_none();
        let new_crop = if fit_lock { lcc_develop::Crop { aspect: None, ..new.crop } } else { new.crop };
        let crop_changed = old.crop != new_crop;
        let adims = cmd::develop::crop_dims(self, id);
        let ainfo = self.source_info(id);
        // (a raw file shown from its embedded preview reads as no raw in its facts, and is one)
        let is_raw =
            |x: PhotoId, info: &lcc_pipeline::SourceInfo| info.raw || self.catalog.photo(x).is_some_and(|p| p.kind == lcc_catalog::MediaKind::Raw);
        let a_raw = is_raw(id, &ainfo);
        let mut compute = Vec::new();
        let ops = self
            .selection
            .ids
            .iter()
            .filter(|x| **x != id)
            .filter_map(|x| self.develop_of(*x).map(|d| (*x, d)))
            .filter_map(|(x, d)| {
                let mut synced = if settings_changed { lcc_develop::apply_partial(&d, &delta, 1.0) } else { (*d).clone() };
                if wb_changed {
                    // each photo on its own scale: Kelvin on a raw with one, relative elsewhere
                    lcc_pipeline::local::normalize_wb(&mut synced, &self.source_info(x));
                    let oinfo = self.source_info(x);
                    let o_raw = is_raw(x, &oinfo);
                    sync_same::synced_wb(&ainfo, old, new, &oinfo, &d, own_auto.get(&x).copied(), (a_raw, o_raw), &mut synced);
                }
                if crop_changed {
                    synced.crop = sync_same::synced_crop(&new_crop, adims, cmd::develop::crop_dims(self, x));
                }
                if masks_changed {
                    let (masks, needs) = lcc_develop::recipe::sync_masks(&old.masks, &new.masks, &d.masks, self.photo_aspect(x));
                    synced.masks = masks;
                    if needs {
                        compute.push(x);
                    }
                }
                upright_jobs::as_recipe(&d, &mut synced);
                let synced = self.fit_constrained_crop(x, synced);
                (synced != *d).then(|| self.develop_op(x, synced, label)).flatten()
            })
            .collect();
        (ops, compute)
    }

    /// The mask that stays selected when the active photo goes from `from` (with mask `mask`
    /// selected) to `to`: the same mask when the active photo stays; else its copy on `to`, the one
    /// linked with it ([`lcc_develop::Mask::link`]). `None` when `to` has no such mask, or the mask
    /// isn't linked.
    pub fn carried_mask(&self, from: Option<PhotoId>, mask: Option<u32>, to: Option<PhotoId>) -> Option<u32> {
        let (mask, to) = (mask?, to?);
        let there = self.develop_of(to)?;
        if from == Some(to) {
            return there.masks.iter().any(|m| m.id == mask).then_some(mask);
        }
        let here = self.develop_of(from?)?;
        let m = here.masks.iter().find(|m| m.id == mask)?;
        if m.link.is_empty() {
            return None;
        }
        there.masks.iter().find(|t| t.link == m.link).map(|t| t.id)
    }

    /// The id for a new mask on the active photo: past its highest mask, and past any mask deleted on it this session.
    pub fn next_mask_id_here(&self) -> u32 {
        let Some(photo) = self.active() else { return 1 };
        let masks = self.develop_of(photo);
        let free = masks.as_ref().map_or(1, |d| d.next_mask_id());
        let used = |id: u32| masks.as_ref().is_some_and(|d| d.masks.iter().any(|m| m.id == id));
        match self.mask_ids_issued.get(&photo.0).and_then(|h| h.checked_add(1)) {
            Some(past) if past > free && !used(past) => past,
            _ => free,
        }
    }

    /// Remember the highest id among the masks of `before` that `after` no longer has, on photo `id`.
    pub(crate) fn note_masks_gone(&mut self, id: PhotoId, before: &[lcc_develop::Mask], after: &[lcc_develop::Mask]) {
        if let Some(gone) = before.iter().filter(|b| !after.iter().any(|a| a.id == b.id)).map(|b| b.id).max() {
            let high = self.mask_ids_issued.entry(id.0).or_insert(0);
            *high = (*high).max(gone);
        }
    }

    /// Give the masks of `new` that differ from photo `id`'s (added or edited) and aren't linked yet
    /// a fresh link ([`lcc_develop::Mask::link`]); returns `(mask id, link)` of those.
    fn link_edited_masks(&self, id: PhotoId, new: &mut DevelopSettings) -> Vec<(u32, String)> {
        let Some(old) = self.develop_of(id) else { return Vec::new() };
        let mut out = Vec::new();
        for m in &mut new.masks {
            if m.link.is_empty() && old.masks.iter().find(|o| o.id == m.id) != Some(&*m) {
                m.link = new_mask_link(u64::from(m.id) ^ id.0);
                out.push((m.id, m.link.clone()));
            }
        }
        out
    }

    /// Auto Sync carries an edit of photo `id` labelled `label` to the other selected photos: it is
    /// on, `id` is the active photo of a selection of two or more, and the edit is not a History or
    /// snapshot restore.
    fn auto_sync_applies(&self, id: PhotoId, label: &str) -> bool {
        self.auto_sync
            && self.active() == Some(id)
            && self.selection.ids.len() >= 2
            && !label.starts_with("History:")
            && !label.starts_with("Restore ")
    }

    /// The op that sets a photo's develop settings and appends a History entry (for batches).
    pub fn develop_op(&self, id: PhotoId, settings: DevelopSettings, label: &str) -> Option<Op> {
        let p = self.catalog.photo(id)?;
        let mut settings = settings;
        // old masks (on the corrected frame) go onto the photo, from the frame they were drawn on:
        // masks this edit kept, under the photo's settings before it (a geometry edit then moves
        // the photo, not them); masks it brought in (paste, sync, a preset, a history step, a
        // sidecar), under the settings they came with, where they render now. Kept masks also
        // turn with an orientation change the edit makes (a sync or paste of the Crop group).
        let before = match &self.interaction {
            Some(i) if i.photo == id => Some(i.original.clone()),
            _ => self.develop_of(id),
        };
        // (a clip turns too: its frames are framed through the turn, `lcc_pipeline::grade::video_framing`)
        let turn = before.as_ref().and_then(|b| orientation_change(b.orientation, settings.orientation));
        if settings.masks.iter().any(|m| !m.on_photo) || turn.is_some() {
            let kept_frame = before.as_ref().and_then(|b| self.attach_frame(id, b).ok());
            let new_frame = self.attach_frame(id, &settings).ok();
            for m in &mut settings.masks {
                let kept = before.as_ref().is_some_and(|b| b.masks.contains(m));
                if let Some(f) = if kept { kept_frame.as_ref() } else { new_frame.as_ref() } {
                    lcc_pipeline::mask_space::attach(m, f);
                }
                if let (true, Some(t)) = (kept, turn) {
                    lcc_pipeline::mask_space::turn(m, t);
                }
            }
        }
        // the other stores of the oriented photo the edit kept (spots, red eye, Lens Blur, guides, Upright, the
        // Transform sliders) follow the change of orientation too
        if let (Some(b), Some(t)) = (&before, turn) {
            lcc_pipeline::settings_turn::follow_kept(b, &mut settings, t);
        }
        // a clip takes only the global grading controls and its framing (turns, crop, Optics, Transform): presets,
        // paste and sync drop the rest
        let settings = Arc::new(if self.is_clip(id) { lcc_pipeline::grade::video_develop(&settings) } else { settings });
        // An edit made at a past History step (not a move between steps) rewrites the history:
        // the later groups are kept and replayed on top (see `history_groups::rewrite`).
        if let Some(c) = p.history_cursor.filter(|c| c.saturating_add(1) < p.history.len())
            && !label.starts_with("History:")
            && let Some(op) = self.history_rewrite_op(id, c, &settings, label)
        {
            return Some(op);
        }
        // (a step keeps no analyses: [`DevelopSettings::lean`])
        let step = lcc_catalog::HistoryStep { label: label.into(), settings: DevelopSettings::lean(&settings), batch: None };
        let first = p.history.is_empty();
        let mut ops = vec![Op::SetDevelop { id, settings, label: label.into(), edited: Some((self.clock)()) }];
        // a photo's first edit also lists where it started, as Lightroom's "Import" step: there to go back to
        if let Some(start) = before.filter(|_| first) {
            ops.push(Op::PushHistory {
                id,
                step: lcc_catalog::HistoryStep { label: "Import".into(), settings: DevelopSettings::lean(&start), batch: None },
            });
        }
        ops.push(Op::PushHistory { id, step });
        Some(Op::Batch { ops })
    }

    /// The op that records `settings` (labelled `label`) as an edit made at History step `at` of
    /// photo `id`: the settings land there and the later groups are replayed on top (one undo
    /// step). The cursor stays on the new step unless it is the latest.
    pub fn history_rewrite_op(&self, id: PhotoId, at: usize, settings: &Arc<DevelopSettings>, label: &str) -> Option<Op> {
        let p = self.catalog.photo(id)?;
        let mut new = (**settings).clone();
        new.skin_analysis = None;
        new.retouch_analysis = None;
        let r = history_groups::rewrite(&p.history, at, new, label)?;
        let (mut history, mut at) = (r.history, r.at);
        let over = history.len().saturating_sub(lcc_catalog::HISTORY_LIMIT);
        history.drain(..over);
        at = at.saturating_sub(over);
        let cursor = (at.saturating_add(1) < history.len()).then_some(at);
        let set = Op::SetDevelop { id, settings: settings.clone(), label: label.into(), edited: Some((self.clock)()) };
        Some(Op::Batch { ops: vec![set, Op::SetHistory { id, history }, Op::SetHistoryCursor { id, cursor }] })
    }

    /// Put the old masks of `d` (on the corrected frame, `Mask::on_photo` false) on photo `id`
    /// before the warp, from the frame of `drawn` (the settings they were drawn under): they render
    /// where they did, and from then on stay on their content when lens corrections, Upright or
    /// Transform change. `Err` when there are old masks and no frame to attach them through
    /// ([`FrameRefusal::UprightPending`]: an automatic Upright not analysed yet): they stay on the corrected frame, and a
    /// caller about to store photo coordinates on one of them must refuse instead.
    pub fn attach_masks(&self, id: PhotoId, drawn: &DevelopSettings, d: &mut DevelopSettings) -> std::result::Result<(), FrameRefusal> {
        if d.masks.iter().all(|m| m.on_photo) {
            return Ok(());
        }
        let frame = self.attach_frame(id, drawn)?;
        for m in &mut d.masks {
            lcc_pipeline::mask_space::attach(m, &frame);
        }
        Ok(())
    }

    /// Whether photo `id` is a video clip.
    pub(crate) fn is_clip(&self, id: PhotoId) -> bool {
        crate::video::adapter::is_video(self, id)
    }

    /// [`Session::mask_frame`] to attach old masks through (`Err`: they stay on the corrected frame for now). Not
    /// while `d` names an automatic Upright mode whose analysis is not stored yet ([`lcc_pipeline::upright::pending`]):
    /// the render solves it per photo, a frame built here carries no Upright, and a mask attached through it would
    /// then be rendered through the whole correction (moving by all of it). The mask is attached by the first edit
    /// made once the analysis is stored.
    fn attach_frame(&self, id: PhotoId, d: &DevelopSettings) -> std::result::Result<lcc_pipeline::geometry::Frame, FrameRefusal> {
        if lcc_pipeline::upright::pending(&d.effective()) {
            return Err(FrameRefusal::UprightPending);
        }
        self.mask_frame(id, d).ok_or(FrameRefusal::NoPhoto)
    }

    /// The frame of the render of photo `id` under `d`, for converting a position found on that render (dust, blemishes)
    /// to or from the photo: [`Session::mask_frame`], but only where it is the render's own frame. It is not while an
    /// automatic Upright has no stored analysis ([`FrameRefusal::UprightPending`]: the render solves it per photo and
    /// this frame has none, so every position read off the render would be displaced by the whole correction), nor for
    /// a photo the catalog holds no size for.
    pub(crate) fn analysis_frame(&self, id: PhotoId, d: &DevelopSettings) -> std::result::Result<lcc_pipeline::geometry::Frame, FrameRefusal> {
        if self.catalog.photo(id).is_some_and(|p| p.width == 0 || p.height == 0) {
            return Err(FrameRefusal::NoSize);
        }
        self.attach_frame(id, d)
    }

    /// The uncropped frame of photo `id` under settings `d`, with its lens: where mask
    /// coordinates go through its warp ([`lcc_pipeline::geometry::Frame::for_mask`]). Carries no Upright an analysis has
    /// not stored: use [`Session::analysis_frame`] where positions of a render are converted.
    pub(crate) fn mask_frame(&self, id: PhotoId, d: &DevelopSettings) -> Option<lcc_pipeline::geometry::Frame> {
        let p = self.catalog.photo(id)?;
        Some(lcc_pipeline::geometry::Frame::with_lens(
            p.width.max(1) as usize,
            p.height.max(1) as usize,
            &d.effective(),
            false,
            crate::media::render_lens(p),
        ))
    }

    /// The adjustments of the selected mask on the active photo. None with no mask selected, or a selection that names no
    /// mask any more (after an undo): the masking sliders and `mask.adjust` then mean [`mask_next`](Self::mask_next).
    pub fn selected_mask_adjust(&self) -> Option<lcc_develop::LocalAdjustments> {
        let mask = self.active_mask?;
        self.develop_of(self.active()?)?.masks.iter().find(|m| m.id == mask).map(|m| m.adjust)
    }

    pub fn begin_interaction(&mut self, label: &str) -> Result<()> {
        self.begin_interaction_with(label, &[])
    }

    /// Begin an interaction that also edits `others` live (`develop.adjust` nudges each from its
    /// own value as the active photo moves; the end commits all of them as one undo step).
    pub fn begin_interaction_with(&mut self, label: &str, others: &[PhotoId]) -> Result<()> {
        if self.interaction.is_some() {
            self.end_interaction()?;
        }
        let id = self.active().ok_or_else(|| EngineError::Other("no active photo".into()))?;
        // old masks go onto the photo before a drag moves the frame under them (they then stay on
        // their content while it does, not only once it ends)
        if let Some(d) = self.develop_of(id).filter(|d| d.masks.iter().any(|m| !m.on_photo)) {
            let mut on = (*d).clone();
            // (no frame to attach through while an automatic Upright is pending: the masks stay as they are, and the drag
            // moves them with the corrected frame as it always did)
            if self.attach_masks(id, &d, &mut on).is_ok() {
                self.apply_silent(Op::SetDevelop { id, settings: Arc::new(on), label: label.into(), edited: None })?;
            }
        }
        let original = self.develop_of(id).unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        let others: Vec<_> = others.iter().filter(|x| **x != id && seen.insert(**x)).filter_map(|x| self.develop_of(*x).map(|d| (*x, d))).collect();
        // Auto Sync's live follow, unless the interaction already names the photos it edits along
        let along = if others.is_empty() && self.auto_sync_applies(id, label) {
            self.selection.ids.iter().filter(|x| **x != id).filter_map(|x| self.develop_of(*x).map(|d| (*x, d))).collect()
        } else {
            Vec::new()
        };
        let serial = INTERACTION_SERIAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.interaction = Some(Interaction { serial, label: label.into(), photo: id, original, crop_edited: false, others, along });
        Ok(())
    }

    /// Commit the interaction as one undo step (no-op if nothing changed).
    pub fn end_interaction(&mut self) -> Result<()> {
        let Some(i) = self.interaction.take() else { return Ok(()) };
        if !i.others.is_empty() {
            return self.end_multi_interaction(i);
        }
        // the photos that followed live go back; the commit below syncs them as one step with the active one
        for (x, d) in &i.along {
            self.apply_silent(Op::SetDevelop { id: *x, settings: d.clone(), label: i.label.clone(), edited: None })?;
        }
        let Some(cur) = self.develop_of(i.photo) else { return Ok(()) };
        if *cur == *i.original {
            return Ok(());
        }
        // Restore the original silently, then commit the final value as one step. A crop nobody
        // edited goes back to the original's: Constrain Crop fits it again for the final warp, and
        // Auto Sync carries the edit, not the active photo's fitted crop (review of #1990).
        self.apply_silent(Op::SetDevelop { id: i.photo, settings: i.original.clone(), label: i.label.clone(), edited: None })?;
        let mut last = (*cur).clone();
        if !i.crop_edited {
            last.crop.geometry = i.original.crop.geometry;
        }
        self.set_develop(i.photo, last, &i.label)
    }

    /// The end of a multi-photo interaction: every photo it changed, in one undo step (Auto Sync
    /// doesn't run on top: the other photos were edited along already).
    fn end_multi_interaction(&mut self, i: Interaction) -> Result<()> {
        let mut all = vec![(i.photo, i.original.clone())];
        all.extend(i.others.iter().cloned());
        let mut ops = Vec::new();
        for (id, original) in all {
            let Some(cur) = self.develop_of(id) else { continue };
            if *cur == *original {
                continue;
            }
            self.apply_silent(Op::SetDevelop { id, settings: original.clone(), label: i.label.clone(), edited: None })?;
            let mut settings = (*cur).clone();
            // as in a one-photo interaction: a crop nobody edited goes back to the original's
            if !i.crop_edited {
                settings.crop.geometry = original.crop.geometry;
            }
            if let Some(op) = self.develop_op(id, settings, &i.label) {
                ops.push(op);
            }
        }
        match ops.len() {
            0 => Ok(()),
            1 => self.commit(&i.label, ops.remove(0)),
            _ => self.commit(&i.label, Op::Batch { ops }),
        }
    }

    /// The photos a running interaction edits along with the active one.
    pub fn interaction_others(&self) -> Vec<PhotoId> {
        self.interaction.as_ref().map(|i| i.others.iter().map(|(id, _)| *id).collect()).unwrap_or_default()
    }

    /// Set a photo's settings without an undo step while an interaction edits it along.
    pub fn set_develop_silent(&mut self, id: PhotoId, settings: DevelopSettings, label: &str) -> Result<()> {
        let now = (self.clock)();
        self.apply_silent(Op::SetDevelop { id, settings: Arc::new(settings), label: label.into(), edited: Some(now) })
    }

    pub fn cancel_interaction(&mut self) -> Result<()> {
        if let Some(i) = self.interaction.take() {
            for (id, original) in i.others.into_iter().chain(i.along) {
                self.apply_silent(Op::SetDevelop { id, settings: original, label: i.label.clone(), edited: None })?;
            }
            self.apply_silent(Op::SetDevelop { id: i.photo, settings: i.original, label: i.label, edited: None })?;
        }
        Ok(())
    }

    /// Shows just `photos` in the grid (none for an empty list), as Find Similar does: a filter put
    /// aside by Enable Filters is forgotten, as for any filter set while it is off.
    pub fn show_only(&mut self, photos: Vec<lcc_catalog::PhotoId>) {
        self.shelved_filter = None;
        self.filter.only_none = photos.is_empty();
        self.filter.only = photos;
    }

    /// The flag filter shows picks and unflagged photos but no rejects (View > Hide Rejected
    /// Photos, `library.hideRejected`).
    pub fn rejects_hidden(&self) -> bool {
        use lcc_catalog::Flag;
        self.filter.flags_shown().as_deref() == Some(&[Flag::Pick, Flag::None])
    }

    /// Library > Enable Filters is off: a filter is put aside (`library.toggleFilters`).
    pub fn filters_off(&self) -> bool {
        self.shelved_filter.is_some()
    }

    /// Makes the view show only albums the library holds: one that is gone is no longer the
    /// source (All Photos is) or the filter's album. THE place this is checked: commands, undo
    /// and redo, opening a library and every look at the grid run it, so whatever removed an
    /// album (a command, an undo, a background task) or named one (a saved filter, a saved view)
    /// need not know. Two lookups: it runs every time.
    ///
    /// An album that comes back (its deletion undone) is not shown again by itself, as after
    /// `album.delete` and undo before: the grid stays where the person was put.
    ///
    /// What is only looked up when it is used is left as it is: the target album (a missing one
    /// means the Quick Collection).
    pub fn reconcile_view(&mut self) {
        self.reconcile_union();
        let cat = &self.catalog;
        let gone = |a: &lcc_catalog::AlbumId| cat.album(*a).is_none();
        if matches!(&self.source, LibrarySource::Album(a) if gone(a)) {
            self.source = LibrarySource::All;
        }
        if self.filter.album.as_ref().is_some_and(gone) {
            self.filter.album = None;
        }
    }

    /// Photos shown in the grid/filmstrip for the current source, filter and sort.
    pub fn visible(&mut self) -> &[PhotoId] {
        self.reconcile_view();
        let mut key = (
            self.catalog.revision,
            format!(
                "{:?}|{:?}|{:?}|{:?}|{:?}|{}|{}|{:?}",
                self.source,
                self.filter,
                self.sort,
                self.browse,
                self.library_folder,
                self.folder_subfolders,
                self.memories_day,
                self.union()
            ),
        );
        // What a held view is told apart by: what is shown and how, and for a smart album its rules (rules that were
        // changed ask something else). Not the checks of Missing Photos below: they fill the view in, they are
        // no other view.
        let asks = self.view_asks();
        let rules = if asks {
            let albums: Vec<lcc_catalog::AlbumId> = match self.union() {
                Some(members) => members.iter().filter_map(|m| if let LibrarySource::Album(a) = m.source { Some(a) } else { None }).collect(),
                None => match self.source {
                    LibrarySource::Album(a) => vec![a],
                    _ => Vec::new(),
                },
            };
            albums.iter().map(|a| self.catalog.album(*a).map(|al| format!("{:?}", al.smart)).unwrap_or_default()).collect::<Vec<_>>().join("|")
        } else {
            String::new()
        };
        let view = format!("{}|{rules}", key.1);
        if self.source == LibrarySource::Missing && self.media.availability.is_background() {
            // the view fills in as the background checks find files gone (a file found there at
            // its first check changes nothing it shows)
            key.1.push_str(&format!("|{}", self.media.availability.gone_generation()));
        }
        let key_changed = self.visible_key.as_ref() != Some(&key);
        // A time-dependent cache needs one clock read to test its minute stamp. A new view also
        // needs one value for the query, even when its previous cached view did not use the clock.
        let current_now = (key_changed || self.visible_clock_minute.is_some()).then(|| (self.clock)());
        let current_minute = current_now.as_deref().map(clock_minute);
        let clock_changed = self.visible_clock_minute.as_deref().is_some_and(|cached| current_minute != Some(cached));
        if key_changed || clock_changed {
            // Use this same value to evaluate relative rules and stamp the result.
            let now = current_now.unwrap_or_else(|| (self.clock)());
            lcc_catalog::rules::set_now(Some(now.clone()));
            let f = self.shown_filter(&self.filter);
            let union = self.union().is_some();
            // A held view keeps the photos it shows that stopped matching what is asked of them (a smart album's
            // rules, a flag, the filter bar), as long as they are still where the view looks: in the library for
            // a view that is only a question, else in the album or folder shown. Taking a photo out of an album
            // or the library takes it out of the view at once, held or not.
            // (only a view that asks something can lose a photo to an edit: the others are queried as ever, at no
            // cost for the hold)
            let holds = self.hold_view && (asks || self.filter != Filter::default());
            let within = holds.then(|| {
                if asks {
                    self.view_filter(LibrarySource::All, &Filter::default())
                } else if union {
                    self.shown_filter(&Filter::default())
                } else if self.source == LibrarySource::RecentlyAdded {
                    // (how far back it reaches was worked out for `f`: not a second pass over the library)
                    Filter { imported_from: f.imported_from.clone(), ..Default::default() }
                } else {
                    self.view_filter(self.source, &Filter::default())
                }
            });
            // Views whose order or photos are not the query's alone are worked out whole each time: an album or
            // a folder in its own order, a semantic search (ordered by similarity rank), Recently Added (how far
            // back it reaches moves with every import), Missing Photos.
            let own_order = self.sort.key == lcc_catalog::SortKey::Custom
                && self.filter == Filter::default()
                && !union
                && match &self.source {
                    LibrarySource::Album(a) => self.catalog.album(*a).is_some_and(|al| !al.is_smart()),
                    LibrarySource::LibraryFolder => self.custom_order_source().is_some(),
                    _ => false,
                };
            let whole = own_order
                || self.filter.semantic.is_some()
                || matches!(self.source, LibrarySource::RecentlyAdded | LibrarySource::Missing)
                || self.union().is_some_and(|members| members.iter().any(|m| m.source == LibrarySource::RecentlyAdded));
            // A view that asks about "the last N days" (itself, or through a smart album it looks into) changes
            // with the clock as well as with edits: a photo nobody touched can stop matching. It is asked whole.
            let clocked = (!union && self.source == LibrarySource::Memories) || filter_depends_on_clock(&f, &self.catalog);
            let base = self.base.take().filter(|(of, _, _)| *of == view);
            // A small edit to the same view: the photos it touched are taken out, asked about again, and put back
            // at their place in the order. The others neither stopped matching nor moved.
            #[cfg(test)]
            let clocked = clocked || self.never_follow;
            let followed = base.as_ref().filter(|_| !whole && !clocked).and_then(|(_, revision, ids)| {
                let touched = self.catalog.touched_since(*revision).filter(|touched| touched.len() <= MAX_FOLLOWED)?;
                Some(self.catalog.follow(ids, &touched, &f, &self.sort, within.as_ref()))
            });
            match followed {
                Some(_) => self.view_followed += 1,
                None => self.view_worked_out += 1,
            }
            // (a view worked out from every photo, asked only the source's own question, lists exactly the photos of
            // the source: that is the source's total, with no second pass over the library)
            let mut exact = self.filter == Filter::default() && self.source != LibrarySource::Missing;
            #[cfg(test)]
            {
                exact &= !self.never_follow;
            }
            let mut visible = match (followed, &base, &within) {
                (Some(ids), _, _) => {
                    exact = false;
                    ids
                }
                (None, Some((_, _, held)), Some(within)) => {
                    exact = false;
                    let keep: std::collections::HashSet<PhotoId> = held.iter().copied().collect();
                    self.catalog.query_keeping(&f, &self.sort, &keep, within)
                }
                _ => self.catalog.query(&f, &self.sort),
            };
            if exact {
                let tally = lcc_catalog::tally::FilterTally::from_matching(self.catalog.revision, &visible);
                self.total = Some(SourceTotal { key: self.total_key(), tally, minute: clocked.then(|| clock_minute(&now).to_owned()) });
                self.total_from_view += 1;
            }
            // what the view shows now is what the next edit is followed from, and what it holds until it is
            // refreshed (taken before stacks are arranged, so a photo folded into a stack is held with it)
            self.base = (!whole || holds).then(|| (view, self.catalog.revision, visible.clone()));
            if !union && visible.is_empty() && self.source == LibrarySource::LibraryFolder && !self.folder_holds_photos() {
                // the shown folder lost its last photo (deleted, moved, removed): everything, not
                // an empty grid under the name of a folder that is gone from the sidebar
                self.source = LibrarySource::All;
                self.library_folder = None;
                return self.visible();
            }
            // a collection shown by capture time is in capture time like every view: filled card by card, it no longer
            // shows one camera after the other; its own order is Custom Order (the catalog query gives it)
            if !union && self.source == LibrarySource::RecentlyAdded {
                // newest import first, whatever the sort direction (the grid groups by import day); inside one
                // import, the sort chosen (a two-camera import by capture time interleaves the bodies)
                // (forward in either direction: the direction flips only which import comes first)
                let (cat, sort) = (&self.catalog, lcc_catalog::Sort { ascending: true, ..self.sort });
                visible.sort_by(|a, b| match (cat.photo(*a), cat.photo(*b)) {
                    (Some(x), Some(y)) => y.imported.cmp(&x.imported).then_with(|| sort.order(x, y)),
                    _ => a.cmp(b),
                });
            }
            if self.source == LibrarySource::Memories {
                // the most recent year first, whatever the sort chosen (the grid groups by year; its
                // headers are the grid's own too, so the sort itself is left as it was for other views)
                let (cat, sort) = (&self.catalog, lcc_catalog::Sort { ascending: true, ..self.sort });
                visible.sort_by(|a, b| match (cat.photo(*a), cat.photo(*b)) {
                    (Some(x), Some(y)) => y.captured.cmp(&x.captured).then_with(|| sort.order(x, y)),
                    _ => a.cmp(b),
                });
            }
            if self.source == LibrarySource::Missing {
                // only the photos the query kept (library photos, not Local browse records) are checked
                visible.retain(|id| cmd::missing::is_missing(self, *id));
            }
            if self.filter.semantic.is_some() && !self.filter.only.is_empty() && (union || self.source != LibrarySource::RecentlyAdded) {
                // Under the default sort (CaptureDate) a semantic search shows the closest matches first
                // (their order in `self.filter.only`); under Rating it breaks rating ties by similarity.
                let rank: std::collections::HashMap<PhotoId, usize> = self.filter.only.iter().copied().enumerate().map(|(i, id)| (id, i)).collect();
                match self.sort.key {
                    lcc_catalog::SortKey::CaptureDate => {
                        visible.sort_by_key(|id| rank.get(id).copied().unwrap_or(usize::MAX));
                    }
                    lcc_catalog::SortKey::Rating => {
                        let cat = &self.catalog;
                        let asc = self.sort.ascending;
                        visible.sort_by(|a, b| {
                            let ra = cat.photo(*a).map_or(0, |p| p.rating);
                            let rb = cat.photo(*b).map_or(0, |p| p.rating);
                            let ord = if asc { ra.cmp(&rb) } else { rb.cmp(&ra) };
                            ord.then_with(|| rank.get(a).copied().unwrap_or(usize::MAX).cmp(&rank.get(b).copied().unwrap_or(usize::MAX)))
                        });
                    }
                    _ => {}
                }
            }
            if self.source != LibrarySource::RecentlyDeleted {
                visible = self.catalog.arrange_stacks(&visible);
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let LibrarySource::Album(a) = self.source
                && !union
                && let Some(sections) = cmd::publish::sections(self, a)
            {
                // a published collection: new, then modified, then published photos (stable,
                // so each section keeps the sort); the grid shows each under a header
                visible.sort_by_key(|id| sections.get(id).copied().unwrap_or(u8::MAX));
                // photos removed from the collection (or deleted) since they were published are
                // no longer members; they're listed last, under Deleted Photos to Remove
                let shown: std::collections::HashSet<PhotoId> = visible.iter().copied().collect();
                let mut gone: Vec<PhotoId> = sections
                    .iter()
                    .filter(|(id, r)| **r == 3 && !shown.contains(id) && self.catalog.photo(**id).is_some())
                    .map(|(id, _)| *id)
                    .collect();
                gone.sort();
                visible.extend(gone);
            }
            if self.all_selected.as_deref() == Some(key.1.as_str()) && self.selection.ids[..] == self.visible[..] && visible[..] != self.visible[..] {
                // still "every photo of this view": the photos that came in are selected too
                self.selection.ids = visible.clone();
                if self.selection.active.is_none_or(|a| !visible.contains(&a)) {
                    self.selection.active = visible.first().copied();
                }
            }
            self.visible = visible.into();
            self.visible_gen = VISIBLE_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.visible_key = Some(key);
            self.visible_clock_minute = clocked.then(|| clock_minute(&now).to_owned());
        }
        &self.visible
    }

    /// The Previous Export source's photos as a filter (nothing exported yet: an id no photo has).
    fn previous_export_filter(&self) -> Vec<PhotoId> {
        if self.previous_export.is_empty() { vec![PhotoId(u64::MAX)] } else { self.previous_export.clone() }
    }

    /// Remember `ids` as the last export (the Previous Export source); saved with the view.
    pub fn record_export(&mut self, ids: &[PhotoId]) {
        self.previous_export = ids.iter().copied().filter(|id| self.catalog.photo(*id).is_some()).collect();
        // (a held or followed view of Previous Export starts over: its photos are not the catalog's to follow)
        self.base = None;
        self.visible_key = None;
        self.total = None;
        self.save_view();
    }

    /// `source` as a filter over `base` (the filter bar's, or none), with the folder it shows.
    /// The view's photos counted by culling mark (picks, rejects, stars, colour labels): its source and
    /// filters without the stars / flags / labels filter itself (`library.tally`, the filter bar's counts).
    pub fn tally(&self) -> lcc_catalog::Tally {
        self.catalog.tally(&self.shown_filter(&self.filter.without_quick()))
    }

    /// What the People view counts faces among (issue #1131): the view's source (a folder, a collection,
    /// Missing Photos…) and the filter bar, without its own person picks. Missing Photos, which a filter
    /// can't say, becomes the list of photos found missing.
    pub fn people_filter(&self) -> Filter {
        let base = Filter { person: None, people: Vec::new(), ..self.filter.clone() };
        let mut f = self.shown_filter(&base);
        if self.source == LibrarySource::Missing && self.union().is_none() {
            let mut ids = self.catalog.query(&f, &lcc_catalog::Sort::default());
            ids.retain(|id| cmd::missing::is_missing(self, *id));
            f.only_none = ids.is_empty();
            f.only = ids;
        }
        f
    }

    pub(crate) fn view_filter(&self, source: LibrarySource, base: &Filter) -> Filter {
        let mut f = source.to_filter(base, &self.catalog);
        if source == LibrarySource::Memories {
            self.apply_memories(&mut f);
        }
        if source == LibrarySource::Folder {
            // no folder chosen: nothing (an empty path matches nothing)
            let b = self.browse.clone().unwrap_or_default();
            f.folder = Some(b.path);
            f.subfolders = b.subfolders;
            // the Browse tab's quick filter on "Show Not Imported": only the files an import
            // would take
            if b.not_imported {
                f.in_library = Some(false);
            }
        }
        if source == LibrarySource::LibraryFolder {
            // no folder chosen: nothing (`.` names no folder)
            f.library_folder = Some(self.library_folder.clone().unwrap_or_else(|| ".".into()));
            f.library_folder_only = !self.folder_subfolders;
        }
        if source == LibrarySource::PreviousExport {
            let exported = self.previous_export_filter();
            if f.only_none {
                f.only.clear();
            } else if !f.only.is_empty() {
                let keep: std::collections::HashSet<PhotoId> = exported.into_iter().collect();
                f.only.retain(|id| keep.contains(id));
                if f.only.is_empty() {
                    f.only_none = true;
                }
            } else {
                f.only = exported;
                f.only_none = false;
            }
        }
        f
    }

    /// What the view shows over `base` (the filter bar's, or none): the source's filter, or for several sources shown
    /// together a photo in any one of them ([`Session::union`]).
    pub(crate) fn shown_filter(&self, base: &Filter) -> Filter {
        let Some(members) = self.union() else { return self.view_filter(self.source, base) };
        let mut f = base.clone();
        f.any_of = members.iter().map(|m| self.union_term(m)).collect();
        f
    }

    /// One source of a union as a term of [`Filter::any_of`], resolved as when it is shown alone.
    fn union_term(&self, m: &UnionMember) -> lcc_catalog::SourceTerm {
        let alone = m.source.to_filter(&Filter::default(), &self.catalog);
        let mut t = lcc_catalog::SourceTerm { album: alone.album, imported_from: alone.imported_from, flag: alone.flag, ..Default::default() };
        match m.source {
            LibrarySource::LibraryFolder => {
                // no folder: nothing (`.` names no folder), as for one folder shown
                t.library_folder = Some(m.folder.clone().unwrap_or_else(|| ".".into()));
                t.library_folder_only = !m.subfolders;
            }
            LibrarySource::PreviousExport => t.only = self.previous_export_filter(),
            _ => {}
        }
        t
    }

    /// The sources shown together, the one [`Session::source`] names first; `None` when one source is shown. A union
    /// left behind by something that showed another source since (`source` no longer its first) is no union.
    pub fn union(&self) -> Option<&[UnionMember]> {
        let first = self.source_union.first()?;
        let primary = first.source == self.source
            && (self.source != LibrarySource::LibraryFolder
                || first.folder.as_deref().map(lcc_catalog::query::folder_key) == self.library_folder.as_deref().map(lcc_catalog::query::folder_key));
        (primary && self.source_union.len() > 1).then_some(self.source_union.as_slice())
    }

    /// Show `members` together: two or more make a union, one is shown as itself. The first is the primary
    /// ([`Session::source`]). Members gone by now drop out the next time the view is worked out. Hosts use it to
    /// bring back a view they left (the Import tab); `library.source {sources}` is the command.
    pub fn set_union(&mut self, members: Vec<UnionMember>) {
        let members = UnionMember::checked(members);
        if let Some(first) = members.first() {
            self.source = first.source;
            if first.source == LibrarySource::LibraryFolder {
                self.library_folder = first.folder.clone();
                self.folder_subfolders = first.subfolders;
            }
        }
        self.source_union = if members.len() > 1 { members } else { Vec::new() };
        self.union_checked = None;
        self.refresh_view();
        self.total = None;
    }

    /// Whether union member `m` still names something to show: a collection that exists, a folder the library still
    /// holds photos from (or lists while it is empty).
    fn member_exists(&self, m: &UnionMember) -> bool {
        match m.source {
            LibrarySource::Album(a) => self.catalog.album(a).is_some(),
            LibrarySource::LibraryFolder => m.folder.as_deref().is_some_and(|folder| {
                let f = Filter { library_folder: Some(folder.to_string()), ..Default::default() };
                self.catalog.folder_kept_within(folder) || self.catalog.any_match(&f)
            }),
            _ => true,
        }
    }

    /// A union whose members are gone (a deleted collection, a folder no photo is left in) goes on without them; the
    /// primary moves to the next one left. With one left it is shown alone; with none, the view goes to All Photos,
    /// as for one source that is gone.
    pub(crate) fn reconcile_union(&mut self) {
        if self.union().is_none() {
            if !self.source_union.is_empty() {
                self.source_union.clear();
            }
            return;
        }
        // (the folder check asks the catalog: only once something in it changed)
        if self.union_checked == Some(self.catalog.revision) {
            return;
        }
        self.union_checked = Some(self.catalog.revision);
        let members = std::mem::take(&mut self.source_union);
        let before = members.len();
        let kept: Vec<UnionMember> = members.into_iter().filter(|m| self.member_exists(m)).collect();
        if kept.len() == before {
            self.source_union = kept;
            return;
        }
        if kept.is_empty() {
            self.source = LibrarySource::All;
            self.library_folder = None;
            self.refresh_view();
            self.total = None;
            return;
        }
        self.set_union(kept);
    }

    /// The album or folder the library shows whose photos can be put in Custom Order
    /// ([`CustomOrderSource`]), if any: what `library.sort {key: custom}` sorts by here and what
    /// a drag in the grid rearranges. A folder shown with the photos of the folders inside it has
    /// no one order (unless nothing is below it: the view is its own photos then), and neither
    /// does a folder only browsed in Local.
    pub fn custom_order_source(&self) -> Option<CustomOrderSource> {
        // several sources shown together have no one order
        if self.union().is_some() {
            return None;
        }
        match &self.source {
            LibrarySource::Album(a) if self.catalog.has_custom_order(*a) => Some(CustomOrderSource::Album(*a)),
            LibrarySource::LibraryFolder => self
                .library_folder
                .as_deref()
                .filter(|p| self.catalog.folder_view_has_custom_order(p, self.folder_subfolders))
                .map(|p| CustomOrderSource::Folder(p.to_string())),
            _ => None,
        }
    }

    /// Whether `t` has a Custom Order of its own: one set by hand (or brought in with it from
    /// another catalog), not only the order its photos were added in.
    pub fn has_own_custom_order(&self, t: &CustomOrderSource) -> bool {
        match t {
            CustomOrderSource::Album(a) => self.catalog.album(*a).is_some_and(|al| !al.photo_order.is_empty()),
            CustomOrderSource::Folder(path) => self.catalog.folder_record(path).is_some_and(|r| !r.photo_order.is_empty()),
        }
    }

    /// After the view moved to another source: a collection or folder put in order by hand opens in
    /// that order, as it was left (issue #2106: the sort is the session's, so a hand-ordered
    /// collection opened under another sort looked as if its order was lost). The sort it replaced
    /// comes back when the view moves on to a source without an order of its own, unless the user
    /// chose a sort in between.
    pub(crate) fn follow_custom_order(&mut self) {
        let own = self.custom_order_source().is_some_and(|t| self.has_own_custom_order(&t));
        if own {
            if self.sort.key != lcc_catalog::SortKey::Custom {
                self.sort_before_custom = Some(self.sort);
                self.sort = Sort { key: lcc_catalog::SortKey::Custom, ascending: true, ..self.sort };
            }
        } else if let Some(before) = self.sort_before_custom.take()
            && self.sort.key == lcc_catalog::SortKey::Custom
        {
            self.sort = before;
        }
    }

    /// Let go of what a held view kept: the view shows what matches now ([`Session::hold_view`]).
    pub fn refresh_view(&mut self) {
        self.base = None;
        self.visible_key = None;
    }

    /// [`Session::visible`] worked out from every photo, whatever was followed before: what following an edit
    /// has to equal.
    /// Nothing the session keeps is changed by asking: the next edit is followed from where the last one left the
    /// view, so a list followed many times over is compared, not only one followed once.
    #[cfg(test)]
    pub(crate) fn visible_in_full(&mut self) -> Vec<PhotoId> {
        let kept = (
            self.base.clone(),
            self.visible_key.clone(),
            self.visible_clock_minute.clone(),
            self.visible.clone(),
            self.visible_gen,
            self.view_followed,
            self.view_worked_out,
        );
        self.never_follow = true;
        self.visible_key = None;
        let whole = self.visible().to_vec();
        self.never_follow = false;
        (self.base, self.visible_key, self.visible_clock_minute, self.visible, self.visible_gen, self.view_followed, self.view_worked_out) = kept;
        whole
    }

    /// Whether the library still holds a photo imported from the folder a `LibraryFolder` source
    /// shows, or still lists it while it is empty (a folder made in the app, issue #2000).
    fn folder_holds_photos(&self) -> bool {
        let Some(folder) = self.library_folder.as_deref() else { return false };
        let f = Filter { library_folder: Some(folder.to_string()), ..Default::default() };
        self.catalog.folder_kept_within(folder) || !self.catalog.query(&f, &Sort::default()).is_empty()
    }

    /// Whether the view asks something of the photos it lists (Picks, a smart album's rules), so that a held view may
    /// show photos that stopped matching.
    fn view_asks(&self) -> bool {
        if let Some(members) = self.union() {
            return members.iter().any(|m| {
                m.source == LibrarySource::Picks
                    || matches!(m.source, LibrarySource::Album(a) if self.catalog.album(a).is_some_and(|al| al.is_smart()))
            });
        }
        matches!(self.source, LibrarySource::Picks)
            || matches!(self.source, LibrarySource::Album(a) if self.catalog.album(a).is_some_and(|al| al.is_smart()))
    }

    /// What tells one source's total from another's (the catalog's revision and the source's rules aside).
    fn total_key(&self) -> String {
        // the day tells one Memories view from another (the year it cuts off at moves with the clock)
        format!("{:?}|{:?}|{:?}|{}|{}|{:?}", self.source, self.browse, self.library_folder, self.folder_subfolders, self.memories_day, self.union())
    }

    /// Photos in the current source (folder, album, …) before the filter bar and search narrow
    /// them; `None` where that is not a separate number (Missing Photos).
    ///
    /// Kept from one edit to the next: a small edit asks only the photos it touched, and a view just built for the
    /// source with nothing narrowing it gives its own pass as the answer. Every photo is counted when an edit is
    /// larger or more than photos, the clock moved under rules that read it, Recently Added is shown (its cut-off
    /// moves with the newest photo), or the source changed.
    pub fn source_total(&mut self) -> Option<usize> {
        self.reconcile_view();
        if self.source == LibrarySource::Missing && self.union().is_none() {
            return None;
        }
        if self.filter == Filter::default() && !(self.hold_view && self.view_asks()) {
            // nothing narrows the source: what the view lists is all of it, and is counted already (not a view
            // that holds photos that stopped matching: those are not of the source any more)
            let _ = self.visible();
            if let Some((_, revision, ids)) = &self.base
                && *revision == self.catalog.revision
            {
                return Some(ids.len());
            }
        }
        let key = self.total_key();
        let cached_minute = self.total.as_ref().filter(|total| total.key == key).and_then(|total| total.minute.as_deref());
        let current_now = cached_minute.map(|_| (self.clock)());
        let clock_changed = cached_minute.is_some_and(|cached| current_now.as_deref().map(clock_minute) != Some(cached));
        if !clock_changed && let Some(total) = self.total.as_ref().filter(|total| total.key == key) {
            if total.tally.revision() == self.catalog.revision {
                return Some(total.tally.len());
            }
            // (a rule that reads the clock, or Recently Added's reach, can change what a photo nobody touched matches)
            let recent = self.source == LibrarySource::RecentlyAdded
                || self.union().is_some_and(|members| members.iter().any(|m| m.source == LibrarySource::RecentlyAdded));
            if total.minute.is_none() && !recent {
                let f = self.shown_filter(&Filter::default());
                if let Some(total) = self.total.as_mut()
                    && total.tally.update(&self.catalog, &f)
                {
                    self.total_followed += 1;
                    return Some(total.tally.len());
                }
            }
        }
        // The source count can be requested before `visible`; bind it to the session's clock itself.
        let now = current_now.unwrap_or_else(|| (self.clock)());
        lcc_catalog::rules::set_now(Some(now.clone()));
        let f = self.shown_filter(&Filter::default());
        let tally = lcc_catalog::tally::FilterTally::of(&self.catalog, &f);
        let minute = ((self.source == LibrarySource::Memories && self.union().is_none()) || filter_depends_on_clock(&f, &self.catalog))
            .then(|| clock_minute(&now).to_owned());
        self.total_counted += 1;
        let n = tally.len();
        self.total = Some(SourceTotal { key, tally, minute });
        Some(n)
    }

    pub fn visible_cloned(&mut self) -> Vec<PhotoId> {
        self.visible().to_vec()
    }

    /// One page of the visible photos: how many there are in all, and up to `limit` of them from
    /// `offset` on (past the end: none). What a frontend that shows a window of a large view asks
    /// for, instead of copying the whole list (a million ids at the unfiltered view of a large
    /// library).
    pub fn visible_page(&mut self, offset: usize, limit: usize) -> (usize, Vec<PhotoId>) {
        let all = self.visible();
        let page = all.get(offset.min(all.len())..).unwrap_or(&[]);
        (all.len(), page.iter().take(limit).copied().collect())
    }

    /// Where `id` is in the visible photos (the page to ask for to show it).
    pub fn visible_position(&mut self, id: PhotoId) -> Option<usize> {
        self.visible().iter().position(|x| *x == id)
    }

    /// After the source changes, the active photo follows the rule every source shares: it stays
    /// when the view shows it, else the view's first photo becomes the active (and only selected)
    /// one, or nothing when the view is empty. A view never keeps an active photo it doesn't show
    /// (issue #1447: a Local folder kept a library photo active, so Detail and the info showed a
    /// photo the grid didn't).
    /// Names the shown source for [`Session::source_filters`] (a folder or collection by its id/path).
    /// The selected month/day (`MM-DD`) of the Memories source.
    pub fn memories_day(&self) -> &str {
        &self.memories_day
    }

    /// What a filter asks to be the Memories view: its day, and captures from earlier years than this one.
    pub(crate) fn apply_memories(&self, f: &mut Filter) {
        f.capture_month_day = Some(self.memories_day.clone());
        let year = (self.clock)().get(..4).and_then(|year| year.parse::<i32>().ok()).unwrap_or(i32::MIN);
        f.capture_before_year = Some(year);
    }

    pub(crate) fn source_key(&self) -> String {
        if let Some(members) = self.union() {
            let keys: Vec<String> = members
                .iter()
                .map(|m| match &m.folder {
                    Some(path) => format!("folder:{}", lcc_catalog::query::folder_key(path)),
                    None => format!("{:?}", m.source),
                })
                .collect();
            return format!("union:{}", keys.join("+"));
        }
        match self.source {
            LibrarySource::LibraryFolder => format!("folder:{}", lcc_catalog::query::folder_key(self.library_folder.as_deref().unwrap_or_default())),
            other => format!("{other:?}"),
        }
    }

    /// After the source changed from `left` (key, filter it had): with Lock Filters off, a new source
    /// starts unfiltered, or with the filter it had when last left when remembering per source.
    pub(crate) fn switch_source_filter(&mut self, left_key: String, left_filter: Filter) {
        if self.lock_filters {
            return;
        }
        let key = self.source_key();
        if key == left_key {
            return;
        }
        if self.remember_filters {
            // (bounded: one entry per source ever left, folders can be many)
            if self.source_filters.len() < 10_000 || self.source_filters.contains_key(&left_key) {
                self.source_filters.insert(left_key, left_filter);
            }
        }
        self.filter = if self.remember_filters { self.source_filters.get(&key).cloned().unwrap_or_default() } else { Filter::default() };
        // one folder / collection at a time, as `library.source` does
        self.filter.album = None;
        if self.source == LibrarySource::LibraryFolder {
            self.filter.library_folder = None;
        }
        self.shelved_filter = None;
    }

    pub fn keep_active_in_view(&mut self) {
        let active = self.selection.active;
        let vis = self.visible();
        if active.is_some_and(|a| vis.contains(&a)) {
            return;
        }
        let first = vis.first().copied();
        self.selection = first.map(Selection::single).unwrap_or_default();
    }

    /// The visible photos without copying them, with their generation: equal generations mean
    /// the very same list (same catalog revision, source, filter, sort), so a frontend can cache
    /// whatever it derives from the list under that number.
    pub fn visible_shared(&mut self) -> (u64, Arc<[PhotoId]>) {
        self.visible();
        (self.visible_gen, self.visible.clone())
    }

    /// The photos a Develop slider changes: the active photo, and with Auto Sync on every selected
    /// photo (the active one first).
    pub fn slider_targets(&self) -> Vec<PhotoId> {
        let Some(active) = self.active() else { return Vec::new() };
        if !self.auto_sync || self.selection.ids.len() < 2 || !self.selection.contains(active) {
            return vec![active];
        }
        std::iter::once(active).chain(self.selection.ids.iter().copied().filter(|x| *x != active)).collect()
    }

    /// Targets of photo commands: the explicit `ids` (photo ids) or `id` (a photo id) param, else [`Self::selected`].
    /// An `ids` or `id` that is there but isn't photo ids is an error, never the selection or part of the list
    /// (issue #1506): a mistyped target mustn't turn a command meant for one photo into one for every selected photo.
    pub fn targets(&self, p: &Value) -> Result<Vec<PhotoId>> {
        let invalid = |what: &str| EngineError::BadParams { cmd: String::new(), msg: format!("`{what}` must be photo ids (whole numbers)") };
        match p.get("ids") {
            None | Some(Value::Null) => {}
            Some(Value::Array(a)) => {
                return a
                    .iter()
                    .enumerate()
                    .map(|(i, v)| {
                        v.as_u64().map(PhotoId).ok_or_else(|| EngineError::BadParams {
                            cmd: String::new(),
                            msg: format!("`ids[{i}]` is {v}, not a photo id (whole number)"),
                        })
                    })
                    .collect();
            }
            Some(_) => return Err(invalid("ids")),
        }
        match p.get("id") {
            None | Some(Value::Null) => Ok(self.selected()),
            Some(v) => v.as_u64().map(|id| vec![PhotoId(id)]).ok_or_else(|| invalid("id")),
        }
    }

    /// The photo id in param `key`: `None` when absent or null, an error when it is there but is not
    /// a photo id (a mistyped id must never fall back to the active photo).
    pub fn photo_param(p: &Value, key: &str, cmd: &str) -> Result<Option<PhotoId>> {
        match p.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => v
                .as_u64()
                .map(|id| Some(PhotoId(id)))
                .ok_or_else(|| EngineError::BadParams { cmd: cmd.to_string(), msg: format!("`{key}` is {v}, not a photo id (whole number)") }),
        }
    }

    /// The photo in `id`, else the active photo; a malformed `id` is an error, not the active photo.
    pub fn photo_or_active(&self, p: &Value, cmd: &str) -> Result<PhotoId> {
        Self::photo_param(p, "id", cmd)?
            .or(self.active())
            .ok_or_else(|| EngineError::BadParams { cmd: cmd.to_string(), msg: "no photo (select one or give `id`)".into() })
    }

    /// The photos commands act on when a call names none: the selection, else the active photo.
    /// As far as its photos are there.
    pub fn selected(&self) -> Vec<PhotoId> {
        let there = |id: &PhotoId| self.catalog.photo(*id).is_some();
        if self.selection.ids.is_empty() {
            self.selection.active.into_iter().filter(there).collect()
        } else {
            self.selection.ids.iter().copied().filter(there).collect()
        }
    }

    /// [`Self::selected`], where a selected photo of a collapsed stack stands for all the stack's photos, each
    /// photo once (as ratings, flags, labels and Photo Merge take their selection).
    pub fn selected_with_stacks(&self) -> Vec<PhotoId> {
        self.expand_collapsed_stacks(self.selected())
    }

    /// Targets of the commands where a collapsed stack stands for its photos: [`Self::targets`], with that expansion
    /// for the selection. Explicit `ids` / `id` are kept as given.
    pub fn mark_targets(&self, p: &Value) -> Result<Vec<PhotoId>> {
        let targets = self.targets(p)?;
        let explicit = |k: &str| p.get(k).is_some_and(|v| !v.is_null());
        if explicit("ids") || explicit("id") {
            return Ok(targets);
        }
        Ok(self.expand_collapsed_stacks(targets))
    }

    fn expand_collapsed_stacks(&self, ids: Vec<PhotoId>) -> Vec<PhotoId> {
        let mut seen = std::collections::HashSet::new();
        let mut out: Vec<PhotoId> = Vec::with_capacity(ids.len());
        for id in ids {
            let members = self.catalog.stack_of(id).filter(|st| st.collapsed).map_or_else(|| vec![id], |st| st.photos.clone());
            out.extend(members.into_iter().filter(|m| seen.insert(*m)));
        }
        out
    }
}

/// The first entry of an `ids` array that is not a photo id, described for an error message
/// (`ids[1] is "x", not a photo id`), or `None` when every entry is one.
pub fn bad_ids_entry(a: &[Value]) -> Option<String> {
    a.iter().enumerate().find(|(_, v)| v.as_u64().is_none()).map(|(i, v)| format!("`ids[{i}]` is {v}, not a photo id (whole number)"))
}

pub const UNDO_STEPS: usize = 1000;

/// Automatic versions kept per photo.
pub const AUTO_VERSIONS: usize = 20;

/// A new mask link ([`lcc_develop::Mask::link`]): 16 hex digits from the process's random hash
/// keys, a counter and `salt` (unique within a library in practice; no clock, so it builds for wasm).
pub fn new_mask_link(salt: u64) -> String {
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(n);
    h.write_u64(salt);
    format!("{:016x}", h.finish())
}

/// The parts of `new` that differ from `old` (objects recurse; anything else is taken whole).
pub fn json_delta(old: &Value, new: &Value) -> Option<Value> {
    match (old, new) {
        (Value::Object(a), Value::Object(b)) => {
            let m: serde_json::Map<String, Value> =
                b.iter().filter_map(|(k, nv)| json_delta(a.get(k).unwrap_or(&Value::Null), nv).map(|d| (k.clone(), d))).collect();
            (!m.is_empty()).then_some(Value::Object(m))
        }
        (a, b) if a == b => None,
        (_, b) => Some(b.clone()),
    }
}

/// What an op that is about to be applied will leave stale in the session's caches ([`Session::before_apply`]).
#[derive(Default)]
struct Applying {
    /// Photos the op replaces or removes: their decoded sources go.
    invalidated: Vec<PhotoId>,
    /// Photos whose file was replaced: the faces and ML embeddings made from the old pixels go too (issue #1524), unless
    /// the pixels are the same.
    replaced: Vec<ReplacedFile>,
    /// Photos whose file moved: a preview build's jobs for them are made again with the new path.
    moved: Vec<PhotoId>,
    /// Those of them whose file the app renamed or moved itself, rather than being pointed at another.
    renamed: Vec<PhotoId>,
    added_photo: bool,
}

/// A photo whose file an op replaces, as it was before: its content hash, and what named its pixels (`None`: the photo is
/// not there yet).
struct ReplacedFile {
    id: PhotoId,
    hash: Option<String>,
    pixels: Option<String>,
}

/// Whether `op` changes where a photo's file is, or removes or replaces it.
fn op_moves_files(op: &Op) -> bool {
    let mut pending = vec![op];
    while let Some(op) = pending.pop() {
        match op {
            Op::SetFile { .. } | Op::Relink { .. } | Op::RemovePhoto { .. } | Op::SetContent { .. } => return true,
            Op::Batch { ops } => pending.extend(ops),
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod lightroom_fixture;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_album_label;
#[cfg(test)]
mod tests_album_loops;
#[cfg(test)]
mod tests_album_missing;
#[cfg(test)]
mod tests_album_order;
#[cfg(test)]
mod tests_album_remove;
#[cfg(test)]
mod tests_albums_local;
#[cfg(test)]
mod tests_analysis_size;
#[cfg(test)]
mod tests_app_store;
#[cfg(test)]
mod tests_auto_import;
#[cfg(test)]
mod tests_auto_mask_range;
#[cfg(test)]
mod tests_autosync;
#[cfg(test)]
mod tests_autosync_crop;
#[cfg(test)]
mod tests_autosync_live;
#[cfg(test)]
mod tests_autosync_preset;
#[cfg(test)]
mod tests_autosync_wb;
#[cfg(test)]
mod tests_background_merge;
#[cfg(test)]
mod tests_backup_baseline;
#[cfg(test)]
mod tests_backup_quiesce;
#[cfg(test)]
mod tests_backup_task;
#[cfg(test)]
mod tests_brightness;
#[cfg(test)]
mod tests_browse_hashes;
#[cfg(test)]
mod tests_browse_profile;
#[cfg(test)]
mod tests_cache_keys;
#[cfg(test)]
mod tests_camera_layers;
#[cfg(test)]
mod tests_camera_profile_defaults;
#[cfg(test)]
mod tests_capture_sort;
#[cfg(test)]
mod tests_catalog_cmds;
#[cfg(test)]
mod tests_chart_profile;
#[cfg(test)]
mod tests_classic;
#[cfg(test)]
mod tests_color;
#[cfg(test)]
mod tests_concepts;
#[cfg(test)]
mod tests_constrain_crop;
#[cfg(test)]
mod tests_crop_angle;
#[cfg(test)]
mod tests_crop_aspect;
#[cfg(test)]
mod tests_crop_aspects;
#[cfg(test)]
mod tests_crop_same;
#[cfg(test)]
mod tests_cull_suggest;
#[cfg(test)]
mod tests_default_crop;
#[cfg(test)]
mod tests_denoise;
#[cfg(test)]
#[cfg(feature = "denoise")]
mod tests_denoise_own;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_dng_update;
#[cfg(test)]
mod tests_dng_validate;
#[cfg(test)]
mod tests_edit_in;
#[cfg(test)]
mod tests_edit_roundtrip;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_embedded_sync;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_enhance;
#[cfg(test)]
mod tests_expand;
#[cfg(test)]
mod tests_export;
#[cfg(test)]
mod tests_export_batch;
#[cfg(test)]
mod tests_export_binning;
#[cfg(test)]
mod tests_export_group;
#[cfg(test)]
mod tests_export_groups;
#[cfg(test)]
mod tests_export_metadata_baseline;
#[cfg(test)]
mod tests_export_metadata_custom;
#[cfg(test)]
mod tests_export_new_files;
#[cfg(test)]
mod tests_export_privacy;
#[cfg(test)]
mod tests_export_small_source;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_export_video;
#[cfg(test)]
mod tests_exported_contents;
#[cfg(test)]
mod tests_eye_store;
#[cfg(test)]
mod tests_face_models;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_face_recognize;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_face_thumbs;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_face_tiles;
#[cfg(test)]
mod tests_facet_multi;
#[cfg(test)]
mod tests_facets;
#[cfg(all(test, unix))]
mod tests_fifo_reads;
#[cfg(test)]
mod tests_filesystem_history;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_focus_scan;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_folder_metadata;
#[cfg(test)]
mod tests_folder_watch;
#[cfg(test)]
mod tests_folders;
#[cfg(test)]
mod tests_forget_local;
#[cfg(test)]
mod tests_fp_writers;
#[cfg(test)]
mod tests_fuji;
#[cfg(test)]
mod tests_fuzz_lightroom;
#[cfg(test)]
mod tests_genfill;
#[cfg(test)]
mod tests_gpu_text;
#[cfg(test)]
mod tests_history_cursor;
#[cfg(test)]
mod tests_history_groups;
#[cfg(test)]
mod tests_hold_view;
#[cfg(test)]
mod tests_hostile_args;
#[cfg(test)]
mod tests_ids_params;
#[cfg(test)]
mod tests_immich;
#[cfg(test)]
mod tests_import;
#[cfg(test)]
mod tests_import_companions;
#[cfg(test)]
mod tests_import_local;
#[cfg(test)]
mod tests_import_move;
#[cfg(test)]
mod tests_import_ops;
#[cfg(test)]
mod tests_import_tab;
#[cfg(test)]
mod tests_import_trash_copy;
#[cfg(test)]
mod tests_keyword_export;
#[cfg(test)]
mod tests_keyword_list;
#[cfg(test)]
mod tests_lens_blur;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_lens_db;
#[cfg(test)]
mod tests_lens_parity;
#[cfg(test)]
mod tests_levels;
#[cfg(test)]
mod tests_libops;
#[cfg(test)]
mod tests_library;
#[cfg(test)]
mod tests_library_state_files;
#[cfg(test)]
mod tests_lightroom_folder;
#[cfg(test)]
mod tests_lightroom_history;
#[cfg(test)]
mod tests_lightroom_publish;
#[cfg(test)]
mod tests_linear_dng;
#[cfg(test)]
mod tests_linear_noise;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_marketplace;
#[cfg(test)]
mod tests_mask_effects;
#[cfg(test)]
mod tests_mask_geometry;
#[cfg(test)]
mod tests_mask_links;
#[cfg(test)]
mod tests_mask_next;
#[cfg(test)]
mod tests_mask_path;
#[cfg(test)]
mod tests_mask_recolor;
#[cfg(test)]
mod tests_merge;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_ml;
#[cfg(test)]
mod tests_model_keys;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_model_refused;
#[cfg(test)]
mod tests_move_to_share;
#[cfg(test)]
mod tests_naming;
#[cfg(test)]
mod tests_organize;
#[cfg(test)]
mod tests_parity_ids;
#[cfg(test)]
#[cfg(feature = "sam")]
mod tests_people_corpus;
#[cfg(test)]
mod tests_people_masks;
#[cfg(test)]
mod tests_people_scope;
#[cfg(test)]
mod tests_persist;
#[cfg(test)]
mod tests_pixel_shift_repair;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_plugin_background;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_plugin_develop;
#[cfg(test)]
mod tests_plugin_filters;
#[cfg(test)]
mod tests_plugin_installs;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_plugin_library;
#[cfg(test)]
mod tests_prefs;
#[cfg(test)]
mod tests_preset_interop;
#[cfg(test)]
mod tests_preset_marks;
#[cfg(test)]
mod tests_presets_named;
#[cfg(test)]
mod tests_presets_scale;
#[cfg(test)]
mod tests_preview_prep;
#[cfg(test)]
mod tests_previews;
#[cfg(test)]
mod tests_process;
#[cfg(test)]
mod tests_process_golden;
#[cfg(test)]
mod tests_profile_manager;
#[cfg(test)]
mod tests_quality_scan;
#[cfg(test)]
mod tests_recheck;
#[cfg(test)]
mod tests_reload_sha1;
#[cfg(test)]
mod tests_remove_sel;
#[cfg(test)]
mod tests_rename_pairs;
#[cfg(test)]
mod tests_render_lens;
#[cfg(test)]
mod tests_repair_defaults;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_restore_caches;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_restore_commands;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_restore_open;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_restore_session;
#[cfg(test)]
mod tests_retouch;
#[cfg(test)]
mod tests_sched;
#[cfg(test)]
mod tests_segment;
#[cfg(test)]
mod tests_select_menu;
#[cfg(test)]
mod tests_sensor;
#[cfg(test)]
mod tests_sensor_crop;
#[cfg(test)]
mod tests_sensor_noise;
#[cfg(test)]
mod tests_settings_files;
#[cfg(test)]
mod tests_show_collection;
#[cfg(test)]
mod tests_sidecar_owner;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_source_colour_scan;
#[cfg(test)]
mod tests_source_key;
#[cfg(test)]
mod tests_source_report;
#[cfg(test)]
mod tests_source_rules;
#[cfg(test)]
mod tests_source_union;
#[cfg(test)]
mod tests_spots;
#[cfg(test)]
mod tests_stand_in_keys;
#[cfg(test)]
mod tests_sync;
#[cfg(test)]
mod tests_sync_copies;
#[cfg(test)]
mod tests_target_params;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_timelapse;
#[cfg(test)]
mod tests_torn;
#[cfg(test)]
mod tests_turn_stores;
#[cfg(test)]
mod tests_upright_jobs;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_video_outputs;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_video_posters;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod tests_video_stand_in;
#[cfg(test)]
mod tests_view_undo;
#[cfg(test)]
mod tests_vignetting_calibration_commands;
#[cfg(test)]
mod tests_vignetting_calibration_portable;
#[cfg(test)]
mod tests_vignetting_calibration_render;
#[cfg(test)]
mod tests_wb_pick;
#[cfg(test)]
mod tests_worker_rows;
/// The turn or flip that takes orientation `from` to `to` (`None` when they are the same): what the
/// masks, on the oriented photo, must follow ([`lcc_pipeline::mask_space::turn`]).
pub(crate) fn orientation_change(from: lcc_geom::Orientation, to: lcc_geom::Orientation) -> Option<lcc_geom::Orientation> {
    use lcc_geom::Orientation;
    if from == to {
        return None;
    }
    let inv = from.inverse();
    let probes = [(0.2, 0.3), (0.7, 0.1), (0.4, 0.9)];
    let close = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9;
    (0..8u8).map(|k| Orientation::from_parts(k >= 4, k % 4)).find(|t| {
        probes.iter().all(|&(x, y)| {
            let (rx, ry) = inv.map(x, y, 1.0, 1.0);
            let (tx, ty) = from.map(rx, ry, 1.0, 1.0);
            close(t.map(tx, ty, 1.0, 1.0), to.map(rx, ry, 1.0, 1.0))
        })
    })
}

#[cfg(test)]
mod tests_read_originals_sidecars;
#[cfg(test)]
mod tests_view_filter;
#[cfg(test)]
mod tests_view_follow;
#[cfg(test)]
mod tests_view_reconcile;
#[cfg(test)]
mod tests_xmp;

#[cfg(test)]
mod photo_param_tests {
    use super::*;
    use serde_json::json;

    fn session_with_active() -> (Session, PhotoId) {
        let mut s = Session::new();
        let id = s.catalog.alloc_photo_id();
        let photo =
            lcc_catalog::Photo::new(id, lcc_catalog::Source::File { path: "/nonexistent/a.jpg".into() }, "a.jpg", "JPEG", 100, 100, "2026-01-01");
        s.commit("Add test photo", lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        s.selection = Selection::single(id);
        (s, id)
    }

    /// A mistyped `id` is an error naming it, never the active photo.
    #[test]
    fn bad_id_types_error_instead_of_using_the_active_photo() {
        let (mut s, id) = session_with_active();
        assert_eq!(s.photo_or_active(&json!({}), "t").unwrap(), id);
        for bad in [json!("1"), json!(-1), json!(1.5), json!([1]), json!({"id": 1})] {
            let e = s.photo_or_active(&json!({ "id": bad }), "t").unwrap_err().to_string();
            assert!(e.contains("`id`"), "{e}");
            assert!(s.execute("stack.setTop", &json!({ "id": bad })).is_err());
            assert!(s.execute("album.setCover", &json!({ "id": 1, "photo": bad })).is_err());
        }
    }

    /// A bad entry in `ids` is an error naming that entry, not silently dropped.
    #[test]
    fn bad_ids_entries_error_naming_the_entry() {
        let (s, id) = session_with_active();
        let e = s.targets(&json!({"ids": [id.0, "x", 3]})).unwrap_err().to_string();
        assert!(e.contains("ids[1]") && e.contains("\"x\""), "{e}");
        assert_eq!(s.targets(&json!({"ids": [id.0]})).unwrap(), vec![id]);
    }
}
