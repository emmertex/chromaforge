//! Guided Laplacian highlight reconstruction: on a quarter-size copy, the clipped region is inpainted over several
//! iterations of two multi-scale (à-trous B-spline wavelet) passes. The first rebuilds each wavelet layer's clipped
//! channels from a local linear fit against the channel with the most detail there (the guide), the second diffuses
//! the chromaticity (RGB over its norm) into the clipped region with an isotropic heat equation. The result,
//! enlarged again, replaces the clipped pixels and blends into their surroundings over about two pixels.
//!
//! Translated from darktable's `src/iop/hlreconstruct/laplacian.c` (release 4.8.0: `process_laplacian_bayer`,
//! `wavelets_process`, `guide_laplacians`, `heat_PDE_diffusion`) and the B-spline helpers of
//! `src/common/bspline.h` (Copyright (C) 2010-2024 darktable developers, algorithm by Aurélien Pierre), licensed
//! GPL-3.0-or-later, so this module is used under the GPL-3.0 option of the workspace licence (`NOTICE`). The
//! defaults are darktable's (30 iterations, a 64 px reconstruction diameter at full size, no added noise, no flat
//! colour). Changes from the source:
//! - it runs on demosaiced camera RGB (darktable interpolates the mosaic bilinearly first, then remosaics), so the
//!   bilinear interpolation and remosaic steps are left out; the replaced values are blended with the input by the
//!   blurred clip mask as there;
//! - the downscale is a 4 × 4 block mean (darktable: bilinear), the upscale bilinear (the one sampler of the
//!   highlight modes, `super::bilinear`);
//! - the reconstruction diameter is a fraction of the long edge (64 px of a 6000 px edge), so previews and exports
//!   match;
//! - only the clipped region's bounding box, grown by the wavelets' reach, is processed;
//! - fully clipped pixels start from the colour model's white (`super::reconstruct_with`'s `white`) at or above the
//!   clip level instead of the clipped (magenta once white balanced) value, and a rebuilt clipped channel never falls
//!   below the clip level it was recorded at (a channel the clip mask marks, a binned preview's block mean with a
//!   clipped sample among its samples, is a lower bound instead: it never falls below its mean, and is not lifted
//!   to the clip level for being marked, which read as the coloured speckle #548 fixed for the default mode; a
//!   pixel with all three channels clipped is lifted to the clip level either way);
//! - the working buffers are allocated fallibly and the size is budgeted (`MAX_WORKING_BYTES`): where they can't
//!   be had it declines (the picture is untouched) and the caller uses the default mode;
//! - a wavelet layer without detail in any channel keeps its values (the source divides by its zero variance).

use super::{Prepared, bilinear};
use lcc_raster::Rgb32f;
use rayon::prelude::*;

/// Downscale factor of the reconstruction (darktable's `DS_FACTOR`).
const DS: usize = 4;
/// Iterations of the two passes (darktable's default).
const ITERATIONS: usize = 30;
/// The reconstruction diameter as a fraction of the long edge: darktable's default 64 px on a 6000 px image.
const DIAMETER: f32 = 64.0 / 6000.0;
/// The most wavelet scales (darktable's `MAX_NUM_SCALES`).
const MAX_SCALES: u32 = 12;
const B_SPLINE_SIGMA: f32 = 1.055_365_1;
const B_SPLINE_TO_LAPLACIAN: f32 = 3.182_727_4;

type Px = [f32; 4];

/// Working bytes of a picture's reconstruction a pixel: the clipped channels (3), the starting image, the mask, the
/// mask's box mean with its intermediate (16 each, at their peak all but one at once), and the quarter-size
/// buffers of the wavelets, rounded up.
const BYTES_PER_PIXEL: usize = 80;
/// The most working bytes a reconstruction may take (a 45 MP picture takes 3.6 GB; this allows about 100 MP on a
/// 64-bit target, about 13 MP on wasm32). A larger picture is rebuilt by the default mode instead.
pub(super) const MAX_WORKING_BYTES: usize = if usize::BITS >= 64 { 8 << 30 } else { 1 << 30 };

/// The working bytes of a `w × h` picture's reconstruction, `None` when they overflow `usize`.
pub(super) fn working_bytes(w: usize, h: usize) -> Option<usize> {
    w.checked_mul(h)?.checked_mul(BYTES_PER_PIXEL)
}

/// Whether a `w × h` picture fits in `budget` bytes of working buffers (a picture that takes exactly `budget` does).
fn within_budget(w: usize, h: usize, budget: usize) -> bool {
    working_bytes(w, h).is_some_and(|b| b <= budget)
}

