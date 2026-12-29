//! Settings ▸ Connections ▸ External Control: when the app opens and closes the control port.
//! The host's listener is a stand-in that records what it was asked, so these tests need no socket.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::control_channel::{self, DEFAULT_PORT};
use crate::headless::Headless;
use crate::state::AppSettings;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

/// What the stand-in listener was asked, in order: `Some(port)` a start, `None` a stop.
type Asked = Arc<Mutex<Vec<Option<u16>>>>;

fn app_with(taken: &'static [u16]) -> (LccApp, Asked) {
    let asked: Asked = Arc::default();
    let seen = asked.clone();
    let services = Services {
        png: None,
        control_listener: Some(Box::new(move |port| {
            seen.lock().unwrap().push(port);
            match port {
                Some(p) if taken.contains(&p) => Err(format!("port {p} is taken")),
                Some(p) => Ok(p),
                None => Ok(0),
            }
        })),
        ..Default::default()
    };
    (LccApp::new(lcc_engine::Session::with_demo(), services), asked)
}

fn asked(a: &Asked) -> Vec<Option<u16>> {
    a.lock().unwrap().clone()
}

fn external(h: &mut Headless, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": "app.externalControl", "params": params}), T);
    h.step();
    h.step();
    r
}

#[test]
fn nothing_listens_until_the_setting_is_turned_on() {
    let (app, asked_by) = app_with(&[]);
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    for _ in 0..5 {
        h.step();
    }
    assert!(asked(&asked_by).is_empty(), "off by default: the host is never asked to open a port");
    assert_eq!(h.app.control.listening, None);
    let s: AppSettings = serde_json::from_str("{}").unwrap();
    assert!(!s.external_control, "settings saved before the setting existed leave it off");
    assert_eq!(s.external_control_port, DEFAULT_PORT);
}

