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

// ---- the Import tab: its own columns, though it shares Library's module

const IMPORT: (&str, &str) = ("panel:importSources", "panel:importSettings");

fn import_sides(h: &Headless) -> (bool, bool) {
    (drawn(h, IMPORT.0), drawn(h, IMPORT.1))
}

fn to_import(h: &mut Headless) {
    command(h, "view.importTab");
    assert!(crate::import_tab::showing(&h.app), "the Import tab is on show");
}

/// Library with its side panels shown, then the Import tab.
fn importing(size: [f32; 2]) -> Headless {
    let mut h = demo();
    h.app.ui.settings.import_as_tab = true;
    h.size = size.into();
    h.step();
    to_import(&mut h);
    h
}

fn cmd_opt(h: &mut Headless, name: &str) {
    let r = h.request("ui.key", json!({"key": name, "cmd": true, "alt": true}), T);
    assert_eq!(r["ok"], true, "{name}: {r}");
    h.step();
    h.step();
}

#[test]
fn the_library_key_leaves_the_import_tab_for_the_grid() {
    let mut h = importing([1400.0, 900.0]);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    cmd_opt(&mut h, "1");
    assert!(!crate::import_tab::showing(&h.app), "the Import tab is gone");
    assert_eq!((h.app.ui.module, h.app.ui.view), (ModuleId::Library, crate::state::ViewMode::PhotoGrid));
    assert!(!drawn(&h, "panel:importTab") && drawn(&h, "panel:left_panel"), "Library is drawn");
}

/// The key opens Library as a click on it in the module bar does: in the grid or the loupe, with a folder browsed or not.
#[test]
fn the_library_key_opens_the_view_the_module_bar_opens() {
    let dir = lcc_testkit::TempDir::new("lc-ui-panelkeys-browse");
    std::fs::create_dir_all(&dir).unwrap();
    let o = lcc_engine::export::ExportOptions { format: lcc_engine::export::ExportFormat::Png, ..Default::default() };
    let img = lcc_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 40, 255]);
    std::fs::write(dir.join("a.png"), lcc_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    for view in [crate::state::ViewMode::PhotoGrid, crate::state::ViewMode::Detail] {
        for browse in [false, true] {
            let after = |by_key: bool| {
                let mut h = importing([1400.0, 900.0]);
                if browse {
                    let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": dir.to_string_lossy()}}), T);
                    assert_eq!(r["ok"], true, "{r}");
                    h.settle(T);
                    assert_eq!(h.app.session.source, lcc_engine::LibrarySource::Folder);
                }
                h.app.ui.view = view;
                h.step();
                if by_key {
                    cmd_opt(&mut h, "1");
                } else {
                    let at = h.app.widgets.iter().find(|(w, _)| w == "module:library").map(|(_, r)| r.center()).expect("Library in the module bar");
                    assert_eq!(h.request("ui.click", json!({"x": at.x, "y": at.y}), T)["ok"], true);
                }
                h.settle(T);
                assert!(!crate::import_tab::showing(&h.app), "Import is left ({view:?}, browse {browse}, key {by_key})");
                assert_ne!(h.app.session.source, lcc_engine::LibrarySource::Folder, "the library's photos, not the folder's");
                (h.app.ui.module, h.app.ui.view, h.app.session.source)
            };
            let (key, click) = (after(true), after(false));
            assert_eq!(key, click, "{view:?}, browse {browse}");
            assert_eq!((key.0, key.1), (ModuleId::Library, view));
        }
    }
}

/// Modern has no top bar over Import to bring a hidden column back with, so both always show there.
#[test]
fn import_columns_hidden_in_another_layout_show_in_modern() {
    let mut h = importing([1400.0, 900.0]);
    key(&mut h, "Tab", false);
    assert_eq!(import_sides(&h), (false, false));
    h.app.ui.modern.enabled = true;
    h.settle(T);
    assert!(crate::import_tab::showing(&h.app));
    assert_eq!(import_sides(&h), (true, true), "both columns show in Modern");
    h.app.ui.screen_mode = crate::module::ScreenMode::FullScreenHidePanels;
    h.settle(T);
    assert_eq!(import_sides(&h), (true, true), "whatever the screen mode");
}

#[test]
fn the_develop_key_leaves_the_import_tab_for_develop() {
    let mut h = importing([1400.0, 900.0]);
    cmd_opt(&mut h, "2");
    assert!(!crate::import_tab::showing(&h.app), "the Import tab is gone");
    assert_eq!(h.app.ui.module, ModuleId::Develop);
    assert!(!drawn(&h, "panel:importTab"));
}

