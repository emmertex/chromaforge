//! Update DNG on a camera's layout, which the other tests (on this crate's own writer, the raw in IFD0) never reach:
//! IFD0 a small RGB thumbnail, the raw in `SubIFDs` entry 0, the camera's own JPEG preview in entry 1, an Exif
//! directory with a maker note. What the rewrite must keep (every sub-directory that isn't a preview of ours, in its
//! order, its bytes where they were) and what it must refuse (a `SubIFDs` list it couldn't read whole, more entries
//! than it reads) is pinned here, in both byte orders and in BigTIFF.

use super::*;
use crate::dngwrite::{DngCompression, DngWriteOptions, write_dng};
use crate::{BlackLevel, OpcodeLists, RawData, RawFormat, RawImage, Rect};
use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};

const XMP: &[u8] = b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"/></x:xmpmeta>";
/// Where the out-of-line value of the maker note's `Lens` entry is, counted from the embedded TIFF header (not the file).
const NOTE_LENS_AT: u32 = 0x30;
const NOTE_LENS: &[u8] = b"AF-S FIXTURE 50mm\0";

/// The camera's maker note in Nikon's type 3 layout: `Nikon\0`, a version, then a TIFF structure of its own whose directory
/// offsets count from its embedded header (here the note's byte 10), so the note is valid only where its bytes stay. The
/// fixture has a version entry (inline) and a `Lens` entry whose value sits out of line, at an offset relative to the header.
fn maker_note() -> Vec<u8> {
    let mut n = b"Nikon\0\x02\x10\0\0".to_vec();
    let mut tiff = b"II*\0\x08\0\0\0".to_vec();
    tiff.extend_from_slice(&2u16.to_le_bytes());
    // version, UNDEFINED x 4, inline
    tiff.extend_from_slice(&[1, 0, 7, 0, 4, 0, 0, 0, b'0', b'2', b'1', b'0']);
    // lens, ASCII, out of line at NOTE_LENS_AT from the embedded header
    tiff.extend_from_slice(&[0x84, 0, 2, 0]);
    tiff.extend_from_slice(&(NOTE_LENS.len() as u32).to_le_bytes());
    tiff.extend_from_slice(&NOTE_LENS_AT.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff.resize(NOTE_LENS_AT as usize, 0);
    tiff.extend_from_slice(NOTE_LENS);
    n.extend_from_slice(&tiff);
    n
}

/// What a camera's embedded maker-note TIFF says: its lens string, read by the embedded offsets (`None` when the structure
/// does not read).
fn note_lens(note: &[u8]) -> Option<String> {
    let embedded = lcc_tiff::Tiff::parse(note.get(10..)?).ok()?;
    embedded.ifds.first()?.string(0x84)
}

/// A camera's XMP packet: padded with spaces to a fixed size as cameras and Adobe's packet writers do, so a smaller packet
/// fits in its place, and holding a camera serial that a rewrite must not leave behind.
const CAMERA_SERIAL: &str = "CAMERA-SERIAL-7731842";
fn camera_xmp() -> Vec<u8> {
    let mut x = format!(
        "<?xpacket begin=\"\u{feff}\" id=\"W5M0MpCehiHzreSzNTczkc9d\"?><x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\"><rdf:Description rdf:about=\"\" xmlns:aux=\"http://ns.adobe.com/exif/1.0/aux/\" aux:SerialNumber=\"{CAMERA_SERIAL}\"/></rdf:RDF></x:xmpmeta>"
    )
    .into_bytes();
    x.resize(2000, b' ');
    x.extend_from_slice(b"<?xpacket end=\"w\"?>");
    x
}
/// The layouts: (byte order, BigTIFF).
const LAYOUTS: [(ByteOrder, bool); 3] = [(ByteOrder::Little, false), (ByteOrder::Big, false), (ByteOrder::Little, true)];

fn jpeg(w: u16, h: u16) -> Vec<u8> {
    let rgb: Vec<u8> = (0..usize::from(w) * usize::from(h) * 3).map(|i| (i % 241) as u8).collect();
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, 85).encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb).expect("encodes");
    out
}

/// The 16 × 12 raw every fixture holds: a Bayer mosaic (RGGB at the sensor origin) with an active area inside the frame
/// (the CFAPattern, CFARepeatPatternDim, ActiveArea and DefaultCrop tags of a camera's raw) rather than a mono LinearRaw.
fn raw_image() -> RawImage {
    let (w, h) = (16usize, 12usize);
    RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16((0..w * h).map(|i| (i * 53 % 4000) as u16).collect()),
        cfa: crate::Cfa::bayer("RGGB"),
        bits: 12,
        black: BlackLevel::uniform(64.0),
        white: vec![4095.0],
        active_area: Rect::new(2, 2, 12, 8),
        crop: Rect::new(1, 1, 10, 6),
        orientation: lcc_geom::Orientation::Normal,
        color: crate::ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: Default::default(),
        lens_metadata: Default::default(),
    }
}

/// Tags that describe the file as a whole: a camera stores them in IFD0, not in the raw's directory.
const FILE_TAGS: [u16; 6] = [t::DNG_VERSION, t::DNG_BACKWARD_VERSION, t::UNIQUE_CAMERA_MODEL, t::ORIENTATION, t::MAKE, t::MODEL];

