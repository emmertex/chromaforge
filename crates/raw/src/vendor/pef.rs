//! Pentax PEF — uncompressed and Pentax Huffman-compressed (compression 65535).
//!
//! Sources: TIFF 6.0 (container), ITU-T T.81 (JPEG) Annex H / F.1.2.1 for the lossless "difference category +
//! additional bits" coding, the ExifTool Pentax tag-name documentation (maker-note `0x0200` BlackPoint, `0x0201`
//! WhitePoint i.e. WB levels, `0x0220` HuffmanTable) and our own black-box analysis of CC0 samples from
//! raw.pixls.us (K10D, K-5 II s, K-3):
//!
//! - The Huffman table is stored in the file (maker note `0x0220`, in the maker note's byte order): a `u16` `d`,
//!   12 further bytes, then `n = d + 12` `u16` codes left-aligned in 12 bits, then `n` code lengths (bytes).
//!   Symbol `i` is the difference category `i` (T.81 Table H.2: the number of additional bits).
//! - The bit stream (MSB-first, no byte stuffing, continuous across rows) codes one difference per pixel; the
//!   additional bits follow T.81 F.1.2.1 (a leading 0 means a negative value).
//! - Prediction: each pixel is predicted from the previous same-colour pixel in its row (two to the left); the
//!   first two pixels of a row are predicted from the first two pixels of the previous row of the same parity
//!   (starting at 0). Found by trying candidate predictors and checking the decoded rows are continuous.
//! - Maker note `0x0038`/`0x0039`: the image area's left/top and width/height (verified against the data).
//!
//! The samples are one Bayer plane of 8 to 16 bits (the files seen are 12 or 14); any other depth or sample count is
//! unsupported.

use super::{EXIF_CFA_PATTERN, active_rows, black_from_columns, byte_words, cfa_2x2, cfa_from_exif, maker_note, white_from_data};

use crate::tiffraw::{Packing, read_image_in};
use crate::{BlackLevel, Cfa, ColorData, Mode, OpcodeLists, RawData, RawError, RawFormat, RawImage, Rect, Result};
use lcc_geom::Orientation;
use lcc_tiff::image::{ImageInfo, chunk_bytes};
use lcc_tiff::{ByteOrder, Ifd, Tiff, makernote, tags as t};
use std::ops::Range;

const CROP_ORIGIN: u16 = 0x0038;
const CROP_SIZE: u16 = 0x0039;
const BLACK_POINT: u16 = 0x0200;
const WB_LEVELS: u16 = 0x0201;
const KELVIN_WB: u16 = 0x0221;
const HUFFMAN: u16 = 0x0220;

/// A canonical-by-table Huffman decoder with a 12-bit lookup.
pub(crate) struct Huffman {
    /// Indexed by the next 12 bits: (symbol, length); length 0 = invalid.
    lut: Vec<(u8, u8)>,
}

impl Huffman {
    /// From `(left-aligned 12-bit code, length)` per symbol.
    pub fn new(codes: &[(u16, u8)]) -> Result<Huffman> {
        let mut lut = vec![(0u8, 0u8); 4096];
        for (sym, &(code, len)) in codes.iter().enumerate() {
            if len == 0 {
                continue;
            }
            if len > 12 || sym > 16 {
                return Err(RawError::Unsupported(format!("PEF Huffman code of length {len}")));
            }
            let first = (code >> (12 - len) << (12 - len)) as usize;
            for e in &mut lut[first..first + (1 << (12 - len))] {
                if e.1 == 0 {
                    *e = (sym as u8, len);
                }
            }
        }
        Ok(Huffman { lut })
    }
}

/// MSB-first bit reader that yields zeros past the end (callers check [`Bits::overrun`]); the one such reader of the
/// vendor decoders that treat a short stream that way.
pub(crate) struct Bits<'a> {
    src: &'a [u8],
    pos: usize,
    acc: u64,
    n: u32,
}

impl<'a> Bits<'a> {
    pub fn new(src: &'a [u8]) -> Self {
        Bits { src, pos: 0, acc: 0, n: 0 }
    }
    #[inline]
    fn fill(&mut self) {
        while self.n <= 56 {
            let b = self.src.get(self.pos).copied().unwrap_or(0);
            self.pos += 1;
            self.acc |= (b as u64) << (56 - self.n);
            self.n += 8;
        }
    }
    #[inline]
    pub fn peek(&mut self, k: u32) -> u32 {
        if self.n < k {
            self.fill();
        }
        (self.acc >> (64 - k)) as u32
    }
    #[inline]
    pub fn skip(&mut self, k: u32) {
        self.acc <<= k;
        self.n -= k;
    }
    #[inline]
    pub fn get(&mut self, k: u32) -> u32 {
        if k == 0 {
            return 0;
        }
        let v = self.peek(k);
        self.skip(k);
        v
    }
    /// Bits handed out so far (may exceed the source length: zeros are read past its end).
    pub fn consumed_bits(&self) -> usize {
        self.pos * 8 - self.n as usize
    }
    /// More bits handed out than the source holds; its lookahead zeros would fabricate samples.
    pub fn overrun(&self) -> bool {
        self.consumed_bits() > self.src.len() * 8
    }
}

/// Decode one difference: Huffman category then T.81 additional bits.
///
/// Category 16 reads 16 additional bits like every other category. ITU-T T.81 Table H.2 (and `ljpeg::diff_value`)
/// instead give category 16 the value 32768 with no additional bits. Which of the two Pentax and Panasonic writers
/// use is not verified: 12- and 14-bit data never needs category 16, so it can only matter to 16-bit files.
#[inline]
pub(crate) fn diff(bits: &mut Bits, h: &Huffman) -> Option<i32> {
    let (sym, len) = h.lut[bits.peek(12) as usize];
    if len == 0 {
        return None;
    }
    bits.skip(len as u32);
    let s = sym as u32;
    if s == 0 {
        return Some(0);
    }
    if s > 16 {
        return None;
    }
    let v = bits.get(s) as i32;
    Some(if v < 1 << (s - 1) { v - (1 << s) + 1 } else { v })
}

pub(crate) fn table(b: &[u8], order: ByteOrder) -> Result<Huffman> {
    let u16_at = |i: usize| order.read_u16(b, i);
    let d = u16_at(0).ok_or_else(|| RawError::Corrupt("PEF Huffman table too short".into()))? as usize;
    let n = d + 12;
    if n > 17 || b.len() < 14 + 3 * n {
        return Err(RawError::Corrupt(format!("PEF Huffman table: {n} symbols in {} bytes", b.len())));
    }
    let codes: Vec<(u16, u8)> = (0..n).map(|i| (u16_at(14 + 2 * i).unwrap_or(0) & 0x0fff, b[14 + 2 * n + i])).collect();
    Huffman::new(&codes)
}

