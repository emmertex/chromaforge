//! The new look's Masks, mask brush and Remove panels: the same controls as Classic's, on the look's cards. These
//! check that what a click does has not moved: the kinds arm a mask, the brush keeps separate values for painting and
//! erasing, the Remove tools arm their tool, and New stays latched.

use serde_json::json;

use crate::headless::Headless;
use crate::tests_classic::{T, run};
use crate::{LccApp, Services};

fn compact(right: &str) -> Headless {
    layout(right, true)
}

/// The demo library with `right` open, in the new look (`dense`) or Classic.
fn layout(right: &str, dense: bool) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1500.0, 1000.0], 1.0);
    h.settle(std::time::Duration::from_secs(120));
    assert_eq!(h.request("ui.set", json!({"view": "detail", "right": right, "rightWidth": 450.0}), T)["ok"], true);
    run(&mut h, "view.compactLayout", json!({"on": dense}));
    redraw(&mut h);
    h
}

fn masks_of(h: &Headless) -> Vec<lcc_develop::Mask> {
    h.app.session.develop_of(h.app.session.active().expect("a photo")).map(|d| d.masks.clone()).unwrap_or_default()
}

fn redraw(h: &mut Headless) {
    for _ in 0..3 {
        h.step();
    }
}

fn rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    redraw(h);
}

#[test]
fn the_mask_kinds_stand_in_three_columns_and_arm_a_mask() {
    let mut h = compact("masking");
    let (object, describe, subject, sky) =
        (rect(&h, "maskNew:object"), rect(&h, "maskNew:prompt"), rect(&h, "maskNew:subject"), rect(&h, "maskNew:sky"));
    // three to a row, the next kind on the row below
    assert!((object.top() - describe.top()).abs() < 0.5 && (describe.top() - subject.top()).abs() < 0.5);
    assert!(sky.top() > object.top() + 10.0 && (sky.left() - object.left()).abs() < 1.5);
    // the label stays inside its key
    assert!(object.contains_rect(rect(&h, "maskNewLabel:object")));
    // a click arms the tool; nothing is made until the photo is clicked
    let masks = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().masks.len();
    let before = masks(&h);
    click(&mut h, "maskNew:linear");
    assert_eq!(h.app.ui.tool, "linear");
    assert_eq!(masks(&h), before);
    // a second click puts it away
    click(&mut h, "maskNew:linear");
    assert_eq!(h.app.ui.tool, "");
}

#[test]
fn the_masks_card_lists_the_mask_with_its_eye_and_the_action_row() {
    let mut h = compact("masking");
    run(&mut h, "mask.add", json!({"kind": "linear"}));
    run(&mut h, "mask.addComponent", json!({"kind": "brush", "op": "subtract"}));
    redraw(&mut h);
    let id = h.app.session.active_mask.expect("the new mask is chosen");
    assert!(has(&h, &format!("mask:{id}")) && has(&h, &format!("maskVisible:{id}")) && has(&h, "component:1"));
    for key in ["button:maskNew", "button:maskAddComp", "button:maskSubComp", "button:maskIntComp", "button:maskInvert", "maskOverlay"] {
        assert!(has(&h, key), "{key}");
    }
    // the eye turns the effect off and on
    click(&mut h, &format!("maskVisible:{id}"));
    let develop = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap();
    assert!(!develop.masks.iter().find(|m| m.id == id).unwrap().visible);
    click(&mut h, &format!("maskVisible:{id}"));
    // Invert turns the mask over
    let was = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().masks.iter().find(|m| m.id == id).unwrap().invert;
    click(&mut h, "button:maskInvert");
    let now = h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().masks.iter().find(|m| m.id == id).unwrap().invert;
    assert_ne!(was, now);
}

