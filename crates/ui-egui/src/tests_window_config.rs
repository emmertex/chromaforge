//! Per-catalog window configuration ([`crate::window_config`]): records, `ui.json` layout, catalog-switch save/apply.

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
    WindowPlace { size: [w, h], position: Some([x, y]) }
}

/// The `ui.json` the app writes for `ui` (via `PrefsWriter`).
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

/// Every field of both windows' records survives a settings write/read round trip.
#[test]
fn every_window_field_survives_the_app_settings() {
    let mut ui = UiState {
        window: Some(WindowPlace { size: [1500.0, 950.0], position: Some([-1200.0, 40.0]) }),
        screen_mode: ScreenMode::FullScreenHidePanels,
        // (smaller than the Primary's minimum: the Secondary has its own)
        second_display: Some(place(700.0, 500.0, 2600.0, 80.0)),
        second_window: true,
        second_mode: SecondMode::Survey,
        ..UiState::default()
    };
    let back = read_file(file_of(&ui));
    assert_eq!(back.window, ui.window, "the Primary's frame");
    assert_eq!(back.screen_mode, ScreenMode::FullScreenHidePanels, "its screen mode, all four kept as they are");
    assert_eq!(back.second_display, ui.second_display, "the Secondary's frame");
    assert!(back.second_window, "the Secondary open");
    assert_eq!(back.second_mode, SecondMode::Survey, "what it shows");
    // same through a catalog's records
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

/// Written settings: screen mode and the Secondary's open/view live inside the window records; replaced keys gone;
/// no Full Screen Preview.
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
    assert_eq!(v["secondDisplay"]["screenMode"], "normal");
    let full = file_of(&UiState { second_full_screen: true, ..ui });
    assert_eq!(full["secondDisplay"]["screenMode"], "fullScreen");
    assert!(full.get("secondFullScreen").is_none(), "only in its record: {full}");
    assert!(read_file(full).second_full_screen);
}

/// Pre-records settings (top-level `screenMode`, `secondWindow`, `secondMode`, `fullscreen`) are read, except Full
/// Screen Preview (never reopens); a record's value wins over an older key beside it.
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
    // an older release rewrote its keys since: records win
    let both = json!({"window": {"size": [1300.0, 800.0], "screenMode": "normal"}, "screenMode": "fullScreen",
        "secondDisplay": {"open": false, "view": "loupe"}, "secondWindow": true, "secondMode": "grid"});
    let ui = read_file(both);
    assert_eq!((ui.screen_mode, ui.second_window, ui.second_mode), (ScreenMode::Normal, false, SecondMode::Loupe));
}

/// The app-settings fields this change touches, as the last release (26.49.3) declares them (strict, as there).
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

/// Settings written by this version parse in the previous release (no known field changed type, so the file isn't
/// set aside) and its window is kept.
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
    // the whole current state, as its strict type, reads the file too
    let _: UiState = serde_json::from_value(v).unwrap();
}

/// Records with values no version writes: valid values are taken, others dropped (no panic, never the whole record
/// lost).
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
    // applied to a window, a bad frame keeps the last good one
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

/// Runs frames for `secs` of the UI clock.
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

/// Two catalogs: each keeps its own windows across switches; a new one starts from the last-used one's, its changes
/// never reach the first, and the first's return when reopened.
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

/// With Full Screen Preview on, the catalog's records hold the screen mode beneath it, not the preview.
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

/// A host with no windows to save (headless, snapshot) writes nothing into the catalog; an unreadable catalog
/// settings file is never overwritten.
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

// ---- one configuration per set of displays ----

use crate::display_set::Display;

fn display(x: f64, y: f64, w: f64, h: f64, menu: bool) -> Display {
    Display { frame: [x, y, w, h], visible: [x, y, w, h], has_menubar: menu }
}

fn main_display() -> Display {
    display(0.0, 0.0, 1512.0, 950.0, true)
}
fn right_display() -> Display {
    display(1512.0, 0.0, 2560.0, 1440.0, false)
}
fn left_display() -> Display {
    display(-1920.0, 100.0, 1920.0, 1080.0, false)
}
fn three() -> Vec<Display> {
    vec![main_display(), right_display(), left_display()]
}
fn two() -> Vec<Display> {
    vec![main_display(), left_display()]
}

