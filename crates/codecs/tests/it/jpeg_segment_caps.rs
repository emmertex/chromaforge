//! The JPEG APP1 size caps for EXIF and XMP, at, just below and just above each limit, for each chroma subsampling,
//! and the parallel encoder's refusal of any segment whose 16-bit length field would wrap.
//!
//! A marker segment's length counts its own two bytes, so a payload holds at most 65 533 bytes. EXIF goes in after a
//! 6-byte `Exif\0\0`, so EXIF itself holds at most 65 527; an XMP packet goes in after the 29-byte namespace, so it
//! holds at most 65 504.

use lcc_codecs::jpeg_par::{self, MAX_SEGMENT_PAYLOAD};
use lcc_codecs::*;

const EXIF_HEADER: &[u8] = b"Exif\0\0";
const XMP_NS: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const MAX_EXIF: usize = MAX_SEGMENT_PAYLOAD - EXIF_HEADER.len();
const MAX_XMP_PACKET: usize = MAX_SEGMENT_PAYLOAD - XMP_NS.len();
const SUBSAMPLINGS: [ChromaSubsampling; 2] = [ChromaSubsampling::S444, ChromaSubsampling::S420];

fn pixels() -> Vec<u8> {
    (0..16 * 16).flat_map(|i| [(i * 7 % 256) as u8, (i * 3 % 256) as u8, (i % 256) as u8]).collect()
}

/// A little-endian TIFF header padded to `len` bytes (IFD0 at 8 with no entries).
fn exif_of(len: usize) -> Vec<u8> {
    let mut v = b"II*\0\x08\0\0\0".to_vec();
    v.resize(len, 0);
    v
}

