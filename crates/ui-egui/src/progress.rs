use std::f32::consts::TAU;

use egui::{Color32, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, pos2, vec2};

use crate::theme::Tokens;

pub const ROW_WIDTH: f32 = 260.0;

const MIN_WIDTH: f32 = 96.0;

const HEIGHT_WITH_TEXT: f32 = 18.0;

const HEIGHT_PLAIN: f32 = 6.0;

const SWEEP_SECONDS: f64 = 1.8;

const TURN_SECONDS: f64 = 1.2;

const FRAME: std::time::Duration = std::time::Duration::from_millis(33);

pub fn clamp_fraction(fraction: f32) -> f32 {
    if fraction.is_nan() { 0.0 } else { fraction.clamp(0.0, 1.0) }
}

pub fn fraction_of(done: u64, total: u64) -> Option<f32> {
    (total > 0).then(|| clamp_fraction(done as f32 / total as f32))
}

pub fn percent(fraction: f32) -> u32 {
    let f = clamp_fraction(fraction);
    let whole = (f64::from(f) * 100.0 + 1e-3).floor() as u32;
    if f < 1.0 { whole.min(99) } else { 100 }
}

#[derive(Clone, Debug)]
pub struct Progress {
    fraction: Option<f32>,
    label: Option<String>,
    widget: Option<String>,
    width: Option<f32>,
    height: Option<f32>,
    dimmed: bool,
}

impl Progress {

    pub fn new(fraction: Option<f32>) -> Self {
        Progress { fraction: fraction.map(clamp_fraction), label: None, widget: None, width: None, height: None, dimmed: false }
    }

    pub fn fraction(&self) -> Option<f32> {
        self.fraction
    }

    pub fn label(mut self, text: impl Into<String>) -> Self {
        self.label = Some(text.into());
        self
    }

    pub fn widget(mut self, id: impl Into<String>) -> Self {
        self.widget = Some(id.into());
        self
    }

    pub fn dimmed(mut self, dimmed: bool) -> Self {
        self.dimmed = dimmed;
        self
    }

    pub fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = Some(height);
        self
    }

    pub fn show(self, ui: &mut Ui) -> Response {
        let t = Tokens::get(ui.ctx());
        let label = self.label.as_deref().filter(|s| !s.is_empty());
        let width = self.width.unwrap_or_else(|| ui.available_size_before_wrap().x.max(MIN_WIDTH));
        let height = self.height.unwrap_or(if label.is_some() { HEIGHT_WITH_TEXT } else { HEIGHT_PLAIN }).max(1.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        resp.widget_info(|| {
            let mut info = match label {
                Some(l) => egui::WidgetInfo::labeled(egui::WidgetType::ProgressIndicator, ui.is_enabled(), l),
                None => egui::WidgetInfo::new(egui::WidgetType::ProgressIndicator),
            };
            info.value = self.fraction.map(|f| f64::from(percent(f)));
            info
        });
        if let Some(w) = &self.widget {
            crate::widgets::register(ui.ctx(), w.clone(), rect);
        }
        if !ui.is_rect_visible(rect) {
            return resp;
        }
        let p = ui.painter_at(rect);
        let radius = height / 2.0;
        p.rect_filled(rect, radius, t.inset);
        p.rect_stroke(rect, radius, Stroke::new(1.0, t.field_border), egui::StrokeKind::Inside);
        let inner = rect.shrink(1.0);
        let fill = match self.fraction {
            Some(f) => Rect::from_min_size(inner.min, vec2(inner.width() * f, inner.height())),
            None => {

                let phase = (ui.input(|i| i.time) / SWEEP_SECONDS).fract() as f32;
                let eased = 0.5 - 0.5 * (phase * TAU).cos();
                let len = inner.width() * 0.3;
                let x = inner.left() + (inner.width() - len) * eased;
                ui.ctx().request_repaint_after(FRAME);
                Rect::from_min_size(pos2(x, inner.top()), vec2(len, inner.height()))
            }
        };
        if fill.width() > 0.0 {
            p.with_clip_rect(inner).rect_filled(fill, (radius - 1.0).max(0.0), if self.dimmed { t.text_dim } else { t.accent });
        }
        if let Some(l) = label {

            let font = t.font(11.5);
            let on_track = p.layout_no_wrap(l.to_string(), font.clone(), t.text);
            let on_fill = p.layout_no_wrap(l.to_string(), font, Color32::WHITE);
            let at = pos2(rect.center().x - on_track.size().x / 2.0, rect.center().y - on_track.size().y / 2.0);
            let clipped = ui.painter_at(rect);
            clipped.galley(at, on_track, t.text);
            clipped.with_clip_rect(rect.intersect(fill)).galley(at, on_fill, Color32::WHITE);
        }
        resp
    }
}

fn arc_points(center: Pos2, radius: f32, time: f64) -> Vec<Pos2> {
    let start = ((time / TURN_SECONDS).fract() as f32) * TAU;
    let steps = 24;
    (0..=steps)
        .map(|i| {
            let a = start + TAU * 0.75 * (i as f32 / steps as f32);
            center + vec2(a.cos(), a.sin()) * radius
        })
        .collect()
}

pub fn paint_spinner(p: &egui::Painter, rect: Rect, color: Color32, time: f64) {
    let size = rect.width().min(rect.height());
    let width = (size / 8.0).max(1.5);
    let radius = ((size - width) / 2.0).max(0.5);

    let time = if crate::motion::reduced(p.ctx()) { 0.0 } else { time };
    p.add(Shape::line(arc_points(rect.center(), radius, time), Stroke::new(width, color)));
}

pub fn spinner(ui: &mut Ui, size: f32) -> Response {
    let t = Tokens::get(ui.ctx());
    let (rect, resp) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
    resp.widget_info(|| egui::WidgetInfo::new(egui::WidgetType::ProgressIndicator));
    if ui.is_rect_visible(rect) {
        paint_spinner(ui.painter(), rect, t.text_dim, ui.input(|i| i.time));
        if !crate::motion::reduced(ui.ctx()) {
            ui.ctx().request_repaint_after(FRAME);
        }
    }
    resp
}
