//! Nikon High Efficiency / HE★, the four-component JPEG XS-derived NEF profile.
//!
//! Original adapter around `oxideav-jpegxs` (MIT, pure Rust). Header layout, band/packet order and
//! reconstruction were checked against camera files and independently decoded mosaics. Nikon uses
//! half-resolution component grids, per-component decomposition in CDT, long packet headers, and
//! horizontal-before-vertical inverse lifting. See `docs/nikon-he.md` for provenance and limits.

use crate::{RawError, Result, check_samples_fit_bytes, checked_nonzero_samples};
use oxideav_jpegxs::entropy::packet_body::PrecinctState;
use oxideav_jpegxs::entropy::{self, BandGeometry, PacketEntry, PacketLayout, PrecinctGeometry, PrecinctTop};

const BANDS: usize = 25;
/// The narrowest picture the profile's five horizontal wavelet levels are defined for, and the grid of rows a precinct
/// covers (two rows of each half-resolution component, i.e. four of the picture).
const MIN_WIDTH: usize = 64;
const PRECINCT_ROWS: usize = 4;
/// The most samples a codestream byte is allowed to claim. Every group of four coefficients carries a bitplane count
/// (coded per group, or per run of groups), so even a flat picture costs a fraction of a bit a sample; 64 samples to
/// the byte (an eighth of a bit each) is far below that and below any real file. A header that names a bigger
/// picture than its bytes could code must not make [`decode`] reserve buffers of the size it names from a few
/// kilobytes of headers (NEFDNG-13). A bound, not a rate: it refuses only what no codestream can be.
const MAX_SAMPLES_PER_BYTE: u64 = 64;
/// The most pixels a High Efficiency picture may have (64 Mi; the largest Nikon body writing the format has 45.7 MP). The
/// shared [`crate::MAX_SAMPLES`] bounds buffers of `u16`, but [`decode`] builds its bands, planes and output as `i32` with
/// plain allocations that abort when they fail, and a header may name a picture far larger than the 64 samples a byte
/// bound lets a small strip carry: at 2^30 samples a 16 MiB strip would make it reserve several GiB. That ceiling was
/// 64 Mi pixels until NEFDNG-13 replaced it with the shared one; this restores it, so such a header is a limit error
/// from [`probe`] and [`decode`] before anything is allocated.
const MAX_PIXELS: usize = 64 * 1024 * 1024;
const _: () = assert!(MAX_PIXELS <= crate::MAX_SAMPLES);
/// The layout of a precinct as the entropy decoder reads it: a 12-byte header (`Lprc`, `Q`, `R`, the predictor
/// modes, `Fs` flags: `fixture` writes these fields), then eight packets (two precinct lines of four components,
/// [`geometry`]) of at least their seven-byte long header each. A slice starts with a six-byte marker segment and the
/// codestream ends with a two-byte marker.
const PRECINCT_HEADER_BYTES: usize = 12;
const PACKET_HEADER_BYTES: usize = 7;
const PACKETS_PER_PRECINCT: usize = 8;
const SLICE_MARKER_BYTES: usize = 6;
const END_MARKER_BYTES: usize = 2;
pub(super) const MAGIC: [u8; 4] = [0xff, 0x10, 0xff, 0x50];

fn corrupt(why: impl std::fmt::Display) -> RawError {
    RawError::Corrupt(format!("Nikon High Efficiency NEF: {why}"))
}

fn unsupported(why: &str) -> RawError {
    RawError::Unsupported(format!("Nikon High Efficiency NEF ({why})"))
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (value, rest) = self.rest.split_at_checked(n).ok_or_else(|| corrupt("truncated codestream"))?;
        self.rest = rest;
        Ok(value)
    }

    fn marker(&mut self, marker: [u8; 2]) -> Result<&'a [u8]> {
        if self.take(2)? != marker {
            return Err(corrupt(format!("expected marker {:02x}{:02x}", marker[0], marker[1])));
        }
        let len = self.take(2)?;
        let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
        self.take(len.checked_sub(2).ok_or_else(|| corrupt("invalid marker length"))?)
    }
}

#[derive(Clone, Copy)]
struct Transfer {
    black: u16,
    gain: u32,
    pivot: u16,
}

impl Transfer {
    /// Integer transfer rule documented by RdWing (2026-09-11); round the Q16 gain half up,
    /// then square. The final bias incorporates both rounding stages of the 14-bit output.
    fn apply(self, value: i32) -> u16 {
        let d = (i64::from(value) + 32768).clamp(0, 65535) - i64::from(self.pivot);
        let q = if d < 0 {
            -d * d
        } else {
            let t = (d * i64::from(self.gain) + 32768) >> 16;
            t * t
        };
        (i64::from(self.black) + ((q + 163840) >> 18)).clamp(0, 16383) as u16
    }
}

struct Header {
    slice_height: usize,
    weights: [(u8, u8); BANDS],
    transfer: Transfer,
}

fn header(reader: &mut Reader<'_>, length: usize, width: usize, height: usize) -> Result<Header> {
    if reader.take(2)? != [0xff, 0x10] {
        return Err(corrupt("missing start marker"));
    }
    let cap = reader.marker([0xff, 0x50])?;
    if cap != b"CONTACT_INTOPIX_\xef\xc0\0\0\0\0\0\0\0\0\0\0\0\0\0\0" {
        return Err(unsupported("unrecognized capabilities"));
    }
    let pih: &[u8; 37] = reader.marker([0xff, 0x12])?.try_into().map_err(|_| unsupported("unrecognized picture header"))?;
    let declared = u32::from_be_bytes([pih[0], pih[1], pih[2], pih[3]]) as usize;
    if declared != length {
        return Err(corrupt("codestream length disagrees with the NEF strip"));
    }
    let w = usize::from(u16::from_be_bytes([pih[8], pih[9]]));
    let h = usize::from(u16::from_be_bytes([pih[10], pih[11]]));
    if (w, h) != (width, height) {
        return Err(corrupt("codestream dimensions disagree with the NEF IFD"));
    }
    let slice_height = usize::from(u16::from_be_bytes([pih[14], pih[15]]));
    if slice_height == 0 {
        return Err(corrupt("zero slice height"));
    }
    // Nc=4, Ng=4, Ss=8, Bw=18, Fq=4, Br=4, Ppoc=1, NLx=5, NLy=1,
    // uniform quantization, separate signs. Cw=0 means a single precinct column.
    if pih[4..8] != [0; 4] || pih[12..14] != [0; 2] || pih[16..24] != [4, 4, 8, 18, 0x44, 0x10, 0x51, 0x14] {
        return Err(unsupported("unrecognized coding profile"));
    }
    let tail = &pih[24..];
    // Only the independently verified transfer fields may vary. Other vendor fields encode
    // gains/transform choices whose meanings are not yet established here: fail explicitly.
    if tail[0..3] != [0x50, 0x88, 0x70] || tail[3] & 0xf0 != 0x80 || tail[5..7] != [0x15, 0x23] || tail[7] & 0xfc != 0xd0 || tail[12] != 7 {
        return Err(unsupported("unrecognized vendor transform parameters"));
    }
    let transfer = Transfer {
        black: (u16::from(tail[3] & 15) << 8) | u16::from(tail[4]),
        gain: (u32::from(tail[7] & 3) << 16) | (u32::from(tail[8]) << 8) | u32::from(tail[9]),
        pivot: u16::from_be_bytes([tail[10], tail[11]]),
    };
    if reader.marker([0xff, 0x13])? != [14, 0x11, 0x51, 14, 0x11, 0x51, 14, 0x11, 0, 14, 0x11, 0x51] {
        return Err(unsupported("unrecognized component decomposition"));
    }
    let wgt = reader.marker([0xff, 0x14])?;
    if wgt.len() != 2 * BANDS {
        return Err(corrupt("expected 25 band weights"));
    }
    let mut weights = [(0, 0); BANDS];
    let mut priorities = 0u32;
    for (dst, pair) in weights.iter_mut().zip(wgt.as_chunks::<2>().0) {
        let (gain, priority) = (pair[0], pair[1]);
        if gain > 15 || priority >= BANDS as u8 || priorities & (1 << priority) != 0 {
            return Err(corrupt("invalid band gain or priority"));
        }
        priorities |= 1 << priority;
        *dst = (gain, priority);
    }
    Ok(Header { slice_height, weights, transfer })
}

/// Codestream band index -> (component, horizontal/vertical filter index).
/// The first precinct line carries each component's horizontal bands; the second carries
/// vertical detail. Component 2 bypasses the wavelet and has a sample row on both lines.
fn band_map() -> Vec<(usize, usize)> {
    (0..4)
        .flat_map(|c| (0..if c == 2 { 1 } else { 6 }).map(move |b| (c, b)))
        .chain([0, 1, 3].into_iter().flat_map(|c| (6..8).map(move |b| (c, b))))
        .collect()
}

