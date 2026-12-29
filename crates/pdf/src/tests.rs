//! Golden structural tests: documents are written, parsed back with `lopdf`, and their objects
//! checked; embedded font subsets are parsed with `skrifa` and compared with the source fonts.

use std::sync::Arc;

use lopdf::{Dictionary, Object};
use skrifa::raw::TableProvider;
use skrifa::{GlyphId, MetadataProvider};

use super::*;

fn parse(bytes: &[u8]) -> lopdf::Document {
    lopdf::Document::load_mem(bytes).unwrap()
}

fn deref<'a>(doc: &'a lopdf::Document, o: &'a Object) -> &'a Object {
    match o {
        Object::Reference(r) => doc.get_object(*r).unwrap(),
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

fn stream<'a>(doc: &'a lopdf::Document, o: &'a Object) -> &'a lopdf::Stream {
    match deref(doc, o) {
        Object::Stream(s) => s,
        o => panic!("not a stream: {o:?}"),
    }
}

fn nums(doc: &lopdf::Document, o: &Object) -> Vec<f64> {
    match deref(doc, o) {
        Object::Array(a) => a
            .iter()
            .map(|v| match v {
                Object::Integer(i) => *i as f64,
                Object::Real(r) => f64::from(*r),
                o => panic!("not a number: {o:?}"),
            })
            .collect(),
        o => panic!("not an array: {o:?}"),
    }
}

fn name(o: &Object) -> &[u8] {
    match o {
        Object::Name(n) => n,
        o => panic!("not a name: {o:?}"),
    }
}

fn text(o: &Object) -> String {
    match o {
        Object::String(s, _) => {
            if s.starts_with(&[0xFE, 0xFF]) {
                let u: Vec<u16> = s[2..].as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
                String::from_utf16_lossy(&u)
            } else {
                String::from_utf8_lossy(s).into_owned()
            }
        }
        o => panic!("not a string: {o:?}"),
    }
}

fn close(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01)
}

/// A minimal JPEG header (SOI, optional Adobe APP14, SOF0, EOI): enough for passthrough.
fn fake_jpeg(w: u16, h: u16, n: u8, adobe: bool) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8];
    if adobe {
        v.extend([0xFF, 0xEE, 0x00, 0x0E]);
        v.extend(b"Adobe");
        v.extend([0, 100, 0, 0, 0, 0, 2]);
    }
    v.extend([0xFF, 0xC0, 0x00, 8 + 3 * n, 8]);
    v.extend(h.to_be_bytes());
    v.extend(w.to_be_bytes());
    v.push(n);
    for c in 0..n {
        v.extend([c + 1, 0x11, 0]);
    }
    v.extend([0xFF, 0xD9]);
    v
}

/// Not a real colour profile: the writer passes ICC bytes through untouched.
fn fake_icc(tag: &[u8; 4]) -> Arc<Vec<u8>> {
    let mut v = vec![0u8; 132];
    v[12..16].copy_from_slice(tag);
    v[36..40].copy_from_slice(b"acsp");
    Arc::new(v)
}

fn laid_out(e: &mut lcc_text::TextEngine, s: &str, size: f32) -> lcc_text::TextLayout {
    e.layout(&lcc_text::TextBlock::plain(s, "Inter", size), 72.0)
}

fn content(doc: &lopdf::Document, page: lopdf::ObjectId) -> String {
    String::from_utf8_lossy(&doc.get_page_content(page)).into_owned()
}

