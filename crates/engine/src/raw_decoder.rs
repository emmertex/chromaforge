//! Which raw decoder reads each camera body's files: **Auto**, the app's own decoder (`lcc-raw`), **LibRaw** or
//! **dnglab** (its pure-Rust `rawler` library).
//!
//! The person's choice is kept per camera (the library label, [`lcc_catalog::camera_label`] of the file's Exif make
//! and model) in the library preferences (`library.preferences` `rawDecoder`) and installed here
//! ([`install_choices`]), the way the default camera profiles are. Only the reading of the file changes: whichever
//! decoder reads it, the mosaic is demosaiced, coloured and developed by the app's own (pure Rust) pipeline.
//!
//! LibRaw itself is not part of the app (it is C++): a host that can run it hands a [`Backend`] to
//! [`install_libraw`]. dnglab's decoder is Rust, built in with the engine's `dnglab` feature (the desktop app and the
//! CLI; not the web build, where a panic in a decoder can't be caught), or installed with [`install_dnglab`]. Where a
//! chosen decoder is missing, the camera is read by `lcc-raw` and the Settings panel says that decoder is not
//! available.
//!
//! - **Auto** (the default, and every camera without a choice): `lcc-raw`, exactly as before; a file it refuses as an
//!   unsupported variant goes to LibRaw, then dnglab, whichever are available, else to the embedded preview as before.
//! - **lcc-raw**: `lcc-raw` only, never another decoder.
//! - **LibRaw** / **dnglab**: that decoder first; when it fails (or is not available) the file is read by `lcc-raw`.
//!
//! A backend returns the file's mosaic as a [`Frame`]; [`Frame::into_raw_image`] checks it as hostile input and fills
//! in what the decoder doesn't say (metadata, orientation, embedded lens corrections, default crop) from `lcc-raw`'s
//! header probe of the same file when that agrees on the sensor geometry.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use serde::{Deserialize, Serialize};

/// A camera's raw decoder choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decoder {
    /// `lcc-raw`, with LibRaw for the files it can't read (when LibRaw is available).
    #[default]
    Auto,
    /// The app's own decoder only.
    Lcc,
    /// LibRaw, with `lcc-raw` when LibRaw fails or is not available.
    Libraw,
    /// dnglab (`rawler`), with `lcc-raw` when it fails or is not available.
    Dnglab,
}

impl Decoder {
    pub const ALL: [Decoder; 4] = [Decoder::Auto, Decoder::Lcc, Decoder::Libraw, Decoder::Dnglab];

    pub fn id(self) -> &'static str {
        match self {
            Decoder::Auto => "auto",
            Decoder::Lcc => "lcc",
            Decoder::Libraw => "libraw",
            Decoder::Dnglab => "dnglab",
        }
    }

    /// An id as a person may type it (`auto`, `lcc`, `lcc-raw`, `lccraw`, `libraw`, `dnglab`, `rawler`), any case.
    pub fn parse(s: &str) -> Option<Decoder> {
        match s.trim().to_ascii_lowercase().replace(['-', '_', ' '], "").as_str() {
            "auto" | "" | "default" => Some(Decoder::Auto),
            "lcc" | "lccraw" | "builtin" => Some(Decoder::Lcc),
            "libraw" => Some(Decoder::Libraw),
            "dnglab" | "rawler" => Some(Decoder::Dnglab),
            _ => None,
        }
    }
}

