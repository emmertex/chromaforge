//! The per-pixel stage: everything after the spatial planes are ready, in one parallel pass.

use lcc_color::luminance_2020;
use lcc_color::spline::{Lut1, MonotoneCurve, NaturalCurve};
use lcc_color::transfer::linear_to_srgb;
use lcc_develop::{DevelopSettings, LocalAdjustments, PointCurves, Process, ToneCurve, VignetteStyle};
use lcc_geom::Point;
use lcc_raster::Rgba8;

use crate::colorops::ColorOps;
use crate::geometry::Frame;
use crate::local::log_lum;
use crate::output::{DeepImage, DeepSamples, OutputDepth, OutputSpace, OutputTrc};
use crate::tone::ToneMap;
use crate::{Prepared, SourceInfo, for_rows};

use lcc_raster::smoothstep as smooth;

/// Gain of the sharpening detail term (per unit of `Amount / 150`), in stops of luminance per stop of detail.
pub const SHARPEN_GAIN: f32 = 7.0;

/// Soft-clip limit (stops) of the sharpening detail term for Detail `0..=100`: 0.03 stops (large
/// edge detail is flattened so halos stay small) up to 1.5 stops (practically linear).
pub fn sharpen_limit(detail: f64) -> f32 {
    let d = (detail / 100.0).clamp(0.0, 1.0) as f32;
    0.03 * 50f32.powf(d)
}

/// The sharpening boost (stops) for pixel-scale detail `det` (log luminance minus its blur at the
/// sharpen radius): linear for small detail, soft-clipped at `limit`, and gated by the Masking edge
/// mask (`mask` = Masking / 100) so flat areas and noise can be left alone.
#[inline]
pub fn sharpen_term(det: f32, limit: f32, mask: f32) -> f32 {
    SHARPEN_GAIN * sharpen_gate(det, mask) * det / (1.0 + det.abs() / limit)
}

/// The Masking edge mask (`mask` = Masking / 100) at band detail `det`: 1 where the photo is
/// sharpened, 0 in the flat areas Masking leaves alone.
#[inline]
pub fn sharpen_gate(det: f32, mask: f32) -> f32 {
    if mask > 0.0 { smooth(mask * 0.1, mask * 0.1 + 0.06, det.abs()) } else { 1.0 }
}

/// Whether `s` sharpens with process V4's unsharp mask (older processes boost the Texture band).
pub fn sharpen_v4(s: &DevelopSettings) -> bool {
    s.process.process() >= lcc_develop::Process::V4
}

/// Entries per tone-curve table ([`curve_luts`], [`local_curve_luts`]; the GPU kernel reads tables of this size).
pub const CURVE_LUT_N: usize = 1024;

// The tables the GPU kernel reads are all this size; a parametric table (`curve::PARAM_LUT`) goes to the
// kernel as it is when no point curve is composed over it, and the RGB Contrast tables are sized to match.
const _: () = assert!(crate::curve::PARAM_LUT == CURVE_LUT_N, "the parametric curve's table must be CURVE_LUT_N long");
const _: () = assert!(crate::tone::RGB_CONTRAST_N == CURVE_LUT_N, "the RGB Contrast tables are CURVE_LUT_N long");

/// A point curve as a table over `0..1`.
fn point_lut(p: &[Point]) -> Lut1 {
    MonotoneCurve::new(&p.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>()).to_lut(CURVE_LUT_N)
}

/// A mask's local Curve as per-channel tables on encoded values (the RGB curve, then each colour
/// channel's own, as in the Tone Curve), or `None` while every channel is linear. The CPU stage
/// and the GPU kernel both take their tables from here.
pub fn local_curve_luts(c: &PointCurves) -> Option<[Lut1; 3]> {
    if c.is_identity() {
        return None;
    }
    let lut = |p: &[Point]| (!ToneCurve::point_curve_is_identity(p)).then(|| point_lut(p));
    let master = lut(&c.master);
    let per = [&c.red, &c.green, &c.blue];
    Some(std::array::from_fn(|i| match (lut(per[i]), &master) {
        (Some(ch), Some(m)) => ch.compose(m),
        (Some(ch), None) => ch,
        (None, Some(m)) => m.clone(),
        (None, None) => Lut1::identity(CURVE_LUT_N),
    }))
}

/// Curve tables `l` on encoded values `e`; for HDR renders (`hdr`) a value above SDR white continues with
/// slope 1 from the curve's end point.
#[inline]
fn eval_curves(l: &[Lut1; 3], e: [f32; 3], hdr: bool) -> [f32; 3] {
    if hdr {
        std::array::from_fn(|k| if e[k] > 1.0 { l[k].eval(1.0) + (e[k] - 1.0) } else { l[k].eval(e[k]) })
    } else {
        [l[0].eval(e[0]), l[1].eval(e[1]), l[2].eval(e[2])]
    }
}

/// Gamma of the wide curve space (process V10, [`CurveSpace`]): ProPhoto RGB's own encoding.
pub const CURVE_SPACE_GAMMA: f32 = 1.8;

/// Process V10's space for the Tone Curve (fork issue #1142): linear Rec.2020 → linear ProPhoto RGB
/// (Bradford D65 → D50) and back. The curves run on those values encoded with gamma
/// [`CURVE_SPACE_GAMMA`], before the gamut map to the output space, as Lightroom applies its point
/// curves in its ProPhoto-primaries working space; the result then no longer depends on the export space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CurveSpace {
    pub to_wide: [[f32; 3]; 3],
    pub from_wide: [[f32; 3]; 3],
}

impl CurveSpace {
    pub fn new() -> CurveSpace {
        CurveSpace {
            to_wide: lcc_color::REC2020.to_space(&lcc_color::PROPHOTO).to_f32(),
            from_wide: lcc_color::PROPHOTO.to_space(&lcc_color::REC2020).to_f32(),
        }
    }

    /// `stages` (Brightness, Levels, the curve tables and Refine Saturation) on linear Rec.2020 `d`, through the
    /// wide space. Each channel's non-negative part is encoded and handed over; a negative part (outside ProPhoto)
    /// passes through. Nothing is clipped here (the gamut map does that).
    pub fn apply(&self, d: [f32; 3], stages: impl FnOnce([f32; 3]) -> [f32; 3]) -> [f32; 3] {
        let q = mul3(&self.to_wide, d);
        let pos = q.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        let e = stages(pos.map(|v| v.powf(1.0 / CURVE_SPACE_GAMMA)));
        let out: [f32; 3] = std::array::from_fn(|k| q[k] - pos[k] + e[k].max(0.0).powf(CURVE_SPACE_GAMMA));
        mul3(&self.from_wide, out)
    }

    /// The curve tables `l` and Refine Saturation `refine` (0..1) in the wide space; above 1 a curve continues with
    /// slope 1 from its end point.
    pub fn apply_curves(&self, l: &[Lut1; 3], d: [f32; 3], refine: f32) -> [f32; 3] {
        self.apply(d, |e0| {
            let e = eval_curves(l, e0, true);
            if refine < 1.0 { refine_saturation(e0, e, refine) } else { e }
        })
    }
}

impl Default for CurveSpace {
    fn default() -> Self {
        Self::new()
    }
}

/// Parametric region curve (encoded domain) composed with the master point curve.
fn curve_luts(c: &ToneCurve) -> Option<[Lut1; 3]> {
    let parametric = c.highlights != 0.0 || c.lights != 0.0 || c.darks != 0.0 || c.shadows != 0.0;
    let master = !ToneCurve::point_curve_is_identity(&c.master);
    let chans = [&c.red, &c.green, &c.blue].map(|p| !ToneCurve::point_curve_is_identity(p));
    if !parametric && !master && !chans.iter().any(|b| *b) {
        return None;
    }
    const N: usize = CURVE_LUT_N;
    let mut base = crate::curve::ParametricCurve::new(c).to_lut();
    let to_pts = |p: &[Point]| p.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>();
    if master {
        base = MonotoneCurve::new(&to_pts(&c.master)).to_lut(N).compose(&base);
    }
    let per = [&c.red, &c.green, &c.blue];
    Some(std::array::from_fn(|i| {
        if chans.get(i).copied().unwrap_or(false) {
            let pts = per.get(i).map(|&p| to_pts(p)).unwrap_or_default();
            MonotoneCurve::new(&pts).to_lut(N).compose(&base)
        } else {
            base.clone()
        }
    }))
}

/// Whether `process` runs the Tone Curve before the output transform, in ProPhoto ([`curves_in_prophoto`]): V17 on.
pub fn curves_before_output(process: Process) -> bool {
    process >= Process::V17
}

/// Process V17's Tone Curve tables: `[parametric ∘ master, red, green, blue]` (identity tables for curves left
/// linear), or `None` while every curve is linear. Point curves are natural cubic splines, as Lightroom
/// Classic's measure (round 18 charts); the parametric regions are V17's own table.
pub fn curve_luts_pp(c: &ToneCurve, process: Process) -> Option<[Lut1; 4]> {
    let parametric = c.highlights != 0.0 || c.lights != 0.0 || c.darks != 0.0 || c.shadows != 0.0;
    let master = !ToneCurve::point_curve_is_identity(&c.master);
    let chans = [&c.red, &c.green, &c.blue].map(|p| !ToneCurve::point_curve_is_identity(p));
    if !parametric && !master && !chans.iter().any(|b| *b) {
        return None;
    }
    const N: usize = CURVE_LUT_N;
    let natural = |p: &[Point]| NaturalCurve::new(&p.iter().map(|q| (q.x, q.y)).collect::<Vec<_>>()).to_lut(N);
    let mut base = crate::curve::ParametricCurve::for_process(c, process).to_lut();
    if master {
        base = natural(&c.master).compose(&base);
    }
    let per = [&c.red, &c.green, &c.blue];
    let chan = |i: usize| match per.get(i) {
        Some(p) if chans.get(i).copied().unwrap_or(false) => natural(p),
        _ => Lut1::identity(N),
    };
    Some([base, chan(0), chan(1), chan(2)])
}

/// Linear Rec.2020 (the working space) → linear ProPhoto RGB, and back.
pub fn prophoto_matrices() -> &'static ([[f32; 3]; 3], [[f32; 3]; 3]) {
    static M: std::sync::OnceLock<([[f32; 3]; 3], [[f32; 3]; 3])> = std::sync::OnceLock::new();
    M.get_or_init(|| (lcc_color::REC2020.to_space(&lcc_color::PROPHOTO).to_f32(), lcc_color::PROPHOTO.to_space(&lcc_color::REC2020).to_f32()))
}

/// `l` on `v` with the HDR extension of [`eval_curves`] (slope 1 above SDR white).
#[inline]
fn lut_hdr(l: &Lut1, v: f32, hdr: bool) -> f32 {
    if hdr && v > 1.0 { l.eval(1.0) + (v - 1.0) } else { l.eval(v) }
}

/// The master curve on encoded `e`, keeping its hue: the largest and smallest channels go through `l` and the middle
/// one keeps its place between them (Lightroom Classic's RGB curve: hue shift 0.17° on the round 18 colour chart,
/// against 1.09° when each channel takes the curve, and ΔE76 0.14 instead of 0.74).
fn hue_keeping(l: &Lut1, e: [f32; 3], hdr: bool) -> [f32; 3] {
    let [a, b, c] = e;
    let (hi, lo) = (a.max(b).max(c), a.min(b).min(c));
    let (fhi, flo) = (lut_hdr(l, hi, hdr), lut_hdr(l, lo, hdr));
    if hi - lo <= 1e-7 {
        return [fhi; 3];
    }
    let k = (fhi - flo) / (hi - lo);
    e.map(|v| flo + (v - lo) * k)
}

/// Process V17's Tone Curve on linear Rec.2020 `d` ([`curve_luts_pp`]): to ProPhoto, sRGB-encode, the master curve
/// keeping hue, each channel's curve, Refine Saturation, and back. Lightroom Classic's curves measure in this space
/// (round 18: ΔE76 ≤ 0.07 on one-channel curves, against 0.8–2.4 in ProPhoto's own gamma 1.8).
///
/// `brightness` and `levels` (process V17's, [`FinishParams::levels_pp`]) run first, on the same encoded ProPhoto
/// values, so they stay before the Tone Curve as they are before the output-space curves of earlier processes.
pub fn curves_in_prophoto(
    l: Option<&[Lut1; 4]>,
    brightness: Option<&crate::brightness::BrightnessK>,
    levels: Option<&crate::levels::LevelsK>,
    d: [f32; 3],
    hdr: bool,
    refine_sat: f32,
) -> [f32; 3] {
    let (to_pp, from_pp) = prophoto_matrices();
    let enc = |v: f32| if hdr && v > 1.0 { linear_to_srgb(v) } else { linear_to_srgb(v.clamp(0.0, 1.0)) };
    let mut e0 = mul3(to_pp, d).map(enc);
    if let Some(b) = brightness {
        e0 = b.apply(e0, hdr);
    }
    if let Some(lv) = levels {
        e0 = lv.apply(e0, hdr);
    }
    let mut e = e0;
    if let Some([m, r, g, b]) = l {
        let k = hue_keeping(m, e0, hdr);
        e = [lut_hdr(r, k[0], hdr), lut_hdr(g, k[1], hdr), lut_hdr(b, k[2], hdr)];
        if refine_sat < 1.0 {
            e = refine_saturation(e0, e, refine_sat);
        }
    }
    let dec = |v: f32| if v > 1.0 { ((v + 0.055) / 1.055).powf(2.4) } else { lcc_color::transfer::srgb_to_linear(v.max(0.0)) };
    mul3(from_pp, e.map(dec))
}

/// Vignette (post-crop) parameters.
#[derive(Clone, Copy, Debug)]
pub struct Vig {
    pub amount: f32,
    pub start: f32,
    pub width: f32,
    pub aspect_mix: f32,
    pub power: f32,
    pub highlights: f32,
    pub style: VignetteStyle,
}

fn vignette(s: &DevelopSettings) -> Option<Vig> {
    let v = &s.vignette;
    (v.amount != 0.0).then(|| {
        let r = (v.roundness / 100.0) as f32;
        Vig {
            amount: (v.amount / 100.0) as f32,
            start: 0.15 + (v.midpoint / 100.0) as f32 * 0.95,
            width: 0.05 + (v.feather / 100.0) as f32 * 1.1,
            aspect_mix: ((r + 1.0) / 2.0).clamp(0.0, 1.0),
            power: if r >= 0.0 { 2.0 } else { 2.0 + (-r) * 6.0 },
            highlights: (v.highlights / 100.0) as f32,
            style: v.style,
        }
    })
}

/// Smallest grain cell (px) a render draws.
const GRAIN_CELL_MIN: f32 = 0.6;

/// Hash constants of [`grain_noise`] (shared with the GPU kernel).
pub const GRAIN_HASH: [u32; 4] = [0x8da6_b343, 0xd816_3841, 0xcb1a_b31f, 0x5bd1_e995];

#[inline]
fn grain_noise(x: f32, y: f32, seed: u32) -> f32 {
    // A degenerate frame (zero-width crop) maps pixels to NaN/inf coordinates: no grain there.
    if !x.is_finite() || !y.is_finite() {
        return 0.0;
    }
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let h = |i: i32, j: i32| {
        let mut v = (i as u32).wrapping_mul(GRAIN_HASH[0]) ^ (j as u32).wrapping_mul(GRAIN_HASH[1]) ^ seed.wrapping_mul(GRAIN_HASH[2]);
        v ^= v >> 13;
        v = v.wrapping_mul(GRAIN_HASH[3]);
        v ^= v >> 15;
        (v & 0xffff) as f32 / 32768.0 - 1.0
    };
    let (i, j) = (x0 as i32, y0 as i32);
    let (u, v) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let a = h(i, j) + (h(i + 1, j) - h(i, j)) * u;
    let b = h(i, j + 1) + (h(i + 1, j + 1) - h(i, j + 1)) * u;
    a + (b - a) * v
}

/// Where a mask's Whites act when nothing better is known (log2 luminance over middle grey): from
/// nothing at the first to full at the second (the white point is about 2.9). Mirrored in `finish.wgsl`.
pub const LOCAL_WHITES: (f32, f32) = (-0.5, 2.6);
/// Where a mask's Blacks act when nothing better is known: full at the first, nothing from the second on.
pub const LOCAL_BLACKS: (f32, f32) = (-5.5, 1.0);
/// The most a mask's Whites or Blacks at ±100 move a pixel (EV). Mirrored in `finish.wgsl`.
pub const LOCAL_WB_EV: f32 = 1.5;

