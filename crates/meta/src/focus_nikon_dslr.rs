#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
//! Nikon DSLRs' focus box, from the maker note's AFInfo2 (`0x00b7`), versions `0100` and `0101`. The body records
//! which of its autofocus points it used, by number; where each point is comes from [`crate::nikon_af_points`].
//!
//! | Offset | `0100` | `0101` |
//! |---|---|---|
//! | 4 | AFDetectionMethod: 0 = the viewfinder's points (phase detect), 1 = live view (contrast detect) | same |
//! | 5 | AFAreaMode | same |
//! | 6 | the module: 1 = 51 points, 7 = 153 points | same |
//! | points in focus, one bit each, point 1 = bit 0 of the first byte | at 8 | at `0x30`, else at 8 |
//! | the primary point's number | byte 7 | byte `0x44` |
//! | live view: int16u width and height, centre x and y, box width and height | from `0x10` | from `0x46` |
//!
//! **The box** covers the points in focus, else the primary point (the Canon rule, `focus_canon`). A body shooting a
//! crop of its frame (CropHiSpeed `0x001b`: mode, sensor width and height, crop width and height, crop left and top)
//! gets the position within the crop.
//!
//! **No point**: a body without a map in [`body_map`]; a module other than the map's; no point recorded or none inside
//! the crop. Not read: the older AFInfo (`0x0088`, D100, D1 and D2 bodies).
//!
//! Tag identities, offsets and area names are from `Image/ExifTool/Nikon.pm` of ExifTool 13.44 (see `NOTICE`). Boxes
//! were drawn on real pictures from the D300, D3, D3S, D3X, D4S, D5, D500, D7200, D810 and D850.

use crate::focus::FocusPoint;
use crate::nikon_af_points::{D3X, D4, D5, D300, D500, D700, D800, D850, D7200, NAMES_51, NAMES_153, PointMap};
use crate::{Orientation, Rect};
use lcc_tiff::{ByteOrder, Ifd};

/// CropHiSpeed.
pub(crate) const CROP_HI_SPEED: u16 = 0x001b;

/// The map of the body called `name` (as after `NIKON ` in the Exif Model). Bodies sharing an autofocus module and frame
/// share a map.
pub(crate) fn body_map(name: &str) -> Option<&'static PointMap> {
    Some(match name {
        "D300" => &D300,
        "D3" | "D3S" => &D700,
        "D3X" => &D3X,
        "D4S" => &D4,
        "D5" => &D5,
        "D500" => &D500,
        "D7200" => &D7200,
        "D810" => &D800,
        "D850" => &D850,
        _ => return None,
    })
}

/// The viewfinder AF-area mode's name; an unlisted one is shown by number.
fn area_name(v: u8) -> String {
    match v {
        0 => "Single Area",
        1 => "Dynamic Area",
        2 => "Dynamic Area (closest subject)",
        3 => "Group Dynamic",
        4 => "Dynamic Area (9 points)",
        5 => "Dynamic Area (21 points)",
        6 => "Dynamic Area (51 points)",
        7 => "Dynamic Area (51 points, 3D-tracking)",
        8 => "Auto-area",
        9 => "Dynamic Area (3D-tracking)",
        10 => "Single Area (wide)",
        11 => "Dynamic Area (wide)",
        12 => "Dynamic Area (wide, 3D-tracking)",
        13 => "Group Area",
        14 => "Dynamic Area (25 points)",
        15 => "Dynamic Area (72 points)",
        16 => "Group Area (HL)",
        17 => "Group Area (VL)",
        18 => "Dynamic Area (49 points)",
        _ => return format!("AF area {v}"),
    }
    .to_string()
}

/// The part of the full frame the picture is: its left, top, width and height in the map's pixels.
fn frame(ifd: &Ifd, map: &PointMap) -> Option<(f64, f64, f64, f64)> {
    let full = (0.0, 0.0, f64::from(map.width), f64::from(map.height));
    let Some(crop) = ifd.u64s(CROP_HI_SPEED) else { return Some(full) };
    let [_, sensor_w, sensor_h, w, h, left, top] = crop.as_slice() else { return Some(full) };
    if w >= sensor_w && h >= sensor_h {
        return Some(full);
    }
    // the sensor's sizes include a border round the picture, and so does the crop's
    let inside = |crop: u64, sensor: u64, full: u16| crop.checked_sub(sensor.checked_sub(u64::from(full))?).filter(|&v| v > 0);
    let num = |v: u64| u32::try_from(v).ok().map(f64::from);
    Some((num(*left)?, num(*top)?, num(inside(*w, *sensor_w, map.width)?)?, num(inside(*h, *sensor_h, map.height)?)?))
}

