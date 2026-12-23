//! Modified work (Apache License 2.0, §4(b)): ported by the project contributors in 2026 from
//! the Python/PyTorch SAM 3 code of Hugging Face Transformers (`models/sam3/image_processing_sam3*.py`), Copyright The HuggingFace

use crate::{Error, Result};

fn weights(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let scale = src as f64 / dst as f64;
    let ss = scale.max(1.0);
    let support = ss;
    (0..dst)
        .map(|o| {
            let center = (o as f64 + 0.5) * scale;
            let lo = ((center - support + 0.5).floor().max(0.0)) as usize;
            let hi = ((center + support + 0.5).floor() as usize).min(src);
            let mut w: Vec<f32> = (lo..hi).map(|i| (1.0 - ((i as f64 - center + 0.5) / ss).abs()).max(0.0) as f32).collect();
            let sum: f32 = w.iter().sum();
            if sum > 0.0 {
                w.iter_mut().for_each(|v| *v /= sum);
            }
            (lo, w)
        })
        .collect()
}

pub fn preprocess(rgb: &[u8], w: usize, h: usize, side: usize) -> Result<Vec<f32>> {
    resample(rgb, w, h, side, [0.5; 3], [0.5; 3], false)
}

pub const IMAGENET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
pub const IMAGENET_STD: [f32; 3] = [0.229, 0.224, 0.225];

pub fn preprocess_normalized(rgb: &[u8], w: usize, h: usize, side: usize, mean: [f32; 3], std: [f32; 3]) -> Result<Vec<f32>> {
    resample(rgb, w, h, side, mean, std, true)
}

fn resample(rgb: &[u8], w: usize, h: usize, side: usize, mean: [f32; 3], std: [f32; 3], round_mid: bool) -> Result<Vec<f32>> {
    if std.iter().any(|s| !s.is_finite() || *s == 0.0) {
        return Err(Error::Model("preprocessing: zero standard deviation".into()));
    }
    let n = w.checked_mul(h).and_then(|n| n.checked_mul(3)).ok_or_else(|| Error::Model("image too large".into()))?;
    if w == 0 || h == 0 || rgb.len() < n {
        return Err(Error::Model(format!("image buffer of {} bytes for {w} × {h}", rgb.len())));
    }

    if h > w.saturating_mul(4) {
        let mut t = vec![0u8; n];
        for y in 0..h {
            for x in 0..w {
                if let (Some(d), Some(s)) = (t.get_mut((x * h + y) * 3..(x * h + y) * 3 + 3), rgb.get((y * w + x) * 3..(y * w + x) * 3 + 3)) {
                    d.copy_from_slice(s);
                }
            }
        }
        let o = resample(&t, h, w, side, mean, std, round_mid)?;
        let mut out = vec![0f32; o.len()];
        for c in 0..3 {
            for oy in 0..side {
                for ox in 0..side {
                    if let (Some(d), Some(v)) = (out.get_mut((c * side + oy) * side + ox), o.get((c * side + ox) * side + oy)) {
                        *d = *v;
                    }
                }
            }
        }
        return Ok(out);
    }
    let (wx, wy) = (weights(w, side), weights(h, side));

    let mut tmp = vec![0f32; h * side * 3];
    for y in 0..h {
        for (ox, (lo, ws)) in wx.iter().enumerate() {
            let mut acc = [0f32; 3];
            for (k, wt) in ws.iter().enumerate() {
                let i = (y * w + lo + k) * 3;
                for (c, a) in acc.iter_mut().enumerate() {
                    *a += wt * f32::from(rgb.get(i + c).copied().unwrap_or(0));
                }
            }
            if round_mid {
                acc.iter_mut().for_each(|a| *a = a.round().clamp(0.0, 255.0));
            }
            if let Some(dst) = tmp.get_mut((y * side + ox) * 3..(y * side + ox) * 3 + 3) {
                dst.copy_from_slice(&acc);
            }
        }
    }
    let mut out = vec![0f32; 3 * side * side];
    for (oy, (lo, ws)) in wy.iter().enumerate() {
        for ox in 0..side {
            let mut acc = [0f32; 3];
            for (k, wt) in ws.iter().enumerate() {
                let i = ((lo + k) * side + ox) * 3;
                for (c, a) in acc.iter_mut().enumerate() {
                    *a += wt * tmp.get(i + c).copied().unwrap_or(0.0);
                }
            }
            for (c, a) in acc.iter().enumerate() {
                let v = a.round().clamp(0.0, 255.0) / 255.0;
                if let (Some(d), Some(m), Some(s)) = (out.get_mut((c * side + oy) * side + ox), mean.get(c), std.get(c)) {
                    *d = (v - m) / s;
                }
            }
        }
    }
    Ok(out)
}