/// The raw's directory and its strip: this crate's writer's raw IFD (so the decoder reads it as it reads that one),
/// moved to a sub-directory, with what describes the file left to IFD0.
fn raw_directory(order: ByteOrder) -> (IfdBuilder, Vec<u8>) {
    let src = write_dng(&raw_image(), &DngWriteOptions { compression: DngCompression::Uncompressed, order, ..Default::default() }).expect("writes");
    let tiff = Tiff::parse(&src).expect("parses");
    let ifd = tiff.ifds.first().expect("IFD0");
    let (offsets, counts) = (ifd.u64s(t::STRIP_OFFSETS).expect("strips"), ifd.u64s(t::STRIP_BYTE_COUNTS).expect("counts"));
    let mut strip = Vec::new();
    for (o, c) in offsets.iter().zip(&counts) {
        strip.extend_from_slice(&src[*o as usize..(*o + *c) as usize]);
    }
    let skip = [t::STRIP_OFFSETS, t::STRIP_BYTE_COUNTS, t::ROWS_PER_STRIP, t::XMP, t::SUB_IFDS, t::EXIF_IFD, t::SOFTWARE];
    let mut raw = IfdBuilder::new();
    for e in ifd.entries.iter().filter(|e| !skip.contains(&e.tag) && !FILE_TAGS.contains(&e.tag)) {
        raw.set(e.tag, e.value.clone());
    }
    raw.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![0]));
    raw.set_image(ImageData::Strips { rows_per_strip: 12, strips: vec![strip.clone()] });
    (raw, strip)
}

/// The camera's JPEG preview directory (named by the camera, not by this app).
fn camera_preview(jpeg: &[u8], w: u32, h: u32) -> IfdBuilder {
    let mut p = IfdBuilder::new();
    p.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]))
        .set(t::IMAGE_WIDTH, Value::Long(vec![w]))
        .set(t::IMAGE_LENGTH, Value::Long(vec![h]))
        .set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]))
        .set(t::COMPRESSION, Value::Short(vec![t::compression::JPEG]))
        .set(t::PHOTOMETRIC, Value::Short(vec![t::photometric::YCBCR]))
        .set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]))
        .set(t::PLANAR_CONFIGURATION, Value::Short(vec![1]))
        .set(PREVIEW_APPLICATION_NAME, Value::Ascii("Fixture Camera".into()))
        .set(t::PREVIEW_COLOR_SPACE, Value::Long(vec![2]));
    p.set_image(ImageData::Strips { rows_per_strip: h, strips: vec![jpeg.to_vec()] });
    p
}

/// A camera DNG: IFD0 an 8 × 6 RGB thumbnail with the file's tags, an XMP packet and an Exif directory holding a
/// maker note; `SubIFDs` = the raw, the camera's preview, then `extra` small reduced-resolution directories. With
/// `raw_named_ours`, the raw's directory also carries this app's `PreviewApplicationName` (a full-resolution image is
/// still not a preview).
fn camera_dng(order: ByteOrder, big: bool, extra: usize, raw_named_ours: bool) -> Vec<u8> {
    camera_dng_with(order, big, extra, raw_named_ours, 0, |_| {})
}

/// [`camera_dng`] with `ours` previews of this app's making (a full-size JPEG each, named by this app) after the camera's, and
/// `tweak` applied to the raw's directory before the file is written (more entries, say).
fn camera_dng_with(order: ByteOrder, big: bool, extra: usize, raw_named_ours: bool, ours: usize, tweak: impl FnOnce(&mut IfdBuilder)) -> Vec<u8> {
    camera_dng_located(order, big, extra, raw_named_ours, ours, tweak, false)
}

/// The camera's GPS directory of [`camera_dng_located`]: 51° 30' N, 0° 7' 30" W at 35 m, with a distinctive date stamp.
const CAMERA_GPS_DATE: &str = "2019:09:09";

