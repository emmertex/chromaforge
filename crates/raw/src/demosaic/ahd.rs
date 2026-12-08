//! Adaptive Homogeneity-Directed demosaicing (K. Hirakawa, T. W. Parks, "Adaptive homogeneity-directed
//! demosaicing algorithm", IEEE Trans. Image Processing 14(3), 2005), implemented from the paper:
//!
//! 1. Interpolate green horizontally and vertically (5-tap filter [−¼ ½ ½ ½ −¼] across the missing site,
//!    clamped to the two adjacent greens), giving two candidate green planes.
//! 2. Complete each candidate with red/blue by colour-difference (C − G) interpolation.
//! 3. Convert both candidates to CIELab and measure, per pixel, how many of its 4 neighbours lie within the
//!    adaptive luminance / chrominance tolerances (ε_L, ε_C from the paper) — the homogeneity.
//! 4. Sum homogeneity over a 3×3 window and pick the more homogeneous candidate (average on ties).
//!
//! Work is done in overlapping tiles (bounded memory, rayon-parallel), one band of tiles at a time written
//! straight into the output. Each step runs only where the tile's output depends on it: the choice reads the
//! homogeneity 1 pixel around the tile, which reads Lab 2 pixels around, the candidates read the greens 3
//! pixels around, and those read the mosaic 5 pixels around, inside the `MARGIN`.

use super::Mosaic;
use crate::Rgb32f;
use rayon::prelude::*;

const TILE: usize = 128;
/// Rows and columns of the mosaic a tile reads around itself (the depth of the whole chain: see above). The GPU
/// kernels (`lcc-gpu`: `demosaic.rs`, `wgsl/demosaic.wgsl`) pad their strips by this much and must agree; a test
/// there compares them with it.
pub const AHD_MARGIN: usize = 6;
use AHD_MARGIN as MARGIN;

// The homogeneity metric's CIELab, copied literal for literal into `lcc-gpu/src/wgsl/demosaic.wgsl` (a test in
// `lcc-gpu` reads that source and compares): linear camera RGB read as sRGB / D65 primaries.
/// Rows of the linear RGB → XYZ matrix (sRGB primaries, D65).
pub const AHD_LAB_MATRIX: [[f32; 3]; 3] = [[0.4124, 0.3576, 0.1805], [0.2126, 0.7152, 0.0722], [0.0193, 0.1192, 0.9505]];
/// The D65 white point's X and Z (its Y is 1).
pub const AHD_LAB_WHITE_X: f32 = 0.95047;
pub const AHD_LAB_WHITE_Z: f32 = 1.08883;
/// CIELab's threshold `ε` of the cube-root branch, the slope `κ/116` of its linear branch below it, and that
/// branch's offset `16 / 116` (numerator and denominator, which `L = 116 f(Y) − 16` shares).
pub const AHD_LAB_EPSILON: f32 = 0.008856;
pub const AHD_LAB_KAPPA: f32 = 7.787;
pub const AHD_LAB_OFFSET_NUM: f32 = 16.0;
pub const AHD_LAB_OFFSET_DEN: f32 = 116.0;
/// The scales of `a = 500 (f(X) − f(Y))` and `b = 200 (f(Y) − f(Z))`.
pub const AHD_LAB_A_SCALE: f32 = 500.0;
pub const AHD_LAB_B_SCALE: f32 = 200.0;
/// A value past this has no meaning to the metric and is clamped (keeps the cube root's bit trick in range).
pub const AHD_LAB_CLAMP_MAX: f32 = 1.0e30;
/// The integer added to a third of a float's bits to start the cube root: a third of the exponent bias, `bits(1.0)`
/// being 0x3f80_0000 (so that 1 starts at 1).
pub const AHD_CUBE_ROOT_BIAS: u32 = 0x3f80_0000 / 3 * 2;

pub(crate) fn ahd(m: &Mosaic) -> Rgb32f {
    let (w, h) = (m.w, m.h);
    let mut out = Rgb32f::new(w, h);
    if w == 0 || h == 0 {
        return out;
    }
    // one row of tiles per task, its tiles in parallel too, written straight into the picture
    out.data.par_chunks_mut((w * TILE).max(1)).enumerate().for_each(|(ty, band)| {
        let (y0, th) = (ty * TILE, band.len() / w.max(1));
        let tiles: Vec<(usize, usize, Vec<[f32; 3]>)> = (0..w.div_ceil(TILE))
            .into_par_iter()
            .map(|tx| {
                let (x0, tw) = (tx * TILE, TILE.min(w - tx * TILE));
                (x0, tw, tile(m, x0, y0, tw, th))
            })
            .collect();
        for (x0, tw, px) in tiles {
            for (row, src) in band.chunks_exact_mut(w).zip(px.chunks_exact(tw)) {
                row[x0..x0 + tw].copy_from_slice(src);
            }
        }
    });
    out
}

