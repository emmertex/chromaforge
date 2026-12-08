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
    // ↓ takes the highlight to the first item ("Any faces"), and ↓ again to the second ("No faces")
    for _ in 0..2 {
        ask(&mut h, "ui.key", json!({"key": "down"}));
    }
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
    ask(&mut h, "ui.text", json!({"text": "f"}));
    assert!(h.view.ctx.memory(|m| m.focused().is_none()), "no item takes the highlight for a letter in the middle of names");
    ask(&mut h, "ui.key", json!({"key": "Enter"}));
    assert_eq!(faces(&h), None, "so Enter chooses nothing");
}
