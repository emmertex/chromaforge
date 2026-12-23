//! What every export writes of a photo's metadata today, per format, Metadata choice and Remove Location / Remove
//! Person Info, read back by a walker of its own (container structure here, IFDs with `lcc_tiff`; never the app's
//! metadata reader). The baseline a custom metadata selection is built against: the five choices must keep writing
//! exactly this. Expectations name fields (`Exif.IFD0.Copyright`, `Xmp.dc:rights`, `Kw.…`), so a failure says which
//! field appeared or went missing. Original and raw DNG are pinned as they behave now; that is not a statement of intent.

use std::collections::BTreeSet;

use lcc_catalog::PhotoId;
use lcc_tiff::{ByteOrder, IfdBuilder, TiffWriter, Value};
use serde_json::json;

use crate::Session;
use crate::export::{ExportFormat, ExportOptions, HdrMode, MetadataPolicy as M, export_photo};

pub(crate) const COPYRIGHT: &str = "© 2026 Märta Öberg";
pub(crate) const CREATOR: &str = "Jürgen Weiß";
/// 22.906847° S, 43.172897° W: both signs negative.
pub(crate) const LAT: f64 = -22.906847;
pub(crate) const LON: f64 = -43.172897;
/// Fields of the source that no choice exports: found in a file, they show as `Leak.<marker>`.
pub(crate) const NEVER: &[&str] = &[
    "BaselineSerial",
    "BaselineOwner",
    "BaselineLensSerial",
    "BaselineUniqueId",
    "BaselineHost",
    "BaselineMakerNote",
    "BaselineUserComment",
    "BaselineGpsArea",
    "BaselineThumb",
    "BaselineIim",
    "BaselineComment",
    "BaselineHistory",
    "BaselineDocId",
    "BaselineUnknownNs",
    "BaselineExtended",
    "BaselinePersonInImage",
    "BaselineFace",
    "BaselineLocShown",
    "BaselineCredit",
];

pub(crate) const XMP: &str = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
 <rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:xmp="http://ns.adobe.com/xap/1.0/"
   xmlns:xmpRights="http://ns.adobe.com/xap/1.0/rights/" xmlns:xmpMM="http://ns.adobe.com/xap/1.0/mm/"
   xmlns:stEvt="http://ns.adobe.com/xap/1.0/sType/ResourceEvent#" xmlns:photoshop="http://ns.adobe.com/photoshop/1.0/"
   xmlns:Iptc4xmpCore="http://iptc.org/std/Iptc4xmpCore/1.0/xmlns/" xmlns:Iptc4xmpExt="http://iptc.org/std/Iptc4xmpExt/2008-02-29/"
   xmlns:exif="http://ns.adobe.com/exif/1.0/" xmlns:exifEX="http://cipa.jp/exif/1.0/" xmlns:aux="http://ns.adobe.com/exif/1.0/aux/"
   xmlns:lr="http://ns.adobe.com/lightroom/1.0/" xmlns:mwg-rs="http://www.metadataworkinggroup.com/schemas/regions/"
   xmlns:stArea="http://ns.adobe.com/xmp/sType/Area#" xmlns:xmpNote="http://ns.adobe.com/xmp/note/" xmlns:zz="http://example.invalid/ns/1.0/"
   xmp:Rating="4" xmp:Label="Red" xmpMM:DocumentID="xmp.did:BaselineDocId" xmpRights:Marked="True"
   xmpRights:WebStatement="https://example.invalid/rights" photoshop:City="Zürich" photoshop:State="Zürich (Kanton)"
   photoshop:Country="Schweiz" Iptc4xmpCore:Location="Großmünster" Iptc4xmpCore:CountryCode="CH" photoshop:Headline="Überblick"
   photoshop:Credit="BaselineCredit" photoshop:AuthorsPosition="Fotografin" exif:GPSLatitude="22,54.41082S"
   exif:GPSLongitude="43,10.37382W" exifEX:BodySerialNumber="BaselineSerial" aux:OwnerName="BaselineOwner"
   xmpNote:HasExtendedXMP="0123456789ABCDEF0123456789ABCDEF" zz:Secret="BaselineUnknownNs">
  <dc:rights><rdf:Alt><rdf:li xml:lang="x-default">© 2026 Märta Öberg</rdf:li></rdf:Alt></dc:rights>
  <dc:creator><rdf:Seq><rdf:li>Jürgen Weiß</rdf:li></rdf:Seq></dc:creator>
  <dc:title><rdf:Alt><rdf:li xml:lang="x-default">Brücke im Nebel</rdf:li></rdf:Alt></dc:title>
  <dc:description><rdf:Alt><rdf:li xml:lang="x-default">Früh am Morgen</rdf:li></rdf:Alt></dc:description>
  <dc:subject><rdf:Bag><rdf:li>Hütte</rdf:li><rdf:li>Anna Müller</rdf:li><rdf:li>Zermatt</rdf:li></rdf:Bag></dc:subject>
  <lr:hierarchicalSubject><rdf:Bag><rdf:li>Hütte</rdf:li><rdf:li>People|Anna Müller</rdf:li><rdf:li>Places|Zermatt</rdf:li></rdf:Bag></lr:hierarchicalSubject>
  <xmpRights:UsageTerms><rdf:Alt><rdf:li xml:lang="x-default">Nur mit Genehmigung</rdf:li></rdf:Alt></xmpRights:UsageTerms>
  <Iptc4xmpCore:CreatorContactInfo rdf:parseType="Resource"><Iptc4xmpCore:CiAdrExtadr>Hauptstraße 1</Iptc4xmpCore:CiAdrExtadr>
   <Iptc4xmpCore:CiAdrCity>Bern</Iptc4xmpCore:CiAdrCity><Iptc4xmpCore:CiAdrRegion>BE</Iptc4xmpCore:CiAdrRegion>
   <Iptc4xmpCore:CiAdrPcode>3000</Iptc4xmpCore:CiAdrPcode><Iptc4xmpCore:CiAdrCtry>Schweiz</Iptc4xmpCore:CiAdrCtry>
   <Iptc4xmpCore:CiTelWork>+41 00 000 00 00</Iptc4xmpCore:CiTelWork><Iptc4xmpCore:CiEmailWork>studio@example.invalid</Iptc4xmpCore:CiEmailWork>
   <Iptc4xmpCore:CiUrlWork>https://example.invalid</Iptc4xmpCore:CiUrlWork></Iptc4xmpCore:CreatorContactInfo>
  <Iptc4xmpExt:LocationShown><rdf:Bag><rdf:li rdf:parseType="Resource"><Iptc4xmpExt:City>BaselineLocShown</Iptc4xmpExt:City></rdf:li></rdf:Bag></Iptc4xmpExt:LocationShown>
  <Iptc4xmpExt:PersonInImage><rdf:Bag><rdf:li>BaselinePersonInImage</rdf:li></rdf:Bag></Iptc4xmpExt:PersonInImage>
  <xmpMM:History><rdf:Seq><rdf:li rdf:parseType="Resource"><stEvt:softwareAgent>BaselineHistory</stEvt:softwareAgent></rdf:li></rdf:Seq></xmpMM:History>
  <mwg-rs:Regions rdf:parseType="Resource"><mwg-rs:RegionList><rdf:Bag><rdf:li rdf:parseType="Resource">
   <mwg-rs:Name>BaselineFace</mwg-rs:Name><mwg-rs:Type>Face</mwg-rs:Type>
   <mwg-rs:Area stArea:x="0.5" stArea:y="0.5" stArea:w="0.2" stArea:h="0.3" stArea:unit="normalized"/></rdf:li></rdf:Bag></mwg-rs:RegionList></mwg-rs:Regions>
 </rdf:Description></rdf:RDF></x:xmpmeta>"#;

