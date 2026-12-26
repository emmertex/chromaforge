//! Merge inputs: scene-linear frames decoded from raw files (camera RGB, before white balance) or
//! standard images (linear light in the file's primaries), with their exposure from EXIF.

use lcc_color::Mat3;
use lcc_geom::Orientation;
use lcc_meta::Metadata;
use lcc_raster::Rgb32f;
use lcc_raster::resample::{Filter, fit};
use lcc_raw::{ColorData, Opcode, OpcodeHeader, RawImage};

use rayon::prelude::*;

use crate::{MergeError, Result};

/// What the RGB values of a frame mean.
#[derive(Clone, Debug, PartialEq)]
pub enum FrameColor {
    /// Camera RGB of a raw file (not white balanced): the DNG colour tags of the source.
    Camera(Box<ColorData>),
    /// Linear RGB with these primaries: linear RGB → XYZ (D50-adapted, ICC PCS).
    Linear { to_xyz_d50: Mat3 },
}

impl FrameColor {
    /// Make `multipliers` (green = 1) the as-shot white balance of camera colour. A DNG says it as `AsShotNeutral`, the
    /// reciprocal of the multipliers. The source's `AsShotWhiteXY` goes: a reader takes it before the neutral and the
    /// DNG spec has the two exclude each other, so a stale one would hide the white balance set here. Linear colour has
    /// no white balance to set, and multipliers that aren't finite and above zero change nothing.
    pub fn set_as_shot_multipliers(&mut self, multipliers: [f32; 3]) {
        if let FrameColor::Camera(c) = self
            && usable_multipliers(&multipliers)
        {
            c.as_shot_neutral = Some(neutral_of(multipliers));
            c.as_shot_white_xy = None;
        }
    }
}

/// Whether white-balance multipliers can be used: all finite and above zero.
fn usable_multipliers(multipliers: &[f32; 3]) -> bool {
    multipliers.iter().all(|v| v.is_finite() && *v > 0.0)
}

/// The camera-RGB neutral white-balance multipliers say: their reciprocal.
fn neutral_of(multipliers: [f32; 3]) -> [f64; 3] {
    multipliers.map(|v| 1.0 / f64::from(v))
}

/// One input photo.
#[derive(Clone, Debug)]
pub struct Frame {
    /// Scene-linear pixels; 1.0 = the sensor/file white level.
    pub image: Rgb32f,
    /// Values at or above this (any channel) are saturated.
    pub clip: f32,
    /// Capture brightness from EXIF, in EV: log2(t · ISO / N²) (higher = brighter frame); `None`
    /// when the file doesn't say.
    pub exposure: Option<f64>,
    pub raw: bool,
    pub color: FrameColor,
    /// How `image` must be rotated/flipped for display (`Normal` once applied).
    pub orientation: Orientation,
    pub metadata: Metadata,
    /// Raw files: the source's `BaselineExposure` (EV), carried into the output.
    pub baseline_exposure: f64,
    /// Raw files: the lens corrections the source applies (`WarpRectilinear`, `WarpRectilinear2`, `FixVignetteRadial`,
    /// in order), re-expressed for `image` (the default crop, not yet turned), for the merged DNG to carry. Empty for
    /// other sources and once [`Frame::orient`] has turned the pixels.
    pub lens: Vec<Opcode>,
    /// Raw files: how many opcodes the source's file declares that could not be read ([`lcc_raw::OpcodeLists::unread`]: a list
    /// past the reader's cap or cut short). The output DNG carries the lens corrections above and bakes the rest of the
    /// opcodes it read into the pixels; these were neither, so a result written from this frame is refused
    /// ([`crate::MergeError::OpcodesUnread`]) rather than silently lacking them. Kept by [`Frame::orient`].
    pub unread_opcodes: usize,
    /// Raw files: the as-shot white-balance multipliers from the vendor's maker notes (green = 1), for formats such
    /// as CR2 and NEF that have no `AsShotNeutral` of their own. `None` when the file doesn't say.
    pub wb_multipliers: Option<[f32; 3]>,
    /// The pixels were decoded from integer samples of a display-referred file (JPEG, PNG, 8/16-bit TIFF) through its
    /// transfer curve: the camera's own response curve is still in them ([`crate::response`]).
    pub display_referred: bool,
    /// A raw whose sensor samples are a Bayer mosaic: the pixels are its demosaic (or its binning), with the noise that leaves.
    /// What a merge's DNG says of its sources ([`lcc_raw::linear_source::MergeMarker::bayer`]).
    pub bayer: bool,
}

impl Frame {
    /// A frame from linear pixels in the develop working space (linear Rec.2020), e.g. a rendered
    /// procedural scene. `exposure` as in [`Frame::exposure`].
    pub fn from_linear_rec2020(image: Rgb32f, exposure: Option<f64>) -> Frame {
        let to_xyz_d50 = lcc_color::bradford(lcc_color::D65, lcc_color::D50).mul(&lcc_color::REC2020.to_xyz());
        let clip = detect_clip(&image);
        Frame {
            image,
            clip,
            exposure,
            raw: false,
            color: FrameColor::Linear { to_xyz_d50 },
            orientation: Orientation::Normal,
            metadata: Metadata::default(),
            baseline_exposure: 0.0,
            lens: Vec::new(),
            unread_opcodes: 0,
            wb_multipliers: None,
            display_referred: false,
            bayer: false,
        }
    }

    /// `Err` ([`crate::MergeError::OpcodesUnread`]) when the source's file declared opcodes that could not be read
    /// ([`Frame::unread_opcodes`]): the check a job makes before spending its time on a result [`crate::write_linear_dng`]
    /// would refuse. The same rule as the writer's ([`lcc_raw::OpcodeLists::require_all_read`]).
    pub fn require_opcodes_read(&self) -> Result<()> {
        lcc_raw::OpcodeLists { unread: self.unread_opcodes, ..Default::default() }.require_all_read().map_err(crate::MergeError::from_dng_write)
    }

    /// The camera-RGB neutral of this frame's white balance: the colour tags' `AsShotNeutral`, else
    /// what its maker-note multipliers say (a raw with a matrix of its own may have no neutral).
    /// `None` for linear colour, or when neither says.
    pub fn camera_neutral(&self) -> Option<[f64; 3]> {
        let FrameColor::Camera(c) = &self.color else { return None };
        c.as_shot_neutral.or_else(|| self.wb_multipliers.filter(usable_multipliers).map(neutral_of))
    }