/// [`camera_dng_with`], with the camera's GPS directory when `gps`.
fn camera_dng_located(
    order: ByteOrder,
    big: bool,
    extra: usize,
    raw_named_ours: bool,
    ours: usize,
    tweak: impl FnOnce(&mut IfdBuilder),
    gps: bool,
) -> Vec<u8> {
    let (mut raw, _) = raw_directory(order);
    tweak(&mut raw);
    if raw_named_ours {
        raw.set(PREVIEW_APPLICATION_NAME, Value::Ascii(lcc_brand::DISPLAY_NAME.into()));
    }
    let src = write_dng(&raw_image(), &DngWriteOptions { compression: DngCompression::Uncompressed, order, ..Default::default() }).expect("writes");
    let src = Tiff::parse(&src).expect("parses");
    let mut ifd0 = IfdBuilder::new();
    for e in src.ifds[0].entries.iter().filter(|e| FILE_TAGS.contains(&e.tag)) {
        ifd0.set(e.tag, e.value.clone());
    }
    ifd0.set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]))
        .set(t::IMAGE_WIDTH, Value::Long(vec![8]))
        .set(t::IMAGE_LENGTH, Value::Long(vec![6]))
        .set(t::BITS_PER_SAMPLE, Value::Short(vec![8, 8, 8]))
        .set(t::COMPRESSION, Value::Short(vec![1]))
        .set(t::PHOTOMETRIC, Value::Short(vec![2]))
        .set(t::SAMPLES_PER_PIXEL, Value::Short(vec![3]))
        .set(t::PLANAR_CONFIGURATION, Value::Short(vec![1]))
        .set(t::MAKE, Value::Ascii("Fixture".into()))
        .set(t::MODEL, Value::Ascii("Camera One".into()))
        .set(t::SOFTWARE, Value::Ascii("Fixture Camera Firmware 1.00".into()))
        .set(t::XMP, Value::Byte(camera_xmp()));
    ifd0.set_image(ImageData::Strips { rows_per_strip: 6, strips: vec![(0..8 * 6 * 3).map(|i| (i * 7 % 256) as u8).collect()] });
    ifd0.set_child(
        t::EXIF_IFD,
        IfdBuilder::new().with(t::DATE_TIME_ORIGINAL, Value::Ascii("2026:01:01 10:00:00".into())).with(t::MAKER_NOTE, Value::Undefined(maker_note())),
    );
    if gps {
        let mut g = IfdBuilder::new();
        g.set(t::GPS_VERSION_ID, Value::Byte(vec![2, 3, 0, 0]))
            .set(t::GPS_LATITUDE_REF, Value::Ascii("N".into()))
            .set(t::GPS_LATITUDE, Value::Rational(vec![(51, 1), (30, 1), (0, 1)]))
            .set(t::GPS_LONGITUDE_REF, Value::Ascii("W".into()))
            .set(t::GPS_LONGITUDE, Value::Rational(vec![(0, 1), (7, 1), (30, 1)]))
            .set(t::GPS_ALTITUDE, Value::Rational(vec![(35, 1)]))
            .set(t::GPS_DATE_STAMP, Value::Ascii(CAMERA_GPS_DATE.into()));
        ifd0.set_child(t::GPS_IFD, g);
    }
    ifd0.add_sub_ifd(raw).add_sub_ifd(camera_preview(&jpeg(24, 18), 24, 18));
    for _ in 0..ours {
        let mut ours = camera_preview(&jpeg(24, 18), 24, 18);
        ours.set(PREVIEW_APPLICATION_NAME, Value::Ascii(lcc_brand::DISPLAY_NAME.into()));
        ifd0.add_sub_ifd(ours);
    }
    for i in 0..extra {
        let mut small = IfdBuilder::new();
        small
            .set(t::NEW_SUBFILE_TYPE, Value::Long(vec![1]))
            .set(t::IMAGE_WIDTH, Value::Long(vec![i as u32 + 1]))
            .set(t::IMAGE_LENGTH, Value::Long(vec![1]));
        ifd0.add_sub_ifd(small);
    }
    TiffWriter::new(order, big).write(&[ifd0]).expect("writes")
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn pixels(file: &[u8]) -> Vec<u16> {
    match crate::decode(file).expect("decodes").data {
        RawData::U16(v) => v,
        other => panic!("unexpected data {other:?}"),
    }
}

/// The file's `SubIFDs` list, by offset.
fn sub_offsets(file: &[u8]) -> Vec<u64> {
    Tiff::parse(file).expect("parses").ifds[0].sub_ifds.iter().map(|s| s.offset).collect()
}

/// The bytes of each strip of `ifd` in `file`.
fn strips<'a>(file: &'a [u8], ifd: &Ifd) -> Vec<&'a [u8]> {
    let (o, c) = (ifd.u64s(t::STRIP_OFFSETS).expect("strips"), ifd.u64s(t::STRIP_BYTE_COUNTS).expect("counts"));
    o.iter().zip(&c).map(|(o, c)| file.get(*o as usize..(*o + *c) as usize).expect("strip inside the file")).collect()
}

/// The `SubIFDs` entry of IFD0: (position of its count field, position of its offsets).
fn sub_ifds_entry(file: &[u8], order: ByteOrder, big: bool) -> (usize, usize) {
    let l = Layout { order, big };
    let ifd0 = l.read_offset(file, l.header_offset_at()).expect("IFD0") as usize;
    let n = l.directory_count(file, ifd0).expect("entries");
    let at = (0..n).map(|i| ifd0 + l.count_len() + i * l.entry_len()).find(|&p| order.read_u16(file, p) == Some(t::SUB_IFDS)).expect("SubIFDs");
    let count =
        usize::try_from(if big { order.read_u64(file, at + 4) } else { order.read_u32(file, at + 4).map(u64::from) }.expect("count")).expect("count");
    let elem = if big { 8 } else { 4 };
    let list = if count * elem <= l.inline() { at + l.value_at() } else { l.read_offset(file, at + l.value_at()).expect("list") as usize };
    (at + 4, list)
}

