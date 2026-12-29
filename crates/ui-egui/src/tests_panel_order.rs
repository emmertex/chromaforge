//! Panel order by group: a move in one group of a module's columns leaves every other group as it was.

use serde_json::json;

use crate::module::{DEVELOP_EDIT, DEVELOP_LEFT, LIBRARY_LEFT, LIBRARY_RIGHT, PanelId};
use crate::panels::classic::ordered_all;
use crate::tests_edit_sections::{develop, exec, session};

fn keys(list: &[PanelId]) -> Vec<String> {
    list.iter().map(|p| p.key()).collect()
}

#[test]
fn ordering_one_group_leaves_the_modules_other_groups_as_they_were() {
    let mut h = develop(session(), "eboda", false);
    // Develop's left column and its right column, each arranged
    exec(&mut h, "panel.order", json!({"order": ["history", "navigator", "masking", "edit"]}));
    let left = keys(&ordered_all(&h.app, DEVELOP_LEFT));
    let tools = keys(&ordered_all(&h.app, crate::panels::strip::strip_declared(crate::module::ModuleId::Develop)));
    assert_eq!(left.first().map(String::as_str), Some("history"), "{left:?}");
    assert_eq!(tools.first().map(String::as_str), Some("masking"), "{tools:?}");

    // only the Edit sections are ordered: the left column and the tools keep what they had
    exec(&mut h, "panel.order", json!({"order": ["effects", "light"], "group": "develop.edit"}));
    assert_eq!(keys(&ordered_all(&h.app, DEVELOP_LEFT)), left, "Develop's left column is untouched");
    assert_eq!(keys(&ordered_all(&h.app, crate::panels::strip::strip_declared(crate::module::ModuleId::Develop))), tools, "the tools are untouched");
    let edit = keys(&ordered_all(&h.app, DEVELOP_EDIT));
    assert_eq!(&edit[..2], ["effects", "light"], "{edit:?}");

    // and the other way round: the left column moves, the Edit sections stay
    exec(&mut h, "panel.order", json!({"order": ["collections", "history"], "group": "develop.left"}));
    assert_eq!(keys(&ordered_all(&h.app, DEVELOP_EDIT)), edit, "the Edit sections are untouched");
}

#[test]
fn ordering_a_group_in_one_module_leaves_the_other_modules_alone() {
    let mut h = develop(session(), "eboda", false);
    exec(&mut h, "module.library", json!({}));
    exec(&mut h, "panel.order", json!({"order": ["metadata", "keywording"], "group": "library.right"}));
    exec(&mut h, "panel.order", json!({"order": ["local", "catalog"], "group": "library.left"}));
    let (right, left) = (keys(&ordered_all(&h.app, LIBRARY_RIGHT)), keys(&ordered_all(&h.app, LIBRARY_LEFT)));
    exec(&mut h, "module.develop", json!({}));
    exec(&mut h, "panel.order", json!({"order": ["collections", "navigator"], "group": "develop.left"}));
    exec(&mut h, "module.library", json!({}));
    assert_eq!(keys(&ordered_all(&h.app, LIBRARY_RIGHT)), right, "Library's right column keeps its order");
    assert_eq!(keys(&ordered_all(&h.app, LIBRARY_LEFT)), left, "Library's left column keeps its order");
}

#[test]
fn a_group_that_is_not_one_is_refused() {
    let mut h = develop(session(), "eboda", false);
    let r = h.request(
        "engine.execute",
        json!({"command": "panel.order", "params": {"order": ["edit"], "group": "nowhere"}}),
        crate::tests_edit_sections::T,
    );
    assert_eq!(r["ok"], false, "{r}");
}

// ---- saved with the catalog ----

use serde_json::Value;

use crate::headless::Headless;
use crate::module::ModuleId;
use crate::{LccApp, Services};

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-ui-panel-order-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn path(&self, rel: &str) -> std::path::PathBuf {
        self.0.join(rel)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn app_on(dir: &std::path::Path) -> Headless {
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() }), [1300.0, 900.0], 1.0);
    h.app.run("app.openLibrary", json!({"path": dir.to_string_lossy()})).unwrap();
    // (a catalog just opened shows Develop on its first frame: let that pass, so a test's module switches are real)
    run_for(&mut h, 0.3);
    h
}

