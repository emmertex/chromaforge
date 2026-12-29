//! Write Pending Metadata When Quitting (issue #2258): the app asks before it quits while metadata waits to be written
//! into image files, and quits once it is written, or without. Procedural files in temp directories only.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::QuitPrompt;
use crate::headless::Headless;
use crate::panels::notices::may_close;
use crate::tests_embedded_ui::{app, click, id_of, jpeg, offers, retitled, says};

const T: Duration = Duration::from_secs(60);
const WRITE: &str = "button:quitMetadataWrite";
const SKIP: &str = "button:quitMetadataSkip";
const CANCEL: &str = "button:quitCancel";

/// An app that writes pending metadata when quitting, with one photo (`a.jpg`) whose title waits to be written.
fn waiting(tag: &str) -> (lcc_testkit::TempDir, PathBuf, Headless) {
    let (dir, file, mut h) = retitled(tag);
    h.app.session.execute("library.toggleWriteMetadataOnClose", &json!({})).unwrap();
    assert!(h.step_until(T, |h| !h.app.session.embedded_wants_pump()));
    assert_eq!(h.app.session.embedded_pending(), (1, 1));
    (dir, file, h)
}

/// Asks to quit, which must ask first, and draws the question.
fn quit(h: &mut Headless) {
    assert!(!may_close(&mut h.app), "it asks first");
    h.step();
    h.step();
    assert!(prompt(h).contains("not yet written into their image files"), "{:?}", h.app.quit_prompt);
}

/// What the question about the metadata says; empty when it is not up.
fn prompt(h: &Headless) -> String {
    match &h.app.quit_prompt {
        Some(QuitPrompt::Metadata(text)) => text.clone(),
        _ => String::new(),
    }
}

#[test]
fn the_option_off_asks_nothing() {
    let (_dir, file, mut h) = retitled("quit-off");
    let before = std::fs::read(&file).unwrap();
    assert_eq!(h.app.session.embedded_pending(), (1, 1), "a change waits all the same");
    assert!(may_close(&mut h.app));
    assert!(h.app.quit_prompt.is_none());
    assert_eq!(std::fs::read(&file).unwrap(), before);
}

#[test]
fn nothing_waiting_asks_nothing() {
    let (_dir, _file, mut h) = waiting("quit-none");
    h.app.session.execute("edit.undo", &json!({})).unwrap();
    assert_eq!(h.app.session.embedded_pending(), (0, 0), "the change was taken back");
    assert!(may_close(&mut h.app));
}

#[test]
fn pending_changes_ask_before_quitting() {
    let (_dir, file, mut h) = waiting("quit-asks");
    let before = std::fs::read(&file).unwrap();
    quit(&mut h);
    for key in [WRITE, SKIP, CANCEL] {
        assert!(offers(&h, key), "{key}");
    }
    let text = h.painted_text().join("\n");
    assert!(text.contains("Photos waiting: 1"), "{text}");
    let said = prompt(&h);
    assert!(said.contains(lcc_brand::DISPLAY_NAME), "{said}");
    assert_eq!(h.request("ui.inspect", json!({}), T)["result"]["quitPrompt"], json!(said));
    assert!(!h.quit_requested());
    assert_eq!(std::fs::read(&file).unwrap(), before, "nothing is written before the answer");
}

#[test]
fn write_and_quit_writes_then_quits() {
    let (_dir, file, mut h) = waiting("quit-write");
    quit(&mut h);
    click(&mut h, WRITE);
    assert!(h.step_until(T, |h| h.quit_requested()), "{:?}", h.app.quit_prompt);
    assert!(says(&file, "After") && !says(&file, "Before"));
    assert_eq!(h.app.session.embedded_pending(), (0, 0));
    assert!(h.app.quit_prompt.is_none() && h.app.catalog_ui.dialog.is_none());
}

#[test]
fn quit_without_writing_leaves_the_file_and_the_queue() {
    let (_dir, file, mut h) = waiting("quit-skip");
    let before = std::fs::read(&file).unwrap();
    quit(&mut h);
    click(&mut h, SKIP);
    assert!(h.step_until(T, |h| h.quit_requested()));
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(h.app.session.embedded_pending(), (1, 1), "it goes on waiting");
}

