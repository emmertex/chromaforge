// Ported from RADcamProfiles (github.com/OneSlips/RADcamProfiles, commit dd8003f, crates/engine/src/target.rs),
// Copyright (c) 2026 RAD Films - Roman Alurkoff, MIT; relicensed MIT OR Apache-2.0 by its author.
// Modified by the porting contributors (2026): no panics on bad input, the app's frame type.
//! Measurement targets (`PatchSet`), neutral selection, white-point adaptation, and patch weighting.

use crate::color::{Cat, ColorError, chromatic_adaptation, ciede2000, describe_color, lab_to_lch, xyz_to_lab};
use crate::linalg::Vec3;
use crate::spectrum::Spectrum;
use core::fmt;

pub const MAX_CLASS_COUNT: usize = 128;
pub const CLASS_NAME_SIZE: usize = 24;
pub const PATCH_ID_SIZE: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub enum TargetError {
    Io(String),
    Syntax {
        /// 1-based.
        line: usize,
        message: String,
    },
    Missing {
        what: String,
    },
    Color(ColorError),
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(p) => write!(f, "cannot read {p}"),
            Self::Syntax { line, message } => write!(f, "line {line}: {message}"),
            Self::Missing { what } => write!(f, "target is missing {what}"),
            Self::Color(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for TargetError {}

impl From<ColorError> for TargetError {
    fn from(e: ColorError) -> Self {
        Self::Color(e)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Patch {
    pub spectrum: Option<Spectrum>,
    pub id: String,
    pub emissive: bool,
    pub force_keep: bool,
    /// Index into `PatchSet::class_names`, or `usize::MAX` if unclassified.
    pub class: usize,
    /// `[L_lo, L_hi, C_lo, C_hi, H_lo, H_hi]` acceptance window for LUT fit.
    pub lut_de_window: [f64; 6],
    pub use_matrix_window: bool,
    /// `[L_lo, L_hi, C_lo, C_hi, H_lo, H_hi]` refinement window for matrix fit.
    pub matrix_de_window: [f64; 6],
    pub matrix_weight: f64,
    pub cam: Vec3,
    pub xyz: Vec3,
    /// Too bright for the sensor as read, before any light correction. Counts only with [`PatchSet::white_level_fractions`].
    pub clipped: bool,
    /// Scratch space for LUT build.
    pub tmp: Vec3,
}

impl Patch {
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into(), class: usize::MAX, lut_de_window: [0.0; 6], matrix_de_window: [0.0; 6], matrix_weight: 1.0, ..Default::default() }
    }

    pub fn class_index(&self) -> Option<usize> {
        if self.class == usize::MAX { None } else { Some(self.class) }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TargetLayout {
    pub row_count: usize,
    pub patch_aspect_ratio: f64,
    pub patch_inner_ratio: f64,
}

#[derive(Clone, Debug, Default)]
pub struct PatchSet {
    pub layout: TargetLayout,
    pub illuminant_name: String,
    pub illuminant_white_point: Vec3,
    pub class_names: Vec<String>,
    pub patches: Vec<Patch>,
    /// `cam` holds fractions of the camera's white level read from a photo, whose reader set [`Patch::clipped`]. A blown
    /// patch can read above 1 (the raw maximum can be above the stated white level). False: unscaled values, such as a `.ti3`'s.
    pub white_level_fractions: bool,
}

impl PatchSet {
    pub fn new() -> Self {
        Self { illuminant_white_point: Vec3::ONE, ..Default::default() }
    }

    pub fn len(&self) -> usize {
        self.patches.len()
    }

    pub fn is_empty(&self) -> bool {
        self.patches.is_empty()
    }

    pub fn push(&mut self, mut patch: Patch, class_name: Option<&str>) {
        if let Some(name) = class_name {
            patch.class = self.class_index_or_insert(name);
        }
        self.patches.push(patch);
    }

    pub fn class_index_or_insert(&mut self, name: &str) -> usize {
        if let Some(i) = self.class_names.iter().position(|c| c.eq_ignore_ascii_case(name)) {
            return i;
        }
        let truncated = name.chars().take(CLASS_NAME_SIZE - 1).collect::<String>();
        self.class_names.push(truncated);
        self.class_names.len() - 1
    }

    /// Patch ID, or 1-based index string if empty.
    pub fn patch_name(&self, idx: usize) -> String {
        match self.patches.get(idx) {
            Some(p) if !p.id.is_empty() => p.id.clone(),
            _ => format!("{}", idx + 1),
        }
    }

    pub fn patches_in_class(&self, class: usize) -> Vec<usize> {
        (0..self.patches.len()).filter(|&i| self.patches[i].class == class).collect()
    }

    pub fn has_named_classes(&self) -> bool {
        self.class_names.iter().any(|c| !c.is_empty())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct NeutralSelection {
    pub index: usize,
    /// False if a brighter near-neutral (`C* < 6`) patch exists.
    pub is_lightest: bool,
    /// CIEDE2000 from reference white point.
    pub white_point_de: f64,
}

/// Picks neutral patch: `white`/`illuminant` class first, else brightest `Y >= 0.1` near-neutral (`C* <= 2`), else min chroma.
pub fn find_neutral_patch(ps: &PatchSet, wp: Vec3) -> NeutralSelection {
    if ps.is_empty() {
        return NeutralSelection { index: 0, is_lightest: true, white_point_de: 0.0 };
    }
    let named = ps
        .class_names
        .iter()
        .position(|c| c.eq_ignore_ascii_case("white"))
        .or_else(|| ps.class_names.iter().position(|c| c.eq_ignore_ascii_case("illuminant")));

    if let Some(class) = named
        && let Some(idx) = ps.patches.iter().position(|p| p.class == class)
    {
        return NeutralSelection { index: idx, is_lightest: true, white_point_de: ciede2000(ps.patches[idx].xyz.normalized(), wp, wp) };
    }

    let mut candidate = vec![false; ps.len()];
    let mut has_candidate = false;
    for (i, p) in ps.patches.iter().enumerate() {
        if p.xyz[1] < 0.1 {
            continue;
        }
        let lab = xyz_to_lab(p.xyz.normalized(), wp);
        if (lab[1] * lab[1] + lab[2] * lab[2]).sqrt() <= 2.0 {
            has_candidate = true;
            candidate[i] = true;
        }
    }

    let mut best = usize::MAX;
    let mut best_all = usize::MAX;
    let mut min_ab = f64::INFINITY;
    let mut min_ab_all = f64::INFINITY;
    let mut max_y = 0.0f64;
    for (i, p) in ps.patches.iter().enumerate() {
        if has_candidate {
            if !candidate[i] {
                continue;
            }
            if p.xyz[1] > max_y {
                max_y = p.xyz[1];
                best = i;
            }
        } else {
            let lab = xyz_to_lab(p.xyz.normalized(), wp);
            let ab = (lab[1] * lab[1] + lab[2] * lab[2]).sqrt();
            if p.xyz[1] >= 0.1 && ab < min_ab {
                min_ab = ab;
                best = i;
            }
            if ab < min_ab_all {
                min_ab_all = ab;
                best_all = i;
            }
        }
    }
    if best == usize::MAX {
        best = best_all;
    }
    if best == usize::MAX {
        best = 0;
    }

    let mut is_lightest = true;
    for p in ps.patches.iter() {
        if p.xyz[1] <= ps.patches[best].xyz[1] {
            continue;
        }
        let lab = xyz_to_lab(p.xyz.normalized(), wp);
        if (lab[1] * lab[1] + lab[2] * lab[2]).sqrt() < 6.0 {
            is_lightest = false;
            break;
        }
    }

    NeutralSelection { index: best, is_lightest, white_point_de: ciede2000(ps.patches[best].xyz.normalized(), wp, wp) }
}

/// Adapts XYZ via CAT02 so `neutral` matches `ref_wp` exactly; returns `neutral`.
pub fn rebalance_to_white_point(ps: &mut PatchSet, ref_wp: Vec3, neutral: usize) -> usize {
    if neutral >= ps.len() {
        return neutral;
    }
    let old_wp = ps.patches[neutral].xyz.normalized();
    for p in &mut ps.patches {
        p.xyz = chromatic_adaptation(Cat::Cat02, p.xyz, old_wp, ref_wp);
    }
    let sum: f64 = ps.patches[neutral].xyz.sum();
    let ref_sum: f64 = ref_wp.sum();
    if ref_sum != 0.0 {
        ps.patches[neutral].xyz = ref_wp * (sum / ref_sum);
    }
    neutral
}

/// Divides both `cam` and `xyz` by `max_xyz` (preserving chromaticity), then scales `cam` so `neutral` matches `xyz.max()`.
pub fn normalized(ps: &PatchSet, neutral: Option<usize>) -> PatchSet {
    let mut out = ps.clone();
    if out.is_empty() {
        return out;
    }
    let mut max_xyz = 0.0f64;
    for p in &out.patches {
        max_xyz = max_xyz.max(p.xyz.max());
    }
    if max_xyz == 0.0 {
        return out;
    }
    for p in &mut out.patches {
        p.cam = p.cam / max_xyz;
        p.xyz = p.xyz / max_xyz;
    }
    // neutral patch defines capture white: scale camera side to reference level (= raw WB; chromaticity unchanged)
    if let Some(w) = neutral
        && w < out.len()
    {
        let cmax = out.patches[w].cam.max();
        let rmax = out.patches[w].xyz.max();
        if cmax > 0.0 {
            let k = rmax / cmax;
            for p in &mut out.patches {
                p.cam = p.cam * k;
            }
        }
    }
    out
}

/// Drops darker patches within `uv_de_limit` in `(Y/sum, Z/sum)` chromaticity (unless `force_keep`); returns drop count.
pub fn exclude_darker_patches(ps: &mut PatchSet, uv_de_limit: f64) -> usize {
    let before = ps.len();
    if before == 0 {
        return 0;
    }
    let max_y = ps.patches.iter().map(|p| p.xyz[1]).fold(0.0f64, f64::max);
    if max_y == 0.0 {
        return 0;
    }
    let mut drop = vec![false; before];
    let chroma = |v: Vec3| -> (f64, f64) {
        let s = v.sum();
        if s == 0.0 { (0.0, 0.0) } else { (v[1] / s, v[2] / s) }
    };
    for i in 0..before {
        for j in 0..before {
            if i == j {
                continue;
            }
            let (ay, az) = chroma(ps.patches[i].xyz);
            let (by, bz) = chroma(ps.patches[j].xyz);
            let distance = ((ay - by).powi(2) + (az - bz).powi(2)).sqrt();
            if distance < uv_de_limit {
                if ps.patches[i].xyz.sum() < ps.patches[j].xyz.sum() {
                    drop[i] = true;
                } else {
                    drop[j] = true;
                }
            }
        }
    }
    let mut kept = Vec::with_capacity(before);
    for (i, p) in ps.patches.drain(..).enumerate() {
        if !drop[i] || p.force_keep {
            kept.push(p);
        }
    }
    ps.patches = kept;
    before - ps.patches.len()
}

/// Drops patches with all `cam` channels `< 1e-4 * max_cam` (unless `force_keep`); returns drop count.
pub fn exclude_weak_signal_patches(ps: &mut PatchSet) -> usize {
    let before = ps.len();
    let max_cam = ps.patches.iter().map(|p| p.cam.max()).fold(0.0f64, f64::max);
    if max_cam == 0.0 {
        return 0;
    }
    let kept: Vec<Patch> = ps
        .patches
        .drain(..)
        .filter(|p| p.force_keep || p.cam[0] / max_cam >= 1.0e-4 || p.cam[1] / max_cam >= 1.0e-4 || p.cam[2] / max_cam >= 1.0e-4)
        .collect();
    ps.patches = kept;
    before - ps.patches.len()
}

#[derive(Clone, Debug, Default)]
pub struct WeightOverrides {
    pub class_weight: Vec<f64>,
    pub patch_weight: Vec<f64>,
    /// Start at weight 1.0 instead of pairwise CIEDE2000 separation.
    pub skip_base_weighting: bool,
}

/// Assigns normalized `matrix_weight` (pairwise CIEDE2000 separation * overrides) and chroma-scaled `lut_de_window`.
pub fn assign_optimization_weights(ps: &mut PatchSet, wp: Vec3, overrides: &WeightOverrides) {
    let n = ps.len();
    if n == 0 {
        return;
    }
    let mut sum = 0.0f64;
    for i in 0..n {
        let mut w = if overrides.skip_base_weighting {
            1.0
        } else {
            let mut acc = 0.5;
            for j in 0..n {
                if i == j {
                    continue;
                }
                acc += ciede2000_lch_limited(ps.patches[j].xyz, ps.patches[i].xyz, wp);
            }
            acc
        };
        let class = ps.patches[i].class;
        if let Some(cw) = overrides.class_weight.get(class) {
            w *= *cw;
        }
        if let Some(pw) = overrides.patch_weight.get(i) {
            w *= *pw;
        }
        ps.patches[i].matrix_weight = w;
        sum += w;

        let chroma = lab_to_lch(xyz_to_lab(ps.patches[i].xyz, wp))[1];
        let lo = 30.0;
        let hi = 70.0;
        let x = ((chroma - lo) / (hi - lo)).clamp(0.0, 1.0);
        ps.patches[i].lut_de_window =
            [-1000.0, 1000.0, -(1.0 - x) - 4.0 * x, 0.7 * (1.0 - x) + 1.5 * x, -(0.5 * (1.0 - x) + 2.0 * x), 0.5 * (1.0 - x) + 2.0 * x];
        ps.patches[i].use_matrix_window = false;
    }
    if sum != 0.0 {
        for p in &mut ps.patches {
            p.matrix_weight /= sum;
        }
    }
}

#[inline]
fn ciede2000_lch_limited(a: Vec3, b: Vec3, wp: Vec3) -> f64 {
    ciede2000(a, b, wp)
}

pub fn total_matrix_weight(ps: &PatchSet) -> f64 {
    ps.patches.iter().map(|p| p.matrix_weight).sum()
}

pub fn patch_description(ps: &PatchSet, idx: usize, wp: Vec3) -> String {
    ps.patches.get(idx).map(|p| describe_color(p.xyz, wp)).unwrap_or_default()
}

pub fn xyz_hex(xyz: Vec3, wp: Vec3) -> String {
    format!("#{:06X}", crate::color::xyz_to_srgb_u24(xyz, wp))
}

/// DNG D50 white point from xy `(0.3457, 0.3585)` via `xy_to_xyz_lightest`.
pub fn dng_d50() -> Vec3 {
    Vec3::from_array(lcc_color::D50.to_xyz())
}

/// ICC `wtpt` D50 (`crate::color::D50`).
pub fn icc_d50() -> Vec3 {
    crate::color::D50
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes_are_collected_by_name() {
        let mut ps = PatchSet::new();
        ps.push(Patch::new("W"), Some("white"));
        ps.push(Patch::new("G"), Some("gray"));
        ps.push(Patch::new("W2"), Some("white"));
        assert_eq!(ps.class_names, vec!["white", "gray"]);
        assert_eq!(ps.patches_in_class(0), vec![0, 2]);
        assert!(ps.has_named_classes());
    }

    #[test]
    fn neutral_patch_prefers_the_white_class() {
        let mut ps = PatchSet::new();
        ps.illuminant_white_point = crate::color::D50;
        ps.push(Patch::new("A01"), None);
        ps.push(Patch::new("D01"), Some("white"));
        ps.patches[0].xyz = Vec3::new(0.1, 0.12, 0.09);
        ps.patches[1].xyz = crate::color::D50;
        let sel = find_neutral_patch(&ps, crate::color::D50);
        assert_eq!(sel.index, 1);
        assert!(sel.white_point_de < 1.0e-9);
    }

    #[test]
    fn neutral_patch_falls_back_to_least_chromatic() {
        let mut ps = PatchSet::new();
        ps.push(Patch::new("A01"), None);
        ps.push(Patch::new("D01"), None);
        ps.push(Patch::new("D02"), None);
        ps.patches[0].xyz = Vec3::new(0.35, 0.20, 0.10);
        ps.patches[1].xyz = Vec3::new(0.93, 0.96, 0.80);
        ps.patches[2].xyz = Vec3::new(0.05, 0.05, 0.04);
        let sel = find_neutral_patch(&ps, crate::color::D50);
        assert_eq!(sel.index, 1);
    }

    #[test]
    fn rebalancing_makes_the_neutral_exact() {
        let mut ps = PatchSet::new();
        ps.push(Patch::new("A01"), None);
        ps.patches[0].xyz = Vec3::new(0.30, 0.31, 0.32);
        let wp = crate::color::D50;
        rebalance_to_white_point(&mut ps, wp, 0);
        // nothing to choose from, or a choice that isn't there, changes nothing
        let empty = PatchSet::default();
        assert_eq!(find_neutral_patch(&empty, crate::color::D50).index, 0);
        let was: Vec<_> = ps.patches.iter().map(|p| p.xyz).collect();
        let past = ps.len();
        rebalance_to_white_point(&mut ps, wp, past);
        assert!(ps.patches.iter().zip(was).all(|(p, q)| p.xyz == q));
        assert!(ps.patches[0].xyz.normalized().distance(&wp.normalized()) < 1.0e-9);
    }

    #[test]
    fn normalize_scales_both_domains() {
        let mut ps = PatchSet::new();
        ps.push(Patch::new("A"), None);
        ps.push(Patch::new("B"), None);
        ps.patches[0].cam = Vec3::new(60.0, 70.0, 80.0);
        ps.patches[0].xyz = Vec3::new(0.9, 0.95, 0.8);
        ps.patches[1].cam = Vec3::new(10.0, 12.0, 14.0);
        ps.patches[1].xyz = Vec3::new(0.1, 0.11, 0.09);
        let n = normalized(&ps, Some(0));
        assert!((n.patches[0].cam.max() - n.patches[0].xyz.max()).abs() < 1.0e-9);
        assert!(n.patches.iter().all(|p| p.cam.max() <= 1.0 + 1.0e-12));
    }

    #[test]
    fn weak_signal_patches_are_excluded() {
        let mut ps = PatchSet::new();
        for (i, cam) in
            [Vec3::new(1.0, 1.0, 1.0), Vec3::new(0.5, 0.5, 0.5), Vec3::new(0.0, 0.0, 0.0), Vec3::new(1.0e-9, 1.0e-9, 1.0e-9)].into_iter().enumerate()
        {
            let mut p = Patch::new(format!("P{i}"));
            p.cam = cam;
            ps.push(p, None);
        }
        assert_eq!(exclude_weak_signal_patches(&mut ps), 2);
        assert_eq!(ps.len(), 2);
    }

    #[test]
    fn force_keep_survives_exclusion() {
        let mut ps = PatchSet::new();
        let mut black = Patch::new("K");
        black.cam = Vec3::ZERO;
        black.force_keep = true;
        ps.push(Patch::new("W"), None);
        ps.patches[0].cam = Vec3::ONE;
        ps.push(black, None);
        assert_eq!(exclude_weak_signal_patches(&mut ps), 0);
        assert_eq!(ps.len(), 2);
    }

    #[test]
    fn darker_patches_are_excluded() {
        let mut ps = PatchSet::new();
        for (i, scale) in [1.0f64, 0.5].into_iter().enumerate() {
            let mut p = Patch::new(format!("P{i}"));
            p.xyz = Vec3::new(0.90, 0.91, 0.80) * scale;
            p.cam = p.xyz;
            ps.push(p, None);
        }
        let removed = exclude_darker_patches(&mut ps, 1.0e-3);
        assert_eq!(removed, 1, "{:?}", ps.patches);
        assert_eq!(ps.len(), 1);
        assert!(ps.patches[0].xyz.sum() > 1.5, "{:?}", ps.patches[0].xyz);
    }

    #[test]
    fn forced_patches_survive_the_darker_rule() {
        let mut ps = PatchSet::new();
        for (i, scale) in [1.0f64, 0.5].into_iter().enumerate() {
            let mut p = Patch::new(format!("P{i}"));
            p.xyz = Vec3::new(0.90, 0.91, 0.80) * scale;
            p.cam = p.xyz;
            p.force_keep = i == 1;
            ps.push(p, None);
        }
        assert_eq!(exclude_darker_patches(&mut ps, 1.0e-3), 0);
        assert_eq!(ps.len(), 2);
    }

    #[test]
    fn distinct_chromaticities_are_kept() {
        let mut ps = PatchSet::new();
        for (i, xyz) in [Vec3::new(0.90, 0.20, 0.10), Vec3::new(0.20, 0.90, 0.30), Vec3::new(0.10, 0.25, 0.85)].into_iter().enumerate() {
            let mut p = Patch::new(format!("P{i}"));
            p.xyz = xyz;
            p.cam = xyz;
            ps.push(p, None);
        }
        assert_eq!(exclude_darker_patches(&mut ps, 1.0e-3), 0);
        assert_eq!(ps.len(), 3);
    }

    #[test]
    fn weights_sum_to_one() {
        let mut ps = PatchSet::new();
        for i in 0..5 {
            let mut p = Patch::new(format!("P{i}"));
            p.cam = Vec3::new(0.1 + i as f64 * 0.2, 0.5, 0.30);
            p.xyz = Vec3::new(0.1 + i as f64 * 0.15, 0.4, 0.2);
            ps.push(p, None);
        }
        assign_optimization_weights(&mut ps, crate::color::D50, &WeightOverrides::default());
        assert!((total_matrix_weight(&ps) - 1.0).abs() < 1.0e-12);
        assert!(ps.patches.iter().all(|p| p.matrix_weight > 0.0));
    }

    #[test]
    fn weight_overrides_are_applied() {
        let mut ps = PatchSet::new();
        for i in 0..3 {
            let mut p = Patch::new(format!("P{i}"));
            p.cam = Vec3::new(0.5, 0.5, 0.5);
            p.xyz = Vec3::new(0.4, 0.4, 0.4);
            ps.push(p, Some("c"));
        }
        let ov = WeightOverrides { class_weight: vec![3.0], patch_weight: vec![1.0, 1.0, 10.0], skip_base_weighting: true };
        assign_optimization_weights(&mut ps, crate::color::D50, &ov);
        assert!(ps.patches[2].matrix_weight > ps.patches[0].matrix_weight);
        assert!((total_matrix_weight(&ps) - 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn chroma_window_is_wider_for_muted_colors() {
        let mut ps = PatchSet::new();
        let mut muted = Patch::new("muted");
        muted.xyz = crate::color::lab_to_xyz(Vec3::new(60.0, 5.0, 5.0), crate::color::D50);
        let mut vivid = Patch::new("vivid");
        vivid.xyz = crate::color::lab_to_xyz(Vec3::new(60.0, 70.0, 40.0), crate::color::D50);
        ps.push(muted, None);
        ps.push(vivid, None);
        assign_optimization_weights(&mut ps, crate::color::D50, &WeightOverrides::default());
        assert!(ps.patches[0].lut_de_window[2].abs() < ps.patches[1].lut_de_window[2].abs(), "{:?}", ps.patches);
    }
}
