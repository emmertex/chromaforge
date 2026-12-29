use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::menubar::MenuNode;
use crate::state::{RightPanel, ToolOverlay};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn detail(panel: &str) -> Headless {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": panel}), T);
    assert_eq!(r["ok"], true, "{r}");
    h
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) -> serde_json::Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn three_spots() -> Headless {
    let mut h = detail("panel.remove");
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    h.app.ui.spot_pins = true;
    for (x, y) in [(0.25, 0.3), (0.5, 0.6), (0.75, 0.3)] {
        exec(&mut h, "spot.add", json!({"mode": "heal", "points": [[x, y]], "size": 0.03}));
    }
    let id = h.app.session.active().expect("active photo");
    assert_eq!(h.app.session.develop_of(id).unwrap_or_default().spots.len(), 3);
    assert_eq!(h.app.session.active_spot, Some(2));
    h
}

fn hover(h: &mut Headless, over: bool) {
    let r = if over {
        h.request("ui.pointer", json!({"events": [{"kind": "move", "x": 0.1, "y": 0.9}]}), T)
    } else {
        h.request("ui.move", json!({"x": 4.0, "y": 4.0}), T)
    };
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn pins(h: &Headless, prefix: &str) -> Vec<String> {
    let mut v: Vec<String> = h.app.widgets.iter().filter(|(id, _)| id.starts_with(prefix)).map(|(id, _)| id.clone()).collect();
    v.sort();
    v.dedup();
    v
}

fn spot_pins(h: &Headless) -> Vec<String> {
    pins(h, "spotPin:")
}

fn all_three() -> Vec<String> {
    vec!["spotPin:0".to_string(), "spotPin:1".to_string(), "spotPin:2".to_string()]
}

#[test]
fn spot_pins_follow_each_tool_overlay_mode() {
    let mut h = three_spots();

    assert_eq!(h.app.ui.tool_overlay, ToolOverlay::Auto);
    hover(&mut h, false);
    assert_eq!(spot_pins(&h), Vec::<String>::new(), "Auto: hidden with the pointer away");
    assert!(pins(&h, "spotSource:").is_empty());
    hover(&mut h, true);
    assert_eq!(spot_pins(&h), all_three(), "Auto: shown with the pointer over the photo");
    assert_eq!(pins(&h, "spotSource:"), vec!["spotSource:2".to_string()], "the selected spot's source");

    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    hover(&mut h, false);
    assert_eq!(spot_pins(&h), all_three(), "Always: shown with the pointer away");

    exec(&mut h, "view.toolOverlay", json!({"mode": "selected"}));
    hover(&mut h, true);
    assert_eq!(spot_pins(&h), vec!["spotPin:2".to_string()]);
    exec(&mut h, "spot.select", json!({"index": 0}));
    h.step();
    assert_eq!(spot_pins(&h), vec!["spotPin:0".to_string()]);

    exec(&mut h, "view.toolOverlay", json!({"mode": "never"}));
    hover(&mut h, true);
    assert_eq!(spot_pins(&h), Vec::<String>::new());
    assert!(pins(&h, "spotSource:").is_empty());
}

#[test]
fn hidden_spot_pins_are_not_grabbed_and_the_tool_still_works() {
    let mut h = three_spots();
    let spots = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap_or_default().spots.clone();
    exec(&mut h, "view.toolOverlay", json!({"mode": "never"}));
    let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": 0.25, "y": 0.3}, {"kind": "up", "x": 0.25, "y": 0.3}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(spots(&h).len(), 4, "Never: a click adds a spot");
    assert_eq!(h.app.session.active_spot, Some(3));
    exec(&mut h, "edit.undo", json!({}));
    assert_eq!(spots(&h).len(), 3);

    exec(&mut h, "view.toolOverlay", json!({"mode": "selected"}));
    exec(&mut h, "spot.select", json!({"index": 1}));
    let r = h.request(
        "ui.pointer",
        json!({"events": [{"kind": "down", "x": 0.5, "y": 0.6}, {"kind": "drag", "x": 0.52, "y": 0.6}, {"kind": "drag", "x": 0.55, "y": 0.6}, {"kind": "up", "x": 0.55, "y": 0.6}]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    let moved = spots(&h)[1].points[0];
    assert!((moved.x - 0.55).abs() < 0.01 && (moved.y - 0.6).abs() < 0.01, "{moved:?}");
    assert_eq!(spots(&h).len(), 3);

    let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": 0.75, "y": 0.3}, {"kind": "up", "x": 0.75, "y": 0.3}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(spots(&h).len(), 4);
}

#[test]
fn shift_h_and_the_command_cycle_the_tool_overlay() {
    let mut h = three_spots();

    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "view.toolOverlay"), None);
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "view.toolOverlay", Some("Shift+H")).unwrap();

    for want in [ToolOverlay::Always, ToolOverlay::Selected, ToolOverlay::Never, ToolOverlay::Auto] {
        let r = h.request("ui.key", json!({"key": "h", "shift": true}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(h.app.ui.tool_overlay, want);
        assert_eq!(h.app.ui.right, RightPanel::Remove, "Shift+H leaves the panel alone");
    }
    let toast = h.app.ui.toast().map(|t| t.text.clone());
    assert_eq!(toast.as_deref(), Some("Tool Overlay: Auto"));

    for _ in 0..3 {
        h.request("ui.key", json!({"key": "h", "shift": true}), T);
    }
    hover(&mut h, true);
    assert_eq!(h.app.ui.tool_overlay, ToolOverlay::Never);
    assert!(spot_pins(&h).is_empty());

    assert_eq!(exec(&mut h, "view.toolOverlay", json!({})), json!({"mode": "auto"}));
    assert_eq!(exec(&mut h, "view.toolOverlay", json!({"mode": "Selected"})), json!({"mode": "selected"}));
    for bad in [json!({"mode": "sometimes"}), json!({"mode": 3})] {
        let r = h.request("engine.execute", json!({"command": "view.toolOverlay", "params": bad}), T);
        assert_eq!(r["ok"], false, "{r}");
    }
    assert_eq!(h.app.ui.tool_overlay, ToolOverlay::Selected);

    exec(&mut h, "panel.edit", json!({}));
    h.request("ui.key", json!({"key": "q"}), T);
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    assert_eq!(h.app.ui.tool_overlay, ToolOverlay::Selected);
    assert_eq!(crate::shortcuts::shortcut_of(&h.app.ui.settings.keymap, "view.toolOverlay"), Some("Shift+H"));
}

#[test]
fn view_menu_and_remove_panel_choose_the_tool_overlay() {
    let mut h = three_spots();
    // (the picked spot's controls are what the panel shows; a spot just added is not picked)
    exec(&mut h, "spot.select", json!({"index": 2}));
    exec(&mut h, "view.toolOverlay", json!({"mode": "never"}));
    let bar = crate::menubar::menu_bar(&h.app);
    let tools = &bar.iter().find(|(t, _)| t == "Tools").expect("Develop's Tools menu").1;
    let Some(MenuNode::Submenu { children, .. }) = tools.iter().find(|n| matches!(n, MenuNode::Submenu { label, .. } if label == "Tool Overlay"))
    else {
        panic!("Tools ▸ Tool Overlay")
    };
    let items: Vec<(String, serde_json::Value, Option<bool>, Option<String>)> = children
        .iter()
        .filter_map(|n| match n {
            MenuNode::Item { id, params, checked, shortcut, .. } if id == "view.toolOverlay" => {
                Some((id.clone(), params.clone(), *checked, shortcut.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(items.len(), 5, "{items:?}");
    let checked: Vec<&serde_json::Value> = items.iter().filter(|i| i.2 == Some(true)).map(|i| &i.1).collect();
    assert_eq!(checked, vec![&json!({"mode": "never"})]);
    assert_eq!(items[4].1, serde_json::Value::Null, "the last item cycles");
    assert_eq!(items[4].3, None, "Shift+H is HDR Edit Mode in the Classic set");

    let r = h.request("ui.menu.invoke", json!({"id": "view.toolOverlay", "params": {"mode": "always"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.tool_overlay, ToolOverlay::Always);

    // the box is at the end of the panel, under the footer: the wheel brings it up
    let r = h.request("ui.hoverWidget", json!({"id": "button:removeMode-heal"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.scroll", json!({"dy": -200.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..40 {
        h.step();
    }
    let r = h.request("ui.clickWidget", json!({"id": "dropdown:toolOverlay"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.clickWidget", json!({"id": "toolOverlay:selected"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.tool_overlay, ToolOverlay::Selected);
}

#[test]
fn mask_pins_follow_the_tool_overlay_and_show_pins() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.3, 0.4], "rx": 0.1, "ry": 0.1}));
    exec(&mut h, "mask.add", json!({"kind": "linear", "start": [0.7, 0.2], "end": [0.7, 0.6]}));
    assert_eq!(h.app.session.active_mask, Some(2));
    let both = vec!["maskPin:1:0".to_string(), "maskPin:2:0".to_string()];
    hover(&mut h, false);
    assert_eq!(pins(&h, "maskPin:"), both, "Auto: mask pins stay with the pointer away");
    hover(&mut h, true);
    assert_eq!(pins(&h, "maskPin:"), both);
    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    hover(&mut h, false);
    assert_eq!(pins(&h, "maskPin:"), both);
    exec(&mut h, "view.toolOverlay", json!({"mode": "selected"}));
    h.step();
    assert_eq!(pins(&h, "maskPin:"), vec!["maskPin:2:0".to_string()]);
    exec(&mut h, "view.toolOverlay", json!({"mode": "never"}));
    hover(&mut h, true);
    assert!(pins(&h, "maskPin:").is_empty());

    exec(&mut h, "view.toolOverlay", json!({"mode": "always"}));
    assert_eq!(exec(&mut h, "view.maskPins", json!({"show": false}))["maskPins"], json!(false));
    h.step();
    assert!(pins(&h, "maskPin:").is_empty());
    assert_eq!(exec(&mut h, "view.maskPins", json!({}))["maskPins"], json!(true));
    h.step();
    assert_eq!(pins(&h, "maskPin:"), both);
    assert_eq!(h.app.ui.tool_overlay, ToolOverlay::Always, "Show Pins leaves the mode alone");
}

#[test]
fn tool_overlay_is_saved_and_old_settings_open_in_auto() {
    let ui = crate::UiState { tool_overlay: ToolOverlay::Selected, ..Default::default() };
    let saved = serde_json::to_value(&ui).unwrap();
    assert_eq!(saved["toolOverlay"], "selected");
    let back: crate::UiState = serde_json::from_value(saved.clone()).unwrap();
    assert_eq!(back.sanitized().tool_overlay, ToolOverlay::Selected);
    let mut old = saved;
    old.as_object_mut().unwrap().remove("toolOverlay");
    let back: crate::UiState = serde_json::from_value(old).unwrap();
    assert_eq!(back.tool_overlay, ToolOverlay::Auto);

    let mut h = detail("panel.remove");
    let r = h.request("ui.set", json!({"toolOverlay": "never"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.tool_overlay, ToolOverlay::Never);
    for m in ToolOverlay::ALL {
        assert_eq!(ToolOverlay::parse(m.name()), Some(m));
        assert_eq!(serde_json::to_value(m).unwrap(), m.name());
    }
    assert_eq!(ToolOverlay::parse("nope"), None);
}

#[test]
fn esc_deselects_spot_without_leaving_remove_tool() {
    let mut h = three_spots();
    assert_eq!(h.app.session.active_spot, Some(2));
    // (a spot the user picks arms its tool; one just added keeps the brush as it is)
    exec(&mut h, "spot.select", json!({"index": 2}));
    assert_eq!(h.app.ui.right, RightPanel::Remove);
    assert_eq!(h.app.ui.tool, "heal", "the selected spot's tool is armed");

    exec(&mut h, "view.back", json!({}));
    assert_eq!(h.app.session.active_spot, None, "Esc deselects the spot");
    assert_eq!(h.app.ui.tool, "heal", "Esc does not drop the armed tool while a spot is selected");

    exec(&mut h, "view.back", json!({}));
    assert!(h.app.ui.tool.is_empty(), "Second Esc drops the active tool mode");
}

#[test]
fn spot_context_menu_switches_mode() {
    let mut h = three_spots();
    let id = h.app.session.active().unwrap();
    let get_mode = |h: &Headless, idx: usize| h.app.session.develop_of(id).unwrap().spots[idx].mode;

    assert_eq!(get_mode(&h, 0), lcc_develop::SpotMode::Heal);

    exec(&mut h, "spot.update", json!({"index": 0, "mode": "clone"}));
    assert_eq!(get_mode(&h, 0), lcc_develop::SpotMode::Clone);

    exec(&mut h, "spot.update", json!({"index": 0, "mode": "fill"}));
    assert_eq!(get_mode(&h, 0), lcc_develop::SpotMode::Fill);

    exec(&mut h, "spot.update", json!({"index": 0, "mode": "remove"}));
    assert_eq!(get_mode(&h, 0), lcc_develop::SpotMode::Remove);
}

#[test]
fn the_remove_panel_remembers_its_tool() {
    let mut h = detail("panel.remove");
    assert_eq!(h.app.ui.tool, "remove", "the first time: Remove");
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:removeMode-heal"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(h.app.ui.tool, "heal");
    exec(&mut h, "panel.crop", json!({}));
    h.step();
    assert!(h.app.ui.tool.is_empty(), "another panel, no Remove tool");
    exec(&mut h, "panel.remove", json!({}));
    assert_eq!((h.app.ui.right, h.app.ui.tool.as_str()), (RightPanel::Remove, "heal"), "back on Heal");

    for (_, _, tool, tip) in crate::panels::right::REMOVE_MODES {
        assert!(tip.split_whitespace().count() >= 10, "{tool}: {tip}");
    }
}

/// Auto shows the spots only while the pointer is over the photo: on the Remove panel (changing a setting, to see
/// its result) they are hidden too, and the Size slider being dragged keeps the outlines to size by.
#[test]
fn auto_hides_the_spots_while_the_pointer_is_on_the_remove_panel() {
    let mut h = three_spots();
    h.step();
    hover(&mut h, true);
    assert_eq!(spot_pins(&h), all_three(), "Auto: shown over the photo");
    let panel = h.app.right_panel_rect.expect("the Remove panel is open").center();
    let r = h.request("ui.move", json!({"x": panel.x, "y": panel.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(spot_pins(&h), Vec::<String>::new(), "Auto: hidden with the pointer on the Remove panel");
    // the Size slider at work keeps the outlines, which it shapes
    h.app.ui.dragging_control = Some("ui.removeSize".into());
    h.step();
    assert_eq!(spot_pins(&h), all_three(), "the outlines show while Size is dragged");
    h.app.ui.dragging_control = None;
    h.step();
    assert_eq!(spot_pins(&h), Vec::<String>::new());
}

/// Spot pins are hidden until H shows them. Hidden, the spot under the pointer shows its pin.
#[test]
fn a_clones_source_and_destination_move_on_their_own() {
    let mut h = detail("panel.remove");
    h.app.ui.spot_pins = true;
    exec(&mut h, "spot.add", json!({"mode": "clone", "points": [[0.3, 0.5]], "size": 0.04}));
    exec(&mut h, "spot.update", json!({"index": 0, "source": [0.3, 0.0]}));
    h.settle(Duration::from_secs(120));
    let spot = |h: &Headless| {
        let id = h.app.session.active().expect("active photo");
        h.app.session.develop_of(id).unwrap_or_default().spots[0].clone()
    };
    let drag = |h: &mut Headless, from: (f64, f64), to: (f64, f64)| {
        let mid = ((from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
        let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": from.0, "y": from.1}, {"kind": "drag", "x": mid.0, "y": mid.1}, {"kind": "drag", "x": to.0, "y": to.1}, {"kind": "up", "x": to.0, "y": to.1}]}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(Duration::from_secs(120));
    };
    let near = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 0.01 && (a.1 - b.1).abs() < 0.01;
    let places = |h: &Headless| {
        let s = spot(h);
        let (p, o) = (s.points[0], s.source_offset.expect("a clone has a source"));
        ((p.x, p.y), (p.x + o.x, p.y + o.y))
    };
    drag(&mut h, (0.3, 0.5), (0.3, 0.7));
    let (target, source) = places(&h);
    assert!(near(target, (0.3, 0.7)) && near(source, (0.6, 0.5)), "the destination moved alone: {target:?} {source:?}");
    drag(&mut h, (0.6, 0.5), (0.7, 0.3));
    let (target, source) = places(&h);
    assert!(near(target, (0.3, 0.7)) && near(source, (0.7, 0.3)), "the source moved alone: {target:?} {source:?}");
}

#[test]
fn spot_pins_are_hidden_until_h_and_show_under_the_pointer() {
    let mut h = detail("panel.remove");
    exec(&mut h, "spot.add", json!({"mode": "heal", "points": [[0.25, 0.3]], "size": 0.03}));
    assert!(!h.app.ui.spot_pins, "hidden by default");
    hover(&mut h, true);
    assert!(spot_pins(&h).is_empty(), "nothing over the photo: {:?}", spot_pins(&h));
    let r = h.request("ui.pointer", json!({"events": [{"kind": "move", "x": 0.25, "y": 0.3}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(spot_pins(&h), vec!["spotPin:0".to_string()], "the hovered spot");
    let r = h.request("ui.key", json!({"key": "H"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(h.app.ui.spot_pins, "H shows them");
    assert_eq!(h.app.ui.right, RightPanel::Remove, "and the panel stays");
}

/// Where the screen shows the text `label`.
fn text_at(h: &Headless, label: &str) -> Option<egui::Pos2> {
    h.view.painted_shapes().iter().find_map(|s| match s {
        egui::epaint::Shape::Text(t) if t.galley.job.text == label => Some(t.pos + t.galley.rect.center().to_vec2()),
        _ => None,
    })
}

fn pointer_at(h: &mut Headless, at: egui::Pos2) {
    let r = h.request("ui.move", json!({"x": at.x, "y": at.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn click_at(h: &mut Headless, at: egui::Pos2, button: &str) {
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": button}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn menu_open(h: &Headless) -> bool {
    egui::Popup::is_any_open(&h.view.ctx)
}

/// The demo photo with one spot at `x`, its pin right-clicked: the pin's menu is open. Pins shown (H) or hidden until
/// the pointer is on the spot.
fn spot_menu(x: f64, shown: bool) -> (Headless, egui::Pos2) {
    let mut h = detail("panel.remove");
    h.app.ui.spot_pins = shown;
    exec(&mut h, "spot.add", json!({"mode": "heal", "points": [[x, 0.4]], "size": 0.03}));
    h.settle(Duration::from_secs(120));
    let r = h.request("ui.pointer", json!({"events": [{"kind": "move", "x": x, "y": 0.4}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let pin = h.app.widgets.iter().find(|(w, _)| w == "spotPin:0").map(|(_, r)| r.center()).expect("the spot's pin");
    click_at(&mut h, pin, "right");
    assert!(menu_open(&h), "a right-click on the pin opens its menu");
    (h, pin)
}

/// A pin's right-click menu stays open while the pointer goes to it, off the pin and off the photo, and an item picked
/// there does its job.
#[test]
fn a_spot_pins_menu_stays_open_until_an_item_is_picked() {
    // hidden pins (the default), and shown pins by the right edge, where the menu hangs off the photo
    for (x, shown) in [(0.5, false), (0.99, true)] {
        let (mut h, pin) = spot_menu(x, shown);
        let item = text_at(&h, "Delete (⌫)").expect("the menu's Delete");
        let panel = h.app.right_panel_rect.expect("the Remove panel").center();
        for at in [pin + egui::vec2(40.0, 30.0), panel, item] {
            pointer_at(&mut h, at);
            assert!(menu_open(&h), "pins shown {shown}: the menu closed with the pointer at {at:?}");
        }
        click_at(&mut h, item, "left");
        assert!(!menu_open(&h), "pins shown {shown}: picking an item closes the menu");
        let id = h.app.session.active().expect("active photo");
        assert!(h.app.session.develop_of(id).unwrap_or_default().spots.is_empty(), "pins shown {shown}: Delete deleted the spot");
    }
}

#[test]
fn a_spot_pins_menu_closes_on_esc_and_on_a_click_elsewhere() {
    let (mut h, pin) = spot_menu(0.5, false);
    pointer_at(&mut h, pin + egui::vec2(40.0, 30.0));
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(!menu_open(&h), "Esc closes it");

    let (mut h, _) = spot_menu(0.5, false);
    let panel = h.app.right_panel_rect.expect("the Remove panel").center();
    click_at(&mut h, panel, "left");
    assert!(!menu_open(&h), "a click elsewhere closes it");
}

/// A mask pin's menu holds the same way.
#[test]
fn a_mask_pins_menu_stays_open_with_the_pointer_away() {
    let mut h = detail("panel.masking");
    exec(&mut h, "mask.add", json!({"kind": "radial", "center": [0.5, 0.4], "rx": 0.1, "ry": 0.1}));
    h.settle(Duration::from_secs(120));
    let r = h.request("ui.pointer", json!({"events": [{"kind": "move", "x": 0.5, "y": 0.4}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let pin = h.app.widgets.iter().find(|(w, _)| w == "maskPin:1:0").map(|(_, r)| r.center()).expect("the mask's pin");
    click_at(&mut h, pin, "right");
    assert!(menu_open(&h), "a right-click on the pin opens its menu");
    let panel = h.app.right_panel_rect.expect("the Masking panel").center();
    pointer_at(&mut h, panel);
    assert!(menu_open(&h), "still open with the pointer off the photo");
}

/// With Add latched a stroke adds to the selected Remove spot; after + New a stroke is a new spot.
#[test]
fn a_stroke_adds_to_the_selected_remove_until_a_new_one_is_started() {
    let mut h = detail("panel.remove");
    exec(&mut h, "spot.add", json!({"mode": "fill", "points": [[0.25, 0.3]], "size": 0.03}));
    h.settle(Duration::from_secs(120));
    let spots = |h: &Headless| {
        let id = h.app.session.active().expect("active photo");
        h.app.session.develop_of(id).unwrap_or_default().spots.clone()
    };
    let stroke = |h: &mut Headless, x: f64| {
        let r = h.request("ui.pointer", json!({"events": [{"kind": "down", "x": x, "y": 0.7}, {"kind": "drag", "x": x + 0.05, "y": 0.7}, {"kind": "up", "x": x + 0.05, "y": 0.7}]}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(Duration::from_secs(120));
    };
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:removeSelAdd"}), T);
    assert_eq!(r["ok"], true, "{r}");
    stroke(&mut h, 0.6);
    let s = spots(&h);
    assert_eq!(s.len(), 1, "added to the selected spot");
    assert_eq!(s[0].selection.as_ref().map(|s| s.parts.len()), Some(2), "the painted stroke and the new one");
    let r = h.request("ui.clickWidget", json!({"id": "button:removeNew"}), T);
    assert_eq!(r["ok"], true, "{r}");
    stroke(&mut h, 0.3);
    assert_eq!(spots(&h).len(), 2);
    // Clone makes a clone of every stroke, whichever selection tool was picked for Remove
    exec(&mut h, "spot.select", json!({"index": null}));
    h.app.ui.remove_sel_tool = Some("object".into());
    h.app.ui.tool = "clone".into();
    h.app.ui.remove_tool = "clone".into();
    h.settle(Duration::from_secs(120));
    stroke(&mut h, 0.45);
    let s = spots(&h);
    assert_eq!(s.len(), 3);
    assert_eq!(s.last().map(|s| (s.mode, s.selection.is_some())), Some((lcc_develop::SpotMode::Clone, false)));
    // picking a spot arms its tool
    exec(&mut h, "spot.select", json!({"index": 0}));
    h.settle(Duration::from_secs(120));
    assert_eq!(h.app.ui.tool, "fill");
}

/// Content-Aware offers its model (MI-GAN or LaMa) in the Remove panel, and it is the Settings ▸ AI Models choice.
#[test]
fn content_aware_offers_its_model_in_the_remove_panel() {
    let mut h = detail("panel.remove");
    h.step();
    let shown = |h: &Headless, id: &str| h.app.widgets.iter().any(|(w, _)| w == id);
    assert!(!shown(&h, "button:removeFillModel-lama"), "the Remove tool has no model choice");
    let r = h.request("ui.clickWidget", json!({"id": "button:removeMode-fill"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(shown(&h, "button:removeFillModel-migan") && shown(&h, "button:removeFillModel-lama"));
    let r = h.request("ui.clickWidget", json!({"id": "button:removeFillModel-lama"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(h.app.session.segmenter.fill_model().key(), "lama");
    assert!(shown(&h, "button:removeGetLama"), "LaMa is not downloaded here: the panel says where to get it");
    // the other way round: a choice made in Settings is the one the panel shows
    exec(&mut h, "ai.models.setFillModel", json!({"model": "migan"}));
    h.step();
    h.step();
    assert!(!shown(&h, "button:removeGetLama"));
    let r = h.request("ui.clickWidget", json!({"id": "button:removeMode-heal"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(!shown(&h, "button:removeFillModel-lama"), "Heal has no model choice");
}
