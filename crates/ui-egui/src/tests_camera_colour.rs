use std::sync::{Arc, Mutex};
use std::time::Duration;

use lcc_catalog::{Op, Photo, PhotoId, Source};
use lcc_develop::CameraColour;
use lcc_engine::media::{FileLoader, LoadOptions, SourceLevel};
use lcc_pipeline::SourceInfo;
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn edit_panel(colorimetric: bool) -> (Headless, Arc<Mutex<Vec<LoadOptions>>>) {
    let mut session = lcc_engine::Session::new();
    let p = Photo::new(PhotoId(1), Source::File { path: "/photos/DSC_0001.NEF".into() }, "DSC_0001.NEF", "NEF", 6048, 4032, "2026-10-18");
    session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let loader: FileLoader = Arc::new(move |_, _, options| {
        log.lock().unwrap().push(options);
        let mut img = lcc_raster::Rgb32f::new(48, 32);
        img.data.fill([0.18; 3]);
        Ok((img, SourceInfo { raw: true, colorimetric, ..SourceInfo::default() }))
    });
    session.media.file_loader = Some(loader);
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    for (method, params) in
        [("engine.execute", json!({"command": "library.select", "params": {"ids": [1]}})), ("ui.set", json!({"view": "detail", "right": "edit"}))]
    {
        let r = h.request(method, params, T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(SETTLE);
    (h, seen)
}

fn shown(h: &Headless) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == "check:profile.cameraColour")
}

fn colour(h: &Headless) -> CameraColour {
    h.app.session.catalog.photo(PhotoId(1)).unwrap().develop.profile.camera_colour
}

