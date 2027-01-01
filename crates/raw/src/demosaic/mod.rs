//! Demosaicing: CFA mosaic → camera RGB ([`Rgb32f`]), values as normalised (white = 1.0).
//!
//! Methods (each module's header says where it comes from: published descriptions, except RCD, which is translated
//! from RawTherapee):
//! - [`Method::Bilinear`] — average of same-colour neighbours (drafts / thumbnails); works for any pattern.
//! - [`Method::Ppg`] — Patterned Pixel Grouping (Chuan-kai Lin): gradient-selected green, colour-difference R/B.
//! - [`Method::Ahd`] — Adaptive Homogeneity-Directed (Hirakawa & Parks, IEEE TIP 2005): horizontal/vertical
//!   candidates chosen per pixel by CIELab homogeneity. The quality default for Bayer sensors.
//! - [`Method::Detail`] — Enhance ▸ Raw Details: Hamilton–Adams green blended by gradient weights (GBTF-style) and
//!   residual red/blue interpolated along edges (after Kiku et al. 2013); see `detail.rs`.
//! - [`Method::Rcd`] — Ratio Corrected Demosaicing (Luis Sanz Rodríguez), translated from RawTherapee; see `rcd.rs`.
//!   Only an example uses it today (`demosaic_bench`); no render path selects it.
//!
//! X-Trans (and other non-Bayer patterns):
//! - [`Method::Ahd`], [`Method::Detail`] and [`Method::Rcd`] → [`xtrans_ri`]: on the white-balanced mosaic
//!   ([`Options::balance`]), a classified linear (LMMSE) green trained on real X-Trans raws, then red and blue by
//!   residual interpolation. X-Trans in any phase, at least 24 × 24; otherwise `xtrans::directional`.
//! - [`Method::Ppg`] → `xtrans::directional`: our own edge-weighted colour-difference interpolation (faster).
//! - [`Method::Bilinear`] → bilinear.
//!
//! "Bayer" means [`Cfa::is_bayer`]: a 2 × 2 cell with one red, one blue and two greens on a diagonal. Every other
//! pattern, a 2 × 2 one with its greens in a row or column included, takes the non-Bayer path above: the Bayer
//! methods and the GPU kernel read a checkerboard of greens.
//!
//! [`remosaic_rggb`] goes the other way, for callers that need Bayer geometry from a sensor that has none.
//!
//! Every method reproduces a constant-colour mosaic to within 1e-5 (rounding of the weighted means).
//!
//! # Input contract
//!
//! [`Normalized`] data is expected to be finite ([`crate::RawImage::normalized`] guarantees it). What the entry points
//! do with anything else, exactly:
//!
//! - **One sample a pixel with a colour filter array** (every method, Bayer or not): the samples are scanned, and the
//!   mosaic is read with every non-finite one (NaN, ±∞ of a damaged float raw) as 0 ("black"), so every method treats them
//!   alike. A finite sample is never altered (the common path pays one scan and no copy), whatever its size. The picture the
//!   method returns is scanned too: a pixel that came out NaN or ±∞ anyway, because the interpolation overflowed on a huge
//!   finite sample (it starts from about 1e36 with [`Method::Detail`] and about 2e38 with the others, whose
//!   Hamilton–Adams estimate doubles a sample), reads 0. So the picture is always finite, and only the pixels around
//!   such a sample differ from what a clean mosaic gives. Values below 0 are read by [`Method::Rcd`] as 0 (its ratios
//!   need it); the other methods keep them. Past that, no method clamps: normalised data carries headroom above white.
//! - **Three or more samples a pixel, and one sample a pixel without a colour filter array** (a monochrome sensor): copied
//!   as they are (a fourth sample is dropped), non-finite ones included. They are not scanned.
//! - **A mosaic that is not consistent** (see [`try_demosaic_with`]) is refused: [`demosaic_with`] returns a 0 × 0 picture
//!   for it.
//!
//! No method panics on any of it.

mod ahd;
mod bilinear;
mod detail;
mod ppg;
mod rcd;
mod xtrans;
mod xtrans_ri;
mod xtrans_taps;

/// The pieces of the X-Trans demosaic that `examples/xtrans_bench` fits its filters with, so the trainer and the
/// demosaic cannot disagree. Not part of the API.
#[doc(hidden)]
pub mod xtrans_fit {
    pub use super::xtrans_ri::{CLASSES, POSITIONS, classify_with, first_pass_green, gaussian_window, positions, strength_coherence};
}

pub use ahd::{
    AHD_CUBE_ROOT_BIAS, AHD_LAB_A_SCALE, AHD_LAB_B_SCALE, AHD_LAB_CLAMP_MAX, AHD_LAB_EPSILON, AHD_LAB_KAPPA, AHD_LAB_MATRIX, AHD_LAB_OFFSET_DEN,
    AHD_LAB_OFFSET_NUM, AHD_LAB_WHITE_X, AHD_LAB_WHITE_Z, AHD_MARGIN,
};

use crate::{Cfa, Normalized, Rgb32f};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Method {
    Bilinear,
    Ppg,
    /// Adaptive homogeneity-directed: per pixel, the horizontal or vertical candidate that is more homogeneous
    /// (processes V1-V9).
    #[default]
    Ahd,
    /// [`Method::Ahd`] that blends the two candidates where their homogeneity is close, so noise alone no longer picks
    /// one and flat noisy areas don't turn into a maze (process V17, upstream #2094).
    AhdBlend,
    /// Enhance ▸ Raw Details: gradient-weighted green and edge-aware residual red/blue (`detail.rs`). Slower than
    /// AHD; used for the enhanced DNG, not live previews. Non-Bayer patterns take the path AHD takes for them (the
    /// X-Trans interpolator, `xtrans::directional` where that does not apply).
    Detail,
    /// Ratio Corrected Demosaicing (`rcd.rs`, translated from RawTherapee). Non-Bayer patterns use the method AHD
    /// uses for them.
    Rcd,
}

