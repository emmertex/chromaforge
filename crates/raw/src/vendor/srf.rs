//! Sony SRF (DSC-F828, DSC-V3): an encrypted 14-bit sensor dump behind an RGB-looking IFD0.
//!
//! Sources: translated from dcraw 9.28 (`sony_load_raw`, `sony_decrypt`, and the DSC-F828 / DSC-V3 rows of
//! `identify()`), outside its RESTRICTED block (see `NOTICE`), and checked on the CC0 DSC-F828 sample on
//! raw.pixls.us. The keystream generator is the one `sr2.rs` already derives (`seed_from_key`).
//!
//! - The file key is the big-endian `u32` at `200896 + 4 × byte[200896]`. It decrypts the 40 bytes at 164600; their
//!   bytes 22..26, read little-endian, are the data key.
//! - The sensor data is IFD0's `ImageWidth × ImageLength` big-endian 16-bit words, one keystream from its first word
//!   to the last, every sample below 2^14. IFD0 has no `StripOffsets`: the data ends the file.
//! - DSC-F828: 3288 columns from column 5, a four-colour R E / G B mosaic (E = emerald) counted from that column; the
//!   five columns on the left are masked (the black level). DSC-V3: 3109 columns from column 59, RGGB from there.
//!   The active area is those image columns; the masked ones and any right of the image are outside it.
//! - As-shot white balance: none is read from the file (whether and where an SRF records it is not established). Like
//!   ERF and MEF it is estimated from the embedded preview, else grey world ([`crate::wb_estimate`]), so the header
//!   probe decrypts the samples too. The estimate has not been checked on a real SRF.
//!
//! Our pipeline is three-colour, so the F828's emerald sites are read as green after scaling them to the green sites'
//! mean: tones and detail are right, colour is approximate (no four-colour matrix).

use super::sr2::{apply_keystream_with, seed_from_key};
use crate::{BlackLevel, Cfa, ColorData, Mode, OpcodeLists, RawData, RawError, RawFormat, RawImage, Rect, Result};
use lcc_geom::Orientation;
use lcc_tiff::Tiff;
use lcc_tiff::tags as t;

const KEY_TABLE: usize = 200_896;
const HEAD: usize = 164_600;
const WHITE: f32 = 16368.0;

/// Per body: (image width, left margin, four-colour R E / G B).
fn body(model: &str) -> Option<(usize, usize, bool)> {
    match model.trim() {
        "DSC-F828" => Some((3288, 5, true)),
        "DSC-V3" => Some((3109, 59, false)),
        _ => None,
    }
}

/// Whether this is an SRF body we know the layout of.
pub(crate) fn applies(model: &str) -> bool {
    body(model).is_some()
}

fn data_key(bytes: &[u8]) -> Option<u32> {
    let at = KEY_TABLE.checked_add(usize::from(*bytes.get(KEY_TABLE)?) * 4)?;
    let key = u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?);
    let mut head: [u8; 40] = bytes.get(HEAD..HEAD + 40)?.try_into().ok()?;
    apply_keystream_with(&mut head, seed_from_key(key));
    Some(u32::from_le_bytes(head.get(22..26)?.try_into().ok()?))
}

