use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::state::Dialog;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-ui-drop-import-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn path(&self, rel: &str) -> String {
        self.0.join(rel).to_string_lossy().to_string()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_png(path: &str, seed: u8) {
    let (w, h) = (24usize, 16usize);
    let data: Vec<[u8; 4]> = (0..w * h).map(|i| [(i % w * 9) as u8, (i / w * 13) as u8, seed, 255]).collect();
    let img = lcc_raster::Rgba8 { width: w, height: h, data };
    let bytes = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
    std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
}

/// A file in a watched folder, last modified an hour ago: the watched-folder rule waits for a file to
/// be left alone for two seconds of real time, which a test that steps a few frames would race
/// against (on a fast machine the scan that should hand the file out comes too early and the test
/// passes without testing anything).
fn age(path: &str) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
}

fn app(dir: &Scratch) -> Headless {
    write_png(&dir.path("trip/a.png"), 1);
    write_png(&dir.path("trip/b.png"), 2);
    let session = lcc_engine::Session::new().with_fs();
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), [1300.0, 900.0], 1.0);
    for _ in 0..4 {
        h.step();
    }
    h
}

fn drop_files(h: &mut Headless, paths: &[String], hover: bool) {
    let r = h.request("ui.dropFiles", json!({"paths": paths, "hover": hover}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
}

fn overlay(h: &Headless) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == "dropOverlay")
}

fn said(h: &Headless, word: &str) -> bool {
    h.painted_text().iter().any(|t| t.contains(word))
}

fn photos(h: &Headless) -> usize {
    h.app.session.catalog.photos().count()
}

#[test]
fn hovering_says_what_a_drop_will_do_and_lets_go_when_the_files_leave() {
    let dir = Scratch::new("hover");
    let mut h = app(&dir);

    {
        assert!(!overlay(&h), "nothing is dragged over the window");
        drop_files(&mut h, &[dir.path("trip/a.png"), dir.path("trip/b.png")], true);
        assert!(overlay(&h), "the window shows where to drop");
        assert!(said(&h, "review 2 items"), "photos are reviewed by default: {:?}", h.painted_text());
        drop_files(&mut h, &[dir.path("trip")], true);
        assert!(said(&h, "review 1 item"), "a folder is reviewed: {:?}", h.painted_text());
        h.app.ui.settings.import_dropped_directly = true;
        drop_files(&mut h, &[dir.path("trip")], true);
        assert!(said(&h, "import 1 item"), "without review: {:?}", h.painted_text());
        drop_files(&mut h, &[], true);
        assert!(!overlay(&h), "the files left the window");
    }

    {
        let dir = Scratch::new("hover-presets");
        std::fs::write(dir.path("warm.lcpreset"), "{}").unwrap();
        drop_files(&mut h, &[dir.path("warm.lcpreset")], true);
        assert!(overlay(&h));
        assert!(said(&h, "1 preset"), "{:?}", h.painted_text());
        assert!(!said(&h, "review"), "presets are not reviewed");
    }

    {
        drop_files(&mut h, &[String::new()], true);
        assert!(overlay(&h));
        assert!(said(&h, "Drop to import"), "{:?}", h.painted_text());
    }
}

