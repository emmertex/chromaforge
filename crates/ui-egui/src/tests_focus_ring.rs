//! The control with the keyboard focus carries an outline.

use std::time::Duration;

use serde_json::json;

use crate::focus_ring::drawn;
use crate::headless::Headless;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);

fn ask(h: &mut Headless, method: &str, params: serde_json::Value) {
    let r = h.request(method, params, T);
    assert_eq!(r["ok"], true, "{method}: {r}");
    h.step();
    h.step();
}

fn rule_editor_with_a_date_rule() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    h.settle(SETTLE);
    ask(&mut h, "engine.execute", json!({"command": "dialog.smartAlbum", "params": {"name": "Ring"}}));
    h.settle(SETTLE);
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &mut h.app.ui.dialog else { panic!("the rule editor is open") };
    *rules = serde_json::from_value(json!({"rules": [{"field": "captureDate", "op": "is", "value": "2026-01-20"}]})).expect("rules");
    h.settle(SETTLE);
    h
}

fn widget(h: &Headless, id: &str) -> egui::Rect {
    let found = h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
    let Some(rect) = found else { panic!("{id} is on screen") };
    rect
}

/// Tabs until the outline is around `id`.
fn tab_to(h: &mut Headless, id: &str) {
    for _ in 0..80 {
        ask(h, "ui.key", json!({"key": "Tab"}));
        let target = widget(h, id);
        if drawn(&h.view.ctx).is_some_and(|(_, r)| target.contains(r.center())) {
            return;
        }
    }
    panic!("Tab reaches {id} and outlines it");
}

#[test]
fn a_tabbed_to_calendar_button_is_outlined() {
    let mut h = rule_editor_with_a_date_rule();
    tab_to(&mut h, "datePicker:rules-0");
    let (id, _) = drawn(&h.view.ctx).unwrap();
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(id), "the outline is on the control that has the focus");
}

#[test]
fn every_control_tab_reaches_in_the_rule_editor_is_outlined() {
    let mut h = rule_editor_with_a_date_rule();
    let mut outlined = std::collections::HashSet::new();
    for _ in 0..40 {
        ask(&mut h, "ui.key", json!({"key": "Tab"}));
        let ctx = &h.view.ctx;
        let Some(focused) = ctx.memory(|m| m.focused()) else { continue };
        if egui::TextEdit::load_state(ctx, focused).is_some() {
            continue;
        }
        assert_eq!(drawn(ctx).map(|(id, _)| id), Some(focused), "a focused control is outlined");
        outlined.insert(focused);
    }
    assert!(outlined.len() >= 6, "the walk met the dialog's buttons and dropdowns: {}", outlined.len());
}

#[test]
fn a_pointer_press_puts_the_outline_away_until_a_key_brings_it_back() {
    // a slider takes the focus from a click, and keeps the arrows that nudge it for itself
    let mut h = develop();
    h.settle(SETTLE);
    let track = widget(&h, "slider:light.exposure").center();
    ask(&mut h, "ui.click", json!({"x": track.x, "y": track.y}));
    h.settle(SETTLE);
    let slider = h.view.ctx.memory(|m| m.focused());
    assert!(slider.is_some(), "the slider has the focus");
    assert_eq!(drawn(&h.view.ctx), None, "a press puts the outline away");
    arrow(&mut h, "ArrowUp", false);
    assert_eq!(drawn(&h.view.ctx).map(|d| d.0), slider, "a key brings it back");
}

/// Tabs and Shift+Tabs, and asks that each control reached is wholly in view.
fn every_focused_control_is_in_view(h: &mut Headless) {
    let mut met = 0;
    for shift in [false, true] {
        for press in 0..60 {
            ask(h, "ui.key", json!({"key": "Tab", "shift": shift}));
            h.settle(SETTLE);
            let ctx = &h.view.ctx;
            let Some(r) = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)) else { continue };
            met += 1;
            let (seen, rect) = (r.interact_rect, r.rect);
            assert!(
                seen.width() >= rect.width() - 1.0 && seen.height() >= rect.height() - 1.0,
                "press {press} (shift {shift}): {rect:?} shows only {seen:?}"
            );
        }
    }
    assert!(met > 40, "Tab reached controls: {met}");
}

fn short_window() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 520.0], 1.0);
    h.settle(SETTLE);
    h
}

