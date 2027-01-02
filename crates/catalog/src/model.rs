use std::sync::Arc;

use lcc_develop::{DevelopSettings, WbMode};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PhotoId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AlbumId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StackId(pub u64);

/// Grouped under `photos[0]` (top).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stack {
    pub id: StackId,
    /// `photos[0]` = top; >= 2 members.
    pub photos: Vec<PhotoId>,
    /// Collapsed shows only top photo in grid.
    #[serde(default)]
    pub collapsed: bool,
}

impl Stack {
    /// The photo on top of the stack; `None` for a stack without members (none is kept: [`crate::Catalog::repair`] takes it
    /// off when a catalog loads).
    pub fn top(&self) -> Option<PhotoId> {
        self.photos.first().copied()
    }
    pub fn position(&self, id: PhotoId) -> Option<usize> {
        self.photos.iter().position(|p| *p == id)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    #[default]
    Image,
    Raw,
    Video,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flag {
    #[default]
    None,
    Pick,
    Reject,
}

impl Flag {
    pub fn parse(s: &str) -> Option<Flag> {
        match s.to_ascii_lowercase().as_str() {
            "pick" | "picked" | "flagged" => Some(Flag::Pick),
            "reject" | "rejected" => Some(Flag::Reject),
            "none" | "unflagged" | "" => Some(Flag::None),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorLabel {
    Red,
    Yellow,
    Green,
    Blue,
    Purple,
}

impl ColorLabel {
    pub const ALL: [ColorLabel; 5] = [ColorLabel::Red, ColorLabel::Yellow, ColorLabel::Green, ColorLabel::Blue, ColorLabel::Purple];
    pub fn parse(s: &str) -> Option<ColorLabel> {
        ColorLabel::ALL.into_iter().find(|c| format!("{c:?}").eq_ignore_ascii_case(s))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Source {
    /// Disk (native) or browser storage (web).
    File { path: String },
    /// Procedural `lcc-scenes` id.
    Demo { scene: u32 },
}

/// IPTC / XMP `xmpRights:Marked`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CopyrightStatus {
    #[default]
    Unknown,
    Copyrighted,
    PublicDomain,
}

impl CopyrightStatus {
    pub const ALL: [CopyrightStatus; 3] = [CopyrightStatus::Unknown, CopyrightStatus::Copyrighted, CopyrightStatus::PublicDomain];
    /// Accepts `unknown`, `copyrighted`, `publicDomain` (with spaces/hyphens/underscores).
    pub fn parse(s: &str) -> Option<CopyrightStatus> {
        match s.trim().to_ascii_lowercase().replace([' ', '-', '_'], "").as_str() {
            "unknown" | "" => Some(CopyrightStatus::Unknown),
            "copyrighted" => Some(CopyrightStatus::Copyrighted),
            "publicdomain" => Some(CopyrightStatus::PublicDomain),
            _ => None,
        }
    }
    /// Command id (`photo.setMeta` `copyrightStatus`).
    pub fn id(self) -> &'static str {
        match self {
            CopyrightStatus::Unknown => "unknown",
            CopyrightStatus::Copyrighted => "copyrighted",
            CopyrightStatus::PublicDomain => "publicDomain",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            CopyrightStatus::Unknown => "Unknown",
            CopyrightStatus::Copyrighted => "Copyrighted",
            CopyrightStatus::PublicDomain => "Public Domain",
        }
    }
    pub fn marked(self) -> Option<bool> {
        match self {
            CopyrightStatus::Unknown => None,
            CopyrightStatus::Copyrighted => Some(true),
            CopyrightStatus::PublicDomain => Some(false),
        }
    }
    pub fn from_marked(m: Option<bool>) -> CopyrightStatus {
        match m {
            None => CopyrightStatus::Unknown,
            Some(true) => CopyrightStatus::Copyrighted,
            Some(false) => CopyrightStatus::PublicDomain,
        }
    }
    pub fn is_unknown(&self) -> bool {
        *self == CopyrightStatus::Unknown
    }
}

/// Parse shutter speed (`1/250`, `0.5`, `2″`, `2"`, `30s`) in seconds; `None` if not positive/finite.
pub fn parse_shutter_seconds(s: &str) -> Option<f64> {
    let s = s.trim().trim_end_matches(['s', 'S']).trim().trim_end_matches(['″', '"', '\'', '”']).trim();
    match s.split_once('/') {
        Some((n, d)) => {
            let (n, d) = (n.trim().parse::<f64>().ok()?, d.trim().parse::<f64>().ok()?);
            (n > 0.0 && d > 0.0).then_some(n / d)
        }
        None => s.parse().ok(),
    }
    .filter(|v: &f64| v.is_finite() && *v > 0.0)
}

impl Meta {
    /// The [`Meta::gps_removed`] a record has once its position goes from `was` to `now`, given the mark it had (the one
    /// rule for it: [`crate::Op::SetMeta`] and the merge of an updated photo both read it here). Setting any position
    /// forgets the mark; clearing a position remembers it; changing nothing keeps what was.
    pub fn gps_removed_after(was: Option<(f64, f64)>, now: Option<(f64, f64)>, mark: Option<(f64, f64)>) -> Option<(f64, f64)> {
        match (was, now) {
            (_, Some(_)) => None,
            (Some(was), None) => Some(was),
            (None, None) => mark,
        }
    }

    /// Exact `exposure_time` if `shutter` still matches it, else parsed `shutter`.
    pub fn shutter_seconds(&self) -> Option<f64> {
        self.exposure_time
            .filter(|t| lcc_meta::exposure_display_of(*t).is_some_and(|text| text == self.shutter.trim()))
            .or_else(|| parse_shutter_seconds(&self.shutter))
    }
}

/// Omit `make` if `model` already starts with it.
pub fn camera_label(make: &str, model: &str) -> String {
    let (make, model) = (make.trim(), model.trim());
    if make.is_empty() {
        return model.to_string();
    }
    if model.is_empty() {
        return make.to_string();
    }
    match model.get(..make.len()) {
        Some(head) if head.eq_ignore_ascii_case(make) => model.to_string(),
        _ => format!("{make} {model}"),
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Meta {
    pub camera: String,
    /// EXIF Make and Model as read, kept separately for exports (issue #1618); `camera` is the
    /// display label. Left out of the catalog JSON when empty, so older catalogs read unchanged.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub camera_make: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub camera_model: String,
    /// The camera body's serial number (Exif `BodySerialNumber`, else `CameraSerialNumber`), which tells
    /// two bodies of one model apart for their own camera profiles ([`Meta::camera_model`] says the model).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub camera_serial: String,
    /// The lens maker (Exif `LensMake`), written back on export. Left out of the catalog JSON when empty.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lens_make: String,
    pub lens: String,
    pub focal_mm: Option<f32>,
    pub aperture: Option<f32>,
    /// Shutter speed for display, from [`lcc_meta::exposure_display_of`] (`1/3`, `0.3571`, `2.5″`), or typed by hand.
    pub shutter: String,
    /// The file's exact exposure time in seconds, kept beside the rounded `shutter` text so export writes the
    /// original duration; read through [`Meta::shutter_seconds`]. Left out of the catalog JSON when unknown, so
    /// older catalogs read unchanged (upstream #1692).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_time: Option<f64>,
    pub iso: Option<u32>,
    /// Whether the flash fired (Exif `Flash`); `None` when the file does not say.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flash: Option<bool>,
    /// Exposure compensation in EV (Exif `ExposureBiasValue`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exposure_bias: Option<f32>,
    /// The lens's focal range (mm, shortest and longest), from the file's LensSpecification: the loupe's shot info
    /// adds it to a lens name that doesn't say it (OneSlips PERF-CULL-7 a5f6da85e). Left out of the catalog JSON when
    /// unknown, so older catalogs read unchanged.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lens_range: Option<(f32, f32)>,
    /// Place (sublocation, e.g. a landmark).
    pub location: String,
    pub city: String,
    pub state: String,
    pub country: String,
    /// The ISO 3166-1 alpha-2 country code (IPTC Core `Iptc4xmpCore:CountryCode`); reverse geocoding
    /// fills it when it can. Left out of the catalog JSON when empty, so older catalogs read unchanged.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub country_code: String,
    pub gps: Option<(f64, f64)>,
    /// The position (latitude, longitude) that was cleared from [`Meta::gps`], while it stays cleared: saving the
    /// sidecar removes the GPS tags it still states for that very position (a different one was written by another
    /// application later, and stays). The catalog keeps it in step on [`crate::Op::SetMeta`]: clearing a position
    /// remembers it, setting any position forgets it, so undo and redo bring it back with the position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gps_removed: Option<(f64, f64)>,
    pub title: String,
    /// The headline (IPTC Content): a brief publishable synopsis (`photoshop:Headline`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub headline: String,
    pub caption: String,
    /// Who wrote the caption (IPTC Content, `photoshop:CaptionWriter`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description_writer: String,
    /// The legacy category code (IPTC Content, `photoshop:Category`; at most three characters).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub category: String,
    /// The supplemental (other) categories (IPTC Content, `photoshop:SupplementalCategories`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supplemental_categories: Vec<String>,
    /// The IPTC subject codes (`Iptc4xmpCore:SubjectCode`; no legacy IPTC-IIM equivalent).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subject_code: Vec<String>,
    /// Accessibility text and long description.
    pub alt_text: String,
    pub extended_description: String,
    pub copyright: String,
    /// Copyright status, rights usage terms and copyright info URL (IPTC Core rights fields).
    #[serde(skip_serializing_if = "CopyrightStatus::is_unknown")]
    pub copyright_status: CopyrightStatus,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub usage_terms: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub copyright_url: String,
    pub creator: String,
    /// The creator's contact details and job title (IPTC Core creator contact info).
    #[serde(default, skip_serializing_if = "lcc_meta::CreatorContact::is_empty")]
    pub contact: lcc_meta::CreatorContact,
    pub keywords: Vec<String>,
    /// Face/pet/focus regions read from XMP (MWG-RS), on the upright (EXIF-oriented) photo.
    /// Removing or resizing one edits the catalog; a sidecar written afterwards carries them as `mwg-rs:Regions`
    /// (all but the unnamed faces Detect Faces found).
    /// Left out of the catalog JSON when empty (most photos), so older catalogs read unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<lcc_meta::Region>,
    /// Where the camera focused (read from the file's maker notes at import or Reload from Disk; Sony
    /// bodies whose files have been checked), on the upright (EXIF-oriented) photo. Read-only: never
    /// written to XMP. Left out of the catalog JSON when unknown, so older catalogs read unchanged.
    /// Catalog format 12.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<lcc_meta::FocusPoint>,
    /// What the source file says about its colour (bits per channel, colour model, ICC profile name), read from
    /// its header at import and by the background pass for photos from before; `None` = not read yet, a value
    /// with empty parts = read and nothing found. Read-only: never written to XMP. Left out of the catalog JSON
    /// when unread, so older catalogs read unchanged. Catalog format 25.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_colour: Option<lcc_meta::SourceColour>,
    /// The camera body's running image number when this photo was taken, as its maker note records it (Nikon
    /// ShutterCount). Read at import or Reload from Disk. Left out of the catalog JSON when unknown, so older catalogs
    /// read unchanged. Catalog format 31.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_number: Option<u32>,
    /// The mechanical shutter's own count, where the body records one. As [`Meta::image_number`]. Catalog format 31.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mechanical_shutter_count: Option<u32>,
    /// The settings and readings a Nikon body recorded for this frame, shown in the Info panel. Boxed: most photos
    /// have none. Catalog format 31.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera_notes: Option<Box<lcc_meta::CameraNotes>>,
    /// The body serial the maker note states, for a file whose Exif has none (Nikon DSLRs), or the one a Lightroom
    /// catalog gives, which doesn't say where it is from. Shown and searched
    /// ([`Meta::serial`]) but not what tells camera bodies apart: sensor maps and default profiles go by
    /// [`Meta::camera_serial`] and the file name. Catalog format 31.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub maker_serial: String,
    /// Set when [`Meta::lens`] is the name a maker note gives: see [`Meta::profile_lens`]. Catalog format 31.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maker_lens: Option<MakerLens>,
}

/// A lens named by a maker note, and what lens profiles go by instead (the range Exif gives, or nothing).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MakerLens {
    pub name: String,
    pub profile_name: String,
}

impl Meta {
    /// The location the library states, put into `out`: the fields [`lcc_meta::Metadata::has_location`] looks at (a blank
    /// name is none). The one place a library location field becomes a metadata one, so that a sidecar, an export and a
    /// merge never disagree about what the library's location is; a test holds it to `has_location`'s own list.
    pub fn write_location(&self, out: &mut lcc_meta::Metadata) {
        let text = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
        out.sublocation = text(&self.location);
        out.city = text(&self.city);
        out.state = text(&self.state);
        out.country = text(&self.country);
        out.country_code = text(&self.country_code);
        out.gps = self.gps.map(|(latitude, longitude)| lcc_meta::Gps { latitude, longitude, altitude: None });
    }

    /// The camera body's serial number, from Exif or else the maker note.
    pub fn serial(&self) -> &str {
        if self.camera_serial.is_empty() { &self.maker_serial } else { &self.camera_serial }
    }

    /// The lens name lens profiles are matched by loosely: [`Meta::lens`], except that a name only the maker note gives
    /// does not take part. That name is matched only exactly (the engine's `match_maker_lens`).
    pub fn profile_lens(&self) -> &str {
        match &self.maker_lens {
            Some(m) if m.name == self.lens => &m.profile_name,
            _ => &self.lens,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub name: String,
    pub created: String,
    #[serde(with = "crate::settings_ref")]
    pub settings: Arc<DevelopSettings>,
    #[serde(default)]
    pub auto: bool,
}

/// The History label prefix of a step that applied a preset.
pub const PRESET_STEP_PREFIX: &str = "Preset: ";

/// Whether a history step labelled `label` applied a named preset.
pub fn is_preset_step(label: &str) -> bool {
    label.strip_prefix(PRESET_STEP_PREFIX).is_some_and(|n| !n.trim().is_empty())
}

/// Where a photo's settings stand against the presets applied to it ([`Photo::develop_preset`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevelopPreset {
    /// No preset applied.
    Default,
    /// A named preset is the latest change.
    Specified,
    /// Adjusted after a preset.
    Custom,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryStep {
    pub label: String,
    #[serde(with = "crate::settings_ref")]
    pub settings: Arc<DevelopSettings>,
    /// The edit this step belongs to when one edit changed several photos (Auto Sync, Sync
    /// Settings, a preset or Quick Develop on a selection): the same id on each photo's step, so the
    /// whole selection can go back to it. `None`: one photo's own edit, and every step written
    /// before this existed (older builds read a step with it, ignoring the field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Photo {
    pub id: PhotoId,
    pub source: Source,
    pub file_name: String,
    #[serde(default)]
    pub kind: MediaKind,
    pub format: String,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub file_size: u64,
    /// ISO 8601 local capture time.
    #[serde(default)]
    pub captured: Option<String>,
    /// The file's modification time, when import dated the photo by it because neither the file nor
    /// its sidecar had a capture time (as Lightroom does). While [`Photo::captured`] is still this
    /// guess, it is not a capture time anyone stated: it is never written to XMP, and a capture time
    /// read from a sidecar later replaces it ([`Photo::captured_stated`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_fallback: Option<String>,
    pub imported: String,
    #[serde(default)]
    pub meta: Meta,
    #[serde(default)]
    pub rating: u8,
    #[serde(default)]
    pub flag: Flag,
    #[serde(default)]
    pub label: Option<ColorLabel>,
    #[serde(with = "crate::settings_ref")]
    pub develop: Arc<DevelopSettings>,
    #[serde(default)]
    pub edited: Option<String>,
    #[serde(default)]
    pub versions: Vec<Version>,
    #[serde(default)]
    pub history: Vec<HistoryStep>,
    /// The History step the photo's settings are at, when it isn't the latest one (Go to History
    /// Step moved back): later steps stay listed and can be returned to until a new edit drops
    /// them. `None` (and catalogs written before the cursor existed) = the latest step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_cursor: Option<usize>,
    /// In "Recently Deleted".
    #[serde(default)]
    pub deleted: bool,
    /// Seen while browsing a folder on disk (Local), not added to the library: only folder views
    /// show it until it is added.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local: bool,
    /// Video duration in seconds.
    #[serde(default)]
    pub duration: Option<f64>,
    /// Raw files: the camera's as-shot white balance (Kelvin, tint).
    #[serde(default)]
    pub as_shot_wb: Option<(f64, f64)>,
    /// Hash of the file's bytes (hex), for duplicate detection and preview-cache keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    /// A raw imported with "treat JPEGs next to raw files as companions" (issue #1692): the JPEG
    /// twin the import found beside it (same name, same folder). The companion is not a photo of
    /// its own — no separate thumbnail, no second face scan, one set of metadata (this photo's) —
    /// and travels with the raw through Copy / Move and Rename. `None` for every other photo.
    /// Catalog format 24.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub companion_jpeg: Option<String>,
    /// A raw's sensor noise, measured on its mosaic by the decode for the colour noise reduction of process V14 on
    /// (`lcc_pipeline::sensor_noise`), so the file is measured once. Written for the photo and its virtual copies (they
    /// share the file); a fact of the file, not an edit (no undo step). Catalog format 30.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sensor_noise: Option<SensorNoiseRecord>,
    /// Lens corrections embedded in the file (DNG `WarpRectilinear` / `FixVignetteRadial`), applied when
    /// "Enable Profile Corrections" is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded_lens: Option<Box<lcc_develop::EmbeddedLens>>,
    /// A virtual copy: the photo it was copied from (it shares that photo's file but has its own
    /// settings, metadata and history).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_of: Option<PhotoId>,
    /// Copy Name: a virtual copy's name ("Copy 1"), or any photo's that a Lightroom catalog gave one (some people
    /// use it as a short title). Whether a photo is a virtual copy is [`Photo::copy_of`], not this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copy_name: Option<String>,
    /// The settings import gave the photo when a user default (a raw/JPEG default preset, see
    /// the engine's import defaults) changed them from [`Photo::camera_defaults`]. They count as
    /// unedited, and Reset returns to them.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "crate::settings_ref::opt")]
    pub import_look: Option<Arc<DevelopSettings>>,
    /// The settings the photo came into the library with, where the import changed them from
    /// [`Photo::import_defaults`] (the import's presets or adjustments): where editing started,
    /// so the Before view's default. Format version 16.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "crate::settings_ref::opt")]
    pub import_state: Option<Arc<DevelopSettings>>,
    /// What the Before view shows when the user set it (Set Before: After's settings, a history
    /// step, a version, Swap); `None`: the import state ([`Photo::before_base`]). Format version 16.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "crate::settings_ref::opt")]
    pub before: Option<Arc<DevelopSettings>>,
    /// When the photo was last exported (ISO 8601 local time, set by the engine's export; `None`: never,
    /// or cleared by Photo ▸ Reset Export Status). Catalog format 17.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exported: Option<String>,
    /// A pixel-shift merge: the frames it was made from and which one is the reference. `None` for every other photo.
    /// Catalog format 19.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_sources: Option<Box<MergeSources>>,
    /// Assisted culling scores (`None` until analysed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis: Option<Analysis>,
    /// Detailed Assisted Culling report: face-aware focus, per-face eye focus/openness,
    /// reject categories (misfires, exposure issues, documents/receipts), cached burst signature,
    /// thresholds, and manual badge overrides (`None` until evaluated). Catalog format 26.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cull_report: Option<Box<CullReport>>,
    /// A raw file whose sensor data can't be decoded yet (an unsupported raw variant): why (the
    /// raw decoder's reason, e.g. "Nikon Huffman-compressed NEF …"). The photo is shown and
    /// edited from the camera's embedded JPEG preview — a rendered image with the camera's
    /// picture style baked in — so it is treated as a rendered (non-raw) source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview_only: Option<String>,
    /// The app version (`CARGO_PKG_VERSION`) whose decoder set [`Photo::preview_only`]; empty when
    /// it isn't set, and in catalogs from before format v12. A preview-only photo whose stamp
    /// differs from the running version is rechecked when its library opens (upstream issue #662):
    /// newer builds may decode the file, older ones may decode less.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub preview_checked: String,
    /// A Local record: the fingerprint of its state when the browse catalogued it, to tell
    /// whether the user changed anything since (see [`crate::local`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_baseline: Option<u64>,
    /// SHA-1 of the original file's bytes (hex), as remote services such as Immich identify
    /// assets by it. Catalog format 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha1: Option<String>,
    /// The state at the last read from / write to the XMP sidecar (see [`crate::xmp_state`]).
    /// Catalog format 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xmp: Option<crate::xmp_state::XmpStamp>,
    /// The embedded-metadata sync baseline (see [`crate::embedded_state`]). Catalog format 34.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded: Option<crate::embedded_state::EmbeddedStamp>,
    /// The file is the photo's original with metadata the app wrote into it (issue #2258): what it was before, and what
    /// it became. It says something only while [`Photo::content_hash`] is what it became
    /// ([`Photo::first_content_hash`]), so nothing has to clear it. Catalog format 34.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewritten: Option<Box<Rewritten>>,
    /// Plug-in custom metadata fields, `"<plug-in id>/<field key>"` → value: an in-memory index of
    /// what the plug-ins' own data (the source) holds for the photo, so rules can search them and
    /// sidecars carry them. Never saved with the catalog (the format doesn't change); the engine
    /// rebuilds it when a library opens and after plug-in calls ([`crate::Catalog::set_plugin_fields`]).
    #[serde(skip)]
    pub plugin_fields: std::collections::BTreeMap<String, serde_json::Value>,
    /// A video clip's stream facts, trim and poster frame (`None` for stills, and for clips imported
    /// before the video module). Catalog format 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<VideoMeta>,
}

/// Two files that hold the same picture: `to` is `from` with other metadata, written by the app ([`Photo::rewritten`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rewritten {
    /// The content hash of the file before the app first wrote into it.
    pub from: String,
    /// The content hash of the file as the app last wrote it.
    pub to: String,
}

/// The content hash that names a photo's picture (its `:dup<id>` mark included): that of the file as it was before the
/// app wrote metadata into it, when `content_hash` is of a file it wrote (`rewritten`), else `content_hash` itself.
pub fn first_content_hash<'a>(content_hash: Option<&'a str>, rewritten: Option<&Rewritten>) -> Option<std::borrow::Cow<'a, str>> {
    let hash = content_hash?;
    let (base, mark) = hash.split_at(hash.find(':').unwrap_or(hash.len()));
    Some(match rewritten.filter(|r| r.to == base && !r.from.is_empty()) {
        Some(r) => format!("{}{mark}", r.from).into(),
        None => hash.into(),
    })
}

/// A video clip: what its file holds (from a probe) plus the user's trim and poster frame.
/// Times are seconds from the clip's start.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoMeta {
    pub duration: f64,
    pub fps_num: u32,
    pub fps_den: u32,
    pub width: u32,
    pub height: u32,
    /// e.g. "h264", "hevc".
    pub codec: String,
    #[serde(default)]
    pub has_audio: bool,
    /// Trim in point; 0.0 = the start.
    #[serde(default)]
    pub trim_in: f64,
    /// Trim out point; `None` = the end.
    #[serde(default)]
    pub trim_out: Option<f64>,
    /// The poster (thumbnail) frame's time; `None` = [`VideoMeta::default_poster_time`].
    #[serde(default)]
    pub poster_time: Option<f64>,
}

/// The default poster frame sits this far into the clip, as a fraction of its duration. The catalog
/// (L3) cannot depend on the decoder crate, so this mirrors `lcc_video::DEFAULT_POSTER_FRACTION`
/// (the decoder's definition); a test in `lcc-engine` (which sees both) keeps the two equal.
pub const DEFAULT_POSTER_FRACTION: f64 = 0.1;

impl VideoMeta {
    /// Frames per second (`None` when the rate is unknown, `fps_den == 0`).
    pub fn fps(&self) -> Option<f64> {
        (self.fps_den != 0 && self.fps_num != 0).then(|| f64::from(self.fps_num) / f64::from(self.fps_den))
    }
    /// The trimmed range's end: `trim_out`, or the clip's duration.
    pub fn trim_end(&self) -> f64 {
        self.trim_out.unwrap_or(self.duration)
    }
    /// [`DEFAULT_POSTER_FRACTION`] into the clip; 0 for a duration that is not a positive number.
    pub fn default_poster_time(&self) -> f64 {
        if self.duration.is_finite() && self.duration > 0.0 { self.duration * DEFAULT_POSTER_FRACTION } else { 0.0 }
    }
    /// The poster frame's time: the chosen one or the default.
    pub fn poster(&self) -> f64 {
        self.poster_time.unwrap_or_else(|| self.default_poster_time())
    }
    /// Checks the facts and trim/poster: finite, non-negative duration, `0 <= in < out <= duration`, poster
    /// within the clip. An error message, never a panic.
    pub fn validate(&self) -> std::result::Result<(), String> {
        if !(self.duration.is_finite() && self.duration >= 0.0) {
            return Err("video duration is not a non-negative number".into());
        }
        validate_trim(self.duration, self.trim_in, self.trim_out)?;
        validate_poster(self.duration, self.poster_time)
    }
}

/// `0 <= trim_in < trim_out <= duration`, all finite.
pub fn validate_trim(duration: f64, trim_in: f64, trim_out: Option<f64>) -> std::result::Result<(), String> {
    if !trim_in.is_finite() || trim_out.is_some_and(|o| !o.is_finite()) {
        return Err("video trim is not a number".into());
    }
    let out = trim_out.unwrap_or(duration);
    if trim_in < 0.0 || trim_in >= out || out > duration {
        return Err(format!("video trim {trim_in}..{out} s is outside 0..{duration} s (in must be before out)"));
    }
    Ok(())
}

/// A poster time within `0..=duration`, finite.
pub fn validate_poster(duration: f64, time: Option<f64>) -> std::result::Result<(), String> {
    match time {
        Some(t) if !t.is_finite() => Err("video poster time is not a number".into()),
        Some(t) if t < 0.0 || t > duration => Err(format!("video poster time {t} s is outside 0..{duration} s")),
        _ => Ok(()),
    }
}

/// What assisted culling measured on a photo.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Analysis {
    /// Focus: 0 (blurred) .. 100 (crisp), from the detail in the photo's sharpest area.
    pub sharpness: f32,
    /// Exposure: share of clipped pixels, 0..1 (shadows + highlights).
    pub clipped: f32,
    /// Similar-shot group (burst), when the photo has neighbours that look alike.
    pub group: Option<u32>,
    /// The best photo of its group.
    pub best: bool,
    /// Eyes-open 0..1 from the face landmarker's eye landmarks (MediaPipe FaceMesh through the face model; a local-contrast
    /// heuristic, not an eyelid-gap measurement). Absent when no face was found, when the model was missing or failed
    /// (`photo.analyze` says which: `eyesUnavailable`), and on photos analysed before the landmarker, whose stored value
    /// came from a guess off a face box; a new `photo.analyze` replaces it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub eyes_open: Option<f32>,
    /// Aesthetic 1..10 (classical heuristic, not a NIMA head).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aesthetic: Option<f32>,
    /// Combined 0..1 cull score from classical measures.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cull_score: Option<f32>,
    /// AI aesthetic score 1..10 (issue #488; catalog format 27): the photo's CLIP embedding through a linear head
    /// (zero-shot from caption pairs, or fitted to the user's ratings). Absent until the photo is indexed and scored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai_aesthetic: Option<f32>,
    /// Suggested star rating 1..=5 from the cull score (bulk culling's starting point; the engine
    /// never applies it over a rating the user set). Absent until a run suggested one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested: Option<u8>,
    /// The Image Quality Scanner's verdict on the photo (issue #1313): the factors it measured and
    /// the score it made of them, and the Pick Flag that score asked for. `None` until a scan
    /// scored the photo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<QualityScan>,
}

/// What the Image Quality Scanner measured on a photo, and what it asked its flag and its star
/// rating to be (issue #1313; catalog format 20; format 21 added `rating_written`). The factors
/// are 0..100 where 100 is clean; `None` where a factor wasn't measured (compression on a raw
/// photo).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityScan {
    /// Sharpness (blur's inverse), 0..100 (assisted culling's focus measure).
    pub sharpness: f32,
    /// Freedom from noise, 0..100.
    pub noise: f32,
    /// Exposure, 0..100.
    pub exposure: f32,
    /// Freedom from JPEG blockiness, 0..100; absent for a raw.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<f32>,
    /// The combined 0..100 score the thresholds read. Always there; 0 with a `Pending` verdict when no factor was both
    /// weighted and measured for the photo (only compression weighted, and not measured for a raw or a JPEG over the thumbnail
    /// size): nothing was scored, and that is not a bad score. Read it through [`QualityScan::has_score`], which says so.
    pub score: f32,
    /// What the score asked the Pick Flag to be when it was scored (the engine writes the flag
    /// with this); kept so the Library can filter and sort by it without a run.
    pub verdict: QualityVerdict,
    /// The flag a scan wrote onto the photo, when it did: the engine's record of its own flag, so
    /// a later scan may change it while a flag the user set is never touched. Absent when the scan
    /// wrote none (it wasn't asked to, the photo was already flagged, or the verdict asked for no
    /// flag).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag_written: Option<Flag>,
    /// The star rating (0–5) a scan wrote onto the photo, when it did (issue #1362): the
    /// engine's record of its own rating, so a later scan may change it while a rating the user
    /// set is never touched. Absent when the scan wrote none (it wasn't asked to write ratings,
    /// the photo carried one, or the scan kept the user's). Catalog format 21.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating_written: Option<u8>,
}

impl QualityScan {
    /// Whether the scan has a score to read (the one reading every consumer of [`QualityScan::score`] shares: the Library's
    /// quality filter and sort, the `qualityScore` rule, a run's summary). `false` for the scan of a photo nothing could be
    /// scored for (no factor both weighted and measured), which is stored as score 0 with a `Pending` verdict so that it is
    /// never rejected for it. A measured score of 0 is never `Pending`: it is at or below every rejected cutoff (0..100), so
    /// its verdict is `Rejected`; that is what makes the pair an unambiguous mark without a new stored field (which would
    /// be a catalog format bump). A scan built by hand with score 0 and the default verdict reads as unscored.
    pub fn has_score(&self) -> bool {
        !(self.verdict == QualityVerdict::Pending && self.score == 0.0)
    }
}

/// What a photo's quality score asked of its Pick Flag: picked at or above the accepted cutoff,
/// rejected at or below the rejected one, left alone between them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QualityVerdict {
    /// Between the thresholds: the photo keeps its own flag (an unflagged photo stays Unflagged).
    #[default]
    Pending,
    /// At or above the accepted threshold: a Pick.
    Accepted,
    /// At or below the rejected threshold: a Reject.
    Rejected,
}

impl QualityVerdict {
    /// The verdict's name as commands and the Library use it: `accepted`, `pending`, `rejected`.
    pub fn as_str(self) -> &'static str {
        match self {
            QualityVerdict::Accepted => "accepted",
            QualityVerdict::Rejected => "rejected",
            QualityVerdict::Pending => "pending",
        }
    }

