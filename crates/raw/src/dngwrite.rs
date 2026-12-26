//! Writing DNG files from a [`RawImage`] (uncompressed or lossless-JPEG tiles), used for DNG export and for
//! bit-exact decoder round-trip tests. The raw image is stored in IFD0 (allowed by DNG 1.7 §"File Structure").

use crate::{RawData, RawError, RawImage, Result, ljpeg, opcodes};
use lcc_color::Mat3;
use lcc_tiff::tags::{self as t, compression, photometric};
use lcc_tiff::writer::{rational, srational};
use lcc_tiff::{ByteOrder, IfdBuilder, ImageData, TiffWriter, Value};
use rayon::prelude::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DngCompression {
    /// Uncompressed 16-bit words (integer data) or 32-bit floats.
    Uncompressed,
    /// Lossless JPEG tiles of `tile × tile` pixels (`tile` even, at most 2048: a larger one is refused). CFA tiles are encoded as
    /// two interleaved components of half the tile width (the common DNG layout), linear data with one component per sample.
    /// Lossless JPEG codes integers: floating-point data is written as uncompressed 32-bit floats instead (as it is for
    /// [`DngCompression::Uncompressed`]; only [`DngCompression::Deflate`] compresses floats).
    Lj92 { tile: u32 },
    /// Deflate (zlib) tiles of `tile × tile` pixels (`tile` is rounded down to a multiple of 16 and held to 16..=2048).
    /// Floating-point data is stored as 16-bit (`half`) or 32-bit IEEE floats with the floating-point predictor (TIFF predictor 3, Adobe TIFF Technical Note 3);
    /// integer data with horizontal differencing (predictor 2). 16-bit float is what HDR merges usually use.
    Deflate { tile: u32, half: bool },
    /// Lossy DNG (DNG 1.4 compression 34892): the raw data demosaiced to linear camera RGB (with `OpcodeList3`
    /// and the default crop applied), scaled down to at most `long_edge` pixels on the long side when given,
    /// then stored as 8-bit baseline JPEG tiles of `tile × tile` pixels (`tile` as for Deflate) at JPEG `quality` (1–100). The 8-bit
    /// codes follow a 1/2.2 power curve that a `LinearizationTable` maps back to linear 16-bit values, so
    /// shadows keep their precision. The colour tags (matrices, white balance, profile look) are kept. The file has no opcode
    /// lists of its own, so a raw whose lists were not read whole ([`crate::OpcodeLists::unread`]) is written all the same,
    /// where every other compression refuses it ([`crate::RawError::OpcodesUnread`]).
    LossyJpeg { tile: u32, quality: u8, long_edge: Option<u32> },
}

/// Gamma of the 8-bit codes in a lossy DNG (own choice: perceptually close to even steps, like sRGB).
const LOSSY_GAMMA: f64 = 2.2;

/// The 256-entry `LinearizationTable` of a lossy DNG: code → linear 16-bit value.
fn lossy_linearization() -> Vec<u16> {
    (0..256u32).map(|i| ((i as f64 / 255.0).powf(LOSSY_GAMMA) * 65535.0).round() as u16).collect()
}

/// The 8-bit code (0–255) of one linear sample of a lossy DNG's picture on the [`LOSSY_GAMMA`] curve (`inv` its reciprocal):
/// the shared finite rule first ([`lcc_raster::finite_sample`]: +infinity is the brightest value, NaN and -infinity black),
/// then held to 0..=1.
fn lossy_code(v: f32, inv: f32) -> u16 {
    (lcc_raster::finite_sample(v).clamp(0.0, 1.0).powf(inv) * 255.0).round() as u16
}

/// A float sample as a half-float DNG stores it: [`lcc_raster::half_range_sample`] (the shared finite rule, then held to the
/// half range). Negative values within the range stay (black-subtracted raw data); callers whose data has none hold it to 0
/// as well.
fn half_sample(v: f32) -> f32 {
    lcc_raster::half_range_sample(v)
}

/// The image a lossy DNG stores: `raw` developed to linear camera RGB (white = 1), scaled to fit
/// `long_edge`, as 8-bit codes (in `u16` samples) on the [`LOSSY_GAMMA`] curve, with the levels,
/// geometry and opcode lists that this data needs (black 0, white 65535 after linearization).
///
/// The picture carries no opcode list: `develop` has applied the opcodes that were read, and unread ones
/// ([`crate::OpcodeLists::unread`]) are not carried (the lossy picture is a rendering, not a copy of the file's opcodes), so
/// this path does not refuse them as [`write_dng`] does for the others.
fn lossy_source(raw: &RawImage, long_edge: Option<u32>) -> Result<RawImage> {
    let mut rgb = raw.develop(crate::Method::Ahd)?;
    if let Some(edge) = long_edge.map(|e| e.max(1) as usize) {
        let long = rgb.width.max(rgb.height);
        if long > edge {
            let s = edge as f64 / long as f64;
            let w = ((rgb.width as f64 * s).round() as usize).max(1);
            let h = ((rgb.height as f64 * s).round() as usize).max(1);
            rgb = lcc_raster::resample::resize(&rgb, w, h, lcc_raster::resample::Filter::Lanczos3);
        }
    }
    let (w, h) = (rgb.width, rgb.height);
    if w == 0 || h == 0 {
        return Err(RawError::Corrupt("empty image".into()));
    }
    let inv = 1.0 / LOSSY_GAMMA as f32;
    let data: Vec<u16> = rgb.data.par_iter().flat_map_iter(|px| px.map(|v| lossy_code(v, inv))).collect();
    let full = crate::Rect::new(0, 0, w, h);
    // what `develop` kept of the active area: the default crop (or all of it), the same rule `develop` itself uses
    let (aw, ah) = (raw.active_area.width, raw.active_area.height);
    let framing = if raw.develop_crop(aw, ah) == crate::Rect::new(0, 0, aw, ah) {
        crate::profile::PictureFraming::ActiveArea
    } else {
        crate::profile::PictureFraming::Other
    };
    Ok(RawImage {
        width: w,
        height: h,
        cpp: 3,
        data: RawData::U16(data),
        cfa: None,
        bits: 8,
        black: crate::BlackLevel::default(),
        white: vec![65535.0],
        active_area: full,
        crop: full,
        // list 1 and 2 work on the undemosaiced data and list 3 is applied by `develop`
        opcodes: crate::OpcodeLists::default(),
        linearized: true,
        // the picture is demosaiced, cropped and scaled: the camera's noise model, green split and user crop describe the
        // mosaic, not this
        // (and its gain table map only when the picture still shows the whole active area: with a default crop the map's
        // grid, a fraction of the active area, would be stretched over the crop instead)
        color: crate::ColorData { passthrough: Vec::new(), profile: raw.color.profile.for_picture(framing), ..raw.color.clone() },
        // `develop` has stretched the rows already: the stored picture is square-pixelled, and the file says so (no
        // `DefaultScale`), else a reader would stretch it a second time
        pixel_aspect: 1.0,
        ..raw.clone()
    })
}

/// Software tag of the DNGs this writer makes: `<app> DNG 2`. A bare app name (one of
/// [`lcc_brand::LEGACY_BARE_SOFTWARE_NAMES`], see [`is_legacy_software`]) marks older files, whose CFAPattern is anchored at
/// the sensor origin instead of the ActiveArea (the reader keeps their original reading).
pub fn software() -> String {
    format!("{} DNG 2", lcc_brand::DISPLAY_NAME)
}

/// Whether a DNG's Software tag is a bare app name the writer used before it anchored the CFAPattern at the ActiveArea. The
/// names are their own list in `brand.toml` (`[legacy] bare_software_names`), a frozen fact of the writer's history: neither
/// the current display name (a rename must not make old bare-name files read with a shifted CFA, and a new name is stamped
/// with ` DNG 2`) nor the settings-directory names (that list grows for migrations and would make a foreign DNG
/// read the old way) take part.
pub fn is_legacy_software(software: &str) -> bool {
    is_bare_name_of(software, lcc_brand::LEGACY_BARE_SOFTWARE_NAMES)
}

/// [`is_legacy_software`] against an explicit list of bare names (surrounding white space ignored, the match exact).
fn is_bare_name_of(software: &str, names: &[&str]) -> bool {
    names.contains(&software.trim())
}

/// zlib level of Deflate tiles. On a 67 MP focus-stack merge (half floats) level 6 took 7× as long as level 1
/// (3.9 s vs 0.55 s on 4 cores) to save 3 % of the file (266 vs 275 MB); 5–12 % on raw and rendered DNGs.
const DEFLATE_LEVEL: u8 = 1;

/// Largest tile edge the writer pads to, for every coding (`tile` is caller-supplied in [`DngCompression`]): square-tile
/// buffers grow with the square, so an unclamped edge lets a request pad a tiny valid image into a multi-gigabyte buffer and
/// billions of edge-replicate iterations. 2048² samples (at most four channels: 32 MiB of padding per tile, ≤ 24 MB of f32
/// for one) is far above the 256 default and every real tile this writer makes. One bound for lossless JPEG, Deflate and
/// lossy tiles alike (the lossy one was 4096 once: a request for a tiny image padded it to 4096² × 3).
const MAX_TILE_EDGE: u32 = 2048;

/// What a tile edge past [`MAX_TILE_EDGE`] does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PastMax {
    /// The edge is held to the bound (Deflate and lossy tiles: the file is a DNG either way).
    Clamp,
    /// The request is refused (lossless JPEG tiles, which have always refused: an error tells the caller what it asked).
    Refuse,
}

/// The one rule for a requested tile edge: `tile` rounded down to a multiple of `unit` (a power of two), at least `unit`, then
/// held to [`MAX_TILE_EDGE`] or refused past it ([`PastMax`]). The unit is the coding's: 16 for Deflate and lossy tiles,
/// 2 for lossless JPEG (a CFA tile is stored as two interleaved components of half its width). A tile of 2049 aligns to 2048
/// first, so it is within the bound, 2050 is not.
fn tile_edge(tile: u32, unit: u32, past_max: PastMax) -> Result<usize> {
    let aligned = tile.max(unit) & !(unit - 1);
    if aligned > MAX_TILE_EDGE {
        return match past_max {
            PastMax::Clamp => Ok(MAX_TILE_EDGE as usize),
            PastMax::Refuse => Err(RawError::Limit("tile too large")),
        };
    }
    Ok(aligned as usize)
}

/// `edge` (a [`tile_edge`], a multiple of `unit`) held to what the reader accepts over a `w × h` raster of `cpp` samples a pixel
/// ([`crate::tiffraw::tile_edge_is_readable`]): stepped down by `unit` until the grid and its smallest tile are within the
/// reader's limits, at least `unit`. A tile past the image only pads it, so the picture is the same; without this a three-sample
/// or long thin image written with a large edge is a DNG this app refuses to read back.
fn readable_tile_edge(edge: usize, unit: usize, w: usize, h: usize, cpp: usize) -> usize {
    let mut edge = edge.max(unit);
    while edge > unit && !crate::tiffraw::tile_edge_is_readable(w, h, cpp, edge) {
        edge -= unit;
    }
    edge
}

/// Tiles of `tile` pixels a side over a `w × h` raster: columns, and in all.
fn tile_grid(w: usize, h: usize, tile: usize) -> (usize, usize) {
    let across = w.div_ceil(tile);
    (across, across.saturating_mul(h.div_ceil(tile)))
}

/// The samples of tile number `index` (row-major in a grid `across` tiles wide) of the `w × h` raster `v` of `cpp` samples a
/// pixel: `tile × tile` pixels, interleaved as `v` is. Pixels past the right and bottom edges repeat the last column and row
/// (edge replication, which compresses to almost nothing), the one gather every tile coding uses.
fn gather_tile<T: Copy + Default>(v: &[T], (w, h, cpp): (usize, usize, usize), tile: usize, across: usize, index: usize) -> Vec<T> {
    let (tx, ty) = (index % across * tile, index / across * tile);
    let mut out = vec![T::default(); tile * tile * cpp];
    for (y, row) in out.chunks_exact_mut(tile * cpp).enumerate() {
        let sy = (ty + y).min(h.saturating_sub(1));
        let src = v.get(sy * w * cpp..(sy + 1) * w * cpp).unwrap_or_default();
        for (x, px) in row.chunks_exact_mut(cpp).enumerate() {
            let sx = (tx + x).min(w.saturating_sub(1));
            if let Some(from) = src.get(sx * cpp..(sx + 1) * cpp) {
                px.copy_from_slice(from);
            }
        }
    }
    out
}

/// IEEE 754 binary32 → binary16 bits: round to nearest, ties to even; a value past the half range (65520 and up) is
/// ±infinity, a NaN stays a (quiet) NaN. The `half` crate's conversion, the one the rest of the workspace uses, so the writer
/// has no converter of its own (the bit patterns at each edge are pinned in this file's tests).
pub fn f32_to_f16(v: f32) -> u16 {
    half::f16::from_f32(v).to_bits()
}

