//! Nikon pixel-shift series: reading the frames' headers and checking that a set of files is one complete series.
//!
//! A pixel-shift capture is 4, 8, 16 or 32 ordinary NEFs shot in a burst with the sensor moved between them.
//! What the maker note records about it was measured from one series of each mode and from lone frames of one body
//! (a Z 8, FX 3:2 and 1:1 image area), and checked on every series of a larger test set of all four modes and lone
//! frames; no other tool's source or tag table was consulted. Every meaning
//! below is a hypothesis that those files bore out:
//!
//! | maker note tag | content |
//! |---|---|
//! | `0x005e` (28 bytes, byte 4) | the mode: 0 = not pixel shift (a lone frame), 1, 2, 3, 4 = a series of 4, 8, 16, 32 shots |
//! | `0x0056` (16 bytes, byte 8) | the frame's number in the series, 1-based |
//! | `0x005e` (byte 5) | the frame's placement slot: the frame number, except in an 8-shot series where frames 5 to 8 have 17 to 20 (number + 12) |
//! | `0x00a7` (Long) | a per-exposure counter that rises by one from frame to frame |
//! | `0x001b` (7 Shorts), `0x0045` (4 Shorts) | where the stored frame sits on the sensor, and the image area inside it |
//!
//! There is no series or group id: a series is told by its mode, its frame numbers (1..N in order), the counter and the
//! time between exposures (about 0.12 s). Only the 16-shot merge is built; the other modes are recognised so that they
//! can be refused by name.
//!
//! # What is read, and what is not
//!
//! Every field the reader could take from a frame has one of three dispositions: *read* (a [`FrameHeader`] field),
//! *used only to decide* (never kept) or *not read, with the reason*. An absent, an unusable (wrong type, wrong length,
//! out of range, not finite) and a defaulted value are three different things: absent and unusable both give `None`,
//! and an unusable one is also listed in [`FrameHeader::unusable`]. Nothing is replaced by a default.
//!
//! | source | field | disposition |
//! |---|---|---|
//! | IFD0 | Make (0x010f) | used to decide: it must say NIKON (any case), else the file is no pixel-shift frame; part of [`FrameHeader::camera`] |
//! | IFD0 | Model (0x0110) | read, part of `camera` |
//! | any IFD | ImageWidth / ImageLength | read: `raw_size` is the largest image in the file |
//! | Exif | ExposureTime, FNumber, ISO (0x8827), ExposureBiasValue | read |
//! | Exif | LensModel (0xa434) | read |
//! | Exif | DateTimeOriginal (0x9003), SubSecTimeOriginal (0x9291) | read: `time`; sub-second digits beyond the third are truncated (not rounded) to milliseconds, and a value with anything but digits is unusable |
//! | Exif | MakerNote (0x927c) | used to decide: it must be a Nikon version-3 note, whose layout the tags below belong to |
//! | maker note | `0x005e`, `0x0056` | read: the mode, the frame number and the placement slot |
//! | maker note | `0x00a7`, `0x0045`, `0x001b`, `0x000c` | read: `counter`, `image_area`, `sensor_region`, `white_balance` |
//! | maker note | `0x0034` | not read: it says 16 in every mode and for lone frames, so it is **not** the shot count and carries nothing |
//! | maker note | `0x0054` (sensor position, x and y) | not read: it follows the real image shift to about 0.1 px but nothing consumes it (the merge places frames from the pixels and the camera's pattern) |
//! | maker note | version bytes of `0x005e`, `0x0056`, `0x0054`; the other bytes of `0x005e` and `0x0056` | not read: their meaning is unknown, so a firmware that changed their layout would be read as written, and only the slot rule below catches some of it |
//! | Exif | OffsetTimeOriginal (0x9011) | not read: the camera's clock is its own and the times are compared as written. A burst (about 2 s) that crossed a change of the clock's UTC offset would show as a one-hour gap and be refused as a [`SeriesError::TimeGap`] |
//! | Exif | DateTimeDigitized, SubSecTimeDigitized, DateTime | not read: the same instant as the original on these bodies |
//! | Exif | BodySerialNumber (0xa431) | not read on purpose: it identifies a person's camera, which is personal data, and nothing here needs it (make, model, lens, exposure, counter and time already tell one burst) |
//! | IFD0 / Exif | Orientation, FocalLength, the lens id in the maker note, Software | not read: identical across one burst, and the lens model is compared |
//!
//! A frame is *incomplete* when what the reader needed lies outside the bytes it was given (a file's first 512 KiB):
//! then [`read_header_with`] reads the whole file and parses again, whatever the prefix said.

use lcc_meta::DateTime;
use lcc_tiff::makernote::MakerNoteKind;
use lcc_tiff::{ByteOrder, DEFAULT_MAX_ENTRIES, Ifd, Tiff, TiffError, directory_entries, entry_span, makernote, tags as t};

/// Maker note tags (own names; see the module documentation).
pub mod tag {
    pub const FRAME_INDEX_A: u16 = 0x0056;
    pub const FRAME_INDEX_B: u16 = 0x005e;
    pub const EXPOSURE_COUNTER: u16 = 0x00a7;
    pub const SENSOR_REGION: u16 = 0x001b;
    pub const IMAGE_AREA: u16 = 0x0045;
    pub const WHITE_BALANCE: u16 = 0x000c;
}

/// Byte of `0x0056` that holds the frame number, and bytes of `0x005e` that hold the mode and the placement slot.
const NUMBER_BYTE: usize = 8;
const MODE_BYTE: usize = 4;
const SLOT_BYTE: usize = 5;
/// Spacing may differ from the series' median interval by half of it, but by at least this much (timing jitter
/// and the camera's sub-second time resolution).
const MIN_JITTER_MS: i64 = 250;
/// Capture times without sub-seconds are whole seconds, each cut down from the real time: two equal real intervals can
/// read a second apart, which widens the spacing tolerance by this much.
const WHOLE_SECOND_MS: i64 = 1000;
/// A file longer than this is never read whole for its header (a NEF is tens to about a hundred MB).
pub const MAX_FULL_READ_BYTES: u64 = 1 << 30;
/// Tags of the Exif IFD the reader needs, and of IFD0 and the maker note: if one is listed in a directory but its values
/// lie past the end of the bytes read, the bytes were cut short.
const WANT_IFD0: &[u16] = &[t::MAKE, t::MODEL, t::EXIF_IFD, t::SUB_IFDS];
const WANT_EXIF: &[u16] =
    &[t::MAKER_NOTE, t::EXPOSURE_TIME, t::F_NUMBER, t::EXPOSURE_BIAS, t::DATE_TIME_ORIGINAL, t::ISO_SPEED, t::SUBSEC_TIME_ORIGINAL, t::LENS_MODEL];
const WANT_NOTE: &[u16] = &[tag::FRAME_INDEX_A, tag::FRAME_INDEX_B, tag::EXPOSURE_COUNTER, tag::IMAGE_AREA, tag::SENSOR_REGION, tag::WHITE_BALANCE];

/// A piece of a frame's metadata, for saying which one is missing or unusable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MetadataField {
    Camera,
    Lens,
    ExposureTime,
    FNumber,
    ExposureBias,
    Iso,
    WhiteBalance,
    RawSize,
    ImageArea,
    SensorRegion,
    FrameNumber,
    Counter,
    CaptureTime,
    SubSecond,
}

impl std::fmt::Display for MetadataField {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            MetadataField::Camera => "camera model",
            MetadataField::Lens => "lens",
            MetadataField::ExposureTime => "shutter speed",
            MetadataField::FNumber => "aperture",
            MetadataField::ExposureBias => "exposure compensation",
            MetadataField::Iso => "ISO",
            MetadataField::WhiteBalance => "white balance",
            MetadataField::RawSize => "raw size",
            MetadataField::ImageArea => "image area",
            MetadataField::SensorRegion => "sensor region",
            MetadataField::FrameNumber => "frame number",
            MetadataField::Counter => "exposure counter",
            MetadataField::CaptureTime => "capture time",
            MetadataField::SubSecond => "sub-second time",
        })
    }
}

/// When a frame was taken: milliseconds since an arbitrary epoch (only differences matter), and whether the camera
/// stated a sub-second part (without one the time is the whole second, cut down).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureTime {
    pub ms: i64,
    pub subsecond: bool,
}

/// What one frame says about itself, read without decoding its pixels. `None` is *absent or unusable, not known*; a
/// field `None` on every frame of a set is not compared, on some of them it is a mismatch ([`SeriesError::IncompleteMetadata`]).
#[derive(Clone, Debug, PartialEq)]
pub struct FrameHeader {
    /// Make and model, as `"NIKON CORPORATION NIKON Z 8"`.
    pub camera: Option<String>,
    pub lens: Option<String>,
    /// Stored raw size (width, height): the largest image in the file.
    pub raw_size: Option<(u32, u32)>,
    /// Maker note `0x0045`: x, y, width, height of the image area inside the stored raw.
    pub image_area: Option<[u16; 4]>,
    /// Maker note `0x001b`, as stored.
    pub sensor_region: Option<[u16; 7]>,
    pub exposure_time: Option<f64>,
    pub f_number: Option<f64>,
    pub iso: Option<u32>,
    pub exposure_bias: Option<f64>,
    /// Maker note `0x000c` as shot (R, B relative to G, and two more values); every value finite.
    pub white_balance: Option<[f64; 4]>,
    /// Shots in the series, when the frame says it is part of one.
    pub shot_count: Option<u16>,
    /// 1-based position in the series.
    pub index: Option<u16>,
    pub counter: Option<u32>,
    pub time: Option<CaptureTime>,
    /// The fields the file has but the reader could not use (wrong type or length, out of range, not finite, a
    /// frame number that disagrees with its slot), as opposed to the fields it does not have.
    pub unusable: Vec<MetadataField>,
}

/// Why a file is not a pixel-shift frame. [`HeaderError::NotPixelShift`], [`HeaderError::NoMakerNote`],
/// [`HeaderError::NotTiff`] and [`HeaderError::UnknownMode`] say the file is not a frame this reader merges;
/// [`HeaderError::Malformed`], [`HeaderError::NoExifIfd`], [`HeaderError::MakerNoteUnreadable`] and
/// [`HeaderError::IncompletePixelShiftTags`] say it could be one but is damaged or cut short.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HeaderError {
    #[error("not a TIFF-based raw file")]
    NotTiff,
    /// A TIFF header, but its directories can not be read (damaged or cut short).
    #[error("the file's TIFF structure is damaged or cut short")]
    Malformed,
    #[error("no Exif data")]
    NoExifIfd,
    /// A Nikon file with Exif data but no maker note.
    #[error("no maker note")]
    NoMakerNote,
    /// A maker note the file has but this reader can not parse (damaged, cut short, a layout it does not know).
    #[error("the maker note is damaged or cut short")]
    MakerNoteUnreadable,
    /// Not a Nikon file, or a note that is not Nikon's version-3 layout, or a Nikon note with no pixel-shift mode
    /// (an ordinary frame, or mode 0).
    #[error("not a pixel-shift frame (not a Nikon version-3 maker note, or it has no pixel-shift mode)")]
    NotPixelShift,
    /// A pixel-shift note that has one of its two tags (`0x005e`, `0x0056`) but not the other, or one too short to
    /// hold the byte this reader reads.
    #[error("the pixel-shift tags are incomplete: the file is damaged")]
    IncompletePixelShiftTags,
    /// A pixel-shift mode this reader does not know (the mode byte is none of 1 to 4).
    #[error("not a pixel-shift mode this reader knows ({0})")]
    UnknownMode(u8),
    /// The file's start did not hold what was needed and the whole file could not be read (or is too large to read).
    #[error("the whole file could not be read: {0}")]
    Unreadable(String),
}

/// What [`parse`] found, and whether the bytes it was given were cut short for what it needed.
struct Parsed {
    header: Result<FrameHeader, HeaderError>,
    cut: bool,
}

/// Whether `ifd` (a directory parsed from `bytes`) lost something the reader wants: its entry table is cut, or one of
/// `wanted` is listed but its values lie past the end of `bytes`. Such an entry is dropped by the parser without an error.
fn lost(bytes: &[u8], ifd: &Ifd, order: ByteOrder, bigtiff: bool, base: u64, wanted: &[u16]) -> bool {
    let Ok(dir) = directory_entries(bytes, ifd.offset, order, bigtiff, DEFAULT_MAX_ENTRIES) else { return true };
    if u64::try_from(dir.read()).ok() != Some(dir.declared()) {
        return true;
    }
    dir.positions().any(|p| order.read_u16(bytes, p).is_some_and(|tag| wanted.contains(&tag)) && entry_span(bytes, p, order, bigtiff, base).is_none())
}