fn run_for(h: &mut Headless, secs: f64) {
    let until = h.time + secs;
    while h.time < until {
        h.step();
    }
}

fn saved(dir: &std::path::Path) -> Value {
    lcc_catalog::library::CatalogSettings::load(dir).panels.map_or(Value::Null, |p| p["order"].clone())
}

fn go(h: &mut Headless, module: ModuleId) {
    h.app.run("module.switch", json!({"module": module.key()})).unwrap();
    h.step();
}

fn order(h: &mut Headless, group: &str, keys: &[&str]) {
    exec(h, "panel.order", json!({"order": keys, "group": group}));
}

/// Each group's order is saved with the catalog under its own name, survives a restart, and a module not on show
/// keeps its own.
#[test]
fn the_order_is_saved_per_module_and_group_in_the_catalog_and_survives_a_restart() {
    let s = Scratch::new("save");
    let a = s.path("a");
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Library);
    order(&mut h, "library.right", &["metadata", "keywording"]);
    go(&mut h, ModuleId::Map);
    order(&mut h, "map.left", &["collections", "folders"]);
    go(&mut h, ModuleId::Library);
    run_for(&mut h, 1.2);
    let order_saved = saved(&a);
    assert_eq!(order_saved["library.right"][0], "metadata", "{order_saved}");
    assert_eq!(order_saved["map.left"][0], "collections", "{order_saved}");
    assert!(order_saved.get("library.left").is_none(), "a group left as declared is not written: {order_saved}");
    assert!(order_saved.get("develop.left").is_none(), "{order_saved}");

    drop(h);
    let mut again = app_on(&a);
    go(&mut again, ModuleId::Library);
    assert_eq!(keys(&ordered_all(&again.app, LIBRARY_RIGHT))[0], "metadata", "Library's right column after a restart");
    go(&mut again, ModuleId::Map);
    assert_eq!(keys(&ordered_all(&again.app, crate::module::MAP_LEFT))[..2], ["collections", "folders"], "Map's left column after a restart");
}

/// Another catalog has its own order: a move in B is not in A, and each opens with its own.
#[test]
fn a_catalog_switch_gives_each_catalog_its_own_order() {
    let s = Scratch::new("switch");
    let (a, b) = (s.path("a"), s.path("b"));
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Library);
    order(&mut h, "library.right", &["metadata", "keywording"]);
    run_for(&mut h, 1.2);

    h.app.run("app.openLibrary", json!({"path": b.to_string_lossy()})).unwrap();
    run_for(&mut h, 0.3);
    go(&mut h, ModuleId::Library);
    run_for(&mut h, 1.2);
    assert_eq!(keys(&ordered_all(&h.app, LIBRARY_RIGHT))[0], "metadata", "a catalog with no order starts from the last-used one");
    assert_eq!(saved(&b), Value::Null, "and nothing is written to it for that");
    order(&mut h, "library.right", &["keywordList", "quickDevelop"]);
    run_for(&mut h, 1.2);
    assert_eq!(saved(&b)["library.right"][0], "keywordList");
    assert_eq!(saved(&a)["library.right"][0], "metadata", "B's move is not in A");

    h.app.run("app.openLibrary", json!({"path": a.to_string_lossy()})).unwrap();
    run_for(&mut h, 0.3);
    go(&mut h, ModuleId::Library);
    run_for(&mut h, 1.2);
    assert_eq!(keys(&ordered_all(&h.app, LIBRARY_RIGHT))[0], "metadata", "A opens with its own order");
    assert_eq!(saved(&b)["library.right"][0], "keywordList", "B kept its own");
}

