//! Reduced-size development straight from the mosaic ("superpixel" binning).
//!
//!
//! Clipping is decided per sample, before averaging. [`RawImage::develop_binned_masked`] keeps the
//! mean and marks, per output pixel, which colours had a sample ≥ `clip` (for
//! [`crate::highlight::reconstruct_masked`]): a specular point clipping one green of 32 stays partly
//! clipped without the block's green jumping to the clip level (a green speckle when rebuilt).
//! [`RawImage::develop_binned`] gives such a channel the block's maximum instead, so plain value
//! thresholds see it as clipped.
//!
//! Process V16 ([`RawImage::develop_binned_masked_aligned`]) reads a Bayer mosaic's colour planes at the block centres,
//! and at the edges of clipped areas red and blue follow green's shape across the blocks (`follow_green`): read
//! between neighbouring blocks alone, a steep edge from dark branches to a bright sky took red from more of one side
//! than green, and blue from more of the other, a lavender line that a full-size render doesn't have.

use crate::{BlackLevel, Normalized, RawData, RawImage, Result, Rgb32f, SiteNorm};
use rayon::prelude::*;

pub const MAX_BIN_FACTOR: usize = 64;
const PIXEL_ASPECT_TOLERANCE: f32 = 0.01;
macro_rules! finish_channel {
    ($sum:expr, $max:expr, $inv:expr, $clip:expr, $keep_max:expr, $px:expr, $mask:expr, $ch:expr) => {{
        let (sum, max) = ($sum, $max);
        let clipped = max >= $clip;
        $px = if clipped && $keep_max { max } else { sum * $inv };
        $mask |= u8::from(clipped) << $ch;
    }};
}

impl RawImage {
    /// Can `k × k` blocks be binned? `k` is at least 2 and at most [`MAX_BIN_FACTOR`], and the pixels are square
    /// (`pixel_aspect` within 0.01 of 1). Mosaic data (one sample per pixel, a valid CFA): every `k × k` window must
    /// contain R, G and B; for a Bayer pattern that means `k` even (so that every block has the same layout), for
    /// X-Trans any `k >= 3` whose windows all hold the three colours (every multiple of 3, and also 4 and 5). Merged
    /// three-sample data with no mosaic ([`Self::merged_rgb`], a NEFX or the app's own pixel-shift merge): any `k` in
    /// range, but only without `OpcodeList1`/`OpcodeList2` (those work on the raw values, which the block means do not
    /// keep). Other data (a LinearRaw DNG, a Foveon) is never binned.
    pub fn can_bin(&self, k: usize) -> bool {
        // (written so that a NaN aspect is not square)
        let square = (self.pixel_aspect - 1.0).abs() < PIXEL_ASPECT_TOLERANCE;
        if !(2..=MAX_BIN_FACTOR).contains(&k) || !square {
            return false;
        }
        if self.merged_rgb() {
            // block means of a picture with no mosaic keep no phase: any block size, but only plain levels
            return self.opcodes.pending_list1().is_empty() && self.opcodes.list2.is_empty();
        }
        let Some(cfa) = &self.cfa else { return false };
        if self.cpp != 1 || !cfa.valid() || (cfa.is_bayer() && !k.is_multiple_of(2)) {
            return false;
        }
        // every window position relative to the pattern
        (0..cfa.height).all(|j| (0..cfa.width).all(|i| block_layout(cfa, i, j, k).1.iter().all(|&n| n > 0)))
    }

    /// Like [`RawImage::develop`] at `1/k` of the size (camera RGB, white = 1.0, `OpcodeList3` and the default crop
    /// applied, not oriented). `None` when the data cannot be binned ([`RawImage::can_bin`]) or its `OpcodeList3`
    /// holds an operation that needs every pixel ([`crate::opcodes::Opcode::binned`]); callers then demosaic. A gain
    /// map, a lens warp or a vignette correction of the `OpcodeList3` is applied to the binned picture re-expressed
    /// for it, and gives what developing at full size and then binning gives, within the bounds stated there, also
    /// when the active area is not a multiple of `k`.
    pub fn develop_binned(&self, k: usize, clip: f32) -> Result<Option<Rgb32f>> {
        Ok(self.bin(k, clip, true, false)?.map(|(img, _)| img))
    }

    /// Like [`RawImage::develop_binned`], with every channel the mean of its block's samples, and the
    /// clip mask: per output pixel, bits [`crate::highlight::CLIPPED_R`] / `_G` / `_B` for the colours
    /// with a sample at or above `clip` in the block. Hand both to [`crate::highlight::reconstruct_masked`].
    pub fn develop_binned_masked(&self, k: usize, clip: f32) -> Result<Option<(Rgb32f, Vec<u8>)>> {
        self.bin(k, clip, false, false)
    }

    /// [`RawImage::develop_binned_masked`] with the colour planes of a Bayer mosaic moved onto the block's centre. Its red
    /// and blue samples lie half a sensor pixel to either side of the centre, so on a hard edge one output row took its
    /// red from the dark side and its blue from the bright side: a coloured line that a full-size render doesn't have.
    /// At the edges of clipped areas red and blue also follow green's shape (`follow_green`); elsewhere, and in every
    /// frame without a clipped sample, the blocks are the aligned means alone.
    pub fn develop_binned_masked_aligned(&self, k: usize, clip: f32) -> Result<Option<(Rgb32f, Vec<u8>)>> {
        self.bin(k, clip, false, true)
    }

    /// The binned image and its clip mask; `keep_max`: a channel with a clipped sample takes the
    /// block's maximum sample of the colour instead of the mean.
    fn bin(&self, k: usize, clip: f32, keep_max: bool, align: bool) -> Result<Option<(Rgb32f, Vec<u8>)>> {
        self.bin_with(k, clip, keep_max, true, align)
    }

    /// [`Self::bin`]; `fast: false` takes the general per-block loop for every row (the reference the tests compare the
    /// per-colour row accumulation against).
    fn bin_with(&self, k: usize, clip: f32, keep_max: bool, fast: bool, align: bool) -> Result<Option<(Rgb32f, Vec<u8>)>> {
        self.validate()?;
        if !self.can_bin(k) {
            return Ok(None);
        }
        if self.merged_rgb() {
            return self.bin_merged_rgb(k, clip, keep_max);
        }
        let Some(cfa) = &self.cfa else { return Ok(None) };
        let Some(BinGeometry { list3, a, c, crop, bw, bh }) = self.bin_geometry(k) else { return Ok(None) };
        // Opcode lists 1/2 need the normalised copy (already per site, as everything below); plain files are normalised
        // row by row with the same per-site rule ([`SiteNorm`]).
        let norm: Option<Normalized> =
            if self.opcodes.pending_list1().is_empty() && self.opcodes.list2.is_empty() { None } else { Some(self.normalized()?) };
        let cfa = cfa.shifted(a.x, a.y);
        let norms = SiteNorms::new(self);
        // colour of every sample of a block, per pattern phase of the block's corner
        let (pw, ph) = (cfa.width, cfa.height);
        let layouts: Vec<(Vec<u8>, [f32; 3])> = (0..ph)
            .flat_map(|j| (0..pw).map(move |i| (i, j)))
            .map(|(i, j)| {
                let (l, n) = block_layout(&cfa, i, j, k);
                (l, n.map(|n| 1.0 / n.max(1) as f32))
            })
            .collect();
        let wlen = bw * k;
        // With `k` a multiple of the pattern's width (every even `k` on a Bayer sensor, a multiple of 6 on X-Trans) the
        // blocks of a row all start at the same pattern phase: one layout serves the whole row, and the sums run as per-colour
        // rows over the block columns instead of a loop over the `k × k` samples of each block.
        let same_phase = fast && k.is_multiple_of(pw);
        let mut out = Rgb32f::new(bw, bh);
        let mut mask = vec![0u8; bw * bh];
        let work = |scratch: &mut BinScratch, (by, (row, mrow)): (usize, (&mut [[f32; 3]], &mut [u8]))| {
            let BinScratch { rows, sum, max } = scratch;
            // the block row's k sample rows, normalised
            for dy in 0..k {
                let y = c.y + by * k + dy;
                let dst = &mut rows[dy * wlen..(dy + 1) * wlen];
                let start = (a.y + y) * self.width + a.x + c.x;
                match (&norm, &self.data) {
                    (Some(nm), _) => match nm.data.get(y * nm.width + c.x..).and_then(|r| r.get(..wlen)) {
                        Some(src) => dst.copy_from_slice(src),
                        None => dst.fill(0.0),
                    },
                    (None, RawData::U16(d)) => match d.get(start..).and_then(|r| r.get(..wlen)) {
                        Some(src) => norms.fill(&self.black, dst, src, c.x, y, f32::from),
                        None => dst.fill(0.0),
                    },
                    (None, RawData::F32(d)) => match d.get(start..).and_then(|r| r.get(..wlen)) {
                        Some(src) => norms.fill(&self.black, dst, src, c.x, y, |v| v),
                        None => dst.fill(0.0),
                    },
                }
            }
            let py = (c.y + by * k) % ph;
            if same_phase {
                let (layout, inv) = &layouts[py * pw + c.x % pw];
                for (s, m) in sum.iter_mut().zip(max.iter_mut()) {
                    s.fill(0.0);
                    m.fill(f32::MIN);
                }
                // each accumulator sees its block's samples of the colour in the order of the loop over the block
                // (rows, then columns), as in the general loop below: the same sums, bit for bit
                for dy in 0..k {
                    let src = &rows[dy * wlen..(dy + 1) * wlen];
                    for dx in 0..k {
                        let col = layout.get(dy * k + dx).map_or(0, |&c| usize::from(c).min(2));
                        let (Some(sum), Some(max)) = (sum.get_mut(col), max.get_mut(col)) else { continue };
                        for ((&v, s), m) in src[dx..].iter().step_by(k).zip(sum.iter_mut()).zip(max.iter_mut()) {
                            *s += v;
                            *m = m.max(v);
                        }
                    }
                }
                for (bx, (px, m)) in row.iter_mut().zip(mrow.iter_mut()).enumerate() {
                    for ch in 0..3 {
                        finish_channel!(sum[ch][bx], max[ch][bx], inv[ch], clip, keep_max, px[ch], *m, ch);
                    }
                }
                return;
            }
            for (bx, (px, m)) in row.iter_mut().zip(mrow.iter_mut()).enumerate() {
                let (layout, inv) = &layouts[py * pw + (c.x + bx * k) % pw];
                let (mut sum, mut max) = ([0f32; 3], [f32::MIN; 3]);
                for dy in 0..k {
                    let src = &rows[dy * wlen + bx * k..][..k];
                    for (&v, &col) in src.iter().zip(&layout[dy * k..(dy + 1) * k]) {
                        let col = col as usize;
                        sum[col] += v;
                        max[col] = max[col].max(v);
                    }
                }
                for ch in 0..3 {
                    finish_channel!(sum[ch], max[ch], inv[ch], clip, keep_max, px[ch], *m, ch);
                }
            }
        };
        // one scratch per worker thread, kept for the next row, the next call and the next photo: not one allocation per
        // output row, nor one per split of the work (`for_each_init` called its init hundreds of times per call)
        out.data.par_chunks_mut(bw).zip(mask.par_chunks_mut(bw)).enumerate().for_each(|item| {
            BIN_SCRATCH.with(|cell| match cell.try_borrow_mut() {
                Ok(mut scratch) => {
                    scratch.fit(k * wlen, if same_phase { bw } else { 0 });
                    work(&mut scratch, item);
                }
                // (not reachable: a row's work never starts another one on the same thread)
                Err(_) => work(&mut BinScratch::new(k * wlen, if same_phase { bw } else { 0 }), item),
            })
        });
        if align
            && cfa.is_bayer()
            && let Some((layout, _)) = layouts.get((c.y % ph) * pw + c.x % pw)
        {
            let offsets = plane_offsets(layout, k);
            let means = align_planes(&mut out, offsets);
            // process V16, at the edges of clipped areas: red and blue follow green's shape ([`follow_green`])
            if let Some(means) = means
                && let Some(near) = near_clipped(&mask, bw, bh, REACH.div_ceil(k))
            {
                let (aw, ah) = (a.width, a.height);
                // a normalised sample of the active area, mirror-reflected at its edges (which keeps the pattern)
                let sample = |x: isize, y: isize| -> f32 {
                    let (x, y) = (crate::demosaic::reflect(x, aw), crate::demosaic::reflect(y, ah));
                    let mut v = [0f32; 1];
                    match (&norm, &self.data) {
                        (Some(nm), _) => nm.data.get(y * nm.width + x).copied().unwrap_or(0.0),
                        (None, RawData::U16(d)) => match d.get((a.y + y) * self.width + a.x + x) {
                            Some(&s) => {
                                norms.fill(&self.black, &mut v, &[s], x, y, f32::from);
                                v[0]
                            }
                            None => 0.0,
                        },
                        (None, RawData::F32(d)) => match d.get((a.y + y) * self.width + a.x + x) {
                            Some(&s) => {
                                norms.fill(&self.black, &mut v, &[s], x, y, |v| v);
                                v[0]
                            }
                            None => 0.0,
                        },
                    }
                };
                // green estimated at block (bx, by)'s samples of `colour`, averaged
                let (cx, cy) = (c.x, c.y);
                let green_sites = |bx: usize, by: usize, colour: usize| -> f32 {
                    let (x0, y0) = (cx + bx * k, cy + by * k);
                    let (mut sum, mut n) = (0f32, 0f32);
                    for (t, _) in layout.iter().enumerate().filter(|(_, l)| **l as usize == colour) {
                        sum += green_at(&sample, (x0 + t % k) as isize, (y0 + t / k) as isize);
                        n += 1.0;
                    }
                    if n > 0.0 { sum / n } else { 0.0 }
                };
                follow_green(&mut out, &means, offsets, &near, &green_sites);
            }
        }
        finish_binned(out, mask, &list3, crop, k).map(Some)
    }

