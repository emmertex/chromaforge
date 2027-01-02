//! The Choose… buttons ask off the frame that drew them (`pick::choose`): a chooser opened inside
//! the frame ended the macOS app when a file was dropped on the window meanwhile. Each test gives
//! the host's chooser (`Services::picker`) an answer, as the macOS app's file-dialog thread does,
//! and checks what the button did with it.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::LccApp;
use crate::catalog_ui::CatalogDialog;
use crate::headless::Headless;
use crate::pick::{PickKind, PickRequest, PickResult, StartIn};
use crate::state::Dialog;

const T: Duration = Duration::from_secs(10);
const SETTLE: Duration = Duration::from_secs(20);

type Asked = Arc<Mutex<Vec<(PickRequest, Sender<PickResult>)>>>;

/// The demo, with the host's off-thread chooser recording what it is asked. The synchronous
/// services a button used to call fail the test if called.
fn app() -> (Headless, Asked) {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Default::default());
    let asked: Asked = Default::default();
    let a = asked.clone();
    app.services.picker = Some(Box::new(move |req| {
        let (tx, rx) = channel();
        a.lock().unwrap().push((req, tx));
        Ok(rx)
    }));
    let never = "a Choose… button called the chooser inside the frame";
    app.services.pick_folder = Some(Box::new(move || panic!("{never}")));
    app.services.pick_files = Some(Box::new(move || panic!("{never}")));
    app.services.pick_list_file = Some(Box::new(move || panic!("{never}")));
    app.services.save_list_file = Some(Box::new(move |_| panic!("{never}")));
    app.services.pick_display_profile = Some(Box::new(move || panic!("{never}")));
    app.services.pick_denoise_model = Some(Box::new(move || panic!("{never}")));
    app.services.pick_model_file = Some(Box::new(move || panic!("{never}")));
    app.services.pick_executable = Some(Box::new(move || panic!("{never}")));
    app.services.pick_surface_file = Some(Box::new(move || panic!("{never}")));
    app.services.save_surface_file = Some(Box::new(move |_| panic!("{never}")));
    app.services.pick_slideshow_templates = Some(Box::new(move || panic!("{never}")));
    app.services.save_slideshow_template = Some(Box::new(move |_| panic!("{never}")));
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    h.settle(SETTLE);
    (h, asked)
}

/// The one request asked so far, answered with `paths`; then the frames that run the answer.
fn answer(h: &mut Headless, asked: &Asked, kind: PickKind, paths: &[&str]) -> PickRequest {
    let (req, tx) = {
        let mut a = asked.lock().unwrap();
        assert_eq!(a.len(), 1, "one chooser was asked: {:?}", a.iter().map(|x| &x.0).collect::<Vec<_>>());
        a.remove(0)
    };
    assert_eq!(req.kind, kind, "{req:?}");
    assert!(!h.app.pending_picks.is_empty(), "the button waits for its answer");
    tx.send(Ok(paths.iter().map(|p| p.to_string()).collect())).unwrap();
    h.settle(SETTLE);
    assert!(h.app.pending_picks.is_empty(), "the answer was used");
    req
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

fn toast(h: &mut Headless) -> String {
    h.app.ui.take_toast().map(|t| t.text.to_string()).unwrap_or_default()
}

fn temp(name: &str) -> (lcc_testkit::TempDir, String) {
    let dir = lcc_testkit::TempDir::new(name);
    std::fs::create_dir_all(&*dir).unwrap();
    let s = dir.to_string_lossy().to_string();
    (dir, s)
}

// ------------------------------------------------------------------- the reported crash (AC-1)

/// Every chooser a UI button opens goes through `pick::choose` / `pick::ask`: none calls a host's
/// synchronous chooser (`services.pick_…` / `services.save_…`) itself, inside the frame.
#[test]
fn no_ui_code_calls_a_synchronous_chooser() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = Vec::new();
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            // test modules and the test harness hand the app its services; no button runs them
            if !name.ends_with(".rs") || name.starts_with("tests_") || name == "headless.rs" {
                continue;
            }
            // (a Windows checkout writes CRLF line ends: the split below and the line numbers read `\n`)
            let text = std::fs::read_to_string(&path).unwrap().replace("\r\n", "\n");
            // the code before a file's own tests (`mod tests {`, not a `mod tests_…;` declaration)
            let code = text.split("\n#[cfg(test)]\nmod tests {").next().unwrap_or_default();
            let line_of = |at: usize| code[..at].matches('\n').count() + 1;
            // a host chooser named through the app's services, however the expression is spread
            // over lines: only asking whether there is one (`.is_some()`, `.is_none()`) is fine
            for (at, _) in code.match_indices("services") {
                let rest = code[at + "services".len()..].trim_start();
                let Some(rest) = rest.strip_prefix('.') else { continue };
                let rest = rest.trim_start();
                let field: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                // saving to the phone's gallery is no chooser
                let chooser = (field.starts_with("pick_") || field.starts_with("save_")) && field != "save_to_gallery";
                let after: String = rest[field.len()..].chars().filter(|c| !c.is_whitespace()).take(12).collect();
                if chooser && !after.starts_with(".is_some()") && !after.starts_with(".is_none()") {
                    found.push(format!("{}:{}: services.{field}{after}", path.display(), line_of(at)));
                }
            }
            // a chooser's `now`, called in place instead of handed to `pick::choose`
            for (at, _) in code.match_indices("folder_now(") {
                if !code[..at].ends_with("fn ") {
                    found.push(format!("{}:{}: folder_now(…) called in the frame", path.display(), line_of(at)));
                }
            }
        }
    }
    assert!(found.is_empty(), "a chooser called inside the frame (use pick::choose):\n{}", found.join("\n"));
}

