//! The parametric tone curve model shared by the pipeline renderer and the UI curve editor.
//!
//! Lightroom-style tone curve parametric model: four regions (shadows, darks, lights, highlights)
//! separated by three split points. Up to process V14 each region contributes a cosine-windowed bump,
//! summed and forced monotone. From V16 each region bends the curve as Lightroom Classic's does,
//! read off tables measured on a grey wedge of our own ([`tables`]), and the region shifts are
//! summed and forced monotone.
//!
//! One bump model ([`level_of`], built from `bump_window` and [`BUMP_GAIN`]) serves the renderer's
//! table ([`ParametricCurve::new`]) and every editor helper ([`ParametricCurve::raw_level`],
//! `handle_level_at`, `base_level_without`, `level_per_unit`), so a tuning change moves both. The
//! one thing the editor helpers do not do is the forced-monotone pass: they describe the *unforced*
//! sum, because the drag inversion needs a smooth, invertible function of one slider. Where the sum
//! is already monotone the two agree (a test pins it); where it is not, [`ParametricCurve::at`]
//! (the drawn curve, the renderer's) sits at or above [`ParametricCurve::raw_level`].

mod tables;

use std::sync::OnceLock;

use lcc_color::spline::{Lut1, MonotoneCurve};
use lcc_develop::{Process, ToneCurve};

/// The four shape controls of the parametric curve, in graph order: region 0 is the darkest.
pub const PARAM_AMOUNTS: [&str; 4] = ["curve.shadows", "curve.darks", "curve.lights", "curve.highlights"];

/// Resolution the parametric curve is sampled at: the renderer's tone-curve table size
/// ([`crate::finish::CURVE_LUT_N`]), which the GPU kernel reads. The parametric table goes to the
/// kernel as it is when no point curve is composed over it, so the two must be the same number.
pub const PARAM_LUT: usize = crate::finish::CURVE_LUT_N;

/// Output gain of a region at full amount (100): the bump's height before the `4x(1-x)` fade at the ends.
const BUMP_GAIN: f64 = 0.22;
/// How far a bump reaches past its own window, as a fraction of the window's width (each side).
const BUMP_REACH: f64 = 0.75;
/// A bump's fixed extra half-width, as a fraction of the graph, so a collapsed window still has a bump.
const BUMP_PAD: f64 = 0.05;

/// A graph position as the model sees it: NaN reads as black, anything else is clamped to 0..1.
fn clean_x(x: f64) -> f64 {
    if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) }
}

/// A slider amount as the model sees it: NaN reads as 0, anything else is clamped to the slider's range.
fn clean_amount(a: f64) -> f64 {
    if a.is_nan() { 0.0 } else { a.clamp(-100.0, 100.0) }
}

/// The four region windows between the splits (0..s0, s0..s1, s1..s2, s2..1), in graph order.
fn windows(splits: &[f64; 3]) -> [(f64, f64); 4] {
    let [s0, s1, s2] = *splits;
    [(0.0, s0), (s0, s1), (s1, s2), (s2, 1.0)]
}

/// The half-width of the bump of a region owning the window `a..b`, as a fraction of the graph.
fn bump_half(a: f64, b: f64) -> f64 {
    (b - a) * BUMP_REACH + BUMP_PAD
}

/// The cosine window of a region owning `a..b` at `x`: 1 at its centre, 0 from `half` away.
fn bump_window(a: f64, b: f64, x: f64) -> f64 {
    let (ctr, half) = ((a + b) / 2.0, bump_half(a, b));
    if half <= f64::EPSILON {
        return 0.0;
    }
    let t = ((clean_x(x) - ctr) / half).clamp(-1.0, 1.0);
    0.5 + 0.5 * (t * std::f64::consts::PI).cos()
}

/// The unforced curve at `x`: the identity plus the bumps of every region except `skip`, faded to
/// nothing at both ends. This is the one place the bump model is written down.
fn level_of(splits: &[f64; 3], amounts: &[f64; 4], skip: Option<usize>, x: f64) -> f64 {
    let x = clean_x(x);
    let mut d = 0.0;
    for (region, ((a, b), amt)) in windows(splits).into_iter().zip(*amounts).enumerate() {
        if Some(region) == skip || amt == 0.0 {
            continue;
        }
        d += (amt / 100.0) * BUMP_GAIN * bump_window(a, b, x);
    }
    x + d * 4.0 * x * (1.0 - x)
}

/// How the region sliders bend the curve.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    /// V1–V7: a cosine bump per region, `0.22 · amount` high at its centre.
    Bumps,
    /// V16 on: Lightroom Classic's measured region curves.
    Measured,
}

/// The parametric (region) curve of a [`ToneCurve`]: the four region amounts bending the diagonal,
/// summed and then forced monotone.
///
/// This is the renderer's curve, not an approximation of it: both `curve_luts` in the pipeline
/// and the curve editor in the UI use this struct, and the editor's helpers share the renderer's
/// bump model (see the module doc for the one difference, the monotone pass).
#[derive(Clone, Debug)]
pub struct ParametricCurve {
    /// The curve, sampled and already forced monotone.
    lut: [f32; PARAM_LUT],
    /// The three region boundaries as fractions of the graph (0..1).
    pub splits: [f64; 3],
    /// The four region amounts, in graph order (0 = shadows, 3 = highlights).
    pub amounts: [f64; 4],
    shape: Shape,
}