    /// 3-spp, no mosaic: merged pixel-shift (NEFX), or the app's own pixel-shift merges (16-bit DNG
    /// on the camera scale, via its [`crate::merge_provenance`] block). A LinearRaw DNG keeps its
    /// own reduced copies and always develops whole, so it is never binned.
    fn merged_rgb(&self) -> bool {
        let merged_dng = self.format == crate::RawFormat::Dng
            && matches!(self.data, RawData::U16(_))
            && self.metadata.software.as_deref() == Some(crate::merge_provenance::software().as_str());
        (self.format == crate::RawFormat::Nef || merged_dng) && self.cpp == 3 && self.cfa.is_none()
    }

    /// [`Self::bin`] for [`Self::merged_rgb`] data: every channel of an output pixel is the mean of the block's samples
    /// of that channel, and a channel is clipped when one of them reaches `clip` (as for a mosaic).
    fn bin_merged_rgb(&self, k: usize, clip: f32, keep_max: bool) -> Result<Option<(Rgb32f, Vec<u8>)>> {
        let RawData::U16(data) = &self.data else { return Ok(None) };
        // a black level that varies by row, column or position needs every sample's own place
        let black = &self.black;
        if !black.delta_h.is_empty() || !black.delta_v.is_empty() || black.repeat_rows > 1 || black.repeat_cols > 1 {
            return Ok(None);
        }
        let Some(BinGeometry { list3, a, c, crop, bw, bh }) = self.bin_geometry(k) else { return Ok(None) };
        // each channel against its own black and white level, by the rule of `normalized` and the three-sample develop
        let norms: [SiteNorm; 3] = std::array::from_fn(|s| SiteNorm::new(self.white_at(s), black.at(0, 0, s, 3)));
        let inv_n = 1.0 / k.saturating_mul(k) as f32;
        let mut out = Rgb32f::new(bw, bh);
        let mut mask = vec![0u8; bw * bh];
        out.data.par_chunks_mut(bw).zip(mask.par_chunks_mut(bw)).enumerate().for_each(|(by, (row, mrow))| {
            // the block row's `k` source rows (`validate` has checked that the data hold the active area, so none is
            // missing; one that were would count as no samples: a sum of 0 and a maximum of 0)
            let rows: Vec<&[u16]> = (0..k)
                .map(|dy| {
                    let start = ((a.y + c.y + by * k + dy) * self.width + a.x + c.x) * 3;
                    data.get(start..start + bw * k * 3).unwrap_or_default()
                })
                .collect();
            for (bx, (px, m)) in row.iter_mut().zip(mrow.iter_mut()).enumerate() {
                let (mut sum, mut max) = ([0f32; 3], [0u16; 3]);
                for line in &rows {
                    for pixel in line.get(bx * k * 3..(bx + 1) * k * 3).unwrap_or_default().as_chunks::<3>().0 {
                        for (s, &v) in pixel.iter().enumerate() {
                            sum[s] += f32::from(v);
                            max[s] = max[s].max(v);
                        }
                    }
                }
                for ch in 0..3 {
                    let top = norms[ch].apply(f32::from(max[ch]));
                    let clipped = top >= clip;
                    px[ch] = if clipped && keep_max { top } else { norms[ch].apply(sum[ch] * inv_n) };
                    *m |= u8::from(clipped) << ch;
                }
            }
        });
        finish_binned(out, mask, &list3, crop, k).map(Some)
    }
}

/// What `bin` and `bin_merged_rgb` share: `OpcodeList3` re-expressed for the binned image and the region to bin.
struct BinGeometry {
    /// `OpcodeList3` for the binned image ([`crate::opcodes::Opcode::binned`]).
    list3: Vec<crate::opcodes::Opcode>,
    /// The active area.
    a: crate::Rect,
    /// The part of the active area that is binned: the default crop, or all of it when `list3` is to be applied first
    /// (it is cropped after: [`finish_binned`]).
    c: crate::Rect,
    /// The default crop (relative to the active area); the whole active area when it is smaller than one block.
    crop: crate::Rect,
    /// The binned image's size: whole blocks of `c`.
    bw: usize,
    bh: usize,
}

impl RawImage {
    /// The last steps of binned development for camera RGB made some other way (a denoiser that demosaics too): `rgb`
    /// is the whole active area as `k × k` block means (whole blocks, from the area's corner: `width / k` by
    /// `height / k`), as [`Self::develop_binned`] makes it for a file with an `OpcodeList3`. Applies that list
    /// re-expressed for the binned scale, then the default crop at that scale, and so gives exactly the size and place
    /// the binned development has. `None` when this file's binned development is not made that way: it cannot bin by
    /// `k`, its `OpcodeList3` needs every pixel, it has none (the default crop alone is then binned: read that part of
    /// the picture instead), or `rgb` is not the size said.
    pub fn finish_binned_demosaiced(&self, rgb: Rgb32f, k: usize) -> Option<Rgb32f> {
        if !self.can_bin(k) {
            return None;
        }
        let BinGeometry { list3, crop, bw, bh, .. } = self.bin_geometry(k)?;
        if list3.is_empty() || (rgb.width, rgb.height) != (bw, bh) {
            return None;
        }
        // (a list whose warp cannot get its buffer reads as one that is not binned this way: the caller develops the plain way,
        // which reports the memory error)
        finish_binned(rgb, vec![0u8; bw * bh], &list3, crop, k).ok().map(|(rgb, _)| rgb)
    }

    /// The geometry of binning `k × k` blocks, or `None` when `OpcodeList3` holds an operation that needs every pixel
    /// ([`crate::opcodes::Opcode::binned`]) or fewer than one block fits (`k` is 0, or the region is under `k` across).
    fn bin_geometry(&self, k: usize) -> Option<BinGeometry> {
        // `OpcodeList3` (lens shading as a gain map, lens corrections) works on the demosaiced active area: its
        // operations re-expressed for the binned image, or a full-size develop when one needs every pixel
        let a = self.active_area;
        let list3 = self.opcodes.list3.iter().map(|op| op.binned(k, a.width, a.height)).collect::<Option<Vec<_>>>()?;
        let whole = crate::Rect::new(0, 0, a.width, a.height);
        let crop = self.crop.default_crop(a.width, a.height, k);
        // bin the default crop (relative to the active area) only, or all of it for `OpcodeList3` (cropped after)
        let c = if list3.is_empty() { crop } else { whole };
        let (bw, bh) = (c.width.checked_div(k)?, c.height.checked_div(k)?);
        (bw > 0 && bh > 0).then_some(BinGeometry { list3, a, c, crop, bw, bh })
    }
}

/// How the raw samples of one row become normalised ones: each site by [`SiteNorm`], the rule of
/// [`RawImage::normalized`], with the per-site tables worked out once per image so that the row loops keep their shape.
enum SiteNorms {
    /// One black level for every site (the common case, and one value for all sites of a Nikon): one rule.
    Uniform(SiteNorm),
    /// The black level repeats over `rows × cols` sites (a Nikon's R, G1, G2, B): one rule per site, row-major.
    Periodic { sites: Vec<SiteNorm>, rows: usize, cols: usize },
    /// Per-row or per-column deltas on the black level: every sample's own black.
    PerSample { white: f32 },
}

impl SiteNorms {
    fn new(raw: &RawImage) -> SiteNorms {
        let (black, white) = (&raw.black, raw.white_at(0));
        let first = black.at(0, 0, 0, 1);
        if !black.delta_h.is_empty() || !black.delta_v.is_empty() {
            return SiteNorms::PerSample { white };
        }
        if black.values.iter().all(|&v| v == first) {
            return SiteNorms::Uniform(SiteNorm::new(white, first));
        }
        // (`validate` has checked that the values fit the repeat pattern: `rows × cols` of them)
        let (rows, cols) = (black.repeat_rows.max(1), black.repeat_cols.max(1));
        let sites = (0..rows).flat_map(|y| (0..cols).map(move |x| (x, y))).map(|(x, y)| SiteNorm::new(white, black.at(x, y, 0, 1))).collect();
        SiteNorms::Periodic { sites, rows, cols }
    }

    /// Normalises the `src.len()` samples of active-area row `y` that start at column `x0` into `dst` (the same length),
    /// `to_f32` taking each to a float.
    #[inline(always)]
    fn fill<T: Copy>(&self, black: &BlackLevel, dst: &mut [f32], src: &[T], x0: usize, y: usize, to_f32: impl Fn(T) -> f32) {
        match self {
            SiteNorms::Uniform(site) => {
                for (o, &v) in dst.iter_mut().zip(src) {
                    *o = site.apply(to_f32(v));
                }
            }
            SiteNorms::Periodic { sites, rows, cols } => {
                let Some(row) = sites.get((y % rows) * cols..).and_then(|r| r.get(..*cols)) else { return dst.fill(0.0) };
                for ((o, &v), site) in dst.iter_mut().zip(src).zip(row.iter().cycle().skip(x0 % cols)) {
                    *o = site.apply(to_f32(v));
                }
            }
            SiteNorms::PerSample { white } => {
                for (x, (o, &v)) in dst.iter_mut().zip(src).enumerate() {
                    *o = SiteNorm::new(*white, black.at(x0 + x, y, 0, 1)).apply(to_f32(v));
                }
            }
        }
    }
}

/// The binned image's last steps: `list3` (already re-expressed for the binned scale), then the default crop at that
/// scale when `list3` made the whole active area be binned.
fn finish_binned(mut out: Rgb32f, mask: Vec<u8>, list3: &[crate::opcodes::Opcode], crop: crate::Rect, k: usize) -> crate::Result<(Rgb32f, Vec<u8>)> {
    if list3.is_empty() {
        return Ok((out, mask));
    }
    let (bw, bh) = (out.width, out.height);
    crate::opcodes::apply_list3(list3, &mut out).map_err(crate::develop_alloc_error)?;
    let (x0, y0) = ((crop.x / k).min(bw - 1), (crop.y / k).min(bh - 1));
    let (cw, ch) = ((crop.width / k).clamp(1, bw - x0), (crop.height / k).clamp(1, bh - y0));
    if (x0, y0, cw, ch) == (0, 0, bw, bh) {
        return Ok((out, mask));
    }
    let mask = (y0..y0 + ch).flat_map(|y| mask[y * bw + x0..y * bw + x0 + cw].iter().copied()).collect();
    Ok((out.into_crop(x0, y0, cw, ch), mask))
}

/// What one worker needs to bin a block row: the `k` normalised sample rows, and (when the row's blocks all start at
/// the same pattern phase) the per-colour sums and maxima of the row's blocks.
struct BinScratch {
    rows: Vec<f32>,
    sum: [Vec<f32>; 3],
    max: [Vec<f32>; 3],
}

impl BinScratch {
    fn new(rows: usize, blocks: usize) -> BinScratch {
        BinScratch { rows: vec![0.0; rows], sum: std::array::from_fn(|_| vec![0.0; blocks]), max: std::array::from_fn(|_| vec![0.0; blocks]) }
    }

    /// Sized for a block row of `rows` samples and `blocks` blocks (every element is written before it is read).
    fn fit(&mut self, rows: usize, blocks: usize) {
        self.rows.resize(rows, 0.0);
        for v in self.sum.iter_mut().chain(self.max.iter_mut()) {
            v.resize(blocks, 0.0);
        }
    }
}

thread_local! {
    /// One [`BinScratch`] per worker thread, kept between rows, calls and photos. Retains the
    /// largest binned so far: at most `k × W + 6 × W / k` `f32` for width `W` (a few hundred KB for
    /// 24 MP at `k = 4`) — bounded by width and `k`, not by call count.
    static BIN_SCRATCH: std::cell::RefCell<BinScratch> = const { std::cell::RefCell::new(BinScratch { rows: Vec::new(), sum: [Vec::new(), Vec::new(), Vec::new()], max: [Vec::new(), Vec::new(), Vec::new()] }) };
}

/// How far each colour's samples lie from the centre of a `k × k` block, in blocks, `(x, y)`.
fn plane_offsets(layout: &[u8], k: usize) -> [(f32, f32); 3] {
    let centre = (k as f32 - 1.0) / 2.0;
    std::array::from_fn(|c| {
        let (mut x, mut y, mut n) = (0f32, 0f32, 0f32);
        for (t, _) in layout.iter().enumerate().filter(|(_, l)| **l as usize == c) {
            x += (t % k) as f32;
            y += (t / k) as f32;
            n += 1.0;
        }
        if n > 0.0 { ((x / n - centre) / k as f32, (y / n - centre) / k as f32) } else { (0.0, 0.0) }
    })
}

/// How far (sensor pixels) from a clipped sample [`follow_green`] reaches: the reach of process V16's full-size demosaic
/// near clipped samples (its candidates read 3 px around and their homogeneity 3 px more, `demosaic::ahd`). An edge
/// in front of a clipped sky is often a few pixels short of the clipping: the sky dims toward it.
const REACH: usize = 6;
/// [`follow_green`] blends from the aligned means (below `.0` of the white) to green's shape (above `.1`) by how bright
/// the green at a colour's sites is. A ratio to a green that noise dominates comes out too high on average: red went up
/// about 4 % around glints on a dark noisy surface (catchlights in an eye), a magenta cast.
const GUIDE_DARK: (f32, f32) = (0.03, 0.12);
/// Added to both sides of [`follow_green`]'s ratio (of the white), so that it stays finite at black.
const RATIO_FLOOR: f32 = 1e-3;
/// Added to [`green_at`]'s gradients (of the white), so that a flat area weighs both directions alike.
const GRADIENT_FLOOR: f32 = 1e-3;
/// Block rows [`follow_green`] works on at a time (it estimates green at each needed block once per band).
const BAND: usize = 16;

