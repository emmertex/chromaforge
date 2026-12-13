use lcc_meta::{
    MergeRules, Metadata, embedded, extract, merge_jpeg_xmp, merge_original_jpeg_xmp, merge_xmp, parse_iptc, parse_xmp, read_exif, write_xmp,
};
use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig { cases: 1500, .. ProptestConfig::default() })]

    #[test]
    fn random_containers_never_panic(mut data in proptest::collection::vec(any::<u8>(), 0..600), kind in 0usize..6) {
        let heads: [&[u8]; 6] = [b"\xff\xd8\xff\xe1", b"\x89PNG\r\n\x1a\n", b"RIFF\0\0\0\0WEBP", b"II*\0", b"MM\0*", b"\0\0\0\x18ftypcrx "];
        let h = heads[kind];
        if data.len() >= h.len() {
            data[..h.len()].copy_from_slice(h);
        }
        let _ = extract(&data);
        let _ = read_exif(&data);
        let _ = parse_iptc(&data);
    }

    #[test]
    fn random_text_xmp_never_panics(s in ".{0,400}") {
        let _ = parse_xmp(&s);
    }

    /// Merging into arbitrary (also damaged) packets never panics, and a merge that succeeds
    /// reads back with the written values.
    #[test]
    fn merge_never_panics(cut in 0usize..900, junk in ".{0,20}", rating in 0i8..=5) {
        let base = write_xmp(&Metadata { title: Some("t".into()), rating: Some(1), ..Default::default() }, Some("{}"));
        let mut s: String = base.chars().take(cut).collect();
        s.push_str(&junk);
        s.extend(base.chars().skip(cut));
        let fresh = write_xmp(&Metadata { rating: Some(rating), ..Default::default() }, Some("{\"x\":1}"));
        let rules = MergeRules { owned: &["xmp:Rating", "dc:title", "lc:*"], owned_if_present: &[] };
        if let Ok(out) = merge_xmp(&s, &fresh, rules) {
            let d = parse_xmp(&out).unwrap();
            prop_assert_eq!(d.metadata.rating, Some(rating));
            prop_assert_eq!(d.lc_settings.as_deref(), Some("{\"x\":1}"));
        }
    }

    /// Preparing an embedded XMP update never panics, whatever the bytes: random data, and marker streams of
    /// whole segments (leading, foreign, unsupported, damaged) with or without an end. The stricter entry point
    /// for originals accepts nothing the ordinary one refuses, and what it accepts reads back with the written value.
    #[test]
    fn jpeg_merge_never_panics(mut data in proptest::collection::vec(any::<u8>(), 0..600), segments in proptest::collection::vec((0usize..8, any::<u8>(), proptest::collection::vec(any::<u8>(), 0..40)), 0..6), end in 0usize..3) {
        let fresh = write_xmp(&Metadata { rating: Some(4), ..Default::default() }, None);
        let old = write_xmp(&Metadata { title: Some("t".into()), rating: Some(1), ..Default::default() }, None);
        let rules = MergeRules { owned: &["xmp:Rating"], owned_if_present: &[] };
        let mut built = b"\xff\xd8".to_vec();
        for (kind, raw, body) in &segments {
            let (marker, sig): (u8, &[u8]) = match *kind {
                0 => (0xe0, &b"JFIF\0"[..]),
                1 => (0xe1, &b"Exif\0\0"[..]),
                2 | 3 => (0xe1, &b"http://ns.adobe.com/xap/1.0/\0"[..]),
                4 => (0xe2, &b"MPF\0"[..]),
                5 => (0xeb, &b"JP"[..]),
                6 => (0xda, &b""[..]),
                _ => (*raw, &b""[..]),
            };
            // Kind 3 is a packet that merges; kind 2 is the same segment with a damaged one.
            let body: &[u8] = if *kind == 3 { old.as_bytes() } else { body.as_slice() };
            built.extend_from_slice(&[0xff, marker]);
            built.extend_from_slice(&u16::try_from(sig.len() + body.len() + 2).unwrap().to_be_bytes());
            built.extend_from_slice(sig);
            built.extend_from_slice(body);
        }
        if end > 0 {
            built.extend_from_slice(b"\xff\xd9");
        }
        if end > 1 {
            built.extend_from_slice(&data[..data.len().min(8)]);
        }
        let head = b"\xff\xd8\xff\xe1";
        if data.len() >= head.len() {
            data[..head.len()].copy_from_slice(head);
        }
        for bytes in [&data, &built] {
            let plain = merge_jpeg_xmp(bytes, &fresh, rules);
            if let Ok(out) = merge_original_jpeg_xmp(bytes, &fresh, rules) {
                prop_assert!(plain.is_ok());
                let rating = embedded(&out).xmp.and_then(|packet| parse_xmp(&packet).ok().and_then(|read| read.metadata.rating));
                prop_assert_eq!(rating, Some(4));
            }
        }
    }

    #[test]
    fn user_text_roundtrips(title in "[a-zA-Z0-9 &<>\"'éü€;|/\\\\]{1,40}", kw in proptest::collection::vec("[a-zA-Z0-9 &<>\"'|]{1,12}", 0..5), rating in -1i8..=5) {
        let title = title.trim().to_string();
        prop_assume!(!title.is_empty());
        let kw: Vec<String> = kw.into_iter().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
        let m = Metadata { title: Some(title.clone()), keywords: kw.clone(), rating: Some(rating), ..Default::default() };
        let d = parse_xmp(&write_xmp(&m, Some(&title))).unwrap();
        prop_assert_eq!(d.metadata.title, Some(title.clone()));
        prop_assert_eq!(d.metadata.keywords, kw);
        prop_assert_eq!(d.metadata.rating, Some(rating));
        prop_assert_eq!(d.lc_settings, Some(title));
    }
}
