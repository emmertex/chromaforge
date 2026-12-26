//! DNG `HueSatMap`/`LookTable` (ProPhoto HSV) fitted via kernel regression + Laplacian smoothness (Gauss–Seidel).
use lcc_raw::profile::HsvTable;

pub const HUES: usize = 90;
pub const SATS: usize = 30;
/// A cell keeps half its correction when the cells within [`SUPPORT_REACH`] of it hold [`SUPPORT_SHARE`] of the
/// total weight, nearly all with much more, and none with nothing near it.
const SUPPORT_REACH: usize = 2;
const SUPPORT_SHARE: f64 = 0.002;

/// Linear RGB -> DNG HSV (hue in degrees).
pub fn hsv(c: [f32; 3]) -> Option<(f64, f64, f64)> {
    let max = c[0].max(c[1]).max(c[2]);
    if !(max.is_finite() && max > 1e-6) {
        return None;
    }
    let min = c[0].min(c[1]).min(c[2]);
    let d = max - min;
    let h = if d <= 0.0 {
        0.0
    } else if max == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if max == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    };
    Some((f64::from(h) * 60.0, f64::from(d / max), f64::from(max)))
}

pub fn identity() -> HsvTable {
    HsvTable { hue_divisions: HUES, sat_divisions: SATS, val_divisions: 1, data: vec![[0.0, 1.0, 1.0]; HUES * SATS], srgb_value: false }
}

fn wrap180(d: f64) -> f64 {
    (d + 180.0).rem_euclid(360.0) - 180.0
}

/// Accumulated corrections (hue °, ln sat ratio, ln val ratio) on table grid.
#[derive(Clone, Debug)]
pub struct Splat {
    w: Vec<f64>,
    v: Vec<[f64; 3]>,
}

impl Default for Splat {
    fn default() -> Self {
        Splat { w: vec![0.0; HUES * SATS], v: vec![[0.0; 3]; HUES * SATS] }
    }
}

impl Splat {
    /// Splat sample (`input`, current `out`, `target` in linear ProPhoto) with `weight`.
    pub fn add(&mut self, input: [f32; 3], out: [f32; 3], target: [f32; 3], weight: f64) {
        let (Some((hi, si, _)), Some((ho, so, vo)), Some((ht, st, vt))) = (hsv(input), hsv(out), hsv(target)) else {
            return;
        };
        if weight.is_nan() || weight <= 0.0 || so < 0.02 || st < 0.0 {
            return;
        }
        // Near-neutral: hue is undefined; correct value only.
        let hue_weight = ((so.min(st) - 0.02) / 0.08).clamp(0.0, 1.0);
        let corr = [wrap180(ht - ho) * hue_weight, (st.max(1e-4) / so).ln().clamp(-1.0, 1.0), (vt / vo).ln().clamp(-1.0, 1.0)];
        let hf = hi / 360.0 * HUES as f64;
        let h0 = (hf.floor() as isize).rem_euclid(HUES as isize) as usize;
        let th = hf - hf.floor();
        let sf = si.clamp(0.0, 1.0) * (SATS - 1) as f64;
        let s0 = (sf as usize).min(SATS - 2);
        let ts = sf - s0 as f64;
        for (dh, wh) in [(0, 1.0 - th), (1, th)] {
            for (ds, ws) in [(0, 1.0 - ts), (1, ts)] {
                let k = ((h0 + dh) % HUES) * SATS + s0 + ds;
                let w = weight * wh * ws;
                if let (Some(cw), Some(cv)) = (self.w.get_mut(k), self.v.get_mut(k)) {
                    *cw += w;
                    for i in 0..3 {
                        cv[i] += w * corr[i];
                    }
                }
            }
        }
    }

    pub fn total(&self) -> f64 {
        self.w.iter().sum()
    }

