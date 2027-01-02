//! Where Windows converts a monitor's colours itself (HDR, automatic colour management), no monitor profile is used,
//! a chosen one neither, and none can be chosen.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use lcc_codecs::{NamedSpace, icc::write_named};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::{LccApp, ScreenManaged, Services};

const WAIT: Duration = Duration::from_secs(60);
const CHOOSE: &str = "button:settingsDisplayProfile";
const SCREEN: &str = "button:settingsDisplayProfileNone";

/// What the stand-in for Windows answers, changed by the test.
type Answer = Arc<Mutex<Option<ScreenManaged>>>;

fn id(space: NamedSpace) -> u64 {
    lcc_engine::display::Display::from_bytes("", &write_named(space)).unwrap().id()
}

/// A generated profile in a file, as one chosen in Settings.
fn chosen(dir: &lcc_testkit::TempDir) -> String {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join("made-up.icc");
    std::fs::write(&path, write_named(NamedSpace::ProPhoto)).unwrap();
    path.to_string_lossy().to_string()
}

/// The app on Windows (`managed`) or elsewhere (`None`), its screen's profile Display P3, with Settings ▸ Display open.
fn open(managed: Option<&Answer>, saved: &str) -> Headless {
    let screen_managed = managed.map(|answer| {
        let answer = answer.clone();
        Box::new(move || *answer.lock().unwrap()) as crate::ScreenManagedFn
    });
    // (as the Windows reader does: no screen profile while Windows converts the colours)
    let answer = managed.cloned();
    let screen_profile: crate::ScreenProfileFn = Box::new(move || match &answer {
        Some(a) if a.lock().unwrap().is_some() => None,
        _ => Some(write_named(NamedSpace::DisplayP3)),
    });
    let services = Services { png: None, screen_managed, screen_profile: Some(screen_profile), ..Default::default() };
    let mut app = LccApp::new(lcc_engine::Session::new(), services);
    app.ui.settings.display_profile = saved.to_string();
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    assert!(h.settle(WAIT));
    let r = h.request("engine.execute", json!({"command": "app.settings", "params": {"tab": "display"}}), WAIT);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    h
}

/// Enough frames for the once-a-second question to be asked again.
fn frames(h: &mut Headless) {
    for _ in 0..90 {
        h.step();
    }
}

fn says(h: &Headless, start: &str) -> bool {
    h.painted_text().iter().any(|t| t.starts_with(start))
}

fn has(h: &Headless, widget: &str) -> bool {
    h.app.widgets.iter().any(|(w, _)| w == widget)
}

fn report(h: &mut Headless) -> Value {
    h.request("engine.execute", json!({"command": "app.displayProfile", "params": {}}), WAIT)["result"].clone()
}

#[test]
fn a_chosen_profile_is_kept_but_not_used_while_windows_converts_the_colours() {
    let dir = lcc_testkit::TempDir::new("app-screen-managed");
    let saved = chosen(&dir);
    let answer: Answer = Arc::new(Mutex::new(Some(ScreenManaged::Hdr)));
    let mut h = open(Some(&answer), &saved);
    for (managed, row) in [(ScreenManaged::Hdr, "Managed by Windows (HDR)"), (ScreenManaged::AutoColour, "None (the display is treated as sRGB)")] {
        *answer.lock().unwrap() = Some(managed);
        frames(&mut h);
        assert_eq!(h.app.renderer.display_id(), None, "{managed:?}: no profile in use");
        assert_eq!(h.app.ui.settings.display_profile, saved, "{managed:?}: the choice stays saved");
        assert!(says(&h, row), "{managed:?}: {:?}", h.painted_text());
        assert!(says(&h, "Windows manages this monitor's colours"), "{managed:?}");
        assert!(says(&h, "The profile you chose is not used"), "{managed:?}");
        assert!(!has(&h, CHOOSE) && !has(&h, SCREEN), "{managed:?}: nothing to choose");
    }
    assert!(says(&h, "Windows manages this monitor's colours (automatic colour management)"));

    // standard SDR: the choice is used again, by itself
    *answer.lock().unwrap() = None;
    frames(&mut h);
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::ProPhoto)));
    assert!(has(&h, CHOOSE) && has(&h, SCREEN));
    assert!(!says(&h, "Windows manages") && !says(&h, "The profile you chose"));

    // and out of use again
    *answer.lock().unwrap() = Some(ScreenManaged::Hdr);
    frames(&mut h);
    assert_eq!(h.app.renderer.display_id(), None);
    let _ = std::fs::remove_dir_all(&*dir);
}

#[test]
fn the_command_refuses_a_choice_and_reports_what_is_in_use() {
    let dir = lcc_testkit::TempDir::new("app-screen-managed-command");
    let saved = chosen(&dir);
    let answer: Answer = Arc::new(Mutex::new(Some(ScreenManaged::Hdr)));
    let mut h = open(Some(&answer), &saved);
    for path in [json!(saved), Value::Null] {
        let r = h.request("engine.execute", json!({"command": "app.displayProfile", "params": {"path": path}}), WAIT);
        assert_eq!(r["ok"], false, "{r}");
        assert_eq!(h.app.ui.settings.display_profile, saved, "nothing changed");
    }
    let r = report(&mut h);
    assert_eq!((&r["path"], &r["managedByWindows"], &r["savedPath"]), (&Value::Null, &json!("hdr"), &json!(saved)), "{r}");
    *answer.lock().unwrap() = Some(ScreenManaged::AutoColour);
    assert_eq!(report(&mut h)["managedByWindows"], "autoColour", "asked afresh");
    *answer.lock().unwrap() = None;
    let r = report(&mut h);
    assert!(r["path"] == json!(saved) && r.get("managedByWindows").is_none(), "{r}");
    let _ = std::fs::remove_dir_all(&*dir);
}