/// A full-size plane with mirror-reflected reads (reflection keeps Bayer parity: −k → k, w−1+k → w−1−k): the one
/// reader of "the sample at `(x, y)`, which may lie outside the picture" for every method. A short buffer reads 0
/// (`T::default()`) rather than panicking; every caller sizes its buffer `w × h`.
#[derive(Clone, Copy)]
pub(crate) struct Plane<'a, T = f32> {
    pub w: usize,
    pub h: usize,
    pub data: &'a [T],
}

impl<'a, T: Copy + Default> Plane<'a, T> {
    pub fn new(w: usize, h: usize, data: &'a [T]) -> Self {
        Plane { w, h, data }
    }
    #[inline]
    pub fn get(&self, x: isize, y: isize) -> T {
        self.data.get(reflect(y, self.h) * self.w + reflect(x, self.w)).copied().unwrap_or_default()
    }
}

/// A single-plane mosaic with its colour filter array; reads reflect like [`Plane`].
#[derive(Clone, Copy)]
pub(crate) struct Mosaic<'a> {
    pub w: usize,
    pub h: usize,
    pub data: &'a [f32],
    pub cfa: &'a Cfa,
}

#[inline]
pub(crate) fn reflect(i: isize, n: usize) -> usize {
    // inside (one unsigned compare: a negative `i` wraps past any `n`), which is nearly every read
    if (i as usize) < n {
        return i as usize;
    }
    reflect_outside(i, n)
}

#[cold]
#[inline(never)]
fn reflect_outside(i: isize, n: usize) -> usize {
    let n = n as isize;
    if n <= 1 {
        return 0;
    }
    let period = 2 * (n - 1);
    let mut i = i.rem_euclid(period);
    if i >= n {
        i = period - i;
    }
    i as usize
}

/// `v` clamped between `a` and `b`: `v.clamp(a.min(b), a.max(b))`, except that it returns `v` as is when both
/// bounds are NaN (NaN samples in a float raw), where `f32::clamp` panics.
#[inline]
pub(crate) fn clamp_between(v: f32, a: f32, b: f32) -> f32 {
    let (lo, hi) = (a.min(b), a.max(b));
    if lo <= hi { v.clamp(lo, hi) } else { v }
}

/// The Hamilton–Adams estimate (US 5,629,734) of the missing colour at a site `c` from its two neighbours `a` and
/// `b` along one axis and the same-colour sites `far_a` and `far_b` two steps out: the neighbours' mean plus a
/// quarter of the site's Laplacian against them. Unclamped; each method limits it its own way.
#[inline]
pub(crate) fn hamilton_adams(a: f32, b: f32, c: f32, far_a: f32, far_b: f32) -> f32 {
    (a + b) * 0.5 + (2.0 * c - far_a - far_b) * 0.25
}

impl<'a> Mosaic<'a> {
    /// The samples as a reflected-read plane.
    #[inline]
    pub fn plane(&self) -> Plane<'a> {
        Plane { w: self.w, h: self.h, data: self.data }
    }
    #[inline]
    pub fn get(&self, x: isize, y: isize) -> f32 {
        self.plane().get(x, y)
    }
    #[inline]
    pub fn color(&self, x: isize, y: isize) -> u8 {
        self.cfa.color_at(reflect(x, self.w), reflect(y, self.h))
    }
}

/// Demosaic normalised raw data. `cpp == 3` data is returned as is; monochrome data is replicated to grey.
pub fn demosaic(n: &Normalized, method: Method) -> Rgb32f {
    demosaic_with(n, method, Options::default())
}

/// Options for [`demosaic_with`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Options {
    /// White-balance gains (camera RGB → balanced; the as-shot multipliers) for the X-Trans demosaic, which
    /// interpolates the balanced mosaic: in camera RGB, R − G and B − G change with brightness across every edge,
    /// and interpolation turns that into colour fringes. Bayer methods ignore it, as they do gains that are not
    /// finite and positive.
    pub balance: Option<[f32; 3]>,
}

/// Why [`try_demosaic_with`] refused a [`Normalized`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DemosaicError {
    /// `cpp` is 0: a picture of pixels without samples.
    #[error("the picture has no samples per pixel")]
    NoSamples,
    /// `width × height × cpp` does not fit in `usize`, or is not the number of samples there are.
    #[error("{width} × {height} pixels of {cpp} samples are not {got} values")]
    SampleCount { width: usize, height: usize, cpp: usize, got: usize },
    /// A one-sample picture whose colour filter array is empty, larger than 16 × 16, has a pattern of another length
    /// than `width × height`, or holds a colour that is not red, green or blue.
    #[error("the colour filter array is not a {0}")]
    BadCfa(&'static str),
}

/// [`demosaic`] with [`Options`]. A [`Normalized`] that is not consistent (see [`try_demosaic_with`]) gives a 0 × 0
/// picture, not a panic or a partial picture.
pub fn demosaic_with(n: &Normalized, method: Method, opts: Options) -> Rgb32f {
    try_demosaic_with(n, method, opts).unwrap_or_else(|_| Rgb32f::new(0, 0))
}

/// The method for a one-sample mosaic with a colour filter array.
fn dispatch(m: &Mosaic, method: Method, opts: Options) -> Rgb32f {
    if !m.cfa.is_bayer() {
        return match method {
            Method::Bilinear => bilinear::bilinear(m),
            Method::Ppg => xtrans::directional(m),
            Method::Ahd | Method::AhdBlend | Method::Detail | Method::Rcd => {
                xtrans_ri::demosaic(m, opts.balance).unwrap_or_else(|| xtrans::directional(m))
            }
        };
    }
    if m.w < 4 || m.h < 4 {
        return bilinear::bilinear(m);
    }
    match method {
        Method::Bilinear => bilinear::bilinear(m),
        Method::Ppg => ppg::ppg(m),
        Method::Ahd => ahd::ahd(m, false),
        Method::AhdBlend => ahd::ahd(m, true),
        Method::Detail => detail::detail(m),
        Method::Rcd => rcd::rcd(m),
    }
}