/// An order from before (one flat list in the interface's settings, both columns mixed) is split by group the first
/// time a catalog saves one, so nobody's arrangement is lost.
#[test]
fn an_old_flat_order_is_split_by_group_when_the_catalog_first_saves() {
    let s = Scratch::new("upgrade");
    let a = s.path("a");
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() }), [1300.0, 900.0], 1.0);
    go(&mut h, ModuleId::Library);
    h.app.ui.panel_order = [PanelId::Metadata, PanelId::Folders, PanelId::Keywording, PanelId::Catalog].to_vec();
    h.app.run("app.openLibrary", json!({"path": a.to_string_lossy()})).unwrap();
    run_for(&mut h, 1.2);
    assert_eq!(keys(&ordered_all(&h.app, LIBRARY_RIGHT))[..2], ["metadata", "keywording"], "the old arrangement stands");
    // the first move in the catalog takes the arrangement of every group of the module with it
    order(&mut h, "library.right", &["keywording", "metadata"]);
    run_for(&mut h, 1.2);
    let o = saved(&a);
    assert_eq!(o["library.right"].as_array().map(|l| l[..2].to_vec()), Some(vec![json!("keywording"), json!("metadata")]), "{o}");
    assert_eq!(
        o["library.left"].as_array().map(|l| l[..2].to_vec()),
        Some(vec![json!("folders"), json!("catalog")]),
        "the left column's part of the old list is kept: {o}"
    );
}

/// Hostile saved orders load without harm: a group nothing declares, a panel of another group, a non-string.
#[test]
fn a_hostile_saved_order_loads_without_harm() {
    let s = Scratch::new("hostile");
    let a = s.path("a");
    let mut h = app_on(&a);
    run_for(&mut h, 0.2);
    drop(h);
    let mut settings = lcc_catalog::library::CatalogSettings::load(&a);
    settings.panels = Some(
        json!({"order": {"library.right": ["metadata", "metadata", "folders", 7, null, "nonsense", "keywording"], "nowhere": ["x"], "library.left": "not a list"}, "library:left": 250.0}),
    );
    lcc_catalog::library::CatalogSettings::save(&settings, &a).unwrap();
    let mut again = app_on(&a);
    go(&mut again, ModuleId::Library);
    run_for(&mut again, 0.2);
    assert_eq!(keys(&ordered_all(&again.app, LIBRARY_RIGHT)), ["metadata", "keywording", "quickDevelop", "keywordList"]);
    assert_eq!(keys(&ordered_all(&again.app, LIBRARY_LEFT)), keys(LIBRARY_LEFT));
}

/// A column that shows part of a group moves its own panels among the places they hold: the strip's Profiles and
/// Reset stay where they were when the right column reorders its five.
#[test]
fn a_column_of_part_of_a_group_leaves_the_rest_of_the_group_in_place() {
    use PanelId::{Crop, Edit, Masking, Profiles, RedEye, Remove, Reset};
    let strip = [Edit, Profiles, Crop, Remove, Reset, RedEye, Masking];
    assert_eq!(crate::module::fill_places(&strip, &[Masking, Edit, Crop, Remove, RedEye]), [Masking, Profiles, Edit, Crop, Reset, Remove, RedEye]);
    // the whole group: just that order
    assert_eq!(
        crate::module::fill_places(&strip, &[Reset, Edit, Profiles, Crop, Remove, RedEye, Masking]),
        [Reset, Edit, Profiles, Crop, Remove, RedEye, Masking]
    );
}

/// `panel.order` names some of a group: those come first, the rest follow as they were.
#[test]
fn a_command_that_names_part_of_a_group_puts_those_first() {
    let mut h = develop(session(), "eboda", false);
    exec(&mut h, "panel.order", json!({"order": ["detail"], "group": "develop.edit"}));
    let edit = keys(&ordered_all(&h.app, DEVELOP_EDIT));
    assert_eq!(edit.first().map(String::as_str), Some("detail"), "{edit:?}");
    assert_eq!(edit.len(), DEVELOP_EDIT.len());
    let r = h.request(
        "engine.execute",
        json!({"command": "panel.order", "params": {"order": ["metadata"], "group": "develop.edit"}}),
        crate::tests_edit_sections::T,
    );
    assert_eq!(r["ok"], false, "a panel of another group is refused: {r}");
}

