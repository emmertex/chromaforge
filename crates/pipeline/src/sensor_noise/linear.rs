//! The noise of a raw that has no mosaic left: a merge (pixel shift, HDR, panorama) stored as linear camera RGB.
//!
//! The sensor's noise can't be read off a mosaic there, and a level read off the merged samples alone is not enough:
//! a demosaic and a warp correlate the noise of neighbouring pixels and of the three colours, and how much of it is left
//! in a smaller render depends on that. But how a merge was made is known from what it is ([`Structure`]), so only
//! the level has to be measured ([`LinearNoise::measure`]): the merged full-size samples go through a second-difference
//! operator that cancels the picture where it is smooth, the quietest blocks of each brightness give the operator's
//! noise as a line in the signal, and the structure's own response to that operator turns it into the level per sensor
//! sample the mosaic model uses ([`super::SensorNoise`], here one per colour). From there the noise is carried to a render
//! as a mosaic's is.
//!
//! Known limit: an HDR merge takes some areas from fewer frames than others, so its noise is not one line in the signal.
//! The line follows the areas most of the picture's brightnesses are in; where only the shortest exposure was not clipped
//! the noise is higher than the model says (and less of it is removed).
//!
//! Sources: own design, with the signal-dependent model cited in [`super`].

use super::{AxisKernel, Cov, LAGS, Resample, Transfer, carried, demosaic_transfer, multiplier_key};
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

impl Structure {
    /// The part of the true variance the quietest blocks read in noise alone. Independent samples: the mosaic estimator's
    /// (they are as independent as its are). A warped frame's noise is weakest where the warp lands half-way between pixels
    /// and strongest where it lands on them, and the quietest blocks are those of the first kind: 0.82 of that again, the
    /// mean over synthetic ramps turned by 0.1 to 6 degrees or scaled by 2 % (0.72 to 0.91).
    fn quiet_bias(self) -> f64 {
        match self {
            Structure::Independent => 0.67,
            Structure::DemosaicedWarped => 0.67 * 0.82,
        }
    }
}

/// A merge's noise: per colour, the variance `a · x + b` of one sensor sample `x` (black 0, white 1) that gives the
/// noise measured on the merged picture once it has gone through the merge's [`Structure`].
#[derive(Clone, Copy, Debug, PartialEq)]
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

/// Side of a block and the share of a brightness's blocks taken as its quietest: as the mosaic's estimator
/// (`lcc_denoise_core::builtin::NoiseProbe`).
const BLOCK: usize = 12;
const QUIET: f64 = 0.05;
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
        let (mut a, mut b) = ([0.0f32; 3], [0.0f32; 3]);
        for c in 0..3 {
            let (slope, constant) = quiet_line(&blocks, c, structure.quiet_bias())?;
            // a merge's grey of white-balanced value g has samples g / m: `shot` is its variance per unit of g
            let per_shot = operator_gain(&response.shot, c) * f64::from(*s.multipliers.get(c)?);
            let per_read = operator_gain(&response.read, c);
            *a.get_mut(c)? = (slope / per_shot) as f32;
            *b.get_mut(c)? = (constant / per_read) as f32;
        }
        let noise = LinearNoise { a, b, structure };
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
    let reach = (LAGS as isize).min(2);
    (-reach..=reach).flat_map(|dy| (-reach..=reach).map(move |dx| (dx, dy))).map(|(dx, dy)| auto(dx) * auto(dy) * field.at(dx, dy)[c][c]).sum()
}

/// The usable blocks, spread over the picture.
fn blocks<F: Fn(usize, usize) -> [f32; 3] + Sync>(s: &LinearSamples<F>) -> Vec<Block> {
    use rayon::prelude::*;
    // (a block's operator reads one pixel beyond it on every side)
    let across = |n: usize| n.saturating_sub(2) / BLOCK;
    let (nx, ny) = (across(s.width), across(s.height));
    let step = (nx.saturating_mul(ny) as f64 / MOST_BLOCKS as f64).sqrt().ceil().max(1.0) as usize;
    let rows: Vec<usize> = (0..ny).step_by(step).collect();
    rows.into_par_iter().flat_map_iter(|y| (0..nx).step_by(step).filter_map(move |x| block(s, 1 + x * BLOCK, 1 + y * BLOCK))).collect()
}

/// The block whose corner is `(x0, y0)`; `None` when it holds an empty, cut-off, clipped or non-finite sample.
fn block<F: Fn(usize, usize) -> [f32; 3] + Sync>(s: &LinearSamples<F>, x0: usize, y0: usize) -> Option<Block> {
    const SIDE: usize = BLOCK + 2;
    let mut px = [[[0.0f32; 3]; SIDE]; SIDE];
    for (dy, row) in px.iter_mut().enumerate() {
        for (dx, p) in row.iter_mut().enumerate() {
            *p = (s.sample)(x0 - 1 + dx, y0 - 1 + dy);
            if !p.iter().zip(&s.floor).all(|(v, floor)| v.is_finite() && v > floor && *v < CLIPPED) {
                return None;
            }
        }
    }
    let (mut sum, mut square) = ([0.0f64; 3], [0.0f64; 3]);
    for rows in px.windows(3) {
        let [above, row, below] = rows else { continue };
        for ((t, m), b) in above.windows(3).zip(row.windows(3)).zip(below.windows(3)) {
            let ([tl, t, tr], [l, p, r], [bl, b, br]) = (t, m, b) else { continue };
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

/// The operator's noise on channel `c` as `slope · signal + constant`, through the quietest blocks of each brightness
/// (`bias`: [`Structure::quiet_bias`]).
fn quiet_line(blocks: &[Block], c: usize, bias: f64) -> Option<(f64, f64)> {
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
            let group = of.get(g * of.len() / groups..(g + 1) * of.len() / groups)?;
            let mean = group.iter().map(|b| b.0).sum::<f64>() / group.len() as f64;
            let mut squares: Vec<f64> = group.iter().map(|b| b.1).collect();
            squares.sort_by(f64::total_cmp);
            let quiet = squares.get((squares.len() as f64 * QUIET) as usize)? / bias;
            // (each group counts by its relative error)
            Some((mean.max(0.0), quiet, 1.0 / (quiet * quiet)))
        })
        .filter(|p| p.2.is_finite())
        .collect();
    (!points.is_empty()).then(|| fit_nonneg_line(&points))
}
