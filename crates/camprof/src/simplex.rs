// Ported from RADcamProfiles (github.com/OneSlips/RADcamProfiles, commit dd8003f, crates/engine/src/simplex.rs),
// Copyright (c) 2026 RAD Films - Roman Alurkoff, MIT; relicensed MIT OR Apache-2.0 by its author.
// Modified by the porting contributors (2026): no panics on bad input, the app's frame type.
//! Nelder-Mead downhill simplex minimization.
//!
//! A compact, dependency-free implementation used by the forward-matrix fit
//! in `profile` (and the unreferenced `matopt`). It is a direct-search method:
//! no derivatives are needed, which suits objective functions built from
//! colour differences.
//!
//! The implementation is deterministic. Simplex setup, reflection, expansion
//! and contraction follow the classical coefficients, and iteration stops as
//! soon as the standard deviation of the vertex values drops below the
//! requested epsilon, relative to the size of the objective (see
//! [`SimplexOptions::epsilon`]).
//!
//! An objective that returns NaN or infinity is treated as the worst possible
//! value ([`f64::MAX`]), so such a point is never preferred and never
//! poisons the stop test.

/// Coefficients of the classical Nelder-Mead scheme.
const ALPHA: f64 = 1.0;
const BETA: f64 = 0.5;
const GAMMA: f64 = 2.0;

/// Tuning for a minimization run.
pub struct SimplexOptions<'a> {
    /// Convergence threshold on the standard deviation of vertex values,
    /// relative to `1 + |mean vertex value|`.
    pub epsilon: f64,
    /// Size of the initial simplex, relative to the problem scale.
    pub scale: f64,
    /// Optional projection applied to every candidate point, for constrained
    /// problems such as "keep these coefficients non-negative".
    pub constrain: Option<&'a dyn Fn(&mut [f64])>,
    /// Iteration cap. Defaults to [`DEFAULT_MAX_ITERATIONS`] when zero.
    pub max_iterations: usize,
}

/// The iteration cap used when [`SimplexOptions::max_iterations`] is zero.
pub const DEFAULT_MAX_ITERATIONS: usize = 100_000;

impl core::fmt::Debug for SimplexOptions<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SimplexOptions")
            .field("epsilon", &self.epsilon)
            .field("scale", &self.scale)
            .field("constrained", &self.constrain.is_some())
            .field("max_iterations", &self.max_iterations)
            .finish()
    }
}

impl Default for SimplexOptions<'_> {
    fn default() -> Self {
        Self { epsilon: 1.0e-7, scale: 1.0, constrain: None, max_iterations: DEFAULT_MAX_ITERATIONS }
    }
}

/// Result of a minimization run.
#[derive(Clone, Debug)]
pub struct SimplexResult {
    /// The objective at the best point found, which is also written back into
    /// the caller's slice. [`f64::MAX`] when every point evaluated was
    /// non-finite.
    pub value: f64,
    /// Number of objective function evaluations.
    pub evaluations: usize,
    /// Iterations performed.
    pub iterations: usize,
}

