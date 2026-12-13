//! Minimal ZIP reader (stored/deflate, size-capped) for GeoNames dumps. Own design from PKWARE APPNOTE.

use std::io::Read;

use crate::GeoError;

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn u16_at(b: &[u8], i: usize) -> Option<u16> {
    let i2 = i.checked_add(1)?;
    Some(u16::from_le_bytes([*b.get(i)?, *b.get(i2)?]))
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    let s: [u8; 4] = b.get(i..i.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_le_bytes(s))
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn bad(what: &str) -> GeoError {
    GeoError::Invalid(format!("not a readable ZIP archive ({what})"))
}

/// Whether the archive path `entry` is the file `name`: equal to it, or `name` inside folders
/// (`x/name`, not `xname` or `._name`).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
fn is_entry(entry: &str, name: &str) -> bool {
    !name.is_empty() && (entry == name || entry.strip_suffix(name).is_some_and(|dir| dir.ends_with('/')))
}

/// The first entry of `zip` named `name` (see [`is_entry`]), at most `max` bytes once unpacked.
/// Every offset is read through `get` with checked arithmetic, and the unpacked size is checked
/// against both `max` and the size the directory claims, and the CRC-32 against the directory's:
/// a hostile or damaged archive is an error, never a panic or an allocation larger than `max`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn extract(zip: &[u8], name: &str, max: u64) -> Result<Vec<u8>, GeoError> {
    let too_large = || GeoError::Invalid(format!("{name} is larger than {max} bytes"));
    // the end-of-directory record sits in the last 22 bytes plus a comment of up to 64 KiB; a
    // signature inside that comment is not the record, so the comment length it states must be
    // exactly what follows it
    let from = zip.len().saturating_sub(65_557);
    let eocd = (from..zip.len().saturating_sub(21))
        .rev()
        .find(|&i| {
            zip.get(i..i.saturating_add(4)) == Some(b"PK\x05\x06")
                && i.checked_add(20).and_then(|c| u16_at(zip, c)).map(usize::from) == Some(zip.len().saturating_sub(i.saturating_add(22)))
        })
        .ok_or_else(|| bad("no directory"))?;
    let at16 = |at: usize, off: usize, what: &str| at.checked_add(off).and_then(|i| u16_at(zip, i)).map(usize::from).ok_or_else(|| bad(what));
    let at32 = |at: usize, off: usize, what: &str| {
        at.checked_add(off).and_then(|i| u32_at(zip, i)).and_then(|v| usize::try_from(v).ok()).ok_or_else(|| bad(what))
    };
    let count = at16(eocd, 10, "directory")?;
    let mut p = at32(eocd, 16, "directory")?;
    for _ in 0..count {
        if zip.get(p..p.saturating_add(4)) != Some(b"PK\x01\x02") {
            return Err(bad("directory entry"));
        }
        let method = at16(p, 10, "entry")?;
        let crc = p.checked_add(16).and_then(|i| u32_at(zip, i)).ok_or_else(|| bad("entry"))?;
        let packed = at32(p, 20, "entry")?;
        let unpacked = u64::try_from(at32(p, 24, "entry")?).map_err(|_| bad("entry"))?;
        let (nlen, xlen, clen) = (at16(p, 28, "entry")?, at16(p, 30, "entry")?, at16(p, 32, "entry")?);
        let local = at32(p, 42, "entry")?;
        let name_at = p.saturating_add(46);
        let entry = zip.get(name_at..name_at.saturating_add(nlen)).ok_or_else(|| bad("entry name"))?;
        p = name_at.saturating_add(nlen).saturating_add(xlen).saturating_add(clen);
        if !is_entry(&String::from_utf8_lossy(entry), name) {
            continue;
        }
        if unpacked > max {
            return Err(too_large());
        }
        if zip.get(local..local.saturating_add(4)) != Some(b"PK\x03\x04") {
            return Err(bad("local header"));
        }
        let start = local.saturating_add(30).saturating_add(at16(local, 26, "local header")?).saturating_add(at16(local, 28, "local header")?);
        let data = zip.get(start..start.saturating_add(packed)).ok_or_else(|| bad("truncated"))?;
        let out = match method {
            0 if u64::try_from(data.len()).unwrap_or(u64::MAX) > max => return Err(too_large()),
            0 => data.to_vec(),
            8 => {
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(data).take(max.saturating_add(1)).read_to_end(&mut out).map_err(|e| bad(&e.to_string()))?;
                out
            }
            m => return Err(bad(&format!("compression method {m}"))),
        };
        let len = u64::try_from(out.len()).unwrap_or(u64::MAX);
        if len > max {
            return Err(too_large());
        }
        if len != unpacked {
            return Err(bad("unpacked size differs from the directory"));
        }
        let mut sum = flate2::Crc::new();
        sum.update(&out);
        if sum.sum() != crc {
            return Err(bad("checksum differs from the directory"));
        }
        return Ok(out);
    }
    Err(GeoError::Invalid(format!("{name} is not in the archive")))
}

