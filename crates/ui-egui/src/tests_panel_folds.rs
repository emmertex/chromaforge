//! The side columns' one menu, and Solo Mode and folds kept for each column of each module: in the interface, through
//! the commands, and saved with the catalog.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::{Column, DEVELOP_RIGHT_COLUMN, ModuleId, PanelId, columns};
use crate::panels::classic;
use crate::{LccApp, Services, UiState};

const T: Duration = Duration::from_secs(20);

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    h.step();
    r["result"].clone()
}

fn go(h: &mut Headless, m: ModuleId) {
    run(h, "module.switch", json!({"module": m.key()}));
}

/// Every module entered, with its side columns shown and Develop on its Edit panels.
fn demo(size: [f32; 2]) -> Headless {
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() }), size, 1.0);
    h.settle(Duration::from_secs(120));
    for m in modules() {
        go(&mut h, m);
        run(&mut h, "panel.sides", json!({"show": true}));
        if m == ModuleId::Develop {
            run(&mut h, "panel.edit", json!({}));
        }
    }
    go(&mut h, ModuleId::Library);
    h
}

fn modules() -> Vec<ModuleId> {
    let mut out: Vec<ModuleId> = columns().map(|c| c.module).collect();
    out.dedup();
    out
}

fn column(name: &str) -> Column {
    columns().find(|c| c.name == name).unwrap()
}

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// The widget a panel's header is.
fn header(p: PanelId) -> String {
    match p {
        PanelId::Navigator => "sidebarSection:navigator".into(),
        p if p.is_edit_section() => format!("section:{}", p.key()),
        p => format!("classicPanel:{}", p.key()),
    }
}

