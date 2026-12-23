//! Settings ▸ Interface ▸ When dragging a crop, move: Crop box. The photo stays where it is, at the same scale, and the box moves
//! over it. "Photo", the default, keeps the Crop tool as it was (`tests_crop_frame.rs`).

use std::time::Duration;

use egui::{Pos2, Rect, pos2, vec2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::CropDragMoves;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

fn exec(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn run(h: &mut Headless, command: &str, params: Value) {
    exec(h, command, params);
    h.settle(T);
}

/// The Crop tool open on a demo photo, `setup` run, with the crop box as the thing a drag moves or not.
fn open(moves: &str, setup: &[(&str, Value)]) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.ui.tool_overlay = crate::state::ToolOverlay::Always;
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "view.cropDragMoves", json!({"to": moves}));
    exec(&mut h, "panel.crop", json!({}));
    for (c, p) in setup {
        exec(&mut h, c, p.clone());
    }
    h.settle(T);
    h
}

fn small() -> (&'static str, Value) {
    ("crop.set", json!({"rect": [0.42, 0.42, 0.58, 0.58]}))
}

fn crop(h: &Headless) -> lcc_geom::CropGeometry {
    let id = h.app.session.active().expect("a photo");
    h.app.session.develop_of(id).expect("the photo").crop.geometry
}

fn corners(h: &Headless) -> [Pos2; 4] {
    [0, 1, 2, 3].map(|i| {
        let id = format!("cropHandle:{i}");
        h.app.widgets.iter().find(|(w, _)| *w == id).map(|(_, r)| r.center()).expect("the crop box's handles")
    })
}

fn boxed(h: &Headless) -> Rect {
    Rect::from_points(&corners(h))
}

fn photo(h: &Headless) -> Rect {
    h.app.image_rect.expect("the photo on screen")
}

fn same(a: Rect, b: Rect) -> bool {
    a.min.distance(b.min) < 0.05 && a.max.distance(b.max) < 0.05
}

#[track_caller]
fn assert_still(h: &Headless, at: Rect, what: &str) {
    assert!(same(photo(h), at), "{what}: the photo moved or changed size, {at:?} → {:?}", photo(h));
}

fn button(h: &mut Headless, at: Pos2, button: egui::PointerButton, pressed: bool) {
    h.events.push(egui::Event::PointerButton { pos: at, button, pressed, modifiers: Default::default() });
}

/// Press at `from`, drag by `by` in steps and release, the photo checked on every frame.
#[track_caller]
fn drag_still(h: &mut Headless, from: Pos2, by: egui::Vec2, what: &str) {
    let at = photo(h);
    h.events.push(egui::Event::PointerMoved(from));
    h.step();
    button(h, from, egui::PointerButton::Primary, true);
    h.step();
    assert_still(h, at, &format!("{what}, pressed"));
    for k in 1..=4 {
        h.events.push(egui::Event::PointerMoved(from + by * (k as f32 / 4.0)));
        for _ in 0..2 {
            h.step();
            assert_still(h, at, &format!("{what}, dragging"));
        }
    }
    button(h, from + by, egui::PointerButton::Primary, false);
    for _ in 0..3 {
        h.step();
        assert_still(h, at, &format!("{what}, released"));
    }
    h.settle(T);
    assert_still(h, at, &format!("{what}, settled"));
}

fn cases() -> Vec<(&'static str, Vec<(&'static str, Value)>)> {
    let zoom = ("view.navigate", json!({"zoom": {"percent": 50.0}}));
    vec![
        ("fit", vec![small()]),
        ("zoomed", vec![small(), zoom.clone()]),
        ("straightened", vec![small(), ("crop.straighten", json!({"angle": 8.0}))]),
        ("straightened, zoomed", vec![small(), ("crop.straighten", json!({"angle": -6.0})), zoom]),
        ("rotated 90", vec![("photo.rotateLeft", json!({})), small()]),
        ("flipped", vec![("photo.flipHorizontal", json!({})), ("photo.flipVertical", json!({})), small()]),
        ("extend", vec![small(), ("crop.extend", json!({"on": true}))]),
        (
            "lens constraint",
            vec![
                ("develop.set", json!({"control": "geometry.vertical", "value": 30})),
                ("develop.merge", json!({"settings": {"geometry": {"constrain_crop": true}}})),
                small(),
            ],
        ),
    ]
}

