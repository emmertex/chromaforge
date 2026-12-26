//! The Window menu is built the same way in every module: the same submenus, each listing only what the module on
//! screen has.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::menubar::MenuNode;
use crate::module::{self, DEVELOP_EDIT, ModuleId, PanelId};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert!(r["ok"] == true, "{command}: {r}");
    h.step();
    h.step();
    r["result"].clone()
}

fn demo() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.step();
    h.step();
    h
}

fn on(m: ModuleId) -> Headless {
    let mut h = demo();
    exec(&mut h, "module.switch", json!({"module": format!("{m:?}").to_lowercase()}));
    assert_eq!(h.app.ui.module, m);
    h
}

fn window(app: &LccApp) -> Vec<MenuNode> {
    crate::menubar::menu_bar(app).into_iter().find(|(t, _)| t == "Window").expect("the Window menu").1
}

fn submenu_names(app: &LccApp) -> Vec<String> {
    window(app)
        .into_iter()
        .filter_map(|n| match n {
            MenuNode::Submenu { label, .. } => Some(label),
            _ => None,
        })
        .collect()
}

fn submenu(app: &LccApp, name: &str) -> Vec<MenuNode> {
    window(app)
        .into_iter()
        .find_map(|n| match n {
            MenuNode::Submenu { label, children } if label == name => Some(children),
            _ => None,
        })
        .unwrap_or_default()
}

/// Every item under `nodes`, submenus included: (command, params).
fn items(nodes: &[MenuNode]) -> Vec<(String, Value)> {
    nodes
        .iter()
        .flat_map(|n| match n {
            MenuNode::Item { id, params, .. } => vec![(id.clone(), params.clone())],
            MenuNode::Submenu { children, .. } => items(children),
            MenuNode::Separator => Vec::new(),
        })
        .collect()
}

/// The panel rows of one submenu: (panel, ticked, key).
fn panel_rows(app: &LccApp, name: &str) -> Vec<(String, Option<bool>, Option<String>)> {
    submenu(app, name)
        .into_iter()
        .filter_map(|n| match n {
            MenuNode::Item { id, params, checked, shortcut, .. } if id == "panel.show" => {
                Some((params["panel"].as_str().unwrap_or_default().to_string(), checked, shortcut))
            }
            _ => None,
        })
        .collect()
}

/// What the module's column should list, from its panel list: the panels with something to show, in the user's order.
fn column(app: &LccApp, panels: &'static [PanelId]) -> Vec<String> {
    crate::panels::classic::ordered_all(app, panels)
        .into_iter()
        .filter(|p| module::panel_applies(app, *p) && (!p.is_edit_section() || crate::panels::edit::section_applies(app, *p)))
        .map(|p| p.key())
        .collect()
}

/// The panel lists behind Window ▸ Left Panels and Right Panels. Develop's right rows are its Edit sections (its
/// other right-hand panels are tools: the tool row's, and the Tools menu's).
fn columns_of(m: ModuleId) -> (&'static [PanelId], &'static [PanelId]) {
    let module = module::get(m);
    (module.left_panels(), if m == ModuleId::Develop { DEVELOP_EDIT } else { module.right_panels() })
}

#[test]
fn every_module_has_the_same_submenus_and_leaves_out_the_empty_ones() {
    for m in ModuleId::ALL {
        let h = on(m);
        let (left, right) = columns_of(m);
        let histogram = matches!(m, ModuleId::Library | ModuleId::Develop);
        let want: Vec<&str> = [
            ("Panels", true),
            ("Left Panels", !left.is_empty()),
            ("Right Panels", !right.is_empty()),
            ("Histogram", histogram),
            ("Screen Mode", true),
            ("Lights Out", true),
            ("Secondary Display", true),
            ("Appearance", true),
            ("Grading Mode", m == ModuleId::Develop),
        ]
        .into_iter()
        .filter_map(|(name, there)| there.then_some(name))
        .collect();
        assert_eq!(submenu_names(&h.app), want, "{m:?}");
    }
}

