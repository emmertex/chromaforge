//! Settings that arrive as JSON (a sidecar, a preset, `develop.merge`) are brought into range, masks included, and
//! the HSL Curves section's eye is honoured.

use lcc_geom::Point;

use crate::{BrushStroke, DevelopSettings, HslCurves, LocalAdjustments, Mask, MaskComponent, MaskShape, PointColor, ProcessVersion};

fn extreme_mask() -> Mask {
    let mut m = Mask {
        adjust: LocalAdjustments { exposure: 1e30, contrast: -1e300, hue: 9999.0, amount: -5.0, recolor_r: 7.0, ..Default::default() },
        ..Default::default()
    };
    m.curve.master = vec![Point::new(-3.0, 1e300), Point::new(2.0, -1e300)];
    m.mixer.red.hue = 1e9;
    m.mixer.red.sat = -1e9;
    m
}

#[test]
fn a_mask_arriving_as_json_is_kept_in_range() {
    let s = DevelopSettings { masks: vec![extreme_mask()], ..Default::default() };
    for (how, got) in
        [("from_untrusted_json", DevelopSettings::from_untrusted_json(&s.to_json())), ("merged", DevelopSettings::default().merged(&s.to_json()))]
    {
        let m = &got.unwrap().masks[0];
        let a = &m.adjust;
        assert_eq!((a.exposure, a.contrast, a.hue, a.amount, a.recolor_r), (4.0, -100.0, 180.0, 0.0, 1.0), "{how}");
        assert!(m.curve.master.iter().all(|p| (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y)), "{how}: {:?}", m.curve.master);
        assert_eq!((m.mixer.red.hue, m.mixer.red.sat), (100.0, -100.0), "{how}");
    }
}

/// The limits themselves: a value at a limit is kept, one past it is held to it, and a value that is not a number is 0.
#[test]
fn the_local_adjustment_limits_are_exact() {
    let at = |f: fn(&mut LocalAdjustments, f64), v: f64| {
        let mut a = LocalAdjustments::default();
        f(&mut a, v);
        a.clamped()
    };
    assert_eq!(at(|a, v| a.exposure = v, 4.0).exposure, 4.0);
    assert_eq!(at(|a, v| a.exposure = v, 4.000001).exposure, 4.0);
    assert_eq!(at(|a, v| a.exposure = v, -4.000001).exposure, -4.0);
    assert_eq!(at(|a, v| a.amount = v, 200.0).amount, 200.0);
    assert_eq!(at(|a, v| a.amount = v, 200.5).amount, 200.0);
    assert_eq!(at(|a, v| a.color_hue = v, 360.0).color_hue, 360.0);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(at(|a, v| a.exposure = v, bad).exposure, 0.0, "{bad}");
        assert_eq!(at(|a, v| a.saturation = v, bad).saturation, 0.0, "{bad}");
    }
    // a default set of adjustments is untouched
    assert_eq!(LocalAdjustments::default().clamped(), LocalAdjustments::default());
}

#[test]
fn the_hsl_curves_eye_switches_the_curves_off() {
    let mut s = DevelopSettings::default();
    s.hsl_curves.sat = vec![Point::new(0.5, 1.0)];
    assert_eq!(s.effective().hsl_curves, s.hsl_curves, "on: the curves apply");
    s.set_section_enabled("hsl", false);
    assert_eq!(s.effective().hsl_curves, HslCurves::default(), "off: they do not");
    assert!(!s.hsl_curves.is_neutral(), "the stored curves are kept for when it is switched back on");
    // with no curves there is nothing to switch off: borrowed, not cloned
    let plain = DevelopSettings::default();
    let mut off = plain.clone();
    off.set_section_enabled("hsl", false);
    assert!(matches!(off.effective(), std::borrow::Cow::Borrowed(_)));
}

const HOSTILE: [f64; 5] = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300];

/// Every curve of a mask (master and each colour channel) and every band of its mixer (hue, saturation and
/// luminance of each), not only `master` and `red`: any value that is not a number, infinite or huge arrives in range.
#[test]
fn every_mask_curve_channel_and_mixer_band_is_kept_in_range_whatever_it_holds() {
    for bad in HOSTILE {
        let mut m = Mask::default();
        for channel in [&mut m.curve.master, &mut m.curve.red, &mut m.curve.green, &mut m.curve.blue] {
            channel.extend([Point::new(bad, 0.5), Point::new(0.5, bad), Point::new(bad, bad)]);
        }
        for band in [
            &mut m.mixer.red,
            &mut m.mixer.orange,
            &mut m.mixer.yellow,
            &mut m.mixer.green,
            &mut m.mixer.aqua,
            &mut m.mixer.blue,
            &mut m.mixer.purple,
            &mut m.mixer.magenta,
        ] {
            (band.hue, band.sat, band.lum) = (bad, bad, bad);
        }
        let mut s = DevelopSettings { masks: vec![m], ..Default::default() };
        let before = DevelopSettings::default();
        s.keep_in_range(&before);
        let m = &s.masks[0];
        for (name, channel) in [("master", &m.curve.master), ("red", &m.curve.red), ("green", &m.curve.green), ("blue", &m.curve.blue)] {
            assert_eq!(channel.len(), 3, "{name}: the points stay");
            assert!(channel.iter().all(|p| (0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y)), "{bad}: {name} {channel:?}");
        }
        for (i, band) in m.mixer.bands().iter().enumerate() {
            for v in [band.hue, band.sat, band.lum] {
                assert!((-100.0..=100.0).contains(&v), "{bad}: band {i} holds {v}");
            }
        }
    }
}