    pub fn width(&self) -> usize {
        self.image.width
    }
    pub fn height(&self) -> usize {
        self.image.height
    }

    /// Apply the lens corrections to the pixels, for a merge whose result cannot carry them (a panorama). They are
    /// written for the unturned pixels: before [`Self::orient`].
    pub fn apply_lens(&mut self) -> std::result::Result<(), lcc_raster::AllocError> {
        lcc_raw::opcodes::apply_list3(&std::mem::take(&mut self.lens), &mut self.image)
    }

    /// Apply the display orientation to the pixels. The lens corrections, written for the unturned pixels, are dropped.
    pub fn orient(&mut self) {
        if self.orientation != Orientation::Normal {
            self.image = self.image.oriented(self.orientation);
            self.orientation = Orientation::Normal;
            self.lens.clear();
        }
    }
}

/// What a frame's RGB values mean, as far as putting frames together goes: raw camera colour of one camera model, or
/// linear colour of some primaries. A stitch or a stack adds pixels of several frames and tags the result with one
/// frame's colour, so the frames must [match](ColourKind::matches).
#[derive(Clone, Debug)]
pub(crate) enum ColourKind {
    Camera(Option<String>),
    Linear(Mat3),
}

impl ColourKind {
    pub(crate) fn of(f: &Frame) -> ColourKind {
        match &f.color {
            FrameColor::Camera(_) => ColourKind::Camera(f.metadata.model.clone()),
            FrameColor::Linear { to_xyz_d50 } => ColourKind::Linear(*to_xyz_d50),
        }
    }

    /// Whether the values of both mean the same colour. Profiles of one colour space differ in the fourth decimal; a
    /// raw that names no camera can't be told from another.
    pub(crate) fn matches(&self, other: &ColourKind) -> bool {
        match (self, other) {
            (ColourKind::Camera(a), ColourKind::Camera(b)) => a.is_none() || b.is_none() || a == b,
            (ColourKind::Linear(a), ColourKind::Linear(b)) => a.0.iter().flatten().zip(b.0.iter().flatten()).all(|(a, b)| (a - b).abs() < 2e-3),
            _ => false,
        }
    }

    /// `Err` unless every one of `kinds` matches the first.
    pub(crate) fn require_one<'a>(kinds: impl IntoIterator<Item = &'a ColourKind>) -> Result<()> {
        let mut kinds = kinds.into_iter();
        let Some(first) = kinds.next() else { return Ok(()) };
        if kinds.all(|k| first.matches(k)) {
            return Ok(());
        }
        Err(crate::MergeError::Mismatch(
            "the photos' colour differs (raw and rendered files, different colour profiles or different cameras); merge photos of one kind".into(),
        ))
    }
}

/// EV of a capture from its EXIF: log2(t · ISO / N²). ISO defaults to 100 and N to 1 when absent
/// (only ratios between frames matter); `None` without an exposure time.
pub fn exif_exposure(m: &Metadata) -> Option<f64> {
    let t = m.exposure_time.filter(|t| *t > 0.0 && t.is_finite())?;
    let iso = m.iso.filter(|i| *i > 0).unwrap_or(100) as f64;
    let n = m.f_number.filter(|n| *n > 0.0 && n.is_finite()).unwrap_or(1.0);
    Some((t * iso / (n * n)).log2())
}

/// The as-shot white balance `frames` agree on, as multipliers with green = 1: the median R/G and the median B/G of
/// the frames that have usable multipliers (all three finite and above zero), so one frame the camera balanced
/// differently doesn't move it. With an even number of voters the median is the mean of the middle two. Frames without
/// usable multipliers don't vote; `None` when none does.
pub fn consensus_multipliers<'a>(frames: impl IntoIterator<Item = &'a Frame>) -> Option<[f32; 3]> {
    consensus_of(frames.into_iter().filter_map(|f| f.wb_multipliers))
}

/// [`consensus_multipliers`] of the frames' multipliers alone, for a merge that keeps no frames.
pub(crate) fn consensus_of(multipliers: impl IntoIterator<Item = [f32; 3]>) -> Option<[f32; 3]> {
    let (mut r_over_g, mut b_over_g) = (Vec::new(), Vec::new());
    for [r, g, b] in multipliers.into_iter().filter(usable_multipliers) {
        r_over_g.push(f64::from(r) / f64::from(g));
        b_over_g.push(f64::from(b) / f64::from(g));
    }
    Some([median(r_over_g)? as f32, 1.0, median(b_over_g)? as f32])
}

/// The median of `v` (the mean of the middle two when the count is even); `None` when empty.
fn median(mut v: Vec<f64>) -> Option<f64> {
    v.sort_by(f64::total_cmp);
    let upper = *v.get(v.len() / 2)?;
    let lower = *v.get(v.len().checked_sub(1)? / 2)?;
    Some((lower + upper) / 2.0)
}

/// The saturation level of a frame: 1.0, or the (lower) level at which values pile up when the
/// file's white level is optimistic. Returned slightly below the level.
pub fn detect_clip(img: &Rgb32f) -> f32 {
    let maxv = img.data.par_iter().map(|p| p[0].max(p[1]).max(p[2])).reduce(|| 0.0f32, f32::max);
    if maxv.is_nan() || maxv <= 0.0 {
        return 1.0;
    }
    let level = maxv.min(1.0);
    // a pile-up: the top 0.5 % of the range is ≥ 4× denser than the 2 % just below it
    let (near, below) = img
        .data
        .par_iter()
        .map(|p| {
            let m = p[0].max(p[1]).max(p[2]);
            (usize::from(m >= level * 0.995), usize::from(m < level * 0.995 && m >= level * 0.97 && m < level * 0.99))
        })
        .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    let piled = near as f64 > img.data.len() as f64 * 1e-4 && near >= 4 && near as f64 / 0.005 > 4.0 * below as f64 / 0.02;
    if maxv >= 1.0 || piled { level * 0.995 } else { 1.0 }
}