/// Which blocks of a `w × h` binned image lie within `reach` blocks (a square) of both a block holding a clipped sample
/// (`mask`) and one holding none: the edges of clipped areas, inside and out (deep inside one there is no edge, and the
/// highlight rebuild sets the colour). `None` when no block holds a clipped sample.
fn near_clipped(mask: &[u8], w: usize, h: usize, reach: usize) -> Option<Vec<bool>> {
    if w == 0 || h == 0 || mask.len() != w * h {
        return None;
    }
    // the rows holding a clipped block (the others are skipped)
    let held: Vec<bool> = mask.par_chunks(w).map(|row| row.iter().any(|&m| m != 0)).collect();
    if !held.contains(&true) {
        return None;
    }
    // along the rows: how many clipped blocks lie within `reach`
    let mut rows = vec![0u16; w * h];
    rows.par_chunks_mut(w).zip(mask.par_chunks(w)).zip(held.par_iter()).for_each(|((dst, src), &held)| {
        if !held {
            return;
        }
        let clipped = |x: usize| u16::from(src.get(x).is_some_and(|&m| m != 0));
        let mut count = (0..reach).fold(0u16, |n, x| n.saturating_add(clipped(x)));
        for (x, d) in dst.iter_mut().enumerate() {
            count = count.saturating_add(clipped(x + reach));
            *d = count;
            if x >= reach {
                count = count.saturating_sub(clipped(x - reach));
            }
        }
    });
    // and down the columns: near where the square holds both kinds of block
    let mut near = vec![false; w * h];
    near.par_chunks_mut(w).enumerate().for_each_init(
        || vec![0u16; w],
        |sum, (y, dst)| {
            let span = y.saturating_sub(reach)..(y + reach + 1).min(h);
            if !held.get(span.clone()).is_some_and(|rows| rows.contains(&true)) {
                return;
            }
            sum.iter_mut().for_each(|s| *s = 0);
            let tall = span.len();
            for yy in span.filter(|&yy| held.get(yy).copied().unwrap_or(false)) {
                if let Some(src) = rows.get(yy * w..(yy + 1) * w) {
                    for (s, &n) in sum.iter_mut().zip(src) {
                        *s = s.saturating_add(n);
                    }
                }
            }
            for (x, (d, &n)) in dst.iter_mut().zip(sum.iter()).enumerate() {
                let wide = (x + reach + 1).min(w) - x.saturating_sub(reach);
                *d = n > 0 && usize::from(n) < wide * tall;
            }
        },
    );
    Some(near)
}

#[inline]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Green estimated at the red or blue site `(x, y)` of a Bayer mosaic read through `at`: the horizontal and the vertical
/// estimate (the mean of the two greens on either side), each weighted by how smooth its direction is (green's step
/// across the site and the site colour's second difference), so that next to an edge it follows the side the site
/// lies on.
fn green_at(at: &impl Fn(isize, isize) -> f32, x: isize, y: isize) -> f32 {
    let (l, r, u, d) = (at(x - 1, y), at(x + 1, y), at(x, y - 1), at(x, y + 1));
    let own = 2.0 * at(x, y);
    let dh = (l - r).abs() + (own - at(x - 2, y) - at(x + 2, y)).abs();
    let dv = (u - d).abs() + (own - at(x, y - 2) - at(x, y + 2)).abs();
    let (wh, wv) = (1.0 / (dh + GRADIENT_FLOOR), 1.0 / (dv + GRADIENT_FLOOR));
    let g = ((l + r) * 0.5 * wh + (u + d) * 0.5 * wv) / (wh + wv);
    if g.is_finite() { g } else { 0.0 }
}

/// Process V16, the blocks `near` marks (the edges of clipped areas, [`near_clipped`]): red and blue take green's shape.
/// [`align_planes`] reads each of them between its own block's samples and the next block's, which on a steep edge
/// takes red from more of one side than green and blue from more of the other: a lavender line where dark branches
/// cross a bright sky at fit size (the sky near its clip, the edge's blocks holding no clipped sample themselves). Here
/// each is the block's green (`means`, before alignment) times its ratio to green at its own sites, both read at the
/// block's centre with [`align_planes`]' weights (`green_sites(x, y, c)`: green estimated at block `(x, y)`'s sites of
/// colour `c`), kept within the neighbouring blocks' means and blended in by [`GUIDE_DARK`]. A ratio, not a difference:
/// across an edge from dark to near-clip the colour's ratio to green stays put, its difference doesn't.
fn follow_green(
    img: &mut Rgb32f,
    means: &Rgb32f,
    offsets: [(f32, f32); 3],
    near: &[bool],
    green_sites: &(dyn Fn(usize, usize, usize) -> f32 + Sync),
) {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 || near.len() != w * h || means.data.len() != w * h {
        return;
    }
    let at = |x: usize, y: usize| means.data.get(y * w + x).copied().unwrap_or([0.0; 3]);
    img.data.par_chunks_mut(w * BAND).zip(near.par_chunks(w * BAND)).enumerate().for_each(|(band, (rows, near_rows))| {
        if !near_rows.contains(&true) {
            return;
        }
        // green at the sites of each block the band reads (its rows and one either side), estimated once:
        // [red's sites, blue's sites], NaN until needed
        let y0 = band * BAND;
        let g0 = y0.saturating_sub(1);
        let mut guides = vec![[f32::NAN; 2]; (BAND + 2) * w];
        for (r, (row, near_row)) in rows.chunks_mut(w).zip(near_rows.chunks(w)).enumerate() {
            let y = y0 + r;
            for (x, (px, _)) in row.iter_mut().zip(near_row).enumerate().filter(|(_, (_, near))| **near) {
                let green = at(x, y)[1];
                for (slot, c) in [(0usize, 0usize), (1, 2)] {
                    let Some(&(dx, dy)) = offsets.get(c) else { continue };
                    if dx == 0.0 && dy == 0.0 {
                        continue;
                    }
                    let nx = if dx > 0.0 { x.saturating_sub(1) } else { (x + 1).min(w - 1) };
                    let ny = if dy > 0.0 { y.saturating_sub(1) } else { (y + 1).min(h - 1) };
                    let (ax, ay) = (dx.abs(), dy.abs());
                    let taps = [(x, y, (1.0 - ax) * (1.0 - ay)), (nx, y, ax * (1.0 - ay)), (x, ny, (1.0 - ax) * ay), (nx, ny, ax * ay)];
                    let (mut own, mut guide, mut lo, mut hi) = (0f32, 0f32, f32::INFINITY, f32::NEG_INFINITY);
                    for (tx, ty, k) in taps {
                        let v = at(tx, ty)[c];
                        own += k * v;
                        let g = match ty.checked_sub(g0).and_then(|row| guides.get_mut(row * w + tx)) {
                            Some(cached) if !cached[slot].is_nan() => cached[slot],
                            Some(cached) => {
                                cached[slot] = green_sites(tx, ty, c);
                                cached[slot]
                            }
                            None => green_sites(tx, ty, c),
                        };
                        guide += k * g;
                        lo = lo.min(v);
                        hi = hi.max(v);
                    }
                    let v = green * (own + RATIO_FLOOR) / (guide.max(0.0) + RATIO_FLOOR);
                    if v.is_finite() {
                        let v = crate::demosaic::clamp_between(v, lo, hi);
                        px[c] += (v - px[c]) * smoothstep(GUIDE_DARK.0, GUIDE_DARK.1, guide);
                    }
                }
            }
        }
    });
}

/// Each colour plane read at the blocks' centres: between a block's own value (which lies `offsets` away from its
/// centre) and the neighbouring block's on the other side of it. Returns the block means as they were (`None`: nothing
/// to align).
fn align_planes(img: &mut Rgb32f, offsets: [(f32, f32); 3]) -> Option<Rgb32f> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 || offsets.iter().all(|&(x, y)| x == 0.0 && y == 0.0) {
        return None;
    }
    let src = img.clone();
    let at = |x: usize, y: usize, c: usize| src.data.get(y * w + x).map_or(0.0, |p| p[c]);
    img.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            for (c, &(dx, dy)) in offsets.iter().enumerate() {
                if dx == 0.0 && dy == 0.0 {
                    continue;
                }
                let nx = if dx > 0.0 { x.saturating_sub(1) } else { (x + 1).min(w - 1) };
                let ny = if dy > 0.0 { y.saturating_sub(1) } else { (y + 1).min(h - 1) };
                let (ax, ay) = (dx.abs(), dy.abs());
                px[c] =
                    at(x, y, c) * (1.0 - ax) * (1.0 - ay) + at(nx, y, c) * ax * (1.0 - ay) + at(x, ny, c) * (1.0 - ax) * ay + at(nx, ny, c) * ax * ay;
            }
        }
    });
    Some(src)
}

/// Colours of the `k × k` samples of a block whose corner sits at pattern position `(i, j)`
/// (row-major) and the count of each colour.
fn block_layout(cfa: &crate::Cfa, i: usize, j: usize, k: usize) -> (Vec<u8>, [u32; 3]) {
    let mut n = [0u32; 3];
    let l: Vec<u8> = (0..k * k)
        .map(|t| {
            let c = cfa.color_at(i + t % k, j + t / k).min(2);
            n[c as usize] += 1;
            c
        })
        .collect();
    (l, n)
}

#[cfg(test)]
mod tests {
    use super::MAX_BIN_FACTOR;
    use crate::demosaic::mosaic_from_rgb;
    use crate::*;

    fn raw_from(n: &Normalized, black: f32, white: f32) -> RawImage {
        let data = n.data.iter().map(|&v| (v * (white - black) + black).round() as u16).collect();
        RawImage {
            format: RawFormat::Dng,
            width: n.width,
            height: n.height,
            cpp: 1,
            data: RawData::U16(data),
            cfa: n.cfa.clone(),
            bits: 14,
            black: BlackLevel::uniform(black),
            white: vec![white],
            active_area: Rect::new(0, 0, n.width, n.height),
            crop: Rect::new(0, 0, n.width, n.height),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: OpcodeLists::default(),
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
        }
    }

    /// A hard edge through the middle of the blocks: the plain block has its red from above the edge and its blue from
    /// below (the coloured line of a reduced-size render), the aligned one nearly the same in both.
    #[test]
    fn aligned_binning_keeps_a_hard_edge_free_of_colour() {
        let img = Rgb32f::from_fn(24, 24, |_, y| if y < 9 { [0.02; 3] } else { [0.8; 3] });
        let raw = raw_from(&mosaic_from_rgb(&img, &Cfa::bayer("RGGB").unwrap()), 0.0, 16383.0);
        let plain = raw.develop_binned_masked(2, 0.99).unwrap().unwrap().0;
        let aligned = raw.develop_binned_masked_aligned(2, 0.99).unwrap().unwrap().0;
        let spread = |i: &Rgb32f| (i.get(5, 4)[2] - i.get(5, 4)[0]).abs();
        assert!(spread(&plain) > 0.7, "{:?}", plain.get(5, 4));
        assert!(spread(&aligned) < 0.6 * spread(&plain), "{:?}", aligned.get(5, 4));
        // away from the edge nothing moves
        assert_eq!(aligned.get(5, 1), plain.get(5, 1));
        assert_eq!(aligned.get(5, 9), plain.get(5, 9));
    }

    #[test]
    fn binning_matches_block_means_and_keeps_clipping() {
        let img = Rgb32f::from_fn(24, 18, |x, y| [0.1 + x as f32 * 0.01, 0.2 + y as f32 * 0.01, 0.3]);
        let mut raw = raw_from(&mosaic_from_rgb(&img, &Cfa::bayer("GRBG").unwrap()), 512.0, 16383.0);
        assert!(raw.can_bin(2) && raw.can_bin(4) && !raw.can_bin(3));
        let b = raw.develop_binned(2, 0.99).unwrap().unwrap();
        assert_eq!((b.width, b.height), (12, 9));
        let p = b.get(3, 2);
        // red sample of block (3,2) under GRBG is at (7,4); blue at (6,5); greens average (6,4)+(7,5)
        assert!((p[0] - img.get(7, 4)[0]).abs() < 1e-3, "{p:?}");
        assert!((p[2] - 0.3).abs() < 1e-3);
        assert!((p[1] - (img.get(6, 4)[1] + img.get(7, 5)[1]) / 2.0).abs() < 1e-3);
        // a single clipped green sample keeps the block's green clipped
        if let RawData::U16(d) = &mut raw.data {
            d[4 * 24 + 6] = 16383;
        }
        assert!(raw.develop_binned(2, 0.99).unwrap().unwrap().get(3, 2)[1] >= 0.99);
        // default crop is honoured at the binned scale
        raw.crop = Rect::new(2, 2, 20, 12);
        let c = raw.develop_binned(2, 0.99).unwrap().unwrap();
        assert_eq!((c.width, c.height), (10, 6));
        // X-Trans: 3×3 blocks hold all colours, 2×2 don't
        let x = raw_from(&mosaic_from_rgb(&img, &Cfa::xtrans()), 0.0, 1000.0);
        assert!(x.can_bin(3) && x.can_bin(6) && !x.can_bin(2));
        let xb = x.develop_binned(3, 0.99).unwrap().unwrap();
        assert_eq!((xb.width, xb.height), (8, 6));
        assert!((xb.get(4, 3)[2] - 0.3).abs() < 2e-3);
    }

    /// Issue #548: specular points that clip one green sample in some 8 × 8 blocks of a grey surface.
    /// Taking the block's maximum makes those blocks' green the clip level, which reconstruction then
    /// keeps (a green speckle); the masked binning keeps the mean and marks the green as clipped.
    #[test]
    fn clipping_is_decided_before_averaging() {
        let img = Rgb32f::filled(64, 64, [0.3, 0.3, 0.3]);
        let mut raw = raw_from(&mosaic_from_rgb(&img, &Cfa::bayer("RGGB").unwrap()), 0.0, 4095.0);
        if let RawData::U16(d) = &mut raw.data {
            // one green sample (RGGB: odd column of an even row) in every other block
            for by in 0..8 {
                for bx in (by % 2..8).step_by(2) {
                    d[(by * 8 + 2) * 64 + bx * 8 + 3] = 4095;
                }
            }
        }
        let wb = [1.0f32; 3];
        let (mut masked, mask) = raw.develop_binned_masked(8, 0.99).unwrap().unwrap();
        assert_eq!(mask.len(), 64);
        assert_eq!(mask.iter().filter(|&&m| m == highlight::CLIPPED_G).count(), 32);
        assert!(mask.iter().all(|&m| m & (highlight::CLIPPED_R | highlight::CLIPPED_B) == 0));
        // the clipped block's green is its mean: (31 · 0.3 + 1) / 32
        assert!((masked.get(0, 0)[1] - (31.0 * 0.3 + 1.0) / 32.0).abs() < 1e-3, "{:?}", masked.get(0, 0));
        assert_eq!(highlight::reconstruct_masked(&mut masked, wb, 0.99, [1.0; 3], &mask), 32);
        let green = |img: &Rgb32f| img.data.iter().map(|p| p[1] / p[0]).fold(0.0f32, f32::max);
        // (no more than the mean itself: the clipped sample counts at the clip level)
        assert!(green(&masked) < 1.08, "green excess {}", green(&masked));
        // the maximum rule: a green speckle at the clip level
        let mut max = raw.develop_binned(8, 0.99).unwrap().unwrap();
        assert!(max.get(0, 0)[1] >= 0.99);
        highlight::reconstruct(&mut max, wb, 0.99);
        assert!(green(&max) > 3.0, "{}", green(&max));
        // without clipped samples both are the same plain means, and the mask is empty
        let clean = raw_from(&mosaic_from_rgb(&img, &Cfa::bayer("RGGB").unwrap()), 0.0, 4095.0);
        let (a, m) = clean.develop_binned_masked(8, 0.99).unwrap().unwrap();
        assert!(m.iter().all(|&v| v == 0));
        assert!(a.data == clean.develop_binned(8, 0.99).unwrap().unwrap().data);
    }

