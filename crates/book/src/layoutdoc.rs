//! A book as a shared `lcc-layout` document and back, so books are saved creations (catalog
//! collections holding a layout) and the engine's photo preparation and rendering apply.
//!
//! The layout doc carries page size, every page (covers included) with its photo and text cells
//! (padding applied, fit/fill, zoom, pan, basic type) and each page's background: colour, photo
//! (at its opacity, drawn as a photo cell under a translucent cover of the page colour) and
//! graphic (fill cells), so the layout renderer draws the same page backgrounds as
//! [`crate::render`]. What a layout cell cannot say is left out of the cells: photo captions, page
//! text, page numbers and the finer type controls (columns, tracking, kerning, leading, vertical
//! alignment, justification); the layout copy does not draw them.
//!
//! [`Document::settings`] carries the whole book (`{"book": …}`), so a saved book comes back
//! exactly ([`restore`]): book-only settings, captions, page text, padding, kerns, covers and
//! backgrounds are in the book JSON, the cells are derived from it. A layout edited since (its
//! cells no longer match what the carried book produces), or one saved without the carried book,
//! is [rebuilt](restore) from its cells: [`Fidelity`] says which, and a rebuild loses everything
//! the cells cannot hold.
//!
//! [`open_saved`] is the one place a saved book is opened: the book file next to the collection
//! when it reads, else the layout, and it reports a damaged or newer-than-this-build file instead
//! of quietly opening a degraded copy.

use serde_json::{Value, json};

use lcc_layout::{Cell, CellKind, CreationKind, Document, Fit, GraphicCell, Page, PageLayout, PhotoCell, Rect, Shape, TextCell, TextStyle};

use crate::{
    BLEED_PT, Book, BookCell, BookError, BookPage, BookSize, CellContent, CoverType, HAlign, NRect, Padding, PageRef, TypeStyle, clamp_pan,
    clamp_zoom,
    render::{graphic_rects, into_bleed},
};

/// The key of [`Document::settings`] holding the book.
pub const SETTINGS_KEY: &str = "book";

fn layout_style(s: &TypeStyle) -> TextStyle {
    TextStyle {
        family: (!s.font.is_empty()).then(|| s.font.clone()),
        size: s.size,
        color: [s.color[0], s.color[1], s.color[2], (s.opacity.clamp(0.0, 1.0) * 255.0).round() as u8],
        align: s.align.to_layout(),
        bold: s.style.bold(),
        italic: s.style.italic(),
    }
}

fn book_style(s: &TextStyle) -> TypeStyle {
    TypeStyle {
        font: s.family.clone().unwrap_or_default(),
        style: crate::FontStyle::from_flags(s.bold, s.italic),
        size: if s.size.is_finite() { s.size.clamp(crate::FONT_SIZE_PT.0, crate::FONT_SIZE_PT.1) } else { 11.0 },
        opacity: f32::from(s.color[3]) / 255.0,
        color: [s.color[0], s.color[1], s.color[2]],
        align: HAlign::from_layout(s.align),
        ..TypeStyle::default()
    }
}

fn fill_cell(rect: Rect, rgb: [u8; 3], alpha: u8) -> Cell {
    Cell::graphic(rect, GraphicCell { shape: Shape::Rect, fill: Some([rgb[0], rgb[1], rgb[2], alpha]), stroke: None })
}

/// A page's background as layout cells, bottom first: its own colour (when it differs from the
/// book's, which is the document page's), its photo at the background's opacity, its graphic.
fn background_cells(book: &Book, r: PageRef, grow: f32) -> Vec<Cell> {
    let trim = book.trim();
    let bg = book.background_of(r);
    let b = book.settings.bleed;
    let bleed_box = Rect::new(-b, -b, trim.w + 2.0 * b, trim.h + 2.0 * b);
    let mut cells = Vec::new();
    if bg.color != book.background.color {
        cells.push(fill_cell(bleed_box, bg.color, 255));
    }
    if let Some(id) = &bg.photo {
        let mut c = Cell::photo(bleed_box);
        if let Some(pc) = c.as_photo_mut() {
            pc.photo = Some(id.clone());
            pc.fit = Fit::Fill;
        }
        cells.push(c);
        // the opacity: the page colour over the opaque photo, as much as the photo is transparent
        let veil = ((1.0 - bg.photo_opacity.clamp(0.0, 1.0)) * 255.0).round() as u8;
        if veil > 0 {
            cells.push(fill_cell(bleed_box, bg.color, veil));
        }
    }
    let alpha = (bg.graphic_opacity.clamp(0.0, 1.0) * 255.0).round() as u8;
    cells.extend(
        graphic_rects(bg.graphic, trim.w, trim.h).into_iter().map(|g| fill_cell(into_bleed(g, trim.w, trim.h, grow), bg.graphic_color, alpha)),
    );
    cells
}

/// Book → layout document (front cover, pages, back cover), as a saved book stores it.
pub fn to_layout(book: &Book) -> Document {
    build_layout(book, 0.0, true)
}

