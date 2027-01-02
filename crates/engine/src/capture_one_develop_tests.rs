use super::*;

fn row(v: Value) -> Row {
    serde_json::from_value(v).unwrap()
}

fn layers(adjustment: Value, default: Value) -> Layers {
    Layers { adjustment: row(adjustment), default: row(default), ..Default::default() }
}

fn round(v: &Value) -> f64 {
    (v.as_f64().unwrap() * 1e9).round() / 1e9
}

fn rect(p: &Value) -> [f64; 4] {
    let r = &p["crop"]["geometry"]["rect"];
    [round(&r["x0"]), round(&r["y0"]), round(&r["x1"]), round(&r["y1"])]
}

#[test]
fn columns_belong_to_the_tool_with_the_longest_prefix() {
    assert_eq!(tool_of("ZLENSLCCLIGHTFALLOFFAMOUNT"), Some("LCC"));
    assert_eq!(tool_of("ZLENSLIGHTFALLOFF"), Some("Lens Correction"));
    assert_eq!(tool_of("ZGRADATIONCURVEY"), Some("Luma curve"));
    assert_eq!(tool_of("ZGRADATIONCURVERED"), Some("Curve"));
    assert_eq!(tool_of("ZBWLIGHTTONEHUE"), Some("Black & White"));
    assert_eq!(tool_of("ZCLARITYSTRUCTURE"), Some("Structure"));
    assert_eq!((tool_of("ZCLARITY"), tool_of("ZCLARITYMETHOD")), (Some("Clarity"), Some("Clarity method")));
    assert_eq!(
        ["ZHIGHLIGHTRECOVERY", "ZSHADOWRECOVERY", "ZWHITERECOVERY", "ZBLACKRECOVERY"].map(tool_of),
        [Some("Highlight"), Some("Shadow"), Some("White"), Some("Black")]
    );
    // imported, computed by Capture One, bookkeeping, the ICC profile: never reported
    for column in ["ZEXPOSURE", "ZCROP", "ZCALCULATEDDEHAZECOLOR", "ZLENSDEFAULTCHROMABR", "ZNAME", "ZICCPROFILE", "ZBRUSHSIZE"] {
        assert_eq!(tool_of(column), None, "{column}");
    }
}

#[test]
fn stored_values_compare_as_numbers() {
    assert!(same(&json!("1.852;1.000;1.426"), &json!("1.852000;1.000000;1.426000")));
    assert!(!same(&json!("1.852;1.000;1.426"), &json!("1.852;1.000;1.500")));
    assert!(same(&json!(0.0), &json!(0)));
    assert!(same(&json!("ExampleX1-Auto.fcrv"), &json!("ExampleX1-Auto.fcrv")));
    assert!(!same(&json!("1;2"), &json!("1;2;3")));
    // hostile lists are no numbers, never a panic
    for bad in ["", ";;;", "nan;1", "inf", "1e999", "x,y"] {
        assert_eq!(numbers(bad), None, "{bad}");
    }
    assert_eq!(numbers(&"1;".repeat(10_000)), None, "a huge list is no list");
}

#[test]
fn only_what_differs_from_the_default_is_the_variants() {
    let l = layers(
        json!({"ZEXPOSURE": 0.5, "ZBRIGHTNESS": 0, "ZDEHAZEAMOUNT": 10, "ZFLIP": 0, "ZROTATION": null}),
        json!({"ZEXPOSURE": 0, "ZBRIGHTNESS": 0, "ZDEHAZEAMOUNT": 0, "ZFLIP": 0, "ZROTATION": 90}),
    );
    let d = develop_of(&l, [6000.0, 4000.0], ("", ""));
    assert_eq!(d.exposure, Some(0.5));
    assert_eq!(d.flip, None);
    // a portrait the user didn't turn: the camera's orientation, nothing to do
    assert_eq!((d.rotation, d.camera_rotation), (90.0, 90.0));
    // Brightness set back to its default is not used; Dehaze is (and isn't imported)
    assert_eq!(d.not_imported, vec!["Dehaze"]);
    assert!(d.sliders.is_empty());
    assert!(!d.is_empty());
    let untouched = develop_of(&layers(json!({"ZEXPOSURE": 0}), json!({"ZEXPOSURE": 0, "ZROTATION": 90})), [6000.0, 4000.0], ("", ""));
    assert!(untouched.is_empty() && untouched.not_imported.is_empty());
}

#[test]
fn a_style_counts_where_the_adjustment_layer_is_empty() {
    let mut l = layers(json!({"ZEXPOSURE": 1.0}), json!({"ZEXPOSURE": 0, "ZLENSLCC": null}));
    l.styles = vec![(1, row(json!({"ZEXPOSURE": -1.0, "ZLENSLCC": "0123abcd"})))];
    l.local = 2;
    let d = develop_of(&l, [6000.0, 4000.0], ("", ""));
    assert_eq!(d.exposure, Some(1.0), "the adjustment layer wins over a style");
    assert_eq!(d.not_imported, vec!["LCC", "Local adjustment layers"]);
}

#[test]
fn a_crop_without_a_turn_is_its_rectangle() {
    let d =
        CaptureOneDevelop { crop: Some([2760.0, 1840.0, 5520.0, 3105.0]), size: [5520.0, 3680.0], aspect: Some("16x9".into()), ..Default::default() };
    let (p, skipped) = partial(&d, crate::crs::Target::RawAbsolute, None);
    assert!(skipped.is_empty(), "{skipped:?}");
    let top = (3680.0 - 3105.0) / 2.0 / 3680.0;
    assert_eq!(rect(&p), [0.0, round(&json!(top)), 1.0, round(&json!(1.0 - top))]);
    assert_eq!(p["crop"]["aspect"], json!([16, 9]));
    assert_eq!(p["crop"]["geometry"]["angle"], json!(0.0));
    assert!(p.get("orientation").is_none());
}

/// A quarter turn the user made becomes the photo's orientation; the camera's own (a portrait) is the file's and
/// adds nothing. Either way the crop's centre is on the stored image and its size in the shown frame.
#[test]
fn quarter_turns_and_portraits() {
    let crop = Some([4500.0, 1000.0, 1000.0, 3000.0]);
    let size = [6000.0, 4000.0];
    // turned a quarter by the user: (x, y) on the stored image → (h − y, x) shown, 4000 × 6000
    let user = CaptureOneDevelop { rotation: 90.0 * ROTATION_SIGN, crop, size, aspect: Some("1x3".into()), ..Default::default() };
    let (p, _) = partial(&user, crate::crs::Target::RawAbsolute, None);
    assert_eq!(p["orientation"], json!("Rotate90"));
    let (u, v) = (4000.0 - 1000.0, 4500.0);
    assert_eq!(rect(&p), [(u - 500.0) / 4000.0, (v - 1500.0) / 6000.0, (u + 500.0) / 4000.0, (v + 1500.0) / 6000.0].map(|x| round(&json!(x))));
    assert_eq!(p["crop"]["aspect"], json!([1, 3]), "a portrait crop keeps a portrait aspect");
    // a portrait camera orientation: the same crop, no orientation of the user's
    let portrait = CaptureOneDevelop { camera_rotation: 90.0 * ROTATION_SIGN, ..user.clone() };
    let (q, _) = partial(&portrait, crate::crs::Target::RawAbsolute, None);
    assert!(q.get("orientation").is_none(), "{q}");
    assert_eq!(rect(&q), rect(&p));
    // a whole turn the other way round, and half a turn
    let back = CaptureOneDevelop { rotation: -90.0 * ROTATION_SIGN, crop: None, ..user.clone() };
    assert_eq!(partial(&back, crate::crs::Target::RawAbsolute, None).0["orientation"], json!("Rotate270"));
    let half = CaptureOneDevelop { rotation: 180.0, crop: None, ..user };
    assert_eq!(partial(&half, crate::crs::Target::RawAbsolute, None).0["orientation"], json!("Rotate180"));
}

#[test]
fn a_straighten_angle_turns_the_crop_about_the_centre() {
    let size = [6000.0, 4000.0];
    // a centred crop stays centred whatever the angle
    let d = CaptureOneDevelop { rotation: 2.0, crop: Some([3000.0, 2000.0, 5000.0, 3000.0]), size, ..Default::default() };
    let (p, _) = partial(&d, crate::crs::Target::RawAbsolute, None);
    assert_eq!(round(&p["crop"]["geometry"]["angle"]), 2.0 * ROTATION_SIGN);
    assert_eq!(rect(&p), [500.0 / 6000.0, 0.125, 5500.0 / 6000.0, 0.875].map(|x| round(&json!(x))));
    // an off-centre one moves round it
    let off = CaptureOneDevelop { crop: Some([4000.0, 2000.0, 1000.0, 1000.0]), ..d.clone() };
    let (q, _) = partial(&off, crate::crs::Target::RawAbsolute, None);
    let [x0, y0, x1, y1] = rect(&q);
    let (cx, cy) = ((x0 + x1) / 2.0 * 6000.0, (y0 + y1) / 2.0 * 4000.0);
    let a = (2.0 * ROTATION_SIGN).to_radians();
    assert!((cx - (3000.0 + 1000.0 * a.cos())).abs() < 1e-6 && (cy - (2000.0 + 1000.0 * a.sin())).abs() < 1e-6, "{cx} {cy}");
    // 91.5° is a quarter turn and 1.5°
    let turned = CaptureOneDevelop { rotation: 91.5, crop: None, ..d };
    let (t, _) = partial(&turned, crate::crs::Target::RawAbsolute, None);
    assert_eq!(round(&t["crop"]["geometry"]["angle"]), 1.5 * ROTATION_SIGN);
    assert_eq!(t["crop"]["geometry"]["rect"], json!({"x0": 0.0, "y0": 0.0, "x1": 1.0, "y1": 1.0}));
}

#[test]
fn flips_and_crops_that_are_not_ones() {
    let d = |flip: i64| CaptureOneDevelop { flip: Some(flip), ..Default::default() };
    assert_eq!(partial(&d(1), crate::crs::Target::RawAbsolute, None).0["crop"]["flip_h"], json!(true));
    assert_eq!(partial(&d(2), crate::crs::Target::RawAbsolute, None).0["crop"]["flip_v"], json!(true));
    assert_eq!(partial(&d(7), crate::crs::Target::RawAbsolute, None).1, vec!["Flip"]);
    // a crop wholly outside the image is reported, not a zero-size crop
    let outside = CaptureOneDevelop { crop: Some([-5000.0, -5000.0, 100.0, 100.0]), size: [6000.0, 4000.0], ..Default::default() };
    let (p, skipped) = partial(&outside, crate::crs::Target::RawAbsolute, None);
    assert!(p.get("crop").is_none() && skipped == vec!["Crop (outside the image)"], "{p} {skipped:?}");
    for bad in [json!("1;2;3"), json!("1;2;0;5"), json!("a;b;c;d"), json!(5), json!("nan;1;2;3")] {
        assert_eq!(crop_of(&bad), None, "{bad}");
    }
    // an image of no size has no crop to place
    let no_size = CaptureOneDevelop { crop: Some([1.0, 1.0, 1.0, 1.0]), ..Default::default() };
    assert!(partial(&no_size, crate::crs::Target::RawAbsolute, None).0.get("crop").is_none());
}

