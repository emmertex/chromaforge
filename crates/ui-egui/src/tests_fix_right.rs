//! The right panel's fixes of review b64b (B4a: the footer and the sync bar, then the Remove panel).

use std::time::Duration;

use egui::{Rect, pos2};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::panels::right::{self, CableResult, DustResult, SELECT_WAYS, SpotKey, SyncAction, UprightNote, sync_bar_key};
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

/// A click on the widget `id`, with every command the frames of it ran. (The panel may still be settling when the click is
/// asked for: the widget is waited for until it stops moving.)
fn click_logging(h: &mut Headless, id: &str) -> Vec<String> {
    let mut at = widget(h, id).unwrap_or_else(|| panic!("{id} is on show"));
    for _ in 0..60 {
        h.step();
        let now = widget(h, id).unwrap_or_else(|| panic!("{id} is on show"));
        if now == at {
            break;
        }
        at = now;
    }
    let pos = at.center();
    let mut ran = Vec::new();
    h.events.push(egui::Event::PointerMoved(pos));
    for _ in 0..2 {
        h.step();
        ran.extend(h.app.frame_log.iter().cloned());
    }
    for pressed in [true, false] {
        h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
        ran.extend(h.app.frame_log.iter().cloned());
    }
    h.step();
    ran.extend(h.app.frame_log.iter().cloned());
    ran
}

// a second layout pass of a frame runs `logic` again: what the first pass ran is still in the frame's log
#[test]
fn a_frame_laid_out_twice_keeps_what_ran_in_it() {
    let mut h = Headless::new(app(), [800.0, 600.0], 1.0);
    let mut passes = 0;
    let app = &mut h.app;
    h.view.run(egui::RawInput::default(), |ui| {
        app.logic(ui.ctx());
        if passes == 0 {
            app.note_ran("spot.findDust");
            ui.ctx().request_discard("a second pass");
        }
        passes += 1;
    });
    assert_eq!(passes, 2, "the frame was laid out twice");
    assert!(app.frame_log.iter().any(|c| c == "spot.findDust"), "{:?}", app.frame_log);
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

/// The catalog (the English words as keys) of one language, plain and format messages.
fn catalog(code: &str) -> std::collections::BTreeMap<String, String> {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("locales");
    let read = |path: std::path::PathBuf| -> std::collections::BTreeMap<String, String> {
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).unwrap_or_default()
    };
    let mut messages = read(dir.join(format!("{code}.json")));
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

// ================================================================================================ B4a-3: the Remove panel

/// The Remove panel of the demo photo on the photo (the loupe), in the layout asked for.
fn remove_panel(compact: bool) -> Headless {
    let mut a = app();
    a.ui.settings.compact_layout = compact;
    remove_panel_of(a)
}

fn remove_panel_of(a: LccApp) -> Headless {
    let mut h = Headless::new(a, [1200.0, 1000.0], 1.0);
    h.settle(SETTLE);
    let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.remove", json!({}));
    // (the pointer is somewhere before the first click, and the panel's layout has settled)
    h.events.push(egui::Event::PointerMoved(egui::pos2(5.0, 5.0)));
    for _ in 0..8 {
        h.step();
    }
    h
}

fn develop_of(h: &Headless) -> lcc_develop::DevelopSettings {
    let id = h.app.session.active().expect("active photo");
    (*h.app.session.develop_of(id).unwrap_or_default()).clone()
}

fn add_spots(h: &mut Headless, n: usize) {
    for i in 0..n {
        exec(h, "spot.add", json!({"mode": "remove", "points": [[0.2 + 0.1 * i as f64, 0.3]]}));
    }
    for _ in 0..2 {
        h.step();
    }
}

/// The ids the double-click on the name of slider `id` ran.
fn double_click_label(h: &mut Headless, id: &str) -> Vec<String> {
    let at = widget(h, &format!("sliderLabel:{id}")).unwrap_or_else(|| panic!("{id} has no name on show")).left_center() + egui::vec2(6.0, 0.0);
    let mut ran = Vec::new();
    h.events.push(egui::Event::PointerMoved(egui::pos2(2.0, 2.0)));
    for _ in 0..30 {
        h.step();
    }
    let mut steps = vec![vec![egui::Event::PointerMoved(at)]];
    for pressed in [true, false, true, false] {
        steps.push(vec![egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE }]);
    }
    steps.push(vec![]);
    for events in steps {
        h.events.extend(events);
        h.step();
        ran.extend(h.app.frame_log.iter().cloned());
    }
    ran
}

/// Whether the widget named `name` is disabled for a screen reader: the last word of the tree updates over `steps` frames
/// (an update holds only what changed).
fn disabled_after(h: &mut Headless, name: &str, steps: usize) -> Option<bool> {
    let mut seen = None;
    for _ in 0..steps {
        h.step();
        if let Some(update) = &h.view.access {
            seen = update.nodes.iter().find(|(_, n)| n.label() == Some(name)).map(|(_, n)| n.is_disabled()).or(seen);
        }
    }
    seen
}

/// A scanner's RGBI TIFF imported: a photo with an infrared pass, decoded once.
fn infrared_app() -> LccApp {
    let dir = lcc_testkit::TempDir::new("lc-b4a-infrared");
    let path = dir.join("scan.tif");
    let px = |x: u32, y: u32| {
        let speck = (x as i64 - 80).pow(2) + (y as i64 - 60).pow(2) <= 4;
        if speck { vec![4000u16, 3000, 2000, 3000] } else { vec![30000, 25000, 20000, 42000] }
    };
    std::fs::write(&path, lcc_testkit::tiff16(320, 240, 4, "VueScan 9 x64 (9.8.52)", None, px)).expect("write the scan");
    let mut s = lcc_engine::Session::new().with_fs();
    s.open_library(dir.join("lib"), false).expect("a library");
    s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).expect("import the scan");
    let id = s.active().expect("the scan is active");
    let _ = s.source_now(id, lcc_engine::SourceLevel::Preview).expect("decode the scan");
    assert!(s.source_info(id).infrared.is_some(), "the pass is kept with the source");
    // (the folder stays: the photo is read from it again if the source is evicted)
    std::mem::forget(dir);
    LccApp::new(s, Services { png: None, ..Default::default() })
}

// #98 #93: the Infrared Dust Removal block, and the View chosen in it, are not lost when the decode cache drops the source
#[test]
fn the_infrared_block_stays_when_the_decode_cache_drops_the_source() {
    for compact in [false, true] {
        let mut a = infrared_app();
        a.ui.settings.compact_layout = compact;
        a.ui.film_dust_view = 1;
        let mut h = remove_panel_of(a);
        assert!(widget(&h, "checkbox:filmDustRemove").is_some(), "compact {compact}: the block is shown for a photo with an infrared pass");
        assert_eq!(h.app.ui.film_dust_view, 1);
        // the decode cache needs room: the source (and its facts) goes
        h.app.session.media.clear_sources();
        let id = h.app.session.active().expect("active");
        assert!(h.app.session.source_info(id).infrared.is_none(), "the facts went with the source");
        h.step();
        assert!(widget(&h, "checkbox:filmDustRemove").is_some(), "compact {compact}: the block stays");
        assert_eq!(h.app.ui.film_dust_view, 1, "compact {compact}: the chosen View stays");
    }
    // a photo with no pass shows no block, and its View is put back
    let mut h = remove_panel(false);
    h.app.ui.film_dust_view = 2;
    h.step();
    assert!(widget(&h, "checkbox:filmDustRemove").is_none());
    assert_eq!(h.app.ui.film_dust_view, 0);
}

// #95: the replies the Remove buttons read, from the engine's own output
#[test]
fn the_remove_buttons_read_the_engines_replies_as_typed_results() {
    let mut s = lcc_engine::Session::with_demo();
    // Remove Dust on the one active photo: how many spots it added
    let one = s.execute("spot.findDust", &json!({})).expect("Remove Dust on one photo");
    let single = DustResult::read(&one).expect("a single photo's answer");
    assert!(matches!(single, DustResult::Single { .. }), "{one}");
    assert_eq!(single, DustResult::Single { added: one["added"].as_u64().expect("added") });
    // on a selection: the job
    let ids: Vec<u64> = s.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let batch = s.execute("spot.findDust", &json!({"ids": ids, "wait": true})).expect("Remove Dust on two photos");
    assert_eq!(DustResult::read(&batch), Ok(DustResult::Batch { total: 2 }), "{batch}");
    // cables: how many it made spots of; none found is an error of the command, not a reply of 0
    match s.execute("spot.cableDetect", &json!({})) {
        Ok(reply) => assert_eq!(CableResult::read(&reply), Ok(CableResult { found: reply["found"].as_u64().expect("found") }), "{reply}"),
        Err(e) => assert!(e.to_string().contains("no cables"), "{e}"),
    }
    // Upright says why a mode could not do what it says, or nothing
    let reply = s.execute("geometry.upright", &json!({"mode": "off"})).expect("Upright off");
    assert_eq!(UprightNote::read(&reply), UprightNote(None), "{reply}");
    assert_eq!(UprightNote::read(&json!({"mode": "level", "note": "No level correction: x"})), UprightNote(Some("No level correction: x".into())));
}