/// Linear camera RGB (treated as sRGB/D65 primaries for the homogeneity metric only) → CIELab.
#[inline]
fn lab(p: [f32; 3]) -> [f32; 3] {
    let row = |r: [f32; 3]| r[0] * p[0] + r[1] * p[1] + r[2] * p[2];
    let [mx, my, mz] = AHD_LAB_MATRIX;
    let x = row(mx) / AHD_LAB_WHITE_X;
    let y = row(my);
    let z = row(mz) / AHD_LAB_WHITE_Z;
    // all three without a branch, so they run side by side (a value past 1e30 has no meaning here)
    let [fx, fy, fz] = [x, y, z].map(|t| {
        let root = cube_root(t.clamp(AHD_LAB_EPSILON, AHD_LAB_CLAMP_MAX));
        if t > AHD_LAB_EPSILON { root } else { AHD_LAB_KAPPA * t + AHD_LAB_OFFSET_NUM / AHD_LAB_OFFSET_DEN }
    });
    [AHD_LAB_OFFSET_DEN * fy - AHD_LAB_OFFSET_NUM, AHD_LAB_A_SCALE * (fx - fy), AHD_LAB_B_SCALE * (fy - fz)]
}

/// The cube root of a positive, finite `t`, within three units in the last place: a third of its exponent read
/// straight from its bits (`bits(1.0)` keeps 1 at 1), then two of Halley's steps, each of which cubes the relative
/// error. The library `cbrt` was the most expensive call of the whole demosaic.
#[inline]
fn cube_root(t: f32) -> f32 {
    let mut y = f32::from_bits(t.to_bits() / 3 + AHD_CUBE_ROOT_BIAS);
    for _ in 0..2 {
        let y3 = y * y * y;
        y *= (y3 + 2.0 * t) / (2.0 * y3 + t);
    }
    y
}

