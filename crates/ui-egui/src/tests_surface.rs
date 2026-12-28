use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::control::ControlRequest;
use crate::headless::Headless;
use crate::state::{Dialog, RightPanel, ViewMode};
use crate::surface::{EventSink, SurfaceStore};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

#[derive(Clone, Default)]
struct MemStore(Arc<std::sync::Mutex<Option<String>>>);

impl SurfaceStore for MemStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, text: &str) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(text.to_string());
        Ok(())
    }
}

fn demo_with(store: MemStore, enabled: bool) -> Headless {
    if enabled {
        let motion = lcc_surface::settings::MotionSettings { speed: 1.0, acceleration: 1.0, ..Default::default() };
        let s = lcc_surface::SurfaceSettings { enabled: true, motion, tuning: Default::default(), ..Default::default() };
        store.save(&s.to_json()).unwrap();
    }
    let services = Services { png: None, surface_store: Some(Box::new(store)), ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(T);
    h
}

fn demo() -> Headless {
    demo_with(MemStore::default(), true)
}

fn request_on(h: &mut Headless, conn: u64, sink: &EventSink, method: &str, params: Value) -> Value {
    let (req, rx) = ControlRequest::new(method, params);
    let req = req.on_connection(conn, sink.clone());
    h.control_sender().send(req).unwrap();
    let t0 = Instant::now();
    loop {
        h.step();
        if let Ok(v) = rx.try_recv() {
            return v;
        }
        assert!(t0.elapsed() < T, "no reply to {method}");
    }
}

fn sink() -> (EventSink, Receiver<Value>) {
    let (tx, rx) = channel();
    (EventSink { tx, open: Arc::new(AtomicBool::new(true)) }, rx)
}

fn exposure(h: &Headless) -> f64 {
    let id = h.app.session.active().unwrap();
    h.app.session.develop_of(id).unwrap().light.exposure
}

fn open_photo(h: &mut Headless) {
    let first = h.app.session.visible_cloned()[0];
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first.0]}}), T)["ok"], true);
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.right = RightPanel::Edit;
    h.settle(T);
}

fn finish_gesture(h: &mut Headless) {
    for _ in 0..70 {
        h.step();
    }
}

fn input(h: &mut Headless, events: Value) -> Value {
    h.request("engine.execute", json!({"command": "surface.input", "params": {"events": events}}), T)
}

#[test]
fn pairing_then_subscribe_and_turn_over_a_connection() {
    let mut h = demo();
    open_photo(&mut h);
    let (sink1, events1) = sink();

    let r = request_on(&mut h, 7, &sink1, "surface.hello", json!({"protocol": 1, "client": "test"}));
    assert_eq!(r["result"]["paired"], false, "{r}");
    let r = request_on(&mut h, 7, &sink1, "surface.input", json!({"events": [{"control": "dial", "ticks": 5}]}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(r["error"].as_str().unwrap().contains("isn't paired"));

    let r = request_on(&mut h, 7, &sink1, "surface.pair", json!({"client": "test", "name": "Test Plugin"}));
    assert_eq!(r["result"]["status"], "pending", "{r}");
    let (req, code) = (r["result"]["request"].as_str().unwrap().to_string(), r["result"]["code"].as_str().unwrap().to_string());
    assert_eq!(code.len(), 6);
    h.app.ui.dialog = Some(Dialog::Settings { tab: "controls".into() });
    h.settle(T);
    assert!(h.painted_text().iter().any(|t| t.contains(&code)), "the code is shown");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:surfaceApprove-test"}), T)["ok"], true);
    h.settle(T);
    assert_eq!(h.app.surface.settings().paired.len(), 1);
    let r = request_on(&mut h, 7, &sink1, "surface.pair", json!({"request": req}));
    assert_eq!(r["result"]["status"], "approved", "{r}");
    let token = r["result"]["token"].as_str().unwrap().to_string();
    h.app.ui.dialog = None;

    let (sink2, events2) = sink();
    let r = request_on(&mut h, 8, &sink2, "surface.hello", json!({"protocol": 1, "token": token}));
    assert_eq!(r["result"]["paired"], true, "{r}");
    let r = request_on(&mut h, 9, &sink2, "surface.hello", json!({"token": "forged"}));
    assert_eq!(r["result"]["paired"], false);
    let r = request_on(&mut h, 8, &sink2, "surface.subscribe", json!({"device": "mx-creative-console"}));
    assert_eq!(r["ok"], true, "{r}");
    let layout = &r["result"]["layout"];
    assert_eq!(layout["dials"][1]["binding"]["target"], "light.exposure");
    assert_eq!(layout["keys"].as_array().unwrap().len(), 9);

    let before = exposure(&h);
    let r = request_on(&mut h, 8, &sink2, "surface.input", json!({"events": [{"control": "roller", "ticks": 3}, {"control": "roller", "ticks": 2}]}));
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
    assert!(exposure(&h) > before, "{} > {before}", exposure(&h));
    assert!(h.painted_text().iter().any(|t| t == "Exposure"), "the on-screen readout");
    let pushed: Vec<Value> = events2.try_iter().collect();
    let last = pushed.iter().rev().find(|e| e["event"] == "surface.layout").unwrap_or_else(|| panic!("no layout pushed: {pushed:?}"));
    let shown: f64 = last["layout"]["dials"][1]["value"].as_str().unwrap().trim_start_matches('+').parse().unwrap();
    assert!((shown - exposure(&h)).abs() < 0.006, "the pushed value is the photo's: {shown} vs {}", exposure(&h));

    assert!(events1.try_iter().next().is_none());

    finish_gesture(&mut h);
    let after = exposure(&h);
    assert_eq!(h.request("engine.execute", json!({"command": "edit.undo"}), T)["ok"], true);
    assert!((exposure(&h) - before).abs() < 1e-9, "one undo puts the whole turn back: {} vs {before} (was {after})", exposure(&h));

    assert_eq!(h.request("engine.execute", json!({"command": "surface.forget", "params": {"client": "nobody"}}), T)["ok"], false);
    assert_eq!(h.request("engine.execute", json!({"command": "surface.forget", "params": {"client": "test"}}), T)["ok"], true);
    let r = request_on(&mut h, 10, &sink2, "surface.hello", json!({"token": token}));
    assert_eq!(r["result"]["paired"], false);
}

#[test]
fn pages_follow_crop_and_keys_run_commands() {
    let mut h = demo();
    open_photo(&mut h);
    let state = |h: &mut Headless| h.request("engine.execute", json!({"command": "surface.state"}), T)["result"].clone();
    let s = state(&mut h);
    assert_eq!((s["keyPage"].as_str(), s["dialPage"].as_str()), (Some("Page 1"), Some("Dial Page")), "{s}");
    assert!(s["context"].as_str().unwrap().starts_with("develop"), "{s}");
    h.app.ui.right = RightPanel::Crop;
    h.settle(T);
    let s = state(&mut h);
    assert_eq!((s["context"].as_str(), s["keyPage"].as_str(), s["dialPage"].as_str()), (Some("crop"), Some("Crop"), Some("Crop")), "{s}");

    assert_eq!(input(&mut h, json!([{"control": "roller", "ticks": 50}]))["ok"], true);
    finish_gesture(&mut h);
    let id = h.app.session.active().unwrap();
    assert!(h.app.session.develop_of(id).unwrap().crop.geometry.angle.abs() > 0.1);

    h.app.ui.right = RightPanel::Edit;
    h.settle(T);
    assert_eq!(state(&mut h)["keyPage"], "Page 1");

    let before = h.app.session.active();
    assert_eq!(input(&mut h, json!([{"control": "key.2", "press": true}, {"control": "key.2", "press": false}]))["ok"], true);
    h.settle(T);
    assert_ne!(h.app.session.active(), before);

    assert_eq!(input(&mut h, json!([{"control": "pad.4", "press": true}]))["ok"], true);
    assert_eq!(state(&mut h)["dialPage"], "White Balance");
}

#[test]
fn settings_tab_learn_and_edit_a_key() {
    let store = MemStore::default();
    let mut h = demo_with(store.clone(), true);
    open_photo(&mut h);
    assert_eq!(h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "controls"}}), T)["ok"], true);
    h.settle(T);
    for id in [
        "button:surfaceControl-key.1",
        "button:surfaceDevice-dialpad",
        "button:surfaceSection-feel",
        "check:surface.touchFind",
        "check:surface.enabled",
        "combo:surfaceProfile",
    ] {
        assert!(h.app.widgets.iter().any(|(w, _)| w == id), "{id}");
    }

    let clip = h.app.widgets.iter().find(|(w, _)| w == "check:surface.touchFind").map(|(_, r)| *r).unwrap();
    assert!(clip.bottom() < 900.0, "Touch to find is on screen: {clip:?}");
    assert!(h.app.surface.runtime.learning());
    let before = h.app.session.active();
    assert_eq!(input(&mut h, json!([{"control": "key.5", "press": true}]))["ok"], true);
    h.settle(T);
    assert_eq!(h.app.surface.editor.control.as_deref(), Some("key.5"));
    assert_eq!(h.app.session.active(), before, "a learnt press doesn't act");
    assert!(h.app.widgets.iter().any(|(w, _)| w == "field:surfaceActionSearch"), "the selected key's editor");

    let exposure_before = exposure(&h);
    assert_eq!(input(&mut h, json!([{"control": "dial", "ticks": 1}]))["ok"], true);
    assert_eq!(input(&mut h, json!([{"control": "dial", "ticks": 3}]))["ok"], true);
    h.settle(T);
    assert_eq!(h.app.surface.editor.device, "dialpad");
    assert_eq!(h.app.surface.editor.control.as_deref(), Some("dial"));
    assert_eq!(exposure(&h), exposure_before, "a touched dial is found, not turned");
    assert!(h.app.widgets.iter().any(|(w, _)| w == "button:surfaceControl-dial"), "the Dialpad is drawn");

    h.app.surface.editor.filter = "Highlights".into();
    h.settle(T);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "item:surfaceAction-v.light.highlights"}), T)["ok"], true);
    h.settle(T);
    let p = h.app.surface.settings().active_profile().unwrap().clone();
    assert!(
        p.pages.iter().any(|pg| pg.bindings.get("dial") == Some(&lcc_surface::Binding::value("light.highlights"))),
        "the dial moves Highlights now"
    );

    for s in ["pages", "feel", "readout", "setup", "layout"] {
        assert_eq!(h.request("ui.clickWidget", json!({"id": format!("button:surfaceSection-{s}")}), T)["ok"], true);
        h.settle(T);
    }
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:surfaceDevice-keypad"}), T)["ok"], true);
    h.settle(T);

    let profile = h.app.surface.settings().profile.clone();
    let mut s = h.app.surface.settings().clone();
    let page = s.profiles.iter_mut().find(|p| p.name == profile).unwrap().pages.iter_mut().find(|p| p.name == "Page 1").unwrap();
    page.bindings.insert("key.5".into(), lcc_surface::Binding::value("light.contrast"));
    assert_eq!(h.request("engine.execute", json!({"command": "surface.settings", "params": {"settings": s}}), T)["ok"], true);
    h.settle(T);
    assert!(h.painted_text().iter().any(|t| t == "Contrast"), "the key shows its new label");
    h.app.ui.dialog = None;

    h.settle(T);
    for _ in 0..40 {
        h.step();
    }
    assert!(!h.app.surface.runtime.learning(), "Touch to find stopped with the page");

    assert_eq!(input(&mut h, json!([{"control": "key.5", "press": true}, {"control": "dial", "ticks": 4}]))["ok"], true);
    finish_gesture(&mut h);
    let id = h.app.session.active().unwrap();
    assert!(h.app.session.develop_of(id).unwrap().light.contrast > 0.0);

    for _ in 0..40 {
        h.step();
    }
    assert!(store.load().unwrap().unwrap().contains("light.contrast"));
}

