//! A context-click in the Secondary Display opens the photo menu, as in the main window.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn ratings(h: &Headless, ids: &[u64]) -> [u8; 3] {
    [rating(h, ids[0]), rating(h, ids[1]), rating(h, ids[2])]
}

/// The library grid with the Secondary Display in `mode`; the first two photos selected, the first active.
fn with_second(mode: &str) -> (Headless, Vec<u64>) {
    let mut session = lcc_engine::Session::with_demo();
    let ids: Vec<u64> = session.visible_cloned().iter().map(|id| id.0).collect();
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    h.app.ui.settings.import_as_tab = false;
    run(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[0]}));
    run(&mut h, mode, json!({}));
    h.settle(SETTLE);
    (h, ids)
}

fn run(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
}

fn click(h: &mut Headless, widget: &str, button: &str) {
    let r = h.request("ui.clickWidget", json!({"id": widget, "button": button}), T);
    assert_eq!(r["ok"], true, "{widget}: {r}");
    h.settle(SETTLE);
}

fn escape(h: &mut Headless) {
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn open(h: &Headless) -> bool {
    egui::Popup::is_any_open(&h.view.ctx)
}

/// The photo menu's entries on screen.
fn entries(h: &Headless) -> Vec<String> {
    let mut all: Vec<String> = h.app.widgets.iter().filter(|(w, _)| w.starts_with("contextMenu:")).map(|(w, _)| w.clone()).collect();
    all.sort();
    all.dedup();
    all
}

fn selection(h: &Headless) -> (Vec<u64>, Option<u64>) {
    (h.app.session.selection.ids.iter().map(|p| p.0).collect(), h.app.session.active().map(|p| p.0))
}

fn rating(h: &Headless, id: u64) -> u8 {
    h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).map(|p| p.rating).expect("the photo")
}

#[test]
fn a_secondary_grid_cell_opens_the_main_grids_menu() {
    // the main grid's menu first: the Grid is on one display at a time
    let (mut h, ids) = with_second("second.loupe");
    click(&mut h, &format!("thumb:{}", ids[2]), "right");
    let main = entries(&h);
    assert!(main.iter().any(|e| e == "contextMenu:openInDetail"), "the main grid's menu: {main:?}");
    escape(&mut h);
    h.settle(SETTLE);
    assert!(!open(&h));
    run(&mut h, "second.grid", json!({}));
    h.settle(SETTLE);
    click(&mut h, &format!("secondTile:{}", ids[2]), "right");
    assert!(open(&h), "the Secondary Display's cell has a menu");
    assert_eq!(entries(&h), main);
}

#[test]
fn a_secondary_grid_menu_acts_on_an_unselected_photo_alone_and_keeps_the_selection() {
    let (mut h, ids) = with_second("second.grid");
    let before = selection(&h);
    let was = ratings(&h, &ids);
    let new = (was.iter().max().copied().unwrap_or(0) + 1) % 6;
    click(&mut h, &format!("secondTile:{}", ids[2]), "right");
    assert_eq!(selection(&h), before, "the right-click selects nothing");
    click(&mut h, "contextMenu:setRating", "left");
    click(&mut h, &format!("contextMenu:rating:{new}"), "left");
    assert_eq!(ratings(&h, &ids), [was[0], was[1], new], "the clicked photo only");
    assert_eq!(selection(&h), before);
}

#[test]
fn a_secondary_grid_menu_on_a_selected_photo_acts_on_the_selection() {
    let (mut h, ids) = with_second("second.grid");
    let before = selection(&h);
    let was = ratings(&h, &ids);
    let new = (was.iter().max().copied().unwrap_or(0) + 1) % 6;
    click(&mut h, &format!("secondTile:{}", ids[1]), "right");
    assert_eq!(selection(&h), before, "the right-click leaves the active photo");
    click(&mut h, "contextMenu:setRating", "left");
    click(&mut h, &format!("contextMenu:rating:{new}"), "left");
    assert_eq!(ratings(&h, &ids), [new, new, was[2]], "the selection");
}

