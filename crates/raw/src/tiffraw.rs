//! Reading the pixel data of a TIFF IFD (strips or tiles; uncompressed, lossless/lossy JPEG, Deflate, JPEG XL), in parallel.

use crate::unpack::*;
use crate::{MAX_SAMPLES, RawData, RawError, Result, dctjpeg, ljpeg};
use lcc_tiff::image::{Chunk, ImageInfo, chunk_bytes};
use lcc_tiff::{ByteOrder, tags::compression as comp};
use rayon::prelude::*;

/// Bit packing for uncompressed integer data with bit depths other than 8/16.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)] // vendor decoders use the other variants
pub enum Packing {
    /// TIFF standard: MSB-first, rows start on byte boundaries.
    Msb,
    /// LSB-first little-endian bit stream (some vendor raws), rows byte aligned.
    Lsb,
    /// Each sample stored in 16 bits in file byte order, regardless of `bits`.
    Word16,
    /// MSB-first bit stream inside 32-bit words stored in file byte order ([`unpack_words32_msb`]); rows start on a
    /// word boundary.
    Words32Msb,
}

pub(crate) enum ChunkPx {
    U16(Vec<u16>),
    F32(Vec<f32>),
}

/// Most samples one unique byte of image data may stand for, whatever the coding, at 8 bits a sample: Deflate of constant
/// data is the extreme, 1032 a byte (258-byte matches, 4 matches a byte of code), so 2048 is about twice that (twice is 2064; a
/// round power of two a hair under it: see `check_image`). Samples of fewer bits pack more of them in a byte: see [`max_samples_per_byte`].
const MAX_SAMPLES_PER_BYTE: u64 = 2048;
/// What a byte of lossless JPEG in the file may stand for, over what a byte of its entropy data may
/// ([`ljpeg::ENTROPY_SAMPLES_PER_BYTE`], the per-frame bound of `ljpeg::check_entropy_holds`): 2 because the frame's own
/// headers (over 32 bytes with a Huffman table) cover the 64 bytes' worth of its slack ([`ljpeg::ENTROPY_FREE_SAMPLES`]),
/// so a frame holds at most that rate per byte of file, and 2 again because a 4:2:0 YCbCr tile's 3 samples a pixel are
/// 1.5 coded, so the tag-counted samples `check_image` sees are twice the coded ones and it cannot tell the sampling
/// from the TIFF tags. Stated once, here.
const LOSSLESS_FILE_HEADROOM: u64 = 2 * 2;
/// Most samples one referenced byte of lossless JPEG may stand for: 32 today (8 x 4), derived from ljpeg's own rate, so
/// widening ljpeg's allowance widens this one with it and `check_image` never refuses a file the frame reader accepts
/// (`lossless_bound_never_refuses_what_ljpeg_accepts` holds the two together). A bound meant to refuse a hostile header
/// need not be tight.
const MAX_LOSSLESS_SAMPLES_PER_BYTE: u64 = ljpeg::ENTROPY_SAMPLES_PER_BYTE * LOSSLESS_FILE_HEADROOM;

/// [`MAX_SAMPLES_PER_BYTE`] for samples of `bits` bits: the constant is for 8-bit samples (one byte each once inflated),
/// and a sample of fewer bits is `8 / bits` times as many to the byte (a blank 1-bit Deflate strip reaches 8256 a byte),
/// so the allowance grows by that whole number; 16-bit and float samples keep the constant (they are fewer to the byte,
/// which only makes the bound looser for them).
fn max_samples_per_byte(bits: u32) -> u64 {
    MAX_SAMPLES_PER_BYTE.saturating_mul(u64::from((8 / bits.max(1)).max(1)))
}

/// The checks [`read_image`] makes before decoding anything (sample format, size limits, data
/// present); returns the number of samples.
pub fn check_image(data: &[u8], info: &ImageInfo) -> Result<usize> {
    let (w, h) = (info.width as usize, info.height as usize);
    let cpp = info.samples_per_pixel as usize;
    let total = w.checked_mul(h).and_then(|v| v.checked_mul(cpp)).ok_or(RawError::Limit("image too large"))?;
    if total == 0 {
        return Err(crate::no_samples());
    }
    if total > MAX_SAMPLES {
        return Err(RawError::Limit("image too large"));
    }
    let bits = info.bits() as u32;
    let float = info.sample_format == 3;
    if float && !matches!(bits, 16 | 24 | 32) {
        return Err(RawError::Unsupported(format!("{bits}-bit floating point samples")));
    }
    if !float && !(1..=16).contains(&bits) {
        return Err(RawError::Unsupported(format!("{bits}-bit integer samples")));
    }
    let chunks = info.chunks(data.len() as u64);
    if chunks.is_empty() {
        return Err(RawError::Corrupt("no image data chunks".into()));
    }
    // every visible sample needs a chunk: a short offsets table would leave zero-filled (black) regions
    let (across, down) = info.grid();
    let planes = if info.planar == 2 { cpp } else { 1 };
    let expected = (across as usize).saturating_mul(down as usize).saturating_mul(planes);
    if chunks.len() < expected {
        return Err(RawError::Corrupt(format!("{} image data chunks, expected {expected}", chunks.len())));
    }
    // Tile sizes don't depend on the image size, and every tile is decoded at its nominal size and held until the copy:
    // a grid of tiles no larger than the image covers less than twice its width and height, so more than four times
    // its samples (or one tile of more than TILE_SAMPLES_FLOOR on a tiny image) is no picture (issue #2554).
    let ccpp = if info.planar == 2 { 1 } else { cpp as u64 };
    let nominal = chunks.iter().fold(0u64, |sum, c| sum.saturating_add(u64::from(c.width).saturating_mul(u64::from(c.height)).saturating_mul(ccpp)));
    if nominal > grid_budget(total as u64) {
        return Err(RawError::Limit("image data chunks far larger than the image"));
    }
    // Plausibility bound before allocating: no supported coding stores more than MAX_SAMPLES_PER_BYTE (2048) samples per byte (8-bit samples;
    // see `max_samples_per_byte`; Deflate of constant data is the extreme), so tiny files cannot trigger huge allocations. The
    // bytes are counted once however many chunks point at them: a grid of tiles sharing one small
    // payload holds that payload's samples, not the grid's.
    let mut spans: Vec<(u64, u64)> =
        chunks.iter().filter_map(|c| Some((c.offset, c.offset.checked_add(chunk_bytes(data, c)?.len() as u64)?))).collect();
    spans.sort_unstable();
    let (mut available, mut end) = (0u64, 0u64);
    for (a, b) in spans {
        let a = a.max(end);
        if b > a {
            available = available.saturating_add(b - a);
            end = b;
        }
    }
    crate::check_samples_fit_bytes(total as u64, available, max_samples_per_byte(bits), 0, || {
        RawError::Corrupt(format!("{available} bytes of image data cannot hold {total} samples of {bits} bits"))
    })?;
    // Lossless JPEG codes every sample in a bit at least: the bound is MAX_LOSSLESS_SAMPLES_PER_BYTE (derived from ljpeg's
    // per-frame allowance, see there) for every such image, 4:2:0 YCbCr included (issue #2554). The
    // bytes are counted once per chunk that points at them here: tiles may legitimately share one payload (identical
    // tiles written once), and each copy is decoded in full, so every reference brings its payload's samples. The
    // unique-byte bound above still caps what a small payload shared by a large grid can make the output reserve.
    let referenced = chunks.iter().fold(0u64, |sum, c| sum.saturating_add(chunk_bytes(data, c).map_or(0, |b| b.len() as u64)));
    if info.compression == 7 {
        crate::check_samples_fit_bytes(total as u64, referenced, MAX_LOSSLESS_SAMPLES_PER_BYTE, 0, || {
            RawError::Corrupt(format!("{referenced} bytes of lossless JPEG data cannot hold {total} samples"))
        })?;
    }
    Ok(total)
}

/// How the chunks of a compression-7 (JPEG) image are coded: lossless (the DNG and TIFF raw codings) or DCT (Blackmagic's
/// lossy CinemaDNG tiles). The one place that tells them apart: the decoder, the header probe, the plain-TIFF gate, the
/// `OtherTiff` reason and the DNG digest check all ask here, so a new JPEG flavour is one edit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum JpegCoding {
    Lossless,
    Dct,
}

/// The coding of the JPEG stream `src` ([`JpegCoding`]).
pub(crate) fn jpeg_coding(src: &[u8]) -> JpegCoding {
    if dctjpeg::is_dct(src) { JpegCoding::Dct } else { JpegCoding::Lossless }
}

/// Header-only check that the decoder takes the frame of the JPEG stream `src`, whichever way it is coded.
pub(crate) fn check_jpeg_frame(src: &[u8]) -> Result<()> {
    match jpeg_coding(src) {
        JpegCoding::Dct => dctjpeg::frame_info(src),
        JpegCoding::Lossless => ljpeg::frame_info(src),
    }
    .map(|_| ())
}

/// Read the samples of `info` in `mode`: [`Mode::Header`] only checks them ([`check_image`]) and
/// returns no samples (floating-point data as an empty `F32`).
pub(crate) fn read_image_in(mode: crate::Mode, data: &[u8], info: &ImageInfo, order: ByteOrder, packing: Packing) -> Result<RawData> {
    match mode {
        crate::Mode::Full => read_image(data, info, order, packing),
        crate::Mode::Header => {
            check_image(data, info)?;
            if !compression_supported(info.compression) {
                return Err(unsupported_compression(info.compression));
            }
            // a lossless-JPEG layout the decoder rejects (subsampled components, e.g. Sony's
            // lossless M/S sizes) must fail here too, as the full decode will; likewise a JPEG XL
            // chunk whose headers don't match the IFD
            let first = info.chunks(data.len() as u64).first().copied();
            if let Some(c) = first
                && let Some(src) = chunk_bytes(data, &c)
            {
                match info.compression {
                    7 => check_jpeg_frame(src)?,
                    comp::JPEG_XL => {
                        let planar = info.planar == 2 && info.samples_per_pixel > 1;
                        let cpp = if planar { 1 } else { info.samples_per_pixel as usize };
                        let (cw, ch, vw, vh) = chunk_dims(info, &c);
                        jxl_chunk_check(src, cw, ch, vw, vh, cpp, info.bits() as u32, info.sample_format == 3)?;
                    }
                    _ => {}
                }
            }
            Ok(if info.sample_format == 3 { RawData::F32(Vec::new()) } else { RawData::U16(Vec::new()) })
        }
    }
}

/// The nominal samples of all chunks [`check_image`] allows whatever the image size: one 2048 × 2048 tile.
const TILE_SAMPLES_FLOOR: u64 = 1 << 22;

/// The most nominal samples all the chunks of an image of `total` samples may add up to ([`check_image`]): four times the
/// image, or [`TILE_SAMPLES_FLOOR`] where that is more.
fn grid_budget(total: u64) -> u64 {
    total.saturating_mul(4).max(TILE_SAMPLES_FLOOR)
}

/// The most nominal samples a deflated chunk may have for `visible` samples of it inside the image: [`MAX_PADDING_FACTOR`]
/// times that, plus 1 Mi samples of slack.
fn padding_limit(visible: usize) -> usize {
    visible.saturating_mul(MAX_PADDING_FACTOR).saturating_add(1 << 20)
}

