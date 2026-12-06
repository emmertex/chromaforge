//! Robust 2-D motion models: normalised DLT homographies (Hartley & Zisserman, "Multiple View
//! Geometry", §4.4) and RANSAC (Fischler & Bolles 1981) with the adaptive iteration count.
//! Deterministic: the sampler is a fixed-seed xorshift, so results are reproducible.

use lcc_geom::{Homography, Point};

use crate::linalg::sym_eigen;

/// The kind of motion to fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    Translation,
    /// Rotation + uniform scale + translation (4 dof).
    Similarity,
    Homography,
}

impl Model {
    fn min_samples(self) -> usize {
        match self {
            Model::Translation => 1,
            Model::Similarity => 2,
            Model::Homography => 4,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Fit {
    /// Maps points of the first set to the second.
    pub h: Homography,
    pub inliers: Vec<usize>,
    /// RMS transfer error of the inliers (pixels).
    pub rms: f64,
}

/// Small deterministic PRNG (xorshift64*).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed.max(1))
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
    /// Uniform in [0, 1).
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Least-squares fit of `model` to all pairs (`a[i]` → `b[i]`).
pub fn fit_model(model: Model, a: &[Point], b: &[Point]) -> Option<Homography> {
    let n = a.len().min(b.len());
    if n < model.min_samples() {
        return None;
    }
    match model {
        Model::Translation => {
            let (mut dx, mut dy) = (0.0, 0.0);
            for i in 0..n {
                dx += b[i].x - a[i].x;
                dy += b[i].y - a[i].y;
            }
            finite(Homography([1.0, 0.0, dx / n as f64, 0.0, 1.0, dy / n as f64, 0.0, 0.0, 1.0]))
        }
        Model::Similarity => {
            // closed form (Umeyama without reflection): b ≈ s R a + t
            let ca = centroid(&a[..n]);
            let cb = centroid(&b[..n]);
            let (mut sxx, mut sxy, mut var) = (0.0, 0.0, 0.0);
            for i in 0..n {
                let (ax, ay) = (a[i].x - ca.x, a[i].y - ca.y);
                let (bx, by) = (b[i].x - cb.x, b[i].y - cb.y);
                sxx += ax * bx + ay * by;
                sxy += ax * by - ay * bx;
                var += ax * ax + ay * ay;
            }
            if var < 1e-12 {
                return None;
            }
            let (c, s) = (sxx / var, sxy / var);
            let tx = cb.x - (c * ca.x - s * ca.y);
            let ty = cb.y - (s * ca.x + c * ca.y);
            finite(Homography([c, -s, tx, s, c, ty, 0.0, 0.0, 1.0]))
        }
        Model::Homography => dlt(&a[..n], &b[..n]),
    }
}

/// `h`, unless an entry is NaN or infinite (non-finite points, or sums that overflowed).
fn finite(h: Homography) -> Option<Homography> {
    h.0.iter().all(|v| v.is_finite()).then_some(h)
}

fn centroid(p: &[Point]) -> Point {
    let n = p.len().max(1) as f64;
    Point::new(p.iter().map(|q| q.x).sum::<f64>() / n, p.iter().map(|q| q.y).sum::<f64>() / n)
}

/// Hartley normalisation: translate to the centroid, scale to mean distance √2.
fn normaliser(p: &[Point]) -> [f64; 3] {
    let c = centroid(p);
    let md = p.iter().map(|q| ((q.x - c.x).powi(2) + (q.y - c.y).powi(2)).sqrt()).sum::<f64>() / p.len().max(1) as f64;
    let s = if md > 1e-12 { std::f64::consts::SQRT_2 / md } else { 1.0 };
    [s, -s * c.x, -s * c.y]
}

/// Normalised direct linear transform (≥ 4 points).
pub fn dlt(a: &[Point], b: &[Point]) -> Option<Homography> {
    let n = a.len();
    if n < 4 {
        return None;
    }
    let ta = normaliser(a);
    let tb = normaliser(b);
    let mut ata = [0.0f64; 81];
    for i in 0..n {
        let (x, y) = (a[i].x * ta[0] + ta[1], a[i].y * ta[0] + ta[2]);
        let (u, v) = (b[i].x * tb[0] + tb[1], b[i].y * tb[0] + tb[2]);
        let r1 = [-x, -y, -1.0, 0.0, 0.0, 0.0, u * x, u * y, u];
        let r2 = [0.0, 0.0, 0.0, -x, -y, -1.0, v * x, v * y, v];
        for r in [r1, r2] {
            for p in 0..9 {
                if r[p] == 0.0 {
                    continue;
                }
                for q in 0..9 {
                    ata[p * 9 + q] += r[p] * r[q];
                }
            }
        }
    }
    let (_, vecs) = sym_eigen(&ata, 9);
    let h = &vecs[0];
    let hn = Homography([h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], h[8]]);
    // denormalise: H = Tb⁻¹ · Hn · Ta
    let ta_m = Homography([ta[0], 0.0, ta[1], 0.0, ta[0], ta[2], 0.0, 0.0, 1.0]);
    let tb_inv = Homography([1.0 / tb[0], 0.0, -tb[1] / tb[0], 0.0, 1.0 / tb[0], -tb[2] / tb[0], 0.0, 0.0, 1.0]);
    let h = tb_inv.mul(&hn).mul(&ta_m);
    let s = h.0[8];
    if s.abs() < 1e-14 || h.0.iter().any(|v| !v.is_finite()) {
        return None;
    }
    Some(Homography(h.0.map(|v| v / s)))
}

pub fn transfer_error2(h: &Homography, a: Point, b: Point) -> f64 {
    let p = h.apply(a);
    (p.x - b.x).powi(2) + (p.y - b.y).powi(2)
}

/// How many iterations to allow after `it` of them, given the best consensus so far (`inliers` of `n`, `k` points
/// per sample) and the current allowance `cap`: enough that a clean sample was drawn with probability 0.999, never
/// fewer than 16 and never more than `cap`; all of `it` once a miss is vanishingly unlikely.
///
/// A consensus so small that `(inliers / n)^k` rounds a miss to certainty (`p_fail == 1.0`, only past ~10 000
/// matches) says nothing about how many draws are needed, so the allowance is left alone; `ln(1.0)` is 0 and the
/// division gave -infinity, which collapsed the search to 16 draws on exactly the hardest data.
fn iteration_cap(cap: usize, it: usize, inliers: usize, n: usize, k: usize) -> usize {
    let w = inliers as f64 / n.max(1) as f64;
    let p_fail = 1.0 - w.powi(k as i32);
    if p_fail <= 1e-12 {
        it
    } else if p_fail >= 1.0 {
        cap
    } else {
        let need = ((1e-3f64).ln() / p_fail.ln()).ceil();
        cap.min(need.max(16.0) as usize)
    }
}

/// RANSAC fit of `model` mapping `a` → `b`, inlier threshold `thresh` pixels (an inlier is strictly closer than
/// that). Refits on the inliers (up to three times) and returns `None` when fewer than `min_inliers` agree.
pub fn ransac(model: Model, a: &[Point], b: &[Point], thresh: f64, min_inliers: usize, seed: u64) -> Option<Fit> {
    let n = a.len().min(b.len());
    let k = model.min_samples();
    if n < k.max(min_inliers) {
        return None;
    }
    let t2 = thresh * thresh;
    let mut rng = Rng::new(seed ^ 0x9e37_79b9_7f4a_7c15);
    let mut best: Vec<usize> = Vec::new();
    let mut iters = 2000usize;
    let mut it = 0;
    let mut sa = Vec::with_capacity(k);
    let mut sb = Vec::with_capacity(k);
    while it < iters {
        it += 1;
        sa.clear();
        sb.clear();
        let mut idx = [usize::MAX; 4];
        let mut ok = true;
        for s in 0..k {
            let mut tries = 0;
            let i = loop {
                let i = rng.below(n);
                if !idx[..s].contains(&i) {
                    break i;
                }
                tries += 1;
                if tries > 20 {
                    ok = false;
                    break i;
                }
            };
            idx[s] = i;
            sa.push(a[i]);
            sb.push(b[i]);
        }
        if !ok {
            continue;
        }
        let h = match model {
            Model::Homography => {
                let src = [sa[0], sa[1], sa[2], sa[3]];
                let dst = [sb[0], sb[1], sb[2], sb[3]];
                if degenerate(&src) || degenerate(&dst) {
                    continue;
                }
                match Homography::from_quads(&src, &dst) {
                    Some(h) => h,
                    None => continue,
                }
            }
            _ => match fit_model(model, &sa, &sb) {
                Some(h) => h,
                None => continue,
            },
        };
        let inl: Vec<usize> = (0..n).filter(|&i| transfer_error2(&h, a[i], b[i]) < t2).collect();
        if inl.len() > best.len() {
            best = inl;
            iters = iteration_cap(iters, it, best.len(), n, k);
        }
    }
    if best.len() < min_inliers.max(k) {
        return None;
    }
    let mut h = None;
    for _ in 0..3 {
        let ia: Vec<Point> = best.iter().map(|&i| a[i]).collect();
        let ib: Vec<Point> = best.iter().map(|&i| b[i]).collect();
        let Some(hh) = fit_model(model, &ia, &ib) else { break };
        let inl: Vec<usize> = (0..n).filter(|&i| transfer_error2(&hh, a[i], b[i]) < t2).collect();
        h = Some(hh);
        if inl.len() < best.len() || inl == best {
            break;
        }
        best = inl;
    }
    let h = h?;
    if best.len() < min_inliers.max(k) {
        return None;
    }
    let rms = (best.iter().map(|&i| transfer_error2(&h, a[i], b[i])).sum::<f64>() / best.len() as f64).sqrt();
    Some(Fit { h, inliers: best, rms })
}

/// Three (nearly) collinear points among the four.
fn degenerate(p: &[Point; 4]) -> bool {
    for (i, j, k) in [(0, 1, 2), (0, 1, 3), (0, 2, 3), (1, 2, 3)] {
        let area = ((p[j].x - p[i].x) * (p[k].y - p[i].y) - (p[j].y - p[i].y) * (p[k].x - p[i].x)).abs();
        let scale = p[i].dist(p[j]).max(p[i].dist(p[k])).max(1e-9);
        if area < 1e-3 * scale * scale {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ransac_recovers_a_homography_with_outliers() {
        let truth = Homography([1.02, 0.03, 12.0, -0.02, 0.99, -7.0, 1e-5, -2e-5, 1.0]);
        let mut rng = Rng::new(5);
        let mut a = Vec::new();
        let mut b = Vec::new();
        for i in 0..200 {
            let p = Point::new(rng.unit() * 800.0, rng.unit() * 600.0);
            let q = if i % 4 == 0 { Point::new(rng.unit() * 800.0, rng.unit() * 600.0) } else { truth.apply(p) };
            let q = Point::new(q.x + (rng.unit() - 0.5) * 0.5, q.y + (rng.unit() - 0.5) * 0.5);
            a.push(p);
            b.push(q);
        }
        let f = ransac(Model::Homography, &a, &b, 2.0, 20, 1).unwrap();
        assert!(f.inliers.len() >= 145, "{}", f.inliers.len());
        assert!(f.rms < 0.5);
        for p in [Point::new(0.0, 0.0), Point::new(800.0, 600.0), Point::new(400.0, 100.0)] {
            assert!(f.h.apply(p).dist(truth.apply(p)) < 0.5);
        }
        let t = ransac(Model::Translation, &a, &a.iter().map(|p| Point::new(p.x + 3.0, p.y - 1.0)).collect::<Vec<_>>(), 1.0, 10, 2).unwrap();
        assert!((t.h.0[2] - 3.0).abs() < 1e-9 && (t.h.0[5] + 1.0).abs() < 1e-9);
        let s = fit_model(Model::Similarity, &a[..10], &a[..10].iter().map(|p| Point::new(-p.y * 2.0 + 5.0, p.x * 2.0)).collect::<Vec<_>>()).unwrap();
        assert!((s.0[0]).abs() < 1e-9 && (s.0[1] + 2.0).abs() < 1e-9 && (s.0[3] - 2.0).abs() < 1e-9);
    }

    /// `n` points on a deterministic scatter and the same points moved by `(dx, dy)`.
    fn shifted(n: usize, dx: f64, dy: f64) -> (Vec<Point>, Vec<Point>) {
        let mut rng = Rng::new(11);
        let a: Vec<Point> = (0..n).map(|_| Point::new(rng.unit() * 500.0, rng.unit() * 400.0)).collect();
        let b = a.iter().map(|p| Point::new(p.x + dx, p.y + dy)).collect();
        (a, b)
    }

    /// Unrelated point sets: no model explains more than a couple of them.
    fn unrelated(n: usize) -> (Vec<Point>, Vec<Point>) {
        let mut rng = Rng::new(21);
        let a = (0..n).map(|_| Point::new(rng.unit() * 500.0, rng.unit() * 400.0)).collect();
        let b = (0..n).map(|_| Point::new(rng.unit() * 500.0, rng.unit() * 400.0)).collect();
        (a, b)
    }

    const MODELS: [Model; 3] = [Model::Translation, Model::Similarity, Model::Homography];

    #[test]
    fn too_few_points_or_too_few_inliers_gives_none_at_the_boundary() {
        // 30 points that all agree: asking for 30 inliers is met (inliers >= min), 31 can never be
        let (a, b) = shifted(30, 4.0, -2.0);
        for m in MODELS {
            let f = ransac(m, &a, &b, 1.0, 30, 3).unwrap_or_else(|| panic!("{m:?}: all 30 agree"));
            assert_eq!(f.inliers.len(), 30, "{m:?}");
            assert!(ransac(m, &a, &b, 1.0, 31, 3).is_none(), "{m:?}: 31 inliers from 30 points");
        }
        // 25 agreeing points among 5 unrelated ones: 25 is met, 26 is not (the second guard, after the search)
        let (mut a, mut b) = shifted(25, 4.0, -2.0);
        let (ua, ub) = unrelated(5);
        a.extend(ua);
        b.extend(ub);
        for m in MODELS {
            let f = ransac(m, &a, &b, 0.5, 25, 3).unwrap_or_else(|| panic!("{m:?}: 25 agree"));
            assert!(f.inliers.len() >= 25, "{m:?}: {}", f.inliers.len());
            assert!(ransac(m, &a, &b, 0.5, 26, 3).is_none(), "{m:?}: 26 inliers where 25 agree");
        }
    }

    #[test]
    fn unrelated_points_do_not_make_a_fit() {
        let (a, b) = unrelated(60);
        for m in MODELS {
            assert!(ransac(m, &a, &b, 1.0, 30, 9).is_none(), "{m:?}: a half-agreeing fit out of noise");
        }
    }

    #[test]
    fn empty_mismatched_and_coincident_inputs_give_none() {
        for m in MODELS {
            assert!(ransac(m, &[], &[], 1.0, 0, 1).is_none(), "{m:?} empty");
            assert!(fit_model(m, &[], &[]).is_none(), "{m:?} empty fit");
        }
        // lengths differ: the common prefix is what counts
        let (a, b) = shifted(12, 1.0, 1.0);
        let f = ransac(Model::Translation, &a, &b[..8], 0.5, 8, 1).expect("the 8 pairs agree");
        assert_eq!(f.inliers.len(), 8);
        assert!(ransac(Model::Translation, &a, &b[..8], 0.5, 9, 1).is_none());
        // every point the same: no spread to fit a rotation or a homography to
        let p = vec![Point::new(5.0, 5.0); 50];
        for m in [Model::Similarity, Model::Homography] {
            assert!(ransac(m, &p, &p, 1.0, 4, 1).is_none(), "{m:?} on coincident points");
        }
        assert!(fit_model(Model::Similarity, &p, &p).is_none());
    }

    #[test]
    fn non_finite_points_give_none_or_a_finite_fit_never_a_nan_homography() {
        let (mut a, b) = shifted(20, 2.0, 3.0);
        a[3] = Point::new(f64::NAN, 1.0);
        for m in [Model::Translation, Model::Similarity] {
            assert!(fit_model(m, &a, &b).is_none(), "{m:?}: NaN in, non-finite fit out");
        }
        let mut inf = a.clone();
        inf[3] = Point::new(f64::INFINITY, 0.0);
        for m in [Model::Translation, Model::Similarity] {
            assert!(fit_model(m, &inf, &b).is_none(), "{m:?}: infinity in");
        }
        // sums that overflow
        let big = [Point::new(-1e308, 0.0), Point::new(1e308, 1.0)];
        let far = [Point::new(1e308, 0.0), Point::new(-1e308, 1.0)];
        assert!(fit_model(Model::Translation, &big, &far).is_none());
        // RANSAC over the same points ignores the NaN pair (it is never an inlier) and finds the shift
        for m in MODELS {
            if let Some(f) = ransac(m, &a, &b, 0.5, 10, 4) {
                assert!(f.h.0.iter().all(|v| v.is_finite()), "{m:?}");
                assert!(!f.inliers.contains(&3), "{m:?}: the NaN point counted as an inlier");
            }
        }
    }

    #[test]
    fn the_same_seed_gives_the_same_fit_bit_for_bit() {
        let truth = Homography([1.01, 0.02, 9.0, -0.01, 0.98, -4.0, 1e-5, 0.0, 1.0]);
        let mut rng = Rng::new(31);
        let a: Vec<Point> = (0..120).map(|_| Point::new(rng.unit() * 600.0, rng.unit() * 400.0)).collect();
        let b: Vec<Point> = a
            .iter()
            .enumerate()
            .map(|(i, p)| if i % 3 == 0 { Point::new(rng.unit() * 600.0, rng.unit() * 400.0) } else { truth.apply(*p) })
            .collect();
        let x = ransac(Model::Homography, &a, &b, 1.5, 20, 77).expect("fits");
        let y = ransac(Model::Homography, &a, &b, 1.5, 20, 77).expect("fits");
        assert_eq!(x.h.0.map(f64::to_bits), y.h.0.map(f64::to_bits));
        assert_eq!(x.inliers, y.inliers);
    }

    #[test]
    fn an_inlier_is_strictly_closer_than_the_threshold() {
        // ten pairs shifted by (1, 0) and one that is off by `miss` more: a miss of exactly the threshold
        // is not an inlier (`<`, not `<=`), just inside is, just outside is not
        let thresh = 3.0;
        for (miss, count) in [(2.9, 11), (3.0, 10), (3.1, 10)] {
            let (mut a, mut b) = shifted(10, 1.0, 0.0);
            a.push(Point::new(100.0, 100.0));
            b.push(Point::new(101.0 + miss, 100.0));
            let f = ransac(Model::Translation, &a, &b, thresh, 10, 5).expect("ten agree");
            assert_eq!(f.inliers.len(), count, "miss {miss}");
        }
    }

    #[test]
    fn the_iteration_allowance_follows_the_consensus() {
        // everything agrees: stop at once
        assert_eq!(iteration_cap(2000, 40, 100, 100, 4), 40);
        // a half-sized consensus needs a few dozen draws, and the allowance never grows
        let half = iteration_cap(2000, 7, 50, 100, 4);
        assert!((16..=2000).contains(&half), "{half}");
        assert_eq!(iteration_cap(20, 7, 50, 100, 4), 20.min(half.max(16)));
        // never below 16 draws unless the search is already certain
        assert!(iteration_cap(2000, 3, 90, 100, 4) >= 16);
        // a vanishing consensus (p_fail rounds to exactly 1.0) keeps the whole allowance instead of collapsing it
        assert_eq!(iteration_cap(2000, 5, 1, 100_000, 4), 2000);
        assert_eq!(iteration_cap(2000, 5, 1, 1_000_000, 2), 2000);
    }
}
