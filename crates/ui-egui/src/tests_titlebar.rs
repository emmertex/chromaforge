use std::time::Duration;

use egui::ViewportCommand;
use serde_json::json;

use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn integrated() -> Headless {
    let services = Services { png: None, ..Default::default() };
    let mut app = LccApp::new(lcc_engine::Session::with_demo(), services);
    app.integrated_titlebar = true;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(Duration::from_secs(120));
    h
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r).unwrap_or_else(|| panic!("no widget {id}"))
}

fn empty_spot(h: &Headless) -> egui::Pos2 {
    let bar = widget(h, "region:titlebar");
    egui::pos2(bar.left() + 20.0, bar.center().y)
}

fn play(h: &mut Headless) {
    for _ in 0..6 {
        h.step();
    }
}

fn pause(h: &mut Headless) {
    for _ in 0..30 {
        h.step();
    }
}

#[test]
fn only_the_empty_bar_moves_and_zooms_the_window() {
    let mut h = integrated();
    let p = empty_spot(&h);
    h.request("ui.click", json!({"x": p.x, "y": p.y}), T);
    play(&mut h);
    assert!(h.window_commands.is_empty(), "a single click on the empty bar: {:?}", h.window_commands);
    pause(&mut h);
    let r = widget(&h, "icon:help");
    h.request("ui.drag", json!({"x": r.center().x, "y": r.center().y, "toX": r.center().x - 150.0, "toY": r.center().y + 30.0}), T);
    play(&mut h);
    assert!(h.window_commands.is_empty(), "a drag off a button (as in a native title bar): {:?}", h.window_commands);
    pause(&mut h);

    h.request("ui.key", json!({"key": "escape"}), T);
    pause(&mut h);

    let r = widget(&h, "field:search");
    let x = r.left() + r.width() * 0.35;
    h.request("ui.click", json!({"x": x, "y": r.center().y}), T);
    h.request("ui.text", json!({"text": "landscape"}), T);
    play(&mut h);
    h.request("ui.drag", json!({"x": x, "y": r.center().y, "toX": x + 60.0, "toY": r.center().y}), T);
    play(&mut h);
    assert!(h.window_commands.is_empty(), "a drag within the search field: {:?}", h.window_commands);
    pause(&mut h);
    h.request("ui.click", json!({"x": r.center().x, "y": r.center().y, "count": 2}), T);
    play(&mut h);
    assert!(h.window_commands.is_empty(), "a double click in the search field: {:?}", h.window_commands);
    pause(&mut h);

    h.request("ui.drag", json!({"x": p.x, "y": p.y, "toX": p.x + 120.0, "toY": p.y + 40.0}), T);
    play(&mut h);
    assert_eq!(h.window_commands, vec![ViewportCommand::StartDrag], "dragging the empty bar moves the window");
    pause(&mut h);
    h.request("ui.click", json!({"x": p.x, "y": p.y, "count": 2}), T);
    play(&mut h);
    assert_eq!(h.window_commands, vec![ViewportCommand::StartDrag, ViewportCommand::Maximized(true)], "a double click zooms");
    pause(&mut h);
    h.request("ui.click", json!({"x": p.x, "y": p.y, "count": 2}), T);
    play(&mut h);
    assert_eq!(h.window_commands.last(), Some(&ViewportCommand::Maximized(false)), "and again restores: {:?}", h.window_commands);
}

#[test]
fn double_click_on_a_button_does_not_zoom() {
    let mut h = integrated();
    let r = widget(&h, "icon:help");
    h.request("ui.click", json!({"x": r.center().x, "y": r.center().y, "count": 2}), T);
    play(&mut h);
    assert!(h.window_commands.is_empty(), "{:?}", h.window_commands);
}

#[test]
fn without_the_integrated_title_bar_the_bar_is_not_a_window_handle() {
    let services = Services { png: None, ..Default::default() };
    let app = LccApp::new(lcc_engine::Session::with_demo(), services);
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    h.settle(Duration::from_secs(120));
    assert!(!h.app.integrated_titlebar);
    let bar = h.app.widgets.iter().find(|(w, _)| w == "region:titlebar");
    assert!(bar.is_none());
}

