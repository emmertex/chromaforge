//! The colour noise reduction's noise model from the raw mosaic: the sensor's noise, measured once on the photo's
//! mosaic as `variance = a · x + b` (`x` a black-subtracted sample with white at 1), carried through the stages that
//! make the pipeline's picture out of the mosaic to the size and colour space the joint colour NR (`crate::nrc_joint`)
//! filters, as the per-channel model it takes ([`JointNoise`]: variance of Y, R−Y and B−Y as `α · Y + β`).
//!
//! A noise model measured on the rendered picture itself (`crate::colour_noise`) reads fine texture as noise wherever
//! the picture has no flat area at the render's scale: at the scale of a 2048-pixel export of a 45 MP photo of
//! foliage it read 25 to 35 times the noise the same photo shows in its flattest places, and the joint filter then
//! traded colour between leaves. The sensor's noise is a property of the photo, not of the render: measured once on
//! the mosaic and carried to each render's scale, every render of the photo filters the same noise.
//!
//! The stages carried are the linear ones, exactly, through the covariance of the noise:
//! - the development: a demosaic (its response to noise measured once per method on a flat synthetic mosaic with
//!   unit noise on one colour's sites at a time, [`demosaic_transfer`]) or `k × k` binning (block means: analytic);
//! - the white-balance multipliers and the colour matrix (with its gain), a linear map of each pixel;
//! - every resampling, with the resampler's own weights ([`lcc_raster::resample::weights`]) for a resize, and a
//!   bilinear sample at a phase spread evenly over the pixel for a sample through the frame's mapping.
//!
//! The signal a sample's noise depends on is taken along the neutral axis: a pixel of luminance `Y` stands for camera
//! samples `x_k = Y / (white · m_k)` (`white` the luminance a white-balanced `[1, 1, 1]` comes out at, `m_k` the
//! multipliers), so each output channel's variance is a line in `Y`. Saturated colours have camera samples away from
//! that line; their noise is that of a neutral of the same luminance. Not carried: a camera look's hue/saturation table
//! and a DNG profile's tables (non-linear, close to the identity on noise), the lens's vignetting gain (a corner raised
//! by a gain `g` has `g²` the variance where the model gives `g`), and the luminance noise reduction before the colour
//! one (Y's noise is lower than the model's, which only makes the guide's luminance test a little looser).
//!
//! Sources: own design. The signal-dependent model is the Poissonian-Gaussian one of Foi, Trimeche, Katkovnik and
//! Egiazarian, "Practical Poissonian-Gaussian noise modeling and fitting for single-image raw-data", IEEE Transactions
//! on Image Processing 17(10), 2008 (cited for the model; the measurement is `lcc_denoise_core`'s own).

use lcc_color::LUMA_2020;
use lcc_raster::resample::{Filter, weights};

use crate::local::NrcNoise;
use crate::nrc_joint::{JointNoise, NOISE_FLOOR};

mod linear;
#[cfg(test)]
pub(crate) use linear::green_gain_at;
pub use linear::{LinearNoise, LinearSamples, LinearSourceNoise, Structure};

/// The version of the sensor noise measurement a decode makes (`lcc_denoise_core::builtin::estimate_noise_by` on the
/// repaired mosaic): stored with each measurement in the catalog, which measures a file again when its stored
/// version is older. Raise it whenever the measurement or the decode before it changes what it reads.
pub const MEASUREMENT_VERSION: u32 = 1;

/// Lags (px, each direction) the noise's spatial covariance is kept to: a demosaic correlates a sample with its
/// neighbours a few pixels out, and every resampling only narrows that.
pub const LAGS: usize = 4;
const SPAN: usize = 2 * LAGS + 1;
const CELLS: usize = SPAN * SPAN;

/// The sensor's noise on a photo's normalised mosaic: `variance = a · x + b` for a sample `x` (black 0, white 1).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SensorNoise {
    a: f32,
    b: f32,
}

