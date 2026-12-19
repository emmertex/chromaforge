//! The global tone map: scene luminance → display-linear luminance.
//!
//! Built in the log domain around middle grey (0.18): contrast scales log-exposure about grey,
//! whites move the shoulder (white point), blacks move the toe. The shoulder is an extended
//! Reinhard curve so highlights roll off smoothly instead of clipping.
//!
//! Rendered (display-referred) sources such as JPEGs use [`ToneMap::display`] instead: identity at
//! neutral settings (an unedited JPEG renders exactly as the file), with contrast/whites/blacks as
//! S-curve adjustments in a gamma-2.2 perceptual domain and a short shoulder above 0.95.

mod lrc_tables;

use std::sync::OnceLock;

use lcc_color::spline::MonotoneCurve;
pub const GREY: f32 = 0.18;
/// Tone LUT spans `LUT_MIN_EV..LUT_MAX_EV` around grey in `LUT_N` steps.
pub const LUT_MIN_EV: f32 = -14.0;
pub const LUT_MAX_EV: f32 = 10.0;
pub const LUT_N: usize = 4096;
/// Nodes of a camera chroma curve, evenly spaced over display luminance `0..=1`.
pub const CHROMA_N: usize = 8;
const NO_CHROMA: [f32; CHROMA_N] = [1.0; CHROMA_N];

/// File-local camera look: `[scene, display]` linear luminance knots + `chroma` scale by display luminance.
/// Applied in finish stage to preserve RAW exposure and highlight headroom.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct CameraTone {
    knots: [[f32; 2]; 32],
    chroma: [f32; CHROMA_N],
    /// The curve is the camera JPEG's tone kept under a camera profile with no tone curve of its own (most
    /// chart-made profiles): Lightroom draws such a profile with its default curve, so process 9 adds [`lrc_look`].
    /// A calibration's or DNG's own curve, and a look fitted to the camera JPEG alone, get none.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    default_curve: bool,
}

impl<'de> serde::Deserialize<'de> for CameraTone {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Wire {
            knots: [[f32; 2]; 32],
            // absent in smart previews written before the chroma curve existed
            #[serde(default)]
            chroma: Option<[f32; CHROMA_N]>,
            // absent before process 9's look, and for every other curve
            #[serde(default)]
            default_curve: bool,
        }
        let w = Wire::deserialize(d)?;
        let tone = Self::new(w.knots).ok_or_else(|| serde::de::Error::custom("invalid camera tone curve"))?;
        let tone = if w.default_curve { tone.under_default_curve() } else { tone };
        match w.chroma {
            Some(c) => tone.with_chroma(c).ok_or_else(|| serde::de::Error::custom("invalid camera chroma curve")),
            None => Ok(tone),
        }
    }
}

impl CameraTone {
    pub fn new(knots: [[f32; 2]; 32]) -> Option<Self> {
        let mut previous = [0.0, 0.0];
        for p in knots {
            if !p.iter().all(|v| v.is_finite()) || p[0] <= previous[0] || p[1] < previous[1] || p[1] >= 1.0 {
                return None;
            }
            previous = p;
        }
        Some(Self { knots, chroma: NO_CHROMA, default_curve: false })
    }

    /// The curve marked as kept under a profile without a tone curve ([`CameraTone::has_default_curve`]).
    pub fn under_default_curve(self) -> Self {
        Self { default_curve: true, ..self }
    }

    /// Whether the curve is the camera JPEG's tone kept under a camera profile without a tone curve, which
    /// Lightroom draws with its default curve.
    pub fn has_default_curve(&self) -> bool {
        self.default_curve
    }

    /// The default raw tone curve ([`ToneMap::new`] at neutral settings) as camera-curve knots, about 1/3 EV apart
    /// from 8 EV below grey to just under display white: for a camera look that knows a photo's colour but not its tone.
    pub fn default_raw() -> Option<Self> {
        const FROM_EV: f32 = -8.0;
        const TO_EV: f32 = 2.6;
        let map = ToneMap::new(0.0, 0.0, 0.0);
        Self::new(std::array::from_fn(|i| {
            let x = GREY * 2f32.powf(FROM_EV + (TO_EV - FROM_EV) * i as f32 / 31.0);
            [x, map.apply(x)]
        }))
    }

    /// The curve with chroma scales at display luminance 0, 1/7 … 1 (each finite, 0..=4).
    pub fn with_chroma(self, chroma: [f32; CHROMA_N]) -> Option<Self> {
        chroma.iter().all(|k| k.is_finite() && (0.0..=4.0).contains(k)).then_some(Self { chroma, ..self })
    }

    pub fn chroma(&self) -> &[f32; CHROMA_N] {
        &self.chroma
    }

    /// The (scene, display) luminance knots, in increasing order.
    pub fn knots(&self) -> &[[f32; 2]; 32] {
        &self.knots
    }

    pub fn apply(&self, y: f32) -> f32 {
        if !y.is_finite() || y <= 0.0 {
            return 0.0;
        }
        let mut previous = [0.0, 0.0];
        for p in self.knots {
            if y <= p[0] {
                let t = (y - previous[0]) / (p[0] - previous[0]);
                return previous[1] + t * (p[1] - previous[1]);
            }
            previous = p;
        }
        let a = self.knots[30];
        let b = self.knots[31];
        // Extend beyond observed (unclipped) highlights with a continuous, bounded shoulder.
        let slope = ((b[1] - a[1]) / (b[0] - a[0])).clamp(0.1, 16.0);
        1.0 - (1.0 - b[1]) * (-(y - b[0]) * slope / (1.0 - b[1]).max(0.01)).exp()
    }

    /// [`CameraTone::apply`] as process V8 extends it past the last knot (upstream issue #1632). The curve is
    /// fitted only to camera JPEG tones below 0.85, so its last knot lies 1 to 3 stops below the
    /// sensor's white on most photos and everything above it is extrapolated. [`CameraTone::apply`]
    /// closes the gap to white exponentially in linear light: it reaches 8-bit 255 within about a
    /// stop past the sensor's white, and Exposure +1 turns the top stop the sensor recorded white.
    /// Here the gap shrinks in stops instead, `gap / (1 + c·(2^(k·t) − 1))` at `t` stops past the
    /// knot, with `c` matching the curve's slope there (so the join is smooth) and the gap halving
    /// every [`ROLLOFF_STOPS`] stops in the end. Same value as [`CameraTone::apply`] up to the last
    /// knot, monotone, finite and at most 1. In real numbers it only approaches white; in `f32` the
    /// gap can round to 0 far up, and within a stop or two for a last knot a few ulps below white.
    pub fn apply_rolloff(&self, y: f32) -> f32 {
        let (a, b) = (self.knots[30], self.knots[31]);
        if !y.is_finite() || y <= b[0] {
            return self.apply(y);
        }
        // the last segment's own slope, so the join is smooth even when it is flat (`new` keeps the
        // knots non-decreasing, so it is at least 0)
        let slope = ((b[1] - a[1]) / (b[0] - a[0])).max(0.0);
        // `CameraTone::new` keeps the last knot below 1, so the gap is positive (no floor: one
        // would step the curve down past a knot within it of white)
        rolloff_past(y, b, slope, CAMERA_MIN_SLOPE)
    }
}

/// The pace [`CameraTone::apply_rolloff`] closes on white at least at, as display per unit of scene
/// luminance at the last knot (the floor [`CameraTone::apply`] puts on its slope there). A last
/// segment flatter than this still joins with its own slope; [`rolloff_past`] then adds a term that
/// has no slope at the knot and reaches this pace further up, so a flat curve does not stay below
/// white.
const CAMERA_MIN_SLOPE: f32 = 0.1;

/// Stops in which the gap between a V8 curve and white halves, far past where its shoulder starts
/// ([`CameraTone::apply_rolloff`], [`ToneMap::rolloff_hdr`]). With 1, the sensor's white renders at
/// 8-bit 239–250 on the CC0 corpus files with a camera curve (Sony, Nikon, Fujifilm) at Exposure 0
/// and below 254 up to Exposure +2, where the extension of [`CameraTone::apply`] reaches 254–255 by
/// Exposure +1 (upstream issue #1632).
pub const ROLLOFF_STOPS: f32 = 1.0;

/// The process V8 shoulder past a knee at scene luminance `x` and display `o` (below 1), where the
/// curve rises at `slope` (display per unit of scene luminance): the gap to white is
/// `gap / (1 + c·(2^(k·t) − 1))` at `t = log2(y / x)` stops past the knee, `k = 1 / ROLLOFF_STOPS`,
/// so it halves every [`ROLLOFF_STOPS`] stops in the end. `c` gives it the curve's slope at the
/// knee: d(display)/d(stop) there is `slope · x · ln 2` on the curve and `gap · c · k · ln 2` on the
/// shoulder. When `slope` is below `min_slope`, `d · (u − ln(1 + u))` (with `u = 2^(k·t) − 1`)
/// joins the denominator: it adds no slope at the knee, so the join keeps the curve's own slope, and
/// far up it grows like `d · u`, so the shoulder closes on white at `min_slope`'s pace (the gap still
/// halves every [`ROLLOFF_STOPS`] stops in the end). A term growing faster than `u` would close a
/// flat curve on white faster than a steeper one far up, and a darker curve would end up above it.
/// Monotone for `y ≥ x`, finite and at most 1; in real numbers it only approaches white, while in
/// `f32` the gap rounds to 0 eventually.
fn rolloff_past(y: f32, [x, o]: [f32; 2], slope: f32, min_slope: f32) -> f32 {
    let gap = 1.0 - o;
    let k = 1.0 / ROLLOFF_STOPS;
    // bounded, so `c · 0` right past the knee stays 0 for a gap of a few ulps
    let per = |s: f32| (s * x / (gap * k)).min(1e30);
    let c = per(slope);
    let d = (per(min_slope) - c).max(0.0);
    let u = (k * (y / x).log2()).exp2() - 1.0;
    // each term only when its coefficient is positive: `0 · ∞` is NaN far up
    let linear = if c > 0.0 { c * u } else { 0.0 };
    let floor = if d > 0.0 { d * past_join(u) } else { 0.0 };
    1.0 - gap / (1.0 + linear + floor)
}

/// `u − ln(1 + u)` for `u ≥ 0`: 0 with no slope at 0, then rising like `u` (infinite for infinite
/// `u`). In `f64`, where the difference keeps its digits down to tiny `u`.
fn past_join(u: f32) -> f32 {
    if u.is_infinite() {
        return u;
    }
    let u = f64::from(u);
    (u - u.ln_1p()).max(0.0) as f32
}

/// Stops below its white point where the generic raw curve of process V8 ([`ToneMap::rolloff_hdr`])
/// leaves the extended Reinhard curve for the [`ROLLOFF_STOPS`] shoulder, instead of clipping at
/// the white point. With ½, the sensor's white of a raw without a camera curve (scene 1.0, about
/// ¼ stop below that white point at default settings) renders at about 8-bit 235, 248 and 252 at
/// Exposure 0, +1 and +2 where V1 to V7 render 239, 255 and 255 (upstream issue #1632).
pub const GENERIC_KNEE_STOPS: f32 = 0.5;

/// Lightroom Classic's default look over a camera's own JPEG: the gain in EV it renders display luminance with, at
/// display luminance 2^-11, 2^-10.5 … 2^0 (white stays white). Fitted by quantile matching on 50 R5 C frames at zero
/// sliders (the photographer's matrix-only camera profile in LrC, the camera's JPEG curve here): LrC is about
/// 0.7 EV lighter in the shadows and darker midtones, 0.25 EV at upper midtones, none at white. The frames' spread
/// around it is a few hundredths of an EV through the midtones; on 13 held-out frames it takes LrC − JPEG from
/// p5 +0.25 / p25 +0.32 / p50 +0.20 EV to within 0.06 EV at every percentile.
const LRC_LOOK: [f32; 23] = [
    0.375, 0.410, 0.460, 0.533, 0.589, 0.625, 0.663, 0.690, 0.697, 0.695, 0.686, 0.661, 0.614, 0.545, 0.468, 0.399, 0.339, 0.288, 0.237, 0.177,
    0.098, 0.017, 0.000,
];
const LRC_LOOK_FROM: f32 = -11.0;
const LRC_LOOK_STEP: f32 = 0.5;

/// Lightroom Classic's Contrast on a display value `p` (linear luminance to the power 1/2.2), `c` = Contrast / 100
/// (process V16): `p + c·A·(p − m)·(1 − |2p − 1|)`, a tent-windowed S-curve anchored at black, white and its pivot
/// `m`, which sits a third of a stop over grey (0.18 · 2^0.34). Fitted on LrC 15.5 exports of a grey chart of
/// our own at Contrast +45 and +63 (round 13, 8 Nov 2026; 0.12 / 0.09 L* rms, 0.22 L* worst): `A` = 0.734,
/// `m` = 0.5112. V1–V9's curve pivots at grey with a narrower window and so darkens the deep tones about a third
/// less. Contrast below 0 mirrors it (not measured). Rises everywhere for |c| ≤ 1 (slope ≥ 0.25).
pub fn lrc_contrast(p: f32, c: f32) -> f32 {
    const A: f32 = 0.734;
    const PIVOT: f32 = 0.5112;
    let c = if c.is_finite() { c.clamp(-1.0, 1.0) } else { 0.0 };
    p + c * A * (p - PIVOT) * (1.0 - (2.0 * p - 1.0).abs()).max(0.0)
}

