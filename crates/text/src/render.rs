//! PhotoCraft's `text::render` (MIT), without its document surfaces and warp.

use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::DrawSettings;
use skrifa::{GlyphId, MetadataProvider};

use crate::layout::{GlyphOrient, PlacedGlyph, TextLayout};
use crate::raster::{Bounds, Coverage, LineSink, Pen, Xform, rect_to};
use crate::style::{AntiAlias, Color};

pub const FAUX_ITALIC_DEG: f32 = 12.0;
pub const FAUX_BOLD_RADIUS: f32 = 0.018;
/// Longest side [`ink_rect`] reports; wider ink is not a rectangle worth drawing (the sum of two such
/// sides still fits `i32` arithmetic and `usize` on 32-bit targets).
const MAX_PIXELS: u64 = 256 * 1024 * 1024;

/// Working memory per rasterized pixel: the f32 RGBA accumulator (16 B) plus one f32 coverage plane (4 B).
pub const BYTES_PER_PIXEL: u64 = 20;
/// Most working memory [`rasterize`] takes for one text box (about 1 GiB; 256 MiB where `usize` is 32 bits).
/// Callers that only need part of a huge box use [`rasterize_clipped`].
pub const MAX_RASTER_BYTES: u64 = if cfg!(target_pointer_width = "64") { 1 << 30 } else { 256 << 20 };

/// Why [`rasterize`] drew nothing for text that has ink. A closed vocabulary: callers branch on it
/// (warn, clip and retry) instead of mistaking the refusal for empty text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The ink rectangle needs more than [`MAX_RASTER_BYTES`] of working memory.
    TooLarge,
    /// The allocator refused the buffer.
    OutOfMemory,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rendered {
    pub x0: i32,
    pub y0: i32,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<f32>,
    /// `Some` when the text has ink but was not drawn (nothing in `rgba`); `None` for drawn text and for empty text.
    pub refused: Option<Refusal>,
}

impl Rendered {
    pub fn to_rgba8(&self) -> Vec<u8> {
        self.rgba.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect()
    }
}

fn draw(layout: &TextLayout, transform: &Xform, sink: &mut impl LineSink, only_color: Option<&Color>) {
    for g in &layout.glyphs {
        let Some(st) = layout.styles.get(g.style as usize) else { continue };
        if only_color.is_some_and(|c| c != &st.color) {
            continue;
        }
        let Some(face) = layout.faces.get(g.face as usize) else { continue };
        let Ok(font) = skrifa::FontRef::from_index(face.font.data.as_ref(), face.font.index) else {
            continue;
        };
        let Some(outline) = font.outline_glyphs().get(GlyphId::new(g.id)) else {
            continue;
        };
        let coords: Vec<NormalizedCoord> = face.coords.iter().map(|&c| NormalizedCoord::from_bits(c)).collect();
        let glyph = glyph_xform(layout, g, face.skew_deg);
        let bold = st.faux_bold || face.embolden;
        let r = (face.size_px * FAUX_BOLD_RADIUS) as f64;
        let offsets: &[(f64, f64)] = if bold {
            &[(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (0.7, 0.7), (-0.7, -0.7), (0.7, -0.7), (-0.7, 0.7)]
        } else {
            &[(0.0, 0.0)]
        };
        for &(ox, oy) in offsets {
            let local = Xform([1.0, 0.0, 0.0, 1.0, ox * r, oy * r]).mul(&glyph);
            let settings = DrawSettings::unhinted(Size::new(face.size_px), LocationRef::new(&coords));
            let mut pen = Pen::new(&mut *sink, transform.mul(&local));
            if outline.draw(settings, &mut pen).is_ok() {
                skrifa::outline::OutlinePen::close(&mut pen);
            }
        }
    }
    for d in &layout.decorations {
        let Some(st) = layout.styles.get(d.style as usize) else { continue };
        if only_color.is_some_and(|c| c != &st.color) {
            continue;
        }
        rect_to(sink, transform, d.x0 as f64, d.y0 as f64, d.x1 as f64, d.y1 as f64);
    }
}

pub fn glyph_xform(layout: &TextLayout, g: &PlacedGlyph, face_skew_deg: f32) -> Xform {
    let Some(st) = layout.styles.get(g.style as usize) else { return Xform([1.0, 0.0, 0.0, -1.0, g.x as f64, g.y as f64]) };
    let hs = if st.horizontal_scale > 0.0 { st.horizontal_scale } else { 1.0 } as f64;
    let vs = if st.vertical_scale > 0.0 { st.vertical_scale } else { 1.0 } as f64;
    let skew_deg = if st.faux_italic { FAUX_ITALIC_DEG } else { 0.0 } + face_skew_deg;
    let skew = (skew_deg as f64).to_radians().tan() * vs;
    let shift = (st.baseline_shift_pt * layout.px_per_pt) as f64;
    let (x, y) = (g.x as f64, g.y as f64);
    match g.orient {
        GlyphOrient::Horizontal => Xform([hs, 0.0, skew, -vs, x, y - shift]),
        GlyphOrient::Upright => Xform([hs, 0.0, skew, -vs, x + shift, y]),
        GlyphOrient::Rotated => Xform([0.0, 1.0, -1.0, 0.0, x, y]).mul(&Xform([hs, 0.0, skew, -vs, 0.0, -shift])),
    }
}

/// The integer pixel rectangle around `bounds` (one pixel of margin), clamped to `i32`; `None` when
/// it is empty or not finite.
fn clamped_rect([x0, y0, x1, y1]: [f64; 4]) -> Option<[i32; 4]> {
    if ![x0, y0, x1, y1].into_iter().all(f64::is_finite) {
        return None;
    }
    let min = f64::from(i32::MIN);
    let max = f64::from(i32::MAX);
    let (x0, y0, x1, y1) = (
        (x0.floor() - 1.0).clamp(min, max),
        (y0.floor() - 1.0).clamp(min, max),
        (x1.ceil() + 1.0).clamp(min, max),
        (y1.ceil() + 1.0).clamp(min, max),
    );
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0 as i32, y0 as i32, x1 as i32, y1 as i32])
}