/// Whether every sample is finite: one pass that reads the samples and stops for nothing (about a percent of an AHD
/// demosaic of the same mosaic).
fn all_finite(data: &[f32]) -> bool {
    use rayon::prelude::*;
    data.par_chunks(1 << 16).all(|c| c.iter().fold(true, |ok, v| ok & v.is_finite()))
}

/// The samples as the methods read them: every non-finite one as 0, the rest as they are (borrowed untouched when all
/// are finite).
fn finite_samples(data: &[f32]) -> std::borrow::Cow<'_, [f32]> {
    if all_finite(data) {
        std::borrow::Cow::Borrowed(data)
    } else {
        std::borrow::Cow::Owned(data.iter().map(|&v| if v.is_finite() { v } else { 0.0 }).collect())
    }
}

/// Every non-finite value of `v` set to 0, after one scan that finds none in the usual case (a picture from finite
/// samples is finite unless the interpolation overflowed).
fn zero_non_finite(v: &mut [f32]) {
    if !all_finite(v) {
        for x in v.iter_mut().filter(|x| !x.is_finite()) {
            *x = 0.0;
        }
    }
}

/// [`demosaic_with`] that says why it refused. A `Normalized` is consistent when `cpp` is at least 1, `data` holds
/// exactly `width × height × cpp` samples (a zero side is an empty picture, of the size it names) and, for one
/// sample a pixel with a colour filter array, that array is a valid pattern (non-empty, at most 16 × 16, exactly
/// `width × height` entries, only colours 0 to 2). On a mosaic, samples that are not finite are read as 0 and pixels that
/// overflowed come out 0; three-sample and monochrome data pass through as they are (see the module docs).
pub fn try_demosaic_with(n: &Normalized, method: Method, opts: Options) -> Result<Rgb32f, DemosaicError> {
    let (w, h, cpp) = (n.width, n.height, n.cpp);
    if cpp == 0 {
        return Err(DemosaicError::NoSamples);
    }
    let expected = w.checked_mul(h).and_then(|p| p.checked_mul(cpp));
    if expected != Some(n.data.len()) {
        return Err(DemosaicError::SampleCount { width: w, height: h, cpp, got: n.data.len() });
    }
    if cpp == 1
        && let Some(cfa) = &n.cfa
        && (!cfa.valid() || cfa.pattern.iter().any(|&c| c > 2))
    {
        return Err(DemosaicError::BadCfa("valid pattern of red, green and blue sites"));
    }
    if w == 0 || h == 0 {
        return Ok(Rgb32f::new(w, h));
    }
    Ok(match (&n.cfa, cpp) {
        (_, 3) => Rgb32f { width: w, height: h, data: n.data.as_chunks::<3>().0.iter().map(|c| [c[0], c[1], c[2]]).collect() },
        // four colours develop from their first three; narrower data (refused by `RawImage::validate`, issue #1511)
        // repeats its last sample instead of reading past the pixel
        (_, cpp) if cpp != 1 => Rgb32f {
            width: w,
            height: h,
            data: n
                .data
                .chunks_exact(cpp)
                .map(|c| {
                    let s = |i: usize| c.get(i).or(c.last()).copied().unwrap_or(0.0);
                    [s(0), s(1), s(2)]
                })
                .collect(),
        },
        (None, _) => Rgb32f { width: w, height: h, data: n.data.iter().map(|&v| [v; 3]).collect() },
        (Some(cfa), _) => {
            // the one place that handles a sample that is not finite, so every method sees the same mosaic
            let data = finite_samples(&n.data);
            let mut rgb = dispatch(&Mosaic { w, h, data: &data, cfa }, method, opts);
            zero_non_finite(rgb.data.as_flattened_mut());
            rgb
        }
    })
}

/// Re-mosaic a non-Bayer (X-Trans) raw as RGGB, so Bayer-only consumers (AI denoise) can read it.
/// Ported from upstream PR #1828 (`MIT`; see `NOTICE`) and adapted.
///
/// `None` when the mosaic is not one this can rebuild: already demosaiced data (`cpp != 1`), no CFA, a
/// CFA that is already Bayer (read that one as it is), a pattern whose size does not match its colours
/// or holding a colour that is not red, green or blue (RGBE, CYGM) or missing one of the three, or a
/// size that does not match the samples. The samples are read as [`try_demosaic_with`] reads a mosaic: a sample that is not
/// finite as 0, and a value that came out not finite (an overflow on a huge sample) as 0.
pub fn remosaic_rggb(n: &Normalized) -> Option<Normalized> {
    let cfa = n.cfa.as_ref()?;
    if n.cpp != 1 || cfa.is_bayer() {
        return None;
    }
    if cfa.width == 0 || cfa.height == 0 || cfa.width.checked_mul(cfa.height) != Some(cfa.pattern.len()) {
        return None;
    }
    if !(0..=2).all(|c| cfa.pattern.contains(&c)) || cfa.pattern.iter().any(|&c| c > 2) {
        return None;
    }
    if n.width == 0 || n.height == 0 || n.width.checked_mul(n.height) != Some(n.data.len()) {
        return None;
    }
    let samples = finite_samples(&n.data);
    let mut data = xtrans::rggb(&Mosaic { w: n.width, h: n.height, data: &samples, cfa });
    zero_non_finite(&mut data);
    Some(Normalized { width: n.width, height: n.height, cpp: 1, data, cfa: Some(Cfa::bayer_static("RGGB")) })
}

/// Build a mosaic from an RGB image by sampling each pixel's CFA colour (for tests and synthetic data).
pub fn mosaic_from_rgb(img: &Rgb32f, cfa: &Cfa) -> Normalized {
    let data = (0..img.height).flat_map(|y| (0..img.width).map(move |x| (x, y))).map(|(x, y)| img.get(x, y)[cfa.color_at(x, y) as usize]).collect();
    Normalized { width: img.width, height: img.height, cpp: 1, data, cfa: Some(cfa.clone()) }
}

