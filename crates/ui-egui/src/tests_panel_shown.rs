//! Which side columns show and which panels are hidden, saved with each catalog for every module and the Import tab.

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::{ModuleId, PanelId, groups};
use crate::state::RightPanel;
use crate::{LccApp, Services, UiState};

const T: Duration = Duration::from_secs(20);

/// A photo, so Develop can be entered.
fn app_on(dir: &Path, ui: Option<UiState>) -> Headless {
    let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() });
    if let Some(ui) = ui {
        app.ui = ui;
    }
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    open(&mut h, dir);
    h
}

fn open(h: &mut Headless, dir: &Path) {
    // (work still running would ask before the catalog changes, and on a busy machine it takes its time)
    h.settle(Duration::from_secs(120));
    h.app.run("app.openLibrary", json!({"path": dir.to_string_lossy()})).unwrap();
    assert_eq!(crate::window_config::catalog_dir(&h.app).as_deref(), Some(dir));
    if h.app.session.catalog.is_empty() {
        let p = lcc_catalog::Photo::new(
            lcc_catalog::PhotoId(1),
            lcc_catalog::Source::File { path: dir.join("none.jpg").to_string_lossy().into_owned() },
            "none.jpg",
            "JPEG",
            32,
            24,
            "2026-01-02",
        );
        h.app.session.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    run_for(h, 0.3);
}

fn run_for(h: &mut Headless, secs: f64) {
    let until = h.time + secs;
    while h.time < until {
        h.step();
    }
}

fn run(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.step();
    h.step();
}

fn go(h: &mut Headless, m: ModuleId) {
    run(h, "module.switch", json!({"module": m.key()}));
    assert_eq!(h.app.ui.module, m);
}

/// What the interface shows in the module on show: left column, right column, hidden panels of its own.
fn shows(h: &mut Headless) -> (Value, Value, Vec<PanelId>) {
    let r = h.request("engine.execute", json!({"command": "panel.state"}), T);
    let edges = &r["result"]["edges"];
    let mut hidden = h.app.ui.hidden_panels.clone();
    hidden.retain(|p| of(h.app.ui.module).contains(p));
    hidden.sort_by_key(|p| p.key());
    (edges["left"].clone(), edges["right"].clone(), hidden)
}

fn of(m: ModuleId) -> Vec<PanelId> {
    groups().iter().filter(|g| g.module == m).flat_map(|g| g.members.iter().copied()).collect()
}

fn saved(dir: &Path) -> Value {
    lcc_catalog::library::CatalogSettings::load(dir).panels.map_or(Value::Null, |p| p["shown"].clone())
}

fn save(dir: &Path, shown: Value) {
    let mut settings = lcc_catalog::library::CatalogSettings::load(dir);
    settings.panels = Some(json!({"shown": shown}));
    settings.save(dir).unwrap();
}

fn as_saved(u: &UiState) -> UiState {
    serde_json::from_value::<UiState>(serde_json::to_value(u).unwrap()).unwrap().sanitized()
}

/// Two catalogs with an arrangement of their own in every module: the last panel hidden and the left column gone in
/// the first, the first panel hidden and the right column gone in the second.
#[test]
fn each_catalog_brings_back_its_own_columns_and_hidden_panels_in_every_module() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown");
    let (a, b) = (s.join("a"), s.join("b"));
    let mut h = app_on(&a, None);
    let arrange = |h: &mut Headless, first: bool| {
        let mut out = Vec::new();
        for m in ModuleId::ALL {
            go(h, m);
            run(h, "panel.toggle", json!({"edge": "left", "show": !first}));
            run(h, "panel.toggle", json!({"edge": "right", "show": first}));
            let own: Vec<PanelId> = of(m).into_iter().filter(|p| *p != PanelId::Edit).collect();
            if let (Some(front), Some(back)) = (own.first(), own.last()) {
                run(h, "panel.show", json!({"panel": front.key(), "visible": first}));
                run(h, "panel.show", json!({"panel": back.key(), "visible": !first}));
            }
            out.push(shows(h));
        }
        run_for(h, 1.2);
        out
    };
    let all = |h: &mut Headless| {
        ModuleId::ALL
            .into_iter()
            .map(|m| {
                go(h, m);
                shows(h)
            })
            .collect::<Vec<_>>()
    };
    let in_a = arrange(&mut h, true);
    open(&mut h, &b);
    assert_eq!(all(&mut h), in_a, "a new catalog starts from the last-used one");
    let in_b = arrange(&mut h, false);
    assert!(in_a.iter().zip(&in_b).all(|(a, b)| a != b));
    open(&mut h, &a);
    assert_eq!(all(&mut h), in_a, "the first catalog's are back");
    open(&mut h, &b);
    assert_eq!(all(&mut h), in_b, "and the second's");

    // after a restart
    let ui = as_saved(&h.app.ui);
    drop(h);
    let mut h = app_on(&a, Some(ui));
    assert_eq!(all(&mut h), in_a, "the catalog's own win over the last-used ones");
    // on a computer that has never opened it, too: every module is entered for the first time
    drop(h);
    let mut h = app_on(&b, None);
    assert_eq!(all(&mut h), in_b);
}