/// Apply the floating-point predictor (inverse of `unpack::undo_float_predictor`) to one row of
/// `n` big-endian samples of `bytes_per` bytes: split into byte planes (most significant first), then
/// byte-difference with `stride` samples.
fn float_predict(row: &[u8], n: usize, bytes_per: usize, stride: usize) -> Vec<u8> {
    let mut planes = vec![0u8; row.len()];
    for i in 0..n {
        for b in 0..bytes_per {
            planes[b * n + i] = row[i * bytes_per + b];
        }
    }
    for i in (stride..planes.len()).rev() {
        planes[i] = planes[i].wrapping_sub(planes[i - stride]);
    }
    planes
}

#[derive(Clone, Debug, PartialEq)]
pub struct DngWriteOptions {
    pub compression: DngCompression,
    pub order: ByteOrder,
    /// XMP packet to embed (tag 700); defaults to one generated from the image metadata.
    pub xmp: Option<String>,
    /// `UniqueCameraModel` to write instead of the one made from Exif make and model (raw converters pick their
    /// camera profiles by it).
    pub unique_camera_model: Option<String>,
    /// Also write an Exif IFD made from the image metadata (capture time with its sub-seconds and time-zone offset,
    /// exposure, focal length, lens): a DNG's own date and shot data for readers that look in Exif rather than XMP.
    /// Off by default; only the pixel-shift merge asks for it so far.
    pub exif: bool,
    /// A JPEG preview to store as a reduced-resolution sub-image (the DNG way): the camera's own JPEG of the shot, kept by
    /// a pixel-shift merge so the colour look can be fitted to it as it is for the camera's raw. Off by default.
    pub preview: Option<DngPreview>,
}

/// A camera JPEG kept in a DNG as its preview.
#[derive(Clone, Debug, PartialEq)]
pub struct DngPreview {
    /// The JPEG file, as the camera wrote it.
    pub jpeg: Vec<u8>,
    /// The colour space of the JPEG when the camera, not the JPEG, says it (`PreviewColorSpace`).
    pub color_space: Option<crate::PreviewColorSpace>,
}

/// The sub-image IFD of a preview: the JPEG as one strip.
fn preview_ifd(p: &DngPreview) -> Option<IfdBuilder> {
    let (w, h, components) = crate::preview::jpeg_frame(&p.jpeg)?;
    let mut ifd = IfdBuilder::new();
    ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]));
    ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w]));
    ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h]));
    ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![8; usize::from(components)]));
    ifd.set(t::COMPRESSION, Value::Short(vec![7]));
    ifd.set(t::PHOTOMETRIC, Value::Short(vec![if components == 1 { 1 } else { 6 }]));
    ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![u16::from(components)]));
    ifd.set(t::PLANAR_CONFIGURATION, Value::Short(vec![1]));
    if let Some(space) = p.color_space {
        ifd.set(t::PREVIEW_COLOR_SPACE, Value::Long(vec![if space == crate::PreviewColorSpace::AdobeRgb { 3 } else { 2 }]));
    }
    ifd.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![p.jpeg.clone()] });
    Some(ifd)
}

impl Default for DngWriteOptions {
    fn default() -> Self {
        Self {
            compression: DngCompression::Lj92 { tile: 256 },
            order: ByteOrder::Little,
            xmp: None,
            unique_camera_model: None,
            exif: false,
            preview: None,
        }
    }
}

/// The Exif IFD of a DNG from `m`: `None` when there is nothing to put in it.
fn exif_ifd(m: &lcc_meta::Metadata) -> Option<IfdBuilder> {
    let mut e = IfdBuilder::new();
    if let Some(d) = m.capture_time.filter(lcc_meta::DateTime::is_full) {
        let exif = d.to_exif();
        let sub = format!("{:03}", d.millis);
        let offset = d.offset_minutes.map(|o| format!("{}{:02}:{:02}", if o < 0 { '-' } else { '+' }, o.unsigned_abs() / 60, o.unsigned_abs() % 60));
        for (date, subsec, off) in [
            (t::DATE_TIME_ORIGINAL, t::SUBSEC_TIME_ORIGINAL, t::OFFSET_TIME_ORIGINAL),
            (t::DATE_TIME_DIGITIZED, t::SUBSEC_TIME_DIGITIZED, t::OFFSET_TIME_DIGITIZED),
        ] {
            e.set(date, Value::Ascii(exif.clone()));
            e.set(subsec, Value::Ascii(sub.clone()));
            if let Some(o) = &offset {
                e.set(off, Value::Ascii(o.clone()));
            }
        }
    }
    if let Some(v) = m.exposure_time.filter(|v| *v > 0.0) {
        e.set(t::EXPOSURE_TIME, Value::Rational(vec![rational(v)]));
    }
    if let Some(v) = m.f_number.filter(|v| *v > 0.0) {
        e.set(t::F_NUMBER, Value::Rational(vec![rational(v)]));
    }
    if let Some(v) = m.iso {
        e.set(t::ISO_SPEED, Value::Short(vec![v.min(u32::from(u16::MAX)) as u16]));
    }
    if let Some(v) = m.exposure_bias {
        e.set(t::EXPOSURE_BIAS, Value::SRational(vec![srational(v)]));
    }
    if let Some(v) = m.focal_length.filter(|v| *v > 0.0) {
        e.set(t::FOCAL_LENGTH, Value::Rational(vec![rational(v)]));
    }
    if let Some(v) = m.focal_length_35mm.filter(|v| *v >= 1.0) {
        e.set(t::FOCAL_LENGTH_35MM, Value::Short(vec![v.round().min(65535.0) as u16]));
    }
    if let Some(s) = m.lens_make.clone().filter(|s| !s.is_empty()) {
        e.set(t::LENS_MAKE, Value::Ascii(s));
    }
    if let Some(s) = m.lens_model.clone().filter(|s| !s.is_empty()) {
        e.set(t::LENS_MODEL, Value::Ascii(s));
    }
    (!e.entries.is_empty()).then_some(e)
}

fn srat_mat(m: &Mat3) -> Value {
    Value::SRational(m.0.iter().flatten().map(|&v| srational(v)).collect())
}

/// The vertical `DefaultScale` of a pixel aspect: the short rational ([`rational`], so `2.0` is `2/1`) when the reader gets
/// the same `f32` back from it, else the exact binary fraction of the `f32` (a ratio like `5/3` rounded to six decimals is
/// one `f32` step off, and the stretch of a tall picture can then differ by a row). Every finite `f32` of 1.5 to 4 is a
/// whole number over a power of two that fits a `u32`, so the second form always exists; anything else (not written at all)
/// falls to the rounded one.
fn aspect_rational(aspect: f32) -> (u32, u32) {
    let (n, d) = rational(f64::from(aspect));
    if d != 0 && (f64::from(n) / f64::from(d)) as f32 == aspect {
        return (n, d);
    }
    for k in 0..=31u32 {
        let n = f64::from(aspect) * (1u64 << k) as f64;
        if n.fract() == 0.0 && n <= f64::from(u32::MAX) {
            return (n as u32, 1u32 << k);
        }
    }
    (n, d)
}

fn rat_vec(v: &[f64]) -> Value {
    Value::Rational(v.iter().map(|&x| rational(x)).collect())
}

/// `WhiteLevel` can only hold whole numbers, so float data whose white level isn't one (a float DNG
/// from another writer, say) is rescaled to white = 1 — samples, black levels and black deltas — the
/// way the DNG spec expects float data to be stored. `None` when the white levels already fit.
fn float_white_rescaled(raw: &RawImage) -> Result<Option<RawImage>> {
    let RawData::F32(data) = &raw.data else { return Ok(None) };
    let cpp = raw.cpp.max(1);
    let whites: Vec<f32> = (0..cpp).map(|s| raw.white_at(s)).collect();
    if whites.iter().all(|w| w.is_finite() && *w >= 1.0 && w.fract() == 0.0 && *w <= u32::MAX as f32) {
        return Ok(None);
    }
    if whites.iter().any(|w| !w.is_finite() || *w <= 0.0) {
        return Err(RawError::Corrupt(format!("float raw with white level {whites:?}")));
    }
    let uniform = whites.iter().all(|w| *w == whites[0]);
    let b = &raw.black;
    if !uniform && (!b.delta_h.is_empty() || !b.delta_v.is_empty()) {
        return Err(RawError::Unsupported("float raw with per-sample fractional white levels and black-level deltas".into()));
    }
    let white = |i: usize| whites.get(i % cpp).copied().unwrap_or(1.0);
    let n = b.repeat_rows.max(1).saturating_mul(b.repeat_cols.max(1)).saturating_mul(cpp);
    let values = if uniform {
        b.values.iter().map(|v| v / whites[0]).collect()
    } else {
        (0..n).map(|i| b.values.get(i).or_else(|| b.values.first()).copied().unwrap_or(0.0) / white(i)).collect()
    };
    let mut out = raw.clone();
    out.data = RawData::F32(data.iter().enumerate().map(|(i, v)| v / white(i)).collect());
    out.black = crate::BlackLevel {
        values,
        delta_h: b.delta_h.iter().map(|v| v / whites[0]).collect(),
        delta_v: b.delta_v.iter().map(|v| v / whites[0]).collect(),
        ..b.clone()
    };
    out.white = vec![1.0; cpp];
    Ok(Some(out))
}

/// Serialise `raw` as a DNG.
///
/// A raw whose opcode lists were not read whole ([`crate::OpcodeLists::unread`] above 0: a list longer than the reader's cap
/// or cut short) cannot be written without losing the opcodes that were not read, so it is refused with
/// [`RawError::OpcodesUnread`] and nothing is written; this holds for every compression but the lossy one, which carries no
/// opcode list (`lossy_source` bakes the opcodes that were read into its pixels and writes `OpcodeLists::default()`).
pub fn write_dng(raw: &RawImage, opts: &DngWriteOptions) -> Result<Vec<u8>> {
    write_dng_named(raw, opts, false)
}

/// [`write_dng`] for a file that must not name the app: no `Software` tag, and without `opts.xmp` no XMP packet at
/// all (rather than one made from the metadata, which names the app). A reader of the CFA pattern takes a DNG without
/// `Software` as one written to the DNG specification, as it takes `<app> DNG 2` ([`is_legacy_software`]).
pub fn write_dng_anonymous(raw: &RawImage, opts: &DngWriteOptions) -> Result<Vec<u8>> {
    write_dng_named(raw, opts, true)
}