/// The layout document a render of `book` draws from, never stored: its cells sit where the book's own
/// renderer ([`crate::render`]) puts them. With `bleed`, photos and graphics that reach the trim edge
/// run on into the bleed; without `empty_slots` a cell holding no photo is left out, not drawn as a
/// grey slot. What no layout cell can say is still missing: see [`not_in_layout`].
pub fn render_layout(book: &Book, bleed: bool, empty_slots: bool) -> Document {
    build_layout(book, if bleed { book.settings.bleed } else { 0.0 }, empty_slots)
}

/// What [`render_layout`] leaves out that the book's own pages show, in words, or `None` for a book it
/// draws whole (but for the finer type controls of text cells).
pub fn not_in_layout(book: &Book) -> Option<String> {
    let (mut captions, mut texts, mut numbers) = (0usize, 0usize, 0usize);
    for r in book.all_pages() {
        let Some(p) = book.page(r) else { continue };
        captions += p.cells.iter().filter(|c| matches!(&c.content, CellContent::Photo { text: Some(t), .. } if !t.text.trim().is_empty())).count();
        texts += usize::from(p.text.as_ref().is_some_and(|t| !t.text.trim().is_empty()));
        numbers += usize::from(crate::render::page_number(book, r).is_some());
    }
    let parts: Vec<String> = [(captions, "photo caption(s)"), (texts, "page text(s)"), (numbers, "page number(s)")]
        .into_iter()
        .filter(|(n, _)| *n > 0)
        .map(|(n, what)| format!("{n} {what}"))
        .collect();
    (!parts.is_empty()).then(|| parts.join(", "))
}

/// `grow` is how far past the trim a photo or graphic that touches it runs on (a page's background colour and photo
/// always fill the bleed).
fn build_layout(book: &Book, grow: f32, empty_slots: bool) -> Document {
    let trim = book.trim();
    let mut page = Page::new(trim);
    page.bleed = book.settings.bleed;
    page.background = [book.background.color[0], book.background.color[1], book.background.color[2], 255];
    let mut doc = Document::new(CreationKind::Book, page);
    doc.settings = serde_json::to_value(book).ok().map(|b| json!({ SETTINGS_KEY: b }));
    doc.text_codes = book.text_codes;
    for r in book.all_pages() {
        let Some(p) = book.page(r) else { continue };
        let mut cells = background_cells(book, r, grow);
        let kept: Vec<&BookCell> = p.cells.iter().filter(|c| empty_slots || !matches!(c.content, CellContent::Photo { photo: None, .. })).collect();
        // tokens in text cells describe the page's first photo, as on the book's own pages; the
        // background photo (drawn first) is no such photo
        let first_photo = kept.iter().position(|c| c.photo_id().is_some()).map(|i| i + cells.len());
        for c in kept {
            let rect = c.content_rect(trim);
            cells.push(match &c.content {
                CellContent::Photo { photo, fill, zoom, pan, .. } => Cell {
                    rect: into_bleed(rect, trim.w, trim.h, grow),
                    kind: CellKind::Photo(PhotoCell {
                        photo: photo.clone(),
                        fit: if *fill { Fit::Fill } else { Fit::Fit },
                        zoom: *zoom,
                        pan: *pan,
                        ..PhotoCell::default()
                    }),
                },
                CellContent::Text { text, style } => {
                    Cell { rect, kind: CellKind::Text(TextCell { text: text.clone(), style: layout_style(style), source: first_photo }) }
                }
            });
        }
        doc.pages.push(PageLayout { cells, guides: Vec::new() });
    }
    doc
}

/// How faithfully a layout document came back as a book.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fidelity {
    /// The book the document carries, and the cells are what it produces: nothing lost.
    Exact,
    /// The document carries a book but its cells were changed since (by an editor other than the
    /// book's): rebuilt from the cells, keeping the carried book's cover type.
    Rebuilt,
    /// No carried book (a document saved by an older build): rebuilt from the cells, the cover
    /// type guessed from the page count.
    Guessed,
}

/// A layout document read back as a book.
#[derive(Clone, Debug, PartialEq)]
pub struct Restored {
    pub book: Book,
    pub fidelity: Fidelity,
}

/// The book a document carries, if it does.
fn carried(doc: &Document) -> Option<Result<Book, BookError>> {
    let v = doc.settings.as_ref()?.get(SETTINGS_KEY)?;
    Some(serde_json::from_value::<Book>(v.clone()).map_err(|e| BookError::Json(e.to_string())).and_then(|b| b.validate().map(|()| b)))
}

/// The rules the text codes of the book a layout carries follow; `None` when it carries no book this build reads.
pub fn carried_text_codes(doc: &Document) -> Option<lcc_layout::tokens::TextCodes> {
    carried(doc)?.ok().map(|b| b.text_codes)
}