fn geometry(width: usize, weights: &[(u8, u8); BANDS]) -> (PrecinctGeometry, Vec<PacketLayout>) {
    let widths = [
        width.div_ceil(32),
        width.div_ceil(16) / 2,
        width.div_ceil(8) / 2,
        width.div_ceil(4) / 2,
        width.div_ceil(2) / 2,
        width / 2,
        width.div_ceil(2),
        width / 2,
    ];
    let map = band_map();
    let bands = map
        .iter()
        .zip(weights)
        .map(|(&(c, b), &(gain, priority))| BandGeometry {
            wpb: if c == 2 { width as u32 } else { widths[b] as u32 },
            gain,
            priority,
            l0: 0,
            l1: if c == 2 { 2 } else { 1 },
            exists: true,
        })
        .collect();
    let mut packets = Vec::with_capacity(8);
    for line in 0..2 {
        for c in 0..4 {
            let entries = map
                .iter()
                .enumerate()
                .filter(|(_, (cc, b))| *cc == c && (c == 2 || ((*b < 6) == (line == 0))))
                .map(|(band, _)| PacketEntry { band: band as u16, line: if c == 2 { line } else { 0 } })
                .collect();
            packets.push(PacketLayout { entries });
        }
    }
    // Nikon always writes the seven-byte packet header, even with PIH Lh=0.
    (PrecinctGeometry { bands, ng: 4, ss: 8, br: 4, fs: 1, rm: 0, rl: 0, lh: 1, short_packet_header: false }, packets)
}

/// The shortest data a codestream of `height` picture rows and `slice_height` precincts a slice can have after its
/// headers: every precinct's header and eight packet headers, every slice's marker, and the end marker. Anything
/// shorter is refused before image-sized storage is reserved.
fn shortest_data(height: usize, slice_height: usize) -> usize {
    let precincts = height / PRECINCT_ROWS;
    let per_precinct = PRECINCT_HEADER_BYTES + PACKETS_PER_PRECINCT * PACKET_HEADER_BYTES;
    precincts
        .saturating_mul(per_precinct)
        .saturating_add(precincts.div_ceil(slice_height.max(1)).saturating_mul(SLICE_MARKER_BYTES))
        .saturating_add(END_MARKER_BYTES)
}

/// The sample count of a `width × height` picture the profile can hold, or why not: over the shared sample cap or
/// [`MAX_PIXELS`] is `Limit` and a zero-sized picture the shared no-samples error; anything but a 14-bit picture with an even width of at
/// least [`MIN_WIDTH`] and a height that is a multiple of four (so at least four) is unsupported.
fn dimensions(width: usize, height: usize, bits: u32) -> Result<usize> {
    let count = checked_nonzero_samples(&[width, height])?;
    if count > MAX_PIXELS {
        return Err(RawError::Limit("image too large"));
    }
    if bits != 14 || width < MIN_WIDTH || !width.is_multiple_of(2) || !height.is_multiple_of(PRECINCT_ROWS) {
        return Err(unsupported("requires a 14-bit image with even width >= 64 and height divisible by four"));
    }
    Ok(count)
}

/// What [`preflight`] has established about a codestream: its parsed headers, the data after them and the sample count.
struct Preflight<'a> {
    header: Header,
    reader: Reader<'a>,
    count: usize,
}

/// Every check that does not need the entropy-coded data, in one place for [`probe`] and [`decode`] (so they cannot
/// disagree on what a valid header is, issue #1304): the picture's dimensions, the headers against them, whether the
/// strip could hold that many samples at all, and whether it is long enough for the precincts it declares.
fn preflight(bytes: &[u8], width: usize, height: usize, bits: u32) -> Result<Preflight<'_>> {
    let count = dimensions(width, height, bits)?;
    let mut reader = Reader { rest: bytes };
    let header = header(&mut reader, bytes.len(), width, height)?;
    check_samples_fit_bytes(count as u64, bytes.len() as u64, MAX_SAMPLES_PER_BYTE, 0, || {
        corrupt(format!("{} bytes of codestream for {width}x{height} pixels", bytes.len()))
    })?;
    // Reject implausibly short input before reserving image-sized storage.
    if reader.rest.len() < shortest_data(height, header.slice_height) {
        return Err(corrupt("insufficient data for the declared dimensions"));
    }
    Ok(Preflight { header, reader, count })
}

/// Validate a codestream's headers and return its encoded black level without decoding any samples: the header
/// probe of a High Efficiency NEF (issue #1304). It is [`preflight`], the same function [`decode`] starts with, so a
/// strip the probe accepts fails in [`decode`] only on a damaged body.
pub(super) fn probe(bytes: &[u8], width: usize, height: usize, bits: u32) -> Result<u16> {
    Ok(preflight(bytes, width, height, bits)?.header.transfer.black)
}

/// Decode to the original 14-bit Bayer sample domain; also return its encoded black level.
pub(super) fn decode(bytes: &[u8], width: usize, height: usize, bits: u32) -> Result<(Vec<u16>, u16)> {
    let Preflight { header, mut reader, count } = preflight(bytes, width, height, bits)?;
    let (w, h) = (width / 2, height / 2);
    let (geom, packets) = geometry(w, &header.weights);
    // The precincts and their entropy-coded bodies, in order. Slices are independent (each resets the vertical
    // prediction), so they are decoded in parallel below.
    let mut precincts = Vec::with_capacity(h / 2);
    for precinct in 0..h / 2 {
        if precinct % header.slice_height == 0 {
            let slice = reader.marker([0xff, 0x20])?;
            if slice != ((precinct / header.slice_height) as u16).to_be_bytes() {
                return Err(corrupt("invalid slice index"));
            }
        }
        let ph = entropy::parse_precinct_header(reader.rest, &geom).map_err(corrupt)?;
        reader.take(ph.header_bytes)?;
        let body = reader.take(ph.lprc as usize)?;
        precincts.push((ph, body));
    }
    if reader.take(2)? != [0xff, 0x11] || !reader.rest.is_empty() {
        return Err(corrupt("missing end marker or unexpected trailing data"));
    }
    use rayon::prelude::*;
    // The dequantised coefficients of every precinct go straight into their place in the final bands: a precinct's part
    // of a band is `wpb × l1` samples, so slice `s` owns one contiguous range of each band and the slices write theirs in
    // parallel (the per-slice bands that were gathered into these afterwards cost the same memory again, and a copy).
    let stride: Vec<usize> = geom.bands.iter().map(|b| b.wpb as usize * b.l1 as usize).collect();
    let mut gathered: Vec<Vec<i32>> = stride.iter().map(|&n| vec![0; n * (h / 2)]).collect();
    let slice_height = header.slice_height;
    let ranges = band_ranges(&mut gathered, &stride, slice_height, precincts.len());
    // one list of ranges per slice, one range per band: the zips below stop at the shorter side, so a mismatch would
    // drop bands or slices silently
    if ranges.len() != precincts.len().div_ceil(slice_height) || ranges.iter().any(|r| r.len() != stride.len()) {
        return Err(corrupt("unexpected band layout"));
    }
    precincts.par_chunks(slice_height).zip(ranges).try_for_each(|(slice, mut ranges)| -> Result<()> {
        // Vertical GCLI prediction is signalled even at Nikon slice starts. Its external
        // predecessor is zero; the second row of component 2 still predicts within the precinct.
        let mut top = PrecinctTop::default();
        for (i, (ph, body)) in slice.iter().enumerate() {
            let mut body = Reader { rest: body };
            let mut state = PrecinctState::default();
            for layout in &packets {
                let packet = entropy::parse_packet_header(body.rest, &geom).map_err(corrupt)?;
                body.take(packet.header_bytes)?;
                let consumed =
                    entropy::decode_packet_body(body.rest, &geom, ph, &packet, layout, &mut state, Some(&top)).map_err(corrupt)?.bytes_consumed;
                body.take(consumed)?;
            }
            // Lprc includes encoder padding (not necessarily zero), which is not another packet.
            let dequantized =
                oxideav_jpegxs::dequant::dequantize_precinct(1, &geom, &entropy::precinct_truncation(&geom, ph), &state.coefficients, 4);
            place_precinct(&mut ranges, i, dequantized, &stride)?;
            top = PrecinctTop::capture(&geom, ph, &state);
        }
        Ok(())
    })?;
    let map = band_map();
    let mut component_bands: Vec<Vec<Vec<i32>>> = Vec::with_capacity(4);
    for c in 0..4 {
        let mut bands = vec![Vec::new(); if c == 2 { 1 } else { 8 }];
        for ((cc, b), source) in map.iter().zip(&mut gathered) {
            if *cc == c {
                let dest = bands.get_mut(*b).ok_or_else(|| corrupt("invalid band index"))?;
                *dest = std::mem::take(source);
            }
        }
        component_bands.push(bands);
    }
    let planes: Vec<Vec<i32>> = component_bands
        .into_par_iter()
        .enumerate()
        .map(|(c, mut bands)| {
            let mut plane = if c == 2 { std::mem::take(&mut bands[0]) } else { inverse_wavelet(&bands, w, h)? };
            // Br=4 bounds dequantized coefficients to <2^19; six 5/3 passes fit i32. Keep the
            // following four-component colour transform's neighbour sums well inside i32 as well.
            if plane.len() != count / 4 || plane.iter().any(|&v| !(-(1 << 24)..=1 << 24).contains(&v)) {
                return Err(corrupt("reconstructed component is out of range"));
            }
            plane.reverse();
            Ok(plane)
        })
        .collect::<Result<_>>()?;
    let Ok(mut planes) = <[Vec<i32>; 4]>::try_from(planes) else { return Err(corrupt("missing component")) };
    // Nikon's superpixel origin is opposite to the standard transform's origin. Reverse both
    // axes (the contiguous plane), order Ya/Cb/Cr/Delta, then undo the reversal on its outputs.
    planes.swap(2, 3);
    let mut planes = inverse_star_tetrix(planes, w, h);
    for plane in &mut planes {
        plane.reverse();
    }
    let mut out = vec![0; count];
    out.par_chunks_exact_mut(width).enumerate().try_for_each(|(y, row)| {
        for (x, value) in row.iter_mut().enumerate() {
            let c = 3 - (y % 2 * 2 + x % 2);
            let sample = planes[c].get((y / 2) * w + x / 2).ok_or_else(|| corrupt("incomplete reconstructed plane"))?;
            *value = header.transfer.apply(*sample);
        }
        Ok::<_, RawError>(())
    })?;
    Ok((out, header.transfer.black))
}