/// Lightroom Classic's base tone for a raw under a profile without a tone curve (process V16): display luminance
/// (linear, SDR white = 1) at scene luminance `2^(LRC_BASE_FROM + i·LRC_BASE_STEP)`. Our own measurement (8 Nov
/// 2026): LrC 15.5 zero-slider exports of 50 Canon R5 C frames (our own window scenes in ±3 EV brackets, under the
/// photographer's matrix-only camera profile) against the same frames' scene luminance from our renderer, matched
/// quantile for quantile per frame and pooled per 1/8 EV (median). On 13 held-out frames it is within 1.5 L* of
/// LrC in every tone band (the camera-JPEG tone with [`LRC_LOOK`] it replaces was 2.6 L* off at L* 70–85). LrC
/// applies it to each channel in linear ProPhoto ([`FinishParams::tone_per_channel`](crate::finish::FinishParams)).
/// Measured up to 0.06 EV below the scene's clip; [`lrc_base`] closes on white above its last entry.
const LRC_BASE: [f32; 112] = [
    0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000000, 0.000005,
    0.000038, 0.000065, 0.000065, 0.000075, 0.000086, 0.000119, 0.000151, 0.000151, 0.000151, 0.000183, 0.000260, 0.000304, 0.000315, 0.000346,
    0.000379, 0.000465, 0.000574, 0.000618, 0.000650, 0.000714, 0.000822, 0.000899, 0.000954, 0.001063, 0.001182, 0.001321, 0.001473, 0.001640,
    0.001819, 0.002011, 0.002246, 0.002484, 0.002721, 0.002984, 0.003276, 0.003588, 0.003917, 0.004278, 0.004691, 0.005183, 0.005748, 0.006387,
    0.007122, 0.007957, 0.008920, 0.010064, 0.011355, 0.012842, 0.014598, 0.016613, 0.018948, 0.021551, 0.024536, 0.027993, 0.031921, 0.036490,
    0.041682, 0.047515, 0.053942, 0.061077, 0.069218, 0.078629, 0.089038, 0.100332, 0.113370, 0.128198, 0.144567, 0.162622, 0.182975, 0.205814,
    0.230815, 0.257556, 0.285884, 0.315857, 0.347035, 0.380088, 0.414811, 0.450592, 0.485610, 0.518591, 0.551585, 0.585155, 0.618057, 0.649854,
    0.680819, 0.709953, 0.737495, 0.763935, 0.788249, 0.811006, 0.832872, 0.853652, 0.873180, 0.891077, 0.907238, 0.920102, 0.931384, 0.942408,
];
const LRC_BASE_FROM: f32 = -14.0;
const LRC_BASE_STEP: f32 = 0.125;
/// Rate (per EV, natural log) at which [`lrc_base`] closes on white above [`LRC_BASE`]'s last entry: the table's
/// slope over its last half stop, so the curve stays smooth there.
const LRC_BASE_SHOULDER: f32 = 1.78;

/// Scene luminance `y` through [`LRC_BASE`]: monotone, 0 for black (and NaN or negative), approaching 1 above the
/// measured range, 1 for +∞.
pub fn lrc_base(y: f32) -> f32 {
    if y == f32::INFINITY {
        return 1.0;
    }
    if !(y.is_finite() && y > 0.0) {
        return 0.0;
    }
    let x = y.log2();
    let f = ((x - LRC_BASE_FROM) / LRC_BASE_STEP).max(0.0);
    let last = LRC_BASE.len() - 1;
    if f >= last as f32 {
        let top = LRC_BASE.last().copied().unwrap_or(1.0);
        let over = x - (LRC_BASE_FROM + last as f32 * LRC_BASE_STEP);
        return 1.0 - (1.0 - top) * (-LRC_BASE_SHOULDER * over).exp();
    }
    let i = (f as usize).min(last - 1);
    let t = (f - i as f32).min(1.0);
    let (a, b) = (LRC_BASE.get(i).copied().unwrap_or(0.0), LRC_BASE.get(i + 1).copied().unwrap_or(0.0));
    a + (b - a) * t
}

/// Display luminance `y` with [`LRC_LOOK`]: monotone, 0 stays 0 and 1 stays 1 (and above it, unchanged).
pub fn lrc_look(y: f32) -> f32 {
    if !(y.is_finite() && y > 0.0) {
        return 0.0;
    }
    if y >= 1.0 {
        return y;
    }
    let f = ((y.log2() - LRC_LOOK_FROM) / LRC_LOOK_STEP).max(0.0);
    let i = (f as usize).min(LRC_LOOK.len() - 2);
    let t = (f - i as f32).min(1.0);
    let (a, b) = (LRC_LOOK.get(i).copied().unwrap_or(0.0), LRC_LOOK.get(i + 1).copied().unwrap_or(0.0));
    (y * (a + (b - a) * t).exp2()).min(1.0)
}

/// [`ToneMap::hdr_from_sdr`]'s constants: where the HDR gain starts, as `−ln(1 − s)` of the SDR value `s` ...
pub const LRC_HDR_A: f32 = 1.0334;
/// ... its growth (stops of gain per unit of `−ln(1 − s)`) ...
pub const LRC_HDR_B: f32 = 1.0285;
/// ... and the softness of its start.
pub const LRC_HDR_K: f32 = 0.2491;

/// Smallest SDR top [`ToneMap::hdr_from_sdr`] unrolls toward (lower tops keep SDR white as the top).
pub const HDR_TOP_MIN: f32 = 0.25;

/// The HDR value of SDR value `s` under [`ToneMap::hdr_from_sdr`]: at least `s` (never darker than the SDR
/// render), at most `peak`; SDR white and above (an SDR curve that clipped) reach the peak.
pub fn lrc_hdr_value(s: f32, peak: f32) -> f32 {
    let peak = if peak.is_finite() { peak.max(1.0) } else { 1.0 };
    if !s.is_finite() || s <= 0.0 {
        return 0.0;
    }
    if s >= 1.0 {
        return peak;
    }
    let x = (-(1.0 - s).ln() - LRC_HDR_A) / LRC_HDR_K;
    // softplus without overflow: ln(1 + e^x) = max(x, 0) + ln(1 + e^−|x|)
    let softplus = x.max(0.0) + (-x.abs()).exp().ln_1p();
    let g = LRC_HDR_B * LRC_HDR_K * softplus;
    (s * g.exp2()).clamp(s.min(peak), peak)
}

/// Display luminance above which [`ToneMap::sdr_rolloff`] compresses an HDR edit's highlights.
pub const ROLLOFF_KNEE: f32 = 0.5;

/// Scene EV over grey where [`ToneMap::hdr`] starts lifting highlights above the SDR curve.
const HDR_FROM_EV: f32 = 1.5;

/// Scene EV over grey of table entry `i`: the axis every table builder here walks.
fn lut_ev(i: usize) -> f32 {
    LUT_MIN_EV + (LUT_MAX_EV - LUT_MIN_EV) * i as f32 / (LUT_N - 1) as f32
}

/// An HDR peak as every reader takes it (the table builders, `sdr_rolloff`, the brightness stage and the GPU's `PEAK`
/// word): a broken one (NaN, infinite) or one below SDR white is SDR white (1).
pub fn sane_peak(peak: f32) -> f32 {
    if peak.is_finite() { peak.max(1.0) } else { 1.0 }
}

/// Scene EV over grey of the white point at Whites `whites` (−100..100): 2.9 EV at 0, 1.6 EV per full slider.
fn white_ev(whites: f64) -> f32 {
    2.9 - 1.6 * (whites as f32 / 100.0)
}

/// Scene EV where the HDR lift of [`hdr_lift`] reaches `peak`: one stop past the white point `white_ev` moved up by the
/// headroom (`peak` in stops), and at least half a stop past where it starts.
fn hdr_top(white_ev: f32, peak: f32) -> f32 {
    (white_ev + peak.log2() + 1.0).max(HDR_FROM_EV + 0.5)
}

/// The HDR lift: above SDR (`peak` > 1) an SDR display value `o` gains up to `peak − 1` more along a smoothstep in scene
/// EV `ev`, from [`HDR_FROM_EV`] to `top` ([`hdr_top`]), and stays within 0..=`peak`; at `peak` 1 it is `o`. The one
/// definition of the lift, so the generic, camera and base-curve tables lift alike. Each builder passes the scene EV its
/// curve sees: the camera and base-curve tables the table's own `ev`, the generic table `ev * slope` (the EV after its
/// Contrast), so with Contrast away from 0 its lift starts at a different table EV by design. `display_hdr` does not use
/// the lift: its sources are display-referred, and it has its own exponential shoulder towards `peak`.
fn hdr_lift(o: f32, peak: f32, top: f32, ev: f32) -> f32 {
    if peak > 1.0 { (o + (peak - 1.0) * smooth(HDR_FROM_EV, top, ev)).clamp(0.0, peak) } else { o }
}

/// Contrast, Whites and Blacks all at 0: the identity (the table builders and [`ToneMap::adjust`] skip their work then).
fn sliders_neutral(contrast: f64, whites: f64, blacks: f64) -> bool {
    contrast == 0.0 && whites == 0.0 && blacks == 0.0
}

/// The perceptual-domain response of Contrast `c`, Whites `w` and Blacks `b` (each −1..1) on a display value `p`
/// (gamma 2.2, 0..1 and above), without any shoulder: an S-curve anchored at 0, grey (`m`, its position in `p`) and 1,
/// then the Whites/Blacks shift. [`ToneMap::display_hdr`] and [`ToneMap::adjust`] are this plus their own ends.
fn tone_response(p: f32, c: f32, w: f32, b: f32, m: f32) -> f32 {
    let mut p = p;
    if p <= 1.0 {
        p += c * 0.35 * (p - m) * (1.0 - (2.0 * p - 1.0).powi(2));
    }
    p + w_b_shift(p, w, b)
}

/// Linear Rec.2020 to linear Rec.709 and back (BT.2087), for the per-channel share of a base curve.
pub const TO_709: [[f32; 3]; 3] = [[1.660491, -0.587641, -0.072850], [-0.124550, 1.132900, -0.008349], [-0.018151, -0.100579, 1.118730]];
pub const FROM_709: [[f32; 3]; 3] = [[0.627404, 0.329283, 0.043313], [0.069097, 0.919540, 0.011362], [0.016391, 0.088013, 0.895595]];

#[derive(Clone, Debug)]
pub struct ToneMap {
    lut: Vec<f32>,
    chroma: [f32; CHROMA_N],
    /// How much of the colour follows the curve channel by channel (`BaseCurve::channel_share`); 0 for every table but a base curve with the field.
    share: f32,
    /// The base curve file's post-tone colour map, when it has one that changes something (`finish` applies it after the tone
    /// stage; see [`crate::colour_map`]).
    colour_map: Option<std::sync::Arc<crate::colour_map::ColourMapK>>,
}

impl ToneMap {
    pub fn camera(curve: &CameraTone, contrast: f64, whites: f64, blacks: f64) -> ToneMap {
        ToneMap::camera_hdr(curve, contrast, whites, blacks, 1.0)
    }

    /// [`ToneMap::camera`] for an HDR render reaching `peak` (linear, SDR white = 1; 1 = SDR
    /// exactly): the camera's look up to 1.5 EV over grey, so midtones match the SDR render (and a
    /// gain map only lifts highlights), then the highlights gain up to `peak − 1` more as in
    /// [`ToneMap::hdr`].
    pub fn camera_hdr(curve: &CameraTone, contrast: f64, whites: f64, blacks: f64, peak: f32) -> ToneMap {
        ToneMap::camera_with(|y| curve.apply(y), curve.chroma, contrast, whites, blacks, peak)
    }

    /// [`ToneMap::camera_hdr`] of process V8: past its last knot the camera curve rolls off in stops
    /// ([`CameraTone::apply_rolloff`]) instead of closing on white within a stop of the sensor's.
    pub fn camera_rolloff_hdr(curve: &CameraTone, contrast: f64, whites: f64, blacks: f64, peak: f32) -> ToneMap {
        ToneMap::camera_with(|y| curve.apply_rolloff(y), curve.chroma, contrast, whites, blacks, peak)
    }

    /// [`ToneMap::camera_rolloff_hdr`] for process V16: under a profile without a tone curve
    /// ([`CameraTone::has_default_curve`]), Lightroom Classic's base tone ([`lrc_base`]) in place of the camera JPEG's;
    /// any other curve as V8 draws it.
    pub fn camera_lrc(curve: &CameraTone, contrast: f64, whites: f64, blacks: f64, peak: f32) -> ToneMap {
        if curve.has_default_curve() {
            return ToneMap::lrc_default(contrast, whites, blacks, peak);
        }
        let adjustment = ToneMap::display_shaped(contrast, whites, blacks, 1.0, true);
        ToneMap::camera_adjusted(|y| curve.apply_rolloff(y), curve.chroma, adjustment, contrast, whites, blacks, peak)
    }

    /// Process V16's tone for a raw Lightroom Classic draws with its default curve: Lightroom Classic's base tone
    /// ([`lrc_base`]) with the sliders as [`ToneMap::camera_lrc`] applies them. For a camera tone kept under a profile
    /// without a curve, and for a raw with no camera tone at all (float and merged DNGs, a DNG whose profile has no
    /// curve, a body without a fitted look), which V8 draws with the generic roll-off ([`ToneMap::rolloff_hdr`]).
    pub fn lrc_default(contrast: f64, whites: f64, blacks: f64, peak: f32) -> ToneMap {
        let adjustment = ToneMap::display_shaped(contrast, whites, blacks, 1.0, true);
        ToneMap::camera_adjusted(lrc_base, NO_CHROMA, adjustment, contrast, whites, blacks, peak)
    }

    fn camera_with(curve: impl Fn(f32) -> f32, chroma: [f32; CHROMA_N], contrast: f64, whites: f64, blacks: f64, peak: f32) -> ToneMap {
        ToneMap::camera_adjusted(curve, chroma, Self::display(contrast, whites, blacks), contrast, whites, blacks, peak)
    }

