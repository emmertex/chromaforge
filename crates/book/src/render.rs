//! A book page as pixels: background colour, background photo (with opacity), graphic, photo
//! cells (through the shared `lcc-layout` renderer, so fit/fill, zoom and pan match Print), then
//! text (photo text, text cells, page text, page number) and, in the editor, guides.
//!
//! Everything is placed in points and scaled by `dpi / 72`, so the editor preview and a 300 ppi
//! export lay out the same page. The export then sharpens it ([`crate::export::sharpen`]); the
//! editor preview does not, so it is the unsharpened page.

use lcc_layout::render::{PhotoSource, RenderOptions};
use lcc_layout::tokens::PhotoInfo;
use lcc_layout::{Cell, Fit, Page, PageLayout, PhotoCell, Rect};
use lcc_raster::Rgba8;
use lcc_text::TextEngine;

use crate::text::{Placed, expand_kerned, layout_box_kerned};
use crate::{Book, BookError, BookPage, CellContent, Graphic, NumberPos, PageRef, PageTextPos, PhotoTextPos, Result, TEXT_SAFE, TypeStyle, VAlign};

/// Largest page this module renders or exports (pixels). Deliberately below the layout renderer's own
/// cap ([`lcc_layout::render::MAX_PIXELS`], 600 MP): a book page is held as its page buffer, the photo layer
/// the layout renderer draws it from and the JPEG encoder's input at once ([`EXPORT_BYTES_PER_PIXEL`]).
pub const MAX_PIXELS: usize = 400_000_000;

/// Highest resolution (ppi) a page is rendered at.
pub const MAX_DPI: f32 = 1200.0;

/// Peak working set of rendering and encoding one exported page, in bytes per pixel: the page buffer (4), the photo
/// layer the layout renderer draws (4) and the encoder's input (3, rounded up).
/// A host budgeting memory for a book export multiplies the largest page's pixels by this
/// ([`export_dims`]). The sharpening between the two holds the page buffer (4) and a band of working planes
/// that does not grow with the page ([`crate::export::sharpen_working_bytes`]), so a host counts it apart,
/// and the host takes the larger of the two.
pub const EXPORT_BYTES_PER_PIXEL: usize = 12;

/// Pixel size of a page at `dpi`, with or without the bleed margin.
pub fn page_dims(book: &Book, dpi: f32, with_bleed: bool) -> (usize, usize) {
    let trim = book.trim();
    let bleed = if with_bleed { book.settings.bleed } else { 0.0 };
    let k = dpi / 72.0;
    (((trim.w + 2.0 * bleed) * k).round().max(1.0) as usize, ((trim.h + 2.0 * bleed) * k).round().max(1.0) as usize)
}

/// Whether a `w`×`h` page is within [`MAX_PIXELS`] (the bound is inclusive: a page of exactly
/// `MAX_PIXELS` pixels renders).
pub fn check_pixels(w: usize, h: usize) -> Result<()> {
    if w.saturating_mul(h) > MAX_PIXELS {
        return Err(BookError::Render(format!("{w}×{h} pixels is too large (at most {MAX_PIXELS}); lower the resolution or the page size")));
    }
    Ok(())
}

/// The pixel size of every exported page at the book's resolution (`bleed`: the PDF's pages, with the
/// bleed margin; else the JPEGs), or the error a page that size would fail with. Cheap: no photo
/// is read. Call it before preparing photos.
pub fn export_dims(book: &Book, bleed: bool) -> Result<(usize, usize)> {
    let dpi = book.settings.resolution as f32;
    if !(dpi.is_finite() && dpi > 0.0 && dpi <= MAX_DPI) {
        return Err(BookError::Render(format!("dpi must be between 0 and {MAX_DPI}")));
    }
    let (w, h) = page_dims(book, dpi, bleed);
    check_pixels(w, h)?;
    Ok((w, h))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    pub dpi: f32,
    pub bleed: bool,
    /// Editor overlay: guides, filler text, empty photo slots.
    pub editor: bool,
    /// Draw text (off for the PDF raster layer; PDF text is vector).
    pub text: bool,
    pub selected: Option<usize>,
}

impl Default for Options {
    fn default() -> Self {
        Options { dpi: 72.0, bleed: false, editor: false, text: true, selected: None }
    }
}

pub const FILLER: &str = "Add text here. Type or paste a story, a caption or a quote; the Type panel sets its font, size, colour and columns.";

/// A text box: rect in trim points, expanded text, style.
#[derive(Clone, Debug, PartialEq)]
pub struct TextItem {
    pub rect: Rect,
    pub text: String,
    pub style: TypeStyle,
    /// Manual kerning: byte offsets into `text` (see [`crate::text::expand_kerned`]).
    pub kerns: crate::text::Kerns,
    /// Editor filler; not exported.
    pub filler: bool,
}

pub fn page_number(book: &Book, r: PageRef) -> Option<usize> {
    match r {
        PageRef::Page(i) if book.numbers.show && !book.pages.get(i).is_some_and(|p| p.hide_number) => Some(i + 1),
        _ => None,
    }
}

fn info(photos: &dyn PhotoSource, id: Option<&str>, page: usize, pages: usize) -> PhotoInfo {
    let mut i = id.map(|id| photos.info(id)).unwrap_or_default();
    i.page = page;
    i.pages = pages;
    i
}