#[test]
fn the_import_tabs_columns_are_saved_with_the_catalog() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-import");
    let (a, b) = (s.join("a"), s.join("b"));
    let mut h = app_on(&a, None);
    h.app.ui.import_sources_shown = false;
    run_for(&mut h, 1.2);
    assert_eq!(saved(&a)["import"], json!({"left": false, "right": true}));
    open(&mut h, &b);
    assert_eq!((h.app.ui.import_sources_shown, h.app.ui.import_settings_shown), (false, true), "the last-used");
    h.app.ui.import_sources_shown = true;
    h.app.ui.import_settings_shown = false;
    run_for(&mut h, 1.2);
    open(&mut h, &a);
    assert_eq!((h.app.ui.import_sources_shown, h.app.ui.import_settings_shown), (false, true));
    open(&mut h, &b);
    assert_eq!((h.app.ui.import_sources_shown, h.app.ui.import_settings_shown), (true, false));
}

/// A catalog that has saved nothing yet opens as the last-used one was left, and looking around in it saves nothing.
#[test]
fn a_catalog_with_nothing_saved_starts_from_the_last_used_arrangement() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-old");
    let (a, b) = (s.join("a"), s.join("b"));
    let mut h = app_on(&a, None);
    run_for(&mut h, 1.2);
    go(&mut h, ModuleId::Map);
    go(&mut h, ModuleId::Library);
    run_for(&mut h, 1.2);
    assert_eq!(saved(&a), Value::Null);
    open(&mut h, &b);
    go(&mut h, ModuleId::Library);
    run(&mut h, "panel.show", json!({"panel": "catalog", "visible": false}));
    run_for(&mut h, 1.2);
    open(&mut h, &a);
    assert!(h.app.ui.hidden_panels.contains(&PanelId::Catalog));
    assert_eq!(saved(&a), Value::Null);
}

/// A panel hidden in one module does not start hidden in one entered for the first time.
#[test]
fn a_module_entered_for_the_first_time_shows_its_own_panels() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-first");
    let mut h = app_on(&s.join("a"), None);
    go(&mut h, ModuleId::Library);
    run(&mut h, "panel.show", json!({"panel": "catalog", "visible": false}));
    go(&mut h, ModuleId::Map);
    assert!(!h.app.ui.hidden_panels.contains(&PanelId::Catalog));
    go(&mut h, ModuleId::Library);
    assert!(h.app.ui.hidden_panels.contains(&PanelId::Catalog));
}