pub(crate) fn decode(bytes: &[u8], tiff: &Tiff, mode: Mode) -> Result<RawImage> {
    let ifd0 = tiff.ifds.first().ok_or_else(|| RawError::Corrupt("SRF without IFD0".into()))?;
    let model = ifd0.string(t::MODEL).unwrap_or_default();
    let (iw, left, four) = body(&model).ok_or_else(|| RawError::Unsupported(format!("SRF from {model}")))?;
    let w = ifd0.u64(t::IMAGE_WIDTH).and_then(|v| usize::try_from(v).ok()).unwrap_or(0);
    let h = ifd0.u64(t::IMAGE_LENGTH).and_then(|v| usize::try_from(v).ok()).unwrap_or(0);
    if w < left.saturating_add(iw) || h < 8 {
        return Err(RawError::Corrupt(format!("SRF: sensor {w}x{h} narrower than the image")));
    }
    let n = crate::checked_samples(&[w, h])? as usize;
    let len = n.checked_mul(2).ok_or(RawError::Limit("image too large"))?;
    let start = bytes.len().checked_sub(len).ok_or_else(|| RawError::Corrupt("SRF: file shorter than its sensor data".into()))?;
    let key = data_key(bytes).ok_or_else(|| RawError::Corrupt("SRF: key block outside the file".into()))?;
    // decrypted for the header probe too: the black level and the white balance are measured from the samples
    let mut src = bytes.get(start..).unwrap_or_default().to_vec();
    apply_keystream_with(&mut src, seed_from_key(key));
    let mut data: Vec<u16> = src.as_chunks::<2>().0.iter().map(|b| u16::from_be_bytes(*b)).collect();
    drop(src);
    if data.iter().any(|v| v >> 14 != 0) {
        return Err(RawError::Corrupt("SRF: sample above 14 bits (wrong key or layout)".into()));
    }
    let level = masked_black(&data, w, left);
    if four {
        equalize_emerald(&mut data, w, h, left, iw, level);
    }
    // the image columns of the full data; `crop` below is relative to this area
    let area = Rect::new(left, 0, iw, h);
    // dcraw's layouts count columns from the image's first; the CFA here is anchored at sensor column 0
    let cfa = Cfa::bayer_static(if left % 2 == 1 { "GRBG" } else { "RGGB" });
    let black = BlackLevel::uniform(level);
    let wb = crate::wb_estimate::as_shot(
        bytes,
        &crate::wb_estimate::Frame { data: &data, width: w, crop: area, cfa: &cfa, black: &black, black_origin: (area.x, area.y), white: WHITE },
    );
    if mode == Mode::Header {
        data = Vec::new();
    }
    let crop = Rect::new(0, 0, iw, h);
    let mut metadata = lcc_meta::from_tiff(tiff);
    metadata.width = Some(crop.width as u32);
    metadata.height = Some(crop.height as u32);
    let img = RawImage {
        format: RawFormat::Arw,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(cfa),
        bits: 14,
        black,
        white: vec![WHITE],
        active_area: area,
        crop,
        orientation: Orientation::from_exif(ifd0.u16(t::ORIENTATION).unwrap_or(1)),
        color: ColorData::default(),
        wb_multipliers: wb,
        linearized: false,
        opcodes: OpcodeLists::default(),
        metadata,
        lens_metadata: Default::default(),
        pixel_aspect: 1.0,
    };
    img.validate_for(mode)?;
    Ok(img)
}

/// Median of the masked columns left of the image (0 when there are none).
fn masked_black(data: &[u16], w: usize, left: usize) -> f32 {
    let mut v: Vec<u16> = data.chunks_exact(w).flat_map(|row| row.iter().take(left).copied()).collect();
    if v.is_empty() {
        return 0.0;
    }
    let mid = v.len() / 2;
    let (_, m, _) = v.select_nth_unstable(mid);
    f32::from(*m)
}