/// The raw stays the first sub-directory and the camera's preview the second, both by their offset and byte for
/// byte, through two updates; only the preview of ours is replaced. The thumbnail, the Exif directory's maker note
/// and the decoded raw are unchanged.
#[test]
fn a_camera_layout_dng_keeps_its_raw_and_camera_preview_through_two_updates() {
    for (order, big) in LAYOUTS {
        let what = format!("{order:?}, BigTIFF {big}");
        let original = camera_dng(order, big, 0, false);
        check(&original).unwrap_or_else(|e| panic!("{what}: fixture refused: {e}"));
        let before = Tiff::parse(&original).expect("parses");
        let (raw, camera) = (&before.ifds[0].sub_ifds[0], &before.ifds[0].sub_ifds[1]);
        let RawData::U16(want) = raw_image().data else { panic!("16-bit fixture") };
        assert_eq!(pixels(&original), want, "{what}: fixture: the raw sub-directory is the one decoded");
        let kept = [raw.offset, camera.offset];
        let (raw_strips, camera_strips, thumb) = (strips(&original, raw), strips(&original, camera), strips(&original, &before.ifds[0]));
        let note = before.ifds[0].exif.as_deref().and_then(|e| e.get(t::MAKER_NOTE)).expect("maker note").offset as usize;
        let note_bytes = maker_note();
        assert_eq!(original.get(note..note + note_bytes.len()), Some(&note_bytes[..]), "{what}: fixture");
        assert_eq!(note_lens(&note_bytes).as_deref(), Some("AF-S FIXTURE 50mm"), "{what}: fixture: the note's own offsets read");
        let decoded = crate::decode(&original).expect("decodes");
        assert!(
            decoded.cfa.as_ref().is_some_and(|c| c.is_bayer()) && decoded.active_area == Rect::new(2, 2, 12, 8),
            "{what}: fixture: a CFA camera raw"
        );
        assert!(contains(&original, CAMERA_SERIAL.as_bytes()), "{what}: fixture: the camera's XMP names a serial number");

        let mut file = original.clone();
        for (round, edge) in [(1, 32u16), (2, 48)] {
            let done = update(&file, &jpeg(edge, edge * 3 / 4), XMP).unwrap_or_else(|e| panic!("{what}, update {round}: {e}"));
            assert_eq!(done.replaced_previews, round - 1, "{what}, update {round}");
            file = done.bytes;
            let after = Tiff::parse(&file).expect("parses");
            let list = sub_offsets(&file);
            assert_eq!(list.get(..2), Some(&kept[..]), "{what}, update {round}: the raw and the camera preview stay first, in order");
            assert_eq!(list.len(), 3, "{what}, update {round}: one preview of ours added, the earlier one dropped");
            assert!(is_ours(&after.ifds[0].sub_ifds[2]), "{what}, update {round}: the last one is ours");
            assert_eq!(after.ifds[0].sub_ifds[2].u32(t::IMAGE_WIDTH), Some(u32::from(edge)));
            assert_eq!(strips(&file, &after.ifds[0].sub_ifds[0]), raw_strips, "{what}, update {round}: the raw's bytes");
            assert_eq!(strips(&file, &after.ifds[0].sub_ifds[1]), camera_strips, "{what}, update {round}: the camera preview's bytes");
            assert_eq!(strips(&file, &after.ifds[0]), thumb, "{what}, update {round}: the thumbnail");
            assert_eq!(file.get(note..note + note_bytes.len()), Some(&note_bytes[..]), "{what}, update {round}: the maker note, in place");
            assert_eq!(
                note_lens(&file[note..note + note_bytes.len()]).as_deref(),
                Some("AF-S FIXTURE 50mm"),
                "{what}, update {round}: the maker note's own offsets still read"
            );
            assert!(!contains(&file, CAMERA_SERIAL.as_bytes()), "{what}, update {round}: the camera's replaced XMP is not left behind");
            assert_eq!(crate::decode(&file).expect("decodes").cfa, decoded.cfa, "{what}, update {round}: the CFA");
            assert_eq!(pixels(&file), pixels(&original), "{what}, update {round}: the raw decodes the same");
            assert_eq!(after.ifds[0].bytes(t::XMP), Some(XMP));
        }
    }
}

/// A `SubIFDs` list holding a directory the reader couldn't read (past the end of the file, or cut short there) is
/// refused: pairing the list with what was read would drop it, or take another directory's place for it.
#[test]
fn a_subifd_the_reader_could_not_read_is_refused() {
    for (order, big) in LAYOUTS {
        let original = camera_dng(order, big, 0, false);
        let (_, list) = sub_ifds_entry(&original, order, big);
        let elem = if big { 8 } else { 4 };
        for (which, bad) in
            [(0usize, original.len() as u64 + 64), (1, original.len() as u64 + 64), (0, original.len() as u64 - 1), (1, original.len() as u64 - 1)]
        {
            let what = format!("{order:?}, BigTIFF {big}: entry {which} -> {bad}");
            let mut file = original.clone();
            let mut v = Vec::new();
            Layout { order, big }.put_offset(&mut v, bad).expect("offset");
            file[list + which * elem..list + (which + 1) * elem].copy_from_slice(&v);
            assert_eq!(Tiff::parse(&file).expect("parses").ifds[0].sub_ifds.len(), 1, "{what}: fixture: the reader drops it");
            match update(&file, &jpeg(32, 24), XMP) {
                Err(e) => assert!(e.to_string().contains("SubIFDs"), "{what}: {e}"),
                Ok(d) => panic!("{what}: updated, SubIFDs now {:?}", sub_offsets(&d.bytes)),
            }
        }
    }
}

