use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn ask(h: &mut Headless, method: &str, params: Value) -> Value {
    let r = h.request(method, params.clone(), T);
    h.settle(SETTLE);
    r
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    ask(h, "engine.execute", json!({"command": command, "params": params}))
}

fn develop(size: [f32; 2]) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    assert_eq!(exec(&mut h, "view.modernLayout", json!({"on": true}))["ok"], true);
    assert_eq!(exec(&mut h, "library.select", json!({"ids": [id]}))["ok"], true);
    assert_eq!(exec(&mut h, "module.develop", json!({}))["ok"], true);
    assert_eq!(exec(&mut h, "view.detail", json!({}))["ok"], true);
    exec(&mut h, "modern.chrome", json!({"on": false}));
    h
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn value(h: &Headless, control: &str) -> f64 {
    let id = h.app.session.selection.active.unwrap();
    lcc_develop::controls::get(&h.app.session.develop_of(id).unwrap_or_default(), control).unwrap()
}

#[test]
fn the_chrome_its_cards_the_dock_the_menu_and_the_module_switch() {
    let mut h = develop([1280.0, 800.0]);
    exec(&mut h, "modern.chrome", json!({"on": true}));
    for id in ["modern:canvas", "modern:dock", "modern:group:light", "modern:group:crop", "modern:menu", "modern:mode:library", "modern:histogram"] {
        assert!(has(&h, id), "{id}");
    }
    assert_eq!(ask(&mut h, "ui.clickWidget", json!({"id": "modern:canvas", "fx": 0.4, "fy": 0.4}))["ok"], true);
    assert!(!h.app.ui.modern.chrome, "a tap hides the chrome");
    assert!(!has(&h, "modern:dock"));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:canvas", "fx": 0.4, "fy": 0.4}));
    assert!(h.app.ui.modern.chrome && has(&h, "modern:dock"), "a second tap shows it");

    let before = value(&h, "light.exposure");
    assert_eq!(ask(&mut h, "ui.clickWidget", json!({"id": "modern:group:light"}))["ok"], true);
    assert_eq!(h.app.ui.modern.group, Some(crate::modern_dock::Group::Light));
    assert!(has(&h, "modern:card") && has(&h, "slider:light.exposure"), "the card's pills");
    let undo = h.app.session.undo.len();
    let r = ask(&mut h, "ui.dragWidget", json!({"id": "slider:light.exposure", "fx": 0.2, "dx": 120.0, "steps": 12}));
    assert_eq!(r["ok"], true, "{r}");
    let after = value(&h, "light.exposure");
    assert!(after > before, "dragging right raises exposure ({before} → {after})");
    assert_eq!(h.app.session.undo.len(), undo + 1, "one drag, one undo step");

    ask(&mut h, "ui.clickWidget", json!({"id": "modern:group:light"}));
    assert!(h.app.ui.modern.group.is_none() && !has(&h, "modern:card"));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:group:effects"}));
    assert!(has(&h, "slider:effects.clarity"));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:canvas", "fx": 0.5, "fy": 0.2}));
    assert!(h.app.ui.modern.group.is_none(), "a tap on the photo puts the card away");
    assert!(h.app.ui.modern.chrome, "and leaves the chrome");

    let dock = |h: &Headless| h.app.widgets.iter().rev().find(|(w, _)| w == "modern:dock").map(|(_, r)| *r).unwrap();
    assert!(dock(&h).width() > dock(&h).height(), "along the bottom");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:dockSwitch"}));
    assert!(h.app.ui.modern.dock_side);
    assert!(dock(&h).height() > dock(&h).width() && dock(&h).left() < 40.0, "down the side");

    let menu = h.app.widgets.iter().rev().find(|(w, _)| w == "modern:menu").map(|(_, r)| *r).unwrap();
    assert!(dock(&h).top() > menu.bottom(), "below ☰: {:?} vs {menu:?}", dock(&h));
    ask(&mut h, "ui.resize", json!({"width": 900, "height": 420}));
    let menu = h.app.widgets.iter().rev().find(|(w, _)| w == "modern:menu").map(|(_, r)| *r).unwrap();
    assert!(dock(&h).top() > menu.bottom() && dock(&h).bottom() <= 420.0, "a short window: {:?}", dock(&h));
    ask(&mut h, "ui.resize", json!({"width": 1280, "height": 800}));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:dockSwitch"}));
    assert!(!h.app.ui.modern.dock_side);

    ask(&mut h, "ui.clickWidget", json!({"id": "modern:menu"}));
    assert_eq!(h.app.ui.modern.menu.as_deref(), Some("Shortcuts"));
    assert!(has(&h, "modern:shortcut:import") && has(&h, "modern:shortcut:export") && has(&h, "modern:shortcut:settings"));

    ask(&mut h, "ui.clickWidget", json!({"id": "modern:shortcut:settings"}));
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Settings { .. })), "settings dialog");
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:menu"}));
    assert_eq!(h.app.ui.modern.menu.as_deref(), Some("Shortcuts"));
    for title in ["File", "Edit", "Photo", "View", "Help"] {
        assert!(has(&h, &format!("modern:menu:{title}")), "{title}");
    }
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:menu:File"}));
    assert_eq!(h.app.ui.modern.menu.as_deref(), Some("File"));
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    assert!(h.app.ui.modern.menu.is_none(), "Esc closes it");
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Develop, "and nothing more");

    ask(&mut h, "ui.clickWidget", json!({"id": "modern:mode:library"}));
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Library);
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:mode:develop"}));
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Develop);
}

