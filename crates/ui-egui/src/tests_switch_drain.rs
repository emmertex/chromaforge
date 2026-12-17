//! Opening another catalog while tasks run: the question first (Switch Anyway or Cancel), then the same wait as Quit
//! Anyway's behind one card, and the switch once the tasks have stopped; if one doesn't stop in time, nothing closes.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lcc_engine::activity::{Cancel, StopReason, TaskGuard};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, QuitPrompt, Services};

const T: Duration = Duration::from_secs(60);

/// An app with the catalog `first` open in `dir` (on disk), in a headless window.
fn app_in(dir: &Path) -> Headless {
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(dir.join("first"), false).unwrap();
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.step();
    h
}

fn temp(tag: &str) -> lcc_testkit::TempDir {
    let dir = lcc_testkit::TempDir::new(&format!("lc-ui-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn open_dir(h: &Headless) -> PathBuf {
    h.app.session.library.as_ref().map(|l| l.dir.clone()).expect("a catalog is open")
}

fn is(h: &Headless, dir: &Path, name: &str) -> bool {
    open_dir(h).file_name() == Some(std::ffi::OsStr::new(name)) && open_dir(h).parent() == Some(dir)
}

fn open(h: &mut Headless, path: &Path) -> Result<Value, String> {
    h.app.run("app.openLibrary", json!({"path": path.to_string_lossy()}))
}

fn click(h: &mut Headless, id: &str) {
    h.step();
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": id}), T)["ok"], true, "{id}");
    for _ in 0..4 {
        h.step();
    }
}

fn steps(h: &mut Headless, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

fn export(h: &Headless) -> TaskGuard {
    h.app.session.activity.start("export", "Exporting", Cancel::Yes)
}

fn text(h: &Headless) -> String {
    h.painted_text().join("\n")
}

/// AC-8: with nothing running the switch is made at once, as before: no question, no card, no wait.
#[test]
fn with_nothing_running_the_catalog_switches_at_once() {
    let dir = temp("switch-drain-idle");
    let mut h = app_in(&dir);
    let r = open(&mut h, &dir.join("second")).unwrap();
    assert!(r.get("asking").is_none(), "nothing to ask about: {r}");
    assert!(is(&h, &dir, "second"), "switched at once");
    assert!(h.app.quit_prompt.is_none() && h.app.task_drain.is_none());
    assert_eq!(h.app.session.activity.winding_down(), None);
}

/// AC-8b: the folder checks and the sidecar writer neither raise the question nor hold the switch up.
#[test]
fn the_folder_checks_and_the_sidecar_writer_raise_no_question() {
    let dir = temp("switch-drain-background");
    let mut h = app_in(&dir);
    let poll = h.app.session.activity.start("folderPoll", "Checking folders for new photos", Cancel::Yes);
    let watch = h.app.session.activity.start("folderWatch", "Watching folders for changes", Cancel::Yes);
    let sidecars = h.app.session.activity.start("sidecars", "Writing XMP sidecars", Cancel::MustFinish("test"));
    assert!(crate::panels::notices::switch_question(&h.app.session.activity).is_none());
    open(&mut h, &dir.join("second")).unwrap();
    assert!(is(&h, &dir, "second"), "switched at once");
    assert!(h.app.quit_prompt.is_none() && h.app.task_drain.is_none());
    drop((poll, watch, sidecars));
}

/// AC-1: a running task asks first, and Cancel leaves the catalog, the task and the window as they were. A second switch
/// while it asks is refused, and the first one held. New Catalog asks before it makes the folder, so Cancel leaves none
/// behind.
#[test]
fn a_running_task_asks_first_and_cancel_changes_nothing() {
    let dir = temp("switch-drain-cancel");
    let mut h = app_in(&dir);
    let g = export(&h);
    let r = open(&mut h, &dir.join("second")).unwrap();
    assert_eq!(r["asking"], true, "{r}");
    assert!(matches!(&h.app.quit_prompt, Some(QuitPrompt::Switch { text, .. }) if text.contains("Exporting")), "{:?}", h.app.quit_prompt);
    assert!(is(&h, &dir, "first"), "nothing closed while it asks");
    let again = open(&mut h, &dir.join("third")).unwrap_err();
    assert!(again.contains("answer the question"), "a second switch while it asks is refused: {again}");
    assert!(
        matches!(&h.app.quit_prompt, Some(QuitPrompt::Switch { then, .. }) if then.params["path"].as_str().is_some_and(|p| p.ends_with("second")))
    );
    h.step();
    assert!(text(&h).contains("Close this catalog while tasks are running?"), "{}", text(&h));
    click(&mut h, "button:switchCancel");
    assert!(h.app.quit_prompt.is_none() && h.app.task_drain.is_none());
    assert!(is(&h, &dir, "first"), "the catalog stays open");
    assert!(!g.is_cancelled(), "the task goes on");
    assert_eq!(h.app.session.activity.winding_down(), None);
    assert!(!dir.join("second").exists(), "nothing was made for the switch");
    // New Catalog: asked before the folder is made
    let r = h.app.run("app.newLibrary", json!({"path": dir.join("fresh").to_string_lossy()})).unwrap();
    assert_eq!(r["asking"], true, "{r}");
    click(&mut h, "button:switchCancel");
    assert!(!dir.join("fresh").exists(), "Cancel left no folder behind");
    drop(g);
}

/// AC-2, AC-3, AC-5: Switch Anyway stops the task (told it's a switch) and waits behind a card that names it; a
/// second switch neither restarts the wait nor asks again, input and control requests are refused, and once the
/// task has stopped the other catalog opens and the first is closed.
#[test]
fn switch_anyway_waits_for_the_tasks_and_then_switches() {
    let dir = temp("switch-drain-waits");
    let mut h = app_in(&dir);
    let g = export(&h);
    open(&mut h, &dir.join("second")).unwrap();
    click(&mut h, "button:switchAnyway");
    assert!(g.is_cancelled(), "Switch Anyway stopped the task");
    assert_eq!(g.stop_reason(), Some(StopReason::Switch), "told its catalog is closing");
    assert!(h.app.task_drain.as_ref().is_some_and(crate::TaskDrain::is_switch), "the wait began");
    assert_eq!(h.app.session.activity.winding_down(), Some(StopReason::Switch));
    assert!(is(&h, &dir, "first"), "nothing closed while the task stops");
    let card = text(&h);
    assert!(card.contains("Waiting for") && card.contains("Exporting"), "the card names the task:\n{card}");
    // a second switch: refused, the wait unchanged, no second question
    let started = h.app.task_drain.as_ref().map(|d| d.started);
    let again = open(&mut h, &dir.join("third")).unwrap_err();
    assert!(again.contains("switching catalogs"), "{again}");
    assert_eq!(h.app.task_drain.as_ref().map(|d| d.started), started, "the wait wasn't restarted");
    assert!(h.app.quit_prompt.is_none(), "no second question");
    // the window beneath takes nothing: the card owns the keyboard and the menu, a drop starts nothing
    assert_eq!(crate::keyboard::owner(&h.app, &h.view.ctx), crate::keyboard::Owner::Modal);
    let photo = dir.join("a.png");
    std::fs::write(&photo, b"not really a png").unwrap();
    h.app.drop_pending = vec![photo.to_string_lossy().to_string()];
    steps(&mut h, 2);
    assert!(h.app.ui.dialog.is_none(), "a drop opened nothing during the wait");
    // control requests get a refusal at once
    let r = h.request("engine.execute", json!({"command": "library.selectAll", "params": {}}), T);
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().is_some_and(|e| e.contains("switching catalogs")), "{r}");
    // the task stops: the switch is made
    drop(g);
    steps(&mut h, 3);
    assert!(h.app.task_drain.is_none(), "the wait is over");
    assert!(is(&h, &dir, "second"), "the other catalog is open");
    assert_eq!(h.app.session.activity.winding_down(), None, "work may start again, for the new catalog");
    assert!(!dir.join("third").exists(), "the refused second switch left nothing");
}

/// AC-4: the card shows a spinner only once the wait has lasted half a second, as Quit's does.
#[test]
fn the_spinner_joins_the_switch_card_at_half_a_second() {
    let dir = temp("switch-drain-spinner");
    let mut h = app_in(&dir);
    let g = export(&h);
    open(&mut h, &dir.join("second")).unwrap();
    click(&mut h, "button:switchAnyway");
    let shapes_at = |h: &mut Headless, elapsed: f64| {
        let now = h.view.ctx.input(|i| i.time);
        if let Some(d) = h.app.task_drain.as_mut() {
            d.started = now - elapsed;
            d.timeout = lcc_engine::activity::QUIT_DRAIN * 1_000_000_000;
        }
        steps(h, 2);
        h.view.shapes.len()
    };
    let before = shapes_at(&mut h, 0.3);
    let steady = shapes_at(&mut h, 0.3);
    let after = shapes_at(&mut h, 0.7);
    assert_eq!(before, steady, "the card alone draws the same each frame");
    assert!(after > before, "the spinner is drawn once the wait is noticeable ({before} shapes, then {after})");
    drop(g);
}

/// AC-6, AC-7: a task that doesn't stop before the timer leaves everything open: the catalog stays, a notice names
/// the task (and can be dismissed), nothing stays blocked, and work may start again. Trying again while it is still
/// stopping asks and waits again.
#[test]
fn a_task_that_does_not_stop_in_time_leaves_the_catalog_open() {
    let dir = temp("switch-drain-timeout");
    let mut h = app_in(&dir);
    let g = export(&h);
    open(&mut h, &dir.join("second")).unwrap();
    click(&mut h, "button:switchAnyway");
    if let Some(d) = h.app.task_drain.as_mut() {
        d.started = -1.0e9;
    }
    steps(&mut h, 2);
    assert!(h.app.task_drain.is_none(), "the timer ended the wait");
    assert!(is(&h, &dir, "first"), "the catalog stays open");
    assert!(!dir.join("second").exists(), "the other catalog wasn't made");
    assert!(h.app.notices.first().is_some_and(|n| n.contains("Exporting") && n.contains("Nothing was closed")), "{:?}", h.app.notices);
    assert_eq!(h.app.session.activity.winding_down(), None, "work may start again");
    click(&mut h, "button:noticeOk");
    assert!(h.app.notices.is_empty(), "the notice is dismissed");
    assert!(!crate::keyboard::answer_waiting(&h.app), "no input stays blocked");
    assert!(h.app.run("library.selectAll", json!({})).is_ok(), "the catalog is usable");
    // trying again while the task is still stopping asks, and waits for it, instead of closing the catalog under it
    let r = open(&mut h, &dir.join("second")).unwrap();
    assert_eq!(r["asking"], true, "{r}");
    let asked = r["tasks"].as_str().unwrap_or_default().to_string();
    assert!(asked.contains("Exporting") && asked.contains("still stopping"), "{asked}");
    click(&mut h, "button:switchAnyway");
    assert!(h.app.task_drain.is_some() && is(&h, &dir, "first"), "it waits for the task again");
    drop(g);
    steps(&mut h, 3);
    assert!(is(&h, &dir, "second"), "switched once it had stopped");
}

/// AC-8a: a task that can't be stopped is named in the question, and the switch waits until it has finished.
#[test]
fn a_task_that_cannot_be_stopped_is_named_and_waited_for() {
    let dir = temp("switch-drain-must");
    let mut h = app_in(&dir);
    let g = h.app.session.activity.start("move", "Moving photos", Cancel::MustFinish("moves files with the catalog"));
    let r = open(&mut h, &dir.join("second")).unwrap();
    let asked = r["tasks"].as_str().unwrap_or_default().to_string();
    assert!(asked.contains("Moving photos") && asked.contains("can't be stopped"), "{asked}");
    click(&mut h, "button:switchAnyway");
    assert!(h.app.task_drain.is_some(), "it waits for the task");
    assert!(is(&h, &dir, "first"));
    drop(g);
    steps(&mut h, 3);
    assert!(is(&h, &dir, "second"), "switched once it had finished");
}

/// A task that starts during the wait is stopped too, before the catalog closes: nothing slips into the one being left.
#[test]
fn a_task_started_during_the_wait_is_stopped_before_the_switch() {
    let dir = temp("switch-drain-late");
    let mut h = app_in(&dir);
    let g = export(&h);
    open(&mut h, &dir.join("second")).unwrap();
    click(&mut h, "button:switchAnyway");
    let late = h.app.session.activity.start("pluginJob", "Late", Cancel::Yes);
    // the wait ends with the first task (the late one's row is held here to see its stop)
    drop(g);
    let left = crate::panels::notices::switch_waits_for(&h.app.session.activity);
    assert!(left.iter().all(|t| t.id != late.id()), "not asked to stop yet, so not waited for");
    steps(&mut h, 3);
    assert_eq!(late.stop_reason(), Some(StopReason::Switch), "told its catalog is closing before it closed");
    assert!(is(&h, &dir, "second"));
}

/// AC-8c: Rename Catalog asks and waits the same way before it closes the catalog.
#[test]
fn rename_catalog_asks_and_waits_like_a_switch() {
    let dir = temp("switch-drain-rename");
    let mut h = app_in(&dir);
    let g = export(&h);
    let r = h.app.run("app.renameLibrary", json!({"name": "renamed"})).unwrap();
    assert_eq!(r["asking"], true, "{r}");
    assert!(is(&h, &dir, "first") && !dir.join("renamed").exists(), "nothing renamed while it asks");
    click(&mut h, "button:switchAnyway");
    assert!(h.app.task_drain.is_some() && is(&h, &dir, "first"), "it waits before closing the catalog");
    drop(g);
    steps(&mut h, 3);
    assert!(is(&h, &dir, "renamed"), "renamed once the task stopped");
}

/// AC-9: a switch whose catalog can't be opened after the wait keeps the one open before, and says why.
#[test]
fn a_switch_that_fails_after_the_wait_keeps_the_catalog_open() {
    let dir = temp("switch-drain-fails");
    let mut h = app_in(&dir);
    let g = export(&h);
    let target = dir.join("second");
    open(&mut h, &target).unwrap();
    click(&mut h, "button:switchAnyway");
    // meanwhile the target becomes something no catalog can be opened from
    std::fs::write(&target, b"a file, not a folder").unwrap();
    let shown = (h.app.ui.toasts.len(), h.app.notices.len());
    drop(g);
    steps(&mut h, 3);
    assert!(h.app.task_drain.is_none());
    assert!(is(&h, &dir, "first"), "the catalog open before stays open");
    assert!((h.app.ui.toasts.len(), h.app.notices.len()) != shown, "the failure is shown: {:?}", h.app.ui.toasts);
    assert_eq!(h.app.session.activity.winding_down(), None);
    assert!(h.app.session.activity.list().is_empty(), "no stopped task was started again");
}

/// The launch list over the catalog on show (⌘W): choosing another catalog while a task runs asks first, the list
/// stays up behind the question (Cancel leaves it there), and once the switch is made the list is gone.
#[test]
fn the_launch_list_stays_up_until_the_switch_is_made() {
    let dir = temp("switch-drain-list");
    let second = dir.join("second");
    {
        let mut s = lcc_engine::Session::new().with_fs();
        s.open_library(&second, false).unwrap();
        s.close_library().unwrap();
    }
    let mut h = app_in(&dir);
    h.app.ui.settings.recent_libraries = vec![second.to_string_lossy().into_owned(), dir.join("first").to_string_lossy().into_owned()];
    let g = export(&h);
    h.app.run("catalog.chooser", json!({})).unwrap();
    steps(&mut h, 4);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "libraryRecent:0"}), T)["ok"], true);
    steps(&mut h, 4);
    assert!(matches!(h.app.quit_prompt, Some(QuitPrompt::Switch { .. })), "it asks first: {:?}", h.app.quit_prompt);
    assert!(h.app.library_problem.is_some(), "the list stays behind the question");
    click(&mut h, "button:switchCancel");
    assert!(h.app.library_problem.is_some() && is(&h, &dir, "first"), "Cancel leaves the list and the catalog");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "libraryRecent:0"}), T)["ok"], true);
    steps(&mut h, 4);
    click(&mut h, "button:switchAnyway");
    drop(g);
    steps(&mut h, 4);
    assert!(is(&h, &dir, "second"), "the chosen catalog is open");
    assert!(h.app.library_problem.is_none(), "and the list is gone");
}

