//! Headless tests of focus point overlay, zoom-to-focus, and Info row (#1480).

use std::sync::Arc;
use std::time::Duration;

use lcc_catalog::{Op, Photo, PhotoId, Source};
use lcc_meta::FocusPoint;
use serde_json::json;

use crate::headless::Headless;
use crate::state::Zoom;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn focus(x0: f64, y0: f64, x1: f64, y1: f64) -> FocusPoint {
    FocusPoint {
        rect: lcc_geom::Rect { x0, y0, x1, y1 },
        mode: Some("AF-C".into()),
        area: Some("Wide".into()),
        tracking: Some("Animal Eye Tracking".into()),
    }
}

fn detail_with_focus(f: Option<FocusPoint>) -> (Headless, PhotoId) {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let id = *h.app.session.visible_cloned().first().expect("a demo photo");
    let mut meta = h.app.session.catalog.photo(id).expect("photo").meta.clone();
    meta.focus = f;
    h.app.session.catalog.apply(Op::SetMeta { id, meta: Box::new(meta) }).expect("set meta");
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail", "right": "info"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    (h, id)
}

fn widget(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn run(h: &mut Headless, cmd: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": cmd, "params": params}), T);
    assert_eq!(r["ok"], true, "{cmd}: {r}");
    h.settle(SETTLE);
    r["result"].clone()
}

/// Screen pos for normalized photo coords `(x, y)`.
fn on_image(h: &Headless, x: f32, y: f32) -> egui::Pos2 {
    let img = h.app.image_rect.expect("the photo is drawn");
    egui::pos2(img.left() + x * img.width(), img.top() + y * img.height())
}

#[test]
fn the_overlay_draws_on_the_focus_point_follows_rotation_and_shows_in_compare_and_survey() {
    let (mut h, id) = detail_with_focus(Some(focus(0.20, 0.30, 0.26, 0.36)));
    {
        assert!(widget(&h, "canvas:focusPoint").is_none(), "off by default");
        assert!(widget(&h, "info:focus").is_some(), "no Focus row in the Info panel");
        assert_eq!(run(&mut h, "view.focusPoint", json!({}))["on"], true);
        let b = widget(&h, "canvas:focusPoint").expect("the focus box is drawn");
        let want = on_image(&h, 0.23, 0.33);
        assert!((b.center() - want).length() < 1.5, "box at {:?}, want {want:?}", b.center());
        let img = h.app.image_rect.unwrap();
        assert!((b.width() - 0.06 * img.width()).abs() < 1.5, "{b:?} in {img:?}");
        // 90° CW: (x, y) -> (1 - y, x)
        run(&mut h, "photo.rotateRight", json!({}));
        let b = widget(&h, "canvas:focusPoint").expect("still drawn after rotating");
        let want = on_image(&h, 0.67, 0.23);
        assert!((b.center() - want).length() < 1.5, "rotated box at {:?}, want {want:?}", b.center());
        assert_eq!(run(&mut h, "view.focusPoint", json!({"on": false}))["on"], false);
        assert!(widget(&h, "canvas:focusPoint").is_none());
    }
    {
        let other = h.app.session.visible_cloned().get(1).copied().expect("a second photo");
        run(&mut h, "view.focusPoint", json!({"on": true}));
        run(&mut h, "library.select", json!({"ids": [id.0, other.0], "active": id.0}));
        for view in ["view.compare", "view.survey"] {
            run(&mut h, view, json!({}));
            assert!(widget(&h, &format!("compare:focusPoint:{}", id.0)).is_some(), "{view}: no focus box");
            assert!(widget(&h, &format!("compare:focusPoint:{}", other.0)).is_none(), "{view}: a box on a photo without one");
        }
    }
}

#[test]
fn toggle_zoom_centres_on_the_focus_point() {
    let (mut h, _) = detail_with_focus(Some(focus(0.70, 0.20, 0.74, 0.26)));
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    let r = h.request("ui.key", json!({"key": "z"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "{:?}", h.app.ui.zoom);
    let (u, v) = h.app.ui.pan;
    assert!((u - 0.72).abs() < 1e-3 && (v - 0.23).abs() < 1e-3, "pan {u} {v}");
    let canvas = h.app.canvas_rect.expect("canvas");
    let at = on_image(&h, 0.72, 0.23);
    let img = h.app.image_rect.unwrap();
    assert!(img.width() > canvas.width(), "zoomed in");
    assert!((at.x - canvas.center().x).abs() < 3.0, "{at:?} vs {:?}", canvas.center());
    run(&mut h, "view.zoomToggle", json!({}));
    assert_eq!(h.app.ui.zoom, Zoom::Fit);
    assert_eq!(run(&mut h, "view.zoomToFocus", json!({}))["on"], false);
    h.app.ui.pan = (0.5, 0.5);
    run(&mut h, "view.zoomToggle", json!({}));
    assert_eq!(h.app.ui.pan, (0.5, 0.5));
}

#[test]
fn without_a_focus_point_zoom_and_info_are_unchanged() {
    let (mut h, _) = detail_with_focus(None);
    run(&mut h, "view.focusPoint", json!({"on": true}));
    assert!(widget(&h, "canvas:focusPoint").is_none());
    assert!(widget(&h, "info:focus").is_none());
    h.app.ui.pan = (0.4, 0.6);
    run(&mut h, "view.zoomToggle", json!({}));
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)));
    assert_eq!(h.app.ui.pan, (0.4, 0.6), "no focus point: Z zooms where it did before");
}