#[test]
fn tab_scrolls_a_settings_page_to_the_focused_control() {
    let mut h = short_window();
    ask(&mut h, "engine.execute", json!({"command": "app.settings", "params": {"tab": "general"}}));
    h.settle(SETTLE);
    every_focused_control_is_in_view(&mut h);
}

#[test]
fn tab_scrolls_a_long_dialog_to_the_focused_control() {
    let mut h = short_window();
    ask(&mut h, "engine.execute", json!({"command": "dialog.smartAlbum", "params": {"name": "Long"}}));
    h.settle(SETTLE);
    let Some(crate::state::Dialog::SmartRules { rules, .. }) = &mut h.app.ui.dialog else { panic!("the rule editor is open") };
    let rule = json!({"field": "captureDate", "op": "is", "value": "2026-01-20"});
    *rules = serde_json::from_value(json!({"rules": vec![rule; 14]})).expect("rules");
    h.settle(SETTLE);
    every_focused_control_is_in_view(&mut h);
}

/// The grid's cells, top left first.
fn place(h: &Headless) -> Vec<egui::Rect> {
    let mut cells: Vec<_> = h.app.widgets.iter().filter(|(w, _)| w.starts_with("thumb:")).map(|(_, r)| *r).collect();
    cells.sort_by(|a, b| (a.top(), a.left()).partial_cmp(&(b.top(), b.left())).expect("finite"));
    cells
}

#[test]
fn tabbing_the_bars_around_the_grid_leaves_the_grid_where_it_is() {
    let mut h = short_window();
    h.app.ui.settings.keymap_set = crate::shortcuts::KeymapSet::Alternative;
    ask(&mut h, "engine.execute", json!({"command": "view.photoGrid"}));
    h.settle(SETTLE);
    let before = place(&h);
    assert!(!before.is_empty(), "the grid shows photos: {:?}", h.app.widgets);
    // the footer's buttons and then the filter bar's come before the grid's own badges in the tab order
    for press in 0..450 {
        ask(&mut h, "ui.key", json!({"key": "Tab"}));
        h.settle(SETTLE);
        assert_eq!(place(&h).first(), before.first(), "press {press} moved the grid");
        let last = widget(&h, "dropdown:filterPresets");
        let focused = h.view.ctx.memory(|m| m.focused()).and_then(|id| h.view.ctx.read_response(id));
        if focused.is_some_and(|r| last.contains(r.rect.center()) && r.rect.height() <= last.height() + 1.0) {
            return;
        }
    }
    panic!("Tab reaches the end of the filter bar");
}

fn develop() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    h.app.ui.settings.keymap_set = crate::shortcuts::KeymapSet::Alternative;
    h.settle(SETTLE);
    ask(&mut h, "engine.execute", json!({"command": "module.develop"}));
    ask(&mut h, "ui.set", json!({"leftPanel": true}));
    h.settle(SETTLE);
    h
}

fn focus(h: &mut Headless, id: egui::Id) {
    h.view.ctx.memory_mut(|m| m.request_focus(id));
    h.settle(SETTLE);
    assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(id), "the bar takes the focus");
}

fn arrow(h: &mut Headless, key: &str, shift: bool) {
    ask(h, "ui.key", json!({"key": key, "shift": shift}));
    h.settle(SETTLE);
}

#[test]
fn arrows_move_a_focused_side_panel_edge_and_shift_sizes_both() {
    let mut h = develop();
    let photo = h.app.session.selection.active;
    for (panel, wider, narrower) in [("left_panel", "ArrowRight", "ArrowLeft"), ("right_panel", "ArrowLeft", "ArrowRight")] {
        let id = egui::Id::new(panel).with("__resize");
        focus(&mut h, id);
        let widths = |h: &Headless| (widget(h, "panel:left_panel").width(), widget(h, "panel:right_panel").width());
        let pick = |w: (f32, f32)| if panel == "left_panel" { (w.0, w.1) } else { (w.1, w.0) };
        let (own, other) = pick(widths(&h));
        arrow(&mut h, wider, false);
        assert_eq!(pick(widths(&h)), (own + 10.0, other), "{panel}: an arrow sizes this side only");
        arrow(&mut h, narrower, false);
        arrow(&mut h, narrower, false);
        assert_eq!(pick(widths(&h)), (own - 10.0, other), "{panel}: and narrows it");
        arrow(&mut h, wider, true);
        assert_eq!(pick(widths(&h)), (own, own), "{panel}: Shift+arrow gives both the width, one step on");
        assert_eq!(h.view.ctx.memory(|m| m.focused()), Some(id), "{panel}: the focus stays on the bar");
    }
    assert_eq!(h.app.session.selection.active, photo, "the arrows did not change the photo");
}

