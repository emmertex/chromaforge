//! Import: files and folders (recursive) → photos.
//!
//! 1. Expand folders recursively into supported files (hidden entries and the library's own
//!    folder are skipped), sorted for a stable order.
//! 2. Skip paths already in the catalog.
//! 3. Probe the rest — dimensions, metadata, and the **content hash** of the bytes — in parallel
//!    on native targets.
//! 4. Skip **duplicates by content** (same bytes already in the library, or twice in this batch).
//!    A duplicate (by path or content) of a photo in Recently Deleted is restored instead, with
//!    its edits, unless the import says otherwise ([`OnDeleted`]). By content only when that
//!    photo's file is gone or is the library's own copy: another file with the same bytes as a
//!    trashed photo added in place elsewhere is a photo of its own (issue #2016).
//! 5. *Add* in place (the photo points at the original file), *copy* into the library's
//!    `Originals/YYYY/YYYY-MM-DD/` folder (names made unique) and point at the copy, or *move*
//!    there: placed like a copy (with its XMP sidecars), and the original removed only once its
//!    catalog record is committed and saved (see [`crate::import_move`] for the safety rules).
//! 6. Apply each photo's XMP sidecar (or a raw/DNG file's embedded XMP): the sidecar wins for
//!    metadata and develop settings are restored (see [`crate::sidecar`]). Its capture time fills
//!    in when the file has none (read before step 5, so it also files and names the copy).
//! 7. Optionally apply a preset, then a batch-edit recipe (one more History step), and add
//!    keywords (the import dialog's options).
//! 8. Commit all new photos as one undoable op. (Undoing a move removes the catalog records;
//!    the files stay at the destination — undo never moves files back over a card.)
//! 9. Copy and Move rename sequences use checked platform-sized numbers: the last number is usable once, and any
//!    further renamed files are reported as failed without losing earlier completed transfers.
//!
//! The import dialog first calls [`scan`] (`library.importPreview`): the same expansion, probing
//! and duplicate detection without adding anything, so the user can review the candidates. The
//! probes are kept and reused by the import that follows.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde::{Deserialize, Serialize};

use crate::media::ProbeInfo;
use crate::{EngineError, Session};

/// File extensions offered by import discovery and file pickers (lower case).
/// This includes preview-only raws; the file probe decides whether sensor decoding is available.
pub const EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "tif", "tiff", "webp", "dng", "cr2", "cr3", "nef", "nefx", "nrw", "arw", "sr2", "srf", "raf", "orf", "rw2", "rwl", "raw",
    "pef", "srw", "psd", "psb", "jxl", "gif", "bmp",
    // Decoded when built with the codecs' `heif` feature; otherwise the import reports them as
    // failed with the reason ("HEIC/HEIF support isn't included in this build").
    "heic", "heif", "avif", // a HEIC without the `heif` feature is reported as failed
    "iiq", "crw", "mrw", "x3f", "kdc", "mos", "erf", "3fr", "fff", "mef", "gpr",
    // FITS, the format of astrophotography cameras and software (issue #1604)
    "fits", "fit", "fts", // video clips (MediaKind::Video; the same list as VIDEO_EXTENSIONS, pinned by a test)
    "mp4", "m4v", "mov", "mkv", "webm", "mts", "m2ts", "3gp", "mxf", "mpg", "mpeg", "vob", "m2v",
];

/// Video clip extensions (lower case): imported as [`MediaKind::Video`]. The one list of what is a video by
/// name: file import, dropped bytes and a Lightroom catalog's videos ([`crate::lightroom_catalog`]) all ask it.
/// It names containers `lcc-video` opens (which sniffs the content, not the extension, so the list is only the
/// front door): MP4/MOV family, Matroska, MPEG-TS (`.mts`/`.m2ts`; not `.ts`, which is TypeScript's), MPEG program
/// streams and MXF. AVI and WMV are not here: nothing opens them, so they are not offered.
pub const VIDEO_EXTENSIONS: &[&str] = &["mp4", "m4v", "mov", "mkv", "webm", "mts", "m2ts", "3gp", "mxf", "mpg", "mpeg", "vob", "m2v"];

/// Whether a file name's extension is a video clip's.
pub fn is_video_name(name: &str) -> bool {
    Path::new(name).extension().is_some_and(|e| VIDEO_EXTENSIONS.contains(&e.to_string_lossy().to_lowercase().as_str()))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ImportMode {
    /// Reference the files where they are.
    #[default]
    Add,
    /// Copy the files into the library's `Originals/` folder.
    Copy,
    /// Move the files there: as Copy, then each original (and its sidecars) is removed from the
    /// source once the copy is verified and catalogued.
    Move,
}

/// What an import does with a file the library already has in Recently Deleted.
///
/// Someone who imports such a file wants the photo in the library again, so the default brings
/// it back (issues #298, #706: before, the import skipped it as "already in the library" while
/// the grid showed it deleted, and the user was stuck). Restoring loses nothing — the edits,
/// rating and albums come back with the photo and Reset Edits gives a clean start — where
/// importing afresh would silently drop them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnDeleted {
    /// Leave it there; the report says so ([`Duplicate::existing_deleted`]).
    Skip,
    /// Bring the trashed photo back, with its edits ([`ImportReport::restored`]); a photo whose
    /// file is no longer where the library had it is relinked to the imported file. A file with
    /// the content of a trashed photo whose own file is still there, outside the library's folder,
    /// is not that photo: it is imported as a new one (issue #2016).
    #[default]
    Restore,
    /// Delete the trashed record permanently and import the file as a new photo.
    Fresh,
}

impl OnDeleted {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "skip" => Some(Self::Skip),
            "restore" => Some(Self::Restore),
            "fresh" => Some(Self::Fresh),
            _ => None,
        }
    }
}

/// What an import does besides adding the photos.
#[derive(Clone, Debug, Default)]
pub struct ImportOptions {
    /// A file that is in Recently Deleted: restore (default), skip, or import afresh.
    pub on_deleted: OnDeleted,
    /// With [`OnDeleted::Skip`]: the files (by their path in the import) whose trashed photo is
    /// restored all the same, the ones the person picked one by one.
    pub restore: std::collections::HashSet<String>,
    pub mode: ImportMode,
    /// Applied to every imported photo (one History entry).
    pub preset: Option<lcc_develop::Preset>,
    /// A preset stack, applied in order after `preset` (one History entry each): the Import tab's
    /// presets (OneSlips, LR-IMP-WINDOW).
    pub presets: Vec<lcc_develop::Preset>,
    /// Added to every imported photo.
    pub keywords: Vec<String>,
    /// Browsing a folder: photos come in as `local` (not in the library), and a file with the
    /// same content as one already known is still listed.
    pub local: bool,
    /// Copy: where the copies go (default: the library's `Originals/`).
    pub destination: Option<String>,
    /// Copy: one folder made inside the destination, the organized folders inside it (Lightroom
    /// Classic's Into Subfolder): `Trip 2026` puts a By-day import under
    /// `<destination>/Trip 2026/2026/2026-10-31/`. A plain name, made safe as a folder level is
    /// ([`subfolder_error`] first).
    pub subfolder: Option<String>,
    /// Copy: the folders inside the destination.
    pub organize: Organize,
    /// Copy: a file-name template for the copies ([`crate::rename::expand`] tokens: `{name}`,
    /// `{seq:N}`, `{date:%Y%m%d}`, `{camera}`…), numbered from `rename_start`.
    pub rename: Option<String>,
    pub rename_start: usize,
    /// A metadata preset (by name) applied to every imported photo.
    pub metadata_preset: Option<String>,
    /// Copy: raws are copied as DNG (Copy as DNG).
    pub convert_dng: bool,
    /// The camera profile the raws get ([`crate::profile_bodies::ImportProfile`]); a sidecar's own wins.
    pub camera_profile: crate::profile_bodies::ImportProfile,
    /// A preset's own camera profile replaces the body's (`presetProfile`). Off (the default): a raw
    /// keeps its camera profile through the preset stack (OneSlips, LR-IMP-PROFILE).
    pub preset_profile: bool,
    /// Keep what each new photo's sidecar said, as it was merged ([`ImportReport::sidecars_read`]): a Lightroom
    /// catalog import puts the catalog's values over it and then compares the two (issue #1312). Off by default.
    pub keep_sidecars: bool,
    /// Read neither a sidecar nor the XMP embedded in a file: the import's other source (a Capture One catalog, which
    /// holds the photo's settings and metadata itself) is the only one, so nothing a file or a sidecar says reaches the
    /// photo. Off by default.
    pub ignore_xmp: bool,
    /// A batch-edit recipe: develop control id / value pairs (e.g. `light.exposure` → 0.5),
    /// applied to every imported photo *after* its XMP sidecar, camera default and import preset,
    /// as one more History step (`Import adjustments`). Only the named controls change; the recipe
    /// is a snapshot taken when the import starts, so editing a preset afterwards cannot change it.
    /// It names plain adjustments only (no white balance, geometry or crop: `cmd::check_recipe`),
    /// and [`ImportJob::new`] refuses anything else.
    /// Empty (the default) = no recipe. A photo the library already has keeps its own settings:
    /// one skipped as a duplicate, restored from Recently Deleted, or joined from a browsed
    /// folder (Local) is never touched by the recipe. (A browsed photo joining the library does
    /// get the import's metadata preset, keywords and presets: [`promote_ops`].)
    pub recipe: Vec<(String, f64)>,
    /// Import files whose content the library already has as new photos (Lightroom's "Don't
    /// Import Suspected Duplicates" unchecked). A file at a path the library already lists, or one
    /// in Recently Deleted, is still handled as a duplicate.
    pub import_duplicates: bool,
    /// Treat JPEGs next to raw files as companions of the raw (issue #1692): a JPEG with a raw's
    /// name beside it (same folder) is not imported as a photo of its own but kept attached to the
    /// raw (one thumbnail, one face scan, one set of metadata), and travels with it through Copy /
    /// Move. `None` = the library's setting ([`lcc_catalog::CatalogSettings::raw_jpeg_companions`],
    /// on by default, as Lightroom Classic's default).
    pub companions: Option<bool>,
    /// Import a JPEG that the library holds as a raw's companion as a photo of its own, instead of
    /// reporting it as a duplicate of that raw ([`HeldCompanions`]). A catalog import sets it: the
    /// catalog lists the JPEG as a photo, and it builds a duplicate's record as a copy of the record
    /// it duplicates, which here would be the raw's. Off by default.
    pub import_held_companions: bool,
    /// The plug-ins' `beforeImport` hook is asked about each file (the default). Off for a
    /// plug-in's own output (`library.add`), so a hook never re-asks about it.
    pub plugin_hooks: bool,
    /// The user started this import at the app: its `beforeImport` hooks may start granted
    /// programs. Off (the default) for every background or agent-driven import (watched folders,
    /// sync, conversions, MCP and the control channel), whose hooks start only programs with
    /// `hooks: true`. (The app's own Import builds its hook with [`crate::cmd::plugins::before_import_hook`].)
    pub attended: bool,
}

/// How copies are filed in the destination. The date is the capture time, else the time of the
/// import.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Organize {
    /// `YYYY/YYYY-MM-DD/` by capture date.
    #[default]
    ByDay,
    /// `YYYY/YYYY-MM/`.
    ByMonth,
    /// All in the destination itself.
    Flat,
    /// A folder template, e.g. `{date:%Y}/{date:%Y%m%d}` → `2026/20260114/`: the template's own
    /// `/` make the levels, each expanded with the file-name tokens ([`crate::rename::expand_folder`];
    /// never outside the destination).
    Template(String),
}

impl Organize {
    /// `date` | `month` | `flat`, or a folder template (anything with a `{`, `/` or `\`).
    pub fn parse(s: &str) -> Option<Organize> {
        match s {
            "date" | "day" | "byDay" => Some(Organize::ByDay),
            "month" | "byMonth" => Some(Organize::ByMonth),
            "flat" | "none" | "intoOneFolder" => Some(Organize::Flat),
            t if t.contains(['{', '/', '\\']) => Some(Organize::Template(t.trim().to_string())),
            _ => None,
        }
    }

    /// The folders (inside the destination) a copy of `p` goes to.
    pub fn folders(&self, p: &Photo) -> Vec<String> {
        // a year or a month alone (`1983`) files under the start of its period
        let date = lcc_catalog::dates::capture_start(p.date());
        let day = date.get(..10).filter(|d| d.len() == 10).unwrap_or("undated");
        let year = day.get(..4).unwrap_or("undated");
        match self {
            Organize::ByDay => vec![year.into(), day.into()],
            Organize::ByMonth => vec![year.into(), day.get(..7).unwrap_or("undated").into()],
            Organize::Flat => Vec::new(),
            Organize::Template(t) => crate::rename::expand_folder(t, p, 1),
        }
    }
}

/// A file found by [`scan`], for the import review.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportCandidate {
    pub path: String,
    pub name: String,
    pub format: String,
    pub kind: MediaKind,
    pub width: u32,
    pub height: u32,
    pub file_size: u64,
    pub captured: Option<String>,
    /// `"path"` (already in the library), `"content"` (same bytes in the library or earlier in this
    /// list): skipped by the import.
    pub duplicate: Option<String>,
    /// The photo that already has it. On a browsed candidate (`local`): its record.
    pub existing: Option<u64>,
    /// The file was only browsed in Local: the library has a record of it (`existing`) that is not in
    /// the library, so it is not a duplicate and importing it promotes that record.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
    /// Not readable.
    pub error: Option<String>,
    /// A raw variant that can't be decoded yet (why): it imports as preview only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview_only: Option<String>,
    /// A raw's camera body as `profiles.bodies` keys it (`model|serial`, else `model|file:XX`),
    /// for the review's camera-profile rows ([`crate::profile_bodies::plan`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// A raw's camera (`Make Model`).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub camera: String,
    /// A JPEG beside its raw (companions on, issue #1692): the raw beside it (its path), whose
    /// companion it is instead of a photo of its own. The review shows it attached to the raw.
    #[serde(rename = "companionOf", skip_serializing_if = "Option::is_none")]
    pub companion_of: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Duplicate {
    pub path: String,
    /// The photo that already has these bytes (or this path).
    pub existing: Option<u64>,
    /// `"path"` (already imported from there), `"content"` (same bytes elsewhere) or `"companion"` (a JPEG the library
    /// holds, byte for byte, as the companion of `existing`, a raw).
    pub reason: &'static str,
    /// That photo is in Recently Deleted (see [`OnDeleted`]).
    #[serde(rename = "existingDeleted", skip_serializing_if = "std::ops::Not::not")]
    pub existing_deleted: bool,
    /// The content hash (without a mark) and the size of the file at `path`, when the import read it: a `"content"`
    /// duplicate may be what `existing`'s file was before metadata was written into it, and not what it is.
    #[serde(skip)]
    pub file: Option<(String, u64)>,
}

/// A JPEG imported as its raw's companion, not a photo of its own (issue #1692).
#[derive(Clone, Debug, Serialize)]
pub struct CompanionPair {
    /// The JPEG's own path (its source; a Move or Copy kept it beside its raw).
    pub path: String,
    /// The raw that keeps it, when its import succeeded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw: Option<u64>,
}

/// Files an import's folder walk left out ([`Expansion::unreadable`], [`Expansion::unsupported`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Skipped {
    /// Folders whose contents couldn't be listed.
    pub unreadable: usize,
    /// Files in the folders walked that are not a supported photo type (XMP sidecars not counted).
    pub unsupported: usize,
}

/// `skip_serializing_if` for a count that is usually zero.
fn is_zero(n: &usize) -> bool {
    *n == 0
}

/// What the plug-ins' `beforeImport` hooks are told of an import ([`ImportJob::hook_mode`]).
#[derive(Clone, Copy, Debug)]
pub struct HookMode {
    /// `add`, `copy` or `move`: the mode in effect (a library without its own folder adds).
    pub name: &'static str,
    /// The import copies (or moves) the files it reads into the library's folder: a replacement
    /// may be a temporary file.
    pub copies: bool,
}

/// A file a plug-in's `beforeImport` hook replaced: the import reads `file` instead of
/// `original`. `temporary`: `file` is deleted once a copying import has catalogued its copy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replaced {
    pub file: String,
    pub original: String,
    pub temporary: bool,
}

/// A replacement a plug-in's `beforeImport` hook gave that couldn't be imported: the file the
/// import found (`original`) was prepared again as it is ([`Prepared::take_failed_replacements`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FellBack {
    pub original: String,
    pub replacement: String,
    /// Why the replacement wasn't imported.
    pub why: String,
}

/// Where an imported photo came from, for the plug-ins' `afterImport` hooks: the file the import
/// read (`from`), the one it found when a plug-in replaced it, the XMP sidecars beside `from` and
/// the companion JPEG it took along (each where it was).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportOrigin {
    pub from: String,
    pub replaced_from: Option<String>,
    /// A plug-in's replacement for `from` that couldn't be imported (`from` was imported instead).
    pub replacement_failed: Option<String>,
    pub sidecars: Vec<String>,
    pub companion: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ImportReport {
    pub imported: Vec<u64>,
    /// Local (browsed) records among `imported` that were changed after browsing: those edits are
    /// the library's own, unlike settings browsing read from the file.
    #[serde(skip)]
    pub promoted_changed: Vec<u64>,
    pub duplicates: Vec<Duplicate>,
    /// JPEGs imported as their raw's companion (issue #1692): each with the raw that keeps it
    /// (its photo id; `None` when that raw's own import failed — the JPEG stays unimported).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub companions: Vec<CompanionPair>,
    /// [`OnDeleted::Restore`]: photos brought back from Recently Deleted instead of imported.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub restored: Vec<u64>,
    /// Photos that waited for their original (device sync brought a thumbnail or preview) and took an imported file
    /// as it, instead of a second photo being added ([`awaits_original`]).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub originals: Vec<u64>,
    /// Move: the originals that were moved (and removed from the source).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub moved: Vec<Moved>,
    /// Move: originals (or sidecars) left at the source, and why — the photo may still have been
    /// imported (from its copy, or in place).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kept: Vec<Kept>,
    /// (path, error): every file that failed, those of `interrupted` included.
    pub failed: Vec<(String, String)>,
    /// The files of `failed` that failed for a reason outside the file: a drive stopped responding,
    /// a copy was left unfinished, or the app's file reader stopped (each also in `failed`, with its
    /// message).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub interrupted: Vec<Interrupted>,
    /// Files skipped as still being copied in (`lcc_catalog::incoming`): a later scan or import picks them up.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub still_copying: Vec<String>,
    /// Files found after expanding folders.
    pub scanned: usize,
    /// Photos whose metadata/develop settings were read from an XMP sidecar (or embedded XMP).
    pub sidecars: usize,
    /// What the folder walk left out ([`Expansion`]), as `library.importPreview` reports it.
    pub skipped: Skipped,
    /// Files a plug-in's `beforeImport` hook told the import to skip.
    /// Files a plug-in's `beforeImport` hook told the import to skip.
    #[serde(rename = "skippedByPlugin", skip_serializing_if = "is_zero")]
    pub skipped_by_plugin: usize,
    /// Per-photo diagnostics from foreign XMP develop settings that could not be fully carried over.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<ImportWarning>,
    /// With a rename template: the number the next file would get for `{seq}`, the highest number
    /// assigned plus one ([`Prepared::rename_next`]); left out when none was assigned.
    #[serde(rename = "renameNext", skip_serializing_if = "Option::is_none")]
    pub rename_next: Option<usize>,
    /// The camera profile each imported raw got, by profile: `{id ("" = the camera's default): {name, photos, bodies}}`.
    #[serde(rename = "cameraProfiles", skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub camera_profiles: std::collections::BTreeMap<String, crate::profile_bodies::ProfileCount>,
    /// [`ImportOptions::keep_sidecars`]: each new photo's sidecar (or embedded XMP) as it was merged into it.
    #[serde(skip)]
    pub sidecars_read: Vec<(PhotoId, crate::sidecar::SidecarData)>,
    /// The plug-ins' import hooks take part ([`ImportOptions::plugin_hooks`], not a browse): the
    /// `afterImport` hooks are told about the photos.
    #[serde(skip)]
    pub plugin_hooks: bool,
    /// Where each new photo came from, by photo id (only when a plug-in has the `afterImport` hook).
    #[serde(skip)]
    pub origins: Vec<(u64, ImportOrigin)>,
    /// Temporary replacements ([`Replaced::temporary`]) of this batch (catalogued, duplicates or
    /// failed; never one catalogued where it is): deleted once the `afterImport` hooks have run
    /// ([`crate::cmd::library::import_batch_done`]).
    #[serde(skip)]
    pub temporaries: Vec<String>,
    /// The import's scratch folder for its `beforeImport` hooks, held until the report is done with.
    #[serde(skip)]
    pub scratch: Option<std::sync::Arc<crate::cmd::plugins::ImportScratch>>,
}

/// Why a file failed when the cause is outside the file (the I/O scheduler's typed outcomes,
/// never read from a message).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Interruption {
    /// A drive it needs stopped responding before its read, copy or move started: nothing was done.
    VolumeNotResponding,
    /// Its copy or move was left unfinished (the drive stopped responding, or the import was
    /// cancelled, while it was under way): it may still finish, leaving a file in `folder` that the
    /// library doesn't list. The original is kept.
    OutcomeUnknown,
    /// The app's file reader (the I/O pool's scheduler) stopped, an internal error, before its read,
    /// copy or move started: nothing was done, the file is fine, and importing it again reads it
    /// (later work schedules its own reads).
    SchedulerStopped,
}

/// A file of [`ImportReport::failed`] that failed for an [`Interruption`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Interrupted {
    pub path: String,
    pub why: Interruption,
    /// The drive that stopped responding (none: the import was cancelled while the copy was under
    /// way, or the app's file reader stopped).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<String>,
    /// [`Interruption::OutcomeUnknown`]: the folder the copy or move was going into.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

/// A structured import diagnostic: foreign XMP develop settings that didn't carry over, or a
/// Copy as DNG that wasn't made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportWarningCode {
    /// A named camera profile was found but cannot be applied as Lightroom does.
    CameraProfile,
    /// Lightroom geometry data was found but its saved transform is not retained.
    UprightGeometry,
    /// One or more other XMP develop fields have no mapping in the app.
    UnmappedXmp,
    /// The app's own saved develop settings in a sidecar (`lc:settings`) could not be read whole (a newer build wrote them, or
    /// the file is damaged): `fields` names what was left out, `lc:settings` for the whole block or `lc:settings.<key>` for each
    /// key of it. What could be read was used ([`crate::sidecar::SidecarData::settings_warning`]).
    SettingsUnreadable,
    /// Copy as DNG: the import was cancelled while the raw waited to be converted; it was imported
    /// as its raw copy.
    DngCancelled,
    /// Copy as DNG: memory is held by reads that are not returning (a drive that stopped
    /// responding), so the raw wasn't converted; it was imported as its raw copy.
    DngMemoryHeld,
    /// Copy as DNG: the conversion or the DNG's write failed (the log says how); the raw was
    /// imported as its raw copy.
    DngFailed,
    /// A plug-in's `beforeImport` hook gave a file to import in place of this one, and that file
    /// couldn't be imported (the log says why): the file the import found was imported instead.
    ReplacementFailed,
}

/// The saved Lightroom Upright mode associated with a foreign geometry transform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ImportUprightMode {
    Off,
    Auto,
    Level,
    Vertical,
    Full,
    Guided,
    Unknown,
}

/// One actionable XMP import diagnostic. `path` is filled when its photo is committed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportWarning {
    pub path: String,
    pub code: ImportWarningCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<ImportUprightMode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<String>,
    /// The photo it was imported as, filled with `path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub photo: Option<u64>,
}

/// A file moved by an import.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Moved {
    pub from: String,
    pub to: String,
    /// Its sidecars' new paths.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sidecars: Vec<String>,
}

/// A source a Move left where it was.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Kept {
    pub path: String,
    pub reason: String,
}

/// The develop settings a photo gets on import: raws start from their as-shot white balance with
/// default sharpening / colour noise reduction, and file-embedded lens corrections on (as the
/// camera intended); a user default preset ([`ImportDefaults`]) goes on top.
pub fn import_defaults(p: &Photo) -> lcc_develop::DevelopSettings {
    p.import_defaults()
}

/// Does the photo still look as the camera rendered it (its embedded camera preview is then a
/// fair stand-in)? Not when a default preset changed it on import. As Shot counts as As Shot
/// whatever numbers it stores ([`Photo::develop_matches`]), as for [`Photo::is_edited`].
pub fn has_import_look(p: &Photo) -> bool {
    // Remove Hot Pixels doesn't count: raws imported since the box exists start with it on, older
    // ones with it off, and the camera's JPEG is the picture as imported either way (upstream #4389).
    let mut defaults = p.camera_defaults();
    defaults.detail.nr_outliers = p.develop.detail.nr_outliers;
    p.develop_matches(defaults)
}

/// [`has_import_look`], or the only change is the camera profile (colour calibration), such as the
/// body's default profile picked for a photo browsed before import: the camera's JPEG then shows
/// the photo as framed and exposed, a fair stand-in until the render arrives (labelled "Camera
/// preview" in the loupe). Any other edit is never shown as the camera JPEG.
pub fn looks_as_shot(p: &Photo) -> bool {
    looks_as_shot_given(p, p.camera_defaults())
}

/// [`looks_as_shot`] of a photo whose camera defaults ([`Photo::camera_defaults`]) are `defaults`.
pub fn looks_as_shot_given(p: &Photo, mut defaults: lcc_develop::DevelopSettings) -> bool {
    // Remove Hot Pixels doesn't count, as in `has_import_look` (upstream #4389)
    defaults.detail.nr_outliers = p.develop.detail.nr_outliers;
    let neutral = |d: &lcc_develop::DevelopSettings| {
        let mut d = d.clone();
        d.profile.camera.clear();
        d.profile.id = lcc_develop::Profile::default().id;
        d
    };
    // (has_import_look)
    if p.develop_matches(defaults.clone()) {
        return true;
    }
    neutral(&p.develop) == neutral(&defaults)
}

/// The name `library.setImportDefault` saves its preset under when the caller doesn't name one
/// (Develop ▸ Optics ▸ Save as… pre-fills it).
pub const NEW_PHOTO_DEFAULT: &str = "Optics for new photos";

/// User defaults applied on import (Settings → Import; saved in the library's `prefs.json`).
/// Presets are referenced by id; a preset that no longer exists is ignored.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImportDefaults {
    /// Preset applied to raw files (`None` = the the app default).
    pub raw_preset: Option<String>,
    /// Use a camera's own default (below) when the photo's camera has one.
    pub per_camera: bool,
    /// Per-camera raw defaults, keyed by the camera's make + model as shown in Info
    /// (`"Canon EOS R5"`).
    pub cameras: Vec<CameraDefault>,
    /// Preset applied to non-raw images (JPEG, PNG, TIFF, HEIC…; `None` = none).
    pub other_preset: Option<String>,
    /// Copyright notice given to imported photos that don't carry one (empty = none).
    pub copyright: String,
    /// Creator given to imported photos that don't name one (empty = none).
    pub creator: String,
    /// Metadata preset applied to every imported photo (`metadata.*`; `None` = none).
    pub metadata_preset: Option<String>,
    /// Auto import: a watched folder whose new photos are added as they arrive (`None` = off),
    /// copied into the library's Originals instead of added in place when `auto_copy`, and an
    /// album they go to.
    pub auto_folder: Option<String>,
    pub auto_copy: bool,
    pub auto_album: Option<String>,
    /// Auto import is switched off (File ▸ Auto Import ▸ Enable Auto Import unticked) while the watched
    /// folder stays set. Stored inverted so settings written before the switch (folder set, no flag)
    /// keep watching.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto_paused: bool,
    /// What Auto Import does beyond adding the files (subfolders, naming, presets, keywords).
    #[serde(skip_serializing_if = "AutoImportOptions::is_default")]
    pub auto_options: AutoImportOptions,
    /// Open the import review when a camera or memory card is connected.
    pub show_on_card: bool,
    /// New photos start with Constrain Crop off (Settings ▸ Import ▸ "Constrain crop by default"
    /// unticked). Off by default: new photos start with it on, so a crop stays inside the photo
    /// after a rotation or lens correction. Photos already in the library keep theirs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub crop_unconstrained: bool,
    /// Synchronize Folder brings in files whose content a photo of the library already has (at
    /// another path) as photos of their own: "Don't import files already in the catalog" turned
    /// off, and kept as it was last left. Off (such files left out) unless turned on.
    pub import_duplicates: bool,
    /// AI Denoise on for new raw photos shot at this ISO or above (`None` = off). Their denoised
    /// pictures are queued after the import, under one row in the activity stack.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denoise_above_iso: Option<u32>,
    /// After an import, Remove Dust runs on the new raw photos in the background (`spot.findDust`; off by default).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub remove_dust: bool,
}