#[test]
fn aspect_names() {
    assert_eq!(aspect_of("16x9", false), Some((16, 9)));
    assert_eq!(aspect_of("16x9", true), Some((9, 16)));
    assert_eq!(aspect_of("4x5", false), Some((5, 4)));
    assert_eq!(aspect_of("1x1 (Square)", true), Some((1, 1)));
    for none in ["Original", "Unconstrained", "", "0x5", "99999x1", "x"] {
        assert_eq!(aspect_of(none, false), None, "{none}");
    }
}

/// A camera the app has matrices for (any one: the conversion is the same for all).
fn camera() -> lcc_camdb::Entry {
    lcc_camdb::entries().into_iter().find(|e| lcc_raw::color::has_matrix(&e.color_data())).expect("a camera with matrices")
}

#[test]
fn white_balance_is_capture_ones_change_from_as_shot() {
    let entry = camera();
    let as_shot = kelvin(Some(&entry), [2.0, 1.0, 1.4]).unwrap();
    let warmer = kelvin(Some(&entry), [2.2, 1.0, 1.2]).unwrap();
    assert!(warmer.0 > as_shot.0, "less blue gain is a warmer white balance: {warmer:?} {as_shot:?}");
    let w = White { temp: warmer.0, tint: warmer.1, as_shot_temp: as_shot.0, as_shot_tint: as_shot.1 };
    let d = CaptureOneDevelop { white: Some(w), ..Default::default() };
    // without the file's as-shot white: the Kelvin through the camera's matrices
    let (p, _) = partial(&d, crate::crs::Target::RawAbsolute, None);
    assert_eq!((p["wb"]["mode"].as_str(), p["wb"]["scale"].as_str()), (Some("custom"), Some("kelvin")));
    assert!((p["wb"]["temp"].as_f64().unwrap() - warmer.0).abs() < 1e-6);
    // with it: the same change from the file's white (a white left as shot stays exactly as shot)
    let file = (5000.0, 3.0);
    let (q, _) = partial(&d, crate::crs::Target::RawAbsolute, Some(file));
    let expected = 1e6 / (1e6 / file.0 + 1e6 / warmer.0 - 1e6 / as_shot.0);
    assert!((q["wb"]["temp"].as_f64().unwrap() - expected).abs() < 1e-6, "{q}");
    assert!((q["wb"]["tint"].as_f64().unwrap() - (3.0 + warmer.1 - as_shot.1)).abs() < 1e-9);
    let unchanged = CaptureOneDevelop { white: Some(White { temp: as_shot.0, tint: as_shot.1, ..w }), ..Default::default() };
    let (u, _) = partial(&unchanged, crate::crs::Target::RawAbsolute, Some(file));
    assert!((u["wb"]["temp"].as_f64().unwrap() - file.0).abs() < 1e-6 && (u["wb"]["tint"].as_f64().unwrap() - file.1).abs() < 1e-9);
    // a raw edited relative to its as-shot look gets the relative scale; a rendered file none
    let (r, _) = partial(&d, crate::crs::Target::RawRelative, None);
    assert!(r["wb"]["temp"].as_f64().unwrap() > 6500.0 && r["wb"].get("scale").is_none(), "{r}");
    let (none, skipped) = partial(&d, crate::crs::Target::Rendered, None);
    assert!(none.get("wb").is_none() && skipped == vec!["White Balance (not a raw file)"]);
}

/// Gains are read as the app reads a raw's own: through the camera's matrices when it has them, else as a raw
/// without colour tags. A rendered file (Capture One names its format, not a camera) has no gains to read.
#[test]
fn white_balance_reads_as_the_app_reads_a_raws_gains() {
    let entry = camera();
    let l = layers(json!({"ZWHITEBALANCE": "2.200;1.000;1.200"}), json!({"ZWHITEBALANCE": "2.000000;1.000000;1.400000"}));
    let d = develop_of(&l, [6000.0, 4000.0], (&entry.make, &entry.model));
    let w = d.white.expect("a white balance");
    assert!(w.temp > w.as_shot_temp, "{w:?}");
    assert_eq!((w.temp, w.tint), kelvin(Some(&entry), [2.2, 1.0, 1.2]).unwrap());
    assert!(d.not_imported.is_empty());
    // a camera without matrices: the white a raw without colour tags gives, as the app reads its own gains
    let unknown = develop_of(&l, [6000.0, 4000.0], ("NO SUCH MAKER", "NO SUCH CAMERA 9"));
    let none = lcc_color::cct::xy_to_temp_tint(lcc_raw::color::as_shot_white_of(&lcc_raw::ColorData::default(), Some([2.2, 1.0, 1.2])));
    assert_eq!(unknown.white.map(|w| (w.temp, w.tint)), Some(none));
    assert!(unknown.not_imported.is_empty());
    let rendered = develop_of(&l, [6000.0, 4000.0], ("", ""));
    assert_eq!((rendered.white, rendered.not_imported), (None, vec!["White Balance (not a raw file)".to_string()]));
    // gains that aren't gains are no white balance
    for bad in ["0;1;1", "-1;1;1", "1;1", "1e9;1;1", "x;y;z"] {
        assert_eq!(gains(&json!(bad)), None, "{bad}");
    }
}

/// The settings `d` gives a photo, through the same merge the catalog import uses.
fn applied(d: &CaptureOneDevelop) -> (lcc_develop::DevelopSettings, Vec<String>) {
    let (p, skipped) = partial(d, crate::crs::Target::RawAbsolute, None);
    (lcc_develop::apply_partial(&lcc_develop::DevelopSettings::default(), &p, 1.0), skipped)
}

fn tone_defaults() -> Value {
    json!({"ZCONTRAST": 0, "ZBRIGHTNESS": 0, "ZSATURATION": 0, "ZHIGHLIGHTRECOVERY": 0, "ZSHADOWRECOVERY": 0,
           "ZWHITERECOVERY": 0, "ZBLACKRECOVERY": 0, "ZCLARITY": 0, "ZCLARITYSTRUCTURE": 0, "ZCLARITYMETHOD": 1})
}

/// Brightness, a negative Highlight, Shadow and Saturation have measured scales; the others are reported (no guessed
/// factor): Contrast, White, Black, Clarity, Structure and the positive Highlight.
#[test]
fn measured_sliders_come_across_on_the_apps_scale_and_the_others_are_reported() {
    let l = layers(
        json!({"ZCONTRAST": 20, "ZBRIGHTNESS": "-10", "ZSATURATION": 15, "ZHIGHLIGHTRECOVERY": -60, "ZSHADOWRECOVERY": -40,
               "ZWHITERECOVERY": -10, "ZBLACKRECOVERY": 10, "ZCLARITY": 30, "ZCLARITYSTRUCTURE": -25, "ZCLARITYMETHOD": 2}),
        tone_defaults(),
    );
    let d = develop_of(&l, [6000.0, 4000.0], ("", ""));
    assert_eq!(d.not_imported, vec!["Black", "Clarity", "Clarity method", "Contrast", "Structure", "White"]);
    assert_eq!(d.sliders.keys().collect::<Vec<_>>(), ["light.brightness", "light.highlights", "light.shadows"]);
    assert_eq!(d.saturation, Some(15.0));
    assert!(!d.is_empty());
    let (s, skipped) = applied(&d);
    assert_eq!(skipped, d.not_imported);
    assert_eq!(s.light.brightness, -20.0, "Capture One's ±50 doubled; a number written as text is read");
    assert_eq!(s.light.highlights, -60.0, "a negative Highlight is taken as it is");
    assert_eq!(s.light.shadows, -48.0, "a negative Shadow needs a fifth more");
    assert_eq!((s.color.saturation, s.color.vibrance), (0.0, 27.0), "a positive Saturation on a raw becomes Vibrance by the table");
    // nothing else moved: the unmeasured sliders have no factor
    let others = (s.light.contrast, s.light.whites, s.light.blacks, s.effects.clarity, s.effects.texture);
    assert_eq!(others, (0.0, 0.0, 0.0, 0.0, 0.0));
}

/// A negative Highlight is imported one to one, a negative Shadow 1.2 times and a positive Shadow twice (held to the
/// range: at 50 and up); a positive Highlight reaches further in Capture One than the app's slider can and is
/// reported, whatever the file.
#[test]
fn highlight_and_shadow_are_imported_by_sign() {
    let cases = [
        // (Highlight, Shadow) -> (app Highlights, app Shadows)
        ((-100.0, -100.0), (Some(-100.0), Some(-100.0))),
        ((-50.0, -25.0), (Some(-50.0), Some(-30.0))),
        ((-1.0, -90.0), (Some(-1.0), Some(-100.0))),
        ((60.0, 10.0), (None, Some(20.0))),
        ((87.0, 25.0), (None, Some(50.0))),
        ((30.0, 49.0), (None, Some(98.0))),
        ((30.0, 50.0), (None, Some(100.0))),
        ((30.0, 51.0), (None, Some(100.0))),
        ((30.0, 100.0), (None, Some(100.0))),
    ];
    for ((highlight, shadow), (want_h, want_s)) in cases {
        let l = layers(json!({"ZHIGHLIGHTRECOVERY": highlight, "ZSHADOWRECOVERY": shadow}), tone_defaults());
        let d = develop_of(&l, [6000.0, 4000.0], ("EXAMPLE CORP", "EXAMPLE X1"));
        for rendered in [false, true] {
            let (p, skipped) = partial_for(&d, crate::crs::Target::RawAbsolute, None, rendered);
            let got = |name: &str| p["light"].get(name).and_then(Value::as_f64);
            assert_eq!((got("highlights"), got("shadows")), (want_h, want_s), "{highlight}/{shadow} rendered {rendered}");
            let mut expected = Vec::new();
            if want_h.is_none() {
                expected.push("Highlight (positive values)");
            }
            if want_s.is_none() {
                expected.push("Shadow (positive values)");
            }
            assert_eq!(skipped, expected, "{highlight}/{shadow}");
        }
        assert_eq!((approximate(&d, false).highlight, approximate(&d, true).highlight), (want_h.is_some(), want_h.is_some()));
        assert_eq!(approximate(&d, false).shadow, shadow > 0.0, "{shadow}");
    }
    // a sign change at zero: a tiny value is no setting
    let l = layers(json!({"ZHIGHLIGHTRECOVERY": 0.0005, "ZSHADOWRECOVERY": -0.0005}), tone_defaults());
    assert!(develop_of(&l, [6000.0, 4000.0], ("", "")).is_empty());
}

