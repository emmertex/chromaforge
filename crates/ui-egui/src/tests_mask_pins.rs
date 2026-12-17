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

/// Where a press lands in the grey beside the photo (inside the canvas), as photo-normalized coordinates.
fn beside_the_photo(h: &Headless) -> (f64, f64) {
    let (img, canvas) = (h.app.image_rect.expect("photo on screen"), h.app.canvas_rect.expect("canvas"));
    [(-0.04, 0.5), (1.04, 0.5), (0.5, -0.04), (0.5, 1.04)]
        .into_iter()
        .find(|(x, y)| canvas.contains(egui::pos2(img.left() + *x as f32 * img.width(), img.top() + *y as f32 * img.height())))
        .expect("the photo has grey canvas beside it")
}

/// The Point Color eyedropper and the mask Colour Mixer's targeted drag take a press on the photo only: beside it they
/// sample nothing, and on a mask's pin they leave the pin to select that mask.
#[test]
fn the_mask_eyedropper_and_mixer_ignore_a_press_beside_the_photo_and_on_a_pin() {
    let mut h = photo_with_a_gradient();
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.2, 0.8], "rx": 0.05, "ry": 0.05}));
    assert_eq!(h.app.session.active_mask, Some(2));
    let before = masks(&h);
    let (bx, by) = beside_the_photo(&h);
    for tool in ["maskPointColor", "maskMixer:hue"] {
        h.app.ui.tool = tool.into();
        h.settle(SETTLE);
        pointer(
            &mut h,
            json!([{"kind": "down", "x": bx, "y": by}, {"kind": "drag", "x": bx, "y": by - 0.2}, {"kind": "up", "x": bx, "y": by - 0.2}]),
        );
        assert_eq!(masks(&h), before, "{tool}: a press beside the photo changed a mask");
        // the pin of mask 1, with the tool armed: it selects that mask and samples nothing
        h.app.ui.tool = tool.into();
        exec(&mut h, "mask.select", json!({"id": 2}));
        pointer(&mut h, json!([{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]));
        assert_eq!(h.app.session.active_mask, Some(1), "{tool}: the pin's mask is selected");
        assert_eq!(masks(&h), before, "{tool}: a press on a pin changed a mask");
    }
}

/// The Colour Range picker armed for a new mask makes nothing from a press beside the photo.
#[test]
fn a_colour_range_press_beside_the_photo_makes_no_mask() {
    let mut h = photo_with_a_gradient();
    exec(&mut h, "tool.colorRange", json!({}));
    h.settle(SETTLE);
    let (bx, by) = beside_the_photo(&h);
    pointer(&mut h, json!([{"kind": "down", "x": bx, "y": by}, {"kind": "up", "x": bx, "y": by}]));
    assert_eq!(masks(&h).len(), 1, "no mask was made");
    assert!(h.app.ui.mask_new.is_some(), "the tool is still armed");
}

/// The Object tool armed for a new mask makes its mask from a click only: a drag leaves an empty Object mask.
#[test]
fn an_object_drag_makes_no_empty_mask() {
    let mut h = photo_with_a_gradient();
    let dir = std::env::temp_dir().join(format!("lc-ui-object-drag-{}", std::process::id()));
    h.app.session.segmenter.dir = Some(dir.clone());
    h.app.session.segmenter.mirrors_file = Some(dir.join("none.txt"));
    exec(&mut h, "tool.object", json!({"new": true}));
    h.settle(SETTLE);
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "drag", "x": 0.3, "y": 0.3}, {"kind": "up", "x": 0.3, "y": 0.3}]));
    assert_eq!(masks(&h).len(), 1, "a drag made a mask");
    assert!(h.app.ui.mask_new.is_some(), "the tool is still armed");
}

/// The user's rule (point 1): every tool key arms a NEW mask, even with a mask picked on purpose. The picked mask is
/// left alone: no component is added to it and nothing is painted into it.
#[test]
fn every_tool_key_arms_a_new_mask_even_with_a_mask_picked() {
    for tool in ["brush", "linear", "radial", "object", "colorRange"] {
        let mut h = photo_with_a_gradient();
        exec(&mut h, "mask.select", json!({"id": 1}));
        h.settle(SETTLE);
        let before = masks(&h);
        exec(&mut h, &format!("tool.{tool}"), json!({}));
        h.step();
        assert_eq!(h.app.session.active_mask, None, "{tool}: the picked mask is let go");
        assert_eq!(h.app.ui.mask_new.as_ref().map(|(_, k)| k.as_str()), Some(tool), "{tool}: a new mask of the kind is armed");
        assert_eq!(h.app.ui.tool, tool);
        assert_eq!(masks(&h), before, "{tool}: the picked mask has no new component");
    }
}