// ------------------------------------------------------------ the catalog dialogs (AC-2, AC-4)

#[test]
fn new_catalog_choose_fills_the_location() {
    let (mut h, asked) = app();
    run(&mut h, "catalog.new", json!({}));
    click(&mut h, "button:catalogParent");
    let req = answer(&mut h, &asked, PickKind::Folder, &["/pics/catalogs"]);
    assert!(req.title.is_some());
    let Some(CatalogDialog::NewCatalog { parent, .. }) = &h.app.catalog_ui.dialog else { panic!("New Catalog stays open") };
    assert_eq!(parent, "/pics/catalogs");
}

#[test]
fn export_as_catalog_choose_fills_the_location() {
    let (mut h, asked) = app();
    run(&mut h, "dialog.exportCatalog", json!({}));
    click(&mut h, "button:exportCatalogParent");
    answer(&mut h, &asked, PickKind::Folder, &["/pics/out"]);
    let Some(CatalogDialog::ExportCatalog { parent, .. }) = &h.app.catalog_ui.dialog else { panic!("Export as Catalog stays open") };
    assert_eq!(parent, "/pics/out");
}

#[test]
fn welcome_choose_fills_the_location() {
    let (mut h, asked) = app();
    crate::catalog_ui::welcome(&mut h.app, vec![]);
    h.settle(SETTLE);
    click(&mut h, "button:welcomeParent");
    answer(&mut h, &asked, PickKind::Folder, &["/pics/new"]);
    let Some(CatalogDialog::Welcome { parent, .. }) = &h.app.catalog_ui.dialog else { panic!("the Welcome screen stays") };
    assert_eq!(parent, "/pics/new");
}

#[test]
fn catalog_settings_choose_fills_the_backup_folder() {
    let (mut h, asked) = app();
    h.app.catalog_ui.dialog = Some(CatalogDialog::Settings { settings: json!({"backup": "weekly", "backupDir": ""}) });
    h.settle(SETTLE);
    click(&mut h, "button:catalogBackupDir");
    answer(&mut h, &asked, PickKind::Folder, &["/backups"]);
    let Some(CatalogDialog::Settings { settings }) = &h.app.catalog_ui.dialog else { panic!("Catalog Settings stays open") };
    assert_eq!(settings["backupDir"], "/backups");
}

#[test]
fn catalog_settings_that_arent_an_object_take_no_backup_folder_and_dont_crash() {
    let (mut h, _asked) = app();
    h.app.catalog_ui.dialog = Some(CatalogDialog::Settings { settings: json!([1, 2]) });
    let r = h.app.run("catalog.chooseLocation", json!({"path": "/backups"}));
    assert!(r.is_err(), "an error, not a crash: {r:?}");
    h.app.catalog_ui.dialog = Some(CatalogDialog::Settings { settings: Value::Null });
    h.app.run("catalog.chooseLocation", json!({"path": "/backups"})).unwrap();
    let Some(CatalogDialog::Settings { settings }) = &h.app.catalog_ui.dialog else { panic!("Catalog Settings stays open") };
    assert_eq!(settings["backupDir"], "/backups");
}