type Field = fn(&mut LocalAdjustments) -> &mut f64;

macro_rules! limits {
    ($(($f:ident, $lo:expr, $hi:expr)),* $(,)?) => {
        &[$((stringify!($f), (|a: &mut LocalAdjustments| &mut a.$f) as Field, $lo as f64, $hi as f64)),*]
    };
}

/// The range of every numeric field of a mask's adjustments, written out once with the number the sliders of the Mask panel
/// have (the panel's own test ties these to its specs): the one list the exact-limit test and the coverage check read.
const LOCAL_LIMITS: &[(&str, Field, f64, f64)] = limits![
    (exposure, -4, 4),
    (temp, -100, 100),
    (tint, -100, 100),
    (contrast, -100, 100),
    (highlights, -100, 100),
    (shadows, -100, 100),
    (whites, -100, 100),
    (blacks, -100, 100),
    (texture, -100, 100),
    (clarity, -100, 100),
    (dehaze, -100, 100),
    (saturation, -100, 100),
    (sharpness, -100, 100),
    (noise, -100, 100),
    (moire, -100, 100),
    (defringe, -100, 100),
    (lens_blur, 0, 100),
    (lens_blur_boost, 0, 100),
    (hue, -180, 180),
    (color_hue, 0, 360),
    (color_sat, 0, 100),
    (grade_shadows_hue, 0, 360),
    (grade_midtones_hue, 0, 360),
    (grade_highlights_hue, 0, 360),
    (grade_global_hue, 0, 360),
    (grade_shadows_sat, 0, 100),
    (grade_midtones_sat, 0, 100),
    (grade_highlights_sat, 0, 100),
    (grade_global_sat, 0, 100),
    (grade_shadows_lum, -100, 100),
    (grade_midtones_lum, -100, 100),
    (grade_highlights_lum, -100, 100),
    (grade_global_lum, -100, 100),
    (recolor, 0, 100),
    (recolor_range, -100, 100),
    (recolor_r, 0, 1),
    (recolor_g, 0, 1),
    (recolor_b, 0, 1),
    (recolor_from_r, 0, 1),
    (recolor_from_g, 0, 1),
    (recolor_from_b, 0, 1),
    (amount, 0, 200),
];

/// Every numeric field of a mask's adjustments has a row in [`LOCAL_LIMITS`] (found by walking the JSON of adjustments
/// that hold a number in every field, so a field added later without a row fails here), and holds exactly its range:
/// the value at either end is kept, one just past it is held to it, a huge one lands on the end, and one that is not a
/// number is 0.
#[test]
fn every_local_adjustment_field_is_held_to_exactly_its_range() {
    let mut all = LocalAdjustments::default();
    for (_, f, ..) in LOCAL_LIMITS {
        *f(&mut all) = 0.5;
    }
    let mut keys: Vec<String> =
        serde_json::to_value(all).unwrap().as_object().unwrap().iter().filter(|(_, v)| v.is_number()).map(|(k, _)| k.clone()).collect();
    let mut rows: Vec<String> = LOCAL_LIMITS.iter().map(|r| r.0.to_string()).collect();
    keys.sort();
    rows.sort();
    assert_eq!(keys, rows, "the table lists exactly the numeric fields");
    for (name, field, lo, hi) in LOCAL_LIMITS {
        let held = |v: f64| {
            let mut a = LocalAdjustments::default();
            *field(&mut a) = v;
            *field(&mut a.clamped())
        };
        let just = |v: f64| v.abs().max(1.0) * 1e-9;
        assert_eq!(held(*hi), *hi, "{name}: the top is kept");
        assert_eq!(held(*lo), *lo, "{name}: the bottom is kept");
        assert_eq!(held(*hi + just(*hi)), *hi, "{name}: just above the top");
        assert_eq!(held(*lo - just(*lo)), *lo, "{name}: just below the bottom");
        assert_eq!(held(1e300), *hi, "{name}: a huge value");
        assert_eq!(held(-1e300), *lo, "{name}: a hugely negative value");
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(held(bad), 0.0, "{name}: {bad}");
        }
    }
}

