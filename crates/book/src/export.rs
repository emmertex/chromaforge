//! Book export: one PDF (covers + pages, spreads as single pages) or one JPEG per page, at the
//! book's resolution, JPEG quality and sharpening.
//!
//! PDF: bleed in the media box, trim in the trim box; each page's photos, backgrounds and
//! graphics are one sRGB JPEG with the ICC profile attached; text is vector with fonts embedded
//! as subsets, at the style's opacity, with manual kerning applied.

use lcc_layout::render::PhotoSource;
use lcc_raster::{Rgba8, SharpenMedium, SharpenStrength};
use lcc_text::TextEngine;

use crate::render::{Options, export_dims, layout_item, render_page, text_items};
use crate::{Book, BookError, PageRef, Result, Sharpening};

/// Called before each page with (done, total); `false` cancels.
pub use lcc_layout::render::Progress;

/// The resolution the book's sharpening radius is defined at: a 300 ppi page gets the Glossy medium's own radius.
const SHARPEN_REFERENCE_PPI: f32 = 300.0;

/// The mask radius, in page pixels, of the book's output sharpening at `ppi`. The engine's kernel takes its radius in
/// output pixels and has no notion of resolution, so the book defines the rule: the Glossy medium's radius
/// (a book is print) at the 300 ppi reference, growing in proportion to the resolution (the same physical blur), and never
/// under the Screen medium's radius, so a low-resolution book does not get a sub-pixel kernel that does nothing.
/// `max(0.8 × ppi / 300, 0.7)`: 0.7 up to 263 ppi (240 ppi: 0.7), 0.8 at 300, 1.6 at 600, 3.2 at 1200.
pub fn sharpen_sigma_px(ppi: u32) -> f32 {
    let glossy = SharpenMedium::Glossy.params().0;
    (glossy * ppi as f32 / SHARPEN_REFERENCE_PPI).max(SharpenMedium::Screen.params().0)
}

/// The mask amount of a [`Sharpening`] level, or `None` for [`Sharpening::Off`]: the Glossy medium's base amount times
/// the level's strength ([`SharpenStrength`]: Low 0.5, Standard 1.0, High 1.6).
fn sharpen_amount(level: Sharpening) -> Option<f32> {
    let strength = match level {
        Sharpening::Off => return None,
        Sharpening::Low => SharpenStrength::Low,
        Sharpening::Standard => SharpenStrength::Standard,
        Sharpening::High => SharpenStrength::High,
    };
    Some(SharpenMedium::Glossy.params().1 * strength.factor())
}

/// The output sharpening of a page of `w × h` pixels at `ppi`, for budgeting memory: the most bytes
/// [`sharpen`] holds beyond the page itself (none for [`Sharpening::Off`]). Constant in the page's height past one
/// band of about half a megapixel ([`lcc_raster::sharpen_working_bytes`]).
pub fn sharpen_working_bytes(w: usize, h: usize, level: Sharpening, ppi: u32) -> usize {
    if level == Sharpening::Off { 0 } else { lcc_raster::sharpen_working_bytes(w, h, sharpen_sigma_px(ppi)) }
}

