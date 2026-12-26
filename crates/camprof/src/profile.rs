// Ported from RADcamProfiles (github.com/OneSlips/RADcamProfiles, commit dd8003f, crates/engine/src/profile.rs),
// Copyright (c) 2026 RAD Films - Roman Alurkoff, MIT; relicensed MIT OR Apache-2.0 by its author.
// Modified by the porting contributors (2026): no panics on bad input, the app's frame type.
//! Camera profile fitting: white-locked `ForwardMatrix` (weighted CIEDE2000 Nelder-Mead), derived `ColorMatrix`, and optional [`ChromaTable`].
//!
//! Conventions:
//! - `forward_matrix`: white-balanced RGB (`cam / white_balance`) -> D50 XYZ, `M * (1, 1, 1) = D50`.
//! - `color_matrix`: calibration-illuminant XYZ -> camera-native RGB (`diag(wb) * fm^-1 * CAT(illum->D50)`), scaled so `max(cm * D50) = 1`.
//! - WB and exposure come from mid-grey patches (`C* < 3`, `L*` in `25..=92`).

use crate::color::{Cat, ColorError, bradford_map_white, ciede2000, xyz_to_lab, xyz_to_uvy};
use crate::illuminants;
use crate::linalg::{Mat3, Vec3};
use crate::lut::ChromaTable;
use crate::observer::Observer;
use crate::spectrum::Spectrum;
use crate::target::{self, PatchSet, TargetError, WeightOverrides};
use core::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum ProfileError {
    Target(TargetError),
    Config(String),
    Color(ColorError),
    Fit(String),
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Target(e) => write!(f, "{e}"),
            Self::Config(m) => write!(f, "{m}"),
            Self::Color(e) => write!(f, "{e}"),
            Self::Fit(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for ProfileError {}

impl From<TargetError> for ProfileError {
    fn from(e: TargetError) -> Self {
        Self::Target(e)
    }
}

impl From<ColorError> for ProfileError {
    fn from(e: ColorError) -> Self {
        Self::Color(e)
    }
}

/// Default container grid resolutions for [`ChromaTable`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LutDivisions {
    pub hue: usize,
    pub chroma: usize,
    /// `1` produces a 2.5D table.
    pub lightness: usize,
}

impl Default for LutDivisions {
    fn default() -> Self {
        Self::DCP_DEFAULT
    }
}

impl LutDivisions {
    pub const DCP_DEFAULT: Self = Self { hue: 90, chroma: 30, lightness: 1 };
    pub const ICC_DEFAULT: Self = Self { hue: 48, chroma: 16, lightness: 16 };
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LutFitOptions {
    pub divisions: LutDivisions,
    /// TPS regularisation; see [`ChromaTable::DEFAULT_SMOOTHING`].
    pub smoothing: f64,
    /// `[0, 1]` lightness blend: [`NATURAL`] (`0`) keeps matrix lightness, [`ACCURATE`] (`1`) matches chart lightness.
    pub chart_lightness: f64,
}

/// Match chart lightness (`chart_lightness = 1.0`).
pub const ACCURATE: f64 = 1.0;

/// Keep camera matrix lightness, taking only hue/saturation from chart (`chart_lightness = 0.0`).
pub const NATURAL: f64 = 0.0;

impl Default for LutFitOptions {
    fn default() -> Self {
        Self { divisions: LutDivisions::default(), smoothing: ChromaTable::DEFAULT_SMOOTHING, chart_lightness: ACCURATE }
    }
}

/// Unfloored white-locked forward matrix + fading TPS table (used while its Y >= [`BLEND_FROM`] * floored Y).
#[derive(Clone, Debug)]
pub struct FreeModel {
    /// White-balanced camera RGB -> D50 XYZ (white-locked, no Y-row floor).
    pub forward_matrix: Mat3,
    /// Correction table with luminance factor fading beyond chart.
    pub lut: Option<ChromaTable>,
}

/// Upper `free_y / floored_y` smoothstep bound (100% free model above this).
pub const BLEND_TO: f64 = 1.0;

/// Lower `free_y / floored_y` smoothstep bound (100% floored model at/below this).
pub const BLEND_FROM: f64 = 0.6;

#[derive(Clone, Debug)]
pub struct Profile {
    pub camera_name: Option<String>,
    pub illuminant_name: &'static str,
    pub illuminant_spectrum: Option<Spectrum>,
    /// Calibration white point (`Y = 1`).
    pub illuminant_white_point: Vec3,
    /// Calibration XYZ -> camera-native RGB (DNG `ColorMatrix`, `max(cm * D50) = 1`).
    pub color_matrix: Mat3,
    /// Matrix [`Profile::lut`] sits on.
    pub lut_matrix: Mat3,
    /// White-balanced RGB -> D50 XYZ (`M * (1, 1, 1) = D50`, DNG `ForwardMatrix`).
    pub forward_matrix: Mat3,
    /// Camera-native neutral under calibration illuminant, max channel = 1.
    pub white_balance: Vec3,
    /// Target exposure multiplier (not written to DCP/ICC).
    pub exposure: f64,
    pub lut: Option<ChromaTable>,
    /// Unfloored model when Y-row floor bound and LUT was built.
    pub free: Option<FreeModel>,
    /// Optional DCP `ForwardMatrix` with primaries inside ProPhoto RGB (avoids pre-HueSatMap clipping; HueSatMap carries full rendering).
    pub dcp_forward_matrix: Option<Mat3>,
    /// Per-patch CIEDE2000 for forward matrix alone.
    pub matrix_patch_errors: Vec<f64>,
    /// Per-patch CIEDE2000 after LUT.
    pub lut_patch_errors: Vec<f64>,
    /// Target D50 XYZ.
    pub reference_xyz: Vec<Vec3>,
    /// Target camera-native RGB.
    pub camera_rgb: Vec<Vec3>,
    pub patch_ids: Vec<String>,
    pub has_lut: bool,
}

#[derive(Clone, Debug)]
pub struct FitOptions {
    pub observer_name: String,
    /// `None` uses measurement's illuminant.
    pub illuminant_name: Option<String>,
    pub make_lut: bool,
    pub lut: LutFitOptions,
    /// Optional camera SSF (diagnostics only).
    pub camera_ssf: Option<[Spectrum; 3]>,
    pub weights: WeightOverrides,
    pub slow_search: bool,
    /// Legacy no-op (kept for compatibility).
    pub rebalance: bool,
    pub exclude_dark_duplicates: bool,
    pub exclude_weak: bool,
    pub camera_name: Option<String>,
    /// Min `Y`-row share per white-balanced channel in `forward_matrix`; `None` leaves unfloored. See [`MIN_CHANNEL_LUMINANCE`].
    pub min_channel_luminance: Option<f64>,
    /// Fit separate [`Profile::dcp_forward_matrix`] inside ProPhoto RGB when LUT is present.
    pub dcp_primaries_inside_prophoto: bool,
}

/// Default `Y`-row floor per camera channel (prevents negative-Y clipping on saturated blues).
pub const MIN_CHANNEL_LUMINANCE: f64 = 0.03;

impl Default for FitOptions {
    fn default() -> Self {
        Self {
            observer_name: "1931_2".into(),
            illuminant_name: None,
            make_lut: true,
            lut: LutFitOptions::default(),
            camera_ssf: None,
            weights: WeightOverrides::default(),
            slow_search: false,
            rebalance: false,
            exclude_dark_duplicates: false,
            exclude_weak: true,
            camera_name: None,
            min_channel_luminance: Some(MIN_CHANNEL_LUMINANCE),
            dcp_primaries_inside_prophoto: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FitReport {
    pub patches_read: usize,
    pub patches_dropped_dark: usize,
    pub patches_dropped_weak: usize,
    pub patches_clipped: usize,
    /// Ids of the clipped patches, which the fit left out.
    pub clipped_ids: Vec<String>,
    pub patches_used: usize,
    pub neutral_index: usize,
    pub neutral_ids: Vec<String>,
    pub neutral_id: String,
    pub neutral_is_lightest: bool,
    /// Max a*b* chroma of the neutral patches' reference colours.
    pub neutral_de: f64,
    /// RMS CIEDE2000 of `color_matrix` (equals `forward_matrix` at calibration white).
    pub color_matrix_rms_de: f64,
    /// RMS CIEDE2000 of `forward_matrix`.
    pub forward_matrix_rms_de: f64,
    /// Mean CIEDE2000 of `forward_matrix`.
    pub matrix_mean_de: f64,
    /// Mean CIEDE2000 after LUT.
    pub lut_mean_de: f64,
    /// Max LUT correction in CIEDE2000.
    pub max_correction: f64,
    pub lut_is_noop: bool,
    /// Mean CIEDE2000 of free forward matrix alone.
    pub free_matrix_mean_de: Option<f64>,
    pub notes: Vec<String>,
}

/// A camera signal at or above this fraction of the white level counts as clipped.
pub(crate) const CLIP_LEVEL: f64 = 0.97;

/// The fewest patches a profile is fitted to.
const MIN_PATCHES: usize = 6;

/// Fit profile from camera-native `ps.cam` and illuminant-relative `ps.xyz`.
pub fn fit(ps: &PatchSet, opts: &FitOptions, progress: &mut dyn FnMut(f64)) -> Result<(Profile, FitReport), ProfileError> {
    if ps.is_empty() {
        return Err(ProfileError::Target(TargetError::Missing { what: "patches".into() }));
    }
    let observer = Observer::by_name(&opts.observer_name)?;
    let illuminant_name = opts.illuminant_name.clone().unwrap_or_else(|| ps.illuminant_name.clone());
    let illuminant = illuminants::spectrum(&illuminant_name)?;
    let calib_wp = illuminants::white_point(&observer, &illuminant);
    let to_pcs = bradford_map_white(calib_wp, crate::color::D50);
    let d50 = crate::color::D50;

    let mut report = FitReport { patches_read: ps.len(), ..Default::default() };
    let mut work = ps.clone();
    work.illuminant_name = illuminant_name.clone();
    work.illuminant_white_point = calib_wp;
    if opts.exclude_weak {
        report.patches_dropped_weak = target::exclude_weak_signal_patches(&mut work);
    }
    if opts.exclude_dark_duplicates {
        report.patches_dropped_dark = target::exclude_darker_patches(&mut work, 0.01);
    }
    if work.len() < MIN_PATCHES {
        return Err(ProfileError::Fit(format!("{} usable patches is too few to fit a profile", work.len())));
    }
    progress(0.05);

    let n = work.len();
    let camera: Vec<Vec3> = work.patches.iter().map(|p| p.cam).collect();
    let reference: Vec<Vec3> = work.patches.iter().map(|p| to_pcs * p.xyz).collect();
    let ref_lab: Vec<Vec3> = reference.iter().map(|x| xyz_to_lab(*x, d50)).collect();

    let camera_peak = camera.iter().map(|c| c.max()).fold(0.0f64, f64::max).max(1e-12);
    let mut weights = vec![1.0f64; n];
    for (i, p) in work.patches.iter().enumerate() {
        if let Some(cw) = opts.weights.class_weight.get(p.class) {
            weights[i] *= *cw;
        }
        if let Some(pw) = opts.weights.patch_weight.get(i) {
            weights[i] *= *pw;
        }
        // A photo's reader has marked its blown patches; other values count as fractions only while none is above 1 (an
        // unscaled .ti3 keeps every patch).
        let clipped = if work.white_level_fractions { p.clipped } else { camera_peak <= 1.0 + 1e-9 && camera[i].max() >= CLIP_LEVEL };
        if clipped {
            weights[i] = 0.0;
            report.patches_clipped += 1;
            report.clipped_ids.push(p.id.clone());
            report.notes.push(format!("patch {} is clipped in the camera and was left out", p.id));
        }
        if !camera[i].is_finite() || !reference[i].is_finite() {
            weights[i] = 0.0;
        }
    }
    report.patches_used = weights.iter().filter(|w| **w > 0.0).count();
    if report.patches_used < MIN_PATCHES {
        return Err(ProfileError::Fit(if report.patches_clipped > 0 {
            format!("{} of the chart's {n} patches are too bright to read: photograph the chart about one stop darker", report.patches_clipped)
        } else {
            format!("only {} of the chart's {n} patches can be used; a profile needs {MIN_PATCHES}", report.patches_used)
        }));
    }

    let neutrals = neutral_patches(&ref_lab, &weights);
    let neutrals = if neutrals.is_empty() {
        // (from the patches in use: a blown one has lost its colour)
        let used: Vec<usize> = (0..n).filter(|&i| weights[i] > 0.0).collect();
        let usable = PatchSet { patches: used.iter().filter_map(|&i| work.patches.get(i).cloned()).collect(), ..work.clone() };
        let index = if usable.is_empty() { 0 } else { target::find_neutral_patch(&usable, calib_wp).index };
        let index = used.get(index).copied().unwrap_or(0);
        report.notes.push(format!("the target has no mid-grey patches; the white balance comes from {} alone", work.patch_name(index)));
        vec![index]
    } else {
        neutrals
    };
    let neutral = camera_neutral(&camera, &neutrals).ok_or_else(|| ProfileError::Fit("the neutral patches carry no camera signal".into()))?;
    report.neutral_ids = neutrals.iter().map(|&i| work.patch_name(i)).collect();
    let brightest =
        neutrals.iter().copied().max_by(|a, b| reference[*a][1].partial_cmp(&reference[*b][1]).unwrap_or(core::cmp::Ordering::Equal)).unwrap_or(0);
    report.neutral_index = brightest;
    report.neutral_id = work.patch_name(brightest);
    let lightest = (0..n).max_by(|a, b| reference[*a][1].partial_cmp(&reference[*b][1]).unwrap_or(core::cmp::Ordering::Equal)).unwrap_or(0);
    report.neutral_is_lightest = neutrals.contains(&lightest);
    report.neutral_de = neutrals.iter().map(|&i| (ref_lab[i][1].powi(2) + ref_lab[i][2].powi(2)).sqrt()).fold(0.0f64, f64::max);
    if !report.neutral_is_lightest {
        let c = camera[lightest] / neutral;
        let spread = (c.max() - c.min()) / c.avg().max(1e-12);
        if spread > 0.02 {
            report.notes.push(format!(
                "white balance taken from {} grey patches; the white patch {} reads {:.1}% \
                 away from them, so balancing on it would tint the greys",
                neutrals.len(),
                work.patch_name(lightest),
                spread * 100.0
            ));
        }
    }

    let balanced: Vec<Vec3> = camera.iter().map(|c| *c / neutral).collect();
    progress(0.1);

    let floor = opts.min_channel_luminance;
    let fm = fit_forward_matrix(&balanced, &reference, &weights, &neutrals, floor, false, opts.slow_search, &mut |p| progress(0.1 + 0.6 * p))?;
    let held: Vec<usize> = match floor {
        Some(f) => (0..3).filter(|&c| fm.row(1)[c] <= f + 1.0e-6).collect(),
        None => Vec::new(),
    };
    let exposure = neutral_exposure(&fm, &balanced, &reference, &neutrals);
    progress(0.75);

    let color_matrix = color_matrix_of(neutral, &fm, calib_wp)
        .ok_or_else(|| ProfileError::Fit("the forward matrix is singular or the colour matrix is degenerate".into()))?;

    let predicted: Vec<Vec3> = balanced.iter().map(|c| fm * *c * exposure).collect();
    let matrix_errors: Vec<f64> = predicted.iter().zip(reference.iter()).map(|(p, r)| ciede2000(*r, *p, d50)).collect();
    report.matrix_mean_de = weighted_mean(&matrix_errors, &weights);
    report.forward_matrix_rms_de = weighted_rms(&matrix_errors, &weights);
    report.color_matrix_rms_de = report.forward_matrix_rms_de;

    let mut lut = None;
    let mut free = None;
    // If a free model will be built, keep floored targets anchored to `reference` (chart lightness);
    // otherwise apply `chart_lightness` directly to the primary model.
    let share = opts.lut.chart_lightness.clamp(0.0, 1.0);
    let floored_targets = if held.is_empty() { lightness_targets(&predicted, &reference, share) } else { reference.clone() };
    if opts.make_lut {
        match ChromaTable::fit(&predicted, &floored_targets, &weights, opts.lut.smoothing) {
            Some(table) => {
                report.max_correction = table.max_correction;
                report.lut_is_noop = table.is_noop(1.0e-6);
                lut = Some(table);
            }
            None => report.notes.push("too few patches for a correction table; the profile is matrix only".into()),
        }
        if lut.is_some() && !held.is_empty() {
            let free_fm =
                fit_forward_matrix(&balanced, &reference, &weights, &neutrals, None, false, opts.slow_search, &mut |p| progress(0.75 + 0.2 * p))?;
            // Reuse floored `exposure` so grey lightness matches across blend.
            let free_predicted: Vec<Vec3> = balanced.iter().map(|c| free_fm * *c * exposure).collect();
            let free_errors: Vec<f64> = free_predicted.iter().zip(reference.iter()).map(|(p, r)| ciede2000(*r, *p, d50)).collect();
            report.free_matrix_mean_de = Some(weighted_mean(&free_errors, &weights));
            let free_targets = lightness_targets(&free_predicted, &reference, share);
            let free_lut = ChromaTable::fit(&free_predicted, &free_targets, &weights, opts.lut.smoothing).map(|t| t.with_held_lightness(false));
            free = Some(FreeModel { forward_matrix: free_fm, lut: free_lut });
        }
    }
    let mut dcp_forward_matrix = None;
    if lut.is_some() && opts.dcp_primaries_inside_prophoto {
        let from_xyz = crate::color::prophoto_to_xyz().inverted_or_identity();
        let inside = |m: &Mat3| {
            let pp = from_xyz * *m;
            (0..3).all(|r| (0..3).all(|c| pp[r][c] >= -1.0e-4))
        };
        if !inside(&fm) {
            let base =
                fit_forward_matrix(&balanced, &reference, &weights, &neutrals, floor, true, opts.slow_search, &mut |p| progress(0.95 + 0.05 * p))?;
            dcp_forward_matrix = Some(base);
        }
    }
    if let Some(f) = floor
        && !held.is_empty()
    {
        let names = ["red", "green", "blue"];
        let channels: Vec<&str> = held.iter().map(|&c| names[c]).collect();
        let free_shares = match &free {
            Some(model) => {
                let shares: Vec<String> = held.iter().map(|&c| format!("{:.2}", model.forward_matrix.row(1)[c])).collect();
                format!(", where a free fit gives {}", shares.join(" and "))
            }
            None => String::new(),
        };
        report.notes.push(format!(
            "the {} channel's luminance share is held at {f} in the forward matrix{free_shares}; \
                 less renders colours more saturated than the chart's darker and darker{}",
            channels.join(" and "),
            match (free.is_some(), dcp_forward_matrix.is_none()) {
                (true, true) => {
                    ". The profile follows the free fit wherever its luminance holds up and the \
                         floored matrix beyond, which is also the DCP's ForwardMatrix"
                }
                (true, false) => ". The profile follows the free fit wherever its luminance holds up and the floored matrix beyond",
                (false, _) => "",
            }
        ));
    }
    progress(1.0);

    let mut prof = Profile {
        camera_name: opts.camera_name.clone(),
        illuminant_name: canonical_illuminant_name(&illuminant_name),
        illuminant_spectrum: Some(illuminant),
        illuminant_white_point: calib_wp,
        color_matrix,
        lut_matrix: fm,
        forward_matrix: fm,
        white_balance: neutral,
        exposure,
        has_lut: lut.is_some(),
        lut,
        free,
        dcp_forward_matrix,
        lut_patch_errors: matrix_errors.clone(),
        matrix_patch_errors: matrix_errors,
        reference_xyz: reference,
        camera_rgb: camera,
        patch_ids: work.patches.iter().map(|p| p.id.clone()).collect(),
    };
    if prof.lut.is_some() {
        prof.lut_patch_errors = prof.camera_rgb.iter().zip(prof.reference_xyz.iter()).map(|(c, r)| ciede2000(*r, prof.render(*c), d50)).collect();
    }
    report.lut_mean_de = weighted_mean(&prof.lut_patch_errors, &weights);
    Ok((prof, report))
}

/// DNG `ColorMatrix` from the camera's neutral and a white-locked `forward` matrix under the light `white`:
/// `diag(wb) * fm^-1 * CAT(white -> D50)`, scaled so `max(cm * D50) = 1`.
fn color_matrix_of(neutral: Vec3, forward: &Mat3, white: Vec3) -> Option<Mat3> {
    let d50 = crate::color::D50;
    let cm = Mat3::from_diagonal(neutral) * forward.inverted()? * bradford_map_white(white, d50);
    let peak = (cm * d50).max();
    (peak > 0.0 && cm.is_finite()).then(|| cm.scaled(1.0 / peak)).filter(Mat3::is_finite)
}

/// Mid-grey indices (`w > 0`, `C* < 3`, `L*` in `25..=92`).
fn neutral_patches(ref_lab: &[Vec3], weights: &[f64]) -> Vec<usize> {
    (0..ref_lab.len())
        .filter(|&i| {
            let lab = ref_lab[i];
            let chroma = (lab[1] * lab[1] + lab[2] * lab[2]).sqrt();
            weights[i] > 0.0 && chroma < 3.0 && (25.0..=92.0).contains(&lab[0])
        })
        .collect()
}

/// Mean chromaticity of `indices`, max channel = 1.
fn camera_neutral(camera: &[Vec3], indices: &[usize]) -> Option<Vec3> {
    let mut sum = Vec3::ZERO;
    let mut count = 0usize;
    for &i in indices {
        let c = camera[i];
        if c.min() > 0.0 && c.is_finite() {
            sum += c / c[1];
            count += 1;
        }
    }
    if count == 0 {
        return None;
    }
    let mean = sum / count as f64;
    Some(mean / mean.max())
}

/// Geometric-mean `Y_ref / Y_pred` over `neutrals`.
fn neutral_exposure(fm: &Mat3, balanced: &[Vec3], reference: &[Vec3], neutrals: &[usize]) -> f64 {
    let mut sum = 0.0;
    let mut count = 0usize;
    for &i in neutrals {
        let predicted = (*fm * balanced[i])[1];
        if predicted > 0.0 && reference[i][1] > 0.0 {
            sum += (reference[i][1] / predicted).ln();
            count += 1;
        }
    }
    if count == 0 { 1.0 } else { (sum / count as f64).exp() }
}

/// Build white-locked matrix (`M * (1, 1, 1) = D50`) from first two columns `p[0..6]`.
fn forward_from(p: &[f64]) -> Mat3 {
    let d50 = crate::color::D50;
    Mat3::from_rows([p[0], p[3], d50[0] - p[0] - p[3]], [p[1], p[4], d50[1] - p[1] - p[4]], [p[2], p[5], d50[2] - p[2] - p[5]])
}

/// Project `[p[1], p[4], 1 - p[1] - p[4]]` onto simplex `>= floor`.
fn project_luminance_row(p: &mut [f64], floor: f64) {
    let total = (crate::color::D50[1] - 3.0 * floor).max(0.0);
    let (x, y) = (p[1] - floor, p[4] - floor);
    if x >= 0.0 && y >= 0.0 && x + y <= total {
        return;
    }
    let along = ((x - y + total) / 2.0).clamp(0.0, total);
    let candidates = [(0.0, y.clamp(0.0, total)), (x.clamp(0.0, total), 0.0), (along, total - along)];
    let mut best = candidates[0];
    let mut best_distance = f64::INFINITY;
    for c in candidates {
        let d = (c.0 - x).powi(2) + (c.1 - y).powi(2);
        if d < best_distance {
            best_distance = d;
            best = c;
        }
    }
    p[1] = best.0 + floor;
    p[4] = best.1 + floor;
}

/// Fit white-locked matrix minimising weighted squared CIEDE2000 via Nelder-Mead restarts.
#[allow(clippy::too_many_arguments)]
fn fit_forward_matrix(
    balanced: &[Vec3],
    reference: &[Vec3],
    weights: &[f64],
    neutrals: &[usize],
    floor: Option<f64>,
    inside_prophoto: bool,
    slow: bool,
    progress: &mut dyn FnMut(f64),
) -> Result<Mat3, ProfileError> {
    let d50 = crate::color::D50;
    if let Some(f) = floor
        && !(f < d50[1] / 3.0)
    {
        return Err(ProfileError::Fit(format!("a luminance floor of {f} per channel leaves no room for a matrix")));
    }
    let project = move |p: &mut [f64]| {
        if let Some(f) = floor {
            project_luminance_row(p, f);
        }
    };
    // WLS init: ref/k - D50*c2 = a*(c0-c2) + b*(c1-c2).
    let k0 = {
        let mut sum = 0.0;
        let mut count = 0usize;
        for &i in neutrals {
            let level = balanced[i].avg();
            if level > 0.0 && reference[i][1] > 0.0 {
                sum += (reference[i][1] / level).ln();
                count += 1;
            }
        }
        if count == 0 { 1.0 } else { (sum / count as f64).exp() }
    };
    let mut start = [0.0f64; 6];
    for row in 0..3 {
        let (mut s00, mut s01, mut s11, mut t0, mut t1) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for i in 0..balanced.len() {
            let w = weights[i];
            if w <= 0.0 {
                continue;
            }
            let c = balanced[i];
            let x0 = c[0] - c[2];
            let x1 = c[1] - c[2];
            let y = reference[i][row] / k0 - d50[row] * c[2];
            s00 += w * x0 * x0;
            s01 += w * x0 * x1;
            s11 += w * x1 * x1;
            t0 += w * x0 * y;
            t1 += w * x1 * y;
        }
        let det = s00 * s11 - s01 * s01;
        if det.abs() < 1e-18 {
            return Err(ProfileError::Fit("the target's colours do not span the camera's space".into()));
        }
        start[row] = (t0 * s11 - t1 * s01) / det;
        start[3 + row] = (t1 * s00 - t0 * s01) / det;
    }

    let from_xyz = crate::color::prophoto_to_xyz().inverted_or_identity();
    let total_weight: f64 = weights.iter().filter(|w| **w > 0.0).sum();
    let penalty = 1.0e6 * total_weight;
    let objective = |p: &[f64]| -> f64 {
        let m = forward_from(p);
        let k = neutral_exposure(&m, balanced, reference, neutrals);
        let mut sum = 0.0;
        for i in 0..balanced.len() {
            let w = weights[i];
            if w <= 0.0 {
                continue;
            }
            let de = ciede2000(reference[i], m * balanced[i] * k, d50);
            sum += w * de * de;
        }
        if inside_prophoto {
            let pp = from_xyz * m;
            let mut outside = 0.0;
            for r in 0..3 {
                for c in 0..3 {
                    outside += pp[r][c].min(0.0).powi(2);
                }
            }
            sum += penalty * outside;
        }
        if sum.is_finite() { sum } else { f64::MAX }
    };

    let mut starts = vec![start.to_vec()];
    if inside_prophoto {
        let pp = crate::color::prophoto_to_xyz();
        starts.push(vec![pp[0][0], pp[1][0], pp[2][0], pp[0][1], pp[1][1], pp[2][1]]);
    }
    let restarts = if slow { 24 } else { 10 };
    let mut overall: Option<(Vec<f64>, f64)> = None;
    for (n, first) in starts.iter().enumerate() {
        let mut x = first.clone();
        project(&mut x);
        let mut best = objective(&x);
        for round in 0..restarts {
            let scale = 0.05 / (1.0 + round as f64);
            let mut trial = x.clone();
            let result = crate::simplex::minimize(
                objective,
                &mut trial,
                &crate::simplex::SimplexOptions { epsilon: 1.0e-10, scale, constrain: Some(&project), max_iterations: 20_000 },
            );
            progress((n * restarts + round + 1) as f64 / (starts.len() * restarts) as f64);
            if result.value < best - 1.0e-10 {
                best = result.value;
                x = trial;
            } else if round >= 2 {
                break;
            }
        }
        if overall.as_ref().is_none_or(|(_, b)| best < *b) {
            overall = Some((x, best));
        }
    }
    progress(1.0);
    let x = overall.map(|(x, _)| x).unwrap_or_else(|| start.to_vec());
    let m = forward_from(&x);
    if !m.is_finite() {
        return Err(ProfileError::Fit("the matrix search diverged".into()));
    }
    Ok(m)
}

fn weighted_mean(values: &[f64], weights: &[f64]) -> f64 {
    let (mut sum, mut wsum) = (0.0, 0.0);
    for (v, w) in values.iter().zip(weights.iter()) {
        if *w > 0.0 && v.is_finite() {
            sum += v * w;
            wsum += w;
        }
    }
    if wsum > 0.0 { sum / wsum } else { 0.0 }
}

fn weighted_rms(values: &[f64], weights: &[f64]) -> f64 {
    let (mut sum, mut wsum) = (0.0, 0.0);
    for (v, w) in values.iter().zip(weights.iter()) {
        if *w > 0.0 && v.is_finite() {
            sum += v * v * w;
            wsum += w;
        }
    }
    if wsum > 0.0 { (sum / wsum).sqrt() } else { 0.0 }
}

fn mean(values: &[f64]) -> f64 {
    if values.is_empty() { 0.0 } else { values.iter().sum::<f64>() / values.len() as f64 }
}

fn canonical_illuminant_name(name: &str) -> &'static str {
    crate::illuminants::ExifLightSource::from_name(name).map(|l| l.name()).unwrap_or("Unknown")
}

/// Target XYZ with chart `a*b*` and `L*` blended (`0` = predicted `L*`, `1` = reference `L*`).
fn lightness_targets(predicted: &[Vec3], reference: &[Vec3], share: f64) -> Vec<Vec3> {
    if share >= 1.0 {
        return reference.to_vec();
    }
    let d50 = crate::color::D50;
    predicted
        .iter()
        .zip(reference.iter())
        .map(|(p, r)| {
            if !(p[1] > 0.0) || !p.is_finite() || !r.is_finite() {
                return *r;
            }
            let lp = xyz_to_lab(*p, d50);
            let lr = xyz_to_lab(*r, d50);
            let l = lp[0] + share * (lr[0] - lp[0]);
            crate::color::lab_to_xyz(Vec3::new(l, lr[1], lr[2]), d50)
        })
        .collect()
}

/// Smoothstep weight `[0, 1]` for `free_y / floored_y` in `[BLEND_FROM, BLEND_TO]`.
fn free_weight(free_y: f64, floored_y: f64) -> f64 {
    if !(floored_y > 0.0) || !free_y.is_finite() {
        return 0.0;
    }
    let t = ((free_y / floored_y - BLEND_FROM) / (BLEND_TO - BLEND_FROM)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Camera-native neutral mapping onto `white_point` via `cam2xyz^-1`, max channel = 1.
pub fn white_balance_of(cam2xyz: &Mat3, white_point: Vec3) -> Vec3 {
    let cam_wp = cam2xyz.inverted_or_identity() * white_point;
    cam_wp / cam_wp.max()
}

pub fn apply_matrix(cam2xyz: &Mat3, white_balance: Vec3, cam: Vec3) -> Vec3 {
    *cam2xyz * (cam / white_balance)
}

impl Profile {
    pub fn matrix_errors(&self) -> &[f64] {
        &self.matrix_patch_errors
    }

    pub fn lut_errors(&self) -> &[f64] {
        &self.lut_patch_errors
    }

    /// Render camera-native signal at fitted exposure -> D50 XYZ.
    pub fn render(&self, cam: Vec3) -> Vec3 {
        self.render_balanced(cam / self.white_balance * self.exposure)
    }

    /// White-balanced RGB -> D50 XYZ, smoothstep-blending floored and [`FreeModel`] when present.
    pub fn render_balanced(&self, balanced: Vec3) -> Vec3 {
        let base = self.forward_matrix * balanced;
        let floored = match &self.lut {
            Some(t) => t.correct_xyz(base),
            None => base,
        };
        let Some(free) = &self.free else {
            return floored;
        };
        let raw = free.forward_matrix * balanced;
        let chart = match &free.lut {
            Some(t) => t.correct_xyz(raw),
            None => raw,
        };
        let w = free_weight(chart[1], floored[1]);
        chart * w + floored * (1.0 - w)
    }

    /// Render camera-native RGB via `color_matrix` alone -> D50 XYZ (DNG SDK path).
    pub fn render_matrix_only(&self, cam: Vec3) -> Vec3 {
        let inverse = self.color_matrix.inverted_or_identity();
        let white = inverse * self.white_balance;
        if !(white[1] > 0.0) {
            return Vec3::ZERO;
        }
        let white = white / white[1];
        let adapt = bradford_map_white(white, crate::color::D50);
        let scale = self.exposure / (adapt * inverse * self.white_balance)[1];
        adapt * inverse * cam * scale
    }

    /// Derive DNG `ColorMatrix` (`max(cm * D50) = 1`) consistent with a white-locked `forward` matrix; `None` if
    /// `forward` is singular or the result is degenerate.
    pub fn color_matrix_for(&self, forward: &Mat3) -> Option<Mat3> {
        color_matrix_of(self.white_balance, forward, self.illuminant_white_point)
    }

    pub fn has_correction_table(&self) -> bool {
        self.has_lut
    }

    pub fn dng_reference_white_point(&self) -> Vec3 {
        target::dng_d50()
    }

    pub fn icc_reference_white_point(&self) -> Vec3 {
        target::icc_d50()
    }

    /// Bradford transform from `forward_matrix * (1, 1, 1)` to DNG D50.
    pub fn dng_white_map(&self) -> Mat3 {
        let white = self.forward_matrix * Vec3::ONE;
        bradford_map_white(white, crate::color::D50)
    }

    /// CIEDE2000 between `forward_matrix * (1, 1, 1)` and D50.
    pub fn icc_white_point_deviation(&self) -> f64 {
        let white = self.forward_matrix * Vec3::ONE;
        let d50 = crate::color::D50;
        ciede2000(white, d50, d50)
    }

    pub fn summary(&self) -> String {
        format!("matrix only: mean DE {:.2}; with correction table: mean DE {:.2}", mean(&self.matrix_patch_errors), mean(&self.lut_patch_errors))
    }
}

/// ProPhoto primaries in `u'v'Y`.
pub fn working_gamut_primaries_uv() -> [Vec3; 3] {
    let rgb2xyz = crate::color::prophoto_to_xyz();
    [xyz_to_uvy(rgb2xyz * Vec3::new(1.0, 0.0, 0.0)), xyz_to_uvy(rgb2xyz * Vec3::new(0.0, 1.0, 0.0)), xyz_to_uvy(rgb2xyz * Vec3::new(0.0, 0.0, 1.0))]
}

pub fn adapt(xyz: Vec3, from: Vec3, to: Vec3) -> Vec3 {
    crate::color::chromatic_adaptation(Cat::Bradford, xyz, from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color::lab_to_xyz;
    use crate::target::Patch;

    fn synthetic_target(camera_to_xyz: Mat3) -> PatchSet {
        let xyz_to_camera = camera_to_xyz.inverted().unwrap();
        let mut ps = PatchSet::new();
        ps.illuminant_name = "D50".into();
        ps.illuminant_white_point = crate::color::D50;
        let mut add = |id: String, lab: Vec3| {
            let xyz = lab_to_xyz(lab, crate::color::D50);
            let mut p = Patch::new(id);
            p.xyz = xyz;
            p.cam = xyz_to_camera * xyz;
            ps.push(p, None);
        };
        for i in 0..18 {
            let hue = (i as f64 * 20.0).to_radians();
            let chroma = 20.0 + (i % 3) as f64 * 15.0;
            add(format!("C{i:02}"), Vec3::new(40.0 + (i % 4) as f64 * 10.0, chroma * hue.cos(), chroma * hue.sin()));
        }
        for (i, l) in [96.0, 81.0, 66.0, 51.0, 36.0, 20.0].iter().enumerate() {
            add(format!("N{i}"), Vec3::new(*l, 0.0, 0.0));
        }
        ps
    }

    fn camera() -> Mat3 {
        Mat3::from_rows([0.62, 0.28, 0.09], [0.21, 0.72, 0.14], [0.05, 0.16, 0.79]) * Mat3::from_diagonal(Vec3::new(1.9, 1.0, 1.6))
    }

    #[test]
    fn a_linear_camera_is_recovered_exactly() {
        let ps = synthetic_target(camera());
        let (prof, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        assert!(report.matrix_mean_de < 0.01, "matrix mean DE {}", report.matrix_mean_de);
        let white = prof.forward_matrix * Vec3::ONE;
        assert!(white.distance(&crate::color::D50) < 1e-12, "{white:?}");
        let truth = camera().inverted().unwrap() * crate::color::D50;
        let truth = truth / truth.max();
        assert!(prof.white_balance.distance(&truth) < 1e-6, "{:?} vs {truth:?}", prof.white_balance);
        let n = prof.color_matrix * prof.illuminant_white_point;
        assert!((n / n.max()).distance(&prof.white_balance) < 1e-9, "{n:?}");
        assert!(((prof.color_matrix * crate::color::D50).max() - 1.0).abs() < 1e-12);
    }

    fn camera_with_negative_blue_luminance() -> Mat3 {
        Mat3::from_rows([0.66, 0.28, 0.02], [0.24, 0.98, -0.22], [0.02, -0.14, 0.95]) * Mat3::from_diagonal(Vec3::new(1.9, 1.0, 1.6))
    }

    #[test]
    fn the_luminance_row_projection_finds_the_nearest_allowed_row() {
        let floor = 0.03;
        for (a, b) in [(0.24, 1.18), (-0.2, 0.5), (0.9, 0.9), (0.5, -0.4), (0.3, 0.6), (2.0, -1.0)] {
            let mut p = [0.0, a, 0.0, 0.0, b, 0.0];
            project_luminance_row(&mut p, floor);
            let row = [p[1], p[4], 1.0 - p[1] - p[4]];
            assert!(row.iter().all(|v| *v >= floor - 1.0e-12), "{row:?} from {a}, {b}");
            let d = (p[1] - a).powi(2) + (p[4] - b).powi(2);
            for i in 0..=40 {
                for j in 0..=40 {
                    let x = floor + (1.0 - 3.0 * floor) * i as f64 / 40.0;
                    let y = floor + (1.0 - 3.0 * floor) * j as f64 / 40.0;
                    if 1.0 - x - y >= floor - 1.0e-12 {
                        assert!((x - a).powi(2) + (y - b).powi(2) >= d - 1.0e-12, "({x}, {y}) beats {p:?}");
                    }
                }
            }
        }
        let mut p = [0.0, 0.3, 0.0, 0.0, 0.6, 0.0];
        project_luminance_row(&mut p, floor);
        assert_eq!((p[1], p[4]), (0.3, 0.6));
    }

    #[test]
    fn no_camera_channel_gets_a_negative_share_of_luminance() {
        let ps = synthetic_target(camera_with_negative_blue_luminance());
        let free = FitOptions { min_channel_luminance: None, ..Default::default() };
        let (prof_free, report_free) = fit(&ps, &free, &mut |_| {}).unwrap();
        assert!(report_free.matrix_mean_de < 0.01, "{}", report_free.matrix_mean_de);
        assert!(prof_free.forward_matrix.row(1)[2] < -0.1, "{:?}", prof_free.forward_matrix);
        let deep_blue = Mat3::from_diagonal(prof_free.white_balance) * Vec3::new(0.02, 0.06, 0.5);
        assert!(prof_free.render(deep_blue)[1] < 0.0);

        let (prof, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        let row = prof.forward_matrix.row(1);
        let row = [row[0], row[1], row[2]];
        assert!(row.iter().all(|v| *v >= MIN_CHANNEL_LUMINANCE - 1.0e-9), "{row:?}");
        assert!((row.iter().sum::<f64>() - 1.0).abs() < 1.0e-12, "{row:?}");
        assert!(report.notes.iter().any(|n| n.contains("blue channel's luminance share")), "{:?}", report.notes);
        assert!(report.lut_mean_de < 0.5, "table {} (matrix {})", report.lut_mean_de, report.matrix_mean_de);
        assert!(prof.render(deep_blue)[1] > 0.0);
    }

    #[test]
    fn the_profile_follows_the_free_fit_until_its_luminance_gives_way() {
        let ps = synthetic_target(camera_with_negative_blue_luminance());
        let (prof, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        let free = prof.free.as_ref().expect("the floor binds, so there is a free model");
        assert!(report.free_matrix_mean_de.unwrap() < 0.01);
        for (cam, reference) in prof.camera_rgb.iter().zip(prof.reference_xyz.iter()) {
            let de = ciede2000(*reference, prof.render(*cam), crate::color::D50);
            assert!(de < 0.05, "patch rendered {de} DE away");
        }
        let balanced = Vec3::new(0.02, 0.06, 0.5);
        let floored = prof.lut.as_ref().unwrap().correct_xyz(prof.forward_matrix * balanced);
        assert!((free.forward_matrix * balanced)[1] < 0.6 * floored[1]);
        assert!(prof.render_balanced(balanced).distance(&floored) < 1.0e-12);
        let x = prof.render_balanced(balanced);
        assert!(prof.render_balanced(balanced * 3.0).distance(&(x * 3.0)) < 1.0e-12);
        let mut last = prof.render_balanced(Vec3::new(0.2, 0.2, 0.2));
        for step in 1..=400 {
            let s = step as f64 / 400.0;
            let c = Vec3::new(0.2, 0.2, 0.2) * (1.0 - s) + balanced * s;
            let now = prof.render_balanced(c);
            assert!(now.distance(&last) < 0.01, "jump at {s}: {last:?} -> {now:?}");
            last = now;
        }
    }

    #[test]
    fn the_dcp_forward_matrix_keeps_every_camera_colour_inside_prophoto() {
        let ps = synthetic_target(camera_with_negative_blue_luminance());
        let (prof, _) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        let base = prof.dcp_forward_matrix.expect("the chart fit leaves ProPhoto, so a DCP base is fitted");
        let from_xyz = crate::color::prophoto_to_xyz().inverted_or_identity();
        let pp = from_xyz * base;
        for r in 0..3 {
            for c in 0..3 {
                assert!(pp[r][c] > -1.0e-3, "primary {c} leaves ProPhoto: {pp:?}");
            }
        }
        assert!((base * Vec3::ONE).distance(&crate::color::D50) < 1.0e-12);
        let row = base.row(1);
        assert!([row[0], row[1], row[2]].iter().all(|v| *v >= MIN_CHANNEL_LUMINANCE - 1.0e-9), "{row:?}");
        for cam in [Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0), Vec3::new(0.9, 0.8, 0.0)] {
            let rgb = from_xyz * (base * cam);
            assert!(rgb.min() > -1.0e-3, "{cam:?} -> {rgb:?}");
        }
        let (plain, _) = fit(&ps, &FitOptions { make_lut: false, ..Default::default() }, &mut |_| {}).unwrap();
        assert!(plain.dcp_forward_matrix.is_none());
    }

    #[test]
    fn the_colour_matrix_for_the_forward_matrix_is_the_profiles_own() {
        let ps = synthetic_target(camera_with_negative_blue_luminance());
        let (prof, _) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        let derived = prof.color_matrix_for(&prof.forward_matrix).unwrap();
        for r in 0..3 {
            for c in 0..3 {
                assert!((derived[r][c] - prof.color_matrix[r][c]).abs() < 1.0e-12);
            }
        }
        let base = prof.dcp_forward_matrix.unwrap();
        let n = prof.color_matrix_for(&base).unwrap() * prof.illuminant_white_point;
        assert!((n / n.max()).distance(&prof.white_balance) < 1.0e-9, "{n:?}");
    }

    #[test]
    fn the_natural_rendering_keeps_the_cameras_lightness_and_the_charts_colour() {
        let mut ps = synthetic_target(camera());
        for p in &mut ps.patches {
            let lab = xyz_to_lab(p.xyz, crate::color::D50);
            let chroma = (lab[1] * lab[1] + lab[2] * lab[2]).sqrt();
            let lighter = lab_to_xyz(lab + Vec3::new(chroma * 0.06, 0.0, 0.0), crate::color::D50);
            p.cam = camera().inverted().unwrap() * lighter;
        }
        let accurate = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap().0;
        let natural_options = FitOptions { lut: LutFitOptions { chart_lightness: NATURAL, ..LutFitOptions::default() }, ..FitOptions::default() };
        let natural = fit(&ps, &natural_options, &mut |_| {}).unwrap().0;
        let mut accurate_lift = 0.0;
        let mut natural_lift = 0.0;
        for (i, (cam, reference)) in natural.camera_rgb.iter().zip(natural.reference_xyz.iter()).enumerate() {
            let r = xyz_to_lab(*reference, crate::color::D50);
            let a = xyz_to_lab(accurate.render(*cam), crate::color::D50);
            let n = xyz_to_lab(natural.render(*cam), crate::color::D50);
            let m = xyz_to_lab(natural.forward_matrix * (*cam / natural.white_balance) * natural.exposure, crate::color::D50);
            accurate_lift += a[0] - r[0];
            natural_lift += n[0] - r[0];
            assert!((n[0] - m[0]).abs() < 0.6, "patch {i}: L* {} vs the matrix's {}", n[0], m[0]);
            assert!((n[1] - r[1]).abs() < 1.0 && (n[2] - r[2]).abs() < 1.0, "patch {i}: {n:?} vs {r:?}");
        }
        let count = natural.camera_rgb.len() as f64;
        assert!(accurate_lift / count < 0.2, "accurate lifts by {}", accurate_lift / count);
        assert!(natural_lift / count > 1.0, "natural lifts by only {}", natural_lift / count);
        let grey = natural.white_balance * 0.2;
        let de = ciede2000(natural.render(grey), accurate.render(grey), crate::color::D50);
        assert!(de < 0.05, "greys differ by {de} DE");
    }

    #[test]
    fn the_blend_weight_runs_smoothly_from_floored_to_free() {
        assert_eq!(free_weight(0.5, 1.0), 0.0);
        assert_eq!(free_weight(BLEND_FROM, 1.0), 0.0);
        assert_eq!(free_weight(BLEND_TO, 1.0), 1.0);
        assert_eq!(free_weight(1.4, 1.0), 1.0);
        assert_eq!(free_weight(-0.3, 1.0), 0.0);
        assert_eq!(free_weight(0.5, 0.0), 0.0);
        let mid = free_weight((BLEND_FROM + BLEND_TO) / 2.0, 1.0);
        assert!((mid - 0.5).abs() < 1.0e-12);
        assert!((free_weight(0.8, 1.0) - free_weight(0.08, 0.1)).abs() < 1.0e-12);
    }

    #[test]
    fn both_dng_paths_agree_at_the_calibration_white() {
        let ps = synthetic_target(camera());
        let (prof, _) = fit(&ps, &FitOptions { make_lut: false, ..Default::default() }, &mut |_| {}).unwrap();
        for cam in &prof.camera_rgb {
            let a = prof.render(*cam);
            let b = prof.render_matrix_only(*cam);
            assert!(a.distance(&b) < 1e-9, "{a:?} vs {b:?}");
        }
    }

    #[test]
    fn a_different_illuminant_derives_its_own_colour_matrix() {
        let mut ps = synthetic_target(camera());
        let d55 = illuminants::white_point_by_name("1931_2", "D55").unwrap();
        let to_d55 = bradford_map_white(crate::color::D50, d55);
        for p in &mut ps.patches {
            p.xyz = to_d55 * p.xyz;
            p.cam = camera().inverted().unwrap() * p.xyz;
        }
        let opts = FitOptions { illuminant_name: Some("D55".into()), ..Default::default() };
        let (prof, report) = fit(&ps, &opts, &mut |_| {}).unwrap();
        assert_eq!(prof.illuminant_name, "D55");
        assert!(report.matrix_mean_de < 0.05, "{}", report.matrix_mean_de);
        let n = prof.color_matrix * d55;
        assert!((n / n.max()).distance(&prof.white_balance) < 1e-6, "{n:?}");
    }

    #[test]
    fn the_correction_table_absorbs_a_systematic_error() {
        let mut ps = synthetic_target(camera());
        for p in &mut ps.patches {
            let lab = xyz_to_lab(p.xyz, crate::color::D50);
            let chroma = (lab[1] * lab[1] + lab[2] * lab[2]).sqrt();
            let lighter = lab_to_xyz(lab + Vec3::new(chroma * 0.06, 0.0, 0.0), crate::color::D50);
            p.cam = camera().inverted().unwrap() * lighter;
        }
        let (prof, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        assert!(prof.has_lut);
        assert!(report.lut_mean_de < report.matrix_mean_de * 0.6, "table {} vs matrix {}", report.lut_mean_de, report.matrix_mean_de);
        let grey = prof.render(prof.white_balance * 0.3);
        let lab = xyz_to_lab(grey, crate::color::D50);
        assert!(lab[1].abs() < 0.05 && lab[2].abs() < 0.05, "{lab:?}");
    }

    #[test]
    fn render_matches_the_reported_errors() {
        let ps = synthetic_target(camera());
        let (prof, _) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        for (i, cam) in prof.camera_rgb.iter().enumerate() {
            let de = ciede2000(prof.reference_xyz[i], prof.render(*cam), crate::color::D50);
            assert!((de - prof.lut_patch_errors[i]).abs() < 1e-9, "patch {i}");
        }
    }

    #[test]
    fn a_clipped_patch_is_left_out() {
        let mut ps = synthetic_target(camera());
        let peak = ps.patches.iter().map(|p| p.cam.max()).fold(0.0f64, f64::max);
        for p in &mut ps.patches {
            p.cam = p.cam / peak;
        }
        let (_, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        assert_eq!(report.patches_clipped, 1, "{:?}", report.notes);
        assert_eq!(report.patches_used, ps.len() - 1);
    }

    /// [`synthetic_target`] as a photo's reader gives it: fractions of the white level, the brightest patch at `peak`.
    fn photographed(peak: f64) -> PatchSet {
        let mut ps = synthetic_target(camera());
        let max = ps.patches.iter().map(|p| p.cam.max()).fold(0.0f64, f64::max);
        for p in &mut ps.patches {
            p.cam = p.cam * (peak / max);
            p.clipped = p.cam.max() >= CLIP_LEVEL;
        }
        ps.white_level_fractions = true;
        ps
    }

    fn assert_same_fit(a: &Profile, b: &Profile) {
        assert_eq!(a.forward_matrix, b.forward_matrix);
        assert_eq!(a.color_matrix, b.color_matrix);
        assert_eq!(a.white_balance, b.white_balance);
        assert_eq!(a.exposure, b.exposure);
        for cam in &b.camera_rgb {
            assert!(a.render(*cam).distance(&b.render(*cam)) < 1e-9, "{cam:?}");
        }
    }

    #[test]
    fn a_patch_reading_above_the_white_level_is_left_out_and_changes_nothing_else() {
        let ps = photographed(1.08);
        let blown: Vec<String> = ps.patches.iter().filter(|p| p.clipped).map(|p| p.id.clone()).collect();
        assert_eq!(blown, vec!["N0"], "only the white is blown");
        let (with, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        assert_eq!(report.clipped_ids, blown);
        assert_eq!((report.patches_clipped, report.patches_used), (1, ps.len() - 1));
        let mut without = ps.clone();
        without.patches.retain(|p| !p.clipped);
        let (without, rest) = fit(&without, &FitOptions::default(), &mut |_| {}).unwrap();
        assert_same_fit(&with, &without);
        assert_eq!(report.neutral_ids, rest.neutral_ids);
        assert!((report.lut_mean_de - rest.lut_mean_de).abs() < 1e-9);
    }

    #[test]
    fn a_chart_without_blown_patches_fits_as_it_did() {
        let ps = photographed(0.9);
        let (now, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        assert_eq!((report.patches_clipped, report.patches_used), (0, ps.len()));
        // (the rule for unscaled values is the one every chart had before)
        let (before, _) = fit(&PatchSet { white_level_fractions: false, ..ps }, &FitOptions::default(), &mut |_| {}).unwrap();
        assert_same_fit(&now, &before);
    }

    #[test]
    fn unscaled_values_above_one_keep_every_patch() {
        let ps = PatchSet { white_level_fractions: false, ..photographed(95.0) };
        let (_, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        assert_eq!((report.patches_clipped, report.patches_used), (0, ps.len()));
    }

    #[test]
    fn fewer_than_six_patches_in_use_is_an_error_however_they_went_out_of_use() {
        let ps = photographed(0.9);
        for (used, fits) in [(5, false), (6, true)] {
            // weighted out: none of them is blown
            let mut opts = FitOptions { make_lut: false, ..Default::default() };
            opts.weights.patch_weight = (0..ps.len()).map(|i| if i < used { 1.0 } else { 0.0 }).collect();
            let got = fit(&ps, &opts, &mut |_| {});
            match got {
                Ok((_, report)) => assert!(fits && report.patches_used == used, "{used}: {}", report.patches_used),
                Err(e) => assert!(!fits && e.to_string().contains("patches"), "{used}: {e}"),
            }
        }
    }

    #[test]
    fn a_singular_forward_matrix_gives_no_colour_matrix() {
        let (prof, _) = fit(&photographed(0.9), &FitOptions { make_lut: false, ..Default::default() }, &mut |_| {}).unwrap();
        let again = prof.color_matrix_for(&prof.forward_matrix).expect("the fit's own");
        assert!(again.v.iter().flatten().zip(prof.color_matrix.v.iter().flatten()).all(|(a, b)| (a - b).abs() < 1e-9));
        assert_eq!(prof.color_matrix_for(&Mat3::from_rows([1.0, 1.0, 1.0], [1.0, 1.0, 1.0], [1.0, 1.0, 1.0])), None);
    }

    #[test]
    fn the_white_balance_never_comes_from_a_blown_patch() {
        // no mid grey left: the fallback picks among the patches in use
        let mut ps = photographed(1.08);
        ps.patches.retain(|p| !["N1", "N2", "N3", "N4"].contains(&p.id.as_str()));
        let (_, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        assert_ne!(report.neutral_ids, vec!["N0"]);
        assert_eq!(report.neutral_ids.len(), 1);
    }

    #[test]
    fn a_chart_blown_almost_everywhere_is_an_error_that_says_what_to_do() {
        let mut ps = photographed(1.0);
        for p in ps.patches.iter_mut().skip(5) {
            p.clipped = true;
        }
        let e = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap_err().to_string();
        assert!(e.contains("one stop darker"), "{e}");
        for p in &mut ps.patches {
            p.clipped = true;
        }
        assert!(fit(&ps, &FitOptions::default(), &mut |_| {}).is_err());
    }

    #[test]
    fn the_neutral_comes_from_the_mid_greys() {
        let ps = synthetic_target(camera());
        let (_, report) = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap();
        assert_eq!(report.neutral_ids, vec!["N1", "N2", "N3", "N4"]);
    }

    #[test]
    fn empty_target_is_rejected() {
        let ps = PatchSet::new();
        let e = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap_err();
        assert!(matches!(e, ProfileError::Fit(_) | ProfileError::Target(_)), "{e}");
        {
            let mut ps = synthetic_target(camera());
            ps.illuminant_name = "NorthLight".into();
            let e = fit(&ps, &FitOptions::default(), &mut |_| {}).unwrap_err();
            assert!(matches!(e, ProfileError::Color(ColorError::UnknownIlluminant(_))));
        }
    }

    #[test]
    fn working_primaries_are_a_triangle_in_uv() {
        for v in working_gamut_primaries_uv() {
            assert!(v[0] > 0.0 && v[0] < 1.0, "{v:?}");
            assert!(v[1] > 0.0 && v[1] < 1.0, "{v:?}");
        }
    }
}
