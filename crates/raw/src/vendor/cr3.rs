#![deny(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
//! Canon CR3 container, camera metadata and sensor geometry.
//!
//! Sources: Laurent Clévy's public CR3 format description (`CMP1`, `CDI1/IAD1`, `CMT3`),
//! <https://github.com/lclevy/canon_cr3/blob/master/readme.md>, and ExifTool's published Canon
//! tag-name tables (`SensorInfo`, `ColorData9`…`ColorData12`, `LensModel`),
//! <https://exiftool.org/TagNames/Canon.html>. No third-party decoder source was consulted.
//!
//! `IAD1` stores the valid sensor area separately from the recommended image crop. Both use inclusive
//! sensor offsets. The CFA is anchored at the full sensor's origin; cropping shifts its phase later.
//!
//! The in-camera aspect ratio (3:2, 4:3, 16:9, 1:1 ...) is not applied to the sensor data: the raw always
//! holds the whole image. The maker note's `AspectInfo` (tag `0x009a`; ExifTool names `AspectRatio`,
//! `CroppedImageWidth`, `CroppedImageHeight`, `CroppedImageLeft`, `CroppedImageTop`) holds the shot's rectangle
//! as five 32-bit values, measured from the top-left of the recommended image crop (the "Canon image", whose
//! size is ExifTool's `CanonImageWidth` x `CanonImageHeight`). That rectangle replaces the crop. Established
//! on the CC0 PowerShot SX70 HS, EOS 250D, PowerShot G5 X Mark II and EOS M6 Mark II samples shot at 3:2, 4:3,
//! 16:9 and 1:1: the rectangle is centred, has the shot's aspect, and files shot at the sensor's own aspect
//! store the whole image.
//! Unknown camera metadata versions are ignored rather than assigned a guessed white balance.

use super::{active_rows, black_from_columns, canon_aspect_crop, cr2, crx, white_from_data};
use crate::{BlackLevel, Cfa, ColorData, MAX_SAMPLES, Mode, OpcodeLists, RawData, RawError, RawFormat, RawImage, Rect, Result};
use lcc_meta::cr3::{Cr3, Cr3ImageArea, Cr3Track, Cr3TrackKind, parse_cr3};
use lcc_tiff::{Ifd, Tiff};

pub(super) const SENSOR_INFO: u16 = 0x00e0;
const COLOR_DATA: u16 = 0x4001;
const LENS_MODEL: u16 = 0x0095;

/// Pick the first largest raw track. Equal-sized later tracks can be the Dual Pixel delta, which
/// must never replace the main sensor image. An invalid full-size descriptor is reported, not
/// silently replaced with the reduced raw preview.
pub(crate) fn main_track(tracks: &[Cr3Track]) -> Option<&Cr3Track> {
    let mut best = None;
    let mut best_area = 0u64;
    for track in tracks {
        if let Cr3TrackKind::Raw { width, height, .. } = track.kind {
            let area = u64::from(width).saturating_mul(u64::from(height));
            if area > best_area {
                best = Some(track);
                best_area = area;
            }
        }
    }
    best
}

fn cfa(pattern: u8) -> Option<Cfa> {
    let name = match pattern {
        0 => "RGGB",
        1 => "GRBG",
        2 => "GBRG",
        3 => "BGGR",
        _ => return None,
    };
    Some(Cfa::bayer_static(name))
}

/// Inclusive offsets, clipped to the sample dimensions (some Canon crop-mode files record right
/// and bottom borders a few pixels beyond the encoded image).
pub(super) fn inclusive_rect(bounds: [u16; 4], width: usize, height: usize) -> Option<Rect> {
    let [left, top, right, bottom] = bounds.map(usize::from);
    if left >= width || top >= height || right < left || bottom < top {
        return None;
    }
    let end_x = right.checked_add(1)?.min(width);
    let end_y = bottom.checked_add(1)?.min(height);
    Some(Rect::new(left, top, end_x.checked_sub(left)?, end_y.checked_sub(top)?))
}

fn relative_crop(crop: Rect, active: Rect) -> Option<Rect> {
    let x = crop.x.checked_sub(active.x)?;
    let y = crop.y.checked_sub(active.y)?;
    if crop.width < 2 || crop.height < 2 || x.checked_add(crop.width)? > active.width || y.checked_add(crop.height)? > active.height {
        return None;
    }
    Some(Rect::new(x, y, crop.width, crop.height))
}

/// The image area's inclusive left, top, right and bottom borders from a Canon maker note's `SensorInfo` (CR2 and
/// CR3).
pub(super) fn sensor_info_bounds(maker: Option<&Ifd>) -> Option<[u16; 4]> {
    let data = maker?.u64s(SENSOR_INFO)?;
    let at = |i: usize| u16::try_from(*data.get(i)?).ok();
    Some([at(5)?, at(6)?, at(7)?, at(8)?])
}

fn sensor_crop(maker: Option<&Ifd>, width: usize, height: usize) -> Option<Rect> {
    inclusive_rect(sensor_info_bounds(maker)?, width, height)
}

fn geometry(area: Option<&Cr3ImageArea>, maker: Option<&Ifd>, width: usize, height: usize) -> (Rect, Rect) {
    let area = area.filter(|a| usize::from(a.width) == width && usize::from(a.height) == height);
    let sensor = sensor_crop(maker, width, height);
    let mut active = area.and_then(|a| a.active).and_then(|b| inclusive_rect(b, width, height)).or(sensor).unwrap_or(Rect::new(0, 0, width, height));
    // The recommended crop. `AspectInfo` is measured from its origin, so it is applied on top of it.
    let stated = area.and_then(|a| inclusive_rect(a.crop, width, height)).or(sensor);
    let mut recommended = stated.and_then(|c| relative_crop(c, active));
    // Some crop-mode files (EOS R5 Mark II APS-C, 5376 x 3574) state an active area that starts in the dark
    // columns and stops short of the image, while their recommended crop lies on the image (measured: columns
    // 132..~256 sit at the black level, the image runs to the right edge). The recommended crop is then the
    // valid area.
    if recommended.is_none()
        && let Some(c) = stated.filter(|c| c.width >= 2 && c.height >= 2)
    {
        active = c;
        recommended = Some(Rect::new(0, 0, c.width, c.height));
    }
    let crop = recommended.map(|c| canon_aspect_crop(maker, c).unwrap_or(c)).unwrap_or(Rect::new(0, 0, active.width, active.height));
    (active, crop)
}

