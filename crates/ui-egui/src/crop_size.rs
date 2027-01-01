//! The size in pixels an export would write, shown below the crop box while the Crop tool is open: what it says
//! ([`file_size`]) and where it stands ([`place`]). It is only painted, so it takes no clicks.

use std::sync::Arc;

use egui::{Color32, Rect, Vec2, pos2, vec2};
use lcc_catalog::{Photo, PhotoId};
use lcc_develop::{DevelopSettings, EmbeddedLens};
use lcc_engine::export::{ExportOptions, Resize, output_size};
use serde_json::Value;

use crate::theme::Tokens;

pub(crate) const WIDGET: &str = "cropExportSize";
/// From the box's edge to the label: clear of the handles and of where a press takes hold of them.
const GAP: f32 = 16.0;
/// The least room between the label and the edge of the view.
const MARGIN: f32 = 4.0;
/// The label goes back to a better place only with this much room to spare there, so it does not jump to and fro.
const SPARE: f32 = 24.0;
/// Room kept to the overview map.
const MAP_GAP: f32 = 8.0;
/// A light red, readable on the dark background over any photo.
pub(crate) const RED: Color32 = Color32::from_rgb(255, 105, 97);

/// The selected photos' full sizes as cropped, in their order, as far as they are worked out: with a lens correction each
/// takes a search, too much for a large selection in one frame.
#[derive(Default)]
pub(crate) struct FullSizes(Vec<(PhotoId, Source, String)>);

/// What a photo's size depends on.
struct Source {
    develop: Arc<DevelopSettings>,
    photo: (u32, u32),
    lens: Option<Box<EmbeddedLens>>,
}

impl Source {
    fn of(p: &Photo) -> Self {
        let lens = lcc_engine::media::render_lens(p).map(|l| Box::new(*l));
        Self { develop: p.develop.clone(), photo: (p.width, p.height), lens }
    }

    fn is(&self, p: &Photo) -> bool {
        // (every edit stores new settings; the ones held here can't be changed in place)
        Arc::ptr_eq(&self.develop, &p.develop) && self.photo == (p.width, p.height) && self.lens.as_deref() == lcc_engine::media::render_lens(p)
    }
}

impl FullSizes {
    /// The size all `photos` have, as `size` says it, and `Some(None)` as soon as two differ. `None`: not known yet, as
    /// there is no time for `more` this frame; the next call goes on. Only a photo that changed is worked out again, and
    /// another selection starts anew.
    pub fn common(&mut self, photos: &[Arc<Photo>], more: impl Fn() -> bool, size: impl Fn(&Photo) -> String) -> Option<Option<String>> {
        self.0.truncate(photos.len());
        let mut worked = false;
        for (i, p) in photos.iter().enumerate() {
            if self.0.get(i).is_some_and(|s| s.0 != p.id) {
                self.0.truncate(i);
            }
            if !self.0.get(i).is_some_and(|s| s.1.is(p)) {
                // (one at least in each frame, or it would never end)
                if worked && !more() {
                    return None;
                }
                worked = true;
                let now = (p.id, Source::of(p), size(p));
                match self.0.get_mut(i) {
                    Some(s) => *s = now,
                    None => self.0.push(now),
                }
            }
            if self.0.get(i).map(|s| &s.2) != self.0.first().map(|s| &s.2) {
                self.0.truncate(i + 1);
                return Some(None);
            }
        }
        Some(Some(self.0.first().map(|s| s.2.clone()).unwrap_or_default()))
    }
}

/// Where the label stands at the box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    Below,
    Inside,
    Above,
}

/// What the label was on the last frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Held {
    /// The tool has just opened, or shows another photo.
    #[default]
    Fresh,
    NoRoom,
    At(Place),
}

/// A photo's [`file_size`] as last worked out, and what for.
struct Sized {
    id: PhotoId,
    of: Source,
    resize: Option<Resize>,
    size: ((usize, usize), bool),
}

#[derive(Default)]
pub(crate) struct CropSize {
    /// The photo being cropped only.
    sized: Option<Sized>,
    photo: Option<PhotoId>,
    held: Held,
    /// Moved aside for the overview map.
    aside: bool,
    /// The angle readout was in the way during the rotation going on.
    gave_way: bool,
    /// The stored export settings last read and the size they ask for ([`crate::export_module::sizing`]).
    pub opening: Option<(Option<Value>, Option<Resize>)>,
    /// Where it is drawn this frame.
    pub rect: Option<Rect>,
    /// Where the shot info line under the photo is drawn this frame.
    pub info_line: Option<Rect>,
}

