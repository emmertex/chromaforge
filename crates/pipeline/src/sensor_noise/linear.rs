//! The noise of a raw that has no mosaic left: a merge (pixel shift, HDR, panorama) stored as linear camera RGB.
//!
//! The sensor's noise can't be read off a mosaic there, and a level read off the merged samples alone is not enough:
//! a demosaic and a warp correlate the noise of neighbouring pixels and of the three colours, and how much of it is left
//! in a smaller render depends on that. But how a merge was made is known from what it is ([`Structure`]), so only
//! the level has to be measured ([`LinearNoise::measure`]): the merged full-size samples go through a second-difference
//! operator that cancels the picture where it is smooth, the quietest blocks of each brightness give the operator's
//! noise as a line in the signal, and the structure's own response to that operator turns it into the level per sensor
//! sample the mosaic model uses ([`super::SensorNoise`]). From there the noise is carried to a render as a mosaic's is.
//!
//! A pixel-shift merge's samples are measurements of their own in each colour, so each colour has its own line. In a
//! demosaiced merge the fine noise of red and blue is mostly that of the green samples around them: fitted against red's own
//! signal it bends wherever a scene's colour changes with its brightness (a night scene under a red lamp read 14 times the
//! noise in its dark tones and a quarter of it in its bright ones). A merge holds the sensor's samples
//! before any white balance, and a sensor has nearly one noise level for all its photosites (in raws of one camera, at the same
//! signal, blue within about a tenth of green and red 5 to 20 % above it, under daylight's and tungsten's white balance alike),
//! so there the level is green's, the colour half of them measure, for all three.
//!
//! The operator's samples are two pixels apart ([`SPACING`]). Next neighbours would read mostly the finest noise, which is
//! what a warp takes away, and how much depends on where between the pixels each sample landed: they read 1.4 times the
//! mean in a frame that was not resampled (an HDR's reference) and half of it at half-pixel positions, where the quietest
//! blocks would all be. Two pixels apart, the operator reads the same noise in a resampled frame, wherever its samples
//! landed, as in one that was not: nothing has to be known about which frames or regions of a merge were resampled.
//!
//! Known limit: an HDR merge takes some areas from fewer frames than others, so its noise is not one line in the signal.
//! The line follows the areas most of the picture's brightnesses are in; where only the shortest exposure was not clipped
//! the noise is higher than the model says (and less of it is removed).
//! An HDR also takes its finest brightness detail, and with it that detail's noise, from its reference frame: the level
//! read in a colour then is up to about twice that of the merged colour differences in the areas all frames recorded.
//!
//! Sources: own design, with the signal-dependent model cited in [`super`].

use super::{AxisKernel, Cov, Resample, Transfer, balanced, carried, demosaic_transfer, multiplier_key};
use crate::local::fit_nonneg_line;
use crate::nrc_joint::JointNoise;

/// How the noise of a merge's pixels hangs together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Structure {
    /// Every sample is a sensor measurement of its own (or a mean of some), in each colour: a pixel-shift merge.
    Independent,
    /// Demosaiced frames resampled by a warp (HDR, panorama): the AHD demosaic's response, then a Lanczos-3 sample at a
    /// phase spread evenly over the pixel.
    DemosaicedWarped,
}

/// A merge's noise: per colour (the same in all three for [`Structure::DemosaicedWarped`]), the variance `a · x + b` of one
/// sensor sample `x` (black 0, white 1) that gives the
/// noise measured on the merged picture once it has gone through the merge's [`Structure`].
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LinearNoise {
    pub a: [f32; 3],
    pub b: [f32; 3],
    pub structure: Structure,
}

/// The merged picture's samples and what is needed to read them.
#[derive(Clone, Copy, Debug)]
pub struct LinearSamples<F> {
    pub width: usize,
    pub height: usize,
    /// The white-balance multipliers the development applies (the structure's response depends on them).
    pub multipliers: [f32; 3],
    /// The lowest value each channel can hold: a sample there is an empty part of the picture, or was cut off.
    pub floor: [f32; 3],
    /// Camera RGB at `(x, y)`: not white balanced, black 0, white 1, no lens correction applied.
    pub sample: F,
}