impl SensorNoise {
    /// The model `a · x + b`; `None` unless both are finite, not negative, below 1 (the variance of a sample whose whole
    /// range is 1) and not both 0.
    pub fn new(a: f32, b: f32) -> Option<SensorNoise> {
        let ok = |v: f32| v.is_finite() && (0.0..1.0).contains(&v);
        (ok(a) && ok(b) && (a > 0.0 || b > 0.0)).then_some(SensorNoise { a, b })
    }

    /// The signal-dependent term.
    pub fn a(&self) -> f32 {
        self.a
    }

    /// The constant term.
    pub fn b(&self) -> f32 {
        self.b
    }
}

/// How the camera RGB is made from the mosaic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Develop {
    /// A Bayer mosaic demosaiced by the method.
    Demosaic(lcc_raw::Method),
    /// A Bayer mosaic binned in `k × k` blocks (`k` even): every channel the mean of its block's samples of the colour.
    Binned(usize),
}

/// One resampling between the camera RGB and the picture the colour NR filters.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Resample {
    /// [`lcc_raster::resample::resize`] from `from` to `to` (width, height) with `filter`.
    Resize { from: (usize, usize), to: (usize, usize), filter: Filter },
    /// A bilinear sample at the same fractional offset everywhere (px, each in 0..1): a frame's mapping that is a
    /// translation by a fraction of a pixel (an output the prefilter already brought to its size).
    Shift { x: f32, y: f32 },
    /// A bilinear sample at a phase that varies over the picture (a rotation, a scale that is not 1, a lens warp): the
    /// phase spread evenly over the pixel.
    Bilinear,
    /// [`Resample::Shift`] with a Catmull-Rom sample (process V15's geometry resample, `WarpFilter::CatmullRomClamped`).
    ShiftCatmullRom { x: f32, y: f32 },
    /// [`Resample::Bilinear`] with a Catmull-Rom sample.
    CatmullRom,
    /// The picture turned or flipped as the orientation says (a lag moves with the pixels; nothing is filtered).
    Orient(lcc_geom::Orientation),
}

/// What a source picture made from a raw mosaic says about its noise ([`crate::SourceInfo::sensor_noise`]): the
/// sensor's noise measured on the mosaic (`a`, `b`: [`SensorNoise`]) and the stages the decode took the mosaic through,
/// up to the picture the pipeline is handed. A render carries it on through its own stages ([`Self::joint_noise`]).
/// Kept with a smart preview, so an offline original filters the same noise.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SourceNoise {
    pub a: f32,
    pub b: f32,
    pub develop: Develop,
    /// The white-balance multipliers the decode applied (as shot).
    pub multipliers: [f32; 3],
    /// White-balanced camera RGB → linear Rec. 2020, the decode's gain included.
    pub matrix: [[f32; 3]; 3],
    /// The decode's resamplings after the development (a fit to the size asked for, the orientation).
    pub steps: Vec<Resample>,
}

impl SourceNoise {
    /// The colour NR's noise model of a render whose own stages, after the source, are `then`, with `wb` the render's
    /// white balance on top of the decode's (a linear map of linear Rec. 2020; `None`: as shot). `None` when the
    /// stages cannot be carried ([`joint_noise`]) or the measurement is not a usable model.
    pub fn joint_noise(&self, then: &[Resample], wb: Option<[[f32; 3]; 3]>) -> Option<JointNoise> {
        let noise = SensorNoise::new(self.a, self.b)?;
        let matrix = balanced(self.matrix, wb);
        let steps: Vec<Resample> = self.steps.iter().chain(then).copied().collect();
        joint_noise(noise, &Chain { develop: self.develop, multipliers: self.multipliers, matrix, resample: &steps })
    }

    /// Work out the development's response to noise now (a demosaic's is measured once per set of multipliers, about
    /// 25 ms), so that no render waits for it: the decode calls this on its own thread.
    pub fn prepare(&self) {
        if let Develop::Demosaic(method) = self.develop {
            let _ = demosaic_transfer(method, self.multipliers);
        }
    }

