//! Linear (demosaiced) DNGs whose samples were scaled down so the white-balanced white fits, with a `BaselineExposure`
//! that takes it back (`lcc_raw::color::data_scale_ev`): a base curve sees them as it sees the unscaled camera data.
//! Synthetic files only.

use crate::files::load_bytes;
use crate::tests_xmp::synthetic_dng_of;
use crate::{Session, catalog::PhotoId};
use lcc_color::luminance_2020;
use lcc_develop::{DevelopSettings, WbMode, base_curve::BaseCurve};
use lcc_pipeline::{SourceInfo, local::film_white_scale, tone::ToneMap};
use lcc_raster::Rgb32f;
use lcc_raw::{BlackLevel, ColorData, DngWriteOptions, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect, write_dng};

/// The camera's as-shot neutral: the largest multiplier is red's, 2 (1 EV).
const NEUTRAL: [f64; 3] = [0.5, 1.0, 0.7];
const CELL: usize = 8;

/// A 16-bit linear DNG of flat cells, side by side, from white-balanced camera RGB (sensor white = 1): stored
/// `scale` times as large, with `baseline` as its `BaselineExposure`.
fn linear_dng(cells: &[[f64; 3]], scale: f64, baseline: f64, model: Option<&str>) -> Vec<u8> {
    let (w, h) = (cells.len() * CELL, CELL * 2);
    let data = (0..w * h * 3)
        .map(|i| {
            let (x, c) = (i / 3 % w, i % 3);
            (cells[x / CELL][c] * NEUTRAL[c] * scale * 65535.0).round().clamp(0.0, 65535.0) as u16
        })
        .collect();
    let raw = RawImage {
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
    };
    write_dng(&raw, &DngWriteOptions::default()).unwrap()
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

/// Cached pictures of the photos this can change (a DNG that uses a base curve) are made again; every other key is the
/// one it was.
#[test]
fn only_dngs_with_a_base_curve_get_new_cache_keys() {
    let dir = crate::tests_xmp::temp_dir("linear-dng-keys");
    let path = dir.join("a.dng");
    std::fs::write(&path, linear_dng(&SCENE, 0.5, 1.0, None)).unwrap();
    let mut s = Session::new().with_fs();
    let r = s.execute("library.import", &serde_json::json!({"paths": [path.to_string_lossy()]})).unwrap();
    let mut p = crate::catalog::Photo::clone(s.catalog.photo(PhotoId(r["imported"][0].as_u64().unwrap())).unwrap());
    let set = |p: &mut crate::catalog::Photo, id: &str| std::sync::Arc::make_mut(&mut p.develop).profile.base_curve = id.into();
    let term = |p: &crate::catalog::Photo| crate::media::linear_dng_term(p, &p.develop);
    set(&mut p, "");
    assert_eq!(term(&p), 0, "a DNG without a base curve");
    set(&mut p, "base:Linear");
    assert_ne!(term(&p), 0, "a DNG with one");
    p.merge_sources = Some(Default::default());
    assert_eq!(term(&p), 0, "the app's own pixel-shift merge is read as the camera's raw");
    p.merge_sources = None;
    p.format = "NEF".into();
    assert_eq!(term(&p), 0, "a camera raw");
    let _ = std::fs::remove_dir_all(&dir);
}
