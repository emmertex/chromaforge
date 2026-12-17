//! The mask overlay is decided in one place (`overlay_rule`): with O off nothing shows the overlay colour whatever
//! the user does, and with O on it stays on until O turns it off. Every action that has ever brought the overlay up by
//! itself is walked here, frame by frame.

use std::time::Duration;

use lcc_develop::MaskShape;
use lcc_pipeline::Overlay;
use serde_json::json;

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn masking() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.masking", json!({}));
    h.step();
    assert_eq!(h.app.ui.right, RightPanel::Masking);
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
}

fn develop(h: &Headless) -> lcc_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

/// What the photo draws for masks this frame.
fn drawn(h: &Headless) -> Overlay {
    crate::panels::detail::view_overlay(&h.app, &develop(h), false)
}

fn mask_drawn(h: &Headless) -> bool {
    matches!(drawn(h), Overlay::Mask { .. } | Overlay::AllMasks { .. })
}

/// With the overlay off by the user's choice: no overlay colour, no flag, no peek, no live stroke in its colour.
fn assert_nothing_shows(h: &Headless, after: &str) {
    // the switch itself stays where the user put it
    assert_eq!(h.app.overlay_choice(), crate::overlay_rule::OverlayChoice::Off, "after {after}: the switch is no longer off");
    assert!(!mask_drawn(h), "after {after}: the photo draws the overlay ({:?})", drawn(h));
    assert!(!h.app.ui.mask_overlay, "after {after}: the overlay flag is on");
    assert!(h.app.ui.mask_peek_until.is_none(), "after {after}: a peek is armed");
    assert!(!h.app.ui.mask_overlay_all, "after {after}: All Overlays is on");
    assert!(h.app.brush_live.is_none(), "after {after}: a stroke is drawn in the overlay colour");
}