/// AC-9 from the launch list: a switch that fails after the wait reopens the catalog open before, and the list stays up
/// over it with the error and the row marked, as a failed open from the list does at once.
#[test]
fn a_launch_list_switch_that_fails_after_the_wait_keeps_the_list_and_says_why() {
    let dir = temp("switch-drain-list-fails");
    let second = dir.join("second");
    {
        let mut s = lcc_engine::Session::new().with_fs();
        s.open_library(&second, false).unwrap();
        s.close_library().unwrap();
    }
    let mut h = app_in(&dir);
    h.app.ui.settings.recent_libraries = vec![second.to_string_lossy().into_owned(), dir.join("first").to_string_lossy().into_owned()];
    let g = export(&h);
    h.app.run("catalog.chooser", json!({})).unwrap();
    steps(&mut h, 4);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "libraryRecent:0"}), T)["ok"], true);
    steps(&mut h, 4);
    click(&mut h, "button:switchAnyway");
    // meanwhile the chosen catalog becomes something no catalog can be opened from
    std::fs::remove_dir_all(&second).unwrap();
    std::fs::write(&second, b"a file, not a folder").unwrap();
    drop(g);
    steps(&mut h, 6);
    assert!(h.app.task_drain.is_none());
    assert!(is(&h, &dir, "first"), "the catalog open before is open again");
    let p = h.app.library_problem.as_ref().expect("the list stays up");
    assert!(!p.error.is_empty(), "the list says why");
    let row = p.chooser.as_ref().and_then(|c| c.libraries.iter().find(|l| l.path == second.to_string_lossy()));
    assert!(row.is_some_and(|l| l.unavailable.is_some()), "the chosen row is marked: {:?}", row.map(|l| &l.unavailable));
}

