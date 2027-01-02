//! The Secondary Display as the main window's palette, with a host that only notes what it is asked.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::panels::second_palette::{Palette, Seen};
use crate::window_place::WindowPlace;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const NONE: [bool; 0] = [];

#[derive(Default)]
struct Host {
    /// The window there is (`None`: not yet).
    seen: Option<Seen>,
    fills: Vec<bool>,
    fails: bool,
    followed: usize,
    shown: bool,
    closed: usize,
}

struct Fake(Arc<Mutex<Host>>);

impl Palette for Fake {
    fn follow(&mut self, title: &str, shown: bool) -> Option<Seen> {
        assert!(title.contains("Secondary Display"), "{title}");
        let mut host = self.0.lock().unwrap();
        host.followed += 1;
        host.shown = shown;
        host.seen
    }

    fn fill(&mut self, on: bool) -> Result<(), String> {
        let mut host = self.0.lock().unwrap();
        host.fills.push(on);
        if host.fails {
            return Err("no".into());
        }
        if let Some(seen) = &mut host.seen {
            seen.filled = on;
        }
        Ok(())
    }

    fn closed(&mut self) {
        self.0.lock().unwrap().closed += 1;
    }

    fn state(&self) -> Value {
        json!({"filled": self.0.lock().unwrap().seen.is_some_and(|s| s.filled)})
    }
}

/// The Secondary Display open and on screen, on the main window's display or another.
fn open(same_display: bool) -> (Headless, Arc<Mutex<Host>>) {
    let host = Arc::new(Mutex::new(Host { seen: Some(Seen { same_display: Some(same_display), filled: false }), ..Default::default() }));
    let services = Services { png: None, second_palette: Some(Box::new(Fake(host.clone()))), ..Default::default() };
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), services), [1600.0, 1000.0], 1.0);
    h.app.ui.second_window = true;
    h.settle(T);
    // (drawn inside the main window here, so its own window's code never says so)
    shown(&mut h);
    h.step();
    (h, host)
}

/// Its window has come on screen.
fn shown(h: &mut Headless) {
    for _ in 0..3 {
        if h.app.second_host.shown || h.app.second_host.shows_now() {
            return;
        }
    }
    panic!("never shown");
}

fn full_screen(h: &mut Headless, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": "second.fullScreen", "params": params}), T);
    h.step();
    r
}

fn fills(host: &Arc<Mutex<Host>>) -> Vec<bool> {
    std::mem::take(&mut host.lock().unwrap().fills)
}

fn messages(h: &Headless) -> usize {
    h.app.ui.toasts_shown().len()
}

#[test]
fn full_screen_fills_another_display_and_gives_the_frame_back() {
    let (mut h, host) = open(false);
    assert_eq!(fills(&host), NONE, "a plain window is left alone");
    assert_eq!(full_screen(&mut h, json!({}))["result"]["fullScreen"], true);
    assert_eq!(fills(&host), [true]);
    let r = h.request("ui.inspect", json!({}), T);
    assert_eq!(r["result"]["hostSecondWindow"]["filled"], true);
    assert_eq!(full_screen(&mut h, json!({}))["result"]["fullScreen"], false);
    assert_eq!(fills(&host), [false]);
    full_screen(&mut h, json!({"on": false}));
    assert_eq!(fills(&host), NONE, "off already");
}

#[test]
fn full_screen_is_refused_on_the_main_windows_display() {
    let (mut h, host) = open(true);
    let r = full_screen(&mut h, json!({}));
    assert_eq!(r["ok"], false, "{r}");
    assert!(!h.app.ui.second_full_screen);
    // asked while it is closed, which display it opens on is only seen later: the refusal comes as a message
    h.app.ui.second_window = false;
    h.step();
    assert_eq!(full_screen(&mut h, json!({}))["ok"], true);
    assert!(h.app.ui.second_window, "it opens");
    assert_eq!(messages(&h), 0);
    shown(&mut h);
    h.step();
    assert!(!h.app.ui.second_full_screen);
    assert_eq!(messages(&h), 1);
    assert_eq!(fills(&host), NONE);
}