/// Layout doc → book. See the module docs: [`Fidelity::Exact`] when the carried book and the
/// cells agree, else the book is rebuilt from the cells (size, bleed, pages, photo and text cells,
/// a page's background photo).
///
/// A carried book from a newer build is an error rather than a rebuilt copy: opening it degraded
/// and saving would replace the richer document.
pub fn restore(doc: &Document, name: &str) -> crate::Result<Restored> {
    doc.validate()?;
    let mut codes = None;
    let hint = match carried(doc) {
        Some(Ok(mut b)) => {
            b.name = name.to_string();
            codes = Some(b.text_codes);
            let again = to_layout(&b);
            if again.page == doc.page && again.pages == doc.pages {
                return Ok(Restored { book: b, fidelity: Fidelity::Exact });
            }
            Some(b.settings.cover)
        }
        Some(Err(e)) if doc.settings.as_ref().and_then(|s| s.get(SETTINGS_KEY)).is_some_and(is_newer_book) => return Err(e),
        Some(Err(_)) | None => None,
    };
    let mut book = rebuild(doc, name, hint)?;
    // cells rebuilt into a book say what they said: the carried book's rules, else the earlier ones
    book.text_codes = codes.unwrap_or(lcc_layout::tokens::TextCodes::EARLIER);
    Ok(Restored { book, fidelity: if hint.is_some() { Fidelity::Rebuilt } else { Fidelity::Guessed } })
}

/// A book (as JSON) written by a newer build: its `version` is past this build's.
fn is_newer_book(book: &Value) -> bool {
    book.get("version").and_then(Value::as_u64).is_some_and(|v| v > u64::from(crate::BOOK_VERSION))
}

/// Layout doc → book, the cells only; see [`restore`], which also returns how faithful it is.
pub fn from_layout(doc: &Document, name: &str) -> crate::Result<Book> {
    restore(doc, name).map(|r| r.book)
}

fn rebuild(doc: &Document, name: &str, cover_hint: Option<CoverType>) -> crate::Result<Book> {
    let size = doc.page.size;
    if !(size.w > 0.0 && size.h > 0.0) {
        return Err(BookError::Invalid("page size".into()));
    }
    let bleed = doc.page.bleed.clamp(BLEED_PT.0, BLEED_PT.1);
    let mut book = Book { name: name.to_string(), ..Book::default() };
    book.settings.size = BookSize::PRESETS
        .into_iter()
        .find(|b| (b.points().w - size.w).abs() < 0.5 && (b.points().h - size.h).abs() < 0.5)
        .unwrap_or(BookSize::Custom { w: size.w / 72.0, h: size.h / 72.0 });
    book.settings.bleed = bleed;
    book.background.color = [doc.page.background[0], doc.page.background[1], doc.page.background[2]];
    let norm = |r: &Rect| NRect::new(r.x / size.w, r.y / size.h, r.w / size.w, r.h / size.h).clamped();
    let mut pages: Vec<BookPage> = doc.pages.iter().map(|pl| rebuild_page(pl, &book, size, bleed, norm)).collect();
    // covers: the carried book's say-so; with none, three or more pages mean first and last are covers
    let covers = match cover_hint {
        Some(CoverType::None) => CoverType::None,
        Some(c) if pages.len() >= 2 => c,
        Some(_) => CoverType::None,
        None if pages.len() >= 3 => CoverType::Hardcover,
        None => CoverType::None,
    };
    book.settings.cover = covers;
    if covers != CoverType::None {
        book.back = pages.pop().unwrap_or_default();
        book.front = if pages.is_empty() { BookPage::default() } else { pages.remove(0) };
    }
    book.pages = pages;
    book.validate()?;
    Ok(book)
}

fn rebuild_page(pl: &PageLayout, book: &Book, size: lcc_layout::Size, bleed: f32, norm: impl Fn(&Rect) -> NRect) -> BookPage {
    let mut page = BookPage { template: "custom".into(), ..BookPage::default() };
    let photo_cells = pl.cells.iter().filter(|c| matches!(c.kind, CellKind::Photo(_))).count();
    for (i, c) in pl.cells.iter().enumerate() {
        let full = c.rect.x <= 0.0 && c.rect.y <= 0.0 && c.rect.right() >= size.w && c.rect.bottom() >= size.h;
        // the background photo is the one cell drawn over the whole bleed box. With a bleed the
        // box reaches past the trim, which a photo cell of a template never does; without one the
        // two look alike and only a second photo on the page says it is a background
        let reaches_bleed = bleed > 0.0 && c.rect.x < -0.01 && c.rect.y < -0.01;
        match &c.kind {
            CellKind::Photo(p) if page.background.is_none() && full && (reaches_bleed || (bleed <= 0.0 && photo_cells > 1)) => {
                let mut bg = book.background.clone();
                bg.photo = p.photo.clone();
                // a veil of the page colour right over it is its transparency
                bg.photo_opacity = match pl.cells.get(i + 1).map(|n| (&n.kind, &n.rect)) {
                    Some((CellKind::Graphic(GraphicCell { fill: Some(f), .. }), r)) if *r == c.rect => 1.0 - f32::from(f[3]) / 255.0,
                    _ => 1.0,
                };
                page.background = Some(bg);
            }
            CellKind::Photo(p) => page.cells.push(BookCell {
                rect: norm(&c.rect),
                padding: Padding::default(),
                content: CellContent::Photo {
                    photo: p.photo.clone(),
                    fill: p.fit == Fit::Fill,
                    zoom: clamp_zoom(p.zoom),
                    pan: clamp_pan(p.pan),
                    text: None,
                },
            }),
            CellKind::Text(t) => page.cells.push(BookCell {
                rect: norm(&c.rect),
                padding: Padding::default(),
                content: CellContent::Text { text: t.text.clone(), style: book_style(&t.style) },
            }),
            CellKind::Graphic(_) => {}
        }
    }
    page.cells.truncate(crate::MAX_CELLS);
    page
}

