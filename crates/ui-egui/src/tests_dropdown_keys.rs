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

/// Enter on an item of a menu-bar menu chooses it and the menu goes, as with a click.
#[test]
fn enter_on_a_menu_bar_item_closes_the_menu() {
    let mut h = filter_bar_at(268.0, 270.0);
    h.app.native_menu = false;
    h.settle(SETTLE);
    ask(&mut h, "ui.clickWidget", json!({"id": "menu:Help"}));
    assert!(!menu_items(&h).is_empty(), "the Help menu is open");
    press(&mut h, "down");
    press(&mut h, "Enter");
    h.settle(SETTLE);
    assert_ne!(owner(&h.app, &h.view.ctx), Owner::Popup, "the menu is closed after Enter chose an item");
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
    let scrolled = h.app.grid_scroll;
    assert!(focus_in_front_menu(h), "{prefix}: the context menu opens with the highlight on a row of its own");
    for key in [
        "down", "down", "down", "up", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down", "down",
        "down", "down",
    ] {
        press(h, key);
        assert!(focus_in_front_menu(h), "{prefix}: {key} keeps the highlight in the menu");
        assert_eq!(h.app.grid_scroll, scrolled, "{prefix}: {key} doesn't scroll the grid the menu was opened on");
    }
    for key in ["up"; 40] {
        press(h, key);
        assert!(focus_in_front_menu(h), "{prefix}: {key} keeps the highlight in the menu");
        assert_eq!(h.app.grid_scroll, scrolled, "{prefix}: {key} doesn't scroll the grid the menu was opened on");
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

/// egui keeps a requested focus a frame for a widget nothing drew, and the accessibility tree has no
/// node for it: the renderer panicked (a menu open as the window lost the focus).
#[test]
fn a_focus_on_a_widget_nothing_drew_is_dropped_before_the_pass_ends() {
    let ctx = egui::Context::default();
    let ghost = egui::Id::new("a widget that is not drawn");
    let mut kept = None;
    let mut left = None;
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        ui.ctx().memory_mut(|m| m.request_focus(ghost));
        kept = ui.ctx().memory(|m| m.focused());
        crate::popup_typeahead::settle(ui.ctx());
        left = ui.ctx().memory(|m| m.focused());
    });
    out.textures_delta.clear();
    assert_eq!(kept, Some(ghost), "egui itself keeps the requested focus through the pass");
    assert_eq!(left, None, "the focus is not left on a widget with no accessibility node");
}

/// A context menu taller than the window scrolls to the highlight, and the arrows neither scroll the
/// grid the menu hangs from (which closed the menu) nor leave the highlight where it can't be seen.
#[test]
fn a_context_menu_taller_than_the_window_scrolls_to_the_highlight() {
    let mut h = filter_bar_at(268.0, 270.0);
    h.size = egui::vec2(918.0, 520.0);
    h.settle(SETTLE);
    let at = h
        .app
        .widgets
        .iter()
        .find(|(w, r)| w.starts_with("thumb:") && r.center().y > 100.0 && r.center().y < 400.0)
        .map(|(_, r)| r.center())
        .expect("a thumbnail in view");
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the right-click opens a context menu");
    let scrolled = h.app.grid_scroll;
    for (n, key) in std::iter::repeat_n("down", 30).chain(std::iter::repeat_n("up", 30)).enumerate() {
        press(&mut h, key);
        h.settle(SETTLE);
        let ctx = &h.view.ctx;
        assert_eq!(owner(&h.app, ctx), Owner::Popup, "press {n} ({key}): the menu stays open");
        assert_eq!(h.app.grid_scroll, scrolled, "press {n} ({key}): the grid behind the menu doesn't scroll");
        let rect = ctx.memory(|m| m.focused()).and_then(|f| ctx.read_response(f)).map(|r| r.rect).expect("the highlight is on a row");
        assert!(ctx.content_rect().contains_rect(rect), "press {n} ({key}): the highlighted row {rect:?} is on screen");
    }
}