#[test]
fn a_saved_full_screen_waits_for_its_window_and_never_covers_the_main_windows_display() {
    let (mut h, host) = open(false);
    host.lock().unwrap().seen = None;
    h.app.ui.second_full_screen = true;
    h.step();
    assert!(h.app.ui.second_full_screen, "no window yet: still wanted");
    host.lock().unwrap().seen = Some(Seen::default());
    h.step();
    assert!(h.app.ui.second_full_screen, "its display is not known yet");
    h.app.screen_modes.hold = true;
    host.lock().unwrap().seen = Some(Seen { same_display: Some(true), filled: false });
    h.step();
    assert!(h.app.ui.second_full_screen, "the main window is still on its way to its own display");
    h.app.screen_modes.hold = false;
    host.lock().unwrap().seen = Some(Seen { same_display: Some(false), filled: false });
    h.step();
    assert_eq!(fills(&host), [true]);
    // hidden with the app, its display can't be told: nothing changes
    host.lock().unwrap().seen = Some(Seen { same_display: None, filled: true });
    h.step();
    assert_eq!(fills(&host), NONE);
    // the main window comes onto its display
    host.lock().unwrap().seen = Some(Seen { same_display: Some(true), filled: true });
    h.step();
    assert_eq!(fills(&host), [false]);
    assert!(!h.app.ui.second_full_screen);
    assert_eq!(messages(&h), 0, "nobody asked for it now");
}

#[test]
fn a_saved_full_screen_fills_its_display_before_the_window_is_shown() {
    let (mut h, host) = open(false);
    h.app.ui.second_window = false;
    h.step();
    h.app.ui.second_window = true;
    h.app.ui.second_full_screen = true;
    h.step();
    assert_eq!(fills(&host), NONE, "no window drawn yet");
    assert!(!h.app.second_host.shows_now(), "its first frame is drawn hidden");
    h.step();
    assert_eq!(fills(&host), [true], "filled while hidden");
    assert!(!h.app.second_host.shows_now(), "this frame still has the old size");
    assert!(h.app.second_host.shows_now());
    h.step();
    assert_eq!(fills(&host), NONE, "once shown it is not resized again");
}

#[test]
fn sent_to_another_place_it_goes_there_as_a_window() {
    let (mut h, host) = open(false);
    full_screen(&mut h, json!({"on": true}));
    assert_eq!(fills(&host), [true]);
    h.app.second_host.move_to = Some(WindowPlace { size: [700.0, 500.0], position: Some([10.0, 20.0]) });
    h.step();
    assert_eq!(fills(&host), [false]);
    assert!(h.app.ui.second_full_screen, "it fills its display again once it is there");
    h.app.second_host.move_to = None;
    h.step();
    assert_eq!(fills(&host), [true]);
}

#[test]
fn a_failed_change_says_so_once() {
    let (mut h, host) = open(false);
    host.lock().unwrap().fails = true;
    full_screen(&mut h, json!({"on": true}));
    h.step();
    assert_eq!(fills(&host), [true], "not tried again each frame");
    assert!(!h.app.ui.second_full_screen);
    assert_eq!(messages(&h), 1);
}

#[test]
fn the_host_is_told_when_it_closes() {
    let (mut h, host) = open(false);
    assert_eq!(host.lock().unwrap().closed, 0);
    h.app.ui.second_window = false;
    let followed = host.lock().unwrap().followed;
    h.step();
    assert!(host.lock().unwrap().closed > 0);
    assert_eq!(host.lock().unwrap().followed, followed);
}

