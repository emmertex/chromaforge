//! Interchange: camera-raw-settings (`crs:`) develop fields from XMP → our develop settings.
//!
//! Other raw developers store their edits as `crs:` properties in XMP sidecars, in DNG-embedded
//! XMP and in XMP preset files. This module maps the commonly used, documented-by-observation
//! fields to a *partial* [`DevelopSettings`](lcc_develop::DevelopSettings) JSON object
//! (only the fields present in the packet), which is then merged like a preset. Our pipeline is
//! not theirs, so the result is a best-effort approximation of the look, not a pixel match.
//! The full table is in `docs/xmp-interop.md`.
//!
//! Implemented from the public XMP specification (ISO 16684-1) and black-box observation of what
//! each field means; no third-party code or preset content was used.

use std::collections::BTreeMap;

use lcc_develop::{MIXER_BANDS, Preset};
use serde_json::{Map, Value, json};

/// Properties keyed `prefix:name` (as produced by [`lcc_meta::parse_xmp`]).
pub type Props = BTreeMap<String, Vec<String>>;

/// What the mapped settings will develop. It decides how a `crs:` white balance is read: a raw
/// with a Kelvin scale (colour matrices in the file, or measured for its camera) takes `Temperature`
/// as Kelvin; everything developed relative to its as-shot look (rendered files, and raws without
/// matrices anywhere, [`lcc_catalog::relative_wb_camera`]) needs a shift from the other app's
/// as-shot white instead, because on that scale 6500 K / 0 means *as shot* (issue #510).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A preset: raw or rendered unknown. Absolute Kelvin first, else the relative scale.
    Any,
    /// A rendered photo (or a raw shown from its embedded preview): `Incremental*` fields on our
    /// relative scale.
    Rendered,
    /// A raw developed with an absolute white balance (DNG and other files with matrices, and raws
    /// whose camera has measured matrices): Kelvin as written.
    RawAbsolute,
    /// A raw developed relative to its as-shot look ([`lcc_catalog::Photo::relative_wb`]).
    RawRelative,
}

impl Target {
    /// The target for a file of this media kind and format (its extension or Lightroom's
    /// `fileFormat` name) shot on `camera` (Exif make and model as the catalog keeps them, or
    /// empty when unknown); `preview_only` for a raw that can't be decoded yet.
    pub fn for_file(kind: lcc_catalog::MediaKind, format: &str, preview_only: bool, camera: &str) -> Target {
        Target::for_file_as(kind, format, preview_only, camera, "")
    }
    /// [`Target::for_file`] for a photo whose camera-profile choice (`profile.camera`) is `choice`: the choice decides
    /// whether the raw is developed in Kelvin or relative to its as-shot look ([`lcc_catalog::relative_wb_camera_as`]).
    pub fn for_file_as(kind: lcc_catalog::MediaKind, format: &str, preview_only: bool, camera: &str, choice: &str) -> Target {
        if kind != lcc_catalog::MediaKind::Raw || preview_only {
            Target::Rendered
        } else if lcc_catalog::relative_wb_camera_as(format, camera, choice) {
            Target::RawRelative
        } else {
            Target::RawAbsolute
        }
    }
    /// The target for a photo in the catalog.
    pub fn for_photo(p: &lcc_catalog::Photo) -> Target {
        Target::for_file(p.kind, &p.format, p.preview_only.is_some(), &p.meta.camera)
    }
    /// The target for a photo in the catalog once its camera-profile choice is `choice`.
    pub fn for_photo_as(p: &lcc_catalog::Photo, choice: &str) -> Target {
        Target::for_file_as(p.kind, &p.format, p.preview_only.is_some(), &p.meta.camera, choice)
    }
}

/// Band names as they appear in `crs:` field names, in our mixer order.
const CRS_BANDS: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"];

/// `crs:` fields that describe the packet rather than an adjustment.
const NON_ADJUSTMENT: &[&str] = &[
    "crs:Version",
    "crs:ProcessVersion",
    "crs:Name",
    "crs:ShortName",
    "crs:Group",
    "crs:UUID",
    "crs:PresetType",
    "crs:SupportsAmount",
    "crs:SupportsColor",
    "crs:SupportsMonochrome",
    "crs:SupportsHighDynamicRange",
    "crs:SupportsNormalDynamicRange",
    "crs:SupportsSceneReferred",
    "crs:SupportsOutputReferred",
    "crs:CameraModelRestriction",
    "crs:Copyright",
    "crs:ContactInfo",
    "crs:HasSettings",
    "crs:AlreadyApplied",
    "crs:RawFileName",
    "crs:HasCrop",
    // preset/library bookkeeping and tool options that don't change the rendering
    "crs:Cluster",
    "crs:SupportsAmount2",
    "crs:RequiresRGBTables",
    "crs:SortName",
    "crs:Description",
    "crs:CropConstrainToWarp",
    "crs:CropConstrainToUnitSquare",
    "crs:CameraProfileDigest",
    "crs:LensProfileDigest",
    "crs:CompatibleVersion",
    "crs:OverrideLookVignette",
    // the file's as-shot white, recorded next to the edit (ours comes from the file itself)
    "crs:AsShotTemperature",
    "crs:AsShotTint",
    // which Lightroom version may read the edit, and checksums of the profiles it names
    "crs:CompatibleVersion",
    "crs:CameraProfileDigest",
    "crs:LensProfileDigest",
    // the lens profile Lightroom picked: ours is the file's own, only `LensProfileEnable` carries over
    "crs:LensProfileName",
    "crs:LensProfileFilename",
    "crs:LensProfileIsEmbedded",
    "crs:LensProfileSetup",
    // a crop tool option (keep the crop inside the photo), not the crop itself
    "crs:CropConstrainToUnitSquare",
];

/// True if the packet carries any `crs:` adjustment (not just bookkeeping fields).
pub fn has_adjustments(props: &Props) -> bool {
    if props.get("crs:AlreadyApplied").and_then(|v| v.first()).is_some_and(|s| s.eq_ignore_ascii_case("true")) {
        // The pixels already contain these settings (e.g. an exported/rendered file).
        return false;
    }
    props.keys().any(|k| k.starts_with("crs:") && !NON_ADJUSTMENT.contains(&k.split('/').next().unwrap_or(k)))
}

thread_local! {
    static READ: std::cell::RefCell<Option<std::collections::BTreeSet<String>>> = const { std::cell::RefCell::new(None) };
    /// Adjustments [`to_partial`] read but deliberately left out, for the report.
    static SKIPPED: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

fn note(k: &str) {
    READ.with(|r| {
        if let Some(s) = r.borrow_mut().as_mut() {
            s.insert(k.to_string());
        }
    });
}

fn skipped(what: &str) {
    SKIPPED.with(|r| {
        if let Some(s) = r.borrow_mut().as_mut() {
            s.push(what.to_string());
        }
    });
}

fn first<'a>(props: &'a Props, k: &str) -> Option<&'a str> {
    note(k);
    props.get(k).and_then(|v| v.first()).map(|s| s.trim()).filter(|s| !s.is_empty())
}