/// Whether the reader accepts a grid of square tiles of `edge` pixels over a `w × h` raster of `cpp` samples a pixel: the
/// grid's nominal samples within [`grid_budget`], and the smallest tile (the corner one, mostly padding when the edge is far
/// past the image) within [`padding_limit`]. The writer holds its tile edge to this, so what it writes reads back whatever
/// edge a caller asked for: the same two rules, not a copy of them.
pub(crate) fn tile_edge_is_readable(w: usize, h: usize, cpp: usize, edge: usize) -> bool {
    if edge == 0 || w == 0 || h == 0 {
        return false;
    }
    let (across, down) = (w.div_ceil(edge), h.div_ceil(edge));
    let nominal_each = (edge as u64).saturating_mul(edge as u64).saturating_mul(cpp as u64);
    let nominal = nominal_each.saturating_mul(across as u64).saturating_mul(down as u64);
    let total = (w as u64).saturating_mul(h as u64).saturating_mul(cpp as u64);
    let (corner_w, corner_h) = (w - (across - 1) * edge, h - (down - 1) * edge);
    nominal <= grid_budget(total) && nominal_each <= padding_limit(corner_w.saturating_mul(corner_h).saturating_mul(cpp)) as u64
}

/// Decode all chunks of `info` into one buffer of `width × height × cpp` samples.
pub fn read_image(data: &[u8], info: &ImageInfo, order: ByteOrder, packing: Packing) -> Result<RawData> {
    let (w, h) = (info.width as usize, info.height as usize);
    let total = check_image(data, info)?;
    let cpp = info.samples_per_pixel as usize;
    let bits = info.bits() as u32;
    let float = info.sample_format == 3;
    let chunks = info.chunks(data.len() as u64);
    let planar = info.planar == 2 && cpp > 1;
    let ccpp = if planar { 1 } else { cpp };
    // The chunks are decoded and copied into the output in groups whose combined nominal size stays within
    // a few times the output buffer's: everything decoded at once would retain the whole image twice, and
    // a hostile tile table's chosen padding could stretch that much further (issue #1517). One group
    // still decodes in parallel; the grid order groups make, the copies stay disjoint.
    // The tile grid decides how much is decoded, whatever the file's bytes: the nominal sizes of all
    // the chunks stay within a few times the image (edge tiles pad it) before any is decoded.
    let nominal = chunks.iter().fold(0usize, |sum, c| sum.saturating_add(chunk_samples(c, ccpp)));
    if nominal > total.saturating_mul(4).saturating_add(1 << 24) {
        return Err(RawError::Corrupt("the tile grid is much larger than the image".into()));
    }
    let group_samples = (total / 4).max(1 << 20);
    let mut out_u16 = Vec::new();
    let mut out_f32 = Vec::new();
    // one chunk that is the whole image (a phone's single-strip DNG) is the image, without a copy
    if let [c] = chunks.as_slice()
        && (c.x, c.y, c.width as usize, c.height as usize, planar) == (0, 0, w, h, false)
    {
        // a chunk that cannot be decoded is not a partial image: the file stays preview-only
        let px = decode_chunk(data, info, c, order, packing, ccpp, bits, float)?;
        let at = Place { w, cpp, cw: w, ccpp, x0: 0, y0: 0, copy_w: w, copy_h: h, plane: None };
        return Ok(match px {
            ChunkPx::U16(v) if !float && v.len() == total => RawData::U16(v),
            ChunkPx::F32(v) if float && v.len() == total => RawData::F32(v),
            ChunkPx::U16(v) => {
                out_u16 = vec![0u16; total];
                at.copy(&v, &mut out_u16);
                if float { RawData::F32(vec![0f32; total]) } else { RawData::U16(out_u16) }
            }
            ChunkPx::F32(v) => {
                out_f32 = vec![0f32; total];
                at.copy(&v, &mut out_f32);
                if float { RawData::F32(out_f32) } else { RawData::U16(vec![0u16; total]) }
            }
        });
    }
    if float {
        out_f32 = vec![0f32; total];
    } else {
        out_u16 = vec![0u16; total];
    }
    let mut decode_from = 0usize;
    while decode_from < chunks.len() {
        let mut to = decode_from;
        let mut taken = 0usize;
        for (k, c) in chunks[decode_from..].iter().enumerate() {
            let n = chunk_samples(c, ccpp);
            if taken > 0 && taken.saturating_add(n) > group_samples {
                break;
            }
            taken = taken.saturating_add(n);
            to = decode_from + k + 1;
        }
        let decoded: Vec<Result<(Chunk, ChunkPx)>> =
            chunks[decode_from..to].par_iter().map(|c| decode_chunk(data, info, c, order, packing, ccpp, bits, float).map(|p| (*c, p))).collect();
        for r in decoded {
            // a chunk that cannot be decoded is not a partial image: the file stays preview-only
            let (c, px) = r?;
            let (cw, ch) = (c.width as usize, c.height as usize);
            let (x0, y0) = (c.x as usize, c.y as usize);
            if x0 >= w || y0 >= h {
                continue;
            }
            let at = Place { w, cpp, cw, ccpp, x0, y0, copy_w: cw.min(w - x0), copy_h: ch.min(h - y0), plane: planar.then_some(c.plane as usize) };
            match &px {
                ChunkPx::U16(v) => at.copy(v, &mut out_u16),
                ChunkPx::F32(v) => at.copy(v, &mut out_f32),
            }
        }
        decode_from = to;
    }
    Ok(if float { RawData::F32(out_f32) } else { RawData::U16(out_u16) })
}

/// Where a decoded chunk's samples go in the image (see [`read_image`]).
struct Place {
    w: usize,
    cpp: usize,
    cw: usize,
    ccpp: usize,
    x0: usize,
    y0: usize,
    copy_w: usize,
    copy_h: usize,
    /// The plane of a planar chunk (one sample per pixel).
    plane: Option<usize>,
}

impl Place {
    fn copy<T: Copy>(&self, v: &[T], out: &mut [T]) {
        for y in 0..self.copy_h {
            let src = y * self.cw * self.ccpp;
            let dst = ((self.y0 + y) * self.w + self.x0) * self.cpp;
            match self.plane {
                // interleaved: the row's samples in one copy, as far as the chunk has them
                None => {
                    let src = v.get(src..).unwrap_or_default();
                    let dst = out.get_mut(dst..).unwrap_or_default();
                    let n = (self.copy_w * self.ccpp).min(src.len()).min(dst.len());
                    dst[..n].copy_from_slice(&src[..n]);
                }
                Some(p) if p < self.cpp => {
                    for x in 0..self.copy_w {
                        if let (Some(o), Some(&s)) = (out.get_mut(dst + x * self.cpp + p), v.get(src + x)) {
                            *o = s;
                        }
                    }
                }
                Some(_) => {}
            }
        }
    }
}

/// Bytes that `n` samples take in a row of an uncompressed or inflated chunk, laid out as
/// [`unpack_chunk`] reads them: whole bytes or 16-bit words, or 32-bit words for `Words32Msb`.
fn packed_row_bytes(n: u64, bits: u32, packing: Packing, float: bool) -> u64 {
    if float {
        return n.saturating_mul(u64::from(bits.div_ceil(8)));
    }
    let bit_len = n.saturating_mul(u64::from(bits));
    match (bits, packing) {
        (8, _) => n,
        (16, _) | (_, Packing::Word16) => n.saturating_mul(2),
        (_, Packing::Msb | Packing::Lsb) => bit_len.div_ceil(8),
        (_, Packing::Words32Msb) => bit_len.div_ceil(32).saturating_mul(4),
    }
}

/// A chunk's nominal decoded size in samples (per plane, as the decoder builds it).
fn chunk_samples(c: &Chunk, ccpp: usize) -> usize {
    (c.width as usize).saturating_mul(c.height as usize).saturating_mul(ccpp)
}

/// Consecutive index ranges of `chunks` whose combined nominal samples (`ccpp` per pixel) stay within the group size
/// [`read_image`] uses for an image of `total` samples (at least one chunk per range). A decoder that holds its
/// decoded tiles until it copies them decodes one range at a time, so it holds a group's frames beside the output,
/// not the whole grid's (issues #1517, #2554).
pub(crate) fn decode_groups(chunks: &[Chunk], ccpp: usize, total: usize) -> Vec<std::ops::Range<usize>> {
    let budget = (total / 4).max(1 << 20);
    let mut groups = Vec::new();
    let (mut from, mut taken) = (0usize, 0usize);
    for (i, c) in chunks.iter().enumerate() {
        let n = chunk_samples(c, ccpp);
        if i > from && taken.saturating_add(n) > budget {
            groups.push(from..i);
            (from, taken) = (i, 0);
        }
        taken = taken.saturating_add(n);
    }
    if from < chunks.len() {
        groups.push(from..chunks.len());
    }
    groups
}

/// A chunk (a strip of uncompressed or packed data) that needs more than this many bytes must hold at least a
/// quarter of them ([`MIN_PRESENT_DIVISOR`]) to be decoded with its missing rows left black. Up to it the packed-NEF
/// reader salvages any truncation (a card pulled mid-write is still a picture); above it a few kilobytes naming
/// gigabytes of samples is not one: 256 MiB covers a 100 MP, 16-bit sensor. An uncompressed chunk of [`decode_chunk`]
/// has a floor of its own at every size: it must also hold one [`MIN_UNCOMPRESSED_DIVISOR`]th of what it needs.
pub(crate) const SALVAGE_FREE_BYTES: u64 = 256 << 20;
pub(crate) const MIN_PRESENT_DIVISOR: u64 = 4;
/// An uncompressed chunk of any size must hold at least this fraction of the bytes its samples need (issue #1512).
pub(crate) const MIN_UNCOMPRESSED_DIVISOR: u64 = 64;

/// Whether `present` bytes are too few of the `need`ed ones to salvage (see [`SALVAGE_FREE_BYTES`]).
pub(crate) fn truncated_beyond_salvage(present: u64, need: u64) -> bool {
    need > SALVAGE_FREE_BYTES && present.saturating_mul(MIN_PRESENT_DIVISOR) < need
}

/// Whether an uncompressed chunk holding `present` of the `need`ed bytes is too sparse to decode: under a
/// [`MIN_UNCOMPRESSED_DIVISOR`]th of them at any size, or (above [`SALVAGE_FREE_BYTES`]) under a quarter.
fn uncompressed_chunk_too_sparse(present: u64, need: u64) -> bool {
    present.saturating_mul(MIN_UNCOMPRESSED_DIVISOR) < need || truncated_beyond_salvage(present, need)
}