#[test]
fn arrows_move_the_focused_filmstrip_edge() {
    let mut h = develop();
    let photo = h.app.session.selection.active;
    focus(&mut h, egui::Id::new("filmstrip-resize"));
    let height = h.app.ui.film_height();
    arrow(&mut h, "ArrowUp", false);
    assert_eq!(h.app.ui.film_height(), height + 10.0);
    arrow(&mut h, "ArrowDown", false);
    arrow(&mut h, "ArrowDown", false);
    assert_eq!(h.app.ui.film_height(), height - 10.0);
    assert_eq!(h.app.session.selection.active, photo);
}

#[test]
fn arrows_move_the_focused_export_column_edge() {
    let mut h = develop();
    ask(&mut h, "engine.execute", json!({"command": "module.export"}));
    h.settle(SETTLE);
    focus(&mut h, egui::Id::new("export-module-resize"));
    let edge = |h: &Headless| widget(h, "handle:export:column").center().x;
    let at = edge(&h);
    arrow(&mut h, "ArrowLeft", false);
    assert_eq!(edge(&h), at - 10.0);
    arrow(&mut h, "ArrowRight", false);
    assert_eq!(edge(&h), at);
}

#[test]
fn every_control_tab_reaches_in_the_main_window_is_outlined() {
    for view in ["module.library", "module.develop"] {
        let mut h = develop();
        ask(&mut h, "engine.execute", json!({"command": view}));
        h.settle(SETTLE);
        let mut outlined = std::collections::HashSet::new();
        for press in 0..300 {
            ask(&mut h, "ui.key", json!({"key": "Tab"}));
            h.settle(SETTLE);
            let ctx = &h.view.ctx;
            let Some(focused) = ctx.memory(|m| m.focused()) else { continue };
            if egui::TextEdit::load_state(ctx, focused).is_some() || crate::canvas_keys::has_focus(ctx) {
                assert_eq!(drawn(ctx), None, "{view}: a text box and a handle on the photo show focus their own way");
                continue;
            }
            let Some(r) = ctx.read_response(focused) else { continue };
            if !r.enabled() || !r.interact_rect.is_positive() {
                continue;
            }
            assert_eq!(drawn(ctx).map(|(id, _)| id), Some(focused), "{view}, press {press}: {:?} is outlined", r.rect);
            outlined.insert(focused);
        }
        assert!(outlined.len() > 60, "{view}: the walk met the window's controls: {}", outlined.len());
    }
}

#[test]
fn the_outline_is_painted_in_the_selection_colour_around_the_focused_control() {
    let mut h = rule_editor_with_a_date_rule();
    tab_to(&mut h, "datePicker:rules-0");
    let colour = h.view.ctx.global_style().visuals.selection.stroke.color;
    let target = widget(&h, "datePicker:rules-0");
    let painted = h.view.painted_shapes().into_iter().any(|shape| match shape {
        egui::epaint::Shape::Rect(r) => {
            r.stroke.width == 2.0 && r.stroke.color == colour && r.rect.contains_rect(target) && r.rect.width() < target.width() + 8.0
        }
        _ => false,
    });
    assert!(painted, "an outline is painted around {target:?}");
}

/// A list inside a list, the control to reach at the bottom of the inner one, itself below the outer one's fold.
#[test]
fn a_control_in_a_list_inside_a_list_is_scrolled_into_both() {
    use crate::widgets::FollowFocus as _;
    let ctx = egui::Context::default();
    let target = egui::Id::new("nested-target");
    let frame = |ask_focus: bool| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| {
            egui::ScrollArea::vertical().id_salt("outer").max_height(150.0).show_following(ui, |ui| {
                ui.add_space(300.0);
                egui::ScrollArea::vertical().id_salt("inner").max_height(60.0).show_following(ui, |ui| {
                    ui.add_space(200.0);
                    let (_, rect) = ui.allocate_space(egui::vec2(100.0, 20.0));
                    let r = ui.interact(rect, target, egui::Sense::click());
                    if ask_focus {
                        r.request_focus();
                    }
                });
                ui.add_space(300.0);
            });
        });
        out.textures_delta.clear();
    };
    frame(false);
    frame(true);
    for _ in 0..30 {
        frame(false);
    }
    let r = ctx.read_response(target).expect("the control");
    assert!(r.interact_rect.height() >= r.rect.height() - 1.0, "shows {:?} of {:?}", r.interact_rect, r.rect);
}

