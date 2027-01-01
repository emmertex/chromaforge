//! Metadata ▸ Image File Metadata (issue #2258), as a person meets it: the menu item previews in a window, its key does
//! it and says what came of it, and Settings and the menu hold the choices. Procedural files in temp directories only.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use crate::catalog_ui::CatalogDialog;
use crate::embedded_ui::Shown;
use crate::headless::Headless;
use crate::menubar::{MenuNode, menu_bar, run_item};
use crate::state::{Dialog, ViewMode, plain_toast_text};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);
const CHECK: &str = "photo.checkEmbeddedMetadata";
const READ: &str = "photo.readMetadataFromImageFiles";
const WRITE: &str = "photo.writeMetadataToImageFiles";
const SYNC: &str = "photo.syncMetadataWithImageFiles";

/// A small procedural JPEG at `path` whose XMP packet states `title`.
pub(crate) fn jpeg(path: &Path, title: &str) {
    jpeg_stating(path, &lcc_meta::Metadata { title: Some(title.into()), ..Default::default() });
}

/// A small procedural JPEG at `path` whose XMP packet states what `meta` does.
fn jpeg_stating(path: &Path, meta: &lcc_meta::Metadata) {
    let img = lcc_raster::Rgba8::from_fn(32, 24, |x, y| [(x * 7) as u8, (y * 9) as u8, 90, 255]);
    let xmp = lcc_meta::write_xmp(meta, None);
    let meta = lcc_codecs::EncodeMeta { xmp: Some(&xmp), ..Default::default() };
    std::fs::write(path, lcc_codecs::encode_jpeg(&lcc_codecs::EncodeImage::rgba8(&img), 90, Default::default(), &meta).unwrap()).unwrap();
}

/// An app whose library holds the files `make` puts into a folder of its own, all of them checked once; the first by
/// name is selected.
pub(crate) fn app(tag: &str, make: impl FnOnce(&Path)) -> (lcc_testkit::TempDir, Headless) {
    opened(tag, make, true)
}

/// [`app`], with files that were `checked` once or never.
fn opened(tag: &str, make: impl FnOnce(&Path), checked: bool) -> (lcc_testkit::TempDir, Headless) {
    let dir = lcc_testkit::TempDir::new(&format!("lc-ui-embedded-{tag}"));
    make(dir.path());
    let mut s = lcc_engine::Session::new().with_fs();
    s.execute("library.import", &json!({"paths": [dir.path().to_string_lossy()]})).unwrap();
    if checked {
        s.execute(CHECK, &json!({"scope": "all"})).unwrap();
    }
    let mut photos: Vec<_> = s.catalog.photos().map(|p| (p.file_name.clone(), p.id.0)).collect();
    photos.sort();
    s.execute("library.select", &json!({"ids": [photos[0].1]})).unwrap();
    let mut h = Headless::new(LccApp::new(s, Services { png: None, ..Default::default() }), [1400.0, 1000.0], 1.0);
    h.settle(T);
    (dir, h)
}

/// An app with one photo (`a.jpg`) whose title was changed in the catalog since it last agreed with the file.
pub(crate) fn retitled(tag: &str) -> (lcc_testkit::TempDir, PathBuf, Headless) {
    let (dir, mut h) = app(tag, |dir| jpeg(&dir.join("a.jpg"), "Before"));
    let file = dir.join("a.jpg");
    let id = id_of(&h, "a.jpg");
    h.app.session.execute("photo.setMeta", &json!({"ids": [id], "title": "After"})).unwrap();
    (dir, file, h)
}

pub(crate) fn id_of(h: &Headless, name: &str) -> u64 {
    h.app.session.catalog.photos().find(|p| p.file_name == name).unwrap().id.0
}

