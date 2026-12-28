//! The automatic monitor profile follows the window to another screen, once the window rests there.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lcc_codecs::{NamedSpace, icc::write_named};

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const SETTLE: Duration = Duration::from_secs(120);

/// A pretend desktop: the screen showing the window, and how often a screen's profile was read.
#[derive(Clone)]
struct Desk {
    screen: Rc<Cell<u64>>,
    reads: Rc<Cell<usize>>,
}

/// Screen 1 has a Display P3 profile, screen 2 an Adobe RGB one, any other none.
fn icc(screen: u64) -> Option<Vec<u8>> {
    match screen {
        1 => Some(write_named(NamedSpace::DisplayP3)),
        2 => Some(write_named(NamedSpace::AdobeRgb)),
        _ => None,
    }
}

fn id(space: NamedSpace) -> u64 {
    lcc_engine::display::Display::from_bytes("", &write_named(space)).unwrap().id()
}

fn desk() -> (Headless, Desk) {
    let desk = Desk { screen: Rc::new(Cell::new(1)), reads: Rc::new(Cell::new(0)) };
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    app.ui.view = ViewMode::PhotoGrid;
    let (screen, reads) = (desk.screen.clone(), desk.reads.clone());
    app.services.screen_profile = Some(Box::new(move || {
        reads.set(reads.get() + 1);
        icc(screen.get())
    }));
    let screen = desk.screen.clone();
    app.services.screen_monitor = Some(Box::new(move || Some(screen.get())));
    let mut h = Headless::new(app, [1000.0, 700.0], 1.0);
    h.window_position = Some(egui::pos2(100.0, 100.0));
    assert!(h.settle(SETTLE));
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::DisplayP3)), "the first screen's, at once");
    (h, desk)
}

/// The waits the app asks for before its next frame, from here on.
fn repaints(h: &Headless) -> Arc<Mutex<Vec<f64>>> {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let into = asked.clone();
    h.view.ctx.set_request_repaint_callback(move |info| into.lock().unwrap().push(info.delay.as_secs_f64()));
    asked
}

#[test]
fn a_dragged_window_switches_only_once_it_rests() {
    let (mut h, desk) = desk();
    desk.screen.set(2);
    let reads = desk.reads.get();
    // dragged about on the other screen for a second
    for i in 0..60 {
        h.window_position = Some(egui::pos2(2000.0 + i as f32 * 5.0, 100.0));
        h.step();
        assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::DisplayP3)), "frame {i}");
    }
    assert_eq!(desk.reads.get(), reads, "no profile is read while the window moves");
    let let_go = h.time();
    assert!(h.step_until(SETTLE, |h| h.app.renderer.display_id() == Some(id(NamedSpace::AdobeRgb))));
    let took = h.time() - let_go;
    assert!((0.25..0.5).contains(&took), "{took} s after letting go");
}

#[test]
fn a_window_let_go_switches_with_no_further_input() {
    let (mut h, desk) = desk();
    desk.screen.set(2);
    h.window_position = Some(egui::pos2(2000.0, 100.0));
    let asked = repaints(&h);
    h.step();
    let wake = asked.lock().unwrap().iter().any(|d| (0.25..0.4).contains(d));
    assert!(wake, "a redraw is asked for: {:?}", asked.lock().unwrap());
    assert!(h.step_until(SETTLE, |h| h.app.renderer.display_id() == Some(id(NamedSpace::AdobeRgb))));
    assert!(h.settle(SETTLE));
    // at rest, nothing wakes the app for the monitor
    let asked = repaints(&h);
    for _ in 0..30 {
        h.step();
    }
    let woken = asked.lock().unwrap().iter().any(|d| *d < 1.0);
    assert!(!woken, "an idle app is left alone: {:?}", asked.lock().unwrap());
}

#[test]
fn a_minimised_window_keeps_its_profile_and_a_screen_without_one_is_srgb() {
    let (mut h, desk) = desk();
    h.window_minimized = true;
    desk.screen.set(2);
    for _ in 0..90 {
        h.step();
    }
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::DisplayP3)));
    h.window_minimized = false;
    desk.screen.set(3);
    assert!(h.step_until(SETTLE, |h| h.app.renderer.display_id().is_none()));
}

#[test]
fn a_chosen_profile_is_never_replaced() {
    let dir = lcc_testkit::TempDir::new("follow-window-chosen");
    std::fs::create_dir_all(&dir).unwrap();
    let chosen = dir.join("prophoto.icc");
    std::fs::write(&chosen, write_named(NamedSpace::ProPhoto)).unwrap();
    let (mut h, desk) = desk();
    h.app.ui.settings.display_profile = chosen.to_string_lossy().to_string();
    h.step();
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::ProPhoto)));
    let reads = desk.reads.get();
    // the window moves to the other screen and rests
    desk.screen.set(2);
    h.window_position = Some(egui::pos2(2000.0, 100.0));
    for _ in 0..120 {
        h.step();
    }
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::ProPhoto)));
    assert_eq!(desk.reads.get(), reads, "the screen's profile isn't even read");
    // the second guard: asked to apply it, the app still keeps the chosen one
    h.app.apply_screen_profile();
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::ProPhoto)));
    assert_eq!(desk.reads.get(), reads);
    // none chosen again: the screen the window is on, at once
    h.app.ui.settings.display_profile.clear();
    h.step();
    assert_eq!(h.app.renderer.display_id(), Some(id(NamedSpace::AdobeRgb)));
}