#[derive(Default)]
struct CameraLevels {
    wb: Option<[f32; 3]>,
    black: Option<[f32; 4]>,
    white: Option<f32>,
}

/// Canon's versioned word arrays. Offsets are word indices from the published tag tables, not
/// byte offsets. The four as-shot WB values are R, G, G, B, independent of the CFA layout.
/// A version without a white-level offset takes its white level from the data (see `docs/cr3.md`).
fn camera_levels(maker: Option<&Ifd>, bits: u8) -> CameraLevels {
    let Some(values) = maker.and_then(|m| m.u64s(COLOR_DATA)) else { return CameraLevels::default() };
    let offsets = match values.first().copied() {
        Some(16..=19) => (71, 329, Some(797)),
        Some(32 | 33) => (85, 343, Some(811)),
        Some(34 | 48) => (105, 363, Some(641)),
        Some(64 | 65) => (105, 383, Some(661)),
        Some(66) => (105, 383, None),
        _ => return CameraLevels::default(),
    };
    let full = ((1u32 << u32::from(bits.clamp(1, 16))).saturating_sub(1)) as f32;
    let quadruple = |at: usize| -> Option<[f32; 4]> {
        let v = values.get(at..at.checked_add(4)?)?;
        Some([*v.first()? as f32, *v.get(1)? as f32, *v.get(2)? as f32, *v.get(3)? as f32])
    };
    let wb = quadruple(offsets.0).and_then(|[r, g1, g2, b]| {
        let green = (g1 + g2) * 0.5;
        if !(64.0..=32767.0).contains(&green) || (g1 - g2).abs() > green * 0.1 {
            return None;
        }
        let red = r / green;
        let blue = b / green;
        ((0.1..8.0).contains(&red) && (0.1..8.0).contains(&blue)).then_some([red, 1.0, blue])
    });
    let black = quadruple(offsets.1).filter(|v| v.iter().any(|&b| b > 0.0) && v.iter().all(|&b| b >= 0.0 && b < full * 0.5));
    let max_black = black.map(|v| v.into_iter().fold(0.0f32, f32::max)).unwrap_or(0.0);
    let white = offsets.2.and_then(|at| values.get(at)).map(|&v| v as f32).filter(|&v| v > max_black && v >= full * 0.5 && v <= full);
    CameraLevels { wb, black, white }
}

/// The Kelvin scale of a body without colour matrices, from the presets in `ColorData` (see [`super::cr2`] for the
/// record layout): Daylight, Shade, Cloudy, Tungsten and Flash at their stated temperatures. Word positions from
/// `exiftool -v3` run as a black-box tool on files of each version: versions 16-19 Daylight at word 136, 32 and 33 at
/// 150, 34 and 48 at 205 (each with Flash thirty words after Daylight), 64 to 66 at 110 with Flash twenty-five
/// after (no Auto / Measured / Kelvin records in these). Other versions give none.
fn kelvin_presets(maker: Option<&Ifd>) -> Option<crate::kelvin_presets::KelvinPresets> {
    let v = maker?.u64s(COLOR_DATA)?;
    let rows = match v.first().copied()? {
        16..=19 => cr2::preset_records(136, 166),
        32 | 33 => cr2::preset_records(150, 180),
        34 | 48 => cr2::preset_records(205, 235),
        64..=66 => cr2::preset_records(110, 135),
        _ => return None,
    };
    cr2::presets_at(&v, &rows)
}

fn black_at_active(levels: [f32; 4], pattern: u8, active: Rect) -> BlackLevel {
    // Convert Canon's channel order to full-sensor site order, then shift to the active origin.
    let sites = match pattern {
        1 => [1, 0, 3, 2],
        2 => [2, 3, 0, 1],
        3 => [3, 2, 1, 0],
        _ => [0, 1, 2, 3],
    };
    let values = (0..4)
        .map(|i| {
            // the CFA site of active-area pixel (i % 2, i / 2): parities only, so nothing can overflow
            let x = (active.x % 2) ^ (i % 2);
            let y = (active.y % 2) ^ (i / 2);
            levels.get(*sites.get((y << 1) | x).unwrap_or(&0)).copied().unwrap_or(0.0)
        })
        .collect();
    BlackLevel { repeat_rows: 2, repeat_cols: 2, values, delta_h: vec![], delta_v: vec![] }
}

/// The black and white levels: the ones `ColorData` states, else measured from the samples. White is the saturation
/// plateau of the active area (masked borders can hold saturated runs of their own). Black is the mean of the optically
/// black columns left of the active area, ending before any lit columns between them and the border
/// ([`cr2::masked_columns`]); 0 when there are none.
fn levels_of(data: &[u16], width: usize, active: Rect, stated: &CameraLevels, pattern: u8, bits: u8) -> (BlackLevel, f32) {
    let white = stated.white.unwrap_or_else(|| white_from_data(&active_rows(data, width, active), u32::from(bits)));
    let black = match stated.black {
        Some(levels) => black_at_active(levels, pattern, active),
        None => match cr2::masked_columns(data, width, active, white) {
            cols if cols.len() >= 2 => black_from_columns(data, width, cols, active.y..active.y.saturating_add(active.height), active),
            _ => BlackLevel::uniform(0.0),
        },
    };
    (black, white)
}

/// Whether the black level has to be measured on the full mosaic: `ColorData` states none and the left border is wide
/// enough to measure. A reduced decode's border is narrower (it can vanish, leaving black 0) and its samples are
/// low-passed, so such a file is decoded whole. `active` is the full mosaic's. A white level `ColorData` doesn't state
/// (version 66) is still measured on the reduced mosaic.
fn black_needs_full_mosaic(stated: &CameraLevels, active: Rect) -> bool {
    stated.black.is_none() && active.x >= cr2::MIN_MASKED_BORDER
}

/// The first timed (`CTMD`) maker note with `ColorData`. Only that one is kept: repeated records must not accumulate
/// independent copies of every bounded TIFF value in memory.
fn timed_color_maker(container: &Cr3<'_>, bytes: &[u8]) -> Option<Tiff> {
    container
        .timed_exif(bytes)
        .into_iter()
        .filter(|b| b.tag == 0x927c)
        .filter_map(|b| Tiff::parse(b.data).ok())
        .find(|t| t.ifds.first().is_some_and(|m| m.contains(COLOR_DATA)))
}

