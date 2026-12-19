//! Quit Anyway's wait: when the app's timer ends it with a task still running, the log names that task, once,
//! whether it can be stopped or not. The test sets the process's logger, hence a binary of its own.

use std::sync::Mutex;
use std::time::Duration;

use lcc_engine::activity::Cancel;
use lcc_ui_egui::headless::Headless;
use lcc_ui_egui::{LccApp, Services};
use serde_json::json;

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Capture;

impl log::Log for Capture {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, r: &log::Record) {
        if let Ok(mut lines) = LINES.lock() {
            lines.push(format!("{} {}", r.level(), r.args()));
        }
    }

    fn flush(&self) {}
}

/// What the app logged about quitting (the demo app may log other things).
fn quit_lines() -> Vec<String> {
    LINES.lock().map(|l| l.iter().filter(|x| x.contains("quit:")).cloned().collect()).unwrap_or_default()
}

#[test]
fn the_log_names_each_task_still_running_when_the_timer_ends_the_wait() {
    log::set_logger(&Capture).expect("this binary's only test sets the logger");
    log::set_max_level(log::LevelFilter::Warn);
    lcc_engine::scene_disk::use_build_dir();
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1200.0, 800.0], 1.0);
    h.settle(Duration::from_secs(120));
    // two tasks that ignore their cancel flag, one that must finish and one that may be cut off
    let _export = h.app.session.activity.start("export", "Exporting", Cancel::Yes);
    let _import = h.app.session.activity.start("import", "Importing", Cancel::Yes);
    let _move = h.app.session.activity.start("move", "Moving files", Cancel::MustFinish("test"));
    let _count = h.app.session.activity.start("cache", "Counting the cache", Cancel::Drop("test"));
    std::thread::sleep(Duration::from_millis(600));
    h.step();
    h.step();
    assert!(!lcc_ui_egui::panels::notices::may_close(&mut h.app), "the tasks ask first");
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": "button:quitAnyway"}), Duration::from_secs(10));
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    let drain = h.app.quit_drain.as_mut().expect("the tasks hold the wait");
    assert!(quit_lines().is_empty(), "nothing about quitting is logged while the wait goes on");
    // the app's timer, run out
    drain.started = -1.0e9;
    h.step();
    h.step();
    assert!(h.quit_requested() && h.app.quit_drain.is_none(), "the timer ended the wait");
    // the host answers the app's close with a close request, as a real window does
    h.host_close = true;
    h.step();
    h.step();
    assert!(h.app.quit_prompt.is_none(), "the tasks aren't asked about again");
    assert!(!h.window_commands.iter().any(|c| matches!(c, egui::ViewportCommand::CancelClose)), "and the window isn't kept open");
    let lines = LINES.lock().map(|l| l.clone()).unwrap_or_default();
    for label in ["Exporting", "Importing", "Moving files", "Counting the cache"] {
        let named = lines.iter().filter(|l| l.starts_with("WARN") && l.contains("quit:") && l.contains(label) && l.contains("still running"));
        assert_eq!(named.count(), 1, "the log names {label} once: {lines:?}");
    }
    assert!(quit_lines().iter().all(|l| !l.contains("still running") || l.contains("wait ended")), "they outlasted the wait: {lines:?}");
}
