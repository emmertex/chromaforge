//! Camera profiling from a ColorChecker raw frame to DCP (`lcc_raw::dcp::Dcp`).
//! Provenance: RADcamProfiles engine (MIT OR Apache-2.0, © RAD Films - Roman Alurkoff). See `NOTICE` and `assets/ATTRIBUTION.md`.
//! Pipeline: `find_chart`/`refine` -> `reference::measure_rotated` -> `uneven::even_out` -> `profile::fit` -> `dcp::build`.
#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
// The numerics below are a port: keep their long-hand style.
// (`!(x > 0.0)` is deliberate: it is also true for NaN.)
#![allow(clippy::neg_cmp_op_on_partial_ord, clippy::explicit_counter_loop)]

pub mod align;
pub mod color;
mod data;
pub mod dcp;
pub mod detect;
pub mod evaluate;
pub mod frame;
pub mod illuminants;
pub mod jpeg_look;
pub mod linalg;
pub mod lut;
pub mod matopt;
pub mod observer;
pub mod profile;
pub mod reference;
pub mod simplex;
pub mod spectrum;
pub mod synthetic;
pub mod target;
pub mod uneven;

pub use frame::RawFrame;
pub use linalg::{Mat3, Vec3};
pub use reference::ChartCorners;

use lcc_raw::dcp::Dcp;

pub const GENERATOR: &str = "the app camera profiling (RADcamProfiles engine)";

/// Fraction of each patch cell sampled (margin against misplacement).
pub const SAMPLE_FRACTION: f64 = 0.6;