/// Scale the emerald sites (row 0, odd columns of the 2 × 2 cell) to the green sites' mean above black.
fn equalize_emerald(data: &mut [u16], w: usize, h: usize, left: usize, iw: usize, black: f32) {
    let mean = |data: &[u16], row0: usize, col0: usize| {
        let (mut s, mut c) = (0f64, 0f64);
        for y in (row0..h).step_by(2) {
            for x in (left + col0..left + iw).step_by(2) {
                if let Some(v) = data.get(y * w + x) {
                    s += f64::from(*v) - f64::from(black);
                    c += 1.0;
                }
            }
        }
        s / c.max(1.0)
    };
    // the phase counts from the crop's left edge: R E on even rows, G B on odd rows
    let (e, g) = (mean(data, 0, 1), mean(data, 1, 0));
    if !(e > 1.0 && g > 1.0) {
        return;
    }
    let gain = (g / e).clamp(0.25, 4.0) as f32;
    for y in (0..h).step_by(2) {
        for x in ((left + 1) % 2..w).step_by(2) {
            if let Some(v) = data.get_mut(y * w + x) {
                *v = ((f32::from(*v) - black) * gain + black).clamp(0.0, WHITE) as u16;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_bodies_only() {
        assert!(applies("DSC-F828") && applies(" DSC-V3 ") && !applies("DSC-R1") && !applies(""));
    }

    /// Truncated, empty and garbage files are errors, never panics.
    #[test]
    fn hostile_files_are_errors() {
        assert!(data_key(&[]).is_none());
        assert!(data_key(&vec![0xffu8; KEY_TABLE + 1]).is_none());
        let mut tiff = b"II*\x00\x08\x00\x00\x00".to_vec();
        tiff.extend_from_slice(&[3, 0]);
        for (tag, value) in [(0x100u16, 3360u32), (0x101, 2460)] {
            tiff.extend_from_slice(&tag.to_le_bytes());
            tiff.extend_from_slice(&4u16.to_le_bytes());
            tiff.extend_from_slice(&1u32.to_le_bytes());
            tiff.extend_from_slice(&value.to_le_bytes());
        }
        tiff.extend_from_slice(&0x110u16.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&9u32.to_le_bytes());
        tiff.extend_from_slice(&50u32.to_le_bytes());
        tiff.extend_from_slice(&[0, 0, 0, 0]);
        tiff.extend_from_slice(b"DSC-F828\0");
        for len in [tiff.len(), 200_000, 300_000] {
            let mut b = tiff.clone();
            b.resize(len, 0x5a);
            if let Ok(parsed) = Tiff::parse(&b) {
                for mode in [Mode::Header, Mode::Full] {
                    assert!(decode(&b, &parsed, mode).is_err(), "{len} {mode:?}");
                }
            }
        }
    }

    #[test]
    fn emerald_is_scaled_to_green() {
        let (w, h, left, iw) = (8, 4, 0, 8);
        let mut d = vec![0u16; w * h];
        for y in 0..h {
            for x in 0..w {
                d[y * w + x] = match (y % 2, x % 2) {
                    (0, 1) => 300,
                    (1, 0) => 600,
                    _ => 400,
                };
            }
        }
        equalize_emerald(&mut d, w, h, left, iw, 100.0);
        assert_eq!(d[1], 600);
        assert_eq!(masked_black(&d, w, 0), 0.0);
    }

    /// The raw.pixls.us layouts, written out here so that a changed table or offset in the decoder fails.
    const F828: (&str, usize, usize) = ("DSC-F828", 5, 3288);
    const V3: (&str, usize, usize) = ("DSC-V3", 59, 3109);

    /// A synthetic SRF: IFD0 with the size and model, the two key blocks where the bodies keep them, and the
    /// encrypted big-endian sensor words at the end of the file.
    fn synthetic(model: &str, w: usize, h: usize, sample: impl Fn(usize, usize) -> u16) -> Vec<u8> {
        let (file_key, data_key_value, index) = (0x1234_5678u32, 0x9abc_def0u32, 7u8);
        let mut file = b"II*\x00\x08\x00\x00\x00".to_vec();
        file.extend(5u16.to_le_bytes());
        // (Make and 14 bits a sample are what recognise the file as a Sony raw)
        let entries = [(0x100u16, 4u16, 1u32, w as u32), (0x101, 4, 1, h as u32), (0x102, 3, 1, 14), (0x10f, 2, 5, 84), (0x110, 2, 9, 74)];
        for (tag, kind, count, value) in entries {
            file.extend(tag.to_le_bytes());
            file.extend(kind.to_le_bytes());
            file.extend(count.to_le_bytes());
            file.extend(value.to_le_bytes());
        }
        file.extend([0; 4]);
        assert_eq!(file.len(), 74);
        file.extend(model.bytes().chain(std::iter::repeat(0)).take(9));
        file.resize(84, 0);
        file.extend(b"SONY\0");
        file.resize(202_000, 0);
        file[200_896] = index;
        let at = 200_896 + 4 * usize::from(index);
        file[at..at + 4].copy_from_slice(&file_key.to_be_bytes());
        let mut head = [0u8; 40];
        head[22..26].copy_from_slice(&data_key_value.to_le_bytes());
        apply_keystream_with(&mut head, seed_from_key(file_key));
        file[164_600..164_640].copy_from_slice(&head);
        let mut data: Vec<u8> = (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| sample(x, y).to_be_bytes()).collect();
        apply_keystream_with(&mut data, seed_from_key(data_key_value));
        file.extend(data);
        file
    }

    fn run(file: &[u8], mode: Mode) -> Result<RawImage> {
        decode(file, &Tiff::parse(file)?, mode)
    }

    fn samples(img: &RawImage) -> &[u16] {
        let RawData::U16(d) = &img.data else { panic!("float data") };
        d
    }

    /// The four sites of a 2 x 2 cell counted from the image's first column: (0, 0), (1, 0), (0, 1), (1, 1); the
    /// masked columns left of it read `masked`.
    fn cells(left: usize, masked: u16, cell: [u16; 4]) -> impl Fn(usize, usize) -> u16 {
        move |x, y| if x < left { masked } else { cell[(y % 2) * 2 + (x - left) % 2] }
    }

    #[test]
    fn v3_decodes_the_sensor_words_as_stored() {
        let (model, left, iw) = V3;
        let (w, h) = (left + iw + 4, 8);
        // the median of the masked columns, not their mean or first value
        let sample = |x: usize, y: usize| {
            if x < left { [90, 120, 120, 120, 9000][x % 5] } else { (x + 7 * y) as u16 }
        };
        let img = run(&synthetic(model, w, h, sample), Mode::Full).unwrap();
        assert_eq!((img.width, img.height, img.cpp, img.bits), (w, h, 1, 14));
        assert_eq!(img.cfa.as_ref().map(|c| c.name()).as_deref(), Some("GRBG"), "RGGB from column 59");
        assert_eq!((img.black.mean(), img.white_at(0)), (120.0, 16368.0));
        // the masked columns and the four right of the image are outside the active area; the crop is relative to it
        assert_eq!((img.active_area, img.crop), (Rect::new(59, 0, 3109, 8), Rect::new(0, 0, 3109, 8)));
        assert_eq!(img.normalized().unwrap().cfa.map(|c| c.name()).as_deref(), Some("RGGB"));
        assert_eq!((img.metadata.width, img.metadata.height), (Some(3109), Some(8)));
        let d = samples(&img);
        assert_eq!(d.len(), w * h);
        for (x, y) in [(0, 0), (58, 3), (59, 0), (60, 0), (59, 1), (w - 1, h - 1)] {
            assert_eq!(d[y * w + x], sample(x, y), "({x}, {y})");
        }
    }

    /// The header probe measures the samples, so a partial read must not plan to leave any of them out, although the
    /// file counts as ARW, whose header probe otherwise reads headers only.
    #[test]
    fn a_header_probe_plan_reads_the_whole_srf() {
        for (model, left, iw) in [F828, V3] {
            let file = synthetic(model, left + iw + 3, 8, |_, _| 100);
            for loaded_to in [50_000, file.len()] {
                let mut loaded = crate::sparse::Ranges::new();
                loaded.insert(0, loaded_to as u64);
                let plan = crate::sparse::header_plan(&file, &loaded);
                assert_eq!(plan, crate::sparse::HeaderPlan::Whole("an SRF header probe reads its samples"), "{model} {loaded_to}");
            }
        }
    }

    #[test]
    fn f828_scales_only_the_emerald_sites() {
        let (model, left, iw) = F828;
        let (w, h) = (left + iw + 3, 8);
        // R E / G B above a black of 100: E 400 is scaled to G's 800
        let img = run(&synthetic(model, w, h, cells(left, 100, [1100, 500, 900, 700])), Mode::Full).unwrap();
        assert_eq!(img.cfa.as_ref().map(|c| c.name()).as_deref(), Some("GRBG"));
        assert_eq!((img.black.mean(), img.white_at(0)), (100.0, 16368.0));
        assert_eq!((img.metadata.width, img.metadata.height), (Some(3288), Some(8)));
        let d = samples(&img);
        let cell = |x: usize, y: usize| d[y * w + x];
        assert_eq!([cell(left, 0), cell(left + 1, 0), cell(left, 1), cell(left + 1, 1)], [1100, 900, 900, 700]);
        assert_eq!(cell(left - 1, 0), 100, "masked columns keep their values");
    }

    /// No white balance is read from the file: it is estimated from the image area (here grey world, without a
    /// preview), the same for the header probe as for the full decode, and it survives DNG export.
    #[test]
    fn white_balance_is_estimated_and_header_matches_full() {
        for (model, left, iw) in [F828, V3] {
            let (w, h) = (left + iw + 3, 8);
            // above a black of 100: R 1000, G 800 (the F828's emerald 400 is scaled to it), B 500
            let green = if model == F828.0 { 500 } else { 900 };
            let file = synthetic(model, w, h, cells(left, 100, [1100, green, 900, 600]));
            let (header, full) = (run(&file, Mode::Header).unwrap(), run(&file, Mode::Full).unwrap());
            assert!(samples(&header).is_empty(), "{model}");
            assert_eq!(header.info(), full.info(), "{model}");
            let wb = full.wb_multipliers.expect("an estimate");
            assert!((wb[0] - 0.8).abs() < 0.01 && wb[1] == 1.0 && (wb[2] - 1.6).abs() < 0.01, "{model}: {wb:?}");
            let dng = crate::write_dng(&full, &Default::default()).unwrap();
            let back = crate::decode(&dng).unwrap();
            assert_eq!(back.active_area, full.active_area, "{model}");
            assert_eq!(back.normalized().unwrap(), full.normalized().unwrap(), "{model}");
            let neutral = back.color.as_shot_neutral.expect("AsShotNeutral");
            assert!((neutral[0] - 1.25).abs() < 0.02 && (neutral[2] - 0.625).abs() < 0.01, "{model}: {neutral:?}");
        }
    }

    /// The emerald gain is held to 0.25..=4, its result to the white level, and a frame without signal is left alone.
    #[test]
    fn emerald_gain_is_clamped() {
        let (model, left, iw) = F828;
        let (w, h) = (left + iw + 3, 8);
        for (green, emerald, want) in [(1000u16, 10u16, 40u16), (100, 1000, 250), (1000, 500, 1000), (1000, 1, 1), (1, 500, 500)] {
            let img = run(&synthetic(model, w, h, cells(left, 0, [2000, emerald, green, 700])), Mode::Full).unwrap();
            assert_eq!(samples(&img)[left + 1], want, "green {green}, emerald {emerald}");
        }
        // one emerald site far above the rest stays at the white level
        let base = cells(left, 0, [2000, 400, 1600, 700]);
        let img = run(&synthetic(model, w, h, |x, y| if (x, y) == (left + 1, 0) { 16000 } else { base(x, y) }), Mode::Full).unwrap();
        assert_eq!(samples(&img)[left + 1], 16368);
    }

    /// The guard against a wrong key or layout: 2^14 - 1 is a sample, 2^14 is not.
    #[test]
    fn a_sample_above_14_bits_is_refused() {
        for (model, left, iw) in [F828, V3] {
            let (w, h) = (left + iw + 3, 8);
            let with = |v: u16| synthetic(model, w, h, |x, y| if (x, y) == (w - 1, h - 1) { v } else { 500 });
            assert!(run(&with(16_383), Mode::Full).is_ok(), "{model}");
            for v in [16_384, u16::MAX] {
                let err = run(&with(v), Mode::Full).map(drop).unwrap_err().to_string();
                assert!(err.contains("above 14 bits"), "{model} {v}: {err}");
            }
            // another data key leaves noise
            let mut file = with(500);
            file[164_622] ^= 1;
            let err = run(&file, Mode::Full).map(drop).unwrap_err().to_string();
            assert!(err.contains("above 14 bits"), "{model}: {err}");
        }
    }

    /// Exactly the image's width and 8 rows decode; one less of either does not.
    #[test]
    fn the_sensor_must_hold_the_image() {
        for (model, left, iw) in [F828, V3] {
            let decodes = |w: usize, h: usize| run(&synthetic(model, w, h, |_, _| 500), Mode::Full);
            assert!(decodes(left + iw, 8).is_ok(), "{model}");
            assert!(decodes(left + iw - 1, 8).is_err(), "{model}: narrower than the image");
            assert!(decodes(left + iw, 7).is_err(), "{model}: under 8 rows");
        }
    }
}