/// An XMP packet of exactly `len` bytes.
fn xmp_of(len: usize) -> String {
    let (open, close) = ("<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">", "</x:xmpmeta>");
    format!("{open}{}{close}", " ".repeat(len - open.len() - close.len()))
}

/// Every marker segment before the scan, as (marker, payload), read by its length fields; `None` when a length runs
/// past the end or the scan is never reached (what a wrapped length field leaves).
fn segments(jpeg: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let mut out = Vec::new();
    let mut at = 2;
    loop {
        let (&ff, &marker) = (jpeg.get(at)?, jpeg.get(at + 1)?);
        if ff != 0xFF {
            return None;
        }
        let len = u16::from_be_bytes([*jpeg.get(at + 2)?, *jpeg.get(at + 3)?]) as usize;
        let payload = jpeg.get(at + 4..at + 2 + len)?;
        out.push((marker, payload));
        if marker == 0xDA {
            return Some(out);
        }
        at += 2 + len;
    }
}

fn encode(sub: ChromaSubsampling, meta: &EncodeMeta) -> Result<Vec<u8>> {
    encode_jpeg(&EncodeImage::new(16, 16, 3, Samples::U8(&pixels())), 90, sub, meta)
}

#[test]
fn exif_at_and_below_the_app1_cap_is_kept_whole_and_above_it_is_refused() {
    for sub in SUBSAMPLINGS {
        for len in [MAX_EXIF - 1, MAX_EXIF] {
            let exif = exif_of(len);
            let jpeg = encode(sub, &EncodeMeta { exif: Some(&exif), ..Default::default() }).unwrap_or_else(|e| panic!("{sub:?}, {len} bytes: {e}"));
            let segs = segments(&jpeg).unwrap_or_else(|| panic!("{sub:?}, {len} bytes: a segment length is wrong"));
            let app1 = segs.iter().find(|(m, p)| *m == 0xE1 && p.starts_with(EXIF_HEADER)).map(|(_, p)| *p);
            assert_eq!(app1.map(|p| &p[EXIF_HEADER.len()..]), Some(&exif[..]), "{sub:?}, {len} bytes: EXIF segment");
            let d = decode(&jpeg, DecodeOptions::default()).unwrap_or_else(|e| panic!("{sub:?}, {len} bytes: {e}"));
            assert_eq!(d.exif.as_deref(), Some(&exif[..]), "{sub:?}, {len} bytes: decoded EXIF");
        }
        let over = exif_of(MAX_EXIF + 1);
        match encode(sub, &EncodeMeta { exif: Some(&over), ..Default::default() }) {
            // the EXIF cap's own message, which names what is too large (not a later, generic refusal)
            Err(Error::Encode(m)) => assert!(m.contains("EXIF"), "{sub:?}: {m}"),
            other => panic!("{sub:?}: EXIF of {} bytes gave {:?}", MAX_EXIF + 1, other.map(|j| j.len())),
        }
    }
}

#[test]
fn xmp_at_and_below_the_app1_cap_is_kept_whole_and_above_it_is_refused() {
    for sub in SUBSAMPLINGS {
        for len in [MAX_XMP_PACKET - 1, MAX_XMP_PACKET] {
            let xmp = xmp_of(len);
            let jpeg = encode(sub, &EncodeMeta { xmp: Some(&xmp), ..Default::default() }).unwrap_or_else(|e| panic!("{sub:?}, {len} bytes: {e}"));
            let segs = segments(&jpeg).unwrap_or_else(|| panic!("{sub:?}, {len} bytes: a segment length is wrong"));
            let app1 = segs.iter().find(|(m, p)| *m == 0xE1 && p.starts_with(XMP_NS)).map(|(_, p)| *p);
            assert_eq!(app1.map(|p| &p[XMP_NS.len()..]), Some(xmp.as_bytes()), "{sub:?}, {len} bytes: XMP segment");
            decode(&jpeg, DecodeOptions::default()).unwrap_or_else(|e| panic!("{sub:?}, {len} bytes: {e}"));
        }
        let over = xmp_of(MAX_XMP_PACKET + 1);
        match encode(sub, &EncodeMeta { xmp: Some(&over), ..Default::default() }) {
            Err(Error::Encode(m)) => assert!(m.contains("XMP"), "{sub:?}: {m}"),
            other => panic!("{sub:?}: XMP of {} bytes gave {:?}", MAX_XMP_PACKET + 1, other.map(|j| j.len())),
        }
    }
}

/// The parallel encoder takes its APP segments from callers (gain map JPEGs add their own): a payload its length field
/// can't state is refused, never written with a wrapped length.
#[test]
fn an_app_segment_too_long_for_its_length_field_is_refused() {
    let px = pixels();
    for len in [MAX_SEGMENT_PAYLOAD - 1, MAX_SEGMENT_PAYLOAD] {
        let jpeg = jpeg_par::encode(&px, 16, 16, 3, 90, ChromaSubsampling::S444, &[(0xE5, vec![7; len])]).unwrap_or_else(|e| panic!("{len}: {e}"));
        let segs = segments(&jpeg).unwrap_or_else(|| panic!("{len} bytes: a segment length is wrong"));
        assert!(segs.iter().any(|(m, p)| *m == 0xE5 && p.len() == len), "{len} bytes: APP5 not kept whole");
    }
    for len in [MAX_SEGMENT_PAYLOAD + 1, MAX_SEGMENT_PAYLOAD + 2, MAX_SEGMENT_PAYLOAD + 3, 1 << 20] {
        let r = jpeg_par::encode(&px, 16, 16, 3, 90, ChromaSubsampling::S444, &[(0xE5, vec![7; len])]);
        assert!(r.is_err(), "{len} bytes: gave a JPEG of {:?} bytes", r.map(|j| j.len()));
    }
}

/// A refusal says which block it is and by how many bytes it is over what one segment holds, the same words for both
/// blocks and for each subsampling, so a caller (and the person reading its error) can see how much to cut (FX-215).
#[test]
fn the_refusal_names_the_block_and_how_far_over_the_cap_it_is() {
    for sub in SUBSAMPLINGS {
        for over in [1usize, 2, 1000] {
            let exif = exif_of(MAX_EXIF + over);
            let Err(Error::Encode(m)) = encode(sub, &EncodeMeta { exif: Some(&exif), ..Default::default() }) else {
                panic!("{sub:?}: EXIF {over} over")
            };
            assert!(m.contains("EXIF") && m.contains(&format!("{} bytes, {over} more than the {MAX_EXIF}", MAX_EXIF + over)), "{sub:?}: {m}");
            let xmp = xmp_of(MAX_XMP_PACKET + over);
            let Err(Error::Encode(m)) = encode(sub, &EncodeMeta { xmp: Some(&xmp), ..Default::default() }) else {
                panic!("{sub:?}: XMP {over} over")
            };
            assert!(
                m.contains("XMP") && m.contains(&format!("{} bytes, {over} more than the {MAX_XMP_PACKET}", MAX_XMP_PACKET + over)),
                "{sub:?}: {m}"
            );
        }
    }
    // the public limits are the ones the test derives from the segment length
    assert_eq!((lcc_codecs::encode::JPEG_MAX_EXIF, lcc_codecs::encode::JPEG_MAX_XMP), (MAX_EXIF, MAX_XMP_PACKET));
}