/// Auto Import's settings besides the folder (Lightroom Classic's Auto Import Settings): where it
/// looks, how copies are named, and what every arriving photo gets. All off / empty by default;
/// settings written before these existed load as that.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct AutoImportOptions {
    /// Photos in subfolders of the watched folder arrive too (hidden folders, folder links and the
    /// library's own folder are never entered; at most [`AUTO_IMPORT_DEPTH`] levels).
    pub subfolders: bool,
    /// File-name template for copies ([`crate::rename::expand`] tokens; empty = keep the names).
    pub rename: String,
    /// Develop preset applied to arriving photos, by id (`None` = the import defaults only).
    pub preset: Option<String>,
    /// Metadata preset applied to arriving photos, by name.
    pub metadata_preset: Option<String>,
    pub keywords: Vec<String>,
}

impl AutoImportOptions {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Folder levels Auto Import looks into with Include Subfolders.
pub const AUTO_IMPORT_DEPTH: usize = 16;
/// Directory entries Auto Import looks at in one listing with Include Subfolders.
pub const AUTO_IMPORT_ENTRIES: usize = 200_000;

impl ImportDefaults {
    /// The folder Auto Import watches right now: set and not switched off.
    pub fn auto_active_folder(&self) -> Option<&String> {
        self.auto_folder.as_ref().filter(|_| !self.auto_paused)
    }
}

impl ImportDefaults {
    /// Whether a new photo gets AI Denoise switched on ([`ImportDefaults::denoise_above_iso`]).
    pub fn denoise_on_import(&self, p: &Photo) -> bool {
        self.denoise_above_iso.is_some_and(|min| min > 0 && p.meta.iso.is_some_and(|iso| iso >= min)) && crate::denoise::eligible(p)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CameraDefault {
    pub camera: String,
    /// Preset id; `None` = the the app default for this camera.
    pub preset: Option<String>,
}

impl ImportDefaults {
    /// The preset id that applies to a photo of this kind and camera, if any.
    pub fn preset_for(&self, raw: bool, camera: &str) -> Option<&str> {
        if !raw {
            return self.other_preset.as_deref();
        }
        if self.per_camera
            && let Some(c) = self.cameras.iter().find(|c| !camera.is_empty() && c.camera.eq_ignore_ascii_case(camera))
        {
            return c.preset.as_deref();
        }
        self.raw_preset.as_deref()
    }
}

/// What a new photo starts with: the import defaults, and what they name. Borrowed, so that whoever imports in several
/// steps can keep the values the import began with.
#[derive(Clone, Copy)]
pub struct NewPhotoLook<'a> {
    pub(crate) defaults: &'a ImportDefaults,
    pub(crate) metadata_presets: &'a [crate::cmd::metadata::MetadataPreset],
    pub(crate) presets: &'a crate::presets::PresetList,
    pub(crate) bodies: crate::profile_bodies::Bodies<'a>,
}

impl<'a> NewPhotoLook<'a> {
    /// As the session has them now.
    pub fn of(s: &'a Session) -> NewPhotoLook<'a> {
        NewPhotoLook { defaults: &s.import_defaults, metadata_presets: &s.metadata_presets, presets: &s.presets, bodies: s.bodies() }
    }

    /// Whether import's defaults would turn lens corrections on for `p` without a camera's own correction (a default
    /// preset). Such a photo gets no stand-in record ([`crate::files::unread_camera_lens`]): the switch is not the
    /// camera's, so reading the file must not take it back.
    pub(crate) fn lens_on_without_camera(&self, p: &Photo) -> bool {
        let mut plain = p.clone();
        plain.embedded_lens = None;
        self.apply_to(&mut plain);
        plain.develop.optics.lens_profile
    }

    /// Give a freshly imported photo its default settings: the camera defaults, then the matching
    /// default preset ([`ImportDefaults::preset_for`]), remembered as the photo's import look.
    pub fn apply_to(&self, p: &mut Photo) {
        // metadata defaults fill gaps only: the file's own copyright / creator win
        let d = self.defaults;
        if p.meta.copyright.trim().is_empty() && !d.copyright.trim().is_empty() {
            p.meta.copyright = d.copyright.trim().to_string();
        }
        if p.meta.creator.trim().is_empty() && !d.creator.trim().is_empty() {
            p.meta.creator = d.creator.trim().to_string();
        }
        if let Some(mp) = d.metadata_preset.as_ref().and_then(|n| self.metadata_presets.iter().find(|m| m.name.eq_ignore_ascii_case(n))) {
            crate::cmd::metadata::apply_to(&mut p.meta, &mp.fields);
        }
        // a new photo starts with Constrain Crop as the preference says (on unless turned off); it is
        // part of the photo's defaults, like its process, so it is not an edit
        if p.develop.geometry.constrain_crop == d.crop_unconstrained {
            let mut fresh = (*p.develop).clone();
            fresh.geometry.constrain_crop = !d.crop_unconstrained;
            p.develop = std::sync::Arc::new(fresh);
        }
        let base = p.camera_defaults();
        // a raw shown from its embedded JPEG gets the rendered-file default, not the raw one
        let raw = p.develops_raw();
        let preset = self.defaults.preset_for(raw, &p.meta.camera).and_then(|id| self.presets.iter().find(|x| x.id == id));
        match preset {
            Some(pr) => {
                // (a preset naming one white balance number is resolved on the photo's scale: issue #2910)
                let info = crate::cmd::develop::wb_partial_names_one_number(&pr.settings).then(|| crate::media::source_info(p));
                let look = std::sync::Arc::new(crate::presets::apply_preset_to_photo(pr, &base, None, 1.0, info.as_ref()));
                p.develop = look.clone();
                p.import_look = (*look != base).then_some(look);
            }
            None => {
                p.develop = std::sync::Arc::new(base);
                p.import_look = None;
            }
        }
        // AI Denoise above the ISO chosen (Settings ▸ Import): part of the look the photo starts from
        if self.defaults.denoise_on_import(p) && !p.develop.enhance.denoise_enabled() {
            let mut d = (*p.develop).clone();
            d.enhance.denoise_on = Some(true);
            if !(d.enhance.denoise.is_finite() && d.enhance.denoise > 0.0) {
                d.enhance.denoise = 50.0;
            }
            let look = std::sync::Arc::new(d);
            p.develop = look.clone();
            p.import_look = Some(look);
        }
        // the body's own camera profile, while the photo is on the camera's default (OneSlips, LR-PROF-BODY)
        if p.develop.profile.camera.is_empty()
            && let Some(id) = self.bodies.default_for(p, false).map(str::to_string)
        {
            let mut d = (*p.develop).clone();
            d.profile.camera = id;
            let look = std::sync::Arc::new(d);
            p.develop = look.clone();
            p.import_look = Some(look);
        }
    }
}

/// [`NewPhotoLook::apply_to`] with the session's defaults.
pub fn apply_import_defaults(s: &Session, p: &mut Photo) {
    NewPhotoLook::of(s).apply_to(p);
}

/// The web file picker's accept list, derived from [`EXTENSIONS`]. Each extension
/// is listed in both cases: browsers' `accept` matching is case-insensitive per
/// spec, but some implementations (e.g. Windows/Edge) match case-sensitively and
/// rejected uppercase `.NEF` files, so a lowercase-only list silently hid raws
/// such as CR3, NRW, RAF, ORF, RW2, RWL, RAW, PEF and SRW from the picker.
///
/// The picker only offers files this build can actually import: `.avif` has no
/// AV1 decoder in any build, and `.heic`/`.heif` decode only when the codecs'
/// `heif` feature is enabled ([`lcc_codecs::Format::Heif::can_decode`]).
/// [`EXTENSIONS`] itself stays complete — files on disk are still recognised,
/// and import reports them as failed, saying why.
pub fn accept_list() -> String {
    let heif_decodable = lcc_codecs::Format::Heif.can_decode();
    let mut out = String::new();
    for &ext in EXTENSIONS {
        // Skip extensions a web user could pick but this build could not import.
        let pickable = match ext {
            "avif" => false,
            "heic" | "heif" => heif_decodable,
            _ => true,
        };
        if !pickable {
            continue;
        }
        if !out.is_empty() {
            out.push(',');
        }
        out.push('.');
        out.push_str(ext);
        out.push(',');
        out.push('.');
        out.push_str(&ext.to_uppercase());
    }
    out
}

/// An XMP sidecar (`.xmp`, any letter case): read with its photo on import, never a photo itself.
fn is_xmp_sidecar(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("xmp"))
}

pub fn is_supported(path: &Path) -> bool {
    path.extension().is_some_and(|e| EXTENSIONS.contains(&e.to_string_lossy().to_lowercase().as_str()))
}

/// Expand files and folders (recursively) into supported files. `skip` (e.g. the library folder)
/// is never descended into. Each folder's walk is bounded ([`crate::walk::Limits::default`]); a
/// walk that stops at a bound is logged.
pub fn expand(paths: &[String], skip: Option<&Path>) -> Vec<String> {
    expand_within(paths, skip, crate::walk::Limits::default()).0
}

/// [`expand`] with the walk bounded by `limits` → (files, whether a walk stopped at a bound).
pub fn expand_within(paths: &[String], skip: Option<&Path>, limits: crate::walk::Limits) -> (Vec<String>, bool) {
    expand_noting(paths, skip, limits, None)
}

/// [`expand_within`], handing the listing of every folder that is walked to `note`
/// ([`crate::walk::files_in_noting`]).
pub(crate) fn expand_noting(
    paths: &[String],
    skip: Option<&Path>,
    limits: crate::walk::Limits,
    note: Option<crate::walk::NoteFolder>,
) -> (Vec<String>, bool) {
    let e = expand_report_noting(paths, skip, limits, note, true);
    (e.files, e.truncated)
}

/// What expanding import sources found, and what the walks left out ([`expand_report`]), so a
/// review can say that it did not see everything.
#[derive(Clone, Debug, Default)]
pub struct Expansion {
    /// Supported files, folders walked recursively and deduplicated by path, in walk order.
    pub files: Vec<String>,
    /// A walk stopped at a depth or entry bound: there may be more files.
    pub truncated: bool,
    /// Folders whose contents couldn't be listed (permissions, a folder that vanished or went offline).
    pub unreadable: usize,
    /// Files found inside the folders walked that are not a supported type (see [`is_supported`]),
    /// not counting XMP sidecars, which the import reads with their photos. A file named directly
    /// is attempted whatever its extension and is never counted here. Both counts add up over the
    /// sources, so a folder named twice (or inside another source) counts twice.
    pub unsupported: usize,
}

/// [`expand_within`] keeping the walks' diagnostics. A walk that stops at a bound is logged here
/// (once per folder), as it always was.
pub fn expand_report(paths: &[String], skip: Option<&Path>, limits: crate::walk::Limits) -> Expansion {
    expand_report_noting(paths, skip, limits, None, true)
}

/// [`expand_report`] with an option to include or exclude subfolders of directory paths.
pub fn expand_report_subfolders(paths: &[String], skip: Option<&Path>, limits: crate::walk::Limits, subfolders: bool) -> Expansion {
    expand_report_noting(paths, skip, limits, None, subfolders)
}

/// ([`expand_report`], handing the listing of every folder that is walked to `note`, as
/// [`expand_noting`] does.)
fn expand_report_noting(
    paths: &[String],
    skip: Option<&Path>,
    limits: crate::walk::Limits,
    mut note: Option<crate::walk::NoteFolder>,
    subfolders: bool,
) -> Expansion {
    let mut out = Expansion::default();
    // canonical folders walked so far: overlapping roots (an alias, a folder inside another) are walked once
    let mut seen_dirs = std::collections::HashSet::new();
    let skipped = skip.and_then(|p| std::fs::canonicalize(p).ok());
    for p in paths {
        let p = Path::new(p);
        if skip.is_some_and(|s| p == s) || skipped.as_ref().is_some_and(|s| std::fs::canonicalize(p).as_ref().ok() == Some(s)) {
            continue;
        }
        if p.is_dir() {
            let walk_limits = if subfolders { limits } else { crate::walk::Limits { max_depth: 1, ..limits } };
            // XMP sidecars are read with their photos, not skipped: they are left out of the count
            let mut sidecars = 0usize;
            let keep = |f: &Path| {
                let keep = is_supported(f);
                if !keep && is_xmp_sidecar(f) {
                    sidecars = sidecars.saturating_add(1);
                }
                keep
            };
            // one root can't overlap another: it is walked without asking for canonical paths
            let w = match note.as_mut() {
                Some(note) if paths.len() < 2 => crate::walk::files_in_noting(p, skip, walk_limits, keep, &mut **note),
                None if paths.len() < 2 => crate::walk::files_in(p, skip, walk_limits, keep),
                Some(note) => crate::walk::files_in_with_seen(p, skip, walk_limits, keep, Some(&mut **note), &mut seen_dirs),
                None => crate::walk::files_in_with_seen(p, skip, walk_limits, keep, None, &mut seen_dirs),
            };
            let truncated = if subfolders { w.truncated } else { w.entries >= limits.max_entries };
            if truncated {
                log::warn!(
                    "import: stopped looking in {} after {} entries (limits: {} entries, {} folder levels)",
                    p.display(),
                    w.entries,
                    limits.max_entries,
                    limits.max_depth
                );
            }
            out.truncated |= truncated;
            out.unreadable = out.unreadable.saturating_add(w.unreadable);
            out.unsupported = out.unsupported.saturating_add(w.skipped.saturating_sub(sidecars));
            out.files.extend(w.files.into_iter().map(|f| f.to_string_lossy().to_string()));
        } else {
            // explicitly named files are attempted even with an unknown extension (sniffed)
            out.files.push(p.to_string_lossy().to_string());
        }
    }
    let mut seen = std::collections::HashSet::new();
    out.files.retain(|p| seen.insert(p.clone()));
    out
}

/// The string used for an absolute folder in Local browse: trailing separators trimmed, except on a
/// filesystem root (`/`, `C:\`, a UNC share), which keeps its own (adapted from upstream #4628).
pub fn browse_folder_string(path: &Path) -> String {
    let text = path.to_string_lossy();
    if path.parent().is_none() { text.into_owned() } else { text.trim_end_matches(['/', '\\']).to_string() }
}

#[cfg(test)]
mod browse_folder_tests {
    use super::{Path, browse_folder_string};

