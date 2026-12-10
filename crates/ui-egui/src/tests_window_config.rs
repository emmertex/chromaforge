//! Each catalog's window configuration ([`crate::window_config`]): the records, `ui.json`'s
//! layout, and what a catalog switch saves and applies.

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::module::{ScreenMode, SecondMode};
use crate::window_config::{self, CatalogWindows, Record};
use crate::window_place::WindowPlace;
use crate::{LccApp, Services, UiState};

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("lc-ui-window-config-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn path(&self, rel: &str) -> std::path::PathBuf {
        self.0.join(rel)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn place(w: f32, h: f32, x: f32, y: f32) -> WindowPlace {
    WindowPlace { size: [w, h], zoomed: false, position: Some([x, y]) }
}

/// The `ui.json` the app writes for `ui` (as `PrefsWriter` makes it).
fn file_of(ui: &UiState) -> Value {
    let mut v = serde_json::to_value(ui).unwrap();
    window_config::ui_json_to_file(&mut v);
    v
}

/// `ui.json` read back as the app reads it.
fn read_file(v: Value) -> UiState {
    let Value::Object(mut fields) = v else { panic!("not an object") };
    window_config::ui_json_from_file(&mut fields);
    serde_json::from_value(Value::Object(fields)).unwrap()
}

fn windows_of(dir: &std::path::Path) -> Option<Value> {
    lcc_catalog::library::CatalogSettings::load(dir).windows
}

/// Given each field of both windows' records, when the app settings are written and read back,
/// then every one comes back as it was.
#[test]
fn every_window_field_survives_the_app_settings() {
    let mut ui = UiState {
        window: Some(WindowPlace { size: [1500.0, 950.0], zoomed: true, position: Some([-1200.0, 40.0]) }),
        screen_mode: ScreenMode::FullScreenHidePanels,
        // (smaller than the Primary may be: the Secondary has a smallest of its own)
        second_display: Some(place(700.0, 500.0, 2600.0, 80.0)),
        second_window: true,
        second_mode: SecondMode::Survey,
        ..UiState::default()
    };
    let back = read_file(file_of(&ui));
    assert_eq!(back.window, ui.window, "the Primary's frame and zoom");
    assert_eq!(back.screen_mode, ScreenMode::FullScreenHidePanels, "its screen mode, all four kept as they are");
    assert_eq!(back.second_display, ui.second_display, "the Secondary's frame");
    assert!(back.second_window, "the Secondary open");
    assert_eq!(back.second_mode, SecondMode::Survey, "what it shows");
    // and the same through a catalog's records
    let mut other = UiState::default();
    window_config::apply_catalog_record(&mut other, &window_config::catalog_record(&ui));
    assert_eq!(
        (other.window, other.second_display, other.screen_mode, other.second_window, other.second_mode),
        (ui.window, ui.second_display, ui.screen_mode, true, SecondMode::Survey)
    );
    for mode in [ScreenMode::Normal, ScreenMode::FullScreenMenu, ScreenMode::FullScreen] {
        ui.screen_mode = mode;
        assert_eq!(read_file(file_of(&ui)).screen_mode, mode);
    }
}

/// Given the app settings as written, then the screen mode and the Secondary's open and view are
/// inside the window records, the keys they replace are gone, and Full Screen Preview is not there.
#[test]
fn the_records_replace_the_older_keys() {
    let ui = UiState {
        screen_mode: ScreenMode::FullScreenMenu,
        second_window: true,
        second_mode: SecondMode::Grid,
        fullscreen: true,
        ..UiState::default()
    };
    let v = file_of(&ui);
    for gone in ["screenMode", "secondWindow", "secondMode", "fullscreen"] {
        assert!(v.get(gone).is_none(), "{gone} is no longer written: {v}");
    }
    assert_eq!(v["window"]["screenMode"], "fullScreenMenu");
    assert_eq!(v["secondDisplay"]["open"], true);
    assert_eq!(v["secondDisplay"]["view"], "grid");
    assert_eq!(v["secondDisplay"]["screenMode"], "normal", "the Secondary has no full screen of its own yet");
}

/// Given app settings from before the records (top-level `screenMode`, `secondWindow`,
/// `secondMode`, `fullscreen`), when they are read, then the older keys are taken, except Full
/// Screen Preview, which never reopens; and a record's value wins over an older key beside it.
#[test]
fn older_app_settings_are_read_once_into_the_records() {
    let old =
        json!({"window": {"size": [1300.0, 800.0]}, "screenMode": "fullScreen", "secondWindow": true, "secondMode": "compare", "fullscreen": true});
    let ui = read_file(old);
    assert_eq!(ui.screen_mode, ScreenMode::FullScreen);
    assert!(ui.second_window);
    assert_eq!(ui.second_mode, SecondMode::Compare);
    assert!(!ui.fullscreen, "Full Screen Preview is never reopened");
    assert_eq!(ui.window.map(|w| w.size), Some([1300.0, 800.0]));
    // an older release ran since and wrote its keys again: the records win
    let both = json!({"window": {"size": [1300.0, 800.0], "screenMode": "normal"}, "screenMode": "fullScreen",
        "secondDisplay": {"open": false, "view": "loupe"}, "secondWindow": true, "secondMode": "grid"});
    let ui = read_file(both);
    assert_eq!((ui.screen_mode, ui.second_window, ui.second_mode), (ScreenMode::Normal, false, SecondMode::Loupe));
}

/// The fields of the app settings this change touches, as the last release (26.49.3) declares
/// them: strict, as there.
#[derive(serde::Deserialize)]
#[serde(default, rename_all = "camelCase")]
#[allow(dead_code)]
struct Released {
    #[serde(deserialize_with = "WindowPlace::lenient")]
    window: Option<WindowPlace>,
    fullscreen: bool,
    second_window: bool,
    screen_mode: ScreenMode,
    second_mode: SecondMode,
    #[serde(default)]
    library: Option<String>,
}

impl Default for Released {
    fn default() -> Self {
        Released {
            window: None,
            fullscreen: false,
            second_window: false,
            screen_mode: ScreenMode::Normal,
            second_mode: SecondMode::Loupe,
            library: None,
        }
    }
}

/// Given the app settings this version writes, when a release from before reads them, then they
/// parse (nothing it knows changed type, so the file is not set aside) and its window is kept.
#[test]
fn a_release_from_before_reads_the_new_app_settings() {
    let ui = UiState {
        window: Some(place(1400.0, 900.0, 10.0, 20.0)),
        second_display: Some(place(800.0, 600.0, 1600.0, 0.0)),
        second_window: true,
        screen_mode: ScreenMode::FullScreen,
        ..UiState::default()
    };
    let v = file_of(&ui);
    let old: Released = serde_json::from_value(v.clone()).unwrap_or_else(|e| panic!("an older release would set the file aside: {e}\n{v}"));
    assert_eq!(old.window, ui.window, "its window is read as before");
    assert!(!old.second_window, "it reads the Secondary as closed");
    // and the whole of today's state, as the strict type it is, reads the file too
    let _: UiState = serde_json::from_value(v).unwrap();
}

/// Given records with values no version writes, when they are read, then each value that is
/// one is taken, the others are left out (never a panic, never the whole record lost).
#[test]
fn a_hostile_record_keeps_what_reads() {
    let cases = [
        (json!({"size": [f64::MAX, 900.0], "screenMode": "fullScreen"}), None, Some(ScreenMode::FullScreen)),
        (json!({"size": [1200.0, 800.0], "screenMode": "sideways"}), Some([1200.0, 800.0]), None),
        (json!({"size": "big", "screenMode": 3}), None, None),
        (json!({"size": [1200.0, 800.0], "position": [1e30, 5.0]}), Some([1200.0, 800.0]), None),
        (json!({"size": [-5.0, 0.0]}), None, None),
        (json!([1, 2, 3]), None, None),
        (json!(null), None, None),
    ];
    for (v, size, mode) in cases {
        let r = Record::read(&v, crate::window_place::MIN_SIZE);
        assert_eq!(r.place.map(|p| p.size), size, "{v}");
        assert_eq!(r.screen_mode, mode, "{v}");
        if let Some(p) = r.place {
            assert!(p.position.is_none_or(|q| q.iter().all(|c| c.abs() <= 16_384.0)), "a place no desktop has is dropped: {v}");
        }
    }
    // applied to a window, a bad frame leaves the last good one
    let mut ui = UiState { window: Some(place(1000.0, 700.0, 5.0, 5.0)), ..UiState::default() };
    let applied = window_config::apply_catalog_record(
        &mut ui,
        &json!({"primary": {"size": [f32::NAN, 1.0], "screenMode": "fullScreenMenu"}, "secondary": "x"}),
    );
    assert_eq!(ui.window, Some(place(1000.0, 700.0, 5.0, 5.0)), "the last good frame");
    assert_eq!(applied.primary, None, "and nothing to move");
    assert_eq!(ui.screen_mode, ScreenMode::FullScreenMenu, "the value that read");
    assert_eq!(ui.window_fullscreen, Some(true), "the window is asked into full screen");
}

/// Runs frames for `secs` of the interface's clock.
fn run_for(h: &mut Headless, secs: f64) {
    let until = h.time + secs;
    while h.time < until {
        h.step();
    }
}

fn app_on(dir: &std::path::Path) -> Headless {
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::new().with_fs(), Services { png: None, ..Default::default() }), [1300.0, 900.0], 1.0);
    h.app.run("app.openLibrary", json!({"path": dir.to_string_lossy()})).unwrap();
    h.step();
    h
}

