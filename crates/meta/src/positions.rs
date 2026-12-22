//! Every position a file states, for the check that a file copied byte for byte holds none inside a private place.
//! [`crate::extract`] projects one position out of one packet; a copy of the file carries all of them.

use crate::xmp::{XmpData, XmpValue};
use crate::{Gps, container, exif_has_gps_coordinates, fits, heif, jpeg_segments_with_all_xmp, parse_xmp, try_read_exif};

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

/// The positions `bytes` states anywhere they are read from: the Exif block, every XMP packet (each ordinary JPEG
/// packet and the extended one; their IPTC Extension location structures too), and for HEIF and AVIF every Exif and
/// XMP item, whichever image it describes. An error when one may be there that can't be read.
pub fn stated_positions(bytes: &[u8]) -> Result<Vec<Gps>, UnverifiablePosition> {
    let mut out = Vec::new();
    if let Some(m) = fits::metadata(bytes) {
        out.extend(m.gps);
        return Ok(out);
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
        let embedded = container::try_embedded(bytes).map_err(|_| UnverifiablePosition::Unreadable)?;
        let packets = embedded.xmp.iter().cloned().collect();
        (embedded, packets)
    };
    // (a chunk stream cut short, or an extended packet the main one names that didn't come together)
    let extended_missing = embedded.xmp_extended.is_none() && packets.iter().any(|p| container::extended_guid(p).is_some());
    if embedded.chunk_walk_incomplete || extended_missing {
        return Err(UnverifiablePosition::Unreadable);
    }
    if let Some(block) = &embedded.exif {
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
    Ok(())
}

/// The GPS properties that say where something is (an altitude or a map datum alone does not).
const WHERE: [&str; 5] = ["exif:GPSLatitude", "exif:GPSLongitude", "exif:GPSDestLatitude", "exif:GPSDestLongitude", "exif:GPSAreaInformation"];

fn is_where(key: &str) -> bool {
    WHERE.contains(&key.split('/').next().unwrap_or(key))
}

fn xmp(packet: &str, out: &mut Vec<Gps>) -> Result<(), UnverifiablePosition> {
    let data: XmpData = parse_xmp(packet).map_err(|_| UnverifiablePosition::Unreadable)?;
    if data.properties_truncated {
        return Err(UnverifiablePosition::Unreadable);
    }
    match data.metadata.gps {
        // a destination beside the position is a second place
        Some(_) if data.states(|k| k.starts_with("exif:GPSDest")) => return Err(UnverifiablePosition::Coordinates),
        Some(g) => out.push(g),
        None if data.states(is_where) => return Err(UnverifiablePosition::Coordinates),
        None => {}
    }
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
}
