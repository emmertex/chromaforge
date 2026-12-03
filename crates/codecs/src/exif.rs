//! Minimal, bounds-checked TIFF/EXIF walking: just what decoding needs (orientation, embedded
//! thumbnail, colour-space hint). Full EXIF parsing lives in `lcc-meta`. A directory is read as `lcc-tiff` reads it
//! (one entry limit, [`lcc_tiff::DEFAULT_MAX_ENTRIES`]), so a file reads the same here and there (FX-240).

/// Byte-order aware reader over a TIFF-structured blob.
#[derive(Clone, Copy)]
pub(crate) struct Tiff<'a> {
    pub data: &'a [u8],
    le: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Entry {
    pub tag: u16,
    pub typ: u16,
    pub count: u32,
    /// Offset of the 4-byte value/offset field within `data`.
    pub value_pos: usize,
}

impl<'a> Tiff<'a> {
    pub fn new(data: &'a [u8]) -> Option<Tiff<'a>> {
        let le = match data.get(0..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        Some(Tiff { data, le })
    }
    pub fn u16_at(&self, pos: usize) -> Option<u16> {
        let b = self.data.get(pos..pos.checked_add(2)?)?;
        Some(if self.le { u16::from_le_bytes([b[0], b[1]]) } else { u16::from_be_bytes([b[0], b[1]]) })
    }
    pub fn u32_at(&self, pos: usize) -> Option<u32> {
        let b = self.data.get(pos..pos.checked_add(4)?)?;
        let a = [b[0], b[1], b[2], b[3]];
        Some(if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) })
    }
    pub fn first_ifd(&self) -> Option<usize> {
        let magic = self.u16_at(2)?;
        if magic != 42 {
            return None;
        }
        Some(self.u32_at(4)? as usize)
    }
    /// Entries of the IFD at `pos` and the offset of the next IFD (0 = none), read as `lcc-tiff` reads a directory
    /// ([`lcc_tiff::directory_entries`], with its [`lcc_tiff::DEFAULT_MAX_ENTRIES`] limit): the declared count cut to
    /// the entries the data holds and to that limit, and the next IFD followed only when the whole table was read.
    /// `None` for an empty directory or one with no room for an entry.
    pub fn ifd(&self, pos: usize) -> Option<(Vec<Entry>, usize)> {
        let order = if self.le { lcc_tiff::ByteOrder::Little } else { lcc_tiff::ByteOrder::Big };
        let dir = lcc_tiff::directory_entries(self.data, u64::try_from(pos).ok()?, order, false, lcc_tiff::DEFAULT_MAX_ENTRIES).ok()?;
        let entries = dir
            .positions()
            .map(|e| {
                Some(Entry {
                    tag: self.u16_at(e)?,
                    typ: self.u16_at(e.checked_add(2)?)?,
                    count: self.u32_at(e.checked_add(4)?)?,
                    value_pos: e.checked_add(8)?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        let whole = u64::try_from(entries.len()).is_ok_and(|n| n == dir.declared());
        let next = match whole.then(|| pos.checked_add(2)?.checked_add(entries.len().checked_mul(12)?)).flatten() {
            Some(at) => self.u32_at(at).unwrap_or(0) as usize,
            None => 0,
        };
        Some((entries, next))
    }
    /// First value of a SHORT/LONG entry.
    pub fn uint(&self, e: &Entry) -> Option<u32> {
        match e.typ {
            3 => self.u16_at(e.value_pos).map(u32::from),
            4 | 13 => self.u32_at(e.value_pos),
            1 | 7 => self.data.get(e.value_pos).map(|b| *b as u32),
            _ => None,
        }
    }
    /// Raw bytes of an entry's value (for ASCII/UNDEFINED/BYTE types).
    pub fn bytes(&self, e: &Entry) -> Option<&'a [u8]> {
        let size = match e.typ {
            1 | 2 | 6 | 7 => 1usize,
            3 | 8 => 2,
            4 | 9 | 11 | 13 => 4,
            5 | 10 | 12 => 8,
            _ => return None,
        };
        let len = size.checked_mul(e.count as usize)?;
        let start = if len <= 4 { e.value_pos } else { self.u32_at(e.value_pos)? as usize };
        self.data.get(start..start.checked_add(len)?)
    }
}

/// What the decoder cares about from an EXIF (TIFF-structured) blob.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct ExifSummary {
    pub orientation: Option<u16>,
    /// (offset, length) of the IFD1 JPEG thumbnail within the blob.
    pub thumbnail: Option<(usize, usize)>,
    /// EXIF ColorSpace = 0xFFFF with InteropIndex "R03" (Adobe RGB (1998) "option" files).
    pub adobe_rgb_hint: bool,
}

pub(crate) fn summarize(blob: &[u8]) -> ExifSummary {
    let mut s = ExifSummary::default();
    let Some(t) = Tiff::new(blob) else { return s };
    let Some(ifd0) = t.first_ifd() else { return s };
    let Some((entries, next)) = t.ifd(ifd0) else { return s };
    let mut exif_ifd = None;
    for e in &entries {
        match e.tag {
            0x0112 => s.orientation = t.uint(e).map(|v| v as u16).filter(|v| (1..=8).contains(v)),
            0x8769 => exif_ifd = t.uint(e).map(|v| v as usize),
            _ => {}
        }
    }
    if next != 0
        && next != ifd0
        && let Some((e1, _)) = t.ifd(next)
    {
        let off = e1.iter().find(|e| e.tag == 0x0201).and_then(|e| t.uint(e));
        let len = e1.iter().find(|e| e.tag == 0x0202).and_then(|e| t.uint(e));
        if let (Some(o), Some(l)) = (off, len) {
            let (o, l) = (o as usize, l as usize);
            if l > 4 && o.checked_add(l).is_some_and(|end| end <= blob.len()) && blob[o..o + 2] == [0xFF, 0xD8] {
                s.thumbnail = Some((o, l));
            }
        }
    }
    if let Some(p) = exif_ifd
        && let Some((ee, _)) = t.ifd(p)
    {
        let cs = ee.iter().find(|e| e.tag == 0xA001).and_then(|e| t.uint(e));
        let interop = ee.iter().find(|e| e.tag == 0xA005).and_then(|e| t.uint(e));
        if cs == Some(0xFFFF)
            && let Some((ie, _)) = interop.and_then(|p| t.ifd(p as usize))
        {
            s.adobe_rgb_hint = ie.iter().any(|e| e.tag == 1 && t.bytes(e).is_some_and(|b| b.starts_with(b"R03")));
        }
    }
    s
}

/// Build a tiny EXIF blob (little-endian TIFF) with just an orientation tag. Used by tests and by
/// callers that need to stamp orientation on export when no source EXIF exists.
pub fn minimal_exif(orientation: u16) -> Vec<u8> {
    let mut v = Vec::with_capacity(26);
    v.extend_from_slice(b"II");
    v.extend_from_slice(&42u16.to_le_bytes());
    v.extend_from_slice(&8u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&0x0112u16.to_le_bytes());
    v.extend_from_slice(&3u16.to_le_bytes());
    v.extend_from_slice(&1u32.to_le_bytes());
    v.extend_from_slice(&orientation.to_le_bytes());
    v.extend_from_slice(&[0, 0]);
    v.extend_from_slice(&0u32.to_le_bytes());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_roundtrips_and_garbage_reads_as_nothing() {
        for o in 1..=8 {
            assert_eq!(summarize(&minimal_exif(o)).orientation, Some(o));
        }
        // garbage ok
        {
            assert_eq!(summarize(b"II*\0\xff\xff\xff\xff"), ExifSummary::default());
            assert_eq!(summarize(&[]), ExifSummary::default());
        }
    }

    /// A little-endian TIFF whose IFD0 declares `declared` entries and holds `present` of them: entry `at` (if any) is
    /// Orientation = 6, the others ImageWidth. `next` is the next-IFD pointer after the table (when the table is whole).
    fn tiff_with_ifd0(declared: u16, present: usize, at: Option<usize>, next: u32) -> Vec<u8> {
        let mut v = b"II*\0\x08\0\0\0".to_vec();
        v.extend_from_slice(&declared.to_le_bytes());
        for i in 0..present {
            let (tag, value) = if Some(i) == at { (0x0112u16, 6u16) } else { (0x0100, 0) };
            v.extend_from_slice(&tag.to_le_bytes());
            v.extend_from_slice(&3u16.to_le_bytes());
            v.extend_from_slice(&1u32.to_le_bytes());
            v.extend_from_slice(&value.to_le_bytes());
            v.extend_from_slice(&[0, 0]);
        }
        v.extend_from_slice(&next.to_le_bytes());
        v
    }

    /// `tiff_with_ifd0` followed by an IFD1 holding a JPEG thumbnail (SOI + padding), which IFD0's next pointer names.
    fn tiff_with_thumbnail(entries: u16, at: Option<usize>) -> Vec<u8> {
        let ifd1 = 8 + 2 + entries as usize * 12 + 4;
        let mut v = tiff_with_ifd0(entries, entries as usize, at, ifd1 as u32);
        let thumb = ifd1 + 2 + 2 * 12 + 4;
        v.extend_from_slice(&2u16.to_le_bytes());
        for (tag, value) in [(0x0201u16, thumb as u32), (0x0202, 6)] {
            v.extend_from_slice(&tag.to_le_bytes());
            v.extend_from_slice(&4u16.to_le_bytes());
            v.extend_from_slice(&1u32.to_le_bytes());
            v.extend_from_slice(&value.to_le_bytes());
        }
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&[0xFF, 0xD8, 0xFF, 0xD9, 0, 0]);
        v
    }

    /// The entry limit is the one `lcc-tiff` applies, at, just below and just above it, and at the old 4096: an IFD0 of
    /// 4097..8192 entries no longer reads as nothing (its orientation was lost, a rotated photo shown upright).
    #[test]
    fn the_entry_limit_is_lcc_tiffs_at_below_and_above() {
        let limit = lcc_tiff::DEFAULT_MAX_ENTRIES;
        assert_eq!(limit, 8192, "the boundaries below are written for this limit");
        for n in [1usize, 4095, 4096, 4097, 8191, 8192, 8193, 9000, 65_535] {
            // Orientation last in the table: read when the table is read to its end, else cut off
            let blob = tiff_with_ifd0(n as u16, n, Some(n - 1), 0);
            let want = (n <= limit).then_some(6);
            assert_eq!(summarize(&blob).orientation, want, "{n} entries, orientation last");
            // Orientation first: read whatever the count
            let blob = tiff_with_ifd0(n as u16, n, Some(0), 0);
            assert_eq!(summarize(&blob).orientation, Some(6), "{n} entries, orientation first");
            // the entries read are as many as `lcc-tiff` reads from the same bytes
            let t = Tiff::new(&blob).unwrap();
            let (entries, _) = t.ifd(8).unwrap();
            let shared = lcc_tiff::directory_entries(&blob, 8, lcc_tiff::ByteOrder::Little, false, limit).unwrap();
            assert_eq!((entries.len(), shared.read()), (n.min(limit), n.min(limit)), "{n} entries");
        }
    }

    /// The next IFD (the thumbnail's) follows a whole table only: at the limit it is read, one entry past it is not,
    /// as `lcc-tiff` leaves the chain after a cut table.
    #[test]
    fn the_next_ifd_follows_a_table_read_whole_and_not_one_that_was_cut() {
        for (n, thumb) in [(4097u16, true), (8192, true), (8193, false)] {
            let blob = tiff_with_thumbnail(n, Some(0));
            let s = summarize(&blob);
            assert_eq!((s.orientation, s.thumbnail.is_some()), (Some(6), thumb), "{n} entries");
        }
    }

    /// Hostile layouts end with nothing or a partial read, never a panic or a loop.
    #[test]
    fn hostile_directories_are_bounded_and_do_not_panic() {
        // 65535 declared, three present: what the data holds is read, no next IFD
        let blob = tiff_with_ifd0(65_535, 3, Some(2), 8);
        assert_eq!(summarize(&blob).orientation, Some(6));
        // declared but no room for any entry, an empty table, a table starting past the data
        assert_eq!(summarize(&tiff_with_ifd0(5, 0, None, 0)), ExifSummary::default());
        assert_eq!(summarize(&tiff_with_ifd0(0, 0, None, 0)), ExifSummary::default());
        assert_eq!(summarize(b"II*\0\xff\xff\xff\xff"), ExifSummary::default());
        assert_eq!(summarize(b"II*\0\xfe\xff\xff\xff\x01\0"), ExifSummary::default());
        // the next pointer names IFD0 itself, and IFD0's own Exif IFD pointer does: no loop
        let mut blob = tiff_with_ifd0(2, 2, Some(0), 8);
        blob[8 + 2 + 12 - 12..8 + 2 + 12].copy_from_slice(&[0x69, 0x87, 4, 0, 1, 0, 0, 0, 8, 0, 0, 0]);
        let s = summarize(&blob);
        assert_eq!(s.thumbnail, None);
        // a table truncated mid-entry reads the whole entries before it
        let mut blob = tiff_with_ifd0(4, 3, Some(1), 0);
        blob.truncate(blob.len() - 4 - 5);
        assert_eq!(summarize(&blob).orientation, Some(6));
        // every prefix of a valid blob is nothing or a partial read
        let whole = tiff_with_thumbnail(40, Some(7));
        for cut in 0..whole.len() {
            let _ = summarize(&whole[..cut]);
        }
    }
}