/// The `SubIFDs` cap, 64 entries: at it and just below, the update keeps every one; just above, it is refused. The
/// update adds its preview to the list, so a file at the cap comes out with 65 and its next update is refused (as
/// it is today; pinned so a change to it is a decision). A hostile count is an error, never an overflow.
#[test]
fn the_subifd_count_cap_is_sixty_four() {
    for (order, big) in LAYOUTS {
        for n in [MAX_SUB_IFDS - 1, MAX_SUB_IFDS] {
            let what = format!("{order:?}, BigTIFF {big}: {n} SubIFDs");
            let file = camera_dng(order, big, n - 2, false);
            let before = sub_offsets(&file);
            assert_eq!(before.len(), n, "{what}: fixture");
            let done = update(&file, &jpeg(32, 24), XMP).unwrap_or_else(|e| panic!("{what}: {e}"));
            let after = sub_offsets(&done.bytes);
            assert_eq!(after.get(..n), Some(&before[..]), "{what}: every one kept, in order");
            assert_eq!(after.len(), n + 1, "{what}");
            let again = update(&done.bytes, &jpeg(32, 24), XMP);
            if n == MAX_SUB_IFDS {
                assert!(again.is_err_and(|e| e.to_string().contains("SubIFDs")), "{what}: the second update sees 65");
            } else {
                assert_eq!(again.map(|d| sub_offsets(&d.bytes).len()).ok(), Some(MAX_SUB_IFDS), "{what}: ours replaced");
            }
        }
        let what = format!("{order:?}, BigTIFF {big}: {} SubIFDs", MAX_SUB_IFDS + 1);
        let file = camera_dng(order, big, MAX_SUB_IFDS - 1, false);
        assert_eq!(sub_offsets(&file).len(), MAX_SUB_IFDS + 1, "{what}: fixture");
        assert!(update(&file, &jpeg(32, 24), XMP).is_err_and(|e| e.to_string().contains("SubIFDs")), "{what}");
        // hostile counts on the entry itself: zero, past the cap, and the largest the field holds
        let base = camera_dng(order, big, 0, false);
        let (count_at, _) = sub_ifds_entry(&base, order, big);
        let max = if big { u64::MAX } else { u64::from(u32::MAX) };
        for count in [0, MAX_SUB_IFDS as u64 + 1, max / 8 + 1, max] {
            let mut file = base.clone();
            if big {
                file[count_at..count_at + 8].copy_from_slice(&match order {
                    ByteOrder::Little => count.to_le_bytes(),
                    ByteOrder::Big => count.to_be_bytes(),
                });
            } else {
                let c = u32::try_from(count).expect("fits");
                file[count_at..count_at + 4].copy_from_slice(&match order {
                    ByteOrder::Little => c.to_le_bytes(),
                    ByteOrder::Big => c.to_be_bytes(),
                });
            }
            assert!(update(&file, &jpeg(32, 24), XMP).is_err(), "{order:?}, BigTIFF {big}: a SubIFDs count of {count}");
        }
    }
}

/// Only a reduced-resolution image (`NewSubFileType` 1) named by this app is a preview of ours: a full-resolution raw
/// carrying the same name is kept, decoded the same, and nothing is counted as replaced.
#[test]
fn a_raw_named_by_this_app_is_not_taken_for_its_preview() {
    for (order, big) in LAYOUTS {
        let what = format!("{order:?}, BigTIFF {big}");
        let original = camera_dng(order, big, 0, true);
        let before = sub_offsets(&original);
        let done = update(&original, &jpeg(32, 24), XMP).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(done.replaced_previews, 0, "{what}");
        assert_eq!(sub_offsets(&done.bytes).get(..2), Some(&before[..]), "{what}: the raw and the camera preview kept");
        assert_eq!(pixels(&done.bytes), pixels(&original), "{what}");
    }
}

/// `n` more entries in the raw's directory: private tags with a text value too long to sit in the entry, so each holds
/// out-of-line bytes the update must leave where they are.
fn with_filler(n: usize) -> impl FnOnce(&mut IfdBuilder) {
    move |raw: &mut IfdBuilder| {
        for i in 0..n {
            raw.set(40_000 + i as u16, Value::Ascii(format!("filler value {i:05}")));
        }
    }
}

/// The directory of the raw (sub-directory 0) and its out-of-line values, as byte ranges.
fn raw_directory_spans(file: &[u8], l: Layout) -> (Option<Span>, Vec<Span>) {
    let tiff = Tiff::parse(file).expect("parses");
    let raw = &tiff.ifds[0].sub_ifds[0];
    (directory_slot(file, l, raw.offset), stored_values(file, l, raw.offset).into_iter().map(|(_, s)| s).collect())
}

/// How many entries the raw's directory of a camera fixture has before any filler.
fn raw_entries_without_filler(order: ByteOrder, big: bool) -> usize {
    Tiff::parse(&camera_dng(order, big, 0, false)).expect("parses").ifds[0].sub_ifds[0].entries.len()
}

/// The protected set covers a directory as large as the reader parses (8192 entries, `lcc_tiff::DEFAULT_MAX_ENTRIES`), not only
/// the 1024 an IFD0 may have here: a sub-directory of 1023 to 8192 entries (the raw's, in a camera layout) is protected with
/// every out-of-line value in it, the update leaves it byte for byte, and a directory past what the reader reads is
/// refused (the SubIFD it names could not be read) rather than left unprotected.
#[test]
fn a_directory_the_reader_parses_is_protected_whole_whatever_its_size() {
    for (order, big) in [(ByteOrder::Little, false), (ByteOrder::Big, true)] {
        let l = Layout { order, big };
        let base = raw_entries_without_filler(order, big);
        let limit = lcc_tiff::DEFAULT_MAX_ENTRIES;
        for total in [MAX_ENTRIES - 1, MAX_ENTRIES, MAX_ENTRIES + 1, 1100, limit - 1, limit] {
            let what = format!("{order:?}, BigTIFF {big}, a directory of {total} entries");
            let file = camera_dng_with(order, big, 0, false, 0, with_filler(total - base));
            let raw = Tiff::parse(&file).expect("parses").ifds[0].sub_ifds[0].clone();
            assert_eq!(raw.entries.len(), total, "{what}: fixture: the reader reads them all");
            let (slot, values) = raw_directory_spans(&file, l);
            let slot = slot.unwrap_or_else(|| panic!("{what}: the directory has a slot"));
            assert_eq!(slot.1 - slot.0, l.directory_len(total), "{what}: the slot is the whole directory");
            assert!(values.len() >= total - base, "{what}: fixture: out-of-line values {}", values.len());
            let tiff = Tiff::parse(&file).expect("parses");
            let spans = protected(&file, &tiff, l);
            let covered = |s: Span| spans.iter().any(|p| p.0 <= s.0 && s.1 <= p.1);
            assert!(covered(slot), "{what}: the directory");
            assert!(values.iter().all(|v| covered(*v)), "{what}: every out-of-line value");
            let done = update(&file, &jpeg(32, 24), XMP).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(untouched(&spans, &file, &done.bytes), "{what}: what the file references is as it was");
            assert_eq!(pixels(&done.bytes), pixels(&file), "{what}: the raw");
        }
        // one past what the reader reads: it takes the first 8192 entries and the rest are never listed, so the file is refused
        // (by `check` too) rather than updated with the values of those entries unguarded
        for total in [limit + 1, limit + 100] {
            let over = camera_dng_with(order, big, 0, false, 0, with_filler(total - base));
            let read = Tiff::parse(&over).expect("parses").ifds[0].sub_ifds[0].entries.len();
            assert_eq!(read, limit, "{order:?}: fixture: the reader cuts a directory of {total} entries at its limit");
            for r in [update(&over, &jpeg(32, 24), XMP).map(|_| ()), check(&over)] {
                assert!(
                    r.is_err_and(|e| e.to_string().contains(&format!("{total} entries"))),
                    "{order:?}: {total} entries refused, not updated around"
                );
            }
        }
    }
}

