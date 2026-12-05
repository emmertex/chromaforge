//! One test per kind of toast site in the panels the first survey did not drive: what kind of message each raises and
//! how long it stays, driven through the panel the way a person does. Neither the wording nor the place is asserted
//! (they are not the behaviour); a failure carries the command's error text, which is.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{RightPanel, ViewMode};
use crate::toast::{self, ToastKind};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn demo() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1400.0, 900.0], 1.0);
    h.settle(T);
    h
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

fn open(h: &mut Headless, n: usize) -> Vec<u64> {
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(n).map(|p| p.0).collect();
    run(h, "library.select", json!({"ids": ids}));
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.right = RightPanel::Edit;
    h.settle(T);
    ids
}

fn click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
}

fn right_click(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id, "button": "right"}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
}

/// A user preset in the Presets panel's Favorites, in view: the Develop module with its left column.
fn develop_with_a_starred_preset() -> (Headless, String) {
    let mut h = demo();
    click(&mut h, "module:develop");
    h.request("ui.set", json!({"leftPanel": true}), T);
    open(&mut h, 1);
    let id = run(&mut h, "preset.create", json!({"name": "Survey", "group": "User Presets"}))["id"].as_str().unwrap().to_string();
    // starred, it is listed at the top of the panel, in view whatever the folders hold
    run(&mut h, "preset.favorite", json!({"id": id, "favorite": true}));
    h.settle(T);
    (h, id)
}

/// The one message on screen: its kind, and whether it stays as long as the policy says for that kind and its text.
pub(crate) fn only_toast(h: &Headless, what: &str) -> ToastKind {
    assert!(h.app.ui.toasts.len() <= 1, "{what}: more than one message: {:?}", h.app.ui.toasts);
    let t = h.app.ui.toast().unwrap_or_else(|| panic!("{what}: no message: {:?}", h.app.ui.toasts));
    let info = h.app.ui.settings.messages.info_seconds();
    let stays = toast::stay_seconds(t.kind, &t.text, info);
    assert!((t.until - t.at - stays).abs() < 1e-6, "{what}: a {:?} message stays {stays} s, this one {} s", t.kind, t.until - t.at);
    t.kind
}

/// Presets panel, a result: clicking a preset applies it, and the overlay shows what it did, so the one message is the
/// information kind that stays the time of its kind.
#[test]
fn clicking_a_preset_says_it_applied_as_a_message_that_stays_its_kind_time() {
    let (mut h, id) = develop_with_a_starred_preset();
    h.app.ui.toasts.clear();
    click(&mut h, &format!("presetFav:{id}"));
    h.step();
    assert_eq!(only_toast(&h, "apply"), ToastKind::Message);
}

/// Presets panel, guidance: hiding a preset from its menu tells the person where to get it back, as a message.
#[test]
fn hiding_a_preset_tells_where_to_get_it_back_as_a_message() {
    let (mut h, id) = develop_with_a_starred_preset();
    h.app.ui.toasts.clear();
    right_click(&mut h, &format!("presetFav:{id}"));
    click(&mut h, "item:presetHide");
    h.step();
    assert_eq!(only_toast(&h, "hide"), ToastKind::Message);
    assert!(h.app.session.preset_hidden.contains(&id), "the preset is hidden");
}

/// Presets panel, a result: Undo Update in a preset's menu restores its settings and says so as a message.
#[test]
fn undoing_a_preset_update_says_so_as_a_message() {
    let (mut h, id) = develop_with_a_starred_preset();
    run(&mut h, "develop.set", json!({"control": "light.exposure", "value": 0.5}));
    run(&mut h, "preset.update", json!({"id": id}));
    h.settle(T);
    h.app.ui.toasts.clear();
    right_click(&mut h, &format!("presetFav:{id}"));
    click(&mut h, "item:presetUndoUpdate");
    h.step();
    assert_eq!(only_toast(&h, "undo update"), ToastKind::Message);
    assert!(h.app.session.preset_undo.is_none(), "the update is undone");
}

/// The Map module's background jobs end in a message when they have something to say: a search that found nothing
/// (a refusal) and a download that finished (a result) are messages, a job that failed is an error that stays the
/// error time, and a lookup that filled no photo says so as a message.
#[test]
fn a_map_job_ends_in_the_kind_of_message_its_outcome_calls_for() {
    use crate::map::Job;
    use std::sync::mpsc::channel;
    fn done<V>(v: V, job: fn(std::sync::mpsc::Receiver<V>) -> Job) -> Job {
        let (tx, rx) = channel();
        let _ = tx.send(v);
        job(rx)
    }
    let mut h = demo();
    click(&mut h, "module:map");
    let finish = |h: &mut Headless, job: Job, what: &str, kind: ToastKind| {
        h.app.ui.toasts.clear();
        h.app.map.jobs.push(job);
        h.step();
        h.step();
        assert_eq!(only_toast(h, what), kind, "{what}");
    };
    finish(&mut h, done(Ok(Vec::new()), Job::Search), "a search with no result", ToastKind::Message);
    finish(&mut h, done(Err("the search service is down".into()), Job::Search), "a failed search", ToastKind::Error);
    finish(&mut h, done(Ok(1200), Job::Download), "a finished download", ToastKind::Message);
    finish(&mut h, done(Err("no network".into()), Job::Download), "a failed download", ToastKind::Error);
    finish(&mut h, done(Err("lookup refused".into()), Job::Geocode), "a failed lookup", ToastKind::Error);
    assert!(h.app.ui.toast().is_some_and(|t| t.text.contains("lookup refused")), "a failure carries the error text: {:?}", h.app.ui.toasts);
    finish(&mut h, done(Ok(json!({"provider": "given", "places": []})), Job::Geocode), "a lookup that filled nothing", ToastKind::Message);
}