/// Given two catalogs, when the windows change in one and the app switches to the other and
/// back, then each catalog keeps its own windows: the new one starts from the last-used one's,
/// its own changes never reach the first, and the first's come back when it opens again.
#[test]
fn a_catalog_switch_keeps_each_catalogs_windows() {
    let s = Scratch::new("switch");
    let (a, b) = (s.path("a"), s.path("b"));
    let mut h = app_on(&a);
    CatalogWindows::watch(&mut h.app);
    let in_a = place(1200.0, 800.0, 100.0, 50.0);
    h.app.ui.window = Some(in_a);
    h.app.ui.screen_mode = ScreenMode::FullScreenMenu;
    h.app.ui.second_window = true;
    h.app.ui.second_display = Some(place(700.0, 500.0, 1500.0, 0.0));
    run_for(&mut h, 1.1);
    assert_eq!(Record::read(&windows_of(&a).expect("saved with A")["primary"], crate::window_place::MIN_SIZE).place, Some(in_a));

    h.app.run("app.openLibrary", json!({"path": b.to_string_lossy()})).unwrap();
    run_for(&mut h, 1.1);
    let b_saved = windows_of(&b).expect("a new catalog starts from the last-used one's");
    assert_eq!(Record::read(&b_saved["primary"], crate::window_place::MIN_SIZE).place, Some(in_a));
    assert_eq!(h.app.catalog_windows.take_pending(), None, "nothing of B's own to apply");
    let in_b = place(900.0, 600.0, 400.0, 300.0);
    h.app.ui.window = Some(in_b);
    h.app.ui.screen_mode = ScreenMode::Normal;
    h.app.ui.second_display = Some(place(600.0, 400.0, 0.0, 900.0));
    run_for(&mut h, 1.1);
    assert_eq!(Record::read(&windows_of(&b).unwrap()["primary"], crate::window_place::MIN_SIZE).place, Some(in_b), "B's own change saved with B");
    assert_eq!(Record::read(&windows_of(&a).unwrap()["primary"], crate::window_place::MIN_SIZE).place, Some(in_a), "and not with A");

    h.app.run("app.openLibrary", json!({"path": a.to_string_lossy()})).unwrap();
    h.step();
    assert_eq!(h.app.ui.window, Some(in_a), "A opens with its own windows");
    assert_eq!(h.app.ui.screen_mode, ScreenMode::FullScreenMenu);
    assert!(h.app.ui.second_window, "its Secondary open again");
    let pending = h.app.catalog_windows.take_pending().expect("the host is told");
    assert_eq!(pending.primary, Some(in_a), "to move the Primary");
    assert_eq!(pending.secondary, Some(place(700.0, 500.0, 1500.0, 0.0)), "and the open Secondary, to A's place");
    assert_eq!(h.app.ui.second_display, Some(place(700.0, 500.0, 1500.0, 0.0)));
    run_for(&mut h, 1.1);
    assert_eq!(Record::read(&windows_of(&b).unwrap()["primary"], crate::window_place::MIN_SIZE).place, Some(in_b), "B kept its windows");
    assert_eq!(Record::read(&windows_of(&a).unwrap()["primary"], crate::window_place::MIN_SIZE).place, Some(in_a));
}