#[test]
fn cancel_keeps_the_app_open_and_a_later_quit_asks_again() {
    let (_dir, file, mut h) = waiting("quit-cancel");
    let before = std::fs::read(&file).unwrap();
    quit(&mut h);
    click(&mut h, CANCEL);
    h.settle(T);
    assert!(h.app.quit_prompt.is_none() && !h.quit_requested());
    assert_eq!(std::fs::read(&file).unwrap(), before);
    quit(&mut h);
}

/// An answer is for the quit it was given to: when that quit is called off at a later question, the next one asks again.
#[test]
fn an_answer_does_not_stand_for_the_next_quit() {
    let (_dir, _file, mut h) = waiting("quit-later");
    quit(&mut h);
    click(&mut h, SKIP);
    assert!(may_close(&mut h.app), "this quit does not ask twice");
    h.app.quit_prompt = Some(QuitPrompt::Unsaved("2 changes couldn't be written".into()));
    h.step();
    h.step();
    click(&mut h, CANCEL);
    assert!(h.app.quit_prompt.is_none());
    quit(&mut h);
}

/// A file that can't be written keeps its reason and does not wait any more: it holds up neither this quit nor the next.
#[test]
fn a_refused_file_does_not_ask_again() {
    let (_dir, file, mut h) = waiting("quit-refused");
    let bytes = [std::fs::read(&file).unwrap().as_slice(), b"a second picture".as_slice()].concat();
    std::fs::write(&file, &bytes).unwrap();
    quit(&mut h);
    click(&mut h, WRITE);
    assert!(h.step_until(T, |h| h.quit_requested()), "{:?}", h.app.quit_prompt);
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    let status = h.app.session.execute("photo.embeddedMetadataStatus", &json!({"scope": "all"})).unwrap();
    assert_eq!((&status["pending"], &status["photos"][0]["problem"]), (&json!(0), &json!("trailingData")), "{status}");
    crate::panels::notices::quit_called_off(&mut h.app);
    assert!(may_close(&mut h.app), "the next quit has nothing to ask");
}

/// A file that is not there now is said, and the app stays until the user has decided; its change goes on waiting.
#[test]
fn a_file_that_could_not_be_written_can_be_tried_again() {
    let (_dir, file, mut h) = waiting("quit-gone");
    let bytes = std::fs::read(&file).unwrap();
    std::fs::remove_file(&file).unwrap();
    quit(&mut h);
    click(&mut h, WRITE);
    assert!(h.step_until(T, |h| offers(h, "button:quitRetry")), "{:?}", h.app.quit_prompt);
    assert!(prompt(&h).contains("could not be written"), "{:?}", h.app.quit_prompt);
    h.settle(T);
    assert!(!h.quit_requested() && offers(&h, "button:quitAnyway") && offers(&h, CANCEL), "it waits for the answer");
    assert_eq!(h.app.session.embedded_pending().0, 1);
    std::fs::write(&file, &bytes).unwrap();
    click(&mut h, "button:quitRetry");
    assert!(h.step_until(T, |h| h.quit_requested()), "{:?}", h.app.quit_prompt);
    assert!(says(&file, "After"));
}

/// An app that writes pending metadata when quitting, with two photos whose titles wait to be written: `a.jpg`, and `b.jpg`
/// whose file is known to be gone. Also the bytes of both files.
fn one_gone(tag: &str) -> (lcc_testkit::TempDir, Headless, [Vec<u8>; 2]) {
    let (dir, mut h) = app(tag, |dir| {
        jpeg(&dir.join("a.jpg"), "First");
        jpeg(&dir.join("b.jpg"), "Second");
    });
    let files = ["a.jpg", "b.jpg"].map(|name| std::fs::read(dir.join(name)).unwrap());
    let ids = [id_of(&h, "a.jpg"), id_of(&h, "b.jpg")];
    std::fs::remove_file(dir.join("b.jpg")).unwrap();
    only_gone(&mut h, "b.jpg");
    h.app.session.execute("photo.checkEmbeddedMetadata", &json!({"scope": "all"})).unwrap();
    h.app.session.execute("photo.setMeta", &json!({"ids": ids, "title": "After"})).unwrap();
    h.app.session.execute("library.toggleWriteMetadataOnClose", &json!({})).unwrap();
    until_pending(&mut h, (2, 1));
    (dir, h, files)
}