impl CropSize {
    /// [`file_size`], worked out again only when something it depends on changes.
    pub fn of(&mut self, p: &Photo, resize: Option<Resize>) -> ((usize, usize), bool) {
        if let Some(s) = &self.sized
            && s.id == p.id
            && s.resize == resize
            && s.of.is(p)
        {
            return s.size;
        }
        let size = file_size(p, resize.as_ref());
        self.sized = Some(Sized { id: p.id, of: Source::of(p), resize, size });
        size
    }

    /// Draw `px` (in red when `held_back`) for the crop box `crop` in `view`, clear of the overview `map`. `readout`: the
    /// angle readout while the crop is being rotated.
    pub fn show(&mut self, p: &egui::Painter, id: PhotoId, px: (usize, usize), held_back: bool, at: At) {
        if self.photo != Some(id) {
            *self = Self { photo: Some(id), opening: self.opening.take(), sized: self.sized.take(), ..Default::default() };
        }
        let text = format!("{} × {}", px.0, px.1);
        let color = if held_back { RED } else { Color32::WHITE };
        let galley = p.layout_no_wrap(text, Tokens::get(p.ctx()).font(12.5), color);
        let size = galley.size() + vec2(12.0, 6.0);
        let found = place(&at, size, self.held, self.aside);
        self.held = found.map_or(Held::NoRoom, |(place, _, _)| Held::At(place));
        self.aside = found.is_some_and(|(_, aside, _)| aside);
        self.rect = found.map(|(_, _, r)| r);
        self.gave_way = match at.readout {
            Some(r) => self.gave_way || self.rect.is_some_and(|own| own.intersects(r.expand(4.0))),
            None => false,
        };
        if self.gave_way {
            self.rect = None;
        }
        let Some(r) = self.rect else { return };
        p.rect_filled(r, 4.0, Color32::from_black_alpha(210));
        p.galley(r.min + vec2(6.0, 3.0), galley, color);
        crate::widgets::register(p.ctx(), WIDGET, r);
    }

    /// The Crop tool is closed.
    pub fn close(&mut self) {
        *self = Self::default();
    }
}

/// What the label has to fit in with, in points.
#[derive(Clone, Copy, Debug)]
pub(crate) struct At {
    pub crop: Rect,
    pub view: Rect,
    pub map: Option<Rect>,
    pub info_line: Option<Rect>,
    pub readout: Option<Rect>,
}

/// Where a label of `size` goes: below the box, else inside it at the bottom, else above it; `None` when it fits
/// nowhere. The place it is `held` at stays until it no longer fits or a better one has room to spare. Also whether it
/// stands `aside` of the overview map.
fn place(at: &At, size: Vec2, held: Held, aside: bool) -> Option<(Place, bool, Rect)> {
    let seen = at.crop.intersect(at.view);
    if !(at.crop.is_finite() && at.view.is_finite() && seen.is_positive()) {
        return None;
    }
    let mut better = true;
    for place in [Place::Below, Place::Inside, Place::Above] {
        if held == Held::At(place) {
            better = false;
        }
        let spare = if better && held != Held::Fresh { SPARE } else { 0.0 };
        let view = at.view.shrink(MARGIN);
        // the sides and the height the label may take at this place
        let (across, top, lowest, highest) = match place {
            Place::Below => (view.x_range(), at.crop.bottom() + GAP, view.bottom(), view.top()),
            Place::Inside => {
                let bottom = (at.crop.bottom() - GAP).min(view.bottom());
                // (zoomed in, the info line lies on the photo, at the bottom of the view)
                let line = at.info_line.filter(|l| bottom > l.top() - MARGIN && bottom - size.y < l.bottom() + MARGIN);
                let bottom = line.map_or(bottom, |l| l.top() - MARGIN);
                let across = egui::Rangef::new((at.crop.left() + GAP).max(view.left()), (at.crop.right() - GAP).min(view.right()));
                (across, bottom - size.y, bottom, (at.crop.top() + GAP).max(view.top()))
            }
            Place::Above => (view.x_range(), at.crop.top() - GAP - size.y, view.bottom(), view.top()),
        };
        let down_to = if place == Place::Below { lowest - spare } else { lowest };
        let up_to = if place == Place::Below { highest } else { highest + spare };
        if top < up_to || top + size.y > down_to {
            continue;
        }
        // beside the overview map where it stands at the same height (and a little longer, as above)
        let near = if aside { MAP_GAP + SPARE } else { MAP_GAP };
        let map = at.map.filter(|m| top < m.bottom() + near && top + size.y > m.top() - near);
        let left = across.min;
        let right = map.map_or(across.max, |m| across.max.min(m.left() - MAP_GAP));
        if right - left < size.x + spare {
            continue;
        }
        let x = (seen.center().x - size.x / 2.0).clamp(left, right - size.x);
        let r = Rect::from_min_size(pos2(x, top), size);
        if at.info_line.is_some_and(|l| l.expand(MARGIN - 0.5 + spare).intersects(r)) {
            continue;
        }
        let aside = map.is_some_and(|m| seen.center().x + size.x / 2.0 > m.left() - MAP_GAP - if aside { SPARE } else { 0.0 });
        return Some((place, aside, r));
    }
    None
}

