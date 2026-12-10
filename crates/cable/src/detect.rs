//! The thin-line detector: Hessian ridge strength at three scales, non-maximum suppression across the line,
//! hysteresis, then tracing of each connected line into a centre line and keeping the ones that look like cables
//! (long, smooth, not a bush of short strokes).

use std::collections::VecDeque;

use crate::{Cable, dist, resample, size_ok};

/// What the detector is asked for.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// Shortest cable kept, as a fraction of the long edge.
    pub min_len: f32,
    /// How many times the noise level a line's response must reach to start a cable (the strong threshold).
    pub strong: f32,
    /// The same to continue one (the weak threshold).
    pub weak: f32,
    /// Smallest contrast (square-root-of-linear luma) a line must have, whatever the noise says.
    pub floor: f32,
    /// Largest mean turn per 8 pixels in radians (grass, hair and foliage turn much more than a cable).
    pub max_turn: f32,
}

impl Default for Params {
    fn default() -> Self {
        Params { min_len: 0.06, strong: 9.0, weak: 5.0, floor: 0.004, max_turn: 1.2 }
    }
}

pub(crate) const SIGMAS: [f32; 3] = [0.9, 1.6, 2.8];

/// 1-D Gaussian and its derivatives sampled at integer offsets (`g` sums to 1, `g1` is odd, `g2` sums to 0).
pub(crate) fn kernels(sigma: f32) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let r = (sigma * 3.0).ceil().max(1.0) as i32;
    let s2 = sigma * sigma;
    let g: Vec<f32> = (-r..=r).map(|x| (-(x * x) as f32 / (2.0 * s2)).exp()).collect();
    let z: f32 = g.iter().sum();
    let g: Vec<f32> = g.iter().map(|v| v / z).collect();
    let g1: Vec<f32> = (-r..=r).zip(&g).map(|(x, g)| -(x as f32) / s2 * g).collect();
    let mut g2: Vec<f32> = (-r..=r).zip(&g).map(|(x, g)| ((x * x) as f32 / (s2 * s2) - 1.0 / s2) * g).collect();
    let mean = g2.iter().sum::<f32>() / g2.len() as f32;
    for v in &mut g2 {
        *v -= mean;
    }
    (g, g1, g2)
}

