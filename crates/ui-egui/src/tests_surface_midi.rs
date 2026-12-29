//! MIDI controllers as a control surface (`crate::surface_midi`, Settings ▸ Controls ▸ MIDI
//! controllers). Synthetic MIDI only (`surface.midiInput`): no hardware.
//!
//! Scenarios, as a photographer with an X-Touch Mini sees them:
//!
//! * My controller shows up in Settings ▸ Controls; I tick it and it connects.
//! * I touch a knob: it appears in the editor, named by what it sends, with how it sends guessed
//!   (an endless knob, not a fader), and my photo doesn't change while I set it up.
//! * A fader sets Exposure to where it stands, an endless knob turns Contrast, a button runs a
//!   command; each fader move is one undo step.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::{RightPanel, ViewMode};
use crate::surface::SurfaceStore;
use crate::surface_midi::PortInfo;
use crate::{LccApp, Services};
use lcc_surface::Binding;
use lcc_surface::midi::{CcMode, MidiControl};

const T: Duration = Duration::from_secs(20);

#[derive(Clone, Default)]
struct MemStore(std::sync::Arc<std::sync::Mutex<Option<String>>>);

impl SurfaceStore for MemStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, text: &str) -> Result<(), String> {
        *self.0.lock().unwrap() = Some(text.to_string());
        Ok(())
    }
}