#[test]
fn focus_box_follows_the_crop_and_drops_a_point_cropped_away() {
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 1 }, "a.jpg", "JPEG", 6000, 4000, "2026-10-13T00:00:00");
    p.meta.focus = Some(focus(0.70, 0.45, 0.80, 0.55));
    let b = crate::panels::detail::focus_box(&p).expect("box");
    assert!((b.x0 - 0.70).abs() < 1e-9 && (b.y1 - 0.55).abs() < 1e-9, "{b:?}");
    let mut d = (*p.develop).clone();
    d.crop.geometry.rect = lcc_geom::Rect { x0: 0.5, y0: 0.0, x1: 1.0, y1: 1.0 };
    p.develop = Arc::new(d.clone());
    let b = crate::panels::detail::focus_box(&p).expect("box");
    assert!((b.x0 - 0.40).abs() < 1e-6 && (b.x1 - 0.60).abs() < 1e-6, "{b:?}");
    d.crop.geometry.rect = lcc_geom::Rect { x0: 0.0, y0: 0.0, x1: 0.5, y1: 1.0 };
    p.develop = Arc::new(d);
    assert!(crate::panels::detail::focus_box(&p).is_none());
    let mut z = Photo::new(PhotoId(2), Source::Demo { scene: 1 }, "z.jpg", "JPEG", 0, 0, "2026-10-13T00:00:00");
    z.meta.focus = Some(focus(f64::NAN, 0.0, f64::INFINITY, 1.0));
    assert!(crate::panels::detail::focus_box(&z).is_none());
    z.meta.focus = Some(focus(0.4, 0.4, 0.6, 0.6));
    assert!(crate::panels::detail::focus_box(&z).is_some());
}

/// Embedded-preview raws skip lens warp; sensor-developed raws apply it (shared `render_lens` rule).
#[test]
fn the_focus_box_uses_the_lens_the_render_applies() {
    let lens = |k: f64| lcc_develop::EmbeddedLens {
        warp: Some(lcc_develop::EmbeddedWarp { planes: [[1.0, k, 0.0, 0.0, 0.0, 0.0]; 3], center: lcc_geom::Point::new(0.5, 0.5), radius: 0.6 }),
        ..Default::default()
    };
    let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 1 }, "a.dng", "DNG", 6000, 4000, "2026-10-13T00:00:00");
    p.kind = lcc_catalog::MediaKind::Raw;
    p.meta.focus = Some(focus(0.80, 0.70, 0.90, 0.80));
    let mut d = (*p.develop).clone();
    d.optics.lens_profile = true;
    p.develop = Arc::new(d);
    let without = crate::panels::detail::focus_box(&p).expect("box");
    let moved = |a: lcc_geom::Rect, b: lcc_geom::Rect| (a.x0 - b.x0).abs() > 1e-3 || (a.y0 - b.y0).abs() > 1e-3;
    let mut developed_moves = false;
    for k in [-0.3, 0.3] {
        p.preview_only = None;
        p.embedded_lens = Some(Box::new(lens(k)));
        developed_moves |= moved(crate::panels::detail::focus_box(&p).expect("box"), without);
        p.preview_only = Some("no sensor data".into());
        let preview = crate::panels::detail::focus_box(&p).expect("box");
        assert_eq!(preview, without, "a preview-only raw has no lens warp, whatever is stored for it (k {k})");
    }
    assert!(developed_moves, "a raw developed from its sensor data applies its lens: the box moves for one sign of the warp");
}

#[test]
fn the_frame_loop_reads_focus_points_for_photos_imported_earlier() {
    let dir = lcc_testkit::TempDir::new("lc-ui-focus-scan");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let add = |app: &mut LccApp, id: u64, name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, lcc_meta::focus::synthetic_arw(3, 200_000)).expect("write");
        let mut p = Photo::new(PhotoId(id), Source::File { path: path.to_string_lossy().into() }, name, "ARW", 8640, 5760, "2026-10-13T00:00:00");
        p.meta.camera = "SONY ILCE-1".into();
        p.content_hash = Some(format!("hash {id}"));
        app.session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).expect("add");
    };
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    add(&mut app, 9001, "old.ARW");
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let has_point = |h: &Headless, id: u64| h.app.session.catalog.photo(PhotoId(id)).is_some_and(|p| p.meta.focus.is_some());
    assert!(h.step_until(SETTLE, |h| has_point(h, 9001)), "read by itself");
    assert!(h.step_until(T, |h| h.app.session.activity.list().iter().all(|t| t.kind != "focus")), "its row goes when it is done");
    add(&mut h.app, 9002, "later.ARW");
    let spec = h.app.session.commands().into_iter().find(|c| c.id == "photo.readFocusPoints").expect("the command");
    assert_eq!(spec.menu, vec!["Metadata"]);
    let r = run(&mut h, "photo.readFocusPoints", json!({}));
    assert_eq!(r["queued"], 1, "{r}");
    assert!(h.step_until(SETTLE, |h| has_point(h, 9002)));
    let _ = std::fs::remove_dir_all(&dir);
}