fn seg(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut s = vec![0xff, marker];
    s.extend(u16::try_from(payload.len() + 2).unwrap().to_be_bytes());
    s.extend(payload);
    s
}

fn rational_dms(v: f64) -> Value {
    let v = v.abs();
    let (d, m) = (v.trunc(), (v.fract() * 60.0).trunc());
    Value::Rational(vec![(d as u32, 1), (m as u32, 1), (((v - d - m / 60.0) * 3600.0 * 10_000.0).round() as u32, 10_000)])
}

/// The rich source: camera Exif with a position, serials, owner, maker note and comments; IPTC-IIM and a Photoshop
/// thumbnail; a COM segment; the XMP above with an extended packet. Upright pixels marked Orientation 6.
fn source_jpeg() -> Vec<u8> {
    let ascii = |s: &str| Value::Ascii(s.into());
    let mut exif = IfdBuilder::new();
    exif.set(36864, Value::Undefined(b"0232".to_vec()))
        .set(33434, Value::Rational(vec![(1, 250)]))
        .set(33437, Value::Rational(vec![(56, 10)]))
        .set(34855, Value::Short(vec![640]))
        .set(36867, ascii("2012:03:04 05:06:07"))
        .set(37386, Value::Rational(vec![(85, 1)]))
        .set(37500, Value::Undefined(b"BaselineMakerNote\0\x01\x02".to_vec()))
        .set(37510, Value::Undefined([b"ASCII\0\0\0".as_slice(), b"BaselineUserComment"].concat()))
        .set(42016, ascii("BaselineUniqueId"))
        .set(42032, ascii("BaselineOwner"))
        .set(42033, ascii("BaselineSerial"))
        .set(42035, ascii("Lens Maker"))
        .set(42036, ascii("Zoom 24-70"))
        .set(42037, ascii("BaselineLensSerial"));
    let mut gps = IfdBuilder::new();
    gps.set(0, Value::Byte(vec![2, 3, 0, 0]))
        .set(1, ascii("S"))
        .set(2, rational_dms(LAT))
        .set(3, ascii("W"))
        .set(4, rational_dms(LON))
        .set(6, Value::Rational(vec![(12345, 10)]))
        .set(7, Value::Rational(vec![(11, 1), (22, 1), (33, 1)]))
        .set(17, Value::Rational(vec![(27125, 100)]))
        .set(28, Value::Undefined([b"ASCII\0\0\0".as_slice(), b"BaselineGpsArea"].concat()));
    let mut ifd0 = IfdBuilder::new();
    ifd0.set(270, ascii("Exif-Beschreibung"))
        .set(271, ascii("Camera Maker"))
        .set(272, ascii("Model Ü1"))
        .set(274, Value::Short(vec![6]))
        .set(305, ascii("Camera Firmware 1.0"))
        .set(306, ascii("2011:02:03 04:05:06"))
        .set(315, ascii("Exif Artist"))
        .set(316, ascii("BaselineHost"))
        .set(33432, ascii("Exif Copyright"))
        .set_child(34665, exif)
        .set_child(34853, gps);
    let tiff = TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap();
    let iim: Vec<u8> = [(5u8, "BaselineIim title"), (80, "BaselineIim by-line"), (116, "BaselineIim copyright"), (90, "BaselineIim city")]
        .iter()
        .flat_map(|(ds, v)| [vec![0x1c, 2, *ds], u16::try_from(v.len()).unwrap().to_be_bytes().to_vec(), v.as_bytes().to_vec()].concat())
        .collect();
    let res = |id: u16, data: &[u8]| {
        let mut r = [b"8BIM".as_slice(), &id.to_be_bytes(), &[0, 0], &u32::try_from(data.len()).unwrap().to_be_bytes(), data].concat();
        if data.len() % 2 == 1 {
            r.push(0);
        }
        r
    };
    let thumb = [&[0u8; 28][..], b"\xff\xd8BaselineThumb\xff\xd9"].concat();
    let photoshop = [b"Photoshop 3.0\0".to_vec(), res(0x0404, &iim), res(0x040c, &thumb)].concat();
    let ext = r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:zz="http://example.invalid/ext/" zz:Ext="BaselineExtended"/></rdf:RDF></x:xmpmeta>"#;
    let extended = [
        b"http://ns.adobe.com/xmp/extension/\0".as_slice(),
        b"0123456789ABCDEF0123456789ABCDEF",
        &u32::try_from(ext.len()).unwrap().to_be_bytes(),
        &0u32.to_be_bytes(),
        ext.as_bytes(),
    ]
    .concat();
    let img = lcc_raster::Rgba8::from_fn(48, 32, |x, y| [(x * 5) as u8, (y * 7) as u8, 90, 255]);
    let plain = crate::export::encode_image(&img, &ExportOptions { metadata: M::None, ..Default::default() }).unwrap();
    let mut out = plain[..2].to_vec();
    for s in [
        seg(0xe1, &[b"Exif\0\0".as_slice(), &tiff].concat()),
        seg(0xe1, &[b"http://ns.adobe.com/xap/1.0/\0".as_slice(), XMP.as_bytes()].concat()),
        seg(0xe1, &extended),
        seg(0xed, &photoshop),
        seg(0xfe, b"BaselineComment"),
    ] {
        out.extend(s);
    }
    out.extend(&plain[2..]);
    out
}

pub(crate) struct Fixture {
    pub(crate) dir: lcc_testkit::TempDir,
    pub(crate) s: Session,
    pub(crate) rich: PhotoId,
    pub(crate) no_gps: PhotoId,
    pub(crate) raw: PhotoId,
    pub(crate) source: Vec<u8>,
}

/// The library: the rich JPEG (with a person keyword, a named face and the catalog-only description fields set), a
/// JPEG without any position, and a tiny raw DNG carrying the same XMP. The rich photo has an HDR edit (it changes
/// nothing for SDR exports).
pub(crate) fn fixture(name: &str) -> Fixture {
    let dir = lcc_testkit::TempDir::new(&format!("lcc-export-metadata-{name}"));
    let source = source_jpeg();
    let img = lcc_raster::Rgba8::from_fn(40, 30, |x, y| [(x * 3) as u8, (y * 5) as u8, 30, 255]);
    let paths = [
        ("rich.jpg", source.clone()),
        ("nogps.jpg", crate::export::encode_image(&img, &ExportOptions { metadata: M::None, ..Default::default() }).unwrap()),
        (
            "raw.dng",
            crate::tests_xmp::synthetic_dng_with(
                Some(XMP),
                lcc_meta::Metadata {
                    make: Some("Raw Maker".into()),
                    model: Some("Raw Model".into()),
                    serial_number: Some("BaselineSerial".into()),
                    ..Default::default()
                },
            ),
        ),
    ];
    let mut s = Session::new().with_fs();
    let mut ids = Vec::new();
    for (name, bytes) in paths {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let before: BTreeSet<PhotoId> = s.catalog.photos().map(|p| p.id).collect();
        s.execute("library.import", &json!({"paths": [path.to_string_lossy()]})).unwrap();
        ids.push(s.catalog.photos().map(|p| p.id).find(|id| !before.contains(id)).expect("imported"));
    }
    let (rich, no_gps, raw) = (ids[0], ids[1], ids[2]);
    s.execute("keyword.edit", &json!({"keyword": "People|Anna Müller", "person": true})).unwrap();
    let extra = json!({"ids": [rich.0, raw.0], "altText": "Alt-Text ä", "extendedDescription": "Lange Beschreibung", "category": "TRA",
        "supplementalCategories": ["Reise"], "subjectCode": ["01001000"], "descriptionWriter": "Redaktion"});
    s.execute("photo.setMeta", &extra).unwrap();
    s.execute("photo.setMeta", &json!({"ids": [no_gps.0], "copyright": COPYRIGHT, "creator": CREATOR, "title": "Ohne Ort"})).unwrap();
    s.execute("library.select", &json!({"ids": [rich.0], "active": rich.0})).unwrap();
    s.execute("photo.addRegion", &json!({"rect": {"x0": 0.1, "y0": 0.1, "x1": 0.3, "y1": 0.4}, "name": "BaselineFace"})).unwrap();
    s.execute("develop.hdr", &json!({"enabled": true, "maxEv": 3})).unwrap();
    Fixture { dir, s, rich, no_gps, raw, source }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    Jpeg,
    Png,
    Tiff,
    Psd,
    Webp,
    Avif,
    Jxl,
    Exr,
    RenderedDng,
    GainMapJpeg,
    AvifGainMap,
    JxlGainMap,
    PngPq,
    OriginalSidecar,
    RawDng,
}