#[test]
fn tactilebridge_settings_import_and_damaged_files() {
    let dir = lcc_testkit::TempDir::new("lc-surface-tb");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("settings.json");
    std::fs::write(
        &path,
        r##"{"controls": {"globalSpeedMultiplier": 1.2, "adjustmentProfiles": {"Kelvin": {"speedMultiplier": 0.3}}},
            "osd": {"opacity": 0.6, "position": "Up"},
            "toolContext": {"contexts": {"Crop": {"buttons": ["SwitchCropOrientation"], "encoders": ["Zoom"]}}}}"##,
    )
    .unwrap();
    let mut h = demo();
    let r = h.request("engine.execute", json!({"command": "surface.import", "params": {"path": path.to_string_lossy()}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["profile"], "TactileBridge");
    let s = h.app.surface.settings();
    assert_eq!((s.motion.speed, s.tuning["wb.temp"].speed, s.osd.opacity), (1.2, 0.3, 0.6));
    assert!(r["result"]["report"]["mapped"].as_array().unwrap().len() > 3);

    std::fs::write(&path, "{not json").unwrap();
    let r = h.request("engine.execute", json!({"command": "surface.import", "params": {"path": path.to_string_lossy()}}), T);
    assert_eq!(r["ok"], false);
    let r = h.request("engine.execute", json!({"command": "surface.import", "params": {"path": dir.join("missing.lp5").to_string_lossy()}}), T);
    assert_eq!(r["ok"], false);
    let _ = std::fs::remove_dir_all(&dir);
    // a damaged settings file: defaults, a notice, the file kept until something changes
    let store = MemStore::default();
    store.save("{ damaged").unwrap();
    let services = Services { png: None, surface_store: Some(Box::new(store.clone())), ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1000.0, 700.0], 1.0);
    h.settle(T);
    assert!(h.app.surface.load_error.is_some());
    assert_eq!(store.load().unwrap().as_deref(), Some("{ damaged"));
}

#[test]
fn surfaces_are_off_until_turned_on_and_hostile_input_is_refused() {
    let mut h = demo_with(MemStore::default(), false);
    let (sink1, _rx) = sink();
    let r = request_on(&mut h, 3, &sink1, "surface.subscribe", json!({}));
    assert!(r["error"].as_str().unwrap().contains("switched off"), "{r}");
    h.app.surface.runtime.settings_mut().enabled = true;
    for bad in [
        json!({}),
        json!({"events": 5}),
        json!({"events": [{"control": "dial"}]}),
        json!({"events": [{"ticks": 1}]}),
        json!({"events": [{"control": "dial", "ticks": "x"}]}),
    ] {
        let r = h.request("engine.execute", json!({"command": "surface.input", "params": bad}), T);
        assert_eq!(r["ok"], false, "{r}");
    }
    let many: Vec<Value> = (0..300).map(|_| json!({"control": "dial", "ticks": 1})).collect();
    assert_eq!(input(&mut h, Value::Array(many))["ok"], false);
    let r = input(&mut h, json!([{"control": "dial", "ticks": 1e300}, {"control": "key.1", "press": true, "page": 99999}]));
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    let r = h.request("surface.icons", json!({"names": ["exposure", "nope"]}), T);
    assert!(r["result"]["exposure"].as_str().unwrap().contains("<svg"));
    assert!(r["result"].get("nope").is_none());
}

#[test]
fn a_plugin_lists_the_actions_runs_them_and_watches_their_values() {
    let mut h = demo();
    open_photo(&mut h);

    let (s, events) = sink();
    let r = request_on(&mut h, 21, &s, "surface.catalog", json!({}));
    assert_eq!(r["ok"], true, "{r}");
    let entries = r["result"]["entries"].as_array().unwrap();
    let exp = entries.iter().find(|e| e["key"] == "v.light.exposure").expect("exposure is listed");
    assert_eq!((exp["label"].as_str(), exp["value"].as_bool(), exp["icon"].as_str()), (Some("Exposure"), Some(true), Some("exposure")));
    assert!(entries.iter().any(|e| e["key"] == "c.edit.undo" && e["value"] == false));
    assert!(r["result"]["groups"].as_array().unwrap().len() > 5);

    let before = exposure(&h);
    let r = request_on(&mut h, 0, &s, "surface.input", json!({"events": [{"action": "v.light.exposure", "ticks": 4}]}));
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..3 {
        h.step();
    }
    assert!(exposure(&h) > before);
    finish_gesture(&mut h);

    request_on(
        &mut h,
        0,
        &s,
        "surface.input",
        json!({"events": [{"action": "v.light.exposure", "press": true}, {"action": "v.light.exposure", "press": false}]}),
    );
    h.settle(T);
    assert!(exposure(&h).abs() < 1e-9, "{}", exposure(&h));

    let r = request_on(&mut h, 0, &s, "surface.input", json!({"events": [{"action": "v.nope", "ticks": 1}]}));
    assert_eq!(r["ok"], false, "{r}");

    let r = request_on(&mut h, 0, &s, "surface.watch", json!({"targets": ["light.contrast"]}));
    assert_eq!(r["ok"], false, "subscribe first: {r}");
    assert_eq!(request_on(&mut h, 0, &s, "surface.subscribe", json!({}))["ok"], true);
    let r = request_on(&mut h, 0, &s, "surface.watch", json!({"targets": ["light.contrast", "nope"]}));
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    let pushed: Vec<Value> = events.try_iter().collect();
    let last = pushed.iter().rev().find(|e| e["event"] == "surface.layout").expect("a layout with values");
    assert_eq!(last["layout"]["values"]["light.contrast"]["value"], "0", "{last}");
    assert!(last["layout"]["values"].get("nope").is_none());
}

#[derive(Default)]
struct FakeLogi {
    token: std::sync::Mutex<Option<String>>,
    port: std::sync::Mutex<Option<u16>>,
}

