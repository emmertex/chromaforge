//! Headless tests of the Modern layout's gestures and edges: a swipe scrolls the grid (a tap still
//! opens, a long press picks), Back closes things in order and hands the root to the system, the
//! UI keeps clear of the screen's insets, the dock scrolls to the open group, and Develop's
//! histogram switches size, moves, snaps and has its menu.

use std::time::Duration;

use serde_json::{Value, json};

use crate::headless::Headless;
use crate::modern::HistogramPlace;
use crate::module::ModuleId;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn ask(h: &mut Headless, method: &str, params: Value) -> Value {
    let r = h.request(method, params.clone(), T);
    h.settle(SETTLE);
    r
}

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    ask(h, "engine.execute", json!({"command": command, "params": params}))
}

fn rect(h: &Headless, id: &str) -> Option<egui::Rect> {
    h.app.widgets.iter().rev().find(|(w, _)| w == id).map(|(_, r)| *r)
}

/// The demo library's grid in the Modern layout.
fn library(size: [f32; 2]) -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, size, 1.0);
    assert_eq!(exec(&mut h, "view.modernLayout", json!({"on": true}))["ok"], true);
    exec(&mut h, "view.squareGrid", json!({}));
    h
}

/// The demo library in Develop on its first photo, Modern layout on.
fn develop(size: [f32; 2]) -> Headless {
    let mut h = library(size);
    let id = h.app.session.visible_cloned()[0].0;
    exec(&mut h, "library.select", json!({"ids": [id]}));
    exec(&mut h, "module.develop", json!({}));
    exec(&mut h, "view.detail", json!({}));
    exec(&mut h, "modern.chrome", json!({"on": true}));
    h
}

fn first_thumb(h: &Headless) -> (String, u64) {
    let grid = rect(h, "grid:scroll").expect("the grid");
    let visible = |r: &egui::Rect| r.intersect(grid).area();
    let (w, _) = h
        .app
        .widgets
        .iter()
        .filter(|(w, _)| w.starts_with("thumb:"))
        .max_by(|a, b| visible(&a.1).total_cmp(&visible(&b.1)))
        .expect("a grid cell on screen");
    (w.clone(), w["thumb:".len()..].parse().unwrap())
}

#[test]
fn a_swipe_scrolls_the_grid_without_picking_or_dragging_a_photo() {
    // narrow and short: the demo library is taller than the screen
    let mut h = library([360.0, 420.0]);
    let selected = h.app.session.selection.ids.clone();
    let top = h.app.grid_scroll.unwrap_or(0.0);
    let (cell, _) = first_thumb(&h);
    let r = ask(&mut h, "ui.dragWidget", json!({"id": cell, "dy": -160.0, "steps": 8}));
    assert_eq!(r["ok"], true, "{r}");
    let after = h.app.grid_scroll.unwrap_or(0.0);
    assert!(after > top + 40.0, "swiping up scrolls the grid down ({top} → {after})");
    assert_eq!(h.app.ui.module, ModuleId::Library, "a swipe opens nothing");
    assert_eq!(h.app.session.selection.ids, selected, "a swipe picks nothing");
    assert!(h.app.ui.dragging_photos.is_none(), "a swipe drags no photos");
    // a tap still opens the photo under it: on the part of the cell the grid shows (a cell cut
    // off at the grid's top has its centre under the bar above it)
    let (cell, id) = first_thumb(&h);
    let shown = rect(&h, &cell).unwrap().intersect(rect(&h, "grid:scroll").unwrap()).center();
    ask(&mut h, "ui.click", json!({"x": shown.x, "y": shown.y}));
    assert_eq!(h.app.ui.module, ModuleId::Develop);
    assert_eq!(h.app.session.active().map(|p| p.0), Some(id));
}

/// The menu bar, open on a phone-sized window, scrolls sideways under a finger: the open menu
/// doesn't lock it in place (its title scrolls out of view and stays out), and a tap still picks
/// the menu that has scrolled into view.
#[test]
fn the_open_menu_bar_scrolls_sideways_under_a_finger() {
    let mut h = library([412.0, 960.0]);
    exec(&mut h, "modern.menu", json!({"on": true}));
    let bar = rect(&h, "modern:menubar").expect("the menu bar");
    let help = rect(&h, "modern:menu:Help").expect("Help's title");
    assert!(help.left() >= bar.right(), "Help starts off screen to the right ({help:?} in {bar:?})");
    ask(&mut h, "ui.dragWidget", json!({"id": "modern:menubar", "fx": 0.1, "dx": -400.0, "steps": 10}));
    let help = rect(&h, "modern:menu:Help").expect("Help's title");
    assert!(help.left() < 412.0, "the swipe brought Help into view ({help:?})");
    assert!(h.app.ui.modern.menu.is_some(), "the swipe closed nothing");
    // and it stays: the open menu doesn't pull the bar back to its own title
    for _ in 0..3 {
        h.step();
    }
    let stayed = rect(&h, "modern:menu:Help").unwrap();
    assert!((stayed.left() - help.left()).abs() < 2.0, "no snap-back ({help:?} → {stayed:?})");
    // a tap still picks the menu now in view
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:menu:Help"}));
    assert_eq!(h.app.ui.modern.menu.as_deref(), Some("Help"), "the tap picked Help");
    ask(&mut h, "ui.key", json!({"key": "BrowserBack"}));
    assert!(h.app.ui.modern.menu.is_none(), "Back closes the bar");
}

