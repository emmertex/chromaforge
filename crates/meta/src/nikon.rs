#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
//! What a Nikon body records in its maker note that its Exif leaves out: the body serial number, the ISO (for files
//! with no Exif ISO), the image number, the mechanical shutter count and, for F-mount DSLRs (which write no
//! LensModel), which lens was on.
//!
//! Each value is given as the camera recorded it; nothing is derived from it.
//!
//! | Tag | Layout | Field |
//! |---|---|---|
//! | `0x001d` SerialNumber | ASCII | `maker_note_serial` |
//! | `0x00a0` SerialNumber | ASCII (the D2H, which has no `0x001d`) | `maker_note_serial` |
//! | `0x0002` ISO | 2 × int16u, the second is the ISO (0 when it isn't recorded here) | `maker_note_iso` |
//! | `0x0025` ISOInfo | byte 0 = `v`, ISO = `100 · 2^(v/12 − 5)`, rounded (the low settings) | `maker_note_iso`, when `0x0002` has none |
//! | `0x00a7` ShutterCount | int32u; `0xfffff7ff` = not available | `image_number` |
//! | `0x0037` MechanicalShutterCount | int32u; 0 on a body with no mechanical shutter | `mechanical_shutter_count` |
//! | `0x0098` LensData, `0x0083` LensType | see [`lens_name`] | `maker_note_lens` |
//! | `0x0084` Lens | 4 × rational: shortest and longest focal length, the widest aperture at each | `lens_spec`, when Exif has none |
//! | `0x001f` VRInfo | four-digit version, then VibrationReduction (1 on, 2 off) | `stabilization` |
//!
//! What the note states that Exif could also state goes into fields of its own, so it never changes which camera body
//! a photo is taken to be from, which lens profile it gets, or what XMP says about it.
//!
//! **LensData.** A four-digit version, then a block that from `0201` on is enciphered from byte 4, with a key made of the
//! body's serial number and its image number. Layouts read: `0100` (D100, D1X), `0101` (D70, D2H), `0201`–`0203`
//! (D2X, D200, D300, D3), `0204` (D5, D500, D810, D850, D7000, D90) and `0800`–`0802` (Z bodies, which write the name of
//! most lenses in Exif but not of every F-mount lens on an adapter; there the seven bytes are all zero for a lens of
//! the Z mount's own kind). Not read: `0400`–`0403` (Nikon 1, no files to check), and of a Z block the part that
//! describes a Z-mount lens. Of the block only the seven bytes that identify an F-mount lens are read; exit pupil,
//! apertures, focus position and distance and focal length are not kept.
//!
//! Tag identities, layouts, the cipher and its two tables are from `Image/ExifTool/Nikon.pm` of ExifTool 13.44
//! (Copyright 2003-2025 Phil Harvey; GPL-1.0-or-later or the Artistic License, used here under the GPL; see `NOTICE`).

use crate::nikon_lens_ids::NIKON_LENS_IDS;
use crate::{MAX_SERIAL, Metadata};
use lcc_tiff::{FieldType, Ifd, makernote, makernote::MakerNoteKind, tags as t};

const ISO: u16 = 0x0002;
const SERIAL_NUMBER: u16 = 0x001d;
const ISO_INFO: u16 = 0x0025;
const MECHANICAL_SHUTTER_COUNT: u16 = 0x0037;
const LENS_TYPE: u16 = 0x0083;
/// Lens in the ExifTool Nikon tag names, like Exif LensSpecification. Zero for a lens that doesn't report itself.
pub(crate) const NIKON_LENS: u16 = 0x0084;
/// VRInfo: a four-digit version (`0200` on the Z 7 and Z 8), then VibrationReduction (1 on, 2 off, 0 not available),
/// then the VR mode and type. Every Z 7 and Z 8 raw of a 331-raw sample had it; the value follows the camera's VR
/// setting (in-body, and the lens's VR with it).
pub(crate) const NIKON_VR_INFO: u16 = 0x001f;
const LENS_DATA: u16 = 0x0098;
const SERIAL_NUMBER_D2H: u16 = 0x00a0;
const SHUTTER_COUNT: u16 = 0x00a7;