// #95: a reply of another shape is an error that is said, never a "no dust" or "0 cables"
#[test]
fn a_reply_the_remove_buttons_cannot_read_is_an_error_not_zero() {
    use serde_json::Value::Null;
    for odd in
        [Null, json!({}), json!([]), json!("added"), json!({"added": -1}), json!({"added": 1.5}), json!({"added": "3"}), json!({"added": null})]
    {
        assert!(DustResult::read(&odd).is_err(), "{odd}");
    }
    for odd in [
        json!({"what": "removeDust"}),
        json!({"what": "removeDust", "total": -2}),
        json!({"what": "removeDust", "total": "2"}),
        json!({"what": "pixels", "total": 3}),
        json!({"what": 7, "total": 3}),
        json!({"what": Null, "total": 3}),
    ] {
        assert!(DustResult::read(&odd).is_err(), "{odd}");
    }
    // the single reply wins over nothing; the job's own "added" does not stand for a single photo's
    assert_eq!(DustResult::read(&json!({"added": 0})), Ok(DustResult::Single { added: 0 }));
    assert_eq!(DustResult::read(&json!({"what": "removeDust", "total": 0, "added": 9})), Ok(DustResult::Batch { total: 0 }));
    for odd in [Null, json!({}), json!({"found": -1}), json!({"found": "1"}), json!({"found": 1.5}), json!({"found": null})] {
        assert!(CableResult::read(&odd).is_err(), "{odd}");
    }
    assert_eq!(CableResult::read(&json!({"found": 3, "lengths": [], "size": [1, 1]})), Ok(CableResult { found: 3 }));
    for odd in [Null, json!({}), json!({"note": 4}), json!({"note": null}), json!([])] {
        assert_eq!(UprightNote::read(&odd), UprightNote(None), "{odd}");
    }
}