/// The loupe's shot-info strip never sits under the Modern layout's floating dock: it keeps clear
/// of it, and hides while a group's card is open above the dock.
#[test]
fn the_shot_info_strip_keeps_clear_of_the_modern_dock() {
    // wide: the photo fills the canvas to its bottom edge, where the dock floats
    let mut h = develop([1280.0, 800.0]);
    let strip = rect(&h, "loupe:shotInfo").expect("the shot-info strip");
    let dock = rect(&h, "modern:dock").expect("the dock");
    assert!(strip.bottom() <= dock.top() + 1.0, "the strip is above the dock ({strip:?} vs {dock:?})");
    exec(&mut h, "modern.group", json!({"group": "light"}));
    assert!(rect(&h, "loupe:shotInfo").is_none(), "a card is open over it: the strip hides");
    exec(&mut h, "modern.group", json!({"group": null}));
    assert!(rect(&h, "loupe:shotInfo").is_some(), "back with the card away");
}

/// The library grid's fast-scroll handle: hidden until the view moves, revealed by a swipe, its
/// thumb never smaller than a finger, and its drag takes the view straight to either end of the
/// library. It fades away again once the view stops.
#[test]
fn the_grid_fast_scroll_handle_appears_and_jumps_to_either_end() {
    // the phone's handle and date label (a computer's Modern layout keeps the desktop's: `modern_library`'s tests)
    let mut h = library([360.0, 420.0]);
    h.app.ui.modern.phone = true;
    assert!(rect(&h, "modern:scrollHandle").is_none(), "hidden before the view moves");
    // (a request at a time, inside the handle's fade, so it is still there to be grabbed)
    h.request("ui.dragWidget", json!({"id": "grid:scroll", "fx": 0.3, "fy": 0.5, "dy": -60.0, "steps": 6}), T);
    let handle = rect(&h, "modern:scrollHandle").expect("a swipe reveals it");
    assert!(handle.height() >= 63.5, "the thumb is finger-sized ({handle:?})");
    assert!(handle.width() >= 47.5, "and as wide as a thumb ({handle:?})");
    // a small date pill left of the bar, level with the thumb, in place of the big position pop-up
    let pill = rect(&h, "modern:scrollDate").expect("the date label by the handle");
    assert!(pill.right() < handle.right() - 8.0 && pill.height() < 32.0, "a small pill beside the bar ({pill:?} by {handle:?})");
    assert!(pill.center().y >= handle.top() - 1.0 && pill.center().y <= handle.bottom() + 1.0, "it follows the thumb ({pill:?} by {handle:?})");
    assert!(rect(&h, "grid:scrollPosition").is_none(), "the old position pop-up is not drawn on the phone layout");
    // and it is drawn: a bright thumb bar on the grid's right edge (the track's 6 points end at
    // the thumb's right)
    let img = h.paint();
    let px = |x: usize, y: usize| {
        let p = &img[(x, y)];
        (u32::from(p.r()) + u32::from(p.g()) + u32::from(p.b())) / 3
    };
    let y0 = handle.top() as usize + 5;
    let y1 = handle.bottom() as usize - 5;
    let col = |x: usize| (y0..y1).map(|y| px(x, y)).sum::<u32>() / (y1.saturating_sub(y0)).max(1) as u32;
    assert!(col(349) > col(310) + 12, "the thumb is bright on the edge ({}, {})", col(349), col(310));
    // down its track: the end of the library (no wheel can go further)
    h.request("ui.dragWidget", json!({"id": "modern:scrollHandle", "dy": 600.0, "steps": 8}), T);
    let end = h.app.grid_scroll.unwrap_or(0.0);
    h.request("ui.scroll", json!({"dy": -1.0e4}), T);
    let bottom = h.app.grid_scroll.unwrap_or(0.0);
    assert!((end - bottom).abs() < 2.0, "one drag reached the end ({end} vs {bottom})");
    assert!(end > 100.0, "and it did move somewhere ({end})");
    // back up its track: the start
    h.request("ui.dragWidget", json!({"id": "modern:scrollHandle", "dy": -600.0, "steps": 8}), T);
    assert!(h.app.grid_scroll.unwrap_or(0.0) < 2.0, "and back to the start ({:?})", h.app.grid_scroll);
    // the view stopped: the handle fades away and stops standing over the grid
    assert!(h.step_until(SETTLE, |h| rect(h, "modern:scrollHandle").is_none()), "it hides once the view is still");
}

/// A mouse is not a finger: its drag goes to the widget under it (a scroll bar, a photo), not to
/// the swipe scroller, so the grid's scroll bar can be dragged on the desktop.
#[test]
fn a_mouse_drag_is_not_a_swipe() {
    let mut h = library([1280.0, 800.0]);
    h.app.ui.modern.mouse_in_tests = true;
    let grid = rect(&h, "grid:scroll").expect("the grid");
    let at = grid.center();
    let (thumb, _) = first_thumb(&h);
    let before = rect(&h, &thumb).unwrap();
    for e in [
        egui::Event::PointerMoved(at),
        egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() },
        egui::Event::PointerMoved(at + egui::vec2(0.0, -40.0)),
    ] {
        h.app.synthetic.push(e);
        h.step();
    }
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: at + egui::vec2(0.0, -40.0),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: Default::default(),
    });
    h.settle(SETTLE);
    assert_eq!(rect(&h, &thumb), Some(before), "the grid didn't scroll as a finger's swipe would");
}

