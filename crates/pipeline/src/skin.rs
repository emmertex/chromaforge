//! Smooth Skin (beyond Lightroom): frequency separation of the scene-linear image inside the skin
//! the models found ([`SkinAnalysis`]), after white balance, spot removal and noise reduction and
//! before tone and colour, so exposure, contrast and colour grading ride on top of it.
//!
//! The image is split, in log luminance and two log colour ratios (`R/G`, `B/G`), into four
//! bands measured in each face's eye distance `d` (so a preview and an export look alike):
//!
//! - **fine** (below [`FINE`]·d, as far as a pixel grid holds it): pores and fine texture — kept as they
//!   are (Texture moves them only on request, and never by default: no plastic skin);
//! - **middle** ([`FINE`]..[`MIDDLE`]·d): uneven texture, small bumps, fine lines — softened by
//!   Amount, the classic "invisible" retouch band. Small swings go, strong edges (the nose, a
//!   jawline, a laugh line) stay: the softening fades out with the band's own contrast;
//! - **low** ([`MIDDLE`]..[`LOW`]·d): blotches of tone and colour — evened out by Even Tone, and
//!   patches redder than the skin around them by Redness; strong low-band contrast (shadows,
//!   shine) is kept the same way;
//! - **base** (above [`LOW`]·d): the face's shape and light — untouched.
//!
//! Each band is a normalized convolution over the skin alone (`blur(x·m) / blur(m)`), so hair,
//! eyes, lips and the background never bleed into the skin's bands, and the result is blended in
//! by the skin's coverage: nothing outside the skin changes. Faces of very different sizes (a
//! group with someone in front) are worked in buckets of similar size, each pixel by the face it
//! belongs to. The wide bands are computed on reduced copies, which keeps a 2.5 MP preview in a
//! few tens of milliseconds.

use lcc_develop::{DevelopSettings, SkinAnalysis};
use lcc_geom::Point;
use lcc_raster::{Image, Plane, Rgb32f, blur::gaussian, par_rows};

use crate::geometry::{Frame, MappedRect};
use crate::masks::SegGrid;

/// Top of the fine band (pores), in eye distances.
pub const FINE: f64 = 0.010;
/// The standard deviation (px) of the narrowest blur [`gaussian`] makes: one 3-px box per axis, √(2/3).
pub const NARROWEST_BLUR: f64 = 0.816_496_580_927_726;
/// Top of the middle band (uneven texture), in eye distances.
pub const MIDDLE: f64 = 0.05;
/// Top of the low band (blotches); above it is the face's shape, never touched.
pub const LOW: f64 = 0.22;
/// Eye distance assumed where no face was found (body skin of someone facing away), as a
/// fraction of the long edge.
pub const NO_FACE_EYES: f64 = 0.04;
/// Shine: how much brighter than the skin around it (log2) a spot may stand before it is toned down.
const SHINE_MARGIN: f32 = 0.06;
/// Shine at 100: the share of a hot spot's excess brightness taken away.
const SHINE_STRENGTH: f32 = 0.8;
/// Faces whose eye distances are within this ratio share their bands.
pub(crate) const BUCKET_RATIO: f64 = 1.5;
/// Pixels with less skin coverage than this are left alone.
const MIN_COVERAGE: f32 = 1.0 / 256.0;
/// Skin (and part) cells whose logit is above this bound the work (sigmoid ≈ 0.02): Smooth Skin and the retouch of people's parts.
pub(crate) const MIN_LOGIT: f32 = -4.0;
/// Shine: the excess brightness (log2) at which the colour pull is fully on is `1 / SHINE_RAMP`.
pub const SHINE_RAMP: f32 = 3.0;
/// Shine: the share of a hot spot's colour (its distance from the skin around it) the pull takes back, at Reduce Shine 100.
pub const SHINE_COLOUR: f32 = 0.6;
/// Amount's colour term: the share of the middle band's colour swing Amount takes out.
pub const AMOUNT_COLOUR: f32 = 0.5;
/// A band image whose skin weight is at or under this has no value of its own: the band below it stands in ([`norm`]).
pub const MIN_BAND_WEIGHT: f32 = 1e-3;
/// Rec. 2020 luminance weights (the pipeline's working space).
const KR: f32 = 0.2627;
const KG: f32 = 0.6780;
const KB: f32 = 0.0593;
/// Offset of the logs (deep shadows stay finite).
const EPS: f32 = 1.0 / 16384.0;