/// AC-8d: a restore replaces the open catalog, so it asks and waits the same way: Cancel leaves the catalog as it was,
/// Switch Anyway starts the restore once the task has stopped. Undo Last Restore asks too, and with nothing running goes
/// ahead at once.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_restore_asks_and_waits_like_a_switch() {
    let dir = temp("switch-drain-restore");
    let mut h = app_in(&dir);
    let first = open_dir(&h);
    let backup = h.app.run("catalog.backup", json!({})).unwrap()["backup"].as_str().unwrap().to_string();
    let start = json!({"backup": backup, "confirm": true});
    let g = export(&h);
    let r = h.app.run("catalog.restoreStart", start.clone()).unwrap();
    assert_eq!(r["asking"], true, "{r}");
    assert!(r["tasks"].as_str().is_some_and(|t| t.contains("Exporting")), "{r}");
    assert!(!h.app.session.restore_running() && is(&h, &dir, "first"), "nothing replaced while it asks");
    click(&mut h, "button:switchCancel");
    assert!(!h.app.session.restore_running() && !g.is_cancelled(), "Cancel leaves the catalog and the task");
    h.app.run("catalog.restoreStart", start).unwrap();
    click(&mut h, "button:switchAnyway");
    assert!(h.app.task_drain.is_some() && !h.app.session.restore_running(), "it waits before the restore starts");
    assert_eq!(g.stop_reason(), Some(StopReason::Switch));
    drop(g);
    for _ in 0..600 {
        h.step();
        if h.app.task_drain.is_none() && !h.app.session.restore_running() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(h.app.session.library.is_some(), "the catalog is open again after the restore");
    assert!(lcc_catalog::restore_apply::latest_restore(&first).ok().flatten().is_some(), "the restore was made once the task stopped");
    // Undo Last Restore asks while a task runs, and with nothing running goes ahead at once
    let g = export(&h);
    let r = h.app.run("catalog.restoreUndo", json!({})).unwrap();
    assert_eq!(r["asking"], true, "{r}");
    click(&mut h, "button:switchCancel");
    drop(g);
    let r = h.app.run("catalog.restoreUndo", json!({})).unwrap();
    assert!(r.get("asking").is_none(), "nothing running: undone at once: {r}");
    assert!(h.app.quit_prompt.is_none() && h.app.task_drain.is_none());
}