fn num(props: &Props, k: &str) -> Option<f64> {
    let s = first(props, k)?;
    let s = s.strip_prefix('+').unwrap_or(s);
    if let Some((n, d)) = s.split_once('/') {
        let (n, d) = (n.trim().parse::<f64>().ok()?, d.trim().parse::<f64>().ok()?);
        return (d != 0.0).then_some(n / d).filter(|v| v.is_finite());
    }
    s.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Lightroom's stored Upright matrix for `mode` (`crs:UprightTransform_<mode>`, 9 comma-separated numbers, row
/// major), scaled so its last entry is 1; `None` unless all 9 are finite and the matrix is invertible.
fn lrc_upright_matrix(props: &Props, mode: i64) -> Option<[f64; 9]> {
    let s = first(props, &format!("crs:UprightTransform_{mode}"))?;
    let v: Vec<f64> = s.split(',').map(|x| x.trim().parse::<f64>().ok().filter(|v| v.is_finite())).collect::<Option<_>>()?;
    let m: [f64; 9] = v.try_into().ok()?;
    let z = m[8];
    if z.abs() < 1e-12 {
        return None;
    }
    let m = m.map(|x| x / z);
    let h = lcc_geom::Homography(m);
    (h.inverse().is_some() && m.iter().all(|x| x.is_finite())).then_some(m)
}

fn boolean(props: &Props, k: &str) -> Option<bool> {
    first(props, k).map(|s| s.eq_ignore_ascii_case("true") || s == "1")
}

/// Insert `v` at the dotted `path` of a JSON object, creating intermediate objects.
fn put(out: &mut Value, path: &str, v: Value) {
    let mut cur = out;
    let mut parts = path.split('.').peekable();
    while let Some(p) = parts.next() {
        let Value::Object(m) = cur else { return };
        if parts.peek().is_none() {
            m.insert(p.to_string(), v);
            return;
        }
        cur = m.entry(p.to_string()).or_insert_with(|| Value::Object(Map::new()));
    }
}

/// Relative temperature (−100..100, used for rendered files) → Kelvin, matching the UI's scale
/// (a mired shift around 6500 K).
pub fn rel_to_kelvin(r: f64) -> f64 {
    1e6 / (1e6 / 6500.0 - r.clamp(-100.0, 100.0) * 0.8)
}

/// Parse a point curve stored as an `rdf:Seq` of `"x, y"` strings in 0..255.
fn curve(props: &Props, k: &str) -> Option<Value> {
    note(k);
    let items = props.get(k)?;
    let mut pts = Vec::new();
    for it in items {
        let (x, y) = it.split_once(',')?;
        // (`parse` reads "NaN" and "inf" too: a curve with such a point is not a curve)
        let (x, y) = (x.trim().parse::<f64>().ok().filter(|v| v.is_finite())?, y.trim().parse::<f64>().ok().filter(|v| v.is_finite())?);
        pts.push(json!({"x": (x / 255.0).clamp(0.0, 1.0), "y": (y / 255.0).clamp(0.0, 1.0)}));
    }
    if pts.len() < 2 {
        return None;
    }
    // A straight 0,0 → 255,255 line is the identity: store it as "no curve".
    let identity = pts.len() == 2 && items.iter().all(|it| it.split(',').map(|v| v.trim()).collect::<Vec<_>>().windows(2).all(|w| w[0] == w[1]));
    Some(if identity { json!([]) } else { Value::Array(pts) })
}

/// Map the `crs:` fields of an XMP packet to a partial develop-settings JSON object.
///
/// `target` decides how the white balance is read (see [`Target`]).
/// `crs:HDRMaxValue` above this is read as a linear peak ratio rather than stops.
const HDR_MAX_STOPS_READ: f64 = 6.0;

/// Whether settings carry the sliders of the 2012 process and later: the older ones are then ignored.
pub(crate) fn states_2012_sliders<V>(props: &std::collections::BTreeMap<String, V>) -> bool {
    props.keys().any(|k| k.ends_with("2012"))
}

pub fn to_partial(props: &Props, target: Target) -> Value {
    let mut out = Value::Object(Map::new());
    let o = &mut out;
    let n = |o: &mut Value, crs: &str, path: &str| {
        if let Some(v) = num(props, &format!("crs:{crs}")) {
            put(o, path, json!(v));
        }
    };
    n(o, "Exposure2012", "light.exposure");
    n(o, "Contrast2012", "light.contrast");
    n(o, "Highlights2012", "light.highlights");
    n(o, "Shadows2012", "light.shadows");
    n(o, "Whites2012", "light.whites");
    n(o, "Blacks2012", "light.blacks");
    // Lightroom's Light panel "HDR" button
    if let Some(on) = boolean(props, "crs:HDREditMode") {
        put(o, "hdr.enabled", json!(on));
    }
    // the HDR panel's SDR rendition sliders (same −100..100 scale)
    for (crs, path) in [
        ("SDRBrightness", "hdr.sdr_brightness"),
        ("SDRContrast", "hdr.sdr_contrast"),
        ("SDRHighlights", "hdr.sdr_highlights"),
        ("SDRShadows", "hdr.sdr_shadows"),
        ("SDRWhites", "hdr.sdr_whites"),
        ("SDRClarity", "hdr.sdr_clarity"),
        ("SDRBlend", "hdr.sdr_blend"),
    ] {
        n(o, crs, path);
    }
    // the headroom limit. Adobe doesn't document its scale: small values are read as stops above SDR
    // white (the Lightroom readout), larger ones as a linear peak ratio (assumption, see `Hdr`)
    if let Some(v) = num(props, "crs:HDRMaxValue").filter(|v| v.is_finite() && *v >= 0.0) {
        let stops = if v > HDR_MAX_STOPS_READ { v.log2() } else { v };
        put(o, "hdr.max_ev", json!(stops.clamp(0.0, lcc_develop::Hdr::MAX_EV_LIMIT)));
    }
    // The raw's own local tone mapping (DNG `ProfileGainTableMap`, Apple ProRAW): Lightroom keeps
    // its strength (0–100) in the parameters of the profile look that renders it ("Apple ProRaw",
    // with the "Apple Embedded Color Profile"); ours is on or off.
    if let Some(v) = num(props, "crs:Look/crs:Parameters/crs:ProfileGainTableMap") {
        put(o, "profile.camera_local_tone", json!(v > 0.0));
        if v > 0.0 && v < 100.0 {
            skipped("Look: ProfileGainTableMap below 100 (rendered at 100)");
        }
    }
    // older process versions (most `.lrtemplate` presets): approximate the 2012 sliders from the
    // earlier ones, relative to their defaults (contrast 25, blacks 5, brightness 50)
    let has = |o: &Value, path: &str| path.split('.').try_fold(o, |v, k| v.get(k)).is_some();
    // presets written by newer versions keep the old fields at their defaults: ignore them there
    let pv2012 = states_2012_sliders(props);
    let old = |o: &mut Value, crs: &str, path: &str, f: &dyn Fn(f64) -> f64| {
        let v = num(props, &format!("crs:{crs}"));
        if !pv2012
            && !has(o, path)
            && let Some(v) = v
        {
            put(o, path, json!(f(v).clamp(-100.0, 100.0)));
        }
    };
    old(o, "Exposure", "light.exposure", &|v| v);
    old(o, "Contrast", "light.contrast", &|v| v - 25.0);
    old(o, "HighlightRecovery", "light.highlights", &|v| -v);
    old(o, "FillLight", "light.shadows", &|v| v);
    old(o, "Shadows", "light.blacks", &|v| -(v - 5.0) * 4.0);
    old(o, "Brightness", "light.whites", &|v| (v - 50.0) * 0.6);
    n(o, "Texture", "effects.texture");
    n(o, "Clarity2012", "effects.clarity");
    old(o, "Clarity", "effects.clarity", &|v| v);
    n(o, "Dehaze", "effects.dehaze");
    n(o, "Vibrance", "color.vibrance");
    n(o, "Saturation", "color.saturation");

    let mode = first(props, "crs:WhiteBalance").map(|m| match m.to_ascii_lowercase().replace(' ', "").as_str() {
        "asshot" => "asShot",
        "auto" => "auto",
        "daylight" => "daylight",
        "cloudy" => "cloudy",
        "shade" => "shade",
        "tungsten" => "tungsten",
        "fluorescent" => "fluorescent",
        "flash" => "flash",
        _ => "custom",
    });
    let abs = num(props, "crs:Temperature").map(|t| (t, num(props, "crs:Tint")));
    let rel = num(props, "crs:IncrementalTemperature")
        .or(num(props, "crs:IncrementalTint").map(|_| 0.0))
        .map(|t| (rel_to_kelvin(t), num(props, "crs:IncrementalTint")));
    // A Kelvin value for something we develop relative to its as-shot look: the other app's
    // as-shot white (`AsShotTemperature` / `AsShotTint`, written next to the edit) is the
    // reference, so the edit is the same mired shift from ours (issue #510).
    let shifted = || {
        let (t, tint) = abs?;
        let as_shot = num(props, "crs:AsShotTemperature").filter(|k| *k > 0.0)?;
        if t <= 0.0 {
            return None;
        }
        let r = (1e6 / as_shot - 1e6 / t) / 0.8;
        let tint = tint.map(|v| v - num(props, "crs:AsShotTint").unwrap_or(0.0));
        Some((rel_to_kelvin(r), tint))
    };
    let wb = match target {
        Target::RawAbsolute => abs,
        Target::Any => abs.or(rel),
        Target::Rendered => rel.or_else(shifted).or(abs),
        Target::RawRelative => rel.or_else(shifted),
    };
    match (mode, wb) {
        (Some(m), _) if m != "custom" => put(o, "wb.mode", json!(m)),
        (m, Some((t, tint))) => {
            put(o, "wb.mode", json!(m.unwrap_or("custom")));
            put(o, "wb.temp", json!(t));
            if let Some(tint) = tint {
                put(o, "wb.tint", json!(tint));
            }
            // Kelvin as the other app wrote it: say so, so the value stays Kelvin on a raw with that scale (a
            // preset's Kelvin is read as the relative scale on the files that have only that, as before)
            if wb == abs && matches!(target, Target::RawAbsolute | Target::Any) {
                put(o, "wb.scale", json!("kelvin"));
            }
        }
        // a custom Kelvin with nothing to shift it from: read on the relative scale it would be a
        // large colour shift (ΔE 22 against Lightroom's export on the photos of issue #510), so
        // the photo stays As Shot (ΔE 12 there) and the report says so
        (_, None) if target == Target::RawRelative && abs.is_some() => {
            put(o, "wb.mode", json!("asShot"));
            skipped("Temperature, Tint (custom white balance without AsShotTemperature: kept As Shot)");
        }
        (Some(m), None) => put(o, "wb.mode", json!(m)),
        (None, None) => {}
    }

    if let Some(bw) = boolean(props, "crs:ConvertToGrayscale") {
        put(o, "treatment", json!(if bw { "bw" } else { "color" }));
    }
    for (band, crs) in MIXER_BANDS.iter().zip(CRS_BANDS) {
        n(o, &format!("HueAdjustment{crs}"), &format!("mixer.{band}.hue"));
        n(o, &format!("SaturationAdjustment{crs}"), &format!("mixer.{band}.sat"));
        n(o, &format!("LuminanceAdjustment{crs}"), &format!("mixer.{band}.lum"));
        n(o, &format!("GrayMixer{crs}"), &format!("bw_mix.{band}"));
    }

    if let Some(lines) = props.get("crs:PointColors") {
        let var = crate::crs_point_color::variances(props.get("crs:ColorVariance").into_iter().flatten().map(String::as_str));
        let samples = crate::crs_point_color::read(lines.iter().map(String::as_str), &var);
        // read when every used slot was understood (a slot of another shape stays reported)
        let used = lines.iter().filter(|l| !l.split(',').all(|n| n.trim().parse::<f64>().is_ok_and(|x| x == -1.0))).count();
        if samples.len() == used.min(lcc_develop::MAX_POINT_COLORS) {
            note("crs:PointColors");
            note("crs:ColorVariance");
        }
        if !samples.is_empty() {
            put(o, "point_colors", serde_json::to_value(&samples).unwrap_or(Value::Null));
        }
    }

    n(o, "ParametricShadows", "curve.shadows");
    n(o, "ParametricDarks", "curve.darks");
    n(o, "ParametricLights", "curve.lights");
    n(o, "ParametricHighlights", "curve.highlights");
    n(o, "ParametricShadowSplit", "curve.split_shadows");
    n(o, "ParametricMidtoneSplit", "curve.split_mid");
    n(o, "ParametricHighlightSplit", "curve.split_highlights");
    n(o, "CurveRefineSaturation", "curve.refine_saturation");
    // Under the older process versions an untouched photo's curve is the one named "Medium
    // Contrast", as Contrast 25, Blacks 5 and Brightness 50 are its sliders' defaults (read
    // relative to them above): it is no edit, and our rendering has its own base contrast, so it
    // is not applied. A changed curve is named otherwise ("Custom", "Strong Contrast").
    let old_default_curve = first(props, "crs:ToneCurveName").is_some_and(|n| n.eq_ignore_ascii_case("Medium Contrast"));
    if let Some(c) = curve(props, "crs:ToneCurve").filter(|c| c.as_array().is_some_and(|a| !a.is_empty())) {
        // the older single curve, used when no 2012 curve is present
        if !props.contains_key("crs:ToneCurvePV2012") && !old_default_curve {
            put(o, "curve.master", c);
        }
    }
    // Lightroom Classic reads the red / green / blue curves only when the packet holds the master
    // 2012 curve and all three channel curves (as its own packets always do): a packet missing any
    // of them imports without channel curves (master + red, master + red + green, or red / green /
    // blue without the master all leave the photo's channels unchanged there)
    if let Some(c) = curve(props, "crs:ToneCurvePV2012") {
        put(o, "curve.master", c);
        let channels = [("ToneCurvePV2012Red", "red"), ("ToneCurvePV2012Green", "green"), ("ToneCurvePV2012Blue", "blue")]
            .map(|(crs, ch)| (curve(props, &format!("crs:{crs}")), ch));
        if channels.iter().all(|(c, _)| c.is_some()) {
            for (c, ch) in channels {
                if let Some(c) = c {
                    put(o, &format!("curve.{ch}"), c);
                }
            }
        }
    }

    n(o, "SplitToningShadowHue", "grading.shadows.hue");
    n(o, "SplitToningShadowSaturation", "grading.shadows.sat");
    n(o, "ColorGradeShadowLum", "grading.shadows.lum");
    n(o, "SplitToningHighlightHue", "grading.highlights.hue");
    n(o, "SplitToningHighlightSaturation", "grading.highlights.sat");
    n(o, "ColorGradeHighlightLum", "grading.highlights.lum");
    n(o, "ColorGradeMidtoneHue", "grading.midtones.hue");
    n(o, "ColorGradeMidtoneSat", "grading.midtones.sat");
    n(o, "ColorGradeMidtoneLum", "grading.midtones.lum");
    n(o, "ColorGradeGlobalHue", "grading.global.hue");
    n(o, "ColorGradeGlobalSat", "grading.global.sat");
    n(o, "ColorGradeGlobalLum", "grading.global.lum");
    n(o, "ColorGradeBlending", "grading.blending");
    n(o, "SplitToningBalance", "grading.balance");

    // An older process version's raw sharpening default (25) is an untouched photo's, like its
    // tone sliders' defaults above: the photo keeps our own raw default. (Rendered files defaulted
    // to 0 there, and 25 under the 2012 process is a choice: both are read as written.)
    let raw = matches!(target, Target::RawAbsolute | Target::RawRelative);
    if !(raw && !pv2012 && num(props, "crs:Sharpness") == Some(25.0)) {
        n(o, "Sharpness", "detail.sharpen_amount");
    }
    n(o, "SharpenRadius", "detail.sharpen_radius");
    n(o, "SharpenDetail", "detail.sharpen_detail");
    n(o, "SharpenEdgeMasking", "detail.sharpen_masking");
    n(o, "LuminanceSmoothing", "detail.nr_luminance");
    n(o, "LuminanceNoiseReductionDetail", "detail.nr_detail");
    n(o, "LuminanceNoiseReductionContrast", "detail.nr_contrast");
    n(o, "ColorNoiseReduction", "detail.nr_color");
    n(o, "ColorNoiseReductionDetail", "detail.nr_color_detail");
    n(o, "ColorNoiseReductionSmoothness", "detail.nr_color_smoothness");

    n(o, "PostCropVignetteAmount", "vignette.amount");
    n(o, "PostCropVignetteMidpoint", "vignette.midpoint");
    n(o, "PostCropVignetteRoundness", "vignette.roundness");
    n(o, "PostCropVignetteFeather", "vignette.feather");
    n(o, "PostCropVignetteHighlightContrast", "vignette.highlights");
    if let Some(st) = num(props, "crs:PostCropVignetteStyle") {
        let style = match st as i64 {
            2 => "colorPriority",
            3 => "paintOverlay",
            _ => "highlightPriority",
        };
        put(o, "vignette.style", json!(style));
    }
    n(o, "GrainAmount", "grain.amount");
    n(o, "GrainSize", "grain.size");
    n(o, "GrainFrequency", "grain.roughness");
    if let Some(seed) = num(props, "crs:GrainSeed").filter(|v| *v >= 0.0 && *v <= f64::from(u32::MAX)) {
        put(o, "grain.seed", json!(seed as u32));
    }

    // (`cal:<slug>`); a camera without one falls back to its default (`lcc_raw::dcp::resolve`). Photos only: a
    // preset (`Target::Any`) leaves each photo's camera profile as it is, and reports the field
    // Lightroom keeps the camera profile and the creative profile apart: with "Adobe Color" chosen it writes
    // `CameraProfile="Adobe Standard"` and a `Look` named "Adobe Color". Calibrated looks are named after
    // what the person picked, so the Look's name wins ([`lightroom_profile_name`]); presets only ever name
    // a look through `profile.look` (`crate::profile_refs`), never through here
    if target != Target::Any {
        note("crs:CameraProfile");
        note("crs:Look");
        if let Some(name) = lightroom_profile_name(props) {
            put(o, "profile.camera", json!(lcc_camdb::calibration::look_id(name)));
        }
    }

    // Our profile corrections are the file's own embedded ones. A photo's own edit (sidecar or
    // catalog) with "Enable Profile Corrections" off renders without them in Lightroom Classic:
    // measured on Canon R5 C CR3 exports (8 Nov 2026), whose corners stayed dark and whose framing
    // kept the lens's distortion. So there the switch carries over both ways. A preset's
    // `LensProfileEnable=0` (the default in most presets) leaves ours as it is: only enabling does.
    match boolean(props, "crs:LensProfileEnable") {
        Some(true) => put(o, "optics.lens_profile", json!(true)),
        Some(false) if target != Target::Any => put(o, "optics.lens_profile", json!(false)),
        _ => {}
    }
    if let Some(b) = boolean(props, "crs:AutoLateralCA") {
        put(o, "optics.remove_ca", json!(b));
    }
    n(o, "LensProfileDistortionScale", "optics.profile_distortion");
    n(o, "LensProfileVignettingScale", "optics.profile_vignetting");
    n(o, "ChromaticAberrationR", "optics.ca_red");
    n(o, "ChromaticAberrationB", "optics.ca_blue");
    n(o, "LensManualDistortionAmount", "optics.distortion");
    n(o, "VignetteAmount", "optics.vignetting");
    n(o, "VignetteMidpoint", "optics.vignetting_midpoint");
    n(o, "DefringePurpleAmount", "optics.defringe_purple_amount");
    n(o, "DefringePurpleHueLo", "optics.defringe_purple_hue_lo");
    n(o, "DefringePurpleHueHi", "optics.defringe_purple_hue_hi");
    n(o, "DefringeGreenAmount", "optics.defringe_green_amount");
    n(o, "DefringeGreenHueLo", "optics.defringe_green_hue_lo");
    n(o, "DefringeGreenHueHi", "optics.defringe_green_hue_hi");

    n(o, "ShadowTint", "calibration.shadows_tint");
    n(o, "RedHue", "calibration.red_hue");
    n(o, "RedSaturation", "calibration.red_sat");
    n(o, "GreenHue", "calibration.green_hue");
    n(o, "GreenSaturation", "calibration.green_sat");
    n(o, "BlueHue", "calibration.blue_hue");
    n(o, "BlueSaturation", "calibration.blue_sat");

    n(o, "PerspectiveVertical", "geometry.vertical");
    n(o, "PerspectiveHorizontal", "geometry.horizontal");
    n(o, "PerspectiveRotate", "geometry.rotate");
    n(o, "PerspectiveScale", "geometry.scale");
    n(o, "PerspectiveAspect", "geometry.aspect");
    n(o, "PerspectiveX", "geometry.offset_x");
    n(o, "PerspectiveY", "geometry.offset_y");
    if let Some(u) = num(props, "crs:PerspectiveUpright") {
        let mode = match u as i64 {
            1 => "auto",
            2 => "level",
            3 => "vertical",
            4 => "full",
            5 => "guided",
            _ => "off",
        };
        put(o, "geometry.upright", json!(mode));
        // Lightroom stores the correction it solved for each mode (`UprightTransform_<mode>`, Auto = 1 …
        // Full = 4): apply that one exactly instead of detecting lines afresh, so the photo and its crop
        // match. A preset carries Upright as a recipe, never one photo's matrix.
        if target != Target::Any {
            let stored = (1..=4).contains(&(u as i64)).then(|| lrc_upright_matrix(props, u as i64)).flatten();
            if let Some(m) = stored {
                put(o, "geometry.lrc_upright", json!(m));
                put(o, "geometry.upright_transform", Value::Null);
            } else {
                put(o, "geometry.lrc_upright", Value::Null);
            }
        }
    }

    // Catalogs and some sidecars omit HasCrop: any crop edge or angle still supplies a crop. Presets
    // (`Target::Any`) keep requiring HasCrop, so a preset without it never sets or resets a photo's crop.
    // The full-frame rectangle with angle zero is already our identity (no crop).
    const CROP: [&str; 5] = ["crs:CropLeft", "crs:CropTop", "crs:CropRight", "crs:CropBottom", "crs:CropAngle"];
    let implied = target != Target::Any && CROP.iter().any(|k| props.contains_key(*k));
    match boolean(props, "crs:HasCrop").or(implied.then_some(true)) {
        Some(true) => {
            let e = |k: &str, d: f64| num(props, &format!("crs:Crop{k}")).unwrap_or(d).clamp(0.0, 1.0);
            let (l, t, r, b) = (e("Left", 0.0), e("Top", 0.0), e("Right", 1.0), e("Bottom", 1.0));
            if r > l && b > t {
                put(
                    o,
                    "crop.geometry",
                    json!({"rect": {"x0": l, "y0": t, "x1": r, "y1": b}, "angle": num(props, "crs:CropAngle").unwrap_or(0.0).clamp(-45.0, 45.0)}),
                );
            }
        }
        Some(false) => put(o, "crop.geometry", json!({"rect": {"x0": 0.0, "y0": 0.0, "x1": 1.0, "y1": 1.0}, "angle": 0.0})),
        None => {
            // Lightroom writes full-frame edges into sidecars that have no crop: nothing to carry
            // over then (other edges without HasCrop stay in the report)
            let edges = [("crs:CropLeft", 0.0), ("crs:CropTop", 0.0), ("crs:CropRight", 1.0), ("crs:CropBottom", 1.0), ("crs:CropAngle", 0.0)];
            let full = |(k, d): &(&str, f64)| {
                props
                    .get(*k)
                    .and_then(|v| v.first())
                    .is_none_or(|s| s.trim().is_empty() || s.trim().parse::<f64>().is_ok_and(|v| (v - d).abs() < 1e-9))
            };
            if edges.iter().all(full) {
                edges.iter().for_each(|(k, _)| note(k));
            }
        }
    }
    out
}

/// Lightroom applies a camera's own lens correction (Nikon Z) whether or not "Enable Profile Corrections" is ticked,
/// so an Adobe "off" for such a photo (its catalog's, or another app's sidecar) leaves the photo's switch as it is.
/// `own`: the photo has such a correction ([`crate::files::photo_corrects_lens`]).
/// Whether mapped settings turn "Enable Lens Corrections" on themselves.
pub(crate) fn turns_lens_on(partial: &Value) -> bool {
    partial.get("optics").and_then(|o| o.get("lens_profile")) == Some(&Value::Bool(true))
}

pub(crate) fn keep_own_lens_correction(partial: &mut Value, own: bool) {
    if own
        && let Some(optics) = partial.get_mut("optics").and_then(Value::as_object_mut)
        && optics.get("lens_profile") == Some(&Value::Bool(false))
    {
        optics.remove("lens_profile");
    }
}

/// [`to_partial`], plus the adjustments in the packet it could not carry over (field names
/// without the `crs:` prefix, grouped: `CameraProfile`, `Look`, `MaskGroupBasedCorrections`…).
///
/// With `values` (the packet's structured properties), local corrections become masks too
/// ([`crate::crs_masks`]; radial masks fitted to `aspect` = width / height); components that
/// can't be carried over are reported as `Mask: <kind>`.
pub fn to_partial_report(props: &Props, values: Option<&crate::crs_masks::Values>, target: Target, aspect: f64) -> (Value, Vec<String>) {
    READ.with(|r| *r.borrow_mut() = Some(Default::default()));
    SKIPPED.with(|r| *r.borrow_mut() = Some(Vec::new()));
    let mut out = to_partial(props, target);
    let mut read = READ.with(|r| r.borrow_mut().take()).unwrap_or_default();
    let mut mask_skips = SKIPPED.with(|r| r.borrow_mut().take()).unwrap_or_default();
    if let Some(values) = values {
        let (masks, skipped) = crate::crs_masks::masks(values, aspect);
        if !masks.is_empty() {
            put(&mut out, "masks", Value::Array(masks));
        }
        if values.keys().any(|k| crate::crs_masks::CONTAINERS.contains(&k.as_str())) {
            read.extend(crate::crs_masks::CONTAINERS.iter().map(|c| c.to_string()));
            mask_skips.extend(skipped.into_iter().map(|k| format!("Mask: {k}")));
        }
        let (spots, skipped) = crate::crs_masks::spots(values, aspect);
        if !spots.is_empty() {
            put(&mut out, "spots", Value::Array(spots));
        }
        if values.keys().any(|k| crate::crs_masks::SPOT_CONTAINERS.contains(&k.as_str())) {
            read.extend(crate::crs_masks::SPOT_CONTAINERS.iter().map(|c| c.to_string()));
            mask_skips.extend(skipped.into_iter().map(|k| format!("Spot: {k}")));
        }
    }
    // fields that only switch a panel on/off or name things: not adjustments by themselves; and
    // Point Color slots that are all empty (-1)
    let value_is = |k: &str, f: &dyn Fn(&[String]) -> bool| props.get(&format!("crs:{k}")).is_some_and(|v| f(v));
    let empty_points = |v: &[String]| v.iter().all(|s| s.split(',').all(|n| n.trim().parse::<f64>().is_ok_and(|x| x == -1.0) || n.trim().is_empty()));
    // a channel curve that is the identity: ascending points from x = 0 to 255, each with y == x (upstream #4747)
    let identity_curve = |v: &[String]| {
        let mut previous = None;
        for point in v {
            let Some((x, y)) = point.split_once(',') else { return false };
            let (Ok(x), Ok(y)) = (x.trim().parse::<f64>(), y.trim().parse::<f64>()) else {
                return false;
            };
            let ascending = match previous {
                None => x == 0.0,
                Some(prior) => x > prior,
            };
            if !ascending || !(0.0..=255.0).contains(&x) || x != y {
                return false;
            }
            previous = Some(x);
        }
        previous == Some(255.0)
    };
    let quiet = |k: &str| {
        k.starts_with("Enable")
            || k.starts_with("ToneCurveName")
            || k == "AutoTone"
            || k == "AutoGrayscaleMix"
            || k == "AutoWhiteVersion"
            || (k == "PointColors" && value_is(k, &empty_points))
            // inactive legacy optics fields at zero, and identity channel curves (upstream #4747)
            || (matches!(k, "ChromaticAberrationB" | "ChromaticAberrationR" | "Defringe")
                && value_is(k, &|v| v.len() == 1 && v.iter().all(|s| s.trim().parse::<f64>().is_ok_and(|n| n == 0.0))))
            || (matches!(k, "ToneCurveRed" | "ToneCurveGreen" | "ToneCurveBlue") && value_is(k, &identity_curve))
            // Point Color's variance means nothing without a used slot
            || (k == "ColorVariance" && (!props.contains_key("crs:PointColors") || value_is("PointColors", &empty_points)))
            // the lens profile's strength, written at its default (100 %) next to every profile
            || (matches!(k, "LensProfileDistortionScale" | "LensProfileVignettingScale") && value_is(k, &|v| v.iter().all(|s| s.trim() == "100")))
    };
    let mut unmapped: Vec<String> = props
        .keys()
        .filter(|k| k.starts_with("crs:"))
        .map(|k| k.split('/').next().unwrap_or(k))
        .filter(|k| !NON_ADJUSTMENT.contains(k) && !read.contains(*k))
        .map(|k| k.trim_start_matches("crs:").to_string())
        .filter(|k| !quiet(k))
        .collect();
    unmapped.dedup();
    unmapped.extend(mask_skips);
    (out, unmapped)
}

/// The selected camera profile name from an XMP packet. The name is metadata only: it does not
/// identify or carry the profile's rendering data.
pub fn camera_profile_name(props: &Props) -> Option<&str> {
    first(props, "crs:CameraProfile")
}

/// The profile the person picked in Lightroom: the creative profile's name (`crs:Look/crs:Name`) when the
/// packet has one, else the camera profile's (`crs:CameraProfile`). This is the name a calibrated look
/// (`cal:<slug>`, `lcc_camdb::calibration::look_id`) is made under.
pub fn lightroom_profile_name(props: &Props) -> Option<&str> {
    first(props, "crs:Look/crs:Name").or_else(|| first(props, "crs:CameraProfile"))
}

/// Keep a photo's explicitly chosen imported `.dcp` (`dcp:…`) when Lightroom's settings are applied over it
/// (`base` the settings before, `out` after): a Lightroom profile name maps to a calibrated look, never to a
/// person's own profile.
pub fn keep_chosen_dcp(base: &lcc_develop::DevelopSettings, out: &mut lcc_develop::DevelopSettings) {
    if base.profile.camera.starts_with("dcp:") {
        out.profile.camera.clone_from(&base.profile.camera);
    }
}

/// Whether an XMP packet contains a saved Lightroom Upright matrix. Auto, Level, Vertical and Full apply
/// it (`geometry.lrc_upright`); Guided's guides are not imported.
pub fn has_saved_upright_transform(props: &Props) -> bool {
    props.keys().any(|key| {
        key.strip_prefix("crs:").is_some_and(|name| {
            name.starts_with("UprightTransform_") && props.get(key).is_some_and(|values| values.iter().any(|v| !v.trim().is_empty()))
        })
    })
}

/// Read an XMP preset (`crs:` fields + `crs:Name` / `crs:Group`) into one of our presets.
/// Returns `None` when the packet has no adjustments we understand.
pub fn preset_from_xmp(xmp: &str, fallback_name: &str) -> Option<Preset> {
    let d = lcc_meta::parse_xmp(xmp).ok()?;
    let props = &d.properties;
    let mut settings = to_partial(props, Target::Any);
    // a preset we exported: its own complete settings win over the crs: reading
    if let Some(own) = first(props, crate::preset_xmp::LC_SETTINGS)
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .filter(serde_json::Value::is_object)
    {
        settings = own;
    }
    if settings.as_object().is_none_or(Map::is_empty) {
        return None;
    }
    let name = first(props, "crs:Name").unwrap_or(fallback_name).to_string();
    let group = first(props, "crs:Group").unwrap_or("Imported Presets").to_string();
    let uuid = first(props, "crs:UUID").map(|u| u.to_ascii_lowercase());
    let id = format!("user.xmp.{}", uuid.unwrap_or_else(|| crate::presets::slug(&format!("{group}-{name}"))));
    Some(Preset { id, name, group, settings, favorite: false, builtin: false })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_develop::{DevelopSettings, Upright, VignetteStyle, WbMode, apply_partial};

    /// A hand-written sidecar in attribute form (as many tools write it).
    const SIDECAR: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
 <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
  <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
    crs:Version="99.0" crs:ProcessVersion="11.0" crs:WhiteBalance="Custom" crs:Temperature="5150" crs:Tint="+12"
    crs:Exposure2012="+0.65" crs:Contrast2012="-14" crs:Highlights2012="-58" crs:Shadows2012="+41"
    crs:Whites2012="+9" crs:Blacks2012="-17" crs:Texture="+6" crs:Clarity2012="+11" crs:Dehaze="+4"
    crs:Vibrance="+19" crs:Saturation="-3" crs:HueAdjustmentOrange="-7" crs:SaturationAdjustmentBlue="-22"
    crs:LuminanceAdjustmentAqua="+13" crs:ParametricShadows="+5" crs:ParametricHighlights="-8"
    crs:ParametricMidtoneSplit="55" crs:CurveRefineSaturation="40" crs:SplitToningShadowHue="210" crs:SplitToningShadowSaturation="14"
    crs:SplitToningHighlightHue="40" crs:SplitToningHighlightSaturation="9" crs:SplitToningBalance="+20"
    crs:ColorGradeMidtoneHue="120" crs:ColorGradeMidtoneSat="6" crs:ColorGradeBlending="70"
    crs:Sharpness="55" crs:SharpenRadius="+1.2" crs:SharpenDetail="30" crs:SharpenEdgeMasking="12"
    crs:LuminanceSmoothing="18" crs:ColorNoiseReduction="25" crs:PostCropVignetteAmount="-21"
    crs:PostCropVignetteStyle="2" crs:GrainAmount="15" crs:GrainSize="30" crs:GrainFrequency="60"
    crs:PerspectiveUpright="2" crs:PerspectiveVertical="-10" crs:AutoLateralCA="1" crs:ConvertToGrayscale="False"
    crs:ShadowTint="-7" crs:RedHue="+12" crs:RedSaturation="+20" crs:GreenHue="-5" crs:GreenSaturation="+3"
    crs:BlueHue="-15" crs:BlueSaturation="+25"
    crs:HasCrop="True" crs:CropTop="0.1" crs:CropLeft="0.05" crs:CropBottom="0.9" crs:CropRight="0.8" crs:CropAngle="1.5">
   <crs:ToneCurvePV2012>
    <rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>64, 52</rdf:li><rdf:li>192, 205</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq>
   </crs:ToneCurvePV2012>
   <crs:ToneCurvePV2012Red>
    <rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq>
   </crs:ToneCurvePV2012Red>
  </rdf:Description>
 </rdf:RDF>
</x:xmpmeta>"#;

    #[test]
    fn camera_profile_name_picks_a_calibrated_look_but_keeps_a_chosen_dcp() {
        let mut p = Props::new();
        p.insert("crs:CameraProfile".into(), vec!["Adobe Color".into()]);
        let (partial, unmapped) = to_partial_report(&p, None, Target::RawAbsolute, 1.5);
        assert!(!unmapped.iter().any(|k| k == "CameraProfile"), "{unmapped:?}");
        // a preset leaves the camera profile alone
        assert!(to_partial_report(&p, None, Target::Any, 1.5).1.iter().any(|k| k == "CameraProfile"));
        let fresh = apply_partial(&DevelopSettings::default(), &partial, 1.0);
        assert_eq!(fresh.profile.camera, "cal:adobe-color");
        let mut base = DevelopSettings::default();
        base.profile.camera = "dcp:mine".into();
        let mut out = apply_partial(&base, &partial, 1.0);
        keep_chosen_dcp(&base, &mut out);
        assert_eq!(out.profile.camera, "dcp:mine");
    }

    #[test]
    fn the_look_name_picks_the_calibrated_look_over_the_camera_profile() {
        // Lightroom with "Adobe Color" chosen: the camera profile is Adobe Standard, the look Adobe Color
        let mut p = Props::new();
        p.insert("crs:CameraProfile".into(), vec!["Adobe Standard".into()]);
        p.insert("crs:Look/crs:Name".into(), vec!["Adobe Color".into()]);
        p.insert("crs:Look/crs:Amount".into(), vec!["1".into()]);
        let (partial, unmapped) = to_partial_report(&p, None, Target::RawAbsolute, 1.5);
        assert!(!unmapped.iter().any(|k| k == "Look" || k == "CameraProfile"), "{unmapped:?}");
        assert_eq!(apply_partial(&DevelopSettings::default(), &partial, 1.0).profile.camera, "cal:adobe-color");
        // no look: the camera profile names it
        p.retain(|k, _| !k.starts_with("crs:Look"));
        let (partial, _) = to_partial_report(&p, None, Target::RawAbsolute, 1.5);
        assert_eq!(apply_partial(&DevelopSettings::default(), &partial, 1.0).profile.camera, "cal:adobe-standard");
    }

    fn props(x: &str) -> Props {
        lcc_meta::parse_xmp(x).unwrap().properties
    }

    #[test]
    fn identity_crop_without_has_crop_is_read() {
        let x = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
            xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
            crs:CropLeft="0" crs:CropTop="0" crs:CropRight="1" crs:CropBottom="1" crs:CropAngle="0"/></rdf:RDF>"#;
        let (partial, skipped) = to_partial_report(&props(x), None, Target::RawAbsolute, 1.5);
        assert!(skipped.is_empty(), "{skipped:?}");
        let s = apply_partial(&DevelopSettings::default(), &partial, 1.0);
        assert_eq!(s.crop.geometry, lcc_geom::CropGeometry::default());
    }

    #[test]
    fn nontrivial_crop_without_has_crop_is_imported() {
        let x = SIDECAR.replace("crs:HasCrop=\"True\"", "");
        let (partial, skipped) = to_partial_report(&props(&x), None, Target::RawAbsolute, 1.5);
        let s = apply_partial(&DevelopSettings::for_raw(5000.0, 0.0), &partial, 1.0);
        let c = s.crop.geometry;
        assert_eq!((c.rect.x0, c.rect.y0, c.rect.x1, c.rect.y1, c.angle), (0.05, 0.1, 0.8, 0.9, 1.5));
        assert!(!skipped.iter().any(|k| k.starts_with("Crop")), "{skipped:?}");
    }

    #[test]
    fn a_preset_without_has_crop_leaves_the_crop_alone() {
        let x = SIDECAR.replace("crs:HasCrop=\"True\"", "");
        let (partial, _) = to_partial_report(&props(&x), None, Target::Any, 1.5);
        let mut before = DevelopSettings::default();
        before.crop.geometry.angle = 2.0;
        let s = apply_partial(&before, &partial, 1.0);
        assert_eq!(s.crop.geometry, before.crop.geometry, "a preset never sets or resets the crop without HasCrop");
    }

    #[test]
    fn maps_common_fields() {
        let p = props(SIDECAR);
        assert!(has_adjustments(&p));
        let partial = to_partial(&p, Target::RawAbsolute);
        let s = apply_partial(&DevelopSettings::for_raw(5000.0, 0.0), &partial, 1.0);
        assert_eq!(s.wb.mode, WbMode::Custom);
        assert_eq!((s.wb.temp, s.wb.tint), (5150.0, 12.0));
        assert_eq!(s.light.exposure, 0.65);
        assert_eq!((s.light.contrast, s.light.highlights, s.light.shadows, s.light.whites, s.light.blacks), (-14.0, -58.0, 41.0, 9.0, -17.0));
        assert_eq!((s.effects.texture, s.effects.clarity, s.effects.dehaze), (6.0, 11.0, 4.0));
        assert_eq!((s.color.vibrance, s.color.saturation), (19.0, -3.0));
        assert_eq!(s.mixer.orange.hue, -7.0);
        assert_eq!(s.mixer.blue.sat, -22.0);
        assert_eq!(s.mixer.aqua.lum, 13.0);
        assert_eq!((s.curve.shadows, s.curve.highlights, s.curve.split_mid), (5.0, -8.0, 55.0));
        assert_eq!(s.curve.master.len(), 4);
        assert_eq!(s.curve.refine_saturation, 40.0);
        assert!((s.curve.master[1].x - 64.0 / 255.0).abs() < 1e-9 && (s.curve.master[1].y - 52.0 / 255.0).abs() < 1e-9);
        assert!(s.curve.red.is_empty(), "identity channel curve maps to no curve");
        assert_eq!((s.grading.shadows.hue, s.grading.shadows.sat), (210.0, 14.0));
        assert_eq!((s.grading.highlights.hue, s.grading.highlights.sat), (40.0, 9.0));
        assert_eq!((s.grading.midtones.hue, s.grading.midtones.sat), (120.0, 6.0));
        assert_eq!((s.grading.balance, s.grading.blending), (20.0, 70.0));
        assert_eq!((s.detail.sharpen_amount, s.detail.sharpen_radius, s.detail.sharpen_detail, s.detail.sharpen_masking), (55.0, 1.2, 30.0, 12.0));
        assert_eq!((s.detail.nr_luminance, s.detail.nr_color), (18.0, 25.0));
        assert_eq!(s.vignette.amount, -21.0);
        assert_eq!(s.vignette.style, VignetteStyle::ColorPriority);
        assert_eq!((s.grain.amount, s.grain.size, s.grain.roughness), (15.0, 30.0, 60.0));
        assert_eq!(s.geometry.upright, Upright::Level);
        assert_eq!(s.geometry.vertical, -10.0);
        assert!(s.optics.remove_ca);
        assert_eq!(s.treatment, lcc_develop::Treatment::Color);
        let cal = s.calibration;
        assert_eq!(
            (cal.shadows_tint, cal.red_hue, cal.red_sat, cal.green_hue, cal.green_sat, cal.blue_hue, cal.blue_sat),
            (-7.0, 12.0, 20.0, -5.0, 3.0, -15.0, 25.0)
        );
        let c = s.crop.geometry;
        assert_eq!((c.rect.x0, c.rect.y0, c.rect.x1, c.rect.y1, c.angle), (0.05, 0.1, 0.8, 0.9, 1.5));
    }

    /// A sidecar curve with a `NaN` or `inf` point (Rust's `parse` reads both) is not a curve:
    /// it is left out, rather than stored with a point the curve editor can't place.
    #[test]
    fn curves_with_non_finite_points_are_left_out() {
        for bad in ["NaN, 0", "64, inf", "-inf, 3"] {
            let x = SIDECAR.replace("<rdf:li>64, 52</rdf:li>", &format!("<rdf:li>{bad}</rdf:li>"));
            let partial = to_partial(&props(&x), Target::RawAbsolute);
            let s = apply_partial(&DevelopSettings::for_raw(5000.0, 0.0), &partial, 1.0);
            assert!(s.curve.master.is_empty(), "{bad}: {:?}", s.curve.master);
            assert!(s.curve.master.iter().all(|p| p.x.is_finite() && p.y.is_finite()));
        }
    }

    #[test]
    fn only_present_fields_are_in_the_partial() {
        let x = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
            xmlns:c="http://ns.adobe.com/camera-raw-settings/1.0/" c:Vibrance="+30" c:GrainAmount="10"/></rdf:RDF>"#;
        let partial = to_partial(&props(x), Target::Any);
        assert_eq!(partial, json!({"color": {"vibrance": 30.0}, "grain": {"amount": 10.0}}));
    }

    #[test]
    fn hdr_headroom_and_sdr_blend_are_read() {
        let x = |a: &str| {
            format!(
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
                xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:HDREditMode="1" {a}/></rdf:RDF>"#
            )
        };
        let got = |a: &str| apply_partial(&DevelopSettings::default(), &to_partial(&props(&x(a)), Target::RawAbsolute), 1.0).hdr;
        let h = got(r#"crs:HDRMaxValue="+2.5" crs:SDRBlend="-40""#);
        assert_eq!((h.max_ev, h.sdr_blend), (2.5, -40.0));
        assert_eq!(got(r#"crs:HDRMaxValue="16""#).max_ev, 4.0, "a linear ratio becomes stops");
        assert_eq!(got(r#"crs:HDRMaxValue="1e9""#).max_ev, lcc_develop::Hdr::MAX_EV_LIMIT);
        assert_eq!(got(r#"crs:HDRMaxValue="-3""#).max_ev, lcc_develop::Hdr::DEFAULT_MAX_EV, "negative ignored");
        assert_eq!(got(r#"crs:HDRMaxValue="NaN""#).max_ev, lcc_develop::Hdr::DEFAULT_MAX_EV);
    }

    #[test]
    fn hdr_edit_mode_turns_hdr_editing_on_or_off() {
        let x = |v: &str| {
            format!(
                r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
                xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:HDREditMode="{v}" crs:Exposure2012="+1.5"/></rdf:RDF>"#
            )
        };
        let on = apply_partial(&DevelopSettings::default(), &to_partial(&props(&x("1")), Target::RawAbsolute), 1.0);
        assert!(on.hdr.enabled);
        assert_eq!(on.light.exposure, 1.5);
        assert_eq!(on.hdr.max_ev, lcc_develop::Hdr::DEFAULT_MAX_EV, "the rest of the HDR settings keep their defaults");
        let true_form = apply_partial(&DevelopSettings::default(), &to_partial(&props(&x("True")), Target::RawAbsolute), 1.0);
        assert!(true_form.hdr.enabled);
        let mut hdr = DevelopSettings::default();
        hdr.hdr.enabled = true;
        assert!(!apply_partial(&hdr, &to_partial(&props(&x("0")), Target::RawAbsolute), 1.0).hdr.enabled, "0 turns it off");
        // without the field nothing about HDR changes
        let plain = r#"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description
            xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Exposure2012="+1.5"/></rdf:RDF>"#;
        assert!(to_partial(&props(plain), Target::RawAbsolute).get("hdr").is_none());
    }

    #[test]
    fn element_form_bw_and_incremental_wb() {
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/">
            <crs:ConvertToGrayscale>True</crs:ConvertToGrayscale>
            <crs:GrayMixerBlue>-35</crs:GrayMixerBlue>
            <crs:IncrementalTemperature>25</crs:IncrementalTemperature>
            <crs:IncrementalTint>-6</crs:IncrementalTint>
            <crs:Temperature>4800</crs:Temperature>
          </rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let p = props(x);
        let rendered = apply_partial(&DevelopSettings::default(), &to_partial(&p, Target::Rendered), 1.0);
        assert_eq!(rendered.treatment, lcc_develop::Treatment::Bw);
        assert_eq!(rendered.bw_mix.blue, -35.0);
        assert!((rendered.wb.temp - rel_to_kelvin(25.0)).abs() < 1e-6 && rendered.wb.temp > 6500.0);
        assert_eq!(rendered.wb.tint, -6.0);
        let raw = apply_partial(&DevelopSettings::default(), &to_partial(&p, Target::RawAbsolute), 1.0);
        assert_eq!(raw.wb.temp, 4800.0);
    }

    #[test]
    fn named_wb_and_already_applied() {
        let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:WhiteBalance="Daylight" crs:Temperature="5500" crs:Tint="10" crs:AlreadyApplied="True"/>"#;
        let p = props(x);
        assert_eq!(to_partial(&p, Target::RawAbsolute), json!({"wb": {"mode": "daylight"}}));
        assert!(!has_adjustments(&p));
        let bookkeeping = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
             xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:Version="1" crs:HasSettings="True"/>"#;
        assert!(!has_adjustments(&props(bookkeeping)));
    }

    #[test]
    fn custom_kelvin_on_relative_wb_raws_shifts_from_the_as_shot_white() {
        // Issue #510: a Sony ARW edited in Lightroom to Custom 3578 K / −5 next to an as-shot white
        // of 3650 K / −2 (written for this test from the numbers in the issue).
        let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:WhiteBalance="Custom" crs:Temperature="3578" crs:Tint="-5" crs:AsShotTemperature="3650" crs:AsShotTint="-2"/>"#;
        let p = props(x);
        let rel = to_partial(&p, Target::RawRelative);
        // 3650 → 3578 K is +5.5 mired: the same shift from 6500 K lands near 6275 K on our scale
        let t = rel["wb"]["temp"].as_f64().unwrap();
        assert!((t - 6275.0).abs() < 5.0, "{t}");
        assert_eq!(rel["wb"]["tint"], -3.0);
        assert_eq!(rel["wb"]["mode"], "custom");
        // a rendered file without `Incremental*` fields shifts the same way; a raw with a measured
        // illuminant (and a preset) keeps the Kelvin value
        assert_eq!(to_partial(&p, Target::Rendered)["wb"]["temp"], rel["wb"]["temp"]);
        assert_eq!(to_partial(&p, Target::RawAbsolute)["wb"]["temp"], 3578.0);
        assert_eq!(to_partial(&p, Target::Any)["wb"]["temp"], 3578.0);
        // Kelvin read as Kelvin says so, so it stays Kelvin on a raw with that scale; a shift does not
        assert_eq!(to_partial(&p, Target::RawAbsolute)["wb"]["scale"], "kelvin");
        assert_eq!(to_partial(&p, Target::Any)["wb"]["scale"], "kelvin");
        assert!(rel["wb"].get("scale").is_none() && to_partial(&p, Target::Rendered)["wb"].get("scale").is_none());
        // the as-shot fields are a reference, not an adjustment: nothing to report
        assert!(to_partial_report(&p, None, Target::RawRelative, 1.5).1.is_empty());
        // no tint next to the as-shot tint: the custom tint is taken as the shift itself
        let no_tint = props(&x.replace(r#" crs:AsShotTint="-2""#, ""));
        assert_eq!(to_partial(&no_tint, Target::RawRelative)["wb"]["tint"], -5.0);
    }

    #[test]
    fn custom_kelvin_without_an_as_shot_reference_stays_as_shot_and_is_reported() {
        // The same edit from a Lightroom catalog, which keeps no as-shot white for Custom photos:
        // 3578 K read on the relative scale would be a large blue shift (issue #510)
        let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:WhiteBalance="Custom" crs:Temperature="3578" crs:Tint="-5" crs:Exposure2012="+0.3"/>"#;
        let p = props(x);
        let (partial, unmapped) = to_partial_report(&p, None, Target::RawRelative, 1.5);
        assert_eq!(partial["wb"], json!({"mode": "asShot"}));
        assert_eq!(partial["light"]["exposure"], 0.3);
        assert_eq!(unmapped.len(), 1, "{unmapped:?}");
        assert!(unmapped[0].starts_with("Temperature, Tint"), "{unmapped:?}");
        // a raw with a measured illuminant and a rendered file read it as before, and report nothing
        assert_eq!(to_partial(&p, Target::RawAbsolute)["wb"]["temp"], 3578.0);
        assert_eq!(to_partial(&p, Target::Rendered)["wb"]["temp"], 3578.0);
        assert!(to_partial_report(&p, None, Target::RawAbsolute, 1.5).1.is_empty());
        // an unusable reference (zero) counts as none
        let zero = props(&x.replace(r#" crs:Tint="-5""#, r#" crs:Tint="-5" crs:AsShotTemperature="0""#));
        assert_eq!(to_partial(&zero, Target::RawRelative)["wb"], json!({"mode": "asShot"}));
    }

    #[test]
    fn target_follows_the_file() {
        use lcc_catalog::MediaKind;
        assert_eq!(Target::for_file(MediaKind::Raw, "ARW", false, ""), Target::RawRelative);
        assert_eq!(Target::for_file(MediaKind::Raw, "nef", false, "NIKON CORPORATION NIKON Z 99"), Target::RawRelative);
        // Lightroom's `fileFormat` name for proprietary raws
        assert_eq!(Target::for_file(MediaKind::Raw, "RAW", false, "HASSELBLAD Lunar"), Target::RawRelative);
        assert_eq!(Target::for_file(MediaKind::Raw, "DNG", false, ""), Target::RawAbsolute);
        // a raw shown from its embedded preview develops like a rendered file
        assert_eq!(Target::for_file(MediaKind::Raw, "ARW", true, "SONY ILCE-7M3"), Target::Rendered);
        assert_eq!(Target::for_file(MediaKind::Image, "JPG", false, "SONY ILCE-7M3"), Target::Rendered);
        // a camera with measured matrices edits in Kelvin (issue #730), under any of its names
        assert_eq!(Target::for_file(MediaKind::Raw, "ARW", false, "SONY ILCE-7M3"), Target::RawAbsolute);
        assert_eq!(Target::for_file(MediaKind::Raw, "RAW", false, "ILCE-7M3"), Target::RawAbsolute);
        assert_eq!(Target::for_file(MediaKind::Raw, "NEF", false, "NIKON CORPORATION NIKON D850"), Target::RawAbsolute);
        assert_eq!(Target::for_file(MediaKind::Raw, "CR2", false, "Canon Canon EOS 5D Mark III"), Target::RawAbsolute);
        let mut p = lcc_catalog::Photo::new(lcc_catalog::PhotoId(1), lcc_catalog::Source::Demo { scene: 0 }, "a.arw", "ARW", 1, 1, "");
        p.kind = MediaKind::Raw;
        assert_eq!(Target::for_photo(&p), Target::RawRelative);
        p.meta.camera = "SONY ILCE-7M3".into();
        assert_eq!(Target::for_photo(&p), Target::RawAbsolute);
    }

    /// Lightroom writes `crs:Temperature` as Kelvin for a raw whose camera the app has matrices for: the value
    /// is read as written, marked Kelvin, and the as-shot reference is not needed (issue #730); the same packet on
    /// a raw without matrices still takes the #510 shift.
    #[test]
    fn kelvin_is_direct_on_raws_whose_camera_has_matrices() {
        use lcc_catalog::MediaKind;
        let x = r#"<rdf:Description xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:WhiteBalance="Custom" crs:Temperature="4650" crs:Tint="+3" crs:AsShotTemperature="5400" crs:AsShotTint="-1"/>"#;
        let p = props(x);
        let a7m3 = Target::for_file(MediaKind::Raw, "ARW", false, "SONY ILCE-7M3");
        assert_eq!(to_partial(&p, a7m3)["wb"], json!({"mode": "custom", "temp": 4650.0, "tint": 3.0, "scale": "kelvin"}));
        let a100 = Target::for_file(MediaKind::Raw, "ARW", false, "HASSELBLAD Lunar");
        let shifted = to_partial(&p, a100);
        assert!(shifted["wb"]["temp"].as_f64().is_some_and(|t| t > 5000.0 && t < 6500.0), "{shifted}");
        assert_eq!(shifted["wb"]["tint"], 4.0);
        assert!(shifted["wb"].get("scale").is_none());
        // without the reference the Kelvin camera still reads it, the other stays As Shot
        let bare = props(&x.replace(r#" crs:AsShotTemperature="5400" crs:AsShotTint="-1""#, ""));
        assert_eq!(to_partial(&bare, a7m3)["wb"]["temp"], 4650.0);
        assert_eq!(to_partial(&bare, a100)["wb"], json!({"mode": "asShot"}));
        // a named preset carries no numbers either way
        let daylight = props(&x.replace(r#"crs:WhiteBalance="Custom""#, r#"crs:WhiteBalance="Daylight""#));
        assert_eq!(to_partial(&daylight, a7m3)["wb"], json!({"mode": "daylight"}));
    }

    #[test]
    fn xmp_preset_with_name_and_group() {
        // Written for this test: a minimal preset-shaped packet with localized name/group.
        let x = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:PresetType="Normal" crs:UUID="0123ABCD" crs:Contrast2012="+25" crs:SupportsAmount="True">
            <crs:Name><rdf:Alt><rdf:li xml:lang="x-default">Punchy Test</rdf:li></rdf:Alt></crs:Name>
            <crs:Group><rdf:Alt><rdf:li xml:lang="x-default">My Looks</rdf:li></rdf:Alt></crs:Group>
          </rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let p = preset_from_xmp(x, "file").unwrap();
        assert_eq!((p.name.as_str(), p.group.as_str(), p.id.as_str()), ("Punchy Test", "My Looks", "user.xmp.0123abcd"));
        assert_eq!(p.settings, json!({"light": {"contrast": 25.0}}));
        assert!(!p.builtin);
        assert!(preset_from_xmp("<x/>", "f").is_none());
    }

    /// A preset packet (written for this test) with the bookkeeping fields Lightroom presets carry.
    fn preset_packet(extra_attrs: &str, extra_elems: &str) -> String {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:PresetType="Normal" crs:Cluster="" crs:UUID="0123ABCD" crs:SupportsAmount2="True" crs:SupportsAmount="True"
             crs:RequiresRGBTables="False" crs:Contrast2012="+25" crs:LensProfileEnable="0" crs:OverrideLookVignette="False"
             crs:CropConstrainToWarp="0" crs:AsShotTemperature="5500" crs:AsShotTint="10" {extra_attrs}>
            <crs:SortName><rdf:Alt><rdf:li xml:lang="x-default"/></rdf:Alt></crs:SortName>
            <crs:Description><rdf:Alt><rdf:li xml:lang="x-default"/></rdf:Alt></crs:Description>
            {extra_elems}
          </rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    }

    #[test]
    fn channel_curves_need_the_master_and_all_channel_curves() {
        // Lightroom applies red / green / blue curves only when the master and all three are present
        let seq = |name: &str, pts: &str| format!("<crs:{name}><rdf:Seq>{pts}</rdf:Seq></crs:{name}>");
        let identity = "<rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li>";
        let bent = "<rdf:li>0, 0</rdf:li><rdf:li>64, 40</rdf:li><rdf:li>255, 255</rdf:li>";
        let packet = |curves: &[String]| {
            format!(
                r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/" crs:ToneCurveName2012="Custom">{}
          </rdf:Description></rdf:RDF></x:xmpmeta>"#,
                curves.concat()
            )
        };
        let partial = |curves: &[String]| to_partial(&props(&packet(curves)), Target::RawAbsolute);
        let (master, red, green, blue) = (
            seq("ToneCurvePV2012", identity),
            seq("ToneCurvePV2012Red", identity),
            seq("ToneCurvePV2012Green", bent),
            seq("ToneCurvePV2012Blue", identity),
        );
        // a channel curve alone, or with the master but without its two siblings: ignored
        let alone = partial(std::slice::from_ref(&green));
        assert!(alone.pointer("/curve/green").is_none(), "{alone}");
        let master_and_green = partial(&[master.clone(), green.clone()]);
        assert!(master_and_green.pointer("/curve/green").is_none() && master_and_green.pointer("/curve/master").is_some(), "{master_and_green}");
        // all four: read
        let all = partial(&[master, red, green, blue]);
        assert!(["/curve/master", "/curve/red", "/curve/green", "/curve/blue"].iter().all(|p| all.pointer(p).is_some()), "{all}");
    }

    /// An older-process packet (written for this test, as old DNGs, sidecars and catalogs carry it) of
    /// a photo nobody edited: its sliders and raw sharpening at their old defaults and its curve named
    /// as the old default one. `extra`: more attributes.
    fn old_process_packet(curve_name: &str, sharpness: &str, extra: &str) -> String {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
              <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
                 crs:Exposure="0.00" crs:HighlightRecovery="0" crs:FillLight="0" crs:Shadows="5" crs:Brightness="+50"
                 crs:Contrast="+25" crs:Sharpness="{sharpness}" crs:ToneCurveName="{curve_name}" {extra}>
                <crs:ToneCurve><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>70, 58</rdf:li><rdf:li>180, 190</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurve>
              </rdf:Description></rdf:RDF></x:xmpmeta>"#
        )
    }

    /// An untouched raw from an older process version keeps the look it is imported with (so it isn't
    /// taken for an edited one, whose thumbnails need the whole raw decoded); what was changed there
    /// still comes in, and so does a sharpening of 25 where it isn't that version's raw default.
    #[test]
    fn the_older_process_defaults_are_no_edit() {
        let raw = DevelopSettings::for_raw(5000.0, 0.0);
        let read = |base: &DevelopSettings, packet: String, target| apply_partial(base, &to_partial(&props(&packet), target), 1.0);
        let untouched = old_process_packet("Medium Contrast", "25", "");
        assert_eq!(read(&raw, untouched.clone(), Target::RawAbsolute), raw, "an untouched older-process raw is unchanged");
        assert_eq!(read(&raw, untouched, Target::RawRelative), raw);
        for changed in ["Custom", "Strong Contrast"] {
            assert!(!read(&raw, old_process_packet(changed, "25", ""), Target::RawAbsolute).curve.master.is_empty(), "{changed}: the curve is read");
        }
        let sharpening = |packet: String, base: &DevelopSettings, target| read(base, packet, target).detail.sharpen_amount;
        assert_eq!(sharpening(old_process_packet("Medium Contrast", "50", ""), &raw, Target::RawAbsolute), 50.0, "a changed amount is read");
        let current = old_process_packet("Medium Contrast", "25", r#"crs:ProcessVersion="11.0" crs:Contrast2012="0""#);
        assert_eq!(sharpening(current, &raw, Target::RawAbsolute), 25.0, "25 under the 2012 process is a choice");
        let rendered = DevelopSettings::default();
        assert_eq!(
            sharpening(old_process_packet("Medium Contrast", "25", ""), &rendered, Target::Rendered),
            25.0,
            "a rendered file's old default was 0"
        );
    }

    #[test]
    fn legacy_optics_defaults_and_identity_channel_curves_do_not_warn() {
        let attrs = r#"crs:AutoWhiteVersion="134348800" crs:ChromaticAberrationR="+0" crs:ChromaticAberrationB="0.0" crs:Defringe="0""#;
        let curve = r#"<crs:ToneCurveRed><rdf:Seq><rdf:li>0, 0</rdf:li><rdf:li>255, 255</rdf:li></rdf:Seq></crs:ToneCurveRed>"#;
        assert!(unmapped(&preset_packet(attrs, curve)).is_empty());

        let collinear = curve.replace("<rdf:li>255, 255", "<rdf:li>128, 128</rdf:li><rdf:li>255, 255");
        assert!(unmapped(&preset_packet(attrs, &collinear)).is_empty());
        let unordered = collinear.replace("<rdf:li>255, 255", "<rdf:li>64, 64</rdf:li><rdf:li>255, 255");
        assert_eq!(unmapped(&preset_packet(attrs, &unordered)), ["ToneCurveRed"]);

        let attrs = attrs.replace(r#"crs:Defringe="0""#, r#"crs:Defringe="1""#);
        let curve = curve.replace("255, 255", "255, 220");
        assert_eq!(unmapped(&preset_packet(&attrs, &curve)), ["Defringe", "ToneCurveRed"]);
    }

    #[test]
    fn auto_white_version_preserves_an_explicit_crop_reset() {
        let packet = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/">
          <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
            <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
              crs:AutoWhiteVersion="134348800" crs:HasCrop="False"/>
          </rdf:RDF></x:xmpmeta>"#;
        let target = Target::RawAbsolute;
        let defaults = DevelopSettings::default();
        let cropped = apply_partial(&defaults, &to_partial(&props(SIDECAR), target), 1.0);
        assert_ne!(cropped.crop.geometry, defaults.crop.geometry);

        let sidecar = crate::sidecar::parse_sidecar(packet, target).unwrap();
        assert!(sidecar.warnings.is_empty());
        let Some(crate::sidecar::DevelopPatch::Partial(patch)) = sidecar.develop else { panic!("expected a crop reset") };
        assert_eq!(apply_partial(&cropped, &patch, 1.0).crop.geometry, defaults.crop.geometry);
    }

    fn unmapped(x: &str) -> Vec<String> {
        to_partial_report(&props(x), None, Target::Any, 1.5).1
    }

    #[test]
    fn preset_bookkeeping_is_not_reported_but_real_gaps_are() {
        let empty_points = "<crs:PointColors><rdf:Seq><rdf:li>-1.000000, -1.000000, -1.000000, -1.000000</rdf:li></rdf:Seq></crs:PointColors>";
        assert_eq!(unmapped(&preset_packet(r#"crs:HDREditMode="0""#, empty_points)), Vec::<String>::new());
        let variance = "<crs:ColorVariance><rdf:Seq><rdf:li>-50.000000</rdf:li></rdf:Seq></crs:ColorVariance>";
        assert_eq!(unmapped(&preset_packet("", &format!("{empty_points}{variance}"))), Vec::<String>::new());
        // a used Point Color slot and an unknown adjustment still are (an HDR edit is carried over)
        let used_points = "<crs:PointColors><rdf:Seq><rdf:li>0.5, 0.2, 0.1, 10, 0, 0, 0, 0</rdf:li></rdf:Seq></crs:PointColors>";
        let got = unmapped(&preset_packet(r#"crs:HDREditMode="1" crs:FutureSlider="12""#, used_points));
        assert_eq!(got, ["FutureSlider", "PointColors"]);
        let got =
            unmapped(&preset_packet("", &format!("{used_points}<crs:ColorVariance><rdf:Seq><rdf:li>-50</rdf:li></rdf:Seq></crs:ColorVariance>")));
        assert_eq!(got, ["ColorVariance", "PointColors"]);
    }

    /// Lightroom sidecars without a crop still carry full-frame crop edges, the profile's digest and
    /// version stamps: none of that is a setting left out. Edges that do crop are still reported.
    #[test]
    fn a_full_frame_crop_and_version_stamps_are_not_reported() {
        let stamps = r#"crs:CropTop="0" crs:CropLeft="0" crs:CropBottom="1" crs:CropRight="1" crs:CropAngle="0"
            crs:CropConstrainToUnitSquare="1" crs:CameraProfileDigest="0F1E2D3C" crs:LensProfileDigest="4B5A"
            crs:CompatibleVersion="251658240""#;
        assert_eq!(unmapped(&preset_packet(stamps, "")), Vec::<String>::new());
        let cropped = stamps.replace(r#"crs:CropTop="0""#, r#"crs:CropTop="0.2""#);
        assert!(unmapped(&preset_packet(&cropped, "")).contains(&"CropTop".to_string()));
    }

    #[test]
    fn lightroom_profile_bookkeeping_is_not_reported() {
        // what Lightroom Classic writes next to every raw's edit: none of it changes the rendering
        let bookkeeping = r#"crs:CompatibleVersion="268435456" crs:CameraProfileDigest="0A1B" crs:LensProfileDigest="2C3D"
            crs:LensProfileName="Sony FE 24-70mm" crs:LensProfileFilename="x.lcp" crs:LensProfileIsEmbedded="False"
            crs:LensProfileSetup="LensDefaults" crs:LensProfileDistortionScale="100" crs:LensProfileVignettingScale="100"
            crs:CropConstrainToUnitSquare="1""#;
        let look = r#"<crs:Look rdf:parseType="Resource"><crs:Name>Vivid</crs:Name></crs:Look>"#;
        assert_eq!(unmapped(&preset_packet(bookkeeping, "")), Vec::<String>::new());
        assert_eq!(unmapped(&preset_packet(bookkeeping, look)), ["Look"], "the Look is a real gap");
        // a lens profile's strength away from 100 % is carried over (`optics.profile_distortion`)
        let scaled = preset_packet(r#"crs:LensProfileDistortionScale="60""#, "");
        assert_eq!(unmapped(&scaled), Vec::<String>::new());
    }

    /// A photo's own edit with "Enable Profile Corrections" off, as Lightroom Classic writes it next to a raw.
    fn sidecar_lens_off() -> Props {
        props(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
          <rdf:Description rdf:about="" xmlns:crs="http://ns.adobe.com/camera-raw-settings/1.0/"
             crs:ProcessVersion="15.4" crs:Exposure2012="0.00" crs:LensProfileEnable="0" crs:VignetteAmount="0"/>
          </rdf:RDF></x:xmpmeta>"#,
        )
    }

    /// Render a light grid of 300 × 200 with `lens` embedded: as a photo with profile corrections on (a DNG,
    /// RW2 or RAF import with its own correction) and then with the sidecar `props` applied for `target`.
    fn render_with_lens(lens: lcc_develop::EmbeddedLens, props: &Props, target: Target) -> (Vec<[u8; 4]>, Vec<[u8; 4]>) {
        let (w, h) = (300usize, 200usize);
        let src = lcc_raster::Rgb32f::from_fn(w, h, |x, y| {
            let v = if x % 30 < 3 || y % 30 < 3 { 0.1 } else { 0.7 };
            [v; 3]
        });
        let info = lcc_pipeline::SourceInfo { lens: Some(lens), ..Default::default() };
        let mut imported = DevelopSettings::default();
        imported.optics.lens_profile = true;
        let edited = apply_partial(&imported, &to_partial(props, target), 1.0);
        let plain = DevelopSettings::default();
        let req = lcc_pipeline::RenderRequest::fit(w, h);
        let with_edit = lcc_pipeline::render(&src, &info, &edited, &req).image.data;
        let without_lens = lcc_pipeline::render(&src, &lcc_pipeline::SourceInfo::default(), &plain, &req).image.data;
        (with_edit, without_lens)
    }

    #[test]
    fn sidecar_with_profile_corrections_off_skips_embedded_vignetting() {
        let lens = lcc_develop::EmbeddedLens {
            vignette: Some(lcc_develop::EmbeddedVignette { k: [0.5, 0.0, 0.0, 0.0, 0.0], center: lcc_geom::Point::new(0.5, 0.5), radius: 0.6 }),
            ..Default::default()
        };
        for target in [Target::RawAbsolute, Target::RawRelative] {
            let (edited, plain) = render_with_lens(lens, &sidecar_lens_off(), target);
            assert_eq!(edited, plain, "{target:?}: corners must stay as shot, as in Lightroom Classic");
        }
    }

    #[test]
    fn sidecar_with_profile_corrections_off_skips_embedded_distortion() {
        let lens = lcc_develop::EmbeddedLens {
            warp: Some(lcc_develop::EmbeddedWarp {
                planes: [[1.0, -0.08, 0.0, 0.0, 0.0, 0.0]; 3],
                center: lcc_geom::Point::new(0.5, 0.5),
                radius: 0.6,
            }),
            ..Default::default()
        };
        for target in [Target::RawAbsolute, Target::RawRelative] {
            let (edited, plain) = render_with_lens(lens, &sidecar_lens_off(), target);
            assert_eq!(edited, plain, "{target:?}: framing must keep the lens's distortion, as in Lightroom Classic");
        }
    }

    #[test]
    fn profile_corrections_switch_off_maps_only_for_a_photos_own_edit() {
        let p = sidecar_lens_off();
        assert_eq!(to_partial(&p, Target::RawAbsolute)["optics"]["lens_profile"], json!(false));
        assert!(to_partial(&p, Target::Any).pointer("/optics/lens_profile").is_none(), "a preset leaves it alone");
        // a packet without the switch leaves the photo's own default (`Photo::lens_correction_built_in`) alone
        let none = props(&preset_packet("", "").replace(r#"crs:LensProfileEnable="0""#, ""));
        assert!(to_partial(&none, Target::RawAbsolute).pointer("/optics/lens_profile").is_none());
    }

    #[test]
    fn disabled_lens_profile_switch_keeps_embedded_corrections() {
        // a preset's `LensProfileEnable=0` (the default in most presets) must not turn a photo's built-in
        // lens corrections off: only a photo's own edit does (above)
        let p = props(&preset_packet("", ""));
        let mut d = DevelopSettings::default();
        d.optics.lens_profile = true;
        assert!(apply_partial(&d, &to_partial(&p, Target::Any), 1.0).optics.lens_profile);
        let on = props(&preset_packet("", "").replace(r#"crs:LensProfileEnable="0""#, r#"crs:LensProfileEnable="1""#));
        assert!(apply_partial(&DevelopSettings::default(), &to_partial(&on, Target::Any), 1.0).optics.lens_profile);
    }

    /// An Apple ProRAW edit in Lightroom: the "Apple ProRaw" look keeps the strength of the raw's
    /// own local tone mapping (`ProfileGainTableMap`) in its parameters. Any strength turns ours on,
    /// 0 turns it off, a packet without it leaves it alone; below 100 % is reported (ours is on/off).
    #[test]
    fn apple_proraw_look_carries_the_camera_local_tone_mapping() {
        let look = |gain: &str| {
            format!(
                r#"<crs:Look><rdf:Description crs:Name="Apple ProRaw" crs:Amount="1" crs:UUID="D866CAE82BD24C3F896B6762BDDA6C50">
                     <crs:Parameters><rdf:Description crs:Version="18.5.1" crs:ProcessVersion="15.4" {gain}/></crs:Parameters>
                   </rdf:Description></crs:Look>"#
            )
        };
        let partial = |gain: &str| {
            to_partial_report(&props(&preset_packet(r#"crs:CameraProfile="Apple Embedded Color Profile""#, &look(gain))), None, Target::Any, 1.5)
        };
        let (on, report) = partial(r#"crs:ProfileGainTableMap="100""#);
        assert_eq!(on["profile"]["camera_local_tone"], true, "{on}");
        assert!(!report.iter().any(|r| r.contains("ProfileGainTableMap")), "{report:?}");
        let (off, _) = partial(r#"crs:ProfileGainTableMap="0""#);
        assert_eq!(off["profile"]["camera_local_tone"], false, "{off}");
        let (half, report) = partial(r#"crs:ProfileGainTableMap="50""#);
        assert_eq!(half["profile"]["camera_local_tone"], true, "{half}");
        assert!(report.iter().any(|r| r.contains("ProfileGainTableMap below 100")), "{report:?}");
        let (none, _) = partial("");
        assert!(none.pointer("/profile/camera_local_tone").is_none(), "{none}");
    }

    /// Lightroom's solved Upright matrix of an Auto edit (a reception room, 8 Nov 2026), as it writes it.
    const LRC_AUTO: &str = "0.957894731,-0.045975785,0.001016560,-0.051529458,0.923672939,-0.020471191,-0.035187515,-0.133181893,1.000000000";

    fn upright_sidecar(mode: &str, transform_1: &str) -> String {
        SIDECAR.replace(
            "crs:PerspectiveUpright=\"2\"",
            &format!(
                "crs:PerspectiveUpright=\"{mode}\" crs:UprightTransformCount=\"6\" crs:UprightTransform_0=\"1,0,0,0,1,0,0,0,1\" \
                 crs:UprightTransform_1=\"{transform_1}\" crs:UprightTransform_2=\"2,0,0,0,2,0,0,0,2\""
            ),
        )
    }

    fn lrc_upright_of(xmp: &str, target: Target) -> Option<lcc_geom::Homography> {
        apply_partial(&DevelopSettings::default(), &to_partial(&props(xmp), target), 1.0).geometry.lrc_upright
    }

    #[test]
    fn reads_lightrooms_stored_upright_matrix_for_its_mode() {
        let m = lrc_upright_of(&upright_sidecar("1", LRC_AUTO), Target::RawAbsolute).expect("Auto keeps Lightroom's matrix");
        let want: Vec<f64> = LRC_AUTO.split(',').map(|v| v.parse().unwrap()).collect();
        for (a, b) in m.0.iter().zip(&want) {
            assert!((a - b).abs() < 1e-12, "{:?}", m.0);
        }
        // Level reads its own matrix (_2), scaled so its last entry is 1
        let level = lrc_upright_of(&upright_sidecar("2", LRC_AUTO), Target::RawAbsolute).expect("Level's matrix");
        assert_eq!(level.0, [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn a_bad_or_unusable_upright_matrix_is_left_out() {
        for bad in ["1,2,3", "NaN,0,0,0,1,0,0,0,1", "1,2,0,2,4,0,0,0,1", "1,0,0,0,1,0,0,0,0", "x,0,0,0,1,0,0,0,1"] {
            assert_eq!(lrc_upright_of(&upright_sidecar("1", bad), Target::RawAbsolute), None, "{bad}");
        }
        // Off and Guided apply no stored matrix; a preset carries Upright as a recipe, not one photo's matrix
        assert_eq!(lrc_upright_of(&upright_sidecar("0", LRC_AUTO), Target::RawAbsolute), None);
        assert_eq!(lrc_upright_of(&upright_sidecar("5", LRC_AUTO), Target::RawAbsolute), None);
        assert_eq!(lrc_upright_of(&upright_sidecar("1", LRC_AUTO), Target::Any), None);
    }
}
