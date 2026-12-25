use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn demo(size: [f32; 2]) -> Headless {
    let services = Services { png: None, write_shared: Some(std::sync::Arc::new(|_: &str, _: &[u8]| Ok(()))), ..Default::default() };
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), services);

    app.ui.settings.settings_categories_classic = Some(crate::state::SettingsCategories::Top);
    let mut h = Headless::new(app, size, 1.0);
    h.settle(T);
    h
}

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

fn steps(h: &mut Headless, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn settings(h: &mut Headless, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": "app.settings", "params": params}), T);
    assert_eq!(r["ok"], true, "{r}");
    steps(h, 6);
}

fn open_tab(h: &Headless) -> String {
    match &h.app.ui.dialog {
        Some(Dialog::Settings { tab }) => tab.clone(),
        other => panic!("Settings is not open: {other:?}"),
    }
}

fn shown_tabs() -> Vec<&'static str> {
    crate::panels::settings::shown_tabs().map(|(id, _)| *id).collect()
}

fn pick(h: &mut Headless, id: &str) {
    let widget = format!("button:settingsTab-{id}");
    if rect(h, &widget).is_none() {
        let r = h.request("ui.clickWidget", json!({"id": "button:settingsTabMore"}), T);
        assert_eq!(r["ok"], true, "{id}: More: {r}");
        steps(h, 4);
    }
    let r = h.request("ui.clickWidget", json!({"id": widget}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    steps(h, 6);
}

#[test]
fn classic_settings_is_a_window_with_one_row_of_tabs() {
    let mut h = demo([1920.0, 1080.0]);
    settings(&mut h, json!({"tab": "general"}));
    assert!(rect(&h, "button:settingsTab-general").is_some(), "the General tab");
    assert!(rect(&h, "settings:section:general").is_none(), "no section rail in the window");
    let page = rect(&h, "settings:rows").expect("the page");
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, h.size);
    assert!(screen.contains_rect(page), "{page:?}");
    assert!(page.width() < screen.width() - 100.0, "a window, not the whole screen: {page:?}");

    let tops: Vec<f32> = shown_tabs().iter().filter_map(|id| rect(&h, &format!("button:settingsTab-{id}"))).map(|r| r.top()).collect();
    assert!(tops.len() > 4 && tops.iter().all(|t| (t - tops[0]).abs() < 0.5), "one row: {tops:?}");

    for id in shown_tabs() {
        pick(&mut h, id);
        assert_eq!(open_tab(&h), id, "{id} opened");
        assert!(rect(&h, "button:settingsTabMore").is_none(), "{id}: a tab went under More");
        for tab in shown_tabs() {
            assert!(rect(&h, &format!("button:settingsTab-{tab}")).is_some(), "{id}: {tab} is not in the row");
        }
        let room = rect(&h, "settings:rows").expect("the page's room");
        let page = rect(&h, "settings:page").expect("the page");
        assert!(page.right() <= room.right() + 0.5, "{id}: the page {page:?} is wider than its room {room:?}");
        for w in ["settings:rows", "settings:back", "dialog:title"] {
            let r = rect(&h, w).unwrap_or_else(|| panic!("{id}: no {w}"));
            assert!(screen.contains_rect(r), "{id}: {w} {r:?} runs off the {screen:?} screen");
        }
    }

    let tabs_w = crate::panels::settings::tab_row_width(&h.view.ctx);
    assert!(tabs_w > 0.0 && crate::panels::settings::opens_at(tabs_w).x >= tabs_w);
}

#[test]
fn every_tab_is_reachable_the_window_keeps_its_size_and_reopens_where_it_was() {
    let mut h = demo([1300.0, 860.0]);
    settings(&mut h, json!({"tab": "general"}));
    let page = rect(&h, "settings:rows").expect("the page");
    let close = rect(&h, "settings:back").expect("Close");
    for id in shown_tabs() {
        pick(&mut h, id);
        assert_eq!(open_tab(&h), id, "{id} opened");
        assert_eq!(rect(&h, "settings:rows"), Some(page), "{id}: the page moved or changed size");
        assert_eq!(rect(&h, "settings:back"), Some(close), "{id}: Close moved");
    }

    pick(&mut h, "performance");
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    steps(&mut h, 4);
    assert!(h.app.ui.dialog.is_none(), "Esc closes Settings");
    settings(&mut h, json!({}));
    assert_eq!(open_tab(&h), "performance", "Settings… opens on the tab shown last");
    let r = h.request("ui.clickWidget", json!({"id": "settings:back"}), T);
    assert_eq!(r["ok"], true, "{r}");
    steps(&mut h, 2);
    assert!(h.app.ui.dialog.is_none(), "Close closes");
    let kept = h.app.ui.settings.settings_size;

    settings(&mut h, json!({}));
    steps(&mut h, 4);
    assert_eq!(h.app.ui.settings.settings_size, kept, "reopened at the size it was left at");
    assert_eq!(rect(&h, "settings:rows"), Some(page), "reopened at the same place and size");

    settings(&mut h, json!({"tab": "library"}));
    assert_eq!(open_tab(&h), "folders");

    h.app.ui.dialog = None;
    h.app.ui.modern.enabled = true;
    settings(&mut h, json!({"tab": "general"}));
    assert!(rect(&h, "settings:section:general").is_some(), "the section rail");
}

#[test]
fn a_small_window_keeps_the_tabs_and_close_on_screen() {
    let mut h = demo([700.0, 480.0]);
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, h.size);
    for id in shown_tabs() {
        settings(&mut h, json!({"tab": id}));
        assert_eq!(open_tab(&h), id);
        for w in ["settings:rows".to_string(), "settings:back".to_string(), format!("button:settingsTab-{id}")] {
            let r = rect(&h, &w).unwrap_or_else(|| panic!("{id}: no {w}"));
            assert!(screen.contains_rect(r), "{id}: {w} {r:?} runs off the {screen:?} window");
        }

        assert!(rect(&h, "button:settingsTabMore").is_some(), "{id}: More");
    }
}