#[test]
fn what_older_settings_hid_stays_hidden_and_is_saved_with_the_first_change() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-upgrade");
    let a = s.join("a");
    let old = json!({
        "module": "library", "developClassic": true, "leftPanel": true, "rightEdge": true, "rightCollapsed": true,
        "hiddenPanels": ["folders"],
        "layouts": {"map": {"shown": {"top": true, "bottom": true, "left": false, "right": true}, "hidden": ["dates"]}},
    });
    let ui = serde_json::from_value::<UiState>(old).unwrap().sanitized();
    let mut h = app_on(&a, Some(ui));
    let library = (json!(true), json!(false), vec![PanelId::Folders]);
    let map = (json!(false), json!(true), vec![PanelId::Dates]);
    for _ in 0..2 {
        go(&mut h, ModuleId::Library);
        assert_eq!(shows(&mut h), library);
        go(&mut h, ModuleId::Map);
        assert_eq!(shows(&mut h), map);
        // the second time around, from the catalog
        run(&mut h, "panel.show", json!({"panel": "folders", "visible": false}));
        run(&mut h, "panel.show", json!({"panel": "folders", "visible": true}));
        h.app.ui.import_settings_shown = false;
        run_for(&mut h, 1.2);
        assert_eq!(saved(&a)["library"], json!({"left": true, "right": false, "hidden": ["folders"]}));
        assert_eq!(saved(&a)["map"], json!({"left": false, "right": true, "hidden": ["dates"]}));
        drop(h);
        h = app_on(&a, None);
    }
}

#[test]
fn hostile_entries_are_dropped_one_by_one() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-hostile");
    let a = s.join("a");
    drop(app_on(&a, None));
    for shown in [json!(3), json!([]), Value::Null, json!("shown")] {
        save(&a, shown);
        let mut h = app_on(&a, None);
        go(&mut h, ModuleId::Library);
        assert!(shows(&mut h).2.is_empty());
    }
    save(
        &a,
        json!({
            "library": {"left": "no", "right": false, "hidden": ["folders", "myOldPanel", 4, "crop", "folders", "metadata"]},
            "map": {"left": true, "hidden": "dates"},
            "develop": {"hidden": ["edit", "crop"]},
            "print": 7,
            "nowhere": {"left": false},
            "import": {"left": 0, "right": false, "hidden": ["folders"]},
        }),
    );
    let mut h = app_on(&a, None);
    let left = json!(h.app.ui.left_panel);
    go(&mut h, ModuleId::Library);
    assert_eq!(shows(&mut h), (left, json!(false), vec![PanelId::Folders, PanelId::Metadata]));
    assert_eq!((h.app.ui.import_sources_shown, h.app.ui.import_settings_shown), (true, false));
    go(&mut h, ModuleId::Map);
    assert_eq!((h.app.ui.left_panel, shows(&mut h).2), (true, vec![]));
    go(&mut h, ModuleId::Develop);
    assert_eq!(shows(&mut h).2, [PanelId::Crop], "the Edit panel can't be hidden");
    run_for(&mut h, 1.2);
    assert!(saved(&a).get("nowhere").is_none(), "{}", saved(&a));
}

/// A panel the opened catalog hides is not left open with no button to leave it by, whether its module is on show or was
/// left with it.
#[test]
fn opening_a_catalog_that_hides_the_panel_in_use_closes_it() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-tool");
    let (a, b) = (s.join("a"), s.join("b"));
    drop(app_on(&b, None));
    save(&b, json!({"develop": {"hidden": ["crop"]}, "library": {"hidden": ["versions"]}}));
    for on_show in [true, false] {
        let mut h = app_on(&a, None);
        go(&mut h, ModuleId::Develop);
        run(&mut h, "panel.crop", json!({}));
        assert_eq!(h.app.ui.right, RightPanel::Crop);
        if !on_show {
            go(&mut h, ModuleId::Library);
            h.app.ui.right = RightPanel::Versions;
        }
        open(&mut h, &b);
        if !on_show {
            assert_eq!(h.app.ui.right, RightPanel::None, "Library's Versions");
        }
        go(&mut h, ModuleId::Develop);
        assert_eq!((h.app.ui.right, shows(&mut h).2), (RightPanel::Edit, vec![PanelId::Crop]), "on show: {on_show}");
    }
}