#[allow(clippy::too_many_arguments)]
fn decode_chunk(data: &[u8], info: &ImageInfo, c: &Chunk, order: ByteOrder, packing: Packing, cpp: usize, bits: u32, float: bool) -> Result<ChunkPx> {
    let src = chunk_bytes(data, c).ok_or_else(|| {
        RawError::Corrupt(format!(
            "image data chunk {} (at byte {}, {} long) lies past the end of the {}-byte file",
            c.index,
            c.offset,
            c.len,
            data.len()
        ))
    })?;
    let (cw, ch, vw, vh) = chunk_dims(info, c);
    let n = cw.checked_mul(ch).and_then(|v| v.checked_mul(cpp)).ok_or(RawError::Limit("chunk too large"))?;
    if n > MAX_SAMPLES {
        return Err(RawError::Limit("chunk too large"));
    }
    match info.compression {
        comp::NONE => {
            // uncompressed: missing rows are filled with zeros, but a chunk holding a small fraction of what its
            // samples need is no picture: refused before the nominal chunk is allocated (issue #1512). A big one
            // must hold a quarter: a sixty-fourth let a 32 MB file claim 2^30 samples and open as a black 2 GiB image.
            // what the decoder reads: whole rows in the file's own packing (16-bit words for 12-bit samples stored so)
            let need = packed_row_bytes(cw as u64 * cpp as u64, bits, packing, float).saturating_mul(ch as u64);
            if uncompressed_chunk_too_sparse(src.len() as u64, need) {
                return Err(RawError::Corrupt(format!(
                    "an uncompressed chunk of {n} samples needs {need} bytes and only {} are in the file",
                    src.len()
                )));
            }
            unpack_chunk(src, order, packing, cw, ch, cpp, bits, float, 1)
        }
        comp::JPEG => {
            // Blackmagic's lossy CinemaDNG DCT-codes (SOF0/SOF1, 12-bit) its tiles under this compression code too
            // A lossless frame may hold at most twice the tile's samples, with no floor: a 65,536-sample floor let each
            // of many tiny tiles decode (and keep) a frame far larger than the tile budget counts (adapted from
            // craft-libs #2232). DCT tiles keep the floor: they are padded to whole MCUs.
            let coding = jpeg_coding(src);
            let f = match coding {
                JpegCoding::Dct => dctjpeg::decode(src, n.saturating_mul(2).max(1 << 16))?,
                JpegCoding::Lossless => ljpeg::decode(src, n.saturating_mul(2))?,
            };
            let row = cw.saturating_mul(cpp);
            // A lossless frame is re-tiled by its sample count: writers code a CFA tile as two or four components of a
            // fraction of its width. A DCT frame states a picture, so it is re-tiled that way only when it holds
            // exactly the tile's samples and its rows divide the tile's (or the other way round), or when it is an edge
            // tile packed so (below); any other width is placed row by row, or the rows would shear.
            let width = f.width.saturating_mul(f.components).max(1);
            // An edge tile with several frame rows to a tile row may stop at the image's edge. It is taken as that when
            // the frame holds the rows inside the image and can't be a picture of them: narrower than they are, taller
            // than the tile, or of exactly their samples at a height that is not the tile's. A corner tile's frame that
            // reads both ways (in-image width, tile height) stays a picture, which is what the frame states.
            let packed_edge = row % width == 0
                && f.data.len() % row == 0
                && f.data.len() / row >= vh
                && (width < vw.saturating_mul(cpp) || f.height > ch || (f.data.len() / row == vh && f.height != ch));
            let raster =
                coding == JpegCoding::Lossless || width == row || (f.data.len() == n && (width % row == 0 || row % width == 0)) || packed_edge;
            let mut v = if raster {
                if f.data.len() < n {
                    // Some writers encode edge tiles smaller than nominal: accept a frame that covers the rows inside the image.
                    if f.data.is_empty() || f.data.len() % row != 0 || f.data.len() / row < vh {
                        return Err(RawError::Corrupt(format!("JPEG tile has {} samples, expected {n}", f.data.len())));
                    }
                }
                f.data
            } else {
                if width < vw.saturating_mul(cpp) || f.height < vh {
                    return Err(RawError::Corrupt(format!("JPEG tile is {width} samples by {}, expected {row} by {ch}", f.height)));
                }
                let mut v = vec![0u16; n];
                for (dst, src) in v.chunks_exact_mut(row).zip(f.data.chunks_exact(width)) {
                    let k = row.min(width);
                    dst[..k].copy_from_slice(&src[..k]);
                }
                v
            };
            v.resize(n, 0);
            // a larger frame's surplus is not kept: the tile holds what the decode budget counts for it
            v.shrink_to_fit();
            Ok(ChunkPx::U16(v))
        }
        comp::LOSSY_JPEG => {
            // lossy DNG: each chunk is a baseline (DCT) JPEG of 8-bit samples. Its frame is refused from the header
            // when it holds more than a few times the chunk rounded up to whole 16-pixel MCUs (a last strip may be
            // coded at the full RowsPerStrip, an image's only strip at a RowsPerStrip taller than the image), before
            // the output it declares is allocated (upstream issue #2560). The bound is the chunk's own rows, never the
            // whole image's: every strip of a tall image could otherwise declare a frame of about four images, and
            // many strips sharing one payload decode it each in parallel (adapted from craft-libs #1884).
            let mcu = |v: usize| v.div_ceil(16).saturating_mul(16);
            let rows = mcu(ch.max(info.chunk_size().1.min(info.height) as usize));
            let cap = mcu(cw).saturating_mul(rows).saturating_mul(LOSSY_FRAME_SLACK).saturating_mul(cpp.max(1));
            let (px, jw, jh, jc) = lossy_jpeg_limited(src, cpp, 1 << 16, Some(cap))?;
            let mut v = vec![0u16; n];
            for y in 0..ch.min(jh) {
                for x in 0..cw.min(jw) {
                    for k in 0..cpp {
                        v[(y * cw + x) * cpp + k] = px[(y * jw + x) * jc + k.min(jc - 1)] as u16;
                    }
                }
            }
            Ok(ChunkPx::U16(v))
        }
        comp::ADOBE_DEFLATE | comp::DEFLATE => {
            // row bytes in u64: a wrapping `cw · cpp · …` in usize could come out small on 32-bit targets and slip past the gate
            let row_bytes = packed_row_bytes(cw as u64 * cpp as u64, bits, packing, float);
            // the gate caps at MAX_SAMPLES (≤ 2^30), so the `usize` cast below is lossless on 32-bit targets too
            let inflate_len =
                crate::checked_pixel_count(row_bytes, ch as u64).ok_or_else(|| RawError::Corrupt("bad TIFF chunk dimensions".into()))?;
            // Deflate compresses at most about 1:1032, so a source this far under half of its
            // nominal length cannot reconstruct the chunk: refused before the nominal buffer is
            // inflated and predicted, which padding-only work would make gigabytes.
            // Nor may the nominal chunk be mostly padding outside the image (a tile far larger than the picture):
            // its allocation and predictor pass would be spent on samples nobody reads.
            if n > padding_limit(vw.saturating_mul(vh).saturating_mul(cpp)) {
                return Err(RawError::Limit("deflated chunk is mostly padding outside the image"));
            }
            if (src.len() as u64).saturating_mul(2048) < inflate_len {
                return Err(RawError::Corrupt(format!("a deflated chunk of {inflate_len} bytes is packed into only {} bytes", src.len())));
            }
            let raw = inflate(src, inflate_len as usize)?;
            // The stream has to reach the last row inside the image (edge strips may stop there);
            // it is laid out in nominal rows, so shorter is a truncated chunk, not a picture.
            let last = packed_row_bytes(vw as u64 * cpp as u64, bits, packing, float);
            let visible = row_bytes.saturating_mul(vh.saturating_sub(1) as u64).saturating_add(last);
            if (raw.len() as u64) < visible {
                return Err(RawError::Corrupt(format!(
                    "a deflated chunk holds {} bytes, fewer than the {visible} bytes its in-image samples span",
                    raw.len()
                )));
            }
            unpack_chunk(&raw, order, packing, cw, ch, cpp, bits, float, info.predictor)
        }
        comp::JPEG_XL => jxl_chunk(src, cw, ch, vw, vh, cpp, bits, float),
        other => Err(unsupported_compression(other)),
    }
}

/// The compression codes [`decode_chunk`] reads. The header probe ([`read_image_in`]) refuses every other code with the same
/// error the decode gives, so a file the decoder cannot read never probes as an editable raw. The list and `decode_chunk`'s
/// match are two statements of one fact: `every_listed_compression_has_a_decoder_and_no_other_does` runs every code through the
/// decoder and fails when they disagree either way.
pub(crate) fn compression_supported(compression: u16) -> bool {
    matches!(compression, comp::NONE | comp::JPEG | comp::LOSSY_JPEG | comp::ADOBE_DEFLATE | comp::DEFLATE | comp::JPEG_XL)
}

fn unsupported_compression(compression: u16) -> RawError {
    RawError::Unsupported(format!("TIFF compression {compression}"))
}

/// How many times a lossy chunk, rounded up to whole MCUs, its JPEG frame may hold.
const LOSSY_FRAME_SLACK: usize = 4;

/// A chunk's nominal size and the part of it inside the image (smaller for edge tiles).
fn chunk_dims(info: &ImageInfo, c: &Chunk) -> (usize, usize, usize, usize) {
    let (cw, ch) = (c.width as usize, c.height as usize);
    let vw = cw.min(info.width.saturating_sub(c.x) as usize);
    let vh = ch.min(info.height.saturating_sub(c.y) as usize);
    (cw, ch, vw, vh)
}

#[cfg(feature = "jxl")]
use crate::jxl::{check as jxl_chunk_check, decode as jxl_chunk};

#[cfg(not(feature = "jxl"))]
#[allow(clippy::too_many_arguments)]
fn jxl_chunk(_: &[u8], _: usize, _: usize, _: usize, _: usize, _: usize, _: u32, _: bool) -> Result<ChunkPx> {
    Err(RawError::Unsupported("JPEG XL DNG (built without the `jxl` feature)".into()))
}

#[cfg(not(feature = "jxl"))]
#[allow(clippy::too_many_arguments)]
fn jxl_chunk_check(src: &[u8], cw: usize, ch: usize, vw: usize, vh: usize, cpp: usize, bits: u32, float: bool) -> Result<()> {
    jxl_chunk(src, cw, ch, vw, vh, cpp, bits, float).map(|_| ())
}

/// How many times its in-image samples a deflated chunk's nominal size may reach (plus 1 Mi samples of slack):
/// edge tiles of real files are mostly inside the image.
const MAX_PADDING_FACTOR: usize = 32;

/// Decode one baseline JPEG chunk to 8-bit samples: (samples, width, height, channels), refused from
/// its header when it would decode to more than `max_samples` samples.
pub(crate) fn lossy_jpeg_limited(src: &[u8], cpp: usize, max_edge: usize, max_samples: Option<usize>) -> Result<(Vec<u8>, usize, usize, usize)> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let cs = if cpp == 1 { ColorSpace::Luma } else { ColorSpace::RGB };
    let opts = DecoderOptions::default().set_max_width(max_edge).set_max_height(max_edge).set_strict_mode(false).jpeg_set_out_colorspace(cs);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(src), opts);
    if let Some(limit) = max_samples {
        d.decode_headers().map_err(|e| RawError::Corrupt(format!("lossy JPEG header: {e}")))?;
        let header = d.info().ok_or_else(|| RawError::Corrupt("lossy JPEG without a header".into()))?;
        let count = usize::from(header.width).checked_mul(usize::from(header.height)).and_then(|n| n.checked_mul(cpp));
        if count.is_none_or(|n| n == 0 || n > limit) {
            return Err(RawError::Limit("JPEG preview too large"));
        }
    }
    let px = d.decode().map_err(|e| RawError::Corrupt(format!("lossy JPEG tile: {e}")))?;
    let info = d.info().ok_or_else(|| RawError::Corrupt("lossy JPEG tile without a header".into()))?;
    let (w, h) = (info.width as usize, info.height as usize);
    let c = if cpp == 1 { 1 } else { 3 };
    if w == 0 || h == 0 || crate::checked_samples(&[w, h, c]).is_ok_and(|n| px.len() < n) {
        return Err(RawError::Corrupt("lossy JPEG tile: short output".into()));
    }
    Ok((px, w, h, c))
}