/// The sliders, as factors.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Params {
    /// Middle-band softening, 0..1.
    pub amount: f32,
    /// Fine-band change, −1..1 (0 keeps it).
    pub texture: f32,
    /// Low-band evening, 0..1.
    pub even: f32,
    /// Redness reduction, 0..1.
    pub red: f32,
    /// Shine reduction, 0..1.
    pub shine: f32,
}

impl Params {
    pub fn of(s: &lcc_develop::SkinSmoothing) -> Params {
        let f = |v: f64, lo: f64| if v.is_finite() { (v / 100.0).clamp(lo, 1.0) as f32 } else { 0.0 };
        Params { amount: f(s.amount, 0.0), texture: f(s.texture, -1.0), even: f(s.even_tone, 0.0), red: f(s.redness, 0.0), shine: f(s.shine, 0.0) }
    }

    fn is_identity(&self) -> bool {
        self.amount == 0.0 && self.texture == 0.0 && self.even == 0.0 && self.red == 0.0 && self.shine == 0.0
    }
}

/// The analysis Smooth Skin renders `s` with, or `None` when it changes nothing (off, its section
/// switched off, or no skin found yet for its area, person and orientation).
pub fn analysis(s: &DevelopSettings) -> Option<&SkinAnalysis> {
    if !s.skin.active() || !s.retouch_section_on("skin") || Params::of(&s.skin).is_identity() {
        return None;
    }
    s.skin_analysis.as_ref().filter(|a| a.is_for(&s.skin, s.orientation))
}

/// What Smooth Skin's result depends on (`None` when it does nothing): a stage-cache key.
pub fn key(s: &DevelopSettings) -> Option<u64> {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    let a = analysis(s)?;
    let k = &s.skin;
    let faces: Vec<[u64; 3]> = a.faces.iter().map(|f| [f.x.to_bits(), f.y.to_bits(), f.eyes.to_bits()]).collect();
    Some(BuildHasherDefault::<DefaultHasher>::default().hash_one((
        [k.amount, k.texture, k.even_tone, k.redness, k.shine].map(f64::to_bits),
        a.seg.side,
        &a.seg.data,
        a.seg.rect.map(|r| r.map(f64::to_bits)),
        faces,
    )))
}

/// Eye distances of the analysis' faces in output pixels (`ppl`: output pixels per unit of the
/// long edge), at least one.
fn eye_px(a: &SkinAnalysis, ppl: f64) -> Vec<f64> {
    a.faces.iter().map(|f| f.eyes).filter(|e| e.is_finite() && *e > 0.0).map(|e| (e.min(1.0) * ppl).max(1.0)).collect()
}

/// How far (output pixels) Smooth Skin reads around a pixel it changes: a windowed render must
/// hold this much more around itself to match the whole render.
pub fn reach(s: &DevelopSettings, ppl: f64) -> f64 {
    let Some(a) = analysis(s) else { return 0.0 };
    let d = eye_px(a, ppl).into_iter().fold(NO_FACE_EYES * ppl, f64::max);
    (3.0 * LOW * d).ceil().min(1e6)
}

/// `log2(x)` for a positive, finite `x`, to an absolute error under 2e-6 (a few times faster than `f32::log2`):
/// the exponent, and the mantissa's logarithm by the series of atanh.
#[inline]
pub(crate) fn fast_log2(x: f32) -> f32 {
    let bits = x.to_bits();
    let mut e = ((bits >> 23) & 0xff) as i32 - 127;
    let mut m = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    if m > std::f32::consts::SQRT_2 {
        m *= 0.5;
        e += 1;
    }
    let s = (m - 1.0) / (m + 1.0);
    let s2 = s * s;
    // 2 / ln 2 · (s + s³/3 + s⁵/5 + s⁷/7)
    e as f32 + 2.885_39 * s * (1.0 + s2 * (1.0 / 3.0 + s2 * (0.2 + s2 * (1.0 / 7.0))))
}