/// A raw file's mosaic as another decoder (LibRaw, dnglab) unpacked it, before any processing: no black subtraction,
/// scaling, white balance or demosaic.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// Full sensor data dimensions, masked borders included (LibRaw `raw_width` × `raw_height`).
    pub width: usize,
    pub height: usize,
    /// `width × height` samples, row-major.
    pub data: Vec<u16>,
    /// The colour filter pattern anchored at sample (0, 0); `None` for a monochrome sensor.
    pub cfa: Option<lcc_raw::Cfa>,
    pub bits: u32,
    /// Black level, anchored at the active area's top-left corner (LibRaw `black` + `cblack`).
    pub black: lcc_raw::BlackLevel,
    /// Clip level (LibRaw `maximum`).
    pub white: f32,
    /// The image area within the data (LibRaw `left_margin`, `top_margin`, `width`, `height`).
    pub active_area: lcc_raw::Rect,
    /// The default crop within the image area, when the decoder knows one (dnglab's camera data); used only when
    /// `lcc-raw`'s header probe doesn't see the same image area.
    pub crop: Option<lcc_raw::Rect>,
    /// As-shot white balance multipliers, green = 1 (LibRaw `cam_mul`), when known.
    pub wb_multipliers: Option<[f32; 3]>,
    /// XYZ (D65) → camera matrix (LibRaw `cam_xyz`), when the decoder knows one; used only when the app has none.
    pub xyz_to_camera: Option<lcc_raw::Mat3>,
}

/// The largest frame accepted from a backend (samples): 600 MP, above any sensor made.
const MAX_SAMPLES: usize = 600_000_000;

impl Frame {
    /// The frame as the app's [`lcc_raw::RawImage`]: checked (sizes, CFA, levels), with the file's metadata,
    /// orientation, opcodes and crop taken from `lcc-raw`'s header probe of `bytes` when it reads the same sensor
    /// area, else from its Exif.
    pub fn into_raw_image(self, bytes: &[u8]) -> Result<lcc_raw::RawImage, String> {
        let Frame { width, height, data, cfa, bits, black, white, active_area, crop, wb_multipliers, xyz_to_camera } = self;
        let samples = width.checked_mul(height).ok_or("the decoder's frame size overflows")?;
        if width == 0 || height == 0 || samples > MAX_SAMPLES {
            return Err(format!("the decoder's frame is {width} x {height}, outside the sizes the app reads"));
        }
        if data.len() != samples {
            return Err(format!("the decoder's frame has {} samples for {width} x {height}", data.len()));
        }
        if let Some(c) = &cfa {
            let cells = c.width.checked_mul(c.height).unwrap_or(0);
            if c.width == 0 || c.height == 0 || c.width > 16 || c.height > 16 || c.pattern.len() != cells || c.pattern.iter().any(|&p| p > 2) {
                return Err("the decoder's frame has an unusable colour filter pattern".into());
            }
        }
        let a = active_area;
        let fits = a.width > 0
            && a.height > 0
            && a.x.checked_add(a.width).is_some_and(|r| r <= width)
            && a.y.checked_add(a.height).is_some_and(|b| b <= height);
        if !fits {
            return Err("the decoder's frame has its image area outside its data".into());
        }
        let black_ok = black.repeat_rows > 0
            && black.repeat_cols > 0
            && black.repeat_rows <= 16
            && black.repeat_cols <= 16
            && black.values.len() == black.repeat_rows * black.repeat_cols
            && black.values.iter().chain(&black.delta_h).chain(&black.delta_v).all(|v| v.is_finite());
        if !black_ok || !white.is_finite() || white <= black.mean() || white > 65535.0 {
            return Err(format!("the decoder's frame has unusable levels (black {}, white {white})", black.mean()));
        }
        let wb_multipliers = wb_multipliers.filter(|m| m.iter().all(|v| v.is_finite() && *v > 0.0));
        let xyz_to_camera = xyz_to_camera.filter(|m| m.0.iter().flatten().all(|v| v.is_finite()) && m.0.iter().flatten().any(|v| *v != 0.0));

        // what the decoder doesn't describe comes from the app's own reading of the headers, when it sees the same area
        let header = lcc_raw::probe_info(bytes).ok();
        let same_area = header.as_ref().is_some_and(|h| h.active_area.width == a.width && h.active_area.height == a.height);
        let metadata = header.as_ref().map(|h| h.metadata.clone()).unwrap_or_else(|| lcc_meta::extract(bytes));
        let orientation = header.as_ref().map(|h| h.orientation).or(metadata.orientation).unwrap_or(lcc_raw::Orientation::Normal);
        let format = header.as_ref().map(|h| h.format).or_else(|| lcc_raw::probe(bytes)).unwrap_or(lcc_raw::RawFormat::OtherTiff);
        let mut color = header.as_ref().map(|h| h.color.clone()).unwrap_or_default();
        // the decoder's matrix is the last resort: the file's own comes first, then the app's camera table (applied later, and
        // only when the file has none), so a body the app knows keeps its measured matrices on this path as on lcc-raw's
        if !lcc_raw::color::has_matrix(&color)
            && !app_table_has_matrix(metadata.make.as_deref(), metadata.model.as_deref())
            && let Some(m) = xyz_to_camera
        {
            color.color_matrix = [Some(m), None];
            color.illuminant = [21, 0]; // D65
        }
        let (crop, opcodes, lens_metadata, pixel_aspect) = match header.filter(|_| same_area) {
            Some(h) => (h.crop, h.opcodes, h.lens_metadata, h.pixel_aspect),
            None => (crop.unwrap_or(lcc_raw::Rect::new(0, 0, a.width, a.height)), Default::default(), Default::default(), 1.0),
        };
        let wb_multipliers = wb_multipliers.map(|m| {
            let g = if m[1] > 0.0 { m[1] } else { 1.0 };
            [m[0] / g, 1.0, m[2] / g]
        });
        Ok(lcc_raw::RawImage {
            format,
            width,
            height,
            cpp: 1,
            data: lcc_raw::RawData::U16(data),
            cfa,
            bits: bits.clamp(1, 16),
            black,
            white: vec![white],
            active_area: a,
            crop: crop.clipped(a.width, a.height),
            orientation,
            color,
            wb_multipliers,
            linearized: false,
            pixel_aspect: if pixel_aspect.is_finite() && pixel_aspect > 0.0 { pixel_aspect } else { 1.0 },
            opcodes,
            metadata,
            lens_metadata,
        })
    }
}

