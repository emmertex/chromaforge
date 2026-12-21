//! Zip archives written by hand for tests: right CRC-32s, sizes and offsets, so a test can break exactly one thing.

use miniz_oxide::deflate::compress_to_vec;

fn put16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_le_bytes());
}

fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// A zip of `(name, bytes, deflate)` files, in that order, with no comment. Meant for small fixtures: sizes and
/// offsets are 32-bit, and one that does not fit is cut short (never a panic).
pub fn zip(files: &[(&str, &[u8], bool)]) -> Vec<u8> {
    let (mut out, mut dir) = (Vec::new(), Vec::new());
    for (name, data, deflate) in files {
        let packed = if *deflate { compress_to_vec(data, 6) } else { data.to_vec() };
        let method: u16 = if *deflate { 8 } else { 0 };
        let offset = u32::try_from(out.len()).unwrap_or(u32::MAX);
        let crc = crc32fast::hash(data);
        let (packed_len, size, name_len) = (
            u32::try_from(packed.len()).unwrap_or(u32::MAX),
            u32::try_from(data.len()).unwrap_or(u32::MAX),
            u16::try_from(name.len()).unwrap_or(u16::MAX),
        );
        put32(&mut out, 0x0403_4b50);
        out.extend_from_slice(&[20, 0, 0, 0]);
        put16(&mut out, method);
        out.extend_from_slice(&[0, 0, 0, 0]);
        put32(&mut out, crc);
        put32(&mut out, packed_len);
        put32(&mut out, size);
        put16(&mut out, name_len);
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&packed);
        put32(&mut dir, 0x0201_4b50);
        dir.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
        put16(&mut dir, method);
        dir.extend_from_slice(&[0, 0, 0, 0]);
        put32(&mut dir, crc);
        put32(&mut dir, packed_len);
        put32(&mut dir, size);
        put16(&mut dir, name_len);
        dir.extend_from_slice(&[0; 12]);
        put32(&mut dir, offset);
        dir.extend_from_slice(name.as_bytes());
    }
    let cd_offset = u32::try_from(out.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&dir);
    put32(&mut out, 0x0605_4b50);
    out.extend_from_slice(&[0, 0, 0, 0]);
    let count = u16::try_from(files.len()).unwrap_or(u16::MAX);
    put16(&mut out, count);
    put16(&mut out, count);
    put32(&mut out, u32::try_from(dir.len()).unwrap_or(u32::MAX));
    put32(&mut out, cd_offset);
    put16(&mut out, 0);
    out
}

/// Where the central directory and the end record of a zip from [`zip`] start.
pub fn places(zip: &[u8]) -> (usize, usize) {
    let eocd = zip.len().saturating_sub(super::EOCD_SIZE);
    let dir = zip
        .get(eocd.saturating_add(16)..eocd.saturating_add(20))
        .and_then(|b| <[u8; 4]>::try_from(b).ok())
        .map_or(0, |b| u32::from_le_bytes(b) as usize);
    (dir, eocd)
}

/// Write `v` at `at` in `zip` (little endian); a place past the end is left alone.
pub fn set16(zip: &mut [u8], at: usize, v: u16) {
    if let Some(s) = zip.get_mut(at..at.saturating_add(2)) {
        s.copy_from_slice(&v.to_le_bytes());
    }
}

/// [`set16`] for 32 bits.
pub fn set32(zip: &mut [u8], at: usize, v: u32) {
    if let Some(s) = zip.get_mut(at..at.saturating_add(4)) {
        s.copy_from_slice(&v.to_le_bytes());
    }
}

/// The first four bytes at `at`, as a number.
pub fn get32(zip: &[u8], at: usize) -> u32 {
    zip.get(at..at.saturating_add(4)).and_then(|b| <[u8; 4]>::try_from(b).ok()).map_or(0, u32::from_le_bytes)
}