    #[test]
    fn browse_folder_string_keeps_filesystem_roots() {
        #[cfg(windows)]
        {
            assert_eq!(browse_folder_string(Path::new(r"C:\")), r"C:\");
            assert_eq!(browse_folder_string(Path::new(r"\\server\share\")), r"\\server\share\");
        }
        #[cfg(not(windows))]
        assert_eq!(browse_folder_string(Path::new("/")), "/");
    }

    #[test]
    fn browse_folder_string_removes_trailing_separators_from_other_folders() {
        #[cfg(windows)]
        assert_eq!(browse_folder_string(Path::new(r"C:\photos\")), r"C:\photos");
        #[cfg(not(windows))]
        assert_eq!(browse_folder_string(Path::new("/photos/")), "/photos");
    }
}

/// What a path given on the command line at launch becomes ([`launch_path`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchPath {
    /// Import this (absolute) file or folder, in the background.
    Import(String),
    /// Not imported: `path` (absolute) is a whole drive or the whole home folder, which is never
    /// walked without being chosen in the app (issue #374).
    Refused { path: String, why: String },
    /// Open this (absolute) library folder: the argument was a library's `catalog.snap` or its folder, as a
    /// double-click on a catalog in the file manager gives. Never imported.
    Library(String),
}

/// Whether `path` names a catalog's entry file (`<name>.<catalog_ext>`, or a legacy extension), by its extension alone.
/// What the file holds is checked when the library is opened, so a damaged one is reported then and not imported as a photo.
pub fn is_catalog_entry(path: &str) -> bool {
    Path::new(path).extension().and_then(|x| x.to_str()).is_some_and(|x| lcc_brand::catalog_exts().any(|c| c.eq_ignore_ascii_case(x)))
}

/// The library folder `path` names: a library's entry file (`<name>.<catalog_ext>`), its catalog file (`catalog.snap`,
/// or the v4 store's `catalog.redb`; the folder of either), or a folder holding one. `None` for anything else (photos,
/// folders of photos).
pub fn library_dir_of(path: &Path) -> Option<PathBuf> {
    if is_catalog_entry(&path.to_string_lossy()) && path.is_file() {
        return path.parent().map(Path::to_path_buf);
    }
    #[cfg(not(target_arch = "wasm32"))]
    let names = [lcc_catalog::journal::SNAPSHOT, lcc_catalog::db::DB_FILE];
    #[cfg(target_arch = "wasm32")]
    let names = [lcc_catalog::journal::SNAPSHOT];
    let named = path.file_name().is_some_and(|n| names.iter().any(|c| n.to_string_lossy().eq_ignore_ascii_case(c)));
    if named && path.is_file() {
        return path.parent().map(Path::to_path_buf);
    }
    (path.is_dir() && names.iter().any(|c| path.join(c).is_file())).then(|| path.to_path_buf())
}

/// Resolve a launch argument for importing (issue #374). An empty argument is ignored (`None`);
/// a relative one (`.`, `..`, `photos`; `/` or `\` on Windows, the current drive's root) is
/// resolved against `cwd` — the working folder a launcher picked, often a drive root or
/// `C:\Windows\System32` — and refused when that leaves no folder (`cwd` unknown). A drive
/// or file-system root is replaced by its camera folder (`DCIM`, from `dcim`: a memory card) or
/// refused, and so is the home folder `home`: either would walk most of the disk.
pub fn launch_path(arg: &str, cwd: Option<&Path>, home: Option<&Path>, dcim: impl Fn(&Path) -> Option<PathBuf>) -> Option<LaunchPath> {
    if arg.trim().is_empty() {
        return None;
    }
    let given = Path::new(arg);
    let joined = if given.is_absolute() {
        given.to_path_buf()
    } else {
        match cwd {
            Some(c) => c.join(given),
            None => {
                return Some(LaunchPath::Refused {
                    path: arg.to_string(),
                    why: lcc_brand::msgid("a relative path, and the working folder is unknown").into(),
                });
            }
        }
    };
    // `.` and `..` resolved by name (no file-system access)
    let mut abs = PathBuf::new();
    for c in joined.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                abs.pop();
            }
            other => abs.push(other.as_os_str()),
        }
    }
    let shown = abs.to_string_lossy().to_string();
    if abs.parent().is_none() {
        return Some(match dcim(&abs) {
            Some(d) => LaunchPath::Import(d.to_string_lossy().to_string()),
            None => LaunchPath::Refused { path: shown, why: lcc_brand::msgid("a whole drive").into() },
        });
    }
    let key = lcc_catalog::query::folder_key;
    if home.is_some_and(|h| key(&h.to_string_lossy()) == key(&shown)) {
        return Some(LaunchPath::Refused { path: shown, why: lcc_brand::msgid("the whole home folder").into() });
    }
    if let Some(dir) = library_dir_of(&abs) {
        return Some(LaunchPath::Library(dir.to_string_lossy().to_string()));
    }
    Some(LaunchPath::Import(shown))
}

/// Probe files (headers + content hash) as an import would.
pub(crate) fn probe_paths(s: &Session, paths: &[String]) -> Vec<Result<ProbeInfo, String>> {
    let progress = ScanProgress::default();
    probe_all(s.media.file_probe.as_ref(), paths, &progress.done, &progress.cancel)
}

/// Probe files with `probe` (a clone of the session's file probe), off the session: on a worker thread.
pub(crate) fn probe_with(probe: &crate::media::FileProbe, paths: &[String]) -> Vec<Result<ProbeInfo, String>> {
    let progress = ScanProgress::default();
    probe_all(Some(probe), paths, &progress.done, &progress.cancel)
}

/// Probe `paths` (several at once, per volume: [`crate::io_sched`]), counting each in `done`. Stops
/// before the next file once `cancel` is set: the files not reached come back as errors.
///
/// Since the per-volume scheduler (I/O spec PR 1): a probe that panics fails only its own file; a
/// volume that stops responding fails its files "volume not responding" while the other volumes
/// go on; cancel returns even when a volume hangs; `done` also counts files that failed that way.
pub(crate) fn probe_all(
    probe: Option<&crate::media::FileProbe>,
    paths: &[String],
    done: &std::sync::atomic::AtomicUsize,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Vec<Result<ProbeInfo, String>> {
    probe_all_typed(probe, paths, done, cancel).into_iter().map(|r| r.map_err(ProbeError::into_message)).collect()
}

/// Why a file's probe failed: its message, and, when the scheduler failed it for a cause outside
/// the file, that cause (typed: the import tells the user so instead of "not readable").
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProbeError {
    pub(crate) message: String,
    /// The cause outside the file, if it was one.
    pub(crate) why: Option<Interruption>,
    pub(crate) volume: Option<String>,
}

impl ProbeError {
    pub(crate) fn into_message(self) -> String {
        self.message
    }

    /// The import item of file `path` whose probe failed this way: the cause outside the file
    /// typed as such ([`PreparedItem::Interrupted`]), else the file's own failure.
    fn into_item(self, path: String) -> PreparedItem {
        match self.why {
            Some(why) => PreparedItem::Interrupted(Box::new(Interrupted { path, why, volume: self.volume, folder: None }), self.message),
            None => PreparedItem::Failed(path, self.message),
        }
    }
}

impl From<String> for ProbeError {
    fn from(message: String) -> ProbeError {
        ProbeError { message, why: None, volume: None }
    }
}

/// [`probe_all`], with each failure's [`ProbeError`].
pub(crate) fn probe_all_typed(
    probe: Option<&crate::media::FileProbe>,
    paths: &[String],
    done: &std::sync::atomic::AtomicUsize,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Vec<Result<ProbeInfo, ProbeError>> {
    let Some(probe) = probe.cloned() else {
        return paths.iter().map(|p| Ok(unread_info(p))).collect();
    };
    use std::sync::atomic::Ordering::Relaxed;
    // diagnostics (issue #1363): one step per call (a batch, usually), listed in the in-flight file while it runs with
    // how many of *this call's* files are probed (`done` is the caller's counter and may count other batches too);
    // `cancelled` when cancel left files unprobed, `failed` when a volume that stopped responding or a probe that
    // panicked did. The jobs hold the span weakly: a job a hung volume left behind can outlive this call, which finishes
    // the span itself.
    let span = std::sync::Arc::new(lcc_diag::span_at(
        lcc_diag::Level::Normal,
        lcc_diag::Subsystem::Probe,
        "probe_all",
        lcc_diag::Class::Top,
        &[("files", lcc_diag::Val::U64(paths.len() as u64))],
    ));
    let probed = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let probe: crate::media::FileProbe = {
        let (top, probed) = (std::sync::Arc::downgrade(&span), probed.clone());
        std::sync::Arc::new(move |p: &str| {
            let leaf = lcc_diag::span(lcc_diag::Subsystem::Probe, "probe_file", lcc_diag::Class::Leaf, &[]);
            let r = probe(p);
            leaf.done(&r);
            let mine = probed.fetch_add(1, Relaxed) + 1;
            if let Some(top) = top.upgrade() {
                top.note("done", lcc_diag::Val::U64(mine as u64));
            }
            r
        })
    };
    #[cfg(not(target_arch = "wasm32"))]
    let out = probe_scheduled(crate::io_sched::IoContext::global(), &probe, paths, workers(paths.len()), done, cancel);
    // (no threads: one file after another, R10)
    #[cfg(target_arch = "wasm32")]
    let out = paths
        .iter()
        .map(|p| {
            if cancel.load(Relaxed) {
                return Err(ProbeError::from(String::from("cancelled")));
            }
            let r = probe(p).map_err(ProbeError::from);
            done.fetch_add(1, Relaxed);
            r
        })
        .collect();
    drop(probe);
    let probed = probed.load(Relaxed);
    // (a job ending just now may hold the span for a moment; it then ends when that job lets go, `abandoned`)
    if let Ok(mut span) = std::sync::Arc::try_unwrap(span) {
        span.set("done", lcc_diag::Val::U64(probed as u64));
        span.finish(if probed >= paths.len() {
            lcc_diag::Outcome::Ok
        } else if cancel.load(Relaxed) {
            lcc_diag::Outcome::Cancelled
        } else {
            lcc_diag::Outcome::Failed
        });
    }
    out
}

/// What a session without file access knows of a file, which every import of it takes as its
/// probe: its format, from its extension.
pub(crate) fn unread_info(path: &str) -> ProbeInfo {
    ProbeInfo { format: Path::new(path).extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default(), ..Default::default() }
}

/// Whether a probe cached from an earlier scan still holds for the file at a path (a file-system
/// call on the file's volume).
pub(crate) type KeepCached = fn(&str, &ProbeInfo) -> bool;

/// An import's rule for a cached probe: kept only while its file is still there as it was (the
/// web's files are not std::fs files: kept as probed).
pub(crate) fn keep_import_probe(f: &str, info: &ProbeInfo) -> bool {
    cfg!(target_arch = "wasm32") || crate::files::probe_still_valid(f, info)
}

/// [`probe_all`] for files of which some carry a probe from an earlier scan (`cached`, by path):
/// such a file's check that the probe still holds (`keep`) runs as the file's own job, on its
/// volume's queue, and only a file that fails it is read again. So the calling thread (an
/// import's planning) makes no call to a source volume here, and a volume that hangs fails its
/// files "volume not responding" and lets cancel return, as for reads. Results in `paths` order;
/// `done` counts every file, the cached ones included.
pub(crate) fn probe_all_cached(
    probe: Option<&crate::media::FileProbe>,
    paths: &[String],
    cached: HashMap<String, ProbeInfo>,
    keep: KeepCached,
    done: &std::sync::atomic::AtomicUsize,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Vec<Result<ProbeInfo, ProbeError>> {
    if cached.is_empty() {
        return probe_all_typed(probe, paths, done, cancel);
    }
    // (no probe hook: no files are read, so a cached probe is reused as it is)
    let Some(probe) = probe.cloned() else {
        let mut cached = cached;
        let fresh = probe_all_typed(None, paths, done, cancel);
        return paths.iter().zip(fresh).map(|(p, f)| cached.remove(p).map(Ok).unwrap_or(f)).collect();
    };
    probe_all_typed(Some(&cached_probe(probe, cached, keep)), paths, done, cancel)
}

/// `probe`, but a path in `cached` whose probe still holds (`keep`, on the job's thread) gets it
/// back instead of being read.
pub(crate) fn cached_probe(probe: crate::media::FileProbe, cached: HashMap<String, ProbeInfo>, keep: KeepCached) -> crate::media::FileProbe {
    let cached = std::sync::Arc::new(std::sync::Mutex::new(cached));
    std::sync::Arc::new(move |p: &str| {
        // (taken, not cloned: a path listed twice is read for its second copy, as before)
        let info = cached.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(p);
        match info {
            Some(info) if keep(p, &info) => Ok(info),
            _ => probe(p),
        }
    })
}

/// [`probe_all`] through the I/O scheduler, with `workers` today's thread count (where its volumes
/// start before they are measured, not a cap): each outcome as
/// the string today's loops gave (files cancel left unreached: `"not probed"` where today's loop
/// ran threads, `"cancelled"` where it ran serially on one CPU), a drive that stopped responding
/// also typed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn probe_scheduled(
    ctx: &std::sync::Arc<crate::io_sched::IoContext>,
    probe: &crate::media::FileProbe,
    paths: &[String],
    workers: usize,
    done: &std::sync::atomic::AtomicUsize,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Vec<Result<ProbeInfo, ProbeError>> {
    let jobs = paths.iter().map(|p| probe_job(probe, p, None)).collect();
    let report = match crate::io_sched::run_jobs(ctx, jobs, workers, Result::is_ok, cancel, done) {
        Ok(r) => r,
        Err(e) => return paths.iter().map(|p| Err(refused_probe(p, e))).collect(),
    };
    let unreached = if workers > 1 { "not probed" } else { "cancelled" };
    report.outcomes.into_iter().zip(paths).map(|(o, p)| probe_outcome(o, p, unreached)).collect()
}

/// The I/O job that reads file `path` with `probe` (its volume's queue decides when). A probe a
/// preceding scan left (`cached`) is checked against the file's disk by the job itself, on that
/// queue ([`keep_import_probe`]), and comes back unread while it still holds.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn probe_job(probe: &crate::media::FileProbe, path: &str, cached: Option<ProbeInfo>) -> crate::io_sched::IoJob<Result<ProbeInfo, String>> {
    let (probe, read) = (probe.clone(), path.to_string());
    let run = move || match cached {
        Some(info) if keep_import_probe(&read, &info) => Ok(info),
        _ => probe(&read),
    };
    crate::io_sched::IoJob::read(path.to_string(), Box::new(run))
}

/// File `path`'s failure when the pool refused its read (several files submitted from inside a
/// file job: refused, never a wait for itself).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn refused_probe(path: &str, e: crate::io_sched::pool::SubmitError) -> ProbeError {
    ProbeError::from(format!("{path}: {e}"))
}

/// A stream of file reads (probes) linked to the caller's `cancel`, its volumes starting at today's
/// thread count,
/// keying paths with `mounts` (one list for all of a caller's streams) or a fresh list.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn probe_stream(
    ctx: &std::sync::Arc<crate::io_sched::IoContext>,
    mounts: Option<std::sync::Arc<lcc_catalog::folders::Mounts>>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> crate::io_sched::pool::Stream<Result<ProbeInfo, String>> {
    use crate::io_sched::pool::Stream;
    let stream = match mounts {
        Some(m) => Stream::with_mounts(ctx, workers(usize::MAX), Result::is_ok, m),
        None => Stream::open(ctx, workers(usize::MAX), Result::is_ok),
    };
    stream.with_cancel(cancel.clone())
}

/// A probe's outcome as the string today's loops gave (`unreached`: a file cancel left unreached),
/// a volume that stopped responding also typed.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn probe_outcome(o: crate::io_sched::JobOutcome<Result<ProbeInfo, String>>, p: &str, unreached: &str) -> Result<ProbeInfo, ProbeError> {
    use crate::io_sched::JobOutcome;
    match o {
        JobOutcome::Done(r) => r.map_err(ProbeError::from),
        JobOutcome::NotStarted => Err(ProbeError::from(unreached.to_string())),
        JobOutcome::Cancelled => Err(ProbeError::from(String::from("cancelled"))),
        JobOutcome::VolumeNotResponding { volume, .. } => Err(ProbeError {
            message: format!("{p}: volume not responding ({volume})"),
            why: Some(Interruption::VolumeNotResponding),
            volume: Some(volume.to_string()),
        }),
        JobOutcome::Panicked(m) => Err(ProbeError::from(format!("{p}: {m}"))),
        JobOutcome::SchedulerStopped => {
            Err(ProbeError { message: format!("{p}: not read: the I/O scheduler stopped"), why: Some(Interruption::SchedulerStopped), volume: None })
        }
    }
}

/// Copy `src` into `dir` as `name` (default: its own name), made unique with -1, -2…; returns the
/// new path. The copy is verified ([`crate::import_move::copy_new`]: a new file, synced and
/// checked against `probe_hash`, the content hash the probe computed — or compared byte for byte
/// with the source when there is none); a bad one is removed and the photo reported as failed.
fn copy_into(dir: &Path, src: &str, name: Option<&str>, probe_hash: Option<&str>) -> Result<String, String> {
    let name = name
        .map(str::to_string)
        .unwrap_or_else(|| Path::new(src).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "photo".into()));
    let expect = probe_hash.and_then(lcc_preview::Hash128::parse);
    crate::import_move::copy_new(Path::new(src), dir, &name, expect).map(|p| p.to_string_lossy().to_string())
}

/// What a [`scan`] needs from the session, so it can run on another thread (a folder on a network
/// share can take minutes to read).
pub struct ScanInput {
    probe: Option<crate::media::FileProbe>,
    skip: Option<PathBuf>,
    /// The library as it is now (photos are shared with the session, not copied): looked up for
    /// the files the scan finds ([`library_files`]) and the contents it probes
    /// ([`library_hashes`]), on the scan's thread.
    library: std::sync::Arc<lcc_catalog::Catalog>,
    waiting: Waiting,
    cache: HashMap<String, ProbeInfo>,
    /// Whether JPEGs beside raws are companions of the raw (issue #1692): the scan marks them
    /// ([`ImportCandidate::companion_of`]) so the review shows them attached to their raw.
    companions: bool,
}

/// The library's photos of `files`: path → (photo, its summary as a candidate that is there
/// already). One pass over the library, and a record only for a file that was found: a folder of
/// a hundred files in a library of millions costs a hundred records.
fn library_files(library: &lcc_catalog::Catalog, files: &[String]) -> HashMap<PathBuf, (PhotoId, ImportCandidate, Option<String>)> {
    let found: std::collections::HashSet<&Path> = files.iter().map(Path::new).collect();
    let mut by_path = HashMap::new();
    if found.is_empty() {
        return by_path;
    }
    for p in library.photos() {
        if let Source::File { path } = &p.source
            && found.contains(Path::new(path))
        {
            let c = ImportCandidate {
                path: path.clone(),
                format: p.format.clone(),
                kind: p.kind,
                width: p.width,
                height: p.height,
                file_size: p.file_size,
                captured: p.captured.clone(),
                // a file that was only browsed (Local) is not in the library: importing it promotes it
                // (a trashed browse record still counts as the path's)
                duplicate: (!p.local || p.deleted).then(|| "path".into()),
                existing: Some(p.id.0),
                local: p.local && !p.deleted,
                ..Default::default()
            };
            by_path.insert(PathBuf::from(path), (p.id, c, p.content_hash.clone()));
        }
    }
    by_path
}

/// Records that photo `id`, whose catalog key is `key`, has the content `key` stands for: the map
/// is keyed by the content (a Duplicate's `:dup<id>` key is the original's plus a suffix, and a
/// file's own hash is the plain one). Where several photos have the content, the one with the
/// plain key is kept, else the later one.
fn note_content<V>(by_hash: &mut HashMap<String, (bool, V)>, key: &str, value: V) {
    let base = crate::sync::base_hash(key);
    let plain = base.len() == key.len();
    match by_hash.get_mut(base) {
        Some((had_plain, _)) if *had_plain && !plain => {}
        Some(slot) => *slot = (plain, value),
        None => {
            by_hash.insert(base.to_string(), (plain, value));
        }
    }
}

/// [`note_content`] for the photo's file in its other form ([`Photo::other_content_hash`]), such as what it was before
/// the app wrote metadata into it: the card's file is still that, and is the same photo. A photo whose file has this
/// content now comes first, whichever is noted first.
fn note_earlier_content<V>(by_hash: &mut HashMap<String, (bool, V)>, key: &str, value: V) {
    by_hash.entry(crate::sync::base_hash(key).to_string()).or_insert((false, value));
}

/// Which photo of the library has each of the contents `hashes` (the later one where several
/// have it; a copy that was only browsed in Local isn't in the library), or had it before metadata was written into
/// its file. One pass over the library, and an entry only for a content that was asked about.
fn library_hashes<'a>(
    library: &lcc_catalog::Catalog,
    hashes: impl Iterator<Item = &'a str>,
    lib_dir: Option<&Path>,
    waiting: &std::collections::HashSet<PhotoId>,
) -> HashMap<String, PhotoId> {
    let wanted: std::collections::HashSet<&str> = hashes.collect();
    let mut by_hash = HashMap::new();
    if wanted.is_empty() {
        return HashMap::new();
    }
    let asked = |h: &&str| wanted.contains(crate::sync::base_hash(h));
    for p in library.photos().filter(|p| !p.local) {
        let earlier = p.other_content_hash();
        let (now, earlier) = (p.content_hash.as_deref().filter(asked), earlier.as_deref().filter(asked));
        // (one in Recently Deleted stays listed: the review says so, and the import's choice for those applies)
        if (now.is_none() && earlier.is_none()) || trashed_file_still_there(p, lib_dir) || (!p.deleted && awaits_original(p, waiting)) {
            continue;
        }
        if let Some(h) = now {
            note_content(&mut by_hash, h, p.id);
        }
        if let Some(h) = earlier {
            note_earlier_content(&mut by_hash, h, p.id);
        }
    }
    by_hash.into_iter().map(|(h, (_, id))| (h, id)).collect()
}

/// The photos that wait for their original, for the threads that work on a snapshot of the library: those device sync
/// lists here without having sent it ([`Session::waiting_for_original`]). Asked of the session once per scan or import.
pub(crate) type Waiting = std::sync::Arc<std::collections::HashSet<PhotoId>>;

/// Whether `p` doesn't hold its content because it waits for its original (`waiting`, a snapshot), so importing the
/// original gives it that file (`docs/sync.md` ▸ Importing the original).
fn awaits_original(p: &Photo, waiting: &std::collections::HashSet<PhotoId>) -> bool {
    waiting.contains(&p.id) && may_take_original(p)
}

/// Whether a photo device sync lists without its original can take an imported file as it: its file is known not to be
/// there. One that can't be looked at (no permission, a drive that doesn't answer) may well be.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn may_take_original(p: &Photo) -> bool {
    !p.local
        && p.copy_of.is_none()
        && !crate::remote::is_link_only(p)
        && matches!(&p.source, Source::File { path } if matches!(Path::new(path).try_exists(), Ok(false)))
}

/// (The web app has no device sync.)
#[cfg(target_arch = "wasm32")]
pub(crate) fn may_take_original(_: &Photo) -> bool {
    false
}

/// The names a file's bytes can match a waiting photo by.
fn original_keys(content: Option<&str>, sha1: Option<&str>) -> impl Iterator<Item = String> {
    content.map(|h| crate::sync::base_hash(h).to_string()).into_iter().chain(sha1.map(|h| format!("sha1:{h}")))
}

/// The photos of `waiting` an import with `opts` gives their original, by [`original_keys`]. Not where suspected
/// duplicates are imported: the file is asked for as a photo of its own then. One in Recently Deleted only where the
/// import restores.
fn waiting_originals<'a>(waiting: impl Iterator<Item = &'a std::sync::Arc<Photo>>, opts: &ImportOptions) -> HashMap<String, PhotoId> {
    let mut out = HashMap::new();
    for p in waiting.filter(|p| if p.deleted { opts.on_deleted == OnDeleted::Restore } else { !opts.import_duplicates }) {
        let earlier = p.other_content_hash();
        let keys = original_keys(p.content_hash.as_deref(), p.sha1.as_deref()).chain(original_keys(earlier.as_deref(), None));
        out.extend(keys.map(|k| (k, p.id)));
    }
    out
}

/// A photo in Recently Deleted whose file is still where the library had it, outside the
/// library's own folder (`lib_dir`), as a photo added where it was (issue #2016). It is a photo
/// of that file, not of every copy of its bytes: importing another file with the same content (a
/// copy on another disk) does not bring it back, and that file is imported as itself. A trashed
/// photo whose file is gone (moved, renamed) is still matched by content, and follows the file
/// ([`OnDeleted::Restore`]); so is one whose file is the library's own copy (Copy or Move), which
/// importing its source again brings back rather than copying a second time.
fn trashed_file_still_there(p: &Photo, lib_dir: Option<&Path>) -> bool {
    p.deleted && matches!(&p.source, Source::File { path } if trashed_file_at(path, None, lib_dir))
}

/// [`trashed_file_still_there`] for a trashed photo's file at `held`, given the file being imported
/// (`path`, when known: the very same file is not another one).
fn trashed_file_at(held: &str, path: Option<&str>, lib_dir: Option<&Path>) -> bool {
    !cfg!(target_arch = "wasm32")
        && path.is_none_or(|path| normalize_import_path(held) != normalize_import_path(path))
        && !lib_dir.is_some_and(|dir| Path::new(held).starts_with(dir))
        && Path::new(held).exists()
}

/// Progress and cancellation of a running [`scan_with`].
#[derive(Default)]
pub struct ScanProgress {
    /// Files to probe, set once the folders are expanded.
    pub total: std::sync::atomic::AtomicUsize,
    pub done: std::sync::atomic::AtomicUsize,
    /// Shared with the scan's row in the activity stack (its ✕ sets it).
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// The result of [`scan_with`]: the candidates, and the probes to keep for the import that follows.
#[derive(Default)]
pub struct ScanOutput {
    pub candidates: Vec<ImportCandidate>,
    pub probes: HashMap<String, ProbeInfo>,
    /// A folder walk stopped at a depth or entry bound: there may be more photos ([`Expansion`]).
    pub truncated: bool,
    /// Folders whose contents couldn't be listed.
    pub unreadable: usize,
    /// Files inside the folders that are not a supported photo type (XMP sidecars not counted).
    pub unsupported: usize,
}

impl ScanInput {
    pub fn new(s: &mut Session, paths: &[String]) -> (Self, Vec<String>) {
        let skip = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        // (no table of the library here: this is the session's thread, and the library may hold
        // millions of photos. The scan looks up what it finds)
        let library = std::sync::Arc::new(s.catalog.clone());
        let input = ScanInput {
            probe: s.media.file_probe.clone(),
            skip,
            library,
            waiting: s.waiting_for_original(),
            cache: std::mem::take(&mut s.import_probes),
            companions: s.raw_jpeg_companions(),
        };
        (input, paths.to_vec())
    }

    /// The folder a scan never enters (the library's own).
    pub(crate) fn skip(&self) -> Option<&Path> {
        self.skip.as_deref()
    }

    /// The library as the scan sees it (shared, for [`crate::sync`], which looks at the same one).
    pub(crate) fn library(&self) -> std::sync::Arc<lcc_catalog::Catalog> {
        std::sync::Arc::clone(&self.library)
    }
}

/// What browsing a folder (Local) has to read: the files of `files` the library has no photo at,
/// in the order the view will show them (see [`browse_order`]). Unlike [`scan_with`] nothing is
/// read, so the import that follows adds the photos batch by batch as it reads them, and the first
/// screen of a 3,000-raw wedding shows within a second instead of after every file was read
/// (measured on 2,933 EOS R5 C CR3s: 30.6 s to the first photo before).
pub fn browse_queue(input: &ScanInput, files: Vec<String>, sort: &lcc_catalog::Sort) -> Vec<String> {
    browse_candidates(input, files, sort).into_iter().filter(|c| c.duplicate.is_none() && !c.local).map(|c| c.path).collect()
}

/// Every file of `files` as a browse candidate, in the order the view will show them: those the
/// library has a photo at are its summaries of them, as [`scan_with`] gives (so a browse still
/// counts them as listed and doesn't forget their records), the rest are unread, for the import.
pub fn browse_candidates(input: &ScanInput, mut files: Vec<String>, sort: &lcc_catalog::Sort) -> Vec<ImportCandidate> {
    let known = library_files(&input.library, &files);
    browse_order(&mut files, sort);
    files
        .into_iter()
        .map(|path| match known.get(Path::new(&path)) {
            Some((_, c, _)) => c.clone(),
            None => ImportCandidate { path, ..Default::default() },
        })
        .collect()
}

/// Order `files` the way a view sorted by `sort` will show them, as far as the file system can
/// tell before the files are read: by modification time for the date sorts (a camera's file time
/// is its capture time, near enough to fill the first screen first), by name, or by size. Other
/// sorts keep the given order. Files whose time or size can't be read go last.
pub fn browse_order(files: &mut [String], sort: &lcc_catalog::Sort) {
    use lcc_catalog::SortKey;
    let asc = sort.ascending;
    match sort.key {
        SortKey::CaptureDate | SortKey::ImportDate | SortKey::EditDate => {
            let mut keyed: Vec<(Option<std::time::SystemTime>, String)> =
                files.iter().map(|f| (std::fs::metadata(f).and_then(|m| m.modified()).ok(), f.clone())).collect();
            keyed.sort_by(|a, b| match (a.0, b.0) {
                (Some(x), Some(y)) => if asc { x.cmp(&y) } else { y.cmp(&x) }.then_with(|| a.1.cmp(&b.1)),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.1.cmp(&b.1),
            });
            for (slot, (_, f)) in files.iter_mut().zip(keyed) {
                *slot = f;
            }
        }
        SortKey::FileName => {
            let name = |f: &String| Path::new(f).file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
            files.sort_by(|a, b| if asc { name(a).cmp(&name(b)) } else { name(b).cmp(&name(a)) });
        }
        SortKey::FileSize => {
            files.sort_by_cached_key(|f| std::fs::metadata(f).map(|m| m.len()).unwrap_or(0));
            if !asc {
                files.reverse();
            }
        }
        // Quality, AI Aesthetic: the files being browsed have no score yet (that is what a scan gives them)
        SortKey::Rating | SortKey::Random | SortKey::Custom | SortKey::Quality | SortKey::AiAesthetic => {}
    }
}

/// Find and probe what importing `paths` would add, marking duplicates (by path, or by content
/// against the library and earlier candidates). Nothing is added; the probes are kept for the
/// import that follows.
pub fn scan(s: &mut Session, paths: &[String]) -> Vec<ImportCandidate> {
    scan_report(s, paths).candidates
}

/// [`scan`] keeping what the walks left out. The probes are already kept in the session for the
/// import that follows, so `probes` of the output is empty.
pub fn scan_report(s: &mut Session, paths: &[String]) -> ScanOutput {
    let (input, paths) = ScanInput::new(s, paths);
    let mut out = scan_with(input, &paths, &ScanProgress::default());
    s.import_probes = std::mem::take(&mut out.probes);
    out
}

/// [`scan`] without the session, so it can run on a worker thread. Stops early (returning what it
/// has) when `progress.cancel` is set.
pub fn scan_with(input: ScanInput, paths: &[String], progress: &ScanProgress) -> ScanOutput {
    scan_with_subfolders(input, paths, progress, true)
}

/// [`scan_with`] with an option to include or exclude subfolders of directory paths.
pub fn scan_with_subfolders(input: ScanInput, paths: &[String], progress: &ScanProgress, subfolders: bool) -> ScanOutput {
    let expansion = expand_report_subfolders(paths, input.skip.as_deref(), crate::walk::Limits::default(), subfolders);
    let mut out = scan_files(input, expansion.files, progress);
    out.truncated = expansion.truncated;
    out.unreadable = expansion.unreadable;
    out.unsupported = expansion.unsupported;
    out
}

/// [`scan_with`] for files that were found already (`paths` expanded, [`expand`]). The walks'
/// diagnostics ([`ScanOutput::truncated`] and friends) are left empty: who expanded the paths has
/// them ([`expand_report`]).
pub(crate) fn scan_files(mut input: ScanInput, files: Vec<String>, progress: &ScanProgress) -> ScanOutput {
    use std::sync::atomic::Ordering::Relaxed;
    let by_path = library_files(&input.library, &files);
    // a browsed record without hashes (a browse hashes nothing, issue #2522) is read like a new file:
    // its content decides whether it is a duplicate
    let unhashed = |f: &String| by_path.get(Path::new(f)).is_some_and(|(_, c, h)| c.local && h.is_none());
    let todo: Vec<String> = files.iter().filter(|f| !by_path.contains_key(Path::new(f)) || unhashed(f)).cloned().collect();
    progress.total.store(todo.len(), Relaxed);
    // probes from a preceding `scan` are reused when the file is unchanged (same size and modification time);
    // (a file that can't be looked at counts as unchanged; one that can is reused only as it was, size and
    // modification time)
    let cached: HashMap<String, ProbeInfo> = todo.iter().filter_map(|f| input.cache.remove(f).map(|i| (f.clone(), i))).collect();
    let keep: KeepCached = |f, info| std::fs::metadata(f).is_err() || crate::files::probe_still_valid(f, info);
    progress.done.store(0, Relaxed);
    let probed = probe_all_cached(input.probe.as_ref(), &todo, cached, keep, &progress.done, &progress.cancel);
    crate::memory::release();
    let mut probes: HashMap<String, Result<ProbeInfo, String>> =
        todo.into_iter().zip(probed.into_iter().map(|r| r.map_err(ProbeError::into_message))).collect();
    // (who in the library has a content that was probed: asked once the probes are in)
    let probed_hashes = probes
        .values()
        .filter_map(|r| r.as_ref().ok())
        .filter_map(|info| info.content_hash.as_deref())
        // (and the browsed files the library has by path: they are offered unless it has the content too)
        .chain(by_path.values().filter(|(_, c, _)| c.local).filter_map(|(_, _, h)| h.as_deref()));
    let mut seen_hash: HashMap<String, Option<u64>> =
        library_hashes(&input.library, probed_hashes, input.skip.as_deref(), &input.waiting).into_iter().map(|(h, id)| (h, Some(id.0))).collect();
    let mut out = Vec::with_capacity(files.len());
    let mut kept = HashMap::new();
    for f in files {
        if let Some((id, c, hash)) = by_path.get(Path::new(&f)) {
            let mut c = c.clone();
            c.name = Path::new(&f).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| f.clone());
            // a browsed file the library has the content of (or an earlier file here promotes) is a duplicate
            // (the probe read here is kept for the import that follows, as a new file's is)
            let read = match probes.remove(&f) {
                Some(Ok(info)) if c.local && hash.is_none() => {
                    let h = info.content_hash.clone();
                    kept.insert(f.clone(), info);
                    h
                }
                _ => None,
            };
            if c.local
                && let Some(h) = hash.as_ref().or(read.as_ref())
            {
                match seen_hash.get(h) {
                    Some(existing) => {
                        c.duplicate = Some("content".into());
                        c.existing = *existing;
                    }
                    None => {
                        seen_hash.insert(h.clone(), Some(id.0));
                    }
                }
            }
            out.push(c);
            continue;
        }
        let name = Path::new(&f).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| f.clone());
        let mut c = ImportCandidate { path: f.clone(), name, ..Default::default() };
        match probes.remove(&f) {
            Some(Ok(info)) => {
                fill_from_probe(&mut c, &info);
                if let Some(h) = &info.content_hash {
                    match seen_hash.get(h) {
                        Some(existing) => {
                            c.duplicate = Some("content".into());
                            c.existing = *existing;
                        }
                        None => {
                            seen_hash.insert(h.clone(), None);
                        }
                    }
                }
                kept.insert(f, info);
            }
            // still being copied in: not listed now, found by a later scan (issue #123)
            Some(Err(e)) if lcc_catalog::incoming::is_still_being_written(&e) => continue,
            Some(Err(e)) => c.error = Some(e),
            None => c.error = Some("not probed".into()),
        }
        out.push(c);
    }
    // a JPEG with no raw beside it that the library holds as a raw's companion is a duplicate, as the import will find
    // it ([`HeldCompanions`], asked of the same files)
    if input.companions {
        let beside_a_raw = companion_plan(Some(&input.library), &out.iter().map(|c| c.path.clone()).collect::<Vec<_>>(), &Default::default());
        let mut held = HeldCompanions::of(&input.library);
        for c in &mut out {
            if c.error.is_none()
                && c.duplicate.is_none()
                && !c.local
                && is_jpeg_pair_name(&c.path)
                && !beside_a_raw.contains_key(&c.path)
                && let Some(raw) = held.holds(Path::new(&c.path), &progress.cancel)
            {
                c.duplicate = Some("content".into());
                c.existing = Some(raw.0);
            }
        }
    }
    if input.companions {
        mark_companions(&input.library, &mut out);
    }
    // (the walks' diagnostics are [`scan_with`]'s: these files were found already)
    ScanOutput { candidates: out, probes: kept, truncated: false, unreadable: 0, unsupported: 0 }
}

/// A candidate's facts from its probe.
fn fill_from_probe(c: &mut ImportCandidate, info: &ProbeInfo) {
    (c.format, c.kind, c.width, c.height, c.file_size) = (info.format.clone(), info.kind, info.width, info.height, info.file_size);
    // as the import will date it (a sidecar's date, when there is one, still wins there)
    c.captured = info.captured.clone().or_else(|| info.file_modified.clone());
    c.preview_only = info.preview_only.clone();
    if info.kind == MediaKind::Raw {
        c.camera = if info.meta.camera.trim().is_empty() { info.meta.camera_model.trim().to_string() } else { info.meta.camera.trim().to_string() };
        c.body = crate::profile_bodies::key_from(&info.meta.camera_model, &info.meta.camera, &info.meta.camera_serial, &c.name);
    }
}

/// The JPEGs beside raws (companions on, issue #1692): marked with the raw beside them, so the
/// review shows them attached to their raw instead of as photos of their own. One the library
/// already has stays a duplicate: it is its own photo there. Marked afresh each time: a raw found
/// to be a duplicate releases its JPEG.
pub fn mark_companions(library: &lcc_catalog::Catalog, candidates: &mut [ImportCandidate]) {
    let mut raws: HashMap<(String, String), String> = HashMap::new();
    for c in candidates.iter_mut() {
        c.companion_of = None;
        if (c.kind == MediaKind::Raw || is_raw_pair_name(&c.path))
            && let Some(path) = (c.error.is_none() && c.duplicate.is_none()).then(|| c.path.clone())
        {
            raws.insert(companion_key(&path), path);
        }
    }
    if raws.is_empty() {
        return;
    }
    for p in library.photos().filter(|p| !p.deleted && !p.local && p.copy_of.is_none()) {
        let Some(path) = crate::sidecar::file_path(p) else { continue };
        if is_raw_pair_name(path) || p.kind == MediaKind::Raw {
            raws.entry(companion_key(path)).or_insert(path.to_string());
        }
    }
    for c in candidates {
        if c.error.is_none()
            && c.duplicate.is_none()
            && is_jpeg_pair_name(&c.path)
            && let Some(raw) = raws.get(&companion_key(&c.path))
        {
            c.companion_of = Some(raw.clone());
        }
    }
}

pub fn import(s: &mut Session, paths: &[String], mode: ImportMode) -> crate::Result<ImportReport> {
    import_with(s, paths, &ImportOptions { mode, ..Default::default() })
}

/// Import files/folders with options (preset, keywords). See the module docs.
///
/// The file-system half ([`ImportJob::prepare`]: expanding folders, probing, reading sidecars,
/// copying / placing files) and the catalog half ([`commit_prepared`]) are separate so the app can
/// run the first on a worker thread; here both run in turn.
pub fn import_with(s: &mut Session, paths: &[String], opts: &ImportOptions) -> crate::Result<ImportReport> {
    let mut job = ImportJob::new(s, opts.clone())?;
    // The beforeImport hook asks on this thread (the session's): a relayed call would wait for
    // the very thread it is on. (The UI's import prepares on a worker instead, where the hook
    // stored on the job — `ImportJob::before_import` — is used.) A plug-in's own output
    // (`library.add`, `pluginHooks: false`) and a browsed folder are never asked.
    let mut scratch = None;
    let prepared = if opts.plugin_hooks && !opts.local {
        let (files, walked) = job.expand_reported(paths);
        let mut skipped = 0usize;
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let hooked = crate::cmd::plugins::before_import_files(s, files, job.hook_mode(), opts.attended, &cancel, &mut skipped);
        scratch = hooked.scratch;
        job.note_replaced(&hooked.replaced);
        let mut prepared = job.prepare_all(hooked.files, &cancel);
        prepared.skipped = walked;
        prepared.plugin_skipped += skipped;
        prepared.replaced = hooked.replaced;
        // a replacement that failed to import: the file the import found is imported instead
        let fell = prepared.take_failed_replacements();
        if !fell.is_empty() {
            job.fell_back(&fell);
            let retry = fell.iter().map(|f| f.original.clone()).collect();
            let mut more = job.without_hooks(|j| j.prepare_all(retry, &cancel));
            more.fell_back = fell;
            prepared.absorb(more);
        }
        prepared
    } else {
        job.prepare(paths, &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)))
    };
    // probes a scan left for files not imported now stay for a later import
    s.import_probes.extend(std::mem::take(&mut job.cache));
    let mut report = commit_prepared(s, &job.opts, &job.now, prepared)?;
    // (the scratch folder stays until the afterImport hooks have run: they may read from it)
    report.scratch = scratch;
    Ok(report)
}