/// The Plug-in Manager, and where its title and the title bar's bottom are.
fn manager(h: &mut Headless) -> (egui::Rect, f32) {
    let ctx = h.view.ctx.clone();
    let r = ctx.memory(|m| m.area_rect(egui::Id::new("plugin-manager"))).expect("the Plug-in Manager is open");
    (r, crate::dialog_frame::usable_rect(&ctx).top())
}

#[test]
fn a_dialog_dragged_at_the_title_bar_stops_below_it_and_can_be_dragged_back() {
    let mut h = integrated();
    h.app.run("plugins.manager", json!({"open": true})).unwrap();
    h.settle(T);
    let bar = widget(&h, "region:titlebar");
    let (open, top) = manager(&mut h);
    assert!((0.0..=1.0).contains(&(top - bar.bottom())), "windows start where the bar and its line end: {top}, {bar:?}");
    assert!(open.top() >= top, "{open:?}");
    let mut drag = |dx: f32, dy: f32| {
        let (r, _) = manager(&mut h);
        let (x, y) = (r.center().x, r.top() + 14.0);
        h.request("ui.drag", json!({"x": x, "y": y, "toX": x + dx, "toY": y + dy}), T);
        play(&mut h);
        assert!(h.window_commands.is_empty(), "the app window isn't moved: {:?}", h.window_commands);
        manager(&mut h).0
    };
    let up = drag(-900.0, -600.0);
    assert_eq!(up.top(), top, "it stops at the bar: {up:?}");
    assert!(up.left() >= 0.0, "{up:?}");
    let down = drag(40.0, 60.0);
    assert!((down.top() - top - 60.0).abs() < 1.0 && down.left() > up.left(), "and its title drags it back: {down:?}");
}

#[test]
fn without_a_title_bar_over_the_app_windows_use_the_whole_screen() {
    let mut h = integrated();
    let usable = |h: &Headless| crate::dialog_frame::usable_rect(&h.view.ctx);
    assert!(usable(&h).top() > 0.0);
    h.app.window_is_fullscreen = true;
    h.step();
    assert_eq!(usable(&h), h.view.ctx.content_rect(), "full screen");
    h.app.window_is_fullscreen = false;
    h.app.integrated_titlebar = false;
    h.step();
    assert_eq!(usable(&h), h.view.ctx.content_rect(), "the system's own title bar is above the content");
}

#[test]
fn a_window_with_a_title_bar_of_its_own_stops_there_too() {
    let mut h = integrated();
    h.app.run("view.histogram.float", json!({})).unwrap();
    h.settle(T);
    let ctx = h.view.ctx.clone();
    let at = || ctx.memory(|m| m.area_rect(egui::Id::new("histogramWindow"))).expect("the histogram floats");
    let top = crate::dialog_frame::usable_rect(&ctx).top();
    for (dy, says) in [(-600.0, "stops at the bar"), (60.0, "comes back down")] {
        let r = at();
        h.request("ui.drag", json!({"x": r.center().x, "y": r.top() + 12.0, "toX": r.center().x - 30.0, "toY": r.top() + 12.0 + dy}), T);
        play(&mut h);
        let now = at();
        assert!((now.top() - if dy < 0.0 { top } else { top + dy }).abs() < 1.0, "it {says}: {now:?}");
        assert!(now.left() < r.left(), "it moved: {now:?}");
    }
}

#[test]
fn the_back_key_of_a_screen_over_the_whole_window_is_beside_the_window_buttons() {
    let mut h = integrated();
    for (command, back) in [("dialog.export", "export:back"), ("dialog.import", "import:back")] {
        h.app.run(command, json!({})).unwrap();
        h.settle(T);
        assert!(widget(&h, back).left() > 70.0, "{back}: {:?}", widget(&h, back));
        h.app.ui.dialog = None;
        h.settle(T);
    }
}