/// A trackpad's (or a mouse wheel's) scroll over the Modern grid on a computer is egui's scroll
/// area's, as on Classic: the grid's scroll-ahead, which draws a scroll in the frame it comes in,
/// takes only the swipe scroller's finger scrolls.
#[test]
fn a_trackpad_scroll_over_the_modern_grid_is_left_to_the_scroll_area() {
    let mut h = library([1280.0, 800.0]);
    h.app.ui.modern.mouse_in_tests = true;
    let at = rect(&h, "grid:scroll").expect("the grid").center();
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.step();
    let top = h.app.grid_scroll.unwrap_or(0.0);
    // a trackpad's small steps (egui applies them unsmoothed, all in this frame)
    for _ in 0..3 {
        h.app.synthetic.push(egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -6.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        });
    }
    h.step();
    assert!(!h.app.ui.modern.finger_scroll(), "a trackpad's scroll is no finger's");
    assert_eq!(h.app.grid_scroll.unwrap_or(0.0), top, "the scroll area takes it after the rows are laid out, not ahead of them");
    h.settle(SETTLE);
    assert!(h.app.grid_scroll.unwrap_or(0.0) > top + 10.0, "and the grid scrolls ({top} → {:?})", h.app.grid_scroll);
}

#[test]
fn a_long_press_picks_photos_and_taps_then_add_until_back() {
    let mut h = library([600.0, 900.0]);
    let cells: Vec<(String, egui::Rect)> = h.app.widgets.iter().filter(|(w, _)| w.starts_with("thumb:")).take(3).cloned().collect();
    assert!(cells.len() >= 3);
    let at = cells[0].1.center();
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    for _ in 0..60 {
        h.step();
    }
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.settle(SETTLE);
    assert!(h.app.ui.modern.selecting, "a long press starts picking");
    assert_eq!(h.app.ui.module, ModuleId::Library, "and opens nothing");
    assert_eq!(h.app.session.selection.ids.len(), 1);
    assert!(rect(&h, "modern:endSelect").is_some(), "the bar counts the picked photos");
    for (w, _) in &cells[1..] {
        ask(&mut h, "ui.clickWidget", json!({"id": w}));
    }
    assert_eq!(h.app.session.selection.ids.len(), 3, "taps add photos while picking");
    assert_eq!(h.app.ui.module, ModuleId::Library);
    let r = exec(&mut h, "modern.back", json!({}));
    assert_eq!(r["result"]["closed"], "selection", "{r}");
    assert!(!h.app.ui.modern.selecting);
    assert!(h.app.session.selection.ids.len() <= 1);
}

#[test]
fn a_long_press_behind_a_window_over_the_app_picks_nothing() {
    let mut h = library([600.0, 900.0]);
    let at = h.app.widgets.iter().find(|(w, _)| w.starts_with("thumb:")).unwrap().1.center();
    let picked = h.app.session.selection.ids.clone();
    assert_eq!(exec(&mut h, "library.findDuplicates", json!({}))["ok"], true);
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    for _ in 0..60 {
        h.step();
    }
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: at,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.settle(SETTLE);
    assert!(!h.app.ui.modern.selecting, "a long press behind Find Duplicates starts no picking");
    assert_eq!(h.app.session.selection.ids, picked, "and picks no photo");
    let r = exec(&mut h, "modern.back", json!({}));
    assert_eq!(r["result"]["closed"], "findDuplicates", "Back closes Find Duplicates, not what's behind it: {r}");
    assert!(!h.app.duplicates.as_ref().is_some_and(|f| f.open), "and Find Duplicates is closed");
}

#[test]
fn back_closes_a_tool_window_but_not_under_a_question() {
    type Open = fn(&mut Headless);
    type Shut = fn(&Headless) -> bool;
    let windows: [(&str, Open, Shut); 4] = [
        (
            "identityPlate",
            // a change made in the editor, which Back (Cancel) takes back
            |h| {
                exec(h, "dialog.identityPlateSetup", json!({}));
                exec(h, "view.identityPlate", json!({"text": "Changed in the editor"}));
            },
            |h| h.app.ui.identity_plate.setup.is_none(),
        ),
        (
            "importWarnings",
            |h| h.app.import_report = Some(crate::import_report::Report { open: true, ..crate::import_report::Report::new(1, &[]) }),
            |h| !h.app.import_report.as_ref().is_some_and(|r| r.open),
        ),
        ("reviewComments", |h| h.app.review_comments.open = true, |h| !h.app.review_comments.open),
        ("findDuplicates", |h| drop(exec(h, "library.findDuplicates", json!({}))), |h| !h.app.duplicates.as_ref().is_some_and(|f| f.open)),
    ];
    for (name, open, shut) in windows {
        // a card open behind the window, which Back must leave alone
        let mut h = develop([800.0, 1280.0]);
        exec(&mut h, "modern.group", json!({"group": "light"}));
        let plate = serde_json::to_value(&h.app.ui.identity_plate).unwrap();
        open(&mut h);
        h.settle(SETTLE);
        assert!(!shut(&h), "{name} opens");
        let r = exec(&mut h, "modern.back", json!({}));
        assert_eq!(r["result"]["closed"], name, "Back closes {name}: {r}");
        assert!(shut(&h), "{name} is closed");
        assert!(h.app.ui.modern.group.is_some(), "Back closing {name} leaves the card behind it open");
        assert_eq!(serde_json::to_value(&h.app.ui.identity_plate).unwrap(), plate, "{name}: Back cancels, the plate is as it was");
    }
    let mut h = library([600.0, 900.0]);
    exec(&mut h, "library.findDuplicates", json!({}));
    h.app.quit_prompt = Some(crate::QuitPrompt::Unsaved("changes not saved".into()));
    exec(&mut h, "modern.back", json!({}));
    assert!(h.app.duplicates.as_ref().is_some_and(|f| f.open), "with a question over it, Back leaves Find Duplicates open");
    // in the full-screen preview it waits unseen: Back leaves it for when the preview ends
    let mut h = library([600.0, 900.0]);
    exec(&mut h, "library.findDuplicates", json!({}));
    h.app.ui.fullscreen = true;
    let r = exec(&mut h, "modern.back", json!({}));
    assert_ne!(r["result"]["closed"], "findDuplicates", "{r}");
    assert!(h.app.duplicates.as_ref().is_some_and(|f| f.open), "in full screen, Back leaves the unseen Find Duplicates open");
}