/// Everything the file-system half of an import needs, detached from the session so it can run
/// on another thread (a network share or a card can take minutes). Built by [`ImportJob::new`];
/// [`ImportJob::prepare`] may be called for several batches in turn (renamed copies keep counting,
/// duplicates are found across batches); each batch is then [`commit_prepared`] on the session.
pub struct ImportJob {
    pub opts: ImportOptions,
    /// The mode in effect (Copy / Move become Add in a library without its own folder).
    mode: ImportMode,
    lib_dir: Option<PathBuf>,
    copy_root: Option<PathBuf>,
    /// The library as it was when the import was set up, until it is looked up
    /// ([`ImportJob::look_up_library`], with the first files): setting an import up is the
    /// session's thread, and a table of a library of millions of photos takes seconds. With it,
    /// whether a photo in Recently Deleted is passed over (an import that replaces such photos,
    /// as the options said when the import was set up).
    library: Option<(lcc_catalog::Catalog, bool)>,
    /// path → (photo, a Local browse record?)
    by_path: HashMap<String, (PhotoId, bool, Option<String>)>,
    /// content hash → the photo that has it (`None`: a file earlier in this import)
    by_hash: HashMap<String, Option<PhotoId>>,
    /// content hash → a photo in Recently Deleted that has it, and its file: a match only for a
    /// file of its own that is gone ([`ImportJob::content_holder`], issue #2016)
    trashed_hash: HashMap<String, (PhotoId, String)>,
    /// The photos that waited for their original when the import was set up.
    listed: Waiting,
    /// Those this import gives it ([`waiting_originals`]): they don't hold their content.
    waiting: HashMap<String, PhotoId>,
    probe: Option<crate::media::FileProbe>,
    file_bytes: Option<crate::merge::ByteReader>,
    /// Probes from a preceding scan (not read again).
    cache: HashMap<String, ProbeInfo>,
    naming: crate::sidecar::SidecarNaming,
    now: String,
    /// Whether JPEGs beside raws are companions of the raw (issue #1692): [`ImportOptions::companions`],
    /// resolved against the library's setting.
    companions: bool,
    /// The companion JPEGs a planned raw has claimed (their paths → the raw's, as found), so two
    /// raws sharing a stem don't both attach the same file. A raw that falls back
    /// ([`ImportJob::fell_back`]) gives its claim back.
    claimed_companions: HashMap<String, String>,
    /// The files of this import that carry a Local (browsed) record and follow or join it: they
    /// are never companions ([`companion_pairs`], [`ImportJob::claim_companion`]).
    following: std::collections::HashSet<String>,
    /// The library's file paths ([`normalize_import_path`]): a companion JPEG one of them points
    /// at is that record's own photo ([`ImportJob::claim_companion`]).
    library_paths: std::collections::HashSet<String>,
    /// The companion JPEGs the library held at the start, for [`ImportJob::plan_file`].
    held: HeldCompanions,
    /// One listing per folder of the raws planned so far: the JPEG files beside them
    /// ([`folder_jpegs`]), for [`ImportJob::claim_companion`]. `None`: not listable.
    folder_jpegs: HashMap<PathBuf, Option<Vec<(String, String)>>>,
    /// The companion pairing ([`companion_plan`]) of the whole import, computed once over every
    /// file, so a pair split across two batches of a streamed import still comes out as one photo.
    companion_plan: HashMap<String, CompanionOf>,
    /// Whether [`ImportJob::companion_plan`] was computed (the first file list is the whole one).
    companion_planned: bool,
    /// Next rename number; `None` once the final representable value has been reserved.
    seq: Option<usize>,
    /// Files found so far (folders expanded) and handled so far, for progress.
    pub total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// A plug-in's `beforeImport` hook (the UI builds one on the session's thread; the
    /// `library.import` command filters on the session's thread instead, leaving this `None`).
    pub before_import: Option<std::sync::Arc<crate::cmd::plugins::BeforeImportHook>>,
    /// Of those, the files that have to be read first (not probed by a preceding scan) and the
    /// ones read so far: the step before they are handled.
    pub read_total: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    pub read_done: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Files a plug-in's `beforeImport` hook put in the place of others: replacement → the file
    /// the import found. Sidecars and companion JPEGs are looked for beside the one found.
    originals: HashMap<String, String>,
    /// Every file of the import, for the `beforeImport` hook: none may stand in for another
    /// ([`crate::cmd::plugins::FoundFiles`]). `None`: each batch is all there is to go by.
    found_files: Option<crate::cmd::plugins::FoundFiles>,
    /// Called with each batch as the `beforeImport` hook would be (tests: a slow hook).
    #[cfg(test)]
    pub(crate) test_filter: Option<std::sync::Arc<dyn Fn(&[String]) + Send + Sync>>,
}

/// The outcome of [`ImportJob::prepare`] for one batch, in file order.
#[derive(Debug, Default)]
pub struct Prepared {
    pub scanned: usize,
    /// A Cancel left files of the batch undone (they have no item): the batch is not the whole of
    /// what was asked. A Cancel that came after the last file was prepared leaves this `false`.
    pub cut_short: bool,
    /// What [`ImportJob::prepare`]'s folder walk left out.
    pub skipped: Skipped,
    /// Files a plug-in's `beforeImport` hook told the import to skip.
    pub plugin_skipped: usize,
    /// The files of the batch a plug-in's `beforeImport` hook replaced.
    pub replaced: Vec<Replaced>,
    /// Replacements that failed to import ([`Prepared::take_failed_replacements`]): the file the
    /// import found is imported instead; a temporary one is deleted all the same.
    pub fallbacks: Vec<Replaced>,
    /// The files of the import prepared again as they are because their replacements failed
    /// (set on the batch that prepares them again): the report warns of each one imported
    /// ([`ImportWarningCode::ReplacementFailed`]) and its `afterImport` origin names the
    /// replacement.
    pub fell_back: Vec<FellBack>,
    /// The number the next file of the import gets for `{seq}` once this batch is planned: the highest
    /// number the import has assigned so far, plus one. A duplicate or a file that was never planned
    /// takes none; a file whose copy then failed keeps the number it was given. `None`: no number was
    /// assigned (no rename template, or an import that adds in place), or the last number is used.
    pub rename_next: Option<usize>,
    items: Vec<PreparedItem>,
}

/// The hashes an import's read of a file gave (its full probe's): what a browsed record a browse left
/// without them takes when it joins the library (issue #2522). Empty for a record that has them.
#[derive(Clone, Debug, Default)]
struct ReadHashes {
    content: Option<String>,
    sha1: Option<String>,
}

impl ReadHashes {
    fn of(info: &ProbeInfo) -> ReadHashes {
        ReadHashes { content: info.content_hash.clone(), sha1: info.sha1.clone() }
    }
}

#[derive(Debug)]
enum PreparedItem {
    /// A Local (browsed) record imported for real, with the hashes this import's read of its file gave
    /// when the browse left it without them (issue #2522).
    Promote(PhotoId, ReadHashes),
    Duplicate {
        path: String,
        existing: Option<PhotoId>,
        reason: &'static str,
        hash: Option<String>,
        /// The file's size, when this import read it.
        size: Option<u64>,
    },
    Failed(String, String),
    /// Failed for a reason outside the file (and its message).
    Interrupted(Box<Interrupted>, String),
    /// Still being copied in: left for a later scan.
    Copying(String),
    Kept(Kept),
    Ready(Box<ReadyFile>),
    /// A JPEG beside its raw (companions on, issue #1692): not a photo of its own. The report
    /// says so ([`ImportReport::companions`]); a raw already in the library is pointed at it.
    Companion {
        path: String,
        raw: CompanionOf,
    },
}

/// What a companion JPEG (issue #1692) belongs to, decided when a batch is planned.
#[derive(Clone, Debug)]
pub(crate) enum CompanionOf {
    /// A raw this import adds; matched to its record by the raw's own path at commit.
    Batch(String),
    /// A raw the library already has: its record gets the companion.
    Library(PhotoId),
}

#[derive(Debug)]
struct ReadyFile {
    path: String,
    stored: String,
    info: ProbeInfo,
    sidecar: Option<crate::sidecar::SidecarData>,
    /// The import read the XMP packet in the file itself: there is no sidecar beside it, which takes its place even when it
    /// can't be read.
    own_packet: bool,
    placed: Option<crate::import_move::Placed>,
    /// A Local (browsed) record whose file was copied or moved: the record follows the copy and
    /// joins the library, keeping its culling and edits, instead of a new photo being added.
    promote: Option<PhotoId>,
    /// Copy as DNG was asked for and not made: why (one of the `Dng…` codes).
    dng_not_made: Option<ImportWarningCode>,
    /// The companion JPEG the record points at (issue #1692): its path as the record holds it —
    /// the file itself when added where it is, the copy beside the raw's copy. `None`: none.
    companion: Option<String>,
    /// A Copy's companion that wasn't copied: (its source, why) — [`ImportReport::kept`]. The
    /// raw is imported all the same.
    companion_failed: Option<(String, String)>,
    /// The companion JPEG where the import found it (for [`ImportOrigin::companion`]).
    companion_from: Option<String>,
}

impl Prepared {
    /// Takes out the items of replacements a plug-in's `beforeImport` hook gave that failed to
    /// import (the plug-in's check passed, but reading or copying the file did not; a drive that
    /// stopped responding is not the file's fault and stays as it is): each moves to
    /// [`Prepared::fallbacks`], logged, and the files the import found come back, to be prepared
    /// as they are, with no plug-in asked again ([`ImportJob::without_hooks`], after
    /// [`ImportJob::fell_back`]). A companion JPEG of this batch paired with a replacement pairs
    /// with its original again.
    pub(crate) fn take_failed_replacements(&mut self) -> Vec<FellBack> {
        if self.replaced.is_empty() {
            return Vec::new();
        }
        let mut fell = Vec::new();
        let (replaced, fallbacks) = (&mut self.replaced, &mut self.fallbacks);
        self.items.retain(|it| {
            let PreparedItem::Failed(path, why) = it else { return true };
            let Some(at) = replaced.iter().position(|r| r.file == *path) else { return true };
            let r = replaced.remove(at);
            log::warn!(
                "import {}: a plug-in's replacement couldn't be imported ({why}: {}); the file itself is imported instead",
                r.original,
                r.file
            );
            fell.push(FellBack { original: r.original.clone(), replacement: r.file.clone(), why: why.clone() });
            fallbacks.push(r);
            false
        });
        for it in &mut self.items {
            if let PreparedItem::Companion { raw: CompanionOf::Batch(source), .. } = it
                && let Some(f) = fell.iter().find(|f| f.replacement == *source)
            {
                *source = f.original.clone();
            }
        }
        fell
    }

    /// Adds batch `more` (the same import's files prepared again) to this one.
    pub(crate) fn absorb(&mut self, more: Prepared) {
        self.cut_short |= more.cut_short;
        self.plugin_skipped = self.plugin_skipped.saturating_add(more.plugin_skipped);
        self.replaced.extend(more.replaced);
        self.fallbacks.extend(more.fallbacks);
        self.fell_back.extend(more.fell_back);
        self.rename_next = self.rename_next.max(more.rename_next);
        self.items.extend(more.items);
    }

    /// Undo what the batch did on disk that only a commit would make permanent: files placed by a
    /// Move (their sources were never touched). Copies stay, like copies of a failed commit.
    pub fn rollback(&self) {
        for it in &self.items {
            if let PreparedItem::Ready(r) = it
                && let Some(pl) = &r.placed
            {
                crate::import_move::rollback_logged(pl);
            }
        }
    }

    /// The files of the batch a watched folder should offer again when the library could not add
    /// the batch (its commit or save failed): those that were ready to come in, a companion JPEG
    /// of one, and those [`crate::cmd::library::retryable_files`] names in a report (still being
    /// copied in, kept out by a drive that stopped responding or the stopped file reader). Not the
    /// files that failed for their own reasons, were kept, or are duplicates: they would end the
    /// same way again.
    pub fn retry_if_not_added(&self) -> Vec<String> {
        let mut out = Vec::new();
        for it in &self.items {
            match it {
                PreparedItem::Ready(r) => out.push(r.path.clone()),
                PreparedItem::Copying(path) | PreparedItem::Companion { path, .. } => out.push(path.clone()),
                PreparedItem::Interrupted(i, _) if matches!(i.why, Interruption::VolumeNotResponding | Interruption::SchedulerStopped) => {
                    out.push(i.path.clone());
                }
                PreparedItem::Interrupted(..)
                | PreparedItem::Promote(..)
                | PreparedItem::Duplicate { .. }
                | PreparedItem::Failed(..)
                | PreparedItem::Kept(_) => {}
            }
        }
        out
    }

    /// Entries in the batch (after expanding folders).
    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Recheck Add-only entries against the owner catalog immediately before commit.
    /// Preparation may have run while another import added the same path or content.
    pub fn revalidate_add(&mut self, s: &Session) {
        let lib_dir = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        let mut paths = HashMap::new();
        let mut hashes: HashMap<String, (bool, PhotoId)> = HashMap::new();
        // photos in Recently Deleted, by content: one whose file is still there is not a copy of it
        let mut trashed: HashMap<String, (bool, (PhotoId, &str))> = HashMap::new();
        // (only a photo with the content of a file of this batch is looked at for its own file)
        let asked: std::collections::HashSet<&str> = self
            .items
            .iter()
            .filter_map(|it| if let PreparedItem::Ready(r) = it { r.info.content_hash.as_deref() } else { None })
            .map(crate::sync::base_hash)
            .collect();
        for photo in s.catalog.photos() {
            if let Source::File { path } = &photo.source {
                paths.insert(normalize_import_path(path), photo.id);
            }
            if photo.content_hash.as_deref().is_some_and(|h| asked.contains(crate::sync::base_hash(h))) && s.awaits_original(photo.id) {
                continue;
            }
            match (&photo.content_hash, &photo.source) {
                (Some(hash), Source::File { path }) if photo.deleted => note_content(&mut trashed, hash, (photo.id, path.as_str())),
                (Some(hash), _) => note_content(&mut hashes, hash, photo.id),
                _ => {}
            }
            if let Some(earlier) = photo.other_content_hash() {
                match &photo.source {
                    Source::File { path } if photo.deleted => note_earlier_content(&mut trashed, &earlier, (photo.id, path.as_str())),
                    _ => note_earlier_content(&mut hashes, &earlier, photo.id),
                }
            }
        }
        let mut items = Vec::with_capacity(self.items.len());
        for item in std::mem::take(&mut self.items) {
            let PreparedItem::Ready(ready) = item else {
                items.push(item);
                continue;
            };
            let ReadyFile { path, stored, info, sidecar, own_packet, placed, promote, dng_not_made, companion, companion_failed, companion_from } =
                *ready;
            let existing_path = paths.get(&normalize_import_path(&stored)).copied().or_else(|| paths.get(&normalize_import_path(&path)).copied());
            let existing_hash = info.content_hash.as_ref().and_then(|hash| {
                let base = crate::sync::base_hash(hash);
                hashes.get(base).map(|(_, id)| *id).or_else(|| {
                    trashed.get(base).filter(|(_, (_, held))| !trashed_file_at(held, Some(&path), lib_dir.as_deref())).map(|(_, (id, _))| *id)
                })
            });
            if let Some(existing) = existing_path.or(existing_hash) {
                if let Some(placed) = &placed {
                    crate::import_move::rollback_logged(placed);
                }
                items.push(PreparedItem::Duplicate {
                    path,
                    existing: Some(existing),
                    reason: if existing_path.is_some() { "path" } else { "content" },
                    hash: info.content_hash,
                    size: Some(info.file_size),
                });
            } else {
                items.push(PreparedItem::Ready(Box::new(ReadyFile {
                    path,
                    stored,
                    info,
                    sidecar,
                    own_packet,
                    placed,
                    promote,
                    dng_not_made,
                    companion,
                    companion_failed,
                    companion_from,
                })));
            }
        }
        self.items = items;
    }
}

/// Why `name` can't be an import's subfolder ([`ImportOptions::subfolder`]), if it can't: it is one
/// folder name, not a path.
pub fn subfolder_error(name: &str) -> Option<String> {
    let n = name.trim();
    if n.is_empty() {
        return Some(lcc_brand::msgid("the subfolder has no name").into());
    }
    if n.contains(['/', '\\']) {
        return Some(lcc_brand::msgid("the subfolder is one folder name (for more levels, choose Folders ▸ Custom…)").into());
    }
    if matches!(n, "." | "..") || subfolder_name(Some(n)).is_none() {
        return Some(lcc_brand::msgid("the subfolder needs a name a folder can have").into());
    }
    None
}

/// The folder an import's subfolder `name` makes ([`ImportOptions::subfolder`]): what the Import
/// window's example shows. `None`: a name with nothing left.
pub fn subfolder_folder(name: &str) -> Option<String> {
    subfolder_name(Some(name))
}

/// The folder an import's subfolder `name` makes: trimmed and made a safe folder name (as a folder
/// template's levels are); `None` for no subfolder, or a name with nothing left.
fn subfolder_name(name: Option<&str>) -> Option<String> {
    let n = name.map(str::trim).filter(|n| !n.is_empty())?;
    let safe = crate::rename::portable_name(n, '-');
    let safe = safe.trim_matches(['.', ' ']);
    (!safe.is_empty() && safe != "..").then(|| safe.to_string())
}

fn normalize_import_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    if cfg!(windows) { path.to_lowercase() } else { path }
}

