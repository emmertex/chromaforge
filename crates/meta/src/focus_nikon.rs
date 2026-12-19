#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
//! Nikon bodies' autofocus box, from the maker note's AFInfo2 (`0x00b7`), which is not enciphered. This module reads the
//! Z bodies' coordinates and hands the DSLR layouts to `focus_nikon_dslr`.
//!
//! Tag identities, offsets and area names come from the public ExifTool tag-name documentation and
//! `Image/ExifTool/Nikon.pm` (Nikon AFInfo2V0300 and V0400 tables). Confirmed on real Z 9, Z6_3 and Z 7 NEFs
//! (bytes read directly) and against ExifTool's output as a black box on Z 5, Z 7_2 and Z 8 ones,
//! and on CC0 samples (raw.pixls.us) from Z 6, Z 6_2, Z f, Z fc, Z 30 and Z 50.
//!
//! | Offset | Value |
//! |---|---|
//! | 0 | version, four digits: `0300`/`0301` (values from byte 42) or `0400`/`0401` (from byte 62) |
//! | 5 | AFAreaMode (see [`area_name`]) |
//! | 7 | AFCoordinatesAvailable: 1 when a box follows |
//! | 42 or 62 | six int16u in the note's byte order: the AF image's width and height, then the box's centre x, y, width and height in it (the sensor's landscape frame) |
//!
//! Tag `0x0007` FocusMode is ASCII (`AF-C`, `AF-S`, `MANUAL`…).
//!
//! **No point**: a body not in [`NIKON_MODELS`]; manual focus (the camera still records where the AF frame was
//! parked); no coordinates (nothing was focused on, or only a set of grid points, which is not read); a zero size or a
//! centre outside the image. The DSLR layouts `0100`/`0101` record point numbers (`focus_nikon_dslr`). Not read: the older
//! AFInfo (`0x0088`). Of AFInfo2 the detection method, focus-point schema, points-used
//! bitmask, primary point and focus result are not kept.

use crate::focus::FocusPoint;
use crate::{Orientation, Rect};
use lcc_tiff::{ByteOrder, Ifd, IfdBuilder, TiffWriter, Value, tags as t};

pub(crate) const FOCUS_MODE: u16 = 0x0007;
pub(crate) const AF_INFO2: u16 = 0x00b7;

/// Bodies whose boxes have been checked on real files. Another body may store the same version differently: it shows
/// no focus point until its files are checked. Named as after `NIKON ` in the Exif Model.
pub const NIKON_MODELS: &[&str] = &[
    "Z 30", "Z 5", "Z 50", "Z 6", "Z 6_2", "Z 7", "Z 7_2", "Z 8", "Z 9", "Z f", "Z fc", "Z6_3", // Z bodies
    "D300", "D3", "D3S", "D3X", "D4S", "D5", "D500", "D7200", "D810", "D850", // DSLRs (`focus_nikon_dslr`)
];

/// Whether `name` (an Exif Model, `NIKON Z 9`, or a camera as the catalog names it, make then model) is one of
/// [`NIKON_MODELS`].
pub(crate) fn model_verified(name: &str) -> bool {
    let name = name.trim();
    name.get(..6).is_some_and(|m| m.eq_ignore_ascii_case("NIKON ")) && name.rsplit("NIKON ").next().is_some_and(|model| NIKON_MODELS.contains(&model))
}

/// Where the values start, by the record's version.
fn values_at(version: &[u8]) -> Option<usize> {
    match version {
        b"0300" | b"0301" => Some(42),
        b"0400" | b"0401" => Some(62),
        _ => None,
    }
}

/// AFAreaMode's name; an unlisted one is shown by number.
fn area_name(v: u8) -> String {
    match v {
        192 => "Pinpoint",
        193 => "Single",
        194 => "Dynamic",
        195 => "Wide (S)",
        196 => "Wide (L)",
        197 => "Auto",
        198 => "Auto (People)",
        199 => "Auto (Animal)",
        204 => "Dynamic Area (S)",
        205 => "Dynamic Area (M)",
        206 => "Dynamic Area (L)",
        207 => "3D-tracking",
        208 => "Wide-Area (C1/C2)",
        _ => return format!("AF area {v}"),
    }
    .to_string()
}

fn is_manual(mode: &str) -> bool {
    mode.eq_ignore_ascii_case("MANUAL") || mode.eq_ignore_ascii_case("MF")
}