// #96: Remove Dust is shown disabled, and says why, while a sensor job runs; no command either
#[test]
fn remove_dust_is_disabled_while_a_sensor_job_runs_in_both_looks() {
    for compact in [false, true] {
        let mut a = app();
        a.ui.settings.compact_layout = compact;
        let mut h = Headless::new(a, [1200.0, 1000.0], 1.0);
        h.view.ctx.enable_accesskit();
        h.settle(SETTLE);
        let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
        assert_eq!(r["ok"], true, "{r}");
        exec(&mut h, "panel.remove", json!({}));
        assert_eq!(disabled_after(&mut h, "Remove Dust", 4), Some(false), "compact {compact}: free to use");
        let mut job = lcc_engine::cmd::sensor::SensorJob::default();
        (job.what, job.total) = ("pixels", 3);
        h.app.session.sensor_job = Some(std::sync::Arc::new(job));
        assert_eq!(disabled_after(&mut h, "Remove Dust", 3), Some(true), "compact {compact}: disabled while the job runs");
        let ran = click_logging(&mut h, "button:findDust");
        assert!(!ran.iter().any(|c| c == "spot.findDust"), "compact {compact}: {ran:?}");
        if let Some(job) = &h.app.session.sensor_job {
            job.finished.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        assert_eq!(disabled_after(&mut h, "Remove Dust", 3), Some(false), "compact {compact}: free again when it ends");
    }
}

// a slow frame is reported without emptying the log of what ran in it
#[test]
fn a_slow_frame_keeps_what_ran_in_it() {
    let mut a = app();
    a.note_ran("spot.findDust");
    a.perf.update_ms = 10_000.0;
    a.note_slow_frame(100);
    assert!(a.frame_log.iter().any(|c| c == "spot.findDust"), "what ran in a slow frame can still be read: {:?}", a.frame_log);
}

// #97: both looks' Special section does the same: the cable brush, Visualize Spots, Remove Dust and the Threshold slider
#[test]
fn the_two_looks_special_sections_do_the_same_things() {
    let mut seen = Vec::new();
    for compact in [false, true] {
        let mut h = remove_panel(compact);
        h.app.ui.tool = "remove".into();
        h.app.ui.remove_tool = "heal".into();
        click_logging(&mut h, "button:cableBrush");
        let on = h.app.ui.tool.clone();
        click_logging(&mut h, "button:cableBrush");
        let off = (h.app.ui.tool.clone(), h.app.session.active_spot);
        let was = h.app.ui.visualize_spots;
        click_logging(&mut h, "checkbox:visualizeSpots");
        let visualize = h.app.ui.visualize_spots != was;
        h.app.ui.visualize_spots = true;
        h.step();
        let ran = click_logging(&mut h, "button:findDust");
        exec(&mut h, "ui.setValue", json!({"id": "ui.spotsThreshold", "value": 80.0}));
        h.step();
        let ran_reset = double_click_label(&mut h, "ui.spotsThreshold");
        seen.push((
            on,
            off,
            visualize,
            ran.iter().filter(|c| c.starts_with("spot.")).cloned().collect::<Vec<_>>(),
            ran_reset.iter().filter(|c| *c == "ui.setValue").count() > 0,
            h.app.ui.spots_threshold,
        ));
    }
    assert_eq!(seen[0], seen[1], "Classic and the new look: the same tool, spot commands and Threshold");
    assert_eq!(seen[0].0, "cable");
    assert_eq!(seen[0].1.0, "heal", "put down, the brush gives back the tool in hand");
    assert!(seen[0].2 && seen[0].3.contains(&"spot.findDust".to_string()) && seen[0].4, "{:?}", seen[0]);
    assert_eq!(seen[0].5, 50.0, "a double click is back at the default");
}

// #100: every mode of a spot has one tool key and one name, and the Remove tool row says the same
#[test]
fn every_spot_mode_has_a_tool_key_and_a_name_the_tool_row_agrees_with() {
    let mut keys = std::collections::BTreeSet::new();
    for mode in right::SPOT_MODES {
        assert!(keys.insert(right::spot_tool_key(mode)), "{mode:?}: a key of its own");
        assert!(!right::spot_mode_label(mode).is_empty());
        // `spot.update {mode}` takes the same word
        let spoken = serde_json::to_value(mode).expect("a mode serialises");
        assert_eq!(spoken, json!(right::spot_tool_key(mode)), "{mode:?}");
    }
    assert_eq!(keys.len(), 7);
    for (_, label, key, _) in right::REMOVE_MODES {
        let mode = right::SPOT_MODES.iter().find(|m| right::spot_tool_key(**m) == key).unwrap_or_else(|| panic!("the tool row's {key} is a mode"));
        assert_eq!(right::spot_mode_label(*mode), label, "{key}");
    }
    for l in crate::i18n::Locale::ALL.iter().filter(|l| **l != crate::i18n::Locale::En) {
        let c = catalog(l.code());
        for mode in right::SPOT_MODES {
            assert!(c.contains_key(right::spot_mode_label(mode)), "{}: {}", l.code(), right::spot_mode_label(mode));
        }
    }
}

// #102: the count of spots is worded once, in both looks
#[test]
fn the_classic_panel_counts_the_spots_in_the_new_looks_words() {
    for (n, want) in [(1usize, "1 spot on this photo"), (3, "3 spots on this photo")] {
        let mut h = remove_panel(false);
        add_spots(&mut h, n);
        let texts = h.painted_text();
        assert!(texts.iter().any(|t| t == want), "{want:?} in {texts:?}");
        assert!(!texts.iter().any(|t| t.contains("spot(s) on this photo")), "{texts:?}");
    }
}

// #103 #150: the Remove sliders' range and defaults are the engine's, in every place that holds a copy
#[test]
fn the_remove_sliders_are_the_engines_range_and_defaults() {
    use lcc_engine::cmd::SPOT_SIZE;
    let def = lcc_develop::Spot::default();
    let [size, feather, opacity] = right::remove_sliders();
    assert_eq!((size.spec.min, size.spec.max), (SPOT_SIZE.0 * right::REMOVE_SIZE_SCALE, SPOT_SIZE.1 * right::REMOVE_SIZE_SCALE));
    assert_eq!(size.spec.default, def.size * right::REMOVE_SIZE_SCALE);
    assert_eq!((feather.spec.min, feather.spec.max, feather.spec.default), (0.0, 100.0, def.feather));
    assert_eq!((opacity.spec.min, opacity.spec.max, opacity.spec.default), (0.0, 100.0, def.opacity));
    // the panel's own starting values, and what `ui.setValue` holds them to
    let ui = crate::state::UiState::default();
    assert!(((size.of_panel)(&ui) - size.spec.default).abs() < 1e-3, "{} vs {}", (size.of_panel)(&ui), size.spec.default);
    assert_eq!((feather.of_panel)(&ui), feather.spec.default);
    assert_eq!((opacity.of_panel)(&ui), opacity.spec.default);
    let mut h = Headless::new(app(), [800.0, 600.0], 1.0);
    for (id, value, shown) in [
        ("ui.removeSize", 1.0e6, SPOT_SIZE.1 * 1000.0),
        ("ui.removeSize", -4.0, SPOT_SIZE.0 * 1000.0),
        ("ui.removeFeather", 500.0, 100.0),
        ("ui.removeOpacity", -1.0, 0.0),
    ] {
        let r = exec(&mut h, "ui.setValue", json!({"id": id, "value": value}));
        assert!((r["value"].as_f64().expect("a number") - shown).abs() < 1e-6, "{id}: {r}");
    }
    assert_eq!(h.app.ui.remove_size, SPOT_SIZE.0 as f32, "the last value set, held to the range");
    // a slider of a selected spot reads the spot's own value, the scale included
    let sp = lcc_develop::Spot { size: 0.05, feather: 12.0, opacity: 34.0, ..Default::default() };
    assert_eq!(((size.of_spot)(&sp), (feather.of_spot)(&sp), (opacity.of_spot)(&sp)), (50.0, 12.0, 34.0));
    assert_eq!((size.key, feather.key, opacity.key), ("size", "feather", "opacity"));
}

// #66: the Remove sliders and the Threshold are set by `ui.setValue`, in both looks, and a double click goes back to the default
#[test]
fn the_remove_sliders_are_set_through_ui_set_in_both_looks() {
    for compact in [false, true] {
        let mut h = remove_panel(compact);
        // (the Threshold slider is for Visualize Spots: it is live only while that is on)
        h.app.ui.visualize_spots = true;
        for (id, set_to, read) in
            [("ui.removeSize", 90.0, 0.0), ("ui.removeFeather", 10.0, 50.0), ("ui.removeOpacity", 20.0, 100.0), ("ui.spotsThreshold", 80.0, 50.0)]
        {
            exec(&mut h, "ui.setValue", json!({"id": id, "value": set_to}));
            h.step();
            let ran = double_click_label(&mut h, id);
            let now = match id {
                "ui.removeSize" => f64::from(h.app.ui.remove_size) * 1000.0,
                "ui.removeFeather" => f64::from(h.app.ui.remove_feather),
                "ui.removeOpacity" => f64::from(h.app.ui.remove_opacity),
                _ => f64::from(h.app.ui.spots_threshold),
            };
            let want = if id == "ui.removeSize" { 20.0 } else { read };
            assert!((now - want).abs() < 1e-3, "compact {compact}: {id} went back to {want}, not {now}");
            assert!(ran.iter().any(|r| r == "ui.setValue"), "compact {compact}: {id} was set by the `ui.setValue` command: {ran:?}");
        }
    }
}

// a slider of a selected spot moves the spot, in one step of Undo for the drag, and the next stroke's value with it
#[test]
fn a_remove_slider_of_a_picked_spot_edits_the_spot_and_the_next_strokes_value() {
    let mut h = remove_panel(false);
    add_spots(&mut h, 1);
    exec(&mut h, "spot.select", json!({"index": 0}));
    h.step();
    h.step();
    let ran = double_click_label(&mut h, "ui.removeFeather");
    assert!(ran.iter().any(|r| r == "ui.setValue") && ran.iter().any(|r| r == "spot.update"), "{ran:?}");
    assert_eq!(develop_of(&h).spots[0].feather, 50.0);
    exec(&mut h, "spot.update", json!({"index": 0, "feather": 20.0}));
    h.step();
    h.step();
    let _ = double_click_label(&mut h, "ui.removeFeather");
    assert_eq!(develop_of(&h).spots[0].feather, 50.0, "back at the spot's default");
    assert_eq!(h.app.ui.remove_feather, 50.0, "and the next stroke's");
}

// #104: the spot keys' tooltips read the keymap, so a rebound key is the one they name
#[test]
fn the_spot_keys_tooltips_name_the_keys_the_keymap_gives_them() {
    let mut keymap = crate::shortcuts::Keymap::default();
    for mac in [false, true] {
        for key in SpotKey::ALL {
            let default = right::spot_key_tip(&keymap, mac, key);
            let named = crate::shortcuts::shortcut_of(&keymap, key.shortcut_command().unwrap_or("none")).is_some();
            assert_eq!(default.contains('('), named, "{key:?}: {default}");
        }
    }
    // Delete is `photo.delete`, `/` is `library.deselectActive`, Escape is `view.back`: each reads its own command
    for key in [SpotKey::Delete, SpotKey::Refresh, SpotKey::Deselect] {
        let command = key.shortcut_command().expect("a command");
        let before = right::spot_key_tip(&keymap, false, key);
        keymap.insert(command.to_string(), "Ctrl+Shift+Alt+J".to_string());
        let after = right::spot_key_tip(&keymap, false, key);
        assert_ne!(before, after, "{key:?}: a rebound {command} is named");
        assert!(after.contains("J"), "{key:?}: {after}");
        // unbound: no key is named at all
        keymap.insert(command.to_string(), String::new());
        assert!(!right::spot_key_tip(&keymap, false, key).contains('('), "{key:?}");
    }
    assert_eq!(right::spot_key_tip(&keymap, false, SpotKey::Reset), "Reset");
    let mut ids: Vec<&str> = SpotKey::ALL.iter().map(|k| k.id()).collect();
    ids.dedup();
    assert_eq!(ids.len(), 4);
    for l in crate::i18n::Locale::ALL.iter().filter(|l| **l != crate::i18n::Locale::En) {
        let c = catalog(l.code());
        for key in SpotKey::ALL {
            assert!(c.contains_key(key.label()), "{}: {}", l.code(), key.label());
        }
    }
}

/// A Generative spot whose fill is showing (the fill is not a real file: the engine only checks that it fits the stroke).
fn generative_spot_with_fill(h: &mut Headless) {
    let id = h.app.session.active().expect("active photo");
    let mut d = develop_of(h);
    d.spots.push(lcc_develop::Spot {
        mode: lcc_develop::SpotMode::Generate,
        points: vec![lcc_geom::Point::new(0.5, 0.5)],
        size: 0.05,
        feather: 10.0,
        opacity: 40.0,
        ..Default::default()
    });
    let key = d.spots[0].stroke_key();
    d.spots[0].generated = Some(lcc_develop::GenFill { id: "0123456789abcdef".into(), variants: 1, stroke: key, scale: 1.0, ..Default::default() });
    assert!(d.spots[0].shown_gen().is_some(), "the fill fits its stroke");
    h.app.session.set_develop(id, d, "Generate").expect("set the spot");
    exec(h, "spot.select", json!({"index": 0}));
    for _ in 0..3 {
        h.step();
    }
}

// #105 #120: Reset sends the size on its own, so a Generative spot that refuses a size still gets its feather and opacity back
#[test]
fn reset_on_a_generative_spot_with_a_fill_resets_what_it_can_and_says_what_it_cannot() {
    for compact in [false, true] {
        let mut h = remove_panel(compact);
        generative_spot_with_fill(&mut h);
        h.app.ui.remove_size = 0.1;
        h.app.ui.toasts.clear();
        let ran = click_logging(&mut h, "icon:spotReset");
        let sp = develop_of(&h).spots[0].clone();
        assert_eq!((sp.feather, sp.opacity), (50.0, 100.0), "compact {compact}: feather and opacity reset ({ran:?})");
        assert_eq!(sp.size, 0.05, "compact {compact}: the fill keeps its size");
        assert_eq!(h.app.ui.remove_size, 0.1, "compact {compact}: the next stroke's size is not reset where the engine refused");
        assert_eq!((h.app.ui.remove_feather, h.app.ui.remove_opacity), (50.0, 100.0), "compact {compact}");
        let toasts: Vec<&str> = h.app.ui.toasts.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(toasts.len(), 1, "compact {compact}: one note says why the size stayed: {toasts:?}");
    }
    // an ordinary spot is reset as a whole, the panel's sliders with it
    for compact in [false, true] {
        let mut h = remove_panel(compact);
        exec(&mut h, "spot.add", json!({"mode": "remove", "points": [[0.4, 0.4]], "size": 0.1, "feather": 5.0, "opacity": 30.0}));
        exec(&mut h, "spot.select", json!({"index": 0}));
        h.app.ui.remove_size = 0.1;
        for _ in 0..3 {
            h.step();
        }
        h.app.ui.toasts.clear();
        click_logging(&mut h, "icon:spotReset");
        let sp = develop_of(&h).spots[0].clone();
        assert_eq!((sp.size, sp.feather, sp.opacity), (0.02, 50.0, 100.0), "compact {compact}");
        assert_eq!(h.app.ui.remove_size, 0.02, "compact {compact}");
        assert!(h.app.ui.toasts.is_empty(), "compact {compact}: nothing to say");
    }
}

// #106: Delete all spots (and all eyes) is one step of Undo, in both looks
#[test]
fn delete_all_spots_is_one_step_of_undo_in_both_looks() {
    for compact in [false, true] {
        let mut h = remove_panel(compact);
        add_spots(&mut h, 5);
        let steps = |h: &Headless| h.app.session.catalog.photo(h.app.session.active().expect("photo")).map_or(0, |p| p.history.len());
        let steps_before = steps(&h);
        let ran = click_logging(&mut h, "button:removeClear");
        assert!(develop_of(&h).spots.is_empty(), "compact {compact}: all gone ({ran:?})");
        let steps_after = steps(&h);
        assert_eq!(steps_after, steps_before + 1, "compact {compact}: one History row for the five deletions");
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(develop_of(&h).spots.len(), 5, "compact {compact}: one Undo brings them all back");
    }
    for compact in [false, true] {
        let mut a = app();
        a.ui.settings.compact_layout = compact;
        let mut h = Headless::new(a, [1200.0, 1000.0], 1.0);
        h.settle(SETTLE);
        let r = h.request("ui.set", json!({"view": "detail", "moduleBar": false}), T);
        assert_eq!(r["ok"], true, "{r}");
        exec(&mut h, "panel.redeye", json!({}));
        for i in 0..3 {
            exec(&mut h, "redeye.add", json!({"center": [0.2 + 0.2 * i as f64, 0.3], "rx": 0.03, "ry": 0.03}));
        }
        for _ in 0..3 {
            h.step();
        }
        assert_eq!(develop_of(&h).red_eye.len(), 3);
        click_logging(&mut h, "button:eyeDeleteAll");
        assert!(develop_of(&h).red_eye.is_empty(), "compact {compact}");
        exec(&mut h, "edit.undo", json!({}));
        assert_eq!(develop_of(&h).red_eye.len(), 3, "compact {compact}: one Undo");
    }
}

// #109: the eye in use is held to the list, whatever it was
#[test]
fn the_eye_in_use_is_held_to_the_eyes_there_are() {
    let mut a = app();
    for (eye, n, want) in [(0usize, 0usize, 0usize), (5, 0, 0), (0, 1, 0), (1, 2, 1), (2, 2, 1), (usize::MAX, 3, 2), (7, 8, 7)] {
        a.ui.eye = eye;
        assert_eq!(right::clamp_eye(&mut a, n), want, "eye {eye} of {n}");
        assert_eq!(a.ui.eye, want);
    }
}

// #119: both looks offer the same ways of making the selection, in the table's order, named as the masking table names them
#[test]
fn both_looks_select_with_the_same_ways() {
    let mut per_look = Vec::new();
    for compact in [false, true] {
        let mut h = remove_panel(compact);
        h.app.ui.remove_tool = "remove".into();
        h.app.ui.tool = "remove".into();
        for _ in 0..2 {
            h.step();
        }
        let shown: Vec<&str> = SELECT_WAYS.iter().filter(|w| widget(&h, &format!("button:{}", w.id)).is_some()).map(|w| w.id).collect();
        per_look.push(shown);
        // clicking a one-click way asks the engine for that kind
        let ran = click_logging(&mut h, "button:removeSelSky");
        assert!(ran.iter().any(|c| c == "spot.selection"), "compact {compact}: {ran:?}");
        click_logging(&mut h, "button:removeSelColour");
        assert_eq!(h.app.ui.remove_sel_tool.as_deref(), Some("colour"), "compact {compact}");
        click_logging(&mut h, "button:removeSelBrush");
        assert_eq!(h.app.ui.remove_sel_tool, None, "compact {compact}");
    }
    let all: Vec<&str> = SELECT_WAYS.iter().map(|w| w.id).collect();
    assert_eq!(per_look[0], all, "Classic offers all eight");
    assert_eq!(per_look[1], all, "the new look offers all eight");
    // the words: a mask kind's tile word where there is a kind, and Clothing, which is a part of People
    for w in SELECT_WAYS {
        match crate::panels::masking::kind_of_id(w.kind) {
            Some(k) => assert_eq!(w.label(), k.tile, "{}", w.id),
            None => assert_eq!((w.kind, w.label()), ("clothing", "Clothing")),
        }
        let kind_is_engines = matches!(w.how, right::SelectHow::OneClick) == !matches!(w.kind, "brush" | "object" | "colorRange");
        assert!(kind_is_engines, "{}: only the three tools wait for the photo", w.id);
    }
    let mut ids: Vec<&str> = all.clone();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 8);
    for l in crate::i18n::Locale::ALL.iter().filter(|l| **l != crate::i18n::Locale::En) {
        let c = catalog(l.code());
        for w in SELECT_WAYS {
            assert!(c.contains_key(w.label()), "{}: {}", l.code(), w.label());
        }
    }
}

