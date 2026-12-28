//! DCT-based JPEG at 8 or 12 bits: ITU-T T.81 / ISO 10918-1 baseline (SOF0) and extended sequential (SOF1)
//! Huffman processes, as used by Blackmagic's lossy CinemaDNG (12-bit CFA tiles filed under DNG compression 7).
//!
//! - One scan, 1-4 components with 1x1 sampling (CFA tiles are a single component), 8 or 12 bit precision,
//!   8 or 16 bit quantisation tables, restart intervals.
//! - [`decode`] returns the frame as interleaved samples in raster order, the same [`Frame`] shape as
//!   [`crate::ljpeg::decode`], so callers re-tile it the same way.
//! - [`is_dct`] tells which frame type a stream carries, to pick between this and the lossless decoder.
//! - The inverse DCT is a separable float transform; the result is rounded and clamped to the sample range.

use crate::RawError;
use crate::ljpeg::{BitReader, Frame, Huffman};

fn err(s: &str) -> RawError {
    RawError::Corrupt(format!("DCT JPEG: {s}"))
}

/// Zig-zag scan position -> natural (row-major) index within a block.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43,
    36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// The next marker of a JPEG header from `*i`, which is left just past it. Fill bytes, stuffed zeros and the markers
/// without a segment (TEM, RSTn, SOI) are skipped. `None` at the end of the data.
fn next_marker(d: &[u8], i: &mut usize) -> Option<u8> {
    loop {
        while *d.get(*i)? != 0xff {
            *i += 1;
        }
        while *d.get(*i)? == 0xff {
            *i += 1;
        }
        let m = *d.get(*i)?;
        *i += 1;
        if !matches!(m, 0 | 0x01 | 0xd0..=0xd8) {
            return Some(m);
        }
    }
}

/// The payload of the marker segment whose length field is at `*i`, which is left just past the segment.
fn segment<'a>(d: &'a [u8], i: &mut usize) -> Result<&'a [u8], RawError> {
    let len = d.get(*i..*i + 2).map(|s| u16::from_be_bytes([s[0], s[1]]) as usize).ok_or_else(|| err("truncated header"))?;
    let seg = (len >= 2).then(|| d.get(*i + 2..*i + len)).flatten().ok_or_else(|| err("truncated segment"))?;
    *i += len;
    Ok(seg)
}

/// What a sequential DCT frame header says.
struct Sof {
    precision: u8,
    width: usize,
    height: usize,
    /// (component id, quantisation table)
    comps: Vec<(u8, usize)>,
}

/// Parse an SOF0/SOF1 payload: the one place that says which frames the decoder takes.
fn frame_header(seg: &[u8]) -> Result<Sof, RawError> {
    let &[precision, h0, h1, w0, w1, n, ref rest @ ..] = seg else { return Err(err("bad SOF")) };
    if !matches!(precision, 8 | 12) {
        return Err(RawError::Unsupported(format!("{precision}-bit DCT JPEG")));
    }
    let (width, height) = (usize::from(u16::from_be_bytes([w0, w1])), usize::from(u16::from_be_bytes([h0, h1])));
    let n = usize::from(n);
    let specs = rest.get(..3 * n).ok_or_else(|| err("bad frame header"))?;
    if n == 0 || n > 4 || width == 0 || height == 0 {
        return Err(err("bad frame header"));
    }
    let mut comps = Vec::with_capacity(n);
    for c in specs.as_chunks::<3>().0 {
        if c[1] != 0x11 {
            return Err(RawError::Unsupported("subsampled DCT JPEG".into()));
        }
        if c[2] > 3 {
            return Err(err("bad quantisation table number"));
        }
        comps.push((c[0], usize::from(c[2])));
    }
    Ok(Sof { precision, width, height, comps })
}