/// The tool strip and Develop's right column are one group: ordering it moves both.
#[test]
fn the_tool_strip_and_the_right_column_share_one_group() {
    let mut h = develop(session(), "eboda", false);
    exec(&mut h, "panel.order", json!({"order": ["masking", "crop"], "group": "develop.tools"}));
    let strip = keys(&crate::panels::strip::strip_panels_all(&h.app));
    assert_eq!(strip[..2], ["masking", "crop"], "{strip:?}");
    let right = keys(&ordered_all(&h.app, crate::module::DEVELOP_RIGHT));
    assert_eq!(right[..2], ["masking", "crop"], "{right:?}");
}

/// A group named for a module not yet visited doesn't change the columns when that module is first entered, and brings
/// none of the panels hidden here along.
#[test]
fn ordering_a_group_of_an_unvisited_module_leaves_the_columns_as_they_are_on_entering_it() {
    let mut h = develop(session(), "eboda", false);
    exec(&mut h, "module.library", json!({}));
    h.app.ui.layouts.remove(&ModuleId::Map);
    let (left, edge) = (h.app.ui.left_panel, h.app.ui.right_edge);
    exec(&mut h, "panel.show", json!({"panel": "folders", "visible": false}));
    exec(&mut h, "panel.order", json!({"order": ["collections", "folders"], "group": "map.left"}));
    exec(&mut h, "module.switch", json!({"module": "map"}));
    assert_eq!((h.app.ui.left_panel, h.app.ui.right_edge), (left, edge), "the columns keep their state");
    assert!(!h.app.ui.hidden_panels.contains(&PanelId::Folders), "Map shows its own Folders");
    assert_eq!(keys(&ordered_all(&h.app, crate::module::MAP_LEFT))[..2], ["collections", "folders"]);
}

/// Hostile `group` and `order` values are refused or capped, never a panic.
#[test]
fn a_hostile_group_or_order_is_refused_or_capped() {
    let mut h = develop(session(), "eboda", false);
    let t = crate::tests_edit_sections::T;
    for params in
        [json!({"order": ["edit"], "group": 7}), json!({"order": ["edit"], "group": null}), json!({"order": [1, 2], "group": "develop.tools"})]
    {
        let r = h.request("engine.execute", json!({"command": "panel.order", "params": params}), t);
        assert_eq!(r["ok"], false, "{params}: {r}");
    }
    let many: Vec<&str> = std::iter::repeat_n("edit", 500).collect();
    exec(&mut h, "panel.order", json!({"order": many, "group": "develop.tools"}));
    assert_eq!(keys(&crate::panels::strip::strip_panels_all(&h.app)).len(), 7);
}

/// An order set for a module and the module entered before a frame has passed is kept, not overlaid by what the
/// catalog held.
#[test]
fn an_order_set_and_its_module_entered_in_one_frame_is_kept() {
    let s = Scratch::new("oneframe");
    let a = s.path("a");
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Library);
    order(&mut h, "library.right", &["metadata", "keywording"]);
    go(&mut h, ModuleId::Map);
    run_for(&mut h, 1.2);
    h.app.run("panel.order", json!({"order": ["keywordList", "quickDevelop"], "group": "library.right"})).unwrap();
    h.app.run("module.switch", json!({"module": "library"})).unwrap();
    run_for(&mut h, 1.2);
    assert_eq!(keys(&ordered_all(&h.app, LIBRARY_RIGHT))[..2], ["keywordList", "quickDevelop"], "shown");
    assert_eq!(saved(&a)["library.right"][0], "keywordList", "and saved");
}

/// Ordering one group of a module not on show keeps the catalog's saved order of the module's other groups. (A catalog
/// opens on Develop, so Library is the module not yet entered.)
#[test]
fn ordering_a_group_of_a_module_not_on_show_keeps_the_catalogs_other_saved_groups() {
    let s = Scratch::new("keepsaved");
    let a = s.path("a");
    let mut h = app_on(&a);
    assert_eq!(h.app.ui.module, ModuleId::Develop, "a catalog opens on Develop");
    order(&mut h, "library.left", &["local", "catalog"]);
    order(&mut h, "library.right", &["metadata", "keywording"]);
    run_for(&mut h, 1.2);
    let o = saved(&a);
    assert_eq!((o["library.left"][0].as_str(), o["library.right"][0].as_str()), (Some("local"), Some("metadata")), "{o}");
    drop(h);
    // a later session, Library never entered: one of its groups is ordered, the other's saved order stays
    let mut h = app_on(&a);
    order(&mut h, "library.right", &["keywordList", "metadata"]);
    run_for(&mut h, 1.2);
    let o = saved(&a);
    assert_eq!(o["library.left"][0], "local", "the other group's saved order is kept: {o}");
    assert_eq!(o["library.right"][0], "keywordList", "{o}");
}

