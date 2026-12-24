//! Bounds-checked big-endian reader and writer helpers.

use crate::error::{PsdError, Result};

/// Longest swatch/contour name read or written by the `.aco`, `.ase` and `.shc` readers and writers,
/// in UTF-16 code units (Photoshop's own limit is far lower). The one statement of that cap.
pub(crate) const MAX_NAME_UNITS: usize = 1024;

/// UTF-16 code units capped at `max` without splitting a surrogate pair (shared by the swatch,
/// contour, brush and pattern writers).
pub(crate) fn utf16_units(name: &str, max: usize) -> Vec<u16> {
    let mut units = Vec::new();
    for c in name.chars() {
        if units.len() + c.len_utf16() > max {
            break;
        }
        let mut buf = [0u16; 2];
        units.extend_from_slice(c.encode_utf16(&mut buf));
    }
    units
}

/// Bounds-checked cursor; big-endian by default, little-endian via [`Reader::new_little`] ([`crate::tiff`]).
#[derive(Debug, Clone)]
pub(crate) struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    little: bool,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0, little: false }
    }

    pub(crate) fn new_little(data: &'a [u8]) -> Self {
        Reader { data, pos: 0, little: true }
    }

    pub(crate) fn pos(&self) -> usize {
        self.pos
    }

    pub(crate) fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    pub(crate) fn peek_rest(&self) -> &'a [u8] {
        self.data.get(self.pos..).unwrap_or_default()
    }

    pub(crate) fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.remaining() {
            return Err(PsdError::UnexpectedEof { offset: self.pos, needed: n - self.remaining() });
        }
        let end = self.pos.checked_add(n).ok_or(PsdError::LimitExceeded("length overflow"))?;
        let s = self.data.get(self.pos..end).ok_or(PsdError::UnexpectedEof { offset: self.pos, needed: n })?;
        self.pos = end;
        Ok(s)
    }

    pub(crate) fn bytes_u64(&mut self, n: u64) -> Result<&'a [u8]> {
        let n = usize::try_from(n).map_err(|_| PsdError::LimitExceeded("length exceeds address space"))?;
        self.bytes(n)
    }

    pub(crate) fn sub(&mut self, n: u64) -> Result<Reader<'a>> {
        let little = self.little;
        Ok(Reader { data: self.bytes_u64(n)?, pos: 0, little })
    }

    pub(crate) fn skip(&mut self, n: usize) -> Result<()> {
        self.bytes(n).map(|_| ())
    }

    pub(crate) fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        let s = self.bytes(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(s);
        Ok(out)
    }

    pub(crate) fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    pub(crate) fn u16(&mut self) -> Result<u16> {
        let b = self.array()?;
        Ok(if self.little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }
    pub(crate) fn i16(&mut self) -> Result<i16> {
        let b = self.array()?;
        Ok(if self.little { i16::from_le_bytes(b) } else { i16::from_be_bytes(b) })
    }
    pub(crate) fn u32(&mut self) -> Result<u32> {
        let b = self.array()?;
        Ok(if self.little { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    }
    pub(crate) fn i32(&mut self) -> Result<i32> {
        let b = self.array()?;
        Ok(if self.little { i32::from_le_bytes(b) } else { i32::from_be_bytes(b) })
    }
    pub(crate) fn u64(&mut self) -> Result<u64> {
        let b = self.array()?;
        Ok(if self.little { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) })
    }
    pub(crate) fn i64(&mut self) -> Result<i64> {
        let b = self.array()?;
        Ok(if self.little { i64::from_le_bytes(b) } else { i64::from_be_bytes(b) })
    }
    pub(crate) fn f64(&mut self) -> Result<f64> {
        let b = self.array()?;
        Ok(if self.little { f64::from_le_bytes(b) } else { f64::from_be_bytes(b) })
    }

    /// Reads a length field that is 4 bytes, or 8 bytes when `long`.
    pub(crate) fn len_field(&mut self, long: bool) -> Result<u64> {
        if long { self.u64() } else { Ok(u64::from(self.u32()?)) }
    }

    /// Returns `Err` unless `count * min_item_size` bytes remain. Used to
    /// validate element counts before allocating.
    pub(crate) fn check_count(&self, count: u64, min_item_size: u64) -> Result<()> {
        let need = count.saturating_mul(min_item_size);
        if need > self.remaining() as u64 {
            return Err(PsdError::UnexpectedEof { offset: self.pos, needed: usize::try_from(need - self.remaining() as u64).unwrap_or(usize::MAX) });
        }
        Ok(())
    }
}

/// Big-endian writing helpers on `Vec<u8>`.
pub(crate) trait WriteExt {
    fn put_u8(&mut self, v: u8);
    fn put_u16(&mut self, v: u16);
    fn put_i16(&mut self, v: i16);
    fn put_u32(&mut self, v: u32);
    fn put_i32(&mut self, v: i32);
    fn put_u64(&mut self, v: u64);
    fn put_i64(&mut self, v: i64);
    fn put_f64(&mut self, v: f64);
    fn put(&mut self, b: &[u8]);
    /// Writes a length field (4 or 8 bytes).
    fn put_len(&mut self, v: u64, long: bool) -> Result<()>;
    /// Reserves a length placeholder, returning its position.
    fn begin_len(&mut self, long: bool) -> usize;
    /// Back-patches a placeholder with the number of bytes written since.
    fn end_len(&mut self, at: usize, long: bool) -> Result<()>;
}

impl WriteExt for Vec<u8> {
    fn put_u8(&mut self, v: u8) {
        self.push(v);
    }
    fn put_u16(&mut self, v: u16) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn put_i16(&mut self, v: i16) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn put_u32(&mut self, v: u32) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn put_i32(&mut self, v: i32) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn put_u64(&mut self, v: u64) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn put_i64(&mut self, v: i64) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn put_f64(&mut self, v: f64) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn put(&mut self, b: &[u8]) {
        self.extend_from_slice(b);
    }
    fn put_len(&mut self, v: u64, long: bool) -> Result<()> {
        if long {
            self.put_u64(v);
        } else {
            let v = u32::try_from(v).map_err(|_| PsdError::LimitExceeded("section too large for 32-bit length (use PSB)"))?;
            self.put_u32(v);
        }
        Ok(())
    }
    fn begin_len(&mut self, long: bool) -> usize {
        let at = self.len();
        self.extend_from_slice(if long { &[0u8; 8] } else { &[0u8; 4] });
        at
    }
    fn end_len(&mut self, at: usize, long: bool) -> Result<()> {
        let hdr = if long { 8 } else { 4 };
        let n = (self.len() - at - hdr) as u64;
        if long {
            self[at..at + 8].copy_from_slice(&n.to_be_bytes());
        } else {
            let v = u32::try_from(n).map_err(|_| PsdError::LimitExceeded("section too large for 32-bit length (use PSB)"))?;
            self[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
        Ok(())
    }
}

/// Reads a Pascal string (length byte + bytes) whose total size is padded to
/// a multiple of `align`. Returns the raw name bytes.
pub(crate) fn read_pascal(r: &mut Reader<'_>, align: usize) -> Result<Vec<u8>> {
    let n = r.u8()? as usize;
    let name = r.bytes(n)?.to_vec();
    let total = 1 + n;
    let pad = (align - total % align) % align;
    r.skip(pad)?;
    Ok(name)
}

pub(crate) fn write_pascal(out: &mut Vec<u8>, name: &[u8], align: usize) {
    let n = name.len().min(255);
    out.put_u8(n as u8);
    out.put(&name[..n]);
    let total = 1 + n;
    let pad = (align - total % align) % align;
    out.extend(std::iter::repeat_n(0u8, pad));
}

/// Decodes legacy (Pascal) names: UTF-8 when valid, otherwise Latin-1.
pub(crate) fn decode_legacy_name(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_owned(),
        Err(_) => b.iter().map(|&c| c as char).collect(),
    }
}

/// Encodes a name for a legacy Pascal field: non-ASCII chars become `?`.
pub(crate) fn encode_legacy_name(s: &str) -> Vec<u8> {
    s.chars().map(|c| if c.is_ascii() && !c.is_ascii_control() { c as u8 } else { b'?' }).take(255).collect()
}

/// Reads a Photoshop Unicode string: u32 code-unit count + UTF-16BE units.
pub(crate) fn read_unicode_units(r: &mut Reader<'_>) -> Result<Vec<u16>> {
    let n = r.u32()? as u64;
    r.check_count(n, 2)?;
    let mut v = Vec::with_capacity(n as usize);
    for _ in 0..n {
        v.push(r.u16()?);
    }
    Ok(v)
}

/// A UTF-16 name as read by [`read_utf16_name`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Utf16Name {
    /// The name: at most the cap's units, trailing NULs removed, unpaired surrogates replaced.
    pub text: String,
    /// Units past the cap were dropped and at least one of them was not a NUL.
    pub truncated: bool,
    /// The last unit the file counted for the name was a NUL.
    pub terminated: bool,
}

/// Reads `count` big-endian UTF-16 units, keeps the first `cap` and consumes the rest. The one
/// name reader of the swatch, contour, brush and pattern parsers.
///
/// `count` is checked against the bytes left before anything is allocated, and at most `cap`
/// units are held. A cut that would end between the halves of a surrogate pair also drops the
/// first half, so the cut never leaves an unpaired surrogate (the writers cut the same way, see
/// [`utf16_units`]). The caller decides what an over-long name means: the readers here keep the
/// first `cap` units and say so through [`Utf16Name::truncated`]; a format that refuses one
/// checks `count` before calling.
pub(crate) fn read_utf16_name(r: &mut Reader<'_>, count: u64, cap: usize) -> Result<Utf16Name> {
    r.check_count(count, 2)?;
    let n = usize::try_from(count).map_err(|_| PsdError::LimitExceeded("name length exceeds address space"))?;
    let raw = r.bytes(n.checked_mul(2).ok_or(PsdError::LimitExceeded("name length exceeds address space"))?)?;
    let all = raw.as_chunks::<2>().0;
    let keep = n.min(cap);
    let mut units: Vec<u16> = all.iter().take(keep).map(|c| u16::from_be_bytes(*c)).collect();
    let truncated = all.iter().skip(keep).any(|c| *c != [0, 0]);
    if truncated && units.last().is_some_and(|u| (0xD800..0xDC00).contains(u)) {
        units.pop();
    }
    while units.last() == Some(&0) {
        units.pop();
    }
    Ok(Utf16Name { text: String::from_utf16_lossy(&units), truncated, terminated: all.last() == Some(&[0, 0]) })
}

pub(crate) fn write_unicode_units(out: &mut Vec<u8>, units: &[u16]) {
    out.put_u32(units.len() as u32);
    for &u in units {
        out.put_u16(u);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_count_rejects_huge() {
        let r = Reader::new(&[0; 8]);
        assert!(r.check_count(u64::MAX, 4).is_err());
        assert!(r.check_count(2, 4).is_ok());
        assert!(r.check_count(3, 4).is_err());
    }

    #[test]
    fn pascal_padding() {
        for (name, align, total) in
            [(&b""[..], 2, 2), (&b"a"[..], 2, 2), (&b"ab"[..], 2, 4), (&b""[..], 4, 4), (&b"abc"[..], 4, 4), (&b"abcd"[..], 4, 8)]
        {
            let mut v = Vec::new();
            write_pascal(&mut v, name, align);
            assert_eq!(v.len(), total, "{name:?} align {align}");
            let mut r = Reader::new(&v);
            assert_eq!(read_pascal(&mut r, align).unwrap(), name);
            assert!(r.is_empty());
        }
    }

    #[test]
    fn legacy_names() {
        assert_eq!(decode_legacy_name(b"Layer 1"), "Layer 1");
        assert_eq!(decode_legacy_name(&[0x41, 0xe9]), "A\u{e9}");
        assert_eq!(encode_legacy_name("h\u{e9}llo"), b"h?llo");
    }

    #[test]
    fn unicode_units_roundtrip() {
        let mut v = Vec::new();
        write_unicode_units(&mut v, &[0x48, 0x69, 0]);
        let mut r = Reader::new(&v);
        assert_eq!(read_unicode_units(&mut r).unwrap(), vec![0x48, 0x69, 0]);
        let mut r = Reader::new(&[0xff, 0xff, 0xff, 0xff]);
        assert!(read_unicode_units(&mut r).is_err());
    }

    fn be(units: &[u16]) -> Vec<u8> {
        units.iter().flat_map(|u| u.to_be_bytes()).collect()
    }

    fn name(units: &[u16], cap: usize) -> Utf16Name {
        let b = be(units);
        read_utf16_name(&mut Reader::new(&b), units.len() as u64, cap).unwrap()
    }

    #[test]
    fn utf16_name_cap_boundary() {
        let a = |n: usize| vec![u16::from(b'a'); n];
        // Just below, at and just above the cap: only the unit past it is dropped, and says so.
        for (n, kept, truncated) in [(3usize, 3usize, false), (4, 4, false), (5, 4, true)] {
            let got = name(&a(n), 4);
            assert_eq!((got.text.len(), got.truncated), (kept, truncated), "{n} units, cap 4");
        }
        // A NUL past the cap is the terminator, not lost text.
        let mut v = a(4);
        v.push(0);
        let got = name(&v, 4);
        assert_eq!((got.text.as_str(), got.truncated, got.terminated), ("aaaa", false, true));
        // Interior and trailing NULs: only trailing ones are removed.
        assert_eq!(name(&[0x61, 0, 0x62, 0, 0], 16).text, "a\0b");
        assert_eq!(name(&[], 4), Utf16Name { text: String::new(), truncated: false, terminated: false });
    }

    #[test]
    fn utf16_name_cut_never_splits_a_surrogate_pair() {
        // U+1F600 is the pair D83D DE00; cap 3 lands between its halves.
        let units = [0x61, 0x62, 0xD83D, 0xDE00, 0x63];
        let got = name(&units, 3);
        assert_eq!(got.text, "ab", "the first half goes with the second");
        assert!(got.truncated);
        // A pair that fits whole is kept.
        assert_eq!(name(&units, 4).text, "ab\u{1F600}");
    }

    #[test]
    fn utf16_name_counts_beyond_the_data_are_errors() {
        let b = be(&[0x61, 0x62]);
        for count in [3u64, u64::from(u32::MAX), u64::MAX] {
            assert!(read_utf16_name(&mut Reader::new(&b), count, 1024).is_err(), "{count}");
        }
        // A cap of zero keeps nothing but still consumes the units.
        let mut r = Reader::new(&b);
        let got = read_utf16_name(&mut r, 2, 0).unwrap();
        assert_eq!((got.text.as_str(), got.truncated, r.remaining()), ("", true, 0));
    }

    /// The swatch, contour and palette readers cut a name the same way (they used to carry a copy
    /// of the reader each).
    #[test]
    fn swatch_and_contour_readers_agree_on_an_over_long_name() {
        let mut units = vec![u16::from(b'a'); MAX_NAME_UNITS - 1];
        units.extend([0xD83D, 0xDE00]); // the pair straddles the cap
        units.extend([u16::from(b'z'); 5]);
        units.push(0);
        let want = "a".repeat(MAX_NAME_UNITS - 1);
        let n32 = (units.len() as u32).to_be_bytes();
        let n16 = (units.len() as u16).to_be_bytes();

        let mut aco = vec![0, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        aco.extend(n32);
        aco.extend(be(&units));
        assert_eq!(crate::aco::parse(&aco).unwrap().swatches[0].name, want);

        let mut shc = b"8BFS".to_vec();
        shc.extend([0, 1, 0, 0, 0, 1, 0, 0, 0, 1]);
        shc.extend(n32);
        shc.extend(be(&units));
        shc.extend([0, 0]); // no points
        shc.extend([0; 8]);
        assert_eq!(crate::shc::parse(&shc).unwrap()[0].name, want);

        let mut ase = b"ASEF".to_vec();
        ase.extend([0, 1, 0, 0, 0, 0, 0, 1, 0, 1]);
        let mut body = n16.to_vec();
        body.extend(be(&units));
        body.extend(b"Gray");
        body.extend(0f32.to_bits().to_be_bytes());
        body.extend([0, 2]);
        ase.extend((body.len() as u32).to_be_bytes());
        ase.extend(body);
        let parsed = crate::ase::parse(&ase).unwrap();
        let crate::ase::AseEntry::Swatch(s) = &parsed.entries[0] else { panic!("a swatch") };
        assert_eq!(s.name, want);
    }

    #[test]
    fn reader_never_reads_past_the_end() {
        let mut r = Reader::new(&[1, 2, 3]);
        assert!(r.bytes(usize::MAX).is_err());
        assert_eq!(r.remaining(), 3);
        assert!(r.skip(4).is_err());
        assert_eq!(r.bytes(3).unwrap(), &[1, 2, 3]);
        assert!(r.peek_rest().is_empty() && r.u8().is_err());
    }
}
