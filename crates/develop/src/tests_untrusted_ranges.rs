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