/// Whether the main IFD chain stopped at a next-IFD pointer it could not follow (classic TIFF; the chain of a NEF).
fn chain_cut(bytes: &[u8], tiff: &Tiff) -> bool {
    if tiff.bigtiff {
        return false;
    }
    let Some(last) = tiff.ifds.last() else { return false };
    let Ok(dir) = directory_entries(bytes, last.offset, tiff.order, false, DEFAULT_MAX_ENTRIES) else { return true };
    let next = usize::try_from(last.offset)
        .ok()
        .and_then(|o| dir.read().checked_mul(12)?.checked_add(2)?.checked_add(o))
        .and_then(|at| tiff.order.read_u32(bytes, at));
    next != Some(0)
}

/// The sub-second digits of `SubSecTimeOriginal` as milliseconds: ASCII digits only (`"5"` = 500 ms, `"05"` = 50 ms,
/// `"123"` = 123 ms), the digits after the third cut off. Anything else (empty, a point, a sign, a letter) is `None`.
///
/// Not `lcc_meta::DateTime::with_subsec`, though it reads the same digits the same way: that one reads the leading digits
/// of whatever it is given (`"12a"` and `"1.5"` become 120 and 100 ms) and keeps the old value for none, so it cannot say
/// that the field is not a sub-second at all. This module needs that distinction (a series whose frames carry no usable
/// sub-second is told by the clock's seconds alone, `CaptureTime::subsecond`), and the digits-only rule is pinned below.
fn subsecond_ms(s: &str) -> Option<u16> {
    let s = s.trim_end_matches('\0').trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let digits = s.get(..3).unwrap_or(s);
    let value: u16 = digits.parse().ok()?;
    value.checked_mul(10u16.checked_pow(3u32.saturating_sub(u32::try_from(digits.len()).ok()?))?)
}

/// The capture time from `DateTimeOriginal` (`YYYY:MM:DD HH:MM:SS`, a date and a time, a real calendar day in years
/// 1 to 9999, no leap second) and the sub-second milliseconds. Calendar arithmetic is [`lcc_meta::DateTime`]'s (chrono's).
fn capture_time(date: &str, sub_ms: Option<u16>) -> Option<CaptureTime> {
    let date = date.trim().trim_end_matches('\0');
    // a date alone, or a time cut short (`07:08`), is not a time of capture (the Exif parser would read them as 00:00:00 or
    // with the missing parts as 0)
    if !date.split_once([' ', 'T']).is_some_and(|(_, time)| time.split(':').count() == 3) {
        return None;
    }
    let dt = DateTime::parse_exif(date).filter(|d| d.second < 60 && d.year <= 9999)?;
    let dt = DateTime { millis: sub_ms.unwrap_or(0), ..dt };
    Some(CaptureTime { ms: dt.unix_seconds().checked_mul(1000)?.checked_add(i64::from(dt.millis))?, subsecond: sub_ms.is_some() })
}

/// The placement slot a frame of a series of `shots` has: its number, except for frames 5 to 8 of an 8-shot series, which
/// have slots 17 to 20.
fn expected_slot(shots: u16, number: u16) -> u16 {
    if shots == 8 && number > 4 { number.saturating_add(12) } else { number }
}

/// `N` Shorts of `tag`, `None` when the tag is absent or its values are not exactly `N` numbers that fit a `u16` (the
/// latter listed in `unusable`: a value never wraps).
fn shorts<const N: usize>(ifd: &Ifd, tag: u16, field: MetadataField, unusable: &mut Vec<MetadataField>) -> Option<[u16; N]> {
    let values = ifd.u64s(tag)?;
    let array = values.iter().map(|&v| u16::try_from(v).ok()).collect::<Option<Vec<u16>>>().and_then(|v| <[u16; N]>::try_from(v).ok());
    if array.is_none() {
        unusable.push(field);
    }
    array
}

/// The finite number of `tag`, `None` when the tag is absent, and also (listed in `unusable`) when it is not finite.
fn finite(ifd: &Ifd, tag: u16, field: MetadataField, unusable: &mut Vec<MetadataField>) -> Option<f64> {
    ifd.contains(tag).then_some(())?;
    let v = ifd.f64(tag).filter(|v| v.is_finite());
    if v.is_none() {
        unusable.push(field);
    }
    v
}

fn parse(bytes: &[u8]) -> Parsed {
    let mut cut = false;
    let header = parse_into(bytes, &mut cut);
    Parsed { header, cut }
}

fn parse_into(bytes: &[u8], cut: &mut bool) -> Result<FrameHeader, HeaderError> {
    let tiff = match Tiff::parse(bytes) {
        Ok(tiff) => tiff,
        Err(TiffError::NotTiff) => return Err(HeaderError::NotTiff),
        Err(_) => return Err(HeaderError::Malformed),
    };
    let ifd0 = tiff.ifds.first().ok_or(HeaderError::Malformed)?;
    *cut |= chain_cut(bytes, &tiff);
    *cut |= tiff.all_ifds().iter().any(|i| i.value(t::SUB_IFDS).is_some_and(|v| v.count() > i.sub_ifds.len()));
    *cut |= lost(bytes, ifd0, tiff.order, tiff.bigtiff, 0, WANT_IFD0);
    *cut |= tiff.all_ifds().iter().any(|i| lost(bytes, i, tiff.order, tiff.bigtiff, 0, &[t::IMAGE_WIDTH, t::IMAGE_LENGTH]));
    // the tag meanings below were measured on Nikon files: a note of another make, or another layout, is not read as one
    let make = ifd0.string(t::MAKE).unwrap_or_default();
    if !make.to_ascii_uppercase().contains("NIKON") {
        return Err(HeaderError::NotPixelShift);
    }
    let model = ifd0.string(t::MODEL).unwrap_or_default();
    let exif = tiff.exif().ok_or(HeaderError::NoExifIfd)?;
    *cut |= lost(bytes, exif, tiff.order, tiff.bigtiff, 0, WANT_EXIF);
    let entry = exif.get(t::MAKER_NOTE).ok_or(HeaderError::NoMakerNote)?;
    let note = makernote::parse_makernote(bytes, entry.offset, entry.count() as u64, tiff.order, &make).ok_or(HeaderError::MakerNoteUnreadable)?;
    *cut |= lost(bytes, &note.ifd, note.order, false, note.base, WANT_NOTE);
    if note.kind != MakerNoteKind::NikonV3 {
        return Err(HeaderError::NotPixelShift);
    }
    let mn = &note.ifd;

    let number_tag = mn.bytes(tag::FRAME_INDEX_A);
    let mode_tag = mn.bytes(tag::FRAME_INDEX_B);
    // a lone frame says mode 0 (and an ordinary one has neither tag); a note with the mode but not the number, the
    // number but not the mode, or either too short for the byte read, is a damaged pixel-shift note, not an ordinary frame
    let shots = match mode_tag.and_then(|b| b.get(MODE_BYTE)) {
        Some(0) => return Err(HeaderError::NotPixelShift),
        Some(1) => 4,
        Some(2) => 8,
        Some(3) => 16,
        Some(4) => 32,
        Some(&other) => return Err(HeaderError::UnknownMode(other)),
        None if mode_tag.is_none() && number_tag.is_none() => return Err(HeaderError::NotPixelShift),
        None => return Err(HeaderError::IncompletePixelShiftTags),
    };
    let (Some(number), Some(slot)) = (number_tag.and_then(|b| b.get(NUMBER_BYTE)), mode_tag.and_then(|b| b.get(SLOT_BYTE))) else {
        return Err(HeaderError::IncompletePixelShiftTags);
    };
    let mut unusable = Vec::new();
    // the frame number counts from 1 to the shot count, and the slot must be the one the mode gives that number; a
    // frame where they don't agree is reported with no number (detection refuses it)
    let number = u16::from(*number);
    let index = ((1..=shots).contains(&number) && u16::from(*slot) == expected_slot(shots, number)).then_some(number);
    if index.is_none() {
        unusable.push(MetadataField::FrameNumber);
    }
    // the raw is the largest image in the file
    let raw_size = tiff
        .all_ifds()
        .iter()
        .filter_map(|i| Some((i.u32(t::IMAGE_WIDTH)?, i.u32(t::IMAGE_LENGTH)?)))
        .max_by_key(|(w, h)| u64::from(*w) * u64::from(*h));
    let image_area = shorts::<4>(mn, tag::IMAGE_AREA, MetadataField::ImageArea, &mut unusable);
    let sensor_region = shorts::<7>(mn, tag::SENSOR_REGION, MetadataField::SensorRegion, &mut unusable);
    let white_balance = mn.f64s(tag::WHITE_BALANCE).and_then(|v| <[f64; 4]>::try_from(v).ok().filter(|a| a.iter().all(|x| x.is_finite())));
    if mn.contains(tag::WHITE_BALANCE) && white_balance.is_none() {
        unusable.push(MetadataField::WhiteBalance);
    }
    let counter = mn.u64(tag::EXPOSURE_COUNTER).and_then(|v| u32::try_from(v).ok());
    if mn.contains(tag::EXPOSURE_COUNTER) && counter.is_none() {
        unusable.push(MetadataField::Counter);
    }
    let iso = exif.u64(t::ISO_SPEED).and_then(|v| u32::try_from(v).ok());
    if exif.contains(t::ISO_SPEED) && iso.is_none() {
        unusable.push(MetadataField::Iso);
    }
    let date = exif.string(t::DATE_TIME_ORIGINAL);
    let sub = exif.string(t::SUBSEC_TIME_ORIGINAL);
    let sub_ms = sub.as_deref().and_then(subsecond_ms);
    if sub.is_some() && sub_ms.is_none() {
        unusable.push(MetadataField::SubSecond);
    }
    let time = date.as_deref().and_then(|d| capture_time(d, sub_ms));
    if date.is_some() && time.is_none() {
        unusable.push(MetadataField::CaptureTime);
    }
    Ok(FrameHeader {
        camera: Some(format!("{make} {model}").trim().to_string()),
        lens: exif.string(t::LENS_MODEL),
        raw_size,
        image_area,
        sensor_region,
        exposure_time: finite(exif, t::EXPOSURE_TIME, MetadataField::ExposureTime, &mut unusable),
        f_number: finite(exif, t::F_NUMBER, MetadataField::FNumber, &mut unusable),
        iso,
        exposure_bias: finite(exif, t::EXPOSURE_BIAS, MetadataField::ExposureBias, &mut unusable),
        white_balance,
        shot_count: Some(shots),
        index,
        counter,
        time,
        unusable,
    })
}

/// Read the header of a NEF from `bytes`, which may be the whole file or its start (the maker note ends about 260 KB in;
/// a prefix that does not hold what is needed gives an error or a header with fields missing: [`read_header_with`]
/// reads on from the file in that case). `Err(NotPixelShift)` for an ordinary frame (mode 0, no pixel-shift tags, or
/// not a Nikon version-3 note) and `Err(UnknownMode)` for a mode this reader does not know.
pub fn read_header(bytes: &[u8]) -> Result<FrameHeader, HeaderError> {
    parse(bytes).header
}

/// How much of a file's start is normally enough for [`read_header`] (the maker note ends about 260 KB in).
pub const HEADER_PREFIX_BYTES: usize = 512 * 1024;

/// [`read_header`] on the start of a file (`prefix`, of a file `file_len` bytes long), reading the whole file from
/// `full` only when the start was not enough: the reader needed something the prefix cut off (a maker note stored further
/// in, an entry whose value lies past the end), or found the file damaged in a way a longer read might cure. An ordinary
/// frame, a file of another make and a mode this reader does not know are judged from the prefix and are not re-read.
/// `full` is not called when the prefix already is the whole file, nor for a file over [`MAX_FULL_READ_BYTES`]; when it
/// fails, or the file is too large, the error is [`HeaderError::Unreadable`], not the prefix's verdict.
pub fn read_header_with(prefix: &[u8], file_len: u64, full: impl FnOnce() -> std::io::Result<Vec<u8>>) -> Result<FrameHeader, HeaderError> {
    let first = parse(prefix);
    let whole = u64::try_from(prefix.len()).is_ok_and(|n| n >= file_len);
    let could_be_cured = first.cut
        || prefix.len() < 8
        || matches!(
            first.header,
            Err(HeaderError::Malformed | HeaderError::NoExifIfd | HeaderError::MakerNoteUnreadable | HeaderError::IncompletePixelShiftTags)
        );
    if whole || !could_be_cured {
        return first.header;
    }
    if file_len > MAX_FULL_READ_BYTES {
        return Err(HeaderError::Unreadable(format!("it is larger than {MAX_FULL_READ_BYTES} bytes")));
    }
    match full() {
        Ok(all) => read_header(&all),
        Err(e) => Err(HeaderError::Unreadable(e.to_string())),
    }
}