/// Peak signal-to-noise ratio (dB, peak 1.0) between two images over an interior region (`border` pixels excluded).
pub fn psnr(a: &Rgb32f, b: &Rgb32f, border: usize) -> f64 {
    let mut se = 0.0f64;
    let mut n = 0usize;
    for y in border..a.height.saturating_sub(border) {
        for x in border..a.width.saturating_sub(border) {
            let (p, q) = (a.get(x, y), b.get(x, y));
            for c in 0..3 {
                se += ((p[c] - q[c]) as f64).powi(2);
                n += 1;
            }
        }
    }
    if n == 0 || se == 0.0 {
        return f64::INFINITY;
    }
    10.0 * (1.0 / (se / n as f64)).log10()
}

#[cfg(test)]
mod tests_hostile;
#[cfg(test)]
mod tests_quality;

#[cfg(test)]
mod tests {
    use super::*;

    fn smooth_scene(w: usize, h: usize) -> Rgb32f {
        Rgb32f::from_fn(w, h, |x, y| {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            [0.2 + 0.6 * fx * fy, 0.3 + 0.4 * (fx * 3.0).sin().abs() * 0.5 + 0.2 * fy, 0.1 + 0.5 * (1.0 - fx) * (0.5 + 0.5 * (fy * 5.0).cos())]
        })
    }

    /// A photo-like scene: sharp luminance structure (disc, stripes, diagonal edge, fine texture) modulating a
    /// smoothly varying colour — edges are mostly luminance edges, as in natural images.
    fn edgy_scene(w: usize, h: usize) -> Rgb32f {
        Rgb32f::from_fn(w, h, |x, y| {
            let (fx, fy) = (x as f32, y as f32);
            let d = ((fx - w as f32 * 0.35).powi(2) + (fy - h as f32 * 0.4).powi(2)).sqrt();
            let lum = if d < w as f32 * 0.18 {
                0.85
            } else if x > w * 2 / 3 && (y / 3) % 2 == 0 {
                0.15
            } else if fx + fy * 0.5 > w as f32 * 1.1 {
                0.7
            } else {
                0.35 + 0.1 * ((fx * 0.7).sin() * (fy * 0.9).cos())
            };
            let tint = [0.9 + 0.1 * (fx / w as f32), 0.8, 0.55 + 0.3 * (fy / h as f32)];
            [lum * tint[0], lum * tint[1], lum * tint[2]]
        })
    }

    fn run(img: &Rgb32f, cfa: &Cfa, m: Method) -> Rgb32f {
        demosaic(&mosaic_from_rgb(img, cfa), m)
    }