    /// The verdict of a score against the two cutoffs (each 0..100), as the scan reads them: at or
    /// above `accepted` is Accepted, at or below `rejected` is Rejected (the rejected cutoff
    /// winning a tie only when the two cross, which the scan refuses to store), else Pending.
    pub fn of(score: f32, accepted: f32, rejected: f32) -> QualityVerdict {
        if !score.is_finite() {
            return QualityVerdict::Pending;
        }
        if score <= rejected {
            QualityVerdict::Rejected
        } else if score >= accepted {
            QualityVerdict::Accepted
        } else {
            QualityVerdict::Pending
        }
    }

    /// The Pick Flag a scan writes for this verdict: what the photo had (a Pick for Accepted, a
    /// Reject for Rejected), or none at all for Pending (`None`: write the photo's own).
    pub fn flag(self) -> Option<Flag> {
        match self {
            QualityVerdict::Accepted => Some(Flag::Pick),
            QualityVerdict::Rejected => Some(Flag::Reject),
            QualityVerdict::Pending => None,
        }
    }
}

/// Current schema/scoring version written into [`CullReport::version`].
pub const CULL_REPORT_VERSION: u16 = 1;

/// Assisted Culling review badge (issue #1996).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CullBadge {
    /// Keeper candidate meeting the active focus, eye, and reject criteria.
    Select,
    /// Borderline, uncertain eyes (`Can't Tell`), or non-top burst candidate needing user review.
    #[default]
    Review,
    /// Flagged by one or more active reject criteria (soft subject/eyes, closed eyes, misfire,
    /// exposure issue, or document/receipt).
    Reject,
}