/// The frame type (SOF marker low nibble) of the first frame header in a JPEG stream, if any.
pub fn sof_kind(d: &[u8]) -> Option<u8> {
    if d.len() < 4 || d[0] != 0xff || d[1] != 0xd8 {
        return None;
    }
    let mut i = 2;
    loop {
        let m = next_marker(d, &mut i)?;
        if m == 0xda || m == 0xd9 {
            return None;
        }
        if (0xc0..=0xcf).contains(&m) && !matches!(m, 0xc4 | 0xc8 | 0xcc) {
            return Some(m - 0xc0);
        }
        segment(d, &mut i).ok()?;
    }
}

/// Whether the stream is DCT-coded (SOF0 baseline or SOF1 extended sequential) rather than lossless.
pub fn is_dct(d: &[u8]) -> bool {
    matches!(sof_kind(d), Some(0 | 1))
}

/// Header-only check that [`decode`] accepts this stream's frame: (width, height, components, precision).
pub fn frame_info(d: &[u8]) -> Result<(usize, usize, usize, u8), RawError> {
    if d.len() < 4 || d[0] != 0xff || d[1] != 0xd8 {
        return Err(err("missing SOI"));
    }
    let mut i = 2;
    while let Some(m) = next_marker(d, &mut i) {
        if matches!(m, 0xd9 | 0xda) {
            break;
        }
        let seg = segment(d, &mut i)?;
        if matches!(m, 0xc0 | 0xc1) {
            let f = frame_header(seg)?;
            return Ok((f.width, f.height, f.comps.len(), f.precision));
        }
    }
    Err(err("no frame header"))
}

struct Comp {
    q: [u16; 64],
    dc: usize,
    ac: usize,
}

/// `t[x][u]` = C(u)/2 * cos((2x+1)u*pi/16): the 1-D inverse DCT basis.
fn basis() -> [[f32; 8]; 8] {
    let mut t = [[0f32; 8]; 8];
    for (x, row) in t.iter_mut().enumerate() {
        for (u, v) in row.iter_mut().enumerate() {
            let c = if u == 0 { std::f64::consts::FRAC_1_SQRT_2 } else { 1.0 };
            *v = (c / 2.0 * ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos()) as f32;
        }
    }
    t
}

fn idct(coef: &[f32; 64], t: &[[f32; 8]; 8]) -> [f32; 64] {
    let mut tmp = [0f32; 64];
    for v in 0..8 {
        for x in 0..8 {
            tmp[v * 8 + x] = (0..8).map(|u| t[x][u] * coef[v * 8 + u]).sum();
        }
    }
    let mut out = [0f32; 64];
    for x in 0..8 {
        for y in 0..8 {
            out[y * 8 + x] = (0..8).map(|v| t[y][v] * tmp[v * 8 + x]).sum();
        }
    }
    out
}

/// T.81 F.12 EXTEND: the signed value of an `s`-bit magnitude.
#[inline]
fn extend(br: &mut BitReader, s: u8) -> i32 {
    if s == 0 {
        return 0;
    }
    let v = br.get(s as u32) as i32;
    if v < (1 << (s - 1)) { v - (1 << s) + 1 } else { v }
}