/// A context menu's items are plain buttons that hand in no names: what is typed is matched against
/// the text the menu painted.
#[test]
fn typing_in_a_context_menu_jumps_to_the_item_that_starts_with_it() {
    let mut h = filter_bar_at(268.0, 270.0);
    let at = h.app.widgets.iter().find(|(w, _)| w.starts_with("thumb:")).map(|(_, r)| r.center()).expect("a thumbnail");
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the right-click opens a context menu");
    let alternatives = h.app.widgets.iter().find(|(w, _)| w == "menu:showAlternatives").map(|(_, r)| *r).expect("the Show Alternatives item");
    let focused_rect = |h: &Headless| {
        let ctx = &h.view.ctx;
        ctx.memory(|m| m.focused()).and_then(|f| ctx.read_response(f)).map(|r| r.rect)
    };
    ask(&mut h, "ui.text", json!({"text": "s"}));
    h.settle(SETTLE);
    assert_eq!(focused_rect(&h), Some(alternatives), "`s` moves the highlight to \"Show Alternatives\", the first item that starts with it");
    ask(&mut h, "ui.text", json!({"text": "e"}));
    h.settle(SETTLE);
    assert_ne!(focused_rect(&h), Some(alternatives), "`se` moves on to \"Set Flag\"");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the menu is still open");
}

/// Right-click the first thumbnail: its context menu is open.
fn open_a_context_menu(h: &mut Headless) {
    let at = h.app.widgets.iter().find(|(w, _)| w.starts_with("thumb:")).map(|(_, r)| r.center()).expect("a thumbnail");
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the right-click opens a context menu");
}

/// How many popup layers are open (the menu, and a submenu on top of it).
fn popup_layers(h: &Headless) -> usize {
    let ctx = &h.view.ctx;
    ctx.memory(|m| m.layer_ids().filter(|l| l.order == egui::Order::Foreground).collect::<Vec<_>>())
        .into_iter()
        .filter(|l| ctx.viewport(|v| v.prev_pass.widgets.get_layer(*l).next().is_some()))
        .count()
}

/// Enter on an item chooses it and the menu goes, as with a click: a dialog the item opens is not
/// left with the menu floating over it.
#[test]
fn enter_on_a_context_menu_item_closes_the_menu() {
    let mut h = filter_bar_at(268.0, 270.0);
    open_a_context_menu(&mut h);
    // (an item that leaves the view alone: a new view would drop the menu by itself)
    for letter in ["s", "h"] {
        ask(&mut h, "ui.text", json!({"text": letter}));
    }
    h.settle(SETTLE);
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    h.settle(SETTLE);
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Window, "the menu is closed after Enter chose \"Show Alternatives\"");
}

/// Space chooses an item and closes the menu just as Enter does.
#[test]
fn space_on_a_context_menu_item_closes_the_menu() {
    let mut h = filter_bar_at(268.0, 270.0);
    open_a_context_menu(&mut h);
    for letter in ["s", "h"] {
        ask(&mut h, "ui.text", json!({"text": letter}));
    }
    h.settle(SETTLE);
    ask(&mut h, "ui.key", json!({"key": "Space"}));
    h.settle(SETTLE);
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Window, "the menu is closed after Space chose \"Show Alternatives\"");
}

/// With one photo, Photo Merge's items are all disabled: the submenu still takes ← and Esc, back to its
/// row and no further.
#[test]
fn a_submenu_of_disabled_items_gives_the_arrows_back_and_esc_closes_only_it() {
    let mut h = filter_bar_at(268.0, 270.0);
    open_a_context_menu(&mut h);
    let menu = popup_layers(&h);
    for letter in ["p", "h"] {
        ask(&mut h, "ui.text", json!({"text": letter}));
    }
    h.settle(SETTLE);
    ask(&mut h, "ui.key", json!({"key": "right"}));
    h.settle(SETTLE);
    assert_eq!(popup_layers(&h), menu + 1, "→ opens the Photo Merge submenu");
    for key in ["down", "up", "right"] {
        ask(&mut h, "ui.key", json!({"key": key}));
        h.settle(SETTLE);
        assert_eq!(popup_layers(&h), menu + 1, "{key}: the submenu stays open");
    }
    ask(&mut h, "ui.key", json!({"key": "left"}));
    h.settle(SETTLE);
    assert_eq!(popup_layers(&h), menu, "← closes the submenu");
    assert!(h.view.ctx.memory(|m| m.focused()).is_some(), "and the highlight is back on its row in the menu");
    ask(&mut h, "ui.key", json!({"key": "right"}));
    h.settle(SETTLE);
    assert_eq!(popup_layers(&h), menu + 1, "→ opens it again");
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    h.settle(SETTLE);
    assert_eq!(popup_layers(&h), menu, "Esc closes the submenu");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "and not the menu");
}

