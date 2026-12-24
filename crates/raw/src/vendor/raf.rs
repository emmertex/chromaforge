//! Fujifilm RAF — uncompressed, lossless compressed and lossy compressed Bayer and X-Trans.
//!
//! Sources: the ExifTool FujiFilm tag-name documentation (RAF header record tags `0x0100` RawImageFullSize,
//! `0x0110` RawImageCropTopLeft, `0x0111` RawImageCroppedSize, `0x0131` XTransLayout; raw-IFD tags `0xf001`
//! width, `0xf002` height, `0xf003` bits, `0xf007` strip offset, `0xf008` strip byte count, `0xf00a` black
//! levels, `0xf00e` WB_GRBLevels) and our own black-box analysis of CC0 samples from raw.pixls.us:
//!
//! - The file starts with a 16-byte magic, version and camera name; at byte 84 eight big-endian `u32`s give the
//!   embedded JPEG (offset, length), the header-record directory (offset, length) and the raw block (offset,
//!   length). The record directory is a `u32` count then `(u16 tag, u16 size, data)` records, big-endian.
//! - In current bodies the raw block is a little-endian TIFF whose IFD0 has a `0xf000` IFD pointer to the raw
//!   IFD; offsets in it are relative to the raw block.
//! - Sample packing, found by testing candidate bit orders for the smoothest image: 16-bit little-endian words;
//!   12-bit LSB-first bit stream; 14-bit (and other depths) stored as little-endian 32-bit words read MSB-first.
//!   Raw-IFD flag `0xf006` = 1 selects the 32-bit-word packing at any depth: 12-bit files with the flag set
//!   (FinePix S1, X-A10, SL1000) are word-packed like the 14-bit ones, the 12-bit files without it are LSB-first.
//!   `0xf005`, when non-zero, is the row stride in 32-bit words.
//! - CFA: the X-Trans layout record (36 bytes, 0 = R, 1 = G, 2 = B) is stored in reverse order and, reversed,
//!   is anchored at raw pixel (0, 0) — verified on X-Trans I and III samples by minimising the difference
//!   between horizontally / vertically adjacent "green" samples over all 72 orientations/phases, and by colour
//!   renders. Bayer bodies (X-A series) use RGGB at (0, 0), verified by colour renders.
//! - Striped predictive compression is decoded by `rafc`; see `docs/raf-compression.md`.
//! - Refused rather than guessed: a layout record that is not 36 bytes of 0, 1, 2, a missing one in a damaged header
//!   directory, a damaged raw IFD, and a black table that is absent or gives differing values for some other number of
//!   filter sites than the pattern has.

use super::{active_rows, white_from_data};
use crate::unpack::{unpack_lsb, unpack_words32_msb};
use crate::{BlackLevel, Cfa, ColorData, Mode, OpcodeLists, RawData, RawError, RawFormat, RawImage, Rect, Result};
use lcc_geom::Orientation;
use lcc_tiff::{ByteOrder, Ifd, Tiff};
use rayon::prelude::*;

const CROP_TOP_LEFT: u16 = 0x0110;
const CROPPED_SIZE: u16 = 0x0111;
const XTRANS_LAYOUT: u16 = 0x0131;
/// Raw-IFD flag `0xf006`: 1 in every 12- and 14-bit file here whose samples are packed into 32-bit words (the 12-bit
/// ones are otherwise an LSB-first stream), 0 where they are an LSB-first stream or 16-bit words.
const PACKED_WORDS: u16 = 0xf006;

/// The fixed-position header pointers.
pub(crate) struct Header<'a> {
    pub jpeg: Option<&'a [u8]>,
    pub records: Vec<(u16, &'a [u8])>,
    /// The record directory is missing or cut short, so records may have been lost.
    pub records_damaged: bool,
    pub raw: Option<&'a [u8]>,
}

fn be32(b: &[u8], at: usize) -> Option<usize> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize)
}

/// The range of `b` an (offset, length) pair of the header names, cut to the buffer; `None` for a zero offset or length, or a
/// range with nothing in it.
fn span(b: &[u8], off: Option<usize>, len: Option<usize>) -> Option<std::ops::Range<usize>> {
    let (o, l) = (off?, len?);
    if o == 0 || l == 0 {
        return None;
    }
    let range = o..o.checked_add(l)?.min(b.len());
    b.get(range.clone()).filter(|s| !s.is_empty()).map(|_| range)
}

fn slice(b: &[u8], off: Option<usize>, len: Option<usize>) -> Option<&[u8]> {
    span(b, off, len).and_then(|r| b.get(r))
}

/// Where the header's embedded JPEG (the one [`header`] gives as `jpeg`) is in `b`, cut to it: the range a preview is taken from.
pub(crate) fn jpeg_range(b: &[u8]) -> Option<std::ops::Range<usize>> {
    if !b.starts_with(b"FUJIFILMCCD-RAW") || b.len() < 108 {
        return None;
    }
    span(b, be32(b, 84), be32(b, 88))
}

