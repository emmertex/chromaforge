//! End to end: settings → pages → PDF / JPEG.

use lcc_layout::render::PhotoSource;
use lcc_layout::tokens::PhotoInfo;
use lcc_raster::Rgba8;

use crate::PrintSettings;
use crate::job::builtin_templates;
use crate::output::{PdfOptions, to_jpeg, to_pdf};
use crate::text::ShapedText;

pub(crate) struct Gradient;
impl PhotoSource for Gradient {
    fn image(&self, photo: &str, long: usize) -> Result<Rgba8, String> {
        if photo == "missing" {
            return Err("not found".into());
        }
        let long = long.clamp(8, 600);
        Ok(Rgba8::from_fn(long, long * 2 / 3, |x, y| [(x * 255 / long) as u8, (y * 255 / long) as u8, 128, 255]))
    }
    fn info(&self, photo: &str) -> PhotoInfo {
        PhotoInfo { filename: format!("{photo}.dng"), title: "Ünïcödé 写真".into(), ..PhotoInfo::default() }
    }
}

/// A photo source that records what size each photo was asked for.
struct Recording(std::cell::RefCell<Vec<(String, usize)>>);
impl PhotoSource for Recording {
    fn image(&self, photo: &str, long: usize) -> Result<Rgba8, String> {
        self.0.borrow_mut().push((photo.to_string(), long));
        Gradient.image(photo, long)
    }
}

/// A one-page print with one landscape cell (80 × 40 pt) holding the photo `x`, turned `rotate` quarters, Rotate to Fit
/// as given and zoomed `zoom`.
fn landscape_cell(rotate: u8, fit: bool, zoom: f32) -> lcc_layout::Document {
    use lcc_layout::{Cell, CreationKind, Document, Page, PageLayout, Rect, Size};
    let mut doc = Document::new(CreationKind::Print, Page::new(Size { w: 100.0, h: 100.0 }));
    let mut cell = Cell::photo(Rect::new(10.0, 30.0, 80.0, 40.0));
    if let Some(p) = cell.as_photo_mut() {
        p.photo = Some("x".into());
        p.rotate = rotate;
        p.rotate_to_fit = fit;
        p.zoom = zoom;
    }
    doc.pages.push(PageLayout { cells: vec![cell], guides: Vec::new() });
    doc
}