fn after(mut s: DevelopSettings) -> DevelopSettings {
    s.keep_in_range(&DevelopSettings::default());
    s
}

fn masked(f: impl FnOnce(&mut Mask)) -> DevelopSettings {
    let mut m = Mask::default();
    f(&mut m);
    DevelopSettings { masks: vec![m], ..Default::default() }
}

/// A mask's Refine Edges and Feather are 0..100 (where they are used, `masks::evaluate_one`), and 0 when not a number: at,
/// just inside and just past each end.
#[test]
fn a_masks_refine_and_feather_are_kept_to_0_to_100() {
    for (given, want) in
        [(-0.001, 0.0), (0.0, 0.0), (0.001, 0.001), (99.999, 99.999), (100.0, 100.0), (100.001, 100.0), (1e300, 100.0), (-1e300, 0.0)]
    {
        let s = after(masked(|m| (m.refine, m.feather) = (given, given)));
        assert_eq!((s.masks[0].refine, s.masks[0].feather), (want, want), "{given}");
    }
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let s = after(masked(|m| (m.refine, m.feather) = (bad, bad)));
        assert_eq!((s.masks[0].refine, s.masks[0].feather), (0.0, 0.0), "{bad}");
    }
}

fn hostile_point(v: f64) -> PointColor {
    PointColor {
        lum: v,
        chroma: v,
        hue: v,
        hue_shift: v,
        sat_shift: v,
        lum_shift: v,
        variance: v,
        hue_uniformity: v,
        sat_uniformity: v,
        lum_uniformity: v,
        range: v,
        hue_range: v,
        sat_range: v,
        lum_range: v,
    }
}

/// Every field of a Point Color sample (a mask's and the photo's own) is in the range the colour tools use it in whatever it
/// held, and a sample in range is untouched.
#[test]
fn point_color_samples_are_kept_in_range_in_a_mask_and_on_the_photo() {
    let in_range = |p: &PointColor| {
        let unit = |v: f64| (0.0..=1.0).contains(&v);
        let hundred = |v: f64| (0.0..=100.0).contains(&v);
        let signed = |v: f64| (-100.0..=100.0).contains(&v);
        unit(p.lum)
            && unit(p.chroma)
            && p.hue.is_finite()
            && (-360.0..=720.0).contains(&p.hue)
            && [p.hue_shift, p.sat_shift, p.lum_shift, p.variance].into_iter().all(signed)
            && [p.hue_uniformity, p.sat_uniformity, p.lum_uniformity, p.range, p.hue_range, p.sat_range, p.lum_range].into_iter().all(hundred)
    };
    for bad in HOSTILE {
        let s = after(DevelopSettings { point_colors: vec![hostile_point(bad)], ..masked(|m| m.point_colors = vec![hostile_point(bad)]) });
        assert!(in_range(&s.point_colors[0]), "{bad}: the photo's sample {:?}", s.point_colors[0]);
        assert!(in_range(&s.masks[0].point_colors[0]), "{bad}: the mask's sample {:?}", s.masks[0].point_colors[0]);
    }
    // a sample in range, at its limits, is kept exactly
    let edge = PointColor {
        lum: 1.0,
        chroma: 0.0,
        hue: 360.0,
        hue_shift: -100.0,
        sat_shift: 100.0,
        lum_shift: -100.0,
        variance: 100.0,
        hue_uniformity: 100.0,
        sat_uniformity: 0.0,
        lum_uniformity: 100.0,
        range: 0.0,
        hue_range: 100.0,
        sat_range: 0.0,
        lum_range: 100.0,
    };
    assert_eq!(edge.clamped(), edge);
    assert_eq!(PointColor::default().clamped(), PointColor::default());
    // just past each end of a range is held to it
    assert_eq!(PointColor { range: 100.001, ..Default::default() }.clamped().range, 100.0);
    assert_eq!(PointColor { variance: -100.001, ..Default::default() }.clamped().variance, -100.0);
    assert_eq!(PointColor { lum: 1.001, ..Default::default() }.clamped().lum, 1.0);
    // a stray hue wraps (the colour it names is the same), a hue in range stays
    assert_eq!(PointColor { hue: 1080.0 + 90.0, ..Default::default() }.clamped().hue, 90.0);
    assert_eq!(PointColor { hue: -45.0, ..Default::default() }.clamped().hue, -45.0);
}

