//! Source proxies and render jobs.
//!
//! Sources are decoded (or generated) once per level and cached in memory LRUs: `Thumb` (≤ 512 px
//! long edge) for the grid and filmstrip, `Preview` (≤ 2560 px) for the loupe, `Full` (native
//! resolution, the last one only) for exports larger than a preview. A [`RenderJob`] is
//! self-contained and `Send`: frontends run it on a worker thread; if the source wasn't cached yet
//! the job loads it and hands it back in the [`RenderResult`] so the cache can keep it.
//!
//! Rendered thumbnails are cached too ([`lcc_preview::PreviewCache`]: memory LRU, plus a
//! disk cache in the library's `thumbs/` folder), keyed by the photo's content hash, the develop
//! settings hash, the size and [`RENDER_CACHE_VERSION`] — so reopening a library shows its grid
//! without decoding a single original, and an edit simply produces a new key.
//!
//! Opening a photo shows something at once ([`QuickJob`]): the loupe's last render for the current
//! settings (kept in the same cache under a size-independent "view" key), else the camera's
//! embedded JPEG for an unedited raw, else a thumbnail-level render — while the real render is
//! prepared. Grid thumbnails of unedited raws likewise start from the embedded preview.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use lcc_develop::{DevelopSettings, FilterStage};
use lcc_pipeline::{Quality, RenderRequest, Rendered, SourceInfo, StageCache};
use lcc_preview::{Hash128, Hasher128, Lru, PreviewCache};
use lcc_raster::{Histogram, Rgb32f, Rgba8};
use serde::{Deserialize, Serialize};

use crate::thumb_source::StoredSources;

const SETTINGS_HASH_ENTRIES: usize = 1024;

#[derive(Default)]
struct SettingsHashes {
    entries: HashMap<PhotoId, (Weak<DevelopSettings>, u64)>,
    order: VecDeque<PhotoId>,
    #[cfg(test)]
    computations: usize,
}

impl SettingsHashes {
    fn get(&mut self, id: PhotoId, settings: &Arc<DevelopSettings>) -> u64 {
        if let Some((old, hash)) = self.entries.get(&id)
            && old.as_ptr() == Arc::as_ptr(settings)
        {
            return *hash;
        }
        let hash = settings.hash64();
        #[cfg(test)]
        {
            self.computations += 1;
        }
        if !self.entries.contains_key(&id) {
            if self.entries.len() >= SETTINGS_HASH_ENTRIES
                && let Some(oldest) = self.order.pop_front()
            {
                self.entries.remove(&oldest);
            }
            self.order.push_back(id);
        }
        self.entries.insert(id, (Arc::downgrade(settings), hash));
        hash
    }
}

/// Whether a grid thumbnail job hands back a source it decoded from a smart preview or a synced thumbnail for the
/// session's cache ([`RenderJob::run`]): not on a phone, where its memory is worth more than the few ms the proxy's
/// decode at thumbnail size takes again.
const DROP_PROXY_THUMB_SOURCES: bool = cfg!(target_os = "android");

/// Bump when the pipeline's output changes, to invalidate cached thumbnails.
///
/// 95: the raw fix pass of review 20261207-446b and the one after it (`20261207-5c4c`) changed what raws render as, with
/// no setting changed: binned previews (thumbnails, fit-to-screen views, reduced-size exports) normalise each site by
/// its own black level and read a non-finite sample as 0, so a clipped highlight reads white under per-colour blacks;
/// Inpaint Opposed and Guided Laplacian treat a marked channel as a lower bound there; the defect detector's noise
/// stride and the quick test's black slack choose other photosites to correct; and a body's map is used by the crop mode
/// it was learnt in. (`camera_preview::LOOK_VERSION` 30 covers the fitted looks, which sample the binned proxy.)
///
/// 96: the DNG corrections fix pass of review 20261207-99c6 and its follow-up (`20261208-21dd`) changed what a DNG with
/// opcode lists renders as, with no setting changed: `OpcodeList1` runs on the stored samples before the
/// `LinearizationTable` (full-size and binned), at a scale of 1 on a float DNG; an opcode whose parameters are out of
/// bounds is refused (the picture is drawn without it); the binned development of gain-map, warp and vignette opcodes
/// agrees with a full-size development then binned, for an area that is not a multiple of the block (up to a few
/// per cent of gain at the edge); `FixVignetteRadial` follows the optical frame the pipeline's lens uses (a sub-pixel move of
/// every DNG and Fujifilm vignette); a Fujifilm RAF's list applies the vignette gain before the warp; and a crop one pixel
/// across is no crop in any reader (`lcc_raw::Rect::default_crop`). (`LOOK_VERSION` 31 covers the fitted looks.)
/// 98: a Nikon DSLR raw whose lens only the maker note names takes that lens's database profile, when its switch is
/// on (97 is taken by the Nikon Z corrections).
///
/// 99: process V17, the Lightroom Classic render stack (`LoadOptions::process` and its decode switches are part of what a
/// decoded raw serves; the look fit of 33 is V17's). Photos on V1 to V15 render as they did at 98.
///
/// 101: the engine/media/files fix pass of review 20261221-6439 changed what some files render as, with no setting changed:
/// a channel of +infinity decodes as the largest finite half-float value (it was 0, black), a clip with no recorded length
/// shows the decoder's own early frame as its poster (it was frame 0), a photo turned a quarter turn and cropped reads
/// the source level its turned frame needs (it read the unturned frame's, a smaller one), and the demosaic's edge constant
/// moved. The same pass keys every kept picture by what its render depends on that survives a restart ([`KeyTerms`]),
/// which is another key for a photo with a denoised picture, a Content-Aware fill or an AI mask, or whose original is not
/// there (a smart preview or a thumbnail stands in for it: [`StandIn`]).
///
/// 102: the raw-decoder fixes of review 20261223-2029 changed what some raws decode to, with no setting changed: Sony
/// SRF image area and as-shot white balance, Canon sRAW as-shot white balance and aspect crop, and some white and black
/// levels.
pub const RENDER_CACHE_VERSION: u64 = 102;

/// Thumbnails render at one of these long edges (so window/cell size changes reuse the cache).
pub const THUMB_SIZES: [usize; 4] = [128, 256, 384, 512];

/// The long edge of the `Thumb` source level: the largest of [`THUMB_SIZES`].
const THUMB_SOURCE_EDGE: usize = THUMB_SIZES[THUMB_SIZES.len() - 1];

/// The long edge of the `Preview` source level (the loupe's 2560 px).
const PREVIEW_SOURCE_EDGE: usize = 2560;

/// An output this long or shorter is served from the `Thumb` source ([`SourceLevel::for_size`]), which is
/// [`THUMB_SOURCE_EDGE`] long, so an output of 513..=520 px is upscaled from the 512 px source (a few pixels of slack
/// past the source; no reason is recorded for the 8). Pinned as it is; to hold it to 512, set this to
/// [`THUMB_SOURCE_EDGE`] and update `thumb_level_boundaries_are_pinned`.
const THUMB_UPSCALE_SLACK_EDGE: usize = 520;

/// Face tiles are rendered at a multiple of this many pixels ([`crate::Session::face_job`]): the
/// tile's size follows the thumbnail slider and the screen's scale, and without steps every size
/// in between would render (and cache) every face again.
pub const FACE_EDGE_STEP: usize = 16;

/// The edge a face tile asked to be `edge` pixels across is rendered at: the next
/// [`FACE_EDGE_STEP`], 16..=512.
pub fn face_edge(edge: usize) -> usize {
    edge.clamp(16, SourceLevel::Thumb.max_edge()).div_ceil(FACE_EDGE_STEP).saturating_mul(FACE_EDGE_STEP).min(SourceLevel::Thumb.max_edge())
}

pub fn thumb_bucket(long_edge: usize) -> usize {
    THUMB_SIZES.iter().copied().find(|s| *s >= long_edge).unwrap_or(THUMB_SOURCE_EDGE)
}

/// Memory budgets.
const THUMB_SOURCE_BYTES: usize = 384 << 20;
const RENDERED_MEM_BYTES: usize = 128 << 20;
/// Disk budget for the thumbnail cache.
pub const DISK_CACHE_BYTES: u64 = 2 << 30;
/// What one photo's previews take on disk, about: its standard preview (a 2048 px JPEG, ~1 MB)
/// and its grid thumbnails. The default disk budget grows by this per photo of the library, so
/// the built previews of a whole wedding do not prune each other while they are made.
pub const DISK_CACHE_PER_PHOTO: u64 = 3 << 19;

/// The default disk budget for a library of `photos`: [`DISK_CACHE_BYTES`], or room for every
/// photo's previews ([`DISK_CACHE_PER_PHOTO`]) when that is more.
pub fn default_disk_cache_bytes(photos: usize) -> u64 {
    DISK_CACHE_BYTES.max((photos as u64).saturating_mul(DISK_CACHE_PER_PHOTO))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceLevel {
    Thumb,
    Preview,
    /// The original at its native resolution (exports larger than a preview).
    Full,
}

impl SourceLevel {
    pub fn max_edge(self) -> usize {
        match self {
            SourceLevel::Thumb => THUMB_SOURCE_EDGE,
            SourceLevel::Preview => PREVIEW_SOURCE_EDGE,
            SourceLevel::Full => usize::MAX,
        }
    }
    /// Smallest level that can serve an output of `long_edge` pixels.
    pub fn for_size(long_edge: usize) -> SourceLevel {
        if long_edge <= THUMB_UPSCALE_SLACK_EDGE {
            SourceLevel::Thumb
        } else if long_edge <= PREVIEW_SOURCE_EDGE {
            SourceLevel::Preview
        } else {
            SourceLevel::Full
        }
    }
}

/// `s` without its crop box and straighten angle (flips and the aspect lock kept): what an
/// uncropped render (the crop tool's view) depends on.
fn without_crop(s: &DevelopSettings) -> DevelopSettings {
    let mut s = s.clone();
    s.crop.geometry = lcc_geom::CropGeometry::default();
    s
}

/// The square a face tile shows ([`crate::Session::face_job`]), in the frame after the user's
/// Rotate Left/Right: the face box carried over to that frame, the square around it (normalized),
/// its side and the frame's size in pixels.
struct FaceSquare {
    face: lcc_geom::Rect,
    rect: lcc_geom::Rect,
    side: f64,
    w: f64,
    h: f64,
}

fn face_square(p: &Photo, face: lcc_geom::Rect) -> FaceSquare {
    // `face` is on the upright (EXIF-oriented) photo; the crop is in the frame after the user's
    // Rotate Left/Right, so carry the box (and the photo's size) over to it.
    let orient = p.develop.orientation;
    let face = orient.map_norm_rect(face);
    let (w, h) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
    let (w, h) = if orient.swaps_axes() { (h, w) } else { (w, h) };
    let side = ((face.x1 - face.x0) * w).max((face.y1 - face.y0) * h) * 1.7;
    // finite, within the photo, and never wider than its short side (so the clamps below are valid)
    let side = if side.is_finite() { side.clamp(1.0, w.min(h)) } else { w.min(h) };
    let (cx, cy) = ((face.x0 + face.x1) / 2.0 * w, (face.y0 + face.y1) / 2.0 * h);
    let (cx, cy) = (if cx.is_finite() { cx } else { w / 2.0 }, if cy.is_finite() { cy } else { h / 2.0 });
    let (x0, y0) = (cx.clamp(side / 2.0, w - side / 2.0) - side / 2.0, cy.clamp(side / 2.0, h - side / 2.0) - side / 2.0);
    let rect = lcc_geom::Rect { x0: x0 / w, y0: y0 / h, x1: (x0 + side) / w, y1: (y0 + side) / h };
    FaceSquare { face, rect, side, w, h }
}

/// `inner` (normalized to the whole frame) as fractions of `outer`, clamped to it: where a box lies
/// in a picture cut to `outer`. `None` when `outer` is empty or not finite.
fn rect_within(inner: lcc_geom::Rect, outer: lcc_geom::Rect) -> Option<lcc_geom::Rect> {
    let (ow, oh) = (outer.x1 - outer.x0, outer.y1 - outer.y0);
    if !(ow.is_finite() && oh.is_finite() && ow > 0.0 && oh > 0.0) {
        return None;
    }
    let f = |v: f64, o: f64, len: f64| if v.is_finite() { ((v - o) / len).clamp(0.0, 1.0) } else { 0.0 };
    let r =
        lcc_geom::Rect { x0: f(inner.x0, outer.x0, ow), y0: f(inner.y0, outer.y0, oh), x1: f(inner.x1, outer.x0, ow), y1: f(inner.y1, outer.y0, oh) };
    (r.x1 > r.x0 && r.y1 > r.y0).then_some(r)
}

/// Pixels along the source's long edge that an output `out_long` pixels long needs: a crop shows
/// only part of the photo, so its pixels come from a source that many times larger (the source
/// level is chosen from this, or a tight crop shown at its own pixels would be a stretched preview).
/// The crop box is normalized to the frame after the user's Rotate Left/Right, so the size it is
/// multiplied by is turned the same way (the rule of [`Photo::uncropped_size`], for `settings`).
fn source_edge_needed(p: &Photo, settings: &DevelopSettings, apply_crop: bool, out_long: usize) -> usize {
    let (w, h) = (f64::from(p.width.max(1)), f64::from(p.height.max(1)));
    let (w, h) = if settings.orientation.swaps_axes() { (h, w) } else { (w, h) };
    let r = settings.crop.geometry.rect;
    let shown = if apply_crop { (r.width() * w).max(r.height() * h) } else { w.max(h) };
    if !shown.is_finite() || shown < 1.0 {
        return out_long;
    }
    let needed = out_long as f64 * w.max(h) / shown;
    if needed.is_finite() { needed.min(usize::MAX as f64 / 2.0) as usize } else { out_long }
}

/// How many source pixels an export's binned raw keeps per output pixel at least (the session's `bin_for_export`): a
/// block of 2 serves an output up to 1 / (2 × 1.15) of the sensor's long edge (3,589 px from a 45 MP sensor, 2,608
/// from 24 MP). At 1.15 the `bin_sharpness` example's worst case, a zone plate, keeps SSIM ≈ 0.96 against a full
/// demosaic, and the demo scenes ≥ 0.998.
pub const EXPORT_BIN_MARGIN: f64 = 1.15;

/// Decodes a file into a linear Rec.2020 image no larger than `max_edge` (set by the app).
pub type FileLoader = Arc<dyn Fn(&str, usize, LoadOptions) -> Result<(Rgb32f, SourceInfo), String> + Send + Sync>;

/// The photo's settings a decode depends on: decoded sources are cached with them ([`DecodedSource::options`]) and
/// decoded again when they change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadOptions {
    /// Where a raw without colour matrices takes its starting colour from (`Profile::camera_colour`).
    pub colour: lcc_develop::CameraColour,
    /// Replace a raw's single outlier photosites before developing it (`detail.nr_outliers`).
    pub outliers: bool,
    /// How a raw's colour model is chosen (`Profile::camera`): empty for its camera's default, `lc` for the app's own
    /// colour, `dcp:<id>` for an imported camera profile (`.dcp`).
    pub camera: String,
    /// Whether the camera profile's own look (tone curve, look table) comes with it ("As profile",
    /// [`DevelopSettings::keeps_camera_look`]); false: its calibration only, under one of the app's looks. Always true
    /// from [`LoadOptions::for_photo`] when the photo's camera profile has no look, so a change of look doesn't decode
    /// those photos again.
    pub camera_look: bool,
    /// Correct the raw's hot, dead and stuck pixels (`sensor.pixelFix`): the camera body's known ones
    /// and the clear ones this photo shows (`crate::files::repair_pixels`).
    pub pixel_fix: bool,
    /// Leave a raw's camera-profile tables (hue/saturation map, look table) out of the decoded pixels and hand them
    /// to the pipeline, which applies them after the white balance at the chosen white (process V17,
    /// [`lcc_pipeline::CameraColor::deferred_tables_gain`]); false: applied while decoding, at the as-shot white
    /// (V1–V7).
    pub defer_tables: bool,
    /// Demosaic a raw with the AHD that blends its candidates where noise alone would pick one
    /// ([`lcc_raw::Method::AhdBlend`], process V17); false: the outright pick of V1-V9 ([`lcc_raw::Method::Ahd`]).
    pub ahd_blend: bool,
    /// Process V17's highlight rebuild (`crate::files::rebuild_of`): fully clipped highlights
    /// [`crate::files::HIGHLIGHT_HEADROOM`] stops above the sensor's clip, and partly clipped ones in their rim's hue
    /// ([`lcc_raw::highlight::Rebuild::rim_hue`]), as Lightroom Classic shows them when Exposure goes down.
    pub highlight_headroom: bool,
    /// The photo's process number (`DevelopSettings::process`): picks a calibrated look's entry for newer processes
    /// when the camera's calibration has one (`lcc_raw::dcp::resolve_at`); the latest process by default.
    pub process: u32,
    /// How the raw's clipped highlights are rebuilt (`sensor.highlightMode`).
    pub highlight: lcc_raw::highlight::Mode,
    /// Which raw decoder reads each camera ([`crate::raw_decoder::key`] when the options were made): a raw decoded
    /// before the person chose another decoder for some camera is decoded again.
    pub decoders: u64,
    /// The file being decoded, set by the filesystem loaders: names the camera body when the raw has
    /// no serial number (`crate::sensor_maps::body_key`). Not a setting: [`DecodedSource::serves`]
    /// ignores it.
    pub path: Option<String>,
    /// An export's decode (#1377): a raw is binned by the smallest block that leaves at least `max_edge` pixels on
    /// its long side and kept at that size, so the pipeline takes it to the output in one Lanczos step
    /// ([`crate::files::export_bin_factor`]); without a block that leaves enough, the whole sensor is demosaiced and
    /// kept whole. Off: the preview levels' binning (a block that leaves 90 % of `max_edge`) and a box fit to it.
    pub keep_binned: bool,
    /// Measure a raw's sensor noise on its mosaic while it is decoded ([`lcc_pipeline::sensor_noise`]), for the colour
    /// noise reduction of process V14 on, which filters that noise. Off for an edit on V13 or earlier, which never pays
    /// for it; a source decoded without it does not serve an edit that wants it.
    pub sensor_noise: bool,
    /// Measure the noise of a merge that holds linear RGB and no mosaic ([`lcc_raw::linear_source`]) while it is decoded, for
    /// the colour noise reduction of process V16 on. Measured on every decode that wants it and never recorded in the catalog,
    /// whose sensor noise is a mosaic's. A source decoded without it does not serve an edit that wants it.
    pub linear_noise: bool,
    /// The sensor noise the catalog holds for the file (`Photo::sensor_noise`, of this build's measurement), as the bits
    /// of `a` and `b`: taken instead of measuring again. Not a setting: [`DecodedSource::serves`] ignores it.
    pub known_noise: Option<[u32; 2]>,
}

impl Default for LoadOptions {
    /// What a raw nobody has edited loads with: the options of the settings a fresh raw starts from
    /// ([`LoadOptions::fresh_raw`]), so pixel repair and the outlier pass are on. This is the one definition of the
    /// default repair: [`crate::files::MosaicRepair::default`] and [`crate::merge::MergeJob::default_repair`] are made
    /// from it, and a test pins that all three agree with the develop defaults.
    fn default() -> Self {
        LoadOptions {
            // (baked in: callers that use the decoded pixels directly, such as chart profiling, merges and the colour
            // fitter, see the camera profile's colours; photo renders decode with `for_photo`, which follows the process)
            defer_tables: false,
            ahd_blend: false,
            highlight_headroom: false,
            ..LoadOptions::fresh_raw()
        }
    }
}

impl LoadOptions {
    pub fn of(s: &DevelopSettings) -> LoadOptions {
        LoadOptions {
            colour: s.profile.camera_colour,
            outliers: s.detail.nr_outliers,
            camera: s.profile.camera.clone(),
            camera_look: s.keeps_camera_look(),
            pixel_fix: s.sensor.fixes_pixels(),
            defer_tables: s.process.process() >= lcc_develop::Process::V17,
            ahd_blend: s.process.process() >= lcc_develop::Process::V17,
            highlight_headroom: s.process.process() >= lcc_develop::Process::V17,
            process: s.process.process().version().0,
            highlight: lcc_raw::highlight::Mode::from_control(s.sensor.highlight_mode),
            decoders: crate::raw_decoder::key(),
            path: None,
            keep_binned: false,
            sensor_noise: s.process.process() >= lcc_develop::Process::V14,
            linear_noise: s.process.process() >= lcc_develop::Process::V16,
            known_noise: None,
        }
    }

    /// The options of a raw that has never been edited: [`Self::of`] the settings a new raw starts from
    /// ([`DevelopSettings::for_raw`]: Fix Hot and Dead Pixels on, Hot pixel removal on). The white balance given does
    /// not change a decode.
    pub fn fresh_raw() -> LoadOptions {
        LoadOptions::of(&DevelopSettings::for_raw(6500.0, 0.0))
    }

    /// [`Self::of`] photo `p`'s settings, `camera_look` true when its camera profile has no look of its own (then the
    /// look chosen makes no difference to the decode).
    pub fn for_photo(p: &Photo) -> LoadOptions {
        let mut o = LoadOptions::of(&p.develop);
        if !o.camera_look && !crate::camera_profiles::photo_profile(p).is_some_and(|d| d.has_look()) {
            o.camera_look = true;
        }
        // the catalog's measurement of the file, when it is this build's
        o.known_noise = p
            .sensor_noise
            .filter(|n| n.version == lcc_pipeline::sensor_noise::MEASUREMENT_VERSION && n.is_valid())
            .map(|n| [n.a.to_bits(), n.b.to_bits()]);
        o
    }

    /// These options for a decode of the file at `path`.
    pub fn at(self, path: &str) -> LoadOptions {
        LoadOptions { path: Some(path.to_string()), ..self }
    }

    /// A key for the options that change a raw's colour model (what `SourceInfo::white_scale` and `green_probe` are
    /// worked out from): the camera choice and its look, the colour to start from, and which decoder reads each
    /// camera. Two options with the same key give the same colour model for one file; this is the one definition of
    /// which options those are (`crate::files::film_inputs_of` remembers its answers by it).
    ///
    /// Every field is named: a new field fails to compile here until it is decided whether it changes the colour
    /// model. The process number does (it picks the camera profile's entry, `crate::camera_profiles::profile_for_at`), and
    /// so does whether the profile's tables are deferred (`defer_tables`: the green probe is read from the tables either
    /// applied or not). The others do not: they change the pixels (outliers, pixel repair, highlights and their
    /// rebuild, the demosaic, binning) or what is measured on them (noise), or are no setting (`path`, `known_noise`),
    /// and the colour model is read from the file's tags and the white balance alone.
    pub(crate) fn colour_model_key(&self) -> String {
        let LoadOptions {
            colour,
            camera,
            camera_look,
            decoders,
            process,
            defer_tables,
            outliers: _,
            pixel_fix: _,
            highlight: _,
            ahd_blend: _,
            highlight_headroom: _,
            path: _,
            keep_binned: _,
            sensor_noise: _,
            linear_noise: _,
            known_noise: _,
        } = self;
        format!("{camera}\u{1}{camera_look}\u{1}{colour:?}\u{1}{decoders}\u{1}{process}\u{1}{defer_tables}")
    }
}

/// [`FileLoader`] for a thumbnail: a raw file that keeps smaller copies of its raw image (Lightroom's merged DNGs)
/// develops the smallest that covers `max_edge` (set by the app); the flag says it did. Never used for an export,
/// which must render the full image.
pub type ReducedLoader = Arc<dyn Fn(&str, usize, LoadOptions) -> Result<(Rgb32f, SourceInfo, bool), String> + Send + Sync>;

/// A raw file's embedded (camera-rendered) preview as display sRGB, oriented, no larger than
/// `max_edge` (set by the app). `None`: no usable preview.
pub type PreviewLoader = Arc<dyn Fn(&str, usize) -> Option<Rgba8> + Send + Sync>;

/// Makes a photo's denoised picture when it is not cached yet (an export does not wait for the background queue):
/// `Ok(true)` once it is there, `Ok(false)` when denoise does not apply to this photo (render it plain), `Err` when it
/// should have worked and did not.
pub type MakeProduct = Arc<dyn Fn() -> Result<bool, String> + Send + Sync>;

/// A raw photo's cached AI-denoised picture (see [`crate::denoise`]): where the file is and the key it must have been
/// made with. A file that is missing, damaged or made for something else is a cache miss, never an error; a damaged
/// one is also reported to `damage`, so the session can stop counting the photo as denoised (issue #1947).
#[derive(Clone, Default)]
pub struct DenoiseSpec {
    pub product: std::path::PathBuf,
    pub key: String,
    /// Run before the picture is read, by a job that must not render without it (an export).
    pub make: Option<MakeProduct>,
    /// Where a read that finds the file damaged says so.
    pub damage: DamageLog,
}

/// Cached denoised pictures that a read found damaged (a strip failing its checksum), with why, until the session
/// takes them. Shared between the session's [`DenoiseIndex`] and the loads it starts; a poisoned lock is still used.
#[derive(Clone, Default)]
pub struct DamageLog(Arc<std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, String>>>);

impl DamageLog {
    fn lock(&self) -> std::sync::MutexGuard<'_, std::collections::HashMap<std::path::PathBuf, String>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The picture at `path` is damaged (`why`). At most one entry a file: a second report replaces the first.
    pub fn report(&self, path: &std::path::Path, why: String) {
        let mut m = self.lock();
        // (bounded: a session reads one picture at a time per job, and takes them every frame)
        if m.len() < 4096 || m.contains_key(path) {
            m.insert(path.to_path_buf(), why);
        }
    }

    /// Every report so far, emptied.
    pub fn take(&self) -> Vec<(std::path::PathBuf, String)> {
        let mut v: Vec<_> = self.lock().drain().collect();
        v.sort();
        v
    }

    /// The report for `path`, removed.
    pub fn take_path(&self, path: &std::path::Path) -> Option<String> {
        self.lock().remove(path)
    }
}

/// Decodes a raw file once and develops it twice: as usual, and from the denoised picture in `spec` when that can be
/// read (`None` when it cannot). Both are at most `max_edge` long and the same size.
pub type PairLoader = Arc<dyn Fn(&str, usize, &DenoiseSpec, LoadOptions) -> Result<(Rgb32f, Option<Rgb32f>, SourceInfo), String> + Send + Sync>;

/// A photo's denoised picture next to its plain one, and the last mix of the two that was asked for.
pub struct Twin {
    pub image: Arc<Rgb32f>,
    /// The denoised product it was read from ([`DenoiseSpec::key`]); `None` when not known.
    pub key: Option<String>,
    /// The Amount (in thousandths) and the picture mixed for it, so dragging other sliders keeps one source picture.
    mix: std::sync::Mutex<Option<(u32, Arc<Rgb32f>)>>,
}

impl Twin {
    pub fn new(image: Arc<Rgb32f>) -> Twin {
        Twin { image, key: None, mix: std::sync::Mutex::new(None) }
    }

    /// A twin read from the denoised product with key `key`.
    pub fn from_product(image: Arc<Rgb32f>, key: &str) -> Twin {
        Twin { key: Some(key.to_string()), ..Twin::new(image) }
    }

    /// Bytes reserved for the twin and its lazy mix, before either cache cost can grow.
    fn bytes(&self) -> usize {
        self.image.data.len().saturating_mul(24)
    }
}

/// Whether a photo recorded `pw` × `ph` decodes as `w` × `h` turned a quarter: the decode's shape is the record's
/// swapped (within 3 %) and clearly not the record's own (more than 10 % off). Nearly square shapes never count.
pub(crate) fn upright_size_swapped(pw: u32, ph: u32, w: usize, h: usize) -> bool {
    if pw == 0 || ph == 0 || w == 0 || h == 0 {
        return false;
    }
    let record = f64::from(pw) / f64::from(ph);
    let decoded = w as f64 / h as f64;
    let near = |a: f64, b: f64, tol: f64| (a / b - 1.0).abs() <= tol;
    (record - 1.0).abs() > 0.1 && near(decoded, 1.0 / record, 0.03) && !near(decoded, record, 0.1)
}

/// Defines [`StandIn`]: the enum, the list of its variants ([`StandIn::ALL`]) and the value each has in a key
/// ([`StandIn::term`]) from the same lines, so a variant cannot be in one and not the other, and what reads the whole set
/// (the earlier states a discard looks under, [`KeyTerms::stand_in`]'s row) is made from the list and not from a copy.
/// The values are kept on disk: never reordered or reused, and `Own` stays 0 (which leaves every key of an ordinary photo
/// as it was).
macro_rules! stand_ins {
    ($($(#[$doc:meta])* $variant:ident = $term:literal,)*) => {
        /// What backed a render of a photo: its own file, or a picture that stood in for an original that was not there.
        /// A kept picture is stored under it ([`KeyTerms::stand_in`]), so one made from a stand-in is never taken for the
        /// file's own, nor for what a better stand-in (the smart preview that arrives after the thumbnail) makes.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub enum StandIn {
            $($(#[$doc])* $variant,)*
        }

        impl StandIn {
            /// Every stand-in, the photo's own file first.
            pub const ALL: &'static [StandIn] = &[$(StandIn::$variant),*];

            /// The value this is in a key ([`KeyTerms::stand_in`]): 0 for the photo's own file, which is what leaves every
            /// key of an ordinary photo as it was. Never reordered or reused: it is kept on disk.
            pub const fn term(self) -> u64 {
                match self {
                    $(StandIn::$variant => $term,)*
                }
            }
        }
    };
}

stand_ins! {
    /// The photo's own file (every photo whose original is there).
    #[default]
    Own = 0,
    /// The thumbnail device sync brought.
    SyncThumb = 1,
    /// The photo's smart preview.
    SmartPreview = 2,
}

/// A file that stands in for an original that is not there, and which kind of stand-in it is: chosen where the file is
/// chosen ([`MediaCache::offline_fallback_with`], [`crate::smart::thumb_beside`]) from the folder it was looked for in,
/// and carried with the path from there to the decode ([`SourceRef::File::fallback`], [`SourceRef::Smart`]) and the key
/// prediction ([`MediaCache::prediction`]), so no step has to work out from a folder's name what a path is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proxy {
    pub path: std::path::PathBuf,
    /// [`StandIn::SyncThumb`] or [`StandIn::SmartPreview`] (never [`StandIn::Own`]: this is not the photo's file).
    pub stand_in: StandIn,
}

impl Proxy {
    /// The photo's smart preview at `path`.
    pub fn smart(path: std::path::PathBuf) -> Self {
        Proxy { path, stand_in: StandIn::SmartPreview }
    }

    /// The thumbnail device sync brought, at `path`.
    pub fn thumb(path: std::path::PathBuf) -> Self {
        Proxy { path, stand_in: StandIn::SyncThumb }
    }
}

/// What backed a render of a photo, down to the file: which stand-in ([`StandIn`]) and which version of its file
/// ([`crate::files::file_version`]; 0 for the photo's own file, and for a stand-in whose file's version is not known
/// yet). A kept picture is stored under it ([`KeyTerms::stand_in`] and [`KeyTerms::stand_in_file`]), so a picture made
/// from a thumbnail is not served for what the smart preview makes, nor for what a thumbnail sent again over it makes.
/// The one pair the prediction, the memo of what renders reported, the decoded source and the key written under all
/// hold, so no two of them can name the file in two ways.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Backing {
    pub stand_in: StandIn,
    pub version: u64,
}

impl Backing {
    /// The photo's own file.
    pub const OWN: Backing = Backing { stand_in: StandIn::Own, version: 0 };

    /// `stand_in` at `version` of its file. The photo's own file has no version (it is the file the photo is, whatever
    /// its content: [`pixels_key`] names that).
    pub const fn of(stand_in: StandIn, version: u64) -> Self {
        match stand_in {
            StandIn::Own => Self::OWN,
            _ => Backing { stand_in, version },
        }
    }

    /// `stand_in` with its file's version not known.
    pub const fn unversioned(stand_in: StandIn) -> Self {
        Self::of(stand_in, 0)
    }
}

/// What a render turned out to be made from and under when it ran, as against what the job that ran it was built
/// expecting: the file that backed it ([`Backing`]), the AI models installed while it ran, the denoised picture it took.
/// A job is built, waits, and runs: a model installed, replaced or removed, a better file that arrived or a denoised
/// picture that was redone in between would put the picture it makes under a key of the state it was built in, which a
/// later request in that state would be served. What a picture is kept under is made from this ([`KeptKey::for_made`]),
/// by [`RenderJob::made_by`] where the render runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Made {
    pub backing: Backing,
    /// [`models_identity`] when the render began, for a render that reads a model ([`lcc_pipeline::auto_mask::reads_a_model`];
    /// `None`: it reads none, or this is not known: the job's own).
    models: Option<u64>,
    /// [`lcc_pipeline::auto_mask::model_generation`] before the models' identity was read: a render during which it moved
    /// may have used either model, and is kept under neither ([`Self::keepable`]).
    generation: Option<u64>,
    /// The denoise term of the picture the render took, when the source says which it is (`None`: the job's own).
    denoise: Option<u64>,
    /// For a render that runs plug-in filters, [`plugin_filters_term`] when it began and the filter registry's
    /// generation before that was read: a render during which a filter was installed or removed may have run either
    /// build, and is not kept ([`Self::keepable`]). `None`: it runs none, or this is not known (the job's own).
    filters: Option<(u64, u64)>,
    /// Whether the original's film inputs, which a render of a source that lacks them asks for ([`RenderJob::film_lookup`]),
    /// were got or are known not to exist; `false`: the file did not decode or could not be read, and the render went
    /// without them (a base curve with no white scale to divide by). That may have been the machine's, a later ask may
    /// find them, and a picture made without them is not to be kept ([`Self::keepable`]).
    film_settled: bool,
}

impl Made {
    /// A render backed by `backing`, with nothing else known of what it ran under: the job's own terms stand for them.
    pub const fn of(backing: Backing) -> Self {
        Made { backing, models: None, generation: None, denoise: None, filters: None, film_settled: true }
    }

    /// Whether what a render made is to be kept: not when the AI models changed while it ran (it may have used the
    /// one that was removed or the one that came, and either key would name the other's picture), likewise when a
    /// plug-in filter was installed or removed while a render that runs filters ran, and not when it went
    /// without film inputs it could not get (a failure the key does not name, so the picture would stand in for the one
    /// the inputs make until something else moved the key).
    pub(crate) fn keepable(&self) -> bool {
        self.film_settled
            && self.generation.is_none_or(|before| before == lcc_pipeline::auto_mask::model_generation())
            && self.filters.is_none_or(|(_, before)| before == crate::filter_plugins::registry().generation())
    }
}

/// What a prediction of a photo's stand-in was made on: the photo's file (its [`photo_source_key`]), the last arrival of a
/// file of it from another device ([`MediaCache::arrival`]), and what was known of its original (there, missing, or not
/// asked yet). A stand-in a render reported ([`StandInMemo`]) is believed only while all three are as they were, so a
/// replaced file, a better file that arrived, and an original that came back (or is found to be there after not being
/// known) each end it: what was reported was of the old state, and a picture of it must not be served for the new.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Basis {
    source: Hash128,
    arrival: u64,
    original: Option<bool>,
}

#[cfg(test)]
impl Basis {
    /// A basis that is `n` and no other.
    pub(crate) fn of_test(n: u64) -> Self {
        Basis { source: Hash128(n as u128), arrival: n, original: None }
    }
}

/// How many photos' reported stand-ins [`StandInMemo`] holds.
pub(crate) const MEMO_PHOTOS: usize = 65_536;

/// What renders reported they were actually made from, for the photos where that was not what the files known to be there
/// say ([`MediaCache::prediction`]): an original that is there and does not decode (a raw this build cannot read, a file
/// cut short) is stood in for by its smart preview though nothing says it is missing; a decoded source held in memory
/// from the original still backs a render of a photo found offline since; a thumbnail kept in a folder the worker finds
/// and the cache does not know; and, for any stand-in, which version of its file it was (which the files known to be there
/// cannot say without reading it). A prediction made from the files alone is wrong for each of them again at every
/// request; one made from the last render's report is right from the second. Only in memory and only per photo: it is
/// bounded (a full one starts again, which costs each photo one render), is dropped with the photo's decoded sources
/// ([`MediaCache::forget`]), and an entry is believed only while what it was made on still holds (its [`Basis`], and the
/// answer the files gave then), so a stale one cannot serve a wrong picture. Shared with the jobs, which report from their
/// worker threads.
#[derive(Default)]
pub(crate) struct StandInMemo {
    learned: std::sync::Mutex<HashMap<PhotoId, Learned>>,
}

/// What the last render of a photo reported, and what it was held against.
#[derive(Clone, Copy)]
struct Learned {
    basis: Basis,
    /// What the files known to be there said when the render's job was built.
    guessed: Backing,
    /// What the render was made from.
    actual: Backing,
}

impl StandInMemo {
    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<PhotoId, Learned>> {
        self.learned.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What the last render of photo `id` reported, if it was made on `basis` and the files said `guessed` then as now.
    // (the browser build predicts no stand-in: nothing there asks)
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) fn recall(&self, id: PhotoId, basis: Basis, guessed: Backing) -> Option<Backing> {
        self.held().get(&id).filter(|l| l.basis == basis && l.guessed == guessed).map(|l| l.actual)
    }

    /// What the last render of photo `id` reported, whatever it was made on: the file a picture of it may have been kept
    /// under, which a discard looks for ([`MediaCache::discard_terms`]). Not a prediction: the entry may be of a state
    /// that has since ended.
    pub(crate) fn last(&self, id: PhotoId) -> Option<Backing> {
        self.held().get(&id).map(|l| l.actual)
    }

    /// A render of photo `id` predicted `guessed` from the files, on `basis`, and was backed by `actual`. A photo is
    /// held only once the files have been wrong about it, and then it is kept up to date (an entry is not dropped when
    /// the files are right again: the files' answer may only be right while the answers about them last).
    pub(crate) fn learn(&self, id: PhotoId, basis: Basis, guessed: Backing, actual: Backing) {
        let mut learned = self.held();
        if actual == guessed && !learned.contains_key(&id) {
            return;
        }
        if learned.len() >= MEMO_PHOTOS && !learned.contains_key(&id) {
            learned.clear();
        }
        learned.insert(id, Learned { basis, guessed, actual });
    }

    fn forget(&self, id: PhotoId) {
        self.held().remove(&id);
    }

    fn clear(&self) {
        self.held().clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.held().len()
    }
}

/// What a job reports to the [`StandInMemo`] when its render is done: the stand-in its source turned out to be made from,
/// with what the prediction it was built on was made from.
#[derive(Clone)]
pub(crate) struct Learning {
    memo: Arc<StandInMemo>,
    photo: PhotoId,
    basis: Basis,
    /// What the files known to be there said, which the render is held against.
    guessed: Backing,
}

impl Learning {
    pub(crate) fn report(&self, actual: Backing) {
        self.memo.learn(self.photo, self.basis, self.guessed, actual);
    }

    /// The arrival of a file from another device that the prediction was made after ([`Basis::arrival`]).
    pub(crate) fn arrival(&self) -> u64 {
        self.basis.arrival
    }
}

/// What a render of a photo is expected to be made from, and what to tell the memo when it is done.
pub(crate) struct Prediction {
    pub(crate) backing: Backing,
    pub(crate) learning: Option<Learning>,
}

/// What a denoised picture made with `key` ([`DenoiseSpec::key`]) is in a cache key ([`KeyTerms::denoise`]): the one place
/// the term is made from a product's key, for the key a job asks under ([`MediaCache::denoise_salt`]) and the one it
/// keeps its picture under ([`Made`]).
fn denoise_term(key: &str) -> u64 {
    Hasher128::new().str(key).finish().0 as u64 | 1
}

/// Pixels and the source interpretation learned while decoding; they must be cached together.
#[derive(Clone)]
pub struct DecodedSource {
    pub image: Arc<Rgb32f>,
    pub info: Option<SourceInfo>,
    /// A smart preview's stored camera tone curve: the one decoder fact its pixels need that the
    /// catalog's header facts lack (used when `info` is `None`).
    pub camera_tone: Option<lcc_pipeline::tone::CameraTone>,
    /// The same picture developed from the AI-denoised mosaic, when the photo has one cached.
    pub denoised: Option<Arc<Twin>>,
    /// The settings the file was decoded with.
    pub options: LoadOptions,
    /// What these pixels came from: the photo's file, or the smart preview or thumbnail that stands in for an offline
    /// original. A refresh must never rebuild a proxy from itself ([`Self::from_proxy`]): that would stamp its older
    /// look as current. Set where the stand-in is decoded ([`crate::smart::load_fit`]).
    pub stand_in: StandIn,
    /// Which version of the stand-in's file was read ([`crate::files::file_version`], taken before it was read, so a file
    /// replaced meanwhile reads as the older one): 0 for the photo's own file, or when the file could not be statted. What
    /// a picture made from this is kept under ([`Backing`]), so a thumbnail sent again over a thumbnail is another key.
    pub stand_in_version: u64,
    /// The arrival of a file from another device ([`MediaCache::arrival`]) that the job that decoded this was built
    /// after, when it knew ([`Learning`]): [`Session::accept`] does not keep a stand-in's decode that a later arrival
    /// has outdated.
    pub built_on_arrival: Option<u64>,
    /// Developed from a smaller copy of the raw image that the file keeps ([`ReducedLoader`]), not from the image
    /// itself: good for a thumbnail, never for an export.
    pub reduced: bool,
}

impl DecodedSource {
    pub fn new(image: Arc<Rgb32f>, info: Option<SourceInfo>) -> Self {
        DecodedSource {
            image,
            info,
            camera_tone: None,
            denoised: None,
            options: LoadOptions::default(),
            stand_in: StandIn::Own,
            stand_in_version: 0,
            built_on_arrival: None,
            reduced: false,
        }
    }

    /// What backed these pixels, with the version of its file: what [`Learning`] reports and a kept picture is keyed by.
    pub(crate) fn backing(&self) -> Backing {
        Backing::of(self.stand_in, self.stand_in_version)
    }

    /// These pixels came from a stand-in (the smart preview or a thumbnail), not from the photo's file.
    pub fn from_proxy(&self) -> bool {
        self.stand_in != StandIn::Own
    }

    /// Whether these pixels are what decoding with `options` gives: decoded with them, or from a source the options
    /// don't change (a rendered file, a smart preview or a demo scene has no mosaic for the outlier filter or a camera
    /// profile, and a raw without measured colour to start from has nothing for the Camera colour option).
    pub fn serves(&self, options: &LoadOptions) -> bool {
        let info = self.info.as_ref();
        // a smart preview's stored facts say raw, but it has no mosaic: no option changes its pixels
        self.from_proxy()
            || ((self.options.outliers == options.outliers || !info.is_some_and(|i| i.raw))
                && (self.options.colour == options.colour || !info.is_some_and(|i| i.colorimetric))
                && ((self.options.camera == options.camera && self.options.camera_look == options.camera_look) || !info.is_some_and(|i| i.raw))
                && (self.options.pixel_fix == options.pixel_fix || !info.is_some_and(|i| i.raw))
                && (self.options.defer_tables == options.defer_tables || !info.is_some_and(|i| i.raw))
                && (self.options.ahd_blend == options.ahd_blend || !info.is_some_and(|i| i.raw))
                && (crate::files::rebuild_of(&self.options) == crate::files::rebuild_of(options) || !info.is_some_and(|i| i.raw))
                && (self.options.process == options.process || !info.is_some_and(|i| i.raw))
                && (self.options.highlight == options.highlight || !info.is_some_and(|i| i.raw))
                && (self.options.decoders == options.decoders || !info.is_some_and(|i| i.raw))
                // (an export's binned source is not the size a view's level is)
                && (self.options.keep_binned == options.keep_binned || !info.is_some_and(|i| i.raw))
                // (a decode that measured the sensor noise serves one that does not want it, not the other way round)
                && (self.options.sensor_noise || !options.sensor_noise || !info.is_some_and(|i| i.raw))
                // (the same for a merge's own noise; a source that has a mosaic's is no merge and has nothing more to measure)
                && (self.options.linear_noise || !options.linear_noise || !info.is_some_and(|i| i.raw && i.sensor_noise.is_none())))
    }

    /// The picture to develop for a Denoise `amount` (0 to 1, see [`DevelopSettings::denoise_amount`]): the plain one,
    /// the denoised one, or a mix of the two. A mix is made once per amount and kept, so the stages after it are
    /// reused until the amount changes.
    pub fn image_for(&self, amount: f32) -> Arc<Rgb32f> {
        let Some(twin) = &self.denoised else { return self.image.clone() };
        if amount.is_nan() || amount <= 0.0 || twin.image.width != self.image.width || twin.image.height != self.image.height {
            return self.image.clone();
        }
        if amount >= 1.0 {
            return twin.image.clone();
        }
        let thousandths = (amount * 1000.0).round().clamp(1.0, 999.0) as u32;
        let mut memo = twin.mix.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((t, img)) = memo.as_ref()
            && *t == thousandths
        {
            return img.clone();
        }
        let mut mixed = (*self.image).clone();
        if !lcc_denoise::product::blend(&mut mixed, &twin.image, thousandths as f32 / 1000.0) {
            return self.image.clone();
        }
        let mixed = Arc::new(mixed);
        *memo = Some((thousandths, mixed.clone()));
        mixed
    }

    /// Cache cost: the picture, its segmentation mattes and transparency, its denoised twin and room for the lazy mix.
    pub fn bytes(&self) -> usize {
        let mattes = self.info.as_ref().and_then(|i| i.mattes.as_ref()).map_or(0, |m| m.bytes());
        let mattes = mattes + self.info.as_ref().and_then(|i| i.local_tone.as_ref()).map_or(0, |t| t.map.gains.len() * 4);
        let mattes = mattes + self.info.as_ref().and_then(|i| i.alpha.as_ref()).map_or(0, |a| a.data.len() * 4);
        self.image.data.len() * 12 + 64 + std::mem::size_of::<SourceInfo>() + mattes + self.denoised.as_ref().map_or(0, |t| t.bytes())
    }

    /// What to render these pixels against: the decoder's facts, else `header` (the catalog's)
    /// with any stored camera tone curve. The original's size comes from `header` either way: the
    /// decoder only sees the level it decoded. The photo's generative fill patches always come from
    /// `header` too (the session knows them, the decoder doesn't).
    pub fn info_or(&self, header: SourceInfo) -> SourceInfo {
        match &self.info {
            Some(info) => SourceInfo {
                native_long: info.native_long.or(header.native_long),
                generated: header.generated,
                avoid: header.avoid,
                identity: header.identity.or(info.identity),
                analysis: header.analysis,
                // (the catalog's maps, as the session knows them: the decoder doesn't)
                vignetting_maps: header.vignetting_maps,
                ..info.clone()
            },
            None => SourceInfo { camera_tone: self.camera_tone.or(header.camera_tone), ..header },
        }
    }
}

// `File` carries a whole job description (loaders, options, fallback) and is the common case for a file-backed photo;
// boxing it would add an allocation per job and touch every construction site, for a value that lives as long as one render.
#[allow(clippy::large_enum_variant)]
#[derive(Clone)]
pub enum SourceRef {
    Loaded(Box<DecodedSource>),
    /// A larger decoded source of the photo, fitted to `max_edge` by the worker: the thumbnail of
    /// the photo open in the loupe is cut from its preview- or full-level source instead of decoding
    /// the file again (a second or more for a 64 MP raw).
    Fit {
        from: Box<DecodedSource>,
        max_edge: usize,
    },
    Demo {
        scene: Box<lcc_scenes::Scene>,
        max_edge: usize,
    },
    File {
        path: String,
        /// The file's content, as the photo it was built for names it ([`photo_source_key`]): a decode is shared only with
        /// a decode of the same content, so a photo reloaded after its file changed under its path never takes a decode of
        /// the old file that is still running or held (review of upstream PR #3569). It lives here, in the reference the
        /// decode is made from, and not beside it: every `File` is built by [`MediaCache::origin_ref`] (or the analysis
        /// decode's own builder) from the photo, and [`SourceRef::load_source`] takes no content argument, so no caller
        /// can load a file without naming what it is the file of.
        content: Hash128,
        max_edge: usize,
        loader: Option<FileLoader>,
        /// The photo's smart preview (or the thumbnail device sync brought, when it has no smart preview), used when
        /// the original can't be read (offline drive). The UI thread never checks whether the original is there; the
        /// render worker finds out.
        fallback: Option<Proxy>,
        /// The `fallback` is decoded at `max_edge` (a phone's grid thumbnail: [`MediaCache::phone_thumbs`]), not whole.
        fallback_fit: bool,
        /// The photo has a cached denoised picture: load it with the plain one (see [`PairLoader`]).
        denoise: Option<(DenoiseSpec, PairLoader)>,
        /// The photo's settings the decode depends on.
        options: LoadOptions,
        /// A thumbnail's loader, used instead of `loader` (see [`ReducedLoader`]); `None` for every other job.
        reduced: Option<ReducedLoader>,
        /// The picture of the photo that was in memory when an export chose to read the file again
        /// (`Session::read_export_source_afresh`): used when the original can't be read (its drive was unplugged since the last
        /// check, or it is locked). `None` for every other job.
        in_memory: Option<Box<SourceRef>>,
    },
    /// A smart preview standing in for a missing original, decoded whole, or on a phone at most `max_edge` long
    /// (the level's: a grid thumbnail's 512 px, never the proxy's whole 2560 px, [`crate::smart::load_fit`];
    /// [`MediaCache::phone_thumbs`]).
    Smart {
        proxy: Proxy,
        max_edge: Option<usize>,
    },
    /// A video clip: its poster frame at `time` (`None`: [`lcc_video::default_poster_time`]),
    /// at most `max_edge` long (M14.3). A clip that can't be decoded gives [`video_placeholder`].
    Video {
        path: String,
        time: Option<f64>,
        max_edge: usize,
    },
}

impl SourceRef {
    /// Whether the photo's original isn't there: its drive isn't mounted, or it was moved or deleted. A file (a
    /// photo or a clip) asks the file system: for render workers, never the UI thread. A smart preview is only ever
    /// the source when its original is known to be missing. Never in the browser build (no file system there: its
    /// originals are always "there").
    pub fn original_missing(&self) -> bool {
        match self {
            SourceRef::File { path, .. } | SourceRef::Video { path, .. } => !cfg!(target_arch = "wasm32") && !std::path::Path::new(path).exists(),
            SourceRef::Smart { .. } => !cfg!(target_arch = "wasm32"),
            _ => false,
        }
    }

    /// The content a file reference names ([`SourceRef::File::content`]); `None` for every other kind, which has no file
    /// to name a decode for.
    pub fn content(&self) -> Option<Hash128> {
        match self {
            SourceRef::File { content, .. } => Some(*content),
            _ => None,
        }
    }

    /// The picture of [`Self::load_source`].
    pub fn load(&self) -> Result<Arc<Rgb32f>, String> {
        self.load_source().map(|s| s.image)
    }

    /// Decode this reference. A file is decoded for the content it carries ([`SourceRef::File::content`]): a decode is
    /// shared only with jobs for the same content, so a photo reloaded after its file changed never takes a decode of
    /// the old file that is still running or held. There is no way to ask for a decode of a file without a content:
    /// the other kinds (a demo scene, a decoded source fitted down, a source already loaded, a smart preview, a clip's
    /// poster) have no file content to share a decode under, and take no part in the share.
    pub fn load_source(&self) -> Result<DecodedSource, String> {
        let image = match self {
            SourceRef::Loaded(a) => return Ok((**a).clone()),
            SourceRef::Fit { from, max_edge } => {
                if from.image.width.max(from.image.height) <= *max_edge {
                    return Ok((**from).clone());
                }
                // Lanczos, not a box average: a box at 2-3:1 halves the contrast of detail near
                // the output's resolution limit and aliases what is finer
                let image = lcc_raster::resample::fit(&from.image, *max_edge, *max_edge, lcc_raster::resample::Filter::Lanczos3);
                // the transparency is fitted with the pixels (the same size and filter)
                let fitted = |p: &Arc<lcc_raster::Plane>| {
                    Arc::new(lcc_raster::resample::resize(p, image.width, image.height, lcc_raster::resample::Filter::Lanczos3))
                };
                let info =
                    from.info.clone().map(|i| SourceInfo { alpha: i.alpha.as_ref().map(fitted), infrared: i.infrared.as_ref().map(fitted), ..i });
                return Ok(DecodedSource { image: Arc::new(image), denoised: None, info, ..(**from).clone() });
            }
            SourceRef::Demo { scene, max_edge } => crate::demo::scene_pixels(scene, *max_edge)?,
            SourceRef::File { path, content, max_edge, loader, fallback, fallback_fit, denoise, options, reduced, in_memory } => {
                // (a job that comes while another decodes the same pixels waits for that decode)
                let fallback = fallback.as_ref().map(|proxy| (proxy, *fallback_fit));
                let decode = || Self::decode_file(path, *max_edge, loader.as_ref(), fallback, denoise.as_ref(), options, reduced.as_ref());
                let read = match share_key(path, *content, *max_edge, loader.as_ref(), fallback, denoise.as_ref(), options, reduced.as_ref()) {
                    Some(key) => {
                        let mut anchors: crate::decode_share::Anchors = Vec::new();
                        if let Some(l) = loader {
                            anchors.push(Box::new(Arc::downgrade(l)));
                        }
                        if let Some(l) = reduced {
                            anchors.push(Box::new(Arc::downgrade(l)));
                        }
                        if let Some((_, l)) = denoise {
                            anchors.push(Box::new(Arc::downgrade(l)));
                        }
                        crate::decode_share::decode_once(&key, anchors, decode)
                    }
                    None => decode(),
                };
                // (never for a job that has a denoised picture to make: an export must not quietly come out without it)
                return match (read, in_memory) {
                    (Err(_), Some(kept)) if denoise.as_ref().is_none_or(|(spec, _)| spec.make.is_none()) => kept.load_source(),
                    (read, _) => read,
                };
            }
            SourceRef::Video { path, time, max_edge } => Arc::new(video_poster(path, *time, *max_edge)?),
            #[cfg(not(target_arch = "wasm32"))]
            SourceRef::Smart { proxy, max_edge } => return crate::smart::load_fit(&proxy.path, *max_edge, proxy.stand_in),
            #[cfg(target_arch = "wasm32")]
            SourceRef::Smart { .. } => return Err("smart previews are not available here".into()),
        };
        Ok(DecodedSource::new(image, None))
    }

    /// Decode a [`SourceRef::File`] (its fields; `fallback` with its `fallback_fit`).
    fn decode_file(
        path: &str,
        max_edge: usize,
        loader: Option<&FileLoader>,
        fallback: Option<(&Proxy, bool)>,
        denoise: Option<&(DenoiseSpec, PairLoader)>,
        options: &LoadOptions,
        reduced: Option<&ReducedLoader>,
    ) -> Result<DecodedSource, String> {
        let plain = || match (reduced, loader) {
            (Some(l), _) => l(path, max_edge, options.clone()).map(|(image, info, reduced)| DecodedSource {
                options: options.clone(),
                reduced,
                ..DecodedSource::new(Arc::new(image), Some(info))
            }),
            (None, Some(l)) => l(path, max_edge, options.clone())
                .map(|(image, info)| DecodedSource { options: options.clone(), ..DecodedSource::new(Arc::new(image), Some(info)) }),
            (None, None) => Err(format!("no decoder available for {path}")),
        };
        // the denoised picture comes with the plain one from a single decode; when it cannot be read the
        // pair loader gives the plain picture alone (the cached file is never a reason to fail a render)
        let r = match denoise {
            Some((spec, pair)) => {
                // a job that needs the denoised picture has it made first; if that fails the job fails (no smart
                // preview stands in: an export must not quietly come out without the denoise it was asked for)
                let made = match &spec.make {
                    Some(make) => make()?,
                    None => true,
                };
                if made {
                    let mut got = pair(path, max_edge, spec, options.clone());
                    // An export that finds the cached picture damaged (issue #1947) removes it and makes it again, once:
                    // it would have made it had it been missing, and the damaged file is of no use to anything.
                    if let (Some(make), Ok((_, None, _))) = (&spec.make, &got)
                        && spec.damage.take_path(&spec.product).is_some()
                    {
                        match std::fs::remove_file(&spec.product) {
                            Ok(()) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                            Err(e) => {
                                return Err(format!(
                                    "the saved AI Denoise picture of this photo is damaged and could not be removed ({e}); delete {} and export again",
                                    spec.product.display()
                                ));
                            }
                        }
                        if make()? {
                            got = pair(path, max_edge, spec, options.clone());
                        }
                    }
                    got.and_then(|(image, twin, info)| {
                        if spec.make.is_some() && twin.is_none() {
                            let why = spec.damage.take_path(&spec.product).map_or_else(String::new, |w| format!(" ({w})"));
                            return Err(format!(
                                "the saved AI Denoise picture of this photo could not be read{why}; set its Denoise to 0 to export it without"
                            ));
                        }
                        Ok(DecodedSource {
                            image: Arc::new(image),
                            info: Some(info),
                            camera_tone: None,
                            denoised: twin.map(|t| Arc::new(Twin::from_product(Arc::new(t), &spec.key))),
                            options: options.clone(),
                            stand_in: StandIn::Own,
                            stand_in_version: 0,
                            built_on_arrival: None,
                            reduced: false,
                        })
                    })
                } else {
                    plain()
                }
            }
            None => plain(),
        };
        // An offline original renders from its smart preview (no decoder facts: header ones).
        match (r, fallback) {
            #[cfg(not(target_arch = "wasm32"))]
            (Err(e), Some((proxy, fit))) if denoise.is_none_or(|(spec, _)| spec.make.is_none()) => {
                let sp = crate::smart::resolve(&proxy.path);
                // no smart preview: a thumbnail device sync brought, beside it, stands in the same way (and is the
                // thumbnail whatever folder the smart preview was looked for in: it is found in the library's own)
                let (sp, stand_in) = if crate::smart::is_valid(&sp) {
                    (sp, proxy.stand_in)
                } else {
                    match crate::smart::thumb_beside(&sp).filter(|t| crate::smart::is_valid(t)) {
                        Some(t) => (t, StandIn::SyncThumb),
                        None => return Err(e),
                    }
                };
                // (on a phone at the size the original was to be decoded at: a grid thumbnail's, not the proxy's own)
                crate::smart::load_fit(&sp, fit.then_some(max_edge), stand_in).map_err(|e2| format!("{e}; smart preview: {e2}"))
            }
            (r, _) => r,
        }
    }
}

/// What a [`SourceRef::File`] decode's pixels depend on, as a key for [`crate::decode_share`]
/// (the loaders by identity: the session keeps one of each). `None`: not shared (a decode that
/// makes the photo's denoised picture first, for an export).
fn share_key(
    path: &str,
    content: Hash128,
    max_edge: usize,
    loader: Option<&FileLoader>,
    fallback: Option<(&Proxy, bool)>,
    denoise: Option<&(DenoiseSpec, PairLoader)>,
    options: &LoadOptions,
    reduced: Option<&ReducedLoader>,
) -> Option<String> {
    if denoise.is_some_and(|(spec, _)| spec.make.is_some()) {
        return None;
    }
    let at = |p: Option<*const ()>| p.map_or(0, |p| p as usize);
    let loader = at(loader.map(|l| Arc::as_ptr(l) as *const ()));
    let reduced = at(reduced.map(|l| Arc::as_ptr(l) as *const ()));
    let pair = at(denoise.map(|(_, l)| Arc::as_ptr(l) as *const ()));
    let denoised = denoise.map(|(spec, _)| (spec.key.as_str(), spec.product.as_path()));
    Some(format!("{path}|{content:?}|{max_edge}|{loader:x}|{reduced:x}|{pair:x}|{denoised:?}|{options:?}|{fallback:?}"))
}

/// A clip's poster frame (linear Rec.709, the JPEG/TIFF input path), `max_edge` long at most. An
/// unreadable file is an error (offline drive: the tile says so); a clip we can't decode
/// (unsupported codec, damaged stream, the web build) is [`video_placeholder`], not an error,
/// so a grid full of such clips shows film tiles rather than a stream of failures.
pub fn video_poster(path: &str, time: Option<f64>, max_edge: usize) -> Result<Rgb32f, String> {
    let side = u32::try_from(max_edge.clamp(16, 16_384)).unwrap_or(16_384);
    match lcc_video::poster(std::path::Path::new(path), time, side) {
        Ok(f) if f.image.width > 0 && f.image.height > 0 => Ok(f.image),
        Ok(_) => Ok(video_placeholder(side as usize)),
        Err(lcc_video::VideoError::Io(e)) => Err(format!("{path}: {e}")),
        Err(e) => {
            log::debug!("{path}: video poster unavailable ({e}); showing a placeholder");
            Ok(video_placeholder(side as usize))
        }
    }
}

/// A stand-in poster for a clip that can't be decoded: a dark 16:9 tile with a film-strip glyph
/// (sprocket holes along two bands, a light frame between them). Drawn in code (original work).
pub fn video_placeholder(max_edge: usize) -> Rgb32f {
    let w = max_edge.clamp(16, 512);
    let h = (w * 9 / 16).max(9);
    let mut img = Rgb32f::new(w, h);
    let (bg, strip, light) = (0.02f32, 0.006f32, 0.25f32);
    let (sx0, sx1) = (w * 30 / 100, w * 70 / 100);
    let (sy0, sy1) = (h * 20 / 100, h * 80 / 100);
    let band = ((sx1 - sx0) / 7).max(1);
    let hole = (band / 2).max(1);
    for y in 0..h {
        for x in 0..w {
            let mut v = bg;
            if (sx0..sx1).contains(&x) && (sy0..sy1).contains(&y) {
                v = strip;
                let in_band = x < sx0 + band || x >= sx1 - band;
                if in_band {
                    let bx = if x < sx0 + band { x - sx0 } else { x - (sx1 - band) };
                    let pitch = (hole * 2).max(2);
                    let hy = (y - sy0) % pitch;
                    if (band - hole) / 2 <= bx && bx < (band - hole) / 2 + hole && hy < hole {
                        v = light;
                    }
                } else if x >= sx0 + band + hole && x < sx1 - band - hole && y >= sy0 + hole * 2 && y < sy1 - hole * 2 {
                    v = light * 0.5;
                }
            }
            if let Some(px) = img.data.get_mut(y * w + x) {
                *px = [v, v, v];
            }
        }
    }
    img
}

/// What identifies the pixels a photo's renders start from: [`content_key`], and for a video
/// its poster time too (a new poster frame is new pixels: its thumbnail and view are rendered afresh).
pub fn pixels_key(p: &Photo) -> String {
    match (&p.video, p.kind) {
        (Some(v), MediaKind::Video) => {
            // the time the poster is decoded at ([`lcc_video::poster_time`]): a chosen one, or the
            // default pulled into a trim; the plain default (and so every untrimmed clip) keeps the bare key
            let t = lcc_video::poster_time(v.duration, v.trim_in, v.trim_out, v.poster_time);
            if v.poster_time.is_none() && t == lcc_video::default_poster_time(v.duration) {
                content_key(p)
            } else {
                format!("{}#poster={t}", content_key(p))
            }
        }
        _ => content_key(p),
    }
}

pub struct MediaCache {
    /// Decoded photos of recent Photo Merge previews.
    pub merge_frames: crate::merge::FrameCache,
    settings_hashes: SettingsHashes,
    /// Each photo's placement for its current settings ([`crate::Session::placement_of`]), by
    /// (photo, cropped): computed once per settings, not per frame or per job.
    placements: HashMap<(PhotoId, bool), (std::sync::Weak<DevelopSettings>, crate::placement::Placement)>,
    /// Decoded thumbnail-level sources (LRU by bytes).
    thumbs: Lru<PhotoId, DecodedSource>,
    /// Decoded preview-level sources with their last use ([`lcc_preview::next_tick`]).
    previews: Vec<(PhotoId, DecodedSource, u64)>,
    /// The last full-resolution originals (exports, zoomed views; ~300 MB each at 24 MP), with
    /// their last use. Normally one; see [`Self::set_full_capacity`].
    full: Vec<(PhotoId, DecodedSource, u64)>,
    /// How many full-resolution originals to keep (LRU, at least one).
    full_capacity: usize,
    /// Originals a view holds on to, the most wanted first ([`Self::set_kept_originals`]).
    kept: Vec<PhotoId>,
    /// The photo the loupe shows ([`Self::set_on_screen`]): its original is not evicted for the budget.
    on_screen: Option<PhotoId>,
    /// How many previews to keep (LRU).
    pub preview_capacity: usize,
    /// Bytes all decoded sources and rendered previews in memory may take together (the cache
    /// share of [`crate::memory::budget`]); the least recently used entry of any of them goes first.
    budget: usize,
    pub file_loader: Option<FileLoader>,
    /// What grid thumbnails load files with (see [`ReducedLoader`]); `None`: [`Self::file_loader`].
    pub reduced_loader: Option<ReducedLoader>,
    /// What the loupe's quick picture of an imported raw loads files with ([`crate::Session::better_job`]): a
    /// reduced decode or nothing (`Err`), never a second full decode; `None`: no such picture.
    pub draft_loader: Option<ReducedLoader>,
    pub file_probe: Option<FileProbe>,
    /// What browsing a folder in the Import tab describes files with (issue #2522): a header probe that reads a
    /// TIFF-based raw without the inside of its image data and hashes nothing, so a card's photos show at a fraction
    /// of the reads. `None`: [`Self::file_probe`]. An import reads each file again with that one.
    pub browse_probe: Option<FileProbe>,
    pub preview_loader: Option<PreviewLoader>,
    /// Reads a photo file's bytes (Photo Merge); `None` = the local file system.
    pub file_bytes: Option<crate::merge::ByteReader>,
    /// The library's smart previews folder (originals offline: render from the proxy).
    pub smart_dir: Option<std::path::PathBuf>,
    /// A phone's grid thumbnails ([`crate::memory::COMPACT`]; tests of the phone's turn it on): a smart preview
    /// standing in for an original is decoded at the thumbnail's size ([`SourceRef::Smart`]'s `max_edge`, a
    /// [`SourceRef::File`]'s `fallback_fit`), and a cell is served from a thumbnail of the same look stored at a
    /// larger size ([`KeptThumb`]'s `serve_larger`). A computer decodes the proxy whole and renders each size.
    pub phone_thumbs: bool,
    /// The library's thumbnails folder ([`crate::smart::thumb_dir`]): small smart previews device sync
    /// brings; a photo with no smart preview renders from its thumbnail the same way.
    pub thumb_dir: Option<std::path::PathBuf>,
    /// Photos whose file (smart preview or original) arrived from another device (peer sync) while the app ran: the
    /// number of the arrival, from [`Self::arrivals`]. A grid cell that failed before it asks again
    /// ([`Self::arrival`]). Bounded: a cleared one reads as "not seen yet", which costs one more try.
    arrived: HashMap<PhotoId, u64>,
    arrivals: u64,
    /// What renders reported they were made from where that was not what the files said ([`StandInMemo`]).
    learned_stand_ins: Arc<StandInMemo>,
    /// Whether originals (and smart previews) are on disk: cached and checked off the UI thread
    /// in the app (see [`crate::availability`]).
    pub availability: crate::availability::Availability,
    scenes: Vec<lcc_scenes::Scene>,
    /// Rendered thumbnails (memory, plus disk once a library is attached).
    pub rendered: Arc<PreviewCache>,
    /// Which photos have a cached denoised picture, and how to read it.
    pub denoise: DenoiseIndex,
    /// What decodes have shown about each photo's file that the Edit panel offers options for (see
    /// [`ProfileFacts`]): kept when the decoded sources go, so those rows do not vanish while a source is decoded
    /// again or evicted, which would move every control under them.
    profile_facts: HashMap<PhotoId, ProfileFacts>,
    /// The camera bodies' corrections the decoded sources were made with ([`crate::sensor_maps::generation`]).
    sensor_generation: u64,
    /// The same per body ([`crate::sensor_maps::body_corrections`]).
    sensor_bodies: HashMap<String, u64>,
    /// The renderer version in grid thumbnails' keys: [`RENDER_CACHE_VERSION`] (tests change it to stand for an
    /// update that bumps it).
    pub(crate) thumb_version: u64,
}

/// File facts that decide whether the Edit panel's Profile section shows an option: a camera model with measured
/// colour (Calibrated camera colour) and a raw carrying its own local tone mapping. They belong to the file, not to
/// a decode, so once any decode has seen one it stays until the photo's sources are forgotten.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProfileFacts {
    pub colorimetric: bool,
    pub local_tone: bool,
    /// A DNG of rendered RGB: the Profiles panel offers no camera profile for it (issue #763).
    pub rendered_rgb: bool,
    /// Whether a decode has reported on the file yet: until then the facts above are only "not seen", and the Edit
    /// panel keeps a likely row laid out, pending, instead of letting it appear later (issue #1272).
    pub known: bool,
}

/// The photos that have a cached denoised picture for the denoise model in use. Only memory: nothing here touches the
/// file system, so it can be asked on the UI thread.
#[derive(Default)]
pub struct DenoiseIndex {
    ready: std::collections::HashMap<PhotoId, DenoiseSpec>,
    /// Reads the pictures (`None`: this build cannot, and nothing is ever ready).
    pub loader: Option<PairLoader>,
    /// Pictures found damaged when read: every spec the session makes reports here.
    pub damage: DamageLog,
}

impl DenoiseIndex {
    /// What to load for `id` besides its plain picture, and how.
    pub fn get(&self, id: PhotoId) -> Option<(&DenoiseSpec, &PairLoader)> {
        self.ready.get(&id).zip(self.loader.as_ref())
    }

    pub fn spec(&self, id: PhotoId) -> Option<&DenoiseSpec> {
        self.ready.get(&id)
    }

    pub fn set(&mut self, id: PhotoId, spec: DenoiseSpec) {
        self.ready.insert(id, spec);
    }

    pub fn remove(&mut self, id: PhotoId) -> bool {
        self.ready.remove(&id).is_some()
    }

    pub fn clear(&mut self) {
        self.ready.clear();
    }

    pub fn len(&self) -> usize {
        self.ready.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ready.is_empty()
    }

    pub fn ids(&self) -> Vec<PhotoId> {
        let mut v: Vec<PhotoId> = self.ready.keys().copied().collect();
        v.sort();
        v
    }
}

impl Default for MediaCache {
    fn default() -> Self {
        let budget = crate::memory::cache_share(crate::memory::budget());
        MediaCache {
            merge_frames: crate::merge::FrameCache::default(),
            settings_hashes: SettingsHashes::default(),
            placements: HashMap::new(),
            thumbs: Lru::new(THUMB_SOURCE_BYTES.min(budget)),
            previews: Vec::new(),
            full: Vec::new(),
            full_capacity: 1,
            kept: Vec::new(),
            on_screen: None,
            preview_capacity: 0,
            budget,
            file_loader: None,
            reduced_loader: None,
            draft_loader: None,
            file_probe: None,
            browse_probe: None,
            preview_loader: None,
            file_bytes: None,
            smart_dir: None,
            phone_thumbs: crate::memory::COMPACT,
            thumb_dir: None,
            arrived: HashMap::new(),
            arrivals: 0,
            learned_stand_ins: Arc::default(),
            availability: Default::default(),
            scenes: Vec::new(),
            rendered: Arc::new(PreviewCache::memory(rendered_budget(budget))),
            denoise: DenoiseIndex::default(),
            profile_facts: HashMap::new(),
            sensor_generation: 0,
            sensor_bodies: HashMap::new(),
            thumb_version: RENDER_CACHE_VERSION,
        }
    }
}

/// Memory for rendered previews out of the cache share.
fn rendered_budget(share: usize) -> usize {
    // a quarter of the share, so a big budget keeps a whole shoot's previews, and at least
    // RENDERED_MEM_BYTES where the share allows
    (share / 4).max(RENDERED_MEM_BYTES.min(share / 2))
}

impl MediaCache {
    /// Keep rendered thumbnails on disk in `dir` as well. The cache this replaces is retired
    /// (its files stay): render jobs still holding it can't write through it any more, even
    /// into a directory a later clear emptied (`dir` may be the same one).
    pub fn attach_disk_cache(&mut self, dir: &std::path::Path, disk_bytes: u64) {
        self.rendered.retire();
        self.rendered = Arc::new(PreviewCache::with_disk(rendered_budget(self.budget), dir, disk_bytes));
    }

    /// Change the disk budget of the cache in `dir`: in place when that cache is attached (its
    /// thumbnails are keyed by content, so they and the textures shown from them stay valid,
    /// and the same cache object keeps its generation), else attach it.
    pub fn set_disk_cache_bytes(&mut self, dir: &std::path::Path, disk_bytes: u64) {
        match self.rendered.disk().filter(|d| d.dir() == dir) {
            Some(d) => d.set_budget(disk_bytes),
            None => self.attach_disk_cache(dir, disk_bytes),
        }
    }

    /// Forget every decoded source (photo ids changed meaning, e.g. another library was opened).
    pub fn clear_sources(&mut self) {
        self.settings_hashes = SettingsHashes::default();
        self.placements.clear();
        self.thumbs = Lru::new(THUMB_SOURCE_BYTES.min(self.budget));
        self.previews.clear();
        self.full.clear();
        self.profile_facts.clear();
        self.learned_stand_ins.clear();
    }

    /// Forget every decoded source but `keep`'s (entering Develop under a small memory budget: the photos browsed
    /// before are decoded again if they are shown again; their rendered previews stay on disk).
    pub fn keep_sources_of(&mut self, keep: Option<PhotoId>) {
        self.thumbs = Lru::new(THUMB_SOURCE_BYTES.min(self.budget));
        self.previews.retain(|e| Some(e.0) == keep);
        self.full.retain(|e| Some(e.0) == keep);
    }

    /// How many full-resolution originals to keep at once (at least one). Compare and Reference
    /// views zoomed to 1:1 cut windows from two photos' originals: with room for one, every window
    /// render of one side would evict the other side's original and decode its own again. Lowering
    /// it drops the least recently used originals at once.
    pub fn set_full_capacity(&mut self, n: usize) {
        self.full_capacity = n.max(1);
        self.trim_full();
    }

    /// The photo the loupe shows (the frontend sets it every frame; `None` in other views). Its original stays
    /// even over budget: a 64 MP original (797 MB as linear float) alone exceeds the default share, and evicting it
    /// made every pan of a zoomed view decode the raw again. Showing another photo lets it go at once.
    pub fn set_on_screen(&mut self, id: Option<PhotoId>) {
        if self.on_screen != id {
            self.on_screen = id;
            self.enforce_budget();
        }
    }

    /// The originals a view holds on to (Survey's), the most wanted first. The budget does not evict them, and past
    /// the capacity the others go first (the least recently used), then the last of these. The caller lists no more
    /// than fit the budget.
    pub fn set_kept_originals(&mut self, ids: Vec<PhotoId>) {
        self.kept = ids;
    }

    fn trim_full(&mut self) {
        while self.full.len() > self.full_capacity {
            // (`None`, not kept, sorts after every kept place when reversed: it goes first)
            let kept = &self.kept;
            let goes = self
                .full
                .iter()
                .enumerate()
                .max_by_key(|(_, e)| (kept.iter().position(|id| *id == e.0).unwrap_or(usize::MAX), std::cmp::Reverse(e.2)))
                .map(|(i, _)| i)
                .unwrap_or(0);
            self.full.remove(goes);
        }
    }

    /// Bytes the caches may hold together.
    pub fn budget(&self) -> usize {
        self.budget
    }

    /// Change the bytes the caches may hold together, evicting at once if needed.
    pub fn set_budget(&mut self, bytes: usize) {
        self.budget = bytes;
        self.thumbs.set_budget(THUMB_SOURCE_BYTES.min(bytes));
        self.rendered.set_mem_budget(rendered_budget(bytes));
        self.enforce_budget();
    }

    /// Bytes held by decoded sources and rendered previews in memory.
    pub fn held(&self) -> usize {
        let (t, p, f) = self.usage();
        t.bytes + p.bytes + f.bytes + self.rendered.mem_usage().1
    }

    /// Evict least recently used entries across the source caches and the rendered previews
    /// until they fit the budget. The newest preview-level source (the photo on screen, or the
    /// one just decoded) is never evicted here, nor is the original of the photo on screen
    /// ([`Self::set_on_screen`]).
    pub fn enforce_budget(&mut self) {
        // The on-screen original is never evicted here, so it does not count either: counted, a 64 MP original (760 MiB)
        // nearly fills the default share (768 MiB) alone and everything else went instead — the photo's preview and
        // thumbnail sources and the neighbours' were decoded again from the raw on every edit, zoom-out and step.
        let pinned: usize = self.full.iter().filter(|e| Some(e.0) == self.on_screen).map(|e| e.1.bytes()).sum();
        let mut held = self.held().saturating_sub(pinned);
        while held > self.budget {
            let newest_preview = self.previews.iter().map(|e| e.2).max();
            let candidates = [
                self.thumbs.oldest_tick().map(|t| (t, 0)),
                self.previews.iter().filter(|e| Some(e.2) != newest_preview).map(|e| e.2).min().map(|t| (t, 1)),
                self.full.iter().filter(|e| Some(e.0) != self.on_screen && !self.kept.contains(&e.0)).map(|e| e.2).min().map(|t| (t, 2)),
                self.rendered.oldest_tick().map(|t| (t, 3)),
            ];
            let Some((tick, which)) = candidates.into_iter().flatten().min() else { break };
            let freed = match which {
                0 => self.thumbs.pop_oldest(),
                1 => self.previews.iter().position(|e| e.2 == tick).map(|i| self.previews.remove(i).1.bytes()),
                2 => self.full.iter().position(|e| e.2 == tick).map(|i| self.full.remove(i).1.bytes()),
                _ => self.rendered.evict_oldest(),
            };
            match freed {
                Some(b) if b > 0 => held = held.saturating_sub(b),
                _ => break,
            }
        }
    }

    pub fn get(&mut self, id: PhotoId, level: SourceLevel) -> Option<Arc<Rgb32f>> {
        self.get_source(id, level).map(|s| s.image)
    }

    fn get_source(&mut self, id: PhotoId, level: SourceLevel) -> Option<DecodedSource> {
        // a camera body's corrections changed (a pixel was confirmed): that body's raws decoded before are out of
        // date, and only those
        let generation = crate::sensor_maps::generation();
        if generation != self.sensor_generation {
            let bodies = crate::sensor_maps::body_corrections();
            if self.sensor_generation != 0 {
                let before = &self.sensor_bodies;
                let current = |s: &DecodedSource| {
                    let body = s.info.as_ref().and_then(|i| i.pixels.as_ref()).filter(|p| p.on).and_then(|p| p.body.as_deref());
                    body.is_none_or(|b| before.get(b).copied().unwrap_or(0) == bodies.get(b).copied().unwrap_or(0))
                };
                self.thumbs.retain_entries(|_, s| current(s));
                self.previews.retain(|e| current(&e.1));
                self.full.retain(|e| current(&e.1));
            }
            self.sensor_bodies = bodies;
            self.sensor_generation = generation;
        }
        match level {
            SourceLevel::Thumb => self.thumbs.get(&id).cloned(),
            SourceLevel::Preview => self.previews.iter_mut().find(|e| e.0 == id).map(|e| {
                e.2 = lcc_preview::next_tick();
                e.1.clone()
            }),
            SourceLevel::Full => self.full.iter_mut().find(|e| e.0 == id).map(|e| {
                e.2 = lcc_preview::next_tick();
                e.1.clone()
            }),
        }
    }

    /// The facts of photo `id`'s cached sources: the decoder's when one has them, else `header`
    /// (with a smart preview's stored camera tone curve).
    fn source_facts(&self, id: PhotoId, header: SourceInfo) -> SourceInfo {
        let cached = || {
            self.thumbs
                .peek(&id)
                .into_iter()
                .chain(self.previews.iter().filter(|e| e.0 == id).map(|e| &e.1))
                .chain(self.full.iter().filter(|e| e.0 == id).map(|e| &e.1))
        };
        match cached().find(|s| s.info.is_some()).or_else(|| cached().next()) {
            Some(s) => s.info_or(header),
            None => header,
        }
    }

    pub fn insert(&mut self, id: PhotoId, level: SourceLevel, img: Arc<Rgb32f>) {
        self.insert_source(id, level, DecodedSource::new(img, None));
    }

    /// A decoded source with what the decoder reported about it (tests: photos of another as-shot white).
    #[cfg(test)]
    pub(crate) fn insert_with_info(&mut self, id: PhotoId, level: SourceLevel, img: Arc<Rgb32f>, info: SourceInfo) {
        self.insert_source(id, level, DecodedSource::new(img, Some(info)));
    }

    pub(crate) fn insert_source(&mut self, id: PhotoId, level: SourceLevel, img: DecodedSource) {
        if let Some(info) = &img.info {
            let f = self.profile_facts.entry(id).or_default();
            f.colorimetric |= info.colorimetric;
            f.local_tone |= info.local_tone.is_some();
            f.rendered_rgb |= info.rendered_rgb;
            f.known = true;
        }
        let tick = lcc_preview::next_tick();
        match level {
            SourceLevel::Thumb => {
                let cost = img.bytes();
                self.thumbs.insert(id, img, cost);
            }
            SourceLevel::Preview => {
                self.previews.retain(|e| e.0 != id);
                self.previews.push((id, img, tick));
                let cap = if self.preview_capacity == 0 { 4 } else { self.preview_capacity };
                while self.previews.len() > cap {
                    let oldest = self.previews.iter().enumerate().min_by_key(|(_, e)| e.2).map(|(i, _)| i).unwrap_or(0);
                    self.previews.remove(oldest);
                }
            }
            SourceLevel::Full => {
                self.full.retain(|e| e.0 != id);
                self.full.push((id, img, tick));
                self.trim_full();
            }
        }
        self.enforce_budget();
    }

    /// Forget a photo's decoded sources (e.g. after its file changed).
    pub fn forget(&mut self, id: PhotoId) {
        self.thumbs.remove(&id);
        self.previews.retain(|e| e.0 != id);
        self.full.retain(|e| e.0 != id);
        self.profile_facts.remove(&id);
        self.learned_stand_ins.forget(id);
    }

    /// What decodes of `id` have shown so far, with what the cached sources say now (see [`ProfileFacts`]).
    pub fn profile_facts(&self, id: PhotoId) -> ProfileFacts {
        let now = self.source_facts(id, SourceInfo::default());
        let seen = self.profile_facts.get(&id).copied().unwrap_or_default();
        ProfileFacts {
            colorimetric: seen.colorimetric || now.colorimetric,
            local_tone: seen.local_tone || now.local_tone.is_some(),
            rendered_rgb: seen.rendered_rgb || now.rendered_rgb,
            known: seen.known,
        }
    }

    /// (decoded thumbnail sources, bytes).
    pub fn source_usage(&self) -> (usize, usize) {
        (self.thumbs.len(), self.thumbs.cost())
    }

    /// Whether the decoded source of `id` at `level` is held.
    pub fn has_source(&self, id: PhotoId, level: SourceLevel) -> bool {
        match level {
            SourceLevel::Thumb => self.thumbs.contains(&id),
            SourceLevel::Preview => self.previews.iter().any(|e| e.0 == id),
            SourceLevel::Full => self.full.iter().any(|e| e.0 == id),
        }
    }

    /// Photo `id`'s file came from another device (peer sync).
    pub fn note_arrived(&mut self, id: PhotoId) {
        if self.arrived.len() >= 65_536 && !self.arrived.contains_key(&id) {
            self.arrived.clear();
        }
        self.arrivals += 1;
        self.arrived.insert(id, self.arrivals);
    }

    /// The number of the last arrival of a file of photo `id` from another device; 0 for none (or one forgotten).
    pub fn arrival(&self, id: PhotoId) -> u64 {
        self.arrived.get(&id).copied().unwrap_or(0)
    }

    /// Decoded sources held: (thumbnail level, preview level, full size).
    pub fn usage(&self) -> (crate::memory::Usage, crate::memory::Usage, crate::memory::Usage) {
        use crate::memory::Usage;
        let previews = Usage::new(self.previews.len(), self.previews.iter().map(|e| e.1.bytes()).sum());
        let full = Usage::new(self.full.len(), self.full.iter().map(|e| e.1.bytes()).sum());
        (Usage::new(self.thumbs.len(), self.thumbs.cost()), previews, full)
    }

    /// What a render of photo `id` with settings `s` adds to its identity for the denoised picture it will use: 0 unless
    /// it uses one (the Denoise amount is above 0 and the photo has a cached denoised picture).
    pub fn denoise_salt(&self, id: PhotoId, s: &DevelopSettings) -> u64 {
        match self.denoise.spec(id) {
            Some(spec) if s.denoise_amount() > 0.0 => denoise_term(&spec.key),
            _ => 0,
        }
    }

    /// The [`KeyTerms`] of a render of photo `p` with `settings`: the one place they are put together.
    pub(crate) fn key_terms(&self, p: &Photo, settings: &DevelopSettings) -> KeyTerms {
        self.key_terms_and_learning(p, settings).0
    }

    /// [`Self::key_terms`] and what a job built on them tells the memo of stand-ins when it has rendered
    /// ([`Prediction::learning`]): made from the one prediction, so what is reported is held against what the key says.
    pub(crate) fn key_terms_and_learning(&self, p: &Photo, settings: &DevelopSettings) -> (KeyTerms, Option<Learning>) {
        let prediction = self.prediction(p);
        (self.key_terms_backed(p, settings, prediction.backing), prediction.learning)
    }

    /// The [`KeyTerms`] of a render of photo `p` with `settings` that is made from `backing`: the one place the terms
    /// are put together, whoever knows what backs the render (the prediction of a job, a discard that predicts nothing).
    fn key_terms_backed(&self, p: &Photo, settings: &DevelopSettings, backing: Backing) -> KeyTerms {
        // (AI masks on an automatic selection, and Lens Blur, re-render when a model is installed, removed or replaced)
        let models = lcc_pipeline::auto_mask::reads_a_model(settings);
        let terms = KeyTerms {
            denoise: self.denoise_salt(p.id, settings),
            // (a Content-Aware spot when its network is switched, arrives or goes)
            fill: lcc_pipeline::spots::fill_model_stamp(&settings.spots),
            // (a linear DNG whose render an update of the app changed)
            linear_dng: crate::linear_dng::cache_term(p),
            // (a camera profile over Calibrated camera colour)
            profile_tone: profile_tone_term(p, settings),
            // (a plug-in filter installed, updated or removed)
            plugin_filters: plugin_filters_term(settings),
            models_identity: if models { models_identity() } else { 0 },
            model_generation: if models { lcc_pipeline::auto_mask::model_generation().wrapping_add(1) } else { 0 },
            // (what stood in, and the file as it was, are put in below: [`KeyTerms::backed_by`])
            stand_in: 0,
            stand_in_file: 0,
            // (a file another device sent, a smart preview where a thumbnail stood in, renders afresh: what is shown
            // from the old one is not this key's picture any more)
            arrival: self.arrival(p.id),
        };
        // (a smart preview where a thumbnail stood in, or the original back, or another file of the same kind: what is
        // kept of the stand-in is not this render's picture, and is found by no key that has another value)
        terms.backed_by(backing)
    }

    /// The terms a discard of photo `p`'s pictures starts from, each to be taken through [`KeyTerms::stable_states`]: those
    /// of its own settings made from its own file (so what the session thinks backs the photo now, and the availability
    /// check that takes in a synchronous run, are no part of which pictures a discard looks for: the states say which
    /// stand-in each could have been made from), and, for a photo whose last render reported a stand-in's file, those of
    /// a render made from that file. The version of a stand-in's file is what a picture is kept under and is known only from
    /// a render of it in this launch: one made in an earlier launch of a stand-in that has not been rendered since has
    /// no version to look under, and is left to the cache's size limit.
    pub(crate) fn discard_terms(&self, p: &Photo) -> Vec<KeyTerms> {
        let own = self.key_terms_backed(p, &p.develop, Backing::OWN);
        let last = self.learned_stand_ins.last(p.id).filter(|b| *b != Backing::OWN);
        std::iter::once(own).chain(last.map(|b| own.backed_by(b))).collect()
    }

    /// How many photos the memo of stand-ins holds.
    #[cfg(test)]
    pub(crate) fn learned_stand_in_count(&self) -> usize {
        self.learned_stand_ins.len()
    }

    /// What a render of photo `p` is expected to be made from ([`Self::prediction`]'s `stand_in`).
    #[cfg(test)]
    pub(crate) fn predicted_stand_in(&self, p: &Photo) -> StandIn {
        self.prediction(p).backing.stand_in
    }

    /// What a render of photo `p` is expected to be made from, with the version of that file when it is known
    /// ([`Self::prediction`]'s `backing`).
    #[cfg(test)]
    pub(crate) fn predicted_backing(&self, p: &Photo) -> Backing {
        self.prediction(p).backing
    }

    /// What a render of photo `p` is expected to be made from: what its last render reported when that was made on the
    /// state of the files they are in now ([`StandInMemo`]), else what the files known to be there say
    /// ([`Self::stand_in_by_files`]); and the means to tell the memo what the render turned out to be made from. Takes the
    /// availability's cached answers only (no check is queued, and nothing but a command-line run's or a test's
    /// synchronous availability asks the file system), and the memo's, in memory.
    pub(crate) fn prediction(&self, p: &Photo) -> Prediction {
        #[cfg(not(target_arch = "wasm32"))]
        if p.kind != MediaKind::Video
            && let Source::File { path } = &p.source
        {
            let original = self.availability.peek(path);
            let by_files = self.stand_in_by_files(p, path, original);
            let basis = Basis { source: photo_source_key(p), arrival: self.arrival(p.id), original };
            let backing = self.learned_stand_ins.recall(p.id, basis, by_files).unwrap_or(by_files);
            let learning = Learning { memo: self.learned_stand_ins.clone(), photo: p.id, basis, guessed: by_files };
            return Prediction { backing, learning: Some(learning) };
        }
        let _ = p;
        Prediction { backing: Backing::OWN, learning: None }
    }

    /// What the files known to be there say a render of photo `p` is made from, given what is known of its original
    /// (`original`: [`Availability::peek`] of `path`): its own file unless its original is known to be missing, and then
    /// the file that would stand in ([`Self::offline_fallback`]: its smart preview, else the thumbnail device sync
    /// brought) when that is known to be there. An answer not known yet is no stand-in (the render then looks for what
    /// stood in under the key of the file's own, where no stand-in's picture is ever kept, finds none and renders; it
    /// keeps what it makes under what actually backed it, [`KeptKey::for_stand_in`], and says what that was, which the
    /// next prediction is made from). The files cannot say that an original that is there fails to decode (the render
    /// then falls back on the stand-in), nor which file a worker finds that the cache does not know: that is what the
    /// renders report.
    #[cfg(not(target_arch = "wasm32"))]
    fn stand_in_by_files(&self, p: &Photo, path: &str, original: Option<bool>) -> Backing {
        if original != Some(false) {
            return Backing::OWN;
        }
        let known = |f: &str| if f == path { original } else { self.availability.peek(f) };
        match self.offline_fallback_with(p, path, known) {
            // (which version of the file stands in is known from a render of it, not from the files known to be there:
            // reading it would be a call on the file system for every photo a frame asks about)
            Some(file) if self.availability.peek(&file.path.to_string_lossy()) == Some(true) => Backing::unversioned(file.stand_in),
            _ => Backing::OWN,
        }
    }

    /// How to load photo `p` at `level`: from the cache when its source is there, else from its file (with its denoised
    /// picture beside it when it has one), its smart preview or the demo scene.
    pub fn source_ref(&mut self, p: &Photo, level: SourceLevel) -> SourceRef {
        self.source_ref_with(p, level, true)
    }

    /// [`Self::source_ref`] that never takes a decoded source from memory: for a job that needs something the cached
    /// one lacks (an export, whose denoised picture is made when it runs).
    pub fn source_ref_uncached(&mut self, p: &Photo, level: SourceLevel) -> SourceRef {
        self.source_ref_with(p, level, false)
    }

    fn source_ref_with(&mut self, p: &Photo, level: SourceLevel, cached: bool) -> SourceRef {
        let wanted = LoadOptions::for_photo(p);
        let mut r = self.source_ref_plain(p, level, cached, &wanted);
        if let SourceRef::File { options, .. } = &mut r {
            *options = wanted;
        }
        if let (SourceRef::File { denoise, .. }, Some((spec, loader))) = (&mut r, self.denoise.get(p.id)) {
            *denoise = Some((spec.clone(), loader.clone()));
        }
        r
    }

    fn source_ref_plain(&mut self, p: &Photo, level: SourceLevel, cached: bool, wanted: &LoadOptions) -> SourceRef {
        // (a source decoded with other settings is decoded again, and the new one replaces it in the cache)
        if cached
            && let Some(a) = self.get_source(p.id, level)
            && a.serves(wanted)
        {
            return SourceRef::Loaded(Box::new(a));
        }
        if p.kind == MediaKind::Video
            && let Source::File { path } = &p.source
        {
            let max_edge = level.max_edge().min(p.width.max(p.height).max(1) as usize);
            // the poster time in effect (chosen or default, inside the trim, from the stored duration),
            // the same one the video commands report
            // (a clip catalogued with no length (older catalogs) and no chosen frame: the decoder's own default, from the
            // length it reads from the file. That is the frame [`pixels_key`] stands for with its bare key: a stored
            // zero would decode frame 0 under a key that cached the 10 % one)
            let time = p.video.as_ref().and_then(|v| {
                let unmeasured = !(v.duration.is_finite() && v.duration > 0.0);
                if unmeasured && v.poster_time.is_none() {
                    None
                } else {
                    Some(lcc_video::poster_time(v.duration, v.trim_in, v.trim_out, v.poster_time))
                }
            });
            return SourceRef::Video { path: path.clone(), time, max_edge };
        }
        // a thumbnail of a photo whose preview or full source is decoded (the one in the loupe) is
        // cut from it; not with a denoised picture, which the thumbnail would lose
        if cached
            && level == SourceLevel::Thumb
            && self.denoise.spec(p.id).is_none()
            && let Some(big) =
                [SourceLevel::Preview, SourceLevel::Full].into_iter().find_map(|level| self.get_source(p.id, level).filter(|b| b.serves(wanted)))
        {
            return SourceRef::Fit { from: Box::new(big), max_edge: level.max_edge() };
        }
        // Procedural scenes have a nominal size: "full" is that size, not unbounded.
        let max_edge = level.max_edge().min(match (&p.source, level) {
            (Source::Demo { .. }, SourceLevel::Full) => p.width.max(p.height).max(1) as usize,
            _ => usize::MAX,
        });
        // the original is offline: its smart preview, when there is one. Only cached answers are
        // used here (no file-system call on the UI thread in the app); an original not known to
        // be offline is tried first and its smart preview is the render worker's fallback.
        #[cfg(not(target_arch = "wasm32"))]
        if let Source::File { path } = &p.source
            && let Some(sp) = self.offline_fallback(p, path)
        {
            // (a proxy cut short fails to load, like the offline original; the worker's fallback
            // in `SourceRef::load` only uses a proxy that passes `smart::is_valid`)
            if self.availability.is_offline(path) && self.availability.exists(&sp.path.to_string_lossy()) == Some(true) {
                return SourceRef::Smart { proxy: sp, max_edge: self.phone_thumbs.then_some(max_edge) };
            }
            let mut r = self.origin_ref(p, max_edge);
            if let SourceRef::File { fallback, fallback_fit, .. } = &mut r {
                *fallback = Some(sp);
                *fallback_fit = self.phone_thumbs;
            }
            return r;
        }
        self.origin_ref(p, max_edge)
    }

    /// Where photo `p`'s stand-in for an original that is not there is looked for: its smart preview, or the thumbnail
    /// a device sync brought; `None` without a smart previews folder. The one decision both [`Self::source_ref`] (the
    /// loupe's and the grid's decode) and [`Self::analysis_source`] (the same picture, so the same masks) take, so they
    /// cannot name two different files for one photo. Only cached answers are used (no file-system call on the UI
    /// thread in the app).
    #[cfg(not(target_arch = "wasm32"))]
    fn offline_fallback(&self, p: &Photo, original: &str) -> Option<Proxy> {
        self.offline_fallback_with(p, original, |f| self.availability.exists(f))
    }

    /// [`Self::offline_fallback`] with the answers about a file's presence taken from `known` (the availability's cached
    /// ones, or those that queue a check for what they do not know).
    #[cfg(not(target_arch = "wasm32"))]
    fn offline_fallback_with(&self, p: &Photo, original: &str, known: impl Fn(&str) -> Option<bool>) -> Option<Proxy> {
        let dir = self.smart_dir.as_ref()?;
        let sharded = crate::smart::sharded_file_path(dir, p);
        let legacy = dir.join(crate::smart::file_name(p));
        // (an answer not known yet is no "not there": the sharded place is where a proxy is made, and the worker
        // looks for an older flat one beside it when it is not there: `smart::resolve`)
        let sp = if known(&legacy.to_string_lossy()) == Some(true) && known(&sharded.to_string_lossy()) != Some(true) { legacy } else { sharded };
        // no smart preview, and an original not known to be here: a thumbnail device sync brought
        // stands in the same way (a smart preview, when there is one, wins). Looked for only
        // then, so a desktop with its originals never asks after thumbnails.
        Some(match &self.thumb_dir {
            Some(td) if known(original) != Some(true) && known(&sp.to_string_lossy()) == Some(false) => {
                let thumb = crate::smart::sharded_file_path(td, p);
                if known(&thumb.to_string_lossy()) == Some(true) { Proxy::thumb(thumb) } else { Proxy::smart(sp) }
            }
            _ => Proxy::smart(sp),
        })
    }

    /// How to load photo `p`'s own source at most `max_edge` pixels long, ignoring decoded sources in memory (a
    /// render worker in another wasm instance builds its sources from this). Without the photo's load options: they are
    /// [`Self::source_ref`]'s to add. A file's reference carries the photo's content ([`photo_source_key`]), taken
    /// here from the photo, which is why this takes the photo and not its [`Source`]: a caller that has only a source
    /// has no content to name, and a decode of a file with none is not offered ([`Self::demo_ref`] is the one that
    /// needs no photo, for the scene that has no file).
    pub fn origin_ref(&mut self, p: &Photo, max_edge: usize) -> SourceRef {
        let content = photo_source_key(p);
        match &p.source {
            Source::Demo { scene } => self.demo_ref(*scene, max_edge).unwrap_or_else(|| SourceRef::File {
                // (a scene this build does not have: no loader, so the load fails with the reason)
                path: format!("demo:{scene}"),
                content,
                max_edge,
                loader: None,
                fallback: None,
                fallback_fit: false,
                denoise: None,
                options: LoadOptions::default(),
                reduced: None,
                in_memory: None,
            }),
            Source::File { path } => SourceRef::File {
                path: path.clone(),
                content,
                max_edge,
                loader: self.file_loader.clone(),
                fallback: None,
                fallback_fit: false,
                denoise: None,
                options: LoadOptions::default(),
                reduced: None,
                in_memory: None,
            },
        }
    }

    /// How to load the procedural demo scene `scene` at most `max_edge` pixels long; `None` for a scene this build does
    /// not have. It has no file and no photo: nothing of it is read from a path, so there is no content for a decode
    /// to be shared under (the web render worker, which has the scene's name and not the photo, loads it from this).
    pub fn demo_ref(&mut self, scene: u32, max_edge: usize) -> Option<SourceRef> {
        if self.scenes.is_empty() {
            self.scenes = lcc_scenes::demo_library();
        }
        self.scenes.iter().find(|s| s.id == scene).map(|s| SourceRef::Demo { scene: Box::new(s.clone()), max_edge })
    }

    /// Picture photo `p`'s per-photo analyses (Subject, scene, depth models, sky) are made from
    /// ([`SourceInfo::analysis`]): its preview-level decode, same as the loupe's (shared while the loupe holds it,
    /// `decode_share`), read only when an analysis is needed. Every render then reads the same masks regardless of
    /// its source size or which render asked first (issue #1938). `None` for non-file stills (demo scene, clip).
    pub fn analysis_source(&self, p: &Photo) -> Option<lcc_pipeline::AnalysisSource> {
        let source = self.analysis_source_ref(p)?;
        Some(lcc_pipeline::AnalysisSource(Arc::new(move || source.load().ok())))
    }

    /// How [`Self::analysis_source`] loads its picture.
    pub(crate) fn analysis_source_ref(&self, p: &Photo) -> Option<SourceRef> {
        let Source::File { path } = &p.source else { return None };
        if p.kind == MediaKind::Video {
            return None;
        }
        // (the smart preview stands in when the original is unreadable, as for the loupe's decode: the same choice)
        #[cfg(not(target_arch = "wasm32"))]
        let fallback = self.offline_fallback(p, path);
        #[cfg(target_arch = "wasm32")]
        let fallback = None;
        Some(SourceRef::File {
            path: path.clone(),
            content: photo_source_key(p),
            max_edge: SourceLevel::Preview.max_edge(),
            loader: self.file_loader.clone(),
            fallback,
            fallback_fit: self.phone_thumbs,
            denoise: self.denoise.get(p.id).map(|(spec, loader)| (spec.clone(), loader.clone())),
            options: LoadOptions::for_photo(p),
            reduced: None,
            in_memory: None,
        })
    }
}

/// The longest edge a view is rendered at for the screen: the loupe's ceiling and the largest standard preview.
pub const MAX_VIEW_EDGE: usize = 8192;
// (a view that size, square at most, is one the disk cache keeps)
const _: () = assert!(lcc_preview::disk::fits_cache(MAX_VIEW_EDGE, MAX_VIEW_EDGE));

/// The error of a render skipped because a newer request replaced it ([`RenderJob::superseded`]).
pub const SUPERSEDED: &str = "replaced by a newer render";

/// Everything needed to render one photo, detached from the session.
#[derive(Clone)]
pub struct RenderJob {
    /// Assigned by a frontend to distinguish late completions, even for an identical render key.
    pub request_id: u64,
    pub cache_generation: u64,
    /// The content of the photo this job is for, when its [`Self::source`] names none (a decoded source, a proxy, a
    /// scene, a clip): [`Self::source_key`] is what everything reads, and a file's own reference decides it, so the two
    /// never name different contents. `None` for a job of no catalog photo.
    pub content: Option<Hash128>,
    pub photo: PhotoId,
    pub level: SourceLevel,
    pub source: SourceRef,
    /// Where the photo's pixels come from (for executors that can't share `source`, e.g. a web
    /// worker).
    pub origin: Source,
    pub info: SourceInfo,
    pub settings: Arc<DevelopSettings>,
    pub request: RenderRequest,
    /// Identifies the result for caching: hash of settings + request.
    pub key: u64,
    /// Rendered-thumbnail cache and this job's key in it: the one it asks under. What it keeps is kept under the key of
    /// what actually backed the render ([`JobCache::under`]).
    pub cache: Option<JobCache>,
    /// Intermediate results of this view's previous renders (set by the frontend for the loupe):
    /// slider drags then only redo the stages the changed setting feeds.
    pub stages: Option<Arc<StageCache>>,
    /// Keep a full-quality result here as the photo's view preview ([`crate::Session::loupe_job`]).
    pub view_cache: Option<JobCache>,
    /// Keep a full-quality result also as the photo's latest picture of its kind, whatever its
    /// settings ([`PreviewCache::put_latest_with`]; the alias, [`latest_view_key`] or
    /// [`latest_thumb_key`]): what an edited photo shows while the render for its current settings
    /// is on its way, never the unedited camera JPEG.
    pub latest: Option<(Arc<PreviewCache>, Hash128)>,
    /// A grid thumbnail of the photo's own settings: kept as the photo's last thumbnail too, and shown in its place
    /// when the original is missing ([`KeptThumb`]). `None` for every other job.
    pub kept: Option<KeptThumb>,
    /// Where the result lies in its photo and the look it has ([`crate::placement`]): what lets it
    /// stand in, at once, for the photo with another crop. Set for the photo's own renders; `None`
    /// for others (a variant, a face tile, a hover preview).
    pub placement: Option<crate::placement::Placement>,
    pub display: Option<Arc<crate::display::Display>>,
    /// A face tile that can be cut from the raw's embedded preview, tried before `source`
    /// ([`crate::Session::face_job`]; `None` for every other job).
    pub preview_cut: Option<crate::face_tiles::PreviewCut>,
    /// Don't hand the decoded source back for the session's cache: a grid thumbnail of a tight
    /// crop decodes a preview-sized source, which must not push the loupe's preview out of the
    /// few the session keeps (its result goes to the thumbnail cache anyway; issue #1197).
    pub discard_source: bool,
    /// Only decode the source and hand it back for the session's cache; nothing is rendered ([`RenderJob::load_only`]).
    pub load_only: bool,
    /// Shrink a full-quality result to fit this size (physical pixels) with a Lanczos filter once
    /// it is rendered. The loupe renders a little larger than it is drawn (its edge is rounded up
    /// to a 64 px step) and the window would otherwise shrink the texture with 2-tap bilinear sampling, which blurs fine detail at
    /// small ratios and aliases it at large ones. The caches keep the full render (a fit made on
    /// the GPU reads it back as well for the view cache, unless [`Self::drawn_view_cache`]).
    pub display_fit: Option<(usize, usize)>,
    /// Set by the frontend when a newer request for the same view replaced this one while it ran
    /// (an interactive draft on a photo whose first full render is decoding). Checked once the
    /// source is decoded: the render is then skipped (the decoded source still comes back for the
    /// session to keep), so the draft gets the processor and the GPU.
    pub superseded: Option<Arc<std::sync::atomic::AtomicBool>>,
    /// A slider drag's update: a fit made on the GPU leaves its drawn-size image in the view cache
    /// instead of reading the full render back too (+3 ms an update; the next render at rest
    /// replaces it). Not part of [`Self::key`]: the same render, cached at another size.
    pub drawn_view_cache: bool,
    /// An HDR view's render for an HDR display that uploads at this headroom: rendered on the
    /// GPU, it comes back as the texture's texels made there ([`RenderResult::hdr_texels`]) and
    /// without float samples; on the CPU, as usual. Set by the frontend.
    pub hdr_texels: Option<f32>,
    /// Shown on screen at once and not kept: the result may stay on the GPU as a texture
    /// ([`Self::on_screen`]).
    pub on_screen: bool,
    /// Cache keys of this face tile at larger [`FACE_EDGE_STEP`] sizes, smallest first: when the
    /// exact size is missing, a larger cached tile serves this job shrunk via [`fit_for_display`]
    /// instead of re-rendering from source. Empty for non-face jobs.
    pub larger_face_keys: Vec<Hash128>,
    /// A computer's grid thumbnail may be made from a picture already stored
    /// ([`crate::Session::use_stored_sources`]). `None` for every other job.
    pub stored: Option<StoredSources>,
    /// The longest edge of the copy a preview build keeps under [`Self::latest`] (`None`: the render as it is).
    /// A 1:1 build sets it, so the full-size picture is only under the key that discarding 1:1 previews removes.
    pub latest_max_edge: Option<usize>,
}

/// A render left on the GPU for the window to draw ([`RenderResult::frame`]).
#[cfg(not(target_arch = "wasm32"))]
pub type ScreenFrame = lcc_gpu::DisplayFrame;
/// A render left on the GPU for the window to draw (never, in the browser build).
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Debug)]
pub struct ScreenFrame {
    pub width: usize,
    pub height: usize,
}

/// The least the automatic preview cache takes where the drive has room for it.
pub const AUTO_DISK_CACHE_MIN: u64 = 20 << 30;
/// The share of the cache drive's room (free space and what the cache holds) the automatic size takes.
pub const AUTO_DISK_CACHE_SHARE: f64 = 0.15;
/// The most of the drive's free space the automatic size may claim beyond what the cache holds.
pub const AUTO_DISK_CACHE_FREE_SHARE: f64 = 0.5;
/// What the automatic size always leaves free on the cache drive.
const CACHE_DRIVE_RESERVE: u64 = 10 << 30;

/// The automatic preview cache size: a budget sized from the library alone (1.5 MB a photo) let a
/// wedding's previews prune each other and every edit's previews replace the last ones, so
/// reopening the library rendered everything again. Now: a share ([`AUTO_DISK_CACHE_SHARE`]) of
/// the room on the cache drive (`free` bytes plus the cache's own `used`), at least
/// [`AUTO_DISK_CACHE_MIN`] and room for every photo of the library, never more than leaves
/// [`CACHE_DRIVE_RESERVE`] (or half the room, on a small drive) free, and never growing by more
/// than half of what is free ([`AUTO_DISK_CACHE_FREE_SHARE`]): on a nearly full drive the minimum
/// gives way. `free` unknown: the minimum, or the library's room when that is more.
pub fn automatic_disk_cache_bytes(photos: usize, free: Option<u64>, used: u64) -> u64 {
    let by_photos = default_disk_cache_bytes(photos);
    let Some(free) = free else { return by_photos.max(AUTO_DISK_CACHE_MIN) };
    let room = free.saturating_add(used);
    let share = (room as f64 * AUTO_DISK_CACHE_SHARE) as u64;
    let want = by_photos.max(AUTO_DISK_CACHE_MIN).max(share);
    let cap = room.saturating_sub(CACHE_DRIVE_RESERVE).max(room / 2);
    let most = used.saturating_add((free as f64 * AUTO_DISK_CACHE_FREE_SHARE) as u64);
    want.min(cap).max(DISK_CACHE_BYTES.min(room)).min(most)
}

/// A cached view render this much smaller than asked for still serves the loupe (rounding: a fit
/// of the same frame into a box one pixel different).
const VIEW_REUSE_SLACK: f64 = 0.01;

/// `img` fitted into `max_w × max_h` (its aspect kept), when it is big enough to need no enlarging
/// (within [`VIEW_REUSE_SLACK`]): as it is, or shrunk.
pub fn fit_cached(img: &Rgba8, max_w: usize, max_h: usize) -> Option<Rgba8> {
    let (w, h) = (img.width, img.height);
    if !cached_fits(w, h, max_w, max_h) {
        return None;
    }
    let s = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    let (nw, nh) = (((w as f64 * s).round() as usize).clamp(1, w), ((h as f64 * s).round() as usize).clamp(1, h));
    if nw == w && nh == h {
        return Some(img.clone());
    }
    Some(fit_for_display(img, nw, nh))
}

/// Whether a cached picture of `w × h` is big enough for `max_w × max_h` ([`fit_cached`]).
fn cached_fits(w: usize, h: usize, max_w: usize, max_h: usize) -> bool {
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 {
        return false;
    }
    let s = (max_w as f64 / w as f64).min(max_h as f64 / h as f64);
    s.is_finite() && s <= 1.0 + VIEW_REUSE_SLACK
}

/// `img` shrunk to fit `max_w × max_h` with a Lanczos filter (see [`RenderJob::display_fit`]).
pub fn fit_for_display(img: &Rgba8, max_w: usize, max_h: usize) -> Rgba8 {
    lcc_raster::resample::fit_rgba8(img, max_w.max(1), max_h.max(1), lcc_raster::resample::Filter::Lanczos3)
}

pub struct RenderResult {
    pub request_id: u64,
    pub source_key: Option<Hash128>,
    pub photo: PhotoId,
    pub level: SourceLevel,
    pub key: u64,
    pub rendered: Result<Rendered, String>,
    /// Set when this job's render was tried on the GPU and fell back to the CPU: why
    /// ([`lcc_gpu::Fallback::Failed`]). The result is the CPU render either way.
    pub gpu_fallback: Option<String>,
    /// A source that was loaded by this job (to be inserted into the cache).
    pub loaded: Option<DecodedSource>,
    /// Set for a [`QuickJob`]'s stand-in: where the image came from.
    pub quick: Option<QuickSource>,
    /// The display profile (id) the image is encoded for; `None`: sRGB (see
    /// [`crate::display::present`]).
    pub display: Option<u64>,
    /// An HDR view's texture texels made on the GPU, and the headroom they were made for
    /// ([`RenderJob::hdr_texels`]); its render then has no float samples.
    pub hdr_texels: Option<(Vec<u16>, f32)>,
    /// The result as a texture on the window's GPU device ([`RenderJob::on_screen`]); `rendered`
    /// then holds its histogram and an empty (0 × 0) image.
    pub frame: Option<ScreenFrame>,
    /// Where the picture lies in its photo ([`RenderJob::placement`]; for a stand-in, the one of the
    /// picture it is).
    pub placement: Option<crate::placement::Placement>,
}

impl RenderJob {
    /// The result is only drawn (an interactive draft of a view): when the GPU renderer runs on the
    /// window's device it may hand back a texture ([`RenderResult::frame`]) instead of reading the
    /// pixels back. Ignored where pixels are needed: thumbnails (cached), a render kept as the view
    /// preview (other than a drag's drawn-size one), a monitor profile (corrected on the CPU),
    /// transparency and HDR texels. The display fit is then the window's drawing filter.
    pub fn on_screen(mut self) -> Self {
        self.on_screen = true;
        self
    }

    /// Render at draft quality (interactive drags). Gets its own result key.
    /// Shrink the full-quality result to fit `w × h` pixels with a Lanczos filter (see
    /// [`Self::display_fit`]). Gets its own result key, so a change of drawn size renders again.
    pub fn with_display_fit(mut self, w: usize, h: usize) -> Self {
        self.display_fit = Some((w, h));
        self.key ^= ((w as u64) << 32 | h as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        self
    }

    /// The view render kept for this job's photo and settings ([`Self::view_cache`]), fitted to the
    /// size asked for, when it is at least that big (else `None`: render). Only for what the cached
    /// view is: a full-quality, 8-bit, whole-frame sRGB render of the photo (no HDR, transparency or
    /// slide). A monitor profile doesn't stop it: the kept picture is sRGB, and the frontend converts
    /// it for the monitor as it does every cached picture ([`crate::display::present`]), as in
    /// OneSlips 199204550. (Refusing it made every step of a culling pass on a profiled monitor
    /// render the raw again, after the preview build and going back to a photo already seen.)
    pub fn cached_view(&self) -> Option<Rgba8> {
        self.cached_view_parts().map(|(img, _)| img)
    }

    /// [`Self::cached_view`] and the whole cached picture it was fitted from, whose histogram is the
    /// result's (the size a render would have had before a display fit, as a render's histogram is;
    /// as in OneSlips' `cached_view_with_histogram`).
    fn cached_view_parts(&self) -> Option<(Rgba8, Arc<Rgba8>)> {
        let view = self.view_cache.as_ref()?;
        if !self.cached_view_allowed() {
            return None;
        }
        let img = view.cache().get_at(self.cache_generation, view.asked())?;
        // the loupe at rest asks for at least the preview level (2560 px) and shrinks the result to
        // the drawn size ([`Self::display_fit`]): a cached view as big as the drawn size serves it (a
        // 2048 px built preview for a ~1 300 px canvas), as in OneSlips (PERF-PREVIEW-REUSE). Measured
        // against the asked-for size instead, no built preview ever served the loupe at rest.
        let (w, h) = self.cached_view_size();
        Some((fit_cached(&img, w, h)?, img))
    }

    /// The key this job keeps its [`Self::cache`] picture under when the render was `made` as that says (`None`: not
    /// known, the one it asked under). The key of what the render was made from and with, not the one a lookup built
    /// since the better file arrived or the models changed asks under, so a render that was running meanwhile leaves
    /// nothing a later one is served.
    pub fn cache_key_for(&self, made: Option<Made>) -> Option<Hash128> {
        Some(self.cache.as_ref()?.under(made))
    }

    /// The cache and key a render made from the photo's own file keeps its picture under ([`StandIn::Own`]): for an
    /// executor that decodes nothing else (a web worker decodes the original it was sent; a face tile is cut from the
    /// camera's preview of the file). The key is the maker's, not the one asked under: they agree when the job expects
    /// the file ([`MediaCache::prediction`] is [`StandIn::Own`], always in the browser build) and differ for a job
    /// built on a stand-in, whose picture is not the file's.
    pub fn kept_for_original(&self) -> Option<(Arc<PreviewCache>, Hash128)> {
        let c = self.cache.as_ref()?;
        Some((c.cache.clone(), c.under(Some(Made::of(Backing::OWN)))))
    }

    /// [`Self::cache_key_for`] for [`Self::view_cache`].
    pub fn view_key_for(&self, made: Option<Made>) -> Option<Hash128> {
        Some(self.view_cache.as_ref()?.under(made))
    }

    /// Content identity for validating a decoded source returned after a reload, and for sharing one decode among jobs
    /// of the same file ([`crate::export::PreparedExport`]): what the file this job decodes says it is the file of
    /// ([`SourceRef::content`], so a source replaced after the job was made is not contradicted by a second copy), else
    /// [`Self::content`].
    pub fn source_key(&self) -> Option<Hash128> {
        self.source.content().or(self.content)
    }

    /// The memo of stand-ins' learning of this job's prediction ([`JobCache::learning`]), of whichever of its caches has one.
    fn learnings(&self) -> impl Iterator<Item = &Learning> {
        [&self.cache, &self.view_cache].into_iter().flatten().filter_map(|c| c.learning.as_ref())
    }

    /// Tell the memo of stand-ins what backed this job's render.
    fn report_backing(&self, backing: Backing) {
        for learning in self.learnings() {
            learning.report(backing);
        }
    }

    /// What a render of this job taking `source` is made from and with, as it runs now ([`Made`]): what backed it, the
    /// models installed this moment (and the generation they were read at, before them), and the denoised picture
    /// the source holds. The keys it keeps its pictures under are made from this where the render runs
    /// ([`Self::run_unguarded`]) and where a batch decodes first and renders after ([`crate::cmd::previews`]), never from
    /// what the job was built with.
    pub fn made_by(&self, source: &DecodedSource) -> Made {
        self.made_with(source, self.film_lookup(&source.info_or(self.info.clone())).as_ref())
    }

    /// [`Self::made_by`] given the lookup of the film inputs the render asked for (`film`: [`Self::film_lookup`] of the
    /// source's info), so a render that has them and a key made of what it ran with have the same answer.
    fn made_with(&self, source: &DecodedSource, film: Option<&crate::files::FilmLookup>) -> Made {
        let reads = lcc_pipeline::auto_mask::reads_a_model(&self.settings);
        // (the generation before the identity: an installer records its identity before it moves the generation, so a
        // generation that has not moved when the render is done means the identity read here is the one it ran with)
        let generation = reads.then(lcc_pipeline::auto_mask::model_generation);
        let models = reads.then(models_identity);
        // (a stand-in has no denoised picture: its key keeps the term the job asked under; the photo's own file is kept
        // under the picture it actually took: none when the saved one could not be read)
        let denoise = if source.from_proxy() || self.settings.denoise_amount() <= 0.0 {
            None
        } else {
            match source.denoised.as_ref() {
                None => Some(0),
                Some(twin) => twin.key.as_deref().map(denoise_term),
            }
        };
        let filters = (!self.settings.plugin_filters.is_empty()).then(|| {
            // (the generation before the term, so a change after the term was read is seen by `keepable`)
            let generation = crate::filter_plugins::registry().generation();
            (plugin_filters_term(&self.settings), generation)
        });
        Made { backing: source.backing(), models, generation, denoise, filters, film_settled: film.is_none_or(crate::files::FilmLookup::is_settled) }
    }

    /// The film inputs this job's render takes from the original, when it takes any: a base curve divides the scene value
    /// by the white scale of the photo's colour model. A full decode sets it itself; a source loaded without it (a smart
    /// preview) has it worked out from the original, as the decode would, so the preview and the full render of the photo
    /// agree. `None`: this render asks for none (the source has a white scale, the photo no base curve, the source is not
    /// a raw, or the photo is not a file). The lookup is remembered by the file ([`crate::files::film_inputs_lookup`]),
    /// so asking again for the same render is not a second decode.
    fn film_lookup(&self, info: &SourceInfo) -> Option<crate::files::FilmLookup> {
        if info.raw
            && info.white_scale.is_none()
            && !self.settings.profile.base_curve.is_empty()
            && let lcc_catalog::Source::File { path } = &self.origin
        {
            Some(crate::files::film_inputs_lookup(path, LoadOptions::of(&self.settings)))
        } else {
            None
        }
    }

    /// What the source this job holds decoded was made from; `None` for one not decoded yet.
    pub fn loaded_made(&self) -> Option<Made> {
        match &self.source {
            SourceRef::Loaded(d) => Some(self.made_by(d)),
            _ => None,
        }
    }

    /// The arrival of a file from another device that this job was built after, when its prediction says
    /// ([`DecodedSource::built_on_arrival`]).
    fn built_on_arrival(&self) -> Option<u64> {
        self.learnings().next().map(Learning::arrival)
    }

    /// What a cached view of this job's photo must serve: the drawn size, else the asked-for one.
    fn cached_view_size(&self) -> (usize, usize) {
        self.display_fit.unwrap_or((self.request.max_w, self.request.max_h))
    }

    /// Whether this job is one a cached view render can be (full quality, 8-bit, whole frame, SDR).
    fn cached_view_allowed(&self) -> bool {
        self.request.quality == Quality::Full
            && self.request.depth == lcc_pipeline::OutputDepth::U8
            && self.request.window.is_none()
            && !self.request.alpha
            && self.hdr_texels.is_none()
            && !self.settings.hdr.enabled
    }

    /// Whether [`Self::cached_view`] will find its picture without a render, and quickly: the kept
    /// view is in memory or its file on the disk cache is big enough (only its header is read).
    /// The frontend runs such a job on a worker of the fast lane, so it never waits behind raw
    /// decodes that hold every other worker for seconds.
    pub fn cached_view_ready(&self) -> bool {
        let Some(view) = self.view_cache.as_ref() else { return false };
        let (cache, key) = (view.cache(), view.asked());
        if !self.cached_view_allowed() || cache.generation() != self.cache_generation {
            return false;
        }
        let dims = cache.get_in_memory(key).map(|i| (i.width, i.height)).or_else(|| cache.disk()?.dims(key));
        let (w, h) = self.cached_view_size();
        dims.is_some_and(|(iw, ih)| cached_fits(iw, ih, w, h))
    }

    /// See [`Self::drawn_view_cache`].
    pub fn with_drawn_view_cache(mut self) -> Self {
        self.drawn_view_cache = true;
        self
    }

    /// Decode the source and render nothing: an original made ready ahead of the view that needs it.
    pub fn load_only(mut self) -> Self {
        self.load_only = true;
        self
    }

    pub fn draft(mut self) -> Self {
        if self.request.quality != Quality::Draft {
            self.request.quality = Quality::Draft;
            self.key ^= 0x9e37_79b9_7f4a_7c15;
        }
        self
    }

    /// Draw a diagnostic overlay over the result (e.g. Point Color's visualized range). Gets its
    /// own result key.
    pub fn with_overlay(mut self, overlay: lcc_pipeline::Overlay) -> Self {
        if self.request.overlay != overlay {
            self.key ^= self.request.overlay.key().wrapping_mul(0x9e37_79b9_7f4a_7c15);
            self.request.overlay = overlay;
            self.key ^= overlay.key().wrapping_mul(0x9e37_79b9_7f4a_7c15);
        }
        // a diagnostic view (visualized range / spots) must never become the photo's cached preview
        if overlay != lcc_pipeline::Overlay::None {
            self.view_cache = None;
            self.latest = None;
            self.kept = None;
        }
        self
    }

    /// Soft-proof the result (see [`lcc_pipeline::Proof`]). Gets its own result key and is
    /// never kept as the photo's cached preview.
    pub fn with_proof(mut self, proof: Option<lcc_pipeline::Proof>) -> Self {
        if self.request.proof != proof {
            let k = |p: Option<lcc_pipeline::Proof>| p.map_or(0, |p| p.key()).wrapping_mul(0xc2b2_ae3d_27d4_eb4f);
            self.key ^= k(self.request.proof) ^ k(proof);
            self.request.proof = proof;
        }
        if proof.is_some() {
            self.view_cache = None;
            self.latest = None;
            self.kept = None;
        }
        self
    }

    /// Render with some colour grading wheels (shadows, midtones, highlights) switched off for
    /// viewing (the wheel eyes in the Edit panel). The photo's settings are untouched; the result
    /// gets its own key and is never cached as the photo's preview or thumbnail.
    pub fn with_hidden_grading(mut self, hidden: [bool; 3]) -> Self {
        if !hidden.iter().any(|h| *h) {
            return self;
        }
        let mut s = (*self.settings).clone();
        let g = &mut s.grading;
        for (off, wheel) in hidden.into_iter().zip([&mut g.shadows, &mut g.midtones, &mut g.highlights]) {
            if off {
                *wheel = lcc_develop::Wheel::default();
            }
        }
        let bits = hidden.iter().enumerate().fold(0u64, |b, (i, h)| b | ((*h as u64) << i));
        self.key ^= s.hash64() ^ self.settings.hash64() ^ bits.wrapping_mul(0xd6e8_feb8_6659_fd93);
        self.settings = Arc::new(s);
        self.cache = None;
        self.view_cache = None;
        self.latest = None;
        self.kept = None;
        self.preview_cut = None;
        self
    }

    /// Reuse `stages` across this view's renders.
    pub fn with_stages(mut self, stages: Arc<StageCache>) -> Self {
        self.stages = Some(stages);
        self
    }

    /// Render for a monitor profile: into the display's primaries (its gamut, not sRGB's), ready
    /// to show ([`RenderResult::display`]). The histogram and the cached view preview stay sRGB.
    /// Gets its own result key. Thumbnail jobs (rendered-thumbnail cache) are left as they are:
    /// [`crate::display::present`] converts their sRGB results.
    pub fn with_display(mut self, display: Option<Arc<crate::display::Display>>) -> Self {
        if self.cache.is_some() || self.request.depth != lcc_pipeline::OutputDepth::U8 {
            return self;
        }
        let k = |d: &Option<Arc<crate::display::Display>>| d.as_ref().map_or(0, |d| d.id()).wrapping_mul(0xd6e8_feb8_6659_fd93);
        self.key ^= k(&self.display) ^ k(&display);
        self.request.display = display.as_ref().map(|d| d.space);
        self.display = display;
        self
    }

    /// [`Self::run`] on the processor, from a decode of this job's own: for a picture a model reads whose result
    /// the photo's settings keep ([`Session::model_input_job`]). The graphics card's demosaic and render differ
    /// from the processor's by a level here and there, and which of the two makes a picture depends on how busy
    /// the card is, so each import of a photo found its faces slightly differently (issue #1938).
    #[cfg(any(feature = "sam", test))]
    pub(crate) fn run_for_edits(mut self) -> RenderResult {
        lcc_gpu::on_cpu(|| {
            // (not the shared decode: another job may be making that one on the graphics card)
            if let SourceRef::File { path, max_edge, loader, fallback, fallback_fit, denoise, options, reduced, .. } = &self.source {
                let own = crate::guard::catch("the decode", || {
                    let fallback = fallback.as_ref().map(|proxy| (proxy, *fallback_fit));
                    SourceRef::decode_file(path, *max_edge, loader.as_ref(), fallback, denoise.as_ref(), options, reduced.as_ref())
                });
                match own.and_then(|r| r) {
                    Ok(decoded) => self.source = SourceRef::Loaded(Box::new(decoded)),
                    Err(e) => return self.failed(e),
                }
            }
            self.run()
        })
    }

    /// Render. A panic inside (a decoder or pipeline bug) is this job's failure: the view waiting
    /// for it is told, instead of waiting forever on a worker that died (the pool doesn't replace
    /// it, so a few such panics used to stop every render).
    pub fn run(self) -> RenderResult {
        let failed = self.failed(String::new());
        // thumbnails go to the second graphics card when there is one: the editing card keeps the views
        let thumb = self.cache.is_some();
        // a render a newer request replaced stops its plug-in filters; what it made then isn't the
        // picture asked for, and goes back as superseded (the decode it did is still handed on)
        let cancel = self.superseded.clone();
        // a selected base curve that is not used (its file is missing, or this version cannot render it): the render
        // carries the reason like any other render warning, so an export reports it too
        let base_curve = lcc_pipeline::finish::base_curve_problem(&self.settings, self.info.raw);
        let run = || {
            let (r, cut) = lcc_pipeline::with_cancel(cancel, || {
                crate::guard::catch("the render", || self.run_unguarded()).unwrap_or_else(|e| RenderResult { rendered: Err(e), ..failed })
            });
            if cut { RenderResult { rendered: Err(SUPERSEDED.into()), ..r } } else { r }
        };
        let mut result = if thumb { lcc_gpu::prefer_helper(run) } else { run() };
        if let (Some(why), Ok(r)) = (base_curve, &mut result.rendered) {
            r.warnings.push(why);
        }
        result
    }

    /// This job's result when it fails with `e`.
    /// The result of this job failing with `e`: what a frontend answers with when its own work on the job's
    /// result fails, so the request is still answered.
    pub fn failure(&self, e: String) -> RenderResult {
        self.failed(e)
    }

    fn failed(&self, e: String) -> RenderResult {
        RenderResult {
            request_id: self.request_id,
            source_key: self.source_key(),
            placement: self.placement,
            photo: self.photo,
            level: self.level,
            key: self.key,
            rendered: Err(e),
            gpu_fallback: None,
            loaded: None,
            quick: None,
            display: None,
            hdr_texels: None,
            frame: None,
        }
    }

    /// [`Self::run_photo`] inside [`Self::run`]'s guard.
    fn run_unguarded(self) -> RenderResult {
        self.run_photo()
    }

    /// This thumbnail scaled down from a stored picture ([`StoredSources`]): the 512 px thumbnail even when one of
    /// this size is stored too, else, with none of this size, another larger thumbnail or the large preview.
    fn scale_stored(&self) -> Option<Rgba8> {
        let (stored, jc) = (self.stored.as_ref()?, self.cache.as_ref()?);
        let (cache, generation) = (jc.cache(), self.cache_generation);
        if let Some(image) = stored.picture(cache, generation, &stored.full) {
            return Some(image);
        }
        if cache.get_at(generation, jc.asked()).is_some() {
            return None;
        }
        stored.picture(cache, generation, &stored.others)
    }

    /// Whether this thumbnail may be made from stored pictures ([`crate::Session::use_stored_sources`]).
    pub fn may_use_stored(&self) -> bool {
        self.stored.is_some()
    }

    /// Only what is stored: the render answers [`crate::NOT_STORED`] rather than read the original. Which picture
    /// serves is found by the render, so the interface's thread looks at no file.
    pub fn stored_only(mut self) -> Self {
        if let Some(stored) = &mut self.stored {
            stored.only = true;
        }
        self
    }

    pub fn is_stored_only(&self) -> bool {
        self.stored.as_ref().is_some_and(|s| s.only)
    }

    /// The photo's render.
    fn run_photo(self) -> RenderResult {
        if self.load_only {
            return match self.source.load_source() {
                Ok(source) => RenderResult {
                    loaded: (!matches!(self.source, SourceRef::Loaded(_)))
                        .then(|| DecodedSource { built_on_arrival: self.built_on_arrival(), ..source }),
                    rendered: Ok(Rendered {
                        image: Rgba8 { width: 0, height: 0, data: Vec::new() },
                        histogram: Histogram::of_srgb8(&Rgba8 { width: 0, height: 0, data: Vec::new() }),
                        deep: None,
                        warnings: Vec::new(),
                        coverage: None,
                        alpha: None,
                    }),
                    ..self.failed(String::new())
                },
                Err(e) => self.failed(e),
            };
        }
        // the loupe: a cached view render of these settings at least this big is the render (a
        // built preview, or the render kept from an earlier visit, is not rendered again)
        if let Some((mut image, full)) = self.cached_view_parts() {
            if let Some((fw, fh)) = self.display_fit
                && (image.width > fw.max(1) || image.height > fh.max(1))
            {
                image = fit_for_display(&image, fw, fh);
            }
            let histogram = Histogram::of_srgb8(&full);
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key(),
                placement: self.placement,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: Ok(Rendered { image, histogram, deep: None, warnings: Vec::new(), coverage: None, alpha: None }),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                hdr_texels: None,
                frame: None,
            };
        }
        // (a computer's grid thumbnail made from a larger picture already stored: nothing of it is kept)
        if let Some(image) = self.scale_stored() {
            let histogram = Histogram::of_srgb8(&image);
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key(),
                placement: self.placement,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: Ok(Rendered { image, histogram, deep: None, warnings: Vec::new(), coverage: None, alpha: None }),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                hdr_texels: None,
                frame: None,
            };
        }
        // (a thumbnail of these settings stored at a larger size serves a cell that needs less: fitted down;
        // a face tile likewise reuses a larger cached tile of the same face instead of re-rendering)
        let stored = self.cache.as_ref().and_then(|jc| {
            let (cache, key) = (jc.cache(), jc.asked());
            if let Some(img) = cache.get_at(self.cache_generation, key) {
                return Some((key, img, None));
            }
            if let Some(kept) = self.kept.as_ref().filter(|k| k.serve_larger)
                && let Some((real, img)) = kept.larger_keys().find_map(|k| cache.get_at(self.cache_generation, k).map(|img| (k, img)))
            {
                return Some((real, img, Some(kept.bucket)));
            }
            if !self.larger_face_keys.is_empty()
                && let Some((real, img)) =
                    self.larger_face_keys.iter().copied().find_map(|k| cache.get_at(self.cache_generation, k).map(|img| (k, img)))
            {
                return Some((real, img, Some(self.request.max_w.max(self.request.max_h))));
            }
            None
        });
        if let Some((real, img, shrink_to)) = stored {
            if let Some(kept) = &self.kept {
                kept.keep(real, img.clone());
            }
            let image = match shrink_to {
                Some(max_edge) if img.width.max(img.height) > max_edge => fit_for_display(&img, max_edge, max_edge),
                _ => Arc::unwrap_or_clone(img),
            };
            let histogram = Histogram::of_srgb8(&image);
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key(),
                placement: self.placement,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: Ok(Rendered { image, histogram, deep: None, warnings: Vec::new(), coverage: None, alpha: None }),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                hdr_texels: None,
                frame: None,
            };
        }
        if self.is_stored_only() {
            return self.failed(crate::NOT_STORED.to_string());
        }
        // a face tile of an unedited raw: cut from the camera's embedded preview when it is big enough
        // (the sensor data is never read for it), else rendered from `source` below
        if let Some(image) = self.preview_cut.as_ref().and_then(|c| c.cut()) {
            // (cut from the photo's own file: the cut is made only of an original not known to be missing)
            if let Some((cache, key)) = self.kept_for_original() {
                cache.put_at(self.cache_generation, key, Arc::new(image.clone()));
            }
            let histogram = Histogram::of_srgb8(&image);
            return RenderResult {
                request_id: self.request_id,
                source_key: self.source_key(),
                placement: self.placement,
                photo: self.photo,
                level: self.level,
                key: self.key,
                rendered: Ok(Rendered { image, histogram, deep: None, warnings: Vec::new(), coverage: None, alpha: None }),
                gpu_fallback: None,
                loaded: None,
                quick: None,
                display: None,
                hdr_texels: None,
                frame: None,
            };
        }
        let was_loaded = matches!(self.source, SourceRef::Loaded(_));
        // (a source this job decoded goes back for the session to keep, unless the job says not to)
        let keep_source = !was_loaded && !self.discard_source;
        // The app is closing (issue #620): nobody is left to show this, and quitting waits for the
        // jobs that are running. Without this, one that lost the GPU mid-way would render on the CPU.
        let closing = || lcc_gpu::shutting_down().then(|| lcc_gpu::CLOSING.to_string());
        let source = match closing() {
            Some(e) => Err(e),
            None => self.source.load_source().and_then(|s| closing().map_or(Ok(s), Err)),
        }
        .map(|source| DecodedSource { built_on_arrival: self.built_on_arrival(), ..source });
        // (on a phone, a grid thumbnail's source decoded from a proxy is not kept either: the proxy decodes again at
        // thumbnail size in a few ms, and a grid's worth of them filled the thumbnail sources' share of the budget)
        let keep_source = keep_source && !(DROP_PROXY_THUMB_SOURCES && self.cache.is_some() && source.as_ref().is_ok_and(DecodedSource::from_proxy));
        match source {
            Ok(source) if self.superseded.as_ref().is_some_and(|s| s.load(std::sync::atomic::Ordering::Relaxed)) => {
                RenderResult { loaded: keep_source.then_some(source), ..self.failed(SUPERSEDED.into()) }
            }
            Ok(source) => {
                // what the render is made of: the decoder's facts (else the catalog's) and, for a raw source without a white
                // scale that a base curve divides by, the film inputs of the original, as the decode would have set them
                // (the lookup is remembered by the file, so the key and the render below are of one answer). The three ways
                // of having none (not a raw, does not decode, could not be read) all render without inputs, deliberately:
                // a render has nothing better to do with any. But only the first is an answer: of the other two a later ask
                // may find the inputs (`files::UNDECODABLE_RETRY`), so what is made without them is not kept ([`Made`])
                let mut info = source.info_or(self.info.clone());
                let film = self.film_lookup(&info);
                // what this render is made from and with, as it runs now: the file that backed it (the photo's own, or the
                // smart preview or thumbnail that stood in for it, and which version of it), the AI models installed,
                // the denoised picture it took and whether it had the film inputs it asked for
                let made = self.made_with(&source, film.as_ref());
                // (and what the key it asked under expected of it: told to the next prediction, so a stand-in the files
                // did not show, or the original after all, is asked under at the next request)
                self.report_backing(made.backing);
                let source_key = self.source_key();
                let (cache_key, view_key) = (self.cache_key_for(Some(made)), self.view_key_for(Some(made)));

                // the plain picture, or (Denoise amount above 0 and a denoised picture cached) the mix the amount asks for
                let src = &source.image_for(self.settings.denoise_amount());
                // (the result if the transparency can't follow the render)
                let alpha_failed = self.request.alpha.then(|| self.failed("the transparency did not follow the render".into()));
                if let Some(film) = &film {
                    // (a source with none renders as one with none, whichever way it has none)
                    (info.white_scale, info.green_probe) = film.known().unwrap_or_default();
                }
                // an export that keeps transparency develops the colour without the white the pixels
                // were flattened onto, and carries the alpha through the same geometry (issue #2976)
                let straight =
                    if self.request.alpha { info.alpha.as_deref().and_then(|a| lcc_codecs::unflatten(src, a)).map(Arc::new) } else { None };
                let src = straight.as_ref().unwrap_or(src);
                // (a straight picture is this job's own: no stage of an earlier render applies to it)
                let stages = if straight.is_some() { None } else { self.stages.as_deref() };
                // an over-budget brush mask is an error for the caller, not a view missing its later strokes
                if let Err(e) = lcc_pipeline::check_brush_budget(src, &info, &self.settings, &self.request) {
                    return RenderResult {
                        request_id: self.request_id,
                        source_key,
                        placement: self.placement,
                        photo: self.photo,
                        level: self.level,
                        key: self.key,
                        rendered: Err(e),
                        gpu_fallback: None,
                        loaded: keep_source.then_some(source),
                        quick: None,
                        display: None,
                        hdr_texels: None,
                        frame: None,
                    };
                }
                // Views and exports use the GPU when there is one (waiting for the device if it is
                // still being created). Thumbnails (grid, filmstrip, preset and profile previews)
                // use it once it is ready, and never wait for it: at startup they render on the CPU.
                let gpu = self.cache.is_none() || lcc_gpu::ready();
                // the display fit on the GPU when the render is there and nothing is done to its
                // full-size image first (a monitor profile's conversion); else below, on the CPU
                let fit =
                    self.display_fit.filter(|_| self.request.quality == Quality::Full && (self.display.is_none() || self.request.display.is_none()));
                // an HDR view's texture straight from the GPU, when it renders there
                let mut hdr_texels = None;
                // the full-size render when the GPU fitted it, for the view cache
                let mut unfitted = None;
                let texels = self.hdr_texels.filter(|_| gpu && gpu_renders_faithfully(&self.settings, &self.request));
                let (mut rendered, gpu_fallback) = match texels
                    .map(|h| (h, lcc_gpu::try_render_hdr_texels(src, &info, &self.settings, &self.request, stages, h)))
                {
                    Some((headroom, Ok((r, t)))) => {
                        hdr_texels = Some((t, headroom));
                        (r, None)
                    }
                    _ if self.on_screen
                        && gpu
                        && self.cache.is_none()
                        && (self.display.is_none() || self.request.display.is_none())
                        && straight.is_none()
                        // (a draft is never kept as the view preview)
                        && (self.view_cache.is_none() || self.drawn_view_cache || self.request.quality != Quality::Full) =>
                    {
                        match on_screen(src, &info, &self.settings, &self.request, stages) {
                            Some(OnScreen::Frame(frame, histogram)) => {
                                return RenderResult {
                                    request_id: self.request_id,
                                    source_key,
                                    placement: self.placement,
                                    photo: self.photo,
                                    level: self.level,
                                    key: self.key,
                                    rendered: Ok(Rendered {
                                        image: Rgba8 { width: 0, height: 0, data: Vec::new() },
                                        histogram,
                                        deep: None,
                                        warnings: Vec::new(),
                                        coverage: None,
                                        alpha: None,
                                    }),
                                    gpu_fallback: None,
                                    loaded: keep_source.then_some(source),
                                    quick: None,
                                    display: None,
                                    hdr_texels: None,
                                    frame: Some(frame),
                                };
                            }
                            Some(OnScreen::Pixels(r)) => (r, None),
                            None => {
                                let (r, fallback, _) = develop_reporting_fitted(src, &info, &self.settings, &self.request, stages, gpu, fit, false);
                                (r, fallback)
                            }
                        }
                    }
                    _ => {
                        let keep_full = self.view_cache.is_some() && !self.drawn_view_cache;
                        let (r, fallback, full) = develop_reporting_fitted(src, &info, &self.settings, &self.request, stages, gpu, fit, keep_full);
                        unfitted = full;
                        (r, fallback)
                    }
                };
                if straight.is_some() {
                    rendered.alpha = lcc_pipeline::render_alpha(src, &info, &self.settings, &self.request)
                        .filter(|a| (a.width, a.height) == (rendered.image.width, rendered.image.height));
                    // (the colour is unflattened: without its alpha the file would be wrong at soft edges)
                    if let (None, Some(failed)) = (&rendered.alpha, alpha_failed) {
                        return failed;
                    }
                }
                // for a display profile: the image goes to the display's values, the histogram
                // and the cached view preview stay sRGB
                let mut srgb = None;
                let display = match (&self.display, self.request.display) {
                    (Some(d), Some(_)) => {
                        let keep = self.view_cache.is_some() && self.request.quality == Quality::Full;
                        let (s, h) = crate::display::finish_render(&mut rendered.image, d, keep, rendered.coverage.as_deref());
                        // (an HDR edit's HDR histogram stays, and so does the photo's under a diagnostic overlay: the
                        // render's own histogram was taken before the overlay was drawn, this one would be the overlay's)
                        if let Some(h) = h.filter(|_| rendered.histogram.hdr.is_none() && self.request.overlay == lcc_pipeline::Overlay::None) {
                            rendered.histogram = h;
                        }
                        srgb = s;
                        Some(d.id())
                    }
                    _ => None,
                };
                let full_quality = self.request.quality == Quality::Full;
                let meta = placement_bytes(self.placement.as_ref());
                // (kept under what actually backed this render, not what the job expected when it was made: the
                // better file may have come since; and not at all when the AI models changed while it ran: either key
                // would name the other model's picture)
                let keepable = made.keepable();
                if let Some(cache) = self.cache.as_ref().map(JobCache::cache)
                    && let Some(key) = cache_key
                    && keepable
                {
                    let img = Arc::new(rendered.image.clone());
                    cache.put_at(self.cache_generation, key, img.clone());
                    if let Some(kept) = self.kept.as_ref().filter(|_| full_quality) {
                        kept.keep(key, img.clone());
                    }
                    if let Some((latest, alias)) = self.latest.as_ref().filter(|_| full_quality && self.view_cache.is_none()) {
                        latest.put_latest_with(self.cache_generation, *alias, key, img, false, meta.as_deref());
                    }
                }
                if let Some(cache) = self.view_cache.as_ref().map(JobCache::cache)
                    && let Some(key) = view_key
                    && keepable
                    && full_quality
                    && (display.is_none() || srgb.is_some())
                {
                    // (one series per photo: a drag's updates replace each other on the way to disk)
                    let full = Arc::new(srgb.or_else(|| unfitted.take()).unwrap_or_else(|| rendered.image.clone()));
                    cache.put_deferred_series(self.cache_generation, self.photo.0, key, full.clone());
                    if let Some((latest, alias)) = &self.latest {
                        latest.put_latest_with(self.cache_generation, *alias, key, full, false, meta.as_deref());
                    }
                }
                // the display fit, after the caches have the full render
                if let Some((fw, fh)) = self.display_fit
                    && self.request.quality == Quality::Full
                {
                    let (w, h) = (rendered.image.width, rendered.image.height);
                    if w > fw.max(1) || h > fh.max(1) {
                        rendered.image = fit_for_display(&rendered.image, fw, fh);
                    }
                }
                RenderResult {
                    request_id: self.request_id,
                    source_key,
                    placement: self.placement,
                    photo: self.photo,
                    level: self.level,
                    key: self.key,
                    rendered: Ok(rendered),
                    gpu_fallback,
                    loaded: keep_source.then_some(source),
                    quick: None,
                    display,
                    hdr_texels,
                    frame: None,
                }
            }
            Err(e) => self.kept_or_failed(e),
        }
    }

    /// A grid thumbnail whose original is missing shows the photo's kept thumbnail ([`KeptThumb`]), fitted to the
    /// cell; a photo with none, or whose file is there but could not be read, fails with `e`. The picture is not
    /// cached under this job's key: once the original is back, its thumbnail renders afresh.
    fn kept_or_failed(&self, e: String) -> RenderResult {
        let Some(img) = self.kept.as_ref().filter(|_| self.source.original_missing()).and_then(KeptThumb::picture) else {
            return self.failed(e);
        };
        let (w, h) = (self.request.max_w, self.request.max_h);
        let image = if img.width > w.max(1) || img.height > h.max(1) {
            fit_cached(&img, w, h).unwrap_or_else(|| Arc::unwrap_or_clone(img))
        } else {
            Arc::unwrap_or_clone(img)
        };
        let histogram = Histogram::of_srgb8(&image);
        RenderResult {
            rendered: Ok(Rendered { image, histogram, deep: None, warnings: Vec::new(), coverage: None, alpha: None }),
            quick: Some(QuickSource::Kept),
            // (made with the look and crop the photo had then, which may not be its current ones)
            placement: None,
            ..self.failed(String::new())
        }
    }
}

/// Render `src`: on the GPU when `gpu` is set and a GPU is available (`lcc_gpu`), else on
/// the CPU, reusing `stages` either way. Both produce the same image within 1–3 LSB (see
/// `docs/gpu-pipeline.md`); `{ENV_PREFIX}_GPU=0` or [`lcc_gpu::set_enabled`] forces the CPU.
pub fn develop(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, stages: Option<&StageCache>, gpu: bool) -> Rendered {
    develop_reporting(src, info, s, req, stages, gpu).0
}

/// [`develop`], also saying why the render fell back from the GPU to the CPU when it did (`None`:
/// it rendered on the GPU, or the GPU was not tried). The reason is this render's own, not the
/// process-wide [`lcc_gpu::last_fallback`].
pub fn develop_reporting(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
) -> (Rendered, Option<String>) {
    let (rendered, fallback, _) = develop_reporting_fitted(src, info, s, req, stages, gpu, None, false);
    (rendered, fallback)
}

/// [`develop_reporting`], shrunk to fit `fit` on the GPU when it renders there
/// ([`lcc_gpu::try_render_fitted`]); a CPU render comes back at its own size.
fn develop_reporting_fitted(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
    fit: Option<(usize, usize)>,
    keep_full: bool,
) -> (Rendered, Option<String>, Option<Rgba8>) {
    let (mut rendered, fallback, full) = develop_image(src, info, s, req, stages, gpu, fit, keep_full);
    // an HDR edit's preview is its SDR rendition: its histogram shows the HDR range instead
    // (with the view's stage cache: a drag of an HDR edit redoes only what the slider feeds)
    let hdr = match stages {
        Some(c) => lcc_pipeline::hdr_histogram_cached(src, info, s, req, c),
        None => lcc_pipeline::hdr_histogram(src, info, s, req),
    };
    if let Some(h) = hdr {
        rendered.histogram = h;
    }
    for w in &rendered.warnings {
        log::warn!("render: {w}");
    }
    (rendered, fallback, full)
}

/// What [`on_screen`] made.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
enum OnScreen {
    /// A texture on the window's device, and the histogram.
    Frame(ScreenFrame, Histogram),
    /// Pixels from the GPU (it could not hand over a texture for this render).
    Pixels(Rendered),
}

/// A render that is only drawn, on the GPU: a texture on the window's device when the GPU renderer
/// can hand one over, else its pixels. `None`: the GPU did not render it (the CPU must).
fn on_screen(src: &Arc<Rgb32f>, info: &SourceInfo, s: &DevelopSettings, req: &RenderRequest, stages: Option<&StageCache>) -> Option<OnScreen> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if !lcc_gpu::on_window_device() {
            return None;
        }
        let (mut rendered, frame) = lcc_gpu::try_render_display(src, info, s, req, stages).ok()?;
        // an HDR edit's preview histogram shows the HDR range, as from `develop_reporting_fitted`
        let hdr = match stages {
            Some(c) => lcc_pipeline::hdr_histogram_cached(src, info, s, req, c),
            None => lcc_pipeline::hdr_histogram(src, info, s, req),
        };
        if let Some(h) = hdr {
            rendered.histogram = h;
        }
        Some(match frame {
            Some(f) => OnScreen::Frame(f, rendered.histogram),
            None => OnScreen::Pixels(rendered),
        })
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (src, info, s, req, stages);
        None
    }
}

/// Whether the GPU pipeline renders `s` for `req` like the CPU does. Every GPU caller (previews,
/// exports, video frames) checks this first. Since GPU-FULL every 8-bit and HDR render does
/// (`lcc_gpu::handles` declines the rest itself).
pub fn gpu_renders_faithfully(_s: &DevelopSettings, _req: &RenderRequest) -> bool {
    // LUT profiles, Refine Edges, mask Feather and matrix soft proofs all render on the GPU
    // (an output-device proof's table is declined by `lcc_gpu::handles` itself)
    true
}

fn develop_image(
    src: &Arc<Rgb32f>,
    info: &SourceInfo,
    s: &DevelopSettings,
    req: &RenderRequest,
    stages: Option<&StageCache>,
    gpu: bool,
    fit: Option<(usize, usize)>,
    keep_full: bool,
) -> (Rendered, Option<String>, Option<Rgba8>) {
    let fallback = if gpu && gpu_renders_faithfully(s, req) {
        let r = match fit.filter(|_| keep_full) {
            Some(size) => lcc_gpu::try_render_fitted_keeping_full(src, info, s, req, stages, size),
            None => lcc_gpu::try_render_fitted(src, info, s, req, stages, fit).map(|r| (r, None)),
        };
        match r {
            Ok((r, full)) => return (r, None, full),
            Err(lcc_gpu::Fallback::Failed(why)) => Some(why),
            Err(lcc_gpu::Fallback::NotTried) => None,
        }
    } else {
        None
    };
    let rendered = match stages {
        Some(st) => lcc_pipeline::render_cached(src, info, s, req, st),
        None => lcc_pipeline::render(src, info, s, req),
    };
    (rendered, fallback, None)
}

/// Run `f`, the renders of one photo made ahead of the user (a source of `src_px` pixels, results
/// of at most `out_px`; Build Previews, the background preparation, the import's previews), as
/// batch work: they wait for a turn on whichever graphics card has room and would finish them
/// soonest ([`lcc_gpu::wait_batch_turn_any`]: with a second card, both cards get photos; the
/// editing card only while the interface is idle, behind the photo on screen) and all run on that
/// card. Without a GPU (or while the app closes) they render on the processor. A panic inside `f`
/// is its error (`what` names the work); the thread's routing is restored whatever happens.
pub fn background_photo<R>(what: &str, src_px: usize, out_px: usize, f: impl FnOnce() -> R) -> Result<R, String> {
    lcc_gpu::as_batch(|| match lcc_gpu::wait_batch_turn_any(src_px, out_px, &lcc_gpu::shutting_down) {
        Some(turn) => {
            let r = crate::guard::catch(what, f);
            drop(turn);
            r
        }
        None => lcc_gpu::on_cpu(|| crate::guard::catch(what, f)),
    })
}

/// Where a [`QuickJob`]'s stand-in image came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuickSource {
    /// The photo's own develop render for its current settings (cached view or thumbnail render).
    Cached,
    /// The camera's embedded JPEG (unedited raws).
    Embedded,
    /// A thumbnail-level develop render made for the occasion.
    Small,
    /// The photo's latest render, made with earlier settings (an edited photo whose render for its
    /// current settings is on its way: its edit as last seen, never the unedited camera JPEG). Also the photo's kept
    /// thumbnail of its current settings from an earlier version of the app or another size ([`KeptThumb::stand_in`]).
    Last,
    /// A fast draft of an edited raw with its settings, developed from the camera's JPEG instead of
    /// the sensor data (crop, tone and colour edits as they will look, white balance as shot): what
    /// an edited photo that was never rendered shows at once, until its render arrives.
    Draft,
    /// The photo's kept grid thumbnail ([`KeptThumb`]): its original is missing. Shown until the original is
    /// back; made with whatever look and crop the photo had then.
    Kept,
}

/// Something to show *now* for a photo while its real render is prepared. Tried in order: cached
/// renders, the embedded preview of an unedited raw, a thumbnail-level render.
#[derive(Clone)]
pub struct QuickJob {
    pub request_id: u64,
    pub photo: PhotoId,
    pub key: u64,
    /// Cached renders to try first, in order: (cache, key).
    pub cached: Vec<(Arc<PreviewCache>, Hash128)>,
    /// Embedded preview of an unedited raw: (path, loader, max edge).
    pub embedded: Option<(String, PreviewLoader, usize)>,
    /// Where a decoded [`Self::embedded`] preview is kept in memory, so stepping back to a photo
    /// shows its camera JPEG again without reading and decoding it (culling goes back and forth):
    /// the cache (memory only, never its disk) and the key for this photo and edge.
    pub embedded_cache: Option<(Arc<PreviewCache>, Hash128)>,
    /// Whether [`Self::embedded_cache`] keeps the decoded preview on disk too: a grid thumbnail,
    /// so a folder seen before fills in from small files at once instead of every raw being read
    /// and its camera JPEG decoded again (the loupe's large stand-ins stay in memory).
    pub embedded_on_disk: bool,
    /// Last resort: run this thumbnail job.
    pub small: Option<Box<RenderJob>>,
    /// The photo's latest pictures (aliases, [`PreviewCache::get_latest_with`]), tried after
    /// `cached` and before `embedded` ([`QuickSource::Last`]).
    pub latest: Vec<(Arc<PreviewCache>, Hash128)>,
    /// Shrink a picture taken from the caches to fit this (a loupe view standing in for a grid
    /// thumbnail is not kept at 2 000 px for a 256 px cell).
    pub fit: Option<(usize, usize)>,
    /// A fast draft of an edited raw with its settings ([`QuickSource::Draft`]): the camera JPEG at
    /// (path, loader, max edge) developed by this job, tried after `latest` and before `small`.
    pub draft: Option<(String, PreviewLoader, usize, Box<RenderJob>)>,
    /// The placement of the picture asked for (the photo's current crop and look). A latest picture
    /// stands in only when it was made with a look close to this one and holds every pixel of the
    /// view ([`crate::placement::may_stand_in`]: never the browse-time preview of a photo imported
    /// with a preset); `None`: any latest picture does.
    pub want: Option<crate::placement::Placement>,
    /// The grid thumbnail job's kept thumbnail ([`KeptThumb`]): a thumbnail of the photo's own settings shown from
    /// `cached` or `embedded` is kept as it. Set by [`crate::Session::quick_thumb_job`] only (`None`: the loupe's
    /// stand-ins, whose `cached` are views, never a grid thumbnail).
    pub kept: Option<KeptThumb>,
    /// [`Self::kept`] stands in when nothing before it does ([`KeptThumb::stand_in`], shown as [`QuickSource::Last`]):
    /// the grid thumbnail's stand-ins only.
    pub kept_stands_in: bool,
}

impl QuickJob {
    /// The stand-in, from the first source that has one. A panic inside is this job's failure
    /// (see [`RenderJob::run`]).
    pub fn run(self) -> RenderResult {
        let failed = self.failure(String::new());
        crate::guard::catch("the render", || self.run_unguarded()).unwrap_or_else(|e| RenderResult { rendered: Err(e), ..failed })
    }

    /// [`RenderJob::failure`] for a stand-in.
    pub fn failure(&self, e: String) -> RenderResult {
        RenderResult {
            request_id: self.request_id,
            source_key: None,
            placement: None,
            photo: self.photo,
            level: SourceLevel::Thumb,
            key: self.key,
            rendered: Err(e),
            gpu_fallback: None,
            loaded: None,
            quick: None,
            display: None,
            hdr_texels: None,
            frame: None,
        }
    }

    fn run_unguarded(self) -> RenderResult {
        let (photo, key) = (self.photo, self.key);
        let request_id = self.request_id;
        let want = self.want;
        let done = |rendered: Result<Rendered, String>, quick, placement| RenderResult {
            request_id,
            source_key: None,
            placement,
            photo,
            level: SourceLevel::Thumb,
            key,
            rendered,
            gpu_fallback: None,
            loaded: None,
            quick,
            display: None,
            hdr_texels: None,
            frame: None,
        };
        let rendered = |image: Rgba8| {
            let histogram = Histogram::of_srgb8(&image);
            Ok(Rendered { image, histogram, deep: None, warnings: Vec::new(), coverage: None, alpha: None })
        };
        let fitted = |img: Arc<Rgba8>| match self.fit {
            Some((w, h)) if img.width > w.max(1) || img.height > h.max(1) => fit_cached(&img, w, h).unwrap_or_else(|| Arc::unwrap_or_clone(img)),
            _ => Arc::unwrap_or_clone(img),
        };
        let kept = self.kept.as_ref();
        for (cache, k) in &self.cached {
            if let Some(img) = cache.get(*k) {
                if let Some(kept) = kept {
                    kept.keep(*k, img.clone());
                }
                return done(rendered(fitted(img)), Some(QuickSource::Cached), want);
            }
        }
        // a latest picture with the look asked for first, then the thumbnail of the photo's settings
        // (built already), and only then a latest picture with a look close to it: a photo edited
        // since (an Auto Sync edit) shows its edit at once, never the picture from before it while
        // its thumbnail is there
        let latest: Vec<(Arc<Rgba8>, Option<crate::placement::Placement>)> = self
            .latest
            .iter()
            .filter_map(|(cache, k)| cache.get_latest_with(*k))
            .map(|(img, meta)| (img, placement_from(meta.as_deref())))
            .filter(|(img, have)| match (have, &want) {
                (_, None) => true,
                (Some(h), Some(w)) => crate::placement::may_stand_in(h, w, STAND_IN_SLACK) && crate::placement::fits_shape(h, img.width, img.height),
                // (made before pictures said where they lie: its crop and look are unknown)
                (None, Some(_)) => false,
            })
            .collect();
        let exact = |have: &Option<crate::placement::Placement>| match (have, &want) {
            (Some(h), Some(w)) => h.look == w.look,
            _ => true,
        };
        if let Some((img, have)) = latest.iter().find(|(_, have)| exact(have)) {
            return done(rendered(fitted(img.clone())), Some(QuickSource::Last), *have);
        }
        if let Some(job) = self.small.as_deref()
            && let Some(jc) = &job.cache
            && let Some(img) = jc.cache().get_at(job.cache_generation, jc.asked())
        {
            return done(rendered(Arc::unwrap_or_clone(img)), Some(QuickSource::Small), want.or(job.placement));
        }
        if let Some((img, have)) = latest.into_iter().next() {
            return done(rendered(fitted(img)), Some(QuickSource::Last), have);
        }
        // the photo's kept thumbnail of these settings (an earlier version of the app made it, or at another size): what
        // the cell shows while the render for this version and size is on its way, never empty loading dots
        if self.kept_stands_in
            && let Some(img) = kept.and_then(KeptThumb::stand_in)
        {
            return done(rendered(fitted(img)), Some(QuickSource::Last), want);
        }
        if let Some((path, loader, edge, job)) = self.draft.as_ref()
            && let Some(r) = draft_from_camera_jpeg(path, loader, *edge, job)
        {
            return RenderResult { request_id, key, quick: Some(QuickSource::Draft), placement: want, ..r };
        }
        if let Some((path, loader, edge)) = &self.embedded {
            if let Some((cache, k)) = &self.embedded_cache
                && let Some(img) = if self.embedded_on_disk { cache.get(*k) } else { cache.get_in_memory(*k) }
            {
                if let Some(kept) = kept.filter(|_| self.embedded_on_disk) {
                    kept.keep(*k, img.clone());
                }
                return done(rendered(Arc::unwrap_or_clone(img)), Some(QuickSource::Embedded), want);
            }
            if let Some(image) = loader(path, *edge) {
                if let Some((cache, k)) = &self.embedded_cache {
                    if self.embedded_on_disk {
                        let img = Arc::new(image.clone());
                        cache.put_deferred(*k, img.clone());
                        if let Some(kept) = kept {
                            kept.keep(*k, img);
                        }
                    } else {
                        cache.put_memory(*k, Arc::new(image.clone()));
                    }
                }
                return done(rendered(image), Some(QuickSource::Embedded), want);
            }
        }
        if let Some(job) = self.small {
            let r = job.run();
            // (the photo's kept thumbnail, its original missing, says so and claims no placement)
            if r.quick == Some(QuickSource::Kept) {
                return RenderResult { request_id, key, ..r };
            }
            return RenderResult { request_id, key, quick: Some(QuickSource::Small), placement: want.or(r.placement), ..r };
        }
        done(Err("no quick preview".into()), None, None)
    }
}

/// How far (in texture units) a latest picture may fall short of the view it stands in for: the
/// rounding of whole pixels, never a visible strip.
const STAND_IN_SLACK: f64 = 0.004;

/// The longest edge a draft from the camera JPEG is developed at ([`QuickSource::Draft`]).
pub const DRAFT_EDGE: usize = 1600;

/// The long edge of the loupe's second picture of an imported raw ([`crate::Session::better_job`]): a C-RAW CR3
/// decodes it from its three coarsest wavelet levels (a 1/2-size mosaic, 4096 px on a 45 MP sensor).
pub const BETTER_EDGE: usize = 1600;

/// Develop `job` (an edited raw's render job) from its camera JPEG (`loader` at `path`, at most
/// `edge` px) instead of its sensor data: a draft with its settings, white balance as shot (the
/// JPEG's colours are the camera's, on no Kelvin scale). `None`: the JPEG can't be read, or the
/// render failed.
fn draft_from_camera_jpeg(path: &str, loader: &PreviewLoader, edge: usize, job: &RenderJob) -> Option<RenderResult> {
    let jpeg = loader(path, edge.clamp(1, DRAFT_EDGE))?;
    if jpeg.width == 0 || jpeg.height == 0 || jpeg.data.len() != jpeg.width.saturating_mul(jpeg.height) {
        return None;
    }
    let lin: Vec<f32> = (0..=255u8).map(|v| lcc_color::transfer::srgb_to_linear(f32::from(v) / 255.0)).collect();
    let to_working = lcc_color::SRGB.to_space(&lcc_color::WORKING);
    let px = |c: u8| lin.get(usize::from(c)).copied().unwrap_or(0.0);
    let data = jpeg.data.iter().map(|p| to_working.apply_f32([px(p[0]), px(p[1]), px(p[2])])).collect();
    let image = Rgb32f { width: jpeg.width, height: jpeg.height, data };
    let info = SourceInfo {
        raw: false,
        as_shot_temp: 6500.0,
        as_shot_tint: 0.0,
        relative_wb: true,
        native_long: job.info.native_long,
        ..Default::default()
    };
    let mut settings = (*job.settings).clone();
    settings.wb = lcc_develop::WhiteBalance::default();
    let mut job = job.clone();
    job.source = SourceRef::Loaded(Box::new(DecodedSource::new(Arc::new(image), Some(info.clone()))));
    job.info = info;
    job.settings = Arc::new(settings);
    job.cache = None;
    job.view_cache = None;
    job.latest = None;
    job.kept = None;
    job.stages = None;
    job.on_screen = false;
    job.preview_cut = None;
    job.hdr_texels = None;
    let mut r = job.draft().run();
    r.loaded = None;
    r.source_key = None;
    r.rendered.is_ok().then_some(r)
}

/// The alias of photo `p`'s latest loupe view, whatever settings it was rendered with
/// ([`PreviewCache::put_latest_with`]): an edited photo's first picture while the render for its
/// current settings is on its way.
pub fn latest_view_key(p: &Photo, apply_crop: bool) -> Hash128 {
    Hasher128::new().str(&pixels_key(p)).str("latest-view").u64(apply_crop as u64).u64(RENDER_CACHE_VERSION).finish()
}

/// The alias of photo `p`'s latest grid thumbnail, whatever settings it was rendered with.
pub fn latest_thumb_key(p: &Photo) -> Hash128 {
    Hasher128::new().str(&pixels_key(p)).str("latest-thumb").u64(RENDER_CACHE_VERSION).finish()
}

/// The alias of photo `p`'s last grid thumbnail whatever made it: its settings, the renderer version, the camera
/// profiles and the sensor maps ([`KeptThumb`]). Its picture is read only when the original is missing (the record
/// kept with it is read whenever a thumbnail is kept). The photo's id is in it: a virtual copy shares its master's
/// pixels, not its look.
pub fn kept_thumb_key(p: &Photo) -> Hash128 {
    Hasher128::new().str(&pixels_key(p)).str("kept-thumb").u64(p.id.0).finish()
}

/// The sensor-map part of photo `p`'s preview keys: only its own camera body's corrections change it.
pub(crate) fn sensor_key(p: &Photo) -> u64 {
    crate::sensor_maps::preview_key(p.develops_raw(), &p.meta.camera_serial, &p.file_name)
}

/// What the decode of a raw with this catalogued `serial` and `file_name` applies from its camera body's map, as one
/// number: the body's confirmed pixels (and the crop mode they are for), summed over the bodies the photo may be of, and
/// 0 for a photo no confirmed pixel can touch. It moves when those corrections do and at no other time: a body's map
/// first appearing, or learning candidates that are not confirmed, leaves it where it was (which [`sensor_key`], made for
/// previews, does not: it takes another value when a map first exists). That is what a name that is kept for a long
/// time needs: a denoised product is ~100 MB and is made again whenever its name changes. A photo the catalog has no
/// serial for and whose file-name body has nothing confirmed may be of a body its file names by serial, so any body's
/// confirmed pixels count for it.
pub(crate) fn corrections_term(serial: &str, file_name: &str) -> u64 {
    let terms = crate::sensor_maps::body_corrections();
    let by_serial = crate::sensor_maps::body_key(Some(serial), None);
    let by_name = crate::sensor_maps::body_key(None, Some(file_name));
    let of = |b: &Option<String>| b.as_ref().and_then(|b| terms.get(b)).copied().unwrap_or(0);
    if by_serial.is_none() && of(&by_name) == 0 {
        return terms.values().fold(0u64, |sum, t| sum.wrapping_add(*t));
    }
    of(&by_serial).wrapping_add(of(&by_name))
}

/// [`corrections_term`] of photo `p`: 0 for one that is not developed from a raw mosaic.
pub(crate) fn photo_corrections(p: &Photo) -> u64 {
    if p.develops_raw() { corrections_term(&p.meta.camera_serial, &p.file_name) } else { 0 }
}

/// `k`'s key with `term` in it when it is not 0.
fn with_term(mut k: Hasher128, term: u64) -> Hash128 {
    if term != 0 {
        k.u64(term);
    }
    k.finish()
}

/// How a term of [`KeyTerms`] may enter a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    /// Recomputed from persisted content or state in every launch: in every key, the ones kept on disk too.
    Stable,
    /// A counter that starts again at 0 in each launch: only in a key that never leaves the process.
    PerProcess,
}

/// What a term is at the thumbnail-level source ([`KeyTerms::at`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AtThumb {
    /// As it is.
    Keep,
    /// 0: a render from the thumbnail level does not take it.
    Zero,
}

/// One term of [`KeyTerms`]: what [`key_terms!`] makes of each line of its definition.
pub(crate) struct Term {
    /// The field's name.
    #[cfg_attr(not(test), allow(dead_code))]
    pub name: &'static str,
    /// The tag it has in a key: never reused, never reordered ([`TERM_LEVEL`] and [`TERM_PERSISTED`] are two more).
    pub tag: u64,
    pub class: Class,
    pub at_thumb: AtThumb,
    pub get: fn(&KeyTerms) -> u64,
    pub set: fn(&mut KeyTerms, u64),
    /// The values the term may have had before `now` (not 0): what [`KeyTerms::stable_states`] tries, at most
    /// `max_earlier` of them. Only a stable term has any.
    pub earlier: fn(now: u64) -> Vec<u64>,
    pub max_earlier: usize,
}

/// The values a term that is only there or not (a denoised picture made, a header read, a model installed) had before:
/// not there yet.
fn cleared(_: u64) -> Vec<u64> {
    vec![0]
}

/// The values of a counter's earlier states are not guessed (a counter is not in a kept key).
fn never(_: u64) -> Vec<u64> {
    Vec::new()
}

/// The Content-Aware fill network the picture may have been made with before this one: every state the fill's model
/// can be in ([`lcc_pipeline::spots::fill_model_stamps`]: none installed, each network), the one now left out.
fn other_fill_networks(_: u64) -> Vec<u64> {
    lcc_pipeline::spots::fill_model_stamps()
}

/// The models a picture may have been made under before the ones installed now ([`models_identity`]):
/// none, and each installed model alone (the state before the others came), the one now left out. A model that was
/// replaced by another is not here: the old one's identity is not kept, so a picture made under it is not found by a
/// discard (the cache's size limit takes it).
fn other_model_sets(_: u64) -> Vec<u64> {
    let alone = lcc_pipeline::auto_mask::ModelSlot::ALL.into_iter().map(models_identity_alone);
    std::iter::once(0).chain(alone.filter(|v| *v != 0)).collect()
}

/// How many stand-ins a picture may have been made from before the one it is made from now: every other one of
/// [`StandIn::ALL`]. The row of [`KeyTerms::stand_in`] has it as its `up_to` and [`other_stand_ins`] never gives more
/// (it is the one number both are made from).
const OTHER_STAND_INS: usize = StandIn::ALL.len() - 1;

/// The stand-ins a picture may have been made from before this one ([`StandIn::term`]): each of [`StandIn::ALL`] (the
/// photo's own file, the thumbnail, the smart preview) but the one now, which is [`OTHER_STAND_INS`] of them for a value
/// that is a stand-in's (a value that is none, which a key never has, gets as many as there are room for).
fn other_stand_ins(now: u64) -> Vec<u64> {
    StandIn::ALL.iter().map(|s| s.term()).filter(|v| *v != now).take(OTHER_STAND_INS).collect()
}

/// Defines [`KeyTerms`]: the struct and the one table of its terms ([`KeyTerms::TERMS`]) are made from the same lines,
/// so a term cannot be in one and not the other, and every use of the terms ([`KeyTerms::persisted`], [`KeyTerms::fold`],
/// [`KeyTerms::at`], [`KeyTerms::stable_states`], the tests' lists) goes through the table. A new term is one line here
/// (its class, its field, its tag, what it is at the thumbnail level, its earlier values and how many at most) and its
/// value where [`MediaCache::key_terms`] builds the struct (which names every field).
macro_rules! key_terms {
    ($($(#[$doc:meta])* $class:ident $field:ident = $tag:literal, at_thumb $thumb:ident, earlier $earlier:expr, up_to $max:expr;)*) => {
        /// What a render of a photo with some settings depends on beyond its pixels, its settings and its size: the one
        /// place those terms are collected ([`MediaCache::key_terms`]) and the one way they enter a key
        /// ([`Self::persisted`], [`Self::fold`]). Every cache key of a render takes its terms from here, so a term added
        /// here reaches all of them.
        ///
        /// There are two kinds ([`Class`]), and a key takes the kind that fits where it lives:
        /// - **stable** terms are computed from persisted content or state (a denoised picture's name, the Content-Aware
        ///   fill network, the linear-DNG renderer, which AI models are installed and which files they are, and what
        ///   backed the render: the photo's own file or the thumbnail or smart preview that stood in for it), so a launch
        ///   that knows them has the same value as the last one for the same photo in the same state. A launch may not
        ///   know one yet: the linear-DNG term is 0 until a header of the photo has been read in this process, and the
        ///   models' term is 0 until the models are installed (they load after the session starts), so early in a launch
        ///   the same photo can have another key and miss once (a miss, not a stale picture). A key that may be written
        ///   to the disk cache (kept view, 1:1, variant and face tile, grid thumbnail, [`kept_key`], [`thumb_key`]) takes
        ///   these alone ([`Self::persisted`]).
        /// - **per-process** terms are counters that restart at 0 with every launch (the peer-sync arrival number, the
        ///   auto-mask model generation). In a persisted key one launch's value would be another launch's for a
        ///   different state (a stale picture served), and a picture made under one would never be found again. They
        ///   enter only keys that never leave the process ([`memory_key`], the quick view's job key), through
        ///   [`Self::fold`].
        ///
        /// Each term enters a key through its own tag, so no two values can cancel and none stands for another.
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
        pub(crate) struct KeyTerms {
            $($(#[$doc])* pub $field: u64,)*
        }

        impl KeyTerms {
            /// The terms, in the order their tags enter a key.
            pub(crate) const TERMS: &'static [Term] = &[$(Term {
                name: stringify!($field),
                tag: $tag,
                class: Class::$class,
                at_thumb: AtThumb::$thumb,
                get: |t| t.$field,
                set: |t, v| t.$field = v,
                earlier: $earlier,
                max_earlier: $max,
            },)*];
        }
    };
}

key_terms! {
    /// Stable: the key of the photo's denoised product ([`MediaCache::denoise_salt`]). 0 when it uses none.
    Stable denoise = 0x01, at_thumb Keep, earlier cleared, up_to 1;
    /// Stable: the Content-Aware fill network ([`lcc_pipeline::spots::fill_model_stamp`]). 0 when no spot uses one.
    Stable fill = 0x02, at_thumb Keep, earlier other_fill_networks, up_to 3;
    /// Stable: the linear-DNG renderer ([`crate::linear_dng::cache_term`]). 0 for any other photo, or one not read yet.
    Stable linear_dng = 0x03, at_thumb Keep, earlier cleared, up_to 1;
    /// Stable: which AI models are installed ([`models_identity`]: a hash of each model's path,
    /// file length and modification time, taken when it was installed), for a photo whose render reads one (masks with an
    /// automatic selection, or Lens Blur). 0 for any other photo, or when no model is installed. Another model (another path, or a file with
    /// another size or time) is another value, in every launch; a file replaced under a running launch is read by the
    /// next one (the installer reads its version once).
    Stable models_identity = 0x04, at_thumb Keep, earlier other_model_sets, up_to 4;
    /// Stable: what backed the render ([`StandIn::term`], [`MediaCache::prediction`]): 0 for the photo's own file,
    /// 1 when the thumbnail device sync brought stood in for it, 2 when its smart preview did. A picture made from a
    /// stand-in is kept under its value and found only by a job that expects the same stand-in, so the better file's
    /// arrival (or the original's return) finds none of them. 0 at the thumbnail level, which the better file changes
    /// little of.
    Stable stand_in = 0x09, at_thumb Zero, earlier other_stand_ins, up_to OTHER_STAND_INS;
    /// Stable: which version of the stand-in's file was read ([`Backing::version`], [`crate::files::file_version`]): 0
    /// for the photo's own file, and for a stand-in whose file's version is not known yet. A thumbnail sent again over
    /// a thumbnail, or a smart preview made again over a smart preview, is the same kind and another version, so what
    /// was kept of the old file is found by no key of the new. Its earlier values are not listed (a version is kept
    /// apart from the others by being one of too many to name): a discard looks under the one the photo's last render
    /// reported ([`MediaCache::discard_terms`]).
    Stable stand_in_file = 0x0A, at_thumb Zero, earlier never, up_to 0;
    /// Stable: 1 for a photo with both a camera profile and Calibrated camera colour ([`profile_tone_term`]), whose
    /// contrast no longer follows that option: its pictures kept before are not found. 0 for any other photo. The
    /// earlier state is not listed: the cache's size limit takes those pictures.
    Stable profile_tone = 0x0B, at_thumb Keep, earlier never, up_to 0;
    /// Stable: the installed builds of the plug-in filters the settings run ([`plugin_filters_term`]): 0 when they run
    /// none. Installing, updating or removing one of them is another value, so a picture kept from the old build (or
    /// made without the filter) is not found. The earlier builds are not known: the cache's size limit takes those
    /// pictures.
    Stable plugin_filters = 0x0C, at_thumb Keep, earlier never, up_to 0;
    /// Per process: the auto-mask model generation plus one (so a fresh process is not 0), for such a photo.
    PerProcess model_generation = 0x05, at_thumb Keep, earlier never, up_to 0;
    /// Per process: the last arrival of the photo's file from another device ([`MediaCache::arrival`]): 0 for none, and
    /// for a render from the thumbnail-level source ([`Self::at`]).
    PerProcess arrival = 0x06, at_thumb Zero, earlier never, up_to 0;
}

/// The tag a source level has in a key (the terms' are in [`KeyTerms::TERMS`]).
pub(crate) const TERM_LEVEL: u64 = 0x07;
/// The tag the stable terms have, as one number, in [`KeyTerms::fold`].
pub(crate) const TERM_PERSISTED: u64 = 0x08;

/// The most states [`KeyTerms::stable_states`] may give for one photo: each is a key looked for on disk per photo when old
/// 1:1 previews are discarded, and every stable term multiplies the count. A new stable term, or one with more earlier
/// values, that takes it past this stops the build ([`KeyTerms::max_stable_states`]). It is 256 since the AI models'
/// term has an earlier value for none and each model alone (up to 4), which makes the worst case 240: a photo with a
/// denoised picture, a fill network, a linear DNG, a model and a stand-in all at once, each in every earlier state. A
/// photo with one of them has 2 to 5 states; the worst case costs 240 hashes per photo, only for such a photo.
pub(crate) const MAX_STABLE_STATES: usize = 256;

const _: () = assert!(
    KeyTerms::max_stable_states() <= MAX_STABLE_STATES,
    "the stable terms have more states than MAX_STABLE_STATES: lower a term's `up_to` or raise the cap knowing what it costs"
);

/// `terms` (tag, value) as one number: 0 when every value is 0 (no term), else a hash of the tagged values that is
/// never 0. A term whose value is 0 is left out, so it is not in a key it does not apply to.
fn tagged(terms: impl IntoIterator<Item = (u64, u64)>) -> u64 {
    let mut k = Hasher128::new();
    let mut any = false;
    for (tag, value) in terms.into_iter().filter(|(_, v)| *v != 0) {
        k.u64(tag).u64(value);
        any = true;
    }
    if any { k.finish().0 as u64 | 1 } else { 0 }
}

/// One number for the models' `identities` (as [`lcc_pipeline::auto_mask::ModelSlot::ALL`] orders them), 0 when none is
/// installed: each slot enters as a (slot tag, identity) term of [`tagged`], the one fold every key term uses, so the
/// same model in another slot is another number and a slot with no model is left out (the number of one model alone
/// does not depend on the others being absent in some other way).
pub(crate) fn models_identity_of(identities: [u64; lcc_pipeline::auto_mask::ModelSlot::ALL.len()]) -> u64 {
    tagged(lcc_pipeline::auto_mask::ModelSlot::ALL.iter().zip(identities).map(|(slot, id)| (slot.tag(), id)))
}

/// Which AI models are installed and which they are, as one number that is the same in every launch that has the same
/// model files installed in the same places (0 when no model is). Unlike [`lcc_pipeline::auto_mask::model_generation`],
/// a counter that starts at 0 in each launch, it is a stable name: a picture kept on disk under it is found again by
/// the next launch, and a model replaced by another (another path, another file) moves it. A model file replaced in
/// place under a running launch is not noticed before the next launch: the installer read its version once.
pub(crate) fn models_identity() -> u64 {
    models_identity_of(lcc_pipeline::auto_mask::model_identities())
}

/// [`models_identity`] as it was while only the model of `slot` was installed, 0 when `slot` has none: one of the
/// states a picture made before the other models came was kept under.
pub(crate) fn models_identity_alone(slot: lcc_pipeline::auto_mask::ModelSlot) -> u64 {
    let mut only = [0; lcc_pipeline::auto_mask::ModelSlot::ALL.len()];
    if let Some(one) = only.get_mut(slot.index()) {
        *one = lcc_pipeline::auto_mask::model_identity(slot);
    }
    models_identity_of(only)
}

/// 1 when photo `p` with `settings` has both a camera profile and Calibrated camera colour, else 0
/// ([`KeyTerms::profile_tone`]).
pub(crate) fn profile_tone_term(p: &Photo, settings: &DevelopSettings) -> u64 {
    let calibrated = settings.profile.camera_colour == lcc_develop::CameraColour::Colorimetric;
    u64::from(calibrated && crate::camera_profiles::photo_profile_with(p, settings).is_some())
}

/// Which installed builds the plug-in filters of `settings` would run, as one number that is the same in every launch with
/// the same modules installed: each filter the render runs, by id, with the installed module's hash (none when it is not
/// installed). 0 when the settings run no plug-in filter ([`KeyTerms::plugin_filters`]).
pub(crate) fn plugin_filters_term(settings: &DevelopSettings) -> u64 {
    let mut k = Hasher128::new();
    let mut any = false;
    for stage in [FilterStage::Source, FilterStage::Display] {
        for f in settings.active_plugin_filters(stage) {
            let installed = crate::filter_plugins::registry().get(&f.plugin);
            k.str(&f.plugin).str(installed.as_ref().map_or("", |m| m.module_hash()));
            any = true;
        }
    }
    if any { k.finish().0 as u64 | 1 } else { 0 }
}

impl KeyTerms {
    /// These terms for a render made from `backing`: its stand-in and the version of its file, the one place the pair is
    /// put in (the prediction of a job and the key a render keeps its picture under both take it from here).
    pub(crate) fn backed_by(self, backing: Backing) -> Self {
        KeyTerms { stand_in: backing.stand_in.term(), stand_in_file: Backing::of(backing.stand_in, backing.version).version, ..self }
    }

    /// The terms of one class, as (tag, value).
    fn tagged_of(&self, class: Class) -> impl Iterator<Item = (u64, u64)> + '_ {
        Self::TERMS.iter().filter(move |t| t.class == class).map(|t| (t.tag, (t.get)(self)))
    }

    /// The stable terms as one number, 0 when there are none: what a key that is kept on disk mixes in (only when it is
    /// not 0). It is the same in every launch for a photo in the same state, once the launch knows each term (see
    /// [`KeyTerms`]).
    pub(crate) fn persisted(self) -> u64 {
        tagged(self.tagged_of(Class::Stable))
    }

    /// All the terms as one number, 0 when there are none: what a key that stays in memory mixes in. It moves with an
    /// arrival and with any model install or removal (the model generation), which a persisted key does not follow:
    /// that moves with which models are installed, not with how many times one was.
    pub(crate) fn fold(self) -> u64 {
        tagged(std::iter::once((TERM_PERSISTED, self.persisted())).chain(self.tagged_of(Class::PerProcess)))
    }

    /// The terms of a render reading `level`: a file another device sent renders afresh, not what is made from the
    /// thumbnail level (grid thumbnails are cached by their own key and the better file changes little of them).
    pub(crate) fn at(self, level: SourceLevel) -> Self {
        let mut at = self;
        if level == SourceLevel::Thumb {
            for term in Self::TERMS.iter().filter(|t| t.at_thumb == AtThumb::Zero) {
                (term.set)(&mut at, 0);
            }
        }
        at
    }

    /// The salt of a grid thumbnail's [`thumb_key`] made from `level`: a thumbnail read from the preview source is
    /// cached apart from one read from the thumbnail source (blurry thumbnails cached for tight crops before issue
    /// #1197 render again). Only the stable terms are in it: a thumbnail is kept on disk.
    pub(crate) fn thumb_salt(self, level: SourceLevel) -> u64 {
        let stable = self.persisted();
        if level == SourceLevel::Thumb { stable } else { tagged([(TERM_PERSISTED, stable), (TERM_LEVEL, level as u64 + 1)]) }
    }

    /// The most states [`Self::stable_states`] can give: one for each choice of every stable term's value, now or one
    /// of its `max_earlier` earlier ones. Held to [`MAX_STABLE_STATES`] at compile time.
    pub(crate) const fn max_stable_states() -> usize {
        let mut states = 1usize;
        let mut rest = Self::TERMS;
        while let [term, tail @ ..] = rest {
            if matches!(term.class, Class::Stable) {
                states = states.saturating_mul(1 + term.max_earlier);
            }
            rest = tail;
        }
        states
    }

    /// The states these terms' stable part may have been in on its way to now, now included and first: each term that
    /// is set now is, in turn, as it is or one of the values it had before (`earlier` of its row in [`Self::TERMS`]:
    /// a denoised picture, a model, a header not there yet; the fill network another one or none), all combinations.
    /// A picture kept before a term appeared or changed is under the key of such a state, which is how one finds it
    /// again ([`Session::full_view_keys`]). What the term's row does not list is not guessed, and there are at most
    /// [`Self::max_stable_states`] of them.
    pub(crate) fn stable_states(self) -> Vec<Self> {
        let mut states = vec![self];
        for term in Self::TERMS.iter().filter(|t| t.class == Class::Stable) {
            let now = (term.get)(&self);
            if now == 0 {
                continue;
            }
            let mut before: Vec<u64> = Vec::new();
            for value in (term.earlier)(now) {
                if value != now && !before.contains(&value) && before.len() < term.max_earlier {
                    before.push(value);
                }
            }
            let more: Vec<Self> = states
                .iter()
                .flat_map(|state| {
                    before.iter().map(move |value| {
                        let mut earlier = *state;
                        (term.set)(&mut earlier, *value);
                        earlier
                    })
                })
                .collect();
            states.extend(more);
        }
        states
    }
}

/// The in-memory key of a render job: its settings (`settings_hash`), size, crop, source `level`, photo `id`, `content`
/// ([`photo_content_term`]) and `terms`. The photo id is in it because two photos with the same settings and size must not
/// share a result (a view slot showing photo A would otherwise look current for photo B), the content because a file
/// changed on disk (Reload) renders afresh, the terms because a changed denoise, model or arrival must not serve a
/// stale picture. Both [`Session::render_job`] and [`Session::preview_job`] build theirs here. It never leaves the
/// process, so it takes all the `terms` ([`KeyTerms::fold`]), the per-process ones too.
#[allow(clippy::too_many_arguments)]
pub(crate) fn memory_key(
    settings_hash: u64,
    max_w: usize,
    max_h: usize,
    apply_crop: bool,
    level: SourceLevel,
    id: PhotoId,
    content: u64,
    terms: KeyTerms,
) -> u64 {
    settings_hash
        ^ ((max_w as u64) << 40)
        ^ ((max_h as u64) << 20)
        ^ (apply_crop as u64)
        ^ (level as u64) << 60
        ^ id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ content.rotate_left(17)
        ^ terms.fold()
}

/// The in-memory key of a variant or face tile's slot: its kept key `ck` (which has the stable terms only) and the rest of
/// the `terms`, so the view that shows it asks again when one of those moves.
pub(crate) fn slot_key(ck: Hash128, terms: KeyTerms) -> u64 {
    (ck.0 as u64) ^ ((ck.0 >> 64) as u64) ^ terms.fold()
}

/// What a decode of the file with this `content_key` is shared under. Only [`photo_source_key`] makes it.
fn source_key_of(content_key: &str) -> Hash128 {
    Hasher128::new().str(content_key).finish()
}

/// What a decode of photo `p`'s file is shared under (its [`RenderJob::source_key`], and the content its
/// [`SourceRef::File`] carries): [`source_key_of`] its [`pixels_key`]. The one place the decode's content key is made
/// from a photo, so a job's key, the key a [`SourceRef`] built from the photo carries, the key [`Session::accept`] checks
/// a result against and a pixel-statistics decode's are one definition (review 6439, F08).
pub(crate) fn photo_source_key(p: &Photo) -> Hash128 {
    source_key_of(&pixels_key(p))
}

/// The part of a photo's pixels' identity that a job's in-memory key folds in: the low bits of [`photo_source_key`], so
/// the in-memory key and the decode's share cannot name two contents.
pub(crate) fn photo_content_term(p: &Photo) -> u64 {
    photo_source_key(p).0 as u64
}

/// A kept render's cache key of kind `kind` ("view", "variant"): the photo's pixels, its `settings_hash`, a `shape`
/// (the crop flag of a view, the edge of a tile), the renderer version, the camera profiles, its sensor maps and its
/// `terms` ([`KeyTerms::persisted`], mixed in only when not 0: it is kept on disk, so it takes the terms that read the
/// same in the next launch and not the per-process ones). The view, the 1:1 view (built on it), the variant and the
/// face tile keys are all this layout ([`KeptKey`] makes them from the same prefix and end); this is the one a test
/// pins the layout with.
#[cfg(test)]
pub(crate) fn kept_key(p: &Photo, kind: &str, settings_hash: u64, shape: u64, terms: KeyTerms) -> Hash128 {
    kept_key_of(p, kind, settings_hash, shape, crate::camera_profiles::cache_key(), sensor_key(p), terms)
}

/// [`kept_key`] with the two numbers that come from the machine (the `profiles` key, the `sensor` key) given: what its
/// on-disk layout is made of, which a test can pin without the machine's camera profiles in it.
#[cfg(test)]
pub(crate) fn kept_key_of(p: &Photo, kind: &str, settings_hash: u64, shape: u64, profiles: u64, sensor: u64, terms: KeyTerms) -> Hash128 {
    kept_end(kept_prefix(p, kind, settings_hash, shape, profiles, sensor), terms)
}

/// A kept key's end: its `prefix` and the stable `terms` (mixed in only when not 0).
fn kept_end(prefix: Hasher128, terms: KeyTerms) -> Hash128 {
    with_term(prefix, terms.persisted())
}

/// What a [`kept_key_of`] is made of before its terms.
fn kept_prefix(p: &Photo, kind: &str, settings_hash: u64, shape: u64, profiles: u64, sensor: u64) -> Hasher128 {
    let mut k = Hasher128::new();
    k.str(&pixels_key(p)).str(kind).u64(settings_hash).u64(shape).u64(RENDER_CACHE_VERSION).u64(profiles).u64(sensor);
    k
}

/// A grid thumbnail's cache key: the photo's pixels (`content_key`), its settings, the bucket, the renderer
/// `version`, the camera profiles, the `sensor` maps ([`sensor_key`]), and its `salt` ([`KeyTerms::thumb_salt`]: the
/// stable terms only, it is kept on disk).
#[cfg(test)]
pub(crate) fn thumb_key(content_key: &str, settings_hash: u64, bucket: usize, version: u64, sensor: u64, salt: u64) -> Hash128 {
    thumb_key_of(content_key, settings_hash, bucket, version, crate::camera_profiles::cache_key(), sensor, salt)
}

/// [`thumb_key`] with the camera `profiles` key given (as [`kept_key_of`]).
#[cfg(test)]
pub(crate) fn thumb_key_of(content_key: &str, settings_hash: u64, bucket: usize, version: u64, profiles: u64, sensor: u64, salt: u64) -> Hash128 {
    // (only a render that has a term has it in its key, so every other thumbnail stays valid)
    with_term(thumb_prefix(content_key, settings_hash, bucket, version, profiles, sensor), salt)
}

/// What a [`thumb_key_of`] is made of before its salt.
fn thumb_prefix(content_key: &str, settings_hash: u64, bucket: usize, version: u64, profiles: u64, sensor: u64) -> Hasher128 {
    let mut k = Hasher128::new();
    k.str(content_key).u64(settings_hash).u64(bucket as u64).u64(version).u64(profiles).u64(sensor);
    k
}

/// The maker of a grid thumbnail's key: `terms` taken at source `level` ([`KeyTerms::at`]), for `bucket` and the renderer
/// `version`. The one place a thumbnail's key is put together ([`Session::thumb_job`], [`KeptThumb`]'s lookups).
fn thumb_kept(content_key: &str, settings_hash: u64, bucket: usize, version: u64, sensor: u64, terms: KeyTerms, level: SourceLevel) -> KeptKey {
    KeptKey {
        prefix: thumb_prefix(content_key, settings_hash, bucket, version, crate::camera_profiles::cache_key(), sensor),
        terms,
        level: Some(level),
        end: KeptEnd::Thumb(level),
    }
}

/// How a [`KeptKey`] ends: what is done with its terms once the prefix is hashed.
#[derive(Clone, Copy, Debug)]
enum KeptEnd {
    /// The stable terms ([`kept_key_of`]).
    Persisted,
    /// The stable terms, and then the 1:1 preview's own mark ([`Session::full_view_key`]).
    FullView,
    /// A grid thumbnail's salt ([`KeyTerms::thumb_salt`] at the level it reads, [`thumb_key_of`]).
    Thumb(SourceLevel),
}

/// A kept picture's cache key, made from what a render of its photo is expected to be backed by
/// ([`MediaCache::prediction`]) and remade from what actually backed it ([`Self::for_stand_in`]). A job asks
/// the cache under [`Self::predicted`] and writes under the key of the stand-in its decoded source turned out to have,
/// so a render that started on a thumbnail and ended after the smart preview arrived keeps its picture under the
/// thumbnail's key, which nobody expects any more. The key is made here and nowhere else: [`Session::view_key`],
/// [`Session::full_view_key`], [`Session::variant_key`] and the grid thumbnail's all read it, so the key a job asks under
/// and the one it writes under cannot be two layouts.
#[derive(Clone, Debug)]
pub struct KeptKey {
    prefix: Hasher128,
    /// The terms as the job built them (its prediction).
    terms: KeyTerms,
    /// The source level the terms were taken at ([`KeyTerms::at`]), applied again to the actual ones; `None` for a key
    /// that takes them as they are (the loupe's views).
    level: Option<SourceLevel>,
    end: KeptEnd,
}

impl KeptKey {
    fn finish(&self, terms: KeyTerms) -> Hash128 {
        match self.end {
            KeptEnd::Persisted => kept_end(self.prefix.clone(), terms),
            KeptEnd::FullView => full_of_view(kept_end(self.prefix.clone(), terms)),
            KeptEnd::Thumb(level) => with_term(self.prefix.clone(), terms.thumb_salt(level)),
        }
    }

    /// The key a job asks under: the one its prediction makes.
    pub fn predicted(&self) -> Hash128 {
        self.finish(self.terms)
    }

    /// The key of the same picture as `made` says it was made: where a render keeps what it made. The terms the job
    /// predicted, but for the ones the render found otherwise (what backed it, the models and the denoised picture it
    /// used when it ran).
    pub fn for_made(&self, made: &Made) -> Hash128 {
        let mut actual = self.terms.backed_by(made.backing);
        if let Some(models) = made.models {
            actual.models_identity = models;
        }
        if let Some(denoise) = made.denoise {
            actual.denoise = denoise;
        }
        if let Some((filters, _)) = made.filters {
            actual.plugin_filters = filters;
        }
        self.finish(self.level.map_or(actual, |level| actual.at(level)))
    }

    /// The key of the same picture made from `stand_in`, its file's version not known: [`Self::for_made`] of nothing
    /// else being different.
    pub fn for_stand_in(&self, stand_in: StandIn) -> Hash128 {
        self.for_made(&Made::of(Backing::unversioned(stand_in)))
    }
}

/// The key of a 1:1 preview kept beside the view `v` it is built on.
pub(crate) fn full_of_view(v: Hash128) -> Hash128 {
    Hasher128::new().u64(v.0 as u64).u64((v.0 >> 64) as u64).str("1:1").finish()
}

/// A cache a [`RenderJob`] reads and keeps pictures in, with the one [`KeptKey`] that makes every key it uses there: the
/// key it asks under ([`Self::asked`], what [`MediaCache::prediction`] expects to back the render) and the key it
/// keeps what it made under ([`Self::under`], remade from what actually backed it). The two are made by the one maker
/// and the key is not stored apart from it, so a job cannot ask under a key whose maker it lacks, and nothing can set one
/// of them to another value.
#[derive(Clone)]
pub struct JobCache {
    cache: Arc<PreviewCache>,
    key: KeptKey,
    asked: Hash128,
    /// What the job tells the memo of stand-ins when its render is done ([`Learning`]); `None` for a job that has no
    /// prediction to correct (a clip, a scene, the browser build).
    learning: Option<Learning>,
}

impl JobCache {
    pub(crate) fn new(cache: Arc<PreviewCache>, key: KeptKey) -> Self {
        let asked = key.predicted();
        JobCache { cache, key, asked, learning: None }
    }

    /// This cache, whose job reports what backed its render to `learning`.
    pub(crate) fn with_learning(mut self, learning: Option<Learning>) -> Self {
        self.learning = learning;
        self
    }

    /// The same cache, with another maker of the key (a 1:1 preview is kept apart from the view).
    pub(crate) fn rekeyed(&self, key: KeptKey) -> Self {
        Self::new(self.cache.clone(), key).with_learning(self.learning.clone())
    }

    pub fn cache(&self) -> &Arc<PreviewCache> {
        &self.cache
    }

    /// The key a job looks for its picture under: the one its prediction makes.
    pub fn asked(&self) -> Hash128 {
        self.asked
    }

    /// The cache and [`Self::asked`] (where a lookup is made).
    pub fn asking(&self) -> (Arc<PreviewCache>, Hash128) {
        (self.cache.clone(), self.asked)
    }

    /// The key a picture is kept under when the render was `made` as that says (`None`: not known, the one asked under).
    pub fn under(&self, made: Option<Made>) -> Hash128 {
        made.map_or(self.asked, |made| self.key.for_made(&made))
    }
}

/// How many renderer versions back a missing photo's thumbnail is looked for ([`KeptThumb::picture`]).
pub(crate) const KEPT_VERSIONS: u64 = 8;

/// Where a grid thumbnail of the photo's own settings keeps its photo's last picture, and how to find one an
/// earlier version of the app rendered: what the cell shows while the original is missing (a drive that isn't
/// mounted), when an update or a camera profile has changed the thumbnail's key since the photo was last seen.
/// For a photo whose original is there, its kept thumbnail of the current settings stands in while the render for this
/// version and size is on its way ([`KeptThumb::stand_in`]).
#[derive(Clone)]
pub struct KeptThumb {
    cache: Arc<PreviewCache>,
    /// The cache's generation when the job was made: a job from before a clear writes nothing.
    generation: u64,
    /// [`kept_thumb_key`].
    alias: Hash128,
    content_key: String,
    settings_hash: u64,
    bucket: usize,
    version: u64,
    sensor: u64,
    /// The terms the job predicted and the source level they were taken at: with the fields above, what [`Self::kept_at`]
    /// makes every thumbnail key of this photo from, the job's own included ([`KeptKey`], the one maker).
    terms: KeyTerms,
    level: SourceLevel,
    /// A thumbnail of this look stored at a larger size serves this job, fitted down ([`Self::larger_keys`]): a
    /// phone's ([`MediaCache::phone_thumbs`]). A computer renders each size.
    serve_larger: bool,
    /// The photo has only its import look ([`crate::import::has_import_look`]): a kept thumbnail whose record names no
    /// settings (kept before records did) may stand in for it, as may one saved after the photo's last edit ([`kept_may_stand_in`]).
    import_look: bool,
    /// When the photo was last edited (its catalog `edited` time; `None`: never edited): a kept thumbnail saved after
    /// it shows the photo's current settings ([`kept_newer_than_edit`]).
    edited: Option<String>,
}

/// Whether a kept thumbnail with `record` ([`KeptThumb::keep`]) may stand in for a photo whose settings hash is
/// `settings_hash`: a record that names settings, when they are these; one kept before records did, when `trust_old`
/// (the photo has its import look, or the picture was saved after the photo's last edit: [`kept_newer_than_edit`]).
pub(crate) fn kept_may_stand_in(record: Option<&[u8]>, settings_hash: u64, trust_old: bool) -> bool {
    match record.and_then(|r| r.get(24..32)).and_then(|b| <[u8; 8]>::try_from(b).ok()) {
        Some(b) => u64::from_le_bytes(b) == settings_hash,
        None => trust_old,
    }
}

/// Whether a kept thumbnail saved at `saved_at` (its file's time) shows the settings of a photo last edited at
/// `edited` (its catalog edit time): saved after the edit, or the photo was never edited. An edit time or file time
/// that can't be read never trusts it.
pub(crate) fn kept_newer_than_edit(saved_at: Option<std::time::SystemTime>, edited: Option<&str>) -> bool {
    let Some(edited) = edited else {
        return true;
    };
    let Some(edit_secs) = lcc_catalog::dates::instant(edited) else {
        return false;
    };
    let Some(saved_secs) = saved_at.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).and_then(|d| i64::try_from(d.as_secs()).ok()) else {
        return false;
    };
    saved_secs > edit_secs
}

impl KeptThumb {
    /// Whether a kept thumbnail is there to stand in (cheap: no picture is read).
    pub(crate) fn has_picture(&self) -> bool {
        self.cache.has(self.alias)
    }

    /// The kept thumbnail as a stand-in for a photo whose original is there, while its render for this version and
    /// size is on its way: only when it shows the photo's current settings ([`kept_may_stand_in`], [`kept_newer_than_edit`]).
    pub(crate) fn stand_in(&self) -> Option<Arc<Rgba8>> {
        // (settled before the picture is read: reading a file unused for a long while brings its date forward, which would
        // make a picture from before the edit look newer than the edit the next time)
        let saved_at = self.cache.disk().and_then(|d| d.modified(self.alias));
        let trust_old = self.import_look || kept_newer_than_edit(saved_at, self.edited.as_deref());
        let fits = |record: Option<&[u8]>| kept_may_stand_in(record, self.settings_hash, trust_old);
        if !fits(self.cache.latest_meta(self.alias).as_deref()) {
            return None;
        }
        // (asked again of the record that comes with the picture: a write may have landed between)
        let (img, record) = self.cache.get_latest_with(self.alias)?;
        fits(record.as_deref()).then_some(img)
    }

    /// The salt of the keys this job asks under ([`KeyTerms::thumb_salt`]).
    #[cfg(test)]
    fn salt(&self) -> u64 {
        self.terms.thumb_salt(self.level)
    }

    /// The maker of this photo's thumbnail key at `bucket`, as the renderer of `version` made it ([`thumb_kept`]).
    fn kept_at(&self, bucket: usize, version: u64) -> KeptKey {
        thumb_kept(&self.content_key, self.settings_hash, bucket, version, self.sensor, self.terms, self.level)
    }

    /// The keys a thumbnail of this photo at `bucket` made by the renderer of `version` may be under, the most likely
    /// first: made from the photo's own file (what an original that was there made, and what an offline photo shows
    /// while its original is away), and made from what this job expects to back it (a stand-in's, when it is offline
    /// now). The two are one key for a photo whose original is there and for a thumbnail-level render.
    fn keys_at(&self, bucket: usize, version: u64) -> impl Iterator<Item = Hash128> {
        let kept = self.kept_at(bucket, version);
        let (own, expected) = (kept.for_stand_in(StandIn::Own), kept.predicted());
        std::iter::once(own).chain((expected != own).then_some(expected))
    }

    /// The cache keys of this thumbnail (the same settings, version, camera profiles, sensor maps and source level)
    /// at the larger sizes, smallest first: each is this picture rendered larger, so one stored serves this job
    /// fitted down (a phone's cell that needs 384 px where a 512 px thumbnail was rendered before).
    fn larger_keys(&self) -> impl Iterator<Item = Hash128> + '_ {
        THUMB_SIZES.into_iter().filter(|b| *b > self.bucket).flat_map(|b| self.keys_at(b, self.version))
    }

    /// `img`, this job's thumbnail kept under `real` (just rendered, or shown from the cache), is also the photo's
    /// kept thumbnail, unless the kept one has this look already at this size or larger. So a cell shown from the
    /// cache keeps what it shows (a thumbnail cached before photos kept one; a look an undo or a reset went back to),
    /// without a write on every visit or when the filmstrip shows the photo smaller: the record kept with the copy
    /// names its look and size. (The copy itself is looked for too: the disk cache may have let it go and kept the
    /// record.)
    fn keep(&self, real: Hash128, img: Arc<Rgba8>) {
        let mut record = self.kept_at(0, self.version).predicted().0.to_le_bytes().to_vec();
        let look = record.clone();
        record.extend_from_slice(&(self.bucket as u64).to_le_bytes());
        record.extend_from_slice(&self.settings_hash.to_le_bytes());
        let has = self.cache.latest_meta(self.alias);
        let same_look = has.as_deref().and_then(|r| r.get(..16)) == Some(&look[..]);
        let size = has.as_deref().and_then(|r| r.get(16..24)).and_then(|b| <[u8; 8]>::try_from(b).ok()).map(u64::from_le_bytes);
        if same_look
            && size.is_some_and(|s| s >= self.bucket as u64)
            && has.as_deref().is_some_and(|r| r.len() >= 32)
            && self.cache.has(self.alias)
            // (memory has it, but the disk may not: the write was skipped or failed)
            && !self.cache.latest_unsaved(self.alias)
        {
            return;
        }
        self.cache.put_latest_with(self.generation, self.alias, real, img, false, Some(&record));
    }

    /// The picture to show for a photo whose original is missing: its kept thumbnail, else a thumbnail of these
    /// settings cached by this version or one of the [`KEPT_VERSIONS`] before it (this bucket first, then the
    /// others), rendered or the camera JPEG kept in its place. Those older ones are looked for under today's camera
    /// profiles and sensor maps: one cached before either changed is not found. `None`: nothing of this photo is
    /// cached.
    fn picture(&self) -> Option<Arc<Rgba8>> {
        if let Some(img) = self.cache.get_latest(self.alias) {
            return Some(img);
        }
        let buckets = std::iter::once(self.bucket).chain(THUMB_SIZES.into_iter().filter(|b| *b != self.bucket));
        let buckets: Vec<usize> = buckets.collect();
        (0..=KEPT_VERSIONS)
            .filter_map(|back| self.version.checked_sub(back))
            .flat_map(|v| buckets.iter().map(move |b| (v, *b)))
            .flat_map(|(v, b)| self.keys_at(b, v))
            .flat_map(|k| [k, embedded_thumb_key(k)])
            .filter(|k| self.cache.has(*k))
            .find_map(|k| self.cache.get(k))
    }
}

/// A placement as the record kept with a latest picture ([`PreviewCache::put_latest_with`]).
pub(crate) fn placement_bytes(p: Option<&crate::placement::Placement>) -> Option<Vec<u8>> {
    serde_json::to_vec(p?).ok()
}

/// The placement kept with a latest picture (`None`: none kept, or unreadable).
fn placement_from(bytes: Option<&[u8]>) -> Option<crate::placement::Placement> {
    serde_json::from_slice(bytes?).ok()
}

/// The thumbnail cache's key for the camera JPEG standing for the thumbnail of cache key `k`.
fn embedded_thumb_key(k: Hash128) -> Hash128 {
    Hasher128::new().str("embedded-thumb").u64((k.0 >> 64) as u64).u64(k.0 as u64).finish()
}

/// The source a thumbnail of `bucket` px reads when it needs `needed` px of it ([`source_edge_needed`]).
fn thumb_level(needed: usize, bucket: usize) -> SourceLevel {
    if needed <= bucket.saturating_mul(2) { SourceLevel::Thumb } else { SourceLevel::Preview }
}

/// What identifies a photo's pixels for caching: its content hash, else its source. Metadata the app writes into the file
/// changes the hash and not the pixels, so such a file keeps the key it had ([`Photo::first_content_hash`]), and with it
/// its smart preview, thumbnails and analyses.
pub fn content_key(p: &Photo) -> String {
    let browsed = browsed_when(p.local, p.captured.as_deref(), p.captured_fallback.as_deref());
    content_key_of(p.first_content_hash().as_deref(), &p.source, p.file_size, browsed)
}

/// What tells two files apart at one path and size for a browsed photo without a hash (issue #2522: a browse reads a
/// raw sparsely and hashes nothing): its capture time, else its file's date. A card reuses its file names, and an
/// uncompressed raw has one size per camera, so a new photo at an old path must not find the old one's thumbnail.
/// `None` for a library photo: its key stays as it was.
pub fn browsed_when<'a>(local: bool, captured: Option<&'a str>, fallback: Option<&'a str>) -> Option<&'a str> {
    if local { captured.or(fallback) } else { None }
}

/// [`content_key`] from the parts of a photo that make it (a restore reads only these from the catalog it checks caches
/// against). `browsed`: [`browsed_when`].
pub fn content_key_of(content_hash: Option<&str>, source: &Source, file_size: u64, browsed: Option<&str>) -> String {
    match (content_hash, source) {
        (Some(h), _) => h.to_string(),
        (None, Source::Demo { scene }) => format!("demo:{scene}"),
        (None, Source::File { path }) => match browsed {
            Some(when) => format!("file:{path}:{file_size}:{when}"),
            None => format!("file:{path}:{file_size}"),
        },
    }
}

pub fn source_info(p: &Photo) -> SourceInfo {
    let info = source_info_plain(p);
    // faces are never a source for content-aware fill
    let faces: Vec<[f64; 4]> = p
        .meta
        .regions
        .iter()
        .filter(|r| r.kind == lcc_meta::RegionKind::Face)
        .map(|r| [r.rect.x0, r.rect.y0, r.rect.x1, r.rect.y1])
        .filter(|b| b.iter().all(|v| v.is_finite()))
        .take(256)
        .collect();
    SourceInfo { avoid: (!faces.is_empty()).then(|| Arc::new(faces)), identity: source_identity(p), ..info }
}

/// [`SourceInfo::identity`] of `p`: its pixels' key ([`pixels_key`]), the same at every decoded
/// size (`None` for the procedural demo scenes, drawn afresh at each size).
pub(crate) fn source_identity(p: &Photo) -> Option<lcc_pipeline::SourceIdentity> {
    if matches!(p.source, Source::Demo { .. }) {
        return None;
    }
    let key = Hasher128::new().str("source-identity").str(&pixels_key(p)).finish().0 as u64;
    Some(lcc_pipeline::SourceIdentity { key, size: [p.width as usize, p.height as usize] })
}

fn source_info_plain(p: &Photo) -> SourceInfo {
    // Procedural demo scenes are scene-referred HDR (like raw files): use the filmic tone map.
    // (They are drawn afresh at every size, so they have no original size.)
    if matches!(p.source, Source::Demo { .. }) {
        return SourceInfo { raw: true, space_origin: Some("demo".into()), bits_per_sample: Some(32), float: true, ..Default::default() };
    }
    // the thumbnail and preview levels are smaller copies: noise reduction works in the original's pixels (#960)
    let native_long = Some(p.width.max(p.height) as usize).filter(|&n| n > 0);
    SourceInfo { native_long, ..header_info(p) }
}

/// The lens corrections photo `p`'s render applies ([`SourceInfo::lens`]): the file's own, for a raw developed from its
/// sensor data. A raw shown from its embedded preview is a rendered JPEG and carries none; nor does any other file. The one
/// rule: everything that has to draw the render's frame without rendering (the size queries of an export, the
/// frame masks, dust and blemishes convert positions through, Constrain Crop, the generative-fill plan) asks here, and
/// [`header_info`] fills the render's source from it, so they can't disagree on whether the render has a lens warp.
pub fn render_lens(p: &Photo) -> Option<&lcc_develop::EmbeddedLens> {
    if p.develops_raw() { p.embedded_lens.as_deref() } else { None }
}

/// The frame of photo `p`'s render at its stored size, uncropped: what the commands that convert positions between the
/// render and the photo (cable detection, the removal selection, a generative fill's mask) draw it through. Built from
/// [`render_lens`], so none of them can disagree with the render on whether it has a lens warp.
pub(crate) fn render_frame(p: &Photo) -> lcc_pipeline::geometry::Frame {
    lcc_pipeline::geometry::Frame::with_lens(p.width.max(1) as usize, p.height.max(1) as usize, &p.develop, false, render_lens(p))
}

fn header_info(p: &Photo) -> SourceInfo {
    // A raw shown from its embedded preview is a rendered (display-referred) JPEG: relative white
    // balance and the display tone curve, like any other rendered file.
    if p.develops_raw() {
        let relative = p.relative_wb();
        let (temp, tint) = if relative { (6500.0, 0.0) } else { p.as_shot_wb.unwrap_or((5500.0, 0.0)) };
        SourceInfo {
            raw: true,
            as_shot_temp: temp,
            as_shot_tint: tint,
            lens: render_lens(p).copied(),
            relative_wb: relative,
            // (a fitted-look raw edited in Kelvin: its camera's matrices give the scale, see `files::WbScaleOf`)
            legacy_relative_wb: p.fitted_look() && !relative,
            ..Default::default()
        }
    } else {
        SourceInfo::default()
    }
}

impl crate::Session {
    /// What a render of `p` is interpreted against: [`source_info`], generated patches, the catalog's flat-field maps
    /// its settings use, and the analysis source picture ([`Media::analysis_source`]).
    pub fn job_info(&self, p: &Photo) -> SourceInfo {
        SourceInfo {
            generated: self.genfill_store(p),
            vignetting_maps: self.vignetting_calibration_store(p),
            analysis: self.media.analysis_source(p),
            ..source_info(p)
        }
    }

    /// The catalog's flat-field maps photo `p` uses (its settings, History steps, Versions, Before), for its renders;
    /// `None` when it uses none.
    pub fn vignetting_calibration_store(&self, p: &Photo) -> Option<lcc_pipeline::vignetting_calibration::VignettingMapStore> {
        let maps: std::collections::BTreeMap<lcc_develop::VignettingMapId, Arc<lcc_develop::EmbeddedVignettingMap>> =
            p.vignetting_map_ids().filter_map(|id| self.catalog.vignetting_map(id).map(|r| (id.clone(), Arc::new(r.map.clone())))).collect();
        (!maps.is_empty()).then(|| lcc_pipeline::vignetting_calibration::VignettingMapStore(Arc::new(maps)))
    }

    /// One number for what a render of photo `id` is made from: its settings and file, what its record says of the
    /// source, the flat-field maps it uses and the terms the export job's own key takes (denoise, models, stand-ins).
    /// A rating, a keyword, an album or another photo's edit leaves it as it is.
    pub fn render_fingerprint(&self, id: PhotoId) -> u64 {
        use std::hash::{Hash, Hasher};
        let Some(p) = self.rendered_photo_of(id) else { return 0 };
        let terms = self.media.key_terms(&p, &p.develop).at(SourceLevel::Full);
        let key = memory_key(p.develop.hash64(), 0, 0, true, SourceLevel::Full, id, photo_content_term(&p), terms);
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (key, p.width, p.height, sensor_key(&p), crate::camera_profiles::cache_key()).hash(&mut h);
        // (where the file is: a relinked original renders again)
        format!("{:?}{:?}", p.source, source_info(&p)).hash(&mut h);
        for map in p.vignetting_map_ids() {
            (map.to_string(), self.catalog.vignetting_map(map).is_some()).hash(&mut h);
        }
        h.finish()
    }

    /// Build a render job for `id` fitting `max_w × max_h`. `before` renders the unedited look.
    pub fn render_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, before: bool, apply_crop: bool) -> Option<RenderJob> {
        self.build_job(id, max_w, max_h, before, apply_crop, None)
    }

    /// The loupe's second picture of a raw (browsed or imported), between its thumbnail and its sharp render: the
    /// same development at [`BETTER_EDGE`] px from a reduced decode (a C-RAW CR3's coarsest wavelet levels, a quarter
    /// of its entropy data), or from the photo's decoded source when it has one. `None` for a file that has no
    /// reduced decode (it would cost a second full decode beside the sharp render) and where the host installed no
    /// such loader. Its decode is never kept as the photo's source ([`Self::accept`]).
    pub fn better_job(&mut self, id: PhotoId, apply_crop: bool) -> Option<RenderJob> {
        let p = self.rendered_photo_of(id)?;
        // (only a CR3 can decode at a reduced size: any other raw keeps its thumbnail as the quick picture)
        if p.kind != MediaKind::Raw || !p.format.eq_ignore_ascii_case("cr3") {
            return None;
        }
        let draft = self.media.draft_loader.clone()?;
        let mut job = self.build_job(id, BETTER_EDGE, BETTER_EDGE, false, apply_crop, None)?;
        match &mut job.source {
            // (a denoised photo's picture comes from its denoised twin, which a reduced decode does not have)
            SourceRef::File { denoise: Some(_), .. } => return None,
            SourceRef::File { max_edge, reduced, fallback, .. } => {
                *max_edge = BETTER_EDGE;
                *reduced = Some(draft);
                *fallback = None;
            }
            SourceRef::Loaded(_) | SourceRef::Fit { .. } => {}
            _ => return None,
        }
        job.cache = None;
        job.view_cache = None;
        job.latest = None;
        job.kept = None;
        Some(job)
    }

    /// A grid/filmstrip thumbnail job: the long edge is rounded up to one of [`THUMB_SIZES`]
    /// (≥ `long_edge`) and the result comes from / goes to the thumbnail cache (memory + disk).
    pub fn thumb_job(&mut self, id: PhotoId, long_edge: usize) -> Option<RenderJob> {
        let b = thumb_bucket(long_edge);
        let mut job = self.build_job(id, b, b, false, true, Some(b))?;
        // (a thumbnail may develop a smaller copy of the raw image that the file keeps)
        if let SourceRef::File { reduced, .. } = &mut job.source {
            reduced.clone_from(&self.media.reduced_loader);
        }
        Some(job)
    }

    /// Whether this device's grid makes thumbnails from stored pictures: a computer. A phone keeps its own rule
    /// ([`MediaCache::phone_thumbs`]) and the browser build renders each size.
    pub fn stored_thumbs(&self) -> bool {
        !self.media.phone_thumbs && !cfg!(target_arch = "wasm32")
    }

    /// Let the grid thumbnail `job` be scaled down from a picture already stored with the photo's current settings
    /// (`thumb_source`). The grid asks for this; Build Previews does not, so it still renders and keeps the 512 px one.
    pub fn use_stored_sources(&mut self, job: &mut RenderJob) {
        if !self.stored_thumbs() {
            return;
        }
        let Some((version, sensor, content_key, settings_hash, bucket)) =
            job.kept.as_ref().map(|k| (k.version, k.sensor, k.content_key.clone(), k.settings_hash, k.bucket))
        else {
            return;
        };
        let Some(p) = self.rendered_photo_of(job.photo) else { return };
        let (terms, _) = self.media.key_terms_and_learning(&p, &job.settings);
        // (where the photo's own file made it, and where what is expected to back this job did)
        let both = |kept: KeptKey| {
            let (own, expected) = (kept.for_stand_in(StandIn::Own), kept.predicted());
            std::iter::once(own).chain((expected != own).then_some(expected))
        };
        let thumbs = |b: usize| {
            let level = thumb_level(source_edge_needed(&p, &job.settings, true, b), b);
            both(thumb_kept(&content_key, settings_hash, b, version, sensor, terms.at(level), level))
        };
        let asked = job.cache.as_ref().map(JobCache::asked);
        let full: Vec<Hash128> = thumbs(THUMB_SOURCE_EDGE).filter(|k| Some(*k) != asked).collect();
        let mut others: Vec<Hash128> = THUMB_SIZES.into_iter().filter(|b| *b > bucket && *b < THUMB_SOURCE_EDGE).flat_map(thumbs).collect();
        // (the large preview: not of a video, whose poster is graded on its own, nor of an HDR photo, whose loupe
        // picture is not the thumbnail's)
        if p.kind != MediaKind::Video && !job.settings.hdr.enabled {
            others.extend(both(Self::view_kept(&p, true, terms, KeptEnd::Persisted)));
        }
        // (without a disk cache only what is in memory can serve, and that is known here without looking at any file)
        let cache = &self.media.rendered;
        if cache.disk().is_none() && !full.iter().chain(&others).any(|&k| cache.get_in_memory(k).is_some()) {
            return;
        }
        job.stored = Some(StoredSources { bucket, full, others, only: false });
    }

    fn build_job(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        before: bool,
        apply_crop: bool,
        thumb_bucket: Option<usize>,
    ) -> Option<RenderJob> {
        // solved Content-Aware fills are kept in the library's own folder (the wedding's), not the system drive
        lcc_pipeline::spots::set_fill_cache_dir(self.library.as_ref().filter(|l| l.on_disk).map(|l| l.dir.join("fills")));
        let p = self.rendered_photo_of(id)?;
        let settings = if before { Arc::new(self.before_settings(&p)) } else { p.develop.clone() };
        // a clip's poster is graded and cropped like its frames (`lcc_pipeline::grade::video_develop`)
        let settings = if p.kind == MediaKind::Video { Arc::new(lcc_pipeline::grade::video_develop(&settings)) } else { settings };
        // the crop tool's uncropped view doesn't depend on the crop box or the straighten angle: a
        // drag of either must not re-render it (issue #60)
        let uncropped = !apply_crop && !settings.crop.geometry.is_identity();
        let settings = if uncropped { Arc::new(without_crop(&settings)) } else { settings };
        let needed = source_edge_needed(&p, &settings, apply_crop, max_w.max(max_h));
        // a cropped grid thumbnail stretches the thumbnail source up to 2x; past that (issue #1197:
        // the tighter the crop, the blurrier) it reads a source of the size it needs, at most the
        // preview, never the original
        let level = match thumb_bucket {
            Some(b) => thumb_level(needed, b),
            None => SourceLevel::for_size(needed),
        };
        let mut source = self.media.source_ref(&p, level);
        // an original too big to decode whole within the memory budget is decoded smaller for the window (a 200 MP
        // phone JPEG); an export reads it whole ([`Self::full_resolution_source`])
        if level == SourceLevel::Full
            && thumb_bucket.is_none()
            && let SourceRef::File { max_edge, .. } = &mut source
            && let Some(cap) = crate::memory::interactive_edge_cap(p.width, p.height)
        {
            *max_edge = cap.min(*max_edge);
        }
        let discard_source = thumb_bucket.is_some() && level == SourceLevel::Preview;
        if discard_source
            && let SourceRef::File { max_edge, .. }
            | SourceRef::Demo { max_edge, .. }
            | SourceRef::Video { max_edge, .. }
            | SourceRef::Smart { max_edge: Some(max_edge), .. } = &mut source
        {
            *max_edge = needed.min(*max_edge);
        }
        // previews shrink as exports do once they shrink a lot (full quality only): sharpening tuned in the
        // loupe then matches the export's Lanczos-3 downscale; grid thumbnails stay soft
        let downscale = if thumb_bucket.is_none() { lcc_pipeline::Downscale::Preview } else { lcc_pipeline::Downscale::Smooth };
        let request = RenderRequest { apply_crop, downscale, ..RenderRequest::fit(max_w, max_h) };
        // the photo id is part of the key: two photos with the same settings and size must not
        // share a result (a view slot showing photo A would otherwise look current for photo B)
        // …and so is the file's content: a file changed on disk (Reload) renders afresh
        let content_key = pixels_key(&p);
        let source_key = photo_source_key(&p);
        let content = photo_content_term(&p);
        // Temporary "before" settings must not replace the photo's cached develop hash.
        let settings_hash = if before || uncropped { settings.hash64() } else { self.media.settings_hashes.get(id, &settings) };
        let (terms, learning) = self.media.key_terms_and_learning(&p, &settings);
        // (a view's slot follows every term its kept picture is keyed by ([`Session::view_terms`]): what stands in for the
        // photo is one of them, and a loupe small enough to read the thumbnail level is drawn from the better file once
        // it is there. A grid thumbnail's does not: its picture is kept under the terms of its level)
        let slot_terms = if thumb_bucket.is_some() { terms.at(level) } else { terms };
        let terms = terms.at(level);
        let key = memory_key(settings_hash, max_w, max_h, apply_crop, level, id, content, slot_terms);
        let version = self.media.thumb_version;
        let sensor = sensor_key(&p);
        let cache_kept = thumb_bucket.map(|b| thumb_kept(&content_key, settings_hash, b, version, sensor, terms, level));
        let cache = cache_kept.map(|k| JobCache::new(self.media.rendered.clone(), k).with_learning(learning));
        // a thumbnail of the photo's own settings is its latest grid picture too, and the one its cell
        // keeps showing while the original is missing
        let latest = cache.as_ref().filter(|_| !before).map(|c| (c.cache().clone(), latest_thumb_key(&p)));
        let kept = cache.as_ref().zip(thumb_bucket).filter(|_| !before && apply_crop).map(|(c, bucket)| KeptThumb {
            cache: c.cache().clone(),
            generation: c.cache().generation(),
            alias: kept_thumb_key(&p),
            content_key: content_key.clone(),
            settings_hash,
            bucket,
            version,
            sensor,
            terms,
            level,
            serve_larger: self.media.phone_thumbs,
            import_look: crate::import::has_import_look(&p),
            edited: p.edited.clone(),
        });
        let placement = (!before).then(|| self.placement_with(&p, &settings, apply_crop));
        Some(RenderJob {
            drawn_view_cache: false,
            on_screen: false,
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            content: Some(source_key),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: self.job_info(&p),
            settings,
            request,
            key,
            cache,
            stages: None,
            view_cache: None,
            latest,
            kept,
            placement,
            display: None,
            preview_cut: None,
            display_fit: None,
            hdr_texels: None,
            superseded: None,
            discard_source,
            load_only: false,
            larger_face_keys: Vec::new(),
            stored: None,
            latest_max_edge: None,
        })
    }

    /// Where a render of photo `id` with its current settings lies in it, and its look
    /// ([`crate::placement::Placement`]; `apply_crop`: cropped, as the loupe and grid show it).
    pub fn placement_of(&mut self, id: PhotoId, apply_crop: bool) -> Option<crate::placement::Placement> {
        // as it renders: a browsed photo's body profile is part of its look, so the settings stored in its record
        // would refuse every picture made of it, and the loupe stayed empty until the full render
        let p = self.rendered_photo_of(id)?;
        let settings = p.develop.clone();
        Some(self.placement_with(&p, &settings, apply_crop))
    }

    fn placement_with(&mut self, p: &Photo, settings: &Arc<DevelopSettings>, apply_crop: bool) -> crate::placement::Placement {
        if let Some((s, pl)) = self.media.placements.get(&(p.id, apply_crop))
            && s.as_ptr() == Arc::as_ptr(settings)
        {
            return *pl;
        }
        // a clip is drawn through its video sections only (`build_job`, [`lcc_pipeline::grade::video_develop`]):
        // the placement stored on its render and the one wanted of it must read the same look, or no picture of
        // the clip would ever stand in for it. (Cached on the caller's settings, not the projection.)
        let pl = if p.kind == MediaKind::Video {
            crate::placement::Placement::of(p, &lcc_pipeline::grade::video_develop(settings), apply_crop)
        } else {
            crate::placement::Placement::of(p, settings, apply_crop)
        };
        if self.media.placements.len() >= 2 * SETTINGS_HASH_ENTRIES {
            self.media.placements.clear();
        }
        self.media.placements.insert((p.id, apply_crop), (Arc::downgrade(settings), pl));
        pl
    }

    /// A render of `id` with `settings` in place of its own, fitting `max_w × max_h` (the loupe's
    /// temporary preview while hovering a preset or profile; nothing is committed or cached).
    pub fn preview_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool, settings: &DevelopSettings) -> Option<RenderJob> {
        let mut job = self.render_job(id, max_w, max_h, false, apply_crop)?;
        let p = self.rendered_photo_of(id)?;
        job.settings = Arc::new(settings.clone());
        job.latest = None;
        job.kept = None;
        job.placement = None;
        // the key of any render of this photo with these settings (the photo, its content and what its render
        // depends on beyond them), not a formula of its own
        let terms = self.media.key_terms(&p, settings);
        job.key = memory_key(settings.hash64(), max_w, max_h, apply_crop, job.level, id, photo_content_term(&p), terms);
        Some(job)
    }

    /// The picture a model reads whose result the photo's settings keep (Smooth Skin, Retouch): a
    /// [`Self::preview_job`] from the file, never from a picture in memory. Run it with
    /// [`RenderJob::run_for_edits`].
    pub(crate) fn model_input_job(&mut self, id: PhotoId, edge: usize, settings: &DevelopSettings) -> Option<RenderJob> {
        let photo = self.rendered_photo_of(id)?;
        let mut job = self.preview_job(id, edge, edge, false, settings)?;
        job.source = self.media.source_ref_uncached(&photo, job.level);
        Some(job)
    }

    /// Cache key of a variant thumbnail ([`Self::variant_job`]): `terms` are those of its render
    /// ([`MediaCache::key_terms`] of `settings`, [`KeyTerms::at`] the source level it reads).
    #[cfg(test)]
    pub(crate) fn variant_key(p: &Photo, settings: &DevelopSettings, edge: usize, terms: KeyTerms) -> Hash128 {
        Self::variant_kept(p, settings, edge, terms, None).predicted()
    }

    /// [`Self::variant_key`] as a [`KeptKey`]; `level`: the source level `terms` were taken at ([`KeyTerms::at`]).
    pub(crate) fn variant_kept(p: &Photo, settings: &DevelopSettings, edge: usize, terms: KeyTerms, level: Option<SourceLevel>) -> KeptKey {
        let prefix = kept_prefix(p, "variant", settings.hash64(), edge as u64, crate::camera_profiles::cache_key(), sensor_key(p));
        KeptKey { prefix, terms, level, end: KeptEnd::Persisted }
    }

    /// A thumbnail of `id` rendered with `settings` instead of its own (profile and preset
    /// browsers): from the thumbnail-level source, long edge `edge` (≤ 512), cropped. The result
    /// is cached (memory + the library's disk cache) under the photo's content and the settings
    /// hash, so a variant renders once; `key` is derived from the same hash, so a frontend can
    /// keep one texture per variant.
    pub fn variant_job(&mut self, id: PhotoId, settings: &DevelopSettings, edge: usize) -> Option<RenderJob> {
        let p = self.catalog.photo(id)?.clone();
        let edge = edge.clamp(16, SourceLevel::Thumb.max_edge());
        let level = SourceLevel::Thumb;
        let source = self.media.source_ref(&p, level);
        let (terms, learning) = self.media.key_terms_and_learning(&p, settings);
        let terms = terms.at(level);
        let ck = Self::variant_kept(&p, settings, edge, terms, Some(level));
        Some(RenderJob {
            drawn_view_cache: false,
            on_screen: false,
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            content: Some(photo_source_key(&p)),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: self.job_info(&p),
            settings: Arc::new(settings.clone()),
            request: RenderRequest { apply_crop: true, ..RenderRequest::fit(edge, edge) },
            // (the picture is kept under `ck`, which has the stable terms only; the slot that shows it follows the rest too)
            key: slot_key(ck.predicted(), terms),
            cache: Some(JobCache::new(self.media.rendered.clone(), ck).with_learning(learning)),
            stages: None,
            view_cache: None,
            display: None,
            preview_cut: None,
            display_fit: None,
            hdr_texels: None,
            superseded: None,
            discard_source: false,
            load_only: false,
            latest: None,
            kept: None,
            placement: None,
            larger_face_keys: Vec::new(),
            stored: None,
            latest_max_edge: None,
        })
    }

    /// Where `face` (normalized, in the photo's upright frame) lies in its tile ([`Self::face_job`]),
    /// as fractions of the tile: what a face tile outlines, so a tile with two faces in it says which
    /// one it is about (issue #1147). `None` for an unknown photo.
    pub fn face_in_tile(&self, id: PhotoId, face: lcc_geom::Rect) -> Option<lcc_geom::Rect> {
        let p = self.rendered_photo_of(id)?;
        let sq = face_square(&p, face);
        rect_within(sq.face, sq.rect)
    }

    /// The whole photo a face is in, with the photo's look but without its crop (a face may lie
    /// outside it), long edge `edge` (≤ 512), and where `face` (normalized, upright frame) lies in
    /// that picture: the hover preview of a face tile (issue #1147). Cached like [`Self::variant_job`].
    pub fn face_photo_job(&mut self, id: PhotoId, face: lcc_geom::Rect, edge: usize) -> Option<(RenderJob, lcc_geom::Rect)> {
        let p = self.rendered_photo_of(id)?;
        let at = rect_within(p.develop.orientation.map_norm_rect(face), lcc_geom::Rect::UNIT)?;
        let settings = without_crop(&p.develop);
        let job = self.variant_job(id, &settings, edge)?;
        Some((job, at))
    }

    /// A square close-up of `face` (normalized, in the photo's upright frame) for a People card: the
    /// photo's own look with its crop replaced by a square around the face (room for hair and chin),
    /// at least `edge` pixels across (rounded up to [`FACE_EDGE_STEP`], ≤ 512, so a tile size
    /// between two steps reuses the cached one). An unedited raw's tile is cut from the camera's
    /// embedded preview when that holds the square at [`crate::face_tiles::SOFT_LIMIT`] of the
    /// size asked or more ([`crate::face_tiles`]); else, and for every other photo, the source
    /// level is the smallest that keeps the face sharp, up to the preview. Cached (memory and the
    /// library's thumbnail cache on disk) like [`Self::variant_job`], and `key` likewise follows
    /// the content: a later launch shows the tile without reading the original.
    pub fn face_job(&mut self, id: PhotoId, face: lcc_geom::Rect, edge: usize) -> Option<RenderJob> {
        let p = self.rendered_photo_of(id)?;
        let FaceSquare { rect, side, w, h, .. } = face_square(&p, face);
        let mut settings = (*p.develop).clone();
        settings.crop = lcc_develop::Crop { geometry: lcc_geom::CropGeometry { rect, angle: 0.0 }, ..Default::default() };
        let edge = face_edge(edge);
        // pixels along the long edge that leave `edge` across the crop
        let needed = (edge as f64 * w.max(h) / side).ceil().min(SourceLevel::Preview.max_edge() as f64);
        let level = SourceLevel::for_size(needed as usize);
        let source = self.media.source_ref(&p, level);
        let (terms, learning) = self.media.key_terms_and_learning(&p, &settings);
        let terms = terms.at(level);
        let ck = Self::variant_kept(&p, &settings, edge, terms, Some(level));
        let larger_face_keys: Vec<Hash128> = ((edge.saturating_add(FACE_EDGE_STEP))..=SourceLevel::Thumb.max_edge())
            .step_by(FACE_EDGE_STEP)
            .map(|e| Self::variant_kept(&p, &settings, e, terms, Some(level)).predicted())
            .collect();
        let preview_cut = self.face_preview_cut(&p, rect, edge, needed as usize);
        Some(RenderJob {
            drawn_view_cache: false,
            on_screen: false,
            request_id: 0,
            cache_generation: self.media.rendered.generation(),
            content: Some(photo_source_key(&p)),
            photo: id,
            level,
            source,
            origin: p.source.clone(),
            info: self.job_info(&p),
            settings: Arc::new(settings),
            request: RenderRequest { apply_crop: true, ..RenderRequest::fit(edge, edge) },
            // (the picture is kept under `ck`, which has the stable terms only; the slot that shows it follows the rest too)
            key: slot_key(ck.predicted(), terms),
            cache: Some(JobCache::new(self.media.rendered.clone(), ck).with_learning(learning)),
            stages: None,
            view_cache: None,
            display: None,
            preview_cut,
            display_fit: None,
            hdr_texels: None,
            superseded: None,
            discard_source: false,
            load_only: false,
            latest: None,
            kept: None,
            placement: None,
            larger_face_keys,
            stored: None,
            latest_max_edge: None,
        })
    }

    /// How a face tile of `p` can come from its embedded preview ([`crate::face_tiles`]): only an
    /// unedited raw (whose grid thumbnail is that preview too) not known to be offline, upright as
    /// imported, with a preview loader installed. `rect` is the square around the face, `edge` the
    /// tile, `needed` the source's long edge the develop render would ask for.
    fn face_preview_cut(&self, p: &Photo, rect: lcc_geom::Rect, edge: usize, needed: usize) -> Option<crate::face_tiles::PreviewCut> {
        // (a face tile is no view of the photo: an imported one's may come from its camera JPEG too)
        let (path, loader) = self.camera_jpeg_of(p).filter(|_| crate::import::has_import_look(p))?;
        if p.develop.orientation != lcc_geom::Orientation::Normal || self.media.availability.is_offline(&path) || p.width == 0 || p.height == 0 {
            return None;
        }
        let want = needed.max(edge).max(1);
        let min = (want as f64 * crate::face_tiles::SOFT_LIMIT).ceil() as usize;
        let aspect = f64::from(p.width) / f64::from(p.height);
        Some(crate::face_tiles::PreviewCut { path, loader, want, min, rect, aspect, edge })
    }

    /// The [`KeyTerms`] of a view render of `p` (the loupe's, its 1:1 preview): of its own settings, from a source
    /// above the thumbnail level. What [`Self::view_key`] and [`Self::full_view_key`] are made with.
    pub(crate) fn view_terms(&self, p: &Photo) -> KeyTerms {
        self.media.key_terms(p, &p.develop)
    }

    /// Size-independent cache key of a photo's view render (loupe) for its current settings; `terms` are
    /// [`Self::view_terms`].
    pub(crate) fn view_key(p: &Photo, apply_crop: bool, terms: KeyTerms) -> Hash128 {
        Self::view_kept(p, apply_crop, terms, KeptEnd::Persisted).predicted()
    }

    fn view_kept(p: &Photo, apply_crop: bool, terms: KeyTerms, end: KeptEnd) -> KeptKey {
        let settings_hash = if apply_crop { p.develop.hash64() } else { without_crop(&p.develop).hash64() };
        let prefix = kept_prefix(p, "view", settings_hash, apply_crop as u64, crate::camera_profiles::cache_key(), sensor_key(p));
        KeptKey { prefix, terms, level: None, end }
    }

    /// Key of the photo's 1:1 preview (Build 1:1 Previews): kept apart from the standard view
    /// preview so it can be discarded on its own (`library.discardPreviews`).
    pub(crate) fn full_view_key(p: &Photo, terms: KeyTerms) -> Hash128 {
        Self::full_view_kept(p, terms).predicted()
    }

    /// [`Self::full_view_key`] as a [`KeptKey`].
    pub(crate) fn full_view_kept(p: &Photo, terms: KeyTerms) -> KeptKey {
        Self::view_kept(p, true, terms, KeptEnd::FullView)
    }

    /// The keys a 1:1 preview of photo `p` may be under, for a discard: [`Self::full_view_keys`] of each of the starting
    /// terms [`MediaCache::discard_terms`] gives, which do not depend on what the session thinks stands in for the photo
    /// now (a prediction is made for a render, from what the files known to be there say, and asks the file system in a
    /// synchronous run for each photo).
    pub(crate) fn full_view_keys_of(&self, p: &Photo) -> Vec<Hash128> {
        let mut keys: Vec<Hash128> = Vec::new();
        for key in self.media.discard_terms(p).into_iter().flat_map(|terms| Self::full_view_keys(p, terms)) {
            // (the states of the starting terms overlap: a key is looked for once)
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    }

    /// The keys a 1:1 preview of `p` may be under: [`Self::full_view_key`] for each state `terms` may have been in
    /// ([`KeyTerms::stable_states`]), the current one first. What discarding 1:1 previews looks under, so one built
    /// before the photo's denoised picture was made, with the fill on another network, or with no AI model installed is
    /// found too (what the states do not hold is left to the cache's own eviction).
    pub(crate) fn full_view_keys(p: &Photo, terms: KeyTerms) -> Vec<Hash128> {
        terms.stable_states().into_iter().map(|state| Self::full_view_key(p, state)).collect()
    }

    /// The loupe's render job: like [`Self::render_job`], and a full-quality result is kept as the
    /// photo's view preview (memory, and disk with a library) for [`Self::quick_view_job`].
    pub fn loupe_job(&mut self, id: PhotoId, max_w: usize, max_h: usize, apply_crop: bool) -> Option<RenderJob> {
        let mut job = self.render_job(id, max_w, max_h, false, apply_crop)?;
        let p = self.rendered_photo_of(id)?;
        let (terms, learning) = self.media.key_terms_and_learning(&p, &p.develop);
        let view = Self::view_kept(&p, apply_crop, terms, KeptEnd::Persisted);
        job.view_cache = Some(JobCache::new(self.media.rendered.clone(), view).with_learning(learning));
        job.latest = Some((self.media.rendered.clone(), latest_view_key(&p, apply_crop)));
        Some(job)
    }

    /// A render of one window of the loupe's frame, for a view zoomed past what one whole-frame
    /// render can hold: the frame is `full_w × full_h` (the size the loupe would draw it at) and
    /// the result is `window`'s pixels of it, at that scale, from the source level that size needs.
    /// Nothing is cached here (a window is only worth keeping while it is on screen). `None`: no
    /// such photo, or the window reads (spots, Auto Mask strokes) more than one render can hold.
    pub fn region_job(
        &mut self,
        id: PhotoId,
        full_w: usize,
        full_h: usize,
        window: lcc_pipeline::PixelWindow,
        apply_crop: bool,
    ) -> Option<RenderJob> {
        self.region_job_of(id, full_w, full_h, window, apply_crop, false)
    }

    /// [`Self::region_job`] of the photo without its edits (its crop kept): the Before side.
    pub fn region_job_before(
        &mut self,
        id: PhotoId,
        full_w: usize,
        full_h: usize,
        window: lcc_pipeline::PixelWindow,
        apply_crop: bool,
    ) -> Option<RenderJob> {
        self.region_job_of(id, full_w, full_h, window, apply_crop, true)
    }

    fn region_job_of(
        &mut self,
        id: PhotoId,
        full_w: usize,
        full_h: usize,
        window: lcc_pipeline::PixelWindow,
        apply_crop: bool,
        before: bool,
    ) -> Option<RenderJob> {
        let mut job = self.render_job(id, full_w, full_h, before, apply_crop)?;
        // The window a render reads is the one the pipeline's `render_window` says (what its spots, Auto Mask strokes, patches and
        // stages that read a ring of pixels hold): when that cannot be held in one render, the caller keeps the whole-frame
        // render (a window alone would come out wrong). The window is asked as the render clamps it, so two windows that
        // clamp to one render are one job.
        let window = window.clamped(full_w, full_h);
        let p = self.catalog.photo(id)?;
        let (src_w, src_h) = (p.width.max(1) as usize, p.height.max(1) as usize);
        let frame = lcc_pipeline::geometry::Frame::with_lens(src_w, src_h, &job.settings, apply_crop, render_lens(p));
        let ppl = frame.px_per_long(full_w);
        let native_long = job.info.native_long.unwrap_or(0).max(src_w.max(src_h)).max(1);
        let reads = lcc_pipeline::WindowReads {
            s: &job.settings,
            info: &job.info,
            frame: &frame,
            full: (full_w, full_h),
            px_per_long: ppl,
            detail_scale: lcc_pipeline::local::detail_scale(ppl, native_long),
            overlay: job.request.overlay,
        };
        lcc_pipeline::render_window(&reads, window)?;
        job.request.window = Some(window);
        job.key = Hasher128::new()
            .u64(job.key)
            .str("window")
            .u64(window.x as u64)
            .u64(window.y as u64)
            .u64(window.w as u64)
            .u64(window.h as u64)
            .finish()
            .0 as u64;
        Some(job)
    }

    /// The camera JPEG a view of `p` (grid cell, filmstrip cell, loupe, 1:1) may show before the app's render of it:
    /// none, for every photo, browsed in the Import tab or imported. A photo is shown the way Lightroom Classic shows
    /// it: only the app's own renders, a small one first (a C-RAW CR3's thumbnail decodes only its coarsest wavelet
    /// levels), then sharper ones of the same look. The camera's JPEG differs from them in colour, tone and framing
    /// (in-camera lens correction: about 4.5 % tighter on an RF 24-105 mm at 77 mm), so swapping it for the render
    /// made the picture jump under the user while culling, imported or not. Face tiles, the face scan and the eye
    /// finder still read it ([`Self::camera_jpeg_of`], [`Self::scan_preview_of`]): no view swaps them.
    fn embedded_stand_in_of(&self, _p: &Photo) -> Option<(String, PreviewLoader)> {
        None
    }

    /// The embedded preview of any raw (path, loader), when the app installed a loader, imported or not.
    fn camera_jpeg_of(&self, p: &Photo) -> Option<(String, PreviewLoader)> {
        match (&p.source, &self.media.preview_loader) {
            (Source::File { path }, Some(l)) if p.kind == MediaKind::Raw => Some((path.clone(), l.clone())),
            _ => None,
        }
    }

    /// Whether `p`'s thumbnail can be the camera's own JPEG, so a frontend can skip the sensor decode behind it.
    /// No photo's can: a view never shows the camera JPEG ([`Self::embedded_stand_in_of`]), so every raw's thumbnail
    /// is rendered from the raw.
    ///
    /// What that costs depends on the format. A C-RAW CR3 decodes only its coarsest wavelet levels
    /// ([`lcc_raw::reduces_for`]). Every other raw (RAF, ARW, NEF, ORF, CR2, uncompressed CR3, ...) is read and
    /// decoded whole for its thumbnail, so on a slow volume a folder of them fills the grid at the volume's speed.
    pub fn embedded_thumb_is_final(&self, p: &Photo) -> bool {
        self.embedded_stand_in_of(p).is_some() && crate::import::has_import_look(p)
    }

    /// The camera's embedded preview of a raw file, for the face scan. Faces are read from the unedited picture, so the
    /// photo's edits do not matter, and the camera's own JPEG (oriented, display-ready) costs a fraction of decoding the
    /// raw. `None` for anything else, and where the host installed no loader.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn scan_preview_of(&self, p: &Photo) -> Option<(String, PreviewLoader)> {
        match (&p.source, &self.media.preview_loader) {
            (Source::File { path }, Some(l)) if p.kind == MediaKind::Raw => Some((path.clone(), l.clone())),
            _ => None,
        }
    }

    /// The photo's 1:1 preview (Library → Previews → Build 1:1 Previews) for its current look, if
    /// it is held in memory: what a zoomed loupe shows at once while its tiles render. With
    /// `load`, one held only on disk is read into memory on a background thread for next time.
    pub fn full_preview_in_memory(&self, id: PhotoId, load: bool) -> Option<Arc<lcc_raster::Rgba8>> {
        let p = self.rendered_photo_of(id)?;
        let key = Self::full_view_key(&p, self.view_terms(&p));
        if let Some(img) = self.media.rendered.get_in_memory(key) {
            return Some(img);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if load && self.media.rendered.contains(key) {
            let cache = self.media.rendered.clone();
            if std::thread::Builder::new().name("full-preview-load".into()).spawn(move || drop(cache.get(key))).is_err() {
                log::warn!("could not start a preview loader thread");
            }
        }
        #[cfg(target_arch = "wasm32")]
        let _ = load;
        None
    }

    /// Something to show in the loupe right away for `id` (see [`QuickJob`]): its cached view
    /// render, else its latest render with earlier settings when it may stand in (a close look, cut
    /// to the current crop), else for an edited raw a fast draft of its edit from the camera JPEG,
    /// else the camera JPEG of a raw as shot, else a cached or fresh thumbnail. An edited photo never
    /// gets the camera's JPEG: it is unedited and uncropped ("land on a photo I just edited and you
    /// see the camera JPEG").
    pub fn quick_view_job(&mut self, id: PhotoId, max_edge: usize, apply_crop: bool) -> Option<QuickJob> {
        let p = self.rendered_photo_of(id)?;
        let small = self.thumb_job(id, THUMB_SOURCE_EDGE)?;
        // (the thumbnail job itself starts with the cached thumbnail, after the sharper embedded preview)
        let terms = self.view_terms(&p);
        let mut cached = vec![(self.media.rendered.clone(), Self::view_key(&p, apply_crop, terms))];
        // a 1:1 preview (Build 1:1 Previews) stands in when there is no standard one
        if apply_crop {
            cached.push((self.media.rendered.clone(), Self::full_view_key(&p, terms)));
        }
        let mut h = Hasher128::new();
        h.str(&pixels_key(&p)).str("quick").u64(p.id.0).u64(p.develop.hash64()).u64(apply_crop as u64);
        let key = with_term(h, terms.fold()).0 as u64;
        let as_shot = crate::import::looks_as_shot(&p);
        let want = self.placement_with(&p, &p.develop, apply_crop);
        // its last view, else its last grid thumbnail (an edited photo's: its edit, if older); browsed or imported,
        // a photo shows only renders
        let latest = vec![(self.media.rendered.clone(), latest_view_key(&p, apply_crop)), (self.media.rendered.clone(), latest_thumb_key(&p))];
        let camera_jpeg = self.embedded_stand_in_of(&p);
        // an edited raw never rendered: a fast draft with its settings from the camera JPEG
        let draft = match (&camera_jpeg, as_shot) {
            (Some((path, l)), false) => {
                let e = max_edge.clamp(1, DRAFT_EDGE);
                self.render_job(id, e, e, false, apply_crop).map(|j| (path.clone(), l.clone(), e, Box::new(j)))
            }
            _ => None,
        };
        let embedded = camera_jpeg.filter(|_| as_shot).map(|(path, l)| (path, l, max_edge.clamp(1, SourceLevel::Preview.max_edge())));
        let embedded_cache = embedded
            .as_ref()
            .map(|(_, _, edge)| (self.media.rendered.clone(), Hasher128::new().str(&pixels_key(&p)).str("embedded").u64(*edge as u64).finish()));
        // an imported raw's quick picture is its own render, sharper than its thumbnail (which the loupe shows from
        // the filmstrip meanwhile): the same look, only the detail changes when the sharp render replaces it
        let small = match self.better_job(id, apply_crop) {
            Some(better) => Some(Box::new(better)),
            None => apply_crop.then(|| Box::new(small)),
        };
        Some(QuickJob {
            request_id: 0,
            photo: id,
            key,
            cached,
            embedded,
            embedded_cache,
            embedded_on_disk: false,
            small,
            latest,
            fit: None,
            draft,
            want: Some(want),
            kept: None,
            kept_stands_in: false,
        })
    }

    /// The camera's embedded JPEG of a raw as shot at up to `max_edge` pixels (its full size for a
    /// camera that stores one), for the loupe zoomed to 100 % while the app renders the window on
    /// screen: a focus check needs the pixels at once, and a 45 MP render of the window takes
    /// seconds. Not kept in any cache (a full-size picture is 180 MB). `None` for other photos.
    pub fn embedded_full_job(&mut self, id: PhotoId, max_edge: usize) -> Option<QuickJob> {
        let p = self.catalog.photo(id)?.clone();
        if !crate::import::looks_as_shot(&p) {
            return None;
        }
        let (path, l) = self.embedded_stand_in_of(&p)?;
        let key = Hasher128::new().str(&pixels_key(&p)).str("embedded-full").u64(max_edge as u64).finish().0 as u64;
        Some(QuickJob {
            request_id: 0,
            photo: id,
            key,
            cached: Vec::new(),
            embedded: Some((path, l, max_edge.max(1))),
            embedded_cache: None,
            embedded_on_disk: false,
            small: None,
            latest: Vec::new(),
            fit: None,
            draft: None,
            want: None,
            kept: None,
            kept_stands_in: false,
        })
    }

    /// A first grid thumbnail for a raw: the cached render for `job` (the real
    /// thumbnail job, from [`Self::thumb_job`]) if there is one — then the result carries
    /// [`QuickSource::Cached`] and `job.key` and is final — else its embedded preview, else `job`
    /// itself: the grid queues no render behind an unedited raw's quick thumbnail
    /// ([`Self::embedded_thumb_is_final`]), so a preview that can't be read must not leave the
    /// cell empty (issue #1448). For an edited raw the camera JPEG is only a stand-in: the grid
    /// renders the real thumbnail behind it ([`Self::embedded_thumb_is_final`]). `None` for other
    /// photos (render them directly).
    ///
    /// An edited photo (not as shot, [`crate::import::looks_as_shot`]) never gets its camera JPEG
    /// (unedited, uncropped): its stand-in is its own thumbnail for these settings, else its latest
    /// thumbnail or view with earlier settings when it may stand in, shrunk to the cell
    /// ([`QuickSource::Last`]), else a fast draft of its edit from the camera JPEG
    /// ([`QuickSource::Draft`]), else the thumbnail render itself ([`QuickSource::Small`]: never an error where none
    /// of those reads). `None` when it has none of them: its render is the first picture.
    ///
    /// A photo whose thumbnail for this version and size is not cached shows its kept thumbnail of the same settings
    /// first ([`KeptThumb::stand_in`]): after an update of the app, or at another cell size.
    pub fn quick_thumb_job(&mut self, job: &RenderJob) -> Option<QuickJob> {
        let p = self.catalog.photo(job.photo)?.clone();
        let edge = job.request.max_w.max(job.request.max_h);
        if !crate::import::looks_as_shot(&p) {
            let c = self.media.rendered.clone();
            let latest = vec![(c.clone(), latest_thumb_key(&p)), (c.clone(), latest_view_key(&p, true))];
            let exact = job.cache.as_ref().map(JobCache::asking);
            // not rendered with these settings yet: a fast draft with them from the camera JPEG (a
            // raw), after a latest picture that may stand in (one with another look may not); with
            // neither, its render is its first picture
            let draft = if exact.iter().any(|(c, k)| c.has(*k)) {
                None
            } else {
                let jpeg = self.embedded_stand_in_of(&p);
                let kept_ready = job.kept.as_ref().is_some_and(KeptThumb::has_picture);
                if jpeg.is_none() && !kept_ready && !latest.iter().any(|(c, k)| c.has(*k)) {
                    return None;
                }
                jpeg.map(|(path, l)| {
                    let mut j = job.clone();
                    j.cache = None;
                    j.latest = None;
                    j.kept = None;
                    (path, l, edge, Box::new(j))
                })
            };
            return Some(QuickJob {
                request_id: 0,
                photo: job.photo,
                key: job.key,
                cached: exact.into_iter().collect(),
                embedded: None,
                embedded_cache: None,
                embedded_on_disk: false,
                // last resort: the thumbnail itself, so a latest picture that may not stand in (its look too far
                // from this one, the browse-time picture of a raw imported with a preset) or a draft that fails
                // never leaves the cell with an error mark (#1975)
                small: Some(Box::new(job.clone())),
                latest,
                fit: Some((edge, edge)),
                draft,
                want: job.placement,
                kept: job.kept.clone(),
                kept_stands_in: true,
            });
        }
        let Some((path, l)) = self.embedded_stand_in_of(&p) else {
            // no camera JPEG stands in ([`Self::embedded_stand_in_of`]): the photo's kept thumbnail of these settings does,
            // from an earlier version of the app or another size; with none, its render is its first picture
            // (its thumbnail for these settings and this size is cached: the render job shows it at once, as before)
            if job.cache.as_ref().is_some_and(|c| c.cache().has(c.asked())) {
                return None;
            }
            let kept = job.kept.clone().filter(KeptThumb::has_picture)?;
            return Some(QuickJob {
                request_id: 0,
                photo: job.photo,
                key: job.key,
                cached: job.cache.as_ref().map(JobCache::asking).into_iter().collect(),
                embedded: None,
                embedded_cache: None,
                embedded_on_disk: false,
                small: None,
                latest: Vec::new(),
                fit: Some((edge, edge)),
                draft: None,
                want: job.placement,
                kept: Some(kept),
                kept_stands_in: true,
            });
        };
        Some(QuickJob {
            request_id: 0,
            photo: job.photo,
            key: job.key,
            cached: job.cache.as_ref().map(JobCache::asking).into_iter().collect(),
            embedded: Some((path, l, edge)),
            // the camera JPEG is this thumbnail (an unedited raw): kept with the rendered ones, under
            // a key of its own, so the folder's next visit reads it from the thumbnail cache
            embedded_cache: job.cache.as_ref().map(|c| (c.cache().clone(), embedded_thumb_key(c.asked()))),
            embedded_on_disk: true,
            small: Some(Box::new(job.clone())),
            latest: Vec::new(),
            fit: None,
            draft: None,
            want: None,
            kept: job.kept.clone(),
            kept_stands_in: false,
        })
    }

    /// Accept a finished job's loaded source into the cache. What the decode learnt about the file that the catalog
    /// has wrong is corrected too ([`Self::learn_from_decode`]), and, only here, a sideways recorded size
    /// ([`Self::learn_upright_size`]): the pixel-statistics decodes ([`Self::source_now`], [`Self::sources_now`]) do not
    /// turn a record upright.
    pub fn accept(&mut self, r: &RenderResult) {
        if let Some(src) = &r.loaded
            // (a reduced decode above the thumbnail level is a stand-in's: the photo's renders at that level need the
            // whole image)
            && (!src.reduced || r.level == SourceLevel::Thumb)
            && r.source_key.is_none_or(|key| self.catalog.photo(r.photo).is_some_and(|p| photo_source_key(p) == key))
            // (not a stand-in's decode that a file from another device has outdated since the job was built: the arrival
            // dropped what was held of the photo, and this one, made while it came, would put it back)
            && src.built_on_arrival.is_none_or(|built| !src.from_proxy() || built == self.media.arrival(r.photo))
            // (not a source decoded with settings the photo no longer has: one decoded for them replaces it)
            && self.rendered_photo_of(r.photo).is_none_or(|p| src.serves(&LoadOptions::for_photo(&p)))
        {
            if let Some(info) = &src.info {
                self.learn_from_decode(r.photo, info, src.from_proxy());
            }
            if !src.from_proxy() {
                self.learn_upright_size(r.photo, src.image.width, src.image.height);
            }
            self.media.insert_source(r.photo, r.level, src.clone());
        }
    }

    /// [`Self::accept`] for a render replaced before it finished ([`SUPERSEDED`]): its source was built before it ran,
    /// so it is taken only while it is still what the photo's renders load. A plain source of a photo whose denoised
    /// picture became ready meanwhile is not (the readiness cleared the photo's sources; keeping this one would show
    /// the photo without its noise reduction). Nor is one whose denoised picture came from another product than the
    /// photo's current one (a denoise redone meanwhile), nor one with a denoised picture once the photo has none
    /// (review of upstream PR #3569).
    pub fn accept_replaced(&mut self, r: &RenderResult) {
        let current = self.media.denoise.get(r.photo).map(|(spec, _)| spec.key.as_str());
        let stale = r.loaded.as_ref().is_some_and(|src| {
            !src.from_proxy()
                && match (&src.denoised, current) {
                    (None, None) => false,
                    (None, Some(_)) | (Some(_), None) => true,
                    (Some(t), Some(key)) => t.key.as_deref() != Some(key),
                }
        });
        if stale {
            return;
        }
        self.accept(r);
    }

    /// What a decode of photo `id`'s file (`info`; `from_proxy`: from its smart preview, not the original) teaches the
    /// catalog about the file: its as-shot white, its own lens correction and its sensor noise. The one place every
    /// decode that learns (a render's [`Self::accept`], [`Self::source_now`], [`Self::sources_now`]) goes through, so
    /// they cannot drift apart.
    fn learn_from_decode(&mut self, id: PhotoId, info: &SourceInfo, from_proxy: bool) {
        self.learn_as_shot_wb(id, info);
        self.learn_file_lens(id, info, from_proxy);
        self.learn_sensor_noise(id, info);
    }

    /// Record the sensor noise a decode of `id`'s file measured ([`SourceInfo::sensor_noise`]) with the photo and every
    /// virtual copy of it (they share the file), so the file is measured once: later decodes take it from the catalog
    /// ([`LoadOptions::known_noise`]). Bookkeeping, not an undo step; nothing is written when the catalog already holds
    /// this build's measurement.
    fn learn_sensor_noise(&mut self, id: PhotoId, info: &SourceInfo) {
        let Some(n) = info.sensor_noise.as_deref() else { return };
        let Some(p) = self.catalog.photo(id) else { return };
        let record = lcc_catalog::SensorNoiseRecord { a: n.a, b: n.b, version: lcc_pipeline::sensor_noise::MEASUREMENT_VERSION };
        if !record.is_valid() || p.sensor_noise == Some(record) {
            return;
        }
        let root = p.copy_of.unwrap_or(p.id);
        // (the original and its copies, read from the catalog's lookup: a scan of every photo for each raw first seen made
        // the first browse of a library of N raws N times N)
        let mut family = self.catalog.copies_of(root);
        family.push(root);
        family.sort_unstable();
        family.dedup();
        let ids: Vec<PhotoId> = family.into_iter().filter(|q| self.catalog.photo(*q).is_some_and(|q| q.sensor_noise != Some(record))).collect();
        for photo in ids {
            if let Err(e) = self.apply_system(Op::SetSensorNoise { id: photo, noise: Some(record) }) {
                log::warn!("photo {}: sensor noise not recorded: {e}", photo.0);
            }
        }
    }

    /// Record the as-shot white balance a decode of photo `id`'s file read (`info`) when the catalog has another:
    /// a raw imported before its camera's matrices gave it a Kelvin scale keeps 6500 / 0 (the relative scale's
    /// reference) until its file is next decoded (issue #730). Bookkeeping, not an undo step; the look does not
    /// change (the pipeline reads the stored settings against the real as-shot white either way), only what As Shot
    /// says and what a smart preview renders with. Only for raws edited in Kelvin.
    fn learn_as_shot_wb(&mut self, id: PhotoId, info: &SourceInfo) {
        let Some(p) = self.catalog.photo(id) else { return };
        if !info.raw || info.relative_wb || !p.develops_raw() || p.relative_wb() {
            return;
        }
        // a browsed raw's profile is applied at render time and never stored, so neither is the white read through
        // its matrices: recorded, the photo stopped counting as as shot and the loupe refused the pictures it had
        // already made (renders use the decode's own white either way)
        if self.browse_profile(p).is_some() {
            return;
        }
        let read = (info.as_shot_temp, info.as_shot_tint);
        if !(read.0.is_finite() && read.1.is_finite()) || p.as_shot_wb == Some(read) {
            return;
        }
        if let Err(e) = self.apply_system(Op::SetAsShotWb { id, wb: Some(read) }) {
            log::warn!("photo {}: as-shot white balance not recorded: {e}", id.0);
        }
    }

    /// Turn a photo's recorded size upright when a decode of its file (`w` × `h`, before the photo's own rotation) shows
    /// it the other way round: a record a Lightroom catalog gave the stored (sensor) size, or the size turned by
    /// Lightroom's whole orientation rather than the file's (issue #1357). The Crop tool lays the photo out from the
    /// recorded size, so such a photo showed stretched to the wrong shape there. Only a clear swap counts: the decode's
    /// shape is the record's turned (within 3 %), not the record's own. Bookkeeping, not an undo step. Never for a
    /// clip: a poster that could not be decoded is [`video_placeholder`], a 16:9 tile that says nothing about the
    /// clip's shape, and a portrait clip's recorded size would be turned to landscape by it.
    fn learn_upright_size(&mut self, id: PhotoId, w: usize, h: usize) {
        let Some(p) = self.catalog.photo(id) else { return };
        if p.kind == MediaKind::Video || !upright_size_swapped(p.width, p.height, w, h) {
            return;
        }
        let op = Op::SetContent {
            id,
            width: p.height,
            height: p.width,
            file_size: p.file_size,
            content_hash: p.content_hash.clone(),
            preview_only: p.preview_only.clone(),
            preview_checked: p.preview_checked.clone(),
        };
        if let Err(e) = self.apply_system(op) {
            log::warn!("photo {}: upright size not recorded: {e}", id.0);
        }
    }

    /// Record the file's own lens correction a decode of photo `id` read (`info`) when the catalog holds another: a raw
    /// imported before its camera's in-file correction was read renders with the decode's lens, while the Optics panel
    /// and the crop read the catalog's copy and said there was no profile until Reload. Bookkeeping, not an undo step.
    /// A decode without a file correction (none, or a database profile matched by name) changes nothing, except for a
    /// catalog import's unread original, whose stand-in the decode of the raw itself (not of a smart preview) replaces
    /// ([`crate::cmd::convert::stand_in_was_wrong`]). A lens the user picked keeps the copy their pick resolved to
    /// ([`crate::lens_profiles::resolve_picked`]).
    fn learn_file_lens(&mut self, id: PhotoId, info: &SourceInfo, from_proxy: bool) {
        let Some(p) = self.catalog.photo(id) else { return };
        if info.raw && !from_proxy && crate::cmd::convert::stand_in_was_wrong(p, info.lens.as_ref(), info.lens_from_file) {
            let ops = crate::cmd::convert::drop_stand_in_ops(id, p, info.lens);
            if let Err(e) = self.apply_system(Op::Batch { ops }) {
                log::warn!("photo {}: lens correction not recorded: {e}", id.0);
            }
            return;
        }
        let Some(mut lens) = info.lens.filter(|_| info.lens_from_file) else { return };
        lens = crate::cmd::convert::with_record_default(lens, p);
        if p.embedded_lens.as_deref() == Some(&lens) || p.develop.optics.lens.is_some() {
            return;
        }
        if let Err(e) = self.apply_system(Op::SetEmbeddedLens { id, lens: Some(Box::new(lens)) }) {
            log::warn!("photo {}: lens correction not recorded: {e}", id.0);
        }
    }

    /// Synchronous render (CLI, MCP, tests).
    pub fn render_now(&mut self, id: PhotoId, max_w: usize, max_h: usize) -> Result<Rendered, String> {
        lcc_pipeline::check_output_size(max_w, max_h)?;
        let mut job = self.render_job(id, max_w, max_h, false, true).ok_or("no such photo")?;
        self.full_resolution_source(id, &mut job)?;
        let r = job.run();
        self.accept(&r);
        r.rendered
    }

    /// [`Self::render_now`] of `id` developed with `settings` in place of its own, from a decode of its own (a
    /// picture in memory was decoded for the photo's own settings); nothing is cached or committed.
    pub(crate) fn render_now_with(&mut self, id: PhotoId, max_w: usize, max_h: usize, settings: &DevelopSettings) -> Result<Rendered, String> {
        lcc_pipeline::check_output_size(max_w, max_h)?;
        let mut photo = (*self.rendered_photo_of(id).ok_or("no such photo")?).clone();
        photo.develop = Arc::new(settings.clone());
        let mut job = self.preview_job(id, max_w, max_h, true, settings).ok_or("no such photo")?;
        job.source = self.media.source_ref_uncached(&photo, job.level);
        job.run().rendered
    }

    /// Synchronous render for export: like [`Self::render_now`], into colour space `space` with
    /// sample format `depth`.
    pub fn render_export(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lcc_pipeline::OutputSpace,
        depth: lcc_pipeline::OutputDepth,
    ) -> Result<Rendered, String> {
        let r = self.export_job(id, max_w, max_h, space, depth)?.run();
        self.accept(&r);
        r.rendered
    }

    /// The job [`Self::render_export`] runs, to run elsewhere (e.g. a background export thread).
    pub fn export_job(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lcc_pipeline::OutputSpace,
        depth: lcc_pipeline::OutputDepth,
    ) -> Result<RenderJob, String> {
        self.export_job_with_alpha(id, max_w, max_h, space, depth, false)
    }

    /// [`Self::export_job`]; with `alpha`, for a file that keeps transparency (PNG, TIFF, WebP): the
    /// render is of the source's colour without the white its transparent areas are flattened onto,
    /// with [`Rendered::alpha`] (issue #2976). A source without transparency renders as without.
    pub fn export_job_with_alpha(
        &mut self,
        id: PhotoId,
        max_w: usize,
        max_h: usize,
        space: lcc_pipeline::OutputSpace,
        depth: lcc_pipeline::OutputDepth,
        alpha: bool,
    ) -> Result<RenderJob, String> {
        lcc_pipeline::check_output_size(max_w, max_h)?;
        let mut job = self.render_job(id, max_w, max_h, false, true).ok_or("no such photo")?;
        self.full_resolution_source(id, &mut job)?;
        self.bin_for_export(id, &mut job);
        self.read_small_export_afresh(id, &mut job);
        // An export is made from the denoised picture its Denoise amount asks for, made when the job runs if the
        // background queue has not got to it. (A source kept in memory may lack the picture, so the job reads the file.)
        if let Some(wanted) = self.denoise_for_export(id, &job.settings)? {
            let p = self.rendered_photo_of(id).ok_or("no such photo")?;
            job.source = self.media.source_ref_uncached(&p, job.level);
            if let SourceRef::File { denoise, .. } = &mut job.source {
                *denoise = Some(wanted);
            }
        }
        job.request.space = space;
        job.request.depth = depth;
        job.request.alpha = alpha;
        // an export shrinks with a sharp filter: a preview's soft one leaves a small export blurred (#2970)
        job.request.downscale = lcc_pipeline::Downscale::Sharp;
        job.key ^=
            (space as u64 + 1).wrapping_mul(0xa076_1d64_78bd_642f) ^ (depth as u64 + 1).wrapping_mul(0xe703_7ed1_a0b4_28db) ^ 0x9e37_79b9_7f4a_7c15;
        if alpha {
            job.key ^= 0x8ebc_6af0_9c88_c6e3;
        }
        Ok(job)
    }

    /// Point a full-size job (an export, a render for the CLI) at the original read whole, when what the window uses is
    /// less: a thumbnail's source developed from a smaller copy of the raw image that the file keeps (Lightroom's merged
    /// DNGs), or an original too big for the memory budget decoded smaller for the window
    /// ([`crate::memory::interactive_edge_cap`]).
    fn full_resolution_source(&mut self, id: PhotoId, job: &mut RenderJob) -> Result<(), String> {
        let reduced = match &job.source {
            SourceRef::Loaded(s) => s.reduced,
            SourceRef::Fit { from, .. } => from.reduced,
            _ => false,
        };
        // (only a capped original's window source is smaller than the export needs: a raw's decode a few pixels short
        // of the catalog's size is not, and is kept)
        if reduced || (job.level == SourceLevel::Full && self.full_source_capped(id)) {
            let p = self.rendered_photo_of(id).ok_or("no such photo")?;
            job.source = self.media.source_ref_uncached(&p, job.level);
        }
        Ok(())
    }

    /// An export of a raw decodes it at the size the output needs (#1377): binned by the smallest
    /// block that leaves [`EXPORT_BIN_MARGIN`] times the source pixels the output needs, kept at that size for one
    /// Lanczos step to the output ([`LoadOptions::keep_binned`]). Instead of the preview level's block and box fit for
    /// an output up to 2560 px (sharper: on a zone plate SSIM against a full demosaic goes from 0.64–0.80 to 0.99, at
    /// the same export time), and of a demosaic of the whole sensor above (a 3000 px export from 45 MP takes about
    /// half the time and memory): measured with the `bin_sharpness` example (SSIM ≥ 0.998 against a full demosaic on
    /// the demo scenes up to 3840 px from 45 MP) and `export45_bench`. Fitting the binned picture to the margin in the
    /// loader instead (one more Lanczos step) measured no faster. A source already decoded (the loupe's) is left aside
    /// and the file read again, so the export doesn't depend on whether the photo was looked at; an original known to be
    /// missing is exported from what is in memory, as is one whose read fails (the picture goes along). An output that
    /// needs more than half the sensor uses the source as it is; a raw with no such block (too small, or a layout that
    /// can't be binned) is demosaiced as before.
    fn bin_for_export(&mut self, id: PhotoId, job: &mut RenderJob) {
        let Some(p) = self.rendered_photo_of(id) else { return };
        if !p.develops_raw() {
            return;
        }
        let out = job.request.max_w.max(job.request.max_h);
        let needed = source_edge_needed(&p, &job.settings, true, out).max(1);
        let edge = (needed as f64 * EXPORT_BIN_MARGIN).ceil().min(usize::MAX as f64 / 2.0) as usize;
        // (only when half the sensor is enough: a block of 2 is the smallest; else nothing changes)
        let long = p.width.max(p.height) as usize;
        if long / 2 < edge {
            return;
        }
        // The window's decode of the photo (box-fitted for the screen, or a whole demosaic after a zoom) is a different
        // picture from the binned one.
        self.read_export_source_afresh(&p, job);
        if let SourceRef::File { max_edge, options, reduced: None, .. } = &mut job.source {
            *max_edge = edge;
            options.keep_binned = true;
        }
    }

    /// A thumbnail-level source can be one decoded at that size or one fitted from the loupe's preview, and they are
    /// not the same pixels: a small export of a still reads its own, so it doesn't depend on what was looked at. (Above
    /// that level, a decode of the original held in memory is the one a fresh read would make.)
    fn read_small_export_afresh(&mut self, id: PhotoId, job: &mut RenderJob) {
        if job.level != SourceLevel::Thumb {
            return;
        }
        let Some(p) = self.rendered_photo_of(id) else { return };
        if p.kind != MediaKind::Video {
            self.read_export_source_afresh(&p, job);
        }
    }

    /// Replace a source taken from memory with one that reads the photo again. An original known to be missing keeps
    /// what is in memory: there is no file to read. That answer can be old, so the picture in memory goes along and is
    /// used if the read fails.
    fn read_export_source_afresh(&mut self, p: &Photo, job: &mut RenderJob) {
        if !matches!(job.source, SourceRef::Loaded(_) | SourceRef::Fit { .. })
            || matches!(&p.source, Source::File { path } if self.media.availability.is_offline(path))
        {
            return;
        }
        let kept = std::mem::replace(&mut job.source, self.media.source_ref_uncached(p, job.level));
        if let SourceRef::File { in_memory, fallback, .. } = &mut job.source {
            *in_memory = Some(Box::new(kept));
            // (it comes before the smart preview, which may be smaller)
            *fallback = None;
        }
    }

    /// Pixels along `id`'s original long edge that a render `out_long` pixels long of the photo as edited (its crop
    /// applied) needs: what a decode for it may be fitted to.
    pub(crate) fn source_edge_for(&self, id: PhotoId, out_long: usize) -> Option<usize> {
        let p = self.rendered_photo_of(id)?;
        Some(source_edge_needed(&p, &p.develop, true, out_long).max(1))
    }

    /// Make room for editing under a small memory budget ([`crate::memory::constrained`]; elsewhere nothing): the
    /// background preview build is stopped (it is owed, and taken up again once browsing resumes), every decoded source
    /// but the photo being edited is dropped, the GPU's recycled buffers are freed, and the allocator hands freed pages
    /// back to the system. `true` when it did.
    pub fn make_room_for_editing(&mut self) -> bool {
        if !crate::memory::constrained() {
            return false;
        }
        if let Some(b) = self.preview_build.as_ref().filter(|b| b.running() && b.background) {
            b.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let active = self.active();
        self.media.keep_sources_of(active);
        crate::gpu::trim_pool(0);
        crate::memory::release();
        true
    }

    /// The system wants memory back (Android's `onTrimMemory`): decoded sources go, the GPU's recycled
    /// buffers are freed and the allocator hands freed pages back, all of it made again when it is
    /// asked for. `hidden`: the app went to the background, where its biggest cached process is the
    /// first the low-memory killer takes: every decoded source goes (the photo on screen is decoded
    /// again when the app comes back) and the background preview build, which is owed, stops. While
    /// the app is in front only the photos that are not the active one go.
    pub fn trim_memory(&mut self, hidden: bool) {
        if hidden && let Some(b) = self.preview_build.as_ref().filter(|b| b.running() && b.background) {
            b.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let keep = if hidden { None } else { self.active() };
        self.media.keep_sources_of(keep);
        crate::memory::trim_now();
    }

    /// Whether the original of `id` is too big to decode whole within the memory budget, so the window decodes it
    /// smaller ([`crate::memory::interactive_edge_cap`]): the loupe does not decode such a one ahead of a zoom.
    pub fn full_source_capped(&self, id: PhotoId) -> bool {
        self.catalog.photo(id).is_some_and(|p| crate::memory::interactive_edge_cap(p.width, p.height).is_some())
    }

    /// Prefer decoder facts to header-only metadata for pixel-statistics commands.
    pub fn source_info(&self, id: PhotoId) -> SourceInfo {
        let header = self.catalog.photo(id).map(|p| source_info(p)).unwrap_or_default();
        self.media.source_facts(id, header)
    }

    /// The source proxy for pixel-statistics commands (auto tone/WB), loading synchronously.
    pub fn source_now(&mut self, id: PhotoId, level: SourceLevel) -> Result<Arc<Rgb32f>, String> {
        let p = self.rendered_photo_of(id).ok_or("no such photo")?;
        // (decoded for this photo's file content, which the reference carries: a photo reloaded after its file changed
        // never takes a still-held decode of the old file)
        let r = self.media.source_ref(&p, level).load_source()?;
        let image = r.image.clone();
        if let Some(info) = &r.info {
            self.learn_from_decode(id, info, r.from_proxy());
        }
        self.media.insert_source(id, level, r);
        Ok(image)
    }

    /// [`Self::source_now`] for several photos at once, each with the facts its decoder gave
    /// ([`Self::source_info`], read before another photo can push it out of the cache): the
    /// ones not in memory are decoded in parallel, so a selection costs about one decode per core,
    /// not one after another. In the order of `ids`. Callers pass a few at a time (all of them are
    /// held decoded until this returns).
    pub(crate) fn sources_now(&mut self, ids: &[PhotoId], level: SourceLevel) -> Vec<(PhotoId, Result<(Arc<Rgb32f>, SourceInfo), String>)> {
        use rayon::prelude::*;
        // (each reference carries its photo's file content, as [`Self::source_now`]'s does)
        let refs: Vec<(PhotoId, Option<SourceRef>)> =
            ids.iter().map(|&id| (id, self.rendered_photo_of(id).map(|p| self.media.source_ref(&p, level)))).collect();
        let loaded: Vec<(PhotoId, Result<DecodedSource, String>)> =
            refs.into_par_iter().map(|(id, r)| (id, r.ok_or_else(|| "no such photo".to_string()).and_then(|r| r.load_source()))).collect();
        loaded
            .into_iter()
            .map(|(id, r)| {
                let r = r.map(|r| {
                    let image = r.image.clone();
                    if let Some(info) = &r.info {
                        self.learn_from_decode(id, info, r.from_proxy());
                    }
                    // read before the insert: the cache's budget may evict this very entry, and
                    // the header facts alone lack the decoder's camera colour
                    let facts = match r.info {
                        Some(_) => r.info_or(self.catalog.photo(id).map(|p| source_info(p)).unwrap_or_default()),
                        None => self.source_info(id),
                    };
                    self.media.insert_source(id, level, r);
                    (image, facts)
                });
                (id, r)
            })
            .collect()
    }
}

/// What an import learns from a file header (set by the app from `lcc-codecs`/`-raw`).
#[derive(Clone, Debug, Default)]
pub struct ProbeInfo {
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub kind: MediaKind,
    pub file_size: u64,
    pub captured: Option<String>,
    /// The file's modification time (RFC 3339 in this computer's time zone, the clock time photos
    /// are sorted by): the capture date of a file whose metadata has none, as Lightroom does
    /// (exports saved without metadata would otherwise all land under "Unknown Date").
    pub file_modified: Option<String>,
    /// [`ProbeInfo::captured`] is [`ProbeInfo::file_modified`] standing in for a capture time that
    /// neither the file nor its sidecar has (set by the import, which dates such files so).
    pub captured_is_file_date: bool,
    pub meta: lcc_catalog::Meta,
    pub rating: u8,
    pub flag: lcc_catalog::Flag,
    pub label: Option<lcc_catalog::ColorLabel>,
    pub label_text: Option<String>,
    pub as_shot_wb: Option<(f64, f64)>,
    /// Hash of the file's bytes (hex), for duplicate detection. When it is a 32-digit
    /// [`lcc_preview::hash_bytes`] of the whole file (as the native probe computes it),
    /// Import → Copy verifies each copy against it instead of reading the source again.
    pub content_hash: Option<String>,
    /// Lens corrections embedded in the file (DNG opcodes).
    pub embedded_lens: Option<lcc_develop::EmbeddedLens>,
    /// Whether `embedded_lens` is the file's own correction (not a lens database profile).
    pub lens_from_file: bool,
    /// The file's embedded XMP packet (raw/DNG files), for develop settings stored inside the file.
    pub xmp: Option<String>,
    /// The file's Exif orientation, when it states one: how its stored pixels turn upright (`width` and `height` are
    /// the upright size).
    pub orientation: Option<lcc_geom::Orientation>,
    /// A raw variant that can't be decoded yet: why. The file is described (and will be shown and
    /// edited) from its embedded preview; see [`lcc_catalog::Photo::preview_only`].
    pub preview_only: Option<String>,
    /// SHA-1 of the file's bytes (lowercase hex), computed in the same read pass as
    /// `content_hash`: what Immich stores for its assets (IMM-LINK).
    pub sha1: Option<String>,
    /// A video clip's stream facts ([`crate::files::probe_video_file`]); `None` for photos and
    /// for clips whose container could not be read.
    pub video: Option<lcc_catalog::VideoMeta>,
    pub duration: Option<f64>,
}

pub type FileProbe = Arc<dyn Fn(&str) -> Result<ProbeInfo, String> + Send + Sync>;

#[cfg(test)]
mod thumbnail_hash_tests {
    use super::*;

    /// Process V17's decode rebuilds a raw's clipped highlights its own way (headroom, rim hue), older processes'
    /// don't; a decoded raw serves only the one it was made for, a decoded JPEG either.
    #[test]
    fn a_decoded_raw_serves_only_its_own_highlight_headroom() {
        use lcc_develop::Process;
        let mut s = DevelopSettings { process: Process::V17.version(), ..DevelopSettings::default() };
        let v9 = LoadOptions::of(&s);
        s.process = Process::V7.version();
        let v7 = LoadOptions::of(&s);
        assert!(v9.highlight_headroom && !v7.highlight_headroom);
        assert!(!LoadOptions::default().highlight_headroom);
        let img = Arc::new(Rgb32f::filled(2, 2, [0.5; 3]));
        // the same decode but for the headroom (the process is a decode option of its own)
        let without = LoadOptions { highlight_headroom: false, ..v9.clone() };
        let raw =
            DecodedSource { options: without.clone(), ..DecodedSource::new(img.clone(), Some(SourceInfo { raw: true, ..SourceInfo::default() })) };
        // V17's rebuild (headroom, rim hue) changes the pixels, so it needs its own decode
        assert!(raw.serves(&without));
        assert!(!raw.serves(&v9));
        let jpeg = DecodedSource { options: v7.clone(), ..DecodedSource::new(img, Some(SourceInfo::default())) };
        assert!(jpeg.serves(&v7) && jpeg.serves(&v9));
    }

    /// A session with one JPEG. Each call names its own file: the decode share
    /// ([`crate::decode_share`]) is process-wide and keyed by path, so tests running in parallel
    /// must never share one (issue #1068: a test took another's decode, or lost its own).
    fn session() -> crate::Session {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut s = crate::Session::new();
        let p = Photo::new(PhotoId(1), Source::File { path: format!("hash-fixture-{n}.jpg") }, "fixture.jpg", "JPEG", 6000, 4000, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s
    }

    /// A raw, imported or browsed in the Import tab (#1907: Lightroom Classic's tiers), never
    /// stands in with its camera JPEG, edited or not, in the loupe, the grid or the 1:1 view, nor with a draft made from
    /// it: its own renders only. Its face tiles may still cut from it.
    #[test]
    fn a_raw_never_stands_in_with_its_camera_jpeg_imported_or_browsed() {
        let mut s = crate::Session::new();
        s.media.preview_loader =
            Some(Arc::new(|_: &str, edge: usize| Some(Rgba8 { width: edge.min(8), height: 2, data: vec![[9, 8, 7, 255]; edge.min(8) * 2] })));
        for (id, exposure, local) in [(1, 0.0, false), (2, 0.3, false), (3, 0.0, true), (4, 0.3, true)] {
            let mut raw = Photo::new(PhotoId(id), Source::File { path: format!("i{id}.cr3") }, "i.cr3", "CR3", 6000, 4000, "2026-01-01");
            raw.kind = MediaKind::Raw;
            raw.local = local;
            let mut d = raw.camera_defaults();
            d.light.exposure = exposure;
            raw.develop = Arc::new(d);
            s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
            let p = s.catalog.photo(PhotoId(id)).unwrap().clone();
            assert!(!s.embedded_thumb_is_final(&p), "photo {id}: its thumbnail is rendered");
            let q = s.quick_view_job(PhotoId(id), 64, true).unwrap();
            assert!(q.embedded.is_none() && q.draft.is_none(), "photo {id}: the loupe's stand-in is a render");
            let thumb = s.thumb_job(PhotoId(id), 256).unwrap();
            assert!(s.quick_thumb_job(&thumb).is_none_or(|q| q.embedded.is_none() && q.draft.is_none()), "photo {id}: the grid's");
            assert!(s.embedded_full_job(PhotoId(id), 8192).is_none(), "photo {id}: the 1:1 view's");
        }
    }

    /// A raw with its body's camera profile picked (every photo of a folder browsed before import, for a body with a
    /// default profile): its first picture in the loupe and the grid is a render with that profile (the look the sharp
    /// render has), never the camera JPEG, and the 1:1 view waits for the render too.
    #[test]
    fn a_raw_with_a_camera_profile_shows_renders_with_that_profile_first() {
        let mut s = crate::Session::new();
        s.media.preview_loader =
            Some(Arc::new(|_: &str, edge: usize| Some(Rgba8 { width: edge.min(8), height: 2, data: vec![[9, 8, 7, 255]; edge.min(8) * 2] })));
        let mut raw = Photo::new(PhotoId(1), Source::File { path: "a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
        raw.kind = MediaKind::Raw;
        raw.local = true;
        let mut d = raw.camera_defaults();
        d.profile.camera = "dcp:body-71".into();
        raw.develop = Arc::new(d);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
        let p = s.catalog.photo(PhotoId(1)).unwrap().clone();
        assert!(!s.embedded_thumb_is_final(&p), "its thumbnail is rendered");
        let q = s.quick_view_job(PhotoId(1), 64, true).unwrap();
        assert!(q.embedded.is_none() && q.draft.is_none(), "the loupe's stand-in is a render");
        let small = q.small.expect("a render of its own to show before the sharp one (no empty frame)");
        assert_eq!(small.settings.profile.camera, "dcp:body-71", "with the photo's profile: the same look");
        let thumb = s.thumb_job(PhotoId(1), 256).unwrap();
        assert_eq!(thumb.settings.profile.camera, "dcp:body-71");
        assert!(s.quick_thumb_job(&thumb).is_none(), "the grid's first picture is the thumbnail render itself");
        assert!(s.embedded_full_job(PhotoId(1), 8192).is_none(), "the 1:1 view shows the render");
    }

    /// An edited raw (here: exposure) that was never rendered: its first picture is a render of its edit (the loupe's
    /// thumbnail-level render, the grid's thumbnail), never its camera JPEG (unedited, uncropped) nor a draft developed
    /// from that JPEG, whose colour and framing the render would then change.
    #[test]
    fn an_edited_raw_never_rendered_shows_a_render_of_its_edit_first() {
        let mut s = crate::Session::new();
        s.media.preview_loader =
            Some(Arc::new(|_: &str, edge: usize| Some(Rgba8 { width: edge.min(8), height: 2, data: vec![[9, 8, 7, 255]; edge.min(8) * 2] })));
        let mut raw = Photo::new(PhotoId(1), Source::File { path: "a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
        raw.kind = MediaKind::Raw;
        raw.local = true;
        let mut d = raw.camera_defaults();
        d.light.exposure = 0.3;
        raw.develop = Arc::new(d);
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
        let p = s.catalog.photo(PhotoId(1)).unwrap().clone();
        assert!(!s.embedded_thumb_is_final(&p));
        let q = s.quick_view_job(PhotoId(1), 64, true).unwrap();
        assert!(q.embedded.is_none() && q.draft.is_none(), "no camera JPEG, no draft from it");
        assert_eq!(q.small.expect("a render of the edit").settings.light.exposure, 0.3);
        let thumb = s.thumb_job(PhotoId(1), 256).unwrap();
        assert!(s.quick_thumb_job(&thumb).is_none(), "nothing rendered yet: the grid's first picture is the render of the edit");
        assert_eq!(thumb.settings.light.exposure, 0.3);
        assert!(s.embedded_full_job(PhotoId(1), 8192).is_none(), "an edit is shown rendered");
    }

    /// Issue #1975: an edited raw whose only picture is one that may not stand in for its look (a browse-time
    /// thumbnail, then imported with a preset) gets its own thumbnail render as its grid stand-in, never the error
    /// "no quick preview" that left the cell with a "!".
    #[test]
    fn an_edited_raw_whose_latest_picture_may_not_stand_in_shows_its_render() {
        let mut s = crate::Session::new();
        s.media.preview_loader = Some(Arc::new(|_: &str, _: usize| None));
        s.media.file_loader = Some(Arc::new(|_: &str, _, _| Ok((lcc_raster::Rgb32f::new(48, 32), SourceInfo::default()))));
        let mut raw = Photo::new(PhotoId(1), Source::File { path: "issue-1975.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
        raw.kind = MediaKind::Raw;
        raw.develop = Arc::new(raw.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
        // browsed: its thumbnail as shot is rendered (and kept as its latest picture)
        assert!(s.thumb_job(PhotoId(1), 256).unwrap().run().rendered.is_ok());
        // imported with a look far from that one
        let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
        d.light.exposure = 3.0;
        d.light.contrast = 80.0;
        d.color.saturation = -100.0;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "preset".into(), edited: None }).unwrap();
        let job = s.thumb_job(PhotoId(1), 256).unwrap();
        let q = s.quick_thumb_job(&job).expect("a latest picture is there: a stand-in job");
        let r = q.run();
        assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
        assert_eq!(r.quick, Some(QuickSource::Small), "the photo's own render, not the picture of another look");
        // a broken decoder is the render's own error, never "no quick preview"
        s.media.file_loader = Some(Arc::new(|_: &str, _, _| Err("unreadable".into())));
        let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
        d.light.exposure = -3.0;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "edit".into(), edited: None }).unwrap();
        let job = s.thumb_job(PhotoId(1), 256).unwrap();
        if let Some(q) = s.quick_thumb_job(&job) {
            assert_ne!(q.run().rendered.err().as_deref(), Some("no quick preview"));
        }
    }

    /// Culling goes back and forth: a raw's rendered view is kept, so stepping back to it shows that render at once
    /// (from memory, no new render), and its camera JPEG is never read for a view, at the loupe's size or the 1:1
    /// view's; a file that is not a raw has no camera JPEG either.
    #[test]
    fn rendered_views_are_kept_for_a_revisit_and_the_camera_jpeg_is_never_read() {
        let reads = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let decodes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut s = crate::Session::new();
        let r = reads.clone();
        s.media.preview_loader = Some(Arc::new(move |_: &str, edge: usize| {
            r.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Some(Rgba8 { width: edge.min(64), height: 2, data: vec![[9, 8, 7, 255]; edge.min(64) * 2] })
        }));
        let n = decodes.clone();
        s.media.file_loader = Some(Arc::new(move |_: &str, _, _| {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok((lcc_raster::Rgb32f::new(48, 32), SourceInfo::default()))
        }));
        let mut raw = Photo::new(PhotoId(1), Source::File { path: "revisit-a.cr3".into() }, "a.cr3", "CR3", 6000, 4000, "2026-01-01");
        raw.kind = MediaKind::Raw;
        raw.local = true;
        raw.develop = Arc::new(raw.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
        let jpeg = Photo::new(PhotoId(2), Source::File { path: "revisit-b.jpg".into() }, "b.jpg", "JPEG", 600, 400, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(jpeg) }).unwrap();
        let shown = s.loupe_job(PhotoId(1), 48, 32, true).unwrap().run();
        assert!(shown.rendered.is_ok(), "{:?}", shown.rendered.err());
        s.accept(&shown);
        let after_render = decodes.load(std::sync::atomic::Ordering::SeqCst);
        for _ in 0..3 {
            let q = s.quick_view_job(PhotoId(1), 48, true).unwrap().run();
            assert_eq!(q.quick, Some(QuickSource::Cached), "stepping back: the kept render");
        }
        assert_eq!(decodes.load(std::sync::atomic::Ordering::SeqCst), after_render, "no new decode on a revisit");
        assert!(s.embedded_full_job(PhotoId(1), 8192).is_none(), "the 1:1 view renders, no full-size camera JPEG");
        assert!(s.embedded_full_job(PhotoId(2), 8192).is_none(), "not a raw");
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 0, "the camera JPEG is never read for a view");
    }

    /// Upstream #4389 (issue #4255): a raw imported before Remove Hot Pixels existed has the box off, one
    /// imported since has it on: either way it has the look it was imported with (what its face tiles may cut from
    /// the camera JPEG for), and an edit has not.
    #[test]
    fn remove_hot_pixels_on_or_off_keeps_the_import_look() {
        let mut s = crate::Session::new();
        s.media.preview_loader =
            Some(Arc::new(|_: &str, edge: usize| Some(Rgba8 { width: edge.min(64), height: 2, data: vec![[9, 8, 7, 255]; edge.min(64) * 2] })));
        let mut raw = Photo::new(PhotoId(1), Source::File { path: "a.arw".into() }, "a.arw", "ARW", 6000, 4000, "2026-10-01");
        raw.kind = MediaKind::Raw;
        let imported_now = raw.camera_defaults();
        assert!(imported_now.detail.nr_outliers, "a raw imported now has the box on");
        let mut imported_before = imported_now.clone();
        imported_before.detail.nr_outliers = false;
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
        for (settings, what) in [(imported_before, "imported before the box"), (imported_now, "imported now")] {
            s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(settings.clone()), label: "set".into(), edited: None }).unwrap();
            let p = s.catalog.photo(PhotoId(1)).unwrap();
            assert!(crate::import::has_import_look(p), "{what}");
            assert!(!s.embedded_thumb_is_final(p), "{what}: its thumbnail is rendered");
            let mut edited = settings;
            edited.light.exposure = 1.0;
            s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edited), label: "edit".into(), edited: None }).unwrap();
            assert!(!crate::import::has_import_look(s.catalog.photo(PhotoId(1)).unwrap()), "{what}: an edit");
        }
    }

    #[test]
    fn hashes_match_uncached_keys_and_are_not_recomputed_for_sizes_metadata_or_before() {
        let _keys = crate::sensor_maps::keep_generation();
        let mut s = session();
        for edge in [256, 384, 512, 256] {
            let p = s.catalog.photo(PhotoId(1)).unwrap().clone();
            let b = thumb_bucket(edge);
            // Independent original formula: never asks the new hash cache for expected values.
            let settings = p.develop.hash64();
            let content = photo_content_term(&p);
            let expected =
                settings ^ ((b as u64) << 40) ^ ((b as u64) << 20) ^ 1 ^ p.id.0.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ content.rotate_left(17);
            let disk = Hasher128::new()
                .str(&pixels_key(&p))
                .u64(settings)
                .u64(b as u64)
                .u64(RENDER_CACHE_VERSION)
                .u64(crate::camera_profiles::cache_key())
                .u64(sensor_key(&p))
                .finish();
            let job = s.thumb_job(p.id, edge).unwrap();
            assert_eq!(job.key, expected);
            assert_eq!(job.cache.unwrap().asked(), disk);
        }
        s.catalog.apply(Op::SetRating { id: PhotoId(1), rating: 4 }).unwrap();
        s.thumb_job(PhotoId(1), 256).unwrap();
        s.render_job(PhotoId(1), 256, 256, true, true).unwrap();
        s.thumb_job(PhotoId(1), 256).unwrap();
        assert_eq!(s.media.settings_hashes.computations, 1);
        let mut edit = DevelopSettings::default();
        edit.light.exposure = 1.0;
        let undo = s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit), label: "edit".into(), edited: None }).unwrap();
        s.thumb_job(PhotoId(1), 256).unwrap();
        s.thumb_job(PhotoId(1), 384).unwrap();
        assert_eq!(s.media.settings_hashes.computations, 2);
        s.catalog.apply(undo).unwrap();
        s.thumb_job(PhotoId(1), 256).unwrap();
        assert_eq!(s.media.settings_hashes.computations, 3);
    }
    /// Issue #60: straightening or moving the crop box in the crop tool doesn't re-render its
    /// uncropped view; the cropped view (and anything else) still changes with the crop.
    #[test]
    fn the_uncropped_view_ignores_the_crop_box_and_angle() {
        let mut s = session();
        let keys = |s: &mut crate::Session| {
            let open = s.loupe_job(PhotoId(1), 800, 600, false).unwrap();
            let shut = s.loupe_job(PhotoId(1), 800, 600, true).unwrap();
            (open.key, open.view_cache.unwrap().asked(), shut.key)
        };
        let before = keys(&mut s);
        let mut edit = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
        edit.crop.geometry = lcc_geom::CropGeometry { rect: lcc_geom::Rect::new(0.2, 0.2, 0.7, 0.8), angle: 7.5 };
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit.clone()), label: "crop".into(), edited: None }).unwrap();
        let cropped = keys(&mut s);
        assert_eq!((before.0, before.1), (cropped.0, cropped.1), "the uncropped view is the same render");
        assert_ne!(before.2, cropped.2, "the cropped view follows the crop");
        edit.light.exposure = 1.0;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(edit), label: "edit".into(), edited: None }).unwrap();
        assert_ne!(keys(&mut s).0, cropped.0, "other edits still re-render it");
    }
    #[test]
    fn hash_cache_is_bounded_weak_and_shared_settings_remain_independent() {
        let mut hashes = SettingsHashes::default();
        let shared = Arc::new(DevelopSettings::default());
        for id in 1..=SETTINGS_HASH_ENTRIES as u64 * 3 {
            assert_eq!(hashes.get(PhotoId(id), &shared), shared.hash64());
        }
        assert_eq!(hashes.entries.len(), SETTINGS_HASH_ENTRIES);
        assert_eq!(hashes.order.len(), SETTINGS_HASH_ENTRIES);
        assert_eq!(Arc::strong_count(&shared), 1);
        let mut edit = (*shared).clone();
        edit.light.exposure = 1.0;
        let edit = Arc::new(edit);
        let a = PhotoId(10000);
        let b = PhotoId(10001);
        let initial = hashes.get(a, &shared);
        assert_eq!(hashes.get(b, &shared), initial);
        assert_ne!(hashes.get(a, &edit), initial);
        assert_eq!(hashes.get(b, &shared), initial);
        let mut s = session();
        s.thumb_job(PhotoId(1), 256).unwrap();
        s.media.clear_sources();
        assert!(s.media.settings_hashes.entries.is_empty());
        assert!(s.media.settings_hashes.order.is_empty());
    }
    /// The Remove Hot Pixels box decides how a raw is decoded (#1345): the loader is told, and a source decoded with
    /// the other setting is not reused. A rendered file has no mosaic, so its source stays.
    #[test]
    fn hot_pixel_box_decodes_the_raw_again() {
        let mut s = session();
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        let raw = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let is_raw = raw.clone();
        s.media.file_loader = Some(Arc::new(move |_, _, options: LoadOptions| {
            log.lock().unwrap().push(options.outliers);
            Ok((Rgb32f::new(8, 8), SourceInfo { raw: is_raw.load(std::sync::atomic::Ordering::Relaxed), ..Default::default() }))
        }));
        let set = |s: &mut crate::Session, on: bool| {
            let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
            d.detail.nr_outliers = on;
            // a new edit each time, so a render cached for earlier settings is not simply shown again
            d.light.exposure += 0.1;
            s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "box".into(), edited: None }).unwrap();
        };
        let render = |s: &mut crate::Session| {
            let r = s.thumb_job(PhotoId(1), 256).unwrap().run();
            s.accept(&r);
        };
        render(&mut s);
        render(&mut s);
        assert_eq!(*asked.lock().unwrap(), [false], "decoded once, then cached");
        set(&mut s, true);
        render(&mut s);
        render(&mut s);
        assert_eq!(*asked.lock().unwrap(), [false, true], "switched on: decoded again with the filter, then cached");
        set(&mut s, false);
        render(&mut s);
        assert_eq!(*asked.lock().unwrap(), [false, true, false]);
        // not a raw: the box changes nothing, the cached source is kept
        raw.store(false, std::sync::atomic::Ordering::Relaxed);
        s.media.forget(PhotoId(1));
        set(&mut s, false);
        render(&mut s);
        set(&mut s, true);
        render(&mut s);
        assert_eq!(*asked.lock().unwrap(), [false, true, false, false]);
    }
    /// Issue #1357: a record whose size is the file's turned a quarter (a Lightroom catalog's stored size) is set
    /// upright by the first decode, so the Crop tool lays the photo out in its real shape; a decode of the record's
    /// own shape, or of an unrelated shape, changes nothing.
    #[test]
    fn a_decode_turns_a_sideways_record_upright() {
        assert!(upright_size_swapped(6720, 4480, 1707, 2560));
        assert!(!upright_size_swapped(6720, 4480, 2560, 1707), "already upright");
        assert!(!upright_size_swapped(4000, 4000, 2000, 2000), "square");
        assert!(!upright_size_swapped(6000, 4000, 2000, 2000), "another shape");
        assert!(!upright_size_swapped(0, 4000, 2000, 3000));
        assert!(!upright_size_swapped(6000, 4000, 0, 0));
        let mut s = session();
        s.media.file_loader = Some(Arc::new(|_, _, _| Ok((Rgb32f::new(20, 30), SourceInfo::default()))));
        let before = s.catalog.photo(PhotoId(1)).unwrap().clone();
        let r = s.thumb_job(PhotoId(1), 256).unwrap().run();
        s.accept(&r);
        let p = s.catalog.photo(PhotoId(1)).unwrap();
        assert_eq!((p.width, p.height), (4000, 6000));
        assert_eq!((&p.content_hash, p.file_size), (&before.content_hash, before.file_size), "the rest of the record stays");
        // a decode of the record's shape leaves it
        let r = s.thumb_job(PhotoId(1), 256).unwrap().run();
        s.accept(&r);
        assert_eq!(s.catalog.photo(PhotoId(1)).map(|p| (p.width, p.height)), Some((4000, 6000)));
    }
    #[test]
    fn source_from_before_content_reload_is_not_accepted() {
        let mut s = session();
        s.media.file_loader = Some(Arc::new(|_, _, _| Ok((Rgb32f::new(8, 8), SourceInfo::default()))));
        let old = s.thumb_job(PhotoId(1), 256).unwrap().run();
        assert!(old.loaded.is_some());
        s.catalog
            .apply(Op::SetContent {
                id: PhotoId(1),
                width: 6000,
                height: 4000,
                file_size: 99,
                content_hash: Some("replacement".into()),
                preview_only: None,
                preview_checked: String::new(),
            })
            .unwrap();
        s.media.forget(PhotoId(1));
        s.accept(&old);
        assert_eq!(s.media.source_usage().0, 0);
    }
    /// The photo's camera-profile choice (a camera's default, the app's own colour, an imported `.dcp`) is part of the
    /// decode of a raw: the loader is told, and a source decoded with another choice is decoded again. A file with no
    /// mosaic has nothing the choice would change, so its source is kept.
    #[test]
    fn camera_profile_choice_decodes_a_raw_again() {
        let set = |s: &mut crate::Session, id: &str| {
            let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
            d.profile.camera = id.into();
            s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "edit".into(), edited: None }).unwrap();
        };
        let render = |s: &mut crate::Session| {
            let r = s.render_job(PhotoId(1), 64, 64, false, true).unwrap().run();
            s.accept(&r);
        };
        for raw in [true, false] {
            let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let log = seen.clone();
            let mut s = session();
            s.media.file_loader = Some(Arc::new(move |_, _, options: LoadOptions| {
                log.lock().unwrap().push(options.camera);
                Ok((Rgb32f::new(8, 8), SourceInfo { raw, ..SourceInfo::default() }))
            }));
            render(&mut s);
            render(&mut s);
            assert_eq!(*seen.lock().unwrap(), [""], "decoded once, then cached");
            set(&mut s, "dcp:neutral");
            render(&mut s);
            render(&mut s);
            let decodes = seen.lock().unwrap().clone();
            if raw {
                assert_eq!(decodes, ["", "dcp:neutral"], "the choice reaches the loader and the new source is cached");
            } else {
                assert_eq!(decodes, [""], "no mosaic: the cached source is kept");
            }
        }
    }

    /// A session with one raw of a camera whose white balance is edited in Kelvin (a DNG), its own file name (see
    /// [`session`]).
    fn raw_session() -> crate::Session {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut s = crate::Session::new();
        let mut p = Photo::new(PhotoId(1), Source::File { path: format!("learn-fixture-{n}.dng") }, "learn.dng", "DNG", 6000, 4000, "2026-01-01");
        p.kind = MediaKind::Raw;
        p.meta.camera = "Testmaker Learn 1".into();
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s
    }

    /// The facts of a decode that teach the catalog something: an as-shot white, the file's own lens correction and a
    /// sensor noise measurement.
    fn teaching_info() -> SourceInfo {
        let lens = lcc_develop::EmbeddedLens {
            vignette: Some(lcc_develop::EmbeddedVignette { k: [0.2, 0.0, 0.0, 0.0, 0.0], center: lcc_geom::Point { x: 0.5, y: 0.5 }, radius: 1.0 }),
            ..Default::default()
        };
        let noise = lcc_pipeline::sensor_noise::SourceNoise {
            a: 0.002,
            b: 0.0005,
            develop: lcc_pipeline::sensor_noise::Develop::Demosaic(lcc_raw::Method::Ahd),
            multipliers: [1.0; 3],
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            steps: Vec::new(),
        };
        SourceInfo {
            raw: true,
            as_shot_temp: 4321.0,
            as_shot_tint: 7.0,
            lens: Some(lens),
            lens_from_file: true,
            sensor_noise: Some(Arc::new(noise)),
            ..SourceInfo::default()
        }
    }

    /// What a decode taught the catalog about photo 1, in one comparable value.
    fn learnt(s: &crate::Session) -> (Option<(f64, f64)>, bool, Option<lcc_catalog::SensorNoiseRecord>) {
        let p = s.catalog.photo(PhotoId(1)).unwrap();
        (p.as_shot_wb, p.embedded_lens.is_some(), p.sensor_noise)
    }

    /// What a decode teaches the catalog about the file (as-shot white, the file's own lens correction, sensor noise)
    /// is the same whichever way the decode came: a render's accepted source, a pixel-statistics decode of one photo,
    /// or of several (a parity table over the three entry points; they were one copied trio, now one function).
    #[test]
    fn every_decode_entry_point_teaches_the_catalog_the_same() {
        let loader: FileLoader = Arc::new(|_, _, _| Ok((Rgb32f::new(8, 8), teaching_info())));
        let via_accept = {
            let mut s = raw_session();
            s.media.file_loader = Some(loader.clone());
            let r = s.render_job(PhotoId(1), 64, 64, false, true).unwrap().run();
            s.accept(&r);
            learnt(&s)
        };
        let via_source_now = {
            let mut s = raw_session();
            s.media.file_loader = Some(loader.clone());
            s.source_now(PhotoId(1), SourceLevel::Thumb).unwrap();
            learnt(&s)
        };
        let via_sources_now = {
            let mut s = raw_session();
            s.media.file_loader = Some(loader.clone());
            let got = s.sources_now(&[PhotoId(1)], SourceLevel::Thumb);
            assert!(got[0].1.is_ok());
            learnt(&s)
        };
        let record = lcc_catalog::SensorNoiseRecord { a: 0.002, b: 0.0005, version: lcc_pipeline::sensor_noise::MEASUREMENT_VERSION };
        assert_eq!(via_accept, (Some((4321.0, 7.0)), true, Some(record)), "the render's accepted decode");
        assert_eq!(via_source_now, via_accept, "source_now");
        assert_eq!(via_sources_now, via_accept, "sources_now");
    }

    /// A pixel-statistics decode is made for the photo's file content, as a render's is: after the file changed (a
    /// Reload: a new content hash) a decode of the old file that something still holds is not taken (D24; the share
    /// holds decodes weakly, by path and content).
    #[test]
    fn a_pixel_statistics_decode_is_shared_only_for_the_same_file_content() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        type Stats = fn(&mut crate::Session) -> Arc<Rgb32f>;
        let one: Stats = |s| s.source_now(PhotoId(1), SourceLevel::Thumb).unwrap();
        let several: Stats = |s| s.sources_now(&[PhotoId(1)], SourceLevel::Thumb).remove(0).1.unwrap().0;
        for (name, stats) in [("source_now", one), ("sources_now", several)] {
            let mut s = session();
            let decodes = Arc::new(AtomicUsize::new(0));
            let n = decodes.clone();
            s.media.file_loader = Some(Arc::new(move |_, _, _| {
                n.fetch_add(1, Ordering::SeqCst);
                Ok((Rgb32f::new(8, 8), SourceInfo::default()))
            }));
            // (held: a decode something still holds is what the share hands to a later one)
            let held = stats(&mut s);
            assert_eq!(decodes.load(Ordering::SeqCst), 1, "{name}");
            s.media.forget(PhotoId(1));
            let same = stats(&mut s);
            assert_eq!(decodes.load(Ordering::SeqCst), 1, "{name}: the same file content takes the held decode");
            assert!(Arc::ptr_eq(&held, &same), "{name}");
            // the file changed on disk and was reloaded
            s.catalog
                .apply(Op::SetContent {
                    id: PhotoId(1),
                    width: 6000,
                    height: 4000,
                    file_size: 99,
                    content_hash: Some("changed-on-disk".into()),
                    preview_only: None,
                    preview_checked: String::new(),
                })
                .unwrap();
            s.media.forget(PhotoId(1));
            let changed = stats(&mut s);
            assert_eq!(decodes.load(Ordering::SeqCst), 2, "{name}: a changed file is decoded again, not taken from the old decode");
            assert!(!Arc::ptr_eq(&held, &changed), "{name}");
        }
    }

    /// The content a decode is named for has one definition ([`source_key_of`] of the photo's [`pixels_key`], as
    /// [`photo_source_key`] says it): the render, thumbnail, variant and face jobs carry it, the analysis picture's decode
    /// takes it, and [`Session::accept`] holds a result to it. The references a photo's sources are built into carry the
    /// same key (`tests_source_key`, with the pixel-statistics decodes), so nothing builds it by hand, and a change to it
    /// moves every site together (review 6439, F08).
    #[test]
    fn every_site_that_names_a_decodes_content_uses_the_one_definition() {
        let (mut s, probe) = crate::tests_source_key::probe_session();
        let id = probe.id;
        for reloaded in [false, true] {
            if reloaded {
                crate::tests_source_key::reload(&mut s, id);
            }
            let p = (**s.catalog.photo(id).unwrap()).clone();
            let want = source_key_of(&pixels_key(&p));
            assert_eq!(photo_source_key(&p), want, "reloaded {reloaded}");
            assert_eq!(photo_content_term(&p), want.0 as u64, "reloaded {reloaded}: the in-memory keys fold its low bits");
            let settings = (*p.develop).clone();
            let face = lcc_geom::Rect { x0: 0.4, y0: 0.3, x1: 0.5, y1: 0.45 };
            let jobs = [
                ("render_job", s.render_job(id, 64, 64, false, true)),
                ("thumb_job", s.thumb_job(id, 256)),
                ("variant_job", s.variant_job(id, &settings, 128)),
                ("face_job", s.face_job(id, face, 256)),
            ];
            for (name, job) in jobs {
                assert_eq!(job.expect(name).source_key(), Some(want), "reloaded {reloaded}: {name}");
            }
            // the analysis picture's decode is the one a render of the same content holds
            let held = s.media.analysis_source_ref(&p).unwrap().load_source().unwrap();
            let before = probe.decodes.load(std::sync::atomic::Ordering::SeqCst);
            let analysis = s.media.analysis_source(&p).unwrap();
            assert!((analysis.0)().is_some());
            assert_eq!(
                probe.decodes.load(std::sync::atomic::Ordering::SeqCst),
                before,
                "reloaded {reloaded}: the analysis decode takes the held one"
            );
            drop(held);
            // accept holds a result to it: the render's own key is taken, any other is not
            let mut r = s.thumb_job(id, 256).unwrap().run();
            assert_eq!(r.source_key, Some(want));
            s.media.forget(id);
            s.accept(&r);
            assert!(s.media.has_source(id, r.level), "reloaded {reloaded}: the result of this content is accepted");
            s.media.forget(id);
            r.source_key = Some(Hash128(want.0 ^ 1));
            s.accept(&r);
            assert!(!s.media.has_source(id, r.level), "reloaded {reloaded}: the result of other content is not");
        }
    }

    /// A clip whose poster could not be decoded is shown as the 16:9 placeholder; that tile says nothing about the
    /// clip's shape, so a decode of it must not turn a portrait clip's recorded size to landscape (D18).
    #[test]
    fn a_placeholder_poster_never_turns_a_portrait_clips_size() {
        let dir = lcc_testkit::TempDir::new("lcc-learn-placeholder-poster");
        let clip = dir.join("not-a-video.mp4");
        std::fs::write(&clip, b"this is not an mp4 container").unwrap();
        let mut s = crate::Session::new();
        let mut p = Photo::new(PhotoId(1), Source::File { path: clip.to_string_lossy().into_owned() }, "clip.mp4", "MP4", 1080, 1920, "2026-01-01");
        p.kind = MediaKind::Video;
        p.video = Some(lcc_catalog::VideoMeta {
            duration: 10.0,
            fps_num: 30,
            fps_den: 1,
            width: 1080,
            height: 1920,
            codec: "h264".into(),
            has_audio: false,
            trim_in: 0.0,
            trim_out: None,
            poster_time: None,
        });
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        let r = s.thumb_job(PhotoId(1), 256).unwrap().run();
        let loaded = r.loaded.as_ref().expect("an undecodable clip still gives its placeholder poster");
        // (the premise: the placeholder is landscape, the record portrait, the shapes a swap would fire on)
        assert!(loaded.image.width > loaded.image.height);
        assert!(upright_size_swapped(1080, 1920, loaded.image.width, loaded.image.height));
        s.accept(&r);
        let p = s.catalog.photo(PhotoId(1)).unwrap();
        assert_eq!((p.width, p.height), (1080, 1920), "the clip's recorded size stays portrait");
    }

    /// A raw catalogued before its camera's in-file lens correction was read renders with the correction its decode
    /// reads, so the decode records it in the catalog (the Optics panel and the crop read that copy). Bookkeeping, not
    /// an undo step; a decode without a file correction (a database profile by name) leaves the catalog's copy alone.
    #[test]
    fn a_decode_records_the_files_own_lens_correction() {
        let corr = |k: f64| lcc_develop::EmbeddedLens {
            vignette: Some(lcc_develop::EmbeddedVignette { k: [k, 0.0, 0.0, 0.0, 0.0], center: lcc_geom::Point { x: 0.5, y: 0.5 }, radius: 1.0 }),
            ..Default::default()
        };
        let decode = |from_file: bool| {
            let mut s = session();
            s.media.file_loader = Some(Arc::new(move |_, _, _| {
                Ok((Rgb32f::new(8, 8), SourceInfo { raw: true, lens: Some(corr(0.2)), lens_from_file: from_file, ..SourceInfo::default() }))
            }));
            let r = s.render_job(PhotoId(1), 64, 64, false, true).unwrap().run();
            s.accept(&r);
            s
        };
        let s = decode(true);
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().embedded_lens.as_deref(), Some(&corr(0.2)), "the file's correction is recorded");
        assert!(s.undo.is_empty(), "bookkeeping, not an undo step");
        let s = decode(false);
        assert_eq!(s.catalog.photo(PhotoId(1)).unwrap().embedded_lens, None, "a database profile is not the file's own");
        // a camera's own correction learnt from a decode takes the record's default: off for a photo catalogued without
        // it, on for a catalog import's unread original; neither changes its switch or edited state
        let own = lcc_develop::EmbeddedLens { on_by_default: true, ..corr(0.2) };
        for pending in [false, true] {
            let mut s = session();
            let mut p = (**s.catalog.photo(PhotoId(1)).unwrap()).clone();
            p.id = PhotoId(2);
            p.embedded_lens = pending.then(|| Box::new(crate::files::unread_camera_lens()));
            Arc::make_mut(&mut p.develop).optics.lens_profile = pending;
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            s.media.file_loader = Some(Arc::new(move |_, _, _| {
                Ok((Rgb32f::new(8, 8), SourceInfo { raw: true, lens: Some(own), lens_from_file: true, ..SourceInfo::default() }))
            }));
            let r = s.render_job(PhotoId(2), 64, 64, false, true).unwrap().run();
            s.accept(&r);
            let p = s.catalog.photo(PhotoId(2)).unwrap();
            assert_eq!(p.develop.optics.lens_profile, pending, "pending = {pending}");
            assert_eq!(p.embedded_lens.as_deref().map(|l| (l.on_by_default, l.vignette.is_some())), Some((pending, true)));
        }
        // an unread original opened before it is read: a decode of the raw with no correction of its own takes the
        // stand-in's switch back; anything that is not the raw says nothing
        for raw in [true, false] {
            let mut s = session();
            let mut p = (**s.catalog.photo(PhotoId(1)).unwrap()).clone();
            p.id = PhotoId(2);
            p.embedded_lens = Some(Box::new(crate::files::unread_camera_lens()));
            Arc::make_mut(&mut p.develop).optics.lens_profile = true;
            s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
            s.media.file_loader = Some(Arc::new(move |_, _, _| Ok((Rgb32f::new(8, 8), SourceInfo { raw, ..SourceInfo::default() }))));
            let r = s.render_job(PhotoId(2), 64, 64, false, true).unwrap().run();
            s.accept(&r);
            let p = s.catalog.photo(PhotoId(2)).unwrap();
            assert_eq!((p.develop.optics.lens_profile, p.embedded_lens.is_some()), (!raw, !raw), "raw = {raw}");
            assert!(s.undo.is_empty(), "bookkeeping, not an undo step");
        }
    }

    /// The photo's Camera colour option is part of the decode: a source decoded with another option is decoded again
    /// (and a late render of the old one is not taken back into the cache); one the option doesn't change is reused.
    #[test]
    fn camera_colour_decodes_again_only_when_it_changes_the_source() {
        use lcc_develop::CameraColour;
        let decodes = |colorimetric: bool| {
            let seen = Arc::new(std::sync::Mutex::new(Vec::<LoadOptions>::new()));
            let log = seen.clone();
            let loader: FileLoader = Arc::new(move |_, _, options| {
                log.lock().unwrap().push(options);
                Ok((Rgb32f::new(8, 8), SourceInfo { raw: true, colorimetric, ..SourceInfo::default() }))
            });
            (loader, seen)
        };
        let set = |s: &mut crate::Session, colour: CameraColour| {
            let mut d = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
            d.profile.camera_colour = colour;
            s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(d), label: "edit".into(), edited: None }).unwrap();
        };
        let render = |s: &mut crate::Session| {
            let r = s.render_job(PhotoId(1), 64, 64, false, true).unwrap().run();
            s.accept(&r);
        };

        let mut s = session();
        let (loader, seen) = decodes(true);
        s.media.file_loader = Some(loader);
        render(&mut s);
        // a job made before the option changes, finishing after it
        let late = s.render_job(PhotoId(1), 64, 64, false, true).unwrap();
        render(&mut s);
        assert_eq!(seen.lock().unwrap().len(), 1, "the decoded source is reused while the option stays");
        set(&mut s, CameraColour::Colorimetric);
        render(&mut s);
        assert_eq!(seen.lock().unwrap().len(), 2, "a new option decodes again");
        assert_eq!(seen.lock().unwrap()[1].colour, CameraColour::Colorimetric, "with the option");
        render(&mut s);
        assert_eq!(seen.lock().unwrap().len(), 2, "and the new source is reused");
        // the late job re-decodes with the old option (its source was the cached one: decode it from the file)
        let mut late = late;
        let p = s.catalog.photo(PhotoId(1)).unwrap().clone();
        late.source = s.media.origin_ref(&p, 64);
        let late = late.run();
        assert_eq!(late.loaded.as_ref().map(|l| l.options.colour), Some(CameraColour::Auto));
        s.accept(&late);
        let n = seen.lock().unwrap().len();
        render(&mut s);
        assert_eq!(seen.lock().unwrap().len(), n, "the Colorimetric source stayed in the cache");

        // a camera without measured colour: the option changes nothing, so the source is kept
        let mut s = session();
        let (loader, seen) = decodes(false);
        s.media.file_loader = Some(loader);
        render(&mut s);
        set(&mut s, CameraColour::Colorimetric);
        render(&mut s);
        assert_eq!(seen.lock().unwrap().len(), 1, "no second decode where the option has no effect");
    }

    /// A panic while rendering (here in the decoder) used to end the pool's worker thread without
    /// an answer, so the view that asked showed "Rendering…" forever. It is the job's failure now,
    /// for renders and for stand-ins, answering the request it came from.
    #[test]
    fn a_render_that_panics_fails_instead_of_never_answering() {
        let mut s = session();
        s.media.file_loader = Some(Arc::new(|_, _, _| panic!("decoder bug")));
        let mut job = s.thumb_job(PhotoId(1), 256).unwrap();
        job.request_id = 42;
        let (key, level, source_key) = (job.key, job.level, job.source_key());
        let r = job.run();
        assert_eq!((r.request_id, r.photo, r.key, r.level, r.source_key), (42, PhotoId(1), key, level, source_key));
        assert_eq!(r.rendered.err().as_deref(), Some("the render failed unexpectedly: decoder bug"));
        let quick = QuickJob {
            request_id: 7,
            photo: PhotoId(1),
            key: 9,
            cached: Vec::new(),
            embedded: Some(("x.arw".into(), Arc::new(|_: &str, _: usize| -> Option<Rgba8> { panic!("preview reader bug") }), 256)),
            embedded_cache: None,
            embedded_on_disk: false,
            small: None,
            latest: Vec::new(),
            fit: None,
            draft: None,
            want: None,
            kept: None,
            kept_stands_in: false,
        };
        let r = quick.run();
        assert_eq!((r.request_id, r.key), (7, 9));
        assert_eq!(r.rendered.err().as_deref(), Some("the render failed unexpectedly: preview reader bug"));
    }

    /// A raw imported on the relative white balance scale (6500 / 0 meaning as shot) before its camera was edited in
    /// Kelvin still looks as the camera rendered it, whether or not its as-shot white has been read since: the numbers
    /// As Shot stores don't change how it renders. (Its thumbnail is rendered, as every raw's is.)
    #[test]
    fn as_shot_on_the_old_relative_scale_keeps_the_import_look() {
        let mut s = crate::Session::new();
        s.media.preview_loader =
            Some(Arc::new(|_: &str, edge: usize| Some(Rgba8 { width: edge.min(64), height: 2, data: vec![[9, 8, 7, 255]; edge.min(64) * 2] })));
        let mut raw = Photo::new(PhotoId(1), Source::File { path: "IMG_1370.CR3".into() }, "IMG_1370.CR3", "CR3", 6000, 4000, "2026-10-01");
        raw.kind = MediaKind::Raw;
        raw.meta.camera = "Canon Canon EOS R8".into();
        assert!(!raw.relative_wb(), "the R8 is edited in Kelvin");
        assert_eq!(raw.camera_defaults().wb.scale, lcc_develop::WbScale::Kelvin, "its defaults are on the Kelvin scale");
        raw.develop = Arc::new(lcc_develop::DevelopSettings::for_raw(6500.0, 0.0));
        s.catalog.apply(Op::AddPhoto { photo: Box::new(raw) }).unwrap();
        for as_shot in [None, Some((3109.0, 2.0))] {
            s.catalog.apply(Op::SetAsShotWb { id: PhotoId(1), wb: as_shot }).unwrap();
            let p = s.catalog.photo(PhotoId(1)).unwrap();
            assert!(crate::import::has_import_look(p), "as-shot white {as_shot:?}");
            assert!(!s.embedded_thumb_is_final(p), "as-shot white {as_shot:?}: its thumbnail is rendered");
        }
        let mut custom = (*s.catalog.photo(PhotoId(1)).unwrap().develop).clone();
        custom.wb.mode = lcc_develop::WbMode::Custom;
        s.catalog.apply(Op::SetDevelop { id: PhotoId(1), settings: Arc::new(custom), label: "wb".into(), edited: None }).unwrap();
        assert!(!crate::import::has_import_look(s.catalog.photo(PhotoId(1)).unwrap()), "a white balance of one's own");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_records_stand_in_only_for_their_settings() {
        let mut rec = vec![0u8; 16];
        rec.extend_from_slice(&8u64.to_le_bytes());
        rec.extend_from_slice(&77u64.to_le_bytes());
        assert!(kept_may_stand_in(Some(&rec), 77, false));
        assert!(!kept_may_stand_in(Some(&rec), 78, false));
        assert!(!kept_may_stand_in(Some(&rec), 78, true));
        let old = &rec[..24];
        assert!(!kept_may_stand_in(Some(old), 77, false));
        assert!(kept_may_stand_in(Some(old), 77, true));
        assert!(!kept_may_stand_in(None, 77, false));
        assert!(kept_may_stand_in(None, 77, true));
    }

    #[test]
    fn an_old_kept_thumbnail_stands_in_only_when_saved_after_the_last_edit() {
        let at = |secs: u64| Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs));
        // 2026-12-18T18:55:21+10:00
        let edit = 1_797_584_121;
        let edited = Some("2026-12-18T18:55:21+10:00");
        assert!(kept_newer_than_edit(at(edit + 60), edited));
        assert!(!kept_newer_than_edit(at(edit - 60), edited));
        assert!(!kept_newer_than_edit(at(edit), edited));
        assert!(!kept_newer_than_edit(None, edited));
        assert!(!kept_newer_than_edit(at(edit + 60), Some("not a date")));
        assert!(kept_newer_than_edit(at(1), None));
        assert!(kept_newer_than_edit(None, None));
    }

    /// Reading a picture that was unused for over a week brings its file's date forward. A kept thumbnail from before
    /// the photo's last edit (its record from before records named settings) is refused each time it is asked for, and
    /// one saved after the edit stands in each time.
    #[test]
    fn a_kept_thumbnail_from_before_the_edit_is_refused_every_time() {
        let now = std::time::SystemTime::now();
        let day = std::time::Duration::from_secs(24 * 3600);
        let edit = now.checked_sub(day * 20).unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let edited = chrono::DateTime::from_timestamp(i64::try_from(edit).unwrap(), 0).unwrap().to_rfc3339();
        for (saved_days_ago, stands_in) in [(30, false), (10, true)] {
            let dir = std::env::temp_dir().join(format!("lc-kept-date-{saved_days_ago}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let cache = Arc::new(PreviewCache::with_disk(64 << 20, &dir, 64 << 20));
            let kept = KeptThumb { cache: cache.clone(), generation: cache.generation(), edited: Some(edited.clone()), ..cache_and_kept(256, 100).1 };
            cache.put_latest_with(kept.generation, kept.alias, Hash128(7), Arc::new(Rgba8::new(7, 5)), true, Some(&[0; 24]));
            let mut folders = vec![dir.clone()];
            let mut dated = 0;
            while let Some(folder) = folders.pop() {
                for e in std::fs::read_dir(folder).unwrap() {
                    let path = e.unwrap().path();
                    if path.is_dir() {
                        folders.push(path);
                    } else {
                        let f = std::fs::File::options().write(true).open(path).unwrap();
                        f.set_modified(now.checked_sub(day * saved_days_ago).unwrap()).unwrap();
                        dated += 1;
                    }
                }
            }
            assert!(dated >= 2, "the picture and its record");
            for ask in 1..=3 {
                assert_eq!(kept.stand_in().is_some(), stands_in, "saved {saved_days_ago} days ago, edited 20 days ago, ask {ask}");
            }
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// A file-exists probe that does not answer until dropped (or 30 s, as a backstop): the original's availability
    /// is not known yet, and the check's worker ends with the test instead of sleeping on.
    struct SlowProbe(Arc<std::sync::atomic::AtomicBool>);

    impl SlowProbe {
        fn install(s: &mut crate::Session) -> Self {
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen = stop.clone();
            s.media.availability.set_probe(Arc::new(move |_| {
                let start = std::time::Instant::now();
                while !seen.load(std::sync::atomic::Ordering::Acquire) && start.elapsed() < std::time::Duration::from_secs(30) {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                false
            }));
            Self(stop)
        }
    }

    impl Drop for SlowProbe {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }

    /// A session with one camera-sized photo (larger than the preview level) whose original is
    /// already decoded: a textured picture, made in milliseconds (a full-size demo scene takes
    /// ten seconds to generate).
    fn camera_sized() -> (crate::Session, PhotoId, usize, usize) {
        let (w, h) = (3000usize, 2000usize);
        let mut s = crate::Session::new();
        let p = Photo::new(PhotoId(1), Source::File { path: "/nowhere/a.jpg".into() }, "a.jpg", "JPEG", w as u32, h as u32, "");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
        let px = |x: usize, y: usize| {
            let t = ((x * 7 + y * 13) % 97) as f32 / 97.0;
            [0.1 + 0.5 * x as f32 / w as f32 + 0.1 * t, 0.2 + 0.4 * y as f32 / h as f32, 0.15 + 0.3 * t]
        };
        s.media.insert(p.id, SourceLevel::Full, Arc::new(Rgb32f::from_fn(w, h, px)));
        (s, p.id, w, h)
    }

    #[test]
    fn kept_originals_outlast_the_budget_and_are_given_up_last() {
        let img = |w: usize| Arc::new(Rgb32f::new(w, w));
        let mut m = MediaCache::default();
        m.set_full_capacity(3);
        m.set_kept_originals(vec![PhotoId(1), PhotoId(2)]);
        for id in 1..=3 {
            m.insert(PhotoId(id), SourceLevel::Full, img(500));
        }
        // one over the capacity: the one not kept goes first, although it isn't the oldest
        m.insert(PhotoId(4), SourceLevel::Full, img(500));
        let held = |m: &MediaCache| (1..=4).filter(|id| m.has_source(PhotoId(*id), SourceLevel::Full)).collect::<Vec<_>>();
        assert_eq!(held(&m), [1, 2, 4]);
        // the budget takes what isn't kept
        m.set_budget(0);
        assert_eq!(held(&m), [1, 2]);
        // then the last of the kept
        m.set_full_capacity(1);
        assert_eq!(held(&m), [1]);
    }

    /// A photo with no original (a synced one) but a smart preview in the sharded place gets its grid thumbnail
    /// from that preview even while the app has not yet learned (the availability cache answers `None`) that the
    /// original is gone or the preview is there: the render worker finds the proxy itself.
    #[test]
    fn a_thumbnail_of_a_photo_without_original_is_built_from_its_smart_preview_before_availability_is_known() {
        let dir = std::env::temp_dir().join(format!("lcc-thumb-smart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = crate::Session::new();
        let p =
            Photo::new(PhotoId(1), Source::File { path: dir.join("Synced/a.jpg").to_string_lossy().to_string() }, "a.jpg", "JPEG", 3000, 2000, "");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
        let smart_dir = dir.join("smart");
        let path = crate::smart::sharded_file_path(&smart_dir, &p);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, crate::smart::encode(&lcc_scenes::demo_library()[0].render(160, 100), None).unwrap()).unwrap();
        s.media.smart_dir = Some(smart_dir);
        // the app's availability: answers from its cache, `None` for what it has not checked yet (never, here)
        s.media.availability.set_probe(Arc::new(|_| {
            std::thread::sleep(std::time::Duration::from_secs(30));
            false
        }));
        s.media.availability.run_in_background(Arc::new(|| {}));
        let r = s.thumb_job(p.id, THUMB_SIZES[0]).unwrap().run();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    }

    /// A synced photo that holds only a thumbnail (device sync's Thumbnails) renders from it like
    /// from a smart preview: before the app knows what is on disk (the render worker finds it beside
    /// where the smart preview would be), and once it knows (the thumbnail is the source); a smart
    /// preview, when there is one too, wins.
    #[test]
    fn a_photo_with_only_a_thumbnail_renders_from_it_and_a_smart_preview_wins() {
        let dir = std::env::temp_dir().join(format!("lcc-thumb-only-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = crate::Session::new();
        let p =
            Photo::new(PhotoId(1), Source::File { path: dir.join("Synced/a.jpg").to_string_lossy().to_string() }, "a.jpg", "JPEG", 3000, 2000, "");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
        s.media.smart_dir = Some(crate::smart::dir(&dir));
        s.media.thumb_dir = Some(crate::smart::thumb_dir(&dir));
        let thumb = crate::smart::sharded_file_path(&crate::smart::thumb_dir(&dir), &p);
        std::fs::create_dir_all(thumb.parent().unwrap()).unwrap();
        std::fs::write(&thumb, crate::smart::encode_as(&lcc_scenes::demo_library()[0].render(1500, 1000), None, &crate::smart::THUMB).unwrap())
            .unwrap();
        // known: the original and the smart preview are missing, the thumbnail is there (synchronous checks)
        match s.media.source_ref(&p, SourceLevel::Preview) {
            SourceRef::Smart { proxy, .. } => assert_eq!(proxy, Proxy::thumb(thumb.clone())),
            _ => panic!("the thumbnail is the source"),
        }
        assert_eq!(s.media.source_ref(&p, SourceLevel::Preview).load_source().unwrap().image.width, 512);
        // a smart preview too: it wins
        let smart = crate::smart::sharded_file_path(&crate::smart::dir(&dir), &p);
        std::fs::create_dir_all(smart.parent().unwrap()).unwrap();
        std::fs::write(&smart, crate::smart::encode(&lcc_scenes::demo_library()[0].render(160, 100), None).unwrap()).unwrap();
        s.media.availability = Default::default();
        match s.media.source_ref(&p, SourceLevel::Preview) {
            SourceRef::Smart { proxy, .. } => assert_eq!(proxy, Proxy::smart(smart.clone())),
            _ => panic!("the smart preview is the source"),
        }
        std::fs::remove_file(&smart).unwrap();
        // not known yet (the availability cache answers `None`): the worker's fallback finds the thumbnail
        let mut s2 = crate::Session::new();
        s2.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
        s2.media.smart_dir = Some(crate::smart::dir(&dir));
        s2.media.thumb_dir = Some(crate::smart::thumb_dir(&dir));
        s2.media.availability.set_probe(Arc::new(|_| {
            std::thread::sleep(std::time::Duration::from_secs(30));
            false
        }));
        s2.media.availability.run_in_background(Arc::new(|| {}));
        let r = s2.thumb_job(p.id, THUMB_SIZES[0]).unwrap().run();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
    }

    /// A grid thumbnail of a photo whose original is not here renders from its 2560 px smart preview decoded at the
    /// thumbnail level's size (DCT-scaled), never whole: the phone's grid decoded the whole preview as 3 x f32 a pixel
    /// (56 MB) for every 384 or 512 px thumbnail. Both ways the preview is found: known to be the source, and the
    /// render worker's fallback for an original not known to be missing. (A phone's: [`MediaCache::phone_thumbs`].)
    #[test]
    fn a_grid_thumbnail_decodes_a_smart_preview_at_thumbnail_size() {
        let dir = std::env::temp_dir().join(format!("lcc-thumb-smart-size-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p =
            Photo::new(PhotoId(1), Source::File { path: dir.join("Synced/a.jpg").to_string_lossy().to_string() }, "a.jpg", "JPEG", 4000, 3000, "");
        let smart = crate::smart::sharded_file_path(&crate::smart::dir(&dir), &p);
        std::fs::create_dir_all(smart.parent().unwrap()).unwrap();
        std::fs::write(&smart, crate::smart::encode(&lcc_scenes::demo_library()[0].render(2560, 1920), None).unwrap()).unwrap();
        // (and where the render worker's fallback looks while the sharded one is not known to be there)
        std::fs::copy(&smart, crate::smart::dir(&dir).join(crate::smart::file_name(&p))).unwrap();
        assert_eq!(crate::smart::load(&smart, StandIn::SmartPreview).unwrap().image.width, 2560, "the preview itself is 2560 px");
        let session = || {
            let mut s = crate::Session::new();
            s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
            s.media.smart_dir = Some(crate::smart::dir(&dir));
            s.media.phone_thumbs = true;
            s
        };
        for bucket in [256, 384, 512] {
            // known: the original is missing and the smart preview is the source
            let mut s = session();
            let job = s.thumb_job(p.id, bucket).unwrap();
            assert!(matches!(job.source, SourceRef::Smart { .. }), "the smart preview is the source");
            let r = job.run();
            assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
            let src = r.loaded.expect("the decoded source comes back (off a phone)");
            assert!(src.from_proxy());
            let long = src.image.width.max(src.image.height);
            assert!(long <= 2 * bucket && long <= SourceLevel::Thumb.max_edge(), "{bucket} px thumbnail decoded the preview at {long} px");
            assert_eq!(r.rendered.unwrap().image.width, bucket);
            // not known yet: the worker's fallback for the original finds the preview, at the same size
            let mut s = session();
            let _release = SlowProbe::install(&mut s);
            s.media.availability.run_in_background(Arc::new(|| {}));
            let job = s.thumb_job(p.id, bucket).unwrap();
            assert!(matches!(job.source, SourceRef::File { .. }), "the original is tried first");
            let r = job.run();
            assert!(r.rendered.is_ok(), "{:?}", r.rendered.err());
            let long = r.loaded.map(|s| s.image.width.max(s.image.height)).unwrap();
            assert!(long <= 2 * bucket && long <= SourceLevel::Thumb.max_edge(), "fallback: {bucket} px thumbnail decoded {long} px");
        }
        // a preview asked for whole (the loupe) is still the whole preview
        let mut s = session();
        assert_eq!(s.media.source_ref(&p, SourceLevel::Preview).load_source().unwrap().image.width, 2560);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A cell that needs a smaller thumbnail than the one stored for these settings is served from that one, fitted
    /// down, without decoding or rendering anything (the phone's grid rendered every photo again for want of the
    /// exact size). Another look stored larger does not serve it: the settings are in the key.
    #[test]
    fn a_stored_larger_thumbnail_of_the_same_look_serves_a_smaller_cell() {
        let mut s = crate::Session::with_demo();
        s.media.phone_thumbs = true;
        let id = s.active().unwrap();
        let r = s.thumb_job(id, 384).unwrap().run();
        assert!(r.loaded.is_some(), "the first thumbnail renders");
        let first = r.rendered.unwrap().image;
        assert_eq!(first.width.max(first.height), 384);
        let r = s.thumb_job(id, 256).unwrap().run();
        assert!(r.loaded.is_none(), "served from the stored 384 px thumbnail: nothing decoded");
        let img = r.rendered.unwrap().image;
        assert_eq!(img.width.max(img.height), 256, "fitted down to the cell's size");
        // a larger cell than what is stored renders
        assert!(s.thumb_job(id, 512).unwrap().run().loaded.is_some());
        // an edit: the stored 384 and 512 px thumbnails are another look and are not used
        s.execute("develop.set", &serde_json::json!({"values": {"light.exposure": 0.8}})).unwrap();
        assert!(s.thumb_job(id, 256).unwrap().run().loaded.is_some(), "an edited photo renders its own look");
    }

    /// A computer keeps its thumbnails as they were before the phone's rules ([`MediaCache::phone_thumbs`] off, its
    /// default off Android): a smart preview standing in for an offline original is decoded whole, both when it is
    /// known to be the source and as the render worker's fallback, and a cell renders its own size even when a larger
    /// thumbnail of the same look is stored.
    #[test]
    fn a_computers_grid_thumbnails_keep_the_desktop_rules() {
        assert_eq!(crate::Session::new().media.phone_thumbs, cfg!(target_os = "android"), "a phone's rules only on a phone");
        let dir = std::env::temp_dir().join(format!("lcc-thumb-smart-desktop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p =
            Photo::new(PhotoId(1), Source::File { path: dir.join("Synced/a.jpg").to_string_lossy().to_string() }, "a.jpg", "JPEG", 4000, 3000, "");
        let smart = crate::smart::sharded_file_path(&crate::smart::dir(&dir), &p);
        std::fs::create_dir_all(smart.parent().unwrap()).unwrap();
        std::fs::write(&smart, crate::smart::encode(&lcc_scenes::demo_library()[0].render(1600, 1200), None).unwrap()).unwrap();
        // (and where the render worker's fallback looks while the sharded one is not known to be there)
        std::fs::copy(&smart, crate::smart::dir(&dir).join(crate::smart::file_name(&p))).unwrap();
        let session = || {
            let mut s = crate::Session::new();
            s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
            s.media.smart_dir = Some(crate::smart::dir(&dir));
            s.media.phone_thumbs = false;
            s
        };
        let mut s = session();
        let job = s.thumb_job(p.id, 256).unwrap();
        assert!(matches!(job.source, SourceRef::Smart { max_edge: None, .. }), "the smart preview is the source, whole");
        let r = job.run();
        assert_eq!(r.loaded.expect("the decoded source").image.width, 1600, "decoded whole");
        let mut s = session();
        let _release = SlowProbe::install(&mut s);
        s.media.availability.run_in_background(Arc::new(|| {}));
        let job = s.thumb_job(p.id, 256).unwrap();
        assert!(matches!(job.source, SourceRef::File { fallback_fit: false, .. }), "the original is tried first");
        let r = job.run();
        assert_eq!(r.loaded.expect("the decoded source").image.width, 1600, "the fallback decoded whole");
        let _ = std::fs::remove_dir_all(&dir);
        // a stored 384 px thumbnail does not serve a 256 px cell: it renders
        let mut s = crate::Session::with_demo();
        s.media.phone_thumbs = false;
        let id = s.active().unwrap();
        assert!(s.thumb_job(id, 384).unwrap().run().loaded.is_some());
        let r = s.thumb_job(id, 256).unwrap().run();
        assert!(r.loaded.is_some(), "a computer renders the 256 px thumbnail afresh");
        let img = r.rendered.unwrap().image;
        assert_eq!(img.width.max(img.height), 256);
    }

    /// A photo edited since its last view (an Auto Sync edit, its thumbnail built with the edit)
    /// steps in with the edit, never with the picture from before it.
    #[test]
    fn a_step_shows_the_thumbnail_of_the_edit_before_the_view_from_before_it() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        // an edited photo (an as-shot picture never stands in for an edit at all) seen in the loupe: its
        // latest view has that look
        s.execute("develop.set", &serde_json::json!({"values": {"light.contrast": 10}})).unwrap();
        assert!(s.loupe_job(id, 800, 800, true).unwrap().run().rendered.is_ok());
        // edited since (a change small enough that the old view would pass as close to it)
        s.execute("develop.set", &serde_json::json!({"values": {"light.exposure": 0.8}})).unwrap();
        let want = s.placement_of(id, true).unwrap();
        let q = s.quick_view_job(id, 800, true).unwrap();
        let r = q.run();
        assert_eq!(r.quick, Some(QuickSource::Last), "no thumbnail of the edit yet: the view from before stands in");
        assert_ne!(r.placement.map(|p| p.look), Some(want.look));
        // its thumbnail with the edit is built: that is what the step shows
        assert!(s.thumb_job(id, THUMB_SIZES[THUMB_SIZES.len() - 1]).unwrap().run().rendered.is_ok());
        let r = s.quick_view_job(id, 800, true).unwrap().run();
        assert!(matches!(r.quick, Some(QuickSource::Small | QuickSource::Last)), "{:?}", r.quick);
        assert_eq!(r.placement.map(|p| p.look), Some(want.look), "the built thumbnail of the edit, not the view from before it");
        // and once a view of the edit is made, that
        assert!(s.loupe_job(id, 800, 800, true).unwrap().run().rendered.is_ok());
        let r = s.quick_view_job(id, 800, true).unwrap().run();
        assert!(matches!(r.quick, Some(QuickSource::Cached | QuickSource::Last)), "{:?}", r.quick);
        assert_eq!(r.placement.map(|p| p.look), Some(want.look));
    }

    /// With a display profile the loupe's histogram is the photo's, also while a diagnostic overlay (here the
    /// shadow-clipping view: almost all white) is drawn over it: the histogram is not taken from the overlaid image.
    #[test]
    fn a_diagnostic_overlay_leaves_the_photo_s_histogram_with_a_display_profile() {
        let display =
            Arc::new(crate::display::Display::from_bytes("p3.icc", &lcc_codecs::icc::write_named(lcc_codecs::NamedSpace::DisplayP3)).unwrap());
        let mean_luma = |h: &Histogram| h.luma.iter().enumerate().map(|(i, n)| i as f64 * *n as f64).sum::<f64>() / h.total.max(1) as f64;
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let photo = s.loupe_job(id, 1024, 1024, true).unwrap().with_display(Some(display.clone())).run().rendered.unwrap();
        let shown = s
            .loupe_job(id, 1024, 1024, true)
            .unwrap()
            .with_display(Some(display))
            .with_overlay(lcc_pipeline::Overlay::Clipping(Some(true)))
            .run()
            .rendered
            .unwrap();
        let overlay_alone = mean_luma(&Histogram::of_srgb8(&shown.image));
        let (p, o) = (mean_luma(&photo.histogram), mean_luma(&shown.histogram));
        assert!(overlay_alone > p + 40.0, "the overlay is much brighter than the photo ({overlay_alone} vs {p}): the test can tell them apart");
        // (the pre-overlay histogram reads the display's pixels as sRGB while the plain one converts them: close, not equal)
        assert!((o - p).abs() < 8.0, "the histogram under the overlay is the photo's: mean luma {o} vs {p}, the overlay's would be {overlay_alone}");
    }

    /// A loupe job with a display fit returns its image shrunk to the drawn size, aspect kept;
    /// a draft, and a render no larger than the drawn size, are left as rendered.
    #[test]
    fn a_display_fit_shrinks_the_loupe_render_to_the_drawn_size() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let plain = s.loupe_job(id, 1024, 1024, true).unwrap().run().rendered.unwrap().image;
        let long = plain.width.max(plain.height);
        assert!(long >= 600, "the demo renders at least 600 px at 1024: {long}");
        let fitted = s.loupe_job(id, 1024, 1024, true).unwrap().with_display_fit(400, 400).run().rendered.unwrap().image;
        assert_eq!(fitted.width.max(fitted.height), 400, "{}x{}", fitted.width, fitted.height);
        let aspect = |i: &Rgba8| i.width as f32 / i.height as f32;
        assert!((aspect(&fitted) - aspect(&plain)).abs() < 0.02, "aspect kept");
        let draft = s.loupe_job(id, 1024, 1024, true).unwrap().draft().with_display_fit(400, 400).run().rendered.unwrap().image;
        assert_eq!(draft.width.max(draft.height), long, "a draft is not shrunk");
        let same = s.loupe_job(id, 1024, 1024, true).unwrap().with_display_fit(plain.width, plain.height).run().rendered.unwrap().image;
        assert_eq!((same.width, same.height), (plain.width, plain.height), "no larger than drawn: left as rendered");
        let a = s.loupe_job(id, 1024, 1024, true).unwrap();
        let b = s.loupe_job(id, 1024, 1024, true).unwrap().with_display_fit(400, 400);
        assert_ne!(a.key, b.key, "the fit is part of the result key");
        // the photo's view preview keeps the render, not the drawn size (on the GPU the fit is
        // made there, and the full image read back too for it)
        let job = s.loupe_job(id, 1024, 1024, true).unwrap().with_display_fit(400, 400);
        let (cache, key) = job.view_cache.as_ref().expect("a loupe job keeps the view preview").asking();
        let shown = job.run().rendered.unwrap().image;
        assert_eq!(shown.width.max(shown.height), 400);
        let kept = cache.get_in_memory(key).expect("the view preview is cached");
        assert_eq!((kept.width, kept.height), (plain.width, plain.height), "the view preview is the full render");
        // a drag's update may cache its drawn size instead: the same render, so the same key (the
        // release finds the drag's last render)
        let at_rest = s.loupe_job(id, 1024, 1024, true).unwrap().with_display_fit(400, 400);
        assert_eq!(at_rest.clone().with_drawn_view_cache().key, at_rest.key);
    }

    // Given a photo whose kept view render (a built preview) is smaller than the loupe asks for at
    // rest (at least the 2560 px preview level) but as big as the loupe draws it, when the loupe asks
    // for it, then the kept picture, shrunk to the drawn size, is the result: nothing is rendered
    #[test]
    fn the_loupe_at_rest_uses_a_kept_view_as_big_as_it_is_drawn() {
        let _keys = crate::sensor_maps::keep_generation();
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let built = s.loupe_job(id, 640, 640, true).unwrap();
        let (cache, key) = built.view_cache.as_ref().expect("a loupe job keeps the view preview").asking();
        let kept = built.run().rendered.unwrap().image;
        let t0 = std::time::Instant::now();
        while cache.get_in_memory(key).is_none() && t0.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (kw, kh) = (kept.width, kept.height);
        // at rest: a bigger render box, drawn smaller than the kept picture
        let at_rest = s.loupe_job(id, 2560, 2560, true).unwrap().with_display_fit(kw * 3 / 4, kh * 3 / 4);
        let shown = at_rest.cached_view().expect("the kept picture serves the drawn size");
        assert!(shown.width <= kw * 3 / 4 && shown.height <= kh * 3 / 4, "shrunk to the drawn size: {}x{}", shown.width, shown.height);
        let r = s.loupe_job(id, 2560, 2560, true).unwrap().with_display_fit(kw * 3 / 4, kh * 3 / 4).run();
        assert!(r.loaded.is_none(), "nothing decoded or rendered");
        // drawn bigger than the kept picture: rendered
        assert!(s.loupe_job(id, 2560, 2560, true).unwrap().with_display_fit(kw * 2, kh * 2).cached_view().is_none());
        // with no drawn size, the asked-for size decides, as before
        assert!(s.loupe_job(id, 2560, 2560, true).unwrap().cached_view().is_none() || kw.max(kh) >= 2560);
    }

    // Given a photo whose view render is kept and a monitor profile in use, when the loupe asks for
    // it again (the next step of a culling pass back onto it, or onto a built preview), then the kept
    // sRGB picture is the result, not a new render of the raw: the frontend converts it for the
    // monitor as it does every cached picture
    #[test]
    fn the_loupe_uses_a_kept_view_render_on_a_profiled_monitor() {
        let _keys = crate::sensor_maps::keep_generation();
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let monitor =
            Arc::new(crate::display::Display::from_bytes("p3.icc", &lcc_codecs::icc::write_named(lcc_codecs::NamedSpace::DisplayP3)).unwrap());
        let job = s.loupe_job(id, 1024, 1024, true).unwrap().with_display(Some(monitor.clone()));
        let (cache, key) = job.view_cache.as_ref().expect("a loupe job keeps the view preview").asking();
        let first = job.run();
        assert_eq!(first.display, Some(monitor.id()), "the first visit renders for the monitor");
        let t0 = std::time::Instant::now();
        while cache.get_in_memory(key).is_none() && t0.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let again = s.loupe_job(id, 1024, 1024, true).unwrap().with_display(Some(monitor.clone()));
        assert!(again.cached_view().is_some(), "the kept render serves the profiled loupe");
        let mut shown = again.run();
        assert!(shown.loaded.is_none(), "nothing was decoded or rendered");
        assert_eq!(shown.display, None, "the kept picture is sRGB");
        crate::display::present(&mut shown, &monitor);
        assert_eq!(shown.display, Some(monitor.id()), "and the frontend makes it the monitor's");
        let (a, b) = (first.rendered.unwrap(), shown.rendered.unwrap());
        assert_eq!((a.image.width, a.image.height), (b.image.width, b.image.height));
        assert_eq!(b.histogram.total, a.histogram.total, "the histogram is the whole picture's, as the render's");
    }

    // Given a photo whose view render is kept, when the loupe asks for it again, then the job says
    // its picture is ready (so the frontend runs it on the fast lane), and not for a size the kept
    // render is too small for, a draft, or a photo with nothing kept.
    #[test]
    fn a_loupe_job_with_its_picture_kept_says_it_is_ready() {
        let _keys = crate::sensor_maps::keep_generation();
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let job = s.loupe_job(id, 1024, 1024, true).unwrap();
        assert!(!job.cached_view_ready(), "nothing kept yet");
        let (cache, key) = job.view_cache.as_ref().expect("a loupe job keeps the view preview").asking();
        let _ = job.run();
        let t0 = std::time::Instant::now();
        while cache.get_in_memory(key).is_none() && t0.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(s.loupe_job(id, 1024, 1024, true).unwrap().cached_view_ready(), "the kept render is ready");
        assert!(s.loupe_job(id, 512, 512, true).unwrap().cached_view_ready(), "also for a smaller size");
        assert!(!s.loupe_job(id, 512, 512, true).unwrap().draft().cached_view_ready(), "a draft renders");
        assert!(!s.loupe_job(id, 8192, 8192, true).unwrap().cached_view_ready(), "a size the kept render is too small for renders");
    }

    // Given a photo whose view render of these settings is kept (a built preview, an earlier
    // visit), when the loupe asks for it at that size or smaller, then it is the kept picture,
    // fitted, with no render; a larger size, a draft or other settings render
    #[test]
    fn the_loupe_uses_a_kept_view_render_at_least_as_big() {
        let _keys = crate::sensor_maps::keep_generation();
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let job = s.loupe_job(id, 1024, 1024, true).unwrap();
        let (cache, key) = job.view_cache.as_ref().expect("a loupe job keeps the view preview").asking();
        let plain = job.run().rendered.unwrap().image;
        let t0 = std::time::Instant::now();
        while cache.get_in_memory(key).is_none() && t0.elapsed() < std::time::Duration::from_secs(10) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let same = s.loupe_job(id, 1024, 1024, true).unwrap();
        assert!(same.cached_view().is_some(), "the kept render serves the same size");
        assert_eq!(same.run().rendered.unwrap().image.data, plain.data);
        let small = s.loupe_job(id, 512, 512, true).unwrap().cached_view().expect("and a smaller one");
        assert!(small.width.max(small.height) <= 512);
        assert!(s.loupe_job(id, 2048, 2048, true).unwrap().cached_view().is_none() || plain.width.max(plain.height) >= 2048, "a larger view renders");
        assert!(s.loupe_job(id, 512, 512, true).unwrap().draft().cached_view().is_none(), "a draft renders");
        s.execute("develop.set", &serde_json::json!({"values": {"light.exposure": 1.0}})).unwrap();
        assert!(s.loupe_job(id, 512, 512, true).unwrap().cached_view().is_none(), "other settings render");
        // the default disk budget makes room for every photo's previews, from a floor
        assert_eq!(default_disk_cache_bytes(0), DISK_CACHE_BYTES);
        assert!(default_disk_cache_bytes(50_000) > DISK_CACHE_BYTES && default_disk_cache_bytes(usize::MAX) == u64::MAX);
        // the automatic size: a share of the drive, from 20 GB, never the drive's last 10 GB
        assert_eq!(automatic_disk_cache_bytes(10, None, 0), AUTO_DISK_CACHE_MIN);
        assert_eq!(automatic_disk_cache_bytes(10, Some(1000 << 30), 0), 150 << 30);
        assert!(automatic_disk_cache_bytes(10, Some(12 << 30), 0) <= 6 << 30, "a nearly full drive keeps room");
        // nearly full: the 20 GB minimum (and the 2 GB floor) give way to half of what is free,
        // plus what the cache already holds
        for (free, used) in [(5u64 << 30, 0u64), (1 << 30, 0), (3 << 30, 1 << 30), (0, 0), (100 << 20, 50 << 20)] {
            for photos in [0, 10, 100_000] {
                let auto = automatic_disk_cache_bytes(photos, Some(free), used);
                assert!(auto <= used + free / 2, "{photos} photos, {free} free, {used} used: {auto}");
            }
        }
        assert!(automatic_disk_cache_bytes(10, Some(5 << 30), 0) <= (5 << 30) / 2);
        for (n, free, used) in [(usize::MAX, Some(u64::MAX), u64::MAX), (0, Some(0), 0), (1, Some(1), 1)] {
            let _ = automatic_disk_cache_bytes(n, free, used);
        }
        // hostile sizes
        assert!(fit_cached(&plain, 0, 10).is_none() && fit_cached(&Rgba8::new(0, 0), 10, 10).is_none());
    }

    #[test]
    fn renders_know_the_original_size_whichever_level_they_come_from() {
        // issue #960: noise reduction works in the original's pixels, so a grid cell drawn from the
        // 512-px thumbnail level denoises like a scaled-down export
        let p = Photo::new(PhotoId(1), Source::File { path: "/photos/a.ARW".into() }, "a.ARW", "ARW", 6000, 4000, "");
        assert_eq!(source_info(&p).native_long, Some(6000));
        let decoded = SourceInfo { raw: true, as_shot_temp: 4800.0, ..Default::default() };
        let thumb = DecodedSource::new(Arc::new(Rgb32f::new(8, 8)), Some(decoded.clone()));
        let info = thumb.info_or(source_info(&p));
        assert_eq!(info, SourceInfo { native_long: Some(6000), identity: source_identity(&p), ..decoded }, "the decoder's facts, the catalog's size");
        assert_eq!(info.identity.map(|i| i.size), Some([6000, 4000]), "which photo, at every size");
        let unknown = Photo::new(PhotoId(2), Source::File { path: "/photos/b.jpg".into() }, "b.jpg", "JPEG", 0, 0, "");
        assert_eq!(source_info(&unknown).native_long, None);
        assert_eq!(source_info(&Photo::new(PhotoId(3), Source::Demo { scene: 0 }, "d", "ARW", 600, 400, "")).native_long, None);
    }

    #[test]
    fn denoise_mix_is_reserved_before_the_source_enters_the_cache() {
        let mut plain = Rgb32f::new(8, 8);
        plain.data.fill([1.0; 3]);
        let mut source = DecodedSource::new(Arc::new(plain), None);
        source.denoised = Some(Arc::new(Twin::new(Arc::new(Rgb32f::new(8, 8)))));
        let reserved = source.bytes();
        assert!(reserved >= 3 * 8 * 8 * 12);
        assert_eq!(source.image_for(0.5).data[0], [0.5; 3]);
        assert_eq!(source.bytes(), reserved, "creating a mix cannot evade the LRU's recorded cost");
        let _ = source.image_for(0.25);
        assert_eq!(source.bytes(), reserved, "changing Amount replaces the reserved mix");
    }

    #[test]
    fn hidden_grading_wheels_render_neutral_without_touching_the_photo() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        s.execute("develop.set", &serde_json::json!({"values": {"grading.shadows.sat": 60, "grading.highlights.sat": 40}})).unwrap();
        let job = s.loupe_job(id, 64, 64, true).unwrap();
        let same = job.clone().with_hidden_grading([false; 3]);
        assert_eq!(same.key, job.key, "nothing hidden: the job is unchanged");
        assert!(same.view_cache.is_some());
        let hidden = job.clone().with_hidden_grading([true, false, false]);
        assert_eq!(hidden.settings.grading.shadows.sat, 0.0);
        assert_eq!(hidden.settings.grading.highlights.sat, 40.0);
        assert_ne!(hidden.key, job.key, "a hidden wheel gets its own result key");
        assert!(hidden.view_cache.is_none() && hidden.cache.is_none(), "never cached as the photo's preview");
        assert_eq!(s.catalog.photo(id).unwrap().develop.grading.shadows.sat, 60.0, "the edit is untouched");
    }

    #[test]
    fn decoder_info_survives_render_jobs_cache_and_eviction() {
        let tone = lcc_pipeline::tone::CameraTone::new(std::array::from_fn(|i| {
            let x = 0.01 * (i + 1) as f32;
            [x, (x * 2.0).min(0.9)]
        }))
        .unwrap();
        let info = SourceInfo { raw: true, relative_wb: true, camera_tone: Some(tone), ..Default::default() };
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let mut job = s.render_job(id, 64, 64, false, true).unwrap();
        let loaded_info = info.clone();
        job.source = SourceRef::File {
            path: "synthetic.arw".into(),
            content: job.source_key().unwrap(),
            max_edge: 64,
            loader: Some(Arc::new(move |_, _, _| {
                let mut image = Rgb32f::new(64, 64);
                image.data.fill([0.1; 3]);
                Ok((image, loaded_info.clone()))
            })),
            fallback: None,
            fallback_fit: false,
            denoise: None,
            // (the photo's own options, as `source_ref` makes them: a source decoded with other options is not served again)
            options: LoadOptions::for_photo(s.catalog.photo(id).unwrap()),
            reduced: None,
            in_memory: None,
        };
        job.info = SourceInfo::default(); // Header facts cannot override decoder facts.
        job.settings = Arc::new(DevelopSettings::default());
        let r = job.clone().run();
        assert_eq!(r.loaded.as_ref().unwrap().info.as_ref(), Some(&info));
        let expected = lcc_pipeline::render(&r.loaded.as_ref().unwrap().image, &info, &job.settings, &job.request);
        assert_eq!(r.rendered.as_ref().unwrap().image.data, expected.image.data);
        s.accept(&r);
        job.source = s.media.source_ref(s.catalog.photo(id).unwrap(), job.level);
        let again = job.run();
        assert!(again.loaded.is_none());
        assert_eq!(r.rendered.unwrap().image.data, again.rendered.unwrap().image.data);
        s.media.forget(id);
        assert!(s.media.get_source(id, r.level).is_none());
    }

    /// A replaced render's plain source is not kept once the photo's denoised picture is ready: the
    /// photo's next render must load the pair, not develop the plain picture (review of upstream PR #3569).
    #[test]
    fn a_replaced_renders_plain_source_is_not_kept_once_the_denoised_picture_is_ready() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let mut job = s.render_job(id, 64, 64, false, true).unwrap();
        job.source = SourceRef::File {
            path: "synthetic.arw".into(),
            content: job.source_key().unwrap(),
            max_edge: 64,
            loader: Some(Arc::new(|_, _, _| Ok((Rgb32f::new(64, 64), SourceInfo::default())))),
            fallback: None,
            fallback_fit: false,
            denoise: None,
            options: Default::default(),
            reduced: None,
            in_memory: None,
        };
        let r = job.run();
        assert!(r.loaded.as_ref().is_some_and(|src| src.denoised.is_none()));
        // the denoised picture became ready while the render ran
        let pair: PairLoader = Arc::new(|_, _, _, _| Err("not read in this test".into()));
        s.media.denoise.loader = Some(pair);
        s.media.denoise.set(id, DenoiseSpec { product: "denoised.bin".into(), key: "k".into(), ..Default::default() });
        s.media.forget(id);
        s.accept_replaced(&r);
        assert!(!s.media.has_source(id, r.level), "the plain source is not kept");
        // without a denoised picture it is kept, as before
        s.media.denoise.remove(id);
        s.accept_replaced(&r);
        assert!(s.media.has_source(id, r.level));
    }

    /// A replaced render whose denoised picture came from an older product (the denoise was redone while it ran) is
    /// not kept: later renders would show the old picture (review of upstream PR #3569). One from the current
    /// product is.
    #[test]
    fn a_replaced_renders_source_from_an_older_denoise_is_not_kept() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let pair: PairLoader = Arc::new(|_, _, _, _| Ok((Rgb32f::new(64, 64), Some(Rgb32f::new(64, 64)), SourceInfo::default())));
        s.media.denoise.loader = Some(pair.clone());
        let spec = |key: &str| DenoiseSpec { product: format!("{key}.bin").into(), key: key.into(), ..Default::default() };
        let mut job = s.render_job(id, 64, 64, false, true).unwrap();
        job.source = SourceRef::File {
            path: "synthetic-twin.arw".into(),
            content: job.source_key().unwrap(),
            max_edge: 64,
            loader: Some(Arc::new(|_, _, _| Ok((Rgb32f::new(64, 64), SourceInfo::default())))),
            fallback: None,
            fallback_fit: false,
            denoise: Some((spec("old"), pair)),
            options: Default::default(),
            reduced: None,
            in_memory: None,
        };
        let r = job.run();
        assert!(r.loaded.as_ref().is_some_and(|src| src.denoised.as_ref().is_some_and(|t| t.key.as_deref() == Some("old"))));
        // the denoise was redone while the render ran
        s.media.denoise.set(id, spec("new"));
        s.media.forget(id);
        s.accept_replaced(&r);
        assert!(!s.media.has_source(id, r.level), "the old product's picture is not kept");
        // the same product: kept
        s.media.denoise.set(id, spec("old"));
        s.accept_replaced(&r);
        assert!(s.media.has_source(id, r.level));
    }

    /// A decode is shared only with jobs for the same file content: after the photo's file changed (a new content
    /// key), a decode of the old file that is still held is not taken (review of upstream PR #3569).
    #[test]
    fn a_decode_is_shared_only_with_jobs_for_the_same_file_content() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let decodes = Arc::new(AtomicUsize::new(0));
        let d = decodes.clone();
        // (one loader for all three jobs: the share key names it by address)
        let loader: FileLoader = Arc::new(move |_, _, _| {
            d.fetch_add(1, Ordering::SeqCst);
            Ok((Rgb32f::new(64, 64), SourceInfo::default()))
        });
        let mut job = |content: u128| {
            let mut job = s.render_job(id, 64, 64, false, true).unwrap();
            job.source = SourceRef::File {
                path: "synthetic-content-key.arw".into(),
                // (the content the reference carries is what the decode is named for)
                content: Hash128(content),
                max_edge: 64,
                loader: Some(loader.clone()),
                fallback: None,
                fallback_fit: false,
                denoise: None,
                options: Default::default(),
                reduced: None,
                in_memory: None,
            };
            job
        };
        let (a, same, changed) = (job(1), job(1), job(2));
        let first = a.run();
        assert_eq!(decodes.load(Ordering::SeqCst), 1);
        let again = same.run();
        assert_eq!(decodes.load(Ordering::SeqCst), 1, "the same content takes the held decode");
        let other = changed.run();
        assert_eq!(decodes.load(Ordering::SeqCst), 2, "a changed file is decoded again");
        drop((first, again, other));
    }

    /// Issue #730: an ILCE-7M3 ARW from an older catalog (white balance relative to the as-shot look, 6500 / 0 as
    /// its as-shot white, a Custom value on that scale) renders pixel for pixel as it did once the camera's matrices
    /// give it a Kelvin scale; the decode teaches the catalog the real as-shot white (bookkeeping, not an undo step),
    /// and the panel then reads As Shot in Kelvin while the stored settings keep their look.
    #[test]
    fn old_relative_white_balance_on_a_kelvin_camera_keeps_its_look_and_learns_the_as_shot_white() {
        // a fitted-look camera with measured matrices: no calibration (#1670 bundles one) or `.dcp` installed
        let _profiles = crate::camera_profiles::NoInstalledProfiles::hold();
        use lcc_develop::{WbMode, WbScale};
        let mut s = crate::Session::new();
        let id = s.catalog.alloc_photo_id();
        let mut p = Photo::new(id, Source::File { path: "/photos/DSC00001.ARW".into() }, "DSC00001.ARW", "ARW", 64, 64, "2026-01-01T00:00:00");
        p.kind = MediaKind::Raw;
        p.meta.camera = "SONY ILCE-7M3".into();
        p.as_shot_wb = Some((6500.0, 0.0));
        let mut d = lcc_develop::DevelopSettings::for_raw(6500.0, 0.0);
        (d.wb.mode, d.wb.temp, d.wb.tint) = (WbMode::Custom, 5800.0, 3.0);
        assert_eq!(d.wb.scale, WbScale::Legacy);
        p.develop = Arc::new(d.clone());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
        s.selection.ids = vec![id];
        s.selection.active = Some(id);
        // the catalog's view of the source before the file is read: Kelvin scale, as-shot white not yet known
        let header = s.source_info(id);
        assert!(header.raw && !header.relative_wb && header.legacy_relative_wb);
        assert_eq!((header.as_shot_temp, header.as_shot_tint), (6500.0, 0.0));
        // the decode: what `files::load_bytes` reports for this camera (the as-shot white through its matrices)
        let decoded = SourceInfo { raw: true, legacy_relative_wb: true, as_shot_temp: 4986.0, as_shot_tint: -2.0, ..Default::default() };
        let mut pixels = Rgb32f::new(64, 64);
        for (i, px) in pixels.data.iter_mut().enumerate() {
            let v = (i % 64) as f32 / 64.0;
            *px = [0.05 + 0.6 * v, 0.04 + 0.4 * v, 0.03 + 0.3 * v];
        }
        let mut job = s.render_job(id, 64, 64, false, true).unwrap();
        let (loaded_info, loaded_pixels) = (decoded.clone(), pixels.clone());
        job.source = SourceRef::File {
            path: "/photos/DSC00001.ARW".into(),
            content: job.source_key().unwrap(),
            max_edge: 64,
            loader: Some(Arc::new(move |_, _, _| Ok((loaded_pixels.clone(), loaded_info.clone())))),
            fallback: None,
            fallback_fit: false,
            denoise: None,
            options: LoadOptions::of(&d),
            reduced: None,
            in_memory: None,
        };
        let undo_before = s.undo.len();
        let request = job.request;
        let r = job.run();
        let new = r.rendered.as_ref().unwrap().image.data.clone();
        // the old pipeline: the same settings against the relative-scale source facts of an older build
        let old_info = SourceInfo { raw: true, relative_wb: true, as_shot_temp: 6500.0, as_shot_tint: 0.0, ..Default::default() };
        let old = lcc_pipeline::render(&pixels, &old_info, &d, &request).image.data;
        // the two paths reach the pipeline at different scales; colour NR blurs before it divides the scale out,
        // so float rounding may move a channel by one 8-bit level, never more
        assert_eq!(new.len(), old.len());
        let worst = new.iter().zip(&old).flat_map(|(a, b)| a.iter().zip(b).map(|(x, y)| x.abs_diff(*y))).max().unwrap_or(0);
        assert!(worst <= 1, "the look of an existing edit changed (by {worst} levels)");
        assert_ne!(new, lcc_pipeline::render(&pixels, &decoded, &lcc_develop::DevelopSettings::for_raw(4986.0, -2.0), &request).image.data);
        // accepting the result records the as-shot white, journaled but not undoable, and the settings are untouched
        s.accept(&r);
        let p = s.catalog.photo(id).unwrap();
        assert_eq!(p.as_shot_wb, Some((4986.0, -2.0)));
        assert_eq!(*p.develop, d);
        assert_eq!(s.undo.len(), undo_before);
        assert!(s.pending_log.iter().any(|op| matches!(op, Op::SetAsShotWb { id: i, wb: Some((4986.0, -2.0)) } if *i == id)));
        assert!(!p.is_edited() || p.develop.wb.mode == WbMode::Custom);
        // the panel reads the white balance in effect in Kelvin: the value the relative edit renders as
        let info = s.source_info(id);
        assert_eq!((info.as_shot_temp, info.as_shot_tint), (4986.0, -2.0));
        let shown = lcc_pipeline::local::effective_wb(&info, &d);
        assert_eq!(shown, lcc_pipeline::local::legacy_to_kelvin(5800.0, 3.0, (4986.0, -2.0)));
        assert!(shown.0 < 4986.0 && shown.0 > 4000.0, "{shown:?}");
        // accepting again changes nothing more
        let log = s.pending_log.len();
        s.accept(&r);
        assert_eq!(s.pending_log.len(), log);
        // a catalog-only (proxy) render of the same settings before the decode gave the same pixels too
        let proxy = lcc_pipeline::render(&pixels, &header, &d, &request).image.data;
        assert_eq!(proxy, old, "a smart preview of an existing edit changed");
    }

    #[test]
    fn budget_evicts_least_recently_used_across_caches() {
        let img = |w: usize| Arc::new(Rgb32f::new(w, w));
        let mut m = MediaCache::default();
        let mb = 1 << 20;
        m.set_budget(30 * mb);
        // 3 previews of 12 MB (1000² × 12 B) don't fit 30 MB: the least recently used goes
        m.insert(PhotoId(1), SourceLevel::Preview, img(1000));
        m.insert(PhotoId(2), SourceLevel::Preview, img(1000));
        assert!(m.get(PhotoId(1), SourceLevel::Preview).is_some()); // 1 is now more recent than 2
        m.insert(PhotoId(3), SourceLevel::Preview, img(1000));
        assert!(m.get(PhotoId(2), SourceLevel::Preview).is_none());
        assert!(m.get(PhotoId(1), SourceLevel::Preview).is_some() && m.get(PhotoId(3), SourceLevel::Preview).is_some());
        // a thumbnail source and a rendered preview compete in the same budget
        m.insert(PhotoId(4), SourceLevel::Thumb, img(500));
        m.rendered.put(Hash128(7), Arc::new(lcc_raster::Rgba8::new(1000, 1000)));
        assert!(m.held() <= 30 * mb, "{}", m.held());
        // the newest preview (the one on screen) is never evicted, even alone over budget
        m.set_budget(mb);
        assert!(m.get(PhotoId(3), SourceLevel::Preview).is_some());
        assert_eq!(m.usage().1.count, 1);
        assert_eq!(m.usage().0.count, 0);
        assert_eq!(m.rendered.mem_usage().0, 0);
    }

    // Given Compare zoomed to 1:1 (two photos' originals), both stay decoded; back to one view,
    // the least recently used goes, and the budget still evicts them like any source
    #[test]
    fn full_size_originals_are_kept_up_to_the_capacity() {
        let img = |w: usize| Arc::new(Rgb32f::new(w, w));
        let mut m = MediaCache::default();
        let mb = 1 << 20;
        m.set_budget(100 * mb);
        m.insert(PhotoId(1), SourceLevel::Full, img(1000));
        m.insert(PhotoId(2), SourceLevel::Full, img(1000));
        assert!(!m.has_source(PhotoId(1), SourceLevel::Full), "one original by default");
        m.set_full_capacity(2);
        m.insert(PhotoId(1), SourceLevel::Full, img(1000));
        assert!(m.has_source(PhotoId(1), SourceLevel::Full) && m.has_source(PhotoId(2), SourceLevel::Full));
        assert_eq!(m.usage().2.count, 2);
        // re-inserting a held photo replaces it instead of taking a second place
        m.insert(PhotoId(2), SourceLevel::Full, img(1000));
        assert_eq!(m.usage().2.count, 2);
        // 1 is the least recently used now
        m.set_full_capacity(1);
        assert!(!m.has_source(PhotoId(1), SourceLevel::Full) && m.has_source(PhotoId(2), SourceLevel::Full));
        m.set_full_capacity(0);
        assert_eq!(m.usage().2.count, 1, "never less than one");
        m.set_full_capacity(2);
        m.insert(PhotoId(3), SourceLevel::Full, img(1000));
        m.set_budget(15 * mb);
        assert_eq!(m.usage().2.count, 1, "the budget evicts the older original");
        assert!(m.has_source(PhotoId(3), SourceLevel::Full));
    }

    // Given the on-screen original alone over the budget, the photo's other sources and its neighbour's stay
    // (counted, it evicted them all: each edit decoded the raw again for the thumbnail and the whole-frame render)
    #[test]
    fn the_on_screen_original_does_not_evict_the_other_sources() {
        let img = |w: usize| Arc::new(Rgb32f::new(w, w));
        let mut m = MediaCache::default();
        let mb = 1 << 20;
        m.set_budget(20 * mb);
        m.set_on_screen(Some(PhotoId(1)));
        m.insert(PhotoId(1), SourceLevel::Preview, img(500));
        m.insert(PhotoId(1), SourceLevel::Thumb, img(200));
        m.insert(PhotoId(1), SourceLevel::Full, img(1500)); // 27 MB
        m.insert(PhotoId(2), SourceLevel::Preview, img(500)); // a prefetched neighbour
        for (id, level) in [(1, SourceLevel::Preview), (1, SourceLevel::Thumb), (1, SourceLevel::Full), (2, SourceLevel::Preview)] {
            assert!(m.has_source(PhotoId(id), level), "{id} {level:?}");
        }
    }

    // A 64 MP original (797 MB as linear float) is bigger than the default cache share (768 MiB):
    // evicted on insert, every pan of a zoomed view decoded the raw again. The original of the photo
    // on screen stays, whatever is decoded after it (prefetched neighbours), until another is shown.
    #[test]
    fn the_original_on_screen_stays_even_over_budget() {
        let img = |w: usize| Arc::new(Rgb32f::new(w, w));
        let mut m = MediaCache::default();
        let mb = 1 << 20;
        m.set_budget(20 * mb);
        m.set_on_screen(Some(PhotoId(1)));
        m.insert(PhotoId(1), SourceLevel::Preview, img(500));
        m.insert(PhotoId(1), SourceLevel::Full, img(1500)); // 27 MB
        assert!(m.has_source(PhotoId(1), SourceLevel::Full));
        m.insert(PhotoId(2), SourceLevel::Preview, img(500)); // a prefetched neighbour
        m.insert(PhotoId(3), SourceLevel::Thumb, img(100));
        assert!(m.has_source(PhotoId(1), SourceLevel::Full));
        m.set_on_screen(Some(PhotoId(2)));
        assert!(!m.has_source(PhotoId(1), SourceLevel::Full));
        assert!(m.held() <= 20 * mb, "{}", m.held());
    }

    #[test]
    fn work_gate_waits_for_room() {
        use crate::memory::WorkGate;
        let g = Arc::new(WorkGate::new(100));
        let a = g.acquire(80);
        // more than fits waits until `a` is released; urgent work never waits
        let urgent = g.acquire_urgent(500);
        assert_eq!(g.usage().0, 580);
        drop(urgent);
        let g2 = g.clone();
        let t = std::thread::spawn(move || {
            let _b = g2.acquire(50);
            g2.usage().0
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(g.usage().0, 80, "the second holder is still waiting");
        drop(a);
        assert_eq!(t.join().unwrap(), 50);
        assert_eq!(g.usage().0, 0);
        // a single holder may exceed the limit
        drop(g.acquire(1000));
    }

    /// Issue #2576: work weighed with saturating maths can ask for `usize::MAX` bytes. Adding to
    /// that overflowed (a panic with the gate's mutex held in a debug build, a wrapped count that
    /// let everything in for a release one). The count is now exact past `usize::MAX`: later work
    /// waits, whichever permit is released first, and even on a gate whose limit is `usize::MAX`.
    #[test]
    fn work_gate_counts_past_usize_max_instead_of_overflowing() {
        use crate::memory::WorkGate;
        // a holder of one byte, on its own thread; still waiting 50 ms later
        let waiting = |g: &Arc<WorkGate>| {
            let g2 = g.clone();
            let t = std::thread::spawn(move || {
                let _b = g2.acquire(1);
                g2.usage().0
            });
            std::thread::sleep(std::time::Duration::from_millis(50));
            assert!(!t.is_finished(), "the next holder waits");
            t
        };

        // the huge permit released first: the urgent one is still counted
        let g = Arc::new(WorkGate::new(100));
        let huge = g.acquire(usize::MAX);
        let urgent = g.acquire_urgent(101);
        assert_eq!(g.usage().0, usize::MAX, "reported saturated");
        drop(huge);
        assert_eq!(g.usage().0, 101);
        let t = waiting(&g);
        drop(urgent);
        assert_eq!(t.join().unwrap(), 1);
        assert_eq!(g.usage().0, 0);

        // the urgent permit released first
        let huge = g.acquire(usize::MAX);
        drop(g.acquire_urgent(1));
        assert_eq!(g.usage().0, usize::MAX);
        let t = waiting(&g);
        drop(huge);
        assert_eq!(t.join().unwrap(), 1);
        assert_eq!(g.usage().0, 0);

        // a gate without a practical limit is still full when it holds usize::MAX
        let g = Arc::new(WorkGate::new(usize::MAX));
        let huge = g.acquire(usize::MAX);
        let t = waiting(&g);
        drop(huge);
        assert_eq!(t.join().unwrap(), 1);
    }

    /// Where each source level starts and stops, with the numbers written out (not the constants): an output up to 520
    /// px is cut from the 512 px thumbnail source (513..=520 upscaled from it), up to 2560 from the preview.
    #[test]
    fn thumb_level_boundaries_are_pinned() {
        for (edge, level) in [
            (0, SourceLevel::Thumb),
            (512, SourceLevel::Thumb),
            (513, SourceLevel::Thumb),
            (520, SourceLevel::Thumb),
            (521, SourceLevel::Preview),
            (2560, SourceLevel::Preview),
            (2561, SourceLevel::Full),
            (usize::MAX, SourceLevel::Full),
        ] {
            assert_eq!(SourceLevel::for_size(edge), level, "for_size({edge})");
        }
        assert_eq!(SourceLevel::Thumb.max_edge(), 512);
        assert_eq!(SourceLevel::Preview.max_edge(), 2560);
        assert_eq!(SourceLevel::Full.max_edge(), usize::MAX);
        // the thumbnail source is the largest bucket, so the largest bucket serves from it
        assert_eq!(THUMB_SIZES.last().copied(), Some(SourceLevel::Thumb.max_edge()));
        for (edge, bucket) in
            [(0, 128), (128, 128), (129, 256), (256, 256), (257, 384), (384, 384), (385, 512), (512, 512), (513, 512), (usize::MAX, 512)]
        {
            assert_eq!(thumb_bucket(edge), bucket, "thumb_bucket({edge})");
        }
    }

    #[test]
    fn levels_cover_sizes_and_large_exports_use_the_original() {
        assert_eq!(SourceLevel::for_size(256), SourceLevel::Thumb);
        assert_eq!(SourceLevel::for_size(2560), SourceLevel::Preview);
        assert_eq!(SourceLevel::for_size(2561), SourceLevel::Full);
        let mut s = crate::Session::with_demo();
        let p = s.catalog.photos().next().unwrap().clone();
        let long = p.width.max(p.height) as usize;
        assert!(long > 2560, "demo photos are camera-sized");
        // a full-size export reads the source at its native size, not an upscaled preview
        let job = s.render_job(p.id, long, long, false, true).unwrap();
        assert_eq!(job.level, SourceLevel::Full);
        match &job.source {
            SourceRef::Demo { max_edge, .. } => assert_eq!(*max_edge, long),
            _ => panic!("demo source expected"),
        }
        let loupe = s.render_job(p.id, 1600, 1600, false, true).unwrap();
        assert_eq!(loupe.level, SourceLevel::Preview);
        assert_ne!(loupe.key, s.render_job(p.id, 1600, 1600, false, true).unwrap().draft().key);
        // two photos with identical settings and size never share a result key
        let plain: Vec<_> = s.catalog.photos().filter(|p| !p.is_edited()).map(|p| p.id).take(2).collect();
        let (a, b) = (s.render_job(plain[0], 1600, 1600, false, true).unwrap(), s.render_job(plain[1], 1600, 1600, false, true).unwrap());
        assert_ne!(a.key, b.key);
    }

    // Issue #323: a window of a 1:1 view is its own job: the window's pixels, at the zoom scale,
    // from the original, with a key of its own
    #[test]
    fn region_jobs_render_a_window_of_the_zoomed_frame() {
        use lcc_pipeline::PixelWindow;
        let (mut s, id, w, h) = camera_sized();
        let p = s.catalog.photo(id).unwrap().clone();
        let win = PixelWindow { x: w / 3, y: h / 3, w: 300, h: 200 };
        let job = s.region_job(p.id, w, h, win, true).unwrap();
        assert_eq!(job.level, SourceLevel::Full, "a 1:1 window reads the original");
        let img = job.run().rendered.unwrap().image;
        assert_eq!((img.width, img.height), (300, 200));
        // other windows, and the whole-frame job, never share a key
        let other = s.region_job(p.id, w, h, PixelWindow { x: win.x + 64, ..win }, true).unwrap();
        let whole = s.render_job(p.id, w, h, false, true).unwrap();
        let again = s.region_job(p.id, w, h, win, true).unwrap();
        assert_ne!(other.key, again.key);
        assert_ne!(whole.key, again.key);
        assert_eq!(s.region_job(p.id, w, h, win, true).unwrap().key, again.key, "the same window keeps its key");
        // a window never writes the photo's view preview or the thumbnail cache
        assert!(again.view_cache.is_none() && again.cache.is_none());
    }

    // Issue #323: a tight crop shown at its own pixels needs the original, not the 2560 px preview
    #[test]
    fn a_tight_crop_reads_the_source_level_its_pixels_need() {
        let mut s = crate::Session::with_demo();
        let p = s.catalog.photos().next().unwrap().clone();
        let long = p.width.max(p.height) as usize;
        assert!(long > 2560);
        let id = p.id;
        let mut d = (*s.develop_of(id).unwrap()).clone();
        // the uncropped photo at 1600 px: the preview is plenty
        assert_eq!(s.render_job(id, 1600, 1600, false, true).unwrap().level, SourceLevel::Preview);
        // a crop to 30 % of each side shown 1600 px long needs 1600 / 0.3 px of the source
        d.crop.geometry.rect = lcc_geom::Rect { x0: 0.2, y0: 0.2, x1: 0.5, y1: 0.5 };
        s.set_develop(id, d, "Crop").unwrap();
        assert_eq!(s.render_job(id, 1600, 1600, false, true).unwrap().level, SourceLevel::Full);
        // …but with the crop tool open (the whole photo shown) it does not
        assert_eq!(s.render_job(id, 1600, 1600, false, false).unwrap().level, SourceLevel::Preview);
        // and a crop shown small enough still reads the preview
        assert_eq!(s.render_job(id, 600, 600, false, true).unwrap().level, SourceLevel::Preview);
    }

    // Issue #1197 (ported from upstream PR #1931): after an edit, a tight crop's
    // grid thumbnail was cut from the decoded preview shrunk to the 512 px thumbnail source and
    // stretched back up, so it lost the detail the cropped photo shown at that size has
    #[test]
    fn a_tight_crops_thumbnail_is_as_sharp_as_the_crop_rendered_at_its_size() {
        let mut s = crate::Session::new();
        let p = Photo::new(PhotoId(1), Source::File { path: "/nowhere/a.ARW".into() }, "a.ARW", "ARW", 5120, 3414, "");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
        // the preview the loupe decoded while the photo was edited: stripes 2 px wide, detail a
        // 512 px source can't hold
        let stripes = |x: usize, _| if (x / 2).is_multiple_of(2) { [0.1, 0.1, 0.1] } else { [0.6, 0.6, 0.6] };
        s.media.insert(p.id, SourceLevel::Preview, Arc::new(Rgb32f::from_fn(2560, 1707, stripes)));
        let mut d = (*s.develop_of(p.id).unwrap()).clone();
        d.crop.geometry.rect = lcc_geom::Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 };
        s.set_develop(p.id, d, "Crop").unwrap();
        // mean step between neighbouring pixels: what a stretched small source smooths away
        let detail = |img: &Rgba8| {
            let (w, h) = (img.width, img.height);
            let mut sum = 0u64;
            for y in 0..h - 1 {
                for x in 0..w - 1 {
                    let (p, r, b) = (img.data[y * w + x], img.data[y * w + x + 1], img.data[(y + 1) * w + x]);
                    sum += (0..3).map(|k| u64::from(p[k].abs_diff(r[k])) + u64::from(p[k].abs_diff(b[k]))).sum::<u64>();
                }
            }
            sum as f64 / ((w - 1) * (h - 1)) as f64
        };
        let thumb = s.thumb_job(p.id, 512).unwrap().run().rendered.unwrap().image;
        let reference = s.render_job(p.id, 512, 512, false, true).unwrap().run().rendered.unwrap().image;
        assert_eq!((thumb.width, thumb.height), (reference.width, reference.height));
        let (t, r) = (detail(&thumb), detail(&reference));
        assert!(t >= 0.8 * r, "the thumbnail has {t:.2} of detail, the crop rendered at its size {r:.2}");
    }

    // Issue #1197: a grid thumbnail stretches the thumbnail source up to 2x before it reads a
    // larger one, and then decodes only the pixels its crop needs, under a cache key of its own
    #[test]
    fn a_cropped_thumbnail_reads_a_larger_source_only_past_twice_its_size() {
        let mut s = crate::Session::with_demo();
        let id = s.catalog.photos().next().unwrap().id;
        let thumb_with_crop = |s: &mut crate::Session, side: f64| {
            let mut d = (*s.develop_of(id).unwrap()).clone();
            d.crop.geometry.rect = lcc_geom::Rect { x0: 0.0, y0: 0.0, x1: side, y1: side };
            s.set_develop(id, d, "Crop").unwrap();
            s.thumb_job(id, 512).unwrap()
        };
        // a slight crop (a straightened horizon, a trimmed edge) keeps the cheap source
        assert_eq!(thumb_with_crop(&mut s, 0.9).level, SourceLevel::Thumb);
        assert_eq!(thumb_with_crop(&mut s, 0.6).level, SourceLevel::Thumb);
        // a crop to 40 % needs 512 / 0.4 = 1280 px of the source: decoded at that, not at 2560
        let job = thumb_with_crop(&mut s, 0.4);
        assert_eq!(job.level, SourceLevel::Preview);
        assert!(job.discard_source);
        assert!(matches!(job.source, SourceRef::Demo { max_edge, .. } if (1200..=1360).contains(&max_edge)));
    }

    // Issue #1197: the filmstrip's thumbnails of tightly cropped neighbours must not push the
    // preview of the photo being edited out of the session, or the next slider move decodes it again
    #[test]
    fn thumbnails_of_tight_crops_leave_the_loupes_preview_in_place() {
        let mut s = crate::Session::with_demo();
        let ids: Vec<PhotoId> = s.catalog.photos().map(|p| p.id).take(6).collect();
        let (shown, others) = ids.split_first().unwrap();
        s.media.insert(*shown, SourceLevel::Preview, Arc::new(Rgb32f::from_fn(2560, 1707, |_, _| [0.5, 0.5, 0.5])));
        for &id in others {
            let mut d = (*s.develop_of(id).unwrap()).clone();
            d.crop.geometry.rect = lcc_geom::Rect { x0: 0.4, y0: 0.4, x1: 0.6, y1: 0.6 };
            s.set_develop(id, d, "Crop").unwrap();
            let job = s.thumb_job(id, 512).unwrap();
            assert_eq!(job.level, SourceLevel::Preview);
            let r = job.run();
            assert!(r.rendered.is_ok());
            assert!(r.loaded.is_none(), "a thumbnail's preview-sized source is not handed back");
            s.accept(&r);
        }
        assert!(s.media.has_source(*shown, SourceLevel::Preview), "the loupe's preview was evicted by the thumbnails");
    }

    // a window whose spot reads from further away than a render can hold is refused
    #[test]
    fn a_region_job_is_refused_when_a_spot_reads_beyond_what_fits() {
        use lcc_pipeline::PixelWindow;
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let p = s.catalog.photo(id).unwrap().clone();
        let (w, h) = (p.width as usize * 8, p.height as usize * 8);
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.spots.push(lcc_develop::Spot {
            points: vec![lcc_geom::Point::new(0.2, 0.5)],
            size: 0.01,
            source_offset: Some(lcc_geom::Point::new(0.6, 0.0)),
            auto: None,
            ..Default::default()
        });
        s.set_develop(id, d, "Spot").unwrap();
        let win = PixelWindow { x: (w as f64 * 0.2) as usize - 100, y: h / 2 - 100, w: 400, h: 300 };
        assert!(s.region_job(id, w, h, win, true).is_none());
        // a window elsewhere is fine
        assert!(s.region_job(id, w, h, PixelWindow { x: 5000, y: 5000, w: 400, h: 300 }, true).is_some());
    }

    // the gate asks the window the render works on (the stages' rings grown, then the spots held), not the bare window the
    // request names: a window that fits bare and not with the ring the Glow stage reads around it is refused, as the render
    // would not hold it either (the gate said yes where the render could not grow)
    #[test]
    fn a_region_job_is_refused_when_the_rings_the_stages_read_take_it_past_what_fits() {
        use lcc_pipeline::PixelWindow;
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let p = s.catalog.photo(id).unwrap().clone();
        let (w, h) = (p.width as usize * 8, p.height as usize * 8);
        let mut d = (*s.develop_of(id).unwrap()).clone();
        // a small spot inside the window, reading from beside itself
        let cx = 6000.0 / w as f64;
        d.spots.push(lcc_develop::Spot {
            points: vec![lcc_geom::Point::new(cx, 0.5)],
            size: 0.0005,
            source_offset: Some(lcc_geom::Point::new(0.0006, 0.0)),
            auto: None,
            ..Default::default()
        });
        s.set_develop(id, d.clone(), "Spot").unwrap();
        // (8000 px wide: under the 8192 a window may hold, on every target but wasm32's 4096)
        let win = PixelWindow { x: 2000, y: h / 2 - 150, w: 8000, h: 300 };
        assert!(s.region_job(id, w, h, win, true).is_some(), "the window and its spot fit");
        d.glow.amount = 100.0;
        let ring = lcc_pipeline::glow::reach(&d, lcc_pipeline::geometry::Frame::new(w, h, &d, true).px_per_long(w));
        assert!(ring > 200.0, "Glow reads a ring of {ring} px");
        s.set_develop(id, d, "Glow").unwrap();
        assert!(s.region_job(id, w, h, win, true).is_none(), "with Glow's ring around it the window is past what fits");
    }

    // Two windows that clamp to the same render are one job: the window is asked, and keyed, as the render clamps it
    #[test]
    fn windows_that_clamp_to_one_render_share_a_job() {
        use lcc_pipeline::PixelWindow;
        let (mut s, id, w, h) = camera_sized();
        let inside = PixelWindow { x: w - 100, y: h - 80, w: 100, h: 80 };
        let hanging = PixelWindow { w: 400, h: 300, ..inside };
        let (a, b) = (s.region_job(id, w, h, inside, true).unwrap(), s.region_job(id, w, h, hanging, true).unwrap());
        assert_eq!(a.key, b.key);
        assert_eq!(a.request.window, b.request.window);
        assert_eq!(a.request.window, Some(inside));
    }

    // Issue #323: the Before side of a Before/After view at 1:1 is a window too, of the photo
    // without its edits (the crop is kept), with a key of its own
    #[test]
    fn a_before_window_shows_the_unedited_look() {
        use lcc_pipeline::PixelWindow;
        let (mut s, id, w, h) = camera_sized();
        let mut d = (*s.develop_of(id).unwrap()).clone();
        d.light.exposure = 2.0;
        s.set_develop(id, d, "Exposure").unwrap();
        let win = PixelWindow { x: w / 3, y: h / 3, w: 200, h: 150 };
        let after = s.region_job(id, w, h, win, true).unwrap();
        let before = s.region_job_before(id, w, h, win, true).unwrap();
        assert_ne!(after.key, before.key);
        let (a, b) = (after.run().rendered.unwrap().image, before.run().rendered.unwrap().image);
        assert_eq!((a.width, a.height), (b.width, b.height));
        let mean = |i: &Rgba8| i.data.iter().map(|p| p[1] as f64).sum::<f64>() / i.data.len() as f64;
        assert!(mean(&a) > mean(&b) + 10.0, "two stops brighter after: {} vs {}", mean(&a), mean(&b));
    }

    /// The thumbnail of a photo whose preview-level source is decoded is cut from it: the file (here
    /// one nothing can decode) is not read again.
    #[test]
    fn a_thumbnail_is_cut_from_the_decoded_preview() {
        let mut s = crate::Session::new();
        let p = Photo::new(PhotoId(1), Source::File { path: "/nowhere/a.ARW".into() }, "a.ARW", "ARW", 2400, 1600, "");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
        s.media.insert(p.id, SourceLevel::Preview, Arc::new(Rgb32f::from_fn(2400, 1600, |x, _| [x as f32 / 2400.0, 0.5, 0.25])));
        let job = s.thumb_job(p.id, 512).unwrap();
        assert!(matches!(job.source, SourceRef::Fit { .. }));
        let r = job.run();
        let thumb = r.rendered.as_ref().unwrap();
        assert_eq!((thumb.image.width, thumb.image.height), (512, 341));
        s.accept(&r);
        let cached = s.media.get(p.id, SourceLevel::Thumb).unwrap();
        assert_eq!((cached.width, cached.height), (512, 341), "a thumbnail-sized source is kept, not the preview");
    }

    /// In Detail and the loupe the source is held at the full level: the thumbnail, which every
    /// edit queues again, is cut from it too instead of decoding the original again.
    #[test]
    fn a_thumbnail_is_cut_from_the_decoded_full_source() {
        let mut s = crate::Session::new();
        let p = Photo::new(PhotoId(1), Source::File { path: "/nowhere/a.ARW".into() }, "a.ARW", "ARW", 2400, 1600, "");
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
        s.media.insert(p.id, SourceLevel::Full, Arc::new(Rgb32f::from_fn(2400, 1600, |x, _| [x as f32 / 2400.0, 0.5, 0.25])));
        let job = s.thumb_job(p.id, 512).unwrap();
        assert!(matches!(job.source, SourceRef::Fit { .. }), "cut from the full source, not decoded from the file");
        let r = job.run();
        let thumb = r.rendered.as_ref().unwrap();
        assert_eq!((thumb.image.width, thumb.image.height), (512, 341));
        s.accept(&r);
        let cached = s.media.get(p.id, SourceLevel::Thumb).unwrap();
        assert_eq!((cached.width, cached.height), (512, 341), "a thumbnail-sized source is kept, not the full source");
    }

    #[test]
    fn has_source_follows_what_the_session_accepted() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        // (the thumbnail level: its demo scene is small and quick to generate)
        assert!(!s.media.has_source(id, SourceLevel::Thumb));
        let job = s.render_job(id, 256, 256, false, true).unwrap();
        assert_eq!(job.level, SourceLevel::Thumb);
        s.accept(&job.run());
        assert!(s.media.has_source(id, SourceLevel::Thumb));
        assert!(!s.media.has_source(id, SourceLevel::Preview));
        assert!(!s.media.has_source(PhotoId(id.0 + 1), SourceLevel::Thumb));
    }

    #[test]
    fn variant_jobs_have_their_own_keys_and_hit_the_cache() {
        let mut s = crate::Session::with_demo();
        let id = s.active().unwrap();
        let mine = (*s.develop_of(id).unwrap()).clone();
        let with = |pid: &str| {
            let mut d = mine.clone();
            d.profile.id = pid.into();
            d
        };
        let (a, b) = (with("lc.vivid"), with("lc.bw.sepia"));
        let ja = s.variant_job(id, &a, 128).unwrap();
        let jb = s.variant_job(id, &b, 128).unwrap();
        assert_ne!(ja.key, jb.key, "keys differ per settings");
        assert_eq!(ja.key, s.variant_job(id, &a, 128).unwrap().key, "stable");
        assert_ne!(ja.key, s.variant_job(id, &a, 256).unwrap().key, "and per size");
        assert_ne!(ja.key, s.thumb_job(id, 128).unwrap().key, "not the photo's own thumbnail");
        assert_eq!(ja.level, SourceLevel::Thumb);
        let (cache, ck) = ja.cache.as_ref().unwrap().asking();
        assert!(cache.get(ck).is_none());
        let r = ja.run();
        s.accept(&r);
        let first = r.rendered.unwrap().image;
        assert!(first.width.max(first.height) <= 128);
        assert!(cache.get(ck).is_some(), "rendered variants are cached");
        assert!(cache.get(jb.cache.as_ref().unwrap().asked()).is_none());
        // a second job for the same variant is served from the cache, pixel for pixel
        let again = s.variant_job(id, &a, 128).unwrap().run();
        assert!(again.loaded.is_none());
        assert_eq!(again.rendered.unwrap().image.as_bytes(), first.as_bytes());
        let other = jb.run().rendered.unwrap().image;
        assert_ne!(other.as_bytes(), first.as_bytes());
        // the photo's own settings never changed
        assert_eq!(*s.develop_of(id).unwrap(), mine);
        // hover previews: a loupe-sized job with other settings, its own key
        let pv = s.preview_job(id, 800, 600, true, &a).unwrap();
        assert_ne!(pv.key, s.render_job(id, 800, 600, false, true).unwrap().key);
        assert_eq!(*pv.settings, a);
    }

    /// A `w × h` JPEG-kind photo whose develop settings turn it by `orient` and crop it to `crop`.
    fn turned_and_cropped(w: u32, h: u32, orient: lcc_geom::Orientation, crop: lcc_geom::Rect) -> Photo {
        let mut p = Photo::new(PhotoId(1), Source::File { path: "/nowhere/a.jpg".into() }, "a.jpg", "JPEG", w, h, "");
        let mut d = DevelopSettings { orientation: orient, ..Default::default() };
        d.crop.geometry.rect = crop;
        p.develop = Arc::new(d);
        p
    }

    /// The crop box is normalized to the frame after the user's Rotate Left/Right, so the source a crop needs depends
    /// on the turned size: a photo turned a quarter needs what the same picture, stored upright that way, needs.
    #[test]
    fn the_source_edge_a_crop_needs_follows_the_photo_s_turn() {
        use lcc_geom::{Orientation, Rect};
        let rect = |x1: f64, y1: f64| Rect { x0: 0.0, y0: 0.0, x1, y1 };
        // the anchor: 6000 × 4000 turned 90°, cropped to the whole width and the upper half of its 4000 × 6000 frame:
        // a 4000 × 3000 box, so a 1000 px output needs 1000 × 6000 / 4000 source pixels
        let turned = turned_and_cropped(6000, 4000, Orientation::Rotate90, rect(1.0, 0.5));
        assert_eq!(source_edge_needed(&turned, &turned.develop, true, 1000), 1500);
        // every crop and turn agrees with the photo stored in the turned frame and not turned at all
        for (x1, y1) in [(1.0, 0.5), (0.5, 1.0), (0.25, 0.8), (1.0, 1.0), (0.9, 0.9)] {
            for orient in [Orientation::Normal, Orientation::Rotate90, Orientation::Rotate180, Orientation::Rotate270, Orientation::Transpose] {
                let p = turned_and_cropped(6000, 4000, orient, rect(x1, y1));
                let (w, h) = if orient.swaps_axes() { (4000, 6000) } else { (6000, 4000) };
                let upright = turned_and_cropped(w, h, Orientation::Normal, rect(x1, y1));
                for out in [1, 640, 1000, 4000] {
                    assert_eq!(
                        source_edge_needed(&p, &p.develop, true, out),
                        source_edge_needed(&upright, &upright.develop, true, out),
                        "{orient:?} crop {x1} x {y1} out {out}"
                    );
                }
            }
        }
        // an uncropped render, or a crop that is the whole frame, needs just the output's size, turned or not
        assert_eq!(source_edge_needed(&turned, &turned.develop, false, 1000), 1000);
        let whole = turned_and_cropped(6000, 4000, Orientation::Rotate90, rect(1.0, 1.0));
        assert_eq!(source_edge_needed(&whole, &whole.develop, true, 1000), 1000);
        // a square photo is the same either way
        let square = turned_and_cropped(3000, 3000, Orientation::Rotate90, rect(1.0, 0.5));
        let flat = turned_and_cropped(3000, 3000, Orientation::Normal, rect(1.0, 0.5));
        assert_eq!(source_edge_needed(&square, &square.develop, true, 1000), source_edge_needed(&flat, &flat.develop, true, 1000));
    }

    /// The session's own questions ([`crate::Session::source_edge_for`]) read the settings the photo has.
    #[test]
    fn source_edge_for_a_turned_cropped_photo_counts_its_turned_frame() {
        let mut s = crate::Session::new();
        let mut p = turned_and_cropped(6000, 4000, lcc_geom::Orientation::Rotate90, lcc_geom::Rect { x0: 0.0, y0: 0.0, x1: 1.0, y1: 0.5 });
        p.id = s.catalog.alloc_photo_id();
        let id = p.id;
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
        assert_eq!(s.source_edge_for(id, 1000), Some(1500));
    }

    /// A clip is drawn through its video sections only, so the placement stored on its render job and the one wanted
    /// of it are made from the same look: otherwise no picture of the clip (not even its own latest) stands in for it.
    #[test]
    fn a_clip_s_stored_placement_is_the_one_its_wanted_placement_reads() {
        let mut s = crate::Session::new();
        let mut clip = Photo::new(PhotoId(1), Source::File { path: "/v/c.mp4".into() }, "c.mp4", "mp4", 64, 48, "");
        clip.id = s.catalog.alloc_photo_id();
        clip.kind = MediaKind::Video;
        // an edit the clip's render doesn't draw (a vignette), and one it does (exposure)
        let mut d = DevelopSettings::default();
        d.vignette.amount = -40.0;
        d.light.exposure = 0.5;
        clip.develop = Arc::new(d);
        let id = clip.id;
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(clip) }).unwrap();
        for apply_crop in [true, false] {
            let want = s.placement_of(id, apply_crop).unwrap();
            let stored = s.render_job(id, 256, 256, false, apply_crop).unwrap().placement.unwrap();
            assert_eq!(stored.look, want.look, "apply_crop {apply_crop}: one look");
            assert!(crate::placement::may_stand_in(&stored, &want, 0.0), "apply_crop {apply_crop}: its own picture stands in");
            // the look is the clip's graded one: the vignette is not part of it, the exposure is
            let mut graded = DevelopSettings::default();
            graded.light.exposure = 0.5;
            assert_eq!(want.look, crate::placement::Look { as_shot: want.look.as_shot, ..crate::placement::Look::of(&graded) });
        }
        // a photo (not a clip) keeps its whole look: the vignette is part of it
        let mut photo = Photo::new(PhotoId(2), Source::File { path: "/v/a.jpg".into() }, "a.jpg", "JPEG", 64, 48, "");
        photo.id = s.catalog.alloc_photo_id();
        let mut d = DevelopSettings::default();
        d.vignette.amount = -40.0;
        photo.develop = Arc::new(d.clone());
        let pid = photo.id;
        s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        assert_eq!(s.placement_of(pid, true).unwrap().look.family, crate::placement::Look::of(&d).family);
    }

    /// The file a loupe/grid decode (`source_ref`) and the analysis decode (`analysis_source_ref`) would take for `p`'s
    /// stand-in of a missing original.
    #[cfg(not(target_arch = "wasm32"))]
    fn stand_in_of(r: &SourceRef) -> Option<std::path::PathBuf> {
        match r {
            SourceRef::Smart { proxy, .. } => Some(proxy.path.clone()),
            SourceRef::File { fallback, .. } => fallback.as_ref().map(|f| f.path.clone()),
            _ => None,
        }
    }

    /// The smart preview an offline photo's picture is made from is one decision: the loupe and the grid
    /// (`source_ref`) and the analyses (Subject, sky, scene masks: `analysis_source`) name the same file in every state
    /// of what is known about the disk. Before, the analysis took the sharded place only when it was known to be there
    /// and the flat one of an older release otherwise: for a proxy whose answer had not come yet, a file `smart::resolve`
    /// never maps back, so an offline photo's masks failed.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn the_loupe_and_the_analysis_take_the_same_stand_in_for_a_missing_original() {
        #[derive(Clone, Copy, Debug)]
        enum Known {
            /// Answers come from the disk, at once.
            Disk,
            /// No answer has come yet for anything.
            Unknown,
            /// The sharded place is known to be empty, the flat one is not known yet.
            ShardedGone,
        }
        use Known::*;
        // (case, sharded proxy on disk, flat proxy on disk, thumbnail on disk, what is known, expected)
        #[derive(Clone, Copy, Debug)]
        enum Want {
            Sharded,
            Flat,
            Thumb,
        }
        let cases = [
            ("sharded known", true, false, false, Disk, Want::Sharded),
            ("flat known", false, true, false, Disk, Want::Flat),
            ("both known: the sharded one", true, true, false, Disk, Want::Sharded),
            ("neither known: where one is made", false, false, false, Disk, Want::Sharded),
            ("not known yet: where one is made", true, false, false, Unknown, Want::Sharded),
            ("not known yet, only a flat one there", false, true, false, Unknown, Want::Sharded),
            ("sharded gone, flat not known yet", false, true, false, ShardedGone, Want::Sharded),
            ("thumbnail stands in when there is no proxy", false, false, true, Disk, Want::Thumb),
            ("a proxy wins over the thumbnail", true, false, true, Disk, Want::Sharded),
        ];
        for (n, (what, sharded_there, flat_there, thumb_there, known, want)) in cases.into_iter().enumerate() {
            let dir = std::env::temp_dir().join(format!("lcc-offline-fallback-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let p =
                Photo::new(PhotoId(1), Source::File { path: dir.join("Gone/a.jpg").to_string_lossy().to_string() }, "a.jpg", "JPEG", 3000, 2000, "");
            let (smart_dir, thumb_dir) = (crate::smart::dir(&dir), crate::smart::thumb_dir(&dir));
            let sharded = crate::smart::sharded_file_path(&smart_dir, &p);
            let flat = smart_dir.join(crate::smart::file_name(&p));
            let thumb = crate::smart::sharded_file_path(&thumb_dir, &p);
            for (there, path) in [(sharded_there, &sharded), (flat_there, &flat), (thumb_there, &thumb)] {
                if there {
                    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                    std::fs::write(path, b"x").unwrap();
                }
            }
            let mut s = crate::Session::new();
            s.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p.clone()) }).unwrap();
            s.media.smart_dir = Some(smart_dir);
            s.media.thumb_dir = Some(thumb_dir);
            let _slow = match known {
                Disk => None,
                Unknown | ShardedGone => {
                    let probe = SlowProbe::install(&mut s);
                    s.media.availability.run_in_background(Arc::new(|| {}));
                    if matches!(known, ShardedGone) {
                        s.media.availability.removed(&sharded.to_string_lossy());
                    }
                    Some(probe)
                }
            };
            let expected = match want {
                Want::Sharded => sharded.clone(),
                Want::Flat => flat.clone(),
                Want::Thumb => thumb.clone(),
            };
            let loupe = stand_in_of(&s.media.source_ref(&p, SourceLevel::Preview));
            let analysis = stand_in_of(&s.media.analysis_source_ref(&p).expect("a file photo has an analysis source"));
            let _ = std::fs::remove_dir_all(&dir);
            assert_eq!(loupe.as_deref(), Some(expected.as_path()), "{what}: the loupe's stand-in");
            assert_eq!(analysis, loupe, "{what}: the analysis takes the loupe's stand-in");
        }
    }

    /// A clip photo with `duration` and `poster_time` as stored.
    fn clip_with(duration: f64, poster_time: Option<f64>) -> Photo {
        let mut clip = Photo::new(PhotoId(1), Source::File { path: "/v/c.mp4".into() }, "c.mp4", "mp4", 64, 48, "");
        clip.kind = MediaKind::Video;
        clip.video = Some(lcc_catalog::VideoMeta {
            duration,
            fps_num: 30,
            fps_den: 1,
            width: 64,
            height: 48,
            codec: "h264".into(),
            has_audio: false,
            trim_in: 0.0,
            trim_out: None,
            poster_time,
        });
        clip
    }

    /// A clip catalogued with no length (older catalogs) and no chosen frame decodes the decoder's own default frame,
    /// the one [`pixels_key`]'s bare key stands for; a stored zero decoded frame 0 under the key that had cached the
    /// 10 % frame. A chosen frame, and any clip with a length, are as before.
    #[test]
    fn a_clip_without_a_stored_length_decodes_the_default_poster_its_key_stands_for() {
        let time_of = |p: &Photo| match crate::Session::new().media.source_ref(p, SourceLevel::Thumb) {
            SourceRef::Video { time, .. } => time,
            _ => panic!("a clip is decoded as one"),
        };
        // (duration, chosen, decode time, bare key)
        let table: [(&str, f64, Option<f64>, Option<f64>, bool); 9] = [
            ("zero length", 0.0, None, None, true),
            ("negative length", -1.0, None, None, true),
            ("not a number", f64::NAN, None, None, true),
            ("infinite", f64::INFINITY, None, None, true),
            ("tiny length", f64::MIN_POSITIVE, None, Some(f64::MIN_POSITIVE * 0.1), true),
            ("ordinary length", 10.0, None, Some(1.0), true),
            // (a chosen frame wins; with no length to hold it inside, it is the start: key and decode agree)
            ("zero length, chosen", 0.0, Some(3.0), Some(0.0), false),
            ("chosen", 10.0, Some(3.0), Some(3.0), false),
            ("chosen at the default", 10.0, Some(1.0), Some(1.0), false),
        ];
        for (what, duration, chosen, want, bare) in table {
            let p = clip_with(duration, chosen);
            let t = time_of(&p);
            match want {
                Some(w) => assert!((t.expect("a time") - w).abs() <= w.abs() * 1e-9, "{what}: {t:?}"),
                None => assert_eq!(t, None, "{what}"),
            }
            assert_eq!(pixels_key(&p) == content_key(&p), bare, "{what}: {}", pixels_key(&p));
            // the key of a decode at a time names that time
            if !bare {
                assert!(pixels_key(&p).ends_with(&format!("#poster={}", t.expect("a time"))), "{what}: {}", pixels_key(&p));
            }
        }
    }

    // ---- MF-TESTS-MEDIA: the caps, windows and keys of the media layer, pinned at, below and above ----

    /// A photo carrying `regions` as its metadata's face and other regions.
    fn photo_with_regions(regions: Vec<lcc_meta::Region>) -> Photo {
        let mut p = Photo::new(PhotoId(1), Source::File { path: "/photos/a.jpg".into() }, "a.jpg", "JPEG", 600, 400, "");
        p.meta.regions = regions;
        p
    }

    fn region(kind: lcc_meta::RegionKind, [x0, y0, x1, y1]: [f64; 4]) -> lcc_meta::Region {
        lcc_meta::Region { rect: lcc_geom::Rect { x0, y0, x1, y1 }, kind, name: None, description: None }
    }

    /// Face number `i`, its first corner naming it (so which faces survive a cap can be read back).
    fn face(i: usize) -> lcc_meta::Region {
        region(lcc_meta::RegionKind::Face, [i as f64, 0.0, i as f64 + 1.0, 1.0])
    }

    /// `source_info`'s avoid list (the faces a content-aware fill never samples) holds at most 256 faces, however many a
    /// hostile sidecar lists; the ones kept are the first 256, in order; a region that is not a face, and a face whose
    /// rectangle is not finite, is no face for the list and does not use up a place in it.
    #[test]
    fn the_avoid_list_keeps_the_first_256_finite_faces() {
        let avoid = |regions: Vec<lcc_meta::Region>| source_info(&photo_with_regions(regions)).avoid.map(|a| (*a).clone());
        // at, below and above the cap (and far above it): never more than 256, never fewer than there are
        for (n, want) in [(0usize, 0usize), (1, 1), (255, 255), (256, 256), (257, 256), (1000, 256)] {
            let got = avoid((0..n).map(face).collect());
            assert_eq!(got.as_ref().map_or(0, Vec::len), want, "{n} faces");
            assert_eq!(got.is_none(), n == 0, "{n} faces: no faces is no list at all");
            // (the faces kept are the first ones, in the order they were listed)
            for (k, f) in got.iter().flatten().enumerate() {
                assert_eq!(*f, [k as f64, 0.0, k as f64 + 1.0, 1.0], "{n} faces, face {k}");
            }
        }
        // a rectangle with a non-finite corner is dropped before the cap counts: 257 finite faces behind three of them
        // still give the first 256 finite ones
        let bad = |r: [f64; 4]| region(lcc_meta::RegionKind::Face, r);
        let mut regions = vec![bad([f64::NAN, 0.0, 1.0, 1.0]), bad([0.0, f64::INFINITY, 1.0, 1.0]), bad([0.0, 0.0, 1.0, f64::NEG_INFINITY])];
        regions.extend((0..257).map(face));
        let got = avoid(regions).expect("faces");
        assert_eq!((got.len(), got[0][0], got[255][0]), (256, 0.0, 255.0));
        assert!(got.iter().flatten().all(|v| v.is_finite()));
        // all of them non-finite: no list
        assert_eq!(avoid((0..300).map(|_| bad([f64::NAN; 4])).collect()), None);
        // a pet, a focus point, an ignored face and the rest are no faces, however many: only the 5 faces count
        let mut regions: Vec<lcc_meta::Region> = (0..300)
            .map(|i| {
                let kind = [
                    lcc_meta::RegionKind::Pet,
                    lcc_meta::RegionKind::Focus,
                    lcc_meta::RegionKind::IgnoredFace,
                    lcc_meta::RegionKind::BarCode,
                    lcc_meta::RegionKind::Other("x".into()),
                ][i % 5]
                    .clone();
                region(kind, [0.1, 0.1, 0.2, 0.2])
            })
            .collect();
        regions.extend((0..5).map(face));
        assert_eq!(avoid(regions).map(|a| a.len()), Some(5));
    }

    /// Every field of [`LoadOptions`], and which decodes serve a change of it ([`DecodedSource::serves`]): a decode serves
    /// options that leave its pixels alone (a rendered file, a smart preview, a source with no facts has no mosaic for
    /// any of them), and a raw serves only those that equal its own, apart from the ones that are no setting (`path`,
    /// `known_noise`), the colour option (only a raw with measured colour has one), and the noise a decode measured (it
    /// serves a source that wants none, not the other way round).
    #[test]
    fn a_decode_serves_exactly_the_options_that_leave_its_pixels_alone() {
        let base = LoadOptions { colour: lcc_develop::CameraColour::Auto, sensor_noise: false, linear_noise: false, ..LoadOptions::default() };
        // (every field named: a new field fails to compile here until its row below says what a change of it does)
        let LoadOptions {
            colour: _,
            outliers: _,
            camera: _,
            camera_look: _,
            pixel_fix: _,
            highlight: _,
            decoders: _,
            path: _,
            keep_binned: _,
            sensor_noise: _,
            linear_noise: _,
            known_noise: _,
            defer_tables: _,
            ahd_blend: _,
            highlight_headroom: _,
            process: _,
        } = base.clone();
        let noise = lcc_pipeline::sensor_noise::SourceNoise {
            a: 0.002,
            b: 0.0005,
            develop: lcc_pipeline::sensor_noise::Develop::Demosaic(lcc_raw::Method::Ahd),
            multipliers: [1.0; 3],
            matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            steps: Vec::new(),
        };
        let mosaic = SourceInfo { raw: true, sensor_noise: Some(Arc::new(noise)), ..SourceInfo::default() };
        let merge = SourceInfo { raw: true, ..SourceInfo::default() };
        let colorimetric = SourceInfo { raw: true, colorimetric: true, ..SourceInfo::default() };
        // (the source, serves: a smart preview's stored facts say raw, but it has no mosaic)
        let sources: Vec<(&str, DecodedSource)> = [
            ("mosaic raw", Some(mosaic), false),
            ("merge", Some(merge), false),
            ("colorimetric raw", Some(colorimetric), false),
            ("rendered file", Some(SourceInfo::default()), false),
            ("no facts", None, false),
            ("smart preview", Some(SourceInfo { raw: true, colorimetric: true, ..SourceInfo::default() }), true),
        ]
        .into_iter()
        .map(|(what, info, from_proxy)| {
            (
                what,
                DecodedSource {
                    stand_in: if from_proxy { StandIn::SmartPreview } else { StandIn::Own },
                    options: base.clone(),
                    ..DecodedSource::new(Arc::new(Rgb32f::new(8, 8)), info)
                },
            )
        })
        .collect();
        let with = |f: &dyn Fn(&mut LoadOptions)| {
            let mut o = base.clone();
            f(&mut o);
            o
        };
        // (field, the options with only it changed, does each source above serve them: in the order above)
        #[allow(clippy::type_complexity)]
        let rows: Vec<(&str, LoadOptions, [bool; 6])> = vec![
            ("colour", with(&|o| o.colour = lcc_develop::CameraColour::Colorimetric), [true, true, false, true, true, true]),
            ("outliers", with(&|o| o.outliers = !base.outliers), [false, false, false, true, true, true]),
            ("camera", with(&|o| o.camera = "lc".into()), [false, false, false, true, true, true]),
            ("camera_look", with(&|o| o.camera_look = !base.camera_look), [false, false, false, true, true, true]),
            ("pixel_fix", with(&|o| o.pixel_fix = !base.pixel_fix), [false, false, false, true, true, true]),
            ("highlight", with(&|o| o.highlight = lcc_raw::highlight::Mode::Opposed), [false, false, false, true, true, true]),
            ("decoders", with(&|o| o.decoders = base.decoders.wrapping_add(1)), [false, false, false, true, true, true]),
            ("keep_binned", with(&|o| o.keep_binned = !base.keep_binned), [false, false, false, true, true, true]),
            // (not settings: no decode is made again for them)
            ("path", with(&|o| o.path = Some("/photos/a.nef".into())), [true; 6]),
            ("known_noise", with(&|o| o.known_noise = Some([1, 2])), [true; 6]),
            // (a decode that measured no noise does not serve a source that wants it, but a source with no mosaic to
            // measure, and the merge noise of one that has a mosaic's, are no loss)
            ("sensor_noise", with(&|o| o.sensor_noise = true), [false, false, false, true, true, true]),
            ("linear_noise", with(&|o| o.linear_noise = true), [true, false, false, true, true, true]),
            // (process V17's decode switches and the process number change a raw's pixels, and nothing else's)
            ("defer_tables", with(&|o| o.defer_tables = !base.defer_tables), [false, false, false, true, true, true]),
            ("ahd_blend", with(&|o| o.ahd_blend = !base.ahd_blend), [false, false, false, true, true, true]),
            ("highlight_headroom", with(&|o| o.highlight_headroom = !base.highlight_headroom), [false, false, false, true, true, true]),
            ("process", with(&|o| o.process = base.process.wrapping_add(1)), [false, false, false, true, true, true]),
        ];
        assert_eq!(rows.len(), 16, "one row per field");
        for (field, want, serves) in &rows {
            assert_ne!(want, &base, "{field}: the row changes something");
            for ((what, source), expect) in sources.iter().zip(serves) {
                assert_eq!(source.serves(want), *expect, "{field} changed, {what}");
            }
        }
        // the options a decode was made with are served by it, and a decode that measured noise serves one that wants none
        let measured = LoadOptions { sensor_noise: true, linear_noise: true, ..base.clone() };
        for (what, source) in &sources {
            assert!(source.serves(&base), "{what} serves its own options");
        }
        let (_, raw) = &sources[0];
        let raw = DecodedSource { options: measured.clone(), ..raw.clone() };
        assert!(raw.serves(&base) && raw.serves(&measured), "the noise measured is not a reason to decode again");
    }

    /// Every field of [`LoadOptions`], and whether a change of it changes the colour model the film inputs are remembered by
    /// ([`LoadOptions::colour_model_key`]): the camera choice, its look, the colour to start from, the decoders, the process
    /// number and the deferred tables do, and nothing else does (a new field fails to compile here until its row says which).
    #[test]
    fn the_colour_model_key_changes_with_exactly_the_options_that_change_the_colour_model() {
        let base = LoadOptions::default();
        let LoadOptions {
            colour: _,
            outliers: _,
            camera: _,
            camera_look: _,
            pixel_fix: _,
            highlight: _,
            decoders: _,
            path: _,
            keep_binned: _,
            sensor_noise: _,
            linear_noise: _,
            known_noise: _,
            defer_tables: _,
            ahd_blend: _,
            highlight_headroom: _,
            process: _,
        } = base.clone();
        let with = |f: &dyn Fn(&mut LoadOptions)| {
            let mut o = base.clone();
            f(&mut o);
            o
        };
        // (field, the options with only it changed, whether the key changes)
        let rows: Vec<(&str, LoadOptions, bool)> = vec![
            ("colour", with(&|o| o.colour = lcc_develop::CameraColour::Colorimetric), true),
            ("camera", with(&|o| o.camera = "lc".into()), true),
            ("camera_look", with(&|o| o.camera_look = !base.camera_look), true),
            ("decoders", with(&|o| o.decoders = base.decoders.wrapping_add(1)), true),
            ("outliers", with(&|o| o.outliers = !base.outliers), false),
            ("pixel_fix", with(&|o| o.pixel_fix = !base.pixel_fix), false),
            ("highlight", with(&|o| o.highlight = lcc_raw::highlight::Mode::Opposed), false),
            ("path", with(&|o| o.path = Some("/photos/a.nef".into())), false),
            ("keep_binned", with(&|o| o.keep_binned = !base.keep_binned), false),
            ("sensor_noise", with(&|o| o.sensor_noise = !base.sensor_noise), false),
            ("linear_noise", with(&|o| o.linear_noise = !base.linear_noise), false),
            ("known_noise", with(&|o| o.known_noise = Some([1, 2])), false),
            // (the process number picks the profile's entry; the deferred tables change what the green probe reads)
            ("process", with(&|o| o.process = base.process.wrapping_add(1)), true),
            ("defer_tables", with(&|o| o.defer_tables = !base.defer_tables), true),
            ("ahd_blend", with(&|o| o.ahd_blend = !base.ahd_blend), false),
            ("highlight_headroom", with(&|o| o.highlight_headroom = !base.highlight_headroom), false),
        ];
        assert_eq!(rows.len(), 16, "one row per field");
        for (field, changed, moves) in &rows {
            assert_ne!(changed, &base, "{field}: the row changes something");
            assert_eq!(changed.colour_model_key() != base.colour_model_key(), *moves, "{field} changed");
        }
    }

    /// A cached view `cached_w` × `cached_h` serves a request for `max_w` × `max_h`: not when it would be enlarged by more
    /// than [`VIEW_REUSE_SLACK`] (1 %: a fit of the same frame into a box one pixel different), by the tighter axis.
    #[test]
    fn a_cached_view_serves_a_request_up_to_one_percent_larger_than_it() {
        assert_eq!(VIEW_REUSE_SLACK, 0.01, "the documented slack");
        // (cached 10000 × 10000: the request's side in pixels is the enlargement in hundredths of a percent)
        for (max, serves) in
            [(5000, true), (9999, true), (10000, true), (10090, true), (10100, true), (10101, false), (10102, false), (13000, false), (20000, false)]
        {
            assert_eq!(cached_fits(10000, 10000, max, max), serves, "10000 px asked as {max}");
            // (the same on the other axis)
            assert_eq!(cached_fits(10000, 10000, max, usize::MAX), serves, "{max} wide");
        }
        // the axis that limits the fit decides (the box is fitted, its aspect kept)
        assert!(cached_fits(2000, 1000, 2000, 500), "the height has room to shrink into");
        assert!(cached_fits(2000, 1000, 2000, 1500), "the fit into the box is limited by the width: as it is");
        assert!(!cached_fits(2000, 1000, 2200, 1500), "the fit is 10 % larger than the picture");
        assert!(cached_fits(2000, 1000, 1500, 1500), "the width fits down");
        // hostile sizes: nothing is enlarged by a size that is not a size
        assert!(!cached_fits(0, 10, 10, 10) && !cached_fits(10, 0, 10, 10) && !cached_fits(10, 10, 0, 10) && !cached_fits(10, 10, 10, 0));
        assert!(!cached_fits(1, 1, usize::MAX, usize::MAX), "the largest request there is");
        assert!(cached_fits(usize::MAX, usize::MAX, 1, 1) && cached_fits(usize::MAX, 1, usize::MAX, 1));
        // (and `fit_cached` hands back what it is served: the cached picture itself when it fits as it is, else a shrunk one)
        let img = Rgba8::new(1000, 500);
        assert_eq!(fit_cached(&img, 1010, 505).map(|i| (i.width, i.height)), Some((1000, 500)), "1 % over: as it is");
        assert!(fit_cached(&img, 1011, 506).is_none(), "above the slack: no stand-in");
        assert_eq!(fit_cached(&img, 500, 250).map(|i| (i.width, i.height)), Some((500, 250)));
    }

    /// A kept thumbnail whose write to the disk failed is written at the next visit, although memory still shows it.
    #[test]
    fn a_kept_thumbnail_that_did_not_reach_the_disk_is_written_again() {
        let dir = std::env::temp_dir().join(format!("lc-kept-unsaved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let cache = Arc::new(PreviewCache::with_disk(64 << 20, &dir, 64 << 20));
        let kept = KeptThumb { cache: cache.clone(), generation: cache.generation(), ..cache_and_kept(256, 100).1 };
        let real = Hash128(7);
        let img = Arc::new(Rgba8::new(7, 5));
        cache.put_memory(real, img.clone());
        let hex = kept.alias.to_string();
        let file = dir.join(&hex[..2]).join(format!("{hex}.{}", lcc_preview::disk::EXT));
        std::fs::create_dir_all(file.join("in-the-way")).unwrap();
        let written = || {
            let t0 = std::time::Instant::now();
            while cache.queued_bytes() > 0 && t0.elapsed().as_secs() < 30 {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            file.is_file()
        };
        kept.keep(real, img.clone());
        assert!(!written());
        std::fs::remove_dir_all(&file).unwrap();
        kept.keep(real, img);
        assert!(written(), "the thumbnail was never written again");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn cache_and_kept(bucket: usize, version: u64) -> (Arc<PreviewCache>, KeptThumb) {
        let cache = Arc::new(PreviewCache::memory(64 << 20));
        let kept = KeptThumb {
            cache: cache.clone(),
            generation: cache.generation(),
            alias: Hash128(0xA11A5),
            content_key: "kept-test".into(),
            settings_hash: 5,
            bucket,
            version,
            sensor: 3,
            terms: KeyTerms { denoise: 9, ..Default::default() },
            level: SourceLevel::Thumb,
            serve_larger: false,
            import_look: false,
            edited: None,
        };
        (cache, kept)
    }

    /// The renderer versions back a missing photo's thumbnail is looked for: this one and the 8 before it, no more, no
    /// less (the window is a documented contract, so the number is written here and not read from the constant).
    #[test]
    fn a_missing_photos_thumbnail_is_looked_for_eight_versions_back() {
        assert_eq!(KEPT_VERSIONS, 8, "the documented window");
        let version = 100u64;
        for embedded in [false, true] {
            for bucket in THUMB_SIZES {
                for back in 0..=12u64 {
                    let (cache, kept) = cache_and_kept(bucket, version);
                    let key = kept.kept_at(bucket, version - back).predicted();
                    cache.put(if embedded { embedded_thumb_key(key) } else { key }, Arc::new(Rgba8::new(7, 5)));
                    assert_eq!(kept.picture().is_some(), back <= 8, "bucket {bucket}, {back} versions back, camera JPEG {embedded}");
                }
            }
        }
        // another size of the same look serves too (this size first), at the edge of the window as well
        let (cache, kept) = cache_and_kept(256, version);
        cache.put(kept.kept_at(512, version - 8).predicted(), Arc::new(Rgba8::new(512, 3)));
        assert_eq!(kept.picture().map(|i| i.width), Some(512));
        cache.put(kept.kept_at(256, version - 8).predicted(), Arc::new(Rgba8::new(256, 3)));
        assert_eq!(kept.picture().map(|i| i.width), Some(256), "this size first");
        // a thumbnail of another look, photo, camera profile or sensor map is not this photo's
        for (what, key) in [
            ("settings", thumb_key(&kept.content_key, 6, 256, version, kept.sensor, kept.salt())),
            ("photo", thumb_key("other", kept.settings_hash, 256, version, kept.sensor, kept.salt())),
            ("sensor", thumb_key(&kept.content_key, kept.settings_hash, 256, version, 4, kept.salt())),
            ("salt", thumb_key(&kept.content_key, kept.settings_hash, 256, version, kept.sensor, 10)),
            ("future version", kept.kept_at(256, version + 1).predicted()),
        ] {
            let (cache, kept) = cache_and_kept(256, version);
            cache.put(key, Arc::new(Rgba8::new(7, 5)));
            assert!(kept.picture().is_none(), "{what}");
        }
        // the kept thumbnail itself wins over every older one
        let (cache, kept) = cache_and_kept(256, version);
        cache.put(kept.kept_at(256, version).predicted(), Arc::new(Rgba8::new(1, 1)));
        cache.put(Hash128(1), Arc::new(Rgba8::new(9, 9)));
        cache.put_latest(kept.generation, kept.alias, Hash128(1), Arc::new(Rgba8::new(9, 9)), false);
        assert_eq!(kept.picture().map(|i| i.width), Some(9));
        // a young app (fewer versions than the window) and the first one: nothing underflows
        for v in 0..=KEPT_VERSIONS + 1 {
            let (cache, kept) = cache_and_kept(128, v);
            assert!(kept.picture().is_none(), "version {v}, nothing cached");
            cache.put(kept.kept_at(128, 0).predicted(), Arc::new(Rgba8::new(2, 2)));
            assert_eq!(kept.picture().is_some(), v <= 8, "version {v}: the first version's thumbnail is {v} back");
        }
    }

    /// A thumbnail read from the preview source (a tight crop) has the stand-in in its key, and an offline photo expects a
    /// stand-in's: the pictures its original made while it was there are under the key of the photo's own file, and are
    /// found there, in the window of versions and at the other sizes too; so is a larger one that serves a phone's cell. A
    /// picture of another stand-in than the one expected, or from a newer version, is not this photo's picture.
    #[test]
    fn an_offline_photos_thumbnail_at_the_preview_level_finds_the_pictures_its_original_made() {
        let version = 100u64;
        for expected in [StandIn::SyncThumb, StandIn::SmartPreview] {
            let (cache, mut kept) = cache_and_kept(256, version);
            kept.level = SourceLevel::Preview;
            kept.terms = KeyTerms { stand_in: expected.term(), ..kept.terms };
            kept.serve_larger = true;
            let at = |bucket: usize, back: u64, from: StandIn| kept.kept_at(bucket, version - back).for_stand_in(from);
            assert_ne!(at(256, 0, StandIn::Own), kept.kept_at(256, version).predicted(), "{expected:?}: the keys differ at this level");
            assert!(kept.picture().is_none(), "{expected:?}: nothing kept");
            let other = if expected == StandIn::SyncThumb { StandIn::SmartPreview } else { StandIn::SyncThumb };
            cache.put(at(256, 0, other), Arc::new(Rgba8::new(3, 3)));
            assert!(kept.picture().is_none(), "{expected:?}: the picture of another stand-in is not this photo's");
            for back in [0, 5, 8] {
                let (cache, mut kept) = cache_and_kept(256, version);
                kept.level = SourceLevel::Preview;
                kept.terms = KeyTerms { stand_in: expected.term(), ..kept.terms };
                cache.put(kept.kept_at(256, version - back).for_stand_in(StandIn::Own), Arc::new(Rgba8::new(7, 5)));
                assert!(kept.picture().is_some(), "{expected:?}: made by the original {back} versions back");
                let (cache, mut kept) = cache_and_kept(256, version);
                kept.level = SourceLevel::Preview;
                kept.terms = KeyTerms { stand_in: expected.term(), ..kept.terms };
                cache.put(kept.kept_at(256, version - back).predicted(), Arc::new(Rgba8::new(7, 5)));
                assert!(kept.picture().is_some(), "{expected:?}: made by the stand-in expected, {back} versions back");
            }
            let larger: Vec<Hash128> = kept.larger_keys().collect();
            for bucket in THUMB_SIZES.into_iter().filter(|b| *b > 256) {
                for from in [StandIn::Own, expected] {
                    assert!(larger.contains(&kept.kept_at(bucket, version).for_stand_in(from)), "{expected:?}: {bucket} px made from {from:?}");
                }
            }
            assert!(!larger.contains(&at(256, 0, StandIn::Own)), "only the larger sizes");
        }
        // at the thumbnail level the term is not in a key: the two are one key, looked for once
        let (_, kept) = cache_and_kept(256, version);
        assert_eq!(kept.kept_at(256, version).for_stand_in(StandIn::Own), kept.kept_at(256, version).predicted());
        assert_eq!(kept.keys_at(256, version).count(), 1);
    }

    /// What `keep` writes beside the kept thumbnail: the 16-byte look key, the 8-byte size and the 8-byte settings hash, and when the kept thumbnail
    /// is written again (not for the same size or a smaller one of the same look; for a larger one, another look, a missing
    /// picture, and any record that is not this look's and size).
    #[test]
    fn the_kept_thumbnails_record_names_its_look_and_size_and_a_hostile_one_is_replaced() {
        let img = |w: usize| Arc::new(Rgba8::new(w, 1));
        let put = |cache: &Arc<PreviewCache>, real: u128, w: usize| {
            let k = Hash128(real);
            cache.put(k, img(w));
            (k, img(w))
        };
        let look_of = |k: &KeptThumb| thumb_key(&k.content_key, k.settings_hash, 0, k.version, k.sensor, k.salt()).0.to_le_bytes();
        let (cache, at256) = cache_and_kept(256, 40);
        let shown = |cache: &Arc<PreviewCache>, k: &KeptThumb| cache.get_latest(k.alias).map(|i| i.width);
        // written once: its look, then its size
        let (real, i) = put(&cache, 1, 11);
        at256.keep(real, i);
        let mut want = look_of(&at256).to_vec();
        want.extend_from_slice(&256u64.to_le_bytes());
        want.extend_from_slice(&at256.settings_hash.to_le_bytes());
        assert_eq!(
            cache.latest_meta(at256.alias).as_deref(),
            Some(&want[..]),
            "look key, then the size and the settings hash as 8 little-endian bytes each"
        );
        assert_eq!(shown(&cache, &at256), Some(11));
        // the same size again: not written (the size kept is not below this one's)
        let (real, i) = put(&cache, 2, 12);
        at256.keep(real, i);
        assert_eq!(shown(&cache, &at256), Some(11), "equal size keeps the picture it has");
        // a smaller one: not written
        let at128 = KeptThumb { bucket: 128, ..at256.clone() };
        let (real, i) = put(&cache, 3, 13);
        at128.keep(real, i);
        assert_eq!(shown(&cache, &at256), Some(11), "a smaller size keeps the larger picture");
        assert_eq!(cache.latest_meta(at256.alias).as_deref(), Some(&want[..]), "and its record");
        // a larger one: written, and the record names the larger size
        let at384 = KeptThumb { bucket: 384, ..at256.clone() };
        let (real, i) = put(&cache, 4, 14);
        at384.keep(real, i);
        assert_eq!(shown(&cache, &at256), Some(14), "a larger size replaces it");
        assert_eq!(cache.latest_meta(at256.alias).and_then(|r| r.get(16..24).map(<[u8]>::to_vec)), Some(384u64.to_le_bytes().to_vec()));
        // another look at a smaller size: written, the look is not the kept one's
        let other_look = KeptThumb { settings_hash: 6, bucket: 128, ..at256.clone() };
        let (real, i) = put(&cache, 5, 15);
        other_look.keep(real, i);
        assert_eq!(shown(&cache, &at256), Some(15), "another look replaces it whatever the sizes");
        assert_eq!(cache.latest_meta(at256.alias).as_deref().and_then(|r| r.get(..16)), Some(&look_of(&other_look)[..]));
        // a record that says the right look and size, but whose picture is gone: written again
        let (cache, at256) = cache_and_kept(256, 40);
        cache.put_latest_with(at256.generation, at256.alias, Hash128(99), img(1), false, Some(&want_record(&at256, 256)));
        assert!(!cache.has(at256.alias), "no picture behind the record");
        let (real, i) = put(&cache, 6, 16);
        at256.keep(real, i);
        assert_eq!(shown(&cache, &at256), Some(16), "a record alone keeps nothing");
        // records that are not this look's and size, whatever else is kept in the store (a placement record, a short or
        // a garbage one): never read as the look's, replaced by a record of the right length, and nothing panics
        let mut placement = placement_bytes(Some(&sample_placement())).expect("a placement");
        placement.truncate(24);
        let look = look_of(&at256).to_vec();
        let records: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("1 byte", vec![0]),
            ("15 bytes of the look", look[..15].to_vec()),
            ("16 bytes: the look, no size", look.clone()),
            ("23 bytes: the look, 7 bytes of a size", [&look[..], &256u64.to_le_bytes()[..7]].concat()),
            ("24 bytes of 0xFF", vec![0xFF; 24]),
            ("the look and the size, from before records named the settings", [&look[..], &256u64.to_le_bytes()[..]].concat()),
            ("the look and a size below this one's", [&look[..], &255u64.to_le_bytes()[..]].concat()),
            ("a placement's JSON", placement_bytes(Some(&sample_placement())).expect("a placement")),
            ("a placement's JSON cut at 24 bytes", placement),
        ];
        for (what, record) in records {
            let (cache, kept) = cache_and_kept(256, 40);
            let (old, i) = put(&cache, 7, 21);
            cache.put_latest_with(kept.generation, kept.alias, old, i, false, Some(&record));
            let (real, i) = put(&cache, 8, 22);
            kept.keep(real, i);
            assert_eq!(shown(&cache, &kept), Some(22), "{what}: replaced");
            let mut want = look_of(&kept).to_vec();
            want.extend_from_slice(&256u64.to_le_bytes());
            want.extend_from_slice(&kept.settings_hash.to_le_bytes());
            assert_eq!(cache.latest_meta(kept.alias).as_deref(), Some(&want[..]), "{what}: with a record of its own");
        }
    }

    /// (the record `keep` writes for `k` at `size`)
    fn want_record(k: &KeptThumb, size: u64) -> Vec<u8> {
        let mut r = thumb_key(&k.content_key, k.settings_hash, 0, k.version, k.sensor, k.salt()).0.to_le_bytes().to_vec();
        r.extend_from_slice(&size.to_le_bytes());
        r.extend_from_slice(&k.settings_hash.to_le_bytes());
        r
    }

    fn sample_placement() -> crate::placement::Placement {
        crate::placement::Placement {
            uv_to_norm: [0.5, 0.0, 0.25, 0.0, 0.5, 0.125],
            warp: 7,
            look: crate::placement::Look {
                family: 11,
                light: [0.5, -0.25, 0.0, 0.0, 0.0, 0.0],
                wb: [1.0, 5200.0, 8.0],
                color: [0.0, 0.1],
                as_shot: false,
            },
            aspect: 1.5,
        }
    }

    /// The placement kept with a latest picture is read back only when it is whole: every cut of it, other records of the
    /// store (a kept thumbnail's 24 bytes), garbage and a record with a number that is not one are no placement, and
    /// a placement that holds a non-finite number is never kept as geometry to stand in with.
    #[test]
    fn a_placement_record_is_read_back_whole_or_not_at_all() {
        let p = sample_placement();
        let bytes = placement_bytes(Some(&p)).expect("a placement");
        assert_eq!(placement_from(Some(&bytes)), Some(p), "round trip");
        assert_eq!((placement_bytes(None), placement_from(None)), (None, None), "none kept, none read");
        // every strict prefix is unreadable (a record cut short is never applied as the geometry it started to say)
        for n in 0..bytes.len() {
            assert_eq!(placement_from(Some(&bytes[..n])), None, "cut at {n} of {}", bytes.len());
        }
        // anything after the record spoils it
        for tail in [&b"x"[..], b"{}", b"\0"] {
            assert_eq!(placement_from(Some(&[&bytes[..], tail].concat())), None, "{tail:?} appended");
        }
        let text = String::from_utf8(bytes.clone()).expect("JSON");
        let hostile: Vec<(&str, Vec<u8>)> = vec![
            ("empty", Vec::new()),
            ("null", b"null".to_vec()),
            ("an empty object", b"{}".to_vec()),
            ("an array", b"[]".to_vec()),
            ("a bare number", b"1.5".to_vec()),
            ("NaN", b"NaN".to_vec()),
            ("0xFF", vec![0xFF; 4096]),
            ("a kept thumbnail's record", [vec![0xAB; 16], 256u64.to_le_bytes().to_vec()].concat()),
            ("a corner that is not a number", text.replacen("0.5", "\"x\"", 1).into_bytes()),
            ("a corner that is NaN", text.replacen("0.5", "NaN", 1).into_bytes()),
            ("a warp below zero", text.replacen("\"warp\":7", "\"warp\":-7", 1).into_bytes()),
            ("a warp that is a fraction", text.replacen("\"warp\":7", "\"warp\":7.5", 1).into_bytes()),
            ("no shape", text.replacen(",\"aspect\":1.5", "", 1).into_bytes()),
            ("the corners one short", text.replacen("[0.5,0.0,0.25,0.0,0.5,0.125]", "[0.5,0.0,0.25,0.0,0.5]", 1).into_bytes()),
            ("deeply nested", [vec![b'['; 100_000], vec![b']'; 100_000]].concat()),
        ];
        for (what, record) in hostile {
            assert_eq!(placement_from(Some(&record)), None, "{what}");
        }
        // a number far out of range is no number or a finite one, never a non-finite corner
        for huge in ["1e999", "-1e999", "1e308", "123456789012345678901234567890"] {
            let record = text.replacen("0.25", huge, 1).into_bytes();
            if let Some(got) = placement_from(Some(&record)) {
                assert!(got.uv_to_norm.iter().all(|v| v.is_finite()), "{huge}");
            }
        }
        // a placement made of non-finite numbers is written so that it is not read back as one (JSON has no NaN)
        for (what, bad) in [
            ("a corner", crate::placement::Placement { uv_to_norm: [f64::NAN, 0.0, 0.0, 0.0, 1.0, 0.0], ..p }),
            ("the shape", crate::placement::Placement { aspect: f32::INFINITY, ..p }),
            ("the look", crate::placement::Placement { look: crate::placement::Look { wb: [0.0, f32::NAN, 0.0], ..p.look }, ..p }),
        ] {
            let written = placement_bytes(Some(&bad));
            let back = placement_from(written.as_deref());
            assert!(
                back.is_none_or(|b| b.uv_to_norm.iter().all(|v| v.is_finite()) && b.aspect.is_finite() && b.look.wb.iter().all(|v| v.is_finite())),
                "{what}: {back:?}"
            );
        }
    }
}
