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
