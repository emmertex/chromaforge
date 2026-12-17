//! Retouching zoomed in: adding a spot leaves the sharp picture on screen until the new render of it is back, never a
//! frame of the soft whole-photo render in between.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(180);

fn zoomed_in() -> Headless {
    let mut session = lcc_engine::Session::with_demo();
    session.execute("library.sort", &json!({"ascending": false})).expect("sort");
    session.selection = lcc_engine::Selection::single(session.visible_cloned()[0]);
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "filmstrip": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    for command in ["panel.remove", "view.zoom100"] {
        let r = h.request("engine.execute", json!({"command": command}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
    }
    h.settle(SETTLE);
    assert!(h.app.region_view.is_some(), "the view at 100 % is cut from the photo's own pixels");
    h
}

/// A patch of the photo on screen that no spot below touches.
fn patch(h: &Headless) -> Vec<egui::Color32> {
    let img = h.paint();
    let w = img.size[0];
    let canvas = h.app.canvas_rect.expect("a canvas");
    let (x0, y0) = (canvas.left() as usize + 40, canvas.top() as usize + 80);
    (y0..y0 + 160).flat_map(|y| (x0..x0 + 220).map(move |x| (x, y))).filter_map(|(x, y)| img.pixels.get(y * w + x).copied()).collect()
}

/// The share of the patch that changed.
fn changed(a: &[egui::Color32], b: &[egui::Color32]) -> f64 {
    let n = a.iter().zip(b).filter(|(a, b)| (0..3).any(|c| a[c].abs_diff(b[c]) > 6)).count();
    n as f64 / a.len().max(1) as f64
}

/// Add a spot on the part of the photo on screen, away from the patch, and look at every frame until it is rendered.
fn add_and_watch(h: &mut Headless, at: [f64; 2], what: &str) {
    let sharp = patch(h);
    h.app.session.execute("spot.add", &json!({"mode": "fill", "points": [at], "size": 0.004})).expect("a spot");
    let mut worst = 0.0f64;
    for _ in 0..4 {
        h.step();
        worst = worst.max(changed(&sharp, &patch(h)));
    }
    h.settle(SETTLE);
    worst = worst.max(changed(&sharp, &patch(h)));
    assert!(worst < 0.02, "{what}: {:.0} % of an untouched part of the picture changed on the way", worst * 100.0);
}

#[test]
fn a_new_spot_never_shows_a_soft_frame() {
    let mut h = zoomed_in();
    add_and_watch(&mut h, [0.53, 0.53], "the first spot");
    add_and_watch(&mut h, [0.55, 0.50], "the second spot");
    // and taking one away
    let sharp = patch(&h);
    h.app.session.execute("spot.delete", &json!({"index": 0})).expect("delete");
    h.step();
    assert!(changed(&sharp, &patch(&h)) < 0.02, "deleting a spot");
}
