//! Headless tests of a click on the grid's empty space (B-8125): below the last row, or in the gap
//! beside a photo. It clears the selection and the active photo, with or without a modifier; a click
//! on a photo or a date header keeps its own behaviour; a press that becomes a drag clears nothing.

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

/// The demo library in the grid, with nothing selected yet.
fn library() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 1400.0], 1.0);
    let first = h.app.session.visible_cloned()[0].0;
    exec(&mut h, "library.select", json!({"ids": [first]}));
    exec(&mut h, "module.library", json!({}));
    exec(&mut h, "view.photoGrid", json!({}));
    // by capture day, so that the grid draws its date headers
    exec(&mut h, "library.sort", json!({"key": "captureDate", "group": "day"}));
    assert!(rect(&h, "grid:scroll").is_some(), "the grid is on screen");
    h
}

/// A spot in the grid's visible part that no photo or date header covers: a gap between the photos.
fn empty_spot(h: &Headless) -> Pos2 {
    let grid = rect(h, "grid:scroll").expect("the grid");
    let taken: Vec<Rect> = h.app.widgets.iter().filter(|(w, _)| w.starts_with("thumb:") || w.starts_with("group:")).map(|(_, r)| *r).collect();
    // below the pinned date header at the top
    let mut y = grid.top() + 60.0;
    while y < grid.bottom() - 2.0 {
        let mut x = grid.left() + 2.0;
        while x < grid.right() - 20.0 {
            let p = pos2(x, y);
            if !taken.iter().any(|r| r.contains(p)) {
                return p;
            }
            x += 3.0;
        }
        y += 3.0;
    }
    panic!("no empty spot in the grid");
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

#[test]
fn a_click_on_empty_space_clears_the_selection_and_the_active_photo_with_any_modifier() {
    let mut h = library();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    for modifiers in [json!({}), json!({"cmd": true}), json!({"shift": true}), json!({"ctrl": true}), json!({"alt": true})] {
        select(&mut h, &ids[..2], ids[1]);
        assert_eq!(h.app.session.selection.ids.len(), 2, "two photos selected before the click");
        let spot = empty_spot(&h);
        click(&mut h, spot, modifiers.clone());
        assert!(h.app.session.selection.ids.is_empty(), "a click on empty space ({modifiers}) clears the selection");
        assert_eq!(h.app.session.selection.active, None, "and the active photo ({modifiers})");
    }
}

#[test]
fn a_click_on_a_photo_still_selects_that_photo_alone() {
    let mut h = library();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    select(&mut h, &ids[..2], ids[0]);
    // a photo that isn't selected, clear of the pinned date header at the top of the grid
    let grid = rect(&h, "grid:scroll").expect("the grid");
    let (cell, id) = h
        .app
        .widgets
        .iter()
        .filter_map(|(w, r)| w.strip_prefix("thumb:").map(|id| (*r, id.parse::<u64>().unwrap())))
        .find(|(r, id)| !ids[..2].contains(id) && r.center().y > grid.top() + crate::panels::grid::HEADER_H && r.bottom() < grid.bottom())
        .expect("a photo below the header on screen");
    click(&mut h, cell.center(), json!({}));
    assert_eq!(h.app.session.selection.ids, [lcc_catalog::PhotoId(id)], "the click selects that photo alone");
    assert_eq!(h.app.session.selection.active.map(|p| p.0), Some(id));
}

#[test]
fn a_click_on_a_date_header_keeps_its_behaviour() {
    let mut h = library();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    select(&mut h, &ids[..1], ids[0]);
    let header = h.app.widgets.iter().find(|(w, _)| w.starts_with("group:")).map(|(w, r)| (w.clone(), *r)).expect("a date header on screen");
    click(&mut h, header.1.center(), json!({}));
    // the first date group is the first photo of the list (its only photo here): the click selects it
    let selected: Vec<u64> = h.app.session.selection.ids.iter().map(|p| p.0).collect();
    assert_eq!(selected, [ids[0]], "a click on the date header ({}) selects its group", header.0);
}

/// Below the last row, in the strip the content adds under the photos: the scroll area's background
/// takes the click there too, and clears the selection.
#[test]
fn a_click_below_the_last_row_clears_the_selection() {
    let mut h = library();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    select(&mut h, &ids[..2], ids[0]);
    // scroll to the bottom of the shoot, a notch at a time, with the pointer over the grid
    let over = rect(&h, "grid:scroll").expect("the grid").center();
    let r = h.request("ui.move", json!({"x": over.x, "y": over.y}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..60 {
        let r = h.request("ui.scroll", json!({"dy": -400.0}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    }
    let grid = rect(&h, "grid:scroll").expect("the grid");
    let last_row =
        h.app.widgets.iter().filter(|(w, r)| w.starts_with("thumb:") && r.intersects(grid)).map(|(_, r)| r.bottom()).fold(f32::MIN, f32::max);
    let spot = pos2(grid.center().x, last_row + 4.0);
    assert!(grid.contains(spot) && spot.y < grid.bottom(), "a spot below the last row is in the grid: {spot:?} in {grid:?}");
    click(&mut h, spot, json!({}));
    assert!(h.app.session.selection.ids.is_empty(), "a click below the last row clears the selection");
}

#[test]
fn a_press_that_becomes_a_drag_on_empty_space_clears_nothing() {
    let mut h = library();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    select(&mut h, &ids[..2], ids[1]);
    let before = h.app.session.selection.ids.clone();
    let spot = empty_spot(&h);
    let r = h.request("ui.drag", json!({"x": spot.x, "y": spot.y, "toX": spot.x + 40.0, "toY": spot.y + 10.0, "steps": 8}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.session.selection.ids, before, "a drag from empty space leaves the selection");
}
