//! Develop's Edit sections as panels of the Edit stack: moved by their header, hidden and shown from its menu and
//! Window ▸ Edit Panels, folded through the one panel store, and listed with the panels of the module on screen.

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::menubar::MenuNode;
use crate::module::{DEVELOP_EDIT, PanelId};
use crate::tests_edit_sections::{T, click, develop, exec, has, marks_shown, modern, sections, session};
use crate::{LccApp, Services};

/// The Edit stack's panels, as `panel.state` lists them: the user's order, hidden ones left out.
fn edit_panels(h: &mut Headless) -> Vec<String> {
    let s = exec(h, "panel.state", json!({}));
    s["editPanels"].as_array().expect("editPanels").iter().map(|v| v.as_str().unwrap_or_default().to_string()).collect()
}

/// Develop with every section folded, so the headers sit one under the other.
fn folded(mode: &str) -> Headless {
    let mut h = develop(session(), mode, false);
    h.app.ui.only_sections_open(&[]);
    h.step();
    h.step();
    h
}

/// The items of Window ▸ `label`: (command, shortcut, checked).
fn window_items(app: &LccApp, label: &str) -> Vec<(String, Option<String>, Option<bool>)> {
    let bar = crate::menubar::menu_bar(app);
    let window = &bar.iter().find(|(t, _)| t == "Window").expect("the Window menu").1;
    let Some(children) = window.iter().find_map(|n| match n {
        MenuNode::Submenu { label: l, children } if l == label => Some(children.clone()),
        _ => None,
    }) else {
        return Vec::new();
    };
    children
        .iter()
        .filter_map(|n| match n {
            MenuNode::Item { id, shortcut, checked, .. } => Some((id.clone(), shortcut.clone(), *checked)),
            _ => None,
        })
        .collect()
}

fn submenus(app: &LccApp, title: &str) -> Vec<String> {
    let bar = crate::menubar::menu_bar(app);
    let menu = &bar.iter().find(|(t, _)| t == title).expect("the menu").1;
    menu.iter()
        .filter_map(|n| match n {
            MenuNode::Submenu { label, .. } => Some(label.clone()),
            _ => None,
        })
        .collect()
}

