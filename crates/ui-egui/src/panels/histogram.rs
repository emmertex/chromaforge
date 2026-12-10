
use egui::epaint::{Mesh, Vertex};
use egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Response, Shape, Stroke, pos2, vec2};
use lcc_catalog::PhotoId;
use lcc_develop::{ControlSpec, controls};
use lcc_raster::{Channel, Histogram, HistogramMode, HistogramScale, robust_peak, scope_rgb, scope_uv};
use serde_json::json;

use crate::LccApp;
use crate::panels::detail::Gesture;
use crate::theme::Tokens;
use crate::widgets::{register, shown_value};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Zone {
    pub control: &'static str,
    pub from: f32,
    pub to: f32,
}

pub const ZONES: [Zone; 5] = [
    Zone { control: "light.blacks", from: 0.00, to: 0.15 },
    Zone { control: "light.shadows", from: 0.15, to: 0.35 },
    Zone { control: "light.exposure", from: 0.35, to: 0.65 },
    Zone { control: "light.highlights", from: 0.65, to: 0.85 },
    Zone { control: "light.whites", from: 0.85, to: 1.00 },
];

const SENSITIVITY: f64 = 1.0;
const FINE: f64 = 0.1;

impl Zone {
    pub fn spec(self) -> Option<&'static ControlSpec> {
        controls::find(self.control)
    }

    pub fn rect(self, plot: Rect) -> Rect {
        let x = |f: f32| plot.left() + plot.width() * f;
        Rect::from_min_max(pos2(x(self.from), plot.top()), pos2(x(self.to), plot.bottom()))
    }
}

pub fn zone_at(fx: f32) -> Option<Zone> {
    if !(0.0..=1.0).contains(&fx) {
        return None;
    }
    ZONES.iter().copied().find(|zone| fx >= zone.from && fx < zone.to).or_else(|| ZONES.last().copied())
}

pub fn dragged(spec: &ControlSpec, base: f64, dx: f32, width: f32, fine: bool) -> f64 {
    if !width.is_finite() || width <= 0.0 {
        return base;
    }
    let travel = f64::from(dx) / f64::from(width) * if fine { FINE } else { SENSITIVITY };
    let v = base + travel * (spec.max - spec.min);
    if v.is_finite() { v.clamp(spec.min, spec.max) } else { base }
}

pub fn quantized(spec: &ControlSpec, v: f64) -> f64 {
    if !v.is_finite() {
        return spec.default;
    }
    let step = spec.step.max(1e-9);
    ((v / step).round() * step).clamp(spec.min, spec.max)
}

#[derive(Clone, Copy, Debug)]
pub struct Active {
    pub zone: Zone,
    pub value: f64,
    pub dragging: bool,
}

impl Active {
    pub fn readout(&self) -> Option<String> {
        let spec = self.zone.spec()?;
        let shown = shown_value(spec, self.value);
        let value = if spec.id == "light.exposure" { format!("{shown} EV") } else { shown };
        Some(format!("{}: {value}", crate::i18n::tr(spec.label)))
    }
}

pub fn clipping_rects(ui: &egui::Ui, plot: Rect) -> [Rect; 2] {
    let scroll = ui.spacing().scroll;
    clipping_rects_in(plot, scroll.bar_width, scroll.bar_outer_margin)
}

pub fn clipping_rects_in(plot: Rect, scroll_bar_width: f32, scroll_bar_outer_margin: f32) -> [Rect; 2] {
    let inset = 20.0 + scroll_bar_width + scroll_bar_outer_margin;
    [
        Rect::from_center_size(pos2(plot.left() + inset, plot.top() + 14.0), egui::vec2(24.0, 22.0)),
        Rect::from_center_size(pos2(plot.right() - inset, plot.top() + 14.0), egui::vec2(24.0, 22.0)),
    ]
}