/// Number of per-mask terms in [`mask_terms`].
pub const MASK_TERMS: usize = MASK_SUMS + 18;

/// Where a mask's Recolor terms start in its [`mask_terms`] ([`crate::recolor::TERMS`] of them:
/// [`crate::recolor::terms`], patched per mask from the measured main colours by
/// [`crate::recolor::with_recolor`]; zeros while off).
pub const MASK_RECOLOR: usize = MASK_SUMS + 8;

/// Where a mask's own tone range starts in its [`mask_terms`]: Whites from nothing to full, then Blacks
/// from full to nothing (log2 luminance over middle grey; [`crate::mask_tone`] fits them to the tones
/// under the mask).
pub const MASK_TONE: usize = MASK_SUMS + 4;

/// The tone range a mask's Whites / Blacks act on when nothing better is known.
pub const DEFAULT_MASK_TONE: [f32; 4] = [LOCAL_WHITES.0, LOCAL_WHITES.1, LOCAL_BLACKS.0, LOCAL_BLACKS.1];

/// Number of alpha-weighted terms at the start of [`mask_terms`].
pub const MASK_SUMS: usize = 17 + crate::colorops::LOCAL_GRADE_TERMS;

/// Positive dehaze from process V3 (#1237) of scene-linear `c`: `dz` the strength (0..1, with a
/// local adjustment's added), `d` the dark channel over the airlight (0..1), `air` the airlight.
/// The strength eases in (`dz·(0.4 + 0.6·dz)`: +10 acts at about half V1's), the transmission is
/// floored at 0.3 (channel differences grow at most ~3x, so +100 adds no colour casts), and the
/// veil removed never exceeds 90 % of the pixel's darkest channel, so no
/// pixel is pushed to black (V1 clipped shadows next to bright sky from +10). The GPU mirrors it in
/// `finish.wgsl`. Sources: He, Sun, Tang, "Single Image Haze Removal Using Dark Channel Prior"
/// (CVPR 2009), with own easing and veil limit.
/// A channel is never pushed below where it started or 0 ([`dehaze_floor`]).
#[inline]
pub fn dehaze_v3_pixel(c: [f32; 3], dz: f32, d: f32, air: f32) -> [f32; 3] {
    let k = dz.clamp(0.0, 1.0);
    let k = k * (0.4 + 0.6 * k);
    let t = (1.0 - 0.95 * k * d).max(0.3);
    let veil = (air * (1.0 - t)).min(0.9 * c[0].min(c[1]).min(c[2]).max(0.0));
    c.map(|v| dehaze_floor((v - veil) / t, v))
}

/// Positive dehaze's lower bound for a channel that was `before`: 0, or `before` itself when it was already negative.
/// Process V13 keeps negative values through the white balance (#1718); flooring them at 0 made the smallest
/// Dehaze (the soft edge of a mask) jump the pixel, and the GPU, whose mask alpha can be 0 where the CPU's is a
/// hair above, rendered those pixels up to 11 levels apart. With non-negative input (every earlier process) this is
/// the plain floor at 0.
#[inline]
pub fn dehaze_floor(v: f32, before: f32) -> f32 {
    v.max(before.min(0.0))
}

/// A mask's local adjustments as the per-pixel stage uses them (alpha-weighted sums), in order:
/// exposure, temp, tint, contrast, highlights, shadows, whites, blacks, texture, clarity, dehaze,
/// saturation, hue, sharpness, noise, moiré, defringe, the colour grading
/// ([`crate::colorops::local_grade_terms`]), then the colour overlay: on (0/1), cos and sin of its
/// OkLCh hue, and its strength; then the tone range of its Whites and Blacks ([`MASK_TONE`],
/// [`DEFAULT_MASK_TONE`] here: [`with_tone`] gives it the mask's own).
pub fn mask_terms(j: &LocalAdjustments) -> [f32; MASK_TERMS] {
    let (on, cos, sin, amt) = if j.color_sat > 0.0 {
        let hue = crate::colorops::oklch_hue_of_srgb_hue(j.color_hue);
        (1.0, hue.cos(), hue.sin(), (j.color_sat / 100.0) as f32)
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    let g = crate::colorops::local_grade_terms(j);
    [
        j.exposure as f32,
        (j.temp / 100.0) as f32,
        (j.tint / 100.0) as f32,
        (j.contrast / 100.0) as f32,
        (j.highlights / 100.0) as f32,
        (j.shadows / 100.0) as f32,
        (j.whites / 100.0) as f32,
        (j.blacks / 100.0) as f32,
        (j.texture / 100.0) as f32,
        (j.clarity / 100.0) as f32,
        (j.dehaze / 100.0) as f32,
        (j.saturation / 100.0) as f32,
        // degrees → radians (in f64: an old −100..100 value lands on the same f32 angle as before)
        if j.hue.is_finite() { j.hue.clamp(-lcc_develop::LOCAL_HUE_MAX, lcc_develop::LOCAL_HUE_MAX).to_radians() as f32 } else { 0.0 },
        (j.sharpness / 100.0) as f32,
        (j.noise / 100.0) as f32,
        (j.moire / 100.0) as f32,
        (j.defringe / 100.0) as f32,
        g[0],
        g[1],
        g[2],
        g[3],
        g[4],
        g[5],
        g[6],
        g[7],
        g[8],
        g[9],
        g[10],
        g[11],
        on,
        cos,
        sin,
        amt,
        DEFAULT_MASK_TONE[0],
        DEFAULT_MASK_TONE[1],
        DEFAULT_MASK_TONE[2],
        DEFAULT_MASK_TONE[3],
        // Recolor: patched per mask from the measured main colour (crate::recolor::with_recolor)
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
        0.0,
    ]
}

/// `terms` (one per evaluated mask) with the masks' own tone ranges (`tone`, in the same order; left
/// as they are when the two lists don't line up).
pub fn with_tone(terms: &mut [[f32; MASK_TERMS]], tone: &[[f32; 4]]) {
    if terms.len() != tone.len() {
        return;
    }
    for (t, r) in terms.iter_mut().zip(tone) {
        if let Some(dst) = t.get_mut(MASK_TONE..MASK_TONE + 4) {
            dst.copy_from_slice(r);
        }
    }
}

/// Everything the per-pixel stage computes once per render: the CPU loop below and the GPU kernel
/// (`lcc-gpu`) both read their parameters from here, so the two cannot drift apart.
pub struct FinishParams {
    /// A LUT profile and its amount (0..2), applied to the display-encoded colour.
    pub lut: Option<(std::sync::Arc<crate::lut::Lut3d>, f32)>,
    pub tone: ToneMap,
    pub rgb_contrast: Option<crate::tone::RgbContrast>,
    pub ops: ColorOps,
    /// The masks' local Point Color samples, one list per evaluated mask (empty when none has any,
    /// [`crate::colorops::mask_point_ks`]).
    pub local_points: Vec<Vec<crate::colorops::PointK>>,
    /// The masks' local Color Mixers, one per evaluated mask (empty when none has one,
    /// [`crate::colorops::mask_mixer_ks`]); applied before the mask's Point Color.
    pub local_mixers: Vec<Option<crate::colorops::Mixer>>,
    /// Calibration: primaries matrix (row-major, linear Rec.2020) and shadows tint (−1..1).
    pub calib: Option<[[f32; 3]; 3]>,
    pub shadow_tint: f32,
    /// Brightness on the encoded values, right after the encode and before the Tone Curve; `None` while 0. See
    /// [`crate::brightness`].
    pub brightness: Option<crate::brightness::BrightnessK>,
    /// Tone curves (parametric ∘ point, per channel) on encoded values, 1024 entries each. Before
    /// process V17 only: they run on the output space's sRGB-encoded values, after the output transform.
    pub curves: Option<[Lut1; 3]>,
    /// Process V17's tone curves ([`curve_luts_pp`]): `[parametric ∘ master, red, green, blue]`, run before the
    /// output transform on sRGB-encoded ProPhoto values, so every export space gets the same picture
    /// ([`curves_in_prophoto`]).
    pub curves_pp: Option<[Lut1; 4]>,
    /// Levels (beyond Lightroom) on encoded values, after Exposure and right before the Tone Curve; `None` while
    /// neutral. See [`crate::levels`].
    pub levels: Option<crate::levels::LevelsK>,
    /// Process V17 and later: [`FinishParams::brightness`] and [`FinishParams::levels`] run in the Tone Curve's stage before the output transform
    /// ([`curves_in_prophoto`]), still just before the curves, instead of on the encoded output values.
    pub levels_pp: bool,
    /// Refine Saturation as 0..1 (1 = the curves' own saturation).
    pub refine_sat: f32,
    /// Process V10: Brightness, Levels and `curves` run in this wide space on linear values before the gamut map
    /// instead of on the output's encoded values ([`CurveSpace`]); `None` before V10 or while all three are neutral.
    pub curve_space: Option<CurveSpace>,
    pub vig: Option<Vig>,
    /// Glow (beyond Lightroom), as a post-pass on the finished encoded window (see
    /// [`crate::glow`]); `None` while off.
    pub glow: Option<crate::glow::Params>,
    /// Linear Rec.2020 → linear output RGB, the output's luminance weights (gamut mapping) and its
    /// encoding curve (see [`crate::output`]).
    pub to_out: [[f32; 3]; 3],
    pub out_luma: [f32; 3],
    pub out_trc: OutputTrc,
    /// Soft proofing (CPU only; the GPU path declines proof renders).
    pub proof: Option<crate::output::ProofParams>,
    /// Set with a display target: its linear RGB → linear sRGB, for an HDR view (`finish_deep`).
    pub deep_to_srgb: Option<[[f32; 3]; 3]>,
    pub hl: f32,
    pub sh: f32,
    /// Process V17's global Highlights / Shadows: the shift (EV) of each base tone ([`crate::tone_lift`]), which
    /// then replaces `hl` / `sh` (masks keep their own Highlights / Shadows response). Set by the caller from the
    /// render's plan.
    pub lift: Option<std::sync::Arc<crate::tone_lift::Lift>>,
    /// Process V17's extra Highlights pull next to clipped areas ([`crate::hl_edge`]), added to the table's shift.
    pub edge_pull: Option<std::sync::Arc<crate::hl_edge::EdgePull>>,
    /// Process V17's highlight lift under a negative Exposure for raws ([`crate::negev_lift`]): a lightness lift at the
    /// tone map by each pixel's headroom under the clip, keeping its colour. `None` at Exposure 0 and above (renders bit-identical there).
    pub negev_lift: Option<std::sync::Arc<crate::negev_lift::NegEvLift>>,
    pub clar: f32,
    pub tex: f32,
    pub dehaze: f32,
    /// Dehaze's process-V3 response ([`dehaze_v3_pixel`]) instead of V1's.
    pub dehaze_v3: bool,
    /// Process-V4 sharpening (unsharp mask at the Radius, [`sharpen_term`]) instead of the
    /// Texture-band boost of V1–V3.
    pub sharpen_v4: bool,
    /// Colours above the peak keep their hue and saturation ([`hue_clip`], process V5) instead of
    /// moving toward their luminance.
    pub hue_clip: bool,
    /// 8-bit output is dithered with [`bayer_dither_offset`] (process V8) instead of rounded.
    pub dither: bool,
    /// Bright colours take the tone curve per channel ([`top_shoulder`], process V17), so they keep
    /// their saturation near white instead of fading to it.
    pub top_shoulder: bool,
    pub sharpen: f32,
    pub sharpen_mask: f32,
    /// Soft-clip limit (stops) of the sharpening detail term: small damps halos (Detail 0), large keeps all (100).
    pub sharpen_limit: f32,
    /// 0..1: sharpening fades out as its blur radius drops under half a pixel.
    pub sharpen_fade: f32,
    /// Airlight after and before exposure, exposure gain and EV (see [`crate::Prepared`]).
    pub air: f32,
    pub air_pre: f32,
    pub gain: f32,
    pub ev: f32,
    /// Grain of processes V1–V6: amount, cell size (px), roughness, seed.
    pub grain: Option<(f32, f32, f32, u32)>,
    /// Grain from process V7: clumps of particles ([`crate::grain`]); `grain` is then `None`.
    pub particles: Option<crate::grain::GrainParams>,
    /// Output px → normalized oriented coordinates.
    pub out_to_norm: lcc_geom::Affine,
    pub ow: f64,
    pub oh: f64,
    pub w: usize,
    pub h: usize,
    pub px_per_long: f64,
    /// The window's offset and the whole output's size (pixels): `(0, 0, w, h)` unless windowed.
    pub view: [f32; 4],
    /// Peak linear output relative to SDR white: 1 for SDR renders; `2^max_ev` for an HDR render
    /// ([`OutputDepth::F32Hdr`] with HDR on), which keeps values above 1 instead of clipping them.
    pub peak: f32,
    /// Process V17 tones a raw under a profile without a tone curve as Lightroom Classic does: [`ToneMap::camera_lrc`]'s
    /// base curve on each channel in linear ProPhoto (these matrices: working space to ProPhoto and back) instead of on
    /// luminance with the colour scaled along ([`tone_per_channel`]). `None`: on luminance. The curve takes the
    /// brightest and darkest channel; the middle one keeps its place between them ([`tone_keeping_hue`]). Such a
    /// render keeps a colour past the output's range as it is until the output, where each channel is clipped.
    pub tone_per_channel: Option<[[[f32; 3]; 3]; 2]>,
}

impl FinishParams {
    /// Parameters for a `w × h` render into `space`; `ev`/`air_pre` as in [`crate::Prepared`].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        s: &DevelopSettings,
        frame: &Frame,
        info: &SourceInfo,
        w: usize,
        h: usize,
        px_per_long: f64,
        air_pre: f32,
        space: OutputSpace,
        mask_cap: usize,
    ) -> FinishParams {
        let effects = s.section_enabled("effects");
        let (clar, tex, dehaze) = if effects {
            (
                (s.effects.clarity / 100.0) as f32,
                (s.effects.texture / 100.0) as f32 * crate::local::texture_fade(px_per_long),
                (s.effects.dehaze / 100.0) as f32,
            )
        } else {
            (0.0, 0.0, 0.0)
        };
        let ev = s.light.exposure as f32;
        let gain = 2f32.powf(ev);
        // A degenerate frame (zero-width crop, zero scale) has no finite grain mapping: skip grain (CPU and GPU).
        let out_to_norm = frame.out_to_norm(w, h);
        let finite_frame = px_per_long.is_finite()
            && px_per_long > 0.0
            && frame.ow.is_finite()
            && frame.oh.is_finite()
            && frame.ow.max(frame.oh) > 0.0
            && out_to_norm.0.iter().all(|v| v.is_finite());
        let v7 = match s.process.process() {
            Process::V1 | Process::V2 | Process::V3 | Process::V4 | Process::V5 | Process::V6 => false,
            Process::V7
            | Process::V8
            | Process::V9
            | Process::V10
            | Process::V11
            | Process::V12
            | Process::V13
            | Process::V14
            | Process::V15
            | Process::V16
            | Process::V17
            | Process::V18 => true,
        };
        let particles = if effects && finite_frame && v7 { crate::grain::GrainParams::new(&s.grain, px_per_long) } else { None };
        let grain = (s.grain.amount > 0.0 && effects && finite_frame && !v7).then(|| {
            let cell = (0.0006 + (s.grain.size / 100.0) as f32 * 0.0024) * px_per_long as f32;
            // Grain finer than GRAIN_CELL_MIN px is drawn at that size, its amplitude scaled by the ratio of cell
            // sizes: averaging the export's grain down to this preview size reduces it by about as much, so a
            // small preview doesn't show coarser, relatively stronger grain than the export.
            let fade = (cell / GRAIN_CELL_MIN).min(1.0);
            ((s.grain.amount / 100.0) as f32 * 0.13 * fade, cell.max(GRAIN_CELL_MIN), (s.grain.roughness / 100.0) as f32, s.grain.seed)
        });
        let calibration = s.section_enabled("calibration");
        let peak = s.hdr.peak();
        let per_channel = tone_per_channel(s, info, peak);
        let full = base_tone(s, info, peak);
        let negev_lift = (s.process.process() >= lcc_develop::Process::V17 && tones_as_raw(s, info) && peak <= 1.0)
            .then(|| crate::negev_lift::NegEvLift::new(&full, ev, s.light.highlights as f32))
            .flatten()
            .map(std::sync::Arc::new);
        // Contrast Mode RGB (issue #839): the tone map leaves Contrast and Blacks out, and they run on each channel
        // after it ([`crate::tone::RgbContrast`])
        let (tone, rgb_contrast) = if s.light.contrast_mode == lcc_develop::ContrastMode::Rgb && (s.light.contrast != 0.0 || s.light.blacks != 0.0) {
            let base = base_tone_with_contrast_blacks(s, info, peak, 0.0, 0.0);
            let rc = crate::tone::RgbContrast::new(&base, &full, s.light.blacks, peak);
            (base, Some(rc))
        } else {
            (full, None)
        };
        let pp = curves_before_output(s.process.process());
        let curves = if pp { None } else { curve_luts(&s.curve) };
        let curves_pp = if pp { curve_luts_pp(&s.curve, s.process.process()) } else { None };
        let brightness = crate::brightness::BrightnessK::for_peak(s.light.brightness, peak);
        let levels = crate::levels::LevelsK::new(&s.levels);
        let curve_space = (!pp && s.process.process() >= lcc_develop::Process::V10 && (curves.is_some() || brightness.is_some() || levels.is_some()))
            .then(CurveSpace::new);
        FinishParams {
            // a render toned per channel already has the shoulder this step adds
            top_shoulder: per_channel.is_none() && s.process.process() >= lcc_develop::Process::V17 && tones_as_raw(s, info),
            tone_per_channel: per_channel,
            peak,
            calib: if calibration { crate::colorops::calibration_matrix(&s.calibration, s.process.process()) } else { None },
            shadow_tint: if calibration { (s.calibration.shadows_tint / 100.0) as f32 } else { 0.0 },
            tone,
            rgb_contrast,
            lut: crate::lut::get(&s.profile.id).map(|l| (l, (s.profile.amount / 100.0).clamp(0.0, 2.0) as f32)),
            ops: ColorOps::new(s),
            local_points: crate::colorops::mask_point_ks(s, mask_cap),
            local_mixers: crate::colorops::mask_mixer_ks(s, mask_cap),
            brightness,
            curve_space,
            curves,
            curves_pp,
            levels,
            levels_pp: curves_before_output(s.process.process()),
            refine_sat: (s.curve.refine_saturation / 100.0).clamp(0.0, 1.0) as f32,
            vig: if effects { vignette(s) } else { None },
            glow: if effects { crate::glow::Params::of(&s.glow) } else { None },
            to_out: space.from_working(),
            out_luma: space.luma(),
            out_trc: space.trc(),
            proof: None,
            deep_to_srgb: None,
            hl: (s.light.highlights / 100.0) as f32,
            sh: (s.light.shadows / 100.0) as f32,
            lift: None,
            edge_pull: None,
            negev_lift,
            clar,
            tex,
            dehaze,
            dehaze_v3: s.process.process() >= lcc_develop::Process::V3,
            sharpen_v4: sharpen_v4(s),
            hue_clip: s.process.process() >= lcc_develop::Process::V5,
            dither: s.process.process() >= lcc_develop::Process::V8,
            sharpen: (s.detail.sharpen_amount / 150.0) as f32,
            sharpen_mask: (s.detail.sharpen_masking / 100.0) as f32,
            sharpen_limit: sharpen_limit(s.detail.sharpen_detail),
            sharpen_fade: crate::local::sharpen_fade(crate::local::sharpen_sigma_raw(s, px_per_long, frame.ow.max(frame.oh))),
            air: air_pre * gain,
            air_pre,
            gain,
            ev,
            grain,
            particles,
            out_to_norm,
            ow: frame.ow,
            oh: frame.oh,
            w,
            h,
            px_per_long,
            view: frame.view.map_or([0.0, 0.0, w as f32, h as f32], |v| [v.x as f32, v.y as f32, v.full_w as f32, v.full_h as f32]),
        }
    }

    /// Render into a display's primaries (sRGB curve) instead of the output space, soft proof
    /// included (see [`crate::DisplaySpace`]).
    pub fn for_display(&mut self, d: &crate::DisplaySpace, proof: Option<crate::Proof>) {
        self.to_out = d.from_working;
        self.out_luma = d.luma;
        self.out_trc = OutputTrc::Srgb;
        self.proof = proof.map(|pr| pr.params_display(d));
        self.deep_to_srgb = Some(d.to_linear_srgb());
    }
}