// ---- the drag itself ----

fn widget_rect(h: &mut Headless, id: &str) -> (f64, f64, f64, f64) {
    let w = h.request("ui.widgets", json!({}), crate::tests_edit_sections::T);
    let r =
        w["result"].as_array().and_then(|a| a.iter().find(|x| x["id"] == id)).map(|x| x["rect"].clone()).unwrap_or_else(|| panic!("{id} on screen"));
    (r[0].as_f64().unwrap_or(0.0), r[1].as_f64().unwrap_or(0.0), r[2].as_f64().unwrap_or(0.0), r[3].as_f64().unwrap_or(0.0))
}

/// Library's right column with its panels folded, so the headers sit one under the other.
fn library_right(h: &mut Headless) {
    exec(h, "panel.right", json!({"show": true}));
    for p in LIBRARY_RIGHT {
        crate::panels::classic::set_open(&mut h.app, *p, false);
    }
    h.step();
    h.step();
}

/// Drags the header `id` to just above the header `onto`.
fn drag_above(h: &mut Headless, id: &str, onto: &str) {
    let (x, y, w, hgt) = widget_rect(h, id);
    let (tx, ty, _, _) = widget_rect(h, onto);
    let r = h.request(
        "ui.drag",
        json!({"x": x + w / 2.0, "y": y + hgt / 2.0, "toX": tx + w / 2.0, "toY": ty - 6.0, "steps": 8}),
        crate::tests_edit_sections::T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
}

/// A drag of a Develop Edit section moves it in the Edit stack and leaves Develop's other groups as they were.
#[test]
fn dragging_an_edit_section_leaves_develop_s_other_groups_as_they_were() {
    edit_section_drag(false);
}

/// The same in the Compact layout, which draws the same columns and keeps the same order.
#[test]
fn dragging_an_edit_section_in_the_compact_layout_does_the_same() {
    edit_section_drag(true);
}

fn edit_section_drag(compact: bool) {
    let mut h = develop(session(), "eboda", compact);
    assert_eq!(h.app.compact(), compact, "the layout under test");
    h.app.ui.only_sections_open(&[]);
    h.step();
    h.step();
    exec(&mut h, "panel.order", json!({"order": ["history", "navigator", "masking", "edit"]}));
    let (left, tools) = (keys(&ordered_all(&h.app, DEVELOP_LEFT)), keys(&crate::panels::strip::strip_panels_all(&h.app)));
    let (x, y, w, hgt) = widget_rect(&mut h, "section:detail");
    let (_, ty, _, _) = widget_rect(&mut h, "section:light");
    let r = h.request(
        "ui.drag",
        json!({"x": x + w / 2.0, "y": y + hgt / 2.0, "toX": x + w / 2.0, "toY": ty + 2.0, "steps": 12}),
        crate::tests_edit_sections::T,
    );
    assert_eq!(r["ok"], true, "{r}");
    h.settle(crate::tests_edit_sections::SETTLE);
    let edit = keys(&ordered_all(&h.app, DEVELOP_EDIT));
    let at = |k: &str| edit.iter().position(|s| s == k);
    assert!(at("detail") < at("light"), "Detail was dragged above Basic: {edit:?}");
    assert_eq!(keys(&ordered_all(&h.app, DEVELOP_LEFT)), left, "Develop's left column is as it was");
    assert_eq!(keys(&crate::panels::strip::strip_panels_all(&h.app)), tools, "and so is its tool strip");
}

/// A drag in Library's right column moves that column only.
#[test]
fn dragging_a_library_header_moves_its_column_and_not_the_other() {
    library_drag(false);
}

/// The same in the Compact layout.
#[test]
fn dragging_a_library_header_in_the_compact_layout_does_the_same() {
    library_drag(true);
}

fn library_drag(compact: bool) {
    let mut h = crate::tests_classic::demo();
    if compact {
        exec(&mut h, "view.compactLayout", json!({"on": true}));
    }
    assert_eq!(h.app.compact(), compact, "the layout under test");
    h.app.run("panel.order", json!({"order": ["local", "catalog"], "group": "library.left"})).unwrap();
    library_right(&mut h);
    let left = keys(&ordered_all(&h.app, LIBRARY_LEFT));
    drag_above(&mut h, "classicPanel:metadata", "classicPanel:quickDevelop");
    assert_eq!(keys(&ordered_all(&h.app, LIBRARY_RIGHT)).first().map(String::as_str), Some("metadata"));
    assert_eq!(keys(&ordered_all(&h.app, LIBRARY_LEFT)), left, "the left column keeps its order");
}

/// The drag is saved with the catalog under the column's group, and only that group.
#[test]
fn a_header_drag_is_saved_with_the_catalog_under_its_group() {
    let s = Scratch::new("drag");
    let a = s.path("a");
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Library);
    h.app.run("ui.set", json!({"view": "photoGrid", "leftPanel": true, "right": "none"})).ok();
    library_right(&mut h);
    drag_above(&mut h, "classicPanel:metadata", "classicPanel:quickDevelop");
    run_for(&mut h, 1.2);
    let o = saved(&a);
    assert_eq!(o["library.right"][0], "metadata", "{o}");
    assert!(o.get("library.left").is_none(), "the other column is not written: {o}");
}