/// What ShutterCount holds when the body has no count to give.
const NO_COUNT: u32 = 0xffff_f7ff;

/// Whether `make` (Exif Make) is Nikon's.
pub(crate) fn is_nikon(make: &str) -> bool {
    make.trim().get(..5).is_some_and(|m| m.eq_ignore_ascii_case("NIKON"))
}

/// Read into `m` what the Nikon maker note of the Exif IFD `exif` records.
pub(crate) fn read_maker_note(m: &mut Metadata, exif: Option<&Ifd>, order: lcc_tiff::ByteOrder) {
    let Some(make) = m.make.as_deref().filter(|make| is_nikon(make)) else { return };
    let Some(note) = exif.and_then(|e| e.bytes(t::MAKER_NOTE)) else { return };
    let Some(mn) = makernote::parse_makernote(note, 0, note.len() as u64, order, make) else { return };
    let ifd = &mn.ifd;
    m.stabilization = vibration_reduction(ifd);
    // (Nikon DSLRs write neither LensModel nor LensSpecification, only the same four values here)
    if m.lens_spec.is_none() {
        m.lens_spec = lens_spec(ifd);
    }
    // the rest only from a note with its own TIFF header, whose value offsets hold within the note's bytes
    if mn.kind != MakerNoteKind::NikonV3 {
        return;
    }
    // the cipher's key is `0x001d` alone, and the count as recorded
    let serial = text(ifd, SERIAL_NUMBER);
    let recorded = count(ifd, SHUTTER_COUNT);
    m.maker_note_lens = lens_name(ifd, serial.as_deref(), recorded, m.model.as_deref()).map(str::to_string);
    m.maker_note_iso = iso(ifd);
    m.camera_notes = crate::nikon_notes::read(ifd, mn.order, m.model.as_deref(), serial.as_deref(), recorded);
    m.maker_note_serial = serial.or_else(|| text(ifd, SERIAL_NUMBER_D2H));
    m.image_number = recorded.filter(|&c| c != NO_COUNT);
    m.mechanical_shutter_count = count(ifd, MECHANICAL_SHUTTER_COUNT).filter(|&c| c > 0 && c != NO_COUNT);
}

