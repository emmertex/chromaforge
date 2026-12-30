//! A click away from an open popup only dismisses it: the click does nothing under the pointer (as Esc would),
//! and the next click acts as usual.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// The loupe with the filmstrip: the photo's cells are under the pointer when a click lands away from a menu.
fn loupe() -> (Headless, Vec<u64>) {
    let mut session = lcc_engine::Session::with_demo();
    let ids: Vec<u64> = session.visible_cloned().iter().map(|id| id.0).collect();
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0]]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    (h, ids)
}

fn open(h: &Headless) -> bool {
    egui::Popup::is_any_open(&h.view.ctx)
}

fn click(h: &mut Headless, at: egui::Pos2, button: egui::PointerButton) {
    let press = |pressed| egui::Event::PointerButton { pos: at, button, pressed, modifiers: egui::Modifiers::NONE };
    h.events.extend([egui::Event::PointerMoved(at), press(true), press(false)]);
    h.step();
    h.step();
}

fn cell(h: &Headless, id: u64) -> egui::Pos2 {
    h.app.widgets.iter().find(|(w, _)| *w == format!("film:{id}")).map(|(_, r)| r.center()).expect("the filmstrip cell is on screen")
}

fn active(h: &Headless) -> Option<u64> {
    h.app.session.active().map(|id| id.0)
}

#[test]
fn a_click_away_from_a_context_menu_selects_nothing_under_it() {
    let (mut h, ids) = loupe();
    let photo = h.app.image_rect.expect("the photo on screen").center();
    click(&mut h, photo, egui::PointerButton::Secondary);
    assert!(open(&h), "the photo's menu is open");
    let before = active(&h);
    let target = cell(&h, ids[2]);
    click(&mut h, target, egui::PointerButton::Primary);
    assert!(!open(&h), "the click away closes the menu");
    assert_eq!(active(&h), before, "the click that closed the menu did not select the cell under it");
    click(&mut h, target, egui::PointerButton::Primary);
    assert_eq!(active(&h), Some(ids[2]), "the next click acts as usual");
}

fn grid() -> (Headless, Vec<u64>) {
    grid_in([1400.0, 800.0])
}

fn grid_in(size: [f32; 2]) -> (Headless, Vec<u64>) {
    let mut session = lcc_engine::Session::with_demo();
    let ids: Vec<u64> = session.visible_cloned().iter().map(|id| id.0).collect();
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    h.app.ui.settings.import_as_tab = false;
    h.settle(SETTLE);
    (h, ids)
}

fn thumb(h: &Headless, id: u64) -> egui::Pos2 {
    h.app.widgets.iter().find(|(w, _)| *w == format!("thumb:{id}")).map(|(_, r)| r.center()).expect("the photo's cell is on screen")
}

