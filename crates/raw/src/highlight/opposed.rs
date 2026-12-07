//! Inpaint opposed highlight reconstruction: a clipped channel is rebuilt from the mean of the two other
//! ("opposed") channels, taken as cube roots, plus a chrominance offset measured on the unclipped content right
//! around the clipped areas.
//!
//! Translated from darktable's `src/iop/hlreconstruct/opposed.c` (release 4.8.0: `_process_linear_opposed`,
//! `_calc_linear_refavg`, `_mask_dilated`; Copyright (C) 2022-2024 darktable developers, algorithm by
//! garagecoder, Iain and Hanno Schwalm), licensed GPL-3.0-or-later, so this module is used under the GPL-3.0 option
//! of the workspace licence (`NOTICE`). The linear (sRAW) variant is the one ported, since this crate reconstructs
//! on demosaiced camera RGB rather than on the mosaic. Changes from the source:
//! - the data is camera RGB before white balance with one clip level for all channels; the algorithm runs on the
//!   white-balanced values (as darktable's does) and divides the multipliers back out;
//! - borders are handled with bounds checks instead of being skipped, and the 3 × 3 cell grid covers partial cells;
//! - a pixel with all three channels clipped becomes the colour model's white (`super::reconstruct_with`'s
//!   `white`) at the brightest rebuilt level, so fully blown areas stay neutral when darkened (#523);
//! - non-finite results fall back to the clip level;
//! - a channel the clip mask marks (a binned preview's block mean with a clipped sample among its samples) is a lower
//!   bound, not a clipped value: it becomes the larger of its mean and the estimate, and is not raised to the clip
//!   level for being marked (that read as the coloured speckle #548 fixed for the default mode); a channel clipped by
//!   value is above the clip level to begin with, so for it nothing differs. A pixel with all three channels
//!   clipped is lifted to the clip levels either way.

use super::Prepared;
use lcc_raster::Rgb32f;
use rayon::prelude::*;

/// darktable's `HL_POWERF`: the opposed mean is taken over cube roots.
const HL_POWERF: f32 = 3.0;
/// Pixels per side of a mask cell (darktable's `_raw_to_cmap`).
const CELL: usize = 3;
/// A channel's chrominance offset is measured only from more than this many unclipped samples (linear variant):
/// with exactly `MIN_SAMPLES` or fewer the offset is 0.
const MIN_SAMPLES: u64 = 30;

/// The opposed mean for channel `c` of white-balanced `v` (`_calc_linear_refavg`).
fn refavg(v: &[f32; 3], c: usize) -> f32 {
    let r = v.map(|x| x.max(0.0).powf(1.0 / HL_POWERF));
    let opp = match c {
        0 => 0.5 * (r[1] + r[2]),
        1 => 0.5 * (r[0] + r[2]),
        _ => 0.5 * (r[0] + r[1]),
    };
    opp.powf(HL_POWERF)
}

/// Add the unclipped samples of one pixel (white-balanced values `v`, clip levels `lim` per channel) that count for
/// the chrominance offset to the per-channel `sums` and `cnts`: a channel with a clipped cell within reach (`near`),
/// not clipped itself (`f`), finite, above 0.2 of its clip level and below it (both bounds strict).
fn accumulate(sums: &mut [f64; 3], cnts: &mut [u64; 3], v: [f32; 3], lim: [f32; 3], near: [bool; 3], f: [bool; 3]) {
    for c in 0..3 {
        if near[c] && !f[c] && v[c].is_finite() && v[c] > 0.2 * lim[c] && v[c] < lim[c] {
            let d = v[c] - refavg(&v, c);
            if d.is_finite() {
                sums[c] += d as f64;
                cnts[c] += 1;
            }
        }
    }
}

/// The mean chrominance offset of each channel, 0 where it was measured from no more than [`MIN_SAMPLES`] samples.
/// (Counted in integers: an `f32` count stops at 2^24.)
fn offsets(sums: [f64; 3], cnts: [u64; 3]) -> [f32; 3] {
    std::array::from_fn(|c| if cnts[c] > MIN_SAMPLES { (sums[c] / cnts[c] as f64) as f32 } else { 0.0 })
}

