//! Fine texture for Content-Aware fills (issue #1987).
//!
//! A content-aware fill comes out smoother than the photo around it: a network sees the photo at its own 512 × 512 size
//! and its pixels are laid back at full resolution, and the stand-in membrane fill has no texture at all. Adding white
//! sensor noise afterwards ([`lcc_genfill::noise`]) brings back grain, but not texture at the scale of skin pores, so
//! every removal on skin showed as a smooth disc.
//!
//! [`restore`] measures the fine detail of the surroundings and of the fill. Where the fill has less, it takes the
//! detail layer of a whole patch of the surroundings, the hole's own shape moved to where it lies clear of the hole
//! (frequency separation, as Heal does), scales it so that the fill's detail matches the surroundings', and adds it to
//! the fill, fading in from the hole's edge. Detail is a ratio of luminance to its blur, so it follows the fill's own
//! brightness and carries no colour of the place it came from.
//!
//! Every size is relative to the spot's radius, so a preview and an export take the patch from the same place.

use lcc_raster::Plane;

/// The least a luminance counts as in the detail ratio (linear light).
const FLOOR: f32 = 1.0 / 1024.0;
/// Fewest pixels the surroundings' or the fill's detail is measured from.
const MIN_PIXELS: usize = 16;
/// Where the fill already has this share of the surroundings' detail energy, it is left as it is.
const ENOUGH: f32 = 0.9;
/// Detail energy (mean square of the ratio) under which surroundings count as having no texture to give: 0.1 %.
const MIN_DETAIL: f32 = 1e-6;
/// Most fine detail (RMS of the ratio) surroundings may have and still count as texture: skin pores, fabric, fine
/// grain are a few percent. More is structure (edges, stripes, foliage) that a patch moved into the hole would carry in
/// as pieces, so the fill is left as the network made it.
const MAX_TEXTURE_RMS: f32 = 0.1;
/// Most the donor patch's detail is scaled by.
const MAX_GAIN: f32 = 2.0;
/// The share of the hole's pixels whose donor may lie in or beside the hole, or past the box (they get no detail).
const MAX_BLOCKED: f32 = 0.02;
/// Directions the donor patch is looked for in.
const DIRECTIONS: usize = 16;

/// The blur (pixels) that splits a spot of radius `r` into its smooth tone and its fine detail.
pub fn detail_sigma(r: f32) -> f32 {
    (r * 0.15).max(1.0)
}