pub const ILLUMINANTS: &[&str] = &["D50", "D55", "D65", "D75", "A"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CamprofError {
    NoChart(String),
    Options(String),
    Fit(String),
}

impl core::fmt::Display for CamprofError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NoChart(m) | Self::Options(m) | Self::Fit(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for CamprofError {}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Located {
    /// Outer grid corners in frame pixels, screen order (TL, TR, BR, BL).
    pub corners: ChartCorners,
    /// Quarter turns 0..3 (A01 at TL, TR, BR, BL).
    pub turns: u8,
    /// Colour pattern match score (-1..1).
    pub score: Option<f64>,
    pub chart: &'static reference::Chart,
}

pub fn chart() -> &'static reference::Chart {
    &reference::COLORCHECKER_CLASSIC
}

pub fn find_chart(frame: &RawFrame) -> Option<Located> {
    reference::CHARTS
        .iter()
        .filter_map(|chart| detect::find_by_pattern(frame, chart).map(|found| (found, *chart)))
        .max_by(|a, b| a.0.score.total_cmp(&b.0.score))
        .map(|(found, chart)| Located { corners: found.corners, turns: found.quarter_turns % 4, score: Some(found.score), chart })
}

/// Snap hand-placed corners onto the chart, keeping the grid's shape as placed (preserves `turns`). `None` when
/// the chart is not within a patch of them ([`align::align`]).
pub fn refine(frame: &RawFrame, chart: &'static reference::Chart, corners: &ChartCorners, turns: u8) -> Option<Located> {
    if !corners.is_usable() {
        return None;
    }
    let placement = align::align(frame, chart, corners, SAMPLE_FRACTION)?;
    Some(Located { corners: placement.corners, turns: turns % 4, score: None, chart })
}

/// Best quarter turn (0..3) by matrix fit inside `corners`.
pub fn orient(frame: &RawFrame, chart: &reference::Chart, corners: &ChartCorners) -> u8 {
    let start = corners.plausible_turns(chart)[0];
    let placement = align::Placement { corners: *corners, quarter_turns: start, variation: f64::NAN };
    align::resolve_orientation(frame, chart, &placement, &profile::FitOptions::default(), SAMPLE_FRACTION).placement.quarter_turns % 4
}

#[derive(Clone, Debug, PartialEq)]
pub struct BuildOptions {
    pub illuminant: String,
    /// True: photographic (preserves camera lightness); false: reproduction (exact chart lightness).
    pub natural: bool,
    /// Fit HueSatMap on top of matrix.
    pub correction_table: bool,
    pub camera_model: String,
    pub name: String,
    /// Divide falloff and subtract glare; kept only if grey ramp becomes more linear.
    pub even_light: bool,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self { illuminant: "D55".into(), natural: true, correction_table: true, camera_model: String::new(), name: String::new(), even_light: true }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PatchReport {
    pub id: String,
    pub name: String,
    /// CIEDE2000 (full profile).
    pub delta_e: f64,
    /// CIEDE2000 (matrix only).
    pub matrix_delta_e: f64,
    /// CIELAB D50.
    pub reference_lab: [f64; 3],
    /// CIELAB D50.
    pub rendered_lab: [f64; 3],
    /// Too bright to read: not in the fit, nor in the mean and largest ΔE.
    pub left_out: bool,
}

#[derive(Clone, Debug)]
pub struct Built {
    pub dcp: Dcp,
    pub located: Located,
    pub mean_delta_e: f64,
    pub max_delta_e: f64,
    pub matrix_mean_delta_e: f64,
    pub patches_read: usize,
    pub patches_used: usize,
    /// Patches too bright to read, left out of the fit and of the ΔE figures.
    pub patches_clipped: usize,
    pub neutral_ids: Vec<String>,
    pub patches: Vec<PatchReport>,
    pub notes: Vec<String>,
    pub illuminant: String,
    /// Camera signal for neutral under `illuminant` (max channel = 1).
    pub neutral: [f64; 3],
}

pub fn build(frame: &RawFrame, located: &Located, opts: &BuildOptions) -> Result<Built, CamprofError> {
    let chart = located.chart;
    if !located.corners.is_usable() {
        return Err(CamprofError::NoChart("the chart corners don't make a usable grid".into()));
    }
    let given = opts.illuminant.trim();
    let Some(illuminant) = canonical_illuminant(given) else {
        return Err(CamprofError::Options(format!("unknown illuminant `{given}` (one of {})", ILLUMINANTS.join(", "))));
    };
    let illuminant = illuminant.to_string();
    if opts.camera_model.trim().is_empty() {
        return Err(CamprofError::Options("the camera's name (UniqueCameraModel) is empty".into()));
    }
    if opts.camera_model.chars().any(char::is_control) {
        return Err(CamprofError::Options("the camera's name (UniqueCameraModel) has control characters".into()));
    }
    let white = illuminants::white_point_by_name("1931_2", &illuminant).map_err(|e| CamprofError::Options(e.to_string()))?;
    let turns = located.turns % 4;
    if located.corners.contradicts_turns(chart, turns) {
        return Err(CamprofError::NoChart("the grid lies the other way round from the chart: turn it a quarter turn".into()));
    }
    let mut measurement = reference::measure_rotated(frame, chart, &located.corners, SAMPLE_FRACTION, turns);
    if measurement.sample_counts.contains(&0) {
        return Err(CamprofError::NoChart("part of the chart grid lies outside the picture".into()));
    }
    let light_notes =
        if opts.even_light { uneven::even_out(frame, &located.corners, chart.layout.turned(turns), &mut measurement).describe() } else { Vec::new() };
    let patch_set = measurement.to_patch_set(white);
    let fit_options = profile::FitOptions {
        illuminant_name: Some(illuminant.clone()),
        camera_name: Some(opts.camera_model.trim().to_string()),
        make_lut: opts.correction_table,
        lut: profile::LutFitOptions { chart_lightness: if opts.natural { profile::NATURAL } else { profile::ACCURATE }, ..Default::default() },
        ..profile::FitOptions::default()
    };
    let (prof, report) = profile::fit(&patch_set, &fit_options, &mut |_| {}).map_err(|e| CamprofError::Fit(e.to_string()))?;
    let name = if opts.name.trim().is_empty() {
        default_name(opts.camera_model.trim(), &illuminant, opts.natural, "")
    } else {
        opts.name.trim().to_string()
    };
    let dcp = dcp::build(&prof, opts.camera_model.trim(), &name).map_err(|e| CamprofError::Fit(e.to_string()))?;

    let d50 = color::D50;
    let mut patches = Vec::with_capacity(prof.patch_ids.len());
    for (i, id) in prof.patch_ids.iter().enumerate() {
        let (Some(reference), Some(cam)) = (prof.reference_xyz.get(i), prof.camera_rgb.get(i)) else { continue };
        let rendered = prof.render(*cam);
        let name = chart.patches.iter().find(|p| p.id == id.as_str()).map(|p| p.name.to_string()).unwrap_or_else(|| id.clone());
        let lab = |xyz: Vec3| {
            let l = color::xyz_to_lab(xyz, d50);
            [l[0], l[1], l[2]]
        };
        patches.push(PatchReport {
            id: id.clone(),
            name,
            delta_e: prof.lut_patch_errors.get(i).copied().unwrap_or(f64::NAN),
            matrix_delta_e: prof.matrix_patch_errors.get(i).copied().unwrap_or(f64::NAN),
            reference_lab: lab(*reference),
            rendered_lab: lab(rendered),
            left_out: report.clipped_ids.contains(id),
        });
    }
    let errors: Vec<f64> = patches.iter().filter(|p| !p.left_out).map(|p| p.delta_e).filter(|d| d.is_finite()).collect();
    let max_delta_e = errors.iter().copied().fold(0.0, f64::max);
    let mean_delta_e = if errors.is_empty() { report.lut_mean_de } else { errors.iter().sum::<f64>() / errors.len() as f64 };
    Ok(Built {
        dcp,
        located: Located { turns, ..*located },
        mean_delta_e,
        max_delta_e,
        matrix_mean_delta_e: report.matrix_mean_de,
        patches_read: report.patches_read,
        patches_used: report.patches_used,
        patches_clipped: report.patches_clipped,
        neutral_ids: report.neutral_ids,
        patches,
        notes: light_notes.into_iter().chain(report.notes).collect(),
        illuminant,
        neutral: [prof.white_balance[0], prof.white_balance[1], prof.white_balance[2]],
    })
}

/// The one of [`ILLUMINANTS`] that `name` names (any case; `StdA` is `A`), else `None`.
pub fn canonical_illuminant(name: &str) -> Option<&'static str> {
    let light = illuminants::ExifLightSource::from_name(name)?;
    let short = match light {
        illuminants::ExifLightSource::StandardLightA => "A",
        other => other.name(),
    };
    ILLUMINANTS.iter().copied().find(|i| *i == short)
}

/// How a light reads in a profile's name: `Tungsten` for A, `Daylight` for D55, else the name itself.
pub fn light_code(illuminant: &str) -> &str {
    match canonical_illuminant(illuminant) {
        Some("A") => "Tungsten",
        Some("D55") => "Daylight",
        _ => illuminant.trim(),
    }
}

/// Format: `<camera> · <light(s)> · <Photo | Repro> [· <date>]`.
pub fn default_name(camera_model: &str, lights: &str, photographic: bool, date: &str) -> String {
    let lights = lights.split('+').map(light_code).collect::<Vec<_>>().join(" + ");
    let mut parts = vec![camera_model.trim().to_string(), lights, if photographic { "Photo".into() } else { "Repro".into() }];
    if !date.trim().is_empty() {
        parts.push(date.trim().to_string());
    }
    parts.retain(|p| !p.is_empty());
    parts.join(" · ")
}

/// Sanitized filename stem (ASCII alphanumeric/`-`/`_`, max 100 chars, non-empty, non-reserved).
pub fn file_stem(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '-' {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let mut out: String = out.trim_matches(|c| c == '_' || c == '-').chars().take(100).collect();
    while out.ends_with('_') || out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        out = "Camera_Profile".into();
    }
    const RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5",
        "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&out.to_ascii_uppercase().as_str()) {
        out.insert(0, '_');
    }
    out
}