#[test]
fn the_panel_keys_and_items_hide_the_import_tabs_own_columns() {
    let mut h = importing([1400.0, 900.0]);
    assert_eq!(import_sides(&h), (true, true), "both columns show at first");
    let photos = |h: &Headless| h.app.widgets.iter().find(|(w, _)| w == "importBar").map(|(_, r)| r.width()).expect("the import bar");
    let narrow = photos(&h);
    for (name, item, hidden) in [
        ("F7", "panel.left", (false, true)),
        ("F7", "view.leftPanel", (false, true)),
        ("F8", "panel.right", (true, false)),
        ("F8", "view.rightPanel", (true, false)),
        ("F8", "panel.collapseRight", (true, false)),
        ("Tab", "panel.sides", (false, false)),
    ] {
        key(&mut h, name, false);
        assert_eq!(import_sides(&h), hidden, "{name} hides its side");
        assert!(photos(&h) > narrow + 100.0, "{name}: the photos take the room");
        key(&mut h, name, false);
        assert_eq!(import_sides(&h), (true, true), "{name} shows it again");
        command(&mut h, item);
        assert_eq!(import_sides(&h), hidden, "{item} hides its side");
        assert_eq!(reported_right(&mut h), hidden.1, "{item}: panel.state reports the right column");
        command(&mut h, item);
        assert_eq!(import_sides(&h), (true, true), "{item} shows it again");
    }
}

#[test]
fn shift_tab_hides_the_import_tabs_columns_with_the_module_bar() {
    let mut h = importing([1400.0, 900.0]);
    key(&mut h, "Tab", true);
    assert_eq!(import_sides(&h), (false, false), "Shift+Tab hides the columns");
    assert!(!drawn(&h, "module:import"), "and the module bar");
    key(&mut h, "Tab", true);
    assert_eq!(import_sides(&h), (true, true), "Shift+Tab shows them again");
    assert!(drawn(&h, "module:import"), "and the module bar");
}

#[test]
fn the_import_tab_and_the_modules_keep_their_own_columns() {
    for (name, hidden) in [("F7", (false, true)), ("F8", (true, false)), ("Tab", (false, false))] {
        let mut h = importing([1400.0, 900.0]);
        key(&mut h, name, false);
        assert_eq!(import_sides(&h), hidden, "{name}");
        for m in &MODULES {
            go(&mut h, m.0);
            assert_eq!(sides(&h, m), (m.1.is_some(), true), "{:?} keeps its panels after {name} in Import", m.0);
            to_import(&mut h);
            assert_eq!(import_sides(&h), hidden, "{name}: Import's columns are as it left them after {:?}", m.0);
        }
        command(&mut h, "view.libraryTab");
        key(&mut h, "Tab", false);
        assert_eq!(sides(&h, &MODULES[0]), (false, false), "Library hides its own");
        to_import(&mut h);
        assert_eq!(import_sides(&h), hidden, "{name}: and Import's stay");
        // a restart
        let saved = serde_json::to_string(&h.app.ui).unwrap();
        let mut again = importing([1400.0, 900.0]);
        again.app.ui = serde_json::from_str::<crate::state::UiState>(&saved).unwrap().sanitized();
        again.app.ui.settings.import_as_tab = true;
        command(&mut again, "view.libraryTab");
        to_import(&mut again);
        assert_eq!(import_sides(&again), hidden, "{name}: after a restart");
    }
}

/// ⌘1 to ⌘9 fold Library's sections, which the Import tab has none of.
#[test]
fn the_section_keys_do_nothing_in_the_import_tab() {
    let mut h = importing([1400.0, 900.0]);
    key(&mut h, "F8", false);
    let before = serde_json::to_value(&h.app.ui).unwrap();
    command(&mut h, "view.section1");
    assert_eq!(import_sides(&h), (true, false), "the hidden settings column stays hidden");
    assert_eq!(serde_json::to_value(&h.app.ui).unwrap(), before, "and nothing of Library's changes");
}

