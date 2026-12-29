use egui::{CursorIcon, Key, Rect, Sense};
use serde_json::json;

use crate::LccApp;
use crate::state::{RightPanel, ViewMode};

pub(crate) const TAP: f64 = 0.4;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpaceHand {
    since: f64,

    used: bool,
}

pub(crate) fn tool_owns_pointer(app: &LccApp) -> bool {
    let panel = !app.ui.fullscreen && matches!(app.ui.right, RightPanel::Masking | RightPanel::Remove | RightPanel::RedEye);
    let picker =
        matches!(app.ui.tool.as_str(), "wbPicker" | "fringe" | "colorRange" | "pointColor" | "maskPointColor" | "maskRecolor" | "maskRecolorFrom")
            || app.ui.tool.starts_with("tat:");
    // (not on the Export tab, whose Space is its own zoom toggle)
    app.ui.module != crate::module::ModuleId::Export
        && app.ui.view == ViewMode::Detail
        && !crate::slideshow_show::full_screen_playing(app)
        && app.session.active().is_some()
        && (panel || picker)
}

pub(crate) fn begin(app: &mut LccApp, ctx: &egui::Context) -> bool {
    if !tool_owns_pointer(app) {
        return false;
    }

    let (now, busy) = ctx.input(|i| (i.time, i.pointer.any_down()));
    if !busy && app.space_hand.is_none() {
        app.space_hand = Some(SpaceHand { since: now, used: false });
    }
    true
}

pub(crate) fn mark_used(app: &mut LccApp) {
    if let Some(hand) = app.space_hand.as_mut() {
        hand.used = true;
    }
}

pub(crate) fn tick(app: &mut LccApp, ctx: &egui::Context) {
    let Some(mut hand) = app.space_hand else { return };
    let (held, pointer, now) = ctx.input(|i| (i.key_down(Key::Space), i.pointer.any_down(), i.time));
    hand.used |= pointer;
    let tool = tool_owns_pointer(app) && app.ui.dialog.is_none();

    if tool && (held || pointer) {
        app.space_hand = Some(hand);
        return;
    }
    app.space_hand = None;
    if tool && !hand.used && now - hand.since <= TAP {
        let _ = app.run("view.zoomToggle", json!({"space": true}));
    }
}

pub(crate) fn interact(app: &mut LccApp, ui: &mut egui::Ui, canvas: Rect, main: (Rect, Rect), before: Option<(Rect, Rect)>) {
    if app.space_hand.is_none() {
        return;
    }
    let resp = ui.interact(canvas, egui::Id::new("loupe-hand"), Sense::click_and_drag());
    crate::widgets::register(ui.ctx(), "loupe:hand", canvas);
    let at = resp.interact_pointer_pos().or(resp.hover_pos());
    let (pane, img) = match (before, at) {
        (Some((pane, img)), Some(q)) if pane.contains(q) => (pane, img),
        _ => main,
    };
    if resp.is_pointer_button_down_on()
        && let Some(hand) = app.space_hand.as_mut()
    {
        hand.used = true;
    }
    let zoomed = crate::panels::detail::zoomed(img, pane);
    crate::panels::detail::click_zoom_and_pan(app, &resp, img, pane);
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(match (zoomed, resp.dragged()) {
            (true, true) => CursorIcon::Grabbing,
            (true, false) => CursorIcon::Grab,
            (false, _) => CursorIcon::ZoomIn,
        });
    }
}