#[test]
fn dropped_photo_files_open_the_import_review_by_default() {
    assert!(!crate::state::AppSettings::default().import_dropped_directly, "off by default");
    let older: crate::state::AppSettings = serde_json::from_value(json!({})).unwrap();
    assert!(!older.import_dropped_directly, "a settings file from before the option reviews drops");
    let dir = Scratch::new("files-review");
    let mut h = app(&dir);
    drop_files(&mut h, &[dir.path("trip/a.png"), dir.path("trip/b.png")], false);
    assert!(h.step_until(SETTLE, |h| matches!(h.app.ui.dialog, Some(Dialog::Import { .. }))), "the review opens");
    let Some(Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import review") };
    assert_eq!(opts.candidates.len(), 2, "both files are listed");
    assert_eq!(photos(&h), 0, "nothing is imported until the review is confirmed");
}

#[test]
fn with_the_option_dropped_photos_and_folders_are_imported_at_once() {
    let saved: crate::state::AppSettings = serde_json::from_value(json!({"importDroppedDirectly": true})).unwrap();
    assert!(saved.import_dropped_directly, "the saved choice is kept");
    let dir = Scratch::new("folder-direct");
    let mut h = app(&dir);
    h.app.ui.settings.import_dropped_directly = true;
    drop_files(&mut h, &[dir.path("trip")], false);
    assert!(h.step_until(SETTLE, |h| photos(h) == 2 && h.app.import.is_none()), "the folder's photos arrive");
    assert!(h.app.ui.dialog.is_none(), "no review");
}

#[test]
fn dropped_photo_files_are_imported_at_once_with_the_option() {
    let dir = Scratch::new("direct");
    let mut h = app(&dir);
    h.app.ui.settings.import_dropped_directly = true;
    drop_files(&mut h, &[dir.path("trip/a.png"), dir.path("trip/b.png")], false);
    assert!(h.step_until(SETTLE, |h| photos(h) == 2 && h.app.import.is_none()), "both photos arrive");
    assert!(h.app.ui.dialog.is_none(), "no review");
}

#[test]
fn a_drop_while_a_dialog_is_open_leaves_the_dialog_and_imports_nothing() {
    let dir = Scratch::new("dialog");
    let mut h = app(&dir);
    h.app.ui.dialog = Some(Dialog::WhatsNew);
    drop_files(&mut h, &[dir.path("trip/a.png")], true);
    assert!(overlay(&h), "the window still answers the hover");
    assert!(said(&h, "Close the open dialog"), "{:?}", h.painted_text());
    drop_files(&mut h, &[dir.path("trip")], false);
    for _ in 0..30 {
        h.step();
    }
    assert!(matches!(h.app.ui.dialog, Some(Dialog::WhatsNew)), "the open dialog stays");
    assert!(h.app.scan.is_none() && h.app.import.is_none(), "no scan or import started");
    assert_eq!(photos(&h), 0);
    assert!(h.app.ui.toast().is_some(), "the person is told why");
}

fn candidates(h: &Headless) -> Vec<String> {
    match &h.app.ui.dialog {
        // Path::file_name reads both separators: a Windows scan hands out "\" paths, where rsplit('/')
        // would keep the whole path.
        Some(Dialog::Import { opts }) => opts
            .candidates
            .iter()
            .map(|c| std::path::Path::new(&c.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
            .collect(),
        _ => Vec::new(),
    }
}

fn open_import_dialog(h: &mut Headless) {
    h.app.ui.dialog = Some(Dialog::Import { opts: Box::new(crate::import::ImportDialog::empty()) });
    h.step();
}

#[test]
fn a_folder_dropped_on_the_import_dialog_is_scanned_into_it() {
    let dir = Scratch::new("dlg-folder");
    let mut h = app(&dir);
    open_import_dialog(&mut h);
    drop_files(&mut h, &[dir.path("trip")], false);
    assert!(!said(&h, "Close the open dialog"), "no refusal: {:?}", h.painted_text());
    assert!(h.step_until(SETTLE, |h| candidates(h).len() == 2), "the folder's photos are listed: {:?}", candidates(&h));
    assert_eq!(photos(&h), 0, "nothing is imported until the review is confirmed");
}

#[test]
fn a_drop_on_the_import_dialog_replaces_its_source() {
    let dir = Scratch::new("dlg-replace");
    let mut h = app(&dir);
    write_png(&dir.path("other/c.png"), 3);
    open_import_dialog(&mut h);
    drop_files(&mut h, &[dir.path("trip")], false);
    assert!(h.step_until(SETTLE, |h| candidates(h).len() == 2 && h.app.scan.is_none()));
    drop_files(&mut h, &[dir.path("other")], false);
    assert!(h.step_until(SETTLE, |h| candidates(h) == ["c.png"]), "only the dropped folder's photos: {:?}", candidates(&h));
}

#[test]
fn photo_files_dropped_on_the_import_dialog_are_listed_as_chosen_files() {
    let dir = Scratch::new("dlg-files");
    let mut h = app(&dir);
    open_import_dialog(&mut h);
    drop_files(&mut h, &[dir.path("trip/a.png")], false);
    assert!(h.step_until(SETTLE, |h| candidates(h) == ["a.png"]), "{:?}", candidates(&h));
}

#[test]
fn a_folder_dropped_on_the_import_dialog_follows_include_subfolders() {
    let dir = Scratch::new("dlg-subfolders");
    let mut h = app(&dir);
    write_png(&dir.path("trip/deep/c.png"), 3);
    open_import_dialog(&mut h);
    if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.subfolders = false;
    }
    drop_files(&mut h, &[dir.path("trip")], false);
    assert!(h.step_until(SETTLE, |h| candidates(h).len() == 2), "without subfolders: {:?}", candidates(&h));
    assert!(h.step_until(SETTLE, |h| h.app.scan.is_none()));
    if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.subfolders = true;
    }
    drop_files(&mut h, &[dir.path("trip")], false);
    assert!(h.step_until(SETTLE, |h| candidates(h).len() == 3), "with subfolders: {:?}", candidates(&h));
}

#[test]
fn the_import_dialog_reviews_a_drop_even_when_drops_import_directly() {
    let dir = Scratch::new("dlg-direct");
    let mut h = app(&dir);
    h.app.ui.settings.import_dropped_directly = true;
    open_import_dialog(&mut h);
    drop_files(&mut h, &[dir.path("trip")], false);
    assert!(h.step_until(SETTLE, |h| candidates(h).len() == 2), "{:?}", candidates(&h));
    assert_eq!(photos(&h), 0, "nothing imported unseen");
}

#[test]
fn a_drop_on_the_import_dialog_while_a_scan_runs_is_refused() {
    let dir = Scratch::new("dlg-busy");
    let mut h = app(&dir);
    write_png(&dir.path("other/c.png"), 3);
    open_import_dialog(&mut h);
    let _scan = crate::import::stall_scan(&mut h.app);
    drop_files(&mut h, &[dir.path("other")], true);
    assert!(said(&h, "An import is running"), "no replace hint while busy: {:?}", h.painted_text());
    drop_files(&mut h, &[dir.path("other")], false);
    for _ in 0..30 {
        h.step();
    }
    assert!(h.app.scan.is_some() && h.app.import.is_none(), "the running scan was left alone and nothing else started");
    assert!(candidates(&h).is_empty(), "the dialog's source is unchanged");
    assert!(h.app.ui.toast().is_some(), "the person is told why");
}

#[test]
fn a_drop_on_the_import_dialog_leaves_the_immich_source_for_files() {
    let dir = Scratch::new("dlg-immich");
    let mut h = app(&dir);
    open_import_dialog(&mut h);
    if let Some(Dialog::Import { opts }) = &mut h.app.ui.dialog {
        opts.immich = true;
    }
    drop_files(&mut h, &[dir.path("trip")], false);
    assert!(h.step_until(SETTLE, |h| candidates(h).len() == 2), "{:?}", candidates(&h));
    let Some(Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import dialog") };
    assert!(!opts.immich, "the dropped folder is shown under Files & folders");
}

#[test]
fn the_hint_over_the_import_dialog_says_the_drop_replaces_its_source() {
    let dir = Scratch::new("dlg-hint");
    let mut h = app(&dir);
    open_import_dialog(&mut h);
    drop_files(&mut h, &[dir.path("trip")], true);
    assert!(said(&h, "replace the import source"), "{:?}", h.painted_text());
    assert!(!said(&h, "Close the open dialog"), "{:?}", h.painted_text());
}

/// The scan of a dropped folder finishing while another dialog is open (the face model's licence, Settings…)

#[test]
fn a_finished_scan_waits_for_the_open_dialog_before_opening_the_review() {
    let dir = Scratch::new("waits");
    let mut h = app(&dir);
    crate::import::open(&mut h.app, vec![dir.path("trip")]).unwrap();
    h.app.ui.dialog = Some(Dialog::WhatsNew);
    assert!(h.step_until(SETTLE, |h| h.app.scan.is_none()), "the scan ends");
    for _ in 0..10 {
        h.step();
    }
    assert!(matches!(h.app.ui.dialog, Some(Dialog::WhatsNew)), "the dialog the person had open stays");
    h.app.ui.dialog = None;
    assert!(h.step_until(T, |h| matches!(h.app.ui.dialog, Some(Dialog::Import { .. }))), "the review opens once the dialog is closed");
    let Some(Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import review") };
    assert_eq!(opts.candidates.len(), 2, "the scan's photos were kept");
}

#[test]
fn a_waiting_review_is_dropped_when_another_library_opens() {
    let dir = Scratch::new("switch");
    let mut h = app(&dir);
    crate::import::open(&mut h.app, vec![dir.path("trip")]).unwrap();
    h.app.ui.dialog = Some(Dialog::Settings { tab: "general".into() });
    assert!(h.step_until(SETTLE, |h| h.app.scan.is_none()), "the scan ends");
    h.step();
    let stale = h.app.review_pending.clone().expect("the review waits behind Settings");
    h.app.run("app.openLibrary", json!({"path": dir.path("other")})).unwrap();
    h.app.ui.dialog = None;
    for _ in 0..10 {
        h.step();
    }
    assert!(h.app.ui.dialog.is_none(), "no review from the other library opens");
    assert!(h.app.review_pending.is_none());

    assert!(crate::panels::dialogs::confirm_dialog(&mut h.app, &stale).is_err());
    for _ in 0..10 {
        h.step();
    }
    assert!(h.app.import.is_none(), "nothing is imported");
    assert_eq!(photos(&h), 0);
}

#[test]
fn a_waiting_review_never_replaces_a_running_import() {
    let dir = Scratch::new("pending-running");
    let mut h = app(&dir);
    write_png(&dir.path("more/c.png"), 3);
    crate::import::open(&mut h.app, vec![dir.path("trip")]).unwrap();
    h.app.ui.dialog = Some(Dialog::WhatsNew);
    assert!(h.step_until(SETTLE, |h| h.app.scan.is_none()), "the scan ends");
    h.step();
    assert!(h.app.review_pending.is_some(), "the review waits behind the dialog");
    assert!(crate::import::start_paths(&mut h.app, vec![dir.path("more")]).is_err(), "no second import starts");
    assert!(h.app.import.is_none());
    h.app.ui.dialog = None;
    h.step();
    let Some(review) = h.app.ui.dialog.clone() else { panic!("the review opens once the dialog is closed") };
    assert!(matches!(review, Dialog::Import { .. }));

    h.app.import = Some(crate::import::ImportTask::new(vec![dir.path("more")], json!({"mode": "add"}), 0, false));
    assert!(crate::panels::dialogs::confirm_dialog(&mut h.app, &review).is_err(), "the review's OK is refused");
    assert_eq!(h.app.import.as_ref().map(|t| t.total), Some(1), "the running import stays");
    assert!(h.step_until(SETTLE, |h| h.app.import.is_none()), "it runs to the end");
    assert_eq!(photos(&h), 1, "only the running import's photo arrives");
}

#[test]
fn a_drop_while_an_import_runs_is_refused() {
    let dir = Scratch::new("running");
    let mut h = app(&dir);
    write_png(&dir.path("more/c.png"), 3);
    let _scan = crate::import::stall_scan(&mut h.app);
    drop_files(&mut h, &[dir.path("more/c.png")], true);
    assert!(said(&h, "An import is running"), "{:?}", h.painted_text());
    assert!(!said(&h, "review"), "{:?}", h.painted_text());
    drop_files(&mut h, &[dir.path("more")], false);
    for _ in 0..30 {
        h.step();
    }
    assert!(h.app.ui.dialog.is_none(), "no review opened");
    assert!(h.app.scan.is_some() && h.app.import.is_none(), "the running scan was left alone and nothing else started");
    assert!(h.app.ui.toast().is_some(), "the person is told why");
    assert_eq!(photos(&h), 0);
}

#[test]
fn a_drop_while_a_browse_scan_runs_is_refused_for_files_and_folders() {
    for direct in [false, true] {
        let dir = Scratch::new("running-browse");
        let mut h = app(&dir);
        write_png(&dir.path("more/c.png"), 3);
        let _scan = crate::import::stall_scan_of(&mut h.app, true);
        drop_files(&mut h, &[dir.path("more/c.png")], true);
        assert!(said(&h, "An import is running"), "{:?}", h.painted_text());
        let dropped = if direct { dir.path("more/c.png") } else { dir.path("more") };
        drop_files(&mut h, &[dropped], false);
        for _ in 0..30 {
            h.step();
        }
        assert!(h.app.ui.dialog.is_none() && h.app.import.is_none(), "direct={direct}: nothing started");
        assert!(h.app.scan.is_some(), "the browse was left alone");
        assert!(h.app.ui.toast().is_some(), "the person is told why");
    }
}

#[test]
fn hovering_photos_while_a_lightroom_import_is_pending_says_they_will_be_refused() {
    let dir = Scratch::new("lightroom");
    let mut h = app(&dir);
    let _task = crate::lightroom_import::stall_import(&mut h.app);
    drop_files(&mut h, &[dir.path("trip")], true);
    assert!(said(&h, "Finish the catalog import"), "{:?}", h.painted_text());
    assert!(!said(&h, "review"), "{:?}", h.painted_text());
    drop_files(&mut h, &[dir.path("trip")], false);
    assert!(h.app.ui.dialog.is_none(), "no review opened");
    assert!(h.app.ui.toast().is_some(), "the person is told why");
    assert_eq!(photos(&h), 0);
}

#[test]
fn a_drop_on_the_import_dialog_while_a_lightroom_import_is_pending_is_refused() {
    let dir = Scratch::new("dlg-lightroom");
    let mut h = app(&dir);
    open_import_dialog(&mut h);
    let _task = crate::lightroom_import::stall_import(&mut h.app);
    drop_files(&mut h, &[dir.path("trip")], true);
    assert!(said(&h, "Finish the catalog import"), "{:?}", h.painted_text());
    assert!(!said(&h, "replace the import source"), "{:?}", h.painted_text());
    drop_files(&mut h, &[dir.path("trip")], false);
    for _ in 0..30 {
        h.step();
    }
    assert!(h.app.scan.is_none() && h.app.import.is_none(), "nothing started");
    assert!(candidates(&h).is_empty(), "the dialog's source is unchanged");
    assert!(said(&h, "Finish the catalog import"), "the person is told why: {:?}", h.painted_text());
}

#[test]
fn drop_files_with_a_non_string_path_is_rejected_and_drops_nothing() {
    let dir = Scratch::new("badpaths");
    let mut h = app(&dir);
    let r = h.request("ui.dropFiles", json!({"paths": [dir.path("trip"), 7]}), T);
    assert_eq!(r["ok"], false, "{r}");
    for _ in 0..30 {
        h.step();
    }
    assert!(h.app.ui.dialog.is_none(), "nothing was dropped");
    assert_eq!(photos(&h), 0);
}

#[test]
fn photos_dropped_with_no_library_open_wait_for_one() {
    let dir = Scratch::new("no-library");
    let mut h = app(&dir);
    h.app.library_problem = Some(crate::panels::library_problem::LibraryProblem::new(dir.path("Gone"), "not found"));
    std::fs::write(dir.path("warm.lcpreset"), "{}").unwrap();
    drop_files(&mut h, &[dir.path("trip/a.png"), dir.path("warm.lcpreset")], true);
    assert!(said(&h, "once a catalog is open"), "{:?}", h.painted_text());
    assert!(said(&h, "drop the presets again") && !said(&h, "1 preset"), "{:?}", h.painted_text());
    drop_files(&mut h, &[], true);
    drop_files(&mut h, &[dir.path("trip/a.png"), dir.path("trip/b.png")], false);
    assert_eq!(h.app.library_problem.as_ref().map(|p| p.pending_import.len()), Some(2));
    assert!(h.app.ui.dialog.is_none() && h.app.import.is_none(), "no review, no import into the temporary session");
    assert_eq!(photos(&h), 0);

    h.app.ui.toasts.clear();
    drop_files(&mut h, &[dir.path("warm.lcpreset")], false);
    let toast = h.app.ui.toast().map(|t| t.text.clone()).unwrap_or_default();
    assert!(toast.contains("drop the presets again"), "{toast}");
}

fn nested_folder(tag: &str) -> lcc_testkit::TempDir {
    let root = lcc_testkit::TempDir::new(&format!("lc-drop-import-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let sub = root.join("day 2");
    std::fs::create_dir_all(&sub).unwrap();

    for (file, shade) in [(root.join("a.png"), 90), (sub.join("b.png"), 200)] {
        let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[shade, 120, 160, 255]; 64] };
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
        std::fs::write(file, png).unwrap();
    }
    root
}

fn fs_app() -> Headless {
    let session = lcc_engine::Session::new().with_fs();
    let mut h = Headless::new(LccApp::new(session, Services { png: None, ..Default::default() }), [1200.0, 900.0], 1.0);
    h.settle(T);
    h
}

fn wait_for(h: &mut Headless, mut done: impl FnMut(&Headless) -> bool) -> bool {
    let t0 = std::time::Instant::now();
    while t0.elapsed() < T {
        h.step();
        if done(h) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

#[test]
fn a_dropped_folder_and_its_subfolders_are_scanned_into_the_review() {
    let dir = nested_folder("review");
    let mut h = fs_app();
    h.dropped.push(dir.to_path_buf());
    let opened = wait_for(&mut h, |h| matches!(h.app.ui.dialog, Some(crate::state::Dialog::Import { .. })));
    assert!(opened, "no import review after the drop: {:?}", h.app.ui.dialog);
    let Some(crate::state::Dialog::Import { opts }) = &h.app.ui.dialog else { panic!("no import review") };
    assert_eq!(opts.candidates.len(), 2, "both files, the subfolder's too");
    assert_eq!(opts.sources, vec![dir.to_string_lossy().to_string()]);
    // (the row stays while the review checks the files)
    assert!(wait_for(&mut h, |h| h.app.session.activity.list().is_empty()), "the activity row finished: {:?}", h.app.session.activity.list());

    let r = h.request("ui.dialog.confirm", serde_json::json!({}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(wait_for(&mut h, |h| h.app.import.is_none() && h.app.session.catalog.photos().count() == 2), "the import finished");
    assert!(h.app.session.activity.list().is_empty(), "no row left behind: {:?}", h.app.session.activity.list());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_dropped_folder_that_vanished_says_so_and_leaves_nothing_running() {
    let dir = nested_folder("gone").join("missing");
    let mut h = fs_app();
    h.dropped.push(dir);
    for _ in 0..30 {
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(wait_for(&mut h, |h| h.app.scan.is_none() && h.app.import.is_none()), "nothing stays running");
    assert!(h.app.session.activity.list().is_empty(), "no row left behind: {:?}", h.app.session.activity.list());

    let listed = matches!(&h.app.ui.dialog, Some(crate::state::Dialog::Import { opts })
        if opts.candidates.iter().all(|c| c.error.is_some()) && opts.checked.iter().all(|c| !c));
    assert!(listed || h.app.ui.toast().is_some(), "the failure is shown");
}

fn second_auto_import_listing(h: &mut Headless, dir: &Scratch) {
    write_png(&dir.path("watch/w.png"), 3);
    age(&dir.path("watch/w.png"));
    h.app.session.import_defaults.auto_folder = Some(dir.path("watch"));
    assert!(h.step_until(T, |h| h.app.tasks.is_running("Auto Import")), "the watched folder is listed");
    assert!(h.step_until(T, |h| !h.app.tasks.is_running("Auto Import")));
    assert_eq!(photos(h), 0);
    assert!(h.step_until(T, |h| h.app.tasks.is_running("Auto Import")), "and listed again");
}

fn apply_auto_import_listing(h: &mut Headless) {
    let ctx = h.view.ctx.clone();
    assert!(crate::tasks::wait_for(&mut h.app, &ctx, "Auto Import", T), "the listing ends");
}

#[test]
fn auto_import_waits_for_an_import_that_starts_during_its_listing() {
    let dir = Scratch::new("auto-race");
    let mut h = app(&dir);
    second_auto_import_listing(&mut h, &dir);
    h.app.import = Some(crate::import::ImportTask::new(vec![dir.path("trip")], json!({"mode": "add"}), 0, false));
    apply_auto_import_listing(&mut h);
    assert!(h.step_until(T, |h| photos(h) == 3), "the trip's two photos and the watched one arrive: {}", photos(&h));
    h.app.session.import_defaults.auto_folder = None;
}

#[test]
fn auto_import_tries_again_a_photo_whose_copy_was_partial_when_tried() {
    let dir = Scratch::new("auto-partial");
    let mut h = app(&dir);
    let full = {
        write_png(&dir.path("full.png"), 4);
        std::fs::read(dir.path("full.png")).unwrap()
    };
    std::fs::create_dir_all(dir.path("watch")).unwrap();
    std::fs::write(dir.path("watch/w.png"), &full[..full.len() / 2]).unwrap();
    age(&dir.path("watch/w.png"));
    h.app.session.import_defaults.auto_folder = Some(dir.path("watch"));
    let tried = |h: &Headless| h.app.session.auto_import_tried.keys().any(|k| k.ends_with("w.png"));
    assert!(h.step_until(T, |h| tried(h) && h.app.import.is_none()), "the partial file is tried");
    assert_eq!(photos(&h), 0, "and can't be read");
    std::fs::write(dir.path("watch/w.png"), &full).unwrap();
    age(&dir.path("watch/w.png"));
    assert!(h.step_until(T, |h| photos(h) == 1), "the finished copy arrives: {}", photos(&h));
    h.app.session.import_defaults.auto_folder = None;
}

#[test]
fn auto_import_that_cannot_start_leaves_its_files_for_the_next_scan() {
    let dir = Scratch::new("auto-nostart");
    let mut h = app(&dir);
    let path = dir.path("trip/a.png");
    h.app.session.auto_import_tried.insert(path.clone(), std::fs::metadata(&path).unwrap().len());
    h.app.import = Some(crate::import::ImportTask::new(vec![path.clone()], json!({"mode": "add", "preset": "gone"}), 0, false).auto());
    crate::import::tick(&mut h.app, &h.view.ctx.clone());
    assert!(h.app.import.is_none(), "the import didn't start");
    assert!(!h.app.session.auto_import_tried.contains_key(&path), "the file can be tried again");
}

#[test]
fn auto_import_waits_for_a_browse_that_starts_during_its_listing() {
    let dir = Scratch::new("auto-browse");
    let mut h = app(&dir);
    second_auto_import_listing(&mut h, &dir);
    let scan = crate::import::stall_scan_of(&mut h.app, true);
    apply_auto_import_listing(&mut h);
    assert!(h.app.import.is_none(), "no Auto Import for the browse to replace");
    drop(scan);
    assert!(h.step_until(T, |h| h.app.scan.is_none()), "the browse ends");
    assert!(h.step_until(T, |h| photos(h) == 1), "and the watched photo arrives: {}", photos(&h));
    h.app.session.import_defaults.auto_folder = None;
}

#[test]
fn auto_import_notes_a_watched_folder_it_cannot_read() {
    let dir = Scratch::new("auto-unreadable");
    let mut h = app(&dir);
    let watch = dir.path("watch");
    h.app.session.import_defaults.auto_folder = Some(watch.clone());
    assert!(h.step_until(T, |h| h.app.ui.auto_import_error.is_some()), "the missing folder is noted");
    let (folder, e) = h.app.ui.auto_import_error.clone().unwrap();
    assert_eq!(folder, watch);
    assert!(e.starts_with(&watch) && e.len() > watch.len() + 2, "the error says why: {e}");

    h.app.session.import_defaults.auto_folder = Some(dir.path("trip"));
    h.step();
    assert!(h.app.ui.auto_import_error.is_none(), "{:?}", h.app.ui.auto_import_error);
    h.app.session.import_defaults.auto_folder = Some(watch.clone());
    assert!(h.step_until(T, |h| h.app.ui.auto_import_error.is_some()), "back to the missing folder: noted again");
    write_png(&dir.path("watch/w.png"), 3);
    age(&dir.path("watch/w.png"));
    assert!(h.step_until(T, |h| h.app.ui.auto_import_error.is_none()), "readable again: the note goes");
    assert!(h.step_until(T, |h| photos(h) == 1), "and the photo arrives");
    h.app.session.import_defaults.auto_folder = None;
}

#[test]
fn enable_auto_import_keeps_the_folder_when_off_and_asks_for_one_when_unset() {
    let dir = Scratch::new("auto-toggle");
    let mut h = app(&dir);
    let checked = |h: &Headless| crate::menubar::checked(&h.app, "app.autoImportToggle");
    let toggle = |h: &mut Headless| {
        crate::menus::run_ui_command(&mut h.app, "app.autoImportToggle", &serde_json::json!({})).expect("a UI command").expect("runs");
    };
    assert_eq!(checked(&h), Some(false));

    toggle(&mut h);
    assert!(matches!(h.app.ui.dialog, Some(crate::state::Dialog::Settings { .. })));
    assert_eq!(h.app.ui.settings_section.as_deref(), Some("autoImport"));
    assert_eq!(checked(&h), Some(false));
    h.app.ui.dialog = None;

    std::fs::create_dir_all(dir.path("watch")).expect("watch folder");
    h.app.session.execute("library.autoImport", &serde_json::json!({"folder": dir.path("watch")})).expect("set");
    assert_eq!(checked(&h), Some(true));
    toggle(&mut h);
    assert_eq!(checked(&h), Some(false));
    assert_eq!(h.app.session.import_defaults.auto_folder, Some(dir.path("watch")), "the folder stays");
    let r = h.app.session.execute("library.autoImportScan", &serde_json::json!({})).expect("scan");
    assert!(r["folder"].is_null(), "no scanning while off: {r}");
    toggle(&mut h);
    assert_eq!(checked(&h), Some(true));
}

#[test]
fn old_auto_import_settings_still_watch() {
    let d: lcc_engine::import::ImportDefaults = serde_json::from_str(r#"{"autoFolder":"/x","autoCopy":true}"#).expect("loads");
    assert_eq!(d.auto_active_folder().map(String::as_str), Some("/x"));
    let off: lcc_engine::import::ImportDefaults = serde_json::from_str(r#"{"autoFolder":"/x","autoPaused":true}"#).expect("loads");
    assert!(off.auto_active_folder().is_none() && off.auto_folder.is_some());
}

#[test]
fn auto_import_scan_beaten_by_another_import_leaves_its_files_for_the_next_scan() {
    let dir = Scratch::new("auto-beaten");
    let mut h = app(&dir);
    let path = dir.path("watch/new.png");
    h.app.session.auto_import_tried.insert(path.clone(), 1);
    h.app.import = Some(crate::import::ImportTask::new(vec![], json!({"mode": "add"}), 0, false));
    crate::import::auto_import_take(&mut h.app, &json!({"import": {"paths": [path.clone()], "mode": "add"}}));
    assert!(!h.app.session.auto_import_tried.contains_key(&path), "the file can be tried again");
    assert!(!h.app.import.as_ref().unwrap().auto, "the other import is kept");
}

#[test]
fn cancelled_auto_import_leaves_its_unread_files_for_the_next_scan() {
    let dir = Scratch::new("auto-cancel");
    let mut h = app(&dir);
    let unread = dir.path("watch/never-read.png");
    h.app.session.auto_import_tried.insert(unread.clone(), 1);
    h.app.import = Some(crate::import::ImportTask::new(vec![unread.clone()], json!({"mode": "add"}), 0, false).auto());
    let ctx = h.view.ctx.clone();
    crate::import::tick(&mut h.app, &ctx);
    let id = h.app.import.as_ref().and_then(|t| t.guard.as_ref()).map(|g| g.id()).expect("the import started");
    h.app.session.activity.cancel(id).unwrap();
    assert!(h.step_until(T, |h| h.app.import.is_none()), "the import ends");
    assert!(!h.app.session.auto_import_tried.contains_key(&unread), "the file can be tried again");
}

/// A file the import skipped as still being copied in is released by the Auto Import that was handed it
/// (a later scan offers it again after the first, immediate retry), not marked tried for good.
#[test]
fn auto_import_offers_a_file_that_was_still_being_copied_again() {
    let dir = Scratch::new("auto-copying");
    let mut h = app(&dir);
    let part = dir.path("watch/w.png.part");
    write_png(&part, 3);
    h.app.session.auto_import_tried.insert(part.clone(), std::fs::metadata(&part).unwrap().len());
    h.app.import = Some(crate::import::ImportTask::new(vec![part.clone()], json!({"mode": "add"}), 0, false).auto());
    assert!(h.step_until(T, |h| h.app.import.is_none()), "the import ends");
    assert_eq!(photos(&h), 0, "a file being copied in is not imported");
    assert!(!h.app.session.auto_import_tried.contains_key(&part), "and is offered again");
    assert_eq!(h.app.session.auto_import_retries.attempts(&part), 1);
}

/// A library made on disk and closed again; its entry file is what Finder hands the app.
fn closed_library(dir: &Scratch, name: &str) -> std::path::PathBuf {
    let lib = std::path::PathBuf::from(dir.path(name));
    let mut s = lcc_engine::Session::new().with_fs();
    s.open_library(&lib, false).unwrap();
    s.close_library().unwrap();
    let entry = lcc_catalog::library::find_entry(&lib).expect("a library keeps its entry file");
    assert_eq!(entry.extension().and_then(|x| x.to_str()), Some(lcc_brand::CATALOG_EXT));
    entry
}

#[test]
fn a_catalog_entry_file_dropped_on_the_window_opens_that_library_and_imports_nothing() {
    let dir = Scratch::new("catalog-entry");
    let entry = closed_library(&dir, "Wedding LC");
    let mut h = app(&dir);
    assert!(h.app.session.library.is_none(), "no library is open yet");
    drop_files(&mut h, &[entry.to_string_lossy().to_string()], true);
    assert!(said(&h, "Open Catalog"), "the window says what a drop does: {:?}", h.painted_text());
    drop_files(&mut h, &[entry.to_string_lossy().to_string()], false);
    let open = h.app.session.library.as_ref().map(|l| l.dir.clone());
    assert_eq!(open.as_deref(), entry.parent(), "the dropped catalog is the open library: {:?}", h.app.ui.toasts);
    assert!(h.app.ui.dialog.is_none(), "no import review opens for a catalog file");
    assert_eq!(photos(&h), 0, "the catalog file is not imported as a photo");
}

#[test]
fn a_damaged_catalog_entry_file_is_reported_and_leaves_things_as_they_were() {
    let dir = Scratch::new("catalog-damaged");
    let mut h = app(&dir);
    let bad = dir.path(&format!("Broken.{}", lcc_brand::CATALOG_EXT));
    std::fs::write(&bad, "this is not a catalog").unwrap();
    drop_files(&mut h, &[bad], false);
    assert!(h.app.session.library.is_none(), "nothing was opened");
    assert!(h.app.ui.dialog.is_none(), "no import review opens for a catalog file");
    assert_eq!(photos(&h), 0);
    assert!(h.app.ui.toast().is_some(), "the person is told why it did not open");
}