/// Over the Plug-in Marketplace, Back answers its signer question first (Cancel, the Marketplace
/// stays), then closes the Marketplace, and leaves the card behind it alone.
#[test]
fn back_cancels_the_marketplace_signer_question_then_closes_the_marketplace() {
    use crate::panels::marketplace::{ask_signer, showing};
    let mut h = develop([800.0, 1280.0]);
    exec(&mut h, "modern.group", json!({"group": "light"}));
    exec(&mut h, "plugins.marketplace", json!({"open": true}));
    ask_signer();
    h.settle(SETTLE);
    exec(&mut h, "modern.back", json!({}));
    let (open, asking, _) = showing();
    assert!(open && !asking, "Back cancels the signer question and leaves the Marketplace open");
    exec(&mut h, "modern.back", json!({}));
    assert!(!showing().0, "a second Back closes the Marketplace");
    assert!(h.app.ui.modern.group.is_some(), "Back leaves the card behind the Marketplace open");
}

/// Back closes the Edit In and plug-in windows and the Immich, sync and tethering questions as Esc does, each
/// by its own way out, and leaves what is behind them alone.
#[test]
fn back_closes_the_edit_in_immich_sync_tethering_and_plugin_windows() {
    type Step = fn(&mut Headless);
    let windows: [(&str, Step); 8] = [
        ("Edit In Presets", |h| drop(exec(h, "dialog.editInPresets", json!({})))),
        ("Edit Photo", |_| crate::edit_in::ask_for_test()),
        ("Edited Version Saved Again", |h| crate::panels::connections::ask_resave(h.app.session.active().unwrap().0)),
        ("Share the New Collection?", |h| {
            let group = json!({"id": "g", "mode": "catalogue", "keeper": "me", "invited": [], "devices": []});
            h.app.peer_sync.set_status_for_test(json!({"running": false, "paired": [],
                "catalogue": {"name": "Main", "photos": 0, "unkeyed": 0, "group": group, "collections": [], "undecided": [{"album": 7, "name": "New"}]}}));
        }),
        ("Tethered Capture Settings", |h| drop(exec(h, "tether.start", json!({})))),
        ("Plug-in Manager", |h| drop(exec(h, "plugins.manager", json!({"open": true})))),
        ("Install Plug-in", |h| crate::panels::plugins::show_for_test(&h.view.ctx, "approve")),
        ("A plug-in's own window", |h| crate::panels::plugins::show_for_test(&h.view.ctx, "dialog")),
    ];
    for (name, open) in windows {
        let mut h = develop([800.0, 1280.0]);
        exec(&mut h, "modern.group", json!({"group": "light"}));
        open(&mut h);
        h.settle(SETTLE);
        assert!(crate::keyboard::modal_open(&h.app), "{name} is up");
        exec(&mut h, "modern.back", json!({}));
        assert!(!crate::keyboard::modal_open(&h.app), "Back closes {name}");
        assert!(h.app.ui.modern.group.is_some(), "Back leaves the card behind {name} open");
        if name == "Share the New Collection?" {
            assert_eq!(crate::panels::peer_sync::waiting(&h.app), 0, "Back is Decide Later: the collection is put off");
        }
    }
}

#[test]
fn back_closes_dialog_menu_card_and_develop_then_leaves_the_root_to_the_system() {
    let mut h = develop([800.0, 1280.0]);
    let back = |h: &mut Headless| {
        let r = exec(h, "modern.back", json!({}));
        assert_eq!(r["ok"], true, "{r}");
        r["result"].clone()
    };
    // the Back key runs the same steps, one a press
    exec(&mut h, "modern.group", json!({"group": "light"}));
    ask(&mut h, "ui.key", json!({"key": "BrowserBack"}));
    assert!(h.app.ui.modern.group.is_none(), "the Back key put the card away");
    assert_eq!(h.app.ui.module, ModuleId::Develop, "one press, one step");

    exec(&mut h, "app.settings", json!({}));
    assert!(h.app.ui.dialog.is_some());
    assert_eq!(back(&mut h)["closed"], "dialog");
    assert!(h.app.ui.dialog.is_none(), "Back closes the dialog as Esc does");

    exec(&mut h, "modern.menu", json!({"on": true}));
    assert_eq!(back(&mut h)["closed"], "menuBar");
    assert!(h.app.ui.modern.menu.is_none());

    exec(&mut h, "modern.group", json!({"group": "light"}));
    ask(&mut h, "ui.dragWidget", json!({"id": "slider:light.exposure", "fx": 0.2, "dx": 150.0, "steps": 8}));
    let id = h.app.session.active().unwrap();
    let changed = lcc_develop::controls::get(&h.app.session.develop_of(id).unwrap_or_default(), "light.exposure").unwrap();
    assert!(changed > 0.0);
    assert_eq!(back(&mut h)["closed"], "card");
    assert!(h.app.ui.modern.group.is_none());
    let kept = lcc_develop::controls::get(&h.app.session.develop_of(id).unwrap_or_default(), "light.exposure").unwrap();
    assert_eq!(kept, changed, "Back puts the card away and keeps the change");

    assert_eq!(back(&mut h)["closed"], "develop");
    assert_eq!(h.app.ui.module, ModuleId::Library);

    assert!(!crate::modern::take_system_back(&mut h.app));
    let root = back(&mut h);
    assert_eq!(root["handled"], false, "{root}");
    assert!(crate::modern::take_system_back(&mut h.app), "the root's Back goes to the system");
}