#[test]
fn a_small_crop_moved_a_long_way_while_zoomed_leaves_the_photo_still() {
    let mut h = open("box", &[("crop.set", json!({"rect": [0.46, 0.46, 0.54, 0.54]})), ("view.navigate", json!({"zoom": {"percent": 50.0}}))]);
    let (before, start) = (boxed(&h), crop(&h));
    drag_still(&mut h, before.center(), vec2(280.0, 150.0), "move");
    assert!(crop(&h).rect.x0 > start.rect.x0 && crop(&h).rect.y0 > start.rect.y0, "the box moved the way of the pointer");
    let moved = boxed(&h).center() - before.center();
    assert!((moved - vec2(280.0, 150.0)).length() < 2.0, "1:1 with the pointer: {moved:?}");
}

#[test]
fn a_large_move_and_resize_leave_the_photo_still() {
    for (name, setup) in cases() {
        let mut h = open("box", &setup);
        let start = crop(&h);
        let from = boxed(&h).center();
        drag_still(&mut h, from, vec2(150.0, 90.0), &format!("{name}: move"));
        assert_ne!(crop(&h), start, "{name}: the move changes the crop");
        let was = boxed(&h);
        drag_still(&mut h, was.left_top(), vec2(-90.0, -70.0), &format!("{name}: corner"));
        assert!(boxed(&h).width() > was.width() + 10.0, "{name}: the corner drag grew the box, {was:?} → {:?}", boxed(&h));
        assert!(boxed(&h).right_bottom().distance(was.right_bottom()) < 1.5, "{name}: the opposite corner stays, {was:?} → {:?}", boxed(&h));
        let was = boxed(&h);
        drag_still(&mut h, was.left_center(), vec2(-80.0, 0.0), &format!("{name}: side"));
        assert!(boxed(&h).width() > was.width() + 10.0, "{name}: the side drag grew the box");
        let at = photo(&h);
        for c in ["edit.undo", "edit.undo", "edit.undo", "edit.redo", "edit.redo", "edit.redo"] {
            let was = crop(&h);
            run(&mut h, c, json!({}));
            assert_ne!(crop(&h), was, "{name}: {c}");
            assert_still(&h, at, &format!("{name}: {c} of a move or resize"));
        }
    }
}

#[test]
fn x_a_new_ratio_undo_and_redo_leave_the_photo_still() {
    for (name, setup) in cases() {
        let mut h = open("box", &setup);
        let at = photo(&h);
        for (c, p) in [
            ("crop.rotateAspect", json!({})),
            ("crop.aspect", json!({"aspect": "1x1"})),
            ("crop.aspect", json!({"aspect": "16x9"})),
            ("edit.undo", json!({})),
            ("edit.undo", json!({})),
            ("edit.redo", json!({})),
        ] {
            run(&mut h, c, p);
            assert_still(&h, at, &format!("{name}: {c}"));
        }
    }
}