/// Import opened from another module leaves that module's panels with it: Library then opens with its own, and the
/// module has its own when it is back.
#[test]
fn import_opened_from_a_module_goes_on_to_library_with_librarys_panels() {
    for m in &MODULES[1..] {
        for by_key in [true, false] {
            let mut h = demo();
            h.app.ui.settings.import_as_tab = true;
            go(&mut h, m.0);
            key(&mut h, "Tab", false);
            assert_eq!(sides(&h, m), (false, false), "{:?}: hidden", m.0);
            to_import(&mut h);
            assert_eq!(import_sides(&h), (true, true), "from {:?}: Import shows its own", m.0);
            if by_key {
                cmd_opt(&mut h, "1");
            } else {
                command(&mut h, "view.libraryTab");
            }
            h.settle(T);
            assert_eq!(h.app.ui.module, ModuleId::Library, "from {:?}, by key {by_key}: Library stays on show", m.0);
            assert_eq!(sides(&h, &MODULES[0]), (true, true), "from {:?}: with its own panels", m.0);
            go(&mut h, m.0);
            assert_eq!(sides(&h, m), (false, false), "{:?} is as it was left", m.0);
        }
    }
}

/// Browsing a folder opens the tab by itself, from whatever Develop shows; Undo after it doesn't go back to Develop.
#[test]
fn browsing_from_develop_and_going_on_to_library_stays_in_library() {
    let dir = lcc_testkit::TempDir::new("lc-ui-panelkeys-from-develop");
    std::fs::create_dir_all(&dir).unwrap();
    let o = lcc_engine::export::ExportOptions { format: lcc_engine::export::ExportFormat::Png, ..Default::default() };
    let img = lcc_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 40, 255]);
    std::fs::write(dir.join("a.png"), lcc_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    for view in [crate::state::ViewMode::Detail, crate::state::ViewMode::Reference] {
        for (browse, undo) in [(true, false), (true, true), (false, true)] {
            let what = format!("{view:?}, browse {browse}, undo {undo}");
            let mut h = demo();
            h.app.ui.settings.import_as_tab = true;
            go(&mut h, ModuleId::Develop);
            key(&mut h, "Tab", false);
            h.app.ui.view = view;
            h.step();
            assert_eq!(h.app.ui.module, ModuleId::Develop, "{what}");
            if browse {
                let r = h.request("engine.execute", json!({"command": "library.browse", "params": {"path": dir.to_string_lossy()}}), T);
                assert_eq!(r["ok"], true, "{r}");
                h.settle(T);
            } else {
                to_import(&mut h);
            }
            assert!(crate::import_tab::showing(&h.app), "{what}: Import is on show");
            if undo {
                let _ = h.request("ui.key", json!({"key": "z", "cmd": true}), T);
                h.settle(T);
            }
            if crate::import_tab::showing(&h.app) {
                cmd_opt(&mut h, "1");
            }
            h.settle(T);
            assert_eq!(h.app.ui.module, ModuleId::Library, "{what}: Library stays on show");
            assert_eq!(sides(&h, &MODULES[0]), (true, true), "{what}: with its own panels");
        }
    }
}

/// Too narrow for side columns, Import shows its sources, photos or settings one at a time, chosen in its bar.
#[test]
fn a_narrow_import_tab_reaches_every_pane_whatever_the_panel_keys_did() {
    let mut h = importing([800.0, 900.0]);
    for (name, shift) in [("F7", false), ("F8", false), ("Tab", false), ("Tab", true)] {
        key(&mut h, name, shift);
        for (button, content) in [("importPane-sources", "label:importFrom"), ("importPane-settings", "importTakeSettings")] {
            for open in [true, false] {
                let at = h
                    .app
                    .widgets
                    .iter()
                    .find(|(w, _)| w.ends_with(button))
                    .map(|(_, r)| r.center())
                    .unwrap_or_else(|| panic!("{button} after {name}"));
                let r = h.request("ui.click", json!({"x": at.x, "y": at.y}), T);
                assert_eq!(r["ok"], true, "{r}");
                h.settle(T);
                assert_eq!(h.app.widgets.iter().any(|(w, _)| w.contains(content)), open, "{button} after {name} (shift {shift})");
            }
        }
    }
}