fn demo(settings: lcc_surface::SurfaceSettings) -> Headless {
    let store = MemStore::default();
    store.save(&settings.to_json()).unwrap();
    let services = Services { png: None, surface_store: Some(Box::new(store)), ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    h.settle(T);
    h
}

fn settings() -> lcc_surface::SurfaceSettings {
    let motion = lcc_surface::settings::MotionSettings { speed: 1.0, acceleration: 1.0, ..Default::default() };
    lcc_surface::SurfaceSettings { enabled: true, motion, tuning: Default::default(), ..Default::default() }
}

fn open_photo(h: &mut Headless) {
    let first = h.app.session.visible_cloned()[0];
    assert_eq!(h.request("engine.execute", json!({"command": "library.select", "params": {"ids": [first.0]}}), T)["ok"], true);
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.right = RightPanel::Edit;
    h.settle(T);
}

fn midi(h: &mut Headless, bytes: &[u8]) -> Value {
    h.request("engine.execute", json!({"command": "surface.midiInput", "params": {"port": "X-TOUCH MINI", "bytes": bytes}}), T)
}

fn develop(h: &Headless) -> lcc_develop::DevelopSettings {
    let id = h.app.session.active().unwrap();
    h.app.session.develop_of(id).unwrap().as_ref().clone()
}

/// Frames until a gesture has ended (the default 800 ms at 60 frames a second).
fn rest(h: &mut Headless) {
    for _ in 0..70 {
        h.step();
    }
}

#[test]
fn a_fader_a_knob_and_a_button_drive_the_photo() {
    let mut s = settings();
    let profile = s.profile.clone();
    let p = s.profiles.iter_mut().find(|p| p.name == profile).unwrap();
    p.base.insert("midi.pb.1".into(), Binding::value("light.exposure"));
    p.base.insert("midi.cc.1.16".into(), Binding::value("light.contrast"));
    p.base.insert("midi.note.1.46".into(), Binding::command("library.next"));
    s.midi.controls.insert("midi.cc.1.16".into(), MidiControl { mode: CcMode::SignMagnitude, name: "Knob 1".into(), ..Default::default() });
    // the fader sets the value from wherever it stands (pickup has its own test below)
    s.midi.pickup = false;
    let mut h = demo(s);
    open_photo(&mut h);
    // a fader to the top: Exposure to its top
    let r = midi(&mut h, &[0xE0, 0x7F, 0x7F]);
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(r["result"]["control"], "midi.pb.1");
    rest(&mut h);
    let top = lcc_develop::controls::find("light.exposure").unwrap().max;
    assert!((develop(&h).light.exposure - top).abs() < 1e-6, "{}", develop(&h).light.exposure);
    // to the middle in a few moves: one more undo step for the whole move
    for v in [0x70u8, 0x60, 0x50, 0x40] {
        midi(&mut h, &[0xE0, 0x00, v]);
        h.step();
    }
    rest(&mut h);
    assert!(develop(&h).light.exposure.abs() < 0.02, "{}", develop(&h).light.exposure);
    assert_eq!(h.request("engine.execute", json!({"command": "edit.undo"}), T)["ok"], true);
    h.settle(T);
    assert!((develop(&h).light.exposure - top).abs() < 1e-6, "one undo puts the whole fader move back: {}", develop(&h).light.exposure);
    // an endless knob: three steps clockwise, one back
    for v in [1u8, 2, 65] {
        midi(&mut h, &[0xB0, 16, v]);
        h.step();
    }
    rest(&mut h);
    assert!(develop(&h).light.contrast > 0.0, "{}", develop(&h).light.contrast);
    // a button runs its command
    let before = h.app.session.active();
    midi(&mut h, &[0x90, 46, 127]);
    midi(&mut h, &[0x80, 46, 0]);
    h.settle(T);
    assert_ne!(h.app.session.active(), before, "Note 46 went to the next photo");
    // junk is refused with an error or ignored, never acted on
    for bad in [json!([]), json!([1, 2, 3, 4]), json!([300]), json!(["x"])] {
        let r = h.request("engine.execute", json!({"command": "surface.midiInput", "params": {"bytes": bad}}), T);
        assert_eq!(r["ok"], false, "{r}");
    }
    let r = midi(&mut h, &[0xF8]);
    assert_eq!((r["ok"].clone(), r["result"]["effects"].clone()), (json!(true), json!(0)));
}

/// Pitch bend at `p` (0…1) on channel 1.
fn bend(p: f64) -> [u8; 3] {
    let v = (p * 16383.0).round() as u16;
    [0xE0, (v & 0x7F) as u8, (v >> 7) as u8]
}

fn exposure(h: &Headless) -> f64 {
    develop(h).light.exposure
}

#[test]
fn a_fader_takes_over_exposure_once_it_reaches_the_value() {
    let mut s = settings();
    let profile = s.profile.clone();
    s.profiles.iter_mut().find(|p| p.name == profile).unwrap().base.insert("midi.pb.1".into(), Binding::value("light.exposure"));
    let mut h = demo(s);
    open_photo(&mut h);
    assert!(h.app.surface.settings().midi.pickup, "on by default");
    // Exposure 0 sits in the middle; the fader stands at the bottom: the photo keeps its value
    // and the readout shows where the fader is
    midi(&mut h, &bend(0.0));
    h.step();
    assert_eq!(exposure(&h), 0.0);
    let state = h.request("engine.execute", json!({"command": "surface.state"}), T);
    assert_eq!(state["result"]["osd"]["pickup"], "light.exposure", "{state}");
    assert_eq!(state["result"]["osd"]["at"], 0.0, "{state}");
    midi(&mut h, &bend(0.3));
    h.step();
    assert_eq!(exposure(&h), 0.0, "still below the value");
    // it reaches the value: from there it moves Exposure
    midi(&mut h, &bend(0.49));
    h.step();
    midi(&mut h, &bend(0.7));
    h.step();
    rest(&mut h);
    let up = exposure(&h);
    assert!(up > 0.5, "the fader took over: {up}");
    // the moves before it took over left no undo step of their own
    assert_eq!(h.request("engine.execute", json!({"command": "edit.undo"}), T)["ok"], true);
    h.settle(T);
    assert_eq!(exposure(&h), 0.0, "one undo puts the photo back");
    // a quick move from above the value to below it takes over in one step
    midi(&mut h, &bend(0.2));
    h.step();
    rest(&mut h);
    assert!(exposure(&h) < -0.5, "{}", exposure(&h));
    // off: the fader sets the value from wherever it is
    let r = h.request("engine.execute", json!({"command": "surface.midiPickup", "params": {"on": false}}), T);
    assert_eq!(r["result"]["pickup"], false, "{r}");
    midi(&mut h, &bend(1.0));
    h.step();
    rest(&mut h);
    let top = lcc_develop::controls::find("light.exposure").unwrap().max;
    assert!((exposure(&h) - top).abs() < 1e-6, "{}", exposure(&h));
    let r = h.request("engine.execute", json!({"command": "surface.midiPickup", "params": {}}), T);
    assert_eq!(r["ok"], false, "{r}");
}

/// Everything sent to the controllers since the last call: (port, bytes).
fn sent(rx: &std::sync::mpsc::Receiver<(String, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
    rx.try_iter().collect()
}

fn frames(h: &mut Headless, n: usize) {
    for _ in 0..n {
        h.step();
    }
}

#[test]
fn an_nrpn_knob_sets_a_value_with_14_bits_and_gets_it_back() {
    let mut s = settings();
    let profile = s.profile.clone();
    s.profiles.iter_mut().find(|p| p.name == profile).unwrap().base.insert("midi.nrpn.1.258".into(), Binding::value("light.exposure"));
    s.midi.ports.insert("Studio Keyboard".into(), true);
    s.midi.pickup = false;
    let mut h = demo(s);
    *h.app.surface.midi.ports.found.write().unwrap() = vec![PortInfo { name: "Studio Keyboard".into(), open: true, error: None }];
    let (tx, rx) = std::sync::mpsc::channel();
    h.app.surface.midi.out = Some(tx);
    open_photo(&mut h);
    frames(&mut h, 5);
    // the knob is sent the photo's value: Exposure 0 sits in the middle
    let first = sent(&rx);
    let middle = ("Studio Keyboard".to_string(), vec![0xB0, 99, 2, 0xB0, 98, 2, 0xB0, 6, 0x40, 0xB0, 38, 0]);
    assert!(first.contains(&middle), "{first:?}");
    // parameter 258, value 0x3000: three quarters of the range
    for b in [[0xB0, 99, 2], [0xB0, 98, 2], [0xB0, 6, 0x60], [0xB0, 38, 0]] {
        midi(&mut h, &b);
    }
    rest(&mut h);
    let spec = lcc_surface::targets::target_spec("light.exposure").unwrap();
    let want = spec.value_at(f64::from(0x3000) / 16383.0);
    assert!((develop(&h).light.exposure - want).abs() < 0.02, "{} vs {want}", develop(&h).light.exposure);
    assert_eq!(h.app.surface.midi.last.as_ref().map(|(_, c)| c.as_str()), Some("midi.nrpn.1.258"), "learn sees it as one control");
}

#[test]
fn a_fader_covering_half_the_range_sets_and_shows_values_there() {
    let mut s = settings();
    let profile = s.profile.clone();
    s.profiles.iter_mut().find(|p| p.name == profile).unwrap().base.insert("midi.cc.1.7".into(), Binding::value("light.exposure"));
    s.midi.ports.insert("Studio Keyboard".into(), true);
    s.midi.pickup = false;
    let mut h = demo(s);
    *h.app.surface.midi.ports.found.write().unwrap() = vec![PortInfo { name: "Studio Keyboard".into(), open: true, error: None }];
    let (tx, rx) = std::sync::mpsc::channel();
    h.app.surface.midi.out = Some(tx);
    open_photo(&mut h);
    let set = |h: &mut Headless, p: Value| h.request("engine.execute", json!({"command": "surface.midiControl", "params": p}), T);
    // the upper half of Exposure's range: Exposure 0 (the middle) is the fader's bottom
    let r = set(&mut h, json!({"control": "midi.cc.1.7", "mode": "absolute", "from": 0.5, "to": 1.0}));
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h, 5);
    let first = sent(&rx);
    assert!(first.contains(&("Studio Keyboard".to_string(), vec![0xB0, 7, 0])), "{first:?}");
    let spec = lcc_surface::targets::target_spec("light.exposure").unwrap();
    midi(&mut h, &[0xB0, 7, 127]);
    rest(&mut h);
    assert!((develop(&h).light.exposure - spec.max).abs() < 1e-6, "{}", develop(&h).light.exposure);
    // the fader's middle is three quarters of the range
    midi(&mut h, &[0xB0, 7, 64]);
    rest(&mut h);
    let want = spec.value_at(0.5 + 0.5 * 64.0 / 127.0);
    assert!((develop(&h).light.exposure - want).abs() < 0.02, "{} vs {want}", develop(&h).light.exposure);
    // a range too small or out of 0…1 is refused, and the one set stays
    for bad in [json!({"from": 0.5, "to": 0.5}), json!({"from": -0.1}), json!({"to": "all"})] {
        let mut p = bad.clone();
        p["control"] = json!("midi.cc.1.7");
        assert_eq!(set(&mut h, p)["ok"], false, "{bad}");
    }
    let c = h.app.surface.settings().midi.controls["midi.cc.1.7"].clone();
    assert_eq!((c.from, c.to), (0.5, 1.0));
}

#[test]
fn values_and_lights_go_back_to_the_controller() {
    let mut s = settings();
    let profile = s.profile.clone();
    let p = s.profiles.iter_mut().find(|p| p.name == profile).unwrap();
    p.base.insert("midi.pb.1".into(), Binding::value("light.exposure"));
    p.base.insert("midi.cc.1.7".into(), Binding::value("light.contrast"));
    p.base.insert("midi.cc.1.16".into(), Binding::value("effects.clarity"));
    p.base.insert("midi.note.1.10".into(), Binding::command("develop.autoSync"));
    s.midi.controls.insert("midi.cc.1.7".into(), MidiControl { mode: CcMode::Absolute, name: String::new(), ..Default::default() });
    s.midi.controls.insert("midi.cc.1.16".into(), MidiControl { mode: CcMode::SignMagnitude, name: String::new(), ..Default::default() });
    s.midi.ports.insert("Studio Keyboard".into(), true);
    s.midi.pickup = false;
    let mut h = demo(s);
    *h.app.surface.midi.ports.found.write().unwrap() = vec![PortInfo { name: "Studio Keyboard".into(), open: true, error: None }];
    let (tx, rx) = std::sync::mpsc::channel();
    h.app.surface.midi.out = Some(tx);
    open_photo(&mut h);
    frames(&mut h, 5);
    let first = sent(&rx);
    let port = |b: &[u8]| ("Studio Keyboard".to_string(), b.to_vec());
    // the fader and the knob with ends go to the middle (0 sits there), the Auto Sync light is off;
    // the endless knob gets nothing (built-in layouts drive rings)
    assert!(first.contains(&port(&[0xE0, 0, 64])), "{first:?}");
    assert!(first.contains(&port(&[0xB0, 7, 64])), "{first:?}");
    assert!(first.contains(&port(&[0x90, 10, 0])), "{first:?}");
    assert!(!first.iter().any(|(_, b)| b.get(1) == Some(&16)), "{first:?}");
    frames(&mut h, 10);
    assert!(sent(&rx).is_empty(), "nothing changed: nothing sent");
    // Auto Sync on: the button lights
    assert_eq!(h.request("engine.execute", json!({"command": "develop.autoSync"}), T)["ok"], true);
    frames(&mut h, 5);
    assert_eq!(sent(&rx), vec![port(&[0x90, 10, 127])]);
    // the photo's contrast changes elsewhere (a slider): the knob's place follows
    let id = h.app.session.active().unwrap().0;
    h.request("engine.execute", json!({"command": "develop.set", "params": {"ids": [id], "values": {"light.contrast": 100}}}), T);
    frames(&mut h, 5);
    assert_eq!(sent(&rx), vec![port(&[0xB0, 7, 127])]);
    // a fader in the hand gets no echo; once it rests it gets the value it set
    midi(&mut h, &bend(0.9));
    frames(&mut h, 3);
    assert!(sent(&rx).iter().all(|(_, b)| b[0] != 0xE0), "no echo to the fader being moved");
    rest(&mut h);
    let back = sent(&rx);
    let pb: Vec<_> = back.iter().filter(|(_, b)| b[0] == 0xE0).collect();
    assert_eq!(pb.len(), 1, "{back:?}");
    let v = u16::from(pb[0].1[1]) | (u16::from(pb[0].1[2]) << 7);
    assert!((f64::from(v) / 16383.0 - 0.9).abs() < 0.02, "the value's place, where the fader stands: {v}");
    // off: nothing goes out
    let r = h.request("engine.execute", json!({"command": "surface.midiFeedback", "params": {"on": false}}), T);
    assert_eq!(r["result"]["feedback"], false, "{r}");
    h.request("engine.execute", json!({"command": "develop.autoSync"}), T);
    frames(&mut h, 5);
    assert!(sent(&rx).is_empty());
    assert_eq!(h.request("engine.execute", json!({"command": "surface.midiFeedback", "params": {}}), T)["ok"], false);
}

#[test]
fn an_x_touch_mini_works_as_soon_as_it_is_plugged_in() {
    let mut s = settings();
    let profile = s.profile.clone();
    // a binding the user made before plugging it in stays
    s.profiles.iter_mut().find(|p| p.name == profile).unwrap().base.insert("midi.cc.11.2".into(), Binding::value("effects.clarity"));
    let mut h = demo(s);
    open_photo(&mut h);
    *h.app.surface.midi.ports.found.write().unwrap() = vec![PortInfo { name: "X-TOUCH MINI".into(), open: false, error: None }];
    frames(&mut h, 3);
    assert!(h.app.surface.midi.ports.wanted.read().unwrap().contains("X-TOUCH MINI"), "a controller we know is used without asking");
    assert!(h.app.surface.settings().midi.layouts.contains("behringer.xTouchMini"));
    let p = h.app.surface.settings().active_profile().unwrap().clone();
    assert_eq!(p.base.get("midi.cc.11.1"), Some(&Binding::value("light.exposure")));
    assert_eq!(p.base.get("midi.cc.11.2"), Some(&Binding::value("effects.clarity")), "the user's binding stays");
    assert_eq!(h.app.surface.settings().midi.name_of("midi.cc.11.9"), "Fader A");
    // knob 1 (absolute, at the middle where Exposure 0 sits) turns Exposure up
    for v in [64u8, 80, 100] {
        midi(&mut h, &[0xBA, 1, v]);
        h.step();
    }
    rest(&mut h);
    assert!(develop(&h).light.exposure > 1.0, "{}", develop(&h).light.exposure);
    // its push puts it back
    midi(&mut h, &[0x9A, 0, 127]);
    midi(&mut h, &[0x8A, 0, 0]);
    h.settle(T);
    assert_eq!(develop(&h).light.exposure, 0.0);
    // the top row's second button goes to the next photo
    let before = h.app.session.active();
    midi(&mut h, &[0x9A, 9, 127]);
    midi(&mut h, &[0x8A, 9, 0]);
    h.settle(T);
    assert_ne!(h.app.session.active(), before);
    // added once; the command adds it again without touching what is bound
    let r = h.request("engine.execute", json!({"command": "surface.midiLayout", "params": {"layout": "Behringer X-Touch Mini"}}), T);
    assert_eq!(r["result"]["added"], 0, "{r}");
    let r = h.request("engine.execute", json!({"command": "surface.midiLayout", "params": {"layout": "nothing"}}), T);
    assert_eq!(r["ok"], false, "{r}");
    let state = h.request("engine.execute", json!({"command": "surface.midi"}), T);
    assert_eq!(state["result"]["layouts"][0]["added"], true, "{state}");
}

#[test]
fn a_nanokontrol2_works_as_soon_as_it_is_plugged_in() {
    let mut h = demo(settings());
    open_photo(&mut h);
    *h.app.surface.midi.ports.found.write().unwrap() = vec![PortInfo { name: "nanoKONTROL2".into(), open: false, error: None }];
    frames(&mut h, 3);
    assert!(h.app.surface.midi.ports.wanted.read().unwrap().contains("nanoKONTROL2"));
    assert!(h.app.surface.settings().midi.layouts.contains("korg.nanoKontrol2"));
    assert_eq!(h.app.surface.settings().midi.name_of("midi.cc.1.0"), "Fader 1");
    // fader 1 (at the middle, where Exposure 0 sits) turns Exposure up
    for v in [64u8, 80, 100] {
        midi(&mut h, &[0xB0, 0, v]);
        h.step();
    }
    rest(&mut h);
    assert!(develop(&h).light.exposure > 1.0, "{}", develop(&h).light.exposure);
    // S 1 (a button sending 127, then 0) puts it back
    midi(&mut h, &[0xB0, 32, 127]);
    midi(&mut h, &[0xB0, 32, 0]);
    h.settle(T);
    assert_eq!(develop(&h).light.exposure, 0.0);
    // Track right goes to the next photo
    let before = h.app.session.active();
    midi(&mut h, &[0xB0, 59, 127]);
    midi(&mut h, &[0xB0, 59, 0]);
    h.settle(T);
    assert_ne!(h.app.session.active(), before);
}

#[test]
fn settings_lists_the_ports_and_learns_a_knob_with_how_it_sends() {
    let mut h = demo(settings());
    open_photo(&mut h);
    // the port thread found a controller
    *h.app.surface.midi.ports.found.write().unwrap() = vec![PortInfo { name: "Studio Keyboard".into(), open: false, error: None }];
    assert_eq!(h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "controls"}}), T)["ok"], true);
    h.settle(T);
    assert_eq!(h.request("ui.clickWidget", json!({"id": "button:surfaceDevice-midi"}), T)["ok"], true);
    h.settle(T);
    assert!(h.painted_text().iter().any(|t| t == "Studio Keyboard"), "the port is listed");
    assert!(h.app.surface.midi.ports.wanted.read().unwrap().is_empty(), "an unknown port stays with other programs until ticked");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "check:surface.midiPort-0"}), T)["ok"], true);
    h.settle(T);
    assert_eq!(h.app.surface.settings().midi.ports.get("Studio Keyboard"), Some(&true));
    assert!(h.app.surface.midi.ports.wanted.read().unwrap().contains("Studio Keyboard"), "the port thread is asked to open it");
    // touch an endless knob (two's complement): it is selected, remembered with its mode, and the photo stays
    let before = develop(&h);
    assert!(h.app.surface.runtime.learning(), "Touch to find listens while the page is open");
    midi(&mut h, &[0xB0, 1, 1]);
    midi(&mut h, &[0xB0, 1, 127]);
    h.settle(T);
    assert_eq!(h.app.surface.editor.control.as_deref(), Some("midi.cc.1.1"));
    assert_eq!(h.app.surface.editor.device, "midi");
    assert_eq!(h.app.surface.settings().midi.controls.get("midi.cc.1.1").map(|c| c.mode), Some(CcMode::TwosComplement));
    assert_eq!(develop(&h), before, "a touched knob is found, not turned");
    for id in ["combo:surfaceMidiMode", "field:surfaceMidiName", "button:surfaceControl-midi.cc.1.1", "field:surfaceActionSearch"] {
        assert!(h.app.widgets.iter().any(|(w, _)| w == id), "{id}");
    }
    // a knob lists values first: put Exposure on it
    h.app.surface.editor.filter = "Exposure".into();
    h.settle(T);
    crate::settings_screen::reveal(&mut h, "item:surfaceAction-v.light.exposure");
    assert_eq!(h.request("ui.clickWidget", json!({"id": "item:surfaceAction-v.light.exposure"}), T)["ok"], true);
    h.settle(T);
    let p = h.app.surface.settings().active_profile().unwrap().clone();
    assert_eq!(p.base.get("midi.cc.1.1"), Some(&Binding::value("light.exposure")));
    // close Settings: the knob turns Exposure
    h.app.ui.dialog = None;
    h.settle(T);
    for _ in 0..40 {
        h.step();
    }
    for _ in 0..5 {
        midi(&mut h, &[0xB0, 1, 1]);
        h.step();
    }
    rest(&mut h);
    assert!(develop(&h).light.exposure > before.light.exposure);
    // surface.midi reports it all
    let st = h.request("engine.execute", json!({"command": "surface.midi"}), T)["result"].clone();
    assert_eq!(st["ports"][0]["use"], true);
    assert_eq!(st["controls"]["midi.cc.1.1"]["mode"], "twosComplement");
    // a bad control id or mode is refused
    for p in [json!({"control": "key.1"}), json!({"control": "midi.cc.1.1", "mode": "sideways"})] {
        let r = h.request("engine.execute", json!({"command": "surface.midiControl", "params": p}), T);
        assert_eq!(r["ok"], false, "{r}");
    }
}