/// [`clamped_rect`] limited to sides of at most [`MAX_PIXELS`].
fn rect_from_bounds(bounds: [f64; 4]) -> Option<[i32; 4]> {
    clamped_rect(bounds)
        .filter(|&[x0, y0, x1, y1]| i64::from(x1) - i64::from(x0) <= MAX_PIXELS as i64 && i64::from(y1) - i64::from(y0) <= MAX_PIXELS as i64)
}

fn ink_bounds(layout: &TextLayout, transform: &Xform) -> Option<[f64; 4]> {
    let mut b = Bounds::default();
    draw(layout, transform, &mut b, None);
    b.rect
}

pub fn ink_rect(layout: &TextLayout, transform: &Xform) -> Option<[i32; 4]> {
    ink_bounds(layout, transform).and_then(rect_from_bounds)
}

/// Whether a `width` x `height` raster fits [`MAX_RASTER_BYTES`] (checked arithmetic, no overflow).
fn raster_fits(width: u64, height: u64) -> bool {
    width.checked_mul(height).and_then(|p| p.checked_mul(BYTES_PER_PIXEL)).is_some_and(|bytes| bytes <= MAX_RASTER_BYTES)
}

/// The overlap of two `[x0, y0, x1, y1]` rectangles, `None` when they do not overlap.
fn intersect([ax0, ay0, ax1, ay1]: [i32; 4], [bx0, by0, bx1, by1]: [i32; 4]) -> Option<[i32; 4]> {
    let r = [ax0.max(bx0), ay0.max(by0), ax1.min(bx1), ay1.min(by1)];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

fn refused(why: Refusal) -> Rendered {
    Rendered { refused: Some(why), ..Rendered::default() }
}

/// Rasterize all of the layout's ink. Text whose ink rectangle needs more than [`MAX_RASTER_BYTES`] is
/// not drawn and comes back with [`Rendered::refused`] set; use [`rasterize_clipped`] when only part
/// of the box (the visible part) is wanted.
pub fn rasterize(layout: &TextLayout, transform: &Xform, antialias: AntiAlias) -> Rendered {
    rasterize_clipped(layout, transform, antialias, None)
}

/// [`rasterize`] restricted to `clip` (`[x0, y0, x1, y1]` in output pixels): only the overlap of the
/// ink with `clip` is allocated and drawn, with the same coverage the unclipped raster has there.
pub fn rasterize_clipped(layout: &TextLayout, transform: &Xform, antialias: AntiAlias, clip: Option<[i32; 4]>) -> Rendered {
    let Some(ink) = ink_bounds(layout, transform).and_then(clamped_rect) else { return Rendered::default() };
    let rect = match clip {
        Some(c) => intersect(ink, c),
        None => Some(ink),
    };
    let Some([x0, y0, x1, y1]) = rect else { return Rendered::default() };
    let (w64, h64) = ((i64::from(x1) - i64::from(x0)) as u64, (i64::from(y1) - i64::from(y0)) as u64);
    if !raster_fits(w64, h64) {
        return refused(Refusal::TooLarge);
    }
    let (Ok(w), Ok(h)) = (usize::try_from(w64), usize::try_from(h64)) else { return refused(Refusal::TooLarge) };
    let Some(len) = w.checked_mul(h).and_then(|p| p.checked_mul(4)) else { return refused(Refusal::TooLarge) };
    let mut acc: Vec<f32> = Vec::new();
    if acc.try_reserve_exact(len).is_err() {
        return refused(Refusal::OutOfMemory);
    }
    acc.resize(len, 0.0);
    let xf = Xform([1.0, 0.0, 0.0, 1.0, -f64::from(x0), -f64::from(y0)]).mul(transform);
    let mut colors: Vec<Color> = Vec::new();
    for st in &layout.styles {
        if !colors.contains(&st.color) {
            colors.push(st.color);
        }
    }
    for c in &colors {
        let Some(mut cov) = Coverage::try_new(w, h) else { return refused(Refusal::OutOfMemory) };
        draw(layout, &xf, &mut cov, Some(c));
        let cov = cov.finish();
        let comps = [c.r, c.g, c.b];
        let a = c.alpha.clamp(0.0, 1.0);
        for (px, &cv) in acc.as_chunks_mut::<4>().0.iter_mut().zip(cov.iter()) {
            let cv = if antialias == AntiAlias::None { if cv >= 0.5 { 1.0 } else { 0.0 } } else { cv };
            let s = cv * a;
            if s <= 0.0 {
                continue;
            }
            let keep = 1.0 - s;
            for (v, comp) in px.iter_mut().zip(comps) {
                *v = comp * s + *v * keep;
            }
            if let Some(alpha) = px.get_mut(3) {
                *alpha = s + *alpha * keep;
            }
        }
    }
    for px in acc.as_chunks_mut::<4>().0 {
        let a = px.get(3).copied().unwrap_or(0.0);
        if a > 0.0 {
            for v in px.iter_mut().take(3) {
                *v = (*v / a).clamp(0.0, 1.0);
            }
        }
    }
    Rendered { x0, y0, width: w, height: h, rgba: acc, refused: None }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PathEl {
    MoveTo([f64; 2]),
    LineTo([f64; 2]),
    QuadTo([f64; 2], [f64; 2]),
    CurveTo([f64; 2], [f64; 2], [f64; 2]),
    Close,
}

struct Recorder {
    glyph: Xform,
    post: Xform,
    out: Vec<PathEl>,
}

impl Recorder {
    fn map(&self, x: f32, y: f32) -> [f64; 2] {
        let (tx, ty) = self.glyph.apply(f64::from(x), f64::from(y));
        let (dx, dy) = self.post.apply(tx, ty);
        [dx, dy]
    }
}

impl skrifa::outline::OutlinePen for Recorder {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        self.out.push(PathEl::MoveTo(p));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.map(x, y);
        self.out.push(PathEl::LineTo(p));
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (c, p) = (self.map(cx0, cy0), self.map(x, y));
        self.out.push(PathEl::QuadTo(c, p));
    }
    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let (a, b, p) = (self.map(cx0, cy0), self.map(cx1, cy1), self.map(x, y));
        self.out.push(PathEl::CurveTo(a, b, p));
    }
    fn close(&mut self) {
        self.out.push(PathEl::Close);
    }
}

