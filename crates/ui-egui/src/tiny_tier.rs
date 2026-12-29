//! The tiny tier of the grid's and filmstrip's pictures: a small copy of every thumbnail they have shown,
//! kept for the whole session, so a cell scrolled to after a far jump has a picture of its photo in
//! its first frame (then sharpens as the real thumbnail arrives) instead of an empty cell with
//! loading dots ("lowest and fastest resolution first, then the next cheap one, then anything
//! bigger"). A copy is of the photo's look when it was made: it is shown only while the photo's
//! settings are those, so a tiny never shows another look than the thumbnail that follows it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lcc_catalog::PhotoId;

use crate::render::Tex;

/// The long edge of a tiny copy, in pixels.
pub const TINY_EDGE: usize = 24;

/// How many tiny copies are kept (about 1.5 KB each): past it the tier starts over.
pub const TINY_MAX: usize = 30_000;

/// A tiny copy of a thumbnail and what it was made from.
pub struct TinyPic {
    /// The photo's settings it shows (the address of its develop settings when it was made).
    pub tag: usize,
    pub image: Arc<egui::ColorImage>,
}

/// The tiny tier: the copies, and the textures of those on screen.
#[derive(Default)]
pub struct TinyTier {
    pics: HashMap<PhotoId, TinyPic>,
    shown: HashMap<PhotoId, Tex>,
    /// Photos whose copy a cell asked for since the last [`Self::keep_shown`]: the filmstrip's, too, which the grid
    /// doesn't know of.
    used: HashSet<PhotoId>,
    /// The settings each photo's thumbnail was last asked for with: (job key, tag).
    asked: HashMap<PhotoId, (u64, usize)>,
}

impl TinyTier {
    /// A thumbnail of photo `id` with job `key` is asked for, made from the settings at address `tag`.
    pub fn asked(&mut self, id: PhotoId, key: u64, tag: usize) {
        self.asked.insert(id, (key, tag));
    }

    /// The thumbnail `img` of photo `id` (job `key`) arrived: keep a tiny copy of it.
    pub fn note(&mut self, id: PhotoId, key: u64, img: &lcc_raster::Rgba8) {
        self.shown.remove(&id);
        let Some(&(k, tag)) = self.asked.get(&id) else { return };
        if k != key {
            return;
        }
        let Some(tiny) = shrink(img) else { return };
        if self.pics.len() >= TINY_MAX && !self.pics.contains_key(&id) {
            self.pics.clear();
        }
        self.pics.insert(id, TinyPic { tag, image: Arc::new(crate::render::color_image(&tiny)) });
    }

    /// Forget every copy (they are in the colours of a monitor profile no longer in use).
    pub fn clear(&mut self) {
        self.pics.clear();
        self.shown.clear();
        self.asked.clear();
    }

    /// The texture of photo `id`'s tiny copy, made at once when there is a copy of the look at `tag`
    /// (a cell on screen has no thumbnail yet).
    pub fn show(&mut self, ctx: &egui::Context, id: PhotoId, tag: usize) -> Option<&Tex> {
        self.used.insert(id);
        if self.shown.contains_key(&id) {
            if self.pics.get(&id).is_some_and(|p| p.tag == tag) {
                return self.shown.get(&id);
            }
            self.shown.remove(&id);
        }
        let pic = self.pics.get(&id).filter(|p| p.tag == tag)?;
        let tex = ctx.load_texture(format!("tiny-{}", id.0), (*pic.image).clone(), crate::render::PHOTO_TEXTURE);
        let size = pic.image.size;
        self.shown.insert(
            id,
            Tex {
                key: 0,
                photo: id,
                tex,
                size,
                histogram: None,
                ms: 0.0,
                quick: Some(lcc_engine::media::QuickSource::Small),
                pixels: None,
                warnings: Vec::new(),
                native: None,
                placement: None,
                stale: false,
            },
        );
        self.shown.get(&id)
    }

    /// The texture of the tiny copy of `id` on screen, if there is one ([`Self::show`]).
    pub fn get(&self, id: PhotoId) -> Option<&Tex> {
        self.shown.get(&id)
    }

    /// Let go of the textures of photos not in `keep` that no cell showed since the last call (the copies stay).
    pub fn keep_shown(&mut self, keep: &HashSet<PhotoId>) {
        let used = std::mem::take(&mut self.used);
        self.shown.retain(|id, _| keep.contains(id) || used.contains(id));
    }

    /// Forget what was asked for the photos whose thumbnail is no longer on its way (`pending` says which are): one
    /// that arrives after its cell scrolled away still leaves a copy.
    pub fn keep_asked(&mut self, pending: impl Fn(PhotoId) -> bool) {
        self.asked.retain(|id, _| pending(*id));
    }