pub fn interact(app: &mut LccApp, ui: &egui::Ui, resp: &Response, plot: Rect, id: PhotoId) -> Option<Active> {
    if mode_of(app).is_scope() {
        if matches!(app.gesture, Some(Gesture::HistogramDrag { .. })) {
            finish(app);
        }
        return None;
    }
    let width = plot.width();
    let clips = clipping_rects(ui, plot);
    let in_plot = |q: Pos2| plot.contains(q) && !clips.iter().any(|c| c.contains(q));
    let zone_of = |q: Pos2| in_plot(q).then(|| (q.x - plot.left()) / width).and_then(zone_at);
    let hovered = resp.hover_pos().and_then(zone_of);
    let pressed = ui.input(|i| i.pointer.press_origin()).or_else(|| resp.interact_pointer_pos()).and_then(zone_of);
    let was_dragging = matches!(app.gesture, Some(Gesture::HistogramDrag { .. }));
    if was_dragging && !resp.drag_stopped() && !ui.input(|i| i.pointer.any_down()) {
        finish(app);
    }
    if resp.drag_started()
        && !was_dragging
        && let Some(zone) = pressed
        && let Some(spec) = zone.spec()
        && app.run("develop.beginInteraction", json!({"label": spec.label})).is_ok()
    {
        app.ui.dragging_control = Some(spec.id.to_string());
        app.gesture = Some(Gesture::HistogramDrag { control: zone.control, value: value_of(app, id, spec) });
    }
    if let Some(Gesture::HistogramDrag { control, value }) = app.gesture.clone()
        && let Some(spec) = controls::find(control)
    {
        if resp.dragged() || resp.drag_stopped() {
            let dx = if resp.drag_started() {
                ui.input(|i| i.pointer.total_drag_delta()).map_or(resp.drag_delta().x, |d| d.x)
            } else {
                resp.drag_delta().x
            };
            let next = dragged(spec, value, dx, width, ui.input(|i| i.modifiers.shift));
            app.gesture = Some(Gesture::HistogramDrag { control, value: next });
            let v = quantized(spec, next);
            if value_of(app, id, spec) != v {
                let _ = app.run("develop.set", json!({"control": control, "value": v}));
            }
        }
        if resp.drag_stopped() {
            finish(app);
        }
    }
    if resp.double_clicked()
        && let Some(zone) = pressed
        && let Some(spec) = zone.spec()
    {
        let _ = app.run("develop.beginInteraction", json!({"label": spec.label}));
        app.ui.dragging_control = Some(spec.id.to_string());
        let _ = app.run("develop.set", json!({"control": spec.id, "value": spec.default}));
        finish(app);
    }
    let zone = match app.gesture {
        Some(Gesture::HistogramDrag { control, .. }) => ZONES.iter().copied().find(|zone| zone.control == control),
        _ => hovered,
    }?;
    let spec = zone.spec()?;
    let dragging = matches!(app.gesture, Some(Gesture::HistogramDrag { .. }));
    if dragging || hovered.is_some() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    register(ui.ctx(), "histogram:zone", zone.rect(plot));
    Some(Active { zone, value: value_of(app, id, spec), dragging })
}

fn finish(app: &mut LccApp) {
    app.gesture = None;
    app.ui.dragging_control = None;
    let _ = app.run("develop.endInteraction", json!({}));
}

fn value_of(app: &LccApp, id: PhotoId, spec: &ControlSpec) -> f64 {
    controls::get(&app.session.develop_of(id).unwrap_or_default(), spec.id).unwrap_or(spec.default)
}

pub fn paint_zone(painter: &Painter, plot: Rect, active: &Active, tokens: &Tokens) {
    let tint = if active.dragging { tokens.pressed } else { tokens.hover };
    painter.rect_filled(active.zone.rect(plot), 0.0, tint.gamma_multiply(if active.dragging { 0.75 } else { 0.45 }));
}

pub fn mode_of(app: &LccApp) -> HistogramMode {
    HistogramMode::parse(&app.ui.histogram_mode).unwrap_or_default()
}

pub fn scale_of(app: &LccApp) -> HistogramScale {
    HistogramScale::parse(&app.ui.histogram_scale).unwrap_or_default()
}

pub const CHANNEL_COLORS: [Color32; 3] = [Color32::from_rgb(232, 70, 70), Color32::from_rgb(70, 214, 70), Color32::from_rgb(56, 156, 236)];

pub const SCOPE_BG: Color32 = Color32::from_gray(8);

pub const GRATICULE: Color32 = Color32::from_rgb(168, 130, 42);

const TRACE: [[f32; 3]; 3] = [[1.0, 0.24, 0.24], [0.26, 1.0, 0.3], [0.3, 0.4, 1.0]];

fn additive(rgb: [f32; 3], k: f32) -> Color32 {
    let k = if k.is_finite() { k.clamp(0.0, 1.0) } else { 0.0 };
    let c = |v: f32| (v * k * 255.0).clamp(0.0, 255.0) as u8;
    Color32::from_rgba_premultiplied(c(rgb[0]), c(rgb[1]), c(rgb[2]), 0)
}

fn glow(d: f32) -> f32 {
    if d > 0.0 { (0.05 + 0.85 * d.powf(0.8)).min(1.0) } else { 0.0 }
}

fn graticule_rows(p: &Painter, r: Rect, n: usize) {
    for k in 0..=n {
        let y = r.bottom() - r.height() * k as f32 / n.max(1) as f32;
        p.line_segment(
            [pos2(r.left(), y), pos2(r.right(), y)],
            Stroke::new(1.0, GRATICULE.gamma_multiply(if k == 0 || k == n { 0.8 } else { 0.45 })),
        );
    }
}

fn graticule_cols(p: &Painter, r: Rect, n: usize) {
    for k in 1..n {
        let x = r.left() + r.width() * k as f32 / n.max(1) as f32;
        p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(1.0, GRATICULE.gamma_multiply(0.35)));
    }
}

pub fn smooth(bins: &[u32]) -> Vec<f32> {
    (0..Histogram::BINS)
        .map(|i| {
            let from = i.saturating_sub(2);
            let to = (i + 3).min(Histogram::BINS);
            let sum: u32 = bins.get(from..to).map_or(0, |w| w.iter().copied().fold(0u32, u32::saturating_add));
            let n = to.saturating_sub(from).max(1);
            sum as f32 / n as f32
        })
        .collect()
}

fn peak(all: &[&[f32]]) -> f32 {
    let mut v: Vec<f32> = Vec::with_capacity(all.len() * Histogram::BINS);
    for b in all {
        v.extend_from_slice(b);
    }
    robust_peak(&v, 0.99)
}

fn height(scale: HistogramScale, bins: &[f32], i: usize, peak: f32) -> f32 {
    scale.height(bins.get(i).copied().unwrap_or(0.0), peak)
}