/// The page's output sharpening at `ppi`: the engine's output sharpening kernel (`lcc_raster::sharpen`, the one every
/// export uses), so a book is sharpened like any other export: an unsharp mask on luma only (no colour fringes), with
/// its overshoot limited to a tenth of the local range (no halos), alpha kept. The Glossy medium (a book is print) at
/// the level's strength ([`Sharpening::Low`], [`Sharpening::Standard`], [`Sharpening::High`]: Low 0.5, Standard 1.0, High
/// 1.6 of the base amount); [`Sharpening::Off`] leaves `img` alone. The mask radius follows the resolution
/// ([`sharpen_sigma_px`]). It works in bands of about half a megapixel with a margin of the mask's reach, not on a float copy
/// of the page, so its memory is [`sharpen_working_bytes`] however big the page is, and the result is the same as
/// sharpening the whole page at once. A page under 3 pixels either way, or whose data is not its size, is left alone.
pub fn sharpen(img: &mut Rgba8, level: Sharpening, ppi: u32) {
    if let Some(k) = sharpen_amount(level) {
        lcc_raster::sharpen_rgba8_in_place(img, lcc_raster::SRGB_LUMA, sharpen_sigma_px(ppi), k);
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

    /// A vertical step edge between columns 9 and 10 of a 20×6 image, grey 100 to 150.
    fn step() -> Rgba8 {
        Rgba8::from_fn(20, 6, |x, _| if x < 10 { [100, 100, 100, 255] } else { [150, 150, 150, 255] })
    }

    fn changed_columns(a: &Rgba8, b: &Rgba8) -> usize {
        (0..a.width).filter(|&x| (0..a.height).any(|y| a.get(x, y) != b.get(x, y))).count()
    }

    #[test]
    fn sharpen_off_changes_nothing_and_a_hostile_buffer_is_left_alone() {
        let before = step();
        let mut img = step();
        sharpen(&mut img, Sharpening::Off, 240);
        assert_eq!(img, before);
        // a buffer that does not match width × height is not touched (and does not panic)
        let mut bad = Rgba8 { width: 4, height: 4, data: vec![[9, 9, 9, 255]; 5] };
        sharpen(&mut bad, Sharpening::High, 240);
        assert_eq!(bad.data, vec![[9, 9, 9, 255]; 5]);
        // pages under 3 pixels either way, at any resolution, including a resolution of 0 and an absurd one
        for (w, h) in [(0, 0), (1, 1), (2, 7), (7, 2), (0, 5)] {
            for ppi in [0, 72, 600, u32::MAX] {
                let mut tiny = Rgba8 { width: w, height: h, data: vec![[50, 60, 70, 255]; w * h] };
                sharpen(&mut tiny, Sharpening::High, ppi);
                assert_eq!(tiny.data, vec![[50, 60, 70, 255]; w * h], "{w}x{h} at {ppi} ppi");
            }
        }
        // an absurd resolution on a real page still finishes and keeps the page's size
        let mut img = step();
        sharpen(&mut img, Sharpening::High, u32::MAX);
        assert_eq!((img.width, img.height, img.data.len()), (20, 6, 120));
    }

    /// A soft pattern (a grey wave of 12 pixels, 60 levels high): the overshoot limit holds a hard edge to the same few
    /// levels at every strength, but a soft one is sharpened by what the strength and the radius ask for.
    fn wave() -> Rgba8 {
        Rgba8::from_fn(48, 8, |x, _| {
            let v = (128.0 + 60.0 * (x as f32 * std::f32::consts::TAU / 12.0).sin()).round() as u8;
            [v, v, v, 255]
        })
    }

    /// The total change `level` makes to [`wave`] at `ppi`.
    fn change(level: Sharpening, ppi: u32) -> u32 {
        let src = wave();
        let mut img = src.clone();
        sharpen(&mut img, level, ppi);
        assert!(img.data.iter().all(|p| p[3] == 255), "alpha untouched");
        img.data.iter().zip(&src.data).map(|(a, b)| u32::from(a[0].abs_diff(b[0]))).sum()
    }

    #[test]
    fn sharpen_levels_rise_and_alpha_is_kept() {
        let (low, std, high) = (change(Sharpening::Low, 300), change(Sharpening::Standard, 300), change(Sharpening::High, 300));
        assert!(0 < low && low < std && std < high, "{low} {std} {high}");
        // alpha that is not opaque is kept as it is, not sharpened or premultiplied
        let mut img = Rgba8::from_fn(20, 6, |x, y| if x < 10 { [100, 100, 100, (y * 40) as u8] } else { [150, 150, 150, 7] });
        let alpha: Vec<u8> = img.data.iter().map(|p| p[3]).collect();
        sharpen(&mut img, Sharpening::High, 300);
        assert_eq!(img.data.iter().map(|p| p[3]).collect::<Vec<_>>(), alpha);
    }

    /// The old per-channel mask moved a pure change of hue (equal luma) by a lot at every channel, which showed as a
    /// coloured rim; the luma-only kernel has no luma step to sharpen there.
    #[test]
    fn a_pure_chroma_edge_is_not_sharpened() {
        // 0.2126 r + 0.7152 g + 0.0722 b: 121.26 against 121.46
        let (a, b) = ([200u8, 100, 100, 255], [100u8, 130, 100, 255]);
        let src = Rgba8::from_fn(24, 8, |x, _| if x < 12 { a } else { b });
        let mut img = src.clone();
        sharpen(&mut img, Sharpening::High, 300);
        let moved = img.data.iter().zip(&src.data).map(|(p, q)| (0..3).map(|c| p[c].abs_diff(q[c])).max().unwrap_or(0)).max().unwrap_or(0);
        assert!(moved <= 1, "a chroma-only edge moved by {moved}");
        // …while the same step in luma is sharpened
        let mut luma_edge = Rgba8::from_fn(24, 8, |x, _| if x < 12 { [100, 100, 100, 255] } else { [160, 160, 160, 255] });
        let before = luma_edge.clone();
        sharpen(&mut luma_edge, Sharpening::High, 300);
        assert!(changed_columns(&before, &luma_edge) > 0);
        // a luma change moves the three channels together: no colour appears on a grey edge
        assert!(luma_edge.data.iter().all(|p| p[0] == p[1] && p[1] == p[2]));
    }

    /// The old mask (a box blur, no limit) drew a rim 18 levels past the dark side of this edge at High, 240 ppi;
    /// the kernel keeps every value within a tenth of the edge's height (5 of 50) of the two sides.
    #[test]
    fn a_hard_edge_is_sharpened_without_a_halo() {
        for (level, ppi) in [(Sharpening::High, 240), (Sharpening::High, 600), (Sharpening::High, 1200), (Sharpening::Standard, 300)] {
            let mut img = step();
            sharpen(&mut img, level, ppi);
            let (lo, hi) = img.data.iter().fold((255u8, 0u8), |(l, h), p| (l.min(p[0]), h.max(p[0])));
            assert!(lo >= 95 && hi <= 155, "{level:?} at {ppi} ppi: {lo}..{hi}");
            assert!(lo < 100 && hi > 150, "{level:?} at {ppi} ppi: the edge is crisper: {lo}..{hi}");
        }
    }

    #[test]
    fn the_radius_follows_the_resolution_by_the_stated_rule() {
        // max(0.8 × ppi / 300, 0.7): the Screen radius is the floor
        for (ppi, want) in [(0u32, 0.7f32), (72, 0.7), (240, 0.7), (262, 0.7), (300, 0.8), (600, 1.6), (1200, 3.2)] {
            assert!((sharpen_sigma_px(ppi) - want).abs() < 1e-5, "{ppi} ppi: {}", sharpen_sigma_px(ppi));
        }
        // just over the floor's end the rule is the glossy one, so the radius grows with the resolution from there
        assert!(sharpen_sigma_px(263) > 0.7 && sharpen_sigma_px(264) > sharpen_sigma_px(263));
        // the physical radius (px / ppi) is no smaller at a high resolution than at a low one
        assert!(sharpen_sigma_px(1200) / 1200.0 >= sharpen_sigma_px(300) / 300.0 - 1e-6);
        // the old box blurs of radius 1 (240 ppi) and 3 (600 ppi) are sigma about 0.8 and 2 (a box of radius r: r(r + 1) / 3 variance)
        assert!(sharpen_sigma_px(240) < 0.8 && sharpen_sigma_px(600) < 2.0);
        // a wider radius sharpens a soft pattern more, at the same level
        let (small, glossy, wide) = (change(Sharpening::Standard, 72), change(Sharpening::Standard, 300), change(Sharpening::Standard, 600));
        assert!(small <= glossy && glossy < wide, "{small} {glossy} {wide}");
    }

    /// A page of more than one band has its bands sharpened as one picture: the real band height, crossing a seam, is the
    /// whole-page result bit for bit.
    #[test]
    fn a_page_of_several_bands_is_sharpened_like_the_whole_page() {
        let (w, h) = (1500, 1100); // 1.65 MP: several bands of 349 rows
        assert!(w * h > lcc_raster::SHARPEN_BAND_PIXELS);
        let src = Rgba8::from_fn(w, h, |x, y| {
            let v = ((x * 7 + y * 13 + x * y) % 251) as u8;
            [v, 255 - v, if (x / 40 + y / 40) % 2 == 0 { 30 } else { 220 }, 255]
        });
        let mut got = src.clone();
        sharpen(&mut got, Sharpening::Standard, 300);
        let flat: Vec<[f32; 3]> = src.data.iter().map(|p| [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])]).collect();
        let (sigma, k) = (sharpen_sigma_px(300), SharpenMedium::Glossy.params().1);
        let out = lcc_raster::unsharp_luma(w, h, &flat, lcc_raster::SRGB_LUMA, sigma, k).unwrap_or_default();
        let mut want = src.clone();
        for (p, v) in want.data.iter_mut().zip(out) {
            (0..3).for_each(|c| p[c] = v[c].round().clamp(0.0, 255.0) as u8);
        }
        assert_eq!(got, want);
        assert_ne!(got, src);
    }

    /// The memory the sharpening holds beyond the page: nothing off, a band's worth otherwise, however tall the page,
    /// and far less than the 12 bytes a pixel the page pipeline is budgeted at for a big page.
    #[test]
    fn the_sharpening_working_set_is_bounded_by_a_band_not_the_page() {
        assert_eq!(sharpen_working_bytes(4000, 9000, Sharpening::Off, 300), 0);
        let (tall, taller) = (sharpen_working_bytes(4000, 9000, Sharpening::High, 300), sharpen_working_bytes(4000, 90_000, Sharpening::High, 300));
        assert_eq!(tall, taller, "the page's height does not matter past a band");
        let page = 4000 * 9000;
        assert!(tall < page * 12 / 4, "{tall} bytes for a {page} px page");
        // one band of the page's width, with the margins of this radius (3 × 0.8 → 3 rows each side), at the stated cost a pixel
        let rows = lcc_raster::SHARPEN_BAND_PIXELS / 4000 + 2 * 3;
        assert_eq!(tall, rows * 4000 * lcc_raster::SHARPEN_BYTES_PER_PIXEL);
        // a small page holds only its own planes; a page under 3 pixels still has a figure and does not overflow
        assert_eq!(sharpen_working_bytes(100, 10, Sharpening::Low, 300), 100 * 10 * lcc_raster::SHARPEN_BYTES_PER_PIXEL);
        assert!(sharpen_working_bytes(usize::MAX, usize::MAX, Sharpening::Standard, u32::MAX) > 0);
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