/// Decode a DCT JPEG (8 or 12 bit) into interleaved samples; `max_samples` bounds the frame size.
pub fn decode(d: &[u8], max_samples: usize) -> Result<Frame, RawError> {
    if d.len() < 4 || d[0] != 0xff || d[1] != 0xd8 {
        return Err(err("missing SOI"));
    }
    let mut quant: [Option<[u16; 64]>; 4] = [None; 4];
    let mut dc_tab: [Option<Huffman>; 4] = [None, None, None, None];
    let mut ac_tab: [Option<Huffman>; 4] = [None, None, None, None];
    let mut frame: Option<Sof> = None;
    let mut restart = 0usize;
    let mut i = 2;
    let scan: Vec<Comp>;
    let data_start;
    loop {
        let Some(m) = next_marker(d, &mut i) else { return Err(err("no scan")) };
        if m == 0xd9 {
            return Err(err("EOI before scan"));
        }
        let seg = segment(d, &mut i)?;
        match m {
            0xc0 | 0xc1 => {
                if frame.is_some() {
                    return Err(err("bad SOF"));
                }
                frame = Some(frame_header(seg)?);
            }
            0xc2 | 0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                return Err(RawError::Unsupported(format!("JPEG process SOF{:X} (not sequential Huffman DCT)", m - 0xc0)));
            }
            0xdb => {
                let mut j = 0;
                while j < seg.len() {
                    let (pq, tq) = (seg[j] >> 4, (seg[j] & 15) as usize);
                    j += 1;
                    let step = if pq == 0 { 1 } else { 2 };
                    let body = seg.get(j..j + 64 * step).ok_or_else(|| err("truncated DQT"))?;
                    let table = quant.get_mut(tq).ok_or_else(|| err("bad quantisation table number"))?.insert([0; 64]);
                    for k in 0..64 {
                        table[ZIGZAG[k]] = if pq == 0 { body[k] as u16 } else { u16::from_be_bytes([body[2 * k], body[2 * k + 1]]) };
                    }
                    j += 64 * step;
                }
            }
            0xc4 => {
                let mut j = 0;
                while j + 17 <= seg.len() {
                    let (class, id) = (seg[j] >> 4, (seg[j] & 15) as usize);
                    let mut counts = [0u8; 16];
                    counts.copy_from_slice(&seg[j + 1..j + 17]);
                    let n: usize = counts.iter().map(|&c| c as usize).sum();
                    let vals = seg.get(j + 17..j + 17 + n).ok_or_else(|| err("truncated DHT"))?;
                    let tables = match class {
                        0 => &mut dc_tab,
                        1 => &mut ac_tab,
                        _ => return Err(err("bad Huffman table class")),
                    };
                    *tables.get_mut(id).ok_or_else(|| err("bad Huffman table number"))? = Some(Huffman::new(&counts, vals)?);
                    j += 17 + n;
                }
            }
            0xdd => {
                restart = seg.get(..2).map(|s| u16::from_be_bytes([s[0], s[1]]) as usize).ok_or_else(|| err("short DRI"))?;
            }
            0xda => {
                let Some(f) = &frame else { return Err(err("SOS before SOF")) };
                let ns = *seg.first().ok_or_else(|| err("short SOS"))? as usize;
                if ns != f.comps.len() || seg.len() < 1 + 2 * ns {
                    return Err(RawError::Unsupported("multi-scan DCT JPEG".into()));
                }
                let mut v = vec![];
                for k in 0..ns {
                    let (cid, tabs) = (seg[1 + 2 * k], seg[2 + 2 * k]);
                    let &(_, tq) = f.comps.iter().find(|c| c.0 == cid).ok_or_else(|| err("scan component not in frame"))?;
                    let q = quant.get(tq).copied().flatten().ok_or_else(|| err("missing quantisation table"))?;
                    let (dc, ac) = (usize::from(tabs >> 4), usize::from(tabs & 15));
                    if dc > 3 || ac > 3 {
                        return Err(err("bad Huffman table number"));
                    }
                    v.push(Comp { q, dc, ac });
                }
                scan = v;
                data_start = i;
                break;
            }
            _ => {}
        }
    }

    let Some(Sof { precision, width, height, .. }) = frame else { return Err(err("SOS before SOF")) };
    let nc = scan.len();
    let samples = width.checked_mul(height).and_then(|v| v.checked_mul(nc)).ok_or(RawError::Limit("JPEG too large"))?;
    if samples > max_samples {
        return Err(RawError::Limit("JPEG too large"));
    }
    let (bw, bh) = (width.div_ceil(8), height.div_ceil(8));
    let maxv = (1i32 << precision) - 1;
    let shift = (1i32 << (precision - 1)) as f32;
    let t = basis();
    let mut out = vec![0u16; samples];
    let mut br = BitReader::new(&d[data_start..]);
    let mut pred = vec![0i32; nc];
    for mcu in 0..bw * bh {
        if restart > 0 && mcu > 0 && mcu % restart == 0 {
            if !br.restart() {
                return Err(err("missing restart marker"));
            }
            pred.fill(0);
        }
        if br.overrun > 64 {
            return Err(err("entropy data ends early"));
        }
        let (bx, by) = (mcu % bw, mcu / bw);
        for (k, c) in scan.iter().enumerate() {
            let dct = dc_tab[c.dc].as_ref().ok_or_else(|| err("missing DC table"))?;
            let act = ac_tab[c.ac].as_ref().ok_or_else(|| err("missing AC table"))?;
            let q = &c.q;
            let mut coef = [0f32; 64];
            let s = dct.decode(&mut br)?;
            if s > 15 {
                return Err(err("bad DC category"));
            }
            coef[0] = dc_coefficient(&mut pred[k], extend(&mut br, s), q[0])?;
            let mut z = 1;
            while z < 64 {
                let rs = act.decode(&mut br)?;
                let (r, s) = ((rs >> 4) as usize, rs & 15);
                if s == 0 {
                    if r == 15 {
                        z += 16;
                        continue;
                    }
                    break;
                }
                z += r;
                if z > 63 {
                    return Err(err("AC run past block end"));
                }
                let n = ZIGZAG[z];
                coef[n] = (extend(&mut br, s) * q[n] as i32) as f32;
                z += 1;
            }
            let px = idct(&coef, &t);
            for y in 0..8 {
                let yy = by * 8 + y;
                if yy >= height {
                    break;
                }
                for x in 0..8 {
                    let xx = bx * 8 + x;
                    if xx >= width {
                        break;
                    }
                    out[(yy * width + xx) * nc + k] = ((px[y * 8 + x] + shift).round() as i32).clamp(0, maxv) as u16;
                }
            }
        }
    }
    Ok(Frame { width, height, components: nc, precision, predictor: 0, point_transform: 0, data: out })
}