    /// [`ToneMap::camera_with`] with the sliders' display-referred `adjustment` given.
    fn camera_adjusted(
        curve: impl Fn(f32) -> f32,
        chroma: [f32; CHROMA_N],
        adjustment: ToneMap,
        contrast: f64,
        whites: f64,
        blacks: f64,
        peak: f32,
    ) -> ToneMap {
        let peak = sane_peak(peak);
        let neutral = sliders_neutral(contrast, whites, blacks);
        let top = hdr_top(white_ev(whites), peak);
        let lut = (0..LUT_N)
            .map(|i| {
                let ev = lut_ev(i);
                let y = curve(GREY * 2f32.powf(ev));
                let o = if neutral { y } else { adjustment.apply(y) };
                hdr_lift(o, peak, top, ev)
            })
            .collect();
        ToneMap { lut, chroma, share: 0.0, colour_map: None }
    }
    /// Contrast, Whites and Blacks (−100..100) acting on a display-linear value `y` in 0..=1, as they act under a base
    /// curve: the perceptual-domain S-curve and the Whites/Blacks response of [`ToneMap::display_hdr`], but without its
    /// shoulder above 0.95 (a base curve brings its own, and a shoulder that only exists while a slider is non-zero
    /// would jump between 0 and 1). Exactly `y` while all three are 0; continuous in each slider at 0 (every term
    /// carries a factor of its slider); the result is in 0..=1 and, over `y`, non-decreasing for the slider ranges the
    /// tests cover (the table builders still run [`monotone`] over the whole table).
    pub fn adjust(y: f32, contrast: f64, whites: f64, blacks: f64) -> f32 {
        if sliders_neutral(contrast, whites, blacks) {
            return y;
        }
        let (c, w, b) = ((contrast / 100.0) as f32, (whites / 100.0) as f32, (blacks / 100.0) as f32);
        let p = tone_response(y.max(0.0).powf(1.0 / 2.2), c, w, b, GREY.powf(1.0 / 2.2));
        p.max(0.0).powf(2.2).clamp(0.0, 1.0)
    }

    /// The base tone of a raw photo that selects a base curve (`profile.base_curve`): the curve replaces the camera
    /// look's tone or the generic raw curve, it is not applied on top of it.
    ///
    /// Which curve of a curve file, which x domain and which gain are the file's business, not this code's. The
    /// file's whole `apply` list runs on luminance (per-channel steps are not rendered, see
    /// `BaseCurve::unsupported`): its curves, and in format version 2 its `encode` and `decode` steps, so the table
    /// carries the file's whole neutral transfer. The first x is `gain · v / (white · white_scale)` where `v` is the
    /// scene-linear luminance the tone table is indexed by (after Exposure and the local tone steps) and `white_scale`
    /// is the source's colour-model scale (`SourceInfo::white_scale`: what a white-balanced neutral sensor-white pixel
    /// reads there), so that sensor white is 1.0 whatever the colour model's own gain is. The output is
    /// display-linear. Scene values at or above the curve's white (x ≥ 1) give exactly the transfer's value for 1:
    /// white, when the file's curve ends at 1. That is where the highlight reconstruction puts fully clipped
    /// highlights (neutral, at the brightest white-balanced channel's clip), so they render white without a rule of
    /// their own.
    ///
    /// Then Contrast, Whites and Blacks ([`ToneMap::adjust`], after the curve, on display values, as
    /// [`ToneMap::camera_hdr`] orders them), then the HDR lift to `peak` exactly as [`ToneMap::camera_hdr`] does it
    /// (so `peak` 1 is the SDR table, and an HDR render matches it up to 1.5 EV over grey).
    pub fn film(curve: &lcc_develop::base_curve::BaseCurve, white_scale: f32, contrast: f64, whites: f64, blacks: f64, peak: f32) -> ToneMap {
        let peak = sane_peak(peak);
        let scale = if white_scale.is_finite() && white_scale > 0.0 { white_scale } else { 1.0 };
        let top = hdr_top(white_ev(whites), peak);
        let lut = (0..LUT_N)
            .map(|i| {
                let ev = lut_ev(i);
                let y = curve.eval_luminance(GREY * 2f32.powf(ev) / scale).clamp(0.0, 1.0);
                let o = ToneMap::adjust(y, contrast, whites, blacks);
                hdr_lift(o, peak, top, ev)
            })
            .collect();
        let share = curve.channel_share;
        let share = if share.is_finite() { share.clamp(0.0, 1.0) as f32 } else { 0.0 };
        ToneMap {
            lut: monotone(lut),
            chroma: NO_CHROMA,
            share,
            colour_map: curve.colour_map.as_ref().and_then(crate::colour_map::ColourMapK::new).map(std::sync::Arc::new),
        }
    }

    /// `contrast`, `whites`, `blacks` in −100..100 (Lightroom slider units).
    pub fn new(contrast: f64, whites: f64, blacks: f64) -> ToneMap {
        ToneMap::hdr(contrast, whites, blacks, 1.0)
    }

    /// [`ToneMap::new`] for an HDR render reaching `peak` (linear, SDR white = 1; 1 = SDR exactly).
    /// Below about half of SDR white the curve is the SDR one; above, the highlights gain up to
    /// `peak − 1` more along a smoothstep in scene EV, from 1.5 EV over grey to one stop past the
    /// white point moved up by the headroom, so the result stays monotone, never exceeds `peak`,
    /// and reaches it there (within the table's range).
    pub fn hdr(contrast: f64, whites: f64, blacks: f64, peak: f32) -> ToneMap {
        ToneMap::generic(contrast, whites, blacks, peak, false)
    }

    /// [`ToneMap::hdr`] of process V8 (upstream issue #1632): from [`GENERIC_KNEE_STOPS`] below the white
    /// point the curve rolls off into white in stops, with the same value and slope at the join,
    /// instead of reaching white about ¼ stop past the sensor's white and clipping there. The SDR
    /// curve stays below 1 (SDR white) and is the same as [`ToneMap::hdr`]'s below the join; for
    /// `peak` above 1 the HDR lift then takes highlights up to `peak`, as in [`ToneMap::hdr`].
    pub fn rolloff_hdr(contrast: f64, whites: f64, blacks: f64, peak: f32) -> ToneMap {
        ToneMap::generic(contrast, whites, blacks, peak, true)
    }

    fn generic(contrast: f64, whites: f64, blacks: f64, peak: f32, rolloff: bool) -> ToneMap {
        let peak = sane_peak(peak);
        let c = (contrast / 100.0) as f32;
        let slope = if c >= 0.0 { 1.0 + 0.55 * c } else { 1.0 + 0.4 * c };
        // White point: scene luminance (after contrast) that maps to display 1.0.
        let white_ev = white_ev(whites);
        let wl = GREY * 2f32.powf(white_ev);
        let top = hdr_top(white_ev, peak);
        let pre = 1.0 + GREY / wl; // keep grey near grey
        let b = (blacks / 100.0) as f32;
        // extended Reinhard with white point wl: y(1 + y/wl²)/(1 + y), reaching 1 at wl
        let reinhard = |y: f32| y * (1.0 + y / (wl * wl)) / (1.0 + y);
        // The V8 knee, below the white point, and the curve's slope there: (1 + y(2 + y)/wl²)/(1 + y)²
        let knee = wl * (-GENERIC_KNEE_STOPS).exp2();
        let knee_slope = (1.0 + knee * (2.0 + knee) / (wl * wl)) / ((1.0 + knee) * (1.0 + knee));
        let knee = [knee, reinhard(knee)];
        let lut = (0..LUT_N)
            .map(|i| {
                let ev = lut_ev(i);
                let y = GREY * 2f32.powf(ev * slope) * pre;
                let mut o = if rolloff && y > knee[0] && knee[1] < 1.0 { rolloff_past(y, knee, knee_slope, 0.0) } else { reinhard(y) };
                o = o.min(1.0);
                // Toe: blacks < 0 crushes, > 0 lifts.
                if b < 0.0 {
                    // Smooth max(0, o − k) (a soft knee), renormalized so 1 stays 1.
                    let k = -b * 0.035;
                    let e = 0.004;
                    let soft = |v: f32| ((v - k) + ((v - k) * (v - k) + e * e).sqrt()) * 0.5;
                    o = (soft(o) - soft(0.0)) / (soft(1.0) - soft(0.0));
                } else if b > 0.0 {
                    let k = b * 0.03;
                    o = k + (1.0 - k) * o;
                }
                hdr_lift(o, peak, top, ev * slope).clamp(0.0, peak)
            })
            .collect();
        ToneMap { lut, chroma: NO_CHROMA, share: 0.0, colour_map: None }
    }

    /// Tone map for display-referred sources: identity at neutral settings.
    pub fn display(contrast: f64, whites: f64, blacks: f64) -> ToneMap {
        ToneMap::display_hdr(contrast, whites, blacks, 1.0)
    }

    /// [`ToneMap::display`] for an HDR render reaching `peak`: values above SDR white (an HDR
    /// source, e.g. a decoded gain-map image) pass through and roll off softly towards `peak`
    /// instead of clipping at 1; SDR sources (≤ 1) render as with [`ToneMap::display`].
    pub fn display_hdr(contrast: f64, whites: f64, blacks: f64, peak: f32) -> ToneMap {
        ToneMap::display_shaped(contrast, whites, blacks, peak, false)
    }

    /// [`ToneMap::display_hdr`], with Lightroom Classic's Contrast ([`lrc_contrast`], process V16) when `lrc`.
    fn display_shaped(contrast: f64, whites: f64, blacks: f64, peak: f32, lrc: bool) -> ToneMap {
        let peak = sane_peak(peak);
        let c = (contrast / 100.0) as f32;
        let w = (whites / 100.0) as f32;
        let b = (blacks / 100.0) as f32;
        let m = GREY.powf(1.0 / 2.2);
        // Neutral sliders are the identity up to white (issue #1945): the SDR shoulder below would
        // pull 1.0 down to 0.9875 (8-bit 255 to 254), so it only shapes an edited curve.
        let neutral = sliders_neutral(contrast, whites, blacks);
        let lut = (0..LUT_N)
            .map(|i| {
                let ev = lut_ev(i);
                let y = GREY * 2f32.powf(ev);
                let p0 = y.powf(1.0 / 2.2);
                // S-curve, whites and blacks: broad tonal responses fitted to Lightroom's (V16: Lightroom's Contrast,
                // pivoting a third of a stop higher)
                let p = if lrc && p0 <= 1.0 {
                    let q = lrc_contrast(p0, c);
                    q + w_b_shift(q, w, b)
                } else {
                    tone_response(p0, c, w, b, m)
                };
                let mut o = p.max(0.0).powf(2.2);
                // short shoulder (SDR, edited curves): slope 1 at 0.95, reaching 1.0 at 1.05
                if peak > 1.0 && o > 0.95 {
                    // exponential shoulder: slope 1 at 0.95, asymptote at `peak`
                    let r = peak - 0.95;
                    o = 0.95 + r * (1.0 - (-(o - 0.95) / r).exp());
                } else if o > 0.95 && !neutral {
                    let d = (o - 0.95).min(0.1);
                    o = 0.95 + d - d * d / 0.2;
                }
                o.clamp(0.0, peak)
            })
            .collect();
        ToneMap { lut: monotone(lut), chroma: NO_CHROMA, share: 0.0, colour_map: None }
    }

    /// Process V16's tone map for an SDR display-referred source (a JPEG, a TIFF): Exposure up, Whites and Blacks
    /// follow Lightroom Classic's responses measured on a grey wedge of our own ([`lrc_tables`]); Contrast is
    /// Lightroom's too ([`lrc_contrast`]). `exposure` (EV) is the gain already in the luminance this table is read at, so a
    /// brighter Exposure rolls the highlights off as Lightroom does instead of clipping them. Exposure down stays a
    /// plain gain (not measured). Identity at neutral settings.
    pub fn display_lrc(contrast: f64, whites: f64, blacks: f64, exposure: f64) -> ToneMap {
        let c = if contrast.is_finite() { (contrast.clamp(-100.0, 100.0) / 100.0) as f32 } else { 0.0 };
        let (w, b) = (whites.clamp(-100.0, 100.0), blacks.clamp(-100.0, 100.0));
        let (w, b) = (if w.is_nan() { 0.0 } else { w }, if b.is_nan() { 0.0 } else { b });
        let e = if exposure.is_finite() { exposure.clamp(-10.0, 10.0) as f32 } else { 0.0 };
        let gain = e.exp2();
        let lut = (0..LUT_N)
            .map(|i| {
                let ev = LUT_MIN_EV + (LUT_MAX_EV - LUT_MIN_EV) * i as f32 / (LUT_N - 1) as f32;
                let y = GREY * 2f32.powf(ev);
                // the source's own value, before the Exposure gain
                let x = y / gain;
                let shown = if e > 0.0 && x <= 1.0 { lrc_exposure(e, x) } else { y };
                let mut p = shown.max(0.0).powf(1.0 / 2.2);
                if p <= 1.0 {
                    p = lrc_contrast(p, c);
                }
                p = lrc_w_b(p.clamp(0.0, 1.0), w, b);
                p.clamp(0.0, 1.0).powf(2.2)
            })
            .collect();
        ToneMap { lut: monotone(lut), chroma: NO_CHROMA, share: 0.0, colour_map: None }
    }

    /// Lightroom Classic's HDR tone (process V16): the HDR value of each tone is a fixed function of the
    /// SDR value `s` the same edit has with HDR off, `H = s · 2^G(s)` with
    /// `G = b·K·ln(1 + e^((−ln(1 − s) − a)/K))` stops ([`LRC_HDR_A`], [`LRC_HDR_B`], [`LRC_HDR_K`]), clipped at
    /// `peak`. `G` is about 0 up to the mid tones (the HDR render matches the SDR one there) and grows like
    /// `−ln(1 − s)` toward SDR white, so the HDR render unrolls the SDR curve's shoulder and reaches the headroom
    /// within about half a stop of where the SDR curve flattens out, then clips there, as LrC does.
    /// Fitted (0.038 stops rms below the clip) on LrC 15.5 PQ exports of our own float DNG ramp at the default
    /// and a 4-stop headroom and of four Canon R5 C raws of printed charts (pairs of LrC's HDR and HDR-off
    /// renders, 7 Nov 2026; no Adobe code or assets). Contrast, Whites and Blacks act through `sdr`; the
    /// chroma curve is `sdr`'s. The shoulder unrolls toward the top `m` of `sdr` (its brightest value), not
    /// toward SDR white: `H = m · lrc(s/m)` with the headroom `peak/m`, so an SDR curve that Whites −100 tops
    /// out at 0.6 still reaches the headroom in HDR, as LrC's does (it reached 4.9 of 4.9 on the R5 C raws).
    /// `peak ≤ 1` (or non-finite) returns `sdr` unchanged.
    pub fn hdr_from_sdr(sdr: &ToneMap, peak: f32) -> ToneMap {
        if !peak.is_finite() || peak <= 1.0 {
            return sdr.clone();
        }
        let top = sdr.lut.iter().copied().filter(|v| v.is_finite()).fold(0.0f32, f32::max);
        // a curve crushed almost to black has no shoulder to unroll: keep white as its top
        let m = if (HDR_TOP_MIN..1.0).contains(&top) { top } else { 1.0 };
        let lut = sdr.lut.iter().map(|&s| m * lrc_hdr_value(s / m, peak / m)).collect();
        ToneMap { lut: monotone(lut), chroma: sdr.chroma, share: 0.0, colour_map: None }
    }