/// A sub-directory that declares more entries than the file holds after its table starts (a copy cut short, a damaged count)
/// is guarded to its declared end, which is past the file's end, so the file is refused as cut short: the entries the reader
/// could read are not taken for the whole directory.
#[test]
fn a_directory_declaring_more_entries_than_the_file_holds_is_refused() {
    let original = camera_dng(ByteOrder::Little, false, 0, false);
    let raw = Tiff::parse(&original).expect("parses").ifds[0].sub_ifds[0].offset as usize;
    let mut file = original.clone();
    file[raw..raw + 2].copy_from_slice(&4000u16.to_le_bytes());
    assert!(Tiff::parse(&file).is_ok(), "fixture: the reader still reads what is there");
    for r in [update(&file, &jpeg(32, 24), XMP).map(|_| ()), check(&file)] {
        assert!(r.is_err_and(|e| e.to_string().contains("past the end")), "refused as cut short");
    }
}

/// A DNG whose IFD0 has exactly `n` entries (at least 3): `DNGVersion`, an `XMP` packet, a `SubIFDs` list naming one small
/// foreign directory, and `n - 3` private SHORT tags.
fn dng_with_ifd0_entries(n: usize) -> Vec<u8> {
    let mut ifd0 = IfdBuilder::new()
        .with(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]))
        .with(t::XMP, Value::Byte(b"<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">a packet long enough to sit out of line</x:xmpmeta>".to_vec()));
    for i in 0..n - 3 {
        ifd0.set(40_000 + i as u16, Value::Short(vec![i as u16]));
    }
    ifd0.add_sub_ifd(IfdBuilder::new().with(t::NEW_SUBFILE_TYPE, Value::Long(vec![1])).with(t::IMAGE_WIDTH, Value::Long(vec![3])));
    TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).expect("writes")
}

/// The first directory's entry count, 1 to 1024: below and at the limit the file is taken (and, with XMP and SubIFDs entries
/// already there, comes out the same size and can be updated again), above it, and at zero, it is refused with the count.
#[test]
fn the_first_directory_may_have_one_to_a_thousand_and_twenty_four_entries() {
    for n in [3, 4, MAX_ENTRIES - 1, MAX_ENTRIES] {
        let file = dng_with_ifd0_entries(n);
        assert!(check(&file).is_ok(), "{n} entries: {:?}", check(&file));
        let once = update(&file, &jpeg(32, 24), XMP).unwrap_or_else(|e| panic!("{n} entries: {e}"));
        let ifd0 = Tiff::parse(&once.bytes).expect("parses").ifds[0].clone();
        assert_eq!(ifd0.entries.len(), n, "{n} entries: XMP and SubIFDs were there, so none are added");
        assert!(update(&once.bytes, &jpeg(32, 24), XMP).is_ok(), "{n} entries: and again");
    }
    let too_many = dng_with_ifd0_entries(MAX_ENTRIES + 1);
    for r in [check(&too_many), update(&too_many, &jpeg(32, 24), XMP).map(|_| ())] {
        assert!(r.is_err_and(|e| e.to_string().contains("1025 entries")), "one past the limit is refused, with the count");
    }
    // a directory of a single entry (just the DNGVersion) is a directory; none is not
    let one = IfdBuilder::new().with(t::DNG_VERSION, Value::Byte(vec![1, 4, 0, 0]));
    let one = TiffWriter::new(ByteOrder::Little, false).write(&[one]).expect("writes");
    assert!(check(&one).is_ok(), "{:?}", check(&one));
    assert!(update(&one, &jpeg(32, 24), XMP).is_ok());
    let mut none = one.clone();
    let ifd0 = u32::from_le_bytes([none[4], none[5], none[6], none[7]]) as usize;
    none[ifd0..ifd0 + 2].copy_from_slice(&0u16.to_le_bytes());
    assert!(check(&none).is_err_and(|e| e.to_string().contains("0 entries")));
}