#[allow(clippy::too_many_arguments)]
fn unpack_chunk(
    src: &[u8],
    order: ByteOrder,
    packing: Packing,
    cw: usize,
    ch: usize,
    cpp: usize,
    bits: u32,
    float: bool,
    predictor: u16,
) -> Result<ChunkPx> {
    let row_n = cw * cpp;
    let (factor, fp) = match predictor {
        1 => (0, false),
        2 => (1, false),
        3 => (1, true),
        34892 => (2, false),
        34893 => (4, false),
        34894 => (2, true),
        34895 => (4, true),
        p => return Err(RawError::Unsupported(format!("predictor {p}"))),
    };
    if float {
        let bp = bits.div_ceil(8) as usize;
        let row_bytes = row_n * bp;
        let mut out = vec![0f32; row_n * ch];
        let mut rowbuf = vec![0u8; row_bytes];
        for y in 0..ch {
            let s = src.get(y * row_bytes..).unwrap_or(&[]);
            let len = s.len().min(row_bytes);
            rowbuf[..len].copy_from_slice(&s[..len]);
            rowbuf[len..].fill(0);
            let big = if fp {
                undo_float_predictor(&mut rowbuf, row_n, bp, cpp * factor);
                true
            } else {
                if factor > 0 {
                    return Err(RawError::Unsupported("integer predictor on float data".into()));
                }
                order == ByteOrder::Big
            };
            for (i, o) in out[y * row_n..(y + 1) * row_n].iter_mut().enumerate() {
                let b = &rowbuf[i * bp..(i + 1) * bp];
                *o = match (bp, big) {
                    (2, true) => f16_to_f32(u16::from_be_bytes([b[0], b[1]])),
                    (2, false) => f16_to_f32(u16::from_le_bytes([b[0], b[1]])),
                    (3, true) => f24_to_f32(u32::from_be_bytes([0, b[0], b[1], b[2]])),
                    (3, false) => f24_to_f32(u32::from_le_bytes([b[0], b[1], b[2], 0])),
                    (4, true) => f32::from_be_bytes([b[0], b[1], b[2], b[3]]),
                    _ => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                };
            }
        }
        return Ok(ChunkPx::F32(out));
    }
    if fp {
        return Err(RawError::Unsupported("floating-point predictor on integer data".into()));
    }
    let mut out = vec![0u16; row_n * ch];
    let (row_bytes, kind) = match (bits, packing) {
        (8, _) => (row_n, 0),
        (16, _) | (_, Packing::Word16) => (row_n * 2, 1),
        (_, Packing::Msb) => ((row_n * bits as usize).div_ceil(8), 2),
        (_, Packing::Lsb) => ((row_n * bits as usize).div_ceil(8), 3),
        (_, Packing::Words32Msb) => ((row_n * bits as usize).div_ceil(32) * 4, 4),
    };
    if row_n == 0 {
        return Ok(ChunkPx::U16(out));
    }
    // rows are independent (the predictor runs along a row), so a single big chunk, a phone's or a Nikon's whole-image
    // strip, still unpacks on every core
    out.par_chunks_mut(row_n).enumerate().for_each(|(y, row)| {
        let s = y.checked_mul(row_bytes).and_then(|at| src.get(at..)).unwrap_or(&[]);
        let s = &s[..s.len().min(row_bytes)];
        match kind {
            0 => row.iter_mut().zip(s).for_each(|(o, &b)| *o = b as u16),
            1 => read_u16s(s, order, row),
            2 => unpack_msb(s, bits, row),
            4 => unpack_words32_msb(s, order, bits, row),
            _ => unpack_lsb(s, bits, row),
        }
        if factor > 0 {
            if bits == 8 {
                for i in cpp * factor..row.len() {
                    row[i] = (row[i] as u8).wrapping_add(row[i - cpp * factor] as u8) as u16;
                }
            } else {
                undo_diff_u16(row, cpp * factor);
                // packed samples store each difference modulo 2^bits: the sum wraps there too, not at 2^16, or a
                // negative step comes back 2^bits too high (adapted from craft-libs #1300). Samples in 16-bit words
                // keep the 16-bit wrap: their values may exceed the declared depth.
                if kind >= 2 && bits < 16 {
                    let mask = ((1u32 << bits) - 1) as u16;
                    row.iter_mut().for_each(|v| *v &= mask);
                }
            }
        }
    });
    Ok(ChunkPx::U16(out))
}

#[cfg(test)]
mod lossy_tests {
    use super::*;
    use lcc_tiff::image::Layout;

    /// 65 536 tiles all pointing at the same 256 bytes: the image's samples can't come from them,
    /// and nothing of its size is allocated to find that out.
    #[test]
    fn tiles_sharing_one_payload_count_its_bytes_once() {
        let file = vec![0u8; 8 + 256];
        let info = ImageInfo {
            width: 4096,
            height: 4096,
            bits_per_sample: vec![8],
            samples_per_pixel: 1,
            compression: comp::NONE,
            photometric: 34892,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Tiles { tile_width: 16, tile_height: 16 },
            offsets: vec![8; 65_536],
            byte_counts: vec![256; 65_536],
        };
        let err = check_image(&file, &info).unwrap_err().to_string();
        assert!(err.contains("cannot hold"), "{err}");
    }

