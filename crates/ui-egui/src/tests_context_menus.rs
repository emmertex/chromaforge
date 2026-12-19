//! Right-click menus close: on a click outside them (the next frame), on Esc, and when the photo
//! changes under them. A menu that stays on screen after a click elsewhere, and keeps eating Esc
//! and the shortcuts, cannot be removed by the photographer.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn develop(right: &str) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"view": "detail", "right": right}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    h
}

fn open(h: &Headless) -> bool {
    egui::Popup::is_any_open(&h.view.ctx)
}

fn click(h: &mut Headless, at: egui::Pos2, button: egui::PointerButton) {
    let press = |pressed| egui::Event::PointerButton { pos: at, button, pressed, modifiers: egui::Modifiers::NONE };
    h.events.extend([egui::Event::PointerMoved(at), press(true), press(false)]);
    h.step();
}

/// Pins on the photo whatever the pointer does (by default they show only while it is over the photo).
fn pins_always(h: &mut Headless) {
    let r = h.request("engine.execute", json!({"command": "view.toolOverlay", "params": {"mode": "always"}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
}

/// A point on the photo and one well away from it and from the menu that opens there.
fn spots(h: &Headless) -> (egui::Pos2, egui::Pos2) {
    let img = h.app.image_rect.expect("the photo on screen");
    (img.center(), egui::pos2(6.0, 990.0))
}

/// The three ways out, for the menu `open_it` opens.
fn menu_closes(mut h: Headless, open_it: impl Fn(&mut Headless), what: &str) {
    // a click outside
    open_it(&mut h);
    h.step();
    assert!(open(&h), "{what}: the menu is open");
    let (_, away) = spots(&h);
    click(&mut h, away, egui::PointerButton::Primary);
    h.step();
    assert!(!open(&h), "{what}: a click outside closes the menu");
    // Esc
    open_it(&mut h);
    h.step();
    assert!(open(&h), "{what}: the menu is open for Esc");
    let r = h.request("ui.key", json!({"key": "Escape"}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.step();
    assert!(!open(&h), "{what}: Esc closes the menu");
    // another photo
    open_it(&mut h);
    h.step();
    assert!(open(&h), "{what}: the menu is open for a photo change");
    let before = h.app.session.active();
    h.app.run("library.next", json!({})).unwrap();
    h.step();
    h.step();
    assert_ne!(h.app.session.active(), before, "{what}: the photo changed");
    assert!(!open(&h), "{what}: the menu doesn't outlive its photo");
}

#[test]
fn the_photos_menu_closes_like_any_menu() {
    let h = develop("edit");
    menu_closes(h, |h| click(h, spots(h).0, egui::PointerButton::Secondary), "the photo's menu (Develop)");
}

#[test]
fn the_photos_menu_in_masking_closes_like_any_menu() {
    let mut h = develop("masking");
    let r = h.request("engine.execute", json!({"command": "mask.add", "params": {"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.2}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    menu_closes(h, |h| click(h, spots(h).0, egui::PointerButton::Secondary), "the photo's menu (Masking)");
}

#[test]
fn a_mask_pins_menu_closes_like_any_menu() {
    let mut h = develop("masking");
    let r = h.request("engine.execute", json!({"command": "mask.add", "params": {"kind": "radial", "center": [0.5, 0.5], "rx": 0.2, "ry": 0.2}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    pins_always(&mut h);
    let pin = h.app.widgets.iter().find(|(w, _)| w.starts_with("maskPin:")).map(|(_, r)| r.center()).expect("the mask's pin");
    menu_closes(h, move |h| click(h, pin, egui::PointerButton::Secondary), "the mask pin's menu");
}

#[test]
fn a_spot_pins_menu_closes_like_any_menu() {
    let mut h = develop("remove");
    h.app.ui.spot_pins = true;
    let r = h.request("engine.execute", json!({"command": "spot.add", "params": {"mode": "heal", "points": [[0.5, 0.5]], "size": 0.02}}), T);
    assert_eq!(r["ok"], true, "{r}");
    h.settle(SETTLE);
    pins_always(&mut h);
    let pin = h.app.widgets.iter().find(|(w, _)| w.starts_with("spotPin:")).map(|(_, r)| r.center()).expect("the spot's pin");
    menu_closes(h, move |h| click(h, pin, egui::PointerButton::Secondary), "the spot pin's menu");
}