/// Capture One's positive Saturation is the app's Vibrance on a raw (a table through the fits, linear between its
/// points and from 0 at 0) and nothing on a rendered file; its negative Saturation is the app's, one to one.
#[test]
fn saturation_is_imported_by_sign_and_file() {
    // the table: its points, between them, at the ends
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    for (saturation, vibrance) in [(0.0, 0.0), (12.5, 22.5), (25.0, 45.0), (37.5, 62.5), (50.0, 80.0), (75.0, 90.0), (100.0, 100.0), (150.0, 100.0)] {
        assert!(near(vibrance_for_saturation(saturation), vibrance), "{saturation}");
    }
    let table: Vec<f64> = (0..=100).map(|s| vibrance_for_saturation(f64::from(s))).collect();
    assert!(table.windows(2).all(|w| w[1] > w[0] || (w[1] == 100.0 && w[0] == 100.0)), "monotone");
    for (stored, raw, rendered) in [
        (-100.0, (Some(("saturation", -100.0)), vec![]), (Some(("saturation", -100.0)), vec![])),
        (-50.0, (Some(("saturation", -50.0)), vec![]), (Some(("saturation", -50.0)), vec![])),
        (25.0, (Some(("vibrance", 45.0)), vec![]), (None, vec!["Saturation (positive values)"])),
        (50.0, (Some(("vibrance", 80.0)), vec![]), (None, vec!["Saturation (positive values)"])),
        (100.0, (Some(("vibrance", 100.0)), vec![]), (None, vec!["Saturation (positive values)"])),
    ] {
        let l = layers(json!({"ZSATURATION": stored}), tone_defaults());
        let d = develop_of(&l, [6000.0, 4000.0], ("", ""));
        assert_eq!(d.saturation, Some(stored));
        assert!(d.not_imported.is_empty(), "the file decides, not the reader: {d:?}");
        for (rendered_file, (want, want_skipped)) in [(false, &raw), (true, &rendered)] {
            let (p, skipped) = partial_for(&d, crate::crs::Target::RawAbsolute, None, rendered_file);
            let color = p.get("color").and_then(Value::as_object);
            match want {
                Some((name, value)) => {
                    let m = color.expect("a colour group");
                    assert_eq!(m.len(), 1, "only the one slider: {p}");
                    assert!(near(m[*name].as_f64().unwrap(), *value), "{stored} rendered {rendered_file}: {p}");
                }
                None => assert!(color.is_none(), "nothing for a positive Saturation on a rendered file: {p}"),
            }
            assert_eq!(skipped, *want_skipped, "{stored} rendered {rendered_file}");
        }
    }
    // what is approximate: positive on a raw (as Vibrance), negative on a rendered file
    let at = |v: f64, rendered: bool| {
        let d = develop_of(&layers(json!({"ZSATURATION": v}), tone_defaults()), [6000.0, 4000.0], ("", ""));
        let a = approximate(&d, rendered);
        (a.saturation_as_vibrance, a.saturation_rendered)
    };
    assert_eq!((at(30.0, false), at(30.0, true)), ((true, false), (false, false)));
    assert_eq!((at(-30.0, false), at(-30.0, true)), ((false, false), (false, true)));
}

/// Capture One can save these sliders as the camera's defaults: the effective value applies, as for Brightness.
#[test]
fn highlight_shadow_and_saturation_defaults_of_the_camera_apply() {
    let l = layers(json!({}), json!({"ZHIGHLIGHTRECOVERY": -30, "ZSHADOWRECOVERY": -20, "ZSATURATION": -10}));
    let d = develop_of(&l, [6000.0, 4000.0], ("", ""));
    let (p, _) = partial_for(&d, crate::crs::Target::RawAbsolute, None, false);
    assert_eq!(
        (p["light"]["highlights"].as_f64(), p["light"]["shadows"].as_f64(), p["color"]["saturation"].as_f64()),
        (Some(-30.0), Some(-24.0), Some(-10.0))
    );
    assert!(default_applies(&row(json!({"ZHIGHLIGHTRECOVERY": -30}))) && default_applies(&row(json!({"ZSHADOWRECOVERY": 5}))));
    assert!(default_applies(&row(json!({"ZSATURATION": 7}))));
    assert!(!default_applies(&row(json!({"ZHIGHLIGHTRECOVERY": 0, "ZSHADOWRECOVERY": 0, "ZSATURATION": 0, "ZCONTRAST": 20}))));
}

#[test]
fn curves_become_point_curves() {
    let l = layers(
        json!({"ZGRADATIONCURVE": "0,0;0.25,0.18;0.75,0.82;1,1", "ZGRADATIONCURVERED": "0,0;128,140;255,255",
               "ZGRADATIONCURVEBLUE": "0,0;1,1", "ZGRADATIONCURVEY": "0,0;0.5,0.6;1,1"}),
        json!({"ZGRADATIONCURVE": "0,0;1,1", "ZGRADATIONCURVERED": "0,0;1,1", "ZGRADATIONCURVEBLUE": "0,0;0.5,0.5", "ZGRADATIONCURVEY": "0,0;1,1"}),
    );
    let d = develop_of(&l, [6000.0, 4000.0], ("", ""));
    assert_eq!(d.not_imported, vec!["Luma curve"]);
    let (s, _) = applied(&d);
    assert_eq!(s.curve.master.len(), 4);
    let mid = s.curve.master.iter().find(|p| (p.x - 0.25).abs() < 1e-9).unwrap();
    assert!(mid.y < 0.25, "an S curve darkens the quarter tones");
    assert!(s.curve.red.iter().any(|p| p.y > p.x), "a 0..255 curve is read on its scale");
    assert!(lcc_develop::ToneCurve::point_curve_is_identity(&s.curve.blue), "a straight line changes nothing");
}

/// Capture One writes four slots, `red;green;blue;master` (the master edit of a catalog is `0.000;0.000;0.000;0.078`),
/// and the midtone as the tool's own signed value (0 neutral; the default layer holds `0.000;0.000;0.000;0.000`).
#[test]
fn levels_per_channel_in_the_stored_slot_order() {
    let l = layers(
        json!({"ZLEVELSSHADOW": "0.1;0;0.2;0", "ZLEVELSHIGHLIGHT": "1;0.9;1;0.8", "ZMIDTONE": "0;0;0;0.4", "ZLEVELSTARGETHIGHLIGHT": "1;1;1;0.98"}),
        levels_neutral(),
    );
    let d = develop_of(&l, [6000.0, 4000.0], ("", ""));
    assert!(d.not_imported.is_empty() && !d.levels_unreadable && !d.levels_too_close, "{d:?}");
    let (s, _) = applied(&d);
    let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
    assert!(near(s.levels.red.black, 25.5) && near(s.levels.blue.black, 51.0) && s.levels.green.black == 0.0);
    assert!(near(s.levels.green.white, 229.5) && s.levels.red.white == 255.0);
    let m = s.levels.master;
    assert!(m.black == 0.0 && near(m.white, 204.0) && m.midtone == 0.4 && near(m.out_white, 249.9), "{m:?}");
    assert_eq!(s.levels.red.midtone, 0.0);
}

/// Hostile stored values: never a panic, never a guessed setting; the tool is reported instead.
#[test]
fn unreadable_tool_values_are_reported() {
    let cases: &[(&str, Value, &str)] = &[
        ("ZGRADATIONCURVE", json!("0,0;1"), "Curve"),
        ("ZGRADATIONCURVE", json!("0,0;0.5,0.2;0.5,0.8;1,1"), "Curve"),
        ("ZGRADATIONCURVE", json!("0,0;900,3"), "Curve"),
        ("ZGRADATIONCURVE", json!("-1,0;1,1"), "Curve"),
        ("ZGRADATIONCURVE", json!("nan,0;1,1"), "Curve"),
        ("ZGRADATIONCURVE", json!(format!("0,0;{}1,1", "0.5,0.5;".repeat(400))), "Curve"),
        ("ZGRADATIONCURVE", json!(12), "Curve"),
        ("ZCONTRAST", json!("lots"), "Contrast"),
        ("ZBRIGHTNESS", json!("lots"), "Brightness"),
        ("ZCLARITY", json!("1e999"), "Clarity"),
    ];
    for (column, value, tool) in cases {
        let l = layers(json!({ *column: value }), json!({ *column: "0.25" }));
        let d = develop_of(&l, [6000.0, 4000.0], ("", ""));
        assert!(d.not_imported.iter().any(|t| t == tool), "{column} = {value}: {:?}", d.not_imported);
        assert!(d.curves.is_empty() && d.levels.is_empty() && d.sliders.is_empty(), "{column} = {value}");
        let _ = applied(&d);
    }
    // Levels: four numbers in range (0..1, the midtone -1..1), or the variant's Levels have a line of their own in the
    // report ("values could not be read") and nothing is set
    let levels: &[(&str, Value)] = &[
        ("ZLEVELSSHADOW", json!("0.1;0.2")),
        ("ZLEVELSSHADOW", json!("0.1;0.2;0.3")),
        ("ZLEVELSSHADOW", json!("0;0;0;0;0")),
        ("ZLEVELSSHADOW", json!("300")),
        ("ZLEVELSSHADOW", json!("-0.5")),
        ("ZLEVELSSHADOW", json!("0;0;0;1.5")),
        ("ZLEVELSSHADOW", json!("0;0;0;-0.1")),
        ("ZMIDTONE", json!("1.5")),
        ("ZMIDTONE", json!("0")),
        ("ZMIDTONE", json!("0;0;0;1.5")),
        ("ZMIDTONE", json!("0;0;0;-1.5")),
        ("ZLEVELSHIGHLIGHT", json!({"a": 1})),
        ("ZLEVELSHIGHLIGHT", json!("0;0;0;nan")),
        ("ZLEVELSHIGHLIGHT", json!(0.5)),
    ];
    for (column, value) in levels {
        let d = develop_of(&layers(json!({ *column: value }), levels_neutral()), [6000.0, 4000.0], ("", ""));
        assert!(d.levels_unreadable && d.levels.is_empty() && d.not_imported.is_empty(), "{column} = {value}: {d:?}");
        let _ = applied(&d);
    }
    // an unreadable camera default is the same
    let mut bad = levels_neutral();
    bad["ZMIDTONE"] = json!("0;0;0");
    assert!(develop_of(&layers(json!({"ZEXPOSURE": 0.5}), bad), [6000.0, 4000.0], ("", "")).levels_unreadable);
    // an archive with values out of range still applies within range
    let d = CaptureOneDevelop {
        sliders: [("light.brightness".to_string(), 1e9), ("light.contrast".to_string(), 50.0), ("nogroup".to_string(), 1.0)].into_iter().collect(),
        curves: [("master".to_string(), vec![[-3.0, 9.0], [1.0, 1.0]]), ("alpha".to_string(), vec![[0.0, 1.0]])].into_iter().collect(),
        levels: [("master".to_string(), [-9.0, 7.0, 1e9, 0.0, 255.0]), ("cyan".to_string(), [0.0; 5])].into_iter().collect(),
        ..Default::default()
    };
    let (s, _) = applied(&d);
    // (a slider this import doesn't read is not written)
    assert_eq!((s.light.brightness, s.light.contrast), (100.0, 0.0));
    assert!(s.levels.master.white <= 255.0 && s.levels.master.midtone <= 1.0);
}