/// Point 2: a tool combines with an existing mask only after that mask's Add or Subtract was chosen, for that one
/// component; the next tool key arms a new mask again.
#[test]
fn a_tool_joins_a_picked_mask_only_after_add_or_subtract_and_then_arms_new_masks_again() {
    let mut h = photo_with_a_gradient();
    h.app.ui.brush_auto_mask = false;
    exec(&mut h, "mask.select", json!({"id": 1}));
    // the Subtract button's brush: a new component of the picked mask, painted into by the next stroke
    exec(&mut h, "tool.brush", json!({"op": "subtract"}));
    h.settle(SETTLE);
    let m = &masks(&h)[0];
    assert_eq!(m.components.len(), 2, "Subtract added a component to the picked mask");
    assert_eq!(m.components[1].op, lcc_develop::MaskOp::Subtract);
    assert_eq!(h.app.session.active_mask, Some(1), "the picked mask stays selected");
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "up", "x": 0.2, "y": 0.2}]));
    let after = masks(&h);
    assert_eq!(after.len(), 1, "the stroke went into the picked mask");
    let MaskShape::Brush { strokes } = &after[0].components[1].shape else { panic!("a brush component") };
    assert_eq!(strokes.len(), 1);
    // the key again: a new mask, and a stroke makes it without touching the first
    exec(&mut h, "tool.brush", json!({}));
    h.step();
    assert!(h.app.ui.mask_new.is_some() && h.app.session.active_mask.is_none(), "the key arms a new mask");
    pointer(&mut h, json!([{"kind": "down", "x": 0.8, "y": 0.8}, {"kind": "up", "x": 0.8, "y": 0.8}]));
    let last = masks(&h);
    assert_eq!(last.len(), 2, "the stroke made a mask of its own");
    assert_eq!(last[0], after[0], "the first mask is as it was");
}

/// Point 3: a click on any mask's pin, whatever tool the pointer holds, picks that pin's mask for editing (its handles
/// show), puts the tool away and makes no mask, stroke or pick.
#[test]
fn a_click_on_a_pin_puts_any_tool_away_and_edits_the_pins_mask() {
    for tool in ["brush", "linear", "radial", "colorRange", "object"] {
        let mut h = photo_with_a_gradient();
        exec(&mut h, &format!("tool.{tool}"), json!({}));
        h.settle(SETTLE);
        let before = masks(&h);
        click_pin(&mut h);
        h.step();
        assert_eq!(masks(&h), before, "{tool}: nothing was made or changed");
        assert_eq!(h.app.session.active_mask, Some(1), "{tool}: the pin's mask is the one edited");
        assert_eq!(h.app.ui.tool, "", "{tool}: the tool the pointer held is put away");
        assert!(h.app.ui.mask_new.is_none(), "{tool}");
        let handles = h.app.widgets.iter().filter(|(w, _)| w.starts_with("maskHandle:1:")).count();
        assert_eq!(handles, 2, "{tool}: its handles show for editing");
    }
}

/// Point 3 of the dead zone: nothing is created from a press beside the photo, whatever the tool, a Linear included. An
/// existing gradient's handle may still be dragged past the edge.
#[test]
fn nothing_is_created_beside_the_photo_but_a_handle_may_be_dragged_there() {
    for tool in ["linear", "radial", "brush", "object"] {
        let mut h = photo_with_a_gradient();
        exec(&mut h, &format!("tool.{tool}"), json!({}));
        h.settle(SETTLE);
        let before = masks(&h);
        let (bx, by) = beside_the_photo(&h);
        pointer(&mut h, json!([{"kind": "down", "x": bx, "y": by}, {"kind": "up", "x": bx, "y": by}]));
        pointer(
            &mut h,
            json!([{"kind": "down", "x": bx, "y": by}, {"kind": "drag", "x": 0.5, "y": 0.3}, {"kind": "drag", "x": 0.6, "y": 0.6}, {"kind": "up", "x": 0.6, "y": 0.6}]),
        );
        assert_eq!(masks(&h), before, "{tool}: a press beside the photo made or changed a mask");
    }
    // moving is allowed: the selected gradient's end handle dragged past the bottom edge
    let mut h = photo_with_a_gradient();
    exec(&mut h, "mask.select", json!({"id": 1}));
    h.settle(SETTLE);
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.5, "y": 0.6}, {"kind": "drag", "x": 0.5, "y": 0.9}, {"kind": "drag", "x": 0.5, "y": 1.05}, {"kind": "up", "x": 0.5, "y": 1.05}]),
    );
    assert_eq!(masks(&h).len(), 1);
    let MaskShape::Linear { end, .. } = masks(&h)[0].components[0].shape.clone() else { panic!("linear") };
    assert!(end.y > 1.0, "the handle went past the edge: {end:?}");
}