/// Side of a block, the share of a brightness's blocks taken as its quietest, and the part of the true variance that
/// quantile reads in noise alone: as the mosaic's estimator (`lcc_denoise_core::builtin::NoiseProbe`).
const BLOCK: usize = 12;
const QUIET: f64 = 0.05;
const QUIET_BIAS: f64 = 0.67;
/// Pixels between the operator's samples (see the module docs).
const SPACING: usize = 2;
/// A block with a sample from here up is left out: it may be clipped, and a clipped area looks noise-free.
const CLIPPED: f32 = 0.9;
/// Blocks read at most, spread evenly over the picture.
const MOST_BLOCKS: usize = 60_000;
/// Fewer usable blocks than this say nothing about the noise.
const FEWEST_BLOCKS: usize = 100;
/// Blocks per brightness group, and the most groups.
const GROUP_BLOCKS: usize = 300;
const MOST_GROUPS: usize = 10;

/// The operator's rows: `[1, −2, 1]` on both axes (a plane, and any product of lines, gives 0).
const SECOND_DIFFERENCE: [f64; 3] = [1.0, -2.0, 1.0];

/// A block's mean and mean squared operator output, per channel.
#[derive(Clone, Copy, Debug)]
struct Block {
    mean: [f64; 3],
    square: [f64; 3],
}

impl LinearNoise {
    /// Measure the level of a merge of the given structure; `None` when too little of the picture can say (too small, empty,
    /// clipped, constant) or the result is not a usable level.
    pub fn measure<F: Fn(usize, usize) -> [f32; 3] + Sync>(s: &LinearSamples<F>, structure: Structure) -> Option<LinearNoise> {
        let response = transfer(structure, 1, s.multipliers)?;
        let blocks = blocks(s);
        let level = |c: usize| -> Option<(f32, f32)> {
            let (slope, constant) = quiet_line(&blocks, c)?;
            // a merge's grey of white-balanced value g has samples g / m: `shot` is its variance per unit of g
            let per_shot = operator_gain(&response.shot, c) * f64::from(*s.multipliers.get(c)?);
            let per_read = operator_gain(&response.read, c);
            Some(((slope / per_shot) as f32, (constant / per_read) as f32))
        };
        let [red, green, blue] = match structure {
            Structure::Independent => [level(0)?, level(1)?, level(2)?],
            Structure::DemosaicedWarped => [level(1)?; 3],
        };
        let noise = LinearNoise { a: [red.0, green.0, blue.0], b: [red.1, green.1, blue.1], structure };
        noise.usable().then_some(noise)
    }

    /// Finite, not negative, below 1, and some noise in every colour.
    pub fn usable(&self) -> bool {
        self.a.iter().zip(&self.b).all(|(&a, &b)| super::SensorNoise::new(a, b).is_some())
    }

    /// The colour NR's noise model of a picture made from the merge: `binned` block means a side of the merged samples (1:
    /// all of them; only [`Structure::Independent`] is ever binned), the multipliers, the colour model (white-balanced
    /// camera RGB → linear Rec. 2020, any gain included) and the resamplings, as [`super::joint_noise`] takes them.
    pub fn joint_noise(&self, binned: usize, multipliers: [f32; 3], matrix: [[f32; 3]; 3], resample: &[Resample]) -> Option<JointNoise> {
        if !self.usable() {
            return None;
        }
        let Transfer { shot, read } = transfer(self.structure, binned, multipliers)?;
        let levels = Transfer { shot: scaled(shot, self.a), read: scaled(read, self.b) };
        carried(levels, (1.0, 1.0), multipliers, matrix, resample)
    }
}

/// What a source picture made from a merge says about its noise ([`crate::SourceInfo::linear_noise`]): the merge's own noise
/// and the stages the decode took it through. As [`super::SourceNoise`] is for a mosaic; kept with a smart preview.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LinearSourceNoise {
    pub noise: LinearNoise,
    /// The side of the blocks the decode averaged the merge's samples in (1: none).
    pub binned: usize,
    /// The white-balance multipliers the decode applied (as shot).
    pub multipliers: [f32; 3],
    /// White-balanced camera RGB → linear Rec. 2020, the decode's gain included.
    pub matrix: [[f32; 3]; 3],
    /// The decode's resamplings after the development (a fit to the size asked for, the orientation).
    pub steps: Vec<Resample>,
}

impl LinearSourceNoise {
    /// The colour NR's noise model of a render of this source, as [`super::SourceNoise::joint_noise`].
    pub fn joint_noise(&self, then: &[Resample], wb: Option<[[f32; 3]; 3]>) -> Option<JointNoise> {
        let steps: Vec<Resample> = self.steps.iter().chain(then).copied().collect();
        self.noise.joint_noise(self.binned, self.multipliers, balanced(self.matrix, wb), &steps)
    }