/// `src` convolved with `kx` along x then `ky` along y (borders clamped).
pub(crate) fn sep(w: usize, h: usize, src: &[f32], kx: &[f32], ky: &[f32]) -> Vec<f32> {
    let rx = (kx.len() / 2) as isize;
    let ry = (ky.len() / 2) as isize;
    let mut tmp = vec![0.0f32; src.len()];
    let row = |y: usize, out: &mut [f32]| {
        let base = y * w;
        for (x, o) in out.iter_mut().enumerate() {
            let mut a = 0.0;
            for (k, kv) in kx.iter().enumerate() {
                let xx = (x as isize + k as isize - rx).clamp(0, w as isize - 1) as usize;
                a += kv * src.get(base + xx).copied().unwrap_or(0.0);
            }
            *o = a;
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        tmp.par_chunks_mut(w).enumerate().for_each(|(y, o)| row(y, o));
    }
    #[cfg(target_arch = "wasm32")]
    for (y, o) in tmp.chunks_mut(w).enumerate() {
        row(y, o);
    }
    let mut out = vec![0.0f32; src.len()];
    let col = |y: usize, o: &mut [f32]| {
        for (x, ov) in o.iter_mut().enumerate() {
            let mut a = 0.0;
            for (k, kv) in ky.iter().enumerate() {
                let yy = (y as isize + k as isize - ry).clamp(0, h as isize - 1) as usize;
                a += kv * tmp.get(yy * w + x).copied().unwrap_or(0.0);
            }
            *ov = a;
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        use rayon::prelude::*;
        out.par_chunks_mut(w).enumerate().for_each(|(y, o)| col(y, o));
    }
    #[cfg(target_arch = "wasm32")]
    for (y, o) in out.chunks_mut(w).enumerate() {
        col(y, o);
    }
    out
}

/// The ridge field of a luma image: per pixel the strength of the strongest thin line through it (any polarity),
/// the direction across it (`nx`, `ny`) and the scale index. Strength is in contrast units: a line of contrast `c`
/// (square-root-of-linear luma) gives about `c`.
pub struct Ridges {
    pub w: usize,
    pub h: usize,
    pub strength: Vec<f32>,
    pub across: Vec<(f32, f32)>,
    pub scale: Vec<u8>,
    /// The square root of linear luma the ridges were measured on.
    pub v: Vec<f32>,
}

/// The ridge field of `luma` (linear light, `w × h`); `None` for a size the detector refuses.
pub fn ridge_response(w: usize, h: usize, luma: &[f32]) -> Option<Ridges> {
    if !size_ok(w, h, luma.len()) {
        return None;
    }
    let v: Vec<f32> = luma.iter().map(|x| if x.is_finite() { x.max(0.0).sqrt() } else { 0.0 }).collect();
    let mut strength = vec![0.0f32; v.len()];
    let mut across = vec![(1.0f32, 0.0f32); v.len()];
    let mut scale = vec![0u8; v.len()];
    for (si, &sigma) in SIGMAS.iter().enumerate() {
        let (g, g1, g2) = kernels(sigma);
        let lxx = sep(w, h, &v, &g2, &g);
        let lyy = sep(w, h, &v, &g, &g2);
        let lxy = sep(w, h, &v, &g1, &g1);
        let s2 = sigma * sigma;
        for i in 0..v.len() {
            let (a, b, c) = (lxx[i], lxy[i], lyy[i]);
            let mean = (a + c) * 0.5;
            let d = (((a - c) * 0.5).powi(2) + b * b).sqrt();
            let (l1, l2) = (mean + d, mean - d);
            let (la, lo) = if l1.abs() >= l2.abs() { (l1, l2) } else { (l2, l1) };
            // a line, not a blob or a corner: the curvature along it is small next to the one across
            if lo.abs() > 0.45 * la.abs() {
                continue;
            }
            let r = s2 * la.abs();
            if r <= strength[i] {
                continue;
            }
            let (nx, ny) = if b.abs() > 1e-12 {
                (b, la - a)
            } else if (la - a).abs() <= (la - c).abs() {
                (1.0, 0.0)
            } else {
                (0.0, 1.0)
            };
            let n = (nx * nx + ny * ny).sqrt();
            if n <= 0.0 || !n.is_finite() {
                continue;
            }
            strength[i] = r;
            across[i] = (nx / n, ny / n);
            scale[i] = si as u8;
        }
    }
    Some(Ridges { w, h, strength, across, scale, v })
}

impl Ridges {
    fn at(&self, x: isize, y: isize) -> f32 {
        if x < 0 || y < 0 || x >= self.w as isize || y >= self.h as isize {
            return 0.0;
        }
        self.strength.get(y as usize * self.w + x as usize).copied().unwrap_or(0.0)
    }
}

/// Median of a subsample of the strengths (the noise level the thresholds are multiples of).
fn noise_level(r: &Ridges) -> f32 {
    let mut s: Vec<f32> = r.strength.iter().step_by(7).copied().collect();
    if s.is_empty() {
        return 0.0;
    }
    let mid = s.len() / 2;
    let (_, m, _) = s.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    *m
}

/// Find the cables in a luma image (linear light, `w × h`).
pub fn detect(w: usize, h: usize, luma: &[f32], p: &Params) -> Vec<Cable> {
    let mut out = Vec::new();
    // thick cables (a rope, a steel cable close to the lens) are thin lines once the photo is four times smaller
    const COARSE: usize = 4;
    let (cw, ch) = (w / COARSE, h / COARSE);
    if cw >= 96 && ch >= 96 && size_ok(w, h, luma.len()) {
        let small: Vec<f32> = (0..cw * ch)
            .map(|i| {
                let (x0, y0) = ((i % cw) * COARSE, (i / cw) * COARSE);
                let mut sum = 0.0;
                for dy in 0..COARSE {
                    for dx in 0..COARSE {
                        sum += luma.get((y0 + dy) * w + x0 + dx).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
                    }
                }
                sum / (COARSE * COARSE) as f32
            })
            .collect();
        let f = COARSE as f32;
        for c in detect_level(cw, ch, &small, p, 12.0) {
            let points = c.points.iter().map(|q| (q.0 * f, q.1 * f)).collect();
            out.push(Cable { points, half_width: c.half_width * f, strength: c.strength });
        }
    }
    // the fine level: what lies inside a coarse cable's band is its own texture (the strands of a rope), not more cables
    let coarse = std::mem::take(&mut out);
    for c in detect_level(w, h, luma, p, 24.0) {
        let inside = c.points.iter().filter(|q| coarse.iter().any(|k| k.points.iter().any(|o| dist(*o, **q) < k.half_width + 2.0))).count();
        if inside * 10 < c.points.len() * 5 {
            out.push(c);
        }
    }
    out.extend(coarse);
    out.sort_by(|a, b| b.length().total_cmp(&a.length()));
    out
}

/// One resolution of the detector (`floor_len` is the shortest cable it reports, in pixels of this level).
fn detect_level(w: usize, h: usize, luma: &[f32], p: &Params, floor_len: f32) -> Vec<Cable> {
    let Some(r) = ridge_response(w, h, luma) else { return Vec::new() };
    let noise = noise_level(&r).max(1e-6);
    let hi = (noise * p.strong).max(p.floor * 1.6);
    let lo = (noise * p.weak).max(p.floor);
    // thin the ridges: keep a pixel only where it is the strongest across the line
    let n = r.strength.len();
    let mut keep = vec![false; n];
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let s = r.strength[i];
            if s < lo {
                continue;
            }
            let (nx, ny) = r.across[i];
            let (xi, yi) = (x as isize, y as isize);
            let a = r.at(xi + nx.round() as isize, yi + ny.round() as isize);
            let b = r.at(xi - nx.round() as isize, yi - ny.round() as isize);
            if s >= a && s > b {
                keep[i] = true;
            }
        }
    }
    // hysteresis: weak pixels count when they connect to a strong one (a gap of one pixel is bridged)
    let mut label = vec![u32::MAX; n];
    let mut comps: Vec<Vec<usize>> = Vec::new();
    for start in 0..n {
        if !keep[start] || label[start] != u32::MAX || r.strength[start] < hi {
            continue;
        }
        let id = comps.len() as u32;
        let mut comp = vec![start];
        label[start] = id;
        let mut q = VecDeque::from([start]);
        while let Some(i) = q.pop_front() {
            let (x, y) = ((i % w) as isize, (i / w) as isize);
            for dy in -2isize..=2 {
                for dx in -2isize..=2 {
                    let (xx, yy) = (x + dx, y + dy);
                    if xx < 0 || yy < 0 || xx >= w as isize || yy >= h as isize {
                        continue;
                    }
                    let j = yy as usize * w + xx as usize;
                    if keep[j] && label[j] == u32::MAX {
                        label[j] = id;
                        comp.push(j);
                        q.push_back(j);
                    }
                }
            }
        }
        comps.push(comp);
    }
    let long = w.max(h) as f32;
    let min_len = (long * p.min_len).max(floor_len);
    let mut out = Vec::new();
    for comp in comps {
        if comp.len() < (min_len * 0.6) as usize {
            continue;
        }
        trace_component(&r, &comp, w, min_len, p, &mut out);
    }
    out.sort_by(|a, b| b.length().total_cmp(&a.length()));
    out
}