pub fn outlines(layout: &TextLayout, transform: &Xform) -> Vec<Vec<PathEl>> {
    let mut glyphs = Vec::new();
    for g in &layout.glyphs {
        let Some(face) = layout.faces.get(g.face as usize) else { continue };
        let Ok(font) = skrifa::FontRef::from_index(face.font.data.as_ref(), face.font.index) else {
            continue;
        };
        let Some(outline) = font.outline_glyphs().get(GlyphId::new(g.id)) else {
            continue;
        };
        let coords: Vec<NormalizedCoord> = face.coords.iter().map(|&c| NormalizedCoord::from_bits(c)).collect();
        let glyph = glyph_xform(layout, g, face.skew_deg);
        let mut rec = Recorder { glyph, post: *transform, out: Vec::new() };
        let settings = DrawSettings::unhinted(Size::new(face.size_px), LocationRef::new(&coords));
        if outline.draw(settings, &mut rec).is_ok() && !rec.out.is_empty() {
            glyphs.push(rec.out);
        }
    }
    glyphs
}

#[cfg(test)]
mod tests {
    use super::{BYTES_PER_PIXEL, MAX_PIXELS, MAX_RASTER_BYTES, clamped_rect, intersect, raster_fits, rect_from_bounds};

    #[test]
    fn bounds_are_clipped_without_overflow_and_oversized_rectangles_rejected() {
        let min = f64::from(i32::MIN);
        let max = f64::from(i32::MAX);
        let cases = [
            ([min, 0.0, min + 8.0, 8.0], Some([i32::MIN, -1, i32::MIN + 9, 9])),
            ([max - 8.0, 0.0, max, 8.0], Some([i32::MAX - 9, -1, i32::MAX, 9])),
            ([-f64::MAX, 0.0, f64::MAX, 8.0], None),
            ([0.0, 0.0, MAX_PIXELS as f64, 8.0], None),
            ([0.25, -3.25, 10.1, 8.8], Some([-1, -5, 12, 10])),
        ];
        for (bounds, expected) in cases {
            assert_eq!(rect_from_bounds(bounds), expected, "bounds: {bounds:?}");
        }
    }