/// The base tone map (scene → display luminance, with Contrast, Whites and Blacks) of `s`'s
/// rendering process. This is where a new tone model branches: a retuned default tone curve (issue
/// #146) is a new [`Process`] with its own arm here, and V1's arm stays as it is, so photos edited
/// under V1 keep their look (`docs/process-versions.md`). CPU and GPU both take it from here.
/// `peak` is the HDR render's peak relative to SDR white ([`lcc_develop::Hdr::peak`]); at 1.0 (SDR)
/// every arm is the SDR tone map. An HDR render keeps the camera's look through the midtones and
/// lifts its highlights past white ([`ToneMap::camera_hdr`]), so it matches the SDR render below them.
pub fn base_tone(s: &DevelopSettings, info: &SourceInfo, peak: f32) -> ToneMap {
    base_tone_with_contrast_blacks(s, info, peak, s.light.contrast, s.light.blacks)
}

/// Why the base curve a raw photo selected (`profile.base_curve`) is not used, for the panel and an export's
/// warnings: its file is not installed (the photo keeps the id and renders with the default base tone until it is back),
/// or this build cannot render it. `None`: no curve selected, not a raw (a base curve only replaces a raw's base tone),
/// or the curve is in use.
pub fn base_curve_problem(s: &DevelopSettings, raw: bool) -> Option<String> {
    let id = &s.profile.base_curve;
    if id.is_empty() || !raw {
        return None;
    }
    let shown = id.strip_prefix(lcc_develop::base_curve::ID_PREFIX).unwrap_or(id);
    match lcc_develop::base_curve::get(id) {
        None => Some(format!("The base curve \"{shown}\" was not found; the default base tone is used.")),
        Some(e) => e.curve.unsupported().map(|why| format!("The base curve \"{shown}\" is not used: {why}; the default base tone is used.")),
    }
}

pub fn base_tone_with_contrast_blacks(s: &DevelopSettings, info: &SourceInfo, peak: f32, contrast: f64, blacks: f64) -> ToneMap {
    // the SDR rendition of an HDR edit: the HDR curve, its highlights rolled off into SDR white
    // (issue #69); SDR edits never get here (their rolloff peak is 1). It keeps the HDR curve it was
    // tuned on under every process: V17 changes only the HDR render, and this rendition already matches
    // Lightroom Classic's SDR version of an HDR edit on real raws within 0.16 EV rms
    let rolloff = s.hdr.rolloff_peak();
    if peak <= 1.0 && rolloff > 1.0 {
        return base_tone_at(s, info, rolloff, false, contrast, blacks).sdr_rolloff(rolloff);
    }
    base_tone_at(s, info, peak, true, contrast, blacks)
}

/// Whether `s` tones `info`'s source as a raw (scene-referred): a Source filter that renders a finished picture (a
/// negative conversion) is shown as it is, like a JPEG, not toned again as a raw.
fn tones_as_raw(s: &DevelopSettings, info: &SourceInfo) -> bool {
    info.raw
        && !(crate::plugin_filters::any_active(s)
            && crate::plugin_filters::Stack::resolve(info, s, lcc_develop::FilterStage::Source).neutral_base_tone())
}

/// The default rendering (Contrast, Whites and Blacks at 0, SDR) of a raw's scene tones, which process V17's
/// Highlights / Shadows curve is applied in ([`crate::tone_lift`]); `None` for a display-referred source.
pub fn shown_tone(s: &DevelopSettings, info: &SourceInfo) -> Option<ToneMap> {
    if !tones_as_raw(s, info) {
        return None;
    }
    let mut d = s.clone();
    d.light.contrast = 0.0;
    d.light.whites = 0.0;
    d.light.blacks = 0.0;
    Some(base_tone_at(&d, info, 1.0, true, d.light.contrast, d.light.blacks))
}

/// [`FinishParams::tone_per_channel`]: process V17's SDR render of a raw whose tone is Lightroom Classic's base curve
/// ([`ToneMap::camera_lrc`] under a profile without a tone curve). On LrC exports of our own R5 C frames (8 Nov 2026)
/// the tone on each linear ProPhoto channel keeps LrC's colour where the tone on luminance did not: with the base
/// curve, chroma within 2 % of LrC's in every tone band of 13 held-out frames (0.58–1.34 before), sunlit grass
/// C* 32.5 vs LrC 34.1 (28.3 before), and Exposure −1 EV's partly clipped highlights keep LrC's share of colour
/// (0.22 vs 0.25; 0.40 before). Lightness is unchanged. HDR renders keep the tone on luminance (not measured). A raw
/// without a camera tone takes the same base curve ([`ToneMap::lrc_default`]) on luminance: its colour isn't measured.
fn tone_per_channel(s: &DevelopSettings, info: &SourceInfo, peak: f32) -> Option<[[[f32; 3]; 3]; 2]> {
    let lrc_base = s.process.process() >= Process::V17
        && peak <= 1.0
        && tones_as_raw(s, info)
        // (a base curve the photo selects replaces the camera's tone: `base_tone_at` returns its film tone)
        && lcc_develop::base_curve::get(&s.profile.base_curve).is_none_or(|e| e.curve.unsupported().is_some())
        && info.camera_tone.as_ref().is_some_and(crate::tone::CameraTone::has_default_curve);
    if !lrc_base {
        return None;
    }
    let to = lcc_color::PROPHOTO.from_xyz().mul(&lcc_color::bradford(lcc_color::D65, lcc_color::D50)).mul(&lcc_color::REC2020.to_xyz());
    Some([to.to_f32(), to.inverse()?.to_f32()])
}

/// Prototype (magenta near the clip): for a render toned per ProPhoto channel, the white-balance stage clips the
/// scene colour at zero in linear ProPhoto instead of Rec.2020. Straight from the raw (the profile's matrix), a
/// saturated magenta light has a negative ProPhoto green (−0.05 to −0.16 of its brightest channel); Lightroom Classic
/// renders that green as exactly 0, while a clip in the narrower Rec.2020 left it 0.01–0.35 of the brightest channel.
pub(crate) fn prophoto_floor(s: &DevelopSettings, info: &SourceInfo) -> Option<[[[f32; 3]; 3]; 2]> {
    tone_per_channel(s, info, 1.0)
}

/// `lrc_hdr`: an HDR render (`peak` > 1) of a raw under V17 takes Lightroom Classic's HDR tone
/// ([`ToneMap::hdr_from_sdr`] of V17's SDR tone map); `false` keeps V17's own curves at `peak`.
fn base_tone_at(s: &DevelopSettings, info: &SourceInfo, peak: f32, lrc_hdr: bool, contrast: f64, blacks: f64) -> ToneMap {
    let l = &s.light;
    let raw = tones_as_raw(s, info);
    // A raw photo that selects a base curve (`profile.base_curve`) takes its base tone from that curve file instead of
    // the camera look or the generic curve: it replaces them, nothing of `info.camera_tone` is applied. A curve that is
    // not installed (its file is missing) or that this build cannot render falls through to the default base tone
    // below, and `base_curve_problem` tells the panel and the export why.
    if raw && let Some(e) = lcc_develop::base_curve::get(&s.profile.base_curve).filter(|e| e.curve.unsupported().is_none()) {
        return ToneMap::film(&e.curve, crate::local::film_white_scale(info, s), contrast, l.whites, blacks, peak);
    }
    // V17's tone at `peak`: V8's roll-off curves with Lightroom Classic's Whites on a raw and kept camera-JPEG tone
    let v9 = |peak: f32| {
        // a raw's Whites up is drawn by the Highlights / Shadows curve ([`crate::tone_lift::whites_on_raw`])
        let whites = if raw && crate::tone_lift::whites_on_raw(s) { 0.0 } else { l.whites };
        match info.camera_tone.as_ref().filter(|_| raw) {
            // a camera JPEG's tone kept under a profile without a curve, in Lightroom's default look
            Some(curve) => ToneMap::camera_lrc(curve, contrast, whites, blacks, peak),
            // a raw without a camera tone (float or merged DNGs, …): Lightroom Classic's base tone as well
            None if raw => ToneMap::lrc_default(contrast, whites, blacks, peak),
            None => ToneMap::display_hdr(contrast, l.whites, blacks, peak),
        }
    };
    match s.process.process() {
        // V2 changes the Highlights/Shadows base (`local::tone_base`), V5 the over-range colours
        // ([`hue_clip`]), V6 Denoise, V7 grain: not the tone map
        Process::V1 | Process::V2 | Process::V3 | Process::V4 | Process::V5 | Process::V6 | Process::V7 => {
            match info.camera_tone.as_ref().filter(|_| raw) {
                Some(curve) => ToneMap::camera_hdr(curve, contrast, l.whites, blacks, peak),
                None if raw => ToneMap::hdr(contrast, l.whites, blacks, peak),
                None => ToneMap::display_hdr(contrast, l.whites, blacks, peak),
            }
        }
        // a raw's tone curve rolls off into white in stops: a camera curve past its last knot, the
        // generic curve from half a stop below its white point instead of clipping (upstream #3783)
        Process::V8 | Process::V9 | Process::V10 | Process::V11 | Process::V12 | Process::V13 | Process::V14 | Process::V15 | Process::V16 => {
            match info.camera_tone.as_ref().filter(|_| raw) {
                Some(curve) => ToneMap::camera_rolloff_hdr(curve, contrast, l.whites, blacks, peak),
                None if raw => ToneMap::rolloff_hdr(contrast, l.whites, blacks, peak),
                None => ToneMap::display_hdr(contrast, l.whites, blacks, peak),
            }
        }
        // V17 on: an SDR display-referred source's Exposure up, Whites and Blacks follow Lightroom Classic's
        Process::V17 | Process::V18 if !raw && peak <= 1.0 => ToneMap::display_lrc(contrast, l.whites, blacks, l.exposure),
        // an HDR render of a raw unrolls the SDR curve's shoulder up to the headroom. Display-referred sources
        // (float TIFFs, JPEGs) keep the older HDR curve: it already matched LrC's within 0.2 EV on float TIFF charts,
        // and the LrC raw tone put them 0.4-0.7 EV too bright
        Process::V17 | Process::V18 if lrc_hdr && raw && peak > 1.0 => ToneMap::hdr_from_sdr(&v9(1.0), peak),
        Process::V17 | Process::V18 => v9(peak),
    }
}

/// The Display-stage plug-in filters a finish runs before its final encoding.
pub(crate) struct Post<'a, 'w> {
    pub stack: &'a crate::plugin_filters::Stack,
    pub frame: lcc_filters::FrameInfo,
    pub warnings: std::cell::RefCell<&'w mut Vec<String>>,
}

/// [`finish_with`], with the Display plug-in filters run on its samples (`linear`: on the linear
/// values of the sRGB curve, for HDR) before `store`.
fn finish_post<T: Copy + Default + Send>(
    p: &Prepared,
    fp: &FinishParams,
    exact: bool,
    post: &Post<'_, '_>,
    linear: bool,
    store: impl Fn(usize, usize, [f32; 3]) -> T + Sync + Send,
) -> Vec<T> {
    if post.stack.is_empty() && fp.glow.is_none() {
        return finish_with(p, fp, exact, store);
    }
    let (w, h) = (p.img.width, p.img.height);
    // the whole window in its encoded values: Glow (see [`crate::glow`]) runs there, and the
    // Display-stage plug-ins take it in their own domain
    let mut v = finish_with(p, fp, if linear { true } else { exact }, |_, _, e| e);
    if let Some(g) = fp.glow {
        crate::glow::apply(&mut v, w, h, &g, fp.px_per_long);
    }
    if !post.stack.is_empty() {
        if linear {
            v.iter_mut().for_each(|e| *e = e.map(srgb_to_linear_ext));
        }
        crate::plugin_filters::apply_display(post.stack, &mut v, w, h, post.frame.clone(), linear, &mut post.warnings.borrow_mut());
        if linear {
            v.iter_mut().for_each(|e| *e = e.map(linear_to_srgb_ext));
        }
    }
    let (ox, oy) = view_origin(fp.view);
    let mut out = vec![T::default(); v.len()];
    for_rows(&mut out, w.max(1), |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            let e = v.get(y * w + x).copied().unwrap_or_default();
            *o = store(ox.wrapping_add(x), oy.wrapping_add(y), e);
        }
    });
    out
}

