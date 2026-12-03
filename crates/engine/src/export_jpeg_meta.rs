//! Fitting a photo's metadata to what one JPEG holds (FX-215).
//!
//! A JPEG carries its EXIF in one APP1 segment ([`lcc_codecs::encode::JPEG_MAX_EXIF`]) and its XMP in another
//! ([`lcc_codecs::encode::JPEG_MAX_XMP`]); Extended XMP is not written. A photo whose caption, keywords or alt text
//! add up to more than that used to fail its export with a message naming no field. Here the largest text fields are
//! left out, one at a time, until what remains fits, and the export says which and how large they were (a warning on
//! that photo's result, as for the formats that hold less metadata, [`super::metadata_left_out`]). The other formats
//! hold the whole text and are not touched.
//!
//! Sources: own design.

use lcc_codecs::encode::{JPEG_MAX_EXIF, JPEG_MAX_XMP};
use lcc_meta::Metadata;

/// A variable-length text field of [`Metadata`] the export can leave out.
struct Field {
    /// How the warning names it.
    name: &'static str,
    /// Bytes of text it holds.
    size: fn(&Metadata) -> usize,
    clear: fn(&mut Metadata),
}

fn opt(s: &Option<String>) -> usize {
    s.as_ref().map_or(0, String::len)
}

fn list(v: &[String]) -> usize {
    v.iter().map(String::len).sum()
}

/// The fields that can be left out, in no order: the largest goes first, whatever it is.
const FIELDS: &[Field] = &[
    Field { name: "caption", size: |m| opt(&m.caption), clear: |m| m.caption = None },
    Field { name: "extended description", size: |m| opt(&m.extended_description), clear: |m| m.extended_description = None },
    Field { name: "alt text", size: |m| opt(&m.alt_text), clear: |m| m.alt_text = None },
    Field {
        name: "keywords",

        size: |m| list(&m.keywords) + list(&m.hierarchical_keywords),
        clear: |m| (m.keywords, m.hierarchical_keywords) = (Vec::new(), Vec::new()),
    },
    Field { name: "title", size: |m| opt(&m.title), clear: |m| m.title = None },
    Field { name: "headline", size: |m| opt(&m.headline), clear: |m| m.headline = None },
    Field { name: "caption writer", size: |m| opt(&m.description_writer), clear: |m| m.description_writer = None },
    Field { name: "copyright notice", size: |m| opt(&m.copyright), clear: |m| m.copyright = None },
    Field { name: "usage terms", size: |m| opt(&m.usage_terms), clear: |m| m.usage_terms = None },
    Field { name: "copyright URL", size: |m| opt(&m.copyright_url), clear: |m| m.copyright_url = None },
    Field { name: "creator", size: |m| opt(&m.artist), clear: |m| m.artist = None },
    Field {
        name: "creator contact details",

        size: |m| lcc_meta::CreatorContact::KEYS.iter().filter_map(|k| m.contact.get(k)).map(String::len).sum(),
        clear: |m| m.contact = Default::default(),
    },
    Field {
        name: "categories",

        size: |m| opt(&m.category) + list(&m.supplemental_categories) + list(&m.subject_code),
        clear: |m| (m.category, m.supplemental_categories, m.subject_code) = (None, Vec::new(), Vec::new()),
    },
    Field {
        name: "place names",

        size: |m| [&m.sublocation, &m.city, &m.state, &m.country, &m.country_code].into_iter().map(opt).sum(),
        clear: |m| (m.sublocation, m.city, m.state, m.country, m.country_code) = (None, None, None, None, None),
    },
    Field {
        name: "camera and lens names",

        size: |m| {
            [&m.make, &m.model, &m.lens_make, &m.lens_model, &m.serial_number, &m.lens_serial_number, &m.software, &m.label]
                .into_iter()
                .map(opt)
                .sum()
        },
        clear: |m| {
            (m.make, m.model, m.lens_make, m.lens_model) = (None, None, None, None);
            (m.serial_number, m.lens_serial_number, m.software, m.label) = (None, None, None, None);
        },
    },
];

/// The sizes of the Exif block and the XMP packet `meta` is written as in a JPEG, in bytes. A block that can't be
/// written counts as empty here: the encode reports why ([`super::exif_block`]).
fn written_sizes(meta: &Metadata) -> (usize, usize) {
    (lcc_meta::write_exif(meta).map_or(0, |b| b.len()), lcc_meta::write_xmp(meta, None).len())
}

/// `n` bytes in whole kilobytes, at least one.
fn kb(n: usize) -> usize {
    n.div_ceil(1024).max(1)
}