fn point(track: Rect, i: usize, v: f32) -> Pos2 {
    let x = track.left() + track.width() * i as f32 / (Histogram::BINS - 1) as f32;
    pos2(x, track.bottom() - track.height() * if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 })
}

fn column(left: f32, width: f32, i: usize) -> (f32, f32) {
    let w = width / Histogram::BINS as f32;
    let x0 = left + w * i as f32;
    let x1 = if i + 1 < Histogram::BINS { x0 + w + 0.4 } else { left + width };
    (x0, x1)
}

fn push_quad(mesh: &mut Mesh, rect: Rect, color: Color32) {
    let k = u32::try_from(mesh.vertices.len()).unwrap_or(0);
    for pos in [rect.left_top(), rect.right_top(), rect.right_bottom(), rect.left_bottom()] {
        mesh.vertices.push(Vertex { pos, uv: Pos2::ZERO, color });
    }
    mesh.indices.extend([k, k.saturating_add(1), k.saturating_add(2), k, k.saturating_add(2), k.saturating_add(3)]);
}

pub fn overlap_bands(h: [f32; 3]) -> ([(f32, f32, [bool; 3]); 3], usize) {
    let hs: [f32; 3] = h.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
    let mut order = [0usize, 1, 2];
    let at = |k: usize| hs.get(k).copied().unwrap_or(0.0);
    order.sort_by(|a, b| at(*a).total_cmp(&at(*b)));
    let sorted: [f32; 3] = order.map(at);
    let mut out = [(0.0f32, 0.0f32, [false; 3]); 3];
    let mut n = 0;
    for (k, (from, to)) in [(0usize, (0.0, sorted[0])), (1, (sorted[0], sorted[1])), (2, (sorted[1], sorted[2]))] {
        if to <= from {
            continue;
        }
        let mut parts = [false; 3];
        for j in order.iter().skip(k) {
            if let Some(slot) = parts.get_mut(*j) {
                *slot = true;
            }
        }
        if let Some(slot) = out.get_mut(n) {
            *slot = (from, to, parts);
            n += 1;
        }
    }
    (out, n)
}

pub fn blend_color(parts: [bool; 3]) -> Color32 {
    match parts {
        [true, true, true] => Color32::from_gray(235),
        [true, true, false] => Color32::from_rgb(226, 210, 74),
        [false, true, true] => Color32::from_rgb(74, 208, 214),
        [true, false, true] => Color32::from_rgb(214, 74, 206),
        [true, false, false] => CHANNEL_COLORS[0],
        [false, true, false] => CHANNEL_COLORS[1],
        [false, false, true] => CHANNEL_COLORS[2],
        [false, false, false] => Color32::TRANSPARENT,
    }
}

fn push_step(mesh: &mut Mesh, a: Pos2, b: Pos2, bottom: f32, color: Color32) {
    if a.y >= bottom && b.y >= bottom {
        return;
    }
    let (x0, x1) = (a.x.min(b.x), a.x.max(b.x));
    if x1 <= x0 {
        return;
    }
    let k = u32::try_from(mesh.vertices.len()).unwrap_or(0);
    for pos in [pos2(x0, a.y), pos2(x1, b.y), pos2(x1, bottom), pos2(x0, bottom)] {
        mesh.vertices.push(Vertex { pos, uv: Pos2::ZERO, color });
    }
    mesh.indices.extend([k, k.saturating_add(1), k.saturating_add(2), k, k.saturating_add(2), k.saturating_add(3)]);
}

fn fill_curve(p: &Painter, track: Rect, bins: &[f32], scale: HistogramScale, peak: f32, color: Color32) {
    p.add(curve_mesh(track, bins, scale, peak, color));
}

fn curve_mesh(track: Rect, bins: &[f32], scale: HistogramScale, peak: f32, color: Color32) -> Mesh {
    let mut mesh = Mesh::default();
    let mut prev: Option<Pos2> = None;
    for i in 0..Histogram::BINS {
        let top = point(track, i, height(scale, bins, i, peak));
        if let Some(a) = prev {
            push_step(&mut mesh, a, top, track.bottom(), color);
        }
        prev = Some(top);
    }
    mesh
}

fn stroke_curve(p: &Painter, track: Rect, bins: &[f32], scale: HistogramScale, peak: f32, stroke: Stroke) {
    let pts: Vec<Pos2> = (0..Histogram::BINS).map(|i| point(track, i, height(scale, bins, i, peak))).collect();
    p.add(Shape::line(pts, stroke));
}

pub const SCOPE_TARGETS: [(&str, [u8; 3], Color32); 6] = [
    ("R", [255, 0, 0], CHANNEL_COLORS[0]),
    ("Mg", [255, 0, 255], Color32::from_rgb(214, 74, 206)),
    ("B", [0, 0, 255], CHANNEL_COLORS[2]),
    ("Cy", [0, 255, 255], Color32::from_rgb(74, 208, 214)),
    ("G", [0, 255, 0], CHANNEL_COLORS[1]),
    ("Yl", [255, 255, 0], Color32::from_rgb(226, 210, 74)),
];

pub const SKIN_TONE_ANGLE_RAD: f32 = 123.0 * std::f32::consts::PI / 180.0;

pub fn scope_disc(plot: Rect) -> (Pos2, f32) {
    let radius = (plot.width().min(plot.height()) * 0.5 - 3.0).max(1.0);
    (plot.center(), radius)
}