/// Where a saved book's own file stands when it is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidecarText<'a> {
    /// There is no such file.
    Missing,
    /// The file is there but could not be read (the reason, for the report).
    Unreadable(&'a str),
    /// The file's text.
    Text(&'a str),
}

/// Where an opened saved book came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The book file: everything.
    File,
    /// The layout document, with this [`Fidelity`].
    Layout(Fidelity),
}

/// A saved book opened.
#[derive(Clone, Debug, PartialEq)]
pub struct Opened {
    pub book: Book,
    pub source: Source,
    /// Why the book file was not used although it exists (it could not be read, or did not parse
    /// or validate); `None` when it was used or simply is not there. Say it to the user.
    pub file_problem: Option<String>,
}

impl Opened {
    /// `true` when opening lost something a person should be told about: the layout copy is not
    /// an [`Fidelity::Exact`] one, or the book file was there and unusable.
    pub fn is_degraded(&self) -> bool {
        self.file_problem.is_some() || matches!(self.source, Source::Layout(f) if f != Fidelity::Exact)
    }
}

/// Open a saved book: its own file when that reads, else the layout document of the collection.
///
/// A book file written by a newer build is an error (the layout copy is older than it, and saving
/// that over it would lose what the newer build knows); any other unusable file falls back to the
/// layout and is reported in [`Opened::file_problem`], never silently.
pub fn open_saved(file: SidecarText<'_>, doc: &Document, name: &str) -> crate::Result<Opened> {
    let mut file_problem = None;
    match file {
        SidecarText::Missing => {}
        SidecarText::Unreadable(why) => file_problem = Some(why.to_string()),
        SidecarText::Text(text) => match Book::from_json(text) {
            Ok(book) => return Ok(Opened { book, source: Source::File, file_problem: None }),
            Err(e) => {
                if serde_json::from_str::<Value>(text).is_ok_and(|v| is_newer_book(&v)) {
                    return Err(e);
                }
                file_problem = Some(e.to_string());
            }
        },
    }
    let Restored { book, fidelity } = restore(doc, name)?;
    Ok(Opened { book, source: Source::Layout(fidelity), file_problem })
}