/// Decode the focus box of a parsed Nikon maker-note IFD.
pub(crate) fn focus(ifd: &Ifd, order: ByteOrder, orientation: Orientation, model: &str) -> Option<FocusPoint> {
    let mode = ifd.string(FOCUS_MODE).map(|m| m.trim().to_string()).filter(|m| !m.is_empty());
    if mode.as_deref().is_some_and(is_manual) {
        return None;
    }
    let info = ifd.bytes(AF_INFO2)?;
    if matches!(info.get(..4)?, b"0100" | b"0101") {
        return crate::focus_nikon_dslr::focus(ifd, order, orientation, model, mode, info);
    }
    let at = values_at(info.get(..4)?)?;
    if *info.get(7)? != 1 {
        return None;
    }
    let mut v = [0f64; 6];
    for (i, out) in v.iter_mut().enumerate() {
        *out = f64::from(order.read_u16(info, at.checked_add(i.checked_mul(2)?)?)?);
    }
    let [w, h, x, y, fw, fh] = v;
    // a centre of 0, 0 is an unset record, not the corner of the picture
    if w < 1.0 || h < 1.0 || fw < 1.0 || fh < 1.0 || x > w || y > h || (x == 0.0 && y == 0.0) {
        return None;
    }
    let sensor = Rect { x0: (x - fw / 2.0) / w, y0: (y - fh / 2.0) / h, x1: (x + fw / 2.0) / w, y1: (y + fh / 2.0) / h };
    FocusPoint { rect: orientation.map_norm_rect(sensor), mode, area: info.get(5).map(|&a| area_name(a)), tracking: None }.sanitized()
}

/// A minimal NEF-like file (TIFF of byte order `order`, Make `NIKON CORPORATION`, `model`, a maker note with its own
/// header) with FocusMode `mode` and the AFInfo2 record `info`, its values in that order too. `pad` bytes stand before
/// the record inside the note, so it can lie past a header's first read, as in real files;
/// `samples` filler bytes follow. For tests of the readers and the backfill; not a real raw (it has no image).
#[doc(hidden)]
pub fn synthetic_nef(model: &str, orientation: u16, mode: &str, info: &[u8], order: ByteOrder, pad: usize, samples: usize) -> Vec<u8> {
    let mut note = IfdBuilder::new();
    note.set(FOCUS_MODE, Value::Ascii(mode.into()));
    note.set(AF_INFO2, Value::Undefined(info.to_vec()));
    if pad > 0 {
        note.set(0x0010, Value::Undefined(vec![0x55; pad]));
    }
    let mut blob = b"Nikon\0\x02\x11\0\0".to_vec();
    blob.extend(TiffWriter { order, bigtiff: false }.write(&[note]).unwrap_or_default());
    let mut exif = IfdBuilder::new();
    exif.set(t::MAKER_NOTE, Value::Undefined(blob));
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
    ifd0.set(t::MODEL, Value::Ascii(model.into()));
    ifd0.set(t::ORIENTATION, Value::Short(vec![orientation]));
    ifd0.set_child(t::EXIF_IFD, exif);
    let mut f = TiffWriter { order: ByteOrder::Little, bigtiff: false }.write(&[ifd0]).unwrap_or_default();
    f.extend((0..samples).map(|i| (i % 251) as u8));
    f
}