/// Page's text boxes (trim coords), tokens expanded.
pub fn text_items(book: &Book, r: PageRef, photos: &dyn PhotoSource, editor: bool) -> Vec<TextItem> {
    let Some(page) = book.page(r) else { return Vec::new() };
    let trim = book.trim();
    let (num, pages) = (
        match r {
            PageRef::Page(i) => i + 1,
            _ => 0,
        },
        book.pages.len(),
    );
    let first_photo = page.photos().next();
    let mut out = Vec::new();
    for c in &page.cells {
        let rect = c.content_rect(trim);
        match &c.content {
            CellContent::Text { text, style } => {
                let (t, kerns) = expand_kerned(text, &info(photos, first_photo, num, pages), &style.kerns, book.text_codes);
                if t.trim().is_empty() {
                    if editor && book.guides.show && book.guides.filler_text {
                        let style = TypeStyle { color: [150, 150, 150], kerns: Vec::new(), ..style.clone() };
                        out.push(TextItem { rect, text: FILLER.into(), style, kerns: Vec::new(), filler: true });
                    }
                } else {
                    out.push(TextItem { rect, text: t, style: style.clone(), kerns, filler: false });
                }
            }
            CellContent::Photo { photo, text: Some(pt), .. } => {
                let (t, kerns) = expand_kerned(&pt.text, &info(photos, photo.as_deref(), num, pages), &pt.style.kerns, book.text_codes);
                if t.trim().is_empty() {
                    continue;
                }
                let h = (pt.style.leading.unwrap_or(pt.style.size * 1.2) * 2.0 + 2.0).max(1.0);
                let tr = match pt.position {
                    PhotoTextPos::Below => Rect::new(rect.x, rect.bottom() + pt.offset, rect.w, h),
                    PhotoTextPos::Above => Rect::new(rect.x, rect.y - pt.offset - h, rect.w, h),
                    PhotoTextPos::Over => Rect::new(rect.x + 6.0, rect.bottom() - pt.offset - h, (rect.w - 12.0).max(1.0), h),
                };
                let style =
                    if pt.position == PhotoTextPos::Above { TypeStyle { valign: VAlign::Bottom, ..pt.style.clone() } } else { pt.style.clone() };
                out.push(TextItem { rect: tr, text: t, style, kerns, filler: false });
            }
            CellContent::Photo { .. } => {}
        }
    }
    if let Some(pt) = &page.text {
        let (t, kerns) = expand_kerned(&pt.text, &info(photos, first_photo, num, pages), &pt.style.kerns, book.text_codes);
        if !t.trim().is_empty() {
            let h = pt.style.leading.unwrap_or(pt.style.size * 1.2) * 3.0;
            let y = match pt.position {
                PageTextPos::Top => pt.offset,
                PageTextPos::Bottom => trim.h - pt.offset - h,
            };
            out.push(TextItem {
                rect: Rect::new(TEXT_SAFE, y, (trim.w - 2.0 * TEXT_SAFE).max(1.0), h),
                text: t,
                style: pt.style.clone(),
                kerns,
                filler: false,
            });
        }
    }
    if let (Some(n), PageRef::Page(i)) = (page_number(book, r), r) {
        let s = &book.numbers;
        let h = s.style.size * 1.4;
        let w = s.style.size * 4.0;
        let right = i % 2 == 0; // page 1 is a right-hand page
        let o = s.offset;
        let (x, y, align) = match s.position {
            NumberPos::TopCorner => (if right { trim.w - o - w } else { o }, o, if right { crate::HAlign::Right } else { crate::HAlign::Left }),
            NumberPos::BottomCorner => {
                (if right { trim.w - o - w } else { o }, trim.h - o - h, if right { crate::HAlign::Right } else { crate::HAlign::Left })
            }
            NumberPos::TopCenter => ((trim.w - w) / 2.0, o, crate::HAlign::Center),
            NumberPos::BottomCenter => ((trim.w - w) / 2.0, trim.h - o - h, crate::HAlign::Center),
            NumberPos::Side => {
                (if right { trim.w - o - w } else { o }, (trim.h - h) / 2.0, if right { crate::HAlign::Right } else { crate::HAlign::Left })
            }
        };
        out.push(TextItem {
            rect: Rect::new(x, y, w, h),
            text: n.to_string(),
            style: TypeStyle { align, ..s.style.clone() },
            kerns: Vec::new(),
            filler: false,
        });
    }
    out
}

pub fn layout_item(engine: &mut TextEngine, item: &TextItem, dpi: f32) -> Vec<Placed> {
    layout_box_kerned(engine, &item.text, &item.style, &item.kerns, item.rect.w, item.rect.h, dpi)
}

fn rgba(c: [u8; 3]) -> [u8; 4] {
    [c[0], c[1], c[2], 255]
}

fn composite(dst: &mut Rgba8, src: &Rgba8, opacity: f32) {
    if dst.width != src.width || dst.height != src.height {
        return;
    }
    let o = opacity.clamp(0.0, 1.0);
    for (d, s) in dst.data.iter_mut().zip(&src.data) {
        let a = f32::from(s[3]) / 255.0 * o;
        if a <= 0.0 {
            continue;
        }
        for k in 0..3 {
            d[k] = (f32::from(s[k]) * a + f32::from(d[k]) * (1.0 - a)).round() as u8;
        }
    }
}

/// `a` (0–1) as an alpha byte; NaN is 0 (nothing drawn).
fn alpha(a: f32) -> u8 {
    if a.is_finite() { (a.clamp(0.0, 1.0) * 255.0).round() as u8 } else { 0 }
}

/// Fills the pixels between the rounded edges with `c` at `a`: the layout renderer's own fill, so a graphic or guide
/// here sits on the same pixels as one drawn by Print and blends the same way.
fn fill(img: &mut Rgba8, x0: f32, y0: f32, x1: f32, y1: f32, c: [u8; 3], a: f32) {
    lcc_layout::render::fill_rect(img, x0, y0, x1, y1, [c[0], c[1], c[2], alpha(a)]);
}

fn outline(img: &mut Rgba8, r: Rect, t: f32, c: [u8; 3], a: f32) {
    lcc_layout::render::stroke_rect(img, r, t, [c[0], c[1], c[2], alpha(a)]);
}