/// Whether the app's own camera table has colour matrices for this body (`lcc-camdb`'s database and the measured spectral
/// table, as the colour model reads them): then a raw without matrices of its own takes those, not LibRaw's.
fn app_table_has_matrix(make: Option<&str>, model: Option<&str>) -> bool {
    let Some(model) = model else { return false };
    lcc_raw::spectral::find(make, model).is_some() || lcc_camdb::find(make, model).is_some_and(|e| lcc_raw::color::has_matrix(&e.color_data()))
}

/// Something that runs another decoder (LibRaw, dnglab) on a file's bytes (see [`install_libraw`], [`install_dnglab`]).
pub trait Backend: Send + Sync {
    /// Shown in Settings and logs, e.g. `LibRaw 0.22`.
    fn name(&self) -> String;
    /// The file's unpacked mosaic, or why the decoder can't read it.
    fn decode(&self, bytes: &[u8]) -> Result<Frame, String>;
}

fn choices() -> &'static RwLock<BTreeMap<String, Decoder>> {
    static R: OnceLock<RwLock<BTreeMap<String, Decoder>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

fn libraw_slot() -> &'static RwLock<Option<Arc<dyn Backend>>> {
    static R: OnceLock<RwLock<Option<Arc<dyn Backend>>>> = OnceLock::new();
    R.get_or_init(|| RwLock::new(built_in()))
}

/// The LibRaw this build links (the `libraw` feature with LibRaw found at build time), if any.
fn built_in() -> Option<Arc<dyn Backend>> {
    #[cfg(feature = "libraw")]
    if lcc_libraw::available() {
        return Some(Arc::new(Linked));
    }
    None
}

fn dnglab_slot() -> &'static RwLock<Option<Arc<dyn Backend>>> {
    static R: OnceLock<RwLock<Option<Arc<dyn Backend>>>> = OnceLock::new();
    R.get_or_init(|| RwLock::new(linked_dnglab()))
}

/// dnglab, when this build has it (the `dnglab` feature).
fn linked_dnglab() -> Option<Arc<dyn Backend>> {
    #[cfg(feature = "dnglab")]
    return Some(Arc::new(Dnglab));
    #[cfg(not(feature = "dnglab"))]
    None
}

/// dnglab's `rawler` built into the app (`lcc-dnglab`).
#[cfg(feature = "dnglab")]
struct Dnglab;

