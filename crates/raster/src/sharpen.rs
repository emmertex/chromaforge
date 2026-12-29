//! Output sharpening: the one unsharp mask every export (the develop export, the book) applies to
//! a finished, resized picture.
//!
//! An unsharp mask on luma only (no colour fringes: each channel moves by the luma's change), a Gaussian of
//! `sigma` output pixels, with its overshoot past the local range limited ([`SHARPEN_OVERSHOOT`], no
//! halos). This is the single source of truth for the media presets ([`SharpenMedium`]) and the strength
//! factors ([`SharpenStrength`]); callers choose the radius in pixels (a preview shrinks it, a book scales it
//! by its resolution) and pass the final `sigma_px` and `k`.
//!
//! - [`unsharp_luma`]: the whole-image kernel on `f32` triples (any scale: 8-bit, 16-bit or display-encoded float).
//! - [`sharpen_rgba8_in_place`]: the 8-bit entry point for a big page. It works in horizontal bands with a margin
//!   of the kernel's reach above and below, so its working set is constant in the image's height, and its result
//!   is bit-identical to running [`unsharp_luma`] over the whole image.

use crate::{Rgba8, par_rows};

/// How far a sharpened pixel may pass the darkest and lightest of its 3×3 neighbours, as a share
/// of their difference: enough for crisp edges, too little for the light and dark rims (halos)
/// a plain unsharp mask draws along strong edges.
pub const SHARPEN_OVERSHOOT: f32 = 0.1;

/// The smallest mask radius the kernel takes: a kernel of one tap sharpens nothing, and a zero radius would divide by it.
pub const MIN_SHARPEN_SIGMA: f32 = 0.05;

/// The largest mask radius the kernel takes (about 193 taps): a hostile radius cannot ask for an unbounded kernel.
pub const MAX_SHARPEN_SIGMA: f32 = 32.0;

/// Rec. 709 / sRGB luminance weights of linear-light-shaped RGB, as the sRGB output space uses them
/// (`OutputSpace::Srgb.luma()` in the pipeline; the engine pins the two equal).
pub const SRGB_LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// Pixels in one band of [`sharpen_rgba8_in_place`] (without its margins): about half a megapixel, a working set of
/// about 25 MB for any page; a taller band wastes less on its margins, a shorter one holds less.
pub const SHARPEN_BAND_PIXELS: usize = 1 << 19;

/// What the picture is for: print media blur more than a screen and get a wider, stronger mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharpenMedium {
    Screen,
    Glossy,
    Matte,
}

impl SharpenMedium {
    /// `(sigma, base amount)` of the medium: the radius in output pixels and the amount at Standard strength.
    pub const fn params(self) -> (f32, f32) {
        match self {
            Self::Screen => (0.7, 0.65),
            Self::Glossy => (0.8, 0.85),
            Self::Matte => (1.0, 1.05),
        }
    }
}

/// How much of the medium's amount is applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharpenStrength {
    Low,
    Standard,
    High,
}

impl SharpenStrength {
    /// The factor on the medium's base amount.
    pub const fn factor(self) -> f32 {
        match self {
            Self::Low => 0.5,
            Self::Standard => 1.0,
            Self::High => 1.6,
        }
    }
}

/// The kernel's half-width in pixels for a mask of `sigma` (already within [`MIN_SHARPEN_SIGMA`]..[`MAX_SHARPEN_SIGMA`]).
fn reach(sigma: f32) -> isize {
    (3.0 * sigma).ceil() as isize
}

/// The mask radius and amount the kernel runs with, or `None` for a NaN or infinite one (nothing sensible to do).
fn sanitize(sigma_px: f32, k: f32) -> Option<(f32, f32)> {
    (sigma_px.is_finite() && k.is_finite()).then(|| (sigma_px.clamp(MIN_SHARPEN_SIGMA, MAX_SHARPEN_SIGMA), k))
}

