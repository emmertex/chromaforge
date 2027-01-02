use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::menubar::{MenuNode, menu_bar};
use crate::module::ScreenMode;
use crate::screen_modes::{Plan, WindowModes};
use crate::state::{BeforeAfter, InfoOverlay, ViewMode};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

/// What a host was asked for, and what it answers.
#[derive(Default)]
struct Host {
    asked: Vec<Plan>,
    answer: Option<Result<bool, String>>,
    /// Something is left to finish, and how often the host was asked to.
    due: bool,
    settled: usize,
}

struct Fake(Arc<Mutex<Host>>);

impl WindowModes for Fake {
    fn apply(&mut self, plan: Plan) -> Result<bool, String> {
        let mut host = self.0.lock().unwrap();
        host.asked.push(plan);
        host.answer.clone().unwrap_or(Ok(true))
    }

    fn settle(&mut self) -> bool {
        let mut host = self.0.lock().unwrap();
        host.settled += 1;
        host.due
    }

    fn state(&self) -> Value {
        json!({"plans": self.0.lock().unwrap().asked.len()})
    }
}

fn demo() -> (Headless, Arc<Mutex<Host>>) {
    let host = Arc::new(Mutex::new(Host::default()));
    let services = Services { png: None, window_modes: Some(Box::new(Fake(host.clone()))), ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1200.0, 800.0], 1.0);
    h.settle(T);
    (h, host)
}

fn plain() -> Headless {
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(T);
    h
}