impl CullBadge {
    pub const fn as_str(self) -> &'static str {
        match self {
            CullBadge::Select => "select",
            CullBadge::Review => "review",
            CullBadge::Reject => "reject",
        }
    }

    pub fn parse(s: &str) -> Option<CullBadge> {
        if s.eq_ignore_ascii_case("select") {
            Some(CullBadge::Select)
        } else if s.eq_ignore_ascii_case("review") {
            Some(CullBadge::Review)
        } else if s.eq_ignore_ascii_case("reject") {
            Some(CullBadge::Reject)
        } else {
            None
        }
    }

    /// Priority when choosing the best candidate for the top of a burst stack (higher is better).
    pub const fn rank(self) -> u8 {
        match self {
            CullBadge::Select => 3,
            CullBadge::Review => 2,
            CullBadge::Reject => 0,
        }
    }
}

/// Eye-openness classification for a face or aggregated across a photo's subjects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EyesState {
    /// No faces were detected in the photo.
    None,
    /// Eyes appear open.
    Open,
    /// Eyes appear closed (or blinking).
    Closed,
    /// Could not determine reliably (`Can't Tell`: sunglasses, occlusion, small face, borderline score, or no eye landmarks).
    #[default]
    Uncertain,
}

impl EyesState {
    pub const fn as_str(self) -> &'static str {
        match self {
            EyesState::None => "none",
            EyesState::Open => "open",
            EyesState::Closed => "closed",
            EyesState::Uncertain => "uncertain",
        }
    }

    pub fn parse(s: &str) -> Option<EyesState> {
        if s.eq_ignore_ascii_case("none") {
            Some(EyesState::None)
        } else if s.eq_ignore_ascii_case("open") {
            Some(EyesState::Open)
        } else if s.eq_ignore_ascii_case("closed") {
            Some(EyesState::Closed)
        } else if s.eq_ignore_ascii_case("uncertain") {
            Some(EyesState::Uncertain)
        } else {
            None
        }
    }
}

/// Explicit user override on a photo's Assisted Culling badge (`cull.setBadge`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CullOverride {
    Select,
    Reject,
    /// Badge cleared explicitly by the user; preserved across threshold re-evaluation until changed.
    Cleared,
}

impl CullOverride {
    pub const fn as_str(self) -> &'static str {
        match self {
            CullOverride::Select => "select",
            CullOverride::Reject => "reject",
            CullOverride::Cleared => "cleared",
        }
    }
}

/// Which criteria triggered a photo's Assisted Culling `Reject` or `Review` state under the active thresholds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CullReasons {
    pub soft_subject: bool,
    pub soft_eyes: bool,
    pub closed_eyes: bool,
    pub eyes_uncertain: bool,
    pub misfire: bool,
    pub underexposed: bool,
    pub overexposed: bool,
    pub document: bool,
    pub burst_duplicate: bool,
}

impl CullReasons {
    /// Any active hard-reject criterion.
    pub const fn has_hard_reject(&self) -> bool {
        self.soft_subject || self.soft_eyes || self.closed_eyes || self.misfire || self.underexposed || self.overexposed || self.document
    }

    pub const fn any(&self) -> bool {
        self.has_hard_reject() || self.eyes_uncertain || self.burst_duplicate
    }

    /// Match a filter key from `Filter::cull_reason` (`"exposure"` matches either under- or over-exposed).
    pub fn matches_key(&self, key: &str) -> bool {
        match key {
            "softSubject" => self.soft_subject,
            "softEyes" => self.soft_eyes,
            "closedEyes" => self.closed_eyes,
            "eyesUncertain" => self.eyes_uncertain,
            "misfire" => self.misfire,
            "underexposed" => self.underexposed,
            "overexposed" => self.overexposed,
            "exposure" => self.underexposed || self.overexposed,
            "document" => self.document,
            "burstDuplicate" => self.burst_duplicate,
            _ => false,
        }
    }