/// A one-entry deflated archive (a test fixture for the place names download).
#[doc(hidden)]
pub fn make(name: &str, data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    // writing into a Vec can't fail; an encoder error would give an archive `extract` refuses
    let c = enc.write_all(data).and_then(|()| enc.finish()).unwrap_or_default();
    let mut sum = flate2::Crc::new();
    sum.update(data);
    let crc = sum.sum().to_le_bytes();
    let mut z = Vec::new();
    z.extend_from_slice(b"PK\x03\x04");
    z.extend_from_slice(&[20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
    z.extend_from_slice(&crc);
    z.extend_from_slice(&u32::try_from(c.len()).unwrap_or(u32::MAX).to_le_bytes());
    z.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_le_bytes());
    z.extend_from_slice(&u16::try_from(name.len()).unwrap_or(u16::MAX).to_le_bytes());
    z.extend_from_slice(&[0, 0]);
    z.extend_from_slice(name.as_bytes());
    z.extend_from_slice(&c);
    let cd = z.len();
    z.extend_from_slice(b"PK\x01\x02");
    z.extend_from_slice(&[20, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
    z.extend_from_slice(&crc);
    z.extend_from_slice(&u32::try_from(c.len()).unwrap_or(u32::MAX).to_le_bytes());
    z.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_le_bytes());
    z.extend_from_slice(&u16::try_from(name.len()).unwrap_or(u16::MAX).to_le_bytes());
    z.extend_from_slice(&[0; 12]);
    z.extend_from_slice(&0u32.to_le_bytes());
    z.extend_from_slice(name.as_bytes());
    let cdlen = z.len() - cd;
    z.extend_from_slice(b"PK\x05\x06");
    z.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
    z.extend_from_slice(&u32::try_from(cdlen).unwrap_or(u32::MAX).to_le_bytes());
    z.extend_from_slice(&u32::try_from(cd).unwrap_or(u32::MAX).to_le_bytes());
    z.extend_from_slice(&[0, 0]);
    z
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
            assert!(e.contains("larger than 10 bytes"), "one byte over max: {e}");
        }
    }

    /// A directory that understates the size: the decoder's own bound (max + 1) catches it, and
    /// which check fired is visible in the message.
    #[test]
    fn an_understated_size_is_caught_by_the_decoder_bound() {
        let data = b"hello world";
        let lie = |claimed| build(&[E { claimed, ..deflated("c.txt", data) }], b"");
        let z = lie(10);
        assert!(err(extract(&z, "c.txt", 10)).contains("larger than 10 bytes"), "decoded 11 > max 10");
        assert!(err(extract(&z, "c.txt", 11)).contains("differs from the directory"), "decoded 11 == max, but the directory said 10");
        let big = vec![b'a'; 4096];
        let z = build(&[E { claimed: 10, ..deflated("c.txt", &big) }], b"");
        assert!(err(extract(&z, "c.txt", 100)).contains("larger than 100 bytes"), "bounded read, not 4096 bytes kept");
        // a stored entry whose packed size exceeds both the claim and max is refused before the copy
        let z = build(&[E { claimed: 5, ..stored("c.txt", &big) }], b"");
        assert!(err(extract(&z, "c.txt", 100)).contains("larger than 100 bytes"));
        // an overstated size is refused up front
        let z = build(&[E { claimed: 101, ..deflated("c.txt", data) }], b"");
        assert!(err(extract(&z, "c.txt", 100)).contains("larger than 100 bytes"));
        assert!(err(extract(&z, "c.txt", 101)).contains("differs from the directory"));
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
        // inside a folder is fine, but the first whole match wins
        let z = build(&[stored("old/cities15000.txt", b"one"), stored("cities15000.txt", b"two")], b"");
        assert_eq!(extract(&z, "cities15000.txt", 100).unwrap(), b"one");
        assert_eq!(extract(&z, "old/cities15000.txt", 100).unwrap(), b"one");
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