/// A controller that is unplugged can't send the release of a key it holds.
#[test]
fn a_lost_port_lets_its_keys_go() {
    let mut s = settings();
    let profile = s.profile.clone();
    let p = s.profiles.iter_mut().find(|p| p.name == profile).unwrap();
    p.base.insert("midi.note.1.46".into(), Binding::command("brush.erase"));
    let mut h = demo(s);
    open_photo(&mut h);
    let port = |open| vec![PortInfo { name: "X-TOUCH MINI".into(), open, error: None }];
    *h.app.surface.midi.ports.found.write().unwrap() = port(true);
    h.settle(T);
    midi(&mut h, &[0x90, 46, 127]);
    h.settle(T);
    assert!(h.app.ui.brush_erase, "erasing while held");
    *h.app.surface.midi.ports.found.write().unwrap() = port(false);
    h.settle(T);
    h.step();
    assert!(!h.app.ui.brush_erase, "still erasing");
}

/// What a control sends is not told by its first message: it is guessed again from the next ones.
#[test]
fn a_learnt_control_is_guessed_again_from_what_it_goes_on_sending() {
    let mut s = settings();
    s.midi.feedback = false;
    let mut h = demo(s);
    open_photo(&mut h);
    let mode = |h: &Headless, id: &str| h.app.surface.settings().midi.controls.get(id).map(|c| c.mode);
    // learnt from a button: 127 on the press reads as a turn until the 0 of the release comes
    h.app.surface.runtime.arm_learn();
    midi(&mut h, &[0xB0, 40, 127]);
    midi(&mut h, &[0xB0, 40, 0]);
    assert_eq!(mode(&h, "midi.cc.1.40"), Some(CcMode::Button));
    // learnt from a fader near the bottom: it reads as an endless knob until it moves on
    h.app.surface.runtime.cancel_learn();
    h.app.surface.runtime.arm_learn();
    midi(&mut h, &[0xB0, 41, 10]);
    h.app.surface.runtime.cancel_learn();
    for v in [20u8, 40, 60, 90] {
        midi(&mut h, &[0xB0, 41, v]);
        h.step();
    }
    assert_eq!(mode(&h, "midi.cc.1.41"), Some(CcMode::Absolute));
    // what the user sets stays set
    run(&mut h, "surface.midiControl", json!({"control": "midi.cc.1.42", "mode": "offset"}));
    for v in [127u8, 0] {
        midi(&mut h, &[0xB0, 42, v]);
    }
    assert_eq!(mode(&h, "midi.cc.1.42"), Some(CcMode::Offset));
}

fn run(h: &mut Headless, command: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{r}");
}

/// A range of exactly 1 % is allowed, also where the two numbers' difference comes out a hair under.
#[test]
fn a_range_of_one_per_cent_is_taken() {
    let mut h = demo(settings());
    run(&mut h, "surface.midiControl", json!({"control": "midi.cc.1.1", "from": 0.2, "to": 0.21}));
}
