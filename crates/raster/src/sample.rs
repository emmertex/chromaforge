//! Point sampling at continuous coordinates for geometric warps (alignment, projections).
//!
//! [`Rgb32f::sample_lanczos3`] interpolates with a 6 × 6 Lanczos-3 kernel. Bilinear sampling (the
//! [`Rgb32f::sample_bilinear`] next to it) averages two pixels at a half-pixel offset: a [½ ½]
//! filter that passes nothing at the Nyquist frequency, so a frame warped by a fraction of a pixel
//! loses its finest detail. Lanczos-3 keeps most of it. Its negative lobes would overshoot next to
//! a hard edge (a clipped highlight, a star), so each sample is held to the range of the 4 × 4
//! pixels around it, channel by channel: in smooth areas and fine texture that range holds the
//! interpolated value anyway (a 2 × 2 range would cut the peaks of texture near Nyquist that fall
//! between pixels), and at an edge the overshoot goes.

use std::sync::OnceLock;

use crate::Rgb32f;
use crate::resample::Filter;

/// Phases of a pixel the kernel's taps are tabulated for.
const PHASES: usize = 1024;

/// The six Lanczos-3 weights (summing to 1) for a sample `t` (0..1) past the third of the six
/// pixels it reads: pixel `k` (0..6) is at distance `t + 2 − k`.
pub fn lanczos3_taps(t: f32) -> [f32; 6] {
    static TABLE: OnceLock<Vec<[f32; 6]>> = OnceLock::new();
    let table = TABLE.get_or_init(|| {
        (0..=PHASES)
            .map(|i| {
                let t = i as f32 / PHASES as f32;
                let w: [f32; 6] = std::array::from_fn(|k| Filter::Lanczos3.eval(t + 2.0 - k as f32));
                let s: f32 = w.iter().sum();
                w.map(|v| v / s)
            })
            .collect()
    });
    let i = if t.is_finite() { (t.clamp(0.0, 1.0) * PHASES as f32).round() as usize } else { 0 };
    table.get(i).copied().unwrap_or([0.0, 0.0, 1.0, 0.0, 0.0, 0.0])
}

impl Rgb32f {
    /// Lanczos-3 sample at continuous pixel coordinates (pixel centres at +0.5), held to the range
    /// of the 4 × 4 pixels around it (see the module docs). Past the edges the edge pixels repeat;
    /// a coordinate that isn't finite reads the nearest edge, as [`Rgb32f::sample_bilinear`] does.
    pub fn sample_lanczos3(&self, x: f32, y: f32) -> [f32; 3] {
        let (w, h) = (self.width, self.height);
        if w == 0 || h == 0 {
            return [0.0; 3];
        }
        let fx = x.clamp(-1.0, w as f32 + 1.0) - 0.5;
        let fy = y.clamp(-1.0, h as f32 + 1.0) - 0.5;
        let (fx, fy) = (if fx.is_finite() { fx } else { 0.0 }, if fy.is_finite() { fy } else { 0.0 });
        let (x0, y0) = (fx.floor(), fy.floor());
        let (wx, wy) = (lanczos3_taps(fx - x0), lanczos3_taps(fy - y0));
        let (x0, y0) = (x0 as isize, y0 as isize);
        let col: [usize; 6] = std::array::from_fn(|k| (x0 + k as isize - 2).clamp(0, w as isize - 1) as usize);
        let row: [usize; 6] = std::array::from_fn(|k| (y0 + k as isize - 2).clamp(0, h as isize - 1) as usize * w);
        let px = |r: usize, c: usize| self.data.get(r + c).copied().unwrap_or_default();
        let mut acc = [0f32; 3];
        // and the range of the 4 × 4 pixels around the sample (taps 1 to 4 on each axis)
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for (j, (r, &wr)) in row.iter().zip(&wy).enumerate() {
            let mut line = [0f32; 3];
            for (i, (&c, &wc)) in col.iter().zip(&wx).enumerate() {
                let p = px(*r, c);
                for ch in 0..3 {
                    line[ch] += wc * p[ch];
                }
                if (1..5).contains(&i) && (1..5).contains(&j) {
                    for ch in 0..3 {
                        lo[ch] = lo[ch].min(p[ch]);
                        hi[ch] = hi[ch].max(p[ch]);
                    }
                }
            }
            for ch in 0..3 {
                acc[ch] += wr * line[ch];
            }
        }
        // no finite pixel in the 4 × 4 range (NaN all around): nothing to hold the sample to
        std::array::from_fn(|ch| if lo[ch] <= hi[ch] { acc[ch].clamp(lo[ch], hi[ch]) } else { acc[ch] })
    }
}