/// `meta` as a JPEG of the export `o` holds it, and the warning for a file `name` that had to leave something out.
/// `xmp_reserve` bytes of the XMP packet's room are kept free for what the encoder adds to it (a gain map's container
/// description, [`lcc_codecs::gainmap::XMP_RESERVE`]). Unchanged, and no warning, for other formats and for metadata
/// that fits.
pub(crate) fn fit_for_export(
    meta: Option<Metadata>,
    o: &super::export::ExportOptions,
    xmp_reserve: usize,
    name: &str,
) -> (Option<Metadata>, Option<String>) {
    if o.format != super::export::ExportFormat::Jpeg {
        return (meta, None);
    }
    let Some(m) = meta else { return (None, None) };
    match fit(&m, xmp_reserve) {
        None => (Some(m), None),
        Some((fitted, left, was)) => {
            let what: Vec<String> = left.iter().map(|(field, n)| format!("{field} ({} KB)", kb(*n))).collect();
            let warning = format!(
                "{name}: its metadata is {} KB and a JPEG holds {} KB at most, so it was written without its {}; shorten {}, or export as TIFF, PNG, WebP or JPEG XL to keep {}",
                kb(was),
                kb(JPEG_MAX_XMP.saturating_sub(xmp_reserve).min(JPEG_MAX_EXIF)),
                what.join(", "),
                if left.len() == 1 { "it" } else { "them" },
                if left.len() == 1 { "it" } else { "them" },
            );
            (Some(fitted), Some(warning))
        }
    }
}

