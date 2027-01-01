use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn ask(h: &mut Headless, method: &str, params: Value) -> Value {
    let r = h.request(method, params, T);
    h.settle(SETTLE);
    r
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    ask(h, "engine.execute", json!({"command": command, "params": params}))
}

fn library() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1280.0, 800.0], 1.0);
    assert_eq!(exec(&mut h, "view.modernLayout", json!({"on": true}))["ok"], true);
    exec(&mut h, "view.photoGrid", json!({}));
    h
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn title(h: &Headless, id: u64) -> String {
    h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).map(|p| p.meta.title.clone()).unwrap_or_default()
}

fn type_into(h: &mut Headless, field: &str, text: &str) {
    assert_eq!(ask(h, "ui.clickWidget", json!({"id": field}))["ok"], true, "{field}");
    ask(h, "ui.key", json!({"key": "A", "cmd": true}));
    ask(h, "ui.key", json!({"key": "Backspace"}));
    if !text.is_empty() {
        ask(h, "ui.text", json!({"text": text}));
    }
    ask(h, "ui.key", json!({"key": "Enter"}));
}

#[test]
fn the_info_card_writes_to_every_selected_photo_and_leaves_mixed_values_alone() {
    let mut h = library();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();

    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0], ids[1]], "caption": "same"}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[2]], "caption": "other"}));
    exec(&mut h, "library.select", json!({"ids": ids}));

    ask(&mut h, "ui.clickWidget", json!({"id": "modern:actionsButton"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:infoButton"}));
    assert!(h.app.ui.modern.info && has(&h, "modern:info"), "the card shows");
    type_into(&mut h, "modernInfo:title", "Alps");
    for id in &ids {
        assert_eq!(title(&h, *id), "Alps", "photo {id}");
    }

    let caption = |h: &Headless, id: u64| h.app.session.catalog.photo(lcc_catalog::PhotoId(id)).map(|p| p.meta.caption.clone()).unwrap_or_default();
    assert_eq!((caption(&h, ids[0]), caption(&h, ids[2])), ("same".to_string(), "other".to_string()));

    type_into(&mut h, "modernInfo:keywords", "snow,  peak ,");
    let kw = h.app.session.catalog.photo(lcc_catalog::PhotoId(ids[1])).map(|p| p.meta.keywords.clone()).unwrap_or_default();
    assert!(kw.iter().any(|k| k.ends_with("snow")) && kw.iter().any(|k| k.ends_with("peak")), "{kw:?}");

    exec(&mut h, "panel.info", json!({}));
    assert!(!h.app.ui.modern.info, "panel.info hides the card");
    exec(&mut h, "panel.info", json!({}));
    assert!(h.app.ui.modern.info, "and shows it again");
    assert_eq!(crate::menubar::checked(&h.app, "panel.info"), Some(true));
}

#[test]
fn memories_are_available_from_view_and_the_modern_date_controls_step_days() {
    let mut h = library();
    let command = crate::menus::menu_entries(&h.app).into_iter().find(|entry| entry.id == "library.memories").expect("the View command");
    assert_eq!(command.menu, vec!["View".to_string()]);
    assert_eq!(command.label, "Open On This Day Memories");

    assert_eq!(exec(&mut h, "library.memories", json!({"day": "09-30"}))["ok"], true);
    ask(&mut h, "ui.widgets", json!({}));
    assert!(has(&h, "button:memoriesPrevious") && has(&h, "memories:date") && has(&h, "button:memoriesNext") && has(&h, "button:memoriesSlideshow"));
    assert_eq!(ask(&mut h, "ui.clickWidget", json!({"id": "button:memoriesNext"}))["ok"], true);
    assert_eq!(h.app.session.memories_day(), "10-01");

    // from Develop, the command shows the Library's grid
    exec(&mut h, "library.source", json!({"kind": "all"}));
    let first = h.app.session.visible_cloned()[0].0;
    exec(&mut h, "library.select", json!({"ids": [first]}));
    exec(&mut h, "module.develop", json!({}));
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Develop);
    crate::menubar::run_item(&mut h.app, "library.memories", json!({"day": "09-30"})).unwrap();
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Library);
    assert!(h.app.ui.view.is_grid(), "{:?}", h.app.ui.view);
    assert_eq!(h.app.session.memories_day(), "09-30");
}