/// A clip level for a source that never saturates (floating point): far enough above its brightest
/// value that the merge's highlight roll-off (from 0.80 × clip) leaves every pixel at full weight.
pub fn unclipped_level(img: &Rgb32f) -> f32 {
    let maxv = img.data.par_iter().map(|p| p[0].max(p[1]).max(p[2])).filter(|v| v.is_finite()).reduce(|| 0.0f32, f32::max);
    (maxv / 0.79).max(1.0)
}

/// The colour tags a raw source starts from when the caller knows better than the file (`None`: the
/// file's own tags). Called with the decoded raw, its samples still there, and the file's bytes.
pub type RawColour<'a> = dyn Fn(&mut lcc_raw::RawImage, &[u8]) -> Option<ColorData> + Sync + 'a;

/// How a caller decodes a raw: the app's loaders read each camera's file with the decoder chosen for it (`lcc_engine`'s
/// per-camera LibRaw / dnglab / lcc-raw choice, which this crate cannot call). Without one, a raw is read with
/// [`lcc_raw::decode`]. The same file must be read by the same decoder here as in the photo's plain development: another
/// decoder gives another size, active area and black level, so a body map's pixels and the repair would not be the ones
/// the photo's own picture has.
pub type RawDecode<'a> = dyn Fn(&[u8]) -> lcc_raw::Result<RawImage> + Sync + 'a;

/// What a caller does to a decoded raw's mosaic before the frame is developed from it (given the file's bytes too):
/// the app's loaders repair it with the photo's own settings and its camera body's map (`lcc_engine::files`). Without
/// one, a raw frame gets [`lcc_raw::RawImage::repair_for_merge`] with its defaults. Either way a frame's defective
/// photosites are gone before anything reads its samples: a Pixel Shift merge places each frame's samples on a 4 × 4
/// block of the merged image, and the merge of 16 frames with one hot photosite is a 4 × 4 block of identical outliers.
pub type RawPrepare<'a> = dyn Fn(&mut RawImage, &[u8]) + Sync + 'a;

/// Decode a photo (raw or standard format) into a frame no larger than `max_edge` (when given).
/// `orient` applies the EXIF orientation to the pixels.
pub fn load_frame(bytes: &[u8], max_edge: Option<usize>, orient: bool) -> Result<Frame> {
    load_frame_with(bytes, max_edge, orient, &|_, _| None)
}

/// [`load_frame`] with a raw's colour tags from `colour`: a raw without colour matrices of its own
/// (CR2, NEF, ARW…) starts from a colour the app works out (issue #965).
pub fn load_frame_with(bytes: &[u8], max_edge: Option<usize>, orient: bool, colour: &RawColour) -> Result<Frame> {
    load_frame_method(bytes, max_edge, orient, colour, lcc_raw::Method::Ahd, RawHooks::default())
}

/// [`load_frame_with`] with the caller's own decode of a raw (`decode`, see [`RawDecode`]) and repair of its mosaic
/// (`prepare`, see [`RawPrepare`]).
pub fn load_frame_prepared(
    bytes: &[u8],
    max_edge: Option<usize>,
    orient: bool,
    colour: &RawColour,
    decode: &RawDecode,
    prepare: &RawPrepare,
) -> Result<Frame> {
    load_frame_method(bytes, max_edge, orient, colour, lcc_raw::Method::Ahd, RawHooks { decode: Some(decode), prepare: Some(prepare) })
}

/// [`load_frame_with`] at full size, unturned, with a raw demosaiced by `method` (Enhance ▸ Raw Details uses
/// [`lcc_raw::Method::Detail`]). Other files load as [`load_frame_with`] loads them.
pub fn load_frame_full(bytes: &[u8], colour: &RawColour, method: lcc_raw::Method) -> Result<Frame> {
    load_frame_method(bytes, None, false, colour, method, RawHooks::default())
}

/// [`load_frame_full`] with the caller's own decode (`decode`, see [`RawDecode`]) and repair (`prepare`, see
/// [`RawPrepare`]) of a raw.
pub fn load_frame_full_prepared(
    bytes: &[u8],
    colour: &RawColour,
    method: lcc_raw::Method,
    decode: &RawDecode,
    prepare: &RawPrepare,
) -> Result<Frame> {
    load_frame_method(bytes, None, false, colour, method, RawHooks { decode: Some(decode), prepare: Some(prepare) })
}

/// The caller's own decode and repair of a raw; `None`: [`lcc_raw::decode`] and [`lcc_raw::RawImage::repair_for_merge`]
/// with its defaults.
#[derive(Clone, Copy, Default)]
struct RawHooks<'a> {
    decode: Option<&'a RawDecode<'a>>,
    prepare: Option<&'a RawPrepare<'a>>,
}

fn load_frame_method(
    bytes: &[u8],
    max_edge: Option<usize>,
    orient: bool,
    colour: &RawColour,
    method: lcc_raw::Method,
    hooks: RawHooks,
) -> Result<Frame> {
    let metadata = lcc_meta::extract(bytes);
    let exposure = exif_exposure(&metadata);
    if lcc_raw::probe(bytes).is_some() {
        let decoded = match hooks.decode {
            Some(decode) => decode(bytes),
            None => lcc_raw::decode(bytes),
        };
        let mut raw = decoded.map_err(|e| MergeError::Decode(e.to_string()))?;
        // (before anything reads the samples: the colour tags, the clip level and the development all do)
        match hooks.prepare {
            Some(prepare) => prepare(&mut raw, bytes),
            None => {
                raw.repair_for_merge(lcc_raw::defects::MergeRepair::default());
            }
        }
        return raw_frame(raw, bytes, metadata, exposure, (max_edge, method), orient, colour);
    }
    let opts = match max_edge {
        Some(m) => lcc_codecs::DecodeOptions::fit(m as u32, m as u32),
        None => lcc_codecs::DecodeOptions::default(),
    };
    let d = lcc_codecs::decode(bytes, opts).map_err(|e| MergeError::Decode(e.to_string()))?;
    let image = cleaned_to_fit(d.image, max_edge);
    // A floating-point file (EXR, Radiance, float TIFF) stores radiance past 1.0 and has no saturation level.
    let clip = if d.float { unclipped_level(&image) } else { detect_clip(&image) };
    let mut f = Frame {
        image,
        clip,
        exposure,
        raw: false,
        color: FrameColor::Linear { to_xyz_d50: d.space.to_xyz_d50 },
        orientation: Orientation::from_exif(d.orientation),
        metadata,
        baseline_exposure: 0.0,
        lens: Vec::new(),
        unread_opcodes: 0,
        wb_multipliers: None,
        display_referred: !d.float,
        bayer: false,
    };
    if orient {
        f.orient();
    }
    Ok(f)
}