/// What the camera's default layer holds for Exposure, Brightness and Levels when nothing is saved there: neutral.
fn levels_neutral() -> Value {
    json!({"ZEXPOSURE": 0, "ZBRIGHTNESS": 0, "ZLEVELSSHADOW": "0.000;0.000;0.000;0.000", "ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;1.000",
        "ZMIDTONE": "0.000;0.000;0.000;0.000", "ZLEVELSTARGETSHADOW": "0.000;0.000;0.000;0.000",
        "ZLEVELSTARGETHIGHLIGHT": "1.000;1.000;1.000;1.000", "ZLEVELSTARGETENABLE": 1})
}

fn develop(adjustment: Value) -> CaptureOneDevelop {
    develop_of(&layers(adjustment, levels_neutral()), [6000.0, 4000.0], ("", ""))
}

fn develop_over(adjustment: Value, default: Value) -> CaptureOneDevelop {
    develop_of(&layers(adjustment, default), [6000.0, 4000.0], ("", ""))
}

fn brightness_of(d: &CaptureOneDevelop) -> Option<f64> {
    d.sliders.get("light.brightness").copied()
}

fn channel(d: &CaptureOneDevelop, name: &str) -> Option<[f64; 5]> {
    d.levels.get(name).copied()
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

/// A camera default that isn't neutral (Capture One can save Brightness and Levels as defaults).
fn saved_default() -> Value {
    let mut d = levels_neutral();
    d["ZBRIGHTNESS"] = json!(10);
    d["ZLEVELSHIGHLIGHT"] = json!("1.000;1.000;1.000;0.800");
    d["ZMIDTONE"] = json!("0.000;0.000;0.000;0.250");
    d
}

#[test]
fn brightness_doubles_without_rounding() {
    // fractions are common in the catalog: no rounding on the way
    let b = |v: Value| brightness_of(&develop(json!({"ZBRIGHTNESS": v})));
    assert_eq!(b(json!(12.345)).map(|x| (x * 1e9).round() / 1e9), Some(24.69));
    assert_eq!(b(json!(23)), Some(46.0));
    assert_eq!(b(json!(-0.25)), Some(-0.5));
    // the ends of Capture One's range are the ends of the app's; beyond them (hostile or damaged) it is held there
    assert_eq!((b(json!(50)), b(json!(-50))), (Some(100.0), Some(-100.0)));
    assert_eq!((b(json!(75)), b(json!(-1.0e12))), (Some(100.0), Some(-100.0)));
    // it lands in the settings
    let (p, _) = partial(&develop(json!({"ZBRIGHTNESS": 10})), crate::crs::Target::RawAbsolute, None);
    assert_eq!(p["light"], json!({"brightness": 20.0}));
}

#[test]
fn brightness_at_its_default_or_within_noise_of_it_is_nothing() {
    for own in [json!(0), json!(0.0), json!(null)] {
        let d = develop(json!({"ZBRIGHTNESS": own}));
        assert!(d.sliders.is_empty() && d.is_empty() && d.not_imported.is_empty());
    }
    // float noise left by a reset, as the photo's own value and as a camera default; from a thousandth on it is a setting
    for tiny in [9.0e-9, -2.0e-8, 0.0005, -0.00099] {
        let d = develop(json!({"ZBRIGHTNESS": tiny}));
        assert!(d.sliders.is_empty() && d.is_empty(), "{tiny}");
        let kept = develop_over(json!({}), json!({"ZBRIGHTNESS": tiny}));
        assert!(kept.sliders.is_empty() && kept.is_empty(), "{tiny} as a default");
    }
    assert_eq!(brightness_of(&develop(json!({"ZBRIGHTNESS": 0.001}))), Some(0.002));
    // a value that isn't a number is reported, not guessed
    let bad = develop(json!({"ZBRIGHTNESS": "not a number"}));
    assert!(bad.sliders.is_empty() && bad.not_imported == ["Brightness"]);
}

#[test]
fn the_master_slot_scales_to_the_0_to_255_scale() {
    let d = develop(
        json!({"ZLEVELSSHADOW": "0.000;0.000;0.000;0.200", "ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;0.800", "ZMIDTONE": "0.000;0.000;0.000;0.250"}),
    );
    assert!(d.not_imported.is_empty() && !d.is_empty() && !d.levels_too_close && !d.levels_unreadable);
    // the colour channels are untouched, and not written
    assert_eq!(d.levels.keys().collect::<Vec<_>>(), ["master"]);
    let m = channel(&d, "master").unwrap();
    assert!(near(m[0], 51.0) && near(m[1], 0.25) && near(m[2], 204.0) && near(m[3], 0.0) && near(m[4], 255.0), "{m:?}");
    let (p, _) = partial(&d, crate::crs::Target::RawAbsolute, None);
    assert_eq!(p["levels"].as_object().unwrap().keys().collect::<Vec<_>>(), ["master"]);
}

#[test]
fn output_levels_scale_like_the_input_points() {
    let d = develop(json!({"ZLEVELSTARGETSHADOW": "0.000;0.000;0.000;0.100", "ZLEVELSTARGETHIGHLIGHT": "1.000;1.000;1.000;0.900"}));
    let m = channel(&d, "master").unwrap();
    assert!(near(m[0], 0.0) && near(m[2], 255.0) && near(m[3], 25.5) && near(m[4], 229.5), "{m:?}");
}

#[test]
fn inverted_points_and_output_levels_are_kept_as_they_are() {
    // black above white, and output black above output white: nothing is swapped, clamped or refused
    let d = develop(json!({"ZLEVELSSHADOW": "0.000;0.000;0.000;0.750", "ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;0.250",
        "ZLEVELSTARGETSHADOW": "0.000;0.000;0.000;0.800", "ZLEVELSTARGETHIGHLIGHT": "1.000;1.000;1.000;0.200"}));
    assert!(!d.levels_too_close);
    let m = channel(&d, "master").unwrap();
    assert!(near(m[0], 191.25) && near(m[2], 63.75) && near(m[3], 204.0) && near(m[4], 51.0), "{m:?}");
    // through the app's own settings too
    let (s, _) = applied(&d);
    assert!(s.levels.master.black > s.levels.master.white && s.levels.master.out_black > s.levels.master.out_white);
}

#[test]
fn the_midtone_goes_across_signed_and_unchanged() {
    for m in [-1.0, -0.5, -0.125, 0.0625, 0.5, 1.0] {
        let d = develop(json!({"ZMIDTONE": format!("0.000;0.000;0.000;{m:.4}")}));
        assert_eq!(channel(&d, "master").unwrap()[1], m, "{m}");
    }
}

/// Inverted points, a midtone and enabled output levels in one master edit, as the Levels tool stores them: nothing is
/// dropped, swapped or rounded, in the stored slot order.
#[test]
fn inverted_points_a_midtone_and_output_levels_are_all_kept_together() {
    let d = develop(json!({"ZLEVELSSHADOW": "0.000;0.000;0.000;0.843", "ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;0.157",
        "ZMIDTONE": "0.000;0.000;0.000;0.300", "ZLEVELSTARGETSHADOW": "0.000;0.000;0.000;0.118",
        "ZLEVELSTARGETHIGHLIGHT": "1.000;1.000;1.000;0.863", "ZLEVELSTARGETENABLE": 1}));
    assert_eq!(d.levels.keys().collect::<Vec<_>>(), ["master"]);
    let m = channel(&d, "master").unwrap();
    assert!(near(m[0], 214.965) && near(m[1], 0.3) && near(m[2], 40.035) && near(m[3], 30.09) && near(m[4], 220.065), "{m:?}");
    let (s, _) = applied(&d);
    let l = s.levels.master;
    assert!(l.black > l.white && l.out_black < l.out_white && (l.midtone - 0.3).abs() < 1e-9, "{l:?}");
}
#[test]
fn a_column_the_variant_does_not_set_keeps_the_defaults() {
    // only the white point is set: black, midtone and the outputs stay neutral
    let m = channel(&develop(json!({"ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;0.500"})), "master").unwrap();
    assert!(near(m[0], 0.0) && near(m[1], 0.0) && near(m[2], 127.5) && near(m[3], 0.0) && near(m[4], 255.0), "{m:?}");
    // a column set to its default value is no change
    let none = develop(json!({"ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;1.000", "ZMIDTONE": "0.0;0.0;0.0;0.0", "ZLEVELSTARGETENABLE": 1}));
    assert!(none.levels.is_empty() && none.is_empty());
}

#[test]
fn the_adjustment_layer_wins_over_a_style_and_a_style_counts_alone() {
    let mut l = layers(json!({"ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;0.800"}), levels_neutral());
    l.styles = vec![(1, row(json!({"ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;0.900", "ZLEVELSSHADOW": "0.000;0.000;0.000;0.100"})))];
    let m = channel(&develop_of(&l, [6000.0, 4000.0], ("", "")), "master").unwrap();
    assert!(near(m[2], 204.0) && near(m[0], 25.5), "the white point is the adjustment layer's, the black point the style's: {m:?}");
    let style_only = Layers { styles: l.styles.clone(), default: row(levels_neutral()), ..Default::default() };
    assert!(near(channel(&develop_of(&style_only, [6000.0, 4000.0], ("", "")), "master").unwrap()[2], 229.5));
}

#[test]
fn output_levels_count_only_while_they_are_enabled() {
    let own = json!({"ZLEVELSSHADOW": "0.000;0.000;0.000;0.100", "ZLEVELSTARGETSHADOW": "0.000;0.000;0.000;0.500", "ZLEVELSTARGETENABLE": 0});
    let m = channel(&develop(own), "master").unwrap();
    assert!(near(m[0], 25.5) && near(m[3], 0.0) && near(m[4], 255.0), "{m:?}");
    // disabled outputs alone are no change
    assert!(develop(json!({"ZLEVELSTARGETSHADOW": "0.000;0.000;0.000;0.500", "ZLEVELSTARGETENABLE": 0})).is_empty());
}

#[test]
fn points_closer_than_the_levels_tool_allows_are_flagged() {
    let gap = |black: f64, white: f64| {
        develop(json!({"ZLEVELSSHADOW": format!("0;0;0;{black}"), "ZLEVELSHIGHLIGHT": format!("1;1;1;{white}")})).levels_too_close
    };
    assert!(gap(0.5, 0.5), "equal points");
    assert!(gap(0.5, 0.504), "1 level apart");
    assert!(gap(0.504, 0.5), "1 level apart, inverted");
    assert!(!gap(0.5, 0.51), "2.55 levels apart");
    assert!(!gap(0.75, 0.25), "inverted but wide");
    assert!(!gap(0.0, 1.0));
    // and the Levels settings keep the distance they need
    let (s, _) = applied(&develop(json!({"ZLEVELSSHADOW": "0;0;0;0.5", "ZLEVELSHIGHLIGHT": "1;1;1;0.5"})));
    assert!((s.levels.master.white - s.levels.master.black).abs() >= lcc_develop::LEVELS_MIN_GAP);
}

#[test]
fn local_levels_are_found_by_comparing_with_neutral() {
    assert!(!uses_levels(&row(json!({"ZLEVELSSHADOW": "0.000;0.000;0.000;0.000", "ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;1.000"}))));
    assert!(!uses_levels(&row(json!({"ZLEVELSSHADOW": null, "ZMIDTONE": null}))), "NULL is not a setting");
    assert!(!uses_levels(&row(json!({"ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;0.99995"}))), "within a ten-thousandth");
    assert!(!uses_levels(&row(json!({"ZEXPOSURE": 1.0, "ZBRIGHTNESS": 25}))), "other settings are not Levels");
    assert!(uses_levels(&row(json!({"ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;0.9998"}))), "beyond a ten-thousandth");
    assert!(uses_levels(&row(json!({"ZLEVELSSHADOW": "0.1;0;0;0"}))), "a colour channel counts");
    assert!(uses_levels(&row(json!({"ZMIDTONE": "0;0;0;-0.25"}))));
    assert!(uses_levels(&row(json!({"ZLEVELSTARGETHIGHLIGHT": "1;1;1;0.5"}))), "output levels count");
    // the variant is told: the specific line next to the generic one, and its global Levels still go across
    let mut l = layers(json!({"ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;0.800"}), levels_neutral());
    l.local = 2;
    l.local_levels = 1;
    let d = develop_of(&l, [6000.0, 4000.0], ("", ""));
    assert_eq!(d.not_imported, vec!["Levels (local adjustments)", "Local adjustment layers"]);
    assert!(near(channel(&d, "master").unwrap()[2], 204.0));
    // local layers without Levels: only the generic line
    l.local_levels = 0;
    assert_eq!(develop_of(&l, [6000.0, 4000.0], ("", "")).not_imported, vec!["Local adjustment layers"]);
}

#[test]
fn levels_within_a_ten_thousandth_of_neutral_are_none() {
    // every column a little off neutral by float noise: no channel is written, as own values and as defaults
    let noise = |scale: f64| {
        json!({"ZLEVELSSHADOW": format!("{0};{0};{0};{0}", 0.00005 * scale), "ZLEVELSHIGHLIGHT": format!("{0};{0};{0};{0}", 1.0 - 0.00005 * scale),
            "ZMIDTONE": format!("{0};{0};{0};{0}", -0.00005 * scale), "ZLEVELSTARGETSHADOW": format!("{0};{0};{0};{0}", 0.00005 * scale),
            "ZLEVELSTARGETHIGHLIGHT": format!("{0};{0};{0};{0}", 1.0 - 0.00005 * scale)})
    };
    let own = develop_over(noise(1.0), levels_neutral());
    assert!(own.levels.is_empty() && own.is_empty() && !own.levels_too_close);
    assert!(develop_over(json!({"ZEXPOSURE": 0.5}), noise(1.0)).levels.is_empty());
    // beyond it (0.0002 on every value) each channel is written
    assert_eq!(develop_over(noise(4.0), levels_neutral()).levels.len(), 4);
    // one value beyond it is enough, and only its channel is written
    let one = develop(json!({"ZMIDTONE": "0;0;0.0002;0"}));
    assert_eq!(one.levels.keys().collect::<Vec<_>>(), ["blue"]);
    // the closeness check is unaffected: points 1 level apart are flagged however the other values look
    assert!(develop(json!({"ZLEVELSSHADOW": "0;0;0;0.5", "ZLEVELSHIGHLIGHT": "1;1;1;0.504"})).levels_too_close);
}

#[test]
fn a_default_that_is_not_neutral_applies_to_a_photo_that_keeps_it() {
    // no adjustment layer values of its own: the default is what the photo has
    let d = develop_over(json!({"ZEXPOSURE": 0.5}), saved_default());
    assert_eq!(brightness_of(&d), Some(20.0));
    let m = channel(&d, "master").unwrap();
    assert!(near(m[0], 0.0) && near(m[1], 0.25) && near(m[2], 204.0), "{m:?}");
    // a style that sets one column leaves the others to the default; so does an adjustment
    let mut l = layers(json!({}), saved_default());
    l.styles = vec![(1, row(json!({"ZLEVELSSHADOW": "0.000;0.000;0.000;0.100"})))];
    let m = channel(&develop_of(&l, [6000.0, 4000.0], ("", "")), "master").unwrap();
    assert!(near(m[0], 25.5) && near(m[1], 0.25) && near(m[2], 204.0), "{m:?}");
    let m = channel(&develop_over(json!({"ZLEVELSSHADOW": "0.000;0.000;0.000;0.100"}), saved_default()), "master").unwrap();
    assert!(near(m[0], 25.5) && near(m[1], 0.25) && near(m[2], 204.0), "{m:?}");
}

#[test]
fn an_adjustment_that_resets_to_neutral_over_a_non_neutral_default_writes_nothing() {
    let d = develop_over(
        json!({"ZBRIGHTNESS": 0, "ZLEVELSHIGHLIGHT": "1.000;1.000;1.000;1.000", "ZMIDTONE": "0.000;0.000;0.000;0.000"}),
        saved_default(),
    );
    assert!(d.sliders.is_empty() && d.levels.is_empty() && d.is_empty() && d.not_imported.is_empty());
    let (p, _) = partial(&d, crate::crs::Target::RawAbsolute, None);
    assert!(p.get("light").is_none() && p.get("levels").is_none(), "{p}");
}

#[test]
fn the_closeness_check_runs_on_the_effective_points() {
    // a default whose points are 1 level apart, kept by the photo
    let mut close = levels_neutral();
    close["ZLEVELSSHADOW"] = json!("0;0;0;0.5");
    close["ZLEVELSHIGHLIGHT"] = json!("1;1;1;0.504");
    assert!(develop_over(json!({"ZEXPOSURE": 0.5}), close.clone()).levels_too_close);
    // the photo moves them apart: the default's no longer counts
    assert!(!develop_over(json!({"ZLEVELSHIGHLIGHT": "1;1;1;0.9"}), close.clone()).levels_too_close);
    // or resets them to neutral
    let reset = develop_over(json!({"ZLEVELSSHADOW": "0;0;0;0", "ZLEVELSHIGHLIGHT": "1;1;1;1"}), close);
    assert!(!reset.levels_too_close && reset.levels.is_empty());
}

#[test]
fn a_camera_default_layer_applies_when_it_sets_something() {
    assert!(default_applies(&row(json!({"ZEXPOSURE": 0.5}))));
    assert!(default_applies(&row(json!({"ZBRIGHTNESS": "-3"}))));
    assert!(default_applies(&row(json!({"ZLEVELSHIGHLIGHT": "1;1;1;0.9"}))));
    assert!(!default_applies(&row(levels_neutral())));
    assert!(!default_applies(&row(json!({"ZEXPOSURE": 1e-8, "ZBRIGHTNESS": 0.0004, "ZLEVELSSHADOW": "0;0;0;0.00005"}))), "noise is not a setting");
}

#[test]
fn an_archive_from_before_the_levels_flags_still_reads() {
    let old = json!({"exposure": 0.5, "rotation": 0.0, "camera_rotation": 0.0, "size": [6000.0, 4000.0]});
    let d: CaptureOneDevelop = serde_json::from_value(old).unwrap();
    assert!(!d.levels_too_close && !d.levels_unreadable && d.levels.is_empty());
    // and the new fields survive the archive
    let new = develop(json!({"ZLEVELSHIGHLIGHT": "1;1;1;0.8", "ZLEVELSSHADOW": "0;0;0;0.5", "ZBRIGHTNESS": 5}));
    let back: CaptureOneDevelop = serde_json::from_value(serde_json::to_value(&new).unwrap()).unwrap();
    assert_eq!(back, new);
    let unreadable = develop(json!({"ZLEVELSSHADOW": "1;2"}));
    assert!(unreadable.levels_unreadable);
    let back: CaptureOneDevelop = serde_json::from_value(serde_json::to_value(&unreadable).unwrap()).unwrap();
    assert!(back.levels_unreadable);
}

#[test]
fn a_default_exposure_applies_to_a_photo_that_keeps_it() {
    // Capture One can save an exposure as the camera's default: a photo with no exposure of its own has it
    let d = develop_over(json!({"ZBRIGHTNESS": 5}), json!({"ZEXPOSURE": 0.5, "ZBRIGHTNESS": 0}));
    assert_eq!(d.exposure, Some(0.5));
    assert_eq!(partial(&d, crate::crs::Target::RawAbsolute, None).0["light"]["exposure"], json!(0.5));
    // a style supplies it where the adjustment layer doesn't
    let mut l = layers(json!({}), json!({"ZEXPOSURE": 0.5}));
    l.styles = vec![(1, row(json!({"ZEXPOSURE": -1.0})))];
    assert_eq!(develop_of(&l, [6000.0, 4000.0], ("", "")).exposure, Some(-1.0));
    // and the photo's own value wins over the default
    assert_eq!(develop_over(json!({"ZEXPOSURE": 1.25}), json!({"ZEXPOSURE": 0.5})).exposure, Some(1.25));
    // a default alone is a variant with something to import
    let alone = develop_over(json!({}), json!({"ZEXPOSURE": 0.75}));
    assert!(!alone.is_empty() && alone.exposure == Some(0.75));
}

#[test]
fn an_exposure_reset_to_zero_over_a_non_zero_default_writes_nothing() {
    let d = develop_over(json!({"ZEXPOSURE": 0}), json!({"ZEXPOSURE": 0.5}));
    assert_eq!(d.exposure, None);
    assert!(d.is_empty() && d.not_imported.is_empty());
    let (p, _) = partial(&d, crate::crs::Target::RawAbsolute, None);
    assert!(p.get("light").is_none(), "{p}");
    assert_eq!(develop_over(json!({"ZEXPOSURE": 0.0}), json!({"ZEXPOSURE": 0})).exposure, None);
}

#[test]
fn exposure_values_are_held_to_the_apps_range_and_unreadable_ones_are_nothing() {
    let ev = |v: Value| {
        partial(&develop_over(json!({"ZEXPOSURE": v}), json!({"ZEXPOSURE": 0})), crate::crs::Target::RawAbsolute, None).0["light"]["exposure"]
            .as_f64()
    };
    assert_eq!((ev(json!(0.125)), ev(json!(-5))), (Some(0.125), Some(-5.0)));
    assert_eq!((ev(json!(1.0e9)), ev(json!(-1.0e9))), (Some(5.0), Some(-5.0)));
    for bad in [json!("x"), json!("1;2"), json!(null)] {
        assert_eq!(develop_over(json!({"ZEXPOSURE": bad.clone()}), json!({"ZEXPOSURE": 0})).exposure, None, "{bad}");
    }
}

#[test]
fn an_exposure_within_a_thousandth_of_zero_is_none() {
    // float noise where an exposure was set back to 0, as a default and as a value of the photo's own
    for tiny in [9.0e-9, -2.0e-8, 0.0005, -0.001] {
        let d = develop_over(json!({"ZEXPOSURE": tiny}), json!({"ZEXPOSURE": 0}));
        assert!(d.exposure.is_none() && d.is_empty(), "{tiny}");
        assert_eq!(develop_over(json!({}), json!({"ZEXPOSURE": tiny})).exposure, None, "{tiny} as a default");
    }
    assert_eq!(develop_over(json!({"ZEXPOSURE": 0.002}), json!({"ZEXPOSURE": 0})).exposure, Some(0.002));
    assert_eq!(develop_over(json!({"ZEXPOSURE": -0.01}), json!({"ZEXPOSURE": 0})).exposure, Some(-0.01));
}

#[test]
fn a_film_curve_names_the_stem_of_its_base_curve_file() {
    let stem = |v: Value| film_curve_stem(&v);
    assert_eq!(stem(json!("Example-Auto.fcrv")), Ok(Some("Example-Auto".into())));
    assert_eq!(stem(json!("Example Low Contrast.FCRV")), Ok(Some("Example Low Contrast".into())), "any case, spaces kept");
    assert_eq!(stem(json!(" Example-Auto ")), Ok(Some("Example-Auto".into())), "no extension needed");
    assert_eq!(stem(json!("")), Ok(None));
    assert_eq!(stem(json!("FileSystemTiff-Auto.fcrv")), Ok(None), "a rendered file's format has no tone of its own");
    for bad in [json!(12), json!(null), json!(["a"]), json!("a/b.fcrv"), json!("a\\b.fcrv"), json!("a:b.fcrv"), json!(".fcrv"), json!("x\u{7}y.fcrv")]
    {
        assert_eq!(stem(bad.clone()), Err(()), "{bad}");
    }
    assert_eq!(stem(json!("é.fcrv")), Ok(Some("é".into())), "not only ASCII");
}

#[test]
fn the_film_curve_is_the_effective_value_of_a_raw() {
    let raw = ("EXAMPLE CORP", "EXAMPLE X1");
    let curve = |adjustment: Value, default: Value, camera| develop_of(&layers(adjustment, default), [6000.0, 4000.0], camera);
    // the camera's default alone, and the user's own choice over it
    let d = curve(json!({}), json!({"ZFILMCURVE": "Example-Auto.fcrv"}), raw);
    assert_eq!(d.film_curve.as_deref(), Some("Example-Auto"));
    assert!(!d.film_curve_own && d.film_curve_default.is_none());
    assert!(!d.is_empty() && d.not_imported.is_empty(), "the column is imported, not reported");
    let d = curve(json!({"ZFILMCURVE": "Example-Other.fcrv"}), json!({"ZFILMCURVE": "Example-Auto.fcrv"}), raw);
    assert_eq!(d.film_curve.as_deref(), Some("Example-Other"));
    assert!(d.film_curve_own && d.film_curve_default.as_deref() == Some("Example-Auto"), "the camera's own curve is kept for the baseline");
    // a style supplies it where the adjustment layer doesn't
    let mut l = layers(json!({}), json!({"ZFILMCURVE": "Example-Auto.fcrv"}));
    l.styles = vec![(1, row(json!({"ZFILMCURVE": "Example-Style.fcrv"})))];
    assert_eq!(develop_of(&l, [6000.0, 4000.0], raw).film_curve.as_deref(), Some("Example-Style"));
    // a rendered file (Capture One names its format in place of a camera) has none, and a change of it stays reported
    let d = curve(json!({"ZFILMCURVE": "Example-Other.fcrv"}), json!({"ZFILMCURVE": "Example-Auto.fcrv"}), ("", ""));
    assert!(d.film_curve.is_none() && !d.film_curve_unreadable);
    assert_eq!(d.not_imported, vec!["Base Characteristics curve"]);
    let d = curve(json!({}), json!({"ZFILMCURVE": "FileSystemTiff-Auto.fcrv"}), ("", ""));
    assert!(d.is_empty() && d.not_imported.is_empty());
    // a value that isn't a file name sets no curve and is flagged
    let d = curve(json!({"ZFILMCURVE": 5}), json!({"ZFILMCURVE": "Example-Auto.fcrv"}), raw);
    assert!(d.film_curve.is_none() && d.film_curve_unreadable);
}

#[test]
fn a_camera_default_film_curve_makes_a_variant_with_no_edits_readable() {
    assert!(default_applies(&row(json!({"ZFILMCURVE": "Example-Auto.fcrv"}))));
    assert!(!default_applies(&row(json!({"ZFILMCURVE": ""}))));
    assert!(!default_applies(&row(json!({"ZFILMCURVE": null}))));
    assert!(default_applies(&row(json!({"ZFILMCURVE": 12}))), "a value that is not a name is read, to be reported");
}

#[test]
fn an_archive_from_before_the_film_curve_still_reads() {
    let old = json!({"rotation": 0.0, "camera_rotation": 0.0, "size": [6000.0, 4000.0]});
    let d: CaptureOneDevelop = serde_json::from_value(old).unwrap();
    assert!(d.film_curve.is_none() && !d.film_curve_unreadable);
    let with = CaptureOneDevelop { film_curve: Some("Example-Auto".into()), ..Default::default() };
    assert_eq!(serde_json::from_value::<CaptureOneDevelop>(serde_json::to_value(&with).unwrap()).unwrap(), with);
    assert!(serde_json::to_value(CaptureOneDevelop::default()).unwrap().get("film_curve").is_none());
}

#[test]
fn a_rendered_files_exposure_is_converted_and_a_raws_is_not() {
    let d = develop_over(json!({"ZEXPOSURE": 1.0}), json!({"ZEXPOSURE": 0}));
    let ev =
        |rendered: bool, d: &CaptureOneDevelop| partial_for(d, crate::crs::Target::Rendered, None, rendered).0["light"]["exposure"].as_f64().unwrap();
    assert_eq!(ev(false, &d), 1.0, "a raw's exposure is taken as it is");
    assert!((ev(true, &d) - 1.17).abs() < 1e-12, "a rendered file's is converted");
    assert_eq!(partial(&d, crate::crs::Target::RawAbsolute, None).0["light"]["exposure"], json!(1.0));
    let low = develop_over(json!({"ZEXPOSURE": -2.0}), json!({"ZEXPOSURE": 0}));
    assert!((ev(true, &low) + 2.34).abs() < 1e-12);
    // the app's range holds after the conversion
    let high = develop_over(json!({"ZEXPOSURE": 4.5}), json!({"ZEXPOSURE": 0}));
    assert_eq!(ev(true, &high), 5.0);
    assert_eq!(ev(false, &high), 4.5);
    // no exposure, nothing to convert
    let none = develop_over(json!({"ZBRIGHTNESS": 5}), json!({"ZEXPOSURE": 0, "ZBRIGHTNESS": 0}));
    assert!(partial_for(&none, crate::crs::Target::Rendered, None, true).0["light"].get("exposure").is_none());
}

#[test]
fn an_exposure_is_approximate_above_half_a_stop() {
    for (ev, approximate) in [(0.5, false), (0.0, false), (-3.0, false), (0.51, true), (1.0, true), (5.0, true), (f64::NAN, false)] {
        assert_eq!(exposure_is_approximate(ev), approximate, "{ev}");
    }
}

// --- the layer table itself -------------------------------------------------------------------------------------

/// A catalog holding only `ZVARIANTLAYER` with `rows`, every column any row names in each.
fn layer_table(rows: &[Value]) -> Vec<u8> {
    use crate::lightroom_sqlite::Value as Sql;
    let columns: std::collections::BTreeSet<&String> = rows.iter().flat_map(|r| r.as_object().unwrap().keys()).collect();
    let cells: Vec<Vec<Sql>> = rows
        .iter()
        .map(|r| {
            columns
                .iter()
                .map(|c| match &r[c.as_str()] {
                    Value::Number(n) if n.is_i64() => Sql::Integer(n.as_i64().unwrap()),
                    Value::Number(n) => Sql::Real(n.as_f64().unwrap()),
                    Value::String(s) => Sql::Text(s.clone()),
                    _ => Sql::Null,
                })
                .collect()
        })
        .collect();
    let names = columns.iter().map(|c| c.as_str()).collect::<Vec<_>>().join(", ");
    crate::lightroom_catalog::tests::native_catalog_rows(&[("ZVARIANTLAYER", names.as_str(), cells)], None)
}

const ADJUSTMENT: i64 = 17;
const DEFAULT: i64 = 18;
const STYLE: i64 = 19;
const LOCAL: i64 = 23;

/// A row of `ent` for variant 7 with `values`.
fn layer_row(ent: i64, values: Value) -> Value {
    let mut r = json!({"Z_ENT": ent, "ZVARIANT": 7});
    r.as_object_mut().unwrap().extend(values.as_object().unwrap().clone());
    r
}

fn read_with_memory(rows: &[Value], memory: usize) -> Result<HashMap<i64, Layers>, String> {
    let db = crate::lightroom_sqlite::Database::open_with_wal(layer_table(rows), &[]).unwrap();
    let reader = Reader::with_memory(db, 0, memory);
    let entities =
        [(ADJUSTMENT, "VariantAdjustmentLayer"), (DEFAULT, "VariantDefaultLayer"), (STYLE, "VariantStyleLayer"), (LOCAL, "LocalAdjustmentsLayer")]
            .into_iter()
            .map(|(e, n)| (e, n.to_string()))
            .collect();
    read_layers(&reader, &entities, &AtomicBool::new(false))
}

/// The settings of variant 7 in a catalog with these layer rows.
fn read_variant(rows: &[Value]) -> CaptureOneDevelop {
    let layers = read_with_memory(rows, 1 << 30).unwrap();
    develop_of(&layers[&7], [6000.0, 4000.0], ("", ""))
}

/// Two styles: each one's own column comes across, and where both set one the lower `ZINDEX` wins, whatever the
/// order of the rows in the table.
#[test]
fn every_style_layer_counts_and_the_lowest_index_wins() {
    let first = layer_row(STYLE, json!({"ZINDEX": 1, "ZEXPOSURE": 1.0, "ZBRIGHTNESS": 5}));
    let second = layer_row(STYLE, json!({"ZINDEX": 2, "ZEXPOSURE": -1.0, "ZSHADOWRECOVERY": -10}));
    for rows in [[first.clone(), second.clone()], [second, first]] {
        let d = read_variant(&[layer_row(DEFAULT, json!({"ZEXPOSURE": 0})), rows[0].clone(), rows[1].clone()]);
        assert_eq!(d.exposure, Some(1.0), "{rows:?}");
        assert_eq!((d.sliders.get("light.brightness"), d.sliders.get("light.shadows")), (Some(&10.0), Some(&-12.0)), "{rows:?}");
    }
}

/// A variant keeps 64 style layers; the 65th row of the table is left out, and reported.
#[test]
fn a_variant_keeps_64_style_layers() {
    // (few columns: the test catalog holds one page of rows. The cap counts rows as the table has them.)
    let styles = |n: i64| {
        let mut rows = vec![layer_row(DEFAULT, json!({}))];
        rows.extend((1..=n).map(|i| layer_row(STYLE, json!({"ZBRIGHTNESS": if i == n { json!(5) } else { Value::Null }}))));
        rows
    };
    assert_eq!(read_variant(&styles(64)).sliders.get("light.brightness"), Some(&10.0), "the 64th counts");
    let d = read_variant(&styles(65));
    assert!(d.sliders.is_empty(), "{d:?}");
    // what it set isn't known, so nothing is taken back on the strength of the catalog saying nothing
    assert!(d.unreadable && d.not_imported.iter().any(|n| n == "Style layers past the 64th"), "{d:?}");
}

#[test]
fn a_local_layer_that_is_switched_off_is_not_counted() {
    for (enabled, counts) in [(json!(0), false), (json!("0"), false), (json!(1), true), (Value::Null, true)] {
        let rows = [layer_row(DEFAULT, json!({})), layer_row(LOCAL, json!({"ZENABLED": enabled, "ZMIDTONE": "0;0;0;0.5"}))];
        let layers = read_with_memory(&rows, 1 << 30).unwrap();
        let (local, levels) = layers.get(&7).map_or((0, 0), |l| (l.local, l.local_levels));
        assert_eq!((local, levels), if counts { (1, 1) } else { (0, 0) }, "{enabled}");
    }
}

#[test]
fn a_second_adjustment_layer_is_reported() {
    let default = layer_row(DEFAULT, json!({"ZEXPOSURE": 0}));
    let full = layer_row(ADJUSTMENT, json!({"ZEXPOSURE": 1.0}));
    let other = layer_row(ADJUSTMENT, json!({"ZEXPOSURE": 2.0}));
    let empty = layer_row(ADJUSTMENT, json!({"ZEXPOSURE": null}));
    for rows in [[full.clone(), other], [full.clone(), empty.clone()], [empty.clone(), full.clone()]] {
        let d = read_variant(&[default.clone(), rows[0].clone(), rows[1].clone()]);
        assert_eq!(d.not_imported, vec!["Second adjustment layer"], "{rows:?}");
    }
    // one row, or two that set nothing, lose nothing
    assert!(read_variant(&[default.clone(), full]).not_imported.is_empty());
    assert!(read_variant(&[default, empty.clone(), empty]).not_imported.is_empty());
}

/// What `read_layers` keeps is charged to the import's memory budget, which stops a catalog that needs more.
#[test]
fn kept_layer_rows_are_charged_to_the_memory_budget() {
    let long = "0,0;".repeat(100);
    let rows = [
        layer_row(ADJUSTMENT, json!({"ZGRADATIONCURVE": long.clone()})),
        layer_row(STYLE, json!({"ZGRADATIONCURVE": long.clone()})),
        layer_row(DEFAULT, json!({"ZGRADATIONCURVE": long})),
    ];
    assert!(read_with_memory(&rows, 1 << 20).is_ok());
    // each of the three kept rows is over 400 bytes of curve: a budget for two of them is not enough
    let error = read_with_memory(&rows, 1200).unwrap_err();
    assert!(error.contains("needs more memory"), "{error}");
    // variants with nothing set in their rows cost their entry
    let many: Vec<Value> = (1..=20).map(|v| json!({"Z_ENT": STYLE, "ZVARIANT": v})).collect();
    assert!(read_with_memory(&many, 1 << 20).is_ok());
    assert!(read_with_memory(&many, std::mem::size_of::<(i64, Layers)>()).is_err());
    // and so does the default layer's row
    let default = [layer_row(DEFAULT, json!({"ZEXPOSURE": 1.0, "ZFILMCURVE": "x".repeat(600)}))];
    assert!(read_with_memory(&default, 1 << 20).is_ok());
    assert!(read_with_memory(&default, std::mem::size_of::<(i64, Layers)>() + 400).is_err());
}

// --- values that can't be read ------------------------------------------------------------------------------------

/// A list with an empty slot is not read: its later values would land in another channel or coordinate.
#[test]
fn an_empty_slot_in_a_list_makes_it_unreadable() {
    for bad in ["1;;2;3;4", ";1;2;3", "1;2;3;;", "0,0;;1,1", "1| |2"] {
        assert_eq!(numbers(bad), None, "{bad}");
    }
    // one separator after the last value shifts nothing
    assert_eq!(numbers("1;2;3;"), Some(vec![1.0, 2.0, 3.0]));
    assert_eq!(numbers(" 0,0;1,1; "), Some(vec![0.0, 0.0, 1.0, 1.0]));
    // so a crop with four numbers and a hole is no crop, and it is reported
    let d = develop(json!({"ZCROP": "3000;;2000;1000;500"}));
    assert_eq!((d.crop, d.not_imported), (None, vec!["Crop (unreadable values)".to_string()]));
}

#[test]
fn a_list_holds_at_most_4096_numbers() {
    let list = |n: usize| vec!["1"; n].join(";");
    assert_eq!(numbers(&list(4096)).map(|v| v.len()), Some(4096));
    assert_eq!(numbers(&format!("{};", list(4096))).map(|v| v.len()), Some(4096));
    assert_eq!(numbers(&list(4097)), None);
}

/// Every setting that is set to something that can't be read is named, so the variant isn't left out unreported.
#[test]
fn unreadable_exposure_crop_rotation_and_flip_are_reported() {
    let defaults = json!({"ZEXPOSURE": 0, "ZROTATION": 0, "ZFLIP": 0});
    for (column, value, line) in [
        ("ZEXPOSURE", json!("lots"), "Exposure (unreadable values)"),
        ("ZEXPOSURE", json!("1e999"), "Exposure (unreadable values)"),
        ("ZEXPOSURE", json!({"a": 1}), "Exposure (unreadable values)"),
        ("ZCROP", json!("garbage"), "Crop (unreadable values)"),
        ("ZCROP", json!("1;2;0;5"), "Crop (unreadable values)"),
        ("ZCROP", json!(5), "Crop (unreadable values)"),
        ("ZROTATION", json!("sideways"), "Rotation (unreadable values)"),
        ("ZROTATION", json!(1.0e7), "Rotation (unreadable values)"),
        ("ZFLIP", json!("left"), "Flip (unreadable values)"),
        ("ZFLIP", json!(1.5), "Flip (unreadable values)"),
        ("ZFLIP", json!(7), "Flip (unreadable values)"),
    ] {
        let d = develop_over(json!({ column: value.clone() }), defaults.clone());
        assert_eq!(d.not_imported, vec![line], "{column} = {value}");
        assert!(d.is_empty(), "nothing is guessed: {column} = {value}: {d:?}");
    }
    // numbers stored as text or as a fraction-free real are read
    let d = develop_over(json!({"ZFLIP": "1", "ZROTATION": "90"}), defaults.clone());
    assert_eq!((d.flip, d.rotation, d.not_imported.len()), (Some(1), 90.0, 0));
    assert_eq!(develop_over(json!({"ZFLIP": 2.0}), defaults.clone()).flip, Some(2));
    // an empty crop text is no crop
    let d = develop_over(json!({"ZCROP": " "}), defaults.clone());
    assert!(d.crop.is_none() && d.not_imported.is_empty());
    // the angle's bound, either side
    assert!(develop_over(json!({"ZROTATION": 999_999.0}), defaults.clone()).not_imported.is_empty());
    assert_eq!(develop_over(json!({"ZROTATION": -1.0e6}), defaults).not_imported, vec!["Rotation (unreadable values)"]);
}

/// Without the camera's own rotation the variant's turn can't be told, so none is made up.
#[test]
fn an_unreadable_camera_rotation_turns_nothing_and_is_reported() {
    for bad in [json!("x"), json!(1.0e7)] {
        let d = develop_over(json!({"ZROTATION": 90.0, "ZEXPOSURE": 0.5}), json!({"ZROTATION": bad.clone()}));
        assert_eq!((d.rotation, d.camera_rotation), (0.0, 0.0), "{bad}");
        assert_eq!(d.not_imported, vec!["Rotation (unreadable values)"], "{bad}");
    }
    let d = develop_over(json!({"ZROTATION": 180.0}), json!({"ZROTATION": "90"}));
    assert_eq!((d.rotation, d.camera_rotation, d.not_imported.len()), (180.0, 90.0, 0));
    // a crop is placed on the turned picture, so it is left out with the turn, whichever side can't be read
    let crop = "3000;2000;2000;1000";
    for (own, default) in [(json!({ "ZCROP": crop }), json!({"ZROTATION": "x"})), (json!({"ZCROP": crop, "ZROTATION": "x"}), json!({"ZROTATION": 0}))]
    {
        let d = develop_over(own, default);
        assert_eq!((d.crop, d.not_imported), (None, vec!["Crop (rotation unreadable)".to_string(), "Rotation (unreadable values)".to_string()]));
    }
}

#[test]
fn a_crop_on_an_image_of_unknown_size_is_reported() {
    let l = layers(json!({"ZCROP": "3000;2000;2000;1000"}), json!({}));
    for size in [[0.0, 4000.0], [6000.0, 0.0], [0.0, 0.0], [f64::NAN, 4000.0]] {
        let d = develop_of(&l, size, ("", ""));
        assert_eq!(d.not_imported, vec!["Crop (image size unknown)"], "{size:?}");
        assert!(partial(&d, crate::crs::Target::RawAbsolute, None).0.get("crop").is_none());
    }
    assert!(develop_of(&l, [6000.0, 4000.0], ("", "")).not_imported.is_empty());
}

/// An unreadable exposure that only the camera's default layer holds still gets the variant read and reported.
#[test]
fn an_unreadable_default_exposure_is_reported() {
    let d = read_variant(&[layer_row(DEFAULT, json!({"ZEXPOSURE": "lots"}))]);
    assert_eq!(d.not_imported, vec!["Exposure (unreadable values)"]);
}

// --- boundaries ---------------------------------------------------------------------------------------------------

/// "The same as the default" is within a thousandth, relative to the larger value (at least 1).
#[test]
fn values_within_a_thousandth_are_the_same() {
    assert!(same(&json!(1.0), &json!(1.0009)) && !same(&json!(1.0), &json!(1.0011)));
    assert!(same(&json!(0.0), &json!(0.0009)) && !same(&json!(0.0), &json!(0.0011)), "near zero the difference is absolute");
    assert!(same(&json!(100.0), &json!(100.09)) && !same(&json!(100.0), &json!(100.11)));
    assert!(same(&json!("2.000;1;1"), &json!("2.0018;1;1")) && !same(&json!("2.000;1;1"), &json!("2.0022;1;1")));
}

#[test]
fn a_white_balance_equal_to_the_default_is_not_an_edit() {
    let entry = camera();
    for own in ["2.000;1.000;1.400", "2.001;1.000;1.400"] {
        let l = layers(json!({ "ZWHITEBALANCE": own }), json!({"ZWHITEBALANCE": "2.000000;1.000000;1.400000"}));
        let d = develop_of(&l, [6000.0, 4000.0], (&entry.make, &entry.model));
        assert!(d.white.is_none() && d.is_empty() && d.not_imported.is_empty(), "{own}: {d:?}");
    }
}

#[test]
fn gains_outside_their_range_are_no_white_balance() {
    for (r, ok) in [(1.0e-4, false), (1.01e-4, true), (9999.0, true), (1.0e4, false)] {
        assert_eq!(gains(&json!(format!("{r};1;1"))).is_some(), ok, "{r}");
    }
}

#[test]
fn white_balance_is_held_to_the_apps_range() {
    let wb = |temp: f64, tint: f64, target| {
        let d = CaptureOneDevelop { white: Some(White { temp, tint, as_shot_temp: 6500.0, as_shot_tint: 0.0 }), ..Default::default() };
        let (p, _) = partial(&d, target, None);
        (p["wb"]["temp"].as_f64().unwrap(), p["wb"]["tint"].as_f64().unwrap())
    };
    use crate::crs::Target::{RawAbsolute, RawRelative};
    assert_eq!(wb(100.0, -900.0, RawAbsolute), (2000.0, -150.0));
    assert_eq!(wb(1.0e9, 900.0, RawAbsolute), (50000.0, 150.0));
    assert_eq!(wb(2001.0, 149.0, RawAbsolute), (2001.0, 149.0));
    // on the relative scale too
    assert_eq!(wb(1200.0, -400.0, RawRelative), (2000.0, -150.0));
    assert_eq!(wb(1200.0, 400.0, RawRelative), (2000.0, 150.0));
}

#[test]
fn a_crop_of_no_height_is_no_crop() {
    assert_eq!(crop_of(&json!("3000;2000;100;0")), None);
    assert_eq!(crop_of(&json!("3000;2000;0;100")), None);
    // inside the image across, outside it down (and the other way round)
    for centre in [[3000.0, -5000.0], [3000.0, 9000.0], [-5000.0, 2000.0], [11000.0, 2000.0]] {
        let d = CaptureOneDevelop { crop: Some([centre[0], centre[1], 100.0, 100.0]), size: [6000.0, 4000.0], ..Default::default() };
        let (p, skipped) = partial(&d, crate::crs::Target::RawAbsolute, None);
        assert!(p.get("crop").is_none() && skipped == ["Crop (outside the image)"], "{centre:?}: {p} {skipped:?}");
    }
}

/// A flip sets only its flag: the crop rectangle and the straighten angle are the same with and without it, at any
/// quarter turn. (This pins what the import does; it has not been checked against Capture One's own rendering.)
#[test]
fn a_flip_leaves_the_crop_and_the_turns_alone() {
    for rotation in [0.0, 91.5, 180.0, 270.0] {
        let plain = CaptureOneDevelop { rotation, crop: Some([1000.0, 500.0, 800.0, 400.0]), size: [6000.0, 4000.0], ..Default::default() };
        let (p, _) = partial(&plain, crate::crs::Target::RawAbsolute, None);
        for (flip, flag) in [(1, "flip_h"), (2, "flip_v")] {
            let (f, skipped) = partial(&CaptureOneDevelop { flip: Some(flip), ..plain.clone() }, crate::crs::Target::RawAbsolute, None);
            assert!(skipped.is_empty());
            assert_eq!(f["crop"][flag], json!(true), "{rotation} {flip}");
            assert_eq!(f["crop"]["geometry"], p["crop"]["geometry"], "{rotation} {flip}");
            assert_eq!(f.get("orientation"), p.get("orientation"), "{rotation} {flip}");
        }
    }
}

// --- reset_to_baseline --------------------------------------------------------------------------------------------

/// Every field set, so that [`partial_for`] writes all it can (no `..Default::default()`: a new field must be set
/// here too).
fn everything(saturation: f64, flip: i64) -> CaptureOneDevelop {
    let curve = vec![[0.0, 0.1], [0.5, 0.7], [1.0, 0.9]];
    CaptureOneDevelop {
        exposure: Some(1.5),
        rotation: 92.5,
        camera_rotation: 0.0,
        flip: Some(flip),
        crop: Some([2000.0, 3000.0, 1000.0, 1500.0]),
        aspect: Some("2x3".into()),
        size: [6000.0, 4000.0],
        white: Some(White { temp: 4000.0, tint: 20.0, as_shot_temp: 5500.0, as_shot_tint: 0.0 }),
        sliders: SLIDERS.iter().map(|s| (format!("{}.{}", s.group, s.name), -30.0)).collect(),
        saturation: Some(saturation),
        curves: CURVES.iter().map(|(_, channel)| ((*channel).to_string(), curve.clone())).collect(),
        levels: LEVELS_SLOTS.iter().map(|name| ((*name).to_string(), [10.0, 0.25, 240.0, 5.0, 250.0])).collect(),
        levels_too_close: true,
        levels_unreadable: true,
        film_curve: Some("Example-Auto".into()),
        film_curve_unreadable: true,
        film_curve_own: true,
        film_curve_default: Some("Example-Other".into()),
        not_imported: vec!["LCC".into()],
        unreadable: false,
    }
}

/// The settings a partial names: its values, down to where [`WRITTEN`] has an entry.
fn named(prefix: &str, v: &Value, out: &mut Vec<String>) {
    match v.as_object() {
        Some(o) if !WRITTEN.iter().any(|(path, _)| *path == prefix) => {
            for (k, v) in o {
                let path = if prefix.is_empty() { k.clone() } else { format!("{prefix}.{k}") };
                named(&path, v, out);
            }
        }
        _ => out.push(prefix.to_string()),
    }
}

#[test]
fn reset_to_baseline_covers_everything_partial_for_writes() {
    use crate::crs::Target;
    // a baseline that differs from the plain defaults, so that a reset goes to it and not to them
    let baseline = lcc_develop::apply_partial(
        &DevelopSettings::default(),
        &json!({"light": {"exposure": -0.25, "brightness": 3}, "color": {"saturation": 4, "vibrance": 6}}),
        1.0,
    );
    // what was done in the app and the import can't write
    let app_work = json!({"light": {"contrast": 11}, "curve": {"highlights": 12}, "effects": {"clarity": 13}, "profile": {"amount": 60}});
    let edited_baseline = lcc_develop::apply_partial(&baseline, &app_work, 1.0);
    let mut written = std::collections::BTreeSet::new();
    for (saturation, flip, target) in [(30.0, 1, Target::RawAbsolute), (-30.0, 2, Target::RawRelative)] {
        let (p, _) = partial_for(&everything(saturation, flip), target, None, false);
        let mut paths = Vec::new();
        named("", &p, &mut paths);
        for path in &paths {
            assert!(WRITTEN.iter().any(|(w, _)| w == path), "partial_for writes {path}, which reset_to_baseline does not put back");
        }
        written.extend(paths);
        let current = lcc_develop::apply_partial(&edited_baseline, &p, 1.0);
        assert_ne!(current, edited_baseline);
        assert_eq!(reset_to_baseline(&current, &baseline), edited_baseline);
    }
    // the fixtures reach every entry but the profile, which the import sets itself
    let listed: std::collections::BTreeSet<String> = WRITTEN.iter().map(|(p, _)| (*p).to_string()).filter(|p| !p.starts_with("profile.")).collect();
    assert_eq!(written, listed);
}

#[test]
fn reset_to_baseline_puts_the_imports_profile_back() {
    let baseline = DevelopSettings::default();
    let current = lcc_develop::apply_partial(&baseline, &json!({"profile": {"camera": "lc", "base_curve": "base:Example-Auto"}}), 1.0);
    assert_eq!((current.profile.camera.as_str(), current.profile.base_curve.as_str()), ("lc", "base:Example-Auto"));
    assert_eq!(reset_to_baseline(&current, &baseline), baseline);
    // another curve the import set goes back to the baseline's
    let other = lcc_develop::apply_partial(&baseline, &json!({"profile": {"camera": "lc", "base_curve": "base:Example-Other"}}), 1.0);
    assert_eq!(reset_to_baseline(&other, &current), current);
}

#[test]
fn reset_to_baseline_keeps_a_profile_chosen_in_the_app() {
    let baseline = DevelopSettings::default();
    for profile in [json!({"camera": "dcp:Example"}), json!({"camera": "lc"}), json!({"camera": "dcp:Example", "base_curve": "base:Mine"})] {
        let current = lcc_develop::apply_partial(&baseline, &json!({"profile": profile}), 1.0);
        assert_eq!(reset_to_baseline(&current, &baseline).profile, current.profile, "{profile}");
    }
}
