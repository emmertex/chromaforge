//! follow the public descriptions in the ExifTool tag documentation (`MakerNotes` table) and the
//! vendors' own published notes; no third-party code was consulted.

use crate::{ByteOrder, Ifd, ParseOptions, parse_ifd_at};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MakerNoteKind {
    Plain,
    NikonV3,
    NikonV1,
    Sony,
    Fujifilm,
    OlympusNew,
    OlympusOld,
    Panasonic,
    PentaxAoc,
    Pentax,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MakerNote {
    pub kind: MakerNoteKind,
    pub order: ByteOrder,
    pub base: u64,
    pub ifd: Ifd,
}

/// Where the TIFF header of a Nikon maker note that carries one starts, in bytes from the note: its offsets count from here.
pub const NIKON_V3_BASE: u64 = 10;
/// The bytes [`nikon_v3_header`] looks at.
pub const NIKON_V3_HEADER: u64 = 18;

/// The header of a Nikon maker note with a TIFF header of its own (`Nikon\0`, a version other than 1, then the header
/// at [`NIKON_V3_BASE`]): the note's byte order and the offset of its IFD from that base.
pub fn nikon_v3_header(note: &[u8]) -> Option<(ByteOrder, u32)> {
    if !note.starts_with(b"Nikon\0") || note.get(6) == Some(&1) {
        return None;
    }
    let order = match note.get(10..12)? {
        b"II" => ByteOrder::Little,
        b"MM" => ByteOrder::Big,
        _ => return None,
    };
    Some((order, order.read_u32(note, 14)?))
}

pub fn parse_makernote(data: &[u8], offset: u64, len: u64, order: ByteOrder, make: &str) -> Option<MakerNote> {
    let start = usize::try_from(offset).ok()?;
    let end = start.checked_add(usize::try_from(len).ok()?)?.min(data.len());
    let note = data.get(start..end)?;
    let order_at = |i: usize| match note.get(i..i.checked_add(2)?) {
        Some(b"II") => Some(ByteOrder::Little),
        Some(b"MM") => Some(ByteOrder::Big),
        _ => None,
    };
    let opts = ParseOptions { max_ifds: 64, max_depth: 3, value_budget: Some(1 << 20), ..Default::default() };
    let try_parse = |kind: MakerNoteKind, ifd_at: u64, base: u64, ord: ByteOrder| -> Option<MakerNote> {
        let (ifd, _) = parse_ifd_at(data, ifd_at, ord, base, false, &opts).ok()?;
        (!ifd.entries.is_empty()).then_some(MakerNote { kind, order: ord, base, ifd })
    };
    if note.starts_with(b"Nikon\0") {
        if note.get(6) == Some(&1) {
            return try_parse(MakerNoteKind::NikonV1, offset.checked_add(8)?, 0, order);
        }
        let (ord, ifd_rel) = nikon_v3_header(note)?;
        let base = offset.checked_add(NIKON_V3_BASE)?;
        return try_parse(MakerNoteKind::NikonV3, base.checked_add(u64::from(ifd_rel))?, base, ord);
    }
    if note.starts_with(b"FUJIFILM") || note.starts_with(b"GENERALE") {
        let rel = ByteOrder::Little.read_u32(note, 8)? as u64;
        return try_parse(MakerNoteKind::Fujifilm, offset.checked_add(rel)?, offset, ByteOrder::Little);
    }
    if note.starts_with(b"OLYMPUS\0") || note.starts_with(b"OM SYSTEM\0") {
        let (ord_at, ifd_at) = if note.starts_with(b"OM SYSTEM\0") { (12, 16) } else { (8, 12) };
        let ord = order_at(ord_at).unwrap_or(order);
        return try_parse(MakerNoteKind::OlympusNew, offset.checked_add(ifd_at)?, offset, ord);
    }
    for p in [b"OLYMP\0", b"EPSON\0", b"MINOL\0", b"CAMER\0", b"SANYO\0"] {
        if note.starts_with(p) {
            return try_parse(MakerNoteKind::OlympusOld, offset.checked_add(8)?, 0, order);
        }
    }
    if note.starts_with(b"Panasonic\0") {
        return try_parse(MakerNoteKind::Panasonic, offset.checked_add(12)?, 0, order);
    }
    if note.starts_with(b"AOC\0") {
        let ord = order_at(4).unwrap_or(order);
        return try_parse(MakerNoteKind::PentaxAoc, offset.checked_add(6)?, 0, ord);
    }
    if note.starts_with(b"PENTAX \0") {
        let ord = order_at(8).unwrap_or(order);
        return try_parse(MakerNoteKind::Pentax, offset.checked_add(10)?, offset, ord);
    }
    if (note.starts_with(b"SONY") || note.starts_with(b"VHAB     \0"))
        && let Some(m) = try_parse(MakerNoteKind::Sony, offset.checked_add(12)?, 0, order)
    {
        return Some(m);
    }
    let _ = make;
    // A plain note is a directory only if its entry table fits inside the note: a foreign layout (a Pixel's "HDRP" data)
    // read as one claims a huge count and a table running past the note into image data a partly loaded file may not hold.
    let count = u64::from(order.read_u16(note, 0)?);
    if count.checked_mul(12)?.checked_add(2)? > note.len() as u64 {
        return None;
    }
    try_parse(MakerNoteKind::Plain, offset, 0, order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{IfdBuilder, TiffWriter, Value, tags};

    fn with_note(order: ByteOrder, note: Vec<u8>) -> (Vec<u8>, u64, u64) {
        let mut exif = IfdBuilder::new();
        exif.set(tags::MAKER_NOTE, Value::Undefined(note));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(tags::MAKE, Value::Ascii("Test".into()));
        ifd0.set_child(tags::EXIF_IFD, exif);
        let bytes = TiffWriter { order, bigtiff: false }.write(&[ifd0]).unwrap();
        let t = crate::Tiff::parse(&bytes).unwrap();
        let e = t.exif().unwrap().get(tags::MAKER_NOTE).unwrap();
        let (off, len) = (e.offset, e.count() as u64);
        (bytes, off, len)
    }

    fn tiny_ifd(order: ByteOrder, rel_values: u32) -> Vec<u8> {
        let mut v = Vec::new();
        order.put_u16(&mut v, 2);
        order.put_u16(&mut v, 1);
        order.put_u16(&mut v, 3);
        order.put_u32(&mut v, 1);
        order.put_u16(&mut v, 7);
        order.put_u16(&mut v, 0);
        order.put_u16(&mut v, 2);
        order.put_u16(&mut v, 4);
        order.put_u32(&mut v, 2);
        order.put_u32(&mut v, rel_values);
        order.put_u32(&mut v, 0);
        v
    }

    #[test]
    fn nikon_v3_uses_embedded_header_base() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut note = b"Nikon\0\x02\x10\0\0".to_vec();
            let hdr_at = note.len();
            note.extend_from_slice(if order == ByteOrder::Little { b"II" } else { b"MM" });
            order.put_u16(&mut note, 42);
            order.put_u32(&mut note, 8);
            note.extend(tiny_ifd(order, 38));
            order.put_u32(&mut note, 111);
            order.put_u32(&mut note, 222);
            let (bytes, off, len) = with_note(order, note);
            let m = parse_makernote(&bytes, off, len, order, "NIKON CORPORATION").unwrap();
            assert_eq!(m.kind, MakerNoteKind::NikonV3);
            assert_eq!(m.base, off + hdr_at as u64);
            assert_eq!(m.ifd.u32(1), Some(7));
            assert_eq!(m.ifd.u64s(2).unwrap(), vec![111, 222]);
        }
    }

    #[test]
    fn fujifilm_offsets_relative_to_note() {
        let mut note = b"FUJIFILM".to_vec();
        ByteOrder::Little.put_u32(&mut note, 12);
        note.extend(tiny_ifd(ByteOrder::Little, 42));
        ByteOrder::Little.put_u32(&mut note, 5);
        ByteOrder::Little.put_u32(&mut note, 6);
        let (bytes, off, len) = with_note(ByteOrder::Big, note);
        let m = parse_makernote(&bytes, off, len, ByteOrder::Big, "FUJIFILM").unwrap();
        assert_eq!(m.kind, MakerNoteKind::Fujifilm);
        assert_eq!(m.order, ByteOrder::Little);
        assert_eq!(m.ifd.u64s(2).unwrap(), vec![5, 6]);
    }

    #[test]
    fn plain_canon_style_note() {
        let order = ByteOrder::Little;
        let mut note = tiny_ifd(order, 0);
        note.extend_from_slice(&[0; 8]);
        let (mut bytes, off, len) = with_note(order, note);
        let values_abs = off as u32 + 30;
        bytes[off as usize + 22..off as usize + 26].copy_from_slice(&values_abs.to_le_bytes());
        bytes[off as usize + 30..off as usize + 34].copy_from_slice(&9u32.to_le_bytes());
        let m = parse_makernote(&bytes, off, len, order, "Canon").unwrap();
        assert_eq!(m.kind, MakerNoteKind::Plain);
        assert_eq!(m.ifd.u64s(2).unwrap(), vec![9, 0]);
    }

    #[test]
    fn a_plain_note_whose_table_runs_past_it_is_no_directory() {
        let order = ByteOrder::Little;
        let (bytes, off, len) = with_note(order, tiny_ifd(order, 0));
        assert!(parse_makernote(&bytes, off, len, order, "Canon").is_some(), "the premise: the whole table is a directory");
        // the note cut after its first entry: the second lies past it
        assert!(parse_makernote(&bytes, off, 2 + 12, order, "Canon").is_none());
        assert!(parse_makernote(&bytes, off, 2 + 2 * 12, order, "Canon").is_some(), "both entries within the note");
    }

    #[test]
    fn a_note_entry_past_the_fixed_value_budget_is_dropped() {
        let order = ByteOrder::Little;
        let mut note = b"SONY DSC \0\0\0".to_vec();
        order.put_u16(&mut note, 2);
        order.put_u16(&mut note, 0x201b);
        order.put_u16(&mut note, 1);
        order.put_u32(&mut note, 1);
        note.extend([3, 0, 0, 0]);
        order.put_u16(&mut note, 0x9900);
        order.put_u16(&mut note, 1);
        order.put_u32(&mut note, 2 << 20);
        order.put_u32(&mut note, 200);
        order.put_u32(&mut note, 0);
        let mut bytes = note.clone();
        bytes.resize(200 + (2 << 20), 0); // the decoy's value range is inside the real bytes
        let m = parse_makernote(&bytes, 0, note.len() as u64, order, "SONY").unwrap();
        assert_eq!(m.kind, MakerNoteKind::Sony);
        assert!(m.ifd.get(0x201b).is_some(), "the fitting entry is read");
        assert!(m.ifd.get(0x9900).is_none(), "the decoy is dropped by the value budget");
    }

    #[test]
    fn garbage_note_is_none() {
        let (bytes, off, len) = with_note(ByteOrder::Little, vec![0xff; 40]);
        assert!(parse_makernote(&bytes, off, len, ByteOrder::Little, "X").is_none());
        assert!(parse_makernote(&bytes, 1 << 40, 10, ByteOrder::Little, "X").is_none());
        assert!(parse_makernote(&bytes, off, u64::MAX, ByteOrder::Little, "X").is_none());
    }
}