fn tile(m: &Mosaic, x0: usize, y0: usize, tw: usize, th: usize) -> Vec<[f32; 3]> {
    let (bw, bh) = (tw + 2 * MARGIN, th + 2 * MARGIN);
    let n = bw * bh;
    let (ox, oy) = (x0 as isize - MARGIN as isize, y0 as isize - MARGIN as isize);
    let mut mos = vec![0f32; n];
    let mut col = vec![0u8; n];
    for (y, (mrow, crow)) in mos.chunks_exact_mut(bw).zip(col.chunks_exact_mut(bw)).enumerate() {
        let ry = super::reflect(oy + y as isize, m.h);
        if ox >= 0 && ox as usize + bw <= m.w {
            // inside the image: the row as it is, and its colours repeating with the pattern
            let x0 = ry * m.w + ox as usize;
            mrow.copy_from_slice(&m.data[x0..x0 + bw]);
            let period: Vec<u8> = (0..m.cfa.width).map(|k| m.cfa.color_at(ox as usize + k, ry)).collect();
            for (c, &p) in crow.iter_mut().zip(period.iter().cycle()) {
                *c = p;
            }
        } else {
            for x in 0..bw {
                mrow[x] = m.get(ox + x as isize, oy + y as isize);
                crow[x] = m.color(ox + x as isize, oy + y as isize);
            }
        }
    }
    // flat indices of the pixels `d` or more from the buffer's edge, row by row
    let inner = |d: usize| (d..bh - d).flat_map(move |y| y * bw + d..y * bw + bw - d);
    // 1. directional greens
    let mut gh = vec![0f32; n];
    let mut gv = vec![0f32; n];
    for i in inner(MARGIN - 3) {
        let c = mos[i];
        if col[i] == 1 {
            gh[i] = c;
            gv[i] = c;
            continue;
        }
        let (l, r) = (mos[i - 1], mos[i + 1]);
        gh[i] = super::clamp_between(super::hamilton_adams(l, r, c, mos[i - 2], mos[i + 2]), l, r);
        let (u, d) = (mos[i - bw], mos[i + bw]);
        gv[i] = super::clamp_between(super::hamilton_adams(u, d, c, mos[i - 2 * bw], mos[i + 2 * bw]), u, d);
    }
    // 2. full candidates, and 3. their Lab
    // (`p` with channel `c` set to `v`, in registers: writing channels through an index and reading the pixel
    // back for its Lab stalled on store forwarding)
    let set = |p: [f32; 3], c: u8, v: f32| [if c == 0 { v } else { p[0] }, if c == 1 { v } else { p[1] }, if c >= 2 { v } else { p[2] }];
    let complete = |g: &[f32]| -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
        let mut rgb = vec![[0f32; 3]; n];
        let mut lab_of = vec![[0f32; 3]; n];
        for i in inner(MARGIN - 2) {
            let own = col[i];
            let gvv = g[i];
            let d = |j: usize| mos[j] - g[j];
            let p = if own == 1 {
                let p = set([0.0, gvv, 0.0], col[i + 1], gvv + (d(i - 1) + d(i + 1)) * 0.5);
                set(p, col[i + bw], gvv + (d(i - bw) + d(i + bw)) * 0.5)
            } else {
                let p = set([0.0, gvv, 0.0], own, mos[i]);
                set(p, 2 - own, gvv + (d(i - bw - 1) + d(i - bw + 1) + d(i + bw - 1) + d(i + bw + 1)) * 0.25)
            };
            rgb[i] = p;
            lab_of[i] = lab(p);
        }
        (rgb, lab_of)
    };
    let (rh, lh) = complete(&gh);
    let (rv, lv) = complete(&gv);
    // homogeneity
    let dl = |a: &[f32; 3], b: &[f32; 3]| (a[0] - b[0]).abs();
    let dc = |a: &[f32; 3], b: &[f32; 3]| (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2);
    let mut hh = vec![0u8; n];
    let mut hv = vec![0u8; n];
    for i in inner(MARGIN - 1) {
        // left, right, up, down
        let (l, r, u, d) = (i - 1, i + 1, i - bw, i + bw);
        let (a, b) = (lh[i], lv[i]);
        let dlh = [dl(&a, &lh[l]), dl(&a, &lh[r]), dl(&a, &lh[u]), dl(&a, &lh[d])];
        let dch = [dc(&a, &lh[l]), dc(&a, &lh[r]), dc(&a, &lh[u]), dc(&a, &lh[d])];
        let dlv = [dl(&b, &lv[l]), dl(&b, &lv[r]), dl(&b, &lv[u]), dl(&b, &lv[d])];
        let dcv = [dc(&b, &lv[l]), dc(&b, &lv[r]), dc(&b, &lv[u]), dc(&b, &lv[d])];
        let eps_l = dlh[0].max(dlh[1]).min(dlv[2].max(dlv[3]));
        let eps_c = dch[0].max(dch[1]).min(dcv[2].max(dcv[3]));
        hh[i] = (0..4).map(|k| u8::from(dlh[k] <= eps_l && dch[k] <= eps_c)).sum();
        hv[i] = (0..4).map(|k| u8::from(dlv[k] <= eps_l && dcv[k] <= eps_c)).sum();
    }
    // 4. choose
    let mut out = Vec::with_capacity(tw * th);
    for i in inner(MARGIN) {
        let (mut sh, mut sv) = (0u32, 0u32);
        for j in [i - bw - 1, i - bw, i - bw + 1, i - 1, i, i + 1, i + bw - 1, i + bw, i + bw + 1] {
            sh += hh[j] as u32;
            sv += hv[j] as u32;
        }
        out.push(if sh > sv {
            rh[i]
        } else if sv > sh {
            rv[i]
        } else {
            [(rh[i][0] + rv[i][0]) * 0.5, (rh[i][1] + rv[i][1]) * 0.5, (rh[i][2] + rv[i][2]) * 0.5]
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{AHD_LAB_CLAMP_MAX, AHD_LAB_EPSILON, cube_root};

    /// Within three units in the last place of the true cube root, over the whole range the Lab conversion uses
    /// it for (every 997th float from its threshold up to 1e30).
    #[test]
    fn cube_root_is_float_precise() {
        let (lo, hi) = (AHD_LAB_EPSILON.to_bits(), AHD_LAB_CLAMP_MAX.to_bits());
        for bits in (lo..hi).step_by(997) {
            let t = f32::from_bits(bits);
            let want = f64::from(t).cbrt();
            let got = f64::from(cube_root(t));
            let near = want as f32;
            let ulp = f64::from(f32::from_bits(near.to_bits() + 1)) - f64::from(near);
            assert!((got - want).abs() <= 3.0 * ulp, "{t}: {got} vs {want}");
        }
        assert_eq!(cube_root(1.0), 1.0);
        assert_eq!(cube_root(8.0), 2.0);
    }
}
