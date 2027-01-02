//! The window that asks what the names of colour labels in a Lightroom catalog stand for, before anything is imported.

use std::path::{Path, PathBuf};
use std::time::Duration;

use lcc_catalog::ColorLabel::{self, Green, Purple, Red, Yellow};
use lcc_catalog::fault::{self, Action};
use lcc_engine::cmd::manage::LabelSet;
use lcc_engine::import_question::ImportQuestion;
use lcc_engine::lightroom_import::IMPORT;
use lcc_engine::lightroom_import::test_support::refuse_image;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Dialog;
use crate::tests_lightroom_streamed::fixture;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(60);

struct Lib {
    root: lcc_testkit::TempDir,
    h: Headless,
}

fn lib(tag: &str) -> Lib {
    let root = lcc_testkit::TempDir::new(&format!("lcc-ui-lrreview-{tag}"));
    let mut session = lcc_engine::Session::new().with_fs();
    session.open_library(root.join("lib"), false).unwrap();
    let png = |img: &lcc_raster::Rgba8| {
        lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(img), &lcc_codecs::EncodeMeta::default()).unwrap_or_default()
    };
    let services = Services {
        png: Some(Box::new(png)),
        write: Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string()))),
        ..Default::default()
    };
    let mut h = Headless::new(LccApp::new(session, services), [1200.0, 800.0], 1.0);
    h.settle(T);
    Lib { root, h }
}

/// A Lightroom catalog with a photo for each of `labels`.
fn labelled(l: &Lib, name: &str, labels: &[&str]) -> PathBuf {
    fixture::catalog_with(&l.root, name, labels.len() as i64, |t| fixture::label_photos(t, labels))
}