/// A brush stroke's Feather, Flow and Density are 0..100 (not finite: the defaults), and its size is kept to a number of long
/// edges that covers any frame (a non-number is left for the renderer to skip), on a mask's brush and on Lens Blur's.
#[test]
fn brush_strokes_are_kept_in_range_in_a_mask_and_in_lens_blur() {
    let stroke = |v: f64| BrushStroke { size: v, feather: v, flow: v, density: v, ..Default::default() };
    let brush = |v: f64| {
        masked(|m| {
            m.components.push(MaskComponent {
                anchor: None,
                name: None,
                op: crate::MaskOp::Add,
                invert: false,
                shape: MaskShape::Brush { strokes: vec![stroke(v)] },
            })
        })
    };
    let strokes_of = |s: &DevelopSettings| match &s.masks[0].components[0].shape {
        MaskShape::Brush { strokes } => strokes[0].clone(),
        other => panic!("{other:?}"),
    };
    let d = BrushStroke::default();
    for (given, size, percent) in [
        (-0.5, 0.0, 0.0),
        (0.0, 0.0, 0.0),
        (0.5, 0.5, 0.5),
        (2.0, 2.0, 2.0),
        (2.001, 2.0, 2.001),
        (1e300, 2.0, 100.0),
        (100.0, 2.0, 100.0),
        (100.001, 2.0, 100.0),
    ] {
        let st = strokes_of(&after(brush(given)));
        assert_eq!((st.size, st.feather, st.flow, st.density), (size, percent, percent, percent), "{given}");
        // Lens Blur's Focus and Blur brushes are held the same way
        let mut s = DevelopSettings::default();
        s.lens_blur.focus_strokes = vec![stroke(given)];
        s.lens_blur.blur_strokes = vec![stroke(given)];
        let s = after(s);
        for st in [&s.lens_blur.focus_strokes[0], &s.lens_blur.blur_strokes[0]] {
            assert_eq!((st.size, st.feather, st.flow, st.density), (size, percent, percent, percent), "lens blur {given}");
        }
    }
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let st = strokes_of(&after(brush(bad)));
        assert_eq!((st.feather, st.flow, st.density), (d.feather, d.flow, d.density), "{bad}");
        assert!(!st.size.is_finite() || st.size == 2.0 || st.size == 0.0, "{bad}: size {}", st.size);
        if bad.is_nan() {
            assert!(st.size.is_nan(), "a NaN size is left for the renderer to skip");
        }
    }
}

/// The photo's own curve (and the HSL curves) are as NaN-safe as a mask's: a coordinate that is not a number is 0, not NaN.
#[test]
fn the_photos_curves_hold_no_nan_after_the_range_check() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300] {
        let mut s = DevelopSettings::default();
        for ch in [&mut s.curve.master, &mut s.curve.red, &mut s.curve.green, &mut s.curve.blue] {
            ch.extend([Point::new(bad, 0.5), Point::new(0.5, bad)]);
        }
        for ch in [&mut s.hsl_curves.hue, &mut s.hsl_curves.sat, &mut s.hsl_curves.lum] {
            ch.extend([Point::new(bad, 0.5), Point::new(0.5, bad)]);
        }
        let s = after(s);
        for p in [&s.curve.master, &s.curve.red, &s.curve.green, &s.curve.blue].into_iter().flatten() {
            assert!((0.0..=1.0).contains(&p.x) && (0.0..=1.0).contains(&p.y), "{bad}: {p:?}");
        }
        for p in [&s.hsl_curves.hue, &s.hsl_curves.sat, &s.hsl_curves.lum].into_iter().flatten() {
            assert!((0.0..=1.0).contains(&p.x) && (-1.0..=1.0).contains(&p.y), "{bad}: {p:?}");
        }
    }
}

/// The one clamp rule: inside is kept, the ends are kept, just past either end is held to it, a value that is not a number
/// is the fallback (never clamped into range), and a degenerate range (`lo == hi`) holds everything to its one value.
#[test]
fn clamp_finite_holds_to_the_range_and_substitutes_the_fallback() {
    use crate::clamp_finite;
    assert_eq!(clamp_finite(0.5, 0.0, 1.0, 9.0), 0.5);
    assert_eq!((clamp_finite(0.0, 0.0, 1.0, 9.0), clamp_finite(1.0, 0.0, 1.0, 9.0)), (0.0, 1.0));
    assert_eq!((clamp_finite(-1e-9, 0.0, 1.0, 9.0), clamp_finite(1.0 + 1e-9, 0.0, 1.0, 9.0)), (0.0, 1.0));
    assert_eq!((clamp_finite(1e300, 0.0, 1.0, 9.0), clamp_finite(-1e300, 0.0, 1.0, 9.0)), (1.0, 0.0));
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(clamp_finite(bad, 0.0, 1.0, 9.0), 9.0, "{bad}");
    }
    assert_eq!(clamp_finite(5.0, 2.0, 2.0, 9.0), 2.0);
}