#[test]
fn calibrated_camera_colour_switches_the_photo_and_its_decode() {
    let (mut h, seen) = edit_panel(true);
    assert!(shown(&h), "offered for a raw with measured colour");
    assert_eq!(colour(&h), CameraColour::Auto);
    let r = h.request("ui.clickWidget", json!({"id": "check:profile.cameraColour"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(colour(&h), CameraColour::Colorimetric);
    assert_eq!(seen.lock().unwrap().last().map(|o| o.colour), Some(CameraColour::Colorimetric), "decoded again with it");

    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(colour(&h), CameraColour::Auto);
    assert!(shown(&h), "still offered");
}

#[test]
fn calibrated_camera_colour_is_not_offered_without_measured_colour() {
    let (h, _) = edit_panel(false);
    assert!(!shown(&h));
}

fn rect_of(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

#[test]
fn calibrated_camera_colour_stays_while_the_photo_is_decoded_again() {
    let (mut h, _) = edit_panel(true);
    assert!(shown(&h));
    let below = rect_of(&h, "slider:light.exposure").expect("the Exposure slider");
    let plain = Arc::new(lcc_raster::Rgb32f::new(48, 32));
    for level in [SourceLevel::Thumb, SourceLevel::Preview, SourceLevel::Full] {
        h.app.session.media.insert(PhotoId(1), level, plain.clone());
    }
    h.step();
    assert!(shown(&h), "still offered while the decodes carry no facts");
    assert_eq!(rect_of(&h, "slider:light.exposure"), Some(below), "the controls under it stay put");
}

#[test]
fn contrast_mode_segmented_switch_toggles_between_luminance_and_rgb() {
    use lcc_develop::ContrastMode;
    let (mut h, _) = edit_panel(false);
    let mode = |h: &Headless| h.app.session.catalog.photo(PhotoId(1)).unwrap().develop.light.contrast_mode;
    assert_eq!(mode(&h), ContrastMode::Luminance);
    assert!(rect_of(&h, "button:contrastMode-luminance").is_some());
    assert!(rect_of(&h, "button:contrastMode-rgb").is_some());
    let r = h.request("ui.clickWidget", json!({"id": "button:contrastMode-rgb"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(mode(&h), ContrastMode::Rgb);
    let r = h.request("engine.execute", json!({"command": "edit.undo"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(mode(&h), ContrastMode::Luminance);
}

#[test]
fn calibrated_camera_colour_row_is_kept_pending_on_a_photo_of_the_same_camera_not_yet_decoded() {
    let mut session = lcc_engine::Session::new();
    for (n, name) in [(1u64, "DSC_0001.NEF"), (2, "DSC_0002.NEF")] {
        let mut p = Photo::new(PhotoId(n), Source::File { path: format!("/photos/{name}") }, name, "NEF", 6048, 4032, "2026-10-18");
        p.meta.camera = "NIKON Z 6".into();
        p.kind = lcc_catalog::MediaKind::Raw;
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let open = gate.clone();
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let armed_in = armed.clone();
    let loader: FileLoader = Arc::new(move |path, _, _| {
        if path.contains("0002") {
            // until the test selects the second photo, a thumbnail or a preview of it that the
            // first frame asks for is simply missing: waiting at the gate for it holds the frame
            // that is on screen, and the settle below would run to its timeout
            if !armed_in.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(format!("{path}: not decoded yet"));
            }
            let (lock, cv) = &*open;
            let mut go = lock.lock().unwrap();
            while !*go {
                go = cv.wait_timeout(go, Duration::from_millis(50)).unwrap().0;
            }
        }
        let mut img = lcc_raster::Rgb32f::new(48, 32);
        img.data.fill([0.18; 3]);
        Ok((img, SourceInfo { raw: true, colorimetric: true, ..SourceInfo::default() }))
    });
    session.media.file_loader = Some(loader);
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let select = |h: &mut Headless, id: u64| {
        let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
        assert_eq!(r["ok"], true, "{r}");
    };
    select(&mut h, 1);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(shown(&h));
    let below = rect_of(&h, "slider:light.exposure").expect("the Exposure slider");
    armed.store(true, std::sync::atomic::Ordering::SeqCst);
    select(&mut h, 2);
    for _ in 0..5 {
        h.step();
    }
    assert!(!h.app.session.media.profile_facts(PhotoId(2)).known, "the second photo is still decoding");
    assert!(rect_of(&h, "check:profile.cameraColour.pending").is_some(), "the row is kept, pending");
    assert_eq!(rect_of(&h, "slider:light.exposure"), Some(below), "the controls under it stay put");
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    h.settle(SETTLE);
    assert!(shown(&h), "offered once the decode reports");
    assert_eq!(rect_of(&h, "slider:light.exposure"), Some(below));
}

#[test]
fn contrast_mode_switch_never_covers_its_label() {
    use crate::theme::UiFontSize;
    let (mut h, _) = edit_panel(false);
    for compact in [false, true] {
        for size in UiFontSize::ALL {
            for width in [crate::state::RIGHT_WIDTH.min, crate::state::RIGHT_WIDTH.default, crate::state::RIGHT_WIDTH.max] {
                h.app.ui.settings.compact_layout = compact;
                h.app.ui.settings.ui_font_size = size;
                h.app.ui.right_width = width;
                h.settle(SETTLE);
                let case = format!("compact {compact}, font {size:?}, panel {width}");
                let label = rect_of(&h, "label:contrastMode").unwrap_or_else(|| panic!("no label: {case}"));
                for key in ["luminance", "rgb"] {
                    let button = rect_of(&h, &format!("button:contrastMode-{key}")).unwrap_or_else(|| panic!("no {key}: {case}"));
                    assert!(!button.intersects(label.shrink(0.5)), "{key} {button:?} covers the label {label:?}: {case}");
                }
            }
        }
    }
}

/// A raw of a camera that only this test has, with a camera profile for it in the library (`dcp:camera-colour-test`).
fn with_camera_profile() -> Headless {
    let dcp = lcc_raw::dcp::Dcp {
        model: "TESTMAKE COLOURTICK1".into(),
        name: "Chart".into(),
        copyright: String::new(),
        color: lcc_raw::ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(lcc_raw::Mat3([[0.7, -0.1, -0.05], [-0.5, 1.3, 0.2], [-0.1, 0.25, 0.65]])), None],
            ..Default::default()
        },
    };
    lcc_engine::camera_profiles::install_dcps();
    let mut list: Vec<(String, lcc_raw::dcp::Dcp)> = lcc_raw::dcp::library().into_iter().map(|(k, d)| (k, (*d).clone())).collect();
    list.push((PROFILE.into(), dcp));
    lcc_raw::dcp::install_library(list);
    let mut session = lcc_engine::Session::new();
    let mut p = Photo::new(PhotoId(1), Source::File { path: "/photos/DSC_0001.NEF".into() }, "DSC_0001.NEF", "NEF", 6048, 4032, "2026-10-18");
    p.meta.camera = "TESTMAKE COLOURTICK1".into();
    p.kind = lcc_catalog::MediaKind::Raw;
    session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    // (as a decode does: with a profile on, the file has colour matrices and there is nothing to switch to)
    let loader: FileLoader = Arc::new(move |_, _, options| {
        let mut img = lcc_raster::Rgb32f::new(48, 32);
        img.data.fill([0.18; 3]);
        Ok((img, SourceInfo { raw: true, colorimetric: options.camera != PROFILE, ..SourceInfo::default() }))
    });
    session.media.file_loader = Some(loader);
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [1]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

const PROFILE: &str = "dcp:camera-colour-test";

/// Either form of the row: the tick, or the greyed-out one that keeps its place.
fn any_row(h: &Headless) -> bool {
    h.app.widgets.iter().any(|(w, _)| w.starts_with("check:profile.cameraColour"))
}

fn choose(h: &mut Headless, camera: &str) {
    let mut d = (*h.app.session.develop_of(PhotoId(1)).unwrap()).clone();
    d.profile.camera = camera.into();
    h.app.session.set_develop(PhotoId(1), d, "test").unwrap();
}

#[test]
fn calibrated_camera_colour_goes_with_a_camera_profile_and_returns_without_it() {
    let mut h = with_camera_profile();
    choose(&mut h, "lc");
    h.settle(SETTLE);
    assert!(shown(&h), "offered without a camera profile");
    choose(&mut h, PROFILE);
    // from the first frame on, before the photo has been decoded with the profile
    for frame in 0..4 {
        h.step();
        assert!(!any_row(&h), "no tick and no stand-in for it, frame {frame}");
    }
    h.settle(SETTLE);
    assert!(!any_row(&h), "nor once it has been decoded");
    choose(&mut h, "lc");
    h.settle(SETTLE);
    assert!(shown(&h), "back without the profile");
}

#[test]
fn a_tick_left_on_is_hidden_and_kept_under_a_camera_profile() {
    let mut h = with_camera_profile();
    choose(&mut h, "lc");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "check:profile.cameraColour"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    choose(&mut h, PROFILE);
    h.settle(SETTLE);
    assert!(!any_row(&h));
    assert_eq!(colour(&h), CameraColour::Colorimetric, "the choice is kept for later");
    choose(&mut h, "lc");
    h.settle(SETTLE);
    assert!(shown(&h));
}