/// With every panel hidden by the screen mode, a column comes back while the pointer rests at its edge, as a module's does.
#[test]
fn import_columns_peek_at_the_window_edge_when_the_screen_mode_hides_them() {
    let mut h = importing([1400.0, 900.0]);
    h.app.ui.screen_mode = crate::module::ScreenMode::FullScreenHidePanels;
    let hover = |h: &mut Headless, x: f32| {
        let r = h.request("ui.move", json!({"x": x, "y": 500.0}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
    };
    hover(&mut h, 700.0);
    assert_eq!(import_sides(&h), (false, false), "hidden with the pointer over the photos");
    hover(&mut h, 1.0);
    assert_eq!(import_sides(&h), (true, false), "the Folders column at the left edge");
    hover(&mut h, 700.0);
    assert_eq!(import_sides(&h), (false, false), "gone again");
    hover(&mut h, 1399.0);
    assert_eq!(import_sides(&h), (false, true), "the Settings column at the right edge");
}

fn hover(h: &mut Headless, x: f32, y: f32) {
    let r = h.request("ui.move", json!({"x": x, "y": y}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

/// The top bar and the module bar, as drawn.
fn bars(h: &Headless) -> (bool, bool) {
    (drawn(h, "icon:appearance"), drawn(h, "module:library"))
}

/// The Import tab and Develop, each the way it is reached, in the same state otherwise.
fn import_and_develop(set: impl Fn(&mut LccApp)) -> [(&'static str, Headless); 2] {
    let mut import = importing([1400.0, 900.0]);
    let mut develop = start(&MODULES[1]);
    for h in [&mut import, &mut develop] {
        hover(h, 700.0, 500.0);
        set(&mut h.app);
        h.step();
        h.step();
    }
    [("Import", import), ("Develop", develop)]
}

#[test]
fn the_import_tab_has_the_same_bars_as_a_module_in_every_screen_mode() {
    use crate::module::ScreenMode::*;
    // (at rest, with the pointer at the window's top edge)
    for (mode, rest, top) in [
        (Normal, (true, true), (true, true)),
        (FullScreenMenu, (true, true), (true, true)),
        (FullScreen, (false, true), (false, true)),
        (FullScreenHidePanels, (false, false), (false, true)),
    ] {
        for (name, mut h) in import_and_develop(|app| app.ui.screen_mode = mode) {
            assert_eq!(bars(&h), rest, "{name}, {mode:?}: top bar and module bar");
            hover(&mut h, 700.0, 1.0);
            assert_eq!(bars(&h), top, "{name}, {mode:?}: with the pointer at the top");
            hover(&mut h, 700.0, 500.0);
            assert_eq!(bars(&h), rest, "{name}, {mode:?}: and away again");
        }
    }
}

#[test]
fn a_hidden_module_bar_shows_itself_at_the_top_edge_in_the_import_tab_as_in_a_module() {
    for auto in [false, true] {
        for (name, mut h) in import_and_develop(|app| {
            app.ui.module_bar = false;
            app.ui.auto_show.top = auto;
        }) {
            assert_eq!(bars(&h), (true, false), "{name}: hidden");
            hover(&mut h, 700.0, 1.0);
            assert_eq!(bars(&h), (true, auto), "{name}: at the top edge, auto show {auto}");
            hover(&mut h, 700.0, 500.0);
            assert_eq!(bars(&h), (true, false), "{name}: gone when the pointer leaves");
        }
    }
}

/// The notice that nothing is saved (a library that would not open, Continue Without Saving) shows in the Import tab too.
#[test]
fn the_import_tab_shows_the_temporary_session_notice() {
    for (name, h) in import_and_develop(|app| {
        app.library_problem = Some(crate::panels::library_problem::LibraryProblem {
            dismissed: true,
            ..crate::panels::library_problem::LibraryProblem::new("lib", "no")
        });
    }) {
        assert!(drawn(&h, "indicator:temporarySession"), "{name}");
    }
}

/// The view and right panel of a browsed photo don't move the Import tab to another module.
#[test]
fn an_editing_panel_set_in_the_import_tab_leaves_the_tab_on_show() {
    let mut h = importing([1400.0, 900.0]);
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.app.ui.right = crate::state::RightPanel::Edit;
    h.step();
    h.step();
    assert!(crate::import_tab::showing(&h.app) && drawn(&h, "panel:importTab"));
    assert_eq!(h.app.ui.module, ModuleId::Library);
}

/// An Undo in the Import tab of a step taken in Develop (another photo) goes there at once, and doesn't come back over a later module.
#[test]
fn an_undo_in_the_import_tab_goes_to_its_module_at_once() {
    let mut h = demo();
    h.app.ui.settings.import_as_tab = true;
    go(&mut h, ModuleId::Develop);
    command(&mut h, "library.next");
    to_import(&mut h);
    let r = h.request("ui.key", json!({"key": "z", "cmd": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert_eq!(h.app.ui.module, ModuleId::Develop, "another photo was chosen in Develop");
    assert!(!crate::import_tab::showing(&h.app), "and the tab is left");
    go(&mut h, ModuleId::Library);
    h.settle(T);
    assert_eq!(h.app.ui.module, ModuleId::Library, "Library stays on show");
}