/// The box round the points `names` that lie in the picture, in the sensor's landscape frame.
fn points_box<'a>(map: &PointMap, frame: (f64, f64, f64, f64), names: impl Iterator<Item = &'a str>) -> Option<Rect> {
    let (left, top, width, height) = frame;
    let mut all: Option<Rect> = None;
    for name in names {
        let Some(&(_, x, y, w, h)) = map.points.iter().find(|p| p.0 == name) else { continue };
        let (x, y, w, h) = (f64::from(x) - left, f64::from(y) - top, f64::from(w), f64::from(h));
        if !(0.0..=width).contains(&x) || !(0.0..=height).contains(&y) {
            continue;
        }
        let r = Rect { x0: (x - w / 2.0) / width, y0: (y - h / 2.0) / height, x1: (x + w / 2.0) / width, y1: (y + h / 2.0) / height };
        all = Some(match all {
            None => r,
            Some(a) => Rect { x0: a.x0.min(r.x0), y0: a.y0.min(r.y0), x1: a.x1.max(r.x1), y1: a.y1.max(r.y1) },
        });
    }
    all
}

/// The numbers of the points set in a bit mask, from 1.
fn set_points(mask: &[u8]) -> impl Iterator<Item = usize> + '_ {
    mask.iter().enumerate().flat_map(|(i, &byte)| {
        (0..8usize).filter(move |&j| byte & (1u8 << j) != 0).filter_map(move |j| i.checked_mul(8)?.checked_add(j)?.checked_add(1))
    })
}

/// The box of the viewfinder points the record names.
fn phase_box(info: &[u8], map: &PointMap, frame: (f64, f64, f64, f64)) -> Option<Rect> {
    let names: &[&str] = match (info.get(6)?, map.points.len()) {
        (1, 51) => &NAMES_51,
        (7, 55) => &NAMES_153,
        _ => return None,
    };
    let bytes = names.len().div_ceil(8);
    let newer = info.get(..4)? == b"0101";
    let (masks, primary): (&[usize], usize) = if newer { (&[0x30, 8], 0x44) } else { (&[8], 7) };
    let name = |n: usize| n.checked_sub(1).and_then(|i| names.get(i)).copied();
    let in_focus = masks.iter().find_map(|&at| {
        let mask = info.get(at..at.checked_add(bytes)?)?;
        set_points(mask).any(|n| name(n).is_some()).then_some(mask)
    });
    match in_focus {
        Some(mask) => points_box(map, frame, set_points(mask).filter_map(name)),
        None => points_box(map, frame, info.get(primary).and_then(|&n| name(usize::from(n))).into_iter()),
    }
}

/// The box live view recorded, as positions in its own frame.
fn contrast_box(info: &[u8], order: ByteOrder) -> Option<Rect> {
    let at: usize = if info.get(..4)? == b"0101" { 0x46 } else { 0x10 };
    let mut v = [0f64; 6];
    for (i, out) in v.iter_mut().enumerate() {
        *out = f64::from(order.read_u16(info, at.checked_add(i.checked_mul(2)?)?)?);
    }
    let [w, h, x, y, fw, fh] = v;
    if w < 1.0 || h < 1.0 || fw < 1.0 || fh < 1.0 || x > w || y > h || (x == 0.0 && y == 0.0) {
        return None;
    }
    Some(Rect { x0: (x - fw / 2.0) / w, y0: (y - fh / 2.0) / h, x1: (x + fw / 2.0) / w, y1: (y + fh / 2.0) / h })
}