/// Starting a hidden tool shows it, also when that is the first time Develop opens in this catalog.
#[test]
fn a_hidden_tool_started_from_library_opens() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-start");
    let a = s.join("a");
    drop(app_on(&a, None));
    save(&a, json!({"develop": {"right": true, "hidden": ["crop"]}}));
    let mut h = app_on(&a, None);
    go(&mut h, ModuleId::Library);
    h.app.ui.layouts.remove(&ModuleId::Develop);
    run(&mut h, "panel.crop", json!({}));
    assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Develop, RightPanel::Crop));
}

/// Develop's right column closed by closing its Edit panels is a hidden column, and one saved open opens on them.
#[test]
fn develops_column_with_no_panel_open_is_a_hidden_one() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-none");
    let (a, b) = (s.join("a"), s.join("b"));
    drop(app_on(&b, None));
    save(&b, json!({"develop": {"right": true}}));
    let mut h = app_on(&a, None);
    go(&mut h, ModuleId::Develop);
    h.app.ui.right_edge = true;
    h.app.ui.right_collapsed = false;
    assert_eq!(h.app.ui.right, RightPanel::Edit);
    h.step();
    run(&mut h, "panel.edit", json!({}));
    assert_eq!(h.app.ui.right, RightPanel::None);
    run_for(&mut h, 1.2);
    assert_eq!(saved(&a)["develop"]["right"], false);
    open(&mut h, &b);
    assert_eq!((h.app.ui.module, h.app.ui.right), (ModuleId::Develop, RightPanel::Edit));
    assert_eq!(shows(&mut h).1, true);
}

/// An order set for a module never visited leaves what the catalog holds for it alone.
#[test]
fn an_order_set_for_an_unvisited_module_keeps_its_saved_panels() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-seed");
    let a = s.join("a");
    drop(app_on(&a, None));
    let map = json!({"left": true, "right": false, "hidden": ["dates"]});
    save(&a, json!({"map": map}));
    let mut h = app_on(&a, None);
    go(&mut h, ModuleId::Library);
    run(&mut h, "panel.show", json!({"panel": "folders", "visible": false}));
    run(&mut h, "panel.order", json!({"order": ["collections", "folders"], "group": "map.left"}));
    run_for(&mut h, 1.2);
    assert_eq!(saved(&a)["map"], map);
    go(&mut h, ModuleId::Map);
    assert_eq!(shows(&mut h), (json!(true), json!(false), vec![PanelId::Dates]));
}

#[test]
fn a_change_just_before_quitting_is_saved_and_is_no_change_to_back_up() {
    let s = lcc_testkit::TempDir::new("lc-ui-shown-quit");
    let a = s.join("a");
    let mut h = app_on(&a, None);
    go(&mut h, ModuleId::Library);
    run_for(&mut h, 1.2);
    let marked =
        || -> Vec<Option<Vec<u8>>> { lcc_catalog::library_files::marked_files().map(|(name, _)| std::fs::read(a.join(name)).ok()).collect() };
    let before = marked();
    let steps = h.app.session.undo.len();
    h.app.run("panel.show", json!({"panel": "folders", "visible": false})).unwrap();
    h.app.run("panel.toggle", json!({"edge": "right", "show": false})).unwrap();
    crate::panel_widths::flush(&mut h.app);
    assert_eq!((&saved(&a)["library"]["right"], &saved(&a)["library"]["hidden"]), (&json!(false), &json!(["folders"])));
    assert_eq!(marked(), before, "the files a backup is for are as they were");
    assert_eq!(h.app.session.undo.len(), steps);
}