/// The sharpened values of `src` (`w × h`), or `None` when nothing is to be done: a picture under 3 pixels either
/// way, a `src` that is not `w × h`, or a NaN or infinite `sigma_px` or `k`. An unsharp mask of `k` times the
/// difference from a Gaussian of `sigma_px` pixels, on luma only, with its overshoot past the local range limited
/// ([`SHARPEN_OVERSHOOT`]). The values may be on any scale; `weights` are the luminance weights of their RGB
/// primaries. `sigma_px` is held to [`MIN_SHARPEN_SIGMA`]..=[`MAX_SHARPEN_SIGMA`].
pub fn unsharp_luma(w: usize, h: usize, src: &[[f32; 3]], weights: [f32; 3], sigma_px: f32, k: f32) -> Option<Vec<[f32; 3]>> {
    if w < 3 || h < 3 || Some(src.len()) != w.checked_mul(h) {
        return None;
    }
    let (sigma, k) = sanitize(sigma_px, k)?;
    let mut scratch = Scratch::default();
    unsharp_into(w, h, src, weights, sigma, k, &mut scratch);
    Some(scratch.out)
}

/// The planes [`unsharp_into`] works in, kept between calls so a banded run allocates them once (a fresh set of
/// megabyte vectors per band is what an allocator keeps resident after freeing them).
#[derive(Default)]
struct Scratch {
    luma: Vec<f32>,
    /// A pass's result on its way to the next.
    pass: Vec<f32>,
    blur: Vec<f32>,
    lo: Vec<f32>,
    hi: Vec<f32>,
    /// The sharpened values.
    out: Vec<[f32; 3]>,
}

impl Scratch {
    /// Room for `n` pixels in every plane, exactly (a `Vec` that grows by itself doubles, which is the slack a bound
    /// on the working set cannot have).
    fn reserve_exact(&mut self, n: usize) {
        for plane in [&mut self.luma, &mut self.pass, &mut self.blur, &mut self.lo, &mut self.hi] {
            plane.reserve_exact(n);
        }
        self.out.reserve_exact(n);
    }
}

/// [`unsharp_luma`] without its size floor and checks, into `s.out`: `src` is `w × h` with `w, h ≥ 1` and `sigma` within
/// bounds. A band of a bigger picture (its margins make its output rows right) can be under 3 rows.
fn unsharp_into(w: usize, h: usize, src: &[[f32; 3]], weights: [f32; 3], sigma: f32, k: f32, s: &mut Scratch) {
    s.luma.clear();
    s.luma.extend(src.iter().map(|p| weights[0] * p[0] + weights[1] * p[1] + weights[2] * p[2]));
    let r = reach(sigma);
    let taps: Vec<f32> = (-r..=r).map(|d| (-((d * d) as f32) / (2.0 * sigma * sigma)).exp()).collect();
    let norm: f32 = taps.iter().sum();
    let taps: Vec<f32> = taps.iter().map(|t| t / norm).collect();
    let gauss = |acc: f32, d: isize, v: f32| acc + v * taps[(d + r) as usize];
    separable(&s.luma, &mut s.pass, w, h, r, true, 0.0, gauss);
    separable(&s.pass, &mut s.blur, w, h, r, false, 0.0, gauss);
    let lo = |acc: f32, _: isize, v: f32| acc.min(v);
    let hi = |acc: f32, _: isize, v: f32| acc.max(v);
    separable(&s.luma, &mut s.pass, w, h, 1, true, f32::INFINITY, lo);
    separable(&s.pass, &mut s.lo, w, h, 1, false, f32::INFINITY, lo);
    separable(&s.luma, &mut s.pass, w, h, 1, true, f32::NEG_INFINITY, hi);
    separable(&s.pass, &mut s.hi, w, h, 1, false, f32::NEG_INFINITY, hi);
    s.out.clear();
    s.out.extend(src.iter().enumerate().map(|(i, p)| {
        let (y, margin) = (s.luma[i], (s.hi[i] - s.lo[i]) * SHARPEN_OVERSHOOT);
        // max/min rather than clamp: never panics, even on bounds a non-finite input left inverted or NaN.
        let sharp = (y + (y - s.blur[i]) * k).max(s.lo[i] - margin).min(s.hi[i] + margin);
        p.map(|v| v + sharp - y)
    }));
}