#[test]
fn a_click_away_from_a_dropdown_presses_nothing_under_it() {
    let (mut h, _) = grid();
    let r = h.request("engine.execute", json!({"command": "library.filter", "params": {"rating": 3}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "dropdown:filter-faces"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(open(&h), "the dropdown is open");
    let r = h.request("ui.clickWidget", json!({"id": "button:filterClear"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(!open(&h), "the click away closes the dropdown");
    assert_eq!(h.app.session.filter.rating, 3, "the Clear button under that click was not pressed");
    let r = h.request("ui.clickWidget", json!({"id": "button:filterClear"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.filter.rating, 0, "the next click presses it");
}

#[test]
fn a_click_away_from_a_menu_bar_menu_selects_nothing_under_it() {
    let (mut h, ids) = grid();
    let r = h.request("ui.clickWidget", json!({"id": "menu:Edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(open(&h), "the Edit menu is open");
    let cell = thumb(&h, ids[3]);
    click(&mut h, cell, egui::PointerButton::Primary);
    assert!(!open(&h), "the click away closes the menu");
    assert!(!h.app.session.selection.ids.iter().any(|id| id.0 == ids[3]), "the photo under the click was not selected");
    click(&mut h, cell, egui::PointerButton::Primary);
    assert!(h.app.session.selection.ids.iter().any(|id| id.0 == ids[3]), "the next click selects it");
}

fn focused(h: &Headless) -> Option<egui::Id> {
    h.view.ctx.memory(|m| m.focused())
}

fn click_widget(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(SETTLE);
}

#[test]
fn a_click_on_empty_space_ends_the_edit_and_does_nothing_else() {
    let (mut h, _) = grid();
    let r = h.request("engine.execute", json!({"command": "library.filter", "params": {"rating": 3}}), T);
    assert_eq!(r["ok"], true, "{r}");
    click_widget(&mut h, "field:search");
    assert!(focused(&h).is_some(), "the search field has the keys");
    let before = h.app.session.selection.ids.clone();
    // the top right corner of the window holds no control
    click(&mut h, egui::pos2(1399.0, 5.0), egui::PointerButton::Primary);
    assert!(focused(&h).is_none(), "the click ends the edit");
    assert_eq!(h.app.session.selection.ids, before, "and selects nothing");
    assert_eq!(h.app.session.filter.rating, 3, "and changes nothing");
}

#[test]
fn a_click_on_a_button_while_a_field_is_focused_ends_the_edit_and_presses_it() {
    let (mut h, _) = grid();
    let r = h.request("engine.execute", json!({"command": "library.filter", "params": {"rating": 3}}), T);
    assert_eq!(r["ok"], true, "{r}");
    click_widget(&mut h, "field:search");
    assert!(focused(&h).is_some(), "the search field has the keys");
    click_widget(&mut h, "button:filterClear");
    assert!(focused(&h).is_none(), "the edit ended");
    assert_eq!(h.app.session.filter.rating, 0, "the button under the click was pressed too");
}

#[test]
fn a_click_on_another_field_moves_the_focus_to_it() {
    let (mut h, ids) = grid();
    for (command, params) in [
        ("library.select", json!({"ids": [ids[0]], "active": ids[0]})),
        ("panel.info", json!({})),
        ("metadata.panelPreset", json!({"preset": "default"})),
    ] {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
    }
    h.settle(SETTLE);
    click_widget(&mut h, "field:title");
    let first = focused(&h);
    assert!(first.is_some(), "the title field has the keys");
    click_widget(&mut h, "field:caption");
    let second = focused(&h);
    assert!(second.is_some() && second != first, "the caption field has the keys now: {first:?} then {second:?}");
}

/// egui remembers where every menu was, long after it closed: a click where one used to be is still a click away.
#[test]
fn a_click_away_where_an_earlier_menu_was_selects_nothing_under_it() {
    let session = lcc_engine::Session::with_demo();
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    h.settle(SETTLE);
    let cells: Vec<(u64, egui::Pos2)> =
        h.app.widgets.iter().filter_map(|(w, r)| Some((w.strip_prefix("thumb:")?.parse().ok()?, r.center()))).collect();
    assert!(cells.len() > 6, "a grid of photos: {cells:?}");
    // each photo's menu is a menu of its own
    for (_, at) in &cells {
        click(&mut h, *at, egui::PointerButton::Secondary);
    }
    let mut tried = 0;
    for (target, at) in &cells[1..] {
        while open(&h) {
            h.request("ui.key", json!({"key": "Escape"}), T);
            h.step();
        }
        click(&mut h, cells[0].1, egui::PointerButton::Secondary);
        assert!(open(&h), "the first photo's menu is open");
        let menu = h.view.ctx.layer_id_at(*at).is_some_and(|l| l.order == egui::Order::Foreground);
        if menu {
            continue;
        }
        tried += 1;
        let before = active(&h);
        click(&mut h, *at, egui::PointerButton::Primary);
        assert!(!open(&h), "the click on photo {target} closes the menu");
        assert_eq!(active(&h), before, "the click that closed the menu did not select photo {target}");
    }
    assert!(tried > 3, "photos beside the menu to click: {tried}");
}

/// A dropdown in a dialog drawn above the panels: the dialog is not part of the dropdown.
#[test]
fn a_click_on_the_dialog_a_dropdown_was_opened_from_only_closes_the_dropdown() {
    let ctx = egui::Context::default();
    let mut shield = crate::popup_guard::Shield::default();
    let (mut presses, mut picks) = (0, 0);
    let (mut opener, mut other, mut item) = (egui::Pos2::ZERO, egui::Pos2::ZERO, egui::Pos2::ZERO);
    let mut frame = |events: Vec<egui::Event>| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        shield.filter(&mut raw);
        let mut out = ctx.run_ui(raw, |ui| {
            let ctx = ui.ctx().clone();
            shield.dismiss(&ctx);
            egui::Area::new(egui::Id::new("dialog")).order(egui::Order::Foreground).fixed_pos([50.0, 50.0]).show(&ctx, |ui| {
                ui.set_min_size(egui::vec2(500.0, 400.0));
                let r = ui.button("open");
                opener = r.rect.center();
                egui::Popup::menu(&r).show(|ui| {
                    let r = ui.button("item");
                    item = r.rect.center();
                    picks += usize::from(r.clicked());
                });
                let r = ui.put(egui::Rect::from_min_size(egui::pos2(400.0, 300.0), egui::vec2(80.0, 24.0)), egui::Button::new("other"));
                other = r.rect.center();
                presses += usize::from(r.clicked());
            });
            shield.publish(&ctx, std::iter::empty());
        });
        out.textures_delta.clear();
        (opener, other, item, presses, picks, egui::Popup::is_any_open(&ctx))
    };
    // the button down and up in frames of their own, as a hand does it
    let mut click = |at: egui::Pos2| {
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        frame(vec![egui::Event::PointerMoved(at), press(true)]);
        frame(vec![press(false)]);
        // (a menu's first frame only measures it)
        frame(vec![]);
        frame(vec![])
    };
    let (opener, other, ..) = click(egui::pos2(700.0, 550.0));
    let (.., is_open) = click(opener);
    assert!(is_open, "the dropdown is open");
    let (_, _, _, presses, _, is_open) = click(other);
    assert!(!is_open, "the click on the dialog closes the dropdown");
    assert_eq!(presses, 0, "and does not press the dialog's button");
    assert_eq!(click(other).3, 1, "the next click does");
    let (_, _, item, .., is_open) = click(opener);
    assert!(is_open, "the dropdown is open again");
    assert_eq!(click(item).4, 1, "a click on the dropdown's own item still picks it");
}

#[test]
fn a_click_on_a_photo_in_the_grid_while_a_field_is_focused_only_ends_the_edit() {
    let (mut h, ids) = grid();
    click_widget(&mut h, &format!("thumb:{}", ids[0]));
    click_widget(&mut h, "field:search");
    assert!(focused(&h).is_some(), "the search field has the keys");
    let before = h.app.session.selection.ids.clone();
    let cell = thumb(&h, ids[3]);
    click(&mut h, cell, egui::PointerButton::Primary);
    assert!(focused(&h).is_none(), "the click ends the edit");
    assert_eq!(h.app.session.selection.ids, before, "and does not select the photo");
    click(&mut h, cell, egui::PointerButton::Primary);
    assert_eq!(active(&h), Some(ids[3]), "the next click selects it");
}

#[test]
fn a_click_on_a_photo_keeps_what_was_typed() {
    let (mut h, ids) = grid();
    for (command, params) in [
        ("library.select", json!({"ids": [ids[0]], "active": ids[0]})),
        ("panel.info", json!({})),
        ("metadata.panelPreset", json!({"preset": "default"})),
    ] {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
    }
    h.settle(SETTLE);
    click_widget(&mut h, "field:title");
    let r = h.request("ui.text", json!({"text": "Harbour"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let cell = thumb(&h, ids[3]);
    click(&mut h, cell, egui::PointerButton::Primary);
    h.settle(SETTLE);
    assert!(focused(&h).is_none(), "the click ends the edit");
    assert_eq!(active(&h), Some(ids[0]), "the photo being edited stays the active one");
    let title = h.app.session.catalog.photo(lcc_catalog::PhotoId(ids[0])).map(|p| p.meta.title.clone()).unwrap_or_default();
    assert!(title.contains("Harbour"), "the title is saved on it: {title:?}");
}

#[test]
fn a_click_on_the_filmstrip_or_the_loupe_while_a_field_is_focused_only_ends_the_edit() {
    let (mut h, ids) = loupe();
    click_widget(&mut h, "field:search");
    assert!(focused(&h).is_some(), "the search field has the keys");
    let (before, target) = (active(&h), cell(&h, ids[2]));
    click(&mut h, target, egui::PointerButton::Primary);
    assert!(focused(&h).is_none(), "the click ends the edit");
    assert_eq!(active(&h), before, "and does not select the filmstrip's photo");

    click_widget(&mut h, "field:search");
    let (zoom, photo) = (h.app.ui.zoom, h.app.image_rect.expect("the photo on screen").center());
    click(&mut h, photo, egui::PointerButton::Primary);
    assert!(focused(&h).is_none(), "the click ends the edit");
    assert_eq!(h.app.ui.zoom, zoom, "and does not zoom the photo");
    click(&mut h, photo, egui::PointerButton::Primary);
    h.settle(SETTLE);
    assert_ne!(h.app.ui.zoom, zoom, "the next click zooms it");
}

/// A second dropdown is a control like any other: the first click only closes the open one.
#[test]
fn a_click_on_a_second_dropdown_only_closes_the_first() {
    let (mut h, _) = grid();
    let place = |h: &Headless, id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| r.center()).expect("the dropdown is on screen");
    click_widget(&mut h, "dropdown:filter-faces");
    assert!(open(&h), "the first dropdown is open");
    let second = h
        .app
        .widgets
        .iter()
        .filter(|(w, _)| w.starts_with("dropdown:filter-") && w != "dropdown:filter-faces")
        .map(|(w, _)| w.clone())
        .find(|w| h.view.ctx.layer_id_at(place(&h, w)).is_some_and(|l| l.order != egui::Order::Foreground))
        .expect("a second dropdown clear of the open one");
    let at = place(&h, &second);
    click(&mut h, at, egui::PointerButton::Primary);
    h.settle(SETTLE);
    assert!(!open(&h), "the click on {second} only closes the first");
    click(&mut h, at, egui::PointerButton::Primary);
    h.settle(SETTLE);
    assert!(open(&h), "the next click opens it");
}

/// The menus of a chain of submenus are all part of the open popup.
#[test]
fn a_click_in_a_submenu_of_a_submenu_picks_its_item() {
    let ctx = egui::Context::default();
    let mut shield = crate::popup_guard::Shield::default();
    let mut picks = 0;
    let mut at = [egui::Pos2::ZERO; 4];
    let mut frame = |events: Vec<egui::Event>| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let mut raw = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
        shield.filter(&mut raw);
        let mut out = ctx.run_ui(raw, |ui| {
            let ctx = ui.ctx().clone();
            shield.dismiss(&ctx);
            let root = ui.menu_button("root", |ui| {
                let first = ui.menu_button("first", |ui| {
                    let second = ui.menu_button("second", |ui| {
                        let r = ui.button("item");
                        at[3] = r.rect.center();
                        picks += usize::from(r.clicked());
                    });
                    at[2] = second.response.rect.center();
                });
                at[1] = first.response.rect.center();
            });
            at[0] = root.response.rect.center();
            shield.publish(&ctx, std::iter::empty());
        });
        out.textures_delta.clear();
        (at, picks)
    };
    let mut click = |at: egui::Pos2| {
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        frame(vec![egui::Event::PointerMoved(at)]);
        frame(vec![press(true)]);
        frame(vec![press(false)]);
        frame(vec![]);
        frame(vec![])
    };
    click(egui::pos2(700.0, 550.0));
    let (at, _) = click(egui::pos2(20.0, 18.0));
    let (at, _) = click(at[1]);
    let (at, _) = click(at[2]);
    assert!(at[3] != egui::Pos2::ZERO, "the innermost menu is open: {at:?}");
    assert_eq!(click(at[3]).1, 1, "a click on the innermost menu's item picks it");
}

/// Mirror Image Mode flips the pointer inside a view: what counts is the place the click ends up at.
#[test]
fn a_click_away_in_a_mirrored_grid_selects_nothing() {
    let (mut h, ids) = grid_in([1400.0, 1600.0]);
    click_widget(&mut h, &format!("thumb:{}", ids[0]));
    let r = h.request("engine.execute", json!({"command": "view.mirrorImage"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let first = thumb(&h, ids[0]);
    let view = *h.app.view_state.painted.iter().find(|r| r.contains(first)).expect("the grid is drawn mirrored");
    let mid = view.center().x;
    let seen_at = |p: egui::Pos2| egui::pos2(2.0 * mid - p.x, p.y);
    let cells: Vec<egui::Pos2> =
        h.app.widgets.iter().filter(|(w, _)| w.starts_with("thumb:")).map(|(_, r)| r.center()).filter(|p| view.contains(*p)).collect();
    let menu = |h: &Headless, p: egui::Pos2| h.view.ctx.layer_id_at(p).is_some_and(|l| l.order == egui::Order::Foreground);
    let before = active(&h);
    let mut tried = 0;
    for opener in &cells {
        click(&mut h, seen_at(*opener), egui::PointerButton::Secondary);
        assert!(open(&h), "the menu of the photo at {opener:?} is open (view {view:?})");
        // a photo beside the menu whose mirrored place is on it
        if let Some(target) = cells.iter().find(|c| !menu(&h, **c) && menu(&h, seen_at(**c))) {
            tried += 1;
            let was = active(&h);
            click(&mut h, seen_at(*target), egui::PointerButton::Primary);
            assert!(!open(&h), "the click closes the menu");
            assert_eq!(active(&h), was, "and selects nothing");
        } else {
            h.request("ui.key", json!({"key": "Escape"}), T);
            h.step();
        }
    }
    assert!(tried > 0, "a menu and a photo to try: {before:?} {cells:?}");
}

#[test]
fn a_click_on_a_photo_in_compare_while_a_field_is_focused_only_ends_the_edit() {
    let (mut h, ids) = grid();
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [ids[0], ids[1]], "active": ids[0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "view.compare"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let before = active(&h);
    let other = if before == Some(ids[0]) { ids[1] } else { ids[0] };
    let tile = h.app.widgets.iter().find(|(w, _)| *w == format!("cull:{other}")).map(|(_, r)| r.center()).expect("the other photo's tile");
    click_widget(&mut h, "field:search");
    assert!(focused(&h).is_some(), "the search field has the keys");
    click(&mut h, tile, egui::PointerButton::Primary);
    assert!(focused(&h).is_none(), "the click ends the edit");
    assert_eq!(active(&h), before, "and does not make the other photo active");
    click(&mut h, tile, egui::PointerButton::Primary);
    assert_eq!(active(&h), Some(other), "the next click does");
}

/// A tool in use takes its click on the photo even while a field is focused, as a button does.
#[test]
fn a_tool_takes_its_click_on_the_photo_while_a_field_is_focused() {
    let (mut h, ids) = grid();
    let r = h.request("engine.execute", json!({"command": "photo.rate", "params": {"ids": [ids[3]], "rating": 0}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "tool.painter", "params": {"kind": "rating", "value": 4}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let rating = |h: &Headless| h.app.session.catalog.photo(lcc_catalog::PhotoId(ids[3])).map(|p| p.rating);
    assert_ne!(rating(&h), Some(4), "not rated so yet");
    click_widget(&mut h, "field:search");
    assert!(focused(&h).is_some(), "the search field has the keys");
    let cell = thumb(&h, ids[3]);
    click(&mut h, cell, egui::PointerButton::Primary);
    h.settle(SETTLE);
    assert_eq!(rating(&h), Some(4), "the painter paints the photo under the click");

    let (mut h, _) = loupe();
    let r = h.request("ui.set", json!({"module": "develop", "view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "tool.wbPicker"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.tool, "wbPicker");
    let r = h.request("ui.clickWidget", json!({"id": "field:search"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(focused(&h).is_some(), "the search field has the keys");
    let (undo, photo) = (h.app.session.undo.len(), h.app.image_rect.expect("the photo on screen").center());
    click(&mut h, photo, egui::PointerButton::Primary);
    h.settle(SETTLE);
    assert!(h.app.session.undo.len() > undo, "the White Balance Selector takes its sample with that click");
}

/// Naming faces: with Draw Face Regions on, the next face can be drawn straight after the last one, whose name box is
/// still open.
#[test]
fn the_next_face_can_be_drawn_while_the_name_box_is_open() {
    let (mut h, ids) = loupe();
    let r = h.request("ui.set", json!({"module": "library", "view": "detail", "right": "none"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("engine.execute", json!({"command": "face.drawRegions"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    let faces = |h: &Headless| h.app.session.catalog.photo(lcc_catalog::PhotoId(ids[0])).map_or(0, |p| p.meta.regions.len());
    let before = faces(&h);
    let c = h.app.image_rect.expect("the photo on screen");
    for (n, x) in [(1, 0.15), (2, 0.7)] {
        let (a, b) = (c.min + c.size() * egui::vec2(x, 0.2), c.min + c.size() * egui::vec2(x + 0.12, 0.35));
        let r = h.request("ui.drag", json!({"x": a.x, "y": a.y, "toX": b.x, "toY": b.y, "steps": 8}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        h.step();
        assert_eq!(faces(&h), before + n, "drag {n} drew a face");
        assert!(h.app.ui.name_edit.is_some() && focused(&h).is_some(), "and its name box has the keys");
    }
}

/// The name box of a face closes on a click away, and that click does not zoom the photo.
#[test]
fn a_click_away_from_a_face_name_box_only_closes_it() {
    let (mut h, ids) = loupe();
    let id = lcc_catalog::PhotoId(ids[0]);
    let mut meta = h.app.session.catalog.photo(id).expect("the photo").meta.clone();
    let rect = lcc_geom::Rect { x0: 0.1, y0: 0.1, x1: 0.25, y1: 0.3 };
    meta.regions = vec![lcc_meta::Region { rect, kind: lcc_meta::RegionKind::Face, name: None, description: None }];
    h.app.session.commit("setup", lcc_catalog::Op::SetMeta { id, meta: Box::new(meta) }).expect("a face to name");
    let r = h.request("engine.execute", json!({"command": "view.faceBoxes", "params": {"show": true}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"module": "library", "view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    // (pointing at the face shows its label)
    let r = h.request("ui.pointer", json!({"events": [{"kind": "move", "x": 0.17, "y": 0.2}]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "regionLabel:0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.name_edit.is_some() && focused(&h).is_some(), "the name box has the keys");
    let (zoom, c) = (h.app.ui.zoom, h.app.image_rect.expect("the photo on screen"));
    let away = c.min + c.size() * egui::vec2(0.8, 0.8);
    click(&mut h, away, egui::PointerButton::Primary);
    assert!(h.app.ui.name_edit.is_none(), "the click away closes the name box");
    assert_eq!(h.app.ui.zoom, zoom, "and does not zoom the photo");
    click(&mut h, away, egui::PointerButton::Primary);
    h.settle(SETTLE);
    assert_ne!(h.app.ui.zoom, zoom, "the next click zooms it");
}