fn right_click(h: &mut Headless, at: egui::Pos2) {
    let r = h.request("ui.click", json!({"x": at.x, "y": at.y, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

fn on_header(h: &mut Headless, p: PanelId) {
    let at = rect(h, &header(p)).unwrap().left_center() + egui::vec2(40.0, 0.0);
    right_click(h, at);
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

fn escape(h: &mut Headless) {
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(menu(h).is_empty(), "the menu closed");
}

/// The open column menu's items, top to bottom.
fn menu(h: &Headless) -> Vec<String> {
    let mut rows: Vec<(f32, &str)> = h.app.widgets.iter().filter_map(|(w, r)| w.strip_prefix("columnMenu:").map(|k| (r.top(), k))).collect();
    rows.sort_by(|a, b| a.0.total_cmp(&b.0));
    rows.into_iter().map(|(_, k)| k.to_string()).collect()
}

fn open_of(u: &UiState, c: &Column) -> Vec<PanelId> {
    c.panels.iter().copied().filter(|p| u.panel_open(c.module, *p)).collect()
}

/// Every column's Solo Mode and open panels, but the one named.
fn others(u: &UiState, but: &str) -> Vec<(&'static str, bool, Vec<PanelId>)> {
    columns().filter(|c| c.name != but).map(|c| (c.name, u.solo(c.name), open_of(u, &c))).collect()
}

fn command_ends() -> [&'static str; 3] {
    ["solo", "panel.expandAll", "panel.collapseAll"]
}

#[test]
fn every_panel_header_of_every_module_opens_the_columns_one_menu() {
    for compact in [false, true] {
        let mut h = demo([1500.0, 1300.0]);
        if compact {
            run(&mut h, "view.compactLayout", json!({"on": true}));
        }
        for c in columns() {
            go(&mut h, c.module);
            run(&mut h, "panel.collapseAll", json!({}));
            let drawn: Vec<PanelId> = c.panels.iter().copied().filter(|p| rect(&h, &header(*p)).is_some()).collect();
            assert!(!drawn.is_empty(), "{} (compact {compact})", c.name);
            let mut first: Option<Vec<String>> = None;
            for p in drawn {
                let at = rect(&h, &header(p)).unwrap();
                right_click(&mut h, egui::pos2(at.left() + 40.0, at.center().y));
                let items = menu(&h);
                let (panels, end) = items.split_at(items.len().saturating_sub(3));
                assert_eq!(end, command_ends(), "{}, on {} (compact {compact})", c.name, p.key());
                assert!(panels.contains(&format!("show:{}", p.key())), "{}: {panels:?} lists {}", c.name, p.key());
                assert!(panels.iter().all(|k| k.strip_prefix("show:").and_then(PanelId::parse).is_some_and(|q| c.panels.contains(&q))), "{panels:?}");
                assert_eq!(first.get_or_insert_with(|| items.clone()), &items, "{}: the same on every header", c.name);
                escape(&mut h);
            }
        }
    }
}

#[test]
fn the_menu_hides_and_shows_a_panel_of_the_module_on_show_only() {
    let mut h = demo([1500.0, 1300.0]);
    for c in columns() {
        go(&mut h, c.module);
        run(&mut h, "panel.collapseAll", json!({}));
        let drawn: Vec<PanelId> = c.panels.iter().copied().filter(|p| rect(&h, &header(*p)).is_some()).collect();
        let [on, .., panel] = drawn[..] else { panic!("{}: {drawn:?}", c.name) };
        let other = columns().find(|o| o.module != c.module && o.panels.contains(&panel));
        for shown in [false, true] {
            on_header(&mut h, on);
            click(&mut h, &format!("columnMenu:show:{}", panel.key()));
            assert!(menu(&h).is_empty(), "a pick closes the menu");
            assert_eq!(rect(&h, &header(panel)).is_some(), shown, "{}: {}", c.name, panel.key());
            assert_eq!(!h.app.ui.hidden_panels.contains(&panel), shown);
            if let Some(o) = other {
                go(&mut h, o.module);
                assert!(!h.app.ui.hidden_panels.contains(&panel), "{} is not hidden in {}", panel.key(), o.name);
                go(&mut h, c.module);
            }
        }
    }
}

#[test]
fn solo_mode_is_each_columns_own() {
    let mut h = demo([1500.0, 1300.0]);
    for name in ["develop.left", "library.right", DEVELOP_RIGHT_COLUMN] {
        let c = column(name);
        go(&mut h, c.module);
        // two Edit panels open, which one Solo Mode for both columns would fold down to one
        h.app.ui.only_sections_open(&["light", "detail"]);
        h.step();
        let before = others(&h.app.ui, name);
        let first = c.panels.iter().copied().find(|p| rect(&h, &header(*p)).is_some()).unwrap();
        on_header(&mut h, first);
        click(&mut h, "columnMenu:solo");
        assert!(h.app.ui.solo(name), "{name}");
        assert_eq!(others(&h.app.ui, name), before, "{name}: every other column is as it was");
        assert_eq!(crate::menubar::checked(&h.app, "view.soloSections"), Some(name == DEVELOP_RIGHT_COLUMN), "{name}");
        assert_eq!(crate::menubar::checked(&h.app, "panel.solo"), Some(false), "{name}: Window's item is for both columns");
        run(&mut h, "panel.solo", json!({"side": c.edge.key(), "on": false}));
        assert!(!h.app.ui.solo(name));
    }
    // with no side: both columns, on unless both are
    go(&mut h, ModuleId::Develop);
    run(&mut h, "panel.solo", json!({"side": "left"}));
    run(&mut h, "panel.solo", json!({}));
    assert!(h.app.ui.solo("develop.left") && h.app.ui.solo(DEVELOP_RIGHT_COLUMN));
    assert_eq!(crate::menubar::checked(&h.app, "panel.solo"), Some(true));
    run(&mut h, "panel.solo", json!({}));
    assert!(!h.app.ui.solo("develop.left") && !h.app.ui.solo(DEVELOP_RIGHT_COLUMN));
}

#[test]
fn opening_a_panel_in_solo_mode_folds_the_rest_of_its_column() {
    let mut h = demo([1500.0, 1300.0]);
    let histogram = h.app.ui.histogram;
    for c in columns() {
        go(&mut h, c.module);
        run(&mut h, "panel.expandAll", json!({}));
        run(&mut h, "panel.solo", json!({"side": c.edge.key(), "on": true}));
        run(&mut h, "panel.collapseAll", json!({"side": c.edge.key()}));
        let before = others(&h.app.ui, c.name);
        let drawn: Vec<PanelId> = c.panels.iter().copied().filter(|p| rect(&h, &header(*p)).is_some()).collect();
        for p in drawn {
            // (opened by its header, but for one the panels above have pushed off the window)
            if rect(&h, &header(p)).is_some_and(|r| r.bottom() < 1100.0) {
                click(&mut h, &header(p));
            } else {
                classic::set_open(&mut h.app, p, true);
                h.step();
            }
            assert_eq!(open_of(&h.app.ui, &c), [p], "{}: only {} is open", c.name, p.key());
        }
        assert_eq!(others(&h.app.ui, c.name), before, "{}", c.name);
        run(&mut h, "panel.solo", json!({"side": c.edge.key(), "on": false}));
    }
    assert_eq!(h.app.ui.histogram, histogram, "the histogram takes no part");
}

#[test]
fn collapse_all_and_expand_all_act_on_one_column_of_one_module() {
    let mut h = demo([1500.0, 1300.0]);
    let histogram = h.app.ui.histogram;
    for solo in [false, true] {
        for c in columns() {
            go(&mut h, c.module);
            run(&mut h, "panel.solo", json!({"side": c.edge.key(), "on": solo}));
            let before = others(&h.app.ui, c.name);
            let first = c.panels.iter().copied().find(|p| rect(&h, &header(*p)).is_some()).unwrap();
            for (item, open) in [("panel.collapseAll", vec![]), ("panel.expandAll", c.panels.to_vec())] {
                on_header(&mut h, first);
                click(&mut h, &format!("columnMenu:{item}"));
                assert_eq!(open_of(&h.app.ui, &c), open, "{}: {item} (Solo Mode {solo})", c.name);
                assert_eq!(others(&h.app.ui, c.name), before, "{}: {item} leaves every other column alone", c.name);
            }
        }
    }
    assert_eq!(h.app.ui.histogram, histogram, "the histogram takes no part");
}

#[test]
fn collapse_all_and_expand_all_leave_the_folds_inside_a_panel_alone() {
    let mut h = demo([1500.0, 1300.0]);
    go(&mut h, ModuleId::Develop);
    for id in ["retouch.skin", "retouch.teeth"] {
        if !h.app.ui.flyout_open(id) {
            h.app.ui.toggle_flyout(id);
        }
    }
    let inside = h.app.ui.open_flyouts.clone();
    run(&mut h, "panel.collapseAll", json!({"side": "right"}));
    assert_eq!(h.app.ui.open_flyouts, inside);
    run(&mut h, "panel.expandAll", json!({"side": "right"}));
    assert_eq!(h.app.ui.open_flyouts, inside);
    assert!(h.app.ui.flyout_open("retouch.skin") && !h.app.ui.flyout_open("retouch.blemishes"));
}

#[test]
fn empty_space_opens_the_menu_of_its_column() {
    for compact in [false, true] {
        let mut h = demo([1500.0, 1300.0]);
        if compact {
            run(&mut h, "view.compactLayout", json!({"on": true}));
        }
        for c in columns() {
            go(&mut h, c.module);
            run(&mut h, "panel.collapseAll", json!({}));
            let drawn: Vec<egui::Rect> = c.panels.iter().filter_map(|p| rect(&h, &header(*p))).collect();
            let first = *drawn.iter().min_by(|a, b| a.top().total_cmp(&b.top())).unwrap();
            right_click(&mut h, first.left_center() + egui::vec2(40.0, 0.0));
            let on_header = menu(&h);
            escape(&mut h);
            let last = drawn.iter().map(|r| r.bottom()).fold(0.0, f32::max);
            assert!(last < 1150.0, "{}: room under the last panel", c.name);
            right_click(&mut h, egui::pos2(first.left() + 60.0, last + 60.0));
            assert_eq!(menu(&h), on_header, "{}: below the last panel (compact {compact})", c.name);
            // and its checks work from here (some panels start hidden, so whichever way it was)
            let last = on_header.iter().rev().find_map(|k| k.strip_prefix("show:")).and_then(PanelId::parse).unwrap();
            let was = h.app.ui.hidden_panels.contains(&last);
            click(&mut h, &format!("columnMenu:show:{}", last.key()));
            assert_eq!(h.app.ui.hidden_panels.contains(&last), !was, "{}: {}", c.name, last.key());
            run(&mut h, "panel.show", json!({"panel": last.key(), "visible": !was}));
        }
        // the unused part of an open panel, and the margin beside its rows
        for (module, p) in [(ModuleId::Library, PanelId::QuickDevelop), (ModuleId::Develop, PanelId::Light)] {
            go(&mut h, module);
            run(&mut h, "panel.collapseAll", json!({}));
            classic::set_open(&mut h.app, p, true);
            h.step();
            h.step();
            let head = rect(&h, &header(p)).unwrap();
            on_header(&mut h, p);
            let on_its_header = menu(&h);
            escape(&mut h);
            // (the margin is clear of the edge that resizes the column; a control's click reaches a few points past it,
            // so each looks for a spot that is none's)
            for (part, columns) in [("the margin", 0..1), ("the unused part", 1..8)] {
                let mut spots = (0..40).flat_map(|row| columns.clone().map(move |col| egui::vec2(6.5 + 37.0 * col as f32, 8.0 + 5.0 * row as f32)));
                let items = spots.find_map(|by| {
                    right_click(&mut h, head.left_bottom() + by);
                    let items = menu(&h);
                    escape(&mut h);
                    (!items.is_empty()).then_some(items)
                });
                assert_eq!(items, Some(on_its_header.clone()), "{module:?}: {part} of {} (compact {compact})", p.key());
            }
        }
    }
}

/// A control keeps its own right-click, and the photo area and a tool's panel have no column menu.
#[test]
fn the_menu_opens_only_where_no_control_is() {
    let mut h = demo([1500.0, 1300.0]);
    go(&mut h, ModuleId::Library);
    let row = rect(&h, "source:all").unwrap().center();
    right_click(&mut h, row);
    assert!(menu(&h).is_empty(), "a row of the Catalog panel takes its own click");
    escape(&mut h);
    right_click(&mut h, egui::pos2(750.0, 1000.0));
    assert!(menu(&h).is_empty(), "the photos");
    escape(&mut h);
    go(&mut h, ModuleId::Develop);
    run(&mut h, "panel.crop", json!({}));
    let r = rect(&h, "panel:right_panel").unwrap();
    right_click(&mut h, egui::pos2(r.center().x, r.bottom() - 90.0));
    assert!(menu(&h).is_empty(), "Crop is a tool, not the column of panels");
}

#[test]
fn a_bad_side_is_refused_and_the_import_tab_has_no_panels_to_fold() {
    let mut h = demo([1500.0, 1300.0]);
    let before = others(&h.app.ui, "");
    let refused = |h: &mut Headless, params: Value| {
        for command in ["panel.solo", "panel.expandAll", "panel.collapseAll"] {
            let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
            assert_eq!(r["ok"], false, "{command} {params}: {r}");
        }
    };
    for side in [json!("top"), json!(7), json!(["left"]), json!("")] {
        refused(&mut h, json!({"side": side}));
    }
    go(&mut h, ModuleId::Web);
    refused(&mut h, json!({"side": "left"}));
    go(&mut h, ModuleId::Export);
    refused(&mut h, json!({}));
    assert!(!crate::menus::ui_enabled(&h.app, "panel.solo"), "nothing to be in Solo Mode in Export");
    go(&mut h, ModuleId::Library);
    assert!(crate::menus::ui_enabled(&h.app, "panel.solo"));
    h.app.ui.settings.import_as_tab = true;
    run(&mut h, "view.importTab", json!({}));
    refused(&mut h, json!({}));
    assert!(!crate::menus::ui_enabled(&h.app, "panel.solo"), "Library's columns are behind the Import tab");
    assert_eq!(others(&h.app.ui, ""), before, "nothing folded");
}

#[test]
fn older_settings_keep_their_folds_in_every_module_that_shows_the_panel() {
    let old = json!({
        "module": "library",
        "singlePanel": true,
        "collapsedSidebar": ["panel:catalog", "panel:presets-inline", "panel:bookTemplates", "panel:nope", "panel:light", "byDate"],
        "sectionOpen": {"panel:detail": true, "panel:light": false},
        "layouts": {"library": {"solo": false}, "develop": {"solo": true}, "map": {"solo": false}},
    });
    let u = serde_json::from_value::<UiState>(old).unwrap().sanitized();
    for c in columns() {
        let folded: Vec<PanelId> = c.panels.iter().copied().filter(|p| !p.is_edit_section() && !u.panel_open(c.module, *p)).collect();
        let want: Vec<PanelId> =
            c.panels.iter().copied().filter(|p| matches!(p, PanelId::Catalog | PanelId::Presets | PanelId::BookTemplates)).collect();
        assert_eq!(folded, want, "{}", c.name);
        assert_eq!(u.solo(c.name), matches!(c.module, ModuleId::Library | ModuleId::Develop), "{}", c.name);
    }
    assert!(u.section_open("detail") && !u.section_open("light"), "the Edit panels keep theirs");
    // saved again, the old names are gone and nothing is adopted twice
    let mut saved = serde_json::to_value(&u).unwrap();
    assert!(saved.get("singlePanel").is_none() && saved.get("collapsedSidebar").is_none(), "{saved}");
    assert!(saved["layouts"]["develop"].get("solo").is_none(), "{saved}");
    let again = serde_json::from_value::<UiState>(saved.clone()).unwrap().sanitized();
    assert_eq!(others(&again, ""), others(&u, ""));
    // and a hand-edited `columns` drops what is none, not the file
    saved["columns"] =
        json!({"library.left": {"solo": "yes", "folded": ["folders", "nope", 7, "metadata"]}, "nope.left": {"solo": true}, "map.left": 3});
    let u = serde_json::from_value::<UiState>(saved.clone()).unwrap().sanitized();
    assert_eq!(u.columns.keys().map(String::as_str).collect::<Vec<_>>(), ["library.left"]);
    assert_eq!((u.solo("library.left"), u.columns["library.left"].folded.clone()), (false, vec![PanelId::Folders]));
    saved["columns"] = json!([1]);
    assert!(serde_json::from_value::<UiState>(saved).unwrap().columns.is_empty());
}

// ---- saved with the catalog ----

fn app_on(dir: &std::path::Path, ui: Option<UiState>) -> Headless {
    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() });
    if let Some(ui) = ui {
        app.ui = ui;
    }
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    open(&mut h, dir);
    h
}

fn open(h: &mut Headless, dir: &std::path::Path) {
    h.app.run("app.openLibrary", json!({"path": dir.to_string_lossy()})).unwrap();
    run_for(h, 0.3);
}

fn run_for(h: &mut Headless, secs: f64) {
    let until = h.time + secs;
    while h.time < until {
        h.step();
    }
}

fn saved(dir: &std::path::Path) -> Value {
    lcc_catalog::library::CatalogSettings::load(dir).panels.map_or(Value::Null, |p| p["folds"].clone())
}

fn as_saved(u: &UiState) -> UiState {
    serde_json::from_value::<UiState>(serde_json::to_value(u).unwrap()).unwrap().sanitized()
}

#[test]
fn folds_and_solo_mode_belong_to_the_catalog_and_a_new_one_starts_with_the_last_used_ones() {
    let s = lcc_testkit::TempDir::new("lc-ui-folds");
    let (a, b) = (s.join("a"), s.join("b"));
    let mut h = app_on(&a, None);
    run_for(&mut h, 1.2);
    assert_eq!(saved(&a), Value::Null, "nothing is written until something is folded");
    go(&mut h, ModuleId::Library);
    classic::set_open(&mut h.app, PanelId::Catalog, false);
    run(&mut h, "panel.solo", json!({"side": "right", "on": true}));
    // Solo Mode with everything expanded comes back as it was too (Develop itself needs a photo)
    h.app.ui.set_solo(DEVELOP_RIGHT_COLUMN, true);
    h.app.ui.fold_column(&column(DEVELOP_RIGHT_COLUMN), true);
    run_for(&mut h, 1.2);
    let of_a = others(&h.app.ui, "");
    assert_eq!(saved(&a)["library.left"]["open"]["catalog"], false);
    assert_eq!(saved(&a)["library.right"]["solo"], true);

    // another catalog, new: it starts from what was there, and what is folded in it is its own
    open(&mut h, &b);
    assert_eq!(others(&h.app.ui, ""), of_a, "a new catalog starts with the last-used one's folds");
    go(&mut h, ModuleId::Library);
    run(&mut h, "panel.expandAll", json!({"side": "left"}));
    run(&mut h, "panel.solo", json!({"side": "right", "on": false}));
    h.app.ui.fold_column(&column(DEVELOP_RIGHT_COLUMN), false);
    run_for(&mut h, 1.2);
    let of_b = others(&h.app.ui, "");
    assert_ne!(of_a, of_b);
    open(&mut h, &a);
    assert_eq!(others(&h.app.ui, ""), of_a, "the first catalog's are back");
    open(&mut h, &b);
    assert_eq!(others(&h.app.ui, ""), of_b, "and the second's");

    // after a restart: from the settings file, and in each catalog
    let ui = as_saved(&h.app.ui);
    assert_eq!(others(&ui, ""), of_b);
    drop(h);
    let h = app_on(&a, Some(ui));
    assert_eq!(others(&h.app.ui, ""), of_a, "the catalog's own win over the last-used ones");
}

#[test]
fn a_fold_just_before_quitting_is_saved_and_is_no_change_to_back_up() {
    let s = lcc_testkit::TempDir::new("lc-ui-folds-quit");
    let a = s.join("a");
    let mut h = app_on(&a, None);
    run_for(&mut h, 1.2);
    let marked =
        || -> Vec<Option<Vec<u8>>> { lcc_catalog::library_files::marked_files().map(|(name, _)| std::fs::read(a.join(name)).ok()).collect() };
    let before = marked();
    go(&mut h, ModuleId::Library);
    let steps = h.app.session.undo.len();
    h.app.run("panel.collapseAll", json!({"side": "right"})).unwrap();
    crate::panel_widths::flush(&mut h.app);
    assert_eq!(saved(&a)["library.right"]["open"]["metadata"], false);
    assert_eq!(marked(), before, "the files a backup is for are as they were");
    assert_eq!(h.app.session.undo.len(), steps, "and folding is no step");
}

#[test]
fn hostile_folds_in_a_catalog_are_dropped_one_by_one() {
    let s = lcc_testkit::TempDir::new("lc-ui-folds-hostile");
    let a = s.join("a");
    drop(app_on(&a, None));
    for folds in [json!(7), json!([]), Value::Null, json!("folds")] {
        set_folds(&a, folds);
        let h = app_on(&a, None);
        assert_eq!(others(&h.app.ui, ""), others(&UiState::default(), ""));
    }
    set_folds(
        &a,
        json!({
            "library.left": {"solo": "on", "open": {"catalog": false, "folders": "no", "nope": false, "metadata": false}},
            "library.right": {"solo": true, "open": 3},
            "map.left": [],
            "nowhere.left": {"solo": true},
        }),
    );
    let mut h = app_on(&a, None);
    let folded = |h: &Headless, name: &str| -> Vec<PanelId> {
        let c = column(name);
        c.panels.iter().copied().filter(|p| !h.app.ui.panel_open(c.module, *p)).collect()
    };
    assert_eq!((h.app.ui.solo("library.left"), folded(&h, "library.left")), (false, vec![PanelId::Catalog]));
    assert_eq!((h.app.ui.solo("library.right"), folded(&h, "library.right")), (true, vec![]));
    assert_eq!((h.app.ui.solo("map.left"), folded(&h, "map.left")), (false, vec![]));
    go(&mut h, ModuleId::Library);
    classic::set_open(&mut h.app, PanelId::Folders, false);
    run_for(&mut h, 1.2);
    assert!(saved(&a).get("nowhere.left").is_none(), "{}", saved(&a));
}

fn set_folds(dir: &std::path::Path, folds: Value) {
    let mut settings = lcc_catalog::library::CatalogSettings::load(dir);
    settings.panels = Some(json!({"folds": folds}));
    settings.save(dir).unwrap();
}

/// Scripts from before the columns had Solo Modes of their own switch it by its old name, for the module on show.
#[test]
fn a_script_turns_solo_mode_on_and_off_by_its_old_name() {
    let mut h = demo([1500.0, 1300.0]);
    go(&mut h, ModuleId::Library);
    let before = others(&h.app.ui, "");
    for on in [true, false] {
        let r = h.request("ui.set", json!({"singlePanel": on}), T);
        assert_eq!(r["ok"], true, "{r}");
        for c in columns() {
            assert_eq!(h.app.ui.solo(c.name), on && c.module == ModuleId::Library, "{}", c.name);
        }
    }
    assert_eq!(others(&h.app.ui, ""), before);
}
