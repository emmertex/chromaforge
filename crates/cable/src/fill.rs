//! Removing the line: a smooth membrane across the thin hole, then the photo's own grain put back. The grain is taken
//! from pixels beside the line (offset across it) where the smooth tone is closest to the membrane's, so the filled
//! line keeps the noise of the sky and the texture of bokeh around it.

use crate::detect::{kernels, sep};
use crate::{Cable, resample, size_ok};

/// The hole for `cables`: a disc of `1.25 × half_width + margin` pixels (a line's soft edge reaches past its half width) along each centre line.
pub fn hole_mask(w: usize, h: usize, cables: &[Cable], margin: f32) -> Vec<bool> {
    let mut hole = vec![false; w.saturating_mul(h)];
    if w == 0 || h == 0 {
        return hole;
    }
    for c in cables {
        let r = (c.half_width * 1.25 + margin.max(0.0)).max(0.5);
        if !r.is_finite() {
            continue;
        }
        let ri = r.ceil() as isize;
        for p in resample(&c.points, 0.5) {
            let (cx, cy) = (p.0.floor() as isize, p.1.floor() as isize);
            for dy in -ri..=ri {
                for dx in -ri..=ri {
                    let (x, y) = (cx + dx, cy + dy);
                    if x < 0 || y < 0 || x >= w as isize || y >= h as isize {
                        continue;
                    }
                    let d = ((x as f32 + 0.5 - p.0).powi(2) + (y as f32 + 0.5 - p.1).powi(2)).sqrt();
                    if d <= r
                        && let Some(v) = hole.get_mut(y as usize * w + x as usize)
                    {
                        *v = true;
                    }
                }
            }
        }
    }
    hole
}

fn hash(x: u32, y: u32, seed: u64) -> u32 {
    let mut h = (u64::from(x) << 32 | u64::from(y)) ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    h ^= h >> 31;
    h = h.wrapping_mul(0x7fb5_d329_728e_a185);
    h ^= h >> 27;
    h = h.wrapping_mul(0x81da_def4_bc2d_d3b5);
    (h >> 32) as u32
}

