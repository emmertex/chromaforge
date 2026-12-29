//! Golden PDF test: the written PDF is parsed back with `lopdf` (valid xref, page count,
//! page/trim boxes, embedded image resolution, subset font with every drawn character mapped) and
//! rasterised with `hayro` (pure Rust, MIT/Apache-2.0, dev-only) against expectations in code —
//! no committed images.

use std::sync::Arc;

use lcc_book::{Book, BookSize, CellContent, CoverType};
use lcc_layout::render::PhotoSource;
use lcc_raster::Rgba8;
use lcc_text::TextEngine;
use lopdf::{Dictionary, Object};

/// Photos like the app's source: the long side asked for is honoured (up to a cap), each photo has a
/// title for token text, and the sizes asked for are recorded.
struct Halves {
    asked: std::cell::RefCell<Vec<usize>>,
}
impl Halves {
    fn new() -> Self {
        Halves { asked: Default::default() }
    }
}
impl PhotoSource for Halves {
    fn image(&self, _: &str, long_side: usize) -> Result<Rgba8, String> {
        self.asked.borrow_mut().push(long_side);
        let long = long_side.clamp(8, 400);
        let (w, h) = (long, long * 3 / 4);
        Ok(Rgba8::from_fn(w, h, |x, _| if x < w / 2 { [220, 20, 20, 255] } else { [20, 20, 220, 255] }))
    }
    fn info(&self, photo: &str) -> lcc_layout::tokens::PhotoInfo {
        lcc_layout::tokens::PhotoInfo { title: format!("Title of {photo}"), ..Default::default() }
    }
}

fn deref<'a>(doc: &'a lopdf::Document, o: &'a Object) -> &'a Object {
    match o {
        Object::Reference(id) => doc.get_object(*id).unwrap(),
        o => o,
    }
}

fn dict<'a>(doc: &'a lopdf::Document, o: &'a Object) -> &'a Dictionary {
    match deref(doc, o) {
        Object::Dictionary(d) => d,
        Object::Stream(s) => &s.dict,
        o => panic!("not a dictionary: {o:?}"),
    }
}

fn nums(doc: &lopdf::Document, o: &Object) -> Vec<f64> {
    match deref(doc, o) {
        Object::Array(a) => a.iter().map(|v| v.as_float().map(f64::from).or_else(|_| v.as_i64().map(|i| i as f64)).unwrap()).collect(),
        o => panic!("not an array: {o:?}"),
    }
}

fn book() -> Book {
    let mut b = Book { name: "Golden book".into(), ..Book::default() };
    b.settings.resolution = 72;
    b.settings.size = BookSize::SmallSquare;
    b.settings.cover = CoverType::Hardcover;
    lcc_book::auto::auto_layout(&mut b, &["a".into(), "b".into(), "c".into()], &lcc_book::auto::builtin_presets()[2]).unwrap();
    if let CellContent::Text { text, .. } = &mut b.front.cells[1].content {
        *text = "Summer Höhe Привет Ωμέγα".into();
    }
    // a caption on the first page, from the photo's title token
    if let Some(CellContent::Photo { text, .. }) =
        b.pages.first_mut().and_then(|p| p.cells.iter_mut().map(|c| &mut c.content).find(|c| matches!(c, CellContent::Photo { .. })))
    {
        *text = Some(lcc_book::PhotoText { text: "{Title}".into(), ..lcc_book::PhotoText::default() });
    }
    b
}

/// The characters a `ToUnicode` CMap maps glyphs back to: `bfchar` pairs and `bfrange` ranges.
fn mapped_chars(cmap: &str) -> std::collections::BTreeSet<char> {
    let hex = |t: &str| u32::from_str_radix(t.trim_matches(|c| c == '<' || c == '>'), 16).ok();
    let mut out = std::collections::BTreeSet::new();
    let mut mode = "";
    for line in cmap.lines().map(str::trim) {
        if line.ends_with("beginbfchar") {
            mode = "char";
        } else if line.ends_with("beginbfrange") {
            mode = "range";
        } else if line.starts_with("end") {
            mode = "";
        } else if mode == "char" {
            let t: Vec<&str> = line.split_whitespace().collect();
            if let [_, dst] = t[..] {
                out.extend(hex(dst).and_then(char::from_u32));
            }
        } else if mode == "range" {
            let t: Vec<&str> = line.split_whitespace().collect();
            if let [lo, hi, dst] = t[..]
                && let (Some(lo), Some(hi), Some(dst)) = (hex(lo), hex(hi), hex(dst))
            {
                out.extend((0..=hi.saturating_sub(lo).min(0xFFFF)).filter_map(|i| char::from_u32(dst + i)));
            }
        }
    }
    out
}

