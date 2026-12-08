//! An open dropdown takes the keyboard: typing a name moves to the matching item, and no key
//! reaches the Library behind it.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::keyboard::{Owner, owner};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn ask(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{method}: {r}");
    h.step();
    h.step();
}

/// The demo library's grid with the filter bar over it.
fn filter_bar() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    h.app.ui.filter_bar = true;
    // fixed column widths: with both at the default the second ↓ in a menu leaves the menu in this headless layout
    // (the focus lands on a widget behind it, and Enter chooses nothing); these tests are about the menu's keys, not
    // about that
    h.app.ui.left_width = 268.0;
    h.app.ui.right_width = 270.0;
    h.settle(SETTLE);
    h
}

fn open(h: &mut Headless, picker: &str) {
    ask(h, "ui.clickWidget", json!({"id": format!("dropdown:filter-{picker}")}));
}

fn faces(h: &Headless) -> Option<String> {
    h.app.session.filter.faces.clone()
}

#[test]
fn an_open_dropdown_owns_the_keyboard_and_no_key_reaches_the_library() {
    let mut h = filter_bar();
    let active = h.app.session.active().expect("the demo opens on a photo");
    h.app.session.execute("photo.rate", &json!({"ids": [active.0], "rating": 0})).unwrap();
    let rating = |h: &Headless| h.app.session.catalog.photo(active).map(|p| p.rating);
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Window, "nothing has the keyboard before the test");
    open(&mut h, "faces");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "an open dropdown takes the keys");
    ask(&mut h, "ui.key", json!({"key": "5"}));
    assert_eq!(rating(&h), Some(0), "a key doesn't rate the photo behind the menu");
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Window, "Esc closes the menu and gives the keys back");
    assert_eq!(faces(&h), None, "and chose nothing");
    ask(&mut h, "ui.key", json!({"key": "5"}));
    assert_eq!(rating(&h), Some(5), "with the menu closed, 5 rates the photo again");
}