/// An app on catalog `dir` that lists `displays`, with its windows watched.
fn app_with(dir: &std::path::Path, displays: Vec<Display>) -> Headless {
    let mut h = app_on(dir);
    h.app.catalog_windows.set_displays(displays);
    CatalogWindows::watch(&mut h.app);
    h
}

/// The saved list of configurations, most recently used first, as (their displays, the Primary's place).
fn saved(dir: &std::path::Path) -> Vec<(Value, Option<WindowPlace>)> {
    let windows = windows_of(dir).expect("saved");
    windows
        .as_array()
        .unwrap_or_else(|| panic!("a list of records: {windows}"))
        .iter()
        .map(|r| (r["displays"].clone(), Record::read(&r["primary"], crate::window_place::MIN_SIZE).place))
        .collect()
}

#[test]
fn unplugging_and_replugging_a_display_brings_the_windows_back() {
    let s = Scratch::new("replug");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    let on_right = place(900.0, 600.0, 2000.0, 80.0);
    h.app.ui.window = Some(on_right);
    run_for(&mut h, 1.1);
    assert_eq!(saved(&a).len(), 1, "one set so far");
    assert_eq!(saved(&a)[0].1, Some(on_right));

    // the display goes: the system leaves the window where it was, out of reach
    h.app.catalog_windows.set_displays(two());
    run_for(&mut h, 0.6);
    assert_eq!(h.app.ui.window, Some(on_right), "a change that has not stayed is not acted on");
    run_for(&mut h, 1.2);
    let moved = h.app.ui.window.expect("still has a window");
    assert_ne!(moved, on_right, "a window left out of reach comes onto a display that is there");
    let pos = moved.position.expect("a place");
    assert!(pos[0] >= 0.0 && pos[0] + moved.size[0] <= 1512.0, "onto the main display: {moved:?}");
    assert!(h.app.catalog_windows.take_pending().and_then(|p| p.primary).is_some(), "the host is told to move it");
    run_for(&mut h, 1.1);
    let records = saved(&a);
    assert_eq!(records.len(), 2, "the new set has a record of its own");
    assert_eq!(records[0].1, Some(moved));
    assert_eq!(records[1].1, Some(on_right), "and the old set's is untouched");

    // plugged back in
    h.app.catalog_windows.set_displays(three());
    run_for(&mut h, 1.5);
    assert_eq!(h.app.ui.window, Some(on_right), "the saved frame returns on the replugged display");
    assert_eq!(h.app.catalog_windows.take_pending().and_then(|p| p.primary), Some(on_right));
    run_for(&mut h, 1.1);
    assert_eq!(saved(&a)[0].1, Some(on_right), "the set in use is the most recently used again");
}

#[test]
fn a_full_screen_on_a_display_that_is_gone_drops_to_normal_in_the_new_set_only() {
    let s = Scratch::new("fullscreen");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    h.app.ui.window = Some(place(900.0, 600.0, 2000.0, 80.0));
    h.app.ui.screen_mode = ScreenMode::FullScreen;
    run_for(&mut h, 1.1);
    h.app.catalog_windows.set_displays(two());
    run_for(&mut h, 2.5);
    assert_eq!(h.app.ui.screen_mode, ScreenMode::Normal, "a plain window on a display that is there");
    let windows = windows_of(&a).unwrap();
    let modes: Vec<&str> = windows.as_array().unwrap().iter().map(|r| r["primary"]["screenMode"].as_str().unwrap_or("")).collect();
    assert_eq!(modes, ["normal", "fullScreen"], "the three-display record keeps its full screen");
    h.app.catalog_windows.set_displays(three());
    run_for(&mut h, 1.5);
    assert_eq!(h.app.ui.screen_mode, ScreenMode::FullScreen, "back on the replugged display");
}