#[test]
fn arrows_move_a_focused_pane_grip() {
    let mut h = develop();
    let grip = "paneGrip:presets";
    for _ in 0..300 {
        ask(&mut h, "ui.key", json!({"key": "Tab"}));
        h.settle(SETTLE);
        let target = widget(&h, grip);
        let on_it = h.view.ctx.memory(|m| m.focused()).and_then(|id| h.view.ctx.read_response(id)).is_some_and(|r| r.rect == target);
        if on_it {
            let top = widget(&h, grip).top();
            arrow(&mut h, "ArrowUp", false);
            assert_eq!(widget(&h, grip).top(), top - 10.0);
            arrow(&mut h, "ArrowDown", false);
            assert_eq!(widget(&h, grip).top(), top);
            return;
        }
    }
    panic!("Tab reaches {grip}");
}

/// Frames of bare egui with `add` in them, each told whether to move the focus.
fn frames(ctx: &egui::Context, events: Vec<egui::Event>, add: impl FnMut(&mut egui::Ui)) {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 400.0));
    let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
    let mut out = ctx.run_ui(input, add);
    out.textures_delta.clear();
}

fn target_in(ui: &mut egui::Ui, id: egui::Id, ask_focus: bool) {
    let (_, rect) = ui.allocate_space(egui::vec2(100.0, 20.0));
    let r = ui.interact(rect, id, egui::Sense::click());
    if ask_focus {
        r.request_focus();
    }
}

/// A list below another, scrolled so that its contents reach up under the first: following the focus in the first one
/// leaves it where it was.
#[test]
fn a_neighbouring_list_stays_where_it_is() {
    use crate::widgets::FollowFocus as _;
    let ctx = egui::Context::default();
    let target = egui::Id::new("neighbour-target");
    let mut below = 0.0;
    let mut frame = |ask_focus: bool, set: Option<f32>| {
        frames(&ctx, Vec::new(), |ui| {
            egui::ScrollArea::vertical().id_salt("above").max_height(100.0).show_following(ui, |ui| {
                ui.add_space(200.0);
                target_in(ui, target, ask_focus);
            });
            let mut area = egui::ScrollArea::vertical().id_salt("below").max_height(100.0);
            if let Some(y) = set {
                area = area.vertical_scroll_offset(y);
            }
            below = area
                .show_following(ui, |ui| {
                    ui.allocate_space(egui::vec2(100.0, 1000.0));
                })
                .state
                .offset
                .y;
        });
        below
    };
    frame(false, Some(300.0));
    frame(false, None);
    frame(true, None);
    let mut now = 0.0;
    for _ in 0..10 {
        now = frame(false, None);
    }
    assert_eq!(now, 300.0);
}

/// A list taller than the one around it: the control near its bottom is what comes into view, not the list's top.
#[test]
fn a_control_in_a_list_taller_than_the_one_around_it_is_scrolled_into_view() {
    use crate::widgets::FollowFocus as _;
    let ctx = egui::Context::default();
    let target = egui::Id::new("tall-target");
    let frame = |ask_focus: bool| {
        frames(&ctx, Vec::new(), |ui| {
            egui::ScrollArea::vertical().id_salt("outer").max_height(100.0).show_following(ui, |ui| {
                ui.add_space(50.0);
                egui::ScrollArea::vertical().id_salt("inner").max_height(300.0).min_scrolled_height(300.0).show_following(ui, |ui| {
                    ui.add_space(130.0);
                    target_in(ui, target, ask_focus);
                    ui.add_space(600.0);
                });
                ui.add_space(400.0);
            });
        });
    };
    frame(false);
    frame(true);
    for _ in 0..30 {
        frame(false);
    }
    let r = ctx.read_response(target).expect("the control");
    assert!(r.interact_rect.height() >= r.rect.height() - 1.0, "shows {:?} of {:?}", r.interact_rect, r.rect);
}