/// Why a set of files is not one complete pixel-shift series. Numbers named `photo` or in `NoIndex`, `MixedCount`,
/// `NoTime` and `NoCounter` are 1-based positions in the input, so the person can find the file.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SeriesError {
    #[error("no photos to merge")]
    Empty,
    #[error("photo {0} has no (consistent) pixel-shift frame number")]
    NoIndex(usize),
    /// The first photo (1-based) whose shot count differs from the first photo's, or from the one asked for.
    #[error("photo {0} is from a series with a different shot count")]
    MixedCount(usize),
    #[error("the series has {count} shots but {have} photos were given")]
    Incomplete { have: usize, count: usize },
    #[error("frame {0} of the series appears more than once")]
    Duplicate(u16),
    #[error("frame {0} of the series is missing")]
    Missing(u16),
    #[error("the photos are from different cameras or lenses")]
    MixedCamera,
    #[error("the photos have different exposure settings (shutter, aperture, ISO, exposure compensation or white balance)")]
    MixedExposure,
    #[error("the photos have different raw sizes or image areas")]
    MixedGeometry,
    /// `photo` (1-based) has no `field` (absent or unusable) although other photos have: they can not be compared.
    #[error("photo {photo} has no {field} although the other photos have one")]
    IncompleteMetadata { field: MetadataField, photo: usize },
    /// The first photo (1-based) without a readable exposure counter.
    #[error("photo {0} has no readable exposure counter")]
    NoCounter(usize),
    /// The first photo (1-based) without a readable capture time.
    #[error("photo {0} has no readable capture time")]
    NoTime(usize),
    #[error("the frames' exposure counters don't follow one another: not one burst")]
    CounterGap,
    #[error("the frames were not shot one right after the other")]
    TimeGap,
}

/// A checked series: the input positions of its frames in series order (frame 01 first).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Series {
    pub count: u16,
    pub order: Vec<usize>,
    /// Whether every frame's time had a sub-second part. Without one the times are whole seconds and the spacing of
    /// the frames could only be judged to within a second (see [`detect`]).
    pub subsecond_times: bool,
}

/// The shot count of the series `headers` are frames of: the mode all of them are in (4, 8, 16 or 32). A frame with no
/// shot count is [`SeriesError::NoIndex`], frames of different modes are [`SeriesError::MixedCount`] (each with the
/// position of the first such photo). This judges the mode only, so that a series that can not be merged (whichever of its
/// frames are chosen) is told apart from one that is incomplete; [`detect`] checks the rest.
pub fn series_shot_count(headers: &[FrameHeader]) -> Result<u16, SeriesError> {
    let mut count = None;
    for (i, h) in headers.iter().enumerate() {
        let position = i.saturating_add(1);
        let c = h.shot_count.ok_or(SeriesError::NoIndex(position))?;
        match count {
            None => count = Some(c),
            Some(first) if first != c => return Err(SeriesError::MixedCount(position)),
            Some(_) => {}
        }
    }
    count.ok_or(SeriesError::Empty)
}

/// All the values of one field across `headers`: a field missing on every frame is *unknown* and not compared; missing on
/// some is [`SeriesError::IncompleteMetadata`] (naming the first such photo); present on all, different values are `mismatch`.
fn agree<T: PartialEq>(
    headers: &[FrameHeader],
    field: MetadataField,
    mismatch: &SeriesError,
    get: impl Fn(&FrameHeader) -> Option<T>,
) -> Result<(), SeriesError> {
    let mut first: Option<T> = None;
    let mut missing: Option<usize> = None;
    for (i, h) in headers.iter().enumerate() {
        match get(h) {
            None => {
                missing.get_or_insert(i.saturating_add(1));
            }
            Some(v) => match &first {
                None => first = Some(v),
                Some(f) if *f != v => return Err(mismatch.clone()),
                Some(_) => {}
            },
        }
    }
    match (first, missing) {
        (Some(_), Some(photo)) => Err(SeriesError::IncompleteMetadata { field, photo }),
        _ => Ok(()),
    }
}

/// What every frame of one series shares: a shot count (the same), a frame number within it, and the same camera, lens,
/// exposure, raw size and image area. Gives the shot count. `expected` is a shot count the frames must be of.
fn common(headers: &[FrameHeader], expected: Option<u16>) -> Result<u16, SeriesError> {
    let count = series_shot_count(headers)?;
    if expected.is_some_and(|e| e != count) {
        return Err(SeriesError::MixedCount(1));
    }
    for (i, h) in headers.iter().enumerate() {
        if h.index.is_none_or(|v| v == 0 || v > count) {
            return Err(SeriesError::NoIndex(i.saturating_add(1)));
        }
    }
    let camera = SeriesError::MixedCamera;
    agree(headers, MetadataField::Camera, &camera, |h| h.camera.clone())?;
    agree(headers, MetadataField::Lens, &camera, |h| h.lens.clone())?;
    let exposure = SeriesError::MixedExposure;
    let fin = |v: Option<f64>| v.filter(|v| v.is_finite());
    agree(headers, MetadataField::ExposureTime, &exposure, |h| fin(h.exposure_time))?;
    agree(headers, MetadataField::FNumber, &exposure, |h| fin(h.f_number))?;
    agree(headers, MetadataField::Iso, &exposure, |h| h.iso)?;
    agree(headers, MetadataField::ExposureBias, &exposure, |h| fin(h.exposure_bias))?;
    agree(headers, MetadataField::WhiteBalance, &exposure, |h| h.white_balance.filter(|a| a.iter().all(|v| v.is_finite())))?;
    let geometry = SeriesError::MixedGeometry;
    agree(headers, MetadataField::RawSize, &geometry, |h| h.raw_size)?;
    agree(headers, MetadataField::ImageArea, &geometry, |h| h.image_area)?;
    agree(headers, MetadataField::SensorRegion, &geometry, |h| h.sensor_region)?;
    Ok(count)
}

/// How much of a series [`check`] expects the frames to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    /// All `count` frames, each once: frame numbers 1..=count are all present, and the spacing of the exposures is judged
    /// against the series' own median interval.
    Complete,
    /// Some of the frames of the series, in any combination: the counters follow the frame numbers and the times do not
    /// go backwards, but no spacing is judged (the frames between are missing, so their intervals are not known).
    Subset,
}

/// A checked set of frames.
struct Checked {
    count: u16,
    /// Input positions in frame-number order.
    order: Vec<usize>,
    subsecond: bool,
}

/// The one check behind [`detect`] and [`check_subset`]: what they share is here, and where they differ is `scope`.
/// Order of verdicts: shot count, frame numbers in range, metadata agreement, too many photos, a duplicate, (a missing
/// frame), counters, times, (spacing).
fn check(headers: &[FrameHeader], expected: Option<u16>, scope: Scope) -> Result<Checked, SeriesError> {
    let count = common(headers, expected)?;
    if headers.len() > usize::from(count) {
        return Err(SeriesError::Incomplete { have: headers.len(), count: usize::from(count) });
    }
    // by frame number (`common` found each one present and within the shot count; indices below are positions in `headers`)
    let mut order: Vec<usize> = (0..headers.len()).collect();
    order.sort_by_key(|&i| headers[i].index);
    let number = |i: usize| headers[i].index.unwrap_or(0);
    for (&a, &b) in order.iter().zip(order.iter().skip(1)) {
        if number(a) == number(b) {
            return Err(SeriesError::Duplicate(number(a)));
        }
    }
    if scope == Scope::Complete {
        let mut seen = vec![false; usize::from(count)];
        for &i in &order {
            if let Some(slot) = usize::from(number(i)).checked_sub(1).and_then(|n| seen.get_mut(n)) {
                *slot = true;
            }
        }
        if let Some(n) = seen.iter().position(|s| !s) {
            return Err(SeriesError::Missing(u16::try_from(n.saturating_add(1)).unwrap_or(u16::MAX)));
        }
    }
    // counters step by the difference of the frame numbers; a counter that would wrap (u32::MAX to 0) is no step: a
    // burst never comes near 2^32 exposures, so a wrap is a damaged or invented value, not a series
    let counters: Option<Vec<u32>> = order.iter().map(|&i| headers[i].counter).collect();
    let Some(counters) = counters else {
        return Err(SeriesError::NoCounter(headers.iter().position(|h| h.counter.is_none()).map_or(1, |i| i.saturating_add(1))));
    };
    let pairs = order.iter().zip(order.iter().skip(1)).zip(counters.iter().zip(counters.iter().skip(1)));
    for ((&a, &b), (&ca, &cb)) in pairs {
        if ca.checked_add(u32::from(number(b).saturating_sub(number(a)))) != Some(cb) {
            return Err(SeriesError::CounterGap);
        }
    }
    let times: Option<Vec<CaptureTime>> = order.iter().map(|&i| headers[i].time).collect();
    let Some(times) = times else {
        return Err(SeriesError::NoTime(headers.iter().position(|h| h.time.is_none()).map_or(1, |i| i.saturating_add(1))));
    };
    let gaps: Vec<i64> = times.windows(2).map(|w| w[1].ms.saturating_sub(w[0].ms)).collect();
    if gaps.iter().any(|g| *g < 0) {
        return Err(SeriesError::TimeGap);
    }
    let subsecond = times.iter().all(|t| t.subsecond);
    if scope == Scope::Complete {
        // Even spacing, judged against the series' own median interval: the camera's interval setting runs from
        // none (about 0.12 s between exposures) to many seconds, so no absolute limit would fit every series. Times
        // that lack a sub-second part are cut down to the second, so two equal intervals can read a second apart.
        let mut sorted = gaps.clone();
        sorted.sort_unstable();
        let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
        let quantum = if subsecond { 0 } else { WHOLE_SECOND_MS };
        let tolerance = (median / 2).max(MIN_JITTER_MS).saturating_add(quantum);
        if gaps.iter().any(|g| g.saturating_sub(median).saturating_abs() > tolerance) {
            return Err(SeriesError::TimeGap);
        }
    }
    Ok(Checked { count, order, subsecond })
}

/// Check that `headers` could be frames of one series of `count` shots, whichever frames of it they are (some may be
/// missing): the same camera, exposure and geometry, each frame number once and within the shot count, exposure counters
/// that follow the frame numbers and capture times that do not go backwards. For confirming that photos a file names as
/// its frames are what it says; an empty set passes. The same check as [`detect`], without the completeness and the spacing.
pub fn check_subset(headers: &[FrameHeader], count: u16) -> Result<(), SeriesError> {
    if headers.is_empty() {
        return Ok(());
    }
    check(headers, Some(count), Scope::Subset).map(|_| ())
}

