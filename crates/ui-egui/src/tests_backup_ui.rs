//! Back Up and Quit: the backup is built beside the app, in the quit prompt, with a card that shows it and stops it; the
//! app quits once it is made.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, QuitPrompt, Services};

const T: Duration = Duration::from_secs(120);

fn click(h: &mut Headless, id: &str) {
    h.step();
    h.step();
    assert_eq!(h.request("ui.clickWidget", json!({"id": id}), T)["ok"], true, "{id}");
    for _ in 0..4 {
        h.step();
    }
}

/// An app on a library with a backup due on every exit and `megabytes` in its generative fills (the backup takes
/// time), its backups folder a folder of the test's.
fn app_with_backup_due(name: &str, megabytes: usize, backups: Option<&std::path::Path>) -> (lcc_testkit::TempDir, Headless) {
    let dir = lcc_testkit::TempDir::new(&format!("lcc-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(&dir, false).unwrap();
    let mut settings = lcc_catalog::library::CatalogSettings {
        backup: lcc_catalog::library::BackupSchedule::EveryExit,
        last_backup: None,
        ..session.catalog_settings()
    };
    if let Some(b) = backups {
        settings.backup_dir = Some(b.to_path_buf());
    }
    session.set_catalog_settings(&settings).unwrap();
    std::fs::create_dir_all(dir.join("genfill/3")).unwrap();
    for n in 0..megabytes / 8 {
        std::fs::write(dir.join(format!("genfill/3/{n}.lcpatch")), vec![n as u8 + 1; 8 << 20]).unwrap();
    }
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(T);
    (dir, h)
}

fn backups_in(root: &std::path::Path) -> Vec<String> {
    let mut v: Vec<String> =
        std::fs::read_dir(root).map(|rd| rd.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    v.sort();
    v
}

/// Back Up and Quit does not quit until the backup is made: the card is up while it is built, and the app quits after.
#[test]
fn back_up_and_quit_builds_the_backup_in_the_prompt_and_then_quits() {
    let (dir, mut h) = app_with_backup_due("bk24-quit", 48, None);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    click(&mut h, "button:quitBackUp");
    assert!(h.app.session.backup_running(), "started");
    assert!(!h.quit_requested(), "and the app has not quit: the backup is not made yet");
    let card = h.painted_text().join("\n");
    assert!(card.lines().any(|l| l == "Backing up the catalog"), "the card is up:\n{card}");
    assert!(card.contains("Stops the backup"), "{card}");
    assert!(h.step_until(T, |h| h.quit_requested()), "the app quits once it is made");
    assert!(!h.app.session.backup_running());
    assert_eq!(h.app.exit_backup, Some(false), "and the exit hook has nothing left to do");
    let made = backups_in(&dir.join("backups"));
    assert_eq!(made.len(), 1, "{made:?}");
    let folder = dir.join("backups").join(&made[0]);
    let manifest = lcc_catalog::manifest::read(&folder).unwrap().expect("a manifest");
    assert_eq!(manifest.reason, lcc_catalog::manifest::Reason::Exit);
    assert!(lcc_catalog::manifest::verify(&folder, &manifest).is_empty());
    let _ = h.app.session.close_library();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A script can watch the card: a screenshot asked for while the backup holds the frame is still worked on.
#[test]
fn a_screenshot_asked_for_during_a_backup_is_not_left_waiting() {
    let (dir, mut h) = app_with_backup_due("bk24-shot", 48, None);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    click(&mut h, "button:quitBackUp");
    let (reply, _rx) = std::sync::mpsc::channel();
    h.app.pending_screenshots.push(crate::PendingShot {
        token: 9,
        path: None,
        reply,
        headless: false,
        not_before: f64::MAX,
        deadline: f64::MAX,
        frames: 0,
        sent_at: None,
    });
    h.step();
    assert!(h.app.session.backup_running(), "the frame was held");
    assert!(h.app.pending_screenshots.first().is_some_and(|s| s.frames > 0), "the request was looked at");
    h.app.pending_screenshots.clear();
    assert!(h.step_until(T, |h| h.quit_requested()));
    let _ = h.app.session.close_library();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Cancel on the card stops the backup, leaves nothing, and asks again: the app stays open.
#[test]
fn cancelling_the_backup_in_the_prompt_leaves_nothing_and_asks_again() {
    let (dir, mut h) = app_with_backup_due("bk24-cancel", 8, None);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    // (held at its start: the backup is certainly still being made when Cancel is clicked)
    h.app.session.hold_backup_start(true);
    click(&mut h, "button:quitBackUp");
    assert!(h.app.session.backup_running());
    click(&mut h, "button:backupCancel");
    assert!(h.step_until(T, |h| !h.app.session.backup_running()), "it stops");
    h.step();
    h.step();
    assert!(!h.quit_requested(), "the app did not quit");
    assert!(matches!(h.app.quit_prompt, Some(QuitPrompt::Backup(_))), "asked again: {:?}", h.app.quit_prompt);
    assert_eq!(backups_in(&dir.join("backups")), Vec::<String>::new(), "nothing published, nothing hidden");
    assert_eq!(h.app.exit_backup, None);
    let _ = h.app.session.close_library();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A backup that cannot be made says why and offers Try Again, Quit Anyway or Cancel; Quit Anyway quits without one.
#[test]
fn a_backup_that_fails_in_the_prompt_says_why_and_quit_anyway_quits() {
    let scratch = lcc_testkit::TempDir::new("lcc-bk24-fail-root");
    let not_a_folder = scratch.join("a-file");
    std::fs::write(&not_a_folder, b"x").unwrap();
    let (dir, mut h) = app_with_backup_due("bk24-fail", 0, Some(&not_a_folder));
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    click(&mut h, "button:quitBackUp");
    assert!(!h.app.session.backup_running(), "it could not start");
    h.step();
    h.step();
    assert!(matches!(h.app.quit_prompt, Some(QuitPrompt::BackupFailed(_))), "{:?}", h.app.quit_prompt);
    let text = h.painted_text().join("\n");
    assert!(text.lines().any(|l| l == "The backup failed"), "{text}");
    assert!(text.contains("The backup could not be made:"), "{text}");
    assert!(!h.quit_requested());
    // Cancel: the app stays open
    click(&mut h, "button:quitCancel");
    assert!(h.app.quit_prompt.is_none() && !h.quit_requested());
    // asked again by the next quit; Quit Anyway goes
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    click(&mut h, "button:quitBackUp");
    h.step();
    h.step();
    click(&mut h, "button:quitBackupAnyway");
    assert!(h.quit_requested(), "Quit Anyway quits without a backup");
    assert_eq!(h.app.exit_backup, Some(false));
    let _ = h.app.session.close_library();
    let _ = std::fs::remove_dir_all(&dir);
}

/// While the backup is built the frame's logic waits: a command that would change the library is refused and the card
/// is not drawn over a library that moves.
#[test]
fn the_frame_logic_waits_while_the_backup_is_built() {
    let (dir, mut h) = app_with_backup_due("bk24-hold", 8, None);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    h.step();
    h.app.session.hold_backup_start(true);
    click(&mut h, "button:quitBackUp");
    assert!(h.app.session.backup_running());
    let refused = h.app.run("catalog.optimize", json!({})).unwrap_err();
    assert!(refused.contains("backup of the catalog is being made"), "{refused}");
    click(&mut h, "button:backupCancel");
    assert!(h.step_until(T, |h| !h.app.session.backup_running()));
    let _ = h.app.session.close_library();
    let _ = std::fs::remove_dir_all(&dir);
}

/// An answer about the backup is for the quit it was given to: after that quit is called off, the next one asks again.
#[test]
fn calling_a_quit_off_forgets_what_it_answered_about_the_backup() {
    let (dir, mut h) = app_with_backup_due("bk24-called-off", 1, None);
    // Skip This Time, then unsaved changes hold the window open and the user cancels
    h.app.exit_backup = Some(false);
    h.app.quit_prompt = Some(crate::QuitPrompt::Unsaved("2 changes couldn't be written".to_string()));
    h.step();
    click(&mut h, "button:quitCancel");
    assert_eq!(h.app.exit_backup, None);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    assert!(matches!(h.app.quit_prompt, Some(crate::QuitPrompt::Backup(_))), "asked again: {:?}", h.app.quit_prompt);
    let _ = h.app.session.close_library();
    let _ = std::fs::remove_dir_all(&dir);
}

/// While the card is up the quit is under way: a system quit keeps waiting for it, another close asks nothing, and
/// catalogs can't be switched under it.
#[test]
fn a_quit_under_way_is_not_answered_again_while_the_backup_is_built() {
    let (dir, mut h) = app_with_backup_due("bk24-system-quit", 8, None);
    let ctx = egui::Context::default();
    assert_eq!(crate::panels::notices::system_quit(&mut h.app, &ctx, true), crate::panels::notices::SystemQuit::Wait);
    h.step();
    h.app.session.hold_backup_start(true);
    click(&mut h, "button:quitBackUp");
    assert!(h.app.session.backup_running());
    assert_eq!(crate::panels::notices::system_quit(&mut h.app, &ctx, false), crate::panels::notices::SystemQuit::Wait);
    assert!(!crate::panels::notices::may_close(&mut h.app));
    assert!(h.app.quit_prompt.is_none(), "no second question behind the card: {:?}", h.app.quit_prompt);
    assert!(crate::panels::settings::can_switch_library(&h.app).is_err());
    h.app.session.hold_backup_start(false);
    assert!(h.step_until(T, |h| !h.app.session.backup_running()));
    let _ = h.app.session.close_library();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_a_backup_left_out_of_the_caches_is_said_once_for_each_cause() {
    use lcc_catalog::manifest::CachesLeftOut;
    let said = |no_room, failed| crate::backup_ui::left_out_messages(CachesLeftOut { no_room, failed }).len();
    assert_eq!((said(false, 0), said(true, 0), said(false, 1), said(true, 1)), (0, 1, 1, 2));
    // (a count is not said: one unlistable folder may be thousands of files)
    assert_eq!(said(false, 1), said(false, 5_000));
}

/// A backup that lacks files behind a link says which.
#[test]
fn files_left_behind_a_link_are_named() {
    assert_eq!(crate::backup_ui::linked_message(&[]), None);
    let said = crate::backup_ui::linked_message(&["genfill".to_string(), "Interop/lightroom-index.json".to_string()]).unwrap();
    assert!(said.contains("genfill, Interop/lightroom-index.json"), "{said}");
}