    /// The bits a cache key takes of it (every number exactly, the stages as written).
    pub fn key(&self) -> (u32, u32, String) {
        (self.a.to_bits(), self.b.to_bits(), format!("{:?}{:?}{:?}{:?}", self.develop, self.multipliers.map(f32::to_bits), self.matrix, self.steps))
    }
}

/// A decode's colour `matrix`, then the render's white balance `wb` on top of it (`None`: as shot).
fn balanced(matrix: [[f32; 3]; 3], wb: Option<[[f32; 3]; 3]>) -> [[f32; 3]; 3] {
    match wb {
        Some(w) => std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| w[i][k] * matrix[k][j]).sum())),
        None => matrix,
    }
}

/// The stages from the mosaic to the picture the colour NR filters.
#[derive(Clone, Copy, Debug)]
pub struct Chain<'a> {
    pub develop: Develop,
    /// The white-balance multipliers the camera RGB is multiplied by.
    pub multipliers: [f32; 3],
    /// White-balanced camera RGB → the working space (linear Rec. 2020), any gain included.
    pub matrix: [[f32; 3]; 3],
    /// The resamplings, in order.
    pub resample: &'a [Resample],
}

/// A noise field's covariance: for each lag `(dx, dy)` within ±[`LAGS`], the 3 × 3 covariance of the channels of a
/// pixel with those of the pixel at that lag.
#[derive(Clone, Debug, PartialEq)]
struct Cov(Vec<[[f64; 3]; 3]>);

impl Cov {
    fn zero() -> Cov {
        Cov(vec![[[0.0; 3]; 3]; CELLS])
    }

    fn index(dx: isize, dy: isize) -> Option<usize> {
        let r = LAGS as isize;
        ((-r..=r).contains(&dx) && (-r..=r).contains(&dy)).then(|| ((dy + r) as usize) * SPAN + (dx + r) as usize)
    }

    fn at(&self, dx: isize, dy: isize) -> [[f64; 3]; 3] {
        Cov::index(dx, dy).and_then(|i| self.0.get(i).copied()).unwrap_or([[0.0; 3]; 3])
    }

    /// This field after a separable linear resampling whose axes take lags through `kx` and `ky` ([`AxisKernel`]).
    fn through(&self, kx: &AxisKernel, ky: &AxisKernel) -> Cov {
        let mut out = Cov::zero();
        let r = LAGS as isize;
        for oy in -r..=r {
            for ox in -r..=r {
                let mut m = [[0.0f64; 3]; 3];
                for iy in -r..=r {
                    let wy = ky.get(oy, iy);
                    if wy == 0.0 {
                        continue;
                    }
                    for ix in -r..=r {
                        let w = wy * kx.get(ox, ix);
                        if w == 0.0 {
                            continue;
                        }
                        let c = self.at(ix, iy);
                        for (mi, ci) in m.iter_mut().zip(c.iter()) {
                            for (v, cv) in mi.iter_mut().zip(ci.iter()) {
                                *v += w * cv;
                            }
                        }
                    }
                }
                if let Some(slot) = Cov::index(ox, oy).and_then(|i| out.0.get_mut(i)) {
                    *slot = m;
                }
            }
        }
        out
    }

    /// The lag-0 covariance (each pixel's own).
    fn own(&self) -> [[f64; 3]; 3] {
        self.at(0, 0)
    }

    /// This field of a picture turned or flipped by `o`: the covariance at a lag of the oriented picture is the
    /// field's at the lag that orienting took there. Read off the raster's own orientation of a square of lag indices
    /// (its centre stays the centre), so it turns exactly as the pixels do.
    fn oriented(&self, o: lcc_geom::Orientation) -> Cov {
        let mut lags = lcc_raster::Rgb32f::new(SPAN, SPAN);
        for (i, p) in lags.data.iter_mut().enumerate() {
            *p = [i as f32, 0.0, 0.0];
        }
        let turned = lags.oriented(o);
        Cov(turned.data.iter().map(|p| self.0.get(p[0] as usize).copied().unwrap_or([[0.0; 3]; 3])).collect())
    }
}

