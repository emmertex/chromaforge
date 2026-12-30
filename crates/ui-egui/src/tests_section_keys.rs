//! ⌘1–⌘9 go by position: the nth drawn section of the right column of the module on screen folds or unfolds.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::menubar::MenuNode;
use crate::module::{LIBRARY_RIGHT, ModuleId, PanelId, numbered_sections};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The modules besides Library and Develop with a right column of panels.
const OTHERS: [ModuleId; 5] = [ModuleId::Map, ModuleId::Book, ModuleId::Print, ModuleId::Slideshow, ModuleId::Web];

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    h.step();
    r["result"].clone()
}

fn demo() -> Headless {
    let mut session = lcc_engine::Session::with_demo();
    session.selection.ids = session.catalog.photos().take(2).map(|p| p.id).collect();
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), [1400.0, 900.0], 1.0);
    h.settle(SETTLE);
    go(&mut h, ModuleId::Library);
    h
}

fn go(h: &mut Headless, m: ModuleId) {
    exec(h, m.command(), json!({}));
    if m == ModuleId::Develop {
        exec(h, "panel.edit", json!({}));
        if h.app.ui.right != crate::state::RightPanel::Edit {
            exec(h, "panel.edit", json!({}));
        }
    }
}

fn press(h: &mut Headless, n: usize, alt: bool) {
    let r = h.request("ui.key", json!({"key": n.to_string(), "cmd": true, "alt": alt}), T);
    assert_eq!(r["ok"], true, "{n}: {r}");
    h.step();
    h.step();
}

fn open(h: &Headless, p: PanelId) -> bool {
    crate::panels::classic::is_open(&h.app, p)
}

fn keys(h: &Headless) -> Vec<String> {
    numbered_sections(&h.app).into_iter().map(|p| p.key()).collect()
}

/// Every panel of the app and whether it is unfolded: what a key may change one entry of.
fn folds(h: &Headless) -> Vec<(String, bool)> {
    crate::module::groups().iter().flat_map(|g| g.members.iter()).map(|p| (p.key(), open(h, *p))).collect()
}

/// Every number key of the module on screen folds and unfolds its own section and nothing else.
fn each_key_toggles_its_section(h: &mut Headless, m: ModuleId) {
    let sections = numbered_sections(&h.app);
    assert!(!sections.is_empty(), "{m:?} has sections");
    for n in 1..=9 {
        let before = folds(h);
        press(h, n, false);
        let changed: Vec<String> = before.iter().zip(folds(h)).filter(|(a, b)| a.1 != b.1).map(|(a, _)| a.0.clone()).collect();
        let want: Vec<String> = sections.get(n - 1).map(|p| p.key()).into_iter().collect();
        assert_eq!(changed, want, "{m:?}: Cmd+{n} changes the section at that position only");
        assert_eq!(h.app.ui.module, m, "Cmd+{n} stays in {m:?}");
        press(h, n, false);
        assert_eq!(folds(h), before, "{m:?}: Cmd+{n} again puts it back");
    }
}

#[test]
fn each_number_key_folds_and_unfolds_its_section_in_library_and_develop() {
    let mut h = demo();
    for m in [ModuleId::Library, ModuleId::Develop] {
        go(&mut h, m);
        each_key_toggles_its_section(&mut h, m);
    }
}

#[test]
fn each_number_key_folds_and_unfolds_its_section_in_the_other_modules() {
    let mut h = demo();
    for m in OTHERS {
        go(&mut h, m);
        each_key_toggles_its_section(&mut h, m);
    }
}

#[test]
fn export_has_no_numbered_sections_and_its_number_keys_change_nothing() {
    let mut h = demo();
    go(&mut h, ModuleId::Export);
    assert!(keys(&h).is_empty(), "{:?}", keys(&h));
    let before = folds(&h);
    for n in 1..=9 {
        press(&mut h, n, false);
    }
    assert_eq!(folds(&h), before);
    assert_eq!(h.app.ui.module, ModuleId::Export);
}

#[test]
fn a_number_key_brings_a_hidden_column_back_with_its_section_open() {
    let mut h = demo();
    for m in [ModuleId::Library, ModuleId::Develop].into_iter().chain(OTHERS) {
        go(&mut h, m);
        let first = numbered_sections(&h.app)[0];
        assert!(
            open(&h, first) || {
                press(&mut h, 1, false);
                open(&h, first)
            }
        );
        exec(&mut h, "panel.right", json!({}));
        assert!(!crate::module::edge_visible(&h.app, crate::module::Edge::Right), "{m:?}: the column is hidden");
        press(&mut h, 1, false);
        assert!(crate::module::edge_visible(&h.app, crate::module::Edge::Right), "{m:?}: and comes back");
        assert!(open(&h, first), "{m:?}: with the section open, not folded");
    }
}