/// The measured region curves as monotone splines: `[region][amount]`, amounts −100, −50, +50, +100.
fn measured() -> &'static [[MonotoneCurve; 4]; 4] {
    static CURVES: OnceLock<[[MonotoneCurve; 4]; 4]> = OnceLock::new();
    CURVES.get_or_init(|| {
        std::array::from_fn(|r| {
            std::array::from_fn(|a| {
                let ys = tables::Y.get(r).and_then(|t| t.get(a));
                let pts: Vec<(f64, f64)> =
                    tables::X.iter().enumerate().map(|(i, &x)| (x as f64, ys.and_then(|y| y.get(i)).copied().unwrap_or(x) as f64)).collect();
                MonotoneCurve::new(&pts)
            })
        })
    })
}

/// Region `region`'s measured shift of the (warped) input `x` at `amount` (−100..100): straight
/// between the amounts measured (0, ±50, ±100).
fn measured_shift(region: usize, amount: f64, x: f64) -> f64 {
    let Some(curves) = measured().get(region) else { return 0.0 };
    let d = |k: usize| curves.get(k).map_or(0.0, |c| c.eval(x) - x);
    let a = amount.clamp(-100.0, 100.0);
    match a {
        a if a >= 50.0 => d(2) + (a - 50.0) / 50.0 * (d(3) - d(2)),
        a if a >= 0.0 => a / 50.0 * d(2),
        a if a >= -50.0 => -a / 50.0 * d(1),
        a => d(1) + (-a - 50.0) / 50.0 * (d(0) - d(1)),
    }
}

impl ParametricCurve {
    /// The V1–V14 curve (cosine bumps); [`Self::for_process`] picks the photo's own.
    pub fn new(c: &ToneCurve) -> ParametricCurve {
        ParametricCurve::for_process(c, Process::V7)
    }

    /// The curve as process `p` draws it.
    pub fn for_process(c: &ToneCurve, p: Process) -> ParametricCurve {
        let s0 = if c.split_shadows.is_nan() { 0.25 } else { (c.split_shadows / 100.0).clamp(0.0, 1.0) };
        let s1 = if c.split_mid.is_nan() { 0.50_f64.max(s0) } else { (c.split_mid / 100.0).clamp(s0, 1.0) };
        let s2 = if c.split_highlights.is_nan() { 0.75_f64.max(s1) } else { (c.split_highlights / 100.0).clamp(s1, 1.0) };
        let clean_amt = |a: f64| if a.is_nan() { 0.0 } else { a.clamp(-100.0, 100.0) };
        let amounts = [clean_amt(c.shadows), clean_amt(c.darks), clean_amt(c.lights), clean_amt(c.highlights)];
        if p < Process::V16 {
            return ParametricCurve::bumps(c);
        }
        let shape = Shape::Measured;
        let mut m = ParametricCurve { lut: [0.0; PARAM_LUT], splits: [s0, s1, s2], amounts, shape };
        let mut prev = 0.0_f32;
        for i in 0..PARAM_LUT {
            let x = i as f64 / (PARAM_LUT - 1) as f64;
            let y = (m.shape_level(x, None).clamp(0.0, 1.0) as f32).max(prev);
            prev = y;
            if let Some(e) = m.lut.get_mut(i) {
                *e = y;
            }
        }
        m
    }

    /// The V1–V14 curve, computed exactly as those processes always have (in `f32`), so their renders never change.
    fn bumps(c: &ToneCurve) -> ParametricCurve {
        let s0 = if c.split_shadows.is_nan() { 0.25 } else { (c.split_shadows / 100.0).clamp(0.0, 1.0) as f32 };
        let s1 = if c.split_mid.is_nan() { 0.50_f32.max(s0) } else { (c.split_mid / 100.0).clamp(s0 as f64, 1.0) as f32 };
        let s2 = if c.split_highlights.is_nan() { 0.75_f32.max(s1) } else { (c.split_highlights / 100.0).clamp(s1 as f64, 1.0) as f32 };
        let splits = [s0 as f64, s1 as f64, s2 as f64];
        let amounts = [c.shadows, c.darks, c.lights, c.highlights].map(clean_amount);
        let mut lut = [0.0_f32; PARAM_LUT];
        let mut prev = 0.0_f32;
        for (i, entry) in lut.iter_mut().enumerate() {
            let x = i as f64 / (PARAM_LUT - 1) as f64;
            let y = level_of(&splits, &amounts, None, x).clamp(0.0, 1.0) as f32;
            prev = prev.max(y);
            *entry = prev;
        }
        ParametricCurve { lut, splits, amounts, shape: Shape::Bumps }
    }

    /// How the Highlights region reads its table: the input axis with the highlight split taken to where the
    /// table has it (75), and the other splits left at theirs. Lightroom Classic's Shadows, Darks and Lights bells
    /// barely move with the splits, and its Highlights bell follows only the highlight split (round 13: Darks +21
    /// at splits 10 / 56 / 90 lifts a grey chart within 0.3 L* of the default splits' lift; Highlights −60 at split
    /// 90 pulls +1.6 EV down 2.2 L*, at 75 about 6). The split is held to 65..90 (90 is the furthest measured),
    /// so a split dragged to either end never squeezes the bell into a step.
    fn highlight_knots(&self) -> ([f64; 5], [f64; 5]) {
        let s2 = self.split_x(2).clamp(0.65, 0.9);
        ([0.0, 0.25, 0.5, s2, 1.0], [0.0, 0.25, 0.5, 0.75, 1.0])
    }

