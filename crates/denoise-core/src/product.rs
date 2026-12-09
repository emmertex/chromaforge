//! The denoised picture as cached data, and the blend the Amount slider controls.
//!
//! A product is camera RGB at the sensor's resolution (what the model gave, before the raw's own opcodes and
//! crop), kept as half floats in strips of rows, each strip byte-shuffled and deflated with its own checksum.
//! It is derived data: any problem reading it (missing, truncated, corrupt, made for another photo or model) is
//! just a cache miss, never a panic, and the picture can be made again. Two questions about a file cost different
//! amounts: [`is_current`] reads only its start and length (cheap enough to ask of every photo in a library), while
//! [`verify`] reads every strip and checks its checksum (what to ask before a product is trusted or when one that
//! looks current turns out unreadable). Reading never repairs or removes a file; the caller decides.
//!
//! File: `LCDN`, version, three reserved zero bytes, header length, header JSON (`width`, `height`, `strip`, `key`),
//! then for each strip its compressed length and CRC-32, then the strips' bytes. `key` says what the product was made
//! from (the photo's content, the model, this code's version, the settings it depends on); a file with another key is
//! stale. A file with anything the reader does not know (another version, a reserved byte set, another header key) is
//! refused rather than read as if the extra were absent.

use std::io::{Read, Seek, Write};
use std::path::Path;

use lcc_raster::Rgb32f;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

const MAGIC: &[u8; 4] = b"LCDN";
const VERSION: u8 = 1;
/// Largest header JSON, on write and on read alike.
const MAX_HEADER: usize = 4096;
const MAX_SIDE: usize = 1 << 17;
/// Most pixels a product may have (the denoiser's own limit, [`crate::run::MAX_PIXELS`]).
const MAX_PIXELS: usize = crate::run::MAX_PIXELS;
/// Rows per strip: about a megapixel of three planes at 24 MP widths.
const STRIP_ROWS: usize = 128;
/// Bumped when the meaning of a product changes (included in keys by the caller).
pub const ALGORITHM: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum ProductError {
    #[error("the denoised picture could not be read or written: {0}")]
    Io(String),
    #[error("not a usable denoised picture: {0}")]
    Format(String),
    /// A product made from something else (another photo state, model or version).
    #[error("the denoised picture is out of date")]
    Stale,
}