fn focus_and_press(h: &mut Headless, handle: &str, key: &str) {
    let id = crate::canvas_keys::id(handle);
    h.step();
    h.view.ctx.memory_mut(|m| m.request_focus(id));
    h.step();
    h.step();
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(id), "{handle} takes the focus");
    let r = h.request("ui.key", json!({"key": key}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
}

#[test]
fn arrows_move_the_box_their_own_way_over_a_still_photo() {
    for (name, setup) in cases() {
        // (turned a quarter or flipped, the arrows still follow the screen)
        let mut h = open("box", &setup);
        let at = photo(&h);
        for (key, way) in [("right", vec2(1.0, 0.0)), ("down", vec2(0.0, 1.0)), ("left", vec2(-1.0, 0.0)), ("up", vec2(0.0, -1.0))] {
            let was = boxed(&h).center();
            focus_and_press(&mut h, "crop:8", key);
            assert_still(&h, at, &format!("{name}: arrow {key}"));
            let moved = boxed(&h).center() - was;
            assert!(moved.dot(way) > 0.1, "{name}: arrow {key} moved the box {moved:?}");
        }
    }
}

/// "Photo" mode keeps the arrows as they were: fitted, the box keeps the middle and the photo goes the
/// other way; zoomed, the view holds and the box goes the arrow's way.
#[test]
fn photo_mode_arrows_are_unchanged() {
    let mut h = open("photo", &[small()]);
    let (b, p) = (boxed(&h).center(), photo(&h).center());
    focus_and_press(&mut h, "crop:8", "right");
    assert!(boxed(&h).center().distance(b) < 0.75, "fitted: the box stays");
    assert!(photo(&h).center().x < p.x - 0.5, "fitted: the photo goes left");

    let mut h = open("photo", &[small(), ("view.navigate", json!({"zoom": {"percent": 50.0}}))]);
    let (b, p) = (boxed(&h).center(), photo(&h));
    focus_and_press(&mut h, "crop:8", "right");
    assert!(boxed(&h).center().x > b.x + 0.5, "zoomed: the box goes right");
    assert_still(&h, p, "zoomed");
}

/// The photo's corners as drawn on the last frame.
fn drawn_photo(h: &Headless) -> Vec<Vec<Pos2>> {
    fn walk(s: &egui::Shape, photo: Rect, out: &mut Vec<Vec<Pos2>>) {
        match s {
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, photo, out)),
            egui::Shape::Mesh(m) if m.texture_id != egui::TextureId::default() && m.vertices.len() == 4 => {
                let pts: Vec<Pos2> = m.vertices.iter().map(|v| v.pos).collect();
                if same(Rect::from_points(&pts), photo) {
                    out.push(pts);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    h.view.shapes.iter().for_each(|s| walk(&s.shape, photo(h), &mut out));
    out
}

/// The photo and what is drawn over it come from one view in every frame, also while a drag changes the
/// crop: the box's outline is where its handles are, and the photo's mesh where the view says it is.
#[test]
fn photo_and_overlay_are_drawn_from_the_same_frame() {
    for moves in ["box", "photo"] {
        let mut h = open(moves, &[small()]);
        let from = boxed(&h).center();
        h.events.push(egui::Event::PointerMoved(from));
        h.step();
        button(&mut h, from, egui::PointerButton::Primary, true);
        h.step();
        for k in 1..=6 {
            h.events.push(egui::Event::PointerMoved(from + vec2(30.0, 20.0) * k as f32));
            h.step();
            assert!(!drawn_photo(&h).is_empty(), "{moves}: the photo is drawn where the view says");
            let c = corners(&h);
            let outlined = h.view.shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Path(p) if p.closed && p.points.len() == 4 && p.points.iter().zip(c).all(|(a, b)| a.distance(b) < 0.05))
            });
            assert!(outlined, "{moves}: outline and handles agree");
            // the shade outside the box has the photo's own corners among its vertices
            let shade = drawn_photo(&h)[0].iter().all(|q| {
                h.view.shapes.iter().any(|s| {
                    matches!(&s.shape, egui::Shape::Mesh(m) if m.texture_id == egui::TextureId::default() && m.vertices.iter().any(|v| v.pos.distance(*q) < 0.05))
                })
            });
            assert!(shade, "{moves}: the shade lies on the photo");
        }
    }
}

/// The length of the photo's top edge on screen: its scale, whatever its angle.
fn top_edge(h: &Headless) -> f32 {
    let q = drawn_photo(h).first().cloned().expect("the photo's mesh");
    q[0].distance(q[1])
}

