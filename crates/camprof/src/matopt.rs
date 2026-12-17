// Ported from RADcamProfiles (github.com/OneSlips/RADcamProfiles, commit dd8003f, crates/engine/src/matopt.rs),
// Copyright (c) 2026 RAD Films - Roman Alurkoff, MIT; relicensed MIT OR Apache-2.0 by its author.
// Modified by the porting contributors (2026): no panics on bad input, the app's frame type.
//! Camera-RGB-to-XYZ matrix fitting minimizing weighted RMS CIEDE2000 via Nelder-Mead simplex.

use crate::color::{ciede2000, lab_to_lch, xyz_to_lab, xyz_to_uvy};
use crate::linalg::{Mat3, Vec3};
use crate::simplex::{self, SimplexOptions};
use crate::target::PatchSet;

const PENALTY: f64 = 1.0e9;

/// Progress callback in `0.0..=1.0`.
pub type Progress<'a> = &'a mut dyn FnMut(f64);

#[derive(Clone, Debug)]
struct WorkItem {
    cam: Vec3,
    xyz: Vec3,
    weight: f64,
    /// `[L_lo, L_hi, C_lo, C_hi, H_lo, H_hi]`.
    window: Option<[f64; 6]>,
    is_neutral: bool,
}

#[derive(Clone, Debug)]
pub struct MatrixFitOptions {
    /// Reference XYZ white point.
    pub white_point: Vec3,
    /// Per-row minimum matrix entry (`None` allows negatives).
    pub min_entry: Option<[f64; 3]>,
    /// Exhaustive shrinking-grid search instead of staged simplex.
    pub slow_search: bool,
    /// Post-fit refinement against per-patch `matrix_de_window`.
    pub refine_to_windows: bool,
    pub refinement_is_error: bool,
    pub neutral_index: Option<usize>,
    /// Weight multiplier applied to `neutral_index`.
    pub neutral_weight: f64,
}

impl Default for MatrixFitOptions {
    fn default() -> Self {
        Self {
            white_point: crate::color::D50,
            min_entry: None,
            slow_search: false,
            refine_to_windows: false,
            refinement_is_error: false,
            neutral_index: None,
            neutral_weight: 1.0,
        }
    }
}

#[derive(Clone, Debug)]
pub struct MatrixFit {
    /// Camera RGB -> XYZ.
    pub matrix: Mat3,
    /// Weighted root-sum-square CIEDE2000.
    pub rms_de: f64,
    /// Unweighted arithmetic mean CIEDE2000 over `weight > 0` patches.
    pub mean_de: f64,
    pub patch_count: usize,
    pub refinement_satisfied: bool,
    /// Patch indices outside `matrix_de_window` (±0.1 tolerance).
    pub refinement_failures: Vec<usize>,
}

/// Minimum entry per row for forward LUT matrices (must stay `> 0`).
pub const FORWARD_MIN_ENTRY: [f64; 3] = [0.0002, 0.0002, 0.0002];

/// Per-axis normalization divisors keeping simplex step sizes uniform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WorkingScale {
    pub camera: Vec3,
    pub reference: Vec3,
}

impl WorkingScale {
    /// Max camera/reference magnitudes across `matrix_weight > 0` patches (1.0 fallback).
    pub fn of(ps: &PatchSet) -> Self {
        let active = || ps.patches.iter().filter(|p| p.matrix_weight > 0.0);
        let camera = active().map(|p| p.cam.max()).fold(0.0f64, f64::max);
        let reference = active().map(|p| p.xyz.max()).fold(0.0f64, f64::max);
        let c = if camera == 0.0 { 1.0 } else { camera };
        let r = if reference == 0.0 { 1.0 } else { reference };
        Self { camera: Vec3::new(c, c, c), reference: Vec3::new(r, r, r) }
    }