/// The `UniqueCameraModel` [`write_dng`] makes from a camera's Exif make and model (empty when both are): the model
/// alone when it already begins with the maker's first word (`NIKON CORPORATION`, `NIKON Z 8`).
pub fn unique_camera_model(make: &str, model: &str) -> String {
    let maker = make.split_whitespace().next().unwrap_or_default();
    let model_includes_make = !maker.is_empty()
        && model.get(..maker.len()).is_some_and(|prefix| prefix.eq_ignore_ascii_case(maker))
        && model.get(maker.len()..).is_some_and(|suffix| suffix.chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_'));
    if model_includes_make || make.is_empty() {
        model.to_owned()
    } else if model.is_empty() {
        make.to_owned()
    } else {
        format!("{make} {model}")
    }
}

fn write_dng_named(raw: &RawImage, opts: &DngWriteOptions, anonymous: bool) -> Result<Vec<u8>> {
    raw.validate()?;
    if !matches!(opts.compression, DngCompression::LossyJpeg { .. }) {
        raw.opcodes.require_all_read()?;
    }
    let lossy;
    let raw = match opts.compression {
        DngCompression::LossyJpeg { long_edge, .. } => {
            lossy = lossy_source(raw, long_edge)?;
            &lossy
        }
        _ => raw,
    };
    let rescaled;
    let raw = match float_white_rescaled(raw)? {
        Some(r) => {
            rescaled = r;
            &rescaled
        }
        None => raw,
    };
    let (w, h, cpp) = (raw.width, raw.height, raw.cpp);
    let mut ifd = IfdBuilder::new();
    ifd.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    ifd.set(t::IMAGE_WIDTH, Value::Long(vec![w as u32]));
    ifd.set(t::IMAGE_LENGTH, Value::Long(vec![h as u32]));
    ifd.set(t::SAMPLES_PER_PIXEL, Value::Short(vec![cpp as u16]));
    ifd.set(t::PLANAR_CONFIGURATION, Value::Short(vec![1]));
    ifd.set(t::PHOTOMETRIC, Value::Short(vec![if raw.cfa.is_some() { photometric::CFA } else { photometric::LINEAR_RAW }]));
    let make = raw.metadata.make.as_deref().unwrap_or_default();
    let model = raw.metadata.model.as_deref().unwrap_or_default();
    if !make.is_empty() {
        ifd.set(t::MAKE, Value::Ascii(make.to_owned()));
    }
    if !model.is_empty() {
        ifd.set(t::MODEL, Value::Ascii(model.to_owned()));
    }
    let unique = unique_camera_model(make, model);
    let unique = opts.unique_camera_model.as_deref().map(str::trim).filter(|u| !u.is_empty()).map(str::to_owned).unwrap_or(unique);
    ifd.set(t::UNIQUE_CAMERA_MODEL, Value::Ascii(if unique.is_empty() { lcc_brand::DISPLAY_NAME.into() } else { unique }));
    ifd.set(t::ORIENTATION, Value::Short(vec![raw.orientation.to_exif()]));
    if !anonymous {
        ifd.set(t::SOFTWARE, Value::Ascii(software()));
    }
    let xmp = match (&opts.xmp, anonymous) {
        (Some(x), _) => Some(x.clone()),
        (None, false) => Some(lcc_meta::write_xmp(&raw.metadata, None)),
        (None, true) => None,
    };
    if let Some(xmp) = xmp {
        ifd.set(t::XMP, Value::Byte(xmp.into_bytes()));
    }
    if opts.exif
        && let Some(e) = exif_ifd(&raw.metadata)
    {
        ifd.set_child(t::EXIF_IFD, e);
    }
    if let Some(preview) = opts.preview.as_ref().and_then(preview_ifd) {
        ifd.add_sub_ifd(preview);
    }

    if let Some(cfa) = &raw.cfa {
        ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![cfa.height as u16, cfa.width as u16]));
        // the tag is anchored at the ActiveArea's top-left, `raw.cfa` at the sensor origin
        let a = raw.active_area;
        ifd.set(t::CFA_PATTERN_EP, Value::Byte(cfa.shifted(a.x, a.y).pattern));
        ifd.set(t::CFA_PLANE_COLOR, Value::Byte(vec![0, 1, 2]));
        ifd.set(t::CFA_LAYOUT, Value::Short(vec![1]));
    }
    let b = &raw.black;
    ifd.set(t::BLACK_LEVEL_REPEAT_DIM, Value::Short(vec![b.repeat_rows as u16, b.repeat_cols as u16]));
    let mut bl: Vec<f64> = b.values.iter().map(|&v| v as f64).collect();
    if bl.len() == 1 && cpp > 1 {
        bl = vec![bl[0]; cpp];
    }
    ifd.set(t::BLACK_LEVEL, rat_vec(&bl));
    if !b.delta_h.is_empty() {
        ifd.set(t::BLACK_LEVEL_DELTA_H, Value::SRational(b.delta_h.iter().map(|&v| srational(v as f64)).collect()));
    }
    if !b.delta_v.is_empty() {
        ifd.set(t::BLACK_LEVEL_DELTA_V, Value::SRational(b.delta_v.iter().map(|&v| srational(v as f64)).collect()));
    }
    // SHORT or LONG only (DNG 1.7): a RATIONAL here is ignored by libtiff and stricter readers
    let white: Vec<u32> = (0..cpp).map(|s| raw.white_at(s).round().clamp(0.0, u32::MAX as f32) as u32).collect();
    let max_white = white.iter().copied().max().unwrap_or(0);
    ifd.set(t::WHITE_LEVEL, Value::Long(white));
    let a = raw.active_area;
    ifd.set(t::ACTIVE_AREA, Value::Long(vec![a.y as u32, a.x as u32, (a.y + a.height) as u32, (a.x + a.width) as u32]));
    ifd.set(t::DEFAULT_CROP_ORIGIN, Value::Long(vec![raw.crop.x as u32, raw.crop.y as u32]));
    ifd.set(t::DEFAULT_CROP_SIZE, Value::Long(vec![raw.crop.width as u32, raw.crop.height as u32]));
    // a tall pixel (a D1X/D1H frame is stored squashed 2:1): the reader takes `pixel_aspect` from this tag alone, so a file
    // without it re-reads as the squashed picture. `DefaultScale` is (horizontal, vertical), the vertical scale the ratio.
    // Only a tall pixel ([`crate::tall_pixel_ratio`], 1.5 to 4) is written: it is all the reader keeps, so a tag for any other
    // ratio (a wide pixel, 1.01 to 1.49, above 4) would be dropped on reading and only look like it carried the shape. No
    // reader produces such an aspect today; a file written from one has square pixels, as the reader sees it.
    if crate::tall_pixel_ratio(f64::from(raw.pixel_aspect)).is_some() {
        ifd.set(t::DEFAULT_SCALE, Value::Rational(vec![(1, 1), aspect_rational(raw.pixel_aspect)]));
    }

    let c = &raw.color;
    // the illuminant of calibration `i` belongs to every matrix of that calibration (the reader takes it for any of the families),
    // so it is written when any of them is
    for (i, tag) in [t::CALIBRATION_ILLUMINANT_1, t::CALIBRATION_ILLUMINANT_2].into_iter().enumerate() {
        if c.color_matrix[i].is_some() || c.forward_matrix[i].is_some() || c.camera_calibration[i].is_some() {
            ifd.set(tag, Value::Short(vec![c.illuminant[i]]));
        }
    }
    for (pair, tags) in [
        (&c.color_matrix, [t::COLOR_MATRIX_1, t::COLOR_MATRIX_2]),
        (&c.forward_matrix, [t::FORWARD_MATRIX_1, t::FORWARD_MATRIX_2]),
        (&c.camera_calibration, [t::CAMERA_CALIBRATION_1, t::CAMERA_CALIBRATION_2]),
    ] {
        for i in 0..2 {
            if let Some(m) = &pair[i] {
                ifd.set(tags[i], srat_mat(m));
            }
        }
    }
    if let Some(v) = c.analog_balance {
        ifd.set(t::ANALOG_BALANCE, rat_vec(&v));
    }
    if let Some(v) = c.as_shot_neutral {
        ifd.set(t::AS_SHOT_NEUTRAL, rat_vec(&v));
    } else if let Some(xy) = c.as_shot_white_xy {
        ifd.set(t::AS_SHOT_WHITE_XY, rat_vec(&[xy.x, xy.y]));
    } else if let Some(m) = raw.wb_multipliers.filter(|m| m.iter().all(|v| *v > 0.0 && v.is_finite())) {
        // vendor raws (NEF, ARW…) carry white balance as multipliers: the DNG neutral is their reciprocal
        ifd.set(t::AS_SHOT_NEUTRAL, rat_vec(&m.map(|v| 1.0 / v as f64)));
    }
    ifd.set(t::BASELINE_EXPOSURE, Value::SRational(vec![srational(c.baseline_exposure)]));
    if let Some(v) = c.baseline_sharpness {
        ifd.set(t::BASELINE_SHARPNESS, rat_vec(&[v]));
    }
    // the tags this app does not use but keeps (the allow-list is the reader's: nothing else is written from there)
    for (tag, value) in c.passthrough.iter().filter(|(tag, _)| crate::dng::PASSTHROUGH_TAGS.contains(tag)) {
        ifd.set(*tag, value.clone());
    }
    // the source's own profile look travels with its data (conversions, smart previews, merges). This writer keeps the raw's
    // active area and crop as they are (both are written below), so a gain table map positioned on that active area still
    // fits: the whole-active-area framing, said here once for every caller (the lossless, Deflate and uncompressed writers,
    // convert-to-DNG, the pixel-shift merge). A caller that changes the picture (the lossy writer, the merge output) has
    // taken its look through `for_picture(Other)` before it gets here, and this is then a no-op.
    let look = c.profile.for_picture(crate::profile::PictureFraming::ActiveArea);
    let p = &look;
    let table_tags = |ifd: &mut IfdBuilder, table: &crate::profile::HsvTable, dims: u16, enc: u16| {
        ifd.set(dims, Value::Long(vec![table.hue_divisions as u32, table.sat_divisions as u32, table.val_divisions as u32]));
        if table.srgb_value {
            ifd.set(enc, Value::Long(vec![1]));
        }
    };
    let flat = |table: &crate::profile::HsvTable| Value::Float(table.data.iter().flatten().copied().collect());
    // `ProfileHueSatMapDims` and `...Encoding` are one tag each, shared by both data tags: the first table present sets them (a
    // table of calibration 2 alone is stored as `Data2`, where the reader looks for it), and a second table with other dims or
    // another encoding cannot be stored beside it, so it is left out (the file keeps the first alone)
    let [first, second] = &p.hue_sat_map;
    if let Some(base) = first.as_ref().or(second.as_ref()) {
        table_tags(&mut ifd, base, t::PROFILE_HUE_SAT_MAP_DIMS, t::PROFILE_HUE_SAT_MAP_ENCODING);
        let same_layout = |b: &crate::profile::HsvTable| {
            (b.hue_divisions, b.sat_divisions, b.val_divisions, b.srgb_value)
                == (base.hue_divisions, base.sat_divisions, base.val_divisions, base.srgb_value)
        };
        for (table, tag) in [(first, t::PROFILE_HUE_SAT_MAP_DATA_1), (second, t::PROFILE_HUE_SAT_MAP_DATA_2)] {
            if let Some(table) = table.as_ref().filter(|t| same_layout(t)) {
                ifd.set(tag, flat(table));
            }
        }
    }
    if let Some(l) = &p.look_table {
        table_tags(&mut ifd, l, t::PROFILE_LOOK_TABLE_DIMS, t::PROFILE_LOOK_TABLE_ENCODING);
        ifd.set(t::PROFILE_LOOK_TABLE_DATA, flat(l));
    }
    if let Some(curve) = &p.tone_curve {
        ifd.set(t::PROFILE_TONE_CURVE, Value::Float(curve.points.iter().flatten().copied().collect()));
    }
    if let Some(map) = &p.gain_table_map {
        // the raw IFD is IFD 0 here, where both tag versions are valid
        let (version2, bytes) = map.to_bytes(opts.order);
        ifd.set(if version2 { t::PROFILE_GAIN_TABLE_MAP_2 } else { t::PROFILE_GAIN_TABLE_MAP }, Value::Undefined(bytes));
    }
    for (list, tag) in
        [(raw.opcodes.pending_list1(), t::OPCODE_LIST_1), (&raw.opcodes.list2, t::OPCODE_LIST_2), (&raw.opcodes.list3, t::OPCODE_LIST_3)]
    {
        if !list.is_empty() {
            ifd.set(tag, Value::Undefined(opcodes::write_list(list)));
        }
    }

    match (&raw.data, opts.compression) {
        (RawData::F32(v), DngCompression::Deflate { tile, half }) => {
            let tile = readable_tile_edge(tile_edge(tile, 16, PastMax::Clamp)?, 16, w, h, cpp);
            let bp = if half { 2 } else { 4 };
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![(bp * 8) as u16; cpp]));
            ifd.set(t::SAMPLE_FORMAT, Value::Short(vec![3; cpp]));
            ifd.set(t::COMPRESSION, Value::Short(vec![compression::ADOBE_DEFLATE]));
            ifd.set(t::PREDICTOR, Value::Short(vec![3]));
            let (across, count) = tile_grid(w, h, tile);
            let tiles: Vec<Vec<u8>> = (0..count)
                .into_par_iter()
                .map(|i| {
                    let samples = gather_tile(v, (w, h, cpp), tile, across, i);
                    let mut buf = Vec::with_capacity(samples.len() * bp);
                    let mut row = Vec::with_capacity(tile * cpp * bp);
                    for samples in samples.chunks_exact(tile * cpp) {
                        row.clear();
                        for &f in samples {
                            if half {
                                row.extend_from_slice(&f32_to_f16(half_sample(f)).to_be_bytes());
                            } else {
                                row.extend_from_slice(&f.to_bits().to_be_bytes());
                            }
                        }
                        buf.extend_from_slice(&float_predict(&row, tile * cpp, bp, cpp));
                    }
                    miniz_oxide::deflate::compress_to_vec_zlib(&buf, DEFLATE_LEVEL)
                })
                .collect();
            ifd.set_image(ImageData::Tiles { tile_width: tile as u32, tile_height: tile as u32, tiles });
        }
        (RawData::F32(v), _) => {
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![32; cpp]));
            ifd.set(t::SAMPLE_FORMAT, Value::Short(vec![3; cpp]));
            ifd.set(t::COMPRESSION, Value::Short(vec![compression::NONE]));
            let mut bytes = Vec::with_capacity(v.len() * 4);
            for &x in v {
                opts.order.put_u32(&mut bytes, x.to_bits());
            }
            ifd.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![bytes] });
        }
        (RawData::U16(v), DngCompression::LossyJpeg { tile, quality, .. }) => {
            // `lossy_source` made 3-sample 8-bit codes
            let tile = readable_tile_edge(tile_edge(tile, 16, PastMax::Clamp)?, 16, w, h, cpp);
            ifd.set(t::BITS_PER_SAMPLE, Value::Short(vec![8; cpp]));
            ifd.set(t::COMPRESSION, Value::Short(vec![compression::LOSSY_JPEG]));
            ifd.set(t::LINEARIZATION_TABLE, Value::Short(lossy_linearization()));
            // (the JPEG encoder holds it to this range as well, so removing this line changes nothing: it states the contract)
            let quality = quality.clamp(1, 100);
            let (across, count) = tile_grid(w, h, tile);
            let tiles: Vec<Vec<u8>> = (0..count)
                .into_par_iter()
                .map(|i| {
                    let buf: Vec<u8> = gather_tile(v, (w, h, cpp), tile, across, i).into_iter().map(|c| c.min(255) as u8).collect();
                    let mut out = Vec::new();
                    jpeg_encoder::Encoder::new(&mut out, quality)
                        .encode(&buf, tile as u16, tile as u16, jpeg_encoder::ColorType::Rgb)
                        .map(|()| out)
                        .map_err(|e| RawError::Corrupt(format!("lossy JPEG tile: {e}")))
                })
                .collect::<Result<_>>()?;
            ifd.set_image(ImageData::Tiles { tile_width: tile as u32, tile_height: tile as u32, tiles });
        }
        (RawData::U16(v), _) => {
            // what Library ▸ Validate DNG Files checks the stored samples against (DNG spec: `RawImageDigest`)
            ifd.set(crate::dngdigest::RAW_IMAGE_DIGEST, Value::Byte(crate::dngdigest::raw_image_digest(&raw.data).0.to_vec()));
            // a dark frame may never reach the sensor's white level, which must still fit (upstream #3429)
            let maxv = u32::from(v.iter().copied().max().unwrap_or(0)).max(max_white);
            let bits = (32 - maxv.leading_zeros()).max(raw.bits).clamp(2, 16) as u8;
            ifd.set(
                t::BITS_PER_SAMPLE,
                // (16-bit words in both the uncompressed and the Deflate storage, the data's own depth in the lossless JPEG)
                Value::Short(vec![
                    if matches!(opts.compression, DngCompression::Uncompressed | DngCompression::Deflate { .. }) {
                        16
                    } else {
                        bits as u16
                    };
                    cpp
                ]),
            );
            match opts.compression {
                DngCompression::Uncompressed => {
                    ifd.set(t::COMPRESSION, Value::Short(vec![compression::NONE]));
                    let rows = (65536 / (w * cpp * 2)).clamp(1, h);
                    let strips = v
                        .chunks(rows * w * cpp)
                        .map(|s| {
                            let mut b = Vec::with_capacity(s.len() * 2);
                            s.iter().for_each(|&x| opts.order.put_u16(&mut b, x));
                            b
                        })
                        .collect();
                    ifd.set_image(ImageData::Strips { rows_per_strip: rows as u32, strips });
                }
                DngCompression::Deflate { tile, .. } => {
                    let tile = readable_tile_edge(tile_edge(tile, 16, PastMax::Clamp)?, 16, w, h, cpp);
                    ifd.set(t::COMPRESSION, Value::Short(vec![compression::ADOBE_DEFLATE]));
                    ifd.set(t::PREDICTOR, Value::Short(vec![2]));
                    let (across, count) = tile_grid(w, h, tile);
                    let tiles: Vec<Vec<u8>> = (0..count)
                        .into_par_iter()
                        .map(|i| {
                            let mut samples = gather_tile(v, (w, h, cpp), tile, across, i);
                            let mut buf = Vec::with_capacity(samples.len() * 2);
                            for row in samples.chunks_exact_mut(tile * cpp) {
                                for i in (cpp..row.len()).rev() {
                                    row[i] = row[i].wrapping_sub(row[i - cpp]);
                                }
                                row.iter().for_each(|&x| opts.order.put_u16(&mut buf, x));
                            }
                            miniz_oxide::deflate::compress_to_vec_zlib(&buf, DEFLATE_LEVEL)
                        })
                        .collect();
                    ifd.set_image(ImageData::Tiles { tile_width: tile as u32, tile_height: tile as u32, tiles });
                }
                // handled above (the data is converted first)
                DngCompression::LossyJpeg { .. } => return Err(RawError::Unsupported("lossy DNG of this data".into())),
                DngCompression::Lj92 { tile } => {
                    let tile = readable_tile_edge(tile_edge(tile, 2, PastMax::Refuse)?, 2, w, h, cpp);
                    ifd.set(t::COMPRESSION, Value::Short(vec![compression::JPEG]));
                    let (across, count) = tile_grid(w, h, tile);
                    let tiles: Vec<Vec<u8>> = (0..count)
                        .into_par_iter()
                        .map(|i| {
                            let buf = gather_tile(v, (w, h, cpp), tile, across, i);
                            if cpp == 1 {
                                ljpeg::encode(&buf, tile / 2, tile, 2, bits, 1, 0)
                            } else {
                                ljpeg::encode(&buf, tile, tile, cpp, bits, 1, 0)
                            }
                        })
                        .collect();
                    ifd.set_image(ImageData::Tiles { tile_width: tile as u32, tile_height: tile as u32, tiles });
                }
            }
        }
    }
    // last, from what the IFD holds: the version tags state what was written, not what the code meant to write
    let (version, backward) = dng_versions(&ifd, &raw.opcodes);
    ifd.set(t::DNG_VERSION, Value::Byte(version.to_vec()));
    ifd.set(t::DNG_BACKWARD_VERSION, Value::Byte(backward.to_vec()));
    Ok(TiffWriter::new(opts.order, false).write(&[ifd])?)
}