/// Where the window being drawn starts in the whole output, in whole pixels (floored, as the GPU
/// finish does): the ordered dither's pattern belongs to the whole output, so tiles line up.
fn view_origin(view: [f32; 4]) -> (usize, usize) {
    let at = |v: f64| if v.is_finite() && v > 0.0 { v.floor() as usize } else { 0 };
    (at(view[0] as f64), at(view[1] as f64))
}

/// The sRGB curve extended to all values (odd), as the finish encodes HDR values above 1.
fn srgb_to_linear_ext(v: f32) -> f32 {
    v.signum() * lcc_color::transfer::srgb_to_linear(v.abs())
}

fn linear_to_srgb_ext(v: f32) -> f32 {
    v.signum() * lcc_color::transfer::linear_to_srgb(v.abs())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn finish(
    p: &Prepared,
    s: &DevelopSettings,
    frame: &Frame,
    info: &SourceInfo,
    space: OutputSpace,
    display: Option<&crate::DisplaySpace>,
    proof: Option<crate::Proof>,
    post: &Post<'_, '_>,
) -> Rgba8 {
    let (w, h) = (p.img.width, p.img.height);
    let mut fp = FinishParams::new(s, frame, info, w, h, p.px_per_long, p.air, space, p.mask_cap);
    fp.lift = p.tone_lift.clone();
    fp.edge_pull = p.edge_pull.clone();
    fp.proof = proof.map(|pr| pr.params(space));
    if let Some(d) = display {
        fp.for_display(d, proof);
    }
    let trc = fp.out_trc;
    let dither = fp.dither;
    let data = finish_post(p, &fp, false, post, false, |x, y, e| {
        let d = if dither { bayer_dither_offset(x, y) } else { 0.5 };
        match trc {
            OutputTrc::Srgb => [enc(e[0], d), enc(e[1], d), enc(e[2], d), 255],
            t => {
                let c = e.map(|v| enc(t.encode(lcc_color::transfer::srgb_to_linear(v.clamp(0.0, 1.0))), d));
                [c[0], c[1], c[2], 255]
            }
        }
    });
    Rgba8 { width: w, height: h, data }
}

/// [`finish`] into 16-bit display-encoded or 32-bit float linear samples (output primaries).
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_deep(
    p: &Prepared,
    s: &DevelopSettings,
    frame: &Frame,
    info: &SourceInfo,
    space: OutputSpace,
    depth: OutputDepth,
    display: Option<&crate::DisplaySpace>,
    proof: Option<crate::Proof>,
    post: &Post<'_, '_>,
) -> DeepImage {
    use lcc_color::transfer::srgb_to_linear;
    let (w, h) = (p.img.width, p.img.height);
    let mut fp = FinishParams::new(s, frame, info, w, h, p.px_per_long, p.air, space, p.mask_cap);
    fp.lift = p.tone_lift.clone();
    fp.edge_pull = p.edge_pull.clone();
    fp.proof = proof.map(|pr| pr.params(space));
    // (only an HDR view renders into a display's primaries; files keep their output space)
    if let Some(d) = display.filter(|_| depth == OutputDepth::F32Hdr) {
        fp.for_display(d, proof);
    }
    let trc = fp.out_trc;
    let to_srgb = fp.deep_to_srgb;
    let samples = match depth {
        OutputDepth::F32Linear => {
            let v = finish_post(p, &fp, true, post, false, |_, _, e| e.map(|v| srgb_to_linear(v.clamp(0.0, 1.0))));
            DeepSamples::F32(v.into_flattened())
        }
        OutputDepth::F32Hdr => {
            // the sRGB curve extended past 1 (it is unbounded), so values up to `peak` survive
            let peak = fp.peak;
            let v = finish_post(p, &fp, true, post, true, |_, _, e| {
                let c = e.map(|v| srgb_to_linear(v.max(0.0)).clamp(0.0, peak));
                to_srgb.map_or(c, |m| m.map(|row| row[0] * c[0] + row[1] * c[1] + row[2] * c[2]))
            });
            DeepSamples::F32(v.into_flattened())
        }
        _ => {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 65535.0 + 0.5) as u16;
            let v = finish_post(p, &fp, true, post, false, |_, _, e| match trc {
                OutputTrc::Srgb => e.map(q),
                t => e.map(|v| q(t.encode(srgb_to_linear(v.clamp(0.0, 1.0))))),
            });
            DeepSamples::U16(v.into_flattened())
        }
    };
    DeepImage { width: w, height: h, space, samples }
}