#[test]
fn nothing_is_saved_while_the_displays_are_changing_and_a_flicker_puts_the_set_back() {
    let s = Scratch::new("flicker");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    let home = place(900.0, 600.0, 2000.0, 80.0);
    h.app.ui.window = Some(home);
    run_for(&mut h, 1.1);
    let before = std::fs::read(a.join(lcc_catalog::library::SETTINGS_FILE)).unwrap();
    // a display wakes: the list goes empty, then shows one display, and the system parks the window on it
    h.app.catalog_windows.set_displays(vec![]);
    run_for(&mut h, 0.4);
    h.app.catalog_windows.set_displays(vec![main_display()]);
    h.app.ui.window = Some(place(900.0, 600.0, 100.0, 50.0));
    run_for(&mut h, 0.5);
    assert_eq!(std::fs::read(a.join(lcc_catalog::library::SETTINGS_FILE)).unwrap(), before, "nothing saved while it changes");
    // and the displays are all back before anything settled
    h.app.catalog_windows.set_displays(three());
    run_for(&mut h, 0.4);
    assert_eq!(h.app.ui.window, Some(home), "the set's own frame is applied again");
    assert!(h.app.catalog_windows.take_pending().and_then(|p| p.primary).is_some(), "and the host moves the window back");
    run_for(&mut h, 2.2);
    assert_eq!(saved(&a).len(), 1, "no record for the passing set");
    assert_eq!(saved(&a)[0].1, Some(home));
}

#[test]
fn no_display_list_means_no_saving_and_no_change() {
    let s = Scratch::new("asleep");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    h.app.ui.window = Some(place(900.0, 600.0, 2000.0, 80.0));
    run_for(&mut h, 1.1);
    h.app.catalog_windows.set_displays(vec![]);
    h.app.ui.window = Some(place(800.0, 500.0, 10.0, 10.0));
    run_for(&mut h, 30.0);
    assert_eq!(saved(&a)[0].1, Some(place(900.0, 600.0, 2000.0, 80.0)), "asleep for a long time: still nothing saved");
}

#[test]
fn a_set_the_catalog_has_no_record_for_keeps_the_windows_and_starts_a_record() {
    let s = Scratch::new("newset");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    let on_main = place(900.0, 600.0, 100.0, 50.0);
    h.app.ui.window = Some(on_main);
    run_for(&mut h, 1.1);
    h.app.catalog_windows.set_displays(vec![main_display(), display(1512.0, 0.0, 1920.0, 1080.0, false)]);
    run_for(&mut h, 2.5);
    assert_eq!(h.app.ui.window, Some(on_main), "a window that can be reached stays where it is");
    assert_eq!(h.app.catalog_windows.take_pending(), Some(Default::default()), "nothing for the host to move");
    assert_eq!(saved(&a).len(), 2, "a record is started for the new set");
}

#[test]
fn a_catalog_remembers_the_sixteen_sets_it_used_last() {
    let s = Scratch::new("cap");
    let a = s.path("a");
    let mut h = app_with(&a, vec![main_display()]);
    h.app.ui.window = Some(place(900.0, 600.0, 100.0, 50.0));
    run_for(&mut h, 1.1);
    for i in 1..=17 {
        h.app.catalog_windows.set_displays(vec![display(0.0, 0.0, 1400.0 + f64::from(i), 900.0, true)]);
        run_for(&mut h, 1.5);
        h.app.ui.window = Some(place(900.0 + i as f32, 600.0, 100.0, 50.0));
        run_for(&mut h, 1.1);
    }
    let records = saved(&a);
    assert_eq!(records.len(), 16, "no more than 16");
    assert_eq!(records[0].0, json!([[0, 0, 1417, 900, 1]]), "the set in use first");
    assert!(!records.iter().any(|r| r.0 == json!([[0, 0, 1512, 950, 1]])), "the least recently used went");
}