#[test]
fn multi_page_document_round_trips() {
    let mut d = Document::new();
    d.metadata = Metadata {
        title: Some("Contact sheet — été".into()),
        author: Some("A. Photographer".into()),
        subject: Some("Test".into()),
        keywords: vec!["one".into(), "two & three".into()],
        creator: Some("the app".into()),
        producer: Some("lcc-pdf".into()),
        created: Some(DateTime { year: 2026, month: 10, day: 10, hour: 9, minute: 30, second: 0 }),
        modified: None,
    };
    let srgb = fake_icc(b"mntr");
    d.output_intent = Some(OutputIntent {
        subtype: "GTS_PDFX".into(),
        identifier: "FOGRA39".into(),
        info: Some("Coated FOGRA39".into()),
        profile: fake_icc(b"prtr"),
        components: 4,
    });
    let jpeg = d.add_image(Image::jpeg(fake_jpeg(64, 48, 3, false), ColorSpace::Icc { profile: srgb.clone(), components: 3 })).unwrap();
    let cmyk = d.add_image(Image::jpeg(fake_jpeg(8, 8, 4, true), ColorSpace::Cmyk)).unwrap();
    let mut rgba = Image::samples8(2, 2, ColorSpace::Icc { profile: srgb.clone(), components: 3 }, (0..12).collect());
    rgba.alpha = Some(vec![0, 85, 170, 255]);
    let flate8 = d.add_image(rgba).unwrap();
    let flate16 = d.add_image(Image::samples16(3, 1, ColorSpace::Gray, &[0, 0x8000, 0xFFFF])).unwrap();

    let mut e = lcc_text::TextEngine::new();
    for i in 0..3 {
        let mut p = Page::new(612.0, 792.0);
        p.bleed = Some(Rect::new(9.0, 9.0, 594.0, 774.0));
        p.trim = Some(Rect::new(18.0, 18.0, 576.0, 756.0));
        p.art = Some(Rect::new(36.0, 36.0, 540.0, 720.0));
        p.image(jpeg, Rect::new(36.0, 36.0, 320.0, 240.0));
        p.image(flate8, Rect::new(400.0, 36.0, 100.0, 100.0));
        if i == 1 {
            p.image(cmyk, Rect::new(36.0, 300.0, 50.0, 50.0));
            p.image(flate16, Rect::new(36.0, 400.0, 90.0, 30.0));
        }
        p.stroke(
            Path::rect(Rect::new(36.0, 36.0, 320.0, 240.0)),
            Stroke { paint: Paint::Rgb(0.5, 0.5, 0.5), width: 0.5, dash: Some((vec![3.0, 2.0], 0.0)) },
        );
        p.crop_marks(Rect::new(18.0, 18.0, 576.0, 756.0), 6.0, 12.0, 0.25);
        p.registration_mark(306.0, 9.0, 12.0, 0.25);
        let s = format!("Page {} — Hello, Wörld", i + 1);
        p.text(&laid_out(&mut e, &s, 24.0), &s, (36.0, 700.0), 1.0);
        d.push_page(p).unwrap();
    }
    let bytes = d.to_bytes().unwrap();
    assert!(bytes.starts_with(b"%PDF-1.7"));
    let doc = parse(&bytes);
    let pages = doc.get_pages();
    assert_eq!(pages.len(), 3);

    // Boxes are flipped to PDF's bottom-left origin.
    let p1 = *pages.get(&1).unwrap();
    let pd = doc.get_dictionary(p1).unwrap();
    assert!(close(&nums(&doc, pd.get(b"MediaBox").unwrap()), &[0.0, 0.0, 612.0, 792.0]));
    assert!(close(&nums(&doc, pd.get(b"BleedBox").unwrap()), &[9.0, 9.0, 603.0, 783.0]));
    assert!(close(&nums(&doc, pd.get(b"TrimBox").unwrap()), &[18.0, 18.0, 594.0, 774.0]));
    assert!(close(&nums(&doc, pd.get(b"ArtBox").unwrap()), &[36.0, 36.0, 576.0, 756.0]));

    // Images: JPEG passthrough with its ICC space, Flate 8-bit with soft mask, 16-bit gray.
    let res = dict(&doc, pd.get(b"Resources").unwrap());
    let xo = dict(&doc, res.get(b"XObject").unwrap());
    let im0 = stream(&doc, xo.get(b"Im0").unwrap());
    assert_eq!(name(im0.dict.get(b"Filter").unwrap()), b"DCTDecode");
    assert_eq!(im0.content, fake_jpeg(64, 48, 3, false), "JPEG bytes pass through unchanged");
    assert_eq!(im0.dict.get(b"Width").unwrap().as_i64().unwrap(), 64);
    let cs = match deref(&doc, im0.dict.get(b"ColorSpace").unwrap()) {
        Object::Array(a) => a.clone(),
        o => panic!("{o:?}"),
    };
    assert_eq!(name(&cs[0]), b"ICCBased");
    let icc = stream(&doc, &cs[1]);
    assert_eq!(icc.dict.get(b"N").unwrap().as_i64().unwrap(), 3);
    assert_eq!(icc.decompressed_content().unwrap(), *srgb);
    let im2 = stream(&doc, xo.get(b"Im2").unwrap());
    assert_eq!(name(im2.dict.get(b"Filter").unwrap()), b"FlateDecode");
    assert_eq!(im2.decompressed_content().unwrap(), (0..12).collect::<Vec<u8>>());
    // Same ICC profile written once.
    let cs2 = match deref(&doc, im2.dict.get(b"ColorSpace").unwrap()) {
        Object::Array(a) => a.clone(),
        o => panic!("{o:?}"),
    };
    assert_eq!(cs2[1], cs[1]);
    let mask = stream(&doc, im2.dict.get(b"SMask").unwrap());
    assert_eq!(mask.decompressed_content().unwrap(), vec![0, 85, 170, 255]);
    assert_eq!(name(mask.dict.get(b"ColorSpace").unwrap()), b"DeviceGray");
    let p2 = doc.get_dictionary(*pages.get(&2).unwrap()).unwrap();
    let xo2 = dict(&doc, dict(&doc, p2.get(b"Resources").unwrap()).get(b"XObject").unwrap());
    let im1 = stream(&doc, xo2.get(b"Im1").unwrap());
    assert!(close(&nums(&doc, im1.dict.get(b"Decode").unwrap()), &[1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0]), "Adobe CMYK JPEGs are inverted");
    let im3 = stream(&doc, xo2.get(b"Im3").unwrap());
    assert_eq!(im3.dict.get(b"BitsPerComponent").unwrap().as_i64().unwrap(), 16);
    assert_eq!(im3.decompressed_content().unwrap(), vec![0, 0, 0x80, 0, 0xFF, 0xFF]);

    // Content: images placed (y flipped), dashed stroke, registration-colour marks, text.
    let c = content(&doc, p1);
    assert!(c.contains("320 0 0 240 36 516 cm"), "{c}");
    assert!(c.contains("/Im0 Do"));
    assert!(c.contains("[3 2] 0 d"));
    assert!(c.contains("1 1 1 1 K"), "registration colour");
    assert!(c.contains("Tf") && c.contains("Tj"));

    // Fonts: one subset Type0 font with an embedded TrueType program and ToUnicode.
    let fonts = dict(&doc, res.get(b"Font").unwrap());
    assert_eq!(fonts.len(), 1);
    let f0 = dict(&doc, fonts.get(b"F0").unwrap());
    assert_eq!(name(f0.get(b"Subtype").unwrap()), b"Type0");
    assert_eq!(name(f0.get(b"Encoding").unwrap()), b"Identity-H");
    let base = name(f0.get(b"BaseFont").unwrap());
    assert!(base.len() > 7 && base[6] == b'+' && base[..6].iter().all(u8::is_ascii_uppercase), "{}", String::from_utf8_lossy(base));
    let cmap = String::from_utf8_lossy(&stream(&doc, f0.get(b"ToUnicode").unwrap()).decompressed_content().unwrap()).into_owned();
    assert!(cmap.contains("beginbfchar") || cmap.contains("beginbfrange"), "{cmap}");
    let desc = match deref(&doc, f0.get(b"DescendantFonts").unwrap()) {
        Object::Array(a) => dict(&doc, &a[0]).clone(),
        o => panic!("{o:?}"),
    };
    assert_eq!(name(desc.get(b"Subtype").unwrap()), b"CIDFontType2");
    let fd = dict(&doc, desc.get(b"FontDescriptor").unwrap());
    let file = stream(&doc, fd.get(b"FontFile2").unwrap()).decompressed_content().unwrap();
    assert!(file.len() < lcc_text::fonts::INTER_REGULAR.len() / 4, "subset: {} bytes", file.len());

    // Output intent and metadata.
    let cat = doc.catalog().unwrap();
    let intents = match deref(&doc, cat.get(b"OutputIntents").unwrap()) {
        Object::Array(a) => a.clone(),
        o => panic!("{o:?}"),
    };
    let oi = dict(&doc, &intents[0]);
    assert_eq!(name(oi.get(b"S").unwrap()), b"GTS_PDFX");
    assert_eq!(text(oi.get(b"OutputConditionIdentifier").unwrap()), "FOGRA39");
    let dest = stream(&doc, oi.get(b"DestOutputProfile").unwrap());
    assert_eq!(dest.dict.get(b"N").unwrap().as_i64().unwrap(), 4);
    let xmp = String::from_utf8_lossy(&stream(&doc, cat.get(b"Metadata").unwrap()).content).into_owned();
    assert!(xmp.contains("Contact sheet — été") && xmp.contains("two &amp; three") && xmp.contains("2026-10-10T09:30:00Z"), "{xmp}");
    let info = dict(&doc, doc.trailer.get(b"Info").unwrap());
    assert_eq!(text(info.get(b"Title").unwrap()), "Contact sheet — été");
    assert_eq!(text(info.get(b"Producer").unwrap()), "lcc-pdf");
    assert!(text(info.get(b"CreationDate").unwrap()).starts_with("D:20261010093000"));

    if let Some(dir) = std::env::var_os("LCC_PDF_DUMP") {
        std::fs::write(std::path::Path::new(&dir).join("pages.pdf"), &bytes).unwrap();
    }
    // Deterministic output.
    assert_eq!(d.to_bytes().unwrap(), bytes);
}

/// The ToUnicode map of the first font of a one-page document, as (CID, text) pairs.
fn to_unicode_of(bytes: &[u8]) -> Vec<(u16, String)> {
    let doc = parse(bytes);
    let page = *doc.get_pages().get(&1).unwrap();
    let res = dict(&doc, doc.get_dictionary(page).unwrap().get(b"Resources").unwrap());
    let f0 = dict(&doc, dict(&doc, res.get(b"Font").unwrap()).get(b"F0").unwrap());
    let cmap = String::from_utf8_lossy(&stream(&doc, f0.get(b"ToUnicode").unwrap()).decompressed_content().unwrap()).into_owned();
    let mut pairs = Vec::new();
    let mut in_chars = false;
    for line in cmap.lines() {
        if line.contains("beginbfchar") || line.contains("endbfchar") {
            in_chars = line.contains("begin");
            continue;
        }
        let parts: Vec<&str> = line.split(['<', '>']).filter(|t| !t.trim().is_empty()).collect();
        if in_chars
            && let [cid, uni] = parts[..]
            && cid.len() == 4
            && let Ok(cid) = u16::from_str_radix(cid, 16)
        {
            let units: Vec<u16> = (0..uni.len() / 4).filter_map(|i| u16::from_str_radix(uni.get(i * 4..i * 4 + 4)?, 16).ok()).collect();
            pairs.push((cid, String::from_utf16_lossy(&units)));
        }
    }
    pairs
}

/// Copying text out of a PDF gives the letters that were set: a glyph no character of the font's map names (a
/// ligature, a contextual form) is the letters the layout's cluster says it replaced.
#[test]
fn to_unicode_names_the_letters_a_ligature_replaced() {
    let mut e = lcc_text::TextEngine::new();
    let mut l = laid_out(&mut e, "fi", 30.0);
    assert_eq!(l.glyphs.len(), 2);
    // a glyph of the font that its character map does not reach, standing for both letters as one cluster
    let font = skrifa::FontRef::new(lcc_text::fonts::INTER_REGULAR).unwrap();
    let reached: std::collections::BTreeSet<u32> = font.charmap().mappings().map(|(_, g)| g.to_u32()).collect();
    let odd = (1..u32::from(font.maxp().unwrap().num_glyphs()))
        .find(|g| !reached.contains(g) && font.outline_glyphs().get(GlyphId::new(*g)).is_some())
        .expect("a glyph outside the character map");
    let (x, advance) = (l.glyphs[0].x, l.clusters.iter().map(|c| c.advance).sum());
    l.glyphs.truncate(1);
    l.glyphs[0].id = odd;
    l.clusters = vec![lcc_text::ClusterInfo { range: 0..2, x, advance, line: 0, rtl: false }];
    let mut d = Document::new();
    let mut p = Page::new(595.0, 842.0);
    p.text(&l, "fi", (40.0, 100.0), 1.0);
    d.push_page(p).unwrap();
    let pairs = to_unicode_of(&d.to_bytes().unwrap());
    assert!(pairs.iter().any(|p| p.1 == "fi"), "the ligature glyph has no text: {pairs:?}");
    // and a layout that says nothing of its clusters falls back to the font's own map
    let mut bare = laid_out(&mut e, "fi", 30.0);
    bare.clusters.clear();
    let mut d = Document::new();
    let mut p = Page::new(595.0, 842.0);
    p.text(&bare, "fi", (40.0, 100.0), 1.0);
    d.push_page(p).unwrap();
    let pairs = to_unicode_of(&d.to_bytes().unwrap());
    assert!(pairs.iter().any(|p| p.1 == "f") && pairs.iter().any(|p| p.1 == "i"), "{pairs:?}");
}