impl crate::surface_plugin::PluginInstaller for FakeLogi {
    fn name(&self) -> String {
        "test plugin".into()
    }
    fn status(&self) -> crate::surface_plugin::PluginStatus {
        crate::surface_plugin::PluginStatus { host: Some("Logi Options+".into()), installed: Some("1.0.2".into()), package: None, package_path: None }
    }
    fn install(&self, _port: u16) -> Result<String, String> {
        Ok(String::new())
    }
    fn uninstall(&self) -> Result<String, String> {
        Ok(String::new())
    }
    fn plugin_token(&self) -> Option<String> {
        self.token.lock().unwrap().clone()
    }
    fn provision(&self, token: Option<&str>, port: u16) -> Result<(), String> {
        if let Some(t) = token {
            *self.token.lock().unwrap() = Some(t.to_string());
        }
        *self.port.lock().unwrap() = Some(port);
        Ok(())
    }
}

#[test]
fn an_installed_logi_plugin_works_with_no_setup_and_settings_show_the_edited_page() {
    let store = MemStore::default();
    let logi = Arc::new(FakeLogi::default());
    let services = Services { png: None, surface_store: Some(Box::new(store.clone())), surface_plugin: Some(logi.clone()), ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(T);
    open_photo(&mut h);
    assert!(h.app.surface.settings().enabled, "on by itself");
    let token = logi.token.lock().unwrap().clone().expect("the plugin got a token");
    assert_eq!(*logi.port.lock().unwrap(), Some(lcc_surface::settings::DEFAULT_PORT));
    for _ in 0..40 {
        h.step();
    }
    assert!(store.load().unwrap().unwrap().contains("logi-plugin"), "trusted and saved");

    let (s, events) = sink();
    let r = request_on(&mut h, 31, &s, "surface.hello", json!({"protocol": 1, "client": "logi-plugin", "token": token}));
    assert_eq!(r["result"]["paired"], true, "{r}");
    assert_eq!(request_on(&mut h, 31, &s, "surface.subscribe", json!({}))["ok"], true);
    assert_eq!(h.app.surface.pairing.waiting().count(), 0);

    crate::surface_plugin::auto_setup(&mut h.app);
    assert_eq!(logi.token.lock().unwrap().as_deref(), Some(token.as_str()));

    let page_before = h.app.surface.runtime.pages().clone();
    h.app.ui.dialog = Some(Dialog::Settings { tab: "general".into() });
    h.settle(T);
    assert!(!h.app.surface.runtime.context().starts_with("dialog"), "{}", h.app.surface.runtime.context());
    assert_eq!(h.app.surface.runtime.pages(), &page_before);

    h.app.ui.dialog = Some(Dialog::Settings { tab: "controls".into() });
    h.app.surface.editor.page = Some("Page 2".into());
    h.settle(T);
    assert_eq!(h.app.surface.runtime.pages().get(&lcc_surface::PageGroup::Keys).map(String::as_str), Some("Page 2"));
    let pushed: Vec<Value> = events.try_iter().collect();
    let last = pushed.iter().rev().find(|e| e["event"] == "surface.layout").expect("pushed");
    assert_eq!(last["layout"]["keyPage"], "Page 2", "the console follows the editor");

    assert_eq!(h.request("ui.clickWidget", json!({"id": "check:surface.enabled"}), T)["ok"], true);
    h.settle(T);
    assert!(!h.app.surface.settings().enabled && h.app.surface.settings().off_by_user);
    crate::surface_plugin::auto_setup(&mut h.app);
    assert!(!h.app.surface.settings().enabled, "off stays off");
}

#[test]
fn white_balance_on_several_photos_moves_each_from_its_own_value() {
    let mut h = demo();
    open_photo(&mut h);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    let wb = |h: &Headless, id: u64| {
        let d = h.app.session.develop_of(lcc_catalog::PhotoId(id)).unwrap();
        (d.wb.temp, d.wb.tint, d.light.contrast)
    };

    for (id, temp, tint) in [(ids[1], 4200.0, 12.0), (ids[2], 9000.0, -20.0)] {
        let r =
            h.request("engine.execute", json!({"command": "develop.set", "params": {"ids": [id], "values": {"wb.temp": temp, "wb.tint": tint}}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": ids}}), T)["ok"], true);
    h.settle(T);
    assert_eq!(h.request("engine.execute", json!({"command": "surface.applyToSelected", "params": {"on": true}}), T)["ok"], true);
    let before: Vec<_> = ids.iter().map(|i| wb(&h, *i)).collect();
    let (s, _rx) = sink();
    for (action, ticks) in [("v.wb.temp", 6), ("v.wb.tint", 4), ("v.light.contrast", 5)] {
        let r = request_on(&mut h, 0, &s, "surface.input", json!({"events": [{"action": action, "ticks": ticks}]}));
        assert_eq!(r["ok"], true, "{r}");

        for _ in 0..3 {
            h.step();
        }
        if action == "v.wb.temp" {
            assert!(wb(&h, ids[1]).0 > before[1].0, "photo 2 follows the dial while it turns");
            assert!(h.app.session.interaction.is_some(), "still the same gesture");
        }
        finish_gesture(&mut h);
    }
    let after: Vec<_> = ids.iter().map(|i| wb(&h, *i)).collect();

    let d1 = (after[1].0 - before[1].0, after[1].1 - before[1].1, after[1].2 - before[1].2);
    let d2 = (after[2].0 - before[2].0, after[2].1 - before[2].1, after[2].2 - before[2].2);
    assert!(d1.0 > 0.0 && (d1.0 - d2.0).abs() < 1e-6, "temp moved by the same amount: {d1:?} {d2:?}");
    assert!(d1.1 > 0.0 && (d1.1 - d2.1).abs() < 1e-6, "tint too: {d1:?} {d2:?}");
    assert!(d1.2 > 0.0 && (d1.2 - d2.2).abs() < 1e-6, "contrast too: {d1:?} {d2:?}");
    assert!((after[1].0 - after[2].0).abs() > 4000.0, "not copied from one photo: {after:?}");

    assert!(after[0] != before[0]);

    for _ in 0..3 {
        assert_eq!(h.request("engine.execute", json!({"command": "edit.undo"}), T)["ok"], true);
    }
    let back: Vec<_> = ids.iter().map(|i| wb(&h, *i)).collect();
    assert_eq!(back[1], before[1]);
    assert_eq!(back[2], before[2]);
}

#[test]
fn a_dial_with_auto_sync_gives_every_selected_photo_the_same_value_after_each_bump() {
    let mut h = demo();
    open_photo(&mut h);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(4).map(|p| p.0).collect();
    let values = |h: &Headless, id: u64| {
        let d = h.app.session.develop_of(lcc_catalog::PhotoId(id)).unwrap();
        [d.wb.temp, d.wb.tint, d.light.exposure]
    };
    // each photo starts on a white balance and an exposure of its own
    let starts = [(5200.0, 4.0, 0.0), (4200.0, 12.0, 0.5), (9000.0, -20.0, -0.7), (6100.0, 0.0, 1.1)];
    for (&id, (temp, tint, exposure)) in ids.iter().zip(starts) {
        let set = json!({"wb.temp": temp, "wb.tint": tint, "light.exposure": exposure});
        let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"ids": [id], "values": set}}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    for (command, params) in [("library.select", json!({"ids": ids, "active": ids[0]})), ("develop.autoSync", json!({"on": true}))] {
        let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
        assert_eq!(r["ok"], true, "{r}");
    }
    h.settle(T);
    let before: Vec<_> = ids.iter().map(|i| values(&h, *i)).collect();
    // the other photos' thumbnails, as the filmstrip draws them
    let pictures = |h: &Headless| -> Vec<Option<u64>> {
        ids[1..].iter().map(|&i| h.app.renderer.textures.get(&crate::render::Slot::Thumb(lcc_catalog::PhotoId(i))).map(|t| t.key)).collect()
    };
    let old_pictures = pictures(&h);
    let (s, _rx) = sink();
    // quick Temp, Tint and Exposure bumps: several in one turn of a dial, from one dial to
    // another, and after letting it rest
    let bumps = [
        ("v.wb.temp", 0, false),
        ("v.wb.temp", 0, false),
        ("v.wb.temp", 0, true),
        ("v.light.exposure", 2, false),
        ("v.light.exposure", 2, false),
        ("v.wb.tint", 1, false),
        ("v.wb.tint", 1, true),
        ("v.light.exposure", 2, true),
        ("v.wb.temp", 0, false),
    ];
    let mut turned = [false; 3];
    for (n, (action, slider, rest)) in bumps.into_iter().enumerate() {
        let was = values(&h, ids[0]);
        let r = request_on(&mut h, 0, &s, "surface.input", json!({"events": [{"action": action, "ticks": 6}]}));
        assert_eq!(r["ok"], true, "{r}");
        for _ in 0..3 {
            h.step();
        }
        turned[slider] = true;
        let active = values(&h, ids[0]);
        assert!(active[slider] != was[slider], "bump {n} ({action}) moved the photo on screen");
        assert_eq!(h.app.session.last_change.as_ref().map(|c| c.photos), Some(4), "bump {n}: the readout counts every photo");
        let follows = |h: &Headless, when: &str| {
            for &id in &ids[1..] {
                let v = values(h, id);
                for k in (0..3).filter(|k| turned[*k]) {
                    assert!((v[k] - active[k]).abs() < 1e-6, "bump {n} ({action}) {when}: photo {id} has {v:?}, the one on screen {active:?}");
                }
            }
        };
        follows(&h, "while the dial turns");
        if rest {
            finish_gesture(&mut h);
            follows(&h, "after the dial rests");
        }
    }
    // once the dial rests the other photos' pictures follow, with the same photo still on screen
    finish_gesture(&mut h);
    h.settle(T);
    for (n, (old, new)) in old_pictures.iter().zip(pictures(&h)).enumerate() {
        assert!(new.is_some() && new != *old, "photo {} still shows its old picture: {old:?} → {new:?}", ids[n + 1]);
    }
    // looking at another photo of the selection changes no values
    let turned_to: Vec<_> = ids.iter().map(|i| values(&h, *i)).collect();
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": ids, "active": ids[2]}}), T)["ok"], true);
    h.settle(T);
    assert_eq!(ids.iter().map(|i| values(&h, *i)).collect::<Vec<_>>(), turned_to);
    // undo walks back through the turns, never more than one step per bump
    let mut undone = 0;
    while ids.iter().map(|i| values(&h, *i)).collect::<Vec<_>>() != before && undone < 9 {
        assert_eq!(h.request("engine.execute", json!({"command": "edit.undo"}), T)["ok"], true);
        undone += 1;
    }
    assert_eq!(ids.iter().map(|i| values(&h, *i)).collect::<Vec<_>>(), before, "after {undone} undo steps");
}

fn bind_key(h: &mut Headless, control: &str, b: lcc_surface::Binding) {
    let page = h.app.surface.runtime.pages().get(&lcc_surface::PageGroup::Keys).cloned().unwrap();
    let s = h.app.surface.runtime.settings_mut();
    let cur = s.profile.clone();
    let p = s.profiles.iter_mut().find(|p| p.name == cur).unwrap();
    p.pages.iter_mut().find(|q| q.name == page).unwrap().bindings.insert(control.into(), b);
}

#[test]
fn console_erase_works_while_held_and_delete_needs_a_hold() {
    use lcc_surface::Binding;
    let mut h = demo();
    open_photo(&mut h);
    bind_key(&mut h, "key.1", Binding::command("brush.erase"));

    assert_eq!(input(&mut h, json!([{"control": "key.1", "press": true}]))["ok"], true);
    h.settle(T);
    assert!(h.app.ui.brush_erase, "erasing while held");
    assert_eq!(h.app.ui.tool, "brush");
    assert_eq!(input(&mut h, json!([{"control": "key.1", "press": false}]))["ok"], true);
    h.settle(T);
    assert!(!h.app.ui.brush_erase, "back to painting when let go");

    assert_eq!(h.app.surface.runtime.context(), "masking.mask.brush");
    bind_key(&mut h, "key.4", Binding::command_with("tool.brush", json!({"new": true})));
    assert_eq!(input(&mut h, json!([{"control": "key.4", "press": true}, {"control": "key.4", "press": false}]))["ok"], true);
    h.settle(T);
    let layout = serde_json::to_value(crate::surface::layout(&h.app, &lcc_surface::devices::MX_CREATIVE_CONSOLE)).unwrap();
    let keys = layout["keys"].as_array().cloned().unwrap_or_default();
    let new_brush = keys.iter().find(|k| k["control"] == "key.4").cloned().unwrap_or_default();
    assert_ne!(new_brush["active"], true, "{new_brush}");

    assert_eq!(h.request("engine.execute", json!({"command": "tool.done"}), T)["ok"], true);
    h.settle(T);
    bind_key(&mut h, "key.3", Binding::command("photo.delete"));
    let n = h.app.session.visible_cloned().len();
    assert_eq!(input(&mut h, json!([{"control": "key.3", "press": true}, {"control": "key.3", "press": false}]))["ok"], true);
    let osd = h.request("engine.execute", json!({"command": "surface.state"}), T)["result"]["osd"].clone();
    assert!(osd["notice"].as_str().is_some_and(|t| t.starts_with("Hold the key")), "{osd}");
    h.settle(T);
    assert_eq!(h.app.session.visible_cloned().len(), n, "a quick press deletes nothing");

    assert_eq!(input(&mut h, json!([{"control": "key.3", "press": true}]))["ok"], true);
    for _ in 0..60 {
        h.step();
    }
    assert_eq!(input(&mut h, json!([{"control": "key.3", "press": false}]))["ok"], true);
    h.settle(T);
    assert_eq!(h.app.session.visible_cloned().len(), n - 1, "held: deleted");
}

/// A window with nothing to draw runs no frames, so the last frame's time is old when a surface's next message wakes it.
/// What arrives is timed by the frame that handles it: a quick press of a destructive key still runs nothing, on each
/// path a surface's input takes (the socket, the command, MIDI), and a dial turn starts a gesture that lasts.
#[test]
fn input_to_an_idle_window_is_timed_by_the_frame_that_takes_it() {
    use lcc_surface::Binding;
    let mut h = demo();
    open_photo(&mut h);
    bind_key(&mut h, "key.3", Binding::command("photo.delete"));
    let s = h.app.surface.runtime.settings_mut();
    let cur = s.profile.clone();
    s.profiles.iter_mut().find(|p| p.name == cur).unwrap().base.insert("midi.note.1.46".into(), Binding::command("photo.delete"));
    let (sink, _events) = sink();
    let photos = |h: &mut Headless| h.app.session.visible_cloned().len();
    let n = photos(&mut h);
    let idle = |h: &mut Headless, seconds: f64| {
        h.settle(T);
        h.time += seconds;
    };

    // press and release come apart, as a plugin sends them
    let mut ran = Vec::new();
    for path in ["socket", "command", "midi"] {
        idle(&mut h, 5.0);
        for down in [true, false] {
            let events = json!([{"control": "key.3", "press": down}]);
            let r = match path {
                "socket" => request_on(&mut h, 0, &sink, "surface.input", json!({"events": events})),
                "command" => input(&mut h, events),
                _ => {
                    let bytes = if down { [0x90u8, 46, 127] } else { [0x80, 46, 0] };
                    h.request("engine.execute", json!({"command": "surface.midiInput", "params": {"bytes": bytes}}), T)
                }
            };
            assert_eq!(r["ok"], true, "{path}: {r}");
        }
        if photos(&mut h) != n {
            ran.push(path);
        }
    }
    assert!(ran.is_empty(), "a quick press on an idle window deleted a photo: {ran:?}");

    // idle for less than the hold, then held for less than it: the two don't add up
    idle(&mut h, 0.5);
    assert_eq!(input(&mut h, json!([{"control": "key.3", "press": true}]))["ok"], true);
    for _ in 0..24 {
        h.step();
    }
    assert_eq!(input(&mut h, json!([{"control": "key.3", "press": false}]))["ok"], true);
    assert_eq!(photos(&mut h), n, "0.4 s is short of the hold");

    // held long enough, it still runs
    idle(&mut h, 5.0);
    assert_eq!(input(&mut h, json!([{"control": "key.3", "press": true}]))["ok"], true);
    for _ in 0..60 {
        h.step();
    }
    assert_eq!(input(&mut h, json!([{"control": "key.3", "press": false}]))["ok"], true);
    assert_eq!(photos(&mut h), n - 1, "held: deleted");

    // a turn's gesture is still open after the frame that took it, and its readout is up
    finish_gesture(&mut h);
    idle(&mut h, 5.0);
    let r = request_on(&mut h, 0, &sink, "surface.input", json!({"events": [{"action": "v.light.exposure", "ticks": 2}]}));
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.app.surface.adjusting(), "the gesture ended on its first tick");
    let osd = h.request("engine.execute", json!({"command": "surface.state"}), T)["result"]["osd"].clone();
    assert!(!osd.is_null(), "the readout aged out before it was drawn");
}

#[test]
fn a_loupedeck_plus_works_as_labelled_and_takes_a_loupedeck_profile() {
    let dir = lcc_testkit::TempDir::new("lc-surface-ld");
    let mut h = demo();
    open_photo(&mut h);

    let before = exposure(&h);
    assert_eq!(input(&mut h, json!([{"control": "ld.r33", "ticks": 20}]))["ok"], true);
    finish_gesture(&mut h);
    assert!(exposure(&h) > before, "the Exposure knob");

    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("ProfileInfo.json");
    let mut rotate = vec![Value::Null; 127];
    rotate[33] = json!("$Photo___Temperature");
    let mut press = vec![Value::Null; 127];
    press[95] = json!("$Photo___Undo");
    press[76] = json!("$@Generic___@Macro___0123");
    let profile = json!({"displayName": "Mine", "deviceType": "Loupedeck15", "layout": {"layoutModes": [
        {"modeName": "loupe", "workspaces": [{"pressActions": press, "rotateActions": rotate}]}]}});
    std::fs::write(&path, profile.to_string()).unwrap();
    let r = h.request("engine.execute", json!({"command": "surface.import", "params": {"path": path.to_string_lossy()}}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["device"], "loupedeck-plus");
    assert_eq!(r["result"]["report"]["dropped"].as_array().map(Vec::len), Some(1), "the macro is listed as left out");
    for p in &h.app.surface.settings().profiles {
        assert_eq!(p.base.get("ld.r33"), Some(&lcc_surface::Binding::value("wb.temp")), "{}", p.name);
    }
    let id = h.app.session.active().unwrap();
    let (exp, temp) = {
        let d = h.app.session.develop_of(id).unwrap();
        (d.light.exposure, d.wb.temp)
    };
    assert_eq!(input(&mut h, json!([{"control": "ld.r33", "ticks": 20}]))["ok"], true);
    finish_gesture(&mut h);
    let d = h.app.session.develop_of(id).unwrap();
    assert_eq!(d.light.exposure, exp);
    assert_ne!(d.wb.temp, temp);

    std::fs::write(&path, r#"{"deviceType": "Loupedeck15", "layout": 7}"#).unwrap();
    let r = h.request("engine.execute", json!({"command": "surface.import", "params": {"path": path.to_string_lossy()}}), T);
    assert_eq!(r["ok"], false);
    let _ = std::fs::remove_dir_all(&dir);
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("{id} is drawn"))
}

#[test]
fn the_ring_takes_dragged_actions_and_a_dial_refuses_a_one_press_action() {
    let mut h = demo();
    assert_eq!(h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "controls"}}), T)["ok"], true);
    h.settle(T);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:surfaceDevice-ring"}), T)["ok"], true);
    h.settle(T);

    let slots: Vec<egui::Rect> = (1..=8).map(|i| widget(&h, &format!("button:surfaceControl-ring.{i}"))).collect();
    let centre = slots.iter().fold(egui::Vec2::ZERO, |a, r| a + r.center().to_vec2()) / 8.0;
    let radii: Vec<f32> = slots.iter().map(|r| (r.center().to_vec2() - centre).length()).collect();
    assert!(radii.iter().all(|r| (r - radii[0]).abs() < 2.0 && *r > 40.0), "on a circle: {radii:?}");
    assert!(slots[0].center().y < centre.y - 30.0, "slot 1 at the top");
    let base = |h: &Headless, c: &str| h.app.surface.settings().active_profile().unwrap().base.get(c).cloned();
    assert_eq!(base(&h, "ring.1"), Some(lcc_surface::Binding::command("edit.undo")), "zero setup: the ring has actions");

    h.app.surface.editor.filter = "Highlights".into();
    h.settle(T);
    let item = "item:surfaceAction-v.light.highlights";
    let to = widget(&h, "button:surfaceControl-ring.3").center();
    let r = h.request("ui.dragWidget", json!({"id": item, "toX": to.x, "toY": to.y, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert_eq!(base(&h, "ring.3"), Some(lcc_surface::Binding::value("light.highlights")), "dropped on slot 3");
    assert_eq!(h.app.surface.editor.control.as_deref(), Some("ring.3"), "and selected");

    let layout = serde_json::to_value(crate::surface::layout(&h.app, &lcc_surface::devices::MX_CREATIVE_CONSOLE)).unwrap();
    let buttons = layout["buttons"].as_array().cloned().unwrap_or_default();
    assert!(buttons.iter().any(|b| b["control"] == "ring.3" && b["binding"]["target"] == "light.highlights"), "{layout}");

    h.app.surface.editor.device = "dialpad".into();
    h.app.surface.editor.control = Some("pad.1".into());
    h.app.surface.editor.filter = "edit.undo".into();
    h.settle(T);
    let before = h.app.surface.settings().clone();
    let key = lcc_surface::catalog::key_of(&lcc_surface::Binding::command("edit.undo"));
    let to = widget(&h, "button:surfaceControl-dial").center();
    let r = h.request("ui.dragWidget", json!({"id": format!("item:surfaceAction-{key}"), "toX": to.x, "toY": to.y, "steps": 12}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(T);
    assert_eq!(*h.app.surface.settings(), before, "nothing changed");
    assert!(h.app.surface.editor.message.as_deref().is_some_and(|m| m.contains("dial")), "{:?}", h.app.surface.editor.message);
}

#[test]
fn a_preset_goes_on_a_key_through_the_picker() {
    use lcc_surface::Binding;
    let mut h = demo();
    open_photo(&mut h);
    assert_eq!(h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "controls"}}), T)["ok"], true);
    let click = |h: &mut Headless, id: &str| {
        let r = h.request("ui.clickWidget", json!({"id": id}), T);
        assert_eq!(r["ok"], true, "{id}: {r}");
        h.settle(T);
    };
    h.settle(T);
    click(&mut h, "button:surfaceControl-key.1");
    click(&mut h, "combo:surfacePreset");
    let id = h.app.session.presets.iter().find(|p| p.builtin).unwrap().id.clone();
    click(&mut h, &format!("button:surfacePreset-{id}"));
    let page = h.app.surface.runtime.pages().get(&lcc_surface::PageGroup::Keys).cloned().unwrap();
    let bound = h.app.surface.settings().active_profile().and_then(|p| p.page(&page).and_then(|q| q.bindings.get("key.1").cloned()));
    assert_eq!(bound, Some(Binding::command_with("preset.apply", json!({"id": id}))));
    let b = bound.unwrap();
    let name = crate::surface::preset_label(&h.app, &id);
    assert_eq!(crate::surface::preset_key_label(&h.app, &b), Some(name));
    assert_eq!(crate::surface::preset_key_icon(&h.app, &b), Some("preset-apply"));

    bind_key(&mut h, "key.1", Binding::command_with("develop.autoSync", json!({"id": id})));
    h.settle(T);
    assert!(crate::panels::controls::unused_params_for_test("develop.autoSync", &json!({"id": "x"})) == vec!["id".to_string()]);
    assert!(crate::panels::controls::unused_params_for_test("preset.apply", &json!({"id": "x", "amount": 50})).is_empty());
}

#[test]
fn an_old_file_merging_its_mask_pages_says_so_in_a_toast_not_the_problem_window() {
    let mut v = serde_json::to_value(lcc_surface::SurfaceSettings { enabled: true, ..Default::default() }).unwrap();
    v["version"] = json!(3);
    v["profiles"][0]["contexts"]["masking.mask"] = json!(["Mask"]);
    let store = MemStore::default();
    store.save(&v.to_string()).unwrap();
    let services = Services { png: None, surface_store: Some(Box::new(store.clone())), ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1400.0, 900.0], 1.0);
    for _ in 0..3 {
        h.step();
    }
    assert!(h.app.notices.is_empty(), "no problem window: {:?}", h.app.notices);
    assert!(!h.painted_text().iter().any(|t| t.contains("Settings file problem")), "{:?}", h.painted_text());
    assert!(h.painted_text().iter().any(|t| t.contains("Console: Masking and Mask are now one Masks page")), "{:?}", h.painted_text());
    assert!(h.app.surface.load_error.is_none());

    let saved = || store.load().unwrap().is_some_and(|t| t.contains("\"version\": 4") || t.contains("\"version\":4"));
    let deadline = Instant::now() + Duration::from_secs(60);
    while !saved() && Instant::now() < deadline {
        h.settle(T);
    }
    assert!(saved(), "saved in the new form");
}