/// Colour temperature (K) of one of [`ILLUMINANTS`], as the renderer has it for the DCP's `CalibrationIlluminant`.
pub fn illuminant_cct(name: &str) -> Option<f64> {
    let light = illuminants::ExifLightSource::from_name(canonical_illuminant(name)?)?;
    lcc_raw::color::illuminant_temperature(u16::from(light.tag()))
}

/// Nearest [`ILLUMINANTS`] entry to `cct` in mired.
pub fn nearest_illuminant(cct: f64) -> &'static str {
    if !cct.is_finite() || cct <= 0.0 {
        return "D55";
    }
    let off = |name: &str| (1.0e6 / illuminant_cct(name).unwrap_or(5503.0) - 1.0e6 / cct).abs();
    ILLUMINANTS.iter().copied().min_by(|a, b| off(a).total_cmp(&off(b))).unwrap_or("D55")
}

/// Minimum mired separation (10^6 / K) required for dual-illuminant profiles.
pub const MIN_MIRED_APART: f64 = 25.0;

#[derive(Clone, Copy, Debug)]
pub struct Shot<'a> {
    pub frame: &'a RawFrame,
    pub located: Located,
    pub illuminant: &'a str,
}

/// Dual-illuminant profile; `calibrations` ordered low-CCT first.
#[derive(Clone, Debug)]
pub struct BuiltDual {
    pub dcp: Dcp,
    pub calibrations: [Built; 2],
    /// Which of the two shots each of `calibrations` came from (0: the first one given).
    pub source: [usize; 2],
}