/// A DNG specification version, (major, minor).
type SpecVersion = (u8, u8);

/// What every DNG this writer makes needs of a reader at least: DNG 1.3 (opcode lists, the profile look table, the tags of
/// the colour profile), the backward version this writer has always stated.
const BASELINE_BACKWARD: SpecVersion = (1, 3);
/// The specification this writer targets: `DNGVersion` is never below it (nor below what the file needs).
const WRITER_VERSION: SpecVersion = (1, 4);

/// The tags the writer can put in the raw IFD that need more than [`BASELINE_BACKWARD`], with the DNG specification that
/// introduced each (DNG 1.7 specification tag tables): `DefaultUserCrop` is 1.4, `ProfileGainTableMap` 1.6 and
/// `ProfileGainTableMap2` 1.7. (`NoiseProfile`, `BayerGreenSplit` and `DefaultBlackRender` are 1.3, the baseline.)
const TAG_REQUIRES: [(u16, SpecVersion); 3] =
    [(t::DEFAULT_USER_CROP, (1, 4)), (t::PROFILE_GAIN_TABLE_MAP, (1, 6)), (t::PROFILE_GAIN_TABLE_MAP_2, (1, 7))];

/// The `DNGVersion` and `DNGBackwardVersion` of the raw IFD `ifd` (four bytes each, patch levels 0): the backward version is the
/// oldest DNG specification a reader must implement to read what is in `ifd` and `opcodes`, the highest requirement of
/// [`BASELINE_BACKWARD`] and each feature found there ([`TAG_REQUIRES`] for tags); `DNGVersion` is that or [`WRITER_VERSION`], whichever is newer. The one
/// place that knows which feature needs which version; it reads the IFD that is going to be written, so a feature added to
/// the writer is counted or it is not written without anyone deciding so. Requirements (DNG 1.7 specification, "Compression",
/// "SampleFormat", "Predictor" and the tag tables): Adobe Deflate, 32-bit or 16-bit float samples, the floating-point
/// predictors and the lossy JPEG coding are DNG 1.4; `ProfileGainTableMap` is 1.6 and `ProfileGainTableMap2` 1.7. An opcode
/// list asks for the highest version word of the opcodes it does not mark optional ([`opcodes::required_dng_version`]: DNG 1.7.1.0
/// Compatibility Issues 7 and 16, so a required `WarpRectilinear2` is 1.6 and an optional one asks for nothing), never above
/// [`crate::dng::IMPLEMENTED_DNG_VERSION`] (1.7: a version the reader refuses is never written).
fn dng_versions(ifd: &IfdBuilder, opcodes: &crate::OpcodeLists) -> ([u8; 4], [u8; 4]) {
    let shorts = |tag: u16| match ifd.entries.get(&tag) {
        Some(Value::Short(v)) => v.as_slice(),
        _ => &[],
    };
    let mut need = BASELINE_BACKWARD;
    let mut require = |v: SpecVersion, present: bool| {
        if present {
            need = need.max(v);
        }
    };
    require((1, 4), shorts(t::COMPRESSION).iter().any(|c| [compression::ADOBE_DEFLATE, compression::LOSSY_JPEG].contains(c)));
    require((1, 4), shorts(t::SAMPLE_FORMAT).contains(&3));
    require((1, 4), shorts(t::PREDICTOR).iter().any(|p| [3, 34894, 34895].contains(p)));
    for (tag, version) in TAG_REQUIRES {
        require(version, ifd.entries.contains_key(&tag));
    }
    for list in [opcodes.pending_list1(), &opcodes.list2, &opcodes.list3] {
        if let Some(v) = opcodes::required_dng_version(list) {
            // (a required opcode of a newer specification than this reader implements keeps its own version word in the list; the
            // backward version is held to what this reader opens, so that the app can open the file it wrote)
            require(v.min(crate::dng::IMPLEMENTED_DNG_VERSION), true);
        }
    }
    let version = need.max(WRITER_VERSION);
    ([version.0, version.1, 0, 0], [need.0, need.1, 0, 0])
}

/// Exif `LightSource` code of a white point the rendered DNG writer knows (D65 = 21, D50 = 23).
fn illuminant_of(white: lcc_color::Xy) -> u16 {
    if (white.x - lcc_color::D50.x).abs() < 1e-3 && (white.y - lcc_color::D50.y).abs() < 1e-3 { 23 } else { 21 }
}

/// Render to DNG: a linear DNG (`LinearRaw`, 16-bit float Deflate tiles) of an already rendered,
/// oriented image. `rgb` is `width × height` interleaved linear RGB in `space` (white = 1; values
/// above 1 are kept up to the half-float maximum, +infinity is that maximum, negative values, NaN and -infinity become 0). The
/// colour tags describe `space`
/// exactly — `ColorMatrix1` = XYZ → space, `ForwardMatrix1` = space → XYZ D50, a neutral
/// `AsShotNeutral` — and an identity `ProfileToneCurve` keeps raw converters from adding their
/// default tone curve on top of the baked-in edit.
pub fn write_rendered_dng(
    width: usize,
    height: usize,
    rgb: &[f32],
    space: &lcc_color::RgbSpace,
    metadata: &lcc_meta::Metadata,
    xmp: Option<String>,
) -> Result<Vec<u8>> {
    write_rendered_dng_with(width, height, rgb, space, metadata, DngWriteOptions { xmp, ..DngWriteOptions::default() }, false)
}