#[test]
fn a_pairing_request_message_stays_until_answered() {
    let mut h = demo();
    let (sink1, _events) = sink();
    let r = request_on(&mut h, 7, &sink1, "surface.pair", json!({"client": "test", "name": "Test Plugin"}));
    assert_eq!(r["result"]["status"], "pending", "{r}");
    let asking = |h: &Headless| h.app.ui.toasts.iter().find(|t| t.key.as_deref() == Some("pairing:test")).cloned();
    assert!(asking(&h).is_some_and(|t| t.text.contains("Test Plugin") && t.kind == crate::ToastKind::Sticky), "{:?}", h.app.ui.toasts);
    for _ in 0..1500 {
        h.step();
    }
    assert!(asking(&h).is_some(), "it waits for an answer");

    h.app.ui.dialog = Some(Dialog::Settings { tab: "controls".into() });
    h.settle(T);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:surfaceApprove-test"}), T)["ok"], true);
    h.settle(T);
    h.step();
    assert!(asking(&h).is_none(), "answered: {:?}", h.app.ui.toasts);

    let r = request_on(&mut h, 7, &sink1, "surface.pair", json!({"client": "later", "name": "Later Plugin"}));
    assert_eq!(r["result"]["status"], "pending", "{r}");
    h.app.ui.dismiss_toast("pairing:later");
    h.step();
    assert!(h.app.ui.toasts.iter().all(|t| t.key.as_deref() != Some("pairing:later")));
    h.app.surface.pairing.expire(u64::MAX);
    h.step();
    let r = request_on(&mut h, 7, &sink1, "surface.pair", json!({"client": "later", "name": "Later Plugin"}));
    assert_eq!(r["result"]["status"], "pending", "{r}");
    assert!(h.app.ui.toasts.iter().any(|t| t.key.as_deref() == Some("pairing:later")), "{:?}", h.app.ui.toasts);
}