    /// Canonical camelCase keys for all active criteria (stable order).
    pub fn keys(&self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.soft_subject {
            out.push("softSubject");
        }
        if self.soft_eyes {
            out.push("softEyes");
        }
        if self.closed_eyes {
            out.push("closedEyes");
        }
        if self.eyes_uncertain {
            out.push("eyesUncertain");
        }
        if self.misfire {
            out.push("misfire");
        }
        if self.underexposed {
            out.push("underexposed");
        }
        if self.overexposed {
            out.push("overexposed");
        }
        if self.document {
            out.push("document");
        }
        if self.burst_duplicate {
            out.push("burstDuplicate");
        }
        out
    }
}

/// Per-face focus and eye inspection score kept inside [`CullReport::faces`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FaceCullScore {
    /// Normalized bounding box `[x0, y0, x1, y1]` (0..1, origin top-left).
    pub rect: [f32; 4],
    /// Person name matched from the photo's catalog face regions, if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person: Option<String>,
    /// True when this face is at least half as wide as the largest face in the frame.
    #[serde(default)]
    pub main_subject: bool,
    /// Focus score measured inside this face box (0..100).
    pub face_sharpness: f32,
    /// Focus score measured specifically around this face's eye(s) (0..100), when measurable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eye_sharpness: Option<f32>,
    /// Eye-openness classification for this face (`Open`, `Closed`, or `Uncertain`).
    pub eyes: EyesState,
    /// Raw openness estimate (0..1), when measurable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eye_openness: Option<f32>,
    /// Sunglasses detected by the optional eye model.
    #[serde(default)]
    pub sunglasses: bool,
    /// True when populated from the optional MediaPipe eye report cache (`eye_store`).
    #[serde(default)]
    pub from_eye_model: bool,
}

/// Adjustable strictness and sensitivity thresholds for Assisted Culling evaluation.
/// Every number is in `0..=100`; higher sensitivity catches more borderline rejects.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CullThresholds {
    /// Minimum subject focus (0..100); `0` disables subject-focus rejection.
    pub subject_focus: f32,
    /// Minimum eye focus (0..100) when eye sharpness is measured; `0` disables eye-focus rejection.
    pub eye_focus: f32,
    /// Flag photos with closed eyes as Reject (and uncertain eyes as Review).
    pub require_eyes_open: bool,
    /// Evaluate eye focus and eyes-open only on main subjects (faces >= half the largest face width).
    pub main_subjects_only: bool,
    /// Detect accidental captures (lens cap, pocket, blank, uniform motion smear).
    pub detect_misfires: bool,
    /// Sensitivity (0..100) for misfire detection; higher flags more frames.
    pub misfire_sensitivity: f32,
    /// Detect severe underexposure and highlight clipping.
    pub detect_exposure: bool,
    /// Sensitivity (0..100) for exposure issues; higher flags milder deviations.
    pub exposure_sensitivity: f32,
    /// Detect photos of documents, receipts, whiteboards, or screens (with face guard).
    pub detect_documents: bool,
    /// Sensitivity (0..100) for document/receipt detection; higher flags more frames.
    pub document_sensitivity: f32,
    /// Minimum overall keeper score (0..100) required for an automatic `Select` badge.
    pub select_min: f32,
}

impl Default for CullThresholds {
    fn default() -> Self {
        Self {
            subject_focus: 35.0,
            eye_focus: 35.0,
            require_eyes_open: true,
            main_subjects_only: true,
            detect_misfires: true,
            misfire_sensitivity: 50.0,
            detect_exposure: true,
            exposure_sensitivity: 50.0,
            detect_documents: true,
            document_sensitivity: 50.0,
            select_min: 60.0,
        }
    }
}

#[inline]
fn finite_or(v: f32, fallback: f32, lo: f32, hi: f32) -> f32 {
    if v.is_finite() { v.clamp(lo, hi) } else { fallback }
}

impl CullThresholds {
    /// Convert a 0..100 sensitivity slider into the raw-score cutoff (20..95) that triggers a flag.
    /// Sensitivity 50 → cutoff 65; sensitivity 100 → cutoff 30; sensitivity 0 → disabled by caller.
    pub fn cutoff(sensitivity: f32) -> f32 {
        let s = finite_or(sensitivity, 50.0, 0.0, 100.0);
        (100.0 - 0.7 * s).clamp(20.0, 95.0)
    }

    /// Return a copy with every float finite and clamped to `0..=100`.
    pub fn sanitized(self) -> Self {
        let d = Self::default();
        Self {
            subject_focus: finite_or(self.subject_focus, d.subject_focus, 0.0, 100.0),
            eye_focus: finite_or(self.eye_focus, d.eye_focus, 0.0, 100.0),
            require_eyes_open: self.require_eyes_open,
            main_subjects_only: self.main_subjects_only,
            detect_misfires: self.detect_misfires,
            misfire_sensitivity: finite_or(self.misfire_sensitivity, d.misfire_sensitivity, 0.0, 100.0),
            detect_exposure: self.detect_exposure,
            exposure_sensitivity: finite_or(self.exposure_sensitivity, d.exposure_sensitivity, 0.0, 100.0),
            detect_documents: self.detect_documents,
            document_sensitivity: finite_or(self.document_sensitivity, d.document_sensitivity, 0.0, 100.0),
            select_min: finite_or(self.select_min, d.select_min, 0.0, 100.0),
        }
    }
}

/// Cached per-photo Assisted Culling scores, criteria breakdown, burst signature, and manual override.
/// Stored as `Option<Box<CullReport>>` on [`Photo`] (Catalog format 26) so threshold changes
/// re-evaluate badges without re-decoding image pixels.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CullReport {
    /// Scoring version ([`CULL_REPORT_VERSION`]); `0` marks a manual-only badge with no scan yet.
    #[serde(default)]
    pub version: u16,
    /// Fingerprint of the photo's source identity so relinked or replaced files invalidate the cache.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_stamp: Option<String>,
    /// Face-aware subject focus (0..100); matches `frame_focus` when no face box was measurable.
    pub subject_focus: f32,
    /// Whole-frame 90th-percentile focus score (0..100).
    pub frame_focus: f32,
    /// True when `subject_focus` was measured inside detected face boxes (ignoring bokeh background).
    #[serde(default)]
    pub face_aware: bool,
    /// Lowest eye-focus score (0..100) across the evaluated subject faces, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eye_focus: Option<f32>,
    /// Aggregate eye state across the evaluated subject faces (`None` when no faces exist).
    pub eyes: EyesState,
    /// Accidental-capture likelihood (0..100; lens cap, pocket, blank, severe uniform smear).
    pub misfire: f32,
    /// Underexposure severity (0..100).
    pub underexposed: f32,
    /// Overexposure / highlight-clipping severity (0..100).
    pub overexposed: f32,
    /// Document / receipt / screen likelihood (0..100; dampened when faces exist).
    pub document: f32,
    /// Share of clipped pixels (0..1).
    pub clipped: f32,
    /// Classical aesthetic heuristic (1..10).
    pub aesthetic: f32,
    /// Combined overall keeper score (0..100).
    pub overall: f32,
    /// Burst/similarity group number from the latest run (`None` when ungrouped).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burst_group: Option<u32>,
    /// True when this photo ranked best in its `burst_group`.
    #[serde(default)]
    pub burst_best: bool,
    /// Quantized 8 × 8 luminance signature (64 bytes) cached for zero-decode burst re-stacking.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signature_q: Vec<u8>,
    /// Per-face focus and eye breakdown (sorted largest face first).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub faces: Vec<FaceCullScore>,
    /// Automatic badge calculated from raw scores against `thresholds`.
    pub auto_badge: CullBadge,
    /// User's explicit override (`Select`, `Reject`, or `Cleared`), taking precedence over `auto_badge`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manual: Option<CullOverride>,
    /// Criteria triggered under `thresholds`.
    #[serde(default)]
    pub reasons: CullReasons,
    /// Thresholds that produced `auto_badge` and `reasons`.
    #[serde(default)]
    pub thresholds: CullThresholds,
}

impl CullReport {
    /// Minimal placeholder report created when the user assigns a manual badge to an unscanned photo.
    pub fn manual_only(manual: CullOverride) -> Self {
        let auto_badge = match manual {
            CullOverride::Select => CullBadge::Select,
            CullOverride::Reject => CullBadge::Reject,
            CullOverride::Cleared => CullBadge::Review,
        };
        Self {
            version: 0,
            content_stamp: None,
            subject_focus: 0.0,
            frame_focus: 0.0,
            face_aware: false,
            eye_focus: None,
            eyes: EyesState::None,
            misfire: 0.0,
            underexposed: 0.0,
            overexposed: 0.0,
            document: 0.0,
            clipped: 0.0,
            aesthetic: 1.0,
            overall: 0.0,
            burst_group: None,
            burst_best: false,
            signature_q: Vec::new(),
            faces: Vec::new(),
            auto_badge,
            manual: Some(manual),
            reasons: CullReasons::default(),
            thresholds: CullThresholds::default(),
        }
    }

    /// True when this report carries measured pixel scores (not only a manual badge placeholder).
    pub const fn is_measured(&self) -> bool {
        self.version > 0
    }

    /// The visible badge, honoring any manual override (`None` when explicitly cleared).
    pub const fn effective_badge(&self) -> Option<CullBadge> {
        match self.manual {
            Some(CullOverride::Select) => Some(CullBadge::Select),
            Some(CullOverride::Reject) => Some(CullBadge::Reject),
            Some(CullOverride::Cleared) => None,
            None => Some(self.auto_badge),
        }
    }

    /// Filter/rule key: `"select"`, `"review"`, `"reject"`, or `"cleared"`.
    pub const fn badge_key(&self) -> &'static str {
        match self.effective_badge() {
            Some(b) => b.as_str(),
            None => "cleared",
        }
    }

    /// Ensure every stored float is finite and clamped into its documented domain so the catalog's
    /// finite-number check always accepts the record.
    pub fn sanitize(&mut self) {
        self.subject_focus = finite_or(self.subject_focus, 0.0, 0.0, 100.0);
        self.frame_focus = finite_or(self.frame_focus, 0.0, 0.0, 100.0);
        self.eye_focus = self.eye_focus.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0));
        self.misfire = finite_or(self.misfire, 0.0, 0.0, 100.0);
        self.underexposed = finite_or(self.underexposed, 0.0, 0.0, 100.0);
        self.overexposed = finite_or(self.overexposed, 0.0, 0.0, 100.0);
        self.document = finite_or(self.document, 0.0, 0.0, 100.0);
        self.clipped = finite_or(self.clipped, 0.0, 0.0, 1.0);
        self.aesthetic = finite_or(self.aesthetic, 1.0, 1.0, 10.0);
        self.overall = finite_or(self.overall, 0.0, 0.0, 100.0);
        for f in &mut self.faces {
            for edge in &mut f.rect {
                *edge = finite_or(*edge, 0.0, 0.0, 1.0);
            }
            f.face_sharpness = finite_or(f.face_sharpness, 0.0, 0.0, 100.0);
            f.eye_sharpness = f.eye_sharpness.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0));
            f.eye_openness = f.eye_openness.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 1.0));
        }
        self.thresholds = self.thresholds.sanitized();
    }

    /// Re-evaluate `eyes`, `eye_focus`, `reasons`, and `auto_badge` directly from the cached raw
    /// scores under `thresholds`. Never alters `self.manual`.
    pub fn evaluate(&mut self, thresholds: CullThresholds) {
        let t = thresholds.sanitized();
        self.sanitize();
        self.thresholds = t;
        if !self.is_measured() {
            return;
        }
        let has_main = self.faces.iter().any(|f| f.main_subject);
        let mut any_face = false;
        let mut any_closed = false;
        let mut any_uncertain = false;
        let mut min_eye: Option<f32> = None;
        for face in &self.faces {
            if t.main_subjects_only && has_main && !face.main_subject {
                continue;
            }
            any_face = true;
            match face.eyes {
                EyesState::Closed => any_closed = true,
                EyesState::Uncertain => any_uncertain = true,
                EyesState::Open | EyesState::None => {}
            }
            if let Some(es) = face.eye_sharpness {
                min_eye = Some(min_eye.map_or(es, |cur| cur.min(es)));
            }
        }
        self.eyes = if !any_face {
            EyesState::None
        } else if any_closed {
            EyesState::Closed
        } else if any_uncertain {
            EyesState::Uncertain
        } else {
            EyesState::Open
        };
        self.eye_focus = min_eye;

        let reasons = CullReasons {
            soft_subject: t.subject_focus > 0.0 && self.subject_focus < t.subject_focus,
            soft_eyes: t.eye_focus > 0.0 && self.eye_focus.is_some_and(|e| e < t.eye_focus),
            closed_eyes: t.require_eyes_open && self.eyes == EyesState::Closed,
            eyes_uncertain: t.require_eyes_open && self.eyes == EyesState::Uncertain,
            misfire: t.detect_misfires && t.misfire_sensitivity > 0.0 && self.misfire >= CullThresholds::cutoff(t.misfire_sensitivity),
            underexposed: t.detect_exposure && t.exposure_sensitivity > 0.0 && self.underexposed >= CullThresholds::cutoff(t.exposure_sensitivity),
            overexposed: t.detect_exposure && t.exposure_sensitivity > 0.0 && self.overexposed >= CullThresholds::cutoff(t.exposure_sensitivity),
            document: t.detect_documents && t.document_sensitivity > 0.0 && self.document >= CullThresholds::cutoff(t.document_sensitivity),
            burst_duplicate: self.burst_group.is_some() && !self.burst_best,
        };
        self.auto_badge = if reasons.has_hard_reject() {
            CullBadge::Reject
        } else if reasons.eyes_uncertain || reasons.burst_duplicate || self.overall < t.select_min {
            CullBadge::Review
        } else {
            CullBadge::Select
        };
        self.reasons = reasons;
    }

    /// Sorting rank tuple for picking the best shot in a burst stack (higher is better).
    pub fn burst_rank(&self) -> (u8, i32) {
        let badge_r = self.effective_badge().map_or(1, CullBadge::rank);
        let score_r = (finite_or(self.overall, 0.0, 0.0, 100.0) * 100.0).round() as i32;
        (badge_r, score_r)
    }
}