/// Whether VR was on; `None` when not recorded.
fn vibration_reduction(ifd: &Ifd) -> Option<bool> {
    let v = ifd.bytes(NIKON_VR_INFO)?;
    if !v.get(..4)?.iter().all(u8::is_ascii_digit) {
        return None;
    }
    match v.get(4)? {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// The lens's focal and aperture range, when it's plausible.
fn lens_spec(ifd: &Ifd) -> Option<[f64; 4]> {
    let s = ifd.f64s(NIKON_LENS)?;
    let [short, long, wide, narrow] = s.as_slice() else { return None };
    let focal = |f: f64| f.is_finite() && f > 0.0 && f < 10_000.0;
    let aperture = |a: f64| a.is_finite() && a > 0.0 && a < 100.0;
    (focal(*short) && focal(*long) && long >= short && aperture(*wide) && aperture(*narrow)).then_some([*short, *long, *wide, *narrow])
}

/// A tag holding a serial number.
fn text(ifd: &Ifd, tag: u16) -> Option<String> {
    let s: String = ifd.string(tag)?.trim().chars().take(MAX_SERIAL).collect();
    (!s.is_empty()).then_some(s)
}

/// A tag holding one int32u.
fn count(ifd: &Ifd, tag: u16) -> Option<u32> {
    let e = ifd.get(tag)?;
    (e.field_type() == FieldType::Long && e.count() == 1).then(|| ifd.u32(tag)).flatten()
}

fn iso(ifd: &Ifd) -> Option<u32> {
    let used = ifd.u64s(ISO).and_then(|v| v.get(1).copied()).and_then(|v| u32::try_from(v).ok()).filter(|&v| v > 0);
    used.or_else(|| {
        let v = *ifd.bytes(ISO_INFO)?.first()?;
        // (0 is "not recorded", not 100 · 2⁻⁵)
        (v > 0).then(|| (100.0 * (f64::from(v) / 12.0 - 5.0).exp2()).round() as u32)
    })
}

/// Where the seven lens-identity bytes start in a LensData block of this version, and whether it is enciphered.
fn lens_layout(version: &[u8]) -> Option<(usize, bool)> {
    match version {
        b"0100" => Some((0x06, false)),
        b"0101" => Some((0x0b, false)),
        b"0201" | b"0202" | b"0203" => Some((0x0b, true)),
        b"0204" => Some((0x0c, true)),
        b"0800" | b"0801" | b"0802" => Some((0x0d, true)),
        _ => None,
    }
}

/// The name of the lens, when its ID is one ExifTool lists exactly one lens for. No near-matches: an ID that is not in
/// the table has no name here.
fn lens_name(ifd: &Ifd, serial: Option<&str>, count: Option<u32>, model: Option<&str>) -> Option<&'static str> {
    let data = ifd.bytes(LENS_DATA)?;
    let (at, enciphered) = lens_layout(data.get(..4)?)?;
    let end = at.checked_add(7)?;
    let mut block = data.get(..end)?.to_vec();
    if enciphered {
        decrypt(block.get_mut(4..)?, serial_key(serial?, model), count?);
    }
    let lens_type = u8::try_from(ifd.u64s(LENS_TYPE)?.first().copied()?).ok()?;
    let mut id = [0u8; 8];
    let (from_data, from_type) = id.split_at_mut(7);
    from_data.copy_from_slice(block.get(at..end)?);
    from_type.fill(lens_type);
    let i = NIKON_LENS_IDS.binary_search_by(|(k, _)| k.cmp(&id)).ok()?;
    NIKON_LENS_IDS.get(i).map(|&(_, name)| name)
}

/// The cipher's serial key (only its low byte counts): the serial number when it is all digits; else a constant that
/// depends on the body.
pub(crate) fn serial_key(serial: &str, model: Option<&str>) -> u8 {
    if !serial.is_empty() && serial.bytes().all(|b| b.is_ascii_digit()) {
        serial.bytes().fold(0u8, |n, d| n.wrapping_mul(10).wrapping_add(d.wrapping_sub(b'0')))
    } else if model.is_some_and(|m| m.trim().ends_with(" D50")) {
        0x22
    } else {
        0x60
    }
}

/// Undo (or apply: it is its own inverse) Nikon's cipher over a block, from its first enciphered byte.
pub(crate) fn decrypt(block: &mut [u8], serial_key: u8, count: u32) {
    let [a, b, c, d] = count.to_le_bytes();
    let at = |table: &[u8; 256], i: u8| table.get(usize::from(i)).copied().unwrap_or(0);
    let ci = at(&XLAT_SERIAL, serial_key);
    let mut cj = at(&XLAT_COUNT, a ^ b ^ c ^ d);
    let mut ck = 0x60u8;
    for byte in block {
        cj = cj.wrapping_add(ci.wrapping_mul(ck));
        ck = ck.wrapping_add(1);
        *byte ^= cj;
    }
}

#[rustfmt::skip]
const XLAT_SERIAL: [u8; 256] = [
    0xc1,0xbf,0x6d,0x0d,0x59,0xc5,0x13,0x9d,0x83,0x61,0x6b,0x4f,0xc7,0x7f,0x3d,0x3d,
    0x53,0x59,0xe3,0xc7,0xe9,0x2f,0x95,0xa7,0x95,0x1f,0xdf,0x7f,0x2b,0x29,0xc7,0x0d,
    0xdf,0x07,0xef,0x71,0x89,0x3d,0x13,0x3d,0x3b,0x13,0xfb,0x0d,0x89,0xc1,0x65,0x1f,
    0xb3,0x0d,0x6b,0x29,0xe3,0xfb,0xef,0xa3,0x6b,0x47,0x7f,0x95,0x35,0xa7,0x47,0x4f,
    0xc7,0xf1,0x59,0x95,0x35,0x11,0x29,0x61,0xf1,0x3d,0xb3,0x2b,0x0d,0x43,0x89,0xc1,
    0x9d,0x9d,0x89,0x65,0xf1,0xe9,0xdf,0xbf,0x3d,0x7f,0x53,0x97,0xe5,0xe9,0x95,0x17,
    0x1d,0x3d,0x8b,0xfb,0xc7,0xe3,0x67,0xa7,0x07,0xf1,0x71,0xa7,0x53,0xb5,0x29,0x89,
    0xe5,0x2b,0xa7,0x17,0x29,0xe9,0x4f,0xc5,0x65,0x6d,0x6b,0xef,0x0d,0x89,0x49,0x2f,
    0xb3,0x43,0x53,0x65,0x1d,0x49,0xa3,0x13,0x89,0x59,0xef,0x6b,0xef,0x65,0x1d,0x0b,
    0x59,0x13,0xe3,0x4f,0x9d,0xb3,0x29,0x43,0x2b,0x07,0x1d,0x95,0x59,0x59,0x47,0xfb,
    0xe5,0xe9,0x61,0x47,0x2f,0x35,0x7f,0x17,0x7f,0xef,0x7f,0x95,0x95,0x71,0xd3,0xa3,
    0x0b,0x71,0xa3,0xad,0x0b,0x3b,0xb5,0xfb,0xa3,0xbf,0x4f,0x83,0x1d,0xad,0xe9,0x2f,
    0x71,0x65,0xa3,0xe5,0x07,0x35,0x3d,0x0d,0xb5,0xe9,0xe5,0x47,0x3b,0x9d,0xef,0x35,
    0xa3,0xbf,0xb3,0xdf,0x53,0xd3,0x97,0x53,0x49,0x71,0x07,0x35,0x61,0x71,0x2f,0x43,
    0x2f,0x11,0xdf,0x17,0x97,0xfb,0x95,0x3b,0x7f,0x6b,0xd3,0x25,0xbf,0xad,0xc7,0xc5,
    0xc5,0xb5,0x8b,0xef,0x2f,0xd3,0x07,0x6b,0x25,0x49,0x95,0x25,0x49,0x6d,0x71,0xc7,
];

#[rustfmt::skip]
const XLAT_COUNT: [u8; 256] = [
    0xa7,0xbc,0xc9,0xad,0x91,0xdf,0x85,0xe5,0xd4,0x78,0xd5,0x17,0x46,0x7c,0x29,0x4c,
    0x4d,0x03,0xe9,0x25,0x68,0x11,0x86,0xb3,0xbd,0xf7,0x6f,0x61,0x22,0xa2,0x26,0x34,
    0x2a,0xbe,0x1e,0x46,0x14,0x68,0x9d,0x44,0x18,0xc2,0x40,0xf4,0x7e,0x5f,0x1b,0xad,
    0x0b,0x94,0xb6,0x67,0xb4,0x0b,0xe1,0xea,0x95,0x9c,0x66,0xdc,0xe7,0x5d,0x6c,0x05,
    0xda,0xd5,0xdf,0x7a,0xef,0xf6,0xdb,0x1f,0x82,0x4c,0xc0,0x68,0x47,0xa1,0xbd,0xee,
    0x39,0x50,0x56,0x4a,0xdd,0xdf,0xa5,0xf8,0xc6,0xda,0xca,0x90,0xca,0x01,0x42,0x9d,
    0x8b,0x0c,0x73,0x43,0x75,0x05,0x94,0xde,0x24,0xb3,0x80,0x34,0xe5,0x2c,0xdc,0x9b,
    0x3f,0xca,0x33,0x45,0xd0,0xdb,0x5f,0xf5,0x52,0xc3,0x21,0xda,0xe2,0x22,0x72,0x6b,
    0x3e,0xd0,0x5b,0xa8,0x87,0x8c,0x06,0x5d,0x0f,0xdd,0x09,0x19,0x93,0xd0,0xb9,0xfc,
    0x8b,0x0f,0x84,0x60,0x33,0x1c,0x9b,0x45,0xf1,0xf0,0xa3,0x94,0x3a,0x12,0x77,0x33,
    0x4d,0x44,0x78,0x28,0x3c,0x9e,0xfd,0x65,0x57,0x16,0x94,0x6b,0xfb,0x59,0xd0,0xc8,
    0x22,0x36,0xdb,0xd2,0x63,0x98,0x43,0xa1,0x04,0x87,0x86,0xf7,0xa6,0x26,0xbb,0xd6,
    0x59,0x4d,0xbf,0x6a,0x2e,0xaa,0x2b,0xef,0xe6,0x78,0xb6,0x4e,0xe0,0x2f,0xdc,0x7c,
    0xbe,0x57,0x19,0x32,0x7e,0x2a,0xd0,0xb8,0xba,0x29,0x00,0x3c,0x52,0x7d,0xa8,0x49,
    0x3b,0x2d,0xeb,0x25,0x49,0xfa,0xa3,0xaa,0x39,0xa7,0xc5,0xa7,0x50,0x11,0x36,0xfb,
    0xc6,0x67,0x4a,0xf5,0xa5,0x12,0x65,0x7e,0xb0,0xdf,0xaf,0x4e,0xb3,0x61,0x7f,0x2f,
];

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::read_exif;
    use lcc_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value};

    /// A Nikon Exif block of `model` whose maker note holds `tags`.
    fn file(model: &str, tags: Vec<(u16, Value)>, exif_extra: Vec<(u16, Value)>) -> Vec<u8> {
        let mut note = IfdBuilder::new();
        for (tag, v) in tags {
            note.set(tag, v);
        }
        let mut blob = b"Nikon\0\x02\x10\0\0".to_vec();
        blob.extend(TiffWriter { order: ByteOrder::Little, bigtiff: false }.write(&[note]).unwrap());
        let mut exif = IfdBuilder::new();
        exif.set(t::MAKER_NOTE, Value::Undefined(blob));
        for (tag, v) in exif_extra {
            exif.set(tag, v);
        }
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
        ifd0.set(t::MODEL, Value::Ascii(model.into()));
        ifd0.set_child(t::EXIF_IFD, exif);
        TiffWriter { order: ByteOrder::Little, bigtiff: false }.write(&[ifd0]).unwrap()
    }

    /// A LensData block of `version` naming the lens `id` (its first seven bytes), enciphered for `serial`, `count`.
    fn lens_data(version: &[u8; 4], id: [u8; 8], serial: &str, count: u32) -> Vec<u8> {
        let (at, enciphered) = lens_layout(version).unwrap();
        let mut d = version.to_vec();
        d.resize(at, 0x11);
        d.extend_from_slice(&id[..7]);
        d.extend_from_slice(&[9; 4]);
        if enciphered {
            decrypt(&mut d[4..], serial_key(serial, None), count);
        }
        d
    }

    fn full(version: &[u8; 4], id: [u8; 8], serial: &str, count: u32) -> Vec<(u16, Value)> {
        vec![
            (SERIAL_NUMBER, Value::Ascii(serial.into())),
            (LENS_TYPE, Value::Byte(vec![id[7]])),
            (LENS_DATA, Value::Undefined(lens_data(version, id, serial, count))),
            (SHUTTER_COUNT, Value::Long(vec![count])),
        ]
    }

    #[test]
    fn the_lens_table_is_sorted_and_without_repeats() {
        assert!(NIKON_LENS_IDS.windows(2).all(|w| w[0].0 < w[1].0));
        assert!(NIKON_LENS_IDS.len() > 500);
    }

    #[test]
    fn every_layout_names_the_lens_and_fills_the_rest() {
        let (id, name) = NIKON_LENS_IDS[NIKON_LENS_IDS.len() / 2];
        for version in [b"0100", b"0101", b"0201", b"0202", b"0203", b"0204", b"0800", b"0801", b"0802"] {
            for (serial, count) in [("2000123", 4321), ("2000000", 0x0102_0304)] {
                let m = read_exif(&file("NIKON D500", full(version, id, serial, count), Vec::new()));
                assert_eq!(m.maker_note_lens.as_deref(), Some(name), "{version:?}");
                assert_eq!((m.maker_note_serial.as_deref(), m.image_number), (Some(serial), Some(count)));
                assert_eq!((m.lens_model, m.serial_number), (None, None), "Exif's own fields are not filled");
            }
        }
    }

    #[test]
    fn a_wrong_key_an_unknown_version_or_a_short_block_name_no_lens() {
        let (id, _) = NIKON_LENS_IDS[0];
        let lens = |tags| read_exif(&file("NIKON D500", tags, Vec::new())).maker_note_lens;
        let mut tags = full(b"0204", id, "2000123", 4321);
        tags[3] = (SHUTTER_COUNT, Value::Long(vec![4322]));
        assert_eq!(lens(tags), None, "another count is another key");
        let mut tags = full(b"0204", id, "2000123", 4321);
        tags[2] = (LENS_DATA, Value::Undefined(b"0900 and then whatever follows".to_vec()));
        assert_eq!(lens(tags), None);
        // exactly long enough is enough
        let mut tags = full(b"0204", id, "2000123", 4321);
        tags[2] = (LENS_DATA, Value::Undefined(lens_data(b"0204", id, "2000123", 4321)[..0x0c + 7].to_vec()));
        assert_eq!(lens(tags), Some(NIKON_LENS_IDS[0].1.to_string()));
        for len in [0, 3, 4, 0x0c, 0x12] {
            let mut tags = full(b"0204", id, "2000123", 4321);
            tags[2] = (LENS_DATA, Value::Undefined(lens_data(b"0204", id, "2000123", 4321)[..len].to_vec()));
            assert_eq!(lens(tags), None, "{len} bytes");
        }
        // an enciphered block needs both halves of its key
        for missing in [0, 3] {
            let mut tags = full(b"0204", id, "2000123", 4321);
            tags.remove(missing);
            assert_eq!(lens(tags), None);
        }
    }

    #[test]
    fn what_exif_says_is_left_alone_and_the_note_is_kept_beside_it() {
        let (id, name) = NIKON_LENS_IDS[0];
        let mut tags = full(b"0101", id, "2000123", 5);
        tags.push((ISO, Value::Short(vec![0, 800])));
        let exif = vec![
            (t::LENS_MODEL, Value::Ascii("From Exif".into())),
            (t::BODY_SERIAL_NUMBER, Value::Ascii("77".into())),
            (t::ISO_SPEED, Value::Short(vec![200])),
        ];
        let m = read_exif(&file("NIKON Z 9", tags, exif));
        assert_eq!((m.lens_model.as_deref(), m.serial_number.as_deref(), m.iso), (Some("From Exif"), Some("77"), Some(200)));
        assert_eq!((m.maker_note_lens.as_deref(), m.maker_note_serial.as_deref(), m.maker_note_iso), (Some(name), Some("2000123"), Some(800)));
        assert_eq!(m.lens_name().as_deref(), Some("From Exif"));
    }

    /// An XMP packet's lens, serial and ISO are not displaced by the maker note's.
    #[test]
    fn the_lens_is_named_by_exif_or_xmp_then_the_note_then_its_range() {
        let spec = Some([18.0, 55.0, 3.5, 5.6]);
        let note = Metadata { maker_note_lens: Some("Note".into()), lens_spec: spec, ..Default::default() };
        assert_eq!(note.lens_name().as_deref(), Some("Note"));
        let mut both = Metadata { lens_model: Some("XMP".into()), ..Default::default() };
        both.fill_missing(&note);
        assert_eq!(both.lens_name().as_deref(), Some("XMP"));
        assert_eq!(Metadata { lens_spec: spec, ..Default::default() }.lens_name().as_deref(), Some("18.0-55.0 mm f/3.5-5.6"));
        assert_eq!(Metadata::default().lens_name(), None);
    }

    /// Bytes enciphered by ExifTool 13.44's own `Decrypt` (the cipher is its own inverse), for serial 2000123 and count
    /// 4321, so the tables, the key and the layout are not checked only against themselves.
    #[test]
    fn a_block_enciphered_elsewhere_names_its_lens() {
        let data = [
            0x30, 0x32, 0x30, 0x34, 0x56, 0x5d, 0x67, 0xd4, 0x28, 0xc3, 0x81, 0x62, 0x7a, 0xf0, 0xaa, 0x21, 0x19, 0xda, 0xb6, 0xb6, 0xe6, 0x4d, 0xb7,
        ];
        let tags = vec![
            (SERIAL_NUMBER, Value::Ascii("2000123".into())),
            (LENS_TYPE, Value::Byte(vec![0])),
            (LENS_DATA, Value::Undefined(data.to_vec())),
            (SHUTTER_COUNT, Value::Long(vec![4321])),
        ];
        assert_eq!(read_exif(&file("NIKON D500", tags, Vec::new())).maker_note_lens.as_deref(), Some("AF Nikkor 50mm f/1.8"));
        assert_eq!(
            [lens_layout(b"0100"), lens_layout(b"0101"), lens_layout(b"0203"), lens_layout(b"0204")],
            [Some((6, false)), Some((11, false)), Some((11, true)), Some((12, true))]
        );
    }

    /// A Z body with a Z-mount lens leaves the F-mount part of its block all zeros: no lens is read from it.
    #[test]
    fn a_z_block_without_f_mount_data_names_nothing() {
        let mut block = b"0800".to_vec();
        block.resize(0x50, 0);
        decrypt(&mut block[4..], serial_key("2000123", None), 4321);
        for lens_type in [0, 0x0e, 0xff] {
            let tags = vec![
                (SERIAL_NUMBER, Value::Ascii("2000123".into())),
                (LENS_TYPE, Value::Byte(vec![lens_type])),
                (LENS_DATA, Value::Undefined(block.clone())),
                (SHUTTER_COUNT, Value::Long(vec![4321])),
            ];
            assert_eq!(read_exif(&file("NIKON Z 9", tags, Vec::new())).maker_note_lens, None, "{lens_type:#04x}");
        }
    }

    /// An unchipped lens names no lens, so its range still shows.
    #[test]
    fn a_lens_with_no_cpu_is_not_named() {
        let id = [0, 0, 0, 0, 0, 0, 0, 1];
        let m = read_exif(&file("NIKON D500", full(b"0204", id, "2000123", 4321), Vec::new()));
        assert_eq!(m.maker_note_lens, None);
    }

    #[test]
    fn iso_comes_from_either_tag() {
        let info = |v: u8| (ISO_INFO, Value::Undefined(vec![v, 0, 0, 0]));
        let iso = |tags| read_exif(&file("NIKON D3", tags, Vec::new())).maker_note_iso;
        assert_eq!(iso(vec![(ISO, Value::Short(vec![0, 200])), info(48)]), Some(200));
        assert_eq!(iso(vec![(ISO, Value::Short(vec![1, 12800]))]), Some(12800));
        assert_eq!(iso(vec![(ISO, Value::Short(vec![0, 0])), info(60)]), Some(100));
        assert_eq!(iso(vec![info(40)]), Some(31));
        assert_eq!(iso(vec![info(48)]), Some(50));
        assert_eq!(iso(vec![info(0)]), None);
        assert_eq!(iso(vec![(ISO, Value::Short(vec![400]))]), None, "one short is not the tag's layout");
        assert_eq!(iso(vec![(ISO_INFO, Value::Undefined(Vec::new()))]), None);
        assert!(iso(vec![info(255)]).is_some_and(|v| v > 1_000_000));
    }

    #[test]
    fn the_serial_is_0x001d_else_0x00a0() {
        let serial = |tags| read_exif(&file("NIKON D2H", tags, Vec::new())).maker_note_serial;
        let text = |s: &str| Value::Ascii(s.into());
        assert_eq!(serial(vec![(SERIAL_NUMBER_D2H, text("PKW1"))]).as_deref(), Some("PKW1"));
        assert_eq!(serial(vec![(SERIAL_NUMBER, text("12")), (SERIAL_NUMBER_D2H, text("PKW1"))]).as_deref(), Some("12"));
        assert_eq!(serial(vec![(SERIAL_NUMBER, text("  ")), (SERIAL_NUMBER_D2H, text("PKW1"))]).as_deref(), Some("PKW1"));
        assert_eq!(serial(vec![(SERIAL_NUMBER, text(&"9".repeat(100)))]).map(|s| s.len()), Some(MAX_SERIAL));
        assert_eq!(serial(Vec::new()), None);
    }

    #[test]
    fn counts_are_as_recorded() {
        let counts = |shutter: Value, mechanical: Value| {
            let m = read_exif(&file("NIKON Z 9", vec![(SHUTTER_COUNT, shutter), (MECHANICAL_SHUTTER_COUNT, mechanical)], Vec::new()));
            (m.image_number, m.mechanical_shutter_count)
        };
        let long = |v| Value::Long(vec![v]);
        assert_eq!(counts(long(40000), long(0)), (Some(40000), None), "no mechanical shutter");
        assert_eq!(counts(long(0), long(1)), (Some(0), Some(1)));
        assert_eq!(counts(long(NO_COUNT), long(NO_COUNT)), (None, None));
        assert_eq!(counts(long(NO_COUNT - 1), long(u32::MAX)), (Some(NO_COUNT - 1), Some(u32::MAX)));
        assert_eq!(counts(Value::Short(vec![5]), Value::Long(vec![1, 2])), (None, None), "not one int32u");
    }

    #[test]
    fn another_make_and_hostile_notes_add_nothing() {
        let (id, _) = NIKON_LENS_IDS[0];
        let good = file("NIKON D500", full(b"0204", id, "2000123", 4321), Vec::new());
        // every truncation and every flipped byte: no panic
        for n in 0..good.len() {
            let _ = read_exif(&good[..n]);
            let mut bad = good.clone();
            bad[n] ^= 0xff;
            let _ = read_exif(&bad);
        }
        let mut other = good.clone();
        let at = other.windows(5).position(|w| w == b"NIKON").unwrap();
        other[at..at + 5].copy_from_slice(b"OTHER");
        assert_eq!(read_exif(&other).image_number, None);
    }

    #[test]
    fn the_serial_key_follows_the_low_byte_of_a_numeric_serial() {
        assert_eq!(serial_key("2000123", None), (2_000_123u32 % 256) as u8);
        assert_eq!(serial_key("100000000000000000000000000000000000256", None), {
            "100000000000000000000000000000000000256".bytes().fold(0u32, |n, d| (n * 10 + u32::from(d - b'0')) % 256) as u8
        });
        assert_eq!(serial_key("NO= 2000123", Some("NIKON D50")), 0x22);
        assert_eq!(serial_key("", Some("NIKON D200")), 0x60);
    }
}