/// Longest path through `comp` (pixel indices) by two breadth-first sweeps; the pixels beside it are removed and the
/// rest traced again, so a branching line gives its branches too.
fn trace_component(r: &Ridges, comp: &[usize], w: usize, min_len: f32, p: &Params, out: &mut Vec<Cable>) {
    let mut alive: std::collections::HashSet<usize> = comp.iter().copied().collect();
    for _ in 0..8 {
        if alive.len() < (min_len * 0.6) as usize {
            break;
        }
        let Some(&seed) = alive.iter().min() else { break };
        let total = alive.len().max(1);
        let (far, _) = farthest(&alive, seed, w);
        let (end, parent) = farthest(&alive, far, w);
        // walk back from `end` to `far`
        let mut path = vec![end];
        let mut cur = end;
        let mut guard = 0;
        while cur != far && guard < comp.len() + 1 {
            let Some(&pa) = parent.get(&cur) else { break };
            path.push(pa);
            cur = pa;
            guard += 1;
        }
        let pts: Vec<(f32, f32)> = path.iter().map(|&i| ((i % w) as f32 + 0.5, (i / w) as f32 + 0.5)).collect();
        let smooth = smooth_path(&pts);
        let length: f32 = smooth.windows(2).map(|s| dist(s[0], s[1])).sum();
        // remove the path and what hugs it
        let near: Vec<usize> = path.clone();
        for &i in &near {
            let (x, y) = ((i % w) as isize, (i / w) as isize);
            for dy in -5isize..=5 {
                for dx in -5isize..=5 {
                    let (xx, yy) = (x + dx, y + dy);
                    if xx >= 0 && yy >= 0 && xx < w as isize && yy < r.h as isize {
                        alive.remove(&(yy as usize * w + xx as usize));
                    }
                }
            }
        }
        if length < min_len {
            continue;
        }
        // a bush of short strokes is not a cable (a thick line's ridge is several pixels wide: about 4 per pixel of length)
        if (total as f32) / length.max(1.0) > 8.0 {
            continue;
        }
        let steps = resample(&smooth, 8.0);
        if turn_per_step(&steps) > p.max_turn {
            continue;
        }
        let strength = path.iter().map(|&i| r.strength.get(i).copied().unwrap_or(0.0)).sum::<f32>() / path.len().max(1) as f32;
        let mut sc = [0u32; 3];
        for &i in &path {
            if let Some(s) = r.scale.get(i)
                && let Some(c) = sc.get_mut(*s as usize)
            {
                *c += 1;
            }
        }
        let best = (0..3).max_by_key(|k| sc[*k]).unwrap_or(0);
        let sigma = SIGMAS.get(best).copied().unwrap_or(1.6);
        let hw = (sigma * 1.75).max(1.0);
        let mut all = refine(r, &resample(&smooth, 2.0));
        for _ in 0..2 {
            all = recentre(r, &all, hw);
        }
        // only the stretches that are lines: a path that runs on from a cable onto an edge (a post, a roof) keeps the cable
        for run in line_runs(r, &all, hw) {
            let Some(pts) = all.get(run) else { continue };
            let pts = pts.to_vec();
            let len: f32 = pts.windows(2).map(|s| dist(s[0], s[1])).sum();
            if len < min_len {
                continue;
            }
            // a path that retraces one already found adds nothing
            let seen = |q: (f32, f32)| out.iter().any(|c: &Cable| c.points.iter().any(|o| dist(*o, q) < 3.0));
            let dup = pts.iter().filter(|q| seen(**q)).count();
            if dup * 10 > pts.len() * 6 {
                continue;
            }
            let half_width = measured_half_width(r, &pts, hw).unwrap_or(hw);
            // window bars, railings, blinds: a short line with others running beside it is part of something rigid
            if len < r.w.max(r.h) as f32 * ROW_MAX_LEN && in_a_row(r, &pts, half_width) {
                continue;
            }
            let points = extend_ends(&pts, half_width * 1.5, r.w, r.h);
            out.push(Cable { points, half_width, strength });
        }
    }
}

