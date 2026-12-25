//! Zoom and pan of the Export tab's picture: where it stands, nothing about rendering or drawing.
//!
//! The scale is screen pixels per file pixel, so 1 is one file pixel on one physical screen pixel at any display
//! scaling. "Home" is the whole picture, never enlarged ([`crate::export_fit::place`]).

use egui::{Pos2, Rect, Vec2, pos2, vec2};
use lcc_catalog::PhotoId;

use crate::export_fit::{self, Placed};

/// The closest zoom: 16 screen pixels per file pixel, as in the loupe.
pub(crate) const MAX_SCALE: f32 = 16.0;

/// The zoom commands the tab takes for itself, so that they do not act on the loupe.
pub(crate) fn is_zoom_command(id: &str) -> bool {
    matches!(id, "view.zoomToggle" | "view.zoomFit" | "view.zoomFitAll" | "view.zoom100" | "view.zoomIn" | "view.zoomOut")
}

/// The picture as it was last drawn: what keys and gestures act on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub area: Rect,
    pub ppp: f32,
    /// The file's size in pixels.
    pub file: [usize; 2],
}

impl View {
    fn ppp(&self) -> f32 {
        if self.ppp.is_finite() && self.ppp > 0.0 { self.ppp } else { 1.0 }
    }

    /// The area in whole screen pixels.
    fn room(&self) -> Vec2 {
        let side = |v: f32| if v.is_finite() { (v * self.ppp()).floor().max(1.0) } else { 1.0 };
        vec2(side(self.area.width()), side(self.area.height()))
    }

    fn file_px(&self) -> Vec2 {
        vec2(self.file[0].max(1) as f32, self.file[1].max(1) as f32)
    }

    fn home(&self) -> Placed {
        export_fit::place(self.file, self.area, self.ppp())
    }

    /// The area's corner on the screen's pixel grid.
    fn corner(&self) -> Pos2 {
        pos2((self.area.left() * self.ppp()).round(), (self.area.top() * self.ppp()).round())
    }
}

#[derive(Debug, Default)]
pub(crate) struct Zoom {
    /// What the zoom belongs to: another photo or export size starts at home.
    of: Option<(PhotoId, [usize; 2])>,
    /// `None`: home.
    scale: Option<f32>,
    /// The point of the picture (0 to 1 each way) at the middle of the area.
    centre: (f32, f32),
    view: Option<View>,
}

impl Zoom {
    /// The picture of photo `id` is drawn as `view`.
    pub(crate) fn see(&mut self, id: PhotoId, view: View) {
        if self.of != Some((id, view.file)) {
            *self = Self { of: Some((id, view.file)), scale: None, centre: (0.5, 0.5), view: None };
        }
        // a larger window can hold what was zoomed: that is home again
        if self.scale.is_some_and(|s| s <= view.home().scale) {
            self.scale = None;
        }
        self.view = Some(view);
    }