#[test]
fn the_tools_open_their_panels() {
    let mut h = develop([1280.0, 800.0]);
    exec(&mut h, "modern.chrome", json!({"on": true}));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:group:crop"}));
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Crop);

    let card = h.app.widgets.iter().rev().find(|(w, _)| w == "modern:card").map(|(_, r)| *r).unwrap();
    assert!(!h.app.widgets.iter().any(|(w, r)| w.starts_with("histogram") && card.intersects(*r)), "no histogram in the crop card");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:group:crop"}));
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Edit, "closing a tool leaves its overlay");
}

fn masks(h: &Headless) -> Vec<lcc_develop::Mask> {
    let id = h.app.session.active().expect("a photo");
    h.app.session.develop_of(id).unwrap_or_default().masks.clone()
}

fn tap(h: &mut Headless, group: &str) {
    // (near the button's left edge: an open tool card reaches over the right half of the last one)
    let r = ask(h, "ui.clickWidget", json!({"id": format!("modern:group:{group}"), "fx": 0.2}));
    assert_eq!(r["ok"], true, "{group}: {r}");
}

fn paint(h: &mut Headless) {
    let r = ask(h, "ui.dragWidget", json!({"id": "canvas:image", "fx": 0.3, "fy": 0.5, "dx": 60.0, "steps": 6}));
    assert_eq!(r["ok"], true, "{r}");
}

/// The undo steps that edit something: going to the Library or another photo is a step of its own.
fn edits(h: &Headless) -> usize {
    h.app.session.undo.iter().filter(|u| !["Module Change", "Selection"].contains(&u.label.as_str())).count()
}

/// Develop with the dock showing and a contrast dialled in for the next new mask.
fn dialled() -> Headless {
    let mut h = develop([1280.0, 800.0]);
    exec(&mut h, "modern.chrome", json!({"on": true}));
    assert_eq!(exec(&mut h, "mask.adjust", json!({"values": {"contrast": 20}}))["ok"], true);
    h
}

#[test]
fn dodge_makes_its_mask_with_the_first_stroke() {
    let mut h = develop([1280.0, 800.0]);
    exec(&mut h, "modern.chrome", json!({"on": true}));
    let undo = h.app.session.undo.len();
    tap(&mut h, "dodge");
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Masking);
    assert!(masks(&h).is_empty(), "a tap makes no mask");
    assert_eq!(h.app.session.undo.len(), undo, "nor an undo step");
    assert_eq!((h.app.ui.tool.as_str(), h.app.ui.brush_erase), ("brush", false), "a brush that paints");

    paint(&mut h);
    let made = masks(&h);
    assert_eq!(made.len(), 1);
    assert_eq!(made[0].name, "Dodge");
    assert!(made[0].adjust.exposure > 0.0, "Dodge lightens ({})", made[0].adjust.exposure);
    assert_eq!(h.app.session.undo.len(), undo + 1, "one stroke, one undo step");
    paint(&mut h);
    assert_eq!(masks(&h).len(), 1, "the next stroke paints on into it");

    exec(&mut h, "edit.undo", json!({}));
    exec(&mut h, "edit.undo", json!({}));
    assert!(masks(&h).is_empty(), "undo takes it away");
    paint(&mut h);
    let again = masks(&h);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].name, "Dodge", "the card is still Dodge's, so is the next stroke");
    assert!(again[0].adjust.exposure > 0.0);
    assert_eq!(h.app.session.mask_next, Default::default(), "nothing left over for the next ordinary mask");
}