    /// Per-colour row accumulation must match the general loop bit for bit (same mask): all Bayer
    /// orders + X-Trans, `k` 2..8, odd sizes, crop/area offsets, clip-level samples, both
    /// `keep_max`, uniform and varying black, U16 and F32.
    #[test]
    fn per_colour_rows_equal_the_general_loop_bit_for_bit() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = move || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as u32
        };
        let patterns = [
            (Cfa::bayer("RGGB").unwrap(), vec![2usize, 4, 6, 8]),
            (Cfa::bayer("GRBG").unwrap(), vec![2, 4, 6]),
            (Cfa::bayer("BGGR").unwrap(), vec![2, 4]),
            (Cfa::bayer("GBRG").unwrap(), vec![2, 4, 8]),
            (Cfa::xtrans(), vec![3, 6]),
        ];
        let blacks = [
            BlackLevel::uniform(100.0),
            BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![90.0, 100.0, 110.0, 120.0], delta_h: vec![], delta_v: vec![] },
            BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![100.0], delta_h: (0..120).map(|i| (i % 5) as f32).collect(), delta_v: vec![] },
        ];
        let (mut compared, mut fast_rows) = (0, 0);
        for (cfa, ks) in &patterns {
            for &k in &ks[..] {
                for (w, h, crop, area) in [(96usize, 64usize, (0usize, 0usize), (0usize, 0usize)), (53, 41, (3, 1), (2, 2)), (40, 30, (1, 0), (0, 1))]
                {
                    for black in &blacks {
                        for float in [false, true] {
                            let img = Rgb32f::filled(w, h, [0.3, 0.3, 0.3]);
                            let mut raw = raw_from(&mosaic_from_rgb(&img, cfa), 100.0, 16383.0);
                            raw.black = black.clone();
                            raw.active_area = Rect::new(area.0, area.1, w - area.0, h - area.1);
                            raw.crop = Rect::new(crop.0, crop.1, w - area.0 - crop.0 - 1, h - area.1 - crop.1 - 1);
                            // noise over the whole range, a fifth of the samples at or above the white level
                            let sample = |r: u32| if r.is_multiple_of(5) { 16383 + r % 300 } else { r % 16000 };
                            raw.data = if float {
                                RawData::F32((0..w * h).map(|_| sample(next()) as f32 + (next() % 100) as f32 / 100.0).collect())
                            } else {
                                RawData::U16((0..w * h).map(|_| sample(next()) as u16).collect())
                            };
                            for (keep_max, clip) in [(true, 0.99f32), (false, 0.99), (true, 0.3), (false, 0.3)] {
                                let fast = raw.bin_with(k, clip, keep_max, true, false).unwrap();
                                let general = raw.bin_with(k, clip, keep_max, false, false).unwrap();
                                let what =
                                    format!("{k}x{k} on {}x{} crop {crop:?} area {area:?} float {float} keep_max {keep_max} clip {clip}", w, h);
                                match (fast, general) {
                                    (None, None) => {}
                                    (Some((a, am)), Some((b, bm))) => {
                                        assert_eq!((a.width, a.height), (b.width, b.height), "{what}");
                                        assert_eq!(am, bm, "mask, {what}");
                                        let bits = |i: &Rgb32f| i.data.iter().flat_map(|p| p.map(f32::to_bits)).collect::<Vec<_>>();
                                        assert_eq!(bits(&a), bits(&b), "{what}");
                                        compared += 1;
                                        fast_rows += usize::from(k.is_multiple_of(cfa.width));
                                    }
                                    _ => panic!("one path binned and the other did not: {what}"),
                                }
                            }
                        }
                    }
                }
            }
        }
        // the test must have exercised both paths: many comparisons, most of them on the same-phase rows
        assert!(compared > 400 && fast_rows > 300, "compared {compared}, same-phase {fast_rows}");
    }

    /// `max >= clip` exactly (both paths, every colour); 4096 and clip 0.5 make the normalised value exact.
    #[test]
    fn a_sample_exactly_at_the_clip_level_is_clipped() {
        let img = Rgb32f::filled(8, 8, [0.1, 0.1, 0.1]);
        let mut raw = raw_from(&mosaic_from_rgb(&img, &Cfa::bayer("RGGB").unwrap()), 0.0, 4096.0);
        // RGGB, k = 2 (block corner at an even phase on every block): R (0,0), G (1,0), G (0,1), B (1,1) of the block (1, 1)
        for (dx, dy, bit) in [(0, 0, highlight::CLIPPED_R), (1, 0, highlight::CLIPPED_G), (0, 1, highlight::CLIPPED_G), (1, 1, highlight::CLIPPED_B)]
        {
            for (value, clipped) in [(2047u16, false), (2048, true), (2049, true)] {
                raw.data = RawData::U16(vec![1000; 64]);
                if let RawData::U16(d) = &mut raw.data {
                    d[(2 + dy) * 8 + 2 + dx] = value;
                }
                for keep_max in [false, true] {
                    for fast in [true, false] {
                        let (out, mask) = raw.bin_with(2, 0.5, keep_max, fast, false).unwrap().unwrap();
                        let what = format!("sample ({dx}, {dy}) = {value}, keep_max {keep_max}, fast {fast}");
                        assert_eq!(mask[4 + 1], if clipped { bit } else { 0 }, "{what}");
                        assert_eq!(mask.iter().filter(|&&m| m != 0).count(), usize::from(clipped), "{what}");
                        let ch = bit.trailing_zeros() as usize;
                        if clipped && keep_max {
                            assert_eq!(out.get(1, 1)[ch], f32::from(value) / 4096.0, "{what}: the maximum");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn binning_matches_demosaic_downscaled_on_smooth_images() {
        let img = Rgb32f::from_fn(64, 48, |x, y| [0.2 + 0.3 * (x as f32 / 64.0), 0.4 - 0.2 * (y as f32 / 48.0), 0.25]);
        let raw = raw_from(&mosaic_from_rgb(&img, &Cfa::bayer("RGGB").unwrap()), 0.0, 4095.0);
        let b = raw.develop_binned(2, 0.99).unwrap().unwrap();
        let full = lcc_raster::resample::half(&raw.develop(Method::Ahd).unwrap());
        for y in 2..b.height - 2 {
            for x in 2..b.width - 2 {
                for c in 0..3 {
                    assert!((b.get(x, y)[c] - full.get(x, y)[c]).abs() < 0.01, "({x},{y})");
                }
            }
        }
    }
    // ---- fidelity of the binned values against the full-size normalisation (review pass 20261207-446b) ----

    /// A deterministic stream of numbers.
    fn lcg(seed: &mut u64) -> u32 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (*seed >> 33) as u32
    }

    /// A mosaic raw of `w × h` samples on `cfa`, the given levels, active area and default crop; `fill(x, y, colour)` gives
    /// each sample in sensor units (the colour of the site by the pattern, anchored at the sensor's corner).
    #[allow(clippy::too_many_arguments)]
    fn mosaic_raw(
        cfa: &Cfa,
        (w, h): (usize, usize),
        black: BlackLevel,
        white: f32,
        area: Rect,
        crop: Rect,
        fill: impl Fn(usize, usize, usize) -> f32,
    ) -> RawImage {
        let img = Rgb32f::filled(w, h, [0.0; 3]);
        let mut raw = raw_from(&mosaic_from_rgb(&img, cfa), 0.0, white);
        raw.black = black;
        raw.active_area = area;
        raw.crop = crop;
        raw.data = RawData::U16(
            (0..w * h).map(|i| (fill(i % w, i / w, usize::from(cfa.color_at(i % w, i / w))).round() as u32).min(65535) as u16).collect(),
        );
        raw
    }

    /// What binning must give, worked out from the full-size [`RawImage::normalized`] mosaic and its own pattern (so
    /// nothing here is shared with the binning's phase, black or scale arithmetic): per colour of each `k × k` block of
    /// the default crop (or the whole active area when the crop is under one block) the mean, and the clip mask.
    fn reference(raw: &RawImage, k: usize, clip: f32) -> (Rgb32f, Vec<u8>) {
        let n = raw.normalized().unwrap();
        let cfa = n.cfa.clone().unwrap();
        let a = raw.active_area;
        let crop = raw.crop.default_crop(a.width, a.height, k);
        let (bw, bh) = (crop.width / k, crop.height / k);
        let mut out = Rgb32f::new(bw, bh);
        let mut mask = vec![0u8; bw * bh];
        for by in 0..bh {
            for bx in 0..bw {
                let (mut sum, mut cnt, mut max) = ([0f32; 3], [0f32; 3], [f32::MIN; 3]);
                for j in 0..k {
                    for i in 0..k {
                        let (x, y) = (crop.x + bx * k + i, crop.y + by * k + j);
                        let ch = usize::from(cfa.color_at(x, y));
                        let v = n.data[y * n.width + x];
                        sum[ch] += v;
                        cnt[ch] += 1.0;
                        max[ch] = max[ch].max(v);
                    }
                }
                for ch in 0..3 {
                    out.data[by * bw + bx][ch] = sum[ch] / cnt[ch];
                    mask[by * bw + bx] |= u8::from(max[ch] >= clip) << ch;
                }
            }
        }
        (out, mask)
    }

    /// Binning `raw` (both loops, both rules) agrees with [`reference`]: the means to float tolerance, the clip mask
    /// exactly, and the keep-max value is the block maximum for a clipped colour.
    fn assert_matches_normalized(raw: &RawImage, k: usize, clip: f32, what: &str) {
        let (want, want_mask) = reference(raw, k, clip);
        for fast in [true, false] {
            let (got, mask) = raw.bin_with(k, clip, false, fast, false).unwrap().unwrap_or_else(|| panic!("not binned: {what}"));
            assert_eq!((got.width, got.height), (want.width, want.height), "{what} fast {fast}");
            assert_eq!(mask, want_mask, "mask: {what} fast {fast}");
            for (i, (g, w)) in got.data.iter().zip(&want.data).enumerate() {
                for ch in 0..3 {
                    assert!(g[ch].is_finite() && (g[ch] - w[ch]).abs() < 2e-5, "block {i} colour {ch}: {} vs {} ({what}, fast {fast})", g[ch], w[ch]);
                }
            }
            // keep_max: clipped colours read the block's maximum, which is at or above the clip level
            let (kept, kmask) = raw.bin_with(k, clip, true, fast, false).unwrap().unwrap();
            assert_eq!(kmask, mask, "{what}");
            for (i, px) in kept.data.iter().enumerate() {
                for ch in 0..3 {
                    assert!(px[ch].is_finite(), "{what}");
                    if mask[i] >> ch & 1 == 1 {
                        assert!(px[ch] >= clip, "{what}: clipped colour {ch} of block {i} reads {} under the clip level", px[ch]);
                    } else {
                        assert!((px[ch] - got.data[i][ch]).abs() < 1e-6, "{what}");
                    }
                }
            }
        }
    }

    /// The black levels of a Nikon-like sensor (R, G1, G2, B in a 2 × 2 repeat) when they differ per site.
    fn site_blacks() -> BlackLevel {
        BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![100.0, 200.0, 300.0, 400.0], delta_h: vec![], delta_v: vec![] }
    }

    /// F01: a sample at the white level reads exactly 1.0 at every colour site when the black levels differ per site, so
    /// the clip test (`max >= clip`, 1.0 for the colour fits) sees it, as the full-size develop's `normalized` does. The
    /// block means of ordinary samples agree with the full-size normalised mosaic's, on every loop and rule.
    #[test]
    fn a_sample_at_white_reads_one_at_every_site_whatever_its_black() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        let area = Rect::new(0, 0, 32, 24);
        // every sample at the white level (4000), blacks 100/200/300/400: ranges 3900/3800/3700/3600
        let raw = mosaic_raw(&cfa, (32, 24), site_blacks(), 4000.0, area, area, |_, _, _| 4000.0);
        let n = raw.normalized().unwrap();
        assert!(n.data.iter().all(|&v| v == 1.0), "the full-size normalisation reads white as 1.0 at every site");
        for k in [2, 4] {
            for fast in [true, false] {
                for keep_max in [true, false] {
                    for clip in [0.99f32, 1.0] {
                        let (out, mask) = raw.bin_with(k, clip, keep_max, fast, false).unwrap().unwrap();
                        let what = format!("k {k} fast {fast} keep_max {keep_max} clip {clip}");
                        assert!(out.data.iter().all(|p| *p == [1.0; 3]), "{what}: {:?}", out.get(0, 0));
                        assert!(mask.iter().all(|&m| m == 0b111), "{what}: clip bits {mask:?}");
                    }
                }
            }
        }
        // one count under white at one site is not clipped at clip 1.0 (and white itself at the other sites still is)
        let mut under = raw.clone();
        if let RawData::U16(d) = &mut under.data {
            d[2 * 32 + 2] = 3999; // R of block (1, 1) at k = 2
        }
        let (_, mask) = under.bin_with(2, 1.0, false, true, false).unwrap().unwrap();
        assert_eq!(mask[16 + 1], 0b110, "the block's red is under white, its greens and blue are not");
        assert_eq!(mask.iter().filter(|&&m| m != 0b111).count(), 1);
    }

    #[test]
    fn binned_block_means_agree_with_the_normalized_mosaic_at_every_black_layout() {
        let mut seed = 0x5eed_0001_u64;
        let white = 4000.0f32;
        let layouts: Vec<(&str, Cfa, Vec<usize>, BlackLevel)> = vec![
            ("bayer, per-site black", Cfa::bayer("RGGB").unwrap(), vec![2, 4, 6], site_blacks()),
            ("bayer, uniform black", Cfa::bayer("GRBG").unwrap(), vec![2, 4], BlackLevel::uniform(250.0)),
            (
                "bayer, per-column black deltas",
                Cfa::bayer("BGGR").unwrap(),
                vec![2, 4],
                BlackLevel {
                    repeat_rows: 2,
                    repeat_cols: 2,
                    values: vec![100.0, 200.0, 300.0, 400.0],
                    delta_h: (0..64).map(|i| (i % 7) as f32 * 3.0).collect(),
                    delta_v: (0..64).map(|i| (i % 5) as f32 * 2.0).collect(),
                },
            ),
            (
                "x-trans, black repeating 2 x 3",
                Cfa::xtrans(),
                vec![3, 4, 6],
                BlackLevel {
                    repeat_rows: 2,
                    repeat_cols: 3,
                    values: vec![100.0, 150.0, 200.0, 250.0, 300.0, 350.0],
                    delta_h: vec![],
                    delta_v: vec![],
                },
            ),
        ];
        for (name, cfa, ks, black) in layouts {
            // (width, height, active area, crop relative to it): odd origins phase the pattern and the black repeat
            for (w, h, area, crop) in [
                (48usize, 36usize, Rect::new(0, 0, 48, 36), Rect::new(0, 0, 48, 36)),
                (49, 37, Rect::new(1, 1, 46, 34), Rect::new(1, 1, 40, 30)),
                (50, 38, Rect::new(3, 2, 44, 34), Rect::new(0, 1, 41, 31)),
            ] {
                let mut raw = mosaic_raw(&cfa, (w, h), black.clone(), white, area, crop, |_, _, _| 0.0);
                // noise over the whole range, a fifth of the samples exactly at white, some above it
                raw.data = RawData::U16(
                    (0..w * h)
                        .map(|_| match lcg(&mut seed) % 5 {
                            0 => 4000,
                            1 => 4000 + (lcg(&mut seed) % 40) as u16,
                            _ => (lcg(&mut seed) % 3900) as u16,
                        })
                        .collect(),
                );
                for &k in &ks {
                    for clip in [0.99f32, 1.0] {
                        assert_matches_normalized(&raw, k, clip, &format!("{name}, {w}x{h} area {area:?} crop {crop:?}, k {k}, clip {clip}"));
                    }
                }
            }
        }
    }

    /// F12: a NaN, infinite or negative-infinite float sample reads as black exactly as in `normalized` (and never as a
    /// clip), on the same-phase rows and on the general loop, with uniform and with per-site black levels.
    #[test]
    fn non_finite_float_samples_read_as_zero_like_normalized() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        for black in
            [BlackLevel::uniform(0.0), BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![0.0, 0.01, 0.02, 0.03], ..Default::default() }]
        {
            let area = Rect::new(0, 0, 16, 16);
            let mut raw = mosaic_raw(&cfa, (16, 16), black, 1.0, area, area, |_, _, _| 0.0);
            let mut data = vec![0.3f32; 16 * 16];
            // (the sample, its place): the same block holds a NaN and an infinity of different colours
            for (v, x, y) in [(f32::NAN, 0, 0), (f32::INFINITY, 1, 0), (f32::NEG_INFINITY, 0, 1), (f32::NAN, 5, 5), (f32::INFINITY, 11, 4)] {
                data[y * 16 + x] = v;
            }
            raw.data = RawData::F32(data);
            let n = raw.normalized().unwrap();
            assert!(n.data.iter().all(|v| v.is_finite()) && n.data[0] == 0.0 && n.data[1] == 0.0 && n.data[16] == 0.0);
            for k in [2, 4] {
                assert_matches_normalized(&raw, k, 0.99, &format!("float with non-finite samples, k {k}"));
                for fast in [true, false] {
                    for keep_max in [true, false] {
                        let (out, mask) = raw.bin_with(k, 0.99, keep_max, fast, false).unwrap().unwrap();
                        assert!(out.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "k {k} fast {fast} keep_max {keep_max}");
                        assert!(mask.iter().all(|&m| m == 0), "a NaN or an infinity is no clipped sample: {mask:?}");
                    }
                }
            }
            // the first block lost three of its four samples to zero: its colours read lower than the grey around it
            let (out, _) = raw.bin_with(2, 0.99, false, true, false).unwrap().unwrap();
            assert!(out.get(0, 0)[0] < 0.01 && out.get(0, 0)[2] > 0.25, "{:?}", out.get(0, 0));
        }
    }

    /// F29/F08 (mutant 14): the pattern is anchored at the sensor's corner, so an active area or default crop that starts
    /// on an odd sample changes which colour the first block's samples are. The absolute colour is checked (a flat
    /// red/green/blue scene: each output channel must read its own colour), so a swapped red and blue would fail.
    #[test]
    fn binned_colours_are_absolute_at_an_odd_active_area_and_crop_origin() {
        let scene = [3200.0f32, 1600.0, 400.0]; // r, g, b of the scene on a 0..4000 scale
        let check = |cfa: &Cfa, ks: &[usize], what: &str| {
            for (area, crop) in [
                (Rect::new(1, 1, 60, 40), Rect::new(0, 0, 60, 40)),
                (Rect::new(0, 0, 61, 41), Rect::new(1, 1, 50, 30)),
                (Rect::new(1, 0, 60, 41), Rect::new(1, 1, 55, 36)),
                (Rect::new(3, 2, 58, 39), Rect::new(1, 2, 50, 30)),
            ] {
                let raw = mosaic_raw(cfa, (61, 41), BlackLevel::uniform(0.0), 4000.0, area, crop, |_, _, c| scene[c]);
                for &k in ks {
                    for fast in [true, false] {
                        let (out, mask) = raw.bin_with(k, 0.99, false, fast, false).unwrap().unwrap();
                        assert!(!out.data.is_empty() && mask.iter().all(|&m| m == 0));
                        for (i, p) in out.data.iter().enumerate() {
                            for ch in 0..3 {
                                assert!(
                                    (p[ch] - scene[ch] / 4000.0).abs() < 1e-4,
                                    "{what}: block {i} channel {ch} reads {} (area {area:?} crop {crop:?} k {k} fast {fast})",
                                    p[ch]
                                );
                            }
                        }
                    }
                }
            }
        };
        for order in ["RGGB", "GRBG", "BGGR", "GBRG"] {
            check(&Cfa::bayer(order).unwrap(), &[2, 4], order);
        }
        check(&Cfa::xtrans(), &[3, 6], "x-trans");
    }

    /// F29: the `crop < k` fallback and the empty-binned-image refusal, at k - 1, k and k + 1.
    #[test]
    fn a_crop_under_one_block_bins_the_whole_active_area_and_none_fits_none() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        let k = 4;
        let area = Rect::new(0, 0, 40, 32);
        let bin = |crop: Rect| {
            let raw = mosaic_raw(&cfa, (40, 32), BlackLevel::uniform(0.0), 4000.0, area, crop, |_, _, _| 1000.0);
            raw.develop_binned(k, 0.99).unwrap().map(|i| (i.width, i.height))
        };
        // width k - 1: the crop is smaller than a block, the whole area is binned (10 x 8 blocks); k and k + 1: one block across
        assert_eq!(bin(Rect::new(0, 0, k - 1, 32)), Some((10, 8)));
        assert_eq!(bin(Rect::new(0, 0, k, 32)), Some((1, 8)));
        assert_eq!(bin(Rect::new(0, 0, k + 1, 32)), Some((1, 8)));
        assert_eq!(bin(Rect::new(0, 0, 40, k - 1)), Some((10, 8)));
        assert_eq!(bin(Rect::new(0, 0, 40, k)), Some((10, 1)));
        assert_eq!(bin(Rect::new(0, 0, 40, k + 1)), Some((10, 1)));
        // a crop that lies outside the area is clipped to nothing: the whole area again
        assert_eq!(bin(Rect::new(100, 100, 10, 10)), Some((10, 8)));
        // an active area under one block across or down cannot be binned at all: the caller demosaics
        for (w, h) in [(k - 1, 32), (40, k - 1)] {
            let area = Rect::new(0, 0, w, h);
            let raw = mosaic_raw(&cfa, (w, h), BlackLevel::uniform(0.0), 4000.0, area, area, |_, _, _| 1000.0);
            assert!(raw.can_bin(k), "{w}x{h}: can_bin only judges the pattern");
            assert!(raw.develop_binned_masked(k, 0.99).unwrap().is_none(), "{w}x{h}");
        }
        for (w, h) in [(k, k), (k + 1, k + 1)] {
            let area = Rect::new(0, 0, w, h);
            let raw = mosaic_raw(&cfa, (w, h), BlackLevel::uniform(0.0), 4000.0, area, area, |_, _, _| 1000.0);
            assert_eq!(raw.develop_binned(k, 0.99).unwrap().map(|i| (i.width, i.height)), Some((1, 1)), "{w}x{h}");
        }
    }

    /// F29/F08 (mutant 13): pixels that are not square (beyond 1 % off) are not binned, mosaic and merged data alike.
    #[test]
    fn pixels_more_than_one_percent_off_square_are_not_binned() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        let area = Rect::new(0, 0, 32, 24);
        let mut raw = mosaic_raw(&cfa, (32, 24), BlackLevel::uniform(0.0), 4000.0, area, area, |_, _, _| 1000.0);
        let mut aspects = Vec::new();
        for (aspect, binnable) in [
            (1.0f32, true),
            (1.005, true),
            (0.995, true),
            (1.0099, true),
            (0.9901, true),
            (1.0101, false),
            (0.9899, false),
            (1.5, false),
            (0.5, false),
            (0.0, false),
            (f32::NAN, false),
            (f32::INFINITY, false),
        ] {
            raw.pixel_aspect = aspect;
            assert_eq!(raw.can_bin(2), binnable, "pixel_aspect {aspect}");
            assert_eq!(raw.develop_binned(2, 0.99).unwrap().is_some(), binnable, "pixel_aspect {aspect}");
            aspects.push(aspect);
        }
        assert!(aspects.len() > 10);
    }

    /// F29: opcode lists on the raw or normalised values make the rows come from [`RawImage::normalized`]; the binned
    /// image is then that of the normalised mosaic with the list applied (here a gain map in list 2 of 1.5), still
    /// per-site black and white exact.
    #[test]
    fn opcode_lists_one_and_two_bin_the_normalized_mosaic() {
        use crate::opcodes::{Area, Opcode};
        let cfa = Cfa::bayer("RGGB").unwrap();
        let area = Rect::new(1, 1, 30, 22);
        let crop = Rect::new(1, 1, 24, 18);
        let mut raw = mosaic_raw(&cfa, (32, 24), site_blacks(), 4000.0, area, crop, |x, y, c| 600.0 + (x * 7 + y * 11 + c * 13) as f32);
        let plain = raw.develop_binned(2, 1.0).unwrap().unwrap();
        let gain = Opcode::GainMap {
            area: Area { top: 0, left: 0, bottom: 22, right: 30, plane: 0, planes: 1, row_pitch: 1, col_pitch: 1 },
            points_v: 2,
            points_h: 2,
            spacing: [1.0, 1.0],
            origin: [0.0, 0.0],
            map_planes: 1,
            gains: vec![1.5; 4],
            header: Default::default(),
        };
        raw.opcodes.list2.push(gain);
        assert_matches_normalized(&raw, 2, 1.0, "gain map in OpcodeList2");
        let shaded = raw.develop_binned(2, 1.0).unwrap().unwrap();
        assert_eq!((shaded.width, shaded.height), (plain.width, plain.height));
        for (a, b) in plain.data.iter().zip(&shaded.data) {
            for c in 0..3 {
                assert!((b[c] - 1.5 * a[c]).abs() < 1e-4, "{a:?} {b:?}");
            }
        }
        // OpcodeList1 alone (an operation the list skips) takes the same route and gives the same pixels as no list at all
        raw.opcodes.list2.clear();
        raw.opcodes.list1.push(Opcode::Unknown { id: 99, params: vec![], header: Default::default() });
        let via_normalized = raw.develop_binned(2, 1.0).unwrap().unwrap();
        assert_eq!(via_normalized.data.len(), plain.data.len());
        for (a, b) in plain.data.iter().zip(&via_normalized.data) {
            for c in 0..3 {
                assert!((b[c] - a[c]).abs() < 1e-5, "the two row sources disagree: {a:?} {b:?}");
            }
        }
    }

    /// F41: a block size outside `2..=MAX_BIN_FACTOR` is refused before anything is allocated or multiplied.
    #[test]
    fn the_block_size_is_bounded() {
        let area = Rect::new(0, 0, 64, 64);
        let bayer = mosaic_raw(&Cfa::bayer("RGGB").unwrap(), (64, 64), BlackLevel::uniform(0.0), 4000.0, area, area, |_, _, _| 1000.0);
        let xtrans = mosaic_raw(&Cfa::xtrans(), (64, 64), BlackLevel::uniform(0.0), 4000.0, area, area, |_, _, _| 1000.0);
        assert_eq!(MAX_BIN_FACTOR % 2, 0);
        for k in [
            0,
            1,
            MAX_BIN_FACTOR + 1,
            MAX_BIN_FACTOR + 2,
            1 << 20,
            1usize << (usize::BITS / 2),
            (1usize << (usize::BITS / 2)) + 1,
            usize::MAX / 2,
            usize::MAX - 1,
            usize::MAX,
        ] {
            assert!(!bayer.can_bin(k) && !xtrans.can_bin(k), "k = {k}");
            assert!(bayer.develop_binned(k, 0.99).unwrap().is_none() && xtrans.develop_binned_masked(k, 0.99).unwrap().is_none(), "k = {k}");
        }
        // at the limit (and just under it): Bayer even k and the X-Trans multiples of 3 are fine, the next size is not
        assert!(bayer.can_bin(MAX_BIN_FACTOR) && bayer.can_bin(MAX_BIN_FACTOR - 2) && !bayer.can_bin(MAX_BIN_FACTOR + 2));
        assert!(xtrans.can_bin(MAX_BIN_FACTOR - 1) && xtrans.can_bin(MAX_BIN_FACTOR - 4) && !xtrans.can_bin(MAX_BIN_FACTOR + 2));
        // X-Trans takes any k of at least 3 whose windows hold all three colours, not only multiples of 3
        assert!(xtrans.can_bin(3) && xtrans.can_bin(4) && xtrans.can_bin(5) && xtrans.can_bin(6) && !xtrans.can_bin(2));
        assert_eq!(bayer.develop_binned(MAX_BIN_FACTOR, 0.99).unwrap().map(|i| (i.width, i.height)), Some((1, 1)));
        // the geometry itself never divides by zero or allocates for a hostile k
        assert!(bayer.bin_geometry(0).is_none());
        assert!(bayer.bin_geometry(usize::MAX).is_none());
        assert!(bayer.bin_geometry(65).is_none());
        assert!(bayer.bin_geometry(64).is_some());
    }

    /// Hostile input to the binned development returns an error or declines; it never panics.
    #[test]
    fn hostile_raws_do_not_panic_when_binned() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        let area = Rect::new(0, 0, 16, 16);
        let good = mosaic_raw(&cfa, (16, 16), BlackLevel::uniform(100.0), 4000.0, area, area, |_, _, _| 1000.0);
        let mut cases: Vec<(&str, RawImage)> = Vec::new();
        let mut c = good.clone();
        c.data = RawData::U16(vec![0; 10]);
        cases.push(("short buffer", c));
        let mut c = good.clone();
        c.active_area = Rect::new(usize::MAX, usize::MAX, 4, 4);
        cases.push(("active area at usize::MAX", c));
        let mut c = good.clone();
        c.active_area = Rect::new(8, 8, usize::MAX, usize::MAX);
        cases.push(("active area overflowing", c));
        let mut c = good.clone();
        c.active_area = Rect::new(0, 0, 0, 0);
        cases.push(("empty active area", c));
        let mut c = good.clone();
        c.crop = Rect::new(usize::MAX, usize::MAX, usize::MAX, usize::MAX);
        cases.push(("crop at usize::MAX", c));
        let mut c = good.clone();
        c.crop = Rect::new(0, 0, 0, 0);
        cases.push(("empty crop", c));
        let mut c = good.clone();
        c.white = vec![50.0]; // white below black
        cases.push(("white under black", c));
        let mut c = good.clone();
        c.white = vec![];
        cases.push(("no white level", c));
        let mut c = good.clone();
        c.black = BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![1.0; 3], ..Default::default() };
        cases.push(("black values not fitting the repeat", c));
        let mut c = good.clone();
        c.black = BlackLevel { values: vec![f32::NAN], ..Default::default() };
        cases.push(("NaN black", c));
        let mut c = good.clone();
        c.black = BlackLevel { values: vec![f32::NEG_INFINITY], ..Default::default() };
        cases.push(("infinite black", c));
        let mut c = good.clone();
        c.data = RawData::F32(vec![f32::NAN; 256]);
        cases.push(("all-NaN float data", c));
        let mut c = good.clone();
        c.cfa = None;
        cases.push(("no CFA", c));
        for (what, raw) in &cases {
            for k in [0, 1, 2, 3, 4, 16, 17, 64, usize::MAX / 3, usize::MAX] {
                // (an error or a decline is the answer to hostile input; only a binned image has to be sound)
                if let Ok(Some((img, mask))) = raw.develop_binned_masked(k, 0.99) {
                    assert_eq!(mask.len(), img.width * img.height, "{what}, k {k}");
                    assert!(img.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "{what}, k {k}: non-finite output");
                }
            }
        }
    }

    /// [`RawImage::develop_binned_masked_aligned`] as it was before red and blue followed green near clipped samples:
    /// the block means, their colour planes aligned (default crop and active area at the origin).
    fn plain_aligned(raw: &RawImage, k: usize) -> (Rgb32f, Vec<u8>) {
        let (mut img, mask) = raw.develop_binned_masked(k, 0.99).unwrap().unwrap();
        let (layout, _) = super::block_layout(raw.cfa.as_ref().unwrap(), 0, 0, k);
        super::align_planes(&mut img, super::plane_offsets(&layout, k));
        (img, mask)
    }

    /// A dark beam across a pale blue sky that brightens away from it until green, then blue clip a few pixels from its
    /// edges (red never does), as at the edge of a clipped sky. The edges are soft, as a lens draws them, and slanted,
    /// so they cross the blocks at every phase, sky above one and below the other. `peak` 0.65: nothing clips.
    fn beam(peak: f32) -> Rgb32f {
        let (sky, dark) = ([0.38f32, 1.0, 0.82], [0.02f32, 0.045, 0.03]);
        Rgb32f::from_fn(64, 64, |x, y| {
            // distance out of the 10 px beam (negative inside)
            let d = (y as f32 + 0.5 - (30.0 + x as f32 / 8.0)).abs() - 5.0;
            let t = 0.5 + 0.5 * (d / 0.8).tanh();
            let level = peak * (0.92 + 0.08 * d.clamp(0.0, 6.0));
            std::array::from_fn(|c| (dark[c] + (sky[c] * level - dark[c]) * t).min(1.0))
        })
    }

    /// Blocks on an edge (green between 15 % and 85 % of the sky's nearby) whose red or blue ratio to green lies more
    /// than 8 % outside the range the two surfaces' samples span: colour that neither side has (the line of a fit-size
    /// render), and the count of edge blocks.
    fn false_colour(img: &Rgb32f) -> (usize, usize) {
        let (mut bad, mut n) = (0, 0);
        for y in 0..img.height {
            for x in 0..img.width {
                let p = img.get(x, y);
                let sky = (y.saturating_sub(4)..(y + 5).min(img.height)).map(|yy| img.get(x, yy)[1]).fold(1e-3, f32::max);
                if !(0.15..0.85).contains(&(p[1] / sky)) {
                    continue;
                }
                n += 1;
                // red / green: sky 0.38 (unclipped) to 0.53 (green clipped), ceiling 0.44; blue / green: 0.67 to 1.0
                let (rg, bg) = (p[0] / p[1], p[2] / p[1]);
                if !(0.38 / 1.08..=0.53 * 1.08).contains(&rg) || !(0.67 / 1.08..=1.08).contains(&bg) {
                    bad += 1;
                }
            }
        }
        (bad, n)
    }

    /// Next to a clipped sky an edge's blocks (which hold no clipped sample themselves) took red and blue from either
    /// side of it (a lavender line at fit size); following green's shape they keep the colours of the two sides. Deep
    /// inside the clipped sky the blocks bin exactly as before.
    #[test]
    fn next_to_a_clipped_sky_an_edge_keeps_its_colours() {
        let (mut before, mut total) = (0, 0);
        for pattern in ["RGGB", "BGGR", "GRBG", "GBRG"] {
            let raw = raw_from(&mosaic_from_rgb(&beam(1.0), &Cfa::bayer(pattern).unwrap()), 0.0, 16383.0);
            let (plain, mask) = plain_aligned(&raw, 2);
            let (fixed, mask_fixed) = raw.develop_binned_masked_aligned(2, 0.99).unwrap().unwrap();
            assert_eq!(mask, mask_fixed, "{pattern}: the clip mask is the same");
            assert!(mask.iter().filter(|&&m| m != 0).count() > 100, "{pattern}: the sky clips");
            let (was, n) = false_colour(&plain);
            let (after, _) = false_colour(&fixed);
            eprintln!("{pattern}: false colour on the edges {was} -> {after} of {n}");
            assert!(n >= 60, "{pattern}: {n} edge blocks");
            assert!(after * 30 <= n, "{pattern}: {after} of {n}");
            (before, total) = (before + was, total + n);
            // deep inside the clipped sky (every block within reach clipped): bit for bit
            let reach = super::REACH.div_ceil(2);
            let (w, h) = (plain.width, plain.height);
            let mut deep = 0;
            for y in reach..h - reach {
                for x in reach..w - reach {
                    if (y - reach..=y + reach).all(|yy| (x - reach..=x + reach).all(|xx| mask[yy * w + xx] != 0)) {
                        deep += 1;
                        assert_eq!(fixed.get(x, y), plain.get(x, y), "{pattern} ({x}, {y})");
                    }
                }
            }
            assert!(deep > 50, "{pattern}: {deep} blocks deep in the clipped sky");
        }
        assert!(before * 10 >= total, "plain aligned binning draws the line: {before} of {total}");
    }

    /// A frame without a clipped sample bins exactly as before, edges and all.
    #[test]
    fn an_unclipped_frame_bins_as_before() {
        for pattern in ["RGGB", "GBRG"] {
            let raw = raw_from(&mosaic_from_rgb(&beam(0.65), &Cfa::bayer(pattern).unwrap()), 0.0, 16383.0);
            let (plain, mask) = plain_aligned(&raw, 2);
            assert!(mask.iter().all(|&m| m == 0));
            for k in [2, 4] {
                let (plain, _) = if k == 2 { (plain.clone(), mask.clone()) } else { plain_aligned(&raw, k) };
                assert_eq!(raw.develop_binned_masked_aligned(k, 0.99).unwrap().unwrap().0.data, plain.data, "{pattern} ×{k}");
            }
        }
    }

    /// Small clipped glints on a dark, noisy surface (catchlights in an eye): the dark blocks around them keep their
    /// colour on average (red and blue as a ratio to a green that noise dominates would come out too high: magenta), and
    /// blocks out of reach of every clipped sample bin exactly as before.
    #[test]
    fn dark_noise_around_glints_keeps_its_colour() {
        let img = Rgb32f::from_fn(96, 64, |x, y| if x % 16 == 7 && y % 16 == 7 { [1.0; 3] } else { [0.012, 0.025, 0.018] });
        let mut n = mosaic_from_rgb(&img, &Cfa::bayer("RGGB").unwrap());
        // deterministic noise, about 0.004 of white per sample
        let mut s = 0x2545_f491_4f6c_dd1du64;
        for v in n.data.iter_mut().filter(|v| **v < 0.5) {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            *v += ((s >> 40) as f32 / (1u64 << 24) as f32 - 0.5) * 0.014;
        }
        let raw = raw_from(&n, 512.0, 16383.0);
        let (plain, mask) = plain_aligned(&raw, 2);
        let (fixed, _) = raw.develop_binned_masked_aligned(2, 0.99).unwrap().unwrap();
        let (w, h) = (plain.width, plain.height);
        let (mut sum_plain, mut sum_fixed, mut count) = ([0f64; 3], [0f64; 3], 0);
        for y in 0..h {
            for x in 0..w {
                let near = (y.saturating_sub(3)..(y + 4).min(h)).any(|yy| (x.saturating_sub(3)..(x + 4).min(w)).any(|xx| mask[yy * w + xx] != 0));
                let at_glint = (y.saturating_sub(1)..(y + 2).min(h)).any(|yy| (x.saturating_sub(1)..(x + 2).min(w)).any(|xx| mask[yy * w + xx] != 0));
                if near && !at_glint {
                    count += 1;
                    for c in 0..3 {
                        sum_plain[c] += plain.get(x, y)[c] as f64;
                        sum_fixed[c] += fixed.get(x, y)[c] as f64;
                    }
                }
            }
        }
        assert!(count > 200, "{count} dark blocks near the glints");
        for c in [0, 2] {
            let ratio = sum_fixed[c] / sum_plain[c];
            eprintln!("channel {c}: mean {ratio:.4} of plain aligned");
            assert!((ratio - 1.0).abs() < 0.01, "channel {c}: {ratio}");
        }
        // out of reach: bit for bit
        let reach = super::REACH.div_ceil(2);
        let mut far = 0;
        for y in 0..h {
            for x in 0..w {
                let near = (y.saturating_sub(reach)..(y + reach + 1).min(h))
                    .any(|yy| (x.saturating_sub(reach)..(x + reach + 1).min(w)).any(|xx| mask[yy * w + xx] != 0));
                if !near {
                    far += 1;
                    assert_eq!(fixed.get(x, y), plain.get(x, y), "({x}, {y})");
                }
            }
        }
        assert!(far > 300, "{far} blocks out of reach");
    }

    /// Clipped samples in tiny or odd-sized frames, and a float raw with non-finite samples: binning never panics.
    #[test]
    fn clipped_samples_in_odd_frames_never_panic() {
        for (w, h) in [(2, 2), (4, 2), (2, 4), (6, 6), (10, 4), (4, 10)] {
            for pattern in ["RGGB", "GBRG"] {
                let img = Rgb32f::from_fn(w, h, |x, y| if (x + 2 * y) % 3 == 0 { [1.0; 3] } else { [0.05, 0.1, 0.07] });
                let raw = raw_from(&mosaic_from_rgb(&img, &Cfa::bayer(pattern).unwrap()), 0.0, 4095.0);
                for k in [2, 4] {
                    if let Some((b, _)) = raw.develop_binned_masked_aligned(k, 0.99).unwrap() {
                        assert!(b.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "{w}×{h} {pattern} ×{k}");
                    }
                }
            }
        }
        let n = mosaic_from_rgb(&beam(1.0), &Cfa::bayer("RGGB").unwrap());
        let mut raw = raw_from(&n, 0.0, 16383.0);
        let mut data = n.data.clone();
        for (i, v) in data.iter_mut().enumerate().filter(|(i, _)| i % 97 == 0) {
            *v = if i % 2 == 0 { f32::NAN } else { f32::INFINITY };
        }
        raw.data = RawData::F32(data);
        raw.white = vec![1.0];
        assert!(raw.develop_binned_masked_aligned(2, 0.99).unwrap().is_some());
    }
}