pub(crate) fn decode_huffman(src: &[u8], h: &Huffman, w: usize, hgt: usize, bits_per: u32) -> Result<Vec<u16>> {
    // every sample takes at least one bit: a stream too short for the declared size is refused before its picture
    // is allocated, so a few bytes can't ask for gigabytes (issue #1512)
    let samples = crate::checked_samples(&[w, hgt])?;
    if (src.len() as u64).saturating_mul(8) < samples as u64 {
        return Err(RawError::Corrupt(format!("PEF: {w} x {hgt} samples need more than the {} bytes of data there", src.len())));
    }
    let mut out = vec![0u16; samples];
    let mut bits = Bits::new(src);
    let mut vpred = [[0i32; 2]; 2];
    let max = (1i32 << bits_per.min(16)) - 1;
    for y in 0..hgt {
        let mut hpred = [0i32; 2];
        let row = &mut out[y * w..(y + 1) * w];
        for (x, o) in row.iter_mut().enumerate() {
            let d = diff(&mut bits, h).ok_or_else(|| RawError::Corrupt(format!("PEF: invalid Huffman code at row {y}")))?;
            // a run of large differences in a corrupt stream can drive a predictor past i32 (issue #1515)
            let overflow = || RawError::Corrupt(format!("PEF: predictor out of range at row {y}"));
            let p = if x < 2 {
                let v = vpred[y & 1][x].checked_add(d).ok_or_else(overflow)?;
                vpred[y & 1][x] = v;
                hpred[x] = v;
                v
            } else {
                let v = hpred[x & 1].checked_add(d).ok_or_else(overflow)?;
                hpred[x & 1] = v;
                v
            };
            *o = p.clamp(0, max) as u16;
        }
        if bits.overrun() {
            return Err(RawError::Corrupt(format!("PEF: data ends at row {y} of {hgt}")));
        }
    }
    Ok(out)
}

/// Image area without masked/empty leading/trailing lines, at even offsets. With the maker-note `black`: a line is
/// dark when its mean is ≤ (white−black)/256 (min 16) above black — the `cr2::masked_columns` tolerance (masked
/// lines sit at black + noise; dark real content, a night sky, is well above). Without it: below 5% of the interior.
fn dark_trimmed(d: &[u16], w: usize, h: usize, black: Option<f64>, white: f32) -> Rect {
    if w < 256 || h < 256 {
        return Rect::new(0, 0, w, h);
    }
    let (xstep, ystep) = (w / 256, h / 256);
    let at = |x: usize, y: usize| d.get(y * w + x).map_or(0.0, |&v| f64::from(v));
    let col_mean = |x: usize| (0..h).step_by(ystep).map(|y| at(x, y)).sum::<f64>() / h.div_ceil(ystep) as f64;
    let row_mean = |y: usize| (0..w).step_by(xstep).map(|x| at(x, y)).sum::<f64>() / w.div_ceil(xstep) as f64;
    let interior = (w / 4..w * 3 / 4).step_by(w / 64).map(col_mean).sum::<f64>() / 32.0;
    let (base, tol) = match black {
        Some(b) => (b, ((f64::from(white) - b) / 256.0).max(16.0)),
        None => (0.0, interior * 0.05),
    };
    // a frame no brighter than masked lines (a lens-cap shot) has nothing to tell them from picture
    if interior - base <= tol {
        return Rect::new(0, 0, w, h);
    }
    let range = f64::from(white) - base;
    // lines from one edge that hold no picture: within `tol` of the outermost line's level when that sits a little
    // above black (K-70, K-1: 65 over BlackPoint), and saturated lines when dark ones follow (645Z)
    let run = |mean: &dyn Fn(usize) -> f64| {
        let saturated = (0..64).take_while(|&k| mean(k) - base >= range * 0.98).count();
        let outer = mean(saturated) - base;
        let level = if outer > 0.0 && outer < range * 0.01 { outer } else { 0.0 };
        match (saturated..64).take_while(|&k| mean(k) - base < level + tol).count() {
            0 => 0,
            dark => saturated + dark,
        }
    };
    let edges = |n: usize, mean: &dyn Fn(usize) -> f64| {
        let lo = run(mean).next_multiple_of(2);
        let hi = n - run(&|k| mean(n - 1 - k));
        (lo, (hi - lo) & !1)
    };
    let (left, width) = edges(w, &col_mean);
    let (top, height) = edges(h, &row_mean);
    Rect::new(left, top, width, height)
}

/// Strip holds exactly its MSB-first packed row size (TIFF 6.0 §7). A real PackBits stream is a different (almost
/// always shorter) length, so the exact match identifies plain samples mislabelled as PackBits.
fn is_exactly_packed(info: &ImageInfo, file_len: u64) -> bool {
    let bits = u64::from(info.bits());
    if info.samples_per_pixel != 1 || info.planar != 1 || !(1..=16).contains(&bits) || info.byte_counts.len() != info.offsets.len() {
        return false;
    }
    let chunks = info.chunks(file_len);
    !chunks.is_empty() && chunks.iter().all(|c| c.len == (u64::from(c.width) * bits).div_ceil(8) * u64::from(c.height))
}

/// The optically black columns left of the image area, for files without a BlackPoint: the first run, from the left,
/// of at least two (one of each colour-filter phase: a level needs both) columns that are neither saturated (a mean of at least 98 % of full scale: the 645Z has saturated lines outside
/// its masked ones) nor empty (all zero), stopping two columns before the image area. Only the image area's rows
/// count, so empty lines above and below the picture don't pull the level down. Empty when no column qualifies.
fn black_columns(d: &[u16], w: usize, active: Rect, bits: u32) -> Range<usize> {
    let end = active.x.saturating_sub(2).min(w);
    let saturated = f64::from((1u32 << bits.clamp(1, 16)) - 1) * 0.98 * active.height as f64;
    let usable = |x: &usize| {
        let rows = active.y..active.y.saturating_add(active.height);
        let sum: u64 = rows.filter_map(|y| d.get(y.checked_mul(w)?.checked_add(*x)?)).map(|&v| u64::from(v)).sum();
        sum > 0 && (sum as f64) < saturated
    };
    let mut from = 0;
    while let Some(start) = (from..end).find(usable) {
        let stop = (start..end).find(|x| !usable(x)).unwrap_or(end);
        // a lone column beside a dead one has one phase only, and would give a black level of 0
        if stop.saturating_sub(start) >= 2 {
            return start..stop;
        }
        from = stop;
    }
    end..end
}

/// The colour-filter layout: IFD0's TIFF/EP tags, else the Exif `CFAPattern`, read from the first sample of the stored
/// array, not of the image area: the *ist D (origin 19, 11) and the 645D (80, 59) only fit unshifted. The 12-bit 10 MP
/// bodies and everything from the K-3 on say RGGB; the K-7 / K-5 / 645D generation says BGGR. Files without any of
/// these tags keep BGGR. A file that describes a layout neither source reads is refused: assuming BGGR for it could
/// swap red and blue.
fn cfa_layout(tiff: &Tiff, ifd0: &Ifd) -> Result<Cfa> {
    if let Some(cfa) = cfa_2x2(ifd0).or_else(|| cfa_from_exif(tiff)) {
        return Ok(cfa);
    }
    let described =
        ifd0.contains(t::CFA_REPEAT_PATTERN_DIM) || ifd0.contains(t::CFA_PATTERN_EP) || tiff.exif().is_some_and(|e| e.contains(EXIF_CFA_PATTERN));
    if described {
        return Err(RawError::Unsupported("PEF with a colour-filter layout that is not a 2x2 Bayer pattern".into()));
    }
    Ok(Cfa::bayer_static("BGGR"))
}