#[test]
fn the_tab_row_fits_its_room_and_ignores_nonsense() {
    {
        use crate::panels::settings::fit_tabs;
        let widths = [80.0; 6];
        assert_eq!(fit_tabs(&widths, 0, 1000.0, 50.0), ((0..6).collect(), vec![]));
        let (shown, hidden) = fit_tabs(&widths, 5, 300.0, 50.0);
        assert!(shown.contains(&5) && !hidden.contains(&5), "{shown:?} {hidden:?}");
        assert_eq!(shown.len() + hidden.len(), 6);
        assert!(shown.iter().map(|i| widths[*i]).sum::<f32>() <= 250.0);

        let (shown, _) = fit_tabs(&widths, 2, 0.0, 50.0);
        assert_eq!(shown, vec![2]);
        assert_eq!(fit_tabs(&[], 0, 100.0, 10.0), (vec![], vec![]));
    }

    {
        use crate::panels::settings::window_tab;
        for id in shown_tabs() {
            assert_eq!(window_tab(id), id);
        }
        for section in ["general", "library", "import", "editing", "ai", "display", "sync", "shortcuts", "controls"] {
            assert!(shown_tabs().contains(&window_tab(section)), "{section}");
        }
        assert_eq!(window_tab("nonsense"), "general");
    }

    {
        use crate::dialog_frame::plain_label_width;
        assert_eq!(plain_label_width(170.0, 1200.0), 170.0);
        assert!(plain_label_width(170.0, 400.0) < 170.0);
        assert!(plain_label_width(170.0, 10.0) >= 90.0);
        assert_eq!(plain_label_width(170.0, f32::NAN), 170.0);
    }

    {
        use crate::panels::settings::{DEFAULT_SIZE, chosen_size, opens_at};
        assert_eq!(opens_at(1180.0).x, 1180.0);
        for tabs_w in [300.0, 0.0, f32::NAN, f32::INFINITY] {
            assert_eq!(opens_at(tabs_w), egui::Vec2::from(DEFAULT_SIZE));
        }
        assert_eq!(chosen_size(Some([900.0, 640.0])), None, "the old default is not a choice");
        assert_eq!(chosen_size(Some([1000.0, 700.0])), Some([1000.0, 700.0]));
    }
}

#[test]
fn settings_keeps_the_size_the_user_gives_it_in_either_layout() {
    for dense in [false, true] {
        let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() }), [1600.0, 1000.0], 1.0);
        h.app.ui.settings.compact_layout = dense;
        settings(&mut h, json!({"tab": "general"}));
        steps(&mut h, 6);
        let id = egui::Id::new(crate::settings_screen::LAYER);
        let window = |h: &Headless| h.view.ctx.memory(|m| m.area_rect(id)).expect("Settings");
        assert_eq!(h.app.ui.settings.settings_size, None, "the size it opens at is nobody's choice");
        let open = window(&h);
        let corner = open.right_bottom() - egui::vec2(1.0, 1.0);
        let r = h.request("ui.drag", json!({"x": corner.x, "y": corner.y, "toX": corner.x - 80.0, "toY": corner.y - 200.0}), T);
        assert_eq!(r["ok"], true, "{r}");
        steps(&mut h, 6);
        let given = window(&h);
        assert!(given.width() < open.width() - 50.0 && given.height() < open.height() - 150.0, "{open:?} to {given:?}");
        assert!(h.app.ui.settings.settings_size.is_some());
        // (the row of tabs, wider in another language, doesn't widen it, nor does another tab)
        h.app.ui.language = crate::i18n::Locale::De;
        settings(&mut h, json!({"tab": "performance"}));
        steps(&mut h, 6);
        assert_eq!(window(&h).size(), given.size(), "compact {dense}");
        let close = rect(&h, "settings:back").expect("Close");
        assert!(given.contains_rect(close) && given.bottom() - close.bottom() < 40.0, "Close is at the foot: {close:?} in {given:?}");
        h.app.ui.dialog = None;
        steps(&mut h, 3);
        settings(&mut h, json!({}));
        steps(&mut h, 6);
        assert_eq!(window(&h).size(), given.size(), "and it opens at it again");
    }
}