#[cfg(test)]
mod list3_tests {
    use crate::demosaic::mosaic_from_rgb;
    use crate::opcodes::{Area, Opcode};
    use crate::*;

    fn raw(list3: Vec<Opcode>) -> RawImage {
        let img = Rgb32f::from_fn(32, 24, |x, y| [0.1 + x as f32 * 0.005, 0.2 + y as f32 * 0.005, 0.25]);
        let n = mosaic_from_rgb(&img, &Cfa::bayer("RGGB").unwrap());
        RawImage {
            format: RawFormat::Dng,
            width: n.width,
            height: n.height,
            cpp: 1,
            data: RawData::U16(n.data.iter().map(|&v| (v * 16383.0).round() as u16).collect()),
            cfa: n.cfa.clone(),
            bits: 14,
            black: BlackLevel::uniform(0.0),
            white: vec![16383.0],
            active_area: Rect::new(0, 0, n.width, n.height),
            crop: Rect::new(2, 2, 28, 20),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: OpcodeLists { list3, ..Default::default() },
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
        }
    }

    fn area() -> Area {
        Area { top: 0, left: 0, bottom: 24, right: 32, plane: 0, planes: 3, row_pitch: 1, col_pitch: 1 }
    }

    /// `OpcodeList3` gain map (DJI DNGs) applies at the binned scale, crop after; no full-size develop.
    #[test]
    fn a_gain_map_applies_to_the_binned_image() {
        let gain = Opcode::GainMap {
            area: area(),
            points_v: 2,
            points_h: 2,
            spacing: [1.0, 1.0],
            origin: [0.0, 0.0],
            map_planes: 1,
            gains: vec![2.0; 4],
            header: Default::default(),
        };
        let plain = raw(Vec::new()).develop_binned(2, 0.99).unwrap().unwrap();
        let shaded = raw(vec![gain]).develop_binned(2, 0.99).unwrap().expect("binned despite OpcodeList3");
        assert_eq!((shaded.width, shaded.height), (plain.width, plain.height));
        assert_eq!((plain.width, plain.height), (14, 10), "the default crop at the binned scale");
        for (a, b) in plain.data.iter().zip(&shaded.data) {
            for c in 0..3 {
                assert!((b[c] - 2.0 * a[c]).abs() < 1e-4, "{a:?} {b:?}");
            }
        }
    }