/// A pin drag in hand does not outlive the Masking panel: the gesture and its undo step end.
#[test]
fn a_pin_drag_ends_when_the_panel_changes() {
    let mut h = photo_with_a_gradient();
    pointer(&mut h, json!([{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.55, "y": 0.5}]));
    assert!(h.app.gesture.is_some(), "the pin drag is in hand");
    exec(&mut h, "panel.edit", json!({}));
    h.step();
    assert!(h.app.gesture.is_none(), "the gesture ended with the panel");
    assert!(h.app.session.interaction.is_none(), "its undo step is closed");
    pointer(&mut h, json!([{"kind": "up", "x": 0.55, "y": 0.5}]));
}

/// Putting the tool away (Done, Esc, another tool key) in the middle of a brush stroke or a gradient drag ends it.
#[test]
fn putting_a_tool_away_mid_drag_ends_the_drag() {
    let mut h = photo_with_a_gradient();
    exec(&mut h, "tool.radial", json!({}));
    h.settle(SETTLE);
    pointer(&mut h, json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "drag", "x": 0.3, "y": 0.3}]));
    assert!(h.app.session.interaction.is_some(), "the gradient is being drawn");
    exec(&mut h, "tool.brush", json!({"new": true}));
    assert!(h.app.session.interaction.is_none(), "arming another tool closed the drawing's undo step");
    assert!(h.app.ui.mask_drawing.is_none());
    pointer(&mut h, json!([{"kind": "up", "x": 0.3, "y": 0.3}]));
}