/// Kelvin presets of maker note `0x0221` (layout from `exiftool -v3` black-box, checked against file bytes): a
/// `u16`, then entries of (53190 − K, 0, red·8192, blue·8192); daylight (5205 K) first, then 2500 K up. `None`
/// unless they make a curve.
fn kelvin_presets(mn: Option<&makernote::MakerNote>) -> Option<crate::kelvin_presets::KelvinPresets> {
    let mn = mn?;
    let lcc_tiff::Value::Undefined(b) = mn.ifd.value(KELVIN_WB)? else { return None };
    let words: Vec<u16> = byte_words(b, mn.order).collect();
    let points = words
        .get(1..)?
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|e| e[0] != 0 && e[0] < 53190 && e[2] != 0 && e[3] != 0)
        .map(|e| ((53190 - u32::from(e[0])) as f32, [f32::from(e[2]), 8192.0, f32::from(e[3])]));
    crate::kelvin_presets::KelvinPresets::from_unordered(points)
}

pub(crate) fn decode(bytes: &[u8], mode: Mode) -> Result<RawImage> {
    let tiff = Tiff::parse(bytes)?;
    let ifd0 = tiff.ifds.first().ok_or_else(|| RawError::Corrupt("PEF without an image directory".into()))?;
    let info = ifd0.image()?;
    let (w, hgt) = (info.width as usize, info.height as usize);
    let bits = info.bits() as u32;
    crate::checked_nonzero_samples(&[w, hgt])?;
    // checked for every compression: a missing BitsPerSample reads as the TIFF default of 1, which would "decode" as
    // a near-black picture, and several samples a pixel would be read as one Bayer plane
    if !(8..=16).contains(&bits) {
        return Err(RawError::Unsupported(format!("PEF with {bits}-bit samples (BitsPerSample missing or out of range)")));
    }
    if info.samples_per_pixel != 1 {
        return Err(RawError::Unsupported(format!("PEF with {} samples per pixel", info.samples_per_pixel)));
    }
    let cfa = cfa_layout(&tiff, ifd0)?;
    let mn = maker_note(bytes, &tiff);
    let pair = |tag: u16| mn.as_ref().and_then(|m| m.ifd.u64s(tag)).filter(|v| v.len() == 2).map(|v| (v[0] as usize, v[1] as usize));
    let tagged = match (pair(CROP_ORIGIN), pair(CROP_SIZE)) {
        // checked: the tags are file data; `x + cw` on a hostile value would wrap past the bounds
        (Some((x, y)), Some((cw, ch)))
            if cw > 0 && ch > 0 && x.checked_add(cw).is_some_and(|end| end <= w) && y.checked_add(ch).is_some_and(|end| end <= hgt) =>
        {
            Some(Rect::new(x, y, cw, ch))
        }
        _ => None,
    };
    // without crop tags the image area is found from the samples (dark borders)
    let read = if tagged.is_some() { mode } else { Mode::Full };
    let data = match info.compression {
        65535 => {
            let mn = mn.as_ref().ok_or_else(|| RawError::Corrupt("compressed PEF without maker note".into()))?;
            let tb = mn.ifd.bytes(HUFFMAN).ok_or_else(|| RawError::Unsupported("compressed PEF without a Huffman table".into()))?;
            let huff = table(tb, mn.order)?;
            let chunks = info.chunks(bytes.len() as u64);
            let first = chunks.first().ok_or_else(|| RawError::Corrupt("PEF without image data".into()))?;
            let mut c = *first;
            c.len = chunks.iter().fold(0u64, |a, c| a.saturating_add(c.len)).max(first.len);
            let src = chunk_bytes(bytes, &c)
                .or_else(|| bytes.get(first.offset as usize..))
                .ok_or_else(|| RawError::Corrupt("PEF data outside file".into()))?;
            if read == Mode::Full { RawData::U16(decode_huffman(src, &huff, w, hgt, bits)?) } else { RawData::U16(Vec::new()) }
        }
        1 => {
            let strip = info.chunks(bytes.len() as u64).iter().fold(0u64, |a, c| a.saturating_add(c.len));
            let packing = if strip >= (w * hgt * 2) as u64 { Packing::Word16 } else { Packing::Msb };
            read_image_in(read, bytes, &info, tiff.order, packing)?
        }
        // Some bodies tag plain packed samples as PackBits (32773); only exactly-packed strips are read as such.
        32773 if is_exactly_packed(&info, bytes.len() as u64) => {
            let packed = ImageInfo { compression: 1, ..info.clone() };
            read_image_in(read, bytes, &packed, tiff.order, Packing::Msb)?
        }
        c => return Err(RawError::Unsupported(format!("PEF compression {c}"))),
    };
    let RawData::U16(ref samples) = data else { return Err(RawError::Unsupported("float PEF".into())) };

    let black_point = mn.as_ref().and_then(|m| m.ifd.f64s(BLACK_POINT)).filter(|v| v.len() == 4);
    let active = match tagged {
        Some(r) => r,
        // the trim needs a white level before the image area is known: taken from the whole stored array
        None => dark_trimmed(samples, w, hgt, black_point.as_deref().map(|v| v.iter().sum::<f64>() / 4.0), white_from_data(samples, bits)),
    };
    // the level that becomes 1.0 comes from the image area alone: the borders can hold their own saturated lines
    let white = white_from_data(&active_rows(samples, w, active), bits);
    let black = match black_point.as_deref() {
        Some(v @ [_, _, _, _]) => {
            // RGGB-ordered levels → per CFA position at the active area origin
            let a = cfa.shifted(active.x, active.y);
            let values = a.pattern.iter().map(|&c| [v[0], (v[1] + v[2]) / 2.0, v[3]][c as usize] as f32).collect();
            BlackLevel { repeat_rows: 2, repeat_cols: 2, values, ..Default::default() }
        }
        _ if active.x >= 4 => {
            let rows = active.y..active.y.saturating_add(active.height);
            black_from_columns(samples, w, black_columns(samples, w, active, bits), rows, active)
        }
        _ => BlackLevel::uniform(0.0),
    };
    let wb = mn.as_ref().and_then(|m| m.ifd.f64s(WB_LEVELS)).filter(|v| v.len() == 4 && v.iter().all(|x| *x > 0.0)).map(|v| {
        let g = (v[1] + v[2]) / 2.0;
        [(v[0] / g) as f32, 1.0, (v[3] / g) as f32]
    });
    let mut metadata = lcc_meta::from_tiff(&tiff);
    metadata.width = Some(active.width as u32);
    metadata.height = Some(active.height as u32);
    let img = RawImage {
        format: RawFormat::Pef,
        width: w,
        height: hgt,
        cpp: 1,
        data,
        cfa: Some(cfa),
        bits,
        black,
        white: vec![white],
        active_area: active,
        crop: Rect::new(0, 0, active.width, active.height),
        orientation: Orientation::from_exif(ifd0.u16(t::ORIENTATION).unwrap_or(1)),
        color: ColorData { kelvin_presets: kelvin_presets(mn.as_ref()), ..Default::default() },
        wb_multipliers: wb,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata,
        lens_metadata: Default::default(),
    };
    img.validate_for(mode)?;
    Ok(img)
}

