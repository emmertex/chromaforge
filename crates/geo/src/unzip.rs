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

/// The entry of `zip` whose name ends with `name`, at most `max` bytes once unpacked. Every
/// offset is read through `get` with checked arithmetic, and the unpacked size is checked against
/// both `max` and the size the directory claims: a hostile archive is an error, never a panic or
/// an allocation larger than `max`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub fn extract(zip: &[u8], name: &str, max: u64) -> Result<Vec<u8>, GeoError> {
    let too_large = || GeoError::Invalid(format!("{name} is larger than {max} bytes"));
    // the end-of-directory record sits in the last 22 bytes plus a comment of up to 64 KiB
    let from = zip.len().saturating_sub(65_557);
    let eocd = (from..zip.len().saturating_sub(21))
        .rev()
        .find(|&i| zip.get(i..i.saturating_add(4)) == Some(b"PK\x05\x06"))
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
        let packed = at32(p, 20, "entry")?;
        let unpacked = u64::try_from(at32(p, 24, "entry")?).map_err(|_| bad("entry"))?;
        let (nlen, xlen, clen) = (at16(p, 28, "entry")?, at16(p, 30, "entry")?, at16(p, 32, "entry")?);
        let local = at32(p, 42, "entry")?;
        let name_at = p.saturating_add(46);
        let entry = zip.get(name_at..name_at.saturating_add(nlen)).ok_or_else(|| bad("entry name"))?;
        p = name_at.saturating_add(nlen).saturating_add(xlen).saturating_add(clen);
        if !String::from_utf8_lossy(entry).ends_with(name) {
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
    let mut z = Vec::new();
    z.extend_from_slice(b"PK\x03\x04");
    z.extend_from_slice(&[20, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    z.extend_from_slice(&u32::try_from(c.len()).unwrap_or(u32::MAX).to_le_bytes());
    z.extend_from_slice(&u32::try_from(data.len()).unwrap_or(u32::MAX).to_le_bytes());
    z.extend_from_slice(&u16::try_from(name.len()).unwrap_or(u16::MAX).to_le_bytes());
    z.extend_from_slice(&[0, 0]);
    z.extend_from_slice(name.as_bytes());
    z.extend_from_slice(&c);
    let cd = z.len();
    z.extend_from_slice(b"PK\x01\x02");
    z.extend_from_slice(&[20, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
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
}