pub(crate) fn kinds() -> Vec<Kind> {
    use Kind::*;
    let mut k = vec![Jpeg, Png, Tiff, Psd, Webp, Exr, RenderedDng, GainMapJpeg, OriginalSidecar, RawDng];
    if cfg!(not(target_arch = "wasm32")) {
        k.extend([Avif, Jxl, AvifGainMap, JxlGainMap, PngPq]);
    }
    k
}

pub(crate) fn options(k: Kind, metadata: M, remove_location: bool, remove_person_info: bool) -> ExportOptions {
    let format = match k {
        Kind::Jpeg | Kind::GainMapJpeg => ExportFormat::Jpeg,
        Kind::Png | Kind::PngPq => ExportFormat::Png,
        Kind::Tiff => ExportFormat::Tiff,
        Kind::Psd => ExportFormat::Psd,
        Kind::Webp => ExportFormat::Webp,
        Kind::Avif | Kind::AvifGainMap => ExportFormat::Avif,
        Kind::Jxl | Kind::JxlGainMap => ExportFormat::Jxl,
        Kind::Exr => ExportFormat::Exr,
        Kind::RenderedDng => ExportFormat::RenderedDng,
        Kind::OriginalSidecar => ExportFormat::Original,
        Kind::RawDng => ExportFormat::Dng,
    };
    let rendered = format.is_rendered();
    ExportOptions {
        format,
        metadata,
        remove_location,
        remove_person_info,
        hdr: matches!(k, Kind::GainMapJpeg | Kind::AvifGainMap | Kind::JxlGainMap | Kind::PngPq),
        hdr_mode: if matches!(k, Kind::AvifGainMap | Kind::JxlGainMap) { HdrMode::GainMap } else { HdrMode::SingleLayer },
        resize: rendered.then(|| crate::export::Resize::long_edge(48)),
        ..Default::default()
    }
}

/// One metadata block found in a file: where it sat, and its bytes.
pub(crate) struct Block {
    pub(crate) at: String,
    pub(crate) kind: &'static str,
    pub(crate) bytes: Vec<u8>,
}

pub(crate) fn be32(b: &[u8]) -> usize {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
}

/// The metadata blocks of `bytes`, by container: Exif (`tiff`), XMP, ICC, gain map records, IIM / Photoshop resources,
/// comments and header attributes; a TIFF or DNG file is itself one `tiff` block.
pub(crate) fn blocks(bytes: &[u8]) -> Vec<Block> {
    let mut out = Vec::new();
    let mut put = |at: &str, kind: &'static str, b: &[u8]| out.push(Block { at: at.into(), kind, bytes: b.to_vec() });
    if bytes.starts_with(&[0xff, 0xd8]) {
        let mut images = vec![("", bytes)];
        while let Some((name, j)) = images.pop() {
            let mut i = 2;
            while i + 4 <= j.len() && j[i] == 0xff && j[i + 1] != 0xda {
                let len = usize::from(u16::from_be_bytes([j[i + 2], j[i + 3]]));
                let p = &j[i + 4..(i + 2 + len).min(j.len())];
                let at = format!("{name}APP{}", j[i + 1].wrapping_sub(0xe0));
                match j[i + 1] {
                    0xe1 if p.starts_with(b"Exif\0\0") => put(&at, "tiff", &p[6..]),
                    0xe1 if p.starts_with(b"http://ns.adobe.com/xap/1.0/\0") => put(&at, "xmp", &p[29..]),
                    0xe1 if p.starts_with(b"http://ns.adobe.com/xmp/extension/\0") => put(&at, "xmp", &p[75..]),
                    0xe2 if p.starts_with(b"ICC_PROFILE\0") => put(&at, "icc", &p[14..]),
                    0xe2 if p.starts_with(b"MPF\0") => put(&at, "mpf", p),
                    0xe2 if p.starts_with(b"urn:iso:std:iso:ts:21496:-1") => put(&at, "iso21496", p),
                    0xed => put(&at, "8bim", p),
                    0xfe => put(&format!("{name}COM"), "com", p),
                    0xe0 if p.starts_with(b"JFIF\0") => {}
                    0xe0..=0xef => put(&at, "app", p),
                    _ => {}
                }
                i += 2 + len;
            }
            // a gain map JPEG's second image starts right after the first one's end (entropy-coded data never holds
            // an unstuffed 0xFF 0xD9)
            if name.is_empty()
                && let Some(end) = j.windows(5).position(|w| w == [0xff, 0xd9, 0xff, 0xd8, 0xff])
            {
                images.push(("GainMap.", &j[end + 2..]));
            }
        }
    } else if bytes.starts_with(b"\x89PNG") {
        let mut i = 8;
        while i + 12 <= bytes.len() {
            let n = be32(&bytes[i..]);
            let (ty, d) = (&bytes[i + 4..i + 8], &bytes[i + 8..i + 8 + n]);
            match ty {
                b"eXIf" => put("eXIf", "tiff", d),
                b"iCCP" => put("iCCP", "icc", d),
                b"cICP" => put("cICP", "cicp", d),
                b"iTXt" | b"tEXt" | b"zTXt" => {
                    let key = d.split(|&c| c == 0).next().unwrap_or_default();
                    if key == b"XML:com.adobe.xmp" && ty == b"iTXt" && d.get(key.len() + 1) == Some(&0) {
                        let mut k = key.len() + 3;
                        for _ in 0..2 {
                            k += d[k..].iter().position(|&c| c == 0).unwrap_or(0) + 1;
                        }
                        put("iTXt", "xmp", &d[k..]);
                    } else {
                        put(&format!("{}:{}", String::from_utf8_lossy(ty), String::from_utf8_lossy(key)), "text", d);
                    }
                }
                _ => {}
            }
            i += 12 + n;
        }
    } else if bytes.starts_with(b"RIFF") {
        let mut i = 12;
        while i + 8 <= bytes.len() {
            let n = u32::from_le_bytes(bytes[i + 4..i + 8].try_into().unwrap()) as usize;
            let d = &bytes[i + 8..(i + 8 + n).min(bytes.len())];
            match &bytes[i..i + 4] {
                b"EXIF" => put("EXIF", "tiff", d.strip_prefix(b"Exif\0\0").unwrap_or(d)),
                b"XMP " => put("XMP", "xmp", d),
                b"ICCP" => put("ICCP", "icc", d),
                _ => {}
            }
            i += 8 + n + (n & 1);
        }
    } else if bytes.starts_with(b"8BPS") {
        let at = 30 + be32(&bytes[26..]);
        let end = at + 4 + be32(&bytes[at..]);
        let mut i = at + 4;
        while i + 12 <= end && &bytes[i..i + 4] == b"8BIM" {
            let id = u16::from_be_bytes([bytes[i + 4], bytes[i + 5]]);
            let name = usize::from(bytes[i + 6]);
            let o = i + 7 + name + ((name + 1) & 1);
            let n = be32(&bytes[o..]);
            let d = &bytes[o + 4..o + 4 + n];
            let at = format!("8BIM {id:04x}");
            match id {
                0x0422 => put(&at, "tiff", d),
                0x0424 => put(&at, "xmp", d),
                0x040f => put(&at, "icc", d),
                0x03ed => {}
                _ => put(&at, "8bim", d),
            }
            i = o + 4 + n + (n & 1);
        }
    } else if bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*") {
        put("file", "tiff", bytes);
    } else if bytes.get(4..8) == Some(b"ftyp") || bytes.get(4..8) == Some(b"JXL ") {
        // ISOBMFF (AVIF) and the JPEG XL container: walk the boxes, into `meta` / `iprp` / `ipco`
        fn walk(b: &[u8], put: &mut dyn FnMut(&str, &'static str, &[u8])) {
            let mut i = 0;
            while i + 8 <= b.len() {
                let n = be32(&b[i..]).max(8).min(b.len() - i);
                let (ty, d) = (&b[i + 4..i + 8], &b[i + 8..i + n]);
                match ty {
                    b"meta" if d.len() > 4 => walk(&d[4..], put),
                    // item infos: a gain map item (`tmap`) by its type
                    b"iinf" if d.len() > 6 => walk(&d[if d[0] == 0 { 6 } else { 8 }..], put),
                    b"infe" if d.len() >= 12 && d[0] >= 2 && &d[8..12] == b"tmap" => put("item tmap", "item", d),
                    b"iprp" | b"ipco" => walk(d, put),
                    b"colr" => put(&format!("colr {}", String::from_utf8_lossy(&d[..4.min(d.len())])), "colr", d),
                    b"Exif" if d.len() > 4 => put("Exif box", "tiff", &d[4 + be32(d)..]),
                    b"xml " => put("xml box", "xmp", d),
                    b"brob" | b"jumb" | b"jhgm" => put(&String::from_utf8_lossy(ty), "box", d),
                    _ => {}
                }
                i += n;
            }
        }
        walk(bytes, &mut put);
        // an AVIF's Exif item sits in `mdat`: its TIFF header after a 4-byte offset
        if bytes.get(8..12) == Some(b"avif")
            && let Some(p) = bytes.windows(4).position(|w| w == b"II*\0" || w == b"MM\0*")
        {
            put("Exif item", "tiff", &bytes[p..]);
        }
    }
    out
}