/// Raw formats whose files carry vendor white-balance multipliers but no colour matrices: their starting
/// look is fitted to the file's own JPEG (the engine's `camera_preview::file_local_look` lists the same
/// formats). `format` is the file's extension or Lightroom's `fileFormat` name, in any case. Whether such a
/// file's white balance is edited relative to its as-shot look or in Kelvin depends on the camera:
/// [`relative_wb_camera`].
pub fn relative_wb_format(format: &str) -> bool {
    ["ARW", "NEF", "NEFX", "NRW", "RW2", "RWL", "RAW", "RAF", "CR3", "CR2", "PEF", "SRW", "ORF", "ERF", "CRW", "MRW"]
        .iter()
        .any(|f| format.eq_ignore_ascii_case(f))
}

/// Whether a raw of `format` (its extension) carries a lens correction that starts on: DNG, RW2 / RWL and RAF
/// (see [`Photo::lens_correction_built_in`], which also covers a camera's own correction, marked on the record).
pub fn lens_built_in_format(format: &str) -> bool {
    ["DNG", "RW2", "RWL", "RAF"].iter().any(|f| format.eq_ignore_ascii_case(f))
}

/// [`Photo::lens_correction_built_in`] of a file of `format` whose data carry `lens`.
pub fn lens_correction_built_in(format: &str, lens: Option<&lcc_develop::EmbeddedLens>) -> bool {
    lens.is_some_and(|lens| lens.on_by_default || lens_built_in_format(format))
}

/// Whether a raw of `format` shot on `camera` (Exif make and model, as [`Meta::camera`] keeps them) is developed
/// with a white balance relative to its as-shot look (6500 K / 0 means as shot, as for rendered photographs):
/// a file without colour matrices ([`relative_wb_format`]) whose camera has none measured either, nor
/// white-balance presets to read Kelvin from. A camera with matrices in `lcc_raw::spectral` edits in Kelvin:
/// the matrices turn its as-shot multipliers into a temperature, and the slider back, while its colour look stays
/// whatever the file's fit gives (upstream #730). A camera in `lcc_raw::kelvin_presets` does the same through
/// its own presets, and a camera with matrices in the camera database (`lcc_camdb`: dcraw's table and others)
/// through those. The engine's render path (`files.rs`) decides the same way from the file; both must agree.
pub fn relative_wb_camera(format: &str, camera: &str) -> bool {
    relative_wb_camera_as(format, camera, "")
}

/// [`relative_wb_camera`] for a photo whose camera-profile choice is `choice` (`profile.camera`): a raw
/// developed through a `.dcp` has colour matrices and edits in Kelvin.
pub fn relative_wb_camera_as(format: &str, camera: &str, choice: &str) -> bool {
    relative_wb_camera_with_lens(format, camera, choice, "")
}

/// [`relative_wb_camera_as`] for a photo taken with `lens` (`Meta::lens`, empty when unknown): the decoder resolves a
/// calibrated camera profile with the photo's lens, so a camera calibrated lens by lens edits in Kelvin on the photos
/// of those lenses and the header must say the same before anything is decoded (Auto Sync reads the others' scale from it).
pub fn relative_wb_camera_with_lens(format: &str, camera: &str, choice: &str, lens: &str) -> bool {
    relative_wb_format(format)
        && lcc_raw::dcp::resolve_camera_lens(choice, camera, Some(lens).filter(|l| !l.is_empty())).is_none()
        && lcc_raw::spectral::find_camera(camera).is_none()
        && !lcc_raw::kelvin_presets::covers_camera(camera)
        && !lcc_camdb::has_matrices_camera(camera)
}

/// This build's version: what a photo's [`Photo::preview_checked`] stamp is compared with. Every
/// workspace crate shares one version, so it is the app's.
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The [`Photo::preview_checked`] stamp for a `preview_only` decided by this build: its version
/// when the photo is preview-only, empty otherwise.
pub fn preview_stamp(preview_only: &Option<String>) -> String {
    if preview_only.is_some() { APP_VERSION.to_string() } else { String::new() }
}