/// Minimize `objective` starting from `start`, which is updated in place with
/// the best point found.
///
/// The dimensionality is taken from the length of `start`. An empty `start`
/// has nothing to search: the objective is evaluated once and returned.
pub fn minimize<F>(objective: F, start: &mut [f64], options: &SimplexOptions<'_>) -> SimplexResult
where
    F: Fn(&[f64]) -> f64,
{
    let end = run(&objective, start, options);
    start.copy_from_slice(&end.vertices[end.best]);
    end.result
}

/// The simplex as it stood when the search stopped.
struct Ended {
    result: SimplexResult,
    vertices: Vec<Vec<f64>>,
    /// Only the tests read this (the vertex values must match their vertices).
    #[cfg_attr(not(test), allow(dead_code))]
    values: Vec<f64>,
    best: usize,
    /// How many iterations ended in the shrink step (read by the tests).
    #[cfg_attr(not(test), allow(dead_code))]
    shrinks: usize,
}

/// Map an objective value onto something the comparisons and the stop test can
/// order: NaN and the infinities become [`f64::MAX`], the worst value.
fn finite_or_worst(v: f64) -> f64 {
    if v.is_finite() { v } else { f64::MAX }
}

fn run<F>(objective: &F, start: &[f64], options: &SimplexOptions<'_>) -> Ended
where
    F: Fn(&[f64]) -> f64,
{
    let n = start.len();
    let eval = |x: &[f64]| finite_or_worst(objective(x));
    if n == 0 {
        let value = eval(start);
        return Ended {
            result: SimplexResult { value, evaluations: 1, iterations: 0 },
            vertices: vec![Vec::new()],
            values: vec![value],
            best: 0,
            shrinks: 0,
        };
    }
    let max_iterations = if options.max_iterations == 0 { DEFAULT_MAX_ITERATIONS } else { options.max_iterations };

    let pn = options.scale * (((n + 1) as f64).sqrt() - 1.0 + n as f64) / (n as f64 * 2.0_f64.sqrt());
    let qn = options.scale * (((n + 1) as f64).sqrt() - 1.0) / (n as f64 * 2.0_f64.sqrt());

    let mut vertices = vec![vec![0.0; n]; n + 1];
    vertices[0].copy_from_slice(start);
    for i in 1..=n {
        for j in 0..n {
            vertices[i][j] = start[j] + if i - 1 == j { pn } else { qn };
        }
    }
    if let Some(c) = options.constrain {
        for v in vertices.iter_mut() {
            c(v);
        }
    }

    let mut values: Vec<f64> = vertices.iter().map(|v| eval(v)).collect();
    let mut evaluations = n + 1;
    let mut iterations = 0usize;
    let mut shrinks = 0usize;

    let mut reflection = vec![0.0; n];
    let mut expansion = vec![0.0; n];
    let mut contraction = vec![0.0; n];
    let mut centroid = vec![0.0; n];

    for iteration in 1..=max_iterations {
        iterations = iteration;
        let mut vg = 0usize;
        for j in 0..=n {
            if values[j] > values[vg] {
                vg = j;
            }
        }
        let mut vs = 0usize;
        for j in 0..=n {
            if values[j] < values[vs] {
                vs = j;
            }
        }
        let mut vh = vs;
        for j in 0..=n {
            if values[j] > values[vh] && values[j] < values[vg] {
                vh = j;
            }
        }

        for j in 0..n {
            let mut cent = 0.0;
            for m in 0..=n {
                if m != vg {
                    cent += vertices[m][j];
                }
            }
            centroid[j] = cent / n as f64;
        }

        for j in 0..n {
            reflection[j] = centroid[j] + ALPHA * (centroid[j] - vertices[vg][j]);
        }
        if let Some(c) = options.constrain {
            c(&mut reflection);
        }
        let fr = eval(&reflection);
        evaluations += 1;

        if fr < values[vh] && fr >= values[vs] {
            vertices[vg].copy_from_slice(&reflection);
            values[vg] = fr;
        }

        if fr < values[vs] {
            for j in 0..n {
                expansion[j] = centroid[j] + GAMMA * (reflection[j] - centroid[j]);
            }
            if let Some(c) = options.constrain {
                c(&mut expansion);
            }
            let fe = eval(&expansion);
            evaluations += 1;
            if fe < fr {
                vertices[vg].copy_from_slice(&expansion);
                values[vg] = fe;
            } else {
                vertices[vg].copy_from_slice(&reflection);
                values[vg] = fr;
            }
        }

        if fr >= values[vh] {
            if fr < values[vg] {
                // Outside contraction.
                for j in 0..n {
                    contraction[j] = centroid[j] + BETA * (reflection[j] - centroid[j]);
                }
            } else {
                // Inside contraction.
                for j in 0..n {
                    contraction[j] = centroid[j] - BETA * (centroid[j] - vertices[vg][j]);
                }
            }
            if let Some(c) = options.constrain {
                c(&mut contraction);
            }
            let fc = eval(&contraction);
            evaluations += 1;
            if fc < values[vg] {
                vertices[vg].copy_from_slice(&contraction);
                values[vg] = fc;
            } else {
                shrinks += 1;
                // Shrink every vertex but the best towards the best, and
                // evaluate each of them: the next iteration's ordering, the
                // centroid and the stop test all read their values.
                for row in 0..=n {
                    if row == vs {
                        continue;
                    }
                    for j in 0..n {
                        vertices[row][j] = vertices[vs][j] + (vertices[row][j] - vertices[vs][j]) / 2.0;
                    }
                    if let Some(c) = options.constrain {
                        c(&mut vertices[row]);
                    }
                    values[row] = eval(&vertices[row]);
                    evaluations += 1;
                }
            }
        }

        // Mean and spread without overflow: a vertex holding the `f64::MAX`
        // sentinel must not push a sum to infinity (inf <= inf would then
        // report convergence while vertices are still infeasible), so work on
        // values divided by their largest magnitude.
        let top = values.iter().fold(1.0_f64, |m, f| m.max(f.abs()));
        let favg_unit: f64 = values.iter().map(|f| f / top / (n + 1) as f64).sum();
        let variance_unit: f64 = values.iter().map(|f| (f / top - favg_unit).powi(2) / n as f64).sum();
        let favg = favg_unit * top;
        let spread = variance_unit.sqrt() * top;
        // The vertex values share the scale of the objective, so a purely
        // absolute threshold either stops far too early on a large objective
        // or never stops on a small one: compare against a threshold relative
        // to the objective with a small absolute floor.
        if spread <= options.epsilon * (1.0 + favg.abs()) {
            break;
        }
    }

    let mut best = 0usize;
    for j in 0..=n {
        if values[j] < values[best] {
            best = j;
        }
    }
    let value = eval(&vertices[best]);
    evaluations += 1;

    Ended { result: SimplexResult { value, evaluations, iterations }, vertices, values, best, shrinks }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_minimum_of_a_quadratic() {
        // Minimum at (3, -2). The default convergence threshold lands the
        // simplex within a few 1e-4 of the vertex.
        let f = |x: &[f64]| (x[0] - 3.0).powi(2) + (x[1] + 2.0).powi(2);
        let mut start = [0.0, 0.0];
        let r = minimize(f, &mut start, &SimplexOptions::default());
        assert!((start[0] - 3.0).abs() < 5.0e-4, "{start:?} ({r:?})");
        assert!((start[1] + 2.0).abs() < 5.0e-4, "{start:?} ({r:?})");
        assert!(r.value < 1.0e-6, "{:?}", r.value);
        // tighter epsilon gives a closer answer
        {
            let f = |x: &[f64]| (x[0] - 3.0).powi(2) + (x[1] + 2.0).powi(2);
            let mut loose = [0.0, 0.0];
            minimize(f, &mut loose, &SimplexOptions::default());
            let mut tight = [0.0, 0.0];
            minimize(f, &mut tight, &SimplexOptions { epsilon: 1.0e-10, ..Default::default() });
            let loose_err = (loose[0] - 3.0).abs() + (loose[1] + 2.0).abs();
            let tight_err = (tight[0] - 3.0).abs() + (tight[1] + 2.0).abs();
            assert!(tight_err <= loose_err + 1.0e-12, "{tight_err} vs {loose_err}");
            assert!(tight_err < 1.0e-3, "{tight:?}");
        }
    }

    #[test]
    fn handles_rosenbrock_valley() {
        let f = |x: &[f64]| (1.0 - x[0]).powi(2) + 100.0 * (x[1] - x[0] * x[0]).powi(2);
        let mut start = [-1.2, 1.0];
        let r = minimize(f, &mut start, &SimplexOptions { scale: 0.5, ..Default::default() });
        assert!((start[0] - 1.0).abs() < 1.0e-3, "{start:?}");
        assert!((start[1] - 1.0).abs() < 1.0e-3, "{start:?}");
        assert!(r.value < 1.0e-6, "{}", r.value);
    }

    #[test]
    fn constraint_is_applied_to_every_candidate() {
        // Unconstrained minimum is at 5, but the constraint caps at 2.
        let cap = |x: &mut [f64]| {
            if x[0] > 2.0 {
                x[0] = 2.0;
            }
        };
        let f = |x: &[f64]| (x[0] - 5.0).powi(2);
        let mut start = [0.0];
        minimize(f, &mut start, &SimplexOptions { constrain: Some(&cap), ..Default::default() });
        assert!(start[0] <= 2.0 + 1.0e-9, "{start:?}");
    }

    #[test]
    fn iteration_cap_is_respected() {
        let f = |x: &[f64]| (x[0] * 1.0e6).powi(2);
        let mut start = [1.0];
        let r = minimize(f, &mut start, &SimplexOptions { max_iterations: 5, ..Default::default() });
        assert_eq!(r.iterations, 5);
        // (n + 1) starting vertices, then at least the reflection per iteration, and one final read
        assert!(r.evaluations > 5 + 2, "{r:?}");
    }

    #[test]
    fn zero_max_iterations_means_the_default_cap() {
        // Zero is "use the default", not "do nothing": the run must search and converge.
        let f = |x: &[f64]| (x[0] - 3.0).powi(2) + (x[1] + 2.0).powi(2);
        let mut start = [0.0, 0.0];
        let r = minimize(f, &mut start, &SimplexOptions { max_iterations: 0, ..Default::default() });
        assert!(r.iterations > 10 && r.iterations < DEFAULT_MAX_ITERATIONS, "{r:?}");
        assert!((start[0] - 3.0).abs() < 5.0e-4, "{start:?}");
    }

    /// Objectives in three to six dimensions on which the contraction fails often enough to force
    /// the shrink step: a stepped bowl (a rounded objective has plateaus; n = 6 is the size of the
    /// forward-matrix fit), and Rosenbrock's valley and a kinked valley in three.
    fn shrinking_problems() -> Vec<(&'static str, usize, Box<dyn Fn(&[f64]) -> f64>)> {
        let kinked = |x: &[f64]| {
            let mut worst: f64 = 0.0;
            let mut sum = 0.0;
            for (i, v) in x.iter().enumerate() {
                let d = (v - 1.0 - i as f64 * 0.5).abs() * (1.0 + i as f64);
                worst = worst.max(d);
                sum += d * d;
            }
            worst + 0.01 * sum
        };
        vec![
            (
                "stepped bowl",
                6,
                Box::new(|x: &[f64]| (x.iter().enumerate().map(|(i, v)| (v - 1.0 - i as f64 * 0.5).powi(2)).sum::<f64>() * 4.0).round()),
            ),
            ("rosenbrock", 3, Box::new(|x: &[f64]| x.windows(2).map(|w| (1.0 - w[0]).powi(2) + 100.0 * (w[1] - w[0] * w[0]).powi(2)).sum())),
            ("kinked valley", 3, Box::new(kinked)),
        ]
    }

    #[test]
    fn shrink_step_leaves_every_vertex_value_matching_its_vertex() {
        // After any number of iterations each vertex's stored value must be the objective at that
        // vertex. The shrink step moves all but the best vertex; re-evaluating only two of them
        // leaves the other n - 2 stale for n >= 3, and ordering, centroid and stop test read them.
        for (name, n, f) in shrinking_problems() {
            let mut shrank = false;
            for cap in 1..=400 {
                let options = SimplexOptions { epsilon: 0.0, max_iterations: cap, ..Default::default() };
                let end = run(&f, &vec![0.0; n], &options);
                shrank |= end.shrinks > 0;
                for (i, (v, val)) in end.vertices.iter().zip(&end.values).enumerate() {
                    assert_eq!(*val, f(v), "{name} cap {cap} vertex {i}");
                }
            }
            assert!(shrank, "{name}: the shrink step never ran, so this checks nothing");
        }
    }

    #[test]
    fn a_plateau_in_six_dimensions_is_searched_to_the_bottom_of_the_bowl() {
        // The stepped bowl's plateaus force shrinks; with every vertex re-evaluated the search must
        // still end on the lowest step (0: the bowl rounded to nothing) and must not burn the cap.
        let f = |x: &[f64]| (x.iter().enumerate().map(|(i, v)| (v - 1.0 - i as f64 * 0.5).powi(2)).sum::<f64>() * 4.0).round();
        let mut start = [0.0; 6];
        let r = minimize(f, &mut start, &SimplexOptions { epsilon: 1.0e-9, ..Default::default() });
        assert_eq!(r.value, f(&start));
        assert!(r.value <= 2.0, "{r:?} {start:?}");
    }

    #[test]
    fn nan_and_infinite_objectives_are_the_worst_value_and_never_win() {
        // NaN away from the minimum: the search must still find the minimum at (2, 2) and stop well
        // before the iteration cap.
        let f = |x: &[f64]| {
            if x[0] > 5.0 {
                f64::NAN
            } else if x[1] < -5.0 {
                f64::INFINITY
            } else {
                (x[0] - 2.0).powi(2) + (x[1] - 2.0).powi(2)
            }
        };
        let mut start = [4.0, 4.0];
        let r = minimize(f, &mut start, &SimplexOptions::default());
        assert!((start[0] - 2.0).abs() < 1.0e-3 && (start[1] - 2.0).abs() < 1.0e-3, "{start:?}");
        assert!(r.value.is_finite() && r.value < 1.0e-5, "{r:?}");
        assert!(r.iterations < 1_000, "{r:?}");
    }

    #[test]
    fn an_objective_that_is_never_finite_stops_and_keeps_the_start() {
        let mut start = [1.5, -2.5];
        let r = minimize(|_| f64::NAN, &mut start, &SimplexOptions::default());
        assert_eq!(r.value, f64::MAX);
        assert_eq!(r.iterations, 1, "a flat worst-value simplex has nothing to improve: {r:?}");
        assert_eq!(start, [1.5, -2.5]);
    }

    #[test]
    fn two_vertices_at_the_sentinel_do_not_report_convergence() {
        // A feasible wedge: everything with x < 0 (two of the three starting vertices) returns the
        // sentinel. The old sum overflowed to infinity and stopped at once, at the start.
        let f = |x: &[f64]| if x[0] < 0.0 || x[1] < 0.0 { f64::MAX } else { (x[0] - 3.0).powi(2) + (x[1] - 1.0).powi(2) };
        let mut start = [0.1, 0.1];
        let r = minimize(f, &mut start, &SimplexOptions { scale: 0.05, ..Default::default() });
        assert!(r.value < 1.0e-4, "{r:?} {start:?}");
    }

    #[test]
    fn convergence_is_relative_to_the_size_of_the_objective() {
        // The same bowl scaled by 1e9 must still be minimised to the same relative accuracy: an
        // absolute threshold would stop it at once.
        let f = |x: &[f64]| 1.0e9 * ((x[0] - 3.0).powi(2) + (x[1] + 2.0).powi(2));
        let mut start = [0.0, 0.0];
        let r = minimize(f, &mut start, &SimplexOptions::default());
        assert!((start[0] - 3.0).abs() < 1.0e-2 && (start[1] + 2.0).abs() < 1.0e-2, "{start:?} {r:?}");
        // and a tiny objective does stop, rather than running to the cap
        let g = |x: &[f64]| 1.0e-12 * ((x[0] - 3.0).powi(2) + (x[1] + 2.0).powi(2));
        let mut start = [0.0, 0.0];
        let r = minimize(g, &mut start, &SimplexOptions::default());
        assert!(r.iterations < 10_000, "{r:?}");
    }

    #[test]
    fn an_empty_start_evaluates_once_and_returns() {
        let mut start: [f64; 0] = [];
        let r = minimize(|_| 4.0, &mut start, &SimplexOptions::default());
        assert_eq!((r.value, r.evaluations, r.iterations), (4.0, 1, 0));
    }

    #[test]
    fn a_non_finite_start_does_not_spin_and_is_returned_unchanged() {
        let mut start = [f64::NAN, 1.0];
        let r = minimize(|x: &[f64]| x[0] * x[0] + x[1] * x[1], &mut start, &SimplexOptions::default());
        assert!(r.iterations < 10, "{r:?}");
        assert!(start[0].is_nan() && start[1] == 1.0);
    }
}
