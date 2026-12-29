use egui::{Color32, Key, Modifiers, Painter, Pos2, Rect, Sense, Ui, pos2, vec2};

use crate::icons::{Icon, paint};
use crate::theme::Tokens;
use crate::widgets::{announce_selected, register};

const STARS: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RatingSize {
    Small,

    Medium,

    Large,
}

impl RatingSize {
    pub fn icon(self) -> f32 {
        match self {
            Self::Small => 8.0,
            Self::Medium => 12.0,
            Self::Large => 14.0,
        }
    }

    pub fn step(self) -> f32 {
        match self {
            Self::Small => 9.0,
            Self::Medium => 13.0,
            Self::Large => 17.0,
        }
    }

    fn cell(self) -> f32 {
        self.step() + 2.0
    }
}

pub fn paint_star(painter: &Painter, rect: Rect, filled: bool, color: Color32) {
    paint(painter, rect, if filled { Icon::StarFilled } else { Icon::Star }, color);
}

pub fn paint_rating(painter: &Painter, pos: Pos2, rating: u8, size: RatingSize, color: Color32) -> f32 {
    let n = rating.min(STARS);
    let side = size.icon();
    for i in 0..n {
        let left = pos.x + f32::from(i) * size.step();
        paint_star(painter, Rect::from_min_size(pos2(left, pos.y - side / 2.0), vec2(side, side)), true, color);
    }
    f32::from(n) * size.step()
}

fn star_lit(i: u8, rating: u8, hover: Option<u8>) -> bool {
    i < hover.unwrap_or(rating)
}

/// The rating a click on star `n` (1 to 5) sets: clicking the current rating clears it.
pub(crate) fn clicked_rating(current: u8, n: u8) -> u8 {
    if current == n { 0 } else { n }
}

fn nudged_rating(current: u8, left: bool, right: bool) -> Option<u8> {
    match (left, right) {
        (true, false) if current > 0 => Some(current - 1),
        (false, true) if current < STARS => Some(current + 1),
        _ => None,
    }
}

pub struct Rating {
    id: String,
    rating: u8,
    ids_prefix: Option<String>,
}

impl Rating {
    pub fn new(id: impl Into<String>, rating: u8) -> Self {
        Self { id: id.into(), rating: rating.min(STARS), ids_prefix: None }
    }

    pub fn automation_ids(mut self, prefix: impl Into<String>) -> Self {
        self.ids_prefix = Some(prefix.into());
        self
    }

    fn widget_id(&self, n: u8) -> String {
        match &self.ids_prefix {
            Some(prefix) => format!("{prefix}{n}"),
            None => format!("star:{}:{n}", self.id),
        }
    }

    fn star_id(&self, ui: &Ui, i: u8) -> egui::Id {
        ui.id().with(("rating-star", &self.id, i))
    }