/// Every glyph of an ordinary layout is given its own letter from the clusters, over several lines and with kerning.
#[test]
fn glyph_texts_follow_the_letters_over_lines_and_kerning() {
    let mut e = lcc_text::TextEngine::new();
    for (s, width) in [("The quick brown fox jumps over the lazy dog", 150.0), ("AVATAR To Wa Yo", 1000.0), ("ÀÉÎõü crème brûlée", 130.0)] {
        let mut block = lcc_text::TextBlock::plain(s, "Inter", 20.0);
        block.shape = lcc_text::TextShape::Box { x: 0.0, y: 0.0, width, height: 400.0 };
        let l = e.layout(&block, 72.0);
        assert!(l.lines.len() > 1 || width > 500.0, "the premise: {s:?} wraps");
        let said: String = glyph_texts(&l, s).into_iter().flatten().collect();
        let letters: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        assert_eq!(said, letters, "{s:?}");
    }
}

/// The subset program keeps exactly the glyphs drawn (plus .notdef), each with the outline of
/// the source glyph, and ToUnicode maps them back to the text.
#[test]
fn font_subsetting_round_trip() {
    let mut e = lcc_text::TextEngine::new();
    let s = "Subset fidelity: ÀÉÎõü 0123 ffi";
    let l = laid_out(&mut e, s, 30.0);
    let mut d = Document::new();
    let mut p = Page::new(595.0, 842.0);
    p.text(&l, s, (40.0, 100.0), 1.0);
    d.push_page(p).unwrap();
    let doc = parse(&d.to_bytes().unwrap());
    let page = *doc.get_pages().get(&1).unwrap();
    let res = dict(&doc, doc.get_dictionary(page).unwrap().get(b"Resources").unwrap());
    let f0 = dict(&doc, dict(&doc, res.get(b"Font").unwrap()).get(b"F0").unwrap());
    let desc = match deref(&doc, f0.get(b"DescendantFonts").unwrap()) {
        Object::Array(a) => dict(&doc, &a[0]).clone(),
        o => panic!("{o:?}"),
    };
    let fd = dict(&doc, desc.get(b"FontDescriptor").unwrap());
    let program = stream(&doc, fd.get(b"FontFile2").unwrap()).decompressed_content().unwrap();
    let sub = skrifa::FontRef::new(&program).unwrap();
    let orig = skrifa::FontRef::new(lcc_text::fonts::INTER_REGULAR).unwrap();
    let used: std::collections::BTreeSet<u32> = l.glyphs.iter().map(|g| g.id).collect();
    // The glyphs drawn, .notdef, and the components of composite (accented) glyphs.
    let n = sub.maxp().map(|m| u32::from(m.num_glyphs())).unwrap();
    let all = orig.maxp().map(|m| u32::from(m.num_glyphs())).unwrap();
    assert!(n > used.len() as u32 && n < 2 * (used.len() as u32 + 1) && n < all / 20, "{n} of {all} glyphs for {} used", used.len());

    // ToUnicode: CID -> char; the subset glyph for that CID has the source glyph's outline.
    let cmap = String::from_utf8_lossy(&stream(&doc, f0.get(b"ToUnicode").unwrap()).decompressed_content().unwrap()).into_owned();
    let mut pairs = Vec::new();
    let mut in_chars = false;
    for line in cmap.lines() {
        if line.contains("beginbfchar") || line.contains("endbfchar") {
            in_chars = line.contains("begin");
            continue;
        }
        let parts: Vec<&str> = line.split(['<', '>']).filter(|t| !t.trim().is_empty()).collect();
        if in_chars
            && let [cid, uni] = parts[..]
            && cid.len() == 4
            && let (Ok(cid), Ok(u)) = (u16::from_str_radix(cid, 16), u32::from_str_radix(uni, 16))
            && let Some(ch) = char::from_u32(u)
        {
            pairs.push((cid, ch));
        }
    }
    assert!(pairs.len() >= 15, "{cmap}");
    for ch in "SubsetÀÉÎõü0123".chars() {
        assert!(pairs.iter().any(|p| p.1 == ch), "{ch} missing from ToUnicode");
    }
    let bounds = |f: &skrifa::FontRef, g: u32| {
        let o = f.outline_glyphs().get(GlyphId::new(g)).unwrap();
        let mut pen = Bounds::default();
        o.draw(skrifa::outline::DrawSettings::unhinted(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default()), &mut pen)
            .unwrap();
        pen.0
    };
    for (cid, ch) in &pairs {
        let src = orig.charmap().map(*ch).unwrap().to_u32();
        assert_eq!(bounds(&sub, u32::from(*cid)), bounds(&orig, src), "{ch}");
    }
    // Widths are written per CID in 1/1000 em.
    let w = match deref(&doc, desc.get(b"W").unwrap()) {
        Object::Array(a) => a.len(),
        _ => 0,
    };
    assert!(w >= 2, "W array");
}

#[derive(Default)]
struct Bounds([i32; 4]);

impl skrifa::outline::OutlinePen for Bounds {
    fn move_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    fn quad_to(&mut self, _: f32, _: f32, x: f32, y: f32) {
        self.add(x, y);
    }
    fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, x: f32, y: f32) {
        self.add(x, y);
    }
    fn close(&mut self) {}
}

impl Bounds {
    fn add(&mut self, x: f32, y: f32) {
        let (x, y) = (x.round() as i32, y.round() as i32);
        self.0 = [self.0[0].min(x), self.0[1].min(y), self.0[2].max(x), self.0[3].max(y)];
    }
}

/// With craft-fonts (`CRAFT_FONTS_DIR`): a multi-page document with images and shaped CJK
/// text, horizontal and vertical, Japanese (TrueType) and Chinese (CFF) faces.
#[test]
fn cjk_multi_page_document_with_craft_fonts() {
    if lcc_text::craft_fonts::install_from_env() == 0 {
        lcc_testkit::skip!(Fonts, "CRAFT_FONTS_DIR is not set to a craft-fonts checkout");
        return;
    }
    let installed = lcc_text::craft_fonts::installed();
    let mut e = lcc_text::TextEngine::new();
    let mut d = Document::new();
    let img = d.add_image(Image::samples8(4, 4, ColorSpace::Rgb, vec![200; 48])).unwrap();
    let mut families = Vec::new();
    for (i, (fam, sample)) in
        [("BIZ UDPGothic", "日本語の縦書き、カタカナ。"), ("Shippori Mincho", "明朝体のテキスト"), ("Noto Sans CJK SC", "简体中文排版测试")]
            .iter()
            .enumerate()
    {
        if !installed.iter().any(|f| f.family == *fam) {
            continue;
        }
        families.push(*fam);
        let mut p = Page::new(420.0, 595.0);
        p.image(img, Rect::new(20.0, 20.0, 100.0, 100.0));
        let mut b = lcc_text::TextBlock::plain(*sample, *fam, 18.0);
        let l = e.layout(&b, 72.0);
        assert!(l.glyphs.iter().all(|g| g.id != 0), "{fam}: no .notdef");
        p.text(&l, sample, (20.0, 200.0), 1.0);
        b.orientation = lcc_text::Orientation::Vertical;
        let v = e.layout(&b, 72.0);
        p.text(&v, sample, (380.0, 40.0), 1.0);
        d.push_page(p).unwrap();
        assert_eq!(d.page_count(), families.len(), "page {i}");
    }
    assert!(!families.is_empty());
    let bytes = d.to_bytes().unwrap();
    let doc = parse(&bytes);
    assert_eq!(doc.get_pages().len(), families.len());
    let mut subtypes = Vec::new();
    for (_, page) in doc.get_pages() {
        let res = dict(&doc, doc.get_dictionary(page).unwrap().get(b"Resources").unwrap());
        for (_, f) in dict(&doc, res.get(b"Font").unwrap()).iter() {
            let f = dict(&doc, f);
            let desc = match deref(&doc, f.get(b"DescendantFonts").unwrap()) {
                Object::Array(a) => dict(&doc, &a[0]).clone(),
                o => panic!("{o:?}"),
            };
            let st = name(desc.get(b"Subtype").unwrap()).to_vec();
            let fd = dict(&doc, desc.get(b"FontDescriptor").unwrap());
            let file = fd.get(b"FontFile2").or_else(|_| fd.get(b"FontFile3")).unwrap();
            let program = stream(&doc, file).decompressed_content().unwrap();
            assert!(program.len() < 400_000, "CJK fonts are subset: {} bytes", program.len());
            assert!(skrifa::FontRef::new(&program).is_ok());
            if st == b"CIDFontType0" {
                assert_eq!(name(stream(&doc, file).dict.get(b"Subtype").unwrap()), b"OpenType");
            }
            subtypes.push(st);
        }
    }
    assert!(!subtypes.is_empty());
    if families.contains(&"Noto Sans CJK SC") {
        assert!(subtypes.iter().any(|s| s == b"CIDFontType0"), "CFF font embedded as CIDFontType0");
    }
    // Whole document stays small (multi-megabyte CJK fonts subset to a few glyphs).
    assert!(bytes.len() < 1_000_000, "{} bytes", bytes.len());
    if let Some(dir) = std::env::var_os("LCC_PDF_DUMP") {
        std::fs::write(std::path::Path::new(&dir).join("cjk.pdf"), &bytes).unwrap();
    }
}