/// `2^x` to about 3e-6 (relative), exactly 1 at 0; 0 below −126, capped at 2^126.
#[inline]
pub(crate) fn fast_exp2(x: f32) -> f32 {
    if x.is_nan() {
        return 1.0;
    }
    if x < -126.0 {
        return 0.0;
    }
    let x = x.min(126.0);
    let i = x.round();
    let f = (x - i) * std::f32::consts::LN_2;
    let p = 1.0 + f * (1.0 + f * (0.5 + f * (1.0 / 6.0 + f * (1.0 / 24.0 + f * (1.0 / 120.0)))));
    f32::from_bits(((i as i32 + 127) as u32) << 23) * p
}

/// Log luminance and log colour ratios of a scene-linear pixel; `None` for pixels the bands
/// can't describe (not finite, or a channel at or below zero: out of gamut).
#[inline]
pub(crate) fn to_lab(p: [f32; 3]) -> Option<[f32; 3]> {
    let [r, g, b] = p;
    if !(r > 0.0 && g > 0.0 && b > 0.0 && r.is_finite() && g.is_finite() && b.is_finite()) {
        return None;
    }
    let y = KR * r + KG * g + KB * b;
    let lg = fast_log2(g + EPS);
    Some([fast_log2(y + EPS), fast_log2(r + EPS) - lg, fast_log2(b + EPS) - lg])
}

/// `p` with its log luminance moved by `dl` and its log colour ratios by `da`, `db` (all zero:
/// `p` exactly).
#[inline]
pub(crate) fn shifted(p: [f32; 3], dl: f32, da: f32, db: f32) -> [f32; 3] {
    let [r, g, b] = p;
    let y = KR * r + KG * g + KB * b;
    let (rg, bg) = (r / g * fast_exp2(da), b / g * fast_exp2(db));
    let y2 = y * fast_exp2(dl);
    let g2 = y2 / (KR * rg + KG + KB * bg);
    let out = [g2 * rg, g2, g2 * bg];
    if out.iter().all(|v| v.is_finite()) { out } else { p }
}

/// `exp(−x² / 2k²)`: 1 for small swings, 0 for strong ones.
#[inline]
fn small(x: f32, k: f32) -> f32 {
    fast_exp2(-(x * x) / (2.0 * k * k) * std::f32::consts::LOG2_E)
}

/// A reduced, blurred copy of a premultiplied band image: `factor` pixels of the full image per
/// pixel of `img`.
struct Reduced {
    img: Image<[f32; 4]>,
    factor: usize,
}

impl Reduced {
    /// `src` blurred by `sigma` (pixels of `src`), computed at a reduction that keeps the blur
    /// at least about 3 reduced pixels wide.
    fn of(src: &Image<[f32; 4]>, sigma: f64) -> Reduced {
        let (factor, blur) = reduction(sigma);
        let small = if factor == 1 { src.clone() } else { reduce(src, factor) };
        Reduced { img: gaussian(&small, blur), factor }
    }

    /// Bilinear sample at full-resolution pixel `(x, y)` of the source.
    #[inline]
    fn at(&self, x: usize, y: usize) -> [f32; 4] {
        if self.factor == 1 {
            return self.img.data.get(y * self.img.width + x).copied().unwrap_or_default();
        }
        let f = self.factor as f32;
        let (w, h) = (self.img.width, self.img.height);
        if w == 0 || h == 0 {
            return [0.0; 4];
        }
        let fx = ((x as f32 + 0.5) / f - 0.5).clamp(0.0, (w - 1) as f32);
        let fy = ((y as f32 + 0.5) / f - 0.5).clamp(0.0, (h - 1) as f32);
        let (x0, y0) = (fx as usize, fy as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
        let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
        let px = |x: usize, y: usize| self.img.data.get(y * w + x).copied().unwrap_or_default();
        let (a, b, c, d) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
        std::array::from_fn(|k| (a[k] * (1.0 - tx) + b[k] * tx) * (1.0 - ty) + (c[k] * (1.0 - tx) + d[k] * tx) * ty)
    }
}

/// Box-average `src` by `f` (the last row and column average what they have).
fn reduce(src: &Image<[f32; 4]>, f: usize) -> Image<[f32; 4]> {
    let (w, h) = (src.width.div_ceil(f), src.height.div_ceil(f));
    let mut out = Image::<[f32; 4]>::new(w, h);
    par_rows(&mut out.data, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let mut acc = [0f32; 4];
            let mut n = 0f32;
            for sy in y * f..((y + 1) * f).min(src.height) {
                let line = src.data.get(sy * src.width..(sy + 1) * src.width).unwrap_or(&[]);
                for v in line.get(x * f..((x + 1) * f).min(src.width)).unwrap_or(&[]) {
                    for k in 0..4 {
                        acc[k] += v[k];
                    }
                    n += 1.0;
                }
            }
            if n > 0.0 {
                *o = acc.map(|a| a / n);
            }
        }
    });
    out
}

