use crate::mask::{IMAGENET_MEAN, IMAGENET_STD};
use crate::{Error, Result};

pub const MAX_SIDE: usize = 1 << 16;

/// The most pixels `resize_rgb` and `normalize_padded` will allocate for an output (and for the
/// resize's intermediate row pass): 2^27, which is 64 times the largest model input used (2048 x 2048).
pub const MAX_PIXELS: usize = 1 << 27;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filter {
    Bilinear,

    Bicubic,
}

impl Filter {
    fn support(self) -> f64 {
        match self {
            Filter::Bilinear => 1.0,
            Filter::Bicubic => 2.0,
        }
    }

    fn eval(self, x: f64) -> f64 {
        let x = x.abs();
        match self {
            Filter::Bilinear => (1.0 - x).max(0.0),
            Filter::Bicubic => {
                let a = -0.5;
                if x < 1.0 {
                    ((a + 2.0) * x - (a + 3.0)) * x * x + 1.0
                } else if x < 2.0 {
                    (((x - 5.0) * x + 8.0) * x - 4.0) * a
                } else {
                    0.0
                }
            }
        }
    }
}

const PRECISION_BITS: u32 = 32 - 8 - 2;

fn coefficients(src: usize, dst: usize, filter: Filter) -> Vec<(usize, Vec<i32>)> {
    let scale = src as f64 / dst.max(1) as f64;
    let filterscale = scale.max(1.0);
    let support = filter.support() * filterscale;
    (0..dst)
        .map(|o| {
            let center = (o as f64 + 0.5) * scale;
            let lo = (center - support + 0.5).floor().max(0.0) as usize;
            let hi = ((center + support + 0.5).floor().max(0.0) as usize).min(src);
            let w: Vec<f64> = (lo..hi).map(|i| filter.eval((i as f64 - center + 0.5) / filterscale)).collect();
            let sum: f64 = w.iter().sum();
            let k = w
                .iter()
                .map(|v| {
                    let v = if sum != 0.0 { v / sum } else { 0.0 } * f64::from(1u32 << PRECISION_BITS);
                    (if v < 0.0 { v - 0.5 } else { v + 0.5 }) as i32
                })
                .collect();
            (lo.min(src), k)
        })
        .collect()
}

fn clip8(acc: i64) -> u8 {
    (acc >> PRECISION_BITS).clamp(0, 255) as u8
}

fn check_size(w: usize, h: usize, rgb_len: usize) -> Result<usize> {
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(Error::Message(format!("image of {w} × {h} pixels is empty or too large")));
    }
    let n = w.checked_mul(h).and_then(|n| n.checked_mul(3)).ok_or_else(|| Error::Message("image too large".into()))?;
    if rgb_len < n {
        return Err(Error::Message(format!("image buffer of {rgb_len} bytes for {w} × {h} RGB pixels")));
    }
    Ok(n)
}

/// Refuses an output (or intermediate) of `w` x `h` pixels beyond [`MAX_PIXELS`] before anything is allocated.
fn check_area(w: usize, h: usize) -> Result<()> {
    match w.checked_mul(h) {
        Some(n) if n <= MAX_PIXELS => Ok(()),
        _ => Err(Error::Message(format!("an image of {w} × {h} pixels is too large to resize or pad"))),
    }
}

pub fn resize_rgb(rgb: &[u8], w: usize, h: usize, ow: usize, oh: usize, filter: Filter) -> Result<Vec<u8>> {
    check_size(w, h, rgb.len())?;
    check_size(ow, oh, usize::MAX)?;
    check_area(ow, oh)?;
    check_area(ow, h)?;
    let cx = coefficients(w, ow, filter);
    let cy = coefficients(h, oh, filter);

    let mut tmp = vec![0u8; h * ow * 3];
    for y in 0..h {
        let row = rgb.get(y * w * 3..(y + 1) * w * 3).unwrap_or(&[]);
        let out = tmp.get_mut(y * ow * 3..(y + 1) * ow * 3).unwrap_or(&mut []);
        for ((lo, k), o) in cx.iter().zip(out.as_chunks_mut::<3>().0.iter_mut()) {
            let mut acc = [1i64 << (PRECISION_BITS - 1); 3];
            for (i, kk) in k.iter().enumerate() {
                if let Some(p) = row.get((lo + i) * 3..(lo + i) * 3 + 3) {
                    for c in 0..3 {
                        acc[c] += i64::from(p[c]) * i64::from(*kk);
                    }
                }
            }
            for c in 0..3 {
                o[c] = clip8(acc[c]);
            }
        }
    }

    let mut out = vec![0u8; oh * ow * 3];
    for (oy, (lo, k)) in cy.iter().enumerate() {
        let orow = out.get_mut(oy * ow * 3..(oy + 1) * ow * 3).unwrap_or(&mut []);
        for (x, o) in orow.as_chunks_mut::<3>().0.iter_mut().enumerate() {
            let mut acc = [1i64 << (PRECISION_BITS - 1); 3];
            for (i, kk) in k.iter().enumerate() {
                if let Some(p) = tmp.get(((lo + i) * ow + x) * 3..((lo + i) * ow + x) * 3 + 3) {
                    for c in 0..3 {
                        acc[c] += i64::from(p[c]) * i64::from(*kk);
                    }
                }
            }
            for c in 0..3 {
                o[c] = clip8(acc[c]);
            }
        }
    }
    Ok(out)
}