/// The size, in points, the picture of the first photo is placed at in the PDF's content stream (the last `cm` before
/// the first `Do`).
fn pdf_placed_size(doc: &lcc_layout::Document) -> (f64, f64) {
    let out = to_pdf(doc, &PrintSettings::default(), &Gradient, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
    let pdf = lopdf::Document::load_mem(&out.files[0]).unwrap();
    let bytes = pdf.get_page_content(*pdf.get_pages().get(&1).unwrap());
    let ops = lopdf::content::Content::decode(&bytes).unwrap().operations;
    let draw = ops.iter().position(|o| o.operator == "Do").unwrap();
    let cm = ops[..draw].iter().rev().find(|o| o.operator == "cm").unwrap();
    let num = |i: usize| f64::from(cm.operands[i].as_float().unwrap_or_else(|_| cm.operands[i].as_i64().unwrap() as f32));
    (num(0).abs(), num(3).abs())
}

/// The size, in points, of the box the picture covers in the raster of the first page (the page is 72 ppi and white).
fn raster_picture_size(doc: &lcc_layout::Document) -> (usize, usize) {
    let opt = lcc_layout::render::RenderOptions { dpi: 72.0, ..Default::default() };
    let img = lcc_layout::render::render_page(&doc.page, &doc.pages[0], &Gradient, &ShapedText::new(), &opt).unwrap().image;
    let mut b = (usize::MAX, usize::MAX, 0, 0);
    for y in 0..img.height {
        for x in 0..img.width {
            if img.data[y * img.width + x] != [255, 255, 255, 255] {
                b = (b.0.min(x), b.1.min(y), b.2.max(x), b.3.max(y));
            }
        }
    }
    (b.2 + 1 - b.0, b.3 + 1 - b.1)
}

/// Rotate to Fit gives the same picture in the raster and the PDF. With a quarter turn of its own a landscape picture
/// in a landscape cell is portrait, so Rotate to Fit turns it once more and it is landscape again; judging it before
/// its own turn (as the raster and the preview once did) left it portrait there and landscape in the PDF.
#[test]
fn rotate_to_fit_gives_the_raster_and_the_pdf_the_same_orientation() {
    // (rotate, rotate_to_fit): landscape picture, landscape cell
    for (rotate, fit, landscape) in [(0, false, true), (0, true, true), (1, false, false), (1, true, true), (3, true, true), (2, true, true)] {
        let doc = landscape_cell(rotate, fit, 1.0);
        let (pw, ph) = pdf_placed_size(&doc);
        let (rw, rh) = raster_picture_size(&doc);
        assert_eq!(pw > ph, landscape, "pdf: rotate {rotate} fit {fit}: {pw} x {ph}");
        assert_eq!(rw > rh, landscape, "raster: rotate {rotate} fit {fit}: {rw} x {rh}");
    }
}

/// A zoomed photo is asked for at the larger size by the PDF and by the raster alike.
#[test]
fn a_zoomed_photo_is_asked_for_alike_by_the_pdf_and_the_raster() {
    for zoom in [1.0f32, 1.5, 2.0, 20.0] {
        let doc = landscape_cell(0, false, zoom);
        let pdf = Recording(Default::default());
        to_pdf(&doc, &PrintSettings::default(), &pdf, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
        let raster = Recording(Default::default());
        lcc_layout::render::render_page(&doc.page, &doc.pages[0], &raster, &ShapedText::new(), &Default::default()).unwrap();
        let dpi = f64::from(PrintSettings::default().job.dpi);
        let want = lcc_layout::render::cell_long_side(80.0, zoom, dpi / 72.0);
        assert_eq!(pdf.0.into_inner(), [("x".to_string(), want)], "pdf, zoom {zoom}");
        assert_eq!(raster.0.into_inner(), [("x".to_string(), lcc_layout::render::cell_long_side(80.0, zoom, 1.0))], "raster at 72 ppi, zoom {zoom}");
    }
}

/// The PDF and the raster ask a photo source for the same size for each photo: one rule for what a cell needs, over
/// several designs and resolutions (the zoom is tested on its own).
#[test]
fn the_pdf_and_the_raster_ask_for_the_same_photo_sizes() {
    for name in ["Single Image", "Contact Sheet", "Picture Package"] {
        for dpi in [72.0f32, 150.0, 300.0, 600.0] {
            let mut s = template(name);
            s.job.dpi = dpi;
            let photos = ids(3);
            let doc = s.build(&photos).unwrap();
            let pdf = Recording(Default::default());
            to_pdf(&doc, &s, &pdf, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
            let raster = Recording(Default::default());
            for page in &doc.pages {
                lcc_layout::render::render_page(
                    &doc.page,
                    page,
                    &raster,
                    &ShapedText::new(),
                    &lcc_layout::render::RenderOptions { dpi, ..Default::default() },
                )
                .unwrap();
            }
            let (a, b) = (pdf.0.into_inner(), raster.0.into_inner());
            assert!(!a.is_empty() && a == b, "{name} at {dpi} dpi: pdf {a:?} raster {b:?}");
        }
    }
}

fn template(name: &str) -> PrintSettings {
    builtin_templates().into_iter().find(|(n, _)| n == name).map(|(_, s)| s).unwrap_or_default()
}

fn ids(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("IMG_{i:04}")).collect()
}

fn pdf_of(s: &PrintSettings, photos: &[String]) -> (lopdf::Document, Vec<u8>, Vec<String>) {
    let doc = s.build(photos).unwrap();
    let out = to_pdf(&doc, s, &Gradient, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
    let bytes = out.files.into_iter().next().unwrap();
    (lopdf::Document::load_mem(&bytes).unwrap(), bytes, out.warnings)
}

fn has_embedded_font(pdf: &lopdf::Document) -> bool {
    pdf.objects.values().any(|o| o.as_dict().is_ok_and(|d| d.has(b"FontFile2") || d.has(b"FontFile3")))
}

#[test]
fn contact_sheet_2x2_to_pdf_with_fonts_and_marks() {
    let mut s = template("2×2 Cells");
    s.options.photo_info = Some("{Filename}".into());
    s.options.page_numbers = true;
    s.options.page_info = true;
    s.options.crop_marks = true;
    let (pdf, _, warnings) = pdf_of(&s, &ids(6));
    assert!(warnings.is_empty(), "{warnings:?}");
    let pages = pdf.get_pages();
    assert_eq!(pages.len(), 2);
    assert!(has_embedded_font(&pdf));
    let first = pdf.get_object(*pages.get(&1).unwrap()).unwrap().as_dict().unwrap();
    let media = first.get(b"MediaBox").unwrap().as_array().unwrap();
    // crop marks need room outside the trim: the media box is larger than Letter
    assert!(media[2].as_float().unwrap() > 612.0 + 40.0);
    assert!(first.has(b"TrimBox"));
    let text: String = pdf.extract_text(&[1]).unwrap().chars().filter(|c| !c.is_whitespace()).collect();
    assert!(text.contains("IMG_0000.dng"), "{text}");
    assert!(text.contains("Page1of2"), "{text}");
}

#[test]
fn picture_package_and_custom_package_to_pdf() {
    let (pdf, _, _) = pdf_of(&template("(1) 4×6, (6) 2×3"), &ids(2));
    assert!(pdf.get_pages().len() >= 2);
    let mut custom = template("Custom Centered");
    custom.options.identity_plate = Some(crate::job::IdentityPlate { text: "Studio 東京".into(), ..Default::default() });
    let (pdf, bytes, _) = pdf_of(&custom, &ids(3));
    assert_eq!(pdf.get_pages().len(), 1);
    assert!(has_embedded_font(&pdf));
    // one image object per distinct photo and size
    let images = pdf
        .objects
        .values()
        .filter(|o| o.as_stream().is_ok_and(|s| s.dict.get(b"Subtype").is_ok_and(|v| v.as_name().is_ok_and(|n| n == b"Image"))))
        .count();
    assert_eq!(images, 3);
    assert!(bytes.starts_with(b"%PDF-"));
}

#[test]
fn missing_photos_warn_and_cancel_stops() {
    let s = template("2×2 Cells");
    let doc = s.build(&["missing".to_string(), "IMG_1".to_string()]).unwrap();
    let out = to_pdf(&doc, &s, &Gradient, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
    assert_eq!(out.warnings.len(), 1);
    assert_eq!(to_pdf(&doc, &s, &Gradient, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| false).unwrap_err(), crate::PrintError::Cancelled);
}

#[test]
fn jpeg_pages_at_print_resolution() {
    let mut s = template("4×5 Contact Sheet");
    s.job.dpi = 50.0;
    let doc = s.build(&ids(21)).unwrap();
    let out = to_jpeg(&doc, &s, &Gradient, &ShapedText::new(), &mut |_, _| true).unwrap();
    assert_eq!(out.files.len(), 2);
    let info = lcc_pdf::jpeg_info(&out.files[0]).unwrap();
    assert_eq!((info.width, info.height), (425, 550)); // 8.5×11 in at 50 ppi
}

/// Opt-in: a real CUPS queue (e.g. `cups-pdf`) at the IPP URI in `<PREFIX>_CUPS_TEST_PRINTER`
/// (`ipp://localhost:631/printers/PDF`). Reads its paper sizes, then prints a contact sheet PDF.
/// Skipped when the variable is unset (see docs/print.md → CUPS test printer).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn cups_test_printer_receives_a_job() {
    let Some(uri) = lcc_brand::env("CUPS_TEST_PRINTER").filter(|u| !u.trim().is_empty()) else {
        lcc_testkit::skip!(Input, "set {} to an IPP printer URI to run", lcc_brand::env_var("CUPS_TEST_PRINTER"));
        return;
    };
    let info = crate::ipp::printer_info(&uri).unwrap();
    assert!(!info.media.is_empty(), "the printer reports paper sizes: {info:?}");
    assert!(info.accepts("application/pdf"), "{:?}", info.formats);
    let mut s = template("2×2 Cells");
    if let Some(m) = info.media.first() {
        s.set_paper(m.size, false);
        s.fit_printer_margins(m.margins);
    }
    let doc = s.build(&ids(4)).unwrap();
    let mut opt = send_opts();
    opt.wait = std::time::Duration::from_secs(60);
    opt.poll = std::time::Duration::from_millis(500);
    let sent = crate::send::send_to_printer(&uri, &doc, &s, &Gradient, &ShapedText::new(), &opt, &mut |_, _| true).unwrap();
    assert!(sent.jobs.iter().all(|j| *j > 0), "job ids: {sent:?}");
    eprintln!("CUPS job {:?}: {:?}", sent.jobs, sent.state);
}

pub(crate) fn send_opts() -> crate::send::SendOptions {
    crate::send::SendOptions {
        user: "tester".into(),
        title: "Contact sheet".into(),
        pdf: PdfOptions::default(),
        wait: std::time::Duration::from_secs(5),
        poll: std::time::Duration::from_millis(20),
    }
}

/// The IPP CI path: page setup from the printer's paper, a 2×2 contact sheet as PDF with copies,
/// the job followed to "completed", all against the virtual printer.
#[test]
fn virtual_ipp_printer_receives_a_contact_sheet() {
    use crate::testprinter::{TestPrinter, TestPrinterConfig};
    let printer = TestPrinter::start(TestPrinterConfig::default()).unwrap();
    let info = crate::ipp::printer_info(printer.uri()).unwrap();
    let a4 = info.media.iter().find(|m| m.name == "iso_a4_210x297mm").unwrap().clone();
    assert!((a4.margins[1] - 8.5).abs() < 0.1, "{:?}", a4.margins);
    let mut s = template("2×2 Cells");
    s.set_paper(a4.size, false);
    s.page.margins = lcc_layout::Insets::all(0.0);
    s.fit_printer_margins(a4.margins);
    assert!((s.page.margins.top - 14.17).abs() < 0.1);
    s.job.copies = 3;
    let doc = s.build(&ids(4)).unwrap();
    let sent = crate::send::send_to_printer(printer.uri(), &doc, &s, &Gradient, &ShapedText::new(), &send_opts(), &mut |_, _| true).unwrap();
    assert_eq!(sent.format, "application/pdf");
    assert_eq!(sent.jobs, vec![1]);
    assert_eq!(sent.state.as_ref().map(|j| j.state), Some(crate::ipp::JobState::COMPLETED));
    let jobs = printer.jobs();
    assert_eq!(jobs.len(), 1);
    assert_eq!((jobs[0].copies, jobs[0].user.as_str(), jobs[0].format.as_str()), (3, "tester", "application/pdf"));
    let pdf = lopdf::Document::load_mem(&jobs[0].document).unwrap();
    assert_eq!(pdf.get_pages().len(), 1);
}

#[test]
fn virtual_printer_without_pdf_gets_jpeg_pages_and_aborts_are_errors() {
    use crate::testprinter::{TestPrinter, TestPrinterConfig};
    let jpeg_only = TestPrinter::start(TestPrinterConfig { formats: vec!["image/jpeg".into()], ..TestPrinterConfig::default() }).unwrap();
    let s = template("2×2 Cells");
    let doc = s.build(&ids(6)).unwrap();
    let sent = crate::send::send_to_printer(jpeg_only.uri(), &doc, &s, &Gradient, &ShapedText::new(), &send_opts(), &mut |_, _| true).unwrap();
    assert_eq!((sent.format.as_str(), sent.jobs.len(), sent.pages), ("image/jpeg", 2, 2));
    assert!(jpeg_only.jobs().iter().all(|j| j.document.starts_with(&[0xFF, 0xD8])));

    let raster = TestPrinter::start(TestPrinterConfig { formats: vec!["image/pwg-raster".into()], ..TestPrinterConfig::default() }).unwrap();
    let e = crate::send::send_to_printer(raster.uri(), &doc, &s, &Gradient, &ShapedText::new(), &send_opts(), &mut |_, _| true).unwrap_err();
    assert!(e.to_string().contains("neither PDF nor JPEG"), "{e}");
    assert!(raster.jobs().is_empty());

    let aborts = TestPrinter::start(TestPrinterConfig { final_state: crate::ipp::JobState::ABORTED, ..TestPrinterConfig::default() }).unwrap();
    let e = crate::send::send_to_printer(aborts.uri(), &doc, &s, &Gradient, &ShapedText::new(), &send_opts(), &mut |_, _| true).unwrap_err();
    assert!(e.to_string().contains("aborted"), "{e}");
}

#[test]
fn virtual_printer_survives_garbage_and_copies_are_checked() {
    use std::io::{Read, Write};
    let printer = crate::testprinter::TestPrinter::start(Default::default()).unwrap();
    let port = crate::ipp::IppUri::parse(printer.uri()).unwrap().port;
    for junk in [&b"GET / HTTP/1.1\r\n\r\n"[..], b"POST / HTTP/1.1\r\nContent-Length: 3\r\n\r\nabc", b"\0\0\0\0"] {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        s.write_all(junk).unwrap();
        let _ = s.shutdown(std::net::Shutdown::Write);
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
    }
    assert!(crate::ipp::printer_info(printer.uri()).is_ok(), "still answering");
    assert!(crate::ipp::job_state(printer.uri(), "me", 77).is_err(), "unknown job");
    let mut s = template("2×2 Cells");
    s.job.copies = 0;
    assert!(s.validate().is_err());
}

struct Deep;
impl PhotoSource for Deep {
    fn image(&self, photo: &str, long: usize) -> Result<Rgba8, String> {
        Gradient.image(photo, long)
    }
    fn image16(&self, _photo: &str) -> Option<lcc_layout::render::Rgb16> {
        Some(lcc_layout::render::Rgb16 { width: 6, height: 4, data: (0..72).map(|i| i * 900).collect() })
    }
}

fn image_streams(pdf: &lopdf::Document) -> Vec<lopdf::Dictionary> {
    pdf.objects
        .values()
        .filter_map(|o| o.as_stream().ok())
        .filter(|s| s.dict.get(b"Subtype").is_ok_and(|v| v.as_name().is_ok_and(|n| n == b"Image")))
        .map(|s| s.dict.clone())
        .collect()
}

#[test]
fn sixteen_bit_output_embeds_16_bit_photos_tagged_with_the_printer_profile() {
    let mut s = template("2×2 Cells");
    s.job.color.bit16 = true;
    let doc = s.build(&ids(1)).unwrap();
    let profile = std::sync::Arc::new(lcc_codecs::icc::write_named(lcc_codecs::space::NamedSpace::AdobeRgb));
    let opt = PdfOptions { photo_profile: Some(profile), ..PdfOptions::default() };
    let out = to_pdf(&doc, &s, &Deep, &ShapedText::new(), &opt, &mut |_, _| true).unwrap();
    let pdf = lopdf::Document::load_mem(&out.files[0]).unwrap();
    let images = image_streams(&pdf);
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].get(b"BitsPerComponent").unwrap().as_i64().unwrap(), 16);
    // two bytes a sample, the high byte first (`Deep` counts in 900s)
    let data = pdf
        .objects
        .values()
        .filter_map(|o| o.as_stream().ok())
        .find(|s| s.dict.get(b"Width").is_ok())
        .map(|s| s.decompressed_content().unwrap_or_else(|_| s.content.clone()))
        .unwrap();
    let side = |k: &[u8]| usize::try_from(images[0].get(k).unwrap().as_i64().unwrap()).unwrap();
    assert_eq!(data.len(), side(b"Width") * side(b"Height") * 3 * 2);
    assert_eq!(data.len(), 6 * 4 * 3 * 2);
    let high_byte_first = data.windows(2).any(|p| p == 900u16.to_be_bytes());
    assert!(high_byte_first, "{data:?}");
    let cs = match images[0].get(b"ColorSpace").unwrap() {
        lopdf::Object::Reference(r) => pdf.get_object(*r).unwrap().clone(),
        o => o.clone(),
    };
    assert_eq!(cs.as_array().unwrap()[0].as_name().unwrap(), b"ICCBased");
    // without 16-bit output the same source gives an 8-bit JPEG
    s.job.color.bit16 = false;
    let out = to_pdf(&doc, &s, &Deep, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
    let pdf = lopdf::Document::load_mem(&out.files[0]).unwrap();
    assert_eq!(image_streams(&pdf)[0].get(b"BitsPerComponent").unwrap().as_i64().unwrap(), 8);
    // JPEG pages are 8-bit and say so
    s.job.color.bit16 = true;
    let out = to_jpeg(&doc, &s, &Deep, &ShapedText::new(), &mut |_, _| true).unwrap();
    assert!(out.warnings.iter().any(|w| w.contains("16-bit")), "{:?}", out.warnings);
}

#[test]
fn sixteen_bit_photos_honour_the_size_cap_and_embed_once() {
    let d = lcc_layout::render::Rgb16 { width: 6, height: 4, data: (0..72).map(|i| i * 900).collect() };
    let small = crate::output::downscale16(&d, 3);
    assert_eq!((small.width, small.height, small.data.len()), (3, 2, 18));
    // two cells of different sizes, both above the 6 px source: one embedded image
    let mut s = template("Custom Centered");
    s.job.color.bit16 = true;
    let doc = s.build(&ids(3)).unwrap();
    let out = to_pdf(&doc, &s, &Deep, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
    let pdf = lopdf::Document::load_mem(&out.files[0]).unwrap();
    assert_eq!(image_streams(&pdf).len(), 3, "one per distinct photo, not per size");
}

#[test]
fn crop_marks_stay_on_the_page_with_large_bleed() {
    let mut s = template("2×2 Cells");
    s.options.crop_marks = true;
    s.page.bleed = 40.0;
    let doc = s.build(&ids(1)).unwrap();
    let w = f64::from(doc.page.size.w);
    let (pdf, _, _) = pdf_of(&s, &ids(1));
    let first = pdf.get_object(*pdf.get_pages().get(&1).unwrap()).unwrap().as_dict().unwrap();
    let media = first.get(b"MediaBox").unwrap().as_array().unwrap();
    let mw = media[2].as_float().map(f64::from).unwrap_or_else(|_| media[2].as_i64().unwrap() as f64);
    assert!(mw >= w + 2.0 * (40.0 + crate::output::MARK_LENGTH), "{mw} vs {w}");
}

/// The content stream of page 1 and how many lines it strokes (crop marks are stroked; the
/// guides, photos and text are not).
fn page_content(pdf: &lopdf::Document) -> (Vec<u8>, usize) {
    let bytes = pdf.get_page_content(*pdf.get_pages().get(&1).unwrap());
    let ops = lopdf::content::Content::decode(&bytes).unwrap().operations;
    let strokes = ops.iter().filter(|o| matches!(o.operator.as_str(), "S" | "s")).count();
    (bytes, strokes)
}

/// A package has Cut Guides, not page crop marks: a `crop_marks` flag left on it (saved before
/// Cut Guides, or set on a Single Image and kept when the layout changed) neither draws marks nor
/// enlarges the PDF page.
#[test]
fn a_package_ignores_page_crop_marks() {
    let media_width = |s: &PrintSettings| {
        let (pdf, _, _) = pdf_of(s, &ids(1));
        let first = pdf.get_object(*pdf.get_pages().get(&1).unwrap()).unwrap().as_dict().unwrap();
        let media = first.get(b"MediaBox").unwrap().as_array().unwrap();
        let mw = media[2].as_float().map(f64::from).unwrap_or_else(|_| media[2].as_i64().unwrap() as f64);
        (mw, first.has(b"TrimBox"))
    };
    for name in ["(2) 5×7", "(1) 4×6, (6) 2×3", "Custom Centered"] {
        let mut s = template(name);
        s.options.crop_marks = false;
        let (without, _, _) = pdf_of(&s, &ids(1));
        let (plain, plain_strokes) = page_content(&without);
        s.options.crop_marks = true;
        assert_eq!(media_width(&s).0, 612.0, "{name}: no marks, no extra margin");
        // and no mark strokes: the page's content is the same with the flag as without it
        let (with, _, _) = pdf_of(&s, &ids(1));
        let (marked, marked_strokes) = page_content(&with);
        assert_eq!(marked_strokes, plain_strokes, "{name}: no mark strokes");
        assert!(marked == plain, "{name}: the flag changed what the package page draws");
    }
    let mut single = template("2×2 Cells");
    let (plain, plain_strokes) = page_content(&pdf_of(&single, &ids(1)).0);
    single.options.crop_marks = true;
    assert!(media_width(&single).0 > 612.0 + 40.0, "a Single Image still gets its marks");
    let (marked, marked_strokes) = page_content(&pdf_of(&single, &ids(1)).0);
    assert_eq!(marked_strokes, plain_strokes + 8, "two strokes at each of the four corners");
    assert!(marked != plain);
}

#[test]
fn rgb16_rotation_matches_rgba8() {
    let d = lcc_layout::render::Rgb16 { width: 3, height: 2, data: (0..18).collect() };
    let img = Rgba8::from_fn(3, 2, |x, y| {
        let v = ((y * 3 + x) * 3) as u8;
        [v, v + 1, v + 2, 255]
    });
    for (turns, r) in [(1u8, img.rotate_cw()), (2, img.rotate_180()), (3, img.rotate_180().rotate_cw())] {
        let o = d.rotated(turns);
        assert_eq!((o.width, o.height), (r.width, r.height));
        let flat: Vec<u16> = r.data.iter().flat_map(|p| [u16::from(p[0]), u16::from(p[1]), u16::from(p[2])]).collect();
        assert_eq!(o.data, flat, "turns {turns}");
    }
    let bad = lcc_layout::render::Rgb16 { width: 3, height: 2, data: vec![1] };
    assert_eq!(bad.rotated(1), bad);
}

fn number(o: &lopdf::Object) -> f64 {
    o.as_float().map(f64::from).or_else(|_| o.as_i64().map(|i| i as f64)).unwrap_or(f64::NAN)
}

/// The filled rectangles of a PDF page as (width, height) of their outline.
fn filled_rects(pdf: &lopdf::Document, page: u32) -> Vec<(f64, f64)> {
    let ops = lopdf::content::Content::decode(&pdf.get_page_content(*pdf.get_pages().get(&page).unwrap())).unwrap().operations;
    let (mut pts, mut out): (Vec<(f64, f64)>, Vec<(f64, f64)>) = (Vec::new(), Vec::new());
    for op in ops {
        match op.operator.as_str() {
            "m" => pts = vec![(number(&op.operands[0]), number(&op.operands[1]))],
            "l" => pts.push((number(&op.operands[0]), number(&op.operands[1]))),
            "f" | "f*" => {
                let (x0, x1) = pts.iter().fold((f64::MAX, f64::MIN), |a, p| (a.0.min(p.0), a.1.max(p.0)));
                let (y0, y1) = pts.iter().fold((f64::MAX, f64::MIN), |a, p| (a.0.min(p.1), a.1.max(p.1)));
                out.push((x1 - x0, y1 - y0));
                pts.clear();
            }
            _ => {}
        }
    }
    out
}

/// Cut Guides parity: the guide cells `build` makes are drawn by the PDF as vector rectangles and
/// by the JPEG path as at least one dark pixel wide, in the margin where nothing covers them, at
/// resolutions where a 0.5 pt line would round away.
#[test]
fn cut_guides_are_drawn_by_the_pdf_and_the_jpeg() {
    for guides in [crate::job::CutGuides::Lines, crate::job::CutGuides::CropMarks] {
        let mut s = template("(2) 5×7");
        s.options.cut_guides = guides;
        s.job.dpi = 72.0;
        let doc = s.build(&ids(1)).unwrap();
        let cells: Vec<lcc_layout::Rect> =
            doc.pages[0].cells.iter().filter(|c| matches!(c.kind, lcc_layout::CellKind::Graphic(_))).map(|c| c.rect).collect();
        assert!(!cells.is_empty(), "{guides:?}");
        // PDF: one thin filled rectangle per guide cell
        let (pdf, _, warnings) = pdf_of(&s, &ids(1));
        assert!(warnings.is_empty(), "{warnings:?}");
        let thin = filled_rects(&pdf, 1).into_iter().filter(|(w, h)| (w.min(*h) - 0.5).abs() < 1e-3).count();
        assert_eq!(thin, cells.len(), "{guides:?}: the PDF draws every guide");
        // JPEG at 72 ppi: every guide that lies in the page margin leaves a dark pixel
        let out = to_jpeg(&doc, &s, &Gradient, &ShapedText::new(), &mut |_, _| true).unwrap();
        let img = lcc_codecs::decode(&out.files[0], Default::default()).unwrap().to_srgb8();
        let dark = |x: f32, y: f32| {
            let (cx, cy) = (x.floor() as i32, y.floor() as i32);
            (-1..=1).any(|dy: i32| {
                (-1..=1).any(|dx: i32| {
                    let (px, py) = ((cx + dx).clamp(0, img.width as i32 - 1) as usize, (cy + dy).clamp(0, img.height as i32 - 1) as usize);
                    img.get(px, py)[1] < 170
                })
            })
        };
        let photos: Vec<lcc_layout::Rect> = doc.pages[0].cells.iter().filter(|c| c.as_photo().is_some()).map(|c| c.rect).collect();
        let near_photo = |x: f32, y: f32| photos.iter().any(|r| x > r.x - 3.0 && x < r.right() + 3.0 && y > r.y - 3.0 && y < r.bottom() + 3.0);
        let mut checked = 0;
        for r in &cells {
            for t in 0..=40 {
                let f = t as f32 / 40.0;
                let (x, y) = if r.w > r.h { (r.x + r.w * f, r.y + r.h / 2.0) } else { (r.x + r.w / 2.0, r.y + r.h * f) };
                if near_photo(x, y) || x < 1.0 || y < 1.0 || x > 611.0 || y > 791.0 {
                    continue;
                }
                checked += 1;
                assert!(dark(x, y), "{guides:?}: guide {r:?} is missing from the JPEG at ({x}, {y})");
            }
        }
        assert!(checked > 20, "{guides:?}: only {checked} points of the guides lie clear of the photos");
    }
}

/// A photo with transparency prints over the paper's white: in the composite itself, in a JPEG
/// (`jpeg`, which pages and the PDF's photos go through) and in the PDF's embedded photo.
#[test]
fn transparent_pixels_print_as_paper_white() {
    use crate::output::rgb_over_white;
    let img = Rgba8::from_fn(5, 1, |x, _| [[255, 0, 0, 0], [255, 0, 0, 255], [0, 0, 0, 128], [200, 200, 200, 200], [0, 0, 0, 1]][x]);
    let rgb = rgb_over_white(&img);
    assert_eq!(&rgb[0..3], &[255, 255, 255], "fully transparent");
    assert_eq!(&rgb[3..6], &[255, 0, 0], "opaque");
    assert_eq!(&rgb[6..9], &[127, 127, 127], "half-transparent black over white: 255 · 127 / 255");
    // 54025 / 255 = 211.86: rounded to nearest, not down
    assert_eq!(&rgb[9..12], &[212, 212, 212], "mostly opaque grey");
    assert_eq!(&rgb[12..15], &[254, 254, 254], "almost transparent black");

    // page JPEGs and the PDF's photos: a transparent image comes out white, an opaque one keeps its colour
    let mean = |j: &[u8]| {
        let d = lcc_codecs::decode(j, Default::default()).unwrap().to_srgb8();
        let n = d.data.len() as u32;
        let sum = d.data.iter().fold([0u32; 3], |a, p| [a[0] + u32::from(p[0]), a[1] + u32::from(p[1]), a[2] + u32::from(p[2])]);
        sum.map(|v| v / n)
    };
    let clear = Rgba8::from_fn(16, 16, |_, _| [255, 0, 0, 0]);
    let solid = Rgba8::from_fn(16, 16, |_, _| [255, 0, 0, 255]);
    let white = mean(&crate::output::jpeg(&clear, 95, None).unwrap());
    assert!(white.iter().all(|c| *c >= 250), "{white:?}");
    let red = mean(&crate::output::jpeg(&solid, 95, None).unwrap());
    assert!(red[0] > 240 && red[1] < 15 && red[2] < 15, "{red:?}");
    struct Clear;
    impl PhotoSource for Clear {
        fn image(&self, _photo: &str, _long: usize) -> Result<Rgba8, String> {
            Ok(Rgba8::from_fn(16, 16, |_, _| [255, 0, 0, 0]))
        }
        fn info(&self, _photo: &str) -> PhotoInfo {
            PhotoInfo::default()
        }
    }
    let s = template("1 Large with Stroke");
    let doc = s.build(&ids(1)).unwrap();
    let out = to_pdf(&doc, &s, &Clear, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
    let bytes = &out.files[0];
    let start = bytes.windows(2).position(|v| v == [0xff, 0xd8]).unwrap();
    let end = bytes[start..].windows(2).position(|v| v == [0xff, 0xd9]).unwrap() + start + 2;
    assert!(mean(&bytes[start..end]).iter().all(|c| *c >= 250), "the PDF's photo is white where the source is transparent");
    let pages = to_jpeg(&doc, &s, &Clear, &ShapedText::new(), &mut |_, _| true).unwrap();
    assert!(mean(&pages.files[0]).iter().all(|c| *c >= 250), "the page JPEG too");
}

#[test]
fn print_color_settings_round_trip_and_validate() {
    let mut s = PrintSettings::default();
    s.job.color.profile = Some("/x/printer.icc".into());
    s.job.color.intent = crate::PrintIntent::Relative;
    s.job.color.adjust = true;
    s.job.color.brightness = 20.0;
    let back = PrintSettings::from_json(&s.to_json().unwrap()).unwrap();
    assert_eq!(back, s);
    // older settings without the section still load
    assert!(PrintSettings::from_json(r#"{"job": {"dpi": 300}}"#).unwrap().job.color.black_point_compensation);
    s.job.color.contrast = 500.0;
    assert!(s.validate().is_err());
    s.job.color.contrast = f32::NAN;
    assert!(s.validate().is_err());
}

#[test]
fn spooler_printer_names_get_a_clear_unsupported_error() {
    for name in [r"\\server\Photo Printer", "HP OfficeJet"] {
        let e = crate::ipp::IppUri::parse(name).unwrap_err().to_string();
        assert!(e.contains("spooler") && e.contains("ipp://"), "{e}");
    }
}

#[test]
fn system_printer_names_are_checked_by_platform() {
    use crate::send::{check_printer, is_system_printer};
    for name in [r"\\server\Photo Printer", "HP OfficeJet"] {
        assert!(is_system_printer(name));
        assert_eq!(check_printer(name).is_ok(), lcc_winspool::AVAILABLE, "{name}");
    }
    assert!(!is_system_printer("ipp://host/printers/p") && !is_system_printer("  "));
    assert!(check_printer("ipp://host/printers/p").is_ok());
    assert!(check_printer("ftp://host/p").is_err());
    assert!(check_printer("").is_err());
}

/// Windows: a two-page contact sheet through the spooler into Microsoft Print to PDF's file.
#[test]
fn a_contact_sheet_prints_through_the_windows_spooler() {
    const NAME: &str = "Microsoft Print to PDF";
    if !lcc_winspool::printers().is_ok_and(|l| l.iter().any(|p| p.name == NAME)) {
        lcc_testkit::skip!(System, "no {NAME} printer (Windows only)");
        return;
    }
    let mut s = template("4×5 Contact Sheet");
    s.job.dpi = 60.0;
    s.job.copies = 2;
    let doc = s.build(&ids(21)).unwrap();
    let dir = std::env::temp_dir().join(format!("print-spool-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("sheet.pdf");
    let text = ShapedText::new();
    let mut calls = 0;
    let sent = crate::send::send_to_system_printer(NAME, &doc, &s, &Gradient, &text, &send_opts(), Some(path.clone()), &mut |_, _| {
        calls += 1;
        true
    })
    .unwrap();
    assert_eq!((sent.pages, sent.copies, calls), (2, 2, 2));
    assert!(std::fs::read(&path).unwrap().starts_with(b"%PDF"));
    let e = crate::send::send_to_system_printer(NAME, &doc, &s, &Gradient, &text, &send_opts(), Some(path), &mut |_, _| false);
    assert_eq!(e.unwrap_err(), crate::PrintError::Cancelled);
    // an unknown printer is a clear printer error
    let e = crate::send::send_to_printer("No Such Printer 9c1", &doc, &s, &Gradient, &text, &send_opts(), &mut |_, _| true);
    assert!(matches!(e, Err(crate::PrintError::Ipp(_))), "{e:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A minimal grey (gamma 2.2) printer profile.
fn grey_profile() -> Vec<u8> {
    let d50: Vec<u8> = [0xf6d6u32, 0x1_0000, 0xd32d].iter().flat_map(|v| v.to_be_bytes()).collect();
    let wtpt = [&b"XYZ \0\0\0\0"[..], &d50].concat();
    let trc = [&b"curv\0\0\0\0"[..], &1u32.to_be_bytes(), &[0x02, 0x33, 0, 0]].concat();
    let mut p = vec![0u8; 128];
    p[8..12].copy_from_slice(&0x0210_0000u32.to_be_bytes());
    p[12..24].copy_from_slice(b"prtrGRAYXYZ ");
    p[36..40].copy_from_slice(b"acsp");
    p[68..80].copy_from_slice(&d50);
    p.extend(2u32.to_be_bytes());
    let mut at = 128 + 4 + 2 * 12;
    for (tag, data) in [(b"wtpt", &wtpt), (b"kTRC", &trc)] {
        p.extend_from_slice(tag);
        p.extend(u32::try_from(at).unwrap().to_be_bytes());
        p.extend(u32::try_from(data.len()).unwrap().to_be_bytes());
        at += data.len();
    }
    p.extend(wtpt);
    p.extend(trc);
    let size = u32::try_from(p.len()).unwrap();
    p[..4].copy_from_slice(&size.to_be_bytes());
    p
}

/// The component count in a baseline or progressive JPEG's frame header.
fn jpeg_components(jpeg: &[u8]) -> u8 {
    let at = jpeg.windows(2).position(|w| w == [0xff, 0xc0] || w == [0xff, 0xc2]).expect("a frame header");
    jpeg[at + 9]
}

/// A grey printer profile has one channel: everything tagged with it must hold one channel too.
#[test]
fn a_grey_printer_profile_gives_one_channel_output() {
    let profile = std::sync::Arc::new(grey_profile());
    let job = crate::color::ColorJob::new(&crate::PrintColor::default(), Some(grey_profile())).expect("a grey profile is accepted");
    assert!(job.profile.is_some());
    let mut s = template("2×2 Cells");
    let doc = s.build(&ids(1)).unwrap();
    let out = crate::output::to_jpeg_icc(&doc, &s, &Gradient, &ShapedText::new(), Some(&profile), &mut |_, _| true).unwrap();
    assert_eq!(jpeg_components(&out.files[0]), 1);
    let origin = lcc_codecs::decode(&out.files[0], Default::default()).unwrap().space.origin;
    assert!(matches!(origin, lcc_codecs::SpaceOrigin::IccMatrixTrc | lcc_codecs::SpaceOrigin::IccCms), "{origin:?}");
    for bit16 in [false, true] {
        s.job.color.bit16 = bit16;
        let opt = PdfOptions { photo_profile: Some(profile.clone()), ..PdfOptions::default() };
        let out = to_pdf(&doc, &s, &Deep, &ShapedText::new(), &opt, &mut |_, _| true).unwrap();
        let pdf = lopdf::Document::load_mem(&out.files[0]).unwrap();
        let images = image_streams(&pdf);
        assert_eq!(images.len(), 1, "bit16 {bit16}");
        let resolve = |o: &lopdf::Object| match o {
            lopdf::Object::Reference(r) => pdf.get_object(*r).unwrap().clone(),
            o => o.clone(),
        };
        let cs = resolve(images[0].get(b"ColorSpace").unwrap());
        let icc = resolve(&cs.as_array().unwrap()[1]);
        assert_eq!(icc.as_stream().unwrap().dict.get(b"N").unwrap().as_i64().unwrap(), 1, "bit16 {bit16}");
    }
}

/// A photo of four flat quarters, so that where it was placed can be read off the page.
struct Quarters;
impl PhotoSource for Quarters {
    fn image(&self, _: &str, long: usize) -> Result<Rgba8, String> {
        let long = long.clamp(8, 600);
        let (w, h) = (long, long * 2 / 3);
        Ok(Rgba8::from_fn(w, h, |x, y| [if x < w / 2 { 200 } else { 0 }, if y < h / 2 { 200 } else { 0 }, 40, 255]))
    }
}

/// A zoomed and panned photo shows the same part of itself, in the same place, in the raster and in the PDF: the
/// visible box and where the picture's middle falls in it.
#[test]
fn a_panned_photo_shows_the_same_part_in_the_raster_and_the_pdf() {
    for (zoom, pan) in [(2.0f32, [0.5f32, -0.25f32]), (2.0, [-1.0, 1.0]), (1.5, [0.0, 0.5])] {
        let mut doc = landscape_cell(0, false, zoom);
        if let Some(p) = doc.pages[0].cells[0].as_photo_mut() {
            p.fit = lcc_layout::Fit::Fill;
            p.pan = pan;
        }
        // the raster at 72 ppi: a pixel a point
        let opt = lcc_layout::render::RenderOptions { dpi: 72.0, ..Default::default() };
        let img = lcc_layout::render::render_page(&doc.page, &doc.pages[0], &Quarters, &ShapedText::new(), &opt).unwrap().image;
        let inked: Vec<(usize, usize)> =
            (0..img.height).flat_map(|y| (0..img.width).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y) != [255, 255, 255, 255]).collect();
        let seen = [
            inked.iter().map(|p| p.0).min().unwrap(),
            inked.iter().map(|p| p.1).min().unwrap(),
            inked.iter().map(|p| p.0).max().unwrap() + 1,
            inked.iter().map(|p| p.1).max().unwrap() + 1,
        ]
        .map(|v| v as f64);
        // the first column whose red is off and the first row whose green is off, where the two halves show
        let edge_x = (seen[0] as usize..seen[2] as usize).find(|&x| img.get(x, seen[1] as usize)[0] < 100).map(|x| x as f64);
        let edge_y = (seen[1] as usize..seen[3] as usize).find(|&y| img.get(seen[0] as usize, y)[1] < 100).map(|y| y as f64);

        let out = to_pdf(&doc, &PrintSettings::default(), &Quarters, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
        let pdf = lopdf::Document::load_mem(&out.files[0]).unwrap();
        let bytes = pdf.get_page_content(*pdf.get_pages().get(&1).unwrap());
        let ops = lopdf::content::Content::decode(&bytes).unwrap().operations;
        let num = |o: &lopdf::Object| f64::from(o.as_float().unwrap_or_else(|_| o.as_i64().unwrap() as f32));
        let draw = ops.iter().position(|o| o.operator == "Do").unwrap();
        let clip = ops[..draw].iter().rposition(|o| o.operator == "W").unwrap();
        let start = ops[..clip].iter().rposition(|o| o.operator == "m").unwrap();
        let corners: Vec<(f64, f64)> = ops[start..clip]
            .iter()
            .filter(|o| matches!(o.operator.as_str(), "m" | "l"))
            .map(|o| (num(&o.operands[0]), num(&o.operands[1])))
            .collect();
        let cm = ops[..draw].iter().rev().find(|o| o.operator == "cm").unwrap();
        let [w, h, x, y] = [0, 3, 4, 5].map(|i| num(&cm.operands[i]));
        // PDF y runs up from the bottom of the 100 pt page
        let clipped = [
            corners.iter().map(|c| c.0).fold(f64::MAX, f64::min).max(x),
            100.0 - corners.iter().map(|c| c.1).fold(f64::MIN, f64::max).min(y + h),
            corners.iter().map(|c| c.0).fold(f64::MIN, f64::max).min(x + w),
            100.0 - corners.iter().map(|c| c.1).fold(f64::MAX, f64::min).max(y),
        ];
        for (a, b) in seen.iter().zip(clipped) {
            assert!((a - b).abs() <= 1.0, "zoom {zoom} pan {pan:?}: raster shows {seen:?}, the PDF {clipped:?}");
        }
        for (edge, middle, lo, hi) in [(edge_x, x + w / 2.0, clipped[0], clipped[2]), (edge_y, 100.0 - (y + h / 2.0), clipped[1], clipped[3])] {
            match edge {
                Some(e) if e > lo + 1.0 => assert!((e - middle).abs() <= 1.0, "zoom {zoom} pan {pan:?}: middle at {e} and {middle}"),
                _ => assert!(
                    middle <= lo + 1.0 || middle >= hi - 1.0,
                    "zoom {zoom} pan {pan:?}: the PDF shows the middle at {middle}, the raster doesn't"
                ),
            }
        }
    }
}

/// A layout page may be 1 to 14 400 points; a PDF page is 3 to 14 400 with its bleed and marks. What one takes and
/// the other doesn't is an error that says the size, not a crash or a file.
#[test]
fn a_page_the_pdf_cannot_hold_is_refused_with_its_size() {
    use lcc_layout::{CreationKind, Document, Page, PageLayout, Size};
    let pdf = |side: f32, crop_marks: bool| {
        let mut doc = Document::new(CreationKind::Print, Page::new(Size { w: side, h: side }));
        doc.pages.push(PageLayout::default());
        assert!(doc.validate().is_ok(), "the layout takes {side}");
        let mut s = PrintSettings::default();
        s.options.crop_marks = crop_marks;
        to_pdf(&doc, &s, &Gradient, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true)
    };
    for (side, crop_marks, ok) in [(2.0, false, false), (3.0, false, true), (14_400.0, false, true), (14_400.0, true, false), (1.0, true, true)] {
        match pdf(side, crop_marks) {
            Ok(_) => assert!(ok, "{side} {crop_marks}"),
            Err(e) => {
                let said = e.to_string();
                assert!(!ok && said.contains("3-14400 pt"), "{side} {crop_marks}: {said}");
            }
        }
    }
}

fn one_cell(cell: lcc_layout::Cell) -> lcc_layout::Document {
    use lcc_layout::{CreationKind, Document, Page, PageLayout, Size};
    let mut doc = Document::new(CreationKind::Print, Page::new(Size { w: 100.0, h: 100.0 }));
    doc.pages.push(PageLayout { cells: vec![cell], guides: Vec::new() });
    doc
}

fn photo_cell() -> lcc_layout::Cell {
    let mut cell = lcc_layout::Cell::photo(lcc_layout::Rect::new(10.0, 10.0, 80.0, 80.0));
    if let Some(p) = cell.as_photo_mut() {
        p.photo = Some("x".into());
    }
    cell
}

fn pdf_bytes(doc: &lcc_layout::Document, s: &PrintSettings, photos: &dyn PhotoSource) -> (Vec<u8>, Vec<String>) {
    let out = to_pdf(doc, s, photos, &ShapedText::new(), &PdfOptions::default(), &mut |_, _| true).unwrap();
    (out.files.into_iter().next().unwrap(), out.warnings)
}

#[test]
fn a_16_bit_print_says_which_photos_are_8_bit() {
    let mut s = PrintSettings::default();
    let doc = one_cell(photo_cell());
    let said = |s: &PrintSettings, p: &dyn PhotoSource| pdf_bytes(&doc, s, p).1.iter().any(|w| w.contains("8-bit"));
    assert!(!said(&s, &Gradient), "an 8-bit job says nothing");
    s.job.color.bit16 = true;
    assert!(said(&s, &Gradient));
    assert!(!said(&s, &Deep));
    assert_eq!(Deep.image16_size("x"), Some((6, 4)));
    assert_eq!(Gradient.image16_size("x"), None);
}

#[test]
fn photos_in_a_pdf_are_encoded_at_80_or_better() {
    let doc = one_cell(photo_cell());
    let at = |q: u8| {
        let mut s = PrintSettings::default();
        s.job.jpeg_quality = q;
        let pdf = lopdf::Document::load_mem(&pdf_bytes(&doc, &s, &Gradient).0).unwrap();
        let images: Vec<Vec<u8>> =
            pdf.objects.values().filter_map(|o| o.as_stream().ok()).filter(|s| s.dict.has(b"Width")).map(|s| s.content.clone()).collect();
        assert_eq!(images.len(), 1);
        images.into_iter().next().unwrap()
    };
    assert_eq!(at(10), at(80));
    assert_eq!(at(79), at(80));
    assert_ne!(at(81), at(80));
}

/// The fill and stroke opacities set anywhere in `o` (graphics states are written inside a page's resources).
fn opacities(o: &lopdf::Object, out: &mut Vec<f32>) {
    let dict = match o {
        lopdf::Object::Dictionary(d) => d,
        lopdf::Object::Stream(s) => &s.dict,
        lopdf::Object::Array(a) => return a.iter().for_each(|o| opacities(o, out)),
        _ => return,
    };
    for (k, v) in dict.iter() {
        match (k.as_slice(), v.as_float()) {
            (b"ca" | b"CA", Ok(a)) => out.push(a),
            _ => opacities(v, out),
        }
    }
}

/// What is translucent in the preview is translucent in the PDF.
#[test]
fn translucent_colours_stay_translucent_in_a_pdf() {
    use lcc_layout::{Cell, GraphicCell, Rect, Shape, Stroke};
    let graphic = |alpha: u8, stroke: bool| {
        let colour = [200, 0, 0, alpha];
        one_cell(Cell::graphic(
            Rect::new(10.0, 10.0, 50.0, 50.0),
            GraphicCell { shape: Shape::Rect, fill: (!stroke).then_some(colour), stroke: stroke.then_some(Stroke { width: 4.0, color: colour }) },
        ))
    };
    let alphas = |doc: &lcc_layout::Document| {
        let pdf = lopdf::Document::load_mem(&pdf_bytes(doc, &PrintSettings::default(), &Gradient).0).unwrap();
        let mut found = Vec::new();
        pdf.objects.values().for_each(|o| opacities(o, &mut found));
        found
    };
    for stroke in [false, true] {
        assert!(alphas(&graphic(255, stroke)).is_empty(), "stroke {stroke}");
        assert!(alphas(&graphic(51, stroke)).iter().any(|a| (a - 0.2).abs() < 0.01), "stroke {stroke}");
    }
    let mut background = one_cell(photo_cell());
    background.page.background = [0, 0, 0, 51];
    assert!(alphas(&background).iter().any(|a| (a - 0.2).abs() < 0.01));
}

#[test]
fn bleed_has_its_box_and_the_background_fills_it() {
    let mut doc = one_cell(photo_cell());
    doc.page.background = [0, 0, 0, 255];
    for bleed in [0.0f32, 9.0] {
        doc.page.bleed = bleed;
        let pdf = lopdf::Document::load_mem(&pdf_bytes(&doc, &PrintSettings::default(), &Gradient).0).unwrap();
        let page = pdf.get_object(*pdf.get_pages().get(&1).unwrap()).unwrap().as_dict().unwrap().clone();
        let rect = |k: &[u8]| page.get(k).ok().map(|v| v.as_array().unwrap().iter().map(number).collect::<Vec<f64>>());
        let side = 100.0 + 2.0 * f64::from(bleed);
        assert_eq!(rect(b"MediaBox"), Some(vec![0.0, 0.0, side, side]));
        assert_eq!(rect(b"BleedBox"), (bleed > 0.0).then(|| vec![0.0, 0.0, side, side]), "bleed {bleed}");
        assert!(filled_rects(&pdf, 1).iter().any(|&(w, h)| (w - side).abs() < 0.01 && (h - side).abs() < 0.01), "bleed {bleed}");
    }
}

#[test]
fn a_16_bit_photo_is_scaled_by_averaging() {
    use crate::output::downscale16;
    use lcc_layout::render::Rgb16;
    // 4 × 2, each pixel's red its index times 10, green that plus 1, blue 65535
    let px = |i: u16| [i * 10, i * 10 + 1, 65_535];
    let src = Rgb16 { width: 4, height: 2, data: (0..8).flat_map(px).collect() };
    let small = downscale16(&src, 2);
    assert_eq!((small.width, small.height), (2, 1));
    // pixels 0, 1, 4, 5 then 2, 3, 6, 7; a half rounds up
    assert_eq!(small.data, [25, 26, 65_535, 45, 46, 65_535]);
    let halves = Rgb16 { width: 2, height: 1, data: vec![0, 1, 2, 1, 2, 4] };
    assert_eq!(downscale16(&halves, 1).data, [1, 2, 3]);
    assert_eq!(downscale16(&src, 4), src, "at its own size");
    assert_eq!(downscale16(&src, 5), src);
    assert_eq!(downscale16(&src, 3).width, 3);
}

#[test]
fn jpeg_pages_say_their_resolution_and_lie_on_white() {
    let mut s = PrintSettings::default();
    s.job.dpi = 150.0;
    let doc = one_cell(photo_cell());
    let out = to_jpeg(&doc, &s, &Gradient, &ShapedText::new(), &mut |_, _| true).unwrap();
    let jfif = out.files[0].windows(5).position(|w| w == b"JFIF\0").unwrap();
    // version (2), units (1: per inch), x and y density
    assert_eq!(&out.files[0][jfif + 7..jfif + 12], [1, 0, 150, 0, 150]);
    let see_through = Rgba8::filled(1, 1, [0, 0, 0, 0]);
    assert_eq!(crate::output::rgb_over_white(&see_through), [255, 255, 255]);
    assert_eq!(crate::output::rgb_over_white(&Rgba8::filled(1, 1, [0, 100, 255, 128])), [127, 177, 255]);
}

/// A JPEG page is tagged with the printer profile as a whole, so what is around the photos is converted too.
#[test]
fn jpeg_page_colours_are_put_in_the_printer_profile() {
    use lcc_layout::{Cell, GraphicCell, Rect, Shape};
    let colour = [0, 200, 0, 255];
    let mut doc = one_cell(Cell::graphic(Rect::new(0.0, 0.0, 50.0, 100.0), GraphicCell { shape: Shape::Rect, fill: Some(colour), stroke: None }));
    doc.page.background = colour;
    let s = PrintSettings::default();
    let icc = lcc_codecs::icc::write_named(lcc_codecs::space::NamedSpace::AdobeRgb);
    let converted = {
        let job = crate::color::ColorJob::new(&s.job.color, Some(icc.clone())).unwrap();
        let mut one = Rgba8::filled(1, 1, colour);
        job.apply8(&mut one);
        one.data[0]
    };
    assert!(converted[0] > 60, "the profile moves this colour: {converted:?}");
    // the picture itself, past the headers (which differ by the embedded profile)
    let scan = |doc: &lcc_layout::Document, icc: Option<&[u8]>| {
        let out = crate::output::to_jpeg_icc(doc, &s, &Gradient, &ShapedText::new(), icc, &mut |_, _| true).unwrap();
        let sos = out.files[0].windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        out.files[0][sos..].to_vec()
    };
    let mut by_hand = doc.clone();
    by_hand.page.background = converted;
    by_hand.pages[0] =
        one_cell(Cell::graphic(Rect::new(0.0, 0.0, 50.0, 100.0), GraphicCell { shape: Shape::Rect, fill: Some(converted), stroke: None }))
            .pages
            .remove(0);
    assert_ne!(scan(&doc, None), scan(&by_hand, None));
    assert_eq!(scan(&doc, Some(&icc)), scan(&by_hand, None));
}

/// The same in a PDF: page colours are written as values of the printer profile, like the photos' samples.
#[test]
fn pdf_page_colours_are_put_in_the_printer_profile() {
    let s = PrintSettings::default();
    let icc = lcc_codecs::icc::write_named(lcc_codecs::space::NamedSpace::AdobeRgb);
    let colour = [0, 200, 0, 255];
    let converted = {
        let job = crate::color::ColorJob::new(&s.job.color, Some(icc.clone())).unwrap();
        let mut one = Rgba8::filled(1, 1, colour);
        job.apply8(&mut one);
        one.data[0]
    };
    let mut doc = one_cell(photo_cell());
    doc.page.background = colour;
    let mut by_hand = doc.clone();
    by_hand.page.background = converted;
    let drawn = |doc: &lcc_layout::Document, profile: Option<&[u8]>| {
        let opt = crate::output::PdfOptions { photo_profile: profile.map(|p| std::sync::Arc::new(p.to_vec())), ..Default::default() };
        let out = crate::output::to_pdf(doc, &s, &Gradient, &ShapedText::new(), &opt, &mut |_, _| true).unwrap();
        page_content(&lopdf::Document::load_mem(&out.files[0]).unwrap()).0
    };
    assert_ne!(drawn(&doc, None), drawn(&by_hand, None));
    assert_eq!(drawn(&doc, Some(&icc)), drawn(&by_hand, None));
}

#[test]
fn papers_are_found_by_key_in_any_case_and_named_in_the_info_line() {
    use crate::job::paper;
    let a4 = paper("a4").unwrap();
    assert_eq!(paper(" A4 ").unwrap().key, a4.key);
    assert!(paper("").is_none() && paper("a44").is_none());

    let mut s = PrintSettings::default();
    s.page.size = a4.size;
    let named = |s: &PrintSettings| s.info_line().split(" · ").next().unwrap().to_string();
    assert_eq!(named(&s), a4.label);
    // turned, and within half a point, it is still that paper
    s.page.size = lcc_layout::Size { w: a4.size.h, h: a4.size.w };
    assert_eq!(named(&s), a4.label);
    s.page.size = lcc_layout::Size { w: a4.size.w + 0.4, h: a4.size.h - 0.4 };
    assert_eq!(named(&s), a4.label);
    s.page.size = lcc_layout::Size { w: a4.size.w + 0.6, h: a4.size.h };
    assert_ne!(named(&s), a4.label);
    s.page.size = lcc_layout::Size { w: 72.0, h: 144.0 };
    assert_eq!(named(&s), "1.00 × 2.00 in");
}

/// A JPEG page is written at the job's quality, not the PDF photos' floor.
#[test]
fn jpeg_pages_follow_the_jobs_quality() {
    let doc = one_cell(photo_cell());
    let size = |q: u8| {
        let mut s = PrintSettings::default();
        s.job.jpeg_quality = q;
        to_jpeg(&doc, &s, &Gradient, &ShapedText::new(), &mut |_, _| true).unwrap().files[0].len()
    };
    assert!(size(20) < size(50) && size(50) < size(95));
}

/// What a PDF page draws besides ordinary photos: empty slots, ellipses, borders, zoomed pictures.
#[test]
fn a_pdf_draws_empty_slots_shapes_borders_and_zoom() {
    use lcc_layout::{Cell, GraphicCell, Rect, Shape, Stroke};
    let content = |doc: &lcc_layout::Document| {
        let pdf = lopdf::Document::load_mem(&pdf_bytes(doc, &PrintSettings::default(), &Gradient).0).unwrap();
        let ops = lopdf::content::Content::decode(&pdf.get_page_content(*pdf.get_pages().get(&1).unwrap())).unwrap().operations;
        (pdf, ops)
    };
    let count = |ops: &[lopdf::content::Operation], name: &str| ops.iter().filter(|o| o.operator == name).count();
    let near = |a: f64, b: f64| (a - b).abs() < 0.01;

    // a cell with no photo is a grey slot
    let (pdf, ops) = content(&one_cell(Cell::photo(Rect::new(10.0, 10.0, 80.0, 60.0))));
    assert!(filled_rects(&pdf, 1).iter().any(|&(w, h)| near(w, 80.0) && near(h, 60.0)));
    assert!(ops.iter().any(|o| o.operator == "g" && near(number(&o.operands[0]), 0.8)));

    // an ellipse is curves, and its stroke lies inside its box
    let ellipse = GraphicCell { shape: Shape::Ellipse, fill: None, stroke: Some(Stroke { width: 10.0, color: [0, 0, 0, 255] }) };
    let (_, ops) = content(&one_cell(Cell::graphic(Rect::new(10.0, 10.0, 80.0, 80.0), ellipse)));
    assert_eq!((count(&ops, "c"), count(&ops, "S"), count(&ops, "f")), (4, 1, 0));
    let xs: Vec<f64> = ops.iter().filter(|o| o.operator == "c" || o.operator == "m").map(|o| number(&o.operands[o.operands.len() - 2])).collect();
    let span = xs.iter().fold(f64::MIN, |a, &b| a.max(b)) - xs.iter().fold(f64::MAX, |a, &b| a.min(b));
    assert!(near(span, 70.0), "{span}");

    // a border wider than what shows of the photo is left off
    for (width, drawn) in [(79.0, 1), (80.0, 0), (81.0, 0)] {
        let mut cell = photo_cell();
        if let Some(p) = cell.as_photo_mut() {
            p.stroke = Some(Stroke { width, color: [0, 0, 0, 255] });
            p.fit = lcc_layout::Fit::Fill;
        }
        assert_eq!(count(&content(&one_cell(cell)).1, "S"), drawn, "{width}");
    }

    // zoom grows the picture past its cell, which clips it
    let drawn_width = |zoom: f32| {
        let mut cell = photo_cell();
        if let Some(p) = cell.as_photo_mut() {
            p.zoom = zoom;
        }
        let (_, ops) = content(&one_cell(cell));
        let draw = ops.iter().position(|o| o.operator == "Do").unwrap();
        assert!(ops[..draw].iter().any(|o| o.operator == "W"));
        number(&ops[..draw].iter().rev().find(|o| o.operator == "cm").unwrap().operands[0]).abs()
    };
    assert!(near(drawn_width(2.0), 2.0 * drawn_width(1.0)));
}