    /// Piecewise-straight map taking knots `from` to knots `to` (a segment of no width is skipped).
    fn warp(x: f64, from: &[f64; 5], to: &[f64; 5]) -> f64 {
        for i in 0..4 {
            let (Some(&a), Some(&b), Some(&c), Some(&d)) = (from.get(i), from.get(i + 1), to.get(i), to.get(i + 1)) else { break };
            if x <= b && b - a > 1e-9 {
                return c + (x - a).max(0.0) / (b - a) * (d - c);
            }
        }
        to.get(4).copied().unwrap_or(1.0)
    }

    /// The curve at `x` before the monotone pass and the clamp, with region `replace.0` set to
    /// `replace.1` instead of its slider.
    fn shape_level(&self, x: f64, replace: Option<(usize, f64)>) -> f64 {
        let x = if x.is_nan() { 0.0 } else { x.clamp(0.0, 1.0) };
        let amount = |i: usize| match replace {
            Some((r, a)) if r == i => a,
            _ => self.amounts.get(i).copied().unwrap_or(0.0),
        };
        match self.shape {
            Shape::Bumps => level_of(&self.splits, &[amount(0), amount(1), amount(2), amount(3)], None, x),
            // each region's shift is added to the input itself: no unwarp of the output, which put a step
            // in the curve wherever moved splits squeezed a segment
            Shape::Measured => {
                let (user, table) = self.highlight_knots();
                let mut y = x;
                for i in 0..4 {
                    let amt = amount(i);
                    if amt != 0.0 {
                        let w = if i == 3 { Self::warp(x, &user, &table) } else { x };
                        y += measured_shift(i, amt, w);
                    }
                }
                y
            }
        }
    }

    /// Convert the evaluated parametric curve into a 1024-entry [`Lut1`].
    pub fn to_lut(&self) -> Lut1 {
        Lut1 { v: self.lut.to_vec() }
    }

    /// The curve at `x` (0 = black, 1 = white), read off the table (so it never overshoots the ends).
    pub fn at(&self, x: f64) -> f64 {
        let x = clean_x(x) as f32;
        let at = x * (PARAM_LUT - 1) as f32;
        let i = at.floor().clamp(0.0, (PARAM_LUT - 1) as f32) as usize;
        let cur = self.lut.get(i).copied().unwrap_or(0.0);
        let next = self.lut.get(i + 1).copied().unwrap_or(cur);
        let f = at - i as f32;
        (cur + (next - cur) * f) as f64
    }

    /// The curve at `x` before the forced-monotone pass and before the clamp to 0..1: the sum the
    /// table is built from, in the model's own precision. Equal to [`Self::at`] wherever the sum
    /// is monotone and inside the range; [`Self::at`] is never below it (clamped) where it is not.
    pub fn raw_level(&self, x: f64) -> f64 {
        self.shape_level(x, None)
    }

    /// Where region `region`'s handle sits on the input axis: the middle of its own window, so a
    /// handle never has to cross a split to be grabbed.
    pub fn region_x(&self, region: usize) -> f64 {
        let (a, b) = self.region_window(region);
        (a + b) / 2.0
    }

    /// The window (two splits, as fractions of the graph) region `region` owns.
    pub fn region_window(&self, region: usize) -> (f64, f64) {
        let [w0, w1, w2, w3] = windows(&self.splits);
        match region {
            0 => w0,
            1 => w1,
            2 => w2,
            _ => w3,
        }
    }

    /// The half-width of region `region`'s own bump, as fraction of the graph.
    pub fn region_half(&self, region: usize) -> f64 {
        let (a, b) = self.region_window(region);
        bump_half(a, b)
    }

    /// The cosine window region `region` applies at `x` (1 at its centre, 0 at the window edges).
    pub fn region_window_at(&self, region: usize, x: f64) -> f64 {
        let (a, b) = self.region_window(region);
        bump_window(a, b, x)
    }

    /// The region that owns graph position `x`: the one whose own window contains it. The four
    /// windows tile 0..1, so this is always defined and a drag anywhere on the curve moves exactly
    /// one slider — the region under the pointer.
    pub fn region_at(&self, x: f64) -> usize {
        let x = clean_x(x);
        let s0 = self.split_x(0);
        let s1 = self.split_x(1);
        let s2 = self.split_x(2);
        if x <= s0 {
            0
        } else if x <= s1 {
            1
        } else if x <= s2 {
            2
        } else {
            3
        }
    }

    /// How much output level region `region`'s bump gains at `x` per unit of its slider, under V1–V7: the
    /// bump is linear in the amount, so this is a constant for a given `x`. A V1–V7 drag converts the
    /// pointer's vertical motion into a slider change through it ([`Self::amount_after_drag`]).
    pub fn level_per_unit(&self, region: usize, x: f64) -> f64 {
        let x = clean_x(x);
        BUMP_GAIN / 100.0 * self.region_window_at(region, x) * 4.0 * x * (1.0 - x)
    }