/// The protected walk goes 16 directories deep (a child of a child of ...) and no deeper: the directory slot of the one at
/// depth 16 is guarded, the one at 17 is not (the reader's own limit is ten, so a parsed file never gets there; the walk takes a
/// hand-built tree).
#[test]
fn the_protected_walk_stops_at_depth_sixteen() {
    let l = Layout { order: ByteOrder::Little, big: false };
    // directories of one (empty) entry at offsets 64 * depth, so each slot is (64 d, 64 d + 18)
    let mut file = vec![0u8; 64 * 24];
    for d in 1..=20usize {
        file[64 * d..64 * d + 2].copy_from_slice(&1u16.to_le_bytes());
    }
    let slot = |d: usize| (64 * d, 64 * d + 18);
    for via in ["SubIFDs", "Exif"] {
        let mut ifd = Ifd { offset: 64 * 20, ..Ifd::default() };
        for d in (1..20usize).rev() {
            let mut parent = Ifd { offset: 64 * d as u64, ..Ifd::default() };
            if via == "SubIFDs" {
                parent.sub_ifds.push(ifd);
            } else {
                parent.exif = Some(Box::new(ifd));
            }
            ifd = parent;
        }
        let mut ifd0 = Ifd { offset: 0, ..Ifd::default() };
        if via == "SubIFDs" {
            ifd0.sub_ifds.push(ifd);
        } else {
            ifd0.exif = Some(Box::new(ifd));
        }
        let tiff = Tiff { order: ByteOrder::Little, bigtiff: false, ifds: vec![ifd0] };
        let spans = protected(&file, &tiff, l);
        for d in 1..=20usize {
            assert_eq!(spans.contains(&slot(d)), d <= 16, "via {via}: the directory at depth {d}");
        }
    }
}

/// A JPEG of `segments` APPn segments (no body) before a baseline frame header of a 16 × 16 three-component picture.
fn jpeg_with_segments(segments: usize) -> Vec<u8> {
    let mut j = vec![0xFF, 0xD8];
    for _ in 0..segments {
        j.extend_from_slice(&[0xFF, 0xE0, 0x00, 0x02]);
    }
    j.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 8, 0, 16, 0, 16, 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    j
}

/// The frame header is looked for in the first 256 markers: the 256th is found, the 257th is not.
#[test]
fn the_jpeg_frame_is_found_within_two_hundred_and_fifty_six_markers() {
    for (segments, found) in [(0, true), (254, true), (255, true), (256, false), (257, false), (1000, false)] {
        let r = jpeg_frame(&jpeg_with_segments(segments));
        assert_eq!(r.is_ok(), found, "{segments} segments before the frame: {:?}", r.as_ref().map(|f| (f.width, f.height)));
        if let Ok(f) = r {
            assert_eq!((f.width, f.height), (16, 16));
        }
    }
}

/// A preview is three-component and 8-bit: a grey JPEG (one component) is refused, and so is a frame header that says one,
/// two or four components or 12-bit precision, with the one three-component picture of the same kind accepted.
#[test]
fn only_a_three_component_eight_bit_jpeg_is_a_preview() {
    let good = jpeg(16, 12);
    assert!(jpeg_frame(&good).is_ok());
    let sof = good.windows(2).position(|w| w == [0xFF, 0xC0]).expect("a baseline frame header");
    // the layout of the header: marker (2), length (2), precision (1), height (2), width (2), components (1)
    for components in [0u8, 1, 2, 4] {
        let mut j = good.clone();
        j[sof + 9] = components;
        assert!(jpeg_frame(&j).is_err_and(|e| e.to_string().contains("three components")), "{components} components");
    }
    let mut twelve = good.clone();
    twelve[sof + 4] = 12;
    assert!(jpeg_frame(&twelve).is_err(), "12-bit precision");
    let mut grey = Vec::new();
    jpeg_encoder::Encoder::new(&mut grey, 85).encode(&[128u8; 16 * 12], 16, 12, jpeg_encoder::ColorType::Luma).expect("encodes");
    assert!(jpeg_frame(&grey).is_err_and(|e| e.to_string().contains("three components")), "a grey JPEG");
    let file = camera_dng(ByteOrder::Little, false, 0, false);
    assert!(update(&file, &grey, XMP).is_err(), "a grey JPEG is not written as a YCbCr preview");
}

/// The preview and the XMP packet each have a size limit (64 MiB, 16 MiB): at it the update goes through, one byte over, or
/// empty, it is refused before anything is built.
#[test]
fn the_preview_and_the_packet_are_held_to_their_limits() {
    let file = dng_with_ifd0_entries(3);
    let padded = |len: usize| {
        let mut j = jpeg(16, 12);
        j.resize(len, 0);
        j
    };
    assert!(update(&file, &padded(MAX_PREVIEW + 1), XMP).is_err_and(|e| e.to_string().contains("too large")), "one byte over");
    assert!(update(&file, &[], XMP).is_err(), "no preview");
    let at_limit = update(&file, &padded(MAX_PREVIEW), XMP).expect("a preview of exactly the limit");
    assert_eq!(at_limit.preview_size, (16, 12));
    let packet = |len: usize| {
        let mut x = XMP.to_vec();
        x.resize(len, b' ');
        x
    };
    let small = jpeg(16, 12);
    assert!(update(&file, &small, &packet(MAX_XMP + 1)).is_err_and(|e| e.to_string().contains("too large")), "one byte over");
    assert!(update(&file, &small, b"").is_err(), "no packet");
    let done = update(&file, &small, &packet(MAX_XMP)).expect("a packet of exactly the limit");
    assert_eq!(Tiff::parse(&done.bytes).expect("parses").ifds[0].bytes(t::XMP).map(<[u8]>::len), Some(MAX_XMP));
}