#[test]
fn hostile_input_is_an_error_not_a_panic() {
    let mut d = Document::new();
    for (w, h) in [(0.0, 100.0), (f64::NAN, 100.0), (100.0, f64::INFINITY), (20_000.0, 100.0), (-5.0, -5.0)] {
        assert!(matches!(d.push_page(Page::new(w, h)), Err(PdfError::Page(_))));
    }
    let mut p = Page::new(100.0, 100.0);
    p.trim = Some(Rect::new(0.0, 0.0, f64::NAN, 1.0));
    assert!(d.push_page(p).is_err());
    let mut other = Document::new();
    let id = other.add_image(Image::samples8(1, 1, ColorSpace::Gray, vec![0])).unwrap();
    let mut p = Page::new(100.0, 100.0);
    p.image(id, Rect::new(0.0, 0.0, 10.0, 10.0));
    assert_eq!(d.push_page(p), Err(PdfError::UnknownImage(0)));
    assert!(d.add_image(Image::jpeg(b"not a jpeg".to_vec(), ColorSpace::Rgb)).is_err());
    // Non-finite geometry is dropped or clamped, never written as NaN.
    let mut p = Page::new(100.0, 100.0);
    p.fill(Path::new().move_to(f64::NAN, 1.0).line_to(f64::INFINITY, 2.0).close(), Paint::Rgb(f32::NAN, 2.0, -1.0));
    p.stroke(Path::line((0.0, 0.0), (1e300, 5.0)), Stroke { paint: Paint::BLACK, width: f64::NAN, dash: Some((vec![f64::NAN], f64::INFINITY)) });
    p.restore();
    p.restore();
    let mut e = lcc_text::TextEngine::new();
    let l = laid_out(&mut e, "x", 12.0);
    p.text(&l, "x", (f64::NAN, 0.0), 1.0);
    p.text(&l, "x", (0.0, 0.0), -1.0);
    d.push_page(p).unwrap();
    let bytes = d.to_bytes().unwrap();
    let doc = parse(&bytes);
    let c = content(&doc, *doc.get_pages().get(&1).unwrap());
    assert!(!c.to_lowercase().contains("nan") && !c.contains("inf"), "{c}");
    // Empty documents are still valid PDF.
    assert_eq!(parse(&Document::new().to_bytes().unwrap()).get_pages().len(), 0);
}

/// P6.2 regression: an ICC colour space with a component count other than 1, 3 or 4 (a damaged
/// profile, a caller bug) made the PDF writer panic; it is an error now.
#[test]
fn icc_with_bad_component_count_is_an_error() {
    let icc = |components| ColorSpace::Icc { profile: Arc::new(vec![0; 16]), components };
    for n in [0u8, 2, 5, 9, 255] {
        let mut d = Document::new();
        assert!(matches!(d.add_image(Image::samples8(1, 1, icc(n), vec![0; usize::from(n)])), Err(PdfError::Image(_))), "{n}");
        d.output_intent =
            Some(OutputIntent { subtype: "GTS_PDFX".into(), identifier: "x".into(), info: None, profile: Arc::new(vec![0; 16]), components: n });
        assert!(d.to_bytes().is_err(), "{n}");
    }
}

#[test]
fn faces_that_cannot_be_embedded_are_drawn_as_outlines() {
    // A variable instance (non-default coordinates) is drawn as paths, no font resource.
    let mut e = lcc_text::TextEngine::new();
    let mut l = laid_out(&mut e, "Ab", 20.0);
    for f in &mut l.faces {
        f.coords = vec![1];
    }
    let mut d = Document::new();
    let mut p = Page::new(200.0, 100.0);
    p.text(&l, "Ab", (10.0, 50.0), 1.0);
    d.push_page(p).unwrap();
    let doc = parse(&d.to_bytes().unwrap());
    let page = *doc.get_pages().get(&1).unwrap();
    let c = content(&doc, page);
    assert!(!c.contains("Tj") && c.contains(" c\n") && c.contains("f\n"), "{c}");
    let res = dict(&doc, doc.get_dictionary(page).unwrap().get(b"Resources").unwrap());
    assert!(res.get(b"Font").map(|f| dict(&doc, f).is_empty()).unwrap_or(true));
}

#[test]
fn text_opacity_is_written_as_ext_g_state() {
    let mut e = lcc_text::TextEngine::new();
    let mut l = laid_out(&mut e, "Half", 30.0);
    for s in &mut l.styles {
        s.color.alpha = 0.5;
    }
    let mut d = Document::new();
    let img = d.add_image(Image::samples8(1, 1, ColorSpace::Rgb, vec![0, 0, 0])).unwrap();
    let mut p = Page::new(200.0, 100.0);
    p.text(&l, "Half", (10.0, 50.0), 1.0);
    p.image(img, Rect::new(0.0, 0.0, 10.0, 10.0));
    d.push_page(p).unwrap();
    let doc = parse(&d.to_bytes().unwrap());
    let page = *doc.get_pages().get(&1).unwrap();
    let c = content(&doc, page);
    let (half, opaque) = (c.find("/GA128 gs").unwrap(), c.find("/GA255 gs").unwrap());
    assert!(half < opaque, "{c}");
    let res = dict(&doc, doc.get_dictionary(page).unwrap().get(b"Resources").unwrap());
    let gs = dict(&doc, res.get(b"ExtGState").unwrap());
    let g = dict(&doc, gs.get(b"GA128").unwrap());
    assert!((g.get(b"ca").unwrap().as_float().unwrap() - 128.0 / 255.0).abs() < 1e-3);

    // Opaque text adds no graphics states.
    let l = laid_out(&mut e, "Full", 30.0);
    let mut d = Document::new();
    let mut p = Page::new(200.0, 100.0);
    p.text(&l, "Full", (10.0, 50.0), 1.0);
    d.push_page(p).unwrap();
    let doc = parse(&d.to_bytes().unwrap());
    let page = *doc.get_pages().get(&1).unwrap();
    assert!(!content(&doc, page).contains(" gs"));
}

// ---- a font made here: CFF outlines, known metrics ----

/// What the made font says in the tables the descriptor is read from.
#[derive(Clone, Copy)]
struct Made {
    italic: i16,
    fixed: bool,
    /// An OS/2 table with this `fsType` and family class; `None` = no OS/2 table.
    os2: Option<(u16, u8)>,
    /// The table tag of the outlines.
    outlines: &'static [u8; 4],
}

impl Default for Made {
    fn default() -> Self {
        Made { italic: 0, fixed: false, os2: None, outlines: b"CFF " }
    }
}

fn be16(v: &mut Vec<u8>, n: &[i32]) {
    n.iter().for_each(|&n| v.extend((n as u16).to_be_bytes()));
}

fn be32(v: &mut Vec<u8>, n: &[u32]) {
    n.iter().for_each(|n| v.extend(n.to_be_bytes()));
}

