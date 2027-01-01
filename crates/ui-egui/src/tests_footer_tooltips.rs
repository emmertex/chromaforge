//! The footer toolbar's tooltips name the key their command has in the user's keymap right now.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::shortcuts::{KeymapSet, assign, shortcut_of};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

/// (view that shows the button, icon id, tooltip name, command) for every footer button.
const BUTTONS: &[(&str, &str, &str, &str)] = &[
    ("library", "photoGrid", "Photo Grid", "view.photoGrid"),
    ("library", "squareGrid", "Square Grid", "view.squareGrid"),
    ("library", "detail", "Detail", "view.detail"),
    ("library", "compare", "Compare", "view.compare"),
    ("library", "survey", "Survey", "view.survey"),
    ("library", "people", "People", "view.people"),
    ("library", "painter", "Painter", "tool.painter"),
    ("library", "slideshowPlay", "Impromptu Slideshow", "view.slideshow"),
    ("library", "navNext", "Next Photo", "library.next"),
    ("library", "navPrevious", "Previous Photo", "library.previous"),
    ("library", "rotateRight", "Rotate Right", "photo.rotateRight"),
    ("library", "rotateLeft", "Rotate Left", "photo.rotateLeft"),
    ("detail", "beforeAfter", "Before/After", "view.beforeAfter"),
    ("detail", "faceBoxes", "Face boxes", "view.faceBoxes"),
    ("detail", "filmstrip", "Filmstrip", "panel.bottom"),
    ("survey", "autoAdvance", "Auto Advance after rating or flagging", "view.autoAdvance"),
];

fn app() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1400.0, 900.0], 1.0);
    settle(&mut h, "start");
    h
}

/// A view that never goes quiet is a failure, not a long wait that the test then passes (Survey and the filmstrip
/// once replaced each other's thumbnail request every frame, and this file sat out two timeouts in silence).
fn settle(h: &mut Headless, what: &str) {
    assert!(h.settle(SETTLE), "{what}: never went quiet: {:?}", h.app.renderer.pending_slots());
}

fn show(h: &mut Headless, view: &str) {
    let r = h.request("ui.set", json!({"view": if view == "library" { "photoGrid" } else { view }}), T);
    assert_eq!(r["ok"], true, "{r}");
    settle(h, view);
    h.step();
}

fn tooltip_shown(h: &Headless) -> bool {
    h.view.ctx.memory(|m| m.areas().visible_layer_ids().into_iter().any(|l| l.order == egui::Order::Tooltip))
}

/// The tooltip text the button shows once the pointer rests on it (the line starting with `name`).
fn tooltip_of(h: &mut Headless, id: &str, name: &str) -> String {
    let r = h.request("ui.move", json!({"x": 2.0, "y": 890.0}), T);
    assert_eq!(r["ok"], true, "{r}");
    for _ in 0..4 {
        h.step();
    }
    let r = h.request("ui.hoverWidget", json!({"id": format!("icon:{id}")}), T);
    assert_eq!(r["ok"], true, "{id}: {r}");
    // egui's tooltip delay runs in the app's own time: count frames, not seconds
    assert!(
        (0..150).any(|_| {
            h.step();
            tooltip_shown(h)
        }),
        "{id}: no tooltip appeared on hover"
    );
    h.step();
    h.step();
    let all = h.painted_text();
    all.iter().find(|t| t.starts_with(name) && !t.contains('\n')).cloned().unwrap_or_else(|| {
        panic!(
            "{id}: no tooltip text starting {name:?}; painted: {:?}",
            all.iter().filter(|t| t.contains(name) || t.contains("(")).collect::<Vec<_>>()
        )
    })
}

fn expected(h: &Headless, name: &str, command: &str) -> String {
    let mac = h.view.ctx.os() == egui::os::OperatingSystem::Mac;
    match shortcut_of(&h.app.ui.settings.keymap, command) {
        Some(sc) => format!("{name} ({})", crate::menubar::shortcut_text(sc, mac)),
        None => name.to_string(),
    }
}

fn check_all(h: &mut Headless, what: &str) {
    for view in ["library", "detail", "survey"] {
        show(h, view);
        for &(_, id, name, command) in BUTTONS.iter().filter(|b| b.0 == view) {
            let want = expected(h, name, command);
            let got = tooltip_of(h, id, name);
            assert_eq!(got, want, "{what}: the {id} tooltip follows the keymap for {command}");
        }
    }
}

/// Every footer tooltip is its name and the key the command has now, under both keymap sets; the old typed
/// `Filmstrip (/)` is gone, and a command with no key shows none.
#[test]
fn every_footer_tooltip_shows_the_key_its_command_has_in_each_keymap_set() {
    let mut h = app();
    let mut compare = vec![];
    for set in [KeymapSet::Classic, KeymapSet::Alternative] {
        h.app.ui.settings.keymap_set = set;
        h.step();
        check_all(&mut h, &format!("{set:?}"));
        show(&mut h, "library");
        compare.push(tooltip_of(&mut h, "compare", "Compare"));
        show(&mut h, "detail");
        assert_eq!(tooltip_of(&mut h, "filmstrip", "Filmstrip"), "Filmstrip (F6)", "{set:?}: the filmstrip key is F6, not /");
    }
    // Compare is C in Classic and Shift+C in the Alternative set: the tooltip really follows the set
    assert_ne!(compare[0], compare[1], "{compare:?}");
}

/// `view.filmstrip`, the older id, flips the same switch as `panel.bottom`.
#[test]
fn the_older_filmstrip_command_is_an_alias_of_panel_bottom() {
    let mut h = app();
    let before = h.app.ui.filmstrip;
    h.app.run("view.filmstrip", json!({})).unwrap();
    assert_eq!(h.app.ui.filmstrip, !before);
    h.app.run("panel.bottom", json!({})).unwrap();
    assert_eq!(h.app.ui.filmstrip, before);
    for _ in 0..2 {
        h.app.run("view.filmstrip", json!({"show": true})).unwrap();
        assert!(h.app.ui.filmstrip, "the parameters pass through: showing twice leaves it shown");
    }
}

/// Rebinding or unbinding a command in the keymap changes its tooltip at once; resetting brings the default back.
#[test]
fn rebinding_a_footer_command_changes_its_tooltip_and_resetting_restores_it() {
    let mut h = app();
    show(&mut h, "detail");
    assert_eq!(tooltip_of(&mut h, "filmstrip", "Filmstrip"), "Filmstrip (F6)");

    h.app.run("app.setShortcut", json!({"id": "panel.bottom", "shortcut": "Shift+F"})).unwrap();
    h.step();
    let rebound = tooltip_of(&mut h, "filmstrip", "Filmstrip");
    assert_eq!(rebound, expected(&h, "Filmstrip", "panel.bottom"));
    assert!(!rebound.contains("F6"), "the old key is gone: {rebound}");

    assign(&mut h.app.ui.settings.keymap, "panel.bottom", None).unwrap();
    h.step();
    assert_eq!(tooltip_of(&mut h, "filmstrip", "Filmstrip"), "Filmstrip", "an unbound command shows no key");

    h.app.run("app.resetShortcuts", json!({})).unwrap();
    h.step();
    assert_eq!(tooltip_of(&mut h, "filmstrip", "Filmstrip"), "Filmstrip (F6)");
}
