//! Settings that arrive as JSON (a sidecar, a preset, `develop.merge`) are brought into range, masks included, and
//! the HSL Curves section's eye is honoured.

use lcc_geom::Point;

use crate::{BrushStroke, DevelopSettings, HslCurves, LocalAdjustments, Mask, MaskComponent, MaskShape, PointColor};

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

/// Every numeric field of a mask's adjustments, found by walking its JSON (a field added later is covered without a
/// list to forget; the few the JSON leaves out while they are 0 are added by name), comes in finite and within the widest range any slider has (360, the colour hue) when it holds
/// 1e300 or -1e300; and the two ends of a field's range are the same two numbers however far past it the value was.
#[test]
fn every_local_adjustment_field_is_held_to_its_range_when_far_past_it() {
    let base = serde_json::to_value(LocalAdjustments::default()).unwrap();
    let mut keys: Vec<String> = base.as_object().unwrap().iter().filter(|(_, v)| v.is_number()).map(|(k, _)| k.clone()).collect();
    // (written only while they are not 0)
    let left_out = [
        "recolor",
        "recolor_r",
        "recolor_g",
        "recolor_b",
        "recolor_range",
        "recolor_from_r",
        "recolor_from_g",
        "recolor_from_b",
        "lens_blur",
        "lens_blur_boost",
    ];
    keys.extend(left_out.iter().filter(|k| base.get(**k).is_none()).map(|k| k.to_string()));
    assert!(keys.len() >= 40, "the walk finds the numeric fields: {}", keys.len());
    for key in keys {
        let mut ends = Vec::new();
        for huge in [1e300, -1e300] {
            let mut j = base.clone();
            j[&key] = serde_json::json!(huge);
            let a: LocalAdjustments = serde_json::from_value(j).unwrap();
            let got = serde_json::to_value(a.clamped()).unwrap()[&key].as_f64().unwrap_or(0.0);
            assert!(got.is_finite() && got.abs() <= 360.0, "{key}: {huge} became {got}");
            ends.push(got);
        }
        // (the ends: below and above any value a slider holds, so the higher end is not below the lower one)
        assert!(ends[0] >= ends[1], "{key}: {ends:?}");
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