/// A CFF INDEX with one-byte offsets.
fn cff_index(items: &[&[u8]]) -> Vec<u8> {
    let mut v = Vec::new();
    be16(&mut v, &[items.len() as i32]);
    if items.is_empty() {
        return v;
    }
    v.push(1);
    let mut at = 1u8;
    v.push(at);
    for i in items {
        at += i.len() as u8;
        v.push(at);
    }
    items.iter().for_each(|i| v.extend_from_slice(i));
    v
}

fn cff_table() -> Vec<u8> {
    // .notdef, then two triangles
    let notdef: &[u8] = &[14];
    let one: &[u8] = &[239, 239, 21, 247, 92, 139, 5, 139, 247, 92, 5, 14];
    let two: &[u8] = &[239, 239, 21, 239, 139, 5, 139, 239, 5, 14];
    let strings = cff_index(&[notdef, one, two]);
    // defaultWidthX 0
    let private: &[u8] = &[139, 20];
    let head = [1u8, 0, 4, 1];
    let names = cff_index(&[b"T"]);
    let dict = |charstrings: u32, private_at: u32| {
        let mut d = vec![29];
        d.extend(charstrings.to_be_bytes());
        d.push(17);
        d.push(29);
        d.extend((private.len() as u32).to_be_bytes());
        d.push(29);
        d.extend(private_at.to_be_bytes());
        d.push(18);
        cff_index(&[&d])
    };
    let empty = cff_index(&[]);
    let charstrings_at = head.len() + names.len() + dict(0, 0).len() + 2 * empty.len();
    let mut v = head.to_vec();
    v.extend(&names);
    v.extend(dict(charstrings_at as u32, (charstrings_at + strings.len()) as u32));
    v.extend(&empty);
    v.extend(&empty);
    v.extend(&strings);
    v.extend(private);
    v
}

/// An OpenType font of 2000 units per em with glyphs 1 and 2 (advances 1200 and 800).
fn made_font(made: Made) -> Vec<u8> {
    let mut head = Vec::new();
    be32(&mut head, &[0x0001_0000, 0, 0, 0x5F0F_3CF5]);
    be16(&mut head, &[0, 2000]);
    head.extend([0; 16]);
    be16(&mut head, &[-100, -200, 1000, 1600, 0, 8, 2, 0, 0]);
    let mut hhea = Vec::new();
    be32(&mut hhea, &[0x0001_0000]);
    be16(&mut hhea, &[1500, -500, 0, 1200, 0, 0, 1000, 1, 0, 0, 0, 0, 0, 0, 0, 3]);
    let mut maxp = Vec::new();
    be32(&mut maxp, &[0x0000_5000]);
    be16(&mut maxp, &[3]);
    let mut hmtx = Vec::new();
    be16(&mut hmtx, &[1000, 0, 1200, 0, 800, 0]);
    let mut post = Vec::new();
    be32(&mut post, &[0x0003_0000]);
    be16(&mut post, &[i32::from(made.italic), 0, -100, 50]);
    be32(&mut post, &[u32::from(made.fixed), 0, 0, 0, 0]);
    // format 12: (first, last, glyph), in code point order
    let groups: [(u32, u32); 5] = [(0x20, 2), (0x41, 1), (0x42, 2), (0xA0, 2), (0x1_D11E, 1)];
    let mut cmap = Vec::new();
    be16(&mut cmap, &[0, 1, 3, 10]);
    be32(&mut cmap, &[12]);
    be16(&mut cmap, &[12, 0]);
    be32(&mut cmap, &[16 + 12 * groups.len() as u32, 0, groups.len() as u32]);
    groups.iter().for_each(|&(c, g)| be32(&mut cmap, &[c, c, g]));
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> =
        vec![(made.outlines, cff_table()), (b"cmap", cmap), (b"head", head), (b"hhea", hhea), (b"hmtx", hmtx), (b"maxp", maxp), (b"post", post)];
    if let Some((fs_type, class)) = made.os2 {
        let mut os2 = vec![0u8; 78];
        os2[8..10].copy_from_slice(&fs_type.to_be_bytes());
        os2[30] = class;
        tables.push((b"OS/2", os2));
    }
    tables.sort_by_key(|t| *t.0);
    let mut font = b"OTTO".to_vec();
    be16(&mut font, &[tables.len() as i32, 0, 0, 0]);
    let mut at = font.len() + 16 * tables.len();
    let mut body = Vec::new();
    for (tag, data) in &tables {
        font.extend_from_slice(*tag);
        be32(&mut font, &[0, at as u32, data.len() as u32]);
        body.extend_from_slice(data);
        body.resize(body.len().next_multiple_of(4), 0);
        at += data.len().next_multiple_of(4);
    }
    font.extend(body);
    font
}

fn face_use(made: Made) -> FaceUse {
    FaceUse {
        font: lcc_text::FontData::new(made_font(made).into(), 0),
        glyphs: [1, 2].into(),
        chars: ['A', 'B'].into(),
        said: Default::default(),
        outlines_only: false,
    }
}

/// "AB" laid out in Inter, then given the made font and its two glyphs.
fn made_layout(made: Made) -> lcc_text::TextLayout {
    let mut e = lcc_text::TextEngine::new();
    let mut l = laid_out(&mut e, "AB", 30.0);
    assert_eq!((l.glyphs.len(), l.faces.len()), (2, 1));
    l.faces[0].font = lcc_text::FontData::new(made_font(made).into(), 0);
    l.glyphs[0].id = 1;
    l.glyphs[1].id = 2;
    l
}

fn one_page(p: Page) -> lopdf::Document {
    let mut d = Document::new();
    d.push_page(p).unwrap();
    parse(&d.to_bytes().unwrap())
}

fn page_of(doc: &lopdf::Document) -> lopdf::ObjectId {
    *doc.get_pages().get(&1).unwrap()
}

/// The page's fonts: (font dictionary, its descendant, the descriptor).
fn first_font(doc: &lopdf::Document) -> Option<(Dictionary, Dictionary, Dictionary)> {
    let res = dict(doc, doc.get_dictionary(page_of(doc)).unwrap().get(b"Resources").unwrap());
    let fonts = dict(doc, res.get(b"Font").ok()?);
    let f0 = dict(doc, fonts.get(b"F0").ok()?).clone();
    let desc = match deref(doc, f0.get(b"DescendantFonts").unwrap()) {
        Object::Array(a) => dict(doc, &a[0]).clone(),
        o => panic!("{o:?}"),
    };
    let fd = dict(doc, desc.get(b"FontDescriptor").unwrap()).clone();
    Some((f0, desc, fd))
}

fn made_document(made: Made) -> lopdf::Document {
    let mut p = Page::new(200.0, 100.0);
    p.text(&made_layout(made), "AB", (10.0, 50.0), 1.0);
    one_page(p)
}

fn number(o: &Object) -> f64 {
    match o {
        Object::Integer(i) => *i as f64,
        Object::Real(r) => f64::from(*r),
        o => panic!("not a number: {o:?}"),
    }
}

#[test]
fn a_cff_font_is_embedded_as_a_cid_type0_opentype_program() {
    let doc = made_document(Made::default());
    let (f0, desc, fd) = first_font(&doc).expect("the font is embedded");
    assert_eq!(name(desc.get(b"Subtype").unwrap()), b"CIDFontType0");
    assert!(desc.get(b"CIDToGIDMap").is_err());
    assert!(fd.get(b"FontFile2").is_err());
    let file = stream(&doc, fd.get(b"FontFile3").unwrap());
    assert_eq!(name(file.dict.get(b"Subtype").unwrap()), b"OpenType");
    assert!(file.dict.get(b"Length1").is_err());
    let program = file.decompressed_content().unwrap();
    let sub = skrifa::FontRef::new(&program).unwrap();
    assert!(sub.cff().is_ok());
    assert_eq!(sub.maxp().unwrap().num_glyphs(), 3);
    let cmap = String::from_utf8_lossy(&stream(&doc, f0.get(b"ToUnicode").unwrap()).decompressed_content().unwrap()).into_owned();
    assert!(cmap.contains("<0001> <0041>") && cmap.contains("<0002> <0042>"), "{cmap}");
    assert!(content(&doc, page_of(&doc)).contains("Tj"));
}