#[test]
fn turning_it_on_and_off_while_running_opens_and_closes_the_port_without_a_restart() {
    let (app, asked_by) = app_with(&[]);
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.step();
    let r = external(&mut h, json!({"enabled": true}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(asked(&asked_by), vec![Some(DEFAULT_PORT)], "one start, at the default port");
    assert_eq!(h.app.control.listening, Some(DEFAULT_PORT));
    for _ in 0..5 {
        h.step();
    }
    assert_eq!(asked(&asked_by), vec![Some(DEFAULT_PORT)], "running steadily asks for nothing more");
    external(&mut h, json!({"enabled": false}));
    assert_eq!(asked(&asked_by), vec![Some(DEFAULT_PORT), None], "turned off: the port is closed");
    assert_eq!(h.app.control.listening, None);
}

#[test]
fn changing_the_port_closes_the_old_one_before_opening_the_new() {
    let (app, asked_by) = app_with(&[]);
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.step();
    external(&mut h, json!({"enabled": true}));
    external(&mut h, json!({"port": 20500}));
    assert_eq!(asked(&asked_by), vec![Some(DEFAULT_PORT), None, Some(20500)]);
    assert_eq!(h.app.control.listening, Some(20500));
}

#[test]
fn a_port_that_cannot_open_is_reported_and_tried_again_later() {
    let (mut app, asked_by) = app_with(&[DEFAULT_PORT]);
    app.ui.settings.external_control = true;
    control_channel::tick(&mut app, 10.0);
    assert_eq!(app.control.listening, None);
    assert!(app.control.error.as_deref().is_some_and(|e| e.contains("taken")), "the setting shows why: {:?}", app.control.error);
    control_channel::tick(&mut app, 10.5);
    assert_eq!(asked(&asked_by).len(), 1, "not again within the retry wait");
    control_channel::tick(&mut app, 13.0);
    assert_eq!(asked(&asked_by).len(), 2, "again after it");
    control_channel::tick(&mut app, 15.5);
    assert_eq!(asked(&asked_by).len(), 2, "each failure doubles the wait, so a lasting failure isn't retried every 2 s");
    control_channel::tick(&mut app, 17.5);
    assert_eq!(asked(&asked_by).len(), 3);
    app.ui.settings.external_control = false;
    control_channel::tick(&mut app, 13.1);
    assert_eq!(app.control.error, None, "turned off: nothing to report");
}

#[test]
fn a_port_from_the_command_line_wins_and_the_setting_cannot_change_it() {
    let (mut app, asked_by) = app_with(&[]);
    app.control.by_command_line = Some(19999);
    app.ui.settings.external_control = true;
    control_channel::tick(&mut app, 1.0);
    assert!(asked(&asked_by).is_empty(), "the setting does not open a second port beside --control");
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.step();
    let r = external(&mut h, json!({"enabled": false}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(r.to_string().contains("19999"), "it says which port the command line set: {r}");
    assert!(h.app.ui.settings.external_control, "and nothing changed");
    let status = external(&mut h, json!({}));
    assert_eq!(status["result"]["byCommandLine"], 19999, "{status}");
}

#[test]
fn a_clean_quit_closes_the_port() {
    let (mut app, asked_by) = app_with(&[]);
    app.ui.settings.external_control = true;
    control_channel::tick(&mut app, 1.0);
    control_channel::shutdown(&mut app);
    assert_eq!(asked(&asked_by), vec![Some(DEFAULT_PORT), None]);
    control_channel::shutdown(&mut app);
    assert_eq!(asked(&asked_by).len(), 2, "closing twice asks once");
}

#[test]
fn the_command_refuses_a_bad_port_or_flag() {
    let (app, asked_by) = app_with(&[]);
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.step();
    for bad in [json!({"port": 80}), json!({"port": 70000}), json!({"port": "x"}), json!({"enabled": "yes"}), json!({"port": -1})] {
        let r = external(&mut h, bad.clone());
        assert_eq!(r["ok"], false, "{bad}: {r}");
    }
    assert!(asked(&asked_by).is_empty(), "a refused change opens nothing");
    assert!(!h.app.ui.settings.external_control);
}

#[test]
fn a_build_without_a_listener_does_not_offer_it() {
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() }), [1400.0, 1000.0], 1.0);
    h.step();
    let r = external(&mut h, json!({"enabled": true}));
    assert_eq!(r["ok"], false, "{r}");
}

/// Each group heading's `?` is its own widget: two sharing a topic share an id, so they highlight together and one
/// click opens both (seen on External Control beside Immich servers).
#[test]
fn external_control_has_its_own_help_link_beside_the_immich_one() {
    let (app, _) = app_with(&[]);
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.step();
    h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "connections"}}), T);
    h.settle(T);
    let r = h.request("ui.widgets", json!({"filter": "help:"}), T);
    let ids: Vec<String> = r["result"].as_array().into_iter().flatten().filter_map(|w| w["id"].as_str().map(str::to_string)).collect();
    assert!(ids.contains(&"help:connections".to_string()), "the Immich group's link: {ids:?}");
    assert!(ids.contains(&"help:externalControl".to_string()), "External Control's own link: {ids:?}");
}

/// A wait left by failures never holds back what the user just chose: after the wait has grown, changing the port (or
/// switching off and on) is tried on the next look.
#[test]
fn a_change_of_the_setting_is_tried_at_once_even_after_repeated_failures() {
    let (mut app, asked_by) = app_with(&[DEFAULT_PORT]);
    app.ui.settings.external_control = true;
    let mut now = 10.0;
    for _ in 0..6 {
        control_channel::tick(&mut app, now);
        now += 70.0; // past any wait
    }
    now -= 70.0; // the time of the last try, whose wait is now the longest
    let tries = asked(&asked_by).len();
    assert!(tries >= 5, "it kept trying: {tries}");
    control_channel::tick(&mut app, now + 0.1);
    assert_eq!(asked(&asked_by).len(), tries, "the wait has grown to its longest: nothing yet");
    app.ui.settings.external_control_port = 20600;
    control_channel::tick(&mut app, now + 0.2);
    assert_eq!(app.control.listening, Some(20600), "the new port is tried at once, and opens");
    app.ui.settings.external_control = false;
    control_channel::tick(&mut app, now + 0.3);
    app.ui.settings.external_control_port = DEFAULT_PORT;
    app.ui.settings.external_control = true;
    control_channel::tick(&mut app, now + 0.4);
    assert_eq!(asked(&asked_by).last(), Some(&Some(DEFAULT_PORT)), "off and on again is tried at once, not after the old wait");
}