/// The per-pixel stage: every output pixel's colour in the output primaries, encoded with the sRGB
/// curve (tone curves and grain applied; not clamped), handed to `store` for the final encoding.
/// `exact`: encode with the exact sRGB curve instead of the (8/10-bit accurate) table. `store` also
/// gets the pixel's place in the whole output ([`view_origin`] plus its place in the window).
pub(crate) fn finish_with<T: Copy + Default + Send>(
    p: &Prepared,
    fp: &FinishParams,
    exact: bool,
    store: impl Fn(usize, usize, [f32; 3]) -> T + Sync + Send,
) -> Vec<T> {
    let (w, h) = (p.img.width, p.img.height);
    let p_lut = fp.lut.clone();
    let FinishParams {
        tone,
        rgb_contrast,
        ops,
        curves,
        curves_pp,
        vig,
        to_out,
        out_luma,
        hl,
        sh,
        clar,
        tex,
        dehaze,
        dehaze_v3,
        sharpen_v4,
        sharpen,
        sharpen_mask,
        sharpen_limit,
        sharpen_fade,
        air,
        air_pre,
        gain,
        ev,
        grain,
        particles,
        ..
    } = fp;
    // process V17's Split Toning works on the final display colour (after the curves), as LrC's does
    let split_out = ops.split.zip(inv3(to_out));
    let dehaze_v3 = *dehaze_v3;
    let sharpen_v4 = *sharpen_v4;
    let (hl, sh, clar, tex, dehaze, sharpen, sharpen_mask, air, air_pre, gain, ev) =
        (*hl, *sh, *clar, *tex, *dehaze, *sharpen, *sharpen_mask, *air, *air_pre, *gain, *ev);
    let lift = fp.lift.as_deref();
    let (sharpen_limit, sharpen_fade) = (*sharpen_limit, *sharpen_fade);
    let rgb_contrast = rgb_contrast.as_ref();
    let mut terms: Vec<[f32; MASK_TERMS]> = p.masks.iter().map(|m| mask_terms(&m.adjust)).collect();
    with_tone(&mut terms, &p.mask_tone);
    {
        let ids: Vec<u32> = p.masks.iter().map(|m| m.id).collect();
        let adjusts: Vec<lcc_develop::LocalAdjustments> = p.masks.iter().map(|m| m.adjust).collect();
        crate::recolor::with_recolor(&mut terms, &ids, &adjusts, &p.recolor);
    }
    // (only when it lines up with the evaluated masks, which it does unless a caller mixed settings)
    let local_points: &[Vec<crate::colorops::PointK>] = if fp.local_points.len() == p.masks.len() { &fp.local_points } else { &[] };
    let local_mixers: &[Option<crate::colorops::Mixer>] = if fp.local_mixers.len() == p.masks.len() { &fp.local_mixers } else { &[] };
    let local_curves: Vec<_> = p.masks.iter().filter_map(|m| Some((m, m.curve.as_ref()?))).collect();
    let out_to_norm = fp.out_to_norm;
    let long = fp.ow.max(fp.oh);
    let [vx, vy, vw, vh] = fp.view;
    let (ox, oy) = view_origin(fp.view);
    // the vignette belongs to the whole output frame, not to the window being drawn
    let aspect = vw / vh;

    let srgb = srgb_lut();
    let peak = fp.peak;
    let hdr = peak > 1.0;
    let mut out = vec![T::default(); w * h];
    // bands of rows: the particle grain splats each grain once per band (`GrainParams::apply_band`)
    const BAND: usize = 8;
    for_rows(&mut out, (w * BAND).max(1), |band, rows| {
        // display-encoded colour and gamut-warning overlay per pixel, before particle grain and LUT
        let mut enc: Vec<([f32; 3], Option<[f32; 3]>)> = Vec::with_capacity(rows.len());
        for q in 0..rows.len() {
            let (x, y) = (q % w.max(1), band * BAND + q / w.max(1));
            let i = y * w + x;
            let raw = p.img.data[i];
            let mut c = if gain == 1.0 { raw } else { raw.map(|v| v * gain) };
            let l_pre = p.log_l.data[i];
            let l0 = l_pre + ev;

            // --- local (mask) contributions: alpha-weighted sums of the masks' terms
            let mut l = [0.0f32; MASK_SUMS];
            let mut tint_col: Option<([f32; 3], f32)> = None;
            for (m, t) in p.masks.iter().zip(&terms) {
                let a = m.alpha.data[i];
                if a <= 0.0 {
                    continue;
                }
                for k in 0..MASK_SUMS {
                    l[k] += a * t[k];
                }
                if t[MASK_SUMS] > 0.0 {
                    tint_col = Some(([t[MASK_SUMS + 1], t[MASK_SUMS + 2], 0.0], a * t[MASK_SUMS + 3]));
                }
            }
            let [
                l_exp,
                l_temp,
                l_tint,
                l_con,
                l_hl,
                l_sh,
                l_wh,
                l_bl,
                l_tex,
                l_clar,
                l_dehaze,
                l_sat,
                l_hue,
                l_sharp,
                l_noise,
                l_moire,
                l_defringe,
                ..,
            ] = l;
            let l_grade: [f32; crate::colorops::LOCAL_GRADE_TERMS] = std::array::from_fn(|k| l[17 + k]);

            // --- local Moiré (and the colour part of Noise): chromaticity towards its blur
            let mt = (l_moire + 0.5 * l_noise.max(0.0)).clamp(-1.0, 1.0);
            if mt != 0.0
                && let Some(cb) = &p.chroma_blur
            {
                let (y, ch0, cb) = (luminance_2020(c), crate::masks::chromaticity(raw), cb.data[i]);
                c = std::array::from_fn(|k| ((ch0[k] + (cb[k] - ch0[k]) * mt) * y).max(0.0));
            }
            // --- local Defringe: desaturate purple / green fringes along edges
            let df = l_defringe.clamp(0.0, 1.0);
            if df > 0.0
                && let Some(b) = &p.texture_blur
            {
                let k = df * defringe_weight(c, p.log_l.data[i] - b.data[i]);
                if k > 0.0 {
                    let y = luminance_2020(c);
                    c = c.map(|v| v + (y - v) * k);
                }
            }

            // --- dehaze (scene linear)
            let dz = dehaze + l_dehaze;
            if dz != 0.0
                && let Some(dark) = &p.dark
            {
                // The dark channel is a blur, not a patch minimum: near bright neighbours it credits
                // dark pixels with veil they don't hold (and a windowed render borrows the whole
                // frame's airlight), so the subtraction went past zero and crushed them to black
                // (#2504). Never attribute more veil than the pixel's own minimum channel.
                let c_min = c[0].min(c[1]).min(c[2]);
                let d = (if air_pre > 0.0 { dark.data[i] / air_pre } else { 0.0 }).min(if air > 0.0 { c_min / air } else { 0.0 }).clamp(0.0, 1.0);
                if dz > 0.0 && dehaze_v3 {
                    c = dehaze_v3_pixel(c, dz, d, air);
                } else if dz > 0.0 {
                    let t = (1.0 - 0.95 * dz.min(1.0) * d).max(0.12);
                    c = c.map(|v| dehaze_floor((v - air * (1.0 - t)) / t, v));
                } else {
                    let k = (-dz).min(1.0) * 0.7 * (0.35 + 0.65 * d);
                    c = c.map(|v| v + (air * 0.9 - v) * k);
                }
            }

            // --- local exposure / temp / tint
            if l_exp != 0.0 {
                let g = l_exp.exp2();
                c = c.map(|v| v * g);
            }
            if l_temp != 0.0 || l_tint != 0.0 {
                let y0 = luminance_2020(c);
                c = [c[0] * (1.0 + 0.3 * l_temp), c[1] * (1.0 - 0.22 * l_tint), c[2] * (1.0 - 0.3 * l_temp).max(0.0)];
                let y1 = luminance_2020(c).max(1e-9);
                c = c.map(|v| v * y0 / y1);
            }

            // --- local tone in log luminance
            let l1 = if dz != 0.0 || l_exp != 0.0 { log_lum(c) } else { l0 };
            let shift = l1 - l0;
            let base = p.base.data[i] + ev + shift;
            let mut delta = 0.0f32;
            // (V17: the global sliders are the picture's own curve; the masks' keep the response below)
            let (hh, ss) = if let Some(lf) = lift {
                delta += lf.at(base) + fp.edge_pull.as_deref().map_or(0.0, |e| e.at(x, y, shift, base));
                (l_hl, l_sh)
            } else {
                (hl + l_hl, sh + l_sh)
            };
            if hh != 0.0 || ss != 0.0 {
                let ws = 1.0 - smooth(-4.8, 0.3, base);
                // Highlights reach down into the upper midtones and ease off towards white (fitted to
                // Lightroom on a Sony A7 V raw, issue #1371); Shadows are a little gentler.
                let wh = smooth(-2.4, 1.0, base) * (1.0 - 0.7 * smooth(1.4, 3.2, base));
                let sg = if ss > 0.0 { 0.82 } else { 0.92 };
                delta += ss * 1.7 * sg * ws * ws.sqrt() + hh * 0.85 * wh;
            }
            // local Whites / Blacks: the brightest (darkest) tones under each mask, fitted to that
            // mask's own tones (crate::mask_tone), so a white dress's highlights move as a sky's do
            if l_wh != 0.0 || l_bl != 0.0 {
                for (m, t) in p.masks.iter().zip(&terms) {
                    let a = m.alpha.data.get(i).copied().unwrap_or(0.0);
                    if a <= 0.0 {
                        continue;
                    }
                    if t[6] != 0.0 {
                        let w = smooth(t[MASK_TONE], t[MASK_TONE + 1], l1);
                        delta += a * t[6] * LOCAL_WB_EV * w * w.sqrt();
                    }
                    if t[7] != 0.0 {
                        let b = 1.0 - smooth(t[MASK_TONE + 2], t[MASK_TONE + 3], l1);
                        delta += a * t[7] * LOCAL_WB_EV * b;
                    }
                }
            }
            if l_con != 0.0 {
                delta += l_con * 0.14 * l1.clamp(-6.0, 4.0);
            }
            let cl = clar + l_clar;
            if cl != 0.0
                && let Some(b) = &p.clarity_blur
            {
                let det = (l_pre - b.data[i]).clamp(-2.5, 2.5);
                let mid = (-(base / 3.2).powi(2)).exp();
                delta += cl * 0.85 * det * (0.35 + 0.65 * mid);
            }
            let tx = tex + l_tex;
            // V1–V3 sharpen by boosting the Texture band; V4 has its own pixel-scale band
            let sp_old = if sharpen_v4 { 0.0 } else { l_sharp * 0.6 + sharpen };
            if (tx != 0.0 || sp_old != 0.0)
                && let Some(b) = &p.texture_blur
            {
                let det = l_pre - b.data[i];
                let tame = 1.0 - 0.6 * smooth(0.4, 1.6, det.abs());
                delta += tx * 1.1 * det.clamp(-1.0, 1.0) * tame;
                if sp_old != 0.0 {
                    let m = if sharpen_mask > 0.0 { smooth(sharpen_mask * 0.25, sharpen_mask * 0.25 + 0.15, det.abs()) } else { 1.0 };
                    delta += sp_old * 1.3 * det.clamp(-0.8, 0.8) * m;
                }
            }
            // V4 sharpening (Amount and the mask brush's Sharpness): unsharp mask on the pixel-scale band
            let sp = if sharpen_v4 { (l_sharp * 0.6 + sharpen) * sharpen_fade } else { 0.0 };
            if sp != 0.0
                && let Some(b) = &p.sharpen_blur
            {
                delta += sp * sharpen_term(l_pre - b.data[i], sharpen_limit, sharpen_mask);
            }
            // local Noise: smooth (or, negative, boost) small-amplitude detail, keep edges
            if l_noise != 0.0
                && let Some(b) = &p.texture_blur
            {
                let det = l_pre - b.data[i];
                delta -= l_noise.clamp(-1.0, 1.0) * 0.9 * det * (1.0 - smooth(0.1, 0.5, det.abs()));
            }
            // (V17, a raw under a negative Exposure: bright tones near the clip, by their headroom before the Exposure)
            let lift = fp.negev_lift.as_deref().map_or(0.0, |nl| nl.at(raw));
            if delta != 0.0 {
                let g = delta.exp2();
                c = c.map(|v| v * g);
            }

            // --- calibration (scene linear, before the tone map)
            if fp.calib.is_some() || fp.shadow_tint != 0.0 {
                c = crate::colorops::calibrate(c, fp.calib.as_ref(), fp.shadow_tint);
            }

            // --- tone map on luminance (or per ProPhoto channel), highlight desaturation
            let tone_map = |c: [f32; 3]| {
                let (o, d) = match &fp.tone_per_channel {
                    Some([to, from]) => {
                        let d = mul3(from, near_white(tone_keeping_hue(mul3(to, c), |v| tone.apply(v)), peak));
                        (luminance_2020(d), d)
                    }
                    None => {
                        let yl = luminance_2020(c);
                        let (o, mut d) = tone.colour(c, yl);
                        let k = tone.chroma_scale(o);
                        if k != 1.0 {
                            d = d.map(|v| o + (v - o) * k);
                        }
                        (o, d)
                    }
                };
                // Contrast Mode RGB (issue #839): Contrast and Blacks on each channel of the toned colour
                let (o, d) = match rgb_contrast {
                    Some(rc) => (rc.apply(o), d.map(|v| rc.apply(v))),
                    None => (o, d),
                };
                if fp.top_shoulder {
                    let moved = top_shoulder(d, c, o, peak, |v| tone.apply(v));
                    let (before, after) = (over_range(d, o, peak, fp.hue_clip), over_range(moved, luminance_2020(moved), peak, fp.hue_clip));
                    hold_lightness(before, after, c[0].max(c[1]).max(c[2]))
                } else if fp.tone_per_channel.is_some() {
                    // clipped per channel at the output instead (see below)
                    d
                } else {
                    over_range(d, o, peak, fp.hue_clip)
                }
            };
            let mut d = tone_map(c);
            if lift > 0.0 {
                // (V17's negative-Exposure lift: the lightness of the lifted tone, the colour of the unlifted one)
                d = crate::negev_lift::keep_colour(d, tone_map(c.map(|v| v * lift.exp2())));
            }

            // --- a base curve's post-tone colour map (OkLab chroma gain and hue shift; the same in finish.wgsl)
            if let Some(cm) = tone.colour_map() {
                d = cm.apply(d);
            }

            // --- primaries (the colourist wheels: lift/gamma/gain/offset, balance before the look)
            if let Some(p) = &ops.primaries {
                d = p.apply(d);
            }
            // --- colour
            d = ops.apply(d, l_sat, l_hue);
            // local Point Color: each mask's samples at the mask's opacity
            if !local_points.is_empty() || !local_mixers.is_empty() {
                d = local_point_colors(d, i, &p.masks, local_mixers, local_points);
            }
            if let Some((dir, amt)) = tint_col {
                let lab = lcc_color::perceptual::oklab_from_2020(d);
                d = lcc_color::perceptual::oklab_to_2020([lab[0], lab[1] + dir[0] * 0.08 * amt, lab[2] + dir[1] * 0.08 * amt]);
            }
            d = crate::colorops::local_grade(d, &l_grade);

            // --- Recolor: each mask's main colour takes its target, keeping shading (crate::recolor)
            for (m, t) in p.masks.iter().zip(&terms) {
                if t[MASK_RECOLOR] <= 0.0 {
                    continue;
                }
                let a = m.alpha.data[i];
                if a <= 0.0 {
                    continue;
                }
                let lab = lcc_color::perceptual::oklab_from_2020(d);
                // (the recolor block is the fixed tail of the terms: always in range)
                let out = crate::recolor::apply_terms(lab, &t[MASK_RECOLOR..MASK_RECOLOR + crate::recolor::TERMS], a);
                d = lcc_color::perceptual::oklab_to_2020(out);
            }

            // --- process V10: the Tone Curve in its wide space, before the vignette and the gamut map
            // (with Brightness and Levels before it, in the same order as the older processes run them on output values)
            if let Some(cs) = &fp.curve_space {
                d = cs.apply(d, |mut e| {
                    if let Some(b) = &fp.brightness {
                        e = b.apply(e, hdr);
                    }
                    if let Some(lv) = &fp.levels {
                        e = lv.apply(e, hdr);
                    }
                    if let Some(l) = curves {
                        let e0 = e;
                        e = eval_curves(l, e, true);
                        if fp.refine_sat < 1.0 {
                            e = refine_saturation(e0, e, fp.refine_sat);
                        }
                    }
                    e
                });
            }

            // --- vignette (display linear, post-crop)
            if let Some(v) = vig {
                let u = (vx + x as f32 + 0.5) / vw * 2.0 - 1.0;
                let vv = (vy + y as f32 + 0.5) / vh * 2.0 - 1.0;
                let sx = 1.0 + (aspect - 1.0) * v.aspect_mix;
                let sy = 1.0 + (1.0 / aspect - 1.0) * v.aspect_mix;
                let (ax, ay) = ((u * sx.max(1.0) / sx.max(sy)).abs(), (vv * sy.max(1.0) / sx.max(sy)).abs());
                let dist = (ax.powf(v.power) + ay.powf(v.power)).powf(1.0 / v.power);
                let t = smooth(v.start, v.start + v.width, dist);
                if t > 0.0 {
                    let lum = luminance_2020(d).clamp(0.0, 1.0);
                    if v.style == VignetteStyle::PaintOverlay {
                        // Paint is a flat overlay toward black (negative) or white (positive); Color and
                        // Highlight Priority stay a multiply or a lift, so the style tabs differ once Amount
                        // leaves 0. Adapted from upstream #1261. (finish.wgsl does the same.)
                        let w = v.amount.abs() * t;
                        if v.amount < 0.0 {
                            d = d.map(|c| c * (1.0 - w));
                        } else if hdr {
                            // towards SDR white; never pull HDR highlights down to it
                            d = d.map(|c| c.max(c * (1.0 - w) + w));
                        } else {
                            d = d.map(|c| c * (1.0 - w) + w);
                        }
                    } else if v.amount < 0.0 {
                        let mut f = 1.0 + v.amount * t;
                        if v.style == VignetteStyle::HighlightPriority {
                            f += (1.0 - f) * v.highlights * smooth(0.4, 1.0, lum);
                        }
                        d = d.map(|c| c * f);
                    } else if hdr {
                        // lighten towards SDR white; never pull HDR highlights down to it
                        d = d.map(|c| c + (1.0 - c).max(0.0) * v.amount * t * 0.85);
                    } else {
                        d = d.map(|c| c + (1.0 - c) * v.amount * t * 0.85);
                    }
                }
            }

            // --- process V17's Tone Curve, before the output transform (the same picture in every export space)
            let (brightness_pp, levels_pp) = (fp.brightness.as_ref().filter(|_| fp.levels_pp), fp.levels.as_ref().filter(|_| fp.levels_pp));
            if curves_pp.is_some() || levels_pp.is_some() || brightness_pp.is_some() {
                d = curves_in_prophoto(curves_pp.as_ref(), brightness_pp, levels_pp, d, hdr, fp.refine_sat);
            }

            // --- gamut map to the output space (desaturate towards luminance until in range);
            // soft proofing maps into the proof space first and shows that in the output space
            let mut warn = None;
            let mut r = match &fp.proof {
                Some(pp) if pp.table.is_some() => {
                    let (q, dist) = pp.table.as_ref().map_or((d, 0.0), |t| t.sample(d));
                    if pp.dest_warning && dist > crate::output::PROOF_GAMUT_TOLERANCE {
                        warn = Some(crate::output::PROOF_DEST_WARNING);
                    }
                    mul3(to_out, q)
                }
                Some(pp) => {
                    let q0 = mul3(&pp.to_proof, d);
                    let (q, t) = gamut_map_to(q0, pp.luma, peak);
                    let q = if fp.hue_clip { keep_hue_in_gamut(q0, q, pp.luma, peak) } else { q };
                    if pp.dest_warning && out_of_gamut(q0, t) {
                        warn = Some(crate::output::PROOF_DEST_WARNING);
                    }
                    mul3(&pp.proof_to_out, q)
                }
                // toned per channel: each output channel clipped, as Lightroom Classic shows bright warm light (its
                // red at the top, green and blue as they are) instead of pulling the colour towards its luminance
                None if fp.tone_per_channel.is_some() => mul3(to_out, d).map(|v| v.clamp(0.0, peak)),
                None => mul3(to_out, d),
            };
            let (mapped, t) = gamut_map_to(r, *out_luma, peak);
            if fp.proof.as_ref().is_some_and(|pp| pp.display_warning) && warn.is_none() && out_of_gamut(r, t) {
                warn = Some(crate::output::PROOF_DISPLAY_WARNING);
            }
            r = if fp.hue_clip { keep_hue_in_gamut(r, mapped, *out_luma, peak) } else { mapped };

            // --- encode, curves, grain
            let mut e = if hdr {
                // HDR: the (unbounded) sRGB curve, so values above SDR white encode above 1
                r.map(|v| {
                    if v > 1.0 {
                        linear_to_srgb(v)
                    } else if exact {
                        linear_to_srgb(v.max(0.0))
                    } else {
                        encode_srgb(srgb, v)
                    }
                })
            } else if exact {
                r.map(|v| linear_to_srgb(v.clamp(0.0, 1.0)))
            } else {
                r.map(|v| encode_srgb(srgb, v))
            };
            // --- Brightness: the one call site of the stage (see `crate::brightness`): on the final in-gamut display
            // values, right after the encode and before the Tone Curve
            if let Some(b) = fp.brightness.as_ref().filter(|_| fp.curve_space.is_none() && !fp.levels_pp) {
                e = b.apply(e, hdr);
            }
            // --- Levels: the one call site of the stage (see `crate::levels`): after the gamut map and the encode above, so
            // on the final in-gamut display values, and before the Tone Curve (process V17: with its Tone Curve, above).
            if let Some(lv) = fp.levels.as_ref().filter(|_| fp.curve_space.is_none() && !fp.levels_pp) {
                e = lv.apply(e, hdr);
            }
            if let Some(l) = curves.as_ref().filter(|_| fp.curve_space.is_none()) {
                let e0 = e;
                e = eval_curves(l, e, hdr);
                if fp.refine_sat < 1.0 {
                    e = refine_saturation(e0, e, fp.refine_sat);
                }
            }
            if let Some((k, from_out)) = &split_out {
                e = split_display(k, from_out, to_out, e);
            }
            // --- the masks' local Curves, in mask order, each weighted by its mask (feather, Amount, invert and
            // combined components are all in the alpha)
            for (m, l) in &local_curves {
                let a = m.alpha.data[i];
                if a > 0.0 {
                    let c = eval_curves(l, e, hdr);
                    e = std::array::from_fn(|k| e[k] + (c[k] - e[k]) * a);
                }
            }
            if let Some((amt, cell, rough, seed)) = *grain {
                let n = out_to_norm.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                let (gx, gy) = ((n.x * fp.ow) as f32 / long as f32, (n.y * fp.oh) as f32 / long as f32);
                let sc = fp.px_per_long as f32 / cell;
                let mut g = grain_noise(gx * sc, gy * sc, seed);
                g = g * (1.0 - rough * 0.5) + grain_noise(gx * sc * 2.3, gy * sc * 2.3, seed ^ 0x55) * rough * 0.7;
                let mut lum = 0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2];
                if hdr {
                    lum = lum.clamp(0.0, 1.0);
                }
                let k = amt * g * (0.35 + 2.6 * lum * (1.0 - lum));
                if k.is_finite() {
                    e = e.map(|v| v + k);
                }
            }
            enc.push((e, warn));
        }
        // process V7: clumps of particles over the band (OneSlips, `crate::grain`)
        if let Some(gp) = particles {
            let (mut gx, mut gy) = (Vec::with_capacity(enc.len()), Vec::with_capacity(enc.len()));
            for q in 0..enc.len() {
                let (x, y) = (q % w.max(1), band * BAND + q / w.max(1));
                let n = out_to_norm.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                gx.push((n.x * fp.ow / long) as f32);
                gy.push((n.y * fp.oh / long) as f32);
            }
            let mut es: Vec<[f32; 3]> = enc.iter().map(|q| q.0).collect();
            gp.apply_band(&gx, &gy, w, &mut es);
            for (q, e) in enc.iter_mut().zip(es) {
                if e.iter().all(|v| v.is_finite()) {
                    q.0 = e;
                }
            }
        }
        for (q, (px, (e, warn))) in rows.iter_mut().zip(enc).enumerate() {
            let (x, y) = (q % w.max(1), band * BAND + q / w.max(1));
            let e = match &p_lut {
                Some((l, k)) if hdr => {
                    // the LUT sees SDR values; the part above SDR white is carried over
                    let c = e.map(|v| v.clamp(0.0, 1.0));
                    let m = l.apply(c);
                    [e[0] + (m[0] - c[0]) * k, e[1] + (m[1] - c[1]) * k, e[2] + (m[2] - c[2]) * k]
                }
                Some((l, k)) => {
                    let m = l.apply(e.map(|v| v.clamp(0.0, 1.0)));
                    [e[0] + (m[0] - e[0]) * k, e[1] + (m[1] - e[1]) * k, e[2] + (m[2] - e[2]) * k]
                }
                None => e,
            };
            *px = store(ox.wrapping_add(x), oy.wrapping_add(y), warn.unwrap_or(e));
        }
    });
    out
}

/// The masks' local Color Mixer and Point Color on display-linear Rec.2020 colour `d` of pixel `i`:
/// each mask's mixer, then its samples, at the mask's opacity there (at most 1). `mixers` and
/// `local` are each empty or one entry per mask. A V17 mixer acts on the linear colour (blended by
/// the opacity), a V1–V9 one in OkLCh like the samples.
#[inline]
fn local_point_colors(
    d: [f32; 3],
    i: usize,
    masks: &[crate::masks::Evaluated],
    mixers: &[Option<crate::colorops::Mixer>],
    local: &[Vec<crate::colorops::PointK>],
) -> [f32; 3] {
    use crate::colorops::Mixer;
    use lcc_color::perceptual::{lab_to_lch, lch_to_lab, oklab_from_2020, oklab_to_2020};
    // the colour so far: linear (`d`), or in OkLCh once a sample or a V1–V9 mixer has worked on it
    let (mut d, mut lch): ([f32; 3], Option<[f32; 3]>) = (d, None);
    for (mi, m) in masks.iter().enumerate() {
        let mixer = mixers.get(mi).and_then(Option::as_ref);
        let points: &[crate::colorops::PointK] = local.get(mi).map_or(&[], Vec::as_slice);
        if points.is_empty() && mixer.is_none() {
            continue;
        }
        let a = m.alpha.data.get(i).copied().unwrap_or(0.0).min(1.0);
        if a <= 0.0 {
            continue;
        }
        if let Some(Mixer::Measured(t)) = mixer {
            if let Some(v) = lch.take() {
                d = oklab_to_2020(lch_to_lab(v));
            }
            d = t.apply(d, a);
            if points.is_empty() {
                continue;
            }
        }
        let mut v = lch.unwrap_or_else(|| lab_to_lch(oklab_from_2020(d)));
        if let Some(Mixer::Bands(mk)) = mixer {
            v = mk.apply_scaled(v, a);
        }
        for k in points {
            v = k.apply_scaled(v, a);
        }
        lch = Some(v);
    }
    lch.map_or(d, |v| oklab_to_2020(lch_to_lab(v)))
}

/// A colour needing more desaturation than this (scale < `GAMUT_WARN`) to fit is out of gamut for
/// the gamut warnings (tolerates rounding at the gamut boundary).
const GAMUT_WARN: f32 = 0.995;

/// For the gamut warnings: `r` needed desaturating by `t` to fit, and isn't simply a neutral
/// beyond white or below black (that's clipping, which the clipping warnings show).
#[inline]
fn out_of_gamut(r: [f32; 3], t: f32) -> bool {
    let (lo, hi) = (r[0].min(r[1]).min(r[2]), r[0].max(r[1]).max(r[2]));
    t < GAMUT_WARN && (hi - lo) > 0.02 * hi.abs().max(1e-3) && hi - lo > 1e-3 && (lo < -1e-3 || (hi > 1.0 && lo < 1.0))
}