impl ImportJob {
    /// Snapshot what an import with `opts` needs from the session (no file-system calls). Takes
    /// the probes a preceding scan left ([`Session::import_probes`]).
    pub fn new(s: &mut Session, opts: ImportOptions) -> crate::Result<Self> {
        // a recipe is checked before any file is read or placed, not when the photos are committed
        crate::cmd::check_recipe(&opts.recipe).map_err(|e| crate::cmd::bad("library.import", e))?;
        let mode = opts.mode;
        // Only a library on disk has an `Originals/` folder. The browser build keeps the bytes of
        // every added file in its own storage already, so "copy" there means "add".
        let transfer = matches!(mode, ImportMode::Copy | ImportMode::Move);
        let mode = if transfer && s.library.as_ref().is_some_and(|l| !l.on_disk) { ImportMode::Add } else { mode };
        if mode == ImportMode::Move && opts.local {
            return Err(crate::EngineError::Other(lcc_brand::msgid("browsing a folder never moves its files").into()));
        }
        let lib_dir = s.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.clone());
        // where copies go: the chosen folder, else the library's Originals/
        let copy_root = opts
            .destination
            .as_deref()
            .filter(|d| !d.trim().is_empty())
            .map(std::path::PathBuf::from)
            .or_else(|| lib_dir.as_ref().map(|l| l.join("Originals")))
            .map(|root| match subfolder_name(opts.subfolder.as_deref()) {
                Some(sub) => root.join(sub),
                None => root,
            });
        if matches!(mode, ImportMode::Copy | ImportMode::Move) && copy_root.is_none() {
            return Err(crate::EngineError::Other(lcc_brand::msgid("copying or moving needs a destination folder or an open catalog").into()));
        }
        let fresh = opts.on_deleted == OnDeleted::Fresh;
        if !opts.local {
            s.sync_read_for_import();
        }
        // browsing a folder shows its files (Local records for every one of them): no companions
        // there, the pairing is for what joins the library
        let companions = !opts.local && opts.companions.unwrap_or_else(|| s.raw_jpeg_companions());
        // browsing describes files from their headers and hashes nothing (issue #2522): the import
        // that takes them reads them again ([`ImportJob::known`])
        let probe = if opts.local { s.media.browse_probe.clone().or_else(|| s.media.file_probe.clone()) } else { s.media.file_probe.clone() };
        Ok(ImportJob {
            seq: Some(opts.rename_start.max(1)),
            opts,
            mode,
            lib_dir,
            copy_root,
            library: Some((s.catalog.clone(), fresh)),
            by_path: HashMap::new(),
            by_hash: HashMap::new(),
            trashed_hash: HashMap::new(),
            listed: s.waiting_for_original(),
            waiting: HashMap::new(),
            probe,
            file_bytes: s.media.file_bytes.clone(),
            cache: std::mem::take(&mut s.import_probes),
            naming: s.xmp.naming,
            now: (s.clock)(),
            companions,
            claimed_companions: Default::default(),
            following: Default::default(),
            library_paths: Default::default(),
            held: Default::default(),
            folder_jpegs: Default::default(),
            companion_plan: Default::default(),
            companion_planned: false,
            total: Default::default(),
            done: Default::default(),
            before_import: None,
            read_total: Default::default(),
            read_done: Default::default(),
            originals: Default::default(),
            found_files: None,
            #[cfg(test)]
            test_filter: None,
        })
    }

    /// The file-system half of importing `paths`: expand folders, skip known paths, probe, skip
    /// duplicates by content, read sidecars, copy or place (Move) the files — several at once,
    /// with the names and outcomes of one after another. Nothing in the catalog changes. Stops
    /// before the next file once `cancel` is set. One batch of every file, as [`import_with`]
    /// prepares it ([`ImportJob::prepare_all`]).
    pub fn prepare(&mut self, paths: &[String], cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Prepared {
        let found = self.expand_report(paths);
        self.note_found_files(&found.files);
        let mut prepared = self.prepare_all(found.files, cancel);
        prepared.skipped = Skipped { unreadable: found.unreadable, unsupported: found.unsupported };
        prepared
    }

    /// Expand `paths` (folders recursively, the library's own folder skipped) into the files an
    /// import would handle; counted in [`ImportJob::total`].
    pub fn expand(&self, paths: &[String]) -> Vec<String> {
        self.expand_report(paths).files
    }

    /// [`ImportJob::expand`], with what the folder walk left out (for a caller that prepares the
    /// files itself, as the `library.import` command does to ask the `beforeImport` hook).
    pub fn expand_reported(&self, paths: &[String]) -> (Vec<String>, Skipped) {
        let found = self.expand_report(paths);
        (found.files, Skipped { unreadable: found.unreadable, unsupported: found.unsupported })
    }

    /// [`ImportJob::expand`], with what the folder walk left out.
    fn expand_report(&self, paths: &[String]) -> Expansion {
        let found = expand_report(paths, self.lib_dir.as_deref(), crate::walk::Limits::default());
        self.total.fetch_add(found.files.len(), std::sync::atomic::Ordering::Relaxed);
        found
    }

    /// Whether `path` is copied or moved into the destination (else it is added where it is).
    fn transfers(&self, path: &str) -> bool {
        matches!(self.mode, ImportMode::Copy | ImportMode::Move)
            && self.copy_root.as_ref().is_some_and(|root| {
                !crate::import_move::inside(Path::new(path), root)
                    && !self.lib_dir.as_ref().is_some_and(|l| crate::import_move::inside(Path::new(path), l))
            })
    }

    /// What the plug-ins' `beforeImport` hooks are told of this import: its mode in effect, and
    /// whether it copies the files it reads.
    pub fn hook_mode(&self) -> HookMode {
        let name = match self.mode {
            ImportMode::Add => "add",
            ImportMode::Copy => "copy",
            ImportMode::Move => "move",
        };
        HookMode { name, copies: !matches!(self.mode, ImportMode::Add) && self.copy_root.is_some() }
    }

    /// Notes files a plug-in's `beforeImport` hook replaced ([`ImportJob::found`]).
    pub(crate) fn note_replaced(&mut self, replaced: &[Replaced]) {
        self.originals.extend(replaced.iter().map(|r| (r.file.clone(), r.original.clone())));
    }

    /// The file the import found for `path`: the original a plug-in's replacement stands for, or
    /// `path` itself. Its XMP sidecars and companion JPEG are beside it, never beside a replacement
    /// (which may be in a scratch folder).
    pub(crate) fn found<'a>(&'a self, path: &'a str) -> &'a str {
        self.originals.get(path).map_or(path, String::as_str)
    }

    /// [`ImportJob::found`] of each of `paths`.
    pub(crate) fn found_all(&self, paths: &[String]) -> Vec<String> {
        paths.iter().map(|p| self.found(p).to_string()).collect()
    }

    /// Replacements that failed to import ([`Prepared::take_failed_replacements`]) stand for
    /// nothing any more: their originals are prepared again as they are, so the companion JPEG a
    /// replacement claimed goes back to be claimed by its original, and a pairing made with the
    /// replacement is the original's.
    pub(crate) fn fell_back(&mut self, fell: &[FellBack]) {
        for f in fell {
            self.originals.remove(&f.replacement);
            self.claimed_companions.retain(|_, raw| *raw != f.original && *raw != f.replacement);
            for raw in self.companion_plan.values_mut() {
                if let CompanionOf::Batch(source) = raw
                    && *source == f.replacement
                {
                    *source = f.original.clone();
                }
            }
        }
    }

    /// Notes every file of the import ([`ImportJob::found_files`]) once, with the first list that
    /// is the whole of it.
    pub(crate) fn note_found_files(&mut self, files: &[String]) {
        if self.found_files.is_none() && self.before_import.is_some() {
            self.found_files = Some(crate::cmd::plugins::FoundFiles::new(files));
        }
    }

    /// Runs `f` with no `beforeImport` hook: the files whose replacements failed to import are
    /// prepared again as they are ([`Prepared::take_failed_replacements`]), nobody asked again.
    pub(crate) fn without_hooks<T>(&mut self, f: impl FnOnce(&mut ImportJob) -> T) -> T {
        let hook = self.before_import.take();
        let out = f(self);
        self.before_import = hook;
        out
    }

    /// When the import started ([`Session::clock`]), for [`commit_prepared`].
    pub fn now(&self) -> &str {
        &self.now
    }

    /// The number the next file would get for `{seq}`: one above the highest assigned so far.
    /// `None` while none has been assigned (no rename template or one without `{seq}`, an import that
    /// adds in place, or only duplicates so far) and once the last representable number is used.
    pub(crate) fn rename_next(&self) -> Option<usize> {
        // (every renamed file counts `seq` up, but only a template with `{seq}` writes it)
        if !self.opts.rename.as_deref().is_some_and(crate::rename::uses_seq) {
            return None;
        }
        self.seq.filter(|n| *n > self.opts.rename_start.max(1))
    }

    /// What the library held when the import was set up, by path and by content: made once, with
    /// the first files (on the thread that prepares them), from the library as it was then. The
    /// snapshot comes back: the files the import is adding are ranked against it for the ownership
    /// of the shared stem sidecars they read ([`crate::sidecar::ImportStems`]).
    fn look_up_library(&mut self) -> Option<lcc_catalog::Catalog> {
        let (library, fresh) = self.library.take()?;
        let mut by_hash = HashMap::new();
        let mut trashed = HashMap::new();
        if !self.opts.local {
            let listed = self.listed.iter().filter_map(|id| library.photo(*id)).filter(|p| may_take_original(p));
            self.waiting = waiting_originals(listed, &self.opts);
        }
        let waits: std::collections::HashSet<PhotoId> = self.waiting.values().copied().collect();
        for p in library.photos() {
            // a trashed photo is replaced by a fresh import, so it doesn't count as a duplicate
            if p.deleted && fresh {
                continue;
            }
            if let Source::File { path } = &p.source {
                // companions on: a file a record already points at is its own photo, never a
                // raw's companion ([`ImportJob::claim_companion`])
                if self.companions {
                    self.library_paths.insert(normalize_import_path(path));
                }
                self.by_path.insert(path.clone(), (p.id, p.local, p.content_hash.clone()));
            }
            // importing suspected duplicates: only a trashed photo's content still matches
            // (and a copy that was only browsed in Local isn't in the library)
            if let Some(h) = &p.content_hash
                && !p.local
                && !waits.contains(&p.id)
                && (p.deleted || !self.opts.import_duplicates)
            {
                match &p.source {
                    Source::File { path } if p.deleted => note_content(&mut trashed, h, (p.id, path.clone())),
                    _ => note_content(&mut by_hash, h, Some(p.id)),
                }
                // (and what its file was before the app wrote metadata into it)
                if let Some(earlier) = p.other_content_hash() {
                    match &p.source {
                        Source::File { path } if p.deleted => note_earlier_content(&mut trashed, &earlier, (p.id, path.clone())),
                        _ => note_earlier_content(&mut by_hash, &earlier, Some(p.id)),
                    }
                }
            }
        }
        self.by_hash.extend(by_hash.into_iter().map(|(h, (_, id))| (h, id)));
        self.trashed_hash.extend(trashed.into_iter().map(|(h, (_, held))| (h, held)));
        if self.companions && !self.opts.import_duplicates && !self.opts.import_held_companions {
            self.held = HeldCompanions::of(&library);
        }
        Some(library)
    }

    /// [`ImportJob::prepare_files`] over every file at once, as one batch (one call's items), with
    /// the copies of several cards or drives run side by side as they are planned (I/O spec §5.6;
    /// the browser build: [`ImportJob::prepare_files`] itself).
    fn prepare_all(&mut self, files: Vec<String>, cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Prepared {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.prepare_whole(crate::io_sched::IoContext::global(), files, cancel)
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.prepare_files(files, cancel)
        }
    }

    /// [`ImportJob::prepare`] for files [`ImportJob::expand`] returned.
    pub fn prepare_files(&mut self, files: Vec<String>, cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> Prepared {
        use std::sync::atomic::Ordering::Relaxed;
        // the library as it was, kept for the ownership of the shared stem sidecars below
        let library = self.look_up_library();
        let (files, mut out) = self.filter_batch(files, cancel);
        let mut todo = Vec::new();
        // browsed (Local) records whose files are copied or moved: the record follows its file
        let mut follow: HashMap<String, PhotoId> = HashMap::new();
        for f in files {
            match self.sort_file(f, &mut follow) {
                Sorted::Item(it) => out.items.push(it),
                Sorted::Todo(f) => todo.push(f),
            }
        }

        // files a preceding scan already probed are not read again (a network share is slow to read),
        // as long as they are still there, as they were: a file gone or changed since is probed again
        let cached = self.take_cached(&todo);
        // Reading the files is the slow part of adding them where they are: it is counted on its
        // own, and `cancel` stops it too (a large library takes long enough to want both). A file
        // with a cached probe counts too: checking it is a round trip to its disk.
        self.read_total.fetch_add(todo.len(), Relaxed);
        let probed = probe_all_cached(self.probe.as_ref(), &todo, cached, keep_import_probe, &self.read_done, cancel);
        crate::memory::release();
        // (each replacement as the file it stands for: its sidecars are beside that one)
        let stems = import_stems(library.as_ref(), &self.found_all(&todo), &probed);
        // the JPEGs beside raws (companions on, issue #1692): not photos of their own, skipped
        // here. The pairing is the whole import's ([`ImportJob::companion_plan`], computed once by
        // the streamed planner, or over this call's files when this call is the whole import)
        if !self.companion_planned {
            self.companion_plan = if self.companions { companion_plan(library.as_ref(), &todo, &self.originals) } else { Default::default() };
            self.companion_planned = true;
        }
        // Files are planned one by one, in order (duplicates, sidecars, names, folders); their
        // copies or moves — the slow part, reading and writing every byte and verifying it — are
        // collected and run on several threads (issue #367), then their outcomes take their places.
        let mut plan = Plan::default();
        // sidecar names are answered from one listing per folder (round trips cost on a network share)
        let mut listing = crate::sidecar::FolderListing::default();
        for (path, info) in todo.into_iter().zip(probed) {
            if cancel.load(Relaxed) {
                out.cut_short = true;
                break;
            }
            // a JPEG beside its raw: the report says so, and the raw already in the library is
            // pointed at it (a raw this import adds claims it when it is planned). Not one: a
            // file the library has a photo at (a duplicate here), or one with a Local record
            if !self.by_path.contains_key(&path)
                && !self.following.contains(&path)
                && let Some(raw) = self.companion_plan.get(&path)
            {
                self.done.fetch_add(1, Relaxed);
                out.items.push(PreparedItem::Companion { path, raw: raw.clone() });
                continue;
            }
            let info = match info {
                Ok(i) => i,
                Err(e) => {
                    plan.slots.push(Slot::Item(self.probe_failed(path, e)));
                    continue;
                }
            };
            let promote = follow.get(&path).copied();
            // a copy of a file whose transfer is still pending: a duplicate only if that one succeeds
            if !self.opts.local
                && let Some(h) = &info.content_hash
                && plan.transfers.iter().any(|t| t.info.content_hash.as_ref() == Some(h))
            {
                self.run_plan(&mut plan, &mut out, cancel);
                if cancel.load(Relaxed) {
                    out.cut_short = true;
                    break;
                }
            }
            let Planned { kept, next } = self.plan_file(path, info, promote, &stems, &mut listing, cancel);
            match next {
                Next::Transfer(t) => {
                    // the name this file gets depends on what a pending transfer of a like-named
                    // file into the same folder ends up with: that one goes first
                    if plan.transfers.iter().any(|p| p.family == t.family) {
                        self.run_plan(&mut plan, &mut out, cancel);
                        if cancel.load(Relaxed) {
                            out.cut_short = true;
                            break;
                        }
                    }
                    plan.slots.extend(kept.map(Slot::Item));
                    plan.slots.push(Slot::Transfer);
                    plan.transfers.push(*t);
                }
                Next::Item(it) => {
                    plan.slots.extend(kept.map(Slot::Item));
                    plan.slots.push(Slot::Item(it));
                }
            }
        }
        self.run_plan(&mut plan, &mut out, cancel);
        out.rename_next = self.rename_next();
        // (`cut_short` says whether a Cancel stopped a file from being prepared: the flag itself may
        // have been set after the last one was)
        out
    }

    /// [`ImportJob::prepare_files`] per [`batch_size`] files, in order, each batch handed to `emit`
    /// (`false`: nobody takes them any more). The browser build has no threads: one batch after
    /// another (elsewhere the reads and copies of several volumes run at once, `import/stream.rs`).
    #[cfg(target_arch = "wasm32")]
    pub fn prepare_stream(
        &mut self,
        files: Vec<String>,
        cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
        mut emit: impl FnMut(Prepared) -> bool,
    ) {
        self.note_found_files(&files);
        // the files whose replacements failed to import, prepared as they are at the end
        let mut fell = Vec::new();
        for chunk in files.chunks(batch_size()) {
            if cancel.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let mut prepared = self.prepare_files(chunk.to_vec(), cancel);
            let more = prepared.take_failed_replacements();
            self.fell_back(&more);
            fell.extend(more);
            if !emit(prepared) {
                return;
            }
        }
        if !fell.is_empty() && !cancel.load(std::sync::atomic::Ordering::Relaxed) {
            let retry = fell.iter().map(|f| f.original.clone()).collect();
            let mut prepared = self.without_hooks(|j| j.prepare_files(retry, cancel));
            prepared.fell_back = fell;
            emit(prepared);
        }
    }

    /// A batch through the plug-ins' `beforeImport` hook: skipped files never reach the batch (they
    /// were counted as found, so they are counted as done), a replacement goes through every check
    /// that follows. The batch's files and its (still empty) outcome.
    fn filter_batch(&mut self, mut files: Vec<String>, cancel: &std::sync::atomic::AtomicBool) -> (Vec<String>, Prepared) {
        let scanned = files.len();
        let mut plugin_skipped = 0usize;
        let mut replaced = Vec::new();
        #[cfg(test)]
        if let Some(f) = &self.test_filter {
            f(&files);
        }
        if let Some(hook) = &self.before_import {
            (files, replaced) = hook.filter(files, self.found_files.as_ref(), self.hook_mode(), cancel, &mut plugin_skipped);
            // (one standing in for a file of an earlier batch already: this one is imported as it is)
            replaced.retain(|r| {
                let Some(earlier) = self.originals.get(&r.file) else { return true };
                log::warn!("beforeImport {}: {} already stands in for {earlier}; the file itself is imported", r.original, r.file);
                if let Some(f) = files.iter_mut().find(|f| **f == r.file) {
                    f.clone_from(&r.original);
                }
                false
            });
            self.done.fetch_add(plugin_skipped, std::sync::atomic::Ordering::Relaxed);
            self.note_replaced(&replaced);
        }
        (files, Prepared { scanned, plugin_skipped, replaced, ..Default::default() })
    }

    /// What the library knows of file `f` before it is read: the one classification that
    /// [`ImportJob::sort_file`] acts on and the guesses ahead of planning
    /// ([`ImportJob::promote_hash`], [`ImportJob::may_read`]) read.
    fn known(&self, f: &str) -> Known<&str> {
        match self.by_path.get(f) {
            None => Known::New,
            // a browsed record whose file may be a waiting photo's original is read, not joined as it is
            Some((id, true, Some(hash))) if !self.opts.local && self.waiting.contains_key(crate::sync::base_hash(hash)) => {
                Known::Follows { id: *id, hash: Some(hash.as_str()) }
            }
            Some((id, true, hash)) if !self.opts.local && self.transfers(f) => Known::Follows { id: *id, hash: hash.as_deref() },
            // browsed without hashes (issue #2522): read like a file that is copied, the record
            // following it where it is, so the duplicate check and the record get its hashes
            Some((id, true, None)) if !self.opts.local => Known::Follows { id: *id, hash: None },
            Some((id, true, hash)) if !self.opts.local => Known::Joins { id: *id, hash: hash.as_deref() },
            Some((id, _, _)) => Known::Library(*id),
        }
    }

    /// The content hash a file is checked against before it is read: a browsed (Local) record
    /// that joins the library where it is (no transfer) is a duplicate if a library photo, or a
    /// file earlier in this import, has its content ([`ImportJob::sort_file`]).
    #[cfg(not(target_arch = "wasm32"))]
    fn promote_hash(&self, f: &str) -> Option<&str> {
        match self.known(f) {
            Known::Joins { hash, .. } => hash,
            _ => None,
        }
    }

    /// Whether `f` may have to be read ([`ImportJob::sort_file`] would make it a file to do) and
    /// the scan left no probe of it: a guess made ahead of planning (only planning decides).
    #[cfg(not(target_arch = "wasm32"))]
    fn may_read(&self, f: &str) -> bool {
        matches!(self.known(f), Known::New | Known::Follows { .. }) && !self.cache.contains_key(f)
    }

    /// A file sorted before anything is read, as [`ImportJob::known`] classifies it: known to the
    /// library already (a duplicate by path), a browsed (Local) record that joins the library
    /// where it is, or a file to do (read, then planned). A browsed record whose file is copied
    /// or moved follows it (`follow`).
    fn sort_file(&mut self, f: String, follow: &mut HashMap<String, PhotoId>) -> Sorted {
        use std::sync::atomic::Ordering::Relaxed;
        // (owned: sorting the file changes what is known of it)
        match self.known(&f).owned() {
            Known::New => Sorted::Todo(f),
            Known::Follows { id, hash } => {
                self.by_path.insert(f.clone(), (id, false, hash));
                self.following.insert(f.clone());
                follow.insert(f.clone(), id);
                Sorted::Todo(f)
            }
            Known::Joins { id, hash } => {
                // a library photo with the same content comes first, and a file promoted earlier
                // (here or in a previous batch) counts as the library's from then on
                if let Some(h) = &hash {
                    if let Some(existing) = self.content_holder(h, &f) {
                        self.done.fetch_add(1, Relaxed);
                        return Sorted::Item(PreparedItem::Duplicate { path: f, existing, reason: "content", hash, size: None });
                    }
                    self.by_hash.insert(h.clone(), Some(id));
                }
                // a file that was only browsed (Local) joins the library when it is imported for real
                self.by_path.insert(f.clone(), (id, false, hash));
                self.following.insert(f);
                self.done.fetch_add(1, Relaxed);
                Sorted::Item(PreparedItem::Promote(id, ReadHashes::default()))
            }
            Known::Library(id) => {
                self.done.fetch_add(1, Relaxed);
                Sorted::Item(PreparedItem::Duplicate { path: f, existing: Some(id), reason: "path", hash: None, size: None })
            }
        }
    }

    /// Who already has the content `h` of the file at `path`: a library photo, or a file earlier in
    /// this import (`Some(None)`). A photo in Recently Deleted has it only while its own file is
    /// gone (the import is that file moved or renamed) or is this very file: with its file still
    /// where it was, another copy of the bytes is a file of its own (issue #2016).
    fn content_holder(&self, h: &str, path: &str) -> Option<Option<PhotoId>> {
        if let Some(existing) = self.by_hash.get(h) {
            return Some(*existing);
        }
        let (id, held) = self.trashed_hash.get(crate::sync::base_hash(h))?;
        (!trashed_file_at(held, Some(path), self.lib_dir.as_deref())).then_some(Some(*id))
    }

    /// The probes a preceding scan left for `todo`, by path, each taken once. Not checked here:
    /// whether one still holds ([`keep_import_probe`]) is asked of its file's disk by the file's
    /// own job, on its volume ([`probe_all_cached`]), never by planning.
    fn take_cached(&mut self, todo: &[String]) -> HashMap<String, ProbeInfo> {
        let local = self.opts.local;
        // a probe without hashes (a browse's, issue #2522) only serves another browse: an import
        // reads the file again, for its duplicate check, Copy's verification and the record
        todo.iter().filter_map(|f| self.cache.remove(f).filter(|i| local || i.content_hash.is_some()).map(|i| (f.clone(), i))).collect()
    }

    /// The item of a file whose probe failed, in its place: a cause outside the file (a volume
    /// that stopped responding, the stopped scheduler) is said as such ([`ProbeError::into_item`]),
    /// not as the file's own failure.
    fn probe_failed(&self, path: String, e: ProbeError) -> PreparedItem {
        self.done.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // still being copied in: skipped, and picked up by a later scan (issue #123)
        if lcc_catalog::incoming::is_still_being_written(&e.message) {
            log::info!("import: skipped {}", e.message);
            return PreparedItem::Copying(path);
        }
        log::warn!("import {path}: {}", e.message);
        e.into_item(path)
    }

    /// Plan one probed file, in order: a duplicate by content, or its sidecar read and, when it is
    /// copied or moved, its name (the rename sequence goes on) and folder chosen. A transfer
    /// comes back to run (after any pending one of its name family, and any pending one with its
    /// content hash before this was called: both forms of preparing see to that).
    fn plan_file(
        &mut self,
        path: String,
        mut info: ProbeInfo,
        promote: Option<PhotoId>,
        stems: &crate::sidecar::ImportStems,
        listing: &mut crate::sidecar::FolderListing,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Planned {
        use std::sync::atomic::Ordering::Relaxed;
        // the original of a waiting photo: planned as a new file (copied or moved as the import says), and the commit
        // gives it to that photo, so a browsed record of the file doesn't join
        let original = original_keys(info.content_hash.as_deref(), info.sha1.as_deref()).any(|k| self.waiting.contains_key(&k));
        let promote = promote.filter(|_| !original);
        if let Some(h) = &info.content_hash
            && !self.opts.local
            && let Some(existing) = self.content_holder(h, &path)
            // (the browsed record of this very file is not a duplicate of it)
            && !(promote.is_some() && existing == promote)
        {
            self.done.fetch_add(1, Relaxed);
            let (hash, size) = (Some(h.clone()), Some(info.file_size));
            return Planned::item(PreparedItem::Duplicate { path, existing, reason: "content", hash, size });
        }
        // a JPEG with no raw beside it (those with one never get here) that the library already holds as a raw's
        // companion (a Move stopped between the raw and its JPEG leaves one on the card): not a photo of its own, and
        // the file stays. (Cancelled mid-question it is planned on, and nothing is copied after a cancel.)
        if !self.by_path.contains_key(&path)
            && !self.following.contains(&path)
            && is_jpeg_pair_name(self.found(&path))
            && let Some(raw) = self.held.holds(Path::new(&path), cancel)
        {
            self.done.fetch_add(1, Relaxed);
            return Planned::item(PreparedItem::Duplicate { path, existing: Some(raw), reason: "companion", hash: None, size: None });
        }
        // the XMP sidecar (or the XMP embedded in a raw or a JPEG, as the probe found it), read before
        // copying: its capture time files and names the copy when the file itself has none. A sidecar
        // found keeps precedence even when it can't be read, as on a manual reread
        // (`sidecar::read_packet`): the embedded values don't apply (upstream #3607).
        let raw = info.kind == MediaKind::Raw;
        // a raw's companion JPEG (issue #1692): the file beside it with the same name, not becoming
        // a photo of this import and not taken by another raw of it. A Copy or Move carries it to
        // the raw's copy ([`run_transfer`]); added where it is, the record points at it directly.
        // (beside the file the import found: a plug-in's replacement may be in a scratch folder)
        let found = self.found(&path).to_string();
        let companion = if self.companions && (raw || is_raw_pair_name(&found)) { self.claim_companion(&found) } else { None };
        let beside = crate::sidecar::find_sidecar_for_import(stems, self.naming, &found, listing).filter(|_| !self.opts.ignore_xmp);
        let own_packet = beside.is_none() && !self.opts.ignore_xmp;
        let packet = match beside {
            Some(f) => {
                std::fs::read_to_string(&f).inspect_err(|e| log::warn!("import {path}: sidecar {}: {e}", f.display())).ok().map(|x| (x, Some(f)))
            }
            None => info.xmp.as_ref().filter(|_| own_packet).map(|x| (x.clone(), None)),
        };
        let target = crate::crs::Target::for_file(info.kind, &info.format, info.preview_only.is_some(), &info.meta.camera);
        let sidecar = packet.and_then(|(x, file)| match crate::sidecar::parse_sidecar(&x, target) {
            Ok(mut sc) => {
                if let Some(file) = &file {
                    sc = sc.read_from(file);
                }
                // (the context string is made only for a sidecar that has something to say)
                sc.warnings.extend(sc.settings_warning(|| format!("import {path}")));
                Some(sc)
            }
            Err(e) => {
                log::warn!("import {path}: XMP: {e}");
                None
            }
        });
        if info.captured.is_none() {
            info.captured = sidecar.as_ref().and_then(|sc| sc.captured.clone());
        }
        // no date in the file or its sidecar: the file's own date, as Lightroom does (a guess:
        // never written to a sidecar as the capture time)
        if info.captured.is_none() {
            info.captured = info.file_modified.clone();
            info.captured_is_file_date = info.captured.is_some();
        }
        let (mode, copy_root) = (self.mode, self.copy_root.clone());
        let mut kept = None;
        let stored = match (mode, &copy_root) {
            (ImportMode::Copy | ImportMode::Move, Some(root))
                if !crate::import_move::inside(Path::new(&path), root)
                    && !self.lib_dir.as_ref().is_some_and(|l| crate::import_move::inside(Path::new(&path), l)) =>
            {
                // the templates see the photo as it will be catalogued (undated: the import time)
                let own = Path::new(&path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let mut q = Photo::new(PhotoId(0), Source::File { path: path.clone() }, &own, &info.format, 0, 0, &self.now);
                q.captured = info.captured.clone();
                q.meta = info.meta.clone();
                q.rating = info.rating;
                q.flag = info.flag;
                q.label = info.label;
                if let Some(sc) = &sidecar {
                    crate::sidecar::merge_into(&mut q, sc, &self.now);
                }
                let folders = self.opts.organize.folders(&q);
                let dir = folders.iter().fold(root.to_path_buf(), |d, f| d.join(f));
                let name = if let Some(template) = self.opts.rename.as_deref().filter(|t| !t.trim().is_empty()) {
                    let Some(seq) = self.seq else {
                        self.done.fetch_add(1, Relaxed);
                        return Planned::item(PreparedItem::Failed(
                            path,
                            "rename sequence exhausted; choose a lower renameStart or leave rename blank".into(),
                        ));
                    };
                    self.seq = seq.checked_add(1);
                    Some(crate::rename::expand(template, &q, seq))
                } else {
                    None
                };
                let as_named = name.as_deref().unwrap_or(if own.is_empty() { "photo" } else { own.as_str() });
                let family = (dir.to_string_lossy().to_lowercase(), name_family(as_named));
                let how = if mode == ImportMode::Move && !crate::import_move::is_symlink(Path::new(&path)) {
                    How::Place { name: name.unwrap_or(own) }
                } else {
                    if mode == ImportMode::Move {
                        let reason = "a symbolic link: the file it points to was copied, the link and its target stay";
                        kept = Some(PreparedItem::Kept(Kept { path: path.clone(), reason: reason.into() }));
                    }
                    How::Copy { name }
                };
                // Copy as DNG: the copied raw becomes a DNG (the copy is ours to replace)
                let dng = self.opts.convert_dng && mode == ImportMode::Copy && raw && !info.format.eq_ignore_ascii_case("DNG");
                return Planned {
                    kept,
                    next: Next::Transfer(Box::new(Transfer { path, info, sidecar, own_packet, dir, how, dng, promote, family, companion })),
                };
            }
            (ImportMode::Move, _) => {
                let reason = "already inside the destination or the library: added where it is";
                kept = Some(PreparedItem::Kept(Kept { path: path.clone(), reason: reason.into() }));
                path.clone()
            }
            _ => path.clone(),
        };
        if let Some(h) = &info.content_hash {
            // a browsed record joining where it is holds its content from now on, as one joined
            // unread does ([`ImportJob::sort_file`]); a new file is one earlier in this import
            if promote.is_some() {
                self.by_hash.insert(h.clone(), promote);
            } else if !self.opts.import_duplicates {
                self.by_hash.insert(h.clone(), None);
            }
        }
        self.done.fetch_add(1, Relaxed);
        Planned {
            kept,
            next: Next::Item(match promote {
                // (planned for a transfer that turned out not to need one, or read because a browse
                // left it without hashes: joins where it is)
                Some(id) => PreparedItem::Promote(id, ReadHashes::of(&info)),
                None => PreparedItem::Ready(Box::new(ReadyFile {
                    path,
                    stored,
                    info,
                    sidecar,
                    own_packet,
                    placed: None,
                    promote: None,
                    dng_not_made: None,
                    companion_from: companion.clone(),
                    companion,
                    companion_failed: None,
                })),
            }),
        }
    }

    /// The raw's companion JPEG (issue #1692): the file beside it with the same name and a JPEG
    /// extension ([`folder_jpegs`], one listing per folder) that is not becoming a photo of this
    /// import (a Local record's, or one the library has) and that no other planned raw took. The
    /// first raw of a name keeps the file.
    fn claim_companion(&mut self, raw: &str) -> Option<String> {
        let dir = Path::new(raw).parent()?.to_path_buf();
        let stem = Path::new(raw).file_stem()?.to_string_lossy().to_lowercase();
        let jpegs = self.folder_jpegs.entry(dir.clone()).or_insert_with(|| folder_jpegs(&dir));
        let (Some(jpegs), stem) = (jpegs.as_ref(), stem) else { return None };
        for (s, path) in jpegs {
            if *s == stem {
                let p = path.clone();
                if self.by_path.contains_key(&p)
                    || self.following.contains(&p)
                    || self.library_paths.contains(&normalize_import_path(&p))
                    || self.claimed_companions.contains_key(&p)
                {
                    continue;
                }
                self.claimed_companions.insert(p.clone(), raw.to_string());
                return Some(p);
            }
        }
        None
    }

    /// A transfer's outcome, as it arrives: a copy that is ready makes its content a duplicate for
    /// the files after it.
    fn note_transfer(&mut self, item: &PreparedItem) {
        if let PreparedItem::Ready(r) = item
            && let Some(h) = &r.info.content_hash
            && !self.opts.import_duplicates
        {
            self.by_hash.insert(h.clone(), None);
        }
    }

    /// Run the transfers `plan` collected (on several threads) and append its items to `out` in
    /// file order. Transfers not started because `cancel` was set leave no item.
    fn run_plan(&mut self, plan: &mut Plan, out: &mut Prepared, cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>) {
        let mut done = run_transfers(std::mem::take(&mut plan.transfers), self.file_bytes.as_ref(), cancel, &self.done).into_iter();
        for slot in std::mem::take(&mut plan.slots) {
            let item = match slot {
                Slot::Item(it) => it,
                Slot::Transfer => match done.next().flatten() {
                    Some(it) => {
                        // (a probe's failure is logged where the plan meets it; a transfer's here)
                        match &it {
                            PreparedItem::Failed(path, e) => log::warn!("import {path}: {e}"),
                            PreparedItem::Interrupted(why, e) => log::warn!("import {}: {e}", why.path),
                            _ => {}
                        }
                        it
                    }
                    None => {
                        out.cut_short = true;
                        continue;
                    }
                },
            };
            self.note_transfer(&item);
            out.items.push(item);
        }
    }
}

/// The ops that give browsed record `p` the hashes `read`, from the full probe of its file, when the
/// browse left it without them (issue #2522: a browse hashes nothing). Its other facts stay.
fn hash_ops(p: Option<&Photo>, read: &ReadHashes) -> Vec<Op> {
    let Some(p) = p else { return Vec::new() };
    let mut ops = Vec::new();
    if p.content_hash.is_none()
        && let Some(h) = &read.content
    {
        ops.push(Op::SetContent {
            id: p.id,
            width: p.width,
            height: p.height,
            file_size: p.file_size,
            content_hash: Some(h.clone()),
            preview_only: p.preview_only.clone(),
            preview_checked: p.preview_checked.clone(),
        });
    }
    if p.sha1.is_none()
        && let Some(sha1) = read.sha1.as_ref().filter(|h| lcc_catalog::is_sha1_hex(h))
    {
        ops.push(Op::SetSha1 { id: p.id, sha1: Some(sha1.clone()) });
    }
    ops
}

/// What the library knows of a file before it is read ([`ImportJob::known`]), its content hash
/// as `H`.
enum Known<H> {
    /// Not in the library: read, then planned.
    New,
    /// A browsed (Local) record whose file is copied or moved, or that a browse left without
    /// hashes (issue #2522): read and planned, the record following the file.
    Follows { id: PhotoId, hash: Option<H> },
    /// A browsed (Local) record that joins the library where it is, unread.
    Joins { id: PhotoId, hash: Option<H> },
    /// In the library already: a duplicate by path.
    Library(PhotoId),
}

impl Known<&str> {
    fn owned(self) -> Known<String> {
        match self {
            Known::New => Known::New,
            Known::Follows { id, hash } => Known::Follows { id, hash: hash.map(str::to_string) },
            Known::Joins { id, hash } => Known::Joins { id, hash: hash.map(str::to_string) },
            Known::Library(id) => Known::Library(id),
        }
    }
}

enum Sorted {
    Item(PreparedItem),
    Todo(String),
}

/// A planned file ([`ImportJob::plan_file`]): an item kept beside it (a Move that leaves the file
/// where it is, or copies a symbolic link's target), then its item or its transfer.
struct Planned {
    kept: Option<PreparedItem>,
    next: Next,
}

enum Next {
    Item(PreparedItem),
    Transfer(Box<Transfer>),
}

impl Planned {
    fn item(it: PreparedItem) -> Planned {
        Planned { kept: None, next: Next::Item(it) }
    }
}

/// Who owns the shared stem sidecar (`IMG_0001.xmp`) among the library's files and the ones
/// arriving with this batch: a JPEG or a TIFF arriving beside its raw reads its own sidecar and
/// never the raw's packet (issue #1905).
fn import_stems<E>(library: Option<&lcc_catalog::Catalog>, todo: &[String], probed: &[Result<ProbeInfo, E>]) -> crate::sidecar::ImportStems {
    crate::sidecar::ImportStems::for_import(
        library,
        todo.iter().zip(probed).filter_map(|(path, info)| info.as_ref().ok().map(|i| (path.as_str(), i.kind))),
    )
}

/// Whether a file name is a JPEG that can be a raw's companion (issue #1692). Only JPEGs pair,
/// as in Lightroom Classic; a PNG or TIFF beside a raw stays its own photo.
fn is_jpeg_pair_name(name: &str) -> bool {
    matches!(Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref(), Some("jpg" | "jpeg"))
}

/// Whether a file name is a raw file a companion JPEG can belong to (issue #1692): the raw
/// extensions import discovers. A probe that read the file ([`MediaKind::Raw`]) says it more
/// reliably; this is the name-only answer.
pub(crate) fn is_raw_pair_name(name: &str) -> bool {
    matches!(
        Path::new(name).extension().map(|e| e.to_string_lossy().to_lowercase()).as_deref(),
        Some(
            "dng"
                | "cr2"
                | "cr3"
                | "nef"
                | "nefx"
                | "nrw"
                | "arw"
                | "sr2"
                | "srf"
                | "raf"
                | "orf"
                | "rw2"
                | "rwl"
                | "raw"
                | "pef"
                | "srw"
                | "iiq"
                | "crw"
                | "mrw"
                | "x3f"
                | "kdc"
                | "mos"
                | "erf"
                | "3fr"
                | "fff"
                | "mef"
                | "gpr"
        )
    )
}

/// The folder and lower-cased name without extension a companion pair is matched by
/// ([`companion_pairs`]): two files of a folder with the same name belong together, whatever
/// their extensions' letter case (as on the case-insensitive volumes most photos come from).
fn companion_key(path: &str) -> (String, String) {
    let p = Path::new(path);
    let dir = p.parent().map(|d| d.to_string_lossy().to_lowercase()).unwrap_or_default();
    let stem = p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    (dir, stem)
}

/// The companion JPEGs of the library's raws, by file name (no case). Those of a photo in Recently Deleted are left out:
/// a fresh import replaces such a photo. The import review and the import ask the same of it, whatever the destination,
/// so a JPEG renamed on its way in is not recognized from a leftover under its old name.
#[derive(Debug, Default)]
struct HeldCompanions {
    by_name: HashMap<String, SameName>,
}

/// The held companions of one file name: each is looked at once, when a file of the name first asks, and bytes are read
/// only where the sizes match.
#[derive(Debug, Default)]
struct SameName {
    unseen: Vec<(String, PhotoId)>,
    by_size: HashMap<u64, Vec<(String, PhotoId)>>,
}

impl HeldCompanions {
    fn of(cat: &lcc_catalog::Catalog) -> Self {
        let mut held = Self::default();
        for p in cat.photos().filter(|p| !p.deleted && !p.local) {
            let Some(jpeg) = p.companion_jpeg.as_deref() else { continue };
            let Some(name) = Path::new(jpeg).file_name() else { continue };
            held.by_name.entry(name.to_string_lossy().to_lowercase()).or_default().unseen.push((jpeg.to_string(), p.id));
        }
        held
    }

    /// The raw whose companion is, byte for byte, the file `src`, among the companions of `src`'s name. Only one that
    /// could be read and compared counts: a shared name says nothing. `None` also once `cancel` is set.
    fn holds(&mut self, src: &Path, cancel: &std::sync::atomic::AtomicBool) -> Option<PhotoId> {
        let cancelled = || cancel.load(std::sync::atomic::Ordering::Relaxed);
        let same = self.by_name.get_mut(&src.file_name()?.to_string_lossy().to_lowercase())?;
        while !cancelled()
            && let Some((jpeg, raw)) = same.unseen.pop()
        {
            match std::fs::metadata(&jpeg) {
                Ok(m) => same.by_size.entry(m.len()).or_default().push((jpeg, raw)),
                Err(e) => log::warn!("import: the companion {jpeg} can't be looked at ({e})"),
            }
        }
        let size = std::fs::metadata(src).ok()?.len();
        same.by_size.get(&size)?.iter().take_while(|_| !cancelled()).find_map(|(jpeg, raw)| {
            match crate::import_move::same_bytes(src, Path::new(jpeg)) {
                Ok(true) => Some(*raw),
                Ok(false) => None,
                Err(e) => {
                    log::warn!("import: {} can't be compared with {jpeg} ({e})", src.display());
                    None
                }
            }
        })
    }
}

/// The JPEG files of `dir`, as (name without extension, lower-cased, exact path). `None`: the
/// folder can't be listed. One listing per folder ([`ImportJob::claim_companion`]'s cache).
fn folder_jpegs(dir: &Path) -> Option<Vec<(String, String)>> {
    let rd = std::fs::read_dir(if dir.as_os_str().is_empty() { Path::new(".") } else { dir }).ok()?;
    let mut out = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some((stem, ext)) = name.rsplit_once('.') else { continue };
        if !matches!(ext.to_lowercase().as_str(), "jpg" | "jpeg") || !e.path().is_file() {
            continue;
        }
        out.push((stem.to_lowercase(), e.path().to_string_lossy().to_string()));
    }
    Some(out)
}

/// The companion pairing (issue #1692) of a whole import's files: every JPEG whose folder and
/// name match a raw's — a raw this import adds, or one the library already has at that name
/// beside it — is not a photo of its own. Name-based and computed once over every file, so a pair
/// split across two batches of a streamed import still comes out as one photo; that the library
/// has the JPEG, or that it carries a Local (browsed) record, is asked when the pairing is used
/// ([`ImportJob::by_path`], [`ImportJob::following`]).
/// A replacement a plug-in's `beforeImport` hook gave pairs as the file it stands for
/// (`originals`, [`ImportJob::found`]).
fn companion_plan(cat: Option<&lcc_catalog::Catalog>, files: &[String], originals: &HashMap<String, String>) -> HashMap<String, CompanionOf> {
    // the raws of this import, then the library's raws beside its JPEG candidates, by folder and
    // name: the first raw of a name keeps its JPEG (two raws of one name in a folder share
    // nothing else). A JPEG can pair with a raw that only arrives later in the list (or that the
    // library already has), so the pairing is worked out over the whole import's files
    let mut raws: HashMap<(String, String), CompanionOf> = HashMap::new();
    let mut jpegs: HashMap<(String, String), ()> = HashMap::new();
    let found = |p: &String| originals.get(p).cloned().unwrap_or_else(|| p.clone());
    for path in files {
        let at = found(path);
        if is_raw_pair_name(&at) {
            raws.entry(companion_key(&at)).or_insert_with(|| CompanionOf::Batch(path.clone()));
        } else if is_jpeg_pair_name(&at) {
            jpegs.insert(companion_key(&at), ());
        }
    }
    if let Some(cat) = cat
        && !jpegs.is_empty()
    {
        for p in cat.photos().filter(|p| !p.deleted && !p.local && p.copy_of.is_none()) {
            let Some(path) = crate::sidecar::file_path(p) else { continue };
            if !is_raw_pair_name(path) && p.kind != MediaKind::Raw {
                continue;
            }
            if jpegs.contains_key(&companion_key(path)) {
                raws.entry(companion_key(path)).or_insert(CompanionOf::Library(p.id));
            }
        }
    }
    let mut out = HashMap::new();
    for path in files {
        let at = found(path);
        if is_jpeg_pair_name(&at)
            && let Some(raw) = raws.get(&companion_key(&at))
        {
            out.insert(path.clone(), raw.clone());
        }
    }
    out
}

/// A batch's items in file order while its transfers are pending ([`ImportJob::run_plan`]).
#[derive(Default)]
struct Plan {
    slots: Vec<Slot>,
    transfers: Vec<Transfer>,
}

enum Slot {
    Item(PreparedItem),
    /// The outcome of the next of [`Plan::transfers`].
    Transfer,
}

/// A file to copy or move into `dir`, planned in order and run on any thread ([`run_transfer`]).
struct Transfer {
    path: String,
    info: ProbeInfo,
    sidecar: Option<crate::sidecar::SidecarData>,
    /// [`ReadyFile::own_packet`].
    own_packet: bool,
    dir: PathBuf,
    how: How,
    /// Copy as DNG.
    dng: bool,
    /// The browsed record that follows the copy ([`ReadyFile::promote`]).
    promote: Option<PhotoId>,
    /// The folder (lowercase) and [`name_family`]: transfers of one family can take each other's
    /// names, so they never run at the same time.
    family: (String, String),
    /// The raw's companion JPEG (issue #1692) at its source: carried to the copy ([`run_transfer`]),
    /// under the raw copy's name with the JPEG's own extension.
    companion: Option<String>,
}

enum How {
    /// A verified copy, under `name` (default: the file's own).
    Copy { name: Option<String> },
    /// Move: placed (linked or copied) without touching the source.
    Place { name: String },
}

/// The names a file called `name` could end up with, as one key: the transfers number a taken name
/// `IMG-1.JPG`, `IMG-2.JPG`…, and Copy as DNG names its DNG `IMG.dng`, `IMG-2.dng`…, so `IMG.JPG`,
/// `IMG-1.jpg` and `img.dng` are all `img` (case-insensitive: so are some file systems).
fn name_family(name: &str) -> String {
    let mut stem = match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => name,
    };
    while let Some((head, tail)) = stem.rsplit_once('-')
        && !head.is_empty()
        && !tail.is_empty()
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        stem = head;
    }
    stem.to_lowercase()
}