    /// Nothing is shown that can be zoomed.
    pub(crate) fn forget(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn zoomed(&self) -> bool {
        self.scale.is_some()
    }

    /// Where the whole picture stands now; larger than the area when zoomed in far. `None` before [`Self::see`].
    pub(crate) fn placed(&self) -> Option<Placed> {
        let view = self.view?;
        let Some(scale) = self.scale else { return Some(view.home()) };
        let (room, size) = (view.room(), view.file_px() * scale);
        let offset = |room: f32, size: f32, centre: f32| {
            if size <= room { ((room - size) / 2.0).round() } else { (room / 2.0 - centre * size).clamp(room - size, 0.0).round() }
        };
        let at = view.corner() + vec2(offset(room.x, size.x, self.centre.0), offset(room.y, size.y, self.centre.1));
        let rect = Rect::from_min_size(pos2(at.x / view.ppp(), at.y / view.ppp()), size / view.ppp());
        Some(Placed { rect, px: [size.x.round() as usize, size.y.round() as usize], scale })
    }

    /// Show at `scale`, keeping the picture's point under `anchor` there. At or below home's scale: home.
    pub(crate) fn set(&mut self, scale: f32, anchor: Pos2) {
        let (Some(view), Some(now)) = (self.view, self.placed()) else { return };
        if !scale.is_finite() || scale <= view.home().scale {
            (self.scale, self.centre) = (None, (0.5, 0.5));
            return;
        }
        let scale = scale.min(MAX_SCALE);
        let ppp = view.ppp();
        // the picture's point under the anchor, in file pixels
        let under = (anchor - now.rect.min) * ppp / now.scale.max(f32::MIN_POSITIVE);
        let in_room = vec2(anchor.x * ppp, anchor.y * ppp) - view.corner().to_vec2();
        let (room, size) = (view.room(), view.file_px() * scale);
        let centre = |room: f32, size: f32, anchor: f32, under: f32| {
            if size <= room {
                return 0.5;
            }
            let offset = (anchor - under * scale).clamp(room - size, 0.0);
            (room / 2.0 - offset) / size
        };
        self.centre = (centre(room.x, size.x, in_room.x, under.x), centre(room.y, size.y, in_room.y, under.y));
        self.scale = Some(scale);
    }

    /// Scale by `factor` about `anchor` (wheel, pinch).
    pub(crate) fn zoom_by(&mut self, factor: f32, anchor: Pos2) {
        if let Some(now) = self.placed()
            && factor.is_finite()
            && factor > 0.0
            && factor != 1.0
        {
            self.set(now.scale * factor, anchor);
        }
    }

    /// Move the picture with the pointer by `delta` points.
    pub(crate) fn pan(&mut self, delta: Vec2) {
        let (Some(view), Some(now), Some(_)) = (self.view, self.placed(), self.scale) else { return };
        if !delta.is_finite() {
            return;
        }
        let ppp = view.ppp();
        // from where the picture stands, so that a drag past an edge does not have to be dragged back
        let middle = (view.corner().to_vec2() + view.room() / 2.0) / ppp;
        let point = (middle - now.rect.min.to_vec2() - delta) / now.rect.size();
        self.centre = (point.x.clamp(0.0, 1.0), point.y.clamp(0.0, 1.0));
    }

    /// A click, `Z` or `Space`: home and back. A picture larger than the area goes to 1:1; one shown at 1:1
    /// already goes to the largest whole multiple that still fits, at least 2.
    pub(crate) fn toggle(&mut self, anchor: Pos2) {
        let Some(view) = self.view else { return };
        if self.scale.is_some() {
            (self.scale, self.centre) = (None, (0.5, 0.5));
            return;
        }
        let target = if view.home().scale < 1.0 {
            1.0
        } else {
            let fits = view.room() / view.file_px();
            fits.x.min(fits.y).floor().clamp(2.0, MAX_SCALE)
        };
        self.set(target, anchor);
    }

    /// One of the tab's zoom commands ([`is_zoom_command`]), about the middle of the area.
    pub(crate) fn command(&mut self, id: &str) {
        let Some(view) = self.view else { return };
        let middle = view.area.center();
        match id {
            "view.zoomToggle" => self.toggle(middle),
            "view.zoomFit" | "view.zoomFitAll" => (self.scale, self.centre) = (None, (0.5, 0.5)),
            "view.zoom100" => self.set(1.0, middle),
            "view.zoomIn" | "view.zoomOut" => {
                let now = self.placed().map_or(1.0, |p| p.scale) * 100.0;
                match crate::state::zoom_step(now, id == "view.zoomIn") {
                    Some(p) => self.set(p / 100.0, middle),
                    None => (self.scale, self.centre) = (None, (0.5, 0.5)),
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn zoom(file: [usize; 2], ppp: f32) -> Zoom {
        let area = Rect::from_min_size(pos2(10.3, 40.0), vec2(800.0, 600.0));
        let mut z = Zoom::default();
        z.see(PhotoId(1), View { area, ppp, file });
        z
    }

    /// The file pixel under a screen point.
    fn under(z: &Zoom, at: Pos2) -> Vec2 {
        let p = z.placed().unwrap();
        (at - p.rect.min) * z.view.unwrap().ppp / p.scale
    }

    #[test]
    fn one_to_one_is_one_file_pixel_on_one_screen_pixel_at_any_display_scaling() {
        for ppp in [1.0, 1.25, 1.5] {
            let mut z = zoom([6000, 4000], ppp);
            z.command("view.zoom100");
            let p = z.placed().unwrap();
            assert_eq!((p.scale, p.px), (1.0, [6000, 4000]), "{ppp}");
            assert!((p.rect.width() * ppp - 6000.0).abs() < 0.01, "{ppp}");
            for corner in [p.rect.left(), p.rect.top()] {
                assert!((corner * ppp - (corner * ppp).round()).abs() < 0.01, "{ppp}: on the pixel grid, {corner}");
            }
        }
    }

    #[test]
    fn the_point_under_the_pointer_stays_there() {
        let mut z = zoom([6000, 4000], 1.25);
        let at = pos2(300.0, 250.0);
        let before = under(&z, at);
        for factor in [8.0, 1.7, 0.6] {
            z.zoom_by(factor, at);
            let after = under(&z, at);
            assert!((after - before).length() < 12.0, "{factor}: {before:?} {after:?}");
        }
    }

    #[test]
    fn a_pan_stops_at_the_edges_and_comes_straight_back() {
        let mut z = zoom([6000, 4000], 1.0);
        z.command("view.zoom100");
        z.pan(vec2(100_000.0, 100_000.0));
        let left = z.placed().unwrap().rect.min;
        assert!((left.x - 10.0).abs() < 1.0 && (left.y - 40.0).abs() < 1.0, "the picture's corner in the area's: {left:?}");
        z.pan(vec2(-50.0, 0.0));
        assert!((z.placed().unwrap().rect.left() - (left.x - 50.0)).abs() < 1.0);
    }

    #[test]
    fn a_toggle_goes_to_one_to_one_or_to_the_largest_whole_multiple_and_back() {
        let mut large = zoom([6000, 4000], 1.0);
        large.toggle(pos2(400.0, 300.0));
        assert_eq!(large.placed().unwrap().scale, 1.0);
        large.toggle(pos2(400.0, 300.0));
        assert!(!large.zoomed());
        let mut small = zoom([204, 136], 1.0);
        small.toggle(pos2(400.0, 300.0));
        assert_eq!(small.placed().unwrap().scale, 3.0, "800 px hold 204 px three times");
        let mut nearly = zoom([700, 500], 1.0);
        nearly.toggle(pos2(400.0, 300.0));
        assert_eq!(nearly.placed().unwrap().scale, 2.0, "at least double");
    }

    #[test]
    fn zoom_steps_never_go_below_home() {
        let mut z = zoom([204, 136], 1.0);
        z.command("view.zoomOut");
        assert!(!z.zoomed());
        z.command("view.zoomIn");
        assert_eq!(z.placed().unwrap().scale, 2.0);
        z.command("view.zoomOut");
        assert!(!z.zoomed());
        for _ in 0..20 {
            z.command("view.zoomIn");
        }
        assert_eq!(z.placed().unwrap().scale, MAX_SCALE);
    }

    #[test]
    fn another_photo_or_size_starts_at_home_and_nothing_else_does() {
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0));
        let view = |file| View { area, ppp: 1.0, file };
        let mut z = Zoom::default();
        z.see(PhotoId(1), view([6000, 4000]));
        z.command("view.zoom100");
        z.pan(vec2(30.0, 0.0));
        let at = z.placed().unwrap().rect;
        z.see(PhotoId(1), view([6000, 4000]));
        assert_eq!(z.placed().unwrap().rect, at, "drawn again: zoom and place stay");
        z.see(PhotoId(1), view([2048, 1365]));
        assert!(!z.zoomed(), "another size");
        z.command("view.zoom100");
        z.see(PhotoId(2), view([2048, 1365]));
        assert!(!z.zoomed(), "another photo");
    }

    #[test]
    fn hostile_numbers_do_not_panic() {
        let mut z = zoom([0, 0], f32::NAN);
        z.set(f32::NAN, pos2(f32::NAN, 0.0));
        z.zoom_by(f32::INFINITY, pos2(0.0, 0.0));
        z.pan(vec2(f32::NAN, 1.0));
        z.command("view.zoomIn");
        assert!(z.placed().is_some());
    }
}