/// Whether `s` is a SHA-1 as [`Photo::sha1`] holds it: exactly 40 hex digits (either case, nothing
/// around them). [`crate::Op::SetSha1`] refuses anything else, so a caller filtering a probed value
/// before building the op asks this, not its own copy of the rule. It is the catalog's storage
/// rule; reading a stored value back (device sync's keys) goes through `lcc_hash::Sha1Digest`,
/// whose parser is looser (it trims, and also takes base64), so whatever this accepts parses there
/// to the same digest — the engine's `tests_reload_sha1` pins that.
pub fn is_sha1_hex(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Photo {
    /// Keep the newest [`HISTORY_LIMIT`](crate::HISTORY_LIMIT) History steps; the cursor moves with
    /// its step, or to the oldest step kept when its own is dropped. Returns how many were dropped.
    pub fn trim_history(&mut self) -> usize {
        let n = self.history.len().saturating_sub(crate::HISTORY_LIMIT);
        if n > 0 {
            self.history.drain(..n);
            self.history_cursor = self.history_cursor.map(|c| c.saturating_sub(n));
        }
        n
    }

    /// The History step the settings are at (the cursor, clamped to the list; `None` = no history).
    pub fn history_index(&self) -> Option<usize> {
        let last = self.history.len().checked_sub(1)?;
        Some(self.history_cursor.map_or(last, |c| c.min(last)))
    }

    pub fn new(id: PhotoId, source: Source, file_name: &str, format: &str, width: u32, height: u32, imported: &str) -> Photo {
        Photo {
            id,
            source,
            file_name: file_name.to_string(),
            kind: MediaKind::Image,
            format: format.to_string(),
            width,
            height,
            file_size: 0,
            captured: None,
            captured_fallback: None,
            imported: imported.to_string(),
            meta: Meta::default(),
            rating: 0,
            flag: Flag::None,
            label: None,
            develop: Arc::new(DevelopSettings::default()),
            edited: None,
            versions: Vec::new(),
            history: Vec::new(),
            history_cursor: None,
            deleted: false,
            local: false,
            duration: None,
            as_shot_wb: None,
            content_hash: None,
            companion_jpeg: None,
            sensor_noise: None,
            embedded_lens: None,
            copy_of: None,
            copy_name: None,
            import_look: None,
            import_state: None,
            before: None,
            exported: None,
            merge_sources: None,
            analysis: None,
            cull_report: None,
            preview_only: None,
            preview_checked: String::new(),
            local_baseline: None,
            sha1: None,
            xmp: None,
            embedded: None,
            rewritten: None,
            plugin_fields: Default::default(),
            video: None,
        }
    }
    /// What names the photo's picture, whatever metadata the app wrote into its file: see [`first_content_hash`].
    pub fn first_content_hash(&self) -> Option<std::borrow::Cow<'_, str>> {
        first_content_hash(self.content_hash.as_deref(), self.rewritten.as_deref())
    }
    /// The content hash the photo's file had before the app wrote metadata into it (with the `:dup<id>` mark of
    /// [`Photo::content_hash`]); `None` for every other file. A copy of that file is a copy of this photo.
    pub fn earlier_content_hash(&self) -> Option<String> {
        match self.first_content_hash() {
            Some(std::borrow::Cow::Owned(hash)) => Some(hash),
            _ => None,
        }
    }
    /// The content hash, `:dup<id>` mark included, of the photo's file in its other form, once the app has written
    /// metadata into it: that of the file before the write, or, where the photo was pointed back at such a file (a backup),
    /// that of the file as the app wrote it.
    pub fn other_content_hash(&self) -> Option<String> {
        let hash = self.content_hash.as_deref()?;
        let (base, mark) = hash.split_at(hash.find(':').unwrap_or(hash.len()));
        let written = self.rewritten.as_deref()?;
        let other = if written.to == base {
            &written.from
        } else if written.from == base {
            &written.to
        } else {
            return None;
        };
        (!other.is_empty() && other != base).then(|| format!("{other}{mark}"))
    }
    /// The content of a file that by its content hash, `hash`, is the photo's own from before or after a metadata write:
    /// the one the app first wrote into, or the one it wrote last ([`Photo::rewritten`]). Given with the photo's
    /// `:dup<id>` mark. `None` for every other file, and for a photo whose file the app never wrote.
    pub fn written_copy(&self, hash: &str) -> Option<String> {
        let hash = hash.split(':').next().filter(|h| !h.is_empty())?;
        let written = self.rewritten.as_deref()?;
        if written.from != hash && written.to != hash {
            return None;
        }
        let mark = self.content_hash.as_deref().and_then(|h| h.find(':').and_then(|at| h.get(at..))).unwrap_or_default();
        Some(format!("{hash}{mark}"))
    }
    /// The content hashes a file of this photo can have (each with its `:dup<id>` mark): that of its file now, then that
    /// of its other form ([`Photo::other_content_hash`]). Whatever looks a photo up by a file's content asks for these,
    /// so that a copy made before the app wrote metadata into the file (the card's, a backup's), or after, is still the
    /// photo.
    pub fn content_hashes(&self) -> impl Iterator<Item = String> {
        self.content_hash.clone().into_iter().chain(self.other_content_hash())
    }
    /// [`Photo::captured`], unless it is still the file-date guess import made
    /// ([`Photo::captured_fallback`]): a capture time the file, a sidecar or the user stated.
    pub fn captured_stated(&self) -> Option<&str> {
        self.captured.as_deref().filter(|c| self.captured_fallback.as_deref() != Some(*c))
    }
    /// Sets [`Photo::preview_only`] as this build decided it, with its stamp.
    pub fn set_preview_only(&mut self, preview_only: Option<String>) {
        self.preview_checked = preview_stamp(&preview_only);
        self.preview_only = preview_only;
    }
    /// A preview-only photo whose flag was set by another app version (or before stamps existed),
    /// so this build should probe its file again (upstream issue #662).
    pub fn preview_only_stale(&self) -> bool {
        self.preview_only.is_some() && self.preview_checked != APP_VERSION
    }
    /// A raw file developed from its sensor data: not a rendered image, and not a raw shown from
    /// its embedded preview ([`Photo::preview_only`]).
    pub fn develops_raw(&self) -> bool {
        self.kind == MediaKind::Raw && self.preview_only.is_none()
    }
    /// The format that decides how the photo's colour starts ([`relative_wb_format`], [`Photo::fitted_look`]): its own,
    /// except for a pixel-shift merge (a DNG that remembers its frames), whose colour is the camera's and is read like
    /// the NEFX of the same series: a NEF.
    pub fn colour_format(&self) -> &str {
        if self.merge_sources.is_some() { "NEF" } else { &self.format }
    }
    /// A raw developed from a look fitted to its own JPEG (ARW, NEF, RW2, RAF, CR3, CR2, PEF, SRW, ORF: vendor
    /// WB multipliers, no colour matrices in the file; RWL and RAW are Leica's and the oldest Panasonic bodies'
    /// names for RW2 files). The engine's `camera_preview::file_local_look` covers the same formats.
    pub fn fitted_look(&self) -> bool {
        // (a raw developed through a `.dcp` takes its colour from the profile instead)
        self.develops_raw()
            && relative_wb_format(self.colour_format())
            && lcc_raw::dcp::resolve_camera_lens(
                &self.develop.profile.camera,
                &self.meta.camera,
                Some(self.meta.lens.as_str()).filter(|l| !l.is_empty()),
            )
            .is_none()
    }
    /// White balance relative to the camera's as-shot look, as for rendered photographs: a
    /// [`Photo::fitted_look`] raw whose camera has no colour matrices measured either
    /// ([`relative_wb_camera`]). Other raws edit white balance in Kelvin.
    pub fn relative_wb(&self) -> bool {
        self.develops_raw() && relative_wb_camera_with_lens(self.colour_format(), &self.meta.camera, &self.develop.profile.camera, &self.meta.lens)
    }
    /// What [`Self::relative_wb`] depends on: photos with equal keys have the same answer.
    pub fn relative_wb_key(&self) -> (bool, &str, &str, &str, &str) {
        (self.develops_raw(), self.colour_format(), &self.meta.camera, &self.develop.profile.camera, &self.meta.lens)
    }
    /// The settings the Before view starts from: the one set by the user, else the photo as it
    /// came into the library (its import state), else its import defaults.
    pub fn before_base(&self) -> DevelopSettings {
        match self.before.as_ref().or(self.import_state.as_ref()) {
            Some(b) => (**b).clone(),
            None => self.import_defaults(),
        }
    }

    /// The develop settings import gave this photo: [`Photo::camera_defaults`], or the user's
    /// default preset applied on top of them ([`Photo::import_look`]). Like the camera defaults,
    /// in the photo's own rendering process.
    pub fn import_defaults(&self) -> DevelopSettings {
        match &self.import_look {
            Some(l) => DevelopSettings { process: self.develop.process, ..(**l).clone() },
            None => self.camera_defaults(),
        }
    }
    /// The built-in defaults for this photo, before any user default preset: raws start from
    /// their as-shot white balance; lens corrections off, except one that is built in: a format's own, or a camera's
    /// ([`Photo::lens_correction_built_in`]). They
    /// carry the photo's own rendering process ([`lcc_develop::ProcessVersion`]): which
    /// process a photo renders with is not an edit, so comparisons with its defaults (edited?
    /// still as imported?) don't change when a newer process exists. A new photo has the latest.
    pub fn camera_defaults(&self) -> DevelopSettings {
        self.camera_defaults_as(self.relative_wb())
    }
    /// [`Self::camera_defaults`] of a photo whose [`Self::relative_wb`] is `relative`: that looks the
    /// camera up by name in the camera tables and profiles, so a pass over many photos asks it once
    /// per camera ([`Self::relative_wb_key`]) instead of once per photo (issue #979).
    pub fn camera_defaults_as(&self, relative: bool) -> DevelopSettings {
        let wb = if relative { Some((6500.0, 0.0)) } else { self.as_shot_wb };
        let mut d = match wb {
            Some((t, tint)) => DevelopSettings::for_raw(t, tint),
            // (a raw edited in Kelvin whose as-shot white hasn't been read from its file yet, e.g. one imported before
            // its camera was known: still a raw's sharpening, colour noise reduction and Remove Hot Pixels)
            None if self.develops_raw() => DevelopSettings::for_raw(6500.0, 0.0),
            None => DevelopSettings::default(),
        };
        if self.develops_raw() && !relative {
            d.wb.scale = lcc_develop::WbScale::Kelvin;
        }
        if self.lens_correction_built_in() {
            d.optics.lens_profile = true;
        }
        d.process = self.develop.process;
        // Constrain Crop is the photo's own, like its process: new photos start with it as the
        // import preference says, and its value is not an edit
        d.geometry.constrain_crop = self.develop.geometry.constrain_crop;
        d
    }
    /// Whether this photo's lens correction is on before anyone asks for it: the file carries
    /// lens data ([`Photo::embedded_lens`]) and is a DNG (whose opcodes are part of the image),
    /// a Panasonic / Leica RW2 or RWL (Micro Four Thirds and fixed-lens bodies correct
    /// distortion in camera) or a Fujifilm RAF, or a record marked at import because its camera applies the
    /// correction itself (Nikon Z, [`lcc_develop::EmbeddedLens::on_by_default`]). Every other raw, including a
    /// lens the database matches (a Canon CR3, a Nikon DSLR's NEF, a Sony ARW), starts with "Enable
    /// Profile Corrections" off, as in Lightroom Classic, so browsing and culling never pay for a warp nobody asked
    /// for; the photo's own edit, a preset or the switch in Develop turns it on.
    pub fn lens_correction_built_in(&self) -> bool {
        lens_correction_built_in(&self.format, self.embedded_lens.as_deref())
    }
    /// The file name's extension without the dot, as written (`CR2` for `IMG_0042.CR2`); empty
    /// when the name has none (`README`, a dot file such as `.hidden`).
    pub fn extension(&self) -> &str {
        self.file_name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map_or("", |(_, ext)| ext)
    }
    /// Width and height in pixels of the whole frame, turned by the photo's orientation and not cut by its crop.
    pub fn uncropped_size(&self) -> (f64, f64) {
        let (w, h) = (self.width as f64, self.height as f64);
        if self.develop.orientation.swaps_axes() { (h, w) } else { (w, h) }
    }
    /// Width and height in pixels as the photo is shown: turned by its orientation and cut by its
    /// crop. Straightening and Constrain Crop shrink the crop without changing its shape, so the
    /// aspect is exact and the edges can read a little larger than an export.
    pub fn shown_size(&self) -> (f64, f64) {
        let (w, h) = self.uncropped_size();
        let r = self.develop.crop.geometry.rect;
        // a crop read from a file or an agent is hostile: no NaN, nothing outside the frame
        let part = |len: f64| if len.is_finite() { len.clamp(0.0, 1.0) } else { 1.0 };
        (w * part(r.width()), h * part(r.height()))
    }
    /// Cropped or straightened.
    pub fn is_cropped(&self) -> bool {
        !self.develop.crop.geometry.is_identity()
    }
    /// How many keywords the photo has: a hierarchical keyword (`travel|italy|rome`) is one, and
    /// the same keyword in different case or with stray spaces counts once; blank ones don't count.
    pub fn keyword_count(&self) -> usize {
        let mut seen: Vec<String> = self.meta.keywords.iter().map(|k| k.trim().to_lowercase()).filter(|k| !k.is_empty()).collect();
        seen.sort_unstable();
        seen.dedup();
        seen.len()
    }
    /// The people in the photo: the names on its face regions, trimmed, each once (names that
    /// differ only in case are one person, as first seen). Pets and unnamed faces are not people.
    pub fn people(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for r in self.meta.regions.iter().filter(|r| r.kind == lcc_meta::RegionKind::Face) {
            let Some(name) = r.name.as_deref().map(str::trim).filter(|n| !n.is_empty()) else { continue };
            if !out.iter().any(|o| o.to_lowercase() == name.to_lowercase()) {
                out.push(name);
            }
        }
        out
    }
    /// Number of detected face regions on the photo (named or unnamed).
    pub fn face_count(&self) -> usize {
        self.meta.regions.iter().filter(|r| r.kind == lcc_meta::RegionKind::Face).count()
    }
    /// In the library: not deleted and not only browsed (Local).
    pub fn in_library(&self) -> bool {
        !self.deleted && !self.local
    }
    /// Whether the photo's settings are `defaults`, As Shot counting as As Shot whatever numbers it stores: it
    /// reads the source's current white, and stored numbers can predate a decoder update or be on the relative scale
    /// of a raw imported before its camera was edited in Kelvin.
    pub fn develop_matches(&self, mut defaults: DevelopSettings) -> bool {
        self.as_shot_normalised(&mut defaults);
        *self.develop == defaults
    }
    fn as_shot_normalised(&self, defaults: &mut DevelopSettings) {
        if self.develop.wb.mode == WbMode::AsShot && defaults.wb.mode == WbMode::AsShot {
            defaults.wb = self.develop.wb;
        }
    }
    /// Edited by the user: settings differ from what import gave the photo, As Shot's stored numbers and Remove Hot
    /// Pixels aside.
    pub fn is_edited(&self) -> bool {
        self.differs_from(self.import_defaults())
    }
    /// Has adjustments: settings differ from the camera defaults, so a default preset import applied counts, which
    /// [`Photo::is_edited`] does not.
    pub fn has_adjustments(&self) -> bool {
        self.differs_from(self.camera_defaults())
    }
    fn differs_from(&self, mut defaults: DevelopSettings) -> bool {
        self.as_shot_normalised(&mut defaults);
        // Remove Hot Pixels is on for raws imported since the box exists and off for older ones
        // (upstream #4390); a photo doesn't record which it had, so neither is an edit.
        defaults.detail.nr_outliers = self.develop.detail.nr_outliers;
        // Before lens corrections started off, import turned them on for every raw with lens data
        // (a database match too): a photo with no history that differs from its defaults only
        // there is still as imported.
        if self.history.is_empty() && self.embedded_lens.is_some() && self.develop.optics.lens_profile && !defaults.optics.lens_profile {
            defaults.optics.lens_profile = true;
        }
        *self.develop != defaults && !self.develop.is_unedited()
    }
    /// Which preset the photo's develop settings come from, read from its history (`Preset: <name>` steps, as the
    /// preset commands and import write them).
    pub fn develop_preset(&self) -> DevelopPreset {
        match self.history.iter().rposition(|s| is_preset_step(&s.label)) {
            None => DevelopPreset::Default,
            Some(i) if i + 1 == self.history.len() => DevelopPreset::Specified,
            Some(_) => DevelopPreset::Custom,
        }
    }
    /// The name a virtual copy is shown with (its Copy Name), and `None` for a photo that isn't one, whatever Copy
    /// Name it carries.
    pub fn virtual_copy_name(&self) -> Option<&str> {
        self.copy_of.and(self.copy_name.as_deref())
    }
    /// Capture time if known, else import time (sort key).
    pub fn date(&self) -> &str {
        self.captured.as_deref().unwrap_or(&self.imported)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Album {
    pub id: AlbumId,
    pub name: String,
    /// Containing folder (an album with `folder = true`).
    #[serde(default)]
    pub parent: Option<AlbumId>,
    /// Folders hold albums, not photos.
    #[serde(default)]
    pub folder: bool,
    #[serde(default)]
    pub photos: Vec<PhotoId>,
    #[serde(default)]
    pub cover: Option<PhotoId>,
    /// A smart album: its photos are every (non-deleted) photo matching these rules, evaluated
    /// live; `photos` stays empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smart: Option<Box<crate::Filter>>,
    /// The Quick Collection: a regular album that B adds to (one per library).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub quick: bool,
    /// Its place among the albums of the same kind in its folder, once the user ordered them by
    /// hand (see [`crate::Catalog::album_children`]); `None`: listed by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<u32>,
    /// A saved creation (Saved Print / Book / Slideshow / Web Gallery): the album holds its photos
    /// and this its layout document. Format version 7.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creation: Option<Creation>,
    /// Custom Order: the photos in the order the user set by hand ([`crate::SortKey::Custom`],
    /// format version 9). Only members; photos added later (not listed) follow in the order they
    /// were added. Empty: no custom order yet.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub photo_order: Vec<PhotoId>,
    /// Its colour label (also a smart collection's or a set's). Format v37.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<ColorLabel>,
}

/// The layout attached to a saved-creation album.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Creation {
    /// `print`, `book`, `slideshow` or `web` (the layout crate's kind names).
    pub kind: String,
    /// The layout document as JSON (the layout crate's `Document`; opaque to the catalog).
    pub document: String,
}

/// Largest layout document stored in an album (bytes).
pub const MAX_CREATION_BYTES: usize = 16 * 1024 * 1024;
/// The kinds of saved creation.
pub const CREATION_KINDS: &[&str] = &["print", "book", "slideshow", "web"];

impl Album {
    /// A regular (manual) album.
    pub fn new(id: AlbumId, name: impl Into<String>) -> Album {
        Album {
            id,
            name: name.into(),
            parent: None,
            folder: false,
            photos: Vec::new(),
            cover: None,
            smart: None,
            quick: false,
            order: None,
            creation: None,
            photo_order: Vec::new(),
            label: None,
        }
    }
    pub fn is_creation(&self) -> bool {
        self.creation.is_some()
    }
    pub fn is_smart(&self) -> bool {
        self.smart.is_some()
    }
}

#[cfg(test)]
mod camera_label_tests {
    use super::camera_label;

    #[test]
    fn label_joins_the_parts_without_repeating_the_maker() {
        assert_eq!(camera_label("Canon", "Canon IXUS 185"), "Canon IXUS 185");
        assert_eq!(camera_label("Nothing", "Nothing Phone (3a) Pro"), "Nothing Phone (3a) Pro");
        assert_eq!(camera_label("SONY", "Sony A7 IV"), "Sony A7 IV");
        assert_eq!(camera_label("Sony", "A7 IV"), "Sony A7 IV");
        assert_eq!(camera_label(" Apple ", " iPhone 15 "), "Apple iPhone 15");
        assert_eq!(camera_label("", "Canon IXUS 185"), "Canon IXUS 185");
        assert_eq!(camera_label("Canon", ""), "Canon");
        assert_eq!(camera_label("  ", "  "), "");
    }
}

#[cfg(test)]
mod write_location_tests {
    use super::Meta;

    /// A library field put into the metadata record is one `has_location` looks at, and every one it looks at is filled:
    /// a place name added there and not mapped here fails this, as does a library field mapped to the wrong place.
    #[test]
    fn write_location_fills_exactly_what_has_location_looks_at() {
        let all = Meta {
            location: "Mill".into(),
            city: "Lyon".into(),
            state: "Rhone".into(),
            country: "France".into(),
            country_code: "FR".into(),
            gps: Some((45.75, 4.85)),
            ..Default::default()
        };
        let mut out = lcc_meta::Metadata::default();
        all.write_location(&mut out);
        for (at, name) in out.place_names().into_iter().enumerate() {
            assert!(name.as_deref().is_some_and(|v| !v.is_empty()), "place name {at} of `has_location` is not filled");
        }
        let mut names: Vec<_> = out.place_names().into_iter().flatten().cloned().collect();
        names.sort();
        assert_eq!(names, ["FR", "France", "Lyon", "Mill", "Rhone"], "each field in its own place");
        assert_eq!((out.sublocation.as_deref(), out.city.as_deref(), out.state.as_deref()), (Some("Mill"), Some("Lyon"), Some("Rhone")));
        assert_eq!((out.country.as_deref(), out.country_code.as_deref()), (Some("France"), Some("FR")));
        assert_eq!(out.gps, Some(lcc_meta::Gps { latitude: 45.75, longitude: 4.85, altitude: None }));
        // each alone is a location; a blank name and an empty library are none
        let alone: [(&str, Meta); 6] = [
            ("location", Meta { location: "x".into(), ..Default::default() }),
            ("city", Meta { city: "x".into(), ..Default::default() }),
            ("state", Meta { state: "x".into(), ..Default::default() }),
            ("country", Meta { country: "x".into(), ..Default::default() }),
            ("country code", Meta { country_code: "x".into(), ..Default::default() }),
            ("gps", Meta { gps: Some((1.0, 2.0)), ..Default::default() }),
        ];
        for (field, meta) in alone {
            let mut out = lcc_meta::Metadata::default();
            meta.write_location(&mut out);
            assert!(out.has_location(), "{field} alone is a location");
        }
        let mut out = lcc_meta::Metadata::default();
        Meta { location: " \t".into(), city: "".into(), ..Default::default() }.write_location(&mut out);
        assert!(!out.has_location());
        // it overwrites: the library's no-location is no location, whatever the record held
        let mut out = lcc_meta::Metadata {
            city: Some("old".into()),
            gps: Some(lcc_meta::Gps { latitude: 1.0, longitude: 1.0, altitude: Some(5.0) }),
            ..Default::default()
        };
        Meta::default().write_location(&mut out);
        assert!(!out.has_location());
    }
}

#[cfg(test)]
mod edited_tests {
    use super::*;
    use lcc_develop::WbScale;

    /// Upstream #4390 (issue #4255): a raw imported before Remove Hot Pixels existed has the box off, one imported
    /// since has it on: neither is an edit, and a real edit on top of either still is one.
    #[test]
    fn remove_hot_pixels_on_or_off_is_not_an_edit() {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.arw", "ARW", 10, 10, "2026-10-01T00:00:00");
        p.kind = MediaKind::Raw;
        let now = p.import_defaults();
        assert!(now.detail.nr_outliers, "a raw imported now has the box on");
        let mut before = now.clone();
        before.detail.nr_outliers = false;
        for (settings, what) in [(before, "imported before the box"), (now, "imported now")] {
            p.develop = Arc::new(settings.clone());
            assert!(!p.is_edited(), "{what}");
            let mut edited = settings;
            edited.light.exposure = 0.5;
            p.develop = Arc::new(edited);
            assert!(p.is_edited(), "{what}: an edit still is one");
        }
    }

    #[test]
    fn shutter_seconds_prefers_the_exact_time_while_the_text_still_shows_it() {
        let mut m = Meta { shutter: "0.3571".into(), exposure_time: Some(1.0 / 2.8), ..Default::default() };
        assert_eq!(m.shutter_seconds(), Some(1.0 / 2.8));
        m.shutter = "1/3".into();
        m.exposure_time = Some(1.0 / 3.0);
        assert_eq!(m.shutter_seconds(), Some(1.0 / 3.0));
        // the text no longer matches the stored time (edited by hand): the text wins
        m.shutter = "1/250".into();
        assert_eq!(m.shutter_seconds(), Some(1.0 / 250.0));
        // an older catalog without the exact time
        m.exposure_time = None;
        m.shutter = "2.5\u{2033}".into();
        assert_eq!(m.shutter_seconds(), Some(2.5));
        // the exact time stays out of the JSON when unknown, and round-trips when known
        assert!(!serde_json::to_string(&m).unwrap().contains("exposure_time"));
        m.exposure_time = Some(2.5);
        let back: Meta = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        assert_eq!((back.exposure_time, back.shutter_seconds()), (Some(2.5), Some(2.5)));
    }

    #[test]
    fn raw_with_import_settings_is_not_edited() {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.arw", "ARW", 10, 10, "2026-10-01T00:00:00");
        p.as_shot_wb = Some((5200.0, 4.0));
        p.develop = Arc::new(p.import_defaults());
        assert!(!p.is_edited(), "import look counts as unedited");
        let mut d = (*p.develop).clone();
        d.light.exposure = 0.5;
        p.develop = Arc::new(d);
        assert!(p.is_edited());
        p.develop = Arc::new(DevelopSettings::default());
        assert!(!p.is_edited(), "a full reset is unedited too");
    }

    #[test]
    fn the_process_a_photo_renders_with_is_not_an_edit() {
        use lcc_develop::ProcessVersion;
        // a photo on another process than the latest (a V1 photo once a later process is the
        // latest, or a photo saved by a newer version of the app)
        let other = ProcessVersion(ProcessVersion::LATEST.0 + 1);
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.dng", "DNG", 10, 10, "2026-10-01T00:00:00");
        p.kind = MediaKind::Raw;
        p.as_shot_wb = Some((5200.0, 4.0));
        assert_eq!(p.camera_defaults().process, ProcessVersion::LATEST, "a new photo gets the latest");
        p.develop = Arc::new(DevelopSettings { process: other, ..p.import_defaults() });
        assert_eq!((p.camera_defaults().process, p.import_defaults().process), (other, other));
        assert!(!p.is_edited(), "still as imported");
        // with a default preset's look as well
        let mut look = DevelopSettings::for_raw(5200.0, 4.0);
        look.light.exposure = 0.3;
        p.import_look = Some(Arc::new(look.clone()));
        p.develop = Arc::new(DevelopSettings { process: other, ..look });
        assert_eq!(p.import_defaults().process, other);
        assert!(!p.is_edited());
        let mut d = (*p.develop).clone();
        d.light.exposure = 1.0;
        p.develop = Arc::new(d);
        assert!(p.is_edited(), "an edit still is one");
    }

    /// NEFX joined the relative-WB formats; no other format moved, and a NEFX decides as a NEF of the same body does
    /// (what white balance a camera NEF gets in a catalog import is the same as before).
    #[test]
    fn nefx_joins_the_relative_formats_without_moving_any_other_format() {
        for format in ["ARW", "NEF", "NRW", "RW2", "RWL", "RAW", "RAF", "CR3", "CR2", "PEF", "SRW", "ORF", "ERF", "CRW", "MRW"] {
            assert!(relative_wb_format(format), "{format}");
        }
        for format in ["DNG", "MEF", "IIQ", "3FR", "FFF", "X3F", "KDC", "MOS", "JPG", "TIF", "NEFS", "NE", ".NEF", ""] {
            assert!(!relative_wb_format(format), "{format}");
        }
        assert!(relative_wb_format("nefx") && relative_wb_format("NeFx"));
        for camera in [
            "NIKON CORPORATION NIKON Z 8",
            "NIKON CORPORATION NIKON D850",
            "NIKON CORPORATION NIKON Z5_2",
            "NIKON CORPORATION NIKON Z 6_2",
            "NIKON CORPORATION NIKON Z f",
            "Acme X-1",
        ] {
            assert_eq!(relative_wb_camera("NEFX", camera), relative_wb_camera("NEF", camera), "{camera}");
        }
    }

    #[test]
    fn supported_raws_use_relative_white_balance() {
        for (name, format, relative) in [
            ("a.arw", "ARW", true),
            ("a.nef", "NEF", true),
            ("a.nrw", "nrw", true),
            ("a.nefx", "NeFx", true),
            ("a.rw2", "RW2", true),
            ("a.rwl", "RWL", true),
            ("a.raw", "RAW", true),
            ("a.raf", "rAf", true),
            ("a.cr3", "cr3", true),
            ("a.srw", "SRW", true),
            ("a.cr2", "CR2", true),
            ("a.pef", "pef", true),
            ("a.orf", "ORF", true),
            ("a.erf", "ERF", true),
            ("a.crw", "CRW", true),
            ("a.mrw", "MRW", true),
            ("a.mef", "MEF", false),
            ("a.dng", "DNG", false),
        ] {
            let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, name, format, 10, 10, "2026-10-01T00:00:00");
            p.kind = MediaKind::Raw;
            p.meta.camera = "Acme X-1".into();
            p.as_shot_wb = Some((5200.0, 4.0));
            assert_eq!(p.relative_wb(), relative, "{format}");
            assert_eq!(p.fitted_look(), relative, "{format}");
            let wb = p.camera_defaults().wb;
            assert_eq!((wb.temp, wb.tint), if relative { (6500.0, 0.0) } else { (5200.0, 4.0) }, "{format}");
            assert_eq!(wb.scale, if relative { WbScale::Legacy } else { WbScale::Kelvin }, "{format}");
            p.develop = Arc::new(DevelopSettings::for_raw(5200.0, 4.0));
            assert!(!p.is_edited(), "{format}: old As Shot values are not an edit");
            let mut custom = (*p.develop).clone();
            custom.wb.mode = WbMode::Custom;
            p.develop = Arc::new(custom);
            assert!(p.is_edited(), "{format}: Custom WB is still an edit");
            // shown from the embedded preview: a rendered image, not a relative-WB raw
            p.preview_only = Some("unsupported".into());
            assert!(!p.relative_wb() && !p.fitted_look());
        }
    }

    /// A raw without matrices in the file edits in Kelvin when its camera's matrices are measured (upstream #730):
    /// the decision reads the catalog's camera string, and the photo's defaults say which scale they are on.
    #[test]
    fn raws_of_cameras_with_measured_matrices_use_kelvin_white_balance() {
        for (camera, format, relative) in [
            ("SONY ILCE-7M3", "ARW", false),
            ("SONY ILCE-7RM4A", "ARW", false),
            ("NIKON CORPORATION NIKON D850", "NEF", false),
            ("Canon Canon EOS 5D Mark III", "CR2", false),
            ("Canon Canon EOS R6m2", "CR3", false),
            ("Canon Canon EOS R6 Mark II", "CR3", false),
            ("Canon Canon EOS R7", "CR3", false),
            ("Canon Canon EOS 20D", "CR2", false),
            ("Canon Canon EOS 2Z", "CR2", true),
            ("Panasonic DMC-GX85", "RW2", false),
            ("LEICA CAMERA AG D-LUX 7", "RWL", false),
            ("RICOH PENTAX K-3 Mark III", "PEF", false),
            ("SONY DSC-R1", "ARW", false),
            ("FUJIFILM X-T4", "RAF", false),
            ("ILCE-7M3", "ARW", false),
            ("SONY ILCE-7M2", "ARW", false),
            ("SONY ILCA-99M2", "ARW", false),
            ("SONY SLT-A33", "ARW", false),
            ("SONY ILCE-1", "ARW", false),
            ("SONY ILCE-1M2", "ARW", false),
            ("SONY ZV-E10M2", "ARW", false),
            // a Sony body only dcraw's matrix table covers: Kelvin through it
            ("SONY DSLR-A100", "ARW", false),
            ("Canon Canon EOS 350D DIGITAL", "CR2", false),
            // a body no table covers, and a Sony sensor sold under another name
            ("HASSELBLAD Lunar", "ARW", true),
            ("", "ARW", true),
            ("SONY ILCE-7M3", "DNG", false),
            ("NIKON CORPORATION NIKON Z5_2", "NEF", false),
        ] {
            let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.raw", format, 10, 10, "2026-10-01T00:00:00");
            p.kind = MediaKind::Raw;
            p.meta.camera = camera.into();
            p.as_shot_wb = Some((4986.0, -2.0));
            assert_eq!(p.relative_wb(), relative, "{camera} {format}");
            assert_eq!(relative_wb_camera(format, camera), relative, "{camera} {format}");
            assert_eq!(p.fitted_look(), ["ARW", "NEF", "CR2", "CR3", "RAF", "RW2", "RWL", "PEF"].contains(&format), "{camera} {format}");
            let wb = p.camera_defaults().wb;
            assert_eq!((wb.temp, wb.tint), if relative { (6500.0, 0.0) } else { (4986.0, -2.0) }, "{camera} {format}");
            assert_eq!(wb.scale, if relative { WbScale::Legacy } else { WbScale::Kelvin }, "{camera} {format}");
            // a photo from an older catalog: stored As Shot on the relative scale, still not an edit
            p.develop = Arc::new(DevelopSettings::for_raw(6500.0, 0.0));
            assert!(!p.is_edited(), "{camera} {format}: old As Shot values are not an edit");
            // its as-shot white not yet read through the matrices (6500 / 0 from the old import): defaults still As Shot
            p.as_shot_wb = Some((6500.0, 0.0));
            assert_eq!(p.camera_defaults().wb.mode, WbMode::AsShot);
            assert!(!p.is_edited());
        }
    }

    /// A raw whose camera is edited in Kelvin but whose as-shot white hasn't been read from its file yet (one imported
    /// before its camera was known) still starts from a raw's defaults: sharpening, colour noise reduction and Remove
    /// Hot Pixels, as import gave it. A raw shown from its embedded preview and a rendered photo don't.
    #[test]
    fn a_raw_whose_as_shot_white_is_not_read_yet_keeps_a_raws_defaults() {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "IMG_1370.CR3", "CR3", 10, 10, "2026-10-01T00:00:00");
        p.kind = MediaKind::Raw;
        p.meta.camera = "Canon Canon EOS R8".into();
        assert!(!p.relative_wb(), "the R8 is edited in Kelvin");
        assert_eq!(p.as_shot_wb, None);
        let raw = DevelopSettings::for_raw(6500.0, 0.0);
        let d = p.camera_defaults();
        assert_eq!(d.detail, raw.detail, "a raw's sharpening, noise reduction and Remove Hot Pixels");
        assert_eq!((d.wb.mode, d.wb.scale), (WbMode::AsShot, WbScale::Kelvin));
        // imported while the camera was not known yet, on the relative scale: not an edit
        p.develop = Arc::new(raw);
        assert!(!p.is_edited());
        assert!(p.develop_matches(p.camera_defaults()));
        // a raw shown from its embedded preview develops nothing from raw data: no raw defaults
        p.preview_only = Some("not decodable yet".into());
        assert_eq!(p.camera_defaults(), DevelopSettings::default());
        // nor does a rendered photo
        let jpeg = Photo::new(PhotoId(2), Source::Demo { scene: 0 }, "a.jpg", "JPEG", 10, 10, "2026-10-01T00:00:00");
        assert_eq!(jpeg.camera_defaults(), DevelopSettings::default());
    }
}