#[test]
fn the_older_single_configuration_is_the_first_sets_and_a_bad_record_costs_only_itself() {
    let s = Scratch::new("legacy");
    let a = s.path("a");
    let b = s.path("b");
    let mut h = app_on(&a);
    let mut settings = lcc_catalog::library::CatalogSettings::load(&a);
    settings.windows = Some(json!({"primary": {"size": [1000.0, 700.0], "position": [20.0, 30.0]}}));
    h.app.session.set_catalog_settings(&settings).unwrap();
    h.app.catalog_windows.set_displays(three());
    CatalogWindows::watch(&mut h.app);
    h.app.ui.window = Some(place(1100.0, 700.0, 25.0, 30.0));
    run_for(&mut h, 1.1);
    let records = saved(&a);
    assert_eq!(records.len(), 1, "the older configuration was the set's own, and is replaced by what it was left as: {records:?}");
    assert_eq!(records[0].1, Some(place(1100.0, 700.0, 25.0, 30.0)));
    drop(h);

    let mut h = app_on(&b);
    let mut settings = lcc_catalog::library::CatalogSettings::load(&b);
    settings.windows = Some(json!([
        7, {"displays": "x"}, {"displays": [[0, 0, 1512, 950, 1], [1512, 0, 2560, 1440, 0], [-1920, 100, 1920, 1080, 0]], "primary": {"size": [1000.0, 700.0], "position": [20.0, 30.0]}},
        {"displays": [[0, 0, 1]], "primary": {"size": [1.0, 1.0]}}, {"displays": [[0, 0, 5, 5, 1]], "primary": {"size": "huge"}}
    ]));
    h.app.session.set_catalog_settings(&settings).unwrap();
    let mut ui = UiState::default();
    window_config::apply_at_launch(&mut ui, &b, Some(&three()));
    assert_eq!(ui.window.map(|w| w.size), Some([1000.0, 700.0]), "the good record loads and applies at launch");
    let mut other = UiState::default();
    window_config::apply_at_launch(&mut other, &b, Some(&two()));
    assert_eq!(other.window.map(|w| w.size), Some([1000.0, 700.0]), "a set with no record opens with the most recently used one");
}

#[test]
fn a_wake_with_every_display_back_puts_the_windows_where_the_set_had_them() {
    let s = Scratch::new("wake");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    let home = place(900.0, 600.0, 2000.0, 80.0);
    h.app.ui.window = Some(home);
    run_for(&mut h, 1.1);
    let before = std::fs::read(a.join(lcc_catalog::library::SETTINGS_FILE)).unwrap();
    // the machine sleeps; on waking the system has put the window on the built-in display, and the list never differed
    h.app.catalog_windows.woke(h.time);
    h.app.ui.window = Some(place(900.0, 600.0, 100.0, 50.0));
    run_for(&mut h, 0.6);
    assert_eq!(std::fs::read(a.join(lcc_catalog::library::SETTINGS_FILE)).unwrap(), before, "nothing saved while it settles");
    run_for(&mut h, 1.0);
    assert_eq!(h.app.ui.window, Some(home), "the set's own frame is back");
    assert_eq!(h.app.catalog_windows.take_pending().and_then(|p| p.primary), Some(home), "and the host is told to move the window there");
    run_for(&mut h, 2.2);
    assert_eq!(saved(&a).len(), 1, "no record for a wake");
    assert_eq!(saved(&a)[0].1, Some(home));
}

#[test]
fn a_restore_moves_the_window_even_when_the_interface_already_holds_the_place() {
    let s = Scratch::new("force");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    let home = place(900.0, 600.0, 2000.0, 80.0);
    h.app.ui.window = Some(home);
    run_for(&mut h, 1.1);
    // the system moved the window, but the interface has not noticed: its place is still the record's
    h.app.catalog_windows.woke(h.time);
    run_for(&mut h, 1.6);
    assert_eq!(h.app.catalog_windows.take_pending().and_then(|p| p.primary), Some(home), "the move is sent all the same");
}

#[test]
fn unplugging_a_display_leaves_a_window_on_one_that_stays_where_it_is() {
    let s = Scratch::new("stays");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    // the two-display set has been used before, with the window somewhere else
    let elsewhere = place(1000.0, 700.0, 300.0, 200.0);
    h.app.ui.window = Some(place(900.0, 600.0, 100.0, 50.0));
    h.app.catalog_windows.set_displays(two());
    run_for(&mut h, 1.5);
    h.app.ui.window = Some(elsewhere);
    run_for(&mut h, 1.1);
    h.app.catalog_windows.set_displays(three());
    run_for(&mut h, 1.5);
    assert_eq!(h.app.ui.window, Some(elsewhere), "added: the window was on the built-in display of both sets, so it stays");
    // now the window is on the built-in display; the right one goes
    let on_main = place(900.0, 600.0, 120.0, 60.0);
    h.app.ui.window = Some(on_main);
    run_for(&mut h, 1.1);
    let _ = h.app.catalog_windows.take_pending();
    h.app.catalog_windows.set_displays(two());
    run_for(&mut h, 1.6);
    assert_eq!(h.app.ui.window, Some(on_main), "its display stayed: no move to the older frame of the smaller set");
    assert_eq!(h.app.catalog_windows.take_pending().and_then(|p| p.primary), None, "and the host is told nothing");
    run_for(&mut h, 1.1);
    assert_eq!(saved(&a)[0].1, Some(on_main), "the smaller set's record follows the window");
}