/// Structural checks of the PDF `b` exports: page count, boxes, one full-page JPEG at the book's
/// resolution tagged with the sRGB profile, and every character in `drawn` mapped by an embedded subset font.
fn check_pdf(b: &Book, photos: &Halves, drawn: &str) -> Vec<u8> {
    let mut e = TextEngine::new();
    let bytes = lcc_book::export::export_pdf(b, photos, &mut e, &mut |_, _| true).unwrap();
    let doc = lopdf::Document::load_mem(&bytes).expect("valid xref and trailer");
    // xref: every in-use object resolves; /Size covers the highest id.
    let size = doc.trailer.get(b"Size").unwrap().as_i64().unwrap() as u32;
    assert!(doc.objects.keys().all(|(id, _)| *id < size), "trailer /Size {size}");
    assert!(doc.reference_table.entries.len() >= doc.objects.len().saturating_sub(1), "xref covers the objects");

    let pages = doc.get_pages();
    let covers = if b.settings.cover == CoverType::None { 0 } else { 2 };
    assert_eq!(pages.len(), b.pages.len() + covers, "covers plus interior pages");
    let trim = b.trim();
    let bleed = f64::from(b.settings.bleed);
    let ppi = f64::from(b.settings.resolution);
    let (pw, ph) = (f64::from(trim.w) + 2.0 * bleed, f64::from(trim.h) + 2.0 * bleed);
    let srgb = lcc_codecs::icc::write_named(lcc_codecs::NamedSpace::Srgb);
    let mut mapped = std::collections::BTreeSet::new();
    for (_, id) in pages {
        let pd = doc.get_dictionary(id).unwrap();
        let near = |got: &[f64], want: [f64; 4]| got.len() == 4 && got.iter().zip(want).all(|(g, w)| (g - w).abs() < 0.01);
        let mb = nums(&doc, pd.get(b"MediaBox").unwrap());
        assert!(near(&mb, [0.0, 0.0, pw, ph]), "MediaBox {mb:?}");
        if bleed > 0.0 {
            let tb = nums(&doc, pd.get(b"TrimBox").unwrap());
            assert!(near(&tb, [bleed, bleed, pw - bleed, ph - bleed]), "TrimBox {tb:?}");
            let bb = nums(&doc, pd.get(b"BleedBox").unwrap());
            assert!(near(&bb, [0.0, 0.0, pw, ph]), "BleedBox {bb:?}: the bleed box is the whole page");
        } else {
            assert!(pd.get(b"TrimBox").is_err() && pd.get(b"BleedBox").is_err(), "no bleed, no boxes: the media box is the trim");
        }
        // one full-bleed JPEG at the book's resolution
        let res = dict(&doc, pd.get(b"Resources").unwrap());
        let xo = dict(&doc, res.get(b"XObject").unwrap());
        assert_eq!(xo.len(), 1);
        let (_, im) = xo.iter().next().unwrap();
        let im = dict(&doc, im);
        assert_eq!(im.get(b"Filter").unwrap().as_name().unwrap(), b"DCTDecode");
        let w = im.get(b"Width").unwrap().as_i64().unwrap() as f64;
        let h = im.get(b"Height").unwrap().as_i64().unwrap() as f64;
        assert!((w - pw * ppi / 72.0).abs() <= 1.0 && (h - ph * ppi / 72.0).abs() <= 1.0, "image {w}×{h} for a {pw}×{ph} pt page at {ppi} ppi");
        // colour space: ICCBased, three components, the sRGB profile as its stream
        let cs = match deref(&doc, im.get(b"ColorSpace").unwrap()) {
            Object::Array(a) => a.clone(),
            o => panic!("colour space is not an array: {o:?}"),
        };
        assert_eq!(cs[0].as_name().unwrap(), b"ICCBased", "{cs:?}");
        let Object::Stream(profile) = deref(&doc, &cs[1]) else { panic!("ICC profile is not a stream") };
        assert_eq!(profile.dict.get(b"N").unwrap().as_i64().unwrap(), 3);
        assert_eq!(profile.decompressed_content().unwrap_or_else(|_| profile.content.clone()), srgb, "the sRGB profile");
        if let Ok(fonts) = res.get(b"Font") {
            for (_, f) in dict(&doc, fonts).iter() {
                let f = dict(&doc, f);
                let base = f.get(b"BaseFont").unwrap().as_name().unwrap();
                assert_eq!(base.get(6), Some(&b'+'), "subset tag on {}", String::from_utf8_lossy(base));
                let cmap = match deref(&doc, f.get(b"ToUnicode").unwrap()) {
                    Object::Stream(s) => String::from_utf8_lossy(&s.decompressed_content().unwrap()).into_owned(),
                    o => panic!("{o:?}"),
                };
                mapped.extend(mapped_chars(&cmap));
                let desc = match deref(&doc, f.get(b"DescendantFonts").unwrap()) {
                    Object::Array(a) => dict(&doc, &a[0]).clone(),
                    o => panic!("{o:?}"),
                };
                let fd = dict(&doc, desc.get(b"FontDescriptor").unwrap());
                assert!(fd.get(b"FontFile2").is_ok() || fd.get(b"FontFile3").is_ok(), "font program embedded");
            }
        }
    }
    // every character drawn has a glyph mapped back to it (parsed from the CMaps, not a substring match)
    for ch in drawn.chars().filter(|c| !c.is_whitespace()) {
        assert!(mapped.contains(&ch), "{ch:?} is not mapped by any ToUnicode CMap; mapped: {mapped:?}");
    }
    bytes
}