#[cfg(feature = "dnglab")]
impl Backend for Dnglab {
    fn name(&self) -> String {
        lcc_dnglab::name()
    }
    fn decode(&self, bytes: &[u8]) -> Result<Frame, String> {
        let u = lcc_dnglab::decode(bytes)?;
        let [x, y, w, h] = u.image_area;
        let crop = u.crop.map(|[cx, cy, cw, ch]| lcc_raw::Rect::new(cx, cy, cw, ch));
        Ok(Frame {
            width: u.width,
            height: u.height,
            data: u.data,
            cfa: u.pattern.map(|p| lcc_raw::Cfa { width: p.width, height: p.height, pattern: p.colors }),
            bits: u.bits,
            black: lcc_raw::BlackLevel { repeat_rows: u.black.rows, repeat_cols: u.black.cols, values: u.black.values, ..Default::default() },
            white: u.white,
            active_area: lcc_raw::Rect::new(x, y, w, h),
            crop,
            wb_multipliers: u.as_shot,
            xyz_to_camera: u.xyz_to_camera.map(lcc_raw::Mat3),
        })
    }
}

/// LibRaw linked into the app (`lcc-libraw`).
#[cfg(feature = "libraw")]
struct Linked;

#[cfg(feature = "libraw")]
impl Backend for Linked {
    fn name(&self) -> String {
        lcc_libraw::version().unwrap_or_else(|| "LibRaw".into())
    }
    fn decode(&self, bytes: &[u8]) -> Result<Frame, String> {
        Ok(Frame::from_libraw(lcc_libraw::decode(bytes)?))
    }
}

#[cfg(feature = "libraw")]
impl Frame {
    fn from_libraw(u: lcc_libraw::Unpacked) -> Frame {
        let [x, y, w, h] = u.image_area;
        Frame {
            width: u.width,
            height: u.height,
            data: u.data,
            cfa: u.pattern.map(|p| lcc_raw::Cfa { width: p.width, height: p.height, pattern: p.colors }),
            bits: u.bits,
            black: lcc_raw::BlackLevel { repeat_rows: u.black.rows, repeat_cols: u.black.cols, values: u.black.values, ..Default::default() },
            white: u.white,
            active_area: lcc_raw::Rect::new(x, y, w, h),
            crop: None,
            wb_multipliers: u.as_shot,
            xyz_to_camera: u.xyz_to_camera.map(lcc_raw::Mat3),
        }
    }
}

/// Whether this build can run LibRaw at all: false on the web and Android, and in desktop builds made without it.
/// The Settings panel greys the LibRaw choice out then.
pub fn libraw_built_in() -> bool {
    libraw().is_some()
}

/// [`refresh_key`] once the built-in backend is known, so the first key already counts it.
fn ensure_key() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(refresh_key);
}

/// [`key`]: a hash of the choices and the backends' names, 0 with none, stable from one run to the next (it is in
/// the thumbnail cache's keys on disk).
static KEY: AtomicU64 = AtomicU64::new(0);

fn refresh_key() {
    let map = choices().read().unwrap_or_else(PoisonError::into_inner).clone();
    let names = [libraw_name(), dnglab_name()];
    let key = if map.is_empty() && names.iter().all(Option::is_none) {
        0
    } else {
        // FNV-1a over the choices and the backend's name
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let text = map.iter().map(|(c, d)| format!("{c}={};", d.id())).collect::<String>()
            + "|"
            + names[0].as_deref().unwrap_or_default()
            + "|"
            + names[1].as_deref().unwrap_or_default();
        for b in text.bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        h.max(1)
    };
    KEY.store(key, Ordering::Relaxed);
}

/// A camera label as matched: words upper-cased and single-spaced.
pub fn camera_key(camera: &str) -> String {
    camera.split_whitespace().map(str::to_uppercase).collect::<Vec<_>>().join(" ")
}