fn shot(h: &mut Headless, name: &str) {
    if let Some(p) = lcc_brand::env_os("TEST_SHOTS") {
        h.step();
        let at = Path::new(&p).join(format!("{name}.png"));
        let r = h.request("ui.screenshot", json!({"path": at.to_string_lossy(), "headless": true}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
}

/// Import `path` into the open library as the menu does.
fn import(h: &mut Headless, path: &Path) {
    h.app.run("file.importLightroom", json!({"path": path.to_string_lossy(), "into": "open", "reviewLabels": true})).unwrap();
}

fn asks(h: &Headless) -> bool {
    matches!(&h.app.ui.dialog, Some(Dialog::LightroomQuestion { question, .. }) if matches!(**question, ImportQuestion::Labels { .. }))
}

#[track_caller]
fn asked(h: &mut Headless) {
    assert!(h.step_until(T, asks), "no question: {:?}, {:?}", h.app.ui.dialog, h.app.lightroom_last);
    h.step();
    h.step();
}

#[track_caller]
fn click(h: &mut Headless, id: &str) {
    h.step();
    h.step();
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

/// Choose `color` for the name at `place` of the question.
#[track_caller]
fn choose(h: &mut Headless, place: usize, color: &str) {
    click(h, &format!("combo:lightroomLabel-{place}"));
    click(h, &format!("pick:lightroomLabel-{color}"));
}

#[track_caller]
fn ends(h: &mut Headless) -> Value {
    assert!(h.step_until(T, |h| h.app.lightroom.is_none()), "{:?}", h.app.run(IMPORT, json!({})));
    h.step();
    h.app.lightroom_last.clone().unwrap_or_default()
}

fn labels(h: &Headless) -> Vec<Option<ColorLabel>> {
    let mut all: Vec<_> = h.app.session.catalog.photos().map(|p| (p.file_name.clone(), p.label)).collect();
    all.sort();
    all.into_iter().map(|(_, l)| l).collect()
}

fn names(h: &Headless) -> [Option<String>; 5] {
    ColorLabel::ALL.map(|l| h.app.session.catalog.custom_label_name(l).map(str::to_string))
}

fn said(h: &Headless) -> String {
    h.app.ui.toast().map(|t| t.text.to_string()).unwrap_or_default()
}

fn open_dir(h: &Headless) -> PathBuf {
    h.app.session.library.as_ref().map(|l| l.dir.clone()).unwrap()
}

#[test]
fn a_name_gets_the_color_chosen_in_the_window_and_one_that_matched_can_be_changed() {
    let mut l = lib("choose");
    let lr = labelled(&l, "Trip", &["Keeper", "Keeper", "Later", "Red", "Nope"]);
    import(&mut l.h, &lr);
    asked(&mut l.h);
    let text = l.h.painted_text().join("\n");
    for words in ["Review Before Import", "Keeper", "Later", "Nope", "Choose how to use those labels"] {
        assert!(text.contains(words), "{words}: {text}");
    }
    assert!(labels(&l.h).is_empty(), "nothing is imported before the answer");
    // (most used first, then by name; the ones that matched are after them in the window)
    choose(&mut l.h, 0, "green");
    choose(&mut l.h, 1, "yellow");
    let red = 3;
    choose(&mut l.h, red, "purple");
    shot(&mut l.h, "label-review");
    click(&mut l.h, "button:dialogOk");
    let report = ends(&mut l.h);
    assert_eq!(report["status"], "complete", "{report}");
    assert_eq!(labels(&l.h), [Some(Green), Some(Green), Some(Yellow), Some(Purple), None]);
    let told = std::fs::read_to_string(report["exceptionsFile"].as_str().unwrap()).unwrap();
    assert!(told.contains("Nope") && !told.contains("Keeper"), "what stays without a label is told: {told}");
}

#[test]
fn nothing_is_asked_when_every_name_is_known() {
    let mut l = lib("known");
    let lr = labelled(&l, "Trip", &["Red", "Grün", ""]);
    import(&mut l.h, &lr);
    let seen = std::cell::Cell::new(false);
    let ended = l.h.step_until(T, |h| {
        seen.set(seen.get() || asks(h));
        h.app.lightroom.is_none()
    });
    assert!(ended && !seen.get());
    assert_eq!(labels(&l.h), [Some(Red), Some(Green), None]);
}

#[test]
fn cancel_imports_nothing() {
    let mut l = lib("cancel");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    import(&mut l.h, &lr);
    asked(&mut l.h);
    click(&mut l.h, "button:dialogCancel");
    let last = ends(&mut l.h);
    assert_eq!(last["cancelled"], true, "{last}");
    assert!(labels(&l.h).is_empty() && l.h.app.session.unfinished_imports().is_empty());
}

#[test]
fn the_names_are_saved_as_a_set_and_one_that_is_there_is_replaced_only_when_told() {
    let mut l = lib("set");
    let lr = labelled(&l, "Trip", &["Keeper", "Keeper", "Best", "Later"]);
    let old = LabelSet { name: "trip".into(), names: ["a", "b", "c", "d", "e"].map(str::to_string) };
    l.h.app.session.label_sets = vec![old.clone()];
    import(&mut l.h, &lr);
    asked(&mut l.h);
    // (an empty library takes the names on by itself: here they are only to be saved)
    click(&mut l.h, "check:lightroomUseNames");
    choose(&mut l.h, 0, "green");
    choose(&mut l.h, 1, "green");
    choose(&mut l.h, 2, "red");
    click(&mut l.h, "check:lightroomSaveSet");
    shot(&mut l.h, "label-review-set");
    click(&mut l.h, "button:dialogOk");
    assert!(asks(&l.h), "the window stays to be corrected");
    let said = said(&l.h);
    assert!(said.contains("There is already a label set “trip”"), "{said}");
    assert!(l.h.app.lightroom.is_some(), "and the import waits");
    assert_eq!(l.h.app.session.label_sets, vec![old]);

    click(&mut l.h, "check:lightroomReplaceSet");
    // two names stand for green: the less used one is picked
    click(&mut l.h, "combo:lightroomLabelName-green");
    let Some(Dialog::LightroomQuestion { .. }) = &l.h.app.ui.dialog else { panic!("closed") };
    l.h.request("ui.key", json!({"key": "ArrowDown"}), T);
    l.h.request("ui.key", json!({"key": "Enter"}), T);
    l.h.step();
    if !l.h.painted_text().iter().any(|t| t == "Best") {
        panic!("{:?}", l.h.painted_text());
    }
    click(&mut l.h, "button:dialogOk");
    let report = ends(&mut l.h);
    assert_eq!(report["labelSet"], "Trip", "{report}");
    let set = l.h.app.session.label_sets.clone();
    assert_eq!(set.len(), 1);
    assert_eq!((set[0].names[0].as_str(), set[0].names[2].as_str()), ("Later", "Best"), "{set:?}");
    assert_eq!(names(&l.h), [const { None }; 5], "the library keeps its own");
}

#[test]
fn the_question_about_replacing_a_set_with_a_long_name_fits_in_the_window() {
    let mut l = lib("long-set");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    let long = "Weddings and other parties ".repeat(5).trim().to_string();
    l.h.app.session.label_sets = vec![LabelSet { name: long.clone(), names: ["a", "b", "c", "d", "e"].map(str::to_string) }];
    import(&mut l.h, &lr);
    asked(&mut l.h);
    click(&mut l.h, "check:lightroomSaveSet");
    let Some(Dialog::LightroomQuestion { review: Some(review), .. }) = &mut l.h.app.ui.dialog else { panic!("closed") };
    review.name_set(&long);
    l.h.step();
    l.h.step();
    shot(&mut l.h, "label-review-long-set");
    let right = |id: &str| l.h.app.widgets.iter().find(|(n, _)| n.as_str() == id).unwrap_or_else(|| panic!("no {id}")).1.max.x;
    let (check, field) = (right("check:lightroomReplaceSet"), right("field:lightroomLabelSet"));
    assert!(check <= field + 1.0, "it ends at {check}, the field above at {field}");
}

#[test]
fn a_new_library_is_made_only_after_the_answer() {
    for answer in [false, true] {
        let mut l = lib(if answer { "new-yes" } else { "new-no" });
        let lr = labelled(&l, "Trip", &["Keeper", "Rot"]);
        let (was, new) = (open_dir(&l.h), l.root.join("Trip"));
        l.h.app.run("file.importLightroom", json!({"path": lr.to_string_lossy()})).unwrap();
        click(&mut l.h, "radio:lightroomDestination-new");
        click(&mut l.h, "button:dialogOk");
        asked(&mut l.h);
        assert!(!new.exists() && open_dir(&l.h) == was, "nothing is made before the answer");
        if !answer {
            click(&mut l.h, "button:dialogCancel");
            ends(&mut l.h);
            assert!(!new.exists() && open_dir(&l.h) == was, "nor by a no");
            continue;
        }
        choose(&mut l.h, 0, "green");
        click(&mut l.h, "button:dialogOk");
        let report = ends(&mut l.h);
        assert_eq!((report["status"].as_str(), open_dir(&l.h)), (Some("complete"), new), "{report}");
        assert_eq!(labels(&l.h), [Some(Green), Some(Red)]);
        assert_eq!(names(&l.h)[2].as_deref(), Some("Keeper"), "an empty library takes the names on");
        assert_eq!(names(&l.h)[0].as_deref(), Some("Rot"));
    }
}

#[test]
fn a_folder_that_is_taken_is_refused_before_anything_is_asked() {
    let mut l = lib("taken");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    l.h.app.run("file.importLightroom", json!({"path": lr.to_string_lossy()})).unwrap();
    click(&mut l.h, "radio:lightroomDestination-new");
    std::fs::create_dir_all(l.root.join("Trip")).unwrap();
    std::fs::write(l.root.join("Trip/notes.txt"), b"mine").unwrap();
    click(&mut l.h, "button:dialogOk");
    assert!(matches!(l.h.app.ui.dialog, Some(Dialog::LightroomDestination { .. })), "{:?}", l.h.app.ui.dialog);
    assert!(l.h.app.lightroom.is_none());
}

#[test]
fn a_catalog_whose_names_cant_be_read_makes_no_library() {
    for broken in [true, false] {
        let mut l = lib(if broken { "panic" } else { "damaged" });
        let lr = labelled(&l, "Trip", &["Keeper"]);
        if !broken {
            std::fs::write(&lr, b"not really SQLite").unwrap();
        }
        crate::lightroom_streamed::PANIC_NEXT_WORKER.set(broken);
        let was = open_dir(&l.h);
        l.h.app.run("file.importLightroom", json!({"path": lr.to_string_lossy(), "into": "new", "reviewLabels": true})).unwrap();
        let last = ends(&mut l.h);
        assert!(last["error"].is_string(), "{last}");
        assert!(!l.root.join("Trip").exists() && open_dir(&l.h) == was);
    }
}

#[test]
fn a_call_that_answers_or_does_not_ask_opens_no_window() {
    let mut l = lib("agent");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    let path = lr.to_string_lossy().into_owned();
    let r = l.h.app.run("file.importLightroom", json!({"path": path, "into": "open", "labelColors": {"keeper": "red"}, "useLabelNames": false}));
    assert_eq!(r.unwrap()["running"], true);
    ends(&mut l.h);
    assert_eq!((labels(&l.h), &names(&l.h)[0]), (vec![Some(Red)], &None));
    // into a new library: what is wrong with the answers is said before it is made
    let bad = json!({"path": path, "into": "new", "name": "Other", "labelColors": {"keeper": "pink"}});
    assert!(l.h.app.run("file.importLightroom", bad).unwrap_err().contains("pink"));
    assert!(!l.root.join("Other").exists());
    l.h.app.run("file.importLightroom", json!({"path": path, "into": "new", "name": "Other"})).unwrap();
    assert!(l.root.join("Other").exists(), "nothing is asked of a call that does not say so");
    ends(&mut l.h);
    assert_eq!(labels(&l.h), [None]);
}

#[test]
fn the_choices_are_kept_while_the_import_asks_its_next_question() {
    let mut l = lib("next");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    l.h.app.run(IMPORT, json!({"path": lr.to_string_lossy()})).unwrap();
    ends(&mut l.h);
    l.h.app.ui.dialog = None;
    // (an update of photos that are there asks to be confirmed)
    l.h.app.run(IMPORT, json!({"path": lr.to_string_lossy(), "updateExisting": true, "reviewLabels": true})).unwrap();
    asked(&mut l.h);
    choose(&mut l.h, 0, "yellow");
    click(&mut l.h, "button:dialogOk");
    let next = |h: &Headless| matches!(&h.app.ui.dialog, Some(Dialog::LightroomQuestion { question, .. }) if matches!(**question, ImportQuestion::Import { .. }));
    assert!(l.h.step_until(T, next), "{:?}, {:?}", l.h.app.ui.dialog, l.h.app.lightroom_last);
    click(&mut l.h, "button:dialogOk");
    let report = ends(&mut l.h);
    assert_eq!((report["status"].as_str(), labels(&l.h)), (Some("complete"), vec![Some(Yellow)]), "{report}");
}

#[test]
fn a_catalog_chosen_at_the_menu_is_asked_about_when_it_is_merged_without_the_destination_window() {
    let mut l = lib("menu");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    l.h.app.ui.settings.lightroom_import = crate::state::LightroomImport::AlwaysMerge;
    let path = lr.to_string_lossy().into_owned();
    l.h.app.services.pick_lightroom_catalog = Some(Box::new(move || Some(path.clone())));
    l.h.app.run("file.importLightroom", json!({})).unwrap();
    asked(&mut l.h);
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    assert_eq!(labels(&l.h), [None], "imported as it was answered");
}

#[test]
fn a_call_with_the_answer_closes_the_window_and_goes_on() {
    let mut l = lib("call");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    import(&mut l.h, &lr);
    asked(&mut l.h);
    // (an agent answers the window that is up by running the command again)
    l.h.app.run(IMPORT, json!({"path": lr.to_string_lossy(), "reviewLabels": true, "labelColors": {"Keeper": "blue"}})).unwrap();
    assert!(l.h.app.ui.dialog.is_none());
    ends(&mut l.h);
    assert_eq!(labels(&l.h), [Some(ColorLabel::Blue)]);
}

#[test]
fn a_yes_to_replacing_a_set_is_to_that_set_only() {
    let mut l = lib("set-other");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    let sets = ["Trip", "Trip2"].map(|n| LabelSet { name: n.into(), names: ["a", "b", "c", "d", "e"].map(str::to_string) });
    l.h.app.session.label_sets = sets.to_vec();
    import(&mut l.h, &lr);
    asked(&mut l.h);
    click(&mut l.h, "check:lightroomSaveSet");
    click(&mut l.h, "check:lightroomReplaceSet");
    click(&mut l.h, "field:lightroomLabelSet");
    l.h.request("ui.key", json!({"key": "End"}), T);
    l.h.request("ui.text", json!({"text": "2"}), T);
    l.h.step();
    click(&mut l.h, "button:dialogOk");
    assert!(asks(&l.h) && said(&l.h).contains("“Trip2”"), "{}", said(&l.h));
    assert_eq!(l.h.app.session.label_sets, sets);
    // one of ours is never replaced
    if let Some(Dialog::LightroomQuestion { review: Some(review), .. }) = &mut l.h.app.ui.dialog {
        review.name_set("review");
    }
    click(&mut l.h, "button:dialogOk");
    assert!(asks(&l.h) && said(&l.h).contains("“review” is a built-in label set"), "{}", said(&l.h));
}

#[test]
fn another_library_opened_meanwhile_ends_the_question() {
    let mut l = lib("switched");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    import(&mut l.h, &lr);
    asked(&mut l.h);
    let dialog = l.h.app.ui.dialog.clone().unwrap();
    l.h.app.session.close_library().unwrap();
    l.h.app.session.open_library(l.root.join("second"), false).unwrap();
    // (a yes that comes before the next frame)
    let refused = crate::lightroom_review::confirm(&mut l.h.app, &dialog).unwrap().unwrap_err();
    assert!(refused.contains("nothing was imported"), "{refused}");
    ends(&mut l.h);
    assert!(!asks(&l.h) && labels(&l.h).is_empty());
}

#[test]
fn an_import_that_stopped_goes_on_with_what_was_answered() {
    for at_once in [true, false] {
        let mut l = lib(&format!("stopped-{at_once}"));
        let lr = labelled(&l, "Trip", &["Keeper"; 5]);
        // (a library with a photo: only there can a record be refused)
        let id = l.h.app.session.catalog.alloc_photo_id();
        let own = lcc_catalog::Source::File { path: "/mine/own.jpg".into() };
        let own = lcc_catalog::Photo::new(id, own, "own.jpg", "JPG", 30, 20, "2026-01-01T00:00:00");
        l.h.app.session.commit("Add", lcc_catalog::Op::AddPhoto { photo: Box::new(own) }).unwrap();
        refuse_image(Some(3));
        import(&mut l.h, &lr);
        asked(&mut l.h);
        choose(&mut l.h, 0, "green");
        click(&mut l.h, "check:lightroomSaveSet");
        click(&mut l.h, "button:dialogOk");
        ends(&mut l.h);
        assert!(matches!(&l.h.app.ui.dialog, Some(Dialog::LightroomStopped { goes_on: Some(_), .. })), "{:?}", l.h.app.ui.dialog);
        if !at_once {
            click(&mut l.h, "button:dialogCancel");
        }
        refuse_image(None);
        if at_once {
            click(&mut l.h, "button:dialogOk");
        } else {
            // (later, by a call that has answers of its own: the import is settled, and goes on as it began)
            let again = json!({"path": lr.to_string_lossy(), "reviewLabels": true, "labelColors": {"Keeper": "red"}, "saveLabelSet": "Other"});
            l.h.app.run(IMPORT, again).unwrap();
            let unfinished = |h: &Headless| matches!(&h.app.ui.dialog, Some(Dialog::LightroomQuestion { question, .. }) if matches!(**question, ImportQuestion::Unfinished { .. }));
            assert!(l.h.step_until(T, unfinished), "{:?}", l.h.app.ui.dialog);
            click(&mut l.h, "button:dialogOk");
        }
        let report = ends(&mut l.h);
        assert_eq!(report["status"], "complete", "{report}");
        let (green, others): (Vec<_>, Vec<_>) = labels(&l.h).into_iter().partition(|l| *l == Some(Green));
        assert_eq!((green.len(), others), (5, vec![None]), "all but the photo that was there");
    }
}

#[test]
fn an_import_that_begins_again_finds_the_set_it_saved_itself() {
    let mut l = lib("again");
    let lr = labelled(&l, "Trip", &["Keeper"; 4]);
    lcc_engine::lightroom_import::test_support::leave_unfinished(&mut l.h.app.session, &lr, false).unwrap();
    l.h.app.ui.dialog = None;
    let begin = json!({"path": lr.to_string_lossy(), "reviewLabels": true, "onInterrupted": "startOver", "confirmDiscard": true});
    l.h.app.run(IMPORT, begin).unwrap();
    asked(&mut l.h);
    choose(&mut l.h, 0, "green");
    click(&mut l.h, "check:lightroomSaveSet");
    fault::arm_point("checkpoint.before-commit", 0, Action::Full);
    click(&mut l.h, "button:dialogOk");
    ends(&mut l.h);
    fault::disarm_points();
    assert_eq!(l.h.app.session.label_sets.len(), 1, "the set is saved");
    let Some(Dialog::LightroomStopped { goes_on: Some((_, params)), .. }) = &l.h.app.ui.dialog else { panic!("{:?}", l.h.app.ui.dialog) };
    assert_eq!(params["saveLabelSet"], "Trip", "stopped while the first import was taken back: {params}");
    click(&mut l.h, "button:dialogOk");
    let report = ends(&mut l.h);
    assert_eq!(report["status"], "complete", "{report}");
    assert_eq!((labels(&l.h), l.h.app.session.label_sets.len()), (vec![Some(Green); 4], 1));
}

#[test]
fn a_new_library_that_cant_be_made_after_all_is_told() {
    let mut l = lib("new-fails");
    let lr = labelled(&l, "Trip", &["Red"]);
    let was = open_dir(&l.h);
    l.h.app.run("file.importLightroom", json!({"path": lr.to_string_lossy(), "into": "new", "reviewLabels": true})).unwrap();
    // (something takes the folder while the names are read)
    std::fs::create_dir_all(l.root.join("Trip")).unwrap();
    std::fs::write(l.root.join("Trip/notes.txt"), b"mine").unwrap();
    let waited = l.h.app.run(IMPORT, json!({"status": true, "wait": true}));
    assert!(waited.as_ref().is_err_and(|e| !e.is_empty()), "whoever waits is told of a failure: {waited:?}");
    let last = ends(&mut l.h);
    assert!(last["error"].as_str().is_some_and(|e| !e.is_empty()), "{last}");
    assert_eq!(open_dir(&l.h), was);
}

#[test]
fn running_tasks_are_asked_about_after_the_names_and_the_answers_stay() {
    let mut l = lib("tasks");
    let lr = labelled(&l, "Trip", &["Keeper"]);
    let task = l.h.app.session.activity.start("export", "Exporting", lcc_engine::activity::Cancel::Yes);
    l.h.app.run("file.importLightroom", json!({"path": lr.to_string_lossy(), "into": "new", "reviewLabels": true})).unwrap();
    asked(&mut l.h);
    choose(&mut l.h, 0, "green");
    click(&mut l.h, "button:dialogOk");
    assert!(matches!(l.h.app.quit_prompt, Some(crate::QuitPrompt::Switch { .. })) && !l.root.join("Trip").exists());
    click(&mut l.h, "button:switchAnyway");
    drop(task);
    assert!(l.h.step_until(T, |h| h.app.lightroom_last.as_ref().is_some_and(|r| r["status"] == "complete")), "{:?}", l.h.app.lightroom_last);
    assert_eq!((open_dir(&l.h), labels(&l.h)), (l.root.join("Trip"), vec![Some(Green)]));
}

#[test]
fn many_names_and_very_long_ones_fit_in_the_window() {
    let mut l = lib("many");
    let all: Vec<String> = (0..24).map(|n| format!("{n:02} {}", "long ".repeat(if n % 8 == 0 { 45 } else { 1 }))).collect();
    let lr = labelled(&l, "Trip", &all.iter().map(String::as_str).collect::<Vec<_>>());
    import(&mut l.h, &lr);
    asked(&mut l.h);
    shot(&mut l.h, "label-review-many");
    for id in ["combo:lightroomLabel-0", "check:lightroomSaveSet", "button:dialogOk"] {
        let (_, rect) = l.h.app.widgets.iter().find(|(n, _)| n.as_str() == id).unwrap_or_else(|| panic!("no {id}"));
        assert!(rect.min.x >= 0.0 && rect.min.y >= 0.0 && rect.max.x <= 1200.0 && rect.max.y <= 800.0, "{id}: {rect:?}");
    }
}

#[test]
fn the_names_that_need_a_color_are_listed_first() {
    let mut l = lib("order");
    let lr = labelled(&l, "Trip", &["Red", "Red", "Red", "Keeper", "Green"]);
    import(&mut l.h, &lr);
    asked(&mut l.h);
    // (Red, with the most photos, is the first name of the question, and Keeper the third)
    let y = |place: usize| {
        let id = format!("combo:lightroomLabel-{place}");
        l.h.app.widgets.iter().find(|(n, _)| n.as_str() == id).map(|(_, r)| r.min.y).unwrap_or_else(|| panic!("no {id}"))
    };
    assert!(y(2) < y(0) && y(0) < y(1), "{} {} {}", y(0), y(1), y(2));
}
