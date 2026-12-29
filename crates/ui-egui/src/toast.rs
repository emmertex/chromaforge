use egui::{Color32, Stroke};
use lcc_surface::settings::OsdPosition;
use serde::{Deserialize, Serialize};

use crate::theme::Tokens;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ToastKind {
    #[default]
    Message,

    Action,

    Error,

    Sticky,
}

impl ToastKind {
    pub const fn id(self) -> &'static str {
        match self {
            Self::Message => "message",
            Self::Action => "action",
            Self::Error => "error",
            Self::Sticky => "sticky",
        }
    }

    fn base_seconds(self, info: f64) -> f64 {
        match self {
            Self::Message => info,
            Self::Error => (4.0 * info).max(6.0),
            Self::Action => 7.0 * info,
            Self::Sticky => f64::INFINITY,
        }
    }
}

const READING_FREE_CHARS: usize = 50;
const READING_SECONDS_PER_CHAR: f64 = 0.08;

const LONGEST_SECONDS: f64 = 30.0;

pub fn stay_seconds(kind: ToastKind, text: &str, info: f64) -> f64 {
    if kind == ToastKind::Sticky {
        return f64::INFINITY;
    }
    let extra = text.chars().count().saturating_sub(READING_FREE_CHARS) as f64 * READING_SECONDS_PER_CHAR;
    (kind.base_seconds(info) + extra).min(LONGEST_SECONDS)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct MessageSettings {
    pub size: f64,

    pub opacity: f64,

    pub background: String,

    pub display_ms: u32,
    pub position: OsdPosition,
}

impl Default for MessageSettings {
    fn default() -> Self {
        MessageSettings { size: 1.0, opacity: 0.78, background: "#000000".into(), display_ms: 1400, position: OsdPosition::Bottom }
    }
}

impl MessageSettings {
    pub fn clamped(mut self) -> Self {
        let d = Self::default();
        let num = |v: f64, lo: f64, hi: f64, or: f64| if v.is_finite() { v.clamp(lo, hi) } else { or };
        self.size = num(self.size, 0.5, 2.0, d.size);
        self.opacity = num(self.opacity, 0.1, 1.0, d.opacity);
        self.display_ms = self.display_ms.clamp(500, 10_000);
        if lcc_surface::settings::rgb(&self.background).is_none() {
            self.background = d.background;
        }
        self
    }

    pub fn info_seconds(&self) -> f64 {
        f64::from(self.display_ms.clamp(500, 10_000)) / 1000.0
    }

    pub fn edge_gap(&self) -> f32 {
        let s = self.size.clamp(0.5, 2.0) as f32;
        let gap = match self.position {
            OsdPosition::Bottom | OsdPosition::Top => 40.0,
            OsdPosition::BottomEdge | OsdPosition::TopEdge => 16.0,
        };
        gap * s.max(1.0)
    }

    pub fn from_top(&self, slideshow: bool) -> bool {
        slideshow || matches!(self.position, OsdPosition::Top | OsdPosition::TopEdge)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub text: String,
    pub until: f64,
    pub kind: ToastKind,

    pub key: Option<String>,

    pub at: f64,
}

impl Toast {
    pub fn new(kind: ToastKind, text: impl Into<String>, now: f64) -> Self {
        let text = text.into();
        let until = now + stay_seconds(kind, &text, MessageSettings::default().info_seconds());
        Self { text, until, kind, key: None, at: now }
    }

    pub fn sticky(key: impl Into<String>, text: impl Into<String>) -> Self {
        Self { text: text.into(), until: f64::INFINITY, kind: ToastKind::Sticky, key: Some(key.into()), at: 0.0 }
    }
}

pub fn sticky_slots(transients: usize, stickies: usize) -> usize {
    crate::state::MAX_TOASTS.saturating_sub(transients).max(1).min(stickies)
}

pub const DISMISS_WIDTH: f32 = 22.0;

#[derive(Clone, Copy, Debug)]
pub struct Look {
    pub fill: Color32,
    pub text: Color32,
    pub stroke: Stroke,
    pub radius: f32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub min_height: f32,
    pub font: f32,
}

pub fn look(t: &Tokens, kind: ToastKind, fade: f32, m: &MessageSettings) -> Look {
    let alpha = (m.opacity.clamp(0.1, 1.0) * 255.0).round() as u8;
    let (fill, stroke) = match kind {
        ToastKind::Error | ToastKind::Sticky => (Color32::from_rgba_unmultiplied(60, 14, 14, alpha), Stroke::new(1.0, t.reject.gamma_multiply(fade))),
        ToastKind::Message | ToastKind::Action => {
            let (r, g, b) = lcc_surface::settings::rgb(&m.background).unwrap_or((0, 0, 0));
            (Color32::from_rgba_unmultiplied(r, g, b, alpha), Stroke::NONE)
        }
    };
    let s = m.size.clamp(0.5, 2.0) as f32;
    Look {
        fill: fill.gamma_multiply(fade),
        text: t.text.gamma_multiply(fade),
        stroke,
        radius: 6.0 * s,
        pad_x: 20.0 * s,
        pad_y: 11.0 * s,
        min_height: 40.0 * s,
        font: 14.0 * s,
    }
}

impl Look {
    /// The same message in the Compact layout: the kit's window face and corners, its list-size text. Errors keep their
    /// red edge. Sizes stay as they were, so the stack's room for each message holds.
    #[must_use]
    pub fn dense(mut self, ctx: &egui::Context, fade: f32) -> Self {
        if !crate::look::active(ctx) {
            return self;
        }
        let s = crate::look::style_ctx(ctx);
        let face = crate::look::rows::window_frame(s);
        self.fill = face.fill.gamma_multiply(fade);
        if self.stroke == Stroke::NONE {
            self.stroke = Stroke::new(s.grid.line, s.window.edge.gamma_multiply(fade));
        }
        self.text = s.ink.gamma_multiply(fade);
        self.radius = f32::from(s.grid.radius) * self.font / 14.0;
        self.font = s.text.list * self.font / 14.0;
        self
    }

    pub fn size(&self, text: egui::Vec2) -> egui::Vec2 {
        egui::vec2(text.x + 2.0 * self.pad_x, (text.y + 2.0 * self.pad_y).max(self.min_height))
    }

    pub fn paint(&self, painter: &egui::Painter, rect: egui::Rect) {
        painter.rect(rect, self.radius, self.fill, self.stroke, egui::StrokeKind::Inside);
    }

    pub fn frame(&self) -> egui::Frame {
        egui::Frame::NONE
            .fill(self.fill)
            .stroke(self.stroke)
            .corner_radius(self.radius)
            .inner_margin(egui::Margin::symmetric(self.pad_x as i8, self.pad_y as i8))
    }
}