/// `n` zeroed pixels, or `None` when they can't be had (instead of an abort).
fn zeros(n: usize) -> Option<Vec<Px>> {
    lcc_raster::try_vec(n, [0f32; 4], n, 1).ok()
}

/// darktable's `equivalent_sigma_at_step`, iteratively. The step count is capped at 30: `wavelets` asks for more only
/// from its ninth scale on (step `s * DS` > 30), which a picture needs more than about 96000 px on its long edge for.
fn equivalent_sigma(sigma: f32, s: u32) -> f32 {
    let mut r = sigma;
    for k in 1..=s.min(30) {
        r = (r * r + (2f32.powi(k as i32) * sigma).powi(2)).sqrt();
    }
    r
}

/// Rebuild the clipped channels of `img` (camera RGB, clip level `prep.clip`) with the guided Laplacian method.
/// Returns the number of pixels with a clipped channel; pixels more than two away from all of them are left exactly
/// as they were. `None`, with `img` untouched, when the picture needs more than `budget` bytes of working buffers
/// or they can't be allocated.
pub(super) fn reconstruct(img: &mut Rgb32f, prep: &Prepared, budget: usize) -> Option<usize> {
    let (w, h) = (img.width, img.height);
    if !within_budget(w, h, budget) {
        return None;
    }
    let (wb, clip, white) = (prep.wb, prep.clip, prep.white);
    let flags = prep.flags(img)?;
    let count = flags.iter().filter(|f| Prepared::any(**f)).count();
    if count == 0 {
        return Some(0);
    }
    // the white-balanced neutral in camera RGB, for fully clipped pixels
    let neutral: [f32; 3] = std::array::from_fn(|c| white[c] / wb[c]);
    let mut interp = zeros(w * h)?;
    interp.par_iter_mut().zip(img.data.par_iter()).zip(flags.par_iter()).for_each(|((o, p), f)| {
        let p = p.map(|v| if v.is_finite() { v.max(0.0) } else { clip });
        let q = if f.iter().all(|&c| c) {
            let k = (0..3).map(|c| p[c].max(clip) / neutral[c]).fold(0f32, f32::max);
            std::array::from_fn(|c| neutral[c] * k)
        } else {
            p
        };
        *o = [q[0], q[1], q[2], (q[0] * q[0] + q[1] * q[1] + q[2] * q[2]).sqrt()];
    });
    let mut mask = zeros(w * h)?;
    mask.par_iter_mut().zip(flags.par_iter()).for_each(|(o, f)| {
        let on = |b: bool| if b { 1.0 } else { 0.0 };
        *o = [on(f[0]), on(f[1]), on(f[2]), on(Prepared::any(*f))];
    });
    // dt_box_mean(clipping_mask, …, radius 2, 1 iteration)
    let mask = box_mean(&mask, w, h, 2)?;
    let (dw, dh) = (w.div_ceil(DS), h.div_ceil(DS));
    let ds_mask = downscale(&mask, w, h, dw, dh)?;
    let ds_img = downscale(&interp, w, h, dw, dh)?;
    drop(interp);
    // the scales reaching the reconstruction diameter, on the downscaled image
    let radius = (DIAMETER * w.max(h) as f32 / DS as f32).max(2.0);
    let scales = (radius.log2().ceil() as u32).clamp(1, MAX_SCALES);
    // only the clipped region and the wavelets' reach around it
    let reach = 4usize.saturating_mul(1usize << scales);
    let mut bb = (usize::MAX, usize::MAX, 0usize, 0usize);
    for (i, m) in ds_mask.iter().enumerate() {
        if m[3] > 0.0 {
            let (x, y) = (i % dw, i / dw);
            bb = (bb.0.min(x), bb.1.min(y), bb.2.max(x), bb.3.max(y));
        }
    }
    if bb.0 == usize::MAX {
        return Some(count);
    }
    let (x0, y0) = (bb.0.saturating_sub(reach), bb.1.saturating_sub(reach));
    let (x1, y1) = (bb.2.saturating_add(reach).min(dw - 1), bb.3.saturating_add(reach).min(dh - 1));
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    let crop = |src: &[Px]| -> Option<Vec<Px>> {
        let mut out = zeros(cw * ch)?;
        out.par_iter_mut().enumerate().for_each(|(i, o)| *o = src.get((y0 + i / cw) * dw + x0 + i % cw).copied().unwrap_or([0.0; 4]));
        Some(out)
    };
    let cmask = crop(&ds_mask)?;
    let mut cimg = crop(&ds_img)?;
    drop((ds_mask, ds_img));
    for _ in 0..ITERATIONS {
        let ratios = wavelets(&cimg, &cmask, cw, ch, scales, Variant::Guide)?;
        cimg = wavelets(&ratios, &cmask, cw, ch, scales, Variant::Diffuse)?;
    }
    // enlarge (bilinear) where the blurred mask reaches and blend in
    let sample = |x: usize, y: usize| -> Px {
        bilinear(&cimg, cw, ch, (x as f32 + 0.5) / DS as f32 - 0.5 - x0 as f32, (y as f32 + 0.5) / DS as f32 - 0.5 - y0 as f32)
    };
    img.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, p) in row.iter_mut().enumerate() {
            let i = y * w + x;
            let op = mask.get(i).map(|m| m[3]).unwrap_or(0.0);
            if op <= 0.0 {
                continue;
            }
            let f = flags.get(i).copied().unwrap_or([false; 3]);
            let blown = f.iter().all(|&c| c);
            let r = sample(x, y);
            let src = *p;
            *p = std::array::from_fn(|c| {
                let own = if src[c].is_finite() { src[c] } else { clip };
                let v = op * r[c].max(0.0) + (1.0 - op) * own;
                // a clipped channel is a lower bound: never below what was recorded (by value that is at least
                // the clip level; a masked block mean is not lifted to it), except that a pixel with all three
                // channels clipped is lifted to the clip level (as it was started from it, and as the default mode does)
                let v = if f[c] { v.max(if blown { own.max(clip) } else { own }) } else { v };
                if v.is_finite() { v } else { own }
            });
        }
    });
    Some(count)
}