#[test]
fn straightening_keeps_scale_and_box_place_until_fit() {
    let mut h = open("box", &[("crop.set", json!({"rect": [0.3, 0.3, 0.7, 0.7]}))]);
    let from = boxed(&h).center();
    drag_still(&mut h, from, vec2(60.0, 40.0), "move");
    let (scale, centre) = (top_edge(&h), boxed(&h).center());
    let from = pos2(photo(&h).left() - 20.0, photo(&h).center().y);
    h.events.push(egui::Event::PointerMoved(from));
    h.step();
    button(&mut h, from, egui::PointerButton::Primary, true);
    h.step();
    for k in 1..=4 {
        h.events.push(egui::Event::PointerMoved(from - vec2(0.0, 30.0 * k as f32)));
        h.step();
        h.step();
    }
    assert!(crop(&h).angle > 5.0, "the drag turns the photo: {}", crop(&h).angle);
    let held = photo(&h);
    button(&mut h, from - vec2(0.0, 120.0), egui::PointerButton::Primary, false);
    h.settle(T);
    assert_still(&h, held, "release after straightening");
    assert!((top_edge(&h) - scale).abs() < 0.5, "same scale: {scale} → {}", top_edge(&h));
    assert!(boxed(&h).center().distance(centre) < 0.75, "the box keeps its place");
    // then a move keeps the turned photo still too
    let from = boxed(&h).center();
    drag_still(&mut h, from, vec2(-50.0, -30.0), "move, straightened");
    let canvas = h.app.canvas_rect.expect("the canvas");
    assert!(!canvas.contains_rect(photo(&h)), "the turned photo's corners run off the view");
    // Fit, though the zoom is Fit already, brings all of it back, by each way of asking
    for (c, p) in [("view.zoomFit", json!({})), ("view.zoomLevel", json!({"level": "fit"})), ("view.navigate", json!({"zoom": "fit"}))] {
        let start = crop(&h);
        run(&mut h, c, p);
        assert!(canvas.contains_rect(photo(&h)), "{c}: the whole turned photo is in view: {:?} in {canvas:?}", photo(&h));
        assert!((photo(&h).center() - canvas.center()).length() < 40.0, "{c}: and in the middle");
        assert_eq!(crop(&h), start, "{c} leaves the crop");
        run(&mut h, "crop.straighten", json!({"angle": 20.0}));
        run(&mut h, "crop.straighten", json!({"angle": start.angle}));
    }
}

#[test]
fn explicit_actions_refit_without_changing_the_crop() {
    let mut h = open("box", &[small()]);
    let start = crop(&h);
    let fitted = photo(&h);
    run(&mut h, "view.cropDragMoves", json!({"to": "photo"}));
    assert_eq!(crop(&h), start);
    run(&mut h, "view.cropDragMoves", json!({"to": "box"}));
    assert_eq!(crop(&h), start);
    assert_still(&h, fitted, "switched there and back");

    // Extend Past the Edge: the whole allowed area in view
    run(&mut h, "crop.extend", json!({"on": true}));
    let canvas = h.app.canvas_rect.expect("the canvas");
    assert!(photo(&h).width() < fitted.width() * 0.75, "smaller, to leave the room around it: {:?}", photo(&h));
    let allowed = Rect::from_center_size(photo(&h).center(), photo(&h).size() * 2.0);
    assert!(canvas.expand(1.0).contains_rect(allowed), "{allowed:?} in {canvas:?}");
    // and the box dragged to the far corner of it stays in view
    let far = boxed(&h).center();
    let at = photo(&h);
    drag_still(&mut h, far, vec2(600.0, 400.0), "move, extended");
    assert!(canvas.expand(1.0).contains_rect(boxed(&h)), "{:?}", boxed(&h));
    assert_still(&h, at, "extended");

    run(&mut h, "crop.extend", json!({"on": false}));
    run(&mut h, "crop.set", json!({"rect": [0.3, 0.3, 0.7, 0.7]}));
    run(&mut h, "photo.rotateLeft", json!({}));
    assert!(photo(&h).height() > photo(&h).width(), "a turned photo is fitted again");
    assert!(canvas.contains_rect(photo(&h)));
}

#[test]
fn reset_leaves_the_photo_still() {
    let mut h = open("box", &[small()]);
    let at = photo(&h);
    run(&mut h, "crop.reset", json!({}));
    assert_still(&h, at, "reset");
}

#[test]
fn a_middle_drag_pans_the_zoomed_photo_even_with_a_small_crop() {
    let mut h = open("box", &[("crop.set", json!({"rect": [0.48, 0.48, 0.52, 0.52]})), ("view.navigate", json!({"zoom": {"percent": 50.0}}))]);
    let (at, b, start) = (photo(&h), boxed(&h), crop(&h));
    let from = h.app.canvas_rect.expect("the canvas").center() + vec2(200.0, 100.0);
    h.events.push(egui::Event::PointerMoved(from));
    h.step();
    button(&mut h, from, egui::PointerButton::Middle, true);
    h.step();
    for k in 1..=4 {
        h.events.push(egui::Event::PointerMoved(from + vec2(30.0, 20.0) * k as f32));
        h.step();
    }
    button(&mut h, from + vec2(120.0, 80.0), egui::PointerButton::Middle, false);
    h.settle(T);
    let moved = photo(&h).min - at.min;
    // (the first few points of a drag are egui's to tell it from a click)
    assert!((moved - vec2(120.0, 80.0)).length() < 40.0, "the photo follows the pointer 1:1: {moved:?}");
    assert!(((boxed(&h).min - b.min) - moved).length() < 0.75, "and the box with it");
    assert_eq!(crop(&h), start);
}