/// `rgb` (interleaved linear light, `w × h × 3`) with the `hole` rebuilt. A buffer or mask of the wrong size comes
/// back unchanged.
pub fn fill(w: usize, h: usize, rgb: &[f32], hole: &[bool], seed: u64) -> Vec<f32> {
    if !size_ok(w, h, hole.len()) || Some(rgb.len()) != hole.len().checked_mul(3) || !hole.iter().any(|b| *b) {
        return rgb.to_vec();
    }
    // the square root of linear light, as the content-aware fill uses (differences closer to how they are seen)
    let v: Vec<f32> = rgb.iter().map(|c| if c.is_finite() { c.max(0.0).sqrt() } else { 0.0 }).collect();
    // one pixel more than drawn: the edge of the line never shows
    let drawn = hole;
    let hole = lcc_inpaint::dilate(w, h, hole, 1);
    let base = lcc_inpaint::membrane_fill(w, h, 3, &v, &hole);
    // the smooth tone beside the line (a blur that leaves the hole out), and the grain left over after it
    let (g, _, _) = kernels(1.6);
    let n = hole.len();
    let mut known = vec![0.0f32; n * 3];
    let mut weight = vec![0.0f32; n];
    for i in 0..n {
        if !hole[i] {
            weight[i] = 1.0;
            for c in 0..3 {
                known[i * 3 + c] = v[i * 3 + c];
            }
        }
    }
    let wb = sep(w, h, &weight, &g, &g);
    let mut low = vec![0.0f32; n * 3];
    for c in 0..3 {
        let plane: Vec<f32> = (0..n).map(|i| known[i * 3 + c]).collect();
        let b = sep(w, h, &plane, &g, &g);
        for i in 0..n {
            low[i * 3 + c] = if wb[i] > 1e-3 { b[i] / wb[i] } else { base[i * 3 + c] };
        }
    }
    // where a donor may not come from: the hole and the pixels right beside it
    let near = lcc_inpaint::dilate(w, h, &hole, 3);
    let mut out = base.clone();
    // grain is taken from as far as the line is thick, so a rope has donors clear of it and a hair has them close
    let thick = thickness(w, h, drawn).max(3.0);
    let dist: Vec<f32> = [1.25f32, 2.0, 3.0, 4.25, 6.0].iter().map(|f| f * thick).collect();
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if !hole[i] {
                continue;
            }
            // one choice of where to start per 3 × 3 cell: neighbouring pixels draw their grain from the same place
            let hsh = hash((x / 3) as u32, (y / 3) as u32, seed);
            let (mut best, mut best_d) = (None, f32::MAX);
            for k in 0..40u32 {
                let a = (k + hsh % 40) % 40;
                let ang = (a % 8) as f32 * std::f32::consts::FRAC_PI_4 + (hsh >> 8) as f32 * 1e-9;
                let r = dist.get((a / 8) as usize).copied().unwrap_or(8.0);
                let (qx, qy) = ((x as f32 + ang.cos() * r).round() as isize, (y as f32 + ang.sin() * r).round() as isize);
                if qx < 0 || qy < 0 || qx >= w as isize || qy >= h as isize {
                    continue;
                }
                let q = qy as usize * w + qx as usize;
                if near[q] {
                    continue;
                }
                let d: f32 = (0..3).map(|c| (low[q * 3 + c] - base[i * 3 + c]).powi(2)).sum();
                if d < best_d {
                    best_d = d;
                    best = Some(q);
                }
            }
            if let Some(q) = best {
                for c in 0..3 {
                    out[i * 3 + c] = base[i * 3 + c] + (v[q * 3 + c] - low[q * 3 + c]);
                }
            }
        }
    }
    let mut res = rgb.to_vec();
    for i in 0..n {
        if drawn.get(i).copied().unwrap_or(false) {
            for c in 0..3 {
                let s = out[i * 3 + c].max(0.0);
                res[i * 3 + c] = s * s;
            }
        }
    }
    res
}

/// How thick the hole is across: the 80th percentile, over its pixels, of the shorter of the horizontal and vertical
/// runs through each. (A thin line, drawn at any angle, comes out close to its width.)
fn thickness(w: usize, h: usize, hole: &[bool]) -> f32 {
    let mut rx = vec![0u32; hole.len()];
    let mut ry = vec![0u32; hole.len()];
    for y in 0..h {
        let mut x = 0;
        while x < w {
            if hole.get(y * w + x).copied().unwrap_or(false) {
                let s = x;
                while x < w && hole.get(y * w + x).copied().unwrap_or(false) {
                    x += 1;
                }
                for xx in s..x {
                    if let Some(v) = rx.get_mut(y * w + xx) {
                        *v = (x - s) as u32;
                    }
                }
            } else {
                x += 1;
            }
        }
    }
    for x in 0..w {
        let mut y = 0;
        while y < h {
            if hole.get(y * w + x).copied().unwrap_or(false) {
                let s = y;
                while y < h && hole.get(y * w + x).copied().unwrap_or(false) {
                    y += 1;
                }
                for yy in s..y {
                    if let Some(v) = ry.get_mut(yy * w + x) {
                        *v = (y - s) as u32;
                    }
                }
            } else {
                y += 1;
            }
        }
    }
    let mut m: Vec<u32> = (0..hole.len())
        .filter(|i| hole.get(*i).copied().unwrap_or(false))
        .map(|i| rx.get(i).copied().unwrap_or(0).min(ry.get(i).copied().unwrap_or(0)))
        .collect();
    if m.is_empty() {
        return 0.0;
    }
    let k = (m.len() * 4 / 5).min(m.len() - 1);
    let (_, v, _) = m.select_nth_unstable(k);
    *v as f32
}