/// Inverse of a 3×3 matrix (`None` when it is singular or not finite).
pub fn inv3(m: &[[f32; 3]; 3]) -> Option<[[f32; 3]; 3]> {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let co = [e * i - f * h, f * g - d * i, d * h - e * g];
    let det = a * co[0] + b * co[1] + c * co[2];
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let r = [
        [co[0] / det, (c * h - b * i) / det, (b * f - c * e) / det],
        [co[1] / det, (a * i - c * g) / det, (c * d - a * f) / det],
        [co[2] / det, (b * g - a * h) / det, (a * e - b * d) / det],
    ];
    r.as_flattened().iter().all(|v| v.is_finite()).then_some(r)
}

/// The sRGB curve, odd and unbounded (curved values may leave 0..1).
#[inline]
fn srgb_dec_odd(v: f32) -> f32 {
    lcc_color::transfer::srgb_to_linear(v.abs()).copysign(v)
}
#[inline]
fn srgb_enc_odd(v: f32) -> f32 {
    linear_to_srgb(v.abs()).copysign(v)
}

/// Process V17 Split Toning on a curved, sRGB-encoded colour `e` in the output primaries: its OkLab offset at the
/// colour's own lightness (`from_out` / `to_out`: output ↔ linear Rec.2020). The GPU mirrors it in `finish.wgsl`.
pub fn split_display(k: &crate::split_v9::SplitK, from_out: &[[f32; 3]; 3], to_out: &[[f32; 3]; 3], e: [f32; 3]) -> [f32; 3] {
    use lcc_color::perceptual::{oklab_from_2020, oklab_to_2020};
    let lab = oklab_from_2020(mul3(from_out, e.map(srgb_dec_odd)));
    let o = k.offset(lab[0]);
    let r = mul3(to_out, oklab_to_2020([lab[0] + o[0], lab[1] + o[1], lab[2] + o[2]])).map(srgb_enc_odd);
    if r.iter().all(|v| v.is_finite()) { r } else { e }
}

/// [`mul3`] for tests in other modules.
#[cfg(test)]
pub(crate) fn mul3_pub(m: &[[f32; 3]; 3], d: [f32; 3]) -> [f32; 3] {
    mul3(m, d)
}

#[inline]
fn mul3(m: &[[f32; 3]; 3], d: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * d[0] + m[0][1] * d[1] + m[0][2] * d[2],
        m[1][0] * d[0] + m[1][1] * d[1] + m[1][2] * d[2],
        m[2][0] * d[0] + m[2][1] * d[1] + m[2][2] * d[2],
    ]
}

/// Desaturate linear `r` towards its luminance (weights `luma`) until every channel is in 0..1;
/// returns the mapped colour and the chroma scale used (1 = already in gamut).
#[inline]
pub fn gamut_map(r: [f32; 3], luma: [f32; 3]) -> ([f32; 3], f32) {
    gamut_map_to(r, luma, 1.0)
}

/// [`gamut_map`] into `0..peak` (an HDR render's range; `peak` = 1 is [`gamut_map`]).
#[inline]
pub fn gamut_map_to(r: [f32; 3], luma: [f32; 3], peak: f32) -> ([f32; 3], f32) {
    let yy = (luma[0] * r[0] + luma[1] * r[1] + luma[2] * r[2]).clamp(0.0, peak);
    let mut t = 1.0f32;
    for c in r {
        if c < 0.0 {
            t = t.min(yy / (yy - c).max(1e-9));
        } else if c > peak {
            t = t.min((peak - yy) / (c - yy).max(1e-9));
        }
    }
    if t < 1.0 { (r.map(|c| yy + (c - yy) * t), t) } else { (r, 1.0) }
}

/// Where [`top_shoulder`] acts: from nothing to full as the brightest channel after the tone map
/// goes from the first to the second (relative to the peak), as the colour's luminance goes from
/// the third to the fourth (relative to the peak), and as its brightest scene channel goes from
/// the fifth to the sixth, which keeps it off colours well below the sensor's white. Fitted to Lightroom Classic exports of the user's own charts
/// (1,704 patches, chroma by brightness; lightness held within about 0.5 L*). Mirrored in `finish.wgsl`.
pub const TOP_SHOULDER: [f32; 6] = [0.7, 1.5, 0.6, 1.0, 0.9, 1.4];

/// Process V17's bright colours: `d` (scene colour `c` tone mapped on its luminance `o`, ratios kept)
/// moved toward `c` tone mapped per channel, as far as [`TOP_SHOULDER`] says. Per channel, the
/// curve's shoulder compresses the brightest channel more than the others, so a bright colour
/// keeps its saturation at about its brightness; on luminance alone its brightest channel went
/// over white and the over-range step faded it to white (yellows and reds near white lost two
/// thirds of their chroma against Lightroom Classic's). Greys and darker colours are unchanged.
#[inline]
pub fn top_shoulder(d: [f32; 3], c: [f32; 3], o: f32, peak: f32, tone: impl Fn(f32) -> f32) -> [f32; 3] {
    let hi = d[0].max(d[1]).max(d[2]);
    if !peak.is_finite() || peak <= 0.0 || !hi.is_finite() || !o.is_finite() {
        return d;
    }
    let [k0, k1, o0, o1, s0, s1] = TOP_SHOULDER;
    let b = smooth(k0 * peak, k1 * peak, hi) * smooth(o0 * peak, o1 * peak, o) * smooth(s0, s1, c[0].max(c[1]).max(c[2]));
    if b <= 0.0 {
        return d;
    }
    let pc = c.map(|v| tone(v.max(0.0)));
    [d[0] + (pc[0] - d[0]) * b, d[1] + (pc[1] - d[1]) * b, d[2] + (pc[2] - d[2]) * b]
}

/// How much of a colour's luminance [`top_shoulder`] may take, against the render without it: nothing at the
/// scene's brightest channel `[1]`, the share `[0]` from `[2]`. Slow enough that the render's own rise along an
/// exposure ramp covers it, so lightness can't fall as the input rises. Fitted on a saturated red's ramp against
/// Lightroom Classic exports (L* at the top of the ramp 90.2, against 90.0). Mirrored in `finish.wgsl`.
pub const TOP_SHOULDER_HOLD: [f32; 3] = [0.12, 0.9, 1.8];

/// `after` (a colour through [`top_shoulder`] and the over-range step) with the lightness it may not lose back from
/// `before` (the same colour without the shoulder): per channel a saturated colour is darker than on luminance, and
/// where the shoulder came in over a short stretch of an exposure ramp the brighter side rendered darker.
#[inline]
pub fn hold_lightness(before: [f32; 3], after: [f32; 3], scene_top: f32) -> [f32; 3] {
    let [share, s0, s1] = TOP_SHOULDER_HOLD;
    let (kept, got) = (luminance_2020(before), luminance_2020(after));
    let floor = kept * (1.0 - share * smooth(s0, s1, scene_top));
    let below = got < floor && floor.is_finite();
    if !below {
        return after;
    }
    let a = ((floor - got) / (kept - got).max(1e-6)).clamp(0.0, 1.0);
    [after[0] + (before[0] - after[0]) * a, after[1] + (before[1] - after[1]) * a, after[2] + (before[2] - after[2]) * a]
}

/// A colour's channels brought to `peak` at most, toward its luminance `o`.
#[inline]
/// `p` (linear ProPhoto) through `tone` with its hue kept: the brightest and darkest channel take the curve, the middle
/// one keeps its place between them. On each channel alone, the middle one of bright warm light (green) rose to white
/// with red: on Lightroom Classic exports of our R5 C frames under a profile without a tone curve, warm light within a
/// stop of clip showed L* 98–99 and C* 4–16 where Lightroom shows 80–94 and 22–64 (with the output clipped per channel,
/// now within 1–4 L*, C* matched up to 45; above, 68–78 against 55–64).
pub(crate) fn tone_keeping_hue(p: [f32; 3], tone: impl Fn(f32) -> f32) -> [f32; 3] {
    let p = p.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
    let mut t = p.map(&tone);
    let hi = if p[0] >= p[1] && p[0] >= p[2] {
        0
    } else if p[1] >= p[2] {
        1
    } else {
        2
    };
    let lo = if p[0] < p[1] && p[0] < p[2] {
        0
    } else if p[1] < p[2] {
        1
    } else {
        2
    };
    if hi == lo {
        return t;
    }
    let mid = 3 - hi - lo;
    let (Some(&a), Some(&b), Some(&m)) = (p.get(lo), p.get(hi), p.get(mid)) else { return t };
    let (Some(&ta), Some(&tb)) = (t.get(lo), t.get(hi)) else { return t };
    if b > a {
        let share = ((m - a) / (b - a)).clamp(0.0, 1.0);
        if let Some(v) = t.get_mut(mid) {
            *v = ta + (tb - ta) * share;
        }
    }
    t
}

/// [`near_white`]: the largest pull, the brightest toned channel (relative to the peak) over which it comes in, and
/// the colour's luminance as a share of that channel over which it comes in. Fitted on Lightroom Classic exports with
/// the same matrix profile: 16 R5 C chart frames under amber, red, warm and magenta light (two bodies) and 92 real
/// frames (one body), pixel pairs against our render.
pub const NEAR_WHITE: [f32; 5] = [0.035, 0.8, 1.0, 0.28, 0.4];
/// [`near_white`] spares magenta-led colours by their blue over green (stops, toned linear ProPhoto): none of them at
/// `.0`, all at `.1`. The luminance gate let a bright magenta-red through (round24's magenta chart at +3.35 EV, patch
/// 18: luminance 0.40 of its red, blue 2.2 stops over green), which Lightroom Classic keeps more saturated (C* 118; the
/// pull left ours at 108). The pull also put its green on sRGB's edge, where noise came out as pale specks through the
/// per-channel output clip (78 % of its pixels under sRGB green 0 and 22 % over, Lightroom's all under); spared, it
/// comes out at C* 114 with all of them under. Its pixels' own blue over green runs from 2.0 stops (1 %) up, so the
/// whole spare lies under that: ending it at 2.1 left 0.2 % of them pulled into pale specks, at 1.9 0.04 %. A
/// magenta-red near white with blue 1.5 stops over green, paler in Lightroom than ours, keeps the pull (frame 4941 at
/// +1.33 EV, patch 13); warm and red light have blue under green or about it.
pub const NEAR_WHITE_MAGENTA: [f32; 2] = [1.6, 1.9];

/// ProPhoto's luminance weights (D50 Y of its primaries).
const PROPHOTO_Y: [f32; 3] = [0.288_040_2, 0.711_874_1, 0.000_085_7];

/// A colour toned per channel in linear ProPhoto (`p`, after [`tone_keeping_hue`]) pulled toward its own brightest
/// channel as that channel nears white: Lightroom Classic lifts the other two there (lighter and a little less
/// saturated, hue kept), where ours stayed up to 8 C* more saturated and 2 L* darker. Colours below
/// [`NEAR_WHITE`]'s start are unchanged, and so are colours whose luminance is small for their brightest channel
/// (blue- and magenta-led) or whose blue lies well over green ([`NEAR_WHITE_MAGENTA`]): Lightroom keeps those as
/// saturated as ours or more.
#[inline]
pub(crate) fn near_white(p: [f32; 3], peak: f32) -> [f32; 3] {
    let hi = p[0].max(p[1]).max(p[2]);
    if !p.iter().all(|v| v.is_finite()) || !peak.is_finite() || peak <= 0.0 || hi <= 0.0 {
        return p;
    }
    let [a, k0, k1, y0, y1] = NEAR_WHITE;
    let [m0, m1] = NEAR_WHITE_MAGENTA;
    let y = PROPHOTO_Y[0] * p[0] + PROPHOTO_Y[1] * p[1] + PROPHOTO_Y[2] * p[2];
    let magenta = smooth(m0, m1, (p[2].max(1e-9) / p[1].max(1e-9)).log2());
    let t = a * smooth(k0 * peak, k1 * peak, hi) * smooth(y0, y1, y / hi) * (1.0 - magenta);
    if t <= 0.0 {
        return p;
    }
    let top = hi.min(peak);
    p.map(|v| v + (top - v) * t)
}

fn over_range(d: [f32; 3], o: f32, peak: f32, hue_clip: bool) -> [f32; 3] {
    let mx = d[0].max(d[1]).max(d[2]);
    if mx <= peak {
        return d;
    }
    let t = ((mx - peak) / (mx - o).max(1e-6)).clamp(0.0, 1.0);
    let grey = d.map(|v| v + (o - v) * t);
    if hue_clip { keep_hue(d, grey, o, peak) } else { grey }
}

/// Luminance (relative to the peak) from which an over-range colour fades from keeping its hue
/// ([`hue_clip`]) to moving toward its luminance as before V5, reached at the peak: a colour that is
/// nearly white overall (a blown sky) still goes white, as a camera's per-channel curve takes it.
pub const HUE_FADE_FROM: f32 = 0.35;
/// Stops by which the brightest channel exceeds the peak over which an over-range colour fades
/// toward its luminance whatever its hue: a colour just over white keeps its hue, one half a stop
/// over has gone white, gradually (no hard edge along an exposure ramp of a saturated colour). This
/// brightest-channel key does most of the fading: the luminance one alone left dark-luminance hues
/// (blue, violet, magenta) purple up to two stops over while warm hues of the same brightest channel
/// had gone white.
pub const HUE_FADE_EV: f32 = 0.5;

/// How far an over-range colour whose brightest channel is `hi` (and luminance `y`) has faded from
/// [`hue_clip`] to the pre-V5 mapping (0 = hue kept, 1 = moved toward its luminance).
#[inline]
fn hue_fade(y: f32, hi: f32, peak: f32) -> f32 {
    let over = if hi > peak && peak > 0.0 { (hi / peak).log2() } else { 0.0 };
    smooth(0.0, HUE_FADE_EV, over).max(smooth(HUE_FADE_FROM * peak, peak, y))
}

/// Process V5's over-range colour after the tone map: `hue_clip(d)` for a colour of luminance `o`
/// well below white and just over it, fading to `grey` (moved toward its luminance, V1–V4).
#[inline]
fn keep_hue(d: [f32; 3], grey: [f32; 3], o: f32, peak: f32) -> [f32; 3] {
    let kept = hue_clip(d, peak);
    let w = hue_fade(o, d[0].max(d[1]).max(d[2]), peak);
    [kept[0] + (grey[0] - kept[0]) * w, kept[1] + (grey[1] - kept[1]) * w, kept[2] + (grey[2] - kept[2]) * w]
}

/// [`keep_hue`] for the output's gamut mapping: `r` limited to `peak` with its hue and negative
/// channels lifted toward its luminance, fading to `mapped` ([`gamut_map_to`]'s result).
#[inline]
fn keep_hue_in_gamut(r: [f32; 3], mapped: [f32; 3], luma: [f32; 3], peak: f32) -> [f32; 3] {
    let kept = lift_negatives(hue_clip(r, peak), luma, peak);
    let y = luma[0] * r[0] + luma[1] * r[1] + luma[2] * r[2];
    let w = hue_fade(y, r[0].max(r[1]).max(r[2]), peak);
    [kept[0] + (mapped[0] - kept[0]) * w, kept[1] + (mapped[1] - kept[1]) * w, kept[2] + (mapped[2] - kept[2]) * w]
}

/// `c` with no channel above `peak`, hue and saturation kept (process V5): the brightest channel
/// becomes `peak`, the darkest stays (unless it is above `peak` too: then white) and the middle one
/// keeps its place between them. A colour in range, or a non-finite one, is unchanged.
#[inline]
pub fn hue_clip(c: [f32; 3], peak: f32) -> [f32; 3] {
    let hi = c[0].max(c[1]).max(c[2]);
    if hi.is_nan() || hi <= peak || !peak.is_finite() {
        return c;
    }
    let lo = c[0].min(c[1]).min(c[2]);
    if lo >= peak || !lo.is_finite() {
        return [peak; 3];
    }
    let k = (peak - lo) / (hi - lo);
    c.map(|v| lo + (v - lo) * k)
}

