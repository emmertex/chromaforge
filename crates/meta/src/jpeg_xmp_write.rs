//! Lossless preparation of JPEG XMP updates. This module never writes a file: callers must
//! arrange conflict detection and an atomic replacement before using the returned bytes.

use crate::{MergeRules, merge_xmp, parse_xmp};

const XMP: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXTENDED: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";

/// Reasons an embedded XMP update cannot safely be prepared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JpegXmpWriteError {
    /// Not a JPEG, or a truncated/invalid marker stream.
    InvalidJpeg,
    /// Multiple packets or extended XMP require reconciliation that this writer cannot do.
    AmbiguousXmp,
    /// An existing or replacement packet could not be parsed or merged.
    InvalidXmp,
    /// A JPEG APP1 segment cannot hold the merged packet.
    PacketTooLarge,
    /// A second picture is described (APP2 `MPF`: a gain map, motion photo or MPO), whose offsets a rewrite would move.
    MultiPicture,
    /// Bytes follow the end-of-image marker (a trailing preview, video or gain map).
    TrailingData,
    /// Signed content credentials (APP11 JUMBF) that a rewrite would invalidate.
    SignedContent,
}

impl std::fmt::Display for JpegXmpWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidJpeg => "invalid or truncated JPEG marker stream",
            Self::AmbiguousXmp => "multiple or extended JPEG XMP packets require manual reconciliation",
            Self::InvalidXmp => "invalid or unmergeable XMP packet",
            Self::PacketTooLarge => "XMP packet exceeds the JPEG APP1 size limit",
            Self::MultiPicture => "the JPEG holds more than one picture (a gain map, motion photo or MPO)",
            Self::TrailingData => "data follows the JPEG image (a trailing preview, video or gain map)",
            Self::SignedContent => "the JPEG carries signed content credentials that a rewrite would break",
        })
    }
}

impl std::error::Error for JpegXmpWriteError {}

/// Prepare a JPEG with `fresh` merged into its ordinary XMP APP1 segment. All other bytes,
/// including compressed image data and trailing data, are preserved. No pixels are decoded.
///
/// This does not synchronize Exif/IPTC, track external changes, or perform disk I/O. The caller
/// must not replace an original without separately checking for concurrent changes. Extended XMP,
/// multiple ordinary packets, invalid packets and incomplete marker streams are rejected rather
/// than discarding data. The complete marker stream through EOI is inspected, including between
/// progressive scans. Trailing bytes after EOI are preserved but are not interpreted. `rules`
/// determines which XMP properties are owned by the caller.
pub fn merge_jpeg_xmp(jpeg: &[u8], fresh: &str, rules: MergeRules<'_>) -> Result<Vec<u8>, JpegXmpWriteError> {
    merge(jpeg, fresh, rules, false)
}

/// The most [`merge_original_jpeg_xmp`] can change the length of a file by, however often: it differs from the original in
/// the one XMP segment, an APP1 of at most 65,535 bytes after its two-byte marker.
pub const MAX_LENGTH_CHANGE: u64 = 2 + u16::MAX as u64;

/// [`merge_jpeg_xmp`] for bytes that will replace an original file. Stricter: a file with an APP2 `MPF` segment, with
/// APP11 JUMBF content credentials, or with any byte after the end-of-image marker is refused, and a packet the file
/// did not have is inserted after the leading JFIF APP0 / Exif APP1 segments instead of right after SOI.
pub fn merge_original_jpeg_xmp(jpeg: &[u8], fresh: &str, rules: MergeRules<'_>) -> Result<Vec<u8>, JpegXmpWriteError> {
    merge(jpeg, fresh, rules, true)
}

