//! Ported from OneSlips 0d9d4fb7d (test notes 2026-10-25 notes 8 and 9; note 8 is superseded: entering Masks selects
//! nothing until the user picks a mask on the photo), and a tool
//! armed for a new mask that is put away without drawing gives the earlier mask back.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::RightPanel;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn masking() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.masking", json!({}));
    h.step();
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn nth(h: &Headless, n: usize) -> u32 {
    let id = h.app.session.active().unwrap();
    h.app.session.develop_of(id).unwrap().masks[n].id
}

/// Leave Masks (the Edit panel) and enter it again.
fn reenter(h: &mut Headless) {
    exec(h, "panel.edit", json!({}));
    h.step();
    assert_ne!(h.app.ui.right, RightPanel::Masking);
    exec(h, "panel.masking", json!({}));
    h.step();
    assert_eq!(h.app.ui.right, RightPanel::Masking);
}

/// Entering Masks, or another photo while in Masks, selects nothing: no handles, no pins of a mask the user did not pick.
/// A mask picked on this photo in this visit comes back when the photo does; leaving Masks ends the visit.
#[test]
fn entering_masks_selects_nothing_until_a_mask_is_picked() {
    let mut h = masking();
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1}));
    for x in [0.4, 0.5, 0.6] {
        exec(&mut h, "mask.add", json!({"kind": "radial", "center": [x, 0.6], "rx": 0.05, "ry": 0.05}));
    }
    // a visit ends when Masks is left: coming back selects nothing, one mask or four
    reenter(&mut h);
    assert_eq!(h.app.session.active_mask, None, "entering Masks selects nothing");
    let third = nth(&h, 2);
    exec(&mut h, "mask.select", json!({"id": third}));
    h.step();
    // another photo and back, in the same visit: the pick on this photo is selected again, the other photo has none
    exec(&mut h, "library.next", json!({}));
    h.step();
    h.step();
    assert_eq!(h.app.session.active_mask, None, "another photo selects nothing");
    exec(&mut h, "library.previous", json!({}));
    h.step();
    h.step();
    assert_eq!(h.app.session.active_mask, Some(third), "the mask picked on this photo in this visit");
    // leaving Masks ends the visit
    reenter(&mut h);
    assert_eq!(h.app.session.active_mask, None, "the next visit starts with none selected");
    // a mask carried over from the photo before (Auto Sync, a linked copy) is not selected on arrival either
    exec(&mut h, "panel.edit", json!({}));
    exec(&mut h, "library.next", json!({}));
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.3, 0.2], "end": [0.3, 0.6]}));
    exec(&mut h, "panel.masking", json!({}));
    h.step();
    assert_eq!(h.app.session.active_mask, None, "a photo with masks opens with none selected");
}

/// Note 9: arming a new-mask tool deselects the selected mask; putting it away without drawing (Esc, or the tool
/// again) selects the mask selected before, unchanged.
#[test]
fn a_tool_put_away_without_drawing_gives_the_earlier_mask_back() {
    let mut h = masking();
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.5, 0.1], "end": [0.5, 0.4], "name": "Top"}));
    let top = h.app.session.active_mask.expect("selected");
    h.step();
    exec(&mut h, "tool.radial", json!({}));
    h.step();
    assert_eq!(h.app.ui.tool, "radial");
    assert_eq!(h.app.session.active_mask, None, "arming deselects");
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.ui.mask_new.is_none(), "Esc puts the tool away");
    assert_eq!(h.app.session.active_mask, Some(top), "the mask selected before");
    // a mask drawn with the tool is the one selected
    exec(&mut h, "tool.radial", json!({}));
    h.step();
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.6], "rx": 0.05, "ry": 0.05}));
    h.step();
    h.step();
    let made = nth(&h, 1);
    assert_eq!(h.app.session.active_mask, Some(made), "the new mask stays selected");
}

/// Audit AI-8: the person picked in the People picker is back to Everyone on another photo.
#[test]
fn the_person_picked_for_a_mask_does_not_follow_to_another_photo() {
    let mut h = masking();
    h.app.ui.people_pick = Some((vec![2], Vec::new()));
    h.step();
    h.step();
    assert_eq!(h.app.ui.people_pick.as_ref().map(|p| p.0.clone()), Some(vec![2]), "kept on the photo it was picked on");
    let order = h.app.session.visible_cloned();
    let here = h.app.session.active().unwrap();
    let other = order.into_iter().find(|p| *p != here).unwrap();
    exec(&mut h, "library.select", json!({"ids": [other.0], "active": other.0}));
    h.step();
    h.step();
    assert_eq!(h.app.ui.people_pick.as_ref().map(|p| p.0.clone()), Some(Vec::new()), "Everyone on the next photo");
}