#[test]
fn it_is_off_screen_while_open_catalog_is_up() {
    let (mut h, host) = open(false);
    assert!(host.lock().unwrap().shown);
    let problem = || crate::panels::library_problem::LibraryProblem::new("a", "");
    let mut shown_with = |problem| {
        h.app.library_problem = problem;
        h.step();
        assert!(h.app.ui.second_window, "still open, on screen or not");
        host.lock().unwrap().shown
    };
    assert!(!shown_with(Some(problem())));
    assert!(shown_with(None), "back with the library");
    assert!(!shown_with(Some(problem())));
    let going_on = crate::panels::library_problem::LibraryProblem { dismissed: true, ..problem() };
    assert!(shown_with(Some(going_on)), "Continue Without Saving: the main window is in use");
    // (asked directly: a step ends an opening that has no worker behind it)
    let opening = crate::panels::library_problem::LibraryProblem { opening: true, ..problem() };
    let upgrading = crate::panels::library_problem::LibraryProblem { upgrading: true, ..problem() };
    for on_its_way in [opening, upgrading] {
        assert!(crate::panels::second_palette::beside(&on_its_way), "it doesn't blink while a library opens");
    }
}

#[test]
fn without_such_a_host_there_is_no_full_screen_of_its_own() {
    let mut h = Headless::new(LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() }), [1200.0, 800.0], 1.0);
    h.settle(T);
    assert_eq!(full_screen(&mut h, json!({"on": true}))["ok"], false);
    assert!(!h.app.ui.second_window && !h.app.ui.second_full_screen);
    // one saved on a Mac is kept, and does nothing
    h.app.ui.second_window = true;
    h.app.ui.second_full_screen = true;
    h.step();
    assert!(h.app.ui.second_full_screen);
}

