//! Never-crash (P6.2): saved books and `book.*` op parameters (from agents and the UI) are
//! untrusted; a damaged document or hostile parameter must be an error or clamped render, never a
//! panic or unbounded allocation.

use lcc_book::render::{Options, render_page};
use lcc_book::{Book, BookSize, PageRef, ops};
use lcc_layout::render::PhotoSource;
use lcc_raster::Rgba8;
use lcc_text::TextEngine;
use serde_json::{Value, json};

struct Tiny;

impl PhotoSource for Tiny {
    fn image(&self, photo: &str, _long: usize) -> Result<Rgba8, String> {
        if photo.ends_with('7') {
            return Err("offline".into());
        }
        Ok(Rgba8::from_fn(6, 4, |x, y| [x as u8 * 40, y as u8 * 50, 90, 255]))
    }
}

/// Every call is valid in this order on a fresh book (`sample` asserts it): the seed the fuzzers
/// mutate must be the whole book, not what is left of it after some calls failed.
fn calls() -> Vec<(&'static str, Value)> {
    vec![
        ("book.new", json!({"size": "a4", "kind": "pdf", "cover": "softcover"})),
        ("book.settings", json!({"size": "custom", "width": 9, "height": 6, "jpegQuality": 80, "resolution": 300})),
        ("book.addPage", json!({"template": "4-grid"})),
        ("book.addPage", json!({"template": "1-caption"})),
        ("book.addPage", json!({"template": "4-grid", "after": 1})),
        ("book.addPage", json!({"blank": true})),
        ("book.movePage", json!({"page": 3, "to": 1})),
        ("book.template", json!({"page": 1, "template": "1-caption"})),
        ("book.place", json!({"page": 2, "cell": 0, "photo": 9})),
        ("book.place", json!({"page": "front", "cell": 0, "photo": "1"})),
        ("book.swap", json!({"from": {"page": 1, "cell": 0}, "to": {"page": 2, "cell": 0}})),
        ("book.cell", json!({"page": 1, "cell": 0, "zoom": 2, "pan": [0.5, -0.5], "padding": 6, "fill": false})),
        ("book.text", json!({"page": 1, "cell": 1, "text": "Hello {Title}"})),
        ("book.photoText", json!({"page": 1, "cell": 0, "text": "{Filename}", "position": "above", "style": {"size": 8}})),
        ("book.pageText", json!({"page": 1, "text": "Chapter one", "position": "top"})),
        ("book.type", json!({"page": 1, "cell": 1, "style": {"columns": 2, "tracking": 50, "color": [10, 20, 30], "align": "justify"}})),
        ("book.type", json!({"page": 1, "cell": 1, "kern": {"at": 2, "amount": -30}})),
        ("book.textPreset", json!({"name": "Mine", "style": {"size": 14}})),
        ("book.background", json!({"color": "#f0e8d8", "graphic": "frame"})),
        ("book.background", json!({"page": 2, "photo": "1", "photoOpacity": 0.2})),
        ("book.guides", json!({"bleed": false, "fillerText": false})),
        ("book.pageNumbers", json!({"show": true, "position": "bottomCenter"})),
        ("book.favorite", json!({"template": "4-grid"})),
        ("book.removePage", json!({"page": 4})),
    ]
}

/// `calls()` run in order; every one must succeed.
fn sample() -> Book {
    let mut b = Book::default();
    for (id, p) in calls() {
        ops::apply(&mut b, id, &p).unwrap_or_else(|e| panic!("seed call {id} {p} failed: {e}"));
    }
    b
}

/// What the seeds must reach for the fuzzers to be worth running: several pages, covers, text with
/// kerns, a caption, a page background photo.
#[test]
fn the_seed_book_is_the_whole_book() {
    let b = sample();
    assert_eq!(b.pages.len(), 3);
    assert!(b.has_cover() && b.numbers.show && b.favorites == ["4-grid"]);
    assert!(b.pages[0].text.is_some() && b.pages[1].background.as_ref().is_some_and(|g| g.photo.is_some()));
    assert!(b.pages.iter().flat_map(|p| &p.cells).any(|c| matches!(&c.content, lcc_book::CellContent::Photo { text: Some(_), .. })));
    assert!(b.pages[0].cells.iter().any(|c| matches!(&c.content, lcc_book::CellContent::Text { style, .. } if !style.kerns.is_empty())));
    assert!(Book::from_json(&b.to_json().unwrap()).is_ok());
    // the auto layout replaces the pages (a second seed shape), still without a failed call
    let mut b = b;
    ops::apply(&mut b, "book.autoLayout", &json!({"photos": ["1", "2", "3", "17"], "preset": "One Photo Per Page"})).unwrap();
    assert!(b.pages.len() >= 4);
}