#[test]
fn the_setting_is_photo_by_default_survives_a_restart_and_refuses_junk() {
    let mut h = open("box", &[]);
    let saved = serde_json::to_value(&h.app.ui).unwrap();
    assert_eq!(saved["settings"]["cropDragMoves"], "box");
    let back: crate::UiState = serde_json::from_value(saved).unwrap();
    assert_eq!(back.settings.crop_drag_moves, CropDragMoves::Box);
    for old in [
        json!({}),
        json!({"settings": {"cropDragMoves": "sideways"}}),
        json!({"settings": {"cropDragMoves": 7}}),
        json!({"settings": {"cropDragMoves": null}}),
    ] {
        let ui: crate::UiState = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(ui.settings.crop_drag_moves, CropDragMoves::Photo, "{old}");
    }
    for params in [json!({}), json!({"to": "sideways"}), json!({"to": 3}), json!({"to": null})] {
        let r = h.request("engine.execute", json!({"command": "view.cropDragMoves", "params": params.clone()}), T);
        assert_eq!(r["ok"], false, "{params}: {r}");
    }
    assert_eq!(h.app.ui.settings.crop_drag_moves, CropDragMoves::Box);
}

/// A straightening leaves the photo off the place a fresh fit puts it: a pan starts from where it is.
#[test]
fn a_pan_after_straightening_starts_where_the_photo_is() {
    let mut h = open("box", &[("crop.set", json!({"rect": [0.2, 0.2, 0.4, 0.4]})), ("view.navigate", json!({"zoom": {"percent": 50.0}}))]);
    run(&mut h, "crop.straighten", json!({"angle": 15.0}));
    let at = photo(&h);
    let from = h.app.canvas_rect.expect("the canvas").center();
    h.events.push(egui::Event::PointerMoved(from));
    h.step();
    button(&mut h, from, egui::PointerButton::Middle, true);
    h.step();
    for k in 1..=5 {
        let was = photo(&h).min;
        h.events.push(egui::Event::PointerMoved(from + vec2(8.0, 6.0) * k as f32));
        h.step();
        assert!((photo(&h).min - was).length() < 25.0, "no jump: {was:?} → {:?}", photo(&h).min);
    }
    button(&mut h, from + vec2(40.0, 30.0), egui::PointerButton::Middle, false);
    h.settle(T);
    assert!((photo(&h).min - at.min).length() < 55.0, "{at:?} → {:?}", photo(&h));
}

/// "Photo" mode: every way of asking for Fit lays the view out as a freshly fitted one, from a zoomed view
/// and when the zoom is Fit already.
#[test]
fn photo_mode_fit_commands_give_the_fitted_view() {
    for layout in [None, Some("view.compactLayout")] {
        let mut h = open("photo", &[("crop.set", json!({"rect": [0.15, 0.2, 0.45, 0.5]})), ("crop.straighten", json!({"angle": 7.0}))]);
        if let Some(c) = layout {
            run(&mut h, c, json!({}));
        }
        let fresh = (photo(&h), boxed(&h));
        let mut routes = vec!["view.zoomFit", "view.zoomLevel", "view.navigate"];
        if layout.is_some() {
            routes.push("bar");
        }
        for route in routes {
            for zoomed_first in [true, false] {
                if zoomed_first {
                    run(&mut h, "view.navigate", json!({"zoom": {"percent": 50.0}, "pan": [0.3, 0.6]}));
                    assert!(!same(photo(&h), fresh.0), "{route}: zoomed");
                }
                match route {
                    "view.zoomLevel" => run(&mut h, route, json!({"level": "fit"})),
                    "view.navigate" => run(&mut h, route, json!({"zoom": "fit"})),
                    "bar" => {
                        let r = h.request("ui.clickWidget", json!({"id": "dropdown:zoom"}), T);
                        assert_eq!(r["ok"], true, "{r}");
                        h.settle(T);
                        let at = text_at(&h, "Fit").expect("the Fit choice");
                        h.events.push(egui::Event::PointerMoved(at));
                        h.step();
                        button(&mut h, at, egui::PointerButton::Primary, true);
                        h.step();
                        button(&mut h, at, egui::PointerButton::Primary, false);
                        h.settle(T);
                        assert_eq!(h.app.ui.zoom, crate::state::Zoom::Fit, "the bar's Fit");
                    }
                    _ => run(&mut h, route, json!({})),
                }
                let now = (photo(&h), boxed(&h));
                assert!(same(now.0, fresh.0) && same(now.1, fresh.1), "{layout:?} {route}, zoomed first {zoomed_first}: {fresh:?} → {now:?}");
            }
        }
    }
}