fn exif_tag(dir: &str, t: u16) -> String {
    let name = match (dir, t) {
        ("GPS", 0) => "VersionID",
        ("GPS", 1) => "LatitudeRef",
        ("GPS", 2) => "Latitude",
        ("GPS", 3) => "LongitudeRef",
        ("GPS", 4) => "Longitude",
        ("GPS", 5) => "AltitudeRef",
        ("GPS", 6) => "Altitude",
        ("GPS", _) => "",
        (_, 270) => "ImageDescription",
        (_, 271) => "Make",
        (_, 272) => "Model",
        (_, 274) => "Orientation",
        (_, 305) => "Software",
        (_, 306) => "DateTime",
        (_, 315) => "Artist",
        (_, 700) => "XMP",
        (_, 33432) => "Copyright",
        (_, 33434) => "ExposureTime",
        (_, 33437) => "FNumber",
        (_, 34665) => "ExifIFD",
        (_, 34675) => "ICC",
        (_, 34853) => "GPSIFD",
        (_, 34855) => "ISO",
        (_, 36864) => "ExifVersion",
        (_, 36867) => "DateTimeOriginal",
        (_, 36880) => "OffsetTime",
        (_, 36881) => "OffsetTimeOriginal",
        (_, 37386) => "FocalLength",
        (_, 37520) => "SubSecTime",
        (_, 37521) => "SubSecTimeOriginal",
        (_, 42035) => "LensMake",
        (_, 42036) => "LensModel",
        (_, 50708) => "UniqueCameraModel",
        _ => "",
    };
    if name.is_empty() { format!("0x{t:04x}") } else { name.into() }
}

/// Tags of a TIFF or DNG file's IFD0 that describe its picture or colour, not the photo: left out of the field list
/// (an Exif block in another container lists every tag).
fn structural(t: u16) -> bool {
    matches!(t, 254..=262 | 266 | 273 | 277..=284 | 296 | 317 | 320 | 322..=325 | 338 | 339 | 532 | 33421 | 33422 | 50706 | 50707 | 50710..=50734 | 50736..=50999 | 51008..=51200)
}

/// The XMP property names a packet states (`prefix:Name`, elements and attributes; `xmptk` for the toolkit
/// attribute), with each keyword (`Kw.`) and hierarchical keyword (`HKw.`) by value.
fn xmp_fields(xml: &str, out: &mut BTreeSet<String>, pre: &str) {
    if xml.contains("x:xmptk=") {
        out.insert(format!("{pre}Xmp.xmptk"));
    }
    let b = xml.as_bytes();
    for i in 1..b.len() {
        if !(matches!(b[i - 1], b'<' | b' ' | b'\n' | b'\t') && b[i].is_ascii_alphabetic()) {
            continue;
        }
        let end = b[i..].iter().position(|c| !(c.is_ascii_alphanumeric() || matches!(c, b':' | b'-' | b'_'))).map_or(b.len(), |e| i + e);
        let tok = &xml[i..end];
        let skip = ["rdf:", "x:", "xml:", "xmlns", "stArea:", "stDim:"];
        if tok.contains(':') && !skip.iter().any(|s| tok.starts_with(s)) {
            out.insert(format!("{pre}Xmp.{tok}"));
        }
    }
    for (tag, label) in [("dc:subject", "Kw"), ("lr:hierarchicalSubject", "HKw")] {
        let Some(body) = xml.split(&format!("<{tag}>")).nth(1).and_then(|r| r.split(&format!("</{tag}>")).next()) else { continue };
        for li in body.split("<rdf:li>").skip(1) {
            out.insert(format!("{pre}{label}.{}", li.split("</rdf:li>").next().unwrap_or_default()));
        }
    }
}

fn tiff_fields(b: &[u8], whole_file: bool, out: &mut BTreeSet<String>, pre: &str) {
    let Ok(t) = lcc_tiff::Tiff::parse(b) else {
        out.insert(format!("{pre}Exif.unreadable"));
        return;
    };
    for (n, ifd) in t.ifds.iter().enumerate() {
        let dir = if n == 0 { "IFD0".to_string() } else { format!("IFD{n}") };
        if n > 0 && whole_file {
            continue;
        }
        for e in ifd.entries.iter().filter(|e| !(whole_file && structural(e.tag))) {
            match e.tag {
                700 => {
                    if let Value::Byte(x) | Value::Undefined(x) = &e.value {
                        xmp_fields(&String::from_utf8_lossy(x), out, pre);
                    }
                }
                34665 | 34853 => {}
                34675 => {
                    out.insert(format!("{pre}ICC"));
                }
                _ => {
                    out.insert(format!("{pre}Exif.{dir}.{}", exif_tag("", e.tag)));
                }
            }
        }
        for (sub, name) in [(&ifd.exif, "Photo"), (&ifd.gps, "GPS")] {
            for e in sub.iter().flat_map(|i| &i.entries) {
                out.insert(format!("{pre}Exif.{name}.{}", exif_tag(name, e.tag)));
            }
        }
    }
}