/// How one axis of a linear resampling takes the noise's covariance at an input lag to an output lag:
/// `k[out][in]`, averaged over the output's positions.
struct AxisKernel(Vec<[f64; SPAN]>);

impl AxisKernel {
    fn identity() -> AxisKernel {
        AxisKernel((0..SPAN).map(|i| std::array::from_fn(|j| if i == j { 1.0 } else { 0.0 })).collect())
    }

    fn get(&self, out_lag: isize, in_lag: isize) -> f64 {
        let r = LAGS as isize;
        if !(-r..=r).contains(&out_lag) || !(-r..=r).contains(&in_lag) {
            return 0.0;
        }
        self.0.get((out_lag + r) as usize).and_then(|row| row.get((in_lag + r) as usize)).copied().unwrap_or(0.0)
    }

    /// From taps `(first source index, weights)` per output (as [`weights`] gives them): the covariance at output lag
    /// `d'` of outputs `o` and `o + d'` is `Σ w_o,i · w_o+d',j · C(s_o+d' + j − s_o − i)`, averaged over the outputs
    /// away from the edges (where the taps are cut).
    fn from_taps(taps: &[(usize, Vec<f32>)]) -> Option<AxisKernel> {
        let n = taps.len();
        let r = LAGS as isize;
        // outputs whose taps and those of every output within ±LAGS are whole: a margin of an eighth on each side (at least
        // LAGS + 1), and at most 512 of them, spread evenly
        let margin = (n / 8).max(LAGS + 1);
        let (lo, hi) = (margin, n.checked_sub(margin)?);
        if hi <= lo {
            return None;
        }
        let count = (hi - lo).min(512);
        let mut k = vec![[0.0f64; SPAN]; SPAN];
        for s in 0..count {
            let o = lo + s * (hi - lo) / count;
            let (s1, w1) = taps.get(o)?;
            for d_out in -r..=r {
                let (s2, w2) = o.checked_add_signed(d_out).and_then(|p| taps.get(p))?;
                let row = k.get_mut((d_out + r) as usize)?;
                for (i, a) in w1.iter().enumerate() {
                    for (j, b) in w2.iter().enumerate() {
                        let d_in = (*s2 + j) as isize - (*s1 + i) as isize;
                        if (-r..=r).contains(&d_in)
                            && let Some(v) = row.get_mut((d_in + r) as usize)
                        {
                            *v += f64::from(*a) * f64::from(*b);
                        }
                    }
                }
            }
        }
        let inv = 1.0 / count as f64;
        for row in &mut k {
            for v in row.iter_mut() {
                *v *= inv;
            }
        }
        Some(AxisKernel(k))
    }

    /// A resize of one axis from `from` to `to` samples with `filter` (the identity when the sizes are equal, as
    /// [`lcc_raster::resample::resize`] copies then).
    fn resize(from: usize, to: usize, filter: Filter) -> Option<AxisKernel> {
        if from == to {
            return Some(AxisKernel::identity());
        }
        if from == 0 || to == 0 || from > 1 << 20 || to > 1 << 20 {
            return None;
        }
        AxisKernel::from_taps(&weights(from, to, filter))
    }

    /// A bilinear sample at a phase `t` spread evenly over the pixel (weights `1 − t` and `t` on two neighbours), the
    /// output grid as dense as the input.
    fn bilinear() -> AxisKernel {
        const PHASES: usize = 16;
        AxisKernel::phases(&(0..PHASES).map(|p| (p as f64 + 0.5) / PHASES as f64).collect::<Vec<_>>())
    }

    /// A bilinear sample at the fractional offset `t` everywhere; an offset that is not a number or not in 0..1 is
    /// taken modulo 1 (a whole-pixel part moves nothing), a non-finite one as 0.
    fn shift(t: f32) -> AxisKernel {
        let t = if t.is_finite() { f64::from(t).rem_euclid(1.0) } else { 0.0 };
        AxisKernel::phases(&[t])
    }