#[test]
fn the_brush_shows_paint_and_erase_side_by_side_with_values_of_their_own() {
    let mut h = compact("masking");
    click(&mut h, "maskNew:brush");
    assert_eq!(h.app.ui.tool, "brush");
    let (paint, erase) = (rect(&h, "button:brushAdd"), rect(&h, "button:brushErase"));
    assert!((paint.top() - erase.top()).abs() < 0.5 && paint.right() < erase.left());
    assert!(has(&h, "button:brushA") && has(&h, "button:brushDone"));
    // each side keeps its own value; choosing the other side changes which one the shared Density edits
    let mut p = h.app.ui.brush_set(false);
    p.size = 61.0;
    h.app.ui.set_brush_set(false, p);
    let mut e = h.app.ui.brush_set(true);
    e.size = 23.0;
    h.app.ui.set_brush_set(true, e);
    click(&mut h, "button:brushErase");
    assert!(h.app.ui.brush_erase);
    assert_eq!((h.app.ui.brush_set(false).size, h.app.ui.brush_set(true).size), (61.0, 23.0));
    click(&mut h, "button:brushAdd");
    assert!(!h.app.ui.brush_erase);
    assert_eq!((h.app.ui.brush_set(false).size, h.app.ui.brush_set(true).size), (61.0, 23.0));
    // Done puts the brush away
    click(&mut h, "button:brushDone");
    assert_eq!(h.app.ui.tool, "");
}

#[test]
fn remove_has_heal_and_clone_beside_remove_and_each_key_arms_its_tool() {
    let mut h = compact("remove");
    let keys = ["remove", "heal", "clone", "fill", "generate"];
    let rects: Vec<egui::Rect> = keys.iter().map(|k| rect(&h, &format!("button:removeMode-{k}"))).collect();
    // Remove, Heal and Clone on the first row, Content-Aware and Generative under them
    assert!((rects[0].top() - rects[2].top()).abs() < 0.5 && rects[3].top() > rects[0].top() + 10.0 && (rects[3].top() - rects[4].top()).abs() < 0.5);
    for key in keys {
        click(&mut h, &format!("button:removeMode-{key}"));
        assert_eq!(h.app.ui.tool, key, "{key}");
    }
    // New is latched while no selection is being refined, and Add or Subtract take over
    click(&mut h, "button:removeMode-remove");
    assert!(!h.app.ui.remove_sel_refine);
    click(&mut h, "button:removeSelAdd");
    assert!(h.app.ui.remove_sel_refine && !h.app.ui.remove_sel_subtract);
    click(&mut h, "button:removeSelSubtract");
    assert!(h.app.ui.remove_sel_refine && h.app.ui.remove_sel_subtract);
    click(&mut h, "button:removeNew");
    assert!(!h.app.ui.remove_sel_refine && !h.app.ui.remove_sel_subtract);
}

#[test]
fn classic_masks_keep_their_tiles() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1500.0, 1000.0], 1.0);
    h.settle(std::time::Duration::from_secs(120));
    h.request("ui.set", json!({"view": "detail", "right": "masking", "rightWidth": 450.0}), T);
    redraw(&mut h);
    assert!(has(&h, "maskNew:object") && !has(&h, "button:maskNew"));
}

/// What arming a tool leaves behind: the tool, whether a new mask waits for the photo, and how many masks exist.
fn armed(h: &Headless) -> (String, bool, usize) {
    (h.app.ui.tool.clone(), h.app.ui.mask_new.is_some(), masks_of(h).len())
}

#[test]
fn the_new_popup_arms_a_kind_as_its_tile_does_and_creates_nothing() {
    for kind in ["linear", "radial", "brush"] {
        let mut classic = layout("masking", false);
        click(&mut classic, &format!("maskNew:{kind}"));
        let tile = armed(&classic);
        assert_eq!((tile.0.as_str(), tile.1, tile.2), (kind, true, 0), "{kind}: the tile arms it");

        let mut h = compact("masking");
        click(&mut h, "button:maskNew");
        assert_eq!(armed(&h).2, 0, "{kind}: opening the list makes no mask");
        click(&mut h, &format!("maskNewMenu:{kind}"));
        assert_eq!(armed(&h), tile, "{kind}: the list arms what the tile arms, and makes nothing");
    }
}