/// The ranges of `gathered` (one buffer per band, `stride[b] × precincts` samples) that each slice of `slice_height`
/// precincts owns: element `s` holds slice `s`'s range of every band, in band order (a short final slice gets a short range).
fn band_ranges<'a>(gathered: &'a mut [Vec<i32>], stride: &[usize], slice_height: usize, precincts: usize) -> Vec<Vec<&'a mut [i32]>> {
    let slice_height = slice_height.max(1);
    let mut ranges: Vec<Vec<&mut [i32]>> = (0..precincts.div_ceil(slice_height)).map(|_| Vec::with_capacity(stride.len())).collect();
    for (band, &n) in gathered.iter_mut().zip(stride) {
        for (slice, chunk) in ranges.iter_mut().zip(band.chunks_mut((n * slice_height).max(1))) {
            slice.push(chunk);
        }
    }
    ranges
}

/// Writes the dequantised bands of the slice's `i`-th precinct into its place in each band's range of `ranges`. The
/// bands and the strides must be the same in number, and every band exactly its geometry's size (`num_lines × wpb`).
fn place_precinct(ranges: &mut [&mut [i32]], i: usize, dequantized: Vec<Vec<i32>>, stride: &[usize]) -> Result<()> {
    if dequantized.len() != stride.len() || ranges.len() != stride.len() {
        return Err(corrupt("unexpected number of bands in a precinct"));
    }
    for ((dst, src), &n) in ranges.iter_mut().zip(dequantized).zip(stride) {
        let range = i.checked_mul(n).and_then(|start| Some(start..start.checked_add(n)?));
        let Some(place) = range.and_then(|r| dst.get_mut(r)).filter(|p| p.len() == src.len()) else {
            return Err(corrupt("unexpected size of a precinct's band"));
        };
        place.copy_from_slice(&src);
    }
    Ok(())
}

/// The inverse Star-Tetrix colour transform of JPEG XS (ISO/IEC 21122-1 Annex F) with `Ct = 0`, `Cf = 0` and
/// `e1 = e2 = 0`, which Nikon writes: `[Ya, Cb, Cr, Δ]` half-resolution planes in, `[R, G1, G2, B]` out. The four
/// lifting steps each read only the previous step's planes, so every step's rows are computed in parallel.
///
/// Every step updates one component from the neighbours it has in *other* components (diagonal or cross, the parity of
/// the offset changes the component: see [`component_of`]), so each plane is updated in place and no step allocates:
/// the six steps used to allocate six planes of the picture's size, written once and dropped.
fn inverse_star_tetrix(mut planes: [Vec<i32>; 4], w: usize, h: usize) -> [Vec<i32>; 4] {
    const DIAGONAL: [(i32, i32); 4] = [(-1, -1), (1, -1), (-1, 1), (1, 1)];
    const CROSS: [(i32, i32); 4] = [(-1, 0), (1, 0), (0, -1), (0, 1)];
    // inverse average: Ya from the four diagonal Δ neighbours
    lift_in_place(&mut planes, (w, h), 0, DIAGONAL, -1, 3);
    // inverse delta: Δ from the four diagonal luma neighbours
    lift_in_place(&mut planes, (w, h), 3, DIAGONAL, 1, 2);
    // inverse Y: both greens from their four chroma neighbours
    lift_in_place(&mut planes, (w, h), 0, CROSS, -1, 3);
    lift_in_place(&mut planes, (w, h), 3, CROSS, -1, 3);
    // inverse CbCr: blue and red from their four green neighbours
    lift_in_place(&mut planes, (w, h), 1, CROSS, 1, 2);
    lift_in_place(&mut planes, (w, h), 2, CROSS, 1, 2);
    let [ya, cb, cr, delta] = planes;
    [cr, delta, ya, cb]
}

/// [`lift`] on component `c` of `planes`, in place. The plane is taken out of the array while it is updated, so the
/// neighbours are read from the other three; none of a component's neighbours is itself (the offsets change the
/// parity of the position, see [`component_of`]), which the test `no_neighbour_is_the_component_itself` pins.
fn lift_in_place(planes: &mut [Vec<i32>; 4], (w, h): (usize, usize), c: usize, dirs: [(i32, i32); 4], sign: i32, shift: u32) {
    let Some(slot) = planes.get_mut(c) else { return };
    let mut target = std::mem::take(slot);
    // as the allocating version: the output is `w × h`, a base that is short counts as zeros
    target.resize(w * h, 0);
    let others = [&planes[0][..], &planes[1][..], &planes[2][..], &planes[3][..]];
    lift(&others, &mut target, (w, h), c, dirs, sign, shift);
    planes[c] = target;
}

/// One lifting step over the whole plane, in place: `plane[x, y] += sign · ⌊(sum of the four neighbours of component
/// `c` at `dirs`) / 2^shift⌋`, the neighbours read from `planes` as [`neighbour`] defines (`planes[c]` is not read).
///
/// Away from the image edges nothing is mirrored, so each neighbour is a fixed plane at a fixed offset (from
/// [`component_of`]) and a row is four slices added up; the first and last row and column, where the access is
/// mirrored, go through [`neighbour`] itself.
fn lift(planes: &[&[i32]; 4], plane: &mut [i32], (w, h): (usize, usize), c: usize, dirs: [(i32, i32); 4], sign: i32, shift: u32) {
    if w == 0 {
        return;
    }
    let tap = taps(c, dirs);
    let border = |x: usize, y: usize, own: i32| -> i32 {
        let sum: i32 = dirs.iter().map(|&(rx, ry)| neighbour(planes, w, h, c, x, y, rx, ry)).sum();
        own + sign * (sum >> shift)
    };
    use rayon::prelude::*;
    plane.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        // the row's interior columns 1..w-1, when the row itself is interior and every slice exists
        let interior = (y >= 1 && y + 1 < h && w >= 3)
            .then(|| {
                let slice_of = |(component, ox, oy): (usize, isize, isize)| {
                    let start = ((y as isize + oy) * w as isize + 1 + ox) as usize;
                    planes.get(component)?.get(start..start + (w - 2))
                };
                Some([slice_of(tap[0])?, slice_of(tap[1])?, slice_of(tap[2])?, slice_of(tap[3])?])
            })
            .flatten();
        match interior {
            Some([a, b, c4, d]) => {
                for (i, v) in row[1..w - 1].iter_mut().enumerate() {
                    *v += sign * ((a[i] + b[i] + c4[i] + d[i]) >> shift);
                }
                row[0] = border(0, y, row[0]);
                row[w - 1] = border(w - 1, y, row[w - 1]);
            }
            None => {
                for (x, v) in row.iter_mut().enumerate() {
                    *v = border(x, y, *v);
                }
            }
        }
    });
}

/// Where component `c` sits in each 2×2 cell of the full-resolution CFA grid, `(δx, δy)` (Table F.10, `Ct = 0`): the one
/// definition of the layout, which [`component_of`], [`neighbour`] and [`taps`] all read.
const DISPLACEMENT: [(i32, i32); 4] = [(0, 1), (1, 1), (0, 0), (1, 0)];

/// Per neighbour of component `c` at `dirs`, away from the image edges where nothing is mirrored: the component read, and
/// its offset in plane samples, `(component, columns, rows)`. What [`lift`]'s fast rows read, and what the test
/// `the_unmirrored_taps_agree_with_the_neighbour_definition` checks against [`neighbour`].
fn taps(c: usize, dirs: [(i32, i32); 4]) -> [(usize, isize, isize); 4] {
    let (dx, dy) = DISPLACEMENT[c & 3];
    dirs.map(|(rx, ry)| (component_of(c, rx, ry), (dx + rx).div_euclid(2) as isize, (dy + ry).div_euclid(2) as isize))
}