#[test]
fn a_display_that_comes_back_does_not_move_a_window_nobody_displaced() {
    let s = Scratch::new("undisturbed");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    let saved_place = place(900.0, 600.0, 2000.0, 80.0);
    h.app.ui.window = Some(saved_place);
    run_for(&mut h, 1.1);
    // the person then makes the window larger on the same display (a zoom, say): the set's record follows after a moment
    let on_right = place(2560.0, 1396.0, 1512.0, 40.0);
    h.app.ui.window = Some(on_right);
    h.app.catalog_windows.set_displays(vec![main_display(), right_display()]);
    run_for(&mut h, 1.6);
    let _ = h.app.catalog_windows.take_pending();
    h.app.catalog_windows.set_displays(three());
    run_for(&mut h, 1.6);
    assert_eq!(h.app.ui.window, Some(on_right), "a display came back; the window was never moved off its own, so it stays");
    assert_eq!(h.app.catalog_windows.take_pending().and_then(|p| p.primary), None, "and the host moves nothing");
}

#[test]
fn a_window_moved_onto_another_display_stays_there_when_a_second_display_goes() {
    let s = Scratch::new("second-removal");
    let a = s.path("a");
    // the built-in display alone has been used before, with the window at `elsewhere`
    let elsewhere = place(1000.0, 700.0, 300.0, 200.0);
    let mut h = app_with(&a, vec![main_display()]);
    h.app.ui.window = Some(elsewhere);
    run_for(&mut h, 1.1);
    // then all three: the window goes to the right display, and the right display goes: it is displaced onto the
    // built-in one
    h.app.catalog_windows.set_displays(three());
    run_for(&mut h, 1.5);
    h.app.ui.window = Some(place(900.0, 600.0, 2000.0, 80.0));
    run_for(&mut h, 1.1);
    h.app.catalog_windows.set_displays(two());
    run_for(&mut h, 2.5);
    let displaced_to = h.app.ui.window.expect("a window");
    assert_ne!(displaced_to, elsewhere);
    let _ = h.app.catalog_windows.take_pending();
    // the left display goes too: the window is on the one that stayed, so it is not sent to the older frame
    h.app.catalog_windows.set_displays(vec![main_display()]);
    run_for(&mut h, 1.6);
    assert_eq!(h.app.ui.window, Some(displaced_to), "a display went and the window is on the one that stayed: no jump to an older frame");
}

#[test]
fn a_window_the_system_moved_off_a_display_that_went_goes_back_when_the_set_is_whole_again() {
    let s = Scratch::new("system-moved");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    let home = place(900.0, 600.0, 2000.0, 80.0);
    h.app.ui.window = Some(home);
    run_for(&mut h, 1.1);
    // the left display goes: the window is on the right one, which stays
    h.app.catalog_windows.set_displays(vec![main_display(), right_display()]);
    run_for(&mut h, 1.6);
    assert_eq!(h.app.ui.window, Some(home));
    // then the right one goes: the system has moved the window onto the built-in display by the time this settles
    h.app.catalog_windows.set_displays(vec![main_display()]);
    h.app.ui.window = Some(place(900.0, 600.0, 100.0, 50.0));
    run_for(&mut h, 1.6);
    // the displays come back one at a time, with the windows left on the built-in display in between
    h.app.catalog_windows.set_displays(vec![main_display(), left_display()]);
    run_for(&mut h, 1.6);
    h.app.catalog_windows.set_displays(three());
    run_for(&mut h, 1.6);
    assert_eq!(h.app.ui.window, Some(home), "the whole set is back: the window returns to its place on the right display");
}

