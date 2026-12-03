#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
//! Exif / TIFF tags → [`Metadata`] (CIPA DC-008 Exif 2.32, TIFF 6.0, DNG 1.7 tag semantics).

use crate::{DateTime, Flash, Gps, Metadata, Orientation};
use lcc_tiff::{Ifd, ParseOptions, Tiff, TiffError, tags as t};

/// Strip an `Exif\0\0` (or `Exif\0\xff`) prefix as found in JPEG APP1 and some WebP `EXIF` chunks.
pub fn strip_exif_header(b: &[u8]) -> &[u8] {
    match b {
        [b'E', b'x', b'i', b'f', 0, _, rest @ ..] => rest,
        _ => b,
    }
}

/// Read metadata from a TIFF-structured Exif block (a whole TIFF/DNG/raw file, or the payload of a JPEG APP1
/// Exif segment with or without the `Exif\0\0` prefix). Malformed input yields whatever could be read.
pub fn read_exif(bytes: &[u8]) -> Metadata {
    try_read_exif(bytes).unwrap_or_default()
}

/// Whether an Exif block (as [`read_exif`] takes it) has a GPS latitude or longitude, whether or not
/// it reads as a position: [`Metadata::gps`] is left empty when a hemisphere ref is missing or not
/// `N`/`S`/`E`/`W`, but the coordinates are still in the file. A block that can't be parsed says
/// nothing here (Remove Location's check treats unreadable metadata on its own).
pub fn exif_has_gps_coordinates(bytes: &[u8]) -> bool {
    let Ok(tiff) = lcc_tiff::Tiff::parse(strip_exif_header(bytes)) else { return false };
    tiff.gps().is_some_and(|g| g.value(t::GPS_LATITUDE).is_some() || g.value(t::GPS_LONGITUDE).is_some())
}

/// Like [`read_exif`] but reports a structurally invalid TIFF header / IFD0.
pub fn try_read_exif(bytes: &[u8]) -> Result<Metadata, TiffError> {
    try_read_exif_with(bytes, &ParseOptions::default())
}

/// [`try_read_exif`] with the caller's parser options (its value allocation budget in particular).
/// A decoder working from a sparse buffer — only selected ranges of the logical file are actually
/// loaded, the rest is zeros — must not size its allocations by the logical file length, which
/// unrelated bytes of the file can inflate at no cost to the attacker.
pub fn try_read_exif_with(bytes: &[u8], opts: &ParseOptions) -> Result<Metadata, TiffError> {
    let data = strip_exif_header(bytes);
    let tiff = Tiff::parse_with(data, opts)?;
    let mut m = from_tiff(&tiff);
    // Panasonic (and some Canons) write no LensModel, only the name in their maker note
    if m.lens_model.is_none() {
        m.lens_model = panasonic_maker_note_lens(data, &tiff).or_else(|| canon_maker_note_lens(data, &tiff));
    }
    fill_from_panasonic_jpg_from_raw(&mut m, &tiff);
    // the maker note's values are offsets into the stream, which `from_tiff` doesn't have
    m.focus = crate::focus::read(data, &tiff, m.make.as_deref(), m.model.as_deref(), m.orientation);
    Ok(m)
}

fn text(ifd: Option<&Ifd>, tag: u16) -> Option<String> {
    let s = ifd?.string(tag)?;
    let s = s.trim().to_string();
    (!s.is_empty() && !s.bytes().all(|b| b == b' ' || b == 0)).then_some(s)
}

fn pos(v: Option<f64>) -> Option<f64> {
    v.filter(|x| x.is_finite() && *x > 0.0)
}

/// Build [`Metadata`] from a parsed TIFF stream (IFD0 + Exif + GPS; DNG tags as fallbacks).
pub fn from_tiff(tiff: &Tiff) -> Metadata {
    let ifd0 = tiff.ifds.first();
    let exif = tiff.exif();
    let gps = tiff.gps();
    let either = |tag: u16| exif.and_then(|e| e.value(tag)).or_else(|| ifd0.and_then(|i| i.value(tag)));
    let mut m = Metadata {
        make: text(ifd0, t::MAKE),
        model: text(ifd0, t::MODEL).or_else(|| text(ifd0, t::UNIQUE_CAMERA_MODEL)),
        software: text(ifd0, t::SOFTWARE),
        artist: text(ifd0, t::ARTIST),
        copyright: text(ifd0, t::COPYRIGHT),
        caption: text(ifd0, t::IMAGE_DESCRIPTION),
        serial_number: text(exif, t::BODY_SERIAL_NUMBER).or_else(|| text(ifd0, t::CAMERA_SERIAL_NUMBER)),
        lens_make: text(exif, t::LENS_MAKE),
        lens_model: text(exif, t::LENS_MODEL),
        lens_serial_number: text(exif, t::LENS_SERIAL_NUMBER),
        ..Default::default()
    };
    // Exif requires LensSpecification/LensInfo as 4 rationals.
    let spec = exif.and_then(|e| e.f64s(t::LENS_SPECIFICATION)).or_else(|| ifd0.and_then(|i| i.f64s(t::LENS_INFO)));
    if let Some(&[a, b, c, d]) = spec.as_deref()
        && a > 0.0
    {
        m.lens_spec = Some([a, b, c, d]);
    }
    // Nikon DSLRs write neither LensModel nor LensSpecification, only the same four values in their maker note
    if m.lens_spec.is_none() {
        m.lens_spec = nikon_lens_spec(exif, m.make.as_deref(), tiff.order);
    }
    m.stabilization = nikon_vibration_reduction(exif, m.make.as_deref(), tiff.order);
    m.orientation = ifd0.and_then(|i| i.u16(t::ORIENTATION)).filter(|v| (1..=8).contains(v)).map(Orientation::from_exif);
    // a SHORT 0xFFFF is how writers store -1 (rejected), not a five-star rating (adapted from craft-libs #967)
    m.rating = ifd0.and_then(|i| i.i64(t::RATING)).map(|r| if r == 0xFFFF { -1 } else { r.clamp(-1, 5) } as i8);

    m.exposure_time = pos(either(t::EXPOSURE_TIME).and_then(|v| v.get_f64(0)))
        .or_else(|| exif.and_then(|e| e.f64(t::SHUTTER_SPEED_VALUE)).filter(|v| v.abs() < 64.0).map(|tv| 2f64.powf(-tv)));
    m.f_number = pos(either(t::F_NUMBER).and_then(|v| v.get_f64(0)))
        .or_else(|| exif.and_then(|e| e.f64(t::APERTURE_VALUE)).filter(|v| v.abs() < 64.0).map(|av| 2f64.powf(av / 2.0)));
    let iso = either(t::ISO_SPEED).and_then(|v| v.get_u64(0)).filter(|&v| v > 0);
    let iso_ext = exif.and_then(|e| e.u64(t::RECOMMENDED_EXPOSURE_INDEX).or_else(|| e.u64(t::ISO_SPEED_RATINGS_EXT))).filter(|&v| v > 0);
    m.iso = match (iso, iso_ext) {
        (Some(65535), Some(x)) | (None, Some(x)) => Some(x),
        (Some(v), _) => Some(v),
        _ => None,
    }
    .map(|v| v.min(u32::MAX as u64) as u32);
    m.focal_length = pos(either(t::FOCAL_LENGTH).and_then(|v| v.get_f64(0)));
    m.focal_length_35mm = pos(exif.and_then(|e| e.f64(t::FOCAL_LENGTH_35MM)));
    m.exposure_bias = exif.and_then(|e| e.f64(t::EXPOSURE_BIAS)).filter(|v| v.is_finite() && v.abs() < 100.0);
    m.exposure_program = exif.and_then(|e| e.u16(t::EXPOSURE_PROGRAM));
    m.metering_mode = exif.and_then(|e| e.u16(t::METERING_MODE));
    m.white_balance = exif.and_then(|e| e.u16(t::WHITE_BALANCE));
    m.flash = exif.and_then(|e| e.u16(t::FLASH)).map(|raw| Flash { fired: raw & 1 != 0, raw });

    // capture time: DateTimeOriginal, then DateTimeDigitized, then IFD0 DateTime
    let candidates = [
        (exif, t::DATE_TIME_ORIGINAL, t::OFFSET_TIME_ORIGINAL, t::SUBSEC_TIME_ORIGINAL),
        (exif, t::DATE_TIME_DIGITIZED, t::OFFSET_TIME_DIGITIZED, t::SUBSEC_TIME_DIGITIZED),
        (ifd0, t::DATE_TIME, t::OFFSET_TIME, t::SUBSEC_TIME),
    ];
    for (ifd, dt_tag, off_tag, sub_tag) in candidates {
        if let Some(mut dt) = text(ifd, dt_tag).and_then(|s| DateTime::parse_exif(&s)) {
            if let Some(s) = text(exif, sub_tag) {
                dt = dt.with_subsec(&s);
            }
            dt.offset_minutes = text(exif, off_tag).and_then(|s| DateTime::parse_offset(&s));
            m.capture_time = Some(dt);
            break;
        }
    }

    m.width = exif.and_then(|e| e.u32(t::PIXEL_X_DIMENSION)).filter(|&v| v > 0).or_else(|| ifd0.and_then(|i| i.u32(t::IMAGE_WIDTH)));
    m.height = exif.and_then(|e| e.u32(t::PIXEL_Y_DIMENSION)).filter(|&v| v > 0).or_else(|| ifd0.and_then(|i| i.u32(t::IMAGE_LENGTH)));

    m.gps = gps.and_then(read_gps);
    if let Some(iptc) = ifd0.and_then(|i| i.value(t::IPTC_NAA)) {
        // IPTC-NAA is often typed LONG; re-serialise to bytes in file order.
        let bytes = match iptc {
            lcc_tiff::Value::Byte(b) | lcc_tiff::Value::Undefined(b) => b.clone(),
            other => lcc_tiff::writer::encode(tiff.order, other),
        };
        m.fill_missing(&crate::parse_iptc(&bytes));
    }
    if let Some(x) = ifd0.and_then(|i| i.bytes(t::XMP)).map(String::from_utf8_lossy)
        && let Ok(x) = crate::parse_xmp(&x)
    {
        m.overlay_user_fields(&x.metadata);
        m.fill_missing(&x.metadata);
    }
    m
}