/// Mean over a `(2r + 1)²` window clipped to the image, per channel. (Not [`lcc_raster::resample::half`] or
/// `super::pull`: those pool disjoint 2 × 2 blocks, this is a sliding window.)
fn box_mean(src: &[Px], w: usize, h: usize, r: usize) -> Option<Vec<Px>> {
    let mut horiz = zeros(w * h)?;
    horiz.par_iter_mut().enumerate().for_each(|(i, o)| {
        let (x, y) = (i % w, i / w);
        let (a, b) = (x.saturating_sub(r), (x + r).min(w - 1));
        let mut s = [0f32; 4];
        for xx in a..=b {
            let p = src.get(y * w + xx).copied().unwrap_or([0.0; 4]);
            (0..4).for_each(|c| s[c] += p[c]);
        }
        *o = s.map(|v| v / (b - a + 1) as f32);
    });
    let mut out = zeros(w * h)?;
    out.par_iter_mut().enumerate().for_each(|(i, o)| {
        let (x, y) = (i % w, i / w);
        let (a, b) = (y.saturating_sub(r), (y + r).min(h - 1));
        let mut s = [0f32; 4];
        for yy in a..=b {
            let p = horiz.get(yy * w + x).copied().unwrap_or([0.0; 4]);
            (0..4).for_each(|c| s[c] += p[c]);
        }
        *o = s.map(|v| v / (b - a + 1) as f32);
    });
    Some(out)
}

/// Block means of `DS` × `DS` pixels (the last row and column of blocks may be partial). A partial block averages
/// only the pixels it has, which [`lcc_raster::resample::half`] (clamping to the edge pixel, so counting it twice)
/// does not, so this stays local.
fn downscale(src: &[Px], w: usize, h: usize, dw: usize, dh: usize) -> Option<Vec<Px>> {
    let mut out = zeros(dw * dh)?;
    out.par_iter_mut().enumerate().for_each(|(i, o)| {
        let (bx, by) = (i % dw, i / dw);
        let mut s = [0f32; 4];
        let mut n = 0f32;
        for y in by * DS..((by + 1) * DS).min(h) {
            for x in bx * DS..((bx + 1) * DS).min(w) {
                let p = src.get(y * w + x).copied().unwrap_or([0.0; 4]);
                (0..4).for_each(|c| s[c] += p[c]);
                n += 1.0;
            }
        }
        *o = if n > 0.0 { s.map(|v| v / n) } else { s };
    });
    Some(out)
}

