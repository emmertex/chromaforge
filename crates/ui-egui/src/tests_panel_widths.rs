//! Per-catalog, per-module side column widths ([`crate::panel_widths`]).

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::ModuleId;
use crate::panel_widths;
use crate::{LccApp, Services};

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-ui-panel-widths-{tag}-{}", std::process::id()));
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
    h.step();
    h
}

fn run_for(h: &mut Headless, secs: f64) {
    let until = h.time + secs;
    while h.time < until {
        h.step();
    }
}

fn panels_of(dir: &std::path::Path) -> Option<Value> {
    lcc_catalog::library::CatalogSettings::load(dir).panels
}

fn go(h: &mut Headless, module: ModuleId) {
    h.app.ui.module = module;
    h.step();
}

fn drag(h: &mut Headless, left: bool, width: f32) {
    h.app.ui.set_side_width(left, crate::panels::SideDrag { width, shift: false, both: false });
    h.step();
}

/// A drag in one module leaves every other module's columns alone, and each width survives switching modules and a
/// restart (a second app on the same catalog).
#[test]
fn each_module_keeps_its_own_side_column_widths() {
    let s = Scratch::new("modules");
    let a = s.path("a");
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Library);
    drag(&mut h, true, 250.0);
    go(&mut h, ModuleId::Develop);
    drag(&mut h, false, 400.0);
    go(&mut h, ModuleId::Print);
    drag(&mut h, true, 330.0);
    drag(&mut h, false, 210.0);
    go(&mut h, ModuleId::Library);
    assert_eq!(h.app.ui.left_width, 250.0, "Library's left column is as it was left");
    go(&mut h, ModuleId::Develop);
    assert_eq!(h.app.ui.right_width, 400.0, "Develop's right column");
    drag(&mut h, false, 450.0);
    go(&mut h, ModuleId::Print);
    assert_eq!((h.app.ui.left_width, h.app.ui.right_width), (330.0, 210.0), "Print's pair, untouched by Develop's drag");
    go(&mut h, ModuleId::Library);
    assert_eq!(h.app.ui.left_width, 250.0, "and Library's");
    run_for(&mut h, 1.2);
    let saved = panels_of(&a).expect("saved with the catalog");
    assert_eq!(saved["develop:right"], json!(450.0));
    assert_eq!(saved["print:left"], json!(330.0));
    assert_eq!(saved["library:left"], json!(250.0));

    // a restart: the next app opens the catalog and each module has its widths
    drop(h);
    let mut again = app_on(&a);
    assert_eq!(again.app.ui.module, ModuleId::Library);
    go(&mut again, ModuleId::Print);
    assert_eq!((again.app.ui.left_width, again.app.ui.right_width), (330.0, 210.0), "Print after a restart");
    go(&mut again, ModuleId::Develop);
    assert_eq!(again.app.ui.right_width, 450.0, "Develop after a restart");
}

/// The Import tab's two columns are kept the same way, apart from every module's.
#[test]
fn the_import_tabs_columns_keep_their_own_widths() {
    let s = Scratch::new("import");
    let a = s.path("a");
    let mut h = app_on(&a);
    h.app.ui.import_sources_width = 240.0;
    h.app.ui.import_settings_width = 380.0;
    run_for(&mut h, 1.2);
    let saved = panels_of(&a).expect("saved");
    assert_eq!((saved["import:sources"].clone(), saved["import:settings"].clone()), (json!(240.0), json!(380.0)));
    go(&mut h, ModuleId::Develop);
    drag(&mut h, true, 300.0);
    assert_eq!((h.app.ui.import_sources_width, h.app.ui.import_settings_width), (240.0, 380.0), "a module's drag leaves them");
    drop(h);
    let again = app_on(&a);
    assert_eq!((again.app.ui.import_sources_width, again.app.ui.import_settings_width), (240.0, 380.0), "and they come back");
}

/// Two catalogs: each has its own widths; a new one starts from the last-used pair, its drags never reach the first,
/// and the first's return when it is reopened.
#[test]
fn a_catalog_switch_leaks_no_widths() {
    let s = Scratch::new("switch");
    let (a, b) = (s.path("a"), s.path("b"));
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Develop);
    drag(&mut h, true, 260.0);
    drag(&mut h, false, 420.0);
    run_for(&mut h, 1.2);

    h.app.run("app.openLibrary", json!({"path": b.to_string_lossy()})).unwrap();
    run_for(&mut h, 1.2);
    assert_eq!((h.app.ui.left_width, h.app.ui.right_width), (260.0, 420.0), "a catalog with no widths starts from the last-used pair");
    assert_eq!(panels_of(&b), None, "and nothing is written to it for that");
    drag(&mut h, false, 300.0);
    run_for(&mut h, 1.2);
    assert_eq!(panels_of(&b).unwrap()["develop:right"], json!(300.0));
    assert_eq!(panels_of(&a).unwrap()["develop:right"], json!(420.0), "B's drag is not in A");

    h.app.run("app.openLibrary", json!({"path": a.to_string_lossy()})).unwrap();
    h.step();
    assert_eq!((h.app.ui.left_width, h.app.ui.right_width), (260.0, 420.0), "A opens with its own widths");
    run_for(&mut h, 1.2);
    assert_eq!(panels_of(&b).unwrap()["develop:right"], json!(300.0), "B kept its own");
}

