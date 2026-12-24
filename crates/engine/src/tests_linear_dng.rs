//! Linear (demosaiced) DNGs whose samples were scaled down so the white-balanced white fits, with a `BaselineExposure`
//! that takes it back (`lcc_raw::color::data_scale_ev`): a base curve sees them as it sees the unscaled camera data.
//! Synthetic files only.

use crate::Session;
use crate::camera_preview::{CameraLook, ColourSource, HueSat, StartTrace, ToneSource, starting_colour_traced};
use crate::files::load_bytes;
use crate::linear_dng::cache_term;
use crate::tests_xmp::synthetic_dng_of;
use lcc_catalog::{Photo, PhotoId, Source};
use lcc_color::luminance_2020;
use lcc_develop::{CameraColour, DevelopSettings, WbMode, base_curve::BaseCurve};
use lcc_pipeline::{SourceInfo, local::film_white_scale, tone::ToneMap};
use lcc_raster::Rgb32f;
use lcc_raw::profile::{HsvTable, ToneCurve};
use lcc_raw::{BlackLevel, ColorData, DngWriteOptions, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect, write_dng};

/// The camera's as-shot neutral: the largest multiplier is red's, 2 (1 EV).
const NEUTRAL: [f64; 3] = [0.5, 1.0, 0.7];
const CELL: usize = 8;

/// A 16-bit linear DNG of flat cells, side by side, from white-balanced camera RGB (sensor white = 1): stored
/// `scale` times as large, with `baseline` as its `BaselineExposure`.
fn linear_dng(cells: &[[f64; 3]], scale: f64, baseline: f64, model: Option<&str>) -> Vec<u8> {
    write_dng(&linear_raw(cells, scale, baseline, model), &DngWriteOptions::default()).unwrap()
}