#[test]
fn the_secondary_filmstrip_and_views_open_the_photo_menu() {
    for mode in ["second.loupe", "second.live", "second.locked", "second.compare", "second.survey"] {
        let (mut h, ids) = with_second(mode);
        click(&mut h, "view:secondWindow", "right");
        assert!(!entries(&h).is_empty(), "{mode}: the view's menu");
        escape(&mut h);
        h.settle(SETTLE);
        click(&mut h, &format!("secondFilm:{}", ids[2]), "right");
        assert!(!entries(&h).is_empty(), "{mode}: the filmstrip's menu");
    }
}

#[test]
fn the_secondary_slideshow_has_no_menu() {
    let (mut h, _) = with_second("second.slideshow");
    click(&mut h, "view:secondWindow", "right");
    assert!(!open(&h));
}

/// A real Secondary Display gets its input without the click-away shield the main window has, so the window's contents are
/// drawn here alone, in a context of their own.
struct Bare {
    ctx: egui::Context,
    app: LccApp,
    time: f64,
}

impl Bare {
    fn frame(&mut self, events: Vec<egui::Event>) {
        self.time += 0.1;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0, 640.0));
        let input = egui::RawInput { screen_rect: Some(screen), time: Some(self.time), events, ..Default::default() };
        let app = &mut self.app;
        let mut out = self.ctx.run_ui(input, |ui| crate::panels::second::body(app, ui));
        out.textures_delta.clear();
        self.app.widgets = crate::widgets::take_registry(&self.ctx);
    }

    fn click(&mut self, at: egui::Pos2, button: egui::PointerButton) {
        let press = |pressed| egui::Event::PointerButton { pos: at, button, pressed, modifiers: egui::Modifiers::NONE };
        self.frame(vec![egui::Event::PointerMoved(at)]);
        self.frame(vec![press(true)]);
        self.frame(vec![press(false)]);
        self.frame(vec![]);
    }

    fn at(&self, widget: &str) -> egui::Pos2 {
        self.app.widgets.iter().find(|(w, _)| w == widget).map(|(_, r)| r.center()).unwrap_or_else(|| panic!("{widget}"))
    }
}

#[test]
fn a_click_away_from_a_menu_on_the_secondary_display_does_nothing_else() {
    let mut session = lcc_engine::Session::with_demo();
    let ids: Vec<u64> = session.visible_cloned().iter().map(|id| id.0).collect();
    let mut app = LccApp::new(session, Services { png: None, ..Default::default() });
    app.ui.second_window = true;
    app.ui.second_mode = crate::module::SecondMode::Grid;
    let mut b = Bare { ctx: egui::Context::default(), app, time: 0.0 };
    b.frame(vec![]);
    b.frame(vec![]);
    let menu_at = b.at(&format!("secondTile:{}", ids[0]));
    let away = b.at(&format!("secondTile:{}", ids[ids.len() - 1]));
    let loupe_button = b.at("secondMode:loupe");
    for target in [away, loupe_button] {
        b.click(menu_at, egui::PointerButton::Secondary);
        assert!(egui::Popup::is_any_open(&b.ctx), "the menu is open");
        let before = b.app.session.active();
        b.click(target, egui::PointerButton::Primary);
        assert!(!egui::Popup::is_any_open(&b.ctx), "the click away closes it");
        assert_eq!(b.app.session.active(), before, "and selects nothing");
        assert_eq!(b.app.ui.second_mode, crate::module::SecondMode::Grid, "and presses nothing");
    }
    b.click(menu_at, egui::PointerButton::Secondary);
    assert!(egui::Popup::is_any_open(&b.ctx), "the menu is open");
    let press = |pressed| egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
    b.frame(vec![press(true)]);
    b.frame(vec![press(false)]);
    assert!(!egui::Popup::is_any_open(&b.ctx), "Esc closes it");
    b.click(away, egui::PointerButton::Primary);
    assert_eq!(b.app.session.active().map(|p| p.0), ids.last().copied(), "the next click acts");
}