impl From<std::io::Error> for ProductError {
    fn from(e: std::io::Error) -> Self {
        ProductError::Io(e.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub width: usize,
    pub height: usize,
    pub strip: usize,
    pub key: String,
}

fn allocate<T: Copy>(n: usize, value: T) -> Result<Vec<T>, ProductError> {
    lcc_raster::try_vec(n, value, n, 1).map_err(|_| ProductError::Format("not enough memory for the denoised picture".into()))
}

/// `f32` as IEEE half-float bits, rounded to nearest even. The policy for what a half cannot hold: beyond its range
/// (above 65504 in size) it saturates to ±65504, and NaN becomes 0, so every number written is a finite half.
pub fn to_f16(v: f32) -> u16 {
    if v.is_nan() {
        return 0;
    }
    let h = half::f16::from_f32(v);
    if h.is_infinite() { if v > 0.0 { 0x7bff } else { 0xfbff } } else { h.to_bits() }
}

/// Half-float bits as `f32`. The bit patterns of infinity and NaN (exponent 31) read as ±65504, never as non-finite
/// numbers: a product is a file, and a damaged one must not put NaN into a render. [`to_f16`] never writes them; a
/// reader that has to tell them apart (the remote protocol, whose peer is another computer) asks [`f16_is_finite`].
pub fn from_f16(h: u16) -> f32 {
    if f16_is_finite(h) {
        half::f16::from_bits(h).to_f32()
    } else if h & 0x8000 != 0 {
        -65504.0
    } else {
        65504.0
    }
}

/// Whether the half-float bits `h` hold a finite number (anything but infinity and the NaNs).
pub fn f16_is_finite(h: u16) -> bool {
    (h >> 10) & 0x1f != 0x1f
}

fn crc(bytes: &[u8]) -> u32 {
    crc32fast::hash(bytes)
}

/// One strip as bytes: for each plane (R, G, B) the low bytes of its half floats, then the high bytes.
fn encode_strip(img: &Rgb32f, y0: usize, y1: usize) -> Result<Vec<u8>, ProductError> {
    let n = (y1 - y0) * img.width;
    let mut raw = allocate(6 * n, 0u8)?;
    let rows = img.data.get(y0 * img.width..y1 * img.width).unwrap_or(&[]);
    for (i, px) in rows.iter().enumerate() {
        for (c, &v) in px.iter().enumerate() {
            let h = to_f16(v);
            if let Some(lo) = raw.get_mut(2 * c * n + i) {
                *lo = h as u8;
            }
            if let Some(hi) = raw.get_mut((2 * c + 1) * n + i) {
                *hi = (h >> 8) as u8;
            }
        }
    }
    Ok(miniz_oxide::deflate::compress_to_vec(&raw, 3))
}

/// Write `img` to `path` (through a temporary file next to it, synced and then renamed, so a reader never sees half a
/// product and a crash does not leave one with unwritten contents).
pub fn write(path: &Path, img: &Rgb32f, key: &str) -> Result<(), ProductError> {
    let pixels = img.width.checked_mul(img.height);
    if img.width == 0 || img.height == 0 {
        return Err(ProductError::Format("the picture is empty".into()));
    }
    if img.width > MAX_SIDE || img.height > MAX_SIDE || pixels.is_none_or(|n| n > MAX_PIXELS) {
        return Err(ProductError::Format("the picture is larger than a denoised picture can be".into()));
    }
    if pixels != Some(img.data.len()) {
        return Err(ProductError::Format("the picture does not hold width × height pixels".into()));
    }
    let header = serde_json::to_vec(&Header { width: img.width, height: img.height, strip: STRIP_ROWS, key: key.to_string() })
        .map_err(|e| ProductError::Format(e.to_string()))?;
    // a header the reader would refuse makes a file that is never usable, and is made again every time
    if header.len() > MAX_HEADER {
        return Err(ProductError::Format(format!("the key is too long: the header may be at most {MAX_HEADER} bytes")));
    }
    let strips: Vec<(usize, usize)> = (0..img.height).step_by(STRIP_ROWS).map(|y| (y, (y + STRIP_ROWS).min(img.height))).collect();
    let packed: Vec<Vec<u8>> = strips.par_iter().map(|&(a, b)| encode_strip(img, a, b)).collect::<Result<_, _>>()?;
    let lengths: Vec<u32> =
        packed.iter().map(|p| u32::try_from(p.len()).map_err(|_| ProductError::Format("a strip is too large".into()))).collect::<Result<_, _>>()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::staging::write_through_temp(path, |f| {
        f.write_all(MAGIC)?;
        f.write_all(&[VERSION, 0, 0, 0])?;
        f.write_all(&(header.len() as u32).to_le_bytes())?;
        f.write_all(&header)?;
        for (p, len) in packed.iter().zip(&lengths) {
            f.write_all(&len.to_le_bytes())?;
            f.write_all(&crc(p).to_le_bytes())?;
        }
        for p in &packed {
            f.write_all(p)?;
        }
        Ok(())
    })
}

/// The parsed start of a product file: header, each strip's (compressed length, CRC-32), and the file length the
/// start says the whole file has.
struct Start {
    header: Header,
    table: Vec<(usize, u32)>,
    expected_len: u64,
}

fn read_start(r: &mut impl Read) -> Result<Start, ProductError> {
    let mut fixed = [0u8; 12];
    r.read_exact(&mut fixed)?;
    if fixed.get(0..4) != Some(&MAGIC[..]) || fixed.get(4) != Some(&VERSION) || fixed.get(5..8) != Some(&[0u8; 3][..]) {
        return Err(ProductError::Format("not a denoised picture of this version".into()));
    }
    let len = fixed.get(8..12).and_then(|b| <[u8; 4]>::try_from(b).ok()).map(u32::from_le_bytes).unwrap_or(u32::MAX) as usize;
    if len > MAX_HEADER {
        return Err(ProductError::Format("the header is too large".into()));
    }
    let mut hb = allocate(len, 0u8)?;
    r.read_exact(&mut hb)?;
    let h: Header = serde_json::from_slice(&hb).map_err(|e| ProductError::Format(e.to_string()))?;
    let pixels = h.width.saturating_mul(h.height);
    if h.width == 0 || h.height == 0 || h.width > MAX_SIDE || h.height > MAX_SIDE || pixels > MAX_PIXELS || h.strip != STRIP_ROWS {
        return Err(ProductError::Format("the size is not usable: the picture is empty or larger than a denoised picture can be".into()));
    }
    let n = h.height.div_ceil(h.strip);
    let mut table = Vec::with_capacity(n);
    let mut total = 12 + len as u64 + 8 * n as u64;
    for _ in 0..n {
        let mut e = [0u8; 8];
        r.read_exact(&mut e)?;
        let l = u32::from_le_bytes([e[0], e[1], e[2], e[3]]) as usize;
        let c = u32::from_le_bytes([e[4], e[5], e[6], e[7]]);
        // a strip never compresses to nothing (it has at least one row, so at least one deflated pixel)
        if l == 0 {
            return Err(ProductError::Format("a strip is empty".into()));
        }
        // a strip never compresses to much more than its raw size
        if l > 12 * h.strip * h.width + 4096 {
            return Err(ProductError::Format("a strip is larger than it can be".into()));
        }
        total += l as u64;
        table.push((l, c));
    }
    Ok(Start { header: h, table, expected_len: total })
}

/// The header of the product at `path`, when it is one.
pub fn read_header_at(path: &Path) -> Result<Header, ProductError> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    Ok(read_start(&mut f)?.header)
}

/// Whether `path` holds a complete-looking product made from `key`: the header and the file's length are checked and
/// the strips are not (that costs a read of the whole file; see [`verify`]). A product of the right length whose strips
/// are damaged is therefore still "current" here and is refused, strip by strip, when it is read.
pub fn is_current(path: &Path, key: &str) -> bool {
    let check = || -> Result<bool, ProductError> {
        let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
        let s = read_start(&mut f)?;
        Ok(s.header.key == key && std::fs::metadata(path)?.len() == s.expected_len)
    };
    check().unwrap_or(false)
}

/// Read every strip of the product at `path` and check it against its checksum, as well as the header, the key and
/// the file's length: `Ok` means [`read_window`] will not meet a damaged strip. It reads the whole file (about the size
/// of the product) and never changes it; a damaged product is the caller's to remove and make again.
pub fn verify(path: &Path, key: &str) -> Result<(), ProductError> {
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    let Start { header, table, expected_len } = read_start(&mut f)?;
    if header.key != key {
        return Err(ProductError::Stale);
    }
    if std::fs::metadata(path)?.len() != expected_len {
        return Err(ProductError::Format("the file is not the length its header says".into()));
    }
    let mut packed = allocate(table.iter().map(|e| e.0).max().unwrap_or(0), 0u8)?;
    for (s, &(len, expected)) in table.iter().enumerate() {
        let Some(buf) = packed.get_mut(..len) else { return Err(ProductError::Format("a strip is missing".into())) };
        f.read_exact(buf)?;
        if crc(buf) != expected {
            return Err(ProductError::Format(format!("strip {s} is damaged")));
        }
    }
    Ok(())
}

/// A rectangle of a product, in the product's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// Half floats as `f32`, for all 65536 bit patterns (a table is much faster than computing each).
fn f16_table() -> &'static [f32] {
    static TABLE: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| (0..=u16::MAX).map(from_f16).collect())
}

/// Strips decoded together (they are inflated in parallel, then folded in order).
const GROUP: usize = 8;

/// One strip, checked and inflated: for each plane the low bytes of its half floats, then the high bytes.
fn decode_strip(index: usize, packed: &[u8], expect_crc: u32, n: usize) -> Result<Vec<u8>, ProductError> {
    if crc(packed) != expect_crc {
        return Err(ProductError::Format(format!("strip {index} is damaged")));
    }
    let raw = miniz_oxide::inflate::decompress_to_vec_with_limit(packed, 6 * n).map_err(|e| ProductError::Format(format!("strip {index}: {e:?}")))?;
    if raw.len() != 6 * n {
        return Err(ProductError::Format(format!("strip {index} has the wrong size")));
    }
    Ok(raw)
}