fn render_all(b: &Book, e: &mut TextEngine, dpi: f32, bleed: bool, editor: bool) {
    let opt = Options { dpi, bleed, editor, ..Options::default() };
    for r in b.all_pages().into_iter().take(40) {
        let _ = render_page(b, r, &Tiny, e, &opt);
    }
}

/// Export a damaged but valid book (kept small: the exporters validate first, and a mutated book
/// may ask for 600 ppi on a 40 inch page).
fn export_all(b: &Book, e: &mut TextEngine) {
    if b.pages.len() > 12 {
        return;
    }
    let mut small = b.clone();
    small.settings.resolution = 72;
    small.settings.size = BookSize::SmallSquare;
    let _ = lcc_book::export::export_pdf(&small, &Tiny, e, &mut |_, _| true);
    let _ = lcc_book::export::export_jpegs(&small, &Tiny, e, &mut |_, _| true);
}

#[test]
fn damaged_book_documents_never_panic() {
    let seed = sample().to_json().unwrap();
    assert!(Book::from_json(&seed).is_ok());
    let mut e = TextEngine::new();
    let mut n = 0usize;
    lcc_fuzzkit::run_json("book.document", &[&seed], 400, |s| {
        n += 1;
        let valid = Book::from_json(s);
        // unvalidated too: in-memory edits reach the renderer without `from_json`
        if let Ok(b) = serde_json::from_str::<Book>(s) {
            // the pixel budget and the draw options vary: tiny, small, with and without bleed/editor overlays
            let dpi = [4.0, 18.0, 36.0][n % 3];
            render_all(&b, &mut e, dpi, n.is_multiple_of(2), n % 5 < 2);
        }
        if let Ok(b) = valid
            && n.is_multiple_of(40)
        {
            export_all(&b, &mut e);
        }
        // the layout copy of whatever parsed, and back
        if let Ok(b) = serde_json::from_str::<Book>(s) {
            let doc = lcc_book::layoutdoc::to_layout(&b);
            let _ = lcc_book::layoutdoc::restore(&doc, "x");
        }
    });
}

#[test]
fn hostile_op_parameters_never_panic() {
    let base = sample();
    let calls = calls();
    let params: Vec<String> = calls.iter().map(|(_, p)| p.to_string()).collect();
    let seeds: Vec<&str> = params.iter().map(String::as_str).collect();
    // every listed op, not just the ones the seed book used, plus an id that is none
    let ids: Vec<&str> = ops::OPS.iter().map(|o| o.0).chain(["book.nope"]).collect();
    let mut rng = lcc_fuzzkit::Rng::new(5);
    let mut e = TextEngine::new();
    let mut n = 0usize;
    lcc_fuzzkit::run_json("book.ops", &seeds, 3000, |s| {
        let Ok(p) = serde_json::from_str::<Value>(s) else { return };
        let mut b = base.clone();
        for _ in 0..3 {
            let id = ids[rng.below(ids.len())];
            let _ = ops::apply(&mut b, id, &p);
        }
        n += 1;
        if n.is_multiple_of(25) {
            render_all(&b, &mut e, [4.0, 24.0][(n / 25) % 2], n.is_multiple_of(2), true);
        }
    });
}

#[test]
fn a_page_too_large_to_draw_is_an_error_before_anything_is_allocated() {
    let mut e = TextEngine::new();
    // the largest valid page at the highest valid resolution: 24000 × 24000 px
    let mut big = Book::default();
    big.settings.size = BookSize::Custom { w: 40.0, h: 40.0 };
    big.settings.resolution = 600;
    assert!(big.validate().is_ok());
    let r = render_page(&big, PageRef::Front, &Tiny, &mut e, &Options { dpi: 600.0, bleed: true, ..Options::default() });
    assert!(r.is_err(), "576 megapixels must be refused");
    assert!(lcc_book::export::export_jpegs(&big, &Tiny, &mut e, &mut |_, _| true).is_err());
    // a page size that was never validated, and dpi that is no number
    let mut wild = Book::default();
    wild.settings.size = BookSize::Custom { w: 1e30, h: 1e30 };
    assert!(render_page(&wild, PageRef::Front, &Tiny, &mut e, &Options { dpi: 72.0, ..Options::default() }).is_err());
    wild.settings.size = BookSize::Custom { w: f32::NAN, h: 5.0 };
    let _ = render_page(&wild, PageRef::Front, &Tiny, &mut e, &Options::default());
    for dpi in [0.0, -1.0, f32::NAN, f32::INFINITY, 1200.5] {
        let r = render_page(&Book::default(), PageRef::Front, &Tiny, &mut e, &Options { dpi, ..Options::default() });
        assert!(r.is_err(), "dpi {dpi} must be refused");
    }
}