/// Build a dual-illuminant profile from two shots >= `MIN_MIRED_APART` apart.
pub fn build_dual(a: &Shot<'_>, b: &Shot<'_>, opts: &BuildOptions) -> Result<BuiltDual, CamprofError> {
    let (Some(ta), Some(tb)) = (illuminant_cct(a.illuminant), illuminant_cct(b.illuminant)) else {
        return Err(CamprofError::Options(format!("unknown illuminant (one of {})", ILLUMINANTS.join(", "))));
    };
    let apart = (1.0e6 / ta - 1.0e6 / tb).abs();
    if apart < MIN_MIRED_APART {
        return Err(CamprofError::Options(format!(
            "the two chart photos are under effectively the same light ({} and {}, {apart:.0} mired apart; at least {MIN_MIRED_APART:.0} needed): set the second to another light, such as Tungsten (A)",
            light_code(a.illuminant),
            light_code(b.illuminant)
        )));
    }
    let one = |shot: &Shot<'_>| build(shot.frame, &shot.located, &BuildOptions { illuminant: shot.illuminant.to_string(), ..opts.clone() });
    let (first, second) = (one(a)?, one(b)?);
    // the camera itself must have seen two different lights, whatever they were declared as
    let ratio = |n: &[f64; 3]| [n[0] / n[1].max(1e-9), n[2] / n[1].max(1e-9)];
    let (ra, rb) = (ratio(&first.neutral), ratio(&second.neutral));
    if (0..2).all(|i| (ra[i] / rb[i].max(1e-9) - 1.0).abs() < 0.03) {
        return Err(CamprofError::Options(
            "the greys of the two chart photos read the same to the camera: they were taken under the same light, whatever it is called".into(),
        ));
    }
    let (low, high, source) = if ta <= tb { (first, second, [0, 1]) } else { (second, first, [1, 0]) };
    let name = if opts.name.trim().is_empty() {
        default_name(opts.camera_model.trim(), &format!("{} + {}", low.illuminant, high.illuminant), opts.natural, "")
    } else {
        opts.name.trim().to_string()
    };
    let (c1, c2) = (&low.dcp.color, &high.dcp.color);
    let identity = |like: &lcc_raw::profile::HsvTable| lcc_raw::profile::HsvTable { data: vec![[0.0, 1.0, 1.0]; like.data.len()], ..like.clone() };
    // the two maps share their grid and encoding, so the renderer can blend them; a light whose fit
    // left no table gets an identity map of the same shape
    let maps = match (&c1.profile.hue_sat_map[0], &c2.profile.hue_sat_map[0]) {
        (Some(m1), Some(m2)) => [Some(m1.clone()), Some(m2.clone())],
        (Some(m1), None) => [Some(m1.clone()), Some(identity(m1))],
        (None, Some(m2)) => [Some(identity(m2)), Some(m2.clone())],
        (None, None) => [None, None],
    };
    let mut color = c1.clone();
    color.illuminant = [c1.illuminant[0], c2.illuminant[0]];
    color.color_matrix = [c1.color_matrix[0], c2.color_matrix[0]];
    color.forward_matrix = [c1.forward_matrix[0], c2.forward_matrix[0]];
    color.profile.hue_sat_map = maps;
    let dcp = Dcp { name, model: low.dcp.model.clone(), color, copyright: String::new() };
    Ok(BuiltDual { dcp, calibrations: [low, high], source })
}