/// Focus that a press moves scrolls nothing.
#[test]
fn a_press_never_scrolls() {
    use crate::widgets::FollowFocus as _;
    let ctx = egui::Context::default();
    let target = egui::Id::new("pressed-target");
    let press = |pressed| egui::Event::PointerButton {
        pos: egui::pos2(10.0, 10.0),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: egui::Modifiers::NONE,
    };
    let mut offset = 0.0;
    let mut frame = |events, ask_focus| {
        frames(&ctx, events, |ui| {
            let list = egui::ScrollArea::vertical().max_height(100.0).show_following(ui, |ui| {
                ui.add_space(200.0);
                target_in(ui, target, ask_focus);
            });
            offset = list.state.offset.y;
        });
        offset
    };
    frame(Vec::new(), false);
    frame(vec![egui::Event::PointerMoved(egui::pos2(10.0, 10.0)), press(true)], true);
    let mut now = frame(Vec::new(), false);
    for _ in 0..5 {
        now = frame(vec![press(false)], false);
    }
    assert_eq!(now, 0.0);
}

#[test]
fn an_arrow_at_a_limit_goes_no_further_and_keeps_a_grips_saved_height() {
    let mut h = develop();
    focus(&mut h, egui::Id::new("left_panel").with("__resize"));
    for _ in 0..80 {
        arrow(&mut h, "ArrowLeft", false);
    }
    assert_eq!(widget(&h, "panel:left_panel").width(), crate::state::LEFT_WIDTH.min);
    // a height saved on a taller window, more than this one has room for
    h.app.ui.settings.pane_heights.insert("presets".into(), 9000.0);
    h.settle(SETTLE);
    for _ in 0..300 {
        ask(&mut h, "ui.key", json!({"key": "Tab"}));
        h.settle(SETTLE);
        let target = widget(&h, "paneGrip:presets");
        let on_it = h.view.ctx.memory(|m| m.focused()).and_then(|id| h.view.ctx.read_response(id)).is_some_and(|r| r.rect == target);
        if on_it {
            arrow(&mut h, "ArrowDown", false);
            assert_eq!(h.app.ui.settings.pane_heights.get("presets"), Some(&9000.0));
            return;
        }
    }
    panic!("Tab reaches the grip");
}

/// A list in a popup opened from inside another list is not part of the list underneath.
#[test]
fn a_list_in_a_popup_leaves_the_list_underneath_where_it_is() {
    use crate::widgets::FollowFocus as _;
    let ctx = egui::Context::default();
    let target = egui::Id::new("popup-target");
    let mut offset = 0.0;
    let mut frame = |ask_focus: bool| {
        frames(&ctx, Vec::new(), |ui| {
            let under = egui::ScrollArea::vertical().id_salt("under").max_height(100.0).show_following(ui, |ui| {
                egui::Area::new(egui::Id::new("popup")).fixed_pos(egui::pos2(0.0, 250.0)).show(ui.ctx(), |ui| {
                    egui::ScrollArea::vertical().max_height(100.0).show_following(ui, |ui| target_in(ui, target, ask_focus));
                });
                ui.add_space(1000.0);
            });
            offset = under.state.offset.y;
        });
        offset
    };
    frame(false);
    frame(false);
    frame(true);
    let mut now = 0.0;
    for _ in 0..10 {
        now = frame(false);
    }
    assert_eq!(now, 0.0);
}

/// A list that had the control in view already doesn't pull it back when the list is scrolled afterwards.
#[test]
fn scrolling_away_from_a_control_that_was_in_view_stays() {
    use crate::widgets::FollowFocus as _;
    let ctx = egui::Context::default();
    let target = egui::Id::new("visible-target");
    let frame = |ask_focus: bool, set: Option<f32>| {
        let mut offset = 0.0;
        frames(&ctx, Vec::new(), |ui| {
            let mut area = egui::ScrollArea::vertical().max_height(100.0);
            if let Some(y) = set {
                area = area.vertical_scroll_offset(y);
            }
            let out = area.show_following(ui, |ui| {
                target_in(ui, target, ask_focus);
                ui.add_space(1000.0);
            });
            offset = out.state.offset.y;
        });
        offset
    };
    frame(false, None);
    frame(true, None);
    frame(false, None);
    frame(false, Some(300.0));
    let mut now = 0.0;
    for _ in 0..10 {
        now = frame(false, None);
    }
    assert_eq!(now, 300.0);
}