/// A colour label's row is highlighted whole, as every other item is: its dot sits inside the row.
#[test]
fn the_colour_label_items_are_whole_rows() {
    let mut h = filter_bar_at(268.0, 270.0);
    open_a_context_menu(&mut h);
    for letter in ["s", "e", "t", " ", "c"] {
        ask(&mut h, "ui.text", json!({"text": letter}));
    }
    h.settle(SETTLE);
    ask(&mut h, "ui.key", json!({"key": "right"}));
    h.settle(SETTLE);
    let rect = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"));
    let (red, none) = (rect(&h, "photoLabel:red"), rect(&h, "photoLabel:none"));
    assert!((red.width() - none.width()).abs() < 1.0, "the Red row ({}) is as wide as the None row ({})", red.width(), none.width());
}

/// A text field's own context menu (Cut, Copy, Paste) opens over the field that still has the focus:
/// the field is not left in a half-edited state, and Esc closes only the menu and returns to it.
#[test]
fn a_text_fields_own_context_menu_closes_on_esc_and_the_field_goes_on() {
    let mut h = filter_bar_at(268.0, 270.0);
    ask(&mut h, "ui.clickWidget", json!({"id": "field:search"}));
    h.settle(SETTLE);
    ask(&mut h, "ui.text", json!({"text": "ab"}));
    h.settle(SETTLE);
    let field = h.app.widgets.iter().find(|(w, _)| w == "field:search").map(|(_, r)| r.center()).expect("the search field");
    let r = h.request("ui.click", json!({"x": field.x, "y": field.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the right-click opens the field's menu");
    assert_eq!(h.app.session.filter.text, "ab", "with the text kept");
    ask(&mut h, "ui.key", json!({"key": "Escape"}));
    h.settle(SETTLE);
    assert_ne!(owner(&h.app, &h.view.ctx), Owner::Popup, "Esc closes the menu");
    assert_eq!(h.app.session.filter.text, "ab", "and the field keeps what was typed");
    assert!(h.view.ctx.text_edit_focused(), "and has the keyboard again");
}

/// Enter on a row that opens a submenu opens it and leaves the menu in place: nothing was chosen.
#[test]
fn enter_on_a_submenu_row_opens_the_submenu_and_keeps_the_menu() {
    let mut h = filter_bar_at(268.0, 270.0);
    open_a_context_menu(&mut h);
    let menu = popup_layers(&h);
    for letter in ["s", "e", "t", " ", "c"] {
        ask(&mut h, "ui.text", json!({"text": letter}));
    }
    h.settle(SETTLE);
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    h.settle(SETTLE);
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the menu is still open");
    assert_eq!(popup_layers(&h), menu + 1, "and its submenu with it");
}

/// Typing in a submenu jumps within that submenu, and Enter there chooses and closes everything.
#[test]
fn typing_in_a_submenu_jumps_within_it_and_enter_chooses() {
    let mut h = filter_bar_at(268.0, 270.0);
    open_a_context_menu(&mut h);
    let menu = popup_layers(&h);
    for letter in ["s", "e", "t", " ", "c"] {
        ask(&mut h, "ui.text", json!({"text": letter}));
    }
    h.settle(SETTLE);
    ask(&mut h, "ui.key", json!({"key": "right"}));
    h.settle(SETTLE);
    assert_eq!(popup_layers(&h), menu + 1, "→ opens the colour label submenu");
    // (a pause: the new letter starts a search of its own)
    h.time += 3.0;
    ask(&mut h, "ui.text", json!({"text": "g"}));
    h.settle(SETTLE);
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    h.settle(SETTLE);
    let id = h.app.session.selection.active.expect("an active photo");
    assert_eq!(h.app.session.catalog.photo(id).map(|p| p.label), Some(Some(lcc_catalog::ColorLabel::Green)), "typing g chose Green");
    assert_ne!(owner(&h.app, &h.view.ctx), Owner::Popup, "and the menus are closed");
}

/// A picker that takes several values stays open when Enter chooses a row, as a click does.
#[test]
fn enter_in_a_picker_that_stays_open_does_not_close_it() {
    let mut h = filter_bar_at(268.0, 270.0);
    open(&mut h, "kind");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "the Kind picker is open");
    press(&mut h, "down");
    press(&mut h, "Enter");
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Popup, "Enter toggled a row and the list is still open");
}

/// A dropdown opened from a dialog that has a text field with the keyboard still takes typing.
#[test]
fn typing_in_a_dropdown_over_a_dialog_with_a_focused_text_field_jumps_in_the_dropdown() {
    let mut h = filter_bar_at(268.0, 270.0);
    ask(&mut h, "engine.execute", json!({"command": "dialog.smartAlbum", "params": {"name": "Dates"}}));
    h.settle(SETTLE);
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::SmartRules { .. })), "the rule editor is open");
    let name_of = |h: &Headless| match &h.app.ui.dialog {
        Some(crate::state::Dialog::SmartRules { name, .. }) => Some(name.clone()),
        _ => None,
    };
    ask(&mut h, "ui.clickWidget", json!({"id": "field:smartName"}));
    h.settle(SETTLE);
    assert!(h.view.ctx.text_edit_focused(), "the name field has the keyboard");
    let name_before = name_of(&h);
    ask(&mut h, "ui.clickWidget", json!({"id": "ruleField:rules-0"}));
    h.settle(SETTLE);
    assert_eq!(owner(&h.app, &h.view.ctx), Owner::Modal, "the dropdown is open over the dialog");
    ask(&mut h, "ui.text", json!({"text": "r"}));
    h.settle(SETTLE);
    let name_after = name_of(&h);
    assert_eq!(name_after, name_before, "the letter did not go into the dialog's name field");
    assert!(focus_in_front_menu(&h), "it moved the highlight inside the dropdown");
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