#[test]
fn the_screen_profile_is_not_used_either_and_nothing_is_said_about_a_choice() {
    let answer: Answer = Arc::new(Mutex::new(Some(ScreenManaged::Hdr)));
    let mut h = open(Some(&answer), "");
    assert_eq!(h.app.renderer.display_id(), None);
    assert!(says(&h, "Managed by Windows (HDR)") && !says(&h, "The profile you chose"));
    *answer.lock().unwrap() = None;
    frames(&mut h);
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::DisplayP3)), "the screen's own again");
}

/// macOS, Linux and the web build have no `screen_managed`: a chosen profile and the screen's work as before.
#[test]
fn without_an_answer_from_windows_nothing_changes() {
    let dir = lcc_testkit::TempDir::new("app-screen-unmanaged");
    let saved = chosen(&dir);
    for (setting, used) in [(saved.as_str(), NamedSpace::ProPhoto), ("", NamedSpace::DisplayP3)] {
        let h = open(None, setting);
        assert_eq!(h.app.renderer.display_id(), Some(id(used)));
        assert!(has(&h, CHOOSE) && has(&h, SCREEN));
        assert!(!says(&h, "Managed by Windows") && !says(&h, "Windows manages"));
    }
    let _ = std::fs::remove_dir_all(&*dir);
}

/// The app on Windows, counting how often the mode is asked; the clock is the headless one (a frame is 1/60 s).
#[test]
fn the_mode_is_asked_at_most_once_a_second() {
    let asked = Arc::new(Mutex::new(0u32));
    let count = asked.clone();
    let screen_managed: crate::ScreenManagedFn = Box::new(move || {
        *count.lock().unwrap() += 1;
        None
    });
    let monitor: crate::ScreenMonitorFn = Box::new(|| Some(1));
    let services = Services { png: None, screen_managed: Some(screen_managed), screen_monitor: Some(monitor), ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::new(), services), [1400.0, 900.0], 1.0);
    h.step();
    let before = *asked.lock().unwrap();
    assert_eq!(before, 1, "asked on the first frame");
    for _ in 0..50 {
        h.step();
    }
    assert_eq!(*asked.lock().unwrap(), before, "not again within the second");
    for _ in 0..30 {
        h.step();
    }
    assert_eq!(*asked.lock().unwrap(), before + 1, "once more after it");
}

/// A switch of HDR on the monitor the window stays on (its handle unchanged): the profile goes out of use and comes
/// back, the screen's and a chosen one, and an unchanged mode outdates no picture.
#[test]
fn a_switch_of_mode_on_the_same_monitor_is_followed_both_ways() {
    let dir = lcc_testkit::TempDir::new("app-screen-managed-switch");
    let saved = chosen(&dir);
    for (setting, used) in [(saved.as_str(), NamedSpace::ProPhoto), ("", NamedSpace::DisplayP3)] {
        let answer: Answer = Arc::new(Mutex::new(None));
        let mut h = open(Some(&answer), setting);
        h.app.services.screen_monitor = Some(Box::new(|| Some(1)));
        frames(&mut h);
        for _ in 0..2 {
            assert_eq!(h.app.renderer.display_id(), Some(id(used)), "{used:?}: in SDR");
            let before = h.app.renderer.display().cloned().unwrap();
            frames(&mut h);
            frames(&mut h);
            assert!(Arc::ptr_eq(&before, h.app.renderer.display().unwrap()), "{used:?}: same mode, nothing made again");
            *answer.lock().unwrap() = Some(ScreenManaged::Hdr);
            frames(&mut h);
            assert_eq!(h.app.renderer.display_id(), None, "{used:?}: in HDR");
            *answer.lock().unwrap() = None;
            frames(&mut h);
        }
        assert_eq!(h.app.renderer.display_id(), Some(id(used)));
    }
    let _ = std::fs::remove_dir_all(&*dir);
}

/// The line about colours beyond sRGB is said only while the window has an HDR view with the monitor's range: not in
/// a window opened while the monitor was in SDR, which has none after HDR is switched on in Windows.
#[test]
fn colours_beyond_srgb_are_mentioned_only_with_an_hdr_view() {
    struct HdrWindow;
    impl crate::HdrOutput for HdrWindow {
        fn headroom(&mut self) -> Option<f32> {
            Some(4.0)
        }
        fn gamut(&mut self) -> Option<lcc_pipeline::DisplaySpace> {
            lcc_pipeline::DisplaySpace::of(lcc_pipeline::OutputSpace::DisplayP3, 3)
        }
        fn upload(&mut self, _: u8, _: usize, _: usize, _: &[f32]) -> Result<egui::TextureId, String> {
            Ok(egui::TextureId::User(1))
        }
    }
    const LINE: &str = "Only the HDR view shows colours";
    let answer: Answer = Arc::new(Mutex::new(Some(ScreenManaged::Hdr)));
    let mut h = open(Some(&answer), "");
    assert!(says(&h, "Windows manages this monitor's colours while it is in HDR"));
    assert!(!says(&h, LINE), "no HDR view in this window");
    h.app.services.hdr_output = Some(Box::new(HdrWindow));
    frames(&mut h);
    assert!(says(&h, LINE));
}