/// The component read at offset `(rx, ry)` on the full-resolution CFA grid from component `c`'s sample (Table F.10,
/// `Ct = 0`: component `c` sits at offset `(δx, δy)` of each 2×2 cell and the parity of the offset reached names it).
fn component_of(c: usize, rx: i32, ry: i32) -> usize {
    let (dx, dy) = DISPLACEMENT[c & 3];
    match ((rx + dx).rem_euclid(2), (ry + dy).rem_euclid(2)) {
        (0, 1) => 0,
        (1, 1) => 1,
        (0, 0) => 2,
        _ => 3,
    }
}

/// The sample at offset `(rx, ry)` on the full-resolution CFA grid from component `c`'s sample `(x, y)`, mirrored at
/// the image edges (Table F.12): component `c` sits at offset `(δx, δy)` of each 2×2 cell (Table F.10, `Ct = 0`),
/// and the parity of the offset reached names the component read.
#[allow(clippy::too_many_arguments)]
fn neighbour(planes: &[&[i32]; 4], w: usize, h: usize, c: usize, x: usize, y: usize, rx: i32, ry: i32) -> i32 {
    let (dx, dy) = DISPLACEMENT[c & 3];
    let (gx, gy) = (2 * x as i64, 2 * y as i64);
    let fx = |rx: i32| gx + i64::from(rx + dx);
    let fy = |ry: i32| gy + i64::from(ry + dy);
    let rx = if fx(rx) < 0 || fx(rx) >= 2 * w as i64 { -rx } else { rx };
    let ry = if fy(ry) < 0 || fy(ry) >= 2 * h as i64 { -ry } else { ry };
    let component = component_of(c, rx, ry);
    let (xo, yo) = (fx(rx).max(0) as usize / 2, fy(ry).max(0) as usize / 2);
    planes[component].get(yo * w + xo).copied().unwrap_or(0)
}

fn band_row(bands: &[Vec<i32>], band: usize, y: usize, width: usize) -> Result<&[i32]> {
    bands.get(band).and_then(|b| b.get(y * width..(y + 1) * width)).ok_or_else(|| corrupt("incomplete wavelet band"))
}