/// Install the person's choices, camera label → decoder (replaces the previous ones; `Auto` entries are dropped).
pub fn install_choices<'a>(list: impl IntoIterator<Item = (&'a String, &'a Decoder)>) {
    let map: BTreeMap<String, Decoder> =
        list.into_iter().filter(|(_, d)| **d != Decoder::Auto).map(|(c, d)| (camera_key(c), *d)).filter(|(c, _)| !c.is_empty()).collect();
    *choices().write().unwrap_or_else(PoisonError::into_inner) = map;
    refresh_key();
}

/// Install (or remove, `None`) the LibRaw backend.
pub fn install_libraw(backend: Option<Arc<dyn Backend>>) {
    *libraw_slot().write().unwrap_or_else(PoisonError::into_inner) = backend;
    refresh_key();
}

/// Install (or remove, `None`) the dnglab backend.
pub fn install_dnglab(backend: Option<Arc<dyn Backend>>) {
    *dnglab_slot().write().unwrap_or_else(PoisonError::into_inner) = backend;
    refresh_key();
}

/// The dnglab backend's name, when one is installed.
pub fn dnglab_name() -> Option<String> {
    dnglab().map(|b| b.name())
}

/// Whether this build can run dnglab: false on the web and in builds made without the `dnglab` feature.
pub fn dnglab_built_in() -> bool {
    dnglab().is_some()
}

fn dnglab() -> Option<Arc<dyn Backend>> {
    dnglab_slot().read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// The LibRaw backend's name, when one is installed.
pub fn libraw_name() -> Option<String> {
    libraw().map(|b| b.name())
}

fn libraw() -> Option<Arc<dyn Backend>> {
    libraw_slot().read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// What reads one camera's files, as a value that can be kept: the choice made for the camera when the reader was
/// made, and a number for that choice and the decoders there are ([`Reader::key`]). A job that names its product or its
/// cached frame by the reader and decodes with it ([`decode_with`]) names what it reads: a choice changed in between
/// cannot leave a picture named for one decoder holding another's mosaic. The number moves only when *this camera's*
/// choice (or a decoder's availability) does, not when another camera's does ([`key`] is every camera's).
///
/// A reader of no camera (an empty label: a photo whose camera the catalog does not know) keeps no choice: it decides
/// from the file when it reads, as [`decode`] does, and its number is [`key`]'s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reader {
    /// The camera's choice then; `None`: not a known camera, [`decode`] decides from the file.
    choice: Option<Decoder>,
    key: u64,
}

impl Reader {
    /// A number for what this reader reads with: 0 for a known camera on Auto with no other decoder to hand a file to
    /// (the number the cache keys had before decoders could be chosen), else a hash of the choice and the decoders'
    /// names; for a reader of no camera, [`key`].
    pub fn key(&self) -> u64 {
        self.key
    }

    /// The choice kept for the camera; `None` for a reader of no camera.
    pub fn choice(&self) -> Option<Decoder> {
        self.choice
    }
}

impl Default for Reader {
    /// The reader of no camera ([`reader_for`] of an empty label).
    fn default() -> Self {
        reader_for("")
    }
}

/// The reader of the camera with library label `camera` (as chosen now).
pub fn reader_for(camera: &str) -> Reader {
    if camera_key(camera).is_empty() {
        return Reader { choice: None, key: key() };
    }
    let choice = choice_for(camera);
    let names = [libraw_name(), dnglab_name()];
    let key = if choice == Decoder::Auto && names.iter().all(Option::is_none) {
        0
    } else {
        // FNV-1a over the choice and the decoders' names (as [`key`] does over every camera's choice)
        let text = format!("{}|{}|{}", choice.id(), names[0].as_deref().unwrap_or_default(), names[1].as_deref().unwrap_or_default());
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in text.bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        h.max(1)
    };
    Reader { choice: Some(choice), key }
}

/// [`decode`] with the choice `reader` kept (the decoders available are the ones installed now).
pub fn decode_with(bytes: &[u8], reader: &Reader) -> lcc_raw::Result<lcc_raw::RawImage> {
    match reader.choice {
        None => decode(bytes),
        Some(choice) => decode_as(bytes, choice, libraw().as_deref(), dnglab().as_deref()).map(|(r, _)| r),
    }
}

/// The choice for a camera label (`Auto` when it has none).
pub fn choice_for(camera: &str) -> Decoder {
    choice_in(&choices().read().unwrap_or_else(PoisonError::into_inner), camera)
}

/// The choice for a camera label in a map keyed by [`camera_key`].
fn choice_in(map: &BTreeMap<String, Decoder>, camera: &str) -> Decoder {
    map.get(&camera_key(camera)).copied().unwrap_or_default()
}

/// Changes whenever a choice or a backend changes: part of the decode and render cache keys, so pictures read by
/// another decoder are not reused. 0 with no choices and no other decoder (the cache keys are then what they were before
/// decoders could be chosen).
pub fn key() -> u64 {
    ensure_key();
    KEY.load(Ordering::Relaxed)
}

/// Whether this file's camera reads with lcc-raw (no choice, Auto or lcc-raw): only then does a reduced decode of
/// it ([`lcc_raw::decode_reduced`], a C-RAW CR3's coarsest wavelet levels) give the same levels and colour as the
/// full decode its other pictures come from. A camera set to LibRaw or dnglab decodes whole every time.
pub fn reads_with_lcc(bytes: &[u8]) -> bool {
    let camera = {
        if choices().read().unwrap_or_else(PoisonError::into_inner).is_empty() {
            return true;
        }
        let m = lcc_meta::extract(bytes);
        lcc_catalog::camera_label(m.make.as_deref().unwrap_or_default(), m.model.as_deref().unwrap_or_default())
    };
    matches!(choice_for(&camera), Decoder::Auto | Decoder::Lcc)
}

/// The decoder that read a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Used {
    Lcc,
    Libraw,
    Dnglab,
}