/// Library's grid, whose menu bar has the Metadata menu: with one photo open the app is in Develop, which has none.
fn in_library(h: &mut Headless) {
    let r = h.request("ui.set", json!({"module": "library", "view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Library);
}

fn window(h: &Headless) -> Option<Shown> {
    match &h.app.catalog_ui.dialog {
        Some(CatalogDialog::EmbeddedSync(shown)) => Some(shown.clone()),
        _ => None,
    }
}

/// Runs frames until the window shows something `done` holds for.
fn wait(h: &mut Headless, done: impl Fn(&Shown) -> bool) -> Shown {
    assert!(h.step_until(T, |h| window(h).is_some_and(|shown| done(&shown))), "the window: {:?}", h.app.catalog_ui.dialog);
    h.settle(T);
    window(h).unwrap()
}

pub(crate) fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

pub(crate) fn says(file: &Path, text: &str) -> bool {
    std::fs::read(file).unwrap().windows(text.len()).any(|w| w == text.as_bytes())
}

pub(crate) fn offers(h: &Headless, widget: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == widget)
}

fn visible(h: &mut Headless) -> Vec<u64> {
    h.app.session.visible_cloned().iter().map(|id| id.0).collect()
}

/// The check mark of menu item `id`, wherever it is in the menu bar.
fn check_mark(nodes: &[MenuNode], id: &str) -> Option<bool> {
    nodes.iter().find_map(|node| match node {
        MenuNode::Item { id: item, checked, .. } if item == id => *checked,
        MenuNode::Submenu { children, .. } => check_mark(children, id),
        _ => None,
    })
}

#[test]
fn the_menu_item_previews_in_the_dialog() {
    let (_dir, file, mut h) = retitled("preview");
    let before = std::fs::read(&file).unwrap();
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    let shown = wait(&mut h, |_| true);
    assert_eq!((shown.command.as_str(), shown.scope.as_deref()), (WRITE, Some("selection")));
    assert_eq!((&shown.report["preview"], &shown.report["plan"]["write"]), (&json!(true), &json!(1)), "{}", shown.report);
    assert_eq!(shown.report["counts"]["catalogNewer"], 1, "{}", shown.report);
    assert!(offers(&h, "button:embeddedConfirm"));
    assert_eq!(std::fs::read(&file).unwrap(), before, "a preview writes nothing");
    click(&mut h, "button:catalogCancel");
    h.settle(T);
    assert!(h.app.catalog_ui.dialog.is_none());
    assert_eq!(std::fs::read(&file).unwrap(), before, "and neither does Cancel");
}

#[test]
fn confirming_writes_the_file_and_shows_the_result() {
    let (_dir, file, mut h) = retitled("confirm");
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    wait(&mut h, |shown| shown.report["preview"] == true);
    click(&mut h, "button:embeddedConfirm");
    let shown = wait(&mut h, |shown| shown.report["preview"] == false);
    assert_eq!((&shown.report["written"], &shown.report["failed"], &shown.report["pending"]), (&json!(1), &json!(0), &json!(0)), "{}", shown.report);
    assert!(says(&file, "After") && !says(&file, "Before"));
    // (the report still has the plan it carried out)
    assert_eq!(shown.report["plan"]["write"], 1, "{}", shown.report);
    assert!(shown.confirmed().is_none(), "what was done is not offered again");
    click(&mut h, "button:embeddedClose");
    h.settle(T);
    assert!(h.app.catalog_ui.dialog.is_none());
}

/// The key writes the photos the preview was of, whatever is selected by the time it is clicked.
#[test]
fn confirming_writes_the_photos_that_were_previewed() {
    let names = ["a.jpg", "b.jpg"];
    let (dir, mut h) = app("previewed", |dir| names.iter().for_each(|name| jpeg(&dir.join(name), name)));
    let ids: Vec<u64> = names.iter().map(|name| id_of(&h, name)).collect();
    h.app.session.execute("photo.setMeta", &json!({"ids": ids, "title": "After"})).unwrap();
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    wait(&mut h, |shown| shown.report["plan"]["write"] == 1);
    click(&mut h, "radio:embeddedScopeAll");
    let shown = wait(&mut h, |shown| shown.report["plan"]["write"] == 2);
    h.app.session.execute("library.select", &json!({"ids": [ids[0]]})).unwrap();
    assert_eq!(shown.confirmed().unwrap().1["ids"], shown.report["ids"]);
    click(&mut h, "button:embeddedConfirm");
    let shown = wait(&mut h, |shown| shown.report["preview"] == false);
    assert_eq!(shown.report["written"], 2, "{}", shown.report);
    assert!(names.iter().all(|name| says(&dir.join(name), "After")));
}

/// Photo ids belong to one library: a window, or a report still to be shown, of another one could write into the files
/// of photos nobody looked at.
#[test]
fn another_library_takes_the_window_and_its_report_away() {
    let (dir, _file, mut h) = retitled("switch");
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    wait(&mut h, |_| true);
    h.app.run("app.openLibrary", json!({"path": dir.path().join("library-b").to_string_lossy()})).unwrap();
    h.settle(T);
    assert!(h.app.catalog_ui.dialog.is_none(), "{:?}", h.app.catalog_ui.dialog);

    // one that waits for another window to close
    h.app.ui.dialog = Some(Dialog::Settings { tab: "general".into() });
    h.app.run(CHECK, json!({"scope": "all"})).unwrap();
    assert!(h.step_until(T, |h| !h.app.session.embedded_job_running()));
    (0..5).for_each(|_| h.step());
    assert!(h.app.catalog_ui.dialog.is_none());
    h.app.run("app.openLibrary", json!({"path": dir.path().join("library-c").to_string_lossy()})).unwrap();
    h.app.ui.dialog = None;
    (0..5).for_each(|_| h.step());
    h.settle(T);
    assert!(h.app.catalog_ui.dialog.is_none(), "{:?}", h.app.catalog_ui.dialog);
}

#[test]
fn pending_changes_are_written_from_the_menu() {
    let (_dir, file, mut h) = retitled("pending");
    run_item(&mut h.app, "library.writePendingMetadata", json!({})).unwrap();
    let shown = wait(&mut h, |shown| shown.report["preview"] == true);
    assert_eq!((shown.scope.as_deref(), &shown.report["plan"]["write"]), (None, &json!(1)), "{}", shown.report);
    // (as an agent does it, without the mouse)
    let r = h.request("ui.dialog.confirm", json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    let shown = wait(&mut h, |shown| shown.report["preview"] == false);
    assert_eq!(shown.report["written"], 1, "{}", shown.report);
    assert!(says(&file, "After"));
    assert_eq!(h.app.session.embedded_pending(), (0, 0));
}

#[test]
fn a_selection_of_unsupported_photos_says_so() {
    let (_dir, mut h) = app("unsupported", |dir| {
        let img = lcc_raster::Rgba8::from_fn(16, 16, |x, y| [(x * 9) as u8, (y * 9) as u8, 30, 255]);
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(dir.join("a.png"), png).unwrap();
    });
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    let shown = wait(&mut h, |_| true);
    assert_eq!((&shown.report["total"], &shown.report["counts"]["unsupported"]), (&json!(1), &json!(1)), "{}", shown.report);
    assert!(shown.confirmed().is_none(), "there is nothing to write");
}

#[test]
fn another_choice_is_another_preview() {
    let (_dir, file, mut h) = retitled("conflict");
    jpeg(&file, "Elsewhere");
    run_item(&mut h.app, SYNC, json!({})).unwrap();
    let shown = wait(&mut h, |_| true);
    assert_eq!((&shown.report["counts"]["conflict"], &shown.report["plan"]["write"]), (&json!(1), &json!(0)), "{}", shown.report);
    assert!(shown.confirmed().is_none(), "a conflict is left unless a side is chosen");
    click(&mut h, "radio:embeddedConflictsCatalog");
    let shown = wait(&mut h, |shown| shown.report["plan"]["write"] == 1);
    assert_eq!(shown.conflicts, "catalog");
    click(&mut h, "radio:embeddedConflictsFile");
    let shown = wait(&mut h, |shown| shown.report["plan"]["read"] == 1);
    assert_eq!((shown.conflicts.as_str(), &shown.report["plan"]["write"]), ("file", &json!(0)), "{}", shown.report);
    click(&mut h, "button:embeddedConfirm");
    let shown = wait(&mut h, |shown| shown.report["preview"] == false);
    assert_eq!(shown.report["read"], 1, "{}", shown.report);
    assert_eq!(h.app.session.catalog.photos().next().unwrap().meta.title, "Elsewhere");
    assert!(says(&file, "Elsewhere"));
}

#[test]
fn a_check_shows_the_photos_that_differ() {
    let (_dir, mut h) = app("show", |dir| {
        jpeg(&dir.join("a.jpg"), "A");
        jpeg(&dir.join("b.jpg"), "B");
    });
    let b = id_of(&h, "b.jpg");
    h.app.session.execute("photo.setMeta", &json!({"ids": [b], "title": "Changed"})).unwrap();
    h.app.ui.view = ViewMode::Detail;
    run_item(&mut h.app, CHECK, json!({})).unwrap();
    let shown = wait(&mut h, |_| true);
    assert_eq!(shown.report["counts"]["inSync"], 1, "the selected photo: {}", shown.report);
    click(&mut h, "radio:embeddedScopeAll");
    let shown = wait(&mut h, |shown| shown.report["total"] == 2);
    assert_eq!((shown.scope.as_deref(), &shown.report["counts"]["catalogNewer"]), (Some("all"), &json!(1)), "{}", shown.report);
    click(&mut h, "button:embeddedShow-catalogNewer");
    h.settle(T);
    assert!(h.app.catalog_ui.dialog.is_none() && h.app.ui.view.is_grid());
    assert_eq!(visible(&mut h), [b]);
}

/// Show leads to the photos the number beside it counts and to no others: not to every photo that was never checked, and
/// not to an empty grid where the source that is open has none of them.
#[test]
fn show_leads_to_the_photos_counted() {
    for (key, elsewhere) in [("unknown", false), ("unknown", true), ("mismatch", true)] {
        let make = |dir: &Path| ["a.jpg", "b.jpg"].iter().for_each(|name| jpeg(&dir.join(name), name));
        let (_dir, mut h) = opened(&format!("counted-{key}-{elsewhere}"), make, false);
        let a = id_of(&h, "a.jpg");
        h.app.session.execute("photo.setMeta", &json!({"ids": [a], "title": "Changed"})).unwrap();
        run_item(&mut h.app, CHECK, json!({})).unwrap();
        let shown = wait(&mut h, |_| true);
        assert_eq!((&shown.report["total"], &shown.report["counts"]["unknown"]), (&json!(1), &json!(1)), "{}", shown.report);
        if elsewhere {
            h.app.session.execute("library.source", &json!({"kind": "quickCollection"})).unwrap();
            h.settle(T);
            assert!(visible(&mut h).is_empty());
        }
        click(&mut h, &format!("button:embeddedShow-{key}"));
        h.settle(T);
        assert_eq!(visible(&mut h), [a], "{key}, {elsewhere}");
        assert_eq!(h.app.session.active().map(|id| id.0), Some(a), "{key}, {elsewhere}: a key pressed now reaches this photo");
    }
}

/// Why a photo is left is said in the language of the app, with what follows the engine's words.
#[test]
fn reasons_are_translated() {
    use crate::i18n::{Locale, set_language, tr};
    use lcc_engine::embedded_sync::reasons;
    let (_dir, file, mut h) = retitled("reasons");
    jpeg(&file, "Elsewhere");
    run_item(&mut h.app, SYNC, json!({})).unwrap();
    let report = wait(&mut h, |_| true).report;
    let english = crate::embedded_ui::lines(&h.app, &report);
    assert!(english.len() == 1 && english[0].ends_with(reasons::CONFLICT), "{english:?}");
    set_language(Locale::De);
    let german = crate::embedded_ui::lines(&h.app, &report);
    let conflict = tr(reasons::CONFLICT).to_string();
    let lead = tr(reasons::ALSO_CHANGES).to_string();
    let named = crate::embedded_ui::reason(&format!("{} title, gps", reasons::ALSO_CHANGES));
    let failed = crate::embedded_ui::reason(&format!("{} disk full", reasons::NOT_RECORDED));
    let (title, unknown) = (tr("Title").to_string(), crate::embedded_ui::reason("os error 5"));
    set_language(Locale::En);
    assert_ne!(conflict, reasons::CONFLICT);
    assert!(german.len() == 1 && german[0].ends_with(&conflict), "{german:?}");
    assert_eq!(named, format!("{lead} {title}, GPS"));
    assert!(failed.ends_with(": disk full") && !failed.starts_with(reasons::NOT_RECORDED), "{failed}");
    assert_eq!(unknown, "os error 5", "what the system says stays as it is");
}

/// A preview made anew for another choice and stopped on its way has looked at some of the photos only: what it says
/// can't be confirmed, or the others would be written unseen. Another choice makes a whole one.
#[test]
fn a_preview_that_was_stopped_is_not_confirmed() {
    let names = ["a.jpg", "b.jpg", "c.jpg"];
    let (dir, mut h) = app("stopped", |dir| names.iter().for_each(|name| jpeg(&dir.join(name), name)));
    let ids: Vec<u64> = names.iter().map(|name| id_of(&h, name)).collect();
    h.app.session.execute("photo.setMeta", &json!({"ids": ids, "title": "After"})).unwrap();
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    wait(&mut h, |shown| shown.report["plan"]["write"] == 1);
    // (a drag holds the job back, so that it can be stopped after one photo)
    h.app.session.begin_interaction("Exposure").unwrap();
    click(&mut h, "radio:embeddedScopeAll");
    let began = std::time::Instant::now();
    let r = loop {
        let r = h.app.session.execute("photo.embeddedMetadataPump", &json!({"budgetMs": 0})).unwrap();
        if r["done"] != 0 {
            break r;
        }
        assert!(began.elapsed() < T, "{r}");
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(r, json!({"running": true, "done": 1, "total": 3}));
    assert_eq!(h.request("ui.dialog.confirm", json!({}), T)["ok"], false, "the preview is still being made");
    assert!(window(&h).is_some());
    assert!(h.app.session.activity.cancel_all() > 0);
    h.app.session.end_interaction().unwrap();
    let shown = wait(&mut h, |shown| shown.report["cancelled"] == true);
    assert_eq!((&shown.report["done"], &shown.report["plan"]["write"]), (&json!(1), &json!(1)), "{}", shown.report);
    assert!(shown.confirmed().is_none(), "two photos were not looked at");
    click(&mut h, "radio:embeddedScopeView");
    let shown = wait(&mut h, |shown| shown.report["cancelled"] == false);
    assert_eq!((&shown.report["done"], &shown.report["plan"]["write"]), (&json!(3), &json!(3)), "{}", shown.report);
    assert!(shown.confirmed().is_some());
    assert!(names.iter().all(|name| !says(&dir.join(name), "After")), "nothing was written");
}

/// A preview of writing `a.jpg` (changed in the catalog) and `b.jpg` (changed on both sides, so left), then asked for
/// anew to replace what differs too, with a drag that holds that job back. Gives the window as it was before.
fn replacing_too(tag: &str) -> (lcc_testkit::TempDir, Headless, Shown) {
    let names = ["a.jpg", "b.jpg"];
    let (dir, mut h) = app(tag, |dir| names.iter().for_each(|name| jpeg(&dir.join(name), name)));
    let ids: Vec<u64> = names.iter().map(|name| id_of(&h, name)).collect();
    h.app.session.execute("photo.setMeta", &json!({"ids": ids, "title": "After"})).unwrap();
    jpeg(&dir.join("b.jpg"), "Elsewhere");
    h.app.session.execute("library.select", &json!({"ids": ids})).unwrap();
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    let before = wait(&mut h, |shown| shown.report["preview"] == true);
    assert_eq!(before.report["plan"], json!({"write": 1, "left": 1, "differing": 2}), "{}", before.report);
    h.app.session.begin_interaction("Exposure").unwrap();
    click(&mut h, "check:embeddedOverwrite");
    assert!(window(&h).unwrap().overwrite && h.app.session.embedded_job_running());
    (dir, h, before)
}

/// A script that pumps does not end the job a person waits for: the window would keep the old numbers beside the new
/// choice, and its key would do what they do not say.
#[test]
fn a_script_leaves_the_job_of_a_window_alone() {
    let (dir, mut h, _) = replacing_too("pumped");
    for _ in 0..3 {
        let r = h.request("engine.execute", json!({"command": "photo.embeddedMetadataPump", "params": {"budgetMs": 1000}}), T);
        assert_eq!(r["result"], json!({"running": true, "done": 0, "total": 2}), "{r}");
    }
    assert_eq!(h.request("ui.dialog.confirm", json!({}), T)["ok"], false, "the numbers are still those of the other choice");
    h.app.session.end_interaction().unwrap();
    let shown = wait(&mut h, |shown| shown.report["plan"]["write"] == 2);
    assert_eq!(shown.confirmed().unwrap().1["overwrite"], true, "{shown:?}");
    assert!(!says(&dir.join("a.jpg"), "After") && says(&dir.join("b.jpg"), "Elsewhere"), "nothing was written");
}

/// Once a person's job was stopped a script can't start another before the window has the report: it would be taken
/// for the one the window waits for.
#[test]
fn a_script_waits_for_the_report_of_a_stopped_job() {
    let (_dir, mut h, _) = replacing_too("stopped-script");
    assert!(h.app.session.activity.cancel_all() > 0);
    let r = h.request("engine.execute", json!({"command": SYNC, "params": {"scope": "all", "background": true}}), T);
    assert_eq!(r["ok"], false, "{r}");
    h.app.session.end_interaction().unwrap();
    let shown = wait(&mut h, |shown| shown.report["cancelled"] == true);
    assert_eq!((shown.command.as_str(), &shown.report["command"]), (WRITE, &json!(WRITE)), "{}", shown.report);
    assert!(shown.confirmed().is_none());
}

/// A new preview that ends without a report takes the choice back: what can be confirmed is what the numbers say.
#[test]
fn a_preview_that_never_came_takes_the_choice_back() {
    let (_dir, mut h, before) = replacing_too("lost");
    h.app.session.embedded_stop();
    h.app.session.end_interaction().unwrap();
    h.settle(T);
    let shown = window(&h).unwrap();
    assert_eq!(shown, before);
    assert_eq!(shown.confirmed().unwrap().1["overwrite"], false);
}

/// A preview that can't be made anew (a script's job is in the way) takes the choice back: the numbers on screen are
/// those of what the key does.
#[test]
fn a_preview_that_is_refused_takes_the_choice_back() {
    let names = ["a.jpg", "b.jpg"];
    let (dir, mut h) = app("refused-again", |dir| names.iter().for_each(|name| jpeg(&dir.join(name), name)));
    let ids: Vec<u64> = names.iter().map(|name| id_of(&h, name)).collect();
    h.app.session.execute("photo.setMeta", &json!({"ids": ids, "title": "After"})).unwrap();
    jpeg(&dir.join("b.jpg"), "Elsewhere");
    h.app.session.execute("library.select", &json!({"ids": ids})).unwrap();
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    let before = wait(&mut h, |shown| shown.report["preview"] == true);
    // (a drag holds the script's job, so that it is still there at the click)
    h.app.session.begin_interaction("Exposure").unwrap();
    h.app.session.execute(CHECK, &json!({"scope": "all", "background": true})).unwrap();
    h.app.ui.toasts.clear();
    click(&mut h, "check:embeddedOverwrite");
    h.step();
    assert!(!h.app.ui.toasts.is_empty(), "the new preview was asked for and refused");
    let shown = window(&h).unwrap();
    assert_eq!(shown, before);
    assert_eq!(shown.confirmed().unwrap().1["overwrite"], false);
    h.app.session.embedded_stop();
    h.app.session.end_interaction().unwrap();
}

/// What a read holds back is no problem the catalog keeps: Show leads to those photos all the same.
#[test]
fn what_a_read_held_back_can_be_shown() {
    let stating = |label: &str, title: &str| lcc_meta::Metadata { label: Some(label.into()), title: Some(title.into()), ..Default::default() };
    let (dir, mut h) = app("held", |dir| {
        jpeg_stating(&dir.join("a.jpg"), &stating("Red", "Before"));
        jpeg(&dir.join("b.jpg"), "B");
    });
    let a = id_of(&h, "a.jpg");
    // (no label set knows the name)
    jpeg_stating(&dir.join("a.jpg"), &stating("Approved", "After"));
    run_item(&mut h.app, READ, json!({})).unwrap();
    wait(&mut h, |shown| shown.report["preview"] == true);
    click(&mut h, "button:embeddedConfirm");
    let shown = wait(&mut h, |shown| shown.report["preview"] == false);
    assert_eq!((&shown.report["read"], &shown.report["held"], &shown.report["failed"]), (&json!(1), &json!(1), &json!(0)), "{}", shown.report);
    click(&mut h, "button:embeddedShow-held");
    h.settle(T);
    assert_eq!(visible(&mut h), [a]);
}

#[test]
fn a_file_that_was_refused_can_be_shown() {
    let (dir, mut h) = app("problem", |dir| {
        jpeg(&dir.join("a.jpg"), "A");
        jpeg(&dir.join("b.jpg"), "B");
    });
    let a = id_of(&h, "a.jpg");
    h.app.session.execute("photo.setMeta", &json!({"ids": [a], "title": "Changed"})).unwrap();
    let file = dir.join("a.jpg");
    let bytes = [std::fs::read(&file).unwrap().as_slice(), b"a second picture".as_slice()].concat();
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    wait(&mut h, |shown| shown.report["preview"] == true);
    // (the preview reads the file, and offers nothing for one it refuses: this one gets its trailer afterwards)
    std::fs::write(&file, &bytes).unwrap();
    click(&mut h, "button:embeddedConfirm");
    let shown = wait(&mut h, |shown| shown.report["preview"] == false);
    assert_eq!((&shown.report["written"], &shown.report["failed"]), (&json!(0), &json!(1)), "{}", shown.report);
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    click(&mut h, "button:embeddedShow-failed");
    h.settle(T);
    assert_eq!(visible(&mut h), [a]);
}

/// While one job works another is refused, and a shortcut says so as the menus do.
#[test]
fn a_refused_call_says_why() {
    let (_dir, _file, mut h) = retitled("busy");
    h.app.run("app.setShortcut", json!({"id": CHECK, "shortcut": "Shift+K"})).unwrap();
    // (a drag holds the job back)
    h.app.session.begin_interaction("Exposure").unwrap();
    run_item(&mut h.app, WRITE, json!({})).unwrap();
    let refusal = plain_toast_text(run_item(&mut h.app, CHECK, json!({})).unwrap_err());
    h.app.ui.toasts.clear();
    assert_eq!(h.request("ui.key", json!({"key": "K", "shift": true}), T)["ok"], true);
    h.step();
    let said: Vec<&str> = h.app.ui.toasts.iter().map(|toast| toast.text.as_str()).collect();
    assert!(said.contains(&refusal.as_str()), "{said:?} / {refusal}");
    for command in [CHECK, READ, WRITE, SYNC, "library.writePendingMetadata"] {
        assert!(crate::menubar::tells_refusal(command), "{command}");
    }
    h.app.session.end_interaction().unwrap();
    assert_eq!(wait(&mut h, |_| true).command, WRITE, "the first one goes on");
}

#[test]
fn a_report_waits_for_the_window_that_is_open() {
    let (_dir, _file, mut h) = retitled("waits");
    h.app.ui.dialog = Some(Dialog::Settings { tab: "general".into() });
    h.app.run(CHECK, json!({})).unwrap();
    assert!(h.step_until(T, |h| !h.app.session.embedded_job_running()));
    (0..5).for_each(|_| h.step());
    assert!(h.app.catalog_ui.dialog.is_none(), "not over Settings");
    h.app.ui.dialog = None;
    assert_eq!(wait(&mut h, |_| true).command, CHECK);
}

#[test]
fn a_script_gets_its_result_and_no_window() {
    let (_dir, file, mut h) = retitled("script");
    let run = |h: &mut Headless, command: &str, params: Value| {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{command}: {r}");
        r["result"].clone()
    };
    let r = run(&mut h, WRITE, json!({}));
    assert_eq!((&r["preview"], &r["plan"]["write"]), (&json!(true), &json!(1)), "{r}");
    // in the background too, though the app pumps the job itself
    let r = run(&mut h, WRITE, json!({"confirm": true, "background": true}));
    assert_eq!(r["started"], true, "{r}");
    let began = std::time::Instant::now();
    let result = loop {
        let r = run(&mut h, "photo.embeddedMetadataPump", json!({}))["result"].clone();
        if !r.is_null() {
            break r;
        }
        assert!(began.elapsed() < T, "no result");
    };
    assert_eq!(result["written"], 1);
    assert!(run(&mut h, "photo.embeddedMetadataPump", json!({}))["result"].is_null(), "a result is given once");
    assert!(says(&file, "After"));
    h.settle(T);
    assert!(h.app.catalog_ui.dialog.is_none());
}

#[test]
fn a_call_with_wrong_parameters_is_refused_and_opens_nothing() {
    let (_dir, _file, mut h) = retitled("refused");
    for params in [json!({"scope": "everything"}), json!({"ids": "all"}), json!({"confirm": "yes"}), json!({"nonsense": 1})] {
        assert!(h.app.run(WRITE, params.clone()).is_err(), "{params}");
    }
    (0..5).for_each(|_| h.step());
    assert!(h.app.catalog_ui.dialog.is_none() && !h.app.session.embedded_job_running());
}

#[test]
fn the_toggle_shows_its_check_mark() {
    const ID: &str = "library.toggleWriteMetadataOnClose";
    let (_dir, _file, mut h) = retitled("toggle");
    in_library(&mut h);
    let mark = |h: &Headless| menu_bar(&h.app).iter().find_map(|(_, nodes)| check_mark(nodes, ID));
    assert_eq!(mark(&h), Some(false), "it is in the menus, and off");
    run_item(&mut h.app, ID, json!({})).unwrap();
    assert_eq!(mark(&h), Some(true));
    // the baselines it notes are the app's own work, and end
    assert!(h.step_until(T, |h| !h.app.session.embedded_wants_pump()));
    assert!(h.app.catalog_ui.dialog.is_none());
}

#[test]
fn the_settings_checks_change_the_preferences() {
    let (_dir, _file, mut h) = retitled("settings");
    let was = h.app.session.embedded;
    assert!(was.title && !was.gps && !was.write_on_close, "the defaults");
    h.app.ui.dialog = Some(Dialog::Settings { tab: "import".into() });
    h.settle(T);
    for id in ["check:settings.embeddedOnClose", "check:settings.embeddedTitle", "check:settings.embeddedGps"] {
        crate::settings_screen::reveal(&mut h, id);
        click(&mut h, id);
        h.settle(T);
    }
    let now = h.app.session.embedded;
    assert!(!now.title && now.gps && now.write_on_close, "{now:?}");
    assert_eq!((now.rating, now.keywords, now.pick), (was.rating, was.keywords, was.pick), "the others stay");
}

/// Android can end the app without a quit that asks: the option is offered neither in Settings nor in the menu there. The
/// categories, and writing what waits by hand, are.
#[test]
fn the_quit_option_is_not_offered_on_android() {
    fn enabled(nodes: &[MenuNode], id: &str) -> Option<bool> {
        nodes.iter().find_map(|node| match node {
            MenuNode::Item { id: item, enabled, .. } if item == id => Some(*enabled),
            MenuNode::Submenu { children, .. } => enabled(children, id),
            _ => None,
        })
    }
    let (_dir, _file, mut h) = retitled("android");
    in_library(&mut h);
    h.app.session.host = lcc_engine::embedded_sync::Host::Android;
    let offered = |h: &Headless, id: &str| menu_bar(&h.app).iter().find_map(|(_, nodes)| enabled(nodes, id));
    assert_eq!(offered(&h, "library.toggleWriteMetadataOnClose"), Some(false));
    assert_eq!(offered(&h, "library.writePendingMetadata"), Some(true));
    h.app.ui.dialog = Some(Dialog::Settings { tab: "import".into() });
    h.settle(T);
    crate::settings_screen::reveal(&mut h, "check:settings.embeddedTitle");
    assert!(offers(&h, "check:settings.embeddedTitle") && !offers(&h, "check:settings.embeddedOnClose"));
}
