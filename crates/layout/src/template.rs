//! Templates: a layout document without photos, plus a name. User templates are saved as JSON;
//! the built-ins are our own designs.

use serde::{Deserialize, Serialize};

use crate::grid::Grid;
use crate::{Align, Cell, CellKind, CreationKind, Document, Fit, GraphicCell, Insets, LayoutError, Page, PageLayout, Rect, Result, Size, TextStyle};

/// A named layout to start from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    /// Built-in templates can't be deleted or overwritten.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub builtin: bool,
    pub document: Document,
}

impl Template {
    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self).map_err(|e| LayoutError::Json(e.to_string()))
    }
    /// Parses and validates a saved template.
    pub fn from_json(s: &str) -> Result<Template> {
        let mut t: Template = serde_json::from_str(s).map_err(|e| LayoutError::Json(e.to_string()))?;
        // only this build's own designs are built in, whatever a file says of itself
        t.builtin = false;
        if t.name.trim().is_empty() || t.name.len() > 256 {
            return Err(LayoutError::Invalid("a template needs a name (up to 256 bytes)".into()));
        }
        if t.document.pages.is_empty() {
            return Err(LayoutError::Invalid("a template has at least one page".into()));
        }
        t.document.validate()?;
        Ok(t)
    }

    /// A document with `photos` placed into the template's empty photo cells, as [`fill_slots`]
    /// does it.
    pub fn instantiate(&self, photos: &[String], repeat_one: bool) -> Result<Document> {
        if self.document.pages.is_empty() {
            return Err(LayoutError::Invalid("the template has no pages".into()));
        }
        Ok(Document { pages: fill_slots(&self.document.pages, photos, repeat_one)?, ..self.document.clone() })
    }
}

/// `templates` filled with `photos`: the empty photo cells take the photos in order and the pages
/// repeat, pages without photo cells with them, until all are placed; a cell that already names a
/// photo keeps it. With `repeat_one`, each photo takes a copy of the pages of its own, in every
/// empty cell (picture packages). With no photos, or no empty cell, the pages as they are.
///
/// The one rule for layout templates and print jobs. More than [`crate::MAX_PAGES`] pages is an
/// error: with `repeat_one` found before any page is copied, otherwise as soon as the page past
/// the limit would be made.
pub fn fill_slots(templates: &[PageLayout], photos: &[String], repeat_one: bool) -> Result<Vec<PageLayout>> {
    let too_many = || LayoutError::Invalid(format!("more than {} pages", crate::MAX_PAGES));
    let empty = |c: &&mut crate::PhotoCell| c.photo.is_none();
    let slots: usize = templates.iter().map(|p| p.photo_cells().filter(|c| c.photo.is_none()).count()).sum();
    if photos.is_empty() || slots == 0 {
        return Ok(templates.to_vec());
    }
    let mut out = Vec::new();
    if repeat_one {
        if photos.len().checked_mul(templates.len()).is_none_or(|n| n > crate::MAX_PAGES) {
            return Err(too_many());
        }
        for photo in photos {
            for t in templates {
                let mut p = t.clone();
                p.cells.iter_mut().filter_map(Cell::as_photo_mut).filter(empty).for_each(|c| c.photo = Some(photo.clone()));
                out.push(p);
            }
        }
        return Ok(out);
    }
    let mut next = photos.iter();
    let mut left = photos.len();
    // every round places at least one photo (`slots` isn't 0), so this ends
    while left > 0 {
        for t in templates {
            if left == 0 {
                break;
            }
            if out.len() >= crate::MAX_PAGES {
                return Err(too_many());
            }
            let mut p = t.clone();
            for c in p.cells.iter_mut().filter_map(Cell::as_photo_mut).filter(empty) {
                if let Some(ph) = next.next() {
                    c.photo = Some(ph.clone());
                    left -= 1;
                }
            }
            out.push(p);
        }
    }
    Ok(out)
}

fn builtin(name: &str, kind: CreationKind, page: Page, pages: Vec<PageLayout>) -> Template {
    Template { name: name.into(), builtin: true, document: Document { pages, ..Document::new(kind, page) } }
}

