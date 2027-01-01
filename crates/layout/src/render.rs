//! Raster rendering of one page.
//!
//! Photos come from a [`PhotoSource`] (the engine implements it with its render/export pipeline,
//! so prints match exports); text from a [`TextRenderer`] (`lcc-print`'s shapes it with the `text`
//! crate). [`PlaceholderText`] draws each line as a bar of the text's colour, sized from the font
//! size and character count, which is enough for tests of layout.
//!
//! Resolution independence: everything is placed in points and scaled by `dpi / 72`, so a preview
//! at 50 dpi and a print at 300 dpi show the same layout.

use lcc_raster::Rgba8;

use crate::tokens::{PhotoInfo, TextCodes};
use crate::{Align, Cell, CellKind, Color, Fit, GraphicCell, LayoutError, Page, PageLayout, PhotoCell, Rect, Result, Shape, Stroke, TextStyle};

/// Largest rendered page (pixels): 600 MP, a 40×50 in print at 300 dpi.
pub const MAX_PIXELS: usize = 600_000_000;
/// Highest resolution (ppi) a page is rendered at.
pub const MAX_DPI: f32 = 2_400.0;

/// A text cell's box is drawn up to this many pixels on any page, and up to four times the page's own pixels on a
/// larger one.
const TEXT_BOX_PIXELS: usize = 16_000_000;

/// Most pixels a text cell's bitmap may have on a `canvas`-pixel page. The box is drawn whole before what is off the
/// page is cut away, and a box may be hundreds of times the page (a side up to 28 800 pt): that is gigabytes.
fn text_box_limit(canvas: usize) -> usize {
    canvas.saturating_mul(4).clamp(TEXT_BOX_PIXELS, MAX_PIXELS)
}

/// The pixel size of a page area `w` by `h` points at `k` pixels a point: rounded, at least 1 each way, and at most
/// [`MAX_PIXELS`] in all.
fn canvas_size(w: f32, h: f32, k: f32) -> Result<(usize, usize)> {
    let w = (w * k).round().max(1.0) as usize;
    let h = (h * k).round().max(1.0) as usize;
    if w.saturating_mul(h) > MAX_PIXELS {
        return Err(LayoutError::Render(format!("{w}×{h} pixels is too large")));
    }
    Ok((w, h))
}

/// Longest side (pixels) a photo is rendered at for a page.
pub const MAX_PHOTO_PX: usize = 16_384;

/// Pixels along the long side of the picture a photo cell needs: the cell's longer side (`longer`, in points, or in
/// pixels with `k` 1), times the cell's zoom (1 to 20; one that is not a number is 1), times `k` pixels to a unit,
/// rounded up (a product within a thousandth of a pixel of a whole number is that number), at least 1 and at most
/// [`MAX_PHOTO_PX`]. The one rule for what a page asks of a [`PhotoSource`]: the
/// raster, the PDF and the job that renders the photos ahead (which may cut it shorter) all use it. A side or scale
/// that is not a number asks for the least.
pub fn cell_long_side(longer: f64, zoom: f32, k: f64) -> usize {
    let v = longer * f64::from(effective_zoom(zoom)) * k;
    // A product within a thousandth of a pixel of a whole number is that number: the same cell at 150 ppi is 900 pixels
    // however the scale was worked out (a 432 pt side times 150 / 72 is 900.0000000000001 in one order of the sums and
    // 899.99997 from a scale held in single precision), and the PDF, the raster and the job must not ask for different sizes.
    let whole = if (v - v.round()).abs() < 1e-3 { v.round() } else { v.ceil() };
    // (a float to integer conversion saturates, and takes NaN to nothing)
    (whole.max(1.0) as usize).min(MAX_PHOTO_PX)
}

/// The zoom a photo cell is drawn at: 1 to 20, and 1 for one that is not a number.
pub fn effective_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() { zoom.clamp(1.0, 20.0) } else { 1.0 }
}

/// Whether Rotate to Fit turns a picture a further quarter: it is on, the picture is not square, and (as the cell's own
/// rotation has already turned it, `w` by `h`) it lies the other way from a cell `cell_w` by `cell_h`.
pub fn rotate_to_fit_adds_turn(on: bool, w: usize, h: usize, cell_w: f64, cell_h: f64) -> bool {
    on && w != h && ((w > h) != (cell_w > cell_h))
}

/// Clockwise quarter turns (0 to 3) a photo cell shows its picture with: the cell's own `rotate`, and one more where
/// Rotate to Fit asks for it ([`rotate_to_fit_adds_turn`], judged on the picture as `rotate` leaves it). `src_w` by
/// `src_h` is the picture as the source gave it, before any turn. The one rule for the raster, the PDF and the preview.
pub fn quarter_turns(p: &PhotoCell, src_w: usize, src_h: usize, cell_w: f64, cell_h: f64) -> u8 {
    let own = p.rotate % 4;
    let (w, h) = if own % 2 == 1 { (src_h, src_w) } else { (src_w, src_h) };
    (own + u8::from(rotate_to_fit_adds_turn(p.rotate_to_fit, w, h, cell_w, cell_h))) % 4
}

/// `src` turned `turns` quarter turns clockwise.
pub fn turned(src: Rgba8, turns: u8) -> Rgba8 {
    match turns % 4 {
        1 => src.rotate_cw(),
        2 => src.rotate_180(),
        3 => src.rotate_180().rotate_cw(),
        _ => src,
    }
}

/// Where in the source picture (0 to 1 across and down) the point `(u, v)` of the picture as turned `turns` quarter
/// turns clockwise comes from: for a preview that draws the source with a texture instead of turning it.
pub fn turn_uv(turns: u8, u: f32, v: f32) -> (f32, f32) {
    match turns % 4 {
        1 => (v, 1.0 - u),
        2 => (1.0 - u, 1.0 - v),
        3 => (1.0 - v, u),
        _ => (u, v),
    }
}

/// Supplies developed photos and their metadata.
pub trait PhotoSource {
    /// The developed photo, oriented, in sRGB, with its long side at least `long_side` pixels when
    /// the original is that large (a smaller image is upscaled by the renderer).
    fn image(&self, photo: &str, long_side: usize) -> std::result::Result<Rgba8, String>;
    /// Metadata for token text.
    fn info(&self, _photo: &str) -> PhotoInfo {
        PhotoInfo::default()
    }
    /// The same photo at 16 bits per channel when the source has it (16-bit print output).
    fn image16(&self, _photo: &str) -> Option<Rgb16> {
        None
    }
    /// The width and height of [`Self::image16`], without the pixels: a source that holds them says so without a
    /// copy.
    fn image16_size(&self, photo: &str) -> Option<(usize, usize)> {
        self.image16(photo).filter(Rgb16::is_valid).map(|d| (d.width, d.height))
    }
    /// Why the whole output must stop: the source lost something it was given (a scratch file), so a slot left
    /// grey with a warning would be wrong. Outputs ask after each page and write nothing once it is set.
    fn failure(&self) -> Option<String> {
        None
    }
}

