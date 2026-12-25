//! Ported from OneSlips' fork (own design there).

use std::collections::HashMap;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};

use egui::{Color32, ColorImage, TextureHandle, TextureOptions};
use lcc_catalog::PhotoId;
use lcc_develop::{DevelopSettings, Mask};
use lcc_engine::mask_coverage::{MaskCoverage, selection};

use crate::LccApp;

const EDGE: usize = 96;

const KEEP: usize = 256;

/// The row a thumbnail is in: it keeps showing its last picture while the next one is made.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Slot {
    /// A mask, by id.
    Mask(u32),
    /// The component at an index of a mask.
    Component(u32, usize),
}

#[derive(Default)]
struct State {
    /// The one render under way, and the key of what it shows.
    pending: Option<(u64, mpsc::Receiver<MaskCoverage>)>,
    /// By key; `None`: the render failed (not asked for again until something changes).
    tex: HashMap<u64, Option<TextureHandle>>,
    /// The key each row showed last.
    shown: HashMap<(PhotoId, Slot), u64>,
}

type Shared = Arc<Mutex<State>>;

fn shared(ctx: &egui::Context) -> Shared {
    let id = egui::Id::new("mask-thumbs");
    ctx.data_mut(|d| d.get_temp_mut_or_insert_with::<Shared>(id, Shared::default).clone())
}

fn mix(h: u64, v: u64) -> u64 {
    (h ^ v).wrapping_mul(0x0100_0000_01b3).rotate_left(29)
}

fn hash_str(h: u64, s: &str) -> u64 {
    s.bytes().fold(h, |h, b| mix(h, u64::from(b)))
}

/// Everything a thumbnail's picture depends on: the photo, its settings (the other masks don't move what one mask
/// selects, and the picture is of the whole frame, so not the crop rectangle and angle; a flip does turn it), what the
/// mask selects and the AI models in use.
fn thumb_key(id: PhotoId, d: &DevelopSettings, mask: &Mask) -> u64 {
    let mut d = d.clone();
    d.masks.clear();
    d.crop.geometry = Default::default();
    let h = mix(mix(0xcbf2_9ce4_8422_2325, id.0), d.hash64());
    let h = mix(h, lcc_pipeline::auto_mask::model_generation());
    hash_str(h, &serde_json::to_string(&selection(mask)).unwrap_or_default())
}

/// The picture of what `mask` selects, white on black over the whole frame: the render's own mask
/// ([`lcc_engine::Session::mask_coverage_job`]), made off the UI thread one at a time. `None` until the row has one.
pub fn thumb(app: &mut LccApp, ctx: &egui::Context, id: PhotoId, d: &DevelopSettings, mask: &Mask, slot: Slot) -> Option<TextureHandle> {
    let st = shared(ctx);
    let mut st = st.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((key, rx)) = st.pending.take() {
        match rx.try_recv() {
            Ok(made) => {
                app.session.accept(&made.render);
                let tex = made.alpha.ok().and_then(|a| {
                    let pixels: Vec<Color32> = a.data.iter().map(|a| Color32::from_gray((a.clamp(0.0, 1.0) * 255.0) as u8)).collect();
                    (a.width > 0 && a.height > 0 && a.width.checked_mul(a.height) == Some(pixels.len())).then(|| {
                        let image = ColorImage { size: [a.width, a.height], source_size: egui::vec2(a.width as f32, a.height as f32), pixels };
                        ctx.load_texture(format!("mask-thumb-{key:x}"), image, TextureOptions::LINEAR)
                    })
                });
                if st.tex.len() >= KEEP {
                    st.tex.clear();
                    st.shown.clear();
                }
                st.tex.insert(key, tex);
                ctx.request_repaint();
            }
            Err(mpsc::TryRecvError::Empty) => st.pending = Some((key, rx)),
            Err(mpsc::TryRecvError::Disconnected) => {
                st.tex.insert(key, None);
            }
        }
    }
    let key = thumb_key(id, d, mask);
    if let Some(t) = st.tex.get(&key).cloned() {
        st.shown.insert((id, slot), key);
        return t;
    }
    if st.pending.is_none()
        && let Some(job) = app.session.mask_coverage_job(id, EDGE, d, mask)
    {
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new().name("mask-thumbs".into()).spawn(move || {
            // (nobody listens any more: the app is closing)
            let _ = tx.send(job.run());
        });
        if spawned.is_ok() {
            st.pending = Some((key, rx));
        }
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(50));
    let last = st.shown.get(&(id, slot))?;
    st.tex.get(last).cloned().flatten()
}

pub fn paint(p: &egui::Painter, r: egui::Rect, tex: Option<&TextureHandle>, border: Color32) {
    p.rect_filled(r, 2.0, Color32::BLACK);
    if let Some(t) = tex {
        let [w, h] = t.size();
        let s = (r.width() / w.max(1) as f32).min(r.height() / h.max(1) as f32);
        let size = egui::vec2(w as f32 * s, h as f32 * s);
        let rr = egui::Rect::from_center_size(r.center(), size);
        p.image(t.id(), rr, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
    }
    p.rect_stroke(r, 2.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A thumbnail is made again for what changes its picture (a flip, a setting, the mask), not for the crop rectangle.
    #[test]
    fn the_key_follows_what_the_picture_shows() {
        let (d, m) = (DevelopSettings::default(), Mask::default());
        let key = |d: &DevelopSettings, m: &Mask| thumb_key(PhotoId(1), d, m);
        let base = key(&d, &m);
        let mut cropped = d.clone();
        cropped.crop.geometry.angle = 3.0;
        assert_eq!(key(&cropped, &m), base);
        let mut flipped = d.clone();
        flipped.crop.flip_h = true;
        assert_ne!(key(&flipped, &m), base);
        let mut brighter = d.clone();
        brighter.light.exposure = 1.0;
        assert_ne!(key(&brighter, &m), base);
        assert_ne!(key(&d, &Mask { invert: true, ..m.clone() }), base);
        assert_ne!(thumb_key(PhotoId(2), &d, &m), base);
        // its id and its adjustments don't change what it selects
        let mut adjusted = Mask { id: 9, ..m.clone() };
        adjusted.adjust.exposure = 1.5;
        assert_eq!(key(&d, &adjusted), base);
    }
}