pub(crate) fn decode(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    decode_sized(bytes, mode, None)?.ok_or_else(|| RawError::Corrupt("CR3 decode gave no image".into()))
}

/// [`decode`] at a reduced size for a picture whose default crop needs a long edge of only `min_long` px: a
/// C-RAW (wavelet) file decodes only its coarsest wavelet levels ([`crx::decode_reduced`]): for a thumbnail the LL
/// band and the coarsest level's three detail bands (1/16 of the samples), a 1/4-size mosaic. The image has the full one's CFA pattern, levels, colour and metadata; its
/// active area and crop are scaled to its size, keeping their CFA phase. `Ok(None)` when no reduced size covers
/// `min_long`, the file is lossless or its black level has to be measured on the full mosaic
/// ([`black_needs_full_mosaic`]): decode it whole.
pub(crate) fn decode_reduced(bytes: &[u8], min_long: usize) -> Result<Option<RawImage>> {
    decode_sized(bytes, Mode::Full, Some(min_long))
}

/// Whether [`decode_reduced`] can decode this file at a reduced size for `min_long` px, read from its headers
/// alone (a C-RAW file whose crop leaves a level to skip and whose black level needs no full mosaic). A file whose
/// tiles don't fall on the reduced grid still answers `true`; its reduced decode then gives `None`.
pub(crate) fn reduces_for(bytes: &[u8], min_long: usize) -> bool {
    let Some(container) = parse_cr3(bytes) else { return false };
    let Some(track) = main_track(&container.tracks) else { return false };
    let Some(coding) = track.compression(bytes) else { return false };
    if coding.levels != 3 {
        return false;
    }
    let static_maker = maker_of(&container);
    let maker = static_maker.as_ref().and_then(|m| m.ifds.first());
    let (active, crop) = geometry(track.image_area(bytes).as_ref(), maker, coding.width as usize, coding.height as usize);
    if levels_to_skip(crop.width.max(crop.height), min_long) == 0 {
        return false;
    }
    let timed_maker = timed_color_maker(&container, bytes);
    let color_maker = timed_maker.as_ref().and_then(|t| t.ifds.first()).or(maker);
    !black_needs_full_mosaic(&camera_levels(color_maker, coding.bit_depth), active)
}

/// How many of the finest wavelet levels a picture `min_long` px long can do without: the most (up to 2) that still
/// leave a crop of `long` px at least twice 90 % of `min_long` (a 2 × 2 bin of the mosaic then covers it). 0: none.
///
/// Never all three (the LL band alone, a 1/8-size mosaic): each of its samples is the low-pass of an 8 × 8 block of
/// its colour, so a block whose brightest samples clipped averages under the clip point, and the highlight rebuild,
/// which the full decode's binning flags from any clipped sample, leaves it as it is: on 45 MP R5 C files partly
/// clipped greens turned the thumbnail magenta (ΔE 2 against the sharp render, against 0.7 for a full decode's
/// thumbnail). The coarsest level's three detail bands cost three more LL-sized streams and halve the block.
const MAX_SKIP: u8 = 2;

fn levels_to_skip(long: usize, min_long: usize) -> u8 {
    let need = min_long.saturating_mul(9) / 10;
    (1..=MAX_SKIP).rev().find(|&s| (long >> s) / 2 >= need.max(1)).unwrap_or(0)
}

/// A sensor coordinate on the mosaic reduced by 2^`skip`: the same CFA phase, on the 2 × 2 cell that holds it.
fn reduced_coordinate(v: usize, skip: u8) -> usize {
    ((v / 2) >> skip).saturating_mul(2).saturating_add(v % 2)
}

/// `r` (on the full mosaic, or relative to an active area that starts at `origin`) on the mosaic reduced by
/// 2^`skip`, its CFA phase kept.
fn reduced_rect(r: Rect, origin: (usize, usize), skip: u8) -> Rect {
    let map = |start: usize, len: usize, at: usize| {
        let a = reduced_coordinate(at.saturating_add(start), skip);
        let b = reduced_coordinate(at.saturating_add(start).saturating_add(len), skip);
        (a.saturating_sub(reduced_coordinate(at, skip)), b.saturating_sub(a).max(2))
    };
    let (x, w) = map(r.x, r.width, origin.0);
    let (y, h) = map(r.y, r.height, origin.1);
    Rect::new(x, y, w, h)
}