#[test]
fn hidden_and_undrawn_sections_take_no_number() {
    let mut h = demo();
    let library: Vec<String> = LIBRARY_RIGHT.iter().map(|p| p.key()).collect();
    assert_eq!(keys(&h), library);
    exec(&mut h, "panel.show", json!({"panel": "keywording", "visible": false}));
    assert_eq!(keys(&h), ["quickDevelop", "keywordList", "metadata"], "the numbers close up");

    go(&mut h, ModuleId::Develop);
    assert_eq!(keys(&h)[..4], ["light", "primaries", "hsl", "levels"], "Custom isn't drawn without custom sliders");
    exec(&mut h, "panel.show", json!({"panel": "primaries", "visible": false}));
    assert_eq!(keys(&h)[..3], ["light", "hsl", "levels"]);
    // Eboda draws neither Primaries nor HSL Curves
    exec(&mut h, "view.gradingMode", json!({"mode": "eboda"}));
    assert_eq!(keys(&h)[..2], ["light", "levels"]);
}

#[test]
fn a_moved_section_takes_the_key_of_its_new_place() {
    let mut h = demo();
    exec(&mut h, "panel.order", json!({"group": "library.right", "order": ["metadata", "quickDevelop", "keywording", "keywordList"]}));
    let was = open(&h, PanelId::Metadata);
    press(&mut h, 1, false);
    assert_ne!(open(&h, PanelId::Metadata), was, "Metadata is first now");

    go(&mut h, ModuleId::Develop);
    exec(&mut h, "panel.order", json!({"group": "develop.edit", "order": ["detail", "light"]}));
    let was = open(&h, PanelId::Detail);
    press(&mut h, 1, false);
    assert_ne!(open(&h, PanelId::Detail), was, "Detail is first now");
}

#[test]
fn hsl_curves_keeps_its_number_on_a_black_and_white_photo() {
    let mut h = demo();
    let ids: Vec<_> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    exec(&mut h, "library.select", json!({"ids": [ids[1]]}));
    exec(&mut h, "develop.quickSet", json!({"treatment": "bw"}));
    go(&mut h, ModuleId::Develop);
    let on_bw = keys(&h);
    assert_eq!(on_bw[2], "hsl", "{on_bw:?}");
    let before = folds(&h);
    press(&mut h, 3, false);
    assert_eq!(folds(&h), before, "the key folds nothing");
    assert!(h.app.ui.status.contains("HSL Curves"), "and says why: {}", h.app.ui.status);
    let levels = open(&h, PanelId::Levels);
    press(&mut h, 4, false);
    assert_ne!(open(&h, PanelId::Levels), levels, "Levels is still fourth");

    exec(&mut h, "library.select", json!({"ids": [ids[0]]}));
    assert_eq!(keys(&h), on_bw, "the same keys on a colour photo");
}

#[test]
fn command_alt_number_still_switches_module_from_every_module() {
    let mut h = demo();
    for m in ModuleId::ALL {
        go(&mut h, m);
        let (n, to) = if m == ModuleId::Library { (2, ModuleId::Develop) } else { (1, ModuleId::Library) };
        press(&mut h, n, true);
        assert_eq!(h.app.ui.module, to, "Cmd+Alt+{n} from {m:?}");
    }
}

#[test]
fn a_number_key_with_a_tool_open_returns_to_the_edit_panel() {
    let mut h = demo();
    go(&mut h, ModuleId::Develop);
    exec(&mut h, "panel.crop", json!({}));
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Crop);
    press(&mut h, 4, false);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Edit);
    assert!(open(&h, PanelId::Levels), "with the fourth section open");
}