/// Check that `headers` (in any order) are one complete series and put them in series order. The spacing of the
/// exposures is judged against the series' median interval, to within half of it but at least 250 ms (a gap of exactly
/// that much more or less is accepted, one millisecond further is not). When the frames' times have no sub-second part the
/// tolerance is a second wider, so a legitimate 0.12 s burst is not refused for reading as gaps of 0 and 1 s
/// ([`Series::subsecond_times`] says which it was).
pub fn detect(headers: &[FrameHeader]) -> Result<Series, SeriesError> {
    let checked = check(headers, None, Scope::Complete)?;
    Ok(Series { count: checked.count, order: checked.order, subsecond_times: checked.subsecond })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_tiff::{IfdBuilder, TiffWriter, Value, writer::rational};

    fn ct(ms: i64) -> Option<CaptureTime> {
        Some(CaptureTime { ms, subsecond: true })
    }

    fn hdr(index: u16, count: u16) -> FrameHeader {
        FrameHeader {
            camera: Some("NIKON CORPORATION NIKON Z 8".into()),
            lens: Some("NIKKOR Z 50mm f/1.8 S".into()),
            raw_size: Some((80, 60)),
            image_area: Some([4, 4, 72, 52]),
            sensor_region: Some([11, 80, 60, 80, 60, 0, 0]),
            exposure_time: Some(0.01),
            f_number: Some(5.6),
            iso: Some(64),
            exposure_bias: Some(0.0),
            white_balance: Some([1.8, 1.4, 1.0, 1.0]),
            shot_count: Some(count),
            index: Some(index),
            counter: Some(1000 + u32::from(index)),
            time: ct(5_000 + 120 * i64::from(index)),
            unusable: Vec::new(),
        }
    }

    fn series(n: u16) -> Vec<FrameHeader> {
        (1..=n).map(|i| hdr(i, n)).collect()
    }

    /// A 16-shot series whose consecutive gaps are `gaps` (15 of them), frame i taken after the i - 1 gaps before it.
    fn burst(gaps: &[i64], subsecond: bool) -> Vec<FrameHeader> {
        let n = gaps.len() as u16 + 1;
        let mut at = 5_000i64;
        (1..=n)
            .map(|i| {
                let mut h = hdr(i, n);
                if let Some(g) = usize::from(i).checked_sub(2).and_then(|k| gaps.get(k)) {
                    at += g;
                }
                h.time = Some(CaptureTime { ms: at, subsecond });
                h
            })
            .collect()
    }

    // ---------------------------------------------------------------------------------------------- series checks

    #[test]
    fn a_complete_series_is_accepted_in_any_input_order() {
        let mut v = series(16);
        v.reverse();
        let s = detect(&v).unwrap();
        assert_eq!(s.count, 16);
        assert!(s.subsecond_times);
        // frame 01 is the last input photo now
        assert_eq!(s.order[0], 15);
        assert_eq!(s.order[15], 0);
        for (n, &i) in s.order.iter().enumerate() {
            assert_eq!(v[i].index, Some(n as u16 + 1));
        }
    }

    /// `detect` is the series check for every mode, not only the 16-shot one the merge is built for.
    #[test]
    fn complete_series_of_every_mode_are_accepted_and_ordered() {
        for count in [4u16, 8, 16, 32] {
            let mut v = series(count);
            v.reverse();
            let s = detect(&v).unwrap_or_else(|e| panic!("{count} shots: {e}"));
            assert_eq!(s.count, count);
            for (n, &i) in s.order.iter().enumerate() {
                assert_eq!(v[i].index, Some(n as u16 + 1), "{count} shots");
            }
            assert_eq!(check_subset(&v, count), Ok(()));
            // one frame fewer, the first or the last
            assert_eq!(detect(&series(count)[1..]), Err(SeriesError::Missing(1)), "{count} shots");
            assert_eq!(detect(&series(count)[..usize::from(count) - 1]), Err(SeriesError::Missing(count)), "{count} shots");
        }
    }

    #[test]
    fn incomplete_duplicate_and_wrong_start_are_refused() {
        let mut v = series(16);
        v.remove(5);
        assert_eq!(detect(&v), Err(SeriesError::Missing(6)));
        let mut v = series(16);
        v.pop();
        assert_eq!(detect(&v), Err(SeriesError::Missing(16)));
        let mut v = series(16);
        v[3] = v[2].clone();
        assert_eq!(detect(&v), Err(SeriesError::Duplicate(3)));
        let v = series(16)[1..].to_vec();
        assert_eq!(detect(&v), Err(SeriesError::Missing(1)));
        assert_eq!(detect(&[]), Err(SeriesError::Empty));
        // fewer photos than the shot count, all present numbers consecutive from 1
        assert_eq!(detect(&series(16)[..4]), Err(SeriesError::Missing(5)));
        // more photos than the series has shots: said as that, not as whichever frame happens to repeat
        let mut v = series(16);
        v.push(v[0].clone());
        assert_eq!(detect(&v), Err(SeriesError::Incomplete { have: 17, count: 16 }));
        assert_eq!(check_subset(&v, 16), Err(SeriesError::Incomplete { have: 17, count: 16 }));
    }

    /// A frame number outside 1..=count is no frame of the series, whatever the other frames say: the frames {1, 3, 4, 5} of a
    /// 4-shot series are not "missing frame 4" (it is there); frame 5 does not belong, and frame 2 is the one missing.
    #[test]
    fn a_frame_number_outside_the_series_is_named_and_the_missing_frame_is_the_real_one() {
        let of = |numbers: &[u16]| -> Vec<FrameHeader> { numbers.iter().map(|&i| hdr(i, 4)).collect() };
        assert_eq!(detect(&of(&[1, 3, 4, 5])), Err(SeriesError::NoIndex(4)));
        assert_eq!(check_subset(&of(&[1, 3, 4, 5]), 4), Err(SeriesError::NoIndex(4)));
        assert_eq!(detect(&of(&[1, 3, 4])), Err(SeriesError::Missing(2)));
        assert_eq!(detect(&of(&[5, 1, 2, 3])), Err(SeriesError::NoIndex(1)), "the position is the photo's, not its frame number's");
        // the numbers at the ends of the range
        assert_eq!(detect(&of(&[1, 2, 3, 4])).map(|s| s.count), Ok(4));
        assert_eq!(detect(&of(&[0, 1, 2, 3])), Err(SeriesError::NoIndex(1)), "frame 0");
        assert_eq!(check_subset(&of(&[4]), 4), Ok(()));
        assert_eq!(check_subset(&of(&[5]), 4), Err(SeriesError::NoIndex(1)));
        assert_eq!(check_subset(&of(&[0]), 4), Err(SeriesError::NoIndex(1)));
    }

    #[test]
    fn mixed_series_are_refused() {
        let mut v = series(16);
        v[7].exposure_time = Some(0.02);
        assert_eq!(detect(&v), Err(SeriesError::MixedExposure));
        let mut v = series(16);
        v[7].iso = Some(100);
        assert_eq!(detect(&v), Err(SeriesError::MixedExposure));
        let mut v = series(16);
        v[7].exposure_bias = Some(0.3);
        assert_eq!(detect(&v), Err(SeriesError::MixedExposure));
        let mut v = series(16);
        v[2].raw_size = Some((60, 60));
        assert_eq!(detect(&v), Err(SeriesError::MixedGeometry));
        let mut v = series(16);
        v[2].image_area = Some([4, 4, 52, 52]);
        assert_eq!(detect(&v), Err(SeriesError::MixedGeometry));
        let mut v = series(16);
        v[9].camera = Some("NIKON CORPORATION NIKON Z 9".into());
        assert_eq!(detect(&v), Err(SeriesError::MixedCamera));
        // the photo named is the first one whose shot count differs, as the person counts them
        let mut v = series(16);
        v[9].shot_count = Some(8);
        assert_eq!(detect(&v), Err(SeriesError::MixedCount(10)));
        assert_eq!(check_subset(&v, 16), Err(SeriesError::MixedCount(10)));
        // a series of another count than the one asked for: named by its first photo
        assert_eq!(check_subset(&series(16), 8), Err(SeriesError::MixedCount(1)));
    }

    /// One field of a frame, how to blank it, how to change it, and the verdict the change gives.
    type Field = (MetadataField, fn(&mut FrameHeader), fn(&mut FrameHeader), SeriesError);

    fn fields() -> Vec<Field> {
        vec![
            (MetadataField::Camera, |h| h.camera = None, |h| h.camera = Some("OTHER".into()), SeriesError::MixedCamera),
            (MetadataField::Lens, |h| h.lens = None, |h| h.lens = Some("OTHER".into()), SeriesError::MixedCamera),
            (MetadataField::ExposureTime, |h| h.exposure_time = None, |h| h.exposure_time = Some(0.5), SeriesError::MixedExposure),
            (MetadataField::FNumber, |h| h.f_number = None, |h| h.f_number = Some(8.0), SeriesError::MixedExposure),
            (MetadataField::Iso, |h| h.iso = None, |h| h.iso = Some(65), SeriesError::MixedExposure),
            (MetadataField::ExposureBias, |h| h.exposure_bias = None, |h| h.exposure_bias = Some(-1.0), SeriesError::MixedExposure),
            (MetadataField::WhiteBalance, |h| h.white_balance = None, |h| h.white_balance = Some([1.8, 1.4, 1.0, 1.1]), SeriesError::MixedExposure),
            (MetadataField::RawSize, |h| h.raw_size = None, |h| h.raw_size = Some((81, 60)), SeriesError::MixedGeometry),
            (MetadataField::ImageArea, |h| h.image_area = None, |h| h.image_area = Some([4, 4, 72, 51]), SeriesError::MixedGeometry),
            (
                MetadataField::SensorRegion,
                |h| h.sensor_region = None,
                |h| h.sensor_region = Some([11, 80, 60, 80, 60, 0, 1]),
                SeriesError::MixedGeometry,
            ),
        ]
    }

    /// A field a frame doesn't carry (or whose value the reader could not use) is not the same as a value every other frame
    /// lacks: missing from all frames it is unknown and not compared, missing from some it is a mismatch, never "equal by
    /// default".
    #[test]
    fn a_field_missing_on_all_some_or_one_frame_is_judged_as_such() {
        for (field, blank, change, mismatch) in fields() {
            // all frames: unknown, not compared
            let mut v = series(16);
            v.iter_mut().for_each(blank);
            assert!(detect(&v).is_ok(), "{field}: missing on all frames");
            // one frame (the first, a middle one, the last), and some frames (all but one)
            for at in [0usize, 7, 15] {
                let mut v = series(16);
                blank(&mut v[at]);
                assert_eq!(detect(&v), Err(SeriesError::IncompleteMetadata { field, photo: at + 1 }), "{field}: missing on frame {at}");
            }
            let mut v = series(16);
            v.iter_mut().skip(1).for_each(blank);
            assert_eq!(detect(&v), Err(SeriesError::IncompleteMetadata { field, photo: 2 }), "{field}: present on one frame only");
            // the photo is the input position, not the frame number
            let mut v = series(16);
            blank(&mut v[3]);
            v.reverse();
            assert_eq!(detect(&v), Err(SeriesError::IncompleteMetadata { field, photo: 13 }), "{field}");
            // a different value is the mismatch of its kind
            let mut v = series(16);
            change(&mut v[9]);
            assert_eq!(detect(&v), Err(mismatch.clone()), "{field}: changed on frame 9");
            assert_eq!(check_subset(&v, 16), Err(mismatch), "{field}: changed on frame 9 (subset)");
            // the subset check reads missing fields the same way
            let mut v = series(16);
            blank(&mut v[7]);
            assert_eq!(check_subset(&v, 16), Err(SeriesError::IncompleteMetadata { field, photo: 8 }), "{field}: subset");
        }
    }

    #[test]
    fn a_white_balance_that_is_not_finite_is_missing_not_a_spurious_mismatch() {
        let mut v = series(16);
        v[4].white_balance = Some([f64::NAN, 1.4, 1.0, 1.0]);
        assert_eq!(detect(&v), Err(SeriesError::IncompleteMetadata { field: MetadataField::WhiteBalance, photo: 5 }));
        // on every frame it is unknown, as when absent: no MixedExposure from NaN != NaN
        let mut v = series(16);
        v.iter_mut().for_each(|h| h.white_balance = Some([f64::NAN, 1.4, f64::INFINITY, 1.0]));
        assert!(detect(&v).is_ok());
        let mut v = series(16);
        v[0].exposure_time = Some(f64::NAN);
        v[1].f_number = Some(f64::INFINITY);
        assert_eq!(detect(&v), Err(SeriesError::IncompleteMetadata { field: MetadataField::ExposureTime, photo: 1 }));
    }

    #[test]
    fn counters_and_times_must_follow() {
        let mut v = series(16);
        v[10].counter = Some(5);
        assert_eq!(detect(&v), Err(SeriesError::CounterGap));
        let mut v = series(16);
        for h in v.iter_mut().skip(8) {
            h.time = h.time.map(|t| CaptureTime { ms: t.ms + 60_000, ..t });
        }
        assert_eq!(detect(&v), Err(SeriesError::TimeGap));
        // an ordinary frame in the set
        let mut v = series(16);
        v[4].index = None;
        assert_eq!(detect(&v), Err(SeriesError::NoIndex(5)));
    }

    /// A missing counter or time is not a gap in it: it names the photo that has none (by input position), in `detect` and in
    /// `check_subset` alike; no pair is skipped without a word.
    #[test]
    fn a_missing_counter_or_time_names_the_photo_and_is_never_skipped() {
        let mut v = series(16);
        v[4].time = None;
        assert_eq!(detect(&v), Err(SeriesError::NoTime(5)));
        assert_eq!(check_subset(&v, 16), Err(SeriesError::NoTime(5)));
        let mut v = series(16);
        v[4].counter = None;
        assert_eq!(detect(&v), Err(SeriesError::NoCounter(5)));
        assert_eq!(check_subset(&v, 16), Err(SeriesError::NoCounter(5)));
        // a subset of two frames far apart, one without a counter: the old subset check passed the pair
        let pair = [hdr(2, 16), FrameHeader { counter: None, ..hdr(9, 16) }];
        assert_eq!(check_subset(&pair, 16), Err(SeriesError::NoCounter(2)));
        let pair = [FrameHeader { time: None, ..hdr(2, 16) }, hdr(9, 16)];
        assert_eq!(check_subset(&pair, 16), Err(SeriesError::NoTime(1)));
        // the first photo without one, whatever the frame order
        let mut v = series(16);
        v[12].time = None;
        v[3].time = None;
        v.reverse();
        assert_eq!(detect(&v), Err(SeriesError::NoTime(4)));
        // every frame without one
        let mut v = series(16);
        v.iter_mut().for_each(|h| h.counter = None);
        assert_eq!(detect(&v), Err(SeriesError::NoCounter(1)));
    }

    /// The counter must step by the frame-number difference, and does not wrap: u32::MAX to 0 is not a step (a burst is
    /// nowhere near 2^32 exposures, so a wrap is a damaged value).
    #[test]
    fn counters_step_by_the_frame_numbers_and_never_wrap() {
        let mut v = series(16);
        for (i, h) in v.iter_mut().enumerate() {
            h.counter = Some(u32::MAX - 20 + i as u32);
        }
        assert!(detect(&v).is_ok(), "the end of the range is no problem while it is reached without wrapping");
        let mut v = series(16);
        for (i, h) in v.iter_mut().enumerate() {
            h.counter = Some((u32::MAX - 7).wrapping_add(i as u32));
        }
        assert_eq!(detect(&v), Err(SeriesError::CounterGap), "MAX -> 0 is no step");
        assert_eq!(check_subset(&v, 16), Err(SeriesError::CounterGap));
        assert_eq!(check_subset(&v[6..9], 16), Err(SeriesError::CounterGap));
        // MAX reached exactly at the last frame: still a series
        let mut v = series(16);
        for (i, h) in v.iter_mut().enumerate() {
            h.counter = Some(u32::MAX - 15 + i as u32);
        }
        assert_eq!(v[15].counter, Some(u32::MAX));
        assert!(detect(&v).is_ok());
        // a subset steps by the number difference: frames 2 and 9 are seven apart
        let pair = |a: u32, b: u32| [FrameHeader { counter: Some(a), ..hdr(2, 16) }, FrameHeader { counter: Some(b), ..hdr(9, 16) }];
        assert_eq!(check_subset(&pair(100, 107), 16), Ok(()));
        assert_eq!(check_subset(&pair(100, 106), 16), Err(SeriesError::CounterGap));
        assert_eq!(check_subset(&pair(100, 108), 16), Err(SeriesError::CounterGap));
        assert_eq!(check_subset(&pair(100, 100), 16), Err(SeriesError::CounterGap));
    }

    #[test]
    fn the_mode_of_a_set_of_frames_is_judged_before_its_completeness() {
        let of = |shots: u16, n: u16| FrameHeader { shot_count: Some(shots), ..hdr(n, shots) };
        let first_half_of_32: Vec<FrameHeader> = (1..=16).map(|n| of(32, n)).collect();
        assert_eq!(series_shot_count(&first_half_of_32), Ok(32), "any frames of a 32-shot series say 32");
        assert_eq!(series_shot_count(&(1..=4).map(|n| of(8, n)).collect::<Vec<_>>()), Ok(8));
        assert_eq!(series_shot_count(&(1..=16).map(|n| of(16, n)).collect::<Vec<_>>()), Ok(16));
        let mixed = vec![of(4, 1), of(4, 2), of(16, 1)];
        assert_eq!(series_shot_count(&mixed), Err(SeriesError::MixedCount(3)));
        assert_eq!(series_shot_count(&[]), Err(SeriesError::Empty));
        // a frame with no shot count is named by its position, whichever it is
        let mut v = series(4);
        v[0].shot_count = None;
        assert_eq!(series_shot_count(&v), Err(SeriesError::NoIndex(1)));
        let mut v = series(4);
        v[2].shot_count = None;
        assert_eq!(series_shot_count(&v), Err(SeriesError::NoIndex(3)));
        assert_eq!(detect(&v), Err(SeriesError::NoIndex(3)));
    }

    /// `detect` and `check_subset` are one check with two scopes: on a set that has as many frames as the series, whatever
    /// `check_subset` refuses `detect` refuses with the same reason, and what `detect` accepts `check_subset` accepts.
    #[test]
    fn detect_and_check_subset_give_one_verdict_on_a_whole_series() {
        type Defect = (&'static str, fn(&mut Vec<FrameHeader>));
        let defects: Vec<Defect> = vec![
            ("none", |_| {}),
            ("camera", |v| v[3].camera = Some("X".into())),
            ("lens missing", |v| v[3].lens = None),
            ("iso", |v| v[3].iso = Some(1)),
            ("geometry", |v| v[3].raw_size = Some((1, 1))),
            ("count", |v| v[3].shot_count = Some(8)),
            ("no index", |v| v[3].index = None),
            ("index past the count", |v| v[3].index = Some(17)),
            ("duplicate", |v| v[3] = v[2].clone()),
            ("counter", |v| v[3].counter = Some(1)),
            ("no counter", |v| v[3].counter = None),
            ("time backwards", |v| v[3].time = ct(0)),
            ("no time", |v| v[3].time = None),
        ];
        for (what, defect) in defects {
            let mut v = series(16);
            defect(&mut v);
            match detect(&v) {
                Ok(_) => assert_eq!(check_subset(&v, 16), Ok(()), "{what}"),
                Err(e) => assert_eq!(check_subset(&v, 16), Err(e), "{what}"),
            }
        }
        // what only the whole series is held to: the spacing of the exposures, and all of the frames
        let mut v = series(16);
        v.iter_mut().skip(8).for_each(|h| h.time = h.time.map(|t| CaptureTime { ms: t.ms + 20_000, ..t }));
        assert_eq!(detect(&v), Err(SeriesError::TimeGap));
        assert_eq!(check_subset(&v, 16), Ok(()), "a subset's spacing is not judged: the frames between may be missing");
        assert_eq!(check_subset(&series(16)[..5], 16), Ok(()));
        assert_eq!(detect(&series(16)[..5]), Err(SeriesError::Missing(6)));
    }

    // ---------------------------------------------------------------------------------------------- spacing

    /// The spacing rule: a gap may differ from the median by half of it, at least `MIN_JITTER_MS`. Exactly that much is
    /// accepted (`>` is strict), one millisecond more is not; both sides of the median, in both regimes of the `max`
    /// (half the median above 500 ms, the floor below it).
    #[test]
    fn spacing_is_judged_against_the_median_with_a_strict_boundary() {
        for median in [0i64, 1, 100, 120, 248, 498, 499, 500, 501, 502, 503, 504, 1000, 1001, 3000, 10_000] {
            let tolerance = (median / 2).max(MIN_JITTER_MS);
            for at in [0usize, 7, 14] {
                let with = |gap: i64| {
                    let mut gaps = [median; 15];
                    gaps[at] = gap;
                    detect(&burst(&gaps, true))
                };
                assert!(with(median + tolerance).is_ok(), "median {median}: a gap of median + {tolerance}");
                assert_eq!(with(median + tolerance + 1), Err(SeriesError::TimeGap), "median {median}: one ms more");
                if median > tolerance {
                    assert!(with(median - tolerance).is_ok(), "median {median}: a gap of median - {tolerance}");
                    assert_eq!(with(median - tolerance - 1), Err(SeriesError::TimeGap), "median {median}: one ms less");
                }
            }
        }
        // the floor is the rule below a 500 ms median and half the median above: 120 ms bursts tolerate 250 ms, not 2 s
        assert_eq!(detect(&burst(&[120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 2_120], true)), Err(SeriesError::TimeGap));
        // a gap of zero between frames and negative gaps
        assert!(detect(&burst(&[0; 15], true)).is_ok());
        assert_eq!(detect(&burst(&[120, 120, -1, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120, 120], true)), Err(SeriesError::TimeGap));
    }

    /// Without a sub-second part the times are whole seconds, cut down: a legitimate 0.12 s burst reads as gaps of 0 and
    /// 1 s and must not be refused for it; a real outlier still is.
    #[test]
    fn times_without_sub_seconds_are_judged_to_the_second() {
        let whole = |step: i64, n: i64| -> Vec<FrameHeader> {
            (1..=n as u16)
                .map(|i| {
                    let mut h = hdr(i, n as u16);
                    h.time = Some(CaptureTime { ms: (5_000 + step * i64::from(i)).div_euclid(1000) * 1000, subsecond: false });
                    h
                })
                .collect()
        };
        for step in [0i64, 60, 120, 480, 999, 1000, 1500, 3000] {
            for n in [4i64, 8, 16, 32] {
                let s = detect(&whole(step, n)).unwrap_or_else(|e| panic!("step {step} ms, {n} frames: {e}"));
                assert!(!s.subsecond_times);
            }
        }
        // the outlier is still found (5 s in a 0.12 s burst)
        let mut v = whole(120, 16);
        v.iter_mut().skip(9).for_each(|h| h.time = h.time.map(|t| CaptureTime { ms: t.ms + 5_000, ..t }));
        assert_eq!(detect(&v), Err(SeriesError::TimeGap));
        // the boundary with the second added to the tolerance: gaps (median 0) up to 250 + 1000 pass
        let gaps = |gap: i64| {
            let mut g = [0i64; 15];
            g[6] = gap;
            detect(&burst(&g, false))
        };
        assert!(gaps(1250).is_ok());
        assert_eq!(gaps(1251), Err(SeriesError::TimeGap));
        // one frame without a sub-second part makes the set a whole-second one
        let mut v = series(16);
        v[3].time = Some(CaptureTime { ms: 5_000 + 120 * 4, subsecond: false });
        assert!(!detect(&v).unwrap().subsecond_times);
        assert!(detect(&series(16)).unwrap().subsecond_times);
    }

    #[test]
    fn spacing_is_judged_against_the_series_own_interval() {
        // no interval set: about 0.12 s; and exactly 0 (same timestamp)
        let spaced = |step: i64, jitter: &dyn Fn(i64) -> i64| -> Vec<FrameHeader> {
            (1..=16u16)
                .map(|i| {
                    let mut h = hdr(i, 16);
                    h.time = ct(5_000 + step * i64::from(i) + jitter(i64::from(i)));
                    h
                })
                .collect()
        };
        assert!(detect(&spaced(120, &|i| (i % 3) * 10)).is_ok());
        assert!(detect(&spaced(0, &|_| 0)).is_ok());
        // user-set intervals of several seconds, with jitter of a few hundred ms
        assert!(detect(&spaced(3_000, &|i| (i % 4 - 1) * 200)).is_ok());
        assert!(detect(&spaced(10_000, &|i| (i % 5 - 2) * 400)).is_ok());
        // one interval far longer than the rest is not one series, at any speed
        for step in [3_000, 120] {
            let mut v = spaced(step, &|_| 0);
            v.iter_mut().skip(9).for_each(|h| h.time = h.time.map(|t| CaptureTime { ms: t.ms + 20_000, ..t }));
            assert_eq!(detect(&v), Err(SeriesError::TimeGap));
        }
        // input order does not matter; a time before the frame before it does
        let mut v = spaced(3_000, &|_| 0);
        v.swap(4, 5);
        assert!(detect(&v).is_ok(), "input order does not matter");
        let mut v = spaced(3_000, &|_| 0);
        v[5].time = ct(0);
        assert_eq!(detect(&v), Err(SeriesError::TimeGap));
    }

    // ---------------------------------------------------------------------------------------------- times

    #[test]
    fn times_are_read_from_date_and_sub_second() {
        let at = |date: &str, sub: &str| capture_time(date, subsecond_ms(sub)).map(|t| t.ms);
        assert_eq!(at("2030:02:01 00:00:00", "15").unwrap() - at("2030:01:31 23:59:59", "9").unwrap(), 1000 - 900 + 150);
        assert_eq!(at("1970:01:01 00:00:00", "0"), Some(0));
        assert_eq!(at("1970:01:01 00:00:01", "5"), Some(1500));
        assert_eq!(at("garbage", "1"), None);
        // a date that is not one, from a hostile file, is no time (and no overflow)
        assert_eq!(at("9223372036854775807:01:01 00:00:00", "1"), None);
        assert_eq!(at("2030:01:01 99:00:00", "1"), None);
        assert_eq!(at("10000:01:01 00:00:00", "1"), None);
        assert_eq!(at("0000:01:01 00:00:00", "1"), None);
        // a date without a time is no capture time, nor is one with a part missing
        for bad in ["2030:05:06", "2030:05:06 ", "2030:05:06 07", "2030:05:06 07:08", "2030:05:06 07:08:09:10", ":::", "", " "] {
            assert_eq!(at(bad, "1"), None, "{bad:?}");
        }
        assert!(at("2030:05:06 07:08:09", "1").is_some());
        assert!(at("2030:05:06 07:08:09\0", "1").is_some(), "the NUL the Exif ASCII ends in");
    }

    /// The edges of every field of a time: hour 23 / 24, minute 59 / 60, second 59 / 60 / 61 (no leap second: a camera writes
    /// none), days 28 to 32 in every kind of month and the leap years 1900, 2000, 2024 and 2100.
    #[test]
    fn impossible_dates_and_times_are_rejected_at_their_edges() {
        let ok = |s: &str| capture_time(s, None).is_some();
        assert!(ok("2030:05:06 23:00:00") && !ok("2030:05:06 24:00:00") && !ok("2030:05:06 25:00:00"));
        assert!(ok("2030:05:06 00:59:00") && !ok("2030:05:06 00:60:00") && !ok("2030:05:06 00:61:00"));
        assert!(ok("2030:05:06 00:00:59") && !ok("2030:05:06 00:00:60") && !ok("2030:05:06 00:00:61"));
        assert!(ok("2030:05:06 00:00:00"));
        for (month, days) in [(1, 31), (2, 28), (3, 31), (4, 30), (5, 31), (6, 30), (7, 31), (8, 31), (9, 30), (10, 31), (11, 30), (12, 31)] {
            assert!(ok(&format!("2023:{month:02}:{days:02} 12:00:00")), "last day of month {month}");
            assert!(!ok(&format!("2023:{month:02}:{:02} 12:00:00", days + 1)), "day {} of month {month}", days + 1);
            assert!(!ok(&format!("2023:{month:02}:00 12:00:00")), "day 0 of month {month}");
        }
        assert!(!ok("2023:00:10 12:00:00") && !ok("2023:13:10 12:00:00"));
        for (year, leap) in [(1900, false), (2000, true), (2024, true), (2100, false), (2023, false), (2400, true)] {
            assert_eq!(ok(&format!("{year}:02:29 12:00:00")), leap, "Feb 29 {year}");
            assert!(ok(&format!("{year}:02:28 12:00:00")), "Feb 28 {year}");
            assert!(!ok(&format!("{year}:02:30 12:00:00")), "Feb 30 {year}");
        }
        // the leap day is a real day: the next midnight is 86 400 s later, and in a century year it is not
        let ms = |s: &str| capture_time(s, None).unwrap().ms;
        assert_eq!(ms("2024:03:01 00:00:00") - ms("2024:02:29 00:00:00"), 86_400_000);
        assert_eq!(ms("2000:03:01 00:00:00") - ms("2000:02:29 00:00:00"), 86_400_000);
        assert_eq!(ms("1900:03:01 00:00:00") - ms("1900:02:28 00:00:00"), 86_400_000);
        assert_eq!(ms("2030:01:01 00:00:00") - ms("2029:12:31 23:59:59"), 1000);
    }

    #[test]
    fn sub_seconds_are_digits_truncated_to_milliseconds() {
        for (s, ms) in [
            ("0", 0u16),
            ("1", 100),
            ("5", 500),
            ("9", 900),
            ("00", 0),
            ("05", 50),
            ("12", 120),
            ("99", 990),
            ("000", 0),
            ("007", 7),
            ("123", 123),
            ("999", 999),
        ] {
            assert_eq!(subsecond_ms(s), Some(ms), "{s:?}");
        }
        // more than three digits: the rest is cut off, not rounded
        for (s, ms) in [("0004", 0u16), ("1234", 123), ("9999", 999), ("12345678", 123), ("0999", 99)] {
            assert_eq!(subsecond_ms(s), Some(ms), "{s:?}");
        }
        assert_eq!(subsecond_ms(" 12 "), Some(120));
        assert_eq!(subsecond_ms("12\0\0"), Some(120));
        // anything but digits is no sub-second, not a different number
        for bad in ["", " ", "\0", "1.5", ".5", "-1", "+1", "1e2", "1 2", "12a", "a12", "０１２", "0x1", "１"] {
            assert_eq!(subsecond_ms(bad), None, "{bad:?}");
        }
        assert_eq!(capture_time("2030:05:06 07:08:09", Some(120)).map(|t| t.subsecond), Some(true));
        assert_eq!(capture_time("2030:05:06 07:08:09", None).map(|t| t.subsecond), Some(false));
    }

    // ---------------------------------------------------------------------------------------------- header reading

    /// A synthetic NEF with the maker note of a pixel-shift frame (all values invented). Every field can be changed or
    /// removed; a tag set to `None` is absent from the file.
    #[derive(Clone)]
    struct Spec {
        number_tag: Option<Vec<u8>>,
        mode_tag: Option<Vec<u8>>,
        make: Option<&'static str>,
        model: Option<&'static str>,
        /// The note's own bytes, instead of the Nikon version-3 note the other fields make.
        maker: Option<Vec<u8>>,
        exif: bool,
        date: Option<&'static str>,
        sub: Option<&'static str>,
        counter: Option<Value>,
        area: Option<Value>,
        region: Option<Value>,
        wb: Option<Value>,
        exposure: Option<Value>,
        fnumber: Option<Value>,
        iso: Option<Value>,
        bias: Option<Value>,
        lens: Option<&'static str>,
        raw: bool,
        /// More maker note tags, set last (so they replace the ones above).
        note: Vec<(u16, Value)>,
    }

    impl Spec {
        /// Frame `index` of a series of `count` shots, as the Z 8 writes it.
        fn frame(index: u8, count: u16) -> Spec {
            let mode = match count {
                4 => 1,
                8 => 2,
                16 => 3,
                32 => 4,
                _ => 0,
            };
            let slot = if count == 8 && index > 4 { index + 12 } else { index };
            Spec::with(index, mode, slot)
        }

        fn with(index: u8, mode: u8, slot: u8) -> Spec {
            let mut a = vec![0u8; 16];
            a[NUMBER_BYTE] = index;
            let mut b = vec![0u8; 28];
            b[MODE_BYTE] = mode;
            b[SLOT_BYTE] = slot;
            Spec {
                number_tag: Some(a),
                mode_tag: Some(b),
                make: Some("NIKON CORPORATION"),
                model: Some("NIKON Z 8"),
                maker: None,
                exif: true,
                date: Some("2030:05:06 07:08:09"),
                sub: Some("12"),
                counter: Some(Value::Long(vec![700 + u32::from(index)])),
                area: Some(Value::Short(vec![4, 4, 72, 52])),
                region: Some(Value::Short(vec![11, 80, 60, 80, 60, 0, 0])),
                wb: Some(Value::Rational(vec![rational(1.8), rational(1.4), rational(1.0), rational(1.0)])),
                exposure: Some(Value::Rational(vec![rational(0.01)])),
                fnumber: Some(Value::Rational(vec![rational(5.6)])),
                iso: Some(Value::Short(vec![64])),
                bias: Some(Value::SRational(vec![(0, 1)])),
                lens: Some("TEST LENS"),
                raw: true,
                note: Vec::new(),
            }
        }

        fn note_ifd(&self) -> IfdBuilder {
            let mut note = IfdBuilder::new();
            // 0x0034 (16 in every mode) and 0x0054 (the sensor position) are in the file and are not read
            note.set(0x0034, Value::Short(vec![16]));
            let mut pos = vec![0u8; 20];
            pos[4..8].copy_from_slice(&(-250i32).to_le_bytes());
            note.set(0x0054, Value::Undefined(pos));
            for (tag, value) in [
                (tag::FRAME_INDEX_A, self.number_tag.clone().map(Value::Undefined)),
                (tag::FRAME_INDEX_B, self.mode_tag.clone().map(Value::Undefined)),
                (tag::EXPOSURE_COUNTER, self.counter.clone()),
                (tag::IMAGE_AREA, self.area.clone()),
                (tag::SENSOR_REGION, self.region.clone()),
                (tag::WHITE_BALANCE, self.wb.clone()),
            ] {
                if let Some(v) = value {
                    note.set(tag, v);
                }
            }
            for (tag, value) in &self.note {
                note.set(*tag, value.clone());
            }
            note
        }

        /// The file's bytes; `tail` is appended after the TIFF stream.
        fn build(&self) -> Vec<u8> {
            let maker = self.maker.clone().unwrap_or_else(|| {
                let mut maker = b"Nikon\0\x02\0\0\0".to_vec();
                maker.extend(TiffWriter::new(ByteOrder::Little, false).write(&[self.note_ifd()]).unwrap());
                maker
            });
            let mut exif = IfdBuilder::new();
            exif.set(t::MAKER_NOTE, Value::Undefined(maker));
            for (tag, value) in [
                (t::EXPOSURE_TIME, self.exposure.clone()),
                (t::F_NUMBER, self.fnumber.clone()),
                (t::ISO_SPEED, self.iso.clone()),
                (t::EXPOSURE_BIAS, self.bias.clone()),
                (t::DATE_TIME_ORIGINAL, self.date.map(|d| Value::Ascii(d.into()))),
                (t::SUBSEC_TIME_ORIGINAL, self.sub.map(|d| Value::Ascii(d.into()))),
                (t::LENS_MODEL, self.lens.map(|d| Value::Ascii(d.into()))),
            ] {
                if let Some(v) = value {
                    exif.set(tag, v);
                }
            }
            let mut ifd0 = IfdBuilder::new();
            if let Some(m) = self.make {
                ifd0.set(t::MAKE, Value::Ascii(m.into()));
            }
            if let Some(m) = self.model {
                ifd0.set(t::MODEL, Value::Ascii(m.into()));
            }
            if self.raw {
                let mut raw = IfdBuilder::new();
                raw.set(t::IMAGE_WIDTH, Value::Long(vec![80]));
                raw.set(t::IMAGE_LENGTH, Value::Long(vec![60]));
                ifd0.add_sub_ifd(raw);
            }
            if self.exif {
                ifd0.set_child(t::EXIF_IFD, exif);
            }
            TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
        }
    }

    fn synthetic(index: u8, count: u16) -> Vec<u8> {
        Spec::frame(index, count).build()
    }

    fn header_of(spec: &Spec) -> Result<FrameHeader, HeaderError> {
        read_header(&spec.build())
    }

    #[test]
    fn a_header_is_read_from_a_synthetic_maker_note() {
        let h = read_header(&synthetic(7, 16)).unwrap();
        assert_eq!((h.shot_count, h.index, h.counter), (Some(16), Some(7), Some(707)));
        assert_eq!(h.raw_size, Some((80, 60)));
        assert_eq!(h.image_area, Some([4, 4, 72, 52]));
        assert_eq!(h.sensor_region, Some([11, 80, 60, 80, 60, 0, 0]));
        assert_eq!(h.camera.as_deref(), Some("NIKON CORPORATION NIKON Z 8"));
        assert_eq!(h.lens.as_deref(), Some("TEST LENS"));
        assert!((h.exposure_time.unwrap() - 0.01).abs() < 1e-6);
        assert!((h.f_number.unwrap() - 5.6).abs() < 1e-3);
        assert_eq!((h.iso, h.exposure_bias), (Some(64), Some(0.0)));
        assert_eq!(h.white_balance.map(|w| w.map(|v| (v * 10.0).round() as i32)), Some([18, 14, 10, 10]));
        assert!(h.unusable.is_empty(), "{:?}", h.unusable);
        let t = h.time.unwrap();
        assert!(t.subsecond);
        assert_eq!(t.ms % 1000, 120, "SubSecTimeOriginal \"12\" is 120 ms");
        assert_eq!(read_header(&Spec { number_tag: None, mode_tag: None, ..Spec::frame(1, 16) }.build()), Err(HeaderError::NotPixelShift));
        assert_eq!(read_header(b"not a tiff"), Err(HeaderError::NotTiff));
    }

    /// The shot count is the mode byte (`0x005e` byte 4), whatever `0x0034` says (16 in every mode on the Z 8); a lone
    /// frame (mode 0) is no pixel-shift frame and an unknown mode is refused, not guessed.
    #[test]
    fn the_shot_count_is_the_mode_byte_and_not_tag_0x0034() {
        for (mode, shots) in [(1u8, 4u16), (2, 8), (3, 16), (4, 32)] {
            for t34 in [16u16, 4, 99, 0] {
                let spec = Spec { note: vec![(0x0034, Value::Short(vec![t34]))], ..Spec::with(1, mode, 1) };
                let h = header_of(&spec).unwrap();
                assert_eq!((h.shot_count, h.index), (Some(shots), Some(1)), "mode {mode}, 0x0034 = {t34}");
            }
        }
        assert_eq!(header_of(&Spec::with(0, 0, 0)), Err(HeaderError::NotPixelShift), "a lone frame");
        for mode in [5u8, 9, 255] {
            assert_eq!(header_of(&Spec::with(1, mode, 1)), Err(HeaderError::UnknownMode(mode)));
        }
    }

    /// The placement slot must be the one the mode gives the frame number: the number itself, except 17 to 20 for frames
    /// 5 to 8 of an 8-shot series. A frame that breaks the rule, or whose number is outside the series, has no number.
    #[test]
    fn the_slot_must_match_the_frame_number_of_the_mode() {
        let number = |mode: u8, n: u8, slot: u8| header_of(&Spec::with(n, mode, slot)).unwrap().index;
        for n in 1..=4u8 {
            assert_eq!(number(1, n, n), Some(u16::from(n)), "4 shots");
        }
        for n in 1..=8u8 {
            assert_eq!(number(2, n, if n > 4 { n + 12 } else { n }), Some(u16::from(n)), "8 shots, frame {n}");
        }
        for n in 1..=16u8 {
            assert_eq!(number(3, n, n), Some(u16::from(n)), "16 shots");
        }
        for n in 1..=32u8 {
            assert_eq!(number(4, n, n), Some(u16::from(n)), "32 shots");
        }
        // the slot of another mode's rule, a slot out of step, numbers outside the series
        assert_eq!(number(2, 5, 5), None, "8 shots, frame 5 in slot 5");
        assert_eq!(number(2, 2, 14), None, "8 shots, frame 2 in slot 14");
        assert_eq!(number(3, 3, 4), None, "16 shots, slot 4 for frame 3");
        assert_eq!(number(4, 20, 8), None, "32 shots, slot 8 for frame 20");
        assert_eq!(number(1, 1, 17), None, "4 shots, slot 17");
        assert_eq!(number(1, 5, 5), None, "4 shots, frame 5");
        assert_eq!(number(2, 9, 21), None, "8 shots, frame 9");
        assert_eq!(number(4, 33, 33), None, "32 shots, frame 33");
        assert_eq!(number(3, 0, 0), None, "frame 0");
        // and the file says so: the number is no frame number
        assert_eq!(header_of(&Spec::with(5, 2, 5)).unwrap().unusable, vec![MetadataField::FrameNumber]);
        assert!(header_of(&Spec::with(5, 2, 17)).unwrap().unusable.is_empty());
    }

    /// Every way a file can fail to be a frame has its own verdict.
    #[test]
    fn each_header_error_has_its_own_cause() {
        let ok = Spec::frame(3, 16);
        // not a TIFF at all, and a TIFF header whose first directory is nowhere
        assert_eq!(read_header(b"this is not a TIFF stream"), Err(HeaderError::NotTiff));
        assert_eq!(read_header(b"\xff\xd8\xff\xe0 a JPEG"), Err(HeaderError::NotTiff));
        assert_eq!(read_header(&[b'I', b'I', 42, 0, 0xf0, 0x0f, 0, 0, 0, 0, 0, 0]), Err(HeaderError::Malformed));
        assert_eq!(read_header(&[b'I', b'I', 42, 0]), Err(HeaderError::Malformed), "a header cut short");
        // a Nikon file with no Exif IFD, with Exif but no maker note, with a note nothing can read
        assert_eq!(header_of(&Spec { exif: false, ..ok.clone() }), Err(HeaderError::NoExifIfd));
        let no_note = {
            let mut exif = IfdBuilder::new();
            exif.set(t::DATE_TIME_ORIGINAL, Value::Ascii("2030:05:06 07:08:09".into()));
            let mut ifd0 = IfdBuilder::new();
            ifd0.set(t::MAKE, Value::Ascii("NIKON CORPORATION".into()));
            ifd0.set_child(t::EXIF_IFD, exif);
            TiffWriter::new(ByteOrder::Little, false).write(&[ifd0]).unwrap()
        };
        assert_eq!(read_header(&no_note), Err(HeaderError::NoMakerNote));
        for junk in [&b"Nikon\0\x02\0\0\0 not a TIFF header"[..], b"Nikon\0\x02\0\0\0II*\0\xff\xff\xff\x7f", b"Nikon\0\x02"] {
            assert_eq!(header_of(&Spec { maker: Some(junk.to_vec()), ..ok.clone() }), Err(HeaderError::MakerNoteUnreadable), "{junk:?}");
        }
        // not a Nikon frame: a lone frame, no tags at all, another make, another note layout
        assert_eq!(header_of(&Spec::with(0, 0, 0)), Err(HeaderError::NotPixelShift));
        assert_eq!(header_of(&Spec { number_tag: None, mode_tag: None, ..ok.clone() }), Err(HeaderError::NotPixelShift));
        assert_eq!(header_of(&Spec::with(1, 77, 1)), Err(HeaderError::UnknownMode(77)));
        // a pixel-shift note with one of its tags, or one too short for the byte read, is a damaged frame, not an ordinary one
        assert_eq!(header_of(&Spec { number_tag: None, ..ok.clone() }), Err(HeaderError::IncompletePixelShiftTags), "no 0x0056");
        assert_eq!(header_of(&Spec { mode_tag: None, ..ok.clone() }), Err(HeaderError::IncompletePixelShiftTags), "no 0x005e");
        let short = |n: usize, tag: u8| {
            let mut s = ok.clone();
            let v = if tag == 0 { &mut s.number_tag } else { &mut s.mode_tag };
            v.as_mut().unwrap().truncate(n);
            header_of(&s)
        };
        assert_eq!(short(9, 0).map(|h| h.index), Ok(Some(3)), "0x0056 long enough for byte 8");
        assert_eq!(short(8, 0), Err(HeaderError::IncompletePixelShiftTags), "0x0056 one byte too short");
        assert_eq!(short(0, 0), Err(HeaderError::IncompletePixelShiftTags));
        assert_eq!(short(6, 1).map(|h| h.index), Ok(Some(3)), "0x005e long enough for byte 5");
        assert_eq!(short(5, 1), Err(HeaderError::IncompletePixelShiftTags), "0x005e one byte too short for the slot");
        assert_eq!(short(4, 1), Err(HeaderError::IncompletePixelShiftTags), "no mode byte");
        assert_eq!(short(0, 1), Err(HeaderError::IncompletePixelShiftTags));
        // a lone frame's note may be short: mode 0 needs only the mode byte
        let mut lone = Spec::with(0, 0, 0);
        lone.mode_tag.as_mut().unwrap().truncate(5);
        lone.number_tag = None;
        assert_eq!(header_of(&lone), Err(HeaderError::NotPixelShift));
        // every one of them has a message
        for e in [
            HeaderError::NotTiff,
            HeaderError::Malformed,
            HeaderError::NoExifIfd,
            HeaderError::NoMakerNote,
            HeaderError::MakerNoteUnreadable,
            HeaderError::NotPixelShift,
            HeaderError::IncompletePixelShiftTags,
            HeaderError::UnknownMode(9),
            HeaderError::Unreadable("x".into()),
        ] {
            assert!(!e.to_string().is_empty());
        }
    }

    /// The Nikon tag meanings belong to Nikon's version-3 maker note: the same tag numbers in a note of another make, or of
    /// another layout, are not pixel-shift tags.
    #[test]
    fn only_a_nikon_version_3_note_is_read_as_one() {
        let ok = header_of(&Spec::frame(3, 16)).unwrap();
        assert_eq!(ok.index, Some(3));
        for make in ["SONY", "FUJIFILM", "Canon", "", "NIKO", "NIKO N"] {
            assert_eq!(header_of(&Spec { make: Some(make), ..Spec::frame(3, 16) }), Err(HeaderError::NotPixelShift), "make {make:?}");
        }
        assert_eq!(header_of(&Spec { make: None, ..Spec::frame(3, 16) }), Err(HeaderError::NotPixelShift), "no make");
        for make in ["nikon", "Nikon Corporation", "NIKON", "NIKON CORPORATION"] {
            assert_eq!(header_of(&Spec { make: Some(make), ..Spec::frame(3, 16) }).map(|h| h.index), Ok(Some(3)), "make {make:?}");
        }
        // a Nikon file whose note is another layout and carries tags with these numbers (version 1: IFD at +8, offsets from
        // the TIFF header; no header at all: a plain IFD at the note's start)
        let raw_note = |head: &[u8], at: u32| -> Vec<u8> {
            let data = at + head.len() as u32 + 2 + 24 + 4;
            let mut n = head.to_vec();
            n.extend_from_slice(&2u16.to_le_bytes());
            for (tag, len, off) in [(0x0056u16, 16u32, data), (0x005e, 28, data + 16)] {
                n.extend_from_slice(&tag.to_le_bytes());
                n.extend_from_slice(&7u16.to_le_bytes());
                n.extend_from_slice(&len.to_le_bytes());
                n.extend_from_slice(&off.to_le_bytes());
            }
            n.extend_from_slice(&0u32.to_le_bytes());
            let mut a = vec![0u8; 16];
            a[NUMBER_BYTE] = 3;
            let mut b = vec![0u8; 28];
            b[MODE_BYTE] = 3;
            b[SLOT_BYTE] = 3;
            n.extend(a);
            n.extend(b);
            n
        };
        for head in [&b"Nikon\0\x01\0"[..], b""] {
            // build once to learn where the note lies, then with its offsets
            let first = Spec { maker: Some(raw_note(head, 0)), ..Spec::frame(3, 16) }.build();
            let at = Tiff::parse(&first).unwrap().exif().unwrap().get(t::MAKER_NOTE).unwrap().offset;
            let bytes = Spec { maker: Some(raw_note(head, at as u32)), ..Spec::frame(3, 16) }.build();
            let note = {
                let tiff = Tiff::parse(&bytes).unwrap();
                let e = tiff.exif().unwrap().get(t::MAKER_NOTE).unwrap().clone();
                makernote::parse_makernote(&bytes, e.offset, e.count() as u64, tiff.order, "NIKON").unwrap()
            };
            assert_ne!(note.kind, MakerNoteKind::NikonV3, "{head:?}");
            assert!(note.ifd.bytes(tag::FRAME_INDEX_B).is_some_and(|b| b.get(MODE_BYTE) == Some(&3)), "the note does carry the tags ({head:?})");
            assert_eq!(read_header(&bytes), Err(HeaderError::NotPixelShift), "{head:?}");
        }
    }

    /// A file's own values, wrong in type, length or range, are never turned into other values: the field is absent from the
    /// header and listed as unusable. 65 535 fits a Short, 65 536 and 65 537 do not and do not wrap to 0 and 1.
    #[test]
    fn file_numbers_that_do_not_fit_make_the_field_absent_never_wrapped() {
        let area = |v: Vec<u32>| header_of(&Spec { area: Some(Value::Long(v)), ..Spec::frame(3, 16) }).unwrap();
        assert_eq!(area(vec![0, 0, 65_535, 65_535]).image_area, Some([0, 0, 65_535, 65_535]));
        for bad in [65_536u32, 65_537, u32::MAX] {
            let h = area(vec![0, 0, bad, 52]);
            assert_eq!((h.image_area, h.unusable.clone()), (None, vec![MetadataField::ImageArea]), "{bad}");
        }
        let region = header_of(&Spec { region: Some(Value::Long(vec![1, 2, 3, 4, 5, 6, 65_536])), ..Spec::frame(3, 16) }).unwrap();
        assert_eq!((region.sensor_region, region.unusable), (None, vec![MetadataField::SensorRegion]));
        // the counter: u32::MAX is the largest, one more (a 64-bit value) is no counter and not 0
        let counter = |v: Value| header_of(&Spec { counter: Some(v), ..Spec::frame(3, 16) }).unwrap();
        assert_eq!(counter(Value::Long(vec![u32::MAX])).counter, Some(u32::MAX));
        let h = counter(Value::Long8(vec![u64::from(u32::MAX) + 1]));
        assert_eq!((h.counter, h.unusable), (None, vec![MetadataField::Counter]));
        let h = counter(Value::Long8(vec![u64::MAX]));
        assert_eq!(h.counter, None);
        assert_eq!(counter(Value::Long8(vec![u64::from(u32::MAX)])).counter, Some(u32::MAX));
        // ISO the same way
        let h = header_of(&Spec { iso: Some(Value::Long8(vec![u64::from(u32::MAX) + 1])), ..Spec::frame(3, 16) }).unwrap();
        assert_eq!((h.iso, h.unusable), (None, vec![MetadataField::Iso]));
    }

    /// Absent, wrong-length and not-finite fields: `None`, told apart in `unusable` (absent ones are not listed).
    #[test]
    fn absent_wrong_length_and_not_finite_fields_are_none_and_told_apart() {
        let base = header_of(&Spec::frame(3, 16)).unwrap();
        assert!(base.unusable.is_empty());
        // absent: None and not listed
        let absent = header_of(&Spec {
            lens: None,
            exposure: None,
            fnumber: None,
            iso: None,
            bias: None,
            wb: None,
            area: None,
            region: None,
            counter: None,
            date: None,
            sub: None,
            raw: false,
            model: None,
            ..Spec::frame(3, 16)
        })
        .unwrap();
        assert_eq!(
            (absent.lens, absent.exposure_time, absent.f_number, absent.iso, absent.exposure_bias, absent.white_balance),
            (None, None, None, None, None, None)
        );
        assert_eq!((absent.image_area, absent.sensor_region, absent.counter, absent.time, absent.raw_size), (None, None, None, None, None));
        assert_eq!(absent.camera.as_deref(), Some("NIKON CORPORATION"), "a make without a model is still the make");
        assert!(absent.unusable.is_empty(), "{:?}", absent.unusable);
        // wrong length: the tag is there and unusable
        for (what, spec, field) in [
            ("image area of 3", Spec { area: Some(Value::Short(vec![1, 2, 3])), ..Spec::frame(3, 16) }, MetadataField::ImageArea),
            ("image area of 5", Spec { area: Some(Value::Short(vec![1, 2, 3, 4, 5])), ..Spec::frame(3, 16) }, MetadataField::ImageArea),
            ("image area empty", Spec { area: Some(Value::Short(vec![])), ..Spec::frame(3, 16) }, MetadataField::ImageArea),
            ("image area text", Spec { area: Some(Value::Ascii("abcd".into())), ..Spec::frame(3, 16) }, MetadataField::ImageArea),
            ("region of 6", Spec { region: Some(Value::Short(vec![1; 6])), ..Spec::frame(3, 16) }, MetadataField::SensorRegion),
            ("region of 8", Spec { region: Some(Value::Short(vec![1; 8])), ..Spec::frame(3, 16) }, MetadataField::SensorRegion),
            ("white balance of 3", Spec { wb: Some(Value::Double(vec![1.0; 3])), ..Spec::frame(3, 16) }, MetadataField::WhiteBalance),
            ("white balance of 5", Spec { wb: Some(Value::Double(vec![1.0; 5])), ..Spec::frame(3, 16) }, MetadataField::WhiteBalance),
            ("white balance NaN", Spec { wb: Some(Value::Double(vec![1.0, f64::NAN, 1.0, 1.0])), ..Spec::frame(3, 16) }, MetadataField::WhiteBalance),
            (
                "white balance inf",
                Spec { wb: Some(Value::Double(vec![1.0, 1.0, f64::INFINITY, 1.0])), ..Spec::frame(3, 16) },
                MetadataField::WhiteBalance,
            ),
            ("exposure time NaN", Spec { exposure: Some(Value::Double(vec![f64::NAN])), ..Spec::frame(3, 16) }, MetadataField::ExposureTime),
            ("f-number inf", Spec { fnumber: Some(Value::Double(vec![f64::INFINITY])), ..Spec::frame(3, 16) }, MetadataField::FNumber),
            ("bias NaN", Spec { bias: Some(Value::Double(vec![f64::NAN])), ..Spec::frame(3, 16) }, MetadataField::ExposureBias),
            ("a date that is not one", Spec { date: Some("2030:02:30 00:00:00"), ..Spec::frame(3, 16) }, MetadataField::CaptureTime),
            ("a date with no time", Spec { date: Some("2030:02:20"), ..Spec::frame(3, 16) }, MetadataField::CaptureTime),
            ("a sub-second with a point", Spec { sub: Some("1.5"), ..Spec::frame(3, 16) }, MetadataField::SubSecond),
        ] {
            let h = header_of(&spec).unwrap();
            assert_eq!(h.unusable, vec![field], "{what}");
            let none = match field {
                MetadataField::ImageArea => h.image_area.is_none(),
                MetadataField::SensorRegion => h.sensor_region.is_none(),
                MetadataField::WhiteBalance => h.white_balance.is_none(),
                MetadataField::ExposureTime => h.exposure_time.is_none(),
                MetadataField::FNumber => h.f_number.is_none(),
                MetadataField::ExposureBias => h.exposure_bias.is_none(),
                MetadataField::CaptureTime => h.time.is_none(),
                MetadataField::SubSecond => h.time.is_some_and(|t| !t.subsecond),
                _ => false,
            };
            assert!(none, "{what}");
        }
        // sub-second digits in the file: 0, 1, 3 and 4 of them
        for (sub, ms) in [("0", 0i64), ("1", 100), ("123", 123), ("1234", 123)] {
            let h = header_of(&Spec { sub: Some(sub), ..Spec::frame(3, 16) }).unwrap();
            assert_eq!(h.time.unwrap().ms % 1000, ms, "{sub:?}");
        }
        let h = header_of(&Spec { sub: None, ..Spec::frame(3, 16) }).unwrap();
        assert_eq!((h.time.unwrap().ms % 1000, h.time.unwrap().subsecond, h.unusable), (0, false, vec![]));
    }

    // ---------------------------------------------------------------------------------------------- the prefix

    /// A cut anywhere in a file gives the verdict of the whole file, once `read_header_with` has read on: whatever the
    /// prefix lacked (the maker note, an entry of it, an Exif string, the raw IFD) is never silently absent from the result.
    #[test]
    fn every_prefix_of_a_file_gives_the_whole_files_header() {
        use std::cell::Cell;
        let specs = [
            Spec::frame(3, 16),
            Spec::frame(7, 8),
            Spec::with(0, 0, 0),
            Spec { make: Some("SONY"), ..Spec::frame(3, 16) },
            Spec { number_tag: None, ..Spec::frame(3, 16) },
            Spec { exif: false, ..Spec::frame(3, 16) },
        ];
        for (n, spec) in specs.iter().enumerate() {
            let file = spec.build();
            let want = read_header(&file);
            let calls = Cell::new(0u32);
            let mut first_without_a_read = None;
            for cut in 0..=file.len() {
                let before = calls.get();
                let got = read_header_with(&file[..cut], file.len() as u64, || {
                    calls.set(calls.get() + 1);
                    Ok(file.clone())
                });
                assert_eq!(got, want, "spec {n}, prefix of {cut} of {} bytes", file.len());
                if calls.get() == before && first_without_a_read.is_none() {
                    first_without_a_read = Some(cut);
                }
                if cut == file.len() {
                    assert_eq!(calls.get(), before, "the prefix is the whole file: no second read");
                }
            }
            // a pixel-shift frame is read whole until the prefix holds all the reader needs, and not after
            if want.is_ok() {
                let tiff = Tiff::parse(&file).unwrap();
                let note = tiff.exif().unwrap().get(t::MAKER_NOTE).unwrap();
                let first = first_without_a_read.unwrap();
                assert!(
                    first >= note.offset as usize + note.count(),
                    "spec {n}: answered from {first} bytes, the note ends at {}",
                    note.offset as usize + note.count()
                );
            }
        }
    }

    /// The maker note straddling the prefix: its end one byte past, exactly at and one byte before the prefix's end, and the
    /// whole file after it, all give the header the whole file gives.
    #[test]
    fn a_maker_note_cut_by_the_prefix_gives_the_whole_files_header() {
        use std::cell::Cell;
        let file = synthetic(5, 16);
        let want = read_header(&file).unwrap();
        let tiff = Tiff::parse(&file).unwrap();
        let e = tiff.exif().unwrap().get(t::MAKER_NOTE).unwrap();
        let end = e.offset as usize + e.count();
        for cut in [e.offset as usize, end - 100, end - 1, end, end + 1, end + 100] {
            let cut = cut.min(file.len());
            let calls = Cell::new(0);
            let got = read_header_with(&file[..cut], file.len() as u64, || {
                calls.set(calls.get() + 1);
                Ok(file.clone())
            })
            .unwrap();
            assert_eq!(got, want, "note ends at {end}, prefix {cut}");
            if cut < end {
                assert_eq!(calls.get(), 1, "a cut note is read on from the file (prefix {cut}, note ends at {end})");
            }
        }
    }

    /// A note that fits the prefix whose values lie past it: the entries are dropped by the parser without a word (no
    /// error), so a header from the prefix would lack them. Here the two tags that say it is a pixel-shift frame are past
    /// the prefix: the prefix alone says "an ordinary frame".
    #[test]
    fn note_values_past_the_prefix_are_read_from_the_whole_file() {
        use std::cell::Cell;
        // a version-3 note whose IFD is in the note and whose values are appended to the file, after everything
        let note = |value_at: u32| -> Vec<u8> {
            let mut n = b"Nikon\0\x02\0\0\0".to_vec();
            n.extend_from_slice(b"II*\0");
            n.extend_from_slice(&8u32.to_le_bytes());
            n.extend_from_slice(&3u16.to_le_bytes());
            // an entry whose value is in the entry itself, so that the note is not empty without the other two
            n.extend_from_slice(&0x0034u16.to_le_bytes());
            n.extend_from_slice(&3u16.to_le_bytes());
            n.extend_from_slice(&1u32.to_le_bytes());
            n.extend_from_slice(&[16, 0, 0, 0]);
            for (tag, len, off) in [(0x0056u16, 16u32, value_at), (0x005e, 28, value_at + 16)] {
                n.extend_from_slice(&tag.to_le_bytes());
                n.extend_from_slice(&7u16.to_le_bytes());
                n.extend_from_slice(&len.to_le_bytes());
                n.extend_from_slice(&off.to_le_bytes());
            }
            n.extend_from_slice(&0u32.to_le_bytes());
            n
        };
        let tail = {
            let mut a = vec![0u8; 16];
            a[NUMBER_BYTE] = 9;
            let mut b = vec![0u8; 28];
            b[MODE_BYTE] = 3;
            b[SLOT_BYTE] = 9;
            [a, b].concat()
        };
        let spec = |n: Vec<u8>| Spec { maker: Some(n), ..Spec::frame(9, 16) };
        let first = spec(note(0)).build();
        let at = Tiff::parse(&first).unwrap().exif().unwrap().get(t::MAKER_NOTE).unwrap().offset as u32;
        let tail_at = first.len() as u32;
        // offsets are relative to the note's embedded header, 10 bytes in
        let mut file = spec(note(tail_at - (at + 10))).build();
        assert_eq!(file.len() as u32, tail_at, "the note has the same size with real offsets");
        file.extend_from_slice(&tail);
        let whole = read_header(&file).unwrap();
        assert_eq!((whole.index, whole.shot_count), (Some(9), Some(16)));
        let calls = Cell::new(0);
        let full = || {
            calls.set(calls.get() + 1);
            Ok(file.clone())
        };
        // the prefix ends where the note's own bytes do: the entries are listed, their values are not there
        let prefix = &file[..tail_at as usize];
        assert_eq!(read_header(prefix), Err(HeaderError::NotPixelShift), "what the prefix alone says");
        assert_eq!(read_header_with(prefix, file.len() as u64, full).unwrap(), whole);
        assert_eq!(calls.get(), 1);
        // one byte short of the number tag's, then the whole of it
        for cut in [tail_at as usize + 1, tail_at as usize + 43, tail_at as usize + 44] {
            calls.set(0);
            let got = read_header_with(&file[..cut], file.len() as u64, || {
                calls.set(calls.get() + 1);
                Ok(file.clone())
            });
            assert_eq!(got.as_ref(), Ok(&whole), "prefix {cut}");
            assert_eq!(calls.get(), u32::from(cut < file.len()), "prefix {cut} of {}", file.len());
        }
    }

    /// The whole file is read when the start is not enough, and only then: an ordinary frame, a file of another make, an
    /// unknown mode and a file that is not a TIFF are judged from the prefix; a read that fails says so.
    #[test]
    fn the_whole_file_is_read_only_for_what_the_start_could_not_show() {
        use std::cell::Cell;
        let calls = Cell::new(0u32);
        let reads = |bytes: &Vec<u8>| {
            let bytes = bytes.clone();
            let calls = &calls;
            move || {
                calls.set(calls.get() + 1);
                Ok(bytes)
            }
        };
        let file = synthetic(3, 16);
        let long = file.len() as u64 + 10_000_000;
        let note_at = Tiff::parse(&file).unwrap().exif().unwrap().get(t::MAKER_NOTE).unwrap().offset as usize;
        // the prefix is enough
        assert_eq!(read_header_with(&file, file.len() as u64, reads(&file)).unwrap().index, Some(3));
        assert_eq!(calls.get(), 0);
        // the file is longer than the prefix, which holds all that is needed: no second read
        assert_eq!(read_header_with(&file, long, reads(&file)).unwrap().index, Some(3));
        assert_eq!(calls.get(), 0, "a complete read of a long file's start");
        // ordinary frames, other makes, unknown modes, other files: judged from the start
        for (what, bytes, want) in [
            ("a lone frame", Spec::with(0, 0, 0).build(), HeaderError::NotPixelShift),
            ("no pixel-shift tags", Spec { number_tag: None, mode_tag: None, ..Spec::frame(1, 16) }.build(), HeaderError::NotPixelShift),
            ("another make", Spec { make: Some("SONY"), ..Spec::frame(3, 16) }.build(), HeaderError::NotPixelShift),
            ("an unknown mode", Spec::with(1, 9, 1).build(), HeaderError::UnknownMode(9)),
            ("a JPEG", b"\xff\xd8\xff\xe0\0\x10JFIF\0 and the rest of it".to_vec(), HeaderError::NotTiff),
        ] {
            assert_eq!(read_header_with(&bytes, bytes.len() as u64 + 5_000_000, reads(&bytes)), Err(want), "{what}");
            assert_eq!(calls.get(), 0, "{what}: not re-read");
        }
        // what a longer read may cure is read on
        for (what, prefix) in [
            ("a header cut short", file[..6].to_vec()),
            ("a first directory that is not there", file[..20].to_vec()),
            ("a note that is cut", file[..note_at + 10].to_vec()),
        ] {
            calls.set(0);
            assert_eq!(read_header_with(&prefix, file.len() as u64, reads(&file)).unwrap().index, Some(3), "{what}");
            assert_eq!(calls.get(), 1, "{what}");
        }
        // a read that fails, or a file too large to read: the error is said, not the prefix's verdict
        let failing = || Err(std::io::Error::other("disk on fire"));
        assert!(
            matches!(read_header_with(&file[..20], file.len() as u64, failing), Err(HeaderError::Unreadable(why)) if why.contains("disk on fire"))
        );
        calls.set(0);
        let r = read_header_with(&file[..20], MAX_FULL_READ_BYTES + 1, reads(&file));
        assert!(matches!(r, Err(HeaderError::Unreadable(_))), "{r:?}");
        assert_eq!(calls.get(), 0, "a file over the limit is not read");
        calls.set(0);
        assert!(read_header_with(&file[..20], MAX_FULL_READ_BYTES, reads(&file)).is_ok(), "a file at the limit is");
        assert_eq!(calls.get(), 1);
    }
}