/// Layout page index → book `PageRef`.
pub fn page_of(book: &Book, layout_index: usize) -> Option<PageRef> {
    book.all_pages().get(layout_index).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Background, Graphic, KernPair, PageText, PhotoText, PhotoTextPos, VAlign};
    use lcc_layout::render::{PhotoSource, PlaceholderText, RenderOptions, TextRenderer};
    use lcc_layout::tokens::PhotoInfo;
    use lcc_raster::Rgba8;

    /// The document as the catalog stores it: through JSON text.
    fn stored(doc: &Document) -> Document {
        Document::from_json(&doc.to_json().unwrap()).unwrap()
    }

    /// A document as an older build saved it: no carried book.
    fn legacy(doc: &Document) -> Document {
        Document { settings: None, ..stored(doc) }
    }

    fn photo_book(cover: CoverType, pages: usize) -> Book {
        let mut b = Book::default();
        b.settings.cover = cover;
        let ids: Vec<String> = (1..=pages).map(|i| i.to_string()).collect();
        if pages > 0 {
            crate::auto::auto_layout(&mut b, &ids, &crate::auto::builtin_presets()[0]).unwrap();
        }
        b
    }

    #[test]
    fn round_trip_keeps_pages_photos_and_text() {
        let mut b = Book::default();
        crate::auto::auto_layout(&mut b, &["1".into(), "2".into(), "3".into()], &crate::auto::builtin_presets()[2]).unwrap();
        b.pages[0].background = Some(crate::Background { photo: Some("2".into()), ..Default::default() });
        if let CellContent::Text { text, .. } = &mut b.front.cells[1].content {
            *text = "Title".into();
        }
        let doc = to_layout(&b);
        doc.validate().unwrap();
        assert_eq!(doc.pages.len(), b.pages.len() + 2);
        assert_eq!(doc.photos().len(), 5); // cover + 3 + background
        let back = from_layout(&doc, "x").unwrap();
        assert_eq!(back.pages.len(), b.pages.len());
        assert_eq!(back.settings.size, b.settings.size);
        assert_eq!(back.photos(), b.photos());
        assert_eq!(back.pages[0].background.as_ref().and_then(|g| g.photo.as_deref()), Some("2"));
        assert!(matches!(&back.front.cells[1].content, CellContent::Text { text, .. } if text == "Title"));
        assert_eq!(page_of(&back, 0), Some(PageRef::Front));
    }

    /// A book using what the layout cells cannot hold.
    fn rich() -> Book {
        let mut b = photo_book(CoverType::Softcover, 3);
        b.name = "Rich".into();
        b.settings.size = BookSize::Custom { w: 9.0, h: 6.5 };
        b.settings.bleed = 12.0;
        b.settings.jpeg_quality = 70;
        b.settings.resolution = 300;
        b.settings.paper = "Lustre".into();
        b.background = Background { color: [240, 230, 210], graphic: Graphic::Frame, ..Background::default() };
        b.pages[0].background =
            Some(Background { color: [10, 20, 30], photo: Some("9".into()), photo_opacity: 0.45, graphic: Graphic::Band, ..Background::default() });
        b.pages[1].cells[0].padding = Padding { linked: false, top: 5.0, right: 6.0, bottom: 7.0, left: 8.0 };
        if let CellContent::Photo { text, zoom, pan, fill, .. } = &mut b.pages[1].cells[0].content {
            *text = Some(PhotoText { text: "{Title}".into(), position: PhotoTextPos::Over, ..PhotoText::default() });
            (*zoom, *pan, *fill) = (3.0, [0.25, -0.75], false);
        }
        b.pages[2].text = Some(PageText { text: "Chapter".into(), ..PageText::default() });
        b.pages[2].hide_number = true;
        b.numbers.show = true;
        b.favorites = vec!["4-grid".into()];
        b.front.cells.push(BookCell::text(
            NRect::new(0.1, 0.1, 0.5, 0.2),
            TypeStyle {
                align: HAlign::Justify,
                columns: 2,
                tracking: 40.0,
                valign: VAlign::Bottom,
                kerns: vec![KernPair { at: 1, amount: -20.0 }],
                ..TypeStyle::default()
            },
        ));
        b
    }

    #[test]
    fn a_saved_book_comes_back_exactly_for_every_cover_type_and_page_count() {
        for cover in [CoverType::Hardcover, CoverType::Softcover, CoverType::None] {
            for pages in [0, 1, 2, 3, 5] {
                let mut b = photo_book(cover, pages);
                b.name = "kept".into();
                let r = restore(&stored(&to_layout(&b)), "kept").unwrap();
                assert_eq!(r.fidelity, Fidelity::Exact, "{cover:?} with {pages} pages");
                assert_eq!(r.book, b, "{cover:?} with {pages} pages");
            }
        }
        // and one that uses everything the cells cannot hold
        let b = rich();
        let r = restore(&stored(&to_layout(&b)), "Rich").unwrap();
        assert_eq!((r.fidelity, &r.book), (Fidelity::Exact, &b));
        // the name is the collection's, not the carried one
        assert_eq!(restore(&stored(&to_layout(&b)), "Renamed").unwrap().book.name, "Renamed");
    }

    #[test]
    fn a_layout_edited_since_is_rebuilt_but_keeps_the_covers() {
        for (cover, pages, want_pages) in [
            (CoverType::None, 3, 3),      // no covers: the first and last pages stay interior pages
            (CoverType::Softcover, 3, 3), // softcover is not hardcover
            (CoverType::Hardcover, 0, 0), // covers only: two layout pages, not "no cover"
            (CoverType::Hardcover, 2, 2),
        ] {
            let mut doc = stored(&to_layout(&photo_book(cover, pages)));
            // an edit by something other than the book editor
            if let Some(c) = doc.pages.iter_mut().flat_map(|p| p.cells.iter_mut()).next() {
                c.rect.x += 1.0;
            }
            let r = restore(&doc, "x").unwrap();
            assert_eq!(r.fidelity, Fidelity::Rebuilt, "{cover:?}/{pages}");
            assert_eq!((r.book.settings.cover, r.book.pages.len()), (cover, want_pages), "{cover:?}/{pages}");
        }
    }

    #[test]
    fn a_layout_without_a_carried_book_guesses_covers_from_the_page_count() {
        let hard = restore(&legacy(&to_layout(&photo_book(CoverType::Hardcover, 3))), "x").unwrap();
        assert_eq!((hard.fidelity, hard.book.settings.cover, hard.book.pages.len()), (Fidelity::Guessed, CoverType::Hardcover, 3));
        // two layout pages: no cover (a guess; the layout does not say)
        let two = restore(&legacy(&to_layout(&photo_book(CoverType::None, 2))), "x").unwrap();
        assert_eq!((two.book.settings.cover, two.book.pages.len()), (CoverType::None, 2));
        // a carried book that does not parse is no carried book
        let mut doc = to_layout(&photo_book(CoverType::None, 3));
        doc.settings = Some(json!({"book": {"pages": "not a list"}}));
        assert_eq!(restore(&doc, "x").unwrap().fidelity, Fidelity::Guessed);
    }

    #[test]
    fn a_background_photo_is_told_from_a_full_page_photo_cell_in_a_rebuilt_layout() {
        let mut b = photo_book(CoverType::None, 3);
        b.settings.bleed = 9.0;
        let full = |b: &mut Book, page: usize| b.pages[page].cells = vec![BookCell::photo(NRect::FULL)];
        let set = |b: &mut Book, page: usize, id: &str, photo_id: &str| {
            if let CellContent::Photo { photo, .. } = &mut b.pages[page].cells[0].content {
                *photo = Some(photo_id.into());
            }
            b.pages[page].background = Some(Background { photo: Some(id.into()), photo_opacity: 0.3, ..Background::default() });
        };
        // (a) a page with only a background photo
        b.pages[0].cells.clear();
        b.pages[0].background = Some(Background { photo: Some("bg".into()), photo_opacity: 0.3, ..Background::default() });
        // (b) a background photo and a full-page photo cell
        full(&mut b, 1);
        set(&mut b, 1, "bg2", "cellphoto");
        // (c) a full-page photo cell with a caption cell, no background
        b.pages[2].cells = vec![BookCell::photo(NRect::FULL), BookCell::text(NRect::new(0.1, 0.8, 0.8, 0.1), TypeStyle::default())];
        b.pages[2].background = None;
        if let CellContent::Photo { photo, zoom, fill, .. } = &mut b.pages[2].cells[0].content {
            (*photo, *zoom, *fill) = (Some("full".into()), 2.0, false);
        }
        let r = rebuild(&legacy(&to_layout(&b)), "x", Some(CoverType::None)).unwrap();
        let bg = |i: usize| r.pages[i].background.as_ref().and_then(|g| g.photo.clone());
        assert_eq!((bg(0), r.pages[0].cells.len()), (Some("bg".into()), 0), "(a) a page of only its background");
        assert_eq!(bg(1).as_deref(), Some("bg2"), "(b) the background is kept");
        assert_eq!(r.pages[1].photos().collect::<Vec<_>>(), ["cellphoto"], "(b) and so is the photo cell");
        assert_eq!(bg(2), None, "(c) a full-page photo with a caption is not a background");
        assert!(matches!(&r.pages[2].cells[0].content, CellContent::Photo { photo: Some(p), zoom, fill: false, .. } if p == "full" && *zoom == 2.0));
        // the veil of the page colour over the background is its opacity
        let opacity = r.pages[0].background.as_ref().map(|g| g.photo_opacity).unwrap();
        assert!((opacity - 0.3).abs() < 0.01, "{opacity}");
        // without a bleed the two look alike: a lone full-page photo is a photo cell, a second photo makes the first a background
        let mut flat = photo_book(CoverType::None, 2);
        flat.settings.bleed = 0.0;
        flat.pages[0].cells = vec![BookCell::photo(NRect::FULL)];
        flat.pages[1].cells = vec![BookCell::photo(NRect::FULL), BookCell::photo(NRect::new(0.2, 0.2, 0.3, 0.3))];
        let r = restore(&legacy(&to_layout(&flat)), "x").unwrap().book;
        assert_eq!((r.pages[0].background.is_none(), r.pages[0].cells.len()), (true, 1));
        assert_eq!((r.pages[1].background.is_some(), r.pages[1].cells.len()), (true, 1));
        // two full-page photos: the first is the background and the second stays a cell
        flat.pages[1].cells = vec![BookCell::photo(NRect::FULL), BookCell::photo(NRect::FULL)];
        for (i, id) in ["first", "second"].into_iter().enumerate() {
            if let CellContent::Photo { photo, .. } = &mut flat.pages[1].cells[i].content {
                *photo = Some(id.into());
            }
        }
        let r = restore(&legacy(&to_layout(&flat)), "x").unwrap().book;
        assert_eq!(r.pages[1].background.as_ref().and_then(|g| g.photo.as_deref()), Some("first"));
        assert_eq!(r.pages[1].photos().collect::<Vec<_>>(), ["second"]);
    }

    #[test]
    fn foreign_cells_out_of_range_are_clamped_not_refused() {
        let mut doc = legacy(&to_layout(&photo_book(CoverType::None, 2)));
        let c = &mut doc.pages[0].cells[0];
        c.rect = Rect::new(-9000.0, 9000.0, 20000.0, 0.0);
        if let CellKind::Photo(p) = &mut c.kind {
            p.zoom = 1e9;
            p.pan = [50.0, -50.0];
        }
        if let CellKind::Photo(p) = &mut doc.pages[1].cells[0].kind {
            p.zoom = 0.0;
        }
        doc.pages[1].cells.push(Cell::text(Rect::new(0.0, 0.0, 10.0, 10.0), "t", TextStyle { size: 0.25, ..TextStyle::default() }));
        let b = from_layout(&doc, "x").unwrap();
        assert!(matches!(&b.pages[0].cells[0].content, CellContent::Photo { zoom, pan, .. } if *zoom == 10.0 && *pan == [1.0, -1.0]));
        assert!(matches!(&b.pages[1].cells[0].content, CellContent::Photo { zoom, .. } if *zoom == 1.0));
        assert!(b.validate().is_ok());
    }

    #[test]
    fn opening_a_saved_book_says_when_it_could_not_use_the_book_file() {
        let b = rich();
        let doc = stored(&to_layout(&b));
        let text = b.to_json().unwrap();
        // the file reads: it wins, whatever the layout says
        let o = open_saved(SidecarText::Text(&text), &legacy(&doc), "Rich").unwrap();
        assert_eq!((o.source, o.file_problem.is_none(), o.is_degraded(), &o.book), (Source::File, true, false, &b));
        // no file, but the layout carries the book: exact, nothing to report
        let o = open_saved(SidecarText::Missing, &doc, "Rich").unwrap();
        assert_eq!((o.source, o.is_degraded(), &o.book), (Source::Layout(Fidelity::Exact), false, &b));
        // an unreadable or damaged file is reported even when the layout restores exactly
        for file in
            [SidecarText::Unreadable("permission denied"), SidecarText::Text("{ not json"), SidecarText::Text(r#"{"settings": {"resolution": 1}}"#)]
        {
            let o = open_saved(file, &doc, "Rich").unwrap();
            assert!(o.file_problem.is_some() && o.is_degraded(), "{file:?}");
            assert_eq!(o.source, Source::Layout(Fidelity::Exact));
        }
        // a layout from an older build is a guess, and a degraded open
        let o = open_saved(SidecarText::Missing, &legacy(&doc), "Rich").unwrap();
        assert_eq!((o.source, o.is_degraded()), (Source::Layout(Fidelity::Guessed), true));
        // a file from a newer build is an error: its layout copy is older than it
        let newer = text.replacen("\"version\": 1", "\"version\": 2", 1);
        assert!(newer.contains("\"version\": 2"));
        let e = open_saved(SidecarText::Text(&newer), &doc, "Rich").unwrap_err().to_string();
        assert!(e.contains("newer than this build reads"), "{e}");
        // so is a layout carrying a newer book (with no file to prefer), and a newer layout format
        let mut nd = doc.clone();
        if let Some(book) = nd.settings.as_mut().and_then(|s| s.get_mut(SETTINGS_KEY)).and_then(Value::as_object_mut) {
            book.insert("version".into(), json!(2));
        }
        assert!(open_saved(SidecarText::Missing, &nd, "Rich").is_err());
        let mut newer_doc = doc.clone();
        newer_doc.version = 99;
        assert!(open_saved(SidecarText::Missing, &newer_doc, "Rich").is_err());
    }

    struct Solid;
    impl PhotoSource for Solid {
        fn image(&self, photo: &str, _long: usize) -> Result<Rgba8, String> {
            let c = match photo {
                "bg" => [255, 0, 0, 255],
                "blue" => [0, 0, 255, 255],
                _ => [0, 200, 0, 255],
            };
            Ok(Rgba8::from_fn(8, 8, |_, _| c))
        }
        fn info(&self, photo: &str) -> PhotoInfo {
            PhotoInfo { filename: photo.into(), ..PhotoInfo::default() }
        }
    }

    #[derive(Default)]
    struct Seen(std::cell::RefCell<Vec<String>>);
    impl TextRenderer for Seen {
        fn render(&self, text: &str, _: &TextStyle, w: usize, h: usize, _: f32) -> Result<Rgba8, String> {
            self.0.borrow_mut().push(text.to_string());
            Ok(Rgba8::new(w, h))
        }
    }

    fn render_both(book: &Book, r: PageRef, index: usize) -> (Rgba8, Rgba8) {
        let doc = to_layout(book);
        let mut e = lcc_text::TextEngine::new();
        let opt = crate::render::Options { dpi: 36.0, bleed: true, text: false, ..crate::render::Options::default() };
        let direct = crate::render::render_page(book, r, &Solid, &mut e, &opt).unwrap().image;
        let ro = RenderOptions { dpi: 36.0, include_bleed: true, show_guides: false, page: 1, pages: 1, text_codes: doc.text_codes };
        let layer = lcc_layout::render::render_page(&doc.page, &doc.pages[index], &Solid, &PlaceholderText, &ro).unwrap().image;
        (direct, layer)
    }

    fn mean_diff(a: &Rgba8, b: &Rgba8) -> f32 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        let sum: u64 = a.data.iter().zip(&b.data).map(|(x, y)| (0..3).map(|k| u64::from(x[k].abs_diff(y[k]))).sum::<u64>()).sum();
        sum as f32 / (a.data.len() * 3) as f32
    }

    #[test]
    fn the_layout_renderer_draws_the_same_backgrounds_as_the_book_renderer() {
        let mut b = photo_book(CoverType::None, 2);
        b.settings.size = BookSize::Custom { w: 4.0, h: 3.0 };
        b.background = Background { color: [250, 250, 250], ..Background::default() };
        // page 1: background photo at 30 %, graphic; page 2: its own colour and a photo cell on top
        b.pages[0].background = Some(Background {
            color: [255, 255, 255],
            photo: Some("bg".into()),
            photo_opacity: 0.3,
            graphic: Graphic::Band,
            ..Background::default()
        });
        b.pages[1].background = Some(Background { color: [10, 30, 60], graphic: Graphic::Corners, graphic_opacity: 0.5, ..Background::default() });
        for i in 0..2 {
            b.pages[i].cells = vec![BookCell::photo(NRect::new(0.25, 0.25, 0.5, 0.5))];
            if let CellContent::Photo { photo, .. } = &mut b.pages[i].cells[0].content {
                *photo = Some("blue".into());
            }
        }
        for i in 0..2 {
            let (direct, layer) = render_both(&b, PageRef::Page(i), i);
            let d = mean_diff(&direct, &layer);
            assert!(d < 1.5, "page {} differs by {d} levels on average", i + 1);
        }
        // what the transparent background looks like: red at 30 % over white, in the bleed corner
        let (_, layer) = render_both(&b, PageRef::Page(0), 0);
        let px = layer.get(0, 0);
        assert!(px[0] >= 253 && (170..=186).contains(&px[1]) && (170..=186).contains(&px[2]), "{px:?}");
        // and the page's own colour behind page 2
        let (_, layer) = render_both(&b, PageRef::Page(1), 1);
        let px = layer.get(1, 1);
        assert!(px[0] < 20 && (25..40).contains(&px[1]), "{px:?}");
    }

    #[test]
    fn tokens_in_a_layout_text_cell_describe_the_pages_photo_not_its_background() {
        let mut b = photo_book(CoverType::None, 1);
        b.pages[0].background = Some(Background { photo: Some("bg".into()), ..Background::default() });
        b.pages[0].cells =
            vec![BookCell::text(NRect::new(0.1, 0.1, 0.5, 0.2), TypeStyle::default()), BookCell::photo(NRect::new(0.1, 0.4, 0.5, 0.4))];
        if let CellContent::Text { text, .. } = &mut b.pages[0].cells[0].content {
            *text = "{Filename}".into();
        }
        if let CellContent::Photo { photo, .. } = &mut b.pages[0].cells[1].content {
            *photo = Some("main".into());
        }
        let doc = to_layout(&b);
        let seen = Seen::default();
        let ro = RenderOptions { dpi: 36.0, include_bleed: false, show_guides: false, page: 1, pages: 1, text_codes: doc.text_codes };
        lcc_layout::render::render_page(&doc.page, &doc.pages[0], &Solid, &seen, &ro).unwrap();
        assert_eq!(*seen.0.borrow(), ["main"]);
    }

    /// What is stored keeps each cell where the book has it, empty slots included; a render grows what touches the trim
    /// into the bleed, as the book's own pages do, and can leave the empty slots out.
    #[test]
    fn a_render_layout_grows_into_the_bleed_and_the_stored_one_does_not() {
        let mut b = photo_book(CoverType::None, 1);
        b.settings.bleed = 9.0;
        let trim = b.trim();
        let full = BookCell {
            rect: NRect::FULL,
            padding: Default::default(),
            content: CellContent::Photo { photo: Some("1".into()), fill: true, zoom: 1.0, pan: [0.0, 0.0], text: None },
        };
        b.pages[0].cells = vec![BookCell::photo(NRect::new(0.4, 0.4, 0.2, 0.2)), full, BookCell::text(NRect::FULL, TypeStyle::default())];
        let rects = |d: &Document| d.pages[0].cells.iter().filter(|c| c.as_photo().is_some()).map(|c| c.rect).collect::<Vec<_>>();
        let on_trim = Rect::new(0.0, 0.0, trim.w, trim.h);
        let in_bleed = Rect::new(-9.0, -9.0, trim.w + 18.0, trim.h + 18.0);

        let stored = to_layout(&b);
        assert_eq!(rects(&stored).len(), 2);
        assert_eq!(rects(&stored)[1], on_trim);
        assert_eq!(render_layout(&b, false, true), stored, "without bleed it is the stored one");

        let printed = render_layout(&b, true, false);
        assert_eq!(rects(&printed), [in_bleed], "grown, and the empty slot is left out");
        // the text cell stays put, and its tokens still name the photo cell, wherever that now is in the list
        let text = printed.pages[0].cells.iter().find_map(|c| match &c.kind {
            CellKind::Text(t) => Some((c.rect, t.source)),
            _ => None,
        });
        let at = printed.pages[0].cells.iter().position(|c| c.as_photo().is_some_and(|p| p.photo.as_deref() == Some("1")));
        assert_eq!(text, Some((on_trim, at)));
        assert_eq!(rects(&render_layout(&b, true, true)).len(), 2, "slots kept when asked for");
    }

    #[test]
    fn what_a_layout_leaves_out_is_named() {
        let mut b = photo_book(CoverType::None, 2);
        assert_eq!(not_in_layout(&b), None);
        let caption = |text: &str| Some(crate::PhotoText { text: text.into(), ..Default::default() });
        if let CellContent::Photo { text, .. } = &mut b.pages[0].cells[0].content {
            *text = caption("  ");
        }
        assert_eq!(not_in_layout(&b), None, "a blank caption draws nothing");
        if let CellContent::Photo { text, .. } = &mut b.pages[0].cells[0].content {
            *text = caption("{Title}");
        }
        assert_eq!(not_in_layout(&b).as_deref(), Some("1 photo caption(s)"));
        b.pages[1].text = Some(crate::PageText { text: "Words".into(), ..Default::default() });
        b.numbers.show = true;
        assert_eq!(not_in_layout(&b).as_deref(), Some("1 photo caption(s), 1 page text(s), 2 page number(s)"));
    }
}