/// Only a single preview of this app's is replaced in place: with one, the same-size new preview takes its place (nothing
/// appended for the picture), with two, neither slot is reused (both are cleared and the new one is appended), and both are
/// counted as replaced.
#[test]
fn the_space_of_a_preview_of_ours_is_reused_only_when_there_is_one() {
    for (order, big) in LAYOUTS {
        let what = format!("{order:?}, BigTIFF {big}");
        let preview = jpeg(24, 18);
        let one = camera_dng_with(order, big, 0, false, 1, |_| {});
        let done = update(&one, &preview, XMP).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(done.replaced_previews, 1, "{what}");
        assert!(done.appended_bytes < preview.len(), "{what}: the one preview's space is reused ({} appended)", done.appended_bytes);
        let two = camera_dng_with(order, big, 0, false, 2, |_| {});
        let done = update(&two, &preview, XMP).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(done.replaced_previews, 2, "{what}");
        assert!(done.appended_bytes >= preview.len(), "{what}: with two, the new preview is appended ({} appended)", done.appended_bytes);
        let after = Tiff::parse(&done.bytes).expect("parses");
        assert_eq!(after.ifds[0].sub_ifds.len(), 3, "{what}: the raw, the camera's, one of ours");
        assert_eq!(pixels(&done.bytes), pixels(&two), "{what}: the raw");
    }
}

/// Issue #1638 entry 9: Update DNG can rewrite the camera's capture date in place and drop or replace its GPS
/// directory, blanking the old one's bytes; the raw, the maker note and everything else stay as they were, in every
/// layout. Without changes asked for, the Exif is left byte for byte.
#[test]
fn the_cameras_date_and_location_follow_the_photo() {
    let gps_of = |file: &[u8]| lcc_meta::extract(file).gps.map(|g| (g.latitude, g.longitude));
    for (order, big) in LAYOUTS {
        let what = format!("{order:?}, BigTIFF {big}");
        let original = camera_dng_located(order, big, 0, false, 0, |_| {}, true);
        let pixels_before = pixels(&original);
        assert!(contains(&original, CAMERA_GPS_DATE.as_bytes()), "{what}: fixture");
        let (kept, w) = update_with_exif(&original, &jpeg(32, 24), XMP, &ExifEdits::default()).expect("updates");
        assert_eq!(w, ExifWritten::default());
        assert!(contains(&kept.bytes, CAMERA_GPS_DATE.as_bytes()), "{what}: nothing asked, the GPS stays");
        assert!(gps_of(&kept.bytes).is_some(), "{what}");

        let edits = ExifEdits { date_time_original: Some("2025:06:07 08:09:10".into()), gps: GpsEdit::Remove };
        let (cleared, w) = update_with_exif(&original, &jpeg(32, 24), XMP, &edits).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(w, ExifWritten { date: true, gps: true }, "{what}");
        let after = Tiff::parse(&cleared.bytes).expect("parses");
        assert!(after.ifds[0].gps.is_none() && !after.ifds[0].contains(t::GPS_IFD), "{what}: no GPS directory");
        assert!(!contains(&cleared.bytes, CAMERA_GPS_DATE.as_bytes()), "{what}: the old GPS bytes are blanked");
        assert_eq!(after.ifds[0].exif.as_ref().and_then(|e| e.string(t::DATE_TIME_ORIGINAL)).as_deref(), Some("2025:06:07 08:09:10"));
        assert!(after.ifds[0].exif.as_ref().is_some_and(|e| e.contains(t::MAKER_NOTE)), "{what}: the maker note stays");
        assert_eq!(pixels(&cleared.bytes), pixels_before, "{what}: the raw decodes the same");
        assert_eq!(gps_of(&cleared.bytes), None, "{what}");

        let set = ExifEdits { date_time_original: None, gps: GpsEdit::Set { latitude: -33.8568, longitude: 151.2153 } };
        let (moved, w) = update_with_exif(&original, &jpeg(32, 24), XMP, &set).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(w, ExifWritten { date: false, gps: true });
        assert!(!contains(&moved.bytes, CAMERA_GPS_DATE.as_bytes()), "{what}: the old place's fields go with it");
        let (lat, lon) = gps_of(&moved.bytes).expect("a new position");
        assert!((lat + 33.8568).abs() < 1e-5 && (lon - 151.2153).abs() < 1e-5, "{what}: {lat}, {lon}");
        assert_eq!(pixels(&moved.bytes), pixels_before, "{what}");
        let after = Tiff::parse(&moved.bytes).expect("parses");
        assert_eq!(after.ifds[0].exif.as_ref().and_then(|e| e.string(t::DATE_TIME_ORIGINAL)).as_deref(), Some("2026:01:01 10:00:00"));
        // a second update keeps what the first wrote
        let (again, _) = update_with_exif(&moved.bytes, &jpeg(40, 30), XMP, &ExifEdits::default()).expect("updates");
        assert_eq!(gps_of(&again.bytes), gps_of(&moved.bytes));

        // no Exif GPS to remove: nothing written; a position off the Earth is refused
        let plain = camera_dng(order, big, 0, false);
        let (_, w) = update_with_exif(&plain, &jpeg(32, 24), XMP, &ExifEdits { gps: GpsEdit::Remove, ..Default::default() }).expect("updates");
        assert!(!w.gps);
        for bad in [f64::NAN, 91.0, f64::INFINITY] {
            let e = ExifEdits { gps: GpsEdit::Set { latitude: bad, longitude: 0.0 }, ..Default::default() };
            assert!(update_with_exif(&plain, &jpeg(32, 24), XMP, &e).is_err(), "{what}: {bad}");
        }
        // a date that isn't 19 ASCII characters is not written
        let odd = ExifEdits { date_time_original: Some("2025".into()), ..Default::default() };
        let (_, w) = update_with_exif(&plain, &jpeg(32, 24), XMP, &odd).expect("updates");
        assert!(!w.date);
    }
}