/// One pass of a separable filter over a `w × h` plane into `out` (resized to fit): each value folds
/// (`f(acc, offset, value)`, from `init`) its neighbours up to `reach` away along a row (`horizontal`) or a column,
/// edges repeated.
#[allow(clippy::too_many_arguments)]
fn separable(
    inp: &[f32],
    out: &mut Vec<f32>,
    w: usize,
    h: usize,
    reach: isize,
    horizontal: bool,
    init: f32,
    f: impl Fn(f32, isize, f32) -> f32 + Sync,
) {
    out.clear();
    out.resize(inp.len(), 0.0);
    par_rows(out, w, |y, row| {
        for (x, o) in row.iter_mut().enumerate() {
            *o = (-reach..=reach).fold(init, |acc, d| {
                let i = if horizontal {
                    y * w + (x as isize + d).clamp(0, w as isize - 1) as usize
                } else {
                    (y as isize + d).clamp(0, h as isize - 1) as usize * w + x
                };
                f(acc, d, inp[i])
            });
        }
    });
}

/// The most bytes [`sharpen_rgba8_in_place`] holds at once beyond the image, for a `width × height` picture and a
/// mask of `sigma_px`: the f32 working planes of one band with its margins (a picture shorter than that, its own
/// size). Constant in the picture's height past one band. For a host budgeting memory; a deliberate over-estimate
/// ([`SHARPEN_BYTES_PER_PIXEL`] a pixel, where the planes hold 44).
pub fn sharpen_working_bytes(width: usize, height: usize, sigma_px: f32) -> usize {
    let sigma = if sigma_px.is_finite() { sigma_px.clamp(MIN_SHARPEN_SIGMA, MAX_SHARPEN_SIGMA) } else { MAX_SHARPEN_SIGMA };
    let margin = (reach(sigma) as usize).max(1);
    let width = width.max(1);
    let rows = (SHARPEN_BAND_PIXELS / width).max(1).saturating_add(2 * margin).min(height);
    rows.saturating_mul(width).saturating_mul(SHARPEN_BYTES_PER_PIXEL)
}

/// What [`sharpen_working_bytes`] counts a pixel of a band as. The planes, allocated once for the tallest band and
/// reused, hold a pixel's source triple (12), luma (4), a pass's result (4), blur (4), 3×3 minimum (4) and maximum (4)
/// and the output triple (12): 44 (measured: 24 MB live and resident for a band of 0.54 MP, on pages from 2 to 36 MP);
/// the 8-bit rows kept above the next band are under 1. Rounded up.
pub const SHARPEN_BYTES_PER_PIXEL: usize = 48;

/// Sharpens `img` in place with [`unsharp_luma`]'s mask, alpha kept; the same result as running that over the
/// whole image (bit for bit), but in horizontal bands of about [`SHARPEN_BAND_PIXELS`] pixels with a margin of the
/// kernel's reach above and below each, so the working set is [`sharpen_working_bytes`] however tall the image is.
/// An image under 3 pixels either way, one whose data is not `width × height`, and a NaN or infinite `sigma_px` or
/// `k` are left alone.
pub fn sharpen_rgba8_in_place(img: &mut Rgba8, weights: [f32; 3], sigma_px: f32, k: f32) {
    let band = SHARPEN_BAND_PIXELS / img.width.max(1);
    sharpen_banded(img, weights, sigma_px, k, band);
}