/// Decode a raw file with its camera's decoder (see the module docs). With no choices and no other decoder this is
/// [`lcc_raw::decode`].
pub fn decode(bytes: &[u8]) -> lcc_raw::Result<lcc_raw::RawImage> {
    decode_reporting(bytes).map(|(r, _)| r)
}

/// [`decode`], saying which decoder read the file.
pub fn decode_reporting(bytes: &[u8]) -> lcc_raw::Result<(lcc_raw::RawImage, Used)> {
    decode_reporting_with(bytes, lcc_raw::decode)
}

/// [`decode`] as a photo on process number `process` reads a file: processes V1 to V14 read a Sony "12-bit uncompressed"
/// ARW's levels as they always did ([`lcc_raw::decode_v8_levels`]), V17 on as `lcc-raw` now reads them. Another decoder's
/// choice is the same for every process.
pub fn decode_at(bytes: &[u8], process: u32) -> lcc_raw::Result<lcc_raw::RawImage> {
    let read = match crate::camera_preview::FitGen::of_process(process) {
        crate::camera_preview::FitGen::V14 => lcc_raw::decode_v8_levels,
        crate::camera_preview::FitGen::V17 | crate::camera_preview::FitGen::Current => lcc_raw::decode,
    };
    decode_reporting_with(bytes, read).map(|(r, _)| r)
}

/// [`decode_reporting`] with `lcc` as the read by `lcc-raw` itself.
fn decode_reporting_with(bytes: &[u8], lcc: fn(&[u8]) -> lcc_raw::Result<lcc_raw::RawImage>) -> lcc_raw::Result<(lcc_raw::RawImage, Used)> {
    let (libraw, dnglab) = (libraw(), dnglab());
    let any_choice = !choices().read().unwrap_or_else(PoisonError::into_inner).is_empty();
    if libraw.is_none() && dnglab.is_none() && !any_choice {
        return lcc(bytes).map(|r| (r, Used::Lcc));
    }
    let choice = if any_choice {
        let m = lcc_meta::extract(bytes);
        choice_for(&lcc_catalog::camera_label(m.make.as_deref().unwrap_or_default(), m.model.as_deref().unwrap_or_default()))
    } else {
        Decoder::Auto
    };
    decode_as_with(bytes, choice, libraw.as_deref(), dnglab.as_deref(), lcc)
}