impl Ridges {
    /// Bilinear value of the square-root luma at a fractional position (pixel centres at `+0.5`).
    fn luma_at(&self, x: f32, y: f32) -> f32 {
        let (x, y) = (x - 0.5, y - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let g = |xi: f32, yi: f32| {
            let (xi, yi) = (xi.clamp(0.0, (self.w - 1) as f32) as usize, yi.clamp(0.0, (self.h - 1) as f32) as usize);
            self.v.get(yi * self.w + xi).copied().unwrap_or(0.0)
        };
        let a = g(x0, y0) * (1.0 - fx) + g(x0 + 1.0, y0) * fx;
        let b = g(x0, y0 + 1.0) * (1.0 - fx) + g(x0 + 1.0, y0 + 1.0) * fx;
        a * (1.0 - fy) + b * fy
    }

    /// Bilinear strength at a fractional position.
    fn sample(&self, x: f32, y: f32) -> f32 {
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let (xi, yi) = (x0 as isize, y0 as isize);
        let a = self.at(xi, yi) * (1.0 - fx) + self.at(xi + 1, yi) * fx;
        let b = self.at(xi, yi + 1) * (1.0 - fx) + self.at(xi + 1, yi + 1) * fx;
        a * (1.0 - fy) + b * fy
    }
}

/// Move each point to the crest of the ridge across the path (the hop path cuts corners by a pixel or two on a bend),
/// then smooth the offsets so the line stays a line.
pub(crate) fn refine(r: &Ridges, pts: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let n = pts.len();
    if n < 3 {
        return pts.to_vec();
    }
    let mut off = vec![0.0f32; n];
    for i in 0..n {
        let (a, b) = (pts[i.saturating_sub(1)], pts[(i + 1).min(n - 1)]);
        let (tx, ty) = (b.0 - a.0, b.1 - a.1);
        let l = (tx * tx + ty * ty).sqrt();
        if l < 1e-3 {
            continue;
        }
        let (nx, ny) = (-ty / l, tx / l);
        let mut best = (0.0f32, r.sample(pts[i].0 - 0.5, pts[i].1 - 0.5));
        let mut d = -4.0f32;
        while d <= 4.0 {
            let v = r.sample(pts[i].0 - 0.5 + nx * d, pts[i].1 - 0.5 + ny * d);
            if v > best.1 * 1.0001 {
                best = (d, v);
            }
            d += 0.5;
        }
        off[i] = best.0;
    }
    let sm: Vec<f32> = (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(3), (i + 3).min(n - 1));
            off[a..=b].iter().sum::<f32>() / (b - a + 1) as f32
        })
        .collect();
    (0..n)
        .map(|i| {
            let (a, b) = (pts[i.saturating_sub(1)], pts[(i + 1).min(n - 1)]);
            let (tx, ty) = (b.0 - a.0, b.1 - a.1);
            let l = (tx * tx + ty * ty).sqrt().max(1e-3);
            let o = sm.get(i).copied().unwrap_or(0.0);
            (pts[i].0 - ty / l * o, pts[i].1 + tx / l * o)
        })
        .collect()
}