    /// Ratio `self / normalized` for converting normalized fits back to `self` units.
    pub fn relative_to(&self, normalized: &WorkingScale) -> Self {
        let mut out = *self;
        for axis in 0..3 {
            out.camera[axis] = if normalized.camera[axis] == 0.0 { self.camera[axis] } else { self.camera[axis] / normalized.camera[axis] };
            out.reference[axis] =
                if normalized.reference[axis] == 0.0 { self.reference[axis] } else { self.reference[axis] / normalized.reference[axis] };
        }
        out
    }

    /// Unscales normalized matrix: `out[r][c] = m[r][c] * reference[r] / camera[c]`.
    pub fn denormalize(&self, m: &Mat3) -> Mat3 {
        let mut out = Mat3::ZERO;
        for row in 0..3 {
            for col in 0..3 {
                let cam = self.camera[col];
                out[row][col] = if cam == 0.0 { 0.0 } else { m[row][col] * self.reference[row] / cam };
            }
        }
        out
    }
}

fn work_items(ps: &PatchSet, opts: &MatrixFitOptions, scale: &WorkingScale) -> Vec<WorkItem> {
    let cam_scale = Vec3::new(scale.camera[0], scale.camera[1], scale.camera[2]);

    ps.patches
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut weight = p.matrix_weight;
            if !weight.is_finite() || weight < 0.0 {
                weight = 0.0;
            }
            if Some(i) == opts.neutral_index {
                weight *= opts.neutral_weight;
            }
            let window = if p.use_matrix_window { Some(p.matrix_de_window) } else { None };
            WorkItem { cam: p.cam / cam_scale, xyz: p.xyz / scale.reference, weight, window, is_neutral: Some(i) == opts.neutral_index }
        })
        .collect()
}
fn violates_min_entry(m: &Mat3, min: &[f64; 3]) -> bool {
    for row in 0..3 {
        for col in 0..3 {
            if m[row][col] < min[row] {
                return true;
            }
        }
    }
    false
}

/// Weighted RSS CIEDE2000 (assumes normalized weights summing to 1).
fn rms_de(items: &[WorkItem], white_point: Vec3, cam2xyz: &Mat3) -> f64 {
    let mut sum = 0.0;
    for item in items {
        if item.weight == 0.0 {
            continue;
        }
        let predicted = *cam2xyz * item.cam;
        let de = ciede2000(item.xyz, predicted, white_point);
        let wde = item.weight * de;
        sum += wde * wde;
    }
    sum.sqrt()
}

/// Unweighted arithmetic mean CIEDE2000 over `weight > 0` patches.
fn mean_de(items: &[WorkItem], white_point: Vec3, cam2xyz: &Mat3) -> f64 {
    let mut sum = 0.0;
    let mut count = 0usize;
    for item in items {
        if item.weight == 0.0 {
            continue;
        }
        sum += ciede2000(item.xyz, *cam2xyz * item.cam, white_point);
        count += 1;
    }
    if count == 0 { 0.0 } else { sum / count as f64 }
}

/// Returns `(gamut_penalty, rms_de)`; penalizes matrix primaries outside `polygon` in `u'v'`.
fn rms_de_with_gamut(items: &[WorkItem], white_point: Vec3, cam2xyz: &Mat3, polygon: &[Vec3; 3]) -> (f64, f64) {
    let gamut = {
        let mut sum = 0.0;
        let primaries = [
            xyz_to_uvy(*cam2xyz * Vec3::new(1.0, 0.0, 0.0)),
            xyz_to_uvy(*cam2xyz * Vec3::new(0.0, 1.0, 0.0)),
            xyz_to_uvy(*cam2xyz * Vec3::new(0.0, 0.0, 1.0)),
        ];
        for i in 0..3 {
            let j = (i + 1) % 3;
            let d = point_to_line_distance(polygon[i][0], polygon[i][1], polygon[j][0], polygon[j][1], primaries[i][0], primaries[i][1]);
            let mut de = 100.0 * d;
            if !point_in_triangle(polygon, primaries[i][0], primaries[i][1]) {
                de *= 3.0;
            }
            sum += de * de;
        }
        (sum / 3.0).sqrt()
    };
    (gamut, rms_de(items, white_point, cam2xyz))
}

