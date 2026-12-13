//! The info overlay (file name, date, size) in Develop on a phone: it sits below the round menu button and the
//! floating Library/Develop switch, not under them.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

/// A phone held upright (not `region::set_screen_sized`: that switch is the whole process's).
const SCREEN: [f32; 2] = [412.0, 860.0];

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

#[test]
fn develop_on_a_phone_draws_the_info_overlay_below_the_top_buttons() {
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.info_overlay = crate::state::InfoOverlay::Basic;
    let mut h = Headless::new(app, SCREEN, 1.0);
    let t = Duration::from_secs(20);
    assert_eq!(h.request("engine.execute", json!({"command": "view.modernLayout", "params": {"on": true}}), t)["ok"], true);
    let first = h.app.session.visible_cloned()[0];
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first.0]}}), t)["ok"], true);
    assert!(h.click_as_user("modern:mode:develop") || rect(&h, "modern:mode:develop").is_some(), "the Develop switch is on screen");
    h.settle(Duration::from_secs(60));
    for _ in 0..5 {
        h.step();
    }
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Develop);
    let info = rect(&h, "canvas:infoOverlay").expect("the info overlay is drawn");
    for button in ["modern:menu", "modern:mode:library", "modern:mode:develop"] {
        let b = rect(&h, button).unwrap_or_else(|| panic!("{button} is drawn"));
        assert!(!info.intersects(b), "the info overlay {info:?} is under {button} {b:?}");
    }
}
