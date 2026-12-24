//! Shift+arrows extend the selection wherever photos are shown: the primary grid (see `tests_grid`), the Secondary
//! Display's grid, and the views that show one photo at a time, which take the row width of the grid that applies.

use std::time::Duration;

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::headless::Headless;
use crate::panels::grid::vertical_neighbor;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(30);
const SETTLE: Duration = Duration::from_secs(120);

fn library(photos: u64, view: ViewMode) -> Headless {
    let app = LccApp::new(crate::tests_grid::library_of(photos), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.app.session.execute("library.sort", &json!({"group": "auto"})).expect("sort");
    h.app.ui.view = view;
    h.app.ui.thumb_size = 160.0;
    h.settle(SETTLE);
    h
}

fn run(h: &mut Headless, command: &str) {
    h.app.run(command, json!({})).unwrap_or_else(|e| panic!("{command}: {e}"));
    h.settle(SETTLE);
}

fn select(h: &mut Headless, id: PhotoId) {
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id.0]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn shift(h: &mut Headless, key: &str) {
    let r = h.request("ui.key", json!({"key": key, "shift": true}), T);
    assert_eq!(r["ok"], true, "Shift+{key}: {r}");
    h.settle(SETTLE);
}

/// The selection as the photos' positions in the visible list, sorted, and the active one's position.
fn at(h: &mut Headless) -> (Vec<usize>, Option<usize>) {
    let vis = h.app.session.visible_cloned();
    let pos = |id: &PhotoId| vis.iter().position(|p| p == id).expect("a selected photo is in view");
    let mut ids: Vec<usize> = h.app.session.selection.ids.iter().map(pos).collect();
    ids.sort_unstable();
    (ids, h.app.session.selection.active.as_ref().map(pos))
}

fn range(from: usize, to: usize) -> Vec<usize> {
    (from..=to).collect()
}

/// The Secondary Display's grid columns, counted from where its tiles are drawn: the tiles of the first row.
fn drawn_columns(h: &Headless) -> usize {
    let tops: Vec<f32> = h.app.widgets.iter().filter(|(w, _)| w.starts_with("secondTile:")).map(|(_, r)| r.top()).collect();
    let first = tops.iter().copied().fold(f32::INFINITY, f32::min);
    tops.iter().filter(|t| (**t - first).abs() < 1.0).count()
}

/// A Detail view with the Secondary Display showing Grid, and the grid's columns as drawn.
fn with_second_grid(photos: u64) -> (Headless, usize) {
    let mut h = library(photos, ViewMode::Detail);
    run(&mut h, "second.grid");
    let cols = drawn_columns(&h);
    assert!(cols >= 3, "the secondary grid draws rows of several tiles: {cols}");
    assert!(h.app.session.visible_cloned().len() > cols * 3, "the library fills more than three rows");
    (h, cols)
}

#[test]
fn the_secondary_grids_columns_the_keys_use_are_the_ones_drawn() {
    let (mut h, cols) = with_second_grid(120);
    let shape = crate::panels::second::grid_shape(&h.app).expect("the grid was drawn");
    assert_eq!(shape.cols, cols, "the recorded columns are the drawn ones");
    // fewer photos, another shape of grid: the record follows the picture
    h.app.run("library.filter", json!({"rating": 5})).expect("filter");
    h.settle(SETTLE);
    let (cols, shape) = (drawn_columns(&h), crate::panels::second::grid_shape(&h.app).expect("still drawn"));
    assert_eq!(shape.cols, cols, "after the filter the recorded columns are the drawn ones");
    assert_eq!(shape.tiles, h.app.session.visible_cloned().len(), "and so are the tiles");
    // the Secondary Display leaves Grid: nothing is recorded for the keys to read
    run(&mut h, "second.loupe");
    assert!(crate::panels::second::grid_shape(&h.app).is_none(), "no grid on screen, no columns");
}

#[test]
fn shift_down_and_up_extend_by_the_secondary_grids_columns() {
    let (mut h, cols) = with_second_grid(120);
    let vis = h.app.session.visible_cloned();
    select(&mut h, vis[1]);
    shift(&mut h, "ArrowDown");
    assert_eq!(at(&mut h), (range(1, 1 + cols), Some(1 + cols)), "Shift+↓ reaches the cell below ({cols} columns)");
    select(&mut h, vis[2 * cols + 1]);
    shift(&mut h, "ArrowUp");
    assert_eq!(at(&mut h), (range(cols + 1, 2 * cols + 1), Some(cols + 1)), "Shift+↑ reaches the cell above ({cols} columns)");
}

#[test]
fn the_secondary_grids_top_and_bottom_rows_step_sideways_and_left_right_step_by_one() {
    let (mut h, cols) = with_second_grid(120);
    let n = h.app.session.visible_cloned().len();
    // the top row: no cell above, so Shift+↑ adds the previous photo
    let vis = h.app.session.visible_cloned();
    select(&mut h, vis[3]);
    shift(&mut h, "ArrowUp");
    assert_eq!(at(&mut h), (vec![2, 3], Some(2)), "Shift+↑ in the top row");
    // the bottom row: no cell below, so Shift+↓ adds the next photo
    let bottom = n - 2;
    assert_eq!(bottom / cols, (n - 1) / cols, "the last row holds two photos at least ({n} photos, {cols} columns)");
    select(&mut h, vis[bottom]);
    shift(&mut h, "ArrowDown");
    assert_eq!(at(&mut h), (vec![bottom, bottom + 1], Some(bottom + 1)), "Shift+↓ in the bottom row");
    select(&mut h, vis[10]);
    shift(&mut h, "ArrowRight");
    assert_eq!(at(&mut h), (vec![10, 11], Some(11)), "Shift+→ adds the next photo");
    shift(&mut h, "ArrowLeft");
    assert_eq!(at(&mut h), (vec![10, 11], Some(10)), "Shift+← from the added photo reaches the one before");
    select(&mut h, vis[10]);
    shift(&mut h, "ArrowLeft");
    assert_eq!(at(&mut h), (vec![9, 10], Some(9)), "Shift+← adds the previous photo");
}

#[test]
fn a_short_last_row_is_reached_to_its_last_photo() {
    let (mut h, cols) = with_second_grid(125);
    let n = h.app.session.visible_cloned().len();
    let short = n % cols;
    assert!(short > 0 && n - short > cols, "{n} photos in {cols} columns leave a short last row");
    // a photo in the row above, right of the last photo's column: the cell below is the last photo
    let from = n - short - 1;
    let vis = h.app.session.visible_cloned();
    select(&mut h, vis[from]);
    shift(&mut h, "ArrowDown");
    assert_eq!(at(&mut h), (range(from, n - 1), Some(n - 1)), "Shift+↓ stops at the last photo of the short row");
}

#[test]
fn shift_down_and_up_use_the_primary_grids_row_when_it_is_the_only_grid() {
    let mut h = library(300, ViewMode::PhotoGrid);
    let lay = h.app.caches.grid.laid_out().expect("grid laid out").clone();
    let vis = h.app.session.visible_cloned();
    let (from, below, above) =
        (lay.rows[1].start, vertical_neighbor(&lay, lay.rows[1].start, true), vertical_neighbor(&lay, lay.rows[1].start, false));
    let (below, above) = (below.expect("a cell below"), above.expect("a cell above"));
    assert!(below - from > 1 && from - above > 1, "rows of several photos");
    select(&mut h, vis[from]);
    h.app.ui.view = ViewMode::Detail;
    h.settle(SETTLE);
    assert!(!h.app.ui.second_window, "the Secondary Display is closed");
    shift(&mut h, "ArrowDown");
    assert_eq!(at(&mut h), (range(from, below), Some(below)), "Shift+↓ reaches the cell the grid's own Shift+↓ reaches");
    select(&mut h, vis[from]);
    shift(&mut h, "ArrowUp");
    assert_eq!(at(&mut h), (range(above, from), Some(above)), "Shift+↑ reaches the cell the grid's own Shift+↑ reaches");
}

#[test]
fn the_secondary_grid_decides_the_row_when_both_displays_show_photos() {
    // the primary grid has been laid out, and the Secondary Display shows Grid too: its columns win
    let mut h = library(300, ViewMode::PhotoGrid);
    run(&mut h, "second.grid");
    h.app.ui.view = ViewMode::Detail;
    h.settle(SETTLE);
    let cols = drawn_columns(&h);
    let primary_row = {
        let lay = h.app.caches.grid.laid_out().expect("the primary grid was laid out").clone();
        vertical_neighbor(&lay, lay.rows[1].start, true).expect("below") - lay.rows[1].start
    };
    assert_ne!(cols, primary_row, "the two grids' rows differ, or this test says nothing");
    let vis = h.app.session.visible_cloned();
    select(&mut h, vis[1]);
    shift(&mut h, "ArrowDown");
    assert_eq!(at(&mut h).1, Some(1 + cols), "the secondary grid's columns, not the primary's row");
}

#[test]
fn shift_left_and_right_extend_by_one_in_every_single_photo_view_as_the_grid_does() {
    // what the grid does is the reference
    let mut h = library(120, ViewMode::PhotoGrid);
    let vis = h.app.session.visible_cloned();
    select(&mut h, vis[5]);
    shift(&mut h, "ArrowRight");
    let in_grid = at(&mut h);
    assert_eq!(in_grid, (vec![5, 6], Some(6)), "the grid's Shift+→");
    for (name, view, module) in [
        ("Loupe", ViewMode::Detail, None),
        ("Develop", ViewMode::Detail, Some("module.develop")),
        ("Compare", ViewMode::Compare, None),
        ("Survey", ViewMode::Survey, None),
        ("Reference", ViewMode::Reference, None),
    ] {
        let mut h = library(120, ViewMode::PhotoGrid);
        if let Some(m) = module {
            run(&mut h, m);
        }
        h.app.ui.view = view;
        h.settle(SETTLE);
        let vis = h.app.session.visible_cloned();
        select(&mut h, vis[5]);
        shift(&mut h, "ArrowRight");
        assert_eq!(at(&mut h), in_grid, "{name}: Shift+→ reaches the photo the grid's does");
        shift(&mut h, "ArrowLeft");
        assert_eq!(at(&mut h).1, Some(5), "{name}: Shift+← steps back to the photo before");
    }
}

#[test]
fn with_no_grid_laid_out_shift_up_and_down_do_nothing_and_left_right_still_extend() {
    // the app opens straight into Develop: no grid was ever laid out for these photos
    let mut h = library(120, ViewMode::Detail);
    run(&mut h, "module.develop");
    assert!(h.app.caches.grid.laid_out().is_none(), "no grid has been laid out");
    assert!(crate::panels::second::grid_shape(&h.app).is_none(), "and the Secondary Display shows none");
    let vis = h.app.session.visible_cloned();
    select(&mut h, vis[20]);
    shift(&mut h, "ArrowDown");
    assert_eq!(at(&mut h), (vec![20], Some(20)), "Shift+↓ has no row to measure");
    shift(&mut h, "ArrowUp");
    assert_eq!(at(&mut h), (vec![20], Some(20)), "Shift+↑ has no row to measure");
    shift(&mut h, "ArrowRight");
    assert_eq!(at(&mut h), (vec![20, 21], Some(21)), "Shift+→ still extends by one");
}

#[test]
fn the_filmstrip_shows_the_extended_selection_and_keeps_the_active_photo_in_view() {
    let mut h = library(400, ViewMode::Detail);
    run(&mut h, "view.compactLayout");
    h.app.ui.filmstrip = true;
    h.settle(SETTLE);
    let vis = h.app.session.visible_cloned();
    select(&mut h, vis[150]);
    for _ in 0..3 {
        shift(&mut h, "ArrowRight");
    }
    assert_eq!(at(&mut h), (range(150, 153), Some(153)), "three Shift+→ from photo 150");
    let widget = |name: String| h.app.widgets.iter().find(|(w, _)| *w == name).map(|(_, r)| *r);
    let strip = widget("filmstrip".into()).expect("the strip is drawn");
    for i in 150..=153 {
        let cell = widget(format!("film:{}", vis[i].0)).unwrap_or_else(|| panic!("the strip draws the cell of selected photo {i}"));
        assert!(strip.contains_rect(cell) || strip.intersects(cell), "photo {i}'s cell is in the strip: {cell:?} in {strip:?}");
    }
    let active = widget(format!("film:{}", vis[153].0)).expect("the active photo's cell");
    assert!(active.left() >= strip.left() - 1.0 && active.right() <= strip.right() + 1.0, "the active photo is in view: {active:?} in {strip:?}");
    assert!(widget("film:count".into()).is_some(), "the strip's count line (which reads '4 selected') is drawn");
}