fn decode_sized(bytes: &[u8], mode: Mode, min_long: Option<usize>) -> Result<Option<RawImage>> {
    let container = parse_cr3(bytes).ok_or(RawError::NotRaw)?;
    let track = main_track(&container.tracks).ok_or_else(|| RawError::Unsupported("CR3 without a Bayer raw track".into()))?;
    let coding = track.compression(bytes).ok_or_else(|| RawError::Corrupt("CR3 raw track has an invalid CMP1 descriptor".into()))?;
    if coding.planes != 4 || coding.encoding != 0 {
        return Err(RawError::Unsupported(format!("Canon CR3 encoding {} with {} planes", coding.encoding, coding.planes)));
    }
    let (width, height) = (coding.width as usize, coding.height as usize);
    let samples = width.checked_mul(height).filter(|&n| n > 0 && n <= MAX_SAMPLES).ok_or(RawError::Limit("CR3 sensor dimensions"))?;
    let cfa = cfa(coding.cfa_pattern).ok_or_else(|| RawError::Unsupported(format!("Canon CR3 CFA {}", coding.cfa_pattern)))?;
    let (offset, len) = track.data.ok_or_else(|| RawError::Corrupt("CR3 raw sample outside file".into()))?;
    let sample =
        offset.checked_add(len).and_then(|end| bytes.get(offset..end)).ok_or_else(|| RawError::Corrupt("CR3 raw sample outside file".into()))?;
    if coding.header_size as usize > sample.len() {
        return Err(RawError::Corrupt("CR3 coding header outside sample".into()));
    }
    crx::validate(sample, &coding)?;
    let static_maker = maker_of(&container);
    let maker = static_maker.as_ref().and_then(|m| m.ifds.first());
    let area = track.image_area(bytes);
    let (active, crop) = geometry(area.as_ref(), maker, width, height);
    let timed_maker = timed_color_maker(&container, bytes);
    let color_maker = timed_maker.as_ref().and_then(|t| t.ifds.first()).or(maker);
    let levels = camera_levels(color_maker, coding.bit_depth);
    // a reduced decode: how many wavelet levels it skips, and its samples and size
    let (data, width, height, skip) = match (mode, min_long) {
        (Mode::Full, Some(min_long)) => {
            let skip = levels_to_skip(crop.width.max(crop.height), min_long);
            if skip == 0 || black_needs_full_mosaic(&levels, active) {
                return Ok(None);
            }
            match crx::decode_reduced(sample, &coding, skip)? {
                Some(r) => (r.data, r.width, r.height, skip),
                None => return Ok(None),
            }
        }
        (Mode::Full, None) => {
            let data = crx::decode(sample, &coding)?;
            if data.len() != samples {
                return Err(RawError::Corrupt("CR3 decoded sample count does not match CMP1".into()));
            }
            (data, width, height, 0)
        }
        (Mode::Header, _) => (vec![], width, height, 0),
    };
    // the developed size, which the metadata reports whatever size the samples are decoded at
    let developed = (crop.width, crop.height);
    let full_active = active;
    let (active, crop) = if skip == 0 {
        (active, crop)
    } else {
        let a = reduced_rect(active, (0, 0), skip);
        let a = Rect::new(a.x, a.y, a.width.min(width.saturating_sub(a.x)), a.height.min(height.saturating_sub(a.y)));
        (a, reduced_rect(crop, (active.x, active.y), skip).clipped(a.width, a.height))
    };
    let (black, white) = levels_of(&data, width, active, &levels, coding.cfa_pattern, coding.bit_depth);
    let mut metadata = lcc_meta::extract(bytes);
    if metadata.lens_model.is_none() {
        metadata.lens_model = maker.and_then(|m| m.string(LENS_MODEL)).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    }
    metadata.width = Some(developed.0 as u32);
    metadata.height = Some(developed.1 as u32);
    let mut image = RawImage {
        format: RawFormat::Cr3,
        width,
        height,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(cfa),
        bits: u32::from(coding.bit_depth),
        black,
        white: vec![white],
        active_area: active,
        crop,
        orientation: metadata.orientation.unwrap_or_default(),
        color: ColorData { kelvin_presets: kelvin_presets(color_maker), ..Default::default() },
        wb_multipliers: levels.wb,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata,
        lens_metadata: Default::default(),
    };
    // ColorData states a white level below the sensor's saturation point (see `saturation.rs`)
    // (a reduced mosaic weighs each of its samples as the full one's it stands for, so both find the same point)
    if levels.white.is_some() && mode == Mode::Full {
        let sampled = |a: Rect| (a.height.div_ceil(super::sample_row_step(a.height)) as f64) * a.width as f64;
        let weight = if skip == 0 { 1.0 } else { sampled(full_active) / sampled(active).max(1.0) };
        image.extend_white_to_saturation_weighted(weight);
    }
    image.validate_for(mode)?;
    Ok(Some(image))
}

/// The file's static maker note (`CMT3`), parsed.
fn maker_of(container: &Cr3<'_>) -> Option<Tiff> {
    container.cmt.get(2).and_then(|b| *b).and_then(|b| Tiff::parse(b).ok())
}

#[cfg(test)]
#[allow(clippy::arithmetic_side_effects)]
mod tests {
    use super::*;
    use crate::vendor::CANON_ASPECT_INFO;
    use lcc_tiff::{IfdBuilder, Value};

    fn maker(version: u16, wb_at: usize, black_at: usize, white_at: usize) -> Ifd {
        let mut words = vec![0u16; white_at + 1];
        words[0] = version;
        words[wb_at..wb_at + 4].copy_from_slice(&[2048, 1024, 1024, 1536]);
        words[black_at..black_at + 4].copy_from_slice(&[100, 101, 102, 103]);
        words[white_at] = 15000;
        let b = IfdBuilder::new().with(COLOR_DATA, Value::Short(words));
        let bytes = lcc_tiff::TiffWriter::new(lcc_tiff::ByteOrder::Little, false).write(&[b]).unwrap();
        Tiff::parse(&bytes).unwrap().ifds.remove(0)
    }

    fn box_bytes(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(body);
        b
    }

    fn track(entry: &[u8], offset: u64, size: u32) -> Vec<u8> {
        let mut stsd = vec![0u8; 4];
        stsd.extend(1u32.to_be_bytes());
        stsd.extend(entry);
        let mut stsz = vec![0u8; 4];
        stsz.extend(size.to_be_bytes());
        stsz.extend(1u32.to_be_bytes());
        let mut co64 = vec![0u8; 4];
        co64.extend(1u32.to_be_bytes());
        co64.extend(offset.to_be_bytes());
        let tables = [box_bytes(b"stsd", &stsd), box_bytes(b"stsz", &stsz), box_bytes(b"co64", &co64)].concat();
        box_bytes(b"trak", &box_bytes(b"mdia", &box_bytes(b"minf", &box_bytes(b"stbl", &tables))))
    }

    fn synthetic_header() -> Vec<u8> {
        synthetic_header_with(None)
    }

    fn synthetic_header_with(aspect: Option<[u32; 5]>) -> Vec<u8> {
        synthetic_file(aspect, maker(48, 105, 363, 641).value(COLOR_DATA).unwrap().clone(), 0, 4)
    }