#[test]
fn the_named_section_commands_have_no_key_but_keep_one_the_user_saved() {
    for (id, _, key, _) in crate::menus::ui_commands().filter(|c| c.0.starts_with("section.")) {
        assert_eq!(*key, None, "{id}");
    }
    let mut h = demo();
    go(&mut h, ModuleId::Develop);
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "section.detail", Some("Cmd+5")).expect("the user's own key");
    let was = open(&h, PanelId::Detail);
    press(&mut h, 5, false);
    assert_ne!(open(&h, PanelId::Detail), was, "the saved key still folds Detail");
    // the position's key can be moved like any other
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "view.section1", Some("Cmd+Shift+9")).expect("rebound");
    let basic = open(&h, PanelId::Light);
    press(&mut h, 1, false);
    assert_eq!(open(&h, PanelId::Light), basic, "Cmd+1 is free now");
    let r = h.request("ui.key", json!({"key": "9", "cmd": true, "shift": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_ne!(open(&h, PanelId::Light), basic, "and the new key folds the first section");
}

/// `(params or id, shortcut)` of Window ▸ `label`'s items.
fn window_keys(app: &LccApp, label: &str) -> Vec<(String, Option<String>)> {
    let bar = crate::menubar::menu_bar(app);
    let window = &bar.iter().find(|(t, _)| t == "Window").expect("the Window menu").1;
    let children = window.iter().find_map(|n| match n {
        MenuNode::Submenu { label: l, children } if l == label => Some(children.clone()),
        _ => None,
    });
    children
        .unwrap_or_default()
        .into_iter()
        .filter_map(|n| match n {
            MenuNode::Item { id, params, shortcut, .. } => Some((params["panel"].as_str().map_or(id, str::to_string), shortcut)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_window_menu_shows_each_sections_current_key() {
    let mut h = demo();
    go(&mut h, ModuleId::Develop);
    exec(&mut h, "view.gradingMode", json!({"mode": "eboda"}));
    exec(&mut h, "panel.order", json!({"group": "develop.edit", "order": ["detail", "light"]}));
    let items = window_keys(&h.app, "Right Panels");
    let key = |id: &str| items.iter().find(|(i, _)| i == id).and_then(|(_, k)| k.clone());
    assert_eq!(key("detail").as_deref(), Some("Cmd+1"), "{items:?}");
    assert_eq!(key("light").as_deref(), Some("Cmd+2"), "{items:?}");
    assert_eq!(key("calibration"), None, "past the ninth: {items:?}");

    go(&mut h, ModuleId::Map);
    let first = keys(&h)[0].clone();
    let items = window_keys(&h.app, "Right Panels");
    let shortcut = items.iter().find(|(i, _)| *i == first).and_then(|(_, k)| k.clone());
    assert_eq!(shortcut.as_deref(), Some("Cmd+1"), "{items:?}");
}

/// The macOS menu bar runs any accelerator it is given: a position's key shown beside a row must stay with `view.section<n>`.
#[test]
fn the_native_menu_takes_no_accelerator_for_a_sections_position_key() {
    let mut h = demo();
    for (m, submenu) in [(ModuleId::Develop, "Right Panels"), (ModuleId::Map, "Right Panels")] {
        go(&mut h, m);
        let bar = crate::menubar::menu_bar(&h.app);
        let window = &bar.iter().find(|(t, _)| t == "Window").expect("the Window menu").1;
        let rows = window
            .iter()
            .find_map(|n| match n {
                MenuNode::Submenu { label, children } if label == submenu => Some(children.clone()),
                _ => None,
            })
            .expect("the submenu");
        let mut hinted = 0;
        for n in rows {
            let MenuNode::Item { id, params, label, shortcut: Some(sc), .. } = n else { continue };
            if id != "panel.show" {
                continue;
            }
            let (text, accelerator) = crate::menubar::native_item_presentation(&h.app.ui.settings.keymap, &id, &params, &label, Some(&sc));
            assert_eq!(accelerator, None, "{m:?}: {id} {params} would take {sc}");
            assert!(text.ends_with(')'), "{m:?}: and still shows it: {text}");
            hinted += 1;
        }
        assert!(hinted > 0, "{m:?} shows section keys");
    }
    // a key the user gave a section by name folds it, and the row shows or hides it: the menu must not take it either
    go(&mut h, ModuleId::Develop);
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "section.detail", Some("Cmd+5")).expect("the user's own key");
    let (_, own) =
        crate::menubar::native_item_presentation(&h.app.ui.settings.keymap, "panel.show", &json!({"panel": "detail"}), "Detail", Some("Cmd+5"));
    assert_eq!(own, None);
}

#[test]
fn each_modules_numbers_are_its_drawn_right_panels_in_order() {
    use crate::module::{BOOK_RIGHT, MAP_RIGHT, PRINT_RIGHT, SLIDESHOW_RIGHT, WEB_RIGHT};
    let mut h = demo();
    // Map's Search Results exist after a search; Print draws Layout or Cells by its layout style, never both
    for (m, declared, undrawn) in [
        (ModuleId::Map, MAP_RIGHT, Some(PanelId::MapResults)),
        (ModuleId::Book, BOOK_RIGHT, None),
        (ModuleId::Print, PRINT_RIGHT, Some(PanelId::PrintCells)),
        (ModuleId::Slideshow, SLIDESHOW_RIGHT, None),
        (ModuleId::Web, WEB_RIGHT, None),
    ] {
        go(&mut h, m);
        let want: Vec<String> = declared.iter().filter(|p| Some(**p) != undrawn).map(|p| p.key()).collect();
        assert_eq!(keys(&h), want, "{m:?}");
    }
}