/// The size asked for a crop of `full` pixels by the export's `resize`, and whether only Don't Enlarge holds it there.
fn exported(full: (usize, usize), resize: Option<&Resize>) -> ((usize, usize), bool) {
    let (w, h) = (full.0 as f64, full.1 as f64);
    resize.map_or((full, false), |r| (r.apply(w, h), r.held_back(w, h)))
}

/// The size of the file an export of the photo `p` under `resize` writes, and whether only Don't Enlarge holds it there.
/// The render has the last word, as in the export: it is asked for the size worked out from whole pixels, and takes the
/// crop's true shape instead where the two are too far apart (a tiny crop enlarged, a thin one made small).
fn file_size(p: &Photo, resize: Option<&Resize>) -> ((usize, usize), bool) {
    let (px, held_back) = exported(output_size(p, &ExportOptions::default()), resize);
    let (w, h) = (p.width.max(1) as usize, p.height.max(1) as usize);
    let request = lcc_pipeline::RenderRequest::exact(px.0, px.1);
    (lcc_pipeline::output_size(w, h, &p.develop, lcc_engine::media::render_lens(p), &request), held_back)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: Vec2 = vec2(90.0, 22.0);

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect::from_min_max(pos2(x0, y0), pos2(x1, y1))
    }

    fn at(crop: Rect) -> At {
        At { crop, view: rect(0.0, 0.0, 1000.0, 700.0), map: None, info_line: None, readout: None }
    }

    /// The crop box's handles, as large as they are taken hold of.
    fn handles(c: Rect) -> Vec<Rect> {
        let (m, s) = (c.center(), Vec2::splat(28.0));
        let corners = [c.left_top(), c.right_top(), c.right_bottom(), c.left_bottom()];
        let edges = [pos2(m.x, c.top()), pos2(c.right(), m.y), pos2(m.x, c.bottom()), pos2(c.left(), m.y)];
        corners.into_iter().chain(edges).map(|q| Rect::from_center_size(q, s)).collect()
    }

    #[test]
    fn it_stands_below_else_inside_else_above_and_never_on_a_handle_or_the_map() {
        let map = rect(800.0, 560.0, 990.0, 690.0);
        for (crop, want) in [
            (rect(200.0, 100.0, 800.0, 500.0), Some(Place::Below)),
            (rect(48.0, 48.0, 952.0, 652.0), Some(Place::Below)),
            (rect(200.0, 300.0, 800.0, 690.0), Some(Place::Inside)),
            // zoomed in: the lower edge, then every edge, is out of view
            (rect(200.0, 300.0, 800.0, 1500.0), Some(Place::Inside)),
            (rect(-900.0, -900.0, 2000.0, 1500.0), Some(Place::Inside)),
            // too small to hold it
            (rect(300.0, 660.0, 330.0, 680.0), Some(Place::Above)),
            (rect(400.0, 300.0, 410.0, 310.0), Some(Place::Below)),
            // out of view
            (rect(400.0, 800.0, 500.0, 900.0), None),
            (rect(f32::NAN, 0.0, 10.0, 10.0), None),
        ] {
            for map in [None, Some(map)] {
                let at = At { map, ..at(crop) };
                let got = place(&at, SIZE, Held::Fresh, false);
                assert_eq!(got.map(|g| g.0), want, "{crop:?}");
                let Some((_, _, r)) = got else { continue };
                assert!(at.view.contains_rect(r), "{crop:?}: {r:?}");
                assert!(handles(crop).iter().all(|h| !h.intersects(r)), "{crop:?}: {r:?} is on a handle");
                assert!(map.is_none_or(|m| !m.intersects(r)), "{crop:?}: {r:?} is on the map");
            }
        }
        // the shot info line under the photo: inside the box that ends there, below one that ends well above it
        let line = rect(420.0, 655.0, 580.0, 673.0);
        for (bottom, want) in [(652.0, Place::Inside), (400.0, Place::Below)] {
            let at = At { info_line: Some(line), ..at(rect(48.0, 48.0, 952.0, bottom)) };
            let (place, _, r) = place(&at, SIZE, Held::Fresh, false).unwrap();
            assert!(place == want && !r.intersects(line), "{bottom}: {place:?} {r:?}");
        }
        // a window too small for it anywhere
        let small = At { view: rect(0.0, 0.0, 60.0, 400.0), ..at(rect(10.0, 50.0, 50.0, 200.0)) };
        assert!(place(&small, SIZE, Held::Fresh, false).is_none());
    }

    /// An edge pulled slowly past the limit and a trembling hand there: one change, not one per frame.
    #[test]
    fn it_changes_its_place_once_and_returns_only_with_room_to_spare() {
        let mut held = Held::Fresh;
        let mut go = |bottom: f32| {
            let got = place(&at(rect(200.0, 100.0, 800.0, bottom)), SIZE, held, false).unwrap();
            held = Held::At(got.0);
            got.0
        };
        let limit = 700.0 - MARGIN - SIZE.y - GAP;
        assert_eq!(go(limit - 1.0), Place::Below);
        assert_eq!(go(limit + 1.0), Place::Inside);
        for _ in 0..5 {
            assert_eq!(go(limit - 2.0), Place::Inside);
            assert_eq!(go(limit + 2.0), Place::Inside);
        }
        assert_eq!(go(limit - SPARE - 1.0), Place::Below);
    }

    /// Red is a file that would be larger without Don't Enlarge: just below, at and just above each mode's limit.
    #[test]
    fn red_starts_just_past_the_crops_own_size_in_every_mode() {
        use lcc_engine::export::ResizeMode as M;
        let (w, h) = (3000usize, 2000usize);
        for (mode, below, same, above) in [
            (M::LongEdge, (2999.0, 0), (3000.0, 0), (3001.0, 0)),
            (M::ShortEdge, (1999.0, 0), (2000.0, 0), (2001.0, 0)),
            (M::Width, (2999.0, 0), (3000.0, 0), (3001.0, 0)),
            (M::Height, (1999.0, 0), (2000.0, 0), (2001.0, 0)),
            (M::WidthHeight, (2999.0, 2000), (3000.0, 2000), (3001.0, 2001)),
            (M::Dimensions, (1999.0, 3000), (2000.0, 3000), (2001.0, 3002)),
            (M::Megapixels, (5.99, 0), (6.0, 0), (6.01, 0)),
            (M::Percent, (99.0, 0), (100.0, 0), (101.0, 0)),
        ] {
            let at = |(value, height): (f32, u32), dont_enlarge| exported((w, h), Some(&Resize { mode, value, height, dont_enlarge }));
            let small = at(below, true);
            assert!(!small.1 && small.0.0 * small.0.1 < w * h, "{mode:?} below: {small:?}");
            assert_eq!(at(same, true), ((w, h), false), "{mode:?} at");
            assert_eq!(at(above, true), ((w, h), true), "{mode:?} above");
            let large = at(above, false);
            assert!(!large.1 && large.0.0 * large.0.1 > w * h, "{mode:?} above, enlarged: {large:?}");
        }
        assert_eq!(exported((10, 5), None), ((10, 5), false), "full size");
    }
}