#[test]
fn dodge_put_away_unused_leaves_the_photo_and_the_next_mask_alone() {
    let other_tool = |h: &mut Headless| tap(h, "crop");
    let masks_group = |h: &mut Headless| tap(h, "masks");
    let close = |h: &mut Headless| tap(h, "dodge");
    let library = |h: &mut Headless| {
        exec(h, "module.library", json!({}));
    };
    let grid = |h: &mut Headless| {
        exec(h, "view.photoGrid", json!({}));
    };
    let photo = |h: &mut Headless| {
        let id = h.app.session.visible_cloned()[1].0;
        exec(h, "library.select", json!({"ids": [id]}));
    };
    let ways: [(&str, &dyn Fn(&mut Headless)); 6] =
        [("close", &close), ("crop", &other_tool), ("masks", &masks_group), ("library", &library), ("grid", &grid), ("photo", &photo)];
    for (way, leave) in ways {
        let mut h = dialled();
        let first = h.app.session.active().unwrap();
        let (next, set, undo) = (h.app.session.mask_next, h.app.session.mask_next_set, edits(&h));
        tap(&mut h, "dodge");
        leave(&mut h);
        assert_eq!((h.app.session.mask_next, h.app.session.mask_next_set), (next, set), "{way}");
        assert_eq!(edits(&h), undo, "{way}: no undo step");
        assert!(h.app.session.develop_of(first).unwrap_or_default().masks.is_empty(), "{way}: no mask");
        assert!(masks(&h).is_empty(), "{way}: no mask");
        assert!(h.app.ui.mask_new.is_none(), "{way}: the brush is put away");
    }
}

#[test]
fn dodge_then_burn_does_not_add_up_and_other_masks_do_not_take_their_settings() {
    let mut h = dialled();
    let next = h.app.session.mask_next;
    tap(&mut h, "dodge");
    tap(&mut h, "burn");
    assert!(masks(&h).is_empty());
    paint(&mut h);
    let made = masks(&h);
    assert_eq!(made.len(), 1);
    assert_eq!((made[0].name.as_str(), made[0].adjust.exposure, made[0].adjust.contrast), ("Burn", -0.35, 0.0));
    assert_eq!(h.app.session.mask_next, next, "what was dialled in is kept");

    // a mask of another kind made while Dodge waits
    let mut h = dialled();
    tap(&mut h, "dodge");
    assert_eq!(exec(&mut h, "mask.add", json!({"kind": "radial"}))["ok"], true);
    assert_eq!((masks(&h)[0].adjust.exposure, masks(&h)[0].adjust.contrast), (0.0, 20.0));
    assert_eq!(h.app.session.mask_next, next);
}

#[test]
fn dodge_comes_back_with_redo_and_outlives_a_mask_that_was_not_made() {
    let mut h = dialled();
    tap(&mut h, "dodge");
    assert_eq!(h.app.session.mask_next.exposure, 0.0, "a mask found or made while Dodge waits has nothing of it to take");
    assert_eq!(exec(&mut h, "mask.add", json!({"kind": "nope"}))["ok"], false);
    paint(&mut h);
    exec(&mut h, "edit.undo", json!({}));
    assert!(masks(&h).is_empty());
    exec(&mut h, "edit.redo", json!({}));
    paint(&mut h);
    let made = masks(&h);
    assert_eq!(made.len(), 1, "the stroke after a redo goes into the mask that came back");
    assert_eq!((made[0].name.as_str(), made[0].adjust.exposure, made[0].adjust.contrast), ("Dodge", 0.35, 0.0));
}