/// AC-1 and AC-8d from the restore window: while it asks, the window stays behind the question with the backup and
/// plan chosen, so Cancel leaves it as it was; Switch Anyway closes it. If the catalog changed during the wait (a task
/// committing as it stopped), the restore isn't the one that was shown: nothing is replaced, and the app says so.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_restore_window_stays_behind_the_question_and_a_changed_catalog_is_not_replaced() {
    use crate::catalog_ui::CatalogDialog;
    let dir = temp("switch-drain-restore-window");
    let mut h = app_in(&dir);
    let first = open_dir(&h);
    h.app.run("catalog.backup", json!({})).unwrap();
    h.app.run("dialog.restoreCatalog", json!({})).unwrap();
    assert!(matches!(h.app.catalog_ui.dialog, Some(CatalogDialog::RestoreCatalog(_))), "setup: the restore window");
    let g = export(&h);
    click(&mut h, "button:restoreConfirm");
    assert!(matches!(h.app.quit_prompt, Some(QuitPrompt::Switch { .. })), "it asks: {:?}", h.app.quit_prompt);
    assert!(matches!(h.app.catalog_ui.dialog, Some(CatalogDialog::RestoreCatalog(_))), "the window stays behind the question");
    let r = h.request("ui.key", json!({"key": "escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    steps(&mut h, 2);
    assert!(matches!(h.app.catalog_ui.dialog, Some(CatalogDialog::RestoreCatalog(_))), "Escape doesn't close the window behind the question");
    click(&mut h, "button:switchCancel");
    assert!(matches!(h.app.catalog_ui.dialog, Some(CatalogDialog::RestoreCatalog(_))), "Cancel leaves the window as it was");
    assert!(!h.app.session.restore_running());
    click(&mut h, "button:restoreConfirm");
    click(&mut h, "button:switchAnyway");
    assert!(h.app.catalog_ui.dialog.is_none(), "Switch Anyway closes the window");
    assert!(h.app.task_drain.is_some() && !h.app.session.restore_running(), "it waits first");
    // meanwhile the catalog changes, as when a stopping import commits its last batch
    let photo = dir.join("late.png");
    let img = lcc_raster::Rgba8 { width: 8, height: 8, data: vec![[40, 90, 200, 255]; 64] };
    std::fs::write(&photo, lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap()).unwrap();
    h.app.run("library.import", json!({"paths": [photo.to_string_lossy()]})).unwrap();
    let toasts = h.app.ui.toasts.len();
    drop(g);
    steps(&mut h, 4);
    assert!(h.app.task_drain.is_none() && !h.app.session.restore_running());
    assert!(is(&h, &dir, "first") && h.app.session.catalog.len() == 1, "the catalog stays open as it is");
    assert!(lcc_catalog::restore_apply::latest_restore(&first).ok().flatten().is_none(), "nothing was restored");
    assert!(h.app.ui.toasts.iter().skip(toasts).any(|t| t.text.contains("not the one that was shown")), "the app says why: {:?}", h.app.ui.toasts);
}