/// Degrees/minutes/seconds triplet as decimal degrees. A component that is present but not a number (a rational
/// with a zero denominator, as in the placeholder GPS block phones write without a fix) makes the whole value unusable.
fn dms(ifd: &Ifd, tag: u16) -> Option<f64> {
    let v = ifd.value(tag)?;
    let part = |i: usize| if i < v.count() { v.get_f64(i) } else { Some(0.0) };
    let d = v.get_f64(0)?;
    let deg = d + part(1)? / 60.0 + part(2)? / 3600.0;
    deg.is_finite().then_some(deg)
}

/// `Some(true)` for the negative hemisphere (`neg`), `Some(false)` for `pos`, `None` when the ref is missing or invalid.
fn hemisphere(g: &Ifd, tag: u16, pos: char, neg: char) -> Option<bool> {
    match g.string(tag)?.trim_start().chars().next()?.to_ascii_uppercase() {
        c if c == neg => Some(true),
        c if c == pos => Some(false),
        _ => None,
    }
}

fn read_gps(g: &Ifd) -> Option<Gps> {
    let mut lat = dms(g, t::GPS_LATITUDE)?;
    let mut lon = dms(g, t::GPS_LONGITUDE)?;
    if hemisphere(g, t::GPS_LATITUDE_REF, 'N', 'S')? {
        lat = -lat;
    }
    if hemisphere(g, t::GPS_LONGITUDE_REF, 'E', 'W')? {
        lon = -lon;
    }
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    let altitude = g.f64(t::GPS_ALTITUDE).filter(|a| a.is_finite()).map(|a| if g.u32(t::GPS_ALTITUDE_REF) == Some(1) { -a } else { a });
    Some(Gps { latitude: lat, longitude: lon, altitude })
}

/// Panasonic maker note tag `0x0051` (LensType in the ExifTool Panasonic tag names): the lens name, ASCII.
const PANASONIC_LENS_TYPE: u16 = 0x0051;
/// RW2/RWL IFD0 tag `0x002E` (JpgFromRaw): a JPEG whose APP1 holds the full Exif, maker note included.
const PANASONIC_JPG_FROM_RAW: u16 = 0x002E;

/// The lens name in the Panasonic maker note (tag `0x0051`) of this Exif or RW2 stream (`data` starts at its
/// TIFF header): the note of its own Exif IFD, else, for a raw, the note in its JpgFromRaw's Exif.
pub(crate) fn panasonic_maker_note_lens(data: &[u8], tiff: &Tiff) -> Option<String> {
    panasonic_lens(data, tiff).or_else(|| panasonic_jpg_from_raw_lens(tiff))
}

/// The lens name in a `Panasonic\0` maker note of this Exif stream (`data` starts at its TIFF header).
fn panasonic_lens(data: &[u8], tiff: &Tiff) -> Option<String> {
    let exif = tiff.exif()?;
    if !exif.bytes(t::MAKER_NOTE)?.starts_with(b"Panasonic\0") {
        return None;
    }
    let e = exif.get(t::MAKER_NOTE)?;
    let make = tiff.ifds.first().and_then(|i| i.string(t::MAKE)).unwrap_or_default();
    let mn = lcc_tiff::makernote::parse_makernote(data, e.offset, e.count() as u64, tiff.order, &make)?;
    text(Some(&mn.ifd), PANASONIC_LENS_TYPE)
}

/// RW2/RWL IFD0 tags `0x0017` (ISO, int16u) and `0x0037` (the int32u ISO of newer bodies).
const PANASONIC_ISO: u16 = 0x0017;
const PANASONIC_ISO_32: u16 = 0x0037;

/// A RW2's own Exif IFD is a short subset (older bodies leave out ISOSpeedRatings and more). The full Exif is in
/// the APP1 of its JpgFromRaw: fill what the raw stream lacks from there, then fall back to the ISO in the
/// Panasonic raw IFD0. The raw's own values and dimensions stay; the preview's would be smaller. A truncated or
/// garbage embedded JPEG / TIFF fills nothing.
fn fill_from_panasonic_jpg_from_raw(m: &mut Metadata, tiff: &Tiff) {
    let Some(ifd0) = tiff.ifds.first() else { return };
    let Some(jpg) = ifd0.bytes(PANASONIC_JPG_FROM_RAW) else { return };
    if let Some(exif) = crate::jpeg_segments(jpg).exif
        && let Ok(inner) = Tiff::parse(strip_exif_header(&exif))
    {
        let mut full = from_tiff(&inner);
        (full.width, full.height) = (None, None);
        m.fill_missing(&full);
    }
    if m.iso.is_none() {
        m.iso = ifd0.u32(PANASONIC_ISO).or_else(|| ifd0.u32(PANASONIC_ISO_32)).filter(|&v| v > 0 && v < u32::MAX);
    }
}

/// The lens name from the Exif of a RW2's (or Leica RWL's) embedded JpgFromRaw.
fn panasonic_jpg_from_raw_lens(tiff: &Tiff) -> Option<String> {
    let jpg = tiff.ifds.first()?.bytes(PANASONIC_JPG_FROM_RAW)?;
    let exif = crate::jpeg_segments(jpg).exif?;
    let data = strip_exif_header(&exif);
    panasonic_lens(data, &Tiff::parse(data).ok()?)
}