    /// Fits an HDR tone map reaching `peak` into SDR (own design, issue #69). Display values up to
    /// the knee `k` ([`ROLLOFF_KNEE`]) stay as they are; above it the shoulder works in stops over
    /// the knee, `v = log2(o/k)`, which run from 0 to `V = log2(peak/k)` and are fitted into
    /// `W = log2(1/k)`: `v' = W·a·x / (1 + (a − 1)·x)` with `x = v/V` and `a = V/W`, `o' = k·2^v'`.
    /// That maps `[k, peak]` onto `[k, 1]`, is monotone, and has slope 1 at the knee (continuous with
    /// the curve below, in linear as in log terms), so highlights an SDR curve would clip keep their
    /// gradation and each stop of HDR highlight takes a share of the SDR range. `peak ≤ 1` (or
    /// non-finite) leaves the table unchanged.
    pub fn sdr_rolloff(mut self, peak: f32) -> ToneMap {
        if sane_peak(peak) <= 1.0 {
            return self;
        }
        let k = ROLLOFF_KNEE;
        let (big_v, w) = ((peak / k).log2(), (1.0 / k).log2());
        let a = big_v / w;
        for o in &mut self.lut {
            if *o > k {
                let x = ((*o / k).log2() / big_v).clamp(0.0, 1.0);
                *o = (k * (w * a * x / (1.0 + (a - 1.0) * x)).exp2()).min(1.0);
            }
        }
        self
    }

    /// The table (`LUT_N` entries, see [`ToneMap::apply`]).
    pub fn lut(&self) -> &[f32] {
        &self.lut
    }

    /// The chroma curve (`CHROMA_N` entries, see [`ToneMap::chroma_scale`]).
    pub fn chroma_lut(&self) -> &[f32] {
        &self.chroma
    }

    /// Chroma scale at display luminance `o` (exactly 1 everywhere unless a camera look sets it).
    #[inline]
    pub fn chroma_scale(&self, o: f32) -> f32 {
        if !o.is_finite() {
            return 1.0;
        }
        let f = o.clamp(0.0, 1.0) * (CHROMA_N - 1) as f32;
        let i = (f as usize).min(CHROMA_N - 2);
        let t = f - i as f32;
        let (a, b) = (self.chroma.get(i).copied().unwrap_or(1.0), self.chroma.get(i + 1).copied().unwrap_or(1.0));
        if a == b { a } else { a + (b - a) * t }
    }

    /// The share of the colour that follows the table channel by channel (see [`ToneMap::colour`]); 0 unless a base
    /// curve file sets `channel_share`.
    pub fn channel_share(&self) -> f32 {
        self.share
    }

    /// The post-tone colour map of the base curve, if any.
    pub fn colour_map(&self) -> Option<&crate::colour_map::ColourMapK> {
        self.colour_map.as_deref()
    }

    /// The tone map of a scene colour `c` (working space, linear Rec.2020) whose luminance is `yl`: the display
    /// luminance and the display colour. With no channel share this is the table on the luminance, the colour following
    /// by ratio. With a share `s` the colour is `(1 - s) ·` that `+ s ·` the table run on each channel of the colour in
    /// linear Rec.709 (negative channels as 0, then back to the working space), so saturated mid-tones gain and
    /// bright saturated colours roll towards white as a curve applied per channel does; grey is the same both ways. The
    /// luminance returned is then that of the blended colour.
    #[inline]
    pub fn colour(&self, c: [f32; 3], yl: f32) -> (f32, [f32; 3]) {
        let o = self.apply(yl);
        let ratio = if yl > 1e-9 { c.map(|v| v * o / yl) } else { [0.0; 3] };
        if self.share <= 0.0 {
            return (o, ratio);
        }
        let m = &TO_709;
        let p = [
            m[0][0] * c[0] + m[0][1] * c[1] + m[0][2] * c[2],
            m[1][0] * c[0] + m[1][1] * c[1] + m[1][2] * c[2],
            m[2][0] * c[0] + m[2][1] * c[1] + m[2][2] * c[2],
        ];
        let t = [self.apply(p[0].max(0.0)), self.apply(p[1].max(0.0)), self.apply(p[2].max(0.0))];
        let f = &FROM_709;
        let q = [
            f[0][0] * t[0] + f[0][1] * t[1] + f[0][2] * t[2],
            f[1][0] * t[0] + f[1][1] * t[1] + f[1][2] * t[2],
            f[2][0] * t[0] + f[2][1] * t[1] + f[2][2] * t[2],
        ];
        let s = self.share;
        let d = [ratio[0] + (q[0] - ratio[0]) * s, ratio[1] + (q[1] - ratio[1]) * s, ratio[2] + (q[2] - ratio[2]) * s];
        (lcc_color::luminance_2020(d).max(0.0), d)
    }

    /// Scene luminance → display-linear luminance.
    #[inline]
    pub fn apply(&self, y: f32) -> f32 {
        if y <= 0.0 {
            return 0.0;
        }
        let ev = (y / GREY).log2();
        let f = ((ev - LUT_MIN_EV) / (LUT_MAX_EV - LUT_MIN_EV)).clamp(0.0, 1.0) * (LUT_N - 1) as f32;
        let i = (f as usize).min(LUT_N - 2);
        let t = f - i as f32;
        let v = self.lut[i] + (self.lut[i + 1] - self.lut[i]) * t;
        if ev < LUT_MIN_EV { v * (y / (GREY * 2f32.powf(LUT_MIN_EV))) } else { v }
    }
}

/// Entries per RGB Contrast lookup table (matches CURVE_LUT_N for cache-friendly evaluation).
pub const RGB_CONTRAST_N: usize = 1024;

/// Per-channel display-linear transfer curve for [`lcc_develop::ContrastMode::Rgb`] (issue #839):
/// maps a channel value after the contrast/blacks-neutral base tone map (`base`) through the
/// Contrast and Blacks response of `full`, so neutral pixels (`R = G = B`) match `full` while
/// chromatic pixels get RGB-curve contrast and shadow depth across channels.
///
/// Uses a square-root parameterization ($u = \sqrt{v / \text{peak}} \in [0, 1]$) over display-linear
/// values to concentrate table resolution where shadow detail and black-point shifts live without
/// computing expensive transcendentals (`log2`) in the per-pixel loop.
#[derive(Clone, Debug)]
pub struct RgbContrast {
    lut: Vec<f32>,
    zero: f32,
    peak: f32,
    inv_peak: f32,
}

impl RgbContrast {
    pub fn new(base: &ToneMap, full: &ToneMap, blacks: f64, peak: f32) -> Self {
        let peak = sane_peak(peak);
        let inv_peak = 1.0 / peak;
        let zero = if blacks > 0.0 { full.lut.first().copied().unwrap_or(0.0) } else { 0.0 };
        let u0 = base.lut.first().copied().unwrap_or(0.0);
        let w0 = full.lut.first().copied().unwrap_or(0.0);
        let u_max = base.lut.last().copied().unwrap_or(peak);
        // Stop at the first knot where `base` reaches its ceiling so a flat highlight plateau
        // in `base` never creates a step discontinuity.
        let k_top = base.lut.iter().position(|&u| u >= u_max - 1e-6).unwrap_or(LUT_N - 1).clamp(1, LUT_N - 1);
        let u_top = base.lut.get(k_top).copied().unwrap_or(u_max);
        let w_top = full.lut.get(k_top).copied().unwrap_or(u_max);
        let active_u = base.lut.get(..=k_top).unwrap_or(&base.lut);
        let lut = (0..RGB_CONTRAST_N)
            .map(|j| {
                let u = j as f32 / (RGB_CONTRAST_N - 1) as f32;
                let v = u * u * peak;
                if v <= u0 {
                    if u0 > 1e-12 { zero + (v / u0).clamp(0.0, 1.0) * (w0 - zero) } else { w0 }
                } else if v >= u_top {
                    w_top + (v - u_top)
                } else {
                    let idx = active_u.partition_point(|&kn| kn <= v);
                    let k = idx.saturating_sub(1).min(k_top - 1);
                    let ua = base.lut.get(k).copied().unwrap_or(0.0);
                    let ub = base.lut.get(k + 1).copied().unwrap_or(ua);
                    let wa = full.lut.get(k).copied().unwrap_or(0.0);
                    let wb = full.lut.get(k + 1).copied().unwrap_or(wa);
                    let t = if ub > ua { ((v - ua) / (ub - ua)).clamp(0.0, 1.0) } else { 0.0 };
                    wa + t * (wb - wa)
                }
            })
            .collect();
        Self { lut: monotone(lut), zero, peak, inv_peak }
    }

    /// The table (`RGB_CONTRAST_N` entries, see [`RgbContrast::apply`]).
    pub fn lut(&self) -> &[f32] {
        &self.lut
    }

    /// Output at channel value `0.0` (0 unless positive Blacks lift the black point).
    pub fn zero(&self) -> f32 {
        self.zero
    }

    /// Display peak this table covers.
    pub fn peak(&self) -> f32 {
        self.peak
    }

    /// Display-linear channel value before Contrast/Blacks → display-linear channel value after.
    #[inline]
    pub fn apply(&self, v: f32) -> f32 {
        if v <= 0.0 || v.is_nan() {
            return self.zero;
        }
        if v >= self.peak {
            let last = self.lut.last().copied().unwrap_or(self.peak);
            return last + (v - self.peak);
        }
        let u = (v * self.inv_peak).sqrt();
        let f = u * (RGB_CONTRAST_N - 1) as f32;
        let i = (f as usize).min(RGB_CONTRAST_N - 2);
        let t = f - i as f32;
        let a = self.lut.get(i).copied().unwrap_or(self.zero);
        let b = self.lut.get(i + 1).copied().unwrap_or(a);
        a + (b - a) * t
    }
}

/// Gamma-space positions of the knots in [`WHITES_UP`] and the other whites/blacks tables.
const WB_X: [f32; 12] = [0.0, 0.075, 0.15, 0.25, 0.35, 0.45, 0.55, 0.65, 0.75, 0.85, 0.925, 1.0];
/// Shift of the display value (gamma 2.2) at each knot for a slider at +100 / −100, fitted to the
/// response of Lightroom's sliders on a Sony A7 V raw (issue #1371; measured as the mean change of
/// export luminance per tonal band). Whites reach from the darker midtones to white and peak in
/// the upper midtones; Blacks act on the whole lower half and fade out towards white.
///
/// Provenance (black-box measurement; `NOTICE` has the entry): the numbers are our fit to the response
/// of Adobe Lightroom Classic's sliders on one Sony A7 V raw, at slider +100 and −100, measured (as the note above
/// says) as the mean change of export luminance per tonal band: one value per knot of [`WB_X`] and direction, 4
/// tables x 12 knots. Only these numbers ship: no Lightroom files, curves, rendered images or the photograph. The
/// repository does not record the photo owner's agreement (AGENTS.md allows measuring photos whose owner agrees: open,
/// `docs/license-status.md`) or the raw measurement samples, so the tests pin the knots
/// and the response's character (direction, scaling, where each slider acts), not a residual against the samples.
const WHITES_UP: [f32; 12] = [0.0, 0.008, 0.061, 0.113, 0.177, 0.243, 0.281, 0.288, 0.236, 0.168, 0.10, 0.06];
const WHITES_DOWN: [f32; 12] = [0.0, -0.002, -0.005, -0.010, -0.018, -0.031, -0.044, -0.061, -0.088, -0.101, -0.117, -0.115];
const BLACKS_UP: [f32; 12] = [0.04, 0.085, 0.105, 0.103, 0.098, 0.084, 0.067, 0.050, 0.029, 0.019, 0.008, 0.0];
const BLACKS_DOWN: [f32; 12] = [-0.06, -0.076, -0.139, -0.189, -0.182, -0.148, -0.120, -0.088, -0.056, -0.037, -0.015, 0.0];

/// Smooth interpolation of `table` at `p` (0..1).
fn wb_at(table: &[f32; 12], p: f32) -> f32 {
    let p = p.clamp(0.0, 1.0);
    let i = WB_X.iter().rposition(|&x| x <= p).unwrap_or(0).min(WB_X.len() - 2);
    let t = smooth(WB_X[i], WB_X[i + 1], p);
    table[i] + (table[i + 1] - table[i]) * t
}

/// Whites and Blacks (−1..1) as a shift of display value `p` (gamma 2.2, 0..1).
fn w_b_shift(p: f32, w: f32, b: f32) -> f32 {
    let mut d = 0.0;
    if w != 0.0 {
        d += w.abs() * wb_at(if w > 0.0 { &WHITES_UP } else { &WHITES_DOWN }, p);
    }
    if b != 0.0 {
        d += b.abs() * wb_at(if b > 0.0 { &BLACKS_UP } else { &BLACKS_DOWN }, p);
    }
    d
}

/// The measured responses as monotone splines: Exposure (sRGB in → sRGB out) at [`lrc_tables::EXP_EV`], then
/// Whites and Blacks (display value in → out) at −100, −50, +50, +100.
struct Lrc {
    exposure: Vec<MonotoneCurve>,
    w_b: [[MonotoneCurve; 4]; 2],
}