fn import_file(h: &mut Headless, path: &std::path::Path) -> Value {
    h.request("engine.execute", json!({"command": "surface.import", "params": {"path": path.to_string_lossy()}}), T)
}

/// A Loupedeck+ profile is one by what it holds: the device name may be left out, or come late in a large file.
#[test]
fn a_loupedeck_profile_is_recognised_without_an_early_device_name() {
    let dir = lcc_testkit::TempDir::new("lc-surface-ld-sniff");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("ProfileInfo.json");
    let mut rotate = vec![Value::Null; 127];
    rotate[33] = json!("$Photo___Temperature");
    let layout = json!({"layoutModes": [{"modeName": "loupe", "workspaces": [{"rotateActions": rotate}]}]}).to_string();
    let padding = "x".repeat(9000);
    for text in [format!(r#"{{"layout": {layout}}}"#), format!(r#"{{"note": "{padding}", "layout": {layout}, "deviceType": "Loupedeck15"}}"#)] {
        std::fs::write(&path, text).unwrap();
        let mut h = demo();
        let r = import_file(&mut h, &path);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(r["result"]["device"], "loupedeck-plus", "{r}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn run(h: &mut Headless, command: &str, params: Value) -> Value {
    h.app.run(command, params).unwrap_or_else(|e| panic!("{command}: {e}"))
}

/// A layout file says what format it is: it is migrated like the settings file, a newer one is refused, and a JSON
/// object that is no layout is not an empty profile.
#[test]
fn a_layout_file_is_checked_and_migrated_on_import() {
    use lcc_surface::Binding;
    use lcc_surface::settings::FORMAT_VERSION;
    let dir = lcc_testkit::TempDir::new("lc-surface-layout");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("mine.lcsurface");
    let mut h = demo();
    let written = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = written.clone();
    h.app.services.write = Some(Box::new(move |_: &str, b: &[u8]| {
        *sink.lock().unwrap() = b.to_vec();
        Ok(())
    }));
    run(&mut h, "surface.export", json!({"path": path.to_string_lossy()}));
    let exported: Value = serde_json::from_slice(&written.lock().unwrap()).unwrap();
    assert_eq!(exported["version"], FORMAT_VERSION, "{exported}");

    let count = |h: &Headless| h.app.surface.settings().profiles.len();
    let n = count(&h);
    for bad in [json!({}), json!({"name": "only a name"}), json!({"controls": {}}), json!([1]), {
        let mut newer = exported.clone();
        newer["version"] = json!(FORMAT_VERSION + 1);
        newer
    }] {
        std::fs::write(&path, bad.to_string()).unwrap();
        let r = import_file(&mut h, &path);
        assert_eq!(r["ok"], false, "{bad}: {r}");
        assert_eq!(count(&h), n, "{bad}");
    }

    // this format, and a file from before layout files said theirs: taken as they are
    let binding = json!({"kind": "value", "target": "light.exposure"});
    for (i, doc) in [exported, json!({"name": "Bare", "base": {"dial": binding}})].into_iter().enumerate() {
        std::fs::write(&path, doc.to_string()).unwrap();
        let r = import_file(&mut h, &path);
        assert_eq!(r["ok"], true, "{r}");
        assert_eq!(count(&h), n + i + 1);
    }

    // format 1 had the two encoders the other way round
    std::fs::write(&path, json!({"version": 1, "name": "Old", "base": {"dial": binding}}).to_string()).unwrap();
    assert_eq!(import_file(&mut h, &path)["ok"], true);
    let old = h.app.surface.settings().profiles.iter().find(|p| p.name == "Old").unwrap();
    assert_eq!(old.base.get("roller"), Some(&Binding::value("light.exposure")), "{:?}", old.base);
    let _ = std::fs::remove_dir_all(&dir);
}

fn steps(h: &mut Headless, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

/// With no mask selected a mask dial sets what the next new mask starts with, as the panel's sliders do.
#[test]
fn a_mask_dial_with_no_mask_selected_sets_the_next_masks_values() {
    let mut h = demo();
    open_photo(&mut h);
    assert_eq!(h.app.session.active_mask, None);
    assert_eq!(crate::surface::value(&h.app, "mask.exposure"), Some(0.0));
    run(&mut h, "surface.input", json!({"events": [{"action": "v.mask.exposure", "ticks": 6}]}));
    steps(&mut h, 3);
    let next = h.app.session.mask_next.exposure;
    assert!(next > 0.0, "the dial did nothing");
    assert_eq!(crate::surface::value(&h.app, "mask.exposure"), Some(next));

    // with a mask selected, only that mask
    finish_gesture(&mut h);
    run(&mut h, "mask.add", json!({"kind": "linear"}));
    let start = crate::surface::value(&h.app, "mask.exposure").unwrap();
    let kept = h.app.session.mask_next.exposure;
    run(&mut h, "surface.input", json!({"events": [{"action": "v.mask.exposure", "ticks": 6}]}));
    steps(&mut h, 3);
    assert!(crate::surface::value(&h.app, "mask.exposure").unwrap() > start);
    assert_eq!(h.app.session.mask_next.exposure, kept);
}

/// A surface's turn ends only its own undo step, not one somebody else opened under the same name.
#[test]
fn a_surface_gesture_does_not_end_another_interaction_of_the_same_name() {
    let mut h = demo();
    open_photo(&mut h);
    run(&mut h, "surface.input", json!({"events": [{"action": "v.light.exposure", "ticks": 3}]}));
    steps(&mut h, 3);
    assert!(h.app.session.interaction.is_some() && h.app.surface.adjusting());
    run(&mut h, "develop.beginInteraction", json!({"label": "Exposure"}));
    finish_gesture(&mut h);
    assert!(!h.app.surface.adjusting(), "the surface's own gesture is over");
    assert!(h.app.session.interaction.is_some(), "the surface ended an interaction it did not open");
}

/// While a mouse drag holds its undo step, a surface's dials and faders leave it alone.
#[test]
fn a_surface_turn_during_a_mouse_drag_does_not_split_it() {
    use lcc_surface::Effect;
    let mut h = demo();
    open_photo(&mut h);
    let contrast = |h: &Headless| h.app.session.develop_of(h.app.session.active().unwrap()).unwrap().light.contrast;
    let label = |h: &Headless| h.app.session.interaction.as_ref().map(|i| i.label.clone());
    let turn = |h: &mut Headless| {
        let target = "light.contrast".to_string();
        crate::surface::run_effects(&mut h.app, vec![Effect::Begin { target: target.clone() }, Effect::Adjust { target, delta: 10.0 }]);
    };
    let before = contrast(&h);
    // a panel slider drag, then a drag on the photo
    for canvas in [false, true] {
        run(&mut h, "develop.beginInteraction", json!({"label": "Exposure"}));
        if canvas {
            h.app.gesture = Some(crate::panels::detail::Gesture::StraightenLine { a: egui::pos2(0.0, 0.0) });
        } else {
            h.app.ui.dragging_control = Some("light.exposure".into());
        }
        turn(&mut h);
        assert_eq!(label(&h).as_deref(), Some("Exposure"), "canvas {canvas}: the drag's step was ended");
        assert_eq!(contrast(&h), before, "canvas {canvas}");
        h.app.ui.dragging_control = None;
        h.app.gesture = None;
        run(&mut h, "develop.endInteraction", json!({}));
    }
    // once the drag is over the dial works again
    turn(&mut h);
    assert_eq!(contrast(&h), before + 10.0);
}

/// Three photos of the demo library, the first one active, all selected, each with an exposure of its own.
fn three_selected(h: &mut Headless) -> Vec<u64> {
    open_photo(h);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().take(3).map(|p| p.0).collect();
    for (&id, exposure) in ids.iter().zip([1.0, 0.5, -0.5]) {
        run(h, "develop.set", json!({"ids": [id], "values": {"light.exposure": exposure}}));
    }
    run(h, "library.select", json!({"ids": ids, "active": ids[0]}));
    h.settle(T);
    ids
}

fn exposures(h: &Headless, ids: &[u64]) -> Vec<f64> {
    ids.iter().map(|&i| h.app.session.develop_of(lcc_catalog::PhotoId(i)).unwrap().light.exposure).collect()
}

/// Apply to Selected switched in the middle of a turn counts from the next movement.
#[test]
fn switching_apply_to_selected_mid_turn_takes_effect_at_once() {
    let mut h = demo();
    let ids = three_selected(&mut h);
    let turn = |h: &mut Headless| {
        run(h, "surface.input", json!({"events": [{"action": "v.light.exposure", "ticks": 6}]}));
        steps(h, 3);
        exposures(h, &ids)
    };
    let start = exposures(&h, &ids);
    let off = turn(&mut h);
    assert!(off[0] > start[0] && off[1..] == start[1..], "{off:?}");
    run(&mut h, "surface.applyToSelected", json!({"on": true}));
    let on = turn(&mut h);
    assert!(on[0] > off[0] && on[1] > off[1] && on[2] > off[2], "turned on mid-turn: {off:?} → {on:?}");
    run(&mut h, "surface.applyToSelected", json!({"on": false}));
    let off_again = turn(&mut h);
    assert!(off_again[0] > on[0] && off_again[1..] == on[1..], "turned off mid-turn: {on:?} → {off_again:?}");
}

/// With Apply to Selected on, a dial press resets the value on every selected photo, as one undo step.
#[test]
fn a_reset_follows_apply_to_selected() {
    let mut h = demo();
    let ids = three_selected(&mut h);
    let start = exposures(&h, &ids);
    let press = |h: &mut Headless| {
        run(h, "surface.input", json!({"events": [{"action": "v.light.exposure", "press": true}]}));
        exposures(h, &ids)
    };
    assert_eq!(press(&mut h), [0.0, start[1], start[2]], "off: the active photo only");
    run(&mut h, "edit.undo", json!({}));
    run(&mut h, "surface.applyToSelected", json!({"on": true}));
    assert_eq!(press(&mut h), [0.0, 0.0, 0.0]);
    assert!(h.app.session.interaction.is_none());
    run(&mut h, "edit.undo", json!({}));
    assert_eq!(exposures(&h, &ids), start);
}

/// A fader moved on one photo is not written to the photo shown next.
#[test]
fn a_fader_position_is_not_carried_to_another_photo() {
    let mut h = demo();
    let s = h.app.surface.runtime.settings_mut();
    s.midi.pickup = false;
    let cur = s.profile.clone();
    s.profiles.iter_mut().find(|p| p.name == cur).unwrap().base.insert("midi.pb.1".into(), lcc_surface::Binding::value("light.exposure"));
    open_photo(&mut h);
    let next = h.app.session.visible_cloned()[1];
    let before = h.app.session.develop_of(next).unwrap().light.exposure;
    run(&mut h, "surface.midiInput", json!({"bytes": [0xE0, 0, 127]}));
    run(&mut h, "library.select", json!({"ids": [next.0]}));
    steps(&mut h, 3);
    assert_eq!(h.app.session.develop_of(next).unwrap().light.exposure, before);
}

/// A settings file that can't be read is left alone, also with the Logi plugin installed.
#[test]
fn an_unread_settings_file_is_not_overwritten_by_the_plugin_setup() {
    let store = MemStore::default();
    store.save("{ damaged").unwrap();
    let logi = Arc::new(FakeLogi::default());
    let services = Services { png: None, surface_store: Some(Box::new(store.clone())), surface_plugin: Some(logi), ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1000.0, 700.0], 1.0);
    h.settle(T);
    steps(&mut h, 60);
    assert!(h.app.surface.load_error.is_some());
    assert_eq!(store.load().unwrap().as_deref(), Some("{ damaged"));
}

/// Each action a plugin puts on a key is held and let go on its own.
#[test]
fn releasing_one_plugin_action_leaves_the_others_held() {
    use lcc_surface::binding::Modifier;
    let mut h = demo();
    open_photo(&mut h);
    let key = |h: &mut Headless, action: &str, down: bool| {
        run(h, "surface.input", json!({"events": [{"action": action, "press": down}]}));
    };
    let tap = |h: &mut Headless, action: &str| {
        key(h, action, true);
        key(h, action, false);
    };

    key(&mut h, "s.fine", true);
    tap(&mut h, "s.coarse");
    assert_eq!(h.app.surface.runtime.held(), [Modifier::Fine]);
    key(&mut h, "s.fine", false);
    assert!(h.app.surface.runtime.held().is_empty());

    key(&mut h, "c.brush.erase", true);
    tap(&mut h, "v.light.contrast");
    h.settle(T);
    assert!(h.app.ui.brush_erase, "another key's release ended the erasing");
    key(&mut h, "c.brush.erase", false);
    h.settle(T);
    assert!(!h.app.ui.brush_erase);

    let n = h.app.session.visible_cloned().len();
    key(&mut h, "c.photo.delete", true);
    tap(&mut h, "v.light.contrast");
    steps(&mut h, 60);
    assert_eq!(h.app.session.visible_cloned().len(), n - 1, "another key's release cancelled the held delete");
    key(&mut h, "c.photo.delete", false);
}

/// The pairing message stays up for an id that is cleaned before it is kept: control characters, or over the limit.
#[test]
fn a_pairing_message_stays_for_an_id_that_is_cleaned() {
    let long = "c".repeat(lcc_surface::protocol::MAX_NAME + 1);
    for client in ["te\u{7}st", long.as_str()] {
        let mut h = demo();
        let (s, _events) = sink();
        let r = request_on(&mut h, 7, &s, "surface.pair", json!({"client": client, "name": "Test Plugin"}));
        assert_eq!(r["result"]["status"], "pending", "{r}");
        steps(&mut h, 3);
        assert!(h.app.ui.toasts.iter().any(|t| t.text.contains("Test Plugin")), "{client:?}: {:?}", h.app.ui.toasts);
    }
}

/// On an As Shot raw a surface reads the white balance the panel shows, so a fader lands where it is put.
#[test]
fn a_surface_reads_and_sets_the_white_balance_of_an_as_shot_raw() {
    use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
    use lcc_surface::Effect;
    let mut h = demo();
    let s = h.app.surface.runtime.settings_mut();
    s.midi.pickup = false;
    let id = PhotoId(h.app.session.catalog.photos().map(|p| p.id.0).max().unwrap_or(0) + 1);
    let mut photo = Photo::new(id, Source::File { path: "/nonexistent/IMG_1.ARW".into() }, "IMG_1.ARW", "ARW", 6000, 4000, "2026-10-01T00:00:00");
    photo.kind = MediaKind::Raw;
    photo.meta.camera = "SONY ILCE-7M3".into();
    photo.as_shot_wb = Some((4300.0, 10.0));
    h.app.session.commit("setup", Op::AddPhoto { photo: Box::new(photo) }).unwrap();
    run(&mut h, "library.select", json!({"ids": [id.0]}));
    let d = h.app.session.develop_of(id).unwrap();
    assert_eq!(d.wb.mode, lcc_develop::WbMode::AsShot);
    assert_eq!(crate::panels::edit::displayed_wb(&h.app, id, &d), (4300.0, 10.0), "the premise");
    assert_eq!(crate::surface::value(&h.app, "wb.temp"), Some(4300.0));
    assert_eq!(crate::surface::value(&h.app, "wb.tint"), Some(10.0));

    let spec = lcc_surface::targets::target_spec("wb.temp").unwrap();
    let position = spec.position(6000.0);
    let set = Effect::Set { control: "midi.pb.1".into(), target: "wb.temp".into(), position };
    crate::surface::run_effects(&mut h.app, vec![set]);
    let temp = h.app.session.develop_of(id).unwrap().wb.temp;
    assert!((temp - spec.value_at(position)).abs() < 1e-6, "put at {}, landed at {temp}", spec.value_at(position));
}

/// A Loupedeck profile with nothing that can be brought over leaves the bindings as they were.
#[test]
fn a_loupedeck_profile_with_nothing_to_bring_over_removes_no_bindings() {
    let dir = lcc_testkit::TempDir::new("lc-surface-ld-empty");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("ProfileInfo.json");
    let profile = |rotate: Option<&str>| {
        let mut list = vec![Value::Null; 127];
        list[33] = rotate.map_or(Value::Null, |a| json!(a));
        list[76] = json!("$@Generic___@Macro___0123");
        json!({"deviceType": "Loupedeck15", "layout": {"layoutModes": [{"modeName": "loupe", "workspaces": [{"rotateActions": list}]}]}}).to_string()
    };
    let mut h = demo();
    std::fs::write(&path, profile(Some("$Photo___Temperature"))).unwrap();
    assert_eq!(import_file(&mut h, &path)["ok"], true, "one mappable action is enough");
    let kept = h.app.surface.settings().profiles.clone();
    std::fs::write(&path, profile(None)).unwrap();
    let r = import_file(&mut h, &path);
    assert_eq!(r["ok"], false, "{r}");
    assert_eq!(h.app.surface.settings().profiles, kept);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Pair `client` over connection `conn` and subscribe it, as a plugin does.
fn connect(h: &mut Headless, conn: u64, client: &str) -> (EventSink, Receiver<Value>) {
    let mut s = h.app.surface.settings().clone();
    let token = h.app.surface.pairing.trust(client, client, &mut s, 0);
    h.app.surface.runtime.settings_mut().paired = s.paired;
    let (sink, events) = sink();
    assert_eq!(request_on(h, conn, &sink, "surface.hello", json!({"token": token}))["result"]["paired"], true);
    assert_eq!(request_on(h, conn, &sink, "surface.subscribe", json!({}))["ok"], true);
    (sink, events)
}

/// A surface that goes away (its connection drops, it unsubscribes, it is unpaired) can't let its keys go.
#[test]
fn a_surface_that_goes_away_lets_its_keys_go() {
    use lcc_surface::Binding;
    let mut h = demo();
    open_photo(&mut h);
    bind_key(&mut h, "key.1", Binding::command("brush.erase"));
    for (conn, way) in [(11, "drop"), (12, "unsubscribe"), (13, "forget")] {
        let (sink, _events) = connect(&mut h, conn, way);
        bind_key(&mut h, "key.1", Binding::command("brush.erase"));
        let r = request_on(&mut h, conn, &sink, "surface.input", json!({"events": [{"control": "key.1", "press": true}]}));
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        assert!(h.app.ui.brush_erase, "{way}: erasing while held");
        match way {
            "drop" => sink.open.store(false, std::sync::atomic::Ordering::SeqCst),
            "unsubscribe" => assert_eq!(request_on(&mut h, conn, &sink, "surface.unsubscribe", json!({}))["ok"], true),
            _ => drop(run(&mut h, "surface.forget", json!({"client": way}))),
        }
        steps(&mut h, 3);
        assert!(!h.app.ui.brush_erase, "{way}: still erasing");
    }
    // the dropped connection is forgotten (the other two are still open)
    assert_eq!(h.app.surface.authed_connections(), 1);
}

/// The readout names a preset by its name, and says which key to hold in the app's language.
#[test]
fn a_key_readout_names_the_preset_and_the_key_to_hold() {
    use lcc_surface::Binding;
    let mut h = demo();
    open_photo(&mut h);
    let id = h.app.session.presets.iter().find(|p| p.builtin).unwrap().id.clone();
    let name = crate::surface::preset_label(&h.app, &id);
    bind_key(&mut h, "key.1", Binding::command_with("preset.apply", json!({"id": id})));
    input(&mut h, json!([{"control": "key.1", "press": true}, {"control": "key.1", "press": false}]));
    let title = crate::panels::surface_osd::surface_content(&h.app).unwrap().0.title;
    assert_eq!(title, name);

    bind_key(&mut h, "key.2", Binding::command("history.clear"));
    let label = crate::surface::registry_label(&h.app, "history.clear").unwrap();
    input(&mut h, json!([{"control": "key.2", "press": true}, {"control": "key.2", "press": false}]));
    let title = crate::panels::surface_osd::surface_content(&h.app).unwrap().0.title;
    assert_eq!(title, format!("Hold the key: {label}"));

    crate::i18n::set_language(crate::i18n::Locale::De);
    let german = crate::panels::surface_osd::surface_content(&h.app).unwrap().0.title;
    crate::i18n::set_language(crate::i18n::Locale::En);
    assert!(!german.starts_with("Hold") && !german.contains("history.clear"), "{german}");
}

/// Keys that go to a page or profile still go there once it is renamed.
#[test]
fn renaming_a_page_or_profile_keeps_the_keys_that_go_there() {
    use lcc_surface::Binding;
    let mut h = demo();
    let page = h.app.surface.settings().active_profile().unwrap().pages[0].name.clone();
    let profile = h.app.surface.settings().profile.clone();
    bind_key(&mut h, "key.1", Binding::Page { page: page.clone() });
    bind_key(&mut h, "key.2", Binding::Profile { profile: profile.clone() });
    run(&mut h, "app.settings", json!({"tab": "controls"}));
    let rename = |h: &mut Headless, section: &str, button: &str, name: &str| {
        h.app.surface.editor.section = section.into();
        h.settle(T);
        h.app.surface.editor.new_name = name.into();
        crate::settings_screen::reveal(h, button);
        let r = h.request("ui.clickWidget", json!({"id": button}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
    };
    rename(&mut h, "pages", "button:surfaceRenamePage-0", "Renamed page");
    rename(&mut h, "setup", "button:surfaceRename", "Renamed profile");
    let p = h.app.surface.settings().active_profile().unwrap().clone();
    assert_eq!(p.name, "Renamed profile");
    let all: Vec<&Binding> = p.base.values().chain(p.pages.iter().flat_map(|q| q.bindings.values())).collect();
    assert!(!all.contains(&&Binding::Page { page: page.clone() }) && all.contains(&&Binding::Page { page: "Renamed page".into() }));
    assert!(!all.contains(&&Binding::Profile { profile }) && all.contains(&&Binding::Profile { profile: "Renamed profile".into() }));
}

/// A new port is written to the plugin's configuration once the app listens there.
#[test]
fn a_new_port_reaches_the_plugin() {
    let store = MemStore::default();
    let logi = Arc::new(FakeLogi::default());
    let services = Services {
        png: None,
        surface_store: Some(Box::new(store)),
        surface_plugin: Some(logi.clone()),
        surface_listener: Some(Box::new(|_| Ok(()))),
        ..Default::default()
    };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1000.0, 700.0], 1.0);
    h.settle(T);
    h.app.surface.runtime.settings_mut().port = 7999;
    h.app.surface.changed();
    steps(&mut h, 3);
    assert_eq!(*logi.port.lock().unwrap(), Some(7999));
}

/// The zoom a knob works goes as far as the app's zoom does.
#[test]
fn a_zoom_knob_reaches_the_apps_range() {
    let mut h = demo();
    open_photo(&mut h);
    let spec = lcc_surface::targets::target_spec("ui.zoom").unwrap();
    assert_eq!(spec.max, f64::from(crate::state::MAX_ZOOM));
    h.app.ui.zoom = crate::state::Zoom::Percent(1200.0);
    let mut s = h.app.surface.settings().clone();
    let cur = s.profile.clone();
    s.profiles.iter_mut().find(|p| p.name == cur).unwrap().base.insert("midi.cc.1.20".into(), lcc_surface::Binding::value("ui.zoom"));
    s.midi
        .controls
        .insert("midi.cc.1.20".into(), lcc_surface::midi::MidiControl { mode: lcc_surface::midi::CcMode::SignMagnitude, ..Default::default() });
    h.app.surface.runtime.replace_settings(s);
    run(&mut h, "surface.midiInput", json!({"bytes": [0xB0, 20, 1]}));
    finish_gesture(&mut h);
    assert!(crate::surface::value(&h.app, "ui.zoom").unwrap() > 1200.0, "{:?}", h.app.ui.zoom);
}

/// Every Develop section has a context to put pages on, and no context names a section there isn't.
#[test]
fn every_develop_section_is_a_context() {
    let sections: std::collections::BTreeSet<String> = crate::module::DEVELOP_EDIT.iter().map(|p| format!("develop.{}", p.key())).collect();
    let known: std::collections::BTreeSet<String> =
        lcc_surface::context::KNOWN.iter().filter(|(k, _)| k.starts_with("develop.")).map(|(k, _)| k.to_string()).collect();
    assert_eq!(known, sections);
}

/// The commands a surface holds or waits on are named by id: a renamed one would lose its guard.
#[test]
fn held_and_guarded_commands_exist() {
    let h = demo();
    use lcc_surface::runtime::{HOLD_TO_RUN, MOMENTARY, RUNS_ON_PRESS};
    for id in MOMENTARY.iter().chain(HOLD_TO_RUN).chain(RUNS_ON_PRESS) {
        assert!(crate::surface::registry_label(&h.app, id).is_some(), "{id}");
    }
}

/// A new command that removes something has to be classified: held on a surface key, or named with a reason as one that
/// runs on a press.
#[test]
fn every_command_named_for_removing_something_is_held_or_runs_on_press_on_purpose() {
    use lcc_surface::runtime::{HOLD_TO_RUN, RUNS_ON_PRESS};
    let h = demo();
    const VERBS: &[&str] = &[
        "delete",
        "remove",
        "clear",
        "forget",
        "purge",
        "empty",
        "uninstall",
        "discard",
        "trash",
        "erase",
        "evict",
        "wipe",
        "reset",
        "unpair",
        "unlink",
        "disconnect",
        "revoke",
    ];
    // (whole words of the last part of the id: `applyPreset` is not a reset)
    let named = |id: &str| {
        let last = id.rsplit('.').next().unwrap_or(id);
        let mut words = vec![String::new()];
        for c in last.chars() {
            if c.is_uppercase() {
                words.push(String::new());
            }
            if let Some(word) = words.last_mut() {
                word.push(c.to_ascii_lowercase());
            }
        }
        words.iter().any(|w| VERBS.contains(&w.as_str()))
    };
    let all = h.app.session.commands().into_iter().map(|c| c.id.to_string()).chain(crate::menus::ui_commands().map(|c| c.0.to_string()));
    let unclassified: std::collections::BTreeSet<String> = all
        .filter(|id| named(id) && id != "brush.erase")
        .filter(|id| !HOLD_TO_RUN.contains(&id.as_str()) && !RUNS_ON_PRESS.contains(&id.as_str()))
        .collect();
    assert!(unclassified.is_empty(), "add to HOLD_TO_RUN or RUNS_ON_PRESS in lcc-surface: {unclassified:?}");
}
