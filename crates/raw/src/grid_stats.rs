//! Grid statistics shared by the flat-field fit ([`crate::flatfield`]), vignetting calibration
//! ([`crate::vignetting_calibration`]) and its plausibility check ([`crate::vignetting_plausibility`]): odd-reflection
//! padding, the 3 × 3 median, the separable Gaussian and the trimmed mean. Before review pass 20261207-99c6 each of the
//! three files held its own copy, and the copies had drifted (a one-point axis was guarded in two of them, a mirrored
//! index was clamped in one, the trim fraction, its cap and the empty-input result differed). The rule is now in one
//! place; what legitimately differs between callers is an argument (`sigma`, `trim`, `empty`), not a private variant.
//!
//! A grid is `cols × rows`, row-major, in `f64`. Every function returns a value for any size, including empty and
//! one-point axes, and for a slice that doesn't hold `cols × rows` values (the missing ones read as 0).
//!
//! Sources: own design (odd reflection continues a slope, so a ramp stays a ramp at the edges and corners).

/// Value of a `cols × rows` grid at `(c, r)`, extended past its edges by odd reflection (`2·edge − mirror`), which
/// continues a linear ramp exactly. Each axis is reflected in turn, so corners continue a plane too. A mirrored index
/// still outside (a kernel wider than the grid) is reflected again, each bounce `n − 1 ≥ 1` nearer, so any distance
/// stays linear in time. An axis of one point has no slope to continue: it stays as it is. An empty grid reads 0.
pub(crate) fn padded(v: &[f64], cols: usize, rows: usize, c: isize, r: isize) -> f64 {
    if cols == 0 || rows == 0 {
        return 0.0;
    }
    let (ci, ri) = (cols as isize, rows as isize);
    // (edge index, mirrored index) for an index outside 0..n
    let mirror =
        |i: isize, n: isize| -> (isize, isize) { if i < 0 { (0, i.saturating_neg()) } else { (n - 1, (n - 1).saturating_mul(2).saturating_sub(i)) } };
    if (c < 0 || c >= ci) && cols < 2 {
        return padded(v, cols, rows, 0, r);
    }
    if (r < 0 || r >= ri) && rows < 2 {
        return padded(v, cols, rows, c, 0);
    }
    if c < 0 || c >= ci {
        let (e, m) = mirror(c, ci);
        return 2.0 * padded(v, cols, rows, e, r) - padded(v, cols, rows, m, r);
    }
    if r < 0 || r >= ri {
        let (e, m) = mirror(r, ri);
        return 2.0 * padded(v, cols, rows, c, e) - padded(v, cols, rows, c, m);
    }
    v.get(r as usize * cols + c as usize).copied().unwrap_or(0.0)
}

/// 3 × 3 median, odd-reflection padded.
pub(crate) fn median3(v: &[f64], cols: usize, rows: usize) -> Vec<f64> {
    let mut out = Vec::with_capacity(v.len());
    for r in 0..rows as isize {
        for c in 0..cols as isize {
            let mut k = [0.0f64; 9];
            let mut i = 0;
            for dr in -1..=1 {
                for dc in -1..=1 {
                    if let Some(slot) = k.get_mut(i) {
                        *slot = padded(v, cols, rows, c + dc, r + dr);
                    }
                    i += 1;
                }
            }
            k.sort_unstable_by(f64::total_cmp);
            let [_, _, _, _, median, ..] = k;
            out.push(median);
        }
    }
    out
}

/// Separable Gaussian of σ `sigma` points (kernel radius `⌈3σ⌉`), odd-reflection padded. A `sigma` of 0, below 0 or not
/// finite leaves the grid as it is.
pub(crate) fn gaussian(v: &[f64], cols: usize, rows: usize, sigma: f64) -> Vec<f64> {
    if !(sigma.is_finite() && sigma > 0.0) {
        return v.to_vec();
    }
    let radius = (3.0 * sigma).ceil() as isize;
    let kernel: Vec<f64> = (-radius..=radius).map(|i| (-(i * i) as f64 / (2.0 * sigma * sigma)).exp()).collect();
    let sum: f64 = kernel.iter().sum();
    let kernel: Vec<f64> = kernel.iter().map(|k| k / sum).collect();
    let pass = |src: &[f64], horizontal: bool| -> Vec<f64> {
        let mut out = Vec::with_capacity(src.len());
        for r in 0..rows as isize {
            for c in 0..cols as isize {
                let mut acc = 0.0;
                for (k, i) in kernel.iter().zip(-radius..=radius) {
                    let (cc, rr) = if horizontal { (c + i, r) } else { (c, r + i) };
                    acc += k * padded(src, cols, rows, cc, rr);
                }
                out.push(acc);
            }
        }
        out
    };
    let horizontal = pass(v, true);
    pass(&horizontal, false)
}

/// The smoothing all three callers apply to a grid of log levels: a 3 × 3 median (a cell spoiled by a dust spot or a
/// hot pixel), then a Gaussian of σ `sigma` points.
pub(crate) fn smooth_levels(v: &[f64], cols: usize, rows: usize, sigma: f64) -> Vec<f64> {
    gaussian(&median3(v, cols, rows), cols, rows, sigma)
}

/// The mean of `v` without its lowest and highest `trim` fraction (`⌊len · trim⌋` values at each end, at most
/// `(len − 1) / 2` so a value is always left), sorting `v` in place. `empty` is the result for no values: each caller
/// says what an empty set means (NaN for "no such samples").
pub(crate) fn trimmed_mean<T: Copy + Into<f64>>(v: &mut [T], trim: f64, empty: f64) -> f64 {
    if v.is_empty() {
        return empty;
    }
    v.sort_unstable_by(|a, b| (*a).into().total_cmp(&(*b).into()));
    let n = v.len();
    let k = ((n as f64 * trim) as usize).min(n.saturating_sub(1) / 2);
    let Some(kept) = v.get(k..n - k).filter(|kept| !kept.is_empty()) else { return empty };
    kept.iter().map(|&x| x.into()).sum::<f64>() / kept.len() as f64
}

#[cfg(test)]
#[path = "grid_stats_tests.rs"]
mod tests;