#[test]
fn the_next_masks_settings_are_hidden_only_while_dodge_waits() {
    let mut h = dialled();
    assert_eq!(exec(&mut h, "mask.add", json!({"kind": "radial"}))["ok"], true);
    assert_eq!(exec(&mut h, "mask.select", json!({"id": null}))["ok"], true);
    tap(&mut h, "dodge");
    assert!(!has(&h, "maskNextSettings"), "the stroke does not take them");
    assert_eq!(exec(&mut h, "tool.brush", json!({}))["ok"], true);
    assert!(has(&h, "maskNextSettings"), "an ordinary brush does");
}

#[test]
fn bad_modern_commands_are_errors_not_panics() {
    let mut h = develop([400.0, 860.0]);
    for params in [json!({}), json!({"group": 3}), json!({"group": "nope"})] {
        let r = exec(&mut h, "modern.group", params.clone());
        assert_eq!(r["ok"], false, "modern.group {params}: {r}");
    }
    assert_eq!(exec(&mut h, "modern.group", json!({"group": null}))["ok"], true, "nothing open: nothing to close");
    assert_eq!(exec(&mut h, "modern.menu", json!({"menu": "Nope"}))["ok"], false);
    assert_eq!(exec(&mut h, "modern.menu", json!({"menu": 7}))["ok"], true, "not a name: the first menu");
    exec(&mut h, "modern.menu", json!({"on": false}));

    assert_eq!(exec(&mut h, "modern.tool", json!({"tool": "basic"}))["ok"], false);

    exec(&mut h, "view.modernLayout", json!({"on": false}));
    assert!(!has(&h, "modern:canvas"));
}

#[test]
fn a_tap_in_the_library_grid_opens_the_photo() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1280.0, 800.0], 1.0);
    exec(&mut h, "view.modernLayout", json!({"on": true}));
    exec(&mut h, "view.photoGrid", json!({}));
    assert!(has(&h, "modern:import"), "Library bar");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:import"}));
    assert!(has(&h, "modern:import:folder"), "Import offers a folder");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:import"}));
    let cell = h.app.widgets.iter().find(|(w, _)| w.starts_with("thumb:")).map(|(w, _)| w.clone());
    let Some(cell) = cell else { panic!("no grid cell on screen: {:?}", h.app.widgets.iter().map(|w| &w.0).take(40).collect::<Vec<_>>()) };
    ask(&mut h, "ui.clickWidget", json!({"id": cell}));
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Develop);
    assert_eq!(h.app.ui.view, crate::state::ViewMode::Detail);
}

#[test]
fn a_tap_opens_the_photo_under_the_finger_not_the_one_active_before() {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1280.0, 800.0], 1.0);
    exec(&mut h, "view.modernLayout", json!({"on": true}));
    exec(&mut h, "view.photoGrid", json!({}));
    h.settle(SETTLE);
    let cells = |h: &Headless| -> Vec<(u64, egui::Rect)> {
        h.app.widgets.iter().filter_map(|(w, r)| w.strip_prefix("thumb:").and_then(|n| n.parse().ok()).map(|id| (id, *r))).collect()
    };
    let on_screen = cells(&h);
    assert!(on_screen.len() >= 2, "two grid cells on screen");
    let last = on_screen.iter().map(|c| c.0).max().unwrap();
    exec(&mut h, "library.select", json!({"ids": [last]}));
    h.settle(SETTLE);

    let (other, rect) = cells(&h).into_iter().find(|c| c.0 != last).unwrap();
    let at = rect.max - egui::vec2(4.0, 4.0);
    h.request("ui.click", json!({"x": at.x, "y": at.y}), T);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Develop);
    assert_eq!(h.app.session.active(), Some(lcc_catalog::PhotoId(other)), "the tapped photo opened");
}