fn lrc() -> &'static Lrc {
    static CURVES: OnceLock<Lrc> = OnceLock::new();
    CURVES.get_or_init(|| {
        let pts = |xs: &[f32], ys: &[f32], shift: bool| -> MonotoneCurve {
            let p: Vec<(f64, f64)> = xs.iter().zip(ys).map(|(&x, &y)| (x as f64, if shift { x + y } else { y } as f64)).collect();
            MonotoneCurve::new(&p)
        };
        Lrc {
            exposure: lrc_tables::EXP_Y.iter().map(|ys| pts(&lrc_tables::EXP_X, ys, false)).collect(),
            w_b: std::array::from_fn(|s| {
                std::array::from_fn(|a| {
                    lrc_tables::WB_SHIFT.get(s).and_then(|t| t.get(a)).map_or_else(MonotoneCurve::identity, |ys| pts(&lrc_tables::WB_P, ys, true))
                })
            }),
        }
    })
}

/// Linear value `x` (0..1) of a display-referred source after Lightroom's Exposure `e` (> 0 EV): read off the
/// curves measured at 0.5, 1 and 2 EV, straight between them (from the unchanged picture at 0); above 2 EV the
/// 2 EV curve is read at the value the remaining gain gives.
fn lrc_exposure(e: f32, x: f32) -> f32 {
    let srgb = |v: f32| lcc_color::transfer::linear_to_srgb(v.clamp(0.0, 1.0));
    let curves = &lrc().exposure;
    let at = |k: usize, v: f32| curves.get(k).map_or(srgb(v), |c| c.eval(srgb(v) as f64) as f32);
    let evs = lrc_tables::EXP_EV;
    let out = if e >= evs[2] {
        at(2, x * (e - evs[2]).exp2())
    } else {
        let (mut lo_e, mut lo) = (0.0, srgb(x));
        let mut res = lo;
        for (k, &ek) in evs.iter().enumerate() {
            let hi = at(k, x);
            if e <= ek {
                res = lo + (hi - lo) * (e - lo_e) / (ek - lo_e);
                break;
            }
            (lo_e, lo) = (ek, hi);
            res = hi;
        }
        res
    };
    lcc_color::transfer::srgb_to_linear(out.clamp(0.0, 1.0))
}

/// Display value `p` (gamma 2.2, 0..1) after Lightroom's Whites `w` and Blacks `b` (−100..100): each slider's
/// measured shift, straight between 0, ±50 and ±100, summed.
fn lrc_w_b(p: f32, w: f64, b: f64) -> f32 {
    let curves = &lrc().w_b;
    let shift = |s: usize, a: f64| -> f64 {
        if a == 0.0 {
            return 0.0;
        }
        let d = |k: usize| curves.get(s).and_then(|c| c.get(k)).map_or(0.0, |c| c.eval(p as f64) - p as f64);
        match a {
            a if a >= 50.0 => d(2) + (a - 50.0) / 50.0 * (d(3) - d(2)),
            a if a >= 0.0 => a / 50.0 * d(2),
            a if a >= -50.0 => -a / 50.0 * d(1),
            a => d(1) + (-a - 50.0) / 50.0 * (d(0) - d(1)),
        }
    };
    (p as f64 + shift(0, w) + shift(1, b)) as f32
}

/// Running maximum: strong Whites lift the upper tones past white, which must not fold back.
fn monotone(mut lut: Vec<f32>) -> Vec<f32> {
    let mut top = f32::MIN;
    for v in &mut lut {
        top = top.max(*v);
        *v = top;
    }
    lut
}

use lcc_raster::smoothstep as smooth;

#[cfg(test)]
mod tests {
    use super::*;

    /// Independently computed LUTs can differ by rounding in `powf` on the same platform (upstream #4221).
    fn assert_same_lut(actual: &[f32], expected: &[f32]) {
        assert_eq!(actual.len(), expected.len());
        for (i, (&a, &b)) in actual.iter().zip(expected).enumerate() {
            assert!(a.is_finite() && b.is_finite() && (a - b).abs() <= 1e-6, "LUT[{i}]: {a} vs {b}");
        }
    }

    /// A camera curve: 32 knots of `1 − e^(−2x)` from 0.004, each 1.18 times the last.
    fn knots() -> [[f32; 2]; 32] {
        std::array::from_fn(|i| {
            let x = 0.004 * 1.18f32.powi(i as i32);
            [x, 1.0 - (-2.0 * x).exp()]
        })
    }

    #[test]
    fn lrc_look_lightens_shadows_and_midtones_and_keeps_black_and_white() {
        assert_eq!(lrc_look(0.0), 0.0);
        assert_eq!(lrc_look(1.0), 1.0);
        assert_eq!(lrc_look(3.0), 3.0);
        for y in [f32::NAN, -1.0, f32::NEG_INFINITY] {
            assert_eq!(lrc_look(y), 0.0);
        }
        let gain = |y: f32| (lrc_look(y) / y).log2();
        assert!((gain(2f32.powf(-7.0)) - 0.695).abs() < 0.01, "shadows: {}", gain(2f32.powf(-7.0)));
        assert!((gain(0.18) - 0.30).abs() < 0.03, "grey: {}", gain(0.18));
        assert!(gain(0.95) < 0.02 && gain(1e-6) > 0.3);
        let mut previous = 0.0;
        for i in 0..4000 {
            let v = lrc_look(2f32.powf(-16.0 + 16.0 * i as f32 / 3999.0));
            assert!(v >= previous && v <= 1.0, "{i}: {v} after {previous}");
            previous = v;
        }
        // process 9 draws a raw under a profile without a tone curve with Lightroom's base tone, whatever the camera
        // JPEG's; earlier processes keep the camera's
        let knots = std::array::from_fn(|i| {
            let x = 0.002 * 1.25f32.powi(i as i32);
            [x, 1.0 - (-2.0 * x).exp()]
        });
        let plain = CameraTone::new(knots).unwrap();
        let curve = plain.under_default_curve();
        let (v7, v9) = (ToneMap::camera(&curve, 0.0, 0.0, 0.0), ToneMap::camera_lrc(&curve, 0.0, 0.0, 0.0, 1.0));
        for y in [0.002f32, 0.02, 0.1, 0.18, 0.5, 0.9] {
            assert!((v9.apply(y) - lrc_base(y)).abs() < 2e-3, "{y}: {} vs {}", v9.apply(y), lrc_base(y));
        }
        assert!((v9.apply(0.1) - v7.apply(0.1)).abs() > 0.02, "not the camera's tone");
        let other = CameraTone::new(std::array::from_fn(|i| {
            let x = 0.002 * 1.25f32.powi(i as i32);
            [x, 1.0 - (-4.0 * x).exp()]
        }))
        .unwrap()
        .under_default_curve();
        assert!((ToneMap::camera_lrc(&other, 0.0, 0.0, 0.0, 1.0).apply(0.1) - v9.apply(0.1)).abs() < 1e-6);
        // any other curve (a profile's own, a look fitted to the camera JPEG alone) gets no look
        assert!(curve.has_default_curve() && !plain.has_default_curve());
        assert!((ToneMap::camera_lrc(&plain, 0.0, 0.0, 0.0, 1.0).apply(0.1) - v7.apply(0.1)).abs() < 1e-4);
        // the mark travels through serialisation (smart previews); older files have none
        let back: CameraTone = serde_json::from_value(serde_json::to_value(curve).unwrap()).unwrap();
        assert_eq!(back, curve);
        assert!(!serde_json::to_value(plain).unwrap().as_object().unwrap().contains_key("default_curve"));
        let old: CameraTone = serde_json::from_value(serde_json::json!({"knots": knots})).unwrap();
        assert!(!old.has_default_curve());
    }

    #[test]
    fn camera_curve_preserves_black_and_extends_headroom() {
        let knots = std::array::from_fn(|i| {
            let x = 0.005 * 1.15f32.powi(i as i32);
            [x, 1.0 - (-3.0 * x).exp()]
        });
        let curve = CameraTone::new(knots).unwrap();
        let base = ToneMap::camera(&curve, 0.0, 0.0, 0.0);
        assert_eq!(base.apply(0.0), 0.0);
        assert!(base.apply(0.1) < base.apply(0.2));
        let mut previous = 0.0;
        for i in 0..2000 {
            let y = 1e-6 * 1.01f32.powi(i);
            let v = base.apply(y);
            assert!((0.0..=1.0).contains(&v));
            assert!(v >= previous - 1e-6);
            previous = v;
        }
        assert!((base.apply(0.1) - curve.apply(0.1)).abs() < 0.001);
        assert!(ToneMap::camera(&curve, 50.0, 0.0, 0.0).apply(0.3) > base.apply(0.3));
        let mut invalid = knots;
        invalid[1][0] = invalid[0][0];
        assert!(CameraTone::new(invalid).is_none());
        assert!(serde_json::from_value::<CameraTone>(serde_json::json!({"knots": invalid})).is_err());
    }