    /// A Catmull-Rom sample at a phase spread evenly over the pixel (four taps, [`lcc_raster::sample::catmull_rom_taps`]):
    /// the noise of process V15's geometry resample. Its clamp to the two nearest pixels is not linear and is left out: on
    /// noise it is almost never what decides (white noise through the clamped sampler keeps 0.809 of its amplitude,
    /// through the linear one 0.813, lag-1 correlations 0.143 and 0.141).
    fn catmull_rom() -> AxisKernel {
        const PHASES: usize = 16;
        AxisKernel::phases_of(&(0..PHASES).map(|p| (p as f64 + 0.5) / PHASES as f64).collect::<Vec<_>>(), catmull_rom_weights)
    }

    /// A Catmull-Rom sample at the fractional offset `t` everywhere ([`AxisKernel::shift`]'s rule for `t`).
    fn shift_catmull_rom(t: f32) -> AxisKernel {
        let t = if t.is_finite() { f64::from(t).rem_euclid(1.0) } else { 0.0 };
        AxisKernel::phases_of(&[t], catmull_rom_weights)
    }

    /// Bilinear samples at the phases `ts`, each a share of the outputs.
    fn phases(ts: &[f64]) -> AxisKernel {
        AxisKernel::phases_of(ts, |t| vec![1.0 - t, t])
    }

    /// Samples at the phases `ts`, each a share of the outputs, taking the weights of the taps at a phase from `taps`.
    fn phases_of(ts: &[f64], taps: impl Fn(f64) -> Vec<f64>) -> AxisKernel {
        let r = LAGS as isize;
        let mut k = vec![[0.0f64; SPAN]; SPAN];
        let share = 1.0 / ts.len().max(1) as f64;
        for &t in ts {
            let w = taps(t);
            for d_out in -r..=r {
                let Some(row) = k.get_mut((d_out + r) as usize) else { continue };
                for (i, a) in w.iter().enumerate() {
                    for (j, b) in w.iter().enumerate() {
                        let d_in = d_out + j as isize - i as isize;
                        if let Some(v) = (-r..=r).contains(&d_in).then(|| row.get_mut((d_in + r) as usize)).flatten() {
                            *v += a * b * share;
                        }
                    }
                }
            }
        }
        AxisKernel(k)
    }
}

/// The four Catmull-Rom weights at phase `t`, as `f64`.
fn catmull_rom_weights(t: f64) -> Vec<f64> {
    lcc_raster::sample::catmull_rom_taps(t as f32).iter().map(|&w| f64::from(w)).collect()
}

/// Side of the flat synthetic mosaic a demosaic's response to noise is measured on.
const PROBE_SIZE: usize = 256;
/// The probe's grey (white-balanced; each colour's sites sit at it divided by the colour's multiplier, as a grey lies in a
/// raw) and the scale of its noise (a standard deviation per site; small against the grey, so the noise perturbs a flat
/// picture as it does in a photo's flat areas).
const PROBE_LEVEL: f32 = 0.18;
const PROBE_SIGMA: f64 = 0.02;
/// Pixels left out at the probe's edges (the demosaics read a few pixels out, mirrored at the edge).
const PROBE_MARGIN: usize = 12;
/// Demosaic responses kept (one per method and set of multipliers: a photo's, and the few others in use).
const TRANSFERS_KEPT: usize = 16;

/// How the development passes on the two parts of the sensor's noise, as covariance fields of its camera RGB: `shot`
/// from a per-site variance of `1 / m_k` on the sites of colour `k` (`m` the multipliers: the shot noise of a grey,
/// whose colour-`k` samples are its white-balanced value divided by `m_k`), `read` from a per-site variance of 1.
#[derive(Clone, Debug, PartialEq)]
struct Transfer {
    shot: Cov,
    read: Cov,
}

/// A method's index in the cache key.
fn method_index(method: lcc_raw::Method) -> u8 {
    match method {
        lcc_raw::Method::Bilinear => 0,
        lcc_raw::Method::Ppg => 1,
        lcc_raw::Method::Ahd => 2,
        lcc_raw::Method::Detail => 3,
        lcc_raw::Method::Rcd => 4,
        lcc_raw::Method::AhdBlend => 5,
    }
}