/// The pixel of `alive` farthest (in steps) from `from`, and every pixel's predecessor on the way.
fn farthest(alive: &std::collections::HashSet<usize>, from: usize, w: usize) -> (usize, std::collections::HashMap<usize, usize>) {
    let mut parent = std::collections::HashMap::new();
    let mut seen = std::collections::HashSet::new();
    seen.insert(from);
    let mut q = VecDeque::from([from]);
    let mut last = from;
    while let Some(i) = q.pop_front() {
        last = i;
        let (x, y) = ((i % w) as isize, (i / w) as isize);
        for dy in -2isize..=2 {
            for dx in -2isize..=2 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let (xx, yy) = (x + dx, y + dy);
                if xx < 0 || yy < 0 {
                    continue;
                }
                let j = yy as usize * w + xx as usize;
                if alive.contains(&j) && seen.insert(j) {
                    parent.insert(j, i);
                    q.push_back(j);
                }
            }
        }
    }
    (last, parent)
}

/// Moving average of a path (the pixel grid's staircase taken out), end points kept.
fn smooth_path(p: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let n = p.len();
    if n < 5 {
        return p.to_vec();
    }
    let k = 3usize;
    (0..n)
        .map(|i| {
            if i == 0 || i == n - 1 {
                return p[i];
            }
            let (a, b) = (i.saturating_sub(k), (i + k).min(n - 1));
            let m = (b - a + 1) as f32;
            let (sx, sy) = p[a..=b].iter().fold((0.0, 0.0), |s, q| (s.0 + q.0, s.1 + q.1));
            (sx / m, sy / m)
        })
        .collect()
}