/// Accumulate hostile DC differences without integer overflow, then dequantise in floating point.
fn dc_coefficient(predictor: &mut i32, difference: i32, quantiser: u16) -> Result<f32, RawError> {
    *predictor = predictor.checked_add(difference).ok_or_else(|| err("DC predictor overflow"))?;
    Ok(*predictor as f32 * f32::from(quantiser))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    struct BitWriter {
        out: Vec<u8>,
        acc: u32,
        n: u32,
    }
    impl BitWriter {
        fn put(&mut self, v: u32, bits: u32) {
            for b in (0..bits).rev() {
                self.acc = (self.acc << 1) | ((v >> b) & 1);
                self.n += 1;
                if self.n == 8 {
                    self.out.push(self.acc as u8);
                    if self.acc as u8 == 0xff {
                        self.out.push(0);
                    }
                    self.acc = 0;
                    self.n = 0;
                }
            }
        }
        fn flush(&mut self) {
            while self.n != 0 {
                self.put(1, 1);
            }
        }
    }

    fn category(v: i32) -> u32 {
        32 - v.unsigned_abs().leading_zeros()
    }

    fn magnitude_bits(v: i32, s: u32) -> u32 {
        if v < 0 { (v - 1 + (1 << s)) as u32 & ((1 << s) - 1) } else { v as u32 }
    }

    /// A minimal conforming encoder: unit quantiser, 4-bit DC codes (categories 0-15), 8-bit AC codes (255 symbols).
    pub(crate) fn encode(px: &[u16], w: usize, h: usize, precision: u8, sof: u8, restart: usize) -> Vec<u8> {
        let mut o = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
        o.extend(std::iter::repeat_n(1u8, 64));
        o.extend([0xff, 0xc0 + sof, 0, 11, precision, (h >> 8) as u8, h as u8, (w >> 8) as u8, w as u8, 1, 1, 0x11, 0]);
        let mut dc = [0u8; 16];
        dc[3] = 16;
        o.extend([0xff, 0xc4, 0, 2 + 17 + 16, 0x00]);
        o.extend(dc);
        o.extend(0..16u8);
        let mut ac = [0u8; 16];
        ac[7] = 255;
        let l = 2 + 17 + 255;
        o.extend([0xff, 0xc4, (l >> 8) as u8, l as u8, 0x10]);
        o.extend(ac);
        o.extend(0..255u8);
        if restart > 0 {
            o.extend([0xff, 0xdd, 0, 4, (restart >> 8) as u8, restart as u8]);
        }
        o.extend([0xff, 0xda, 0, 8, 1, 1, 0x00, 0, 63, 0]);
        let (bw, bh) = (w.div_ceil(8), h.div_ceil(8));
        let mut bwr = BitWriter { out: vec![], acc: 0, n: 0 };
        let mut pred = 0i32;
        let mut rst = 0u8;
        for mcu in 0..bw * bh {
            if restart > 0 && mcu > 0 && mcu % restart == 0 {
                bwr.flush();
                bwr.out.extend([0xff, 0xd0 + rst]);
                rst = (rst + 1) & 7;
                pred = 0;
            }
            let (bx, by) = (mcu % bw, mcu / bw);
            let mut blk = [0f64; 64];
            for y in 0..8 {
                for x in 0..8 {
                    let (xx, yy) = ((bx * 8 + x).min(w - 1), (by * 8 + y).min(h - 1));
                    blk[y * 8 + x] = px[yy * w + xx] as f64 - (1u32 << (precision - 1)) as f64;
                }
            }
            let mut co = [0i32; 64];
            for v in 0..8 {
                for u in 0..8 {
                    let mut s = 0.0;
                    for y in 0..8 {
                        for x in 0..8 {
                            s += blk[y * 8 + x]
                                * ((2 * x + 1) as f64 * u as f64 * std::f64::consts::PI / 16.0).cos()
                                * ((2 * y + 1) as f64 * v as f64 * std::f64::consts::PI / 16.0).cos();
                        }
                    }
                    let cu = if u == 0 { std::f64::consts::FRAC_1_SQRT_2 } else { 1.0 };
                    let cv = if v == 0 { std::f64::consts::FRAC_1_SQRT_2 } else { 1.0 };
                    co[v * 8 + u] = (s * cu * cv / 4.0).round() as i32;
                }
            }
            let diff = co[0] - pred;
            pred = co[0];
            let s = category(diff);
            bwr.put(s, 4);
            bwr.put(magnitude_bits(diff, s), s);
            let mut run = 0u32;
            let last = (1..64).rev().find(|&z| co[ZIGZAG[z]] != 0).unwrap_or(0);
            for z in 1..=last {
                let v = co[ZIGZAG[z]];
                if v == 0 {
                    run += 1;
                    continue;
                }
                while run > 15 {
                    bwr.put(0xf0, 8);
                    run -= 16;
                }
                let s = category(v);
                bwr.put((run << 4) | s, 8);
                bwr.put(magnitude_bits(v, s), s);
                run = 0;
            }
            if last < 63 {
                bwr.put(0, 8);
            }
        }
        bwr.flush();
        o.extend(bwr.out);
        o.extend([0xff, 0xd9]);
        o
    }

    fn image(w: usize, h: usize, max: u32) -> Vec<u16> {
        (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f64, (i / w) as f64);
                (max as f64 * (0.5 + 0.3 * (x / 9.0).sin() * (y / 7.0).cos() + 0.1 * (x / 40.0))).clamp(0.0, max as f64) as u16
            })
            .collect()
    }

    fn worst(a: &[u16], b: &[u16]) -> i32 {
        a.iter().zip(b).map(|(&a, &b)| (a as i32 - b as i32).abs()).max().unwrap()
    }

    #[test]
    fn twelve_bit_extended_sequential_round_trip() {
        let (w, h) = (37, 21);
        let px = image(w, h, 4095);
        let jpg = encode(&px, w, h, 12, 1, 0);
        assert_eq!(sof_kind(&jpg), Some(1));
        assert!(is_dct(&jpg));
        let f = decode(&jpg, 1 << 20).unwrap();
        assert_eq!((f.width, f.height, f.components, f.precision), (w, h, 1, 12));
        assert!(worst(&f.data, &px) <= 3, "worst error {}", worst(&f.data, &px));
    }

    #[test]
    fn eight_bit_baseline_with_restarts() {
        let (w, h) = (40, 24);
        let px = image(w, h, 255);
        let f = decode(&encode(&px, w, h, 8, 0, 4), 1 << 20).unwrap();
        assert!(worst(&f.data, &px) <= 2, "worst error {}", worst(&f.data, &px));
    }

    #[test]
    fn lossless_stream_is_not_dct() {
        let jpg = crate::ljpeg::encode(&[1, 2, 3, 4], 2, 2, 1, 12, 1, 0);
        assert_eq!(sof_kind(&jpg), Some(3));
        assert!(!is_dct(&jpg));
    }

    #[test]
    fn truncated_stream_does_not_panic() {
        let px = image(32, 32, 4095);
        let jpg = encode(&px, 32, 32, 12, 1, 0);
        let _ = decode(&jpg[..jpg.len() / 2], 1 << 20);
        assert!(decode(&jpg[..40], 1 << 20).is_err());
    }
    #[test]
    fn missing_required_restart_is_corrupt() {
        let px = vec![2048; 16 * 8];
        let mut jpg = encode(&px, 16, 8, 12, 1, 1);
        let restart = jpg.windows(2).position(|b| b == [0xff, 0xd0]).unwrap();
        jpg.truncate(restart);
        jpg.extend([0xff, 0xd9]);
        assert!(matches!(decode(&jpg, 128), Err(RawError::Corrupt(_))));
    }

    #[test]
    fn dc_arithmetic_is_checked_before_dequantising() {
        let mut predictor = 32767;
        let value = dc_coefficient(&mut predictor, 32767, u16::MAX).unwrap();
        assert_eq!(predictor, 65534);
        assert_eq!(value, 65534.0 * 65535.0);
        for (mut predictor, difference) in [(i32::MAX, 1), (i32::MIN, -1)] {
            assert!(matches!(dc_coefficient(&mut predictor, difference, u16::MAX), Err(RawError::Corrupt(_))));
        }
        // large dc coefficients do not overflow dequantisation
        {
            let mut jpg = encode(&[2048; 128], 16, 8, 12, 1, 0);
            let mut dqt = vec![0xff, 0xdb, 0, 131, 0x10];
            dqt.extend(std::iter::repeat_n(0xff, 128));
            jpg.splice(2..71, dqt);
            let entropy = jpg.windows(2).position(|b| b == [0xff, 0xda]).unwrap() + 10;
            jpg.truncate(entropy);
            let mut bits = BitWriter { out: vec![], acc: 0, n: 0 };
            for _ in 0..2 {
                bits.put(15, 4); // category 15
                bits.put(32767, 15);
                bits.put(0, 8); // EOB
            }
            bits.flush();
            jpg.extend(bits.out);
            jpg.extend([0xff, 0xd9]);
            let frame = decode(&jpg, 128).unwrap();
            assert_eq!(frame.data, vec![4095; 128]);
        }
        // accumulated dc prediction overflow is corrupt
        {
            let (w, h) = (65528u16, 72u16);
            let mut jpg = vec![0xff, 0xd8, 0xff, 0xdb, 0, 67, 0];
            jpg.extend([1; 64]);
            jpg.extend([0xff, 0xc1, 0, 11, 12]);
            jpg.extend(h.to_be_bytes());
            jpg.extend(w.to_be_bytes());
            jpg.extend([1, 1, 0x11, 0]);
            // One-bit Huffman codes: DC category 15 and AC end-of-block.
            for (id, symbol) in [(0, 15), (0x10, 0)] {
                jpg.extend([0xff, 0xc4, 0, 20, id, 1]);
                jpg.extend([0; 15]);
                jpg.push(symbol);
            }
            jpg.extend([0xff, 0xda, 0, 8, 1, 1, 0, 0, 63, 0]);
            let mut bits = BitWriter { out: vec![], acc: 0, n: 0 };
            for _ in 0..usize::from(w).div_ceil(8) * usize::from(h).div_ceil(8) {
                bits.put(0, 1);
                bits.put(32767, 15);
                bits.put(0, 1);
            }
            bits.flush();
            jpg.extend(bits.out);
            jpg.extend([0xff, 0xd9]);
            assert!(matches!(decode(&jpg, 10_000_000), Err(RawError::Corrupt(_))));
        }
    }

    /// The header probe ([`frame_info`]) takes exactly the frames [`decode`] takes.
    #[test]
    fn the_header_probe_takes_exactly_the_frames_decode_takes() {
        let good = encode(&[2048; 64], 8, 8, 12, 1, 0);
        // the DQT takes bytes 2..71; then FF C1, length, precision, height, width, n, id, sampling, table
        const SOF: usize = 71;
        assert_eq!(good[SOF..SOF + 2], [0xff, 0xc1]);
        let with = |at: usize, bytes: &[u8]| {
            let mut j = good.clone();
            j[at..at + bytes.len()].copy_from_slice(bytes);
            j
        };
        let inserted = |bytes: &[u8]| {
            let mut j = good.clone();
            j.splice(2..2, bytes.iter().copied());
            j
        };
        let cases = [
            ("as built", good.clone(), true),
            ("a TEM marker among the headers", inserted(&[0xff, 0x01]), true),
            ("a restart marker among the headers", inserted(&[0xff, 0xd0]), true),
            ("height 0", with(SOF + 5, &[0, 0]), false),
            ("width 0", with(SOF + 7, &[0, 0]), false),
            ("no SOI", with(0, &[0, 0]), false),
            ("quantisation table 4", with(SOF + 12, &[4]), false),
        ];
        let wrong: Vec<String> = cases
            .iter()
            .flat_map(|(what, jpg, ok)| {
                let probe = (frame_info(jpg).is_ok() != *ok).then(|| format!("{what}: probe"));
                let full = (decode(jpg, 1 << 16).is_ok() != *ok).then(|| format!("{what}: decode"));
                probe.into_iter().chain(full)
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    /// A table that is named and never defined, or a table number outside 0..=3, is corrupt: it used to decode
    /// with a table of zeros (a mid-grey tile) or with another table.
    #[test]
    fn undefined_and_out_of_range_tables_are_corrupt() {
        let good = encode(&[1000; 64], 8, 8, 12, 1, 0);
        assert!(decode(&good, 1 << 16).is_ok());
        let sos = good.windows(2).position(|b| b == [0xff, 0xda]).unwrap();
        let mut no_dqt = good.clone();
        no_dqt.drain(2..71);
        let mut selectors = good.clone();
        selectors[sos + 6] = 0x44;
        let mut extra_dqt = vec![0xff, 0xdb, 0, 67, 4];
        extra_dqt.extend([1; 64]);
        let mut extra_dht = vec![0xff, 0xc4, 0, 20, 4, 1];
        extra_dht.extend([0; 15]);
        extra_dht.push(0);
        let inserted = |seg: &[u8]| {
            let mut j = good.clone();
            j.splice(2..2, seg.iter().copied());
            j
        };
        let cases = [
            ("no quantisation table", no_dqt),
            ("scan tables 4", selectors),
            ("a quantisation table numbered 4", inserted(&extra_dqt)),
            ("a Huffman table numbered 4", inserted(&extra_dht)),
        ];
        let accepted: Vec<&str> = cases.iter().filter(|(_, j)| !matches!(decode(j, 1 << 16), Err(RawError::Corrupt(_)))).map(|c| c.0).collect();
        assert!(accepted.is_empty(), "{accepted:?}");
    }
}