/// Threads for `jobs` file reads (probes, copies) at once.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn workers(jobs: usize) -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 8).min(jobs.max(1))
}

/// Files per batch for a caller that prepares an import in batches ([`ImportJob::prepare_files`]):
/// enough to keep every probe and copy thread busy (a batch waits for its slowest file), few
/// enough that each batch soon joins the catalog.
pub fn batch_size() -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    {
        workers(usize::MAX).saturating_mul(2).clamp(8, 16)
    }
    #[cfg(target_arch = "wasm32")]
    {
        8
    }
}

/// Run `transfers` (several at once where threads exist); their outcomes in order, `None` for one
/// not started because `cancel` was set. `done` counts each one finished.
///
/// Since the I/O scheduler's copies (I/O spec PR 2): each copy holds a slot on its source's and its
/// destination's volume ([`crate::io_sched`]); a copy that panics fails only its file; a volume
/// that stops responding fails its copies (the ones under way: "outcome unknown", since one may
/// still finish and leave an untracked file at the destination, the source kept) while copies
/// elsewhere go on; cancel returns even when a volume hangs (a copy waiting for memory for its
/// Copy as DNG step skips it and keeps its raw copy).
fn run_transfers(
    transfers: Vec<Transfer>,
    file_bytes: Option<&crate::merge::ByteReader>,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    done: &std::sync::atomic::AtomicUsize,
) -> Vec<Option<PreparedItem>> {
    // (a single transfer, as today: not started once cancelled, else run on this thread; the
    // scheduler's single-job path honours `cancel`)
    #[cfg(not(target_arch = "wasm32"))]
    {
        let n = workers(transfers.len());
        transfers_scheduled(crate::io_sched::IoContext::global(), transfers, file_bytes.cloned(), n, cancel, done)
    }
    // (no threads: one file after another, R10)
    #[cfg(target_arch = "wasm32")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        transfers
            .into_iter()
            .map(|t| {
                if cancel.load(Relaxed) {
                    return None;
                }
                let path = t.path.clone();
                // last-resort guard: a panic is this file's failure, not the import's
                let item = crate::guard::catch("import", || run_transfer(t, file_bytes)).unwrap_or_else(|e| PreparedItem::Failed(path, e));
                done.fetch_add(1, Relaxed);
                Some(item)
            })
            .collect()
    }
}

/// [`run_transfers`] through the I/O scheduler, with `workers` today's thread count (where its
/// volumes start before they are measured, not a cap): each outcome
/// as an item (`None`: not started).
#[cfg(not(target_arch = "wasm32"))]
fn transfers_scheduled(
    ctx: &std::sync::Arc<crate::io_sched::IoContext>,
    transfers: Vec<Transfer>,
    file_bytes: Option<crate::merge::ByteReader>,
    workers: usize,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    done: &std::sync::atomic::AtomicUsize,
) -> Vec<Option<PreparedItem>> {
    let (mut jobs, mut about) = (Vec::with_capacity(transfers.len()), Vec::with_capacity(transfers.len()));
    for t in transfers {
        let (job, a) = transfer_job(t, file_bytes.clone());
        jobs.push(job);
        about.push(a);
    }
    let report = match crate::io_sched::run_jobs(ctx, jobs, workers, transfer_ok, cancel, done) {
        Ok(r) => r,
        Err(e) => return about.into_iter().map(|a| Some(refused_transfer(a.path, e))).collect(),
    };
    report.outcomes.into_iter().zip(about).map(|(o, a)| transfer_outcome(o, a.path, &a.dir, a.moving)).collect()
}

/// What a transfer's outcome needs to be told ([`transfer_outcome`]): its source, its
/// destination folder, whether it moves the file.
#[cfg(not(target_arch = "wasm32"))]
struct TransferAbout {
    path: String,
    dir: PathBuf,
    moving: bool,
}

/// The I/O job running transfer `t` (a copy or move from its source volume into `t.dir`'s), under
/// the last-resort guard (a panic is this file's failure, not the import's), skippable when its
/// last step is Copy as DNG; the tests' injected fault of the calling thread holds for the worker
/// too. The one job the batch and the streamed import both run.
#[cfg(not(target_arch = "wasm32"))]
fn transfer_job(t: Transfer, file_bytes: Option<crate::merge::ByteReader>) -> (crate::io_sched::IoJob<PreparedItem>, TransferAbout) {
    #[cfg(test)]
    let fault = crate::import_move::injected_fault();
    let about = TransferAbout { path: t.path.clone(), dir: t.dir.clone(), moving: matches!(t.how, How::Place { .. }) };
    let (source, dest, skippable) = (t.path.clone(), Some(t.dir.to_string_lossy().into_owned()), t.dng);
    let run = move || {
        #[cfg(test)]
        crate::import_move::inject(fault);
        let path = t.path.clone();
        crate::guard::catch("import", || run_transfer(t, file_bytes.as_ref())).unwrap_or_else(|e| PreparedItem::Failed(path, e))
    };
    (crate::io_sched::IoJob { source, dest, skippable, run: Box::new(run) }, about)
}

/// Transfer `path`'s item when the pool refused it (several copies from inside a file job:
/// refused, never a wait for itself).
#[cfg(not(target_arch = "wasm32"))]
fn refused_transfer(path: String, e: crate::io_sched::pool::SubmitError) -> PreparedItem {
    PreparedItem::Failed(path, format!("{e}; the original is kept"))
}

/// A transfer's outcome as an item (`None`: not started), in the words the import report uses; a
/// volume that stopped responding and a copy left unfinished are also typed ([`Interrupted`]).
#[cfg(not(target_arch = "wasm32"))]
fn transfer_outcome(o: crate::io_sched::JobOutcome<PreparedItem>, path: String, dir: &Path, moving: bool) -> Option<PreparedItem> {
    use crate::io_sched::JobOutcome;
    let what = if moving { "move" } else { "copy" };
    let not_done = if moving { "moved" } else { "copied" };
    let interrupted = |path: String, why, volume: Option<&lcc_catalog::folders::VolumeKey>, msg| {
        let folder = (why == Interruption::OutcomeUnknown).then(|| dir.to_string_lossy().into_owned());
        PreparedItem::Interrupted(Box::new(Interrupted { path, why, volume: volume.map(ToString::to_string), folder }), msg)
    };
    match o {
        JobOutcome::Done(item) => Some(item),
        JobOutcome::NotStarted => None,
        JobOutcome::Cancelled => Some(interrupted(
            path,
            Interruption::OutcomeUnknown,
            None,
            format!(
                "outcome unknown: the {what} into {} was left behind when the import was cancelled (it showed no progress); a file may still appear there, outside the library; the original is kept",
                dir.display()
            ),
        )),
        JobOutcome::VolumeNotResponding { volume, abandoned: true } => {
            let msg = format!(
                "outcome unknown: volume {volume} stopped responding during the {what} into {}; a file may still appear there, outside the library; the original is kept",
                dir.display()
            );
            Some(interrupted(path, Interruption::OutcomeUnknown, Some(&volume), msg))
        }
        JobOutcome::VolumeNotResponding { volume, abandoned: false } => {
            let msg = format!("volume not responding ({volume}): not {not_done}; the original is kept");
            Some(interrupted(path, Interruption::VolumeNotResponding, Some(&volume), msg))
        }
        JobOutcome::Panicked(m) => Some(PreparedItem::Failed(path, m)),
        JobOutcome::SchedulerStopped => {
            let msg = format!("not {not_done}: the I/O scheduler stopped; the original is kept");
            Some(interrupted(path, Interruption::SchedulerStopped, None, msg))
        }
    }
}

/// A transfer whose result shows its volumes work (for the scheduler's recovery rule).
#[cfg(not(target_arch = "wasm32"))]
fn transfer_ok(item: &PreparedItem) -> bool {
    matches!(item, PreparedItem::Ready(_))
}

/// Copy or move one planned file (and Copy as DNG); its item.
fn run_transfer(t: Transfer, file_bytes: Option<&crate::merge::ByteReader>) -> PreparedItem {
    let Transfer { path, mut info, sidecar, own_packet, dir, how, dng, promote, companion, .. } = t;
    // a raw with a companion takes a name that is free for both
    let pair_free = |name: &str| match companion.as_deref() {
        Some(c) => crate::import_move::pair_name(Path::new(&dir), name, Path::new(c)),
        None => name.to_string(),
    };
    let mut placed = None;
    let mut stored = match how {
        How::Place { name } => match crate::import_move::place(Path::new(&path), &dir, &pair_free(&name)) {
            Ok(pl) => {
                let dst = pl.dst.to_string_lossy().to_string();
                placed = Some(pl);
                dst
            }
            Err(e) => return PreparedItem::Failed(path, e),
        },
        How::Copy { name } => match copy_into(
            &dir,
            &path,
            name.or_else(|| Path::new(&path).file_name().map(|n| n.to_string_lossy().into_owned())).map(|n| pair_free(&n)).as_deref(),
            info.content_hash.as_deref(),
        ) {
            Ok(p) => p,
            Err(e) => return PreparedItem::Failed(path, e),
        },
    };
    let mut dng_not_made = None;
    if dng {
        // (its reads and writes are of the copy just made: on the destination)
        crate::bounded_read::on(crate::io_sched::job::Side::Dest);
        // decoding the raw twice and encoding it takes several times the file's size in memory
        let weight = usize::try_from(info.file_size).unwrap_or(usize::MAX).saturating_mul(6);
        // (as an I/O scheduler job: cancel makes it skip this step, keeping the raw copy; a stall
        // abandons it; memory held by reads that are not returning fails it)
        let made = match crate::memory::work_gate().acquire_for_job(weight) {
            Ok(_permit) => crate::cmd::convert::write_dng_with(file_bytes, &stored, String::new()).map_err(|e| (ImportWarningCode::DngFailed, e)),
            Err(e) => Err((dng_refusal(&e), e.to_string())),
        };
        match made {
            Ok(dng) => {
                let _ = std::fs::remove_file(&stored);
                stored = dng;
                info.format = "DNG".into();
            }
            Err((code, e)) => {
                log::warn!("import {path}: copy as DNG not made, the raw copy is imported: {e}");
                dng_not_made = Some(code);
            }
        }
    }
    // the raw's companion JPEG (issue #1692) travels to the copy, named after it with the JPEG's
    // own extension. A Move carries the pair together: a companion that can't be placed takes the
    // raw's placement back, and both stay at the source. A Copy leaves a companion that can't be
    // copied at its source, and the report says so — the raw is imported all the same.
    let mut companion_stored = None;
    let mut companion_failed = None;
    let companion_from = companion.clone();
    if let Some(src) = companion {
        let ext = Path::new(&src).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let stem = Path::new(&stored).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        match placed.take() {
            Some(mut pl) => {
                if let Err(e) = crate::import_move::place_companion(&mut pl, Path::new(&src)) {
                    let why =
                        crate::import_move::with_leftovers(format!("{e} (the raw stays with its companion)"), crate::import_move::rollback(&pl));
                    return PreparedItem::Failed(path, why);
                }
                companion_stored = pl.companions.last().map(|c| c.dst.to_string_lossy().to_string());
                placed = Some(pl);
            }
            None => match crate::import_move::copy_new(Path::new(&src), &dir, &format!("{stem}{ext}"), None) {
                Ok(c) => companion_stored = Some(c.to_string_lossy().to_string()),
                Err(e) => companion_failed = Some((src, e)),
            },
        }
    }
    PreparedItem::Ready(Box::new(ReadyFile {
        path,
        stored,
        info,
        sidecar,
        own_packet,
        placed,
        promote,
        dng_not_made,
        companion: companion_stored,
        companion_failed,
        companion_from,
    }))
}

/// The warning for a Copy as DNG the work gate refused.
fn dng_refusal(e: &crate::memory::GateError) -> ImportWarningCode {
    match e {
        crate::memory::GateError::Skipped => ImportWarningCode::DngCancelled,
        crate::memory::GateError::CannotFit { .. } => ImportWarningCode::DngMemoryHeld,
        // (abandoned: the scheduler has dropped the job's result already)
        crate::memory::GateError::Abandoned => ImportWarningCode::DngFailed,
    }
}

/// The import warning of a Copy as DNG not made (`code`) for the file at `path`, imported as `id`.
fn dng_warning(path: &str, id: PhotoId, code: Option<ImportWarningCode>) -> Option<ImportWarning> {
    Some(ImportWarning { path: path.to_string(), code: code?, profile: None, mode: None, fields: Vec::new(), photo: Some(id.0) })
}

/// The import warning of a file imported as `id` in place of a plug-in's replacement that
/// failed (`fell`: those files → their replacements).
fn fallback_warning(fell: &HashMap<String, String>, path: &str, id: PhotoId) -> Option<ImportWarning> {
    fell.contains_key(path).then(|| ImportWarning {
        path: path.to_string(),
        code: ImportWarningCode::ReplacementFailed,
        profile: None,
        mode: None,
        fields: Vec::new(),
        photo: Some(id.0),
    })
}

/// A trashed photo's file is not where the library had it (never on the web, where paths are
/// storage keys, not files).
fn trashed_file_is_gone(cat: &lcc_catalog::Catalog, id: PhotoId) -> bool {
    !cfg!(target_arch = "wasm32")
        && match cat.photo(id).map(|p| &p.source) {
            Some(Source::File { path }) => !Path::new(path).exists(),
            _ => false,
        }
}

/// Deletes temporary replacements a plug-in's `beforeImport` hook gave ([`Replaced::temporary`])
/// that the import is done with (one already gone is fine).
pub(crate) fn remove_temporaries(files: &[String]) {
    for f in files {
        if let Err(e) = std::fs::remove_file(f)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("import: temporary {f} not deleted: {e}");
        }
    }
}

/// Temporary replacements deleted when this is dropped ([`remove_temporaries`]): an import's end,
/// however it ends.
pub(crate) struct Temporaries(pub Vec<String>);

impl Drop for Temporaries {
    fn drop(&mut self) {
        remove_temporaries(&self.0);
    }
}

/// The catalog half of an import: add the photos [`ImportJob::prepare`] readied (one undoable op;
/// a Move's sources are removed once it is saved). On a failed commit a Move's placed files are
/// taken back.
pub fn commit_prepared(s: &mut Session, opts: &ImportOptions, now: &str, prepared: Prepared) -> crate::Result<ImportReport> {
    // diagnostics (issue #1363): once per batch, so `normal`; ends with its real outcome on every path
    lcc_diag::traced(lcc_diag::Level::Normal, lcc_diag::Subsystem::Import, "import_commit", &[], crate::diag_outcome, |_| {
        commit_prepared_inner(s, opts, now, prepared)
    })
}

