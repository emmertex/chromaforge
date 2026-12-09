//! Settings ▸ Interface ▸ Click through (macOS): the setting, its command
//! `app.backgroundClicks`, and that the host is told when it changes. Whether AppKit then drops the
//! activating click is `lcc-firstclick`'s, and only a real window shows it.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::AppSettings;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

/// A demo app whose host records each background-click choice it is given.
fn demo() -> (Headless, Arc<Mutex<Vec<bool>>>) {
    let told = Arc::new(Mutex::new(Vec::new()));
    let seen = told.clone();
    let services = Services {
        png: None,
        background_clicks: Some(Box::new(move |accept| {
            seen.lock().unwrap().push(accept);
            Ok(())
        })),
        ..Default::default()
    };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    h.step();
    (h, told)
}

fn clicks(h: &mut Headless, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": "app.backgroundClicks", "params": params}), T);
    h.step();
    h.step();
    r
}

#[test]
fn only_bringing_the_window_forward_is_the_default_on_macos_and_the_choice_is_saved() {
    let macos = cfg!(target_os = "macos");
    assert_eq!(AppSettings::default().accept_background_clicks, !macos, "macOS only brings the window forward; elsewhere the click acts");
    let s: AppSettings = serde_json::from_str("{}").unwrap();
    assert_eq!(s.accept_background_clicks, !macos, "settings saved before the choice existed get the default");
    // a choice already made is kept, whichever way it went
    for choice in [true, false] {
        let j = serde_json::to_value(AppSettings { accept_background_clicks: choice, ..Default::default() }).unwrap();
        assert_eq!(j["acceptBackgroundClicks"], choice);
        let s: AppSettings = serde_json::from_value(j).unwrap();
        assert_eq!(s.accept_background_clicks, choice, "the choice reads back");
    }
    let s: AppSettings = serde_json::from_str(r#"{"acceptBackgroundClicks": true}"#).unwrap();
    assert!(s.accept_background_clicks, "settings that stored the old default are left as they are");
}

#[test]
fn the_host_is_told_the_choice_at_start_and_on_each_change() {
    let (mut h, told) = demo();
    let start = h.app.ui.settings.accept_background_clicks;
    assert_eq!(*told.lock().unwrap(), [start], "the saved choice, once, at start");
    h.app.ui.settings.accept_background_clicks = !start;
    for _ in 0..3 {
        h.step();
    }
    assert_eq!(*told.lock().unwrap(), [start, !start], "a change is passed on once");
}

#[test]
fn a_host_that_has_no_window_yet_is_asked_again_until_it_has_one() {
    let tries = Arc::new(Mutex::new(Vec::new()));
    let seen = tries.clone();
    let services = Services {
        png: None,
        background_clicks: Some(Box::new(move |accept| {
            let mut seen = seen.lock().unwrap();
            seen.push(accept);
            if seen.len() < 3 { Err("the app has no window of its own yet".into()) } else { Ok(()) }
        })),
        ..Default::default()
    };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let start = h.app.ui.settings.accept_background_clicks;
    for _ in 0..10 {
        h.step();
    }
    assert_eq!(*tries.lock().unwrap(), [start], "frames that come at once don't use up the tries");
    for _ in 0..120 {
        h.step();
    }
    assert_eq!(*tries.lock().unwrap(), [start; 3], "asked again after a moment until it worked, then not again");
}

#[test]
fn a_host_that_never_works_is_given_up_on() {
    let tries = Arc::new(Mutex::new(0u32));
    let seen = tries.clone();
    let services = Services {
        png: None,
        background_clicks: Some(Box::new(move |_| {
            *seen.lock().unwrap() += 1;
            Err("the window's view doesn't decide first clicks itself".into())
        })),
        ..Default::default()
    };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    for _ in 0..600 {
        h.step();
    }
    let n = *tries.lock().unwrap();
    assert!((10..=30).contains(&n), "tried again for a few seconds, but not for ever: {n}");
    for _ in 0..120 {
        h.step();
    }
    assert_eq!(*tries.lock().unwrap(), n, "and no more once it gave up");
}

#[cfg(target_os = "macos")]
#[test]
fn the_command_sets_reports_and_rejects_bad_values() {
    let (mut h, told) = demo();
    let r = clicks(&mut h, json!({"accept": true}));
    assert_eq!(r["result"]["accept"], true, "{r}");
    assert_eq!(told.lock().unwrap().last(), Some(&true), "the host follows the command");
    let r = clicks(&mut h, json!({"accept": false}));
    assert_eq!(r["result"]["accept"], false, "{r}");
    assert!(!h.app.ui.settings.accept_background_clicks);
    assert_eq!(told.lock().unwrap().last(), Some(&false), "and follows it back");
    let r = clicks(&mut h, json!({}));
    assert_eq!(r["result"]["accept"], false, "without accept it reports the choice: {r}");
    let r = clicks(&mut h, json!({"accept": "no"}));
    assert_eq!(r["ok"], false, "a value that isn't true or false is an error: {r}");
    assert!(!h.app.ui.settings.accept_background_clicks, "and changes nothing");
    let r = clicks(&mut h, json!({"accept": true}));
    assert_eq!(r["result"]["accept"], true, "{r}");
}

#[cfg(target_os = "macos")]
#[test]
fn the_settings_row_chooses_only_bringing_the_window_forward() {
    let (mut h, told) = demo();
    h.app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "interface".into() });
    h.step();
    assert!(!h.app.ui.settings.accept_background_clicks, "Only bring to front is chosen at first");
    crate::settings_screen::reveal(&mut h, "button:settingsBackgroundClicks-0");
    let r = h.request("ui.clickWidget", json!({"id": "button:settingsBackgroundClicks-0"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(h.app.ui.settings.accept_background_clicks, "Bring to front and click");
    assert_eq!(told.lock().unwrap().last(), Some(&true));
    let r = h.request("ui.clickWidget", json!({"id": "button:settingsBackgroundClicks-1"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    h.step();
    assert!(!h.app.ui.settings.accept_background_clicks, "Only bring to front");
    assert_eq!(told.lock().unwrap().last(), Some(&false));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn the_choice_is_macos_only() {
    let (mut h, _) = demo();
    let r = clicks(&mut h, json!({"accept": false}));
    assert_eq!(r["ok"], false, "other systems always pass the click on: {r}");
    assert!(h.app.ui.settings.accept_background_clicks);
    h.app.ui.dialog = Some(crate::state::Dialog::Settings { tab: "interface".into() });
    for _ in 0..3 {
        h.step();
    }
    assert!(!h.app.widgets.iter().any(|(w, _)| w.starts_with("button:settingsBackgroundClicks-")), "no Settings row");
}
