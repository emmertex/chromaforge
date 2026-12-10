//! Snap a brush stroke to the cable under it: the least-cost path through the ridge response, kept in a corridor
//! around the stroke, from the strongest ridge near its start to the strongest ridge near its end.

use std::cmp::Ordering;
use std::collections::BinaryHeap;

use crate::detect::{Ridges, measured_half_width, recentre, refine, ridge_response};
use crate::{Cable, dist, resample, size_ok};

struct Node(f32, usize);

impl PartialEq for Node {
    fn eq(&self, o: &Self) -> bool {
        self.0.total_cmp(&o.0) == Ordering::Equal && self.1 == o.1
    }
}
impl Eq for Node {}
impl PartialOrd for Node {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Node {
    // reversed: the smallest cost first
    fn cmp(&self, o: &Self) -> Ordering {
        o.0.total_cmp(&self.0).then(o.1.cmp(&self.1))
    }
}

/// How much further than the stroke's `radius` the path may go: a quick stroke strays here and there, and a path held
/// to the radius there runs beside the cable and leaves a sliver of it. Staying near the stroke still costs less.
const STRAY: f32 = 1.75;

/// The cable under `stroke` (pixel coordinates in the luma buffer), looking about `radius` pixels from the stroke
/// (up to [`STRAY`] times that where the cable leads).
/// `None` when the stroke does not lie along a line (the caller keeps the stroke as drawn).
pub fn snap(w: usize, h: usize, luma: &[f32], stroke: &[(f32, f32)], radius: f32) -> Option<Cable> {
    if !size_ok(w, h, luma.len()) || stroke.len() < 2 || !radius.is_finite() || radius < 1.0 {
        return None;
    }
    if stroke.iter().any(|p| !(p.0.is_finite() && p.1.is_finite())) {
        return None;
    }
    // work on the box around the stroke only
    let wide = radius * STRAY;
    let pad = wide.ceil() + 8.0;
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in stroke {
        x0 = x0.min(p.0);
        y0 = y0.min(p.1);
        x1 = x1.max(p.0);
        y1 = y1.max(p.1);
    }
    let bx0 = ((x0 - pad).floor().max(0.0)) as usize;
    let by0 = ((y0 - pad).floor().max(0.0)) as usize;
    let bx1 = (((x1 + pad).ceil()).max(0.0) as usize).min(w);
    let by1 = (((y1 + pad).ceil()).max(0.0) as usize).min(h);
    if bx1 <= bx0 + 8 || by1 <= by0 + 8 {
        return None;
    }
    let (bw, bh) = (bx1 - bx0, by1 - by0);
    let mut crop = Vec::with_capacity(bw * bh);
    for y in by0..by1 {
        crop.extend_from_slice(luma.get(y * w + bx0..y * w + bx1)?);
    }
    let r: Ridges = ridge_response(bw, bh, &crop)?;
    let local: Vec<(f32, f32)> = stroke.iter().map(|p| (p.0 - bx0 as f32, p.1 - by0 as f32)).collect();
    // the corridor: pixels within `wide` of the stroke
    let dense = resample(&local, 1.0);
    let mut dist_to = vec![f32::MAX; bw * bh];
    let (reach, corridor) = (radius.ceil() as isize, wide.ceil() as isize);
    for p in &dense {
        let (cx, cy) = (p.0.floor() as isize, p.1.floor() as isize);
        for dy in -corridor..=corridor {
            for dx in -corridor..=corridor {
                let (x, y) = (cx + dx, cy + dy);
                if x < 0 || y < 0 || x >= bw as isize || y >= bh as isize {
                    continue;
                }
                let d = dist((x as f32 + 0.5, y as f32 + 0.5), *p);
                if d <= wide
                    && let Some(v) = dist_to.get_mut(y as usize * bw + x as usize)
                {
                    *v = v.min(d);
                }
            }
        }
    }
    let m = r.strength.iter().zip(&dist_to).filter(|(_, d)| **d < f32::MAX).map(|(s, _)| *s).fold(0.0f32, f32::max);
    if m < 0.004 {
        return None;
    }
    let best_near = |p: (f32, f32)| -> Option<usize> {
        let mut best: Option<(f32, usize)> = None;
        let (cx, cy) = (p.0.floor() as isize, p.1.floor() as isize);
        for dy in -reach..=reach {
            for dx in -reach..=reach {
                let (x, y) = (cx + dx, cy + dy);
                if x < 0 || y < 0 || x >= bw as isize || y >= bh as isize {
                    continue;
                }
                let i = y as usize * bw + x as usize;
                if dist_to.get(i).copied().unwrap_or(f32::MAX) == f32::MAX {
                    continue;
                }
                let s = r.strength.get(i).copied().unwrap_or(0.0);
                if best.is_none_or(|(b, _)| s > b) {
                    best = Some((s, i));
                }
            }
        }
        best.map(|b| b.1)
    };
    let start = best_near(*local.first()?)?;
    let goal = best_near(*local.last()?)?;
    let cost = |i: usize| -> f32 {
        let s = (r.strength.get(i).copied().unwrap_or(0.0) / m).clamp(0.0, 1.0);
        let d = dist_to.get(i).copied().unwrap_or(f32::MAX);
        1.0 / (0.04 + s) + 0.3 * d / radius
    };
    let mut best = vec![f32::MAX; bw * bh];
    let mut from = vec![usize::MAX; bw * bh];
    let mut heap = BinaryHeap::new();
    *best.get_mut(start)? = 0.0;
    heap.push(Node(0.0, start));
    while let Some(Node(c, i)) = heap.pop() {
        if i == goal {
            break;
        }
        if c > best.get(i).copied().unwrap_or(0.0) {
            continue;
        }
        let (x, y) = ((i % bw) as isize, (i / bw) as isize);
        for dy in -1isize..=1 {
            for dx in -1isize..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let (xx, yy) = (x + dx, y + dy);
                if xx < 0 || yy < 0 || xx >= bw as isize || yy >= bh as isize {
                    continue;
                }
                let j = yy as usize * bw + xx as usize;
                if dist_to.get(j).copied().unwrap_or(f32::MAX) == f32::MAX {
                    continue;
                }
                let step = if dx != 0 && dy != 0 { std::f32::consts::SQRT_2 } else { 1.0 };
                let nc = c + step * cost(j);
                if nc < best.get(j).copied().unwrap_or(0.0) {
                    if let (Some(b), Some(f)) = (best.get_mut(j), from.get_mut(j)) {
                        *b = nc;
                        *f = i;
                    }
                    heap.push(Node(nc, j));
                }
            }
        }
    }
    if from.get(goal).copied().unwrap_or(usize::MAX) == usize::MAX && goal != start {
        return None;
    }
    let mut path = vec![goal];
    let mut cur = goal;
    let mut guard = 0usize;
    while cur != start && guard < bw * bh {
        cur = from.get(cur).copied().filter(|f| *f != usize::MAX)?;
        path.push(cur);
        guard += 1;
    }
    path.reverse();
    let mean = path.iter().map(|&i| r.strength.get(i).copied().unwrap_or(0.0)).sum::<f32>() / path.len().max(1) as f32;
    // a stroke that is not along a line: the path wanders over weak ridges
    if mean < 0.3 * m || mean < 0.004 {
        return None;
    }
    let pts: Vec<(f32, f32)> = path.iter().map(|&i| ((i % bw) as f32 + 0.5, (i / bw) as f32 + 0.5)).collect();
    let mut sc = [0u32; 3];
    for &i in &path {
        if let Some(c) = r.scale.get(i).and_then(|s| sc.get_mut(*s as usize)) {
            *c += 1;
        }
    }
    let k = (0..3).max_by_key(|k| sc[*k]).unwrap_or(0);
    let sigma = crate::detect::SIGMAS.get(k).copied().unwrap_or(1.6);
    let guess = (sigma * 1.75).max(1.0);
    // the least-cost path can run along one edge of a thick cable: move it to the middle and measure the width
    // there, so the fill covers both edges
    let mut line = refine(&r, &resample(&smooth(&pts), 2.0));
    for _ in 0..3 {
        line = recentre(&r, &line, guess);
    }
    let half_width = measured_half_width(&r, &line, guess).unwrap_or(guess);
    let points = line.iter().map(|q| (q.0 + bx0 as f32, q.1 + by0 as f32)).collect();
    Some(Cable { points, half_width, strength: mean })
}

fn smooth(p: &[(f32, f32)]) -> Vec<(f32, f32)> {
    let n = p.len();
    if n < 5 {
        return p.to_vec();
    }
    (0..n)
        .map(|i| {
            if i == 0 || i == n - 1 {
                return p.get(i).copied().unwrap_or((0.0, 0.0));
            }
            let (a, b) = (i.saturating_sub(3), (i + 3).min(n - 1));
            let (mut sx, mut sy, mut m) = (0.0, 0.0, 0.0);
            for q in p.get(a..=b).unwrap_or_default() {
                sx += q.0;
                sy += q.1;
                m += 1.0;
            }
            (sx / m, sy / m)
        })
        .collect()
}