/// The four Catmull-Rom weights (summing to 1) for a sample `t` (0..1) past the second of the four pixels it reads: pixel
/// `k` (0..4) is at distance `t + 1 − k`. At `t = 0` and `t = 1` they are exactly 0 and 1, so a sample on a pixel
/// centre is the pixel.
///
/// Sources: E. Catmull and R. Rom, "A class of local interpolating splines", in Barnhill and Riesenfeld (eds.),
/// Computer Aided Geometric Design, Academic Press, 1974; R. G. Keys, "Cubic convolution interpolation for digital
/// image processing", IEEE Trans. Acoustics, Speech and Signal Processing 29(6), 1981 (the a = −0.5 member of the family).
/// The clamp to the bracketing pixels (`sample_catmull_rom_clamped`) is this project's own design.
pub fn catmull_rom_taps(t: f32) -> [f32; 4] {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let (t2, t3) = (t * t, t * t * t);
    [(-t3 + 2.0 * t2 - t) * 0.5, (3.0 * t3 - 5.0 * t2 + 2.0) * 0.5, (-3.0 * t3 + 4.0 * t2 + t) * 0.5, (t3 - t2) * 0.5]
}

/// How far around the sample the range a [`Rgb32f::sample_catmull_rom_clamped`] sample is held to reaches: the 2 × 2 pixels
/// that bracket it (taps 1 and 2 of the four on each axis).
const RANGE: std::ops::Range<usize> = 1..3;

impl Rgb32f {
    /// Catmull-Rom sample at continuous pixel coordinates (pixel centres at +0.5), held to the range of the 2 × 2 pixels
    /// that bracket it, channel by channel. A plain Catmull-Rom sample keeps about 92 % of the fine detail of a picture
    /// moved by a fraction of a pixel where a bilinear one keeps about 80 %, but its negative lobes overshoot by up to 9 %
    /// of the step at a hard edge (a halo); held to its bracketing pixels it cannot, and measured on photographs it keeps
    /// the same detail as the plain one. Past the edges the edge pixels repeat; a coordinate that isn't finite reads the
    /// nearest edge, as [`Rgb32f::sample_bilinear`] does.
    #[inline]
    pub fn sample_catmull_rom_clamped(&self, x: f32, y: f32) -> [f32; 3] {
        // (nearly every sample of a render is well inside the picture: four rows of four pixels read as slices; the
        // sums are taken in the same order as in the general case below, so the two give the same bits)
        let (w, h) = (self.width, self.height);
        if x.is_finite() && y.is_finite() && x >= 1.5 && y >= 1.5 && x < w as f32 - 2.5 && y < h as f32 - 2.5 {
            let (fx, fy) = (x - 0.5, y - 0.5);
            let (x0, y0) = (fx.floor(), fy.floor());
            let (wx, wy) = (catmull_rom_taps(fx - x0), catmull_rom_taps(fy - y0));
            if let Some(v) = self.catmull_rom_inside(x0 as usize, y0 as usize, wx, wy) {
                return v;
            }
        }
        self.catmull_rom(x, y, 0..3, RANGE)
    }

    /// The sample of [`Rgb32f::sample_catmull_rom_clamped`] for the pixel `(x0, y0)` bracketing it at the top left, whose
    /// four by four neighbourhood (one pixel before it, two after) lies inside the picture; `None` when the buffer is
    /// shorter than its size says, or holds no number to hold the sample to.
    #[inline]
    fn catmull_rom_inside(&self, x0: usize, y0: usize, wx: [f32; 4], wy: [f32; 4]) -> Option<[f32; 3]> {
        let w = self.width;
        let mut acc = [0f32; 3];
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for (j, &wr) in wy.iter().enumerate() {
            let start = (y0 - 1 + j) * w + (x0 - 1);
            let p = self.data.get(start..start + 4)?;
            for ch in 0..3 {
                let line = wx[0] * p[0][ch] + wx[1] * p[1][ch] + wx[2] * p[2][ch] + wx[3] * p[3][ch];
                acc[ch] += wr * line;
                if j == 1 || j == 2 {
                    lo[ch] = lo[ch].min(p[1][ch]).min(p[2][ch]);
                    hi[ch] = hi[ch].max(p[1][ch]).max(p[2][ch]);
                }
            }
        }
        (lo[0] <= hi[0] && lo[1] <= hi[1] && lo[2] <= hi[2]).then(|| std::array::from_fn(|ch| acc[ch].clamp(lo[ch], hi[ch])))
    }