pub(crate) fn header(b: &[u8]) -> Result<Header<'_>> {
    if !b.starts_with(b"FUJIFILMCCD-RAW") || b.len() < 108 {
        return Err(RawError::NotRaw);
    }
    let jpeg = slice(b, be32(b, 84), be32(b, 88));
    let raw = slice(b, be32(b, 100), be32(b, 104));
    let mut records = Vec::new();
    let mut records_damaged = true;
    if let Some(dir) = slice(b, be32(b, 92), be32(b, 96))
        && let Some(declared) = be32(dir, 0)
    {
        let mut p = 4;
        for _ in 0..declared.min(4096) {
            let Some(h) = dir.get(p..p + 4) else { break };
            let (tag, size) = (u16::from_be_bytes([h[0], h[1]]), u16::from_be_bytes([h[2], h[3]]) as usize);
            let Some(d) = dir.get(p + 4..p + 4 + size) else { break };
            records.push((tag, d));
            p += 4 + size;
        }
        records_damaged = records.len() < declared;
    }
    Ok(Header { jpeg, records, records_damaged, raw })
}

pub(super) fn record<'a>(h: &Header<'a>, tag: u16) -> Option<&'a [u8]> {
    h.records.iter().find(|r| r.0 == tag).map(|r| r.1)
}

/// A record holding two big-endian `u16`s.
pub(super) fn pair(h: &Header, tag: u16) -> Option<(usize, usize)> {
    let d = record(h, tag).filter(|d| d.len() >= 4)?;
    Some((u16::from_be_bytes([d[0], d[1]]) as usize, u16::from_be_bytes([d[2], d[3]]) as usize))
}

/// Whether the raw block is a TIFF (current bodies) rather than the bare sample array of the pre-X ones. A bare array
/// of 12- or 14-bit samples cannot start this way: `II` and `MM` are both above 16383 as a word.
fn is_tiff(raw: &[u8]) -> bool {
    matches!(raw.get(..4), Some([b'I', b'I', 42 | 43, 0] | [b'M', b'M', 0, 42 | 43]))
}

pub(crate) fn raw_ifd(raw: &[u8]) -> Result<Ifd> {
    if !is_tiff(raw) {
        return Err(RawError::Unsupported("RAF without a raw IFD (older FinePix layout)".into()));
    }
    let tiff = Tiff::parse(raw)?;
    let off = tiff.ifds.first().and_then(|i| i.u64(0xf000)).ok_or_else(|| RawError::Unsupported("RAF without a raw IFD".into()))?;
    let (ifd, _) = lcc_tiff::parse_ifd_at(raw, off, ByteOrder::Little, 0, false, &Default::default())?;
    Ok(ifd)
}

/// The camera name in the file header (bytes 28..60, NUL padded): the Exif `Model` of every sample.
fn camera_name(b: &[u8]) -> String {
    let name = b.get(28..60).unwrap_or_default();
    let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    String::from_utf8_lossy(name.get(..end).unwrap_or_default()).trim().to_string()
}

/// The CFA: X-Trans from the (reversed) layout record, RGGB for a body without one. A record that is not such a
/// table, or none in a directory that lost records, is an error: an X-Trans mosaic read as RGGB has wrong colours.
fn cfa(h: &Header) -> Result<Cfa> {
    match record(h, XTRANS_LAYOUT) {
        Some(l) if l.len() == 36 && l.iter().all(|&c| c <= 2) => Ok(Cfa { width: 6, height: 6, pattern: l.iter().rev().copied().collect() }),
        Some(l) => Err(RawError::Corrupt(format!("RAF X-Trans layout record (0x0131) of {} bytes is not 36 values of 0, 1 or 2", l.len()))),
        None if h.records_damaged => Err(RawError::Corrupt("RAF header directory is damaged: the colour filter layout cannot be told".into())),
        None => Ok(Cfa::bayer_static("RGGB")),
    }
}

/// The black level from table `0xf00a` (one value, or one per CFA position, anchored at raw pixel (0, 0)), re-anchored
/// at the active area. A table that says neither is an error rather than a guess or a silent zero.
fn black_level(table: Option<Vec<f64>>, cfa: &Cfa, active: Rect) -> Result<BlackLevel> {
    let v = table.filter(|v| !v.is_empty()).ok_or_else(|| RawError::Unsupported("Fujifilm RAF without a black level table (0xf00a)".into()))?;
    let first = v.first().copied().unwrap_or_default();
    if v.iter().all(|&b| b == first) {
        return Ok(BlackLevel::uniform(first as f32));
    }
    let (cw, chh) = (cfa.width, cfa.height);
    if v.len() != cfa.pattern.len() {
        return Err(RawError::Unsupported(format!("Fujifilm RAF with {} differing black levels for a {cw}x{chh} filter pattern", v.len())));
    }
    let values = (0..chh * cw).map(|i| v[((i / cw + active.y) % chh) * cw + (i % cw + active.x) % cw] as f32).collect();
    Ok(BlackLevel { repeat_rows: chh, repeat_cols: cw, values, ..Default::default() })
}

/// Unpack one row of `bits`-bit samples in Fujifilm's packing. `words32`: the raw IFD's `0xf006` flag is set, the
/// samples are MSB-first in little-endian 32-bit words whatever the depth; otherwise 16-bit words, a 12-bit
/// LSB-first bit stream, or (other depths) the same 32-bit words.
pub(crate) fn unpack_row(src: &[u8], bits: u32, words32: bool, out: &mut [u16]) {
    match bits {
        16 => out.iter_mut().zip(src.as_chunks::<2>().0).for_each(|(o, c)| *o = u16::from_le_bytes([c[0], c[1]])),
        12 if !words32 => unpack_lsb(src, 12, out),
        _ => unpack_words32_msb(src, ByteOrder::Little, bits, out),
    }
}