/// A 16-bit RGB image (interleaved, row-major, same colour encoding as [`PhotoSource::image`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Rgb16 {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u16>,
}

impl Rgb16 {
    /// `true` when `data` holds `width × height × 3` samples.
    pub fn is_valid(&self) -> bool {
        self.width > 0 && self.height > 0 && self.width.checked_mul(self.height).and_then(|n| n.checked_mul(3)) == Some(self.data.len())
    }

    /// Turned `turns` quarter turns clockwise (an invalid image comes back unchanged).
    pub fn rotated(&self, turns: u8) -> Rgb16 {
        let turns = turns % 4;
        if turns == 0 || !self.is_valid() {
            return self.clone();
        }
        let (w, h) = (self.width, self.height);
        let (ow, oh) = if turns == 2 { (w, h) } else { (h, w) };
        let mut data = vec![0u16; self.data.len()];
        for y in 0..h {
            for x in 0..w {
                let (ox, oy) = match turns {
                    1 => (h - 1 - y, x),
                    2 => (w - 1 - x, h - 1 - y),
                    _ => (y, w - 1 - x),
                };
                let (s, d) = ((y * w + x) * 3, (oy * ow + ox) * 3);
                if let (Some(src), Some(dst)) = (self.data.get(s..s + 3), data.get_mut(d..d + 3)) {
                    dst.copy_from_slice(src);
                }
            }
        }
        Rgb16 { width: ow, height: oh, data }
    }
}

/// Draws a text cell's (already expanded) text.
pub trait TextRenderer {
    /// A `w`×`h` RGBA image (straight alpha) of `text` in `style`, `px_per_pt` pixels per point;
    /// transparent where there's no ink.
    fn render(&self, text: &str, style: &TextStyle, w: usize, h: usize, px_per_pt: f32) -> std::result::Result<Rgba8, String>;
}

/// Bars in place of glyphs (see the module docs).
#[derive(Clone, Copy, Debug, Default)]
pub struct PlaceholderText;

impl TextRenderer for PlaceholderText {
    fn render(&self, text: &str, style: &TextStyle, w: usize, h: usize, k: f32) -> std::result::Result<Rgba8, String> {
        if w.saturating_mul(h) > MAX_PIXELS {
            return Err("the text's box is too large to draw".into());
        }
        let mut img = Rgba8::new(w, h);
        let line_h = (style.size * 1.2 * k).max(1.0);
        let bar_h = (style.size * 0.55 * k).max(1.0);
        let ink = [style.color[0], style.color[1], style.color[2], (style.color[3] as f32 * 0.7) as u8];
        for (i, line) in text.lines().enumerate() {
            let top = i as f32 * line_h + (line_h - bar_h) / 2.0;
            if top >= h as f32 {
                break;
            }
            let chars = line.chars().filter(|c| !c.is_control()).count() as f32;
            let bw = (chars * style.size * 0.5 * k).min(w as f32);
            if bw <= 0.0 {
                continue;
            }
            let x0 = match style.align {
                Align::Left => 0.0,
                Align::Center => (w as f32 - bw) / 2.0,
                Align::Right => w as f32 - bw,
            };
            fill_rect(&mut img, x0, top, x0 + bw, top + bar_h, ink);
        }
        Ok(img)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RenderOptions {
    /// Pixels per inch.
    pub dpi: f32,
    /// Render the bleed area too (otherwise the trim box only).
    pub include_bleed: bool,
    /// Draw margins, cell outlines and guides (on-screen preview).
    pub show_guides: bool,
    /// Page number (1-based) and count, for `{Page}`/`{Pages}`.
    pub page: usize,
    pub pages: usize,
    /// The rules text cells' codes follow: the rendered document's `text_codes`.
    pub text_codes: TextCodes,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions { dpi: 72.0, include_bleed: false, show_guides: false, page: 1, pages: 1, text_codes: TextCodes::CURRENT }
    }
}

/// A rendered page and what went wrong on the way (a missing photo is drawn as a grey slot, not
/// an error).
#[derive(Clone, Debug)]
pub struct Rendered {
    pub image: Rgba8,
    pub warnings: Vec<String>,
}

const EMPTY_SLOT: Color = [200, 200, 200, 255];

/// Renders `layout` on `page`.
pub fn render_page(page: &Page, layout: &PageLayout, photos: &dyn PhotoSource, text: &dyn TextRenderer, opt: &RenderOptions) -> Result<Rendered> {
    page.validate()?;
    layout.validate()?;
    if !(opt.dpi.is_finite() && opt.dpi > 0.0 && opt.dpi <= MAX_DPI) {
        return Err(LayoutError::Invalid(format!("dpi must be between 0 and {MAX_DPI}")));
    }
    let k = opt.dpi / crate::PT_PER_INCH;
    let area = if opt.include_bleed { page.bleed_box() } else { page.trim() };
    let (w, h) = canvas_size(area.w, area.h, k)?;
    // page point → canvas pixel
    let map = |r: &Rect| Rect::new((r.x - area.x) * k, (r.y - area.y) * k, r.w * k, r.h * k);
    let mut img = Rgba8::filled(w, h, page.background);
    let mut warnings = Vec::new();
    let infos = crate::tokens::page_infos(layout, &|id| photos.info(id), opt.page, opt.pages);
    for (idx, cell) in layout.cells.iter().enumerate() {
        let r = map(&cell.rect);
        match &cell.kind {
            CellKind::Photo(p) => draw_photo(&mut img, r, p, photos, k, &mut warnings),
            CellKind::Graphic(g) => draw_graphic(&mut img, r, g, k),
            CellKind::Text(t) => {
                let s = crate::tokens::text_of(t, &infos, opt.page, opt.pages, opt.text_codes);
                let (tw, th) = (r.w.round().max(0.0) as usize, r.h.round().max(0.0) as usize);
                if tw == 0 || th == 0 || s.is_empty() {
                    continue;
                }
                if tw.saturating_mul(th) > text_box_limit(w * h) {
                    warnings.push(format!("cell {idx}: text: its box is far larger than the page; make the box smaller"));
                    continue;
                }
                match text.render(&s, &t.style, tw, th, k) {
                    Ok(t) => blit(&mut img, &t, r.x.round() as isize, r.y.round() as isize),
                    Err(e) => warnings.push(format!("cell {idx}: text: {e}")),
                }
            }
        }
    }
    if opt.show_guides {
        let guide = [0, 170, 255, 200];
        stroke_rect(&mut img, map(&page.content()), 1.0, guide);
        for c in &layout.cells {
            stroke_rect(&mut img, map(&c.rect), 1.0, [128, 128, 128, 160]);
        }
        for g in &layout.guides {
            let (gx, gy) = match *g {
                crate::Guide::Vertical(x) => (Some((x - area.x) * k), None),
                crate::Guide::Horizontal(y) => (None, Some((y - area.y) * k)),
            };
            if let Some(x) = gx {
                fill_rect(&mut img, x, 0.0, x + 1.0, h as f32, [255, 0, 170, 200]);
            }
            if let Some(y) = gy {
                fill_rect(&mut img, 0.0, y, w as f32, y + 1.0, [255, 0, 170, 200]);
            }
        }
    }
    Ok(Rendered { image: img, warnings })
}

/// Where the photo lands in a cell: (scale, left, top) in pixels, for an `iw`×`ih` image.
pub fn photo_placement(cell: Rect, iw: f32, ih: f32, p: &PhotoCell) -> (f32, f32, f32) {
    let base = match p.fit {
        Fit::Fit => (cell.w / iw).min(cell.h / ih),
        Fit::Fill => (cell.w / iw).max(cell.h / ih),
    };
    let s = base * effective_zoom(p.zoom);
    let (dw, dh) = (iw * s, ih * s);
    let pan = |v: f32| if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 };
    // pan −1 shows the left/top end of an overflowing photo; letterboxed axes stay centred
    let ox = cell.x + (cell.w - dw) / 2.0 - pan(p.pan[0]) * (dw - cell.w).max(0.0) / 2.0;
    let oy = cell.y + (cell.h - dh) / 2.0 - pan(p.pan[1]) * (dh - cell.h).max(0.0) / 2.0;
    (s, ox, oy)
}