/// Given the windows changed and Full Screen Preview on, then the catalog's records hold the
/// screen mode beneath the preview, and no preview.
#[test]
fn full_screen_preview_is_never_saved_with_the_catalog() {
    let s = Scratch::new("preview");
    let a = s.path("a");
    let mut h = app_on(&a);
    CatalogWindows::watch(&mut h.app);
    h.app.ui.screen_mode = ScreenMode::FullScreenMenu;
    h.app.ui.fullscreen = true;
    run_for(&mut h, 1.1);
    let saved = windows_of(&a).unwrap();
    assert_eq!(saved["primary"]["screenMode"], "fullScreenMenu", "the mode beneath the preview");
    assert!(!saved.to_string().contains("fullscreen"), "no preview: {saved}");
}

/// Given an app whose host has no windows to save (headless, a snapshot), then nothing is
/// written into the catalog; and once on, a catalog settings file that can't be read is never
/// written over.
#[test]
fn the_catalog_is_written_only_by_a_window_host_and_never_over_a_damaged_file() {
    let s = Scratch::new("guard");
    let a = s.path("a");
    let mut h = app_on(&a);
    h.app.ui.window = Some(place(1200.0, 800.0, 0.0, 0.0));
    run_for(&mut h, 1.1);
    assert_eq!(windows_of(&a), None, "no host, nothing written");
    let file = a.join(lcc_catalog::library::SETTINGS_FILE);
    std::fs::write(&file, b"{ not json").unwrap();
    CatalogWindows::watch(&mut h.app);
    h.app.ui.window = Some(place(1000.0, 700.0, 0.0, 0.0));
    run_for(&mut h, 2.1);
    assert_eq!(std::fs::read(&file).unwrap(), b"{ not json", "the damaged file is left as it was");
}