/// The normalized band value `v[..3] / v[3]`, or `fallback` where the skin weight is too thin.
#[inline]
fn norm(v: [f32; 4], fallback: [f32; 3]) -> [f32; 3] {
    if v[3] > MIN_BAND_WEIGHT {
        let r = 1.0 / v[3];
        [v[0] * r, v[1] * r, v[2] * r]
    } else {
        fallback
    }
}

/// The fine band's blurred value: `blurred` (the normalized blur) for a `share` of 1, else `share` of the way from the
/// pixel's own value `v0` to it (see [`Bucket::fine`]).
#[inline]
fn fine_band(blurred: [f32; 3], v0: [f32; 3], share: f32) -> [f32; 3] {
    if share >= 1.0 { blurred } else { std::array::from_fn(|k| v0[k] + share * (blurred[k] - v0[k])) }
}

/// A face in output pixels: centre and eye distance.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FacePx {
    pub x: f64,
    pub y: f64,
    pub d: f64,
}

/// The face pixel `(x, y)` belongs to: the nearest in units of its own size (a big face's cheek
/// is its own, even where a small face's centre is nearer).
fn owner(faces: &[FacePx], x: f64, y: f64) -> Option<usize> {
    faces
        .iter()
        .enumerate()
        .map(|(i, f)| (i, ((x - f.x).powi(2) + (y - f.y).powi(2)).sqrt() / f.d))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(i, _)| i)
}

/// Faces grouped by size: each group's members are within [`BUCKET_RATIO`] of its smallest.
pub(crate) fn buckets(faces: &[FacePx]) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..faces.len()).collect();
    order.sort_by(|a, b| faces[*a].d.total_cmp(&faces[*b].d));
    let mut out: Vec<Vec<usize>> = Vec::new();
    for i in order {
        match out.last_mut() {
            Some(g) if g.first().is_some_and(|f| faces[i].d <= faces[*f].d * BUCKET_RATIO) => g.push(i),
            _ => out.push(vec![i]),
        }
    }
    out
}

/// What Smooth Skin does to one render, worked out before any pixel changes: the skin's coverage
/// and the faces' groups with the region each one reads and writes. The CPU ([`apply`]) and the
/// GPU renderer both work from it, so they change the same pixels.
pub struct Work {
    /// The skin's coverage over the box at `origin` of the image (1 / (1 + e^-logit)).
    pub cover: Plane,
    pub origin: (usize, usize),
    pub faces: Vec<FacePx>,
    pub params: Params,
    pub buckets: Vec<Bucket>,
}

/// Faces of similar size, smoothed together.
pub struct Bucket {
    /// Indices into [`Work::faces`].
    pub members: Vec<usize>,
    /// Every face is a member (no pixel needs its owner looked up).
    pub all: bool,
    /// The members' eye distance (geometric mean, output pixels).
    pub d: f64,
    /// The region of the image the bucket reads and writes: `[x, y, w, h]`.
    pub region: [usize; 4],
}