/// [`write_rendered_dng`] with the writer's `opts` (the XMP packet, `UniqueCameraModel`; compression and byte order are
/// this function's own) and, with `anonymous`, without naming the app ([`write_dng_anonymous`]).
pub fn write_rendered_dng_with(
    width: usize,
    height: usize,
    rgb: &[f32],
    space: &lcc_color::RgbSpace,
    metadata: &lcc_meta::Metadata,
    opts: DngWriteOptions,
    anonymous: bool,
) -> Result<Vec<u8>> {
    let n = width.checked_mul(height).and_then(|p| p.checked_mul(3)).ok_or(RawError::Limit("image too large"))?;
    if width == 0 || height == 0 || width > u32::MAX as usize || height > u32::MAX as usize {
        return Err(RawError::Corrupt(format!("cannot write a {width}×{height} DNG")));
    }
    let src = rgb.get(..n).ok_or_else(|| RawError::Corrupt(format!("{} samples for a {width}×{height} RGB image", rgb.len())))?;
    let data: Vec<f32> = src.iter().map(|&v| half_sample(v).max(0.0)).collect();
    let full = crate::Rect::new(0, 0, width, height);
    let forward = lcc_color::bradford(space.white, lcc_color::D50).mul(&space.to_xyz());
    let color = crate::ColorData {
        illuminant: [illuminant_of(space.white), 0],
        color_matrix: [Some(space.from_xyz()), None],
        forward_matrix: [Some(forward), None],
        as_shot_neutral: Some([1.0; 3]),
        profile: crate::profile::ProfileLook {
            tone_curve: Some(crate::profile::ToneCurve { points: vec![[0.0, 0.0], [1.0, 1.0]] }),
            ..Default::default()
        },
        ..Default::default()
    };
    let raw = RawImage {
        format: crate::RawFormat::Dng,
        width,
        height,
        cpp: 3,
        data: RawData::F32(data),
        cfa: None,
        bits: 16,
        black: crate::BlackLevel::uniform(0.0),
        white: vec![1.0],
        active_area: full,
        crop: full,
        orientation: lcc_geom::Orientation::Normal,
        color,
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: crate::OpcodeLists::default(),
        metadata: metadata.clone(),
        lens_metadata: Default::default(),
    };
    let opts = DngWriteOptions { compression: DngCompression::Deflate { tile: 256, half: true }, order: ByteOrder::Little, ..opts };
    if anonymous { write_dng_anonymous(&raw, &opts) } else { write_dng(&raw, &opts) }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_maker_is_not_repeated_in_the_unique_camera_model() {
        for (make, model, unique) in [
            ("NIKON CORPORATION", "NIKON Z 8", "NIKON Z 8"),
            ("Canon", "Canon EOS R5", "Canon EOS R5"),
            ("SONY", "ILCE-9", "SONY ILCE-9"),
            ("Leica Camera AG", "LEICA M11", "LEICA M11"),
            ("RICOH IMAGING COMPANY, LTD.", "GR III", "RICOH IMAGING COMPANY, LTD. GR III"),
            ("Sony", "SonyX", "Sony SonyX"),
            ("", "X", "X"),
            ("Y", "", "Y"),
        ] {
            assert_eq!(super::unique_camera_model(make, model), unique, "{make} / {model}");
        }
    }

    use super::*;
    use crate::{BlackLevel, OpcodeLists, RawData, RawFormat, RawImage, Rect};

    /// A pixel aspect is written as the short rational when the reader gets the same `f32` back from it, else as the exact
    /// binary fraction: whole and dyadic ratios keep their short form, `5/3` and `1.6` come back to the bit, and the range
    /// ends are exact (`1.6` as an `f32` is not 1.6, so it takes `rational`'s six-decimal form, which reads back the same).
    #[test]
    fn an_aspect_is_written_as_a_rational_that_reads_back_the_same_f32() {
        assert_eq!(aspect_rational(2.0), (2, 1));
        assert_eq!(aspect_rational(4.0), (4, 1));
        assert_eq!(aspect_rational(1.5), (15, 10), "the short form is `rational`'s, not reduced");
        for a in [1.5f32, 4.0, 1.6, 5.0f32 / 3.0, 1.0 / 0.6, 1.5000001, 3.9999998, 2.718_281_7] {
            let (n, d) = aspect_rational(a);
            assert!(d != 0, "{a}");
            assert_eq!((f64::from(n) / f64::from(d)) as f32, a, "{a} as {n}/{d}");
        }
    }

    /// Deflate tiles of `tile × tile` pad into a square buffer that grows with the square: a
    /// caller-supplied edge of `u32::MAX` would make the writer pad an 8 × 8 image into billions of
    /// edge-replicate iterations and a multi-gigabyte buffer. The clamp keeps the bounded shape — same
    /// file as requesting the cap exactly, and a DNG either way.
    #[test]
    fn a_hostile_deflate_tile_edge_is_clamped() {
        let raw = tiny_raw();
        let opts = |tile: u32| DngWriteOptions { compression: DngCompression::Deflate { tile, half: false }, ..DngWriteOptions::default() };
        let hostile = write_dng(&raw, &opts(u32::MAX)).expect("the clamped tile writes");
        assert_eq!(hostile, write_dng(&raw, &opts(2048)).expect("the cap itself writes"), "u32::MAX is clamped to the cap");
        assert_ne!(hostile, write_dng(&raw, &opts(256)).expect("a normal tile writes"), "the clamp is not a no-op");
        assert_eq!(crate::probe(&hostile), Some(RawFormat::Dng), "the clamped output is still a DNG");
    }

    /// craft-libs #1759: a lossless-JPEG tile edge past the Deflate bound is refused before any tile is padded. 2050
    /// comes first, so a reverted guard fails on a small allocation before the multi-gigabyte ones.
    #[test]
    fn an_oversized_lj92_tile_is_refused() {
        let raw = tiny_raw();
        for tile in [2050, 65534, u32::MAX] {
            let opts = DngWriteOptions { compression: DngCompression::Lj92 { tile }, ..DngWriteOptions::default() };
            assert!(matches!(write_dng(&raw, &opts), Err(RawError::Limit("tile too large"))), "tile {tile}");
        }
        let back = crate::decode(&write_dng(&raw, &DngWriteOptions::default()).expect("default tiles write")).expect("decodes");
        assert_eq!(back.data, raw.data, "default tiles keep the samples");
    }

    /// `f32_to_f16` at every edge of the binary16 range, against bit patterns worked out by hand from the format (1 sign,
    /// 5 exponent, 10 mantissa bits): the largest finite value and the tie that rounds to infinity, the smallest normal and
    /// the largest subnormal, the smallest subnormal and the ties around it, round-half-to-even in the normal and the
    /// subnormal range, signed zero, infinities and NaN.
    #[test]
    fn f32_to_f16_is_pinned_at_the_edges_of_the_half_range() {
        let ulp = |e: i32| 2f32.powi(e);
        let cases: Vec<(&str, f32, u16)> = vec![
            ("one", 1.0, 0x3c00),
            ("minus two", -2.0, 0xc000),
            ("zero", 0.0, 0x0000),
            ("minus zero", -0.0, 0x8000),
            // the top: 65504 is the largest finite half; halfway to the next (65536) is 65520, a tie to the even
            // neighbour, which is infinity (the mantissa of 65504 is odd)
            ("largest finite half", 65504.0, 0x7bff),
            ("just under the overflow tie", f32::from_bits(65520f32.to_bits() - 1), 0x7bff),
            ("the overflow tie", 65520.0, 0x7c00),
            ("just over the overflow tie", f32::from_bits(65520f32.to_bits() + 1), 0x7c00),
            ("minus largest finite half", -65504.0, 0xfbff),
            ("minus the overflow tie", -65520.0, 0xfc00),
            ("a billion", 1e9, 0x7c00),
            ("f32 max", f32::MAX, 0x7c00),
            // the bottom of the normal range and the top of the subnormals
            ("smallest normal, 2^-14", ulp(-14), 0x0400),
            ("largest subnormal, 1023 * 2^-24", 1023.0 * ulp(-24), 0x03ff),
            ("smallest subnormal, 2^-24", ulp(-24), 0x0001),
            ("minus smallest subnormal", -ulp(-24), 0x8001),
            // 2^-25 is halfway between 0 and 2^-24: ties to even (0), just above it up
            ("the underflow tie, 2^-25", ulp(-25), 0x0000),
            ("just over the underflow tie", ulp(-25) * (1.0 + f32::EPSILON), 0x0001),
            ("just under the underflow tie", ulp(-25) * (1.0 - f32::EPSILON / 2.0), 0x0000),
            ("minus the underflow tie", -ulp(-25), 0x8000),
            ("below it, 2^-26", ulp(-26), 0x0000),
            ("smallest f32 subnormal", f32::from_bits(1), 0x0000),
            // subnormal ties: 1.5 * 2^-24 (between 1 and 2, even is 2) and 2.5 * 2^-24 (between 2 and 3, even is 2)
            ("tie between subnormals 1 and 2", 1.5 * ulp(-24), 0x0002),
            ("tie between subnormals 2 and 3", 2.5 * ulp(-24), 0x0002),
            ("just over the tie between 2 and 3", 2.5 * ulp(-24) * (1.0 + f32::EPSILON), 0x0003),
            // a subnormal tie that carries into the normal range: halfway between the largest subnormal and 2^-14
            ("tie up into the smallest normal", 1023.5 * ulp(-24), 0x0400),
            // normal ties: 1 + 2^-11 is halfway between 0x3c00 (even) and 0x3c01; 1 + 3 * 2^-11 between 0x3c01 and 0x3c02 (even)
            ("normal tie, even below", 1.0 + ulp(-11), 0x3c00),
            ("normal tie, even above", 1.0 + 3.0 * ulp(-11), 0x3c02),
            ("just over a normal tie", 1.0 + ulp(-11) + ulp(-23), 0x3c01),
            ("just under a normal tie", 1.0 + ulp(-11) - ulp(-23), 0x3c00),
            ("a mantissa carry into the exponent", 2.0 - ulp(-12), 0x4000),
            // not finite
            ("infinity", f32::INFINITY, 0x7c00),
            ("minus infinity", f32::NEG_INFINITY, 0xfc00),
        ];
        for (what, v, want) in cases {
            assert_eq!(f32_to_f16(v), want, "{what}: {v:e} -> {:#06x}", f32_to_f16(v));
        }
        // NaN stays a NaN (exponent all ones, a mantissa bit set), never infinity, whatever its payload or sign
        for bits in [0x7fc0_0000u32, 0x7f80_0001, 0xffc0_0000, 0x7fff_ffff] {
            let h = f32_to_f16(f32::from_bits(bits));
            assert_eq!(h & 0x7c00, 0x7c00, "{bits:#x}: exponent");
            assert_ne!(h & 0x03ff, 0, "{bits:#x}: a NaN must not become infinity ({h:#06x})");
        }
    }

    /// The lossy DNG's 8-bit code of a linear sample: the shared finite rule, then 0..=1 on the 1/2.2 curve. +infinity is white
    /// (it used to be black), NaN and -infinity black, out-of-range values held, a mid value on the curve.
    #[test]
    fn a_lossy_code_follows_the_shared_finite_rule() {
        let inv = 1.0 / LOSSY_GAMMA as f32;
        let code = |v: f32| lossy_code(v, inv);
        assert_eq!([code(f32::INFINITY), code(f32::MAX), code(2.0), code(1.0)], [255; 4], "white and above");
        assert_eq!([code(f32::NAN), code(f32::NEG_INFINITY), code(-1.0), code(-0.0), code(0.0)], [0; 5], "black and below");
        assert_eq!(code(0.5), 186, "0.5^(1/2.2) * 255 = 186.1");
    }

    /// A half-float DNG holds every sample as a finite half: +infinity and anything past 65504 are 65504 (past the half range
    /// it would round to infinity, which readers of the file take for damage), NaN and -infinity are 0, negative values within
    /// the range are kept (black-subtracted data). 32-bit float data is stored as it is.
    #[test]
    fn half_float_samples_are_finite_and_held_to_the_half_range() {
        let vals = [70000.0, f32::INFINITY, f32::NEG_INFINITY, f32::NAN, -70000.0, -3.5, 65504.0, 0.25];
        let (w, h) = (4usize, 2usize);
        let full = Rect::new(0, 0, w, h);
        let raw = RawImage {
            cpp: 1,
            width: w,
            height: h,
            data: RawData::F32(vals.to_vec()),
            bits: 32,
            white: vec![1.0],
            active_area: full,
            crop: full,
            ..tiny_raw()
        };
        let back = |half| {
            let opts = DngWriteOptions { compression: DngCompression::Deflate { tile: 16, half }, ..DngWriteOptions::default() };
            match crate::decode(&write_dng(&raw, &opts).expect("writes")).expect("decodes").data {
                RawData::F32(v) => v,
                other => panic!("float data expected, got {other:?}"),
            }
        };
        assert_eq!(back(true), vec![65504.0, 65504.0, 0.0, 0.0, -65504.0, -3.5, 65504.0, 0.25]);
        // 32-bit floats are not touched here (the reader makes them finite when it reads them)
        let wide = back(false);
        assert_eq!(wide.first(), Some(&70000.0));
        assert_eq!(wide.get(5), Some(&-3.5));
    }

    /// (`DNGVersion`, `DNGBackwardVersion`) of a DNG as written.
    fn versions(dng: &[u8]) -> ([u8; 4], [u8; 4]) {
        let tiff = lcc_tiff::Tiff::parse(dng).expect("the DNG parses");
        let tag = |t| <[u8; 4]>::try_from(tiff.ifds[0].bytes(t).expect("the version tag is written")).expect("four bytes");
        (tag(t::DNG_VERSION), tag(t::DNG_BACKWARD_VERSION))
    }

    fn float_raw() -> RawImage {
        RawImage { data: RawData::F32(vec![0.25; 64]), bits: 32, white: vec![1.0], ..tiny_raw() }
    }

    fn gain_map(gamma: f32) -> crate::gaintable::GainTableMap {
        crate::gaintable::GainTableMap {
            points_v: 1,
            points_h: 1,
            points_n: 2,
            spacing_v: 1.0,
            spacing_h: 1.0,
            origin_v: 0.0,
            origin_h: 0.0,
            weights: [0.0, 1.0, 0.0, 0.0, 0.0],
            gamma,
            gains: vec![1.0, 2.0],
        }
    }

    /// `DNGBackwardVersion` is the oldest specification that has everything the file uses, `DNGVersion` is that or 1.4, and the
    /// two always agree with the tags actually written: a plain integer raw is 1.3 (what the writer has always said), Adobe
    /// Deflate, float samples, the floating-point predictor and the lossy coding are 1.4, a gain table map 1.6 (version 1) or
    /// 1.7 (version 2), a `WarpRectilinear2` opcode 1.6. Never a backward version the reader refuses (above 1.7) nor above
    /// `DNGVersion`.
    #[test]
    fn the_dng_versions_follow_the_features_written() {
        let opts = |compression| DngWriteOptions { compression, ..DngWriteOptions::default() };
        let plain = [
            ("uncompressed integer", tiny_raw(), opts(DngCompression::Uncompressed), [1, 3]),
            ("lossless JPEG integer", tiny_raw(), opts(DngCompression::Lj92 { tile: 16 }), [1, 3]),
            ("deflate integer (predictor 2)", tiny_raw(), opts(DngCompression::Deflate { tile: 16, half: false }), [1, 4]),
            ("deflate float", float_raw(), opts(DngCompression::Deflate { tile: 16, half: false }), [1, 4]),
            ("deflate half float", float_raw(), opts(DngCompression::Deflate { tile: 16, half: true }), [1, 4]),
            ("uncompressed float", float_raw(), opts(DngCompression::Uncompressed), [1, 4]),
            ("lossy JPEG", tiny_raw(), opts(DngCompression::LossyJpeg { tile: 16, quality: 90, long_edge: None }), [1, 4]),
        ];
        let mut cases: Vec<(String, RawImage, DngWriteOptions, [u8; 2])> =
            plain.into_iter().map(|(what, raw, o, need)| (what.to_string(), raw, o, need)).collect();
        for (what, gamma, need) in [("gain table map version 1", 1.0, [1, 6]), ("gain table map version 2", 2.0, [1, 7])] {
            let mut raw = tiny_raw();
            raw.color.profile.gain_table_map = Some(gain_map(gamma));
            cases.push((what.to_string(), raw, opts(DngCompression::Uncompressed), need));
        }
        let wr2 = crate::Opcode::WarpRectilinear2 {
            planes: vec![[0.0; crate::opcodes::WR2_LEN]; 3],
            center: [0.5, 0.5],
            reciprocal: false,
            header: Default::default(),
        };
        let fix = crate::Opcode::FixBadPixelsConstant { constant: 0, bayer_phase: 0, header: Default::default() };
        // an opcode from a specification newer than the one defining its id, as a file states it in its header
        let newer = |version: u32, flags: u32| crate::Opcode::Unknown {
            id: 0x7000,
            params: vec![],
            header: crate::OpcodeHeader::read(0x7000, version, flags),
        };
        let optional_wr2 = wr2.clone().with_header(crate::OpcodeHeader::OPTIONAL);
        // (DNG 1.7.1.0 Compatibility Issues 7 and 16: the backward version is the highest of the opcodes not marked optional)
        let list_cases = [
            ("a required WarpRectilinear2 opcode", vec![fix.clone(), wr2.clone()], [1, 6]),
            ("an optional WarpRectilinear2 opcode (a reader may skip it)", vec![fix.clone(), optional_wr2.clone()], [1, 3]),
            ("an optional and a required WarpRectilinear2", vec![optional_wr2, wr2.clone()], [1, 6]),
            (
                "a WarpRectilinear2 whose header says 1.3 (its id is 1.6 whatever the header)",
                vec![wr2.clone().with_header(crate::OpcodeHeader::read(14, 0x0103_0000, 0))],
                [1, 6],
            ),
            ("a 1.3 opcode", vec![fix.clone()], [1, 3]),
            ("a required opcode of version 1.5", vec![fix.clone(), newer(0x0105_0000, 0)], [1, 5]),
            ("a required opcode of version 1.7", vec![newer(0x0107_0000, 2)], [1, 7]),
            ("an optional opcode of version 1.5", vec![newer(0x0105_0000, 1)], [1, 3]),
            ("an optional opcode of version 1.5 with the preview bit as well", vec![newer(0x0105_0000, 3)], [1, 3]),
            ("a required opcode of version 1.9 (held to what the reader opens)", vec![newer(0x0109_0000, 0)], [1, 7]),
            ("a required opcode of version 2.0", vec![newer(0x0200_0000, 0)], [1, 7]),
            ("a required opcode of version 255.255", vec![newer(0xffff_ffff, 0)], [1, 7]),
            ("a required opcode of version 0", vec![newer(0, 0)], [1, 3]),
        ];
        for (what, list, need) in list_cases {
            // (each list is checked where it can be: list 1 and 3 count as well as list 2)
            for n in [1, 2, 3] {
                let mut raw = tiny_raw();
                match n {
                    1 => raw.opcodes.list1 = list.clone(),
                    2 => raw.opcodes.list2 = list.clone(),
                    _ => raw.opcodes.list3 = list.clone(),
                }
                cases.push((format!("{what} in list {n}"), raw, opts(DngCompression::Uncompressed), need));
            }
        }
        // the newest feature decides, not the first one found
        let mut both = float_raw();
        both.color.profile.gain_table_map = Some(gain_map(1.0));
        cases.push(("float and a version 1 map".to_string(), both, opts(DngCompression::Deflate { tile: 16, half: true }), [1, 6]));
        for (what, raw, o, need) in cases {
            let dng = write_dng(&raw, &o).unwrap_or_else(|e| panic!("{what}: {e}"));
            let (version, backward) = versions(&dng);
            assert_eq!(backward, [need[0], need[1], 0, 0], "{what}: DNGBackwardVersion");
            assert_eq!(version, [1, need[1].max(4), 0, 0], "{what}: DNGVersion");
            assert!(crate::decode(&dng).is_ok(), "{what}: the reader (which refuses a backward version past 1.7) takes it");
        }
    }

    /// Which Software tags mean "the older writer, CFA at the sensor origin": exactly the names of the list given, trimmed, exact
    /// (no prefix, no case folding), and no name of the app's own: not the current display name, not a settings directory,
    /// not what this writer stamps now, unless the list has it. The real list is the brand file's.
    #[test]
    fn only_the_listed_bare_names_mark_the_older_writer() {
        let names = ["Old Name", "Older"];
        for yes in ["Old Name", "  Old Name\t", "Older", "Older\n"] {
            assert!(is_bare_name_of(yes, &names), "{yes:?}");
        }
        let own = [lcc_brand::DISPLAY_NAME, &software(), "Old Name DNG 2", "old name", "Old", "Old Names", "", "Adobe Photoshop Lightroom"];
        for no in own.into_iter().chain(lcc_brand::LEGACY_SETTINGS_DIRS.iter().copied()) {
            assert!(!is_bare_name_of(no, &names), "{no:?}");
        }
        assert!(!is_bare_name_of("Old Name", &[]), "no list, no legacy writer");
        // the real list: what the writer stamps today is not in it, and every entry of it is read as legacy
        assert!(!is_legacy_software(&software()));
        for name in lcc_brand::LEGACY_BARE_SOFTWARE_NAMES {
            assert!(is_legacy_software(name), "{name}");
        }
    }

    /// The tile edge rule at the edges of each of its conditions (the table every coding takes it from): rounded down to a
    /// multiple of the unit, never below it, held to 2048 or refused past it, the alignment applied before the bound.
    #[test]
    fn the_tile_edge_rule_is_pinned_at_every_edge() {
        let clamp = |tile| tile_edge(tile, 16, PastMax::Clamp).expect("clamping never refuses");
        for (tile, want) in [
            (0, 16),
            (1, 16),
            (15, 16),
            (16, 16),
            (17, 16),
            (31, 16),
            (32, 32),
            (47, 32),
            (2031, 2016),
            (2032, 2032),
            (2047, 2032),
            (2048, 2048),
            (2049, 2048),
            (2063, 2048),
            (4096, 2048),
            (u32::MAX, 2048),
        ] {
            assert_eq!(clamp(tile), want, "unit 16, tile {tile}");
        }
        let refuse = |tile| tile_edge(tile, 2, PastMax::Refuse).ok();
        for (tile, want) in [
            (0, Some(2)),
            (1, Some(2)),
            (2, Some(2)),
            (3, Some(2)),
            (4, Some(4)),
            (255, Some(254)),
            (256, Some(256)),
            (2046, Some(2046)),
            (2047, Some(2046)),
            (2048, Some(2048)),
            // odd, so aligned down to 2048 first: within the bound
            (2049, Some(2048)),
            (2050, None),
            (2051, None),
            (65534, None),
            (u32::MAX, None),
        ] {
            assert_eq!(refuse(tile), want, "unit 2, tile {tile}");
        }
        assert!(matches!(tile_edge(2050, 2, PastMax::Refuse), Err(RawError::Limit("tile too large"))));
    }

    /// The tile width written to the file for each coding and each requested edge, and (for the lossless codings) the samples
    /// read back unchanged: the policy is one, whichever tile coder takes it. `tile_edge` gives the edge, then the reader's own
    /// limits hold it down over this 8 x 8 picture ([`readable_tile_edge`]: a tile past the image is mostly padding, which the
    /// reader refuses past 1 Mi samples of it, so 1024 is the most it accepts here).
    #[test]
    fn every_tile_coding_writes_the_edge_the_rule_gives() {
        let tile_width = |dng: &[u8]| {
            let tiff = lcc_tiff::Tiff::parse(dng).expect("parses");
            let ifd = &tiff.ifds[0];
            assert_eq!(ifd.u32(t::TILE_LENGTH), ifd.u32(t::TILE_WIDTH), "square tiles");
            ifd.u32(t::TILE_WIDTH).expect("tiled")
        };
        let raw = tiny_raw();
        let fit = |want: u32, unit: usize| readable_tile_edge(want as usize, unit, raw.width, raw.height, raw.cpp) as u32;
        assert_eq!((fit(2048, 16), fit(2032, 16), fit(1024, 16), fit(1040, 16), fit(2048, 2), fit(1026, 2)), (1024, 1024, 1024, 1024, 1024, 1024));
        let deflate = |raw: &RawImage, tile, half| {
            let opts = DngWriteOptions { compression: DngCompression::Deflate { tile, half }, ..DngWriteOptions::default() };
            write_dng(raw, &opts).expect("writes")
        };
        for (tile, want) in [(0, 16), (15, 16), (16, 16), (17, 16), (2047, 2032), (2048, 2048), (2049, 2048), (4096, 2048)] {
            let want = fit(want, 16);
            assert_eq!(tile_width(&deflate(&raw, tile, false)), want, "deflate, integer, tile {tile}");
            assert_eq!(tile_width(&deflate(&float_raw(), tile, true)), want, "deflate, half float, tile {tile}");
        }
        assert_eq!(crate::decode(&deflate(&raw, 17, false)).expect("decodes").data, raw.data, "padded tiles read back");
        let lj92 = |tile| write_dng(&raw, &DngWriteOptions { compression: DngCompression::Lj92 { tile }, ..DngWriteOptions::default() });
        for (tile, want) in [(0, 2), (1, 2), (2, 2), (3, 2), (4, 4), (2046, 2046), (2047, 2046), (2048, 2048), (2049, 2048)] {
            let dng = lj92(tile).unwrap_or_else(|e| panic!("lj92 tile {tile}: {e}"));
            assert_eq!(tile_width(&dng), fit(want, 2), "lj92, tile {tile}");
            assert_eq!(crate::decode(&dng).expect("decodes").data, raw.data, "lj92 tile {tile}: the samples");
        }
        for tile in [2050, 2051, 65534, u32::MAX] {
            assert!(matches!(lj92(tile), Err(RawError::Limit("tile too large"))), "lj92, tile {tile}");
        }
        let mosaic = RawImage { cfa: Some(crate::Cfa::bayer("RGGB").expect("a Bayer pattern")), ..tiny_raw() };
        // a lossy DNG stores the developed picture: three 8-bit samples a pixel, so the reader's padding limit bites sooner
        let lossy_fit = |want: u32| readable_tile_edge(want as usize, 16, 8, 8, 3) as u32;
        assert_eq!(lossy_fit(2048), 592);
        for (tile, want) in [(15, 16), (17, 16), (2047, 2032), (2049, 2048), (4096, 2048)] {
            let opts =
                DngWriteOptions { compression: DngCompression::LossyJpeg { tile, quality: 90, long_edge: None }, ..DngWriteOptions::default() };
            assert_eq!(tile_width(&write_dng(&mosaic, &opts).expect("writes")), lossy_fit(want), "lossy, tile {tile}");
        }
    }

    /// The lossy quality is held to 1..=100: below and above are the ends, and the ends themselves differ from their
    /// neighbours (so neither end is clamped further in).
    #[test]
    fn the_lossy_quality_is_held_to_one_through_one_hundred() {
        let mosaic = RawImage { cfa: Some(crate::Cfa::bayer("RGGB").expect("a Bayer pattern")), ..tiny_raw() };
        let at = |quality| {
            let opts =
                DngWriteOptions { compression: DngCompression::LossyJpeg { tile: 16, quality, long_edge: None }, ..DngWriteOptions::default() };
            write_dng(&mosaic, &opts).expect("writes")
        };
        assert_eq!(at(0), at(1), "0 is held to 1");
        assert_ne!(at(1), at(2), "1 is not held further up");
        assert_ne!(at(99), at(100), "100 is not held further down");
        assert_eq!(at(101), at(100), "101 is held to 100");
        assert_eq!(at(255), at(100), "255 is held to 100");
    }

    /// Edge replication of the one gather every tile coding uses: tiles hold `tile × tile` pixels of every sample, pixels past the
    /// right and bottom edge repeat the last column and row, in a grid of tiles numbered row-major.
    #[test]
    fn a_tile_gather_replicates_the_last_column_and_row() {
        // a 3 × 2 raster of 2 samples a pixel: pixel (x, y) = [10 y + x, 100 + 10 y + x]
        let v: Vec<u16> = (0..2).flat_map(|y| (0..3).flat_map(move |x| [10 * y + x, 100 + 10 * y + x])).collect();
        let at = |x: u16, y: u16| [10 * y + x, 100 + 10 * y + x];
        assert_eq!(tile_grid(3, 2, 4), (1, 1));
        let whole = gather_tile(&v, (3, 2, 2), 4, 1, 0);
        let want: Vec<u16> = [0u16, 1, 2, 2]
            .iter()
            .flat_map(|&x| at(x, 0))
            .chain([0u16, 1, 2, 2].iter().flat_map(|&x| at(x, 1)))
            .chain([0u16, 1, 2, 2].iter().flat_map(|&x| at(x, 1)))
            .chain([0u16, 1, 2, 2].iter().flat_map(|&x| at(x, 1)))
            .collect();
        assert_eq!(whole, want, "one 4 × 4 tile");
        // 2 × 2 tiles over the same raster: 2 across, 2 in all; the second starts at column 2
        assert_eq!(tile_grid(3, 2, 2), (2, 2));
        assert_eq!(gather_tile(&v, (3, 2, 2), 2, 2, 0), [at(0, 0), at(1, 0), at(0, 1), at(1, 1)].concat());
        assert_eq!(gather_tile(&v, (3, 2, 2), 2, 2, 1), [at(2, 0), at(2, 0), at(2, 1), at(2, 1)].concat());
        // exact multiples have no padding and a count of exactly the tiles needed (4 × 4 over 2 × 2 tiles)
        assert_eq!(tile_grid(4, 4, 2), (2, 4));
        assert_eq!(tile_grid(5, 4, 2), (3, 6), "one pixel past a multiple needs another column of tiles");
    }

    /// The Exif directory a DNG gets with `exif: true`, read back: the capture time and its sub-seconds (three digits) and
    /// time-zone offset (sign, hours, minutes) in both the original and digitized slots, the exposure data as rationals, ISO and
    /// the 35 mm focal length as SHORTs held to 65535, and the lens. A value that is no value (a zero or negative exposure time,
    /// aperture or focal length, a 35 mm focal length under 1, an empty lens name, a date that stops at the month) is left out,
    /// and a directory with nothing in it is not written.
    #[test]
    fn the_exif_directory_is_written_from_the_metadata_and_read_back() {
        use lcc_meta::{DatePrecision, DateTime, Metadata};
        let when = |offset_minutes| DateTime {
            year: 2026,
            month: 3,
            day: 4,
            hour: 5,
            minute: 6,
            second: 7,
            millis: 8,
            offset_minutes,
            ..Default::default()
        };
        let exif_of = |m: Metadata| {
            let raw = RawImage { metadata: m, ..tiny_raw() };
            let dng = write_dng(&raw, &DngWriteOptions { exif: true, ..DngWriteOptions::default() }).expect("writes");
            lcc_tiff::Tiff::parse(&dng).expect("parses").ifds[0].exif.as_deref().cloned()
        };
        let m = Metadata {
            capture_time: Some(when(Some(-330))),
            exposure_time: Some(0.004),
            f_number: Some(2.8),
            iso: Some(100_000),
            exposure_bias: Some(-0.7),
            focal_length: Some(50.0),
            focal_length_35mm: Some(75.4),
            lens_make: Some("Lens Maker".into()),
            lens_model: Some("Lens 50".into()),
            ..Default::default()
        };
        let e = exif_of(m.clone()).expect("an Exif directory");
        for (date, subsec, off) in [
            (t::DATE_TIME_ORIGINAL, t::SUBSEC_TIME_ORIGINAL, t::OFFSET_TIME_ORIGINAL),
            (t::DATE_TIME_DIGITIZED, t::SUBSEC_TIME_DIGITIZED, t::OFFSET_TIME_DIGITIZED),
        ] {
            assert_eq!(e.string(date).as_deref(), Some("2026:03:04 05:06:07"));
            assert_eq!(e.string(subsec).as_deref(), Some("008"), "milliseconds, three digits");
            assert_eq!(e.string(off).as_deref(), Some("-05:30"), "a negative offset is -hh:mm");
        }
        let close = |tag, want: f64| {
            assert!(e.f64s(tag).and_then(|v| v.first().copied()).is_some_and(|v| (v - want).abs() < 1e-9), "tag {tag}: {:?}", e.f64s(tag))
        };
        close(t::EXPOSURE_TIME, 0.004);
        close(t::F_NUMBER, 2.8);
        close(t::EXPOSURE_BIAS, -0.7);
        close(t::FOCAL_LENGTH, 50.0);
        assert_eq!(e.u32(t::ISO_SPEED), Some(65535), "ISO is held to a SHORT");
        assert_eq!(e.u32(t::FOCAL_LENGTH_35MM), Some(75));
        assert_eq!(e.string(t::LENS_MAKE).as_deref(), Some("Lens Maker"));
        assert_eq!(e.string(t::LENS_MODEL).as_deref(), Some("Lens 50"));
        // offsets: positive, on the hour, a quarter hour, the day's edges
        for (minutes, want) in [(90, "+01:30"), (0, "+00:00"), (-60, "-01:00"), (345, "+05:45"), (-1, "-00:01")] {
            let e = exif_of(Metadata { capture_time: Some(when(Some(minutes))), ..Default::default() }).expect("a directory");
            assert_eq!(e.string(t::OFFSET_TIME_ORIGINAL).as_deref(), Some(want), "{minutes} minutes");
        }
        // no offset stated: none written
        let e = exif_of(Metadata { capture_time: Some(when(None)), ..Default::default() }).expect("a directory");
        assert!(!e.contains(t::OFFSET_TIME_ORIGINAL) && e.contains(t::DATE_TIME_ORIGINAL));
        // sub-seconds are zero padded to three digits, and 999 is as written
        for (millis, want) in [(0, "000"), (9, "009"), (999, "999")] {
            let e = exif_of(Metadata { capture_time: Some(DateTime { millis, ..when(None) }), ..Default::default() }).expect("a directory");
            assert_eq!(e.string(t::SUBSEC_TIME_ORIGINAL).as_deref(), Some(want), "{millis} ms");
        }
        // values that are no values
        let none = Metadata {
            capture_time: Some(DateTime { precision: DatePrecision::Month, ..when(None) }),
            exposure_time: Some(0.0),
            f_number: Some(0.0),
            focal_length: Some(-1.0),
            focal_length_35mm: Some(0.99),
            lens_make: Some(String::new()),
            lens_model: Some(String::new()),
            ..Default::default()
        };
        assert!(exif_of(none).is_none(), "nothing to say, no directory");
        assert!(exif_of(Metadata::default()).is_none());
        // the smallest values that are values
        let e = exif_of(Metadata { f_number: Some(0.1), exposure_time: Some(1e-4), focal_length_35mm: Some(1.0), ..Default::default() })
            .expect("a directory");
        assert!(e.contains(t::F_NUMBER) && e.contains(t::EXPOSURE_TIME));
        assert_eq!(e.u32(t::FOCAL_LENGTH_35MM), Some(1), "a 35 mm focal length of exactly 1 is kept");
        // and the directory is off unless asked for
        let raw = RawImage { metadata: m, ..tiny_raw() };
        let plain = lcc_tiff::Tiff::parse(&write_dng(&raw, &DngWriteOptions::default()).expect("writes")).expect("parses");
        assert!(plain.ifds[0].exif.is_none());
    }

    /// The bit depth a lossless JPEG tile is coded at is at least 2 (the coder has no 1-bit precision): all-zero data from a
    /// 1-bit source is stored at 2 bits, and reads back; the depth is otherwise the larger of the data's own and the source's.
    #[test]
    fn the_stored_bit_depth_has_a_floor_of_two_and_follows_the_data() {
        let bits_of = |raw: &RawImage| {
            // (the sensor's white level fits the stored depth too, #3429: here it is the source's own depth)
            let mut raw = raw.clone();
            raw.white = vec![((1u32 << raw.bits.clamp(1, 16)) - 1) as f32];
            let raw = &raw;
            let dng =
                write_dng(raw, &DngWriteOptions { compression: DngCompression::Lj92 { tile: 16 }, ..DngWriteOptions::default() }).expect("writes");
            let tiff = lcc_tiff::Tiff::parse(&dng).expect("parses");
            assert_eq!(crate::decode(&dng).expect("decodes").data, raw.data, "reads back");
            tiff.ifds[0].u32(t::BITS_PER_SAMPLE).expect("BitsPerSample")
        };
        assert_eq!(bits_of(&RawImage { data: RawData::U16(vec![0; 64]), bits: 1, ..tiny_raw() }), 2);
        assert_eq!(bits_of(&RawImage { data: RawData::U16(vec![0; 64]), bits: 0, ..tiny_raw() }), 2);
        assert_eq!(bits_of(&RawImage { data: RawData::U16(vec![1; 64]), bits: 1, ..tiny_raw() }), 2, "data of 1 needs one bit, the floor is 2");
        assert_eq!(bits_of(&RawImage { data: RawData::U16(vec![0; 64]), bits: 3, ..tiny_raw() }), 3, "the source's depth");
        assert_eq!(bits_of(&RawImage { data: RawData::U16(vec![7; 64]), bits: 3, ..tiny_raw() }), 3);
        assert_eq!(bits_of(&RawImage { data: RawData::U16(vec![8; 64]), bits: 3, ..tiny_raw() }), 4, "data past the source's depth");
        assert_eq!(bits_of(&RawImage { data: RawData::U16(vec![u16::MAX; 64]), bits: 12, ..tiny_raw() }), 16);
    }

    /// A black level stated once is written once per sample of a pixel (RGB data), and one stated per sample is written as is.
    #[test]
    fn a_single_black_level_is_written_for_every_sample_of_a_pixel() {
        let blacks = |black: BlackLevel, cpp: usize| {
            let (w, h) = (4usize, 4usize);
            let full = Rect::new(0, 0, w, h);
            let raw = RawImage {
                cpp,
                width: w,
                height: h,
                data: RawData::U16(vec![100; w * h * cpp]),
                black,
                white: vec![4095.0],
                active_area: full,
                crop: full,
                ..tiny_raw()
            };
            let dng = write_dng(&raw, &DngWriteOptions { compression: DngCompression::Uncompressed, ..DngWriteOptions::default() }).expect("writes");
            lcc_tiff::Tiff::parse(&dng).expect("parses").ifds[0].f64s(t::BLACK_LEVEL).expect("BlackLevel")
        };
        assert_eq!(blacks(BlackLevel::uniform(5.0), 3), vec![5.0, 5.0, 5.0]);
        assert_eq!(blacks(BlackLevel::uniform(5.0), 1), vec![5.0]);
        let per_sample = BlackLevel { values: vec![1.0, 2.0, 3.0], ..BlackLevel::uniform(0.0) };
        assert_eq!(blacks(per_sample, 3), vec![1.0, 2.0, 3.0]);
    }

    /// `decode_unlifted` gives the samples as the writer stored them; `decode` raises a colour piled up below the stated white
    /// to the white (the saturation lift), so for a raw whose samples clip early the two differ and only the first is the raw.
    #[test]
    fn decode_unlifted_returns_what_was_stored_and_decode_lifts_the_clipped_colour() {
        let data: Vec<u16> = (0..64 * 64).map(|i| (528 + ((i % 64) * 60 + (i / 64) * 7) as u16 % 4000).min(3567)).collect();
        let full = Rect::new(0, 0, 64, 64);
        let raw = RawImage {
            width: 64,
            height: 64,
            data: RawData::U16(data),
            cfa: crate::Cfa::bayer("RGGB"),
            black: BlackLevel::uniform(528.0),
            white: vec![4095.0],
            active_area: full,
            crop: full,
            ..tiny_raw()
        };
        let dng = write_dng(&raw, &DngWriteOptions::default()).expect("writes");
        assert_eq!(crate::decode_unlifted(&dng).expect("decodes").data, raw.data, "as stored");
        let lifted = crate::decode(&dng).expect("decodes");
        assert_ne!(lifted.data, raw.data, "the clipped samples are raised to the white");
        assert_eq!(lifted.info(), crate::decode_unlifted(&dng).expect("decodes").info(), "nothing else differs");
        // a file that is not a DNG: the same answer as decode (the vendor decoders never lift)
        assert!(crate::decode_unlifted(b"not a raw file").is_err());
    }

    /// The calibration illuminants travel with whichever matrices of that calibration there are: any of the colour, forward
    /// and calibration matrices makes the writer state the illuminant (a forward matrix alone used to lose it), and with none
    /// of them there is none to state.
    #[test]
    fn a_calibrations_illuminant_is_written_for_any_of_its_matrices() {
        let m = || Some(Mat3([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]));
        let illuminants = |color: crate::ColorData| {
            let raw = RawImage { color, ..tiny_raw() };
            let dng = write_dng(&raw, &DngWriteOptions::default()).expect("writes");
            let tiff = lcc_tiff::Tiff::parse(&dng).expect("parses");
            let back = crate::decode(&dng).expect("decodes").color.illuminant;
            let tags = [t::CALIBRATION_ILLUMINANT_1, t::CALIBRATION_ILLUMINANT_2].map(|tag| tiff.ifds[0].u32(tag));
            (tags, back)
        };
        let with = |f: &dyn Fn(&mut crate::ColorData, usize)| {
            let mut c = crate::ColorData { illuminant: [17, 21], ..Default::default() };
            f(&mut c, 1);
            c
        };
        assert_eq!(illuminants(with(&|c, i| c.color_matrix[i] = m())), ([None, Some(21)], [0, 21]), "a colour matrix");
        assert_eq!(illuminants(with(&|c, i| c.forward_matrix[i] = m())), ([None, Some(21)], [0, 21]), "a forward matrix");
        assert_eq!(illuminants(with(&|c, i| c.camera_calibration[i] = m())), ([None, Some(21)], [0, 21]), "a camera calibration");
        assert_eq!(illuminants(with(&|_, _| {})), ([None, None], [0, 0]), "no matrix of either calibration");
        let mut both = crate::ColorData { illuminant: [17, 21], ..Default::default() };
        both.color_matrix = [m(), m()];
        both.forward_matrix[0] = m();
        assert_eq!(illuminants(both), ([Some(17), Some(21)], [17, 21]));
    }

    fn hsv(hue: usize, shift: f32, srgb_value: bool) -> crate::profile::HsvTable {
        crate::profile::HsvTable {
            hue_divisions: hue,
            sat_divisions: 2,
            val_divisions: 2,
            data: (0..hue * 2 * 2).map(|i| [shift + i as f32, 1.0, 1.0]).collect(),
            srgb_value,
        }
    }

    /// The hue/saturation tables of the two calibrations round trip in the slot they were in: a table of calibration 2 alone
    /// stays in slot 2 (it used to come back as calibration 1's), both with one layout are kept, and the second of two that
    /// differ in dims or in the value encoding (one tag for both) is left out rather than written under the first's layout.
    #[test]
    fn the_hue_sat_tables_keep_their_calibration_slots() {
        let a = hsv(3, 0.0, false);
        let b = hsv(3, 10.0, false);
        let read = |maps: [Option<crate::profile::HsvTable>; 2]| {
            let mut raw = tiny_raw();
            raw.color.profile.hue_sat_map = maps;
            let dng = write_dng(&raw, &DngWriteOptions::default()).expect("writes");
            crate::decode(&dng).expect("decodes").color.profile.hue_sat_map
        };
        assert_eq!(read([Some(a.clone()), Some(b.clone())]), [Some(a.clone()), Some(b.clone())], "both, one layout");
        assert_eq!(read([Some(a.clone()), None]), [Some(a.clone()), None], "calibration 1 alone");
        assert_eq!(read([None, Some(b.clone())]), [None, Some(b.clone())], "calibration 2 alone stays in slot 2");
        assert_eq!(read([None, None]), [None, None]);
        assert_eq!(read([Some(a.clone()), Some(hsv(4, 10.0, false))]), [Some(a.clone()), None], "other dims: the second is left out");
        assert_eq!(read([Some(a.clone()), Some(hsv(3, 10.0, true))]), [Some(a.clone()), None], "other encoding: the second is left out");
        let srgb = hsv(3, 0.0, true);
        assert_eq!(read([Some(srgb.clone()), Some(hsv(3, 10.0, true))]), [Some(srgb), Some(hsv(3, 10.0, true))], "both sRGB-encoded");
    }

    /// Uncompressed 32-bit float data is written in the file's byte order, exactly: every value (negative zero, subnormals and
    /// the extremes included) reads back with the same bits in both orders (non-finite ones are made finite by the reader).
    #[test]
    fn uncompressed_float_samples_read_back_bit_for_bit_in_both_byte_orders() {
        let vals = [0.0, -0.0, 1.0, -2.5, 0.1, f32::MIN_POSITIVE, f32::from_bits(1), f32::MAX, f32::MIN, 1e-30, 123456.78, 0.75];
        let raw = RawImage { width: 4, height: 3, data: RawData::F32(vals.to_vec()), bits: 32, white: vec![1.0], ..tiny_raw() };
        let raw = RawImage { active_area: Rect::new(0, 0, 4, 3), crop: Rect::new(0, 0, 4, 3), ..raw };
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let dng =
                write_dng(&raw, &DngWriteOptions { compression: DngCompression::Uncompressed, order, ..DngWriteOptions::default() }).expect("writes");
            let RawData::F32(back) = crate::decode(&dng).expect("decodes").data else { panic!("float data expected") };
            let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&back), bits(&vals), "{order:?}");
        }
    }

    /// The tags a DNG source has that this app does not use (the camera's noise model, the demosaic hint, the default user
    /// crop, the profile's render hints) are written back by a DNG export, as stated, in either byte order, in any storage; a
    /// lossy DNG, whose picture is demosaiced and scaled, drops them; a tag outside the list is never written from there; and
    /// the version tags follow (`DefaultUserCrop` is DNG 1.4).
    #[test]
    fn the_noise_profile_and_the_other_kept_tags_survive_a_dng_export() {
        use lcc_tiff::Value;
        let kept = vec![
            (t::BAYER_GREEN_SPLIT, Value::Long(vec![5])),
            (t::ANTI_ALIAS_STRENGTH, Value::Rational(vec![(3, 4)])),
            (t::SHADOW_SCALE, Value::Rational(vec![(1, 1)])),
            (t::BEST_QUALITY_SCALE, Value::Rational(vec![(5, 2)])),
            (t::COLORIMETRIC_REFERENCE, Value::Short(vec![1])),
            (t::NOISE_PROFILE, Value::Double(vec![1.5e-3, 2.5e-5, 3.5e-3, 4.5e-5])),
            (t::DEFAULT_BLACK_RENDER, Value::Long(vec![1])),
            (t::DEFAULT_USER_CROP, Value::Rational(vec![(1, 10), (1, 10), (9, 10), (9, 10)])),
        ];
        assert!(kept.windows(2).all(|w| w[0].0 < w[1].0), "fixture: in tag order, as the reader gives them");
        assert_eq!(
            kept.iter().map(|(t, _)| *t).collect::<Vec<_>>(),
            crate::dng::PASSTHROUGH_TAGS.iter().copied().collect::<std::collections::BTreeSet<_>>().into_iter().collect::<Vec<_>>(),
            "fixture: every listed tag"
        );
        let with = |passthrough: Vec<(u16, Value)>| RawImage { color: crate::ColorData { passthrough, ..Default::default() }, ..tiny_raw() };
        for order in [ByteOrder::Little, ByteOrder::Big] {
            for compression in [DngCompression::Uncompressed, DngCompression::Lj92 { tile: 16 }, DngCompression::Deflate { tile: 16, half: false }] {
                let dng = write_dng(&with(kept.clone()), &DngWriteOptions { compression, order, ..DngWriteOptions::default() }).expect("writes");
                assert_eq!(crate::decode(&dng).expect("decodes").color.passthrough, kept, "{order:?}, {compression:?}");
            }
        }
        // none in, none out; a tag outside the list is not written
        let dng = write_dng(&with(Vec::new()), &DngWriteOptions::default()).expect("writes");
        assert!(crate::decode(&dng).expect("decodes").color.passthrough.is_empty());
        let stray = with(vec![(t::ORIENTATION, Value::Short(vec![6])), (40_000, Value::Long(vec![1]))]);
        let dng = write_dng(&stray, &DngWriteOptions::default()).expect("writes");
        assert!(crate::decode(&dng).expect("decodes").color.passthrough.is_empty(), "only the listed tags");
        assert_eq!(crate::decode(&dng).expect("decodes").orientation, lcc_geom::Orientation::Normal, "and the stray tag changed nothing");
        // the lossy DNG's picture is no mosaic
        let mosaic = RawImage { cfa: crate::Cfa::bayer("RGGB"), ..with(kept.clone()) };
        let lossy =
            DngWriteOptions { compression: DngCompression::LossyJpeg { tile: 16, quality: 90, long_edge: None }, ..DngWriteOptions::default() };
        assert!(crate::decode(&write_dng(&mosaic, &lossy).expect("writes")).expect("decodes").color.passthrough.is_empty(), "lossy");
        // the version follows the tags: DefaultUserCrop is 1.4, the other kept tags are within the 1.3 baseline
        let backward = |tags: Vec<(u16, Value)>| versions(&write_dng(&with(tags), &DngWriteOptions::default()).expect("writes")).1;
        assert_eq!(backward(vec![(t::DEFAULT_USER_CROP, Value::Rational(vec![(0, 1), (0, 1), (1, 1), (1, 1)]))]), [1, 4, 0, 0]);
        assert_eq!(backward(vec![(t::NOISE_PROFILE, Value::Double(vec![1e-3, 1e-5]))]), [1, 3, 0, 0]);
    }

    /// The writers that keep the raw's own geometry (the lossless, Deflate and uncompressed ones: what convert-to-DNG and the
    /// pixel-shift merge call) keep a gain table map, with the active area whole or with a default crop inside it, since the
    /// map is positioned on the active area, which they write as it is (review pass 20261208-21dd: the one gate is
    /// `for_picture(ActiveArea)` in `write_dng`; the lossy writer's own framing is in `lossy_dng.rs`). Its colour look
    /// rides with it, and a raw without a map gets none.
    #[test]
    fn the_writers_that_keep_the_geometry_keep_the_gain_table_map() {
        let compressions = [
            ("uncompressed", DngCompression::Uncompressed),
            ("lossless JPEG", DngCompression::Lj92 { tile: 16 }),
            ("deflate", DngCompression::Deflate { tile: 16, half: false }),
        ];
        let map = gain_map(2.0);
        for (what, crop) in [("no crop", Rect::new(0, 0, 8, 8)), ("a default crop inside the active area", Rect::new(1, 1, 5, 6))] {
            for (name, compression) in compressions {
                let opts = DngWriteOptions { compression, ..DngWriteOptions::default() };
                let mut raw = RawImage { crop, ..tiny_raw() };
                raw.color.profile.gain_table_map = Some(map.clone());
                raw.color.profile.tone_curve = crate::profile::ToneCurve::from_tag(&[0.0, 0.0, 0.5, 0.6, 1.0, 1.0]);
                let back = crate::decode(&write_dng(&raw, &opts).expect("writes")).expect("decodes");
                assert_eq!(back.color.profile.gain_table_map.as_ref(), Some(&map), "{name}, {what}: the map is kept");
                assert_eq!(back.color.profile.tone_curve, raw.color.profile.tone_curve, "{name}, {what}: the rest of the look");
                raw.color.profile.gain_table_map = None;
                let back = crate::decode(&write_dng(&raw, &opts).expect("writes")).expect("decodes");
                assert_eq!(back.color.profile.gain_table_map, None, "{name}, {what}: no map in, none out");
            }
        }
    }

    /// An 8×8 linear 12-bit raw.
    fn tiny_raw() -> RawImage {
        let (w, h) = (8usize, 8usize);
        let full = Rect::new(0, 0, w, h);
        RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16((0..64).map(|i| i as u16 * 129).collect()),
            cfa: None,
            bits: 12,
            black: BlackLevel::uniform(0.0),
            white: vec![4095.0],
            active_area: full,
            crop: full,
            orientation: lcc_geom::Orientation::Normal,
            color: crate::ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: OpcodeLists::default(),
            metadata: Default::default(),
            lens_metadata: Default::default(),
        }
    }

    fn white_level(dng: &[u8]) -> Value {
        let tiff = lcc_tiff::Tiff::parse(dng).expect("the DNG parses");
        tiff.ifds[0].value(t::WHITE_LEVEL).cloned().expect("WhiteLevel is written")
    }

    /// #3191: float DNGs (HDR merge, Render to DNG) wrote `WhiteLevel` as RATIONAL, which the DNG
    /// spec doesn't allow and libtiff ignores ("Incompatible type for WhiteLevel").
    #[test]
    fn float_white_level_is_written_as_long() {
        let dng = write_rendered_dng(2, 2, &[0.25; 12], &lcc_color::SRGB, &Default::default(), None).expect("writes");
        assert_eq!(white_level(&dng), Value::Long(vec![1, 1, 1]));
        // a fractional float white level is rescaled to one
        // A float white level that isn't a whole number can't be stored as LONG, so the samples and black
        // level are rescaled to white = 1 and decode to the same normalized values.
        {
            let full = Rect::new(0, 0, 2, 1);
            let raw = RawImage {
                format: RawFormat::Dng,
                width: 2,
                height: 1,
                cpp: 1,
                data: RawData::F32(vec![0.05, 0.4]),
                cfa: None,
                bits: 32,
                black: BlackLevel::uniform(0.05),
                white: vec![0.5],
                active_area: full,
                crop: full,
                orientation: lcc_geom::Orientation::Normal,
                color: crate::ColorData::default(),
                wb_multipliers: None,
                linearized: false,
                pixel_aspect: 1.0,
                opcodes: OpcodeLists::default(),
                metadata: Default::default(),
                lens_metadata: Default::default(),
            };
            let dng = write_dng(&raw, &DngWriteOptions { compression: DngCompression::Deflate { tile: 16, half: false }, ..Default::default() })
                .expect("writes");
            assert_eq!(white_level(&dng), Value::Long(vec![1]));
            let back = crate::decode(&dng).expect("decodes");
            let RawData::F32(got) = &back.data else { panic!("float data expected") };
            assert_eq!(got, &vec![0.1, 0.8]);
            assert!((back.black.values[0] - 0.1).abs() < 1e-6, "black rescaled with the data: {:?}", back.black.values);
        }
    }
}