/// What is known of the files from here on, whatever the disk says: `name` is gone, and every other one is there.
fn only_gone(h: &mut Headless, name: &'static str) {
    h.app.session.media.availability.set_probe(Arc::new(move |path: &str| !path.ends_with(name)));
}

/// Runs frames until that many photos wait, and that many of them can be tried.
fn until_pending(h: &mut Headless, pending: (usize, usize)) {
    let began = Instant::now();
    while h.app.session.embedded_pending() != pending {
        assert!(began.elapsed() < T, "{:?}, not {pending:?}", h.app.session.embedded_pending());
        h.step();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Clicks `key`, which writes, and runs frames until the app quits or says that a file could not be written. Returns
/// whether it quits.
fn write_quits(h: &mut Headless, key: &str) -> bool {
    click(h, key);
    assert!(h.step_until(T, |h| h.quit_requested() || prompt(h).contains("could not be written")), "{:?}", h.app.quit_prompt);
    h.quit_requested()
}

/// A file that was known to be gone when the app asked is back and gets written: it does not stand in for another one that
/// could not be, which is said all the same, and again when Try Again does not write it either.
#[test]
fn a_file_that_came_back_does_not_hide_one_that_failed() {
    let (dir, mut h, [first, second]) = one_gone("quit-back");
    let (a, b) = (dir.join("a.jpg"), dir.join("b.jpg"));
    quit(&mut h);
    std::fs::write(&b, second).unwrap();
    std::fs::remove_file(&a).unwrap();
    assert!(!write_quits(&mut h, WRITE), "a.jpg could not be written");
    assert!(says(&b, "After"));
    // (by now it is known that `a.jpg` is gone)
    only_gone(&mut h, "a.jpg");
    until_pending(&mut h, (1, 0));
    assert!(!write_quits(&mut h, "button:quitRetry"), "nor could it be this time");
    h.settle(T);
    assert!(!h.quit_requested() && offers(&h, "button:quitRetry"), "it waits for the answer");
    std::fs::write(&a, first).unwrap();
    assert!(write_quits(&mut h, "button:quitRetry"), "{:?}", h.app.quit_prompt);
    assert!(says(&a, "After"));
}

/// The same when it is known that the other file is gone before the write has even tried it.
#[test]
fn a_file_found_gone_since_the_question_is_said() {
    let (dir, mut h, [_, second]) = one_gone("quit-found-gone");
    let (a, b) = (dir.join("a.jpg"), dir.join("b.jpg"));
    quit(&mut h);
    std::fs::write(&b, second).unwrap();
    std::fs::remove_file(&a).unwrap();
    only_gone(&mut h, "a.jpg");
    let path = h.app.session.catalog.photos().find(|p| p.file_name == "a.jpg").and_then(|p| match &p.source {
        lcc_catalog::Source::File { path } => Some(path.clone()),
        _ => None,
    });
    let path = path.unwrap();
    assert!(h.step_until(T, |h| h.app.session.media.availability.is_offline(&path)));
    assert!(!write_quits(&mut h, WRITE), "a.jpg could not be written");
    assert!(says(&b, "After"));
    assert_eq!(h.app.session.embedded_pending(), (1, 0));
}

/// A photo whose file was known to be gone all along holds nothing up, and goes on waiting.
#[test]
fn a_file_known_to_be_gone_does_not_hold_up_the_quit() {
    let (dir, mut h, _) = one_gone("quit-still-gone");
    quit(&mut h);
    assert!(h.painted_text().join("\n").contains("Photos waiting: 1"), "only the one that can be written is asked about");
    assert!(write_quits(&mut h, WRITE), "{:?}", h.app.quit_prompt);
    assert!(says(&dir.join("a.jpg"), "After") && !dir.join("b.jpg").exists());
    assert_eq!(h.app.session.embedded_pending(), (1, 0));
}

#[test]
fn a_second_quit_request_while_writing_is_not_a_tasks_question() {
    let (_dir, file, mut h) = waiting("quit-twice");
    quit(&mut h);
    // (a drag holds the write back)
    h.app.session.begin_interaction("Exposure").unwrap();
    click(&mut h, WRITE);
    h.step();
    assert!(h.app.session.embedded_job_running() && offers(&h, SKIP) && !offers(&h, WRITE));
    for _ in 0..2 {
        assert!(!may_close(&mut h.app));
        h.step();
        assert!(prompt(&h).contains("Writing metadata into image files"), "{:?}", h.app.quit_prompt);
    }
    h.app.session.end_interaction().unwrap();
    assert!(h.step_until(T, |h| h.quit_requested()), "{:?}", h.app.quit_prompt);
    assert!(says(&file, "After"));
}

#[test]
fn the_write_can_be_given_up_while_it_runs() {
    let (_dir, file, mut h) = waiting("quit-give-up");
    let before = std::fs::read(&file).unwrap();
    quit(&mut h);
    h.app.session.begin_interaction("Exposure").unwrap();
    click(&mut h, WRITE);
    h.step();
    assert!(h.app.session.embedded_job_running());
    click(&mut h, SKIP);
    assert!(h.step_until(T, |h| h.quit_requested()), "{:?}", h.app.quit_prompt);
    assert!(!h.app.session.embedded_job_running(), "nothing is written behind the closing window");
    h.app.session.end_interaction().unwrap();
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(h.app.session.embedded_pending(), (1, 1));
}

/// A drive that stops answering holds up the write, not the app: the card goes on being drawn, and its keys work.
#[test]
fn a_write_that_hangs_can_be_given_up() {
    use lcc_engine::embedded_sync::Stage;
    let (dir, file, mut h) = waiting("quit-hangs");
    let before = std::fs::read(&file).unwrap();
    quit(&mut h);
    h.app.session.hold_embedded_work(Some(Stage::Write));
    click(&mut h, WRITE);
    assert!(h.step_until(T, |h| h.app.session.embedded_work_held() == 1), "{:?}", h.app.quit_prompt);
    (0..3).for_each(|_| h.step());
    assert!(prompt(&h).contains("Writing metadata into image files") && offers(&h, SKIP) && offers(&h, CANCEL), "{:?}", h.app.quit_prompt);
    assert!(h.painted_text().join("\n").contains("0 / 1"));
    click(&mut h, SKIP);
    assert!(h.step_until(T, |h| h.quit_requested()), "{:?}", h.app.quit_prompt);
    assert!(!h.app.session.embedded_job_running());
    // the drive answers: nothing is written behind the closing window, and the new file is taken away
    h.app.session.hold_embedded_work(None);
    let files = || std::fs::read_dir(dir.path()).unwrap().count();
    let began = Instant::now();
    while files() != 1 {
        assert!(began.elapsed() < T, "{} files", files());
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(std::fs::read(&file).unwrap(), before);
    assert_eq!(h.app.session.embedded_pending(), (1, 1));
}

/// Cancel while it writes calls off the quit, not the write that was asked for.
#[test]
fn cancel_while_writing_keeps_the_app_open_and_the_write_going() {
    let (_dir, file, mut h) = waiting("quit-stay");
    quit(&mut h);
    h.app.session.begin_interaction("Exposure").unwrap();
    click(&mut h, WRITE);
    h.step();
    click(&mut h, CANCEL);
    assert!(h.app.quit_prompt.is_none() && h.app.session.embedded_job_running());
    h.app.session.end_interaction().unwrap();
    assert!(h.step_until(T, |h| !h.app.session.embedded_job_running()));
    h.settle(T);
    assert!(says(&file, "After"));
    assert!(!h.quit_requested() && h.app.catalog_ui.dialog.is_none());
}