/// `UniqueCameraModel` string: `model` if it starts with `make`'s first word, else `<TitleCase(make[0])> <model>`.
pub fn camera_name(make: &str, model: &str) -> String {
    let (make, model) = (make.trim(), model.trim());
    if make.is_empty() {
        return model.to_string();
    }
    let first_word = make.split_whitespace().next().unwrap_or(make);
    if model.to_ascii_lowercase().starts_with(&first_word.to_ascii_lowercase()) {
        return model.to_string();
    }
    let mut maker = String::new();
    for (i, c) in first_word.chars().enumerate() {
        if i == 0 {
            maker.extend(c.to_uppercase());
        } else {
            maker.extend(c.to_lowercase());
        }
    }
    if model.is_empty() { maker } else { format!("{maker} {model}") }
}

#[cfg(test)]
mod tests {
    #[test]
    fn camera_names_follow_the_makers_spelling() {
        assert_eq!(super::camera_name("SONY", "ILCE-9"), "Sony ILCE-9");
        assert_eq!(super::camera_name("Canon", "Canon EOS R5 C"), "Canon EOS R5 C");
        assert_eq!(super::camera_name("NIKON CORPORATION", "NIKON Z 8"), "NIKON Z 8");
        assert_eq!(super::camera_name("", " X100V "), "X100V");
        assert_eq!(super::camera_name("FUJIFILM", ""), "Fujifilm");
    }

    #[test]
    fn default_names_and_file_names() {
        use super::{default_name, file_stem};
        let single = default_name("Canon EOS R5 C 71", "D55", true, "2026-10-13");
        assert_eq!(single, "Canon EOS R5 C 71 · Daylight · Photo · 2026-10-13");
        assert_eq!(file_stem(&single), "Canon_EOS_R5_C_71_Daylight_Photo_2026-10-13");
        let dual = default_name("Sony ILCE-9 SA", "A + D55", false, "2026-10-13");
        assert_eq!(dual, "Sony ILCE-9 SA · Tungsten + Daylight · Repro · 2026-10-13");
        assert_eq!(file_stem(&dual), "Sony_ILCE-9_SA_Tungsten_Daylight_Repro_2026-10-13");
        assert_eq!(default_name("X", "A + D65", true, ""), "X · Tungsten + D65 · Photo");
        assert_eq!(default_name("X", "D65", true, ""), "X · D65 · Photo");
        // awkward camera names
        assert_eq!(file_stem("NIKON Z 8/9: \"pro\" <cam>*?|"), "NIKON_Z_8_9_pro_cam");
        assert_eq!(file_stem("Leica M11 Monochrom · D55 · HSL"), "Leica_M11_Monochrom_D55_HSL");
        assert_eq!(file_stem("Пентакс К-1 · D55"), "1_D55");
        assert_eq!(file_stem("··· ..."), "Camera_Profile");
        assert_eq!(file_stem("con"), "_con");
        assert_eq!(file_stem(&"x".repeat(500)).len(), 100);
    }
}
