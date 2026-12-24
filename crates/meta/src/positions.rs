//! Every position a file states, for the check that a file copied byte for byte holds none inside a private place.
//! [`crate::extract`] projects one position out of one packet; a copy of the file carries all of them.

use crate::xmp::{XmpData, XmpValue};
use crate::{
    Gps, XMP_GPS_ALTITUDE, XMP_GPS_DEST_LATITUDE, XMP_GPS_DEST_LONGITUDE, container, exif_has_gps_coordinates, fits, heif, is_gps_property,
    jpeg_segments_with_all_xmp, parse_xmp, try_read_exif,
};

/// A position may be in the file that can't be read as coordinates, so it can't be shown to be elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnverifiablePosition {
    /// The file's container, or one of its metadata blocks, can't be read in full.
    Unreadable,
    /// GPS coordinates or an area name are stated in a form that gives no position.
    Coordinates,
}

impl std::fmt::Display for UnverifiablePosition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable => f.write_str("part of its metadata can't be read"),
            Self::Coordinates => f.write_str("it states GPS data that can't be read as a position"),
        }
    }
}

impl std::error::Error for UnverifiablePosition {}

/// The positions `bytes` states anywhere they are read from: every Exif block (a JPEG, PNG or WebP that holds a second
/// one too), every XMP packet (each ordinary JPEG packet and the extended one; their IPTC Extension location structures
/// too), and for HEIF and AVIF every Exif and XMP item, whichever image it describes. A destination
/// (`GPSDestLatitude` / `GPSDestLongitude`) is a position of its own, in Exif and in XMP; a bearing or distance is none.
///
/// An error when a position may be there that can't be read: coordinates that don't read as a position, a broken or
/// cut-short metadata block, and a file whose container this code can't read (a raw that doesn't parse, a Fujifilm RAF
/// or Minolta MRW whose embedded block isn't where it says, a FITS file whose header can't be read or whose site cards
/// give no position, a type it doesn't know). It answers no positions only for
/// a file that is empty or of a type that cannot carry Exif or XMP at all (a GIF, a bitmap), or that states none.
pub fn stated_positions(bytes: &[u8]) -> Result<Vec<Gps>, UnverifiablePosition> {
    let mut out = Vec::new();
    if fits::is_fits(bytes) {
        // (a FITS header states the observing site in its cards; one it can't read, or a site it can't make a
        // position of, is a file that can't be vouched for)
        let site = fits::observing_site(bytes).ok_or(UnverifiablePosition::Unreadable)?;
        if site.unreadable {
            return Err(UnverifiablePosition::Coordinates);
        }
        return Ok(site.positions);
    }
    if let Some(items) = heif::metadata_items(bytes) {
        for item in items.ok_or(UnverifiablePosition::Unreadable)? {
            match item {
                heif::Item::Exif(tiff) => exif(&tiff, &mut out)?,
                heif::Item::Xmp(packet) => xmp(&packet, &mut out)?,
            }
        }
        return Ok(out);
    }
    let (embedded, packets) = if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg_segments_with_all_xmp(bytes)
    } else {
        let embedded = container::try_positions_embedded(bytes).map_err(|_| UnverifiablePosition::Unreadable)?;
        let packets = embedded.xmp.iter().cloned().collect();
        (embedded, packets)
    };
    // (a chunk stream cut short, or an extended packet the main one names that didn't come together)
    let extended_missing = embedded.xmp_extended.is_none() && packets.iter().any(|p| container::extended_guid(p).is_some());
    if embedded.chunk_walk_incomplete || extended_missing {
        return Err(UnverifiablePosition::Unreadable);
    }
    for block in embedded.exif.iter().chain(&embedded.exif_extra) {
        exif(block, &mut out)?;
    }
    for packet in packets.iter().chain(&embedded.xmp_extended) {
        xmp(packet, &mut out)?;
    }
    Ok(out)
}