/// [`sharpen_rgba8_in_place`] with the band's height (rows, at least 1) given: the tests run it at small heights.
fn sharpen_banded(img: &mut Rgba8, weights: [f32; 3], sigma_px: f32, k: f32, band_rows: usize) {
    let (w, h) = (img.width, img.height);
    if w < 3 || h < 3 || Some(img.data.len()) != w.checked_mul(h) {
        return;
    }
    let Some((sigma, k)) = sanitize(sigma_px, k) else { return };
    let m = (reach(sigma) as usize).max(1);
    let band = band_rows.max(1);
    // The unmodified rows just above the band: the band before has overwritten them in `img`. Holds the last
    // `min(m, y0)` source rows before row `y0`, over as many bands as that takes (a band can be under `m` rows).
    let mut above: Vec<[u8; 4]> = Vec::new();
    let mut src: Vec<[f32; 3]> = Vec::new();
    let mut scratch = Scratch::default();
    // every band's planes, sized for the tallest band once: the working set is these and nothing else
    let most = band.saturating_add(2 * m).min(h).saturating_mul(w);
    scratch.reserve_exact(most);
    src.reserve_exact(most);
    let mut y0 = 0;
    while y0 < h {
        let y1 = y0.saturating_add(band).min(h);
        let (t0, b1) = (y0.saturating_sub(m), y1.saturating_add(m).min(h));
        let (Some(top), Some(body)) = (above.len().checked_sub((y0 - t0) * w).and_then(|s| above.get(s..)), img.data.get(y0 * w..b1 * w)) else {
            return; // unreachable: `above` always holds the `y0 - t0` rows
        };
        src.clear();
        src.extend(top.iter().chain(body).map(|p| [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])]));
        unsharp_into(w, b1 - t0, &src, weights, sigma, k, &mut scratch);
        let first = (y0 - t0) * w;
        let Some(out) = scratch.out.get(first..first + (y1 - y0) * w) else { return };
        // keep the band's last `m` source rows for the next band before they are overwritten
        let keep_from = y1.saturating_sub(m).max(y0);
        if let Some(rows) = img.data.get(keep_from * w..y1 * w) {
            above.extend_from_slice(rows);
        }
        let extra = above.len().saturating_sub(m * w);
        above.drain(..extra);
        if let Some(dst) = img.data.get_mut(y0 * w..y1 * w) {
            for (p, v) in dst.iter_mut().zip(out) {
                for c in 0..3 {
                    p[c] = v[c].round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        y0 = y1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    /// The whole-image result on an 8-bit image, as the develop export computes it.
    fn whole(img: &Rgba8, sigma: f32, k: f32) -> Rgba8 {
        let src: Vec<[f32; 3]> = img.data.iter().map(|p| [f32::from(p[0]), f32::from(p[1]), f32::from(p[2])]).collect();
        let mut out = img.clone();
        if let Some(v) = unsharp_luma(img.width, img.height, &src, SRGB_LUMA, sigma, k) {
            for (p, v) in out.data.iter_mut().zip(v) {
                for c in 0..3 {
                    p[c] = v[c].round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        out
    }

    /// A deterministic busy picture (edges, noise, an alpha ramp) so every row differs from its neighbours.
    fn busy(w: usize, h: usize, seed: usize) -> Rgba8 {
        Rgba8::from_fn(w, h, |x, y| {
            let v = ((x * 37 + y * 91 + x * y * 13 + seed * 7919) % 256) as u8;
            let edge = if (x / 3 + y / 2 + seed).is_multiple_of(2) { 20 } else { 230 };
            [v, edge, v.wrapping_mul(3), (y % 251) as u8]
        })
    }

    #[test]
    fn banded_equals_whole_at_every_boundary_height() {
        // sigma 0.7 (reach 3), 1.6 (reach 5), 3.2 (reach 10): margins from a few rows to more than the image
        for sigma in [0.05f32, 0.7, 1.6, 3.2] {
            let m = (reach(sigma) as usize).max(1);
            for band in [1usize, 2, 3, 4, 7, 16] {
                // heights straddling the band, the margin and exact multiples of the band
                let mut heights = vec![3usize, 4, 5, 2 * m, 2 * m + 1, 2 * m + 2, 3 * m + 1];
                heights.extend([band - 1, band, band + 1, 2 * band - 1, 2 * band, 2 * band + 1, 3 * band].into_iter().filter(|&h| h >= 3));
                for h in heights {
                    for w in [3usize, 8] {
                        let src = busy(w, h, band + h);
                        let want = whole(&src, sigma, 1.4);
                        let mut got = src.clone();
                        sharpen_banded(&mut got, SRGB_LUMA, sigma, 1.4, band);
                        assert_eq!(got, want, "sigma {sigma} band {band} {w}x{h}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_public_entry_equals_whole_and_changes_something() {
        let src = busy(40, 30, 1);
        let mut got = src.clone();
        sharpen_rgba8_in_place(&mut got, SRGB_LUMA, 0.8, 0.85);
        assert_eq!(got, whole(&src, 0.8, 0.85));
        assert_ne!(got, src, "the test image is sharpened");
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]
        #[test]
        fn banded_equals_whole_on_random_images(
            w in 3usize..14,
            h in 3usize..40,
            band in 1usize..12,
            sigma in 0.05f32..4.0,
            k in -2.0f32..3.0,
            bytes in proptest::collection::vec(any::<[u8; 4]>(), 14 * 40),
        ) {
            let mut src = Rgba8::new(w, h);
            src.data.copy_from_slice(&bytes[..w * h]);
            let want = whole(&src, sigma, k);
            let mut got = src;
            sharpen_banded(&mut got, SRGB_LUMA, sigma, k, band);
            prop_assert_eq!(got, want);
        }
    }

    #[test]
    fn alpha_is_kept_by_the_banded_path() {
        let src = Rgba8::from_fn(12, 20, |x, y| [(x * 20) as u8, (y * 12) as u8, 90, (x + y) as u8]);
        let mut got = src.clone();
        sharpen_banded(&mut got, SRGB_LUMA, 1.0, 1.0, 4);
        assert!(got.data.iter().zip(&src.data).all(|(a, b)| a[3] == b[3]), "alpha untouched");
    }

    #[test]
    fn hostile_inputs_leave_the_image_alone() {
        let ok = busy(5, 5, 0);
        // under 3 pixels either way
        for (w, h) in [(0, 0), (1, 1), (2, 9), (9, 2), (0, 7), (7, 0), (1, 100)] {
            let mut img = Rgba8 { width: w, height: h, data: vec![[7, 8, 9, 255]; w * h] };
            sharpen_rgba8_in_place(&mut img, SRGB_LUMA, 0.8, 1.0);
            assert_eq!(img.data, vec![[7, 8, 9, 255]; w * h], "{w}x{h}");
            let src = vec![[1.0f32, 2.0, 3.0]; w * h];
            assert!(unsharp_luma(w, h, &src, SRGB_LUMA, 0.8, 1.0).is_none(), "{w}x{h}");
        }
        // data not width × height
        let mut bad = Rgba8 { width: 4, height: 4, data: vec![[9, 9, 9, 255]; 5] };
        sharpen_rgba8_in_place(&mut bad, SRGB_LUMA, 0.8, 1.0);
        assert_eq!(bad.data, vec![[9, 9, 9, 255]; 5]);
        assert!(unsharp_luma(4, 4, &[[0.0; 3]; 5], SRGB_LUMA, 0.8, 1.0).is_none());
        // a width × height that overflows
        assert!(unsharp_luma(usize::MAX, 3, &[], SRGB_LUMA, 0.8, 1.0).is_none());
        // NaN and infinite parameters
        for (s, k) in [(f32::NAN, 1.0), (0.8, f32::NAN), (f32::INFINITY, 1.0), (0.8, f32::NEG_INFINITY)] {
            let mut img = ok.clone();
            sharpen_rgba8_in_place(&mut img, SRGB_LUMA, s, k);
            assert_eq!(img, ok, "sigma {s} k {k}");
            assert!(unsharp_luma(5, 5, &vec![[1.0; 3]; 25], SRGB_LUMA, s, k).is_none());
        }
    }

    #[test]
    fn the_radius_is_held_to_its_bounds() {
        let src = busy(9, 9, 3);
        for (given, held) in
            [(0.0f32, MIN_SHARPEN_SIGMA), (-3.0, MIN_SHARPEN_SIGMA), (1e9, MAX_SHARPEN_SIGMA), (MAX_SHARPEN_SIGMA, MAX_SHARPEN_SIGMA)]
        {
            let (mut a, mut b) = (src.clone(), src.clone());
            sharpen_rgba8_in_place(&mut a, SRGB_LUMA, given, 1.0);
            sharpen_rgba8_in_place(&mut b, SRGB_LUMA, held, 1.0);
            assert_eq!(a, b, "{given}");
        }
        // the bound itself: a margin of 3 sigma rows, with a 1-row band, still equals the whole
        let mut a = src.clone();
        sharpen_banded(&mut a, SRGB_LUMA, MAX_SHARPEN_SIGMA, 1.0, 1);
        assert_eq!(a, whole(&src, MAX_SHARPEN_SIGMA, 1.0));
    }

    #[test]
    fn the_working_set_does_not_grow_with_the_height() {
        // past one band the bytes depend on the width and the radius only
        let tall = sharpen_working_bytes(5000, 1_000_000, 1.6);
        assert_eq!(tall, sharpen_working_bytes(5000, 50_000, 1.6));
        // a band of SHARPEN_BAND_PIXELS plus 2 × 5 margin rows of 5000: well under 100 MB, and over the band alone
        assert!(tall < 100_000_000 && tall > SHARPEN_BAND_PIXELS * 40, "{tall}");
        // a short picture holds no more than its own pixels' worth
        assert_eq!(sharpen_working_bytes(100, 7, 1.6), 100 * 7 * SHARPEN_BYTES_PER_PIXEL);
        // a hostile width, height or radius is bounded, not overflowing
        assert!(sharpen_working_bytes(usize::MAX, usize::MAX, f32::NAN) > 0);
        assert_eq!(sharpen_working_bytes(0, 0, 0.0), 0);
    }

    #[test]
    fn the_presets_are_the_documented_ones() {
        assert_eq!(SharpenMedium::Screen.params(), (0.7, 0.65));
        assert_eq!(SharpenMedium::Glossy.params(), (0.8, 0.85));
        assert_eq!(SharpenMedium::Matte.params(), (1.0, 1.05));
        assert_eq!([SharpenStrength::Low, SharpenStrength::Standard, SharpenStrength::High].map(SharpenStrength::factor), [0.5, 1.0, 1.6]);
    }

    #[test]
    fn a_pure_chroma_edge_is_not_sharpened_and_a_luma_edge_does_not_halo() {
        // equal luma (all channels set so 0.2126 r + 0.7152 g + 0.0722 b is the same), different hue
        let (a, b) = ([200u8, 100, 100, 255], [100u8, 130, 100, 255]);
        let luma = |p: [u8; 4]| SRGB_LUMA[0] * f32::from(p[0]) + SRGB_LUMA[1] * f32::from(p[1]) + SRGB_LUMA[2] * f32::from(p[2]);
        assert!((luma(a) - luma(b)).abs() < 0.5, "{} {}", luma(a), luma(b));
        let src = Rgba8::from_fn(12, 6, |x, _| if x < 6 { a } else { b });
        let mut got = src.clone();
        sharpen_rgba8_in_place(&mut got, SRGB_LUMA, 1.0, 1.6);
        assert!(got.data.iter().zip(&src.data).all(|(p, q)| (0..3).all(|c| p[c].abs_diff(q[c]) <= 1)), "a chroma-only edge is left alone");
        // a hard edge's overshoot stops at the local range plus the overshoot share (no halo), and does reach it
        let (w, h) = (12, 6);
        let src: Vec<[f32; 3]> = (0..w * h).map(|i| if i % w < 6 { [0.0; 3] } else { [1.0; 3] }).collect();
        let out = unsharp_luma(w, h, &src, SRGB_LUMA, 1.0, 1.6).unwrap_or_default();
        let (lo, hi) = out.iter().flatten().fold((f32::MAX, f32::MIN), |(l, u), &v| (l.min(v), u.max(v)));
        assert!((lo + SHARPEN_OVERSHOOT).abs() < 1e-4 && (hi - 1.0 - SHARPEN_OVERSHOOT).abs() < 1e-4, "{lo} {hi}");
        assert!(out.iter().all(|p| p[0] == p[1] && p[1] == p[2]), "grey stays grey");
    }
}