#[cfg(test)]
mod tests {
    #[test]
    fn kelvin_presets_from_maker_note_0221() {
        use lcc_tiff::{IfdBuilder, TiffWriter, Value};
        // a u16, then entries of (53190 - K, 0, red * 8192, blue * 8192): daylight first, then 2500 K upward
        let entry = |k: u32, r: f64, b: f64| [(53190 - k) as u16, 0, (r * 8192.0) as u16, (b * 8192.0) as u16];
        let mut words = vec![0u16];
        for e in [entry(5205, 1.83, 1.16), entry(2500, 1.06, 2.32), entry(3330, 1.4, 1.9), entry(4550, 1.7, 1.45), entry(6500, 2.0, 1.05)] {
            words.extend(e);
        }
        let note = |words: &[u16]| {
            let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
            let ifd = IfdBuilder::new().with(KELVIN_WB, Value::Undefined(bytes));
            let file = TiffWriter::new(ByteOrder::Big, false).write(&[ifd]).unwrap();
            let ifd = Tiff::parse(&file).unwrap().ifds.remove(0);
            makernote::MakerNote { kind: makernote::MakerNoteKind::Plain, order: ByteOrder::Big, base: 0, ifd }
        };
        let p = kelvin_presets(Some(&note(&words))).unwrap();
        let (t, _) = p.temp_tint([1.83, 1.0, 1.16]).unwrap();
        assert!((t - 5205.0).abs() < 30.0, "{t}");
        let (t, _) = p.temp_tint([1.4, 1.0, 1.9]).unwrap();
        assert!((t - 3330.0).abs() < 30.0, "{t}");
        // no tag, or too few usable entries: none
        assert!(kelvin_presets(None).is_none());
        assert!(kelvin_presets(Some(&note(&words[..9]))).is_none());
    }
    use super::*;

    /// Prefix code for categories 0..=14, canonically assigned codes.
    fn test_table() -> (Vec<u8>, Vec<(u16, u8)>) {
        let lens: [u8; 15] = [3, 2, 2, 3, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 12];
        let mut order: Vec<usize> = (0..15).collect();
        order.sort_by_key(|&i| (lens[i], i));
        let mut codes = vec![(0u16, 0u8); 15];
        let (mut code, mut prev) = (0u32, lens[order[0]]);
        for (k, &i) in order.iter().enumerate() {
            if k > 0 {
                code = (code + 1) << (lens[i] - prev);
            }
            prev = lens[i];
            codes[i] = ((code << (12 - lens[i])) as u16, lens[i]);
        }
        let mut b = vec![0u8, 3];
        b.extend_from_slice(&[0; 12]);
        for c in &codes {
            b.extend_from_slice(&c.0.to_be_bytes());
        }
        b.extend(codes.iter().map(|c| c.1));
        (b, codes)
    }

    /// Too-short stream refused before allocation (issue #1512).
    #[test]
    fn a_stream_too_short_for_its_size_is_refused_before_allocating() {
        let (tb, _) = test_table();
        let h = table(&tb, ByteOrder::Big).unwrap();
        let t = std::time::Instant::now();
        let r = decode_huffman(&[0x55; 4096], &h, 30_000, 30_000, 12);
        assert!(matches!(r, Err(RawError::Corrupt(ref m)) if m.contains("need more")), "{r:?}");
        assert!(t.elapsed() < std::time::Duration::from_secs(1));
    }