/// The Brush armed on a brush mask, a press on the pin of a gradient mask: that mask is selected and the Brush goes.
#[test]
fn a_brush_over_a_brush_mask_leaves_the_brush_when_a_gradient_pin_is_picked() {
    let mut h = photo_with_a_gradient();
    exec(&mut h, "mask.add", json!({"kind": "brush"}));
    exec(&mut h, "mask.brushStroke", json!({"points": [[0.2, 0.2], [0.25, 0.2]], "size": 0.02}));
    exec(&mut h, "tool.brush", json!({"selected": true}));
    assert_eq!(h.app.ui.tool, "brush");
    let before = masks(&h);
    pointer(&mut h, json!([{"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "up", "x": 0.5, "y": 0.5}]));
    assert_eq!(h.app.session.active_mask, Some(1), "the gradient is selected");
    assert_eq!(h.app.ui.tool, "", "the Brush is put away: the gradient holds no brush to paint into");
    assert_eq!(masks(&h), before);
}

/// A half-typed Describe field (it holds the keyboard) does not follow the user to another photo or out of Masking.
#[test]
fn a_describe_field_ends_with_the_masking_panel() {
    let mut h = photo_with_a_gradient();
    h.app.ui.describe = Some(("new".into(), "a red".into()));
    exec(&mut h, "panel.edit", json!({}));
    h.step();
    assert!(h.app.ui.describe.is_none(), "leaving Masking ended the field");
}

/// A detail pass waiting for a mask is dropped when another photo is picked (it would run on that photo's mask of the same id).
#[test]
fn a_waiting_detail_pass_is_dropped_on_another_photo() {
    let mut h = photo_with_a_gradient();
    h.app.ui.detail_due = Some((1e12, 1));
    h.step();
    assert!(h.app.ui.detail_due.is_some(), "still waiting on its own photo");
    exec(&mut h, "library.next", json!({}));
    h.step();
    assert!(h.app.ui.detail_due.is_none());
}

fn handles(h: &Headless, mask: u32) -> usize {
    let prefix = format!("maskHandle:{mask}:");
    h.app.widgets.iter().filter(|(w, _)| w.starts_with(&prefix)).count()
}

fn has_pin(h: &Headless, mask: u32) -> bool {
    let id = format!("maskPin:{mask}:0");
    h.app.widgets.iter().any(|(w, _)| *w == id)
}

/// A point over the panel to the right of the canvas, in the photo's coordinates.
fn off_the_canvas(h: &Headless) -> (f64, f64) {
    let (img, canvas) = (h.app.image_rect.expect("photo on screen"), h.app.canvas_rect.expect("canvas"));
    (f64::from((canvas.right() + 40.0 - img.left()) / img.width()), 0.5)
}

/// The selected mask's lines, handles and pin stay on the photo with the pointer off it, in the Tool Overlay mode the
/// app starts in. Only the tinted overlay comes and goes with the pointer.
#[test]
fn mask_controls_stay_when_the_pointer_leaves_the_photo() {
    let mut h = photo_with_a_gradient();
    exec(&mut h, "view.toolOverlay", json!({"mode": "auto"}));
    exec(&mut h, "mask.select", json!({"id": 1}));
    h.settle(SETTLE);
    for (what, (x, y)) in [("on the photo", (0.2, 0.2)), ("beside the photo", beside_the_photo(&h)), ("off the canvas", off_the_canvas(&h))] {
        pointer(&mut h, json!([{"kind": "move", "x": x, "y": y}]));
        assert_eq!(handles(&h, 1), 2, "pointer {what}: handles");
        assert!(has_pin(&h, 1), "pointer {what}: pin");
    }
}

/// A drag of a gradient's handle that runs off the canvas keeps the controls drawn and keeps moving the handle, until
/// the button is let go; they are still there afterwards.
#[test]
fn a_handle_dragged_off_the_canvas_keeps_going_and_stays_drawn() {
    // handle 1 of either shape: the linear's start, the radial's right edge
    for (kind, params) in [
        ("linear", json!({"kind": "linear", "start": [0.3, 0.3], "end": [0.3, 0.45]})),
        ("radial", json!({"kind": "radial", "center": [0.6, 0.6], "rx": 0.1, "ry": 0.1})),
    ] {
        let mut h = photo_with_a_gradient();
        exec(&mut h, "view.toolOverlay", json!({"mode": "auto"}));
        exec(&mut h, "mask.add", params);
        h.settle(SETTLE);
        // the pointer on the photo, so the handles are there to press
        pointer(&mut h, json!([{"kind": "move", "x": 0.1, "y": 0.9}]));
        let want = handles(&h, 2);
        let grip = if kind == "linear" { "maskHandle:2:0:0" } else { "maskHandle:2:0:1" };
        let at = h.app.widgets.iter().find(|(w, _)| w == grip).expect("the shape's handle").1.center();
        let img = h.app.image_rect.expect("photo on screen");
        let press = (f64::from((at.x - img.left()) / img.width()), f64::from((at.y - img.top()) / img.height()));
        let (ox, oy) = off_the_canvas(&h);
        pointer(
            &mut h,
            json!([{"kind": "down", "x": press.0, "y": press.1}, {"kind": "drag", "x": 0.9, "y": press.1}, {"kind": "drag", "x": ox, "y": oy}]),
        );
        assert_eq!(handles(&h, 2), want, "{kind}: drawn while the drag is off the canvas");
        assert!(has_pin(&h, 2), "{kind}: pin drawn while the drag is off the canvas");
        let before = masks(&h)[1].components[0].shape.clone();
        pointer(&mut h, json!([{"kind": "drag", "x": ox + 0.05, "y": oy + 0.1}]));
        assert_ne!(masks(&h)[1].components[0].shape, before, "{kind}: the handle still follows the pointer");
        pointer(&mut h, json!([{"kind": "up", "x": ox + 0.05, "y": oy + 0.1}]));
        assert!(h.app.gesture.is_none(), "{kind}: the release ends the drag");
        assert_eq!(handles(&h, 2), want, "{kind}: still drawn after letting go off the canvas");
        assert!(has_pin(&h, 2), "{kind}: pin still drawn after letting go off the canvas");
    }
}

/// A new gradient drawn with a drag that runs off the canvas shows its lines and handles all the way.
#[test]
fn a_new_gradient_drawn_off_the_canvas_stays_drawn() {
    for (tool, want) in [("linear", 2), ("radial", 6)] {
        let mut h = photo_with_a_gradient();
        exec(&mut h, "view.toolOverlay", json!({"mode": "auto"}));
        exec(&mut h, &format!("tool.{tool}"), json!({}));
        h.settle(SETTLE);
        let (ox, oy) = off_the_canvas(&h);
        pointer(&mut h, json!([{"kind": "down", "x": 0.7, "y": 0.2}, {"kind": "drag", "x": 0.85, "y": 0.35}, {"kind": "drag", "x": ox, "y": oy}]));
        assert_eq!(masks(&h).len(), 2, "{tool}: the drag made a mask");
        assert!(h.app.ui.mask_drawing.is_some(), "{tool}: still drawing");
        assert_eq!(handles(&h, 2), want, "{tool}: handles while drawing, off the canvas");
        assert!(has_pin(&h, 2), "{tool}: pin while drawing, off the canvas");
        pointer(&mut h, json!([{"kind": "up", "x": ox, "y": oy}]));
        assert!(h.app.ui.mask_drawing.is_none(), "{tool}: the release ends the drag");
        assert_eq!(handles(&h, 2), want, "{tool}: handles after letting go");
    }
}

/// The selected mask's handles show whatever Tool Overlay and Show Pins say (those choose the pins).
#[test]
fn the_selected_masks_handles_show_in_every_tool_overlay_mode() {
    let mut h = photo_with_a_gradient();
    exec(&mut h, "mask.select", json!({"id": 1}));
    for mode in ["auto", "always", "selected", "never"] {
        exec(&mut h, "view.toolOverlay", json!({"mode": mode}));
        h.settle(SETTLE);
        assert_eq!(handles(&h, 1), 2, "Tool Overlay {mode}");
    }
    exec(&mut h, "view.maskPins", json!({"show": false}));
    h.settle(SETTLE);
    assert_eq!(handles(&h, 1), 2, "Show Pins off");
    assert!(!has_pin(&h, 1), "Show Pins off hides the pin");
}

/// The Remove panel on the demo photo, every pin showing, no spots yet.
fn photo_for_remove() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.remove", json!({}));
    h.app.ui.spot_pins = true;
    h.settle(SETTLE);
    h
}

fn spots(h: &Headless) -> Vec<lcc_develop::Spot> {
    let id = h.app.session.active().expect("active photo");
    h.app.session.develop_of(id).unwrap_or_default().spots.clone()
}

/// Remove: pressing a spot's pin selects that spot and a drag moves its whole painted area; the Remove brush armed makes
/// no stroke or spot, the other spot stays, and the drag is one undo step. The pin wins even when another (selected)
/// spot's wide area covers it.
#[test]
fn dragging_a_remove_spots_pin_moves_its_area_and_only_its_area() {
    let mut h = photo_for_remove();
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    // two spots close enough that the second one's (selected) wide area covers the first one's pin
    exec(&mut h, "spot.add", json!({"mode": "heal", "points": [[0.25, 0.3], [0.26, 0.3]], "size": 0.05}));
    exec(&mut h, "spot.add", json!({"mode": "heal", "points": [[0.29, 0.3]], "size": 0.05}));
    exec(&mut h, "spot.select", json!({"index": 1}));
    h.settle(SETTLE);
    let before = spots(&h);
    assert_eq!(before.len(), 2);
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.255, "y": 0.3}, {"kind": "drag", "x": 0.28, "y": 0.33}, {"kind": "drag", "x": 0.355, "y": 0.4}, {"kind": "up", "x": 0.355, "y": 0.4}]),
    );
    let after = spots(&h);
    assert_eq!(after.len(), 2, "no spot was made");
    assert_eq!(h.app.session.active_spot, Some(0), "the pin's spot is selected");
    assert_eq!(after[1], before[1], "the other spot is as it was");
    for (b, a) in before[0].points.iter().zip(&after[0].points) {
        assert!((a.x - b.x - 0.1).abs() < 0.03 && (a.y - b.y - 0.1).abs() < 0.03, "every point of the area moved by the drag: {b:?} -> {a:?}");
    }
    // a Heal's source stays where it is on the photo
    let source = |s: &lcc_develop::Spot| s.source_offset.zip(s.points.first()).map(|(o, p)| (p.x + o.x, p.y + o.y));
    let (a, b) = (source(&after[0]), source(&before[0]));
    assert!(a.zip(b).is_some_and(|(a, b)| (a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9), "the source stays put: {b:?} -> {a:?}");
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(spots(&h), before, "one undo step takes the drag back");
}