fn exif(block: &[u8], out: &mut Vec<Gps>) -> Result<(), UnverifiablePosition> {
    match try_read_exif(block).map_err(|_| UnverifiablePosition::Unreadable)?.gps {
        Some(g) => out.push(g),
        None if exif_has_gps_coordinates(block) => return Err(UnverifiablePosition::Coordinates),
        None => {}
    }
    destination(crate::exif::gps_destination(block), out)
}

/// The rule for a destination, in Exif and in XMP: one stated beside the photo's position (or without it) is a second
/// place, checked as a position like the first; one stated that doesn't read as a position can't be shown to be elsewhere.
/// (`stated` is as [`crate::exif::gps_destination`] gives it.)
fn destination(stated: Option<Option<Gps>>, out: &mut Vec<Gps>) -> Result<(), UnverifiablePosition> {
    match stated {
        None => {}
        Some(Some(g)) => out.push(g),
        Some(None) => return Err(UnverifiablePosition::Coordinates),
    }
    Ok(())
}

/// The base of a flattened XMP key (`exif:GPSLatitude/...` is `exif:GPSLatitude`).
fn base(key: &str) -> &str {
    key.split('/').next().unwrap_or(key)
}

/// The GPS properties that say where something is: [`GPS_XMP_PROPERTIES`] but the altitude (it, like a map datum, is no
/// place by itself). Derived, so a property added to that list is one the check refuses when it can't read it.
fn is_where(key: &str) -> bool {
    is_gps_property(key) && base(key) != XMP_GPS_ALTITUDE
}

/// The coordinates of a destination.
fn is_destination(key: &str) -> bool {
    matches!(base(key), XMP_GPS_DEST_LATITUDE | XMP_GPS_DEST_LONGITUDE)
}

/// Where the photo itself is: what [`is_where`] says but a destination.
fn is_own_where(key: &str) -> bool {
    is_where(key) && !is_destination(key)
}

fn xmp(packet: &str, out: &mut Vec<Gps>) -> Result<(), UnverifiablePosition> {
    let data: XmpData = parse_xmp(packet).map_err(|_| UnverifiablePosition::Unreadable)?;
    if data.properties_truncated {
        return Err(UnverifiablePosition::Unreadable);
    }
    match data.metadata.gps {
        Some(g) => out.push(g),
        None if data.states(is_own_where) => return Err(UnverifiablePosition::Coordinates),
        None => {}
    }
    let first = |key: &str| data.properties.get(key).and_then(|v| v.first()).map(String::as_str);
    let stated = data.states(is_destination).then(|| crate::xmp::gps_of(first(XMP_GPS_DEST_LATITUDE), first(XMP_GPS_DEST_LONGITUDE)));
    destination(stated, out)?;
    for name in ["Iptc4xmpExt:LocationCreated", "Iptc4xmpExt:LocationShown"] {
        if let Some(value) = data.values.get(name) {
            structures(value, out)?;
        }
    }
    Ok(())
}

