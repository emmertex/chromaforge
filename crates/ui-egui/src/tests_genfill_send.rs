//! Sending to a paid generative fill service: only the person's press does it. Each other way of
//! triggering one is tried here, against a stand-in server that counts who calls.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{Dialog, RightPanel, ViewMode};
use crate::{LccApp, Services};
use lcc_engine::genfill_send::set_key_by_user;
use lcc_genfill::cloud::mock::{MockServer, mean_filler};

const T: Duration = Duration::from_secs(30);
const KEY: &str = "test-genfill-key-0123456789";

struct Rig {
    h: Headless,
    mock: MockServer,
    _dir: lcc_testkit::TempDir,
}

/// The app on the Remove tool's Generative mode with `areas` painted areas, the first selected, and a key for OpenAI.
fn rig(tag: &str, areas: usize) -> Rig {
    rig_sized(tag, areas, 900.0)
}

/// [`rig`] in a window `height` tall.
fn rig_sized(tag: &str, areas: usize, height: f32) -> Rig {
    let dir = lcc_testkit::TempDir::new(tag);
    let mock = MockServer::start(0, Some(KEY), mean_filler()).unwrap();
    let services = Services { png: None, ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1400.0, height], 1.0);
    h.app.session.genfill.keys = lcc_engine::genfill::key_store(Some(dir.join("genfill-keys.json")));
    h.app.session.genfill.mock = Some(mock.base.clone());
    set_key_by_user(&mut h.app.session, "openai", Some(KEY)).unwrap();
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.right = RightPanel::Remove;
    h.app.ui.tool = "generate".into();
    h.app.ui.remove_tool = "generate".into();
    h.app.ui.genfill_provider = "openai".into();
    for i in 0..areas {
        let at = 0.3 + 0.3 * i as f64;
        h.app.run("spot.add", json!({"mode": "generate", "points": [[at, at]], "size": 0.02})).unwrap();
    }
    h.app.run("spot.select", json!({"index": 0})).unwrap();
    h.settle(T);
    Rig { h, mock, _dir: dir }
}

impl Rig {
    fn posts(&self) -> usize {
        self.mock.seen().iter().filter(|x| x.method == "POST").count()
    }