#[test]
fn the_ui_keeps_clear_of_the_insets_and_a_narrow_dock_scrolls_to_the_open_group() {
    // a folding phone's cover screen with the camera cutout at the top, and a gesture bar
    let (top, bottom) = (38.0, 18.0);
    let mut h = library([412.0, 960.0]);
    assert_eq!(exec(&mut h, "modern.insets", json!({"top": top, "bottom": bottom}))["ok"], true);
    let import = rect(&h, "modern:import").expect("library bar");
    assert!(import.top() >= top, "the Library bar is below the cutout ({import:?})");
    let mut h = develop([412.0, 960.0]);
    exec(&mut h, "modern.insets", json!({"top": top, "bottom": bottom}));
    let menu = rect(&h, "modern:menu").expect("the menu button");
    assert!(menu.top() >= top, "Develop's buttons are below the cutout ({menu:?})");
    let dock = rect(&h, "modern:dock").expect("the dock");
    assert!(dock.bottom() <= 960.0 - bottom, "the dock is above the gesture bar ({dock:?})");
    exec(&mut h, "modern.group", json!({"group": "light"}));
    let card = rect(&h, "modern:card").expect("the card");
    assert!(card.bottom() <= dock.top() && card.top() >= top, "the card sits above the dock ({card:?})");
    // nonsense is refused or cleaned, never a panic
    assert_eq!(exec(&mut h, "modern.insets", json!({"top": "lots"}))["ok"], false);
    let r = exec(&mut h, "modern.insets", json!({"top": -5.0, "left": 1e30}));
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(h.app.ui.modern.insets.top, 0.0);
    assert!(h.app.ui.modern.insets.left <= 400.0);
    // on this narrow window the dock scrolls to the open group
    exec(&mut h, "modern.insets", json!({"top": 0.0, "left": 0.0, "bottom": 0.0}));
    let dock = rect(&h, "modern:dock").expect("the dock");
    assert!(dock.width() <= 412.0, "the dock fits the window ({dock:?})");
    for group in ["effects", "heal", "presets"] {
        exec(&mut h, "modern.group", json!({"group": group}));
        let b = rect(&h, &format!("modern:group:{group}")).expect("its button");
        assert!(b.left() >= dock.left() - 1.0 && b.right() <= dock.right() + 1.0, "{group} is in view ({b:?} in {dock:?})");
    }
}

#[test]
fn the_histogram_switches_size_moves_snaps_and_has_a_menu() {
    let mut h = develop([1280.0, 800.0]);
    assert_eq!(h.app.ui.modern.histogram, HistogramPlace::Small, "on, small, by default");
    let small = rect(&h, "modern:histogram").expect("the histogram");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram"}));
    assert_eq!(h.app.ui.modern.histogram, HistogramPlace::Large, "a tap makes it large");
    let large = rect(&h, "modern:histogram").unwrap();
    assert!(large.area() > small.area() * 2.0, "{small:?} → {large:?}");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram"}));
    assert_eq!(h.app.ui.modern.histogram, HistogramPlace::Small, "and small again");
    // a drag moves it (a fraction of the room, saved), and near a corner it snaps there
    let before = rect(&h, "modern:histogram").unwrap();
    ask(&mut h, "ui.dragWidget", json!({"id": "modern:histogram", "dx": -400.0, "dy": 200.0, "steps": 10}));
    let after = rect(&h, "modern:histogram").unwrap();
    assert!(after.left() < before.left() - 200.0 && after.top() > before.top() + 100.0, "{before:?} → {after:?}");
    let at = h.app.ui.modern.histogram_at;
    assert!(at.iter().all(|v| (0.0..=1.0).contains(v)), "kept as a fraction ({at:?})");
    ask(&mut h, "ui.dragWidget", json!({"id": "modern:histogram", "dx": -2000.0, "dy": 2000.0, "steps": 10}));
    assert_eq!(h.app.ui.modern.histogram_at, [0.0, 1.0], "snapped into the bottom-left corner");
    let saved: crate::modern::ModernUi = serde_json::from_value(serde_json::to_value(&h.app.ui.modern).unwrap()).unwrap();
    assert_eq!((saved.histogram, saved.histogram_at), (HistogramPlace::Small, [0.0, 1.0]));
    // right-click: its menu; Back to the Corner, then Hide
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram", "button": "right"}));
    assert!(rect(&h, "modern:histogram:corner").is_some(), "its menu");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram:corner"}));
    assert_eq!(h.app.ui.modern.histogram_at, [1.0, 0.0]);
    // its type and scale: the same setting as Classic's panel
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram", "button": "right"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram:mode:parade"}));
    assert_eq!(h.app.ui.histogram_mode, "parade");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram", "button": "right"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram:scale:logarithmic"}));
    assert_eq!(h.app.ui.histogram_scale, "logarithmic");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram", "button": "right"}));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:histogram:hide"}));
    assert_eq!(h.app.ui.modern.histogram, HistogramPlace::Off);
    assert!(rect(&h, "modern:histogram").is_none());
    // the way back: ☰ ▸ Shortcuts ▸ Show Histogram (and Window ▸ Panels ▸ Histogram)
    exec(&mut h, "modern.menu", json!({"on": true}));
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:shortcut:histogram"}));
    assert_eq!(h.app.ui.modern.histogram, HistogramPlace::Small);
    exec(&mut h, "view.histogram", json!({}));
    assert_eq!(h.app.ui.modern.histogram, HistogramPlace::Off);
    exec(&mut h, "view.histogram", json!({}));
    assert!(rect(&h, "modern:histogram").is_some());
    for bad in [json!({"mode": "sideways"}), json!({"mode": 3}), json!({"mode": "off", "at": [0.5]}), json!({"at": "x"})] {
        assert_eq!(exec(&mut h, "modern.histogram", bad.clone())["ok"], false, "{bad}");
    }
    // the touch layout's names still work
    assert_eq!(exec(&mut h, "modern.histogram", json!({"mode": "floating"}))["ok"], true);
    assert_eq!(h.app.ui.modern.histogram, HistogramPlace::Small);
}