fn linear_raw(cells: &[[f64; 3]], scale: f64, baseline: f64, model: Option<&str>) -> RawImage {
    let (w, h) = (cells.len() * CELL, CELL * 2);
    let data = (0..w * h * 3)
        .map(|i| {
            let (x, c) = (i / 3 % w, i % 3);
            (cells[x / CELL][c] * NEUTRAL[c] * scale * 65535.0).round().clamp(0.0, 65535.0) as u16
        })
        .collect();
    RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 3,
        data: RawData::U16(data),
        cfa: None,
        bits: 16,
        black: BlackLevel::uniform(0.0),
        white: vec![65535.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData {
            illuminant: [17, 21],
            color_matrix: [
                Some(lcc_color::Mat3([[0.9, 0.2, -0.15], [-0.3, 1.25, 0.08], [0.02, -0.12, 0.85]])),
                Some(lcc_color::Mat3([[0.7, 0.3, -0.1], [-0.35, 1.3, 0.1], [0.05, -0.2, 1.0]])),
            ],
            as_shot_neutral: Some(NEUTRAL),
            baseline_exposure: baseline,
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: lcc_meta::Metadata { make: model.map(|_| "Testmaker".into()), model: model.map(str::to_string), ..Default::default() },
        lens_metadata: Default::default(),
    }
}

fn at(img: &Rgb32f, cell: usize) -> [f32; 3] {
    img.get(cell * CELL + CELL / 2, CELL)
}

fn curve() -> BaseCurve {
    let doc = serde_json::json!({
        "format": "base-curve", "version": 1,
        "curves": { "a": { "interpolation": "monotone-cubic", "points": [[0, 0], [0.05, 0.12], [0.2, 0.45], [0.5, 0.8], [0.8, 0.95], [1, 1]] } },
        "apply": [ { "op": "curve", "curve": "a", "on": "luminance" } ]
    });
    lcc_develop::base_curve::parse(doc.to_string().as_bytes()).unwrap()
}

fn with_wb(temp: f64, tint: f64) -> DevelopSettings {
    let mut s = DevelopSettings::default();
    (s.wb.mode, s.wb.temp, s.wb.tint) = (WbMode::Custom, temp, tint);
    s
}

fn film(info: &SourceInfo, s: &DevelopSettings) -> ToneMap {
    ToneMap::film(&curve(), film_white_scale(info, s), 0.0, 0.0, 0.0, 1.0)
}

const SCENE: [[f64; 3]; 6] = [[0.02, 0.02, 0.02], [0.18, 0.18, 0.18], [0.5, 0.5, 0.5], [0.95, 0.95, 0.95], [0.4, 0.2, 0.1], [0.1, 0.3, 0.15]];

/// The defect: the same picture stored at half the scale, with the baseline exposure that makes up for it, met the
/// curve one stop lower than the unscaled data did.
#[test]
fn scaled_linear_data_meets_a_base_curve_where_the_unscaled_data_does() {
    // (no camera profile exists for the model, and one file states no camera at all)
    for model in [None, Some("Linear Test 1")] {
        let (plain, pi) = load_bytes(&linear_dng(&SCENE, 1.0, 0.0, model), 4096).unwrap();
        let (scaled, si) = load_bytes(&linear_dng(&SCENE, 0.5, 1.0, model), 4096).unwrap();
        for s in [DevelopSettings::default(), with_wb(3200.0, 5.0), with_wb(8000.0, -10.0)] {
            let (a, b) = (film_white_scale(&pi, &s), film_white_scale(&si, &s));
            assert!((a / b - 1.0).abs() < 1e-3, "{model:?} at {} K: {a} against {b}", s.wb.temp);
            let (ta, tb) = (film(&pi, &s), film(&si, &s));
            for i in 0..SCENE.len() {
                let (x, y) = (at(&plain, i), at(&scaled, i));
                assert!((0..3).all(|c| (x[c] - y[c]).abs() < 2e-4), "the developed pixels agree: {x:?} {y:?}");
                let (x, y) = (ta.apply(luminance_2020(x)), tb.apply(luminance_2020(y)));
                assert!((x - y).abs() < 2e-3, "{model:?} cell {i}: {x} against {y}");
            }
        }
        assert!((pi.white_scale.unwrap() / si.white_scale.unwrap() - 1.0).abs() < 1e-3);
    }
}

/// A baseline exposure that does not state the data's scale, and the same tags on a mosaic, keep the rule they had:
/// the curve sees the file's white level as 1.
#[test]
fn another_baseline_exposure_and_a_mosaic_keep_their_white_scale() {
    let scale = |bytes: &[u8]| load_bytes(bytes, 4096).unwrap().1.white_scale.unwrap();
    let plain = scale(&linear_dng(&SCENE, 1.0, 0.0, None));
    for ev in [0.25, 0.9, 1.1] {
        let got = scale(&linear_dng(&SCENE, 1.0, ev, None));
        assert!((got / plain / 2f32.powf(ev as f32) - 1.0).abs() < 1e-3, "{ev} EV: {got} against {plain}");
    }
    let mosaic = synthetic_dng_of(32, 32, "RGGB", vec![4000; 32 * 32], None, Default::default());
    let mut raw = lcc_raw::decode(&mosaic).unwrap();
    let before = scale(&mosaic);
    raw.color.baseline_exposure = 1.0;
    let got = scale(&write_dng(&raw, &DngWriteOptions::default()).unwrap());
    assert!((got / before / 2.0 - 1.0).abs() < 1e-3, "{got} against {before}");
}

/// Highlights stored above sensor white come back above 1 unclipped and neutral, and reach the curve's white (and the
/// default tone's) without a tint or a step back.
#[test]
fn highlights_above_sensor_white_keep_their_headroom_and_stay_neutral() {
    let levels = [0.6, 0.9, 1.0, 1.2, 1.5, 1.8];
    let cells: Vec<[f64; 3]> = levels.iter().map(|v| [*v; 3]).collect();
    let (img, info) = load_bytes(&linear_dng(&cells, 0.5, 1.0, None), 4096).unwrap();
    let s = DevelopSettings::default();
    let maps = [film(&info, &s), ToneMap::new(0.0, 0.0, 0.0)];
    let mut last = [0.0f32; 2];
    for (i, v) in levels.iter().enumerate() {
        let p = at(&img, i);
        let (min, max) = (p.iter().copied().fold(f32::MAX, f32::min), p.iter().copied().fold(0.0, f32::max));
        assert!(max / min < 1.002, "{v}: neutral in, {p:?} out");
        assert!((luminance_2020(p) / *v as f32 - 1.0).abs() < 2e-3, "{v}: kept, not clipped at 1: {p:?}");
        for (map, last) in maps.iter().zip(&mut last) {
            let y = map.apply(luminance_2020(p));
            assert!(y >= *last && y <= 1.0, "{v}: {y} after {last}");
            *last = y;
        }
    }
    // sensor white is the curve's white: everything from there up is exactly white, just below it is not yet
    assert!((maps[0].apply(luminance_2020(at(&img, 2))) - 1.0).abs() < 1e-3);
    assert_eq!(maps[0].apply(luminance_2020(at(&img, 4))), 1.0);
    assert!(maps[0].apply(luminance_2020(at(&img, 1))) < 0.995);
}

/// A model with a built-in camera profile (the files are synthetic: only the name is the camera's).
const PROFILED: &str = "ILCE-7M4";

fn start(raw: &RawImage, colour: CameraColour, dcp: bool) -> (StartTrace, Option<CameraLook>) {
    let mut trace = StartTrace::default();
    let (_, _, look) = starting_colour_traced(&mut raw.clone(), &[], None, None, colour, dcp, &mut trace);
    (trace, look)
}

/// Linear camera RGB of a model with a camera profile renders as the profile maps the camera's white-balanced RGB, at the
/// data's own scale or scaled down, with the profile's tone, and white balance moves it as it moves the camera's raws.
#[test]
fn a_linear_dng_without_a_look_renders_through_the_camera_profile() {
    let profile = crate::camera_profiles::get(PROFILED).unwrap();
    let hue_sat = HueSat::new(profile.hue_sat.as_ref().unwrap()).unwrap();
    for (scale, baseline) in [(1.0, 0.0), (0.5, 1.0)] {
        let (img, info) = load_bytes(&linear_dng(&SCENE, scale, baseline, Some(PROFILED)), 4096).unwrap();
        for (i, cell) in SCENE.iter().enumerate() {
            let want = hue_sat.apply(profile.matrix().apply(*cell).map(|v| v as f32));
            let got = at(&img, i);
            assert!((0..3).all(|c| (want[c] - got[c]).abs() < 1.5e-3 * want[1].max(0.1)), "scale {scale} cell {i}: {got:?} for {want:?}");
        }
        assert_eq!(info.camera_tone, profile.tone.or_else(lcc_pipeline::tone::CameraTone::default_raw));
        assert!(info.camera_color.is_none(), "white balance must not bring the file's matrices back");
        assert!(!info.relative_wb && info.colorimetric, "Kelvin stays the file's, and its own matrices can be chosen");
    }
}

/// Each thing that keeps a DNG's colour its own, one at a time.
#[test]
fn only_a_linear_dng_without_a_look_takes_the_camera_profile() {
    let plain = linear_raw(&SCENE, 1.0, 0.0, Some(PROFILED));
    let (trace, look) = start(&plain, CameraColour::Auto, false);
    assert_eq!(trace.colour, ColourSource::CameraProfile);
    assert!(look.is_some_and(|l| l.hue_sat.is_some()));

    let keeps = |what: &str, raw: &RawImage, colour, dcp| {
        let (trace, look) = start(raw, colour, dcp);
        assert_eq!(trace.colour, ColourSource::File, "{what}");
        assert!(look.is_none(), "{what}");
    };
    keeps("the photo's choice of the file's matrices", &plain, CameraColour::Colorimetric, false);
    keeps("a .dcp or a calibration in use", &plain, CameraColour::Auto, true);
    let with = |change: &dyn Fn(&mut RawImage)| {
        let mut raw = plain.clone();
        change(&mut raw);
        raw
    };
    let table = || Some(HsvTable { hue_divisions: 1, sat_divisions: 2, val_divisions: 1, data: vec![[0.0, 1.0, 1.0]; 2], srgb_value: false });
    keeps("a hue/saturation map", &with(&|r| r.color.profile.hue_sat_map[0] = table()), CameraColour::Auto, false);
    keeps("a look table", &with(&|r| r.color.profile.look_table = table()), CameraColour::Auto, false);
    let curve = || Some(ToneCurve { points: vec![[0.0, 0.0], [0.5, 0.7], [1.0, 1.0]] });
    keeps("a tone curve", &with(&|r| r.color.profile.tone_curve = curve()), CameraColour::Auto, false);
    keeps("a model without a profile", &with(&|r| r.metadata.model = Some("Linear Test 1".into())), CameraColour::Auto, false);
    keeps("no model", &with(&|r| r.metadata.model = None), CameraColour::Auto, false);
    // rendered RGB (a merge of JPEGs) that names the camera
    let rgb = lcc_raw::write_rendered_dng(2, 2, &[0.2; 12], &lcc_color::SRGB, &plain.metadata, None).unwrap();
    let mut rgb = lcc_raw::decode(&rgb).unwrap();
    rgb.color.profile = Default::default();
    keeps("rendered RGB", &rgb, CameraColour::Auto, false);
    let mosaic = synthetic_dng_of(32, 32, "RGGB", vec![4000; 32 * 32], None, plain.metadata.clone());
    keeps("a mosaic", &lcc_raw::decode(&mosaic).unwrap(), CameraColour::Auto, false);
}

/// Colorimetric renders these files from their own embedded matrices, as before the camera profile was used for them.
#[test]
fn colorimetric_selects_the_dngs_own_matrices() {
    let raw = linear_raw(&SCENE, 0.5, 1.0, Some(PROFILED));
    let t = lcc_raw::color::camera_transform(&raw, lcc_raw::color::as_shot_white_xy(&raw));
    let options = crate::media::LoadOptions { colour: CameraColour::Colorimetric, ..Default::default() };
    let (img, info) = crate::files::load_bytes_with(&write_dng(&raw, &DngWriteOptions::default()).unwrap(), 4096, options).unwrap();
    for (i, cell) in SCENE.iter().enumerate() {
        let (want, got) = (t.matrix.apply(*cell), at(&img, i));
        assert!((0..3).all(|c| (want[c] - f64::from(got[c])).abs() < 5e-4), "cell {i}: {got:?} for {want:?}");
    }
    assert!(info.camera_color.is_some() && info.camera_tone.is_none() && info.colorimetric);
}

/// Cached pictures are made again for the files the rules match, read from the file itself; every other photo keeps the
/// keys it had, DNGs with a mosaic or a look and camera raws included, with or without a base curve.
#[test]
fn only_the_files_the_rules_match_get_new_cache_keys() {
    let dir = crate::tests_xmp::temp_dir("linear-dng-keys");
    let named = |model: &str| lcc_meta::Metadata { make: Some("Testmaker".into()), model: Some(model.into()), ..Default::default() };
    let mut looked = linear_raw(&SCENE, 0.5, 1.1, Some(PROFILED));
    looked.color.profile.tone_curve = Some(ToneCurve { points: vec![[0.0, 0.0], [0.5, 0.7], [1.0, 1.0]] });
    let files = [
        ("scaled.dng", linear_dng(&SCENE, 0.5, 1.0, Some("Linear Test 1")), true),
        ("profiled.dng", linear_dng(&SCENE, 1.0, 0.0, Some(PROFILED)), true),
        ("neither.dng", linear_dng(&SCENE, 1.0, 0.0, Some("Linear Test 1")), false),
        ("look.dng", write_dng(&looked, &DngWriteOptions::default()).unwrap(), false),
        ("mosaic.dng", synthetic_dng_of(32, 32, "RGGB", vec![4000; 32 * 32], None, named(PROFILED)), false),
        ("damaged.dng", b"II*\0 not a raw".to_vec(), false),
    ];
    let mut s = Session::new().with_fs();
    for (name, bytes, concerned) in files {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let path = path.to_string_lossy().into_owned();
        assert_eq!(crate::linear_dng::matches(&path), concerned, "{name}");
        let mut p = Photo::new(PhotoId(1), Source::File { path: path.clone() }, name, "DNG", 48, 16, "2026-01-01T00:00:00");
        p.kind = lcc_catalog::MediaKind::Raw;
        for curve in ["", "base:Linear"] {
            std::sync::Arc::make_mut(&mut p.develop).profile.base_curve = curve.into();
            assert_eq!(cache_term(&p) != 0, concerned, "{name} {curve:?}");
            // (the key without the term: that of the same photo read as a camera raw)
            let camera = Photo { format: "NEF".into(), ..p.clone() };
            assert_eq!(cache_term(&camera), 0, "{name} as a camera raw");
            let (terms, camera_terms) = (s.view_terms(&p), s.view_terms(&camera));
            assert_eq!(
                Session::variant_key(&p, &p.develop, 128, terms) == Session::variant_key(&camera, &p.develop, 128, camera_terms),
                !concerned,
                "{name}"
            );
            assert_eq!(Session::full_view_key(&p, terms) == Session::full_view_key(&camera, camera_terms), !concerned, "{name}");
        }
        // the app's own pixel-shift merge is read as the camera's raw
        p.merge_sources = Some(Default::default());
        assert_eq!(cache_term(&p), 0, "{name} as a pixel-shift merge");
        if name != "damaged.dng" {
            s.execute("library.import", &serde_json::json!({"paths": [path]})).unwrap();
        }
    }
    assert!(!crate::linear_dng::matches(&dir.join("missing.dng").to_string_lossy()));
    // a grid thumbnail's result and disk keys follow (an update of the app then shows the new render)
    let photo = |s: &Session, name: &str| s.catalog.photos().find(|p| p.file_name == name).unwrap().clone();
    let p = photo(&s, "profiled.dng");
    let job = s.thumb_job(p.id, 256).unwrap();
    std::fs::write(dir.join("profiled.dng"), linear_dng(&SCENE, 1.0, 0.0, Some("Linear Test 1"))).unwrap();
    let other = s.thumb_job(p.id, 256).unwrap();
    assert!(job.key != other.key && job.cache.unwrap().asked() != other.cache.unwrap().asked());
    let _ = std::fs::remove_dir_all(&dir);
}

/// A smart preview keeps developed colour: one written before these files rendered as they do now is told from a new one.
#[test]
fn smart_previews_from_before_the_rule_are_told_apart() {
    let dir = crate::tests_xmp::temp_dir("linear-dng-smart");
    let (img, info) = load_bytes(&linear_dng(&SCENE, 1.0, 0.0, Some(PROFILED)), 4096).unwrap();
    let new = crate::smart::encode(&img, Some(&info)).unwrap();
    let path = dir.join("a.lcsp");
    std::fs::write(&path, &new).unwrap();
    assert!(!crate::smart::precedes_linear_dngs(&path) && !crate::smart::is_stale_for(&path, Some(crate::camera_preview::LOOK_VERSION), None));
    // the field of an older build: not there
    let at = new.windows(10).position(|w| w == b"linear_dng").unwrap();
    let mut old = new.clone();
    old[at] = b'x';
    std::fs::write(&path, &old).unwrap();
    assert!(crate::smart::precedes_linear_dngs(&path) && !crate::smart::is_stale_for(&path, Some(crate::camera_preview::LOOK_VERSION), None));
    assert!(!crate::smart::precedes_linear_dngs(&dir.join("missing.lcsp")));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A linear DNG of a varied scene with a camera preview of its own (`usable`: as large as the picture, showing the file's
/// own colours under a brighter tone; else a thumbnail of it).
fn linear_dng_with_preview(usable: bool) -> Vec<u8> {
    use lcc_color::{REC2020, SRGB, transfer::linear_to_srgb};
    let mut raw = linear_raw(&SCENE, 1.0, 0.0, Some(PROFILED));
    let (w, h) = (480usize, 320usize);
    let cell = |x: usize, y: usize| -> [f64; 3] {
        let v = 0.02 + 0.2 * (0.5 + 0.5 * (x as f64 * 0.045).sin() * (y as f64 * 0.06).cos()) + 0.1 * x as f64 / w as f64;
        [[1.0, 1.0, 1.0], [1.2, 1.0, 0.85], [0.85, 1.05, 0.9], [0.9, 0.95, 1.2]][(x / 40 + y / 40 * 3) % 4].map(|c| c * v)
    };
    (raw.width, raw.height) = (w, h);
    (raw.active_area, raw.crop) = (Rect::new(0, 0, w, h), Rect::new(0, 0, w, h));
    raw.data = RawData::U16((0..w * h * 3).map(|i| (cell(i / 3 % w, i / 3 / w)[i % 3] * NEUTRAL[i % 3] * 65535.0).round() as u16).collect());
    let t = lcc_raw::color::camera_transform(&raw, lcc_raw::color::as_shot_white_xy(&raw));
    let to_srgb = REC2020.to_space(&SRGB);
    let k = if usable { 1 } else { 4 };
    let (pw, ph) = (w / k, h / k);
    let pixels: Vec<u8> = (0..pw * ph)
        .flat_map(|i| {
            let p = t.matrix.apply(cell(i % pw * k, i / pw * k)).map(|v| v as f32);
            let y = luminance_2020(p).max(1e-6);
            let gain = (1.0 - (-3.0 * y).exp()) / y;
            to_srgb.apply_f32(p.map(|v| v * gain)).map(|v| (255.0 * linear_to_srgb(v).clamp(0.0, 1.0)).round() as u8)
        })
        .collect();
    let image = lcc_codecs::EncodeImage::new(pw as u32, ph as u32, 3, lcc_codecs::Samples::U8(&pixels));
    let jpeg = lcc_codecs::encode_jpeg(&image, 98, lcc_codecs::ChromaSubsampling::S444, &Default::default()).unwrap();
    let preview = Some(lcc_raw::DngPreview { jpeg, color_space: Default::default() });
    write_dng(&raw, &DngWriteOptions { preview, ..Default::default() }).unwrap()
}

/// A linear DNG whose own preview its look can be fitted to keeps that: its own matrices, with the tone of the preview. The
/// camera profile is for files that say nothing of how they should look, which a thumbnail does not change.
#[test]
fn a_usable_preview_keeps_the_files_own_look() {
    let traced = |bytes: &[u8]| {
        let mut raw = lcc_raw::decode(bytes).unwrap();
        let mut trace = StartTrace::default();
        let (_, _, look) = starting_colour_traced(&mut raw, bytes, None, None, CameraColour::Auto, false, &mut trace);
        (trace, look.unwrap())
    };
    let usable = linear_dng_with_preview(true);
    let (trace, look) = traced(&usable);
    assert_eq!((trace.colour, trace.tone), (ColourSource::File, ToneSource::DngToneFit));
    assert!(look.matrix == lcc_color::Mat3::IDENTITY && look.hue_sat.is_none());
    let (img, info) = load_bytes(&usable, 4096).unwrap();
    assert!(info.camera_color.is_some() && info.camera_tone == Some(look.tone));
    assert!(!info.colorimetric, "its own matrices are in use: there is nothing to switch to");
    let raw = lcc_raw::decode(&usable).unwrap();
    let t = lcc_raw::color::camera_transform(&raw, lcc_raw::color::as_shot_white_xy(&raw));
    let camera = raw.develop(lcc_raw::Method::Bilinear).unwrap();
    let want = t.matrix.apply_f32(std::array::from_fn(|c| camera.get(100, 60)[c] * t.wb[c]));
    assert!((0..3).all(|c| (want[c] - img.get(100, 60)[c]).abs() < 1e-3), "the file's own colour model");

    let thumbnail = linear_dng_with_preview(false);
    let (trace, look) = traced(&thumbnail);
    assert_eq!(trace.colour, ColourSource::CameraProfile, "a thumbnail is no look");
    assert!(look.hue_sat.is_some());
    assert!(load_bytes(&thumbnail, 4096).unwrap().1.colorimetric);
}

/// A file that was read and then cannot be (a drive unplugged) keeps its cache keys, so its new picture stays and the one
/// from before the rules does not come back; one never read has the key it always had until it can be read.
#[test]
fn an_unreachable_file_keeps_the_cache_keys_it_had() {
    let dir = crate::tests_xmp::temp_dir("linear-dng-offline");
    let path = dir.join("a.dng");
    let mut p = Photo::new(PhotoId(1), Source::File { path: path.to_string_lossy().into_owned() }, "a.dng", "DNG", 48, 16, "2026-01-01T00:00:00");
    p.kind = lcc_catalog::MediaKind::Raw;
    assert_eq!(cache_term(&p), 0, "never reached");
    std::fs::write(&path, linear_dng(&SCENE, 1.0, 0.0, Some(PROFILED))).unwrap();
    let term = cache_term(&p);
    assert_ne!(term, 0, "reachable now");
    std::fs::remove_file(&path).unwrap();
    assert_eq!(cache_term(&p), term, "gone again");
    // back as another file: what it is now counts
    std::fs::write(&path, linear_dng(&SCENE, 1.0, 0.0, Some("Linear Test 1"))).unwrap();
    assert_eq!(cache_term(&p), 0);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(cache_term(&p), 0);
    let _ = std::fs::remove_dir_all(&dir);
}