/// The Kelvin scale of a body without colour matrices, from tag `0xf00c` (`WB_GRBLevelsStandard`; tag number from
/// `exiftool -v3` run as a black-box tool on the files): `G R B 17 G R B 21`, the camera's own neutral multipliers
/// for Illuminant A and D65 (see [`crate::kelvin_presets::KelvinPresets::from_neutral_pair`]).
fn fuji_kelvin_presets(ifd: &Ifd) -> Option<crate::kelvin_presets::KelvinPresets> {
    let v = ifd.f64s(0xf00c).filter(|v| v.len() >= 8)?;
    let grb = |at: usize, code: f64| {
        (v[at + 3] == code && v[at] > 0.0 && v[at + 1] > 0.0 && v[at + 2] > 0.0)
            .then(|| [(v[at + 1] / v[at]) as f32, 1.0, (v[at + 2] / v[at]) as f32])
    };
    let (a, d65) = (grb(0, 17.0)?, grb(4, 21.0)?);
    crate::kelvin_presets::KelvinPresets::from_neutral_pair(a, d65)
}

pub(crate) fn decode(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    let h = header(bytes)?;
    let raw = h.raw.ok_or_else(|| RawError::Corrupt("RAF without raw data".into()))?;
    let ifd = match raw_ifd(raw) {
        Ok(ifd) => ifd,
        // (a TIFF that doesn't parse is a damaged current file, not an old layout: its error stands)
        Err(_) if !is_tiff(raw) && super::raf_superccd::applies(&h) => return super::raf_superccd::decode(&h, raw, &camera_name(bytes), mode),
        Err(e) => return Err(e),
    };
    let get = |t: u16| ifd.u64(t).map(|v| usize::try_from(v).map_err(|_| RawError::Limit("RAF IFD value too large"))).transpose();
    let (w, hgt) = (get(0xf001)?.unwrap_or(0), get(0xf002)?.unwrap_or(0));
    let bits = ifd.u64(0xf003).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
    let (off, len) = (get(0xf007)?.unwrap_or(0), get(0xf008)?.unwrap_or(0));
    if w == 0 || hgt == 0 || !(8..=16).contains(&bits) {
        return Err(RawError::Corrupt(format!("RAF raw IFD: {w}x{hgt}, {bits} bits")));
    }
    let n = w.checked_mul(hgt).filter(|n| *n <= crate::MAX_SAMPLES).ok_or(RawError::Limit("image too large"))?;
    let src = raw
        .get(off..off.checked_add(len).ok_or_else(|| RawError::Corrupt("RAF strip size overflow".into()))?)
        .ok_or_else(|| RawError::Corrupt("RAF strip outside file".into()))?;
    let cfa = cfa(&h)?;
    let compression = be32(bytes, 108).unwrap_or(0);
    let compressed = match compression {
        0 => false,
        2 | 3 => true,
        _ => return Err(RawError::Unsupported(format!("Fujifilm RAF compression mode {compression}"))),
    };
    let mut data = Vec::new();
    if compressed {
        if cfa.width == 6 && cfa != Cfa::xtrans() {
            return Err(RawError::Unsupported("Fujifilm compressed RAF with an unknown X-Trans layout".into()));
        }
        let flag = if compression == 2 { 1 } else { 0 };
        if src.get(2) != Some(&flag) {
            return Err(RawError::Corrupt("RAF container and stream compression modes disagree".into()));
        }
        data = super::rafc::decode(src, w, hgt, bits, cfa.width == 6, mode)?;
    } else {
        let words32 = ifd.u64(PACKED_WORDS).is_some_and(|v| v != 0);
        // Samples may use 16-bit words (e.g. 14-bit X-T20); otherwise they are packed at `bits`.
        let store = if len as u64 >= (n as u64) * 2 { 16 } else { bits };
        let packed_row = w.checked_mul(store as usize).map(|n| n.div_ceil(8)).ok_or(RawError::Limit("RAF row too large"))?;
        let stride = match get(0xf005)?.unwrap_or(0) {
            0 => packed_row,
            words => words.checked_mul(4).ok_or(RawError::Limit("RAF stride too large"))?.max(packed_row),
        };
        let required = stride.checked_mul(hgt - 1).and_then(|n| n.checked_add(packed_row)).ok_or(RawError::Limit("RAF strip too large"))?;
        if len < required {
            return Err(RawError::Unsupported(format!("Fujifilm RAF packing ({len} bytes for {w}x{hgt} {bits}-bit)")));
        }
        if mode == Mode::Full {
            data = vec![0u16; n];
            data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
                // `required <= src.len()` proves these row offsets fit, including the final row.
                let s = src.get(y * stride..y * stride + packed_row).unwrap_or(&[]);
                unpack_row(s, store, words32, row);
            });
        }
    }

    let active = match (pair(&h, CROP_TOP_LEFT), pair(&h, CROPPED_SIZE)) {
        (Some((top, left)), Some((ch, cw))) if ch > 0 && cw > 0 => Rect::new(left, top, cw, ch).clipped(w, hgt),
        _ => Rect::new(0, 0, w, hgt),
    };
    let active = if active.width == 0 || active.height == 0 { Rect::new(0, 0, w, hgt) } else { active };
    let black = black_level(ifd.f64s(0xf00a), &cfa, active)?;
    let wb =
        ifd.f64s(0xf00e).filter(|v| v.len() >= 3 && v.iter().take(3).all(|x| *x > 0.0)).map(|v| [(v[1] / v[0]) as f32, 1.0, (v[2] / v[0]) as f32]);
    // the borders outside the active area can hold their own saturated runs
    let white = white_from_data(&active_rows(&data, w, active), bits);
    let kelvin_presets = fuji_kelvin_presets(&ifd);

    let mut metadata = h.jpeg.map(lcc_meta::extract).unwrap_or_default();
    metadata.width = Some(active.width as u32);
    metadata.height = Some(active.height as u32);
    let orientation = metadata.orientation.unwrap_or(Orientation::Normal);
    let img = RawImage {
        format: RawFormat::Raf,
        width: w,
        height: hgt,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(cfa),
        bits,
        black,
        white: vec![white],
        active_area: active,
        crop: Rect::new(0, 0, active.width, active.height),
        orientation,
        color: ColorData { kelvin_presets, ..Default::default() },
        wb_multipliers: wb,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists { list3: super::raf_lens::corrections(&camera_name(bytes), &ifd, active), ..Default::default() },
        metadata,
        lens_metadata: Default::default(),
    };
    img.validate_for(mode)?;
    Ok(img)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// Build a minimal RAF: header, records, raw block (LE TIFF whose IFD0 points to a 0xf000 raw IFD).
    pub(crate) fn raf(w: u32, h: u32, bits: u32, strip: Vec<u8>, layout: Option<[u8; 36]>, jpeg: &[u8]) -> Vec<u8> {
        raf_flagged(w, h, bits, strip, layout, jpeg, 0)
    }

    /// [`raf`] with the raw IFD's `0xf006` flag set to `words32`.
    pub(crate) fn raf_flagged(w: u32, h: u32, bits: u32, strip: Vec<u8>, layout: Option<[u8; 36]>, jpeg: &[u8], words32: u32) -> Vec<u8> {
        raf_full(w, h, bits, strip, layout, jpeg, words32, "TEST", &[])
    }

    /// [`raf_flagged`] with the camera name in the header and extra raw-IFD entries of signed rationals.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn raf_full(
        w: u32,
        h: u32,
        bits: u32,
        strip: Vec<u8>,
        layout: Option<[u8; 36]>,
        jpeg: &[u8],
        words32: u32,
        model: &str,
        extra: &[(u16, Vec<(i32, i32)>)],
    ) -> Vec<u8> {
        raf_build(w, h, bits, strip, layout, jpeg, words32, model, extra, &[])
    }

    /// [`raf_full`] with raw-IFD LONG entries too; one with the tag of a standard entry replaces it.
    #[allow(clippy::too_many_arguments)]
    fn raf_build(
        w: u32,
        h: u32,
        bits: u32,
        strip: Vec<u8>,
        layout: Option<[u8; 36]>,
        jpeg: &[u8],
        words32: u32,
        model: &str,
        extra: &[(u16, Vec<(i32, i32)>)],
        longs: &[(u16, Vec<u32>)],
    ) -> Vec<u8> {
        let mut block = b"II*\0\x08\0\0\0".to_vec();
        let sub_off: u32 = 8 + 2 + 12 + 4;
        block.extend_from_slice(&1u16.to_le_bytes());
        block.extend_from_slice(&[0x00, 0xf0, 13, 0, 1, 0, 0, 0]);
        block.extend_from_slice(&sub_off.to_le_bytes());
        block.extend_from_slice(&0u32.to_le_bytes());
        let standard = [0xf001, 0xf002, 0xf003, 0xf006, 0xf007, 0xf008, 0xf00a, 0xf00e];
        let n = 8u32 + extra.len() as u32 + longs.iter().filter(|(t, _)| !standard.contains(t)).count() as u32;
        let wb_off = sub_off + 2 + 12 * n + 4;
        // out-of-line data after the white balance: each extra table in turn, then the strip
        let mut next = wb_off + 12;
        let mut table_at = Vec::new();
        for (_, v) in extra {
            table_at.push(next);
            next += 8 * v.len() as u32;
        }
        let mut long_at = Vec::new();
        for (_, v) in longs {
            long_at.push(next);
            next += if v.len() > 1 { 4 * v.len() as u32 } else { 0 };
        }
        let strip_off = next;
        // (tag, type, count, value or offset), in tag order
        let mut entries: Vec<(u16, u16, u32, u32)> = vec![
            (0xf001, 4, 1, w),
            (0xf002, 4, 1, h),
            (0xf003, 4, 1, bits),
            (0xf006, 4, 1, words32),
            (0xf007, 4, 1, strip_off),
            (0xf008, 4, 1, strip.len() as u32),
            (0xf00a, 4, 1, 64),
            (0xf00e, 4, 3, wb_off),
        ];
        for ((tag, v), at) in extra.iter().zip(&table_at) {
            entries.push((*tag, 10, v.len() as u32, *at));
        }
        for ((tag, v), at) in longs.iter().zip(&long_at) {
            entries.retain(|e| e.0 != *tag);
            entries.push((*tag, 4, v.len() as u32, if v.len() > 1 { *at } else { v.first().copied().unwrap_or(0) }));
        }
        entries.sort_by_key(|e| e.0);
        block.extend_from_slice(&(n as u16).to_le_bytes());
        for (tag, ty, count, v) in entries {
            block.extend_from_slice(&tag.to_le_bytes());
            block.extend_from_slice(&ty.to_le_bytes());
            block.extend_from_slice(&count.to_le_bytes());
            block.extend_from_slice(&v.to_le_bytes());
        }
        block.extend_from_slice(&0u32.to_le_bytes());
        for v in [300u32, 600, 450] {
            block.extend_from_slice(&v.to_le_bytes());
        }
        for (_, v) in extra {
            for (num, den) in v {
                block.extend_from_slice(&num.to_le_bytes());
                block.extend_from_slice(&den.to_le_bytes());
            }
        }
        for (_, v) in longs.iter().filter(|(_, v)| v.len() > 1) {
            v.iter().for_each(|x| block.extend_from_slice(&x.to_le_bytes()));
        }
        block.extend_from_slice(&strip);
        let mut recs: Vec<u8> = Vec::new();
        let mut nrec = 0u32;
        let mut add = |tag: u16, d: &[u8]| {
            recs.extend_from_slice(&tag.to_be_bytes());
            recs.extend_from_slice(&(d.len() as u16).to_be_bytes());
            recs.extend_from_slice(d);
            nrec += 1;
        };
        add(0x0100, &[(h >> 8) as u8, h as u8, (w >> 8) as u8, w as u8]);
        add(0x0110, &[0, 2, 0, 4]);
        add(0x0111, &[0, (h - 2) as u8, 0, (w - 4) as u8]);
        if let Some(l) = layout {
            add(0x0131, &l);
        }
        let mut dir = nrec.to_be_bytes().to_vec();
        dir.extend_from_slice(&recs);
        let mut out = b"FUJIFILMCCD-RAW 0201FF000000".to_vec();
        out.extend_from_slice(model.as_bytes());
        out.resize(108, 0);
        if strip.starts_with(b"IS") {
            let compression = if strip.get(2) == Some(&0) { 3u32 } else { 2u32 };
            out.extend_from_slice(&compression.to_be_bytes());
        }
        let jpeg_off = 160u32;
        let dir_off = jpeg_off + jpeg.len() as u32;
        let raw_off = dir_off + dir.len() as u32;
        for (i, v) in [jpeg_off, jpeg.len() as u32, dir_off, dir.len() as u32, raw_off, block.len() as u32].iter().enumerate() {
            out[84 + i * 4..88 + i * 4].copy_from_slice(&v.to_be_bytes());
        }
        out.resize(160, 0);
        out.extend_from_slice(jpeg);
        out.extend_from_slice(&dir);
        out.extend_from_slice(&block);
        out
    }

    /// A RAF of just the given header records and raw block, as the pre-X bodies write it.
    pub(crate) fn bare_raf(records: &[(u16, &[u8])], raw: &[u8]) -> Vec<u8> {
        let mut dir = (records.len() as u32).to_be_bytes().to_vec();
        for (tag, d) in records {
            dir.extend_from_slice(&tag.to_be_bytes());
            dir.extend_from_slice(&(d.len() as u16).to_be_bytes());
            dir.extend_from_slice(d);
        }
        let mut out = b"FUJIFILMCCD-RAW".to_vec();
        out.resize(160, 0);
        let raw_off = 160 + dir.len();
        for (i, v) in [160, dir.len(), raw_off, raw.len()].into_iter().enumerate() {
            out[92 + i * 4..96 + i * 4].copy_from_slice(&(v as u32).to_be_bytes());
        }
        out.extend_from_slice(&dir);
        out.extend_from_slice(raw);
        out
    }

    fn pack(px: &[u16], bits: u32) -> Vec<u8> {
        match bits {
            16 => px.iter().flat_map(|v| v.to_le_bytes()).collect(),
            12 => {
                let mut o = Vec::new();
                for p in px.chunks(2) {
                    let v = p[0] as u32 | (p[1] as u32) << 12;
                    o.extend_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8]);
                }
                o
            }
            _ => {
                // MSB-first stream, then byte-swap every 32-bit word
                let mut bitsv: Vec<u8> = Vec::new();
                let (mut acc, mut n) = (0u64, 0u32);
                for &v in px {
                    acc = (acc << bits) | v as u64;
                    n += bits;
                    while n >= 8 {
                        bitsv.push((acc >> (n - 8)) as u8);
                        n -= 8;
                    }
                }
                if n > 0 {
                    bitsv.push((acc << (8 - n)) as u8);
                }
                bitsv.resize(bitsv.len().div_ceil(4) * 4, 0);
                bitsv.chunks(4).flat_map(|c| [c[3], c[2], c[1], c[0]]).collect()
            }
        }
    }

    #[test]
    fn decodes_all_packings() {
        let (w, h) = (16u32, 6u32);
        for (bits, store) in [(12u32, 12u32), (14, 14), (14, 16), (16, 16)] {
            let px: Vec<u16> = (0..w * h).map(|i| ((i * 977) % (1 << bits.min(14))) as u16).collect();
            let layout: [u8; 36] = std::array::from_fn(|i| Cfa::xtrans().pattern[35 - i]);
            let bytes = raf(w, h, bits, pack(&px, store), Some(layout), b"\xff\xd8\xff\xd9");
            assert_eq!(crate::probe(&bytes), Some(RawFormat::Raf));
            let r = crate::decode(&bytes).unwrap_or_else(|e| panic!("{bits}: {e}"));
            assert_eq!(crate::probe_info(&bytes).unwrap(), r.info());
            assert_eq!(r.data, RawData::U16(px), "{bits}-bit");
            assert_eq!(r.cfa, Some(Cfa::xtrans()));
            assert_eq!(r.active_area, Rect::new(4, 2, 12, 4));
            assert_eq!(r.black.mean(), 64.0);
            assert_eq!(r.wb_multipliers, Some([2.0, 1.0, 1.5]));
        }
        let bytes = raf(w, h, 16, pack(&[0; 96], 16), None, b"");
        assert_eq!(crate::decode(&bytes).unwrap().cfa.unwrap().name(), "RGGB");
        let mut px = vec![0; 96];
        px[0] = 0x5349;
        let mut bytes = raf(w, h, 16, pack(&px, 16), None, b"");
        bytes[108..112].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(crate::decode(&bytes).unwrap().data, RawData::U16(px));
        // too little data for the size: compressed
        let bytes = raf(w, h, 14, vec![0; 20], None, b"");
        assert!(matches!(crate::decode(&bytes), Err(RawError::Unsupported(_))));
    }

    /// Raw IFD flag `0xf006` selects the 32-bit-word packing at 12 bits; without it 12 bits are an LSB-first stream.
    #[test]
    fn flag_selects_word_packed_12_bit() {
        let (w, h) = (16u32, 6u32);
        let px: Vec<u16> = (0..w * h).map(|i| ((i * 977) % 4096) as u16).collect();
        // the same 12-bit samples as little-endian 32-bit words (what the 14-bit branch of `pack` writes)
        let mut stream: Vec<u8> = Vec::new();
        let (mut acc, mut n) = (0u64, 0u32);
        for &v in &px {
            acc = (acc << 12) | v as u64;
            n += 12;
            while n >= 8 {
                stream.push((acc >> (n - 8)) as u8);
                n -= 8;
            }
        }
        let le: Vec<u8> = stream.chunks(4).flat_map(|c| [c[3], c[2], c[1], c[0]]).collect();
        let decode = |bytes: Vec<u8>| crate::decode(&bytes).unwrap().data;
        assert_eq!(decode(raf_flagged(w, h, 12, le.clone(), None, b"", 1)), RawData::U16(px.clone()));
        // flag clear: the same bytes are read as the LSB-first stream, which gives other samples
        assert_ne!(decode(raf_flagged(w, h, 12, le, None, b"", 0)), RawData::U16(px.clone()));
        assert_eq!(decode(raf_flagged(w, h, 12, pack(&px, 12), None, b"", 0)), RawData::U16(px));
    }

    /// The lens tables of the raw IFD reach `Mode::Header` and `Mode::Full` alike, only for validated cameras,
    /// and survive a DNG round trip. The frame is 12 × 4 after the crop records (4, 2).
    #[test]
    fn lens_tables_become_opcodes_for_validated_cameras() {
        let (w, h) = (16u32, 6u32);
        let half = 12.0f64.hypot(4.0) / 2.0;
        let rat = |v: &[f64]| -> Vec<(i32, i32)> { v.iter().map(|x| ((x * 1.0e6).round() as i32, 1_000_000)).collect() };
        let knots = [0.3535211268, 0.5, 0.6126760563, 0.7070422535, 0.7908450704, 0.8661971831, 0.9352112676, 1.0, 1.06056338];
        let table = |values: &[f64]| {
            let mut v = vec![half / 9.0];
            v.extend_from_slice(&knots);
            v.extend_from_slice(values);
            rat(&v)
        };
        let dist = [-1.2, -2.4, -3.5, -4.4, -5.3, -5.9, -6.3, -6.4, -6.4];
        let vig = [98.5, 96.9, 94.9, 91.0, 84.7, 78.4, 73.0, 67.5, 67.5];
        // the colour-plane table is present in real files and ignored
        let ca = [-0.00003, -0.00009, -0.00015, -0.0002, -0.00027, -0.00034, -0.00046, -0.0006, -0.0006];
        let extra = vec![(0xf00b, table(&dist)), (0xf00f, table(&ca)), (0xf010, table(&vig))];
        for (model, expected) in [("X-T4", 2), ("GFX 100", 2), ("X-T6", 0), ("X-T4 II", 0), ("", 0)] {
            let bytes = raf_full(w, h, 16, pack(&[1000; 96], 16), None, b"", 0, model, &extra);
            let header = decode(&bytes, Mode::Header).unwrap();
            let full = crate::decode(&bytes).unwrap();
            assert_eq!(header.info(), full.info(), "{model}");
            assert_eq!(full.opcodes.list3.len(), expected, "{model}");
            // (the vignette gain first, then the warp: see `raf_lens::corrections`)
            if expected == 0 {
                continue;
            }
            let [crate::Opcode::FixVignetteRadial { .. }, crate::Opcode::WarpRectilinear { planes, center, .. }] = full.opcodes.list3.as_slice()
            else {
                panic!("{model}: {:?}", full.opcodes.list3)
            };
            assert_eq!((planes.len(), *center), (1, [0.5, 0.5]), "{model}");
            let dng = crate::write_dng(&full, &Default::default()).unwrap();
            assert_eq!(crate::decode(&dng).unwrap().opcodes.list3, full.opcodes.list3, "{model}");
        }
        // a table in another scale is left alone, and so is a file without tables
        let wrong: Vec<(u16, Vec<(i32, i32)>)> =
            extra.iter().map(|(t, v)| (*t, v.iter().map(|&(n, d)| if n == v[0].0 { (n * 2, d) } else { (n, d) }).collect())).collect();
        let bytes = raf_full(w, h, 16, pack(&[1000; 96], 16), None, b"", 0, "X-T4", &wrong);
        assert!(crate::decode(&bytes).unwrap().opcodes.list3.iter().all(|o| !matches!(o, crate::Opcode::WarpRectilinear { .. })));
        let bytes = raf_full(w, h, 16, pack(&[1000; 96], 16), None, b"", 0, "X-T4", &[]);
        assert!(crate::decode(&bytes).unwrap().opcodes.list3.is_empty());
    }

    #[test]
    fn overflowing_row_stride_is_an_error() {
        let mut bytes = raf(16, 6, 16, vec![0; 192], None, &[]);
        let off = be32(&bytes, 100).unwrap();
        // Replace WB with a LONG8 stride, pointing to the existing out-of-line WB storage.
        bytes[off + 112..off + 116].copy_from_slice(&[0x05, 0xf0, 16, 0]);
        bytes[off + 116..off + 120].copy_from_slice(&1u32.to_le_bytes());
        bytes[off + 128..off + 136].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(matches!(crate::decode(&bytes), Err(RawError::Limit(_))));
    }

    fn ramp(n: u32) -> Vec<u16> {
        (0..n).map(|i| ((i * 977) % 16000) as u16).collect()
    }

    fn xtrans_record() -> [u8; 36] {
        std::array::from_fn(|i| Cfa::xtrans().pattern[35 - i])
    }

    /// Rows of 16 x 6 16-bit samples `stride` bytes apart (the padding is junk; none follows the last row).
    fn padded(px: &[u16], stride: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for row in px.chunks(16) {
            out.resize(out.len().next_multiple_of(stride), 0xee);
            out.extend(pack(row, 16));
        }
        out
    }

    fn with_longs(w: u32, h: u32, bits: u32, strip: Vec<u8>, layout: Option<[u8; 36]>, longs: &[(u16, Vec<u32>)]) -> Vec<u8> {
        raf_build(w, h, bits, strip, layout, b"", 0, "TEST", &[], longs)
    }

    /// Tag `0xf005` is the row stride in 32-bit words; one shorter than a row is ignored.
    #[test]
    fn row_stride_is_in_words_and_never_below_a_row() {
        let px = ramp(96);
        for (words, stride) in [(8u32, 32usize), (10, 40), (12, 48)] {
            let bytes = with_longs(16, 6, 16, padded(&px, stride), None, &[(0xf005, vec![words])]);
            assert_eq!(crate::decode(&bytes).unwrap().data, RawData::U16(px.clone()), "{words} words");
        }
        let short = with_longs(16, 6, 16, pack(&px, 16), None, &[(0xf005, vec![7])]);
        assert_eq!(crate::decode(&short).unwrap().data, RawData::U16(px));
    }

    /// The strip must hold every row whole: exactly that many bytes decode, one fewer is an error.
    #[test]
    fn a_strip_one_byte_short_is_an_error() {
        let px = ramp(96);
        for (bits, strip, longs) in [(16, pack(&px, 16), vec![]), (14, pack(&px, 14), vec![]), (16, padded(&px, 40), vec![(0xf005, vec![10])])] {
            let full = with_longs(16, 6, bits, strip.clone(), None, &longs);
            assert!(crate::decode(&full).is_ok(), "{bits}-bit, {} bytes", strip.len());
            let short = with_longs(16, 6, bits, strip[..strip.len() - 1].to_vec(), None, &longs);
            assert!(matches!(crate::decode(&short), Err(RawError::Unsupported(_))), "{bits}-bit, {} bytes", strip.len() - 1);
            assert!(crate::probe_info(&short).is_err());
        }
    }

    /// Differing black levels are one per CFA position from raw pixel (0, 0); the decoded ones start at the active
    /// area, here (4, 2), which is not a multiple of the 6 x 6 X-Trans pattern.
    #[test]
    fn per_position_black_starts_at_the_active_area() {
        let table: Vec<u32> = (100..136).collect();
        let bytes = with_longs(16, 8, 16, pack(&ramp(128), 16), Some(xtrans_record()), &[(0xf00a, table)]);
        let r = crate::decode(&bytes).unwrap();
        assert_eq!((r.active_area.x, r.active_area.y), (4, 2));
        for y in 0..6 {
            for x in 0..6 {
                let want = 100 + ((y + 2) % 6) * 6 + (x + 4) % 6;
                assert_eq!(r.black.at(x, y, 0, 1), want as f32, "({x}, {y})");
            }
        }
    }

    #[test]
    fn a_black_table_that_says_neither_one_nor_per_position_is_an_error() {
        let area = Rect::new(0, 0, 8, 8);
        let (bayer, xtrans) = (Cfa::bayer_static("RGGB"), Cfa::xtrans());
        let level = |v: &[f64], cfa: &Cfa| black_level(Some(v.to_vec()), cfa, area);
        for (v, cfa) in [(vec![7.0], &bayer), (vec![7.0; 4], &xtrans), (vec![7.0; 36], &bayer), (vec![7.0; 3], &bayer)] {
            assert_eq!(level(&v, cfa).unwrap(), BlackLevel::uniform(7.0), "{} values", v.len());
        }
        assert_eq!(level(&[1.0, 2.0, 3.0, 4.0], &bayer).unwrap().values, [1.0, 2.0, 3.0, 4.0]);
        let differing = |n: usize| (0..n).map(|i| i as f64).collect::<Vec<_>>();
        for (n, cfa) in [(3, &bayer), (5, &bayer), (36, &bayer), (4, &xtrans), (35, &xtrans), (37, &xtrans)] {
            assert!(matches!(level(&differing(n), cfa), Err(RawError::Unsupported(_))), "{n} values");
        }
        assert!(matches!(level(&[], &bayer), Err(RawError::Unsupported(_))));
        assert!(matches!(black_level(None, &bayer, area), Err(RawError::Unsupported(_))));
        // and through the file, header-only too
        for table in [vec![], vec![1, 2, 3]] {
            let bytes = with_longs(16, 6, 16, pack(&ramp(96), 16), None, &[(0xf00a, table)]);
            assert!(matches!(crate::decode(&bytes), Err(RawError::Unsupported(_))));
            assert!(matches!(crate::probe_info(&bytes), Err(RawError::Unsupported(_))));
        }
    }

    /// Saturated junk outside the cropped area doesn't set the white level.
    #[test]
    fn white_level_is_taken_from_the_active_area() {
        let px: Vec<u16> = (0..64 * 64)
            .map(|i| match (i % 64, i / 64) {
                (x, y) if x < 4 || y < 2 => 16000,
                (_, 10..14) => 12000,
                _ => 3000,
            })
            .collect();
        let r = crate::decode(&raf(64, 64, 14, pack(&px, 16), None, b"")).unwrap();
        assert!((11900.0..=12000.0).contains(&r.white[0]), "{}", r.white[0]);
    }

    /// Only a 36-byte table of 0, 1, 2 is a layout; anything else in its place is an error, not a Bayer mosaic.
    #[test]
    fn a_layout_record_that_is_no_table_is_an_error() {
        let good = raf(16, 6, 16, pack(&ramp(96), 16), None, b"");
        let raw = header(&good).unwrap().raw.unwrap();
        let decode_with = |layout: &[u8]| {
            let bytes = bare_raf(&[(0x0100, &[0, 6, 0, 16]), (XTRANS_LAYOUT, layout)], raw);
            crate::decode(&bytes)
        };
        for layout in [xtrans_record().to_vec(), vec![2; 36]] {
            assert_eq!(decode_with(&layout).unwrap().cfa.unwrap().width, 6);
        }
        let mut three = xtrans_record();
        three[35] = 3;
        for layout in [vec![0; 35], vec![0; 37], vec![], three.to_vec()] {
            assert!(matches!(decode_with(&layout), Err(RawError::Corrupt(_))), "{} bytes", layout.len());
        }
    }

    /// A directory that is missing or lost records may have lost the layout record: no RGGB guess then.
    #[test]
    fn a_damaged_directory_without_a_layout_is_an_error() {
        let declare = |bytes: &[u8], more: u32| {
            let mut bytes = bytes.to_vec();
            let at = be32(&bytes, 92).unwrap();
            let n = be32(&bytes, at).unwrap() as u32 + more;
            bytes[at..at + 4].copy_from_slice(&n.to_be_bytes());
            bytes
        };
        let bayer = raf(16, 6, 16, pack(&ramp(96), 16), None, b"");
        assert_eq!(crate::decode(&declare(&bayer, 0)).unwrap().cfa.unwrap().name(), "RGGB");
        assert!(matches!(crate::decode(&declare(&bayer, 1)), Err(RawError::Corrupt(_))));
        assert!(matches!(crate::probe_info(&declare(&bayer, 1)), Err(RawError::Corrupt(_))));
        for at in [92, 96] {
            let mut lost = bayer.clone();
            lost[at..at + 4].fill(0);
            assert!(matches!(crate::decode(&lost), Err(RawError::Corrupt(_))), "directory field {at}");
        }
        // a layout read before the damage still stands
        let xtrans = raf(16, 6, 16, pack(&ramp(96), 16), Some(xtrans_record()), b"");
        assert_eq!(crate::decode(&declare(&xtrans, 1)).unwrap().cfa, Some(Cfa::xtrans()));
    }

    /// A TIFF raw block that doesn't parse is a damaged current file: its own error, never the SuperCCD decoder's
    /// reading of its bytes, even with the records that decoder looks for.
    #[test]
    fn a_damaged_raw_ifd_is_not_read_as_a_superccd_strip() {
        let records: [(u16, &[u8]); 3] = [(0x0100, &[0, 64, 0, 72]), (0x0121, &[0, 64, 0, 64]), (0x0130, &[1, 2])];
        let strip: Vec<u8> = pack(&[1000; 64 * 72], 16);
        assert_eq!(crate::decode(&bare_raf(&records, &strip)).unwrap().cpp, 3);
        let mut damaged = strip;
        damaged[..8].copy_from_slice(b"II*\0\0\xff\xff\xff");
        for records in [&records[..], &records[..1]] {
            let err = crate::decode(&bare_raf(records, &damaged)).unwrap_err();
            assert!(matches!(err, RawError::Tiff(_)), "{err}");
            assert!(crate::probe_info(&bare_raf(records, &damaged)).is_err());
        }
    }
}