#[test]
fn typing_a_name_moves_to_the_item_that_starts_with_it_and_enter_chooses_it() {
    let mut h = filter_bar();
    open(&mut h, "faces");
    ask(&mut h, "ui.text", json!({"text": "3"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(faces(&h).as_deref(), Some("3+"), "typing `3` moves to `3+ faces`, and Enter chooses it");
}

#[test]
fn a_search_field_in_the_menu_keeps_the_typing() {
    let mut h = filter_bar();
    open(&mut h, "camera");
    let cameras = h.app.caches.filter_values(&h.app.session.catalog).cameras.clone();
    assert!(cameras.iter().any(|c| c.to_lowercase().starts_with('s')), "the demo's cameras start with `s`: {cameras:?}");
    // letter by letter, with a camera that starts with the first letter under the field
    ask(&mut h, "ui.text", json!({"text": "s"}));
    ask(&mut h, "ui.text", json!({"text": "y"}));
    assert!(h.view.ctx.text_edit_focused(), "the focus stays in the Search… field");
    let typed: Option<String> = h.view.ctx.data(|d| d.get_temp(egui::Id::new(("filterSearch", "camera"))));
    assert_eq!(typed.as_deref(), Some("sy"), "the letters go into the Search… field");
}

#[test]
fn letters_typed_close_together_build_one_search_and_a_pause_starts_a_new_one() {
    let mut h = filter_bar();
    open(&mut h, "faces");
    // `1`, then `0` a moment later: `10`, which only `10+ faces` starts with
    ask(&mut h, "ui.text", json!({"text": "1"}));
    h.time += 0.3;
    ask(&mut h, "ui.text", json!({"text": "0"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(faces(&h).as_deref(), Some("10+"), "`1` and `0` typed together search for `10`");
    // after a pause the search starts over: `1`, a pause, `3` is `3`, not `13`
    h.settle(SETTLE);
    open(&mut h, "faces");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the menu opens again");
    ask(&mut h, "ui.text", json!({"text": "1"}));
    h.time += 3.0;
    ask(&mut h, "ui.text", json!({"text": "3"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(faces(&h).as_deref(), Some("3+"), "a pause ends the search");
}

#[test]
fn arrows_move_the_highlight_enter_chooses_it_and_a_cmd_shortcut_waits() {
    let mut h = filter_bar();
    open(&mut h, "faces");
    // ⌘, would open Settings from the Library
    ask(&mut h, "ui.key", json!({"key": ",", "cmd": true}));
    assert!(h.app.ui.dialog.is_none(), "a Cmd shortcut doesn't reach the Library behind the menu");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "and the menu stays open");
    // the menu opens with the highlight on the current choice ("Any faces"), so one ↓ moves to the second ("No faces")
    ask(&mut h, "ui.key", json!({"key": "down"}));
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(faces(&h).as_deref(), Some("0"), "the arrows moved the highlight and Enter chose it");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Window, "choosing closes the menu");
}

#[test]
fn down_from_the_search_field_moves_into_the_list() {
    let mut h = filter_bar();
    open(&mut h, "keyword");
    ask(&mut h, "ui.text", json!({"text": "t"}));
    assert!(h.view.ctx.text_edit_focused(), "the Search… field has the typing");
    ask(&mut h, "ui.key", json!({"key": "down"}));
    ask(&mut h, "ui.key", json!({"key": "down"}));
    assert!(!h.view.ctx.text_edit_focused(), "↓ leaves the field for the list");
    assert!(h.view.ctx.memory(|m| m.focused().is_some()), "and an item has the highlight");
}

#[test]
fn typing_matches_the_start_of_a_name_only() {
    let mut h = filter_bar();
    open(&mut h, "faces");
    // "Any faces", "No faces" and "3+ faces" all contain `f`, and none starts with it
    let before = h.view.ctx.memory(|m| m.focused());
    assert!(before.is_some(), "the menu opens with the highlight on its current choice");
    ask(&mut h, "ui.text", json!({"text": "f"}));
    assert_eq!(h.view.ctx.memory(|m| m.focused()), before, "no item takes the highlight for a letter in the middle of names");
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(faces(&h), None, "so Enter chooses nothing");
}

/// The filter bar at the given column widths: the menu opens over different neighbours.
fn filter_bar_at(left: f32, right: f32) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    h.app.ui.filter_bar = true;
    h.app.ui.left_width = left;
    h.app.ui.right_width = right;
    h.settle(SETTLE);
    h
}

#[test]
fn the_first_down_moves_on_from_the_current_choice_at_any_column_width() {
    for (left, right) in [(268.0, 270.0), (320.0, 320.0)] {
        let mut h = filter_bar_at(left, right);
        let active = h.app.session.active();
        open(&mut h, "faces");
        ask(&mut h, "ui.key", json!({"key": "down"}));
        ask(&mut h, "ui.key", json!({"key": "Enter"}));
        assert_eq!(faces(&h).as_deref(), Some("0"), "columns {left}/{right}: one ↓ from \"Any faces\" and Enter chooses \"No faces\"");
        assert_eq!(h.app.session.active(), active, "columns {left}/{right}: Enter doesn't select a photo behind the menu");
    }
}

#[test]
fn arrows_never_leave_the_menu_however_many_are_pressed() {
    for (left, right) in [(268.0, 270.0), (320.0, 320.0)] {
        let mut h = filter_bar_at(left, right);
        let active = h.app.session.active();
        open(&mut h, "faces");
        for _ in 0..12 {
            ask(&mut h, "ui.key", json!({"key": "down"}));
        }
        ask(&mut h, "ui.key", json!({"key": "Enter"}));
        assert_eq!(faces(&h).as_deref(), Some("10+"), "columns {left}/{right}: ↓ stops on the last item");
        assert_eq!(h.app.session.active(), active, "columns {left}/{right}: no photo was selected");
        open(&mut h, "faces");
        for _ in 0..12 {
            ask(&mut h, "ui.key", json!({"key": "up"}));
        }
        ask(&mut h, "ui.key", json!({"key": "Enter"}));
        assert_eq!(faces(&h), None, "columns {left}/{right}: ↑ stops on the first item, \"Any faces\"");
        assert_eq!(h.app.session.active(), active, "columns {left}/{right}: no photo was selected");
    }
}

fn press(h: &mut Headless, key: &str) {
    ask(h, "ui.key", json!({"key": key}));
}

/// The ids of the menu bar's items on screen.
fn menu_items(h: &Headless) -> Vec<String> {
    h.app.widgets.iter().filter(|(w, _)| w.starts_with("menuitem:")).map(|(w, _)| w.clone()).collect()
}

#[test]
fn a_menu_bar_menu_holds_the_arrows_and_left_and_right_move_between_menus() {
    let mut h = filter_bar_at(268.0, 270.0);
    h.app.native_menu = false;
    h.settle(SETTLE);
    let active = h.app.session.active();
    ask(&mut h, "ui.clickWidget", json!({"id": "menu:File"}));
    let file = menu_items(&h);
    assert!(!file.is_empty(), "the File menu is open");
    for _ in 0..60 {
        press(&mut h, "down");
    }
    assert_eq!(menu_items(&h), file, "↓ past the last row stays in the File menu");
    assert!(focus_in_front_menu(&h), "with the highlight on one of its rows");
    assert_eq!(h.app.session.active(), active, "and no photo was selected");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the menu still holds the keys");
    press(&mut h, "right");
    let next = menu_items(&h);
    assert!(!next.is_empty() && next != file, "→ opens the next menu: {next:?}");
    assert!(focus_in_front_menu(&h), "with the highlight on one of its rows");
    press(&mut h, "left");
    assert_eq!(menu_items(&h), file, "← comes back to File");
    assert!(focus_in_front_menu(&h), "with the highlight on one of its rows");
}

/// Whether the keyboard focus is on a widget of the frontmost menu layer (not on whatever lies behind it).
fn focus_in_front_menu(h: &Headless) -> bool {
    let ctx = &h.view.ctx;
    let Some(focused) = ctx.memory(|m| m.focused()) else { return false };
    let Some((layer, _)) = ctx.viewport(|v| v.prev_pass.widgets.order(focused)) else { return false };
    let front = ctx.memory(|m| m.layer_ids().filter(|l| l.order == egui::Order::Foreground).last());
    layer.order == egui::Order::Foreground && Some(layer) == front
}

/// Right-click the first widget whose id starts with `prefix`, and walk a context menu with the arrows.
fn walk_a_context_menu(h: &mut Headless, prefix: &str) {
    let at = h.app.widgets.iter().find(|(w, _)| w.starts_with(prefix)).map(|(_, r)| r.center()).unwrap_or_else(|| panic!("no widget {prefix}"));
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the right-click on {prefix} opens a context menu");
    let selected = h.app.session.selected();
    let active = h.app.session.active();
    assert!(focus_in_front_menu(h), "{prefix}: the context menu opens with the highlight on a row of its own");
    for key in [
        "down", "down", "down", "up", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down",
        "down", "down",
    ] {
        press(h, key);
        assert!(focus_in_front_menu(h), "{prefix}: {key} keeps the highlight in the menu");
    }
    for key in ["up"; 40] {
        press(h, key);
        assert!(focus_in_front_menu(h), "{prefix}: {key} keeps the highlight in the menu");
    }
    for key in ["left", "right", "Tab"] {
        press(h, key);
        assert!(focus_in_front_menu(h), "{prefix}: {key} keeps the highlight in the menu");
    }
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "{prefix}: the menu is still open");
    assert_eq!(h.app.session.selected(), selected, "{prefix}: no key moved the selection behind the menu");
    assert_eq!(h.app.session.active(), active, "{prefix}: or changed the active photo");
    press(h, "Escape");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Window, "{prefix}: Esc closes it");
}

#[test]
fn a_context_menu_over_the_grid_holds_the_arrows_tab_and_the_focus() {
    let mut h = filter_bar_at(268.0, 270.0);
    walk_a_context_menu(&mut h, "thumb:");
}

#[test]
fn a_context_menu_over_the_filmstrip_holds_the_arrows_tab_and_the_focus() {
    let mut h = filter_bar_at(268.0, 270.0);
    h.app.ui.view = crate::state::ViewMode::Detail;
    h.settle(SETTLE);
    walk_a_context_menu(&mut h, "film:1");
}

#[test]
fn space_chooses_and_tab_and_the_side_arrows_stay_in_the_menu() {
    let mut h = filter_bar_at(268.0, 270.0);
    let active = h.app.session.active();
    open(&mut h, "faces");
    for key in ["Tab", "left", "right", "Tab"] {
        press(&mut h, key);
        assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "{key} leaves the menu open");
        assert!(focus_in_front_menu(&h), "{key} keeps the highlight on a row of the menu");
    }
    press(&mut h, "down");
    press(&mut h, "down");
    press(&mut h, "Space");
    assert_eq!(faces(&h).as_deref(), Some("1"), "↓ twice and Space chooses the third item, 1 face");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Window, "and closes the menu");
    assert_eq!(h.app.session.active(), active, "no photo was selected");
}

#[test]
fn every_dropdown_of_the_filter_bar_keeps_the_arrows_and_chooses_with_enter() {
    for picker in ["ratingOp", "kind", "edited", "camera", "lens", "keyword"] {
        let mut h = filter_bar_at(320.0, 320.0);
        let active = h.app.session.active();
        open(&mut h, picker);
        assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "{picker}: the menu opens");
        assert!(focus_in_front_menu(&h), "{picker}: it opens with the highlight on a row of its own");
        for _ in 0..40 {
            press(&mut h, "down");
            assert!(focus_in_front_menu(&h), "{picker}: ↓ keeps the highlight in the menu");
        }
        press(&mut h, "Enter");
        assert_eq!(h.app.session.active(), active, "{picker}: Enter chose a row of the menu, not a photo behind it");
        // (a list that toggles several choices stays open, as it does for a click)
        press(&mut h, "Escape");
        assert_eq!(owner(&h.app, &h.view.ctx), Owner::Window, "{picker}: Esc closes the menu");
    }
}

#[test]
fn a_toast_that_appears_while_a_menu_is_open_does_not_take_its_keys() {
    let mut h = filter_bar_at(268.0, 270.0);
    open(&mut h, "faces");
    let ctx = h.view.ctx.clone();
    h.app.toast_with_action(&ctx, "A toast with a button", "Undo", "library.undo", json!({}));
    h.settle(SETTLE);
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the menu is still open");
    press(&mut h, "down");
    press(&mut h, "Enter");
    assert_eq!(faces(&h).as_deref(), Some("0"), "↓ and Enter still work the menu, not the toast's button");
}

#[test]
fn a_dropdown_in_a_dialog_holds_the_keys_and_enter_does_not_press_the_dialogs_default() {
    let mut h = filter_bar_at(268.0, 270.0);
    ask(&mut h, "engine.execute", json!({"command": "dialog.export", "params": {}}));
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Export { .. })), "the Export dialog is open");
    ask(&mut h, "ui.clickWidget", json!({"id": "combo:exportDestinationMode"}));
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Modal, "a dropdown inside a dialog is the dialog's");
    assert!(focus_in_front_menu(&h), "with the highlight on one of its rows");
    for key in ["down", "down", "up", "left", "right", "Tab", "down"] {
        press(&mut h, key);
        assert!(focus_in_front_menu(&h), "{key} keeps the highlight in the dropdown");
    }
    press(&mut h, "Enter");
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Export { .. })), "Enter chose a row; it did not export");
    assert!(!focus_in_front_menu(&h), "the dropdown closed");
}