    /// Longer than anything that was not the person holds a send back, with frames drawn meanwhile.
    fn let_it_arm(&mut self) {
        let until = std::time::Instant::now() + crate::panels::genfill_send::ARM + Duration::from_millis(100);
        while std::time::Instant::now() < until {
            self.h.step();
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Run frames until the plan has arrived and nothing is running.
    fn settle(&mut self) {
        let done = |app: &LccApp| !app.session.genfill_planning() && !app.session.genfill.running() && !app.session.edge_fill.running();
        assert!(self.h.step_until(T, |h| done(&h.app)), "never settled");
        for _ in 0..4 {
            self.h.step();
        }
    }

    fn click(&mut self, id: &str) {
        self.h.step();
        assert!(self.h.click_as_user(id), "{id} is not on screen");
        self.settle();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let r = self.h.request(method, params, T);
        self.settle();
        r
    }

    fn dialog_open(&self) -> bool {
        matches!(self.h.app.ui.dialog, Some(Dialog::GenfillSend { .. }))
    }

    fn key(&mut self, key: egui::Key) {
        for pressed in [true, false] {
            self.h.app.user_events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
        }
        while !self.h.app.user_events.is_empty() {
            self.h.step();
        }
        self.settle();
    }
}

#[test]
fn a_first_use_of_a_service_goes_through_the_dialog_and_only_its_button_sends() {
    let mut r = rig("genfill-first", 1);
    r.let_it_arm();
    r.click("button:genfillRemove");
    assert!(r.dialog_open(), "{:?}", r.h.app.ui.dialog);
    assert_eq!(r.posts(), 0);
    assert!(!r.h.app.session.genfill.consented("openai"), "opening the dialog accepts nothing");
    // what is sent is said in the open where the terms are accepted
    assert!(r.h.painted_text().iter().any(|t| t.contains("can send all of the visible photo")), "{:?}", r.h.painted_text());

    // every command and control route to the dialog's confirmation is refused, and leaves it open
    for (method, params) in [
        ("ui.dialog.confirm", json!({})),
        ("engine.execute", json!({"command": "surface.dialogConfirm"})),
        ("ui.menu.invoke", json!({"command": "surface.dialogConfirm"})),
    ] {
        let reply = r.request(method, params);
        assert_eq!(reply["ok"], false, "{method}: {reply}");
        assert!(r.dialog_open(), "{method}");
    }
    // a script's click on the button, after the delay has passed
    r.let_it_arm();
    r.request("ui.clickWidget", json!({"id": "button:genfillSend"}));
    assert!(r.dialog_open());
    // the person's click right after it
    r.click("button:genfillSend");
    assert!(r.dialog_open(), "not armed yet");
    assert_eq!(r.posts(), 0);
    assert!(!r.h.app.session.genfill.consented("openai"));

    r.let_it_arm();
    r.click("button:genfillSend");
    assert_eq!(r.posts(), 1);
    assert!(!r.dialog_open());
    assert!(r.h.app.session.genfill.consented("openai"), "the press accepts the terms");
}

#[test]
fn a_click_just_after_the_dialog_opens_does_nothing() {
    let mut r = rig("genfill-armed", 1);
    r.let_it_arm();
    r.click("button:genfillRemove");
    assert!(r.dialog_open());
    r.click("button:genfillSend");
    assert!(r.dialog_open());
    assert_eq!(r.posts(), 0);
}

#[test]
fn a_scripts_tab_leaves_nothing_for_the_persons_enter() {
    let mut r = rig("genfill-tab", 1);
    r.let_it_arm();
    r.click("button:genfillRemove");
    assert!(r.dialog_open());
    r.let_it_arm();
    for _ in 0..6 {
        r.request("ui.key", json!({"key": "Tab"}));
        assert_eq!(r.h.view.ctx.memory(|m| m.focused()), None, "a script's Tab left something focused");
        r.let_it_arm();
        r.key(egui::Key::Enter);
        assert_eq!(r.posts(), 0);
        if !r.dialog_open() {
            break;
        }
    }
}

#[test]
fn one_click_sends_only_the_plain_case_already_agreed_to() {
    let mut r = rig("genfill-once", 1);
    r.h.app.session.genfill_consent("openai", true).unwrap();
    r.let_it_arm();
    // a script's click opens the dialog and sends nothing
    r.request("ui.clickWidget", json!({"id": "button:genfillRemove"}));
    assert!(r.dialog_open(), "{:?}", r.h.app.ui.dialog);
    assert_eq!(r.posts(), 0);
    r.h.app.ui.dialog = None;
    // the person's click right after a script's request opens it too
    r.let_it_arm();
    r.request("ui.inspect", json!({}));
    r.click("button:genfillRemove");
    assert!(r.dialog_open());
    assert_eq!(r.posts(), 0);
    r.h.app.ui.dialog = None;
    // and after a control surface's input
    r.let_it_arm();
    r.h.app.run("surface.input", json!({"events": [{"control": "unbound", "ticks": 1}]})).unwrap();
    r.click("button:genfillRemove");
    assert!(r.dialog_open());
    assert_eq!(r.posts(), 0);
    r.h.app.ui.dialog = None;
    // on its own, the person's click sends
    r.let_it_arm();
    r.click("button:genfillRemove");
    assert!(!r.dialog_open(), "{:?}", r.h.app.ui.dialog);
    assert_eq!(r.posts(), 1);
}

#[test]
fn more_than_one_area_is_looked_at_first() {
    let mut r = rig("genfill-two", 2);
    r.h.app.session.genfill_consent("openai", true).unwrap();
    r.let_it_arm();
    r.click("button:genfillRemove");
    assert!(r.dialog_open(), "{:?}", r.h.app.ui.dialog);
    assert_eq!(r.posts(), 0);
    // accepted already: what is sent is under Details, not repeated in the open
    assert!(!r.h.painted_text().iter().any(|t| t.contains("can send all of the visible photo")));
    // closing the dialog drops what was planned
    r.h.app.ui.dialog = None;
    r.h.step();
    assert!(r.h.app.session.genfill_plan_view().is_none());
}

#[test]
fn the_keys_box_takes_nothing_from_a_script() {
    let mut r = rig("genfill-key", 1);
    let before = r.h.app.session.execute("genfill.providers", &json!({})).unwrap();
    r.h.app.ui.dialog = Some(Dialog::Settings { tab: "genfill".into() });
    r.h.step();
    r.h.app.ui.genfill.key_input.insert("openai".into(), "another-key-000000000".into());
    for id in ["button:genfillSaveKey-openai", "button:genfillForgetKey-openai"] {
        let reply = r.request("ui.clickWidget", json!({ "id": id }));
        assert_eq!(reply["ok"], true, "{id} was not there to click: {reply}");
    }
    let after = r.h.app.session.execute("genfill.providers", &json!({})).unwrap();
    assert_eq!(before["providers"][1]["keyHint"], after["providers"][1]["keyHint"], "{after}");
}

/// The panel's button reached with the keyboard: the dialog, not a send, however plain the case.
#[test]
fn a_key_press_on_the_panel_button_opens_the_dialog() {
    let mut r = rig("genfill-keyboard", 1);
    r.h.app.session.genfill_consent("openai", true).unwrap();
    // Tab folds the side panels unless a person unbinds it, as here
    for id in ["panel.sides", "panel.all"] {
        r.h.app.ui.settings.keymap.insert(id.to_string(), String::new());
    }
    r.let_it_arm();
    let on_button = |h: &mut Headless| {
        let want = h.app.widgets.iter().find(|(w, _)| w == "button:genfillRemove").map(|(_, rect)| *rect);
        let focused = h.view.ctx.memory(|m| m.focused()).and_then(|id| h.view.ctx.read_response(id)).map(|r| r.rect);
        want.is_some() && want == focused
    };
    let mut reached = false;
    for _ in 0..400 {
        r.key(egui::Key::Tab);
        r.h.step();
        if on_button(&mut r.h) {
            reached = true;
            break;
        }
    }
    assert!(reached, "Tab never reached the button");
    r.key(egui::Key::Enter);
    assert!(r.dialog_open(), "{:?}", r.h.app.ui.dialog);
    assert_eq!(r.posts(), 0);
}

/// A result the service still holds is listed in the panel. Fetching it sends nothing, and only the person's own
/// click throws it away.
#[test]
fn a_waiting_result_is_listed_and_only_the_person_throws_it_away() {
    for press in ["genfillRecordThrow-0", "genfillRecordFetch-0"] {
        // (tall enough that the panel's last rows are on screen)
        let mut r = rig_sized("genfill-on-record", 1, 1400.0);
        let photo = r.h.app.session.active().unwrap();
        set_key_by_user(&mut r.h.app.session, "bfl", Some(KEY)).unwrap();
        r.h.app.ui.genfill_provider = "bfl".into();
        // (the panel's list of services is a second old at most)
        r.h.app.ui.genfill.providers = None;
        r.let_it_arm();
        // the picture is made and does not arrive (every try of it)
        r.mock.drop_next("/v1/get_result", 3);
        r.click("button:genfillRemove");
        if r.dialog_open() {
            r.let_it_arm();
            r.click("button:genfillSend");
        }
        assert_eq!(r.h.app.session.genfill_on_record(photo).len(), 1, "{press}");
        let sent = r.posts();
        if press.starts_with("genfillRecordThrow") {
            r.click("button:genfillRecordDismiss-0");
            // a script's click does not throw it away
            r.request("ui.clickWidget", json!({"id": "button:genfillRecordThrow-0"}));
            assert_eq!(r.h.app.session.genfill_on_record(photo).len(), 1);
        }
        r.click(&format!("button:{press}"));
        assert_eq!(r.h.app.session.genfill_on_record(photo).len(), 0, "{press}");
        assert_eq!(r.posts(), sent, "{press}: nothing is sent by it");
        let filled = r.h.app.session.develop_of(photo).unwrap().spots[0].generated.is_some();
        assert_eq!(filled, press.starts_with("genfillRecordFetch"), "{press}");
    }
}

/// fal does not say whether it trains on uploads: neither screen answers "No" for it, and its warning is in the open.
#[test]
fn a_service_that_does_not_say_whether_it_trains_is_shown_so() {
    let mut r = rig_sized("genfill-not-stated", 1, 1400.0);
    set_key_by_user(&mut r.h.app.session, "fal", Some(KEY)).unwrap();
    let shows = |h: &mut Headless, what: &str| h.painted_text().iter().any(|t| t.contains(what));
    // the Send window, with Details closed
    for (pid, caveat, in_the_open) in [("fal", "FLUX models are under", true), ("openai", "The model redraws the whole crop", false)] {
        r.h.app.ui.genfill_provider = pid.into();
        r.h.app.ui.genfill.providers = None;
        r.let_it_arm();
        r.click("button:genfillRemove");
        assert!(r.dialog_open(), "{pid}: {:?}", r.h.app.ui.dialog);
        assert_eq!(shows(&mut r.h, caveat), in_the_open, "{pid}");
        r.h.app.ui.dialog = None;
        r.h.step();
    }
    r.h.app.ui.dialog = Some(Dialog::Settings { tab: "genfill".into() });
    r.settle();
    assert!(shows(&mut r.h, "Not stated"));
    assert_eq!(r.posts(), 0);
}

/// fal's removal makes one result, and the panel says so to someone who has chosen more.
#[test]
fn a_choice_of_several_removals_with_fal_is_said_to_make_one() {
    let mut r = rig_sized("genfill-fal-one", 1, 1400.0);
    set_key_by_user(&mut r.h.app.session, "fal", Some(KEY)).unwrap();
    r.h.app.ui.genfill_provider = "fal".into();
    r.h.app.ui.genfill.providers = None;
    for (chosen, said) in [(1, false), (4, true)] {
        r.h.app.ui.genfill_variations = chosen;
        r.h.app.ui.genfill.plan = None;
        r.settle();
        assert_eq!(r.h.painted_text().iter().any(|t| t.contains("makes one result")), said, "{chosen}");
    }
    r.let_it_arm();
    r.click("button:genfillRemove");
    if r.dialog_open() {
        r.let_it_arm();
        r.click("button:genfillSend");
    }
    assert_eq!(r.posts(), 1);
}

/// Send, what it agrees to and what it costs are in view without scrolling in a short window.
#[test]
fn send_is_in_view_in_a_short_window() {
    for height in [560.0, 720.0] {
        let mut r = rig_sized("genfill-short", 1, 1400.0);
        r.let_it_arm();
        r.click("button:genfillRemove");
        assert!(r.dialog_open(), "{:?}", r.h.app.ui.dialog);
        r.h.size = egui::vec2(900.0, height);
        for _ in 0..4 {
            r.h.step();
        }
        r.let_it_arm();
        assert!(r.h.painted_text().iter().any(|t| t.contains("can send all of the visible photo")), "{height}");
        let rect = |id: &str| r.h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, rect)| *rect).unwrap();
        let (price, send) = (rect("genfill:sendPrice"), rect("button:genfillSend"));
        assert!(price.max.y <= send.min.y && send.max.y <= height, "{height}: {price:?} {send:?}");
        r.h.click_as_user("button:genfillSend");
        r.settle();
        assert!(!r.dialog_open(), "{height}");
        assert_eq!(r.posts(), 1, "{height}");
    }
}