/// What a merged photo was made from (Photo Merge ▸ Pixel Shift). The merged DNG carries the same facts in its XMP
/// (`lcc_raw::merge_provenance`), so a merge imported without the catalog entry can be linked again to frames that are
/// in the library.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeSources {
    /// Version of the merge engine that made the file.
    pub engine: u32,
    /// Shots in the series.
    pub shot_count: u16,
    /// The series number (1-based) of the reference frame: the one whose metadata, colour and lens data the merge carries
    /// and which stays when the other sources are deleted. Always 1 for now.
    pub reference: u16,
    /// Merged pixels per sensor pixel (per side).
    pub scale: u16,
    pub frames: Vec<MergeSource>,
    /// How the image was merged (registered or plain, and why plain). `None` for a merge made before registration
    /// existed, whose file says nothing either.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration: Option<MergeRegistration>,
}

/// How a pixel-shift merge was made (the DNG's own XMP says the same, with the per-frame models besides).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeRegistration {
    /// The positions of the frames were measured and the image reconstructed from them (false: the camera's own pattern).
    pub registered: bool,
    /// The hold-out test of the measured positions against the camera's own pattern: `better`, `equal` or `worse`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// Why the plain merge was used, as a short code (`noTexture`, `measuredWorse`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Per-frame brightness gains were applied.
    #[serde(default)]
    pub gains: bool,
}