    /// The baseline level at `x` from the identity diagonal plus the contributions of all regions
    /// *except* `region`, before the forced-monotone pass. Used when inverting the model for
    /// `region` while holding the other three regions fixed.
    pub fn base_level_without(&self, region: usize, x: f64) -> f64 {
        level_of(&self.splits, &self.amounts, Some(region), x)
    }

    /// The curve level region `region` sits at when its slider holds `amount` (NaN reads as 0), at
    /// graph position `x`, holding the other regions fixed at their current settings.
    pub fn handle_level_at(&self, region: usize, amount: f64, x: f64) -> f64 {
        self.shape_level(x, Some((region, clean_amount(amount)))).clamp(0.0, 1.0)
    }

    /// The amount that puts region `region`'s curve at `level` at `x`, with the other three
    /// regions held fixed — the inverse of [`Self::handle_level_at`]. A level the region cannot
    /// reach saturates rather than jumping; a NaN level or position, or a position where the region
    /// has no effect (the ends), returns the region's current amount.
    pub fn amount_at_level(&self, region: usize, level: f64, x: f64) -> f64 {
        let current = self.amounts.get(region).copied().unwrap_or(0.0);
        let level = if level.is_nan() { return current } else { level.clamp(0.0, 1.0) };
        match self.shape {
            Shape::Bumps => {
                let per_unit = self.level_per_unit(region, x);
                if per_unit.abs() <= f64::EPSILON {
                    return current;
                }
                let base = self.base_level_without(region, x);
                ((level - base) / per_unit).clamp(-100.0, 100.0).round()
            }
            Shape::Measured => self.measured_amount(region, level, x, current),
        }
    }