/// The positions of the location structures in `value` (`exif:GPSLatitude` / `exif:GPSLongitude` fields).
/// (The parser bounds the nesting.)
fn structures(value: &XmpValue, out: &mut Vec<Gps>) -> Result<(), UnverifiablePosition> {
    match value {
        XmpValue::Text(_) => {}
        XmpValue::Array(items) => {
            for item in items {
                structures(item, out)?;
            }
        }
        XmpValue::Struct(fields) => {
            let of = |name: &str| value.field(name).and_then(XmpValue::text).filter(|t| !t.is_empty());
            match (of("exif:GPSLatitude"), of("exif:GPSLongitude")) {
                (None, None) => {}
                (latitude, longitude) => {
                    out.push(crate::xmp::gps_of(latitude, longitude).ok_or(UnverifiablePosition::Coordinates)?);
                }
            }
            for field in fields.values() {
                structures(field, out)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(out: &mut Vec<u8>, payload: &[u8]) {
        out.extend([0xff, 0xe1]);
        out.extend(((payload.len() + 2) as u16).to_be_bytes());
        out.extend(payload);
    }

    /// A JPEG whose main packet names an extended one, and (with `extended`) that packet in one chunk.
    fn jpeg(extended: Option<&str>) -> Vec<u8> {
        let guid = [b'A'; 32];
        let mut main = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        main.extend(br#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:xmpNote="http://ns.adobe.com/xmp/note/" xmpNote:HasExtendedXMP="AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"/></rdf:RDF></x:xmpmeta>"#);
        let mut out = vec![0xff, 0xd8];
        segment(&mut out, &main);
        if let Some(extended) = extended {
            let mut payload = b"http://ns.adobe.com/xmp/extension/\0".to_vec();
            payload.extend(guid);
            payload.extend((extended.len() as u32).to_be_bytes());
            payload.extend(0u32.to_be_bytes());
            payload.extend(extended.as_bytes());
            segment(&mut out, &payload);
        }
        out.extend([0xff, 0xd9]);
        out
    }

    #[test]
    fn an_extended_packets_position_counts() {
        let position = Gps { latitude: 48.5, longitude: 2.25, altitude: None };
        let packet = crate::write_xmp(&crate::Metadata { gps: Some(position), ..Default::default() }, None);
        assert_eq!(stated_positions(&jpeg(Some(&packet))), Ok(vec![position]));
        assert_eq!(stated_positions(&jpeg(Some("<x:xmpmeta"))), Err(UnverifiablePosition::Unreadable));
        assert_eq!(stated_positions(&jpeg(None)), Err(UnverifiablePosition::Unreadable), "named but not there");
    }

    #[test]
    fn a_file_with_no_position_states_none_and_a_broken_psd_cannot_be_told() {
        assert_eq!(stated_positions(&[0xff, 0xd8, 0xff, 0xd9]), Ok(Vec::new()));
        assert_eq!(stated_positions(b""), Ok(Vec::new()));
        assert_eq!(stated_positions(b"8BPS"), Err(UnverifiablePosition::Unreadable));
    }

    use lcc_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value, tags as t};

    fn at(latitude: f64, longitude: f64) -> Gps {
        Gps { latitude, longitude, altitude: None }
    }

    fn degrees(d: u32) -> Value {
        Value::Rational(vec![(d, 1), (0, 1), (0, 1)])
    }

    /// The GPS tags of a photo at (`lat`, `lon`) degrees north and east.
    fn own(lat: u32, lon: u32) -> Vec<(u16, Value)> {
        vec![
            (t::GPS_LATITUDE_REF, Value::Ascii("N".into())),
            (t::GPS_LATITUDE, degrees(lat)),
            (t::GPS_LONGITUDE_REF, Value::Ascii("E".into())),
            (t::GPS_LONGITUDE, degrees(lon)),
        ]
    }

    /// The GPS tags of a destination at (`lat`, `lon`) degrees north and east.
    fn destination_tags(lat: u32, lon: u32) -> Vec<(u16, Value)> {
        vec![
            (t::GPS_DEST_LATITUDE_REF, Value::Ascii("N".into())),
            (t::GPS_DEST_LATITUDE, degrees(lat)),
            (t::GPS_DEST_LONGITUDE_REF, Value::Ascii("E".into())),
            (t::GPS_DEST_LONGITUDE, degrees(lon)),
        ]
    }

    /// An Exif TIFF block whose GPS IFD holds `entries`.
    fn exif_with_gps(entries: &[(u16, Value)]) -> Vec<u8> {
        let mut gps = IfdBuilder::new();
        for (tag, value) in entries {
            gps.set(*tag, value.clone());
        }
        let mut ifd0 = IfdBuilder::new();
        ifd0.set(t::MAKE, Value::Ascii("Maker".into()));
        ifd0.set_child(t::GPS_IFD, gps);
        TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
    }

    /// A Canon `CMT4` box's TIFF: the GPS tags are its own first directory.
    fn gps_tiff(entries: &[(u16, Value)]) -> Vec<u8> {
        let mut ifd0 = IfdBuilder::new();
        for (tag, value) in entries {
            ifd0.set(*tag, value.clone());
        }
        TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
    }

    fn jpeg_with_exif(blocks: &[&[u8]]) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        for block in blocks {
            let mut payload = b"Exif\0\0".to_vec();
            payload.extend(*block);
            segment(&mut out, &payload);
        }
        out.extend([0xff, 0xd9]);
        out
    }

    fn png_with_exif(blocks: &[&[u8]]) -> Vec<u8> {
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8; 4], data: &[u8]| {
            out.extend((data.len() as u32).to_be_bytes());
            out.extend(kind);
            out.extend(data);
            out.extend([0u8; 4]);
        };
        for block in blocks {
            chunk(b"eXIf", block);
        }
        chunk(b"IEND", &[]);
        out
    }

    fn webp_with_exif(blocks: &[&[u8]]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        for block in blocks {
            body.extend(b"EXIF");
            body.extend((block.len() as u32).to_le_bytes());
            body.extend(*block);
            if block.len() % 2 == 1 {
                body.push(0);
            }
        }
        let mut out = b"RIFF".to_vec();
        out.extend((body.len() as u32).to_le_bytes());
        out.extend(body);
        out
    }

    /// A Fujifilm RAF whose embedded JPEG is `jpeg`, placed where the header says (`at`, `len`).
    fn raf(jpeg: &[u8], at: u32, len: u32) -> Vec<u8> {
        let mut out = b"FUJIFILMCCD-RAW".to_vec();
        out.resize(84, 0);
        out.extend(at.to_be_bytes());
        out.extend(len.to_be_bytes());
        out.extend(jpeg);
        out
    }

    /// A Minolta MRW with the blocks `blocks` ((name, data) pairs).
    fn mrw(blocks: &[(&[u8; 3], &[u8])]) -> Vec<u8> {
        let mut body = Vec::new();
        for (name, data) in blocks {
            body.push(0);
            body.extend(*name);
            body.extend((data.len() as u32).to_be_bytes());
            body.extend(*data);
        }
        let mut out = b"\0MRM".to_vec();
        out.extend((body.len() as u32).to_be_bytes());
        out.extend(body);
        out.extend([0u8; 16]); // (the image data)
        out
    }

    fn bx(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend(kind);
        v.extend(body);
        v
    }

    /// A Canon CR3 whose metadata boxes are `cmt` ((box name, TIFF) pairs).
    fn cr3(cmt: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut uuid = [0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48].to_vec();
        for (name, tiff) in cmt {
            uuid.extend(bx(name, tiff));
        }
        let mut out = bx(b"ftyp", b"crx    crx isom");
        out.extend(bx(b"moov", &bx(b"uuid", &uuid)));
        out
    }

    fn xmp_packet(attributes: &str) -> String {
        format!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:exif="http://ns.adobe.com/exif/1.0/" {attributes}/></rdf:RDF></x:xmpmeta>"#
        )
    }

    fn jpeg_with_xmp(packet: &str) -> Vec<u8> {
        let mut payload = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
        payload.extend(packet.as_bytes());
        let mut out = vec![0xff, 0xd8];
        segment(&mut out, &payload);
        out.extend([0xff, 0xd9]);
        out
    }

    /// A FITS file whose one-pixel picture is described by `cards` (80-column cards, each padded here).
    fn fits(cards: &[&str]) -> Vec<u8> {
        let mut out = Vec::new();
        for c in [
            "SIMPLE  =                    T",
            "BITPIX  =                    8",
            "NAXIS   =                    2",
            "NAXIS1  =                    1",
            "NAXIS2  =                    1",
        ]
        .iter()
        .chain(cards)
        .chain(&["END"])
        {
            out.extend(c.bytes());
            // (80 bytes, not characters: a comment may hold a degree sign)
            out.extend(std::iter::repeat_n(b' ', 80 - c.len()));
        }
        out.resize(2880, b' ');
        out.extend([0u8; 2880]);
        out
    }

    /// Every container this file reads, each holding the position `at(10, 20)`.
    fn files_holding_a_position() -> Vec<(&'static str, Vec<u8>)> {
        let exif = exif_with_gps(&own(10, 20));
        let jpeg = jpeg_with_exif(&[&exif]);
        vec![
            ("a bare Exif block (a TIFF-based raw)", exif.clone()),
            ("a JPEG", jpeg.clone()),
            ("a PNG", png_with_exif(&[&exif])),
            ("a WebP", webp_with_exif(&[&exif])),
            ("a Fujifilm RAF", raf(&jpeg, 92, jpeg.len() as u32)),
            ("a Minolta MRW", mrw(&[(b"TTW", &exif)])),
            ("a Canon CR3", cr3(&[(b"CMT1", &exif_with_gps(&[])), (b"CMT4", &gps_tiff(&own(10, 20)))])),
            ("a FITS file", fits(&["SITELAT =                 10.0", "SITELONG=                 20.0"])),
        ]
    }

    /// D039, I013: a FITS header states where the telescope stands; the check reads it, and a header it can't read, or a
    /// site it can't make a position of, is an error, not "none".
    /// Export's Remove Location asks `embeds_location`: a FITS file with a site, with an unreadable site card or with a
    /// header that can't be read counts as one (as `stated_positions` fails closed for them); one with no site card does not.
    #[test]
    fn a_fits_file_embeds_a_location_when_its_site_is_stated_or_cannot_be_ruled_out() {
        let site = fits(&["SITELAT =                 10.0", "SITELONG=                 20.0"]);
        assert!(crate::embeds_location(&site), "a stated site");
        let unreadable = fits(&["SITELAT =              'north'"]);
        assert!(crate::embeds_location(&unreadable), "a site card that gives no position");
        assert!(!crate::embeds_location(&fits(&["OBJECT  = 'M31'"])), "no site card");
        let mut cut = b"SIMPLE  =                    T".to_vec();
        cut.resize(80, b' ');
        assert!(crate::fits::is_fits(&cut));
        assert!(crate::embeds_location(&cut), "a header with no END can't be vouched for");
    }

    #[test]
    fn a_fits_files_site_is_a_stated_position() {
        let site = |cards: &[&str]| stated_positions(&fits(cards));
        assert_eq!(site(&[]), Ok(Vec::new()), "a header that states no site");
        assert_eq!(site(&["SITEELEV=                 55.0"]), Ok(Vec::new()), "a height is no place");
        assert_eq!(site(&["SITELAT =                 10.0", "SITELONG=                 20.0"]), Ok(vec![at(10.0, 20.0)]));
        // the degree sign in a comment does not hide it (the card is UTF-8, not ASCII)
        assert_eq!(site(&["SITELAT =                 10.0 / latitude \u{b0}N", "SITELONG=                 20.0"]), Ok(vec![at(10.0, 20.0)]));
        assert_eq!(
            site(&["OBSGEO-B=                 10.0", "OBSGEO-L=                 20.0", "OBSGEO-H=                100.0"]),
            Ok(vec![Gps { latitude: 10.0, longitude: 20.0, altitude: Some(100.0) }])
        );
        assert_eq!(site(&["SITELAT = '+10 00 00'", "SITELONG= '+020 00 00'"]), Ok(vec![at(10.0, 20.0)]));
        let coordinates = Err(UnverifiablePosition::Coordinates);
        assert_eq!(site(&["SITELAT =                 10.0"]), coordinates, "a latitude without a longitude");
        assert_eq!(site(&["SITELAT = 'unknown'", "SITELONG=                 20.0"]), coordinates);
        assert_eq!(site(&["SITELAT =                 95.0", "SITELONG=                 20.0"]), coordinates, "off the globe");
        assert_eq!(site(&["HIERARCH ESO TEL GEOLON = 20.0"]), coordinates, "a name this code does not read");
        // a header cut short, or a file with no end to its header, cannot be vouched for
        let whole = fits(&["SITELAT =                 10.0", "SITELONG=                 20.0"]);
        assert_eq!(stated_positions(&whole[..2000]), Err(UnverifiablePosition::Unreadable));
        assert_eq!(stated_positions(b"SIMPLE  =                    T"), Err(UnverifiablePosition::Unreadable));
        assert_eq!(stated_positions(&fits(&["SIMPLE  =                    F"])).map(|p| p.len()), Ok(0), "(the first SIMPLE card is the one read)");
        assert_eq!(
            stated_positions(&[&b"SIMPLE  =                    F"[..], &whole[30..]].concat()),
            Err(UnverifiablePosition::Unreadable),
            "a file that does not follow the standard"
        );
    }

    /// B07: a file that could hold a position this code can't read is an error, not an empty answer: one of each container
    /// class it reads, broken in the way that class can break.
    #[test]
    fn a_container_that_cannot_be_read_is_an_error_and_only_a_type_without_exif_states_none() {
        let exif = exif_with_gps(&own(10, 20));
        let jpeg = jpeg_with_exif(&[&exif]);
        for (what, file) in files_holding_a_position() {
            assert_eq!(stated_positions(&file), Ok(vec![at(10.0, 20.0)]), "{what}");
        }
        let unreadable = Err(UnverifiablePosition::Unreadable);
        // TIFF-based raw (and its look-alikes): the header and nothing after it, or noise after the magic
        assert_eq!(stated_positions(&exif[..8]), unreadable, "a TIFF header with no directory");
        assert_eq!(stated_positions(b"II*\0\xff\xff\xff\x7f"), unreadable, "a TIFF whose directory is out of the file");
        assert_eq!(stated_positions(b"IIRO\x08\0\0\0\0\0"), unreadable, "a raw that is not a TIFF stream");
        // Fujifilm RAF: the embedded JPEG is out of the file, absent, or not a JPEG
        assert_eq!(stated_positions(&raf(&jpeg, 0xffff_0000, 10)), unreadable, "a range outside the file");
        assert_eq!(stated_positions(&raf(&jpeg, 0, 0)), unreadable, "no embedded JPEG");
        assert_eq!(stated_positions(&raf(b"not a jpeg", 92, 10)), unreadable, "an embedded block that is not a JPEG");
        assert_eq!(stated_positions(&raf(&jpeg_with_exif(&[]), 92, 4)), Ok(Vec::new()), "a readable JPEG that states none");
        // Minolta MRW: no TTW, or a TTW that is not a TIFF
        assert_eq!(stated_positions(&mrw(&[(b"PRD", b"x")])), unreadable, "no TTW block");
        assert_eq!(stated_positions(&mrw(&[(b"TTW", b"not a tiff")])), unreadable, "a TTW that is not a TIFF");
        // Canon CR3: Exif blocks that don't read (all of them, or the GPS one alone)
        let none = exif_with_gps(&[]);
        assert_eq!(stated_positions(&cr3(&[(b"CMT1", &none), (b"CMT4", &gps_tiff(&own(10, 20)))])), Ok(vec![at(10.0, 20.0)]));
        assert_eq!(stated_positions(&cr3(&[(b"CMT1", &none), (b"CMT4", b"damaged")])), unreadable, "a damaged GPS block");
        assert_eq!(stated_positions(&cr3(&[(b"CMT1", b"damaged")])), unreadable, "a damaged first block");
        assert_eq!(stated_positions(&cr3(&[(b"CMT4", &gps_tiff(&own(10, 20)))])), unreadable, "a GPS block with no first one");
        assert_eq!(stated_positions(&cr3(&[])), Ok(Vec::new()), "no Canon metadata box, nothing to read");
        // a type it doesn't know can carry Exif (a Sigma X3F, a Canon CRW, a PDF)
        for unknown in [&b"FOVb\x03\0\x02\0 a Sigma raw"[..], b"II\x1a\0\0\0HEAPCCDR", b"%PDF-1.7\n", b"plain text, no image", b"\0"] {
            assert_eq!(stated_positions(unknown), unreadable, "{:?}", String::from_utf8_lossy(unknown));
        }
        // only a file with nothing in it, or a type with no place for Exif or XMP, states no position
        let mut bitmap = b"BM\x1e\0\0\0\0\0\0\0".to_vec();
        bitmap.resize(30, 0);
        for (what, file) in [
            ("an empty file", Vec::new()),
            ("a GIF", b"GIF89a\x01\0\x01\0\0\0\0;".to_vec()),
            ("an older GIF", b"GIF87a\x01\0\x01\0\0\0\0;".to_vec()),
            ("a bitmap", bitmap),
            ("a QOI picture", b"qoif\0\0\0\x01\0\0\0\x01\x03\0".to_vec()),
            ("a portable pixmap", b"P6\n1 1\n255\n\0\0\0".to_vec()),
        ] {
            assert_eq!(stated_positions(&file), Ok(Vec::new()), "{what}");
        }
        assert_eq!(stated_positions(b"BM\x1e\0\0\0\x01\x02\x03\x04"), unreadable, "'BM' with a header that is not a bitmap's");
        assert_eq!(stated_positions(b"P7x"), unreadable, "a P that is not a Netpbm header");
        // the other readers of the sniffer keep their best effort: nothing from these, not an error
        assert_eq!(crate::embedded(&raf(&jpeg, 0xffff_0000, 10)), crate::Embedded::default());
        assert_eq!(crate::embedded(&mrw(&[(b"PRD", b"x")])), crate::Embedded::default());
        assert_eq!(crate::embedded(b"plain text, no image"), crate::Embedded::default());
    }

    /// No file cut off anywhere, or with any one byte inverted, panics the check; noise is no file with no position.
    #[test]
    fn a_hostile_file_never_panics_the_check() {
        for (_, file) in files_holding_a_position() {
            for cut in 0..file.len() {
                let _ = stated_positions(&file[..cut]);
            }
            let mut flipped = file.clone();
            for at in 0..flipped.len() {
                let byte = flipped[at];
                flipped[at] = !byte;
                let _ = stated_positions(&flipped);
                flipped[at] = byte;
            }
        }
        for noise in [vec![0xffu8; 300], vec![0u8; 300], (0..=255u8).collect::<Vec<_>>()] {
            assert_eq!(stated_positions(&noise), Err(UnverifiablePosition::Unreadable));
        }
        // (a file cut where its position is gone does not say it has none)
        let exif = exif_with_gps(&own(10, 20));
        let png = png_with_exif(&[&exif]);
        assert_eq!(stated_positions(&png[..png.len() - 12]), Err(UnverifiablePosition::Unreadable));
    }

    /// B06: every Exif block the file holds is read; the standards allow one, a file made by hand holds two.
    #[test]
    fn a_second_exif_block_states_its_position_too() {
        let (inside, elsewhere) = (exif_with_gps(&own(10, 20)), exif_with_gps(&own(40, 50)));
        let sorted = |file: &[u8]| {
            let mut found = stated_positions(file).unwrap();
            found.sort_by(|a, b| a.latitude.total_cmp(&b.latitude));
            found
        };
        let both = vec![at(10.0, 20.0), at(40.0, 50.0)];
        for (order, blocks) in [("first", [&inside[..], &elsewhere[..]]), ("second", [&elsewhere[..], &inside[..]])] {
            assert_eq!(sorted(&jpeg_with_exif(&blocks)), both, "a JPEG with the private place {order}");
            assert_eq!(sorted(&png_with_exif(&blocks)), both, "a PNG with the private place {order}");
            assert_eq!(sorted(&webp_with_exif(&blocks)), both, "a WebP with the private place {order}");
        }
        // three blocks, the middle one the only one with a position
        let none = exif_with_gps(&[]);
        assert_eq!(sorted(&jpeg_with_exif(&[&none, &inside, &none])), vec![at(10.0, 20.0)]);
        assert_eq!(sorted(&png_with_exif(&[&none, &inside, &none])), vec![at(10.0, 20.0)]);
        assert_eq!(sorted(&webp_with_exif(&[&none, &inside, &none])), vec![at(10.0, 20.0)]);
        // a second block that can't be read is a file that can't be vouched for, not a file with one block
        assert_eq!(stated_positions(&jpeg_with_exif(&[&inside, b"not a tiff"])), Err(UnverifiablePosition::Unreadable));
        assert_eq!(stated_positions(&png_with_exif(&[b"not a tiff", &inside])), Err(UnverifiablePosition::Unreadable));
    }

    /// A09: one rule for a destination, in Exif and in XMP.
    #[test]
    fn a_destination_is_a_position_in_exif_and_in_xmp_and_a_bearing_is_none() {
        let unreadable = || Err(UnverifiablePosition::Coordinates);
        let xmp_own = r#"exif:GPSLatitude="10,0N" exif:GPSLongitude="20,0E""#;
        let xmp_dest = r#"exif:GPSDestLatitude="30,0N" exif:GPSDestLongitude="40,0E""#;
        let cat = |a: Vec<(u16, Value)>, b: Vec<(u16, Value)>| [a, b].concat();
        let bearing = || {
            vec![
                (23, Value::Ascii("T".into())),
                (24, Value::Rational(vec![(90, 1)])),
                (25, Value::Ascii("K".into())),
                (26, Value::Rational(vec![(5, 1)])),
            ]
        };
        let cases: Vec<(&str, Vec<(u16, Value)>, String, Result<Vec<Gps>, UnverifiablePosition>)> = vec![
            ("a position alone", own(10, 20), xmp_own.into(), Ok(vec![at(10.0, 20.0)])),
            (
                "a position and a destination",
                cat(own(10, 20), destination_tags(30, 40)),
                format!("{xmp_own} {xmp_dest}"),
                Ok(vec![at(10.0, 20.0), at(30.0, 40.0)]),
            ),
            (
                "a position, a bearing and a distance",
                cat(own(10, 20), bearing()),
                format!(r#"{xmp_own} exif:GPSDestBearing="90/1" exif:GPSDestBearingRef="T" exif:GPSDestDistance="5/1" exif:GPSDestDistanceRef="K""#),
                Ok(vec![at(10.0, 20.0)]),
            ),
            ("a destination alone", destination_tags(30, 40), xmp_dest.into(), Ok(vec![at(30.0, 40.0)])),
            (
                "a destination latitude without its longitude",
                cat(own(10, 20), destination_tags(30, 40)[..2].to_vec()),
                format!(r#"{xmp_own} exif:GPSDestLatitude="30,0N""#),
                unreadable(),
            ),
            (
                "a destination off the globe",
                cat(own(10, 20), destination_tags(95, 40)),
                format!(r#"{xmp_own} exif:GPSDestLatitude="95,0N" exif:GPSDestLongitude="40,0E""#),
                unreadable(),
            ),
            (
                "a destination that is no number",
                cat(own(10, 20), vec![(t::GPS_DEST_LATITUDE, Value::Ascii("x".into())), (t::GPS_DEST_LONGITUDE, degrees(40))]),
                format!(r#"{xmp_own} exif:GPSDestLatitude="x" exif:GPSDestLongitude="40,0E""#),
                unreadable(),
            ),
        ];
        for (what, exif_tags, xmp_attributes, want) in cases {
            let in_exif = stated_positions(&jpeg_with_exif(&[&exif_with_gps(&exif_tags)]));
            let in_xmp = stated_positions(&jpeg_with_xmp(&xmp_packet(&xmp_attributes)));
            assert_eq!(in_exif, want, "{what}: Exif");
            assert_eq!(in_xmp, want, "{what}: XMP");
        }
    }

    /// A20: what the XMP check takes for a place is [`GPS_XMP_PROPERTIES`] but the altitude, so a property added to that
    /// list is refused when it can't be read, not passed.
    #[test]
    fn every_gps_property_that_says_where_is_refused_when_it_cannot_be_read() {
        let mut checked = 0;
        for property in crate::GPS_XMP_PROPERTIES {
            let attributes = format!(r#"{property}="x""#);
            let found = stated_positions(&jpeg_with_xmp(&xmp_packet(&attributes)));
            if *property == XMP_GPS_ALTITUDE {
                assert_eq!(found, Ok(Vec::new()), "an altitude is no place");
            } else {
                assert_eq!(found, Err(UnverifiablePosition::Coordinates), "{property}");
                checked += 1;
            }
        }
        assert_eq!(checked, crate::GPS_XMP_PROPERTIES.len() - 1);
        assert!(is_where("exif:GPSLatitude/x") && !is_where("exif:GPSAltitude") && !is_where("exif:GPSMapDatum"));
    }
}