// ================================================================================================ B4b-1: keywords

/// The Library with the Keywording panel open and two photos selected: the first has the keywords `beach` and `Weddings`, the second
/// `beach`. The screen reader's labels of every frame since the start are kept in the second place.
fn keywords_panel(compact: bool) -> (Headless, std::collections::BTreeSet<String>) {
    let mut a = app();
    a.ui.settings.compact_layout = compact;
    let mut h = Headless::new(a, [1400.0, 1000.0], 1.0);
    h.view.ctx.enable_accesskit();
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(2).map(|p| p.0).collect();
    let r = h.request("ui.set", json!({"view": "photoGrid", "right": "keywords"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[0]], "keywords": ["beach", "Weddings"]}));
    exec(&mut h, "photo.setMeta", json!({"ids": [ids[1]], "keywords": ["beach"]}));
    exec(&mut h, "library.select", json!({"ids": ids}));
    let mut labels = std::collections::BTreeSet::new();
    step_collecting(&mut h, 40, &mut labels);
    (h, labels)
}

/// `steps` frames, the screen reader's labels of each added to `labels` (an update holds only what changed).
fn step_collecting(h: &mut Headless, steps: usize, labels: &mut std::collections::BTreeSet<String>) {
    for _ in 0..steps {
        h.step();
        if let Some(update) = &h.view.access {
            labels.extend(update.nodes.iter().filter_map(|(_, n)| n.label().map(str::to_string)));
        }
    }
}

// #111: Paint with nothing in the field starts no painter, in either look; Stop stops
#[test]
fn paint_with_an_empty_field_starts_no_painter_in_either_look() {
    for compact in [false, true] {
        let (mut h, _) = keywords_panel(compact);
        let ran = click_logging(&mut h, "button:keywordPaint");
        assert!(!ran.iter().any(|c| c == "tool.keywordPainter"), "compact {compact}: {ran:?}");
        assert!(h.app.ui.lib.painter.is_none(), "compact {compact}: no painter");
        // a keyword in the field: it paints, and the same key stops it
        h.view.ctx.data_mut(|d| d.insert_temp(egui::Id::new("kw-painter"), "beach".to_string()));
        h.step();
        let ran = click_logging(&mut h, "button:keywordPaint");
        assert!(ran.iter().any(|c| c == "tool.keywordPainter"), "compact {compact}: {ran:?}");
        assert_eq!(h.app.ui.lib.painter.as_ref().map(|p| p.value.as_str()), Some("beach"), "compact {compact}");
        let ran = click_logging(&mut h, "button:keywordPaint");
        assert!(ran.iter().any(|c| c == "tool.keywordPainter") && h.app.ui.lib.painter.is_none(), "compact {compact}: Stop stops: {ran:?}");
    }
}