    /// The V16 amount that puts region `region`'s curve at `level` at `x`. Where the curve is flat in the amount
    /// (pinned at black or white), several amounts give that level: `prefer` is kept when it is one of them,
    /// so a drag never jumps the slider along a stretch the eye can't see move.
    fn measured_amount(&self, region: usize, level: f64, x: f64, prefer: f64) -> f64 {
        let f = |a: f64| self.handle_level_at(region, a, x);
        let level = level.clamp(0.0, 1.0);
        if (f(prefer) - level).abs() < 1e-6 || f(100.0) - f(-100.0) <= 1e-9 {
            return prefer;
        }
        // the measured level rises with the amount: halve the amount range
        let (mut lo, mut hi) = (-100.0_f64, 100.0_f64);
        for _ in 0..40 {
            let mid = (lo + hi) / 2.0;
            if f(mid) < level {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        ((lo + hi) / 2.0).round()
    }

    /// The amount a drag gives region `region`: it was grabbed at `x` while the slider held `initial`,
    /// and the pointer has since moved the region curve `delta_level` up (down, if negative).
    pub fn amount_after_drag(&self, region: usize, initial: f64, delta_level: f64, x: f64) -> f64 {
        match self.shape {
            Shape::Bumps => {
                let per_unit = self.level_per_unit(region, x);
                if per_unit.abs() > f64::EPSILON { (initial + delta_level / per_unit).clamp(-100.0, 100.0).round() } else { initial }
            }
            Shape::Measured => self.measured_amount(region, self.handle_level_at(region, initial, x) + delta_level, x, initial),
        }
    }

    /// The graph position split `split` (0..=2) sits at, 0..1.
    pub fn split_x(&self, split: usize) -> f64 {
        self.splits.get(split).copied().unwrap_or(0.5)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_finite_or_inverted_splits_do_not_panic_or_poison_curve() {
        let c = ToneCurve {
            split_shadows: 80.0,
            split_mid: 20.0,
            split_highlights: f64::NAN,
            shadows: f64::NAN,
            lights: f64::INFINITY,
            ..Default::default()
        };
        let model = ParametricCurve::new(&c);
        assert!(model.at(0.5).is_finite());
        assert!(model.at(f64::NAN).is_finite());
        assert!(model.region_at(f64::NAN) < 4);
        assert!((model.splits[0] - 0.8).abs() < 1e-6);
        assert!((model.splits[1] - 0.8).abs() < 1e-6);
        assert!((model.splits[2] - 0.8).abs() < 1e-6);
    }

    #[test]
    fn horizontal_inversion_at_x_0_51_with_darks_60_preserves_zero_lights() {
        let c = ToneCurve { darks: 60.0, lights: 0.0, ..Default::default() };
        let model = ParametricCurve::new(&c);
        assert_eq!(model.region_at(0.51), 2, "x=0.51 is inside the Lights region");
        let level = model.at(0.51);
        // the level is the diagonal plus the Darks bump (Lights is 0), whatever the model's tuning: the Lights handle at 0 sits on it
        assert!(level > 0.51, "Darks +60 lifts the curve at 0.51: {level}");
        assert!((level - model.handle_level_at(2, 0.0, 0.51)).abs() < 1e-5, "{level}");
        // With other regions held fixed, inverting at level ~0.5619 must return Lights = 0, NOT 45!
        let lights = model.amount_at_level(2, level, 0.51);
        assert_eq!(lights, 0.0, "zero vertical delta preserves Lights=0: {lights}");
    }

    #[test]
    fn a_curve_level_and_its_amount_are_inverses_with_other_regions_present() {
        let c = ToneCurve { shadows: 20.0, darks: -30.0, lights: 40.0, highlights: -10.0, ..Default::default() };
        let model = ParametricCurve::new(&c);
        for region in 0..4 {
            let centre = model.region_x(region);
            let (_, upper) = model.region_window(region);
            for x in [centre, centre + (upper - centre) * 0.5] {
                for amount in [-100.0, -40.0, 0.0, 30.0, 100.0] {
                    let level = model.handle_level_at(region, amount, x);
                    let back = model.amount_at_level(region, level, x);
                    assert!((back - amount).abs() <= 1.0, "region {region} at {x}: {amount} -> {level} -> {back}");
                }
            }
        }
    }

    /// The longest run of graph positions in `lo..hi` over which the curve does not rise.
    fn longest_flat_run(m: &ParametricCurve, lo: f64, hi: f64) -> usize {
        let (mut run, mut best) = (0, 0);
        let n = 512;
        let mut prev = m.at(lo);
        for i in 1..=n {
            let y = m.at(lo + (hi - lo) * i as f64 / n as f64);
            run = if y - prev < 1e-5 { run + 1 } else { 0 };
            best = best.max(run);
            prev = y;
        }
        best
    }

    /// Darks and Lights at full strength bend the V1–V7 curve so far that it folds back, and the
    /// monotone pass turns that into a flat band: a range of mid-tones that all come out the same level
    /// (posterised skies and skin). Lightroom's curve keeps rising through the mid-tones, and so does V16's.
    #[test]
    fn v8_darks_and_lights_never_flatten_the_mid_tones() {
        let mut old_flat = 0;
        for (darks, lights) in [(-100.0, 0.0), (100.0, 0.0), (0.0, -100.0), (0.0, 100.0), (-100.0, 100.0), (100.0, -100.0)] {
            let c = ToneCurve { darks, lights, ..Default::default() };
            old_flat = old_flat.max(longest_flat_run(&ParametricCurve::for_process(&c, Process::V7), 0.2, 0.8));
            let new = longest_flat_run(&ParametricCurve::for_process(&c, Process::V16), 0.2, 0.8);
            assert!(new <= 2, "Darks {darks}, Lights {lights}: V9 is flat over {new} of 512 steps");
        }
        assert!(old_flat > 20, "the old curve's flat band, or this proves nothing: {old_flat}");
    }

    /// V16's region curves go through Lightroom Classic's measured levels on the wedge, at every patch and
    /// every amount measured, and halfway between 0 and ±50 they are halfway there.
    #[test]
    fn v8_regions_follow_the_wedge() {
        for r in 0..4 {
            for (k, amount) in [-100.0, -50.0, 50.0, 100.0].into_iter().enumerate() {
                let mut c = ToneCurve::default();
                match r {
                    0 => c.shadows = amount,
                    1 => c.darks = amount,
                    2 => c.lights = amount,
                    _ => c.highlights = amount,
                }
                let m = ParametricCurve::for_process(&c, Process::V16);
                let mut half = c.clone();
                match r {
                    0 => half.shadows = amount / 2.0,
                    1 => half.darks = amount / 2.0,
                    2 => half.lights = amount / 2.0,
                    _ => half.highlights = amount / 2.0,
                }
                let h = ParametricCurve::for_process(&half, Process::V16);
                for (i, &x) in tables::X.iter().enumerate() {
                    let want = tables::Y[r][k][i] as f64;
                    let got = m.at(x as f64);
                    assert!((got - want).abs() < 0.002, "region {r} at {amount}, x {x}: {got} vs Lightroom {want}");
                    if k == 1 || k == 2 {
                        let mid = (x as f64 + want) / 2.0;
                        assert!((h.at(x as f64) - mid).abs() < 0.002, "region {r} at {}, x {x}", amount / 2.0);
                    }
                }
            }
        }
    }

    /// The flat curve stays the diagonal, and V16 handles the same hostile settings as V7.
    #[test]
    fn v8_flat_and_hostile_curves() {
        let m = ParametricCurve::for_process(&ToneCurve::default(), Process::V16);
        for i in 0..=20 {
            let x = i as f64 / 20.0;
            assert!((m.at(x) - x).abs() < 0.002, "no sliders, no change at {x}: {}", m.at(x));
        }
        let c = ToneCurve {
            split_shadows: 80.0,
            split_mid: 20.0,
            split_highlights: f64::NAN,
            shadows: f64::NAN,
            darks: -100.0,
            lights: f64::INFINITY,
            highlights: f64::NEG_INFINITY,
            ..Default::default()
        };
        let m = ParametricCurve::for_process(&c, Process::V16);
        let mut prev = 0.0;
        for i in 0..=100 {
            let y = m.at(i as f64 / 100.0);
            assert!(y.is_finite() && (0.0..=1.0).contains(&y) && y >= prev, "at {i}: {y}");
            prev = y;
        }
        for region in 0..4 {
            assert!(m.amount_at_level(region, f64::NAN, 0.5).is_finite());
            assert!(m.amount_after_drag(region, 0.0, f64::INFINITY, 0.5).abs() <= 100.0);
        }
    }

    /// CIE L* of a linear luminance.
    fn lstar(y: f64) -> f64 {
        let f = if y > 216.0 / 24389.0 { y.cbrt() } else { (24389.0 / 27.0 * y + 16.0) / 116.0 };
        116.0 * f - 16.0
    }

    fn srgb_encode(l: f64) -> f64 {
        if l <= 0.0031308 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 }
    }

    fn srgb_decode(v: f64) -> f64 {
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    }

    /// Splits barely move Lightroom Classic's region bells. Darks +21 with the splits at 10 / 56 / 90 (a sunset
    /// edit's) lifts a grey chart as at the default splits, not twice as much with a step at the first split
    /// (round 13: LrC exports of our own chart, 18 greys from −8 to +2.2 EV, ProPhoto exports converted by their
    /// ICC profile; L* change from the unadjusted chart).
    #[test]
    fn v9_moved_splits_keep_lightrooms_darks_bell() {
        const LRC: [f64; 18] = [0.2, 0.3, 0.4, 0.7, 1.2, 1.7, 2.2, 2.6, 2.9, 3.6, 4.0, 4.0, 4.2, 3.9, 3.5, 2.4, 1.0, 0.2];
        let c = ToneCurve { darks: 21.0, split_shadows: 10.0, split_mid: 56.0, split_highlights: 90.0, ..Default::default() };
        let m = ParametricCurve::for_process(&c, Process::V16);
        for (i, want) in LRC.into_iter().enumerate() {
            let ev = -8.0 + 0.6 * i as f64;
            let x = srgb_encode(0.18 * 2.0_f64.powf(ev));
            let got = lstar(srgb_decode(m.at(x))) - lstar(srgb_decode(x));
            assert!((got - want).abs() < 1.0, "{ev:+.1} EV: L* {got:+.2} vs Lightroom {want:+.1}");
        }
    }

    /// The largest change of slope between neighbouring steps of a 256-step ramp, inside the open range (where the
    /// curve is pinned at black or white its slope drops to 0, which is no step). A jump in slope is a band in a
    /// smooth sky.
    fn worst_kink(m: &ParametricCurve) -> f64 {
        let n = 255;
        let y: Vec<f64> = (0..=n).map(|i| m.at(i as f64 / n as f64)).collect();
        let slope: Vec<f64> = y.windows(2).map(|w| (w[1] - w[0]) * n as f64).collect();
        let mut worst = 0.0_f64;
        for (i, s) in slope.windows(2).enumerate() {
            let at = y[i + 1];
            if at > 0.002 && at < 0.998 {
                worst = worst.max((s[1] - s[0]).abs());
            }
        }
        worst
    }

    /// Moved splits never put a step in a smooth ramp. At the default splits the slope changes by at most 0.67
    /// between neighbouring steps (every region at +100); the warp V16 had before jumped 2.7 for Darks +21 alone
    /// at splits 10 / 56 / 90. Any split, any setting, stays under 1.2.
    #[test]
    fn v9_moved_splits_put_no_step_in_a_ramp() {
        let settings = [
            [0.0, 21.0, 0.0, 0.0],
            [-5.0, 21.0, 5.0, -60.0],
            [100.0, 100.0, 100.0, 100.0],
            [-100.0, -100.0, -100.0, -100.0],
            [100.0, -100.0, 100.0, -100.0],
            [-100.0, 100.0, -100.0, 100.0],
            [0.0, 0.0, 0.0, 100.0],
            [0.0, 0.0, 0.0, -100.0],
        ];
        let splits = [
            (25.0, 50.0, 75.0),
            (10.0, 56.0, 90.0),
            (5.0, 50.0, 98.0),
            (40.0, 60.0, 60.0),
            (20.0, 30.0, 55.0),
            (25.0, 50.0, 99.0),
            (25.0, 50.0, 51.0),
        ];
        for [shadows, darks, lights, highlights] in settings {
            for (s0, s1, s2) in splits {
                let c =
                    ToneCurve { shadows, darks, lights, highlights, split_shadows: s0, split_mid: s1, split_highlights: s2, ..Default::default() };
                let k = worst_kink(&ParametricCurve::for_process(&c, Process::V16));
                assert!(k < 1.2, "{shadows}/{darks}/{lights}/{highlights} at {s0}/{s1}/{s2}: slope jumps {k:.2}");
            }
        }
    }

    /// Of the three splits only the highlight one moves a region, and only its own: Highlights −50 with the split
    /// at 90 pulls a light grey down less than at 75 (Lightroom: −2.2 L* vs our −4.2 before, at +1.6 EV), while
    /// Darks ignores where its splits sit.
    #[test]
    fn v9_only_the_highlight_split_moves_its_region() {
        let at = |c: ToneCurve| ParametricCurve::for_process(&c, Process::V16);
        let plain = at(ToneCurve { darks: 50.0, ..Default::default() });
        let wide = at(ToneCurve { darks: 50.0, split_shadows: 15.0, split_mid: 40.0, split_highlights: 75.0, ..Default::default() });
        for i in 0..=20 {
            let x = i as f64 / 20.0;
            assert!((wide.at(x) - plain.at(x)).abs() < 0.002, "Darks at {x}: {} vs {}", wide.at(x), plain.at(x));
        }
        let hl = at(ToneCurve { highlights: -50.0, ..Default::default() });
        let hl90 = at(ToneCurve { highlights: -50.0, split_highlights: 90.0, ..Default::default() });
        assert!(hl.at(0.8) < hl90.at(0.8) - 0.005, "split 90 pulls 0.8 down less: {} vs {}", hl90.at(0.8), hl.at(0.8));
        for x in [0.0, 1.0] {
            assert!((hl90.at(x) - hl.at(x)).abs() < 0.01, "black and white stay put at {x}");
        }
    }

    /// Where V16's curve is pinned at white, a drag that has not moved up or down keeps the slider where it was
    /// (Highlights +100 grabbed near white used to drop to 36 on the first frame).
    #[test]
    fn v8_a_still_drag_keeps_the_slider() {
        let m = ParametricCurve::for_process(&ToneCurve { highlights: 100.0, ..Default::default() }, Process::V16);
        assert_eq!(m.amount_after_drag(3, 100.0, 0.0, 0.875), 100.0);
        assert_eq!(m.amount_at_level(3, m.at(0.875), 0.875), 100.0);
        assert!(m.amount_after_drag(3, 100.0, -0.05, 0.875) < 100.0, "a drag down still lowers it");
    }

    fn curve_of(amounts: [f64; 4]) -> ToneCurve {
        ToneCurve { shadows: amounts[0], darks: amounts[1], lights: amounts[2], highlights: amounts[3], ..Default::default() }
    }

    /// Every combination of the grid {-100, -50, 0, 50, 100} over the four sliders.
    fn amount_grid() -> Vec<[f64; 4]> {
        let v = [-100.0, -50.0, 0.0, 50.0, 100.0];
        let mut out = Vec::new();
        for a in v {
            for b in v {
                for c in v {
                    for d in v {
                        out.push([a, b, c, d]);
                    }
                }
            }
        }
        out
    }

    #[test]
    fn the_table_is_non_decreasing_and_inside_the_range_for_any_amounts() {
        for amounts in amount_grid() {
            let lut = ParametricCurve::new(&curve_of(amounts)).to_lut();
            assert_eq!(lut.v.len(), PARAM_LUT);
            assert!(lut.v.iter().all(|v| (0.0..=1.0).contains(v)), "{amounts:?}: out of range");
            for (i, w) in lut.v.windows(2).enumerate() {
                assert!(w[1] >= w[0], "{amounts:?}: table falls at entry {i}: {} -> {}", w[0], w[1]);
            }
            assert_eq!(lut.v.first().copied(), Some(0.0), "{amounts:?}: black stays black");
            assert_eq!(lut.v.last().copied(), Some(1.0), "{amounts:?}: white stays white");
        }
    }

    #[test]
    fn the_forced_monotone_pass_holds_the_table_where_the_sum_falls() {
        // Shadows, Darks and Highlights at -100 with Lights at +50: the summed bumps fall somewhere
        // (so the pass is what keeps the table non-decreasing), and there the table holds the
        // earlier, higher value instead of following the sum down.
        let model = ParametricCurve::new(&curve_of([-100.0, -100.0, 50.0, -100.0]));
        let lut = model.to_lut();
        let n = PARAM_LUT - 1;
        let mut held = 0;
        let mut running_max = 0.0_f64;
        for i in 0..=n {
            let raw = model.raw_level(i as f64 / n as f64).clamp(0.0, 1.0);
            running_max = running_max.max(raw);
            let entry = lut.v.get(i).copied().unwrap_or(f32::NAN) as f64;
            assert!((entry - running_max).abs() < 1e-5, "entry {i}: table {entry} vs running maximum of the sum {running_max}");
            if raw < running_max - 1e-4 {
                held += 1;
            }
        }
        assert!(held > 0, "this curve must fall somewhere, or the test checks nothing");
    }

    #[test]
    fn amounts_are_clamped_to_the_sliders_range() {
        let at_limit = ParametricCurve::new(&curve_of([100.0, -100.0, 100.0, -100.0])).to_lut().v;
        for big in [101.0, 250.0, 1e6, f64::INFINITY] {
            let c = ParametricCurve::new(&curve_of([big, -big, big, -big]));
            assert_eq!(c.amounts, [100.0, -100.0, 100.0, -100.0], "amount {big}");
            assert_eq!(c.to_lut().v, at_limit, "amount {big}: the table is the one at the limit");
        }
        let c = ParametricCurve::new(&curve_of([f64::NEG_INFINITY, f64::NAN, 100.0, 99.0]));
        assert_eq!(c.amounts, [-100.0, 0.0, 100.0, 99.0], "NaN reads as zero, in-range amounts are untouched");
        assert!(c.to_lut().v.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn each_split_falls_back_on_its_own_when_it_is_nan() {
        let from = |s: [f64; 3]| {
            ParametricCurve::new(&ToneCurve { split_shadows: s[0], split_mid: s[1], split_highlights: s[2], ..Default::default() }).splits
        };
        let near = |got: [f64; 3], want: [f64; 3]| got.iter().zip(want).all(|(g, w)| (g - w).abs() < 1e-6);
        assert!(near(from([f64::NAN, 50.0, 75.0]), [0.25, 0.5, 0.75]));
        assert!(near(from([25.0, f64::NAN, 75.0]), [0.25, 0.5, 0.75]));
        assert!(near(from([25.0, 50.0, f64::NAN]), [0.25, 0.5, 0.75]));
        // the defaults never fall below the split before them
        assert!(near(from([90.0, f64::NAN, f64::NAN]), [0.9, 0.9, 0.9]));
        assert!(near(from([10.0, 60.0, f64::NAN]), [0.1, 0.6, 0.75]));
        assert!(near(from([10.0, 90.0, f64::NAN]), [0.1, 0.9, 0.9]));
    }

    #[test]
    fn every_helper_takes_nan_and_reads_it_as_the_dark_end() {
        let model = ParametricCurve::new(&curve_of([20.0, -30.0, 40.0, -10.0]));
        for region in 0..4 {
            let at_black = |f: &dyn Fn(f64) -> f64| (f(f64::NAN), f(0.0));
            let (nan, zero) = at_black(&|x| model.level_per_unit(region, x));
            assert!(nan.is_finite() && nan == zero, "level_per_unit({region}, NaN) = {nan}");
            let (nan, zero) = at_black(&|x| model.base_level_without(region, x));
            assert!(nan.is_finite() && nan == zero, "base_level_without({region}, NaN) = {nan}");
            let (nan, zero) = at_black(&|x| model.handle_level_at(region, 30.0, x));
            assert!(nan.is_finite() && nan == zero, "handle_level_at({region}, 30, NaN) = {nan}");
            let (nan, zero) = at_black(&|x| model.region_window_at(region, x));
            assert!(nan.is_finite() && nan == zero, "region_window_at({region}, NaN) = {nan}");
            let (nan, zero) = at_black(&|x| model.raw_level(x));
            assert!(nan.is_finite() && nan == zero);
            // a NaN amount is a zero slider
            let level = model.handle_level_at(region, f64::NAN, 0.4);
            assert_eq!(level, model.handle_level_at(region, 0.0, 0.4), "region {region}: NaN amount");
            // inverting a NaN level, or at a NaN position, changes nothing
            let current = model.amounts.get(region).copied().unwrap_or(f64::NAN);
            assert_eq!(model.amount_at_level(region, f64::NAN, 0.4), current, "region {region}: NaN level");
            assert_eq!(model.amount_at_level(region, 0.5, f64::NAN), current, "region {region}: NaN position (the end has no reach)");
        }
    }

    #[test]
    fn the_editor_helpers_follow_the_curve_the_renderer_draws() {
        // Where the summed bumps are monotone, the table is the sum: the handle sits on the line.
        let model = ParametricCurve::new(&curve_of([20.0, -30.0, 40.0, -10.0]));
        for i in 0..=40 {
            let x = i as f64 / 40.0;
            for region in 0..4 {
                let handle = model.handle_level_at(region, model.amounts.get(region).copied().unwrap_or(0.0), x);
                assert!((handle - model.at(x)).abs() < 1e-5, "region {region} at {x}: handle {handle} vs curve {}", model.at(x));
            }
            assert!((model.raw_level(x) - model.at(x)).abs() < 1e-5);
        }
        // Where they are not, the drawn (forced monotone) curve is at or above the sum, never below.
        let model = ParametricCurve::new(&curve_of([-100.0, -100.0, 50.0, -100.0]));
        let mut above = 0;
        for i in 0..=200 {
            let x = i as f64 / 200.0;
            let (drawn, raw) = (model.at(x), model.raw_level(x).clamp(0.0, 1.0));
            assert!(drawn >= raw - 1e-5, "at {x}: drawn {drawn} below the sum {raw}");
            if drawn > raw + 1e-3 {
                above += 1;
            }
        }
        assert!(above > 0, "the pass must bite somewhere on this curve");
    }

    #[test]
    fn the_bump_model_has_its_documented_height_and_reach() {
        // Shadows at +100 on the default splits: window 0..0.25, centre 0.125, half-width 0.25 * 0.75 + 0.05.
        let model = ParametricCurve::new(&curve_of([100.0, 0.0, 0.0, 0.0]));
        let (x, half) = (0.125, 0.25 * 0.75 + 0.05);
        assert!((model.region_half(0) - half).abs() < 1e-12);
        // at the centre: the identity plus the full gain, faded by 4x(1-x)
        let want = x + 0.22 * 4.0 * x * (1.0 - x);
        assert!((model.at(x) - want).abs() < 1e-4, "centre: {} vs {want}", model.at(x));
        // beyond the bump's half-width the region adds nothing
        let far = x + half + 0.01;
        assert!((model.at(far) - far).abs() < 1e-4, "outside the reach the curve is the identity: {}", model.at(far));
    }

    #[test]
    fn a_position_on_a_split_belongs_to_the_darker_region() {
        // default splits 0.25, 0.5, 0.75: `region_at` is `<=` on each, so ties go to the lower region
        let model = ParametricCurve::new(&ToneCurve::default());
        let next = |x: f64| f64::from_bits(x.to_bits() + 1);
        for (split, below) in [(0.25, 0), (0.5, 1), (0.75, 2)] {
            assert_eq!(model.region_at(split), below, "on the split at {split}");
            assert_eq!(model.region_at(next(split)), below + 1, "just past the split at {split}");
        }
        assert_eq!((model.region_at(0.0), model.region_at(1.0)), (0, 3));
        // the end regions own what is beyond the graph as well
        assert_eq!((model.region_at(-1.0), model.region_at(2.0)), (0, 3));
    }
}