/// À-trous B-spline blur with holes of `mult`, negatives clipped (`blur_2D_Bspline`), edges clamped.
fn blur(src: &[Px], w: usize, h: usize, mult: usize) -> Option<Vec<Px>> {
    const K: [f32; 5] = [1.0 / 16.0, 4.0 / 16.0, 6.0 / 16.0, 4.0 / 16.0, 1.0 / 16.0];
    let tap = |i: usize, k: usize, n: usize| -> usize { (i + k * mult).saturating_sub(2 * mult).min(n - 1) };
    let mut vert = zeros(w * h)?;
    vert.par_iter_mut().enumerate().for_each(|(i, o)| {
        let (x, y) = (i % w, i / w);
        let mut s = [0f32; 4];
        for (k, kv) in K.iter().enumerate() {
            let p = src.get(tap(y, k, h) * w + x).copied().unwrap_or([0.0; 4]);
            (0..4).for_each(|c| s[c] += kv * p[c]);
        }
        *o = s.map(|v| v.max(0.0));
    });
    let mut out = zeros(w * h)?;
    out.par_iter_mut().enumerate().for_each(|(i, o)| {
        let (x, y) = (i % w, i / w);
        let mut s = [0f32; 4];
        for (k, kv) in K.iter().enumerate() {
            let p = vert.get(y * w + tap(x, k, w)).copied().unwrap_or([0.0; 4]);
            (0..4).for_each(|c| s[c] += kv * p[c]);
        }
        *o = s.map(|v| v.max(0.0));
    });
    Some(out)
}

#[derive(Clone, Copy, PartialEq)]
enum Variant {
    /// `guide_laplacians`: RGB in, chromaticity ratios and norm out.
    Guide,
    /// `heat_PDE_diffusion`: ratios and norm in, RGB (and norm) out.
    Diffuse,
}

/// `wavelets_process`: decompose, reconstruct each layer where clipped, and sum back.
fn wavelets(input: &[Px], mask: &[Px], w: usize, h: usize, scales: u32, variant: Variant) -> Option<Vec<Px>> {
    let mut out = zeros(w * h)?;
    let mut lf_in = zeros(w * h)?;
    lf_in.iter_mut().zip(input).for_each(|(o, i)| *o = *i);
    for s in 0..scales {
        let mult = 1usize << s;
        let lf = blur(&lf_in, w, h, mult)?;
        let mut hf = zeros(w * h)?;
        hf.par_iter_mut().zip(lf_in.par_iter().zip(lf.par_iter())).for_each(|(o, (a, b))| *o = std::array::from_fn(|c| a[c] - b[c]));
        let radius_sq = equivalent_sigma(B_SPLINE_SIGMA, s * DS as u32).powi(2);
        let last = s + 1 == scales;
        let at = |x: usize, y: usize| hf.get(y * w + x).copied().unwrap_or([0.0; 4]);
        out.par_iter_mut().enumerate().for_each(|(i, o)| {
            let (x, y) = (i % w, i / w);
            let m = mask.get(i).copied().unwrap_or([0.0; 4]);
            let mut high = at(x, y);
            if m[3] > 0.0 {
                let xs = [x.saturating_sub(mult), x, (x + mult).min(w - 1)];
                let ys = [y.saturating_sub(mult), y, (y + mult).min(h - 1)];
                let mut nb = [[0f32; 4]; 9];
                for (r, &yy) in ys.iter().enumerate() {
                    for (c, &xx) in xs.iter().enumerate() {
                        nb[r * 3 + c] = at(xx, yy);
                    }
                }
                match variant {
                    Variant::Guide => guide(&mut high, &nb, &m, 1.0 / radius_sq),
                    Variant::Diffuse => diffuse(&mut high, &nb, &m),
                }
            }
            if s == 0 {
                *o = high;
            } else {
                (0..4).for_each(|c| o[c] += high[c]);
            }
            if last {
                let l = lf.get(i).copied().unwrap_or([0.0; 4]);
                (0..3).for_each(|c| o[c] = (o[c] + l[c]).max(0.0));
                let src = input.get(i).copied().unwrap_or([0.0; 4]);
                match variant {
                    Variant::Guide => {
                        let norm = (o[0] * o[0] + o[1] * o[1] + o[2] * o[2]).sqrt().max(1e-6);
                        (0..3).for_each(|c| o[c] /= norm);
                        o[3] = norm;
                    }
                    Variant::Diffuse => {
                        if m[3] > 0.0 {
                            let norm = (o[0] * o[0] + o[1] * o[1] + o[2] * o[2]).sqrt();
                            if norm > 1e-4 {
                                (0..3).for_each(|c| o[c] /= norm);
                            }
                        }
                        // the norm is not diffused: the ratios take the input's back
                        o[3] = src[3];
                        (0..3).for_each(|c| o[c] *= o[3]);
                    }
                }
                if !o.iter().all(|v| v.is_finite()) {
                    *o = [0.0; 4];
                }
            }
        });
        lf_in = lf;
    }
    Some(out)
}

