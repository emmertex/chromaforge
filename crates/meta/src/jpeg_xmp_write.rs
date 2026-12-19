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
}

impl std::fmt::Display for JpegXmpWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidJpeg => "invalid or truncated JPEG marker stream",
            Self::AmbiguousXmp => "multiple or extended JPEG XMP packets require manual reconciliation",
            Self::InvalidXmp => "invalid or unmergeable XMP packet",
            Self::PacketTooLarge => "XMP packet exceeds the JPEG APP1 size limit",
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
    use JpegXmpWriteError::{AmbiguousXmp, InvalidJpeg, InvalidXmp, PacketTooLarge};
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
    let packet = match old {
        Some((_, _, previous)) => merge_xmp(previous, fresh, rules).map_err(|_| InvalidXmp)?,
        None => fresh.to_owned(),
    };
    let len = XMP.len().checked_add(packet.len()).and_then(|n| n.checked_add(2)).and_then(|n| u16::try_from(n).ok()).ok_or(PacketTooLarge)?;
    let (start, end) = old.map(|(a, b, _)| (a, b)).unwrap_or((2, 2));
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
}