/// A negative zero comes out as 0 whether it was held, kept or substituted (so equal values hash and write alike), and a
/// range ending at 0 keeps its end positive.
#[test]
fn clamp_finite_never_returns_a_negative_zero() {
    use crate::clamp_finite;
    let positive_zero = |v: f64| v == 0.0 && v.is_sign_positive();
    assert!(positive_zero(clamp_finite(-0.0, 0.0, 1.0, 9.0)), "-0 inside the range");
    assert!(positive_zero(clamp_finite(-0.0, -1.0, 1.0, 9.0)), "-0 in a range that spans 0");
    assert!(positive_zero(clamp_finite(-3.0, 0.0, 1.0, 9.0)), "held to a lower end of 0");
    assert!(positive_zero(clamp_finite(3.0, -1.0, 0.0, 9.0)), "held to an upper end of 0");
    assert!(positive_zero(clamp_finite(f64::NAN, 0.0, 1.0, -0.0)), "a fallback of -0");
    // (the sites that normalised by hand before, through the one rule)
    assert!(positive_zero(crate::controls::find("light.exposure").unwrap().clamp(-0.0)));
}

/// A Point Color sample's sliders are held to the ranges of the INDEXED control specs the sliders use (the one source: a
/// slider widened there is widened here): at either end kept, just past it held, not a number the slider's default; and
/// every spec of the family names a field of the sample (one that did not would be a control nothing clamps).
#[test]
fn point_color_ranges_are_the_ranges_of_the_indexed_control_specs() {
    use crate::controls::{INDEXED, point_color_field};
    let specs: Vec<_> = INDEXED.iter().filter(|c| c.id.starts_with("pointColor.")).collect();
    assert_eq!(specs.len(), 11, "the shifts, variance, uniformities and ranges");
    for spec in specs {
        let field = spec.id.strip_prefix("pointColor.").unwrap();
        let held = |v: f64| {
            let mut p = PointColor::default();
            *point_color_field(&mut p, field).unwrap_or_else(|| panic!("{} names no field", spec.id)) = v;
            *point_color_field(&mut p.clamped(), field).unwrap()
        };
        let just = |v: f64| v.abs().max(1.0) * 1e-9;
        assert_eq!(held(spec.max), spec.max, "{}", spec.id);
        assert_eq!(held(spec.min), spec.min, "{}", spec.id);
        assert_eq!(held(spec.max + just(spec.max)), spec.max, "{}: just above", spec.id);
        assert_eq!(held(spec.min - just(spec.min)), spec.min, "{}: just below", spec.id);
        assert_eq!(held(1e300), spec.max, "{}", spec.id);
        assert_eq!(held(-1e300), spec.min, "{}", spec.id);
        for bad in [f64::NAN, f64::INFINITY] {
            assert_eq!(held(bad), spec.default, "{}: {bad}", spec.id);
        }
    }
    // the sample's own colour: lightness and chroma 0..1 (the default's when not a number)
    let d = PointColor::default();
    for (given, want) in [(-0.001, 0.0), (0.0, 0.0), (1.0, 1.0), (1.001, 1.0)] {
        let p = PointColor { lum: given, chroma: given, ..Default::default() }.clamped();
        assert_eq!((p.lum, p.chroma), (want, want), "{given}");
    }
    let p = PointColor { lum: f64::NAN, chroma: f64::NAN, hue: f64::NAN, ..Default::default() }.clamped();
    assert_eq!((p.lum, p.chroma, p.hue), (d.lum, d.chroma, d.hue));
}

/// The hue window is wider than any slider (the one range not taken from the specs): -360..=720 is kept as it is, a hue
/// just outside it names the same colour wrapped into 0..360.
#[test]
fn a_point_colors_hue_window_edges() {
    let hue = |v: f64| PointColor { hue: v, ..Default::default() }.clamped().hue;
    assert_eq!((hue(-360.0), hue(720.0)), (-360.0, 720.0), "the edges are kept");
    assert_eq!((hue(-359.5), hue(719.5)), (-359.5, 719.5), "just inside");
    assert_eq!(hue(-360.5), 359.5, "just below: wrapped");
    assert_eq!(hue(720.5), 0.5, "just above: wrapped");
}

fn shaped(shape: MaskShape) -> MaskShape {
    let mut s = after(masked(|m| m.components.push(MaskComponent { anchor: None, name: None, op: crate::MaskOp::Add, invert: false, shape })));
    s.masks.remove(0).components.remove(0).shape
}

/// The limits of a mask shape's numbers are these numbers (the tests below take them symbolically, so a changed value would
/// pass them): a gradient point within sixteen photo-lengths, a radius within 64 (a circle this wide covers any frame from any
/// point within the point limit), a colour sample within 4 (HDR lightness reaches about 4), and the "no pin" place a colour
/// range keeps for an area that is not a number.
#[test]
fn the_mask_shape_limits_are_pinned() {
    use crate::{MASK_POINT_LIMIT, MASK_RADIUS_LIMIT, MASK_SAMPLE_LIMIT, UNKNOWN_COLOR_AREA};
    assert_eq!((MASK_POINT_LIMIT, MASK_RADIUS_LIMIT, MASK_SAMPLE_LIMIT), (16.0, 64.0, 4.0));
    // from a point at the limit in both axes, the far corner of a frame (about a long edge wide) is within the radius
    const { assert!(MASK_RADIUS_LIMIT > (MASK_POINT_LIMIT + 1.0) * std::f64::consts::SQRT_2) };
    let MaskShape::ColorRange { areas, .. } =
        shaped(MaskShape::ColorRange { samples: vec![[0.5, 0.0, 0.0]], refine: 50.0, areas: vec![[f64::NAN, 0.0, 0.5, f64::INFINITY]] })
    else {
        panic!()
    };
    assert_eq!(areas, [[UNKNOWN_COLOR_AREA[0], 0.0, 0.5, UNKNOWN_COLOR_AREA[0]]], "a coordinate that is not a number is the no-pin place");
}