/// The field list of an exported file (or sidecar): Exif tags, XMP properties and keywords, colour and gain map
/// records, other containers by place, every brand string outside them, and the never-exported markers found.
pub(crate) fn fields(bytes: &[u8]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let text = String::from_utf8_lossy(bytes);
    out.extend(NEVER.iter().filter(|m| count(bytes, m.as_bytes()) > 0).map(|m| format!("Leak.{m}")));
    if text.trim_start().starts_with("<?xpacket") || text.trim_start().starts_with("<x:xmpmeta") {
        // a sidecar: one packet
        xmp_fields(&text, &mut out, "");
        return out;
    }
    if bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01]) {
        out.extend(exr_attributes(bytes).into_iter().map(|n| format!("Exr.{n}")));
    }
    // (an OpenEXR header is all attributes)
    let mut brand_inside = if bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01]) { count(bytes, lcc_brand::DISPLAY_NAME.as_bytes()) } else { 0 };
    for b in blocks(bytes) {
        let pre = if b.at.starts_with("GainMap.") { "GainMap." } else { "" };
        brand_inside += count(&b.bytes, lcc_brand::DISPLAY_NAME.as_bytes());
        match b.kind {
            "tiff" => tiff_fields(&b.bytes, b.at == "file", &mut out, pre),
            "xmp" => xmp_fields(&String::from_utf8_lossy(&b.bytes), &mut out, pre),
            "icc" => drop(out.insert(format!("{pre}ICC"))),
            "mpf" => drop(out.insert(format!("{pre}MPF"))),
            "iso21496" => drop(out.insert(format!("{pre}ISO21496"))),
            "cicp" => drop(out.insert("cICP".into())),
            "colr" => drop(out.insert(b.at.clone())),
            _ => drop(out.insert(b.at.clone())),
        }
    }
    // the app's name outside every block found (an encoder's own tag, a comment)
    if count(bytes, lcc_brand::DISPLAY_NAME.as_bytes()) > brand_inside {
        out.insert("Brand.outside".into());
    }
    out
}

/// The layer attributes of an exported OpenEXR, read by the `exr` crate.
pub(crate) fn exr_header(bytes: &[u8]) -> exr::meta::header::LayerAttributes {
    use exr::prelude::*;
    let image = read().no_deep_data().largest_resolution_level().all_channels().first_valid_layer().all_attributes();
    image.from_buffered(std::io::Cursor::new(bytes)).expect("a readable EXR").layer_data.attributes
}

pub(crate) fn count(h: &[u8], n: &[u8]) -> usize {
    h.windows(n.len()).filter(|w| *w == n).count()
}

fn exr_attributes(bytes: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut i = 8;
    while i < bytes.len() && bytes[i] != 0 {
        let z = |k: usize| k + bytes[k..].iter().position(|&c| c == 0).unwrap_or(0);
        let (ne, te) = (z(i), z(z(i) + 1));
        let n = u32::from_le_bytes(bytes[te + 1..te + 5].try_into().unwrap()) as usize;
        let name = String::from_utf8_lossy(&bytes[i..ne]).to_string();
        let structural = [
            "channels",
            "compression",
            "dataWindow",
            "displayWindow",
            "lineOrder",
            "pixelAspectRatio",
            "screenWindowCenter",
            "screenWindowWidth",
            "chunkCount",
            "type",
            "chromaticities",
        ];
        if !structural.contains(&name.as_str()) {
            names.push(name);
        }
        i = te + 5 + n;
    }
    names
}

// ---- what each choice writes today, by group

/// The groups of metadata a file can carry, as the custom selection names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum G {
    Copyright,
    Creator,
    CreatorContact,
    Gps,
    PlaceNames,
    TitleCaption,
    Categories,
    Keywords,
    PersonKeywords,
    CaptureTime,
    Camera,
    Exposure,
    Rating,
    Software,
    DevelopSettings,
}

/// Every group, with its key in a custom selection.
pub(crate) const GROUPS: [(G, &str); 15] = [
    (G::Copyright, "copyright"),
    (G::Creator, "creator"),
    (G::CreatorContact, "creatorContact"),
    (G::Gps, "gps"),
    (G::PlaceNames, "placeNames"),
    (G::TitleCaption, "titleCaption"),
    (G::Categories, "categories"),
    (G::Keywords, "keywords"),
    (G::PersonKeywords, "personKeywords"),
    (G::CaptureTime, "captureTime"),
    (G::Camera, "camera"),
    (G::Exposure, "exposure"),
    (G::Rating, "rating"),
    (G::Software, "software"),
    (G::DevelopSettings, "developSettings"),
];

const CONTACT_XMP: &[&str] = &[
    "Xmp.Iptc4xmpCore:CreatorContactInfo",
    "Xmp.Iptc4xmpCore:CiAdrExtadr",
    "Xmp.Iptc4xmpCore:CiAdrCity",
    "Xmp.Iptc4xmpCore:CiAdrRegion",
    "Xmp.Iptc4xmpCore:CiAdrPcode",
    "Xmp.Iptc4xmpCore:CiAdrCtry",
    "Xmp.Iptc4xmpCore:CiTelWork",
    "Xmp.Iptc4xmpCore:CiEmailWork",
    "Xmp.Iptc4xmpCore:CiUrlWork",
    "Xmp.photoshop:AuthorsPosition",
];
const TITLE_XMP: &[&str] = &[
    "Xmp.dc:title",
    "Xmp.dc:description",
    "Xmp.photoshop:Headline",
    "Xmp.photoshop:CaptionWriter",
    "Xmp.Iptc4xmpCore:AltTextAccessibility",
    "Xmp.Iptc4xmpCore:ExtDescrAccessibility",
];
const PLACE_XMP: &[&str] =
    &["Xmp.Iptc4xmpCore:Location", "Xmp.photoshop:City", "Xmp.photoshop:State", "Xmp.photoshop:Country", "Xmp.Iptc4xmpCore:CountryCode"];
const GPS_EXIF: &[&str] = &["Exif.GPS.VersionID", "Exif.GPS.LatitudeRef", "Exif.GPS.Latitude", "Exif.GPS.LongitudeRef", "Exif.GPS.Longitude"];
/// The capture time in XMP (the raw fixture states none).
const DATES_XMP: &[&str] = &["Xmp.exif:DateTimeOriginal", "Xmp.photoshop:DateCreated"];
const CAMERA_XMP: &[&str] = &["Xmp.tiff:Make", "Xmp.tiff:Model", "Xmp.exifEX:LensMake", "Xmp.exifEX:LensModel"];
const EXPOSURE_XMP: &[&str] = &["Xmp.exif:ExposureTime", "Xmp.exif:FNumber", "Xmp.exif:FocalLength", "Xmp.exif:ISOSpeedRatings"];