/// Widths and descriptor values are in thousandths of an em, read from the font's tables.
#[test]
fn a_fonts_metrics_are_written_in_thousandths_of_an_em() {
    let doc = made_document(Made { italic: -12, fixed: true, ..Made::default() });
    let (_, desc, fd) = first_font(&doc).unwrap();
    let widths: Vec<(f64, f64)> = match deref(&doc, desc.get(b"W").unwrap()) {
        Object::Array(a) => a.chunks(2).map(|c| (number(&c[0]), nums(&doc, &c[1])[0])).collect(),
        o => panic!("{o:?}"),
    };
    assert_eq!(widths, [(1.0, 600.0), (2.0, 400.0)]);
    let value = |key: &[u8]| number(fd.get(key).unwrap());
    assert_eq!((value(b"Ascent"), value(b"Descent")), (750.0, -250.0));
    assert_eq!(value(b"CapHeight"), 525.0, "no cap height in the font: 0.7 of the ascent");
    assert_eq!(nums(&doc, fd.get(b"FontBBox").unwrap()), [-50.0, -100.0, 500.0, 800.0]);
    assert_eq!((value(b"ItalicAngle"), value(b"StemV")), (-12.0, 80.0));
    // symbolic 4, fixed pitch 1, italic 64, serif 2
    assert_eq!(value(b"Flags"), 69.0);
    for (class, serif) in [(0, false), (1, true), (5, true), (6, false), (7, true), (8, false)] {
        let doc = made_document(Made { os2: Some((0, class)), ..Made::default() });
        let (_, _, fd) = first_font(&doc).unwrap();
        assert_eq!(number(fd.get(b"Flags").unwrap()), if serif { 6.0 } else { 4.0 }, "family class {class}");
    }
}

/// Only the restricted-licence value of `fsType` keeps a font out of the file: its text is drawn as paths.
#[test]
fn a_font_whose_licence_forbids_embedding_is_drawn_as_outlines() {
    for (fs_type, embedded) in [(0x0000, true), (0x0002, false), (0x0004, true), (0x0008, true), (0x0006, true)] {
        let made = Made { os2: Some((fs_type, 0)), ..Made::default() };
        assert_eq!(face_use(made).embed().is_some(), embedded, "fsType {fs_type:#06x}");
        let doc = made_document(made);
        assert_eq!(first_font(&doc).is_some(), embedded, "fsType {fs_type:#06x}");
        let c = content(&doc, page_of(&doc));
        assert_eq!(c.contains("Tj"), embedded, "{c}");
        assert!(embedded || (c.contains(" l\n") && c.contains("f\n")), "{c}");
    }
}

/// The subsetter is built without variable-font support, so CFF2 outlines are never written as a TrueType program.
#[test]
fn a_cff2_font_is_not_embedded() {
    assert!(face_use(Made::default()).embed().is_some());
    assert!(face_use(Made { outlines: b"CFF2", ..Made::default() }).embed().is_none());
}

#[test]
fn a_glyph_copies_out_as_one_text_the_first_it_is_given() {
    let mut u = face_use(Made::default());
    u.chars = [' ', 'B', '\u{a0}', '\u{1d11e}'].into();
    let map = |u: &FaceUse| u.embed().unwrap().to_unicode;
    // glyph 2 is the space, B and the no-break space: the first of them; glyph 1 is beyond the first plane
    assert_eq!(map(&u), [(1, "\u{1d11e}".to_string()), (2, " ".to_string())]);
    // what the layout said comes first: a ligature, a letter with its accent
    u.said = [(1, "e\u{301}".to_string()), (2, "ffi".to_string())].into();
    assert_eq!(map(&u), [(1, "e\u{301}".to_string()), (2, "ffi".to_string())]);
    // one letter that the font draws with another glyph was given to the wrong one
    u.said = [(1, "B".to_string())].into();
    assert_eq!(map(&u)[0], (1, "\u{1d11e}".to_string()));
    // beyond the first plane it is written as a surrogate pair
    let mut l = made_layout(Made::default());
    l.glyphs.truncate(1);
    l.clusters.clear();
    let mut p = Page::new(200.0, 100.0);
    p.text(&l, "\u{1d11e}", (10.0, 50.0), 1.0);
    let doc = one_page(p);
    let (f0, _, _) = first_font(&doc).unwrap();
    let cmap = String::from_utf8_lossy(&stream(&doc, f0.get(b"ToUnicode").unwrap()).decompressed_content().unwrap()).into_owned();
    assert!(cmap.contains("<0001> <D834DD1E>"), "{cmap}");
}

#[test]
fn a_truetype_programs_length1_is_its_length_unpacked() {
    let mut e = lcc_text::TextEngine::new();
    let mut p = Page::new(200.0, 100.0);
    p.text(&laid_out(&mut e, "Length", 20.0), "Length", (10.0, 50.0), 1.0);
    let doc = one_page(p);
    let (_, _, fd) = first_font(&doc).unwrap();
    let file = stream(&doc, fd.get(b"FontFile2").unwrap());
    let program = file.decompressed_content().unwrap();
    assert!(program.len() > file.content.len(), "the premise: it is compressed");
    assert_eq!(file.dict.get(b"Length1").unwrap().as_i64().unwrap(), program.len() as i64);
}

// ---- what is painted, and in what state ----

/// A painting operator with the state it painted in.
#[derive(Clone, Debug, Default, PartialEq)]
struct Painted {
    op: String,
    /// Text rendering mode.
    mode: i64,
    /// The last `/GAn gs`, empty for none.
    alpha: String,
    dashed: bool,
}

/// Runs the page's content stream, checking that every `q` has its `Q`.
fn painted(doc: &lopdf::Document) -> Vec<Painted> {
    let ops = lopdf::content::Content::decode(&doc.get_page_content(page_of(doc))).unwrap().operations;
    let mut now = Painted::default();
    let mut saved = Vec::new();
    let mut out = Vec::new();
    for o in ops {
        match o.operator.as_str() {
            "q" => saved.push(now.clone()),
            "Q" => now = saved.pop().expect("Q without q"),
            "Tr" => now.mode = o.operands[0].as_i64().unwrap(),
            "gs" => now.alpha = String::from_utf8_lossy(name(&o.operands[0])).into_owned(),
            "d" => now.dashed = !o.operands[0].as_array().unwrap().is_empty(),
            op @ ("f" | "f*" | "S" | "B" | "Tj") => out.push(Painted { op: op.to_string(), ..now.clone() }),
            _ => {}
        }
    }
    assert!(saved.is_empty(), "q without Q");
    out
}

#[test]
fn faux_bold_does_not_carry_over_to_the_text_after_it() {
    let mut e = lcc_text::TextEngine::new();
    let regular = laid_out(&mut e, "a", 20.0);
    let mut bold = regular.clone();
    bold.styles.iter_mut().for_each(|s| s.faux_bold = true);
    let mut p = Page::new(200.0, 100.0);
    p.stroke(Path::line((0.0, 0.0), (10.0, 0.0)), Stroke { paint: Paint::BLACK, width: 1.0, dash: Some((vec![2.0], 0.0)) });
    for l in [&regular, &bold, &regular] {
        p.text(l, "a", (10.0, 50.0), 1.0);
    }
    let said: Vec<(String, i64, bool)> = painted(&one_page(p)).into_iter().map(|p| (p.op, p.mode, p.dashed)).collect();
    // the bold glyph's outline is stroked solid, and only it is stroked
    let tj = |mode, dashed| ("Tj".to_string(), mode, dashed);
    assert_eq!(said, [("S".to_string(), 0, true), tj(0, true), tj(2, false), tj(0, true)]);
}

#[test]
fn faux_bold_outlines_are_stroked_solid() {
    let mut l = made_layout(Made { os2: Some((2, 0)), ..Made::default() });
    l.styles.iter_mut().for_each(|s| s.faux_bold = true);
    let mut p = Page::new(200.0, 100.0);
    p.stroke(Path::line((0.0, 0.0), (10.0, 0.0)), Stroke { paint: Paint::BLACK, width: 1.0, dash: Some((vec![2.0], 0.0)) });
    p.text(&l, "AB", (10.0, 50.0), 1.0);
    let said: Vec<(String, bool)> = painted(&one_page(p)).into_iter().map(|p| (p.op, p.dashed)).collect();
    assert_eq!(said, [("S".to_string(), true), ("B".to_string(), false), ("B".to_string(), false)]);
}