#[test]
fn each_column_submenu_lists_the_modules_panels_in_order_ticked_and_keyed_alike() {
    for m in ModuleId::ALL {
        let mut h = on(m);
        let (left, right) = columns_of(m);
        for (name, panels) in [("Left Panels", left), ("Right Panels", right)] {
            let rows = panel_rows(&h.app, name);
            let listed: Vec<String> = rows.iter().map(|r| r.0.clone()).collect();
            assert_eq!(listed, column(&h.app, panels), "{m:?} ▸ {name}");
            for (key, ticked, _) in &rows {
                let shown = !h.app.ui.hidden_panels.iter().any(|p| p.key() == *key);
                assert_eq!(*ticked, Some(shown), "{m:?} ▸ {name}: {key} is ticked while shown");
            }
            // the user's order is the menu's
            let Some(last) = listed.last().cloned() else { continue };
            let group = module::group_of(panels).expect("a group").name;
            exec(&mut h, "panel.order", json!({"order": [last], "group": group}));
            assert_eq!(panel_rows(&h.app, name).first().map(|r| r.0.clone()), Some(last), "{m:?} ▸ {name} follows the order");
        }
        // the right column's rows carry the key of their position, in every module
        let rows = panel_rows(&h.app, "Right Panels");
        let numbered = module::numbered_sections(&h.app);
        assert_eq!(numbered.is_empty(), rows.is_empty(), "{m:?}: a module with right rows numbers them");
        for (n, p) in numbered.into_iter().take(9).enumerate() {
            let row = rows.iter().find(|r| r.0 == p.key()).unwrap_or_else(|| panic!("{m:?}: no row for {}", p.key()));
            assert_eq!(row.2, Some(format!("Cmd+{}", n + 1)), "{m:?}: {}", p.key());
        }
    }
}

#[test]
fn every_column_panel_is_hidden_and_shown_from_the_window_menu() {
    for m in ModuleId::ALL {
        let mut h = on(m);
        let (left, right) = columns_of(m);
        for (name, panels) in [("Left Panels", left), ("Right Panels", right)] {
            let listed: Vec<String> = panel_rows(&h.app, name).into_iter().map(|r| r.0).collect();
            assert_eq!(listed, column(&h.app, panels), "{m:?} ▸ {name}: a row for each panel to walk");
            for key in listed {
                let tick = |h: &Headless| panel_rows(&h.app, name).into_iter().find(|r| r.0 == key).and_then(|r| r.1);
                let start = tick(&h).expect("a tick");
                for want in [!start, start] {
                    crate::menubar::run_item(&mut h.app, "panel.show", json!({"panel": key})).unwrap_or_else(|e| panic!("{m:?}: {key}: {e}"));
                    h.step();
                    assert_eq!(tick(&h), Some(want), "{m:?} ▸ {name}: {key}");
                }
            }
        }
    }
}

#[test]
fn no_modules_window_menu_lists_another_modules_panels_or_tools() {
    for m in ModuleId::ALL {
        let h = on(m);
        let (left, right) = columns_of(m);
        let own: HashSet<String> = left.iter().chain(right).map(|p| p.key()).collect();
        for (id, params) in items(&window(&h.app)) {
            if id == "panel.show" {
                let key = params["panel"].as_str().unwrap_or_default();
                assert!(own.contains(key), "{m:?}: {key} is another module's panel");
            }
            let tool = ["panel.crop", "panel.remove", "panel.masking", "panel.redeye"].contains(&id.as_str())
                || id.starts_with("tool.")
                || id.starts_with("brush.");
            assert!(!tool, "{m:?}: {id} is a tool");
            let develop_only = ["panel.edit", "panel.profiles", "mask.solo", "view.gradingMode"].contains(&id.as_str());
            assert!(!develop_only || m == ModuleId::Develop, "{m:?}: {id} is Develop's");
        }
    }
}

#[test]
fn the_import_tab_has_no_column_or_histogram_submenu() {
    let mut h = demo();
    h.app.ui.settings.import_as_tab = true;
    let has = |h: &Headless, name: &str| submenu_names(&h.app).iter().any(|n| n == name);
    for name in ["Left Panels", "Right Panels", "Histogram"] {
        assert!(has(&h, name), "{name} is there before the Import tab");
    }
    exec(&mut h, "view.importTab", json!({}));
    assert!(crate::import_tab::showing(&h.app));
    for name in ["Left Panels", "Right Panels", "Histogram"] {
        assert!(!has(&h, name), "{name}: {:?}", submenu_names(&h.app));
    }
}

#[test]
fn each_panel_and_window_edge_has_one_item() {
    let edges = ["panel.top", "panel.left", "panel.right", "panel.bottom", "panel.sides", "panel.all", "panel.solo", "ui.dock.reset"];
    for m in ModuleId::ALL {
        let h = on(m);
        let panels: Vec<String> = items(&submenu(&h.app, "Panels")).into_iter().map(|i| i.0).collect();
        assert_eq!(panels, edges, "{m:?} ▸ Panels");
        let all = items(&window(&h.app));
        let mut seen = HashSet::new();
        for (id, params) in &all {
            assert!(seen.insert(MenuNode::key(id, params)), "{m:?}: {id} {params} is listed twice");
        }
        // the other commands that do the same things are commands only
        let gone = [
            "view.filmstrip",
            "view.leftPanel",
            "view.rightPanel",
            "panel.collapseRight",
            "view.navigator",
            "view.soloSections",
            "view.loupe",
            "view.slideshowOptions",
            "dialog.slideshowExport",
            "panel.toolbar",
        ];
        for id in gone {
            assert!(!all.iter().any(|i| i.0 == id), "{m:?}: {id}");
        }
    }
}