fn run(h: &mut Headless, id: &str, params: Value) {
    let r = h.request("engine.execute", json!({"command": id, "params": params}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    h.step();
    h.step();
}

fn taken(host: &Arc<Mutex<Host>>) -> Vec<Plan> {
    std::mem::take(&mut host.lock().unwrap().asked)
}

fn screen_mode_menu(app: &LccApp) -> Vec<(String, Option<bool>)> {
    let bar = menu_bar(app);
    let window = bar.iter().find(|(t, _)| t == "Window").map(|(_, n)| n.clone()).unwrap_or_default();
    let modes = window.into_iter().find_map(|n| match n {
        MenuNode::Submenu { label, children } if label == "Screen Mode" => Some(children),
        _ => None,
    });
    modes
        .unwrap_or_default()
        .into_iter()
        .map(|n| match n {
            MenuNode::Item { id, checked, .. } => (id, checked),
            _ => ("---".into(), None),
        })
        .collect()
}

#[test]
fn each_mode_is_applied_in_place_once_and_never_as_the_systems_full_screen() {
    let (mut h, host) = demo();
    assert_eq!(taken(&host), [], "a normal window is left alone");
    for (id, plan, mode) in [
        ("view.screenModeMenubar", Plan::FullWithMenubar, ScreenMode::FullScreenMenu),
        ("view.screenModeFull", Plan::Full, ScreenMode::FullScreen),
        ("view.screenModePrevious", Plan::FullWithMenubar, ScreenMode::FullScreenMenu),
        ("view.screenMode", Plan::Full, ScreenMode::FullScreen),
        ("view.screenModeNormal", Plan::Normal, ScreenMode::Normal),
    ] {
        run(&mut h, id, json!({}));
        assert_eq!(taken(&host), [plan], "{id}");
        assert_eq!(h.app.ui.screen_mode, mode, "{id}");
        assert!(!h.app.window_is_fullscreen, "{id} asks for no system full screen");
        assert_eq!(crate::screen_modes::covers(&h.app), plan != Plan::Normal, "{id}: whether the frame is one to remember");
    }
    run(&mut h, "view.screenMode", json!({"mode": "fullScreenHidePanels"}));
    assert_eq!(taken(&host), [Plan::Full], "a mode saved by an earlier version covers the display as Full Screen does");
}

#[test]
fn the_preview_covers_the_window_and_gives_back_the_mode_beneath() {
    let (mut h, host) = demo();
    run(&mut h, "view.fullScreenPreview", json!({}));
    run(&mut h, "view.fullScreenPreview", json!({}));
    assert_eq!(taken(&host), [Plan::Preview, Plan::Normal]);
    run(&mut h, "view.screenModeFull", json!({}));
    run(&mut h, "view.fullScreenPreview", json!({}));
    h.request("ui.key", json!({"key": "escape"}), T);
    h.step();
    assert_eq!(taken(&host), [Plan::Full, Plan::PreviewOverFull, Plan::Full]);
    // a mode chosen over the preview ends it
    run(&mut h, "view.fullScreenPreview", json!({}));
    run(&mut h, "view.screenModeNormal", json!({}));
    assert!(!h.app.ui.fullscreen);
    assert_eq!(taken(&host), [Plan::PreviewOverFull, Plan::Normal]);
}

#[test]
fn a_failed_change_says_so_and_the_interface_goes_back_to_what_the_window_shows() {
    let (mut h, host) = demo();
    run(&mut h, "view.screenModeMenubar", json!({}));
    host.lock().unwrap().answer = Some(Err("no display".into()));
    taken(&host);
    run(&mut h, "view.screenModeFull", json!({}));
    assert_eq!(h.app.ui.screen_mode, ScreenMode::FullScreenMenu);
    assert!(h.app.ui.toast().is_some_and(|t| t.kind == crate::ToastKind::Error && t.text.contains("no display")), "{:?}", h.app.ui.toast());
    run(&mut h, "view.fullScreenPreview", json!({}));
    assert!(!h.app.ui.fullscreen, "no preview in a window that didn't change");
    assert_eq!(taken(&host).len(), 2, "asked once for each, not every frame");
}

#[test]
fn a_window_that_never_gets_ready_is_given_up_with_an_error() {
    let (mut h, host) = demo();
    host.lock().unwrap().answer = Some(Ok(false));
    run(&mut h, "view.screenModeFull", json!({}));
    assert_eq!(h.app.ui.screen_mode, ScreenMode::FullScreen, "still waiting");
    host.lock().unwrap().answer = None;
    h.step();
    assert_eq!(h.app.screen_modes_applied(), Plan::Full, "applied once the window is ready");
    host.lock().unwrap().answer = Some(Ok(false));
    run(&mut h, "view.screenModeNormal", json!({}));
    h.time += 6.0;
    h.step();
    h.step();
    assert_eq!(h.app.ui.screen_mode, ScreenMode::FullScreen, "back to what the window shows");
    assert!(h.app.ui.toast().is_some_and(|t| t.kind == crate::ToastKind::Error));
}

#[test]
fn a_host_is_asked_to_finish_a_change_also_in_the_systems_full_screen() {
    let (mut h, host) = demo();
    host.lock().unwrap().due = true;
    for native in [false, true] {
        h.app.window_is_fullscreen = native;
        let before = host.lock().unwrap().settled;
        h.step();
        assert!(host.lock().unwrap().settled > before, "system full screen: {native}");
    }
}

#[test]
fn each_wait_for_the_window_has_its_own_time() {
    let (mut h, host) = demo();
    host.lock().unwrap().answer = Some(Ok(false));
    run(&mut h, "view.screenModeFull", json!({}));
    run(&mut h, "view.screenModeNormal", json!({}));
    h.time += 60.0;
    h.step();
    run(&mut h, "view.screenModeFull", json!({}));
    assert_eq!(h.app.ui.screen_mode, ScreenMode::FullScreen, "still waiting, not given up for the wait before");
}

#[test]
fn enter_full_screen_stays_the_systems_and_a_mode_leaves_it_first() {
    let (mut h, host) = demo();
    run(&mut h, "view.screenModeFull", json!({}));
    taken(&host);
    h.request("ui.key", json!({"key": "F11"}), T);
    h.step();
    h.step();
    assert!(h.app.window_is_fullscreen);
    assert_eq!(taken(&host), [Plan::Normal], "the system's full screen starts from a plain window");
    assert_eq!(h.app.ui.screen_mode, ScreenMode::Normal);
    // the preview covers that window as it is, and gives it back
    run(&mut h, "view.fullScreenPreview", json!({}));
    run(&mut h, "view.fullScreenPreview", json!({}));
    assert!(h.app.window_is_fullscreen);
    assert_eq!(taken(&host), []);
    run(&mut h, "view.screenModeMenubar", json!({}));
    assert!(!h.app.window_is_fullscreen);
    assert_eq!(taken(&host), [], "not while the window is still on its way out");
    h.time += 1.5;
    h.step();
    h.step();
    assert_eq!(taken(&host), [Plan::FullWithMenubar]);
    // the last one asked for counts, also over an Enter Full Screen still on its way
    run(&mut h, "view.screenModeNormal", json!({}));
    taken(&host);
    run(&mut h, "view.enterFullScreen", json!({"on": true}));
    run(&mut h, "view.enterFullScreen", json!({"on": false}));
    run(&mut h, "view.enterFullScreen", json!({"on": true}));
    run(&mut h, "view.screenModeFull", json!({}));
    h.time += 1.5;
    h.step();
    h.step();
    assert!(!h.app.window_is_fullscreen);
    assert_eq!(taken(&host), [Plan::Full]);
    // Normal means a window
    run(&mut h, "view.enterFullScreen", json!({"on": true}));
    run(&mut h, "view.screenModeNormal", json!({}));
    assert!(!h.app.window_is_fullscreen);
}

#[test]
fn a_saved_mode_waits_until_the_host_has_placed_its_window() {
    let (mut h, host) = demo();
    h.app.screen_modes.hold = true;
    h.app.ui.screen_mode = ScreenMode::FullScreenHidePanels;
    h.step();
    assert_eq!(taken(&host), []);
    h.app.screen_modes.hold = false;
    h.step();
    assert_eq!(taken(&host), [Plan::Full]);
}

#[test]
fn a_window_covering_its_display_is_fitted_again_when_the_displays_change() {
    use crate::display_set::Display;
    let display = |w: f64| Display { frame: [0.0, 0.0, w, 900.0], ..Default::default() };
    let (mut h, host) = demo();
    h.app.catalog_windows.set_displays(vec![display(1440.0)]);
    h.step();
    run(&mut h, "view.screenModeFull", json!({}));
    assert_eq!(taken(&host), [Plan::Full]);
    h.app.catalog_windows.set_displays(vec![display(1920.0)]);
    h.step();
    h.step();
    assert_eq!(taken(&host), [Plan::Full], "once");
    // "not now" leaves the window to be fitted later
    host.lock().unwrap().answer = Some(Ok(false));
    h.app.catalog_windows.set_displays(vec![display(1280.0)]);
    for _ in 0..3 {
        h.step();
        assert_eq!(taken(&host).last(), Some(&Plan::Full), "asked again however long it takes");
        assert_eq!(h.app.ui.screen_mode, ScreenMode::FullScreen);
        assert!(h.app.ui.toasts_shown().is_empty(), "nobody asked for it, so no message");
        h.time += 60.0;
    }
    // a mode chosen meanwhile is given up, and the fit stays due
    run(&mut h, "view.fullScreenPreview", json!({}));
    h.time += 60.0;
    h.step();
    assert!(!h.app.ui.fullscreen, "given up");
    h.step();
    taken(&host);
    host.lock().unwrap().answer = None;
    h.step();
    h.step();
    assert_eq!(taken(&host), [Plan::Full], "fitted once the window can be changed");
    run(&mut h, "view.screenModeNormal", json!({}));
    taken(&host);
    h.app.catalog_windows.set_displays(vec![display(1440.0)]);
    h.step();
    assert_eq!(taken(&host), [], "a plain window is left alone");
}

#[test]
fn the_menu_offers_each_mode_only_where_the_window_changes_in_place() {
    let (mut h, _) = demo();
    run(&mut h, "view.screenModeMenubar", json!({}));
    let item = |id: &str, on: Option<bool>| (id.to_string(), on);
    assert_eq!(
        screen_mode_menu(&h.app),
        [
            item("view.fullScreenPreview", Some(false)),
            item("view.enterFullScreen", Some(false)),
            item("---", None),
            item("view.screenMode", None),
            item("view.screenModePrevious", None),
            item("view.screenModeNormal", Some(false)),
            item("view.screenModeMenubar", Some(true)),
            item("view.screenModeFull", Some(false)),
        ]
    );
    let ids: Vec<String> = screen_mode_menu(&plain().app).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["view.fullScreenPreview", "view.enterFullScreen", "---", "view.screenMode", "view.screenModeNormal"]);
}

#[test]
fn a_host_without_modes_in_place_uses_the_systems_full_screen_as_before() {
    let mut h = plain();
    run(&mut h, "view.screenModeFull", json!({}));
    assert!(h.app.window_is_fullscreen);
    assert!(!crate::screen_modes::covers(&h.app));
    run(&mut h, "view.screenModeNormal", json!({}));
    assert!(!h.app.window_is_fullscreen);
}

/// Everything that can lie over a photo in the loupe is on, a task runs and messages come: the preview paints none of it.
#[test]
fn the_preview_is_the_photo_alone_with_only_errors_over_it() {
    let mut h = plain();
    let id = h.app.session.visible_cloned()[0];
    run(&mut h, "library.select", json!({"ids": [id.0]}));
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.info_overlay = InfoOverlay::Exposure;
    h.app.ui.shot_info = true;
    h.app.ui.face_boxes = true;
    h.app.ui.settings.focus_point = true;
    h.app.ui.before_after = BeforeAfter::SideBySide;
    let task = h.app.session.activity.start("export", "Exporting", lcc_engine::activity::Cancel::Yes);
    std::thread::sleep(Duration::from_millis(600));
    h.step();
    assert!(h.painted_text().iter().any(|t| t == "Before"), "the loupe has its labels");
    for w in ["canvas:infoOverlay", "loupe:shotInfo"] {
        assert!(h.app.widgets.iter().any(|(id, _)| id == w), "the loupe has {w}");
    }
    h.request("ui.set", json!({"fullscreen": true}), T);
    for mode in [BeforeAfter::SideBySide, BeforeAfter::Split, BeforeAfter::Original, BeforeAfter::Off] {
        h.app.ui.before_after = mode;
        let ctx = h.view.ctx.clone();
        h.app.toast(&ctx, "Rated");
        h.step();
        h.step();
        assert_eq!(h.painted_text(), Vec::<String>::new(), "{mode:?}");
        let over = |w: &str| {
            ["loupe:", "activity:", "toast:", "face", "canvas:info", "canvas:focus", "canvas:before", "region:"].iter().any(|p| w.starts_with(p))
        };
        let drawn: Vec<&String> = h.app.widgets.iter().map(|(w, _)| w).filter(|w| over(w)).collect();
        assert!(drawn.is_empty(), "{mode:?}: {drawn:?}");
    }
    let ctx = h.view.ctx.clone();
    h.app.toast_error(&ctx, "The disk is full");
    h.step();
    h.step();
    assert_eq!(h.painted_text(), ["The disk is full"], "what went wrong still shows");
    drop(task);
}

#[test]
fn a_picker_draws_and_picks_nothing_in_the_preview() {
    let mut h = plain();
    let id = h.app.session.visible_cloned()[0];
    run(&mut h, "library.select", json!({"ids": [id.0]}));
    h.app.ui.view = ViewMode::Detail;
    h.app.ui.tool = "wbPicker".into();
    h.settle(T);
    let hover = |h: &mut Headless| {
        for x in [0.4, 0.41] {
            let r = h.request("ui.pointer", json!({"events": [{"kind": "move", "x": x, "y": 0.4}]}), T);
            assert_eq!(r["ok"], true, "{r}");
            h.step();
        }
    };
    hover(&mut h);
    assert!(h.app.wb_hover.take().is_some(), "the loupe's picker reads the photo under the pointer");
    h.request("ui.set", json!({"fullscreen": true}), T);
    h.app.ui.tool = "wbPicker".into();
    h.settle(T);
    h.app.wb_hover = None;
    hover(&mut h);
    assert!(h.app.wb_hover.is_none());
}

#[test]
fn a_message_with_a_button_waits_for_the_end_of_the_preview() {
    let mut h = plain();
    h.request("ui.set", json!({"fullscreen": true}), T);
    h.app.ui.toast_action = Some(crate::state::ToastAction {
        text: "It needs a model. Download it?".into(),
        button: "Download".into(),
        command: "view.back".into(),
        params: json!({}),
        until: h.time + 1.0,
        users_go_back: false,
    });
    h.step();
    h.time += 60.0;
    h.step();
    assert_eq!(h.painted_text(), Vec::<String>::new());
    run(&mut h, "view.fullScreenPreview", json!({}));
    assert!(h.painted_text().iter().any(|t| t.contains("Download it?")), "{:?}", h.painted_text());
}

#[test]
fn a_script_can_read_the_window_the_host_reports() {
    let (mut h, _) = demo();
    let r = h.request("ui.inspect", json!({}), T);
    assert_eq!(r["result"]["hostWindow"]["plans"], 0, "{}", r["result"]["hostWindow"]);
}
