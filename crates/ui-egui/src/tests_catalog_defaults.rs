//! Catalog Settings' shortcut and its backup options with backups off, and the backup schedule
//! new catalogs start with.

use std::path::Path;
use std::time::Duration;

use lcc_catalog::library::{BackupSchedule, CatalogSettings, SETTINGS_FILE};
use serde_json::{Value, json};

use crate::catalog_ui::CatalogDialog;
use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(10);
const SETTLE: Duration = Duration::from_secs(20);

fn temp(tag: &str) -> lcc_testkit::TempDir {
    let d = lcc_testkit::TempDir::new(&format!("lc-ui-catalog-defaults-{tag}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// An app with the demo photos in a catalog in `dir`.
fn app_in(dir: &Path) -> Headless {
    let mut s = lcc_engine::Session::new().with_fs();
    s.open_library(dir, true).unwrap();
    let mut h = Headless::new(LccApp::new(s, Services::default()), [1300.0, 900.0], 1.0);
    h.settle(SETTLE);
    h
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.settle(SETTLE);
}

fn run(h: &mut Headless, id: &str, p: Value) -> Value {
    let r = h.app.run(id, p).unwrap_or_else(|e| panic!("{id}: {e}"));
    h.settle(SETTLE);
    r
}

fn key(h: &mut Headless, p: Value) {
    let r = h.request("ui.key", p, T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
}

fn dialog_settings(h: &Headless) -> Value {
    let Some(CatalogDialog::Settings { settings }) = &h.app.catalog_ui.dialog else { panic!("Catalog Settings is open") };
    settings.clone()
}

#[test]
fn command_alt_comma_opens_catalog_settings_from_every_module() {
    let root = temp("shortcut");
    let mut h = app_in(&root.join("Lib"));
    for module in ["module.library", "module.develop", "module.map", "module.book", "module.slideshow", "module.print", "module.web"] {
        run(&mut h, module, json!({}));
        key(&mut h, json!({"key": ",", "cmd": true, "alt": true}));
        assert!(matches!(h.app.catalog_ui.dialog, Some(CatalogDialog::Settings { .. })), "{module}: the shortcut opens Catalog Settings");
        assert!(!matches!(h.app.ui.dialog, Some(Dialog::Settings { .. })), "{module}: not the app's Settings");
        key(&mut h, json!({"key": "Escape"}));
        assert!(h.app.catalog_ui.dialog.is_none(), "{module}: Esc closes it");
    }
    let listed = crate::shortcuts::bindable().iter().find(|b| b.id == "dialog.catalogSettings").expect("it can be rebound");
    assert_eq!(listed.default, Some("Cmd+Alt+,"), "the Shortcuts list shows it as the default");
    h.app.session.close_library().unwrap();
}

const OPTIONS: [&str; 5] =
    ["field:catalogBackupDir", "button:catalogBackupDir", "check:catalogIntegrity", "check:catalogOptimize", "check:catalogBackupGenfill"];

/// Which of `ids` hold the keyboard focus at some point as Tab goes round the dialog.
fn tabbed_to<'a>(h: &mut Headless, ids: &[&'a str]) -> Vec<&'a str> {
    let mut reached = Vec::new();
    for _ in 0..60 {
        key(h, json!({"key": "Tab"}));
        let Some(focused) = h.view.ctx.memory(|m| m.focused()).and_then(|id| h.view.ctx.read_response(id)) else { continue };
        for id in ids {
            let at = h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
            if at.is_some_and(|r| r.contains(focused.rect.center())) && !reached.contains(id) {
                reached.push(*id);
            }
        }
    }
    reached
}

fn assert_never_tabbed_to(h: &mut Headless, ids: &[&str]) {
    let reached = tabbed_to(h, ids);
    assert!(reached.is_empty(), "Tab stops on a disabled control: {reached:?}");
}

#[test]
fn with_backups_never_the_backup_options_cannot_change_and_keep_their_values() {
    let root = temp("never");
    let lib = root.join("Lib");
    let mut h = app_in(&lib);
    let far = root.join("Far");
    run(
        &mut h,
        "catalog.settings",
        json!({"backup": "weekly", "backupDir": far.to_string_lossy(), "testIntegrity": true, "optimize": false, "backupGenfill": true}),
    );
    run(&mut h, "dialog.catalogSettings", json!({}));
    let choose = |h: &mut Headless, label: &str| {
        click(h, "combo:catalogBackup");
        let r = h.request("ui.text", json!({"text": label}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        key(h, json!({"key": "Enter"}));
    };
    let scheduled = dialog_settings(&h);
    choose(&mut h, "Never");
    assert_eq!(dialog_settings(&h)["backup"], "never");
    let before = dialog_settings(&h);
    h.app.services.pick_folder = Some(Box::new(|| Some("/elsewhere".into())));
    click(&mut h, "button:catalogBackupDir");
    click(&mut h, "field:catalogBackupDir");
    let r = h.request("ui.text", json!({"text": "/typed"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert_eq!(dialog_settings(&h), before, "with Never, the backup folder can be neither chosen nor typed");
    assert_never_tabbed_to(&mut h, &OPTIONS);
    for check in ["check:catalogIntegrity", "check:catalogOptimize", "check:catalogBackupGenfill"] {
        click(&mut h, check);
    }
    assert_eq!(dialog_settings(&h), before, "with Never, clicking a backup option changes nothing");

    // a schedule chosen in the open dialog brings them back
    choose(&mut h, "Once a d");
    assert_eq!(dialog_settings(&h)["backup"], "daily");
    for key in ["backupDir", "testIntegrity", "optimize", "backupGenfill"] {
        assert_eq!(dialog_settings(&h)[key], scheduled[key], "{key} is what it was before the trip to Never");
    }
    assert_eq!(tabbed_to(&mut h, &OPTIONS).len(), OPTIONS.len(), "Tab reaches all of them again");
    click(&mut h, "check:catalogOptimize");
    assert_eq!(dialog_settings(&h)["optimize"], true, "the options work again, without closing the dialog");
    // the actions that run now are not part of what a scheduled backup is made of
    choose(&mut h, "Never");
    for action in ["button:catalog.checkIntegrity", "button:catalog.optimize", "button:catalog.backup"] {
        h.app.ui.toasts.clear();
        // (the dialog stays open over an action, with what was chosen in it)
        assert_eq!(dialog_settings(&h)["backup"], "never", "{action} is tried with Never chosen");
        click(&mut h, action);
        assert!(!h.app.ui.toasts.is_empty(), "{action} still runs with Never");
    }
    h.app.session.close_library().unwrap();
}

#[test]
fn saving_with_backups_never_keeps_the_backup_options() {
    let root = temp("never-save");
    let lib = root.join("Lib");
    let far = root.join("Far");
    let mut h = app_in(&lib);
    run(&mut h, "catalog.settings", json!({"backup": "never", "backupDir": far.to_string_lossy(), "optimize": true, "backupGenfill": false}));
    run(&mut h, "dialog.catalogSettings", json!({}));
    click(&mut h, "button:catalogSettingsOk");
    let saved = CatalogSettings::load(&lib);
    assert_eq!(saved.backup, BackupSchedule::Never);
    assert_eq!(saved.backup_dir.as_deref(), Some(far.as_path()));
    assert!(saved.optimize && !saved.backup_genfill && saved.test_integrity, "{saved:?}");
    h.app.session.close_library().unwrap();
}

#[test]
fn the_new_catalog_default_is_read_set_and_refuses_an_unknown_schedule() {
    let mut app = LccApp::new(lcc_engine::Session::new(), Services::default());
    assert_eq!(app.run("catalog.defaults", json!({})).unwrap()["backup"], "weekly");
    for s in ["never", "everyExit", "daily", "weekly", "monthly"] {
        assert_eq!(app.run("catalog.defaults", json!({"backup": s})).unwrap()["backup"], s);
    }
    for bad in [json!("hourly"), json!(3), json!({})] {
        let err = app.run("catalog.defaults", json!({"backup": bad})).unwrap_err();
        assert!(err.contains("never|everyExit|daily|weekly|monthly"), "the choices are listed: {err}");
    }
    assert_eq!(app.ui.settings.new_catalog_backup, BackupSchedule::Monthly, "a refused value changes nothing");

    let text = serde_json::to_string(&app.ui.settings).unwrap();
    let read: crate::state::AppSettings = serde_json::from_str(&text).unwrap();
    assert_eq!(read.new_catalog_backup, BackupSchedule::Monthly, "it is kept with the settings");
    let odd: crate::state::AppSettings = serde_json::from_str(r#"{"newCatalogBackup": "hourly"}"#).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(odd.new_catalog_backup, BackupSchedule::Weekly, "a value this version doesn't know is the usual one");
}

#[test]
fn every_way_of_making_a_catalog_uses_the_new_catalog_schedule() {
    let root = temp("made");
    let mut h = app_in(&root.join("Lib"));
    for (schedule, want) in [("never", BackupSchedule::Never), ("daily", BackupSchedule::Daily)] {
        run(&mut h, "catalog.defaults", json!({"backup": schedule}));
        let parent = root.join(schedule);
        std::fs::create_dir_all(&parent).unwrap();
        let at = parent.to_string_lossy().into_owned();
        run(&mut h, "catalog.new", json!({"parent": at, "name": "New"}));
        run(&mut h, "catalog.new", json!({"parent": at, "name": "Samples", "demo": true}));
        run(&mut h, "app.newLibrary", json!({"path": at, "name": "Library"}));
        let empty = parent.join("Empty");
        std::fs::create_dir_all(&empty).unwrap();
        run(&mut h, "app.openLibrary", json!({"path": empty.to_string_lossy()}));
        for name in ["New", "Samples", "Library", "Empty"] {
            let made = CatalogSettings::load(&parent.join(name));
            assert_eq!(made.backup, want, "{name}");
            assert_eq!(made.keep_backups, 10, "{name}: only the schedule differs");
            assert!(made.test_integrity && !made.optimize && made.backup_genfill, "{name}: {made:?}");
        }
        run(&mut h, "dialog.catalogSettings", json!({}));
        assert_eq!(dialog_settings(&h)["backup"], schedule, "the new catalog's dialog shows it");
        h.app.catalog_ui.dialog = None;
    }
    h.app.session.close_library().unwrap();
}

#[test]
fn the_catalog_made_at_launch_uses_the_new_catalog_schedule_and_an_existing_one_keeps_its_own() {
    let root = temp("launch");
    let older = root.join("Older");
    let chosen = root.join("Chosen");
    for dir in [&older, &chosen] {
        let mut s = lcc_engine::Session::new().with_fs();
        s.open_library(dir, false).unwrap();
        s.close_library().unwrap();
    }
    // a catalog from a version that wrote no settings file, and one with a schedule of its own
    let _ = std::fs::remove_file(older.join(SETTINGS_FILE));
    CatalogSettings { backup: BackupSchedule::Monthly, ..CatalogSettings::new_library() }.save(&chosen).unwrap();

    for (dir, want) in [(root.join("First"), BackupSchedule::Never), (older, BackupSchedule::Weekly), (chosen, BackupSchedule::Monthly)] {
        let mut app = LccApp::new(lcc_engine::Session::new().with_fs(), Services::default());
        app.ui.settings.new_catalog_backup = BackupSchedule::Never;
        let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
        crate::panels::library_problem::start_open(&mut h.app, dir.clone(), Vec::new(), false, false);
        h.settle(SETTLE);
        assert_eq!(h.app.session.catalog_dir(), Some(dir.as_path()));
        assert_eq!(CatalogSettings::load(&dir).backup, want, "{}", dir.display());
        // nor does opening it again from the menu
        run(&mut h, "app.openLibrary", json!({"path": dir.to_string_lossy()}));
        assert_eq!(CatalogSettings::load(&dir).backup, want, "{}", dir.display());
        h.app.session.close_library().unwrap();
    }
}

#[test]
fn an_exported_catalog_keeps_the_usual_schedule_when_opened() {
    let root = temp("export");
    let mut h = app_in(&root.join("Lib"));
    run(&mut h, "catalog.defaults", json!({"backup": "never"}));
    let out = root.join("out");
    std::fs::create_dir_all(&out).unwrap();
    run(&mut h, "catalog.export", json!({"parent": out.to_string_lossy(), "name": "Copy", "scope": "all"}));
    run(&mut h, "app.openLibrary", json!({"path": out.join("Copy").to_string_lossy()}));
    assert_eq!(CatalogSettings::load(&out.join("Copy")).backup, BackupSchedule::Weekly);
    assert_eq!(CatalogSettings::load(&root.join("Lib")).backup, BackupSchedule::Weekly, "changing the default changes no catalog");
    h.app.session.close_library().unwrap();
}

#[test]
fn a_schedule_that_cannot_be_saved_is_said() {
    let root = temp("unsaved");
    // a folder where the settings file goes: it can be neither read nor written
    let dir = root.join("New");
    std::fs::create_dir_all(dir.join(SETTINGS_FILE)).unwrap();
    let mut h = app_in(&root.join("Lib"));
    crate::catalog_ui::apply_new_catalog_defaults(&mut h.app, &dir);
    h.settle(SETTLE);
    assert!(h.app.ui.toasts.iter().any(|t| t.text.starts_with("The new catalog's backup schedule could not be saved")), "{:?}", h.app.ui.toasts);
    h.app.session.close_library().unwrap();
}

#[test]
fn a_catalog_that_is_only_its_database_is_not_a_new_one() {
    let root = temp("database-only");
    assert!(crate::catalog_ui::is_new_catalog(&root), "an empty folder is where a new catalog goes");
    std::fs::write(root.join(lcc_catalog::db::DB_FILE), b"").unwrap();
    assert!(!crate::catalog_ui::is_new_catalog(&root), "a catalog copied by hand keeps its own schedule");
}

#[test]
fn settings_general_sets_the_new_catalog_schedule() {
    let root = temp("general");
    let mut h = app_in(&root.join("Lib"));
    h.app.services.pick_folder = Some(Box::new(|| None));
    run(&mut h, "app.settings", json!({"tab": "general"}));
    let joined = h.request("ui.clickWidget", json!({"id": "button:settingsNewCatalogBackup-0"}), T)["ok"] == true;
    if !joined {
        click(&mut h, "dropdown:settingsNewCatalogBackup");
        click(&mut h, "button:settingsNewCatalogBackup-0");
    }
    h.settle(SETTLE);
    assert_eq!(h.app.ui.settings.new_catalog_backup, BackupSchedule::Never);
    h.app.session.close_library().unwrap();
}