fn commit_prepared_inner(s: &mut Session, opts: &ImportOptions, now: &str, prepared: Prepared) -> crate::Result<ImportReport> {
    let now = now.to_string();
    let hooks = opts.plugin_hooks && !opts.local;
    let mut report = ImportReport {
        scanned: prepared.scanned,
        skipped: prepared.skipped,
        skipped_by_plugin: prepared.plugin_skipped,
        rename_next: prepared.rename_next,
        plugin_hooks: hooks,
        ..Default::default()
    };
    // where each photo came from, for the afterImport hooks (none: nobody asks)
    let origins = hooks && crate::cmd::plugins::wants_import_origins(s);
    let replaced: HashMap<String, Replaced> = prepared.replaced.into_iter().map(|r| (r.file.clone(), r)).collect();
    // a replacement stands for the file the import found: a companion JPEG paired with that one
    let by_original: HashMap<String, String> = replaced.values().map(|r| (r.original.clone(), r.file.clone())).collect();
    // replacements that failed to import (their originals were imported instead): a temporary
    // one is deleted all the same
    let fell_back: Vec<String> = prepared.fallbacks.iter().filter(|r| r.temporary).map(|r| r.file.clone()).collect();
    // the files of this batch imported in place of a replacement that failed: warned of, and
    // their `afterImport` origins name it
    let failed_replacement: HashMap<String, String> = prepared.fell_back.iter().map(|f| (f.original.clone(), f.replacement.clone())).collect();
    // (one listing per folder for the sidecars: a card's folder holds thousands of files)
    let mut listed: HashMap<PathBuf, Vec<String>> = HashMap::new();
    let mut origin_of = |path: &str, companion: Option<String>| {
        // the sidecars the import took: beside the file it found, not beside a replacement
        let src = Path::new(replaced.get(path).map_or(path, |r| r.original.as_str()));
        let sidecars = match (src.parent(), src.file_name()) {
            (Some(dir), Some(name)) => {
                let names = listed.entry(dir.to_path_buf()).or_insert_with(|| crate::sidecar_owner::list(dir).unwrap_or_default());
                crate::sidecar_owner::sidecars_of(&name.to_string_lossy(), names, true)
                    .into_iter()
                    .map(|(n, _)| dir.join(n).to_string_lossy().into_owned())
                    .collect()
            }
            _ => Vec::new(),
        };
        ImportOrigin {
            from: path.to_string(),
            replaced_from: replaced.get(path).map(|r| r.original.clone()),
            replacement_failed: failed_replacement.get(path).cloned(),
            sidecars,
            companion,
        }
    };
    let mut ops = Vec::new();
    // restored photos that follow a file that is a written copy of theirs ([`crate::UndoEntry::repointed`])
    let mut repointed: Vec<PhotoId> = Vec::new();
    // Move: placed at the destination, sources untouched until the records are committed
    let mut placed: Vec<crate::import_move::Placed> = Vec::new();
    // plug-in fields from sidecars: into the plug-ins' data once the photos are catalogued
    let mut plugin_fields: Vec<(PhotoId, Vec<(String, String, String)>)> = Vec::new();
    // what each new photo's sidecar states, for the stamp that records the photo in step with it
    let mut sidecar_stated: HashMap<PhotoId, crate::sidecar::Stated> = HashMap::new();
    // photos added by this batch, by content (a duplicate of a file earlier in the import names it)
    let mut new_hash: HashMap<String, PhotoId> = HashMap::new();
    // this batch's raws by their own path (companions, issue #1692: a skipped JPEG is matched to
    // the raw beside it, which may be added before or after it)
    let mut stored_of: HashMap<String, PhotoId> = HashMap::new();
    let mut pending_companions: Vec<(String, CompanionOf)> = Vec::new();
    // Fresh: trashed photos a new import replaces (by content or by file), each removed once
    let mut trash_content: HashMap<String, (bool, PhotoId)> = HashMap::new();
    let mut trash_path: HashMap<String, PhotoId> = HashMap::new();
    if opts.on_deleted == OnDeleted::Fresh {
        for p in s.catalog.photos().filter(|p| p.deleted) {
            if let Some(h) = &p.content_hash {
                note_content(&mut trash_content, h, p.id);
            }
            if let Some(h) = p.other_content_hash() {
                note_earlier_content(&mut trash_content, &h, p.id);
            }
            if let Source::File { path } = &p.source {
                trash_path.insert(path.clone(), p.id);
            }
        }
    }
    // "Don't Import Suspected Duplicates" off: contents already in the library (or earlier in this
    // import), so a copy gets its own `<hash>:dup<id>` key, as Photo > Duplicate does
    // (with what a file was before the app wrote metadata into it: its previews are kept under that)
    let contents = Photo::content_hashes;
    let mut live_hash: std::collections::HashSet<String> =
        if opts.import_duplicates { s.catalog.photos().filter(|p| !p.deleted).flat_map(|p| contents(p)).collect() } else { Default::default() };
    // A photo in Recently Deleted keeps its key too (unless "Import as new" replaces it): a file
    // with its content imported as a photo of its own (issue #2016) gets a key of its own.
    let trashed_hash: std::collections::HashSet<String> = if opts.on_deleted == OnDeleted::Fresh || opts.local {
        Default::default()
    } else {
        s.catalog.photos().filter(|p| p.deleted).flat_map(|p| contents(p)).map(|h| crate::sync::base_hash(&h).to_string()).collect()
    };
    let mut purge: Vec<PhotoId> = Vec::new();
    let mut purged: std::collections::HashSet<PhotoId> = Default::default();
    // files catalogued where they are (never deleted as temporary replacements)
    let mut in_place: std::collections::HashSet<String> = Default::default();
    // browsed records by master (a master and its virtual copies share a file, and join together)
    let mut browsed: HashMap<PhotoId, Vec<PhotoId>> = HashMap::new();
    if !opts.local {
        for p in s.catalog.photos().filter(|p| p.local && !p.deleted) {
            browsed.entry(p.copy_of.unwrap_or(p.id)).or_default().push(p.id);
        }
    }
    // photos waiting for their original: a new file with such a photo's content becomes its file
    let asked: std::collections::HashSet<String> = prepared
        .items
        .iter()
        .filter_map(|it| if let PreparedItem::Ready(r) = it { Some(&r.info) } else { None })
        .flat_map(|info| original_keys(info.content_hash.as_deref(), info.sha1.as_deref()))
        .collect();
    let mut waiting = if opts.local || asked.is_empty() {
        HashMap::new()
    } else {
        // (asked of the session again: what was so when the import was set up may not be any more)
        let wanted = |p: &&std::sync::Arc<Photo>| {
            let earlier = p.other_content_hash();
            let keys = original_keys(p.content_hash.as_deref(), p.sha1.as_deref()).chain(original_keys(earlier.as_deref(), None));
            keys.into_iter().any(|k| asked.contains(&k)) && s.awaits_original(p.id)
        };
        waiting_originals(s.catalog.photos().filter(wanted), opts)
    };
    // Local records of those files, forgotten when the file becomes the photo's (where nothing was done to them)
    let mut looked_at: HashMap<String, Vec<PhotoId>> = HashMap::new();
    if !waiting.is_empty() {
        for p in s.catalog.photos().filter(|p| p.untouched_local()) {
            if let Source::File { path } = &p.source {
                looked_at.entry(path.clone()).or_default().push(p.id);
            }
        }
    }
    let waiting_for = |waiting: &HashMap<String, PhotoId>, info: &ProbeInfo| {
        original_keys(info.content_hash.as_deref(), info.sha1.as_deref()).find_map(|k| waiting.get(&k).copied())
    };
    let mut relinked: Vec<PhotoId> = Vec::new();
    let mut hashed: Vec<PhotoId> = Vec::new();
    for it in prepared.items {
        match it {
            PreparedItem::Ready(r) if r.promote.is_none() && waiting_for(&waiting, &r.info).is_some() => {
                let Some(id) = waiting_for(&waiting, &r.info) else { continue };
                waiting.retain(|_, v| *v != id);
                let ReadyFile { path, stored, info, placed: pl, companion, companion_failed, companion_from, .. } = *r;
                placed.extend(pl);
                if origins {
                    report.origins.push((id.0, origin_of(&path, companion_from)));
                }
                if stored == path {
                    in_place.insert(path.clone());
                }
                if let Some((src, why)) = companion_failed {
                    report.kept.push(Kept { path: src, reason: format!("its raw was imported: {why}") });
                }
                if let Some(h) = &info.content_hash {
                    new_hash.insert(h.clone(), id);
                }
                for local in [&path, &stored].into_iter().flat_map(|p| looked_at.remove(p)).flatten() {
                    ops.push(Op::RemovePhoto { id: local });
                }
                // (its virtual copies share the file, and follow it)
                let name = Path::new(&stored).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
                let held = s.catalog.photo(id).map(|p| p.source.clone());
                for p in std::iter::once(id).chain(s.catalog.copies_of(id)).filter_map(|i| s.catalog.photo(i)) {
                    if Some(&p.source) != held.as_ref() {
                        continue;
                    }
                    let format = (p.format != info.format).then(|| info.format.clone());
                    ops.push(Op::Relink { id: p.id, file_name: name.clone(), source: Source::File { path: stored.clone() }, format });
                }
                // its size, content hash and preview state are this file's; fields it lacks are filled in
                let reach = crate::cmd::convert::Reach::Family;
                crate::cmd::convert::reload_ops(&s.catalog, id, &info, reach, &mut ops, &mut Vec::new(), &mut hashed);
                if companion.is_some() {
                    ops.push(Op::SetCompanion { id, companion });
                }
                s.lens_from_file.insert(id, info.lens_from_file);
                if s.catalog.photo(id).is_some_and(|p| p.deleted) {
                    ops.push(Op::SetDeleted { id, deleted: false });
                    report.restored.push(id.0);
                }
                report.originals.push(id.0);
                relinked.push(id);
                stored_of.insert(path, id);
            }
            PreparedItem::Promote(id, read) => {
                for id in joining(&s.catalog, &browsed, id) {
                    if s.catalog.photo(id).is_some_and(|p| p.local) {
                        ops.push(Op::SetLocal { id, local: false });
                        ops.extend(hash_ops(s.catalog.photo(id).map(|p| &**p), &read));
                        promote_ops(s, id, opts, &now, &mut ops);
                    }
                    // "Import as new": a trashed photo with the same content is replaced, as for a new file
                    if let Some(old) = s
                        .catalog
                        .photo(id)
                        .and_then(|p| p.content_hash.clone())
                        .or_else(|| read.content.clone())
                        .and_then(|h| trash_content.get(crate::sync::base_hash(&h)).map(|(_, id)| id))
                        && purged.insert(*old)
                    {
                        purge.push(*old);
                    }
                    report.imported.push(id.0);
                    if s.catalog.photo(id).is_some_and(|p| !p.untouched_local()) {
                        report.promoted_changed.push(id.0);
                    }
                }
            }
            PreparedItem::Duplicate { path, existing, reason, hash, size } => {
                let existing = existing.or_else(|| {
                    let h = hash.as_deref()?;
                    new_hash
                        .get(h)
                        .copied()
                        .or_else(|| s.catalog.photos().find(|p| !p.local && p.content_hash.as_deref() == Some(h)).map(|p| p.id))
                        // a Duplicate's `<hash>:dup<id>` stands for its content too, and so does what a file was before
                        // the app wrote metadata into it
                        .or_else(|| s.catalog.photos().find(|p| !p.local && contents(p).any(|k| crate::sync::base_hash(&k) == h)).map(|p| p.id))
                });
                let trashed = existing.filter(|id| s.catalog.photo(*id).is_some_and(|p| p.deleted));
                match trashed {
                    // (browsing a folder in Local only looks: it never restores)
                    Some(id)
                        if !opts.local
                            && (opts.on_deleted == OnDeleted::Restore || opts.on_deleted == OnDeleted::Skip && opts.restore.contains(&path)) =>
                    {
                        if !report.restored.contains(&id.0) {
                            ops.push(Op::SetDeleted { id, deleted: false });
                            // matched by content from another path, and the file the record
                            // points at is gone (moved, renamed): the photo follows the file
                            // (not onto a path another record holds, a file only browsed in Local)
                            if reason == "content"
                                && trashed_file_is_gone(&s.catalog, id)
                                && !s.catalog.photos().any(|p| matches!(&p.source, Source::File { path: held } if *held == path))
                            {
                                ops.push(crate::cmd::missing::relink_op(id, &path));
                                if crate::embedded_sync::repoint_written_copy(&s.catalog, id, &path, hash.as_deref(), &mut ops) {
                                    repointed.push(id);
                                }
                            }
                            report.restored.push(id.0);
                        }
                    }
                    _ => report.duplicates.push(Duplicate {
                        path,
                        existing: existing.map(|i| i.0),
                        reason,
                        existing_deleted: trashed.is_some(),
                        file: hash.zip(size),
                    }),
                }
            }
            PreparedItem::Failed(path, e) => report.failed.push((path, e)),
            PreparedItem::Interrupted(why, e) => {
                report.failed.push((why.path.clone(), e));
                report.interrupted.push(*why);
            }
            PreparedItem::Copying(path) => report.still_copying.push(path),
            PreparedItem::Kept(k) => report.kept.push(k),
            PreparedItem::Ready(r) if r.promote.is_some_and(|id| s.catalog.photo(id).is_some_and(|p| p.local)) => {
                // a browsed photo copied or moved: its record follows the file into the library,
                // keeping its culling and edits
                let ReadyFile { path, stored, info, placed: pl, promote, dng_not_made, companion_failed, companion_from, .. } = *r;
                placed.extend(pl);
                let Some(found) = promote else { continue };
                let group = joining(&s.catalog, &browsed, found);
                let first = group.first().copied().unwrap_or(found);
                if origins {
                    report.origins.push((first.0, origin_of(&path, companion_from)));
                }
                if stored == path {
                    in_place.insert(path.clone());
                }
                if let Some((src, why)) = companion_failed {
                    report.kept.push(Kept { path: src, reason: format!("its raw was imported: {why}") });
                }
                report.warnings.extend(dng_warning(&path, first, dng_not_made));
                report.warnings.extend(fallback_warning(&failed_replacement, &path, first));
                let file_name = Path::new(&stored).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| stored.clone());
                for id in group {
                    let format = s.catalog.photo(id).filter(|p| p.format != info.format).map(|_| info.format.clone());
                    ops.push(Op::Relink { id, file_name: file_name.clone(), source: Source::File { path: stored.clone() }, format });
                    ops.push(Op::SetLocal { id, local: false });
                    // a record browsed without hashes (issue #2522) takes the ones this import's read gave
                    ops.extend(hash_ops(s.catalog.photo(id).map(|p| &**p), &ReadHashes::of(&info)));
                    promote_ops(s, id, opts, &now, &mut ops);
                    report.imported.push(id.0);
                }
                // the raw this import added: a companion skipped beside it is its (source path)
                stored_of.insert(path, first);
            }
            PreparedItem::Ready(r) => {
                let ReadyFile {
                    path, stored, info, sidecar, own_packet, placed: pl, dng_not_made, companion, companion_failed, companion_from, ..
                } = *r;
                placed.extend(pl);
                let id = s.catalog.alloc_photo_id();
                if origins {
                    report.origins.push((id.0, origin_of(&path, companion_from)));
                }
                // (a temporary replacement catalogued where it is is never deleted)
                if stored == path {
                    in_place.insert(path.clone());
                }
                if let Some((src, why)) = companion_failed {
                    report.kept.push(Kept { path: src, reason: format!("its raw was imported: {why}") });
                }
                report.warnings.extend(dng_warning(&path, id, dng_not_made));
                report.warnings.extend(fallback_warning(&failed_replacement, &path, id));
                if let Some(h) = &info.content_hash {
                    new_hash.insert(h.clone(), id);
                }
                for old in info.content_hash.as_ref().and_then(|h| trash_content.get(h)).map(|(_, id)| id).into_iter().chain(trash_path.get(&stored))
                {
                    if purged.insert(*old) {
                        purge.push(*old);
                    }
                }
                let sidecar = sidecar.map(|sc| sc.resolve_label(&s.catalog));
                // (a sidecar that says nothing a photo could take is dropped, whatever it says about itself: its unreadable
                // settings are still reported)
                if let Some(blank) = sidecar.as_ref().filter(|sc| sc.is_blank()) {
                    report.warnings.extend(blank.warnings.iter().cloned().map(|mut warning| {
                        warning.path = path.clone();
                        warning.photo = Some(id.0);
                        warning
                    }));
                }
                // (one that says nothing has still been read: its photo is in step with it)
                if sidecar.as_ref().is_some_and(|sc| sc.is_blank() && sc.settings_error.is_none() && !sc.cut_off) {
                    sidecar_stated.insert(id, Default::default());
                }
                let sidecar = sidecar.filter(|sc| !sc.is_blank());
                // the photo is upright as the file's own orientation turns it, when the file states one
                let sidecar = sidecar.map(|sc| sc.in_frame_of(&info));
                // a copy is catalogued under its new name
                let name = Path::new(&stored).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.clone());
                let mut p = Photo::new(id, Source::File { path: stored }, &name, &info.format, info.width, info.height, &now);
                p.kind = info.kind;
                p.file_size = info.file_size;
                p.captured_fallback = info.captured.clone().filter(|_| info.captured_is_file_date);
                p.captured = info.captured;
                p.meta = info.meta;
                p.rating = info.rating;
                p.flag = info.flag;
                p.label = info.label_text.as_deref().and_then(|t| s.catalog.label_from_file(t)).or(info.label);
                p.as_shot_wb = info.as_shot_wb;
                p.content_hash = info.content_hash;
                // a raw imported with companions on: the JPEG beside it is not a photo of its own
                p.companion_jpeg = companion;
                if let Some(h) = p.content_hash.clone()
                    && ((opts.import_duplicates && !live_hash.insert(h.clone())) || trashed_hash.contains(&h))
                {
                    p.content_hash = Some(format!("{h}:dup{}", id.0));
                }
                p.sha1 = info.sha1.filter(|h| lcc_catalog::is_sha1_hex(h));
                p.embedded_lens = info.embedded_lens.map(Box::new);
                // (where it came from, so the Optics panel doesn't have to guess)
                s.lens_from_file.insert(id, info.lens_from_file);
                // a merged pixel-shift file says in its own XMP which frames it was made from: those in the library
                // are found again, when the photos agree with what the file says (a frame that is not there, or whose
                // photo does not agree, stays in the list as not found; see `Session::restored_merge_sources`)
                let merged_path = match &p.source {
                    Source::File { path } => path.clone(),
                    Source::Demo { .. } => String::new(),
                };
                p.merge_sources = info
                    .xmp
                    .as_deref()
                    .and_then(lcc_raw::merge_provenance::Provenance::from_packet)
                    .map(|prov| Box::new(s.restored_merge_sources(&merged_path, &prov)));
                p.set_preview_only(info.preview_only.clone());
                // a raw that can't be decoded yet: its camera's own correction still starts on
                // (not one a sidecar or a default preset switches on itself)
                if p.embedded_lens.is_none()
                    && info.preview_only.is_some()
                    && crate::files::camera_corrects_lens(p.extension(), &p.meta.camera_model)
                    && !sidecar.as_ref().is_some_and(crate::sidecar::SidecarData::turns_lens_on)
                    && !NewPhotoLook::of(s).lens_on_without_camera(&p)
                {
                    p.embedded_lens = Some(Box::new(crate::files::unread_camera_lens()));
                }
                // a clip's stream facts land with the photo record: one undo step with the import
                p.video = info.video;
                p.duration = info.duration;
                // (before anything the file does not say: that is a change to write into it, when such changes wait. Not
                // for a photo another app's catalog describes: taking a library over is no edit of its files)
                if !opts.keep_sidecars {
                    // (the file's packet only where the import read it: what it alone says is else no value the catalog had)
                    let packet = info.xmp.as_deref().filter(|_| own_packet);
                    p.embedded = crate::embedded_sync::baseline_of_new(s, &p, packet, info.orientation, &now);
                }
                apply_import_defaults(s, &mut p);
                if let Some(sc) = &sidecar {
                    if !sc.plugin_fields.is_empty() {
                        plugin_fields.push((id, sc.plugin_fields.clone()));
                    }
                    // (one that is cut off is not recorded as read: an automatic write then judges it first)
                    if !sc.cut_off {
                        sidecar_stated.insert(id, sc.stated());
                    }
                    crate::sidecar::merge_into(&mut p, sc, &now);
                    // a flat-field map our own sidecar carried is stored ahead of the photo that uses it
                    ops.extend(sc.vignetting_calibration_ops(&s.catalog, &now));
                    // a Lightroom edit (crs: settings) keeps Constrain Crop as it always read: off
                    if matches!(sc.develop, Some(crate::sidecar::DevelopPatch::Partial(_))) && p.develop.geometry.constrain_crop {
                        let mut d = (*p.develop).clone();
                        d.geometry.constrain_crop = false;
                        p.develop = std::sync::Arc::new(d);
                    }
                    report.sidecars += 1;
                    report.warnings.extend(sc.warnings.iter().cloned().map(|mut warning| {
                        warning.path = path.clone();
                        warning.photo = Some(id.0);
                        warning
                    }));
                }
                // the camera profile chosen for this import (a sidecar that sets develop settings keeps its own)
                if sidecar.as_ref().is_none_or(|sc| sc.develop.is_none())
                    && let Some(id) = opts.camera_profile.for_photo(s, &p, true)
                    && p.develop.profile.camera != id
                {
                    let mut d = (*p.develop).clone();
                    d.profile.camera = id;
                    let look = std::sync::Arc::new(d);
                    p.develop = look.clone();
                    p.import_look = Some(look);
                }
                if p.develops_raw() {
                    let id = p.develop.profile.camera.clone();
                    let e = report.camera_profiles.entry(id.clone()).or_insert_with(|| crate::profile_bodies::ProfileCount {
                        name: crate::profile_bodies::profile_name(&id),
                        ..Default::default()
                    });
                    e.photos += 1;
                    if let Some(b) = crate::profile_bodies::key_of(&p)
                        && !e.bodies.contains(&b)
                    {
                        e.bodies.push(b);
                    }
                }
                apply_settings(s, &mut p, opts, &now);
                // the batch-edit recipe goes on top of everything above (sidecar, camera default,
                // preset): only the controls it names change, through the same specs the sliders use
                if !opts.recipe.is_empty() {
                    let mut d = (*p.develop).clone();
                    for (id, v) in &opts.recipe {
                        // (`ImportJob::new` refused any id `set` would not write, and `set` clamps to the range)
                        lcc_develop::controls::set(&mut d, id, *v);
                    }
                    let d = std::sync::Arc::new(d);
                    p.develop = d.clone();
                    p.edited = Some(now.clone());
                    p.history.push(lcc_catalog::HistoryStep { label: "Import adjustments".into(), settings: d, batch: None });
                }
                // the photo as the import leaves it, where that is not simply its import defaults:
                // the Before view's default (`Photo::before_base`)
                p.import_state = (*p.develop != p.import_defaults()).then(|| p.develop.clone());
                report.imported.push(id.0);
                if opts.keep_sidecars
                    && let Some(sc) = sidecar
                {
                    report.sidecars_read.push((id, sc));
                }
                p.local = opts.local;
                if opts.local {
                    // the state as browsed: a later change keeps the record from being forgotten
                    p.set_local_baseline();
                }
                ops.push(Op::AddPhoto { photo: Box::new(p) });
                // the raw this import added: a companion skipped beside it is its (source path)
                stored_of.insert(path, id);
            }
            PreparedItem::Companion { path, raw } => pending_companions.push((path, raw)),
        }
    }
    // temporary replacements: deleted once the import is done with them ([`ImportReport::temporaries`]),
    // whether their copies were catalogued, turned out duplicates or failed
    let temporaries: Vec<String> =
        replaced.values().filter(|r| r.temporary && !in_place.contains(&r.file)).map(|r| r.file.clone()).chain(fell_back).collect();
    // the companions (issue #1692) that were skipped: the raws they belong to are known once the
    // batch's records exist (a JPEG and its raw may arrive in either order). A raw this import
    // adds carries its companion on its own record ([`ReadyFile::companion`]); only a raw the
    // library already has is pointed at the JPEG here.
    for (path, raw) in pending_companions {
        let id = match raw {
            CompanionOf::Library(id) => Some(id),
            // the raw of this batch: its own record carries the companion ([`ReadyFile::companion`]);
            // one that sorted out as a duplicate was already the library's — the companion is its
            CompanionOf::Batch(source) => stored_of.get(by_original.get(&source).unwrap_or(&source)).copied().or_else(|| {
                s.catalog.photos().find(|p| !p.deleted && !p.local && matches!(&p.source, Source::File { path } if *path == source)).map(|p| p.id)
            }),
        };
        if let Some(id) = id
            && s.catalog.photo(id).is_some_and(|p| p.companion_jpeg.as_deref() != Some(path.as_str()))
        {
            ops.push(Op::SetCompanion { id, companion: Some(path.clone()) });
        }
        report.companions.push(CompanionPair { path, raw: id.map(|i| i.0) });
    }
    // (built against the catalog as it is: one op list for all of them, ahead of the additions)
    if !purge.is_empty() {
        ops.insert(0, s.catalog.delete_photos_permanently_ops(&purge));
    }
    let log0 = s.pending_log.len();
    let (verb, n, what) = if report.imported.is_empty() && !report.originals.is_empty() {
        ("Add", report.originals.len(), "Original")
    } else if report.imported.is_empty() && !report.restored.is_empty() {
        ("Restore", report.restored.len(), "Photo")
    } else {
        ("Add", report.imported.len().max(1), "Photo")
    };
    if !ops.is_empty()
        && let Err(e) = s.commit_repointing(&format!("{verb} {n} {what}{}", if n == 1 { "" } else { "s" }), Op::Batch { ops }, repointed)
    {
        // nothing was catalogued: take the moves back (their sources were never touched)
        placed.iter().for_each(crate::import_move::rollback_logged);
        remove_temporaries(&temporaries);
        return Err(e);
    }
    report.temporaries = temporaries;
    // (pictures made from the thumbnail or preview are made again from the file)
    for id in relinked {
        s.media.forget(id);
    }
    crate::cmd::convert::queue_link_check(s, &hashed);
    if !placed.is_empty() {
        finish_moves(s, placed, log0, &mut report);
    }
    // AI Denoise switched on at import (above the ISO chosen): their pictures are made in the background
    // (not for a folder being browsed: nothing was imported)
    if s.import_defaults.denoise_above_iso.is_some() && !opts.local {
        let on: Vec<PhotoId> =
            report.imported.iter().map(|i| PhotoId(*i)).filter(|id| s.develop_of(*id).is_some_and(|d| d.denoise_amount() > 0.0)).collect();
        if !on.is_empty() {
            s.denoise_enqueue_all(&on);
        }
    }
    crate::cmd::plugins::restore_fields(s, &plugin_fields);
    // photos that came with an XMP sidecar start in step with it (the metadata-vs-file badge)
    // (not browsed Local records: a stamp would count as a change the user made and keep them)
    let with_xmp: Vec<PhotoId> = report.imported.iter().map(|i| PhotoId(*i)).filter(|id| s.catalog.photo(*id).is_some_and(|p| !p.local)).collect();
    // (a sidecar that was not read, or not whole, or set aside by the import's options, does not put its photo in step:
    // the first automatic write looks at it before writing. A catalog import keeps every stamp, since it compares each
    // photo with its sidecar afterwards, the same whether the originals are read then or later.)
    let read: Vec<PhotoId> = with_xmp.iter().copied().filter(|id| opts.keep_sidecars || sidecar_stated.contains_key(id)).collect();
    s.record_xmp_stamps_stating(&read, true, Some(&sidecar_stated));
    // Edit In versions (TIFF/PSD with an xmpMM:DerivedFrom link) stack on their source again
    crate::cmd::edit_in::stack_derived(s, &with_xmp);
    if s.import_defaults.remove_dust {
        let raws: Vec<lcc_catalog::PhotoId> =
            report.imported.iter().map(|id| lcc_catalog::PhotoId(*id)).filter(|id| s.catalog.photo(*id).is_some_and(|p| p.develops_raw())).collect();
        crate::cmd::sensor::remove_dust_after_import(s, raws);
    }
    Ok(report)
}

/// What every photo an import adds gets: the metadata preset, the keywords, then the preset and the
/// preset stack (one History entry each).
fn apply_settings(s: &Session, p: &mut Photo, opts: &ImportOptions, now: &str) {
    if let Some(mp) = opts.metadata_preset.as_ref().and_then(|n| s.metadata_presets.iter().find(|m| m.name.eq_ignore_ascii_case(n))) {
        crate::cmd::metadata::apply_to(&mut p.meta, &mp.fields);
    }
    // Most imports add no keywords: don't index the file's existing keywords then.
    if !opts.keywords.is_empty() {
        let mut seen: std::collections::HashSet<String> = p.meta.keywords.iter().map(|k| k.to_lowercase()).collect();
        for k in &opts.keywords {
            let k = lcc_catalog::keywords::clean(k);
            if !k.is_empty() && seen.insert(k.to_lowercase()) {
                p.meta.keywords.push(k);
            }
        }
    }
    // the camera profile before the presets: a preset doesn't take it away unless the import says so
    let body = (!opts.preset_profile && p.develops_raw()).then(|| p.develop.profile.camera.clone()).filter(|c| !c.is_empty());
    for preset in opts.preset.iter().chain(&opts.presets) {
        // the same composition and white balance preparation as `preset.apply` (issue #2910)
        let info = crate::cmd::develop::wb_partial_names_one_number(&preset.settings).then(|| crate::media::source_info(p));
        let mut d = crate::presets::apply_preset_to_photo(preset, &p.develop, None, 1.0, info.as_ref());
        if let Some(cal) = &body {
            d.profile.camera.clone_from(cal);
        }
        let d = std::sync::Arc::new(d);
        let label = format!("Preset: {}", preset.name);
        p.develop = d.clone();
        p.edited = Some(now.to_string());
        p.history.push(lcc_catalog::HistoryStep { label, settings: d, batch: None });
    }
}

/// The browsed (Local) records that join the library when the file of `found` is imported:
/// `found`, its master and the other virtual copies of the same file, master first. Import goes by
/// file and finds only one of them. `browsed` holds the Local records by master.
fn joining(library: &lcc_catalog::Catalog, browsed: &HashMap<PhotoId, Vec<PhotoId>>, found: PhotoId) -> Vec<PhotoId> {
    let Some(photo) = library.photo(found) else { return vec![found] };
    let same_file = |id: &PhotoId| library.photo(*id).is_some_and(|p| p.source == photo.source);
    let mut group: Vec<PhotoId> = browsed.get(&photo.copy_of.unwrap_or(found)).into_iter().flatten().copied().filter(same_file).collect();
    if !group.contains(&found) {
        group.push(found);
    }
    group.sort_by_key(|id| library.photo(*id).is_some_and(|p| p.copy_of.is_some()));
    group
}