/// A mask shape's numbers arrive in range: at the limit kept, past it held, a hostile value on the limit, and a value that is
/// not a number the neutral one. (The pipeline's own test evaluates the held shapes: their alpha is finite.)
#[test]
fn a_mask_shapes_numbers_are_kept_in_range() {
    use crate::{MASK_POINT_LIMIT as P, MASK_RADIUS_LIMIT as R, MASK_SAMPLE_LIMIT as S};
    // luminance range: bounds and falloffs 0..1
    for (given, want) in [(-0.001, 0.0), (0.0, 0.0), (1.0, 1.0), (1.001, 1.0), (1e300, 1.0), (-1e300, 0.0)] {
        let MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } =
            shaped(MaskShape::LuminanceRange { lo: given, hi: given, lo_feather: given, hi_feather: given })
        else {
            panic!()
        };
        assert_eq!((lo, hi, lo_feather, hi_feather), (want, want, want, want), "luminance {given}");
        let MaskShape::DepthRange { lo, hi, feather } = shaped(MaskShape::DepthRange { lo: given, hi: given, feather: given }) else { panic!() };
        assert_eq!((lo, hi, feather), (want, want, want), "depth {given}");
    }
    let MaskShape::LuminanceRange { lo, hi, lo_feather, hi_feather } =
        shaped(MaskShape::LuminanceRange { lo: f64::NAN, hi: f64::NAN, lo_feather: f64::NAN, hi_feather: f64::INFINITY })
    else {
        panic!()
    };
    assert_eq!((lo, hi, lo_feather, hi_feather), (0.0, 1.0, 0.1, 0.1));
    // gradients: points within the limit, radii 0..R, the angle within a turn, Feather 0..100
    for (given, want) in [(P, P), (P + 0.001, P), (-P - 0.001, -P), (1e300, P), (-1e300, -P), (0.5, 0.5)] {
        let MaskShape::Linear { start, end } = shaped(MaskShape::Linear { start: Point::new(given, given), end: Point::new(given, -given) }) else {
            panic!()
        };
        assert_eq!((start.x, start.y, end.x, end.y), (want, want, want, -want), "linear {given}");
        let MaskShape::Radial { center, .. } =
            shaped(MaskShape::Radial { center: Point::new(given, given), rx: 1.0, ry: 1.0, angle: 0.0, feather: 0.0, invert: false })
        else {
            panic!()
        };
        assert_eq!((center.x, center.y), (want, want), "radial {given}");
    }
    for (given, want) in [(-0.001, 0.0), (0.0, 0.0), (R, R), (R + 0.001, R), (1e300, R), (-1e300, 0.0)] {
        let MaskShape::Radial { rx, ry, .. } =
            shaped(MaskShape::Radial { center: Point::new(0.5, 0.5), rx: given, ry: given, angle: 0.0, feather: 0.0, invert: false })
        else {
            panic!()
        };
        assert_eq!((rx, ry), (want, want), "radius {given}");
    }
    for (given, want) in [(-0.001, 0.0), (100.0, 100.0), (100.001, 100.0), (1e300, 100.0)] {
        let MaskShape::Radial { feather, .. } =
            shaped(MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 1.0, ry: 1.0, angle: 0.0, feather: given, invert: false })
        else {
            panic!()
        };
        assert_eq!(feather, want, "feather {given}");
    }
    // (a rotation names the same orientation a turn later: kept as it is inside a turn, wrapped outside it)
    for (given, want) in
        [(0.0, 0.0), (359.0, 359.0), (-359.0, -359.0), (360.0, 0.0), (450.0, 90.0), (-450.0, -90.0), (f64::NAN, 0.0), (f64::INFINITY, 0.0)]
    {
        let MaskShape::Radial { angle, .. } =
            shaped(MaskShape::Radial { center: Point::new(0.5, 0.5), rx: 1.0, ry: 1.0, angle: given, feather: 0.0, invert: false })
        else {
            panic!()
        };
        assert_eq!(angle, want, "angle {given}");
        assert!(angle.is_finite());
    }
    // colour range: Refine 0..100, samples within S, pins within P (-1, "no pin", for a value that is not a number)
    for (given, refine, sample, pin) in [(-0.001, 0.0, -0.001, -0.001), (100.001, 100.0, S, P), (1e300, 100.0, S, P), (-1e300, 0.0, -S, -P)] {
        let MaskShape::ColorRange { samples, refine: r, areas } =
            shaped(MaskShape::ColorRange { samples: vec![[given, given, given]], refine: given, areas: vec![[given; 4]] })
        else {
            panic!()
        };
        assert_eq!(r, refine, "refine {given}");
        assert_eq!(samples[0], [sample; 3], "sample {given}");
        assert_eq!(areas[0], [pin; 4], "pin {given}");
    }
    let MaskShape::ColorRange { samples, areas, .. } = shaped(MaskShape::ColorRange {
        samples: vec![[S + 0.001, -S - 0.001, S], [f64::NAN, 0.0, 0.0]],
        refine: 50.0,
        areas: vec![[f64::NAN, P + 1.0, -P - 1.0, 0.5]],
    }) else {
        panic!()
    };
    assert_eq!((samples[0], samples[1]), ([S, -S, S], [0.0, 0.0, 0.0]));
    assert_eq!(areas[0], [-1.0, P, -P, 0.5]);
}