/// What group `g` puts in a file: its Exif tags, XMP properties (with each keyword by value) and OpenEXR attributes.
pub(crate) fn group_fields(g: G) -> [&'static [&'static str]; 3] {
    match g {
        G::Copyright => [
            &["Exif.IFD0.Copyright"],
            &["Xmp.dc:rights", "Xmp.xmpRights:Marked", "Xmp.xmpRights:UsageTerms", "Xmp.xmpRights:WebStatement"],
            &["Exr.owner"],
        ],
        // (OpenEXR's `owner` is the creator's when no copyright notice takes it)
        G::Creator => [&["Exif.IFD0.Artist"], &["Xmp.dc:creator"], &["Exr.owner"]],
        G::CreatorContact => [&[], CONTACT_XMP, &[]],
        G::Gps => [GPS_EXIF, &["Xmp.exif:GPSLatitude", "Xmp.exif:GPSLongitude"], &["Exr.latitude", "Exr.longitude"]],
        G::PlaceNames => [&[], PLACE_XMP, &[]],
        G::TitleCaption => [&["Exif.IFD0.ImageDescription"], TITLE_XMP, &["Exr.comments"]],
        G::Categories => [&[], &["Xmp.photoshop:Category", "Xmp.photoshop:SupplementalCategories", "Xmp.Iptc4xmpCore:SubjectCode"], &[]],
        G::Keywords => {
            [&[], &["Xmp.dc:subject", "Xmp.lr:hierarchicalSubject", "Kw.Hütte", "Kw.Zermatt", "Kw.Places", "HKw.Hütte", "HKw.Places|Zermatt"], &[]]
        }
        // with the other keywords: the person, and the containing keyword it brings
        G::PersonKeywords => [&[], &["Xmp.dc:subject", "Xmp.lr:hierarchicalSubject", "Kw.Anna Müller", "Kw.People", "HKw.People|Anna Müller"], &[]],
        G::CaptureTime => [&["Exif.IFD0.DateTime", "Exif.Photo.DateTimeOriginal"], DATES_XMP, &["Exr.capDate"]],
        G::Camera => [&["Exif.IFD0.Make", "Exif.IFD0.Model", "Exif.Photo.LensMake", "Exif.Photo.LensModel"], CAMERA_XMP, &[]],
        G::Exposure => [
            &["Exif.Photo.ExposureTime", "Exif.Photo.FNumber", "Exif.Photo.FocalLength", "Exif.Photo.ISO"],
            EXPOSURE_XMP,
            &["Exr.expTime", "Exr.aperture", "Exr.isoSpeed"],
        ],
        G::Rating => [&[], &["Xmp.xmp:Rating"], &[]],
        G::Software => [&["Exif.IFD0.Software"], &["Xmp.xmp:CreatorTool", "Xmp.xmptk"], &["Exr.software"]],
        // a DNG packet's `lc:settings` ([`assemble`]); nothing in any other file
        G::DevelopSettings => [&[], &[], &[]],
    }
}

/// The groups each of the five choices writes, with Remove Location `loc` and Remove Person Info `person`.
pub(crate) fn preset_groups(m: M, loc: bool, person: bool) -> Vec<G> {
    let mut g = Vec::new();
    if m != M::None {
        g.extend([G::Copyright, G::Creator, G::Software]);
    }
    if matches!(m, M::CopyrightContact | M::All | M::AllExceptCamera) {
        g.push(G::CreatorContact);
    }
    if matches!(m, M::All | M::AllExceptCamera) {
        g.extend([G::TitleCaption, G::Categories, G::Keywords, G::CaptureTime, G::Rating]);
        if !person {
            g.push(G::PersonKeywords);
        }
        if !loc {
            g.extend([G::Gps, G::PlaceNames]);
        }
    }
    if m == M::All {
        g.extend([G::Camera, G::Exposure]);
    }
    g
}

/// A gain map JPEG's own records, under every choice: the container directory in the first image's XMP, the second
/// image's gain map XMP, the ISO 21496-1 records and the MPF index.
pub(crate) const GAIN_MAP: &[&str] = &[
    "MPF",
    "ISO21496",
    "Xmp.Container:Directory",
    "Xmp.Container:Item",
    "Xmp.Item:Length",
    "Xmp.Item:Mime",
    "Xmp.Item:Semantic",
    "Xmp.hdrgm:Version",
    "GainMap.ISO21496",
    "GainMap.Xmp.hdrgm:Version",
    "GainMap.Xmp.hdrgm:BaseRenditionIsHDR",
    "GainMap.Xmp.hdrgm:GainMapMin",
    "GainMap.Xmp.hdrgm:GainMapMax",
    "GainMap.Xmp.hdrgm:Gamma",
    "GainMap.Xmp.hdrgm:OffsetSDR",
    "GainMap.Xmp.hdrgm:OffsetHDR",
    "GainMap.Xmp.hdrgm:HDRCapacityMin",
    "GainMap.Xmp.hdrgm:HDRCapacityMax",
    "GainMap.Xmp.HDRGainMap:HDRGainMapVersion",
    "GainMap.Xmp.HDRGainMap:HDRGainMapHeadroom",
    "GainMap.Xmp.HDRToneMap:Version",
    "GainMap.Xmp.HDRToneMap:BaseHeadroom",
    "GainMap.Xmp.HDRToneMap:AlternateHeadroom",
    "GainMap.Xmp.HDRToneMap:BaseOffset",
    "GainMap.Xmp.HDRToneMap:AlternateOffset",
    "GainMap.Xmp.HDRToneMap:BaseColorIsWorkingColor",
    "GainMap.Xmp.HDRToneMap:ChannelMetadata",
    "GainMap.Xmp.HDRToneMap:GainMapMin",
    "GainMap.Xmp.HDRToneMap:GainMapMax",
    "GainMap.Xmp.HDRToneMap:Gamma",
    "GainMap.Xmp.apdi:AuxiliaryImageType",
    "GainMap.Xmp.apdi:NativeFormat",
    "GainMap.Xmp.apdi:StoredFormat",
];

/// The technical records a format carries whatever the metadata: colour (ICC, cICP, colr), gain map data. A JPEG
/// XL's profile is inside its codestream, which the walker doesn't read.
pub(crate) fn technical(k: Kind) -> &'static [&'static str] {
    match k {
        Kind::Jpeg | Kind::Png | Kind::Tiff | Kind::Psd | Kind::Webp => &["ICC"],
        Kind::GainMapJpeg => &["ICC"],
        Kind::PngPq => &["cICP"],
        Kind::AvifGainMap => &["colr nclx", "item tmap"],
        Kind::JxlGainMap => &["jhgm"],
        _ => &[],
    }
}