pub fn scope_pos(center: Pos2, radius: f32, u: f32, v: f32) -> Pos2 {
    pos2(center.x + u * radius, center.y - v * radius)
}

fn paint_vectorscope(p: &Painter, plot: Rect, h: &Histogram, scale: HistogramScale) {
    let (center, radius) = scope_disc(plot);
    p.circle_filled(center, radius, SCOPE_BG);
    let ring_stroke = Stroke::new(1.0, GRATICULE.gamma_multiply(0.18));
    for r in [0.25, 0.50, 0.75] {
        p.circle_stroke(center, radius * r, ring_stroke);
    }
    let axis_stroke = Stroke::new(1.0, GRATICULE.gamma_multiply(0.7));
    p.line_segment([pos2(center.x - radius, center.y), pos2(center.x + radius, center.y)], axis_stroke);
    p.line_segment([pos2(center.x, center.y - radius), pos2(center.x, center.y + radius)], axis_stroke);
    for k in 0..36 {
        let a = k as f32 * std::f32::consts::TAU / 36.0;
        let len = if k % 3 == 0 { 6.0 } else { 3.5 };
        let (c, s) = (a.cos(), a.sin());
        p.line_segment(
            [pos2(center.x + c * radius, center.y - s * radius), pos2(center.x + c * (radius - len), center.y - s * (radius - len))],
            Stroke::new(1.0, GRATICULE),
        );
    }
    let (su, sv) = (SKIN_TONE_ANGLE_RAD.cos(), SKIN_TONE_ANGLE_RAD.sin());
    p.line_segment([center, scope_pos(center, radius, su, sv)], Stroke::new(1.0, Color32::from_rgb(218, 162, 106).gamma_multiply(0.35)));

    let non_zero: Vec<f32> = h.scope.iter().copied().filter(|&c| c > 0).map(|c| c as f32).collect();
    let peak = robust_peak(&non_zero, 0.98);
    let mid = Histogram::SCOPE_MID as f32;
    let half = (radius / mid).max(0.85) * 0.62;
    let mut mesh = Mesh::default();
    for by in 0..Histogram::SCOPE_BINS {
        for bx in 0..Histogram::SCOPE_BINS {
            let count = h.scope_at(bx, by);
            if count == 0 {
                continue;
            }
            let u = (bx as f32 - mid) / mid;
            let v = (mid - by as f32) / mid;
            if u * u + v * v > 1.02 {
                continue;
            }
            let d = scale.height(count as f32, peak);
            let [cr, cg, cb] = scope_rgb(u, v);
            let tint = |c: u8| 0.55 * f32::from(c) / 255.0 + 0.45;
            let color = additive([tint(cr), tint(cg), tint(cb)], glow(d));
            let pt = scope_pos(center, radius, u, v);
            push_quad(&mut mesh, Rect::from_center_size(pt, vec2(half * 2.0, half * 2.0)), color);
        }
    }
    p.add(mesh);

    p.circle_stroke(center, radius, Stroke::new(1.0, GRATICULE));
    let s = (radius * 0.07).clamp(3.0, 7.0);
    let arm = s * 0.55;
    let stroke = Stroke::new(1.0, GRATICULE);
    for (label, rgb, _) in SCOPE_TARGETS {
        let (u, v) = scope_uv(rgb[0], rgb[1], rgb[2]);
        let t = scope_pos(center, radius, u * 0.75, v * 0.75);
        for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let corner = pos2(t.x + dx * s, t.y + dy * s);
            p.line_segment([corner, pos2(corner.x - dx * arm, corner.y)], stroke);
            p.line_segment([corner, pos2(corner.x, corner.y - dy * arm)], stroke);
        }
        if radius >= 36.0 {
            p.text(pos2(t.x + s + 2.0, t.y + s), Align2::LEFT_CENTER, label, FontId::proportional(9.5), GRATICULE);
        }
    }
}

pub fn waveform_tracks(plot: Rect, mode: HistogramMode) -> Vec<(Rect, Channel, [f32; 3])> {
    let planes = [Channel::Red, Channel::Green, Channel::Blue];
    if mode != HistogramMode::Parade {
        return planes.into_iter().zip(TRACE).map(|(c, rgb)| (plot, c, rgb)).collect();
    }
    let gap = 4.0;
    let w = ((plot.width() - 2.0 * gap) / 3.0).max(1.0);
    planes
        .into_iter()
        .zip(TRACE)
        .enumerate()
        .map(|(k, (c, rgb))| {
            let left = plot.left() + k as f32 * (w + gap);
            (Rect::from_min_max(pos2(left, plot.top()), pos2((left + w).min(plot.right()), plot.bottom())), c, rgb)
        })
        .collect()
}