#[test]
fn the_tool_keys_arm_a_new_mask_and_left_and_right_still_change_photo() {
    let mut h = compact("masking");
    run(&mut h, "mask.add", json!({"kind": "radial"}));
    redraw(&mut h);
    let before = masks_of(&h).len();
    let r = h.request("ui.key", json!({"key": "K"}), T);
    assert_eq!(r["ok"], true, "{r}");
    redraw(&mut h);
    assert_eq!((h.app.ui.tool.as_str(), h.app.ui.mask_new.is_some()), ("brush", true), "K arms a new brush mask");
    assert_eq!(h.app.session.active_mask, None, "arming selects nothing");
    assert_eq!(masks_of(&h).len(), before, "arming makes nothing");
    // the keys that move between photos work with the tool armed
    let photo = h.app.session.active();
    let r = h.request("ui.key", json!({"key": "ArrowRight"}), T);
    assert_eq!(r["ok"], true, "{r}");
    redraw(&mut h);
    assert_ne!(h.app.session.active(), photo, "Right moved to the next photo");
    let r = h.request("ui.key", json!({"key": "ArrowLeft"}), T);
    assert_eq!(r["ok"], true, "{r}");
    redraw(&mut h);
    assert_eq!(h.app.session.active(), photo, "Left moved back");
    // a press beside the photo makes nothing
    let masks = masks_of(&h).len();
    let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": -0.04, "y": 0.5}, {"kind": "up", "x": -0.04, "y": 0.5}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    redraw(&mut h);
    assert_eq!(masks_of(&h).len(), masks, "no mask outside the image");
}

#[test]
fn the_overlay_tick_does_what_the_old_check_box_did_and_the_overlay_waits_to_be_asked() {
    let shown = |h: &Headless| (h.app.ui.mask_overlay, h.app.ui.mask_overlay_all);
    let mut seen = Vec::new();
    for dense in [false, true] {
        let mut h = layout("masking", dense);
        let fresh = shown(&h);
        run(&mut h, "mask.add", json!({"kind": "linear"}));
        redraw(&mut h);
        let made = shown(&h);
        click(&mut h, "check:maskOverlay");
        let on = shown(&h);
        click(&mut h, "check:maskOverlay");
        seen.push((fresh, made, on, shown(&h)));
    }
    assert_eq!(seen[0], seen[1], "Classic {:?} and the new look {:?} agree", seen[0], seen[1]);
    // the base's own default: the overlay switch starts on (state.rs `mask_overlay: true`), in both looks; what the photo
    // shows follows from that and the mask, as it did, and the tick only flips the switch the old box flipped
    assert!(seen[1].0.0 && !seen[1].2.0 && seen[1].3.0, "the tick flips the switch off and on again: {:?}", seen[1]);
}

#[test]
fn paint_and_erase_and_a_and_b_keep_their_own_values_when_the_panel_closes_and_opens() {
    let mut h = compact("masking");
    click(&mut h, "maskNew:brush");
    let set = |h: &mut Headless, erase: bool, size: f32, flow: f32| {
        let mut p = h.app.ui.brush_set(erase);
        p.size = size;
        p.flow = flow;
        p.auto_mask = erase;
        h.app.ui.set_brush_set(erase, p);
    };
    set(&mut h, false, 61.0, 40.0);
    set(&mut h, true, 23.0, 90.0);
    // slot B has values of its own
    click(&mut h, "button:brushB");
    assert_eq!(h.app.ui.brush_slot, 1);
    set(&mut h, false, 33.0, 70.0);
    click(&mut h, "button:brushA");
    assert_eq!(h.app.ui.brush_slot, 0);
    assert_eq!((h.app.ui.brush_set(false).size, h.app.ui.brush_set(false).flow), (61.0, 40.0), "A kept its values");
    click(&mut h, "button:brushB");
    assert_eq!((h.app.ui.brush_set(false).size, h.app.ui.brush_set(false).flow), (33.0, 70.0), "B kept its values");
    click(&mut h, "button:brushA");
    // close and open the panel
    run(&mut h, "panel.edit", json!({}));
    redraw(&mut h);
    run(&mut h, "panel.masking", json!({}));
    click(&mut h, "maskNew:brush");
    let (p, e) = (h.app.ui.brush_set(false), h.app.ui.brush_set(true));
    assert_eq!((p.size, p.flow, p.auto_mask), (61.0, 40.0, false), "Paint after reopening");
    assert_eq!((e.size, e.flow, e.auto_mask), (23.0, 90.0, true), "Erase after reopening");
    click(&mut h, "button:brushErase");
    click(&mut h, "button:brushAdd");
    let (p, e) = (h.app.ui.brush_set(false), h.app.ui.brush_set(true));
    assert_eq!((p.size, e.size), (61.0, 23.0), "switching sides changes no value");
}
