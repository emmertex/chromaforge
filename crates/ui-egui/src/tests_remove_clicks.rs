//! Retouching with clicks: every click on the photo with the Remove tool's brush is a spot of its own, and a drag is
//! one stroke. + New stays latched, so nothing joins a new click to the spot before it unless Add or Subtract is
//! pressed; with Add, a spot covers the brush's dots and nothing between or around them.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::panels::detail::Gesture;
use crate::{LccApp, Services};

#[path = "tests_remove_sharp.rs"]
mod sharp;

const T: Duration = Duration::from_secs(20);

fn detail(mode: &str) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "panel.remove"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.tool = mode.into();
    h.app.ui.remove_tool = mode.into();
    h.app.ui.remove_size = 0.01;
    h.settle(Duration::from_secs(120));
    h
}

fn spots(h: &Headless) -> Vec<lcc_develop::Spot> {
    let id = h.app.session.active().expect("active photo");
    h.app.session.develop_of(id).unwrap_or_default().spots.clone()
}

fn pointer(h: &mut Headless, events: serde_json::Value) {
    let r = h.request("ui.pointer", json!({ "events": events }), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
}

fn click(h: &mut Headless, x: f64, y: f64) {
    pointer(h, json!([{"kind": "down", "x": x, "y": y}, {"kind": "up", "x": x, "y": y}]));
}

/// One round dab of the brush's size at (x, y).
fn assert_dab(s: &lcc_develop::Spot, x: f64, y: f64, what: &str) {
    assert_eq!(s.points.len(), 1, "{what}: one dab, got {:?}", s.points);
    let p = s.points[0];
    assert!((p.x - x).abs() < 0.01 && (p.y - y).abs() < 0.01, "{what}: at ({x}, {y}), got {p:?}");
    assert!((s.size - 0.01).abs() < 1e-6, "{what}: the brush's size, got {}", s.size);
    assert!(s.selection.is_none(), "{what}: a plain spot");
}

#[test]
fn two_clicks_make_two_spots_in_every_mode() {
    for mode in ["remove", "fill", "heal", "clone"] {
        let mut h = detail(mode);
        click(&mut h, 0.3, 0.4);
        click(&mut h, 0.7, 0.6);
        let s = spots(&h);
        assert_eq!(s.len(), 2, "{mode}: two clicks, two spots: {:?}", s.iter().map(|s| s.points.len()).collect::<Vec<_>>());
        assert_dab(&s[0], 0.3, 0.4, mode);
        assert_dab(&s[1], 0.7, 0.6, mode);
    }
}

#[test]
fn a_drag_beside_a_selected_spot_is_a_stroke_of_its_own() {
    let mut h = detail("fill");
    click(&mut h, 0.3, 0.4);
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.6, "y": 0.7}, {"kind": "drag", "x": 0.62, "y": 0.7}, {"kind": "drag", "x": 0.64, "y": 0.7}, {"kind": "up", "x": 0.64, "y": 0.7}]),
    );
    let s = spots(&h);
    assert_eq!(s.len(), 2, "the drag is its own spot");
    assert_dab(&s[0], 0.3, 0.4, "the click");
    assert!(s[1].points.iter().all(|p| p.x > 0.55), "only where it was dragged: {:?}", s[1].points);
}

#[test]
fn a_heal_click_with_a_remove_spot_selected_makes_a_heal_spot() {
    let mut h = detail("fill");
    click(&mut h, 0.3, 0.4);
    assert_eq!(h.app.session.active_spot, Some(0));
    // the tool changes by its key: the Remove spot stays selected
    h.app.ui.tool = "heal".into();
    h.app.ui.remove_tool = "heal".into();
    click(&mut h, 0.7, 0.6);
    let s = spots(&h);
    assert_eq!(s.len(), 2);
    if s[1].mode == lcc_develop::SpotMode::Heal {
        assert_dab(&s[1], 0.7, 0.6, "heal");
    }
    assert_dab(&s[0], 0.3, 0.4, "the Remove spot is untouched");
}

#[test]
fn a_stroke_whose_release_never_arrived_does_not_join_the_next_click() {
    let mut h = detail("heal");
    // (a release on a frame the view was zooming never reaches the tool)
    h.app.gesture = Some(Gesture::Spot { points: vec![lcc_geom::Point::new(0.3, 0.4)] });
    click(&mut h, 0.7, 0.6);
    let s = spots(&h);
    let last = s.last().expect("the click made a spot");
    assert_dab(last, 0.7, 0.6, "the click after a lost release");
    assert!(s.iter().all(|s| s.points.len() == 1), "no spot spans the two places");
}