// #112 #110: one text for a suggestion in both looks (the whole path with " › ", the keyword's own name when grouped and not shared)
#[test]
fn a_suggestion_reads_the_same_in_both_looks() {
    let paths: Vec<String> = ["Places|Portugal|Lisbon", "Cities|Lisbon", "beach"].map(String::from).to_vec();
    let flat = right::suggestion_chips(&paths, false);
    assert_eq!(flat.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["Places › Portugal › Lisbon", "Cities › Lisbon", "beach"]);
    assert!(flat.iter().all(|c| c.text == c.whole), "{flat:?}");
    let grouped = right::suggestion_chips(&paths, true);
    // two Lisbons: each says its whole path; the one name is its own
    assert_eq!(grouped.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["Places › Portugal › Lisbon", "Cities › Lisbon", "beach"]);
    let alone = right::suggestion_chips(&["Places|Portugal|Porto".to_string()], true);
    assert_eq!(
        (alone[0].text.as_str(), alone[0].whole.as_str(), alone[0].keyword.as_str()),
        ("Porto", "Places › Portugal › Porto", "Places|Portugal|Porto")
    );
    assert!(right::suggestion_chips(&[], true).is_empty());
    // on the screen: both looks show the chip's text with ` › ` between the parts
    for compact in [false, true] {
        let (mut h, mut seen) = keywords_panel(compact);
        let first = h.app.session.visible_cloned()[0].0;
        exec(&mut h, "photo.setMeta", json!({"ids": [first], "addKeywords": ["Places|Portugal|Lisbon"]}));
        step_collecting(&mut h, 30, &mut seen);
        assert!(widget(&h, "kwSuggest:Places|Portugal|Lisbon").is_some(), "compact {compact}: the suggestion");
        assert!(seen.contains("Places › Portugal › Lisbon"), "compact {compact}: {seen:?}");
        assert!(!seen.iter().any(|l| l.contains('|')), "compact {compact}: no catalog separator on show");
    }
}

/// What the keyword set drop-down offers: its items, as a screen reader names them.
fn set_menu_items(labels: &std::collections::BTreeSet<String>) -> Vec<String> {
    let known =
        ["Recent Keywords", "Outdoor Photography", "Portrait Photography", "Wedding Photography", "Edit Set…", "Save Current Keywords as Set…"];
    labels.iter().filter(|l| known.contains(&l.as_str()) || l.starts_with("Delete “")).cloned().collect()
}