    #[test]
    fn rolloff_joins_the_curve_smoothly_and_never_reaches_white() {
        let curve = CameraTone::new(knots()).unwrap();
        let last = curve.knots()[31];
        // the camera's curve up to the last knot
        for i in 0..200 {
            let y = last[0] * i as f32 / 199.0;
            assert_eq!(curve.apply_rolloff(y), curve.apply(y), "{y}");
        }
        // continuous, with the slope of the last segment, at the knot
        let a = curve.knots()[30];
        let slope = (last[1] - a[1]) / (last[0] - a[0]);
        let h = last[0] * 1e-3;
        let after = (curve.apply_rolloff(last[0] + h) - curve.apply_rolloff(last[0])) / h;
        assert!((after - slope).abs() < 0.02 * slope, "{after} vs {slope}");
        // monotone, below white, and slower to close on it than the V1–V7 extension
        let mut previous = last[1];
        for i in 1..3000 {
            let y = last[0] * 1.005f32.powi(i);
            let o = curve.apply_rolloff(y);
            assert!(o >= previous && o < 1.0, "{y}: {o}");
            assert!(o <= curve.apply(y) + 1e-6, "{y}");
            previous = o;
        }
        assert!(1.0 - curve.apply_rolloff(last[0] * 8.0) > 4.0 * (1.0 - curve.apply(last[0] * 8.0)));
        // a steep last segment joins with its own slope, and a last knot next to white without a step
        for top in [0.9, 0.99995, 1.0 - f32::EPSILON] {
            let mut k = knots();
            k[31] = [k[30][0] * 1.01, top];
            let c = CameraTone::new(k).unwrap();
            let slope = (k[31][1] - k[30][1]) / (k[31][0] - k[30][0]);
            assert!(slope > 16.0 || top < 0.99, "{slope}");
            let mut prev = c.apply_rolloff(k[31][0]);
            assert_eq!(prev, top);
            for i in 1..2000 {
                let o = c.apply_rolloff(k[31][0] * 1.0001f32.powi(i));
                assert!(o.is_finite() && o >= prev && o <= 1.0, "{top} {i}: {o} < {prev}");
                prev = o;
            }
            if top == 0.9 {
                let h = k[31][0] * 1e-5;
                let after = (c.apply_rolloff(k[31][0] + h) - top) / h;
                assert!((after - slope).abs() < 0.02 * slope, "{after} vs {slope}");
            }
        }
        // a flat or shallow last segment joins with its own slope (not the 0.1 floor of the V1–V7
        // extension) and still closes on white further up
        for s in [0.0f32, 0.05] {
            let mut k = knots();
            k[31][1] = k[30][1] + s * (k[31][0] - k[30][0]);
            let c = CameraTone::new(k).unwrap();
            let (x, top) = (k[31][0], k[31][1]);
            let h = x * 1e-4;
            let after = (c.apply_rolloff(x + h) - top) / h;
            assert!((after - s).abs() < 0.01, "{s}: right slope {after}");
            let mut prev = top;
            for i in 1..3000 {
                let o = c.apply_rolloff(x * 1.005f32.powi(i));
                assert!(o.is_finite() && o >= prev && o <= 1.0, "{s} {i}: {o} < {prev}");
                prev = o;
            }
            assert!(1.0 - c.apply_rolloff(x * 64.0) < (1.0 - top) / 4.0, "{s}");
            for y in [f32::MAX, f32::INFINITY] {
                assert!((0.0..=1.0).contains(&c.apply_rolloff(y)), "{s} {y}");
            }
        }
        // hostile input
        for y in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0, 0.0, f32::MAX] {
            let o = curve.apply_rolloff(y);
            assert!(o.is_finite() && (0.0..=1.0).contains(&o), "{y}: {o}");
        }
        // the tone map built from it is monotone and bounded, SDR and HDR
        for peak in [1.0f32, 4.0] {
            let t = ToneMap::camera_rolloff_hdr(&curve, 0.0, 0.0, 0.0, peak);
            let mut prev = -1.0;
            for i in 0..2400 {
                let o = t.apply(1e-5 * 1.01f32.powi(i));
                assert!((0.0..=peak).contains(&o) && o >= prev - 1e-6, "{peak} {i}: {o}");
                prev = o;
            }
        }
    }

    #[test]
    fn generic_rolloff_joins_the_curve_smoothly_and_never_reaches_white() {
        for (c, w, b) in [(0.0, 0.0, 0.0), (100.0, 100.0, -100.0), (-100.0, -100.0, 100.0), (50.0, -30.0, -40.0), (0.0, -100.0, 0.0)] {
            for peak in [1.0f32, 4.0] {
                let (clip, roll) = (ToneMap::hdr(c, w, b, peak), ToneMap::rolloff_hdr(c, w, b, peak));
                let (clip, roll) = (clip.lut(), roll.lut());
                // the generic curve up to the knee, never brighter past it
                let join = roll.iter().zip(clip).position(|(r, c)| r != c).expect("the shoulder starts inside the table");
                assert!(join > 2 && roll[join] < clip[join], "{c} {w} {b} {peak}: {join}");
                for (i, (r, c)) in roll.iter().zip(clip).enumerate() {
                    assert!(*r <= c + 1e-6, "{c} {w} {b} {peak} {i}: {r} > {c}");
                }
                // same value and slope at the join: the step across it is the step before it
                let (before, across) = (roll[join - 1] - roll[join - 2], roll[join] - roll[join - 1]);
                assert!((across / before - 1.0).abs() < 0.02, "{c} {w} {b} {peak}: {before} then {across}");
                // monotone, and below white where the V1–V7 curve clips (SDR) or lifts to `peak` (HDR)
                assert!(roll.windows(2).all(|p| p[1] >= p[0] - 1e-6), "{c} {w} {b} {peak}");
                if peak == 1.0 {
                    assert_eq!(clip[LUT_N - 1], 1.0);
                    // close to it at the top of the table at default settings (10 EV over grey);
                    // Whites −100 moves the white point, and so the shoulder, up 1.6 stops
                    let top = roll[LUT_N - 1];
                    assert!(top < 1.0 && (top > 0.999 || w < 0.0), "{c} {w} {b}: {top}");
                }
            }
        }
        // no kink where V1–V7 clip: there the clipped curve stops rising at once
        let (clip, roll) = (ToneMap::new(0.0, 0.0, 0.0), ToneMap::rolloff_hdr(0.0, 0.0, 0.0, 1.0));
        let kink = |lut: &[f32]| lut.windows(3).filter(|p| p[1] - p[0] > 1e-5).map(|p| 1.0 - (p[2] - p[1]) / (p[1] - p[0])).fold(0.0f32, f32::max);
        assert!(kink(clip.lut()) > 0.9);
        assert!(kink(roll.lut()) < 0.05, "{}", kink(roll.lut()));
        // hostile input (NaN passes through `ToneMap::apply` as on every curve)
        for y in [f32::INFINITY, f32::NEG_INFINITY, -1.0, 0.0, f32::MAX, f32::MIN_POSITIVE] {
            let o = roll.apply(y);
            assert!(o.is_finite() && (0.0..=1.0).contains(&o), "{y}: {o}");
        }
    }

    #[test]
    fn monotone_and_bounded() {
        for (c, w, b) in [(0.0, 0.0, 0.0), (100.0, 100.0, -100.0), (-100.0, -100.0, 100.0), (50.0, -30.0, -40.0)] {
            let t = ToneMap::new(c, w, b);
            let mut prev = -1.0;
            for i in 0..2000 {
                let y = 1e-5 * 1.012f32.powi(i);
                let o = t.apply(y);
                assert!((0.0..=1.0).contains(&o));
                assert!(o >= prev - 1e-6, "{c} {w} {b} at {y}: {o} < {prev}");
                prev = o;
            }
        }
    }

    #[test]
    fn hdr_is_sdr_at_peak_one_and_reaches_peak() {
        for (c, w, b) in [(0.0, 0.0, 0.0), (100.0, 100.0, -100.0), (-100.0, -100.0, 100.0), (50.0, -30.0, -40.0)] {
            assert_same_lut(ToneMap::hdr(c, w, b, 1.0).lut(), ToneMap::new(c, w, b).lut());
            for peak in [2.0f32, 8.0, 32.0] {
                let sdr = ToneMap::new(c, w, b);
                let t = ToneMap::hdr(c, w, b, peak);
                let mut prev = -1.0;
                for i in 0..2400 {
                    let y = 1e-5 * 1.01f32.powi(i);
                    let o = t.apply(y);
                    assert!((0.0..=peak).contains(&o), "{c} {w} {b} {peak} at {y}: {o}");
                    assert!(o >= prev - 1e-6, "{c} {w} {b} {peak} at {y}: {o} < {prev}");
                    prev = o;
                    if y <= GREY * 2f32.powf(0.9) {
                        assert!((o - sdr.apply(y)).abs() < 1e-6, "midtones differ at {y}");
                    }
                }
                assert!(t.apply(4.0) > sdr.apply(4.0));
                if (c, w, b) == (0.0, 0.0, 0.0) {
                    assert!(t.apply(GREY * 2f32.powf(LUT_MAX_EV)) > peak * 0.99, "{peak}");
                }
            }
        }
        // a broken peak falls back to SDR
        assert_same_lut(ToneMap::hdr(0.0, 0.0, 0.0, f32::NAN).lut(), ToneMap::new(0.0, 0.0, 0.0).lut());
    }

    #[test]
    fn display_hdr_passes_hdr_sources_and_keeps_sdr() {
        assert_same_lut(ToneMap::display_hdr(20.0, 10.0, -5.0, 1.0).lut(), ToneMap::display(20.0, 10.0, -5.0).lut());
        let t = ToneMap::display_hdr(0.0, 0.0, 0.0, 8.0);
        for i in 1..=90 {
            let y = i as f32 / 100.0;
            assert!((t.apply(y) - y).abs() < 2e-3, "{y} -> {}", t.apply(y));
        }
        // 0.90 to 1.0 and a little past it: the shoulder only compresses (slope 1 where it starts at 0.95, an exponential
        // towards the peak: it takes away at most d^2 / (2 (peak - 0.95)) at d over 0.95), at any HDR peak
        for peak in [2.0f32, 4.0, 8.0, 32.0] {
            let t = ToneMap::display_hdr(0.0, 0.0, 0.0, peak);
            for i in 90..=105 {
                let y = i as f32 / 100.0;
                let (o, d) = (t.apply(y), (y - 0.95).max(0.0));
                assert!(o <= y + 1e-4, "peak {peak}: {y} -> {o} is above its input");
                assert!(y - o <= d * d / (2.0 * (peak - 0.95)) + 1e-3, "peak {peak}: {y} -> {o} loses more than the shoulder takes");
            }
            let w = t.apply(1.0);
            assert!(w > 0.998 - 0.1 / peak, "peak {peak}: SDR white renders {w}");
        }
        // a small peak leaves little room for it: SDR white 1.0 renders as 0.9925 at peak 1.1 (docs/process-versions.md keeps
        // the shoulder's look; this pins it so a change is a decision)
        let low = ToneMap::display_hdr(0.0, 0.0, 0.0, 1.1).apply(1.0);
        assert!((low - 0.9925).abs() < 5e-4, "{low}");
        let mut prev = 0.0;
        for i in 1..2000 {
            let o = t.apply(i as f32 / 100.0);
            assert!(o >= prev - 1e-6 && o <= 8.0);
            prev = o;
        }
        assert!(t.apply(3.0) > 2.0 && t.apply(3.0) < 3.0);
    }

    #[test]
    fn display_identity_and_monotone() {
        let t = ToneMap::display(0.0, 0.0, 0.0);
        // up to and including white (issue #1945: 1.0 came out as 0.9875, 8-bit 255 as 254); the
        // tolerance is the LUT's interpolation next to the clip at 1.0, far below an 8-bit level
        for i in 1..=100 {
            let y = i as f32 / 100.0;
            assert!((t.apply(y) - y).abs() < 1e-3, "{y} -> {}", t.apply(y));
        }
        assert_eq!(t.apply(4.0), 1.0, "neutral values pushed above white clip");
        for (c, w, b) in [(100.0, 100.0, -100.0), (-100.0, -100.0, 100.0), (60.0, -40.0, 30.0)] {
            let t = ToneMap::display(c, w, b);
            let mut prev = -1.0;
            for i in 0..1000 {
                let o = t.apply(i as f32 / 500.0);
                assert!(o >= prev - 1e-5, "{c} {w} {b}");
                prev = o;
            }
        }
        let c = ToneMap::display(60.0, 0.0, 0.0);
        assert!(c.apply(0.05) < 0.05 && c.apply(0.7) > 0.7);
    }

    #[test]
    fn display_shoulder_stays_on_edited_curves() {
        // The short shoulder is part of the V1 look of edited curves (docs/process-versions.md);
        // only neutral settings are the identity.
        for (c, w, b) in [(20.0, 0.0, 0.0), (0.0, 10.0, 0.0), (0.0, 0.0, -5.0)] {
            let t = ToneMap::display(c, w, b);
            let o = t.apply(1.0);
            assert!(o < 0.999 && o > 0.95, "{c} {w} {b}: {o}");
        }
    }

    #[test]
    fn sliders_move_the_right_way() {
        let base = ToneMap::new(0.0, 0.0, 0.0);
        let contrast = ToneMap::new(60.0, 0.0, 0.0);
        assert!(contrast.apply(0.05) < base.apply(0.05));
        assert!(contrast.apply(0.8) > base.apply(0.8));
        assert!(ToneMap::new(0.0, 60.0, 0.0).apply(0.8) > base.apply(0.8));
        assert!(ToneMap::new(0.0, 0.0, -60.0).apply(0.01) < base.apply(0.01));
        assert!(ToneMap::new(0.0, 0.0, 60.0).apply(0.01) > base.apply(0.01));
    }

    #[test]
    fn default_raw_camera_tone_follows_the_default_tone_curve() {
        let (camera, default) = (CameraTone::default_raw().unwrap(), ToneMap::new(0.0, 0.0, 0.0));
        for ev in [-8.0f32, -6.0, -4.0, -2.0, -1.0, 0.0, 1.0, 2.0, 2.5] {
            let y = GREY * 2f32.powf(ev);
            let (a, b) = (camera.apply(y), default.apply(y));
            assert!((a - b).abs() <= 0.01 * b.max(0.01), "{ev} EV: {a} vs {b}");
        }
    }

    /// sRGB-encoded output of `map` for an sRGB-encoded grey `x` under an Exposure gain of `ev`.
    fn shown(map: &ToneMap, x: f32, ev: f32) -> f32 {
        lcc_color::transfer::linear_to_srgb(map.apply(lcc_color::transfer::srgb_to_linear(x) * ev.exp2()))
    }

    /// V16's display tone map is the file itself at neutral settings.
    #[test]
    fn display_lrc_is_identity_when_neutral() {
        let map = ToneMap::display_lrc(0.0, 0.0, 0.0, 0.0);
        for i in 0..=50 {
            let x = i as f32 / 50.0;
            assert!((shown(&map, x, 0.0) - x).abs() < 0.002, "at {x}: {}", shown(&map, x, 0.0));
        }
    }

    /// Exposure up on a JPEG rolls the highlights off as Lightroom Classic does (the wedge it was measured on),
    /// where the V7 tone map's gain clips them; and Whites and Blacks land on Lightroom's levels.
    #[test]
    fn display_lrc_follows_the_wedge() {
        for (k, &ev) in lrc_tables::EXP_EV.iter().enumerate() {
            let map = ToneMap::display_lrc(0.0, 0.0, 0.0, ev as f64);
            for (i, &x) in lrc_tables::EXP_X.iter().enumerate() {
                let want = lrc_tables::EXP_Y[k][i];
                let got = shown(&map, x, ev);
                assert!((got - want).abs() < 0.004, "Exposure +{ev} at {x}: {got} vs Lightroom {want}");
            }
        }
        // the V7 map at +2 EV: a light grey patch clips to white, Lightroom keeps it below
        let (x, want) = (lrc_tables::EXP_X[19], lrc_tables::EXP_Y[2][19]);
        let old = shown(&ToneMap::display(0.0, 0.0, 0.0), x, 2.0);
        assert!((old - want).abs() > 0.05, "the old gain is off at {x}: {old} vs {want}, or this proves nothing");
        for (s, name) in [(0, "Whites"), (1, "Blacks")] {
            for (k, amount) in [-100.0, -50.0, 50.0, 100.0].into_iter().enumerate() {
                let map = if s == 0 { ToneMap::display_lrc(0.0, amount, 0.0, 0.0) } else { ToneMap::display_lrc(0.0, 0.0, amount, 0.0) };
                for (i, &x) in lrc_tables::EXP_X.iter().enumerate() {
                    let p = (lrc_tables::WB_P[i] + lrc_tables::WB_SHIFT[s][k][i]).clamp(0.0, 1.0);
                    let want = lcc_color::transfer::linear_to_srgb(p.powf(2.2));
                    let got = shown(&map, x, 0.0);
                    assert!((got - want).abs() < 0.004, "{name} {amount} at {x}: {got} vs Lightroom {want}");
                }
            }
        }
    }

    fn lstar(y: f32) -> f32 {
        let f = if y > 216.0 / 24389.0 { y.cbrt() } else { (24389.0 / 27.0 * y + 16.0) / 116.0 };
        116.0 * f - 16.0
    }

    /// Lightroom Classic's Contrast +45 and +63 on a grey chart of our own (round 13: 18 greys from −8 to +2.2 EV,
    /// ProPhoto exports converted by their ICC profile; L* change from the unadjusted chart). It pivots about a
    /// third of a stop over grey and darkens the deep tones more than V16's old S-curve did (+45 at −3.2 EV: −5.6 L*,
    /// the old curve −3.6).
    #[test]
    fn display_lrc_contrast_follows_lightroom() {
        const LRC: [(f64, [f32; 18]); 2] = [
            (45.0, [-0.4, -0.6, -0.7, -1.1, -1.8, -2.4, -3.8, -4.8, -5.6, -5.6, -5.3, -5.0, -4.3, -2.5, 0.1, 2.8, 3.7, 2.1]),
            (63.0, [-0.5, -0.7, -1.0, -1.5, -2.2, -3.3, -4.9, -6.6, -7.6, -7.8, -7.6, -7.2, -5.8, -3.5, 0.2, 4.0, 5.1, 2.8]),
        ];
        for (contrast, want) in LRC {
            let map = ToneMap::display_lrc(contrast, 0.0, 0.0, 0.0);
            for (i, want) in want.into_iter().enumerate() {
                let y = GREY * 2f32.powf(-8.0 + 0.6 * i as f32);
                let got = lstar(map.apply(y)) - lstar(y);
                assert!((got - want).abs() < 0.5, "Contrast +{contrast} at {:+.1} EV: L* {got:+.2} vs Lightroom {want:+.1}", -8.0 + 0.6 * i as f32);
            }
        }
    }

    /// A raw under V16 takes the same Contrast as a JPEG, on top of its camera curve; V8 keeps its own.
    #[test]
    fn v9_raw_contrast_is_lightrooms() {
        let knots = std::array::from_fn(|i| {
            let x = 0.002 * 1.25f32.powi(i as i32);
            [x, 1.0 - (-2.0 * x).exp()]
        });
        for curve in [CameraTone::new(knots).unwrap(), CameraTone::new(knots).unwrap().under_default_curve()] {
            let flat = ToneMap::camera_lrc(&curve, 0.0, 0.0, 0.0, 1.0);
            let both = ToneMap::camera_lrc(&curve, 45.0, 0.0, 0.0, 1.0);
            let jpeg = ToneMap::display_lrc(45.0, 0.0, 0.0, 0.0);
            for ev in [-6.0f32, -4.0, -2.0, -1.0, 0.0, 0.5] {
                let y = GREY * 2f32.powf(ev);
                let (got, want) = (both.apply(y), jpeg.apply(flat.apply(y)));
                assert!((got - want).abs() < 0.003, "{ev:+} EV: {got} vs {want}");
            }
            let v8 = ToneMap::camera_rolloff_hdr(&curve, 45.0, 0.0, 0.0, 1.0);
            let old = ToneMap::display(45.0, 0.0, 0.0);
            let y = GREY * 2f32.powf(-3.0);
            assert!((v8.apply(y) - old.apply(ToneMap::camera_rolloff_hdr(&curve, 0.0, 0.0, 0.0, 1.0).apply(y))).abs() < 0.003, "V8 unchanged");
            let v8_flat = ToneMap::camera_rolloff_hdr(&curve, 0.0, 0.0, 0.0, 1.0).apply(y);
            let (v9_gain, v8_gain) = (both.apply(y) / flat.apply(y), v8.apply(y) / v8_flat);
            assert!(v9_gain < v8_gain - 0.02, "V9 darkens the deep tones more: {v9_gain} vs V8 {v8_gain}");
        }
    }

    /// Lightroom Classic's base tone as measured (8 Nov 2026, LrC zero-slider exports of our own R5 C frames): black at
    /// black, grey near L* 75, rising everywhere, and closing on white smoothly above the measured range.
    #[test]
    fn lrc_base_is_lightrooms_measured_base_tone() {
        let lstar = |y: f32| if y > 0.008856 { 116.0 * y.cbrt() - 16.0 } else { 903.3 * y };
        for y in [0.0, -1.0, f32::NAN, f32::NEG_INFINITY] {
            assert_eq!(lrc_base(y), 0.0);
        }
        assert_eq!(lrc_base(f32::INFINITY), 1.0);
        // measured points (log2 scene luminance → LrC display luminance)
        for (ev, want) in [(-7.86f32, 0.00363), (-5.04, 0.0521), (-3.34, 0.265), (-2.21, 0.562), (-1.08, 0.8186), (-0.52, 0.905)] {
            let got = lrc_base(ev.exp2());
            assert!((lstar(got) - lstar(want)).abs() < 0.5, "{ev} EV: {got} vs {want}");
        }
        let mut previous = 0.0;
        for i in 0..6000 {
            let v = lrc_base(2f32.powf(-16.0 + 20.0 * i as f32 / 5999.0));
            assert!(v.is_finite() && v >= previous && v < 1.0, "{i}: {v} after {previous}");
            previous = v;
        }
        // the shoulder: no step where the table ends, white within about a stop above it
        let end = LRC_BASE_FROM + (LRC_BASE.len() - 1) as f32 * LRC_BASE_STEP;
        let (below, at, above) = (lrc_base((end - 0.01).exp2()), lrc_base(end.exp2()), lrc_base((end + 0.01).exp2()));
        assert!((above - at).abs() < 2e-3 && (at - below).abs() < 2e-3, "{below} {at} {above}");
        assert!(lrc_base((end + 1.5).exp2()) > 0.99);
    }

    /// Hostile sliders still make a finite, rising table.
    #[test]
    fn display_lrc_with_hostile_sliders() {
        for (c, w, b, e) in [(f64::NAN, f64::NAN, f64::INFINITY, f64::NAN), (100.0, 1e9, -1e9, 1e9), (-100.0, -100.0, 100.0, -1e9)] {
            let map = ToneMap::display_lrc(c, w, b, e);
            let mut prev = 0.0;
            for &v in map.lut() {
                assert!(v.is_finite() && v >= prev && v <= 1.0, "{c} {w} {b} {e}: {v}");
                prev = v;
            }
        }
    }

    #[test]
    fn rgb_contrast_matches_full_tone_map_on_neutral_values_and_deepens_channel_separation() {
        for (c, w, b, peak) in [(50.0, 20.0, -40.0, 1.0), (-45.0, -15.0, 35.0, 1.0), (60.0, 10.0, -30.0, 4.0)] {
            let base = ToneMap::hdr(0.0, w, 0.0, peak);
            let full = ToneMap::hdr(c, w, b, peak);
            let rc = RgbContrast::new(&base, &full, b, peak);
            let mut prev = -1.0f32;
            for ev in [-8.0f32, -5.0, -3.0, -1.5, -0.5, 0.0, 0.5, 1.2, 2.0] {
                let y = GREY * 2f32.powf(ev);
                let u = base.apply(y);
                let got = rc.apply(u);
                let want = full.apply(y);
                assert!(got >= prev - 1e-5, "{c} {w} {b} at {ev} EV: {got} < {prev}");
                assert!((got - want).abs() < 2e-3, "{c} {w} {b} at {ev} EV: got {got}, want {want}");
                prev = got;
            }
            if b > 0.0 {
                assert!(rc.apply(0.0) > 0.0, "positive blacks lift a zero channel");
            } else {
                assert_eq!(rc.apply(0.0), 0.0);
            }
        }
        // Chromatic shadow/midtone pixel: positive Contrast + negative Blacks widens the R:B ratio
        // compared to uniform luminance scaling.
        let base = ToneMap::new(0.0, 0.0, 0.0);
        let full = ToneMap::new(60.0, 0.0, -50.0);
        let rc = RgbContrast::new(&base, &full, -50.0, 1.0);
        let rgb = [0.28f32, 0.14, 0.03];
        let yl = 0.2627 * rgb[0] + 0.6780 * rgb[1] + 0.0593 * rgb[2];
        let o_lum = full.apply(yl);
        let d_lum = rgb.map(|v| v * o_lum / yl);
        let o_base = base.apply(yl);
        let d_rgb = rgb.map(|v| rc.apply(v * o_base / yl));
        assert!(d_rgb[0] > d_lum[0] && d_rgb[2] < d_lum[2], "RGB contrast separates bright and dark channels: rgb={d_rgb:?} vs lum={d_lum:?}");
    }

    #[test]
    fn rgb_contrast_handles_hostile_inputs_without_panicking_or_nans() {
        let base = ToneMap::new(0.0, 0.0, 0.0);
        let full = ToneMap::new(30.0, 0.0, 20.0);
        for peak in [0.0f32, -1.0, f32::NAN, f32::INFINITY, 1.0] {
            let rc = RgbContrast::new(&base, &full, f64::NAN, peak);
            assert!(rc.apply(f32::NAN).is_finite());
            assert!(rc.apply(f32::NEG_INFINITY).is_finite());
            assert!(rc.apply(-0.5).is_finite());
            assert!(rc.apply(0.5).is_finite());
        }
    }

    /// Contrast, Whites and Blacks settings the shared-code tests walk: each alone at both signs and a few mixes.
    const SLIDER_SETS: [(f64, f64, f64); 9] = [
        (30.0, 0.0, 0.0),
        (-30.0, 0.0, 0.0),
        (0.0, 40.0, 0.0),
        (0.0, -40.0, 0.0),
        (0.0, 0.0, 40.0),
        (0.0, 0.0, -40.0),
        (100.0, 100.0, -100.0),
        (-100.0, -100.0, 100.0),
        (60.0, -40.0, 30.0),
    ];

    #[test]
    fn adjust_is_the_display_response_up_to_the_shoulder() {
        // `adjust` and `display_hdr` share one response (`tone_response`); `display` adds the table's interpolation
        // and, above 0.95, the shoulder
        for (c, w, b) in SLIDER_SETS {
            let display = ToneMap::display(c, w, b);
            for i in 1..=90 {
                let y = i as f32 / 100.0;
                let (a, d) = (ToneMap::adjust(y, c, w, b), display.apply(y));
                if a >= 0.94 {
                    continue; // the shoulder starts at 0.95
                }
                assert!((a - d).abs() < 2e-3, "{c} {w} {b} at {y}: adjust {a}, display {d}");
            }
        }
    }

    #[test]
    fn adjust_has_no_jump_at_white_as_a_slider_leaves_zero() {
        // (the base-curve path, `ToneMap::film`, uses `adjust`: its look must not step as a slider leaves zero)
        for (c, w, b) in [(0.01, 0.0, 0.0), (-0.01, 0.0, 0.0), (0.0, 0.01, 0.0), (0.0, -0.01, 0.0), (0.0, 0.0, 0.01), (0.0, 0.0, -0.01)] {
            for y in [0.5f32, 0.9, 0.95, 0.999, 1.0] {
                let (moved, still) = (ToneMap::adjust(y, c, w, b), ToneMap::adjust(y, 0.0, 0.0, 0.0));
                assert_eq!(still, y, "neutral sliders are the identity");
                assert!((moved - still).abs() < 1e-3, "{c} {w} {b} at {y}: {moved} vs {still}");
            }
        }
    }

    #[test]
    fn only_exactly_zero_sliders_are_neutral() {
        assert!(sliders_neutral(0.0, 0.0, 0.0) && sliders_neutral(-0.0, 0.0, -0.0));
        for (c, w, b) in [(1e-9, 0.0, 0.0), (0.0, -1e-9, 0.0), (0.0, 0.0, f64::MIN_POSITIVE), (f64::NAN, 0.0, 0.0)] {
            assert!(!sliders_neutral(c, w, b), "{c} {w} {b}");
        }
        for y in [0.0f32, 0.3, 1.0, 1.7] {
            assert_eq!(ToneMap::adjust(y, 0.0, -0.0, 0.0), y);
        }
    }

    #[test]
    fn the_hdr_lift_is_one_function_every_builder_uses() {
        let (peak, top) = (4.0f32, 5.0f32);
        // SDR (peak 1): the value itself, however far over white and wherever it is
        for (o, ev) in [(0.0f32, -3.0f32), (0.5, 2.0), (1.0, 10.0), (1.7, 5.0)] {
            assert_eq!(hdr_lift(o, 1.0, top, ev), o);
        }
        // below where it starts, and where it starts: nothing added
        for ev in [-10.0f32, 0.0, 1.4, HDR_FROM_EV] {
            assert_eq!(hdr_lift(0.8, peak, top, ev), 0.8, "{ev}");
        }
        // past `top` the whole headroom, never above the peak, rising in between
        // halfway along the smoothstep (3.25 EV, between 1.5 and 5) half the headroom (peak - 1 = 3) is added
        assert!((hdr_lift(0.9, peak, top, 3.25) - 2.4).abs() < 1e-6);
        assert_eq!(hdr_lift(1.0, peak, top, top), peak);
        assert_eq!(hdr_lift(3.9, peak, top, 9.0), peak);
        let mut prev = 0.0;
        for i in 0..=100 {
            let o = hdr_lift(0.9, peak, top, HDR_FROM_EV + (top - HDR_FROM_EV) * i as f32 / 100.0);
            assert!(o >= prev && o <= peak, "{i}: {o}");
            prev = o;
        }
        // the end of the lift moves with the white point (Whites) and the headroom, and is at least half a stop on
        assert!(hdr_top(white_ev(-100.0), 4.0) > hdr_top(white_ev(0.0), 4.0));
        assert!(hdr_top(white_ev(0.0), 8.0) > hdr_top(white_ev(0.0), 4.0));
        assert_eq!(hdr_top(-20.0, 1.0), HDR_FROM_EV + 0.5);
    }

    #[test]
    fn every_builder_lifts_alike_matches_sdr_below_the_start_and_reaches_the_peak() {
        let curve = CameraTone::new(knots()).unwrap();
        // (no Contrast: the generic curve scales its EV axis by it, which moves where the lift starts in the table)
        for (c, w, b) in [(0.0, 0.0, 0.0), (0.0, 30.0, -20.0)] {
            let peak = 4.0f32;
            let pairs: [(&str, ToneMap, ToneMap); 4] = [
                ("camera", ToneMap::camera_hdr(&curve, c, w, b, 1.0), ToneMap::camera_hdr(&curve, c, w, b, peak)),
                ("camera rolloff", ToneMap::camera_rolloff_hdr(&curve, c, w, b, 1.0), ToneMap::camera_rolloff_hdr(&curve, c, w, b, peak)),
                ("generic", ToneMap::hdr(c, w, b, 1.0), ToneMap::hdr(c, w, b, peak)),
                ("generic rolloff", ToneMap::rolloff_hdr(c, w, b, 1.0), ToneMap::rolloff_hdr(c, w, b, peak)),
            ];
            for (name, sdr, hdr) in pairs {
                for i in 0..LUT_N {
                    let ev = lut_ev(i);
                    if ev < HDR_FROM_EV - 0.2 {
                        assert_eq!(hdr.lut()[i], sdr.lut()[i], "{name} {c} {w} {b}: {ev} EV is under the lift's start");
                    }
                }
                assert!((hdr.lut()[LUT_N - 1] - peak).abs() < 2e-3, "{name}: the table ends at the peak, {}", hdr.lut()[LUT_N - 1]);
                assert!(hdr.lut().iter().all(|v| (0.0..=peak).contains(v)), "{name}");
            }
        }
    }

    #[test]
    fn the_hdr_lift_starts_one_and_a_half_stops_over_grey_and_not_before() {
        // The lift is documented to start at 1.5 EV over grey (`ToneMap::hdr`, `ToneMap::camera_hdr`: "midtones match the
        // SDR render up to 1.5 EV"): equal to the SDR table just below it and above it from just past it, in every builder.
        let curve = CameraTone::new(knots()).unwrap();
        for peak in [2.0f32, 4.0, 8.0] {
            let builders: [(&str, ToneMap, ToneMap); 4] = [
                ("hdr", ToneMap::hdr(0.0, 0.0, 0.0, 1.0), ToneMap::hdr(0.0, 0.0, 0.0, peak)),
                ("rolloff_hdr", ToneMap::rolloff_hdr(0.0, 0.0, 0.0, 1.0), ToneMap::rolloff_hdr(0.0, 0.0, 0.0, peak)),
                ("camera_hdr", ToneMap::camera_hdr(&curve, 0.0, 0.0, 0.0, 1.0), ToneMap::camera_hdr(&curve, 0.0, 0.0, 0.0, peak)),
                (
                    "camera_rolloff_hdr",
                    ToneMap::camera_rolloff_hdr(&curve, 0.0, 0.0, 0.0, 1.0),
                    ToneMap::camera_rolloff_hdr(&curve, 0.0, 0.0, 0.0, peak),
                ),
            ];
            for (name, sdr, hdr) in builders {
                for i in 0..LUT_N {
                    let ev = lut_ev(i);
                    let (s, h) = (sdr.lut()[i], hdr.lut()[i]);
                    if ev <= 1.45 {
                        assert_eq!(h, s, "{name} peak {peak}: {ev} EV is under 1.5 EV and must match the SDR table");
                    } else if (1.6..=3.0).contains(&ev) {
                        assert!(h > s + 1e-4, "{name} peak {peak}: {ev} EV is past 1.5 EV and must be lifted ({h} vs {s})");
                    }
                }
            }
        }
        // the function itself, with the number written out
        assert_eq!(hdr_lift(0.8, 4.0, 5.0, 1.49), 0.8);
        assert!(hdr_lift(0.8, 4.0, 5.0, 1.6) > 0.8);
    }

    /// The fit's knots as measured (issue #1371): the display-value shift at each knot of `WB_X` for a slider at +100
    /// and -100. Written out here on purpose: a new fit changes these numbers deliberately, a typo in the tables does not.
    const MEASURED_WHITES_UP: [f32; 12] = [0.0, 0.008, 0.061, 0.113, 0.177, 0.243, 0.281, 0.288, 0.236, 0.168, 0.10, 0.06];
    const MEASURED_WHITES_DOWN: [f32; 12] = [0.0, -0.002, -0.005, -0.010, -0.018, -0.031, -0.044, -0.061, -0.088, -0.101, -0.117, -0.115];
    const MEASURED_BLACKS_UP: [f32; 12] = [0.04, 0.085, 0.105, 0.103, 0.098, 0.084, 0.067, 0.050, 0.029, 0.019, 0.008, 0.0];
    const MEASURED_BLACKS_DOWN: [f32; 12] = [-0.06, -0.076, -0.139, -0.189, -0.182, -0.148, -0.120, -0.088, -0.056, -0.037, -0.015, 0.0];

    #[test]
    fn the_whites_and_blacks_response_goes_through_every_measured_knot() {
        // knot positions of the fit (12, from black to white), written out too
        let knots = [0.0f32, 0.075, 0.15, 0.25, 0.35, 0.45, 0.55, 0.65, 0.75, 0.85, 0.925, 1.0];
        assert_eq!(WB_X, knots);
        for (i, &p) in knots.iter().enumerate() {
            let at = |w: f32, b: f32| w_b_shift(p, w, b);
            for (name, got, want) in [
                ("Whites +100", at(1.0, 0.0), MEASURED_WHITES_UP[i]),
                ("Whites -100", at(-1.0, 0.0), MEASURED_WHITES_DOWN[i]),
                ("Blacks +100", at(0.0, 1.0), MEASURED_BLACKS_UP[i]),
                ("Blacks -100", at(0.0, -1.0), MEASURED_BLACKS_DOWN[i]),
            ] {
                assert!((got - want).abs() < 1e-6, "{name} at knot {i} (p = {p}): {got} vs the measured {want}");
            }
            // the two sliders add
            let both = at(0.6, -0.4);
            let sum = 0.6 * MEASURED_WHITES_UP[i] + 0.4 * MEASURED_BLACKS_DOWN[i];
            assert!((both - sum).abs() < 1e-6, "knot {i}: {both} vs {sum}");
        }
    }

    #[test]
    fn the_whites_and_blacks_response_is_smooth_directed_linear_in_the_slider_and_acts_where_it_should() {
        let n = 1000;
        let shift = |w: f32, b: f32, i: usize| w_b_shift(i as f32 / n as f32, w, b);
        for (name, w, b, sign) in
            [("Whites +", 1.0, 0.0, 1.0f32), ("Whites -", -1.0, 0.0, -1.0), ("Blacks +", 0.0, 1.0, 1.0), ("Blacks -", 0.0, -1.0, -1.0)]
        {
            let mut prev = shift(w, b, 0);
            for i in 0..=n {
                let v = shift(w, b, i);
                // direction: a positive slider only ever lifts, a negative one only ever lowers
                assert!(v * sign >= -1e-7, "{name} at {}: {v}", i as f32 / n as f32);
                // smooth: no step between neighbouring samples (the steepest segment of the fit is ~0.7 per unit)
                assert!((v - prev).abs() < 0.003, "{name} jumps at {}: {prev} -> {v}", i as f32 / n as f32);
                prev = v;
                // linear in the slider's size, and the sign picks the table
                let half = shift(w * 0.5, b * 0.5, i);
                assert!((half - v * 0.5).abs() < 1e-6, "{name} at {}: half slider {half} vs half {}", i as f32 / n as f32, v * 0.5);
            }
        }
        // where they act: Whites leave black alone and peak in the upper midtones (the 0.65 knot), Blacks reach black
        // and have nothing left at white
        assert_eq!(shift(1.0, 0.0, 0), 0.0);
        assert_eq!(shift(-1.0, 0.0, 0), 0.0);
        let peak_up = (0..=n).max_by(|&a, &b| shift(1.0, 0.0, a).total_cmp(&shift(1.0, 0.0, b))).unwrap_or(0) as f32 / n as f32;
        assert!((0.55..=0.75).contains(&peak_up), "Whites + peaks at {peak_up}");
        assert!(shift(0.0, 1.0, 0) > 0.03 && shift(0.0, -1.0, 0) < -0.05, "Blacks move black itself");
        assert_eq!(shift(0.0, 1.0, n), 0.0);
        assert_eq!(shift(0.0, -1.0, n), 0.0);
        assert!(shift(0.0, 1.0, 100) > 0.09 && shift(0.0, 1.0, 900).abs() < 0.02, "Blacks act on the lower half and fade towards white");
        // outside 0..1 the response holds its end values
        assert_eq!(w_b_shift(-0.5, 1.0, 0.0), w_b_shift(0.0, 1.0, 0.0));
        assert_eq!(w_b_shift(1.5, 1.0, 0.0), w_b_shift(1.0, 1.0, 0.0));
        // no slider, no shift
        assert_eq!(w_b_shift(0.5, 0.0, 0.0), 0.0);
    }

    /// The largest `f32` below 1.
    fn just_below_one() -> f32 {
        f32::from_bits(1.0f32.to_bits() - 1)
    }

    #[test]
    fn a_camera_curves_knots_stay_below_white_above_black_and_in_order() {
        let ok = knots();
        assert!(CameraTone::new(ok).is_some());
        let with = |i: usize, p: [f32; 2]| {
            let mut k = ok;
            k[i] = p;
            CameraTone::new(k)
        };
        let last = ok[31];
        // a knot must stay below white: 1.0 itself is out (`rolloff_past` needs a positive gap), the float below it in
        assert!(with(31, [last[0], 1.0]).is_none(), "the last knot at white");
        assert!(with(31, [last[0], just_below_one()]).is_some(), "the last knot a float below white");
        assert!(with(31, [last[0], 1.5]).is_none());
        assert!(with(5, [ok[5][0], 1.0]).is_none(), "a knot at white in the middle (the ones after it are not above it)");
        // x strictly increases, from above 0: a first knot at 0, or two at one x, is out
        assert!(with(0, [0.0, 0.0]).is_none(), "a first knot at x = 0");
        assert!(with(0, [f32::MIN_POSITIVE, 0.0]).is_some(), "a first knot just above 0");
        assert!(with(0, [-0.001, 0.0]).is_none());
        assert!(with(7, [ok[6][0], ok[7][1]]).is_none(), "a knot at the previous x");
        assert!(with(7, [f32::from_bits(ok[6][0].to_bits() + 1), ok[7][1]]).is_some(), "a knot a float past the previous x");
        // y never falls (flat is allowed), and starts at or above 0
        assert!(with(7, [ok[7][0], ok[6][1] - 1e-6]).is_none(), "a knot below the previous y");
        assert!(with(7, [ok[7][0], ok[6][1]]).is_some(), "a knot level with the previous y");
        assert!(with(0, [ok[0][0], -1e-9]).is_none(), "a first knot below black");
        assert!(with(0, [ok[0][0], 0.0]).is_some());
        // non-finite in either coordinate, in any knot
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(with(10, [bad, ok[10][1]]).is_none(), "x {bad}");
            assert!(with(10, [ok[10][0], bad]).is_none(), "y {bad}");
            assert!(with(31, [ok[31][0], bad]).is_none(), "last y {bad}");
        }
    }

    #[test]
    fn a_camera_tone_reads_from_json_with_or_without_chroma_and_refuses_a_bad_one() {
        let k = knots();
        let tone = CameraTone::new(k).unwrap();
        // a smart preview written before the chroma curve existed has no `chroma`: the neutral one
        let old = serde_json::from_value::<CameraTone>(serde_json::json!({"knots": k})).unwrap();
        assert_eq!(old.chroma(), &[1.0; CHROMA_N]);
        assert_eq!(old, tone);
        // a chroma curve survives a round trip
        let shaped = tone.with_chroma([0.0, 0.5, 1.0, 1.5, 2.0, 3.0, 3.5, 4.0]).unwrap();
        let back = serde_json::from_str::<CameraTone>(&serde_json::to_string(&shaped).unwrap()).unwrap();
        assert_eq!(back, shaped);
        assert_eq!(back.chroma()[7], 4.0);
        // out of 0..=4, the wrong length, null, and a bad curve are all errors, never a clamped curve
        let chroma = |c: serde_json::Value| serde_json::from_value::<CameraTone>(serde_json::json!({"knots": k, "chroma": c}));
        assert!(chroma(serde_json::json!([1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 4.1])).is_err(), "a chroma over 4");
        assert!(chroma(serde_json::json!([1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, -0.1])).is_err(), "a negative chroma");
        assert!(chroma(serde_json::json!([1.0, 1.0, 1.0])).is_err(), "a short chroma curve");
        assert!(chroma(serde_json::json!([1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, null])).is_err(), "a null (what NaN is written as)");
        assert!(chroma(serde_json::json!([4.0, 0.0, 4.0, 0.0, 4.0, 0.0, 4.0, 0.0])).is_ok(), "both ends of the range");
        let mut bad = k;
        bad[31][1] = 1.0;
        assert!(
            serde_json::from_value::<CameraTone>(serde_json::json!({"knots": bad, "chroma": [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]})).is_err(),
            "a knot at white"
        );
    }

    #[test]
    fn with_chroma_takes_zero_to_four_inclusive_and_nothing_else() {
        let tone = CameraTone::new(knots()).unwrap();
        let above_four = f32::from_bits(4.0f32.to_bits() + 1);
        let scaled = |v: f32| {
            let mut c = [1.0f32; CHROMA_N];
            c[3] = v;
            tone.with_chroma(c)
        };
        assert!(scaled(0.0).is_some() && scaled(-0.0).is_some(), "0 is allowed (no colour)");
        assert!(scaled(4.0).is_some(), "4 is allowed");
        assert!(scaled(above_four).is_none(), "a float past 4 is not");
        assert!(scaled(-f32::MIN_POSITIVE).is_none(), "below 0 is not");
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30] {
            assert!(scaled(bad).is_none(), "{bad}");
        }
        // an accepted curve is kept as given, and the knots do not change
        let c = scaled(2.5).unwrap();
        assert_eq!(c.chroma()[3], 2.5);
        assert_eq!(c.knots(), tone.knots());
        // the first and last of the eight are checked too, not just the middle
        for at in [0usize, CHROMA_N - 1] {
            let mut c = [1.0f32; CHROMA_N];
            c[at] = 4.5;
            assert!(tone.with_chroma(c).is_none(), "entry {at}");
        }
    }

    /// Where the generic scene-linear curve reaches display white, in stops past the sensor's white (scene 1.0): by
    /// bisection on the finished table, whatever the curve's own constants are.
    fn white_point_stops(tone: &ToneMap) -> f32 {
        let (mut lo, mut hi) = (-2.0f32, 6.0f32);
        for _ in 0..40 {
            let mid = 0.5 * (lo + hi);
            if tone.apply(mid.exp2()) >= 0.999 { hi = mid } else { lo = mid }
        }
        hi
    }

    /// What Whites does to the generic curve, as an exposure photographer sees it: at 0 the curve reaches white about a
    /// quarter stop past the sensor's white (scene 1.0, the figure the V8 knee is documented against, upstream #1632:
    /// a white point a fifth of a stop either side would put the sensor's white at 8-bit 255 or leave a stop of
    /// headroom), and a full Whites slider moves that point by about 1.6 stops, up for Whites below 0 and down for Whites above.
    #[test]
    fn the_generic_curve_reaches_white_a_quarter_stop_past_the_sensors_white_and_whites_moves_it_16_stops() {
        let at = |whites: f64| white_point_stops(&ToneMap::new(0.0, whites, 0.0));
        let neutral = at(0.0);
        assert!((0.15..=0.35).contains(&neutral), "white is reached {neutral} stops past the sensor's white");
        let (up, down) = (at(-100.0), at(100.0));
        // (a full slider is 1.6 stops of white point; the curve is flatter near a lower white point, so the stops to reach
        // 0.999 of white run a little more at +100: hence the wider bound there)
        assert!((1.4..=1.8).contains(&(up - neutral)), "Whites -100 moves the white point by {} stops", up - neutral);
        assert!((1.4..=2.1).contains(&(neutral - down)), "Whites +100 moves the white point by {} stops", neutral - down);
        // (and the slider is monotone: half a slider moves it between nothing and a full one)
        let half = neutral - at(50.0);
        assert!(half > 0.5 && half < neutral - down, "Whites +50 moves it {half} stops");
    }
}