    /// One illuminant's correction: `shared` (every sample's) where this splat has no support, and this splat's own
    /// more, the more of the `total` weight it holds.
    pub fn blend_with(&self, shared: &[[f64; 3]], total: f64, smooth: f64) -> Vec<[f64; 3]> {
        let (own, support) = self.solve_supported(smooth);
        let k = self.total() / (self.total() + 0.3 * total.max(1e-9));
        // (`own` is already faded by its support, so the shared part it replaces is too)
        shared.iter().zip(&own).zip(&support).map(|((s, o), keep)| std::array::from_fn(|i| s[i] + (o[i] - s[i] * keep) * k)).collect()
    }

    /// Solve smooth correction grid (data + Laplacian `smooth` × mean weight + weak zero prior).
    pub fn solve(&self, smooth: f64) -> Vec<[f64; 3]> {
        self.solve_supported(smooth).0
    }

    /// [`Splat::solve`] and how far each cell is supported by samples near it (1 fully, 0 not at all).
    fn solve_supported(&self, smooth: f64) -> (Vec<[f64; 3]>, Vec<f64>) {
        let n = HUES * SATS;
        let total = self.total();
        let mut x = vec![[0.0; 3]; n];
        let mut support = vec![0.0; n];
        if total.is_nan() || total <= 0.0 {
            return (x, support);
        }
        let kappa = smooth * total / n as f64;
        let eps = 1e-3 * total / n as f64;
        for _ in 0..400 {
            for h in 0..HUES {
                for s in 0..SATS {
                    let k = h * SATS + s;
                    let mut nb = vec![((h + 1) % HUES) * SATS + s, ((h + HUES - 1) % HUES) * SATS + s];
                    if s > 0 {
                        nb.push(k - 1);
                    }
                    if s + 1 < SATS {
                        nb.push(k + 1);
                    }
                    let (w, v) = (self.w.get(k).copied().unwrap_or(0.0), self.v.get(k).copied().unwrap_or([0.0; 3]));
                    let den = w + kappa * nb.len() as f64 + eps;
                    let mut new = [0.0; 3];
                    for i in 0..3 {
                        let sum: f64 = nb.iter().map(|j| x.get(*j).map_or(0.0, |p: &[f64; 3]| p[i])).sum();
                        new[i] = (v[i] + kappa * sum) / den;
                    }
                    if let Some(p) = x.get_mut(k) {
                        *p = new;
                    }
                }
            }
        }
        // Fade sparse cells by local support so smoothing doesn't extrapolate stray samples into empty regions.
        let w0 = SUPPORT_SHARE * total;
        for (k, p) in x.iter_mut().enumerate() {
            let (h, s) = (k / SATS, k % SATS);
            let mut near = 0.0;
            for dh in 0..=2 * SUPPORT_REACH {
                for ds in 0..=2 * SUPPORT_REACH {
                    let (Some(s2), hh) = ((s + ds).checked_sub(SUPPORT_REACH), (h + HUES + dh - SUPPORT_REACH) % HUES) else { continue };
                    if s2 < SATS {
                        near += self.w.get(hh * SATS + s2).copied().unwrap_or(0.0);
                    }
                }
            }
            let keep = near * near / (near * near + w0 * w0);
            for v in p.iter_mut() {
                *v *= keep;
            }
            if let Some(s) = support.get_mut(k) {
                *s = keep;
            }
        }
        (x, support)
    }
}

/// Compose `corr` onto `table` (hue adds, scales multiply), clamped to format bounds.
pub fn compose(table: &HsvTable, corr: &[[f64; 3]], shrink: f64) -> HsvTable {
    let mut t = table.clone();
    for (e, c) in t.data.iter_mut().zip(corr) {
        let k = shrink.clamp(0.0, 1.0);
        e[0] = (f64::from(e[0]) + k * c[0]).clamp(-170.0, 170.0) as f32;
        e[1] = (f64::from(e[1]) * (k * c[1]).exp()).clamp(0.0, 8.0) as f32;
        e[2] = (f64::from(e[2]) * (k * c[2]).exp()).clamp(0.0, 8.0) as f32;
    }
    t
}