/// One key it cannot read costs that key, not the document: the others are kept, the dropped one is named with serde's
/// reason, and the settings are the readable keys over the defaults. A document that reads whole is untouched (nothing
/// dropped, the very document back), one that is not an object is still refused, and a key no field is named is no error.
#[test]
fn a_document_with_one_unreadable_key_keeps_the_others() {
    let mut s = DevelopSettings::default();
    s.effects.clarity = 30.0;
    s.detail.sharpen_amount = 55.0;
    let good = s.to_json();
    // whole and readable: nothing dropped, the document kept as it is
    let whole = DevelopSettings::from_untrusted_json_keeping_readable(&good).unwrap();
    assert!(whole.dropped.is_empty());
    assert_eq!(whole.kept, good);
    assert_eq!(whole.settings, DevelopSettings::from_untrusted_json(&good).unwrap());
    // one wrong-typed field in `light`
    let mut bad = good.clone();
    bad["light"]["exposure"] = serde_json::json!("bright");
    assert!(DevelopSettings::from_untrusted_json(&bad).is_err(), "the document does not read whole");
    let read = DevelopSettings::from_untrusted_json_keeping_readable(&bad).unwrap();
    assert_eq!(read.dropped.len(), 1, "{:?}", read.dropped);
    assert_eq!(read.dropped[0].0, "light");
    assert!(!read.dropped[0].1.is_empty(), "serde's reason is kept");
    assert_eq!((read.settings.effects.clarity, read.settings.detail.sharpen_amount), (30.0, 55.0), "the other sections are read");
    assert_eq!(read.settings.light, DevelopSettings::default().light, "the dropped one is at its default");
    assert!(read.kept.get("light").is_none() && read.kept.get("effects").is_some(), "{}", read.kept);
    // the keys that read are kept in the range check too
    let mut wild = bad.clone();
    wild["masks"] = serde_json::json!([{"adjust": {"exposure": 1e30}}]);
    let read = DevelopSettings::from_untrusted_json_keeping_readable(&wild).unwrap();
    assert_eq!(read.settings.masks[0].adjust.exposure, 4.0);
    // two bad keys, in the document's order
    let mut two = bad.clone();
    two["crop"] = serde_json::json!("whole");
    let names: Vec<_> = DevelopSettings::from_untrusted_json_keeping_readable(&two).unwrap().dropped.into_iter().map(|d| d.0).collect();
    assert_eq!(names.len(), 2);
    assert!(names.contains(&"light".to_string()) && names.contains(&"crop".to_string()), "{names:?}");
    // a key no field is named is no error, and does not count as dropped
    let mut extra = good.clone();
    extra["somethingNew"] = serde_json::json!({"a": 1});
    assert!(DevelopSettings::from_untrusted_json_keeping_readable(&extra).unwrap().dropped.is_empty());
    // nothing readable: the defaults, an empty `kept`, every key dropped
    let none = serde_json::json!({"light": "x", "effects": 5});
    let read = DevelopSettings::from_untrusted_json_keeping_readable(&none).unwrap();
    assert_eq!((read.settings, read.kept, read.dropped.len()), (DevelopSettings::default(), serde_json::json!({}), 2));
    // not an object: refused whole, as before
    for v in [serde_json::json!(5), serde_json::json!("x"), serde_json::Value::Null] {
        assert!(DevelopSettings::from_untrusted_json_keeping_readable(&v).is_err(), "{v}");
    }
}

