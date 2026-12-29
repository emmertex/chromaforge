//! Cards for the Settings pages in the new look (the Compact - Dense layout).
//!
//! A page is a few cards: a sunken tray with its name centred on top and the rows inside, labels
//! beside their fields. Where the page is wide enough the cards stand in two columns (each card goes
//! under the shorter column), else in one. The Classic and Modern layouts keep the old stream of a
//! heading and rows: [`Cards::card`] then just draws the heading and calls the closure.
//!
//! ```ignore
//! let mut cards = Cards::begin(ui);
//! cards.card(ui, "Rendering", |ui| { /* rows */ });
//! cards.card(ui, "Thumbnail cache", |ui| { /* rows */ });
//! cards.end(ui);
//! ```

use egui::{Align, Layout, Pos2, Rect, Ui, UiBuilder, pos2, vec2};

use crate::look;

/// The narrowest a card is drawn beside another (with larger text than Medium: more, in proportion).
const COLUMN_MIN_W: f32 = 380.0;
/// The widest label column of a card's rows, and the narrowest.
const LABEL_MAX_W: f32 = 150.0;
const LABEL_MIN_W: f32 = 96.0;

/// The cards of one page, placed as they are added.
pub struct Cards {
    dense: bool,
    origin: Pos2,
    col_w: f32,
    gap: f32,
    tops: [f32; 2],
    count: usize,
    columns: usize,
}

impl Cards {
    /// Starts the cards of a page at the cursor of `ui`, across its available width.
    pub fn begin(ui: &Ui) -> Cards {
        let dense = look::active(ui.ctx());
        let width = ui.available_width().max(1.0);
        let gap = if dense { look::style_of(ui).grid.step * 2.0 } else { 0.0 };
        use crate::theme::UiFontSize::Medium;
        let least = COLUMN_MIN_W * (crate::theme::ui_font_size(ui.ctx()).scale() / Medium.scale()).max(1.0);
        let columns = if dense && width >= 2.0 * least + gap { 2 } else { 1 };
        let col_w = ((width - gap * (columns as f32 - 1.0)) / columns as f32).floor();
        let origin = ui.cursor().min;
        Cards { dense, origin, col_w, gap, tops: [origin.y; 2], count: 0, columns }
    }

    /// How many columns the cards stand in.
    pub fn columns(&self) -> usize {
        self.columns
    }

    /// One card named `title` (none when empty) holding what `add` draws.
    pub fn card(&mut self, ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui)) {
        self.card_help(ui, title, "", add);
    }

    /// [`Cards::card`] whose heading carries a help link to the manual's `help` topic (none when empty).
    pub fn card_help(&mut self, ui: &mut Ui, title: &str, help: &str, add: impl FnOnce(&mut Ui)) {
        let head = |ui: &mut Ui| {
            if title.is_empty() {
                return;
            }
            let t = crate::theme::Tokens::get(ui.ctx());
            if help.is_empty() {
                super::settings::heading(ui, &t, title);
            } else {
                super::settings::heading_help(ui, &t, title, help);
            }
        };
        if !self.dense {
            head(ui);
            add(ui);
            return;
        }
        let style = look::style_of(ui);
        let pad = style.grid.pad;
        let col = if self.columns == 2 && self.tops[1] < self.tops[0] { 1 } else { 0 };
        let x = self.origin.x + col as f32 * (self.col_w + self.gap);
        let y = self.tops.get(col).copied().unwrap_or(self.origin.y);
        let place = look::parts::under(ui);
        let inner = Rect::from_min_size(pos2(x + pad, y + pad), vec2(self.col_w - 2.0 * pad, 10_000.0));
        let mut child = ui.new_child(UiBuilder::new().id_salt(("settings-card", self.count)).max_rect(inner).layout(Layout::top_down(Align::Min)));
        crate::widgets::register(ui.ctx(), format!("settingsCard:{}", self.count), inner.with_max_y(inner.top() + 1.0));
        self.count += 1;
        child.spacing_mut().item_spacing = vec2(4.0, 4.0);
        let label_w = (inner.width() * 0.3).clamp(LABEL_MIN_W, LABEL_MAX_W).floor();
        child.ctx().data_mut(|d| d.insert_temp(egui::Id::new("settings-card-right"), inner.right()));
        crate::dialog_frame::card_form(&mut child, label_w, |ui| {
            head(ui);
            add(ui)
        });
        child.ctx().data_mut(|d| d.remove::<f32>(egui::Id::new("settings-card-right")));
        let bottom = child.min_rect().bottom().max(inner.top()) + pad;
        let rect = Rect::from_min_max(pos2(x, y), pos2(x + self.col_w, bottom));
        look::parts::fill_under(ui, place, rect);
        crate::widgets::register(
            ui.ctx(),
            format!("settingsCard:{}", self.count.saturating_sub(1)),
            Rect::from_min_max(inner.min, pos2(inner.right(), bottom - pad)),
        );
        if let Some(top) = self.tops.get_mut(col) {
            *top = rect.bottom() + self.gap;
        }
    }

    /// Ends the page: moves the cursor of `ui` past the cards.
    pub fn end(self, ui: &mut Ui) {
        if !self.dense {
            return;
        }
        let bottom = self.tops[0].max(self.tops[1]) - self.gap;
        let width = self.col_w * self.columns as f32 + self.gap * (self.columns as f32 - 1.0);
        let height = (bottom - self.origin.y).max(0.0);
        ui.allocate_space(vec2(width, height));
    }
}