#[test]
fn add_pressed_grows_the_selected_spot() {
    let mut h = detail("fill");
    click(&mut h, 0.3, 0.4);
    let r = h.request("ui.clickWidget", json!({"id": "button:removeSelAdd"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
    click(&mut h, 0.34, 0.4);
    let s = spots(&h);
    assert_eq!(s.len(), 1, "added to the selected spot");
    assert_eq!(s[0].selection.as_ref().map(|s| s.parts.len()), Some(2));
}

fn press(h: &mut Headless, button: &str) {
    let r = h.request("ui.clickWidget", json!({ "id": button }), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
}

/// How far a point of the photo is from (x, y), as a fraction of its long edge.
fn away(h: &Headless, p: lcc_geom::Point, x: f64, y: f64) -> f64 {
    let id = h.app.session.active().expect("active photo");
    let photo = h.app.session.catalog.photo(id).expect("in the catalog");
    let (w, hh) = (f64::from(photo.width), f64::from(photo.height));
    ((p.x - x) * w).hypot((p.y - y) * hh) / w.max(hh)
}

#[test]
fn add_clicks_cover_the_brushs_dots_and_nothing_else() {
    let mut h = detail("fill");
    h.app.ui.remove_size = 0.003;
    click(&mut h, 0.3, 0.4);
    press(&mut h, "button:removeSelAdd");
    click(&mut h, 0.45, 0.4);
    click(&mut h, 0.6, 0.55);
    let s = spots(&h);
    assert_eq!(s.len(), 1, "Add grows the selected spot");
    let reach = s[0]
        .points
        .iter()
        .map(|p| [(0.3, 0.4), (0.45, 0.4), (0.6, 0.55)].iter().map(|(x, y)| away(&h, *p, *x, *y)).fold(f64::MAX, f64::min) + s[0].size);
    let widest = reach.fold(0.0, f64::max);
    assert!(widest < 0.003 * 1.2, "every dab stays within the brush's circle of a click: reaches {widest:.5}");
    for (x, y) in [(0.3, 0.4), (0.45, 0.4), (0.6, 0.55)] {
        assert!(s[0].points.iter().any(|p| away(&h, *p, x, y) < 0.001), "the click at ({x}, {y}) is covered");
    }
}

#[test]
fn new_stays_latched_until_add_is_pressed() {
    let mut h = detail("fill");
    click(&mut h, 0.3, 0.4);
    press(&mut h, "button:removeSelAdd");
    click(&mut h, 0.32, 0.4);
    assert_eq!(spots(&h).len(), 1, "Add");
    press(&mut h, "button:removeNew");
    click(&mut h, 0.5, 0.6);
    click(&mut h, 0.7, 0.6);
    click(&mut h, 0.7, 0.3);
    assert_eq!(spots(&h).len(), 4, "+ New once: every click after it is a spot of its own");
}

fn key(h: &mut Headless, key: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": key, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(120));
}

/// The brush's settings are for the next stroke: a finished spot stays as it was painted until it is picked.
#[test]
fn changing_the_brush_leaves_a_finished_spot_as_it_was_painted() {
    let mut h = detail("fill");
    click(&mut h, 0.3, 0.4);
    let painted = spots(&h)[0].clone();
    key(&mut h, "]", false);
    key(&mut h, "]", false);
    key(&mut h, "[", true);
    press(&mut h, "button:removeMode-heal");
    assert_eq!(spots(&h), std::slice::from_ref(&painted), "the finished spot");
    assert!(h.app.ui.remove_size > 0.01 * 1.3, "the brush grew: {}", h.app.ui.remove_size);
    assert_eq!(h.app.ui.tool, "heal");
    click(&mut h, 0.7, 0.6);
    let s = spots(&h);
    assert_eq!(s.len(), 2);
    assert_eq!(s[0], painted, "still as painted");
    assert!(s[1].size > painted.size * 1.3 && s[1].mode == lcc_develop::SpotMode::Heal, "the next stroke takes the new brush: {:?}", s[1]);
    // clicked on the photo, a spot is picked: now the keys are about it
    click(&mut h, 0.3, 0.4);
    assert_eq!(h.app.session.picked_spot(), Some(0));
    let brush = h.app.ui.remove_size;
    key(&mut h, "]", false);
    let s = spots(&h);
    assert_eq!(s.len(), 2);
    assert!(s[0].size > painted.size * 1.1, "resized on purpose");
    assert_eq!(h.app.ui.remove_size, brush);
}