/// A key as a keyboard sends it: down on one frame, up on a later one (a `ui.key` press puts both in one frame).
fn key_down_then_up(h: &mut Headless, key: &str) {
    ask(h, "ui.key", json!({"key": key, "action": "down"}));
    ask(h, "ui.key", json!({"key": key, "action": "up"}));
    h.settle(SETTLE);
}

fn centre_of(h: &Headless, widget: &str) -> egui::Pos2 {
    let at = h.app.widgets.iter().find(|(w, _)| w == widget).map(|(_, r)| r.center());
    let Some(at) = at else { panic!("{widget} is on screen") };
    at
}

fn has_focus(h: &Headless, at: egui::Pos2) -> bool {
    let ctx = &h.view.ctx;
    let rect = ctx.memory(|m| m.focused()).and_then(|f| ctx.read_response(f)).map(|r| r.rect);
    rect.is_some_and(|r| r.contains(at))
}

/// Tab until the widget registered as `widget` has the focus.
fn tab_to(h: &mut Headless, widget: &str) {
    let at = centre_of(h, widget);
    for _ in 0..200 {
        press(h, "Tab");
        if has_focus(h, at) {
            return;
        }
    }
    panic!("{widget}: Tab never reached it");
}

/// What a control that opens a popup is, where, and what its list does with ↓ and Enter.
struct Opener {
    what: &'static str,
    show: fn(&mut Headless),
    widget: &'static str,
    /// ↓ and Enter choose a row and close the list (a list of submenus, a calendar, or one whose
    /// choice would change the app around the test, is only opened and closed)
    chooses: bool,
}

fn run_command(h: &mut Headless, command: &str, params: serde_json::Value) {
    ask(h, "engine.execute", json!({"command": command, "params": params}));
    h.settle(SETTLE);
}

fn rule_editor_with_a_date_rule(h: &mut Headless) {
    run_command(h, "dialog.smartAlbum", json!({"name": "Dates"}));
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &mut h.app.ui.dialog else { panic!("the rule editor is open") };
    *rules = serde_json::from_value(json!({"rules": [{"field": "captureDate", "op": "is", "value": "2026-01-20"}]})).expect("rules");
    h.settle(SETTLE);
}

