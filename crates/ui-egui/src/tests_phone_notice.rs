//! The notice dialogs ("Catalog upgraded") on a phone's narrow screen: the card fits the screen, a long path in
//! the text breaks across lines instead of widening it, and a tall text scrolls.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

/// A phone held upright, 412 dp wide (not `region::set_screen_sized`: that switch is the whole process's).
const SCREEN: [f32; 2] = [412.0, 860.0];

fn phone() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, SCREEN, 1.0);
    let r = h.request("engine.execute", json!({"command": "view.modernLayout", "params": {"on": true}}), Duration::from_secs(20));
    assert_eq!(r["ok"], true, "{r}");
    h.settle(Duration::from_secs(60));
    h
}

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

#[test]
fn the_upgrade_notice_fits_a_phone_screen_and_wraps_its_long_path() {
    let mut h = phone();
    let path = format!(
        "/storage/emulated/0/Android/data/org.example.app/files/{}/catalog-before-upgrade-v25",
        "very-long-folder-name-without-spaces".repeat(3)
    );
    h.app.notices.push(format!(
        "{} to v29, so older versions can't open it. A copy is kept, unchanged, in {path}. It is safe to delete.",
        lcc_engine::library::UPGRADE_NOTICE_START
    ));
    h.settle(Duration::from_secs(10));
    for _ in 0..5 {
        h.step();
    }
    let body = rect(&h, "dialog:body").expect("the notice is shown");
    assert!(body.left() >= 0.0 && body.right() <= SCREEN[0], "the text {body:?} is within the {} dp screen", SCREEN[0]);
    assert!(body.height() > 100.0, "the long path wrapped onto lines: {body:?}");
    let ok = rect(&h, "button:noticeOk").expect("OK is shown");
    assert!(ok.left() >= 0.0 && ok.right() <= SCREEN[0] && ok.bottom() <= SCREEN[1], "OK {ok:?} is on screen");
}