    /// A lossy-DNG-style image: two 16×8 tiles, each a baseline JPEG, the right one cut short
    /// by the image edge.
    #[test]
    fn preview_jpeg_dimensions_are_checked_before_pixel_decode() {
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 100).encode(&[128; 8 * 8 * 3], 8, 8, jpeg_encoder::ColorType::Rgb).unwrap();
        let sof = jpeg.windows(2).position(|b| b == [0xff, 0xc0]).unwrap();
        jpeg[sof + 5..sof + 9].copy_from_slice(&[0xea, 0x60, 0xea, 0x60]);
        assert!(lossy_jpeg_limited(&jpeg, 3, 2048, Some(4 * 1024 * 1024 * 3)).is_err());
    }

    #[test]
    fn lossy_jpeg_tiles_decode() {
        let (tw, th) = (16usize, 8usize);
        let tile = |shade: u8| {
            let px: Vec<u8> = (0..tw * th).flat_map(|i| [shade, (i % tw * 15) as u8, 200]).collect();
            let mut out = Vec::new();
            jpeg_encoder::Encoder::new(&mut out, 100).encode(&px, tw as u16, th as u16, jpeg_encoder::ColorType::Rgb).unwrap();
            out
        };
        let (a, b) = (tile(40), tile(220));
        let mut file = vec![0u8; 8];
        let oa = file.len() as u64;
        file.extend_from_slice(&a);
        let ob = file.len() as u64;
        file.extend_from_slice(&b);
        let info = ImageInfo {
            width: 24,
            height: 8,
            bits_per_sample: vec![8, 8, 8],
            samples_per_pixel: 3,
            compression: comp::LOSSY_JPEG,
            photometric: 34892,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Tiles { tile_width: tw as u32, tile_height: th as u32 },
            offsets: vec![oa, ob],
            byte_counts: vec![a.len() as u64, b.len() as u64],
        };
        let RawData::U16(v) = read_image(&file, &info, ByteOrder::Little, Packing::Msb).unwrap() else { panic!("integer samples") };
        assert_eq!(v.len(), 24 * 8 * 3);
        let px = |x: usize, y: usize| &v[(y * 24 + x) * 3..(y * 24 + x) * 3 + 3];
        assert!((px(2, 3)[0] as i32 - 40).abs() <= 3 && (px(2, 3)[2] as i32 - 200).abs() <= 3, "{:?}", px(2, 3));
        assert!((px(20, 3)[0] as i32 - 220).abs() <= 3, "second tile: {:?}", px(20, 3));
        assert!((px(10, 5)[1] as i32 - 150).abs() <= 6, "green ramp: {:?}", px(10, 5));
    }

    /// A 16×8 lossy tile whose JPEG header declares a 4096×4096 frame is refused from that header, before the
    /// frame is allocated and decoded (upstream #2635); the same tile with its own header decodes.
    #[test]
    fn lossy_tile_declaring_more_than_its_tile_is_refused_from_its_header() {
        let px: Vec<u8> = (0..16 * 8).flat_map(|i| [40u8, (i % 16 * 15) as u8, 200]).collect();
        let mut tile = Vec::new();
        jpeg_encoder::Encoder::new(&mut tile, 100).encode(&px, 16, 8, jpeg_encoder::ColorType::Rgb).unwrap();
        let info = |len: usize| ImageInfo {
            width: 16,
            height: 8,
            bits_per_sample: vec![8, 8, 8],
            samples_per_pixel: 3,
            compression: comp::LOSSY_JPEG,
            photometric: 34892,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Tiles { tile_width: 16, tile_height: 8 },
            offsets: vec![0],
            byte_counts: vec![len as u64],
        };
        assert!(read_image(&tile, &info(tile.len()), ByteOrder::Little, Packing::Msb).is_ok());
        let sof = tile.windows(2).position(|m| m == [0xFF, 0xC0]).unwrap();
        tile[sof + 5..sof + 7].copy_from_slice(&4096u16.to_be_bytes());
        tile[sof + 7..sof + 9].copy_from_slice(&4096u16.to_be_bytes());
        let r = read_image(&tile, &info(tile.len()), ByteOrder::Little, Packing::Msb);
        assert!(matches!(r, Err(RawError::Limit(_))), "{:?}", r.map(|_| ()));
    }

    /// craft-libs #1884: a 64×64 RGB image in four 16-row lossy strips that all point at one JPEG of 64×200. Each
    /// strip's frame may hold a few times its own MCU-rounded rows, not a few times the whole image; the same layout
    /// with real 64×16 strips decodes.
    #[test]
    fn lossy_strips_are_bounded_by_their_own_rows() {
        let jpeg = |w: u16, h: u16| {
            let px: Vec<u8> = (0..usize::from(w) * usize::from(h)).flat_map(|i| [40u8, (i % 64 * 3) as u8, 200]).collect();
            let mut out = Vec::new();
            jpeg_encoder::Encoder::new(&mut out, 90).encode(&px, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
            out
        };
        let info = |offsets: Vec<u64>, counts: Vec<u64>| ImageInfo {
            width: 64,
            height: 64,
            bits_per_sample: vec![8, 8, 8],
            samples_per_pixel: 3,
            compression: comp::LOSSY_JPEG,
            photometric: 34892,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Strips { rows_per_strip: 16 },
            offsets,
            byte_counts: counts,
        };
        let tall = jpeg(64, 200);
        let r = read_image(&tall, &info(vec![0; 4], vec![tall.len() as u64; 4]), ByteOrder::Little, Packing::Msb);
        assert!(matches!(r, Err(RawError::Limit(_))), "{:?}", r.map(|_| ()));
        let strip = jpeg(64, 16);
        let mut file = Vec::new();
        let mut offsets = Vec::new();
        for _ in 0..4 {
            offsets.push(file.len() as u64);
            file.extend_from_slice(&strip);
        }
        let ok = read_image(&file, &info(offsets, vec![strip.len() as u64; 4]), ByteOrder::Little, Packing::Msb);
        assert!(matches!(ok, Ok(RawData::U16(ref v)) if v.len() == 64 * 64 * 3), "{:?}", ok.map(|_| ()));
    }

    fn strip_info(compression: u16, offsets: Vec<u64>, byte_counts: Vec<u64>) -> ImageInfo {
        ImageInfo {
            width: 4,
            height: 4,
            bits_per_sample: vec![8],
            samples_per_pixel: 1,
            compression,
            photometric: 1,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Strips { rows_per_strip: 2 },
            offsets,
            byte_counts,
        }
    }

    /// A missing strip or a strip that fails to decode is an error, not a black band in a "successful" image.
    /// A zero-sample `ImageInfo` (not reachable from a parsed TIFF) is "no samples", not "too large"; the cap itself is
    /// exact: `MAX_SAMPLES` passes the size check (and is then refused for missing data), one more is "too large".
    #[test]
    fn zero_samples_are_not_too_large() {
        let data = [0u8; 8];
        for (w, h, cpp) in [(0u32, 4u32, 1u16), (4, 0, 1), (4, 4, 0)] {
            let mut info = strip_info(comp::NONE, vec![0], vec![8]);
            (info.width, info.height, info.samples_per_pixel) = (w, h, cpp);
            assert!(matches!(check_image(&data, &info), Err(RawError::Corrupt(ref m)) if m.contains("no samples")), "{w}x{h}x{cpp}");
        }
        let mut info = strip_info(comp::NONE, vec![0], vec![8]);
        (info.width, info.height, info.samples_per_pixel) = (MAX_SAMPLES as u32 / 2, 2, 1);
        assert!(!matches!(check_image(&data, &info), Err(RawError::Limit(_))), "exactly the cap is not 'too large'");
        info.height = 3;
        assert_eq!(check_image(&data, &info), Err(RawError::Limit("image too large")), "one row over the cap");
    }

    #[test]
    fn missing_or_failed_chunks_are_errors() {
        let file = vec![9u8; 8 + 8];
        // both strips present
        let ok = strip_info(comp::NONE, vec![0, 8], vec![8, 8]);
        assert!(read_image(&file, &ok, ByteOrder::Little, Packing::Msb).is_ok());
        // the second strip has no offset
        let missing = strip_info(comp::NONE, vec![0], vec![8]);
        assert!(read_image(&file, &missing, ByteOrder::Little, Packing::Msb).is_err());
        // the header-only read rejects it too, as the full decode will
        assert!(read_image_in(crate::Mode::Header, &file, &missing, ByteOrder::Little, Packing::Msb).is_err());
        // the second strip starts past the end of the file
        let past_end = strip_info(comp::NONE, vec![0, 100], vec![8, 8]);
        let err = read_image(&file, &past_end, ByteOrder::Little, Packing::Msb).unwrap_err();
        // ...and the error names where the strip starts and how long the file is (the wording is free)
        assert!(matches!(&err, RawError::Corrupt(m) if m.contains("100") && m.contains("16")), "{err:?}");
    }

    /// A small image whose uncompressed tile claims to be enormous (2048 x 2048 nominal, a few bytes of data) is
    /// refused before that tile is allocated (issue #1512); an edge tile stored at its full nominal size decodes. (A
    /// tile larger still is refused by `check_image` before any decode: `tiles_far_larger_than_the_image_are_refused`.)
    #[test]
    fn a_huge_nominal_uncompressed_tile_with_little_data_is_refused() {
        let info = |tile: u32, bytes: u64| ImageInfo {
            width: 8,
            height: 8,
            bits_per_sample: vec![16],
            samples_per_pixel: 1,
            compression: comp::NONE,
            photometric: 32803,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Tiles { tile_width: tile, tile_height: tile },
            offsets: vec![0],
            byte_counts: vec![bytes],
        };
        let small = vec![1u8; 2 * 16 * 16];
        assert!(read_image(&small, &info(16, small.len() as u64), ByteOrder::Little, Packing::Msb).is_ok());
        let data = vec![1u8; 4096];
        assert!(matches!(read_image(&data, &info(2048, data.len() as u64), ByteOrder::Little, Packing::Msb), Err(RawError::Corrupt(_))));
    }

    /// One uncompressed strip that is the whole `w` × `h` image, `bits` deep, with `present` bytes of data.
    fn one_strip(w: u32, h: u32, bits: u16, present: usize) -> (Vec<u8>, ImageInfo) {
        let info = ImageInfo {
            width: w,
            height: h,
            bits_per_sample: vec![bits],
            samples_per_pixel: 1,
            compression: comp::NONE,
            photometric: 32803,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Strips { rows_per_strip: h },
            offsets: vec![0],
            byte_counts: vec![present as u64],
        };
        (vec![0u8; present], info)
    }

    /// The boundaries of [`uncompressed_chunk_too_sparse`]: a sixty-fourth at any size, a quarter above 256 MiB.
    #[test]
    fn the_uncompressed_sparseness_rule_is_exact_at_both_thresholds() {
        let free = SALVAGE_FREE_BYTES;
        // small chunks: only the sixty-fourth applies
        assert!(!uncompressed_chunk_too_sparse(1000 / 64 + 1, 1000), "just over a sixty-fourth");
        assert!(!uncompressed_chunk_too_sparse(15, 960), "exactly a sixty-fourth");
        assert!(uncompressed_chunk_too_sparse(14, 960), "one byte short of a sixty-fourth");
        // at the salvage ceiling a quarter is not needed, one byte over it is
        assert!(!uncompressed_chunk_too_sparse(free / 64, free), "256 MiB claimed, a sixty-fourth present");
        assert!(uncompressed_chunk_too_sparse(free / 64, free + 1), "one byte over the ceiling needs a quarter");
        // exactly a quarter above the ceiling is enough, one byte less is not
        let need = free + 4;
        assert!(!uncompressed_chunk_too_sparse(need / 4, need));
        assert!(uncompressed_chunk_too_sparse(need / 4 - 1, need));
    }

    /// Through the uncompressed decode (not only the pure rule): a strip claiming over 256 MiB that holds more than a
    /// sixty-fourth but under a quarter of it is refused before its samples are allocated. 16384 × 8200 16-bit samples
    /// are 268,697,600 bytes (256 MiB + 256 KiB); 8 MiB is over a sixty-fourth (4 MiB) and under a quarter (64 MiB).
    #[test]
    fn a_big_uncompressed_strip_that_is_mostly_missing_is_refused() {
        let (data, info) = one_strip(16384, 8200, 16, 8 << 20);
        let need = 16384u64 * 8200 * 2;
        assert!(need > SALVAGE_FREE_BYTES && (data.len() as u64) * MIN_UNCOMPRESSED_DIVISOR >= need, "fixture sits between the two rules");
        for packing in [Packing::Msb, Packing::Word16] {
            let e = read_image(&data, &info, ByteOrder::Little, packing);
            assert!(matches!(&e, Err(RawError::Corrupt(m)) if m.contains("an uncompressed chunk")), "{packing:?}: {:?}", e.map(|_| ()));
        }
        // the message gives the bytes the rule compared (what the samples need, what is there), not the sample count alone
        let e = read_image(&data, &info, ByteOrder::Little, Packing::Msb).unwrap_err().to_string();
        assert!(e.contains("needs 268697600 bytes") && e.contains("only 8388608 are in the file"), "{e}");
    }

    /// The quarter test counts the bytes the decoder reads: 12-bit samples stored in 16-bit words take two bytes each,
    /// not one and a half (V05). 16000 × 10000 of them are 305 MiB, but only 229 MiB by the packed-bit count, which is
    /// under the 256 MiB where the quarter rule starts; 10 MB present is over a sixty-fourth and under a quarter.
    #[test]
    fn the_quarter_rule_counts_sixteen_bit_words_for_twelve_bit_samples() {
        let (data, info) = one_strip(16000, 10000, 12, 10_000_000);
        let e = read_image(&data, &info, ByteOrder::Little, Packing::Word16);
        assert!(matches!(&e, Err(RawError::Corrupt(m)) if m.contains("an uncompressed chunk")), "{:?}", e.map(|_| ()));
    }

    /// A 16 × 16 image whose lossless-JPEG tile claims to be 16384 × 16384 (coded only as tall as the image, so the
    /// file is small) is refused before the tile is allocated, by the header check too (issue #2554); a 256 × 256
    /// tile on the same image, as a writer with a fixed tile size stores it, still decodes.
    #[test]
    fn tiles_far_larger_than_the_image_are_refused() {
        let read = |tile: u32, mode: crate::Mode| {
            let t = ljpeg::encode(&vec![300u16; tile as usize * 16], tile as usize, 16, 1, 12, 1, 0);
            let info = ImageInfo {
                width: 16,
                height: 16,
                bits_per_sample: vec![12],
                samples_per_pixel: 1,
                compression: comp::JPEG,
                photometric: 32803,
                planar: 1,
                predictor: 1,
                sample_format: 1,
                new_subfile_type: 0,
                layout: Layout::Tiles { tile_width: tile, tile_height: tile },
                offsets: vec![0],
                byte_counts: vec![t.len() as u64],
            };
            read_image_in(mode, &t, &info, ByteOrder::Little, Packing::Msb)
        };
        assert_eq!(read(256, crate::Mode::Full), Ok(RawData::U16(vec![300; 16 * 16])));
        for mode in [crate::Mode::Header, crate::Mode::Full] {
            assert!(matches!(read(16384, mode), Err(RawError::Limit(_))));
        }
    }

    /// A lossless-JPEG tile may be coded only as tall as the part inside the image, never shorter.
    #[test]
    fn short_lossless_jpeg_tiles_are_errors() {
        let tile = |rows: usize| ljpeg::encode(&vec![300u16; 8 * rows], 8, rows, 1, 12, 1, 0);
        let decode = |height: u32, rows: usize| {
            let t = tile(rows);
            let info = ImageInfo {
                width: 8,
                height,
                bits_per_sample: vec![12],
                samples_per_pixel: 1,
                compression: comp::JPEG,
                photometric: 32803,
                planar: 1,
                predictor: 1,
                sample_format: 1,
                new_subfile_type: 0,
                layout: Layout::Tiles { tile_width: 8, tile_height: 8 },
                offsets: vec![0],
                byte_counts: vec![t.len() as u64],
            };
            read_image(&t, &info, ByteOrder::Little, Packing::Msb)
        };
        // an edge tile coded at its in-image height, and a full tile
        assert_eq!(decode(6, 6), Ok(RawData::U16(vec![300; 8 * 6])));
        assert_eq!(decode(8, 8), Ok(RawData::U16(vec![300; 8 * 8])));
        // half of the visible rows are missing
        assert!(decode(8, 4).is_err());
    }

    /// A sample budget far above any real lossy tile or preview.
    const MAX_JPEG_SAMPLES: usize = 1 << 26;

    /// A lossy JPEG whose header alone claims more samples than any real tile or preview (here
    /// 40000 × 40000 × 3) is refused from the header, before the decoder allocates its output
    /// from the JPEG's own dimensions.
    #[test]
    fn an_oversized_lossy_jpeg_header_is_refused_before_decoding() {
        let mut j = vec![0xff, 0xd8]; // SOI
        // SOF0: precision 8, 40000 (0x9c40) x 40000, three components
        j.extend([0xff, 0xc0, 0x00, 0x11, 0x08, 0x9c, 0x40, 0x9c, 0x40, 0x03, 0x01, 0x22, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01]);
        // SOS with three components so header parsing completes normally, then EOI
        j.extend([0xff, 0xda, 0x00, 0x0c, 0x03, 0x01, 0x00, 0x02, 0x11, 0x00, 0x03, 0x11, 0x00, 0x00, 0x3f, 0x00, 0x00, 0xff, 0xd9]);
        let e = lossy_jpeg_limited(&j, 3, 1 << 16, Some(MAX_JPEG_SAMPLES)).unwrap_err();
        assert!(matches!(e, RawError::Corrupt(_) | RawError::Limit(_)), "{e:?}");
        // a header inside the budget passes the check (and then fails to decode only for lack of data)
        j[12..14].copy_from_slice(&1024u16.to_be_bytes());
        j[14..16].copy_from_slice(&1024u16.to_be_bytes());
        assert!(
            lossy_jpeg_limited(&j, 3, 1 << 16, Some(MAX_JPEG_SAMPLES)).is_ok()
                || matches!(lossy_jpeg_limited(&j, 3, 1 << 16, Some(MAX_JPEG_SAMPLES)), Err(RawError::Corrupt(_)))
        );
    }

    /// A lossy tile whose JPEG decodes far less than the nominal tile is fine: the rows the JPEG
    /// covers hold its pixels, the rest of the output stays zero (and the tile's intermediate buffer
    /// is sized by the JPEG, not by the nominal tile).
    #[test]
    fn a_small_lossy_jpeg_in_a_large_nominal_tile_decodes_with_zeros_below() {
        let px: Vec<u8> = (0..8 * 8).flat_map(|_| [30u8, 90, 150]).collect();
        let mut j = Vec::new();
        jpeg_encoder::Encoder::new(&mut j, 100).encode(&px, 8, 8, jpeg_encoder::ColorType::Rgb).unwrap();
        let info = ImageInfo {
            width: 16,
            height: 16,
            bits_per_sample: vec![8, 8, 8],
            samples_per_pixel: 3,
            compression: comp::LOSSY_JPEG,
            photometric: 34892,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Tiles { tile_width: 16, tile_height: 16 },
            offsets: vec![0],
            byte_counts: vec![j.len() as u64],
        };
        let RawData::U16(v) = read_image(&j, &info, ByteOrder::Little, Packing::Msb).unwrap() else { panic!("integer samples") };
        assert_eq!(v.len(), 16 * 16 * 3, "the output is the full nominal image");
        let px = |x: usize, y: usize| &v[(y * 16 + x) * 3..(y * 16 + x) * 3 + 3];
        assert!((px(3, 3)[0] as i32 - 30).abs() <= 3 && (px(3, 3)[2] as i32 - 150).abs() <= 3, "covered rows: {:?}", px(3, 3));
        assert!(px(3, 12).iter().all(|&s| s == 0), "rows below the JPEG stay zero: {:?}", px(3, 12));
    }

    /// A whole-image strip unpacks on every core (its rows are independent), and gives what a row-by-row read would:
    /// each row at its own offset, predictor sums per row, the rows a cut-off file lacks left zero.
    #[test]
    fn a_single_uncompressed_strip_unpacks_row_by_row_in_parallel() {
        let (w, h) = (40usize, 300usize);
        let sample = |x: usize, y: usize| ((y * 131 + x * 17 + x * y * 7) & 0xfff) as u16;
        let rows: Vec<Vec<u16>> = (0..h).map(|y| (0..w).map(|x| sample(x, y)).collect()).collect();
        let pack_row = |vals: &[u16]| -> Vec<u8> {
            vals.chunks(2).flat_map(|p| [(p[0] >> 4) as u8, (((p[0] & 0xf) << 4) | (p[1] >> 8)) as u8, p[1] as u8]).collect()
        };
        let info = |predictor: u16, bytes: usize| ImageInfo {
            width: w as u32,
            height: h as u32,
            bits_per_sample: vec![12],
            samples_per_pixel: 1,
            compression: 1,
            photometric: 32803,
            planar: 1,
            predictor,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Strips { rows_per_strip: h as u32 },
            offsets: vec![0],
            byte_counts: vec![bytes as u64],
        };
        let flat: Vec<u16> = rows.concat();
        let plain: Vec<u8> = rows.iter().flat_map(|r| pack_row(r)).collect();
        let read = |data: &[u8], predictor| read_image(data, &info(predictor, data.len()), ByteOrder::Little, Packing::Msb).unwrap();
        assert_eq!(read(&plain, 1), RawData::U16(flat.clone()));
        // horizontal differencing: each row stores its steps modulo 4096, starting again at every row
        let diffed: Vec<u8> = rows
            .iter()
            .flat_map(|r| {
                pack_row(&r.iter().enumerate().map(|(i, &v)| if i == 0 { v } else { v.wrapping_sub(r[i - 1]) & 0xfff }).collect::<Vec<_>>())
            })
            .collect();
        // (the predictor belongs to compressed data: a deflated strip, which is one chunk through the same row unpacker)
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&diffed, 6);
        let deflated = ImageInfo { compression: comp::ADOBE_DEFLATE, byte_counts: vec![zlib.len() as u64], ..info(2, 0) };
        assert_eq!(read_image(&zlib, &deflated, ByteOrder::Little, Packing::Msb).unwrap(), RawData::U16(flat.clone()));
        // a file cut inside row 150: the rows before it are whole, the rest are zero
        let row_bytes = plain.len() / h;
        let cut = &plain[..row_bytes * 150 + row_bytes / 2];
        let RawData::U16(got) = read_image(cut, &info(1, plain.len()), ByteOrder::Little, Packing::Msb).unwrap() else { panic!() };
        assert_eq!(&got[..w * 150], &flat[..w * 150]);
        assert!(got[w * 151..].iter().all(|&v| v == 0));
    }

    /// A deflated tile is refused when its packed bytes are too few for deflate to have produced
    /// the nominal chunk, or when the stream stops short of the rows inside the image; a fully
    /// covered flat tile still decodes.
    #[test]
    fn predictor_two_wraps_at_the_packed_bit_depth() {
        // craft-libs #1300: a 12-bit Msb-packed deflated strip with horizontal differencing; a falling row stores
        // its negative steps modulo 4096
        let row = [4000u16, 10, 3000, 5, 4095, 0, 1, 2];
        let diffs: Vec<u16> = row.iter().enumerate().map(|(i, &v)| if i == 0 { v } else { v.wrapping_sub(row[i - 1]) & 0xfff }).collect();
        let mut packed = Vec::new();
        for pair in diffs.chunks(2) {
            let (a, b) = (pair[0], pair[1]);
            packed.extend([(a >> 4) as u8, (((a & 0xf) << 4) | (b >> 8)) as u8, b as u8]);
        }
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&packed, 6);
        let info = ImageInfo {
            width: 8,
            height: 1,
            bits_per_sample: vec![12],
            samples_per_pixel: 1,
            compression: comp::ADOBE_DEFLATE,
            photometric: 32803,
            planar: 1,
            predictor: 2,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Strips { rows_per_strip: 1 },
            offsets: vec![0],
            byte_counts: vec![zlib.len() as u64],
        };
        assert_eq!(read_image(&zlib, &info, ByteOrder::Little, Packing::Msb).unwrap(), RawData::U16(row.to_vec()));
    }

    #[test]
    fn a_short_or_undercovering_deflated_tile_is_refused() {
        let info = |byte_counts: u64| ImageInfo {
            width: 512,
            height: 512,
            bits_per_sample: vec![16],
            samples_per_pixel: 1,
            compression: comp::ADOBE_DEFLATE,
            photometric: 32803,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Tiles { tile_width: 512, tile_height: 512 },
            offsets: vec![0],
            byte_counts: vec![byte_counts],
        };
        // a complete flat tile: 512 KiB of zeros compresses to a few hundred bytes (well within
        // deflate's packing bound) and inflates to every nominal byte the tile claims
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0u8; 512 * 512 * 2], 6);
        assert_eq!(read_image(&zlib, &info(zlib.len() as u64), ByteOrder::Little, Packing::Msb), Ok(RawData::U16(vec![0; 512 * 512])));
        // the same 1 KiB packed, but the stream claims a whole tile: a few hundred bytes cannot
        // reconstruct 512 KiB from a decoder that compresses no further than about 1:1032
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0u8; 1024], 6);
        assert!(matches!(read_image(&zlib, &info(512 * 512 * 2), ByteOrder::Little, Packing::Msb), Err(RawError::Corrupt(_))), "{zlib:?}");
        // 500 KiB of zeros compress to a stream within the packing bound and inflating to more
        // bytes than the in-image samples span, but 24 KiB short of the whole nominal tile:
        // refused as truncated rather than filled with the predictor's padding
        let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0u8; 500 * 1000], 6);
        assert!(matches!(read_image(&zlib, &info(zlib.len() as u64), ByteOrder::Little, Packing::Msb), Err(RawError::Corrupt(_))));
    }
}