/// A raw's pixels at full size (AHD), or for a size limit of 1200 px or less a quick version: whole `k × k` blocks
/// of the mosaic binned ([`lcc_raw::RawImage::develop_binned`]) to no less than the limit, else a bilinear
/// demosaic. A preview of a 48 MP raw demosaiced at full size first took 1.7 GB and 2 s, and a panorama preview
/// read a dozen at once. The block is at most [`lcc_raw::MAX_BIN_FACTOR`] across, so for a limit of under about a
/// sixty-fourth of the picture the result is still larger than the limit (a 24 MP raw at a limit of 50 px comes back
/// 93 × 62): the picture is only as small as the binning goes, and the caller fits it to the limit (`raw_frame` does).
fn develop(raw: &RawImage, max_edge: Option<usize>, method: lcc_raw::Method) -> Result<Rgb32f> {
    let err = |e: lcc_raw::RawError| MergeError::Decode(e.to_string());
    let Some(m) = max_edge.filter(|m| (1..=1200).contains(m)) else { return raw.develop(method).map_err(err) };
    let crop = raw.develop_crop(raw.active_area.width, raw.active_area.height);
    // (a block larger than the binning takes is not asked for: the search starts at the largest it can do)
    let largest = (crop.width.max(crop.height) / m).min(lcc_raw::MAX_BIN_FACTOR);
    for k in (2..=largest).rev() {
        if raw.can_bin(k)
            && let Some(img) = raw.develop_binned(k, lcc_raw::SENSOR_CLIP_LEVEL).map_err(err)?
        {
            return Ok(img);
        }
    }
    raw.develop(lcc_raw::Method::Bilinear).map_err(err)
}

/// A decoded raw (from `bytes`, which `colour` may read) as a frame: developed to camera RGB, with its colour tags,
/// its as-shot white-balance multipliers and its orientation.
fn raw_frame(
    mut raw: RawImage,
    bytes: &[u8],
    metadata: Metadata,
    exposure: Option<f64>,
    (max_edge, method): (Option<usize>, lcc_raw::Method),
    orient: bool,
    colour: &RawColour,
) -> Result<Frame> {
    // Lens corrections stay with the develop settings ("profile corrections"): frames of a bracket or stack are merged
    // uncorrected, and the output DNG carries the reference frame's corrections, re-expressed for the default crop
    // `develop` keeps. A panorama applies each frame's own before stitching ([`Frame::apply_lens`]).
    // The DNG 1.6 skip rule is applied here: the `WarpRectilinear` / `WarpFisheye` that follows an optional `WarpRectilinear2`
    // is dropped, so the `WarpRectilinear2` left has no fallback and is made required (flag bit 0 cleared, a reader that
    // cannot apply it must say so rather than leave the picture uncorrected). Every other part of an opcode's header (its
    // version word, the other flag bits) is the file's and stays, as it does through `cropped`.
    // A correction `cropped` cannot express (a crop of under about an eighth of the image, far from the optical centre:
    // never a default crop) is left out, as `Frame::orient` leaves them all out; there is no report channel in the merge for it.
    let (aw, ah) = (raw.active_area.width, raw.active_area.height);
    let crop = raw.develop_crop(aw, ah);
    let lens = lcc_raw::opcodes::applied_ops(&raw.opcodes.list3)
        .filter(|op| op.is_lens_correction())
        .filter_map(|op| op.cropped(aw, ah, crop))
        .map(|op| match op {
            Opcode::WarpRectilinear2 { .. } => {
                let header = op.header().without_flags(OpcodeHeader::FLAG_OPTIONAL);
                op.with_header(header)
            }
            op => op,
        })
        .collect();
    raw.opcodes.list3.retain(|op| !op.is_lens_correction());
    if let Some(color) = colour(&mut raw, bytes) {
        raw.color = color;
    }
    let mut image = develop(&raw, max_edge, method)?;
    sanitize(&mut image);
    let clip = detect_clip(&image);
    if let Some(m) = max_edge
        && image.width.max(image.height) > m
    {
        image = fit(&image, m, m, Filter::Box);
    }
    let mut f = Frame {
        image,
        clip,
        exposure,
        raw: true,
        color: FrameColor::Camera(Box::new(raw.color.clone())),
        orientation: raw.orientation,
        metadata: if raw.metadata == Metadata::default() { metadata } else { raw.metadata.clone() },
        baseline_exposure: raw.color.baseline_exposure,
        lens,
        unread_opcodes: raw.opcodes.unread,
        wb_multipliers: raw.wb_multipliers,
        display_referred: false,
        bayer: raw.cfa.as_ref().is_some_and(|c| c.is_bayer()),
    };
    if f.exposure.is_none() {
        f.exposure = exif_exposure(&f.metadata);
    }
    if orient {
        f.orient();
    }
    Ok(f)
}

/// A decoded frame's samples made finite ([`sanitize`]) and then, when it is larger than `max_edge`, box-resized to it: in
/// that order, as [`raw_frame`] has it (a float file the decoder does not resize, an EXR, would otherwise average a single
/// infinite sample into every output pixel the kernel reaches, and +infinity would then be 65504 over the whole of them).
fn cleaned_to_fit(mut image: Rgb32f, max_edge: Option<usize>) -> Rgb32f {
    sanitize(&mut image);
    match max_edge {
        Some(m) if image.width.max(image.height) > m => fit(&image, m, m, Filter::Box),
        _ => image,
    }
}

/// Negative values to 0, and NaN / infinite ones (a damaged float file) to what every other float reader makes of them
/// ([`lcc_codecs::finite_sample`]: NaN and -inf are 0, +inf is the brightest an EXR can say, 65504): one would spread
/// over every filter that reads it, and +inf is a highlight, not a black hole.
fn sanitize(img: &mut Rgb32f) {
    img.data.par_iter_mut().for_each(|p| *p = p.map(sanitized_sample));
}

