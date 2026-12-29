//! Rows for the panels the new look draws as cards (Masks, Remove, Red Eye): rectangles on the look's fluid
//! columns, so a screen allocates a row, reads the pointer on the parts in it and the look paints them.
//!
//! Only used when the look is on (`look::dense`); Classic and Modern keep their own rows.

use egui::{Align, Rect, Response, Sense, Ui, pos2, vec2};

use crate::look::{self, Cols, Draw, Is, Mark, Style, parts};
use crate::widgets::register;

/// The columns of the panel a `Ui` is in.
#[derive(Clone, Copy)]
pub(crate) struct Lay {
    pub s: &'static Style,
    pub cols: Cols,
}

impl Lay {
    /// The columns of this `Ui`'s width, when the look is on.
    pub fn of(ui: &Ui) -> Option<Lay> {
        let s = look::dense(ui)?;
        Some(Lay { s, cols: s.cols(ui.available_width()) })
    }

    /// A row as wide as the panel and `h` high, at the cursor.
    pub fn row(&self, ui: &mut Ui, h: f32) -> Rect {
        ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover()).0
    }

    /// A row of one control: `control_h` high with `step` under it.
    pub fn line(&self, ui: &mut Ui) -> Rect {
        let g = &self.s.grid;
        let row = self.row(ui, g.control_h + g.step);
        Rect::from_min_size(row.min, vec2(row.width(), g.control_h))
    }

    /// Margin to margin on `row`.
    pub fn whole(&self, row: Rect) -> Rect {
        Rect::from_min_max(pos2(row.left() + self.cols.margin, row.top()), pos2(row.right() - self.cols.margin, row.bottom()))
    }

    /// The control column of `row`: track, gutter and number.
    pub fn control(&self, row: Rect) -> Rect {
        Rect::from_min_max(pos2(row.left() + self.cols.control_x, row.top()), pos2(row.right() - self.cols.margin, row.bottom()))
    }

    /// The part of the control column a slider's track takes.
    pub fn track(&self, row: Rect) -> Rect {
        let c = self.control(row);
        Rect::from_min_size(c.min, vec2(self.cols.track_w, c.height()))
    }

    /// The name of a row, in the label column.
    pub fn label(&self, ui: &Ui, row: Rect, text: &str) {
        let d = Draw::of(ui);
        let room = Rect::from_min_size(pos2(row.left() + self.cols.margin, row.top()), vec2(self.cols.label_w, row.height()));
        // names stand against the control column, as the sliders' do
        d.text(room, Align::Max, row.center().y, look::parts::Text { color: self.s.ink, ..d.body() }, text);
    }

    /// A key's mark, as far as it fits in `width`: an icon with its name beside it that has no room for the name
    /// becomes the icon alone (its name stays as the tooltip), so no key ends its text in dots.
    pub fn fit<'a>(&self, ui: &Ui, width: f32, mark: Mark<'a>) -> Mark<'a> {
        let g = self.s.grid;
        match mark {
            Mark::Both(icon, text) => {
                let need = g.pad + g.icon + g.step + 2.0 * g.line + Draw::of(ui).wide(text) + g.step;
                if width < need { Mark::Icon(icon, text) } else { mark }
            }
            _ => mark,
        }
    }

    /// Whether the names of `texts` each fit a text key of `width`.
    pub fn text_fits(&self, ui: &Ui, width: f32, texts: &[&str]) -> bool {
        let d = Draw::of(ui);
        texts.iter().all(|t| d.wide(t) + 2.0 * self.s.grid.pad <= width)
    }

    /// Joined keys on `rect`, one per id: each is addressable as `button:{id}`. Returns every key's response, in order.
    pub fn keys(
        &self,
        ui: &Ui,
        rect: Rect,
        rows: &[&[Mark<'_>]],
        ids: &[&str],
        chosen: Option<usize>,
        enabled: &dyn Fn(usize) -> bool,
    ) -> Vec<Response> {
        let d = Draw::of(ui);
        let counts: Vec<usize> = rows.iter().map(|r| r.len()).collect();
        let cells = d.joined(rect, &counts);
        let mut marks: Vec<Mark<'_>> = rows.iter().flat_map(|r| r.iter().copied()).collect();
        for (mark, cell) in marks.iter_mut().zip(&cells) {
            *mark = self.fit(ui, cell.content.width(), *mark);
        }
        let mut out: Vec<Option<Response>> = (0..cells.len()).map(|_| None).collect();
        let order = (0..cells.len()).filter(|i| Some(*i) != chosen).chain(chosen);
        for i in order {
            let (Some(cell), Some(mark), Some(id)) = (cells.get(i), marks.get(i), ids.get(i)) else { continue };
            let is = Is { selected: Some(i) == chosen, enabled: enabled(i) };
            let resp = ui.interact(cell.content, ui.id().with(("look-keys", *id)), parts::sense(is));
            register(ui.ctx(), format!("button:{id}"), cell.content);
            let name = mark.name().to_owned();
            resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, is.enabled, is.selected, name.as_str()));
            d.joint(cell, *mark, parts::state_of(&resp, is));
            let resp = if matches!(mark, Mark::Icon(..) | Mark::Chip(..)) && !name.is_empty() { resp.on_hover_text(name) } else { resp };
            if let Some(slot) = out.get_mut(i) {
                *slot = Some(resp);
            }
        }
        out.into_iter().flatten().collect()
    }

    /// One raised key, addressable as `button:{id}`.
    pub fn key(&self, ui: &Ui, rect: Rect, id: &str, mark: Mark<'_>, is: Is) -> Response {
        register(ui.ctx(), format!("button:{id}"), rect);
        parts::key(ui, rect, ("look-key", id), self.fit(ui, rect.width(), mark), is)
    }

    /// A tick box with its name on `row`, from the control column. Returns the response of the whole target.
    pub fn tick(&self, ui: &Ui, row: Rect, left: f32, id: &str, text: &str, on: &mut bool) -> Response {
        register(
            ui.ctx(),
            format!("check:{id}"),
            Rect::from_center_size(pos2(left + self.s.grid.tick / 2.0, row.center().y), vec2(self.s.grid.tick, self.s.grid.tick)),
        );
        parts::tick(ui, left, row.center().y, ("look-tick", id), text, false, on, Is { selected: false, enabled: ui.is_enabled() })
    }
}

