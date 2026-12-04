//! The parametric tone curve model shared by the pipeline renderer and the UI curve editor.
//!
//! Lightroom-style tone curve parametric model: four regions (shadows, darks, lights, highlights)
//! separated by three split points. Each region contributes a cosine-windowed bump, summed and
//! forced monotone.
//!
//! One bump model ([`level_of`], built from `bump_window` and [`BUMP_GAIN`]) serves the renderer's
//! table ([`ParametricCurve::new`]) and every editor helper ([`ParametricCurve::raw_level`],
//! `handle_level_at`, `base_level_without`, `level_per_unit`), so a tuning change moves both. The
//! one thing the editor helpers do not do is the forced-monotone pass: they describe the *unforced*
//! sum, because the drag inversion needs a smooth, invertible function of one slider. Where the sum
//! is already monotone the two agree (a test pins it); where it is not, [`ParametricCurve::at`]
//! (the drawn curve, the renderer's) sits at or above [`ParametricCurve::raw_level`].

use lcc_color::spline::Lut1;
use lcc_develop::ToneCurve;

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

/// The parametric (region) curve of a [`ToneCurve`]: the four region amounts, each a cosine bump
/// over its window between two splits, summed and then forced monotone.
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
}

impl ParametricCurve {
    pub fn new(c: &ToneCurve) -> ParametricCurve {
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
        ParametricCurve { lut, splits, amounts }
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
        level_of(&self.splits, &self.amounts, None, x)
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

    /// How much output level region `region`'s bump gains at `x` per unit of its slider: the bump is
    /// linear in the amount, so this is a constant for a given `x`. A drag converts the pointer's
    /// vertical motion into a slider change through it.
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
        (self.base_level_without(region, x) + clean_amount(amount) * self.level_per_unit(region, x)).clamp(0.0, 1.0)
    }

    /// The amount that puts region `region`'s curve at `level` at `x`, with the other three
    /// regions held fixed — the inverse of [`Self::handle_level_at`]. A level the region cannot
    /// reach saturates rather than jumping; a NaN level or position, or a position where the region
    /// has no effect (the ends), returns the region's current amount.
    pub fn amount_at_level(&self, region: usize, level: f64, x: f64) -> f64 {
        let per_unit = self.level_per_unit(region, x);
        if level.is_nan() || per_unit.abs() <= f64::EPSILON {
            return self.amounts.get(region).copied().unwrap_or(0.0);
        }
        let base = self.base_level_without(region, x);
        ((level.clamp(0.0, 1.0) - base) / per_unit).clamp(-100.0, 100.0).round()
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