/// The Secondary's full screen is its record's: it ends with its display, and comes back with it.
#[test]
fn the_secondarys_full_screen_goes_and_returns_with_its_display() {
    let s = Scratch::new("second-full");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    let second = place(700.0, 500.0, 2000.0, 80.0);
    h.app.ui.window = Some(place(1300.0, 800.0, 100.0, 50.0));
    h.app.ui.second_display = Some(second);
    h.app.ui.second_window = true;
    h.app.ui.second_full_screen = true;
    run_for(&mut h, 1.1);
    assert_eq!(windows_of(&a).unwrap()[0]["secondary"]["screenMode"], "fullScreen");
    h.app.catalog_windows.set_displays(two());
    run_for(&mut h, 1.6);
    assert!(!h.app.ui.second_full_screen, "a window on a display that is there");
    assert_ne!(h.app.ui.second_display, Some(second));
    h.app.catalog_windows.set_displays(three());
    run_for(&mut h, 1.6);
    assert!(h.app.ui.second_full_screen);
    assert_eq!(h.app.second_host.move_to.or(h.app.ui.second_display), Some(second));
}

/// A Secondary as wide as a display, left where it was when its display went: the system re-arranges the displays
/// that stay, so its old place still overlaps one of them, though it was on the display that went.
#[test]
fn a_window_whose_old_place_overlaps_a_display_that_stayed_still_returns_with_its_display() {
    let s = Scratch::new("overlap-after-rearrange");
    let a = s.path("a");
    let builtin = || display(0.0, 0.0, 1512.0, 982.0, true);
    let left = || display(-1805.0, 982.0, 2560.0, 1440.0, false);
    let right = || display(755.0, 982.0, 2560.0, 1440.0, false);
    // (with the left one gone the system puts the right one at -529)
    let right_moved = || display(-529.0, 982.0, 2560.0, 1440.0, false);
    let mut h = app_with(&a, vec![builtin(), left(), right()]);
    let primary = place(2560.0, 1440.0, 755.0, -1440.0);
    let second = place(2560.0, 1412.0, -1805.0, -1440.0);
    h.app.ui.window = Some(primary);
    h.app.ui.second_display = Some(second);
    h.app.ui.second_window = true;
    run_for(&mut h, 1.1);
    h.app.catalog_windows.set_displays(vec![builtin(), right_moved()]);
    h.app.ui.window = Some(place(2560.0, 1440.0, -529.0, -1440.0));
    run_for(&mut h, 1.6);
    h.app.catalog_windows.set_displays(vec![builtin(), left(), right()]);
    run_for(&mut h, 1.6);
    assert_eq!(h.app.second_host.move_to.or(h.app.ui.second_display), Some(second), "the Secondary goes back to its display");
    assert_eq!(h.app.ui.window, Some(primary), "and the Primary to its");
}

/// Only the Secondary was on the display that went: the system leaves it overlapping a display that stayed, and the
/// Primary, on the built-in display, stays put throughout.
#[test]
fn a_secondary_the_system_moved_returns_while_the_primary_on_the_built_in_display_stays() {
    let s = Scratch::new("secondary-only");
    let a = s.path("a");
    let builtin = || display(0.0, 0.0, 1512.0, 982.0, true);
    let left = || display(-1805.0, 982.0, 2560.0, 1440.0, false);
    let right = || display(755.0, 982.0, 2560.0, 1440.0, false);
    let right_moved = || display(-529.0, 982.0, 2560.0, 1440.0, false);
    let mut h = app_with(&a, vec![builtin(), left(), right()]);
    let primary = place(1300.0, 800.0, 100.0, 50.0);
    let second = place(2560.0, 1412.0, -1805.0, -1440.0);
    h.app.ui.window = Some(primary);
    h.app.ui.second_display = Some(second);
    h.app.ui.second_window = true;
    run_for(&mut h, 1.1);
    // the left display goes: the system puts the Secondary on the right one, which it re-arranges
    h.app.catalog_windows.set_displays(vec![builtin(), right_moved()]);
    let moved = place(2560.0, 1412.0, -529.0, -1440.0);
    h.app.ui.second_display = Some(moved);
    run_for(&mut h, 1.6);
    assert_eq!(h.app.ui.window, Some(primary), "the Primary, on a display that stayed as it was, is not moved");
    h.app.catalog_windows.set_displays(vec![builtin(), left(), right()]);
    run_for(&mut h, 1.6);
    assert_eq!(h.app.second_host.move_to.or(h.app.ui.second_display), Some(second), "the Secondary goes back to its display");
    assert_eq!(h.app.ui.window, Some(primary), "and the Primary is still where it was");
}

