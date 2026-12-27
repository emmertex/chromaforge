//! The left column is made of panels in Library and Develop, and nothing draws the older "My Photos" column.

use std::time::Duration;

use lcc_catalog::{Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::{DEVELOP_LEFT, ModuleId, PanelId};
use crate::shortcuts::KeymapSet;
use crate::{LccApp, Services, UiState};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn demo() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1600.0], 1.0);
    h.settle(SETTLE);
    h
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    h.step();
    h.step();
    r
}

fn develop() -> Headless {
    let mut h = demo();
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit", "leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Develop);
    h
}

fn has(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

fn starts(h: &Headless, prefix: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w.starts_with(prefix))
}

#[test]
fn develop_has_no_my_photos_panel() {
    assert_eq!(PanelId::parse("sources"), None);
    assert!(!DEVELOP_LEFT.iter().any(|p| p.key() == "sources"), "{DEVELOP_LEFT:?}");
    let mut h = develop();
    let r = run(&mut h, "panel.show", json!({"panel": "sources", "visible": true}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(!has(&h, "sidebarTitle"));
}

#[test]
fn develop_keeps_the_sources_and_leaves_the_rest_to_library() {
    let h = develop();
    for id in ["source:all", "source:recentlyDeleted", "classicPanel:folders", "classicPanel:collections"] {
        assert!(has(&h, id), "{id}");
    }
    for gone in ["classicPanel:dates", "classicPanel:local", "classicPanel:keywordList", "source:date:", "source:keyword:"] {
        assert!(!starts(&h, gone), "{gone} is not in Develop");
    }
}

#[test]
fn older_settings_that_name_the_panel_load_and_keep_the_other_panels() {
    let layout = json!({"order": ["history", "sources", "catalog"], "hidden": ["sources", "versions"]});
    let saved = json!({
        "leftWidth": 300.0,
        "developClassic": true,
        "sidebar": [{"id": "folders", "hidden": true, "collapsed": true}],
        "panelOrder": ["history", "sources", "catalog"],
        "hiddenPanels": ["sources", "versions"],
        "layouts": {"develop": layout},
    });
    let ui = serde_json::from_value::<UiState>(saved).expect("the file loads").sanitized();
    assert_eq!(ui.left_width, 300.0);
    assert_eq!(ui.panel_order, [PanelId::History, PanelId::Catalog]);
    assert_eq!(ui.hidden_panels, [PanelId::Versions]);
    let develop = &ui.layouts[&ModuleId::Develop];
    assert_eq!((develop.order.clone(), develop.hidden.clone()), (ui.panel_order.clone(), ui.hidden_panels.clone()));
    let again = serde_json::to_value(&ui).unwrap();
    for list in [&again["panelOrder"], &again["hiddenPanels"], &again["layouts"]["develop"]] {
        assert!(!list.to_string().contains("sources"), "{list}");
    }
    assert!(again.get("sidebar").is_none() && again.get("developClassic").is_none(), "{again}");
}

#[test]
fn the_older_columns_commands_are_unknown() {
    let mut h = develop();
    let missing = run(&mut h, "no.suchCommand", json!({}))["error"].as_str().unwrap().replace("no.suchCommand", "ID");
    for id in ["view.sidebarSection", "view.sidebarMoveSection", "view.sidebarReset", "view.leftPanel"] {
        let r = run(&mut h, id, json!({"section": "folders"}));
        assert_eq!(r["ok"], false, "{id}: {r}");
        assert_eq!(r["error"].as_str().unwrap().replace(id, "ID"), missing, "{id}");
    }
    let bar = format!("{:?}", crate::menubar::menu_bar(&h.app));
    assert!(!bar.contains("Sidebar"), "no menu bar item names the sidebar: {bar}");
    assert!(!crate::menus::menu_entries(&h.app).iter().any(|e| e.label.contains("Sidebar")), "no menu item names the sidebar");
}

/// The title bar's button and F7 / Cmd+Shift+L show and hide the left column of the module on show.
#[test]
fn the_left_panel_button_and_keys_toggle_the_column() {
    for (set, key, shift, cmd, shown) in [(KeymapSet::Classic, "F7", false, false, "F7"), (KeymapSet::Alternative, "L", true, true, "L")] {
        for module in ["library", "develop", "import"] {
            let mut h = demo();
            h.app.ui.settings.keymap_set = set;
            h.app.ui.settings.import_as_tab = true;
            let r = match module {
                "import" => run(&mut h, "view.importTab", json!({})),
                m => run(&mut h, "module.switch", json!({"module": m})),
            };
            assert_eq!(r["ok"], true, "{r}");
            h.settle(SETTLE);
            let open = |h: &Headless| crate::module::edge_shown(&h.app, crate::module::Edge::Left);
            let was = open(&h);
            let r = h.request("ui.key", json!({"key": key, "shift": shift, "cmd": cmd}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.step();
            h.step();
            assert_eq!(open(&h), !was, "{module} {set:?}: the key");
            let r = h.request("ui.clickWidget", json!({"id": "icon:sidebar"}), T);
            assert_eq!(r["ok"], true, "{module}: {r}");
            h.step();
            h.step();
            assert_eq!(open(&h), was, "{module} {set:?}: the button");
            // hover: the tooltip names the panels and the key
            let at = h.app.widgets.iter().find(|(w, _)| w == "icon:sidebar").map(|(_, r)| r.center()).unwrap();
            h.request("ui.move", json!({"x": 700.0, "y": 700.0}), T);
            h.step();
            h.request("ui.move", json!({"x": at.x, "y": at.y}), T);
            let tip = (0..120).find_map(|_| {
                h.step();
                h.painted_text().into_iter().find(|t| t.starts_with("Show/hide left panel"))
            });
            let tip = tip.unwrap_or_else(|| panic!("{module} {set:?}: no tooltip"));
            assert!(tip.ends_with(&format!("{shown})")), "{module} {set:?}: {tip}");
        }
    }
}

/// The docked Library pane draws this column whatever the module: outside Library and Develop it has
/// nothing of its own to draw.
#[test]
fn the_left_pane_outside_library_and_develop_draws_no_column() {
    for module in ModuleId::ALL {
        let mut h = demo();
        h.app.ui.module = module;
        let ctx = h.view.ctx.clone();
        crate::widgets::take_registry(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| crate::panels::left::show(&mut h.app, ui));
        out.textures_delta.clear();
        let drawn: Vec<String> = crate::widgets::take_registry(&ctx).into_iter().map(|(id, _)| id).collect();
        if matches!(module, ModuleId::Library | ModuleId::Develop) {
            assert!(!drawn.is_empty(), "{module:?} has a column of its own");
        } else {
            assert!(drawn.is_empty(), "{module:?}: {drawn:?}");
        }
    }
}

#[test]
fn a_mistyped_panel_name_from_a_script_is_refused() {
    let mut h = develop();
    let before = h.app.ui.hidden_panels.clone();
    for params in [json!({"hiddenPanels": ["sources"]}), json!({"panelOrder": "history"}), json!({"layouts": {"develop": {"hidden": ["histroy"]}}})] {
        let r = h.request("ui.set", params.clone(), T);
        assert_eq!(r["ok"], false, "{params}: {r}");
    }
    assert_eq!(h.app.ui.hidden_panels, before);
}

/// Library with only the Folders panel, over one folder of folders.
fn folders(names: &[String]) -> Headless {
    let mut s = lcc_engine::Session::new();
    for (i, name) in names.iter().enumerate() {
        let file = format!("IMG_{i:05}.jpg");
        let path = format!("/lcc-left-test/{name}/{file}");
        let p = Photo::new(PhotoId(i as u64 + 1), Source::File { path }, &file, "JPEG", 60, 40, "2026-01-01T00:00:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let app = LccApp::new(s, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "photoGrid", "leftPanel": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.app.ui.hidden_panels = crate::module::LIBRARY_LEFT.iter().copied().filter(|p| *p != PanelId::Folders).collect();
    h.settle(SETTLE);
    let r = h.request("ui.clickWidget", json!({"id": "libraryFolderToggle:/lcc-left-test"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn folder_labels(h: &Headless) -> Vec<String> {
    h.app.widgets.iter().filter_map(|(w, _)| w.strip_prefix("label:libfolder:/lcc-left-test/")).map(str::to_string).collect()
}

/// A library can hold thousands of folders: drawing them all every frame slows the whole app down.
#[test]
fn the_folder_tree_draws_only_the_rows_near_the_screen() {
    let names: Vec<String> = (0..600).map(|i| format!("f{i:05}")).collect();
    let mut h = folders(&names);
    let drawn = folder_labels(&h);
    assert!(!drawn.is_empty() && drawn.len() < 100, "{} of 600 folder rows drawn", drawn.len());
    assert!(drawn.contains(&"f00000".to_string()), "{drawn:?}");
    crate::tests_panels::scroll_sidebar(&mut h, -600.0 * 40.0);
    let drawn = folder_labels(&h);
    assert!(!drawn.is_empty() && drawn.len() < 100, "{} of 600 folder rows drawn", drawn.len());
    assert!(drawn.contains(&"f00599".to_string()) && !drawn.contains(&"f00000".to_string()), "{drawn:?}");
}

#[test]
fn a_folder_name_with_line_breaks_is_drawn_on_one_line() {
    let long: String = (0..20).map(|i| format!("Wedding {i:02}")).collect::<Vec<_>>().join("\r\n ");
    let h = folders(&[long, "Solo".to_string()]);
    let rect = |start: &str| {
        let prefix = format!("label:libfolder:/lcc-left-test/{start}");
        h.app.widgets.iter().find(|(w, _)| w.starts_with(&prefix)).map(|(_, r)| *r).unwrap_or_else(|| panic!("no row {start}"))
    };
    let (solo, long) = (rect("Solo"), rect("Wedding 00"));
    assert!(long.height() <= solo.height() + 0.5, "one line, as tall as any name: {long:?} vs {solo:?}");
}