/// Keys go to the main window: Esc there closes the Secondary Display's menu and does nothing else; a click there closes
/// it too, and still acts.
#[test]
fn a_menu_on_the_secondary_display_closes_from_the_main_window() {
    let key = |key, pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE };
    let press = egui::Event::PointerButton {
        pos: egui::pos2(5.0, 5.0),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    };
    let sent = |h: &mut Headless, event: &egui::Event| {
        let mut raw = egui::RawInput { events: vec![event.clone()], ..Default::default() };
        crate::panels::second_palette::filter(&mut h.app, &mut raw);
        raw.events.len()
    };
    let (mut h, _host) = open(false);
    assert_eq!(sent(&mut h, &key(egui::Key::Escape, true)), 1, "no menu: Esc is the main window's");
    for (event, left) in [(key(egui::Key::Escape, true), 0), (press, 1)] {
        let r = h.request("ui.clickWidget", json!({"id": "view:secondWindow", "button": "right"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.settle(T);
        assert!(egui::Popup::is_any_open(&h.view.ctx), "the menu is open");
        assert_eq!(sent(&mut h, &key(egui::Key::A, true)), 1, "another key is not for the menu");
        h.step();
        assert!(egui::Popup::is_any_open(&h.view.ctx));
        assert_eq!(sent(&mut h, &event), left);
        h.step();
        assert!(!egui::Popup::is_any_open(&h.view.ctx), "{event:?} closes it");
    }
}

/// Window ▸ Secondary Display as the menu bar has it: (command, label, key).
fn submenu(app: &LccApp) -> Vec<(String, String, Option<String>)> {
    use crate::menubar::MenuNode;
    let bar = crate::menubar::menu_bar(app);
    let window = &bar.iter().find(|(title, _)| title == "Window").expect("a Window menu").1;
    let rows = window.iter().find_map(|n| match n {
        MenuNode::Submenu { label, children } if label == "Secondary Display" => Some(children),
        _ => None,
    });
    let row = |n: &MenuNode| match n {
        MenuNode::Item { id, label, shortcut, .. } => Some((id.clone(), label.clone(), shortcut.clone())),
        _ => None,
    };
    rows.expect("a Secondary Display submenu").iter().filter_map(row).collect()
}

/// As Lightroom Classic names them where the Secondary Display is a palette; elsewhere the menu is as it was before.
#[test]
fn its_menu_has_lightroom_classics_names_where_it_is_a_palette() {
    let names = |app: &LccApp| submenu(app).into_iter().map(|(_, label, _)| label).collect::<Vec<_>>();
    let (h, _host) = open(false);
    let palette = ["Show", "Full Screen", "Grid", "Loupe – Normal", "Loupe – Live", "Loupe – Locked", "Compare", "Survey", "Slideshow"];
    assert_eq!(names(&h.app), [&palette[..], &["Filmstrip"]].concat());
    let plain = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let before = [
        "Show Secondary Display",
        "Secondary Grid",
        "Secondary Loupe",
        "Secondary Loupe – Live",
        "Secondary Loupe – Locked",
        "Secondary Compare",
        "Secondary Survey",
        "Secondary Slideshow",
        "Secondary Filmstrip",
    ];
    assert_eq!(names(&plain), before);
    // (a script's list of commands: there, but not to be had)
    assert!(crate::menus::ui_enabled(&h.app, "second.fullScreen") && !crate::menus::ui_enabled(&plain, "second.fullScreen"));
}

/// Each key of the submenu does its own command and nothing else, in either key set: no other command, fixed key or
/// module's key is on it.
#[test]
fn each_of_its_keys_is_its_own_in_both_key_sets() {
    use crate::shortcuts::{ALIASES, KeymapSet, bindable, classic_extra_keys, default_in, module_keys_of, parse, same_key};
    let (h, _host) = open(false);
    let ids: Vec<String> = submenu(&h.app).into_iter().map(|(id, ..)| id).collect();
    let key = |sc: &str| parse(sc).map(same_key);
    for set in [KeymapSet::Classic, KeymapSet::Alternative] {
        let of = |id: &str| bindable().iter().find(|b| b.id == id).and_then(|b| default_in(set, b));
        assert_eq!(of("view.secondWindow"), Some("Cmd+F11"));
        assert_eq!(of("second.fullScreen"), cfg!(target_os = "macos").then_some("Cmd+Shift+F11"), "only macOS has it");
        if set == KeymapSet::Classic {
            let own = ["second.grid", "second.loupe", "second.compare", "second.survey"].map(of);
            assert_eq!(own, [Some("Shift+G"), Some("Shift+E"), Some("Shift+C"), Some("Shift+N")]);
        }
        for id in &ids {
            let Some(sc) = of(id) else { continue };
            let k = key(sc);
            assert!(k.is_some(), "{sc} parses");
            let mut others: Vec<&str> = bindable().iter().filter(|b| b.id != id && default_in(set, b).and_then(key) == k).map(|b| b.id).collect();
            if id == "second.fullScreen" {
                // (the older ones take theirs from a fixed key on purpose: Shift+E in the Classic set)
                others.extend(ALIASES.iter().filter(|(sc, ..)| key(sc) == k).map(|(_, id, _)| *id));
            }
            if set == KeymapSet::Classic {
                let modules = crate::module::ModuleId::ALL.iter().flat_map(|m| module_keys_of(*m));
                others.extend(modules.chain(classic_extra_keys()).filter(|(sc, ..)| key(sc) == k).map(|(_, id, _)| *id));
            }
            assert_eq!(others, Vec::<&str>::new(), "{set:?}: {sc} is also {id}'s");
        }
    }
}

/// The full screen's key, from the main window: on another display it fills it, and a refusal is said (macOS).
#[test]
fn its_full_screen_key_works_in_both_key_sets_and_says_a_refusal() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let press = |h: &mut Headless| {
        h.request("ui.key", json!({"key": "F11", "cmd": true, "shift": true}), T);
        h.step();
    };
    for set in ["classic", "alternative"] {
        let (mut h, host) = open(false);
        assert_eq!(h.request("engine.execute", json!({"command": "app.keymapSet", "params": {"set": set}}), T)["ok"], true);
        press(&mut h);
        assert_eq!(host.lock().unwrap().fills, [true], "{set}");
        press(&mut h);
        assert_eq!(host.lock().unwrap().fills, [true, false], "{set}: again, and it is a window");
    }
    let (mut h, host) = open(true);
    press(&mut h);
    assert_eq!(host.lock().unwrap().fills, NONE);
    assert!(h.app.ui.toasts_shown().iter().any(|t| t.text.contains("another display")), "it says why not");
}