/// The multipliers as the cache keys them (thousandths), `None` unless all are finite and between 1/1000 and 1000.
fn multiplier_key(m: [f32; 3]) -> Option<[u32; 3]> {
    m.iter().all(|v| v.is_finite() && (1e-3..=1e3).contains(v)).then(|| m.map(|v| (v * 1000.0).round() as u32))
}

/// The response of `method` to the sensor's noise under `multipliers` ([`Transfer`]), measured once per method and
/// multipliers (to the thousandth) and kept ([`TRANSFERS_KEPT`]); `None` when the method gave no usable picture or the
/// multipliers are not usable.
fn demosaic_transfer(method: lcc_raw::Method, multipliers: [f32; 3]) -> Option<std::sync::Arc<Transfer>> {
    type Kept = Vec<((u8, [u32; 3]), Option<std::sync::Arc<Transfer>>)>;
    static KEPT: std::sync::Mutex<Kept> = std::sync::Mutex::new(Vec::new());
    let key = (method_index(method), multiplier_key(multipliers)?);
    let found = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner).iter().find(|e| e.0 == key).map(|e| e.1.clone());
    if let Some(t) = found {
        return t;
    }
    // (measured outside the lock: another render may need another method meanwhile)
    let m = key.1.map(|v| v as f32 / 1000.0);
    let t = measure_demosaic(method, m).map(std::sync::Arc::new);
    let mut kept = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !kept.iter().any(|e| e.0 == key) {
        if kept.len() >= TRANSFERS_KEPT {
            kept.remove(0);
        }
        kept.push((key, t.clone()));
    }
    t
}

/// Deterministic standard normal samples (xorshift and Box-Muller): the same probe, bit for bit, in every run.
struct Normal(u64);

impl Normal {
    fn uniform(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) as f64 + 0.5) / (1u64 << 53) as f64
    }

    fn sample(&mut self) -> f64 {
        let (u, v) = (self.uniform(), self.uniform());
        (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
    }
}

/// [`demosaic_transfer`]'s measurement: a flat RGGB mosaic of a grey under `m`, demosaiced with no noise and with each of
/// the two noise mixes on every site at once (an adaptive demosaic picks its directions on all of the noise together:
/// measured one colour at a time it passed on a fifth to a third more chroma noise than it does in a photo). The
/// covariance of the difference at every lag, per unit of the mix, is the response.
fn measure_demosaic(method: lcc_raw::Method, m: [f32; 3]) -> Option<Transfer> {
    let cfa = lcc_raw::Cfa::bayer("RGGB")?;
    let n = PROBE_SIZE;
    let colour = |i: usize| cfa.color_at(i % n, i / n) as usize;
    let grey: Vec<f32> = (0..n * n).map(|i| PROBE_LEVEL / m.get(colour(i)).copied().unwrap_or(1.0)).collect();
    let mosaic = |data: Vec<f32>| lcc_raw::Normalized { width: n, height: n, cpp: 1, data, cfa: Some(cfa.clone()) };
    let base = lcc_raw::demosaic(&mosaic(grey.clone()), method);
    if (base.width, base.height) != (n, n) {
        return None;
    }
    // per-site variance of each mix, per colour
    let shot = m.map(|v| 1.0 / f64::from(v));
    let read = [1.0f64; 3];
    let mut out = [Cov::zero(), Cov::zero()];
    for (field, (variance, seed)) in out.iter_mut().zip([(shot, 0x9e37_79b9_7f4a_7c15u64), (read, 0x2545_f491_4f6c_dd1d)]) {
        let mut rng = Normal(seed);
        let mut e: Vec<f64> = (0..n * n).map(|_| rng.sample()).collect();
        // each colour's draws scaled to exactly its variance (times PROBE_SIGMA²), so the result is the response itself
        for c in 0..3 {
            let (sq, count) = e.iter().enumerate().filter(|(i, _)| colour(*i) == c).fold((0.0, 0usize), |(s, k), (_, v)| (s + v * v, k + 1));
            let target = variance.get(c).copied().unwrap_or(1.0);
            let k = if sq > 0.0 { (target * count as f64 / sq).sqrt() * PROBE_SIGMA } else { 0.0 };
            for (i, v) in e.iter_mut().enumerate() {
                if colour(i) == c {
                    *v *= k;
                }
            }
        }
        let noisy = lcc_raw::demosaic(&mosaic(grey.iter().zip(&e).map(|(g, v)| g + *v as f32).collect()), method);
        if (noisy.width, noisy.height) != (n, n) {
            return None;
        }
        let d: Vec<[f64; 3]> = noisy.data.iter().zip(&base.data).map(|(p, q)| std::array::from_fn(|c| f64::from(p[c] - q[c]))).collect();
        *field = covariance(&d, n, PROBE_SIGMA * PROBE_SIGMA)?;
    }
    let [shot, read] = out;
    Some(Transfer { shot, read })
}