    /// The synthetic file with `color_data` as its timed `ColorData` and `wavelet_levels` in `CMP1` (0 = lossless,
    /// 3 = C-RAW). The sample is a complete marker layout over junk: it passes the header checks, not entropy decoding.
    /// `active_left` is the left edge of `IAD1`'s active area.
    fn synthetic_file(aspect: Option<[u32; 5]>, color_data: Value, wavelet_levels: u8, active_left: u16) -> Vec<u8> {
        let bands = 1 + 3 * u32::from(wavelet_levels);
        let header_size = 2 * (12 + 4 * (12 + bands * 12));
        use lcc_tiff::{ByteOrder, TiffWriter, tags as t};
        let tiff = |b: IfdBuilder| TiffWriter::new(ByteOrder::Little, false).write(&[b]).unwrap();
        let cmt1 = tiff(
            IfdBuilder::new()
                .with(t::MAKE, Value::Ascii("Canon".into()))
                .with(t::MODEL, Value::Ascii("EOS Test".into()))
                .with(t::ORIENTATION, Value::Short(vec![6])),
        );
        let cmt2 = tiff(IfdBuilder::new().with(t::ISO_SPEED, Value::Short(vec![800])));
        let mut cmt3 = IfdBuilder::new()
            .with(SENSOR_INFO, Value::Short(vec![34, 64, 48, 1, 1, 6, 4, 61, 45]))
            .with(LENS_MODEL, Value::Ascii("RF-S18-45mm F4.5-6.3 IS STM".into()));
        if let Some(a) = aspect {
            cmt3 = cmt3.with(CANON_ASPECT_INFO, Value::Long(a.to_vec()));
        }
        let cmt3 = tiff(cmt3);
        let mut canon = vec![0x85, 0xc0, 0xb6, 0x87, 0x82, 0x0f, 0x11, 0xe0, 0x81, 0x11, 0xf4, 0xce, 0x46, 0x2b, 0x6a, 0x48];
        canon.extend([box_bytes(b"CMT1", &cmt1), box_bytes(b"CMT2", &cmt2), box_bytes(b"CMT3", &cmt3)].concat());
        let mut coding = vec![0u8; 52];
        coding[0..2].copy_from_slice(&0xff00u16.to_be_bytes());
        coding[2..4].copy_from_slice(&48u16.to_be_bytes());
        coding[4..6].copy_from_slice(&0x100u16.to_be_bytes());
        coding[26] = wavelet_levels;
        for (at, value) in [(8, 64u32), (12, 48), (16, 32), (20, 48), (28, header_size)] {
            coding[at..at + 4].copy_from_slice(&value.to_be_bytes());
        }
        coding[24] = 14;
        coding[25] = 0x40;
        let mut area = vec![0u8; 48];
        for (at, value) in [
            (4, 64u16),
            (6, 48),
            (10, 2),
            (16, 6),
            (18, 4),
            (20, 61),
            (22, 45),
            (28, 3),
            (30, 47),
            (32, 4),
            (36, 63),
            (38, 1),
            (40, active_left),
            (42, 2),
            (44, 63),
            (46, 47),
        ] {
            area[at..at + 2].copy_from_slice(&value.to_be_bytes());
        }
        let mut craw = vec![0u8; 82];
        craw[24..26].copy_from_slice(&64u16.to_be_bytes());
        craw[26..28].copy_from_slice(&48u16.to_be_bytes());
        craw.extend(box_bytes(b"CMP1", &coding));
        craw.extend(box_bytes(b"CDI1", &[vec![0u8; 4], box_bytes(b"IAD1", &area)].concat()));
        let dynamic_maker = tiff(IfdBuilder::new().with(COLOR_DATA, color_data));
        let mut item = ((dynamic_maker.len() + 8) as u32).to_le_bytes().to_vec();
        item.extend(0x927cu32.to_le_bytes());
        item.extend(dynamic_maker);
        let mut timed = vec![0u8; 12];
        timed[0..4].copy_from_slice(&((12 + item.len()) as u32).to_le_bytes());
        timed[4..6].copy_from_slice(&8u16.to_le_bytes());
        timed.extend(item);
        // Two tiles, each with four one-byte lossless plane streams. Header
        // probing checks the complete marker layout without decoding entropy.
        let mut sample = Vec::new();
        let marker = |out: &mut Vec<u8>, code: u16, size: u32, flags: u32| {
            out.extend(code.to_be_bytes());
            out.extend(8u16.to_be_bytes());
            out.extend(size.to_be_bytes());
            out.extend(flags.to_be_bytes());
        };
        for tile in 0..2 {
            marker(&mut sample, 0xff01, 4 * bands, tile << 16);
            for plane in 0..4 {
                marker(&mut sample, 0xff02, bands, (plane << 28) | 0x0800_0000);
                for band in 0..bands {
                    marker(&mut sample, 0xff03, 1, (band << 28) | 0x0020_0000);
                }
            }
        }
        assert_eq!(sample.len(), header_size as usize);
        sample.extend(vec![0x1e; 8 * bands as usize]);
        let sample_len = sample.len() as u32;
        let moov = [
            box_bytes(b"uuid", &canon),
            track(&box_bytes(b"CRAW", &craw), 4096, sample_len),
            track(&box_bytes(b"CTMD", &[]), 4096 + u64::from(sample_len), timed.len() as u32),
        ]
        .concat();
        let mut file = box_bytes(b"ftyp", b"crx \0\0\0\x01crx isom");
        file.extend(box_bytes(b"moov", &moov));
        assert!(file.len() < 4096);
        file.resize(4096, 0);
        file.extend(sample);
        file.extend(timed);
        file
    }

    #[test]
    fn header_reads_timed_white_balance_and_distinct_geometry() {
        let bytes = synthetic_header();
        let image = decode(&bytes, Mode::Header).unwrap();
        assert_eq!((image.width, image.height, image.bits), (64, 48, 14));
        assert_eq!(image.active_area, Rect::new(4, 2, 60, 46));
        assert_eq!(image.crop, Rect::new(2, 2, 56, 42));
        assert_eq!(image.wb_multipliers, Some([2.0, 1.0, 1.5]));
        assert_eq!(image.black.values, vec![100.0, 101.0, 102.0, 103.0]);
        assert_eq!(image.white, vec![15000.0]);
        assert_eq!(image.metadata.iso, Some(800));
        assert_eq!(image.metadata.lens_model.as_deref(), Some("RF-S18-45mm F4.5-6.3 IS STM"));
        assert_eq!((image.metadata.width, image.metadata.height), (Some(56), Some(42)));
        assert_eq!(image.orientation, crate::Orientation::Rotate90);
        assert!(image.data.is_empty());
        assert!(decode(&bytes[..4200], Mode::Header).is_err());
    }