/// A saved width outside the limits, or not a number, loads brought into them, and a key nothing reads is kept.
#[test]
fn hostile_saved_widths_load_clamped() {
    let s = Scratch::new("hostile");
    let a = s.path("a");
    drop(app_on(&a));
    let mut settings = lcc_catalog::library::CatalogSettings::load(&a);
    settings.keep_backups = 7;
    settings.panels = Some(json!({"develop:left": 99999, "develop:right": "wide", "library:left": -5, "import:sources": null, "future:key": [1, 2]}));
    settings.save(&a).unwrap();
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Develop);
    assert_eq!(h.app.ui.left_width, crate::state::LEFT_WIDTH.max, "too wide: the widest");
    assert_eq!(h.app.ui.right_width, crate::state::RIGHT_WIDTH.default, "not a number: the default");
    go(&mut h, ModuleId::Library);
    assert_eq!(h.app.ui.left_width, crate::state::LEFT_WIDTH.min, "too narrow: the narrowest");
    assert_eq!(h.app.ui.import_sources_width, crate::state::LEFT_WIDTH.default);
    drag(&mut h, true, 280.0);
    run_for(&mut h, 1.2);
    let after = lcc_catalog::library::CatalogSettings::load(&a);
    assert_eq!(after.keep_backups, 7, "every other setting stays");
    assert_eq!(after.panels.unwrap()["future:key"], json!([1, 2]), "and a key nothing here reads");
}

/// A catalog settings file that cannot be used as it is is never written over.
#[test]
fn a_catalog_settings_file_that_cannot_be_read_is_not_written_back() {
    let s = Scratch::new("unreadable");
    let a = s.path("a");
    drop(app_on(&a));
    let file = a.join(lcc_catalog::library::SETTINGS_FILE);
    let mut h = app_on(&a);
    let body = b"{\"keepBackups\": \"lots\"}";
    std::fs::write(&file, body).unwrap();
    go(&mut h, ModuleId::Develop);
    drag(&mut h, true, 300.0);
    run_for(&mut h, 1.5);
    panel_widths::flush(&mut h.app);
    assert_eq!(std::fs::read(&file).unwrap(), body, "left as the person had it");
}

/// A quit with no close event still saves: the host flushes on exit, ahead of the debounce.
#[test]
fn a_drag_just_before_quitting_is_saved_by_the_exit_flush() {
    let s = Scratch::new("exit");
    let a = s.path("a");
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Book);
    h.app.ui.left_width = 345.0;
    panel_widths::flush(&mut h.app);
    assert_eq!(panels_of(&a).unwrap()["book:left"], json!(345.0), "saved without waiting a second or a frame");
}

/// Shift-drag sets the two columns of the module on show, and no other module's.
#[test]
fn shift_drag_sets_only_the_module_being_dragged() {
    let s = Scratch::new("shift");
    let a = s.path("a");
    let mut h = app_on(&a);
    go(&mut h, ModuleId::Develop);
    drag(&mut h, true, 250.0);
    go(&mut h, ModuleId::Print);
    h.app.ui.set_side_width(true, crate::panels::SideDrag { width: 400.0, shift: true, both: true });
    h.step();
    assert_eq!((h.app.ui.left_width, h.app.ui.right_width), (400.0, 400.0));
    go(&mut h, ModuleId::Develop);
    assert_eq!(h.app.ui.left_width, 250.0, "Develop is as it was");
    assert_ne!(h.app.ui.right_width, 400.0, "and so is its right column");
}

/// A catalog written before this change (no widths) opens with every column at the width it had.
#[test]
fn a_catalog_with_no_saved_widths_opens_with_the_app_wide_pair() {
    let s = Scratch::new("old");
    let a = s.path("a");
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() }), [1300.0, 900.0], 1.0);
    h.app.ui.left_width = 270.0;
    h.app.ui.right_width = 310.0;
    h.app.run("app.openLibrary", json!({"path": a.to_string_lossy()})).unwrap();
    run_for(&mut h, 1.2);
    for module in [ModuleId::Library, ModuleId::Develop, ModuleId::Map] {
        go(&mut h, module);
        assert_eq!((h.app.ui.left_width, h.app.ui.right_width), (270.0, 310.0), "{module:?}");
    }
}