#[test]
fn the_exit_save_writes_nothing_while_the_displays_are_changing() {
    let s = Scratch::new("exit");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    h.app.ui.window = Some(place(900.0, 600.0, 2000.0, 80.0));
    run_for(&mut h, 1.1);
    let before = std::fs::read(a.join(lcc_catalog::library::SETTINGS_FILE)).unwrap();
    h.app.catalog_windows.set_displays(vec![main_display()]);
    h.app.ui.window = Some(place(900.0, 600.0, 100.0, 50.0));
    run_for(&mut h, 0.4);
    window_config::flush(&mut h.app);
    assert_eq!(std::fs::read(a.join(lcc_catalog::library::SETTINGS_FILE)).unwrap(), before, "quitting mid-change saves nothing of the moved window");
}

#[test]
fn the_older_single_configuration_applies_to_whatever_set_the_catalog_opens_on() {
    let s = Scratch::new("legacy-launch");
    let a = s.path("a");
    let mut h = app_on(&a);
    let mut settings = lcc_catalog::library::CatalogSettings::load(&a);
    settings.windows = Some(json!({"primary": {"size": [1000.0, 700.0], "position": [20.0, 30.0]}}));
    h.app.session.set_catalog_settings(&settings).unwrap();
    let mut ui = UiState::default();
    window_config::apply_at_launch(&mut ui, &a, Some(&three()));
    assert_eq!(ui.window.map(|w| w.size), Some([1000.0, 700.0]), "the older shape is the first set's configuration");
}

#[test]
fn a_catalog_opened_on_a_set_it_has_not_seen_brings_an_unreachable_window_onto_a_display() {
    let s = Scratch::new("launch-clamp");
    let a = s.path("a");
    let mut h = app_with(&a, three());
    h.app.ui.window = Some(place(900.0, 600.0, 2000.0, 80.0));
    run_for(&mut h, 1.1);
    let mut ui = UiState::default();
    window_config::apply_at_launch(&mut ui, &a, Some(&three()));
    assert_eq!(ui.window, Some(place(900.0, 600.0, 2000.0, 80.0)), "the same displays: as it was");
    let mut ui = UiState::default();
    window_config::apply_at_launch(&mut ui, &a, Some(&[main_display()]));
    let at = ui.window.and_then(|w| w.position).expect("a place");
    assert!(at[0] >= 0.0 && at[0] < 1512.0, "the window was on a display that is gone: it opens on the one that is there, {at:?}");
}

/// Records written before the zoom flag was dropped (the per-set list and the older single shape) still read, with
/// the flag ignored; nothing written carries it.
#[test]
fn an_older_record_with_a_zoom_flag_reads_and_is_written_without_it() {
    let old = json!({"size": [2560, 1335], "zoomed": true, "position": [0, 25], "screenMode": "normal"});
    let record = Record::read(&old, crate::window_place::MIN_SIZE);
    assert_eq!(record.place, Some(place(2560.0, 1335.0, 0.0, 25.0)), "the frame is kept, the flag ignored");
    assert!(!record.to_value().to_string().contains("zoom"), "not written back: {}", record.to_value());

    let mut fields = serde_json::Map::new();
    fields.insert("window".into(), old);
    window_config::ui_json_from_file(&mut fields);
    let ui: UiState = serde_json::from_value(Value::Object(fields)).unwrap();
    assert_eq!(ui.window, Some(place(2560.0, 1335.0, 0.0, 25.0)));
    assert!(file_of(&ui)["window"].get("zoomed").is_none(), "ui.json's window carries no zoom: {}", file_of(&ui)["window"]);
}