/// Where the topmost text reading `word` is drawn: a row of an open menu.
fn text_at(h: &Headless, word: &str) -> Option<Pos2> {
    fn walk(s: &egui::Shape, word: &str) -> Option<Pos2> {
        match s {
            egui::Shape::Vec(v) => v.iter().rev().find_map(|s| walk(s, word)),
            egui::Shape::Text(t) if t.galley.text() == word => Some(t.pos + t.galley.size() / 2.0),
            _ => None,
        }
    }
    h.view.shapes.iter().rev().find_map(|s| walk(&s.shape, word))
}

fn drawn_whole(h: &Headless, word: &str) -> bool {
    fn walk(s: &egui::Shape, word: &str) -> bool {
        match s {
            egui::Shape::Vec(v) => v.iter().any(|s| walk(s, word)),
            egui::Shape::Text(t) => t.galley.text() == word && !t.galley.elided,
            _ => false,
        }
    }
    h.view.shapes.iter().any(|s| walk(&s.shape, word))
}

fn has_widget(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| *w == id)
}

/// The choice is made in Settings ▸ Interface, in every layout, and holds at once with the Crop tool open.
/// No Crop panel offers it.
#[test]
fn the_setting_is_in_settings_and_not_in_the_crop_panel() {
    for layout in [None, Some("view.compactLayout"), Some("view.modernLayout")] {
        let mut h = open("photo", &[small()]);
        if let Some(c) = layout {
            run(&mut h, c, json!({}));
            if c == "view.modernLayout" {
                run(&mut h, "modern.group", json!({"group": "Crop"}));
            }
        }
        for gone in ["dropdown:cropDragMoves", "button:cropDragMoves-0"] {
            assert!(!has_widget(&h, gone), "{layout:?}: {gone} in the Crop panel");
        }
        assert!(!drawn_whole(&h, "Crop box"), "{layout:?}: the Crop panel names no crop box choice");
        h.app.ui.settings.settings_tab = "interface".into();
        h.app.ui.settings.settings_size = Some([900.0, 3600.0]);
        let size = h.size;
        h.size = vec2(1600.0, 4000.0);
        run(&mut h, "app.settings", json!({}));
        h.step();
        let title = "When dragging a crop, move";
        // (the Modern layout writes card titles in capitals)
        assert!(drawn_whole(&h, title) || drawn_whole(&h, &title.to_uppercase()), "{layout:?}: the title is cut off or missing");
        for (i, want) in [(1, CropDragMoves::Box), (0, CropDragMoves::Photo), (1, CropDragMoves::Box)] {
            if has_widget(&h, "dropdown:cropDragMoves") {
                let r = h.request("ui.clickWidget", json!({"id": "dropdown:cropDragMoves"}), T);
                assert_eq!(r["ok"], true, "{layout:?}: {r}");
                h.settle(T);
            }
            let r = h.request("ui.clickWidget", json!({"id": format!("button:cropDragMoves-{i}")}), T);
            assert_eq!(r["ok"], true, "{layout:?}: {r}");
            h.settle(T);
            assert_eq!(h.app.ui.settings.crop_drag_moves, want, "{layout:?}");
        }
        // (the dialog closed, the open tool already works the new way: a drag leaves the photo still)
        h.app.ui.dialog = None;
        h.size = size;
        h.settle(T);
        let from = boxed(&h).center();
        drag_still(&mut h, from, vec2(60.0, 40.0), &format!("{layout:?}: after choosing in Settings"));
    }
}