#[test]
fn commands_taken_off_the_window_menu_still_run() {
    let gone = [
        "view.filmstrip",
        "view.leftPanel",
        "view.rightPanel",
        "panel.collapseRight",
        "view.navigator",
        "view.soloSections",
        "view.loupe",
        "view.slideshowOptions",
        "dialog.slideshowExport",
        "panel.toolbar",
        "panel.edit",
        "panel.profiles",
        "panel.crop",
        "panel.remove",
        "panel.masking",
        "panel.redeye",
        "mask.solo",
        "tool.brush",
        "tool.linear",
        "tool.radial",
        "tool.path",
        "tool.lasso",
        "tool.wbPicker",
        "tool.object",
        "tool.guidedUpright",
        "brush.smaller",
        "brush.larger",
        "brush.featherLess",
        "brush.featherMore",
        "brush.preset",
    ];
    for id in gone {
        let mut h = demo();
        // (a test run has no folder dialog, so Export Slideshow says so: it ran)
        let r = h.request("engine.execute", json!({"command": id, "params": {}}), T);
        let no_dialog = id == "dialog.slideshowExport" && r["error"].as_str().is_some_and(|e| e.contains("no folder dialog"));
        assert!(r["ok"] == true || no_dialog, "{id}: {r}");
    }
}

/// The macOS menu takes F8 from the window, so a click on the item and the key must do one thing.
#[test]
fn the_right_panels_item_does_what_its_key_does() {
    let state = |h: &Headless| (module::edge_shown(&h.app, module::Edge::Right), h.app.ui.right, h.app.ui.right_collapsed, h.app.ui.view);
    for m in ModuleId::ALL {
        for closed in [false, true] {
            let (mut by_key, mut by_item) = (on(m), on(m));
            if closed {
                for h in [&mut by_key, &mut by_item] {
                    h.app.ui.right = crate::state::RightPanel::None;
                    h.step();
                }
            }
            for press in 0..2 {
                let r = by_key.request("ui.key", json!({"key": "F8"}), T);
                assert_eq!(r["ok"], true, "{r}");
                by_key.step();
                by_key.step();
                crate::menubar::run_item(&mut by_item.app, "panel.right", Value::Null).expect("the item");
                by_item.step();
                by_item.step();
                assert_eq!(state(&by_item), state(&by_key), "{m:?} closed={closed} press={press}");
            }
        }
    }
}

#[test]
fn the_edge_items_are_ticked_while_their_edge_shows() {
    for m in ModuleId::ALL {
        let mut h = on(m);
        for id in ["panel.top", "panel.left", "panel.right", "panel.bottom"] {
            let tick = |h: &Headless| {
                submenu(&h.app, "Panels").into_iter().find_map(|n| match n {
                    MenuNode::Item { id: i, checked, .. } if i == id => checked,
                    _ => None,
                })
            };
            let before = tick(&h).unwrap_or_else(|| panic!("{m:?}: {id} has no tick"));
            crate::menubar::run_item(&mut h.app, id, Value::Null).unwrap_or_else(|e| panic!("{m:?}: {id}: {e}"));
            h.step();
            assert_eq!(tick(&h), Some(!before), "{m:?}: {id}");
        }
    }
}

#[test]
fn a_sections_own_key_is_the_one_its_row_shows() {
    let mut h = on(ModuleId::Develop);
    crate::shortcuts::assign(&mut h.app.ui.settings.keymap, "section.detail", Some("Cmd+Alt+Shift+9")).expect("a free key");
    let key = panel_rows(&h.app, "Right Panels").into_iter().find(|r| r.0 == "detail").and_then(|r| r.2);
    assert_eq!(key.as_deref(), Some("Cmd+Alt+Shift+9"));
}

/// Commands whose only menu row is outside the edge and column submenus stay in a menu.
#[test]
fn the_toolbar_and_the_locked_loupe_keep_a_menu_row() {
    for m in ModuleId::ALL {
        let h = on(m);
        let lock = items(&submenu(&h.app, "Secondary Display")).into_iter().any(|i| i.0 == "second.locked");
        assert!(lock, "{m:?}: Window ▸ Secondary Display ▸ Lock to Secondary Display");
        if matches!(m, ModuleId::Book | ModuleId::Print | ModuleId::Slideshow | ModuleId::Web) {
            let view = crate::menubar::menu_bar(&h.app).into_iter().find(|(t, _)| t == "View").expect("View").1;
            assert!(items(&view).into_iter().any(|i| i.0 == "panel.toolbar"), "{m:?}: View ▸ Show Toolbar");
        }
    }
}