/// A sunken card holding a group of rows, as [`look::rows::card`] but with the name at `caption_x` from the panel's
/// left edge (the Masks panel names its cards on the margin, not over the control column). The card spans the
/// `Ui` less a step each side; `add` lays out what is in it.
pub(crate) fn card<R>(ui: &mut Ui, name: Option<(&str, f32)>, add: impl FnOnce(&mut Ui) -> R) -> R {
    let s = look::style_of(ui);
    let g = s.grid;
    let place = ui.painter().add(egui::Shape::Noop);
    let panel = ui.max_rect();
    let top = ui.cursor().top();
    let head = if name.is_some() { g.caption_first - g.step } else { g.step };
    let out = ui.scope(|ui| {
        ui.add_space(head);
        let r = add(ui);
        ui.add_space(g.step);
        r
    });
    let bottom = out.response.rect.bottom();
    let tray = Rect::from_min_max(pos2(panel.left() + g.step, top), pos2(panel.right() - g.step, bottom));
    let d = Draw::of(ui);
    ui.painter().set(place, look::paint::face(d.p, tray, d.round(), &s.tray));
    if let Some((name, x)) = name {
        let room = Rect::from_min_max(pos2(panel.left() + x, top), pos2(panel.right() - g.margin, top + g.caption_first - g.step));
        d.text(room, Align::Min, room.center().y, d.strong(), name);
    }
    out.inner
}

/// The gap between two cards.
pub(crate) fn between(ui: &mut Ui) {
    let step = look::style_of(ui).grid.step;
    ui.add_space(step);
}