fn draw_photo(img: &mut Rgba8, r: Rect, p: &PhotoCell, photos: &dyn PhotoSource, k: f32, warnings: &mut Vec<String>) {
    let Some(id) = p.photo.as_deref() else {
        fill_rect(img, r.x, r.y, r.right(), r.bottom(), EMPTY_SLOT);
        return;
    };
    let long = cell_long_side(f64::from(r.w.max(r.h)), p.zoom, 1.0);
    let src = match photos.image(id, long) {
        Ok(i) if i.width > 0 && i.height > 0 && i.data.len() == i.width.saturating_mul(i.height) => i,
        Ok(_) => {
            warnings.push(format!("photo {id}: empty image"));
            fill_rect(img, r.x, r.y, r.right(), r.bottom(), EMPTY_SLOT);
            return;
        }
        Err(e) => {
            warnings.push(format!("photo {id}: {e}"));
            fill_rect(img, r.x, r.y, r.right(), r.bottom(), EMPTY_SLOT);
            return;
        }
    };
    let turns = quarter_turns(p, src.width, src.height, f64::from(r.w), f64::from(r.h));
    let src = turned(src, turns);
    let (iw, ih) = (src.width as f32, src.height as f32);
    let (s, ox, oy) = photo_placement(r, iw, ih, p);
    if !(s.is_finite() && s > 0.0) {
        return;
    }
    // visible = displayed photo ∩ cell ∩ canvas
    let vx0 = r.x.max(ox).max(0.0);
    let vy0 = r.y.max(oy).max(0.0);
    let vx1 = r.right().min(ox + iw * s).min(img.width as f32);
    let vy1 = r.bottom().min(oy + ih * s).min(img.height as f32);
    let (x0, y0, x1, y1) = (vx0.round() as usize, vy0.round() as usize, vx1.round().max(0.0) as usize, vy1.round().max(0.0) as usize);
    for y in y0..y1 {
        let v = (y as f32 + 0.5 - oy) / s;
        for x in x0..x1 {
            let u = (x as f32 + 0.5 - ox) / s;
            let px = sample(&src, u, v);
            blend(img, x, y, px);
        }
    }
    if let Some(st) = p.stroke {
        draw_stroke(img, Rect::new(vx0, vy0, vx1 - vx0, vy1 - vy0), st, k);
    }
}

fn draw_stroke(img: &mut Rgba8, r: Rect, st: Stroke, k: f32) {
    if st.width > 0.0 {
        stroke_rect(img, r, (st.width * k).max(1.0), st.color);
    }
}

fn draw_graphic(img: &mut Rgba8, r: Rect, g: &GraphicCell, k: f32) {
    match g.shape {
        Shape::Rect => {
            if let Some(f) = g.fill {
                // a hairline (a cut guide: 0.5 pt) is at least a pixel wide, as on the screen
                let (x0, x1) = at_least_a_pixel(r.x, r.right());
                let (y0, y1) = at_least_a_pixel(r.y, r.bottom());
                fill_rect(img, x0, y0, x1, y1, f);
            }
            if let Some(st) = g.stroke {
                draw_stroke(img, r, st, k);
            }
        }
        Shape::Ellipse => {
            let (cx, cy) = r.center();
            let (rx, ry) = (r.w / 2.0, r.h / 2.0);
            if rx <= 0.0 || ry <= 0.0 {
                return;
            }
            // (a stroke of no width is none, as for a rectangle and in the PDF)
            let stroke = g.stroke.filter(|s| s.width > 0.0);
            let sw = stroke.map(|s| (s.width * k).max(1.0)).unwrap_or(0.0);
            let (x0, y0) = (r.x.max(0.0) as usize, r.y.max(0.0) as usize);
            let (x1, y1) = ((r.right().min(img.width as f32)).max(0.0) as usize, (r.bottom().min(img.height as f32)).max(0.0) as usize);
            for y in y0..y1 {
                for x in x0..x1 {
                    let dx = (x as f32 + 0.5 - cx) / rx;
                    let dy = (y as f32 + 0.5 - cy) / ry;
                    let d = (dx * dx + dy * dy).sqrt();
                    if d > 1.0 {
                        continue;
                    }
                    // distance to the edge in pixels, roughly
                    let edge = (1.0 - d) * rx.min(ry);
                    match (stroke, g.fill) {
                        (Some(s), _) if edge < sw => blend(img, x, y, s.color),
                        (_, Some(f)) => blend(img, x, y, f),
                        _ => {}
                    }
                }
            }
        }
    }
}

/// `a..b` widened around its middle to one pixel when it is thinner (and not empty).
fn at_least_a_pixel(a: f32, b: f32) -> (f32, f32) {
    let d = b - a;
    if d > 0.0 && d < 1.0 {
        let mid = (a + b) / 2.0;
        (mid - 0.5, mid + 0.5)
    } else {
        (a, b)
    }
}

