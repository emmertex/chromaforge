use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use lcc_engine::midi::{Action, Map, Message};
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn edit_view() -> (Headless, Sender<Action>) {
    let services = Services { png: None, ..Default::default() };
    let (tx, rx) = channel();
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), services).with_midi(rx, Box::new(|| Ok("reloaded".into())));
    app.ui.settings.gpu = false;
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    (h, tx)
}

fn send(tx: &Sender<Action>, msg: Message) {
    tx.send(smc().action(msg).unwrap()).unwrap();
}

fn smc() -> Map {
    Map::from_toml(include_str!("../../../docs/midi/smc-mixer.toml")).unwrap()
}

fn value(h: &Headless, control: &str) -> f64 {
    let id = h.app.session.active().unwrap();
    lcc_develop::controls::get(&h.app.session.develop_of(id).unwrap(), control).unwrap()
}

#[test]
fn faders_set_knobs_nudge_one_undo_step_a_turn_and_the_buttons_work() {
    let (mut h, tx) = edit_view();
    let (contrast, tint) = (value(&h, "light.contrast"), value(&h, "wb.tint"));

    for v in [0u16, 4096, 8192, 16256] {
        send(&tx, Message::PitchBend { channel: 1, value: v });
        h.step();
    }
    assert_eq!(value(&h, "light.contrast"), 100.0);

    for v in [1u8, 1, 1, 65] {
        send(&tx, Message::ControlChange { channel: 0, cc: 17, value: v });
        h.step();
    }
    assert_eq!(value(&h, "wb.tint"), tint + 2.0);

    let idle_from = h.time();
    while h.time() - idle_from < 0.6 {
        h.step();
    }
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(value(&h, "wb.tint"), tint);
    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(value(&h, "light.contrast"), contrast);

    let first = h.app.session.active().unwrap();
    send(&tx, Message::NoteOn { channel: 0, note: 99 });
    h.step();
    assert_ne!(h.app.session.active(), Some(first), "Right shows the next photo");
    send(&tx, Message::NoteOn { channel: 0, note: 98 });
    h.step();
    assert_eq!(h.app.session.active(), Some(first), "Left goes back");

    assert_eq!(h.app.run("midi.reload", json!({})), Ok(json!("reloaded")));
    let mut bare = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    assert!(bare.run("midi.reload", json!({})).unwrap_err().contains("not available"));
}

#[test]
fn a_mouse_drag_started_inside_the_midi_idle_window_stays_one_undo_step() {
    use crate::panels::edit::apply_slider_out;
    use crate::widgets::SliderOut;

    let (mut h, tx) = edit_view();
    let start = value(&h, "light.contrast");
    send(&tx, Message::ControlChange { channel: 0, cc: 17, value: 1 });
    h.step();

    let spec = lcc_develop::controls::find("light.contrast").unwrap();
    let set = |app: &mut LccApp, v: f64| app.run("develop.set", json!({"control": "light.contrast", "value": v}));
    apply_slider_out(&mut h.app, spec, SliderOut { value: Some(10.0), drag_started: true, ..Default::default() }, set);
    let held_from = h.time();
    while h.time() - held_from < 0.6 {
        h.step();
    }
    apply_slider_out(&mut h.app, spec, SliderOut { value: Some(20.0), ..Default::default() }, set);
    apply_slider_out(&mut h.app, spec, SliderOut { value: Some(30.0), drag_stopped: true, ..Default::default() }, set);
    assert_eq!(value(&h, "light.contrast"), 30.0);

    h.app.run("edit.undo", json!({})).unwrap();
    assert_eq!(value(&h, "light.contrast"), start);
}

#[test]
fn the_midi_idle_timeout_does_not_close_a_replacement_interaction() {
    let (mut h, tx) = edit_view();
    send(&tx, Message::ControlChange { channel: 0, cc: 17, value: 1 });
    h.step();
    assert!(h.app.session.interaction.is_some(), "the knob turn opened an interaction");

    h.app.run("develop.endInteraction", json!({})).unwrap();
    h.app.run("develop.beginInteraction", json!({"label": "Exposure"})).unwrap();
    h.app.run("develop.set", json!({"control": "light.exposure", "value": 1.0})).unwrap();

    let idle_from = h.time();
    while h.time() - idle_from < 0.6 {
        h.step();
    }
    assert!(h.app.session.interaction.is_some(), "the idle timeout left the other interaction open");
    h.app.run("develop.endInteraction", json!({})).unwrap();
    assert_eq!(value(&h, "light.exposure"), 1.0);
}