/// On This Day's controls are a row of the grid, under its header, in Classic as in Modern: they
/// cover neither the title nor the count, and step the day.
#[test]
fn the_memories_controls_are_a_row_under_the_header_in_every_layout() {
    for modern in [false, true] {
        let mut h = library();
        exec(&mut h, "view.modernLayout", json!({"on": modern}));
        exec(&mut h, "library.memories", json!({"day": "12-31"}));
        ask(&mut h, "ui.widgets", json!({}));
        let r = |h: &Headless, id: &str| {
            h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("{id} (modern {modern})"))
        };
        let (bar, title, count) = (r(&h, "memories:bar"), r(&h, "grid:title"), r(&h, "grid:count"));
        for what in [title, count] {
            assert!(bar.top() >= what.bottom() - 0.5, "modern {modern}: the bar {bar:?} starts under the header {:?} {count:?}", what);
        }
        assert!(bar.bottom() <= h.size.y + 0.5 && bar.left() >= 0.0 && bar.right() <= h.size.x + 0.5, "modern {modern}: {bar:?}");
        for id in ["button:memoriesPrevious", "memories:date", "button:memoriesNext", "button:memoriesSlideshow"] {
            assert!(bar.contains_rect(r(&h, id)), "modern {modern}: {id} sits in the bar");
        }
        // focusing the day field and leaving it as it is changes nothing
        ask(&mut h, "ui.clickWidget", json!({"id": "memories:date"}));
        ask(&mut h, "ui.clickWidget", json!({"id": "memories:bar"}));
        assert_eq!(h.app.session.memories_day(), "12-31", "modern {modern}");
        ask(&mut h, "ui.clickWidget", json!({"id": "button:memoriesNext"}));
        assert_eq!(h.app.session.memories_day(), "01-01", "modern {modern}: over the year's end");
        assert_eq!(exec(&mut h, "library.source", json!({"kind": "all"}))["ok"], true);
        assert!(!has(&h, "memories:bar"), "modern {modern}: gone with the source");
    }
}

#[test]
fn the_search_pill_narrows_the_grid_and_takes_any_text() {
    let mut h = library();
    let all = h.app.session.visible_cloned().len();
    let first = h.app.session.visible_cloned()[0].0;
    exec(&mut h, "photo.setMeta", json!({"ids": [first], "title": "zebracrossing"}));
    assert!(has(&h, "modern:search"));
    type_into(&mut h, "modernSearch", "zebracrossing");
    let n = h.app.session.visible_cloned().len();
    assert!(n >= 1 && n < all, "narrowed: {n} of {all} (filter text {:?}, title {:?})", h.app.session.filter.text, title(&h, first));

    type_into(&mut h, "modernSearch", "\u{0}%%' OR 1=1 --\u{202e}🦀");
    assert!(h.app.session.visible_cloned().len() < all);
    type_into(&mut h, "modernSearch", "");
    assert_eq!(h.app.session.visible_cloned().len(), all, "cleared");

    ask(&mut h, "ui.clickWidget", json!({"id": "modern:search:stars"}));
    assert_eq!(h.app.session.filter.rating, 3);
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:search:stars"}));
    assert_eq!(h.app.session.filter.rating, 0);
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:search:picks"}));
    assert_eq!(h.app.session.filter.flag, Some(lcc_catalog::Flag::Pick));
}