/// Whether a table changes anything noticeable.
pub fn is_identity(t: &HsvTable) -> bool {
    t.data.iter().all(|e| e[0].abs() < 1e-3 && (e[1] - 1.0).abs() < 1e-4 && (e[2] - 1.0).abs() < 1e-4)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Linear RGB of HSV (hue °, sat, value).
    fn rgb(h: f64, s: f64, v: f64) -> [f32; 3] {
        let f = |n: f64| {
            let k = (n + h / 60.0).rem_euclid(6.0);
            (v - v * s * k.min(4.0 - k).clamp(0.0, 1.0)) as f32
        };
        [f(5.0), f(3.0), f(1.0)]
    }

    fn cell(h: f64, s: f64) -> usize {
        (h / 360.0 * HUES as f64).round() as usize % HUES * SATS + (s * (SATS - 1) as f64).round() as usize
    }

    #[test]
    fn a_stray_sample_does_not_turn_an_empty_region_but_dense_data_keeps_its_correction() {
        let mut sp = Splat::default();
        // dense: oranges around 30° asking for +10°
        for i in 0..2000 {
            let (h, s) = (20.0 + (i % 20) as f64, 0.3 + 0.3 * (i / 20 % 20) as f64 / 19.0);
            sp.add(rgb(h, s, 0.5), rgb(h, s, 0.5), rgb(h + 10.0, s, 0.5), 1.0);
        }
        // one stray saturated purple (0.05 % of the weight, as in a 5-photo Lumix G9 fit) asking for +80°
        sp.add(rgb(270.0, 0.85, 0.5), rgb(270.0, 0.85, 0.5), rgb(350.0, 0.85, 0.5), 1.0);
        let x = sp.solve(0.5);
        let dense = x[cell(30.0, 0.45)][0];
        let stray = x[cell(270.0, 0.85)][0];
        assert!((dense - 10.0).abs() < 1.5, "dense oranges get {dense:.1}°, want about 10°");
        assert!(stray.abs() < 5.0, "an empty purple region turns {stray:.1}° from one sample");
    }

    #[test]
    fn an_illuminant_without_samples_of_a_colour_takes_the_shared_correction() {
        // a red (hue 0) turned by 6 degrees under one illuminant, a blue (hue 240) by -6 under the other
        let red = ([0.5, 0.2, 0.2], [0.5, 0.23, 0.2]);
        let blue = ([0.2, 0.2, 0.5], [0.23, 0.2, 0.5]);
        let (mut shared, mut a) = (Splat::default(), Splat::default());
        for _ in 0..100 {
            a.add(red.0, red.0, red.1, 1.0);
            shared.add(red.0, red.0, red.1, 1.0);
            shared.add(blue.0, blue.0, blue.1, 1.0);
        }
        let cs = shared.solve(0.5);
        let blended = a.blend_with(&cs, shared.total(), 0.5);
        let at = |hue: f64| (hue / 360.0 * HUES as f64) as usize * SATS + (0.6 * (SATS - 1) as f64).round() as usize;
        assert!(cs[at(240.0)][0].abs() > 3.0, "{:?}", cs[at(240.0)]);
        assert_eq!(blended[at(240.0)], cs[at(240.0)]);
        assert!(blended[at(0.0)][0] > 3.0, "{:?}", blended[at(0.0)]);
    }

    #[test]
    fn hues_are_those_the_profile_table_is_applied_at() {
        let shift = |h: f64| 10.0 * h.to_radians().sin();
        let mut table = identity();
        for (k, d) in table.data.iter_mut().enumerate() {
            d[0] = shift((k / SATS) as f64 * 360.0 / HUES as f64) as f32;
        }
        for c in [[0.5, 0.2, 0.1], [0.2, 0.6, 0.3], [0.1, 0.3, 0.7], [0.6, 0.1, 0.5], [0.4, 0.5, 0.1]] {
            let (h, ..) = hsv(c).unwrap();
            let (got, ..) = hsv(table.apply(c)).unwrap();
            assert!((wrap180(got - h) - shift(h)).abs() < 0.05, "{c:?}: hue {h}, moved {}", wrap180(got - h));
        }
    }

}