#[test]
fn a_cancelled_chooser_leaves_the_field_as_it_was() {
    let (mut h, asked) = app();
    run(&mut h, "catalog.new", json!({"parent": "/was"}));
    click(&mut h, "button:catalogParent");
    answer(&mut h, &asked, PickKind::Folder, &[]);
    let Some(CatalogDialog::NewCatalog { parent, .. }) = &h.app.catalog_ui.dialog else { panic!("New Catalog stays open") };
    assert_eq!(parent, "/was");
}

#[test]
fn a_second_click_while_the_chooser_is_open_asks_nothing_more() {
    let (mut h, asked) = app();
    run(&mut h, "catalog.new", json!({}));
    click(&mut h, "button:catalogParent");
    click(&mut h, "button:catalogParent");
    assert_eq!(asked.lock().unwrap().len(), 1, "one chooser at a time");
}

#[test]
fn another_buttons_click_while_a_chooser_is_open_asks_nothing_more() {
    let (mut h, asked) = app();
    crate::panels::ml_models::choose_runtime(&mut h.app, &h.view.ctx, false);
    crate::panels::ml_models::choose_runtime(&mut h.app, &h.view.ctx, true);
    crate::panels::folders::choose_parent(&mut h.app, &h.view.ctx);
    let a = asked.lock().unwrap();
    assert_eq!(a.len(), 1, "one chooser at a time: {:?}", a.iter().map(|x| &x.0).collect::<Vec<_>>());
    assert_eq!(a[0].0.kind, PickKind::File, "the first one asked");
}

// ------------------------------------------------------------------------ a drop meanwhile (AC-6)