/// `meta` less its largest text fields until its Exif block and XMP packet (less `xmp_reserve`) fit one JPEG, with the
/// fields left out (name, bytes of text) in the order they went, and the size `meta` was written at before: `None`
/// when it already fits. Every field it can leave out goes if it must; what still doesn't fit is the encoder's refusal.
fn fit(meta: &Metadata, xmp_reserve: usize) -> Option<(Metadata, Vec<(&'static str, usize)>, usize)> {
    let xmp_max = JPEG_MAX_XMP.saturating_sub(xmp_reserve);
    let (exif0, xmp0) = written_sizes(meta);
    if exif0 <= JPEG_MAX_EXIF && xmp0 <= xmp_max {
        return None;
    }
    let mut m = meta.clone();
    let mut left = Vec::new();
    loop {
        let (exif, xmp) = written_sizes(&m);
        if exif <= JPEG_MAX_EXIF && xmp <= xmp_max {
            break;
        }
        // (the XMP packet holds everything the Exif block does and more, so the largest field is the one to cut
        // whichever of the two is over)
        let biggest = FIELDS.iter().map(|f| (f, (f.size)(&m))).filter(|(_, n)| *n > 0).max_by_key(|(_, n)| *n);
        let Some((field, n)) = biggest else { break };
        (field.clear)(&mut m);
        left.push((field.name, n));
    }
    Some((m, left, exif0.max(xmp0)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{ExportFormat, ExportOptions};

    fn text(n: usize) -> Option<String> {
        Some("x".repeat(n))
    }

    fn jpeg() -> ExportOptions {
        ExportOptions { format: ExportFormat::Jpeg, ..Default::default() }
    }

    fn sizes(m: &Metadata) -> (usize, usize) {
        written_sizes(m)
    }

    /// The caption length at which the XMP packet of a photo with only a caption is exactly `JPEG_MAX_XMP` bytes,
    /// found by trying: the packet grows one byte per caption byte.
    fn caption_len_at_xmp_cap() -> usize {
        let base = sizes(&Metadata { caption: text(1), ..Default::default() }).1;
        JPEG_MAX_XMP - (base - 1)
    }

    #[test]
    fn a_long_caption_is_left_out_and_named_with_its_size() {
        let caption = 70_000;
        let m = Metadata { caption: text(caption), copyright: Some("(c) Someone".into()), keywords: vec!["tern".into()], ..Default::default() };
        let (fitted, warning) = fit_for_export(Some(m), &jpeg(), 0, "IMG_1.jpg");
        let fitted = fitted.unwrap();
        assert_eq!(fitted.caption, None, "the caption went");
        assert_eq!(
            (fitted.copyright.as_deref(), fitted.keywords.as_slice()),
            (Some("(c) Someone"), ["tern".to_string()].as_slice()),
            "the rest stayed"
        );
        let w = warning.expect("a warning");
        assert!(w.starts_with("IMG_1.jpg: ") && w.contains("caption (69 KB)") && !w.contains("keywords"), "{w}");
        assert!(w.contains("a JPEG holds 64 KB at most"), "{w}");
        let (e, x) = sizes(&fitted);
        assert!(e <= JPEG_MAX_EXIF && x <= JPEG_MAX_XMP, "what is left fits: {e} {x}");
    }

    /// Fields go largest first, and only as many as it takes.
    #[test]
    fn only_as_many_fields_go_as_it_takes_the_largest_first() {
        // keywords 40 KB + alt text 30 KB: over together, either alone fits; the keywords (larger) go, the alt text stays
        let m = Metadata { keywords: vec!["k".repeat(20_000), "j".repeat(20_000)], alt_text: text(30_000), title: text(10), ..Default::default() };
        let (fitted, warning) = fit_for_export(Some(m), &jpeg(), 0, "a.jpg");
        let fitted = fitted.unwrap();
        assert!(fitted.keywords.is_empty() && fitted.hierarchical_keywords.is_empty());
        assert_eq!((fitted.alt_text.map(|s| s.len()), fitted.title.map(|s| s.len())), (Some(30_000), Some(10)));
        let w = warning.unwrap();
        assert!(w.contains("keywords (40 KB)") && !w.contains("alt text"), "{w}");
        // two fields that are each over by themselves both go, and the warning names both in the order they went
        let m = Metadata { caption: text(70_000), alt_text: text(80_000), ..Default::default() };
        let (fitted, warning) = fit_for_export(Some(m), &jpeg(), 0, "b.jpg");
        let fitted = fitted.unwrap();
        assert_eq!((fitted.caption, fitted.alt_text), (None, None));
        let w = warning.unwrap();
        assert!(w.contains("without its alt text (79 KB), caption (69 KB); shorten them"), "{w}");
    }

    /// At, below and above the XMP cap: a packet of exactly the cap is kept whole, one byte over loses the field.
    #[test]
    fn the_xmp_boundary_keeps_a_packet_at_the_cap_and_trims_one_byte_over() {
        let n = caption_len_at_xmp_cap();
        for (len, kept) in [(n - 1, true), (n, true), (n + 1, false)] {
            let m = Metadata { caption: text(len), ..Default::default() };
            let (e, x) = sizes(&m);
            // (the caption is in the Exif block too, which holds 23 bytes more than the XMP leaves: only the XMP decides here)
            assert!(e <= JPEG_MAX_EXIF, "the Exif block fits at {len}: {e}");
            assert_eq!(x <= JPEG_MAX_XMP, kept, "{len} bytes: packet {x}");
            let (fitted, warning) = fit_for_export(Some(m.clone()), &jpeg(), 0, "c.jpg");
            assert_eq!((fitted.as_ref() == Some(&m), warning.is_none()), (kept, kept), "{len} bytes");
            if let Some(w) = &warning {
                assert!(w.contains("caption"), "{w}");
            }
        }
    }

    /// A notice the Exif block holds as one ASCII value, over the Exif cap and the XMP cap alike.
    #[test]
    fn a_notice_too_large_for_the_exif_block_goes() {
        let m = Metadata { copyright: text(JPEG_MAX_EXIF + 1), keywords: vec!["tern".into()], ..Default::default() };
        let (fitted, warning) = fit_for_export(Some(m), &jpeg(), 0, "d.jpg");
        let fitted = fitted.unwrap();
        assert_eq!((fitted.copyright, fitted.keywords.len()), (None, 1));
        assert!(warning.unwrap().contains("copyright notice"));
    }

    #[test]
    fn a_gain_map_keeps_room_for_the_container_description() {
        let n = caption_len_at_xmp_cap();
        let m = Metadata { caption: text(n), ..Default::default() };
        assert!(fit_for_export(Some(m.clone()), &jpeg(), 0, "e.jpg").1.is_none(), "a plain JPEG holds it");
        let (fitted, warning) = fit_for_export(Some(m), &jpeg(), lcc_codecs::gainmap::XMP_RESERVE, "e.jpg");
        assert_eq!(fitted.unwrap().caption, None);
        assert!(warning.is_some(), "a gain map JPEG, which adds to the packet, does not");
    }

    #[test]
    fn other_formats_and_no_metadata_are_left_alone() {
        let m = Metadata { caption: text(200_000), ..Default::default() };
        for format in [ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp, ExportFormat::Jxl] {
            let (fitted, warning) = fit_for_export(Some(m.clone()), &ExportOptions { format, ..Default::default() }, 0, "f");
            assert_eq!((fitted.as_ref(), warning), (Some(&m), None), "{format:?}");
        }
        assert_eq!(fit_for_export(None, &jpeg(), 0, "g"), (None, None));
    }

    /// Hostile input: text that can never fit and every field full still ends, leaving the encoder to refuse.
    #[test]
    fn metadata_that_cannot_fit_whatever_goes_still_ends() {
        let big = || text(5 << 20);
        let m = Metadata {
            caption: big(),
            extended_description: big(),
            alt_text: big(),
            title: big(),
            keywords: vec!["k".repeat(1 << 20); 4],
            ..Default::default()
        };
        let (fitted, warning) = fit_for_export(Some(m), &jpeg(), 0, "h.jpg");
        let (e, x) = sizes(&fitted.unwrap());
        assert!(e <= JPEG_MAX_EXIF && x <= JPEG_MAX_XMP);
        assert!(warning.unwrap().contains("caption"));
    }
}