    /// What a cache key takes of it (every number exactly).
    pub fn key(&self) -> String {
        let bits = |v: [f32; 3]| v.map(f32::to_bits);
        let n = &self.noise;
        format!(
            "{:?}{:?}{:?}{}{:?}{:?}{:?}",
            bits(n.a),
            bits(n.b),
            n.structure,
            self.binned,
            bits(self.multipliers),
            self.matrix.map(bits),
            self.steps
        )
    }
}

/// A structure's response to unit noise, for a grey under the multipliers `m`.
fn transfer(structure: Structure, binned: usize, m: [f32; 3]) -> Option<Transfer> {
    multiplier_key(m)?;
    match structure {
        Structure::Independent if (1..=lcc_raw::MAX_BIN_FACTOR).contains(&binned) => {
            let share = 1.0 / (binned * binned) as f64;
            let white = |v: [f64; 3]| {
                let mut cov = Cov::zero();
                if let Some(own) = Cov::index(0, 0).and_then(|i| cov.0.get_mut(i)) {
                    *own = std::array::from_fn(|i| std::array::from_fn(|j| if i == j { v[i] * share } else { 0.0 }));
                }
                cov
            };
            Some(Transfer { shot: white(m.map(|v| 1.0 / f64::from(v))), read: white([1.0; 3]) })
        }
        Structure::DemosaicedWarped if binned == 1 => {
            let developed = demosaic_transfer(lcc_raw::Method::Ahd, m)?;
            let k = lanczos3();
            Some(Transfer { shot: developed.shot.through(&k, &k), read: developed.read.through(&k, &k) })
        }
        _ => None,
    }
}

/// A Lanczos-3 sample ([`lcc_raster::Rgb32f::sample_lanczos3`], without its clamp, which noise seldom meets) at a phase
/// spread evenly over the pixel.
fn lanczos3() -> AxisKernel {
    const PHASES: usize = 16;
    let phases: Vec<f64> = (0..PHASES).map(|p| (p as f64 + 0.5) / PHASES as f64).collect();
    AxisKernel::phases_of(&phases, |t| lcc_raster::sample::lanczos3_taps(t as f32).iter().map(|&w| f64::from(w)).collect())
}

/// A covariance field with each colour's noise `level` times as strong (in variance), its correlations kept.
fn scaled(mut field: Cov, level: [f32; 3]) -> Cov {
    let amplitude = level.map(|v| f64::from(v).sqrt());
    for at_lag in &mut field.0 {
        for (row, i) in at_lag.iter_mut().zip(amplitude) {
            for (v, j) in row.iter_mut().zip(amplitude) {
                *v *= i * j;
            }
        }
    }
    field
}

/// The variance of the second-difference operator's output on channel `c` of noise with this covariance.
fn operator_gain(field: &Cov, c: usize) -> f64 {
    // the operator's autocorrelation, one axis: [1, −4, 6, −4, 1]
    let auto = |lag: isize| -> f64 {
        (0..3isize)
            .filter_map(|i| Some(SECOND_DIFFERENCE.get(usize::try_from(i).ok()?)? * SECOND_DIFFERENCE.get(usize::try_from(i + lag).ok()?)?))
            .sum()
    };
    // (its samples are `SPACING` apart, so its lags reach 2 · SPACING, which is `LAGS`)
    let lags = || (-2..=2isize).map(|d| (auto(d), d * SPACING as isize));
    lags().flat_map(|(wy, dy)| lags().map(move |(wx, dx)| wx * wy * field.at(dx, dy)[c][c])).sum()
}

/// The usable blocks, spread over the picture.
fn blocks<F: Fn(usize, usize) -> [f32; 3] + Sync>(s: &LinearSamples<F>) -> Vec<Block> {
    use rayon::prelude::*;
    // (a block's operator reads `SPACING` pixels beyond it on every side)
    let across = |n: usize| n.saturating_sub(2 * SPACING) / BLOCK;
    let (nx, ny) = (across(s.width), across(s.height));
    let step = (nx.saturating_mul(ny) as f64 / MOST_BLOCKS as f64).sqrt().ceil().max(1.0) as usize;
    let rows: Vec<usize> = (0..ny).step_by(step).collect();
    rows.into_par_iter().flat_map_iter(|y| (0..nx).step_by(step).filter_map(move |x| block(s, SPACING + x * BLOCK, SPACING + y * BLOCK))).collect()
}