/// A Generate spot at (0.25, 0.3) that shows a generated fill (the paid result is a made-up id: the files are never read).
fn with_a_generated_spot(h: &mut Headless) {
    exec(h, "spot.add", json!({"mode": "generate", "points": [[0.25, 0.3]], "size": 0.04}));
    h.settle(SETTLE);
    let id = h.app.session.active().expect("photo");
    let mut d = (*h.app.session.develop_of(id).expect("settings")).clone();
    let sp = &mut d.spots[0];
    let key = sp.stroke_key();
    sp.generated = Some(lcc_develop::GenFill {
        id: "00000000000000a1".into(),
        variants: 1,
        variant: 0,
        provider: "test".into(),
        stroke: key,
        scale: 1.0,
        made_for: Some(lcc_develop::GenStroke { points: sp.points.clone(), size: sp.size }),
        ..Default::default()
    });
    h.app.session.set_develop(id, d, "Test").expect("set");
    h.settle(SETTLE);
}

/// A spot with a generated fill moves with its pin too: its fill shows as stale, and nothing is generated by it.
#[test]
fn dragging_a_generated_spots_pin_moves_it_and_keeps_the_fill_for_put_back() {
    let mut h = photo_for_remove();
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    with_a_generated_spot(&mut h);
    assert!(spots(&h)[0].shown_gen().is_some(), "the fill shows");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.25, "y": 0.3}, {"kind": "drag", "x": 0.3, "y": 0.35}, {"kind": "drag", "x": 0.35, "y": 0.4}, {"kind": "up", "x": 0.35, "y": 0.4}]),
    );
    let moved = &spots(&h)[0];
    assert!((moved.points[0].x - 0.35).abs() < 0.03, "the spot moved: {:?}", moved.points);
    assert!(moved.shown_gen().is_none() && moved.generated.is_some(), "the fill is stale, kept for Put Back");
    assert_eq!(spots(&h).len(), 1);
}