/// Canon maker note tag `0x0095` (LensModel in the ExifTool Canon tag names): the lens name as ASCII. Older
/// bodies instead record a numeric LensType (CameraSettings, tag `0x0001`, index 22), which is no name to read.
const CANON_LENS_MODEL: u16 = 0x0095;

/// The lens name in a Canon maker note of this Exif stream (`data` starts at its TIFF header): the note of
/// its own Exif IFD. Only consulted when Make is Canon, so other vendors' plain notes are never read as lenses.
fn canon_maker_note_lens(data: &[u8], tiff: &Tiff) -> Option<String> {
    let make = tiff.ifds.first().and_then(|i| i.string(t::MAKE)).unwrap_or_default();
    if !make.trim().to_ascii_uppercase().starts_with("CANON") {
        return None;
    }
    let exif = tiff.exif()?;
    let e = exif.get(t::MAKER_NOTE)?;
    let mn = lcc_tiff::makernote::parse_makernote(data, e.offset, e.count() as u64, tiff.order, &make)?;
    text(Some(&mn.ifd), CANON_LENS_MODEL)
}

/// Nikon maker note tag `0x0084` (Lens in the ExifTool Nikon tag names): shortest and longest focal length, then the
/// widest aperture at each, as rationals, like Exif LensSpecification. Zero for a lens that doesn't report itself.
const NIKON_LENS: u16 = 0x0084;

/// Nikon maker note tag `0x001F` (VRInfo in the ExifTool Nikon tag names): a four-digit version (`0200` on the Z 7 and
/// Z 8), then VibrationReduction (1 on, 2 off, 0 not available), then the VR mode and type. Every Z 7 and Z 8 raw of a
/// 331-raw sample had it; the value follows the camera's VR setting (in-body, and the lens's VR with it).
const NIKON_VR_INFO: u16 = 0x001F;