#[test]
fn activity_cards_sit_below_the_top_buttons_inside_the_insets() {
    // a folding phone's cover screen with a status bar and a side cutout
    let mut h = library([412.0, 960.0]);
    exec(&mut h, "modern.insets", json!({"top": 28.0, "left": 12.0}));
    let g = h.app.session.activity.start("faces", "Finding faces", lcc_engine::activity::Cancel::Drop("test"));
    std::thread::sleep(Duration::from_millis(600));
    h.step();
    h.step();
    let id = h.app.session.activity.list()[0].id;
    let card = rect(&h, &format!("activity:row:{id}")).expect("the activity card");
    assert!(card.left() >= 12.0 && card.top() >= 28.0, "inside the insets: {card:?}");
    let covered = |h: &Headless, card: egui::Rect| -> Vec<String> {
        h.app
            .widgets
            .iter()
            .filter(|(w, r)| w.starts_with("modern:") && w != "modern:canvas" && r.top() < card.top() && r.intersects(card))
            .map(|(w, _)| w.clone())
            .collect()
    };
    assert!(covered(&h, card).is_empty(), "the card covers {:?}", covered(&h, card));
    // Develop's top buttons too
    let first = h.app.session.visible_cloned()[0].0;
    exec(&mut h, "library.select", json!({"ids": [first]}));
    exec(&mut h, "module.develop", json!({}));
    exec(&mut h, "modern.chrome", json!({"on": true}));
    let menu = rect(&h, "modern:menu").expect("Develop's menu button");
    let card = rect(&h, &format!("activity:row:{id}")).expect("the activity card");
    assert!(!menu.intersects(card), "the menu button stays visible: {menu:?} vs {card:?}");
    assert!(covered(&h, card).iter().all(|w| w == "modern:histogram"), "the card covers {:?}", covered(&h, card));
    drop(g);
}

/// Press `id` at `at`, keep the finger still for `frames` frames calling `during` after each, then
/// let go.
fn hold_at(h: &mut Headless, at: egui::Pos2, frames: usize, mut during: impl FnMut(&Headless, usize)) {
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    h.app.synthetic.push(egui::Event::PointerMoved(at));
    h.app.synthetic.push(button(true));
    for i in 0..frames {
        h.step();
        during(h, i);
    }
    h.app.synthetic.push(button(false));
    h.settle(SETTLE);
}

/// #1035: a press and hold shows the original for as long as the finger stays down, on the photo
/// (a phone) and on the Before button (a tablet), and the edit comes back on release.
#[test]
fn holding_shows_the_original_until_the_finger_lifts() {
    use crate::state::BeforeAfter;
    for (size, id) in [([400.0, 800.0], "modern:canvas"), ([1200.0, 900.0], "modern:before")] {
        let mut h = develop(size);
        let at = rect(&h, id).unwrap_or_else(|| panic!("{id} on screen")).center();
        let mut shown_at = None;
        hold_at(&mut h, at, 90, |h, i| {
            let original = h.app.ui.before_after == BeforeAfter::Original;
            match shown_at {
                None if original => shown_at = Some(i),
                Some(first) => assert!(original, "{id}: the original went away at frame {i} (shown at {first}) while still held"),
                None => {}
            }
        });
        assert!(shown_at.is_some(), "{id}: holding shows the original");
        assert_eq!(h.app.ui.before_after, BeforeAfter::Off, "{id}: letting go shows the edit again");
    }
}