type Action = (&'static str, fn(&mut Headless));

/// Every action that has brought the overlay up by itself.
fn actions() -> Vec<Action> {
    vec![
        ("a new radial mask", |h| {
            exec(h, "mask.add", json!({"kind": "radial", "center": [0.4, 0.5], "rx": 0.2, "ry": 0.2}));
        }),
        ("a new linear mask", |h| {
            exec(h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
        }),
        ("a new brush mask with a stroke", |h| {
            exec(h, "mask.add", json!({"kind": "brush"}));
            exec(h, "mask.brushStroke", json!({"points": [[0.3, 0.3], [0.4, 0.3]], "size": 0.02}));
        }),
        ("a stroke into the selected brush mask", |h| {
            exec(h, "mask.brushStroke", json!({"points": [[0.5, 0.5], [0.6, 0.5]], "size": 0.02}));
        }),
        ("Add > radial", |h| {
            exec(h, "mask.addComponent", json!({"kind": "radial", "op": "add", "center": [0.6, 0.5], "rx": 0.1, "ry": 0.1}));
        }),
        ("Subtract > radial", |h| {
            exec(h, "mask.addComponent", json!({"kind": "radial", "op": "subtract", "center": [0.5, 0.5], "rx": 0.05, "ry": 0.05}));
        }),
        ("Add > brush (the key, an op)", |h| {
            exec(h, "tool.brush", json!({"op": "add"}));
        }),
        ("a slider", |h| {
            exec(h, "mask.adjust", json!({"values": {"exposure": 0.5}}));
            h.app.ui.mask_adjusting_until = None;
        }),
        ("picking the first mask (with settings)", |h| {
            let first = develop(h).masks[0].id;
            exec(h, "mask.select", json!({"id": first}));
        }),
        ("a duplicate", |h| {
            exec(h, "mask.duplicate", json!({}));
        }),
        ("a slider on the duplicate", |h| {
            exec(h, "mask.adjust", json!({"values": {"contrast": 20}}));
            h.app.ui.mask_adjusting_until = None;
        }),
        ("arming the brush", |h| {
            exec(h, "tool.brush", json!({"new": true}));
        }),
        ("arming the linear gradient", |h| {
            exec(h, "tool.linear", json!({}));
        }),
        ("arming the radial gradient", |h| {
            exec(h, "tool.radial", json!({}));
        }),
        ("a click that makes a radial gradient", |h| {
            pointer(h, json!([{"kind": "down", "x": 0.2, "y": 0.2}, {"kind": "up", "x": 0.2, "y": 0.2}]));
        }),
        ("a brush stroke with the pointer", |h| {
            exec(h, "tool.brush", json!({"new": true}));
            pointer(h, json!([{"kind": "down", "x": 0.3, "y": 0.7}, {"kind": "drag", "x": 0.4, "y": 0.7}]));
            h.step();
            pointer(h, json!([{"kind": "up", "x": 0.4, "y": 0.7}]));
        }),
        ("the pointer resting on a mask's pin", |h| {
            h.app.ui.mask_pin_hover = develop(h).masks.last().map(|m| m.id);
        }),
        ("the pointer resting on a mask's row", |h| {
            h.app.ui.mask_hover = develop(h).masks.last().map(|m| m.id);
        }),
        ("a click on a mask's pin", |h| {
            let pin = develop(h).masks.last().and_then(|m| m.components.first().and_then(|c| crate::panels::detail::component_pin(&c.shape)));
            if let Some(p) = pin {
                pointer(h, json!([{"kind": "down", "x": p.x, "y": p.y}, {"kind": "up", "x": p.x, "y": p.y}]));
            }
        }),
        ("the tool put away", |h| {
            exec(h, "tool.done", json!({}));
        }),
        ("an undo", |h| {
            exec(h, "edit.undo", json!({}));
        }),
        ("the next photo and back", |h| {
            exec(h, "library.next", json!({}));
            h.step();
            exec(h, "library.previous", json!({}));
        }),
        ("another panel and back to Masking", |h| {
            exec(h, "panel.edit", json!({}));
            h.step();
            exec(h, "panel.masking", json!({}));
        }),
        ("Library and back to Develop", |h| {
            exec(h, "module.library", json!({}));
            h.step();
            exec(h, "module.develop", json!({}));
            exec(h, "panel.masking", json!({}));
        }),
        ("the mask deleted", |h| {
            if let Some(id) = develop(h).masks.last().map(|m| m.id) {
                exec(h, "mask.delete", json!({"id": id}));
            }
        }),
    ]
}

/// The user's rule: with O off nothing shows overlay colour, whatever happens, at every frame.
#[test]
fn with_the_overlay_off_no_action_shows_it() {
    let mut h = masking();
    exec(&mut h, "view.maskOverlay", json!({"show": false}));
    assert_nothing_shows(&h, "O off");
    for (name, act) in actions() {
        act(&mut h);
        assert_nothing_shows(&h, name);
        h.step();
        assert_nothing_shows(&h, &format!("{name}, a frame later"));
    }
    h.settle(SETTLE);
    assert_nothing_shows(&h, "everything has settled");
}

/// The user's rule: with O on it stays on until O turns it off: no action switches it off (a slider hides it while
/// it works only), and no action leaves it on after O.
#[test]
fn with_the_overlay_on_it_stays_on_until_o() {
    let mut h = masking();
    exec(&mut h, "view.maskOverlay", json!({"show": true}));
    assert!(h.app.ui.mask_overlay);
    for (name, act) in actions() {
        act(&mut h);
        h.step();
        assert!(h.app.ui.mask_overlay, "after {name}: the overlay switched itself off");
        let d = develop(&h);
        let has_parts = h.app.session.active_mask.and_then(|id| d.masks.iter().find(|m| m.id == id)).is_some_and(|m| !m.components.is_empty());
        if has_parts && h.app.ui.right == RightPanel::Masking && h.app.ui.mask_adjusting_until.is_none() && h.app.gesture.is_none() {
            assert!(mask_drawn(&h), "after {name}: the selected mask's overlay is on until O ({:?})", drawn(&h));
        }
    }
    exec(&mut h, "view.maskOverlay", json!({}));
    assert_nothing_shows(&h, "O pressed");
}

/// The automatic rule (neither O on nor off): shows for a mask without settings, never once it has some, and a
/// stroke or a new mask does not force it back.
#[test]
fn the_automatic_rule_shows_a_mask_only_while_it_has_nothing_to_judge() {
    let mut h = masking();
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.4, 0.5], "rx": 0.2, "ry": 0.2}));
    assert!(mask_drawn(&h), "a new mask without settings shows");
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 0.5}}));
    h.app.ui.mask_adjusting_until = None;
    assert!(!mask_drawn(&h) && !h.app.ui.mask_overlay, "its settings are judged by their effect");
    exec(&mut h, "mask.addComponent", json!({"kind": "radial", "op": "add", "center": [0.6, 0.5], "rx": 0.1, "ry": 0.1}));
    h.app.ui.mask_peek_until = None;
    assert!(!mask_drawn(&h) && !h.app.ui.mask_overlay, "an added part does not bring it back");
    // next-mask settings: a new mask will start with settings, so it is judged by its effect before its first stroke
    exec(&mut h, "mask.select", json!({"id": null}));
    // (settings dialed in with no mask selected are the next mask's)
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 0.3}}));
    exec(&mut h, "tool.brush", json!({"new": true}));
    assert!(!h.app.ui.mask_overlay, "a tool armed for a mask that starts with settings shows no overlay");
}