fn luma(p: [f32; 3]) -> f32 {
    let v = 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Grow `mask` (`bw` wide) by `k` pixels.
fn grow(mask: &[bool], bw: usize, bh: usize, k: usize) -> Vec<bool> {
    if k == 0 { mask.to_vec() } else { lcc_inpaint::dilate(bw, bh, mask, k) }
}

/// Fine detail of `lum` (luminance / its blur − 1), the blur taken over the pixels `from` alone (normalized
/// convolution), so that what lies outside them (a blemish under the hole) does not reach the detail beside it. 0
/// where no pixel of `from` is in reach.
fn detail(lum: &[f32], from: &[bool], bw: usize, bh: usize, sigma: f32) -> Vec<f32> {
    let weight: Vec<f32> = from.iter().map(|f| if *f { 1.0 } else { 0.0 }).collect();
    let masked: Vec<f32> = lum.iter().zip(&weight).map(|(l, w)| l * w).collect();
    let sum = lcc_raster::blur::gaussian(&Plane { width: bw, height: bh, data: masked }, sigma);
    let wts = lcc_raster::blur::gaussian(&Plane { width: bw, height: bh, data: weight }, sigma);
    lum.iter()
        .zip(&sum.data)
        .zip(&wts.data)
        .zip(from)
        .map(|(((l, s), w), f)| {
            if !*f || *w < 1e-3 {
                return 0.0;
            }
            let d = (l + FLOOR) / (s / w + FLOOR) - 1.0;
            if d.is_finite() { d.clamp(-1.0, 1.0) } else { 0.0 }
        })
        .collect()
}

/// Mean square of `d` over the pixels marked in `at`; `None` with fewer than [`MIN_PIXELS`].
fn energy(d: &[f32], at: &[bool]) -> Option<f32> {
    let (mut sum, mut n) = (0.0f64, 0usize);
    for (v, a) in d.iter().zip(at) {
        if *a {
            sum += f64::from(*v * *v);
            n += 1;
        }
    }
    (n >= MIN_PIXELS).then_some((sum / n as f64) as f32)
}

/// The donor: the offset of a patch the hole's shape lies clear of the hole at, and its detail energy.
struct Donor {
    dx: isize,
    dy: isize,
    energy: f32,
}

/// The patch of the surroundings whose detail suits the hole best: clear of `blocked` (the hole and a margin around it)
/// and inside the box, with detail energy nearest the surroundings' `want`, and near the hole.
fn find_donor(holes: &[usize], blocked: &[bool], tex: &[f32], bw: usize, bh: usize, r: f32, want: f32) -> Option<Donor> {
    let allowed = (holes.len() as f32 * MAX_BLOCKED) as usize;
    let step = (r * 0.25).max(1.0);
    let mut best: Option<(f32, Donor)> = None;
    for k in 0..=14 {
        let dist = r * 0.5 + step * k as f32;
        for a in 0..DIRECTIONS {
            let t = a as f32 / DIRECTIONS as f32 * std::f32::consts::TAU;
            let (dx, dy) = ((dist * t.cos()).round() as isize, (dist * t.sin()).round() as isize);
            if dx == 0 && dy == 0 {
                continue;
            }
            let (mut misses, mut sum, mut n) = (0usize, 0.0f64, 0usize);
            for &i in holes {
                let (x, y) = ((i % bw) as isize + dx, (i / bw) as isize + dy);
                let at = (x >= 0 && y >= 0 && (x as usize) < bw && (y as usize) < bh).then(|| y as usize * bw + x as usize);
                match at.filter(|j| !blocked.get(*j).copied().unwrap_or(true)) {
                    Some(j) => {
                        let v = tex.get(j).copied().unwrap_or(0.0);
                        sum += f64::from(v * v);
                        n += 1;
                    }
                    None => {
                        misses += 1;
                        if misses > allowed {
                            break;
                        }
                    }
                }
            }
            if misses > allowed || n < MIN_PIXELS {
                continue;
            }
            let e = (sum / n as f64) as f32;
            if !(e > 0.0 && e.is_finite()) {
                continue;
            }
            // detail like the surroundings' first, then nearness
            let score = (e / want).ln().abs() + 0.05 * dist / r;
            if best.as_ref().is_none_or(|(s, _)| score < *s) {
                best = Some((score, Donor { dx, dy, energy: e }));
            }
        }
    }
    best.map(|(_, d)| d)
}

/// Give the fill `filled` (a `bw × bh` box whose pixels under `hole` were rebuilt) the fine detail of the photo `tgt`
/// around it, for a spot of radius `r` pixels. Pixels outside `hole` are left alone; mismatched sizes change nothing.
pub fn restore(tgt: &[[f32; 3]], filled: &mut [[f32; 3]], hole: &[bool], bw: usize, bh: usize, r: f32) {
    let n = bw.saturating_mul(bh);
    if n == 0 || tgt.len() != n || filled.len() != n || hole.len() != n {
        return;
    }
    let r = if r.is_finite() { r.clamp(1.0, 1.0e5) } else { return };
    let sigma = detail_sigma(r);
    let margin = (2.0 * sigma).ceil() as usize + 1;
    let blocked = grow(hole, bw, bh, margin);
    let near = grow(hole, bw, bh, (r.ceil() as usize).max(4) + margin);
    let ring: Vec<bool> = near.iter().zip(&blocked).map(|(n, b)| *n && !*b).collect();
    let outside: Vec<bool> = hole.iter().map(|h| !h).collect();
    let deep: Vec<bool> = grow(&outside, bw, bh, margin).iter().zip(hole).map(|(o, h)| *h && !*o).collect();

    let tex = detail(&tgt.iter().map(|p| luma(*p)).collect::<Vec<_>>(), &outside, bw, bh, sigma);
    let own = detail(&filled.iter().map(|p| luma(*p)).collect::<Vec<_>>(), &vec![true; n], bw, bh, sigma);
    let Some(want) = energy(&tex, &ring) else { return };
    let have = energy(&own, &deep).or_else(|| energy(&own, hole)).unwrap_or(0.0);
    if !(want > MIN_DETAIL && want.is_finite()) || want.sqrt() > MAX_TEXTURE_RMS || have >= ENOUGH * want {
        return;
    }
    let holes: Vec<usize> = hole.iter().enumerate().filter(|(_, h)| **h).map(|(i, _)| i).collect();
    let Some(donor) = find_donor(&holes, &blocked, &tex, bw, bh, r, want) else { return };
    let gain = ((want - have) / donor.energy).sqrt().min(MAX_GAIN);
    if !gain.is_finite() || gain <= 0.0 {
        return;
    }
    // fades in from the hole's edge over about a detail blur
    let inside = Plane { width: bw, height: bh, data: hole.iter().map(|h| if *h { 1.0 } else { 0.0 }).collect() };
    let fade = lcc_raster::blur::gaussian(&inside, (sigma * 0.5).max(0.75));
    let spread = donor.energy.sqrt();
    for &i in &holes {
        let (x, y) = ((i % bw) as isize + donor.dx, (i / bw) as isize + donor.dy);
        if x < 0 || y < 0 || x as usize >= bw || y as usize >= bh {
            continue;
        }
        let j = y as usize * bw + x as usize;
        if blocked.get(j).copied().unwrap_or(true) {
            continue;
        }
        let w = ((fade.data.get(i).copied().unwrap_or(0.0) - 0.5) * 2.0).clamp(0.0, 1.0);
        // a single dark pore or bright speck in the patch is kept, nothing past three times the patch's RMS
        let d = tex.get(j).copied().unwrap_or(0.0).clamp(-3.0 * spread, 3.0 * spread);
        let f = (1.0 + gain * w * d).clamp(0.25, 4.0);
        if let Some(p) = filled.get_mut(i) {
            *p = p.map(|c| if c.is_finite() { (c.max(0.0) + FLOOR) * f - FLOOR } else { c }.max(0.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pore-like texture: a hash noise blurred a little, around 1.
    fn pores(w: usize, h: usize, amount: f32) -> Vec<f32> {
        let raw: Vec<f32> = (0..w * h)
            .map(|i| {
                let v = (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                (v >> 40) as f32 / (1u64 << 24) as f32 - 0.5
            })
            .collect();
        let b = lcc_raster::blur::gaussian(&Plane { width: w, height: h, data: raw }, 1.0);
        let sd = (b.data.iter().map(|v| v * v).sum::<f32>() / b.data.len() as f32).sqrt().max(1e-6);
        b.data.iter().map(|v| 1.0 + amount * v / sd).collect()
    }

    #[test]
    fn a_smooth_fill_gets_the_surroundings_detail() {
        let (w, h) = (120, 120);
        let tex = pores(w, h, 0.06);
        let tgt: Vec<[f32; 3]> = tex.iter().map(|t| [0.4 * t, 0.3 * t, 0.25 * t]).collect();
        let hole: Vec<bool> = (0..w * h).map(|i| ((i % w) as f32 - 60.0).hypot((i / w) as f32 - 60.0) < 14.0).collect();
        let mut filled: Vec<[f32; 3]> = tgt.iter().zip(&hole).map(|(p, h)| if *h { [0.4, 0.3, 0.25] } else { *p }).collect();
        restore(&tgt, &mut filled, &hole, w, h, 12.0);
        let spread = |at: &dyn Fn(usize) -> bool, img: &[[f32; 3]]| {
            let v: Vec<f32> = (0..w * h).filter(|i| at(*i)).map(|i| luma(img[i])).collect();
            let m = v.iter().sum::<f32>() / v.len() as f32;
            (v.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / v.len() as f32).sqrt() / m
        };
        let centre = |i: usize| ((i % w) as f32 - 60.0).hypot((i / w) as f32 - 60.0) < 9.0;
        let around = |i: usize| (20.0..30.0).contains(&((i % w) as f32 - 60.0).hypot((i / w) as f32 - 60.0));
        let (a, b) = (spread(&centre, &filled), spread(&around, &tgt));
        assert!(a > 0.75 * b && a < 1.25 * b, "fill {a} vs surroundings {b}");
        // outside the hole nothing changed
        assert!(filled.iter().zip(&tgt).zip(&hole).all(|((f, t), h)| *h || f == t));
    }

    #[test]
    fn a_fill_with_detail_already_or_flat_surroundings_is_left_alone() {
        let (w, h) = (80, 80);
        let tex = pores(w, h, 0.06);
        let tgt: Vec<[f32; 3]> = tex.iter().map(|t| [0.4 * t; 3]).collect();
        let hole: Vec<bool> = (0..w * h).map(|i| ((i % w) as f32 - 40.0).hypot((i / w) as f32 - 40.0) < 8.0).collect();
        let mut same = tgt.clone();
        restore(&tgt, &mut same, &hole, w, h, 7.0);
        assert_eq!(same, tgt);
        let flat = vec![[0.3f32; 3]; w * h];
        let mut out = flat.clone();
        restore(&flat, &mut out, &hole, w, h, 7.0);
        assert_eq!(out, flat);
    }

    #[test]
    fn hostile_inputs_do_not_panic() {
        let hole = vec![true; 16];
        let mut f = vec![[0.5f32; 3]; 16];
        restore(&[[0.5; 3]; 16], &mut f, &hole, 4, 4, 2.0);
        restore(&[[0.5; 3]; 15], &mut f, &hole, 4, 4, 2.0);
        restore(&[[0.5; 3]; 16], &mut f, &hole, usize::MAX, 2, 2.0);
        for r in [f32::NAN, f32::INFINITY, -1.0, 0.0, 1.0e9] {
            restore(&[[0.5; 3]; 16], &mut f, &[false; 16], 4, 4, r);
        }
        let mut weird = vec![[f32::NAN, f32::INFINITY, -1.0]; 64 * 64];
        let tgt: Vec<[f32; 3]> = (0..64 * 64).map(|i| if i % 7 == 0 { [f32::NAN; 3] } else { [(i % 13) as f32 * 0.05; 3] }).collect();
        let hole: Vec<bool> = (0..64 * 64).map(|i| (20..40).contains(&(i % 64)) && (20..40).contains(&(i / 64))).collect();
        restore(&tgt, &mut weird, &hole, 64, 64, 6.0);
    }
}