    #[test]
    fn aspect_info_replaces_the_crop() {
        // 16:9 inside the 56 x 42 recommended crop at (2, 2): 56 x 30, 6 rows down.
        let bytes = synthetic_header_with(Some([7, 56, 30, 0, 6]));
        let image = decode(&bytes, Mode::Header).unwrap();
        assert_eq!(image.active_area, Rect::new(4, 2, 60, 46));
        assert_eq!(image.crop, Rect::new(2, 8, 56, 30));
        assert_eq!((image.metadata.width, image.metadata.height), (Some(56), Some(30)));
        // 1:1 with a left offset.
        let image = decode(&synthetic_header_with(Some([1, 42, 42, 7, 0])), Mode::Header).unwrap();
        assert_eq!(image.crop, Rect::new(9, 2, 42, 42));
        // The whole image, as stored for a shot at the sensor's own aspect, changes nothing.
        let image = decode(&synthetic_header_with(Some([0, 56, 42, 0, 0])), Mode::Header).unwrap();
        assert_eq!(image.crop, Rect::new(2, 2, 56, 42));
        // aspect info that does not fit is ignored
        {
            for bad in [[7, 57, 30, 0, 6], [7, 56, 30, 0, 13], [7, 56, 30, 1, 6], [7, 1, 30, 0, 0], [7, 56, 0, 0, 0], [7, u32::MAX, 30, 0, 0]] {
                let image = decode(&synthetic_header_with(Some(bad)), Mode::Header).unwrap();
                assert_eq!(image.crop, Rect::new(2, 2, 56, 42), "{bad:?}");
            }
        }
        // `AspectInfo` byte for byte as the SX70 HS 16:9 sample stores it: ratio 7, 5184×2912 at (0, 488).
        {
            let mut tiff = b"II*     ".to_vec();
            tiff.extend_from_slice(&[0x9a, 0x00, 0x04, 0x00, 0x05, 0x00, 0x00, 0x00, 0x1a, 0x00, 0x00, 0x00]);
            tiff.extend_from_slice(&[0, 0, 0, 0]);
            tiff.extend_from_slice(&[0x07, 0, 0, 0, 0x40, 0x14, 0, 0, 0x60, 0x0b, 0, 0, 0, 0, 0, 0, 0xe8, 0x01, 0, 0]);
            let parsed = Tiff::parse(&tiff).unwrap();
            let maker = parsed.ifds.first();
            assert_eq!(canon_aspect_crop(maker, Rect::new(132, 40, 5184, 3888)), Some(Rect::new(132, 528, 5184, 2912)));
            assert_eq!(canon_aspect_crop(maker, Rect::new(0, 0, 5184, 2000)), None);
            assert_eq!(canon_aspect_crop(None, Rect::new(0, 0, 5184, 3888)), None);
        }
        // Crop-mode files (EOS R5 II 7883) with a recommended crop past their stated active area
        // (dark columns): the recommended crop is the valid area; `AspectInfo` applies from its origin.
        {
            let aspect = lcc_tiff::IfdBuilder::new().with(CANON_ASPECT_INFO, Value::Long(vec![13, 5088, 3392, 0, 0]));
            let bytes = lcc_tiff::TiffWriter::new(lcc_tiff::ByteOrder::Little, false).write(&[aspect]).unwrap();
            let maker = Tiff::parse(&bytes).unwrap().ifds.remove(0);
            let area =
                |crop| Cr3ImageArea { width: 5376, height: 3574, crop, active: Some([132, 160, 5243, 3567]), masked_left: [0; 4], masked_top: None };
            // crop right edge 5359 > active right edge 5243: the recommended crop becomes the valid area
            assert_eq!(
                geometry(Some(&area([272, 172, 5359, 3563])), Some(&maker), 5376, 3574),
                (Rect::new(272, 172, 5088, 3392), Rect::new(0, 0, 5088, 3392))
            );
            // consistent crop: AspectInfo applies from its origin
            assert_eq!(geometry(Some(&area([140, 172, 5227, 3563])), Some(&maker), 5376, 3574).1, Rect::new(8, 12, 5088, 3392));
        }
    }

    fn prepend_tracks(bytes: &[u8], tracks: &[u8]) -> Vec<u8> {
        let ftyp_end = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let moov_len = u32::from_be_bytes(bytes[ftyp_end..ftyp_end + 4].try_into().unwrap()) as usize;
        assert_eq!(&bytes[ftyp_end + 4..ftyp_end + 8], b"moov");
        let moov = [tracks, &bytes[ftyp_end + 8..ftyp_end + moov_len]].concat();
        let mut out = [bytes[..ftyp_end].to_vec(), box_bytes(b"moov", &moov)].concat();
        assert!(out.len() < 4096);
        out.resize(4096, 0);
        out.extend_from_slice(&bytes[4096..]);
        out
    }

    #[test]
    fn hevc_preview_with_equal_dimensions_does_not_replace_the_sensor_track() {
        let bytes = synthetic_header();
        let mut preview = vec![0u8; 82];
        preview[24..26].copy_from_slice(&64u16.to_be_bytes());
        preview[26..28].copy_from_slice(&48u16.to_be_bytes());
        preview.extend(box_bytes(b"HEVC", &[0; 4]));
        let bytes = prepend_tracks(&bytes, &track(&box_bytes(b"CRAW", &preview), 4096, 224));
        let container = parse_cr3(&bytes).unwrap();
        assert_eq!(container.tracks[0].kind, Cr3TrackKind::Other(*b"HEVC"));
        let image = decode(&bytes, Mode::Header).unwrap();
        assert_eq!((image.width, image.height, image.bits), (64, 48, 14));
        assert_eq!(image.active_area, Rect::new(4, 2, 60, 46));
    }

    #[test]
    fn corrupt_main_descriptor_is_not_replaced_by_the_reduced_raw() {
        let bytes = synthetic_header();
        let container = parse_cr3(&bytes).unwrap();
        let Cr3TrackKind::Raw { cmp1: Some((at, len)), .. } = main_track(&container.tracks).unwrap().kind else { panic!("raw fixture") };
        let mut reduced = vec![0u8; 82];
        reduced[24..26].copy_from_slice(&32u16.to_be_bytes());
        reduced[26..28].copy_from_slice(&24u16.to_be_bytes());
        reduced.extend(box_bytes(b"CMP1", &bytes[at..at + len]));
        let bytes = prepend_tracks(&bytes, &track(&box_bytes(b"CRAW", &reduced), 4096, 224));
        let container = parse_cr3(&bytes).unwrap();
        let Cr3TrackKind::Raw { cmp1: Some((at, len)), .. } = main_track(&container.tracks).unwrap().kind else { panic!("main raw fixture") };
        let mut malformed = bytes.clone();
        malformed[at..at + len].fill(0);
        assert!(matches!(decode(&malformed, Mode::Header), Err(RawError::Corrupt(_))));
        let mut missing = bytes;
        missing[at - 4..at].copy_from_slice(b"free");
        assert!(matches!(decode(&missing, Mode::Header), Err(RawError::Corrupt(_))));
    }

