//! Book export: one PDF (covers + pages, spreads as single pages) or one JPEG per page, at the
//! book's resolution, JPEG quality and sharpening.
//!
//! PDF: bleed in the media box, trim in the trim box; each page's photos, backgrounds and
//! graphics are one sRGB JPEG with the ICC profile attached; text is vector with fonts embedded
//! as subsets, at the style's opacity, with manual kerning applied.

use lcc_layout::render::PhotoSource;
use lcc_raster::Rgba8;
use lcc_text::TextEngine;

use crate::render::{Options, export_dims, layout_item, render_page, text_items};
use crate::{Book, BookError, PageRef, Result, Sharpening};

/// Called before each page with (done, total); `false` cancels.
pub type Progress<'a> = &'a mut dyn FnMut(usize, usize) -> bool;

/// Radius (pixels) of the unsharp mask's box blur at `ppi`: 1 at 72, 2 at 360, 3 at 600 and over.
/// Rounded from `ppi / 240`, so the physical radius grows with the resolution.
fn sharpen_radius(ppi: u32) -> usize {
    ((ppi as f32 / 240.0).round() as usize).clamp(1, 3)
}

/// Unsharp mask per level; radius scales with resolution. Works in place on a row ring (`2r + 1`
/// blurred rows), not a blurred copy of the page, so its memory is `O(width)`, not `O(pixels)`.
pub fn sharpen(img: &mut Rgba8, level: Sharpening, ppi: u32) {
    let amount = match level {
        Sharpening::Off => return,
        Sharpening::Low => 0.35,
        Sharpening::Standard => 0.7,
        Sharpening::High => 1.1,
    };
    let r = sharpen_radius(ppi);
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 || img.data.len() != w.saturating_mul(h) {
        return;
    }
    let slots = 2 * r + 1;
    let mut ring = vec![[0f32; 3]; w.saturating_mul(slots)];
    // Horizontal box blur of source row `y` into its ring slot (row `y` is still unmodified: rows are
    // sharpened in increasing order and a row is blurred before the sharpening reaches it).
    let blur_row = |data: &[[u8; 4]], ring: &mut [[f32; 3]], y: usize| {
        let (Some(src), Some(dst)) = (data.get(y * w..(y + 1) * w), ring.get_mut((y % slots) * w..(y % slots + 1) * w)) else { return };
        for (x, o) in dst.iter_mut().enumerate() {
            let (x0, x1) = (x.saturating_sub(r), (x + r).min(w - 1));
            let mut s = [0f32; 3];
            for p in src.get(x0..=x1).unwrap_or(&[]) {
                (0..3).for_each(|k| s[k] += f32::from(p[k]));
            }
            let n = (x1 - x0 + 1) as f32;
            *o = s.map(|v| v / n);
        }
    };
    let mut next = 0; // first row not blurred yet
    for y in 0..h {
        let (y0, y1) = (y.saturating_sub(r), (y + r).min(h - 1));
        while next <= y1 {
            blur_row(&img.data, &mut ring, next);
            next += 1;
        }
        let n = (y1 - y0 + 1) as f32;
        let Some(row) = img.data.get_mut(y * w..(y + 1) * w) else { return };
        for (x, o) in row.iter_mut().enumerate() {
            let mut s = [0f32; 3];
            for yy in y0..=y1 {
                let p = ring.get((yy % slots) * w + x).copied().unwrap_or_default();
                (0..3).for_each(|k| s[k] += p[k]);
            }
            for k in 0..3 {
                let v = f32::from(o[k]);
                o[k] = (v + (v - s[k] / n) * amount).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// `img` as a JPEG (alpha dropped: a book page is opaque) at `quality`, tagged `ppi` and, when given,
/// with the ICC profile.
fn jpeg(img: &Rgba8, quality: u8, ppi: u32, icc: Option<&[u8]>) -> Result<Vec<u8>> {
    let e = lcc_codecs::EncodeImage::rgba8(img);
    let meta = lcc_codecs::EncodeMeta { icc, ppi: u16::try_from(ppi).ok(), ..Default::default() };
    lcc_codecs::encode_jpeg(&e, quality.clamp(1, 100), lcc_codecs::ChromaSubsampling::S444, &meta).map_err(|e| BookError::Export(e.to_string()))
}

fn srgb_icc() -> Vec<u8> {
    lcc_codecs::icc::write_named(lcc_codecs::NamedSpace::Srgb)
}

/// Page file-name suffix: `cover`, `001`…, `back`.
pub fn page_suffix(r: PageRef) -> String {
    match r {
        PageRef::Front => "cover".into(),
        PageRef::Back => "back".into(),
        PageRef::Page(i) => format!("{:03}", i + 1),
    }
}

/// Stops an export whose photo source lost something ([`PhotoSource::failure`]): a page drawn
/// with a grey slot and a warning would be wrong in a file nobody reviews.
fn source_ok(photos: &dyn PhotoSource) -> Result<()> {
    match photos.failure() {
        Some(why) => Err(BookError::Export(why)),
        None => Ok(()),
    }
}

fn check(book: &Book, bleed: bool) -> Result<Vec<PageRef>> {
    book.validate()?;
    // before any photo is read: a page that cannot be rendered fails the export now, not on its first page
    export_dims(book, bleed)?;
    let pages = book.all_pages();
    if book.pages.is_empty() {
        return Err(BookError::Export("the book has no pages".into()));
    }
    Ok(pages)
}

/// One JPEG per page, each handed to `sink` as `(suffix, bytes)` as soon as it is made, so a host
/// can write it out and drop it: only one page's JPEG is held at a time. `sink` failing stops the export.
pub fn export_jpegs_to(
    book: &Book,
    photos: &dyn PhotoSource,
    engine: &mut TextEngine,
    progress: Progress,
    sink: &mut dyn FnMut(String, Vec<u8>) -> Result<()>,
) -> Result<()> {
    let pages = check(book, false)?;
    let s = &book.settings;
    let icc = srgb_icc();
    for (i, r) in pages.iter().enumerate() {
        if !progress(i, pages.len()) {
            return Err(BookError::Export("cancelled".into()));
        }
        let mut img = render_page(book, *r, photos, engine, &Options { dpi: s.resolution as f32, ..Options::default() })?.image;
        source_ok(photos)?;
        sharpen(&mut img, s.sharpening, s.resolution);
        sink(page_suffix(*r), jpeg(&img, s.jpeg_quality, s.resolution, Some(&icc))?)?;
    }
    Ok(())
}

/// One JPEG per page as `(suffix, bytes)`; every page is held until the last is made (use
/// [`export_jpegs_to`] to write them as they come).
pub fn export_jpegs(book: &Book, photos: &dyn PhotoSource, engine: &mut TextEngine, progress: Progress) -> Result<Vec<(String, Vec<u8>)>> {
    let mut out = Vec::new();
    export_jpegs_to(book, photos, engine, progress, &mut |name, bytes| {
        out.push((name, bytes));
        Ok(())
    })?;
    Ok(out)
}

pub fn export_pdf(book: &Book, photos: &dyn PhotoSource, engine: &mut TextEngine, progress: Progress) -> Result<Vec<u8>> {
    let pages = check(book, true)?;
    let s = &book.settings;
    let icc = std::sync::Arc::new(srgb_icc());
    let trim = book.trim();
    let bleed = f64::from(s.bleed);
    let (pw, ph) = (f64::from(trim.w) + 2.0 * bleed, f64::from(trim.h) + 2.0 * bleed);
    let mut doc = lcc_pdf::Document::new();
    doc.metadata.title = Some(book.name.clone()).filter(|n| !n.is_empty());
    if !s.paper.is_empty() {
        doc.metadata.subject = Some(format!("Paper: {}", s.paper));
    }
    let perr = |e: lcc_pdf::PdfError| BookError::Export(e.to_string());
    for (i, r) in pages.iter().enumerate() {
        if !progress(i, pages.len()) {
            return Err(BookError::Export("cancelled".into()));
        }
        let mut img =
            render_page(book, *r, photos, engine, &Options { dpi: s.resolution as f32, bleed: true, text: false, ..Options::default() })?.image;
        source_ok(photos)?;
        sharpen(&mut img, s.sharpening, s.resolution);
        // no ICC on the JPEG itself: the PDF image dictionary carries the profile
        let bytes = jpeg(&img, s.jpeg_quality, s.resolution, None)?;
        let id = doc.add_image(lcc_pdf::Image::jpeg(bytes, lcc_pdf::ColorSpace::Icc { profile: icc.clone(), components: 3 })).map_err(perr)?;
        let mut page = lcc_pdf::Page::new(pw, ph);
        page.image(id, lcc_pdf::Rect::new(0.0, 0.0, pw, ph));
        if bleed > 0.0 {
            page.bleed = Some(lcc_pdf::Rect::new(0.0, 0.0, pw, ph));
            page.trim = Some(lcc_pdf::Rect::new(bleed, bleed, f64::from(trim.w), f64::from(trim.h)));
        }
        for item in text_items(book, *r, photos, false) {
            let placed = layout_item(engine, &item, 72.0);
            let rect =
                lcc_pdf::Rect::new(f64::from(item.rect.x) + bleed, f64::from(item.rect.y) + bleed, f64::from(item.rect.w), f64::from(item.rect.h));
            crate::text::draw_pdf(&mut page, &placed, rect);
        }
        doc.push_page(page).map_err(perr)?;
    }
    doc.to_bytes().map_err(perr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CellContent;

    struct Solid;
    impl PhotoSource for Solid {
        fn image(&self, _: &str, _: usize) -> std::result::Result<Rgba8, String> {
            Ok(Rgba8::from_fn(64, 48, |x, _| if x < 32 { [200, 30, 30, 255] } else { [30, 30, 200, 255] }))
        }
    }

    fn book() -> Book {
        let mut b = Book::default();
        b.settings.resolution = 72;
        b.settings.size = crate::BookSize::SmallSquare;
        crate::auto::auto_layout(&mut b, &["a".into(), "b".into(), "c".into()], &crate::auto::builtin_presets()[2]).unwrap();
        if let CellContent::Text { text, .. } = &mut b.front.cells[1].content {
            *text = "Summer".into();
        }
        b
    }

    #[test]
    fn pdf_has_cover_pages_and_text() {
        let b = book();
        let mut e = TextEngine::new();
        let mut calls = 0;
        let pdf = export_pdf(&b, &Solid, &mut e, &mut |_, _| {
            calls += 1;
            true
        })
        .unwrap();
        assert!(pdf.starts_with(b"%PDF-"));
        assert_eq!(calls, b.pages.len() + 2);
        let s = String::from_utf8_lossy(&pdf);
        assert!(s.contains(&format!("/Count {}", b.pages.len() + 2)), "page count");
        assert!(s.contains("/TrimBox") && s.contains("/FontFile"));
        assert!(export_pdf(&b, &Solid, &mut e, &mut |_, _| false).is_err());
        assert!(export_pdf(&Book::default(), &Solid, &mut e, &mut |_, _| true).is_err());
    }

    #[test]
    fn jpegs_one_per_page() {
        let mut b = book();
        b.settings.cover = crate::CoverType::None;
        let mut e = TextEngine::new();
        let out = export_jpegs(&b, &Solid, &mut e, &mut |_, _| true).unwrap();
        assert_eq!(out.len(), b.pages.len());
        assert_eq!(out[0].0, "001");
        assert!(out.iter().all(|(_, j)| j.starts_with(&[0xFF, 0xD8])));
    }

    #[test]
    fn sharpen_is_safe_and_increases_contrast() {
        let mut img = Rgba8::from_fn(9, 9, |x, _| if x < 4 { [100, 100, 100, 255] } else { [150, 150, 150, 255] });
        sharpen(&mut img, Sharpening::High, 240);
        assert!(img.get(3, 4)[0] < 100 && img.get(4, 4)[0] > 150);
        let mut empty = Rgba8::new(0, 0);
        sharpen(&mut empty, Sharpening::High, 600);
    }

    /// A vertical step edge between columns 9 and 10 of a 20×6 image.
    fn step() -> Rgba8 {
        Rgba8::from_fn(20, 6, |x, _| if x < 10 { [100, 100, 100, 255] } else { [150, 150, 150, 255] })
    }

    fn changed_columns(a: &Rgba8, b: &Rgba8) -> usize {
        (0..a.width).filter(|&x| (0..a.height).any(|y| a.get(x, y) != b.get(x, y))).count()
    }

    #[test]
    fn sharpen_off_changes_nothing_and_a_short_buffer_is_left_alone() {
        let before = step();
        let mut img = step();
        sharpen(&mut img, Sharpening::Off, 240);
        assert_eq!(img, before);
        // a buffer that does not match width × height is not touched (and does not panic)
        let mut bad = Rgba8 { width: 4, height: 4, data: vec![[9, 9, 9, 255]; 5] };
        sharpen(&mut bad, Sharpening::High, 240);
        assert_eq!(bad.data, vec![[9, 9, 9, 255]; 5]);
    }

    #[test]
    fn sharpen_levels_rise_and_alpha_is_kept() {
        let overshoot = |level| {
            let mut img = step();
            sharpen(&mut img, level, 240);
            assert!(img.data.iter().all(|p| p[3] == 255), "alpha untouched");
            100 - i32::from(img.get(9, 2)[0])
        };
        let (low, std, high) = (overshoot(Sharpening::Low), overshoot(Sharpening::Standard), overshoot(Sharpening::High));
        assert!(0 < low && low < std && std < high, "{low} {std} {high}");
    }

    #[test]
    fn sharpen_radius_follows_resolution_at_its_rounding_boundaries() {
        // round(ppi / 240) clamped to 1..=3: 0.5 and 1.5 and 2.5 round up
        for (ppi, r) in [(0, 1), (72, 1), (119, 1), (120, 1), (359, 1), (360, 2), (599, 2), (600, 3), (1200, 3)] {
            assert_eq!(sharpen_radius(ppi), r, "{ppi} ppi");
        }
        // the radius is the width of the sharpened band on each side of an edge
        for (ppi, r) in [(72u32, 1usize), (360, 2), (600, 3)] {
            let mut img = step();
            sharpen(&mut img, Sharpening::High, ppi);
            assert_eq!(changed_columns(&step(), &img), 2 * r, "{ppi} ppi");
        }
    }

    /// The blur-a-copy unsharp mask the in-place row-ring version replaced.
    fn sharpen_reference(img: &mut Rgba8, amount: f32, r: usize) {
        let (w, h) = (img.width, img.height);
        let mut tmp = vec![[0f32; 3]; w * h];
        for y in 0..h {
            for x in 0..w {
                let (x0, x1) = (x.saturating_sub(r), (x + r).min(w - 1));
                let mut s = [0f32; 3];
                for xx in x0..=x1 {
                    (0..3).for_each(|k| s[k] += f32::from(img.data[y * w + xx][k]));
                }
                tmp[y * w + x] = s.map(|v| v / (x1 - x0 + 1) as f32);
            }
        }
        let mut out = img.data.clone();
        for y in 0..h {
            let (y0, y1) = (y.saturating_sub(r), (y + r).min(h - 1));
            for x in 0..w {
                let mut s = [0f32; 3];
                for yy in y0..=y1 {
                    (0..3).for_each(|k| s[k] += tmp[yy * w + x][k]);
                }
                for k in 0..3 {
                    let v = f32::from(out[y * w + x][k]);
                    out[y * w + x][k] = (v + (v - s[k] / (y1 - y0 + 1) as f32) * amount).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        img.data = out;
    }

    #[test]
    fn sharpen_in_place_matches_the_blur_a_copy_mask() {
        for (w, h) in [(1, 1), (2, 5), (7, 1), (17, 11), (3, 40)] {
            for (level, amount) in [(Sharpening::Low, 0.35), (Sharpening::Standard, 0.7), (Sharpening::High, 1.1)] {
                for (ppi, r) in [(72, 1), (360, 2), (600, 3)] {
                    let src = Rgba8::from_fn(w, h, |x, y| {
                        let v = ((x * 37 + y * 91 + x * y * 13) % 256) as u8;
                        [v, v.wrapping_mul(3), 255 - v, 200]
                    });
                    let (mut a, mut b) = (src.clone(), src);
                    sharpen(&mut a, level, ppi);
                    sharpen_reference(&mut b, amount, r);
                    assert_eq!(a, b, "{w}×{h} {level:?} {ppi} ppi");
                }
            }
        }
    }

    /// Facts read from a JPEG's markers: `(width, height)`, JFIF `(units, x density)`, the ICC payload.
    fn jpeg_facts(b: &[u8]) -> ((usize, usize), (u8, u16), Vec<u8>) {
        assert!(b.starts_with(&[0xFF, 0xD8]), "SOI");
        let (mut size, mut density, mut icc) = ((0, 0), (0, 0), Vec::new());
        let mut i = 2;
        while i + 4 <= b.len() && b[i] == 0xFF {
            let m = b[i + 1];
            let len = usize::from(b[i + 2]) << 8 | usize::from(b[i + 3]);
            let seg = &b[i + 4..(i + 2 + len).min(b.len())];
            match m {
                0xE0 if seg.starts_with(b"JFIF\0") => density = (seg[7], u16::from(seg[8]) << 8 | u16::from(seg[9])),
                0xE2 if seg.starts_with(b"ICC_PROFILE\0") => icc.extend_from_slice(&seg[14..]),
                0xC0..=0xC2 => size = (usize::from(seg[3]) << 8 | usize::from(seg[4]), usize::from(seg[1]) << 8 | usize::from(seg[2])),
                _ => {}
            }
            if m == 0xDA {
                break;
            }
            i += 2 + len;
        }
        (size, density, icc)
    }

    #[test]
    fn page_jpegs_carry_the_books_resolution_quality_and_srgb_profile() {
        let mut b = book();
        b.settings.cover = crate::CoverType::None;
        let mut e = TextEngine::new();
        let srgb = srgb_icc();
        let trim = b.trim();
        let mut sizes = Vec::new();
        for ppi in [144u32, 288] {
            b.settings.resolution = ppi;
            for q in [30u8, 95] {
                b.settings.jpeg_quality = q;
                let out = export_jpegs(&b, &Solid, &mut e, &mut |_, _| true).unwrap();
                let (dims, density, icc) = jpeg_facts(&out[0].1);
                let want = ((trim.w * ppi as f32 / 72.0).round() as usize, (trim.h * ppi as f32 / 72.0).round() as usize);
                assert_eq!(dims, want, "{ppi} ppi is {want:?} px for a {}×{} pt page", trim.w, trim.h);
                assert_eq!(density, (1, ppi as u16), "JFIF dots per inch");
                assert_eq!(icc, srgb, "the sRGB profile is attached");
                sizes.push((ppi, q, out[0].1.len()));
            }
        }
        for ppi in [144u32, 288] {
            let size = |q| sizes.iter().find(|s| s.0 == ppi && s.1 == q).unwrap().2;
            assert!(size(30) < size(95), "quality reaches the encoder at {ppi} ppi: {sizes:?}");
        }
    }

    #[test]
    fn both_exports_apply_the_sharpening_setting() {
        let mut b = book();
        b.settings.cover = crate::CoverType::None;
        let mut e = TextEngine::new();
        let mut run = |sharpening| {
            b.settings.sharpening = sharpening;
            let jpegs = export_jpegs(&b, &Solid, &mut e, &mut |_, _| true).unwrap();
            let pdf = export_pdf(&b, &Solid, &mut e, &mut |_, _| true).unwrap();
            (jpegs.into_iter().map(|j| j.1).collect::<Vec<_>>(), pdf)
        };
        let (off_j, off_p) = run(Sharpening::Off);
        let (high_j, high_p) = run(Sharpening::High);
        assert_ne!(off_j, high_j, "JPEG pages differ with sharpening");
        assert_ne!(off_p, high_p, "PDF page images differ with sharpening");
        assert_eq!(run(Sharpening::Off), (off_j, off_p), "an export is repeatable");
    }

    struct Counting(std::cell::Cell<usize>);
    impl PhotoSource for Counting {
        fn image(&self, _: &str, _: usize) -> std::result::Result<Rgba8, String> {
            self.0.set(self.0.get() + 1);
            Ok(Rgba8::filled(8, 8, [1, 2, 3, 255]))
        }
    }

    #[test]
    fn a_page_over_the_pixel_cap_fails_before_any_photo_is_read() {
        let mut b = book();
        // 40 × 40 in at 600 ppi is 24000 × 24000 = 576 MP, over the 400 MP cap
        b.settings.size = crate::BookSize::Custom { w: 40.0, h: 40.0 };
        b.settings.resolution = 600;
        let src = Counting(std::cell::Cell::new(0));
        let mut e = TextEngine::new();
        let mut started = 0;
        let err = export_pdf(&b, &src, &mut e, &mut |_, _| {
            started += 1;
            true
        })
        .unwrap_err()
        .to_string();
        assert!(err.contains("too large"), "{err}");
        assert!(
            export_jpegs(&b, &src, &mut e, &mut |_, _| {
                started += 1;
                true
            })
            .is_err()
        );
        assert_eq!(started, 0, "no page was started");
        assert_eq!(src.0.get(), 0, "no photo was read for a page that cannot render");
        // the same book at a lower resolution is accepted by the pre-flight (its dims are within the cap)
        b.settings.resolution = 300;
        assert!(export_dims(&b, true).is_ok());
    }

    /// Fails once it has been asked for `after` photos, as a source that lost its scratch file does.
    struct Failing {
        asked: std::cell::Cell<usize>,
        after: usize,
    }
    impl PhotoSource for Failing {
        fn image(&self, _: &str, _: usize) -> std::result::Result<Rgba8, String> {
            self.asked.set(self.asked.get() + 1);
            Ok(Rgba8::filled(8, 8, [1, 2, 3, 255]))
        }
        fn failure(&self) -> Option<String> {
            (self.asked.get() > self.after).then(|| "the scratch file was lost".to_string())
        }
    }

    #[test]
    fn a_source_that_lost_something_stops_both_exports_with_its_reason() {
        let mut b = book();
        b.settings.cover = crate::CoverType::None;
        let mut e = TextEngine::new();
        let new = || Failing { asked: std::cell::Cell::new(0), after: 1 };
        let err = export_pdf(&b, &new(), &mut e, &mut |_, _| true).unwrap_err().to_string();
        assert!(err.contains("scratch file was lost"), "{err}");
        let mut written = 0;
        let r = export_jpegs_to(&b, &new(), &mut e, &mut |_, _| true, &mut |_, _| {
            written += 1;
            Ok(())
        });
        assert!(r.unwrap_err().to_string().contains("scratch file was lost"));
        assert_eq!(written, 1, "the page made before the loss is the only one handed out");
        // a healthy source is not stopped
        assert!(export_pdf(&b, &Failing { asked: std::cell::Cell::new(0), after: usize::MAX }, &mut e, &mut |_, _| true).is_ok());
    }

    #[test]
    fn jpegs_stream_to_a_sink_and_a_failing_sink_stops_the_export() {
        let mut b = book();
        b.settings.cover = crate::CoverType::None;
        let mut e = TextEngine::new();
        let mut names = Vec::new();
        export_jpegs_to(&b, &Solid, &mut e, &mut |_, _| true, &mut |n, _| {
            names.push(n);
            Ok(())
        })
        .unwrap();
        assert_eq!(names.len(), b.pages.len());
        let mut seen = 0;
        let r = export_jpegs_to(&b, &Solid, &mut e, &mut |_, _| true, &mut |_, _| {
            seen += 1;
            Err(BookError::Export("disk full".into()))
        });
        assert!(r.is_err());
        assert_eq!(seen, 1, "no page is made after the sink failed");
    }
}