impl Bucket {
    /// The fine band's blur: `(sigma, share)`, the sigma ([`gaussian`]'s, pixels of the image) and the share of the
    /// band's input that the blurred copy replaces (the rest stays as it is). [`FINE`]·d is the sigma wanted. Where it
    /// is under [`NARROWEST_BLUR`] (an eye distance under about 82 px: a group photo at fit view, a draft preview) no
    /// blur is that narrow: [`gaussian`] returns its input (under about 0.58 px) or makes its narrowest blur, wider than
    /// wanted, so the band would be empty (Texture would do nothing) or twice too wide (it jumped from half the wanted
    /// variance to twice as much at 58 px) and Amount would soften the pixel-scale detail that an export keeps as
    /// pores. There the band keeps [`gaussian`]'s narrowest blur (one 3-px box, standard deviation [`NARROWEST_BLUR`]) at a
    /// share of `(wanted / narrowest)²`: the variance of the blur wanted, as the fraction of the detail finer than
    /// 0.01 d that the pixel grid can hold. The share reaches 1 where the wanted blur is the narrowest one, so it grows
    /// smoothly with the face's size and a larger face is blurred by [`gaussian`]'s own steps (whole-pixel boxes).
    pub fn fine(&self) -> (f32, f32) {
        let wanted = FINE * self.d;
        if !wanted.is_finite() || wanted <= 0.0 {
            (NARROWEST_BLUR as f32, 0.0)
        } else if wanted >= NARROWEST_BLUR {
            (wanted as f32, 1.0)
        } else {
            (NARROWEST_BLUR as f32, (wanted / NARROWEST_BLUR).powi(2) as f32)
        }
    }

    /// The middle and low bands' blurs (pixels of the image).
    pub fn mid_sigma(&self) -> f64 {
        MIDDLE * self.d
    }

    pub fn low_sigma(&self) -> f64 {
        LOW * self.d
    }
}

/// How much a band blurred by `sigma` is reduced first (pixels of the image per pixel of the
/// reduced copy, see [`Reduced`]), and the blur left for the reduced copy.
pub fn reduction(sigma: f64) -> (usize, f32) {
    let factor = ((sigma / 3.0).floor() as usize).clamp(1, 32);
    (factor, (sigma / factor as f64) as f32)
}

/// The combine step's constants: `[amount, k_mid, k_low, k_chroma, tex, even, even_c, red, shine]`.
pub fn combine_constants(p: &Params) -> [f32; 9] {
    // how strong a swing still counts as small (log2 units): softening fades out above it
    let k_mid = 0.04 + 0.08 * p.amount;
    // (blotches are gentle; the light and shape of a face are not: the nose's shading, a warm and
    // a cool side keep their contrast)
    let k_low = 0.10;
    let k_chroma = 0.12;
    let tex = if p.texture < 0.0 { p.texture } else { 0.75 * p.texture };
    let even = 0.65 * p.even;
    let even_c = 0.6 * p.even;
    [p.amount, k_mid, k_low, k_chroma, tex, even, even_c, p.red, p.shine]
}

/// Pixels with less skin coverage than this are left alone.
pub const MIN_COVER: f32 = MIN_COVERAGE;
/// Shine margin and strength (see [`SHINE_MARGIN`]).
pub const SHINE: [f32; 2] = [SHINE_MARGIN, SHINE_STRENGTH];
/// Luminance weights and the logs' offset (see [`to_lab`]).
pub const LAB_CONSTANTS: [f32; 4] = [KR, KG, KB, EPS];

/// The box of output pixels `(x0, x1, y0, y1)` (a pixel wider on every side, cut to the `w × h` render) over which `b`,
/// a box of the oriented photo (normalized: where stored segmentation grids live), shows in the render of `frame`
/// ([`Frame::photo_rect_in_output`], which walks the box's edges: a lens or a perspective correction bends them). A
/// point the warp cannot place (far outside a strong one) makes the whole render the box. `None` when the box misses
/// the render. Shared by Smooth Skin and the retouch of people's parts.
pub(crate) fn photo_box_in_output(frame: &Frame, b: [f64; 4], w: usize, h: usize) -> Option<(usize, usize, usize, usize)> {
    let clampx = |v: f64| lcc_develop::clamp_finite(v, 0.0, w as f64, 0.0) as usize;
    let clampy = |v: f64| lcc_develop::clamp_finite(v, 0.0, h as f64, 0.0) as usize;
    let (x0, x1, y0, y1) = match frame.photo_rect_in_output(b, w, h) {
        Some(MappedRect { bounds: [bx0, by0, bx1, by1], complete: true }) => {
            (clampx(bx0.floor() - 1.0), clampx(bx1.ceil() + 1.0), clampy(by0.floor() - 1.0), clampy(by1.ceil() + 1.0))
        }
        _ => (0, w, 0, h),
    };
    (x1 > x0 && y1 > y0).then_some((x0, x1, y0, y1))
}