/// Bilinear sample of an 8-bit image at continuous coordinates (edge-clamped).
fn sample(src: &Rgba8, u: f32, v: f32) -> Color {
    let fx = u - 0.5;
    let fy = v - 0.5;
    let x0 = fx.floor();
    let y0 = fy.floor();
    let (tx, ty) = (fx - x0, fy - y0);
    let wmax = src.width.saturating_sub(1) as isize;
    let hmax = src.height.saturating_sub(1) as isize;
    let at = |x: isize, y: isize| -> [f32; 4] {
        let (x, y) = (x.clamp(0, wmax) as usize, y.clamp(0, hmax) as usize);
        let p = src.data.get(y * src.width + x).copied().unwrap_or([0; 4]);
        p.map(f32::from)
    };
    let (x0, y0) = (x0 as isize, y0 as isize);
    let (a, b, c, d) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
    std::array::from_fn(|i| {
        let top = a[i] + (b[i] - a[i]) * tx;
        let bot = c[i] + (d[i] - c[i]) * tx;
        (top + (bot - top) * ty).round().clamp(0.0, 255.0) as u8
    })
}

/// Straight-alpha "over" of `c` onto pixel (x, y) (an `x` or `y` outside the image draws nothing).
pub fn blend(img: &mut Rgba8, x: usize, y: usize, c: Color) {
    if x >= img.width {
        return;
    }
    let Some(d) = img.data.get_mut(y.saturating_mul(img.width).saturating_add(x)) else { return };
    let a = c[3] as u32;
    if a == 255 {
        *d = c;
        return;
    }
    if a == 0 {
        return;
    }
    let da = d[3] as u32;
    let out_a = a + da * (255 - a) / 255;
    if out_a == 0 {
        return;
    }
    for i in 0..3 {
        let v = (c[i] as u32 * a + d[i] as u32 * da * (255 - a) / 255) / out_a;
        d[i] = v.min(255) as u8;
    }
    d[3] = out_a.min(255) as u8;
}

/// Fills the pixels between the rounded edges of `(x0, y0)`–`(x1, y1)` with `c`, blended over what is there; the edges
/// are clamped to the image, a NaN or infinite one counts as 0, an inverted rectangle is empty.
pub fn fill_rect(img: &mut Rgba8, x0: f32, y0: f32, x1: f32, y1: f32, c: Color) {
    let cl = |v: f32, max: usize| if v.is_finite() { v.round().clamp(0.0, max as f32) as usize } else { 0 };
    let (x0, x1) = (cl(x0, img.width), cl(x1, img.width));
    let (y0, y1) = (cl(y0, img.height), cl(y1, img.height));
    for y in y0..y1 {
        for x in x0..x1 {
            blend(img, x, y, c);
        }
    }
}

/// An outline `width` pixels wide, inside `r` (at most half of its smaller side); the sides do not overlap at the corners.
pub fn stroke_rect(img: &mut Rgba8, r: Rect, width: f32, c: Color) {
    let wd = width.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    fill_rect(img, r.x, r.y, r.right(), r.y + wd, c);
    fill_rect(img, r.x, r.bottom() - wd, r.right(), r.bottom(), c);
    fill_rect(img, r.x, r.y + wd, r.x + wd, r.bottom() - wd, c);
    fill_rect(img, r.right() - wd, r.y + wd, r.right(), r.bottom() - wd, c);
}

/// Blends `src` onto `dst` with its top-left at `(ox, oy)`, what lies outside `dst` cut off.
pub fn blit(dst: &mut Rgba8, src: &Rgba8, ox: isize, oy: isize) {
    for y in 0..src.height {
        let dy = oy + y as isize;
        if dy < 0 || dy >= dst.height as isize {
            continue;
        }
        for x in 0..src.width {
            let dx = ox + x as isize;
            if dx < 0 || dx >= dst.width as isize {
                continue;
            }
            if let Some(&p) = src.data.get(y * src.width + x) {
                blend(dst, dx as usize, dy as usize, p);
            }
        }
    }
}

/// Called before each page of an output with (done, total); `false` cancels. The one callback type of every page-by-page
/// output (print PDF and JPEG, book PDF and JPEG).
pub type Progress<'a> = &'a mut dyn FnMut(usize, usize) -> bool;

/// Renders every page of a document, its text codes under the document's rules.
pub fn render_document(doc: &crate::Document, photos: &dyn PhotoSource, text: &dyn TextRenderer, opt: &RenderOptions) -> Result<Vec<Rendered>> {
    let n = doc.pages.len();
    doc.pages
        .iter()
        .enumerate()
        .map(|(i, p)| render_page(&doc.page, p, photos, text, &RenderOptions { page: i + 1, pages: n, text_codes: doc.text_codes, ..*opt }))
        .collect()
}