    pub fn show(self, ui: &mut Ui) -> Option<u8> {
        let t = Tokens::get(ui.ctx());
        let cell = RatingSize::Large.cell();
        let mut out = None;
        let mut hover_n = None;
        let mut focused_at = None;
        let mut cells = [Rect::NOTHING; STARS as usize];

        let stop = self.rating.max(1) - 1;
        for (i, slot) in (0..STARS).zip(cells.iter_mut()) {
            let id = self.star_id(ui, i);
            let (r, _) = ui.allocate_exact_size(vec2(cell, cell), Sense::hover());
            let sense = if i == stop || ui.memory(|m| m.has_focus(id)) { Sense::click() } else { Sense::CLICK };
            let resp = ui.interact(r, id, sense);
            announce_selected(&resp, format!("{} ★", i + 1), i < self.rating);
            register(ui.ctx(), self.widget_id(i + 1), r);
            crate::access::named(&resp, egui::WidgetType::RadioButton, &format!("{} {}", crate::i18n::tr("Rating"), i + 1));
            if resp.hovered() {
                hover_n = Some(i + 1);
            }
            if resp.clicked() {
                out = Some(clicked_rating(self.rating, i + 1));
            }
            if resp.has_focus() {
                focused_at = Some(i);

                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(resp.id, egui::EventFilter { horizontal_arrows: true, ..Default::default() });
                });
                ui.painter().rect_stroke(r.expand(1.0), 6.0, egui::Stroke::new(2.0, t.accent), egui::StrokeKind::Outside);
            }
            *slot = r;
        }
        let focused = focused_at.is_some();
        if focused && out.is_none() {
            let (left, right) = ui.input_mut(|i| (i.consume_key(Modifiers::NONE, Key::ArrowLeft), i.consume_key(Modifiers::NONE, Key::ArrowRight)));
            if left || right {
                ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
            }
            out = nudged_rating(self.rating, left, right);
            if let Some(n) = out {
                let to = self.star_id(ui, n.max(1) - 1);
                ui.memory_mut(|m| m.request_focus(to));
            } else if focused_at != Some(stop) {
                let to = self.star_id(ui, stop);
                ui.memory_mut(|m| m.request_focus(to));
            }
        }

        let side = RatingSize::Large.icon();
        for (i, r) in (0..STARS).zip(cells) {
            if hover_n == Some(i + 1) {
                ui.painter().rect_filled(r, 4.0, t.hover.gamma_multiply(0.7));
            }
            let filled = star_lit(i, self.rating, hover_n);
            paint_star(ui.painter(), Rect::from_center_size(r.center(), vec2(side, side)), filled, if filled { t.star } else { t.icon });
        }
        out
    }
}

pub fn favorite_button(ui: &mut Ui, widget: String, favorite: bool, name: &str) -> egui::Response {
    let t = Tokens::get(ui.ctx());
    let side = ui.spacing().interact_size.y;
    let (r, resp) = ui.allocate_exact_size(vec2(side, side), Sense::click());
    announce_selected(&resp, name, favorite);

    if ui.is_rect_visible(r) {
        register(ui.ctx(), widget, r);
    }
    if resp.hovered() {
        ui.painter().rect_filled(r, 4.0, t.hover.gamma_multiply(0.7));
    }
    if resp.has_focus() {
        ui.painter().rect_stroke(r.expand(1.0), 6.0, egui::Stroke::new(2.0, t.accent), egui::StrokeKind::Outside);
    }
    let icon = RatingSize::Medium.icon();
    paint_star(ui.painter(), Rect::from_center_size(r.center(), vec2(icon, icon)), favorite, if favorite { t.star } else { t.icon });
    resp.on_hover_text(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hovered_star_previews_its_rating() {
        let lit = |rating, hover| (0..STARS).filter(|&i| star_lit(i, rating, hover)).count();
        assert_eq!(lit(2, None), 2, "no hover shows the rating");
        assert_eq!(lit(2, Some(4)), 4);
        assert_eq!(lit(5, Some(1)), 1);
        assert_eq!(lit(0, Some(3)), 3);
    }

    #[test]
    fn arrows_stay_between_zero_and_five() {
        assert_eq!(nudged_rating(0, true, false), None);
        assert_eq!(nudged_rating(5, false, true), None);
        assert_eq!(nudged_rating(3, true, false), Some(2));
        assert_eq!(nudged_rating(3, false, true), Some(4));
        assert_eq!(nudged_rating(3, true, true), None);
    }

    #[test]
    fn rows_scrolled_out_of_view_are_not_registered() {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let mut out =
            ctx.run_ui(egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 100.0))), ..Default::default() }, |ui| {
                egui::ScrollArea::vertical().max_height(60.0).show(ui, |ui| {
                    for i in 0..30 {
                        favorite_button(ui, format!("effectStar:{i}"), false, "Favorite");
                    }
                });
            });
        out.textures_delta.clear();
        let ids: Vec<String> = crate::widgets::take_registry(&ctx).into_iter().map(|(id, _)| id).collect();
        assert!(ids.contains(&"effectStar:0".to_string()), "{ids:?}");
        assert!(!ids.contains(&"effectStar:29".to_string()), "{ids:?}");
    }
}