/// Both entry points. `original` adds the refusals and the insert point of [`merge_original_jpeg_xmp`]; without it
/// the result is what [`merge_jpeg_xmp`] has always returned.
fn merge(jpeg: &[u8], fresh: &str, rules: MergeRules<'_>, original: bool) -> Result<Vec<u8>, JpegXmpWriteError> {
    use JpegXmpWriteError::{AmbiguousXmp, InvalidJpeg, InvalidXmp, MultiPicture, PacketTooLarge, SignedContent, TrailingData};
    if !jpeg.starts_with(&[0xff, 0xd8]) {
        return Err(InvalidJpeg);
    }
    if fresh.contains("HasExtendedXMP") {
        return Err(AmbiguousXmp);
    }
    parse_xmp(fresh).map_err(|_| InvalidXmp)?;
    // Also require an RDF container and a description, not merely well-formed XML.
    merge_xmp(fresh, fresh, rules).map_err(|_| InvalidXmp)?;
    // Scan through EOI, not just the first SOS: progressive JPEGs can contain metadata
    // between scans. Stuffed FF 00 and restart markers belong to entropy-coded data.
    let mut pos = 2usize;
    let mut in_scan = false;
    let mut seen_scan = false;
    let mut old: Option<(usize, usize, &str)> = None;
    // Where a packet the file did not have goes in an original: after the JFIF APP0 / Exif APP1 segments the
    // file starts with, which readers expect first. `lead` is true while only such segments have been seen.
    let mut lead = true;
    let mut insert_at = 2usize;
    loop {
        if in_scan {
            while jpeg.get(pos).is_some_and(|b| *b != 0xff) {
                pos = pos.checked_add(1).ok_or(InvalidJpeg)?;
            }
        }
        if jpeg.get(pos) != Some(&0xff) {
            return Err(InvalidJpeg);
        }
        while jpeg.get(pos) == Some(&0xff) {
            pos = pos.checked_add(1).ok_or(InvalidJpeg)?;
        }
        let start = pos.checked_sub(1).ok_or(InvalidJpeg)?;
        let marker = *jpeg.get(pos).ok_or(InvalidJpeg)?;
        pos = pos.checked_add(1).ok_or(InvalidJpeg)?;
        if in_scan && (marker == 0x00 || (0xd0..=0xd7).contains(&marker) || marker == 0x01) {
            continue;
        }
        if marker == 0xd9 {
            break;
        }
        if marker == 0x00 || marker == 0xd8 || (0xd0..=0xd7).contains(&marker) {
            return Err(InvalidJpeg);
        }
        in_scan = false;
        if marker == 0x01 {
            continue;
        }
        let body = pos.checked_add(2).ok_or(InvalidJpeg)?;
        let &[hi, lo] = jpeg.get(pos..body).ok_or(InvalidJpeg)? else {
            return Err(InvalidJpeg);
        };
        let len = usize::from(u16::from_be_bytes([hi, lo]));
        if len < 2 {
            return Err(InvalidJpeg);
        }
        let end = pos.checked_add(len).ok_or(InvalidJpeg)?;
        let payload = jpeg.get(body..end).ok_or(InvalidJpeg)?;
        if original && marker == 0xe2 && payload.starts_with(b"MPF\0") {
            return Err(MultiPicture);
        }
        if original && marker == 0xeb && payload.starts_with(b"JP") {
            return Err(SignedContent);
        }
        if lead && (marker == 0xe0 || (marker == 0xe1 && payload.starts_with(b"Exif\0\0"))) {
            insert_at = end;
        } else {
            lead = false;
        }
        if marker == 0xe1 && payload.starts_with(EXTENDED) {
            return Err(AmbiguousXmp);
        }
        if marker == 0xe1 && payload.starts_with(XMP) {
            // Our current embedded reader only reads the header, so do not silently
            // update a packet it would subsequently fail to see.
            if old.is_some() || seen_scan {
                return Err(AmbiguousXmp);
            }
            let packet = std::str::from_utf8(payload.get(XMP.len()..).ok_or(InvalidJpeg)?).map_err(|_| InvalidXmp)?;
            // Do not orphan a referenced extension, even when its chunks are missing.
            if packet.contains("HasExtendedXMP") {
                return Err(AmbiguousXmp);
            }
            old = Some((start, end, packet));
        }
        in_scan = marker == 0xda;
        seen_scan |= in_scan;
        pos = end;
    }
    // `pos` is now the offset just past the end-of-image marker.
    if original && pos != jpeg.len() {
        return Err(TrailingData);
    }
    let packet = match old {
        Some((_, _, previous)) => merge_xmp(previous, fresh, rules).map_err(|_| InvalidXmp)?,
        None => fresh.to_owned(),
    };
    let len = XMP.len().checked_add(packet.len()).and_then(|n| n.checked_add(2)).and_then(|n| u16::try_from(n).ok()).ok_or(PacketTooLarge)?;
    let at = if original { insert_at } else { 2 };
    let (start, end) = old.map(|(a, b, _)| (a, b)).unwrap_or((at, at));
    let mut out = Vec::new();
    out.extend_from_slice(jpeg.get(..start).ok_or(InvalidJpeg)?);
    out.extend_from_slice(&[0xff, 0xe1]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(XMP);
    out.extend_from_slice(packet.as_bytes());
    out.extend_from_slice(jpeg.get(end..).ok_or(InvalidJpeg)?);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> MergeRules<'static> {
        MergeRules { owned: &["xmp:Rating"], owned_if_present: &[] }
    }

    fn packet(rating: i8) -> String {
        crate::write_xmp(&crate::Metadata { rating: Some(rating), ..Default::default() }, None)
    }

    fn segment(sig: &[u8], data: &[u8]) -> Vec<u8> {
        let len = u16::try_from(sig.len() + data.len() + 2).unwrap();
        [&[0xff, 0xe1][..], &len.to_be_bytes(), sig, data].concat()
    }

    /// One marker segment: `ff <marker> <length> <data>`.
    fn app(marker: u8, data: &[u8]) -> Vec<u8> {
        let len = u16::try_from(data.len() + 2).unwrap();
        [&[0xff, marker][..], &len.to_be_bytes(), data].concat()
    }

    #[test]
    fn inserts_and_updates_without_touching_other_bytes() {
        // Exif APP1, SOS, scan data and trailing bytes remain byte-for-byte unchanged.
        let jpeg = [b"\xff\xd8".as_slice(), &segment(b"Exif\0\0", b"foreign"), b"\xff\xda\x00\x02\x12\xff\x00\x34\xff\xd9tail"].concat();
        let inserted = merge_jpeg_xmp(&jpeg, &packet(2), rules()).unwrap();
        assert_eq!(crate::embedded(&inserted).xmp.as_deref(), Some(packet(2).as_str()));
        let updated = merge_jpeg_xmp(&inserted, &packet(5), rules()).unwrap();
        assert_eq!(crate::parse_xmp(crate::embedded(&updated).xmp.as_deref().unwrap()).unwrap().metadata.rating, Some(5));
        assert!(updated.ends_with(&jpeg[2..]));
    }

    #[test]
    fn rejects_ambiguous_and_invalid_data() {
        let p = packet(1);
        let x = segment(XMP, p.as_bytes());
        let duplicate = [b"\xff\xd8".as_slice(), &x, &x, b"\xff\xd9"].concat();
        assert_eq!(merge_jpeg_xmp(&duplicate, &p, rules()), Err(JpegXmpWriteError::AmbiguousXmp));
        let extended = [b"\xff\xd8".as_slice(), &segment(EXTENDED, b"x"), b"\xff\xd9"].concat();
        assert_eq!(merge_jpeg_xmp(&extended, &p, rules()), Err(JpegXmpWriteError::AmbiguousXmp));
        // A second packet after entropy-coded data must not be missed.
        let late = [b"\xff\xd8".as_slice(), &x, b"\xff\xda\x00\x02\x10\xff\x00\xe1\xff\xd0\x11", &x, b"\xff\xd9"].concat();
        assert_eq!(merge_jpeg_xmp(&late, &p, rules()), Err(JpegXmpWriteError::AmbiguousXmp));
        // A packet that names an extension is not updated, whether or not its segments are there.
        let named = p.replace("rdf:about=\"\"", "rdf:about=\"\" xmlns:xmpNote=\"http://ns.adobe.com/xmp/note/\" xmpNote:HasExtendedXMP=\"0123\"");
        assert!(named.contains("HasExtendedXMP"), "the fixture");
        let orphaned = [b"\xff\xd8".as_slice(), &segment(XMP, named.as_bytes()), b"\xff\xd9"].concat();
        assert_eq!(merge_jpeg_xmp(&orphaned, &p, rules()), Err(JpegXmpWriteError::AmbiguousXmp));
        // A packet that is only after entropy-coded data is one the header readers do not see.
        let only_late = [b"\xff\xd8\xff\xda\x00\x02\x10\xff\x00\x11".as_slice(), &x, b"\xff\xd9"].concat();
        assert_eq!(merge_jpeg_xmp(&only_late, &p, rules()), Err(JpegXmpWriteError::AmbiguousXmp));
        let truncated_scan = [b"\xff\xd8\xff\xda\x00\x02\x10\xff\x00".as_slice()].concat();
        assert_eq!(merge_jpeg_xmp(&truncated_scan, &p, rules()), Err(JpegXmpWriteError::InvalidJpeg));
        let bad_xmp = [b"\xff\xd8".as_slice(), &segment(XMP, b"not xml"), b"\xff\xd9"].concat();
        assert_eq!(merge_jpeg_xmp(&bad_xmp, &p, rules()), Err(JpegXmpWriteError::InvalidXmp));
        for bad in [&b""[..], &b"\xff\xd8"[..], &b"\xff\xd8\xff\xe1\xff\xff"[..], &b"\xff\xd8\xff\xda\x00"[..]] {
            assert_eq!(merge_jpeg_xmp(bad, &p, rules()), Err(JpegXmpWriteError::InvalidJpeg));
        }
        let big = crate::write_xmp(&crate::Metadata { title: Some("x".repeat(70_000)), ..Default::default() }, None);
        assert_eq!(merge_jpeg_xmp(b"\xff\xd8\xff\xd9", &big, rules()), Err(JpegXmpWriteError::PacketTooLarge));
    }

    /// A segment's length field is 16 bits and counts itself, the signature and the packet.
    #[test]
    fn a_segment_takes_65535_bytes_and_not_one_more() {
        let titled = |n: usize| crate::write_xmp(&crate::Metadata { title: Some("x".repeat(n)), ..Default::default() }, None);
        let most = usize::from(u16::MAX) - 2 - XMP.len();
        let fits = 1000 + most - titled(1000).len();
        assert_eq!(titled(fits).len(), most, "the fixture");
        let out = merge_jpeg_xmp(b"\xff\xd8\xff\xd9", &titled(fits), rules()).unwrap();
        assert_eq!(out.get(2..6), Some(&[0xff, 0xe1, 0xff, 0xff][..]));
        assert_eq!(merge_jpeg_xmp(b"\xff\xd8\xff\xd9", &titled(fits + 1), rules()), Err(JpegXmpWriteError::PacketTooLarge));
    }

    #[test]
    fn original_merge_inserts_after_jfif_and_exif() {
        let lead = [b"\xff\xd8".as_slice(), &app(0xe0, b"JFIF\0\x01\x02\0\0\x01\0\x01\0\0"), &segment(b"Exif\0\0", b"x")].concat();
        // A table, one scan and the end-of-image marker: nothing after it.
        let rest = [app(0xdb, b"\0table").as_slice(), b"\xff\xda\x00\x02\x12\xff\x00\x34\xff\xd9"].concat();
        let jpeg = [lead.as_slice(), &rest].concat();
        let inserted = merge_original_jpeg_xmp(&jpeg, &packet(2), rules()).unwrap();
        assert!(inserted.starts_with(&lead), "the JFIF and Exif segments stay first");
        assert!(inserted.ends_with(&rest));
        assert_eq!(inserted.len(), jpeg.len() + segment(XMP, packet(2).as_bytes()).len(), "one segment was added, nothing else");
        assert_eq!(crate::embedded(&inserted).xmp.as_deref(), Some(packet(2).as_str()));
        // Updating the packet leaves every byte outside the XMP segment as it was.
        let updated = merge_original_jpeg_xmp(&inserted, &packet(5), rules()).unwrap();
        assert_eq!(crate::parse_xmp(crate::embedded(&updated).xmp.as_deref().unwrap()).unwrap().metadata.rating, Some(5));
        assert!(updated.starts_with(&lead));
        assert!(updated.ends_with(&rest));
        // Only segments the file starts with count: a JFIF segment after a table does not move the insert point.
        let late = [b"\xff\xd8".as_slice(), &app(0xdb, b"\0table"), &app(0xe0, b"JFIF\0"), b"\xff\xd9"].concat();
        let out = merge_original_jpeg_xmp(&late, &packet(2), rules()).unwrap();
        assert!(out.starts_with(&[b"\xff\xd8".as_slice(), &segment(XMP, packet(2).as_bytes())].concat()));
        assert!(out.ends_with(&late[2..]));
    }

    #[test]
    fn original_merge_refuses_what_it_cannot_rewrite() {
        use JpegXmpWriteError::{MultiPicture, SignedContent, TrailingData};
        let p = packet(3);
        let scan = b"\xff\xda\x00\x02\x12\xff\xd9".as_slice();
        let multi = [b"\xff\xd8".as_slice(), &app(0xe2, b"MPF\0II"), scan].concat();
        let trailing = [b"\xff\xd8".as_slice(), scan, b"tail"].concat();
        let signed = [b"\xff\xd8".as_slice(), &app(0xeb, b"JP\0\0"), scan].concat();
        for (jpeg, refusal) in [(&multi, MultiPicture), (&trailing, TrailingData), (&signed, SignedContent)] {
            assert_eq!(merge_original_jpeg_xmp(jpeg, &p, rules()), Err(refusal));
            // The ordinary entry point still prepares the same bytes.
            let plain = merge_jpeg_xmp(jpeg, &p, rules()).unwrap();
            assert_eq!(crate::embedded(&plain).xmp.as_deref(), Some(p.as_str()));
        }
        // Other APP2 and APP11 segments (a colour profile, an unrelated application) are not a reason to refuse.
        let plain_apps = [b"\xff\xd8".as_slice(), &app(0xe2, b"ICC_PROFILE\0\x01\x01"), &app(0xeb, b"other"), scan].concat();
        assert!(merge_original_jpeg_xmp(&plain_apps, &p, rules()).is_ok());
        // A file that is damaged as well as unsupported is still an error, never a panic.
        for bad in [&b"\xff\xd8\xff\xe2\x00\x06MPF"[..], &b"\xff\xd8\xff\xeb\x00"[..], &b"\xff\xd8\xff\xd9\xff"[..]] {
            assert!(merge_original_jpeg_xmp(bad, &p, rules()).is_err());
        }
    }

    #[test]
    fn plain_merge_is_unchanged() {
        // The ordinary entry point keeps its insert point (right after SOI) and still accepts trailing bytes.
        let jpeg = [b"\xff\xd8".as_slice(), &segment(b"Exif\0\0", b"foreign"), b"\xff\xda\x00\x02\x12\xff\x00\x34\xff\xd9tail"].concat();
        let out = merge_jpeg_xmp(&jpeg, &packet(2), rules()).unwrap();
        assert!(out.starts_with(&[b"\xff\xd8".as_slice(), &segment(XMP, packet(2).as_bytes())].concat()));
        assert!(out.ends_with(&jpeg[2..]));
        assert_eq!(merge_original_jpeg_xmp(&jpeg, &packet(2), rules()), Err(JpegXmpWriteError::TrailingData));
    }
}