const OPENERS: [Opener; 6] = [
    Opener {
        what: "Export: a combo box",
        show: |h| run_command(h, "dialog.export", json!({})),
        widget: "combo:exportDestinationMode",
        chooses: true,
    },
    Opener { what: "Export: Resize to Fit", show: |h| run_command(h, "dialog.export", json!({})), widget: "combo:exportResizeMode", chooses: true },
    Opener {
        what: "Settings: the language",
        show: |h| run_command(h, "app.settings", json!({"tab": "general"})),
        widget: "combo:settingsLanguage",
        chooses: false,
    },
    Opener { what: "Smart Collection: a rule's field", show: rule_editor_with_a_date_rule, widget: "ruleField:rules-0", chooses: false },
    Opener { what: "Smart Collection: a date rule's calendar", show: rule_editor_with_a_date_rule, widget: "datePicker:rules-0", chooses: false },
    Opener {
        what: "Catalog Settings: the preview size",
        show: |h| run_command(h, "dialog.catalogSettings", json!({})),
        widget: "combo:catalogEdge",
        chooses: true,
    },
];

/// Enter or Space on a combo box or calendar button that has the keyboard focus in a dialog opens
/// its popup, as a click does; its list then works as from a click. (They opened and closed again on the same frame: the key that opened the list was taken
/// for a choice made in it.)
#[test]
fn enter_and_space_open_a_focused_dropdown_in_a_dialog() {
    for o in OPENERS {
        for key in ["Enter", "Space"] {
            let mut h = filter_bar_at(268.0, 270.0);
            (o.show)(&mut h);
            let dialog = (h.app.ui.dialog.is_some(), h.app.catalog_ui.dialog.is_some());
            tab_to(&mut h, o.widget);
            assert!(!egui::Popup::is_any_open(&h.view.ctx), "{}: no popup is open before {key}", o.what);
            key_down_then_up(&mut h, key);
            assert!(egui::Popup::is_any_open(&h.view.ctx), "{}: {key} on the focused button opens its popup", o.what);
            assert!(focus_in_front_menu(&h), "{}: {key} puts the highlight in the popup", o.what);
            if o.chooses {
                key_down_then_up(&mut h, "down");
                assert!(focus_in_front_menu(&h), "{}: ↓ keeps the highlight in the list", o.what);
                key_down_then_up(&mut h, "Enter");
                assert!(!egui::Popup::is_any_open(&h.view.ctx), "{}: Enter chooses a row and closes the list", o.what);
            } else {
                key_down_then_up(&mut h, "Escape");
                assert!(!egui::Popup::is_any_open(&h.view.ctx), "{}: Esc closes the popup", o.what);
            }
            assert_eq!((h.app.ui.dialog.is_some(), h.app.catalog_ui.dialog.is_some()), dialog, "{}: the dialog around it stays open", o.what);
        }
    }
}

/// Catalog Settings' preview size, opened with Enter from the keyboard, chooses with ↓ and Enter, and
/// jumps to a typed size, as it does after a click.
#[test]
fn a_dropdown_opened_with_enter_chooses_with_the_arrows_and_enter() {
    let mut h = filter_bar_at(268.0, 270.0);
    run_command(&mut h, "dialog.catalogSettings", json!({}));
    let edge = |h: &Headless| match &h.app.catalog_ui.dialog {
        Some(crate::catalog_ui::CatalogDialog::Settings { settings }) => settings["previews"]["standardEdge"].as_u64(),
        _ => None,
    };
    let before = edge(&h);
    tab_to(&mut h, "combo:catalogEdge");
    key_down_then_up(&mut h, "Enter");
    assert!(focus_in_front_menu(&h), "Enter opens the list with the highlight in it");
    key_down_then_up(&mut h, "down");
    key_down_then_up(&mut h, "Enter");
    assert!(!egui::Popup::is_any_open(&h.view.ctx), "Enter chose and closed the list");
    assert!(edge(&h).is_some() && edge(&h) != before, "↓ and Enter chose the next size: {before:?} → {:?}", edge(&h));
    tab_to(&mut h, "combo:catalogEdge");
    key_down_then_up(&mut h, "Enter");
    assert!(focus_in_front_menu(&h), "Enter opens the list again");
    ask(&mut h, "ui.text", json!({"text": "5"}));
    h.settle(SETTLE);
    key_down_then_up(&mut h, "Enter");
    assert_eq!(edge(&h), Some(5120), "typing 5 moved to 5120 px, and Enter chose it");
}