    /// Copies kept.
    pub fn len(&self) -> usize {
        self.pics.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pics.is_empty()
    }
}

/// `img` shrunk to [`TINY_EDGE`] on its long edge (box average); `None` for an empty picture.
fn shrink(img: &lcc_raster::Rgba8) -> Option<lcc_raster::Rgba8> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 || img.data.len() < w.checked_mul(h)? {
        return None;
    }
    let long = w.max(h);
    let (tw, th) = if long <= TINY_EDGE { (w, h) } else { ((w * TINY_EDGE / long).max(1), (h * TINY_EDGE / long).max(1)) };
    let mut data = Vec::with_capacity(tw * th);
    for ty in 0..th {
        let (y0, y1) = (ty * h / th, ((ty + 1) * h / th).max(ty * h / th + 1).min(h));
        for tx in 0..tw {
            let (x0, x1) = (tx * w / tw, ((tx + 1) * w / tw).max(tx * w / tw + 1).min(w));
            let mut sum = [0u32; 4];
            let mut n = 0u32;
            for y in y0..y1 {
                for p in img.data.get(y * w + x0..y * w + x1).unwrap_or(&[]) {
                    for (s, c) in sum.iter_mut().zip(p) {
                        *s += u32::from(*c);
                    }
                    n += 1;
                }
            }
            let n = n.max(1);
            data.push([(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8, (sum[3] / n) as u8]);
        }
    }
    Some(lcc_raster::Rgba8 { width: tw, height: th, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_is_shrunk_to_the_tiny_edge_keeping_its_shape() {
        let img = lcc_raster::Rgba8 { width: 300, height: 200, data: vec![[200, 100, 50, 255]; 300 * 200] };
        let t = shrink(&img).unwrap();
        assert_eq!((t.width, t.height), (TINY_EDGE, TINY_EDGE * 2 / 3));
        assert!(t.data.iter().all(|p| *p == [200, 100, 50, 255]));
        let empty = lcc_raster::Rgba8 { width: 0, height: 0, data: vec![] };
        assert!(shrink(&empty).is_none(), "an empty picture has no tiny copy");
    }

    /// The copy is of a look: shown for the settings it was made from, not after an edit; a thumbnail
    /// of another job than the one asked for leaves no copy.
    #[test]
    fn a_tiny_copy_shows_only_the_look_it_was_made_from() {
        let ctx = egui::Context::default();
        let mut tier = TinyTier::default();
        let img = lcc_raster::Rgba8 { width: 60, height: 40, data: vec![[10, 20, 30, 255]; 60 * 40] };
        let id = PhotoId(7);
        tier.asked(id, 111, 0xA);
        tier.note(id, 222, &img);
        assert!(tier.is_empty(), "a result of another job than the one asked for is not kept");
        tier.note(id, 111, &img);
        assert_eq!(tier.len(), 1);
        assert!(tier.show(&ctx, id, 0xB).is_none(), "settings edited since: no copy of the old look");
        assert!(tier.get(id).is_none());
        let t = tier.show(&ctx, id, 0xA).expect("the look it was made from");
        assert_eq!(t.size, [TINY_EDGE, TINY_EDGE * 2 / 3]);
        assert!(tier.get(id).is_some());
        tier.note(id, 111, &img);
        assert!(tier.get(id).is_none(), "the real thumbnail arriving lets the copy's texture go");
    }

    /// The grid lets go of the textures it doesn't show at the end of each frame; a filmstrip cell's stays while the
    /// cell is drawn (it isn't made again every frame) and goes once it no longer is.
    #[test]
    fn a_copy_shown_outside_the_grid_keeps_its_texture_while_it_is_drawn() {
        let ctx = egui::Context::default();
        let mut tier = TinyTier::default();
        let img = lcc_raster::Rgba8 { width: 60, height: 40, data: vec![[10, 20, 30, 255]; 60 * 40] };
        let id = PhotoId(7);
        tier.asked(id, 1, 0xA);
        tier.note(id, 1, &img);
        let first = tier.show(&ctx, id, 0xA).expect("a copy").tex.id();
        for _ in 0..3 {
            tier.keep_shown(&HashSet::new());
            assert_eq!(tier.show(&ctx, id, 0xA).map(|t| t.tex.id()), Some(first), "the same texture");
        }
        tier.keep_shown(&HashSet::new());
        tier.keep_shown(&HashSet::new());
        assert!(tier.get(id).is_none(), "not drawn any more: let go");
        assert_eq!(tier.len(), 1, "the copy stays");
    }
}
