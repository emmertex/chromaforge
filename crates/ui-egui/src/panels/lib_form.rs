//! The new look's form for Library's right panel and Import's settings: one wide label column, every
//! field starting on the same line, sunken cards that hold the rows. Drawn only when the look is on
//! (`look::dense`); Classic and Modern keep their own layouts.
//!
//! A column that uses it adds no margin of its own: the card spans the column less one step on each
//! side, and rows find the label column from the column's width ([`Form::of`]).

use egui::{Align, Layout, Rect, Sense, Ui, UiBuilder, pos2, vec2};

use crate::look::{self, Cols, Draw, Style};

/// The label column at the picture's width (450), in points.
pub const LABEL_W: f32 = 114.0;

/// The label column for a panel `width` wide: the picture's 114 down to 318, narrower below.
pub fn label_w(width: f32) -> f32 {
    if !width.is_finite() {
        return LABEL_W;
    }
    (LABEL_W - (300.0 - width).max(0.0) * 0.5).max(70.0)
}

/// The columns of the form a `Ui` draws in.
#[derive(Clone, Copy)]
pub struct Form {
    pub s: &'static Style,
    pub cols: Cols,
    /// The column's left edge.
    pub left: f32,
}

impl Form {
    pub fn of(ui: &Ui) -> Form {
        let s = look::style_of(ui);
        let r = ui.max_rect();
        Form { s, cols: s.cols_with(r.width(), label_w(r.width())), left: r.left() }
    }

    /// The control column of a row that starts at `top`, `h` high.
    pub fn control(&self, top: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(self.left + self.cols.control_x, top), vec2(self.cols.control_w, h))
    }

    /// The whole inside of the column, margin to margin, for a row that has no label.
    pub fn whole(&self, top: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(self.left + self.cols.margin, top), vec2(self.cols.width - 2.0 * self.cols.margin, h))
    }
}

/// `Some` while the new look is on.
pub fn on(ui: &Ui) -> Option<&'static Style> {
    look::dense(ui)
}

/// A sunken card that holds rows, with its group name at the head of the control column when it has
/// one. Rows end with a step of space, which is the card's bottom edge. Four points of space follow it.
pub fn card<R>(ui: &mut Ui, name: Option<&str>, add: impl FnOnce(&mut Ui) -> R) -> R {
    card_tabbed(ui, name, None, add).1
}

/// A card under tabs (`tabs`: an id, the (label, widget key) of each and the chosen one): the tab that was clicked, and what `add` gave.
/// The chosen tab opens into the card.
pub fn card_tabbed<R>(
    ui: &mut Ui,
    name: Option<&str>,
    tabs: Option<(&str, &[(&str, &str)], usize)>,
    add: impl FnOnce(&mut Ui) -> R,
) -> (Option<usize>, R) {
    let f = Form::of(ui);
    let g = f.s.grid;
    let panel = ui.max_rect();
    if tabs.is_some() {
        ui.add_space(g.control_h);
    }
    let place = ui.painter().add(egui::Shape::Noop);
    let top = ui.cursor().top();
    let mut clicked = None;
    if let Some((id, names, chosen)) = tabs {
        let from_to = [panel.left() + g.step, panel.right() - g.step];
        let translated: Vec<&str> = names.iter().map(|(label, _)| crate::i18n::tr(label)).collect();
        clicked = crate::look::parts::tabs(ui, from_to, top, id, &translated, chosen);
        for ((_, key), cell) in names.iter().zip(Draw::of(ui).tab_cells(from_to, top, names.len())) {
            crate::widgets::register(ui.ctx(), format!("{id}:{key}"), cell);
        }
    }
    let head = if name.is_some() { g.caption_first - g.step } else { g.step };
    let out = ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        ui.add_space(head);
        add(ui)
    });
    let bottom = out.response.rect.bottom();
    let tray = Rect::from_min_max(pos2(panel.left() + g.step, top), pos2(panel.right() - g.step, bottom));
    let d = Draw::of(ui);
    let radius = if tabs.is_some() { egui::CornerRadius { nw: 0, ne: 0, ..d.round() } } else { d.round() };
    ui.painter().set(place, crate::look::paint::face(ui.painter(), tray, radius, &f.s.tray));
    if let Some(name) = name {
        d.caption(&f.cols, panel.left(), top, crate::i18n::tr(name));
    }
    ui.add_space(g.divide - 2.0 * g.step);
    (clicked, out.inner)
}