pub fn normalize_padded(rgb: &[u8], w: usize, h: usize, pw: usize, ph: usize) -> Result<Vec<f32>> {
    check_size(w, h, rgb.len())?;
    check_size(pw, ph, usize::MAX)?;
    check_area(pw, ph)?;
    if pw < w || ph < h {
        return Err(Error::Message(format!("cannot pad {w} × {h} to {pw} × {ph}")));
    }
    let mut out = vec![0f32; 3 * pw * ph];
    for y in 0..h {
        for x in 0..w {
            let Some(p) = rgb.get((y * w + x) * 3..(y * w + x) * 3 + 3) else { continue };
            for c in 0..3 {
                if let Some(o) = out.get_mut((c * ph + y) * pw + x) {
                    *o = (f32::from(p[c]) / 255.0 - IMAGENET_MEAN[c]) / IMAGENET_STD[c];
                }
            }
        }
    }
    Ok(out)
}

pub fn round_even(x: f64) -> usize {
    x.round_ties_even().max(0.0) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_keeps_flat_images_flat_and_is_bounded() {
        let flat = vec![200u8; 37 * 23 * 3];
        for f in [Filter::Bilinear, Filter::Bicubic] {
            for (ow, oh) in [(10, 7), (80, 50), (37, 23)] {
                let r = resize_rgb(&flat, 37, 23, ow, oh, f).unwrap();
                assert_eq!(r.len(), ow * oh * 3);
                assert!(r.iter().all(|v| *v == 200), "{f:?} {ow}x{oh}");
            }
        }

        let img: Vec<u8> = (0..9 * 5 * 3).map(|i| (i * 7 % 256) as u8).collect();
        assert_eq!(resize_rgb(&img, 9, 5, 9, 5, Filter::Bicubic).unwrap(), img);
    }

    #[test]
    fn resize_rejects_bad_sizes() {
        assert!(resize_rgb(&[0; 5], 2, 2, 4, 4, Filter::Bilinear).is_err());
        assert!(resize_rgb(&[0; 12], 2, 2, 0, 4, Filter::Bilinear).is_err());
        assert!(resize_rgb(&[], 0, 0, 4, 4, Filter::Bilinear).is_err());
        assert!(normalize_padded(&[0; 12], 2, 2, 1, 4).is_err());
    }

    #[test]
    fn normalize_pads_with_zeros() {
        let p = normalize_padded(&[255; 12], 2, 2, 3, 3).unwrap();
        assert_eq!(p.len(), 27);
        assert!((p[0] - (1.0 - 0.485) / 0.229).abs() < 1e-6);
        assert_eq!(p[2], 0.0);
        assert_eq!(p[6], 0.0);
    }

    #[test]
    fn python_rounding() {
        assert_eq!(round_even(426.5), 426);
        assert_eq!(round_even(427.5), 428);
        assert_eq!(round_even(426.8), 427);
    }

    #[test]
    fn the_bicubic_kernel_is_catmull_rom_with_radius_two() {
        // a = -0.5: the weights at half-pixel offsets are 9/16 and -1/16 (a = -0.75 gives 0.59375 and -0.09375)
        let f = Filter::Bicubic;
        assert!((f.eval(0.0) - 1.0).abs() < 1e-12 && f.eval(1.0).abs() < 1e-12);
        assert!((f.eval(0.5) - 0.5625).abs() < 1e-12, "{}", f.eval(0.5));
        assert!((f.eval(-1.5) + 0.0625).abs() < 1e-12, "{}", f.eval(-1.5));
        assert_eq!((f.eval(2.0), f.eval(2.5)), (0.0, 0.0));
        assert!(f.eval(1.999) < 0.0 && f.eval(1.999) > -1e-3, "the second lobe reaches the support radius");
        assert_eq!(Filter::Bicubic.support(), 2.0);
        assert_eq!(Filter::Bilinear.support(), 1.0);
        assert_eq!((Filter::Bilinear.eval(0.25), Filter::Bilinear.eval(1.0)), (0.75, 0.0));
    }

    #[test]
    fn coefficients_sum_to_one_in_fixed_point() {
        let one = 1i64 << PRECISION_BITS;
        for filter in [Filter::Bilinear, Filter::Bicubic] {
            for (src, dst) in [(37, 10), (10, 37), (23, 23), (1000, 7), (3, 100)] {
                for (lo, k) in coefficients(src, dst, filter) {
                    let sum: i64 = k.iter().map(|v| i64::from(*v)).sum();
                    assert!((sum - one).abs() <= k.len() as i64, "{filter:?} {src}->{dst}: {sum} vs {one}");
                    assert!(lo + k.len() <= src, "taps stay inside the source");
                }
            }
        }
    }

    #[test]
    fn bicubic_overshoots_a_step_where_bilinear_does_not() {
        let step: Vec<u8> = [50u8, 50, 50, 50, 200, 200, 200, 200].iter().flat_map(|v| [*v; 3]).collect();
        let bil = resize_rgb(&step, 8, 1, 32, 1, Filter::Bilinear).unwrap();
        assert!(bil.iter().all(|v| (50..=200).contains(v)));
        let cub = resize_rgb(&step, 8, 1, 32, 1, Filter::Bicubic).unwrap();
        assert!(cub.iter().any(|v| *v < 50) && cub.iter().any(|v| *v > 200), "Catmull-Rom rings around an edge");
    }

    #[test]
    fn sizes_are_capped_per_side_and_by_area() {
        let strip = vec![7u8; (MAX_SIDE + 1) * 3];
        assert!(resize_rgb(&strip[..MAX_SIDE * 3], MAX_SIDE, 1, 2, 1, Filter::Bilinear).is_ok());
        assert!(resize_rgb(&strip, MAX_SIDE + 1, 1, 2, 1, Filter::Bilinear).is_err());
        assert!(resize_rgb(&[7; 3], 1, 1, MAX_SIDE, 1, Filter::Bilinear).is_ok());
        assert!(resize_rgb(&[7; 3], 1, 1, MAX_SIDE + 1, 1, Filter::Bilinear).is_err());

        assert!(check_area(MAX_PIXELS, 1).is_ok());
        assert!(check_area(MAX_PIXELS + 1, 1).is_err());
        assert!(check_area(usize::MAX, 2).is_err());
        assert!(resize_rgb(&[7; 3], 1, 1, MAX_SIDE, MAX_SIDE, Filter::Bilinear).is_err(), "12.9 GB output refused, not allocated");
        assert!(normalize_padded(&[7; 3], 1, 1, MAX_SIDE, MAX_SIDE).is_err());
    }

    /// The row pass of `resize_rgb` holds an `ow` x `h` intermediate: it is bounded on its own, even when the output
    /// (`ow` x `oh`) is small. A 1 x 16385 strip widened to 8193 x 1 has a 1-row output but a 134 242 305-pixel
    /// intermediate (just over `MAX_PIXELS`).
    #[test]
    fn the_row_pass_intermediate_is_bounded_separately_from_the_output() {
        let (h, ow) = (MAX_PIXELS / 8192 + 1, 8192 + 1);
        assert!(ow * h > MAX_PIXELS && ow <= MAX_PIXELS, "the case is only the intermediate over the limit");
        let strip = vec![7u8; h * 3];
        let err = resize_rgb(&strip, 1, h, ow, 1, Filter::Bilinear).unwrap_err().to_string();
        assert!(err.contains("too large"), "{err}");
        // one column and one row fewer is exactly the limit, which the guard allows (computing 2^27 pixels is not
        // a unit test, so only the guard is asked)
        assert!(check_area(ow - 1, h - 1).is_ok());
        assert!(check_area(8192, MAX_PIXELS / 8192).is_ok());
    }
}