#[test]
fn a_drop_while_a_chooser_is_open_leaves_the_dialog_as_it_was() {
    let (dir, path) = temp("lc-choose-drop");
    let (mut h, asked) = app();
    run(&mut h, "catalog.new", json!({"parent": "/was"}));
    if let Some(CatalogDialog::NewCatalog { name, .. }) = &mut h.app.catalog_ui.dialog {
        *name = "Mine".into();
    }
    click(&mut h, "button:catalogParent");
    let before = h.app.catalog_ui.dialog.clone();
    let r = h.request("ui.dropFiles", json!({"paths": [path]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.dialog.is_none(), "no import review behind the chooser: {:?}", h.app.ui.dialog.as_ref().map(std::mem::discriminant));
    assert_eq!(h.app.catalog_ui.dialog, before, "New Catalog as it was");
    assert_eq!(toast(&mut h), "", "the drop does nothing behind the chooser, not even a message");
    answer(&mut h, &asked, PickKind::Folder, &["/pics"]);
    let Some(CatalogDialog::NewCatalog { parent, name }) = &h.app.catalog_ui.dialog else { panic!("New Catalog stays open") };
    assert_eq!((parent.as_str(), name.as_str()), ("/pics", "Mine"));
    drop(dir);
}

#[test]
fn a_drag_over_the_window_while_a_chooser_is_open_shows_no_drop_overlay() {
    let (dir, path) = temp("lc-choose-hover");
    let (mut h, asked) = app();
    let shown = |h: &Headless| h.app.widgets.iter().any(|(w, _)| w == "dropOverlay");
    let hover = |h: &mut Headless, paths: Value| {
        let r = h.request("ui.dropFiles", json!({"paths": paths, "hover": true}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
    };
    hover(&mut h, json!([path]));
    assert!(shown(&h), "with no chooser, a drag shows what a drop would do");
    hover(&mut h, json!([]));
    run(&mut h, "catalog.new", json!({}));
    click(&mut h, "button:catalogParent");
    hover(&mut h, json!([path]));
    assert!(!shown(&h), "the chooser is modal: the window behind it offers no drop");
    hover(&mut h, json!([]));
    answer(&mut h, &asked, PickKind::Folder, &["/pics"]);
    hover(&mut h, json!([path]));
    assert!(shown(&h), "once the chooser closes, a drag shows the overlay again");
    drop(dir);
}

#[test]
fn a_drop_while_a_dialogless_chooser_is_open_starts_nothing() {
    let (dir, path) = temp("lc-choose-drop2");
    let (mut h, _asked) = app();
    crate::panels::folders::choose_parent(&mut h.app, &h.view.ctx);
    let r = h.request("ui.dropFiles", json!({"paths": [path]}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    assert!(h.app.ui.dialog.is_none(), "nothing opened behind the chooser");
    drop(dir);
}

// ------------------------------------------------------------------ no off-thread chooser (AC-7)

#[test]
fn without_the_hosts_chooser_choose_still_asks_and_fills_on_the_next_frame() {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Default::default());
    app.services.pick_folder = Some(Box::new(|| Some("/sync/answer".into())));
    let mut h = Headless::new(app, [1300.0, 900.0], 1.0);
    h.settle(SETTLE);
    run(&mut h, "catalog.new", json!({}));
    click(&mut h, "button:catalogParent");
    let Some(CatalogDialog::NewCatalog { parent, .. }) = &h.app.catalog_ui.dialog else { panic!("New Catalog stays open") };
    assert_eq!(parent, "/sync/answer");
    assert!(h.app.pending_picks.is_empty());
}

// -------------------------------------------------------------------- the other buttons (AC-2)

#[test]
fn lightroom_import_location_choose_fills_the_location() {
    let (mut h, asked) = app();
    h.app.ui.dialog = Some(Dialog::LightroomDestination {
        catalog: "/x/a.lrcat".into(),
        library: "Demo".into(),
        photos: 0,
        new_library: true,
        name: "A".into(),
        location: "/was".into(),
        dont_ask: false,
        generation: h.app.session.library_generation(),
        labels: serde_json::Map::new(),
    });
    crate::lightroom_destination::choose_location(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Folder, &["/libs"]);
    let Some(Dialog::LightroomDestination { location, .. }) = &h.app.ui.dialog else { panic!("the dialog stays open") };
    assert_eq!(location, "/libs");
}

#[test]
fn import_review_copy_to_choose_fills_the_destination() {
    let (mut h, asked) = app();
    h.app.ui.dialog = Some(Dialog::Import { opts: Box::default() });
    crate::import::choose_destination(&mut h.app, &h.view.ctx, false);
    answer(&mut h, &asked, PickKind::Folder, &["/copies"]);
    let Some(Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("the review stays open") };
    assert_eq!(opts.destination, "/copies");
}

#[test]
fn import_tab_copy_to_choose_fills_the_tabs_destination() {
    let (mut h, asked) = app();
    h.app.ui.settings.import_tab.preset_name = "Trip".into();
    crate::import::choose_destination(&mut h.app, &h.view.ctx, true);
    answer(&mut h, &asked, PickKind::Folder, &["/copies"]);
    assert_eq!(h.app.ui.settings.import_tab.opts.destination, "/copies");
    assert_eq!(h.app.ui.settings.import_tab.preset_name, "", "a changed destination is no longer the preset");
}

/// A folder holding one photo, for an import to show its options.
fn photo_folder(name: &str) -> (lcc_testkit::TempDir, String) {
    let (dir, path) = temp(name);
    let o = lcc_engine::export::ExportOptions { format: lcc_engine::export::ExportFormat::Png, ..Default::default() };
    let img = lcc_raster::Rgba8::from_fn(24, 16, |x, y| [(x * 9) as u8, (y * 12) as u8, 40, 255]);
    std::fs::write(dir.join("p0.png"), lcc_engine::export::encode_image(&img, &o).unwrap()).unwrap();
    (dir, path)
}

/// Switch to the Compact layout, which draws the new look.
fn compact(h: &mut Headless) {
    run(h, "view.compactLayout", json!({"on": true}));
    assert!(crate::look::active(&h.view.ctx), "the new look is on");
}

#[test]
fn import_tab_into_choose_in_the_new_look_fills_the_tabs_destination() {
    let (dir, path) = photo_folder("lc-choose-dense-tab");
    let (mut h, asked) = app();
    compact(&mut h);
    h.app.ui.view = crate::state::ViewMode::PhotoGrid;
    h.app.ui.settings.import_as_tab = true;
    run(&mut h, "library.browse", json!({"path": path}));
    run(&mut h, "library.selectAll", json!({}));
    h.app.ui.settings.import_tab.opts.copy = true;
    h.settle(SETTLE);
    click(&mut h, "button:importDest");
    answer(&mut h, &asked, PickKind::Folder, &["/copies"]);
    assert_eq!(h.app.ui.settings.import_tab.opts.destination, "/copies", "the Import tab's Into, not a review's");
    drop(dir);
}

/// The review in Compact keeps the plain Into row (only the Import tab draws the new look's form).
#[test]
fn import_review_into_choose_in_compact_fills_the_reviews_destination() {
    let (dir, path) = photo_folder("lc-choose-dense-review");
    let (mut h, asked) = app();
    compact(&mut h);
    run(&mut h, "dialog.import", json!({"path": path}));
    h.step_until(SETTLE, |h| matches!(&h.app.ui.dialog, Some(Dialog::Import { opts }) if !opts.candidates.is_empty()));
    let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog else { panic!("the import review opens") };
    opts.copy = true;
    h.settle(SETTLE);
    click(&mut h, "button:importDest");
    answer(&mut h, &asked, PickKind::Folder, &["/copies"]);
    let Some(Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("the review stays open") };
    assert_eq!(opts.destination, "/copies");
    assert_eq!(h.app.ui.settings.import_tab.opts.destination, "", "the Import tab's settings stay as they were");
    drop(dir);
}

#[test]
fn import_tab_browse_folder_browses_the_chosen_folder() {
    let (dir, path) = temp("lc-choose-browse");
    let (mut h, asked) = app();
    crate::import_tab::choose_browse_folder(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    let browsed = h.app.session.browse.as_ref().map(|b| b.path.clone()).unwrap_or_default();
    assert!(crate::panels::left::same_folder(&browsed, &path), "{browsed} is {path}");
    drop(dir);
}

#[test]
fn local_browse_folder_browses_and_keeps_the_folder_in_local() {
    let (dir, path) = temp("lc-choose-local");
    let (mut h, asked) = app();
    crate::panels::left::choose_local_folder(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    assert!(h.app.ui.local_roots.iter().any(|r| crate::panels::left::same_folder(r, &path)), "{:?}", h.app.ui.local_roots);
    drop(dir);
}

#[test]
fn update_folder_location_relocates_to_the_chosen_folder() {
    let (dir, path) = temp("lc-choose-relocate");
    let (mut h, asked) = app();
    crate::panels::left::choose_new_location(&mut h.app, &h.view.ctx, "/nowhere/old");
    let req = answer(&mut h, &asked, PickKind::Folder, &[&path]);
    assert!(req.title.is_some());
    // the demo has no folder there: `folder.relocate` ran for it and said so
    assert_eq!(toast(&mut h), "No library photo is in /nowhere/old", "folder.relocate's answer is shown");
    drop(dir);
}

#[test]
fn camera_roll_sync_asks_for_the_folder_and_starts_with_it() {
    let (dir, path) = temp("lc-choose-roll");
    let (mut h, asked) = app();
    crate::panels::peer_sync::choose_camera_roll_folder(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    // the demo's catalog is in memory: sync.cameraRoll ran, and its refusal shows on the panel
    let err = h.app.peer_sync.errors.get("roll").cloned().unwrap_or_default();
    assert!(err.contains("catalogue on disk"), "sync.cameraRoll ran with the folder: {err:?}");
    drop(dir);
}

#[test]
fn collection_definitions_export_and_import_through_the_chooser() {
    let (dir, path) = temp("lc-choose-collection");
    let (mut h, asked) = app();
    let id = h.app.session.execute("album.create", &json!({"name": "Trip"})).unwrap()["id"].as_u64().unwrap();
    crate::panels::collections::choose_definition_file(&mut h.app, &h.view.ctx, id, "Trip");
    let file = format!("{path}/trip.json");
    let req = answer(&mut h, &asked, PickKind::Save, &[&file]);
    assert_eq!(req.file_name.as_deref(), Some("Trip.json"));
    assert!(std::path::Path::new(&file).is_file(), "album.exportDefinition wrote the chosen file");
    crate::panels::collections::choose_definition_to_import(&mut h.app, &h.view.ctx, None);
    answer(&mut h, &asked, PickKind::File, &[&file]);
    assert!(toast(&mut h).contains("Collection imported"), "album.importDefinition ran with it");
    drop(dir);
}

#[test]
fn face_model_asks_for_the_file_off_the_frame() {
    let (mut h, asked) = app();
    run(&mut h, "dialog.faceModel", json!({}));
    let req = answer(&mut h, &asked, PickKind::File, &["/nowhere/model.onnx"]);
    assert_eq!(req.filter.as_ref().map(|f| f.1), Some(&["onnx"][..]));
    let t = toast(&mut h);
    assert!(t.contains("/nowhere/model.onnx"), "the chosen file was opened as a face model (and refused): {t}");
}

#[test]
fn slideshow_templates_export_and_import_through_the_chooser() {
    let (dir, path) = temp("lc-choose-slides");
    let (mut h, asked) = app();
    let name = crate::slideshow_ui::all_templates(&h.app).first().map(|t| t.name.clone()).expect("a built-in template");
    crate::slideshow_ui::choose_template_file(&mut h.app, &h.view.ctx, &name);
    let file = format!("{path}/t.json");
    answer(&mut h, &asked, PickKind::Save, &[&file]);
    assert!(std::path::Path::new(&file).is_file(), "slideshow.exportTemplate wrote the chosen file");
    let before = crate::slideshow_ui::all_templates(&h.app).len();
    crate::slideshow_ui::choose_templates_to_import(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Files, &[&file]);
    assert_eq!(crate::slideshow_ui::all_templates(&h.app).len(), before + 1, "slideshow.importTemplate added it");
    drop(dir);
}

#[test]
fn settings_watched_folder_choose_turns_auto_import_on_there() {
    let (dir, path) = temp("lc-choose-auto");
    let (mut h, asked) = app();
    crate::panels::settings::choose_watched_folder(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    let s = h.app.session.execute("library.autoImport", &json!({})).unwrap();
    assert!(s["folder"].as_str().is_some_and(|f| crate::panels::left::same_folder(f, &path)), "{s}");
    drop(dir);
}

#[test]
fn settings_folders_tab_auto_import_choose_turns_it_on_there() {
    let (dir, path) = temp("lc-choose-auto2");
    let (mut h, asked) = app();
    crate::panels::settings_folders::act(&mut h.app, &h.view.ctx, "autoImport", false).unwrap();
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    let s = h.app.session.execute("library.autoImport", &json!({})).unwrap();
    assert!(s["folder"].as_str().is_some_and(|f| crate::panels::left::same_folder(f, &path)), "{s}");
    drop(dir);
}

#[test]
fn smart_previews_choose_folder_moves_the_location_and_says_so() {
    let (dir, path) = temp("lc-choose-smart");
    let (mut h, asked) = app();
    crate::panels::settings::choose_smart_folder(&mut h.app, &h.view.ctx, "leave");
    assert_eq!(
        h.app.pending_picks.first().map(|p| p.params()["existing"].clone()),
        Some(json!("leave")),
        "what to do with built previews goes along"
    );
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    // the demo's catalog is in memory: the command ran, and its refusal is the toast
    let t = toast(&mut h);
    assert_eq!(t, "Smart previews need a catalog on disk", "library.smartPreviewsLocation ran");
    drop(dir);
}

#[test]
fn settings_folders_tab_smart_previews_choose_runs_the_move() {
    let (dir, path) = temp("lc-choose-smart2");
    let (mut h, asked) = app();
    crate::panels::settings_folders::act(&mut h.app, &h.view.ctx, "smartPreviews", false).unwrap();
    assert_eq!(h.app.pending_picks.first().map(|p| p.params()["existing"].clone()), Some(json!("move")), "built previews move along");
    let req = answer(&mut h, &asked, PickKind::Folder, &[&path]);
    assert!(req.title.is_some());
    let t = toast(&mut h);
    assert!(t.contains("catalog on disk"), "library.smartPreviewsLocation ran (the demo's catalog is in memory): {t}");
    drop(dir);
}

fn p3_profile(dir: &std::path::Path) -> String {
    let p3 = dir.join("p3.icc");
    std::fs::write(&p3, lcc_codecs::icc::write_named(lcc_codecs::NamedSpace::DisplayP3)).unwrap();
    p3.to_string_lossy().to_string()
}

#[test]
fn display_profile_choose_opens_in_the_profiles_folder_and_sets_the_profile() {
    let (dir, _) = temp("lc-choose-icc");
    let p3 = p3_profile(&dir);
    let (mut h, asked) = app();
    crate::panels::settings::choose_display_profile(&mut h.app, &h.view.ctx, "app.displayProfile", json!({}), "path");
    let req = answer(&mut h, &asked, PickKind::File, &[&p3]);
    assert_eq!(req.start_in, Some(StartIn::DisplayProfiles));
    assert_eq!(h.app.ui.settings.display_profile, p3);
    drop(dir);
}

#[test]
fn soft_proof_other_profile_proofs_with_the_chosen_profile() {
    let (dir, _) = temp("lc-choose-proof");
    let p3 = p3_profile(&dir);
    let (mut h, asked) = app();
    crate::panels::settings::choose_display_profile(&mut h.app, &h.view.ctx, "view.softProof", json!({}), "profile");
    answer(&mut h, &asked, PickKind::File, &[&p3]);
    assert!(h.app.ui.proof_profile.is_some(), "view.softProof took the profile");
    drop(dir);
}

#[test]
fn onnx_runtime_choose_file_and_folder_configure_the_runtime() {
    for folder in [false, true] {
        let (dir, path) = temp("lc-choose-ort");
        let (mut h, asked) = app();
        crate::panels::ml_models::choose_runtime(&mut h.app, &h.view.ctx, folder);
        answer(&mut h, &asked, if folder { PickKind::Folder } else { PickKind::File }, &[&path]);
        let t = toast(&mut h);
        assert_eq!(h.app.ui.settings.onnx_runtime_library, path, "ml.onnxRuntime.configure took it: {t}");
        assert_eq!(h.app.onnx_runtime_library_applied.as_deref(), Some(path.as_str()));
        drop(dir);
    }
}

#[test]
fn a_failed_onnx_runtime_configure_is_retried_when_the_saved_bundle_appears() {
    let dir = lcc_testkit::TempDir::new("lc-restored-ort");
    let _ = std::fs::remove_dir_all(&dir);
    let bundle = dir.join("ORT-TensorRT-Bundle");
    let bundle_text = bundle.to_string_lossy().to_string();
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Default::default());
    let ctx = egui::Context::default();
    // The settings file still names the external bundle, but the drive is not there at startup.
    app.ui.settings.onnx_runtime_library = bundle_text.clone();
    app.apply_settings(&ctx);
    assert_ne!(
        app.onnx_runtime_library_applied.as_deref(),
        Some(bundle_text.as_str()),
        "a refused path was not taken by the engine, so it must be tried again"
    );

    // The drive and bundle come back: the next settings pass saves and activates the choice.
    std::fs::create_dir_all(&bundle).unwrap();
    app.apply_settings(&ctx);
    assert_eq!(
        app.onnx_runtime_library_applied.as_deref(),
        Some(bundle_text.as_str()),
        "the restored bundle is configured without restarting the app"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn surface_layouts_export_and_import_through_the_chooser() {
    for loupedeck in [false, true] {
        let (dir, path) = temp("lc-choose-surface");
        let (mut h, asked) = app();
        h.app.services.write = Some(Box::new(lcc_engine::export::write_file));
        crate::panels::controls::choose_export_file(&mut h.app, &h.view.ctx);
        let file = format!("{path}/s.lcsurface");
        answer(&mut h, &asked, PickKind::Save, &[&file]);
        assert!(std::path::Path::new(&file).is_file(), "surface.export wrote the chosen file: {:?}", h.app.surface.editor.message);
        assert!(h.app.surface.editor.message.as_deref().is_some_and(|m| m.contains(&file)), "{:?}", h.app.surface.editor.message);
        h.app.surface.editor.message = None;
        crate::panels::controls::choose_surface_file(&mut h.app, &h.view.ctx, loupedeck);
        answer(&mut h, &asked, PickKind::File, &[&file]);
        assert!(h.app.surface.editor.message.is_some(), "surface.import ran and said what it did");
        assert_eq!(h.app.surface.editor.device == "loupedeck-plus", loupedeck);
        drop(dir);
    }
}

#[test]
fn presets_import_folder_imports_the_chosen_folder() {
    let (dir, path) = temp("lc-choose-presets");
    let (mut h, asked) = app();
    // a user preset, exported for Lightroom into the folder through Export for Lightroom…
    let id = h.app.session.execute("preset.create", &json!({"name": "Mine"})).unwrap()["id"].clone();
    crate::panels::presets_manager::choose_xmp_folder(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    let written = std::fs::read_dir(&*dir).unwrap().count();
    assert!(written > 0, "preset.exportXmp wrote into the chosen folder");
    h.app.session.execute("preset.delete", &json!({"id": id})).unwrap();
    let before = h.app.session.presets.len();
    crate::panels::presets_manager::choose_preset_folder(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    assert!(h.app.session.presets.len() > before, "file.importPresets imported the folder: {:?}", h.app.ui.take_toast().map(|t| t.text));
    drop(dir);
}

#[test]
fn profile_manager_import_folder_in_the_new_look_imports_the_chosen_folder() {
    let (dir, path) = temp("lc-choose-dense-profiles");
    let (mut h, asked) = app();
    // a user preset, exported for Lightroom into the folder, then deleted: the import brings it back
    let id = h.app.session.execute("preset.create", &json!({"name": "Mine"})).unwrap()["id"].clone();
    crate::panels::presets_manager::choose_xmp_folder(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    h.app.session.execute("preset.delete", &json!({"id": id})).unwrap();
    let before = h.app.session.presets.len();
    compact(&mut h);
    run(&mut h, "dialog.profileManager", json!({}));
    click(&mut h, "button:profileManagerImportFolder");
    answer(&mut h, &asked, PickKind::Folder, &[&path]);
    assert!(h.app.session.presets.len() > before, "file.importPresets imported the folder: {:?}", h.app.ui.take_toast().map(|t| t.text));
    drop(dir);
}

#[test]
fn watermark_editor_choose_fills_the_graphic() {
    let (mut h, asked) = app();
    h.app.ui.dialog = Some(Dialog::Watermark { wm: Default::default(), preset_name: String::new() });
    crate::panels::dialogs::choose_watermark_image(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::File, &["/logo.png"]);
    let Some(Dialog::Watermark { wm, .. }) = &h.app.ui.dialog else { panic!("the editor stays open") };
    assert_eq!(wm.image, "/logo.png");
}

#[test]
fn export_watermark_choose_fills_the_graphic() {
    let (mut h, asked) = app();
    run(&mut h, "dialog.export", json!({}));
    if let Some(Dialog::Export { opts, .. }) = &mut h.app.ui.dialog {
        opts.watermark = Some(Default::default());
    }
    crate::panels::dialogs::choose_watermark_image(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::File, &["/logo.png"]);
    let Some(Dialog::Export { opts, .. }) = &h.app.ui.dialog else { panic!("Export stays open") };
    assert_eq!(opts.watermark.as_ref().map(|w| w.image.as_str()), Some("/logo.png"));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn publish_service_watermark_choose_fills_the_graphic() {
    let (mut h, asked) = app();
    run(&mut h, "dialog.publishService", json!({}));
    if let Some(Dialog::PublishService { opts, .. }) = &mut h.app.ui.dialog {
        opts.watermark = Some(Default::default());
    }
    crate::panels::dialogs::choose_watermark_image(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::File, &["/logo.png"]);
    let Some(Dialog::PublishService { opts, .. }) = &h.app.ui.dialog else { panic!("the dialog stays open") };
    assert_eq!(opts.watermark.as_ref().map(|w| w.image.as_str()), Some("/logo.png"));
}

#[test]
fn external_editor_browse_fills_the_application() {
    let (mut h, asked) = app();
    assert_eq!(crate::choose::enabled(&h.app, "editors.chooseApplication"), Some(false), "no editor being edited");
    crate::panels::settings_external::start_draft();
    assert_eq!(crate::choose::enabled(&h.app, "editors.chooseApplication"), Some(true));
    crate::panels::settings_external::choose_application(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::File, &["/Applications/Editor.app"]);
    assert_eq!(crate::panels::settings_external::draft_application().as_deref(), Some("/Applications/Editor.app"));
}

#[test]
fn create_folder_asks_for_the_name_in_the_chosen_folder() {
    let (mut h, asked) = app();
    crate::panels::folders::choose_parent(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::Folder, &["/pics"]);
    let Some(Dialog::TextPrompt { command, params, .. }) = &h.app.ui.dialog else { panic!("the name is asked for") };
    assert_eq!((command.as_str(), &params["parent"]), ("folder.create", &json!("/pics")));
}

#[test]
fn denoise_install_from_file_checks_the_chosen_file() {
    let (mut h, asked) = app();
    crate::panels::denoise::choose_model_file(&mut h.app, &h.view.ctx);
    answer(&mut h, &asked, PickKind::File, &["/nowhere/model.onnx"]);
    assert!(h.app.caches.denoise.rejected.is_some(), "denoise.models.inspect ran, and its refusal is under the button");
    assert!(h.app.ui.take_toast().is_none(), "not as a toast");
}

// ------------------------------------------------------------------------ the commands (AC-3)

#[test]
fn choose_commands_are_listed_with_what_they_take_and_skip_the_chooser_with_a_path() {
    let (mut h, asked) = app();
    let all = crate::control::all_commands(&h.app);
    for (id, ..) in crate::choose::COMMANDS {
        let entry = all.as_array().unwrap().iter().find(|c| c["id"] == *id).unwrap_or_else(|| panic!("{id} is listed"));
        assert!(entry["params"].as_str().is_some_and(|p| !p.is_empty()), "{id} says what it takes");
    }
    run(&mut h, "catalog.new", json!({}));
    let r = h.request("engine.execute", json!({"command": "catalog.chooseLocation", "params": {"path": "/agent"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let Some(CatalogDialog::NewCatalog { parent, .. }) = &h.app.catalog_ui.dialog else { panic!("New Catalog stays open") };
    assert_eq!(parent, "/agent");
    assert!(asked.lock().unwrap().is_empty(), "a path given: no chooser");
    let r = h.app.run("lightroom.chooseLocation", json!({"path": "/x"}));
    assert!(r.is_err(), "no Lightroom import open: an error, not a crash");
    let r = h.app.run("catalog.chooseLocation", json!({"path": 3}));
    assert!(r.is_err(), "a path that isn't text is refused");
}