// ---- the tool row ----

fn icon_rect(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("{id} on screen"))
}

/// Dragging a tool button along the row moves it, in Classic's row and in the Compact layout's strip; a plain click
/// still selects the tool.
fn tool_row_drag(compact: bool) {
    let mut h = develop(session(), "eboda", compact);
    assert_eq!(h.app.compact(), compact, "the layout under test");
    h.step();
    h.step();
    let t = crate::tests_edit_sections::T;
    let at = |h: &Headless, id: &str| icon_rect(h, id).center().x;
    assert!(at(&h, "icon:crop") < at(&h, "icon:masking"), "Crop starts left of Masking");
    // Masking onto the left half of Crop's button
    let (from, onto) = (icon_rect(&h, "icon:masking"), icon_rect(&h, "icon:crop"));
    let r =
        h.request("ui.drag", json!({"x": from.center().x, "y": from.center().y, "toX": onto.left() + 2.0, "toY": onto.center().y, "steps": 10}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(crate::tests_edit_sections::SETTLE);
    let strip = keys(&crate::panels::strip::strip_panels_all(&h.app));
    let pos = |k: &str| strip.iter().position(|s| s == k);
    assert!(pos("masking") < pos("crop"), "Masking was dragged ahead of Crop: {strip:?}");
    let right = keys(&ordered_all(&h.app, crate::module::DEVELOP_RIGHT));
    assert!(right.iter().position(|s| s == "masking") < right.iter().position(|s| s == "crop"), "the right column's group follows: {right:?}");
    assert!(at(&h, "icon:masking") < at(&h, "icon:crop"), "and the row shows it");
    assert!(at(&h, "icon:toolsEdit") < at(&h, "icon:masking"), "Edit stays first");
    assert!(at(&h, "icon:masking") < at(&h, "icon:toolsReset"), "Reset stays last");
    assert_ne!(h.app.ui.right, crate::state::RightPanel::Masking, "a drag selects no tool");
    // a click still selects
    let r = h.request("ui.clickWidget", json!({"id": "icon:crop"}), t);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(crate::tests_edit_sections::SETTLE);
    assert_eq!(h.app.ui.right, crate::state::RightPanel::Crop, "a click on a tool button still selects it");
}

#[test]
fn dragging_a_tool_button_moves_it_along_the_classic_row() {
    tool_row_drag(false);
}

#[test]
fn dragging_a_tool_button_moves_it_along_the_compact_strip() {
    tool_row_drag(true);
}

/// Web's and Book's columns are groups like the others: their order is saved with the catalog under their own names,
/// comes back after a restart, and leaves the other modules' groups alone.
#[test]
fn the_new_modules_orders_are_saved_per_module_and_side_and_survive_a_restart() {
    let s = Scratch::new("modules");
    let a = s.path("a");
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Web);
    order(&mut h, "web.right", &["webGalleries", "webSite"]);
    go(&mut h, ModuleId::Book);
    order(&mut h, "book.right", &["bookBackground"]);
    order(&mut h, "book.left", &["bookSaved", "bookTemplates"]);
    go(&mut h, ModuleId::Library);
    run_for(&mut h, 1.2);
    let order_saved = saved(&a);
    assert_eq!(order_saved["web.right"][0], "webGalleries", "{order_saved}");
    assert_eq!(order_saved["book.right"][0], "bookBackground", "{order_saved}");
    assert_eq!(order_saved["book.left"][0], "bookSaved", "{order_saved}");
    assert!(order_saved.get("print.right").is_none(), "a group left as declared is not written: {order_saved}");

    drop(h);
    let mut again = app_on(&a);
    go(&mut again, ModuleId::Web);
    assert_eq!(keys(&ordered_all(&again.app, crate::module::WEB_RIGHT))[..2], ["webGalleries", "webSite"], "Web after a restart");
    go(&mut again, ModuleId::Book);
    assert_eq!(keys(&ordered_all(&again.app, crate::module::BOOK_LEFT))[0], "bookSaved", "Book's left column after a restart");
    assert_eq!(keys(&ordered_all(&again.app, crate::module::BOOK_RIGHT))[0], "bookBackground", "Book's right column after a restart");
}

/// Print, Slideshow and Map's right column save their order per module and side too, a catalog switch gives each catalog
/// its own, and switching back restores the first one's.
#[test]
fn a_catalog_switch_restores_each_new_modules_own_order() {
    let s = Scratch::new("modules-switch");
    let (a, b) = (s.path("a"), s.path("b"));
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Print);
    order(&mut h, "print.left", &["printGuides"]);
    order(&mut h, "print.right", &["printJob"]);
    go(&mut h, ModuleId::Slideshow);
    order(&mut h, "slideshow.right", &["slideMusic"]);
    order(&mut h, "slideshow.left", &["slideSaved"]);
    go(&mut h, ModuleId::Map);
    order(&mut h, "map.right", &["mapGeocode"]);
    go(&mut h, ModuleId::Library);
    run_for(&mut h, 1.2);
    let first = saved(&a);
    for (group, panel) in [
        ("print.left", "printGuides"),
        ("print.right", "printJob"),
        ("slideshow.right", "slideMusic"),
        ("slideshow.left", "slideSaved"),
        ("map.right", "mapGeocode"),
    ] {
        assert_eq!(first[group][0], panel, "{group}: {first}");
    }

    // another catalog: it starts from what was last used, then keeps its own
    h.app.run("app.openLibrary", json!({"path": b.to_string_lossy()})).unwrap();
    run_for(&mut h, 0.3);
    go(&mut h, ModuleId::Print);
    order(&mut h, "print.right", &["printPage"]);
    run_for(&mut h, 1.2);
    assert_eq!(saved(&b)["print.right"][0], "printPage");
    assert_eq!(saved(&a)["print.right"][0], "printJob", "B's move is not in A");

    h.app.run("app.openLibrary", json!({"path": a.to_string_lossy()})).unwrap();
    run_for(&mut h, 0.3);
    for (module, declared, panel) in [
        (ModuleId::Print, crate::module::PRINT_RIGHT, "printJob"),
        (ModuleId::Slideshow, crate::module::SLIDESHOW_RIGHT, "slideMusic"),
        (ModuleId::Map, crate::module::MAP_RIGHT, "mapGeocode"),
    ] {
        go(&mut h, module);
        run_for(&mut h, 0.3);
        assert_eq!(keys(&ordered_all(&h.app, declared))[0], panel, "A opens with its own order in {module:?}");
    }
}