#[cfg(test)]
mod budget_tests {
    use super::*;
    use lcc_tiff::image::Layout;
    use lcc_tiff::tags::photometric;

    /// craft-libs #2232: 1,024 tiles of 2×2 all pointing at one lossless JPEG of 128×128×4 samples. With a
    /// 65,536-sample floor on the decode limit each tile decoded and kept a frame of 65,536 samples that the decode
    /// grouping counted as 8 bytes; a tile may now decode at most twice its own samples.
    #[test]
    fn tiny_tiles_with_a_large_frame_are_refused() {
        let tile = ljpeg::encode(&vec![300u16; 128 * 128 * 4], 128, 128, 4, 12, 1, 0);
        let info = ImageInfo { bits_per_sample: vec![12], byte_counts: vec![tile.len() as u64; 1024], ..aliased(64, 64, 2, 0) };
        assert!(read_image(&tile, &info, ByteOrder::Little, Packing::Msb).is_err());
        // a frame of the tile's own size still decodes
        let fits = ljpeg::encode(&[300u16; 4], 2, 2, 1, 12, 1, 0);
        let info = ImageInfo { bits_per_sample: vec![12], byte_counts: vec![fits.len() as u64; 4], ..aliased(4, 4, 2, 0) };
        assert_eq!(read_image(&fits, &info, ByteOrder::Little, Packing::Msb).unwrap(), RawData::U16(vec![300; 4 * 4]));
    }

