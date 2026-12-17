//! Headless tests of the Path and Lasso mask tools on the photo (#1613): clicks place anchors, a drag from a new
//! anchor pulls out its curve, an anchor drags, and a lasso trace becomes an editable Path.

use std::time::Duration;

use lcc_develop::{MaskShape, PathNode};
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn masking() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.masking", json!({}));
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    h.settle(SETTLE);
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

fn pointer(h: &mut Headless, events: serde_json::Value) {
    let r = h.request("ui.pointer", json!({"events": events}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn click(h: &mut Headless, x: f64, y: f64) {
    pointer(h, json!([{"kind": "down", "x": x, "y": y}, {"kind": "up", "x": x, "y": y}]));
}

fn path(h: &Headless) -> Vec<PathNode> {
    let id = h.app.session.active().expect("active photo");
    let d = h.app.session.develop_of(id).unwrap_or_default();
    let m = d.masks.iter().find(|m| Some(m.id) == h.app.session.active_mask).expect("a selected mask");
    match m.components.iter().find_map(|c| match &c.shape {
        MaskShape::Path { nodes, .. } => Some(nodes.clone()),
        _ => None,
    }) {
        Some(n) => n,
        None => panic!("the mask has a Path"),
    }
}

#[test]
fn clicks_place_anchors_a_drag_pulls_a_curve_and_an_anchor_moves() {
    let mut h = masking();
    exec(&mut h, "tool.path", json!({}));
    h.settle(SETTLE);
    click(&mut h, 0.3, 0.3);
    assert_eq!(h.app.ui.mask_new, None, "the first click made the mask");
    click(&mut h, 0.7, 0.3);
    click(&mut h, 0.7, 0.7);
    assert_eq!(path(&h).len(), 3);
    assert!(path(&h).iter().all(|n| !n.is_curved()), "clicks place corners");
    // a press and drag places an anchor and pulls out its handles
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.3, "y": 0.7}, {"kind": "drag", "x": 0.25, "y": 0.6}, {"kind": "drag", "x": 0.2, "y": 0.5}, {"kind": "up", "x": 0.2, "y": 0.5}]),
    );
    let nodes = path(&h);
    assert_eq!(nodes.len(), 4);
    assert!(nodes[3].is_curved() && nodes[3].h_out.x < 0.0 && nodes[3].h_in.x > 0.0, "{:?}", nodes[3]);
    // dragging an anchor moves it
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.7, "y": 0.3}, {"kind": "drag", "x": 0.75, "y": 0.25}, {"kind": "drag", "x": 0.8, "y": 0.2}, {"kind": "up", "x": 0.8, "y": 0.2}]),
    );
    let nodes = path(&h);
    assert_eq!(nodes.len(), 4, "a drag on an anchor adds none");
    assert!((nodes[1].at.x - 0.8).abs() < 0.02 && (nodes[1].at.y - 0.2).abs() < 0.02, "{:?}", nodes[1]);
}

#[test]
fn a_lasso_trace_becomes_a_smooth_path_edited_with_the_path_tool() {
    let mut h = masking();
    exec(&mut h, "tool.lasso", json!({}));
    h.settle(SETTLE);
    let mut events = vec![json!({"kind": "down", "x": 0.7, "y": 0.5})];
    for i in 1..=48 {
        let a = i as f64 / 48.0 * std::f64::consts::TAU;
        events.push(json!({"kind": "drag", "x": 0.5 + 0.2 * a.cos(), "y": 0.5 + 0.2 * a.sin()}));
    }
    events.push(json!({"kind": "up", "x": 0.7, "y": 0.5}));
    pointer(&mut h, json!(events));
    let nodes = path(&h);
    assert!(nodes.len() >= 3 && nodes.iter().all(|n| n.is_curved()), "{nodes:?}");
    assert_eq!(h.app.ui.tool, "path");
}