fn grid(page: &Page, rows: u32, cols: u32, gutter: f32, fit: Fit, caption: Option<&str>) -> PageLayout {
    let g = Grid {
        caption_height: if caption.is_some() { 14.0 } else { 0.0 },
        caption: caption.map(str::to_string),
        ..Grid::new(rows, cols).with_gutter(gutter)
    };
    g.layout(page, fit).unwrap_or_default()
}

fn caption(rect: Rect, text: &str, size: f32, align: Align) -> Cell {
    Cell::text(rect, text, TextStyle { size, align, ..TextStyle::default() })
}

/// The built-in templates (own designs). Page sizes: US Letter, A4, a 10×8 in landscape book,
/// 16:9 slides and a web page.
pub fn builtin_templates() -> Vec<Template> {
    let letter = Page::new(Size::inches(8.5, 11.0)).with_margins(Insets::all(36.0));
    let a4 = Page::new(Size::mm(210.0, 297.0)).with_margins(Insets::all(15.0 * crate::PT_PER_MM));
    let letter_land = Page::new(Size::inches(8.5, 11.0).landscape()).with_margins(Insets::all(36.0));
    let book = Page { bleed: 9.0, ..Page::new(Size::inches(10.0, 8.0)).with_margins(Insets::all(36.0)) };
    let slide = Page { background: [24, 24, 24, 255], ..Page::new(Size::new(1920.0, 1080.0)) };
    let web = Page { background: [32, 32, 32, 255], ..Page::new(Size::new(1200.0, 900.0)).with_margins(Insets::all(40.0)) };

    let mut fine_art = grid(&letter, 1, 1, 0.0, Fit::Fit, None);
    // mat: 1.25 in border with the title below
    if let Some(c) = fine_art.cells.first_mut() {
        c.rect = letter.trim().inset(&Insets { top: 90.0, right: 90.0, bottom: 150.0, left: 90.0 });
    }
    let fa = letter.size;
    fine_art.cells.push(caption(Rect::new(90.0, fa.h - 130.0, fa.w - 180.0, 20.0), "{Title}", 12.0, Align::Center));
    fine_art.cells.push(caption(Rect::new(90.0, fa.h - 105.0, fa.w - 180.0, 14.0), "{Exposure} · {Date}", 8.0, Align::Center));

    let triptych = grid(&letter_land, 1, 3, 12.0, Fit::Fill, None);

    let full_bleed = PageLayout {
        cells: vec![{
            let mut c = Cell::photo(book.bleed_box());
            if let Some(p) = c.as_photo_mut() {
                p.fit = Fit::Fill;
            }
            c
        }],
        guides: Vec::new(),
    };
    let mut book_two = grid(&book, 1, 2, 18.0, Fit::Fill, None);
    book_two.cells.push(caption(Rect::new(36.0, book.size.h - 30.0, book.size.w - 72.0, 14.0), "{Caption}", 9.0, Align::Center));

    let mut slide_title = PageLayout { cells: vec![Cell::photo(Rect::new(160.0, 60.0, 1600.0, 860.0))], guides: Vec::new() };
    slide_title.cells.push(Cell {
        rect: Rect::new(160.0, 950.0, 1600.0, 60.0),
        kind: CellKind::Text(crate::TextCell {
            text: "{Title}".into(),
            style: TextStyle { size: 40.0, color: [235, 235, 235, 255], align: Align::Center, ..TextStyle::default() },
            source: None,
        }),
    });

    let mut web_grid = grid(&web, 3, 4, 16.0, Fit::Fill, None);
    web_grid.cells.insert(0, Cell::graphic(web.trim(), GraphicCell { fill: Some([32, 32, 32, 255]), ..GraphicCell::default() }));

    vec![
        builtin("1 Large, Letter", CreationKind::Print, letter.clone(), vec![grid(&letter, 1, 1, 0.0, Fit::Fit, None)]),
        builtin("Fine Art Mat", CreationKind::Print, letter.clone(), vec![fine_art]),
        builtin("2×2 Cells, A4", CreationKind::Print, a4.clone(), vec![grid(&a4, 2, 2, 18.0, Fit::Fill, None)]),
        builtin("4×5 Contact Sheet", CreationKind::Print, letter.clone(), vec![grid(&letter, 5, 4, 9.0, Fit::Fit, Some("{Filename}"))]),
        builtin("Triptych", CreationKind::Print, letter_land, vec![triptych]),
        builtin("Full Bleed Spread", CreationKind::Book, book.clone(), vec![full_bleed]),
        builtin("Two Up with Caption", CreationKind::Book, book, vec![book_two]),
        builtin("Title Slide", CreationKind::Slideshow, slide, vec![slide_title]),
        builtin("Grid Gallery", CreationKind::Web, web, vec![web_grid]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtins_are_valid_and_round_trip() {
        let all = builtin_templates();
        assert!(all.len() >= 8);
        for t in &all {
            t.document.validate().unwrap();
            assert!(t.document.pages.iter().all(|p| !p.cells.is_empty()), "{}", t.name);
            let back = Template::from_json(&t.to_json().unwrap()).unwrap();
            assert!(t.builtin && !back.builtin, "a template read from text is not a built-in one");
            assert_eq!(back, Template { builtin: false, ..t.clone() });
        }
    }

    #[test]
    fn instantiate_repeats_pages() {
        let sheet = builtin_templates().into_iter().find(|t| t.name == "4×5 Contact Sheet").unwrap();
        let photos: Vec<String> = (0..45).map(|i| i.to_string()).collect();
        let doc = sheet.instantiate(&photos, false).unwrap();
        assert_eq!(doc.pages.len(), 3);
        assert_eq!(doc.photos().len(), 45);
        assert_eq!(doc.photos()[44], "44");
        let one = sheet.instantiate(&photos[..2], true).unwrap();
        assert_eq!(one.pages.len(), 2);
        assert!(one.pages[1].photo_cells().all(|c| c.photo.as_deref() == Some("1")));
        assert_eq!(sheet.instantiate(&[], false).unwrap().pages.len(), 1);
    }

    #[test]
    fn hostile_template_json_is_an_error() {
        assert!(matches!(Template::from_json("{"), Err(LayoutError::Json(_))));
        let invalid = |json: &str, about: &str| match Template::from_json(json) {
            Err(LayoutError::Invalid(m)) => assert!(m.contains(about), "{m}"),
            other => panic!("{json}: {other:?}"),
        };
        invalid(r#"{"name":"x","document":{"kind":"print","page":{"size":{"w":1e30,"h":10}},"pages":[{}]}}"#, "page size");
        invalid(r#"{"name":"","document":{"kind":"print","page":{"size":{"w":100,"h":100}},"pages":[{}]}}"#, "name");
        invalid(r#"{"name":"x","document":{"version":99,"kind":"print","page":{"size":{"w":100,"h":100}},"pages":[{}]}}"#, "newer");
        let ok = r#"{"name":"x","document":{"kind":"print","page":{"size":{"w":100,"h":100}},"pages":[{"cells":[{"rect":{"x":0,"y":0,"w":10,"h":10},"type":"photo","zoom":1}]}]}}"#;
        assert_eq!(Template::from_json(ok).unwrap().document.pages[0].cells.len(), 1);
        invalid(&ok.replace("\"zoom\":1", "\"rotate\":9"), "rotate");
    }

    fn slot(photo: Option<&str>) -> Cell {
        let mut c = Cell::photo(Rect::new(0.0, 0.0, 10.0, 10.0));
        if let Some(p) = c.as_photo_mut() {
            p.photo = photo.map(str::to_string);
        }
        c
    }

    fn template(pages: Vec<Vec<Cell>>) -> Template {
        let pages = pages.into_iter().map(|cells| PageLayout { cells, guides: Vec::new() }).collect();
        builtin("t", CreationKind::Print, Page::new(Size::new(100.0, 100.0)), pages)
    }

    /// Each page's photo cells, `-` for an empty one; a page without photo cells is an empty text.
    fn placed(doc: &Document) -> Vec<String> {
        doc.pages.iter().map(|p| p.photo_cells().map(|c| c.photo.as_deref().unwrap_or("-")).collect()).collect()
    }

    fn ids(n: usize) -> Vec<String> {
        (0..n).map(|i| i.to_string()).collect()
    }

    fn cover() -> Vec<Cell> {
        vec![caption(Rect::new(0.0, 0.0, 10.0, 10.0), "Title", 10.0, Align::Center)]
    }

    #[test]
    fn photos_fill_the_slots_and_the_pages_repeat_until_all_are_placed() {
        let two = template(vec![vec![slot(None), slot(None)]]);
        for (n, want) in [(1, vec!["0-"]), (2, vec!["01"]), (3, vec!["01", "2-"]), (4, vec!["01", "23"])] {
            assert_eq!(placed(&two.instantiate(&ids(n), false).unwrap()), want, "{n} photos");
        }
        assert_eq!(placed(&two.instantiate(&[], false).unwrap()), ["--"]);
        let twice = vec!["7".to_string(), "7".to_string()];
        assert_eq!(placed(&two.instantiate(&twice, false).unwrap()), ["77"], "a photo listed twice is placed twice");
    }

    #[test]
    fn a_page_without_photo_cells_neither_ends_the_document_nor_is_dropped() {
        let t = template(vec![cover(), vec![slot(None), slot(None)]]);
        assert_eq!(placed(&t.instantiate(&ids(3), false).unwrap()), ["", "01", "", "2-"]);
        assert_eq!(placed(&t.instantiate(&ids(2), true).unwrap()), ["", "00", "", "11"]);
        let t = template(vec![vec![slot(None)], cover(), vec![slot(None)]]);
        assert_eq!(placed(&t.instantiate(&ids(3), false).unwrap()), ["0", "", "1", "2"]);
    }

    #[test]
    fn a_photo_the_template_names_is_kept() {
        let t = template(vec![vec![slot(Some("logo")), slot(None)]]);
        assert_eq!(placed(&t.instantiate(&ids(2), false).unwrap()), ["logo0", "logo1"]);
        assert_eq!(placed(&t.instantiate(&ids(2), true).unwrap()), ["logo0", "logo1"]);
        assert_eq!(placed(&t.instantiate(&[], false).unwrap()), ["logo-"]);
        // nothing left to fill: the pages as they are
        let full = template(vec![vec![slot(Some("logo"))]]);
        assert_eq!(placed(&full.instantiate(&ids(3), false).unwrap()), ["logo"]);
        assert_eq!(placed(&full.instantiate(&ids(3), true).unwrap()), ["logo"]);
    }

    #[test]
    fn a_document_has_at_most_2000_pages() {
        let one = template(vec![vec![slot(None)]]);
        let max = crate::MAX_PAGES;
        for repeat in [false, true] {
            assert_eq!(one.instantiate(&ids(max), repeat).unwrap().pages.len(), max);
            assert!(one.instantiate(&ids(max + 1), repeat).is_err(), "repeat {repeat}");
        }
        let with_cover = template(vec![cover(), vec![slot(None)]]);
        assert_eq!(with_cover.instantiate(&ids(max / 2), false).unwrap().pages.len(), max);
        assert!(with_cover.instantiate(&ids(max / 2 + 1), false).is_err());
        assert!(template(Vec::new()).instantiate(&ids(1), false).is_err());
    }

    #[test]
    fn a_template_needs_a_name_of_up_to_256_bytes() {
        let load = |name: &str| {
            let mut t = template(vec![vec![slot(None)]]);
            t.name = name.into();
            Template::from_json(&t.to_json().unwrap())
        };
        assert!(load(&"a".repeat(256)).is_ok());
        assert!(load(&"é".repeat(128)).is_ok(), "bytes, not letters");
        for bad in ["".to_string(), "   ".into(), "a".repeat(257), format!("{}a", "é".repeat(128))] {
            assert!(matches!(load(&bad), Err(LayoutError::Invalid(m)) if m.contains("name")), "{bad:?}");
        }
    }
}