/// The coverage of `grid` (`1 / (1 + e^-logit)`; 0 where the grid does not reach) at each output pixel of the box
/// `(x0, x1, y0, y1)` of a `w × h` render of `frame`, row by row: a plane `(x1 - x0) × (y1 - y0)`. The grid is on the photo
/// before the warp (the oriented photo, no flips, lens or perspective correction: [`Frame::out_to_mask`]), so each pixel
/// is looked up through the frame's mask seam. The one loop Smooth Skin ([`plan`]), the retouch of people's parts
/// ([`crate::retouch::refined_coverage`]) and Find Blemishes' skin plane ([`crate::blemish::skin_plane`]) share, so they agree on
/// where the skin is: outside the grid's rectangle there is none (a stored grid's edge cells are not extended over the
/// photo), and the sigmoid is [`fast_exp2`].
pub(crate) fn grid_coverage(grid: &SegGrid, frame: &Frame, w: usize, h: usize, (x0, x1, y0, y1): (usize, usize, usize, usize)) -> Plane {
    let to_photo = frame.for_mask(true).out_to_mask(w, h);
    let (mw, mh) = (x1.saturating_sub(x0), y1.saturating_sub(y0));
    let mut cover = Plane::new(mw, mh);
    par_rows(&mut cover.data, mw.max(1), |y, row| {
        for (x, v) in row.iter_mut().enumerate() {
            let n = to_photo.apply(Point::new((x0 + x) as f64 + 0.5, (y0 + y) as f64 + 0.5));
            *v = if grid.contains(n) { 1.0 / (1.0 + fast_exp2(-grid.logit(n) * std::f32::consts::LOG2_E)) } else { 0.0 };
        }
    });
    cover
}

/// Work out Smooth Skin for an image of `w × h` (the output-resolution, scene-linear image `frame`
/// draws), `ppl` output pixels per unit of the long edge: `None` when it changes nothing (off, no
/// skin, a damaged stored analysis).
pub fn plan(w: usize, h: usize, s: &DevelopSettings, frame: &Frame, ppl: f64) -> Option<Work> {
    let a = analysis(s)?;
    let grid = SegGrid::new(&a.seg)?;
    let p = Params::of(&s.skin);
    if w < 2 || h < 2 || !(ppl.is_finite() && ppl > 0.0) {
        return None;
    }
    // where the skin is, in output pixels: the stored grid is on the photo before the warp (the oriented photo, no
    // flips, no lens or perspective correction: `segment_key`), so its coordinates go through the frame's mask seam
    let on = frame.for_mask(true);
    let b = grid.bounds_above(MIN_LOGIT)?;
    let (sx0, sx1, sy0, sy1) = photo_box_in_output(frame, b, w, h)?;
    // the skin's coverage over that box
    let t = crate::profiling().then(std::time::Instant::now);
    let cover = grid_coverage(&grid, frame, w, h, (sx0, sx1, sy0, sy1));
    if let Some(t) = t {
        eprintln!("    skin coverage ({}×{}): {:.1} ms", cover.width, cover.height, t.elapsed().as_secs_f64() * 1e3);
    }
    // (a face centre the warp cannot place on the output is left out, as a face the models did not find; when that leaves
    // none, the first of them still measures the skin by its own size, at the middle of the skin: a damaged stored face
    // is no reason to measure the skin as somebody facing away)
    let to_out = on.mask_to_out(w, h);
    let usable = || a.faces.iter().filter(|f| f.eyes.is_finite() && f.eyes > 0.0 && f.x.is_finite() && f.y.is_finite());
    let face_px = |f: &lcc_develop::SkinFace, at: Point| FacePx { x: at.x, y: at.y, d: (f.eyes.min(1.0) * ppl).max(1.0) };
    let mut faces: Vec<FacePx> = usable()
        .filter_map(|f| {
            let c = to_out(Point::new(f.x, f.y)).filter(|c| c.x.is_finite() && c.y.is_finite())?;
            Some(face_px(f, c))
        })
        .collect();
    if faces.is_empty() {
        let middle = Point::new((sx0 + sx1) as f64 / 2.0, (sy0 + sy1) as f64 / 2.0);
        faces.extend(usable().next().map(|f| face_px(f, middle)));
    }
    if faces.is_empty() {
        // skin without a face: measured as an average portrait's
        faces.push(FacePx { x: w as f64 / 2.0, y: h as f64 / 2.0, d: (NO_FACE_EYES * ppl).max(1.0) });
    }
    Some(work_of(cover, (sx0, sy0), faces, p, w, h))
}