/// `text` cut at its end with "…" so that it fits `room` (as `measure` measures text).
pub fn cut_end(text: &str, room: f32, measure: impl Fn(&str) -> f32) -> String {
    if measure(text) <= room {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    for n in (1..chars.len()).rev() {
        let head: String = chars.iter().take(n).collect();
        let candidate = format!("{}…", head.trim_end());
        if measure(&candidate) <= room {
            return candidate;
        }
    }
    "…".to_string()
}

/// A path (or a line holding one) cut in its middle with "…" so that it fits `room`: its drive or first folder
/// stays at the head, and as much of the end as fits stays at the tail ("E:/…/2026/Weddings").
pub fn cut_path(text: &str, room: f32, measure: impl Fn(&str) -> f32) -> String {
    if measure(text) <= room {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    // the head ends at the first separator that follows the drive or first name
    let head_end = chars.iter().position(|c| *c == '/' || *c == '\\').map_or(0, |i| i + 1);
    let head: String = chars.iter().take(head_end).collect();
    for start in 0..chars.len() {
        if start < head_end {
            continue;
        }
        let tail: String = chars.iter().skip(start).collect();
        let candidate = format!("{head}…{tail}");
        if measure(&candidate) <= room {
            return candidate;
        }
    }
    cut_end(text, room, measure)
}

/// A sunken field of the look with the shared text field drawn inside it, frameless: `field` is the text field
/// (its hint, id and width are the caller's), `lines` how many lines the box holds. The face follows the focus.
pub fn text_in(ui: &mut Ui, rect: Rect, field: crate::text_field::TextField<'_>, widget: &str, lines: usize) -> crate::text_field::TextFieldResponse {
    let s = look::style_of(ui);
    let g = s.grid;
    let d = Draw::of(ui);
    let state = if ui.memory(|m| m.has_focus(crate::text_field::id(widget))) {
        look::State::Focused
    } else if ui.rect_contains_pointer(rect) {
        look::State::Hover
    } else {
        look::State::Normal
    };
    d.face(rect, d.round(), s.field.at(state));
    let inset = vec2(g.pad, if lines > 1 { g.step } else { 0.0 });
    let inner = rect.shrink2(inset);
    let layout = if lines > 1 { Layout::top_down(Align::Min) } else { Layout::left_to_right(Align::Center) };
    // (a child that is not allocated in `ui`: a scope would move the cursor to where its contents end)
    let mut child = ui.new_child(UiBuilder::new().max_rect(inner).layout(layout));
    let field = field.frame(false).margin(egui::Margin::ZERO).width(inner.width());
    let field = if lines > 1 { field.rows(lines) } else { field };
    field.show(&mut child)
}

/// A row whose control column holds something that flows (chips) and so has no height known in advance: `add` draws
/// in the control column from the top; the row is as tall as what it drew. `label` stands on the first line.
pub fn flow<R>(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let f = Form::of(ui);
    let g = f.s.grid;
    let top = ui.cursor().top();
    if !label.is_empty() {
        Draw::of(ui).label(&f.cols, f.left, top + g.control_h / 2.0, label, f.s.ink);
    }
    let room = Rect::from_min_size(pos2(f.left + f.cols.control_x, top), vec2(f.cols.control_w, 4000.0));
    let mut child = ui.new_child(UiBuilder::new().max_rect(room).layout(Layout::top_down(Align::Min)));
    child.spacing_mut().item_spacing = vec2(g.step, g.step);
    let out = add(&mut child);
    let used = (child.min_rect().bottom() - top).max(g.control_h);
    ui.allocate_exact_size(vec2(f.cols.width, used), Sense::hover());
    ui.add_space(g.step);
    out
}

/// One row of the form: `label` right aligned in the label column, and `add` draws the control in the
/// control column (`rect`). `h` is the row's height; a step of space follows it.
pub fn row<R>(ui: &mut Ui, label: &str, h: f32, add: impl FnOnce(&mut Ui, Rect) -> R) -> R {
    let gap = look::style_of(ui).grid.step;
    row_gap(ui, label, h, gap, add)
}

/// [`row`] with `gap` of space after it (the step keys stand a little closer).
pub fn row_gap<R>(ui: &mut Ui, label: &str, h: f32, gap: f32, add: impl FnOnce(&mut Ui, Rect) -> R) -> R {
    let f = Form::of(ui);
    let g = f.s.grid;
    let (rect, _) = ui.allocate_exact_size(vec2(f.cols.width, h), Sense::hover());
    let rect = Rect::from_min_size(pos2(f.left, rect.top()), rect.size());
    if !label.is_empty() {
        // (level with the row's own line: a field shorter than a key has its label up with it)
        Draw::of(ui).label(&f.cols, rect.left(), rect.top() + h.min(g.control_h) / 2.0, crate::i18n::tr(label), f.s.ink);
    }
    let control = f.control(rect.top(), h);
    let out = control_ui(ui, control, add);
    ui.add_space(gap);
    out
}

/// A row that has no label: `add` draws across the column, margin to margin.
pub fn bare<R>(ui: &mut Ui, h: f32, add: impl FnOnce(&mut Ui, Rect) -> R) -> R {
    let f = Form::of(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(f.cols.width, h), Sense::hover());
    let whole = f.whole(rect.top(), h);
    let out = control_ui(ui, whole, add);
    ui.add_space(f.s.grid.step);
    out
}

/// `add` in a child `Ui` that fills `rect` (centred on the line, left to right).
pub fn control_ui<R>(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui, Rect) -> R) -> R {
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::left_to_right(Align::Center)));
    child.spacing_mut().item_spacing = vec2(0.0, 0.0);
    add(&mut child, rect)
}

/// A section's title bar at the top of `ui`'s cursor: its rectangle, `grid.header_h` high.
pub fn header_rect(ui: &mut Ui) -> Rect {
    let h = look::style_of(ui).grid.header_h;
    ui.allocate_exact_size(vec2(ui.max_rect().width(), h), Sense::hover()).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_label_column_is_the_pictures_from_318_up_and_narrower_below() {
        assert_eq!(label_w(450.0), 114.0);
        assert_eq!(label_w(318.0), 114.0);
        assert!(label_w(250.0) < 114.0 && label_w(250.0) >= 70.0);
        assert_eq!(label_w(f32::NAN), 114.0);
    }
}