    /// `w`×`h` CFA image in `tile`×`tile` lossless-JPEG tiles that all point at the same `payload` bytes at offset 0.
    fn aliased(w: u32, h: u32, tile: u32, payload: u64) -> ImageInfo {
        let n = (w.div_ceil(tile) * h.div_ceil(tile)) as usize;
        ImageInfo {
            width: w,
            height: h,
            bits_per_sample: vec![14],
            samples_per_pixel: 1,
            compression: 7,
            photometric: photometric::CFA,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Tiles { tile_width: tile, tile_height: tile },
            offsets: vec![0; n],
            byte_counts: vec![payload; n],
        }
    }

    /// #2554: 16 tiles of 256×256 sharing one 1 KiB payload pass the generic 2048-samples-per-byte bound (1 Mi samples
    /// from 1 KiB) but no lossless JPEG holds that many samples in those bytes.
    #[test]
    fn lossless_jpeg_tiles_sharing_a_payload_are_refused() {
        let data = vec![0u8; 1024];
        let info = aliased(1024, 1024, 256, 1024);
        assert!(matches!(check_image(&data, &info), Err(RawError::Corrupt(_))));
        // the same grid declared as Deflate (~2000 samples per byte at most) still passes this check
        let deflate = ImageInfo { compression: 8, ..info };
        assert!(check_image(&data, &deflate).is_ok());
    }

    /// Tiles may share one payload (a writer storing identical tiles once): each reference decodes its payload in full,
    /// so 32 constant 256×256 lossless-JPEG tiles pointing at one tile's bytes decode (header check and full decode),
    /// though the shared bytes alone are far fewer than one bit per sample of the image.
    #[test]
    fn lossless_jpeg_tiles_sharing_a_real_tile_decode() {
        let tile = ljpeg::encode(&vec![300u16; 256 * 256], 256, 256, 1, 12, 1, 0);
        let info = ImageInfo { bits_per_sample: vec![12], byte_counts: vec![tile.len() as u64; 32], ..aliased(2048, 1024, 256, 0) };
        // one copy of the bytes holds fewer than 32 samples per byte of the whole grid: a unique-byte bound refused it
        assert!((tile.len() as u64) * 32 < 2048 * 1024, "{} bytes", tile.len());
        assert!(read_image_in(crate::Mode::Header, &tile, &info, ByteOrder::Little, Packing::Msb).is_ok());
        assert_eq!(read_image(&tile, &info, ByteOrder::Little, Packing::Msb), Ok(RawData::U16(vec![300; 2048 * 1024])));
    }

    /// The unique-byte bound still caps a large grid of tiles sharing a small payload: 256 tiles of 256×256 (16 Mi
    /// samples) referencing the same 8000 bytes pass the per-reference lossless-JPEG bound (2 MB referenced) but those
    /// 8000 bytes cannot hold 16 Mi samples, so nothing is reserved.
    #[test]
    fn a_huge_grid_sharing_a_small_payload_is_still_refused() {
        let data = vec![0u8; 8000];
        let info = aliased(4096, 4096, 256, 8000);
        for mode in [crate::Mode::Header, crate::Mode::Full] {
            let err = read_image_in(mode, &data, &info, ByteOrder::Little, Packing::Msb).unwrap_err();
            assert!(matches!(&err, RawError::Corrupt(m) if m.contains("8000 bytes of image data")), "{err:?}");
        }
    }

    /// #2554: tiled decoders decode the grid in groups of at most a quarter of the image (1 Mi samples at least),
    /// each group at least one chunk, covering every chunk once and in order.
    #[test]
    fn decode_groups_split_the_grid() {
        let info = aliased(4096, 4096, 512, 64);
        let chunks = info.chunks(64);
        assert_eq!(chunks.len(), 64);
        let groups = decode_groups(&chunks, 1, 4096 * 4096);
        // a quarter of 16 Mi samples is 4 Mi: 16 tiles of 256 Ki samples per group
        assert_eq!(groups.len(), 4);
        assert!(groups.iter().all(|g| g.len() == 16));
        assert_eq!(groups.first().map(|g| g.start), Some(0));
        assert!(groups.windows(2).all(|p| p[0].end == p[1].start));
        assert_eq!(groups.last().map(|g| g.end), Some(64));
        // a tile larger than the budget is still a group of its own
        let big = aliased(8192, 8192, 8192, 64);
        assert_eq!(decode_groups(&big.chunks(64), 1, 1 << 20), vec![0..1]);
    }
}

/// The per-byte plausibility numbers, pinned as literals (not through the constants, which a mutation would move with
/// them): what `check_image` allows a strip of `len` bytes to claim, and that real data fits under it.
#[cfg(test)]
mod per_byte_bound_tests {
    use super::*;
    use lcc_tiff::image::Layout;

    /// A one-row `total`-sample image of `bits`-bit samples in `compression`, holding `len` bytes of data (the checks
    /// count bytes: what is in them does not matter to them).
    fn strip(total: u32, bits: u16, compression: u16, len: usize) -> (Vec<u8>, ImageInfo) {
        let info = ImageInfo {
            width: total,
            height: 1,
            bits_per_sample: vec![bits],
            samples_per_pixel: 1,
            compression,
            photometric: 32803,
            planar: 1,
            predictor: 1,
            sample_format: 1,
            new_subfile_type: 0,
            layout: Layout::Strips { rows_per_strip: 1 },
            offsets: vec![0],
            byte_counts: vec![len as u64],
        };
        (vec![0u8; len], info)
    }

    fn refused(total: u32, bits: u16, compression: u16, len: usize, what: &str) -> bool {
        let (data, info) = strip(total, bits, compression, len);
        matches!(check_image(&data, &info), Err(RawError::Corrupt(m)) if m.contains(what))
    }

    fn accepted(total: u32, bits: u16, compression: u16, len: usize) -> bool {
        let (data, info) = strip(total, bits, compression, len);
        check_image(&data, &info).is_ok_and(|n| n == total as usize)
    }

    /// 2048 samples a byte of 8-bit data, whatever the coding (here Deflate): 1000 bytes hold 2,048,000, not one more.
    #[test]
    fn eight_bit_samples_may_be_2048_a_byte() {
        for compression in [comp::ADOBE_DEFLATE, comp::DEFLATE, comp::NONE] {
            assert!(accepted(2_048_000, 8, compression, 1000), "{compression}: at the bound");
            assert!(accepted(2_047_999, 8, compression, 1000), "{compression}: under it");
            assert!(refused(2_048_001, 8, compression, 1000, "bytes of image data cannot hold"), "{compression}: one over");
            assert!(refused(2_048_001 + 2048, 8, compression, 1000, "bytes of image data cannot hold"), "{compression}: a byte's worth over");
        }
        // 16-bit samples keep the constant (and a different byte count moves the bound in whole 2048s)
        assert!(accepted(2_048_000, 16, comp::ADOBE_DEFLATE, 1000) && refused(2_048_001, 16, comp::ADOBE_DEFLATE, 1000, "cannot hold"));
        assert!(accepted(2048 * 7, 8, comp::ADOBE_DEFLATE, 7) && refused(2048 * 7 + 1, 8, comp::ADOBE_DEFLATE, 7, "cannot hold"));
    }

    /// Samples of fewer bits are 8 / bits times as many to the byte: 1000 bytes hold 8 x 2048 1-bit samples, 4 x 2048 of
    /// 2 bits, 2 x 2048 of 3 or 4, and a whole 2048 for 5 to 8 bits.
    #[test]
    fn samples_of_fewer_bits_come_more_to_the_byte() {
        for (bits, per_byte) in [(1u16, 16_384u32), (2, 8192), (3, 4096), (4, 4096), (5, 2048), (7, 2048), (8, 2048), (12, 2048)] {
            let at = per_byte * 1000;
            assert!(accepted(at, bits, comp::ADOBE_DEFLATE, 1000), "{bits} bits: {per_byte} a byte");
            assert!(refused(at + 1, bits, comp::ADOBE_DEFLATE, 1000, "bytes of image data cannot hold"), "{bits} bits: one over");
        }
    }

    /// The bound refuses a hostile header, not a genuine strip: a blank 8-bit Deflate strip is about 1030 samples a byte
    /// (over 1024, so a bound of 1024 refuses it) and a blank 1-bit one about 8200 (over 2048, which refused it before
    /// the bound followed the bits).
    #[test]
    fn genuine_flat_deflate_strips_are_accepted() {
        let flat = |bits: u16, packed_bytes: usize, width: u32| {
            let zlib = miniz_oxide::deflate::compress_to_vec_zlib(&vec![0u8; packed_bytes], 6);
            let samples = packed_bytes as u64 * 8 / u64::from(bits);
            let (_, mut info) = strip(width, bits, comp::ADOBE_DEFLATE, zlib.len());
            info.height = (samples / u64::from(width)) as u32;
            info.layout = Layout::Strips { rows_per_strip: info.height };
            (zlib, info, samples)
        };
        // 4 MiB of zeros: 4,194,304 samples of 8 bits in a few thousand bytes
        let (zlib, info, samples) = flat(8, 4 << 20, 2048);
        let per_byte = samples / zlib.len() as u64;
        assert!((1025..2048).contains(&per_byte), "premise: {per_byte} samples a byte");
        assert_eq!(check_image(&zlib, &info), Ok(samples as usize));
        assert!(
            matches!(read_image(&zlib, &info, ByteOrder::Little, Packing::Msb), Ok(RawData::U16(v)) if v.len() == samples as usize && v.iter().all(|&s| s == 0))
        );
        // 1 bit a sample: 8 times as many
        let (zlib, info, samples) = flat(1, 4 << 20, 8192);
        let per_byte = samples / zlib.len() as u64;
        assert!((2049..16_384).contains(&per_byte), "premise: {per_byte} samples a byte");
        assert_eq!(check_image(&zlib, &info), Ok(samples as usize));
    }

    /// The whole-file bound never refuses what the frame reader accepts: whatever `ljpeg::check_entropy_holds` lets a
    /// frame of `e` entropy bytes claim, a file of those bytes plus the 33 a real frame's headers take at least (SOI,
    /// SOF, a Huffman table over 32 bytes by itself, SOS) holds in `check_image`, even as 4:2:0 YCbCr, whose tag-counted
    /// samples are twice the coded ones. Both sides are read from ljpeg's own constants and function, so changing
    /// ljpeg's allowance (or this file's headroom) alone fails here; the old literals stay pinned by
    /// `lossless_jpeg_may_be_32_samples_a_byte`.
    #[test]
    fn lossless_bound_never_refuses_what_ljpeg_accepts() {
        const HEADERS: usize = 33;
        // the premise: the largest claim ljpeg takes for `e` entropy bytes, found through the function itself
        let widest = |e: usize| {
            let entropy = vec![0u8; e];
            let claim = (ljpeg::ENTROPY_SAMPLES_PER_BYTE * e as u64 + ljpeg::ENTROPY_FREE_SAMPLES) as usize;
            assert!(ljpeg::check_entropy_holds(claim, &entropy).is_ok(), "{e}: ljpeg takes its own bound");
            assert!(ljpeg::check_entropy_holds(claim + 1, &entropy).is_err(), "{e}: and not one more");
            claim
        };
        for e in (0..=4096usize).chain([65_536, 1 << 20]) {
            let (file, coded) = ((e + HEADERS) as u64, widest(e) as u64);
            for (what, tag_samples) in [("coded samples", coded), ("4:2:0, twice as many tag-counted", coded * 2)] {
                assert!(
                    !crate::implausible_for_bytes(tag_samples, file, MAX_LOSSLESS_SAMPLES_PER_BYTE, 0),
                    "{e} entropy bytes, {what}: {tag_samples} samples refused in a file of {file} bytes"
                );
            }
        }
        // through `check_image` itself, at a few sizes
        for e in [0usize, 1, 31, 100, 5000] {
            let total = widest(e) * 2;
            assert!(accepted(total as u32, 14, 7, e + HEADERS), "{e} entropy bytes through check_image");
        }
    }

