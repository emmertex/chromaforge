//! The window shell of the new look: a header bar with the title and a close key, a body inset by one gutter,
//! and (in `panels::dialogs`) keys of one size at the foot, the default one blue. Everything reads its sizes
//! from [`crate::look::style`]; the shell is on when the Compact - Dense layout is.

use egui::{Align, CornerRadius, Margin, Rect, Sense, Ui, pos2, vec2};

use crate::icons::Icon;
use crate::look::{self, Draw, Face};

/// Paints the header bar in `bar`: the title (15 pt) at the left, a close key at the right when `close` is
/// given (its widget id), and the seam under it. Returns whether the close key was pressed.
fn paint_bar(ui: &mut Ui, bar: Rect, title: &str, close: Option<&str>) -> bool {
    let s = look::style_of(ui);
    let g = &s.grid;
    // the close key: out of the Tab order (Esc closes), reachable by the pointer and by screen readers
    let side = g.header_h - 2.0 * g.step;
    let key = Rect::from_center_size(pos2(bar.right() - g.gutter - side / 2.0 + g.step, bar.center().y), vec2(side, side));
    let resp = close.map(|id| {
        let r = ui.interact(key, ui.id().with(("look-close", id)), Sense::CLICK);
        r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, crate::i18n::tr("Close").to_string()));
        crate::widgets::register(ui.ctx(), id, key);
        r
    });
    let d = Draw::of(ui);
    let face = Face { under: egui::Color32::TRANSPARENT, ..s.header.normal };
    d.face(bar, CornerRadius { nw: g.radius.saturating_sub(1), ne: g.radius.saturating_sub(1), sw: 0, se: 0 }, &face);
    d.block(Rect::from_min_size(bar.left_bottom(), vec2(bar.width(), g.line)), s.seam);
    let text = look::parts::Text { size: s.text.window, ..d.body() };
    let shown = crate::i18n::tr(title).to_string();
    let room_right = if resp.is_some() { key.left() - g.step } else { bar.right() - g.gutter };
    let room = Rect::from_min_max(pos2(bar.left() + g.gutter, bar.top()), pos2(room_right, bar.bottom()));
    let placed = d.text(room, Align::Min, bar.center().y, text, &shown);
    crate::widgets::register(ui.ctx(), "dialog:title", placed.rect.expand2(vec2(0.0, 3.0)));
    let Some(resp) = resp else { return false };
    if resp.hovered() || resp.is_pointer_button_down_on() {
        d.face(key, d.round(), if resp.is_pointer_button_down_on() { &s.key.pressed } else { &s.key.hover });
    }
    d.icon(key.center(), g.icon, Icon::Close, if resp.hovered() { s.ink } else { s.icon });
    resp.clicked()
}

/// The header across a dialog window's width (the window has no margin of its own). Returns whether the close
/// key was pressed. Ids: `dialog:title`, `dialog:close`.
pub fn title_bar(ui: &mut Ui, title: &str) -> bool {
    let s = look::style_of(ui);
    let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width().max(1.0), s.grid.header_h), Sense::hover());
    paint_bar(ui, bar, title, Some("dialog:close"))
}

/// The header of a tool window whose frame ([`crate::dialog_frame::card_frame`]) has a margin on the sides and
/// none on top: the bar reaches out over the margin to the window's edges, then one gutter of space follows.
pub fn card_bar(ui: &mut Ui, title: &str, close: Option<&str>) -> bool {
    let s = look::style_of(ui);
    let g = &s.grid;
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width().max(1.0), g.header_h), Sense::hover());
    let bar = Rect::from_min_max(pos2(row.left() - g.gutter, row.top()), pos2(row.right() + g.gutter, row.bottom()));
    let pressed = paint_bar(ui, bar, title, close);
    ui.add_space(g.gutter - ui.spacing().item_spacing.y.min(g.gutter));
    pressed
}

/// The body of a dialog window: inset by one gutter on every side.
pub fn body_frame(ui: &mut Ui, add: &mut dyn FnMut(&mut Ui)) {
    let gutter = look::style_of(ui).grid.gutter;
    egui::Frame::new().inner_margin(Margin::same(gutter as i8)).show(ui, |ui| add(ui));
}

/// The frame of a tool window in the new look: the window's own, with a gutter on the sides and below.
pub fn card_look_frame(ctx: &egui::Context) -> egui::Frame {
    let s = look::style_ctx(ctx);
    let gutter = s.grid.gutter as i8;
    look::rows::window_frame(s).inner_margin(Margin { left: gutter, right: gutter, top: 0, bottom: gutter })
}