/// Whether VR was on, as a Nikon camera records it; `None` when not recorded.
fn nikon_vibration_reduction(exif: Option<&Ifd>, make: Option<&str>, order: lcc_tiff::ByteOrder) -> Option<bool> {
    let make = make?;
    if !make.trim().to_ascii_uppercase().starts_with("NIKON") {
        return None;
    }
    let note = exif?.bytes(t::MAKER_NOTE)?;
    let mn = lcc_tiff::makernote::parse_makernote(note, 0, note.len() as u64, order, make)?;
    let v = mn.ifd.bytes(NIKON_VR_INFO)?;
    if !v.get(..4)?.iter().all(u8::is_ascii_digit) {
        return None;
    }
    match v.get(4)? {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// The lens a Nikon camera records in its maker note, when it's plausible.
fn nikon_lens_spec(exif: Option<&Ifd>, make: Option<&str>, order: lcc_tiff::ByteOrder) -> Option<[f64; 4]> {
    let make = make?;
    if !make.trim().to_ascii_uppercase().starts_with("NIKON") {
        return None;
    }
    let note = exif?.bytes(t::MAKER_NOTE)?;
    let mn = lcc_tiff::makernote::parse_makernote(note, 0, note.len() as u64, order, make)?;
    let s = mn.ifd.f64s(NIKON_LENS)?;
    let [short, long, wide, narrow] = s.as_slice() else { return None };
    let focal = |f: f64| f.is_finite() && f > 0.0 && f < 10_000.0;
    let aperture = |a: f64| a.is_finite() && a > 0.0 && a < 100.0;
    (focal(*short) && focal(*long) && long >= short && aperture(*wide) && aperture(*narrow)).then_some([*short, *long, *wide, *narrow])
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
pub(crate) mod tests {
    use super::*;
    use lcc_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value};

    fn capture_time_tiff(original: Option<&str>, digitized: Option<&str>, ifd0_time: Option<&str>, xmp: Option<&str>) -> Vec<u8> {
        let mut exif = IfdBuilder::new();
        if let Some(value) = original {
            exif.set(t::DATE_TIME_ORIGINAL, Value::Ascii(value.into()));
        }
        if let Some(value) = digitized {
            exif.set(t::DATE_TIME_DIGITIZED, Value::Ascii(value.into()));
        }
        let mut ifd0 = IfdBuilder::new();
        if let Some(value) = ifd0_time {
            ifd0.set(t::DATE_TIME, Value::Ascii(value.into()));
        }
        ifd0.set_child(t::EXIF_IFD, exif);
        if let Some(packet) = xmp {
            ifd0.set(t::XMP, Value::Byte(packet.as_bytes().to_vec()));
        }
        TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
    }

    #[test]
    fn exif_clock_invalid_original_uses_the_next_valid_exif_time() {
        let invalid = "2026:01:01 12:34:56:99";
        let digitized = capture_time_tiff(Some(invalid), Some("2026:01:02 10:00:00"), Some("2026:01:03 11:00:00"), None);
        assert_eq!(read_exif(&digitized).capture_time.map(|date| date.to_iso()), Some("2026-01-02T10:00:00".into()));

        let ifd0 = capture_time_tiff(Some(invalid), Some("2026:01:02 10:00:00:"), Some("2026:01:03 11:00:00"), None);
        assert_eq!(read_exif(&ifd0).capture_time.map(|date| date.to_iso()), Some("2026-01-03T11:00:00".into()));

        let none = capture_time_tiff(Some(invalid), Some("2026:01:02 10:00:00:junk"), Some("2026:01:03 11:00:00:"), None);
        assert_eq!(read_exif(&none).capture_time, None);

        let original = capture_time_tiff(Some("2026:01:04 12:00:00"), Some("2026:01:02 10:00:00"), Some("2026:01:03 11:00:00"), None);
        assert_eq!(read_exif(&original).capture_time.map(|date| date.to_iso()), Some("2026-01-04T12:00:00".into()));
    }

    #[test]
    fn exif_clock_invalid_original_allows_xmp_fallback_and_keeps_raw_tag() {
        let capture = DateTime::parse_iso("2026-01-02T10:00:00Z");
        let packet = crate::write_xmp(&Metadata { capture_time: capture, ..Default::default() }, None);
        let bytes = capture_time_tiff(Some("2026:01:01 12:34:56:99"), None, None, Some(&packet));
        assert_eq!(crate::extract(&bytes).capture_time.map(|date| date.to_iso()), Some("2026-01-02T10:00:00+00:00".into()));

        let without_fallback = capture_time_tiff(Some("2026:01:01 12:34:56:junk"), None, None, None);
        assert_eq!(crate::extract(&without_fallback).capture_time, None);
        assert!(crate::embedded(&without_fallback).exif.is_some(), "rejecting the projection must retain the embedded EXIF block");
    }

    /// An Exif block from a Panasonic body: no LensModel, the lens name in maker note tag 0x0051, whose value
    /// lies outside the note's IFD at an offset relative to the Exif TIFF header (as Panasonic writes it).
    pub(crate) fn panasonic_exif(order: ByteOrder, lens: Option<&str>, lens_model: Option<&str>) -> Vec<u8> {
        let note = |at: u32| {
            let mut v = b"Panasonic\0\0\0".to_vec();
            order.put_u16(&mut v, 1);
            order.put_u16(&mut v, if lens.is_some() { PANASONIC_LENS_TYPE } else { 0x0001 });
            order.put_u16(&mut v, 2);
            let name = format!("{:<34}\0", lens.unwrap_or("0210"));
            order.put_u32(&mut v, name.len() as u32);
            order.put_u32(&mut v, at + 30);
            order.put_u32(&mut v, 0);
            v.extend_from_slice(name.as_bytes());
            v
        };
        let build = |at: u32| {
            let mut exif = IfdBuilder::new();
            exif.set(t::MAKER_NOTE, Value::Undefined(note(at)));
            exif.set(t::FOCAL_LENGTH, Value::Rational(vec![(25, 1)]));
            if let Some(l) = lens_model {
                exif.set(t::LENS_MODEL, Value::Ascii(l.into()));
            }
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::MAKE, Value::Ascii("Panasonic".into()));
            ifd0.set_child(t::EXIF_IFD, exif);
            TiffWriter::new(order, false).write(&[ifd0]).unwrap()
        };
        // the note's own offset is only known once it is laid out; its length doesn't change
        let first = build(0);
        let at = Tiff::parse(&first).unwrap().exif().unwrap().get(t::MAKER_NOTE).unwrap().offset as u32;
        build(at)
    }

    #[test]
    fn panasonic_maker_note_names_the_lens() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let m = read_exif(&panasonic_exif(order, Some("LUMIX G 25/F1.7"), None));
            assert_eq!(m.lens_model.as_deref(), Some("LUMIX G 25/F1.7"));
            assert_eq!(m.focal_length, Some(25.0));
        }
        // Exif's own LensModel wins, and a note without 0x0051 leaves the lens empty
        let m = read_exif(&panasonic_exif(ByteOrder::Little, Some("LUMIX G 25/F1.7"), Some("Other 25mm")));
        assert_eq!(m.lens_model.as_deref(), Some("Other 25mm"));
        assert_eq!(read_exif(&panasonic_exif(ByteOrder::Little, None, None)).lens_model, None);
    }

    /// A RW2 has the full Exif only in the APP1 of its JpgFromRaw (IFD0 0x002E), not in its own Exif IFD.
    pub(crate) fn panasonic_rw2(lens: &str) -> Vec<u8> {
        let mut jpg = vec![0xff, 0xd8, 0xff, 0xe1];
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend(panasonic_exif(ByteOrder::Little, Some(lens), None));
        jpg.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        jpg.extend(app1);
        jpg.extend_from_slice(&[0xff, 0xda, 0, 2, 0xff, 0xd9]);
        let mut exif = IfdBuilder::new();
        exif.set(t::FOCAL_LENGTH, Value::Rational(vec![(85, 1)]));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("Panasonic".into()));
        ifd0.set(PANASONIC_JPG_FROM_RAW, Value::Undefined(jpg));
        ifd0.set_child(t::EXIF_IFD, exif);
        TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
    }

    #[test]
    fn rw2_reads_the_lens_from_its_jpg_from_raw() {
        let rw2 = panasonic_rw2("LUMIX S 85/F1.8");
        let m = read_exif(&rw2);
        assert_eq!(m.lens_model.as_deref(), Some("LUMIX S 85/F1.8"));
        assert_eq!(m.focal_length, Some(85.0));
        assert_eq!(crate::extract(&rw2).lens_model.as_deref(), Some("LUMIX S 85/F1.8"));
    }

    /// craft-libs #967 (upstream #1995): the Exif Rating 0xFFFF reads as rejected (-1), not as five stars.
    #[test]
    fn rating_65535_reads_as_rejected() {
        let rating = |v: u16| {
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::RATING, Value::Short(vec![v]));
            read_exif(&TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()).rating
        };
        assert_eq!(rating(0xFFFF), Some(-1));
        assert_eq!(rating(3), Some(3));
        assert_eq!(rating(9), Some(5));
    }

    /// A RW2 whose own short Exif IFD lacks ISO, with `inner` as the Exif of its JpgFromRaw and `raw_iso` in
    /// the Panasonic IFD0 tag 0x0017.
    fn rw2_with(inner: Option<IfdBuilder>, raw_iso: Option<u16>) -> Vec<u8> {
        let mut jpg = vec![0xff, 0xd8];
        if let Some(e) = inner {
            let mut i0 = IfdBuilder::new();
            i0.set(t::MAKE, Value::Ascii("Panasonic".into()));
            i0.set_child(t::EXIF_IFD, e);
            let mut app1 = b"Exif\0\0".to_vec();
            app1.extend(TiffWriter::new(ByteOrder::Little, false).write(&[i0]).unwrap());
            jpg.extend_from_slice(&[0xff, 0xe1]);
            jpg.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
            jpg.extend(app1);
        }
        jpg.extend_from_slice(&[0xff, 0xda, 0, 2, 0xff, 0xd9]);
        rw2_around(jpg, raw_iso)
    }

    fn rw2_around(jpg: Vec<u8>, raw_iso: Option<u16>) -> Vec<u8> {
        let mut exif = IfdBuilder::new();
        exif.set(t::EXPOSURE_TIME, Value::Rational(vec![(8, 1)]));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("Panasonic".into()));
        ifd0.set(t::IMAGE_WIDTH, Value::Long(vec![4816]));
        if let Some(v) = raw_iso {
            ifd0.set(PANASONIC_ISO, Value::Short(vec![v]));
        }
        ifd0.set(PANASONIC_JPG_FROM_RAW, Value::Undefined(jpg));
        ifd0.set_child(t::EXIF_IFD, exif);
        TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
    }

    #[test]
    fn rw2_fills_missing_exif_from_its_jpg_from_raw() {
        let mut inner = IfdBuilder::new();
        inner.set(t::ISO_SPEED, Value::Short(vec![160]));
        inner.set(t::EXPOSURE_TIME, Value::Rational(vec![(1, 60)]));
        inner.set(t::PIXEL_X_DIMENSION, Value::Long(vec![1920]));
        let m = read_exif(&rw2_with(Some(inner), Some(200)));
        assert_eq!(m.iso, Some(160), "the JpgFromRaw's ISOSpeedRatings");
        assert_eq!(m.exposure_time, Some(8.0), "the raw's own Exif wins");
        assert_eq!(m.width, Some(4816), "the raw's size, not the preview's");
    }

    #[test]
    fn rw2_falls_back_to_the_panasonic_raw_iso() {
        assert_eq!(read_exif(&rw2_with(None, Some(200))).iso, Some(200));
        assert_eq!(read_exif(&rw2_with(Some(IfdBuilder::new()), Some(200))).iso, Some(200));
        assert_eq!(read_exif(&rw2_with(None, None)).iso, None);
    }

    #[test]
    fn rw2_with_a_hostile_jpg_from_raw_keeps_its_own_values() {
        let mut half = TiffWriter::new(ByteOrder::Little, false).write(&[IfdBuilder::new()]).unwrap();
        half.truncate(5);
        let mut truncated = vec![0xff, 0xd8, 0xff, 0xe1, 0x7f, 0xff];
        truncated.extend_from_slice(b"Exif\0\0");
        truncated.extend_from_slice(&half);
        let bad_tiff = {
            let mut app1 = b"Exif\0\0II*\0".to_vec();
            app1.extend_from_slice(&[0xff; 12]);
            let mut jpg = vec![0xff, 0xd8, 0xff, 0xe1];
            jpg.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
            jpg.extend(app1);
            jpg
        };
        for jpg in [Vec::new(), vec![0xff, 0xd8], truncated, vec![0xffu8; 64], bad_tiff] {
            let m = read_exif(&rw2_around(jpg, Some(200)));
            assert_eq!(m.iso, Some(200));
            assert_eq!(m.exposure_time, Some(8.0));
            assert_eq!(m.width, Some(4816));
        }
    }

    /// Canon maker note tags: `0x0095` holds the lens name as ASCII; `0x0001` is CameraSettings, a table of
    /// int16s whose index 22 is the numeric LensType.
    const CANON_LENS_MODEL_TAG: u16 = 0x0095;
    const CANON_CAMERA_SETTINGS: u16 = 0x0001;

    /// An Exif block from a Canon EOS 5D: `Canon` / `Canon EOS 5D` in IFD0, no LensModel tag, and a plain maker
    /// note whose IFD (value offsets relative to the enclosing TIFF header, as Canon writes it) records
    /// CameraSettings with the numeric LensType at index 22 and, when `lens` is given, the name at `0x0095`.
    fn canon_exif(order: ByteOrder, lens: Option<&str>) -> Vec<u8> {
        let note = |at: u32| {
            // The plain IFD: entry count, one or two 12-byte entries and the next-IFD pointer, then the
            // out-of-line values (CameraSettings, then the lens name when present).
            // pointer, then the out-of-line values (CameraSettings, then the lens name when present).
            let settings_at = at + 2 + 12 * (1 + lens.is_some() as u32) + 4;
            let name_at = settings_at + 60;
            let mut v = Vec::new();
            let entry = |v: &mut Vec<u8>, tag: u16, kind: u16, count: u32, off: u32| {
                order.put_u16(v, tag);
                order.put_u16(v, kind);
                order.put_u32(v, count);
                order.put_u32(v, off);
            };
            order.put_u16(&mut v, 1 + lens.is_some() as u16);
            entry(&mut v, CANON_CAMERA_SETTINGS, 3, 30, settings_at);
            if let Some(name) = lens {
                entry(&mut v, CANON_LENS_MODEL_TAG, 2, name.len() as u32, name_at);
            }
            order.put_u32(&mut v, 0);
            for i in 0..30u16 {
                order.put_u16(&mut v, if i == 22 { 178 } else { 0 }); // 22: numeric LensType, no name
            }
            if let Some(name) = lens {
                v.extend_from_slice(name.as_bytes());
            }
            v
        };
        let build = |at: u32| {
            let mut exif = IfdBuilder::new();
            exif.set(t::MAKER_NOTE, Value::Undefined(note(at)));
            exif.set(t::FOCAL_LENGTH, Value::Rational(vec![(50, 1)]));
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::MAKE, Value::Ascii("Canon".into()));
            ifd0.set(t::MODEL, Value::Ascii("Canon EOS 5D".into()));
            ifd0.set_child(t::EXIF_IFD, exif);
            TiffWriter::new(order, false).write(&[ifd0]).unwrap()
        };
        // the note's own offset is only known once it is laid out; its length doesn't change
        let first = build(0);
        let at = Tiff::parse(&first).unwrap().exif().unwrap().get(t::MAKER_NOTE).unwrap().offset as u32;
        build(at)
    }

    #[test]
    fn canon_maker_note_lens_fills_lens_model() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let m = read_exif(&canon_exif(order, Some("Canon EF 50mm f/1.8 II")));
            assert_eq!(m.lens_model.as_deref(), Some("Canon EF 50mm f/1.8 II"));
            // a note that only records the numeric LensType has no name to fill in
            assert_eq!(read_exif(&canon_exif(order, None)).lens_model, None);
        }
    }

    /// An Exif block from a Nikon body whose maker note records the lens (tag 0x0084) and no LensModel or
    /// LensSpecification, as the D700, D750, D80 and D5300 write it.
    fn nikon_exif(make: &str, lens: Option<[(u32, u32); 4]>, spec: Option<[(u32, u32); 4]>) -> Vec<u8> {
        let mut note = IfdBuilder::new();
        note.set(0x0001, Value::Undefined(b"0210".to_vec()));
        if let Some(l) = lens {
            note.set(NIKON_LENS, Value::Rational(l.to_vec()));
        }
        let mut blob = b"Nikon\0\x02\x10\0\0".to_vec();
        blob.extend(TiffWriter::new(ByteOrder::Little, false).write(&[note]).unwrap());
        let mut exif = IfdBuilder::new();
        exif.set(t::MAKER_NOTE, Value::Undefined(blob));
        if let Some(sp) = spec {
            exif.set(t::LENS_SPECIFICATION, Value::Rational(sp.to_vec()));
        }
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii(make.into()));
        ifd0.set_child(t::EXIF_IFD, exif);
        TiffWriter::new(ByteOrder::Big, false).write(&[ifd0]).unwrap()
    }

    #[test]
    fn nikon_maker_note_lens_fills_the_lens_spec() {
        let zoom = [(18, 1), (135, 1), (35, 10), (56, 10)];
        assert_eq!(read_exif(&nikon_exif("NIKON CORPORATION", Some(zoom), None)).lens_spec, Some([18.0, 135.0, 3.5, 5.6]));
        // Exif's own LensSpecification wins, another make's note is not read, and a lens that reports nothing is left out
        let prime = [(50, 1), (50, 1), (18, 10), (18, 10)];
        assert_eq!(read_exif(&nikon_exif("NIKON CORPORATION", Some(zoom), Some(prime))).lens_spec, Some([50.0, 50.0, 1.8, 1.8]));
        assert_eq!(read_exif(&nikon_exif("Canon", Some(zoom), None)).lens_spec, None);
        assert_eq!(read_exif(&nikon_exif("NIKON CORPORATION", Some([(0, 1), (0, 1), (0, 1), (0, 1)]), None)).lens_spec, None);
        assert_eq!(read_exif(&nikon_exif("NIKON CORPORATION", Some([(200, 1), (80, 1), (28, 10), (28, 10)]), None)).lens_spec, None);
        assert_eq!(read_exif(&nikon_exif("NIKON CORPORATION", None, None)).lens_spec, None);
    }

    /// A Nikon Exif block whose maker note records VRInfo `vr` (`0x001F`), as the Z 7 and Z 8 write it.
    fn nikon_vr_exif(make: &str, vr: &[u8]) -> Vec<u8> {
        let mut note = IfdBuilder::new();
        note.set(0x0001, Value::Undefined(b"0210".to_vec()));
        note.set(NIKON_VR_INFO, Value::Undefined(vr.to_vec()));
        let mut blob = b"Nikon\0\x02\x10\0\0".to_vec();
        blob.extend(TiffWriter::new(ByteOrder::Little, false).write(&[note]).unwrap());
        let mut exif = IfdBuilder::new();
        exif.set(t::MAKER_NOTE, Value::Undefined(blob));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii(make.into()));
        ifd0.set_child(t::EXIF_IFD, exif);
        TiffWriter::new(ByteOrder::Big, false).write(&[ifd0]).unwrap()
    }

    #[test]
    fn nikon_vr_info_says_whether_vr_was_on() {
        let nikon = "NIKON CORPORATION";
        assert_eq!(read_exif(&nikon_vr_exif(nikon, b"0200\x01\x00\x01\x02")).stabilization, Some(true));
        assert_eq!(read_exif(&nikon_vr_exif(nikon, b"0200\x02\x00\x00\x03")).stabilization, Some(false));
        // not available, a broken version, too short, another make: not recorded
        assert_eq!(read_exif(&nikon_vr_exif(nikon, b"0200\x00\x00\x00\x00")).stabilization, None);
        assert_eq!(read_exif(&nikon_vr_exif(nikon, b"\xff\x00\x00\x00\x01\x00")).stabilization, None);
        assert_eq!(read_exif(&nikon_vr_exif(nikon, b"0200")).stabilization, None);
        assert_eq!(read_exif(&nikon_vr_exif("Canon", b"0200\x01\x00\x01\x02")).stabilization, None);
        assert_eq!(read_exif(&nikon_exif(nikon, None, None)).stabilization, None);
    }

    pub(crate) fn sample_exif(order: ByteOrder) -> Vec<u8> {
        let mut exif = IfdBuilder::new();
        exif.set(t::EXPOSURE_TIME, Value::Rational(vec![(1, 250)]));
        exif.set(t::F_NUMBER, Value::Rational(vec![(28, 10)]));
        exif.set(t::ISO_SPEED, Value::Short(vec![400]));
        exif.set(t::DATE_TIME_ORIGINAL, Value::Ascii("2023:07:14 18:30:05".into()));
        exif.set(t::OFFSET_TIME_ORIGINAL, Value::Ascii("+02:00".into()));
        exif.set(t::SUBSEC_TIME_ORIGINAL, Value::Ascii("42".into()));
        exif.set(t::EXPOSURE_BIAS, Value::SRational(vec![(-2, 3)]));
        exif.set(t::METERING_MODE, Value::Short(vec![5]));
        exif.set(t::FLASH, Value::Short(vec![0x19]));
        exif.set(t::FOCAL_LENGTH, Value::Rational(vec![(50, 1)]));
        exif.set(t::FOCAL_LENGTH_35MM, Value::Short(vec![75]));
        exif.set(t::WHITE_BALANCE, Value::Short(vec![0]));
        exif.set(t::EXPOSURE_PROGRAM, Value::Short(vec![3]));
        exif.set(t::LENS_MAKE, Value::Ascii("LensCo".into()));
        exif.set(t::LENS_MODEL, Value::Ascii("50mm F1.8".into()));
        exif.set(t::BODY_SERIAL_NUMBER, Value::Ascii("12345".into()));
        exif.set(t::LENS_SPECIFICATION, Value::Rational(vec![(50, 1), (50, 1), (18, 10), (18, 10)]));
        exif.set(t::PIXEL_X_DIMENSION, Value::Long(vec![6000]));
        exif.set(t::PIXEL_Y_DIMENSION, Value::Long(vec![4000]));
        let mut gps = IfdBuilder::new();
        gps.set(t::GPS_LATITUDE_REF, Value::Ascii("S".into()));
        gps.set(t::GPS_LATITUDE, Value::Rational(vec![(33, 1), (51, 1), (3564, 100)]));
        gps.set(t::GPS_LONGITUDE_REF, Value::Ascii("E".into()));
        gps.set(t::GPS_LONGITUDE, Value::Rational(vec![(151, 1), (12, 1), (4032, 100)]));
        gps.set(t::GPS_ALTITUDE_REF, Value::Byte(vec![1]));
        gps.set(t::GPS_ALTITUDE, Value::Rational(vec![(125, 10)]));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("Maker Inc.".into()));
        ifd0.set(t::MODEL, Value::Ascii("Model X ".into()));
        ifd0.set(t::ORIENTATION, Value::Short(vec![6]));
        ifd0.set(t::ARTIST, Value::Ascii("Jane".into()));
        ifd0.set(t::COPYRIGHT, Value::Ascii("(c) Jane".into()));
        ifd0.set(t::RATING, Value::Short(vec![3]));
        ifd0.set_child(t::EXIF_IFD, exif);
        ifd0.set_child(t::GPS_IFD, gps);
        TiffWriter::new(order, false).write(&[ifd0]).unwrap()
    }

    /// Exif text written in Latin-1 (older cameras and software): a "©" in Copyright, Artist and Description is read
    /// as "©", not turned into U+FFFD (which Update DNG would then write into the original's XMP as the rights).
    #[test]
    fn latin1_copyright_artist_and_description_are_read_as_written() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::ARTIST, Value::Ascii("Ren# Dupont".into()));
            ifd0.set(t::COPYRIGHT, Value::Ascii("# 2009 Ren# Dupont".into()));
            ifd0.set(t::IMAGE_DESCRIPTION, Value::Ascii("Caf# au lait".into()));
            let mut file = TiffWriter::new(order, false).write(&[ifd0]).unwrap();
            // the same text as Latin-1 bytes: '#' stands for the byte the writer can't be given
            for (at, byte) in [("Ren#", 0xe9u8), ("# 2009", 0xa9), ("Caf#", 0xe9)] {
                let mut from = 0;
                while let Some(i) = file[from..].windows(at.len()).position(|w| w == at.as_bytes()) {
                    let hash = from + i + at.find('#').unwrap();
                    file[hash] = byte;
                    from = from + i + 1;
                }
            }
            let m = read_exif(&file);
            assert_eq!(m.artist.as_deref(), Some("Ren\u{e9} Dupont"), "{order:?}");
            assert_eq!(m.copyright.as_deref(), Some("\u{a9} 2009 Ren\u{e9} Dupont"), "{order:?}");
            assert_eq!(m.caption.as_deref(), Some("Caf\u{e9} au lait"), "{order:?}");
        }
    }

    #[test]
    fn reads_all_fields() {
        for order in [ByteOrder::Little, ByteOrder::Big] {
            let m = read_exif(&sample_exif(order));
            assert_eq!(m.make.as_deref(), Some("Maker Inc."));
            assert_eq!(m.model.as_deref(), Some("Model X"));
            assert_eq!(m.exposure_time, Some(0.004));
            assert_eq!(m.f_number, Some(2.8));
            assert_eq!(m.iso, Some(400));
            let dt = m.capture_time.unwrap();
            assert_eq!(dt.to_iso(), "2023-07-14T18:30:05.420+02:00");
            assert!((m.exposure_bias.unwrap() + 0.6667).abs() < 1e-3);
            assert_eq!(m.metering_mode, Some(5));
            assert_eq!(m.flash, Some(Flash { fired: true, raw: 0x19 }));
            assert_eq!(m.focal_length, Some(50.0));
            assert_eq!(m.focal_length_35mm, Some(75.0));
            assert_eq!(m.orientation, Some(Orientation::Rotate90));
            assert_eq!(m.lens_model.as_deref(), Some("50mm F1.8"));
            assert_eq!(m.lens_make.as_deref(), Some("LensCo"));
            assert_eq!(m.serial_number.as_deref(), Some("12345"));
            assert_eq!(m.lens_spec, Some([50.0, 50.0, 1.8, 1.8]));
            assert_eq!((m.width, m.height), (Some(6000), Some(4000)));
            assert_eq!(m.artist.as_deref(), Some("Jane"));
            assert_eq!(m.rating, Some(3));
            let g = m.gps.unwrap();
            assert!((g.latitude + 33.8599).abs() < 1e-4, "{g:?}");
            assert!((g.longitude - 151.2112).abs() < 1e-4);
            assert_eq!(g.altitude, Some(-12.5));
        }
    }

    #[test]
    fn placeholder_gps_block_is_no_location() {
        // Android phones without a fix write NUL refs and 0/0 rationals (#1617).
        let read = |lat_ref: &str, lat: Vec<(u32, u32)>| {
            let mut gps = IfdBuilder::new();
            gps.set(t::GPS_LATITUDE_REF, Value::Ascii(lat_ref.into()));
            gps.set(t::GPS_LATITUDE, Value::Rational(lat));
            gps.set(t::GPS_LONGITUDE_REF, Value::Ascii("E".into()));
            gps.set(t::GPS_LONGITUDE, Value::Rational(vec![(151, 1), (12, 1), (4032, 100)]));
            let mut ifd0 = IfdBuilder::new();
            ifd0.set_child(t::GPS_IFD, gps);
            read_exif(&TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()).gps
        };
        let valid = vec![(33, 1), (51, 1), (3564, 100)];
        assert!(read("N", valid.clone()).is_some());
        assert_eq!(read("N", vec![(0, 0), (0, 0), (0, 0)]), None, "0/0 rationals");
        assert_eq!(read("N", vec![(33, 1), (0, 0), (0, 0)]), None, "0/0 minutes");
        assert_eq!(read(" ", valid.clone()), None, "NUL ref");
        assert_eq!(read("", valid.clone()), None, "empty ref");
        assert_eq!(read("X", valid), None, "invalid ref");
    }

    #[test]
    fn exif_prefix_and_garbage() {
        let mut b = b"Exif\0\0".to_vec();
        b.extend(sample_exif(ByteOrder::Little));
        assert_eq!(read_exif(&b).iso, Some(400));
        assert_eq!(read_exif(b"garbage"), Metadata::default());
        assert!(try_read_exif(b"garbage").is_err());
    }

    #[test]
    fn apex_fallbacks_and_extended_iso() {
        let mut exif = IfdBuilder::new();
        exif.set(t::SHUTTER_SPEED_VALUE, Value::SRational(vec![(8, 1)]));
        exif.set(t::APERTURE_VALUE, Value::Rational(vec![(4, 1)]));
        exif.set(t::ISO_SPEED, Value::Short(vec![65535]));
        exif.set(t::RECOMMENDED_EXPOSURE_INDEX, Value::Long(vec![102400]));
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::DATE_TIME, Value::Ascii("2020:01:02 03:04:05".into()));
        ifd0.set_child(t::EXIF_IFD, exif);
        let m = read_exif(&TiffWriter::default().write(&[ifd0]).unwrap());
        assert_eq!(m.exposure_time, Some(1.0 / 256.0));
        assert_eq!(m.f_number, Some(4.0));
        assert_eq!(m.iso, Some(102400));
        assert_eq!(m.capture_time.unwrap().to_exif(), "2020:01:02 03:04:05");
    }

    #[test]
    fn xmp_in_ifd0_overrides_user_fields() {
        let mut meta = Metadata { rating: Some(5), title: Some("From XMP".into()), ..Default::default() };
        meta.keywords = vec!["a".into()];
        let x = crate::write_xmp(&meta, None);
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::RATING, Value::Short(vec![1]));
        ifd0.set(t::XMP, Value::Byte(x.into_bytes()));
        let m = read_exif(&TiffWriter::default().write(&[ifd0]).unwrap());
        assert_eq!(m.rating, Some(5));
        assert_eq!(m.title.as_deref(), Some("From XMP"));
    }
}