    /// The side limit is inclusive: the margin adds two pixels, so bounds `MAX_PIXELS - 2` wide give a
    /// rectangle exactly `MAX_PIXELS` wide (kept), one more pixel is refused. Same on both axes.
    #[test]
    fn side_limit_is_inclusive_on_both_axes() {
        let side = MAX_PIXELS as f64;
        assert_eq!(rect_from_bounds([0.0, 0.0, side - 2.0, 8.0]), Some([-1, -1, MAX_PIXELS as i32 - 1, 9]));
        assert_eq!(rect_from_bounds([0.0, 0.0, side - 1.0, 8.0]), None);
        assert_eq!(rect_from_bounds([0.0, 0.0, 8.0, side - 2.0]), Some([-1, -1, 9, MAX_PIXELS as i32 - 1]));
        assert_eq!(rect_from_bounds([0.0, 0.0, 8.0, side - 1.0]), None);
        // the unlimited form keeps what the limited one refuses
        assert!(clamped_rect([0.0, 0.0, side - 1.0, 8.0]).is_some());
        assert_eq!(clamped_rect([f64::NAN, 0.0, 1.0, 1.0]), None);
        assert_eq!(clamped_rect([2.0, 0.0, 2.0, 5.0]).map(|r| r[2] - r[0]), Some(2), "a zero-width box still gets the margin");
    }

    /// The memory budget is on bytes (area times `BYTES_PER_PIXEL`), inclusive at the limit.
    #[test]
    fn raster_budget_is_pinned_at_and_around_the_limit() {
        let fit = MAX_RASTER_BYTES / BYTES_PER_PIXEL;
        assert!(raster_fits(fit, 1));
        assert!(!raster_fits(fit + 1, 1));
        assert!(raster_fits(1, fit) && !raster_fits(1, fit + 1));
        assert!(!raster_fits(u64::MAX, u64::MAX) && !raster_fits(u64::MAX, 2), "no overflow wrap to a small number");
        assert!(raster_fits(0, 5));
        // a side that passes the 256 Mi side limit still cannot be a raster
        assert!(!raster_fits(MAX_PIXELS, MAX_PIXELS));
    }

    #[test]
    fn intersect_keeps_the_overlap_and_rejects_touching_rectangles() {
        assert_eq!(intersect([0, 0, 10, 10], [5, 6, 20, 8]), Some([5, 6, 10, 8]));
        assert_eq!(intersect([0, 0, 10, 10], [10, 0, 20, 10]), None, "sharing only an edge is empty");
        assert_eq!(intersect([0, 0, 10, 10], [9, 9, 20, 20]), Some([9, 9, 10, 10]));
        assert_eq!(intersect([0, 0, 10, 10], [-5, -5, -1, -1]), None);
    }
}