/// Mean absolute change of heading between consecutive 8-pixel steps.
fn turn_per_step(p: &[(f32, f32)]) -> f32 {
    let mut total = 0.0;
    let mut n = 0;
    let head = |a: (f32, f32), b: (f32, f32)| (b.1 - a.1).atan2(b.0 - a.0);
    for w in p.windows(3) {
        let (h1, h2) = (head(w[0], w[1]), head(w[1], w[2]));
        let mut d = (h2 - h1).abs();
        if d > std::f32::consts::PI {
            d = 2.0 * std::f32::consts::PI - d;
        }
        total += d;
        n += 1;
    }
    if n == 0 { 0.0 } else { total / n as f32 }
}

/// The stretches of `pts` that are thin lines rather than the border between two areas: where the level beside the
/// line is about the same on both sides (the difference between the sides is small next to the line's contrast).
fn line_runs(r: &Ridges, pts: &[(f32, f32)], half_width: f32) -> Vec<std::ops::Range<usize>> {
    let n = pts.len();
    if n < 3 || r.w == 0 || r.h == 0 {
        return Vec::new();
    }
    let d = half_width + 3.5;
    let ok: Vec<bool> = (0..n)
        .map(|i| {
            let (a, b) = (pts[i.saturating_sub(1)], pts[(i + 1).min(n - 1)]);
            let (tx, ty) = (b.0 - a.0, b.1 - a.1);
            let l = (tx * tx + ty * ty).sqrt();
            if l < 1e-3 {
                return false;
            }
            let (nx, ny) = (-ty / l, tx / l);
            let p = pts[i];
            let c = r.luma_at(p.0, p.1);
            let (s1, s2) = (r.luma_at(p.0 + nx * d, p.1 + ny * d), r.luma_at(p.0 - nx * d, p.1 - ny * d));
            (s1 - s2).abs() <= 0.6 * (c - (s1 + s2) * 0.5).abs()
        })
        .collect();
    // a point is a line point when most of its neighbours are (a single bad sample does not cut a cable)
    let line: Vec<bool> = (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(4), (i + 4).min(n - 1));
            let good = ok.get(a..=b).map_or(0, |w| w.iter().filter(|v| **v).count());
            good * 10 >= (b - a + 1) * 6
        })
        .collect();
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        if line.get(i).copied().unwrap_or(false) {
            let s = i;
            while i < n && line.get(i).copied().unwrap_or(false) {
                i += 1;
            }
            runs.push(s..i);
        } else {
            i += 1;
        }
    }
    // short gaps (a strand of a rope, a bird on the wire) do not cut a cable in two
    let mut merged: Vec<std::ops::Range<usize>> = Vec::new();
    for r in runs {
        match merged.last_mut() {
            Some(last) if r.start.saturating_sub(last.end) <= 12 => last.end = r.end,
            _ => merged.push(r),
        }
    }
    merged
}

/// Lines shorter than this part of the long edge are checked by [`in_a_row`]; overhead wires that run side by side
/// are longer.
const ROW_MAX_LEN: f32 = 0.3;