#[test]
fn book_pdf_is_structurally_valid_with_embedded_fonts_and_images() {
    let b = book();
    let photos = Halves::new();
    let bytes = check_pdf(&b, &photos, "SumerHöhПриветΩμέγαTitleof");
    assert!((f64::from(b.trim().w) - 504.0).abs() < 0.01, "7 in square");

    // raster: an interior page shows the photos' red and blue halves in about equal parts
    let pdf = hayro::hayro_syntax::Pdf::new(Arc::new(bytes)).unwrap();
    let rendered = hayro::render_pdf(&pdf, 0.5, hayro::hayro_interpret::InterpreterSettings::default(), Some(1..=1)).unwrap();
    let p = &rendered[0];
    let px = p.data_as_u8_slice();
    let (mut red, mut blue) = (0usize, 0usize);
    for c in px.as_chunks::<4>().0 {
        if c[0] > 160 && c[2] < 80 {
            red += 1;
        } else if c[2] > 160 && c[0] < 80 {
            blue += 1;
        }
    }
    let total = usize::from(p.width()) * usize::from(p.height());
    assert!(red > total / 20 && blue > total / 20, "red {red}, blue {blue} of {total}");
    assert!(red.abs_diff(blue) < (red + blue) / 4, "halves balanced: red {red}, blue {blue}");
}

#[test]
fn a_custom_size_book_without_cover_or_bleed_at_a_higher_resolution() {
    let mut b = book();
    b.settings.size = BookSize::Custom { w: 5.0, h: 7.0 };
    b.settings.cover = CoverType::None;
    b.settings.bleed = 0.0;
    b.settings.resolution = 144;
    let photos = Halves::new();
    check_pdf(&b, &photos, "Titleof");
    assert!(photos.asked.borrow().iter().any(|&l| l > 0), "the export asked the photo source for images");
}

#[test]
fn a_softcover_book_with_a_small_bleed_at_the_default_resolution() {
    let mut b = book();
    b.settings.size = BookSize::Custom { w: 4.0, h: 4.0 };
    b.settings.cover = CoverType::Softcover;
    b.settings.bleed = 4.5;
    b.settings.resolution = 240;
    let photos = Halves::new();
    // (the cover's second line does not fit a 4 in cover's title box, so only the first is checked)
    check_pdf(&b, &photos, "SumerHöhTitleof");
}

#[test]
fn photos_are_requested_at_the_resolution_the_book_prints_at() {
    let longest = |ppi: u32| {
        let mut b = book();
        b.settings.resolution = ppi;
        let photos = Halves::new();
        let mut e = TextEngine::new();
        lcc_book::export::export_pdf(&b, &photos, &mut e, &mut |_, _| true).unwrap();
        let asked = photos.asked.borrow().iter().copied().max();
        asked.unwrap_or(0)
    };
    let (low, high) = (longest(72), longest(240));
    assert!(low > 0 && high > low, "{low} px at 72 ppi, {high} px at 240 ppi");
}
