//! Headless tests of the Library grid's vertical scroll bar: it shows when the photos are taller than the
//! view, and not when they fit.

use std::time::Duration;

use egui::Rect;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn exec(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    h.settle(SETTLE);
}

fn rect(h: &Headless, id: &str) -> Rect {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("{id} on screen"))
}

/// The demo library in the Library grid, in a window of `size` points.
fn grid(size: [f32; 2], command: &str) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    exec(&mut h, "module.library", json!({}));
    exec(&mut h, command, json!({}));
    h
}

/// How wide the scroll bar is: the grid's width less its viewport's.
fn bar_width(h: &Headless) -> f32 {
    assert!(h.app.widgets.iter().any(|(w, _)| w.starts_with("thumb:")), "the grid shows photos");
    rect(h, "grid:scroll").width() - rect(h, "gridViewport").width()
}

#[test]
fn a_grid_whose_photos_fit_has_no_scroll_bar() {
    for command in ["view.photoGrid", "view.squareGrid"] {
        let h = grid([1200.0, 2400.0], command);
        assert!(bar_width(&h) < 0.5, "{command}: no scroll bar when the photos fit, {} wide", bar_width(&h));
    }
}

#[test]
fn a_grid_taller_than_the_view_has_a_scroll_bar_and_scrolls() {
    for command in ["view.photoGrid", "view.squareGrid"] {
        let mut h = grid([1200.0, 400.0], command);
        assert!(bar_width(&h) > 1.0, "{command}: a scroll bar when the photos overflow, {} wide", bar_width(&h));
        let top = |h: &Headless| h.app.widgets.iter().find(|(w, _)| w.starts_with("thumb:")).map(|(_, r)| r.top());
        let before = top(&h);
        let at = rect(&h, "grid:scroll").center();
        h.request("ui.move", json!({"x": at.x, "y": at.y}), T);
        h.request("ui.scroll", json!({"dy": -400.0}), T);
        h.settle(SETTLE);
        assert_ne!(top(&h), before, "{command}: the wheel scrolls the grid");
    }
}

#[test]
fn the_scroll_bar_follows_the_window_height() {
    let mut h = grid([1200.0, 2400.0], "view.photoGrid");
    assert!(bar_width(&h) < 0.5, "no bar in a tall window");
    h.request("ui.resize", json!({"width": 1200, "height": 400}), T);
    h.settle(SETTLE);
    assert!(bar_width(&h) > 1.0, "a bar once the window is short");
    h.request("ui.resize", json!({"width": 1200, "height": 2400}), T);
    h.settle(SETTLE);
    assert!(bar_width(&h) < 0.5, "and none again when it grows");
}

#[test]
fn showing_or_hiding_the_panels_around_the_grid_keeps_the_bar_to_overflow_only() {
    let mut h = grid([1200.0, 3600.0], "view.photoGrid");
    for command in ["view.filmstrip", "view.filterBar", "view.leftPanel", "view.rightPanel"] {
        exec(&mut h, command, json!({}));
        assert!(bar_width(&h) < 0.5, "{command}: no bar while the photos fit, {} wide", bar_width(&h));
        exec(&mut h, command, json!({}));
        assert!(bar_width(&h) < 0.5, "{command} again: no bar while the photos fit, {} wide", bar_width(&h));
    }
    // the same panels in a short window: the bar stays
    h.request("ui.resize", json!({"width": 1200, "height": 400}), T);
    h.settle(SETTLE);
    for command in ["view.filmstrip", "view.filterBar"] {
        exec(&mut h, command, json!({}));
        assert!(bar_width(&h) > 1.0, "{command}: the bar while the photos overflow, {} wide", bar_width(&h));
    }
}