/// `true` when two or more other lines of the same kind run parallel and close beside most of `pts`: the bars of a window grille or a
/// railing, the slats of a blind, the seams of decking. A cable hangs or lies by itself (or with one neighbour).
fn in_a_row(r: &Ridges, pts: &[(f32, f32)], half_width: f32) -> bool {
    let n = pts.len();
    if n < 8 {
        return false;
    }
    let near = half_width * 2.0 + 3.0;
    let far = (r.w.max(r.h) as f32 * 0.022).max(near + 12.0);
    let at = |q: (f32, f32)| r.sample(q.0 - 0.5, q.1 - 0.5);
    let own = pts.iter().map(|q| at(*q)).sum::<f32>() / n as f32;
    let floor = (own * 0.45).max(0.012);
    let (mut samples, mut crowded) = (0usize, 0usize);
    for i in (4..n - 4).step_by(3) {
        let (Some(&a), Some(&p), Some(&b)) = (pts.get(i - 4), pts.get(i), pts.get(i + 4)) else { continue };
        let (tx, ty) = (b.0 - a.0, b.1 - a.1);
        let l = (tx * tx + ty * ty).sqrt();
        if l < 1e-3 {
            continue;
        }
        let (nx, ny) = (-ty / l, tx / l);
        let mut beside = 0usize;
        // how much a line at offset `o` across stands out from the level 3 px either side of it (sign: dark or bright)
        let pol = |o: f32| {
            let g = |d: f32| r.luma_at(p.0 + nx * d, p.1 + ny * d);
            g(o) - 0.5 * (g(o + 3.0) + g(o - 3.0))
        };
        for sign in [1.0f32, -1.0] {
            let mut off = near;
            while off <= far {
                let q = |o: f32| (p.0 + sign * nx * o, p.1 + sign * ny * o);
                let s = at(q(off));
                let c = q(off);
                let parallel = c.0 >= 0.0
                    && c.1 >= 0.0
                    && (c.0 as usize) < r.w
                    && r.across.get(c.1 as usize * r.w + c.0 as usize).is_some_and(|(ax, ay)| (ax * nx + ay * ny).abs() > 0.9);
                if parallel && s >= floor && s >= at(q(off - 1.0)) && s > at(q(off + 1.0)) {
                    // only a neighbour of the same kind counts: dark beside dark, bright beside bright, about as strong
                    // (the two sides of a doorway or a wall edge beside a cable are not)
                    let (a, b) = (pol(0.0), pol(sign * off));
                    beside += usize::from(a * b > 0.0 && b.abs() > 0.5 * a.abs());
                    off += 4.0;
                } else {
                    off += 1.0;
                }
            }
        }
        samples += 1;
        crowded += usize::from(beside >= 2);
    }
    samples >= 4 && crowded * 2 > samples
}

/// `pts` continued past both ends by `by` pixels along the end tangent (the ridge fades before a line ends).
fn extend_ends(pts: &[(f32, f32)], by: f32, w: usize, h: usize) -> Vec<(f32, f32)> {
    let n = pts.len();
    if n < 4 {
        return pts.to_vec();
    }
    let tail = |a: (f32, f32), b: (f32, f32)| {
        let (tx, ty) = (b.0 - a.0, b.1 - a.1);
        let l = (tx * tx + ty * ty).sqrt().max(1e-3);
        (tx / l, ty / l)
    };
    let clamp = |q: (f32, f32)| (q.0.clamp(0.0, w as f32 - 0.01), q.1.clamp(0.0, h as f32 - 0.01));
    let mut out = Vec::with_capacity(n + 2 * (by as usize / 2 + 1));
    let k = 3.min(n - 1);
    let (dx, dy) = tail(pts[k], pts[0]);
    let steps = (by / 2.0).ceil() as usize;
    for s in (1..=steps).rev() {
        let q = (pts[0].0 + dx * 2.0 * s as f32, pts[0].1 + dy * 2.0 * s as f32);
        out.push(clamp(q));
    }
    out.extend_from_slice(pts);
    let (ex, ey) = tail(pts[n - 1 - k], pts[n - 1]);
    for s in 1..=steps {
        let q = (pts[n - 1].0 + ex * 2.0 * s as f32, pts[n - 1].1 + ey * 2.0 * s as f32);
        out.push(clamp(q));
    }
    out
}