/// Convenience for a cell list without a [`PageLayout`].
pub fn render_cells(page: &Page, cells: &[Cell], photos: &dyn PhotoSource, opt: &RenderOptions) -> Result<Rendered> {
    render_page(page, &PageLayout { cells: cells.to_vec(), guides: Vec::new() }, photos, &PlaceholderText, opt)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Insets, Size};

    fn cell_with(rotate: u8, fit: bool) -> PhotoCell {
        PhotoCell { rotate, rotate_to_fit: fit, ..PhotoCell::default() }
    }

    /// The turns a photo gets: its own rotation, and a quarter more where Rotate to Fit finds the picture, as that
    /// rotation leaves it, lying the other way from the cell. The case the raster and the preview once got differently:
    /// a landscape picture turned a quarter by its own rotation, in a landscape cell, is portrait and wants one more.
    #[test]
    fn a_photo_is_turned_by_its_rotation_and_a_quarter_more_where_it_fits_better() {
        // (rotate, rotate_to_fit, source w×h, cell w×h) -> total quarter turns
        let cases = [
            (0, false, (6, 4), (10.0, 5.0), 0),
            (0, true, (6, 4), (10.0, 5.0), 0),
            (0, true, (6, 4), (5.0, 10.0), 1),
            (0, true, (4, 6), (10.0, 5.0), 1),
            (0, true, (4, 6), (5.0, 10.0), 0),
            (1, false, (6, 4), (10.0, 5.0), 1),
            (1, true, (6, 4), (10.0, 5.0), 2),
            (1, true, (6, 4), (5.0, 10.0), 1),
            (1, true, (4, 6), (10.0, 5.0), 1),
            (3, true, (6, 4), (10.0, 5.0), 0),
            (2, true, (6, 4), (5.0, 10.0), 3),
            (4, true, (6, 4), (5.0, 10.0), 1),
            (7, false, (6, 4), (5.0, 10.0), 3),
            // a square picture is never turned for fit
            (0, true, (5, 5), (10.0, 5.0), 0),
            (1, true, (5, 5), (5.0, 10.0), 1),
            // a square cell counts as a portrait one, as it always has: a landscape picture is turned in it, a portrait one is not
            (0, true, (6, 4), (5.0, 5.0), 1),
            (0, true, (4, 6), (5.0, 5.0), 0),
        ];
        for (rotate, fit, (sw, sh), (cw, ch), want) in cases {
            assert_eq!(quarter_turns(&cell_with(rotate, fit), sw, sh, cw, ch), want, "rotate {rotate} fit {fit} source {sw}x{sh} cell {cw}x{ch}");
        }
        // the PDF has the picture already turned by the cell's rotation, and asks the same question of it
        for (w, h, cw, ch) in [(6, 4, 10.0, 5.0), (4, 6, 10.0, 5.0), (5, 5, 10.0, 5.0), (6, 4, 5.0, 5.0)] {
            assert_eq!(rotate_to_fit_adds_turn(true, w, h, cw, ch), quarter_turns(&cell_with(0, true), w, h, cw, ch) == 1);
            assert!(!rotate_to_fit_adds_turn(false, w, h, cw, ch));
        }
    }

    /// Turning the picture, turning a 16-bit one, and sampling the source through `turn_uv` (the preview's way) agree,
    /// on a picture that is the same upside down and mirrored nowhere.
    #[test]
    fn the_raster_the_deep_image_and_the_previews_texture_turn_alike() {
        let (w, h) = (3usize, 2usize);
        let index = |x: usize, y: usize| (y * w + x) as u8 + 1;
        let src = Rgba8::from_fn(w, h, |x, y| [index(x, y), 0, 0, 255]);
        let deep = Rgb16 { width: w, height: h, data: (0..w * h).flat_map(|i| [i as u16 + 1, 0, 0]).collect() };
        for turns in 0..4u8 {
            let t = turned(src.clone(), turns);
            let (tw, th) = if turns % 2 == 1 { (h, w) } else { (w, h) };
            assert_eq!((t.width, t.height), (tw, th), "turns {turns}");
            let d = deep.rotated(turns);
            assert_eq!((d.width, d.height), (tw, th));
            for y in 0..th {
                for x in 0..tw {
                    let px = t.data[y * tw + x][0];
                    assert_eq!(u16::from(px), d.data[(y * tw + x) * 3], "deep, turns {turns} at {x},{y}");
                    // the preview samples the source where `turn_uv` says, for the middle of this pixel
                    let (u, v) = turn_uv(turns, (x as f32 + 0.5) / tw as f32, (y as f32 + 0.5) / th as f32);
                    let (sx, sy) = (((u * w as f32).floor() as usize).min(w - 1), ((v * h as f32).floor() as usize).min(h - 1));
                    assert_eq!(px, index(sx, sy), "texture, turns {turns} at {x},{y}");
                }
            }
        }
        assert_eq!(turned(src.clone(), 4).data, src.data, "four quarters is none");
    }

    /// What a cell asks of its photo: the longer side times zoom times scale, rounded up, at least 1 and at most
    /// the cap; at, one below and one above each edge, and every number that is not one.
    #[test]
    fn a_cell_asks_for_its_longer_side_times_zoom_and_scale() {
        assert_eq!(cell_long_side(72.0, 1.0, 1.0), 72);
        assert_eq!(cell_long_side(72.0, 1.0, 300.0 / 72.0), 300);
        assert_eq!(cell_long_side(72.01, 1.0, 1.0), 73, "rounded up");
        assert_eq!(cell_long_side(71.99, 1.0, 1.0), 72);
        // a whole number of pixels stays that number however the scale was worked out
        for k in [150.0 / 72.0, f64::from(150.0f32 / 72.0f32), 150.0 * (1.0 / 72.0)] {
            assert_eq!(cell_long_side(432.0, 1.0, k), 900, "4 x 6 in at 150 ppi, scale {k}");
            assert_eq!(cell_long_side(432.0, 1.0, k * 2.0), 1800);
        }
        assert_eq!(cell_long_side(900.0009, 1.0, 1.0), 900, "a thousandth of a pixel over is not another pixel");
        assert_eq!(cell_long_side(900.002, 1.0, 1.0), 901);
        assert_eq!(cell_long_side(899.9991, 1.0, 1.0), 900);
        assert_eq!(cell_long_side(10.0, 2.0, 1.0), 20);
        // zoom is 1 to 20: 1 at and below the least, 20 at and above the most; not a number is 1
        assert_eq!(cell_long_side(10.0, 0.5, 1.0), 10);
        assert_eq!(cell_long_side(10.0, 1.0, 1.0), 10);
        assert_eq!(cell_long_side(10.0, 20.0, 1.0), 200);
        assert_eq!(cell_long_side(10.0, 20.5, 1.0), 200);
        assert_eq!(cell_long_side(10.0, f32::INFINITY, 1.0), 10);
        assert_eq!(cell_long_side(10.0, f32::NAN, 1.0), 10);
        // at least 1 pixel, at most the cap
        for bad in [0.0, -5.0, f64::NAN, f64::NEG_INFINITY] {
            assert_eq!(cell_long_side(bad, 1.0, 1.0), 1, "{bad}");
        }
        assert_eq!(cell_long_side(10.0, 1.0, f64::NAN), 1);
        assert_eq!(cell_long_side(10.0, 1.0, 0.0), 1);
        assert_eq!(cell_long_side(MAX_PHOTO_PX as f64, 1.0, 1.0), MAX_PHOTO_PX);
        assert_eq!(cell_long_side(MAX_PHOTO_PX as f64 - 1.0, 1.0, 1.0), MAX_PHOTO_PX - 1);
        assert_eq!(cell_long_side(MAX_PHOTO_PX as f64 + 1.0, 1.0, 1.0), MAX_PHOTO_PX);
        assert_eq!(cell_long_side(f64::INFINITY, 20.0, f64::MAX), MAX_PHOTO_PX);
    }

    struct Solid;
    impl PhotoSource for Solid {
        fn image(&self, photo: &str, _: usize) -> std::result::Result<Rgba8, String> {
            match photo {
                // 2:1 landscape: left half red, right half blue
                "wide" => Ok(Rgba8::from_fn(200, 100, |x, _| if x < 100 { [255, 0, 0, 255] } else { [0, 0, 255, 255] })),
                "empty" => Ok(Rgba8::new(0, 0)),
                _ => Err("not found".into()),
            }
        }
    }

    fn page() -> Page {
        Page::new(Size::new(100.0, 100.0))
    }

    fn cell(photo: &str, fit: Fit) -> Cell {
        let mut c = Cell::photo(Rect::new(0.0, 0.0, 100.0, 100.0));
        if let Some(p) = c.as_photo_mut() {
            p.photo = Some(photo.into());
            p.fit = fit;
        }
        c
    }

    #[test]
    fn fit_letterboxes_and_fill_crops() {
        let opt = RenderOptions::default();
        let fit = render_cells(&page(), &[cell("wide", Fit::Fit)], &Solid, &opt).unwrap().image;
        assert_eq!(fit.get(50, 5), [255, 255, 255, 255]); // letterbox
        assert_eq!(fit.get(10, 50), [255, 0, 0, 255]);
        assert_eq!(fit.get(90, 50), [0, 0, 255, 255]);
        let fill = render_cells(&page(), &[cell("wide", Fit::Fill)], &Solid, &opt).unwrap().image;
        assert_eq!(fill.get(2, 2), [255, 0, 0, 255]); // no letterbox: the photo is cropped
        assert_eq!(fill.get(97, 97), [0, 0, 255, 255]);
    }

    #[test]
    fn pan_rotate_and_failures() {
        let opt = RenderOptions::default();
        let mut c = cell("wide", Fit::Fill);
        c.as_photo_mut().unwrap().pan = [-1.0, 0.0];
        let left = render_cells(&page(), &[c.clone()], &Solid, &opt).unwrap().image;
        assert_eq!(left.get(95, 50), [255, 0, 0, 255]); // panned fully left: only red visible
        c.as_photo_mut().unwrap().pan = [1.0, 0.0];
        assert_eq!(render_cells(&page(), &[c.clone()], &Solid, &opt).unwrap().image.get(5, 50), [0, 0, 255, 255]);
        c.as_photo_mut().unwrap().pan = [f32::NAN, f32::INFINITY];
        assert!(render_cells(&page(), &[c.clone()], &Solid, &opt).is_err());
        let mut r = cell("wide", Fit::Fit);
        r.as_photo_mut().unwrap().rotate = 1;
        let rot = render_cells(&page(), &[r], &Solid, &opt).unwrap().image;
        assert_eq!(rot.get(50, 10), [255, 0, 0, 255]); // after a CW turn the left half is on top
        let miss = render_cells(&page(), &[cell("nope", Fit::Fit), cell("empty", Fit::Fit)], &Solid, &opt).unwrap();
        assert_eq!(miss.warnings.len(), 2);
        assert_eq!(miss.image.get(50, 50), EMPTY_SLOT);
        let huge = RenderOptions { dpi: 2400.0, ..opt };
        assert!(render_cells(&Page::new(Size::new(14_000.0, 14_000.0)), &[], &Solid, &huge).is_err());
        assert!(render_cells(&page(), &[], &Solid, &RenderOptions { dpi: f32::NAN, ..opt }).is_err());
    }

    /// A 0.5 pt cut guide hairline is a pixel wide at any resolution (rounding its two edges
    /// apart used to drop it at 72 ppi), wherever it falls between pixels.
    #[test]
    fn hairline_graphics_keep_a_pixel() {
        let line = |r: Rect| Cell::graphic(r, GraphicCell { shape: Shape::Rect, fill: Some([0, 0, 0, 255]), stroke: None });
        for dpi in [36.0f32, 72.0, 100.0, 150.0] {
            for x in [10.0f32, 10.3, 10.5, 10.7, 33.25] {
                let opt = RenderOptions { dpi, ..Default::default() };
                let img = render_cells(&page(), &[line(Rect::new(x - 0.25, 0.0, 0.5, 100.0))], &Solid, &opt).unwrap().image;
                let dark = (0..img.width).filter(|&px| img.get(px, img.height / 2)[0] < 128).count();
                assert!(dark >= 1, "dpi {dpi} x {x}: no pixel drawn");
            }
        }
        // and horizontal ones (the y axis is widened on its own)
        for dpi in [36.0f32, 72.0, 100.0, 150.0] {
            for y in [10.0f32, 10.3, 10.5, 10.7, 33.25] {
                let opt = RenderOptions { dpi, ..Default::default() };
                let img = render_cells(&page(), &[line(Rect::new(0.0, y - 0.25, 100.0, 0.5))], &Solid, &opt).unwrap().image;
                let dark = (0..img.height).filter(|&py| img.get(img.width / 2, py)[0] < 128).count();
                assert!(dark >= 1, "dpi {dpi} y {y}: no pixel drawn");
            }
        }
        // an empty rectangle still draws nothing, either way round
        let img = render_cells(&page(), &[line(Rect::new(10.0, 10.0, 0.0, 50.0))], &Solid, &RenderOptions::default()).unwrap().image;
        assert!(img.data.iter().all(|p| p[0] == 255));
        let img = render_cells(&page(), &[line(Rect::new(10.0, 10.0, 50.0, 0.0))], &Solid, &RenderOptions::default()).unwrap().image;
        assert!(img.data.iter().all(|p| p[0] == 255));
        // 1 pt and wider are untouched: exactly the pixels they cover
        let img = render_cells(&page(), &[line(Rect::new(10.0, 0.0, 2.0, 100.0))], &Solid, &RenderOptions::default()).unwrap().image;
        assert_eq!((0..img.width).filter(|&px| img.get(px, 50)[0] < 128).count(), 2);
    }

    /// The widening applies below one pixel only: exactly one pixel and thicker are unchanged, a
    /// sliver is centred on where it was, and nothing (empty, backwards, NaN) is made up.
    #[test]
    fn a_pixel_minimum_widens_only_what_is_thinner() {
        assert_eq!(at_least_a_pixel(10.0, 11.0), (10.0, 11.0), "exactly one pixel");
        assert_eq!(at_least_a_pixel(10.0, 11.01), (10.0, 11.01), "just over a pixel");
        assert_eq!(at_least_a_pixel(10.0, 11.5), (10.0, 11.5), "thicker");
        assert_eq!(at_least_a_pixel(10.0, 10.5), (9.75, 10.75), "a half pixel is centred");
        let (a, b) = at_least_a_pixel(10.0, 10.99);
        assert!((b - a - 1.0).abs() < 1e-5 && ((a + b) / 2.0 - 10.495).abs() < 1e-5, "{a}..{b}: just under a pixel");
        assert_eq!(at_least_a_pixel(10.0, 10.0), (10.0, 10.0), "empty");
        assert_eq!(at_least_a_pixel(10.0, 9.0), (10.0, 9.0), "backwards");
        let (a, b) = at_least_a_pixel(f32::NAN, 10.0);
        assert!(a.is_nan() && b == 10.0, "NaN is left alone");
    }

    #[test]
    fn bleed_and_margins_scale_with_dpi() {
        let p = Page { bleed: 9.0, ..page().with_margins(Insets::all(10.0)) };
        let lo = render_cells(&p, &[], &Solid, &RenderOptions { include_bleed: true, ..Default::default() }).unwrap().image;
        assert_eq!((lo.width, lo.height), (118, 118));
        let hi = render_cells(&p, &[], &Solid, &RenderOptions { dpi: 144.0, ..Default::default() }).unwrap().image;
        assert_eq!((hi.width, hi.height), (200, 200));
    }

    #[test]
    fn a_render_is_at_most_2400_ppi_and_600_megapixels() {
        let dpi = |dpi: f32| render_cells(&Page::new(Size::new(3.0, 3.0)), &[], &Solid, &RenderOptions { dpi, ..Default::default() });
        for (value, ok) in [(0.0, false), (-1.0, false), (0.001, true), (MAX_DPI, true), (2400.01, false), (f32::INFINITY, false), (f32::NAN, false)]
        {
            assert_eq!(dpi(value).is_ok(), ok, "{value}");
        }
        // the pixel limit, without making the picture
        assert_eq!(canvas_size(30_000.0, 20_000.0, 1.0), Ok((30_000, 20_000)), "exactly {MAX_PIXELS}");
        assert!(canvas_size(30_000.0, 20_001.0, 1.0).is_err(), "one row over");
        assert!(canvas_size(f32::MAX, f32::MAX, 33.0).is_err());
        // rounded to the nearest pixel, never none
        assert_eq!(canvas_size(10.49, 10.5, 1.0), Ok((10, 11)));
        assert_eq!(canvas_size(10.5, 10.49, 1.0), Ok((11, 10)));
        assert_eq!(canvas_size(0.4, 0.4, 1.0), Ok((1, 1)));
    }

    /// Records the box sizes asked of it and draws an `out`-sized red block.
    struct Boxes {
        asked: std::cell::RefCell<Vec<(usize, usize)>>,
        out: (usize, usize),
    }

    impl Boxes {
        fn new(out: (usize, usize)) -> Boxes {
            Boxes { asked: Default::default(), out }
        }
    }

    impl TextRenderer for Boxes {
        fn render(&self, _: &str, _: &TextStyle, w: usize, h: usize, _: f32) -> std::result::Result<Rgba8, String> {
            self.asked.borrow_mut().push((w, h));
            Ok(Rgba8::filled(self.out.0, self.out.1, [255, 0, 0, 255]))
        }
    }

    fn text_render(page: Page, rect: Rect, text: &Boxes) -> Rendered {
        let layout = PageLayout { cells: vec![Cell::text(rect, "x", TextStyle::default())], guides: Vec::new() };
        render_page(&page, &layout, &Solid, text, &RenderOptions::default()).unwrap()
    }

    #[test]
    fn a_text_box_far_larger_than_the_page_is_warned_about_not_allocated() {
        for (h, drawn) in [(3999.0, true), (4000.0, true), (4001.0, false), (28_800.0, false)] {
            let text = Boxes::new((1, 1));
            let r = text_render(page(), Rect::new(0.0, 0.0, 4000.0, h), &text);
            assert_eq!(text.asked.borrow().len(), usize::from(drawn), "4000 x {h}");
            assert_eq!(r.warnings.len(), usize::from(!drawn), "4000 x {h}: {:?}", r.warnings);
        }
        // a larger page allows four times its own pixels
        assert_eq!(text_box_limit(10_000), TEXT_BOX_PIXELS);
        assert_eq!(text_box_limit(TEXT_BOX_PIXELS / 4 + 1), TEXT_BOX_PIXELS + 4);
        assert_eq!(text_box_limit(MAX_PIXELS), MAX_PIXELS);
        assert!(PlaceholderText.render("x", &TextStyle::default(), 30_000, 20_001, 1.0).is_err());
    }

    #[test]
    fn a_text_box_under_a_pixel_is_not_drawn_and_a_picture_of_another_size_is_cut_to_the_page() {
        let text = Boxes::new((1, 1));
        for rect in [Rect::new(0.0, 0.0, 0.0, 10.0), Rect::new(0.0, 0.0, 10.0, 0.0), Rect::new(0.0, 0.0, 0.49, 10.0)] {
            assert!(text_render(page(), rect, &text).warnings.is_empty());
        }
        assert!(text.asked.borrow().is_empty());
        let text = Boxes::new((500, 500));
        let img = text_render(page(), Rect::new(90.0, 90.0, 5.0, 5.0), &text).image;
        assert_eq!(*text.asked.borrow(), [(5, 5)]);
        assert_eq!((img.width, img.height), (100, 100));
        assert_eq!(img.get(99, 99), [255, 0, 0, 255]);
        assert_eq!(img.get(89, 89), [255, 255, 255, 255]);
    }

    #[test]
    fn a_document_numbers_its_pages() {
        struct Says(std::cell::RefCell<Vec<String>>);
        impl TextRenderer for Says {
            fn render(&self, text: &str, _: &TextStyle, _: usize, _: usize, _: f32) -> std::result::Result<Rgba8, String> {
                self.0.borrow_mut().push(text.to_string());
                Ok(Rgba8::new(1, 1))
            }
        }
        let cell = Cell::text(Rect::new(0.0, 0.0, 10.0, 10.0), "{Page}/{Pages}", TextStyle::default());
        let mut doc = crate::Document::new(crate::CreationKind::Book, page());
        doc.pages = vec![PageLayout { cells: vec![cell], guides: Vec::new() }; 3];
        let says = Says(Default::default());
        assert_eq!(render_document(&doc, &Solid, &says, &RenderOptions::default()).unwrap().len(), 3);
        assert_eq!(*says.0.borrow(), ["1/3", "2/3", "3/3"]);
        // the codes follow the document's own rules, whatever the options say: a newer code stays as typed under the
        // earlier ones, and under the current ones gives nothing for no photo (so nothing is drawn)
        for p in &mut doc.pages {
            if let Some(CellKind::Text(t)) = p.cells.first_mut().map(|c| &mut c.kind) {
                t.text = "{city}".into();
            }
        }
        for (rules, want) in [(TextCodes::EARLIER, vec!["{city}"; 3]), (TextCodes::CURRENT, Vec::new())] {
            says.0.borrow_mut().clear();
            doc.text_codes = rules;
            render_document(&doc, &Solid, &says, &RenderOptions::default()).unwrap();
            assert_eq!(*says.0.borrow(), want, "{rules:?}");
        }
    }

    #[test]
    fn zoom_and_pan_are_held_to_their_ranges() {
        let cell = Rect::new(0.0, 0.0, 100.0, 100.0);
        let place = |zoom: f32, pan: [f32; 2]| photo_placement(cell, 200.0, 100.0, &PhotoCell { fit: Fit::Fill, zoom, pan, ..PhotoCell::default() });
        assert_eq!(place(1.0, [0.0, 0.0]), (1.0, -50.0, 0.0));
        assert_eq!(place(1.0, [1.0, 0.0]), (1.0, -100.0, 0.0), "the right end");
        assert_eq!(place(1.0, [-1.0, 0.0]), (1.0, 0.0, 0.0), "the left end");
        for (over, held) in [(1.001, 1.0), (2.0, 1.0), (-2.0, -1.0), (f32::NAN, 0.0), (f32::INFINITY, 0.0)] {
            assert_eq!(place(1.0, [over, 0.0]), place(1.0, [held, 0.0]), "pan x {over}");
            assert_eq!(place(2.0, [0.0, over]), place(2.0, [0.0, held]), "pan y {over}");
        }
        for (zoom, held) in [(0.5, 1.0), (25.0, 20.0), (f32::NAN, 1.0)] {
            assert_eq!(place(zoom, [0.0, 0.0]), place(held, [0.0, 0.0]), "zoom {zoom}");
        }
        // a letterboxed axis stays centred whatever the pan
        let fit = PhotoCell { pan: [1.0, 1.0], zoom: 1.0, ..PhotoCell::default() };
        assert_eq!(photo_placement(cell, 200.0, 100.0, &fit), (0.5, 0.0, 25.0));
    }

    #[test]
    fn colours_are_laid_over_what_is_there_by_their_alpha() {
        let over = |under: Color, c: Color| {
            let mut img = Rgba8::filled(1, 1, under);
            blend(&mut img, 0, 0, c);
            img.get(0, 0)
        };
        assert_eq!(over([0, 0, 0, 255], [255, 255, 255, 128]), [128, 128, 128, 255]);
        assert_eq!(over([200, 100, 0, 255], [0, 100, 200, 51]), [160, 100, 40, 255]);
        assert_eq!(over([9, 9, 9, 0], [200, 100, 50, 128]), [200, 100, 50, 128], "over nothing, the colour itself");
        assert_eq!(over([100, 100, 100, 128], [200, 200, 200, 128]), [167, 167, 167, 191]);
        assert_eq!(over([1, 2, 3, 0], [200, 100, 50, 0]), [1, 2, 3, 0], "nothing over nothing");
        assert_eq!(over([1, 2, 3, 255], [200, 100, 50, 0]), [1, 2, 3, 255]);
        let mut img = Rgba8::filled(2, 2, [0; 4]);
        blend(&mut img, 2, 0, [255; 4]);
        blend(&mut img, 0, 2, [255; 4]);
        assert!(img.data.iter().all(|p| *p == [0; 4]), "outside the picture");
    }

    const RED: Color = [255, 0, 0, 255];
    const GREEN: Color = [0, 255, 0, 255];
    const PAPER: Color = [255, 255, 255, 255];

    fn graphic(shape: Shape, rect: Rect, fill: Option<Color>, stroke: Option<Stroke>) -> Rgba8 {
        let cell = Cell::graphic(rect, GraphicCell { shape, fill, stroke });
        render_cells(&page(), &[cell], &Solid, &RenderOptions::default()).unwrap().image
    }

    #[test]
    fn an_ellipse_is_filled_inside_and_ringed_at_its_edge() {
        let r = Rect::new(0.0, 0.0, 100.0, 100.0);
        let img = graphic(Shape::Ellipse, r, Some(GREEN), Some(Stroke { width: 10.0, color: RED }));
        assert_eq!(img.get(1, 1), PAPER, "the corner of the box is outside the ellipse");
        assert_eq!(img.get(50, 50), GREEN);
        for (x, colour) in [(0, RED), (9, RED), (10, GREEN), (89, GREEN), (90, RED), (99, RED)] {
            assert_eq!(img.get(x, 50), colour, "x {x}");
        }
        // a hairline is a pixel; a stroke of no width is none, as on a rectangle
        let thin = graphic(Shape::Ellipse, r, None, Some(Stroke { width: 0.1, color: RED }));
        assert_eq!((thin.get(0, 50), thin.get(1, 50)), (RED, PAPER));
        for shape in [Shape::Ellipse, Shape::Rect] {
            let none = graphic(shape, r, None, Some(Stroke { width: 0.0, color: RED }));
            assert!(none.data.iter().all(|p| *p == PAPER), "{shape:?}");
        }
        for empty in [Rect::new(0.0, 0.0, 0.0, 100.0), Rect::new(0.0, 0.0, 100.0, 0.0)] {
            assert!(graphic(Shape::Ellipse, empty, Some(GREEN), None).data.iter().all(|p| *p == PAPER));
        }
    }

    #[test]
    fn a_stroke_lies_inside_its_rectangle_and_is_no_wider_than_half_of_it() {
        let r = Rect::new(10.0, 10.0, 20.0, 10.0);
        let img = graphic(Shape::Rect, r, None, Some(Stroke { width: 2.0, color: RED }));
        for (x, y, colour) in [(9, 15, PAPER), (10, 15, RED), (11, 15, RED), (12, 15, PAPER), (28, 15, RED), (30, 15, PAPER), (20, 10, RED)] {
            assert_eq!(img.get(x, y), colour, "{x},{y}");
        }
        let wide = graphic(Shape::Rect, r, None, Some(Stroke { width: 100.0, color: RED }));
        assert_eq!(wide.data.iter().filter(|p| **p == RED).count(), 200, "the whole rectangle and no more");
    }

    #[test]
    fn a_photos_stroke_goes_round_what_shows_of_it() {
        let mut c = cell("wide", Fit::Fit);
        c.as_photo_mut().unwrap().stroke = Some(Stroke { width: 2.0, color: GREEN });
        let img = render_cells(&page(), &[c], &Solid, &RenderOptions::default()).unwrap().image;
        // the 2:1 photo shows from y 25 to 75 of the square cell
        assert_eq!(img.get(50, 25), GREEN);
        assert_eq!(img.get(50, 74), GREEN);
        assert_eq!(img.get(50, 1), PAPER);
        assert_eq!(img.get(0, 50), GREEN);
    }

    #[test]
    fn guides_are_drawn_only_when_asked_for() {
        let page = page().with_margins(Insets::all(10.0));
        let layout = PageLayout { cells: Vec::new(), guides: vec![crate::Guide::Vertical(50.0), crate::Guide::Horizontal(30.0)] };
        let render = |show_guides| {
            let opt = RenderOptions { show_guides, ..Default::default() };
            render_page(&page, &layout, &Solid, &PlaceholderText, &opt).unwrap().image
        };
        assert!(render(false).data.iter().all(|p| *p == PAPER));
        let shown = render(true);
        for (x, y) in [(10, 50), (50, 10), (50, 60), (60, 30)] {
            assert_ne!(shown.get(x, y), PAPER, "{x},{y}");
        }
        assert_eq!(shown.get(70, 70), PAPER);
    }

    #[test]
    fn a_photo_cell_of_no_size_draws_nothing() {
        for rect in [Rect::new(10.0, 10.0, 0.0, 50.0), Rect::new(10.0, 10.0, 50.0, 0.0)] {
            let mut c = cell("wide", Fit::Fill);
            c.rect = rect;
            c.as_photo_mut().unwrap().stroke = Some(Stroke { width: 4.0, color: GREEN });
            let r = render_cells(&page(), &[c], &Solid, &RenderOptions::default()).unwrap();
            assert!(r.image.data.iter().all(|p| *p == PAPER), "{rect:?}");
            assert!(r.warnings.is_empty());
        }
    }
}