/// Decode the focus box of a DSLR's AFInfo2 record `info`, for the body `model` (the Exif Model).
pub(crate) fn focus(ifd: &Ifd, order: ByteOrder, orientation: Orientation, model: &str, mode: Option<String>, info: &[u8]) -> Option<FocusPoint> {
    let map = body_map(model.trim().strip_prefix("NIKON ")?)?;
    let (sensor, area) = match info.get(4)? {
        0 => (phase_box(info, map, frame(ifd, map)?)?, info.get(5).map(|&a| area_name(a))),
        1 => (contrast_box(info, order)?, Some("Contrast-detect".to_string())),
        _ => return None,
    };
    FocusPoint { rect: orientation.map_norm_rect(sensor), mode, area, tracking: None }.sanitized()
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects, clippy::indexing_slicing, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::focus::{synthetic_af_info, synthetic_nef};
    use lcc_tiff::{IfdBuilder, TiffWriter, Value, makernote};

    /// A record of `version`: detection `detect`, module `schema`, `primary` point, and `in_focus` points.
    fn record(version: &[u8; 4], detect: u8, schema: u8, primary: u8, in_focus: &[usize]) -> Vec<u8> {
        let mut r = vec![0u8; 0x60];
        r[..4].copy_from_slice(version);
        (r[4], r[5], r[6]) = (detect, 0, schema);
        let (mask, at) = if version == b"0101" { (0x30, 0x44) } else { (8, 7) };
        r[at] = primary;
        for &n in in_focus {
            r[mask + (n - 1) / 8] |= 1 << ((n - 1) % 8);
        }
        r
    }

    /// The box for `info` on `model`, with the CropHiSpeed values `crop` when given.
    fn boxed(model: &str, info: Vec<u8>, crop: Option<[u16; 7]>) -> Option<FocusPoint> {
        let mut note = IfdBuilder::new();
        note.set(0x00b7, Value::Undefined(info));
        if let Some(c) = crop {
            note.set(CROP_HI_SPEED, Value::Short(c.to_vec()));
        }
        let mut blob = b"Nikon\0\x02\x10\0\0".to_vec();
        blob.extend(TiffWriter { order: ByteOrder::Little, bigtiff: false }.write(&[note]).unwrap());
        let mn = makernote::parse_makernote(&blob, 0, blob.len() as u64, ByteOrder::Little, "NIKON CORPORATION").unwrap();
        let info = mn.ifd.bytes(0x00b7).unwrap();
        focus(&mn.ifd, mn.order, Orientation::default(), model, Some("AF-S".into()), info)
    }

    /// The rect of one point of a `width` x `height` frame.
    fn at(x: f64, y: f64, w: f64, h: f64, width: f64, height: f64) -> Rect {
        Rect { x0: (x - w / 2.0) / width, y0: (y - h / 2.0) / height, x1: (x + w / 2.0) / width, y1: (y + h / 2.0) / height }
    }

    fn near(a: Rect, b: Rect) -> bool {
        [a.x0 - b.x0, a.y0 - b.y0, a.x1 - b.x1, a.y1 - b.y1].iter().all(|d| d.abs() < 1e-9)
    }

    #[test]
    fn every_map_is_whole_and_inside_its_frame() {
        for name in ["D300", "D3", "D3S", "D3X", "D4S", "D5", "D500", "D7200", "D810", "D850"] {
            let map = body_map(name).unwrap();
            let names: &[&str] = if map.points.len() == 51 { &NAMES_51 } else { &NAMES_153 };
            assert!(map.points.len() == 51 || map.points.len() == 55, "{name}");
            for (i, &(p, x, y, w, h)) in map.points.iter().enumerate() {
                assert!(names.contains(&p), "{name} {p}");
                assert!(!map.points.iter().skip(i + 1).any(|q| q.0 == p), "{name} {p} twice");
                assert!(x >= w / 2 && y >= h / 2 && x + w / 2 <= map.width && y + h / 2 <= map.height, "{name} {p}");
            }
        }
        assert!(body_map("D700").is_none() && body_map("Z 9").is_none() && body_map("").is_none());
    }

    #[test]
    fn the_primary_point_is_boxed_when_none_is_marked_in_focus() {
        // point 1 is the centre of both modules: C6 of 51, E9 of 153
        let p = boxed("NIKON D3", record(b"0100", 0, 1, 1, &[]), None).unwrap();
        assert!(near(p.rect, at(2128.0, 1416.0, 180.0, 140.0, 4256.0, 2832.0)), "{p:?}");
        assert_eq!(p.words(), ["AF-S", "Single Area"]);
        let p = boxed("NIKON D500", record(b"0101", 0, 7, 1, &[]), None).unwrap();
        assert!(near(p.rect, at(2784.0, 1856.0, 170.0, 170.0, 5568.0, 3712.0)), "{p:?}");
    }

    #[test]
    fn points_in_focus_are_boxed_ahead_of_the_primary() {
        // 153-point numbers 1 (E9) and 5 (A9): the box spans both, not the primary
        let p = boxed("NIKON D500", record(b"0101", 0, 7, 3, &[1, 5]), None).unwrap();
        assert!(near(p.rect, Rect { x0: 2699.0 / 5568.0, y0: 921.0 / 3712.0, x1: 2869.0 / 5568.0, y1: 1941.0 / 3712.0 }), "{p:?}");
        // a point in focus that the map does not list is left out; only such points means the primary
        assert_eq!(boxed("NIKON D500", record(b"0101", 0, 7, 1, &[2]), None), None, "D9 is not a listed position");
        // the last point of the mask is read: 153 is a listed position or nothing is boxed, never a panic
        let last = NAMES_153[152];
        assert_eq!(boxed("NIKON D500", record(b"0101", 0, 7, 0, &[153]), None).is_some(), D500.points.iter().any(|p| p.0 == last));
        let p51 = boxed("NIKON D3", record(b"0100", 0, 1, 0, &[51]), None).unwrap();
        assert!(p51.rect.x1 < 0.5, "point 51 is D1, at the left: {p51:?}");
        assert_eq!(set_points(&[0x01, 0x80]).collect::<Vec<_>>(), [1, 16]);
    }

    #[test]
    fn a_crop_moves_and_scales_the_point() {
        let info = record(b"0101", 0, 7, 1, &[]);
        let dx = [2, 8288, 5520, 5440, 3616, 1424, 952];
        let p = boxed("NIKON D850", info.clone(), Some(dx)).unwrap();
        assert!(near(p.rect, at(4128.0 - 1424.0, 2752.0 - 952.0, 157.0, 152.0, 5408.0, 3600.0)), "{p:?}");
        let whole = boxed("NIKON D850", info.clone(), Some([11, 8288, 5520, 8288, 5520, 0, 0])).unwrap();
        assert_eq!(Some(whole), boxed("NIKON D850", info.clone(), None), "uncropped is the full frame");
        // a point outside the crop has no box
        let left = record(b"0101", 0, 7, 0, &[NAMES_153.iter().position(|&n| n == "E1").unwrap() + 1]);
        assert!(boxed("NIKON D850", left.clone(), None).is_some());
        // (the DX crop holds every one of the D850's points, so a tighter one is used here)
        assert!(boxed("NIKON D850", left.clone(), Some(dx)).is_some());
        assert_eq!(boxed("NIKON D850", left, Some([4, 8288, 5520, 2032, 1520, 3128, 2000])), None);
        // a crop that cannot be placed gives none rather than a wrong one
        for bad in [[2, 100, 100, 90, 90, 0, 0], [2, 9000, 6000, 700, 400, 0, 0]] {
            assert_eq!(boxed("NIKON D850", info.clone(), Some(bad)), None, "{bad:?}");
        }
    }

    #[test]
    fn live_view_gives_its_own_coordinates() {
        for (version, at_) in [(b"0100", 0x10), (b"0101", 0x46)] {
            let mut r = record(version, 1, 0, 0, &[]);
            for (i, v) in [8000u16, 4000, 2000, 3000, 400, 200].into_iter().enumerate() {
                r[at_ + 2 * i..at_ + 2 * i + 2].copy_from_slice(&v.to_le_bytes());
            }
            let p = boxed("NIKON D850", r.clone(), None).unwrap();
            assert!(near(p.rect, at(2000.0, 3000.0, 400.0, 200.0, 8000.0, 4000.0)), "{p:?}");
            assert_eq!(p.words(), ["AF-S", "Contrast-detect"]);
            r.truncate(at_ + 11);
            assert_eq!(boxed("NIKON D850", r, None), None);
        }
    }

    #[test]
    fn what_it_cannot_place_gives_no_point() {
        let good = record(b"0101", 0, 7, 1, &[1]);
        assert!(boxed("NIKON D500", good.clone(), None).is_some());
        assert_eq!(boxed("NIKON D700", good.clone(), None), None, "no map is enabled for it");
        assert_eq!(boxed("NIKON D3", good.clone(), None), None, "a 153-point record on a 51-point body");
        for (schema, primary, detect) in [(0, 1, 0), (2, 1, 0), (7, 0, 0), (7, 154, 0), (7, 1, 2)] {
            assert_eq!(boxed("NIKON D500", record(b"0101", detect, schema, primary, &[]), None), None, "{schema} {primary} {detect}");
        }
        for n in 0..good.len() {
            let _ = boxed("NIKON D500", good[..n].to_vec(), None);
        }
    }

    /// Through a whole file and the header reader, with the body's list entry and manual focus.
    #[test]
    fn a_dslr_nef_decodes_through_extract() {
        let mut info = synthetic_af_info(b"0101", 0, 0, [0; 6], ByteOrder::Little);
        info.resize(0x60, 0);
        (info[4], info[6], info[0x44]) = (0, 7, 1);
        let point = |mode: &str| crate::extract(&synthetic_nef("NIKON D500", 1, mode, &info, ByteOrder::Little, 0, 0)).focus;
        assert!(point("AF-C").is_some());
        assert_eq!(point("MANUAL"), None);
    }
}