#[test]
fn saved_states_are_closed_and_opacity_comes_back_with_them() {
    let square = || Path::rect(Rect::new(0.0, 0.0, 10.0, 10.0));
    let mut p = Page::new(100.0, 100.0);
    p.restore();
    p.save();
    p.fill_alpha(square(), Paint::BLACK, 0.5);
    p.restore();
    p.restore();
    p.fill(square(), Paint::BLACK);
    p.fill_alpha(square(), Paint::BLACK, 0.5);
    p.fill(square(), Paint::BLACK);
    // left open at the end of the page
    p.save();
    p.save();
    p.fill(square(), Paint::BLACK);
    let alphas: Vec<String> = painted(&one_page(p)).into_iter().map(|p| p.alpha).collect();
    assert_eq!(alphas, ["GA128", "", "GA128", "GA255", "GA255"]);
}

#[test]
fn opacity_bytes() {
    for (opacity, byte) in [(0.0, 0), (0.5, 128), (1.0, 255), (1.5, 255), (-1.0, 0), (f32::NAN, 255), (f32::INFINITY, 255)] {
        assert_eq!(alpha_u8(opacity), byte, "{opacity}");
    }
}

// ---- geometry, clamps and marks ----

/// Every box is asymmetric on its page, so a box written without the flip differs.
#[test]
fn boxes_and_paths_are_flipped_to_the_bottom_left_origin() {
    let mut p = Page::new(200.0, 300.0);
    p.crop = Some(Rect::new(1.0, 2.0, 190.0, 280.0));
    p.bleed = Some(Rect::new(3.0, 4.0, 180.0, 270.0));
    p.trim = Some(Rect::new(10.0, 10.0, 170.0, 250.0));
    p.art = Some(Rect::new(20.0, 30.0, 100.0, 100.0));
    p.fill(Path::rect(Rect::new(10.0, 20.0, 30.0, 40.0)), Paint::BLACK);
    let doc = one_page(p);
    let page = doc.get_dictionary(page_of(&doc)).unwrap();
    for (key, want) in [
        (&b"CropBox"[..], [1.0, 18.0, 191.0, 298.0]),
        (b"BleedBox", [3.0, 26.0, 183.0, 296.0]),
        (b"TrimBox", [10.0, 40.0, 180.0, 290.0]),
        (b"ArtBox", [20.0, 170.0, 120.0, 270.0]),
    ] {
        assert_eq!(nums(&doc, page.get(key).unwrap()), want, "{}", String::from_utf8_lossy(key));
    }
    let c = content(&doc, page_of(&doc));
    assert!(c.contains("10 280 m\n40 280 l\n40 240 l\n10 240 l\n"), "{c}");
}

/// The straight lines of the page, as `x0 y0 x1 y1`, sorted.
fn lines(doc: &lopdf::Document) -> Vec<[i64; 4]> {
    let ops = lopdf::content::Content::decode(&doc.get_page_content(page_of(doc))).unwrap().operations;
    let mut from = [0; 2];
    let mut out = Vec::new();
    for o in ops {
        let at = || [number(&o.operands[0]).round() as i64, number(&o.operands[1]).round() as i64];
        match o.operator.as_str() {
            "m" => from = at(),
            "l" => out.push([from[0], from[1], at()[0], at()[1]]),
            _ => {}
        }
    }
    out.sort_unstable();
    out
}

#[test]
fn crop_marks_point_away_from_the_trim_and_start_clear_of_it() {
    let mut p = Page::new(200.0, 300.0);
    p.crop_marks(Rect::new(50.0, 60.0, 100.0, 150.0), 6.0, 12.0, 0.25);
    // left and right of each corner, then above and below it (PDF y is from the bottom: trim 90 to 240)
    let mut want = vec![
        [44, 240, 32, 240],
        [50, 246, 50, 258],
        [44, 90, 32, 90],
        [50, 84, 50, 72],
        [156, 240, 168, 240],
        [150, 246, 150, 258],
        [156, 90, 168, 90],
        [150, 84, 150, 72],
    ];
    want.sort_unstable();
    assert_eq!(lines(&one_page(p)), want);
}

#[test]
fn a_registration_mark_is_a_cross_with_a_ring_inside_it() {
    let mut p = Page::new(200.0, 300.0);
    p.registration_mark(100.0, 50.0, 20.0, 0.25);
    let doc = one_page(p);
    assert_eq!(lines(&doc), [[90, 250, 110, 250], [100, 260, 100, 240]]);
    let c = content(&doc, page_of(&doc));
    assert!(c.contains("106 250 m\n") && c.contains(" 100 244 c\n"), "a ring of 0.6 of the radius: {c}");
}

#[test]
fn marks_with_measures_that_make_no_sense_are_not_drawn() {
    let trim = Rect::new(50.0, 60.0, 100.0, 150.0);
    let drawn = |offset: f64, length: f64, width: f64| {
        let mut p = Page::new(200.0, 300.0);
        p.crop_marks(trim, offset, length, width);
        lines(&one_page(p)).len()
    };
    assert_eq!(drawn(0.0, 12.0, 0.0), 8, "no gap and the thinnest line");
    for bad in [-1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(drawn(bad, 12.0, 0.25), 0, "offset {bad}");
        assert_eq!(drawn(6.0, bad, 0.25), 0, "length {bad}");
        assert_eq!(drawn(6.0, 12.0, bad), 0, "width {bad}");
    }
    assert_eq!(drawn(6.0, 0.0, 0.25), 0);
    let mut p = Page::new(200.0, 300.0);
    p.crop_marks(Rect::new(f64::NAN, 0.0, 1.0, 1.0), 6.0, 12.0, 0.25);
    for (cx, cy, d, width) in [(f64::NAN, 1.0, 10.0, 0.25), (1.0, f64::INFINITY, 10.0, 0.25), (1.0, 1.0, 0.0, 0.25), (1.0, 1.0, 10.0, -1.0)] {
        p.registration_mark(cx, cy, d, width);
    }
    assert!(p.ops.is_empty(), "{:?}", p.ops);
}

#[test]
fn values_out_of_range_are_held_to_it() {
    let line = |to: f64| Path::line((0.0, 0.0), (to, 0.0));
    let mut p = Page::new(100.0, 100.0);
    p.fill(line(1.0), Paint::Rgb(f32::NAN, 2.0, -1.0));
    p.fill(line(1.0), Paint::Gray(2.0));
    p.fill(line(1.0), Paint::Cmyk(-0.5, 0.25, 3.0, f32::INFINITY));
    p.stroke(line(1e300), Stroke::solid(Paint::Gray(-1.0), -5.0));
    p.stroke(line(-1e300), Stroke { paint: Paint::BLACK, width: f64::NAN, dash: Some((vec![-3.0, 2.0], f64::INFINITY)) });
    p.stroke(line(1.0), Stroke { paint: Paint::BLACK, width: 1.0, dash: Some((vec![0.0, -2.0], 1.0)) });
    p.stroke(line(1.0), Stroke { paint: Paint::BLACK, width: 1.0, dash: Some((Vec::new(), 5.0)) });
    let doc = one_page(p);
    let c = content(&doc, page_of(&doc));
    for said in ["0 1 0 rg\n", "1 g\n", "0 0.25 1 0 k\n", "0 G\n0 w\n[] 0 d\n", "10000000 100 l\n", "-10000000 100 l\n", "0 w\n[0 2] 0 d\n"] {
        assert!(c.contains(said), "{said:?} in {c}");
    }
    // dashes that are all nothing, or none at all: a solid line
    assert_eq!(c.matches("1 w\n[] 0 d\n").count(), 2, "{c}");
}

#[test]
fn text_without_a_usable_place_or_scale_is_not_drawn() {
    let mut e = lcc_text::TextEngine::new();
    let l = laid_out(&mut e, "x", 12.0);
    let drawn = |origin: (f64, f64), scale: f64| {
        let mut p = Page::new(100.0, 100.0);
        p.text(&l, "x", origin, scale);
        !p.ops.is_empty()
    };
    assert!(drawn((0.0, 0.0), 0.001));
    for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(!drawn((0.0, 0.0), scale), "scale {scale}");
    }
    assert!(!drawn((f64::NAN, 0.0), 1.0) && !drawn((0.0, f64::INFINITY), 1.0));
}

