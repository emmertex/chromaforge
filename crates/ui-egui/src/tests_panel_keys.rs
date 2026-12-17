//! Tab, Shift+Tab, F7 and F8 (and the Window ▸ Panels items) show and hide a module's side panels
//! the same way in every module. The panels are read off the widgets each module draws, so
//! a key that only flips state and leaves the column on screen fails here.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::module::ModuleId;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

/// A module and the widget ids of its side panels: `(left, right)`. A module with one panel (Web,
/// Export) has no left one: its panel is the right one, and F7 and F8 both act on it.
const MODULES: [(ModuleId, Option<&str>, &str); 8] = [
    (ModuleId::Library, Some("panel:left_panel"), "panel:right_panel"),
    (ModuleId::Develop, Some("panel:left_panel"), "panel:right_panel"),
    (ModuleId::Map, Some("panel:map:left"), "panel:map:side"),
    (ModuleId::Book, Some("panel:book:left"), "panel:book:right"),
    (ModuleId::Slideshow, Some("panel:slideshow-left"), "panel:slideshow-right"),
    (ModuleId::Print, Some("panel:print:left"), "panel:print:right"),
    (ModuleId::Web, None, "panel:web:settings"),
    (ModuleId::Export, None, "panel:export:settings"),
];

fn demo() -> Headless {
    let mut session = lcc_engine::Session::with_demo();
    session.selection.ids = session.catalog.photos().take(2).map(|p| p.id).collect();
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), [1400.0, 900.0], 1.0);
    h.settle(Duration::from_secs(120));
    // every module starts with its side panels shown (Library's left one is off by default)
    for (m, ..) in MODULES {
        go(&mut h, m);
        let r = h.request("engine.execute", json!({"command": "panel.sides", "params": {"show": true}}), T);
        assert_eq!(r["ok"], true, "{m:?}: {r}");
        h.step();
    }
    go(&mut h, ModuleId::Library);
    h
}

fn go(h: &mut Headless, m: ModuleId) {
    let r = h.request("engine.execute", json!({"command": m.command(), "params": {}}), T);
    assert_eq!(r["ok"], true, "{m:?}: {r}");
    h.step();
    h.step();
}

fn key(h: &mut Headless, name: &str, shift: bool) {
    let r = h.request("ui.key", json!({"key": name, "shift": shift}), T);
    assert_eq!(r["ok"], true, "{name}: {r}");
    h.step();
    h.step();
}

