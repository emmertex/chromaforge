//! The right panel's fixes of review b64b (B4a: the footer and the sync bar, then the Remove panel).

use std::time::Duration;

use egui::{Rect, pos2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::panels::right::{self, SyncAction, sync_bar_key};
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

fn widget(h: &Headless, id: &str) -> Option<Rect> {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r)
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

/// A click on the widget `id`, with every command the frames of it ran.
fn click_logging(h: &mut Headless, id: &str) -> Vec<String> {
    let pos = widget(h, id).unwrap_or_else(|| panic!("{id} is on show")).center();
    let mut ran = Vec::new();
    h.events.push(egui::Event::PointerMoved(pos));
    h.step();
    ran.extend(h.app.frame_log.iter().cloned());
    for pressed in [true, false] {
        h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
        ran.extend(h.app.frame_log.iter().cloned());
    }
    h.step();
    ran.extend(h.app.frame_log.iter().cloned());
    ran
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

// ------------------------------------------------------------------------------------------------ #89

// #89: the table, and the two bars doing what it says in each state
#[test]
fn the_sync_bars_key_says_and_does_one_thing_per_state_in_both_layouts() {
    assert_eq!(sync_bar_key(true, false).action, SyncAction::AutoSyncOff);
    assert_eq!(sync_bar_key(true, true), sync_bar_key(true, false), "while Auto Sync is on the selection does not matter");
    assert_eq!(sync_bar_key(false, true).action, SyncAction::SyncDialog);
    assert_eq!((sync_bar_key(false, false).id, sync_bar_key(false, false).action), ("previousBar", SyncAction::PastePrevious));
    // the labels are in every catalog (a table's text is not seen by the scan of the sources)
    for l in crate::i18n::Locale::ALL.iter().filter(|l| **l != crate::i18n::Locale::En) {
        let c = catalog(l.code());
        for (auto, several) in [(true, false), (false, true), (false, false)] {
            let label = sync_bar_key(auto, several).label;
            assert!(c.contains_key(label), "{}: {label}", l.code());
        }
    }
    let mut sent = Vec::new();
    for compact in [false, true] {
        let mut per_state = Vec::new();
        for (auto, several) in [(true, false), (false, true), (false, false)] {
            let mut h = develop_panel(compact, [1400.0, 1000.0]);
            if several {
                let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
                exec(&mut h, "library.select", json!({"ids": ids}));
            }
            exec(&mut h, "develop.autoSync", json!({"on": auto}));
            for _ in 0..3 {
                h.step();
            }
            assert_eq!(h.app.session.auto_sync, auto);
            let key = sync_bar_key(auto, several);
            assert!(widget(&h, &format!("button:{}", key.id)).is_some(), "compact={compact} auto={auto} several={several}: {} is on show", key.id);
            let ran = click_logging(&mut h, &format!("button:{}", key.id));
            // what the click did: the engine commands it ran, whether Auto Sync is still on, which dialog opened
            let dialog = format!("{:?}", h.app.ui.dialog).chars().take(24).collect::<String>();
            let (command, _) = key.action.command();
            match key.action {
                SyncAction::AutoSyncOff => assert!(ran.iter().any(|c| c == command) && !h.app.session.auto_sync, "{ran:?}"),
                SyncAction::SyncDialog => assert!(dialog.contains("Sync"), "compact={compact}: the sync dialog opened, not {dialog}"),
                SyncAction::PastePrevious => assert!(ran.iter().any(|c| c == command), "compact={compact}: {command} in {ran:?}"),
            }
            per_state.push((ran.into_iter().filter(|c| c.starts_with("develop.")).collect::<Vec<_>>(), h.app.session.auto_sync, dialog));
        }
        sent.push(per_state);
    }
    assert_eq!(sent[0], sent[1], "Classic and the new look send the same commands");
}

/// The catalog (the English words as keys) of one language, the fork's messages over the base ones.
fn catalog(code: &str) -> std::collections::BTreeMap<String, String> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
    let read = |path: std::path::PathBuf| -> std::collections::BTreeMap<String, String> {
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap_or_default()
    };
    let mut messages = read(dir.join(format!("{code}.json")));
    messages.extend(read(dir.join("fork").join(format!("{code}.json"))));
    messages.extend(read(dir.join(format!("{code}-formats.json"))));
    messages
}

// ------------------------------------------------------------------------------------------------ #121

// #121: the new look's panel records its switch as the Classic one does, so the footer keeps its own where there is none
#[test]
fn develop_in_the_new_look_shows_exactly_one_auto_sync_switch() {
    // a photo on show: the panel's switch, not the footer's
    let h = develop_panel(true, [1400.0, 1000.0]);
    assert!(widget(&h, "button:autoSyncSwitch").is_some(), "the panel's switch");
    assert!(widget(&h, "toggle:autoSync").is_none(), "the footer's goes");
    // no photo: the panel draws no bar, so the footer's stays (it used to go with the panel's)
    let mut h = develop_panel(true, [1400.0, 1000.0]);
    exec(&mut h, "library.select", json!({"ids": []}));
    for _ in 0..4 {
        h.step();
    }
    assert!(h.app.session.active().is_none(), "no active photo");
    assert_eq!(h.app.ui.module, crate::module::ModuleId::Develop);
    assert!(widget(&h, "button:autoSyncSwitch").is_none(), "no panel bar without a photo");
    assert!(widget(&h, "toggle:autoSync").is_some(), "the footer's switch is the one");
    // the panel folded away: the footer's again
    let mut h = develop_panel(true, [1400.0, 1000.0]);
    exec(&mut h, "panel.right", json!({"show": false}));
    for _ in 0..3 {
        h.step();
    }
    assert!(widget(&h, "button:autoSyncSwitch").is_none() && widget(&h, "toggle:autoSync").is_some());
}