/// Graphic shapes as fill rectangles, in trim points.
pub fn graphic_rects(g: Graphic, w: f32, h: f32) -> Vec<Rect> {
    let line = 1.5;
    match g {
        Graphic::None => Vec::new(),
        Graphic::Frame => {
            let r = Rect::new(TEXT_SAFE, TEXT_SAFE, w - 2.0 * TEXT_SAFE, h - 2.0 * TEXT_SAFE);
            vec![
                Rect::new(r.x, r.y, r.w, line),
                Rect::new(r.x, r.bottom() - line, r.w, line),
                Rect::new(r.x, r.y, line, r.h),
                Rect::new(r.right() - line, r.y, line, r.h),
            ]
        }
        Graphic::Corners => {
            let (m, l) = (TEXT_SAFE, w.min(h) * 0.12);
            let mut v = Vec::new();
            for (x, dx) in [(m, 1.0), (w - m, -1.0)] {
                for (y, dy) in [(m, 1.0), (h - m, -1.0)] {
                    let hx = if dx > 0.0 { x } else { x - l };
                    let vy = if dy > 0.0 { y } else { y - l };
                    v.push(Rect::new(hx, if dy > 0.0 { y } else { y - line }, l, line));
                    v.push(Rect::new(if dx > 0.0 { x } else { x - line }, vy, line, l));
                }
            }
            v
        }
        Graphic::Band => vec![Rect::new(0.0, h * 0.62, w, h * 0.18)],
        Graphic::Lines => {
            let step = 18.0;
            let n = ((h / step) as usize).min(400);
            (1..n).map(|i| Rect::new(0.0, i as f32 * step, w, 0.5)).collect()
        }
    }
}

/// How close (points) a rectangle's edge is to the trim edge to count as on it.
const EDGE_EPS: f32 = 0.01;

/// `r` with every side that lies on the trim edge (of a `w`×`h` trim) pushed out by `bleed`, so
/// art that reaches the trim also reaches the cut-off margin: trimmed slightly off register, no strip
/// of page colour shows. A rectangle clear of the edge is unchanged.
pub(crate) fn into_bleed(r: Rect, w: f32, h: f32, bleed: f32) -> Rect {
    if bleed <= 0.0 {
        return r;
    }
    let (x0, y0, x1, y1) = (r.x, r.y, r.right(), r.bottom());
    let nx0 = if x0 <= EDGE_EPS { x0 - bleed } else { x0 };
    let ny0 = if y0 <= EDGE_EPS { y0 - bleed } else { y0 };
    let nx1 = if x1 >= w - EDGE_EPS { x1 + bleed } else { x1 };
    let ny1 = if y1 >= h - EDGE_EPS { y1 + bleed } else { y1 };
    Rect::new(nx0, ny0, nx1 - nx0, ny1 - ny0)
}

fn photo_layer(page: &Page, cells: Vec<Cell>, photos: &dyn PhotoSource, ro: &RenderOptions, warnings: &mut Vec<String>) -> Result<Option<Rgba8>> {
    if cells.is_empty() {
        return Ok(None);
    }
    let layer = Page { background: [0, 0, 0, 0], ..page.clone() };
    let r = lcc_layout::render::render_page(&layer, &PageLayout { cells, guides: Vec::new() }, photos, &lcc_layout::render::PlaceholderText, ro)?;
    warnings.extend(r.warnings);
    Ok(Some(r.image))
}

/// One warning per font family in `styles` that this machine does not have (text in it is set in the
/// fallback face instead), in first-use order.
fn missing_fonts_of<'a>(engine: &mut TextEngine, styles: impl Iterator<Item = &'a TypeStyle>) -> Vec<String> {
    let mut seen: Vec<&str> = Vec::new();
    for st in styles {
        let f = st.font.as_str();
        if !f.is_empty() && !seen.contains(&f) {
            seen.push(f);
        }
    }
    seen.into_iter()
        .filter(|f| !engine.fonts.has_family(f))
        .map(|f| format!("font \"{f}\" is not installed; the default font is used instead"))
        .collect()
}

/// The font families the book names that this machine does not have: its text is set in the
/// fallback face, in the preview and in an export alike. Empty when every family is installed.
/// A host shows it before an export (a book moved to another machine prints in the wrong face).
pub fn missing_fonts(book: &Book, engine: &mut TextEngine) -> Vec<String> {
    let mut styles: Vec<&TypeStyle> = Vec::new();
    for r in book.all_pages() {
        let Some(p) = book.page(r) else { continue };
        for c in &p.cells {
            match &c.content {
                CellContent::Text { style, .. } => styles.push(style),
                CellContent::Photo { text: Some(t), .. } => styles.push(&t.style),
                CellContent::Photo { .. } => {}
            }
        }
        if let Some(t) = &p.text {
            styles.push(&t.style);
        }
    }
    styles.push(&book.numbers.style);
    missing_fonts_of(engine, styles.into_iter())
}

/// The one wording of "this page has characters no installed font can draw" (the layout holds a glyph
/// id 0, `.notdef`, which is drawn as an empty box); `page` is the page's label.
pub fn undrawable_text_warning(page: &str) -> String {
    format!("text on {page} uses characters no installed font has; they are drawn as empty boxes")
}

fn has_notdef(placed: &[Placed]) -> bool {
    placed.iter().any(|p| p.layout.notdef_glyphs() > 0)
}

/// The pages (book order) whose text has a character no installed font can draw. Text is laid out as
/// the export lays it out, but photo tokens are filled from `photos.info` only: a source that knows no
/// photos leaves them empty, so a character that only a token's value would add is not seen.
pub fn pages_with_undrawable_text(book: &Book, photos: &dyn PhotoSource, engine: &mut TextEngine) -> Vec<PageRef> {
    book.all_pages()
        .into_iter()
        .filter(|&r| text_items(book, r, photos, false).iter().any(|item| has_notdef(&layout_item(engine, item, 72.0))))
        .collect()
}