/// One frame of a merge.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeSource {
    /// The frame's photo in the library, when it is (still) there.
    pub photo: Option<PhotoId>,
    /// Number in the series, 1-based.
    pub index: u16,
    pub file_name: String,
    /// Capture time (ISO 8601, local).
    pub captured: String,
    /// The camera's exposure counter of the frame.
    pub counter: u32,
}

impl MergeSources {
    /// The photo of the reference frame, when it is in the library.
    pub fn reference_photo(&self) -> Option<PhotoId> {
        self.frames.iter().find(|f| f.index == self.reference).and_then(|f| f.photo)
    }
    /// The photos of the frames other than the reference, in series order.
    pub fn other_photos(&self) -> Vec<PhotoId> {
        self.frames.iter().filter(|f| f.index != self.reference).filter_map(|f| f.photo).collect()
    }
}

#[cfg(test)]
mod merged_colour_tests {
    /// A correction starts on when the camera applies it itself, or the format's own is part of the image.
    #[test]
    fn built_in_correction_is_the_cameras_or_the_formats() {
        let photo = |format: &str, on_by_default: Option<bool>| {
            let mut p = Photo::new(PhotoId(1), Source::File { path: "/x".into() }, "x", format, 8, 6, "2026-10-06T00:00:00");
            p.embedded_lens = on_by_default.map(|on_by_default| Box::new(lcc_develop::EmbeddedLens { on_by_default, ..Default::default() }));
            p
        };
        assert!(photo("NEF", Some(true)).lens_correction_built_in());
        assert!(photo("NEF", Some(true)).camera_defaults().optics.lens_profile);
        // a record that had its lens data before, or a database match on a DSLR
        assert!(!photo("NEF", Some(false)).lens_correction_built_in());
        assert!(!photo("NEF", Some(false)).camera_defaults().optics.lens_profile);
        assert!(!photo("NEF", None).lens_correction_built_in());
        assert!(photo("DNG", Some(false)).lens_correction_built_in());
        assert!(!photo("DNG", None).lens_correction_built_in());
        // older catalogs have no mark; it is not written when unset
        assert!(!serde_json::from_str::<lcc_develop::EmbeddedLens>("{}").unwrap().on_by_default);
        assert!(!serde_json::to_string(&lcc_develop::EmbeddedLens::default()).unwrap().contains("on_by_default"));
    }

    use super::*;

    fn raw(format: &str, camera: &str) -> Photo {
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.raw", format, 10, 10, "2026-10-01T00:00:00");
        p.kind = MediaKind::Raw;
        p.meta.camera = camera.into();
        p
    }

    /// A pixel-shift merge (a DNG that remembers its frames) starts its colour as the NEFX of its series does; every other
    /// DNG, and every NEF, is as it was.
    #[test]
    fn a_pixel_shift_merge_starts_its_colour_like_the_cameras_nef_and_other_dngs_do_not() {
        // a body no camera table names: its NEF edits white balance relative to as shot, which is what a merge has
        // to follow (a body with measured or tabled matrices edits in Kelvin, and so would its merge)
        let camera = "NIKON CORPORATION NIKON Z 0";
        let nef = raw("NEF", camera);
        let mut merged = raw("DNG", camera);
        merged.merge_sources = Some(Box::new(MergeSources { engine: 1, shot_count: 16, reference: 1, scale: 2, frames: vec![], registration: None }));
        let dng = raw("DNG", camera);
        assert!(nef.fitted_look() && nef.relative_wb(), "the camera's NEF");
        assert!(!dng.fitted_look() && !dng.relative_wb(), "a DNG of any other origin");
        assert_eq!((merged.fitted_look(), merged.relative_wb()), (nef.fitted_look(), nef.relative_wb()));
        assert_eq!(merged.relative_wb_key().1, nef.relative_wb_key().1);
        assert_ne!(dng.relative_wb_key().1, nef.relative_wb_key().1);
        assert_eq!(merged.camera_defaults().wb, nef.camera_defaults().wb);
        // the format the library shows and the lens correction it starts with are the DNG's own
        assert_eq!(merged.format, "DNG");
        assert_eq!(dng.colour_format(), "DNG");
    }

    /// A camera calibrated lens by lens edits white balance in Kelvin on the photos of those lenses, as the decoder
    /// decides it (it resolves the calibration with the photo's lens): the catalog's header answer must agree, or Auto
    /// Sync reads the same body's photos on two scales before they are decoded.
    #[test]
    fn a_lens_calibrated_camera_is_edited_in_kelvin_on_that_lens_only() {
        let look = std::sync::Arc::new(lcc_raw::dcp::Dcp {
            model: "LENSCAL ONE".into(),
            name: "Look".into(),
            copyright: String::new(),
            color: lcc_raw::ColorData::default(),
        });
        let others = || lcc_raw::dcp::calibrated().iter().filter(|c| c.make != "LENSCAL").map(|c| (**c).clone()).collect::<Vec<_>>();
        let mut list = others();
        list.push(lcc_raw::dcp::Calibrated {
            make: "LENSCAL".into(),
            names: vec!["LENSCAL ONE".into()],
            lens: Some("LENSCAL 24-70mm F2.8".into()),
            looks: vec![("cal:lenscal-look".into(), look)],
            default: Some("cal:lenscal-look".into()),
            own_matrix_only: false,
            gated: vec![],
        });
        lcc_raw::dcp::install_calibrated(list);
        let photo = |lens: &str| {
            let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.cr3", "CR3", 10, 10, "2026-10-01T00:00:00");
            p.kind = MediaKind::Raw;
            p.meta.camera = "LENSCAL CORP LENSCAL ONE".into();
            p.meta.lens = lens.into();
            p
        };
        let (on_it, on_another, unknown) = (photo("LENSCAL 24-70mm F2.8"), photo("LENSCAL 85mm F1.4"), photo(""));
        let answers = (on_it.relative_wb(), on_another.relative_wb(), unknown.relative_wb());
        let fitted = (on_it.fitted_look(), on_another.fitted_look(), unknown.fitted_look());
        lcc_raw::dcp::install_calibrated(others());
        assert_eq!(answers, (false, true, true), "Kelvin only where the calibration serves");
        assert_eq!(fitted, (false, true, true));
    }
}

/// A raw's sensor noise as the catalog keeps it ([`Photo::sensor_noise`]): the variance of a black-subtracted sample
/// `x` (white 1) of its mosaic is `a · x + b`, by the measurement of `version` (the decode measures again when its own
/// version is newer).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SensorNoiseRecord {
    pub a: f32,
    pub b: f32,
    pub version: u32,
}

impl SensorNoiseRecord {
    /// Whether the numbers can be a measurement: finite, not negative, below 1, not both 0.
    pub fn is_valid(&self) -> bool {
        let ok = |v: f32| v.is_finite() && (0.0..1.0).contains(&v);
        ok(self.a) && ok(self.b) && (self.a > 0.0 || self.b > 0.0)
    }
}