    /// F38: the Bayer methods take mosaics from 4 × 4 up; a mosaic under 4 on either axis is bilinear whatever the method asked
    /// for. At, one under and one over the gate on each axis (and every combination): the answer of every method is the bilinear
    /// one exactly where an axis is under 4, and is the method's own (not the bilinear picture) where both are 4 or more.
    #[test]
    fn a_bayer_mosaic_under_four_pixels_on_either_axis_is_bilinear_whatever_the_method() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        let mut seed = 99u32;
        for w in 1usize..=6 {
            for h in 1usize..=6 {
                let data: Vec<f32> = (0..w * h)
                    .map(|_| {
                        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                        0.05 + 0.9 * (seed >> 8) as f32 / (1u32 << 24) as f32
                    })
                    .collect();
                let n = Normalized { width: w, height: h, cpp: 1, data, cfa: Some(cfa.clone()) };
                let bilinear = demosaic(&n, Method::Bilinear);
                for m in [Method::Ppg, Method::Ahd, Method::Detail, Method::Rcd] {
                    let out = demosaic(&n, m);
                    assert_eq!((out.width, out.height), (w, h), "{m:?} {w}x{h}");
                    assert!(out.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "{m:?} {w}x{h}");
                    let same = out.data.iter().zip(&bilinear.data).all(|(p, q)| p.map(f32::to_bits) == q.map(f32::to_bits));
                    assert_eq!(same, w < 4 || h < 4, "{m:?} {w}x{h}: the bilinear picture exactly when an axis is under 4");
                }
            }
        }
    }

    #[test]
    fn constant_colour_is_exact_for_all_methods_and_phases() {
        let img = Rgb32f::filled(17, 13, [0.3, 0.55, 0.8]);
        for pat in ["RGGB", "BGGR", "GRBG", "GBRG"] {
            let cfa = Cfa::bayer(pat).unwrap();
            for m in [Method::Bilinear, Method::Ppg, Method::Ahd, Method::AhdBlend, Method::Detail, Method::Rcd] {
                let out = run(&img, &cfa, m);
                for p in &out.data {
                    for c in 0..3 {
                        assert!((p[c] - img.data[0][c]).abs() < 1e-5, "{pat} {m:?} {p:?}");
                    }
                }
            }
        }
        let out = run(&Rgb32f::filled(19, 14, [0.3, 0.55, 0.8]), &Cfa::xtrans(), Method::Ahd);
        assert!(out.data.iter().all(|p| (p[0] - 0.3).abs() < 1e-5 && (p[1] - 0.55).abs() < 1e-5 && (p[2] - 0.8).abs() < 1e-5));
    }

    #[test]
    fn balance_reaches_x_trans_only_and_is_illuminant_invariant() {
        let img = edgy_scene(48, 36);
        // Bayer methods ignore it
        let bayer = mosaic_from_rgb(&img, &Cfa::bayer("RGGB").unwrap());
        for m in [Method::Bilinear, Method::Ppg, Method::Ahd, Method::Rcd] {
            let with = demosaic_with(&bayer, m, Options { balance: Some([1.9, 1.0, 1.6]) });
            assert_eq!(with.data, demosaic(&bayer, m).data, "{m:?}");
        }
        // a balanced scene seen under a coloured illuminant, demosaiced with that illuminant's gains and balanced
        // back, matches the neutral-illuminant result
        let cfa = Cfa::xtrans();
        let neutral = demosaic(&mosaic_from_rgb(&img, &cfa), Method::Ahd);
        let g = [1.15f32, 1.0, 2.8];
        let cam = Rgb32f { width: img.width, height: img.height, data: img.data.iter().map(|p| [p[0] / g[0], p[1], p[2] / g[2]]).collect() };
        let out = demosaic_with(&mosaic_from_rgb(&cam, &cfa), Method::Ahd, Options { balance: Some(g) });
        let back = Rgb32f { width: out.width, height: out.height, data: out.data.iter().map(|p| [p[0] * g[0], p[1], p[2] * g[2]]).collect() };
        assert!(psnr(&back, &neutral, 0) > 80.0);
        // invalid gains are ignored rather than poisoning the image
        let bad = Options { balance: Some([f32::NAN, 1.0, 0.0]) };
        assert!(demosaic_with(&mosaic_from_rgb(&img, &cfa), Method::Ahd, bad).data.iter().all(|p| p.iter().all(|v| v.is_finite())));
    }

    #[test]
    fn known_samples_are_preserved() {
        let img = edgy_scene(40, 32);
        let cfa = Cfa::bayer("GRBG").unwrap();
        for m in [Method::Bilinear, Method::Ppg, Method::Ahd, Method::AhdBlend, Method::Detail, Method::Rcd] {
            let out = run(&img, &cfa, m);
            for y in 0..32 {
                for x in 0..40 {
                    let c = cfa.color_at(x, y) as usize;
                    assert!((out.get(x, y)[c] - img.get(x, y)[c]).abs() < 1e-6, "{m:?}");
                }
            }
        }
    }

    /// Mean anisotropy of a demosaiced picture's fine luminance detail: per pixel, how much more its 3 × 3 high-pass
    /// correlates with its horizontal neighbours than with its vertical ones (or the reverse). Noise has none; the
    /// short horizontal and vertical strokes of a maze pattern have a lot.
    fn anisotropy(img: &Rgb32f) -> f64 {
        let (w, h) = (img.width, img.height);
        let lum: Vec<f32> = img.data.iter().map(|p| 0.25 * p[0] + 0.5 * p[1] + 0.25 * p[2]).collect();
        let mean3 = |x: usize, y: usize| (0..9).map(|k| lum[(y + k / 3 - 1) * w + x + k % 3 - 1]).sum::<f32>() / 9.0;
        let hp: Vec<f32> =
            (0..w * h).map(|i| if i % w == 0 || i % w == w - 1 || i < w || i >= w * (h - 1) { 0.0 } else { lum[i] - mean3(i % w, i / w) }).collect();
        let (mut sum, mut n) = (0f64, 0f64);
        for y in 2..h - 2 {
            for x in 2..w - 2 {
                let i = y * w + x;
                sum += f64::from((hp[i] * (hp[i - 1] + hp[i + 1] - hp[i - w] - hp[i + w])).abs());
                n += 1.0;
            }
        }
        sum / n
    }

    #[test]
    fn flat_noise_does_not_turn_into_a_maze() {
        // a flat grey patch with sensor-like noise: AHD picked horizontal or vertical candidates per pixel by a
        // homogeneity count that noise alone decides, so the picture became short horizontal and vertical strokes
        let (w, h) = (192, 160);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut noise = || {
            // sum of four uniforms ≈ Gaussian, σ ≈ 0.02
            (0..4)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    (seed >> 40) as f32 / (1u64 << 24) as f32 - 0.5
                })
                .sum::<f32>()
                * 0.035
        };
        let cfa = Cfa::bayer("RGGB").unwrap();
        let data = (0..w * h).map(|_| 0.2 + noise()).collect();
        let n = Normalized { width: w, height: h, cpp: 1, data, cfa: Some(cfa) };
        let bilinear = anisotropy(&demosaic(&n, Method::Bilinear));
        let (outright, ahd) = (anisotropy(&demosaic(&n, Method::Ahd)), anisotropy(&demosaic(&n, Method::AhdBlend)));
        eprintln!("anisotropy: ahd {outright:.3e}, blended {ahd:.3e}, bilinear {bilinear:.3e}");
        // the hard choice gave about 11 times bilinear's, the blend about 7.5 times
        assert!(ahd < 9.0 * bilinear, "ahd {ahd:.3e} bilinear {bilinear:.3e}");
        // processes V1-V9 keep the outright pick, maze and all (their renders don't change)
        assert!(outright > 9.0 * bilinear, "outright ahd {outright:.3e} bilinear {bilinear:.3e}");
    }

    #[test]
    fn tiny_and_degenerate_inputs() {
        let cfa = Cfa::bayer("RGGB").unwrap();
        for (w, h) in [(1, 1), (2, 2), (3, 5), (5, 3), (1, 7)] {
            let img = Rgb32f::filled(w, h, [0.5; 3]);
            for m in [Method::Bilinear, Method::Ppg, Method::Ahd, Method::AhdBlend, Method::Detail, Method::Rcd] {
                let out = run(&img, &cfa, m);
                assert_eq!((out.width, out.height), (w, h));
                assert!(out.data.iter().all(|p| p.iter().all(|v| v.is_finite())));
            }
        }
        let n = Normalized { width: 2, height: 1, cpp: 1, data: vec![0.2, 0.4], cfa: None };
        assert_eq!(demosaic(&n, Method::Ahd).data, vec![[0.2; 3], [0.4; 3]]);
        let n = Normalized { width: 1, height: 1, cpp: 3, data: vec![0.1, 0.2, 0.3], cfa: None };
        assert_eq!(demosaic(&n, Method::Ahd).data, vec![[0.1, 0.2, 0.3]]);
    }

    #[test]
    fn a_nan_sample_spreads_no_further_than_the_chosen_candidate_takes_it() {
        // vertical stripes: the vertical candidate wins outright beside them, and the horizontal one, which reads two
        // samples to each side, is the only one that sees a NaN two columns away
        let img = Rgb32f::from_fn(32, 24, |x, _| if (x / 2) % 2 == 0 { [0.2, 0.3, 0.25] } else { [0.7, 0.8, 0.6] });
        let cfa = Cfa::bayer("RGGB").unwrap();
        let mut n = mosaic_from_rgb(&img, &cfa);
        n.data[12 * 32 + 16] = f32::NAN;
        for method in [Method::Ahd, Method::AhdBlend] {
            let out = demosaic(&n, method);
            let bad = out.data.iter().filter(|p| p.iter().any(|v| !v.is_finite())).count();
            // the pixels that read the NaN sample themselves, as many as the outright pick gave; the blend made it 33
            assert!(bad <= 9, "{method:?}: {bad} pixels not finite");
        }
    }

    #[test]
    fn non_finite_samples_do_not_panic() {
        // regression: NaN samples (a float DNG) gave AHD and PPG NaN bounds for `f32::clamp`, which panics
        let cfa = Cfa::bayer("RGGB").unwrap();
        let mut patchy = mosaic_from_rgb(&edgy_scene(24, 20), &cfa);
        for (i, v) in patchy.data.iter_mut().enumerate() {
            let (x, y) = (i % 24, i / 24);
            if (8..12).contains(&x) && (6..10).contains(&y) {
                *v = f32::NAN;
            } else if i % 7 == 0 {
                *v = if i % 2 == 0 { f32::INFINITY } else { f32::NEG_INFINITY };
            }
        }
        let all_nan = Normalized { width: 9, height: 7, cpp: 1, data: vec![f32::NAN; 63], cfa: Some(cfa) };
        for n in [&patchy, &all_nan] {
            for m in [Method::Bilinear, Method::Ppg, Method::Ahd, Method::AhdBlend, Method::Detail, Method::Rcd] {
                let out = demosaic(n, m);
                assert_eq!((out.width, out.height), (n.width, n.height), "{m:?}");
            }
        }
        // without NaN bounds it is the `f32::clamp` it replaced, bit for bit (finite results stay identical)
        let vals = [f32::NEG_INFINITY, -3e38, -2.5, -0.0, 0.0, 1e-40, 0.5, 1.0, 3e38, f32::INFINITY];
        for v in vals {
            for a in vals {
                for b in vals {
                    assert_eq!(clamp_between(v, a, b).to_bits(), v.clamp(a.min(b), a.max(b)).to_bits(), "{v} {a} {b}");
                }
            }
        }
    }

    /// Mean chroma error (|(R−G) − (R−G)ₜ| + |(B−G) − (B−G)ₜ|) over the interior: false colour and zipper show here.
    fn false_colour(a: &Rgb32f, t: &Rgb32f) -> f64 {
        let mut s = 0.0f64;
        let mut n = 0usize;
        for y in 3..a.height - 3 {
            for x in 3..a.width - 3 {
                let (p, q) = (a.get(x, y), t.get(x, y));
                s += (((p[0] - p[1]) - (q[0] - q[1])).abs() + ((p[2] - p[1]) - (q[2] - q[1])).abs()) as f64;
                n += 1;
            }
        }
        s / n as f64
    }

    #[test]
    fn raw_details_beats_bilinear_on_edges_and_false_colour() {
        let img = edgy_scene(96, 80);
        for pat in ["RGGB", "GBRG"] {
            let cfa = Cfa::bayer(pat).unwrap();
            let bil = run(&img, &cfa, Method::Bilinear);
            let det = run(&img, &cfa, Method::Detail);
            let (pb, pd) = (psnr(&bil, &img, 3), psnr(&det, &img, 3));
            assert!(pd > pb + 3.0, "{pat}: detail {pd:.2} dB vs bilinear {pb:.2} dB");
            let (fb, fd) = (false_colour(&bil, &img), false_colour(&det, &img));
            assert!(fd < fb * 0.6, "{pat}: false colour {fd} vs bilinear {fb}");
            let pa = psnr(&run(&img, &cfa, Method::Ahd), &img, 3);
            assert!(pd > pa - 0.5, "{pat}: detail {pd:.2} dB vs AHD {pa:.2} dB");
            // the comparison above only says "no worse than AHD": both also keep what they measured (2026-12-07: detail
            // 39.2 to 39.5 dB, AHD 37.6 to 37.9 over the four orders, less 1.5 dB), so neither can slide with the other
            assert!(pd > 37.7 && pa > 36.1, "{pat}: detail {pd:.2} dB, AHD {pa:.2} dB");
        }
    }

    #[test]
    fn rcd_beats_bilinear_and_stays_near_ppg_on_edges() {
        let img = edgy_scene(96, 80);
        for pat in ["RGGB", "BGGR", "GRBG", "GBRG"] {
            let cfa = Cfa::bayer(pat).unwrap();
            let pb = psnr(&run(&img, &cfa, Method::Bilinear), &img, 3);
            let pp = psnr(&run(&img, &cfa, Method::Ppg), &img, 3);
            let rcd = run(&img, &cfa, Method::Rcd);
            let pr = psnr(&rcd, &img, 3);
            assert!(pr > pb + 8.0 && pr > pp - 2.0, "{pat}: rcd {pr:.2} dB, bilinear {pb:.2}, ppg {pp:.2}");
            // measured 2026-12-07: RCD 37.2 to 37.6 dB, PPG 38.0 to 38.1 (less 1.5 dB): the line above is relative to PPG
            assert!(pr > 35.6 && pp > 36.5, "{pat}: rcd {pr:.2} dB, ppg {pp:.2}");
            assert!(false_colour(&rcd, &img) < false_colour(&run(&img, &cfa, Method::Bilinear), &img) * 0.6, "{pat}");
        }
    }

    #[test]
    fn rcd_hostile_sizes_and_values() {
        let cfa = Cfa::bayer("BGGR").unwrap();
        // every small size, odd and even, including those below the 4 × 4 guard and thin strips past it
        for w in 1..12 {
            for h in [1usize, 2, 3, 4, 5, 7, 9] {
                let out = run(&edgy_scene(w, h), &cfa, Method::Rcd);
                assert_eq!((out.width, out.height), (w, h));
                assert!(out.data.iter().all(|p| p.iter().all(|v| v.is_finite())), "{w}x{h}");
            }
        }
        // zeros, negatives and huge values: the ratio and gradient divisions must not blow up
        for fill in [0.0f32, -1.0, 1e30, -1e30] {
            let n = Normalized { width: 16, height: 12, cpp: 1, data: vec![fill; 192], cfa: Some(cfa.clone()) };
            let out = demosaic(&n, Method::Rcd);
            assert_eq!(out.data.len(), 192);
            if fill.abs() < 2.0 {
                // RCD reads negative samples as 0 (the lower end of RawTherapee's `LIM01`, see `rcd.rs`)
                let want = fill.max(0.0);
                assert!(out.data.iter().all(|p| p.iter().all(|v| (v - want).abs() < 1e-4)), "{fill}");
            }
        }
        let alt = Normalized { width: 16, height: 12, cpp: 1, data: (0..192).map(|i| if i % 3 == 0 { -0.5 } else { 2.0 }).collect(), cfa: Some(cfa) };
        assert!(demosaic(&alt, Method::Rcd).data.iter().all(|p| p.iter().all(|v| v.is_finite())));
    }

    #[test]
    fn reflect_indices() {
        assert_eq!(reflect(-1, 5), 1);
        assert_eq!(reflect(-2, 5), 2);
        assert_eq!(reflect(5, 5), 3);
        assert_eq!(reflect(6, 5), 2);
        assert_eq!(reflect(3, 1), 0);
        assert_eq!(reflect(-7, 2), 1);
        // against stepping a mirror one pixel at a time (0, 1, .., n-1, n-2, .., 1, 0, ..): inside, at both edges,
        // a whole period out and far out, for every small size including the 0 and 1 that have no mirror
        for n in 0..9usize {
            for i in -40isize..40 {
                let want = if n <= 1 {
                    0
                } else {
                    let period = 2 * (n - 1);
                    let k = i.rem_euclid(period as isize) as usize;
                    if k < n { k } else { period - k }
                };
                assert_eq!(reflect(i, n), want, "reflect({i}, {n})");
            }
        }
        for n in [3usize, 1 << 40] {
            for i in [isize::MIN, isize::MAX, isize::MIN + 1, -1, n as isize - 1, n as isize] {
                assert!(reflect(i, n) < n, "reflect({i}, {n})");
            }
        }
    }

    /// The single-pass re-mosaic must give exactly what demosaicing and then keeping each site's RGGB
    /// colour gives: every phase of the pattern, the borders, and samples with no structure to hide behind.
    #[test]
    fn remosaic_matches_the_demosaic_sampled_as_rggb() {
        let mut seed = 2024u32;
        for (dx, dy) in [(0, 0), (1, 2), (5, 3)] {
            let cfa = Cfa::xtrans().shifted(dx, dy);
            let (w, h) = (37, 29);
            let data: Vec<f32> = (0..w * h)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 8) as f32 / (1u32 << 24) as f32
                })
                .collect();
            let n = Normalized { width: w, height: h, cpp: 1, data, cfa: Some(cfa) };
            let want = mosaic_from_rgb(&demosaic(&n, Method::Ppg), &Cfa::bayer("RGGB").unwrap());
            let got = remosaic_rggb(&n).unwrap();
            assert_eq!((got.width, got.height, got.cpp), (w, h, 1));
            assert!(got.data.iter().zip(&want.data).all(|(a, b)| a.to_bits() == b.to_bits()), "phase ({dx}, {dy})");
        }
    }

    #[test]
    fn remosaic_keeps_a_constant_colour_exactly() {
        let colour = [0.3f32, 0.55, 0.8];
        let n = mosaic_from_rgb(&Rgb32f::filled(19, 14, colour), &Cfa::xtrans());
        let r = remosaic_rggb(&n).unwrap();
        let cfa = r.cfa.clone().unwrap();
        assert_eq!(cfa.name(), "RGGB");
        for y in 0..r.height {
            for x in 0..r.width {
                let want = colour[cfa.color_at(x, y) as usize];
                assert!((r.data[y * r.width + x] - want).abs() < 1e-5, "({x}, {y})");
            }
        }
    }

    /// The sites where X-Trans already carries the colour RGGB wants keep their own sample, untouched.
    #[test]
    fn remosaic_keeps_the_samples_the_two_patterns_share() {
        let img = edgy_scene(40, 32);
        let xt = Cfa::xtrans();
        let n = mosaic_from_rgb(&img, &xt);
        let r = remosaic_rggb(&n).unwrap();
        let rggb = r.cfa.clone().unwrap();
        let mut shared = 0;
        for y in 0..32 {
            for x in 0..40 {
                let c = rggb.color_at(x, y);
                if xt.color_at(x, y) != c {
                    continue;
                }
                shared += 1;
                assert_eq!(r.data[y * 40 + x].to_bits(), img.get(x, y)[c as usize].to_bits(), "({x}, {y})");
            }
        }
        // about two sites in five: 20/36 greens against RGGB's half, 8/36 reds and blues against its quarters
        assert!(shared > 40 * 32 / 4, "only {shared} shared sites");
    }

    /// Reading the re-mosaic back as Bayer costs a little against demosaicing the X-Trans mosaic directly,
    /// but must stay close: it is the picture the denoiser's Bayer contract starts from.
    #[test]
    fn remosaic_round_trip_stays_close_to_the_direct_demosaic() {
        // the floors are what it measured on 2026-12-07 (through RGGB 57.3 and 32.8 dB), less 1.5 dB
        for (img, floor) in [(smooth_scene(96, 80), 55.8), (edgy_scene(96, 80), 31.3)] {
            let n = mosaic_from_rgb(&img, &Cfa::xtrans());
            let direct = psnr(&img, &demosaic(&n, Method::Ppg), 6); // the interpolator the re-mosaic uses
            let through = psnr(&img, &demosaic(&remosaic_rggb(&n).unwrap(), Method::Ahd), 6);
            eprintln!("direct {direct:.1} dB, through RGGB {through:.1} dB");
            assert!(through > floor, "through RGGB {through:.1} dB under {floor}");
            assert!(through > direct - 2.0, "through RGGB {through:.1} dB against direct {direct:.1} dB");
        }
    }

    #[test]
    fn remosaic_refuses_what_it_cannot_rebuild() {
        let img = smooth_scene(12, 10);
        let xtrans = || mosaic_from_rgb(&img, &Cfa::xtrans());
        // already Bayer: the caller reads that mosaic as it is
        assert!(remosaic_rggb(&mosaic_from_rgb(&img, &Cfa::bayer("GRBG").unwrap())).is_none());
        // already demosaiced
        let mut three = xtrans();
        three.cpp = 3;
        assert!(remosaic_rggb(&three).is_none());
        // no colour filter array at all (a monochrome sensor)
        let mut mono = xtrans();
        mono.cfa = None;
        assert!(remosaic_rggb(&mono).is_none());
        // a fourth colour (RGBE), a pattern missing blue, and patterns whose size does not match their colours
        // (a zero side would divide by zero when looking a colour up, a short pattern would read past its end)
        for (width, height, pattern) in
            [(2, 2, vec![0, 1, 1, 3]), (2, 2, vec![0, 1, 1, 1]), (0, 2, vec![0, 1, 2]), (2, 2, vec![0, 1, 2]), (6, 6, vec![])]
        {
            let mut odd = xtrans();
            odd.cfa = Some(Cfa { width, height, pattern });
            assert!(remosaic_rggb(&odd).is_none(), "{width}×{height}");
        }
        // samples that do not match the size
        let mut short = xtrans();
        short.data.pop();
        assert!(remosaic_rggb(&short).is_none());
        let mut empty = xtrans();
        (empty.width, empty.height, empty.data) = (0, 0, Vec::new());
        assert!(remosaic_rggb(&empty).is_none());
    }

    /// The re-mosaic on a real non-Bayer file, which no synthetic pattern stands in for (the active-area crop
    /// moves the pattern's phase, and sensor noise is what the denoiser is given the result for):
    /// `LC_XTRANS_RAW=<file> cargo test --release -p lcc-raw --lib -- --ignored --nocapture remosaic_a_real_file`
    #[test]
    #[ignore = "needs LC_XTRANS_RAW pointing at a real non-Bayer raw file"]
    fn remosaic_a_real_file() {
        let Some(path) = std::env::var_os("LC_XTRANS_RAW") else {
            lcc_testkit::skip!(Input, "set LC_XTRANS_RAW=<path to a non-Bayer raw file>");
            return;
        };
        let raw = crate::decode(&std::fs::read(&path).unwrap()).unwrap();
        let n = raw.normalized().unwrap();
        let cfa = n.cfa.clone().unwrap();
        assert!(!cfa.is_bayer(), "not a non-Bayer file");
        let t = std::time::Instant::now();
        let r = remosaic_rggb(&n).unwrap();
        let ms = t.elapsed().as_secs_f64() * 1e3;
        assert_eq!((r.width, r.height), (n.width, n.height));
        assert!(r.data.iter().all(|v| v.is_finite()));
        let rggb = r.cfa.clone().unwrap();
        let (mut shared, mut kept) = (0usize, 0usize);
        for y in 0..n.height {
            for x in 0..n.width {
                if cfa.color_at(x, y) == rggb.color_at(x, y) {
                    shared += 1;
                    kept += usize::from(r.data[y * n.width + x].to_bits() == n.data[y * n.width + x].to_bits());
                }
            }
        }
        let t = std::time::Instant::now();
        let direct = demosaic(&n, Method::Ahd);
        let direct_ms = t.elapsed().as_secs_f64() * 1e3;
        println!(
            "{}×{}: re-mosaic {ms:.0} ms (a full demosaic {direct_ms:.0} ms), {shared} shared sites ({:.1} %), {kept} of them \
             untouched, PSNR through RGGB against the direct demosaic {:.1} dB",
            n.width,
            n.height,
            100.0 * shared as f64 / (n.width * n.height) as f64,
            psnr(&direct, &demosaic(&r, Method::Ahd), 8)
        );
        assert_eq!(kept, shared, "a shared site lost its own sample");
    }

    #[test]
    #[ignore]
    fn throughput() {
        let (w, h) = (6000, 4000);
        let img = smooth_scene(w, h);
        let cfa = Cfa::bayer("RGGB").unwrap();
        let n = mosaic_from_rgb(&img, &cfa);
        for m in [Method::Bilinear, Method::Ppg, Method::Ahd] {
            let t = std::time::Instant::now();
            let _ = demosaic(&n, m);
            let s = t.elapsed().as_secs_f64();
            println!("{m:?}: {:.1} MP/s ({:.0} ms for 24 MP)", (w * h) as f64 / 1e6 / s, s * 1e3);
        }
        let n = mosaic_from_rgb(&img, &Cfa::xtrans());
        let t = std::time::Instant::now();
        let _ = demosaic(&n, Method::Ahd);
        println!("X-Trans directional: {:.1} MP/s", (w * h) as f64 / 1e6 / t.elapsed().as_secs_f64());
    }
}