pub fn waveform_image(h: &Histogram, planes: &[(Channel, [f32; 3])], scale: HistogramScale) -> egui::ColorImage {
    let (cols, levels) = (Histogram::WAVE_COLS, Histogram::WAVE_LEVELS);
    let mut px = vec![Color32::TRANSPARENT; cols * levels];
    for &(plane, color) in planes {
        let totals: Vec<f32> = (0..cols).map(|c| (0..levels).map(|l| h.wave_at(plane, c, l) as f32).sum()).collect();
        let filled: Vec<f32> = totals.iter().copied().filter(|&t| t > 0.0).collect();
        let mean = if filled.is_empty() { 0.0 } else { filled.iter().sum::<f32>() / filled.len() as f32 };
        let cell = |c: usize, l: usize| {
            let t = totals.get(c).copied().unwrap_or(0.0);
            if t > 0.0 { h.wave_at(plane, c, l) as f32 * mean / t } else { 0.0 }
        };
        let cells: Vec<f32> = (0..cols).flat_map(|c| (0..levels).map(move |l| (c, l))).map(|(c, l)| cell(c, l)).filter(|&n| n > 0.0).collect();
        let peak = robust_peak(&cells, 0.98);
        for c in 0..cols {
            for l in 0..levels {
                let n = cell(c, l);
                if n <= 0.0 {
                    continue;
                }
                let add = additive(color, glow(scale.height(n, peak)));
                if let Some(p) = px.get_mut((levels - 1 - l) * cols + c) {
                    *p = Color32::from_rgba_premultiplied(
                        p.r().saturating_add(add.r()),
                        p.g().saturating_add(add.g()),
                        p.b().saturating_add(add.b()),
                        0,
                    );
                }
            }
        }
    }
    egui::ColorImage::new([cols, levels], px)
}