fn command(h: &mut Headless, id: &str) {
    let r = h.request("engine.execute", json!({"command": id, "params": {}}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

/// The right edge as `panel.state` reports it.
fn reported_right(h: &mut Headless) -> bool {
    let r = h.request("engine.execute", json!({"command": "panel.state", "params": {}}), T);
    r["result"]["edges"]["right"].as_bool().unwrap_or_else(|| panic!("panel.state: {r}"))
}

fn drawn(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

/// Which side panels are on screen: `(left, right)`; a module with no left panel reports `false`.
fn sides(h: &Headless, m: &(ModuleId, Option<&str>, &str)) -> (bool, bool) {
    (m.1.is_some_and(|l| drawn(h, l)), drawn(h, m.2))
}

fn start(m: &(ModuleId, Option<&str>, &str)) -> Headless {
    let mut h = demo();
    go(&mut h, m.0);
    assert_eq!(sides(&h, m), (m.1.is_some(), true), "{:?} starts with its side panels shown", m.0);
    h
}

#[test]
fn tab_hides_both_side_panels_and_brings_them_back_in_every_module() {
    for m in &MODULES {
        let mut h = start(m);
        key(&mut h, "Tab", false);
        assert_eq!(sides(&h, m), (false, false), "{:?}: Tab hides the side panels", m.0);
        key(&mut h, "Tab", false);
        assert_eq!(sides(&h, m), (m.1.is_some(), true), "{:?}: Tab shows them again", m.0);
        if m.1.is_some() {
            command(&mut h, "panel.left");
            key(&mut h, "Tab", false);
            assert_eq!(sides(&h, m), (false, false), "{:?}: Tab hides the side still shown", m.0);
        }
    }
}

#[test]
fn f7_and_f8_and_the_window_items_toggle_their_side_in_every_module() {
    for m in &MODULES {
        let mut h = start(m);
        let both = (m.1.is_some(), true);
        let single = m.1.is_none();
        for (name, panel_command, left_side) in [("F7", "panel.left", true), ("F8", "panel.right", false)] {
            let hidden = if single || !left_side { (both.0, false) } else { (false, both.1) };
            let hidden = if single { (false, false) } else { hidden };
            key(&mut h, name, false);
            assert_eq!(sides(&h, m), hidden, "{:?}: {name} hides its side", m.0);
            key(&mut h, name, false);
            assert_eq!(sides(&h, m), both, "{:?}: {name} shows it again", m.0);
            command(&mut h, panel_command);
            assert_eq!(sides(&h, m), hidden, "{:?}: Window > Panels > {panel_command} hides its side", m.0);
            command(&mut h, panel_command);
            assert_eq!(sides(&h, m), both, "{:?}: and shows it again", m.0);
        }
    }
}

#[test]
fn shift_tab_hides_every_panel_of_the_module_and_brings_them_back() {
    for m in &MODULES {
        let mut h = start(m);
        key(&mut h, "Tab", true);
        assert_eq!(sides(&h, m), (false, false), "{:?}: Shift+Tab hides the side panels", m.0);
        assert!(!h.app.ui.module_bar && !h.app.ui.filmstrip, "{:?}: and the top and bottom ones", m.0);
        key(&mut h, "Tab", true);
        assert_eq!(sides(&h, m), (m.1.is_some(), true), "{:?}: Shift+Tab shows the side panels again", m.0);
        assert!(h.app.ui.module_bar && h.app.ui.filmstrip, "{:?}: and the top and bottom ones", m.0);
    }
}

#[test]
fn each_module_keeps_its_own_side_panels() {
    for other in &MODULES[1..] {
        let mut h = demo();
        go(&mut h, other.0);
        key(&mut h, "Tab", false);
        assert_eq!(sides(&h, other), (false, false), "{:?}: hidden", other.0);
        go(&mut h, ModuleId::Library);
        assert_eq!(sides(&h, &MODULES[0]), (true, true), "Library keeps its panels after {:?} hid its own", other.0);
        key(&mut h, "Tab", false);
        go(&mut h, other.0);
        assert_eq!(sides(&h, other), (false, false), "{:?} is still hidden after Library hid and showed its own", other.0);
        go(&mut h, ModuleId::Library);
        key(&mut h, "Tab", false);
        assert_eq!(sides(&h, &MODULES[0]), (true, true), "Library shows again");
    }
}

#[test]
fn f8_in_library_and_develop_moves_the_same_right_edge_as_tab() {
    for m in &MODULES[..2] {
        let mut h = start(m);
        key(&mut h, "F8", false);
        assert!(!reported_right(&mut h), "{:?}: F8 hides the right edge, as panel.state reports it", m.0);
        key(&mut h, "Tab", false);
        assert_eq!(sides(&h, m), (false, false), "{:?}: Tab then hides the left one too", m.0);
        key(&mut h, "Tab", false);
        assert_eq!(sides(&h, m), (true, true), "{:?}: and shows both", m.0);
        assert!(reported_right(&mut h), "{:?}: with the right edge back on", m.0);
    }
}

#[test]
fn the_panel_keys_move_no_keyboard_focus_into_a_field() {
    for m in &MODULES {
        let mut h = start(m);
        for (name, shift) in [("Tab", false), ("Tab", true), ("F7", false), ("F8", false)] {
            h.view.ctx.memory_mut(|mem| {
                if let Some(id) = mem.focused() {
                    mem.surrender_focus(id);
                }
            });
            key(&mut h, name, shift);
            let focused = h.view.ctx.memory(|mem| mem.focused());
            assert!(focused.is_none(), "{:?}: {name} (shift {shift}) left the focus on {focused:?}", m.0);
        }
    }
}

/// F8 in Library and Develop folds the right column through `right_collapsed`: that fold belongs to
/// the module too, so it neither hides another module's right column nor comes back with it.
#[test]
fn a_right_column_folded_by_f8_stays_in_its_module() {
    for lib in &MODULES[..2] {
        for other in &MODULES[2..] {
            let mut h = start(lib);
            key(&mut h, "F8", false);
            assert!(!drawn(&h, lib.2), "{:?}: F8 folded its right column", lib.0);
            go(&mut h, other.0);
            assert_eq!(sides(&h, other), (other.1.is_some(), true), "{:?} keeps its right column after F8 in {:?}", other.0, lib.0);
            go(&mut h, lib.0);
            assert!(!drawn(&h, lib.2), "{:?} is still folded after a visit to {:?}", lib.0, other.0);
            key(&mut h, "F8", false);
            go(&mut h, other.0);
            key(&mut h, "F8", false);
            go(&mut h, lib.0);
            assert!(drawn(&h, lib.2), "{:?} keeps its right column when {:?} hides its own", lib.0, other.0);
        }
    }
}

/// In Web and Export (one panel) Tab acts on what F7 and F8 left: after either hid the panel, Tab shows
/// it, however the unused left flag stands.
#[test]
fn tab_after_f7_or_f8_shows_the_one_panel_of_web_and_export() {
    for m in &MODULES[6..] {
        for name in ["F7", "F8"] {
            let mut h = start(m);
            h.app.ui.left_panel = true;
            key(&mut h, name, false);
            assert!(!drawn(&h, m.2), "{:?}: {name} hid the panel", m.0);
            key(&mut h, "Tab", false);
            assert!(drawn(&h, m.2), "{:?}: Tab shows it after {name}, not a second Tab", m.0);
        }
    }
}

/// The key table lists the four panel keys in every module, and each acts in every module (above).
#[test]
fn the_keymap_lists_the_panel_keys_in_every_module() {
    for (m, ..) in MODULES {
        for id in ["panel.sides", "panel.all", "panel.left", "panel.right"] {
            assert!(crate::panels::keymap::in_module(m, id), "{m:?}: {id} is listed");
        }
    }
}