/// The covariance field of an `n × n` noise picture `d` at every lag within ±[`LAGS`], inside [`PROBE_MARGIN`], divided by
/// `unit`.
fn covariance(d: &[[f64; 3]], n: usize, unit: f64) -> Option<Cov> {
    let r = LAGS as isize;
    let (lo, hi) = (PROBE_MARGIN, n.checked_sub(PROBE_MARGIN)?);
    if hi <= lo || unit <= 0.0 {
        return None;
    }
    let count = ((hi - lo) * (hi - lo)) as f64;
    let mut cov = Cov::zero();
    for dy in -r..=r {
        for dx in -r..=r {
            let mut m = [[0.0f64; 3]; 3];
            for y in lo..hi {
                let y2 = y.checked_add_signed(dy)?;
                for x in lo..hi {
                    let x2 = x.checked_add_signed(dx)?;
                    let (Some(p), Some(q)) = (d.get(y * n + x), d.get(y2 * n + x2)) else { continue };
                    for (mi, pi) in m.iter_mut().zip(p) {
                        for (v, qj) in mi.iter_mut().zip(q) {
                            *v += pi * qj;
                        }
                    }
                }
            }
            if let Some(slot) = Cov::index(dx, dy).and_then(|i| cov.0.get_mut(i)) {
                *slot = m.map(|row| row.map(|v| v / count / unit));
            }
        }
    }
    Some(cov)
}

/// The response of `k × k` binning under multipliers `m`: each output channel is the mean of the block's `k² / 4` (red,
/// blue) or `k² / 2` (green) samples of its colour; blocks share no samples.
fn binned_transfer(k: usize, m: [f32; 3]) -> Option<Transfer> {
    if k < 2 || !k.is_multiple_of(2) || k > lcc_raw::MAX_BIN_FACTOR {
        return None;
    }
    multiplier_key(m)?;
    let sites = [(k * k / 4) as f64, (k * k / 2) as f64, (k * k / 4) as f64];
    let diagonal = |variance: [f64; 3]| {
        let mut cov = Cov::zero();
        if let Some(slot) = Cov::index(0, 0).and_then(|i| cov.0.get_mut(i)) {
            for c in 0..3 {
                slot[c][c] = variance[c] / sites[c];
            }
        }
        cov
    };
    Some(Transfer { shot: diagonal(m.map(|v| 1.0 / f64::from(v))), read: diagonal([1.0; 3]) })
}

/// The colour NR's noise model ([`JointNoise`]) of a picture made from a mosaic with sensor noise `noise` through
/// `chain`; `None` when the chain cannot be carried (a development not described here, a resampling to nothing, a
/// colour model that is not finite or makes white black).
pub fn joint_noise(noise: SensorNoise, chain: &Chain<'_>) -> Option<JointNoise> {
    let transfer = match chain.develop {
        Develop::Demosaic(method) => (*demosaic_transfer(method, chain.multipliers)?).clone(),
        Develop::Binned(k) => binned_transfer(k, chain.multipliers)?,
    };
    carried(transfer, (f64::from(noise.a), f64::from(noise.b)), chain.multipliers, chain.matrix, chain.resample)
}