/// A row or pin hover shows its mask only while the pointer is there, and never outside Masking or with O off.
#[test]
fn a_hover_shows_a_mask_only_while_it_lasts() {
    let mut h = masking();
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.4, 0.5], "rx": 0.2, "ry": 0.2}));
    // a mask with settings is judged by its effect, so only the pointer brings its overlay up
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 0.5}}));
    h.app.ui.mask_adjusting_until = None;
    h.app.ui.mask_peek_until = None;
    let id = develop(&h).masks[0].id;
    assert!(!mask_drawn(&h), "settled, nothing is drawn");
    // with O off the pointer brings nothing back
    exec(&mut h, "view.maskOverlay", json!({"show": false}));
    h.app.ui.mask_hover = Some(id);
    h.app.ui.mask_pin_hover = Some(id);
    assert!(!mask_drawn(&h), "O off: the pointer on a row or pin shows nothing");
    h.app.ui.mask_hover = None;
    h.app.ui.mask_pin_hover = None;
    h.app.ui.mask_overlay_hidden = false;
    h.app.ui.mask_overlay_pinned = false;
    h.app.ui.mask_overlay_auto = true;
    h.app.sync_overlay();
    h.app.ui.mask_hover = Some(id);
    assert!(mask_drawn(&h), "the pointer on the mask's row shows it");
    h.app.ui.mask_hover = None;
    assert!(!mask_drawn(&h), "gone with the pointer");
    h.app.ui.mask_hover = Some(id);
    h.app.ui.mask_pin_hover = Some(id);
    exec(&mut h, "panel.edit", json!({}));
    h.step();
    assert_eq!((h.app.ui.mask_hover, h.app.ui.mask_pin_hover), (None, None), "leaving Masking ends both");
    exec(&mut h, "panel.masking", json!({}));
    h.step();
    assert!(!mask_drawn(&h), "coming back to Masking");
}

/// A peek belongs to the mask it was armed for: another mask or photo ends it.
#[test]
fn a_peek_does_not_follow_the_selection_to_another_mask() {
    let mut h = masking();
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.4, 0.5], "rx": 0.2, "ry": 0.2}));
    exec(&mut h, "mask.adjust", json!({"values": {"exposure": 0.5}}));
    h.app.ui.mask_adjusting_until = None;
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.2], "end": [0.5, 0.7]}));
    let first = develop(&h).masks[0].id;
    exec(&mut h, "mask.select", json!({"id": first}));
    assert!(h.app.ui.mask_peek_until.is_some(), "picking a mask with settings peeks it");
    // the selection moves on by a path that arms no peek of its own
    h.app.session.active_mask = Some(develop(&h).masks[1].id);
    h.step();
    assert!(h.app.ui.mask_peek_until.is_none(), "the peek ended with the mask it was for");
    assert!(!matches!(drawn(&h), Overlay::Mask { id, .. } if u32::from(id) == first));
}

/// Show Luminance Map is the selected luminance range's: without one it ends, and the overlay goes back as it was.
#[test]
fn the_luminance_map_ends_with_its_range() {
    let mut h = masking();
    exec(&mut h, "view.maskOverlay", json!({"show": false}));
    exec(&mut h, "mask.add", json!({"kind": "luminanceRange"}));
    assert!(develop(&h).masks[0].components.iter().any(|c| matches!(c.shape, MaskShape::LuminanceRange { .. })));
    h.app.start_luminance_map();
    assert!(h.app.ui.mask_overlay && h.app.ui.mask_overlay_mode == "colorOnBw", "the map shows");
    exec(&mut h, "mask.select", json!({"id": null}));
    h.step();
    assert!(h.app.ui.luminance_map_restore.is_none(), "no luminance range selected: the map is over");
    assert_nothing_shows(&h, "the map ended");
    assert_ne!(h.app.ui.mask_overlay_mode, "colorOnBw");
}

/// A brush stroke in progress, before the pointer is released, draws nothing in the overlay's colour when the overlay
/// is off, and neither does the stroke once it is released with the pointer still on its pin.
#[test]
fn a_stroke_with_the_overlay_off_shows_nothing_while_it_is_drawn_or_after() {
    let mut h = masking();
    exec(&mut h, "view.maskOverlay", json!({"show": false}));
    exec(&mut h, "tool.brush", json!({"new": true}));
    h.app.ui.brush_auto_mask = false;
    pointer(&mut h, json!([{"kind": "down", "x": 0.3, "y": 0.7}, {"kind": "drag", "x": 0.35, "y": 0.7}, {"kind": "drag", "x": 0.4, "y": 0.7}]));
    h.step();
    assert_nothing_shows(&h, "a stroke under the pointer");
    pointer(&mut h, json!([{"kind": "up", "x": 0.4, "y": 0.7}]));
    h.step();
    assert_nothing_shows(&h, "the stroke released");
    h.app.ui.mask_pin_hover = h.app.session.active_mask;
    h.step();
    assert_nothing_shows(&h, "the pointer resting on the new mask's pin");
}