/// Read the product at `path`, made from `key`, with every `factor × factor` block of pixels averaged into one
/// (`factor` 1 = full size). The result is camera RGB.
///
/// With a `window`, only that rectangle is read and the blocks start at its corner; only whole blocks are made, so
/// the result is `window.width / factor × window.height / factor` (the same blocks a binned development of the same
/// crop makes). Without one the whole product is read and blocks at the right and bottom edges may be smaller.
///
/// `factor` is clamped to 1 to 4096 (a block of more is not a block of a picture a product can hold).
///
/// With `clip` (white is 1), a block in which any sample of a colour is at or above it takes that colour's
/// maximum instead of the mean, so a clipped highlight stays clipped for highlight reconstruction.
pub fn read_window(path: &Path, key: &str, window: Option<Window>, factor: usize, clip: Option<f32>) -> Result<Rgb32f, ProductError> {
    let factor = factor.clamp(1, 1 << 12);
    let mut f = std::io::BufReader::new(std::fs::File::open(path)?);
    let Start { header: h, table, expected_len } = read_start(&mut f)?;
    if h.key != key {
        return Err(ProductError::Stale);
    }
    if std::fs::metadata(path)?.len() != expected_len {
        return Err(ProductError::Format("the file is not the length its header says".into()));
    }
    let w = window.unwrap_or(Window { x: 0, y: 0, width: h.width, height: h.height });
    let fits = |a: usize, b: usize, limit: usize| a.checked_add(b).is_some_and(|e| e <= limit);
    if w.width == 0 || w.height == 0 || !fits(w.x, w.width, h.width) || !fits(w.y, w.height, h.height) {
        return Err(ProductError::Format("the window does not lie inside the picture".into()));
    }
    // whole blocks for a window; partial ones at the edges when the whole picture is read
    let whole = window.is_none();
    let (ow, oh) = if whole { (w.width.div_ceil(factor), w.height.div_ceil(factor)) } else { (w.width / factor, w.height / factor) };
    if ow == 0 || oh == 0 {
        return Err(ProductError::Format("the window is smaller than one block".into()));
    }
    // the picture rows and columns the blocks cover
    let (x_end, y_end) = if whole { (w.x + w.width, w.y + w.height) } else { (w.x + ow * factor, w.y + oh * factor) };
    let lut = f16_table();
    let value = |raw: &[u8], c: usize, n: usize, i: usize| -> f32 {
        let (lo, hi) = (raw.get(2 * c * n + i).copied().unwrap_or(0), raw.get((2 * c + 1) * n + i).copied().unwrap_or(0));
        lut.get(usize::from(lo) | usize::from(hi) << 8).copied().unwrap_or(0.0)
    };
    // which strips are needed, and where each starts in the file (after the header and the strip table)
    let wanted = |s: usize| s * h.strip < y_end && (s + 1) * h.strip > w.y;
    let (mut sum, mut peak) = (allocate(ow, [0f32; 3])?, allocate(ow, [f32::MIN; 3])?);
    let (mut rows_in, mut oy) = (0usize, 0usize);
    let strips: Vec<usize> = (0..table.len()).filter(|&s| wanted(s)).collect();
    // where the first wanted strip starts: the strips before it are skipped
    let skipped: u64 = table.iter().take(strips.first().copied().unwrap_or(0)).map(|e| e.0 as u64).sum();
    // The output is reserved only after the wanted strips' compressed bytes are present and match their checksums:
    // a malformed cache whose strips are empty, damaged or short are rejected here, before the (large) result is
    // allocated, not after. Reading them twice is cheap next to decoding them, and the fold below re-seeks here.
    let first_strip = f.stream_position()?.checked_add(skipped).ok_or_else(|| ProductError::Format("the file is too large".into()))?;
    f.seek(std::io::SeekFrom::Start(first_strip))?;
    for &s in &strips {
        let Some(&(len, expected)) = table.get(s) else { return Err(ProductError::Format("a strip is missing".into())) };
        let mut packed = allocate(len, 0u8)?;
        f.read_exact(&mut packed)?;
        if crc(&packed) != expected {
            return Err(ProductError::Format(format!("strip {s} is damaged")));
        }
    }
    let mut out = Rgb32f { width: ow, height: oh, data: allocate(ow * oh, [0.0; 3])? };
    f.seek(std::io::SeekFrom::Start(first_strip))?;
    for group in strips.chunks(GROUP) {
        let mut packed = Vec::with_capacity(group.len());
        for &s in group {
            let Some(&(len, _)) = table.get(s) else { return Err(ProductError::Format("a strip is missing".into())) };
            let mut p = allocate(len, 0u8)?;
            f.read_exact(&mut p)?;
            packed.push(p);
        }
        let decoded: Vec<Result<Vec<u8>, ProductError>> = group
            .par_iter()
            .zip(packed.par_iter())
            .map(|(&s, p)| {
                let rows = h.height.saturating_sub(s * h.strip).min(h.strip);
                decode_strip(s, p, table.get(s).map_or(0, |e| e.1), rows * h.width)
            })
            .collect();
        for (&s, raw) in group.iter().zip(decoded) {
            let raw = raw?;
            let y0 = s * h.strip;
            let rows = h.height.saturating_sub(y0).min(h.strip);
            let n = rows * h.width;
            for r in 0..rows {
                let y = y0 + r;
                if y < w.y || y >= y_end {
                    continue;
                }
                let base = r * h.width;
                for (ox, (sm, pk)) in sum.iter_mut().zip(peak.iter_mut()).enumerate() {
                    let x0 = w.x + ox * factor;
                    let x1 = (x0 + factor).min(x_end);
                    for x in x0..x1 {
                        for c in 0..3 {
                            let v = value(&raw, c, n, base + x);
                            if let (Some(s_), Some(p_)) = (sm.get_mut(c), pk.get_mut(c)) {
                                *s_ += v;
                                *p_ = p_.max(v);
                            }
                        }
                    }
                }
                rows_in += 1;
                if rows_in == factor || y + 1 == y_end {
                    for (ox, (sm, pk)) in sum.iter_mut().zip(peak.iter_mut()).enumerate() {
                        // the block's size at the right and bottom edges may be smaller
                        let bw = (x_end - (w.x + ox * factor)).min(factor);
                        let k = 1.0 / (rows_in * bw).max(1) as f32;
                        if let Some(o) = out.data.get_mut(oy * ow + ox) {
                            for c in 0..3 {
                                let (s_, p_) = (sm.get(c).copied().unwrap_or(0.0), pk.get(c).copied().unwrap_or(0.0));
                                if let Some(slot) = o.get_mut(c) {
                                    *slot = if factor > 1 && clip.is_some_and(|t| p_ >= t) { p_ } else { s_ * k };
                                }
                            }
                        }
                        *sm = [0.0; 3];
                        *pk = [f32::MIN; 3];
                    }
                    rows_in = 0;
                    oy += 1;
                }
            }
        }
    }
    Ok(out)
}

