//! Headless tests of mask pins against the armed mask tools: a press on a mask's pin selects that mask (a drag moves
//! it) and never makes a mask, a stroke or a pick of its own, whichever tool is armed.

use std::time::Duration;

use lcc_develop::MaskShape;
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The masking panel on the demo photo, with every pin showing, and a Linear gradient (mask 1, its pin in the
/// middle of the photo) already on it. Nothing is selected and no tool is armed.
fn photo_with_a_gradient() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.masking", json!({}));
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.4], "end": [0.5, 0.6]}));
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    exec(&mut h, "mask.select", json!({"id": null}));
    h.settle(SETTLE);
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn pointer(h: &mut Headless, events: serde_json::Value) {
    let r = h.request("ui.pointer", json!({"events": events}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn masks(h: &Headless) -> Vec<lcc_develop::Mask> {
    let id = h.app.session.active().expect("active photo");
    h.app.session.develop_of(id).unwrap_or_default().masks.clone()
}

fn click_pin(h: &mut Headless) {
    pointer(h, json!([{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]));
}

/// A press on the pin of a mask that is not selected, with a tool armed for a new mask: the mask is selected, no
/// second mask exists, and the tool is put away.
fn a_click_on_a_pin_with_a_tool_armed_only_selects(tool: &str) {
    let mut h = photo_with_a_gradient();
    exec(&mut h, &format!("tool.{tool}"), json!({}));
    h.settle(SETTLE);
    assert_eq!(h.app.session.active_mask, None, "arming selects nothing");
    let before = masks(&h);
    click_pin(&mut h);
    assert_eq!(masks(&h), before, "{tool}: a click on a pin makes no mask and changes none");
    assert_eq!(h.app.session.active_mask, Some(1), "{tool}: the pin's mask is selected");
    assert!(h.app.ui.mask_new.is_none(), "{tool}: the tool waiting for a new mask is put away");
}

#[test]
fn a_linear_tool_click_on_a_pin_selects_that_mask_and_makes_none() {
    a_click_on_a_pin_with_a_tool_armed_only_selects("linear");
}

#[test]
fn a_radial_tool_click_on_a_pin_selects_that_mask_and_makes_none() {
    a_click_on_a_pin_with_a_tool_armed_only_selects("radial");
}

#[test]
fn a_brush_click_on_a_pin_selects_that_mask_and_paints_nothing() {
    a_click_on_a_pin_with_a_tool_armed_only_selects("brush");
}

/// The bug as reported: a Linear tool armed, the press on the old gradient's pin and a drag moves that gradient;
/// no mask is made.
#[test]
fn dragging_a_pin_with_a_gradient_tool_armed_moves_that_mask_and_makes_none() {
    for tool in ["linear", "radial", "brush"] {
        let mut h = photo_with_a_gradient();
        exec(&mut h, &format!("tool.{tool}"), json!({}));
        h.settle(SETTLE);
        let before = masks(&h);
        pointer(&mut h, json!([{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.6, "y": 0.55}, {"kind": "up", "x": 0.6, "y": 0.55}]));
        let after = masks(&h);
        assert_eq!(after.len(), before.len(), "{tool}: no mask was made");
        assert_eq!(h.app.session.active_mask, Some(1), "{tool}: the pin's mask is selected");
        let MaskShape::Linear { start, end } = after[0].components[0].shape.clone() else { panic!("{tool}: linear") };
        let mid = ((start.x + end.x) / 2.0, (start.y + end.y) / 2.0);
        assert!((mid.0 - 0.6).abs() < 0.01 && (mid.1 - 0.55).abs() < 0.01, "{tool}: the gradient moved with the pin: {mid:?}");
        assert_eq!(after[0].components.len(), 1, "{tool}: nothing was added to it");
    }
}

/// A press that is not on a pin still makes the mask (the pin test must not swallow every press).
#[test]
fn a_gradient_tool_press_off_the_pins_still_makes_a_mask() {
    let mut h = photo_with_a_gradient();
    exec(&mut h, "tool.radial", json!({}));
    h.settle(SETTLE);
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "up", "x": 0.2, "y": 0.2}]));
    assert_eq!(masks(&h).len(), 2, "a click away from every pin places a gradient");
}