    /// The presets of each verified `ColorData` version read back at their stated temperatures; other versions, short
    /// arrays and records that don't make a curve give none.
    #[test]
    fn color_data_presets_by_version() {
        let records = [(2013u16, 1479u16, 5200u16), (2300, 1280, 7000), (2153, 1374, 6000), (1442, 2089, 3200), (2203, 1371, 6156)];
        for (version, daylight, flash) in
            [(16, 136, 166), (19, 136, 166), (32, 150, 180), (33, 150, 180), (34, 205, 235), (48, 205, 235), (64, 110, 135), (66, 110, 135)]
        {
            let mut words = vec![0u16; 300];
            words[0] = version;
            for (i, (r, b, k)) in records.into_iter().enumerate() {
                let at = if i == 4 { flash } else { daylight + 5 * i };
                words[at..at + 5].copy_from_slice(&[r, 1024, 1024, b, k]);
            }
            let ifd = |w: Vec<u16>| {
                let b = IfdBuilder::new().with(COLOR_DATA, Value::Short(w));
                let bytes = lcc_tiff::TiffWriter::new(lcc_tiff::ByteOrder::Little, false).write(&[b]).unwrap();
                Tiff::parse(&bytes).unwrap().ifds.remove(0)
            };
            let p = kelvin_presets(Some(&ifd(words.clone()))).unwrap_or_else(|| panic!("{version}"));
            let (t, tint) = p.temp_tint([2300.0 / 1024.0, 1.0, 1280.0 / 1024.0]).unwrap();
            assert!((t - 7000.0).abs() < 1.0 && tint.abs() < 0.1, "{version}: {t} {tint}");
            assert!(kelvin_presets(Some(&ifd(words[..flash].to_vec()))).is_none(), "{version}: short");
            words[0] = 255;
            assert!(kelvin_presets(Some(&ifd(words))).is_none(), "{version}: unknown");
        }
        assert!(kelvin_presets(None).is_none());
    }

    #[test]
    fn color_data_uses_versioned_as_shot_offsets() {
        for (version, wb_at, black_at, white_at) in
            [(16, 71, 329, 797), (19, 71, 329, 797), (33, 85, 343, 811), (48, 105, 363, 641), (64, 105, 383, 661)]
        {
            let m = maker(version, wb_at, black_at, white_at);
            let levels = camera_levels(Some(&m), 14);
            assert_eq!(levels.wb, Some([2.0, 1.0, 1.5]));
            assert_eq!(levels.black, Some([100.0, 101.0, 102.0, 103.0]));
            assert_eq!(levels.white, Some(15000.0));
        }
        // A version without a white-level offset leaves the white level to the data.
        let levels = camera_levels(Some(&maker(66, 105, 383, 661)), 14);
        assert_eq!(levels.wb, Some([2.0, 1.0, 1.5]));
        assert_eq!(levels.black, Some([100.0, 101.0, 102.0, 103.0]));
        assert_eq!(levels.white, None);
        assert!(camera_levels(Some(&maker(255, 71, 329, 797)), 14).wb.is_none());
        assert!(camera_levels(None, 14).black.is_none());
    }

    #[test]
    fn crop_is_relative_to_the_valid_sensor_area() {
        let area = Cr3ImageArea {
            width: 6888,
            height: 4546,
            crop: [156, 158, 6875, 4537],
            active: Some([144, 46, 6887, 4545]),
            masked_left: [0, 0, 143, 4545],
            masked_top: None,
        };
        assert_eq!(geometry(Some(&area), None, 6888, 4546), (Rect::new(144, 46, 6744, 4500), Rect::new(12, 112, 6720, 4380)));
        assert_eq!(inclusive_rect([152, 46, 4353, 2851], 4352, 2850), Some(Rect::new(152, 46, 4200, 2804)));
        assert_eq!(inclusive_rect([100, 100, 50, 50], 200, 200), None);
        assert_eq!(relative_crop(Rect::new(0, 0, 100, 100), Rect::new(4, 4, 92, 92)), None);
    }

    #[test]
    fn first_full_size_track_wins_over_dual_pixel_delta() {
        let raw = |w, h, offset| Cr3Track { kind: Cr3TrackKind::Raw { width: w, height: h, cmp1: None, iad1: None }, data: Some((offset, 100)) };
        let tracks = [raw(1624, 1080, 1), raw(6888, 4546, 2), raw(6888, 4546, 3)];
        assert_eq!(main_track(&tracks).unwrap().data, Some((2, 100)));
    }

    #[test]
    fn cfa_and_black_follow_the_full_sensor_origin() {
        for (code, name) in [(0, "RGGB"), (1, "GRBG"), (2, "GBRG"), (3, "BGGR")] {
            assert_eq!(cfa(code).unwrap().name(), name);
        }
        let b = black_at_active([100.0, 101.0, 102.0, 103.0], 0, Rect::new(3, 1, 32, 20));
        assert_eq!(b.values, vec![103.0, 102.0, 101.0, 100.0]);
    }

    /// An IFD holding `words` as `ColorData`.
    fn color_data_ifd(words: Vec<u16>) -> Ifd {
        let bytes =
            lcc_tiff::TiffWriter::new(lcc_tiff::ByteOrder::Little, false).write(&[IfdBuilder::new().with(COLOR_DATA, Value::Short(words))]).unwrap();
        Tiff::parse(&bytes).unwrap().ifds.remove(0)
    }

    /// The levels of a version 48 `ColorData` (black at word 363, white at 641) on a 14-bit sensor.
    fn levels_v48(black: [u16; 4], white: u16) -> CameraLevels {
        let mut words = vec![0u16; 642];
        words[0] = 48;
        words[363..367].copy_from_slice(&black);
        words[641] = white;
        camera_levels(Some(&color_data_ifd(words)), 14)
    }