#[test]
fn a_page_side_is_3_to_14400_points_and_a_box_has_an_area() {
    for (side, ok) in [(2.999, false), (MIN_SIDE, true), (MAX_SIDE, true), (14_400.01, false)] {
        assert_eq!(Document::new().push_page(Page::new(side, 100.0)).is_ok(), ok, "width {side}");
        assert_eq!(Document::new().push_page(Page::new(100.0, side)).is_ok(), ok, "height {side}");
    }
    type Set = fn(&mut Page, Rect);
    let boxes: [Set; 4] = [|p, r| p.bleed = Some(r), |p, r| p.trim = Some(r), |p, r| p.crop = Some(r), |p, r| p.art = Some(r)];
    for set in boxes {
        let push = |r: Rect| {
            let mut p = Page::new(100.0, 100.0);
            set(&mut p, r);
            Document::new().push_page(p).is_ok()
        };
        assert!(push(Rect::new(0.0, 0.0, 0.001, 0.001)));
        for (w, h) in [(0.0, 1.0), (1.0, 0.0), (-1.0, 1.0), (1.0, -1.0), (f64::INFINITY, 1.0)] {
            assert!(!push(Rect::new(0.0, 0.0, w, h)), "{w} x {h}");
        }
        // not checked: a box that reaches past the page is written as given
        assert!(push(Rect::new(-10.0, -10.0, 200.0, 200.0)));
    }
}

// ---- images and profiles ----

#[test]
fn only_an_adobe_cmyk_jpeg_is_read_inverted() {
    for (n, adobe, color, inverted) in [
        (3, true, ColorSpace::Rgb, false),
        (1, true, ColorSpace::Gray, false),
        (4, false, ColorSpace::Cmyk, false),
        (4, true, ColorSpace::Cmyk, true),
    ] {
        let mut d = Document::new();
        let id = d.add_image(Image::jpeg(fake_jpeg(8, 8, n, adobe), color)).unwrap();
        let mut p = Page::new(100.0, 100.0);
        p.image(id, Rect::new(0.0, 0.0, 10.0, 10.0));
        d.push_page(p).unwrap();
        let doc = parse(&d.to_bytes().unwrap());
        let res = dict(&doc, doc.get_dictionary(page_of(&doc)).unwrap().get(b"Resources").unwrap());
        let im = stream(&doc, dict(&doc, res.get(b"XObject").unwrap()).get(b"Im0").unwrap());
        assert_eq!(im.dict.get(b"Decode").is_ok(), inverted, "{n} components, adobe {adobe}");
    }
}

#[test]
fn a_profile_and_its_component_count_must_agree() {
    let profile = |space: &[u8; 4]| {
        let mut v = vec![0u8; 132];
        v[16..20].copy_from_slice(space);
        Arc::new(v)
    };
    for (space, right) in [(b"GRAY", Some(1u8)), (b"RGB ", Some(3)), (b"CMYK", Some(4)), (b"Lab ", None)] {
        for components in [1u8, 3, 4] {
            let ok = right.is_none_or(|r| r == components);
            let mut d = Document::new();
            let color = ColorSpace::Icc { profile: profile(space), components };
            assert_eq!(d.add_image(Image::samples8(1, 1, color, vec![0; usize::from(components)])).is_ok(), ok, "{space:?} {components}");
            d.output_intent =
                Some(OutputIntent { subtype: "GTS_PDFX".into(), identifier: "x".into(), info: None, profile: profile(space), components });
            assert_eq!(d.to_bytes().is_ok(), ok, "intent {space:?} {components}");
        }
    }
}

/// One profile buffer used with two component counts is written twice, each with its own.
#[test]
fn a_shared_profile_is_written_once_for_each_component_count() {
    let shared = fake_icc(b"mntr");
    let mut d = Document::new();
    let mut p = Page::new(100.0, 100.0);
    for components in [3u8, 1, 3] {
        let color = ColorSpace::Icc { profile: shared.clone(), components };
        let id = d.add_image(Image::samples8(1, 1, color, vec![0; usize::from(components)])).unwrap();
        p.image(id, Rect::new(0.0, 0.0, 10.0, 10.0));
    }
    d.push_page(p).unwrap();
    let doc = parse(&d.to_bytes().unwrap());
    let res = dict(&doc, doc.get_dictionary(page_of(&doc)).unwrap().get(b"Resources").unwrap());
    let xo = dict(&doc, res.get(b"XObject").unwrap());
    let space = |i: &[u8]| {
        let cs = stream(&doc, xo.get(i).unwrap()).dict.get(b"ColorSpace").unwrap();
        deref(&doc, cs).as_array().unwrap()[1].clone()
    };
    let n = |i: &[u8]| stream(&doc, &space(i)).dict.get(b"N").unwrap().as_i64().unwrap();
    assert_eq!((n(b"Im0"), n(b"Im1"), n(b"Im2")), (3, 1, 3));
    assert_eq!(space(b"Im0"), space(b"Im2"));
}

#[test]
fn xmp_escapes_markup_and_leaves_out_what_xml_cannot_hold() {
    let title = "<a href=\"x\">&\u{1}\u{fffe}\u{ffff}b".to_string();
    let x = xmp_packet(&Metadata { title: Some(title), ..Metadata::default() });
    assert!(x.contains(">&lt;a href=&quot;x&quot;&gt;&amp;b</rdf:li>"), "{x}");
}

// ---- the file's structure ----

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The cross-reference table points at every object, and every stream is as long as it says.
fn check_structure(bytes: &[u8]) {
    let tail = &bytes[bytes.len() - 64..];
    let at = find(tail, b"startxref\n").unwrap() + 10;
    let xref: usize = std::str::from_utf8(&tail[at..]).unwrap().split_whitespace().next().unwrap().parse().unwrap();
    assert_eq!(&bytes[xref..xref + 7], b"xref\n0 ");
    let count_end = xref + 7 + find(&bytes[xref + 7..], b"\n").unwrap();
    let count: usize = std::str::from_utf8(&bytes[xref + 7..count_end]).unwrap().trim().parse().unwrap();
    let mut offsets = Vec::new();
    for i in 0..count {
        let entry = std::str::from_utf8(&bytes[count_end + 1 + 20 * i..count_end + 1 + 20 * (i + 1)]).unwrap();
        if entry[17..].starts_with('n') {
            let offset: usize = entry[..10].parse().unwrap();
            assert!(bytes[offset..].starts_with(format!("{i} 0 obj").as_bytes()), "object {i} is not at {offset}");
            offsets.push(offset);
        } else {
            assert_eq!(i, 0, "a hole in the object numbers");
        }
    }
    assert_eq!(offsets.len() + 1, count);
    offsets.push(xref);
    offsets.sort_unstable();
    for span in offsets.windows(2) {
        let object = &bytes[span[0]..span[1]];
        let Some(data) = find(object, b"\nstream\n") else { continue };
        let dict = String::from_utf8_lossy(&object[..data]);
        let length: usize = dict.split("/Length ").nth(1).unwrap().split(|c: char| !c.is_ascii_digit()).next().unwrap().parse().unwrap();
        assert!(object[data + 8 + length..].starts_with(b"\nendstream"), "{dict}");
    }
}

#[test]
fn the_cross_reference_table_stream_lengths_and_page_tree_agree() {
    let mut e = lcc_text::TextEngine::new();
    for count in [0usize, 1, 7] {
        let mut d = Document::new();
        let id = d.add_image(Image::samples8(3, 3, ColorSpace::Rgb, vec![5; 27])).unwrap();
        for i in 0..count {
            let mut p = Page::new(100.0, 100.0);
            p.image(id, Rect::new(0.0, 0.0, 10.0, 10.0));
            let s = format!("page {i}");
            p.text(&laid_out(&mut e, &s, 9.0), &s, (5.0, 50.0), 1.0);
            d.push_page(p).unwrap();
        }
        let bytes = d.to_bytes().unwrap();
        check_structure(&bytes);
        let doc = parse(&bytes);
        let tree = doc.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
        let node = doc.get_dictionary(tree).unwrap();
        assert_eq!(node.get(b"Count").unwrap().as_i64().unwrap(), count as i64);
        let kids = node.get(b"Kids").unwrap().as_array().unwrap();
        assert_eq!(kids.len(), count);
        for kid in kids {
            let page = doc.get_dictionary(kid.as_reference().unwrap()).unwrap();
            assert_eq!(page.get(b"Parent").unwrap().as_reference().unwrap(), tree);
        }
    }
}