/// The noise model of a picture whose development passes unit noise on as `transfer`, with the sensor's noise `a · x + b`,
/// through the colour model (`multipliers`, then `matrix`) and the resamplings ([`Chain`]).
fn carried(transfer: Transfer, (a, b): (f64, f64), multipliers: [f32; 3], matrix: [[f32; 3]; 3], resample: &[Resample]) -> Option<JointNoise> {
    let (mut shot, mut read) = (transfer.shot, transfer.read);
    for step in resample {
        let (kx, ky) = match *step {
            Resample::Resize { from, to, filter } => (AxisKernel::resize(from.0, to.0, filter)?, AxisKernel::resize(from.1, to.1, filter)?),
            Resample::Shift { x, y } => (AxisKernel::shift(x), AxisKernel::shift(y)),
            Resample::Bilinear => (AxisKernel::bilinear(), AxisKernel::bilinear()),
            Resample::ShiftCatmullRom { x, y } => (AxisKernel::shift_catmull_rom(x), AxisKernel::shift_catmull_rom(y)),
            Resample::CatmullRom => (AxisKernel::catmull_rom(), AxisKernel::catmull_rom()),
            Resample::Orient(o) => {
                shot = shot.oriented(o);
                read = read.oriented(o);
                continue;
            }
        };
        shot = shot.through(&kx, &ky);
        read = read.through(&kx, &ky);
    }
    let m = matrix.map(|row| row.map(f64::from));
    let wb = multipliers.map(f64::from);
    if !m.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    // white-balanced camera RGB → working space, and the working space → (Y, R−Y, B−Y)
    let l: [[f64; 3]; 3] = std::array::from_fn(|i| std::array::from_fn(|j| m[i][j] * wb[j]));
    let luma = LUMA_2020.map(f64::from);
    let t: [[f64; 3]; 3] = [luma, [1.0 - luma[0], -luma[1], -luma[2]], [-luma[0], -luma[1], 1.0 - luma[2]]];
    let tl: [[f64; 3]; 3] = std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| t[i][k] * l[k][j]).sum()));
    // the luminance a white-balanced neutral [1, 1, 1] comes out at
    let white: f64 = (0..3).map(|i| luma[i] * m[i].iter().sum::<f64>()).sum();
    if !(white.is_finite() && white > 0.0) {
        return None;
    }
    // each output channel's variance from a field: (T L G Lᵀ Tᵀ)_ii, G the field's own covariance
    let through = |g: [[f64; 3]; 3]| -> [f64; 3] {
        std::array::from_fn(|i| {
            let row = tl[i];
            (0..3).flat_map(|p| (0..3).map(move |q| (p, q))).map(|(p, q)| row[p] * g[p][q] * row[q]).sum()
        })
    };
    // a grey of luminance Y has white-balanced value Y / white: its shot noise is a · (Y / white) per unit of `shot`
    let alpha = through(shot.own()).map(|v| a * v / white);
    let beta = through(read.own()).map(|v| b * v);
    if !alpha.iter().chain(beta.iter()).all(|v| v.is_finite() && *v >= 0.0) {
        return None;
    }
    // past the luminance at which the first channel clips the samples stop growing (and stop being noisy)
    let top = (white * wb.iter().copied().fold(f64::INFINITY, f64::min)) as f32;
    let model = NrcNoise { alpha: alpha.map(|v| v as f32), beta: beta.map(|v| (v as f32).max(NOISE_FLOOR as f32)) };
    (top.is_finite() && top > 0.0).then_some(JointNoise { model, ymax: [top; 3], tolerance: 1.0 })
}

/// The per-site variance each channel (R, G, B) of `method`'s camera RGB has, averaged over the pixels, from unit noise
/// on every site (a test of the measurement against methods whose answer is known).
#[cfg(test)]
pub(crate) fn demosaic_own_variance(method: lcc_raw::Method) -> Option<[f64; 3]> {
    let t = demosaic_transfer(method, [1.0; 3])?;
    let g = t.read.own();
    Some(std::array::from_fn(|c| g[c][c]))
}