pub fn alpha(logits: &[f32], side: usize, w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0f32; w * h];
    if side == 0 || logits.len() < side * side {
        return out;
    }
    let sample = |x: usize, y: usize| logits.get(y.min(side - 1) * side + x.min(side - 1)).copied().unwrap_or(-20.0);
    let (sx, sy) = (side as f32 / w.max(1) as f32, side as f32 / h.max(1) as f32);
    for y in 0..h {
        let fy = ((y as f32 + 0.5) * sy - 0.5).max(0.0);
        let (y0, ty) = (fy.floor() as usize, fy.fract());
        for x in 0..w {
            let fx = ((x as f32 + 0.5) * sx - 0.5).max(0.0);
            let (x0, tx) = (fx.floor() as usize, fx.fract());
            let top = sample(x0, y0) * (1.0 - tx) + sample(x0 + 1, y0) * tx;
            let bot = sample(x0, y0 + 1) * (1.0 - tx) + sample(x0 + 1, y0 + 1) * tx;
            let l = top * (1.0 - ty) + bot * ty;
            if let Some(o) = out.get_mut(y * w + x) {
                *o = 1.0 / (1.0 + (-l).exp());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocess_is_bounded_and_channel_first() {
        let rgb: Vec<u8> = (0..20 * 10 * 3).map(|i| (i % 256) as u8).collect();
        let p = preprocess(&rgb, 20, 10, 8).unwrap();
        assert_eq!(p.len(), 3 * 64);
        assert!(p.iter().all(|v| (-1.0..=1.0).contains(v)));

        let flat = vec![255u8; 30 * 30 * 3];
        assert!(preprocess(&flat, 30, 30, 7).unwrap().iter().all(|v| (*v - 1.0).abs() < 1e-6));
    }

    #[test]
    fn imagenet_normalization() {
        let flat = vec![255u8; 4 * 4 * 3];
        let p = preprocess_normalized(&flat, 4, 4, 2, IMAGENET_MEAN, IMAGENET_STD).unwrap();
        for c in 0..3 {
            let want = (1.0 - IMAGENET_MEAN[c]) / IMAGENET_STD[c];
            assert!(p[c * 4..c * 4 + 4].iter().all(|v| (v - want).abs() < 1e-6));
        }
        assert!(preprocess_normalized(&flat, 4, 4, 2, IMAGENET_MEAN, [0.0; 3]).is_err());
    }

    #[test]
    fn short_buffers_are_errors() {
        assert!(preprocess(&[0; 5], 2, 2, 4).is_err());

        let h = 200_000usize;
        let strip: Vec<u8> = (0..h * 3).map(|i| (i / 3 % 251) as u8).collect();
        let a = preprocess(&strip, 1, h, 8).unwrap();
        let b = preprocess(&strip, h, 1, 8).unwrap();
        for c in 0..3 {
            for y in 0..8 {
                for x in 0..8 {
                    assert_eq!(a[(c * 8 + y) * 8 + x], b[(c * 8 + x) * 8 + y]);
                }
            }
        }
        assert!(preprocess(&[], 0, 0, 4).is_err());
    }

    #[test]
    fn tall_strips_keep_the_callers_mean_std_and_rounding() {
        let h = 200_000usize;
        let strip: Vec<u8> = (0..h * 3).map(|i| (i / 3 % 251) as u8).collect();
        let tall = preprocess_normalized(&strip, 1, h, 8, IMAGENET_MEAN, IMAGENET_STD).unwrap();
        let wide = preprocess_normalized(&strip, h, 1, 8, IMAGENET_MEAN, IMAGENET_STD).unwrap();
        for c in 0..3 {
            for y in 0..8 {
                for x in 0..8 {
                    assert_eq!(tall[(c * 8 + y) * 8 + x], wide[(c * 8 + x) * 8 + y]);
                }
            }
        }
        let plain = preprocess(&strip, 1, h, 8).unwrap();
        assert_ne!(tall, plain, "ImageNet normalisation differs from the 0.5/0.5 variant");

        let flat = vec![255u8; 4 * 40 * 3];
        let p = preprocess_normalized(&flat, 4, 40, 4, IMAGENET_MEAN, IMAGENET_STD).unwrap();
        for c in 0..3 {
            let want = (1.0 - IMAGENET_MEAN[c]) / IMAGENET_STD[c];
            assert!(p[c * 16..c * 16 + 16].iter().all(|v| (v - want).abs() < 1e-5), "channel {c}");
        }
        let at_limit = vec![255u8; 4 * 16 * 3];
        let p = preprocess_normalized(&at_limit, 4, 16, 2, IMAGENET_MEAN, IMAGENET_STD).unwrap();
        assert!((p[0] - (1.0 - IMAGENET_MEAN[0]) / IMAGENET_STD[0]).abs() < 1e-5, "h = 4w stays on the normal path");
    }

    #[test]
    fn the_triangle_filter_antialiases_and_follows_ramps() {
        // an alternating pattern averages to mid-grey only if the support widens with the scale
        let w = 64;
        let row: Vec<u8> = (0..w * 3).map(|i| if (i / 3) % 2 == 0 { 0 } else { 254 }).collect();
        let img: Vec<u8> = row.iter().cloned().cycle().take(w * 8 * 3).collect();
        let out = preprocess(&img, w, 8, 8).unwrap();
        let mid = 127.0 / 255.0 * 2.0 - 1.0;
        for v in &out[8..56] {
            assert!((v - mid).abs() < 0.05, "{v}");
        }

        // a symmetric kernel reproduces a linear ramp away from the edges
        let ramp: Vec<u8> = (0..64 * 8).flat_map(|i| [(i % 64) as u8 * 4; 3]).collect();
        let out = preprocess(&ramp, 64, 8, 16).unwrap();
        for ox in 2..14 {
            let centre = (ox as f32 + 0.5) * 4.0 - 0.5;
            let want = (centre * 4.0).round() / 255.0 * 2.0 - 1.0;
            assert!((out[ox] - want).abs() < 0.02, "x {ox}: {} vs {want}", out[ox]);
        }
    }

    #[test]
    fn alpha_follows_the_logits() {
        let logits: Vec<f32> = (0..16).map(|i| if i % 4 < 2 { 10.0 } else { -10.0 }).collect();
        let a = alpha(&logits, 4, 8, 2);
        assert!(a[0] > 0.99 && a[7] < 0.01);
        assert!(alpha(&[], 4, 3, 3).iter().all(|v| *v == 0.0));
    }
}