/// The file's description, as the decoder that will develop it sees it: `lcc-raw`'s header probe, and for a variant it
/// refuses as unsupported, the frame another decoder (LibRaw, dnglab, as [`decode`] would pick it) reads. Without this
/// an import or Reload marks such a file preview-only from the header probe alone and [`decode`]'s fallback is never
/// reached (e.g. Canon EOS R6 Mark II RAW burst frames: CRX encoding 3, which LibRaw reads). Costs a full decode, only
/// for those files; when no other decoder reads it the refusal stands.
pub fn probe_info(bytes: &[u8]) -> lcc_raw::Result<lcc_raw::RawInfo> {
    probe_info_by(bytes, || decode_reporting(bytes))
}

/// [`probe_info`], with `decode` as the read of a variant `lcc-raw` refuses (called only then).
fn probe_info_by(bytes: &[u8], decode: impl FnOnce() -> lcc_raw::Result<(lcc_raw::RawImage, Used)>) -> lcc_raw::Result<lcc_raw::RawInfo> {
    match lcc_raw::probe_info(bytes) {
        Err(lcc_raw::RawError::Unsupported(why)) => match decode() {
            Ok((raw, used)) if used != Used::Lcc => Ok(raw.into_info()),
            _ => Err(lcc_raw::RawError::Unsupported(why)),
        },
        other => other,
    }
}

/// Decode `bytes` as `choice` says, with `libraw` and `dnglab` as those decoders (`None`: not available).
pub fn decode_as(
    bytes: &[u8],
    choice: Decoder,
    libraw: Option<&dyn Backend>,
    dnglab: Option<&dyn Backend>,
) -> lcc_raw::Result<(lcc_raw::RawImage, Used)> {
    decode_as_with(bytes, choice, libraw, dnglab, lcc_raw::decode)
}

/// [`decode_as`] with `lcc_read` as the read by `lcc-raw` itself.
fn decode_as_with(
    bytes: &[u8],
    choice: Decoder,
    libraw: Option<&dyn Backend>,
    dnglab: Option<&dyn Backend>,
    lcc_read: fn(&[u8]) -> lcc_raw::Result<lcc_raw::RawImage>,
) -> lcc_raw::Result<(lcc_raw::RawImage, Used)> {
    let lcc = || lcc_read(bytes).map(|r| (r, Used::Lcc));
    let with = |b: &dyn Backend| -> Result<lcc_raw::RawImage, String> { b.decode(bytes)?.into_raw_image(bytes) };
    // the chosen decoder first, lcc-raw when it fails or is missing
    let chosen = |b: Option<&dyn Backend>, used: Used, what: &str| match b {
        None => {
            log::info!("raw decoder: {what} is chosen for this camera but not available here; reading the file with lcc-raw");
            lcc()
        }
        Some(b) => match with(b) {
            Ok(r) => Ok((r, used)),
            Err(e) => {
                log::warn!("raw decoder: {} could not read the file ({e}); reading it with lcc-raw", b.name());
                lcc()
            }
        },
    };
    match choice {
        Decoder::Lcc => lcc(),
        Decoder::Libraw => chosen(libraw, Used::Libraw, "LibRaw"),
        Decoder::Dnglab => chosen(dnglab, Used::Dnglab, "dnglab"),
        Decoder::Auto => match lcc_read(bytes) {
            Ok(r) => Ok((r, Used::Lcc)),
            // a variant lcc-raw refuses goes to LibRaw, then dnglab; when neither reads it the refusal stands
            Err(lcc_raw::RawError::Unsupported(why)) => {
                for (b, used) in [(libraw, Used::Libraw), (dnglab, Used::Dnglab)] {
                    let Some(b) = b else { continue };
                    match with(b) {
                        Ok(r) => return Ok((r, used)),
                        Err(e) => log::info!("raw decoder: {} could not read an unsupported variant either ({e})", b.name()),
                    }
                }
                Err(lcc_raw::RawError::Unsupported(why))
            }
            Err(e) => Err(e),
        },
    }
}

#[cfg(test)]
#[path = "tests_raw_decoder.rs"]
mod tests;