/// [`gamut_map_to`] for negative channels only (after [`hue_clip`] took the ones above `peak`):
/// `r` desaturated towards its luminance (clamped to `0..peak`) until no channel is below 0.
#[inline]
fn lift_negatives(r: [f32; 3], luma: [f32; 3], peak: f32) -> [f32; 3] {
    let yy = (luma[0] * r[0] + luma[1] * r[1] + luma[2] * r[2]).clamp(0.0, peak);
    let t = r.iter().filter(|c| **c < 0.0).fold(1.0f32, |t, c| t.min(yy / (yy - c).max(1e-9)));
    if t < 1.0 { r.map(|c| yy + (c - yy) * t) } else { r }
}

/// Local Defringe weight of a scene-linear colour `c` whose log luminance differs by `det` from
/// its fine blur: high on strong edges with a purple or green cast.
#[inline]
pub fn defringe_weight(c: [f32; 3], det: f32) -> f32 {
    let y = luminance_2020(c).max(1e-6);
    let purple = (c[0].min(c[2]) - c[1]) / y;
    let green = (c[1] - c[0].max(c[2])) / y;
    smooth(0.04, 0.3, det.abs()) * smooth(0.02, 0.2, purple).max(smooth(0.02, 0.2, green))
}

/// Refine Saturation: scale the curved colour's chroma (around its luma, encoded values) so its
/// saturation (chroma / luma) moves from the curve's towards the pre-curve one: the ratio is
/// `(s_curve / s_before)^refine`, so 1 keeps the curve, 0 restores the original saturation.
#[inline]
pub fn refine_saturation(before: [f32; 3], after: [f32; 3], refine: f32) -> [f32; 3] {
    let luma = |e: [f32; 3]| 0.2126 * e[0] + 0.7152 * e[1] + 0.0722 * e[2];
    let chroma = |e: [f32; 3]| e[0].max(e[1]).max(e[2]) - e[0].min(e[1]).min(e[2]);
    let (y0, y1) = (luma(before), luma(after));
    let s0 = chroma(before) / y0.max(1e-4);
    let s1 = chroma(after) / y1.max(1e-4);
    if s1 <= 1e-6 || s0 <= 1e-6 {
        return after;
    }
    let k = (s0 / s1).powf(1.0 - refine).clamp(0.0, 4.0);
    after.map(|v| y1 + (v - y1) * k)
}

pub const SRGB_LUT_N: usize = 4096;

/// Linear → sRGB-encoded table (`SRGB_LUT_N + 1` entries over 0..1), interpolated linearly.
pub fn srgb_lut() -> &'static [f32; SRGB_LUT_N + 1] {
    static LUT: std::sync::OnceLock<Box<[f32; SRGB_LUT_N + 1]>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = Box::new([0.0f32; SRGB_LUT_N + 1]);
        for (i, v) in t.iter_mut().enumerate() {
            *v = linear_to_srgb(i as f32 / SRGB_LUT_N as f32);
        }
        t
    })
}

/// Linear → sRGB-encoded (clamped to 0..1) by an interpolated table: within 2e-5 of the exact
/// curve (≪ one 8-bit or 10-bit step), several times faster than `powf`.
#[inline]
fn encode_srgb(lut: &[f32; SRGB_LUT_N + 1], v: f32) -> f32 {
    let f = v.clamp(0.0, 1.0) * SRGB_LUT_N as f32;
    let i = (f as usize).min(SRGB_LUT_N - 1);
    let t = f - i as f32;
    lut[i] + (lut[i + 1] - lut[i]) * t
}

/// The 8×8 ordered (Bayer) dither matrix: every threshold 0–63 once, each spread as far as possible
/// from its neighbours.
#[rustfmt::skip]
const BAYER_8X8: [u8; 64] = [
     0, 32,  8, 40,  2, 34, 10, 42,
    48, 16, 56, 24, 50, 18, 58, 26,
    12, 44,  4, 36, 14, 46,  6, 38,
    60, 28, 52, 20, 62, 30, 54, 22,
     3, 35, 11, 43,  1, 33,  9, 41,
    51, 19, 59, 27, 49, 17, 57, 25,
    15, 47,  7, 39, 13, 45,  5, 37,
    63, 31, 55, 23, 61, 29, 53, 21,
];

/// The ordered-dither offset (0 to 1, exclusive) added before truncating to 8 bits at output pixel
/// (`x`, `y`): its mean is a half, so on average a level rounds as without dither.
#[inline]
pub(crate) fn bayer_dither_offset(x: usize, y: usize) -> f32 {
    let t = BAYER_8X8.get((y & 7) * 8 + (x & 7)).copied().unwrap_or(32);
    (f32::from(t) + 0.5) / 64.0
}