/// One sample of a frame as the merge reads it: [`lcc_codecs::finite_sample`], then negatives to 0.
fn sanitized_sample(v: f32) -> f32 {
    lcc_codecs::finite_sample(v).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Not-a-number and infinite samples, and negative ones, as the merge reads them: NaN, -inf and negatives are 0, +inf is
    /// the brightest value the other float readers give it (65504, not black), a finite sample is kept, and a frame's
    /// pixels all go through it.
    #[test]
    fn samples_are_read_as_the_other_float_readers_read_them() {
        for (v, want) in [
            (f32::INFINITY, 65504.0),
            (f32::NEG_INFINITY, 0.0),
            (f32::NAN, 0.0),
            (-0.5, 0.0),
            (-0.0, 0.0),
            (0.0, 0.0),
            (0.25, 0.25),
            (65504.0, 65504.0),
            (1e30, 1e30),
        ] {
            assert_eq!(sanitized_sample(v), want, "{v}");
        }
        let mut img = Rgb32f::from_fn(2, 1, |x, _| if x == 0 { [f32::INFINITY, f32::NAN, -1.0] } else { [0.5, f32::NEG_INFINITY, 2.0] });
        sanitize(&mut img);
        assert_eq!(img.data, [[65504.0, 0.0, 0.0], [0.5, 0.0, 2.0]]);
    }

    /// A frame is cleaned before it is resized: one +infinity sample in a float file the decoder does not resize (an EXR)
    /// is the brightest value an EXR can say in its own pixel and is averaged with its neighbours like any other value,
    /// where resized first it was infinite in every output pixel the kernel reached, and then 65504 in all of them.
    #[test]
    fn an_infinite_sample_is_cleaned_before_the_frame_is_resized() {
        let mut img = Rgb32f::from_fn(8, 8, |_, _| [0.5; 3]);
        img.data[3 * 8 + 3] = [f32::INFINITY, f32::NAN, f32::NEG_INFINITY];
        let out = cleaned_to_fit(img.clone(), Some(4));
        assert_eq!((out.width, out.height), (4, 4), "it was resized");
        assert!(out.data.iter().all(|p| p.iter().all(|c| c.is_finite() && *c >= 0.0)), "{:?}", out.data);
        let brightest = out.data.iter().map(|p| p[0]).fold(0.0f32, f32::max);
        assert!(brightest < 65504.0 / 2.0, "the sample is one of the four the kernel averages, not all of them: {brightest}");
        assert!(brightest > 1000.0, "and it is still a highlight: {brightest}");
        // not larger than max_edge, or no max_edge: only cleaned
        for max in [None, Some(8), Some(100)] {
            let same = cleaned_to_fit(img.clone(), max);
            assert_eq!((same.width, same.height), (8, 8));
            assert_eq!(same.data[3 * 8 + 3], [65504.0, 0.0, 0.0]);
        }
    }

    #[test]
    fn exposure_from_exif() {
        let m = Metadata { exposure_time: Some(1.0 / 125.0), f_number: Some(8.0), iso: Some(100), ..Default::default() };
        let e = exif_exposure(&m).unwrap();
        let m2 = Metadata { exposure_time: Some(4.0 / 125.0), ..m.clone() };
        assert!((exif_exposure(&m2).unwrap() - e - 2.0).abs() < 1e-9);
        assert!(exif_exposure(&Metadata::default()).is_none());
    }

    /// A float source well past 1.0 isn't clipped: its brightest pixels keep full merge weight.
    #[test]
    fn float_sources_are_not_clipped_at_one() {
        let img = Rgb32f::from_fn(32, 32, |x, _| [x as f32 * 0.25; 3]);
        let c = unclipped_level(&img);
        assert!(0.80 * c > 31.0 * 0.25, "{c}");
        let flat: Vec<f32> = img.data.iter().flatten().copied().collect();
        let enc = lcc_codecs::encode::EncodeImage::new(32, 32, 3, lcc_codecs::encode::Samples::F32(&flat));
        let bytes = lcc_codecs::encode::encode_tiff(&enc, lcc_codecs::encode::TiffCompression::None, &Default::default()).unwrap();
        let f = load_frame(&bytes, None, false).unwrap();
        let brightest = f.image.data.iter().map(|p| p[0].max(p[1]).max(p[2])).fold(0.0f32, f32::max);
        assert!(brightest > 7.0, "{brightest}");
        assert!(0.80 * f.clip > brightest, "clip {} vs brightest {brightest}", f.clip);
    }

    #[test]
    fn clip_detection() {
        let mut img = Rgb32f::from_fn(100, 100, |x, _| [x as f32 / 100.0; 3]);
        assert_eq!(detect_clip(&img), 1.0);
        for p in img.data.iter_mut().take(500) {
            *p = [0.9, 0.9, 0.9];
        }
        for p in img.data.iter_mut() {
            *p = p.map(|v| v.min(0.9));
        }
        assert!((detect_clip(&img) - 0.9 * 0.995).abs() < 1e-6);
    }

    /// A 16×12 CR2-style mosaic (no colour tags, as the vendor decoders leave them) with as-shot multipliers.
    fn mosaic(wb_multipliers: Option<[f32; 3]>) -> RawImage {
        use lcc_raw::{BlackLevel, Cfa, OpcodeLists, RawData, RawFormat, Rect};
        let (w, h) = (16usize, 12usize);
        RawImage {
            format: RawFormat::Cr2,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16((0..w * h).map(|i| (100 + (i * 37) % 900) as u16).collect()),
            cfa: Cfa::bayer("RGGB"),
            bits: 12,
            black: BlackLevel::uniform(64.0),
            white: vec![1023.0],
            active_area: Rect::new(0, 0, w, h),
            crop: Rect::new(0, 0, w, h),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers,
            linearized: false,
            opcodes: OpcodeLists::default(),
            lens_metadata: Default::default(),
            pixel_aspect: 1.0,
            metadata: Metadata::default(),
        }
    }

    fn frame_of(raw: RawImage, colour: &RawColour) -> Frame {
        raw_frame(raw, &[], Metadata::default(), None, (None, lcc_raw::Method::Ahd), true, colour).unwrap()
    }

    /// Issue #1144: the as-shot multipliers of a CR2, NEF… (its only white balance) were dropped on loading, so
    /// nothing downstream could tell a merged DNG what the camera had balanced to.
    #[test]
    fn a_raw_frame_carries_the_as_shot_multipliers() {
        let wb = [2.05, 1.0, 1.62];
        let f = frame_of(mosaic(Some(wb)), &|_, _| None);
        assert!(f.raw);
        assert_eq!(f.wb_multipliers, Some(wb));
        // colour tags the caller works out leave them alone
        let own = ColorData { as_shot_neutral: Some([0.5, 1.0, 0.6]), ..Default::default() };
        let f = frame_of(mosaic(Some(wb)), &|_, _| Some(own.clone()));
        assert_eq!(f.wb_multipliers, Some(wb));
        assert_eq!(f.color, FrameColor::Camera(Box::new(own)));
        assert_eq!(frame_of(mosaic(None), &|_, _| None).wb_multipliers, None);
        assert_eq!(Frame::from_linear_rec2020(Rgb32f::new(2, 2), None).wb_multipliers, None);
    }

    /// The lens corrections a frame hands to the merged DNG keep the header words of the file's opcodes (version word, every
    /// flag bit) through the re-expression for the default crop, with one change: the `WarpRectilinear2` that is left once
    /// the skip rule has dropped the `WarpRectilinear` behind it is made required (flag bit 0 cleared, the others stay).
    #[test]
    fn a_frames_lens_corrections_keep_their_headers_but_the_optional_bit_of_a_warp_rectilinear2() {
        use lcc_raw::opcodes::WR2_LEN;
        let header = |id, version, flags| OpcodeHeader::read(id, version, flags);
        let mut set = [0.0; WR2_LEN];
        set[0] = 1.0;
        set[18] = 1.0;
        let vignette = Opcode::FixVignetteRadial { k: [0.1, 0.0, 0.0, 0.0, 0.0], center: [0.5, 0.5], header: header(3, 0x0108_0000, 0x8000_0003) };
        let wr2 = Opcode::WarpRectilinear2 { planes: vec![set], center: [0.5, 0.5], reciprocal: false, header: header(14, 0x0107_0000, 0x8000_0003) };
        let fallback = Opcode::WarpRectilinear { planes: vec![[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() };
        let mut raw = mosaic(None);
        raw.opcodes.list3 = vec![vignette.clone(), wr2.clone(), fallback];
        let f = frame_of(raw, &|_, _| None);
        let [v, w] = f.lens.as_slice() else { panic!("the vignette and the warp the skip rule leaves: {:?}", f.lens) };
        assert_eq!(v, &vignette, "the vignette is the file's, header and all");
        assert!(matches!(w, Opcode::WarpRectilinear2 { .. }), "{w:?}");
        assert_eq!((w.version_word(), w.header().flags(), w.is_optional()), (0x0107_0000, 0x8000_0002, false));
    }

    /// A raw frame knows how many opcodes its file declared that the reader did not read, and keeps that through the turn to
    /// the display orientation (which drops the lens corrections but not the fact that the file's opcodes were not all
    /// carried); a whole list gives 0 and passes the check a job makes before it merges.
    #[test]
    fn a_raw_frame_carries_the_count_of_its_unread_opcodes() {
        let mut raw = mosaic(None);
        assert_eq!(frame_of(raw.clone(), &|_, _| None).require_opcodes_read(), Ok(()));
        raw.opcodes.unread = 4;
        raw.orientation = Orientation::Rotate90;
        let mut f = frame_of(raw, &|_, _| None);
        assert_eq!(f.unread_opcodes, 4, "the frame (already turned by `frame_of`'s orient) keeps the count");
        assert_eq!(f.require_opcodes_read(), Err(crate::MergeError::OpcodesUnread(4)));
        f.orient();
        assert_eq!(f.unread_opcodes, 4);
        assert_eq!(Frame::from_linear_rec2020(Rgb32f::new(2, 2), None).unread_opcodes, 0, "a file that is not a raw has no opcodes");
    }

    /// A smooth 64 × 48 RGGB mosaic with a little noise, as a DNG; `hot` photosites raised by `add` of the range.
    fn dng_mosaic(hot: &[(usize, usize)], add: u16) -> Vec<u8> {
        use lcc_raw::{BlackLevel, Cfa, OpcodeLists, RawData, RawFormat, Rect};
        let (w, h) = (64usize, 48usize);
        let mut n = 12345u64;
        let mut data: Vec<u16> = (0..w * h)
            .map(|i| {
                n = n.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (3000 + 5 * (i % w) + 3 * (i / w) + ((n >> 40) % 21) as usize) as u16
            })
            .collect();
        for &(x, y) in hot {
            data[y * w + x] += add;
        }
        let raw = RawImage {
            format: RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: RawData::U16(data),
            cfa: Cfa::bayer("RGGB"),
            bits: 14,
            black: BlackLevel::uniform(256.0),
            white: vec![16000.0],
            active_area: Rect::new(0, 0, w, h),
            crop: Rect::new(0, 0, w, h),
            orientation: Orientation::Normal,
            color: ColorData {
                illuminant: [17, 21],
                color_matrix: [
                    Some(Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])),
                    Some(Mat3([[0.7, 0.3, -0.1], [-0.35, 1.3, 0.1], [0.05, -0.2, 1.0]])),
                ],
                as_shot_neutral: Some([0.5, 1.0, 0.7]),
                ..Default::default()
            },
            wb_multipliers: None,
            linearized: false,
            opcodes: OpcodeLists::default(),
            lens_metadata: Default::default(),
            pixel_aspect: 1.0,
            metadata: Metadata::default(),
        };
        lcc_raw::write_dng(&raw, &Default::default()).unwrap()
    }

    /// Largest difference between two frames' samples.
    fn worst(a: &Frame, b: &Frame) -> f32 {
        a.image.data.iter().zip(&b.image.data).flat_map(|(p, q)| (0..3).map(move |c| (p[c] - q[c]).abs())).fold(0.0, f32::max)
    }

    /// Any raw a merge loads is repaired before anything reads its samples: a hot photosite (the same one in every frame
    /// of a series, a sensor's defect) comes out as its neighbours, in the frame at full size and in the quick binned
    /// development of a preview, and a caller that repairs the frame itself (`prepare`) is not repaired a second time
    /// by the default.
    #[test]
    fn a_raw_frame_is_repaired_before_it_is_developed() {
        let clean = dng_mosaic(&[], 0);
        let planted = dng_mosaic(&[(30, 20), (11, 9)], 11_000);
        let none: &RawColour = &|_, _| None;
        let noop: &RawPrepare = &|_, _| {};
        let (full, small) = (None, Some(32));
        for (what, edge) in [("full size", full), ("binned preview", small)] {
            let method = lcc_raw::Method::Bilinear;
            let load = |bytes: &[u8]| load_frame_method(bytes, edge, false, none, method, RawHooks::default()).unwrap();
            let (reference, repaired) = (load(&clean), load(&planted));
            let off = load_frame_method(&planted, edge, false, none, method, RawHooks { decode: None, prepare: Some(noop) }).unwrap();
            let (cost, spike) = (worst(&reference, &repaired), worst(&reference, &off));
            assert!(spike > 0.1, "{what}: without repair the hot photosites show: {spike}");
            assert!(cost < 0.03, "{what}: repaired, the frame is the clean one within {cost}");
            assert!(cost * 5.0 < spike, "{what}: {cost} against {spike}");
        }
    }

    /// A raw is read by the caller's decoder when it gives one (the app's per-camera choice), never by `lcc_raw::decode`
    /// behind its back: the decoder that is handed the file's bytes is the one whose mosaic the frame is made from, in
    /// every loader. A decoder that refuses the file fails the frame with its reason. Dropping the hook from the loader
    /// makes the frame the file's own decode (not the stand-in's), and the refusal vanish.
    #[test]
    fn a_raw_frame_is_read_by_the_callers_decoder() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let bytes = dng_mosaic(&[], 0);
        let none: &RawColour = &|_, _| None;
        let noop: &RawPrepare = &|_, _| {};
        // a stand-in decoder: the file's mosaic at half the exposure (a decode no other path produces)
        let calls = AtomicUsize::new(0);
        let halved: &RawDecode = &|b| {
            calls.fetch_add(1, Ordering::Relaxed);
            let mut raw = lcc_raw::decode(b)?;
            if let lcc_raw::RawData::U16(d) = &mut raw.data {
                d.iter_mut().for_each(|v| *v /= 2);
            }
            Ok(raw)
        };
        let method = lcc_raw::Method::Bilinear;
        let plain = load_frame_method(&bytes, Some(32), false, none, method, RawHooks { decode: None, prepare: Some(noop) }).unwrap();
        let hooked = load_frame_prepared(&bytes, Some(32), false, none, halved, noop).unwrap();
        let full = load_frame_full_prepared(&bytes, none, method, halved, noop).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 2, "the preview loader and the full-size loader both asked the caller's decoder");
        assert!(worst(&plain, &hooked) > 0.05, "the frame came from the caller's mosaic, not lcc-raw's: {}", worst(&plain, &hooked));
        assert!(full.image.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
        // a decoder that refuses the file: the frame fails, with the decoder's reason
        let refuses: &RawDecode = &|_| Err(lcc_raw::RawError::Unsupported("this camera's chosen decoder cannot read it".into()));
        let err = load_frame_prepared(&bytes, Some(32), false, none, refuses, noop).expect_err("refused");
        assert!(err.to_string().contains("chosen decoder cannot read it"), "{err}");
        let err = load_frame_full_prepared(&bytes, none, method, refuses, noop).expect_err("refused");
        assert!(err.to_string().contains("chosen decoder cannot read it"), "{err}");
    }

    /// The clip level a frame's binned development uses is the sensor's ([`lcc_raw::SENSOR_CLIP_LEVEL`]): a sample a hair
    /// above it makes its block's green the block's brightest sample (clipped), one a hair below it is averaged.
    #[test]
    fn a_frames_binned_development_clips_at_the_sensors_level() {
        use lcc_raw::SENSOR_CLIP_LEVEL;
        let (black, white) = (256.0f32, 16000.0f32);
        let at = |v: f32| (black + v * (white - black)).round() as u16;
        let with_sample = |v: f32| {
            let mut raw = mosaic(None);
            raw.black = lcc_raw::BlackLevel::uniform(black);
            raw.white = vec![white];
            raw.data = lcc_raw::RawData::U16(vec![at(0.5); raw.width * raw.height]);
            if let lcc_raw::RawData::U16(d) = &mut raw.data {
                d[2 * raw.width + 3] = at(v); // a green site of the block (2, 0)
            }
            raw
        };
        let block_green = |v: f32| develop(&with_sample(v), Some(4), lcc_raw::Method::Bilinear).unwrap().get(0, 0)[1];
        let above = block_green(SENSOR_CLIP_LEVEL + 0.004);
        let below = block_green(SENSOR_CLIP_LEVEL - 0.004);
        assert!(above > SENSOR_CLIP_LEVEL, "a clipped sample keeps the block's green at the clip level: {above}");
        assert!(below < 0.8, "an unclipped one is averaged with the rest: {below}");
    }

    /// F26: the binned development takes blocks of at most `MAX_BIN_FACTOR` across, so for a very small limit it comes back
    /// larger than the limit, and the frame is fitted to it afterwards: never bigger than `max_edge`, never empty. Around
    /// the cap (on a 640-wide picture): a limit of 11 wants blocks of 58, one of 10 blocks of 64, one of 9 blocks of 71, which
    /// the cap brings to 64 (a picture of 10, one more than the limit); a limit of 12 wants 53, which a Bayer mosaic cannot
    /// bin (odd), so the search lands on 52.
    #[test]
    fn a_very_small_limit_gives_the_largest_binning_and_the_frame_is_fitted_to_the_limit() {
        use lcc_raw::{MAX_BIN_FACTOR, RawData};
        assert_eq!(MAX_BIN_FACTOR, 64);
        let method = lcc_raw::Method::Bilinear;
        let mut raw = mosaic(None);
        let (w, h) = (640usize, 480usize);
        raw.width = w;
        raw.height = h;
        raw.active_area = lcc_raw::Rect::new(0, 0, w, h);
        raw.crop = lcc_raw::Rect::new(0, 0, w, h);
        raw.data = RawData::U16((0..w * h).map(|i| (100 + (i * 37) % 900) as u16).collect());
        // limit -> the binned size `develop` returns (width, height): 640 / limit blocks, at most 64, an even one
        for (m, k) in [(1usize, 64usize), (5, 64), (9, 64), (10, 64), (11, 58), (12, 52), (20, 32)] {
            let d = develop(&raw, Some(m), method).unwrap();
            assert_eq!((d.width, d.height), (w / k, h / k), "limit {m}: blocks of {k}");
            // (as large as the limit when a block of that size exists, else as small as the binning goes)
            assert!(d.width >= m.min(w / MAX_BIN_FACTOR), "limit {m}: {}", d.width);
        }
        // a limit just below the cap's reach is larger than the limit before the fit, and the frame is at the limit
        let none: &RawColour = &|_, _| None;
        for m in [1usize, 2, 5, 9, 10, 11, 40] {
            let f = raw_frame(raw.clone(), &[], Metadata::default(), None, (Some(m), method), false, none).unwrap();
            assert!(
                f.image.width.max(f.image.height) <= m && f.image.width >= 1 && f.image.height >= 1,
                "limit {m}: {} x {}",
                f.image.width,
                f.image.height
            );
        }
    }

    fn voter(wb_multipliers: Option<[f32; 3]>) -> Frame {
        Frame { wb_multipliers, ..Frame::from_linear_rec2020(Rgb32f::new(2, 2), None) }
    }

    fn consensus(wb: &[Option<[f32; 3]>]) -> Option<[f32; 3]> {
        let frames: Vec<Frame> = wb.iter().map(|m| voter(*m)).collect();
        consensus_multipliers(&frames)
    }

    fn close(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6)
    }

    #[test]
    fn the_consensus_is_the_median_of_the_voters() {
        assert_eq!(consensus(&[Some([2.0, 1.0, 1.6])]), Some([2.0, 1.0, 1.6]));
        // an odd count takes the middle one of each ratio, whichever frame it came from, whatever the order
        let odd = [Some([2.4, 1.0, 1.4]), Some([1.8, 1.0, 1.9]), Some([2.0, 1.0, 1.6])];
        assert_eq!(consensus(&odd), Some([2.0, 1.0, 1.6]));
        // an outlier doesn't pull it
        let outlier = [Some([2.0, 1.0, 1.6]), Some([2.1, 1.0, 1.5]), Some([1.9, 1.0, 1.7]), Some([5.0, 1.0, 0.7]), Some([2.0, 1.0, 1.6])];
        assert_eq!(consensus(&outlier), Some([2.0, 1.0, 1.6]));
        let even = [Some([1.8, 1.0, 1.9]), Some([2.0, 1.0, 1.6]), Some([2.2, 1.0, 1.5]), Some([2.4, 1.0, 1.4])];
        assert!(close(consensus(&even).unwrap(), [2.1, 1.0, 1.55]), "{:?}", consensus(&even));
        let two = [Some([2.0, 1.0, 1.0]), Some([3.0, 1.0, 2.0])];
        assert!(close(consensus(&two).unwrap(), [2.5, 1.0, 1.5]), "{:?}", consensus(&two));
        // green is the unit even when a file's multipliers aren't normalised to it
        assert!(close(consensus(&[Some([4.0, 2.0, 3.0])]).unwrap(), [2.0, 1.0, 1.5]));
    }

    #[test]
    fn frames_without_usable_multipliers_do_not_vote() {
        assert_eq!(consensus(&[]), None);
        assert_eq!(consensus(&[None, None]), None);
        let bad = |m: [f32; 3]| consensus(&[Some(m)]);
        assert_eq!(bad([0.0, 1.0, 1.5]), None);
        assert_eq!(bad([2.0, 0.0, 1.5]), None);
        assert_eq!(bad([2.0, 1.0, -1.5]), None);
        assert_eq!(bad([f32::NAN, 1.0, 1.5]), None);
        assert_eq!(bad([2.0, f32::INFINITY, 1.5]), None);
        assert_eq!(bad([2.0, 1.0, f32::NEG_INFINITY]), None);
        let mixed = [None, Some([2.0, 1.0, 1.6]), Some([f32::NAN, 1.0, 1.0]), Some([2.2, 1.0, 1.4]), Some([0.0, 0.0, 0.0])];
        assert!(close(consensus(&mixed).unwrap(), [2.1, 1.0, 1.5]), "{:?}", consensus(&mixed));
        assert_eq!(consensus(&[None, Some([2.0, 1.0, 1.6]), None]), Some([2.0, 1.0, 1.6]));
    }

    #[test]
    fn multipliers_become_the_reciprocal_as_shot_neutral() {
        use lcc_color::{D50, Xy};
        let tagged = ColorData { as_shot_neutral: Some([0.9, 1.0, 0.9]), as_shot_white_xy: Some(Xy::new(0.34, 0.35)), ..Default::default() };
        let mut color = FrameColor::Camera(Box::new(tagged.clone()));
        color.set_as_shot_multipliers([2.0, 1.0, 1.6]);
        let FrameColor::Camera(c) = &color else { panic!("still camera colour") };
        assert_eq!(c.as_shot_neutral, Some([0.5, 1.0, 1.0 / f64::from(1.6f32)]));
        assert_eq!(c.as_shot_white_xy, None, "a stale AsShotWhiteXY would be read before the neutral");
        assert_eq!(**c, ColorData { as_shot_neutral: c.as_shot_neutral, as_shot_white_xy: None, ..tagged.clone() }, "nothing else changes");
        for bad in [[0.0, 1.0, 1.0], [2.0, f32::NAN, 1.6], [2.0, 1.0, f32::INFINITY], [-2.0, 1.0, 1.6]] {
            let mut color = FrameColor::Camera(Box::new(ColorData { as_shot_white_xy: Some(D50), ..Default::default() }));
            let before = color.clone();
            color.set_as_shot_multipliers(bad);
            assert_eq!(color, before, "{bad:?}");
        }
        let mut linear = Frame::from_linear_rec2020(Rgb32f::new(2, 2), None).color;
        let before = linear.clone();
        linear.set_as_shot_multipliers([2.0, 1.0, 1.6]);
        assert_eq!(linear, before);
    }
}
