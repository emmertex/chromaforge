//! Sample photos: the procedural scenes of `lcc-scenes` (24 landscapes, a few portrait), so a
//! scaling or cropping glitch shows against detail, horizons and faces of known aspect. Grid shows
//! thumbnails, Loupe one photo fitted to the view; both windows share the selection.

use egui::{Color32, ColorImage, Context, Rect, Sense, TextureHandle, TextureOptions, Ui, vec2};
use lcc_scenes::Scene;

const THUMB_EDGE: usize = 320;
const LOUPE_EDGE: usize = 2400;

pub struct Photos {
    scenes: Vec<Scene>,
    thumbs: Vec<Option<TextureHandle>>,
    loupe: Option<(usize, TextureHandle)>,
    pub selected: usize,
}

impl Default for Photos {
    fn default() -> Self {
        let scenes = lcc_scenes::demo_library();
        Self { thumbs: vec![None; scenes.len()], scenes, loupe: None, selected: 0 }
    }
}

fn texture(ctx: &Context, name: &str, scene: &Scene, edge: usize) -> TextureHandle {
    // sRGB-linear variant: the plain render is Rec.2020
    let a = scene.aspect();
    let (w, h) = if a >= 1.0 { (edge, (edge as f32 / a).round() as usize) } else { ((edge as f32 * a).round() as usize, edge) };
    let img = lcc_scenes::render_srgb_linear(scene.kind, scene.seed, w.max(1), h.max(1));
    let mut rgba = Vec::with_capacity(img.data.len() * 4);
    for [r, g, b] in &img.data {
        rgba.extend_from_slice(&[
            lcc_color::transfer::encode_srgb8(*r),
            lcc_color::transfer::encode_srgb8(*g),
            lcc_color::transfer::encode_srgb8(*b),
            255,
        ]);
    }
    let color = ColorImage::from_rgba_unmultiplied([img.width, img.height], &rgba);
    ctx.load_texture(name, color, TextureOptions::LINEAR)
}

impl Photos {
    pub fn len(&self) -> usize {
        self.scenes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.scenes.is_empty()
    }

    /// Move the selection by `delta`, wrapping.
    pub fn step(&mut self, delta: isize) {
        let n = self.scenes.len() as isize;
        if n > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(n) as usize;
        }
    }

    pub fn name(&self) -> &str {
        self.scenes.get(self.selected).map_or("", |s| s.name.as_str())
    }

    /// The selected photo at loupe size; renders it on first use and after the selection moves.
    pub fn loupe_texture(&mut self, ctx: &Context) -> Option<&TextureHandle> {
        let scene = self.scenes.get(self.selected)?;
        if self.loupe.as_ref().is_none_or(|(i, _)| *i != self.selected) {
            self.loupe = Some((self.selected, texture(ctx, "loupe", scene, LOUPE_EDGE)));
        }
        self.loupe.as_ref().map(|(_, t)| t)
    }

    /// Fill `outer` with the selected photo, letterboxed in black.
    pub fn paint_fitted(&mut self, ui: &Ui, outer: Rect) {
        ui.painter().rect_filled(outer, 0.0, Color32::BLACK);
        let Some(tex) = self.loupe_texture(ui.ctx()) else { return };
        let size = tex.size_vec2();
        let k = (outer.width() / size.x).min(outer.height() / size.y);
        let image = Rect::from_center_size(outer.center(), size * k);
        ui.painter().image(tex.id(), image, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
    }

    /// Grid or Loupe view in the space `ui` has left. Returns true when a double click asks for the loupe.
    pub fn show(&mut self, ui: &mut Ui, loupe: bool) -> bool {
        let mut open_loupe = false;
        if loupe {
            let (rect, _) = ui.allocate_exact_size(ui.available_size(), Sense::hover());
            self.paint_fitted(ui, rect);
            return false;
        }
        // render a few thumbnails a frame so the window opens at once
        let mut budget = 3;
        for i in 0..self.scenes.len() {
            if budget == 0 {
                ui.ctx().request_repaint();
                break;
            }
            if self.thumbs[i].is_none() {
                self.thumbs[i] = Some(texture(ui.ctx(), &format!("thumb {i}"), &self.scenes[i], THUMB_EDGE));
                budget -= 1;
            }
        }
        let cell = 150.0_f32;
        // The demo is its own workspace without the app's UI crate, so it has no focus-following list.
        #[allow(clippy::disallowed_methods)]
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                for i in 0..self.scenes.len() {
                    let (rect, resp) = ui.allocate_exact_size(vec2(cell, cell), Sense::click());
                    ui.painter().rect_filled(rect, 2.0, Color32::from_gray(38));
                    if let Some(Some(t)) = self.thumbs.get(i) {
                        let size = t.size_vec2();
                        let k = ((cell - 8.0) / size.x).min((cell - 8.0) / size.y);
                        let image = Rect::from_center_size(rect.center(), size * k);
                        ui.painter().image(t.id(), image, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    if i == self.selected {
                        ui.painter().rect_stroke(rect, 2.0, egui::Stroke::new(2.0, Color32::from_rgb(235, 235, 235)), egui::StrokeKind::Inside);
                    }
                    if resp.clicked() {
                        self.selected = i;
                    }
                    if resp.double_clicked() {
                        open_loupe = true;
                    }
                }
            });
        });
        open_loupe
    }
}