/// [`read_window`] of the whole product: every `factor × factor` block averaged into one.
pub fn read(path: &Path, key: &str, factor: usize) -> Result<Rgb32f, ProductError> {
    read_window(path, key, None, factor, None)
}

/// `base + (denoised − base) · amount` for every pixel (`amount` 0 to 1), in place in `base`. The two pictures must
/// be the same size; if they are not, `base` is left as it was and `false` is returned.
pub fn blend(base: &mut Rgb32f, denoised: &Rgb32f, amount: f32) -> bool {
    if base.width != denoised.width || base.height != denoised.height {
        return false;
    }
    let a = if amount.is_finite() { amount.clamp(0.0, 1.0) } else { 0.0 };
    base.data.par_iter_mut().zip(denoised.data.par_iter()).for_each(|(b, d)| {
        for c in 0..3 {
            b[c] += (d[c] - b[c]) * a;
        }
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("lc-denoise-{name}-{}.lcdn", std::process::id()))
    }

    /// The start of a product file by hand: header JSON (any width, height, strip, key), a table of (length, crc), and
    /// optionally the strips' bytes (`payload`).
    fn file_with(header: &str, table: &[(u32, u32)], payload: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::from(MAGIC.as_slice());
        bytes.extend_from_slice(&[VERSION, 0, 0, 0]);
        bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
        bytes.extend_from_slice(header.as_bytes());
        for (len, crc) in table {
            bytes.extend_from_slice(&len.to_le_bytes());
            bytes.extend_from_slice(&crc.to_le_bytes());
        }
        bytes.extend_from_slice(payload);
        bytes
    }

    fn header_json(width: usize, height: usize) -> String {
        format!(r#"{{"width":{width},"height":{height},"strip":128,"key":"k"}}"#)
    }

    /// A header-and-table file whose strips are all `len` bytes long (their bytes absent).
    fn headers_only(width: usize, height: usize, len: u32) -> Vec<u8> {
        file_with(&header_json(width, height), &vec![(len, 0); height.div_ceil(STRIP_ROWS)], &[])
    }

    fn header_of(bytes: &[u8], name: &str) -> Result<Header, ProductError> {
        let p = temp(name);
        std::fs::write(&p, bytes).unwrap();
        let r = read_header_at(&p);
        let _ = std::fs::remove_file(p);
        r
    }

    fn why(r: Result<Header, ProductError>) -> String {
        match r {
            Err(ProductError::Format(why)) => why,
            other => panic!("expected a format error, got {other:?}"),
        }
    }

    /// The pixel cap is on width × height: at it the header is read, above it the size is what is refused (not a
    /// later short read), and below it is fine.
    #[test]
    fn the_pixel_cap_is_inclusive_and_is_what_refuses_a_header_above_it() {
        let cap = crate::run::MAX_PIXELS;
        assert_eq!(cap, 11_000 * 10_000, "the fixture sizes are built from the cap");
        for (w, h, ok) in [(11_000, 10_000, true), (10_999, 10_000, true), (11_001, 10_000, false), (11_000, 10_001, false), (131_072, 1, true)] {
            let got = header_of(&headers_only(w, h, 8), "cap");
            assert_eq!(got.is_ok(), ok, "{w} × {h}: {got:?}");
            if !ok {
                assert!(why(got).contains("size is not usable"), "{w} × {h}");
            }
        }
        // each side is capped too, whatever the product
        for (w, h) in [(MAX_SIDE + 1, 1), (1, MAX_SIDE + 1), (0, 5), (5, 0)] {
            assert!(why(header_of(&headers_only(w, h, 8), "side")).contains("size is not usable"), "{w} × {h}");
        }
    }

    #[test]
    fn header_guards_that_protect_allocations_and_divisions_are_reached() {
        // the header's own length: at the limit it is read (the JSON is padded to it), over it is refused unread
        let padded = |len: usize| {
            let mut h = header_json(16, 1);
            h.push_str(&" ".repeat(len - h.len()));
            h
        };
        assert!(header_of(&file_with(&padded(MAX_HEADER), &[(8, 0)], &[]), "hdr-limit").is_ok());
        assert!(why(header_of(&file_with(&padded(MAX_HEADER + 1), &[(8, 0)], &[]), "hdr-over")).contains("header is too large"));
        let mut huge = file_with(&header_json(16, 1), &[], &[]);
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(why(header_of(&huge, "hdr-huge")).contains("header is too large"));
        // a strip of zero rows would divide by zero; any other strip height is not this reader's
        for strip in [0usize, 1, 127, 129, usize::MAX] {
            let h = format!(r#"{{"width":16,"height":1,"strip":{strip},"key":"k"}}"#);
            assert!(why(header_of(&file_with(&h, &[(8, 0)], &[]), "strip")).contains("size is not usable"), "strip {strip}");
        }
        // a strip's compressed length: at most what a strip of that width can compress to, never 0
        let cap = 12 * STRIP_ROWS * 16 + 4096;
        assert!(header_of(&file_with(&header_json(16, 1), &[(cap as u32, 0)], &[]), "len-cap").is_ok());
        assert!(why(header_of(&file_with(&header_json(16, 1), &[(cap as u32 + 1, 0)], &[]), "len-over")).contains("larger than it can be"));
        assert!(why(header_of(&file_with(&header_json(16, 1), &[(0, 0)], &[]), "len-zero")).contains("empty"));
        assert!(why(header_of(&file_with(&header_json(16, 1), &[(u32::MAX, 0)], &[]), "len-max")).contains("larger than it can be"));
        // the version byte, the reserved bytes and a header key this reader does not know are all refused
        let good = headers_only(16, 1, 8);
        assert!(header_of(&good, "good").is_ok());
        for at in [4usize, 5, 6, 7] {
            let mut bad = good.clone();
            bad[at] = if at == 4 { VERSION + 1 } else { 1 };
            assert!(why(header_of(&bad, "reserved")).contains("of this version"), "byte {at}");
        }
        let extra = r#"{"width":16,"height":1,"strip":128,"key":"k","flags":1}"#;
        assert!(header_of(&file_with(extra, &[(8, 0)], &[]), "extra").is_err());
    }

    #[test]
    fn an_empty_strip_entry_is_rejected_by_the_header() {
        let p = temp("empty-strip");
        let mut bytes = file_with(&header_json(16, 1), &[], &[]);
        // one strip with a zero-length entry: it has a row, so its deflated bytes are never empty
        bytes.extend_from_slice(&[0; 8]);
        std::fs::write(&p, bytes).unwrap();
        assert!(matches!(read_header_at(&p), Err(ProductError::Format(why)) if why.contains("empty")));
        let _ = std::fs::remove_file(p);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_planted_under_the_temp_name_is_not_written_through() {
        let p = temp("planted");
        let victim = temp("victim");
        let staged = crate::staging::temp_name(&p);
        std::fs::write(&victim, b"keep").unwrap();
        let _ = std::fs::remove_file(&staged);
        std::os::unix::fs::symlink(&victim, &staged).unwrap();
        write(&p, &picture(16, 4), "k").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"keep");
        assert!(read_header_at(&p).is_ok());
        assert!(!staged.exists(), "the staging entry is gone");
        for f in [p, victim] {
            let _ = std::fs::remove_file(f);
        }
    }

    fn picture(w: usize, h: usize) -> Rgb32f {
        Rgb32f {
            width: w,
            height: h,
            data: (0..w * h).map(|i| [(i % w) as f32 / w as f32, (i / w) as f32 / h as f32, 0.001 + 0.5 * ((i % 7) as f32 / 7.0)]).collect(),
        }
    }

    /// The converters this module had before it used the `half` crate, kept here to show that every number it ever
    /// wrote still reads back as it did (products are files on a user's disk).
    mod before {
        pub fn to_f16(v: f32) -> u16 {
            if !v.is_finite() {
                return if v.is_nan() {
                    0
                } else if v > 0.0 {
                    0x7bff
                } else {
                    0xfbff
                };
            }
            let b = v.to_bits();
            let sign = ((b >> 16) & 0x8000) as u16;
            let exp = ((b >> 23) & 0xff) as i32 - 127 + 15;
            let man = b & 0x7f_ffff;
            if exp >= 31 {
                return sign | 0x7bff;
            }
            if exp <= 0 {
                if exp < -10 {
                    return sign;
                }
                let man = man | 0x80_0000;
                let shift = (14 - exp) as u32;
                let (half, rem, halfway) = (man >> shift, man & ((1u32 << shift) - 1), 1u32 << (shift - 1));
                let mut h = half as u16;
                if rem > halfway || (rem == halfway && h & 1 == 1) {
                    h += 1;
                }
                return sign | h;
            }
            let mut h = (((exp as u32) << 10) | (man >> 13)) as u16;
            let rem = man & 0x1fff;
            if rem > 0x1000 || (rem == 0x1000 && h & 1 == 1) {
                h += 1;
            }
            if h >= 0x7c00 {
                h = 0x7bff;
            }
            sign | h
        }

        pub fn from_f16(h: u16) -> f32 {
            let sign = if h & 0x8000 != 0 { -1.0f32 } else { 1.0 };
            let exp = i32::from((h >> 10) & 0x1f);
            let man = f32::from(h & 0x3ff);
            match exp {
                0 => sign * man * 2f32.powi(-24),
                31 => sign * 65504.0,
                _ => sign * (1.0 + man / 1024.0) * 2f32.powi(exp - 15),
            }
        }
    }

    #[test]
    fn half_floats_round_trip_closely() {
        for v in [0.0f32, 1.0, -1.0, 0.5, 0.333_333, 1e-4, 6.1e-5, 3e-6, 123.456, 65000.0, -0.002] {
            let back = from_f16(to_f16(v));
            assert!((back - v).abs() <= v.abs() * 0.001 + 1e-7, "{v} -> {back}");
        }
        assert_eq!(from_f16(to_f16(1e10)), 65504.0);
        assert_eq!(to_f16(f32::NAN), 0);
        assert_eq!(from_f16(to_f16(f32::NEG_INFINITY)), -65504.0);
    }

    /// What the converters do with what a half cannot hold: the range edge, rounding to nearest even (a value a
    /// quarter-step off is not truncated), the smallest numbers, and the infinity and NaN patterns.
    #[test]
    fn half_float_policy_is_pinned_at_the_edges() {
        // saturating: the largest half, the first value that rounds to it, the first that would round to infinity
        assert_eq!(to_f16(65504.0), 0x7bff);
        assert_eq!(to_f16(65519.0), 0x7bff);
        assert_eq!(to_f16(65520.0), 0x7bff);
        assert_eq!(to_f16(-65520.0), 0xfbff);
        assert_eq!(to_f16(f32::MAX), 0x7bff);
        assert_eq!(to_f16(f32::INFINITY), 0x7bff);
        assert_eq!(to_f16(-0.0), 0x8000);
        // rounding to nearest even: 1 + 2^-11 is halfway between 1 and 1 + 2^-10 and goes to the even one (1.0), and a
        // hair more goes up
        assert_eq!(to_f16(1.0 + 2f32.powi(-11)), 0x3c00);
        assert_eq!(to_f16(1.0 + 2f32.powi(-11) + 2f32.powi(-20)), 0x3c01);
        assert_eq!(to_f16(1.0 + 3.0 * 2f32.powi(-11)), 0x3c02);
        // the smallest numbers: the smallest subnormal, half of it (ties to even, 0), a bit more than half of it
        assert_eq!(to_f16(2f32.powi(-24)), 0x0001);
        assert_eq!(to_f16(2f32.powi(-25)), 0x0000);
        assert_eq!(to_f16(2f32.powi(-25) * 1.01), 0x0001);
        // reading: infinity and every NaN pattern come back as the largest half, finite, and say they are not finite
        for bits in [0x7c00u16, 0xfc00, 0x7c01, 0x7e00, 0xffff, 0x7fff] {
            assert_eq!(from_f16(bits).abs(), 65504.0, "{bits:#06x}");
            assert!(!f16_is_finite(bits), "{bits:#06x}");
        }
        for bits in [0x0000u16, 0x0001, 0x03ff, 0x3c00, 0x7bff, 0x8000, 0xfbff] {
            assert!(f16_is_finite(bits), "{bits:#06x}");
        }
    }

    #[test]
    fn the_half_float_converters_still_agree_with_the_ones_products_were_written_with() {
        for bits in 0..=u16::MAX {
            assert_eq!(from_f16(bits).to_bits(), before::from_f16(bits).to_bits(), "read {bits:#06x}");
        }
        // every half, the values between each pair (halfway, and a hair either side), and a spread of f32 bit patterns
        let mut values: Vec<f32> = Vec::new();
        for bits in 0..0x7c00u16 {
            let (lo, hi) = (before::from_f16(bits), before::from_f16(bits + 1));
            values.extend([lo, -lo, (lo + hi) / 2.0, (lo + hi) / 2.0 * (1.0 + 1e-6), (lo + hi) / 2.0 * (1.0 - 1e-6)]);
        }
        let mut x = 0x9e37_79b9u32;
        for _ in 0..400_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            values.push(f32::from_bits(x));
        }
        values.extend([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN, f32::MIN_POSITIVE, 0.0, -0.0]);
        for v in values {
            assert_eq!(to_f16(v), before::to_f16(v), "write {v:e} ({:#010x})", v.to_bits());
        }
    }

    #[test]
    fn a_product_survives_a_round_trip_at_full_and_reduced_size() {
        let (w, h) = (301, 517);
        let img = picture(w, h);
        let p = temp("round");
        write(&p, &img, "k1").unwrap();
        assert!(is_current(&p, "k1") && !is_current(&p, "k2"));
        assert!(verify(&p, "k1").is_ok());
        assert_eq!(read_header_at(&p).unwrap().width, w);
        let full = read(&p, "k1", 1).unwrap();
        assert_eq!((full.width, full.height), (w, h));
        for (a, b) in full.data.iter().zip(&img.data) {
            for c in 0..3 {
                assert!((a[c] - b[c]).abs() < 0.002, "{a:?} vs {b:?}");
            }
        }
        // averaged into blocks of 4: the sizes round up, and the mean of the picture is kept
        let small = read(&p, "k1", 4).unwrap();
        assert_eq!((small.width, small.height), (w.div_ceil(4), h.div_ceil(4)));
        let mean = |i: &Rgb32f| i.data.iter().map(|p| f64::from(p[1])).sum::<f64>() / i.data.len() as f64;
        assert!((mean(&small) - mean(&img)).abs() < 0.01);
        // a factor that does not divide the strip height is the same average
        let odd = read(&p, "k1", 5).unwrap();
        assert_eq!((odd.width, odd.height), (w.div_ceil(5), h.div_ceil(5)));
        assert!((mean(&odd) - mean(&img)).abs() < 0.01);
        assert!(matches!(read(&p, "other", 1), Err(ProductError::Stale)));
        assert!(matches!(verify(&p, "other"), Err(ProductError::Stale)));
        std::fs::remove_file(&p).unwrap();
    }

    /// What reading the whole picture reduced by `k` means, the slow obvious way: every block is the mean of the pixels
    /// of the picture inside it, so the blocks at the right and bottom edges, which are smaller, are still means.
    fn whole_blocks(img: &Rgb32f, k: usize) -> Rgb32f {
        let (ow, oh) = (img.width.div_ceil(k), img.height.div_ceil(k));
        let mut out = Rgb32f { width: ow, height: oh, data: vec![[0.0; 3]; ow * oh] };
        for by in 0..oh {
            for bx in 0..ow {
                let (x1, y1) = (((bx + 1) * k).min(img.width), ((by + 1) * k).min(img.height));
                for c in 0..3 {
                    let mut sum = 0.0f64;
                    for y in by * k..y1 {
                        for x in bx * k..x1 {
                            sum += f64::from(img.data[y * img.width + x][c]);
                        }
                    }
                    out.data[by * ow + bx][c] = (sum / ((x1 - bx * k) * (y1 - by * k)) as f64) as f32;
                }
            }
        }
        out
    }

    /// The reduced whole-picture read agrees with that reference pixel by pixel, edge blocks included: a partial block
    /// divided by the wrong count would shift the global mean by less than a test of the mean could see.
    #[test]
    fn a_whole_picture_reduced_has_exact_means_in_its_partial_edge_blocks() {
        // a picture whose edge columns and rows differ strongly from the rest, so a wrong divisor shows
        let (w, h) = (301, 517);
        let mut img = picture(w, h);
        for (i, px) in img.data.iter_mut().enumerate() {
            if i % w == w - 1 || i / w == h - 1 {
                *px = [0.9, 0.8, 0.7];
            }
        }
        let p = temp("edges");
        write(&p, &img, "k").unwrap();
        for k in [1usize, 2, 3, 4, 5, 7, 128, 300, 301, 600] {
            let got = read(&p, "k", k).unwrap();
            let want = whole_blocks(&img, k);
            assert_eq!((got.width, got.height), (want.width, want.height), "factor {k}");
            for (a, b) in got.data.iter().zip(&want.data) {
                for c in 0..3 {
                    assert!((a[c] - b[c]).abs() < 0.003, "factor {k}: {a:?} vs {b:?}");
                }
            }
        }
        std::fs::remove_file(&p).unwrap();
    }

    /// What binning a window of `img` by `k` means, written the slow obvious way.
    fn blocks(img: &Rgb32f, win: Window, k: usize, clip: Option<f32>) -> Rgb32f {
        let (ow, oh) = (win.width / k, win.height / k);
        let mut out = Rgb32f { width: ow, height: oh, data: vec![[0.0; 3]; ow * oh] };
        for by in 0..oh {
            for bx in 0..ow {
                for c in 0..3 {
                    let vals: Vec<f32> = (0..k * k).map(|i| img.data[(win.y + by * k + i / k) * img.width + win.x + bx * k + i % k][c]).collect();
                    let max = vals.iter().copied().fold(f32::MIN, f32::max);
                    out.data[by * ow + bx][c] =
                        if k > 1 && clip.is_some_and(|t| max >= t) { max } else { vals.iter().sum::<f32>() / vals.len() as f32 };
                }
            }
        }
        out
    }

    #[test]
    fn a_window_is_read_as_the_blocks_of_that_crop() {
        let (w, h) = (301, 517);
        let mut img = picture(w, h);
        // a clipped sample in the middle of a block
        img.data[(130 + 2) * w + 61 + 1] = [1.0, 0.4, 0.4];
        let p = temp("window");
        write(&p, &img, "k1").unwrap();
        let near = |a: &Rgb32f, b: &Rgb32f| {
            assert_eq!((a.width, a.height), (b.width, b.height));
            for (x, y) in a.data.iter().zip(&b.data) {
                for c in 0..3 {
                    assert!((x[c] - y[c]).abs() < 0.003, "{x:?} vs {y:?}");
                }
            }
        };
        // windows at odd places, across strip boundaries (128 rows), with factors that do and do not divide them
        for (win, k) in [
            (Window { x: 3, y: 5, width: 200, height: 300 }, 1),
            (Window { x: 3, y: 5, width: 200, height: 300 }, 4),
            (Window { x: 61, y: 130, width: 121, height: 250 }, 5),
            (Window { x: 0, y: 0, width: w, height: h }, 2),
            (Window { x: 1, y: 380, width: 90, height: 137 }, 3),
        ] {
            let got = read_window(&p, "k1", Some(win), k, None).unwrap();
            near(&got, &blocks(&img, win, k, None));
        }
        // with a clip level the block with the clipped sample keeps its highest value, the others stay means
        let win = Window { x: 61, y: 130, width: 40, height: 20 };
        let clipped = read_window(&p, "k1", Some(win), 4, Some(0.99)).unwrap();
        near(&clipped, &blocks(&img, win, 4, Some(0.99)));
        assert!(clipped.data[0][0] > 0.99, "the clipped block stays clipped: {:?}", clipped.data[0]);
        let plain = read_window(&p, "k1", Some(win), 4, None).unwrap();
        assert!(plain.data[0][0] < 0.99, "an average falls below the clip level");
        // windows that do not fit, or are smaller than a block, are errors
        for bad in [
            Window { x: 0, y: 0, width: 0, height: 5 },
            Window { x: 290, y: 0, width: 20, height: 5 },
            Window { x: 0, y: 510, width: 5, height: 10 },
            Window { x: usize::MAX, y: 0, width: 2, height: 2 },
            Window { x: 0, y: 0, width: 3, height: 3 },
        ] {
            assert!(read_window(&p, "k1", Some(bad), 4, None).is_err(), "{bad:?}");
        }
        std::fs::remove_file(&p).unwrap();
    }

    /// "At or above" the clip level: a clipped sample is exactly white (1.0 with clip 1.0), the case that matters.
    #[test]
    fn a_block_whose_highest_sample_equals_the_clip_level_keeps_it() {
        let mut img = Rgb32f { width: 8, height: 8, data: vec![[0.1, 0.1, 0.1]; 64] };
        // the first 2 × 2 block: one sample at 0.5, the rest at 0.1; the second: its highest is just below 0.5
        img.data[0] = [0.5, 0.5, 0.5];
        img.data[2] = [0.4995, 0.4995, 0.4995];
        let p = temp("clip-equal");
        write(&p, &img, "k").unwrap();
        let win = Window { x: 0, y: 0, width: 8, height: 8 };
        let got = read_window(&p, "k", Some(win), 2, Some(0.5)).unwrap();
        assert!((got.data[0][0] - 0.5).abs() < 1e-6, "at the level: the maximum, not the mean ({:?})", got.data[0]);
        let below = got.data[1][0];
        assert!(below < 0.25, "just below the level: the mean ({below})");
        // a level of 1.0 and white at exactly 1.0
        img.data[0] = [1.0, 1.0, 1.0];
        write(&p, &img, "k").unwrap();
        let got = read_window(&p, "k", Some(win), 2, Some(1.0)).unwrap();
        assert!((got.data[0][0] - 1.0).abs() < 1e-6, "{:?}", got.data[0]);
        // at factor 1 nothing is a block, so there is nothing to keep
        let got = read_window(&p, "k", Some(win), 1, Some(0.5)).unwrap();
        assert!((got.data[1][0] - 0.1).abs() < 1e-3);
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn the_block_size_is_clamped_and_a_window_must_fit_to_the_last_pixel() {
        let img = picture(20, 10);
        let p = temp("clamp");
        write(&p, &img, "k").unwrap();
        // factor 0 is read as 1; a factor beyond 4096 is read as 4096 (one block here)
        let zero = read(&p, "k", 0).unwrap();
        assert_eq!((zero.width, zero.height), (20, 10));
        let huge = read(&p, "k", usize::MAX).unwrap();
        assert_eq!((huge.width, huge.height), (1, 1));
        assert_eq!((read(&p, "k", 4096).unwrap().width, read(&p, "k", 4097).unwrap().width), (1, 1));
        // a window that ends exactly at the picture's edge fits, one pixel beyond does not
        let fits = |x, y, width, height| read_window(&p, "k", Some(Window { x, y, width, height }), 1, None).is_ok();
        assert!(fits(0, 0, 20, 10) && fits(19, 9, 1, 1) && fits(5, 3, 15, 7));
        assert!(!fits(0, 0, 21, 10) && !fits(0, 0, 20, 11) && !fits(20, 0, 1, 1) && !fits(0, 10, 1, 1) && !fits(1, 0, 20, 10));
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn damaged_files_are_errors_not_panics() {
        let img = picture(100, 300);
        let p = temp("damage");
        write(&p, &img, "k").unwrap();
        let good = std::fs::read(&p).unwrap();
        // truncated at every length
        for cut in (0..good.len()).step_by(37) {
            std::fs::write(&p, &good[..cut]).unwrap();
            assert!(read(&p, "k", 1).is_err(), "cut at {cut}");
            assert!(!is_current(&p, "k"));
            assert!(verify(&p, "k").is_err());
        }
        // a flipped byte anywhere is caught by a checksum, the header parse, or the key
        for at in (0..good.len()).step_by(53) {
            let mut bad = good.clone();
            bad[at] ^= 0xff;
            std::fs::write(&p, &bad).unwrap();
            let _ = read(&p, "k", 1); // must not panic; most are errors
        }
        // a header that claims an absurd size
        let mut huge = b"LCDN\x01\0\0\0".to_vec();
        let hdr = br#"{"width":4000000000,"height":4000000000,"strip":128,"key":"k"}"#;
        huge.extend((hdr.len() as u32).to_le_bytes());
        huge.extend(hdr);
        std::fs::write(&p, &huge).unwrap();
        assert!(matches!(read(&p, "k", 1), Err(ProductError::Format(_))));
        std::fs::write(&p, b"").unwrap();
        assert!(read(&p, "k", 1).is_err());
        assert!(read(&temp("missing"), "k", 1).is_err());
        std::fs::remove_file(&p).unwrap();
    }

    /// A product whose length is right and whose strips are not stays "current" (that check does not read them) but is
    /// not intact: `verify` says so, and so does every read, and reading changes nothing.
    #[test]
    fn a_product_of_the_right_length_with_a_damaged_strip_is_found_by_verify() {
        let img = picture(100, 300);
        let p = temp("same-length");
        write(&p, &img, "k").unwrap();
        let good = std::fs::read(&p).unwrap();
        let payload_at = good.len() - read_start(&mut &good[..]).unwrap().table.iter().map(|e| e.0).sum::<usize>();
        assert!(verify(&p, "k").is_ok());
        // one byte flipped in the first strip, in the middle one, and in the last
        for at in [payload_at, payload_at + (good.len() - payload_at) / 2, good.len() - 1] {
            let mut bad = good.clone();
            bad[at] ^= 0x01;
            std::fs::write(&p, &bad).unwrap();
            assert!(is_current(&p, "k"), "the length and header still look right (byte {at})");
            assert!(matches!(verify(&p, "k"), Err(ProductError::Format(why)) if why.contains("damaged")), "byte {at}");
            assert!(matches!(read(&p, "k", 1), Err(ProductError::Format(why)) if why.contains("damaged")));
            assert_eq!(std::fs::read(&p).unwrap(), bad, "reading does not repair or remove the file");
        }
        // a zeroed tail of the same length (what an interrupted write on some media leaves)
        let mut zeroed = good.clone();
        let n = zeroed.len();
        zeroed[n - 200..].fill(0);
        std::fs::write(&p, &zeroed).unwrap();
        assert!(is_current(&p, "k") && verify(&p, "k").is_err());
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn writing_rejects_unusable_pictures() {
        let p = temp("bad");
        assert!(write(&p, &Rgb32f { width: 0, height: 0, data: vec![] }, "k").is_err());
        assert!(write(&p, &Rgb32f { width: 3, height: 3, data: vec![[0.0; 3]; 8] }, "k").is_err());
        // a picture whose size overflows or passes the pixel cap is refused for its size before its data is looked at
        for (w, h) in [(usize::MAX, 2), (MAX_SIDE + 1, 1), (crate::run::MAX_PIXELS, 2)] {
            let got = write(&p, &Rgb32f { width: w, height: h, data: vec![] }, "k");
            assert!(matches!(&got, Err(ProductError::Format(why)) if why.contains("larger")), "{w} × {h}: {got:?}");
        }
        assert!(!p.exists());
        assert!(!crate::staging::temp_name(&p).exists());
    }

    /// The header is read back only up to `MAX_HEADER` bytes, so a key that makes a longer one must not be written:
    /// the file could never be read, and would be made again every time.
    #[test]
    fn a_key_that_makes_an_unreadable_header_is_refused_and_one_that_fits_is_read_back() {
        let img = picture(16, 4);
        let overhead = serde_json::to_vec(&Header { width: 16, height: 4, strip: STRIP_ROWS, key: String::new() }).unwrap().len();
        let p = temp("long-key");
        let at_the_limit = "k".repeat(MAX_HEADER - overhead);
        write(&p, &img, &at_the_limit).unwrap();
        assert_eq!(read_header_at(&p).unwrap().key, at_the_limit);
        assert!(is_current(&p, &at_the_limit));
        let _ = std::fs::remove_file(&p);
        let over = "k".repeat(MAX_HEADER - overhead + 1);
        assert!(matches!(write(&p, &img, &over), Err(ProductError::Format(why)) if why.contains("key is too long")));
        assert!(!p.exists() && !crate::staging::temp_name(&p).exists());
    }

    #[test]
    fn blend_mixes_by_amount_and_rejects_other_sizes() {
        let mut base = Rgb32f { width: 2, height: 1, data: vec![[0.0; 3], [1.0; 3]] };
        let dn = Rgb32f { width: 2, height: 1, data: vec![[1.0; 3], [0.0; 3]] };
        assert!(blend(&mut base, &dn, 0.25));
        assert_eq!(base.data, vec![[0.25; 3], [0.75; 3]]);
        assert!(blend(&mut base, &dn, f32::NAN));
        assert_eq!(base.data, vec![[0.25; 3], [0.75; 3]]);
        assert!(!blend(&mut base, &Rgb32f { width: 1, height: 1, data: vec![[0.0; 3]] }, 1.0));
        assert!(blend(&mut base, &dn, 1.0));
        assert_eq!(base.data, dn.data);
    }

    #[test]
    fn the_amount_is_clamped_to_zero_and_one() {
        let start = Rgb32f { width: 2, height: 1, data: vec![[0.2; 3], [0.8; 3]] };
        let dn = Rgb32f { width: 2, height: 1, data: vec![[1.0; 3], [0.0; 3]] };
        for (amount, want) in
            [(0.0f32, start.data.clone()), (-5.0, start.data.clone()), (f32::NEG_INFINITY, start.data.clone()), (f32::INFINITY, start.data.clone())]
        {
            let mut b = start.clone();
            assert!(blend(&mut b, &dn, amount));
            assert_eq!(b.data, want, "amount {amount}");
        }
        for amount in [1.0f32, 1.5, 100.0] {
            let mut b = start.clone();
            assert!(blend(&mut b, &dn, amount));
            assert_eq!(b.data, dn.data, "amount {amount}");
        }
    }

    #[test]
    fn crc_matches_the_standard_check_value() {
        assert_eq!(crc(b"123456789"), 0xcbf4_3926);
    }
}
