//! The commands that stayed when the quick settings bar went (Show changes, Zoom to Eye, hiding the eye strip), and the
//! footer's Eye Focus switch that blinks when the strip is hidden.

use serde_json::json;

use crate::panels::footer_table::FLASH_SECS;
use crate::tests_classic::T;
use crate::tests_footer_switches::open;

fn frames(h: &mut crate::headless::Headless, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

#[test]
fn hiding_the_eye_strip_makes_the_footers_eye_switch_blink_twice_then_stop() {
    for compact in [false, true] {
        let mut h = open(compact, "library", "detail");
        h.app.ui.eye_focus = true;
        frames(&mut h, 2);
        assert!(!h.app.footer_flash.running(), "no blink before the strip is hidden (compact {compact})");
        let r = h.request("engine.execute", json!({"command": "view.dismissEyeFocus"}), T);
        assert_eq!(r["ok"], true, "{r}");
        assert!(!h.app.eye_focus_on(), "the strip is off");
        // sample the blink through its 1.6 s: lit twice, dark between and after
        let mut lit = Vec::new();
        for _ in 0..(FLASH_SECS * 60.0) as usize + 4 {
            h.step();
            lit.push(h.app.footer_flash.level_for_tests() > 0.5);
        }
        let rises = lit.windows(2).filter(|w| !w[0] && w[1]).count();
        assert_eq!(rises, 2, "two blinks (compact {compact}): {lit:?}");
        assert!(!h.app.footer_flash.running(), "and it stops (compact {compact})");
        assert!(!lit.last().copied().unwrap_or(true), "dark at the end");
    }
}

#[test]
fn the_commands_that_stayed_reject_bad_requests() {
    let mut h = open(false, "library", "detail");
    let r = h.request("engine.execute", json!({"command": "view.zoomToEye", "params": {"index": -1}}), T);
    assert_eq!(r["ok"], false, "{r}");
    let r = h.request("engine.execute", json!({"command": "view.zoomToEye"}), T);
    assert_eq!(r["ok"], false, "no eyes found yet: {r}");
    let r = h.request("engine.execute", json!({"command": "view.changeOverlay", "params": {"on": "yes"}}), T);
    assert_eq!(r["ok"], false, "{r}");
}

#[test]
fn the_quick_settings_command_is_gone_and_a_script_that_calls_it_gets_an_error() {
    let mut h = open(false, "library", "detail");
    let r = h.request("engine.execute", json!({"command": "view.quickSettings"}), T);
    assert_eq!(r["ok"], false, "{r}");
}
