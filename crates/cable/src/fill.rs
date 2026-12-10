//! Line removal: a smooth membrane across the thin hole, then the photo's own grain put back. Grain comes from pixels
//! beside the line (offset across it) whose smooth tone is closest to the membrane's, so the fill keeps the sky's
//! noise and bokeh texture.

use crate::detect::{kernels, sep};
use crate::{Cable, resample, size_ok};

/// Hole for `cables`: a disc of `1.25 × half_width + margin` pixels (the soft edge reaches past half width) along each
/// centre line.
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

/// `rgb` (interleaved linear light, `w × h × 3`) with `hole` rebuilt; a wrong-size buffer or mask comes back unchanged.
pub fn fill(w: usize, h: usize, rgb: &[f32], hole: &[bool], seed: u64) -> Vec<f32> {
    if !size_ok(w, h, hole.len()) || Some(rgb.len()) != hole.len().checked_mul(3) || !hole.iter().any(|b| *b) {
        return rgb.to_vec();
    }
    // sqrt of linear light, as content-aware fill (differences closer to perception)
    let v: Vec<f32> = rgb.iter().map(|c| if c.is_finite() { c.max(0.0).sqrt() } else { 0.0 }).collect();
    // one pixel beyond drawn: the line edge never shows
    let drawn = hole;
    let hole = lcc_inpaint::dilate(w, h, hole, 1);
    let base = lcc_inpaint::membrane_fill(w, h, 3, &v, &hole);
    // smooth tone beside the line (blur excluding the hole) and the grain left after it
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
    // no donors from the hole and its immediate neighbours
    let near = lcc_inpaint::dilate(w, h, &hole, 3);
    let mut out = base.clone();
    // donor distance scales with line thickness: ropes get donors clear of them, hairs close ones
    let thick = thickness(w, h, drawn).max(3.0);
    let dist: Vec<f32> = [1.25f32, 2.0, 3.0, 4.25, 6.0].iter().map(|f| f * thick).collect();
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            if !hole[i] {
                continue;
            }
            // one start choice per 3 × 3 cell: neighbours draw grain from the same place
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

/// Hole thickness across: 80th percentile over its pixels of the shorter of horizontal/vertical runs (a thin line at
/// any angle comes out near its width).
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