/// The fields of an export of the rich (or raw) photo carrying `groups`. `preset`: written by one of the five choices,
/// whose own rules for OpenEXR, Render to DNG and the Original / DNG packet are pinned as they are; otherwise a custom
/// selection, which writes its groups and nothing else.
pub(crate) fn assemble(k: Kind, groups: &[G], preset: bool) -> BTreeSet<String> {
    let has = |g: G| groups.contains(&g);
    let (mut exif, mut xmp, mut exr): (Vec<&str>, Vec<&str>, Vec<&str>) = (vec![], vec![], vec![]);
    for g in groups {
        let [e, x, r] = group_fields(*g);
        exif.extend(e);
        xmp.extend(x);
        exr.extend(r);
    }
    if !preset && has(G::PersonKeywords) && !has(G::Keywords) {
        // people alone: no other keyword, also not as a level of a person's path
        xmp.retain(|f| !matches!(*f, "Kw.People" | "HKw.People|Anna Müller"));
        xmp.push("HKw.Anna Müller");
    }
    // the choices that describe the photo say it is upright
    let described = preset && has(G::TitleCaption);
    if described {
        exif.push("Exif.IFD0.Orientation");
        xmp.push("Xmp.tiff:Orientation");
    }
    if !exif.is_empty() {
        exif.push("Exif.Photo.ExifVersion");
    }
    let mut out: BTreeSet<String> = technical(k).iter().map(|s| s.to_string()).collect();
    let mut add = |v: &[&str]| out.extend(v.iter().map(|s| s.to_string()));
    match k {
        Kind::Jpeg | Kind::Png | Kind::Psd | Kind::Webp | Kind::Tiff | Kind::Jxl | Kind::GainMapJpeg | Kind::JxlGainMap | Kind::PngPq => {
            add(&exif);
            add(&xmp);
            if k == Kind::GainMapJpeg {
                add(GAIN_MAP);
            }
        }
        // Exif only: no XMP in AVIF
        Kind::Avif | Kind::AvifGainMap => add(&exif),
        Kind::Exr => {
            add(&exr);
            if preset {
                // the app's name under every choice; the creator only where no copyright notice takes `owner`
                add(&["Exr.software"]);
            } else if has(G::Creator) {
                add(&["Exr.owner"]); // the creator, or the notice that takes its place
            }
        }
        Kind::RenderedDng => {
            // no Exif IFD: the photo's fields in the XMP only, Make and Model in IFD0
            add(&xmp);
            add(&["Exif.IFD0.Orientation", "Exif.IFD0.UniqueCameraModel"]);
            if has(G::Camera) {
                add(&["Exif.IFD0.Make", "Exif.IFD0.Model"]);
            }
            if preset || has(G::Software) {
                add(&["Exif.IFD0.Software"]);
            }
            if preset && xmp.is_empty() {
                add(&["Xmp.xmptk"]); // an empty packet with the toolkit name
            }
        }
        Kind::OriginalSidecar | Kind::RawDng => {
            // the raw fixture states no capture time, lens or exposure
            let raw = |f: &&&str| !(k == Kind::RawDng && (DATES_XMP.contains(f) || EXPOSURE_XMP.contains(f) || f.starts_with("Xmp.exifEX:Lens")));
            if preset {
                // current behaviour, not a statement of intent: the app's name and the develop settings always, no
                // camera, the flag, label and the library's location under the two "all" choices
                let packet = |f: &&&str| !CAMERA_XMP.contains(f) && !EXPOSURE_XMP.contains(f) && !f.starts_with("Xmp.tiff:Orientation");
                add(&xmp.iter().filter(packet).filter(raw).copied().collect::<Vec<_>>());
                add(&["Xmp.xmptk", "Xmp.xmp:CreatorTool", "Xmp.lc:settings"]);
                if described {
                    add(&["Xmp.xmp:Label", "Xmp.lc:flag"]);
                    if has(G::PlaceNames) {
                        add(&["Xmp.lc:location"]);
                    }
                }
                if k == Kind::RawDng {
                    add(&["Exif.IFD0.UniqueCameraModel", "Exif.IFD0.Orientation", "Exif.IFD0.Software"]);
                    // Make and Model only under a choice that writes the camera
                    if has(G::Camera) {
                        add(&["Exif.IFD0.Make", "Exif.IFD0.Model"]);
                    }
                }
            } else {
                // a custom selection (an Original refuses one): its groups, the label and flag with the rating, the
                // library's location with the place names, the develop settings only when ticked
                add(&xmp.iter().filter(raw).copied().collect::<Vec<_>>());
                let lc = [
                    (G::Rating, "Xmp.xmp:Label"),
                    (G::Rating, "Xmp.lc:flag"),
                    (G::PlaceNames, "Xmp.lc:location"),
                    (G::DevelopSettings, "Xmp.lc:settings"),
                ];
                add(&lc.iter().filter(|(g, _)| has(*g)).map(|(_, f)| *f).collect::<Vec<_>>());
                // the camera's UniqueCameraModel always (the colour depends on it), Make and Model when ticked
                add(&["Exif.IFD0.UniqueCameraModel", "Exif.IFD0.Orientation"]);
                if has(G::Camera) {
                    add(&["Exif.IFD0.Make", "Exif.IFD0.Model"]);
                }
                if has(G::Software) {
                    add(&["Exif.IFD0.Software"]);
                }
            }
        }
    }
    out
}

/// What an export of the rich photo carries today under `m`, Remove Location `loc` and Remove Person Info `person`.
fn expected(k: Kind, m: M, loc: bool, person: bool) -> BTreeSet<String> {
    assemble(k, &preset_groups(m, loc, person), true)
}

pub(crate) fn show(set: &BTreeSet<String>) -> String {
    set.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
}