/// A page that is a stream of rows with headings: each heading opens a card of its own (the headings
/// of [`super::settings::heading`] close the card before and open the next), one card across the width.
pub fn single(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let style = look::style_of(ui);
    let (pad, gap) = (style.grid.pad, style.grid.step * 2.0);
    let width = ui.available_width().floor().max(1.0);
    let origin = ui.cursor().min;
    let inner = Rect::from_min_size(pos2(origin.x + pad, origin.y + pad), vec2(width - 2.0 * pad, 10_000.0));
    let mut child = ui.new_child(UiBuilder::new().id_salt("settings-flow").max_rect(inner).layout(Layout::top_down(Align::Min)));
    child.spacing_mut().item_spacing = vec2(4.0, 4.0);
    let label_w = (inner.width() * 0.3).clamp(LABEL_MIN_W, LABEL_MAX_W).floor();
    let place = look::parts::under(&child);
    let state = Flow { place, top: origin.y, left: origin.x, right: origin.x + width, pad, gap };
    child.ctx().data_mut(|d| {
        d.insert_temp(flow_id(), state);
        d.insert_temp(egui::Id::new("settings-card-right"), inner.right());
    });
    crate::dialog_frame::card_form(&mut child, label_w, add);
    let last = child.ctx().data(|d| d.get_temp::<Flow>(flow_id())).unwrap_or(state);
    child.ctx().data_mut(|d| {
        d.remove::<Flow>(flow_id());
        d.remove::<f32>(egui::Id::new("settings-card-right"));
    });
    let bottom = child.min_rect().bottom().max(inner.top()) + pad;
    look::parts::fill_under(ui, last.place, Rect::from_min_max(pos2(last.left, last.top), pos2(last.right, bottom)));
    ui.allocate_space(vec2(width, bottom - origin.y));
}

/// The card being filled by [`single`].
#[derive(Clone, Copy)]
struct Flow {
    place: egui::layers::ShapeIdx,
    top: f32,
    left: f32,
    right: f32,
    pad: f32,
    gap: f32,
}

fn flow_id() -> egui::Id {
    egui::Id::new("settings-flow-state")
}

/// A heading inside a [`single`] page: ends the card above it (when it holds rows) and opens the next.
/// False when no page of that kind is being drawn.
pub fn next_card(ui: &mut Ui) -> bool {
    let Some(f) = ui.ctx().data(|d| d.get_temp::<Flow>(flow_id())) else { return false };
    let at = ui.min_rect().bottom();
    if ui.cursor().top() - (f.top + f.pad) < 1.0 {
        // nothing in this card yet: the heading is its first line
        return true;
    }
    let bottom = at + f.pad;
    look::parts::fill_under(ui, f.place, Rect::from_min_max(pos2(f.left, f.top), pos2(f.right, bottom)));
    let top = bottom + f.gap;
    let want = top + f.pad - ui.cursor().top();
    if want > 0.0 {
        ui.add_space(want);
    }
    let place = look::parts::under(ui);
    ui.ctx().data_mut(|d| d.insert_temp(flow_id(), Flow { place, top, ..f }));
    true
}