// #115 #113 #114 #190: the drop-down is one list in both looks; Delete only for a set the user saved
#[test]
fn the_keyword_set_menu_is_one_list_and_deletes_only_a_users_set() {
    let mut items = Vec::new();
    for compact in [false, true] {
        let (mut h, _) = keywords_panel(compact);
        // a set the app comes with: nothing to delete
        exec(&mut h, "keyword.useSet", json!({"name": "Outdoor Photography"}));
        h.step();
        let mut seen = std::collections::BTreeSet::new();
        let r = h.request("ui.clickWidget", json!({"id": "keywordSetCombo"}), T);
        assert_eq!(r["ok"], true, "{r}");
        step_collecting(&mut h, 4, &mut seen);
        assert!(widget(&h, "keywordSetMenu:edit").is_some(), "compact {compact}: the menu is open");
        assert!(widget(&h, "keywordSetMenu:delete").is_none(), "compact {compact}: no Delete for a set the app comes with");
        items.push(set_menu_items(&seen));
        // one the user saved: Delete is there and deletes it (the menu opened anew)
        let r = h.request("ui.key", json!({"key": "Escape"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert!(widget(&h, "keywordSetMenu:edit").is_none(), "compact {compact}: the menu closed");
        exec(&mut h, "keyword.saveSet", json!({"name": "Mine", "keywords": ["beach"]}));
        h.settle(SETTLE);
        let r = h.request("ui.clickWidget", json!({"id": "keywordSetCombo"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        assert!(widget(&h, "keywordSetMenu:delete").is_some(), "compact {compact}: Delete for the user's set");
        // (Classic's drop-down scrolls: bring its last item into view with the wheel over the list)
        let over = widget(&h, "keywordSetMenu:edit").expect("the menu is open").center();
        h.events.push(egui::Event::PointerMoved(over));
        h.step();
        h.events.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -400.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
        for _ in 0..4 {
            h.step();
        }
        let r = h.request("ui.clickWidget", json!({"id": "keywordSetMenu:delete"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let sets = exec(&mut h, "keyword.sets", json!({}));
        assert!(!sets["sets"].as_array().expect("sets").iter().any(|s| s["name"] == "Mine"), "compact {compact}: deleted: {sets}");
        assert_eq!(sets["current"], "Recent Keywords", "compact {compact}");
    }
    assert_eq!(items[0], items[1], "Classic and the new look offer the same items");
    assert!(items[0].contains(&"Edit Set…".to_string()) && items[0].contains(&"Outdoor Photography".to_string()), "{:?}", items[0]);
}

// #114 #190: which sets can be deleted, and what the engine's refusal looks like to the person
#[test]
fn a_refused_set_delete_is_told() {
    let sets = |s: &mut lcc_engine::Session| lcc_engine::cmd::keywords::keyword_sets_json(s);
    let mut s = lcc_engine::Session::with_demo();
    s.execute("keyword.saveSet", &json!({"name": "Mine", "keywords": ["beach"]})).expect("save");
    let all = sets(&mut s);
    assert!(right::set_can_be_deleted(&all, "Mine"));
    for name in ["Recent Keywords", "Outdoor Photography", "no such set", ""] {
        assert!(!right::set_can_be_deleted(&all, name), "{name:?}");
    }
    assert!(!right::set_can_be_deleted(&json!(null), "Mine") && !right::set_can_be_deleted(&json!({"sets": 3}), "Mine"));
    // a user set that takes a built-in's name replaces it: it is the user's, so it can go
    s.execute("keyword.saveSet", &json!({"name": "Outdoor Photography", "keywords": ["x"]})).expect("save");
    assert!(right::set_can_be_deleted(&sets(&mut s), "Outdoor Photography"));
    // the engine's refusal reaches a toast
    let mut h = Headless::new(app(), [800.0, 600.0], 1.0);
    h.step();
    let ctx = h.view.ctx.clone();
    right::delete_keyword_set(&mut h.app, &ctx, "Outdoor Photography");
    let toasts: Vec<_> = h.app.ui.toasts.iter().map(|t| (t.kind, t.text.clone())).collect();
    assert!(toasts.iter().any(|(k, t)| *k == crate::toast::ToastKind::Error && t.contains("comes with the app")), "{toasts:?}");
}

// #192: Return on text with no keyword in it keeps the field and says why
#[test]
fn return_on_text_with_no_keyword_keeps_the_field_and_says_why() {
    for compact in [false, true] {
        let (mut h, _) = keywords_panel(compact);
        let before = h.app.session.catalog.photo(h.app.session.active().expect("active")).expect("photo").meta.keywords.clone();
        for typed in [",,", " , ", "|"] {
            h.app.ui.toasts.clear();
            h.view.ctx.data_mut(|d| d.insert_temp(egui::Id::new("kw-input"), typed.to_string()));
            let r = h.request("ui.clickWidget", json!({"id": "field:keyword"}), T);
            assert_eq!(r["ok"], true, "{r}");
            let r = h.request("ui.key", json!({"key": "Enter"}), T);
            assert_eq!(r["ok"], true, "{r}");
            // (looked at before anything waits: on a busy machine `settle` runs long enough for a message to expire)
            assert!(h.app.ui.toasts.iter().any(|t| t.text.starts_with("Nothing to add")), "compact {compact}: {typed:?}: {:?}", h.app.ui.toasts);
            h.settle(SETTLE);
            let kept = h.view.ctx.data(|d| d.get_temp::<String>(egui::Id::new("kw-input")));
            assert_eq!(kept.as_deref(), Some(typed), "compact {compact}: {typed:?} stays in the field");
        }
        let after = h.app.session.catalog.photo(h.app.session.active().expect("active")).expect("photo").meta.keywords.clone();
        assert_eq!(before, after, "compact {compact}: nothing was given");
        // a real keyword still goes in and clears the field
        h.view.ctx.data_mut(|d| d.insert_temp(egui::Id::new("kw-input"), "harbour".to_string()));
        let r = h.request("ui.clickWidget", json!({"id": "field:keyword"}), T);
        assert_eq!(r["ok"], true, "{r}");
        let r = h.request("ui.key", json!({"key": "Enter"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(SETTLE);
        let now = h.app.session.catalog.photo(h.app.session.active().expect("active")).expect("photo").meta.keywords.clone();
        assert!(now.iter().any(|k| k == "harbour"), "compact {compact}: {now:?}");
    }
}

// ================================================================================================ B4b-2: History

// #116 #213: the short time of a Versions row, read from the ISO time itself
#[test]
fn a_short_time_is_read_from_the_iso_time_in_english() {
    let t = right::short_time;
    assert_eq!(t("2026-09-30T12:00:05"), "Sep 30, 2026, 12:00 PM", "noon");
    assert_eq!(t("2026-09-30T00:00:00"), "Sep 30, 2026, 12:00 AM", "midnight is 12 AM, not 0");
    assert_eq!(t("2026-09-30T00:30:59"), "Sep 30, 2026, 12:30 AM");
    assert_eq!(t("2026-09-30T13:05:00"), "Sep 30, 2026, 1:05 PM");
    assert_eq!(t("2026-09-30T23:59:59"), "Sep 30, 2026, 11:59 PM");
    assert_eq!(t("2026-01-02"), "Jan 2, 2026", "a date alone has no clock");
    assert_eq!(t("2026-09-30T12:00:05.250+02:00"), "Sep 30, 2026, 12:00 PM", "sub-seconds and a zone are not shown");
    // a year or a month alone
    assert_eq!(t("1983"), "1983");
    assert_eq!(t("1983-04"), "Apr 1983");
    // what can't be read is shown as it is, not cut at a word that happens to be " at "
    for odd in [
        "",
        "meet at noon",
        "not a time",
        "2026-13-45",
        "2026-02-30T10:00:00",
        "2026-09-30T25:00:00",
        "2026-09-30T12",
        "0000-00-00",
        "９９９９-01-01",
        "🙂",
    ] {
        assert_eq!(t(odd), odd, "{odd:?}");
    }
    // hostile lengths: no panic
    let long = "9".repeat(10_000);
    let _ = t(&long);
    let _ = t(&format!("2026-09-30T12:00:05{long}"));
}

// #116: another language says the date its own way and the time without seconds
#[test]
fn a_short_time_in_another_language_has_no_seconds() {
    if lcc_engine::fonts::BUILD_LANGUAGE.is_some() {
        lcc_testkit::skip!(Fonts, "a single-language build offers only its language and English");
        return;
    }
    let (with_clock, date_only, garbage) = {
        let _english = crate::tests_masking_layout::BackToEnglish;
        crate::i18n::set_language(crate::i18n::Locale::De);
        (right::short_time("2026-09-30T12:00:05"), right::short_time("2026-09-30"), right::short_time("meet at noon"))
    };
    assert!(with_clock.ends_with(" 12:00") && !with_clock.contains("12:00:05"), "{with_clock}");
    assert!(with_clock.starts_with(&date_only), "{with_clock} / {date_only}");
    assert!(!date_only.contains(':') && date_only.contains("2026"), "{date_only}");
    assert_eq!(garbage, "meet at noon");
}

// #213: how many spots, with the plural of the count
#[test]
fn the_spot_count_has_a_one_and_a_many() {
    assert_eq!(right::spots_on_photo(0), "0 spots on this photo");
    assert_eq!(right::spots_on_photo(1), "1 spot on this photo");
    assert_eq!(right::spots_on_photo(2), "2 spots on this photo");
    assert_eq!(right::spots_on_photo(usize::MAX), format!("{} spots on this photo", usize::MAX));
}

// #213: the scroll offset the Keyword list asked the panel to hold, used only in the pass after it was asked
#[test]
fn a_held_scroll_offset_is_used_once_in_the_pass_after_it_was_asked() {
    let ctx = egui::Context::default();
    for _ in 0..3 {
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
    }
    let pass = ctx.cumulative_pass_nr();
    assert!(pass >= 3, "a pass has run");
    let hold = egui::Id::new(right::HOLD);
    let offset = egui::Id::new(right::OFFSET);
    let ask = |grew: f32, asked: u64, at: f32| {
        ctx.data_mut(|d| {
            d.insert_temp(hold, (grew, asked));
            d.insert_temp(offset, at);
        });
        right::held_offset(&ctx)
    };
    assert_eq!(ask(10.0, pass - 1, 100.0), Some(110.0), "asked in the pass before this one");
    assert_eq!(ctx.data(|d| d.get_temp::<(f32, u64)>(hold)), None, "taken: used once");
    assert_eq!(ask(10.0, pass, 100.0), None, "asked in this pass, not the one before");
    assert_eq!(ask(10.0, pass - 2, 100.0), None, "asked two passes ago");
    assert_eq!(ask(10.0, u64::MAX, 100.0), None, "the pass number cannot be added to");
    assert_eq!(ask(-300.0, pass - 1, 100.0), Some(0.0), "never above the top");
    assert_eq!(ask(f32::NAN, pass - 1, 100.0), None);
    assert_eq!(ask(f32::INFINITY, pass - 1, 100.0), None);
    assert_eq!(ask(1.0, pass - 1, f32::NAN), None);
    // no offset kept: nothing to hold
    ctx.data_mut(|d| {
        d.insert_temp(hold, (10.0f32, pass - 1));
        d.remove_temp::<f32>(offset);
    });
    assert_eq!(right::held_offset(&ctx), None);
}

// #117 #152 #200: every section the engine groups History by has a name, and none is a raw key
#[test]
fn every_history_section_is_named_and_translated() {
    let ids = lcc_engine::history_groups::section_ids();
    assert!(ids.contains(&"visibility") && ids.len() >= 17, "{ids:?}");
    for id in &ids {
        let name = right::group_name(id).unwrap_or_else(|| panic!("History section `{id}` has no name"));
        assert_ne!(name, *id, "{id}");
        assert_eq!(right::group_title(Some(id), "", &[]), name, "{id}: English shows the name");
        assert!(!right::group_title(Some(id), "", &[]).chars().next().is_some_and(char::is_lowercase), "{id}: a title, not a key");
        for l in crate::i18n::Locale::ALL.iter().filter(|l| **l != crate::i18n::Locale::En) {
            assert!(catalog(l.code()).contains_key(name), "{}: `{name}` ({id})", l.code());
        }
    }
    assert_eq!(right::group_name("visibility"), Some("Section Visibility"));
    // a panel bar and its History group say the same word (one source), and an id of no table is not made up
    for (history, bar) in
        [("levels", "levels"), ("curve", "curve"), ("grading", "grading"), ("lensBlur", "lensBlur"), ("basic", "light"), ("lens", "optics")]
    {
        assert_eq!(right::group_name(history), crate::panels::edit::sections().find(|(id, _)| *id == bar).map(|(_, t)| t), "{history}");
    }
    assert_eq!(right::group_name("no-such-section"), None);
    assert_eq!(right::group_title(Some("no-such-section"), "", &[]), "no-such-section");
    assert_eq!(right::group_title(None, "Exposure", &[]), crate::i18n::history_label("Exposure", &[]));
}

/// The demo photo with History in the right column (Classic).
fn history_panel() -> (Headless, std::collections::BTreeSet<String>) {
    let mut h = Headless::new(app(), [1400.0, 1000.0], 1.0);
    h.view.ctx.enable_accesskit();
    let r = h.request("ui.set", json!({"view": "detail", "right": "activity"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let mut labels = std::collections::BTreeSet::new();
    step_collecting(&mut h, 20, &mut labels);
    (h, labels)
}

// #117: a section's eye makes a History group, and its row reads "Section Visibility", not the raw key
#[test]
fn the_history_row_of_a_section_eye_says_section_visibility() {
    let (mut h, mut seen) = history_panel();
    exec(&mut h, "develop.sectionEnabled", json!({"section": "curve", "enabled": false}));
    step_collecting(&mut h, 20, &mut seen);
    assert!(seen.contains("Section Visibility"), "{seen:?}");
    assert!(!seen.contains("visibility"), "no raw key on show");
}

// #118: Create Version from Step: the version holds the step's settings; a step that can't be gone to makes none
#[test]
fn create_version_from_a_step_makes_none_when_the_step_cannot_be_reached() {
    let (mut h, _) = history_panel();
    for v in [1.0, 2.0, 3.0] {
        exec(&mut h, "develop.set", json!({"values": {"light.exposure": v}}));
    }
    let id = h.app.session.active().expect("active");
    let steps = h.app.session.catalog.photo(id).expect("photo").history.len();
    assert!(steps >= 3, "{steps} steps");
    let ctx = h.view.ctx.clone();
    // a step that is not there: refused, told once, no version
    h.app.ui.toasts.clear();
    right::create_version_from_step(&mut h.app, &ctx, steps + 5, "Gone");
    assert!(h.app.session.catalog.photo(id).expect("photo").versions.is_empty(), "no version from a step that is not there");
    assert!(h.app.ui.toasts.iter().any(|t| t.kind == crate::toast::ToastKind::Error), "{:?}", h.app.ui.toasts);
    assert_eq!(h.app.ui.toasts.len(), 1, "told once");
    // an earlier step: the version has that step's exposure, the photo is at the step
    let exposure_at = |h: &Headless, i: usize| h.app.session.catalog.photo(id).expect("photo").history[i].settings.light.exposure;
    let first_edit = steps - 3;
    right::create_version_from_step(&mut h.app, &ctx, first_edit, "From the first");
    let p = h.app.session.catalog.photo(id).expect("photo");
    assert_eq!(p.versions.len(), 1);
    assert_eq!(p.versions[0].name, "From the first");
    assert_eq!(p.versions[0].settings.light.exposure, exposure_at(&h, first_edit));
    assert_eq!(p.history_index(), Some(first_edit), "the photo is at the step, as clicking it leaves it");
    // the step the photo is at already: no step to go to, the version is made
    right::create_version_from_step(&mut h.app, &ctx, first_edit, "Again");
    assert_eq!(h.app.session.catalog.photo(id).expect("photo").versions.len(), 2);
}

// ================================================================================================ B4b-3: crop aspects

// #90: the table of built-in ratios agrees with the engine's list (key, width and height say one thing)
#[test]
fn every_builtin_ratio_has_its_numbers_and_they_agree_with_its_key() {
    use lcc_engine::cmd::crop_aspects::{ALWAYS_SHOWN, BUILTIN_ASPECTS};
    let mut with_numbers = 0;
    for (label, key) in BUILTIN_ASPECTS {
        match right::builtin_ratio(key) {
            None => assert!(ALWAYS_SHOWN.contains(&key), "`{label}` ({key}) has no numbers"),
            Some((w, h)) => {
                assert!(!ALWAYS_SHOWN.contains(&key), "{key}");
                let (kw, kh) = key.split_once('x').expect("a WxH key");
                assert_eq!((kw.parse::<f64>().expect("w"), kh.parse::<f64>().expect("h")), (w, h), "{key}");
                assert!(lcc_engine::cmd::crop_aspects::valid_ratio(w, h), "{key}");
                with_numbers += 1;
            }
        }
    }
    // no row of the table is without a place in the engine's list
    assert_eq!(right::BUILTIN_RATIOS.len(), with_numbers);
    for (key, ..) in right::BUILTIN_RATIOS {
        assert!(BUILTIN_ASPECTS.iter().any(|(_, k)| *k == key), "{key}");
    }
    assert_eq!(right::builtin_ratio("free"), None);
    assert_eq!(right::builtin_ratio("original"), None);
    assert_eq!(right::builtin_ratio(""), None);
    assert_eq!(right::builtin_ratio("7x9"), None);
}

// #195: what is a number in the custom ratio's boxes: a comma is a decimal point only when it can't be a thousands separator
#[test]
fn a_ratio_number_takes_a_decimal_comma_but_not_a_thousands_separator() {
    for (text, want) in [
        ("3", 3.0),
        ("2.5", 2.5),
        ("2,5", 2.5),
        (" 4 ", 4.0),
        ("1,0", 1.0),
        ("1,25", 1.25),
        ("1,2500", 1.25),
        ("1,00", 1.0),
        (",5", 0.5),
        (".5", 0.5),
        ("5.", 5.0),
        ("0", 0.0),
        ("007", 7.0),
    ] {
        assert_eq!(right::ratio_number(text), Some(want), "{text:?}");
    }
    let long = "9".repeat(400);
    let long_decimal = format!("1,{}", "9".repeat(5000));
    for text in [
        // the thousands separator (and the ambiguous three digits after one comma)
        "1,000",
        "0,500",
        "20,000",
        "1,000,000",
        "1.000,5",
        "1,2,3",
        "1,5.5",
        // not plain positive numbers
        "",
        " ",
        ",",
        ".",
        "..",
        "1..2",
        "1.2.3",
        "-3",
        "+3",
        "1e3",
        "inf",
        "NaN",
        "infinity",
        "3 2",
        "3x",
        "x",
        // digits of other scripts
        "٣",
        "３",
        "1,٥",
        "४",
        // too many digits to be a number
        long.as_str(),
    ] {
        assert_eq!(right::ratio_number(text), None, "{text:?}");
    }
    // a very long decimal part is a number (a huge one), never a panic
    let _ = right::ratio_number(&long_decimal);
}

/// The crop panel (Classic) with the aspect menu open.
fn aspect_menu_open() -> Headless {
    let mut h = Headless::new(app(), [1200.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(&mut h, "panel.crop", json!({}));
    h.settle(SETTLE);
    click_id(&mut h, "dropdown:cropAspect");
    assert!(!widgets_like(&h, "cropAspectPreset:").is_empty(), "the aspect menu is open");
    h
}

fn click_id(h: &mut Headless, id: &str) {
    let r = h.request("ui.clickWidget", json!({"id": id}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

fn widgets_like(h: &Headless, prefix: &str) -> Vec<String> {
    h.app.widgets.iter().filter(|(w, _)| w.contains(prefix)).map(|(w, _)| w.clone()).collect()
}

fn type_in(h: &mut Headless, field: &str, text: &str) {
    click_id(h, field);
    for key in ["a", "Backspace"] {
        let r = h.request("ui.key", json!({"key": key, "cmd": key == "a"}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    let r = h.request("ui.text", json!({"text": text}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

fn toasts_now(h: &Headless) -> Vec<(crate::toast::ToastKind, String)> {
    h.app.ui.toasts.iter().map(|t| (t.kind, t.text.clone())).collect()
}

// #195: "1,000" in a box is refused with the message, not read as 1; a decimal comma still works
#[test]
fn a_thousands_separator_in_the_custom_ratio_is_refused() {
    let mut h = aspect_menu_open();
    let before = h.app.crop_tool_aspect();
    h.app.ui.toasts.clear();
    type_in(&mut h, "field:cropCustomW", "1,000");
    type_in(&mut h, "field:cropCustomH", "1");
    click_id(&mut h, "button:cropCustomApply");
    assert_eq!(h.app.crop_tool_aspect(), before, "nothing applied");
    let toasts = toasts_now(&h);
    assert!(toasts.iter().any(|(k, t)| *k == crate::toast::ToastKind::Error && t.contains("two positive numbers")), "{toasts:?}");
    assert!(!widgets_like(&h, "cropAspectPreset:").is_empty(), "the menu stays open");
    // a decimal comma is a decimal
    h.app.ui.toasts.clear();
    type_in(&mut h, "field:cropCustomW", "1,5");
    type_in(&mut h, "field:cropCustomH", "1");
    click_id(&mut h, "button:cropCustomApply");
    assert_eq!(h.app.crop_tool_aspect(), Some((150, 100)));
    assert!(toasts_now(&h).is_empty(), "{:?}", toasts_now(&h));
    // hostile: other scripts' digits, an exponent, a long run of digits
    let long = "9".repeat(400);
    for typed in ["٣", "1e3", "inf", long.as_str()] {
        let mut h = aspect_menu_open();
        let before = h.app.crop_tool_aspect();
        type_in(&mut h, "field:cropCustomW", typed);
        click_id(&mut h, "button:cropCustomApply");
        assert_eq!(h.app.crop_tool_aspect(), before, "{typed:?}");
    }
}

// #196: Save with no name says so (it did nothing, silently) and keeps what was typed
#[test]
fn saving_a_ratio_with_no_name_says_so() {
    let mut h = aspect_menu_open();
    h.app.ui.toasts.clear();
    type_in(&mut h, "field:cropCustomW", "4");
    type_in(&mut h, "field:cropCustomH", "5");
    click_id(&mut h, "button:cropCustomSave");
    assert!(h.app.session.crop_aspects.custom.is_empty(), "nothing saved");
    let toasts = toasts_now(&h);
    assert!(toasts.iter().any(|(_, t)| t == "Give the ratio a name to save it"), "{toasts:?}");
    assert!(!widgets_like(&h, "cropAspectPreset:").is_empty(), "the menu stays open");
    // a name in white space only is no name
    h.app.ui.toasts.clear();
    type_in(&mut h, "field:cropCustomName", "   ");
    click_id(&mut h, "button:cropCustomSave");
    assert!(h.app.session.crop_aspects.custom.is_empty());
    assert!(toasts_now(&h).iter().any(|(_, t)| t == "Give the ratio a name to save it"));
    // with a name it saves, and applies
    h.app.ui.toasts.clear();
    type_in(&mut h, "field:cropCustomName", "Print");
    click_id(&mut h, "button:cropCustomSave");
    assert_eq!(h.app.session.crop_aspects.custom.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Print"]);
    assert!(toasts_now(&h).is_empty(), "{:?}", toasts_now(&h));
}

// #148: Edit List offers a Show box for every built-in ratio the engine allows to hide, and for none it always shows
#[test]
fn edit_list_has_a_show_box_for_exactly_the_hideable_built_ins() {
    use lcc_engine::cmd::crop_aspects::{ALWAYS_SHOWN, BUILTIN_ASPECTS};
    let mut h = aspect_menu_open();
    click_id(&mut h, "button:cropAspectEdit");
    for (label, key) in BUILTIN_ASPECTS {
        let has_box = widget(&h, &format!("check:cropAspectShow:{key}")).is_some();
        assert_eq!(has_box, !ALWAYS_SHOWN.contains(&key), "`{label}` ({key})");
    }
}

// ================================================================================================ B4b-4: the sweep

// #189: the bottom bar's copy / paste key says "pasted" only when the paste was done, and tells why when it was refused
#[test]
fn the_copy_settings_key_claims_nothing_the_engine_refused() {
    let mut h = Headless::new(app(), [1200.0, 800.0], 1.0);
    h.step();
    let ctx = h.view.ctx.clone();
    // Paste asked for with nothing copied: the engine refuses, one error toast, no "Settings pasted"
    assert!(h.app.session.clipboard.is_none());
    h.app.ui.toasts.clear();
    crate::panels::bottombar::copy_or_paste_settings(&mut h.app, &ctx, true);
    let toasts = toasts_now(&h);
    assert_eq!(toasts.len(), 1, "{toasts:?}");
    assert_eq!(toasts[0].0, crate::toast::ToastKind::Error, "{toasts:?}");
    assert!(!toasts[0].1.contains("pasted"), "{toasts:?}");
    // Copy works: said once, and then Paste works too
    h.app.ui.toasts.clear();
    crate::panels::bottombar::copy_or_paste_settings(&mut h.app, &ctx, false);
    assert_eq!(toasts_now(&h).iter().map(|t| t.1.as_str()).collect::<Vec<_>>(), ["Edit settings copied"]);
    assert!(h.app.session.clipboard.is_some());
    h.app.ui.toasts.clear();
    crate::panels::bottombar::copy_or_paste_settings(&mut h.app, &ctx, true);
    assert_eq!(toasts_now(&h).iter().map(|t| t.1.as_str()).collect::<Vec<_>>(), ["Settings pasted"]);
}

// ================================================================================================ B5: History body (#199)

/// A primary click at `pos`, with every command the frames of it ran.
fn click_at_logging(h: &mut Headless, pos: egui::Pos2) -> Vec<String> {
    let mut ran = Vec::new();
    h.events.push(egui::Event::PointerMoved(pos));
    for _ in 0..2 {
        h.step();
        ran.extend(h.app.frame_log.iter().cloned());
    }
    for pressed in [true, false] {
        h.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
        h.step();
        ran.extend(h.app.frame_log.iter().cloned());
    }
    h.step();
    ran.extend(h.app.frame_log.iter().cloned());
    ran
}

/// The History panel of a photo with three edits of Exposure (one group of several steps) and one of Vibrance (a group of one).
fn history_of_two_groups() -> Headless {
    let (mut h, _) = history_panel();
    for v in [1.0, 2.0, 3.0] {
        exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": v}));
    }
    exec(&mut h, "develop.set", json!({"control": "color.vibrance", "value": 20.0}));
    for _ in 0..10 {
        h.step();
    }
    h
}

fn history_groups_of(h: &Headless) -> Vec<lcc_engine::history_groups::Group> {
    let id = h.app.session.active().expect("a photo");
    lcc_engine::history_groups::groups(&h.app.session.catalog.photo(id).expect("it").history)
}

// #199: Return to Latest is offered when the photo is at a step before the last, and at no other time
#[test]
fn return_to_latest_is_offered_only_before_the_last_step() {
    let mut h = history_of_two_groups();
    let id = h.app.session.active().expect("a photo");
    let len = h.app.session.catalog.photo(id).expect("it").history.len();
    assert!(len >= 4, "{len} steps");
    let offered = |h: &mut Headless| {
        for _ in 0..4 {
            h.step();
        }
        widget(h, "button:historyLatest").is_some()
    };
    assert!(!offered(&mut h), "no step gone back to: nothing to return to");
    for (index, expected) in [(len - 1, false), (len - 2, true), (1, true), (0, true)] {
        exec(&mut h, "history.restore", json!({"index": index}));
        assert_eq!(offered(&mut h), expected, "at step {index} of {len}");
    }
    // a cursor a synced catalog may carry: on the last step, past it, at the end of the numbers: no step is gone back to
    for cursor in [len - 1, len, usize::MAX] {
        h.app.session.catalog.apply(lcc_catalog::Op::SetHistoryCursor { id, cursor: Some(cursor) }).expect("a cursor");
        assert!(!offered(&mut h), "the cursor at {cursor} of {len} steps");
    }
    h.app.session.catalog.apply(lcc_catalog::Op::SetHistoryCursor { id, cursor: Some(len - 2) }).expect("a cursor");
    assert!(offered(&mut h), "one before the last");
    // a click returns, and the button goes
    let ran = click_logging(&mut h, "button:historyLatest");
    assert!(ran.iter().any(|c| c == "history.latest"), "{ran:?}");
    assert!(!offered(&mut h), "at the latest again");
    let photo = h.app.session.catalog.photo(id).expect("it");
    assert_eq!(photo.history_index(), Some(len - 1));
}

// #199: a group of several steps says how many, one step does not
#[test]
fn a_history_group_says_how_many_steps_it_holds_only_when_it_holds_several() {
    let h = history_of_two_groups();
    let groups = history_groups_of(&h);
    let texts = h.view.painted_text();
    let several: Vec<_> = groups.iter().filter(|g| g.end > g.start).collect();
    assert!(!several.is_empty() && groups.iter().any(|g| g.end == g.start), "the premise: a group of several and a group of one: {groups:?}");
    let id = h.app.session.active().expect("a photo");
    let history = h.app.session.catalog.photo(id).expect("it").history.clone();
    for g in &groups {
        let title = right::group_title(g.section.as_deref(), &history[g.start].label, &h.app.session.presets);
        let n = g.end - g.start + 1;
        if g.end > g.start {
            assert!(texts.contains(&format!("{title} ({n})")), "{title} ({n}) is on show: {texts:?}");
        } else {
            assert!(texts.contains(&title), "{title} is on show: {texts:?}");
            assert!(!texts.iter().any(|t| t.starts_with(&format!("{title} ("))), "no count on a single step: {title}");
        }
    }
}

// #199: the chevron of a group of several opens it, the rest of its row goes to its newest step, and a step of one has no chevron
#[test]
fn a_history_groups_chevron_opens_it_and_the_rest_of_its_row_goes_to_its_newest_step() {
    let mut h = history_of_two_groups();
    let group = history_groups_of(&h).into_iter().find(|g| g.end > g.start).expect("a group of several");
    let row = format!("historyGroup:{}", group.start);
    let inside = |h: &Headless| (group.start..=group.end).filter(|i| widget(h, &format!("history:{i}")).is_some()).count();
    assert_eq!(inside(&h), 0, "closed: no step of it on show");
    // just inside the chevron's 20 points opens it and goes nowhere; at 20 and past it the row restores the newest step
    let r = widget(&h, &row).expect("the group's row");
    for (dx, opens) in [(19.5, true), (20.0, false), (20.5, false), (60.0, false)] {
        // (closed again first)
        if inside(&h) > 0 {
            let r = widget(&h, &row).expect("the row");
            click_at_logging(&mut h, pos2(r.left() + 10.0, r.center().y));
            assert_eq!(inside(&h), 0, "closed again");
        }
        let r = widget(&h, &row).unwrap_or(r);
        let ran = click_at_logging(&mut h, pos2(r.left() + dx, r.center().y));
        let restored = ran.iter().any(|c| c == "history.restore");
        assert_eq!(restored, !opens, "{dx} points in: {ran:?}");
        assert_eq!(inside(&h) > 0, opens, "{dx} points in: the group {}", if opens { "opens" } else { "stays shut" });
    }
    // opened, its steps are listed newest first, each restores its own step, and the chevron shuts it
    let r = widget(&h, &row).expect("the row");
    if inside(&h) == 0 {
        click_at_logging(&mut h, pos2(r.left() + 10.0, r.center().y));
    }
    assert_eq!(inside(&h), group.end - group.start + 1, "every step of the group is listed");
    let tops: Vec<f32> = (group.start..=group.end).rev().map(|i| widget(&h, &format!("history:{i}")).expect("a step").top()).collect();
    assert!(tops.windows(2).all(|w| w[0] < w[1]), "newest first: {tops:?}");
    let ran = click_logging(&mut h, &format!("history:{}", group.start));
    assert!(ran.iter().any(|c| c == "history.restore"), "{ran:?}");
    let id = h.app.session.active().expect("a photo");
    assert_eq!(h.app.session.catalog.photo(id).expect("it").history_index(), Some(group.start), "the step clicked");
    let r = widget(&h, &row).expect("the row");
    click_at_logging(&mut h, pos2(r.left() + 10.0, r.center().y));
    assert_eq!(inside(&h), 0, "the chevron shut it");
    // a group of one steps onto its step at any x, and has no chevron to open
    let single = history_groups_of(&h).into_iter().find(|g| g.end == g.start && g.start > 0).expect("a group of one");
    let r = widget(&h, &format!("historyGroup:{}", single.start)).expect("its row");
    let ran = click_at_logging(&mut h, pos2(r.left() + 10.0, r.center().y));
    assert!(ran.iter().any(|c| c == "history.restore"), "a single step restores from its left edge too: {ran:?}");
}
