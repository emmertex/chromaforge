//! The right panel's fixes of review b64b (B4a: the footer and the sync bar, then the Remove panel).

use std::time::Duration;

use egui::{Rect, pos2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::panels::right;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn app() -> LccApp {
    LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() })
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
    r["result"].clone()
}

/// The Develop module over the demo photo, in the Classic layout or the new look (Compact - Dense).
fn develop_panel(compact: bool, size: [f32; 2]) -> Headless {
    let mut a = app();
    a.ui.settings.compact_layout = compact;
    let mut h = Headless::new(a, size, 1.0);
    h.settle(SETTLE);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "module.develop", json!({}));
    exec(&mut h, "panel.right", json!({"show": true}));
    for _ in 0..3 {
        h.step();
    }
    h
}

// ------------------------------------------------------------------------------------------------ #88

// #88: the footer taller than the panel, or numbers a layout turned into NaN, never panic the page (f32::clamp does)
#[test]
fn a_footer_taller_than_the_panel_leaves_the_body_no_height_and_no_panic() {
    let panel = Rect::from_min_max(pos2(0.0, 100.0), pos2(300.0, 130.0));
    // a footer 44 tall in a panel 30 tall: it is cut to the panel, the body above it is empty
    let footer = right::footer_rect(panel, 44.0);
    assert_eq!(footer, panel);
    let body = Rect::from_min_max(panel.min, pos2(panel.right(), footer.top()));
    assert_eq!(body.height(), 0.0);
    // the pinned part reaches below the body: the cut stays in the body
    let cut = right::below_pinned(body, 500.0);
    assert!(cut.top() >= body.top() && cut.top() <= body.bottom().max(body.top()) && cut.height() >= 0.0, "{cut:?}");
    // below, at and above the bottom of a body that has height
    let body = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 200.0));
    for (pinned, top) in [(-5.0, 0.0), (0.0, 0.0), (80.0, 80.0), (200.0, 200.0), (200.5, 200.0), (1.0e9, 200.0)] {
        let cut = right::below_pinned(body, pinned);
        assert_eq!((cut.top(), cut.bottom()), (top, 200.0), "pinned at {pinned}");
    }
    // a body whose bottom is above its top (a window shorter than what is pinned over it) and hostile numbers
    let inverted = Rect::from_min_max(pos2(0.0, 50.0), pos2(300.0, 10.0));
    for pinned in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, 30.0, 1.0e30, f32::MAX] {
        let cut = right::below_pinned(inverted, pinned);
        assert!(cut.height() >= 0.0 || cut.height().is_nan(), "{pinned}: {cut:?}");
        let _ = right::below_pinned(Rect::from_min_max(pos2(f32::NAN, f32::NAN), pos2(f32::NAN, f32::NAN)), pinned);
        let _ = right::below_pinned(Rect::from_min_max(pos2(f32::INFINITY, 0.0), pos2(0.0, f32::NEG_INFINITY)), pinned);
    }
    for bar in [0.0, 44.0, f32::NAN, f32::INFINITY, -3.0, f32::MAX] {
        let _ = right::footer_rect(panel, bar);
        let _ = right::footer_rect(Rect::from_min_max(pos2(f32::NAN, 0.0), pos2(1.0, f32::NAN)), bar);
    }
}

// #88, through the whole panel: a window barely taller than the footer, in both layouts
#[test]
fn the_develop_panel_draws_in_a_window_shorter_than_its_footer() {
    for compact in [false, true] {
        for height in [60.0, 120.0, 200.0] {
            let mut h = develop_panel(compact, [1400.0, 1000.0]);
            h.size = egui::vec2(700.0, height);
            for _ in 0..4 {
                h.step();
            }
        }
    }
}