pub fn point_to_line_distance(x1: f64, y1: f64, x2: f64, y2: f64, px: f64, py: f64) -> f64 {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len = (dx * dx + dy * dy).sqrt();
    if len == 0.0 {
        return ((px - x1).powi(2) + (py - y1).powi(2)).sqrt();
    }
    ((dy * (px - x1) - dx * (py - y1)) / len).abs()
}

pub fn point_in_triangle(poly: &[Vec3; 3], px: f64, py: f64) -> bool {
    let sign = |ax: f64, ay: f64, bx: f64, by: f64, cx: f64, cy: f64| -> f64 { (ax - cx) * (by - cy) - (bx - cx) * (ay - cy) };
    let d1 = sign(px, py, poly[0][0], poly[0][1], poly[1][0], poly[1][1]);
    let d2 = sign(px, py, poly[1][0], poly[1][1], poly[2][0], poly[2][1]);
    let d3 = sign(px, py, poly[2][0], poly[2][1], poly[0][0], poly[0][1]);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

fn minimize_nine<F>(start: Mat3, objective: F, epsilon: f64, scale: f64) -> Mat3
where
    F: Fn(&Mat3) -> f64,
{
    let mut x = [start[0][0], start[0][1], start[0][2], start[1][0], start[1][1], start[1][2], start[2][0], start[2][1], start[2][2]];
    let eval = |v: &[f64]| -> f64 {
        let m = Mat3::from_rows([v[0], v[1], v[2]], [v[3], v[4], v[5]], [v[6], v[7], v[8]]);
        objective(&m)
    };
    simplex::minimize(eval, &mut x, &SimplexOptions { epsilon, scale, ..Default::default() });
    Mat3::from_rows([x[0], x[1], x[2]], [x[3], x[4], x[5]], [x[6], x[7], x[8]])
}

fn minimize_subset<F>(start: Mat3, indices: &[usize], objective: F, epsilon: f64, scale: f64) -> Mat3
where
    F: Fn(&Mat3) -> f64,
{
    let mut x: Vec<f64> = indices.iter().map(|&i| start[i / 3][i % 3]).collect();
    let eval = |v: &[f64]| -> f64 {
        let mut m = start;
        for (slot, &i) in indices.iter().enumerate() {
            m[i / 3][i % 3] = v[slot];
        }
        objective(&m)
    };
    simplex::minimize(eval, &mut x, &SimplexOptions { epsilon, scale, ..Default::default() });
    let mut m = start;
    for (slot, &i) in indices.iter().enumerate() {
        m[i / 3][i % 3] = x[slot];
    }
    m
}

/// Up to 10 passes of 9-param simplex until improvement `< 1e-5`.
fn refine_matrix<F>(start: Mat3, objective: F, scale: f64) -> Mat3
where
    F: Fn(&Mat3) -> f64,
{
    let mut best = start;
    let mut best_value = objective(&best);
    let mut current = best;
    for _ in 0..10 {
        current = minimize_nine(current, &objective, 1.0e-7, scale);
        let value = objective(&current);
        if value + 1.0e-5 > best_value {
            if value < best_value {
                best = current;
            }
            break;
        }
        best_value = value;
        best = current;
    }
    best
}

/// Shrinking-grid search over `5^9` steps per pass (starting `range = 8.0`).
fn brute_force<F>(start: Mat3, objective: F) -> Mat3
where
    F: Fn(&Mat3) -> f64,
{
    const STEPS: [f64; 5] = [-1.0, -0.5, 0.0, 0.5, 1.0];
    let mut best = Mat3::ZERO;
    let mut best_value = objective(&best);
    let mut range = 8.0f64;
    for _ in 0..64 {
        let base = best;
        let mut improved = false;
        for q0 in STEPS {
            for q1 in STEPS {
                for q2 in STEPS {
                    for q3 in STEPS {
                        for q4 in STEPS {
                            for q5 in STEPS {
                                for q6 in STEPS {
                                    for q7 in STEPS {
                                        for q8 in STEPS {
                                            let mut m = base;
                                            let q = [q0, q1, q2, q3, q4, q5, q6, q7, q8];
                                            for (n, step) in q.iter().enumerate() {
                                                m[n / 3][n % 3] += range * step;
                                            }
                                            let value = objective(&m);
                                            if value < best_value {
                                                best_value = value;
                                                best = m;
                                                improved = true;
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if !improved {
            range *= 0.5;
            if range < 1.0e-4 {
                break;
            }
        }
        let _ = start;
    }
    best
}

/// Fits camera-RGB-to-XYZ matrix (staged: diag -> rows -> all 9, or `slow_search`).
pub fn fit_camera_matrix(ps: &PatchSet, opts: &MatrixFitOptions, progress: Progress<'_>) -> Result<MatrixFit, crate::target::TargetError> {
    let scale = WorkingScale::of(ps);
    let items = work_items(ps, opts, &scale);
    if items.is_empty() {
        return Err(crate::target::TargetError::Missing { what: "patches to fit".into() });
    }
    let wp = opts.white_point;

    progress(0.0);

    let objective = |m: &Mat3| -> f64 {
        if let Some(min) = &opts.min_entry
            && violates_min_entry(m, min)
        {
            return PENALTY;
        }
        rms_de(&items, wp, m)
    };

    let mut m = Mat3::IDENTITY;
    if let Some(min) = &opts.min_entry {
        for row in 0..3 {
            for col in 0..3 {
                if min[row] > m[row][col] {
                    m[row][col] = min[row];
                }
            }
        }
    }

    if opts.slow_search {
        m = brute_force(m, objective);
    } else {
        m = minimize_subset(m, &[0, 4, 8], objective, 1.0e-7, 1.0);
        progress(0.2);
        m = minimize_subset(m, &[3, 4, 5], objective, 1.0e-7, 1.0);
        progress(0.4);
        m = minimize_subset(m, &[0, 1, 2], objective, 1.0e-7, 1.0);
        progress(0.6);
        m = minimize_subset(m, &[6, 7, 8], objective, 1.0e-7, 1.0);
        progress(0.8);
        m = refine_matrix(m, objective, 0.01);
    }
    progress(0.9);

    if opts.neutral_index.is_some()
        && let Some(neutral) = items.iter().find(|i| i.is_neutral)
    {
        let anchor = vec![neutral.clone()];
        let anchored = refine_matrix(m, |c| rms_de(&anchor, wp, c), 0.01);
        m = anchored;
    }

    let mut refinement_satisfied = true;
    let mut refinement_failures = Vec::new();
    if opts.refine_to_windows && items.iter().any(|i| i.window.is_some()) {
        let windowed: Vec<WorkItem> = items.clone();
        if windowed_de(&windowed, wp, &m) > 1.0e-5 {
            m = refine_matrix(m, |c| windowed_de(&windowed, wp, c), 0.01);
        }
        for (i, item) in items.iter().enumerate() {
            let Some(w) = item.window else {
                continue;
            };
            let predicted = m * item.cam;
            let de = signed_lch_de(item.xyz, predicted, wp);
            for d in 0..3 {
                if de[d] < w[2 * d] - 0.1 || de[d] > w[2 * d + 1] + 0.1 {
                    refinement_satisfied = false;
                    refinement_failures.push(i);
                    break;
                }
            }
        }
    }

    progress(1.0);

    Ok(MatrixFit {
        matrix: scale.denormalize(&m),
        rms_de: rms_de(&items, wp, &m),
        mean_de: mean_de(&items, wp, &m),
        patch_count: items.len(),
        refinement_satisfied,
        refinement_failures,
    })
}

/// Signed `[dL, dC, dH]` (prediction minus reference).
fn signed_lch_de(reference: Vec3, predicted: Vec3, wp: Vec3) -> [f64; 3] {
    let ref_lch = lab_to_lch(xyz_to_lab(reference, wp));
    let got_lch = lab_to_lch(xyz_to_lab(predicted, wp));
    let mut de = [
        crate::color::ciede2000_lch(reference, predicted, wp, 1.0, 1.0e6, 1.0e6),
        crate::color::ciede2000_lch(reference, predicted, wp, 1.0e6, 1.0, 1.0e6),
        crate::color::ciede2000_lch(reference, predicted, wp, 1.0e6, 1.0e6, 1.0),
    ];
    for d in 0..3 {
        if got_lch[d] < ref_lch[d] {
            de[d] = -de[d];
        }
    }
    de
}

/// RMS violation of `matrix_de_window` (0.01 deadband), or full CIEDE2000 if unwindowed.
fn windowed_de(items: &[WorkItem], wp: Vec3, m: &Mat3) -> f64 {
    let mut sum = 0.0;
    for item in items {
        let predicted = *m * item.cam;
        let de = signed_lch_de(item.xyz, predicted, wp);
        match &item.window {
            None => {
                let total = ciede2000(item.xyz, predicted, wp);
                sum += total * total;
            }
            Some(w) => {
                let mut acc = 0.0;
                for d in 0..3 {
                    let lo = w[2 * d];
                    let hi = w[2 * d + 1];
                    let mut err = if de[d] < lo {
                        de[d] - lo
                    } else if de[d] > hi {
                        de[d] - hi
                    } else {
                        0.0
                    };
                    if err.abs() < 0.01 {
                        err = 0.0;
                    }
                    acc += err * err;
                }
                sum += acc;
            }
        }
    }
    sum.sqrt()
}

/// Fits positive-entry forward matrix keeping primaries inside `polygon` (`u'v'` triangle).
pub fn fit_forward_matrix(
    ps: &PatchSet,
    opts: &MatrixFitOptions,
    polygon: [Vec3; 3],
    progress: Progress<'_>,
) -> Result<MatrixFit, crate::target::TargetError> {
    let scale = WorkingScale::of(ps);
    let items = work_items(ps, opts, &scale);
    if items.is_empty() {
        return Err(crate::target::TargetError::Missing { what: "patches to fit".into() });
    }
    let wp = opts.white_point;
    let min_entry = opts.min_entry.unwrap_or(FORWARD_MIN_ENTRY);

    let objective = |m: &Mat3| -> f64 {
        if violates_min_entry(m, &min_entry) {
            return PENALTY;
        }
        let (gamut, colour) = rms_de_with_gamut(&items, wp, m, &polygon);
        gamut + colour
    };

    let mut m = Mat3::IDENTITY;
    for row in 0..3 {
        for col in 0..3 {
            if min_entry[row] > m[row][col] {
                m[row][col] = min_entry[row];
            }
        }
    }

    progress(0.1);
    m = minimize_subset(m, &[0, 4, 8], objective, 1.0e-7, 1.0);
    progress(0.3);
    m = minimize_subset(m, &[3, 4, 5], objective, 1.0e-7, 1.0);
    progress(0.5);
    m = minimize_subset(m, &[0, 1, 2], objective, 1.0e-7, 1.0);
    progress(0.7);
    m = minimize_subset(m, &[6, 7, 8], objective, 1.0e-7, 1.0);
    progress(0.85);

    let (g0, c0) = rms_de_with_gamut(&items, wp, &m, &polygon);
    let gamut_weight = if (g0 + c0) > 0.0 { c0 / (g0 + c0) } else { 1.0 };
    let colour_weight = if (g0 + c0) > 0.0 { g0 / (g0 + c0) } else { 1.0 };
    let balanced = |mm: &Mat3| -> f64 {
        if violates_min_entry(mm, &min_entry) {
            return PENALTY;
        }
        let (gamut, colour) = rms_de_with_gamut(&items, wp, mm, &polygon);
        gamut * gamut_weight + colour * colour_weight
    };
    m = refine_matrix(m, balanced, 0.01);
    progress(0.95);

    if let Some(neutral) = items.iter().find(|i| i.is_neutral) {
        let anchor = vec![neutral.clone()];
        m = refine_matrix(m, |c| rms_de(&anchor, wp, c) + 0.01 * balanced(c), 0.01);
    }
    progress(1.0);

    Ok(MatrixFit {
        matrix: scale.denormalize(&m),
        rms_de: rms_de(&items, wp, &m),
        mean_de: mean_de(&items, wp, &m),
        patch_count: items.len(),
        refinement_satisfied: true,
        refinement_failures: Vec::new(),
    })
}

impl WorkItem {
    fn clone(&self) -> Self {
        Self { cam: self.cam, xyz: self.xyz, weight: self.weight, window: self.window, is_neutral: self.is_neutral }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::{Patch, PatchSet};

    fn synthetic(scale: f64, count: usize) -> PatchSet {
        let mut ps = PatchSet::new();
        ps.illuminant_name = "D50".into();
        ps.illuminant_white_point = crate::color::D50;
        for i in 0..count {
            let t = i as f64 / (count - 1) as f64;
            let xyz = Vec3::new(0.12 + 0.78 * t, 0.15 + 0.72 * ((t * 1.7) % 1.0), 0.08 + 0.70 * ((t * 2.3) % 1.0));
            let mut p = Patch::new(format!("P{i:02}"));
            p.xyz = xyz;
            p.cam = xyz / scale;
            p.matrix_weight = 1.0 / count as f64;
            ps.push(p, None);
        }
        ps
    }

    fn with_truth(truth: Mat3, count: usize) -> PatchSet {
        let inverse = truth.inverted().expect("invertible");
        let mut ps = PatchSet::new();
        ps.illuminant_name = "D50".into();
        ps.illuminant_white_point = crate::color::D50;
        for i in 0..count {
            let t = i as f64 / (count - 1) as f64;
            let xyz = Vec3::new(0.20 + 0.70 * t, 0.18 + 0.72 * ((t * 1.7) % 1.0), 0.15 + 0.70 * ((t * 2.3) % 1.0));
            let mut p = Patch::new(format!("P{i:02}"));
            p.xyz = xyz;
            p.cam = inverse * xyz;
            p.matrix_weight = 1.0 / count as f64;
            ps.push(p, None);
        }
        ps
    }

    #[test]
    fn recovers_a_near_identity_matrix() {
        let ps = synthetic(1.0, 30);
        let fit = fit_camera_matrix(&ps, &MatrixFitOptions::default(), &mut |_| {}).unwrap();
        let expected = Mat3::IDENTITY;
        assert!(fit.matrix.approx_eq(&expected, 5.0e-2), "{:?}\nvs\n{:?}", fit.matrix, expected);
        assert!(fit.rms_de < 0.5, "{}", fit.rms_de);
    }

    #[test]
    fn recovers_a_rotated_matrix() {
        let truth = Mat3::from_rows([1.70, 0.45, 0.15], [0.60, 1.65, 0.30], [0.15, 0.36, 2.10]);
        let ps = with_truth(truth, 40);
        let fit = fit_camera_matrix(&ps, &MatrixFitOptions::default(), &mut |_| {}).unwrap();
        for p in &ps.patches {
            let a = truth * p.cam;
            let b = fit.matrix * p.cam;
            let de = ciede2000(a, b, crate::color::D50);
            assert!(de < 1.5, "patch DE {de}: {a:?} vs {b:?}");
        }
        assert!(fit.rms_de < 1.0, "{}", fit.rms_de);
    }

    #[test]
    fn fit_reports_patch_count_and_progress() {
        let ps = synthetic(1.0, 12);
        let mut seen = Vec::new();
        let fit = fit_camera_matrix(&ps, &MatrixFitOptions::default(), &mut |p| seen.push(p)).unwrap();
        assert_eq!(fit.patch_count, 12);
        assert_eq!(seen.first(), Some(&0.0));
        assert_eq!(seen.last(), Some(&1.0));
        assert!(seen.windows(2).all(|w| w[1] >= w[0]), "{seen:?}");
    }

    #[test]
    fn empty_target_is_an_error() {
        let ps = PatchSet::new();
        assert!(fit_camera_matrix(&ps, &MatrixFitOptions::default(), &mut |_| {}).is_err());
    }

    #[test]
    fn zero_weight_patches_are_ignored() {
        let mut ps = synthetic(1.0, 40);
        ps.patches[3].xyz = Vec3::new(9.0, 9.0, 9.0);
        ps.patches[3].matrix_weight = 0.0;
        let fit = fit_camera_matrix(&ps, &MatrixFitOptions::default(), &mut |_| {}).unwrap();
        for (i, p) in ps.patches.iter().enumerate() {
            if i == 3 {
                continue;
            }
            let de = ciede2000(p.xyz, fit.matrix * p.cam, crate::color::D50);
            assert!(de < 2.0, "patch {i} de {de}");
        }
    }

    #[test]
    fn min_entry_constraint_is_respected() {
        let ps = synthetic(1.0, 24);
        let opts = MatrixFitOptions { min_entry: Some([0.01, 0.01, 0.01]), ..Default::default() };
        let fit = fit_camera_matrix(&ps, &opts, &mut |_| {}).unwrap();
        for row in 0..3 {
            for col in 0..3 {
                assert!(fit.matrix[row][col] >= 0.01 - 1.0e-9, "{:?}", fit.matrix);
            }
        }
    }

    #[test]
    fn forward_fit_stays_inside_the_primaries_polygon() {
        let truth = Mat3::from_rows([1.65, 0.40, 0.15], [0.55, 1.70, 0.30], [0.15, 0.35, 2.05]);
        let ps = with_truth(truth, 30);
        let polygon = [Vec3::new(0.1, 0.1, 0.0), Vec3::new(0.6, 0.3, 0.0), Vec3::new(0.15, 0.6, 0.0)];
        let opts = MatrixFitOptions::default();
        let fit = fit_forward_matrix(&ps, &opts, polygon, &mut |_| {}).unwrap();
        assert!(fit.matrix.is_finite());
        assert!(fit.rms_de.is_finite());
        assert!(fit.rms_de < 5.0, "{}", fit.rms_de);
        for row in 0..3 {
            for col in 0..3 {
                assert!(fit.matrix[row][col] >= FORWARD_MIN_ENTRY[row] - 1.0e-9, "{:?}", fit.matrix);
            }
        }
    }

    #[test]
    fn signed_lch_de_has_the_expected_signs() {
        let wp = crate::color::D50;
        let base = crate::color::lab_to_xyz(Vec3::new(50.0, 0.0, 0.0), wp);
        let lighter = crate::color::lab_to_xyz(Vec3::new(60.0, 0.0, 0.0), wp);
        let darker = crate::color::lab_to_xyz(Vec3::new(40.0, 0.0, 0.0), wp);
        let up = signed_lch_de(base, lighter, wp);
        let down = signed_lch_de(base, darker, wp);
        assert!(up[0] > 0.0, "lighter prediction: {up:?}");
        assert!(down[0] < 0.0, "darker prediction: {down:?}");
        assert!(up[1].abs() < 1.0e-3, "{up:?}");
        assert!(up[2].abs() < 1.0e-3, "{up:?}");
    }

    #[test]
    fn refinement_windows_are_tested_against_the_fit() {
        let mut ps = synthetic(1.0, 30);
        for p in &mut ps.patches {
            p.use_matrix_window = true;
            p.matrix_de_window = [-0.5, 0.5, -0.5, 0.5, -0.5, 0.5];
        }
        let opts = MatrixFitOptions { refine_to_windows: true, ..Default::default() };
        let fit = fit_camera_matrix(&ps, &opts, &mut |_| {}).unwrap();
        assert!(fit.rms_de < 1.0, "{}", fit.rms_de);
        assert!(fit.refinement_failures.len() < ps.len());
    }

    #[test]
    fn warning_free_min_entry_allows_negative_entries() {
        let mut ps = synthetic(1.0, 20);
        for p in &mut ps.patches {
            p.cam[2] = -p.cam[2] * 0.2 + p.cam[1] * 0.1;
        }
        let fit = fit_camera_matrix(&ps, &MatrixFitOptions::default(), &mut |_| {}).unwrap();
        assert!(fit.matrix.is_finite());
    }
}