/// Left / Right step to the previous and next photo in the Remove tool even with a Generate spot selected; nothing
/// nudges the spot and no error reaches the user.
#[test]
fn right_with_a_generated_spot_selected_goes_to_the_next_photo() {
    let mut h = photo_for_remove();
    with_a_generated_spot(&mut h);
    exec(&mut h, "spot.select", json!({"index": 0}));
    h.settle(SETTLE);
    let first = h.app.session.active().expect("photo");
    let order = h.app.session.visible_cloned();
    let next = order.iter().position(|p| *p == first).and_then(|at| order.get(at + 1)).copied().expect("a next photo");
    let before = spots(&h);
    let r = h.request("ui.key", json!({"key": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.active(), Some(next), "Right is the next photo");
    let back = h.app.session.develop_of(first).unwrap_or_default().spots.clone();
    assert_eq!(back, before, "the spot did not move");
    assert!(
        h.app.ui.toasts.iter().all(|t| !t.text.contains("generated") && !t.text.contains("invalid")),
        "no error reached the user: {:?}",
        h.app.ui.toasts
    );
}

/// Audit UI-3: with a Linear mask selected, a drag that starts in the grey beside the photo does not move it (a drag
/// anywhere on the photo still does).
#[test]
fn a_drag_from_the_grey_beside_the_photo_does_not_move_the_selected_linear_mask() {
    let mut h = photo_with_a_gradient();
    exec(&mut h, "mask.select", json!({"id": 1}));
    h.settle(SETTLE);
    let before = masks(&h);
    let (bx, by) = beside_the_photo(&h);
    pointer(
        &mut h,
        json!([{"kind": "down", "x": bx, "y": by}, {"kind": "drag", "x": bx, "y": by + 0.1}, {"kind": "drag", "x": bx, "y": by + 0.2}, {"kind": "up", "x": bx, "y": by + 0.2}]),
    );
    assert_eq!(masks(&h), before, "a press in the grey grabbed the mask");
    pointer(
        &mut h,
        json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "drag", "x": 0.2, "y": 0.3}, {"kind": "drag", "x": 0.2, "y": 0.4}, {"kind": "up", "x": 0.2, "y": 0.4}]),
    );
    assert_ne!(masks(&h), before, "a drag on the photo moves it");
}