fn paint_waveform(p: &Painter, plot: Rect, h: &Histogram, mode: HistogramMode, scale: HistogramScale) {
    let tracks = waveform_tracks(plot, mode);
    let mut wells: Vec<(Rect, Vec<(Channel, [f32; 3])>)> = Vec::new();
    for (track, plane, color) in tracks {
        match wells.iter_mut().find(|(r, _)| *r == track) {
            Some((_, planes)) => planes.push((plane, color)),
            None => wells.push((track, vec![(plane, color)])),
        }
    }
    for (k, (track, planes)) in wells.into_iter().enumerate() {
        p.rect_filled(track, 0.0, SCOPE_BG);
        graticule_rows(p, track, 4);
        let image = waveform_image(h, &planes, scale);
        let id = egui::Id::new(("scope-waveform", mode.name(), k));
        let tex = p.ctx().data_mut(|d| d.get_temp::<egui::TextureHandle>(id));
        let tex = match tex {
            Some(mut t) => {
                t.set(image, egui::TextureOptions::LINEAR);
                t
            }
            None => {
                let t = p.ctx().load_texture(format!("scope-waveform-{}-{k}", mode.name()), image, egui::TextureOptions::LINEAR);
                p.ctx().data_mut(|d| d.insert_temp(id, t.clone()));
                t
            }
        };
        p.image(tex.id(), track, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
}

pub const SOFT_FILLS: [Color32; 3] = [
    Color32::from_rgba_premultiplied(150, 28, 28, 0),
    Color32::from_rgba_premultiplied(28, 140, 32, 0),
    Color32::from_rgba_premultiplied(30, 42, 160, 0),
];

fn soft(bins: &[u32]) -> Vec<f32> {
    let once = smooth(bins);
    (0..Histogram::BINS)
        .map(|i| {
            let from = i.saturating_sub(2);
            let to = (i + 3).min(Histogram::BINS);
            let sum: f32 = once.get(from..to).map_or(0.0, |w| w.iter().sum());
            sum / to.saturating_sub(from).max(1) as f32
        })
        .collect()
}

pub fn paint_plot_compact(p: &Painter, plot: Rect, h: &Histogram, mode: HistogramMode, scale: HistogramScale) {
    if mode != HistogramMode::RgbOverlap || !(plot.width() > 1.0 && plot.height() > 1.0) {
        paint_plot(p, plot, h, mode, scale);
        return;
    }
    for mesh in soft_fills(plot, h, scale) {
        p.add(mesh);
    }
}

pub fn soft_fills(plot: Rect, h: &Histogram, scale: HistogramScale) -> Vec<Mesh> {
    let (r, g, b) = (soft(&h.r), soft(&h.g), soft(&h.b));
    let peak = peak(&[&r, &g, &b]);
    [&r, &g, &b].into_iter().zip(SOFT_FILLS).map(|(bins, fill)| curve_mesh(plot, bins, scale, peak, fill)).collect()
}

pub fn paint_plot(p: &Painter, plot: Rect, h: &Histogram, mode: HistogramMode, scale: HistogramScale) {
    if !(plot.width() > 1.0 && plot.height() > 1.0) {
        return;
    }
    if mode == HistogramMode::Vectorscope {
        paint_vectorscope(p, plot, h, scale);
        return;
    }
    if mode.is_waveform() {
        paint_waveform(p, plot, h, mode, scale);
        return;
    }
    let (r, g, b) = (smooth(&h.r), smooth(&h.g), smooth(&h.b));
    let (luma, chroma) = (smooth(&h.luma), smooth(&h.chroma));
    graticule_cols(p, plot, 8);
    match mode {
        HistogramMode::RgbOverlap => {
            let peak = peak(&[&r, &g, &b]);
            let mut mesh = Mesh::default();
            for i in 0..Histogram::BINS {
                let hs = [height(scale, &r, i, peak), height(scale, &g, i, peak), height(scale, &b, i, peak)];
                let (bands, n) = overlap_bands(hs);
                let (x0, x1) = column(plot.left(), plot.width(), i);
                for (from, to, parts) in bands.iter().take(n) {
                    let rect = Rect::from_min_max(pos2(x0, plot.bottom() - plot.height() * *to), pos2(x1, plot.bottom() - plot.height() * *from));
                    push_quad(&mut mesh, rect, blend_color(*parts));
                }
            }
            p.add(mesh);
            stroke_curve(p, plot, &luma, scale, peak, Stroke::new(1.0, Color32::from_gray(235).gamma_multiply(0.8)));
        }
        HistogramMode::Luminance => {
            let peak = peak(&[&luma]);
            fill_curve(p, plot, &luma, scale, peak, Color32::from_gray(118));
            stroke_curve(p, plot, &luma, scale, peak, Stroke::new(1.5, Color32::from_gray(226)));
        }
        HistogramMode::Chroma => {
            let peak = peak(&[&chroma]);
            fill_curve(p, plot, &chroma, scale, peak, Color32::from_rgb(92, 100, 146));
            stroke_curve(p, plot, &chroma, scale, peak, Stroke::new(1.5, Color32::from_rgb(190, 200, 244)));
        }
        HistogramMode::ChannelsSeparated => {
            let peak = peak(&[&r, &g, &b]);
            let gap = 3.0;
            let track_h = ((plot.height() - gap * 2.0) / 3.0).max(1.0);
            for (k, bins) in [&r, &g, &b].into_iter().enumerate() {
                let top = plot.top() + (track_h + gap) * k as f32;
                let track = Rect::from_min_max(pos2(plot.left(), top), pos2(plot.right(), (top + track_h).min(plot.bottom())));
                let color = CHANNEL_COLORS.get(k).copied().unwrap_or(Color32::GRAY);
                fill_curve(p, track, bins, scale, peak, color.gamma_multiply(0.38));
                stroke_curve(p, track, bins, scale, peak, Stroke::new(1.5, color));
            }
        }
        HistogramMode::Vectorscope | HistogramMode::Waveform | HistogramMode::Parade => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec_of(control: &str) -> &'static ControlSpec {
        controls::find(control).unwrap_or_else(|| panic!("{control} is not a control"))
    }

    #[test]
    fn the_zones_tile_the_plot_and_name_real_tone_controls() {
        assert_eq!(ZONES.len(), 5);
        assert_eq!(ZONES.first().map(|z| z.from), Some(0.0));
        assert_eq!(ZONES.last().map(|z| z.to), Some(1.0));
        for pair in ZONES.windows(2) {
            assert_eq!(pair[0].to, pair[1].from, "{:?} does not meet {:?}", pair[0].control, pair[1].control);
        }
        for zone in ZONES {
            let spec = spec_of(zone.control);
            assert_eq!(spec.section, lcc_develop::Section::Light, "{}", spec.id);
            assert_eq!(spec.default, 0.0, "{}", spec.id);
            let (min, max) = if spec.id == "light.exposure" { (-5.0, 5.0) } else { (-100.0, 100.0) };
            assert_eq!((spec.min, spec.max), (min, max), "{}", spec.id);
        }
    }

    #[test]
    fn a_position_across_the_plot_picks_its_zone() {
        for (fx, control) in [
            (0.0, "light.blacks"),
            (0.14, "light.blacks"),
            (0.15, "light.shadows"),
            (0.34, "light.shadows"),
            (0.35, "light.exposure"),
            (0.64, "light.exposure"),
            (0.65, "light.highlights"),
            (0.84, "light.highlights"),
            (0.85, "light.whites"),
            (0.99, "light.whites"),
            (1.0, "light.whites"),
        ] {
            assert_eq!(zone_at(fx).map(|z| z.control), Some(control), "{fx}");
        }
        for off in [-0.01, -1.0, 1.01, f32::NAN, f32::INFINITY] {
            assert!(zone_at(off).is_none(), "{off}");
        }
    }

    #[test]
    fn a_zones_band_is_its_share_of_the_plot() {
        let plot = Rect::from_min_max(pos2(100.0, 20.0), pos2(400.0, 200.0));
        let bands: Vec<Rect> = ZONES.iter().map(|z| z.rect(plot)).collect();
        assert_eq!(bands.first().map(|b| b.left()), Some(plot.left()));
        assert_eq!(bands.last().map(|b| b.right()), Some(plot.right()));
        for band in &bands {
            assert_eq!((band.top(), band.bottom()), (plot.top(), plot.bottom()));
        }
        for pair in bands.windows(2) {
            assert_eq!(pair[0].right(), pair[1].left());
        }
        let exposure = bands.get(2).copied().unwrap_or(plot);
        assert!((exposure.width() - plot.width() * 0.30).abs() < 1e-3, "{exposure:?}");
    }

    #[test]
    fn a_drag_sweeps_the_control_and_clamps_at_its_ends() {
        let exposure = spec_of("light.exposure");
        let blacks = spec_of("light.blacks");
        assert!((dragged(exposure, 0.0, 20.0, 200.0, false) - 1.0).abs() < 1e-9, "a tenth of the plot is a tenth of ±5 EV");
        assert!((dragged(blacks, 0.0, 20.0, 200.0, false) - 20.0).abs() < 1e-9);
        assert!((dragged(blacks, 0.0, 200.0, 200.0, false) - 100.0).abs() < 1e-9);
        assert_eq!(dragged(blacks, 0.0, 400.0, 200.0, false), 100.0, "past the right end it stays");
        assert_eq!(dragged(blacks, 0.0, -400.0, 200.0, false), -100.0, "and past the left end");
        assert!((dragged(blacks, 0.0, 20.0, 200.0, true) - 2.0).abs() < 1e-9, "Shift is a tenth of the travel");
        assert!((dragged(blacks, 0.0, -20.0, 200.0, false) + 20.0).abs() < 1e-9, "left lowers");
        let mut acc = 0.0;
        for _ in 0..10 {
            acc = dragged(blacks, acc, 0.4, 200.0, false);
        }
        assert!((acc - 4.0).abs() < 1e-6, "{acc}");
        assert_eq!(dragged(blacks, 5.0, 20.0, 0.0, false), 5.0);
        assert_eq!(dragged(blacks, 5.0, 20.0, -10.0, false), 5.0);
        assert_eq!(dragged(blacks, 5.0, f32::NAN, 200.0, false), 5.0);
        assert_eq!(dragged(blacks, 5.0, f32::INFINITY, 200.0, false), 5.0);
        assert!(dragged(blacks, f64::NAN, 20.0, 200.0, false).is_nan(), "a base that isn't a number stays as it is");
    }

    #[test]
    fn a_dispatched_value_lands_on_the_controls_steps() {
        let blacks = spec_of("light.blacks");
        let exposure = spec_of("light.exposure");
        assert_eq!(quantized(blacks, 20.4), 20.0);
        assert_eq!(quantized(blacks, 20.6), 21.0);
        assert_eq!(quantized(blacks, 1e9), 100.0);
        assert_eq!(quantized(blacks, -1e9), -100.0);
        assert_eq!(quantized(blacks, f64::NAN), 0.0);
        assert!((quantized(exposure, 0.454) - 0.45).abs() < 1e-9, "{}", quantized(exposure, 0.454));
        for v in [-1e9, -3.7, 0.0, 2.2, 1e9] {
            let q = quantized(exposure, v);
            assert!((exposure.min..=exposure.max).contains(&q), "{v} → {q}");
        }
    }

    #[test]
    fn the_readout_names_the_zone_and_its_value() {
        let active = |control: &str, value: f64, dragging: bool| Active {
            zone: ZONES.iter().copied().find(|z| z.control == control).unwrap_or(ZONES[0]),
            value,
            dragging,
        };
        assert_eq!(active("light.exposure", 0.45, false).readout().as_deref(), Some("Exposure: +0.45 EV"));
        assert_eq!(active("light.exposure", -2.0, true).readout().as_deref(), Some("Exposure: -2.00 EV"));
        assert_eq!(active("light.shadows", 25.0, true).readout().as_deref(), Some("Shadows: +25"));
        assert_eq!(active("light.blacks", 0.0, false).readout().as_deref(), Some("Blacks: 0"));
        assert_eq!(active("light.highlights", -100.0, false).readout().as_deref(), Some("Highlights: -100"));
        assert_eq!(active("light.whites", 13.0, false).readout().as_deref(), Some("Whites: +13"));
    }

    #[test]
    fn the_overlap_bands_stack_by_channel_height() {
        let (bands, n) = overlap_bands([0.2, 0.6, 0.9]);
        assert_eq!(n, 3);
        assert_eq!(bands[0], (0.0, 0.2, [true, true, true]), "all three");
        assert_eq!(bands[1], (0.2, 0.6, [false, true, true]), "green + blue = cyan");
        assert_eq!(bands[2], (0.6, 0.9, [false, false, true]), "blue alone");
        assert_eq!(overlap_bands([0.9, 0.2, 0.6]).0[1].2, [true, false, true], "red + blue = magenta");
        let (bands, n) = overlap_bands([0.5, 0.5, 0.5]);
        assert_eq!((n, bands[0]), (1, (0.0, 0.5, [true; 3])));
        assert_eq!(overlap_bands([0.0, 0.0, 0.0]).1, 0);
        assert_eq!(overlap_bands([0.0, 0.0, 0.4]).1, 1, "only blue reaches anything");
        let (bands, n) = overlap_bands([1.5, -1.0, f32::NAN]);
        assert_eq!((n, bands[0]), (1, (0.0, 1.0, [true, false, false])), "the NaN and negative channels are absent");
        for h in [[f32::NAN; 3], [f32::INFINITY, -1.0, 2.0], [0.0, 0.0, 0.0]] {
            let (bands, n) = overlap_bands(h);
            assert!(n <= 3);
            for (from, to, _) in bands.iter().take(n) {
                assert!((0.0..=1.0).contains(from) && to > from && *to <= 1.0, "{h:?} → ({from}, {to})");
            }
        }
    }

    #[test]
    fn an_overlap_band_takes_the_colour_of_its_channels() {
        assert_eq!(blend_color([true, true, true]), Color32::from_gray(235), "neutral light grey");
        assert_eq!(blend_color([true, true, false]), Color32::from_rgb(226, 210, 74), "yellow = R + G");
        assert_eq!(blend_color([false, true, true]), Color32::from_rgb(74, 208, 214), "cyan = G + B");
        assert_eq!(blend_color([true, false, true]), Color32::from_rgb(214, 74, 206), "magenta = R + B");
        assert_eq!(blend_color([true, false, false]), CHANNEL_COLORS[0]);
        assert_eq!(blend_color([false, true, false]), CHANNEL_COLORS[1]);
        assert_eq!(blend_color([false, false, true]), CHANNEL_COLORS[2]);
        assert_eq!(blend_color([false, false, false]), Color32::TRANSPARENT);
        for (i, c) in CHANNEL_COLORS.iter().enumerate() {
            assert!(c.r() != c.g() || c.g() != c.b(), "channel {i} is drawn in a colour");
            assert_eq!(CHANNEL_COLORS.iter().filter(|o| *o == c).count(), 1);
        }
    }

    #[test]
    fn the_curve_smoothing_keeps_a_spike_from_drawing_as_a_needle() {
        let mut spike = vec![0u32; Histogram::BINS];
        spike[128] = 1000;
        let s = smooth(&spike);
        assert_eq!(s.len(), Histogram::BINS);
        assert!(s[128] > 0.0 && s[128] < 1000.0, "{}", s[128]);
        assert!(s[126] > 0.0 && s[130] > 0.0, "the spike reaches its neighbours");
        assert_eq!(s[100], 0.0);
        assert!(s.iter().all(|v| v.is_finite()));
        assert_eq!(smooth(&[]).len(), Histogram::BINS, "no bins draws flat");
        assert!(smooth(&[1, 2, 3]).iter().all(|v| v.is_finite()));
        let spiked = peak(&[&s]);
        assert!(spiked > 0.0 && spiked <= s[128], "the peak sits below the spike itself: {spiked} of {}", s[128]);
        let flat = vec![4.0f32; Histogram::BINS];
        assert_eq!(peak(&[&flat, &flat]), 4.0);
        assert!(peak(&[]).is_finite() && peak(&[]) > 0.0, "an empty plot still has a scale");
    }

    #[test]
    fn a_flat_photo_draws_an_even_waveform_whatever_its_width() {
        for width in [300usize, 517, 1000] {
            let img = lcc_raster::Rgba8::from_bytes(width, 40, &[128u8, 128, 128, 255].repeat(width * 40)).unwrap();
            let h = Histogram::of_srgb8(&img);
            for (plane, rgb) in [(Channel::Red, TRACE[0]), (Channel::Green, TRACE[1])] {
                let picture = waveform_image(&h, &[(plane, rgb)], HistogramScale::Linear);
                let lit: Vec<Color32> = picture.pixels.iter().copied().filter(|c| c.r() > 0 || c.g() > 0 || c.b() > 0).collect();
                assert_eq!(lit.len(), Histogram::WAVE_COLS, "{width}: one level lit in every column");
                assert!(lit.iter().all(|c| *c == lit[0]), "{width}: every column as bright");
            }
        }
    }

    #[test]
    fn the_vectorscope_fits_the_plot_and_places_its_six_targets_around_the_disc() {
        let plot = Rect::from_min_max(pos2(20.0, 10.0), pos2(280.0, 166.0));
        let (center, radius) = scope_disc(plot);
        assert_eq!(center, plot.center());
        assert!(radius > 40.0 && radius * 2.0 <= plot.height() && radius * 2.0 <= plot.width());
        assert_eq!(scope_pos(center, radius, 0.0, 0.0), center, "neutral is the centre of the disc");
        assert_eq!(scope_pos(center, radius, 1.0, 0.0), pos2(center.x + radius, center.y), "+Cb is right");
        assert_eq!(scope_pos(center, radius, 0.0, 1.0), pos2(center.x, center.y - radius), "+Cr is up");
        assert_eq!(SCOPE_TARGETS.len(), 6);
        for &(label, rgb, _) in &SCOPE_TARGETS {
            let (u, v) = scope_uv(rgb[0], rgb[1], rgb[2]);
            let p = scope_pos(center, radius, u * 0.75, v * 0.75);
            let dist = (p - center).length();
            assert!(dist > radius * 0.35 && dist <= radius * 0.85, "{label} sits on the 75% ring: {dist} of {radius}");
            assert!(plot.contains(p), "{label} stays inside the plot: {p:?}");
        }
        for (a, b) in [(0, 3), (4, 1), (2, 5)] {
            let (ua, va) = scope_uv(SCOPE_TARGETS[a].1[0], SCOPE_TARGETS[a].1[1], SCOPE_TARGETS[a].1[2]);
            let (ub, vb) = scope_uv(SCOPE_TARGETS[b].1[0], SCOPE_TARGETS[b].1[1], SCOPE_TARGETS[b].1[2]);
            assert!((ua + ub).abs() < 0.02 && (va + vb).abs() < 0.02, "{} vs {}: ({ua},{va}) + ({ub},{vb})", SCOPE_TARGETS[a].0, SCOPE_TARGETS[b].0);
        }
    }

    #[test]
    fn clipping_rects_sit_in_the_plots_top_corners() {
        let plot = Rect::from_min_max(pos2(100.0, 20.0), pos2(400.0, 200.0));
        let [low, high] = clipping_rects_in(plot, 10.0, 4.0);
        assert!(plot.contains(low.center()));
        assert!(plot.contains(high.center()));
        assert_eq!(low.top(), plot.top() + 3.0);
        assert_eq!(high.top(), plot.top() + 3.0);
        assert_eq!(low.size(), egui::vec2(24.0, 22.0));
        assert_eq!(high.size(), egui::vec2(24.0, 22.0));
        assert!((low.left() - plot.left() - (plot.right() - high.right())).abs() < 1e-4);
    }
}
