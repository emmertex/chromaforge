//! The place-name download is a zip: its one file is taken out by [`lcc_zipread`], which reads the directory strictly
//! and unpacks no more than the caller allows.

use crate::GeoError;

/// The file `name` of `zip` (an entry of that name, or one inside folders: `x/name`), at most `max` bytes once unpacked.
/// A hostile or damaged archive is an error, never a panic or an allocation larger than `max`; two files of the name are
/// an error too (which one is meant would depend on their order).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn extract(zip: &[u8], name: &str, max: u64) -> Result<Vec<u8>, GeoError> {
    use lcc_zipread::ZipError;
    lcc_zipread::extract_slice(zip, name, max).map_err(|e| match e {
        ZipError::Missing(_) => GeoError::Invalid(format!("{name} is not in the archive")),
        ZipError::Format(why) | ZipError::Io(why) => GeoError::Invalid(format!("not a readable ZIP archive ({why})")),
    })
}

/// A one-entry deflated archive (a test fixture for the place names download).
#[doc(hidden)]
pub fn make(name: &str, data: &[u8]) -> Vec<u8> {
    lcc_zipread::fixtures::zip(&[(name, data, true)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_junk() {
        let z = make("cities15000.txt", b"hello world");
        assert_eq!(extract(&z, "cities15000.txt", 100).unwrap(), b"hello world");
        assert!(extract(&z, "cities15000.txt", 5).is_err());
        assert!(extract(&z, "other.txt", 100).is_err());
        assert!(extract(b"PK", "x", 10).is_err());
        for cut in [10, 30, z.len() - 30, z.len() - 5] {
            let _ = extract(&z[..cut], "cities15000.txt", 100);
        }
    }

    /// A directory that understates the unpacked size, or offsets pointing past the end, is refused
    /// without a panic and without unpacking more than `max`.
    #[test]
    fn lying_or_hostile_headers_are_refused() {
        let data = vec![b'a'; 4096];
        let mut z = make("cities15000.txt", &data);
        // the central directory's unpacked size is 24 bytes after its signature
        let cd = (0..z.len()).rev().find(|&i| z.get(i..i + 4) == Some(b"PK\x01\x02")).unwrap();
        z[cd + 24..cd + 28].copy_from_slice(&10u32.to_le_bytes());
        assert!(extract(&z, "cities15000.txt", 100).is_err(), "decoded more than claimed");
        assert!(extract(&z, "cities15000.txt", 1 << 20).is_err(), "size mismatch");
        let mut z = make("cities15000.txt", b"hello");
        let cd = (0..z.len()).rev().find(|&i| z.get(i..i + 4) == Some(b"PK\x01\x02")).unwrap();
        z[cd + 42..cd + 46].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(extract(&z, "cities15000.txt", 100).is_err(), "local header past the end");
        let eocd = z.len() - 22;
        z[eocd + 16..eocd + 20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(extract(&z, "cities15000.txt", 100).is_err(), "directory past the end");
    }

    /// One archive entry for [`build`]; the fields can be bent to make a hostile directory.
    struct E {
        name: String,
        /// The bytes stored after the local header (deflated or raw).
        payload: Vec<u8>,
        method: u16,
        /// The unpacked size and CRC-32 the directory claims.
        claimed: u32,
        crc: u32,
        local_extra: usize,
        central_extra: usize,
        comment: usize,
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut c = flate2::Crc::new();
        c.update(data);
        c.sum()
    }

    fn stored(name: &str, data: &[u8]) -> E {
        let claimed = u32::try_from(data.len()).unwrap();
        E { name: name.into(), payload: data.to_vec(), method: 0, claimed, crc: crc32(data), local_extra: 0, central_extra: 0, comment: 0 }
    }

    fn deflated(name: &str, data: &[u8]) -> E {
        use std::io::Write;
        let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(data).unwrap();
        E { method: 8, payload: enc.finish().unwrap(), ..stored(name, data) }
    }

    /// A multi-entry archive written from the spec, independently of `make`.
    fn build(entries: &[E], archive_comment: &[u8]) -> Vec<u8> {
        let mut z = Vec::new();
        let mut local_at = Vec::new();
        for e in entries {
            local_at.push(u32::try_from(z.len()).unwrap());
            z.extend_from_slice(b"PK\x03\x04");
            z.extend_from_slice(&[20, 0, 0, 0]);
            z.extend_from_slice(&e.method.to_le_bytes());
            z.extend_from_slice(&[0; 4]);
            z.extend_from_slice(&e.crc.to_le_bytes());
            z.extend_from_slice(&u32::try_from(e.payload.len()).unwrap().to_le_bytes());
            z.extend_from_slice(&e.claimed.to_le_bytes());
            z.extend_from_slice(&u16::try_from(e.name.len()).unwrap().to_le_bytes());
            z.extend_from_slice(&u16::try_from(e.local_extra).unwrap().to_le_bytes());
            z.extend_from_slice(e.name.as_bytes());
            z.extend(std::iter::repeat_n(0xAA, e.local_extra));
            z.extend_from_slice(&e.payload);
        }
        let cd = z.len();
        for (e, at) in entries.iter().zip(&local_at) {
            z.extend_from_slice(b"PK\x01\x02");
            z.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
            z.extend_from_slice(&e.method.to_le_bytes());
            z.extend_from_slice(&[0; 4]);
            z.extend_from_slice(&e.crc.to_le_bytes());
            z.extend_from_slice(&u32::try_from(e.payload.len()).unwrap().to_le_bytes());
            z.extend_from_slice(&e.claimed.to_le_bytes());
            z.extend_from_slice(&u16::try_from(e.name.len()).unwrap().to_le_bytes());
            z.extend_from_slice(&u16::try_from(e.central_extra).unwrap().to_le_bytes());
            z.extend_from_slice(&u16::try_from(e.comment).unwrap().to_le_bytes());
            z.extend_from_slice(&[0; 8]);
            z.extend_from_slice(&at.to_le_bytes());
            z.extend_from_slice(e.name.as_bytes());
            z.extend(std::iter::repeat_n(0xBB, e.central_extra));
            z.extend(std::iter::repeat_n(b'c', e.comment));
        }
        let cdlen = z.len() - cd;
        z.extend_from_slice(b"PK\x05\x06");
        z.extend_from_slice(&[0, 0, 0, 0]);
        let n = u16::try_from(entries.len()).unwrap().to_le_bytes();
        z.extend_from_slice(&n);
        z.extend_from_slice(&n);
        z.extend_from_slice(&u32::try_from(cdlen).unwrap().to_le_bytes());
        z.extend_from_slice(&u32::try_from(cd).unwrap().to_le_bytes());
        z.extend_from_slice(&u16::try_from(archive_comment.len()).unwrap().to_le_bytes());
        z.extend_from_slice(archive_comment);
        z
    }

    fn err(r: Result<Vec<u8>, GeoError>) -> String {
        r.unwrap_err().to_string()
    }

    /// `max` against an 11-byte entry: 12 and 11 pass, 10 fails, for deflated and stored entries,
    /// and `make`'s own archives agree with the independent builder.
    #[test]
    fn size_cap_boundary_is_at_max_not_below() {
        let data = b"hello world";
        assert_eq!(data.len(), 11);
        for z in [build(&[deflated("c.txt", data)], b""), build(&[stored("c.txt", data)], b""), make("c.txt", data)] {
            assert_eq!(extract(&z, "c.txt", 12).unwrap(), data);
            assert_eq!(extract(&z, "c.txt", 11).unwrap(), data, "exactly max is allowed");
            let e = err(extract(&z, "c.txt", 10));
            assert!(e.contains("larger than allowed (10 bytes)"), "one byte over max: {e}");
        }
    }

    /// A directory that understates the size: the decoder's own bound (max + 1) catches it, and
    /// which check fired is visible in the message.
    #[test]
    fn an_understated_size_is_caught_by_the_decoder_bound() {
        let data = b"hello world";
        let lie = |claimed| build(&[E { claimed, ..deflated("c.txt", data) }], b"");
        let z = lie(10);
        assert!(err(extract(&z, "c.txt", 10)).contains("longer than the list of files says"), "decoded 11 > what the directory said (10)");
        assert!(err(extract(&z, "c.txt", 11)).contains("longer than the list of files says"), "decoded 11 == max, but the directory said 10");
        let big = vec![b'a'; 4096];
        let z = build(&[E { claimed: 10, ..deflated("c.txt", &big) }], b"");
        assert!(err(extract(&z, "c.txt", 100)).contains("longer than the list of files says"), "bounded read, not 4096 bytes kept");
        // a stored entry whose packed size exceeds both the claim and max is refused before the copy
        let z = build(&[E { claimed: 5, ..stored("c.txt", &big) }], b"");
        assert!(err(extract(&z, "c.txt", 100)).contains("larger than allowed (100 bytes)"));
        // an overstated size is refused up front
        let z = build(&[E { claimed: 101, ..deflated("c.txt", data) }], b"");
        assert!(err(extract(&z, "c.txt", 100)).contains("larger than allowed (100 bytes)"));
        assert!(err(extract(&z, "c.txt", 101)).contains("size differs"));
    }

    #[test]
    fn a_wrong_checksum_is_refused() {
        let z = build(&[E { crc: 0x1234_5678, ..deflated("c.txt", b"hello world") }], b"");
        assert!(err(extract(&z, "c.txt", 100)).contains("checksum"));
        let z = build(&[E { crc: 0, ..stored("c.txt", b"hello world") }], b"");
        assert!(err(extract(&z, "c.txt", 100)).contains("checksum"));
        // the real one passes, and so does the empty file's CRC of zero
        assert!(extract(&build(&[stored("c.txt", b"hello world")], b""), "c.txt", 100).is_ok());
    }

    /// Entries are found by name along the whole directory: extra fields and comments are skipped
    /// over, the local header may differ from the central one, and only a whole file name matches.
    #[test]
    fn the_directory_walk_skips_decoys_and_matches_whole_names() {
        let real = b"real contents";
        let decoy = |name: &str| E { central_extra: 5, comment: 3, local_extra: 2, ..stored(name, b"decoy") };
        let z = build(
            &[
                decoy("a.txt"),
                decoy("xcities15000.txt"),
                decoy("readme_cities15000.txt"),
                decoy("._cities15000.txt"),
                decoy("cities15000.txt.bak"),
                E { local_extra: 7, central_extra: 0, ..deflated("cities15000.txt", real) },
            ],
            b"",
        );
        assert_eq!(extract(&z, "cities15000.txt", 100).unwrap(), real, "local header with a 7-byte extra field the directory does not have");
        assert!(extract(&z, "ities15000.txt", 100).is_err(), "a suffix of a name is not the name");
        assert!(err(extract(&z, "", 100)).contains("not in the archive"), "an empty name matches nothing");
        // inside a folder is fine, but two whole matches are refused: which one is meant would depend on their order
        let z = build(&[stored("old/cities15000.txt", b"one"), stored("cities15000.txt", b"two")], b"");
        assert!(err(extract(&z, "cities15000.txt", 100)).contains("more than one"));
        assert_eq!(extract(&z, "old/cities15000.txt", 100).unwrap(), b"one");
        let z = build(&[stored("old/cities15000.txt", b"one"), stored("other.txt", b"two")], b"");
        assert_eq!(extract(&z, "cities15000.txt", 100).unwrap(), b"one");
        // no entries at all, and a zero-byte entry under a zero cap
        let z = build(&[], b"");
        assert!(err(extract(&z, "c.txt", 100)).contains("not in the archive"));
        for e in [stored("c.txt", b""), deflated("c.txt", b"")] {
            assert_eq!(extract(&build(&[e], b""), "c.txt", 0).unwrap(), b"");
        }
    }

    /// The end-of-directory record is found behind a comment of the longest possible size, and a
    /// comment that itself contains the record's signature does not fool the search.
    #[test]
    fn the_end_record_is_found_behind_any_comment() {
        let e = || [deflated("c.txt", b"hello")];
        let longest = vec![b'x'; 65_535];
        assert_eq!(extract(&build(&e(), &longest), "c.txt", 100).unwrap(), b"hello");
        assert_eq!(extract(&build(&e(), &longest[..65_534]), "c.txt", 100).unwrap(), b"hello");
        let mut tricky = b"before PK\x05\x06".to_vec();
        tricky.extend_from_slice(&[0; 30]);
        tricky.extend_from_slice(b"PK\x05\x06 after");
        assert_eq!(extract(&build(&e(), &tricky), "c.txt", 100).unwrap(), b"hello");
        // junk after the record (not a comment it states) leaves nothing to find
        let mut z = build(&e(), b"");
        z.extend_from_slice(b"junk");
        assert!(extract(&z, "c.txt", 100).is_err());
        // a signature with nothing behind it
        assert!(extract(b"PK\x05\x06", "c.txt", 100).is_err());
    }

    #[test]
    fn unsupported_methods_are_refused_by_name() {
        for m in [1u16, 9, 12, 14, 93] {
            let z = build(&[E { method: m, ..stored("c.txt", b"hello") }], b"");
            assert!(err(extract(&z, "c.txt", 100)).contains(&format!("compression method {m}")), "{m}");
        }
        // method 8 over bytes that are not a deflate stream
        let z = build(&[E { method: 8, ..stored("c.txt", &[0xFF; 16]) }], b"");
        assert!(extract(&z, "c.txt", 100).is_err());
    }
}