/// `guide_laplacians`, one pixel: each clipped channel's detail from a linear fit on the channel with the most.
fn guide(high: &mut Px, nb: &[Px; 9], m: &Px, scale_multiplier: f32) {
    let mut mean = [0f32; 3];
    for p in nb {
        (0..3).for_each(|c| mean[c] += p[c] / 9.0);
    }
    let mut var = [0f32; 3];
    for p in nb {
        (0..3).for_each(|c| var[c] += (p[c] - mean[c]).powi(2) / 9.0);
    }
    let Some(g) = (0..3).filter(|&c| var[c] > 0.0).max_by(|&a, &b| var[a].total_cmp(&var[b])) else { return };
    let mut cov = [0f32; 3];
    for p in nb {
        (0..3).for_each(|c| cov[c] += (p[c] - mean[c]) * (p[g] - mean[g]) / 9.0);
    }
    let guide = high[g];
    for c in 0..3 {
        let a = (cov[c] / var[g]).max(0.0);
        let b = mean[c] - a * mean[g];
        let k = m[c] * scale_multiplier;
        let v = k * (a * guide + b) + (1.0 - k) * high[c];
        if v.is_finite() {
            high[c] = v;
        }
    }
}

/// `heat_PDE_diffusion`, one pixel: isotropic diffusion of the clipped channels (no flat-colour term).
fn diffuse(high: &mut Px, nb: &[Px; 9], m: &Px) {
    const KERNEL: [f32; 9] = [0.25, 0.5, 0.25, 0.5, -3.0, 0.5, 0.25, 0.5, 0.25];
    for c in 0..3 {
        let lap: f32 = nb.iter().zip(KERNEL).map(|(p, k)| p[c] * k).sum();
        let v = high[c] + m[c] * lap / B_SPLINE_TO_LAPLACIAN;
        if v.is_finite() {
            high[c] = v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A picture fits when its working bytes are within the budget: exactly the budget does, one byte less does not.
    #[test]
    fn a_picture_fits_up_to_exactly_the_budget() {
        let (w, h) = (1000usize, 700usize);
        let need = working_bytes(w, h).unwrap();
        assert_eq!(need, w * h * BYTES_PER_PIXEL);
        assert!(within_budget(w, h, need + 1));
        assert!(within_budget(w, h, need));
        assert!(!within_budget(w, h, need - 1));
        assert!(!within_budget(w, h, 0));
        assert!(within_budget(0, 0, 0) && within_budget(0, 100, 0));
        // sizes whose product overflows are never within a budget
        assert_eq!(working_bytes(usize::MAX, 2), None);
        assert_eq!(working_bytes(usize::MAX / BYTES_PER_PIXEL + 1, 1), None);
        assert!(!within_budget(usize::MAX, 2, usize::MAX));
        // the default budget takes the large sensors but not a 16-shot Pixel Shift merge of a 45 MP body
        if usize::BITS >= 64 {
            assert!(within_budget(8256, 5504, MAX_WORKING_BYTES));
            assert!(!within_budget(16512, 11008, MAX_WORKING_BYTES));
        }
    }

    /// A buffer that can't be had is `None`, not an abort: a size past the largest image buffer is refused without
    /// being allocated.
    #[cfg(target_pointer_width = "64")]
    #[test]
    fn an_unallocatable_buffer_is_none() {
        assert!(zeros(0).is_some_and(|v| v.is_empty()));
        assert!(zeros(16).is_some_and(|v| v.len() == 16 && v.iter().all(|p| *p == [0.0; 4])));
        assert!(zeros(1 << 33).is_none());
        assert!(zeros(usize::MAX).is_none());
    }

    /// Over its budget the Laplacian declines (`None`) and leaves the picture untouched; within it, it works.
    #[test]
    fn a_picture_over_budget_is_declined_untouched() {
        let img = Rgb32f::from_fn(40, 30, |x, _| if x > 20 { [1.0; 3] } else { [0.4; 3] });
        let prep = crate::highlight::prepare(&img, [1.0; 3], 0.99, [1.0; 3], None).unwrap();
        let need = working_bytes(40, 30).unwrap();
        let mut over = img.clone();
        assert_eq!(reconstruct(&mut over, &prep, need - 1), None);
        assert!(over.data == img.data);
        let mut within = img.clone();
        assert_eq!(reconstruct(&mut within, &prep, need), Some(19 * 30));
        assert!(within.data != img.data);
    }
}
