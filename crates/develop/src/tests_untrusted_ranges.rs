//! Settings that arrive as JSON (a sidecar, a preset, `develop.merge`) are brought into range, masks included, and
//! the HSL Curves section's eye is honoured.

use lcc_geom::Point;

use crate::{DevelopSettings, HslCurves, LocalAdjustments, Mask};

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
    let left_out = ["recolor", "recolor_r", "recolor_g", "recolor_b", "recolor_range", "recolor_from_r", "recolor_from_g", "recolor_from_b", "lens_blur", "lens_blur_boost"];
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