/// The block whose corner is `(x0, y0)`; `None` when it holds a clipped or non-finite sample, or when most of a colour's
/// samples are at the floor: an empty part of a panorama's canvas, or a signal below black. Single samples there are the
/// noise of a dark area, which is as it is in the merge: leaving every such block out would keep only a dark picture's
/// least noisy ones.
fn block<F: Fn(usize, usize) -> [f32; 3] + Sync>(s: &LinearSamples<F>, x0: usize, y0: usize) -> Option<Block> {
    const SIDE: usize = BLOCK + 2 * SPACING;
    const REACH: usize = 2 * SPACING + 1;
    let mut px = [[[0.0f32; 3]; SIDE]; SIDE];
    let mut empty = [0usize; 3];
    for (dy, row) in px.iter_mut().enumerate() {
        for (dx, p) in row.iter_mut().enumerate() {
            *p = (s.sample)(x0 - SPACING + dx, y0 - SPACING + dy);
            if !p.iter().all(|v| v.is_finite() && *v < CLIPPED) {
                return None;
            }
            for ((n, v), floor) in empty.iter_mut().zip(p.iter()).zip(&s.floor) {
                *n += usize::from(v <= floor);
            }
        }
    }
    if empty.iter().any(|&n| 2 * n > SIDE * SIDE) {
        return None;
    }
    let (mut sum, mut square) = ([0.0f64; 3], [0.0f64; 3]);
    for rows in px.windows(REACH) {
        let (Some(above), Some(row), Some(below)) = (rows.first(), rows.get(SPACING), rows.last()) else { continue };
        for ((t, m), b) in above.windows(REACH).zip(row.windows(REACH)).zip(below.windows(REACH)) {
            let ([tl, _, t, _, tr], [l, _, p, _, r], [bl, _, b, _, br]) = (t, m, b) else { continue };
            for c in 0..3 {
                let d = 4.0 * p[c] - 2.0 * (l[c] + r[c] + t[c] + b[c]) + (tl[c] + tr[c] + bl[c] + br[c]);
                sum[c] += f64::from(p[c]);
                square[c] += f64::from(d * d);
            }
        }
    }
    let n = (BLOCK * BLOCK) as f64;
    Some(Block { mean: sum.map(|v| v / n), square: square.map(|v| v / n) })
}

/// The operator's noise on channel `c` as `slope · signal + constant`, through the quietest blocks of each brightness.
fn quiet_line(blocks: &[Block], c: usize) -> Option<(f64, f64)> {
    // (a constant block was filled in, not photographed)
    let mut of: Vec<(f64, f64)> =
        blocks.iter().filter_map(|b| Some((*b.mean.get(c)?, *b.square.get(c)?))).filter(|b| b.1 > 0.0 && b.1.is_finite()).collect();
    if of.len() < FEWEST_BLOCKS {
        return None;
    }
    of.sort_by(|p, q| p.0.total_cmp(&q.0));
    let groups = (of.len() / GROUP_BLOCKS).clamp(1, MOST_GROUPS);
    let points: Vec<(f64, f64, f64)> = (0..groups)
        .filter_map(|g| {
            let mut group = of.get(g * of.len() / groups..(g + 1) * of.len() / groups)?.to_vec();
            group.sort_by(|p, q| p.1.total_cmp(&q.1));
            let at = (group.len() as f64 * QUIET) as usize;
            let quiet = group.get(at)?.1 / QUIET_BIAS;
            // (the signal of the quietest blocks themselves, about as many on both sides of that one: they are the group's
            // darker ones, and the group's mean would put their noise at too bright a signal)
            let quietest = group.get(..=2 * at)?;
            let mean = quietest.iter().map(|b| b.0).sum::<f64>() / quietest.len() as f64;
            // (each group counts by its relative error)
            Some((mean.max(0.0), quiet, 1.0 / (quiet * quiet)))
        })
        .filter(|p| p.2.is_finite())
        .collect();
    (!points.is_empty()).then(|| fit_nonneg_line(&points))
}

/// The operator's gain on green noise of one AHD frame, not resampled (`None`) or sampled with the merges' resampler at
/// one position between the pixels (for the test of what [`SPACING`] is chosen for).
#[cfg(test)]
pub(crate) fn green_gain_at(m: [f32; 3], position: Option<(f64, f64)>) -> Option<f64> {
    let frame = demosaic_transfer(lcc_raw::Method::Ahd, m)?.shot.clone();
    let taps = |t: f64| lcc_raster::sample::lanczos3_taps(t as f32).iter().map(|&w| f64::from(w)).collect();
    let field = match position {
        Some((x, y)) => frame.through(&AxisKernel::phases_of(&[x], taps), &AxisKernel::phases_of(&[y], taps)),
        None => frame,
    };
    Some(operator_gain(&field, 1))
}
