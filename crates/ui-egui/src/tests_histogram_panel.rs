//! The histogram panel's own toggles (issue #2097): folding it to a bar, floating it in a window of its
//! own, the second histogram's button, and Window ▸ Second Histogram's list of modes.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::menubar::MenuNode;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn edit_panel() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let id = h.app.session.visible_cloned()[0].0;
    let r = h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [id]}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit", "histogram": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

/// The Compact layout, where the bar is (Classic has a header: `tests_histogram_header`).
fn compact(h: &mut Headless) {
    h.app.run("view.compactLayout", json!({"on": true})).expect("Compact");
    h.settle(SETTLE);
}

fn on_screen(h: &Headless, id: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == id)
}

#[test]
fn the_histogram_folds_to_a_bar_and_unfolds_from_it() {
    let mut h = edit_panel();
    compact(&mut h);
    assert!(on_screen(&h, "histogram:plot"), "the histogram is drawn");
    assert!(h.click_as_user("histogram:fold"), "the fold chevron is on screen");
    assert!(!h.app.ui.histogram, "the chevron folded the histogram");
    assert!(!on_screen(&h, "histogram:plot"), "no histogram drawn while folded");
    let bar = h.app.widgets.iter().find(|(w, _)| w == "histogram:bar").map(|(_, r)| *r).expect("the folded bar");
    assert!(bar.height() < 40.0, "the folded histogram leaves only a slim bar: {bar:?}");
    assert!(h.click_as_user("histogram:bar"));
    assert!(h.app.ui.histogram, "a click on the bar unfolded it");
    assert!(on_screen(&h, "histogram:plot"));
}

#[test]
fn the_second_histogram_button_toggles_it() {
    let mut h = edit_panel();
    assert!(h.app.ui.histogram_second.is_empty());
    assert!(h.click_as_user("histogram:second"));
    assert_eq!(h.app.ui.histogram_second, "parade", "the button shows the second histogram (RGB Parade first)");
    assert!(on_screen(&h, "histogram2"));
    assert!(h.click_as_user("histogram:second"));
    assert!(h.app.ui.histogram_second.is_empty(), "and hides it again");
    assert!(!on_screen(&h, "histogram2"));
}

#[test]
fn the_histogram_floats_in_a_window_and_docks_again() {
    let mut h = edit_panel();
    compact(&mut h);
    assert!(h.click_as_user("histogram:float"));
    assert!(h.app.ui.histogram_floating, "the float button floated it");
    h.settle(SETTLE);
    assert!(on_screen(&h, "window:histogram"), "the histogram has a window of its own");
    assert!(on_screen(&h, "histogram:bar"), "the panel keeps a bar to dock it");
    let window = h.app.widgets.iter().find(|(w, _)| w == "window:histogram").map(|(_, r)| *r).expect("window");
    let plot = h.app.widgets.iter().find(|(w, _)| w == "histogram:plot").map(|(_, r)| *r).expect("the floating plot");
    assert!(window.intersects(plot), "the histogram is drawn in the window: {window:?} {plot:?}");
    assert!(h.click_as_user("histogram:bar"));
    assert!(!h.app.ui.histogram_floating, "a click on the bar docked it");
    assert!(!on_screen(&h, "window:histogram"));
    assert!(on_screen(&h, "histogram:plot"));
}

#[test]
fn the_float_command_sets_toggles_and_rejects_junk() {
    let mut h = edit_panel();
    h.app.ui.histogram = false;
    let out = h.app.run("view.histogram.float", json!({"on": true})).expect("on");
    assert_eq!(out["on"], true);
    assert!(h.app.ui.histogram_floating && h.app.ui.histogram, "floating it shows it");
    assert_eq!(h.app.run("view.histogram.float", json!({})).expect("a toggle")["on"], false);
    assert!(!h.app.ui.histogram_floating);
    for bad in [json!({"on": "yes"}), json!({"on": 1})] {
        assert!(h.app.run("view.histogram.float", bad).is_err());
    }
    assert!(!h.app.ui.histogram_floating, "junk changed nothing");
}

#[test]
fn window_second_histogram_lists_every_mode() {
    let mut h = edit_panel();
    h.app.run("view.histogram.second", json!({"mode": "waveform"})).expect("a mode");
    let window = crate::menubar::menu_bar(&h.app).into_iter().find(|(t, _)| t == "Window").expect("Window menu").1;
    let children = window
        .iter()
        .find_map(|n| match n {
            MenuNode::Submenu { label, children } if label == "Second Histogram" => Some(children.clone()),
            _ => None,
        })
        .expect("Window ▸ Second Histogram");
    let items: Vec<(&str, Option<bool>, String)> = children
        .iter()
        .filter_map(|n| match n {
            MenuNode::Item { id, label, checked, params, .. } if id == "view.histogram.second" => {
                Some((label.as_str(), *checked, params["mode"].as_str().unwrap_or_default().to_string()))
            }
            _ => None,
        })
        .collect();
    let modes: Vec<&str> = items.iter().map(|(_, _, m)| m.as_str()).collect();
    for m in lcc_raster::HistogramMode::ALL {
        assert!(modes.contains(&m.name()), "{} listed: {modes:?}", m.name());
    }
    assert!(modes.contains(&"off"), "None listed: {modes:?}");
    let checked: Vec<&str> = items.iter().filter(|(_, c, _)| *c == Some(true)).map(|(_, _, m)| m.as_str()).collect();
    assert_eq!(checked, ["waveform"], "the current mode is ticked");
}