/// The half width of the line along `pts`, measured: how far from the centre the level has fallen to half way between
/// the line and the level beside it (median over the path). `guess` is the scale's estimate, which sets where "beside" is.
pub(crate) fn measured_half_width(r: &Ridges, pts: &[(f32, f32)], guess: f32) -> Option<f32> {
    let n = pts.len();
    if n < 3 {
        return None;
    }
    let reach = guess + 3.5;
    let mut ws: Vec<f32> = Vec::new();
    for i in (0..n).step_by(3) {
        let (a, b) = (pts[i.saturating_sub(1)], pts[(i + 1).min(n - 1)]);
        let (tx, ty) = (b.0 - a.0, b.1 - a.1);
        let l = (tx * tx + ty * ty).sqrt();
        if l < 1e-3 {
            continue;
        }
        let (nx, ny) = (-ty / l, tx / l);
        let p = pts[i];
        let c = r.luma_at(p.0, p.1);
        let side = 0.5 * (r.luma_at(p.0 + nx * reach, p.1 + ny * reach) + r.luma_at(p.0 - nx * reach, p.1 - ny * reach));
        let contrast = c - side;
        if contrast.abs() < 0.02 {
            continue;
        }
        let mut half = [reach, reach];
        for (k, sign) in [1.0f32, -1.0].iter().enumerate() {
            let mut d = 0.0f32;
            while d < reach {
                let v = r.luma_at(p.0 + sign * nx * d, p.1 + sign * ny * d);
                if (v - side) / contrast < 0.5 {
                    if let Some(h) = half.get_mut(k) {
                        *h = d;
                    }
                    break;
                }
                d += 0.25;
            }
        }
        ws.push(0.5 * (half[0] + half[1]));
    }
    if ws.is_empty() {
        return None;
    }
    let mid = ws.len() / 2;
    let (_, m, _) = ws.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    Some((*m).max(0.8))
}

/// Move each point to the middle of the line across it: half way between the two places where the level has fallen to
/// half way between the line and the level beside it. (The ridge of a thick, textured cable wanders inside it.)
pub(crate) fn recentre(r: &Ridges, pts: &[(f32, f32)], guess: f32) -> Vec<(f32, f32)> {
    let n = pts.len();
    if n < 5 {
        return pts.to_vec();
    }
    let reach = guess + 3.5;
    let mut off = vec![0.0f32; n];
    let mut normals = vec![(0.0f32, 0.0f32); n];
    for i in 0..n {
        let (a, b) = (pts[i.saturating_sub(2)], pts[(i + 2).min(n - 1)]);
        let (tx, ty) = (b.0 - a.0, b.1 - a.1);
        let l = (tx * tx + ty * ty).sqrt();
        if l < 1e-3 {
            continue;
        }
        let (nx, ny) = (-ty / l, tx / l);
        if let Some(m) = normals.get_mut(i) {
            *m = (nx, ny);
        }
        let p = pts[i];
        let c = r.luma_at(p.0, p.1);
        let side = 0.5 * (r.luma_at(p.0 + nx * reach, p.1 + ny * reach) + r.luma_at(p.0 - nx * reach, p.1 - ny * reach));
        let contrast = c - side;
        if contrast.abs() < 0.02 {
            continue;
        }
        let mut cross = [None, None];
        for (k, sign) in [1.0f32, -1.0].iter().enumerate() {
            let mut d = 0.0f32;
            while d < reach {
                let v = r.luma_at(p.0 + sign * nx * d, p.1 + sign * ny * d);
                if (v - side) / contrast < 0.5 {
                    if let Some(c) = cross.get_mut(k) {
                        *c = Some(d);
                    }
                    break;
                }
                d += 0.25;
            }
        }
        if let (Some(a), Some(b)) = (cross[0], cross[1])
            && let Some(o) = off.get_mut(i)
        {
            *o = 0.5 * (a - b);
        }
    }
    (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(6), (i + 6).min(n - 1));
            let o = off.get(a..=b).map_or(0.0, |w| w.iter().sum::<f32>() / w.len() as f32);
            let (nx, ny) = normals.get(i).copied().unwrap_or((0.0, 0.0));
            (pts[i].0 + nx * o, pts[i].1 + ny * o)
        })
        .collect()
}