/// An exact `1/N` rational for a sub-second value whose reciprocal is a whole number (shutter speeds such as
/// 1/12800 s, which [`lcc_tiff::writer::rational`]'s decimal denominators cannot represent).
fn reciprocal(v: Option<f64>) -> Option<lcc_tiff::Value> {
    let v = v.filter(|v| v.is_finite() && *v > 0.0 && *v < 1.0)?;
    let inv = 1.0 / v;
    ((inv - inv.round()).abs() < 1e-6 && inv.round() <= u32::MAX as f64).then(|| lcc_tiff::Value::Rational(vec![(1, inv.round() as u32)]))
}

/// Serialise the interchange subset of `meta` as a TIFF-structured Exif block (little-endian, no
/// `Exif\0\0` prefix): IFD0 (make, model, software, artist, copyright, description, orientation,
/// date), the Exif IFD (capture settings, lens) and, when present, the GPS IFD.
///
/// A block that can't be serialised (a text field past what a classic TIFF holds) is an error the caller reports,
/// never an empty block embedded in its place (FX-189).
pub fn write_exif(meta: &Metadata) -> Result<Vec<u8>, TiffError> {
    serialise(exif_ifd0(meta))
}

/// The TIFF stream of an Exif block whose IFD0 is `ifd0` (its Exif and GPS IFDs are its children).
fn serialise(ifd0: lcc_tiff::IfdBuilder) -> Result<Vec<u8>, TiffError> {
    lcc_tiff::TiffWriter::new(lcc_tiff::ByteOrder::Little, false).write(&[ifd0])
}