/// Rebuild the clipped channels of `img` (camera RGB, clip level `prep.clip`) with the inpaint-opposed method.
/// Returns the number of pixels with a clipped channel; the others are left exactly as they were. `None` (and `img`
/// untouched) when the working memory can't be had.
pub(super) fn reconstruct(img: &mut Rgb32f, prep: &Prepared) -> Option<usize> {
    let (w, h) = (img.width, img.height);
    let (wb, clip, white) = (prep.wb, prep.clip, prep.white);
    let flags = prep.flags(img)?;
    let count = flags.iter().filter(|f| Prepared::any(**f)).count();
    if count == 0 {
        return Some(0);
    }
    // which cells hold a clipped sample of each colour, then that grown by about three cells
    let (mw, mh) = (w.div_ceil(CELL), h.div_ceil(CELL));
    let mut mask = lcc_raster::try_vec(mw * mh, [false; 3], mw, mh).ok()?;
    for (i, f) in flags.iter().enumerate() {
        let (x, y) = (i % w, i / w);
        if let Some(m) = mask.get_mut((y / CELL) * mw + x / CELL) {
            for c in 0..3 {
                m[c] |= f[c];
            }
        }
    }
    let dilated: Vec<[bool; 3]> = (0..mw * mh)
        .into_par_iter()
        .map(|i| {
            let (x, y) = ((i % mw) as isize, (i / mw) as isize);
            let mut out = [false; 3];
            for dy in -3isize..=3 {
                for dx in -3isize..=3 {
                    if dx.abs() == 3 && dy.abs() == 3 {
                        continue;
                    }
                    let (xx, yy) = (x + dx, y + dy);
                    if xx < 0 || yy < 0 || xx >= mw as isize || yy >= mh as isize {
                        continue;
                    }
                    if let Some(m) = mask.get(yy as usize * mw + xx as usize) {
                        for c in 0..3 {
                            out[c] |= m[c];
                        }
                    }
                }
            }
            out
        })
        .collect();
    // the chrominance offset: unclipped samples well above black right around the clipped areas
    let lims = wb.map(|m| clip * m);
    let (sums, cnts) = img
        .data
        .par_iter()
        .enumerate()
        .fold(
            || ([0f64; 3], [0u64; 3]),
            |(mut s, mut n), (i, p)| {
                let (x, y) = (i % w, i / w);
                let near = dilated.get((y / CELL) * mw + x / CELL).copied().unwrap_or([false; 3]);
                let f = flags.get(i).copied().unwrap_or([true; 3]);
                accumulate(&mut s, &mut n, [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]], lims, near, f);
                (s, n)
            },
        )
        .reduce(|| ([0f64; 3], [0u64; 3]), |(a, b), (c, d)| ([a[0] + c[0], a[1] + c[1], a[2] + c[2]], [b[0] + d[0], b[1] + d[1], b[2] + d[2]]));
    let chroma = offsets(sums, cnts);
    img.data.par_iter_mut().zip(flags.par_iter()).for_each(|(p, f)| {
        if !Prepared::any(*f) {
            return;
        }
        let v = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
        let mut out = v;
        for c in 0..3 {
            let lim = clip * wb[c];
            let own = if v[c].is_finite() { v[c].max(0.0) } else { lim };
            out[c] = if f[c] {
                // a lower bound (the mean of a block with a clipped sample, or a value at the clip level): never
                // below what was recorded, and not lifted to the clip level for being flagged
                let r = refavg(&v, c) + chroma[c];
                if r.is_finite() { own.max(r) } else { own }
            } else {
                own
            };
        }
        if f.iter().all(|&c| c) {
            // fully blown: the colour model's white, as bright as the brightest rebuilt channel (at least the clip
            // levels)
            let level = (0..3).map(|c| out[c].max(clip * wb[c]) / white[c]).fold(0f32, f32::max);
            out = std::array::from_fn(|c| white[c] * level);
        }
        *p = std::array::from_fn(|c| {
            let q = out[c] / wb[c];
            if q.is_finite() { q } else { clip }
        });
    });
    Some(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::highlight::{Mode, reconstruct_mode};

    /// The `f32` just below / above `v` (positive `v`).
    fn below(v: f32) -> f32 {
        f32::from_bits(v.to_bits() - 1)
    }
    fn above(v: f32) -> f32 {
        f32::from_bits(v.to_bits() + 1)
    }

    /// The offset of a channel needs MORE than `MIN_SAMPLES` samples (strict), whatever their sum.
    #[test]
    fn the_offset_needs_more_than_the_minimum_samples() {
        for (n, want) in
            [(0u64, 0.0f32), (1, 0.0), (MIN_SAMPLES - 1, 0.0), (MIN_SAMPLES, 0.0), (MIN_SAMPLES + 1, 0.5), (MIN_SAMPLES + 2, 0.5), (1000, 0.5)]
        {
            let got = offsets([n as f64 * 0.5, 0.0, n as f64 * 0.5], [n, 0, n]);
            assert_eq!(got, [want, 0.0, want], "{n} samples");
        }
        // (an f32 count stops at 2^24: 16 777 217 is not one)
        let n = (1u64 << 24) + 1;
        assert_eq!(offsets([n as f64 * 0.25; 3], [n; 3]), [0.25; 3]);
        assert_eq!(MIN_SAMPLES, 30);
    }

    /// A sample counts for the offset only strictly between 0.2 of its clip level and the clip level, finite, in a
    /// channel with a clipped cell nearby that is not itself clipped.
    #[test]
    fn samples_count_strictly_between_a_fifth_of_the_clip_level_and_the_clip_level() {
        let lim = [1.0f32, 2.0, 0.5];
        let count = |v: [f32; 3], near: [bool; 3], f: [bool; 3]| {
            let (mut s, mut n) = ([0f64; 3], [0u64; 3]);
            accumulate(&mut s, &mut n, v, lim, near, f);
            n
        };
        let all = [true; 3];
        let none = [false; 3];
        // channel 0: lim 1.0; the lower bound 0.2 · lim and the clip level are both excluded
        for (x, want) in [(0.2 * lim[0], 0), (above(0.2 * lim[0]), 1), (below(0.2 * lim[0]), 0), (below(lim[0]), 1), (lim[0], 0), (above(lim[0]), 0)]
        {
            assert_eq!(count([x, 9.0, 9.0], all, none)[0], want, "{x}");
        }
        // channel 1: lim 2.0, so 0.4 is the bound (the channel's own level, not channel 0's)
        for (x, want) in [(0.4, 0), (above(0.4), 1), (below(2.0), 1), (2.0, 0)] {
            assert_eq!(count([0.5, x, 0.5], all, none)[1], want, "{x}");
        }
        // not near a clipped cell, clipped itself, not a number: not counted
        assert_eq!(count([0.5, 0.5, 0.2], none, none), [0; 3]);
        assert_eq!(count([0.5, 0.5, 0.2], all, all), [0; 3]);
        // (a pixel with a channel that is not a number has no finite offset in any channel)
        assert_eq!(count([f32::NAN, f32::INFINITY, 0.2], all, none), [0; 3]);
        // the channels are independent
        assert_eq!(count([0.5, 0.5, 0.2], [true, false, true], [false, false, true]), [1, 0, 0]);
    }

    /// One clipped green pixel in a 12 x 3 picture (the cells around it are all within reach of the dilation), and
    /// `unqualified` of the other 35 pixels left too dark to count: green's offset is measured from the remaining
    /// `35 - unqualified` samples. Returns the rebuilt green of the clipped pixel: `1.0` (its own value) without the
    /// offset, `1.2` with it (the neighbours' green stands 0.3 above their opposed mean; the clipped pixel's red and
    /// blue are 0.9).
    fn rebuilt_green_with(samples: usize) -> f32 {
        let dark = 35 - samples;
        let mut img = Rgb32f::from_fn(12, 3, |_, _| [0.2, 0.5, 0.2]);
        for p in img.data.iter_mut().skip(1).take(dark) {
            *p = [0.2, 0.05, 0.2];
        }
        img.data[0] = [0.9, 1.0, 0.9];
        assert_eq!(reconstruct_mode(&mut img, [1.0; 3], 0.99, [1.0; 3], Mode::Opposed, None), 1);
        img.data[0][1]
    }

    /// The offset is applied from `MIN_SAMPLES + 1` samples, not from `MIN_SAMPLES` (F30: `>=` and a tenfold
    /// minimum both survived).
    #[test]
    fn the_offset_applies_from_one_more_than_the_minimum_samples() {
        let n = MIN_SAMPLES as usize;
        for samples in [n - 1, n] {
            let g = rebuilt_green_with(samples);
            assert!((g - 1.0).abs() < 1e-5, "{samples} samples: {g}");
        }
        for samples in [n + 1, n + 2, 35] {
            let g = rebuilt_green_with(samples);
            assert!((g - 1.2).abs() < 1e-4, "{samples} samples: {g}");
        }
    }

    /// A channel the clip mask marks (a block mean) is a lower bound: it comes out at least its mean and nowhere near
    /// the clip level, while one clipped by value stays at the clip level or above and a fully marked pixel is lifted
    /// to the clip levels.
    #[test]
    fn a_marked_channel_is_not_lifted_to_the_clip_level() {
        let mut img = Rgb32f::filled(16, 16, [0.5, 0.5, 0.5]);
        img.data[8 * 16 + 8] = [0.5, 0.5, 0.5];
        img.data[2 * 16 + 2] = [0.5, 1.0, 0.5];
        let mut mask = vec![0u8; 256];
        mask[8 * 16 + 8] = crate::highlight::CLIPPED_G;
        assert_eq!(reconstruct_mode(&mut img, WB, 0.99, [1.0; 3], Mode::Opposed, Some(&mask)), 2);
        let g = img.get(8, 8)[1];
        assert!((0.5 - 1e-6..0.6).contains(&g), "{g}");
        assert!(img.get(2, 2)[1] >= 0.99, "{:?}", img.get(2, 2));
        let mut img = Rgb32f::filled(16, 16, [0.5; 3]);
        mask[8 * 16 + 8] = 7;
        assert_eq!(reconstruct_mode(&mut img, [1.0; 3], 0.99, [1.0; 3], Mode::Opposed, Some(&mask)), 1);
        assert!(img.get(8, 8).iter().all(|&v| v >= 0.99 - 1e-4), "{:?}", img.get(8, 8));
    }

    const WB: [f32; 3] = [1.0, 1.0, 1.0];
}