#[test]
fn on_a_phone_the_info_card_is_a_bottom_sheet() {
    let app = crate::LccApp::new(lcc_engine::Session::with_demo(), crate::Services { png: None, ..Default::default() });
    let mut h = crate::headless::Headless::new(app, [412.0, 900.0], 1.0);
    h.app.run("view.modernLayout", serde_json::json!({"on": true})).unwrap();
    h.app.run("view.photoGrid", serde_json::json!({})).unwrap();
    let id = h.app.session.visible_cloned()[0].0;
    h.app.run("library.select", serde_json::json!({"ids": [id]})).unwrap();
    h.app.run("modern.info", serde_json::json!({"on": true})).unwrap();
    h.request("ui.widgets", serde_json::json!({}), std::time::Duration::from_secs(20));
    h.settle(std::time::Duration::from_secs(60));
    let card = h.app.widgets.iter().rev().find(|(w, _)| w == "modern:info").map(|(_, r)| *r).expect("the card");
    assert!(card.width() >= 400.0 && card.bottom() >= 880.0, "a bottom sheet: {card:?}");
    assert!(!h.app.widgets.iter().any(|(w, _)| w == "modernSearch"), "the search pill steps aside");
    let r = h.request("ui.clickWidget", serde_json::json!({"id": "modern:info:close"}), std::time::Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    h.settle(std::time::Duration::from_secs(60));
    assert!(!h.app.ui.modern.info, "✕ closed it");
}

/// The Library on a phone, and where its title (the source picker's button) lies.
fn phone() -> (Headless, egui::Rect) {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [384.0, 832.0], 1.0);
    assert_eq!(exec(&mut h, "view.modernLayout", json!({"on": true}))["ok"], true);
    exec(&mut h, "view.photoGrid", json!({}));
    let title = rect(&h, "button:modernSources").expect("the Library's title");
    (h, title)
}

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

#[test]
fn a_tap_in_settings_does_not_reach_the_library_title_behind_it() {
    let (mut h, title) = phone();
    // another section than the one at the top, which is the one that lies over the title
    exec(&mut h, "app.settings", json!({"tab": "display"}));
    let over = h.app.widgets.iter().find_map(|(w, r)| {
        let key = w.strip_prefix("settings:section:").filter(|k| *k != "display")?;
        let both = r.intersect(title);
        both.is_positive().then(|| (key.to_string(), both.center()))
    });
    let (section, at) = over.expect("a Settings section over the title");
    ask(&mut h, "ui.click", json!({"x": at.x, "y": at.y}));
    let open = match &h.app.ui.dialog {
        Some(crate::state::Dialog::Settings { tab }) => tab.clone(),
        other => panic!("Settings stays open: {other:?}"),
    };
    assert_eq!(crate::settings_screen::section_of(&open), section);
    assert!(!has(&h, "panel:modernSources"), "the Library's list stays shut");
}

#[test]
fn an_open_source_list_does_not_stay_over_settings() {
    let (mut h, _) = phone();
    ask(&mut h, "ui.clickWidget", json!({"id": "button:modernSources"}));
    assert!(has(&h, "panel:modernSources"), "the title still opens the list");
    exec(&mut h, "app.settings", json!({}));
    assert!(!has(&h, "panel:modernSources"));
    assert_eq!(exec(&mut h, "app.settings", json!({}))["ok"], true);
    h.app.ui.dialog = None;
    h.settle(SETTLE);
    assert!(!has(&h, "panel:modernSources"), "nor comes back after it");
}

#[test]
fn a_tap_on_a_menu_over_the_title_is_the_menus_and_the_title_shuts_its_list_again() {
    let (mut h, title) = phone();
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:menu"}));
    let items = rect(&h, "modern:menuItems").expect("the menu");
    let both = items.intersect(title);
    assert!(both.is_positive(), "the menu lies over the title: {items:?}, {title:?}");
    ask(&mut h, "ui.click", json!({"x": both.center().x, "y": both.center().y}));
    assert!(!has(&h, "panel:modernSources"), "the tap is the menu's");

    let (mut h, _) = phone();
    for open in [true, false] {
        ask(&mut h, "ui.clickWidget", json!({"id": "button:modernSources"}));
        assert_eq!(has(&h, "panel:modernSources"), open);
    }
}