/// Two fingers on the library grid change its thumbnail size on the phone layout, down to the
/// phone's minimum, without scrolling it, picking a photo or opening one.
#[test]
fn pinching_the_grid_changes_the_thumbnail_size_and_selects_nothing() {
    let mut h = library([390.0, 700.0]);
    exec(&mut h, "view.photoGrid", json!({}));
    h.app.ui.thumb_size = 160.0;
    h.step();
    let selected = h.app.session.selection.ids.clone();
    let grid = rect(&h, "grid:scroll").expect("the grid");
    let mid = grid.center();
    let touch = |id: u64, phase: egui::TouchPhase, pos: egui::Pos2| egui::Event::Touch {
        device_id: egui::TouchDeviceId(0),
        id: egui::TouchId(id),
        phase,
        pos,
        force: None,
    };
    let (a, b) = (mid - egui::vec2(30.0, 0.0), mid + egui::vec2(30.0, 0.0));
    h.app.synthetic.push(touch(1, egui::TouchPhase::Start, a));
    h.app.synthetic.push(egui::Event::PointerMoved(a));
    h.app.synthetic.push(egui::Event::PointerButton { pos: a, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() });
    h.step();
    h.app.synthetic.push(touch(2, egui::TouchPhase::Start, b));
    h.step();
    // fingers together, then apart
    for (sign, frames) in [(-1.0f32, 12), (1.0, 10)] {
        let before = h.app.ui.thumb_size;
        for i in 1..=frames {
            let d = 30.0 + sign * (2.2 * i as f32);
            let (pa, pb) = (mid - egui::vec2(d.max(3.0), 0.0), mid + egui::vec2(d.max(3.0), 0.0));
            h.app.synthetic.push(touch(1, egui::TouchPhase::Move, pa));
            h.app.synthetic.push(egui::Event::PointerMoved(pa));
            h.app.synthetic.push(touch(2, egui::TouchPhase::Move, pb));
            h.step();
        }
        let after = h.app.ui.thumb_size;
        if sign < 0.0 {
            assert!(after < before - 1.0, "fingers together make the thumbnails smaller ({before} → {after})");
            assert!(after >= crate::state::THUMB_SIZE_MIN_PHONE, "never below the phone's minimum ({after})");
        }
    }
    h.app.synthetic.push(touch(2, egui::TouchPhase::End, b));
    h.app.synthetic.push(touch(1, egui::TouchPhase::End, a));
    h.app.synthetic.push(egui::Event::PointerButton { pos: a, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.app.synthetic.push(egui::Event::PointerGone);
    h.settle(SETTLE);
    assert_eq!(h.app.ui.module, ModuleId::Library, "a pinch opens nothing");
    assert!(!h.app.ui.modern.selecting, "and starts no picking");
    assert_eq!(h.app.session.selection.ids, selected, "and picks no photo");
}

/// A one-finger swipe on the photo at Fit moves to the next or previous photo, a short or
/// vertical one springs back, and so does a swipe at the first or last photo.
#[test]
fn swiping_the_photo_moves_to_the_next_or_previous_photo() {
    let mut h = develop([360.0, 700.0]);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    assert!(ids.len() >= 3);
    let active = |h: &Headless| h.app.session.active().map(|p| p.0);
    assert_eq!(active(&h), Some(ids[0]));
    let drag = |h: &mut Headless, dx: f64, dy: f64| {
        let r = ask(h, "ui.dragWidget", json!({"id": "modern:canvas", "fx": 0.5, "fy": 0.4, "dx": dx, "dy": dy, "steps": 8}));
        assert_eq!(r["ok"], true, "{r}");
        h.step_until(SETTLE, |h| crate::modern_swipe::offset(&h.view.ctx) == 0.0);
    };
    // at the first photo a swipe right has nothing before it
    drag(&mut h, 200.0, 0.0);
    assert_eq!(active(&h), Some(ids[0]), "no photo before the first");
    // short of a third of the width: back
    drag(&mut h, -40.0, 0.0);
    assert_eq!(active(&h), Some(ids[0]), "a short drag springs back");
    // mostly vertical: not a swipe
    drag(&mut h, -60.0, 200.0);
    assert_eq!(active(&h), Some(ids[0]), "a vertical drag is not a swipe");
    // left: the next photo
    drag(&mut h, -220.0, 0.0);
    assert_eq!(active(&h), Some(ids[1]), "a swipe left is the next photo");
    // right: back to the first
    drag(&mut h, 220.0, 0.0);
    assert_eq!(active(&h), Some(ids[0]), "a swipe right is the previous photo");
    assert_eq!(h.app.ui.module, ModuleId::Develop);
}

/// A mouse's sideways drag on the photo at Fit, in a computer's Modern layout, stays on the photo:
/// only a finger swipes to the next one.
#[test]
fn a_mouse_drag_on_the_photo_does_not_change_the_photo() {
    let mut h = develop([360.0, 700.0]);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    let active = |h: &Headless| h.app.session.active().map(|p| p.0);
    let drag = |h: &mut Headless| {
        let r = ask(h, "ui.dragWidget", json!({"id": "modern:canvas", "fx": 0.5, "fy": 0.4, "dx": -220.0, "dy": 0.0, "steps": 8}));
        assert_eq!(r["ok"], true, "{r}");
        h.step_until(SETTLE, |h| crate::modern_swipe::offset(&h.view.ctx) == 0.0);
    };
    h.app.ui.modern.mouse_in_tests = true;
    drag(&mut h);
    assert_eq!(active(&h), Some(ids[0]), "a mouse's drag is not a swipe");
    // (the same drag of a finger is: the next photo)
    h.app.ui.modern.mouse_in_tests = false;
    drag(&mut h);
    assert_eq!(active(&h), Some(ids[1]), "a finger's swipe left is the next photo");
}

/// The photo is under the finger the frame it moves in, one to one (not a frame behind, not a share
/// of the way), the next photo moves in beside it, and lifting past a third of the width pages on
/// from where the finger left it, settling in place; short of a third it springs back.
#[test]
fn the_photo_follows_the_finger_one_to_one_and_pages_on_from_where_it_was_left() {
    let mut h = develop([360.0, 700.0]);
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    let active = |h: &Headless| h.app.session.active().map(|p| p.0);
    let canvas = rect(&h, "modern:canvas").expect("the photo's pane");
    let start = egui::pos2(canvas.center().x + 100.0, canvas.center().y);
    let fit_x = h.app.image_rect.expect("the photo is drawn").center().x;
    let touch = |phase: egui::TouchPhase, pos: egui::Pos2| egui::Event::Touch {
        device_id: egui::TouchDeviceId(0),
        id: egui::TouchId(1),
        phase,
        pos,
        force: None,
    };
    let button = |pos: egui::Pos2, pressed: bool| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let drag_to = |h: &mut Headless, travel: f32, frames: u32| {
        h.events.push(touch(egui::TouchPhase::Start, start));
        h.events.push(egui::Event::PointerMoved(start));
        h.events.push(button(start, true));
        h.step();
        let mut drawn = Vec::new();
        for i in 1..=frames {
            let to = start - egui::vec2(travel * i as f32 / frames as f32, 0.0);
            h.events.push(touch(egui::TouchPhase::Move, to));
            h.events.push(egui::Event::PointerMoved(to));
            h.step();
            drawn.push((start.x - to.x, fit_x - h.app.image_rect.expect("drawn").center().x));
        }
        drawn
    };
    let lift = |h: &mut Headless, at: f32| {
        let pos = start - egui::vec2(at, 0.0);
        h.events.push(touch(egui::TouchPhase::End, pos));
        h.events.push(button(pos, false));
        h.events.push(egui::Event::PointerGone);
        h.step();
    };
    // 130 points of 360: past a third; the photo is where the finger is in every frame
    let drawn = drag_to(&mut h, 130.0, 10);
    // (inside the slop the finger may still be a tap: the photo waits for it to be a swipe)
    for (finger, photo) in drawn.iter().filter(|(f, _)| *f >= crate::modern_input::SLOP) {
        assert!((finger - photo).abs() < 0.6, "the photo moved {photo} for a finger that moved {finger}: {drawn:?}");
    }
    assert_eq!(active(&h), Some(ids[0]), "still the first photo while the finger is down");
    lift(&mut h, 130.0);
    assert_eq!(active(&h), Some(ids[1]), "past a third of the width: the next photo");
    let offset = crate::modern_swipe::offset(&h.view.ctx);
    // the next photo is where it was drawn beside the old one: 130 left of its place, a width and a gap away
    let expect = -130.0 + 360.0 + crate::modern_swipe::GAP;
    // (less what the frame's own settling took off it)
    assert!((0.65 * expect..=expect).contains(&offset), "the new photo starts from where its neighbour was: {offset} against {expect}");
    h.step_until(SETTLE, |h| crate::modern_swipe::offset(&h.view.ctx) == 0.0);
    // 100 points, slowly: short of a third
    let drawn = drag_to(&mut h, 100.0, 24);
    assert!(drawn.iter().filter(|(f, _)| *f >= crate::modern_input::SLOP).all(|(f, p)| (f - p).abs() < 0.6), "{drawn:?}");
    lift(&mut h, 100.0);
    assert_eq!(active(&h), Some(ids[1]), "short of a third it springs back");
    h.step_until(SETTLE, |h| crate::modern_swipe::offset(&h.view.ctx) == 0.0);
    assert_eq!(h.app.ui.module, ModuleId::Develop);
}

/// While a value is being typed in a card, a tap on the photo only ends the edit; the next one puts the card away.
#[test]
fn a_tap_on_the_photo_while_typing_a_value_keeps_the_card() {
    let mut h = develop([1280.0, 800.0]);
    exec(&mut h, "modern.group", json!({"group": "light"}));
    let r = ask(&mut h, "ui.clickWidget", json!({"id": "sliderValue:light.exposure"}));
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.view.ctx.text_edit_focused(), "the value is being typed");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:canvas", "fx": 0.5, "fy": 0.2}));
    assert!(!h.view.ctx.text_edit_focused(), "the tap ends the edit");
    assert!(h.app.ui.modern.group.is_some() && h.app.ui.modern.chrome, "and leaves the card and the chrome");
    ask(&mut h, "ui.clickWidget", json!({"id": "modern:canvas", "fx": 0.5, "fy": 0.2}));
    assert!(h.app.ui.modern.group.is_none(), "the next tap puts the card away");
}

/// A tool that works on the photo gets its press at once, typing or not: the press is not spent on ending the edit.
#[test]
fn a_press_on_the_photo_with_a_tool_in_use_is_not_spent_on_ending_an_edit() {
    let faces = |h: &mut Headless| h.app.ui.draw_faces = true;
    let crop = |h: &mut Headless| h.app.ui.right = crate::state::RightPanel::Crop;
    let tools: [(&str, &dyn Fn(&mut Headless)); 2] = [("Draw Face Regions", &faces), ("Crop", &crop)];
    for (name, arm) in tools {
        let mut h = develop([1280.0, 800.0]);
        exec(&mut h, "modern.group", json!({"group": "light"}));
        let r = ask(&mut h, "ui.clickWidget", json!({"id": "sliderValue:light.exposure"}));
        assert_eq!(r["ok"], true, "{r}");
        arm(&mut h);
        h.step();
        h.step();
        assert!(h.view.ctx.text_edit_focused(), "{name}: the value is being typed");
        ask(&mut h, "ui.clickWidget", json!({"id": "modern:canvas", "fx": 0.5, "fy": 0.2}));
        assert!(h.app.ui.modern.group.is_none(), "{name}: the press reached the photo");
    }
}