/// Every format × every choice × both switches: the fields the file carries are exactly today's.
#[test]
fn every_format_writes_what_each_choice_lets_out() {
    let mut f = fixture("fields");
    let mut wrong = Vec::new();
    for k in kinds() {
        for m in [M::All, M::AllExceptCamera, M::Copyright, M::CopyrightContact, M::None] {
            for (loc, person) in [(false, false), (true, false), (false, true), (true, true)] {
                let at = format!("{k:?} {m:?} remove location {loc}, remove person info {person}");
                let id = if k == Kind::RawDng { f.raw } else { f.rich };
                let r = export_photo(&mut f.s, id, &options(k, m, loc, person), 1);
                if k == Kind::OriginalSidecar && loc {
                    // the original holds a position: copying it is refused, whatever the choice
                    let e = r.err().unwrap_or_default();
                    assert!(e.contains("can't remove the location from this original file"), "{at}: {e}");
                    continue;
                }
                let e = r.unwrap_or_else(|e| panic!("{at}: {e}"));
                let got = match k {
                    Kind::OriginalSidecar => {
                        // the file is the original byte for byte under every choice (current behaviour); the
                        // sidecar follows the choice
                        assert!(e.contents().unwrap() == f.source, "{at}: the copy differs from the original");
                        fields(&e.sidecars.iter().find(|(x, _)| *x == "xmp").expect("a sidecar").1)
                    }
                    _ => fields(&e.contents().unwrap()),
                };
                let want = expected(k, m, loc, person);
                if got != want {
                    let extra: BTreeSet<_> = got.difference(&want).cloned().collect();
                    let missing: BTreeSet<_> = want.difference(&got).cloned().collect();
                    wrong.push(format!("{at}\n    appeared: {}\n    missing:  {}", show(&extra), show(&missing)));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{} exports differ from the baseline:\n{}", wrong.len(), wrong.join("\n"));
}

fn rationals(v: &Value) -> f64 {
    let r = |i: usize| v.get_f64(i).unwrap_or(f64::NAN);
    r(0) + r(1) / 60.0 + r(2) / 3600.0
}

/// The values themselves, read back from each container: the copyright notice and creator with their non-ASCII
/// letters, the southern and western position with its signs, and no position at all for a photo that has none.
#[test]
fn copyright_creator_and_position_read_back_unchanged() {
    let mut f = fixture("values");
    for k in kinds() {
        for (id, gps) in [(if k == Kind::RawDng { f.raw } else { f.rich }, true), (f.no_gps, false)] {
            if !gps && k == Kind::RawDng {
                continue;
            }
            let at = format!("{k:?}, photo with{} a position", if gps { "" } else { "out" });
            let e = export_photo(&mut f.s, id, &options(k, M::All, false, false), 1).unwrap_or_else(|e| panic!("{at}: {e}"));
            let bytes = if k == Kind::OriginalSidecar { e.sidecars[0].1.clone() } else { e.into_contents().unwrap() };
            if k == Kind::Exr {
                let a = exr_header(&bytes);
                // stored as UTF-8 bytes (the exr crate shows text as Latin-1)
                assert_eq!(a.owner.as_ref().map(|t| t.bytes()), Some(COPYRIGHT.as_bytes()), "{at}");
                let pos = a.latitude.zip(a.longitude);
                match gps {
                    true => {
                        assert!(pos.is_some_and(|(la, lo)| (f64::from(la) - LAT).abs() < 1e-4 && (f64::from(lo) - LON).abs() < 1e-4), "{at}: {pos:?}")
                    }
                    false => assert_eq!(pos, None, "{at}"),
                }
                continue;
            }
            let mut xmp_seen = false;
            let mut gps_seen = 0;
            let mut all = if k == Kind::OriginalSidecar { vec![Block { at: "sidecar".into(), kind: "xmp", bytes }] } else { blocks(&bytes) };
            // a TIFF's or DNG's XMP sits in its IFD0 (tag 700)
            let tagged: Vec<Block> = all
                .iter()
                .filter(|b| b.at == "file")
                .filter_map(|b| match lcc_tiff::Tiff::parse(&b.bytes).ok()?.ifds.first()?.value(700)? {
                    Value::Byte(x) | Value::Undefined(x) => Some(Block { at: "tag 700".into(), kind: "xmp", bytes: x.clone() }),
                    _ => None,
                })
                .collect();
            all.extend(tagged);
            for b in all.iter().filter(|b| !b.at.starts_with("GainMap.")) {
                match b.kind {
                    "xmp" if b.bytes.windows(9).any(|w| w == b"dc:rights") => {
                        xmp_seen = true;
                        let x = String::from_utf8(b.bytes.clone()).expect("UTF-8 XMP");
                        assert!(x.contains(&format!(">{COPYRIGHT}<")) && x.contains(&format!(">{CREATOR}<")), "{at}: {x}");
                        let lat = x
                            .split("exif:GPSLatitude=\"")
                            .nth(1)
                            .or(x.split("<exif:GPSLatitude>").nth(1))
                            .map(|r| r.split(['"', '<']).next().unwrap().to_string());
                        let lon = x
                            .split("exif:GPSLongitude=\"")
                            .nth(1)
                            .or(x.split("<exif:GPSLongitude>").nth(1))
                            .map(|r| r.split(['"', '<']).next().unwrap().to_string());
                        if gps {
                            let deg = |s: &str| {
                                let (num, hemi) = s.split_at(s.len() - 1);
                                let (d, m) = num.split_once(',').unwrap();
                                let v = d.parse::<f64>().unwrap() + m.parse::<f64>().unwrap() / 60.0;
                                if matches!(hemi, "S" | "W") { -v } else { v }
                            };
                            let (la, lo) = (deg(&lat.clone().expect("XMP latitude")), deg(&lon.clone().expect("XMP longitude")));
                            assert!((la - LAT).abs() < 1e-6 && (lo - LON).abs() < 1e-6, "{at}: XMP position {la}, {lo}");
                            gps_seen += 1;
                        } else {
                            assert_eq!((lat, lon), (None, None), "{at}: a position in the XMP");
                        }
                    }
                    "tiff" => {
                        let t = lcc_tiff::Tiff::parse(&b.bytes).unwrap();
                        let ifd0 = &t.ifds[0];
                        if k != Kind::RenderedDng && k != Kind::RawDng {
                            let raw = |tag| match ifd0.value(tag) {
                                Some(Value::Ascii(s)) => s.clone(),
                                other => format!("{other:?}"),
                            };
                            assert_eq!((raw(33432), raw(315)), (COPYRIGHT.to_string(), CREATOR.to_string()), "{at}: Exif copyright and artist");
                        }
                        match (&ifd0.gps, gps) {
                            (Some(g), true) => {
                                let sign = |tag: u16, neg: &str| if ifd0_ref(g, tag) == neg { -1.0 } else { 1.0 };
                                let la = sign(1, "S") * rationals(g.value(2).unwrap());
                                let lo = sign(3, "W") * rationals(g.value(4).unwrap());
                                assert!((la - LAT).abs() < 1e-6 && (lo - LON).abs() < 1e-6, "{at}: Exif position {la}, {lo}");
                                gps_seen += 1;
                            }
                            // a DNG keeps the position in its XMP only
                            (None, false) => {}
                            (None, true) if matches!(k, Kind::RenderedDng | Kind::RawDng) => {}
                            (g, _) => panic!("{at}: GPS IFD {:?} with a position {gps}", g.is_some()),
                        }
                    }
                    _ => {}
                }
            }
            assert!(xmp_seen || matches!(k, Kind::Avif | Kind::AvifGainMap), "{at}: no XMP with the copyright");
            let want = if !gps {
                0
            } else {
                match k {
                    Kind::Avif | Kind::AvifGainMap => 1,
                    Kind::RenderedDng | Kind::RawDng | Kind::OriginalSidecar => 1,
                    _ => 2,
                }
            };
            assert_eq!(gps_seen, want, "{at}: containers with the position");
        }
    }
}

fn ifd0_ref(g: &lcc_tiff::Ifd, tag: u16) -> String {
    match g.value(tag) {
        Some(Value::Ascii(s)) => s.trim_end_matches('\0').to_string(),
        _ => String::new(),
    }
}

/// Stored export settings (a preset, Export with Previous) load as today: each of the five choices, both switches,
/// missing and null keys (the defaults: All, both off), and values that can't be read, which fail closed (no metadata,
/// both switches on) when read leniently and are refused when about to export.
#[test]
fn stored_export_settings_load_as_before() {
    let load = |v: serde_json::Value| {
        let o = ExportOptions::from_json(&v);
        (o.metadata, o.remove_location, o.remove_person_info)
    };
    for (name, m) in [
        ("all", M::All),
        ("allExceptCamera", M::AllExceptCamera),
        ("copyright", M::Copyright),
        ("copyrightContact", M::CopyrightContact),
        ("none", M::None),
    ] {
        for (loc, person) in [(false, false), (true, false), (false, true), (true, true)] {
            let v = json!({"format": "jpeg", "metadata": name, "removeLocation": loc, "removePersonInfo": person});
            assert_eq!(load(v.clone()), (m, loc, person), "{v}");
            assert!(ExportOptions::from_params(&v).is_ok(), "{v}");
            // written back as read
            let back = ExportOptions::from_json(&v).to_json();
            assert_eq!(back["metadata"], json!(name), "{back}");
        }
    }
    assert_eq!(load(json!({"format": "jpeg"})), (M::All, false, false), "missing keys");
    assert_eq!(load(json!({"metadata": null, "removeLocation": null, "removePersonInfo": null})), (M::All, false, false), "null keys");
    for unreadable in [json!("customV9"), json!("everything"), json!(3), json!(["copyright"])] {
        assert_eq!(load(json!({"metadata": unreadable})).0, M::None, "{unreadable}: read leniently");
        assert!(ExportOptions::from_params(&json!({"metadata": unreadable})).is_err(), "{unreadable}: about to export");
    }
    // the custom choice in any case, as the other choices are read
    for custom in ["Custom", "CUSTOM"] {
        assert_eq!(load(json!({"metadata": custom, "metadataFields": []})).0, M::Custom, "{custom}");
    }
    assert_eq!(load(json!({"removeLocation": "yes", "removePersonInfo": 1})), (M::All, true, true), "unreadable switches");
    // a key this version doesn't know: dropped from stored settings, refused from a caller
    let future = json!({"format": "jpeg", "metadata": "copyright", "futureOption": ["copyright", "gps"]});
    assert!(ExportOptions::known_keys_only(&future).get("futureOption").is_none());
    assert!(ExportOptions::from_params(&future).is_err());
    // the groups of a custom selection beside one of the other choices: refused from a caller
    assert!(ExportOptions::from_params(&json!({"format": "jpeg", "metadata": "copyright", "metadataFields": ["copyright", "gps"]})).is_err());
    // a stored preset with an unknown choice: listed, but its export is refused rather than run with another choice
    let mut s = Session::new();
    s.export_presets.push(crate::export::ExportPreset {
        name: "Future".into(),
        params: json!({"format": "jpeg", "metadata": "customV9"}),
        unmapped: vec![],
        group: String::new(),
    });
    let p = s.export_params(&json!({"preset": "Future"})).unwrap();
    assert!(ExportOptions::from_params(&p).is_err(), "{p}");
}