#[test]
fn escape_and_a_click_away_close_a_secondary_menu_and_do_nothing_else() {
    let (mut h, ids) = with_second("second.grid");
    let before = selection(&h);
    click(&mut h, &format!("secondTile:{}", ids[2]), "right");
    assert!(open(&h), "the menu is open");
    escape(&mut h);
    assert!(!open(&h), "Esc closes the menu");
    click(&mut h, &format!("secondTile:{}", ids[2]), "right");
    assert!(open(&h), "the menu is open again");
    click(&mut h, &format!("secondTile:{}", ids[ids.len() - 1]), "left");
    assert!(!open(&h), "the click away closes it");
    assert_eq!(selection(&h), before, "and selects nothing");
}

/// Sets one rating, different from all these photos have, from the open menu; returns it.
fn rate_from_menu(h: &mut Headless, was: [u8; 3]) -> u8 {
    let new = (was.iter().max().copied().unwrap_or(0) + 1) % 6;
    click(h, "contextMenu:setRating", "left");
    click(h, &format!("contextMenu:rating:{new}"), "left");
    new
}

/// Compare and Survey narrow a mark to the active photo; the Secondary Display's grid acts on the selection all the same.
#[test]
fn a_secondary_grid_menu_acts_on_the_selection_while_the_main_window_compares() {
    for view in ["view.compare", "view.survey"] {
        let (mut h, ids) = with_second("second.grid");
        run(&mut h, view, json!({}));
        h.settle(SETTLE);
        let (before, was) = (selection(&h), ratings(&h, &ids));
        click(&mut h, &format!("secondTile:{}", ids[1]), "right");
        assert_eq!(selection(&h), before, "{view}: the right-click leaves the active photo");
        let new = rate_from_menu(&mut h, was);
        assert_eq!(ratings(&h, &ids), [new, new, was[2]], "{view}: the selection");
    }
}

/// While the main window compares, a menu on a Secondary Display photo names that photo, as the main window's does.
#[test]
fn a_secondary_locked_photos_menu_acts_on_it_while_the_main_window_compares() {
    let (mut h, ids) = with_second("second.loupe");
    run(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[1]}));
    run(&mut h, "second.locked", json!({}));
    run(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[0]}));
    run(&mut h, "view.compare", json!({}));
    run(&mut h, "library.select", json!({"ids": [ids[0], ids[1]], "active": ids[0]}));
    h.settle(SETTLE);
    assert_eq!(h.app.ui.second_locked, Some(ids[1]));
    assert_eq!(selection(&h).1, Some(ids[0]), "the locked photo is selected, not active");
    let was = ratings(&h, &ids);
    click(&mut h, "view:secondWindow", "right");
    let new = rate_from_menu(&mut h, was);
    assert_eq!(ratings(&h, &ids), [was[0], new, was[2]], "the photo on screen");
}

#[test]
fn a_secondary_grid_mark_on_the_selection_auto_advances_as_the_main_grids_does() {
    let after = |second: bool| {
        let (mut h, ids) = with_second("second.loupe");
        run(&mut h, "library.select", json!({"ids": [ids[2]]}));
        h.app.ui.auto_advance = true;
        if second {
            run(&mut h, "second.grid", json!({}));
            h.settle(SETTLE);
        }
        let was = ratings(&h, &ids);
        click(&mut h, &format!("{}:{}", if second { "secondTile" } else { "thumb" }, ids[2]), "right");
        rate_from_menu(&mut h, was);
        selection(&h)
    };
    let main = after(false);
    assert_ne!(main.1, Some(lcc_engine::Session::with_demo().visible_cloned()[2].0), "the main grid moves on");
    assert_eq!(after(true), main);
}