/// Nikon synthesizes all horizontal levels before the vertical level. Swapping these passes
/// changes integer rounding, even though the real-valued separable transform would commute.
///
/// Both passes run in parallel over the rows: each row pair's horizontal levels depend on nothing but its own band rows
/// (two scratch rows per worker, none allocated per row here), and in each vertical lifting step the rows written (the
/// even ones, then the odd ones) are updated from rows the step does not write.
fn inverse_wavelet(bands: &[Vec<i32>], w: usize, h: usize) -> Result<Vec<i32>> {
    use rayon::prelude::*;
    let mut out = vec![0; w * h];
    if w == 0 {
        return Ok(out);
    }
    out.par_chunks_exact_mut(2 * w).enumerate().try_for_each_init(
        || (vec![0; w], vec![0; w]),
        |(low, next), (y, rows)| -> Result<()> {
            let first = band_row(bands, 0, y, w.div_ceil(32))?;
            low.get_mut(..first.len()).ok_or_else(|| corrupt("incomplete wavelet band"))?.copy_from_slice(first);
            let mut width = first.len();
            for (band, level) in (1..=5).zip((1..=5).rev()) {
                let next_width = w.div_ceil(1 << (level - 1));
                let high = band_row(bands, band, y, next_width / 2)?;
                let (src, dst) = (low.get(..width), next.get_mut(..next_width));
                let (Some(src), Some(dst)) = (src, dst) else { return Err(corrupt("invalid wavelet level width")) };
                oxideav_jpegxs::dwt::inverse_horizontal_1d(src, high, dst).map_err(corrupt)?;
                std::mem::swap(low, next);
                width = next_width;
            }
            let (even, odd) = rows.split_at_mut(w);
            even.copy_from_slice(low.get(..w).ok_or_else(|| corrupt("invalid wavelet row width"))?);
            oxideav_jpegxs::dwt::inverse_horizontal_1d(band_row(bands, 6, y, w.div_ceil(2))?, band_row(bands, 7, y, w / 2)?, odd).map_err(corrupt)
        },
    )?;
    // Inverse 5/3 vertical lifting, with symmetric extension of the updated even samples. Rows `2k` and `2k + 1` of the
    // picture are `even[k]` and `odd[k]`; `h` is even here (the picture's height is a multiple of four), so every even
    // row has an odd one after it.
    let (mut even, mut odd): (Vec<&mut [i32]>, Vec<&mut [i32]>) = (Vec::new(), Vec::new());
    for (y, row) in out.chunks_exact_mut(w).enumerate() {
        if y % 2 == 0 { even.push(row) } else { odd.push(row) }
    }
    if even.len() != odd.len() {
        return Err(corrupt("odd number of wavelet rows"));
    }
    let rows = even.len();
    even.par_iter_mut().enumerate().try_for_each(|(k, row)| -> Result<()> {
        // above: the odd row before (row 1 again, mirrored, for the first: `saturating_sub`); below: the one after
        let (Some(above), Some(below)) = (odd.get(k.saturating_sub(1)), odd.get(k)) else { return Err(corrupt("invalid vertical neighbour")) };
        for (x, v) in row.iter_mut().enumerate() {
            let (Some(a), Some(b)) = (above.get(x), below.get(x)) else { return Err(corrupt("invalid vertical neighbour")) };
            *v -= (a + b + 2) >> 2;
        }
        Ok(())
    })?;
    odd.par_iter_mut().enumerate().try_for_each(|(k, row)| -> Result<()> {
        // above: the even row before; below: the even row after (the one before, mirrored, for the last)
        let above = even.get(k).ok_or_else(|| corrupt("invalid vertical neighbour"))?;
        let below = if k + 1 == rows { above } else { even.get(k + 1).ok_or_else(|| corrupt("invalid vertical neighbour"))? };
        for (x, v) in row.iter_mut().enumerate() {
            let (Some(a), Some(b)) = (above.get(x), below.get(x)) else { return Err(corrupt("invalid vertical neighbour")) };
            *v += (a + b) >> 1;
        }
        Ok(())
    })?;
    Ok(out)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn bits(out: &mut Vec<bool>, value: u64, count: usize) {
        out.extend((0..count).rev().map(|n| value & (1 << n) != 0));
    }

    fn pack(bits: &[bool]) -> Vec<u8> {
        bits.chunks(8).map(|chunk| chunk.iter().enumerate().fold(0, |v, (i, b)| v | (u8::from(*b) << (7 - i)))).collect()
    }

    fn marker(out: &mut Vec<u8>, code: u8, payload: &[u8]) {
        out.extend([0xff, code]);
        out.extend(((payload.len() + 2) as u16).to_be_bytes());
        out.extend(payload);
    }

    /// Original procedural fixture: constant but distinct Ya/Cr/Delta/Cb, raw GCLI, padded groups,
    /// and independently assembled packet headers. No camera bytes or external decoder code.
    pub(crate) fn fixture(width: usize, height: usize) -> Vec<u8> {
        fixture_sliced(width, height, 1)
    }

    /// [`fixture`] with `slice_height` precincts per slice (the last slice may be short).
    fn fixture_sliced(width: usize, height: usize, slice_height: usize) -> Vec<u8> {
        let mut out = vec![0xff, 0x10];
        marker(&mut out, 0x50, b"CONTACT_INTOPIX_\xef\xc0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
        let mut pih = vec![0; 16];
        pih[8..10].copy_from_slice(&(width as u16).to_be_bytes());
        pih[10..12].copy_from_slice(&(height as u16).to_be_bytes());
        pih[14..16].copy_from_slice(&(slice_height as u16).to_be_bytes()); // `fixture`: one precinct per slice, to exercise repeated slice headers.
        pih.extend([4, 4, 8, 18, 0x44, 0x10, 0x51, 0x14]);
        pih.extend([0x50, 0x88, 0x70, 0x83, 0xf0, 0x15, 0x23, 0xd1, 0x49, 0xcd, 0x3f, 0x7f, 7]);
        marker(&mut out, 0x12, &pih);
        marker(&mut out, 0x13, &[14, 0x11, 0x51, 14, 0x11, 0x51, 14, 0x11, 0, 14, 0x11, 0x51]);
        let weights: [(u8, u8); BANDS] = std::array::from_fn(|i| (0, i as u8));
        marker(&mut out, 0x14, &weights.iter().flat_map(|&(g, p)| [g, p]).collect::<Vec<_>>());
        let (geom, packets) = geometry(width / 2, &weights);
        let map = band_map();
        for precinct in 0..height / 4 {
            if precinct % slice_height == 0 {
                marker(&mut out, 0x20, &((precinct / slice_height) as u16).to_be_bytes());
            }
            let mut body = Vec::new();
            for packet in &packets {
                let (mut gcli, mut data, mut signs) = (Vec::new(), Vec::new(), Vec::new());
                for entry in &packet.entries {
                    let bi = entry.band as usize;
                    let (component, band) = map[bi];
                    let value: i32 = if band == 0 { [-800, 25, -6, -19][component] } else { 0 };
                    let magnitude = value.unsigned_abs();
                    let planes = 32 - magnitude.leading_zeros();
                    let width = geom.bands[bi].wpb as usize;
                    for group in 0..width.div_ceil(4) {
                        bits(&mut gcli, planes as u64, 4);
                        for plane in (0..planes).rev() {
                            for x in 0..4 {
                                data.push(group * 4 + x < width && magnitude & (1 << plane) != 0);
                            }
                        }
                        for x in 0..4 {
                            if magnitude != 0 && group * 4 + x < width {
                                signs.push(value < 0);
                            }
                        }
                    }
                }
                let (gcli, data, signs) = (pack(&gcli), pack(&data), pack(&signs));
                let mut header = Vec::new();
                bits(&mut header, 1, 1); // Raw GCLI: significance and predictor are bypassed.
                bits(&mut header, data.len() as u64, 20);
                bits(&mut header, gcli.len() as u64, 20);
                bits(&mut header, signs.len() as u64, 15);
                body.extend(pack(&header));
                body.extend(gcli);
                body.extend(data);
                body.extend(signs);
            }
            body.extend([0xa5, 0x5a]); // Precinct padding need not be zero.
            let length = (body.len() as u32).to_be_bytes();
            out.extend(&length[1..]);
            out.extend([0, 0]); // Q=R=0: no coefficient truncation.
            out.extend([0xff; 6]); // Predictor modes must not affect raw-GCLI packets.
            out.push(0xc0);
            out.extend(body);
        }
        out.extend([0xff, 0x11]);
        let length = out.len() as u32;
        out[42..46].copy_from_slice(&length.to_be_bytes());
        out
    }

    #[test]
    fn raw_gcli_constant_components_reconstruct_distinct_bayer_sites() {
        // Half-width 35 includes partial groups and uneven wavelet splits; three slices.
        let (w, h) = (70, 12);
        let (samples, black) = decode(&fixture(w, h), w, h, 14).unwrap();
        assert_eq!(black, 1008);
        // Hand calculation: pre-transfer R/G1/G2/B = -12424/-12776/-12872/-13128.
        for y in 0..h {
            for x in 0..w {
                assert_eq!(samples[y * w + x], [1114, 1097, 1092, 1081][2 * (y % 2) + x % 2]);
            }
        }
    }

    /// Offset of the first slice marker of a [`fixture`]: the end of its headers.
    fn headers_end(bytes: &[u8]) -> usize {
        bytes.windows(2).position(|w| w == [0xff, 0x20]).unwrap()
    }

    /// `bytes` with its declared codestream length (the PIH's first field, which `header` compares to the strip's) set
    /// to its actual length, after the edits a test made.
    fn declared(mut bytes: Vec<u8>) -> Vec<u8> {
        let len = bytes.len() as u32;
        bytes[42..46].copy_from_slice(&len.to_be_bytes());
        bytes
    }

    /// 300 deterministic byte mutations of four fixtures (which make the bands non-constant, or fail) keep the
    /// decoder's contracts, whatever the mutation does: a decode is repeatable (the slices and components decode in
    /// parallel, which must not show in the result), is a `w x h` picture inside the 14-bit range with a black level
    /// the header can express, and is accepted by the header probe with the same black level (the probe accepts
    /// everything that decodes). Which mutations survive is not pinned: some of each is the only thing asserted, so
    /// that the mutations are known to reach both the headers and the bodies.
    #[test]
    fn mutated_fixtures_keep_the_decoders_contracts() {
        let (mut decoded, mut refused) = (0u32, 0u32);
        let mut seed = 12345u64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        for (w, hgt, slice_height) in [(70usize, 12usize, 1usize), (130, 36, 1), (130, 36, 4), (64, 8, 2)] {
            let base = fixture_sliced(w, hgt, slice_height);
            for round in 0..75 {
                let mut bytes = base.clone();
                if round > 0 {
                    for _ in 0..1 + round % 4 {
                        let at = 160 + next() % (bytes.len() - 160);
                        bytes[at] = next() as u8;
                    }
                }
                let first = decode(&bytes, w, hgt, 14);
                // (which of several parallel failures is reported first varies, so only the refusal is compared)
                assert_eq!(first.is_ok(), decode(&bytes, w, hgt, 14).is_ok(), "{w}x{hgt}, round {round}");
                match first {
                    Ok((samples, black)) => {
                        decoded += 1;
                        assert_eq!(samples.len(), w * hgt);
                        assert!(samples.iter().all(|&v| v <= 16383), "{w}x{hgt}, round {round}: a sample outside 14 bits");
                        assert!(black <= 4095, "{w}x{hgt}, round {round}: black level {black}");
                        assert_eq!(decode(&bytes, w, hgt, 14).unwrap(), (samples, black), "{w}x{hgt}, round {round}: not repeatable");
                        assert_eq!(probe(&bytes, w, hgt, 14), Ok(black), "{w}x{hgt}, round {round}: the probe refuses what decodes");
                    }
                    Err(_) => refused += 1,
                }
            }
        }
        assert!(decoded > 0 && refused > 0, "the mutations should both survive and fail: {decoded} decoded, {refused} refused");
    }

    /// The slice height only groups precincts under slice markers: the same precincts give the same samples whether
    /// the slices are one precinct, several (with a short final slice), or one slice for the whole picture.
    #[test]
    fn the_slice_height_does_not_change_the_samples() {
        let (w, h) = (130, 36); // nine precincts
        let want = decode(&fixture(w, h), w, h, 14).unwrap();
        for slice_height in [2, 3, 4, 8, 9, 10, 64] {
            let got = decode(&fixture_sliced(w, h, slice_height), w, h, 14).unwrap();
            assert_eq!(got, want, "slice height {slice_height}");
        }
    }

    /// Sample `k` of band `band`'s part of precinct `p`: distinct for every (band, precinct, sample), so a part that lands
    /// in the wrong place, or twice, shows.
    fn part(band: usize, p: usize, len: usize) -> Vec<i32> {
        (0..len).map(|k| (band * 100_003 + p * 1_009 + k * 7 + 1) as i32).collect()
    }

    /// Places every precinct of `precincts` (slices of `slice_height`) through `band_ranges` and `place_precinct`, as
    /// `decode` does; returns the bands as placed and the plain concatenation of each band's parts.
    fn placed(stride: &[usize], slice_height: usize, precincts: usize) -> (Vec<Vec<i32>>, Vec<Vec<i32>>) {
        let mut gathered: Vec<Vec<i32>> = stride.iter().map(|&n| vec![-1; n * precincts]).collect();
        let expected: Vec<Vec<i32>> = stride.iter().enumerate().map(|(b, &n)| (0..precincts).flat_map(|p| part(b, p, n)).collect()).collect();
        let mut ranges = band_ranges(&mut gathered, stride, slice_height, precincts);
        assert_eq!(ranges.len(), precincts.div_ceil(slice_height), "slices, stride {stride:?}, height {slice_height}, {precincts} precincts");
        for (s, slice) in ranges.iter_mut().enumerate() {
            assert_eq!(slice.len(), stride.len());
            for i in 0..slice_height.min(precincts - s * slice_height) {
                let dequantized = stride.iter().enumerate().map(|(b, &n)| part(b, s * slice_height + i, n)).collect();
                place_precinct(slice, i, dequantized, stride).unwrap();
            }
        }
        (gathered, expected)
    }

    /// Every precinct's part of every band lands where concatenating the parts puts it, for bands of different strides,
    /// slice heights that do and do not divide the precinct count, a slice taller than the picture, and one precinct.
    #[test]
    fn placed_precincts_equal_the_concatenation_of_their_parts() {
        for stride in [vec![3, 5, 1, 8, 2], vec![7, 2, 6], vec![4], vec![2, 2, 2, 2]] {
            for slice_height in [1, 2, 3, 5, 7, 8] {
                for precincts in [1, 2, 7] {
                    let (got, want) = placed(&stride, slice_height, precincts);
                    assert_eq!(got, want, "stride {stride:?}, slice height {slice_height}, {precincts} precincts");
                }
            }
        }
    }

    /// A precinct whose band has the wrong size, or a precinct with the wrong number of bands, is refused and writes nothing
    /// outside its place; so is a position past the slice's range.
    #[test]
    fn a_misshapen_precinct_is_refused() {
        let stride = [3usize, 5, 2];
        let fresh = || -> Vec<Vec<i32>> { stride.iter().map(|&n| vec![-1; n * 3]).collect() };
        let good = || -> Vec<Vec<i32>> { stride.iter().enumerate().map(|(b, &n)| part(b, 0, n)).collect() };
        for bad_band in 0..stride.len() {
            for len in [0, stride[bad_band] - 1, stride[bad_band] + 1] {
                let mut gathered = fresh();
                let mut ranges = band_ranges(&mut gathered, &stride, 3, 3);
                let mut dequantized = good();
                dequantized[bad_band] = vec![9; len];
                assert!(place_precinct(&mut ranges[0], 1, dequantized, &stride).is_err(), "band {bad_band} of {len} samples");
            }
        }
        for bands in [0, 2, 4] {
            let mut gathered = fresh();
            let mut ranges = band_ranges(&mut gathered, &stride, 3, 3);
            let mut dequantized = good();
            dequantized.resize(bands, vec![0; 3]);
            assert!(place_precinct(&mut ranges[0], 0, dequantized, &stride).is_err(), "{bands} bands");
        }
        let mut gathered = fresh();
        let mut ranges = band_ranges(&mut gathered, &stride, 3, 3);
        for i in [3, 4, usize::MAX / 2, usize::MAX] {
            assert!(place_precinct(&mut ranges[0], i, good(), &stride).is_err(), "precinct {i} of a slice of three");
        }
        // the last one fits exactly
        place_precinct(&mut ranges[0], 2, good(), &stride).unwrap();
        // a slice with the wrong number of band ranges
        let mut short = ranges.remove(0);
        short.pop();
        assert!(place_precinct(&mut short, 0, good(), &stride).is_err());
    }

    #[test]
    fn the_parallel_star_tetrix_matches_the_reference_transform() {
        // odd and even sizes, down to one sample: every edge case of the mirrored access, and sizes with an interior
        // (three or more rows and columns) where the fast rows run, at the size limit of the codec's range
        // (±2^19 after dequantising, ±2^24 as the largest the decoder's range check lets through before this step)
        let sizes = [
            (1, 1),
            (2, 1),
            (1, 3),
            (3, 1),
            (2, 2),
            (3, 3),
            (3, 4),
            (4, 3),
            (5, 4),
            (8, 7),
            (35, 6),
            (64, 33),
            (130, 9),
            (2, 100),
            (100, 2),
            (257, 5),
        ];
        // the generator's values span [-magnitude / 2, magnitude / 2), so the second reaches the decoder's ±2^24 bound
        for magnitude in [1i32 << 20, 1 << 25] {
            for (w, h) in sizes {
                let mut seed = (w * 31 + h) as u64 ^ magnitude as u64;
                let mut next = || {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    ((seed >> 33) as i32 % magnitude) - magnitude / 2
                };
                let planes: [Vec<i32>; 4] = std::array::from_fn(|_| (0..w * h).map(|_| next()).collect());
                let mut reference = planes.clone();
                let mut slices: Vec<&mut [i32]> = reference.iter_mut().map(Vec::as_mut_slice).collect();
                oxideav_jpegxs::colour_transform::inverse_star_tetrix(&mut slices, w, h, 0, 0, 0, 0).unwrap();
                assert_eq!(inverse_star_tetrix(planes, w, h), reference, "{w}x{h}, magnitude {magnitude}");
            }
        }
    }

    /// The tap table of `lift` (which plane and offset each neighbour comes from away from the edges) must agree with
    /// `neighbour`, the definition, at every interior sample of a marked-up picture and every component.
    #[test]
    fn the_unmirrored_taps_agree_with_the_neighbour_definition() {
        let (w, h) = (9usize, 7usize);
        let planes: [Vec<i32>; 4] = std::array::from_fn(|k| (0..w * h).map(|i| (k * 1000 + i) as i32).collect());
        let refs = [&planes[0][..], &planes[1][..], &planes[2][..], &planes[3][..]];
        for c in 0..4 {
            for (rx, ry) in [(-1, -1), (1, -1), (-1, 1), (1, 1), (-1, 0), (1, 0), (0, -1), (0, 1)] {
                let (component, ox, oy) = taps(c, [(rx, ry); 4])[0];
                for y in 1..h - 1 {
                    for x in 1..w - 1 {
                        let want = neighbour(&refs, w, h, c, x, y, rx, ry);
                        let got = planes[component][((y as isize + oy) as usize) * w + (x as isize + ox) as usize];
                        assert_eq!(got, want, "component {c}, offset ({rx}, {ry}) at ({x}, {y})");
                    }
                }
            }
        }
    }

    /// `lift_in_place` takes the component's own plane out of the array: that is only right if no neighbour of a
    /// component is the component itself, at any of the offsets the transform uses (edges mirror the offset, which keeps
    /// its parity).
    #[test]
    fn no_neighbour_is_the_component_itself() {
        let diagonal = [(-1, -1), (1, -1), (-1, 1), (1, 1)];
        let cross = [(-1, 0), (1, 0), (0, -1), (0, 1)];
        for c in 0..4 {
            for (rx, ry) in diagonal.into_iter().chain(cross) {
                assert_ne!(component_of(c, rx, ry), c, "component {c} reads itself at ({rx}, {ry})");
                assert_ne!(component_of(c, -rx, -ry), c, "component {c} reads itself at ({}, {})", -rx, -ry);
            }
        }
    }

    /// Planes whose length is not `w × h` (short, long, empty) give planes of `w × h` and never panic, as before.
    #[test]
    fn star_tetrix_with_wrong_plane_lengths_does_not_panic() {
        for (w, h) in [(0, 0), (0, 5), (5, 0), (1, 1), (3, 3), (9, 7)] {
            for len in [0, 1, w * h / 2, w * h, w * h + 5] {
                let planes: [Vec<i32>; 4] = std::array::from_fn(|k| (0..len).map(|i| (i + k) as i32 - 3).collect());
                let out = inverse_star_tetrix(planes, w, h);
                assert!(out.iter().all(|p| p.len() == w * h), "{w}x{h} from planes of {len}");
            }
        }
    }

    #[test]
    fn every_truncation_is_rejected() {
        let bytes = fixture(70, 12);
        for end in 0..bytes.len() {
            let mut truncated = bytes[..end].to_vec();
            // Keep the declared size consistent to reach the inner packet bounds checks too.
            if end >= 46 {
                truncated[42..46].copy_from_slice(&(end as u32).to_be_bytes());
            }
            assert!(decode(&truncated, 70, 12, 14).is_err(), "accepted truncation at {end}");
        }
    }

    #[test]
    fn malformed_headers_dimensions_and_lengths_are_rejected() {
        let bytes = fixture(70, 12);
        for (at, value) in
            [(4, 0xff), (57, 0), (58, 0), (63, 0), (64, 0), (67, 0), (78, 0), (99, 255), (100, 255), (154, 1), (155, 0xff), (158, 32), (159, 25)]
        {
            let mut bad = bytes.clone();
            bad[at] = value;
            assert!(decode(&bad, 70, 12, 14).is_err(), "accepted mutation at {at}");
        }
        // dimensions the IFD gives that the codestream header does not: a damaged file (an odd width or a bit depth
        // other than 14 is the profile's own limit, pinned by `the_picture_dimensions_are_pinned_at_each_edge`)
        assert!(matches!(decode(&bytes, 72, 12, 14), Err(RawError::Corrupt(_))));
        assert!(matches!(decode(&bytes, 70, 16, 14), Err(RawError::Corrupt(_))));
        assert!(matches!(decode(&bytes, usize::MAX, 12, 14), Err(RawError::Limit(_))));
        assert!(matches!(decode(&bytes, 65534, 65532, 14), Err(RawError::Limit(_))));
    }

    /// The preconditions of the profile and of the sample cap, at and on each side of every edge. The one function
    /// both `probe` and `decode` start with answers: width at least 64 and even, height a multiple of four, 14 bits.
    #[test]
    fn the_picture_dimensions_are_pinned_at_each_edge() {
        let unsupported = |r: Result<usize>| matches!(r, Err(RawError::Unsupported(_)));
        for (w, h) in [(64usize, 4usize), (64, 8), (66, 4), (66, 8), (70, 12), (1000, 500), (65534, 4)] {
            assert_eq!(dimensions(w, h, 14), Ok(w * h), "{w}x{h}");
        }
        for w in [2usize, 32, 62, 63, 65, 67, 129] {
            assert!(unsupported(dimensions(w, 8, 14)), "width {w}");
        }
        for h in [1usize, 2, 3, 5, 6, 7, 9, 10, 11] {
            assert!(unsupported(dimensions(64, h, 14)), "height {h}");
        }
        for bits in [0u32, 8, 12, 13, 15, 16] {
            assert!(unsupported(dimensions(64, 8, bits)), "{bits} bits");
        }
        // nothing to decode is the shared no-samples error, whichever dimension is zero
        for (w, h) in [(0usize, 8usize), (64, 0), (0, 0)] {
            assert_eq!(dimensions(w, h, 14), Err(crate::no_samples()), "{w}x{h}");
        }
        // the caps are `Limit`, not damage: the largest legal picture passes, four rows more (the next legal height) do
        // not, a product that overflows is a limit too, and so is a picture inside the shared sample cap but past the
        // HE pixel cap (its i32 buffers are four times the size the shared cap was set for)
        let wide = 4096;
        let rows = MAX_PIXELS / wide;
        assert_eq!(dimensions(wide, rows, 14), Ok(MAX_PIXELS));
        assert!(matches!(dimensions(wide, rows + PRECINCT_ROWS, 14), Err(RawError::Limit(_))));
        assert!(matches!(dimensions(wide, crate::MAX_SAMPLES / wide, 14), Err(RawError::Limit(_))));
        assert!(matches!(dimensions(usize::MAX, 4, 14), Err(RawError::Limit(_))));
        assert!(matches!(dimensions(usize::MAX / 2 + 2, 4, 14), Err(RawError::Limit(_))));
    }

    /// A header naming a picture over the pixel cap is refused by `probe` and `decode` alike, as a limit and before any
    /// buffer is reserved, whatever the codestream's own size: 2^30 samples (the shared cap) from a few kilobytes of
    /// headers, and from a strip long enough to pass the samples-per-byte bound.
    #[test]
    fn a_picture_over_the_pixel_cap_is_a_limit_before_anything_is_allocated() {
        let bytes = fixture(64, 4);
        for (w, h) in [(32768usize, 32768usize), (65536, 16384), (16384, 8192)] {
            assert!((w as u64) * (h as u64) > MAX_PIXELS as u64, "{w}x{h} is meant to be over the cap");
            assert!(matches!(probe(&bytes, w, h, 14), Err(RawError::Limit(_))), "probe {w}x{h}");
            assert!(matches!(decode(&bytes, w, h, 14), Err(RawError::Limit(_))), "decode {w}x{h}");
            let long = vec![0u8; ((w as u64 * h as u64) / MAX_SAMPLES_PER_BYTE) as usize + 1];
            assert!(matches!(probe(&long, w, h, 14), Err(RawError::Limit(_))), "probe of a long strip, {w}x{h}");
        }
    }

    /// `probe` and `decode` are one preflight: for every picture size and bit depth tried against a fixture, from
    /// valid sizes to each precondition it breaks, they accept together and refuse with the same error.
    #[test]
    fn probe_and_decode_agree_on_everything_before_the_entropy_data() {
        let mut accepted = 0;
        for (fw, fh) in [(64usize, 4usize), (64, 8), (66, 4), (70, 12), (130, 36)] {
            let bytes = fixture(fw, fh);
            for (w, h, bits) in [
                (fw, fh, 14u32),
                (fw, fh, 12),
                (fw, fh, 15),
                (fw - 2, fh, 14),
                (fw + 1, fh, 14),
                (fw + 2, fh, 14),
                (fw, fh + 1, 14),
                (fw, fh + 4, 14),
                (fw, fh - 2, 14),
                (fw, fh - 4, 14),
                (0, fh, 14),
                (fw, 0, 14),
                (usize::MAX, fh, 14),
            ] {
                let (probed, decoded) = (probe(&bytes, w, h, bits), decode(&bytes, w, h, bits));
                assert_eq!(probed.is_ok(), decoded.is_ok(), "{fw}x{fh} fixture as {w}x{h} at {bits} bits");
                if let (Ok(black), Ok((samples, decoded_black))) = (&probed, &decoded) {
                    accepted += 1;
                    assert_eq!((samples.len(), *black), (w * h, *decoded_black));
                }
                assert_eq!(probed.err(), decoded.err(), "{fw}x{fh} fixture as {w}x{h} at {bits} bits");
            }
        }
        assert_eq!(accepted, 5, "exactly the five fixtures at their own size and depth");
    }

    /// A codestream shorter than its precincts' own headers is refused before anything is reserved, and the bound is
    /// exact: `shortest_data` bytes after the headers pass the preflight (the entropy data is not looked at there),
    /// one byte fewer do not. The values are computed by hand from the layout: per precinct a 12-byte header and eight
    /// seven-byte packet headers (68 bytes), per slice a six-byte marker, and a two-byte end marker.
    #[test]
    fn the_shortest_codestream_is_exact() {
        for (rows, slice_height, want) in
            [(4usize, 1usize, 76usize), (8, 1, 150), (8, 2, 144), (12, 1, 224), (12, 2, 218), (12, 4, 212), (36, 4, 632)]
        {
            assert_eq!(shortest_data(rows, slice_height), want, "{rows} rows, {slice_height} precincts a slice");
        }
        assert_eq!(shortest_data(12, 0), shortest_data(12, 1), "a zero slice height is read as one, not a division by zero");
        // the constants it is made of are the layout's: the fixture's precinct headers and the geometry's packets
        let bytes = fixture(70, 12);
        let end = headers_end(&bytes);
        let (geom, packets) = geometry(35, &[(0u8, 0u8); BANDS]);
        assert_eq!(packets.len(), PACKETS_PER_PRECINCT);
        let mut rest = &bytes[end..];
        rest = &rest[SLICE_MARKER_BYTES..];
        let ph = entropy::parse_precinct_header(rest, &geom).unwrap();
        assert_eq!(ph.header_bytes, PRECINCT_HEADER_BYTES);
        assert!(bytes.len() - end >= shortest_data(12, 1), "a real strip is never shorter than the shortest");
        // the exact boundary through the preflight, for several picture sizes and slice heights
        for (w, h, slice_height) in [(70usize, 12usize, 1usize), (64, 8, 2), (130, 36, 4), (66, 4, 1)] {
            let base = fixture_sliced(w, h, slice_height);
            let headers = &base[..headers_end(&base)];
            let at = shortest_data(h, slice_height);
            for (len, ok) in [(at - 1, false), (at, true), (at + 1, true)] {
                let strip = declared([headers, &vec![0u8; len]].concat());
                let r = preflight(&strip, w, h, 14).map(|p| p.reader.rest.len());
                if ok {
                    assert_eq!(r, Ok(len), "{w}x{h}, slice height {slice_height}, {len} bytes of data");
                } else {
                    assert!(matches!(r, Err(RawError::Corrupt(_))), "{w}x{h}, slice height {slice_height}, {len} bytes of data: {r:?}");
                }
            }
        }
    }

    /// A header-only codestream (its picture headers, the minimum of zeros for its precincts) that names a picture far
    /// bigger than its bytes could code is refused by the probe and by `decode` before `decode` reserves anything image
    /// sized: 8192 x 8192 samples (over 0.5 GB of buffers) from a few hundred bytes (NEFDNG-13). The bound is 64
    /// samples a byte, exact: a picture of 64 x the strip's length passes it, the next size up (counts are multiples
    /// of eight here) does not.
    #[test]
    fn a_codestream_cannot_claim_more_than_64_samples_a_byte() {
        let base = fixture(70, 12);
        let headers = &base[..headers_end(&base)];
        // the strip of `width x height` with `data` zeros after the picture headers, the dimensions patched in
        let strip = |width: usize, height: usize, data: usize| {
            let mut bytes = [headers, &vec![0u8; data]].concat();
            bytes[50..52].copy_from_slice(&(width as u16).to_be_bytes());
            bytes[52..54].copy_from_slice(&(height as u16).to_be_bytes());
            declared(bytes)
        };
        let enough = shortest_data(4, 1);
        let total = headers.len() + enough;
        let width_at_the_bound = 16 * total; // 16 * total * 4 rows = 64 samples a byte
        assert!(width_at_the_bound.is_multiple_of(2) && (MIN_WIDTH..=65534).contains(&width_at_the_bound));
        for (width, ok) in [(width_at_the_bound - 2, true), (width_at_the_bound, true), (width_at_the_bound + 2, false), (65534, false)] {
            let bytes = strip(width, 4, enough);
            assert_eq!(bytes.len(), total);
            let (probed, decoded) = (probe(&bytes, width, 4, 14), decode(&bytes, width, 4, 14));
            if ok {
                assert_eq!(probed, Ok(1008), "{width} x 4 in {total} bytes");
                // (the zeros are no codestream body: the preflight accepts, the entropy decode refuses)
                assert!(decoded.is_err());
            } else {
                assert!(matches!(probed, Err(RawError::Corrupt(_))), "{width} x 4 in {total} bytes: {probed:?}");
                assert!(matches!(decoded, Err(RawError::Corrupt(_))), "{width} x 4 in {total} bytes: {decoded:?}");
            }
        }
        // the hostile shape of the finding: the biggest picture the header can name, with the precinct headers it
        // takes to pass a height-only guard, and no body (every Lprc is zero)
        let rows = 8192;
        let enough = shortest_data(rows, 1);
        let hostile = strip(8192, rows, enough);
        assert!(matches!(probe(&hostile, 8192, rows, 14), Err(RawError::Corrupt(_))), "{} bytes", hostile.len());
        assert!(matches!(decode(&hostile, 8192, rows, 14), Err(RawError::Corrupt(_))));
    }

    /// The bands of one wavelet component for a `w x h` half-resolution plane (band `b`'s row has the width
    /// `inverse_wavelet` reads, `h / 2` rows of it), filled with values of `|v| < magnitude` from `seed`.
    fn random_bands(w: usize, h: usize, seed: u64, magnitude: i32) -> Vec<Vec<i32>> {
        let widths = [w.div_ceil(32), w.div_ceil(16) / 2, w.div_ceil(8) / 2, w.div_ceil(4) / 2, w.div_ceil(2) / 2, w / 2, w.div_ceil(2), w / 2];
        let mut state = seed;
        widths
            .iter()
            .map(|&width| {
                (0..width * (h / 2))
                    .map(|_| {
                        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        ((state >> 33) as i32 % (2 * magnitude)) - magnitude
                    })
                    .collect()
            })
            .collect()
    }

    /// The sequential inverse wavelet `inverse_wavelet` replaced, kept as the reference it must equal.
    fn inverse_wavelet_reference(bands: &[Vec<i32>], w: usize, h: usize) -> Result<Vec<i32>> {
        let mut out = vec![0; w * h];
        for (y, rows) in out.chunks_exact_mut(2 * w).enumerate() {
            let mut low = band_row(bands, 0, y, w.div_ceil(32))?.to_vec();
            for (band, level) in (1..=5).zip((1..=5).rev()) {
                let next_width = w.div_ceil(1 << (level - 1));
                let high = band_row(bands, band, y, next_width / 2)?;
                let mut next = vec![0; next_width];
                oxideav_jpegxs::dwt::inverse_horizontal_1d(&low, high, &mut next).map_err(corrupt)?;
                low = next;
            }
            let (even, odd) = rows.split_at_mut(w);
            even.copy_from_slice(&low);
            oxideav_jpegxs::dwt::inverse_horizontal_1d(band_row(bands, 6, y, w.div_ceil(2))?, band_row(bands, 7, y, w / 2)?, odd).map_err(corrupt)?;
        }
        // Inverse 5/3 vertical lifting, with symmetric extension of the updated even samples.
        for y in (0..h).step_by(2) {
            let above = if y == 0 { 1 } else { y - 1 };
            for x in 0..w {
                let a = *out.get(above * w + x).ok_or_else(|| corrupt("invalid vertical neighbour"))?;
                let b = *out.get((y + 1) * w + x).ok_or_else(|| corrupt("invalid vertical neighbour"))?;
                let value = out.get_mut(y * w + x).ok_or_else(|| corrupt("invalid vertical output"))?;
                *value -= (a + b + 2) >> 2;
            }
        }
        for y in (1..h).step_by(2) {
            let below = if y + 1 == h { y - 1 } else { y + 1 };
            for x in 0..w {
                let a = *out.get((y - 1) * w + x).ok_or_else(|| corrupt("invalid vertical neighbour"))?;
                let b = *out.get(below * w + x).ok_or_else(|| corrupt("invalid vertical neighbour"))?;
                let value = out.get_mut(y * w + x).ok_or_else(|| corrupt("invalid vertical output"))?;
                *value += (a + b) >> 1;
            }
        }
        Ok(out)
    }

    /// The row-parallel inverse wavelet equals the sequential one it replaced: bit for bit, for odd and even widths,
    /// the smallest plane the profile allows and sizes of one precinct up to many, at coefficient magnitudes up to the
    /// codec's range (`Br = 4` bounds them below 2^19) and past it, and they refuse the same inputs (a plane under 17 samples wide,
    /// too narrow for five levels, a band that is short).
    #[test]
    fn the_parallel_inverse_wavelet_equals_the_sequential_one() {
        for (w, h) in [
            (17usize, 2usize),
            (31, 4),
            (32, 2),
            (33, 2),
            (32, 4),
            (35, 6),
            (36, 8),
            (63, 4),
            (64, 2),
            (70, 12),
            (97, 10),
            (130, 36),
            (255, 4),
            (300, 40),
        ] {
            for magnitude in [1i32 << 4, 1 << 19, 1 << 22] {
                let bands = random_bands(w, h, (w * 31 + h) as u64 ^ magnitude as u64, magnitude);
                let want = inverse_wavelet_reference(&bands, w, h).unwrap();
                assert_eq!(inverse_wavelet(&bands, w, h).unwrap(), want, "{w}x{h}, magnitude {magnitude}");
            }
        }
        for (w, h) in [(16usize, 4usize), (15, 2), (2, 2), (1, 2)] {
            let bands = random_bands(w, h, 5, 1 << 10);
            assert!(inverse_wavelet_reference(&bands, w, h).is_err(), "{w}x{h}");
            assert!(inverse_wavelet(&bands, w, h).is_err(), "{w}x{h}");
        }
        // a band with a row too few, any band: both refuse, neither panics
        let (w, h) = (70, 12);
        for band in 0..8 {
            let mut bands = random_bands(w, h, 9, 1 << 10);
            let len = bands[band].len();
            bands[band].truncate(len - 1);
            assert!(inverse_wavelet_reference(&bands, w, h).is_err(), "band {band}");
            assert!(inverse_wavelet(&bands, w, h).is_err(), "band {band}");
        }
        assert!(inverse_wavelet(&[], 70, 12).is_err());
        assert_eq!(inverse_wavelet(&[], 0, 0), Ok(Vec::new()));
    }

    /// Timing of the inverse wavelet of a 45 MP Z 8 plane (run: `cargo test --release -p lcc-raw --lib
    /// bench_inverse_wavelet -- --ignored --nocapture`).
    #[test]
    #[ignore = "a timing harness, not a test"]
    fn bench_inverse_wavelet() {
        let (w, h) = (4128usize, 2752usize);
        let bands: Vec<Vec<Vec<i32>>> = (0..3).map(|c| random_bands(w, h, c, 1 << 12)).collect();
        for pass in 0..2 {
            let mut best_one = f64::MAX;
            let mut best_all = f64::MAX;
            for _ in 0..7 {
                let t = std::time::Instant::now();
                let out = inverse_wavelet(&bands[0], w, h).unwrap();
                best_one = best_one.min(t.elapsed().as_secs_f64() * 1e3);
                std::hint::black_box(out);
                use rayon::prelude::*;
                let t = std::time::Instant::now();
                let out: Vec<Vec<i32>> = bands.par_iter().map(|b| inverse_wavelet(b, w, h).unwrap()).collect();
                best_all = best_all.min(t.elapsed().as_secs_f64() * 1e3);
                std::hint::black_box(out);
            }
            eprintln!("pass {pass}: one component {best_one:.1} ms, three components in parallel {best_all:.1} ms");
        }
    }

    /// The band weights: a gain is 0..=15 and a priority is a distinct value below 25, each at its edge.
    #[test]
    fn band_gains_and_priorities_are_pinned_at_their_edges() {
        let bytes = fixture(70, 12);
        let weights = bytes.windows(2).position(|w| w == [0xff, 0x14]).unwrap() + 4;
        let probe_with = |edits: &[(usize, u8, u8)]| {
            let mut bad = bytes.clone();
            for &(band, gain, priority) in edits {
                bad[weights + 2 * band] = gain;
                bad[weights + 2 * band + 1] = priority;
            }
            probe(&bad, 70, 12, 14)
        };
        assert_eq!(probe_with(&[]), Ok(1008));
        assert_eq!(probe_with(&[(3, 14, 3)]), Ok(1008));
        assert_eq!(probe_with(&[(3, 15, 3)]), Ok(1008), "15 is the largest gain");
        for gain in [16u8, 17, 255] {
            assert!(matches!(probe_with(&[(3, gain, 3)]), Err(RawError::Corrupt(_))), "gain {gain}");
        }
        // priorities are a permutation of 0..25: swapping two is fine, 24 is the largest, 25 and a repeat are not
        assert_eq!(probe_with(&[(0, 0, 24), (24, 0, 0)]), Ok(1008));
        assert!(matches!(probe_with(&[(24, 0, 25)]), Err(RawError::Corrupt(_))));
        assert!(matches!(probe_with(&[(24, 0, 255)]), Err(RawError::Corrupt(_))));
        assert!(matches!(probe_with(&[(24, 0, 23)]), Err(RawError::Corrupt(_))), "a repeated priority");
    }

    #[test]
    fn transfer_rounding_negative_branch_and_clipping() {
        let normal = Transfer { black: 1008, gain: 84429, pivot: 16255 };
        assert_eq!(normal.apply(16255 - 32768), 1008);
        assert_eq!(normal.apply(16000 - 32768), 1008);
        assert_eq!(normal.apply(i32::MIN), 0);
        assert_eq!(normal.apply(i32::MAX), 16383);
        let ties = Transfer { gain: 65905, ..normal };
        assert_eq!(ties.apply(49023 - 32768), 5151); // Half-up, not ties-to-even (5150).
        assert_eq!(ties.apply(i32::MAX), ties.apply(65535 - 32768));
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(128))]
        #[test]
        fn mutated_codestreams_do_not_panic(changes in proptest::collection::vec((0usize..2048, proptest::num::u8::ANY), 1..16)) {
            let mut bytes = fixture(70, 12);
            for (offset, value) in changes { let at = offset % bytes.len(); bytes[at] = value; }
            if let Ok((samples, black)) = decode(&bytes, 70, 12, 14) {
                proptest::prop_assert_eq!(samples.len(), 70 * 12);
                proptest::prop_assert!(samples.iter().all(|&v| v <= 16383));
                proptest::prop_assert!(black <= 4095);
            }
        }
    }
}
