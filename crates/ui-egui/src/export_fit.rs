//! Where the Export tab's picture stands and what is written beside it: sizes and scale only. Rendering is
//! `export_picture`, drawing is `export_module`.

use egui::{Rect, pos2, vec2};

/// A file up to this long on its long edge is rendered at its real size and then scaled down to the view.
const REAL_UP_TO: usize = 2560;
/// A longer file's smaller render grows in these steps, so resizing the window does not render at every width.
const CAP_STEP: usize = 256;

/// A file's picture in an area of the window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placed {
    /// Where it is drawn, in points, its corner on a whole screen pixel.
    pub rect: Rect,
    /// The screen pixels it covers.
    pub px: [usize; 2],
    /// Screen pixels per file pixel, at most 1.
    pub scale: f32,
}

/// The picture of a `file` of that many pixels, centred in `area`: scaled down to fit, never enlarged (one file
/// pixel is at most one screen pixel).
pub(crate) fn place(file: [usize; 2], area: Rect, ppp: f32) -> Placed {
    let ppp = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
    let room = |v: f32| if v.is_finite() { (v * ppp).floor().max(1.0) } else { 1.0 };
    let (rw, rh) = (room(area.width()), room(area.height()));
    let (fw, fh) = (file[0].max(1) as f32, file[1].max(1) as f32);
    let scale = (rw / fw).min(rh / fh).min(1.0);
    let (w, h) = ((fw * scale).round().clamp(1.0, rw), (fh * scale).round().clamp(1.0, rh));
    let middle = area.center().to_vec2() * ppp;
    let corner = pos2((middle.x - w / 2.0).round() / ppp, (middle.y - h / 2.0).round() / ppp);
    Placed { rect: Rect::from_min_size(corner, vec2(w, h) / ppp), px: [w as usize, h as usize], scale }
}

/// The longest edge to render for a `file` shown on `px` screen pixels; `u32::MAX`: the file's own size.
pub(crate) fn render_edge(file: [usize; 2], px: [usize; 2]) -> u32 {
    let long = file[0].max(file[1]);
    if long <= REAL_UP_TO || px == file {
        return u32::MAX;
    }
    let edge = px[0].max(px[1]).max(1).div_ceil(CAP_STEP).saturating_mul(CAP_STEP);
    if edge >= long { u32::MAX } else { u32::try_from(edge).unwrap_or(u32::MAX) }
}

/// What the export writes, as far as the label says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The picture shown, at a size of its own: the label has its scale.
    Picture,
    Original,
    /// A DNG holding the raw data.
    RawDng,
    LossyDng,
}

/// The scale as whole percent; never "100" for a picture that is scaled down.
fn percent(scale: f32) -> String {
    if scale >= 1.0 {
        return format!("{:.0}", scale * 100.0);
    }
    let p = (scale * 100.0).round().min(99.0);
    if p < 1.0 { "<1".into() } else { format!("{p:.0}") }
}

/// The line beside the picture: the file's size, with the picture's scale or what the file is.
pub(crate) fn label(kind: Kind, size: [usize; 2], scale: f32) -> String {
    let px = format!("{} × {} px", size[0], size[1]);
    let what = match kind {
        Kind::Picture => return format!("{px} · {} %", percent(scale)),
        Kind::Original => crate::i18n::tr("Original file, unchanged"),
        Kind::RawDng => crate::i18n::tr("DNG with raw data"),
        Kind::LossyDng => crate::i18n::tr("Lossy DNG"),
    };
    format!("{what} · {px}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(w: f32, h: f32) -> Rect {
        Rect::from_min_size(pos2(10.3, 20.7), vec2(w, h))
    }

    #[test]
    fn a_small_file_covers_one_screen_pixel_per_file_pixel_at_any_windows_scaling() {
        for ppp in [1.0, 1.25, 1.5] {
            let at = place([204, 136], area(800.0, 600.0), ppp);
            assert_eq!((at.px, at.scale), ([204, 136], 1.0), "{ppp}");
            assert!((at.rect.width() * ppp - 204.0).abs() < 1e-3, "{ppp}: {:?}", at.rect);
            for corner in [at.rect.left(), at.rect.top()] {
                assert!((corner * ppp - (corner * ppp).round()).abs() < 1e-3, "{ppp}: on a whole screen pixel, {corner}");
            }
        }
    }

    #[test]
    fn a_large_file_is_scaled_down_to_fit_and_says_by_how_much() {
        let at = place([2048, 1365], area(1024.0, 900.0), 1.0);
        assert_eq!(at.px, [1024, 683]);
        assert_eq!(label(Kind::Picture, [2048, 1365], at.scale), "2048 × 1365 px · 50 %");
        let portrait = place([1365, 2048], area(900.0, 512.0), 1.5);
        assert_eq!(portrait.px[1], 768, "the height limits a portrait");
        assert_eq!(label(Kind::Picture, [204, 136], 1.0), "204 × 136 px · 100 %");
        assert_eq!(label(Kind::Picture, [204, 136], 7.0), "204 × 136 px · 700 %", "zoomed in");
        assert_eq!(label(Kind::Picture, [2000, 1000], 0.999), "2000 × 1000 px · 99 %", "scaled down is never 100 %");
        assert_eq!(label(Kind::Original, [8256, 5504], 0.1), "Original file, unchanged · 8256 × 5504 px");
    }

    #[test]
    fn only_a_large_file_that_does_not_fit_is_rendered_smaller() {
        assert_eq!(render_edge([2048, 1365], [900, 600]), u32::MAX, "up to 2560 px: the real size");
        assert_eq!(render_edge([3000, 2000], [3000, 2000]), u32::MAX, "it fits: the real size");
        assert_eq!(render_edge([8256, 5504], [900, 600]), 1024);
        assert_eq!(render_edge([8256, 5504], [1025, 683]), 1280);
        assert_eq!(render_edge([2600, 1700], [2570, 1680]), u32::MAX, "a step past the file is the file");
    }

    #[test]
    fn hostile_numbers_do_not_panic() {
        for ppp in [0.0, f32::NAN, f32::INFINITY] {
            let at = place([0, 0], area(f32::NAN, -5.0), ppp);
            assert!(at.px[0] >= 1 && at.px[1] >= 1, "{at:?}");
        }
        assert_eq!(render_edge([usize::MAX, 1], [usize::MAX - 1, 1]), u32::MAX);
    }
}