/// The work for skin coverage `cover` (over the box at `origin` of a `w × h` image) and the faces `faces` that measure it:
/// the faces' groups with the region each reads and writes. What [`plan`] does once it knows where the skin and the faces are.
pub(crate) fn work_of(cover: Plane, origin: (usize, usize), faces: Vec<FacePx>, params: Params, w: usize, h: usize) -> Work {
    let buckets = buckets(&faces).into_iter().filter_map(|members| bucket(&cover, origin, &faces, members, w, h)).collect();
    Work { cover, origin, faces, params, buckets }
}

/// The bucket of `members`: its size and the region it reads and writes (`None` when none of
/// its pixels has skin).
fn bucket(cover: &Plane, (ox, oy): (usize, usize), faces: &[FacePx], members: Vec<usize>, w: usize, h: usize) -> Option<Bucket> {
    let d = members.iter().filter_map(|i| faces.get(*i)).map(|f| f.d.ln()).sum::<f64>() / members.len().max(1) as f64;
    let d = d.exp();
    let all = members.len() >= faces.len();
    let mine = |x: usize, y: usize| all || owner(faces, x as f64 + 0.5, y as f64 + 0.5).is_some_and(|o| members.contains(&o));
    // the pixels this bucket changes (rows side by side: one row's first and last such pixel)
    let cw = cover.width.max(1);
    let mut rows = vec![[usize::MAX, 0usize]; cover.height];
    par_rows(&mut rows, 1, |y, out| {
        let line = cover.data.get(y * cw..(y + 1) * cw).unwrap_or(&[]);
        let (mut lo, mut hi) = (usize::MAX, 0usize);
        for (x, c) in line.iter().enumerate() {
            if *c >= MIN_COVERAGE && mine(ox + x, oy + y) {
                lo = lo.min(ox + x);
                hi = hi.max(ox + x + 1);
            }
        }
        if let Some(o) = out.first_mut() {
            *o = [lo, hi];
        }
    });
    let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0usize, 0usize);
    for (y, r) in rows.iter().enumerate() {
        if r[0] == usize::MAX {
            continue;
        }
        (x0, x1) = (x0.min(r[0]), x1.max(r[1]));
        (y0, y1) = (y0.min(oy + y), y1.max(oy + y + 1));
    }
    if x0 == usize::MAX {
        return None;
    }
    // the room its widest band reads around them
    let room = (3.0 * LOW * d).ceil() as usize;
    let (rx0, ry0, rx1, ry1) = (x0.saturating_sub(room), y0.saturating_sub(room), (x1 + room).min(w), (y1 + room).min(h));
    let (rw, rh) = (rx1.checked_sub(rx0)?, ry1.checked_sub(ry0)?);
    if rw == 0 || rh == 0 {
        return None;
    }
    Some(Bucket { members, all, d, region: [rx0, ry0, rw, rh] })
}

/// Apply Smooth Skin to `img` (the output-resolution, scene-linear image `frame` draws, before
/// exposure), `ppl` output pixels per unit of the long edge. Does nothing when [`analysis`] is
/// `None` or the stored skin is damaged.
pub fn apply(img: &mut Rgb32f, s: &DevelopSettings, frame: &Frame, ppl: f64) {
    let Some(work) = plan(img.width, img.height, s, frame, ppl) else { return };
    apply_work(img, &work);
}

/// Smooth the skin of `work` (what [`plan`] made for `img`) into `img`.
pub(crate) fn apply_work(img: &mut Rgb32f, work: &Work) {
    for b in &work.buckets {
        smooth_bucket(img, work, b);
    }
}