#[test]
fn the_empty_library_offers_finger_sized_ways_in_without_desktop_hints() {
    for size in [[412.0, 960.0], [1092.0, 984.0]] {
        let app = LccApp::new(lcc_engine::Session::new(), Services { png: None, ..Default::default() });
        let mut h = Headless::new(app, size, 1.0);
        assert_eq!(exec(&mut h, "view.modernLayout", json!({"on": true}))["ok"], true);
        h.settle(SETTLE);
        assert!(has(&h, "button:emptyImportPhotos") && has(&h, "button:emptyImportFolder"), "{size:?}");
        assert!(!has(&h, "button:emptyImportLightroom"), "no Lightroom catalog import on touch ({size:?})");
        let height = h.app.widgets.iter().find(|(w, _)| w == "button:emptyImportPhotos").map(|(_, r)| r.height()).unwrap();
        assert!(height >= 44.0, "finger-sized buttons ({size:?}: {height})");
    }
}

#[test]
fn every_setting_is_reachable_through_the_groups_sections() {
    let mut h = develop([1280.0, 800.0]);
    exec(&mut h, "modern.chrome", json!({"on": true}));
    exec(&mut h, "modern.group", json!({"group": "effects"}));
    assert!(has(&h, "sliderMore:vignette.amount"), "Vignette says it has more");
    ask(&mut h, "ui.clickWidget", json!({"id": "slider:vignette.amount", "button": "right"}));
    assert_eq!(h.app.ui.modern.more.as_deref(), Some("effects"));
    for id in ["vignette.midpoint", "vignette.feather", "vignette.roundness", "vignette.highlights", "grain.size", "grain.roughness"] {
        assert!(has(&h, &format!("slider:{id}")), "{id} in Effects");
    }

    let r = exec(&mut h, "modern.back", json!({}));
    assert_eq!(r["result"]["closed"], "section", "{r}");
    assert!(h.app.ui.modern.group.is_some() && h.app.ui.modern.more.is_none());
    for group in crate::modern_dock::Group::ADJUST {
        exec(&mut h, "modern.group", json!({"group": group.label()}));
        for (key, _) in group.sections() {
            assert_eq!(ask(&mut h, "ui.clickWidget", json!({"id": format!("modern:more:{key}")}))["ok"], true, "{group:?} offers {key}");
            assert_eq!(h.app.ui.modern.more.as_deref(), Some(*key));
            assert!(has(&h, "modern:card"));
            ask(&mut h, "ui.clickWidget", json!({"id": "modern:moreBack"}));
            assert!(h.app.ui.modern.more.is_none(), "‹ goes back");
        }
    }

    exec(&mut h, "modern.group", json!({"group": "colour"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:more:grading"}));
    assert_eq!(h.app.ui.modern.more.as_deref(), Some("grading"));

    assert!(has(&h, "wheel:primaries-lift"), "the colourist wheels");
    assert!(has(&h, "curve:hsl"), "the HSL curves");
    assert!(!has(&h, "wheel:shadows"), "not Lightroom's 3-way");

    exec(&mut h, "view.gradingMode", json!({"mode": "eboda"}));
    assert!(has(&h, "wheel:shadows"), "the 3-way wheels");
    assert!(!has(&h, "wheel:primaries-lift"));
}

#[test]
fn the_chrome_fades_while_a_slider_is_dragged() {
    let mut h = develop([1280.0, 800.0]);
    exec(&mut h, "modern.chrome", json!({"on": true}));
    exec(&mut h, "modern.group", json!({"group": "light"}));
    let pill = h.app.widgets.iter().rev().find(|(w, _)| w == "slider:light.exposure").map(|(_, r)| *r).unwrap();
    let at = pill.left_center() + egui::vec2(30.0, 0.0);
    let button = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    for e in [egui::Event::PointerMoved(at), button(at, true)] {
        h.app.synthetic.push(e);
        h.step();
    }
    for i in 1..=30 {
        h.app.synthetic.push(egui::Event::PointerMoved(at + egui::vec2(i as f32 * 3.0, 0.0)));
        h.step();
    }
    assert!(crate::modern::chrome_alpha(&h.view.ctx) < 0.2, "faded while dragging: {}", crate::modern::chrome_alpha(&h.view.ctx));
    assert!(has(&h, "modern:histogram"), "the histogram stays");
    h.app.synthetic.push(button(at + egui::vec2(90.0, 0.0), false));
    h.settle(SETTLE);
    assert!((crate::modern::chrome_alpha(&h.view.ctx) - 1.0).abs() < 1e-3, "back after the drag");
}