    /// An operation that needs every pixel (per-row deltas) still refuses binning: the caller demosaics.
    #[test]
    fn a_per_row_opcode_refuses_binning() {
        let rows = Opcode::DeltaPerRow { area: area(), deltas: vec![0.01; 24], header: Default::default() };
        assert!(raw(vec![rows]).develop_binned(2, 0.99).unwrap().is_none());
        assert!(
            Opcode::GainMap {
                area: Area { row_pitch: 2, ..area() },
                points_v: 1,
                points_h: 1,
                spacing: [1.0, 1.0],
                origin: [0.0, 0.0],
                map_planes: 1,
                gains: vec![1.0],
                header: Default::default()
            }
            .binned(2, 32, 24)
            .is_none()
        );
    }

    /// A three-sample raw (no mosaic) of `format`, `f(x, y, channel)` in sensor units.
    fn rgb_raw(format: RawFormat, w: usize, h: usize, f: impl Fn(usize, usize, usize) -> u16) -> RawImage {
        let data = (0..w * h * 3).map(|i| f(i / 3 % w, i / 3 / w, i % 3)).collect();
        RawImage {
            format,
            width: w,
            height: h,
            cpp: 3,
            data: RawData::U16(data),
            cfa: None,
            bits: 14,
            black: BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![1008.0, 1000.0, 1016.0], ..Default::default() },
            white: vec![16383.0],
            active_area: Rect::new(0, 0, w, h),
            crop: Rect::new(0, 0, w, h),
            orientation: Orientation::Normal,
            color: ColorData::default(),
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: OpcodeLists::default(),
            metadata: Metadata::default(),
            lens_metadata: Default::default(),
        }
    }

    fn smooth(x: usize, y: usize, c: usize) -> u16 {
        (1100 + x * 37 + y * 53 + c * 400 + (x * y) % 17) as u16
    }

    /// LinearRaw DNG is never binned and develops as always; a reference pins that against the merged-RGB path below.
    #[test]
    fn a_linear_raw_dng_develops_as_before_and_is_never_binned() {
        let mut raw = rgb_raw(RawFormat::Dng, 24, 18, smooth);
        raw.crop = Rect::new(3, 2, 18, 12);
        for k in 2..=8 {
            assert!(!raw.can_bin(k), "k = {k}");
            assert!(raw.develop_binned_masked(k, 0.99).unwrap().is_none());
        }
        let img = raw.develop(Method::Bilinear).unwrap();
        assert_eq!((img.width, img.height), (18, 12));
        let blacks = [1008.0f32, 1000.0, 1016.0];
        for (y, x) in [(0, 0), (5, 7), (11, 17)] {
            for c in 0..3 {
                let want = (f32::from(smooth(x + 3, y + 2, c)) - blacks[c]) / (16383.0 - blacks[c]);
                assert!((img.get(x, y)[c] - want).abs() < 1e-6, "({x},{y}) {c}: {} vs {want}", img.get(x, y)[c]);
            }
        }
    }

    /// Merged pixel-shift RGB (a NEFX) bins to block means per channel, with clipping decided per sample.
    #[test]
    fn merged_rgb_bins_to_block_means_and_marks_clipped_samples() {
        let mut raw = rgb_raw(RawFormat::Nef, 24, 18, smooth);
        // any block size works: there is no mosaic phase to keep
        for k in [2, 3, 4, 5, 6, 8] {
            assert!(raw.can_bin(k), "k = {k}");
        }
        assert!(!raw.can_bin(1));
        let blacks = [1008.0f32, 1000.0, 1016.0];
        let full = raw.develop(Method::Bilinear).unwrap();
        let (b, mask) = raw.develop_binned_masked(3, 0.99).unwrap().unwrap();
        assert_eq!((b.width, b.height, mask.len()), (8, 6, 48));
        assert!(mask.iter().all(|&m| m == 0));
        // the same image as averaging the full development over each block
        for (bx, by) in [(0, 0), (3, 2), (7, 5)] {
            for c in 0..3 {
                let mean = (0..9).map(|i| full.get(bx * 3 + i % 3, by * 3 + i / 3)[c]).sum::<f32>() / 9.0;
                assert!((b.get(bx, by)[c] - mean).abs() < 1e-5, "({bx},{by}) {c}");
            }
        }
        // one clipped green sample marks that block's green, and only it; the mean stays the mean
        if let RawData::U16(d) = &mut raw.data {
            d[(4 * 24 + 7) * 3 + 1] = 16383;
        }
        let (m, mask) = raw.develop_binned_masked(3, 0.99).unwrap().unwrap();
        assert_eq!(mask.iter().filter(|&&v| v != 0).count(), 1);
        assert_eq!(mask[8 + 2], highlight::CLIPPED_G, "block (2, 1) of 8 across");
        assert!(m.get(2, 1)[1] < 0.5, "the mean of the block, not its clip level");
        // the plain variant gives the clipped channel the block's maximum
        assert!(raw.develop_binned(3, 0.99).unwrap().unwrap().get(2, 1)[1] >= 0.99);
        // the default crop is binned from its own corner
        raw.crop = Rect::new(3, 3, 18, 12);
        let c = raw.develop_binned(3, 0.99).unwrap().unwrap();
        assert_eq!((c.width, c.height), (6, 4));
        let want = (0..9).map(|i| f32::from(smooth(3 + i % 3, 3 + i / 3, 2)) - blacks[2]).sum::<f32>() / 9.0 / (16383.0 - blacks[2]);
        assert!((c.get(0, 0)[2] - want).abs() < 1e-5);
    }

    /// F12: the app's own Pixel Shift merge (a DNG of 16-bit, three-sample, mosaic-free data whose `xmp:CreatorTool` is the
    /// merge's provenance software, [`crate::merge_provenance::software`]) is binned by block means like a NEFX; any other
    /// DNG is not (a LinearRaw DNG keeps developing whole), and each condition of the recognition is the one that decides.
    #[test]
    fn the_apps_own_pixel_shift_merge_dng_is_binned_as_merged_rgb_and_no_other_dng_is() {
        let merged_software = crate::merge_provenance::software();
        let merged_dng = |software: Option<String>| {
            let mut raw = rgb_raw(RawFormat::Dng, 24, 18, smooth);
            raw.metadata.software = software;
            raw
        };
        let merged = merged_dng(Some(merged_software.clone()));
        assert!(merged.merged_rgb());
        // block means per channel, at the block sizes the app asks for and a size that is no multiple of the picture
        let nef = rgb_raw(RawFormat::Nef, 24, 18, smooth);
        for k in [2usize, 3, 4] {
            assert!(merged.can_bin(k), "k = {k}");
            let (m, mask) = merged.develop_binned_masked(k, 0.99).unwrap().unwrap_or_else(|| panic!("not binned at k = {k}"));
            let (n, nmask) = nef.develop_binned_masked(k, 0.99).unwrap().expect("the NEFX is binned");
            assert_eq!((m.width, m.height), (24 / k, 18 / k), "k = {k}");
            assert!(m.data.iter().zip(&n.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits)), "the same block means as a NEFX at k = {k}");
            assert_eq!(mask, nmask);
        }
        // anything else is not: other software, none, the same words in another case, the suffix of the name, a space more
        for software in [
            None,
            Some(String::new()),
            Some("Adobe Photoshop Lightroom Classic".to_string()),
            Some(merged_software.to_lowercase()),
            Some(format!("{merged_software} ")),
            Some(format!(" {merged_software}")),
            Some(merged_software.trim_end_matches(char::is_alphanumeric).to_string()),
            Some(merged_software[..merged_software.len() - 1].to_string()),
        ] {
            let raw = merged_dng(software.clone());
            assert!(!raw.merged_rgb(), "{software:?}");
            for k in [2usize, 3, 4] {
                assert!(!raw.can_bin(k), "{software:?} k = {k}");
                assert!(raw.develop_binned_masked(k, 0.99).unwrap().is_none(), "{software:?} k = {k}");
            }
        }
        // each other condition of the recognition on its own: float samples, a mosaic, one sample a pixel, another format
        let mut float = merged.clone();
        float.data = RawData::F32(vec![0.5; 24 * 18 * 3]);
        assert!(!float.merged_rgb() && !float.can_bin(2));
        let mut mosaic = merged.clone();
        mosaic.cfa = Cfa::bayer("RGGB");
        assert!(!mosaic.merged_rgb());
        let mut single = merged.clone();
        single.cpp = 1;
        assert!(!single.merged_rgb());
        let mut four = merged.clone();
        four.cpp = 4;
        assert!(!four.merged_rgb());
        for format in [RawFormat::Arw, RawFormat::Cr3, RawFormat::Raf] {
            let mut other = merged.clone();
            other.format = format;
            assert!(!other.merged_rgb(), "{format:?} with the merge's software is not the merge DNG");
        }
        // (the NEFX takes no software)
        assert!(nef.merged_rgb());
        // opcode lists on the raw values still decline it, as for the NEFX
        let mut with_list = merged.clone();
        with_list.opcodes.list2.push(Opcode::Unknown { id: 99, params: vec![], header: Default::default() });
        assert!(!with_list.can_bin(2));
    }

    /// Operations that need every pixel, files with opcode lists on the raw values, and the header-only image still
    /// decline: the caller then develops at full size.
    #[test]
    fn merged_rgb_declines_what_it_cannot_bin_exactly() {
        let mut raw = rgb_raw(RawFormat::Nef, 24, 18, smooth);
        raw.opcodes.list3.push(Opcode::DeltaPerRow {
            area: Area { top: 0, left: 0, bottom: 18, right: 24, plane: 0, planes: 3, row_pitch: 1, col_pitch: 1 },
            deltas: vec![0.0; 18],
            header: Default::default(),
        });
        assert!(raw.develop_binned(2, 0.99).unwrap().is_none());
        let mut raw = rgb_raw(RawFormat::Nef, 24, 18, smooth);
        raw.opcodes.list2.push(Opcode::Unknown { id: 99, params: vec![], header: Default::default() });
        assert!(!raw.can_bin(2));
        let mut raw = rgb_raw(RawFormat::Nef, 24, 18, smooth);
        raw.black.delta_v = vec![0.0; 18];
        assert!(raw.develop_binned(2, 0.99).unwrap().is_none(), "a per-row black level needs every row");
    }
    /// F29: merged RGB binned at k = 2 and 4 with an active-area offset, a default crop and a clipped sample per colour
    /// agrees with the full development (`develop`, which normalises each channel by its own black and white), and a
    /// white at or under black does not panic.
    #[test]
    fn merged_rgb_agrees_with_the_full_development_with_an_offset_active_area() {
        let mut raw = rgb_raw(RawFormat::Nef, 40, 30, smooth);
        raw.active_area = Rect::new(1, 2, 36, 26);
        raw.crop = Rect::new(1, 1, 30, 22);
        let agree = |raw: &RawImage, k: usize, what: &str| {
            let full = raw.develop(Method::Bilinear).unwrap();
            let (b, mask) = raw.develop_binned_masked(k, 0.99).unwrap().unwrap_or_else(|| panic!("not binned: {what}"));
            assert_eq!((b.width, b.height), (full.width / k, full.height / k), "{what}");
            assert_eq!(mask.len(), b.width * b.height);
            for by in 0..b.height {
                for bx in 0..b.width {
                    for c in 0..3 {
                        let mean = (0..k * k).map(|i| full.get(bx * k + i % k, by * k + i / k)[c]).sum::<f32>() / (k * k) as f32;
                        assert!((b.get(bx, by)[c] - mean).abs() < 1e-5, "{what}: ({bx},{by}) {c}: {} vs {mean}", b.get(bx, by)[c]);
                    }
                }
            }
            (b, mask)
        };
        for k in [2, 4] {
            let (_, mask) = agree(&raw, k, &format!("k {k}"));
            assert!(mask.iter().all(|&m| m == 0));
        }
        // a sample at the white level in each channel: that colour of that block is clipped (exactly 1.0 against its own
        // black, 1008/1000/1016) and only it; the keep-max rule gives 1.0
        let (w, a) = (raw.width, raw.active_area);
        let at = |x: usize, y: usize, c: usize| ((a.y + 1 + y) * w + a.x + 1 + x) * 3 + c; // (x, y) in the crop
        if let RawData::U16(d) = &mut raw.data {
            d[at(0, 0, 0)] = 16383;
            d[at(5, 3, 1)] = 16383;
            d[at(9, 6, 2)] = 16383;
        }
        for k in [2, 4] {
            let (b, mask) = raw.develop_binned_masked(k, 1.0).unwrap().unwrap();
            let bits: Vec<_> = mask.iter().enumerate().filter(|&(_, &m)| m != 0).collect();
            assert_eq!(bits.len(), 3, "k {k}: {bits:?}");
            assert_eq!(mask[0], 1);
            assert_eq!(mask[(3 / k) * b.width + 5 / k], 2);
            assert_eq!(mask[(6 / k) * b.width + 9 / k], 4);
            let kept = raw.develop_binned(k, 1.0).unwrap().unwrap();
            assert_eq!(kept.get(0, 0)[0], 1.0);
            assert_eq!(kept.get(5 / k, 3 / k)[1], 1.0);
            assert_eq!(kept.get(9 / k, 6 / k)[2], 1.0);
        }
        // a white level at or under the black level: no panic, finite numbers, as the full development reads it
        raw.white = vec![500.0];
        for k in [2, 4] {
            let full = raw.develop(Method::Bilinear).unwrap();
            assert!(full.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
            let b = raw.develop_binned(k, 0.99).unwrap().unwrap();
            assert!(b.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
        }
        // float samples are not merged data: declined, no panic
        let mut float = rgb_raw(RawFormat::Nef, 24, 18, smooth);
        float.data = RawData::F32(vec![0.5; 24 * 18 * 3]);
        assert!(float.develop_binned(2, 0.99).unwrap().is_none());
        // the same pixel-aspect and block-size limits as a mosaic
        let mut raw = rgb_raw(RawFormat::Nef, 24, 18, smooth);
        raw.pixel_aspect = 1.0101;
        assert!(!raw.can_bin(2) && raw.develop_binned(2, 0.99).unwrap().is_none());
        raw.pixel_aspect = 1.0099;
        assert!(raw.can_bin(2));
        raw.pixel_aspect = 1.0;
        assert!(raw.can_bin(super::MAX_BIN_FACTOR) && !raw.can_bin(super::MAX_BIN_FACTOR + 1) && !raw.can_bin(usize::MAX));
    }

    // ---- developing binned agrees with developing full size and then binning (OpcodeList3) ----

    /// A smooth three-sample picture of `w × h` pixels (a ramp in each direction and a bit of curvature, a different
    /// slope in each channel) as sensor values for [`rgb_raw`]: no sample is near the clip level, and a block's mean is
    /// close to its middle sample, so the two ways of developing differ only by what the list does to the block.
    fn ramp(w: usize, h: usize) -> impl Fn(usize, usize, usize) -> u16 {
        move |x, y, c| {
            let (u, v) = (x as f32 / (w - 1) as f32, y as f32 / (h - 1) as f32);
            (3000.0 + 4000.0 * u + 2000.0 * v * (1.0 + 0.5 * c as f32) + 1000.0 * u * v + 600.0 * c as f32) as u16
        }
    }

    /// The whole-image area of `w × h`, every plane.
    fn all_of(w: usize, h: usize) -> Area {
        Area { top: 0, left: 0, bottom: h as u32, right: w as u32, plane: 0, planes: 3, row_pitch: 1, col_pitch: 1 }
    }

    /// A lens-shading gain map over the whole image that is the plane `0.8 + 1.0·h + 0.6·v` (h, v the relative column and
    /// row), as a 3 × 4 grid that starts away from the image's edges (origin 0.05 / 0.1, spacing 0.45 / 0.3): the
    /// grid points are exactly on the plane, so between them the gain is exact and beyond them it is held.
    fn shading(w: usize, h: usize) -> Opcode {
        let gains = (0..3)
            .flat_map(|iy| (0..4).map(move |ix| 0.8 + 1.0 * (0.1 + 0.3 * ix as f64) + 0.6 * (0.05 + 0.45 * iy as f64)))
            .map(|g| g as f32)
            .collect();
        Opcode::GainMap {
            area: all_of(w, h),
            points_v: 3,
            points_h: 4,
            spacing: [0.45, 0.3],
            origin: [0.05, 0.1],
            map_planes: 1,
            gains,
            header: Default::default(),
        }
    }

    fn falloff() -> Opcode {
        Opcode::FixVignetteRadial { k: [-0.35, 0.1, 0.0, 0.0, 0.0], center: [0.48, 0.55], header: Default::default() }
    }

    /// Pulls the picture in towards its centre by 20 % (30 % at the far corner): every source position is
    /// inside the picture, so the two ways of developing are not compared on the clamped edge (see
    /// [`an_outward_warp_agrees_away_from_the_edge`]).
    fn pull_in() -> Opcode {
        Opcode::WarpRectilinear { planes: vec![[0.8, -0.1, 0.0, 0.0, 0.0, 0.0]], center: [0.47, 0.52], header: Default::default() }
    }

    fn pull_in2() -> Opcode {
        let mut set = [0.0; crate::opcodes::WR2_LEN];
        (set[0], set[2], set[18]) = (0.8, -0.12, 1.0);
        Opcode::WarpRectilinear2 { planes: vec![set], center: [0.52, 0.46], reciprocal: false, header: Default::default() }
    }

    /// The mean of each `k × k` block of `img` from its corner, `width / k` by `height / k` of them.
    fn block_means(img: &Rgb32f, k: usize) -> Rgb32f {
        let (bw, bh) = (img.width / k, img.height / k);
        Rgb32f::from_fn(bw, bh, |bx, by| {
            let mut sum = [0.0f32; 3];
            for (x, y) in (0..k * k).map(|i| (bx * k + i % k, by * k + i / k)) {
                for (s, v) in sum.iter_mut().zip(img.get(x, y)) {
                    *s += v;
                }
            }
            sum.map(|s| s / (k * k) as f32)
        })
    }

    /// The largest difference of any sample of `a` and `b` (the same size).
    fn max_diff(a: &Rgb32f, b: &Rgb32f) -> f32 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        a.data.iter().flatten().zip(b.data.iter().flatten()).map(|(x, y)| (x - y).abs()).fold(0.0, f32::max)
    }

    /// The largest difference of any sample of `a` and `b` that is at least `margin` pixels from the edge (the same size).
    fn max_diff_inside(a: &Rgb32f, b: &Rgb32f, margin: usize) -> f32 {
        assert_eq!((a.width, a.height), (b.width, b.height));
        (margin..a.height.saturating_sub(margin))
            .flat_map(|y| (margin..a.width.saturating_sub(margin)).map(move |x| (x, y)))
            .flat_map(|(x, y)| (0..3).map(move |c| (a.get(x, y)[c] - b.get(x, y)[c]).abs()))
            .fold(0.0, f32::max)
    }

    /// `raw` with `list` as its `OpcodeList3`, developed at full size and then binned by `k` (block means from the
    /// corner) and developed binned: the two pictures.
    fn both_ways(mut raw: RawImage, k: usize, list: &[Opcode]) -> (Rgb32f, Rgb32f) {
        raw.opcodes.list3 = list.to_vec();
        let full_then_binned = block_means(&raw.develop(Method::Bilinear).unwrap(), k);
        let binned = raw.develop_binned(k, 0.99).unwrap().expect("binned");
        (binned, full_then_binned)
    }

    /// The largest difference of binned development and full-size development then binning, for `list` on the ramp
    /// picture of `w × h` pixels.
    fn disagreement(w: usize, h: usize, k: usize, list: &[Opcode]) -> f32 {
        let (binned, reference) = both_ways(rgb_raw(RawFormat::Nef, w, h, ramp(w, h)), k, list);
        max_diff(&binned, &reference)
    }

    /// What binned development gives when `list` is re-expressed with each lens opcode's centre and each gain map's
    /// origin one binned pixel off (to the right): the difference from the reference, to show what a tolerance
    /// would let through.
    fn disagreement_one_pixel_off(w: usize, h: usize, k: usize, list: &[Opcode]) -> f32 {
        let bw = (w / k) as f64;
        let off = |op: Opcode| match op {
            Opcode::WarpRectilinear { planes, center, header } => {
                Opcode::WarpRectilinear { planes, center: [center[0] + 1.0 / (bw - 1.0), center[1]], header }
            }
            Opcode::WarpRectilinear2 { planes, center, reciprocal, header } => {
                Opcode::WarpRectilinear2 { planes, center: [center[0] + 1.0 / (bw - 1.0), center[1]], reciprocal, header }
            }
            Opcode::FixVignetteRadial { k, center, header } => {
                Opcode::FixVignetteRadial { k, center: [center[0] + 1.0 / (bw - 1.0), center[1]], header }
            }
            Opcode::GainMap { area, points_v, points_h, spacing, origin, map_planes, gains, header } => {
                Opcode::GainMap { area, points_v, points_h, spacing, origin: [origin[0], origin[1] + 1.0 / bw], map_planes, gains, header }
            }
            other => other,
        };
        let (_, reference) = both_ways(rgb_raw(RawFormat::Nef, w, h, ramp(w, h)), k, list);
        let mut plain = rgb_raw(RawFormat::Nef, w, h, ramp(w, h)).develop_binned(k, 0.99).unwrap().unwrap();
        let moved: Vec<Opcode> = list.iter().map(|op| off(op.binned(k, w, h).expect("re-expressed"))).collect();
        crate::opcodes::apply_list3(&moved, &mut plain).unwrap();
        max_diff(&plain, &reference)
    }

    /// The sizes of the pictures compared: multiples of every block size used (48 × 36) and sizes that are not a
    /// multiple of any of them (the last columns and rows are then not in the binned picture).
    const SIZES: [(usize, usize); 5] = [(48, 36), (50, 37), (53, 41), (47, 31), (56, 40)];
    const BLOCKS: [usize; 3] = [2, 3, 4];

    /// A lens-shading gain map, a vignette correction and a warp re-expressed by [`Opcode::binned`] give, on the binned
    /// picture, what the full-size development gives after binning: in every case of `SIZES × BLOCKS`, whatever the size
    /// is a multiple of. The bound is a difference of at most 0.006 in a sample of 0 to 1 for a gain map that changes by
    /// 1.0 across the picture, 0.001 for the vignette (a 35 % fall to the corner), 0.0003 for a warp that pulls the
    /// picture in 20 to 30 % (with a gradient of a hundredth of the range per pixel), 0.003 for the three together; what
    /// is left is the curvature of the correction over a block, and a gain map's grid ends (a block that has one inside it).
    /// Each is far from what a binned development one binned pixel off in its centre gives, so the bound has teeth:
    /// that difference is checked to be at least twice it.
    #[test]
    fn binned_development_agrees_with_full_size_development_then_binning() {
        for (w, h) in SIZES {
            for k in BLOCKS {
                let cases: [(&str, Vec<Opcode>, f32); 5] = [
                    ("gain map", vec![shading(w, h)], 0.006),
                    ("vignette", vec![falloff()], 0.001),
                    ("warp", vec![pull_in()], 0.0003),
                    ("warp 2", vec![pull_in2()], 0.0003),
                    ("all three", vec![shading(w, h), falloff(), pull_in()], 0.003),
                ];
                for (what, list, tolerance) in cases {
                    let got = disagreement(w, h, k, &list);
                    assert!(got <= tolerance, "{what} {w}x{h} k {k}: binned differs from full size then binned by {got} (limit {tolerance})");
                    let off = disagreement_one_pixel_off(w, h, k, &list);
                    assert!(
                        off >= 2.0 * tolerance,
                        "{what} {w}x{h} k {k}: a centre one binned pixel off differs by {off}, which the limit {tolerance} must not let through"
                    );
                }
            }
        }
    }

    /// A warp that pushes the picture out (barrel, up to 12 % at the far corner) reads past the picture's edge, which the
    /// full-size picture and the binned one hold differently (the binned one starts `(k - 1)/2` pixels in): away from the
    /// edge (3 binned pixels) the same limit holds.
    #[test]
    fn an_outward_warp_agrees_away_from_the_edge() {
        let push_out = Opcode::WarpRectilinear { planes: vec![[1.0, 0.12, 0.0, 0.0, 0.0, 0.0]], center: [0.47, 0.52], header: Default::default() };
        for (w, h) in SIZES {
            for k in BLOCKS {
                let (binned, reference) = both_ways(rgb_raw(RawFormat::Nef, w, h, ramp(w, h)), k, std::slice::from_ref(&push_out));
                let got = max_diff_inside(&binned, &reference, 3);
                assert!(got <= 0.0003, "{w}x{h} k {k}: {got}");
            }
        }
    }

    /// The same through a mosaic (the Bayer path of the binned development, not the merged-RGB one): a flat scene, so
    /// the demosaic adds nothing and what is compared is the list. The limits are the ramp picture's scaled to this
    /// one's brighter blue (0.6): the part of the difference that is a gain map's grid end inside a block is
    /// proportional to the sample.
    #[test]
    fn a_mosaic_bins_its_list3_where_the_full_development_has_it() {
        let flat = |w: usize, h: usize| {
            let img = Rgb32f::filled(w, h, [0.2, 0.4, 0.6]);
            let n = mosaic_from_rgb(&img, &Cfa::bayer("RGGB").unwrap());
            RawImage {
                format: RawFormat::Dng,
                width: w,
                height: h,
                cpp: 1,
                data: RawData::U16(n.data.iter().map(|&v| (v * 16383.0).round() as u16).collect()),
                cfa: n.cfa.clone(),
                bits: 14,
                black: BlackLevel::uniform(0.0),
                white: vec![16383.0],
                active_area: Rect::new(0, 0, w, h),
                crop: Rect::new(0, 0, w, h),
                orientation: Orientation::Normal,
                color: ColorData::default(),
                wb_multipliers: None,
                linearized: false,
                pixel_aspect: 1.0,
                opcodes: OpcodeLists::default(),
                metadata: Metadata::default(),
                lens_metadata: Default::default(),
            }
        };
        for (w, h) in [(48usize, 36usize), (50, 38), (54, 42)] {
            for k in [2usize, 4] {
                for (what, list, tolerance) in [
                    ("gain map", vec![shading(w, h)], 0.008f32),
                    ("vignette", vec![falloff()], 0.0015),
                    ("both", vec![shading(w, h), falloff()], 0.008),
                ] {
                    let (binned, reference) = both_ways(flat(w, h), k, &list);
                    assert_eq!((binned.width, binned.height), (w / k, h / k));
                    let got = max_diff(&binned, &reference);
                    assert!(got <= tolerance, "{what} {w}x{h} k {k}: {got} (limit {tolerance})");
                }
            }
        }
    }
}