/// The ops that give a browsed (Local) photo joining the library what the import sets
/// ([`apply_settings`]): the presets' History entries and settings, and its metadata. Its culling
/// and its own edits stay (the presets go on top of them). Ported from OneSlips (LR-IMP-WINDOW).
fn promote_ops(s: &Session, id: PhotoId, opts: &ImportOptions, now: &str, ops: &mut Vec<Op>) {
    let Some(old) = s.catalog.photo(id) else { return };
    if opts.keep_sidecars {
        // another app's catalog describes the photo from now on, which is no edit of its file: it gets a baseline of that,
        // in place of the one from when it was browsed
        if old.embedded.is_some() {
            ops.push(Op::SetEmbeddedStamp { id, stamp: None });
        }
    } else if let Some(stamp) = crate::embedded_sync::baseline_of_joining(s, old) {
        ops.push(Op::SetEmbeddedStamp { id, stamp: Some(stamp) });
    }
    let mut p = (**old).clone();
    let history0 = p.history.len();
    // browsed before the app kept serial numbers: the file's, so its body is known from now on
    if let Some(serial) = s.missing_serial(&p, true) {
        p.meta.camera_serial = serial;
    }
    // browsed before its body had the profile it has now (set in the Import panel, say), or with a
    // choice made for this import: the profile as it is at import (OneSlips, LR-IMP-PROFILE)
    if let Some(id) = s.import_profile_for(&p, &opts.camera_profile, true) {
        let mut d = (*p.develop).clone();
        d.profile.camera = id;
        p.develop = std::sync::Arc::new(d);
    }
    apply_settings(s, &mut p, opts, now);
    if p.develop != old.develop {
        let label = p.history.last().map(|h| h.label.clone()).unwrap_or_else(|| "Import".into());
        for step in p.history.iter().skip(history0) {
            ops.push(Op::PushHistory { id, step: step.clone() });
        }
        ops.push(Op::SetDevelop { id, settings: p.develop.clone(), label, edited: p.edited.clone() });
    }
    if p.meta != old.meta {
        ops.push(Op::SetMeta { id, meta: Box::new(p.meta) });
    }
}

/// Move, after the commit: save the library and wait until the save is on disk, then remove each
/// source whose destination is still intact. Nothing is removed when the library can't be saved.
pub(crate) fn finish_moves(s: &mut Session, placed: Vec<crate::import_move::Placed>, log0: usize, report: &mut ImportReport) {
    // (saving here clears the pending ops, so the sidecars `execute` would auto-write are written here)
    let auto: Vec<Op> = if s.xmp.auto_write { s.pending_log.get(log0..).map(<[Op]>::to_vec).unwrap_or_default() } else { Vec::new() };
    let before = s.pending_log.len();
    // `persist` hands the import's records to the catalog log, which natively writes them on a thread of
    // its own: they are on disk only once it has synced. The card originals go only after that, or a
    // crash or power cut in between would leave the card empty and the library without the photos
    // (issue #1588, entry 7). A failed log write is saved by the next snapshot, but not yet: keep them.
    // (`persist` says Ok without writing anything while a backup is built: nothing may be removed on the strength of
    // that. A session with no library at all is the in-memory one, which saves nothing by design.)
    #[cfg(test)]
    if let Some(p) = placed.first() {
        lcc_testkit::crash::step(&p.dst);
    }
    let saved = if s.backup_running() {
        Err(EngineError::Other(lcc_brand::msgid("a backup of the catalog is being made").into()))
    } else {
        s.persist().and_then(|()| s.flush_catalog())
    };
    #[cfg(test)]
    if let Some(p) = placed.first() {
        lcc_testkit::crash::step(&p.dst);
    }
    if let Err(e) = saved {
        for p in placed {
            // the companion stays with its raw: both are said
            let companions = p.companions.iter().map(|c| (&c.src, &c.dst));
            for (src, dst) in std::iter::once((&p.src, &p.dst)).chain(companions) {
                let reason = format!("the catalog could not be saved ({e}): the original stays; the photo uses the copy at {}", dst.display());
                report.kept.push(Kept { path: src.to_string_lossy().to_string(), reason });
            }
        }
        return;
    }
    for p in &placed {
        let from = p.src.to_string_lossy().to_string();
        match crate::import_move::finish(p) {
            Ok(kept) => {
                let stayed = |path: &Path| kept.iter().any(|(k, _)| *k == path.to_string_lossy());
                let moved = |sidecars: &[crate::import_move::PlacedSidecar]| -> Vec<String> {
                    sidecars.iter().filter(|sc| !stayed(&sc.src)).map(|sc| sc.dst.to_string_lossy().to_string()).collect()
                };
                report.moved.push(Moved { from, to: p.dst.to_string_lossy().to_string(), sidecars: moved(&p.sidecars) });
                // the raw's companion JPEG went with it (issue #1692): its own entry, unless it stayed
                for c in p.companions.iter().filter(|c| !stayed(&c.src)) {
                    report.moved.push(Moved {
                        from: c.src.to_string_lossy().to_string(),
                        to: c.dst.to_string_lossy().to_string(),
                        sidecars: moved(&c.sidecars),
                    });
                }
                report.kept.extend(kept.into_iter().map(|(path, reason)| Kept { path, reason }));
            }
            Err(reason) => {
                log::warn!("import: move {from}: {reason}");
                report.kept.push(Kept { path: from, reason: reason.clone() });
                for c in &p.companions {
                    report.kept.push(Kept { path: c.src.to_string_lossy().to_string(), reason: format!("stays with its raw: {reason}") });
                }
            }
        }
    }
    // a shared stem sidecar kept for a photo that has since left too (issue #1588)
    for sc in placed.iter().flat_map(|p| &p.sidecars) {
        let path = sc.src.to_string_lossy();
        if !report.kept.iter().any(|k| k.path == path) {
            continue;
        }
        match crate::import_move::finish_left_stem(sc) {
            Ok(true) => report.kept.retain(|k| k.path != path),
            Ok(false) => {}
            Err(why) => report.kept.iter_mut().filter(|k| k.path == path).for_each(|k| k.reason.clone_from(&why)),
        }
    }
    if s.pending_log.len() < before && s.interaction.is_none() && !auto.is_empty() {
        s.auto_write_sidecars(&auto);
    }
}

/// The current local time as RFC 3339 with its offset (`YYYY-MM-DDTHH:MM:SS-05:00`); for
/// [`Session::clock`] on native hosts.
pub fn system_clock() -> String {
    #[cfg(not(target_arch = "wasm32"))]
    {
        lcc_catalog::dates::now_local()
    }
    #[cfg(target_arch = "wasm32")]
    {
        "2026-01-01T00:00:00".to_string()
    }
}

/// Unix seconds → `YYYY-MM-DDTHH:MM:SS` (UTC), proleptic Gregorian.
pub fn civil(secs: i64) -> String {
    lcc_catalog::dates::civil(secs)
}

impl Session {
    /// A thumbnail for an import candidate (not in the catalog): a raw's embedded preview, else a
    /// small render of the file. `slot` makes the job's photo id unique (`u64::MAX - slot`).
    pub fn candidate_thumb_job(&mut self, c: &ImportCandidate, edge: usize, slot: u64) -> Option<crate::media::QuickJob> {
        if c.error.is_some() {
            return None;
        }
        let id = PhotoId(u64::MAX - slot);
        let mut p = Photo::new(id, Source::File { path: c.path.clone() }, &c.name, &c.format, c.width.max(1), c.height.max(1), "");
        p.kind = c.kind;
        // (the candidate's file size is the content its decode is named for, [`crate::media::photo_source_key`]: a file
        // replaced under the same path by one of another size is never decoded from the old file's still-held decode.
        // The thumbnail's own key above takes the size too)
        p.file_size = c.file_size;
        if let Some(info) = self.import_probes.get(&c.path) {
            p.as_shot_wb = info.as_shot_wb;
            p.embedded_lens = info.embedded_lens.map(Box::new);
            p.preview_only = info.preview_only.clone();
        }
        p.develop = std::sync::Arc::new(p.import_defaults());
        let edge = edge.clamp(64, crate::media::SourceLevel::Thumb.max_edge());
        let level = crate::media::SourceLevel::Thumb;
        let source = self.media.origin_ref(&p, level.max_edge());
        let key = lcc_preview::Hasher128::new().str(&c.path).u64(c.file_size).u64(edge as u64).finish().0 as u64;
        let small = crate::media::RenderJob {
            drawn_view_cache: false,
            on_screen: false,
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            // (None: no catalog photo of this id; the content the decode is named for, and a returned result is held
            // to, is the one the source reference carries, set from `p` above: [`RenderJob::source_key`])
            content: None,
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: crate::media::source_info(&p),
            settings: p.develop.clone(),
            request: lcc_pipeline::RenderRequest::fit(edge, edge),
            key,
            cache: None,
            stages: None,
            view_cache: None,
            display: None,
            preview_cut: None,
            display_fit: None,
            hdr_texels: None,
            superseded: None,
            discard_source: false,
            load_only: false,
            every_spot: false,
            latest: None,
            kept: None,
            placement: None,
            larger_face_keys: Vec::new(),
            latest_max_edge: None,
        };
        let embedded = match (&self.media.preview_loader, c.kind) {
            (Some(l), MediaKind::Raw) => Some((c.path.clone(), l.clone(), edge)),
            _ => None,
        };
        Some(crate::media::QuickJob {
            request_id: 0,
            photo: id,
            key,
            cached: Vec::new(),
            embedded,
            embedded_cache: None,
            embedded_on_disk: false,
            small: Some(Box::new(small)),
            latest: Vec::new(),
            fit: None,
            draft: None,
            want: None,
            kept: None,
            kept_stands_in: false,
        })
    }

    /// Use the system clock for import/edit times (native hosts).
    pub fn with_system_clock(mut self) -> Self {
        self.clock = Box::new(system_clock);
        // On This Day opens on today's date, not on the test clock's
        self.memories_day = crate::cmd::library::today_month_day(&self);
        self
    }
}

/// The import review without the wait ([`check::list_with`], [`check::Checker`]).
#[cfg(not(target_arch = "wasm32"))]
#[path = "import/check.rs"]
pub mod check;
#[cfg(not(target_arch = "wasm32"))]
#[path = "import/stream.rs"]
mod stream;
#[cfg(test)]
#[path = "import/tests_known.rs"]
mod tests_known;
#[cfg(test)]
#[path = "import/tests_stream.rs"]
mod tests_stream;
#[cfg(test)]
#[path = "import/tests_transfers.rs"]
mod tests_transfers;

#[cfg(test)]
mod prepared_tests {
    use super::*;

    /// A batch the library could not add: a watched folder offers again only the files that would
    /// have come in or were held up from outside, never the ones that failed on their own, were
    /// kept, or are duplicates.
    #[test]
    fn a_batch_not_added_names_only_the_files_worth_another_try() {
        let interrupted =
            |path: &str, why| PreparedItem::Interrupted(Box::new(Interrupted { path: path.into(), why, volume: None, folder: None }), "…".into());
        let ready = ReadyFile {
            path: "/w/ready.jpg".into(),
            stored: "/w/ready.jpg".into(),
            info: Default::default(),
            sidecar: None,
            own_packet: false,
            placed: None,
            promote: None,
            dng_not_made: None,
            companion: None,
            companion_failed: None,
            companion_from: None,
        };
        let batch = Prepared {
            items: vec![
                PreparedItem::Ready(Box::new(ready)),
                PreparedItem::Copying("/w/copying.jpg".into()),
                PreparedItem::Companion { path: "/w/ready-companion.jpg".into(), raw: CompanionOf::Batch("/w/ready.jpg".into()) },
                interrupted("/w/drive.jpg", Interruption::VolumeNotResponding),
                interrupted("/w/reader.jpg", Interruption::SchedulerStopped),
                interrupted("/w/half-copied.jpg", Interruption::OutcomeUnknown),
                PreparedItem::Failed("/w/broken.jpg".into(), "bad".into()),
                PreparedItem::Duplicate { path: "/w/dup.jpg".into(), existing: None, reason: "content", hash: None, size: None },
                PreparedItem::Kept(Kept { path: "/w/kept.jpg".into(), reason: "…".into() }),
            ],
            ..Default::default()
        };
        assert_eq!(batch.retry_if_not_added(), vec!["/w/ready.jpg", "/w/copying.jpg", "/w/ready-companion.jpg", "/w/drive.jpg", "/w/reader.jpg"]);
    }

    /// The CLI's `calibrate` collects the extensions the profile fit reads
    /// ([`crate::camera_profiles::CALIBRATION_EXTENSIONS`]): each must be an import extension too, so
    /// a format the CLI calibrates can also be imported, and a typo cannot silently drop one (upstream #4284).
    #[test]
    fn calibration_extensions_are_import_extensions() {
        let calibration = crate::camera_profiles::CALIBRATION_EXTENSIONS;
        for ext in calibration {
            assert!(EXTENSIONS.contains(ext), "{ext} is not an import extension");
            assert_eq!(*ext, ext.to_lowercase(), "{ext} must be lower case");
        }
        let unique: std::collections::HashSet<_> = calibration.iter().collect();
        assert_eq!(calibration.len(), unique.len(), "a duplicate extension would be walked twice");
        assert!(!calibration.contains(&"dng"), "a DNG carries its own matrices and is not fitted to its preview");
    }

    /// The list of video extensions is the one source of what a video is by name: the import's list
    /// carries every entry (the folder scan and pickers read that one), each is lower case and listed
    /// once, and a name is a video exactly when its extension is listed (AVI and WMV, which nothing
    /// opens, and TypeScript's `.ts` are not).
    #[test]
    fn video_extensions_are_import_extensions() {
        for ext in VIDEO_EXTENSIONS {
            assert!(EXTENSIONS.contains(ext), "{ext} is not an import extension");
            assert_eq!(*ext, ext.to_lowercase(), "{ext} must be lower case");
            assert!(is_video_name(&format!("clip.{ext}")) && is_video_name(&format!("CLIP.{}", ext.to_uppercase())), "{ext}");
            assert!(is_supported(Path::new(&format!("clip.{ext}"))), "{ext}");
        }
        let unique: std::collections::HashSet<_> = VIDEO_EXTENSIONS.iter().collect();
        assert_eq!(VIDEO_EXTENSIONS.len(), unique.len());
        for ext in ["avi", "wmv", "ts", "jpg"] {
            assert!(!is_video_name(&format!("clip.{ext}")), "{ext}");
        }
        assert!(!is_video_name("mp4"), "a name without an extension");
    }

    /// Nikon's merged pixel-shift NEFX is a raw the app decodes, whatever case its extension is in.
    #[test]
    fn nefx_files_are_supported_in_any_letter_case() {
        for name in ["a.nefx", "A.NEFX", "a.Nefx"] {
            assert!(is_supported(Path::new(name)), "{name}");
        }
    }

    /// Extensions the picker may offer: every one in [`EXTENSIONS`], minus the
    /// files this build cannot import (see [`accept_list`]).
    fn pickable_extensions() -> Vec<&'static str> {
        let heif_decodable = lcc_codecs::Format::Heif.can_decode();
        EXTENSIONS
            .iter()
            .copied()
            .filter(|ext| match *ext {
                "avif" => false,
                "heic" | "heif" => heif_decodable,
                _ => true,
            })
            .collect()
    }

    #[test]
    fn accept_list_covers_every_pickable_extension_in_both_cases() {
        let list = accept_list();
        for ext in pickable_extensions() {
            assert!(list.contains(&format!(".{ext}")), "lowercase .{ext} missing from accept list");
            assert!(list.contains(&format!(".{}", ext.to_uppercase())), "uppercase .{} missing from accept list", ext.to_uppercase());
        }
    }

    /// The web picker must not offer files this build cannot import: `.avif` has
    /// no AV1 decoder in any build, so it is never listed, in either case.
    #[test]
    fn accept_list_never_offers_avif() {
        let list = accept_list();
        assert!(!list.contains(".avif"), "{list}");
        assert!(!list.contains(".AVIF"), "{list}");
    }

    /// `.heic`/`.heif` follow the codecs' `heif` feature: listed (in both cases)
    /// only when this build can decode them; otherwise hidden, so a web user
    /// cannot pick a file that would fail to import.
    #[test]
    fn accept_list_offers_heic_heif_only_when_decodable() {
        let list = accept_list();
        let listed = lcc_codecs::Format::Heif.can_decode();
        for ext in ["heic", "heif"] {
            assert_eq!(list.contains(&format!(".{ext}")), listed, "lowercase .{ext}");
            assert_eq!(list.contains(&format!(".{}", ext.to_uppercase())), listed, "uppercase .{ext}");
        }
    }

    #[test]
    fn revalidate_add_only_converts_matching_ready_item() {
        let mut s = Session::new();
        let existing_path = std::env::temp_dir().join("app-revalidate-existing.jpg");
        let other_path = std::env::temp_dir().join("app-revalidate-other.jpg");
        let existing = Photo::new(PhotoId(1), Source::File { path: existing_path.to_string_lossy().into() }, "existing.jpg", "JPG", 1, 1, "now");
        s.commit("existing", Op::AddPhoto { photo: Box::new(existing) }).unwrap();
        let ready = |path: &Path| ReadyFile {
            path: path.to_string_lossy().into(),
            stored: path.to_string_lossy().into(),
            info: ProbeInfo { format: "JPG".into(), ..ProbeInfo::default() },
            sidecar: None,
            own_packet: false,
            placed: None,
            promote: None,
            dng_not_made: None,
            companion: None,
            companion_failed: None,
            companion_from: None,
        };
        let mut prepared = Prepared {
            scanned: 2,
            cut_short: false,
            skipped: Skipped::default(),
            plugin_skipped: 0,
            replaced: Vec::new(),
            fallbacks: Vec::new(),
            fell_back: Vec::new(),
            rename_next: None,
            items: vec![PreparedItem::Ready(Box::new(ready(&existing_path))), PreparedItem::Ready(Box::new(ready(&other_path)))],
        };
        prepared.revalidate_add(&s);
        assert!(matches!(prepared.items.first(), Some(PreparedItem::Duplicate { reason: "path", .. })));
        assert!(matches!(prepared.items.get(1), Some(PreparedItem::Ready(_))));
    }

    /// The report keeps why a file failed when the cause was outside it, typed: a drive that
    /// stopped responding, a copy left unfinished (with the folder a stray file may appear in), the
    /// app's file reader stopped;
    /// each is also in `failed` with its message, beside a file's own failure. A raw imported
    /// without the DNG Copy as DNG was to make gets a warning naming why, on its photo.
    #[test]
    fn the_report_types_interruptions_and_a_dng_not_made() {
        let mut s = Session::new();
        let interrupted = |path: &str, why, folder: Option<&str>| {
            PreparedItem::Interrupted(
                Box::new(Interrupted { path: path.into(), why, volume: Some("/Volumes/CARD".into()), folder: folder.map(str::to_string) }),
                format!("{path}: message"),
            )
        };
        let raw = std::env::temp_dir().join("app-report-dng.nef").to_string_lossy().to_string();
        let prepared = Prepared {
            scanned: 4,
            cut_short: false,
            skipped: Skipped::default(),
            plugin_skipped: 0,
            replaced: Vec::new(),
            fallbacks: Vec::new(),
            fell_back: Vec::new(),
            rename_next: None,
            items: vec![
                interrupted("/card/a.nef", Interruption::VolumeNotResponding, None),
                interrupted("/card/b.nef", Interruption::OutcomeUnknown, Some("/lib/2026")),
                PreparedItem::Failed("/card/c.nef".into(), "not a photo".into()),
                interrupted("/card/e.nef", Interruption::SchedulerStopped, None),
                PreparedItem::Ready(Box::new(ReadyFile {
                    path: "/card/d.nef".into(),
                    stored: raw,
                    info: ProbeInfo { format: "NEF".into(), ..ProbeInfo::default() },
                    sidecar: None,
                    own_packet: false,
                    placed: None,
                    promote: None,
                    dng_not_made: Some(ImportWarningCode::DngMemoryHeld),
                    companion: None,
                    companion_failed: None,
                    companion_from: None,
                })),
            ],
        };
        let report = commit_prepared(&mut s, &ImportOptions::default(), "now", prepared).unwrap();
        let failed: Vec<&str> = report.failed.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(failed, ["/card/a.nef", "/card/b.nef", "/card/c.nef", "/card/e.nef"]);
        let why: Vec<(&str, Interruption, Option<&str>)> = report.interrupted.iter().map(|i| (i.path.as_str(), i.why, i.folder.as_deref())).collect();
        assert_eq!(
            why,
            [
                ("/card/a.nef", Interruption::VolumeNotResponding, None),
                ("/card/b.nef", Interruption::OutcomeUnknown, Some("/lib/2026")),
                ("/card/e.nef", Interruption::SchedulerStopped, None)
            ]
        );
        let id = report.imported.first().copied();
        assert!(id.is_some());
        let dng: Vec<(&str, ImportWarningCode, Option<u64>)> = report.warnings.iter().map(|w| (w.path.as_str(), w.code, w.photo)).collect();
        assert_eq!(dng, [("/card/d.nef", ImportWarningCode::DngMemoryHeld, id)]);
        let v = serde_json::to_value(&report).unwrap();
        assert_eq!(v["interrupted"][0]["why"], "volumeNotResponding");
        assert_eq!(v["interrupted"][1]["why"], "outcomeUnknown");
        assert_eq!(v["interrupted"][1]["folder"], "/lib/2026");
        assert_eq!(v["interrupted"][2]["why"], "schedulerStopped");
        assert_eq!(v["warnings"][0]["code"], "dngMemoryHeld");
        // with nothing interrupted the field is left out
        let none = ImportReport::default();
        assert!(serde_json::to_value(&none).unwrap().get("interrupted").is_none());
    }

    fn unread_paths(n: usize) -> Vec<String> {
        (0..n).map(|i| std::env::temp_dir().join(format!("lcc-probe-progress-{i}.jpg")).to_string_lossy().into()).collect()
    }

    /// Reading the files of a large import (a Lightroom catalog's originals) reported nothing:
    /// the progress stood still at "14 of 24554" for as long as it took.
    #[test]
    fn prepare_counts_the_files_it_reads() {
        use std::sync::atomic::Ordering::Relaxed;
        let mut s = Session::new();
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (seen_in_probe, done_in_probe) = (seen.clone(), std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Add, ..ImportOptions::default() }).unwrap();
        let (done, last) = (job.read_done.clone(), done_in_probe.clone());
        job.probe = Some(std::sync::Arc::new(move |_: &str| {
            seen_in_probe.fetch_add(1, Relaxed);
            last.fetch_max(done.load(Relaxed), Relaxed);
            Ok(ProbeInfo { format: "JPEG".into(), ..ProbeInfo::default() })
        }));
        let prepared = job.prepare(&unread_paths(40), &std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
        assert_eq!(prepared.items.len(), 40);
        assert_eq!(seen.load(Relaxed), 40);
        assert!(done_in_probe.load(Relaxed) > 0, "progress moves while files are read");
        assert_eq!((job.read_done.load(Relaxed), job.read_total.load(Relaxed)), (40, 40), "every file read is counted");
        assert_eq!((job.done.load(Relaxed), job.total.load(Relaxed)), (40, 40), "handling them is counted on its own");
    }

    /// Cancel had no effect until every file had been read.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn cancel_stops_reading_files() {
        use std::sync::atomic::Ordering::Relaxed;
        let mut s = Session::new();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut job = ImportJob::new(&mut s, ImportOptions { mode: ImportMode::Add, ..ImportOptions::default() }).unwrap();
        let (seen_in_probe, cancel_in_probe) = (seen.clone(), cancel.clone());
        job.probe = Some(std::sync::Arc::new(move |_: &str| {
            seen_in_probe.fetch_add(1, Relaxed);
            cancel_in_probe.store(true, Relaxed);
            Ok(ProbeInfo { format: "JPEG".into(), ..ProbeInfo::default() })
        }));
        let paths = unread_paths(400);
        // the files' volume in the process's pool, and its limit: its calls' `workers()` until
        // measured, then what it learned (other tests in this process can raise it, up to the
        // I/O cap); read before and after
        let ctx = crate::io_sched::IoContext::global();
        let mounts = ctx.mounts.fresh(ctx.shared.clock.as_ref(), ctx.mount_wait);
        let key = paths.first().map(|p| lcc_catalog::folders::volume_key(p, &mounts));
        let limit = || key.as_ref().and_then(|k| ctx.shared.learned(k)).map_or(0, |l| l.limit);
        let before = limit();
        let prepared = job.prepare(&paths, &cancel);
        // at most the files one admission round had started before the pool saw the cancel the
        // first read set: the volume's limit
        let bound = workers(usize::MAX).max(before).max(limit());
        assert!(seen.load(Relaxed) <= bound, "read {} files after cancel (limit {bound})", seen.load(Relaxed));
        assert!(prepared.items.is_empty());
    }

    /// The guesses made ahead of planning agree with how planning sorts each kind of file: a
    /// file is read ahead exactly when sorting makes it a file to do (and the scan left no
    /// probe of it), and only a browsed record joining where it is has its hash checked first.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_guesses_ahead_of_planning_agree_with_sorting() {
        let dest = std::env::temp_dir().join(format!("lcc-known-{}", std::process::id()));
        let inside = dest.join("in.jpg").to_string_lossy().into_owned();
        for local in [false, true] {
            let mut s = Session::new().with_fs();
            let opts = ImportOptions { mode: ImportMode::Copy, destination: Some(dest.to_string_lossy().into_owned()), local, ..Default::default() };
            let mut job = ImportJob::new(&mut s, opts).unwrap();
            job.by_path.insert("/x/browsed.jpg".into(), (PhotoId(1), true, Some("h1".into())));
            job.by_path.insert(inside.clone(), (PhotoId(2), true, Some("h2".into())));
            job.by_path.insert("/x/library.jpg".into(), (PhotoId(3), false, None));
            job.cache.insert("/x/scanned.jpg".into(), ProbeInfo::default());
            for f in ["/x/new.jpg", "/x/browsed.jpg", inside.as_str(), "/x/library.jpg", "/x/scanned.jpg"] {
                let (may_read, hash) = (job.may_read(f), job.promote_hash(f).map(str::to_string));
                let cached = job.cache.contains_key(f);
                let sorted = job.sort_file(f.to_string(), &mut HashMap::new());
                let todo = matches!(sorted, Sorted::Todo(_));
                assert_eq!(may_read, todo && !cached, "local {local}: {f}");
                let promoted = matches!(sorted, Sorted::Item(PreparedItem::Promote(..)));
                assert_eq!(hash.is_some(), promoted, "local {local}: {f}");
            }
        }
    }
}

#[cfg(test)]
mod held_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    /// Only the companions of the asking file's name are looked at, each once, and none after a cancel.
    #[test]
    fn held_companions_are_looked_at_once_and_only_those_of_the_name() {
        let dir = lcc_testkit::TempDir::new("lcc-held-companions");
        let write = |at: &str, bytes: &[u8]| {
            let path = dir.join(at);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, bytes).unwrap();
            path
        };
        let mut held = HeldCompanions::default();
        for (n, (at, bytes)) in [("a/r.JPG", &b"one"[..]), ("b/r.jpg", b"four"), ("b/other.JPG", b"one")].iter().enumerate() {
            let jpeg = write(at, bytes);
            let name = jpeg.file_name().unwrap().to_string_lossy().to_lowercase();
            held.by_name.entry(name).or_default().unseen.push((jpeg.to_string_lossy().to_string(), PhotoId(n as u64)));
        }
        let (running, stopped) = (AtomicBool::new(false), AtomicBool::new(true));
        let card = write("card/R.JPG", b"four");
        assert_eq!(held.holds(&card, &stopped), None);
        assert_eq!(held.by_name["r.jpg"].unseen.len(), 2, "nothing is looked at once cancelled");
        assert_eq!(held.holds(&card, &running), Some(PhotoId(1)));
        assert!(held.by_name["r.jpg"].unseen.is_empty());
        assert_eq!(held.by_name["other.jpg"].unseen.len(), 1, "another name's are left alone");
        // the sizes seen are kept: a companion that has grown since is not looked at again
        write("a/r.JPG", b"seven!!");
        assert_eq!(held.holds(&write("card2/r.JPG", b"seven!!"), &running), None);
        // same size, other bytes
        assert_eq!(held.holds(&write("card3/r.JPG", b"five"), &running), None);
    }
}