    fn encode(px: &[u16], w: usize, codes: &[(u16, u8)]) -> Vec<u8> {
        let mut bits: Vec<bool> = Vec::new();
        let put = |v: u32, n: u8, bits: &mut Vec<bool>| (0..n).rev().for_each(|i| bits.push(v >> i & 1 == 1));
        let mut vpred = [[0i32; 2]; 2];
        for (y, row) in px.chunks(w).enumerate() {
            let mut hpred = [0i32; 2];
            for (x, &v) in row.iter().enumerate() {
                let pred = if x < 2 { vpred[y & 1][x] } else { hpred[x & 1] };
                let d = v as i32 - pred;
                if x < 2 {
                    vpred[y & 1][x] = v as i32;
                }
                hpred[x & 1] = v as i32;
                let s = if d == 0 { 0 } else { 32 - d.unsigned_abs().leading_zeros() } as u8;
                let (c, l) = codes[s as usize];
                put((c >> (12 - l)) as u32, l, &mut bits);
                if s > 0 {
                    let extra = if d < 0 { (d - 1) as u32 & ((1 << s) - 1) } else { d as u32 };
                    put(extra, s, &mut bits);
                }
            }
        }
        bits.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |a, (i, &b)| a | (b as u8) << (7 - i))).collect()
    }

    #[test]
    fn huffman_round_trip() {
        let (tb, codes) = test_table();
        let h = table(&tb, ByteOrder::Big).unwrap();
        let (w, hgt) = (37usize, 9usize);
        let px: Vec<u16> = (0..w * hgt).map(|i| ((i * 7919) % 16384) as u16).collect();
        let src = encode(&px, w, &codes);
        assert_eq!(decode_huffman(&src, &h, w, hgt, 14).unwrap(), px);
        // truncated data is reported, not a panic
        assert!(decode_huffman(&src[..src.len() / 3], &h, w, hgt, 14).is_err());
        assert!(table(&tb[..20], ByteOrder::Big).is_err());
    }

    /// Padding past the end must not decode as samples: the zero bits are a valid code (category 1) here.
    #[test]
    fn symbols_decoded_from_padding_past_the_end_are_rejected() {
        let (tb, codes) = test_table();
        let h = table(&tb, ByteOrder::Big).unwrap();
        assert!(decode_huffman(&[], &h, 2, 1, 14).is_err());
        // the same image with its real entropy still decodes, including the last byte's padding bits
        let px = [5u16, 9];
        let src = encode(&px, 2, &codes);
        assert_eq!(decode_huffman(&src, &h, 2, 1, 14).unwrap(), px);
        // one byte short of the real entropy is rejected
        assert!(decode_huffman(&src[..src.len() - 1], &h, 2, 1, 14).is_err());
    }

    /// Largest-difference run drove a predictor past i32 (panic/wrap, issue #1515); both predictors error now.
    #[test]
    fn predictor_overflow_is_an_error_not_a_panic() {
        let (tb, codes) = test_table();
        let h = table(&tb, ByteOrder::Big).unwrap();
        let (c, l) = codes[14];
        let d = (1u32 << 14) - 1;
        let stream = |n: usize| {
            let mut bits: Vec<bool> = Vec::with_capacity(n * (l as usize + 14));
            for _ in 0..n {
                (0..l).rev().for_each(|i| bits.push((c >> (12 - l)) >> i & 1 == 1));
                (0..14).rev().for_each(|i| bits.push(d >> i & 1 == 1));
            }
            bits.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |a, (i, &b)| a | (b as u8) << (7 - i))).collect::<Vec<u8>>()
        };
        // differences one predictor needs to pass i32::MAX
        let steps = (i32::MAX as u32 / d) as usize + 2;
        // along a row: every other sample adds to the same predictor
        let w = 2 * steps + 2;
        let err = decode_huffman(&stream(w), &h, w, 1, 14).unwrap_err();
        assert!(matches!(err, RawError::Corrupt(ref m) if m.contains("predictor")), "{err}");
        // down two columns: each row adds to the predictor of its parity
        let rows = 2 * steps + 2;
        let err = decode_huffman(&stream(2 * rows), &h, 2, rows, 14).unwrap_err();
        assert!(matches!(err, RawError::Corrupt(ref m) if m.contains("predictor")), "{err}");
    }

    /// Big-endian one-strip PEF-style TIFF of `w × h` 12-bit samples, given compression, around `payload`.
    fn tiny_pef(w: u16, h: u16, compression: u16, strip_len: u32, payload: &[u8]) -> Vec<u8> {
        let entries: [(u16, u16, u32); 9] = [
            (0x0100, 3, w as u32 * 0x1_0000),           // ImageWidth
            (0x0101, 3, h as u32 * 0x1_0000),           // ImageLength
            (0x0102, 3, 12 * 0x1_0000),                 // BitsPerSample
            (0x0103, 3, compression as u32 * 0x1_0000), // Compression
            (0x0106, 3, 32803 * 0x1_0000),              // Photometric: CFA
            (0x0111, 4, 8 + 2 + 9 * 12 + 4),            // StripOffsets
            (0x0115, 3, 0x1_0000),                      // SamplesPerPixel
            (0x0116, 3, h as u32 * 0x1_0000),           // RowsPerStrip
            (0x0117, 4, strip_len),                     // StripByteCounts
        ];
        let mut f = b"MM\0*\0\0\0\x08".to_vec();
        f.extend_from_slice(&9u16.to_be_bytes());
        for (tag, ty, val) in entries {
            f.extend_from_slice(&tag.to_be_bytes());
            f.extend_from_slice(&ty.to_be_bytes());
            f.extend_from_slice(&1u32.to_be_bytes());
            f.extend_from_slice(&val.to_be_bytes());
        }
        f.extend_from_slice(&0u32.to_be_bytes()); // no next IFD
        f.extend_from_slice(payload);
        f
    }

    /// Rewrite the IFD0 entry `tag` of a big-endian TIFF as a SHORT `value` under the tag `new_tag`.
    fn patch_ifd0(mut f: Vec<u8>, tag: u16, new_tag: u16, value: u16) -> Vec<u8> {
        let ifd = u32::from_be_bytes(f[4..8].try_into().unwrap()) as usize;
        let n = u16::from_be_bytes([f[ifd], f[ifd + 1]]) as usize;
        let at = (0..n).map(|i| ifd + 2 + 12 * i).find(|&at| f[at..at + 2] == tag.to_be_bytes()).expect("the tag");
        f[at..at + 2].copy_from_slice(&new_tag.to_be_bytes());
        f[at + 2..at + 8].copy_from_slice(&[0, 3, 0, 0, 0, 1]);
        f[at + 8..at + 10].copy_from_slice(&value.to_be_bytes());
        f
    }

    /// `w × h` uncompressed 14-bit PEF (16-bit words `px(x, y)`) with an `AOC` maker note of the SHORT entries `note`;
    /// `tags` adds to (IFD0, Exif IFD).
    fn pef_with_note(
        w: usize,
        h: usize,
        note: &[(u16, &[u16])],
        px: impl Fn(usize, usize) -> u16,
        tags: impl Fn(&mut lcc_tiff::IfdBuilder, &mut lcc_tiff::IfdBuilder),
    ) -> Vec<u8> {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
        let strip: Vec<u8> = (0..w * h).flat_map(|i| px(i % w, i / w).to_be_bytes()).collect();
        let build = |note_at: u64| {
            let mut ifd = IfdBuilder::new();
            ifd.set(0x0100, Value::Long(vec![w as u32]));
            ifd.set(0x0101, Value::Long(vec![h as u32]));
            ifd.set(0x0102, Value::Short(vec![14]));
            ifd.set(0x0103, Value::Short(vec![1]));
            ifd.set(0x0106, Value::Short(vec![32803]));
            ifd.set(0x010f, Value::Ascii("PENTAX Corporation".into()));
            ifd.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![strip.clone()] });
            // "AOC\0MM", the entry count, the entries, next-IFD 0, then the values longer than four bytes
            let mut bytes = b"AOC\0MM".to_vec();
            bytes.extend_from_slice(&(note.len() as u16).to_be_bytes());
            let after = note_at + 6 + 2 + 12 * note.len() as u64 + 4;
            let mut long = Vec::new();
            for &(tag, values) in note {
                bytes.extend_from_slice(&tag.to_be_bytes());
                bytes.extend_from_slice(&3u16.to_be_bytes());
                bytes.extend_from_slice(&(values.len() as u32).to_be_bytes());
                let mut v: Vec<u8> = values.iter().flat_map(|v| v.to_be_bytes()).collect();
                if v.len() <= 4 {
                    v.resize(4, 0);
                    bytes.extend_from_slice(&v);
                } else {
                    bytes.extend_from_slice(&((after + long.len() as u64) as u32).to_be_bytes());
                    long.extend(v);
                }
            }
            bytes.extend_from_slice(&0u32.to_be_bytes());
            bytes.extend(long);
            let mut exif = IfdBuilder::new();
            exif.set(0x927c, Value::Undefined(bytes));
            tags(&mut ifd, &mut exif);
            ifd.set_child(0x8769, exif);
            TiffWriter::new(ByteOrder::Big, false).write(&[ifd]).unwrap()
        };
        let at = Tiff::parse(&build(0)).unwrap().exif().unwrap().get(0x927c).unwrap().offset;
        build(at)
    }

    /// An Exif `CFAPattern` for a 2×2 cell of the colours `p`.
    fn exif_cfa(p: [u8; 4]) -> lcc_tiff::Value {
        lcc_tiff::Value::Undefined([&[0, 2, 0, 2][..], &p[..]].concat())
    }

    /// BlackPoint is R, G, G, B; the levels are laid out by the colour at each position of the image area, which
    /// starts at an odd origin here. All four stored values differ.
    #[test]
    fn black_point_levels_follow_the_colours_at_the_image_area_origin() {
        for (origin, want) in [([3u16, 1], [400.0, 210.0, 210.0, 100.0]), ([1, 0], [210.0, 100.0, 400.0, 210.0])] {
            let note: [(u16, &[u16]); 3] = [(CROP_ORIGIN, &origin), (CROP_SIZE, &[4, 6]), (BLACK_POINT, &[100, 200, 220, 400])];
            let cfa = |_: &mut lcc_tiff::IfdBuilder, exif: &mut lcc_tiff::IfdBuilder| {
                exif.set(EXIF_CFA_PATTERN, exif_cfa([0, 1, 1, 2]));
            };
            let file = pef_with_note(8, 8, &note, |_, _| 1000, cfa);
            let img = decode(&file, Mode::Full).unwrap();
            assert_eq!((img.black.repeat_rows, img.black.repeat_cols), (2, 2));
            assert_eq!(img.black.values, want, "origin {origin:?}");
        }
    }

    /// Maker note `0x0201` is R, G, G, B levels; multipliers are over the mean green.
    #[test]
    fn white_balance_levels_give_red_and_blue_over_green() {
        let wb = |levels: &[u16]| {
            let file = pef_with_note(8, 8, &[(WB_LEVELS, levels)], |_, _| 1000, |_, _| {});
            decode(&file, Mode::Full).unwrap().wb_multipliers
        };
        assert_eq!(wb(&[512, 250, 262, 384]), Some([2.0, 1.0, 1.5]));
        for i in 0..4 {
            let mut levels = [256u16; 4];
            levels[i] = 0;
            assert_eq!(wb(&levels), None, "level {i} zero");
        }
        assert_eq!(wb(&[512, 256, 384]), None, "three levels");
    }

    /// Area tags that reach past the stored array are not used; the decode falls back to the samples.
    #[test]
    fn area_tags_past_the_stored_array_are_ignored() {
        let area = |size: [u16; 2]| {
            let note: [(u16, &[u16]); 2] = [(CROP_ORIGIN, &[3, 1]), (CROP_SIZE, &size)];
            let file = pef_with_note(8, 8, &note, |_, _| 1000, |_, _| {});
            decode(&file, Mode::Full).map(|i| i.active_area)
        };
        assert_eq!(area([4, 6]), Ok(Rect::new(3, 1, 4, 6)));
        assert_eq!(area([5, 7]), Ok(Rect::new(3, 1, 5, 7)), "reaching the last column and row");
        for size in [[6, 7], [5, 8], [u16::MAX, u16::MAX], [0, 6], [4, 0]] {
            assert_eq!(area(size), Ok(Rect::new(0, 0, 8, 8)), "{size:?}");
        }
    }

    /// Without a BlackPoint a border line is dark below 5 % of the interior's level (here 4000, so 200).
    #[test]
    fn without_a_black_point_a_border_is_dark_below_five_percent_of_the_interior() {
        let (w, h) = (256usize, 256usize);
        for (border, left) in [(190u16, 8usize), (199, 8), (200, 0), (210, 0), (1000, 0)] {
            let d: Vec<u16> = (0..w * h).map(|i| if i % w < 8 { border } else { 4000 }).collect();
            assert_eq!(dark_trimmed(&d, w, h, None, 16383.0), Rect::new(left, 0, w - left, h), "border {border}");
        }
    }

    /// The white level comes from the image area: a picture that clips below the saturated border lines maps its own
    /// clip level to 1.0.
    #[test]
    fn saturated_border_columns_do_not_set_the_white_level() {
        let (w, h) = (400, 288);
        let file = pef_with_black_point(w, h, 64, |x, y| {
            if x >= w - 12 {
                16316
            } else if x >= w - 58 {
                64
            } else if x < 100 && y < 100 {
                15000
            } else {
                2064 + ((x * 7 + y * 13) % 64) as u16
            }
        });
        let img = decode(&file, Mode::Full).unwrap();
        assert_eq!(img.active_area, Rect::new(0, 0, w - 58, h));
        assert_eq!(img.white, vec![(15000 - 15000 / 256) as f32]);
    }

    /// Without a BlackPoint the black level comes from the masked columns over the image rows only: not the empty
    /// lines above and below, the saturated or empty columns outside them, or the two columns next to the picture.
    #[test]
    fn black_from_the_masked_columns_skips_empty_and_saturated_lines() {
        let black = |left: u16, origin: u16, outer: u16| {
            let note: [(u16, &[u16]); 2] = [(CROP_ORIGIN, &[origin, 16]), (CROP_SIZE, &[40, 32])];
            let file = pef_with_note(
                64,
                64,
                &note,
                |x, y| {
                    if !(16..48).contains(&y) {
                        0
                    } else if x < 4 {
                        outer
                    } else if x < 6 {
                        0
                    } else if x + 2 < usize::from(origin) {
                        left
                    } else {
                        9000
                    }
                },
                |_, _| {},
            );
            decode(&file, Mode::Full).unwrap().black
        };
        assert_eq!(black(256, 24, 16316).values, vec![256.0; 4]);
        // saturated is 98 % of full scale, 16055.34 of 16383: one below is still read, from the leftmost column
        assert_eq!(black(256, 24, 16056).values, vec![256.0; 4]);
        assert_eq!(black(256, 24, 16055).values, vec![16055.0; 4]);
        // nothing left of the picture but saturated and empty columns
        assert_eq!(black(256, 8, 16316), BlackLevel::uniform(0.0));
        // no room for masked columns at all
        assert_eq!(black(256, 3, 256), BlackLevel::uniform(0.0));
    }

    /// A level needs both column phases, so a lone usable column beside a dead one is passed over for the next run of
    /// two or more; a run of exactly two is taken.
    #[test]
    fn a_lone_masked_column_beside_a_dead_one_is_passed_over() {
        let black = |column: fn(usize) -> u16| {
            let note: [(u16, &[u16]); 2] = [(CROP_ORIGIN, &[24, 16]), (CROP_SIZE, &[40, 32])];
            let file = pef_with_note(
                64,
                64,
                &note,
                |x, y| {
                    if !(16..48).contains(&y) {
                        0
                    } else if x < 22 {
                        column(x)
                    } else {
                        9000
                    }
                },
                |_, _| {},
            );
            decode(&file, Mode::Full).unwrap().black
        };
        assert_eq!(black(|x| if x == 1 { 0 } else { 256 }).values, vec![256.0; 4]);
        assert_eq!(
            black(|x| if x < 2 {
                256
            } else if x == 2 {
                0
            } else {
                300
            })
            .values,
            vec![256.0; 4]
        );
        // one usable column in all
        assert_eq!(black(|x| if x == 0 { 256 } else { 0 }), BlackLevel::uniform(0.0));
    }

    /// Only one Bayer plane of 8 to 16 bits is decoded, whatever the compression.
    #[test]
    fn other_depths_and_sample_counts_are_unsupported() {
        let unsupported = |f: &[u8], what: &str| {
            for mode in [Mode::Header, Mode::Full] {
                assert!(matches!(&decode(f, mode), Err(RawError::Unsupported(m)) if m.contains(what)), "{what} {mode:?}: {:?}", decode(f, mode));
            }
        };
        for compression in [1u16, 32773, 65535] {
            let good = pef_with_pattern(compression, [0, 1, 1, 2]);
            // no BitsPerSample at all, then values outside the range
            unsupported(&patch_ifd0(good.clone(), 0x0102, 0xfffe, 12), "1-bit");
            for bits in [0u16, 7, 17] {
                unsupported(&patch_ifd0(good.clone(), 0x0102, 0x0102, bits), "-bit");
            }
        }
        let plain = pef_with_pattern(1, [0, 1, 1, 2]);
        for bits in [8u16, 16] {
            assert!(decode(&patch_ifd0(plain.clone(), 0x0102, 0x0102, bits), Mode::Header).is_ok(), "{bits}");
        }
        let three = patch_ifd0(tiny_pef(4, 2, 1, 16, &[0; 16]), 0x0115, 0x0115, 3);
        unsupported(&three, "3 samples per pixel");
    }

    /// The shared sample cap (a zero dimension is refused earlier, by the TIFF reader).
    #[test]
    fn a_picture_over_the_sample_cap_is_refused() {
        assert_eq!(decode(&tiny_pef(40_000, 40_000, 1, 16, &[0; 16]), Mode::Header).unwrap_err(), RawError::Limit("image too large"));
        assert!(decode(&tiny_pef(0, 2, 1, 16, &[0; 16]), Mode::Header).is_err());
    }

    #[test]
    fn a_colour_filter_description_that_is_not_understood_is_refused() {
        use lcc_tiff::{IfdBuilder, Value};
        let cfa = |tags: &dyn Fn(&mut IfdBuilder, &mut IfdBuilder)| {
            decode(&pef_with_note(8, 8, &[], |_, _| 1000, tags), Mode::Full).map(|i| i.cfa.unwrap().name())
        };
        let ep = |ifd: &mut IfdBuilder, dim: &[u16], p: &[u8]| {
            ifd.set(t::CFA_REPEAT_PATTERN_DIM, Value::Short(dim.to_vec()));
            ifd.set(t::CFA_PATTERN_EP, Value::Byte(p.to_vec()));
        };
        let refused = |r: Result<String>| matches!(r, Err(RawError::Unsupported(ref m)) if m.contains("colour-filter"));
        // none of the tags: the assumed layout
        assert_eq!(cfa(&|_, _| {}).unwrap(), "BGGR");
        // IFD0's tags come first, and a readable Exif pattern serves when they are malformed
        assert_eq!(cfa(&|i, e| (ep(i, &[2, 2], &[1, 0, 2, 1]), e.set(EXIF_CFA_PATTERN, exif_cfa([0, 1, 1, 2]))).0).unwrap(), "GRBG");
        assert_eq!(cfa(&|i, e| (ep(i, &[2, 2], &[0, 1, 1, 3]), e.set(EXIF_CFA_PATTERN, exif_cfa([0, 1, 1, 2]))).0).unwrap(), "RGGB");
        // present, and neither source gives a Bayer cell
        let exif = |v: Value| {
            cfa(&move |_, e| {
                e.set(EXIF_CFA_PATTERN, v.clone());
            })
        };
        assert!(refused(exif(exif_cfa([0, 1, 2, 1]))));
        assert!(refused(exif(Value::Undefined(vec![0, 2, 0, 2, 0, 1]))));
        assert!(refused(cfa(&|i, _| ep(i, &[2, 2], &[0, 1, 1, 3]))));
        assert!(refused(cfa(&|i, _| ep(i, &[6, 6], &[0, 1, 1, 2]))));
        let lone = |tag: u16, v: Value| {
            cfa(&move |i, _| {
                i.set(tag, v.clone());
            })
        };
        assert!(refused(lone(t::CFA_PATTERN_EP, Value::Byte(vec![0, 1, 1, 2]))));
        assert!(refused(lone(t::CFA_REPEAT_PATTERN_DIM, Value::Short(vec![2, 2]))));
    }

    /// Pins the current handling of category 16 (see [`diff`]): 16 additional bits are read.
    #[test]
    fn category_16_reads_sixteen_additional_bits() {
        let mut codes = [(0u16, 0u8); 17];
        codes[16] = (0, 1); // the code "0"
        let h = Huffman::new(&codes).unwrap();
        for (stream, want) in [([0x7fu8, 0xff, 0x80], 65535), ([0x00, 0x00, 0x00], -65535)] {
            let mut bits = Bits::new(&stream);
            assert_eq!(diff(&mut bits, &h), Some(want));
            assert_eq!(bits.consumed_bits(), 17);
        }
    }

    /// What the Pentax and ARW1 decoders rely on: using every bit of the source is not an overrun, one more is,
    /// however far the reader has looked ahead.
    #[test]
    fn overrun_starts_one_bit_past_the_source() {
        for len in [1usize, 2, 7, 8, 9] {
            let src = vec![0xffu8; len];
            let mut bits = Bits::new(&src);
            for _ in 0..len * 8 {
                assert_eq!(bits.get(1), 1);
                bits.peek(15);
                assert!(!bits.overrun(), "{len} bytes, {} bits read", bits.consumed_bits());
            }
            assert_eq!(bits.get(1), 0, "zeros past the end");
            assert!(bits.overrun(), "{len} bytes");
        }
    }

    /// Two rows of four 12-bit samples packed MSB-first: 0x123 456 789 abc / def 012 345 678.
    const PACKED: [u8; 12] = [0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 0x12, 0x34, 0x56, 0x78];

    #[test]
    fn packed_samples_under_the_packbits_tag_are_read_when_the_strip_has_exactly_the_packed_size() {
        let file = tiny_pef(4, 2, 32773, 12, &PACKED);
        let img = decode(&file, Mode::Full).unwrap();
        let RawData::U16(v) = &img.data else { panic!("integer samples") };
        assert_eq!(v, &[0x123, 0x456, 0x789, 0xabc, 0xdef, 0x012, 0x345, 0x678]);
        assert_eq!((img.width, img.height, img.bits), (4, 2, 12));
        // the same bytes tagged as plain uncompressed give the same samples
        let plain = decode(&tiny_pef(4, 2, 1, 12, &PACKED), Mode::Full).unwrap();
        assert_eq!(plain.data, img.data);
        // header-only mode accepts it too
        assert!(decode(&file, Mode::Header).is_ok());
    }

    #[test]
    fn a_packbits_tagged_strip_of_any_other_size_stays_unsupported() {
        for len in [11u32, 13, 6, 24] {
            let mut payload = PACKED.to_vec();
            payload.resize(24, 0x55);
            let file = tiny_pef(4, 2, 32773, len, &payload);
            let err = decode(&file, Mode::Full).unwrap_err();
            assert!(matches!(&err, RawError::Unsupported(m) if m.contains("32773")), "strip of {len} bytes: {err:?}");
        }
    }

    /// 16×8 12-bit PEF-style file, 12×6 image area at odd origin (3,1), Exif `CFAPattern` `pattern`, AOC maker
    /// note with area tags (+ Huffman table for 65535). Samples: 16-bit words (1), packed 12-bit (32773), Huffman.
    fn pef_with_pattern(compression: u16, pattern: [u8; 4]) -> Vec<u8> {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
        let (w, h) = (16usize, 8usize);
        let px: Vec<u16> = (0..w * h).map(|i| ((i * 37) % 900 + 100) as u16).collect();
        let (tb, codes) = test_table();
        let strip: Vec<u8> = match compression {
            1 => px.iter().flat_map(|v| v.to_be_bytes()).collect(),
            32773 => px.chunks(2).flat_map(|p| [(p[0] >> 4) as u8, ((p[0] & 15) << 4 | p[1] >> 8) as u8, p[1] as u8]).collect(),
            _ => encode(&px, w, &codes),
        };
        let build = |table_at: u32| {
            let mut ifd = IfdBuilder::new();
            ifd.set(0x0100, Value::Long(vec![w as u32]));
            ifd.set(0x0101, Value::Long(vec![h as u32]));
            ifd.set(0x0102, Value::Short(vec![12]));
            ifd.set(0x0103, Value::Short(vec![compression]));
            ifd.set(0x0106, Value::Short(vec![32803]));
            ifd.set(0x010f, Value::Ascii("PENTAX Corporation".into()));
            ifd.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![strip.clone()] });
            // AOC + "MM", then the IFD (area origin, area size and, for Huffman data, the table), next-IFD 0, the table
            let mut note = b"AOC MM".to_vec();
            let mut entries = vec![(0x0038u16, 3u16, 2u32, [0u8, 3, 0, 1]), (0x0039, 3, 2, [0, 12, 0, 6])];
            if compression == 65535 {
                entries.push((0x0220, 7, tb.len() as u32, table_at.to_be_bytes()));
            }
            note.extend_from_slice(&(entries.len() as u16).to_be_bytes());
            for (tag, ty, cnt, val) in entries {
                note.extend_from_slice(&tag.to_be_bytes());
                note.extend_from_slice(&ty.to_be_bytes());
                note.extend_from_slice(&cnt.to_be_bytes());
                note.extend_from_slice(&val);
            }
            note.extend_from_slice(&0u32.to_be_bytes());
            if compression == 65535 {
                note.extend_from_slice(&tb);
            }
            let mut exif = IfdBuilder::new();
            exif.set(0xa302, Value::Undefined([&[0, 2, 0, 2][..], &pattern[..]].concat()));
            exif.set(0x927c, Value::Undefined(note));
            ifd.set_child(0x8769, exif);
            TiffWriter::new(ByteOrder::Big, false).write(&[ifd]).unwrap()
        };
        let first = build(0);
        if compression != 65535 {
            return first;
        }
        let at = Tiff::parse(&first).unwrap().exif().unwrap().get(0x927c).unwrap().offset;
        build((at + 6 + 2 + 3 * 12 + 4) as u32)
    }

    #[test]
    fn the_pattern_is_the_exif_cfapattern_from_the_array_origin_for_every_compression() {
        for compression in [1u16, 32773, 65535] {
            for (p, name) in [([0u8, 1, 1, 2], "RGGB"), ([2, 1, 1, 0], "BGGR"), ([1, 0, 2, 1], "GRBG"), ([1, 2, 0, 1], "GBRG")] {
                let img = decode(&pef_with_pattern(compression, p), Mode::Full).unwrap();
                assert_eq!(img.active_area, Rect::new(3, 1, 12, 6), "compression {compression}");
                assert_eq!(img.cfa, Some(Cfa::bayer_static(name)), "compression {compression}, Exif {name}");
            }
        }
        // no tag: the assumed layout stays
        let img = decode(&tiny_pef(4, 2, 1, 16, &[0; 16]), Mode::Full).unwrap();
        assert_eq!(img.cfa, Some(Cfa::bayer_static("BGGR")));
    }

    /// `w × h` 14-bit PEF, 16-bit words, no area tags; maker note holds only BlackPoint `black`; `px(x, y)` samples.
    fn pef_with_black_point(w: usize, h: usize, black: u16, px: impl Fn(usize, usize) -> u16) -> Vec<u8> {
        use lcc_tiff::{IfdBuilder, ImageData, TiffWriter, Value};
        let strip: Vec<u8> = (0..w * h).flat_map(|i| px(i % w, i / w).to_be_bytes()).collect();
        let build = |levels_at: u32| {
            let mut ifd = IfdBuilder::new();
            ifd.set(0x0100, Value::Long(vec![w as u32]));
            ifd.set(0x0101, Value::Long(vec![h as u32]));
            ifd.set(0x0102, Value::Short(vec![14]));
            ifd.set(0x0103, Value::Short(vec![1]));
            ifd.set(0x0106, Value::Short(vec![32803]));
            ifd.set(0x010f, Value::Ascii("PENTAX Corporation".into()));
            ifd.set_image(ImageData::Strips { rows_per_strip: h as u32, strips: vec![strip.clone()] });
            // AOC\0 + "MM", one entry (BlackPoint, four shorts stored after the IFD), next-IFD 0, the four levels
            let mut note = b"AOC\0MM\0\x01".to_vec();
            note.extend_from_slice(&[0x02, 0x00, 0, 3, 0, 0, 0, 4]);
            note.extend_from_slice(&levels_at.to_be_bytes());
            note.extend_from_slice(&0u32.to_be_bytes());
            (0..4).for_each(|_| note.extend_from_slice(&black.to_be_bytes()));
            let mut exif = IfdBuilder::new();
            exif.set(0x927c, Value::Undefined(note));
            ifd.set_child(0x8769, exif);
            TiffWriter::new(ByteOrder::Big, false).write(&[ifd]).unwrap()
        };
        let at = Tiff::parse(&build(0)).unwrap().exif().unwrap().get(0x927c).unwrap().offset;
        build((at + 6 + 2 + 12 + 4) as u32)
    }

    /// K-3 III / KP / KF layout (issue #1271): masked lines at black, empty band at zero, dim interior.
    #[test]
    fn masked_rows_and_columns_at_the_black_level_are_trimmed_without_crop_tags() {
        let (w, h) = (512, 384);
        let file = pef_with_black_point(w, h, 256, |x, y| {
            if x >= w - 8 {
                0
            } else if y >= h - 14 {
                15
            } else if x < 24 || x >= w - 16 || y < 28 {
                256
            } else {
                1256 + ((x * 7 + y * 13) % 64) as u16
            }
        });
        let img = decode(&file, Mode::Full).unwrap();
        assert_eq!(img.black.values, vec![256.0; 4]);
        assert_eq!(img.active_area, Rect::new(24, 28, w - 40, h - 42));
    }

    /// Night frame: 20 lines of real content 100 DN above black inside the mask stay in the picture.
    #[test]
    fn dark_real_content_next_to_the_masked_border_is_kept() {
        let (w, h) = (512, 384);
        let file = pef_with_black_point(w, h, 256, |x, y| {
            if x >= w - 8 {
                0
            } else if y >= h - 14 {
                15
            } else if x < 24 || x >= w - 16 || y < 28 {
                256 + ((x + y) % 3) as u16
            } else if x < 44 || x >= w - 36 || y < 48 || y >= h - 34 {
                356 + ((x * 7 + y * 13) % 16) as u16
            } else {
                3256 + ((x * 7 + y * 13) % 64) as u16
            }
        });
        let img = decode(&file, Mode::Full).unwrap();
        assert_eq!(img.active_area, Rect::new(24, 28, w - 40, h - 42));
    }

    /// K-70/K-1 layout: masked lines 65 DN over BlackPoint 64 (just above tolerance), empty bottom rows.
    #[test]
    fn masked_lines_a_little_above_the_black_level_are_trimmed() {
        let (w, h) = (320, 288);
        let file = pef_with_black_point(w, h, 64, |x, y| {
            if y >= h - 12 {
                0
            } else if x < 56 || y < 28 {
                128 + ((x + y) % 3) as u16
            } else {
                2064 + ((x * 7 + y * 13) % 64) as u16
            }
        });
        assert_eq!(decode(&file, Mode::Full).unwrap().active_area, Rect::new(56, 28, 264, 248));
    }

    /// The 645Z layout: 12 saturated columns outside 46 masked ones on the right; they hold no picture either.
    #[test]
    fn saturated_lines_outside_masked_ones_are_trimmed() {
        let (w, h) = (400, 288);
        let file = pef_with_black_point(w, h, 64, |x, y| {
            if x >= w - 12 {
                16316
            } else if x >= w - 58 {
                64 + ((x + y) % 3) as u16
            } else {
                2064 + ((x * 7 + y * 13) % 64) as u16
            }
        });
        assert_eq!(decode(&file, Mode::Full).unwrap().active_area, Rect::new(0, 0, w - 58, h));
    }

    /// Blown-out edge with picture behind it: nothing trimmed.
    #[test]
    fn a_saturated_edge_followed_by_picture_stays() {
        let (w, h) = (400, 288);
        let file = pef_with_black_point(w, h, 64, |x, y| if x >= w - 12 { 16316 } else { 2064 + ((x * 7 + y * 13) % 64) as u16 });
        assert_eq!(decode(&file, Mode::Full).unwrap().active_area, Rect::new(0, 0, w, h));
    }

    /// Lens-cap shot (all at black): keeps its whole area.
    #[test]
    fn a_frame_at_the_black_level_keeps_its_whole_area() {
        let (w, h) = (320, 288);
        let file = pef_with_black_point(w, h, 64, |x, y| 64 + ((x * 7 + y * 13) % 5) as u16);
        assert_eq!(decode(&file, Mode::Full).unwrap().active_area, Rect::new(0, 0, w, h));
    }

    /// Strip counts summing past `u64::MAX` (LONG8 `[u64::MAX, 1]`): error or picture, never overflow.
    #[test]
    fn strip_byte_counts_past_u64_max_do_not_overflow() {
        for compression in [65535u16, 1] {
            let file = crate::vendor::tests::huge_strip_counts(pef_with_pattern(compression, [0, 1, 1, 2]));
            for mode in [Mode::Header, Mode::Full] {
                let _ = decode(&file, mode);
            }
        }
    }
}