/// A document with an unreadable key, applied to a photo's own settings: every key it could read takes the document's value
/// (a group it leaves out is a reset, since serialization omits a group at its default) and only the unreadable key keeps the
/// photo's own. The photo has a non-default Glow and Light; the document, written after Glow was reset, has an unreadable
/// Light. Read whole it would reset Glow; here Glow resets (not the photo's old value) and Light stays the photo's.
#[test]
fn an_unreadable_key_is_the_only_one_that_keeps_the_photos_own_value() {
    let mut photo = DevelopSettings::default();
    photo.glow.amount = 40.0;
    photo.light.exposure = 1.5;
    photo.effects.clarity = 10.0;
    let mut written = DevelopSettings::default();
    written.effects.clarity = 30.0;
    let mut doc = written.to_json();
    assert!(doc.get("glow").is_none(), "the document leaves a default group out");
    doc["light"] = serde_json::json!("bright");
    let read = DevelopSettings::from_untrusted_json_keeping_readable(&doc).unwrap();
    let dropped: Vec<String> = read.dropped.iter().map(|(k, _)| k.clone()).collect();
    assert_eq!(dropped, ["light"]);
    let merged = photo.merged_readable(&read.kept, &dropped).unwrap();
    assert_eq!(merged.glow, DevelopSettings::default().glow, "a group the document leaves out is reset");
    assert_eq!(merged.effects.clarity, 30.0, "a key it read takes its value");
    assert_eq!(merged.light.exposure, 1.5, "the unreadable key keeps the photo's own");
    // the all-readable case: nothing dropped, the document replaces everything
    let whole = DevelopSettings::from_untrusted_json_keeping_readable(&written.to_json()).unwrap();
    assert_eq!(photo.merged_readable(&whole.kept, &[]).unwrap(), written);
    // an unreadable key the photo has at its default is the default; nothing readable at all: only the dropped keys
    let mut fresh = DevelopSettings::default();
    fresh.glow.amount = 25.0;
    let merged = fresh.merged_readable(&serde_json::json!({}), &["light".to_string(), "glow".to_string()]).unwrap();
    assert_eq!((merged.glow.amount, merged.light), (25.0, DevelopSettings::default().light));
    let merged = fresh.merged_readable(&serde_json::json!({}), &[]).unwrap();
    assert_eq!(
        merged,
        DevelopSettings::from_untrusted_json(&serde_json::json!({})).unwrap(),
        "no key read and none dropped: everything is the document's, as a whole read of it gives (V1 without a process)"
    );
}

/// `process` is the one field a document reads differently from the defaults: settings saved on V1 leave it out, so a
/// whole read of such a document is V1, and the merge over the defaults (the latest process) must not move the photo.
/// A photo on V1 with an unreadable key stays on V1 and a photo on a later process keeps it (a `process` that is not a
/// number reads as V1 and is never itself unreadable).
#[test]
fn a_partly_readable_document_keeps_the_process_a_whole_read_gives() {
    let on = |process: ProcessVersion| DevelopSettings { process, ..DevelopSettings::default() };
    let latest = ProcessVersion::LATEST;
    assert_ne!(latest, ProcessVersion::V1, "the fixture needs a latest process that is not V1");
    for photo_process in [ProcessVersion::V1, latest] {
        for doc_process in [ProcessVersion::V1, latest] {
            let mut written = on(doc_process);
            written.effects.clarity = 30.0;
            let mut doc = written.to_json();
            assert_eq!(doc.get("process").is_some(), doc_process != ProcessVersion::V1, "V1 is left out of a document");
            doc["light"] = serde_json::json!("bright");
            let read = DevelopSettings::from_untrusted_json_keeping_readable(&doc).unwrap();
            let dropped: Vec<String> = read.dropped.iter().map(|(k, _)| k.clone()).collect();
            let merged = on(photo_process).merged_readable(&read.kept, &dropped).unwrap();
            assert_eq!(merged.process, doc_process, "the document's process is the photo's: photo on {photo_process:?}");
            assert_eq!(merged.effects.clarity, 30.0);
        }
    }
}

/// A curve point is held to the unit square, and a coordinate that is not a number is 0 (not the nearest bound: +infinity is 0,
/// like NaN): the one rule for the photo's curve and the masks'. At each end, just past it, and for every non-number.
#[test]
fn a_curve_point_is_held_to_the_unit_square_and_a_non_number_is_zero() {
    use crate::unit_point;
    let held = |x: f64, y: f64| {
        let p = unit_point(Point::new(x, y));
        (p.x, p.y)
    };
    assert_eq!(held(0.0, 1.0), (0.0, 1.0), "the ends are kept");
    assert_eq!(held(0.5, 0.25), (0.5, 0.25));
    assert_eq!(held(-1e-9, 1.0 + 1e-9), (0.0, 1.0), "just past the ends");
    assert_eq!(held(1e300, -1e300), (1.0, 0.0), "far past the ends");
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(held(bad, 0.5), (0.0, 0.5), "{bad} is 0, whichever way it points");
        assert_eq!(held(0.5, bad), (0.5, 0.0), "{bad}");
    }
}
