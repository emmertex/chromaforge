use std::time::Duration;

use egui::{Pos2, Rect, pos2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    h.settle(SETTLE);
    r
}

fn rect(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn library() -> Headless {
    library_in([1200.0, 1400.0], false)
}

fn library_in(size: [f32; 2], compact: bool) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    let first = h.app.session.visible_cloned()[0].0;
    exec(&mut h, "library.select", json!({"ids": [first]}));
    if compact {
        exec(&mut h, "view.compactLayout", json!({"on": true}));
    }
    exec(&mut h, "module.library", json!({}));
    exec(&mut h, "view.photoGrid", json!({}));

    exec(&mut h, "library.sort", json!({"key": "captureDate", "group": "day"}));
    assert!(rect(&h, "grid:scroll").is_some(), "the grid is on screen");
    h
}

fn click(h: &mut Headless, at: Pos2, modifiers: Value) {
    let mut p = json!({"x": at.x, "y": at.y});
    for (k, v) in modifiers.as_object().into_iter().flatten() {
        p[k] = v.clone();
    }
    let r = h.request("ui.click", p, T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn select(h: &mut Headless, ids: &[u64], active: u64) {
    let r = exec(h, "library.select", json!({"ids": ids, "active": active}));
    assert_eq!(r["ok"], true, "{r}");
}

fn three(h: &mut Headless) -> Vec<u64> {
    h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect()
}

fn state(h: &Headless) -> (Vec<u64>, Option<u64>) {
    (h.app.session.selection.ids.iter().map(|p| p.0).collect(), h.app.session.selection.active.map(|p| p.0))
}

/// A spot after the last photo of the grid: scroll to the end, then just below the last row.
fn below_last_row(h: &mut Headless) -> Pos2 {
    let grid = scroll_to_end(h);
    let last_row =
        h.app.widgets.iter().filter(|(w, r)| w.starts_with("thumb:") && r.intersects(grid)).map(|(_, r)| r.bottom()).fold(f32::MIN, f32::max);
    let spot = pos2(grid.center().x, last_row + 12.0);
    assert!(grid.contains(spot) && spot.y < grid.bottom(), "a spot below the last row is in the grid: {spot:?} in {grid:?}");
    spot
}

fn scroll_to_end(h: &mut Headless) -> Rect {
    let over = rect(h, "grid:scroll").expect("the grid").center();
    let r = h.request("ui.move", json!({"x": over.x, "y": over.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..60 {
        let r = h.request("ui.scroll", json!({"dy": -400.0}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    }
    rect(h, "grid:scroll").expect("the grid")
}

/// Right of the last photo, in the last row (the photo count does not fill the row, else the test says so).
fn right_of_last_photo(h: &mut Headless) -> Pos2 {
    let grid = scroll_to_end(h);
    let cells: Vec<Rect> = h.app.widgets.iter().filter(|(w, r)| w.starts_with("thumb:") && r.intersects(grid)).map(|(_, r)| *r).collect();
    let bottom = cells.iter().map(|r| r.bottom()).fold(f32::MIN, f32::max);
    let last = cells.iter().filter(|r| r.bottom() >= bottom - 0.5).max_by(|a, b| a.right().total_cmp(&b.right())).expect("a last row");
    let spot = pos2(last.right() + 12.0, last.center().y);
    assert!(spot.x < grid.right() - 20.0, "room right of the last photo: {spot:?} in {grid:?}");
    spot
}

#[test]
fn a_grid_click_below_the_last_row_clears_the_selection_and_the_active_photo() {
    let mut h = library();
    let ids = three(&mut h);
    select(&mut h, &ids, ids[1]);
    assert_eq!(state(&h).0.len(), 3);
    let spot = below_last_row(&mut h);
    click(&mut h, spot, json!({}));
    assert_eq!(state(&h), (vec![], None));
}

/// While a text field is being typed in, that click only ends the edit.
#[test]
fn a_grid_click_on_empty_space_while_typing_keeps_the_selection() {
    let mut h = library();
    let ids = three(&mut h);
    select(&mut h, &ids, ids[1]);
    let spot = below_last_row(&mut h);
    let r = h.request("ui.clickWidget", json!({"id": "field:search"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.view.ctx.text_edit_focused(), "the search field has the keys");
    let before = state(&h);
    click(&mut h, spot, json!({}));
    assert!(!h.view.ctx.text_edit_focused(), "the click ends the edit");
    assert_eq!(state(&h), before, "and keeps the selection");
    click(&mut h, spot, json!({}));
    assert_eq!(state(&h), (vec![], None), "the next click clears it");
}

#[test]
fn a_grid_click_right_of_the_last_photo_clears_the_selection_and_the_active_photo() {
    let mut h = library();
    let ids = three(&mut h);
    select(&mut h, &ids, ids[1]);
    let spot = right_of_last_photo(&mut h);
    click(&mut h, spot, json!({}));
    assert_eq!(state(&h), (vec![], None));
}

#[test]
fn a_grid_click_on_the_picture_of_a_selected_photo_makes_it_active_and_keeps_all_three() {
    let mut h = library();
    let ids = three(&mut h);
    select(&mut h, &ids, ids[0]);
    let cell = rect(&h, &format!("thumb:{}", ids[1])).expect("cell");
    click(&mut h, cell.center(), json!({}));
    assert_eq!(state(&h).0.len(), 3, "all three stay selected");
    assert_eq!(state(&h).1, Some(ids[1]), "the clicked photo is active");
}

fn square_library() -> Headless {
    let mut h = library();
    exec(&mut h, "view.squareGrid", json!({}));
    h
}

#[test]
fn a_grid_click_on_the_frame_of_a_selected_non_active_photo_selects_it_alone() {
    let mut h = square_library();
    let ids = three(&mut h);
    select(&mut h, &ids, ids[0]);
    let cell = rect(&h, &format!("thumb:{}", ids[2])).expect("cell");
    click(&mut h, cell.min + egui::vec2(1.0, 1.0), json!({}));
    assert_eq!(state(&h), (vec![ids[2]], Some(ids[2])));
}

#[test]
fn a_grid_click_on_the_frame_of_the_active_photo_changes_nothing() {
    let mut h = square_library();
    let ids = three(&mut h);
    select(&mut h, &ids, ids[1]);
    let cell = rect(&h, &format!("thumb:{}", ids[1])).expect("cell");
    click(&mut h, cell.min + egui::vec2(1.0, 1.0), json!({}));
    assert_eq!(state(&h), (ids.clone(), Some(ids[1])));
}

#[test]
fn a_press_that_becomes_a_drag_on_empty_space_keeps_the_selection() {
    let mut h = library();
    let ids = three(&mut h);
    select(&mut h, &ids[..2], ids[1]);
    let before = h.app.session.selection.ids.clone();
    let spot = below_last_row(&mut h);
    let r = h.request("ui.drag", json!({"x": spot.x, "y": spot.y, "toX": spot.x + 40.0, "toY": spot.y + 10.0, "steps": 8}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.selection.ids, before, "a drag from empty space leaves the selection");
}

#[test]
fn a_click_on_a_date_header_keeps_its_behaviour() {
    let mut h = library();
    let ids = three(&mut h);
    select(&mut h, &ids[..1], ids[0]);
    let header = h.app.widgets.iter().find(|(w, _)| w.starts_with("group:")).map(|(w, r)| (w.clone(), *r)).expect("a date header on screen");
    click(&mut h, header.1.center(), json!({}));
    let selected: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
    assert_eq!(selected, [ids[0]], "a click on the date header ({}) selects its group", header.0);
}

/// While a text field is being typed in, that click only ends the edit.
#[test]
fn a_click_on_a_date_header_while_typing_keeps_the_selection() {
    let mut h = library();
    let ids = three(&mut h);
    select(&mut h, &ids, ids[1]);
    let header = h.app.widgets.iter().find(|(w, _)| w.starts_with("group:")).map(|(_, r)| r.center()).expect("a date header on screen");
    let r = h.request("ui.clickWidget", json!({"id": "field:search"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.view.ctx.text_edit_focused(), "the search field has the keys");
    let before = state(&h);
    click(&mut h, header, json!({}));
    assert!(!h.view.ctx.text_edit_focused(), "the click ends the edit");
    assert_eq!(state(&h), before, "and keeps the selection");
}

#[test]
fn deselect_all_still_clears_the_selection_and_the_active_photo() {
    let mut h = library();
    let ids = three(&mut h);
    select(&mut h, &ids[..2], ids[1]);
    let r = exec(&mut h, "library.selectNone", json!({}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(state(&h), (vec![], None));
}

// ---- the filmstrip

/// The filmstrip of the loupe (Library) or Develop, in a window wide enough to leave room after the last photo.
fn film(compact: bool, module: &str) -> Headless {
    let mut h = library_in([6000.0, 1400.0], compact);
    exec(&mut h, module, json!({}));
    if module == "module.library" {
        exec(&mut h, "view.detail", json!({}));
    }
    let ids = three(&mut h);
    assert!(rect(&h, &format!("film:{}", ids[0])).is_some(), "the filmstrip is on screen");
    h
}

fn film_cells(h: &Headless) -> Vec<Rect> {
    h.app.widgets.iter().filter(|(w, _)| w.strip_prefix("film:").is_some_and(|n| n.parse::<u64>().is_ok())).map(|(_, r)| *r).collect()
}

fn click_after_the_last_cell_clears(compact: bool) {
    for module in ["module.library", "module.develop"] {
        let mut h = film(compact, module);
        let ids = three(&mut h);
        select(&mut h, &ids, ids[1]);
        let strip = rect(&h, "filmstrip").expect("strip");
        let cells = film_cells(&h);
        let last = cells.iter().map(|r| r.right()).fold(f32::MIN, f32::max);
        let y = cells.first().map_or(strip.center().y, |r| r.center().y);
        assert!(last + 20.0 < strip.right(), "{module}: room after the last photo ({last} in {strip:?})");
        click(&mut h, pos2(last + 20.0, y), json!({}));
        assert_eq!(state(&h), (vec![], None), "{module}: a click after the last photo clears");
    }
}

/// While a text field is being typed in, that click only ends the edit.
#[test]
fn a_filmstrip_click_after_the_last_cell_while_typing_keeps_the_selection() {
    for compact in [true, false] {
        let mut h = film(compact, "module.library");
        let ids = three(&mut h);
        select(&mut h, &ids, ids[1]);
        let cells = film_cells(&h);
        let last = cells.iter().map(|r| r.right()).fold(f32::MIN, f32::max);
        let y = cells.first().expect("cells").center().y;
        let r = h.request("ui.clickWidget", json!({"id": "field:search"}), T);
        assert_eq!(r["ok"], true, "compact {compact}: {r}");
        h.settle(SETTLE);
        assert!(h.view.ctx.text_edit_focused(), "compact {compact}: the search field has the keys");
        let before = state(&h);
        click(&mut h, pos2(last + 20.0, y), json!({}));
        assert!(!h.view.ctx.text_edit_focused(), "compact {compact}: the click ends the edit");
        assert_eq!(state(&h), before, "compact {compact}: and keeps the selection");
    }
}

#[test]
fn a_compact_filmstrip_click_after_the_last_cell_clears_the_selection() {
    click_after_the_last_cell_clears(true);
}

#[test]
fn a_classic_filmstrip_click_after_the_last_cell_clears_the_selection() {
    click_after_the_last_cell_clears(false);
}

fn film_frame_click(h: &mut Headless, id: u64) {
    let cell = rect(h, &format!("film:{id}")).expect("cell");
    click(h, cell.min + egui::vec2(1.0, 1.0), json!({}));
}

fn the_filmstrip_clicks_follow_lightroom_classic(compact: bool) {
    for module in ["module.library", "module.develop"] {
        let mut h = film(compact, module);
        let ids = three(&mut h);
        // the picture of a selected photo: 3 stay selected, that photo is active
        select(&mut h, &ids, ids[0]);
        let cell = rect(&h, &format!("film:{}", ids[2])).expect("cell");
        click(&mut h, cell.center(), json!({}));
        assert_eq!(state(&h), (ids.clone(), Some(ids[2])), "{module}: picture click");
        // e1: the frame of a selected, non-active photo: that photo alone
        select(&mut h, &ids, ids[0]);
        film_frame_click(&mut h, ids[2]);
        assert_eq!(state(&h), (vec![ids[2]], Some(ids[2])), "{module}: e1");
        // e2: the gap midpoint between two cells hits the frame of one of them: that photo alone
        select(&mut h, &ids, ids[2]);
        let (l, r) = (rect(&h, &format!("film:{}", ids[0])).expect("cell"), rect(&h, &format!("film:{}", ids[1])).expect("cell"));
        click(&mut h, pos2((l.right() + r.left()) / 2.0, l.center().y), json!({}));
        let (sel, _) = state(&h);
        assert!(sel.len() == 1 && (sel[0] == ids[0] || sel[0] == ids[1]), "{module}: e2: {sel:?}");
        // e3: the frame of an unselected photo: that photo alone
        select(&mut h, &ids, ids[0]);
        let other = h
            .app
            .session
            .visible_cloned()
            .iter()
            .map(|p| p.0)
            .find(|id| !ids.contains(id) && rect(&h, &format!("film:{id}")).is_some())
            .expect("a fourth photo");
        film_frame_click(&mut h, other);
        assert_eq!(state(&h), (vec![other], Some(other)), "{module}: e3");
        // e4: the frame of the active photo: nothing changes
        select(&mut h, &ids, ids[1]);
        film_frame_click(&mut h, ids[1]);
        assert_eq!(state(&h), (ids.clone(), Some(ids[1])), "{module}: e4");
    }
}

#[test]
fn a_compact_filmstrip_clicks_follow_lightroom_classic() {
    the_filmstrip_clicks_follow_lightroom_classic(true);
}

#[test]
fn a_classic_filmstrip_clicks_follow_lightroom_classic() {
    the_filmstrip_clicks_follow_lightroom_classic(false);
}