/// Most pages [`uncovered_text`] names one by one.
pub const MAX_UNCOVERED_PAGES: usize = 20;

/// One warning per page whose text has a character no installed font can draw (see
/// [`pages_with_undrawable_text`]); past [`MAX_UNCOVERED_PAGES`] the rest is counted in a last entry.
pub fn uncovered_text(book: &Book, photos: &dyn PhotoSource, engine: &mut TextEngine) -> Vec<String> {
    let pages = pages_with_undrawable_text(book, photos, engine);
    let mut out: Vec<String> = pages.iter().take(MAX_UNCOVERED_PAGES).map(|r| undrawable_text_warning(&r.label())).collect();
    if pages.len() > MAX_UNCOVERED_PAGES {
        out.push(format!("and {} more pages", pages.len() - MAX_UNCOVERED_PAGES));
    }
    out
}

/// Rendered page + warnings (missing photos render as grey slots).
pub struct Rendered {
    pub image: Rgba8,
    pub warnings: Vec<String>,
}

pub fn render_page(book: &Book, r: PageRef, photos: &dyn PhotoSource, engine: &mut TextEngine, opt: &Options) -> Result<Rendered> {
    let page: &BookPage = book.page(r).ok_or_else(|| BookError::Bad(format!("no {}", r.label())))?;
    if !(opt.dpi.is_finite() && opt.dpi > 0.0 && opt.dpi <= MAX_DPI) {
        return Err(BookError::Render(format!("dpi must be between 0 and {MAX_DPI}")));
    }
    let trim = book.trim();
    let bleed = if opt.bleed { book.settings.bleed } else { 0.0 };
    let k = opt.dpi / 72.0;
    let (w, h) = page_dims(book, opt.dpi, opt.bleed);
    check_pixels(w, h)?;
    let bg = book.background_of(r);
    let mut img = Rgba8::try_filled(w, h, rgba(bg.color)).map_err(|e| BookError::Render(e.to_string()))?;
    let lpage = Page { size: trim, margins: Default::default(), bleed, background: rgba(bg.color) };
    let ro = RenderOptions { dpi: opt.dpi, include_bleed: opt.bleed, show_guides: false, page: 1, pages: 1, text_codes: book.text_codes };
    let mut warnings = Vec::new();
    let px = |v: f32| (v + bleed) * k;
    if let Some(id) = &bg.photo {
        let mut c = Cell::photo(Rect::new(-bleed, -bleed, trim.w + 2.0 * bleed, trim.h + 2.0 * bleed));
        if let Some(p) = c.as_photo_mut() {
            p.photo = Some(id.clone());
            p.fit = Fit::Fill;
        }
        if let Some(layer) = photo_layer(&lpage, vec![c], photos, &ro, &mut warnings)? {
            composite(&mut img, &layer, bg.photo_opacity);
        }
    }
    for g in graphic_rects(bg.graphic, trim.w, trim.h) {
        let g = into_bleed(g, trim.w, trim.h, bleed);
        fill(&mut img, px(g.x), px(g.y), px(g.right()), px(g.bottom()), bg.graphic_color, bg.graphic_opacity);
    }
    let cells: Vec<Cell> = page
        .cells
        .iter()
        .filter_map(|c| match &c.content {
            CellContent::Photo { photo, fill, zoom, pan, .. } if photo.is_some() || opt.editor => Some(Cell {
                rect: into_bleed(c.content_rect(trim), trim.w, trim.h, bleed),
                kind: lcc_layout::CellKind::Photo(PhotoCell {
                    photo: photo.clone(),
                    fit: if *fill { Fit::Fill } else { Fit::Fit },
                    zoom: *zoom,
                    pan: *pan,
                    ..PhotoCell::default()
                }),
            }),
            _ => None,
        })
        .collect();
    if let Some(layer) = photo_layer(&lpage, cells, photos, &ro, &mut warnings)? {
        composite(&mut img, &layer, 1.0);
    }
    let items = text_items(book, r, photos, opt.editor);
    warnings.extend(missing_fonts_of(engine, items.iter().map(|i| &i.style)));
    if opt.text {
        let mut undrawable = false;
        for item in items {
            let placed = layout_item(engine, &item, opt.dpi);
            undrawable |= has_notdef(&placed);
            if crate::text::draw(&mut img, &placed, px(item.rect.x), px(item.rect.y), item.rect.w * k, item.rect.h * k).is_some() {
                warnings.push(format!("some text on {} was too large to draw", r.label()));
            }
        }
        if undrawable {
            warnings.push(undrawable_text_warning(&r.label()));
        }
    }
    if opt.editor && book.guides.show {
        let t = 1.0f32.max(k * 0.5);
        let g = &book.guides;
        if g.bleed && opt.bleed && bleed > 0.0 {
            outline(&mut img, Rect::new(px(0.0), px(0.0), trim.w * k, trim.h * k), t, [230, 40, 40], 0.9);
        }
        if g.text_safe {
            outline(
                &mut img,
                Rect::new(px(TEXT_SAFE), px(TEXT_SAFE), (trim.w - 2.0 * TEXT_SAFE) * k, (trim.h - 2.0 * TEXT_SAFE) * k),
                t,
                [40, 140, 230],
                0.6,
            );
        }
        if g.photo_cells {
            for c in &page.cells {
                let pr = c.rect.to_points(trim);
                outline(&mut img, Rect::new(px(pr.x), px(pr.y), pr.w * k, pr.h * k), t, [150, 150, 150], 0.7);
            }
        }
    }
    if let Some(c) = opt.selected.and_then(|i| page.cells.get(i)) {
        let pr = c.rect.to_points(trim);
        outline(&mut img, Rect::new(px(pr.x), px(pr.y), pr.w * k, pr.h * k), (2.0 * k).max(2.0), [250, 200, 40], 1.0);
    }
    Ok(Rendered { image: img, warnings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Background, BookCell, NRect};

    pub(crate) struct Solid;
    impl PhotoSource for Solid {
        fn image(&self, photo: &str, _: usize) -> std::result::Result<Rgba8, String> {
            match photo {
                "red" => Ok(Rgba8::filled(300, 200, [220, 20, 20, 255])),
                "blue" => Ok(Rgba8::filled(200, 300, [20, 20, 220, 255])),
                _ => Err("missing".into()),
            }
        }
        fn info(&self, photo: &str) -> PhotoInfo {
            PhotoInfo { title: format!("Title of {photo}"), ..PhotoInfo::default() }
        }
    }

    fn book() -> Book {
        let mut b = Book::default();
        let mut p = crate::templates::page("1-full").unwrap();
        if let CellContent::Photo { photo, .. } = &mut p.cells[0].content {
            *photo = Some("red".into());
        }
        b.pages.push(p);
        b
    }

    /// A book saved before text codes were numbered shows the codes it showed as typed, in each of its three kinds of
    /// text, until its switch is on.
    #[test]
    fn a_book_saved_before_shows_its_codes_as_typed_until_switched() {
        struct Placed;
        impl PhotoSource for Placed {
            fn image(&self, _: &str, _: usize) -> std::result::Result<Rgba8, String> {
                Ok(Rgba8::filled(30, 20, [9, 9, 9, 255]))
            }
            fn info(&self, _: &str) -> PhotoInfo {
                PhotoInfo { title: "Dawn".into(), city: "Paris".into(), date: "2024-05-01".into(), ..PhotoInfo::default() }
            }
        }
        const WRITTEN: &str = "{city}|{serial}|{date:%d %B %b}|{ title }|{Title}|{page}";
        let mut b = book();
        if let CellContent::Photo { text, .. } = &mut b.pages[0].cells[0].content {
            *text = Some(crate::PhotoText { text: WRITTEN.into(), ..crate::PhotoText::default() });
        }
        let cell = b.pages[0].cells[0].clone();
        b.pages[0].cells.push(BookCell { content: CellContent::Text { text: WRITTEN.into(), style: TypeStyle::default() }, ..cell });
        b.pages[0].text = Some(crate::PageText { text: WRITTEN.into(), ..crate::PageText::default() });
        let mut json = serde_json::to_value(&b).unwrap();
        json.as_object_mut().unwrap().remove("textCodes");
        let mut old = Book::from_json(&json.to_string()).unwrap();
        let said = |b: &Book| text_items(b, PageRef::Page(0), &Placed, false).into_iter().map(|t| t.text).collect::<Vec<_>>();
        assert_eq!(said(&old), ["{city}|{serial}|01 %B %b|{ title }|Dawn|1"; 3]);
        crate::ops::apply(&mut old, "book.settings", &serde_json::json!({"textCodes": 2})).unwrap();
        assert_eq!(said(&old), ["Paris||01 May May|Dawn|Dawn|1"; 3]);
        assert_eq!(said(&b), said(&old), "a new book has the current rules");
    }

    #[test]
    fn renders_photos_backgrounds_and_text() {
        let mut e = TextEngine::new();
        let mut b = book();
        let r = render_page(&b, PageRef::Page(0), &Solid, &mut e, &Options::default()).unwrap();
        assert_eq!((r.image.width, r.image.height), (720, 576));
        assert_eq!(r.image.get(360, 288)[0], 220);
        // half-opacity background photo on a white page
        let mut p = crate::templates::page("blank").unwrap();
        p.background = Some(Background { photo: Some("blue".into()), photo_opacity: 0.5, ..Background::default() });
        b.pages.push(p);
        let r = render_page(&b, PageRef::Page(1), &Solid, &mut e, &Options::default()).unwrap();
        let c = r.image.get(100, 100);
        assert!((130..=140).contains(&c[0]) && c[2] > 230, "{c:?}");
        // text cell with tokens, page numbers
        let mut p = crate::templates::page("1-caption").unwrap();
        if let CellContent::Photo { photo, .. } = &mut p.cells[0].content {
            *photo = Some("red".into());
        }
        if let CellContent::Text { text, .. } = &mut p.cells[1].content {
            *text = "{Title}".into();
        }
        b.pages.push(p);
        b.numbers.show = true;
        let items = text_items(&b, PageRef::Page(2), &Solid, false);
        assert_eq!(items[0].text, "Title of red");
        assert_eq!(items.last().unwrap().text, "3");
        let r = render_page(&b, PageRef::Page(2), &Solid, &mut e, &Options { dpi: 36.0, ..Options::default() }).unwrap();
        assert!(r.warnings.is_empty());
        // missing photo and editor overlays
        b.pages[0].cells.push(BookCell::photo(NRect::new(0.1, 0.1, 0.2, 0.2)));
        if let CellContent::Photo { photo, .. } = &mut b.pages[0].cells[1].content {
            *photo = Some("gone".into());
        }
        let r = render_page(&b, PageRef::Page(0), &Solid, &mut e, &Options { editor: true, bleed: true, selected: Some(0), ..Options::default() })
            .unwrap();
        assert_eq!(r.warnings.len(), 1);
        assert!(render_page(&b, PageRef::Page(9), &Solid, &mut e, &Options::default()).is_err());
        assert!(render_page(&b, PageRef::Page(0), &Solid, &mut e, &Options { dpi: f32::NAN, ..Options::default() }).is_err());
    }

    fn text_page(text: &str, cells: usize) -> BookPage {
        let mut p = crate::templates::page("text-page").unwrap();
        if let CellContent::Text { text: t, .. } = &mut p.cells[0].content {
            *t = text.into();
        }
        for i in 1..cells {
            let mut c = p.cells[0].clone();
            c.rect.y = 0.5 + 0.1 * i as f32;
            c.rect.h = 0.1;
            p.cells.push(c);
        }
        p
    }

    #[test]
    fn undrawable_characters_are_reported_once_per_page() {
        let mut e = TextEngine::new();
        let mut b = Book::default();
        b.pages.push(text_page("Plain text", 1));
        // two text boxes on this page both have a character no bundled font has
        b.pages.push(text_page("a\u{10FFFD}b", 2));
        b.pages.push(text_page("c\u{10FFFD}", 1));
        let warn = undrawable_text_warning("Page 2");
        let clean = render_page(&b, PageRef::Page(0), &Solid, &mut e, &Options::default()).unwrap();
        assert!(clean.warnings.is_empty(), "{:?}", clean.warnings);
        let two = render_page(&b, PageRef::Page(1), &Solid, &mut e, &Options::default()).unwrap();
        assert_eq!(two.warnings, vec![warn.clone()], "one warning though two boxes have the character");
        // text drawing off (the PDF's raster layer): nothing is laid out here, `uncovered_text` covers it
        let off = render_page(&b, PageRef::Page(1), &Solid, &mut e, &Options { text: false, ..Options::default() }).unwrap();
        assert!(off.warnings.is_empty());
        assert_eq!(uncovered_text(&b, &Solid, &mut e), vec![warn, undrawable_text_warning("Page 3")]);
        assert_eq!(pages_with_undrawable_text(&b, &Solid, &mut e), vec![PageRef::Page(1), PageRef::Page(2)]);
        assert!(uncovered_text(&Book::default(), &Solid, &mut e).is_empty());
    }

    #[test]
    fn uncovered_text_counts_the_pages_it_does_not_name() {
        let mut e = TextEngine::new();
        let mut b = Book::default();
        for n in 0..MAX_UNCOVERED_PAGES + 3 {
            b.pages.push(text_page(&format!("{n}\u{10FFFD}"), 1));
        }
        let w = uncovered_text(&b, &Solid, &mut e);
        assert_eq!(w.len(), MAX_UNCOVERED_PAGES + 1);
        assert_eq!(w.last().unwrap(), "and 3 more pages");
        // exactly at the cap: every page is named, no "more" entry
        b.pages.truncate(MAX_UNCOVERED_PAGES);
        let w = uncovered_text(&b, &Solid, &mut e);
        assert_eq!(w.len(), MAX_UNCOVERED_PAGES);
        assert!(w.iter().all(|x| x.starts_with("text on Page ")), "{w:?}");
    }

    #[test]
    fn graphics_stay_on_the_page() {
        for g in Graphic::ALL {
            for r in graphic_rects(g, 500.0, 400.0) {
                assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= 500.0 && r.bottom() <= 400.0, "{g:?} {r:?}");
            }
        }
    }

    // ---- page size cap ----

    #[test]
    fn the_pixel_cap_is_inclusive_and_cannot_overflow() {
        assert!(check_pixels(20_000, 20_000).is_ok(), "exactly MAX_PIXELS renders");
        assert!(check_pixels(MAX_PIXELS, 1).is_ok());
        assert!(check_pixels(20_000, 20_001).is_err(), "one row over");
        assert!(check_pixels(MAX_PIXELS + 1, 1).is_err());
        assert!(check_pixels(usize::MAX, 2).is_err(), "a product that overflows is over, not wrapped");
        assert!(check_pixels(0, usize::MAX).is_ok(), "empty is not over");
    }

    #[test]
    fn page_dims_and_the_export_preflight_follow_size_bleed_and_resolution() {
        let mut b = Book::default();
        b.settings.size = crate::BookSize::SmallSquare; // 504 pt
        b.settings.bleed = 9.0;
        assert_eq!(page_dims(&b, 300.0, false), (2100, 2100));
        assert_eq!(page_dims(&b, 300.0, true), (2175, 2175), "(504 + 2 × 9) pt at 300 ppi");
        b.settings.resolution = 300;
        assert_eq!(export_dims(&b, true).unwrap(), (2175, 2175));
        assert_eq!(export_dims(&b, false).unwrap(), (2100, 2100));
        // a page that fits only without its bleed margin: 400 MP exactly is 20000 px a side
        b.settings.size = crate::BookSize::Custom { w: 40.0, h: 40.0 };
        b.settings.resolution = 600;
        assert!(export_dims(&b, false).is_err() && export_dims(&b, true).is_err(), "24000 px a side is 576 MP");
        b.settings.resolution = 400;
        assert!(export_dims(&b, false).is_ok(), "16000 px a side is 256 MP");
        assert!(render_page(&b, PageRef::Page(0), &Solid, &mut TextEngine::new(), &Options { dpi: 1201.0, ..Options::default() }).is_err());
    }

    #[test]
    fn a_page_over_the_cap_is_an_error_not_an_allocation() {
        let mut b = book();
        b.settings.size = crate::BookSize::Custom { w: 40.0, h: 40.0 };
        let err = render_page(&b, PageRef::Page(0), &Solid, &mut TextEngine::new(), &Options { dpi: 600.0, ..Options::default() });
        assert!(err.err().is_some_and(|e| e.to_string().contains("too large")));
    }

    // ---- bleed ----

    fn pixel(r: &Rendered, x: usize, y: usize) -> [u8; 4] {
        r.image.get(x, y)
    }

    #[test]
    fn a_band_that_reaches_the_trim_edge_reaches_the_bleed_edge() {
        let mut b = Book::default();
        b.pages.push(crate::templates::page("blank").unwrap());
        b.background.graphic = Graphic::Band;
        b.background.graphic_color = [200, 0, 0];
        b.background.graphic_opacity = 1.0;
        let mut e = TextEngine::new();
        let bleed = b.settings.bleed as usize;
        assert_eq!(bleed, 9);
        let r = render_page(&b, PageRef::Page(0), &Solid, &mut e, &Options { bleed: true, ..Options::default() }).unwrap();
        let (w, h) = (r.image.width, r.image.height);
        assert_eq!((w, h), (720 + 18, 576 + 18));
        let y = bleed + 576 * 7 / 10; // inside the band (62 % to 80 % of the trim height)
        assert_eq!(pixel(&r, 0, y)[0], 200, "bleed margin, left edge");
        assert_eq!(pixel(&r, w - 1, y)[0], 200, "bleed margin, right edge");
        assert_eq!(pixel(&r, w / 2, 0), [255, 255, 255, 255], "above the band stays page colour");
        // without bleed the same band covers the trim exactly
        let r = render_page(&b, PageRef::Page(0), &Solid, &mut e, &Options::default()).unwrap();
        assert_eq!((r.image.width, pixel(&r, 0, 576 * 7 / 10)[0], pixel(&r, 719, 576 * 7 / 10)[0]), (720, 200, 200));
    }

    #[test]
    fn a_frame_inside_the_page_is_not_pushed_into_the_bleed() {
        let mut b = Book::default();
        b.pages.push(crate::templates::page("blank").unwrap());
        b.background.graphic = Graphic::Frame;
        b.background.graphic_color = [200, 0, 0];
        b.background.graphic_opacity = 1.0;
        let r = render_page(&b, PageRef::Page(0), &Solid, &mut TextEngine::new(), &Options { bleed: true, ..Options::default() }).unwrap();
        let mid = r.image.height / 2;
        assert_eq!(pixel(&r, 0, mid), [255, 255, 255, 255]);
        assert_eq!(pixel(&r, 9, mid), [255, 255, 255, 255], "the trim edge itself is clear of the frame");
    }

    #[test]
    fn a_full_bleed_photo_cell_reaches_the_bleed_edge_and_a_margin_cell_does_not() {
        let mut b = Book::default(); // "red" photos
        for id in ["1-full", "1-caption"] {
            let mut p = crate::templates::page(id).unwrap();
            if let CellContent::Photo { photo, .. } = &mut p.cells[0].content {
                *photo = Some("red".into());
            }
            b.pages.push(p);
        }
        let mut e = TextEngine::new();
        let bleed = Options { bleed: true, ..Options::default() };
        let full = render_page(&b, PageRef::Page(0), &Solid, &mut e, &bleed).unwrap();
        let (w, h) = (full.image.width, full.image.height);
        for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
            assert_eq!(pixel(&full, x, y)[0], 220, "corner ({x}, {y}) of a full-bleed page is photo");
        }
        let margin = render_page(&b, PageRef::Page(1), &Solid, &mut e, &bleed).unwrap();
        assert_eq!(pixel(&margin, 0, 0), [255, 255, 255, 255], "a photo inside the margins leaves the bleed to the page colour");
        // the trim-size render of the full-bleed page is unchanged by any of this
        let trim = render_page(&b, PageRef::Page(0), &Solid, &mut e, &Options::default()).unwrap();
        assert_eq!((trim.image.width, pixel(&trim, 0, 0)[0], pixel(&trim, 719, 575)[0]), (720, 220, 220));
    }

    #[test]
    fn rect_fill_rounds_its_edges_like_the_layout_renderer() {
        let mut img = Rgba8::filled(10, 10, [255, 255, 255, 255]);
        fill(&mut img, 1.5, 1.5, 4.5, 4.5, [0, 0, 0], 1.0);
        let dark = |x, y| img.get(x, y)[0] == 0;
        // edges 1.5 and 4.5 round to 2 and 5: pixels 2, 3, 4 (a truncating fill would take 1, 2, 3)
        assert!(!dark(1, 1) && dark(2, 2) && dark(4, 4) && !dark(5, 5));
        let mut img2 = Rgba8::filled(4, 4, [255; 4]);
        fill(&mut img2, f32::NAN, -5.0, f32::INFINITY, 1e9, [0, 0, 0], f32::NAN);
        fill(&mut img2, 3.0, 3.0, 1.0, 1.0, [0, 0, 0], 1.0);
        assert_eq!(img2.get(2, 2), [255; 4], "an inverted rectangle is empty");
    }

    // ---- text placement ----

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    /// One page of the default 720 × 576 pt trim with a photo cell at (0.1, 0.1, 0.8, 0.5).
    fn photo_text_book(position: PhotoTextPos) -> Book {
        let mut b = Book::default();
        let mut p = crate::BookPage::default();
        p.cells.push(BookCell::photo(NRect::new(0.1, 0.1, 0.8, 0.5)));
        if let CellContent::Photo { text, .. } = &mut p.cells[0].content {
            *text = Some(crate::PhotoText { text: "cap".into(), position, offset: 6.0, ..crate::PhotoText::default() });
        }
        b.pages.push(p);
        b
    }

    #[test]
    fn photo_text_sits_above_below_or_over_its_photo() {
        // the cell is x 72, y 57.6, 576 × 288 pt (bottom 345.6); 9 pt text is 2 lines × 10.8 + 2 = 23.6 pt tall
        let rect = |pos| {
            let items = text_items(&photo_text_book(pos), PageRef::Page(0), &Solid, false);
            assert_eq!(items.len(), 1, "{pos:?}");
            (items[0].rect, items[0].style.valign)
        };
        let (below, v) = rect(PhotoTextPos::Below);
        assert!(near(below.x, 72.0) && near(below.y, 345.6 + 6.0) && near(below.w, 576.0) && near(below.h, 23.6), "{below:?}");
        assert_eq!(v, VAlign::Top);
        let (above, v) = rect(PhotoTextPos::Above);
        assert!(near(above.x, 72.0) && near(above.bottom(), 57.6 - 6.0) && near(above.h, 23.6), "{above:?}");
        assert_eq!(v, VAlign::Bottom, "text above hugs the photo");
        let (over, _) = rect(PhotoTextPos::Over);
        assert!(near(over.x, 78.0) && near(over.w, 564.0) && near(over.bottom(), 345.6 - 6.0), "{over:?}");
    }

    #[test]
    fn page_text_hugs_the_top_or_bottom_edge() {
        let mut b = Book::default();
        let p = crate::BookPage {
            text: Some(crate::PageText { text: "x".into(), position: PageTextPos::Top, offset: 36.0, ..crate::PageText::default() }),
            ..crate::BookPage::default()
        };
        b.pages.push(p.clone());
        // 12 pt text: 3 lines of 14.4 = 43.2 pt
        let top = &text_items(&b, PageRef::Page(0), &Solid, false)[0];
        assert!(
            near(top.rect.y, 36.0) && near(top.rect.h, 43.2) && near(top.rect.x, TEXT_SAFE) && near(top.rect.w, 720.0 - 2.0 * TEXT_SAFE),
            "{:?}",
            top.rect
        );
        b.pages[0].text.as_mut().unwrap().position = PageTextPos::Bottom;
        let bottom = &text_items(&b, PageRef::Page(0), &Solid, false)[0];
        assert!(near(bottom.rect.bottom(), 576.0 - 36.0), "{:?}", bottom.rect);
        // empty text draws nothing
        b.pages[0].text.as_mut().unwrap().text = "  ".into();
        assert!(text_items(&b, PageRef::Page(0), &Solid, false).is_empty());
    }

    #[test]
    fn page_numbers_alternate_sides_and_follow_their_position() {
        let mut b = Book::default();
        for _ in 0..3 {
            b.pages.push(crate::templates::page("blank").unwrap());
        }
        b.numbers.show = true;
        b.numbers.offset = 24.0;
        // 9 pt number: box 36 wide, 12.6 tall; page 1 (index 0) is a right-hand page
        let num = |b: &Book, i: usize| text_items(b, PageRef::Page(i), &Solid, false).into_iter().next().map(|t| (t.text, t.rect, t.style.align));
        let (text, r, a) = num(&b, 0).unwrap();
        assert_eq!(text, "1");
        assert!(near(r.x, 720.0 - 24.0 - 36.0) && near(r.bottom(), 576.0 - 24.0) && a == crate::HAlign::Right, "{r:?}");
        let (text, r, a) = num(&b, 1).unwrap();
        assert_eq!(text, "2");
        assert!(near(r.x, 24.0) && near(r.bottom(), 576.0 - 24.0) && a == crate::HAlign::Left, "{r:?}");
        assert!(near(num(&b, 2).unwrap().1.x, 720.0 - 24.0 - 36.0), "page 3 is on the right again");
        b.numbers.position = NumberPos::TopCorner;
        assert!(near(num(&b, 0).unwrap().1.y, 24.0));
        b.numbers.position = NumberPos::TopCenter;
        let (_, r, a) = num(&b, 1).unwrap();
        assert!(near(r.x, (720.0 - 36.0) / 2.0) && near(r.y, 24.0) && a == crate::HAlign::Center, "{r:?}");
        b.numbers.position = NumberPos::BottomCenter;
        assert!(near(num(&b, 0).unwrap().1.bottom(), 576.0 - 24.0));
        b.numbers.position = NumberPos::Side;
        let (_, r, _) = num(&b, 1).unwrap();
        assert!(near(r.x, 24.0) && near(r.y, (576.0 - 12.6) / 2.0), "{r:?}");
        // hidden on a page, hidden everywhere, and never on a cover
        b.pages[1].hide_number = true;
        assert!(num(&b, 1).is_none() && num(&b, 0).is_some());
        assert_eq!((page_number(&b, PageRef::Page(1)), page_number(&b, PageRef::Page(2)), page_number(&b, PageRef::Front)), (None, Some(3), None));
        b.numbers.show = false;
        assert!(num(&b, 0).is_none());
    }

    // ---- fonts ----

    #[test]
    fn a_font_the_machine_lacks_is_reported_once_in_the_render_and_by_missing_fonts() {
        let mut b = Book::default();
        let mut p = crate::templates::page("1-caption").unwrap();
        for c in &mut p.cells {
            if let CellContent::Text { text, style } = &mut c.content {
                *text = "Hello".into();
                style.font = "No Such Family 7".into();
            }
        }
        b.pages.push(p);
        let mut e = TextEngine::new();
        assert_eq!(missing_fonts(&b, &mut e), vec!["font \"No Such Family 7\" is not installed; the default font is used instead".to_string()]);
        let r = render_page(&b, PageRef::Page(0), &Solid, &mut e, &Options::default()).unwrap();
        assert_eq!(r.warnings.iter().filter(|w| w.contains("No Such Family 7")).count(), 1, "{:?}", r.warnings);
        // the bundled family and the empty (UI font) name are present
        if let CellContent::Text { style, .. } = &mut b.pages[0].cells[1].content {
            style.font = "Inter".into();
        }
        assert!(missing_fonts(&b, &mut e).is_empty());
        assert!(render_page(&b, PageRef::Page(0), &Solid, &mut e, &Options::default()).unwrap().warnings.is_empty());
        // page numbers and page text are checked too
        b.numbers.style.font = "Gone Sans".into();
        assert_eq!(missing_fonts(&b, &mut e).len(), 1);
    }
}