    /// 32 samples a referenced byte of lossless JPEG (compression 7): 1000 bytes hold 32,000, not one more, and the
    /// unique-byte bound (2048) is not what decides it.
    #[test]
    fn lossless_jpeg_may_be_32_samples_a_byte() {
        assert!(accepted(32_000, 14, 7, 1000), "at the bound");
        assert!(accepted(31_999, 14, 7, 1000), "under it");
        assert!(refused(32_001, 14, 7, 1000, "bytes of lossless JPEG data cannot hold"), "one over");
        assert!(accepted(32 * 3, 14, 7, 3) && refused(32 * 3 + 1, 14, 7, 3, "lossless JPEG"));
        // a genuine flat tile (one bit a sample, headers on top: 7 a byte) is far inside it
        let tile = ljpeg::encode(&vec![300u16; 256 * 256], 256, 256, 1, 14, 1, 0);
        let (_, mut info) = strip(256 * 256, 14, 7, tile.len());
        (info.width, info.height, info.layout) = (256, 256, Layout::Tiles { tile_width: 256, tile_height: 256 });
        assert_eq!(check_image(&tile, &info), Ok(256 * 256));
        assert!((6..=8).contains(&((256 * 256) / tile.len())), "premise: a flat tile is {} a byte", (256 * 256) / tile.len());
    }
}

/// The one lossless-or-DCT rule for a compression-7 chunk ([`jpeg_coding`], [`check_jpeg_frame`]).
#[cfg(test)]
mod jpeg_coding_tests {
    use super::*;

    /// SOI + one SOF segment (`marker`: 0xC0 = baseline DCT, 0xC3 = lossless) of a 8 x 8 image with one component
    /// sampled `sampling` (0x11 = full resolution) at `precision` bits; no scan, no tables.
    fn frame(marker: u8, precision: u8, sampling: u8) -> Vec<u8> {
        vec![0xff, 0xd8, 0xff, marker, 0, 11, precision, 0, 8, 0, 8, 1, 1, sampling, 0]
    }

    #[test]
    fn a_dct_frame_and_a_lossless_one_are_told_apart() {
        assert_eq!(jpeg_coding(&frame(0xc0, 8, 0x11)), JpegCoding::Dct, "baseline DCT");
        assert_eq!(jpeg_coding(&frame(0xc1, 12, 0x11)), JpegCoding::Dct, "extended sequential DCT");
        assert_eq!(jpeg_coding(&frame(0xc3, 16, 0x11)), JpegCoding::Lossless, "lossless");
        assert_eq!(jpeg_coding(&ljpeg::encode(&[300u16; 16], 4, 4, 1, 14, 1, 0)), JpegCoding::Lossless);
        assert_eq!(jpeg_coding(b"not a jpeg"), JpegCoding::Lossless, "no frame at all is left to the lossless decoder to refuse");
    }

    /// The frame check is the DCT reader's for a DCT stream and the lossless reader's for the rest: a layout only one of
    /// them rejects is rejected through this function whichever way it is reached.
    #[test]
    fn the_frame_check_asks_the_reader_of_that_coding() {
        assert!(check_jpeg_frame(&frame(0xc0, 8, 0x11)).is_ok());
        assert!(matches!(check_jpeg_frame(&frame(0xc0, 8, 0x22)), Err(RawError::Unsupported(_))), "subsampled DCT");
        assert!(matches!(check_jpeg_frame(&frame(0xc0, 10, 0x11)), Err(RawError::Unsupported(_))), "10-bit DCT");
        assert!(check_jpeg_frame(&ljpeg::encode(&[300u16; 16], 4, 4, 1, 14, 1, 0)).is_ok());
        assert!(check_jpeg_frame(b"not a jpeg").is_err());
    }

    /// A DCT tile is placed by the width of its frame, not by counting samples: a frame wider than the tile (or an
    /// edge tile coded at its in-image width) must not shear the rows. A frame of exactly the tile's samples in
    /// another shape that divides the tile's rows stays a raster packing, as for lossless tiles.
    #[test]
    fn a_dct_tile_is_placed_row_by_row() {
        // (image width, frame width, frame height) over one 16 × 16 tile
        for (what, iw, fw, fh) in
            [("wider than the tile", 16, 24, 16), ("edge tile at its in-image width", 8, 8, 16), ("packed two to a row", 16, 8, 32)]
        {
            let px: Vec<u16> = (0..fw * fh).map(|i| (200 + (i % fw) * 40 + (i / fw) * 100) as u16).collect();
            let jpg = dctjpeg::tests::encode(&px, fw, fh, 12, 1, 0);
            let info = ImageInfo {
                width: iw as u32,
                height: 16,
                bits_per_sample: vec![12],
                samples_per_pixel: 1,
                compression: comp::JPEG,
                photometric: lcc_tiff::tags::photometric::CFA,
                planar: 1,
                predictor: 1,
                sample_format: 1,
                new_subfile_type: 0,
                layout: lcc_tiff::image::Layout::Tiles { tile_width: 16, tile_height: 16 },
                offsets: vec![0],
                byte_counts: vec![jpg.len() as u64],
            };
            let chunk = info.chunks(jpg.len() as u64)[0];
            let ChunkPx::U16(out) =
                decode_chunk(&jpg, &info, &chunk, ByteOrder::Little, Packing::Msb, 1, 12, false).unwrap_or_else(|e| panic!("{what}: {e}"))
            else {
                panic!("{what}: not integer samples")
            };
            assert_eq!(out.len(), 256, "{what}");
            let packed = fw * fh == 256 && fw < 16;
            for y in 0..16 {
                for x in 0..iw {
                    let at = y * 16 + x;
                    let want = if packed { px[at] } else { px[y * fw + x] };
                    assert!(out[at].abs_diff(want) <= 4, "{what}: ({x}, {y}) is {}, not {want}", out[at]);
                }
            }
        }
    }

    /// An edge tile packed two frame rows to a tile row may be coded only as far as the image goes (it then holds fewer
    /// samples than the tile). It is read as the raster it is, not placed row by row, which would shear it; a frame that
    /// is a picture of the in-image part stays one.
    #[test]
    fn a_dct_edge_tile_cut_at_the_image_edge_is_not_sheared() {
        // (in-image width, in-image height, frame width, frame height, packed) of one 16 × 16 tile
        for (what, iw, ih, fw, fh, packed) in [
            ("wider than the frame", 16, 12, 8, 24, true),
            ("one column wider than the frame", 9, 12, 8, 24, true),
            ("as wide as the frame, taller than the tile", 8, 12, 8, 24, true),
            ("narrower than the frame", 6, 12, 8, 24, true),
            ("a row past the image, taller than the tile", 6, 8, 8, 18, true),
            ("a corner of exactly its rows", 8, 6, 8, 12, true),
            ("exactly its rows at the tile's height, wider than the frame", 16, 8, 8, 16, true),
            ("a picture at the in-image width, shorter than the image", 8, 12, 8, 16, false),
            ("a picture at the in-image width, taller than the image", 8, 6, 8, 16, false),
            ("reads both ways", 8, 8, 8, 16, false),
        ] {
            let px: Vec<u16> = (0..fw * fh).map(|i| (200 + (i % fw) * 40 + (i / fw) * 100) as u16).collect();
            let jpg = dctjpeg::tests::encode(&px, fw, fh, 12, 1, 0);
            let info = ImageInfo {
                width: iw as u32,
                height: ih as u32,
                bits_per_sample: vec![12],
                samples_per_pixel: 1,
                compression: comp::JPEG,
                photometric: lcc_tiff::tags::photometric::CFA,
                planar: 1,
                predictor: 1,
                sample_format: 1,
                new_subfile_type: 0,
                layout: lcc_tiff::image::Layout::Tiles { tile_width: 16, tile_height: 16 },
                offsets: vec![0],
                byte_counts: vec![jpg.len() as u64],
            };
            let chunk = info.chunks(jpg.len() as u64)[0];
            let ChunkPx::U16(out) =
                decode_chunk(&jpg, &info, &chunk, ByteOrder::Little, Packing::Msb, 1, 12, false).unwrap_or_else(|e| panic!("{what}: {e}"))
            else {
                panic!("{what}: not integer samples")
            };
            for y in 0..ih {
                for x in 0..iw {
                    let at = y * 16 + x;
                    let want = if packed { px[at] } else { px[y * fw + x] };
                    assert!(out[at].abs_diff(want) <= 4, "{what}: ({x}, {y}) is {}, not {want}", out[at]);
                }
            }
        }
    }
}

/// The compression list the header probe and the decoder share ([`compression_supported`]).
#[cfg(test)]
mod compression_list_tests {
    use super::*;
    use lcc_tiff::image::Layout;
    use lcc_tiff::tags::photometric;

    /// Every one of the 65,536 compression codes goes through `decode_chunk`: it answers "unsupported compression" for a
    /// code exactly when the list says unsupported, so a listed code without a decoder, or a decoder arm without a list
    /// entry, fails here. The list itself is pinned as literals.
    #[test]
    fn every_listed_compression_has_a_decoder_and_no_other_does() {
        let data = vec![0u8; 64];
        let mut listed = Vec::new();
        for c in 0..=u16::MAX {
            let info = ImageInfo {
                width: 4,
                height: 4,
                bits_per_sample: vec![16],
                samples_per_pixel: 1,
                compression: c,
                photometric: photometric::CFA,
                planar: 1,
                predictor: 1,
                sample_format: 1,
                new_subfile_type: 0,
                layout: Layout::Strips { rows_per_strip: 4 },
                offsets: vec![0],
                byte_counts: vec![32],
            };
            let chunk = info.chunks(data.len() as u64)[0];
            let refused = matches!(
                decode_chunk(&data, &info, &chunk, ByteOrder::Little, Packing::Msb, 1, 16, false),
                Err(e) if e.to_string() == unsupported_compression(c).to_string()
            );
            assert_eq!(refused, !compression_supported(c), "compression {c}");
            if compression_supported(c) {
                listed.push(c);
            }
        }
        assert_eq!(listed, vec![1, 7, 8, 32946, 34892, 52546], "none, JPEG, Adobe Deflate, Deflate, lossy JPEG, JPEG XL");
    }
}