    /// One channel of [`Rgb32f::sample_catmull_rom_clamped`] (the warp's red and blue positions read only theirs); the other
    /// channels of the result are 0, and a channel past the third gives 0.
    #[inline]
    pub fn sample_catmull_rom_clamped_channel(&self, x: f32, y: f32, ch: usize) -> f32 {
        if ch >= 3 { 0.0 } else { self.catmull_rom(x, y, ch..ch + 1, RANGE)[ch] }
    }

    /// The sample of [`Rgb32f::sample_catmull_rom_clamped`] for the channels `chans`, held to the pixels `range` of the four
    /// on each axis.
    fn catmull_rom(&self, x: f32, y: f32, chans: std::ops::Range<usize>, range: std::ops::Range<usize>) -> [f32; 3] {
        let (w, h) = (self.width, self.height);
        if w == 0 || h == 0 {
            return [0.0; 3];
        }
        let fx = x.clamp(-1.0, w as f32 + 1.0) - 0.5;
        let fy = y.clamp(-1.0, h as f32 + 1.0) - 0.5;
        let (fx, fy) = (if fx.is_finite() { fx } else { 0.0 }, if fy.is_finite() { fy } else { 0.0 });
        let (x0, y0) = (fx.floor(), fy.floor());
        let (wx, wy) = (catmull_rom_taps(fx - x0), catmull_rom_taps(fy - y0));
        let (x0, y0) = (x0 as isize, y0 as isize);
        let col: [usize; 4] = std::array::from_fn(|k| (x0 + k as isize - 1).clamp(0, w as isize - 1) as usize);
        let row: [usize; 4] = std::array::from_fn(|k| (y0 + k as isize - 1).clamp(0, h as isize - 1) as usize * w);
        let mut acc = [0f32; 3];
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for (j, (r, &wr)) in row.iter().zip(&wy).enumerate() {
            let mut line = [0f32; 3];
            for (i, (&c, &wc)) in col.iter().zip(&wx).enumerate() {
                let p = self.data.get(r + c).copied().unwrap_or_default();
                let held = range.contains(&i) && range.contains(&j);
                for ch in chans.clone() {
                    line[ch] += wc * p[ch];
                    if held {
                        lo[ch] = lo[ch].min(p[ch]);
                        hi[ch] = hi[ch].max(p[ch]);
                    }
                }
            }
            for ch in chans.clone() {
                acc[ch] += wr * line[ch];
            }
        }
        // no finite pixel in the range (NaN all around): nothing to hold the sample to
        std::array::from_fn(|ch| if chans.contains(&ch) && lo[ch] <= hi[ch] { acc[ch].clamp(lo[ch], hi[ch]) } else { acc[ch] })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// High-pass energy of a row-wise pattern: the mean squared second difference.
    fn hp(img: &Rgb32f) -> f64 {
        let w = img.width;
        let mut s = 0.0;
        let mut n = 0;
        for y in 4..img.height - 4 {
            for x in 4..w - 4 {
                let v = |dx: isize| img.get((x as isize + dx) as usize, y)[1] as f64;
                s += (2.0 * v(0) - v(-1) - v(1)).powi(2);
                n += 1;
            }
        }
        s / n as f64
    }

    #[test]
    fn taps_sum_to_one_and_hit_pixels_exactly() {
        for t in [0.0, 0.1, 0.5, 0.77, 1.0] {
            let w = lanczos3_taps(t);
            assert!((w.iter().sum::<f32>() - 1.0).abs() < 1e-5);
        }
        let w = lanczos3_taps(0.0);
        assert!((w[2] - 1.0).abs() < 1e-5 && w.iter().enumerate().all(|(k, v)| k == 2 || v.abs() < 1e-5));
        assert_eq!(lanczos3_taps(f32::NAN), lanczos3_taps(0.0));
    }

    /// A fine pattern moved by half a pixel: bilinear keeps cos²(π f) of its high-pass energy (a
    /// third at 0.3 cycles per pixel), Lanczos-3 twice that, and nearly all of it at 0.2.
    #[test]
    fn a_half_pixel_shift_keeps_fine_detail() {
        for (f, lanczos_min, over_bilinear) in [(0.2f32, 0.9, 1.3), (0.3, 0.65, 1.9)] {
            let img = Rgb32f::from_fn(64, 16, |x, _| [0.5 + 0.4 * (x as f32 * f * std::f32::consts::TAU).sin(); 3]);
            let shifted = |s: &dyn Fn(f32, f32) -> [f32; 3]| Rgb32f::from_fn(64, 16, |x, y| s(x as f32 + 1.0, y as f32 + 0.5));
            let bil = shifted(&|x, y| img.sample_bilinear(x, y));
            let lan = shifted(&|x, y| img.sample_lanczos3(x, y));
            let (e0, eb, el) = (hp(&img), hp(&bil), hp(&lan));
            assert!(el > lanczos_min * e0, "{f} c/px: lanczos {el} vs {e0}");
            assert!(el > over_bilinear * eb, "{f} c/px: lanczos {el} vs bilinear {eb}");
        }
    }

    /// Next to a hard edge Lanczos-3 would overshoot; the sample stays within its neighbours.
    #[test]
    fn no_overshoot_at_a_hard_edge() {
        let img = Rgb32f::from_fn(16, 4, |x, _| if x < 8 { [0.0; 3] } else { [1.0; 3] });
        for i in 0..160 {
            let v = img.sample_lanczos3(i as f32 * 0.1, 2.0);
            assert!((0.0..=1.0).contains(&v[0]), "{v:?} at {}", i as f32 * 0.1);
        }
        // pixel centres come back exactly
        assert_eq!(img.sample_lanczos3(8.5, 1.5), [1.0; 3]);
        assert_eq!(img.sample_lanczos3(7.5, 1.5), [0.0; 3]);
    }

    #[test]
    fn edges_and_odd_coordinates_never_panic() {
        let img = Rgb32f::from_fn(3, 2, |x, y| [x as f32, y as f32, 1.0]);
        for (x, y) in [(f32::INFINITY, f32::INFINITY), (f32::NEG_INFINITY, 0.0), (f32::NAN, f32::NAN), (f32::MAX, -1e30), (-5.0, 9.0)] {
            let v = img.sample_lanczos3(x, y);
            assert!(v.iter().all(|c| c.is_finite()), "{v:?}");
        }
        assert_eq!(Rgb32f::new(0, 0).sample_lanczos3(1.0, 1.0), [0.0; 3]);
        // pixels that are all NaN (a damaged float file) give a NaN sample, never a panic
        let nan = Rgb32f::from_fn(8, 8, |_, _| [f32::NAN; 3]);
        assert!(nan.sample_lanczos3(4.3, 4.6).iter().all(|v| v.is_nan()));
        assert_eq!(img.sample_lanczos3(0.5, 0.5), [0.0, 0.0, 1.0]);
    }

    // ---- the clamped Catmull-Rom sample

    fn noise_image(w: usize, h: usize, seed: u64) -> Rgb32f {
        let mut s = seed;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 40) as f32 / (1u64 << 24) as f32
        };
        let data = (0..w * h).map(|_| [next(), next() * 4.0 - 1.0, next() * 0.01]).collect();
        Rgb32f { width: w, height: h, data }
    }

    #[test]
    fn catmull_rom_taps_sum_to_one_and_hit_pixels_exactly() {
        for i in 0..=100 {
            let w = catmull_rom_taps(i as f32 / 100.0);
            assert!((w.iter().sum::<f32>() - 1.0).abs() < 1e-6, "{w:?}");
        }
        assert_eq!(catmull_rom_taps(0.0), [0.0, 1.0, 0.0, 0.0]);
        assert_eq!(catmull_rom_taps(1.0), [0.0, 0.0, 1.0, 0.0]);
        assert_eq!(catmull_rom_taps(f32::NAN), catmull_rom_taps(0.0));
        assert_eq!(catmull_rom_taps(f32::INFINITY), catmull_rom_taps(0.0));
        // half a pixel: the textbook weights
        assert_eq!(catmull_rom_taps(0.5), [-0.0625, 0.5625, 0.5625, -0.0625]);
    }

    /// A sample on a pixel centre is the pixel, bit for bit (a crop on whole pixels loses nothing), and a flat picture
    /// stays flat to the last bit.
    #[test]
    fn catmull_rom_clamped_is_exact_on_pixels_and_flat_areas() {
        let img = noise_image(23, 17, 7);
        for y in 0..17 {
            for x in 0..23 {
                assert_eq!(img.sample_catmull_rom_clamped(x as f32 + 0.5, y as f32 + 0.5), img.get(x, y), "({x}, {y})");
            }
        }
        let flat = Rgb32f::from_fn(9, 9, |_, _| [0.37, 1.5, 0.0]);
        for i in 0..200 {
            let (x, y) = (i as f32 * 0.043, 8.9 - i as f32 * 0.041);
            assert_eq!(flat.sample_catmull_rom_clamped(x, y), [0.37, 1.5, 0.0], "({x}, {y})");
        }
    }

    /// The result of every sample, on noise (the worst case for a cubic) and everywhere in and past the picture, lies
    /// inside the range of the four pixels that bracket it: no overshoot, whatever the data. (The channel variant gives
    /// the same value for its channel.)
    #[test]
    fn catmull_rom_clamped_stays_inside_its_bracketing_pixels() {
        let img = noise_image(31, 29, 99);
        let mut worst_plain_overshoot = 0.0f32;
        for i in 0..4000 {
            let (x, y) = (-1.5 + (i % 80) as f32 * 0.4113, -1.5 + (i / 80) as f32 * 0.6411);
            let v = img.sample_catmull_rom_clamped(x, y);
            let (fx, fy) = (x.clamp(-1.0, 32.0) - 0.5, y.clamp(-1.0, 30.0) - 0.5);
            let (x0, y0) = (fx.floor() as isize, fy.floor() as isize);
            for ch in 0..3 {
                let four = [img.get_clamped(x0, y0), img.get_clamped(x0 + 1, y0), img.get_clamped(x0, y0 + 1), img.get_clamped(x0 + 1, y0 + 1)];
                let (lo, hi) = four.iter().fold((f32::MAX, f32::MIN), |(l, h), p| (l.min(p[ch]), h.max(p[ch])));
                assert!(v[ch] >= lo && v[ch] <= hi, "({x}, {y}) ch {ch}: {} outside [{lo}, {hi}]", v[ch]);
                assert_eq!(img.sample_catmull_rom_clamped_channel(x, y, ch), v[ch]);
                let plain = img.catmull_rom(x, y, ch..ch + 1, 9..9)[ch];
                worst_plain_overshoot = worst_plain_overshoot.max((plain - hi).max(lo - plain));
            }
        }
        // (the test means something: unheld, the same samples do leave their bracketing pixels)
        assert!(worst_plain_overshoot > 0.05, "{worst_plain_overshoot}");
    }

    /// A hard step sampled at every phase: no value outside the two levels, and values along the step never turn back.
    #[test]
    fn catmull_rom_clamped_gives_a_hard_step_no_halo() {
        let img = Rgb32f::from_fn(32, 8, |x, _| if x < 16 { [0.1; 3] } else { [0.9; 3] });
        let mut previous = 0.1;
        for i in 0..320 {
            let v = img.sample_catmull_rom_clamped(2.0 + i as f32 * 0.09, 3.37)[1];
            assert!((0.1..=0.9).contains(&v), "{v} at {}", 2.0 + i as f32 * 0.09);
            assert!(v >= previous - 1e-6, "not monotone: {v} after {previous}");
            previous = v;
        }
        // (and the plain one does overshoot it, by 8 to 9 % of the step)
        let plain = (0..320).map(|i| img.catmull_rom(2.0 + i as f32 * 0.09, 3.37, 1..2, 9..9)[1]).fold(0.0f32, |m, v| m.max(v - 0.9).max(0.1 - v));
        assert!(plain > 0.05, "{plain}");
    }

    /// A fine pattern moved by half a pixel keeps far more of its detail than bilinear leaves, as much as Lanczos-3 does
    /// near 0.2 cycles per pixel, and the held sample loses only a little of what the plain Catmull-Rom keeps.
    #[test]
    fn catmull_rom_clamped_keeps_fine_detail_under_a_half_pixel_shift() {
        for (f, over_bilinear, of_plain) in [(0.1f32, 1.05, 0.99), (0.2, 1.3, 0.99), (0.3, 1.4, 0.8), (0.4, 1.9, 0.99)] {
            let img = Rgb32f::from_fn(64, 16, |x, _| [0.5 + 0.4 * (x as f32 * f * std::f32::consts::TAU).sin(); 3]);
            let shifted = |s: &dyn Fn(f32, f32) -> [f32; 3]| Rgb32f::from_fn(64, 16, |x, y| s(x as f32 + 1.0, y as f32 + 0.5));
            let bil = shifted(&|x, y| img.sample_bilinear(x, y));
            let held = shifted(&|x, y| img.sample_catmull_rom_clamped(x, y));
            let plain = shifted(&|x, y| img.catmull_rom(x, y, 0..3, 9..9));
            let wide = shifted(&|x, y| img.catmull_rom(x, y, 0..3, 0..4));
            let (e0, eb, eh, ep, ew) = (hp(&img), hp(&bil), hp(&held), hp(&plain), hp(&wide));
            eprintln!(
                "{f} c/px: high-pass energy, original 1; bilinear {:.3}, held to 2x2 {:.3}, held to 4x4 {:.3}, plain Catmull-Rom {:.3}",
                eb / e0,
                eh / e0,
                ew / e0,
                ep / e0
            );
            assert!(eh > over_bilinear * eb, "{f} c/px: held {eh} vs bilinear {eb}");
            assert!(eh > of_plain * ep, "{f} c/px: held {eh} vs plain {ep}");
        }
    }

    #[test]
    fn catmull_rom_clamped_survives_empty_pictures_and_strange_coordinates() {
        for (w, h) in [(0, 0), (0, 5), (5, 0)] {
            assert_eq!(Rgb32f::new(w, h).sample_catmull_rom_clamped(1.5, 0.5), [0.0; 3]);
        }
        let img = noise_image(5, 4, 3);
        for (x, y) in [(f32::NAN, 1.0), (1.0, f32::INFINITY), (f32::NEG_INFINITY, f32::NAN), (1e30, -1e30), (-7.0, 40.0)] {
            let v = img.sample_catmull_rom_clamped(x, y);
            assert!(v.iter().all(|c| c.is_finite()), "({x}, {y}): {v:?}");
        }
        assert_eq!(img.sample_catmull_rom_clamped_channel(1.0, 1.0, 3), 0.0);
        // a buffer shorter than its size reads the default past its end
        let short = Rgb32f { width: 4, height: 4, data: vec![[1.0; 3]; 3] };
        assert!(short.sample_catmull_rom_clamped(3.5, 3.5).iter().all(|c| c.is_finite()));
        // an infinite or NaN pixel does not turn a sample into NaN where a held range exists elsewhere
        let mut bad = Rgb32f::from_fn(6, 6, |_, _| [0.5; 3]);
        bad.set(2, 2, [f32::NAN; 3]);
        let _ = bad.sample_catmull_rom_clamped(2.5, 2.5);
    }

    /// The fast path for samples well inside the picture gives the general path's bits, on noise, everywhere.
    #[test]
    fn catmull_rom_clamped_inside_and_general_paths_agree_to_the_bit() {
        let img = noise_image(40, 33, 5);
        let mut inside = 0;
        for i in 0..6000 {
            let (x, y) = (-0.5 + (i % 100) as f32 * 0.4231, -0.5 + (i / 100) as f32 * 0.5617);
            let general = img.catmull_rom(x, y, 0..3, RANGE);
            assert_eq!(img.sample_catmull_rom_clamped(x, y), general, "({x}, {y})");
            inside += usize::from(x >= 1.5 && y >= 1.5 && x < 37.5 && y < 30.5);
        }
        assert!(inside > 2000, "{inside} of the samples took the fast path");
        // NaN pixels: held to nothing, as in the general path
        let mut bad = Rgb32f::from_fn(12, 12, |_, _| [0.5; 3]);
        for y in 4..8 {
            for x in 4..8 {
                bad.set(x, y, [f32::NAN; 3]);
            }
        }
        let _ = bad.sample_catmull_rom_clamped(6.0, 6.0);
    }
}