/// IFD0 of [`write_exif`]'s block, with the Exif IFD and (when `meta` has a position) the GPS IFD as children.
fn exif_ifd0(meta: &Metadata) -> lcc_tiff::IfdBuilder {
    use lcc_tiff::writer::{rational, srational};
    use lcc_tiff::{IfdBuilder, Value};
    let ascii = |s: &Option<String>| s.as_ref().filter(|v| !v.is_empty()).map(|v| Value::Ascii(v.clone()));
    let mut ifd0 = IfdBuilder::new();
    for (tag, v) in [
        (t::MAKE, ascii(&meta.make)),
        (t::MODEL, ascii(&meta.model)),
        (t::SOFTWARE, ascii(&meta.software)),
        (t::ARTIST, ascii(&meta.artist)),
        (t::COPYRIGHT, ascii(&meta.copyright)),
        (t::IMAGE_DESCRIPTION, ascii(&meta.caption)),
        // Exif's date can't say a year or a month alone (an XMP date can)
        (t::DATE_TIME, meta.capture_time.filter(DateTime::is_full).map(|d| Value::Ascii(d.to_exif()))),
        (t::ORIENTATION, meta.orientation.map(|o| Value::Short(vec![o.to_exif()]))),
    ] {
        if let Some(v) = v {
            ifd0.set(tag, v);
        }
    }
    let mut ex = IfdBuilder::new();
    ex.set(t::EXIF_VERSION, Value::Undefined(b"0232".to_vec()));
    let r = |v: Option<f64>| v.filter(|v| v.is_finite() && *v > 0.0).map(|v| Value::Rational(vec![rational(v)]));
    for (tag, v) in [
        (t::DATE_TIME_ORIGINAL, meta.capture_time.filter(DateTime::is_full).map(|d| Value::Ascii(d.to_exif()))),
        (t::EXPOSURE_TIME, reciprocal(meta.exposure_time).or_else(|| r(meta.exposure_time))),
        (t::F_NUMBER, r(meta.f_number)),
        (t::FOCAL_LENGTH, r(meta.focal_length)),
        (t::ISO_SPEED, meta.iso.map(|i| Value::Short(vec![i.min(65_535) as u16]))),
        (t::ISO_SPEED_RATINGS_EXT, meta.iso.filter(|&i| i > 65_534).map(|i| Value::Long(vec![i]))),
        (t::LENS_MAKE, ascii(&meta.lens_make)),
        (t::LENS_MODEL, ascii(&meta.lens_model)),
        (t::EXPOSURE_BIAS, meta.exposure_bias.map(|v| Value::SRational(vec![srational(v)]))),
    ] {
        if let Some(v) = v {
            ex.set(tag, v);
        }
    }
    if let Some(d) = meta.capture_time {
        let offset = d.offset_minutes.map(offset_text);
        let subsec = (d.millis != 0).then(|| format!("{:03}", d.millis));
        for (tag, v) in [(t::OFFSET_TIME, &offset), (t::OFFSET_TIME_ORIGINAL, &offset), (t::SUBSEC_TIME, &subsec), (t::SUBSEC_TIME_ORIGINAL, &subsec)]
        {
            if let Some(v) = v {
                ex.set(tag, Value::Ascii(v.clone()));
            }
        }
    }
    ifd0.set_child(t::EXIF_IFD, ex);
    // A position the reader would refuse (a coordinate that is not a number or is off the globe) is not written at all,
    // rather than as a block of saturated garbage; a non-finite altitude is left out of an otherwise good block.
    if let Some(g) = meta.gps.filter(|g| g.latitude.is_finite() && g.longitude.is_finite() && g.latitude.abs() <= 90.0 && g.longitude.abs() <= 180.0)
    {
        let dms = |v: f64| {
            let v = v.abs();
            let d = v.floor();
            let m = ((v - d) * 60.0).floor();
            let s = (v - d - m / 60.0) * 3600.0;
            Value::Rational(vec![(d as u32, 1), (m as u32, 1), ((s * 1000.0).round() as u32, 1000)])
        };
        let mut gps = IfdBuilder::new();
        gps.set(t::GPS_VERSION_ID, Value::Byte(vec![2, 3, 0, 0]));
        gps.set(t::GPS_LATITUDE_REF, Value::Ascii(if g.latitude < 0.0 { "S" } else { "N" }.into()));
        gps.set(t::GPS_LATITUDE, dms(g.latitude));
        gps.set(t::GPS_LONGITUDE_REF, Value::Ascii(if g.longitude < 0.0 { "W" } else { "E" }.into()));
        gps.set(t::GPS_LONGITUDE, dms(g.longitude));
        if let Some(a) = g.altitude.filter(|a| a.is_finite()) {
            gps.set(t::GPS_ALTITUDE_REF, Value::Byte(vec![u8::from(a < 0.0)]));
            gps.set(t::GPS_ALTITUDE, Value::Rational(vec![rational(a.abs())]));
        }
        ifd0.set_child(t::GPS_IFD, gps);
    }
    ifd0
}