fn header_menu(h: &mut Headless, on: &str, item: &str) {
    let r = h.request("ui.clickWidget", json!({"id": format!("section:{on}"), "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    click(h, item);
}

#[test]
fn each_edit_section_is_a_panel_of_develops_edit_stack() {
    let mut h = develop(session(), "witchcraft", false);
    let keys: Vec<String> = [
        "custom",
        "light",
        "primaries",
        "hsl",
        "levels",
        "toneEq",
        "curve",
        "mixer",
        "grading",
        "detail",
        "retouch",
        "optics",
        "lensBlur",
        "geometry",
        "effects",
        "calibration",
        "pluginFilters",
    ]
    .map(str::to_string)
    .to_vec();
    assert_eq!(edit_panels(&mut h), keys, "every section is a panel of the stack, in the sections' order");
    for p in DEVELOP_EDIT {
        assert_eq!(PanelId::parse(&p.key()), Some(*p), "{p:?} is named by its section");
        assert!(p.is_edit_section() && p.right_panel().is_none(), "{p:?} is no tool panel");
        assert!(!crate::panels::classic::title(*p).is_empty(), "{p:?} has a title");
    }
    // the tool row's panels are not in the stack, and the stack is not in the tool row's group
    let state = exec(&mut h, "panel.state", json!({}));
    let right: Vec<&str> = state["rightGroup"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(right, ["edit", "crop", "remove", "redEye", "masking"], "Develop's tool panels are as they were");
    // what is drawn is the stack in order, less the sections that don't apply (Custom: no custom sliders)
    let drawn: Vec<String> = keys.into_iter().filter(|k| k != "custom").collect();
    assert_eq!(sections(&h), drawn);
}

#[test]
fn a_section_panel_dragged_by_its_header_moves_and_keeps_its_place_after_a_restart() {
    let mut h = folded("eboda");
    let top = |h: &Headless, k: &str| h.app.widgets.iter().find(|(w, _)| *w == format!("section:{k}")).map(|(_, r)| *r).expect(k);
    let basic = top(&h, "light");
    let r = h.request("ui.dragWidget", json!({"id": "section:detail", "toX": basic.center().x, "toY": basic.top() + 2.0, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(crate::tests_edit_sections::SETTLE);
    let shown = sections(&h);
    assert_eq!(shown.first().map(String::as_str), Some("detail"), "Detail now heads the stack: {shown:?}");
    assert_eq!(shown.get(1).map(String::as_str), Some("light"), "{shown:?}");
    let order = edit_panels(&mut h);
    assert_eq!(order.iter().position(|k| k == "detail"), order.iter().position(|k| k == "light").map(|i| i - 1), "{order:?}");
    // the sections not drawn (Primaries and HSL Curves need Witchcraft) kept their places
    let saved: Vec<String> = h.app.ui.panel_order.iter().filter(|p| p.is_edit_section()).map(|p| p.key()).collect();
    let at = |k: &str| saved.iter().position(|s| s == k);
    assert!(at("primaries") < at("hsl") && at("hsl") < at("levels"), "{saved:?}");

    let file = serde_json::to_string(&h.app.ui).unwrap();
    let ui = serde_json::from_str::<crate::UiState>(&file).unwrap().sanitized();
    let mut app = LccApp::new(session(), Services { png: None, ..Default::default() });
    app.ui = ui;
    let mut again = Headless::new(app, [1300.0, 6000.0], 1.0);
    again.step();
    again.step();
    assert_eq!(edit_panels(&mut again), order, "the order is saved with the panels'");
    assert_eq!(sections(&again), shown, "and drawn so after a restart");
}

#[test]
fn a_section_panel_is_hidden_from_a_header_menu_and_comes_back_from_it_or_window_edit_panels() {
    let mut h = folded("eboda");
    header_menu(&mut h, "light", "sectionMenu:show:curve");
    assert!(!has(&h, "section:curve"), "hidden from Basic's header menu");
    assert!(!edit_panels(&mut h).contains(&"curve".to_string()));
    assert!(h.app.ui.hidden_panels.contains(&PanelId::Curve));

    header_menu(&mut h, "detail", "sectionMenu:show:curve");
    assert!(has(&h, "section:curve"), "shown again from another header's menu");

    // Basic hidden: the profile rows it heads stay, above the sections
    exec(&mut h, "section.light", json!({}));
    assert!(has(&h, "button:treatment-bw"), "the profile rows, in Basic");
    header_menu(&mut h, "detail", "sectionMenu:show:light");
    assert!(!has(&h, "section:light"));
    assert!(has(&h, "button:treatment-bw"), "Basic hidden, the profile rows head the panel");
    header_menu(&mut h, "detail", "sectionMenu:show:light");
    exec(&mut h, "section.light", json!({}));

    header_menu(&mut h, "curve", "sectionMenu:show:curve");
    assert!(!has(&h, "section:curve"), "a section hides itself from its own menu too");
    let entry = window_items(&h.app, "Edit Panels").into_iter().find(|(id, ..)| id == "section.curve").expect("Tone Curve's entry");
    assert_eq!(entry.2, Some(false), "a hidden section's entry is not checked");
    exec(&mut h, &entry.0, json!({}));
    assert!(has(&h, "section:curve"), "its Window ▸ Edit Panels entry brings it back");
    assert!(h.app.ui.section_open("curve"), "open");
    assert_eq!(marks_shown(&h), ["curve"]);
}

#[test]
fn window_edit_panels_takes_in_the_edit_sections_in_develop_only() {
    let mut h = develop(session(), "eboda", false);
    assert!(!submenus(&h.app, "Window").iter().any(|s| s == "Edit Sections"), "Window ▸ Edit Sections is gone");
    let items = window_items(&h.app, "Edit Panels");
    let ids: Vec<&str> = items.iter().map(|(id, ..)| id.as_str()).collect();
    for tool in ["panel.edit", "panel.profiles", "view.soloSections", "mask.solo"] {
        assert!(ids.contains(&tool), "{tool} stays in Edit Panels: {ids:?}");
    }
    for (id, key) in [
        ("section.light", "Cmd+1"),
        ("section.curve", "Cmd+2"),
        ("section.mixer", "Cmd+3"),
        ("section.grading", "Cmd+4"),
        ("section.detail", "Cmd+5"),
        ("section.optics", "Cmd+6"),
        ("section.geometry", "Cmd+7"),
        ("section.effects", "Cmd+8"),
        ("section.calibration", "Cmd+9"),
    ] {
        let found = items.iter().find(|(i, ..)| i == id).unwrap_or_else(|| panic!("{id} in Edit Panels: {ids:?}"));
        assert_eq!(found.1.as_deref(), Some(key), "{id} keeps its shortcut");
    }
    for id in ["section.levels", "section.toneEq", "section.retouch", "section.lensBlur", "section.pluginFilters"] {
        assert!(ids.contains(&id), "{id} in Edit Panels: {ids:?}");
    }
    assert_eq!(items.iter().find(|(i, ..)| i == "section.light").and_then(|i| i.2), Some(true), "Basic is open: checked");
    // the entries follow the panels' order
    exec(&mut h, "panel.order", json!({"order": ["detail", "light"]}));
    let sections_listed: Vec<String> =
        window_items(&h.app, "Edit Panels").into_iter().map(|(id, ..)| id).filter(|id| id.starts_with("section.")).collect();
    assert_eq!(sections_listed.first().map(String::as_str), Some("section.detail"), "{sections_listed:?}");

    exec(&mut h, "module.library", json!({}));
    assert!(!submenus(&h.app, "Window").iter().any(|s| s == "Edit Sections"));
    let library: Vec<String> = window_items(&h.app, "Edit Panels").into_iter().map(|(id, ..)| id).collect();
    assert!(!library.iter().any(|id| id.starts_with("section.")), "Library lists no Edit sections: {library:?}");
    assert!(library.iter().any(|id| id == "panel.edit"), "{library:?}");
}

#[test]
fn library_keeps_its_panels_and_window_menu() {
    let mut h = develop(session(), "eboda", false);
    exec(&mut h, "panel.show", json!({"panel": "detail", "visible": false}));
    exec(&mut h, "module.library", json!({}));
    let state = exec(&mut h, "panel.state", json!({}));
    let right: Vec<&str> = state["rightGroup"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let library: Vec<String> = crate::module::LIBRARY_RIGHT.iter().map(|p| p.key()).collect();
    assert_eq!(right, library, "Library's right column is its own panels");
    let subs = submenus(&h.app, "Window");
    for s in ["Panels", "Edit Panels", "Sidebar Sections"] {
        assert!(subs.iter().any(|x| x == s), "Window ▸ {s} in Library: {subs:?}");
    }
    assert!(!window_items(&h.app, "Sidebar Sections").is_empty());
    let ids = |label: &str| -> Vec<String> { window_items(&h.app, label).into_iter().map(|(id, ..)| id).collect() };
    // Edit Panels as before, with Edit Sections' two Solo entries; no section entry outside Develop
    assert_eq!(ids("Edit Panels"), ["panel.edit", "panel.profiles", "panel.redeye", "view.soloSections", "mask.solo"]);
    let panels = [
        "view.leftPanel",
        "view.photoCounts",
        "panel.bottom",
        "view.navigator",
        "view.histogram",
        "view.histogram.mode",
        "view.histogram.scale",
        "view.histogram.float",
        "ui.dock.reset",
        "view.rightPanel",
        "panel.collapseRight",
        "panel.top",
        "panel.left",
        "panel.right",
        "panel.sides",
        "panel.all",
        "panel.solo",
        "view.modernLayout",
        "view.compactLayout",
    ];
    assert_eq!(ids("Panels"), panels, "Window ▸ Panels in Library is unchanged");
}

#[test]
fn the_section_command_and_the_header_fold_the_same_panel() {
    let mut h = folded("eboda");
    exec(&mut h, "section.curve", json!({}));
    assert!(crate::panels::classic::is_open(&h.app, PanelId::Curve), "the command unfolds the panel");
    assert_eq!(marks_shown(&h), ["curve"], "and the header shows it open");
    click(&mut h, "section:curve");
    assert!(!h.app.ui.section_open("curve") && !crate::panels::classic::is_open(&h.app, PanelId::Curve), "the header folds it");
    assert_eq!(crate::menubar::checked(&h.app, "section.curve"), None);
    let entry = window_items(&h.app, "Edit Panels").into_iter().find(|(id, ..)| id == "section.curve").unwrap();
    assert_eq!(entry.2, Some(false), "the command's entry sees it folded");

    // the panel store's own fold is the section's
    crate::panels::classic::set_open(&mut h.app, PanelId::Detail, true);
    h.step();
    h.step();
    assert!(h.app.ui.section_open("detail"));
    assert_eq!(marks_shown(&h), ["detail"]);

    // solo, from the command and from Solo Mode
    exec(&mut h, "section.mixer", json!({"solo": true}));
    assert_eq!(marks_shown(&h), ["mixer"]);
    assert!(!crate::panels::classic::is_open(&h.app, PanelId::Detail));
    exec(&mut h, "section.detail", json!({}));
    assert_eq!(marks_shown(&h), ["mixer", "detail"], "two open side by side");
    exec(&mut h, "panel.solo", json!({"on": true}));
    assert_eq!(marks_shown(&h), ["detail"], "the panels' Solo Mode keeps the section opened last");
    assert_eq!(exec(&mut h, "view.soloSections", json!({"on": true})), json!({"soloSections": true}), "one Solo Mode");
    click(&mut h, "section:effects");
    assert_eq!(marks_shown(&h), ["effects"], "in Solo Mode a header opens its section alone");
    exec(&mut h, "panel.solo", json!({"on": false}));
    assert!(!h.app.ui.single_panel);
}

#[test]
fn hiding_a_section_panel_keeps_its_edits_and_switching_it_off_keeps_the_panel() {
    let mut h = develop(session(), "eboda", false);
    exec(&mut h, "develop.set", json!({"values": {"detail.sharpenAmount": 80}}));
    let d = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap();
    exec(&mut h, "panel.show", json!({"panel": "detail", "visible": false}));
    assert!(!has(&h, "section:detail"));
    assert!(d(&h).section_enabled("detail"), "hiding the panel leaves its edits on");
    assert!((d(&h).detail.sharpen_amount - 80.0).abs() < 1e-3);

    exec(&mut h, "panel.show", json!({"panel": "detail", "visible": true}));
    exec(&mut h, "develop.sectionEnabled", json!({"section": "detail", "enabled": false}));
    assert!(!d(&h).section_enabled("detail"));
    assert!(has(&h, "section:detail"), "switched off, the section's panel stays");
    assert!(edit_panels(&mut h).contains(&"detail".to_string()));
}

#[test]
fn a_tool_and_back_keeps_the_histogram_the_tool_row_and_the_stack_as_arranged() {
    let mut h = folded("eboda");
    exec(&mut h, "panel.order", json!({"order": ["effects", "light"]}));
    exec(&mut h, "panel.show", json!({"panel": "curve", "visible": false}));
    let before = sections(&h);
    assert_eq!(before.first().map(String::as_str), Some("effects"));
    assert!(has(&h, "histogram"));
    for (tool, panel) in [("panel.crop", "crop"), ("panel.remove", "remove"), ("panel.masking", "masking"), ("panel.redeye", "redEye")] {
        exec(&mut h, tool, json!({}));
        assert_eq!(serde_json::to_value(h.app.ui.right).unwrap(), json!(panel), "{tool}");
        let stack: Vec<String> = sections(&h).into_iter().filter(|k| PanelId::parse(k).is_some_and(PanelId::is_edit_section)).collect();
        assert!(stack.is_empty(), "{tool}: the tool's panel, not the stack: {stack:?}");
        assert!(has(&h, "histogram"), "{tool}: the histogram stays pinned");
        exec(&mut h, "tool.none", json!({}));
        if h.app.ui.right != crate::state::RightPanel::Edit {
            exec(&mut h, "panel.edit", json!({}));
        }
        assert_eq!(sections(&h), before, "back from {tool}: the stack as it was arranged");
    }
}

#[test]
fn the_window_menu_offers_the_sections_that_apply_to_the_photo_and_the_mode() {
    let mut h = develop(session(), "eboda", false);
    let listed = |h: &Headless| -> Vec<String> { window_items(&h.app, "Edit Panels").into_iter().map(|(id, ..)| id).collect() };
    let l = listed(&h);
    assert!(!l.iter().any(|i| i == "section.primaries" || i == "section.hsl" || i == "section.custom"), "eboda: {l:?}");
    exec(&mut h, "view.gradingMode", json!({"mode": "witchcraft"}));
    let l = listed(&h);
    assert!(l.iter().any(|i| i == "section.primaries") && l.iter().any(|i| i == "section.hsl"), "witchcraft: {l:?}");
    exec(&mut h, "develop.quickSet", json!({"treatment": "bw"}));
    let l = listed(&h);
    assert!(l.iter().any(|i| i == "section.primaries") && !l.iter().any(|i| i == "section.hsl"), "black and white: {l:?}");
    exec(&mut h, "view.toolProfileEdit", json!({"op": "new", "name": "Mine"}));
    exec(&mut h, "view.toolProfileEdit", json!({"op": "custom", "items": ["vignette.amount"]}));
    assert!(listed(&h).iter().any(|i| i == "section.custom"), "custom sliders: Custom is offered");
    // a group the tool profile hides is offered by neither menu
    exec(&mut h, "view.toolProfileEdit", json!({"op": "group", "group": "detail", "on": false}));
    assert!(!listed(&h).iter().any(|i| i == "section.detail"), "a profile without Detail: not in Window ▸ Edit Panels");
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "section:light", "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(has(&h, "sectionMenu:show:effects") && !has(&h, "sectionMenu:show:detail"), "nor in a header's menu");
    // a hidden Primaries panel in Witchcraft is not drawn
    exec(&mut h, "panel.show", json!({"panel": "primaries", "visible": false}));
    assert!(!sections(&h).iter().any(|k| k == "primaries"));
}

#[test]
fn the_modern_layouts_dock_ignores_how_the_edit_stack_is_arranged() {
    use crate::modern_dock::Group;
    let mut h = modern("eboda");
    exec(&mut h, "panel.show", json!({"panel": "detail", "visible": false}));
    exec(&mut h, "panel.order", json!({"order": ["effects", "light"]}));
    h.app.ui.only_sections_open(&[]);
    assert_eq!(crate::tests_edit_sections::card(&mut h, Group::Detail, "detail"), ["detail"], "a hidden panel's card still shows it");
    assert_eq!(crate::tests_edit_sections::card(&mut h, Group::Light, "light"), ["light"], "a folded section's card too");
    assert!(!has(&h, "section:effects"), "no Edit stack in the Modern layout");
}

#[test]
fn folds_saved_before_the_sections_were_panels_carry_over() {
    // an older file: the open sections listed, no panel folds
    let old = json!({"openSections": ["curve", "detail"]});
    let ui = serde_json::from_value::<crate::UiState>(old).unwrap().sanitized();
    for (id, open) in [("curve", true), ("detail", true), ("light", false), ("primaries", false), ("mixer", false)] {
        assert_eq!(ui.section_open(id), open, "{id}");
    }
    assert_eq!(ui.last_opened_section(), Some("detail"));
    // saved again and read back: no second carry-over
    let again = serde_json::from_str::<crate::UiState>(&serde_json::to_string(&ui).unwrap()).unwrap().sanitized();
    assert!(again.section_open("curve") && !again.section_open("light"));

    let fresh = serde_json::from_value::<crate::UiState>(json!({})).unwrap().sanitized();
    for p in DEVELOP_EDIT {
        let id = p.key();
        assert_eq!(fresh.section_open(&id), id == "light" || id == "primaries", "{id} with nothing saved");
    }
}

#[test]
fn a_control_surface_follows_the_section_opened_last() {
    let mut h = folded("eboda");
    exec(&mut h, "section.mixer", json!({}));
    exec(&mut h, "section.grading", json!({}));
    assert_eq!(crate::surface::context_key(&h.app), "develop.grading", "the surface is given the section opened last");
    click(&mut h, "section:grading");
    assert_eq!(crate::surface::context_key(&h.app), "develop.mixer", "folded, the one before it");
    crate::panels::classic::set_open(&mut h.app, PanelId::Detail, true);
    assert_eq!(crate::surface::context_key(&h.app), "develop.detail", "opened through the panel store");
    exec(&mut h, "panel.show", json!({"panel": "detail", "visible": false}));
    assert_eq!(crate::surface::context_key(&h.app), "develop.mixer", "a hidden section's panel is not followed");
}

#[test]
fn solo_mode_keeps_the_last_opened_section_on_screen_not_a_hidden_one() {
    let mut h = folded("eboda");
    exec(&mut h, "section.mixer", json!({}));
    exec(&mut h, "section.detail", json!({}));
    exec(&mut h, "panel.show", json!({"panel": "detail", "visible": false}));
    exec(&mut h, "panel.solo", json!({"on": true}));
    assert_eq!(marks_shown(&h), ["mixer"], "the section opened last among those shown stays open");
}

#[test]
fn a_script_opens_only_sections_that_exist() {
    let mut h = folded("eboda");
    let r = h.request("ui.set", json!({"openSections": ["detail", "color", "nope"]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert_eq!(marks_shown(&h), ["detail"]);
    let saved = serde_json::to_value(&h.app.ui).unwrap();
    let text = saved.to_string();
    assert!(!text.contains("panel:nope") && !text.contains("panel:color"), "no fold is saved for an id no section has");
}

#[test]
fn a_command_that_opens_a_section_brings_its_hidden_panel_back() {
    let mut h = folded("eboda");
    for p in ["mixer", "curve"] {
        exec(&mut h, "panel.show", json!({"panel": p, "visible": false}));
    }
    h.step();
    assert!(!has(&h, "section:mixer") && !has(&h, "section:curve"));
    exec(&mut h, "view.colorMixer", json!({}));
    h.step();
    h.step();
    assert!(has(&h, "section:mixer") && h.app.ui.section_open("mixer"), "Color Mixer opens its panel, shown again");
    exec(&mut h, "tool.tat", json!({"target": "curve"}));
    h.step();
    h.step();
    assert!(has(&h, "section:curve") && h.app.ui.section_open("curve"), "the curve's targeted adjustment tool too");
    // the older `section.color` folds or unfolds Basic, which holds Color, and saves no fold of its own
    let basic = h.app.ui.section_open("light");
    exec(&mut h, "section.color", json!({}));
    assert_ne!(h.app.ui.section_open("light"), basic, "section.color reaches Basic");
    assert!(!serde_json::to_value(&h.app.ui).unwrap().to_string().contains("panel:color"));
}