/// `v` (already sRGB-encoded) to 8 bits, adding `dither` (0 to 1; a half rounds) before truncating.
/// Values within a tenth of a level of white stay white, so dithering never darkens it.
#[inline]
fn enc(v: f32, dither: f32) -> u8 {
    let y = v.clamp(0.0, 1.0) * 255.0;
    if y >= 254.9 { 255 } else { (y + dither).clamp(0.0, 255.0) as u8 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Process V17 tones a raw under a profile without a tone curve on each ProPhoto channel (SDR only); every other
    /// process, source and curve keeps the tone on luminance. A grey comes out the same either way.
    #[test]
    fn v9_tones_lightrooms_base_curve_per_prophoto_channel() {
        let knots = std::array::from_fn(|i| {
            let x = 0.002 * 1.25f32.powi(i as i32);
            [x, 1.0 - (-2.0 * x).exp()]
        });
        let plain = crate::tone::CameraTone::new(knots).unwrap();
        let raw = SourceInfo { raw: true, camera_tone: Some(plain.under_default_curve()), ..Default::default() };
        let v9 = DevelopSettings::default();
        assert!(v9.process.process() >= Process::V17);
        let [to, from] = tone_per_channel(&v9, &raw, 1.0).expect("V9 raw under a profile without a curve");
        let v8 = DevelopSettings { process: Process::V8.version(), ..DevelopSettings::default() };
        assert!(tone_per_channel(&v8, &raw, 1.0).is_none(), "V8 unchanged");
        assert!(tone_per_channel(&v9, &raw, 4.0).is_none(), "HDR keeps the tone on luminance");
        assert!(tone_per_channel(&v9, &SourceInfo { camera_tone: Some(plain), ..raw.clone() }, 1.0).is_none(), "a profile's own curve");
        assert!(
            tone_per_channel(&v9, &SourceInfo { camera_tone: None, ..raw.clone() }, 1.0).is_none(),
            "a raw without a camera tone: base curve on luminance"
        );
        assert!(tone_per_channel(&v9, &SourceInfo { raw: false, ..raw.clone() }, 1.0).is_none(), "a JPEG");
        // white stays neutral through ProPhoto, so a grey's tone is the luminance tone
        let tone = base_tone(&v9, &raw, 1.0);
        for g in [0.01f32, 0.18, 0.7] {
            let d = mul3(&from, mul3(&to, [g; 3]).map(|v| tone.apply(v)));
            for v in d {
                assert!((v - tone.apply(g)).abs() < 1e-4, "{g}: {d:?} vs {}", tone.apply(g));
            }
        }
        // a saturated colour keeps its hue's order of channels and stays in range
        let d = mul3(&from, mul3(&to, [0.05f32, 0.2, 0.03]).map(|v| tone.apply(v.max(0.0))));
        assert!(d[1] > d[0] && d[0] > d[2] && d.iter().all(|v| v.is_finite() && *v <= 1.0), "{d:?}");
    }

    /// Process V17 draws a raw without a camera tone (a float or merged DNG, a DNG whose profile has no curve, a body
    /// without a fitted look) with Lightroom Classic's base tone, as it does a camera tone kept under a profile without
    /// a curve: mid grey near LrC's display 0.45 (L* ≈ 73, measured on the hdr1 float DNG ramp), not the generic
    /// roll-off's 0.19. V8 keeps the roll-off, a JPEG keeps its display tone.
    #[test]
    fn v9_raw_without_a_camera_tone_takes_lightrooms_base_tone() {
        let dng = SourceInfo { raw: true, camera_tone: None, ..Default::default() };
        let v9 = DevelopSettings::default();
        assert!(v9.process.process() >= Process::V17);
        let g = crate::tone::GREY;
        let lrc = crate::tone::lrc_base(g);
        let tone = base_tone(&v9, &dng, 1.0);
        assert!((tone.apply(g) - lrc).abs() < 2e-3, "V9 grey {} vs base tone {lrc}", tone.apply(g));
        assert!((0.40..0.50).contains(&tone.apply(g)), "LrC's float DNG grey is about 0.45: {}", tone.apply(g));
        // the same tone as a camera tone kept under a profile without a curve
        let knots = std::array::from_fn(|i| {
            let x = 0.002 * 1.25f32.powi(i as i32);
            [x, 1.0 - (-2.0 * x).exp()]
        });
        let kept = SourceInfo { camera_tone: Some(crate::tone::CameraTone::new(knots).unwrap().under_default_curve()), ..dng.clone() };
        let with_sliders = DevelopSettings { light: lcc_develop::Light { contrast: 30.0, blacks: -20.0, ..Default::default() }, ..v9.clone() };
        for s in [&v9, &with_sliders] {
            let (a, b) = (base_tone(s, &dng, 1.0), base_tone(s, &kept, 1.0));
            for y in [0.002f32, 0.05, 0.18, 0.7, 3.0] {
                assert!((a.apply(y) - b.apply(y)).abs() < 1e-6, "{y}: {} vs {}", a.apply(y), b.apply(y));
            }
        }
        // V8 and a JPEG are unchanged
        let v8 = DevelopSettings { process: Process::V8.version(), ..DevelopSettings::default() };
        let rolloff = crate::tone::ToneMap::rolloff_hdr(0.0, 0.0, 0.0, 1.0);
        assert!((base_tone(&v8, &dng, 1.0).apply(g) - rolloff.apply(g)).abs() < 1e-6, "V8 keeps the roll-off");
        assert!(rolloff.apply(g) < 0.3, "the roll-off's grey is far darker: {}", rolloff.apply(g));
        let jpeg = SourceInfo { raw: false, ..dng };
        assert!((base_tone(&v9, &jpeg, 1.0).apply(g) - lrc).abs() > 0.05, "a JPEG keeps its display tone");
    }

    #[test]
    fn near_white_lifts_the_other_channels_of_a_colour_near_white_only() {
        // below the start: unchanged
        assert_eq!(near_white([0.7, 0.3, 0.05], 1.0), [0.7, 0.3, 0.05]);
        // at white: the other two pulled toward the brightest by the full share, the brightest kept
        let [a, ..] = NEAR_WHITE;
        let r = near_white([1.0, 0.4, 0.1], 1.0);
        assert!((r[0] - 1.0).abs() < 1e-6 && (r[1] - (0.4 + 0.6 * a)).abs() < 1e-6 && (r[2] - (0.1 + 0.9 * a)).abs() < 1e-6);
        // over white: toward the peak, never above the brightest
        let r = near_white([1.4, 0.5, 0.2], 1.0);
        assert!(r[1] > 0.5 && r[1] < 1.0 && r[0] < 1.4);
        assert_eq!(near_white([f32::NAN, 0.1, 0.2], 1.0)[1], 0.1);
        // blue-led (little luminance for its brightest channel): unchanged
        assert_eq!(near_white([0.3, 0.05, 1.0], 1.0), [0.3, 0.05, 1.0]);
        // a raised peak moves the start with it
        assert_eq!(near_white([1.0, 0.4, 0.1], 2.0), [1.0, 0.4, 0.1]);
    }

    #[test]
    fn near_white_spares_magenta_and_blue_led_colours() {
        // the pull on a warm colour at white, against magenta at the same brightest channel
        let pull = |p: [f32; 3]| near_white(p, 1.0)[1] - p[1];
        let warm = pull([1.0, 0.5, 0.0]);
        assert!((warm - 0.5 * NEAR_WHITE[0]).abs() < 1e-6, "{warm}");
        // red-led magenta: luminance just over the gate's start, a sliver of the pull at most
        let magenta = pull([1.0, 0.0, 0.6]);
        assert!((0.0..0.05 * warm).contains(&magenta), "{magenta} vs {warm}");
        // blue-led magenta and purple: under the gate, unchanged
        for p in [[0.8, 0.0, 1.0], [0.5, 0.05, 1.0], [0.6, 0.1, 1.2]] {
            assert_eq!(near_white(p, 1.0), p);
        }
        // a bright magenta-red whose luminance passes the gate (0.40 of its red) but whose blue lies 2.2 stops over its
        // green: unchanged (round24's patch 18, which Lightroom Classic keeps more saturated); one with blue 1.5 stops over
        // green (paler in Lightroom) and red light with blue under green take the pull
        assert_eq!(near_white([1.0, 0.15, 0.69], 1.0), [1.0, 0.15, 0.69]);
        assert!(pull([1.0, 0.14, 0.39]) > 0.3 * NEAR_WHITE[0], "{}", pull([1.0, 0.14, 0.39]));
        assert!(pull([1.0, 0.15, 0.1]) > 0.5 * NEAR_WHITE[0], "{}", pull([1.0, 0.15, 0.1]));
    }

    /// The brightest and darkest channel take the curve and the middle one keeps its place between them: on each
    /// channel alone, the green of bright warm light rose to white with its red.
    #[test]
    fn tone_keeping_hue_keeps_the_middle_channels_place() {
        let tone = |v: f32| 1.0 - (-2.0 * v).exp();
        let p = [2.0f32, 0.9, 0.2];
        let t = tone_keeping_hue(p, tone);
        assert_eq!((t[0], t[2]), (tone(2.0), tone(0.2)));
        let want = tone(0.2) + (tone(2.0) - tone(0.2)) * (0.7 / 1.8);
        assert!((t[1] - want).abs() < 1e-6 && t[1] < tone(0.9) - 0.1, "{t:?}");
        // a grey, two equal channels and any order of channels
        assert_eq!(tone_keeping_hue([0.4; 3], tone), [tone(0.4); 3]);
        assert_eq!(tone_keeping_hue([0.9, 0.9, 0.1], tone), [tone(0.9), tone(0.9), tone(0.1)]);
        let r = tone_keeping_hue([0.2, 0.9, 2.0], tone);
        assert!((r[1] - want).abs() < 1e-6 && r[0] == tone(0.2) && r[2] == tone(2.0), "{r:?}");
        assert!(tone_keeping_hue([f32::NAN, -1.0, f32::INFINITY], tone).iter().all(|v| v.is_finite()));
    }

    /// Bright warm light in a V17 render under a profile without a tone curve stays coloured: red at the top, green and
    /// blue well below it, where the tone on each channel and the pull towards luminance made it nearly white. V8
    /// renders it exactly as before.
    #[test]
    fn v9_bright_warm_light_keeps_its_colour_and_v8_is_unchanged() {
        let knots = std::array::from_fn(|i| {
            let x = 0.002 * 1.25f32.powi(i as i32);
            [x, 1.0 - (-2.0 * x).exp()]
        });
        let curve = crate::tone::CameraTone::new(knots).unwrap().under_default_curve();
        let info = SourceInfo { raw: true, relative_wb: true, camera_tone: Some(curve), ..Default::default() };
        let src = lcc_raster::Rgb32f::filled(8, 8, [2.4, 0.9, 0.18]);
        let at = |s: &DevelopSettings| crate::render(&src, &info, s, &crate::RenderRequest::fit(8, 8)).image.get(4, 4);
        let v9 = at(&DevelopSettings::default());
        // before: [255, 249, 236]
        assert!(v9[0] == 255 && v9[1] < 225 && v9[2] < v9[1] - 15, "V9 {v9:?}");
        let v8 = at(&DevelopSettings { process: Process::V8.version(), ..DevelopSettings::default() });
        assert_eq!(v8, [255, 242, 239, 255], "V8 render pinned");
    }

    fn hue_term(a: &LocalAdjustments) -> f32 {
        let zero = mask_terms(&LocalAdjustments::default());
        // the one term the Hue moves
        let probe = mask_terms(&LocalAdjustments { hue: 90.0, ..Default::default() });
        let k = (0..MASK_TERMS).find(|&k| probe[k] != zero[k]).unwrap();
        mask_terms(a)[k]
    }

    #[test]
    fn a_legacy_mask_hue_renders_at_the_same_angle_as_before() {
        for old in [-100.0, -37.0, -1.0, 0.0, 12.5, 50.0, 100.0] {
            let a: LocalAdjustments = serde_json::from_value(serde_json::json!({ "hue": old })).unwrap();
            let before = (old / 100.0) as f32 * 0.6;
            assert!((hue_term(&a) - before).abs() < 1e-6, "{old}: {} vs {before}", hue_term(&a));
        }
    }

    #[test]
    fn the_mask_hue_reaches_half_a_turn_and_hostile_values_stay_finite() {
        let full = hue_term(&LocalAdjustments { hue: 180.0, ..Default::default() });
        assert!((full - std::f32::consts::PI).abs() < 1e-5);
        for bad in [f64::NAN, f64::INFINITY, -1e300] {
            let t = hue_term(&LocalAdjustments { hue: bad, ..Default::default() });
            assert!(t.is_finite() && t.abs() <= std::f32::consts::PI + 1e-5, "{bad}: {t}");
        }
    }

    #[test]
    fn grain_noise_is_finite_for_degenerate_coordinates() {
        for (x, y) in [(f32::NAN, 1.0), (1.0, f32::INFINITY), (f32::NEG_INFINITY, f32::NAN)] {
            assert_eq!(grain_noise(x, y, 7), 0.0);
        }
    }

    #[test]
    fn srgb_table_matches_the_exact_curve() {
        let lut = srgb_lut();
        let mut worst = 0.0f32;
        for i in 0..=200_000 {
            // dense near black, where the curve bends most
            let v = (i as f32 / 200_000.0).powi(3);
            worst = worst.max((encode_srgb(lut, v) - linear_to_srgb(v)).abs());
        }
        assert!(worst < 2e-5, "{worst}");
        assert_eq!(encode_srgb(lut, -1.0), 0.0);
        assert!((encode_srgb(lut, 2.0) - 1.0).abs() < 1e-6);
    }
    #[test]
    fn hold_lightness_gives_back_only_what_the_shoulder_may_not_take() {
        let before = [1.0, 0.8, 0.8];
        let dark = [1.0, 0.2, 0.1];
        // below the scene gate nothing may go, and from its top the share may
        let lum = luminance_2020;
        assert!((lum(hold_lightness(before, dark, 0.5)) - lum(before)).abs() < 1e-5);
        let held = hold_lightness(before, dark, 3.0);
        assert!((lum(held) - lum(before) * (1.0 - TOP_SHOULDER_HOLD[0])).abs() < 1e-5, "{held:?}");
        // a colour that kept its lightness is left as the shoulder made it
        let close = [1.0, 0.75, 0.82];
        assert_eq!(hold_lightness(before, close, 3.0), close);
        // bad input does not spread
        assert_eq!(hold_lightness([f32::NAN; 3], dark, 3.0), dark);
        assert!(hold_lightness(before, dark, f32::NAN).iter().all(|v| v.is_finite()));
    }

    #[test]
    fn top_shoulder_moves_only_bright_colours_and_survives_bad_input() {
        let tone = |v: f32| v / (1.0 + v) * 2.0;
        // a grey: per channel and on luminance agree, unchanged
        let t = tone(0.9);
        let g = top_shoulder([t; 3], [0.9; 3], t, 1.0, tone);
        assert!(g.iter().all(|v| (v - t).abs() < 1e-6), "{g:?}");
        // a dark colour: untouched
        assert_eq!(top_shoulder([0.5, 0.3, 0.1], [0.4, 0.2, 0.05], 0.3, 1.0, tone), [0.5, 0.3, 0.1]);
        // a bright one moves toward the per-channel curve
        let (d, c) = ([1.4, 0.9, 0.2], [2.0, 0.8, 0.12]);
        let pc = c.map(tone);
        let got = top_shoulder(d, c, 0.95, 1.0, tone);
        assert!((0..3).all(|i| (got[i] - d[i]) * (pc[i] - d[i]) >= 0.0 && (got[i] - d[i]).abs() <= (pc[i] - d[i]).abs() + 1e-6), "{got:?}");
        assert_ne!(got, d);
        // NaN, infinities and a zero peak give the colour back
        for (d, o, peak) in
            [([f32::NAN, 0.5, 0.1], 0.9, 1.0), ([f32::INFINITY, 0.5, 0.1], 0.9, 1.0), ([1.4, 0.9, 0.2], f32::NAN, 1.0), ([1.4, 0.9, 0.2], 0.9, 0.0)]
        {
            let r = top_shoulder(d, [2.0, 0.8, 0.1], o, peak, tone);
            assert!(r.iter().zip(d).all(|(a, b)| a.to_bits() == b.to_bits()), "{d:?} {o} {peak}: {r:?}");
        }
    }

    #[test]
    fn hue_clip_limits_the_brightest_channel_and_keeps_hue() {
        assert_eq!(hue_clip([0.9, 0.5, 0.1], 1.0), [0.9, 0.5, 0.1], "in range: unchanged");
        let c = hue_clip([1.8, 0.6, 0.0], 1.0);
        assert_eq!(c[0], 1.0);
        assert!(c[2] == 0.0 && (c[1] - 1.0 / 3.0).abs() < 1e-6, "middle keeps its place: {c:?}");
        assert_eq!(hue_clip([1.5, 1.2, 1.1], 1.0), [1.0; 3], "every channel over: white");
        assert_eq!(hue_clip([3.0, 0.5, 0.25], 2.0)[0], 2.0, "an HDR peak");
        let n = hue_clip([f32::NAN, 0.2, 0.1], 1.0);
        assert!(n[1] == 0.2 && n[2] == 0.1, "non-finite input left to the encoder: {n:?}");
        let _ = hue_clip([f32::INFINITY, f32::NEG_INFINITY, 0.0], 1.0);
    }

    #[test]
    fn keep_hue_holds_saturated_colours_and_lets_near_white_ones_go_white() {
        let grey_of = |d: [f32; 3], o: f32| {
            let mx = d[0].max(d[1]).max(d[2]);
            let t = ((mx - 1.0) / (mx - o)).clamp(0.0, 1.0);
            d.map(|v| v + (o - v) * t)
        };
        let (red, o) = ([1.05, 0.05, 0.05], 0.3);
        let (got, kept) = (keep_hue(red, grey_of(red, o), o, 1.0), hue_clip(red, 1.0));
        assert!((0..3).all(|c| (got[c] - kept[c]).abs() < 1e-3), "{got:?} vs {kept:?}");
        let (blue, o) = ([0.05, 0.1, 1.02], 0.12);
        let (got, kept) = (keep_hue(blue, grey_of(blue, o), o, 1.0), hue_clip(blue, 1.0));
        assert!((0..3).all(|c| (got[c] - kept[c]).abs() < 1e-2), "{got:?} vs {kept:?}");
        let (sky, o) = ([0.85, 1.0, 1.4], 1.0);
        assert_eq!(keep_hue(sky, grey_of(sky, o), o, 1.0), grey_of(sky, o));
    }

    /// Over-range colours of every hue fade from keeping their hue to the V4 mapping alike: a saturated blue (low
    /// luminance) and a saturated orange (high luminance) whose brightest channel is equally far over white have
    /// gone the same way from one to the other, and both have (nearly) arrived a third of a stop over.
    #[test]
    fn saturated_blue_and_orange_of_equal_brightest_channel_fade_alike() {
        let dist = |a: [f32; 3], b: [f32; 3]| (0..3).map(|c| (a[c] - b[c]).powi(2)).sum::<f32>().sqrt();
        for mx in [1.3f32, 1.6, 2.0, 2.5] {
            let fade = |c: [f32; 3]| {
                let d = c.map(|v| v * mx);
                let o = luminance_2020(d).min(1.0);
                let t = ((mx - 1.0) / (mx - o).max(1e-6)).clamp(0.0, 1.0);
                let grey = d.map(|v| v + (o - v) * t);
                let kept = hue_clip(d, 1.0);
                dist(keep_hue(d, grey, o, 1.0), kept) / dist(grey, kept).max(1e-6)
            };
            let (blue, orange) = (fade([0.05, 0.1, 1.0]), fade([1.0, 0.45, 0.05]));
            assert!((blue - orange).abs() < 0.05, "{mx}: blue faded {blue}, orange {orange}");
            assert!(blue > 0.8, "{mx}: a blue {mx}x over white has (nearly) faded ({blue})");
        }
    }

    /// An exposure ramp of a saturated colour reaches white without a step.
    #[test]
    fn saturated_ramps_reach_white_without_a_step() {
        for colour in [[0.9, 0.05, 0.05], [0.05, 0.1, 0.9], [0.8, 0.0, 0.8], [0.05, 0.8, 0.1]] {
            let y = luminance_2020(colour);
            let (mut previous, mut worst) = (None::<[f32; 3]>, 0.0f32);
            for i in 0..=400 {
                let d = colour.map(|v| v * 2f32.powf(-1.0 + i as f32 / 50.0));
                let o = (y * 2f32.powf(-1.0 + i as f32 / 50.0)).min(1.0);
                let mx = d[0].max(d[1]).max(d[2]);
                let out = if mx > 1.0 {
                    let t = ((mx - 1.0) / (mx - o).max(1e-6)).clamp(0.0, 1.0);
                    keep_hue(d, d.map(|v| v + (o - v) * t), o, 1.0)
                } else {
                    d
                };
                if let Some(p) = previous {
                    worst = worst.max((0..3).map(|c| (out[c].min(1.0) - p[c].min(1.0)).abs()).fold(0.0, f32::max));
                }
                previous = Some(out);
            }
            assert!(worst < 0.06, "{colour:?}: a step of {worst}");
        }
    }

    #[test]
    fn negatives_are_lifted_toward_luminance_and_over_range_left_alone() {
        let luma = [0.2627, 0.678, 0.0593];
        let r = lift_negatives([0.6, 0.2, -0.05], luma, 1.0);
        assert!(r[2].abs() < 1e-6 && r[0] < 0.6 && r[0] > r[1]);
        assert_eq!(lift_negatives([1.6, 0.2, 0.05], luma, 1.0), [1.6, 0.2, 0.05]);
    }

    /// Levels run just before the Tone Curve under every process: process V17 moved its Tone Curve before the output
    /// transform (`curves_pp`), and its Levels moved with it. Output white 128 halves a light grey and a curve doubling
    /// the lower half brings it back; in the other order the curve clips it first and Levels halves white.
    #[test]
    fn levels_run_before_the_tone_curve_under_v9_too() {
        use lcc_develop::{ChannelLevels, Levels};
        let src = lcc_raster::Rgb32f::filled(8, 8, [0.45, 0.45, 0.45]);
        let req = crate::RenderRequest::fit(8, 8);
        let grey = |s: &DevelopSettings| crate::render(&src, &SourceInfo::default(), s, &req).image.get(4, 4)[1];
        for process in [Process::V8, Process::V17] {
            let base = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
            let plain = grey(&base);
            assert!((150..240).contains(&plain), "{process:?}: a light grey to start from: {plain}");
            let mut s = base.clone();
            s.levels = Levels { master: ChannelLevels { out_white: 128.0, ..Default::default() }, ..Default::default() };
            s.curve.master = vec![lcc_geom::Point::new(0.0, 0.0), lcc_geom::Point::new(0.5, 1.0), lcc_geom::Point::new(1.0, 1.0)];
            let both = grey(&s);
            assert!(both > 150, "{process:?}: Levels first, then the curve: {both} (plain {plain})");
        }
    }

    #[test]
    fn rgb_contrast_mode_preserves_neutral_and_deepens_chromatic_contrast() {
        use lcc_develop::{ContrastMode, DevelopSettings};
        use lcc_raster::Rgb32f;
        let mut s_lum = DevelopSettings::default();
        s_lum.light.contrast = 40.0;
        s_lum.light.blacks = -25.0;
        s_lum.light.contrast_mode = ContrastMode::Luminance;

        let mut s_rgb = s_lum.clone();
        s_rgb.light.contrast_mode = ContrastMode::Rgb;

        // Neutral image: luminance-based and RGB-based contrast produce nearly identical results
        let neutral = Rgb32f::filled(8, 8, [0.18, 0.18, 0.18]);
        let req = crate::RenderRequest::fit(8, 8);
        let out_lum = crate::render(&neutral, &SourceInfo::default(), &s_lum, &req).image;
        let out_rgb = crate::render(&neutral, &SourceInfo::default(), &s_rgb, &req).image;
        for (a, b) in out_lum.data.iter().zip(&out_rgb.data) {
            for c in 0..3 {
                assert!((a[c] as i32 - b[c] as i32).abs() <= 1, "neutral channel {c}: lum {} vs rgb {}", a[c], b[c]);
            }
        }

        // Chromatic image: RGB contrast shifts channels differently from pure luminance contrast
        let chromatic = Rgb32f::filled(8, 8, [0.4, 0.1, 0.05]);
        let chrom_lum = crate::render(&chromatic, &SourceInfo::default(), &s_lum, &req).image;
        let chrom_rgb = crate::render(&chromatic, &SourceInfo::default(), &s_rgb, &req).image;
        let diff =
            (chrom_lum.data[0][0] as i32 - chrom_rgb.data[0][0] as i32).abs() + (chrom_lum.data[0][2] as i32 - chrom_rgb.data[0][2] as i32).abs();
        assert!(diff > 1, "chromatic difference should be noticeable");
    }

    /// Upstream #3509: the dither keeps black, white and every exact 8-bit level exact, and splits a
    /// level half-way between two evenly over each 8×8 tile.
    #[test]
    fn bayer_dithering_preserves_extremes_and_dithers_smoothly() {
        for y in 0..8 {
            for x in 0..8 {
                let d = bayer_dither_offset(x, y);
                assert_eq!(enc(0.0, d), 0, "black stays black");
                assert_eq!(enc(1.0, d), 255, "white stays white");
                for k in 0..=255u8 {
                    assert_eq!(enc(f32::from(k) / 255.0, d), k, "an exact level has no dither noise");
                }
            }
        }
        for (lo, hi) in [(128u8, 129u8), (254, 255)] {
            let v = (f32::from(lo) + 0.5) / 255.0;
            let mut n = [0usize; 2];
            for y in 0..8 {
                for x in 0..8 {
                    let q = enc(v, bayer_dither_offset(x, y));
                    assert!(q == lo || q == hi, "{q} is not {lo} or {hi}");
                    n[usize::from(q == hi)] += 1;
                }
            }
            assert_eq!(n, [32, 32], "half-way between {lo} and {hi} splits the tile evenly");
        }
    }

    /// Without the dither (processes V1–V7) the encoding is the plain rounding it always was.
    #[test]
    fn a_half_offset_rounds_as_before() {
        for i in -100..=1100 {
            let v = i as f32 / 1000.0;
            assert_eq!(enc(v, 0.5), (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8, "{v}");
        }
        assert_eq!(enc(f32::NAN, 0.5), 0);
    }

    /// The dither's phase comes from the view origin floored to whole pixels, as the GPU finish takes it
    /// (`u32(max(floor(view), 0))` in `finish.wgsl`): a fractional origin dithers like the pixel it lies
    /// in; a negative or non-finite one counts as 0.
    #[test]
    fn a_fractional_view_origin_takes_the_pixel_it_lies_in() {
        assert_eq!(view_origin([77.0, 13.0, 512.0, 64.0]), (77, 13));
        assert_eq!(view_origin([77.6, 13.99, 512.0, 64.0]), (77, 13));
        assert_eq!(view_origin([-0.5, f32::NAN, 512.0, 64.0]), (0, 0));
        assert_eq!(view_origin([f32::INFINITY, 0.25, 512.0, 64.0]), (0, 0));
    }

    /// The table holds every threshold once, and is the bit formula the GPU finish computes it with
    /// (`bayer_dither` in `finish.wgsl`): CPU and GPU dither alike.
    #[test]
    fn the_bayer_table_is_the_gpu_formula() {
        let mut seen = [false; 64];
        for y in 0..8usize {
            for x in 0..8usize {
                let a = x ^ y;
                let t = ((a & 1) << 5) | ((y & 1) << 4) | ((a & 2) << 2) | ((y & 2) << 1) | ((a & 4) >> 1) | ((y & 4) >> 2);
                assert_eq!(usize::from(BAYER_8X8[y * 8 + x]), t, "({x}, {y})");
                seen[t] = true;
                assert_eq!(bayer_dither_offset(x + 8, y + 16), bayer_dither_offset(x, y), "the pattern tiles");
            }
        }
        assert!(seen.iter().all(|s| *s), "every threshold once");
    }
}