/// The Exif `OffsetTime` text (`+HH:MM`) of a UTC offset in minutes. The magnitude is taken as unsigned, so `i16::MIN`
/// has one (an out-of-range `-546:08` that the reader refuses) instead of overflowing.
fn offset_text(o: i16) -> String {
    let sign = if o < 0 { '-' } else { '+' };
    let m = o.unsigned_abs();
    format!("{sign}{:02}:{:02}", m / 60, m % 60)
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod write_tests {
    use super::*;

    /// A block the writer can't serialise is an error the caller sees, never an empty block in its place (FX-189). An IFD
    /// chain nested past the writer's depth limit stands in for a field too large for a classic TIFF.
    #[test]
    fn a_block_that_cannot_be_serialised_is_an_error_not_an_empty_block() {
        let leaf = || {
            let mut b = lcc_tiff::IfdBuilder::new();
            b.set(t::MAKE, lcc_tiff::Value::Ascii("x".into()));
            b
        };
        let mut deep = leaf();
        for _ in 0..20 {
            let mut parent = leaf();
            parent.set_child(t::EXIF_IFD, deep);
            deep = parent;
        }
        assert!(serialise(deep).is_err(), "an unwritable block came back as Ok");
        // an ordinary block serialises and reads back
        let m = Metadata { copyright: Some("C".into()), ..Default::default() };
        let ok = write_exif(&m).unwrap();
        assert_eq!(read_exif(&ok).copyright.as_deref(), Some("C"));
    }

    /// `i16::MIN` has no positive counterpart: its offset text must not overflow (it panicked in debug builds, wrapped in
    /// release). The text of every other value is pinned too, and a capture time carrying one writes without a panic.
    #[test]
    fn offset_text_survives_the_extreme_offsets() {
        for (o, want) in
            [(0i16, "+00:00"), (1, "+00:01"), (-1, "-00:01"), (90, "+01:30"), (-210, "-03:30"), (i16::MAX, "+546:07"), (i16::MIN, "-546:08")]
        {
            assert_eq!(offset_text(o), want, "{o}");
        }
        for o in [i16::MIN, -1, 0, 1, i16::MAX] {
            let mut d = DateTime::parse_iso("2026-09-20T05:40:00").unwrap();
            d.offset_minutes = Some(o);
            let m = Metadata { capture_time: Some(d), ..Default::default() };
            assert!(write_exif(&m).is_ok(), "{o}");
        }
    }

    /// A position the reader refuses (not a number, or off the globe) is not written: no GPS block at all, never a block of
    /// saturated garbage. The edges of the globe are kept; one step past them is dropped; a non-finite altitude loses
    /// only the altitude.
    #[test]
    fn gps_that_is_not_a_position_is_not_written() {
        let gps = |latitude: f64, longitude: f64, altitude: Option<f64>| Metadata {
            gps: Some(Gps { latitude, longitude, altitude }),
            ..Default::default()
        };
        let back = |m: &Metadata| read_exif(&write_exif(m).unwrap()).gps;
        for (lat, lon) in [(90.0, 180.0), (-90.0, -180.0), (0.0, 0.0), (-0.0, 0.0)] {
            let g = back(&gps(lat, lon, None)).unwrap_or_else(|| panic!("{lat}, {lon} is a position"));
            assert!((g.latitude - lat).abs() < 1e-6 && (g.longitude - lon).abs() < 1e-6, "{lat}, {lon} -> {g:?}");
        }
        for (lat, lon) in [
            (f64::NAN, 0.0),
            (0.0, f64::NAN),
            (f64::INFINITY, 0.0),
            (0.0, f64::NEG_INFINITY),
            (90.000_001, 0.0),
            (-90.000_001, 0.0),
            (0.0, 180.000_001),
            (0.0, -180.000_001),
            (1e300, 1e300),
            (f64::MAX, f64::MIN),
        ] {
            assert_eq!(back(&gps(lat, lon, Some(10.0))), None, "{lat}, {lon}");
        }
        for alt in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let g = back(&gps(10.0, 20.0, Some(alt))).unwrap();
            assert_eq!(g.altitude, None, "{alt}");
        }
        assert_eq!(back(&gps(10.0, 20.0, Some(-12.5))).unwrap().altitude, Some(-12.5));
        assert!(back(&gps(10.0, 20.0, Some(f64::MAX))).is_some());
    }

    #[test]
    fn capture_time_offset_and_subsec_round_trip() {
        for iso in ["2026-09-20T05:40:00.250+02:00", "2026-09-20T05:40:00.005-03:30", "2026-09-20T05:40:00"] {
            let m = Metadata { capture_time: DateTime::parse_iso(iso), ..Default::default() };
            assert_eq!(read_exif(&write_exif(&m).unwrap()).capture_time, m.capture_time, "{iso}");
        }
    }

    #[test]
    fn exif_round_trips() {
        let m = Metadata {
            make: Some("Synthetic".into()),
            model: Some("X2".into()),
            copyright: Some("© 2026 A. Person".into()),
            artist: Some("A. Person".into()),
            capture_time: DateTime::parse_iso("2026-09-20T05:40:00"),
            exposure_time: Some(1.0 / 250.0),
            f_number: Some(2.8),
            iso: Some(400),
            focal_length: Some(35.0),
            lens_model: Some("35mm F2".into()),
            gps: Some(Gps { latitude: 43.7904, longitude: -110.6818, altitude: Some(2000.0) }),
            ..Default::default()
        };
        let back = read_exif(&write_exif(&m).unwrap());
        assert_eq!(back.make, m.make);
        assert_eq!(back.model, m.model);
        assert_eq!(back.copyright, m.copyright);
        assert_eq!(back.artist, m.artist);
        assert_eq!(back.capture_time.map(|d| d.to_exif()), m.capture_time.map(|d| d.to_exif()));
        assert_eq!(back.iso, Some(400));
        assert!((back.f_number.unwrap() - 2.8).abs() < 1e-6);
        assert!((back.exposure_time.unwrap() - 0.004).abs() < 1e-9);
        assert_eq!(back.lens_model, m.lens_model);
        let g = back.gps.unwrap();
        assert!((g.latitude - 43.7904).abs() < 1e-5 && (g.longitude + 110.6818).abs() < 1e-5, "{g:?}");
    }

    #[test]
    fn iso_above_65534_round_trips() {
        for iso in [65_534, 65_535, 102_400, 409_600] {
            let back = read_exif(&write_exif(&Metadata { iso: Some(iso), ..Default::default() }).unwrap());
            assert_eq!(back.iso, Some(iso));
        }
    }

    #[test]
    fn fast_shutter_speeds_round_trip_exactly() {
        for den in [8000.0, 12_800.0, 16_000.0, 32_000.0] {
            let back = read_exif(&write_exif(&Metadata { exposure_time: Some(1.0 / den), ..Default::default() }).unwrap());
            let got = back.exposure_time.unwrap();
            assert!((1.0 / got - den).abs() < 0.5, "1/{den} s came back as 1/{}", 1.0 / got);
        }
    }

    #[test]
    fn written_shutter_speeds_show_as_the_same_text() {
        // #1619: the exact time is what export writes, and it reads back as the text shown
        for (t, want) in [(1.0 / 3.0, "1/3"), (1.0 / 250.0, "1/250"), (1.0 / 12_800.0, "1/12800"), (0.3, "0.3"), (1.0 / 2.8, "0.3571")] {
            let back = read_exif(&write_exif(&Metadata { exposure_time: Some(t), ..Default::default() }).unwrap());
            let got = back.exposure_time.unwrap();
            assert_eq!(crate::format_exposure_time(got).as_deref(), Some(want), "{t} came back as {got}");
        }
    }
}