/// The setting's card reads in full in every language and layout.
#[test]
fn the_settings_card_is_whole_in_every_language() {
    for language in crate::i18n::Locale::ALL {
        for layout in [None, Some("view.compactLayout"), Some("view.modernLayout")] {
            let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
            let mut h = Headless::new(app, [1600.0, 4000.0], 1.0);
            h.app.ui.language = *language;
            if let Some(c) = layout {
                run(&mut h, c, json!({}));
            }
            h.app.ui.settings.settings_tab = "interface".into();
            h.app.ui.settings.settings_size = Some([900.0, 3600.0]);
            run(&mut h, "app.settings", json!({}));
            for word in ["When dragging a crop, move", "Photo", "Crop box"] {
                let shown = crate::i18n::tr(word);
                assert!(
                    drawn_whole(&h, shown) || drawn_whole(&h, &shown.to_uppercase()),
                    "{}, {layout:?}: {shown} is cut off or missing",
                    language.code()
                );
            }
        }
    }
}

/// A click on an overview map brings the point clicked on to the middle: the mini map over the zoomed photo,
/// and the Navigator panel's.
#[test]
fn a_click_on_an_overview_map_goes_to_that_point() {
    for (name, extra) in
        [("plain", None), ("straightened", Some(("crop.straighten", json!({"angle": 8.0})))), ("extend", Some(("crop.extend", json!({"on": true}))))]
    {
        let mut h = open("box", &[("crop.set", json!({"rect": [0.35, 0.25, 0.65, 0.7]}))]);
        h.app.ui.navigator = true;
        if let Some((c, p)) = extra {
            run(&mut h, c, p);
        }
        run(&mut h, "view.navigate", json!({"zoom": {"percent": 100.0}, "pan": [0.5, 0.5]}));
        for (u, v) in [(0.3_f32, 0.35_f32), (0.7, 0.6)] {
            for panel in [false, true] {
                if panel {
                    crate::panels::navigator::pan_to(&mut h.app, u, v);
                    h.settle(T);
                } else {
                    let map = h.app.widgets.iter().find(|(w, _)| w == "canvas:navigator").map(|(_, r)| *r).expect("the mini map");
                    let at = pos2(map.left() + u * map.width(), map.top() + v * map.height());
                    h.events.push(egui::Event::PointerMoved(at));
                    h.step();
                    button(&mut h, at, egui::PointerButton::Primary, true);
                    h.step();
                    button(&mut h, at, egui::PointerButton::Primary, false);
                    h.settle(T);
                }
                let p = photo(&h);
                let off = p.min + vec2(u * p.width(), v * p.height()) - h.app.canvas_rect.expect("the canvas").center();
                assert!(off.length() < 2.0, "{name}, panel {panel}, ({u}, {v}): {off:?} from the middle");
            }
        }
    }
}

/// The Fit buttons a person can click, in the bar under the photo and in the Navigator panel, fit the still
/// view again after a straightening, and so does the menu's Zoom to Fit.
#[test]
fn the_fit_buttons_fit_the_still_view_again() {
    for route in ["zoom:fitFill", "navigator:fitFill", "menu"] {
        let mut h = open("box", &[("crop.set", json!({"rect": [0.3, 0.3, 0.7, 0.7]}))]);
        if route == "navigator:fitFill" {
            run(&mut h, "module.develop", json!({}));
            h.app.ui.left_panel = true;
            h.settle(T);
        }
        run(&mut h, "crop.straighten", json!({"angle": 15.0}));
        let canvas = h.app.canvas_rect.expect("the canvas");
        // (held at the unturned photo.s scale: a fresh fit of the turned one is smaller)
        let held = photo(&h);
        assert_eq!(h.app.ui.zoom, crate::state::Zoom::Fit);
        let r = if route == "menu" {
            h.request("ui.menu.invoke", json!({"id": "view.zoomFit"}), T)
        } else {
            h.request("ui.clickWidget", json!({"id": route}), T)
        };
        assert_eq!(r["ok"], true, "{route}: {r}");
        h.settle(T);
        assert!(photo(&h).height() < held.height() - 10.0, "{route}: fitted again, smaller: {held:?} → {:?}", photo(&h));
        assert!(canvas.contains_rect(photo(&h)), "{route}: all of it is in view: {:?} in {canvas:?}", photo(&h));
    }
}