    /// Stated black is taken below half of full scale, stated white from half of full scale up to full scale.
    #[test]
    fn stated_levels_must_be_plausible() {
        // 14-bit: full 16383, half 8191.5
        assert_eq!(levels_v48([8191; 4], 0).black, Some([8191.0; 4]));
        for bad in [[8192; 4], [512, 512, 512, 8192], [16383; 4], [0; 4]] {
            assert_eq!(levels_v48(bad, 0).black, None, "{bad:?}");
        }
        assert_eq!(levels_v48([0, 0, 0, 1], 0).black, Some([0.0, 0.0, 0.0, 1.0]));
        for (white, want) in [(8191, None), (8192, Some(8192.0)), (16383, Some(16383.0)), (16384, None), (0, None), (u16::MAX, None)] {
            assert_eq!(levels_v48([512; 4], white).white, want, "{white}");
        }
    }

    /// The black level of each CFA site of the active area, for every pattern and origin parity. The four stated
    /// values are Canon's R, G, G, B.
    #[test]
    fn black_sites_for_every_cfa_pattern() {
        let levels = [100.0, 101.0, 102.0, 103.0];
        // per pattern, the values at origins (0, 0), (1, 0), (0, 1) and (1, 1)
        let want = [
            // RGGB
            [[100.0, 101.0, 102.0, 103.0], [101.0, 100.0, 103.0, 102.0], [102.0, 103.0, 100.0, 101.0], [103.0, 102.0, 101.0, 100.0]],
            // GRBG
            [[101.0, 100.0, 103.0, 102.0], [100.0, 101.0, 102.0, 103.0], [103.0, 102.0, 101.0, 100.0], [102.0, 103.0, 100.0, 101.0]],
            // GBRG
            [[102.0, 103.0, 100.0, 101.0], [103.0, 102.0, 101.0, 100.0], [100.0, 101.0, 102.0, 103.0], [101.0, 100.0, 103.0, 102.0]],
            // BGGR
            [[103.0, 102.0, 101.0, 100.0], [102.0, 103.0, 100.0, 101.0], [101.0, 100.0, 103.0, 102.0], [100.0, 101.0, 102.0, 103.0]],
        ];
        for (pattern, want) in want.iter().enumerate() {
            for (want, (x, y)) in want.iter().zip([(0, 0), (1, 0), (0, 1), (1, 1)]) {
                let got = black_at_active(levels, pattern as u8, Rect::new(x, y, 8, 8));
                assert_eq!(got.values, want.to_vec(), "pattern {pattern} at ({x}, {y})");
            }
        }
    }

    /// A 40 x 16 mosaic: masked columns before `lit` at 2048, then 6000 up to the image at column 20, where the
    /// image is 9000 with a plateau at 12000; the masked rows above the image hold a run at 16383.
    fn mosaic(lit: usize) -> (Vec<u16>, Rect) {
        let data = (0..40 * 16)
            .map(|i| match (i % 40, i / 40) {
                (_, y) if y < 4 => 16383,
                (x, _) if x < lit => 2048,
                (x, _) if x < 20 => 6000,
                _ if i % 3 == 0 => 12000,
                _ => 9000,
            })
            .collect();
        (data, Rect::new(20, 4, 20, 12))
    }

    /// Levels `ColorData` doesn't state are measured: white on the active area (not the saturated masked rows), black on
    /// the masked columns only (not the lit ones between them and the border), as for CR2.
    #[test]
    fn unstated_levels_are_measured_on_the_right_samples() {
        let none = CameraLevels::default();
        let (data, active) = mosaic(14);
        let (black, white) = levels_of(&data, 40, active, &none, 0, 14);
        assert_eq!(black.values, vec![2048.0; 4]);
        assert!((11900.0..=12000.0).contains(&white), "{white}");
        // the whole border masked
        let (data, active) = mosaic(20);
        assert_eq!(levels_of(&data, 40, active, &none, 0, 14).0.values, vec![2048.0; 4]);
        // no border, and no samples (a headers-only decode)
        assert_eq!(levels_of(&data, 40, Rect::new(0, 4, 40, 12), &none, 0, 14).0, BlackLevel::uniform(0.0));
        assert_eq!(levels_of(&[], 40, active, &none, 0, 14).0, BlackLevel::uniform(0.0));
        // stated levels win
        let stated = CameraLevels { black: Some([100.0; 4]), white: Some(15000.0), wb: None };
        let (black, white) = levels_of(&data, 40, active, &stated, 0, 14);
        assert_eq!((black.values, white), (vec![100.0; 4], 15000.0));
    }

    /// A C-RAW file whose black level has to be measured (none stated, a left border of 6 columns or more) is decoded
    /// whole: the reduced mosaic's border is narrower and low-passed.
    #[test]
    fn a_black_level_to_measure_needs_the_full_mosaic() {
        let file = |version: u16, active_left: u16| {
            let mut words = vec![0u16; 662];
            words[0] = version;
            words[105..109].copy_from_slice(&[2048, 1024, 1024, 1536]);
            for black_at in [363, 383] {
                words[black_at..black_at + 4].fill(512);
            }
            words[641] = 15000;
            synthetic_file(None, Value::Short(words), 3, active_left)
        };
        // stated black (48, 64, and 66 with no white level), or a border too narrow to measure
        for (version, left) in [(48, 6), (64, 6), (66, 6), (255, 4)] {
            let bytes = file(version, left);
            assert_eq!(decode(&bytes, Mode::Header).unwrap().active_area.x, usize::from(left));
            assert!(reduces_for(&bytes, 8), "{version} at {left}");
            assert!(!matches!(decode_reduced(&bytes, 8), Ok(None)), "{version} at {left}: goes to the wavelet decoder");
        }
        let bytes = file(255, 6);
        assert_eq!(decode(&bytes, Mode::Header).unwrap().active_area.x, 6);
        assert!(!reduces_for(&bytes, 8));
        assert!(matches!(decode_reduced(&bytes, 8), Ok(None)));
        let at = |x| Rect::new(x, 0, 100, 100);
        let none = CameraLevels::default();
        assert!(!black_needs_full_mosaic(&none, at(5)) && black_needs_full_mosaic(&none, at(6)));
        assert!(!black_needs_full_mosaic(&CameraLevels { black: Some([512.0; 4]), white: None, wb: None }, at(100)));
    }
}