/// An AFInfo2 record of `version` (`0300`, `0400`…): area mode `area`, coordinates-available byte `available` and the
/// six values (AF image width and height, box centre x and y, box width and height) in byte order `order`.
#[doc(hidden)]
pub fn synthetic_af_info(version: &[u8; 4], area: u8, available: u8, values: [u16; 6], order: ByteOrder) -> Vec<u8> {
    // (the offsets are stated here, not taken from the decoder, so a wrong one there fails the tests)
    let at: usize = if version.starts_with(b"03") { 42 } else { 62 };
    let mut r = vec![0u8; at.saturating_add(20)];
    let mut put = |start: usize, bytes: &[u8]| {
        for (i, &b) in bytes.iter().enumerate() {
            if let Some(out) = r.get_mut(start.saturating_add(i)) {
                *out = b;
            }
        }
    };
    put(0, version);
    put(5, &[area]);
    put(7, &[available]);
    for (i, v) in values.iter().enumerate() {
        let mut b = Vec::new();
        order.put_u16(&mut b, *v);
        put(at.saturating_add(i.saturating_mul(2)), &b);
    }
    r
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn record(version: &[u8; 4], area: u8, available: u8, values: [u16; 6]) -> Vec<u8> {
        synthetic_af_info(version, area, available, values, ByteOrder::Little)
    }

    const GOOD: [u16; 6] = [8000, 4000, 2000, 3000, 400, 200];

    fn point(model: &str, orientation: u16, mode: &str, info: &[u8]) -> Option<FocusPoint> {
        crate::extract(&synthetic_nef(model, orientation, mode, info, ByteOrder::Little, 0, 0)).focus
    }

    #[test]
    fn every_version_gives_the_box_the_camera_recorded() {
        for version in [b"0300", b"0301", b"0400", b"0401"] {
            let p = point("NIKON Z 9", 1, "AF-C", &record(version, 207, 1, GOOD)).expect("a point");
            assert_eq!(p.rect, Rect { x0: 0.225, y0: 0.725, x1: 0.275, y1: 0.775 }, "{version:?}");
            assert_eq!(p.words(), vec!["AF-C", "3D-tracking"]);
        }
        // a portrait shot: the sensor's frame turned upright
        let p = point("NIKON Z 9", 8, "AF-C", &record(b"0400", 7, 1, GOOD)).expect("a point");
        let want = Orientation::from_exif(8).map_norm_rect(Rect { x0: 0.225, y0: 0.725, x1: 0.275, y1: 0.775 });
        assert_eq!((p.rect, p.area.as_deref()), (want, Some("AF area 7")));
    }

    #[test]
    fn no_point_without_focus_or_a_usable_box() {
        let info = record(b"0400", 197, 1, GOOD);
        for mode in ["MANUAL", "Manual", "MF"] {
            assert_eq!(point("NIKON Z 9", 1, mode, &info), None, "{mode}");
        }
        for available in [0, 2] {
            assert_eq!(point("NIKON Z 9", 1, "AF-C", &record(b"0400", 197, available, GOOD)), None);
        }
        for version in [b"0100", b"0101", b"0402"] {
            let mut r = info.clone();
            r[..4].copy_from_slice(version);
            assert_eq!(point("NIKON Z 9", 1, "AF-C", &r), None, "{version:?}");
        }
        let none = |values| point("NIKON Z 9", 1, "AF-C", &record(b"0400", 197, 1, values));
        assert_eq!(none([0, 4000, 0, 1000, 400, 200]), None);
        assert_eq!(none([8000, 0, 2000, 0, 400, 200]), None);
        assert_eq!(none([8000, 4000, 2000, 1000, 0, 200]), None);
        assert_eq!(none([8000, 4000, 2000, 1000, 400, 0]), None);
        assert_eq!(none([8000, 4000, 8001, 1000, 400, 200]), None, "just outside");
        assert_eq!(none([8000, 4000, 2000, 4001, 400, 200]), None, "just outside");
        assert!(none([8000, 4000, 8000, 4000, 400, 200]).is_some(), "on the edge: clipped, not refused");
        assert_eq!(none([8000, 4000, 0, 0, 400, 200]), None, "unset");
        assert!(none([8000, 4000, 0, 1, 400, 200]).is_some());
    }

    #[test]
    fn only_checked_bodies() {
        for model in NIKON_MODELS {
            assert!(model_verified(&format!("NIKON {model}")) && model_verified(&format!("NIKON CORPORATION NIKON {model}")), "{model}");
        }
        for other in ["NIKON ZR", "NIKON Z50_2", "NIKON D700", "Z 9", "SONY Z 9", "NIKON Z 90", "", "NIKON "] {
            assert!(!model_verified(other), "{other}");
        }
        assert_eq!(point("NIKON ZR", 1, "AF-C", &record(b"0400", 197, 1, GOOD)), None);
    }

    #[test]
    fn hostile_records_never_panic() {
        let info = record(b"0400", 197, 1, GOOD);
        for n in 0..info.len() {
            let _ = point("NIKON Z 9", 1, "AF-C", &info[..n]);
        }
        let f = synthetic_nef("NIKON Z 9", 1, "AF-C", &info, ByteOrder::Little, 0, 0);
        for n in 0..f.len() {
            let _ = crate::extract(&f[..n]);
            let mut bad = f.clone();
            bad[n] ^= 0xff;
            let _ = crate::extract(&bad);
            let _ = crate::focus::read_header(bad.len() as u64, &mut |off, buf| {
                let start = off as usize;
                buf.copy_from_slice(bad.get(start..start + buf.len()).ok_or(std::io::ErrorKind::UnexpectedEof)?);
                Ok(())
            });
        }
    }

    /// The record past the first read, as in real NEFs: the header reader has to follow the note's own
    /// header, in either byte order, and fetch each.
    #[test]
    fn a_header_read_finds_the_same_point() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let info = synthetic_af_info(b"0401", 193, 1, GOOD, order);
            let f = synthetic_nef("NIKON Z6_3", 8, "AF-S", &info, order, 40_000, 4 << 20);
            let at = f.windows(4).position(|w| w == b"0401").expect("the record");
            assert!(at as u64 > crate::focus::HEADER_PREFIX, "{at}");
            let whole = crate::extract(&f).focus.expect("a point");
            let mut asked = 0usize;
            let got = crate::focus::read_header(f.len() as u64, &mut |off, buf| {
                asked += buf.len();
                let start = off as usize;
                buf.copy_from_slice(&f[start..start + buf.len()]);
                Ok(())
            })
            .unwrap();
            assert_eq!(got.focus, Some(whole), "{order:?}");
            assert!(asked < 200_000, "{asked}");
        }
    }
}