/// Smooth the skin of the faces in bucket `b` of `work`.
fn smooth_bucket(img: &mut Rgb32f, work: &Work, b: &Bucket) {
    let w = img.width;
    let (cover, (ox, oy), faces, p) = (&work.cover, work.origin, &work.faces, work.params);
    let [rx0, ry0, rw, rh] = b.region;
    let ry1 = ry0 + rh;
    let mine = |x: usize, y: usize| b.all || owner(faces, x as f64 + 0.5, y as f64 + 0.5).is_some_and(|o| b.members.contains(&o));
    let coverage = |x: usize, y: usize| -> f32 {
        if x < ox || y < oy {
            return 0.0;
        }
        cover.data.get((y - oy) * cover.width + (x - ox)).copied().filter(|_| x - ox < cover.width).unwrap_or(0.0)
    };
    // the bands' input: log luminance and colour ratios, premultiplied by the skin's coverage
    let mut lab = Image::<[f32; 4]>::new(rw, rh);
    let t = crate::profiling().then(std::time::Instant::now);
    {
        let src = &*img;
        par_rows(&mut lab.data, rw, |y, row| {
            let gy = ry0 + y;
            for (x, o) in row.iter_mut().enumerate() {
                let gx = rx0 + x;
                let m = coverage(gx, gy);
                if m < MIN_COVERAGE {
                    continue;
                }
                if let Some(v) = src.data.get(gy * w + gx).copied().and_then(to_lab) {
                    *o = [v[0] * m, v[1] * m, v[2] * m, m];
                }
            }
        });
    }
    if let Some(t) = t {
        eprintln!("    skin bands' input ({rw}×{rh}): {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    }
    let (fine_sigma, fine_share) = b.fine();
    let fine = crate::timed("skin fine band", || gaussian(&lab, fine_sigma));
    let mid = crate::timed("skin middle band", || Reduced::of(&lab, b.mid_sigma()));
    let low = crate::timed("skin low band", || Reduced::of(&lab, b.low_sigma()));
    let [_, k_mid, k_low, k_chroma, tex, even, even_c, _, _] = combine_constants(&p);
    let rows = img.data.get_mut(ry0 * w..ry1 * w).unwrap_or(&mut []);
    let t = crate::profiling().then(std::time::Instant::now);
    par_rows(rows, w, |y, row| {
        let gy = ry0 + y;
        for x in 0..rw {
            let gx = rx0 + x;
            let m = coverage(gx, gy);
            if m < MIN_COVERAGE || !mine(gx, gy) {
                continue;
            }
            let Some(px) = row.get(gx).copied() else { continue };
            // (the pixel's own bands' input, premultiplied: zero weight where it had none)
            let v = lab.data.get(y * rw + x).copied().unwrap_or_default();
            if v[3] <= 0.0 {
                continue;
            }
            let r = 1.0 / v[3];
            let v0 = [v[0] * r, v[1] * r, v[2] * r];
            let v1 = fine_band(norm(fine.data.get(y * rw + x).copied().unwrap_or_default(), v0), v0, fine_share);
            let v2 = norm(mid.at(x, y), v1);
            let v3 = norm(low.at(x, y), v2);
            // luminance: the middle band's small swings softened, the low band's evened, the fine band kept
            let (hi, md, lo) = (v0[0] - v1[0], v1[0] - v2[0], v2[0] - v3[0]);
            let mut dl = -p.amount * md * small(md, k_mid) - even * lo * small(lo, k_low) + tex * hi;
            // shine: what stands brighter than the skin around it (the middle and low bands above
            // a small margin, so the face's own light and shading stay) toned down towards it
            let hot = (md + lo - SHINE_MARGIN).max(0.0);
            let shine = p.shine * (hot * SHINE_RAMP).min(1.0);
            dl -= p.shine * SHINE_STRENGTH * hot;
            // colour: blotches (middle + low bands) evened, redder patches reduced, the middle band softened
            let (va, vb) = (v1[1] - v3[1], v1[2] - v3[2]);
            let (ma, mb) = (v1[1] - v2[1], v1[2] - v2[2]);
            // (and a hot spot's washed-out colour back towards the skin's)
            let da =
                -even_c * va * small(va, k_chroma) - p.red * va.max(0.0) * (1.0 - even_c) - AMOUNT_COLOUR * p.amount * ma - shine * SHINE_COLOUR * va;
            let db = -even_c * vb * small(vb, k_chroma) - AMOUNT_COLOUR * p.amount * mb - shine * SHINE_COLOUR * vb;
            let out = shifted(px, dl, da, db);
            if let Some(o) = row.get_mut(gx) {
                *o = std::array::from_fn(|k| px[k] + m * (out[k] - px[k]));
            }
        }
    });
    if let Some(t) = t {
        eprintln!("    skin combine: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    }
}
