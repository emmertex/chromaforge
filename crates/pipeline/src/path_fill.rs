//! Path masks ([`MaskShape::Path`](lcc_develop::MaskShape::Path)) drawn into an alpha plane: the outline
//! ([`lcc_develop::path_mask::flatten`]) mapped to output pixels, filled by the nonzero winding rule (so a lasso
//! that crosses itself still selects everything it loops around), then a signed distance to its edge (an exact
//! Euclidean distance transform of the fill, Felzenszwalb & Huttenlocher's lower-envelope method) gives Grow and a
//! Feather band centred on the outline. Linear in the pixels it covers, whatever the number of anchors.
//!
//! Original code; the distance transform is written from the published algorithm (Felzenszwalb & Huttenlocher,
//! "Distance Transforms of Sampled Functions", Theory of Computing 8, 2012).

use lcc_develop::PathNode;
use lcc_develop::path_mask::{MAX_PATH_POLYLINE, PATH_FEATHER_MAX, PATH_GROW_MAX, flatten};
use lcc_geom::Point;
use lcc_raster::Plane;
use lcc_raster::smoothstep as smooth;
use rayon::prelude::*;

use crate::for_rows;
use crate::geometry::Frame;

/// Longest outline piece, in normalized units, when a lens or perspective warp bends mask coordinates: the outline
/// is cut this fine before it is mapped, so its straight pieces follow the warp.
const WARP_STEP: f64 = 0.005;
const FAR: f32 = 1e20;

/// The alpha of a path with these anchors, Feather (0..100), Grow (−100..100) and Density (0..100) in a `w × h`
/// render of `frame`, into `out` (which is `w × h`, all zero).
#[allow(clippy::too_many_arguments)]
pub fn rasterize_path(nodes: &[PathNode], feather: f64, grow: f64, density: f64, frame: &Frame, w: usize, h: usize, out: &mut Plane) {
    if w == 0 || h == 0 || out.data.len() != w.saturating_mul(h) {
        return;
    }
    let density = (lcc_develop::clamp_finite(density, 0.0, 100.0, 100.0) / 100.0) as f32;
    if density <= 0.0 {
        return;
    }
    let mut poly = flatten(nodes);
    if poly.len() < 3 {
        return;
    }
    if frame.mask_warp().is_some() {
        poly = densify(&poly, WARP_STEP);
    }
    let to_out = frame.mask_to_out(w, h);
    let pts: Vec<(f64, f64)> = poly.iter().filter_map(|p| to_out(*p)).filter(|q| q.x.is_finite() && q.y.is_finite()).map(|q| (q.x, q.y)).collect();
    if pts.len() < 3 {
        return;
    }
    // output pixels per long-edge unit, measured where the path is (a crop or a zoomed window scales it)
    let Some(scale) = pixels_per_long(frame, &poly, w, h) else { return };
    let fw = (lcc_develop::clamp_finite(feather, 0.0, 100.0, 0.0) / 100.0 * PATH_FEATHER_MAX * scale) as f32;
    let g = (lcc_develop::clamp_finite(grow, -100.0, 100.0, 0.0) / 100.0 * PATH_GROW_MAX * scale) as f32;
    let half = fw * 0.5 + 0.5;
    // how far from the outline anything changes; a window of a huge zoom keeps its margin within half a side so its
    // work stays near its own size (a pixel's distance farther than that is only approximate)
    let side = w.max(h) as f64;
    let reach = (f64::from(g.abs() + half) + 2.0).min(side * 0.5).ceil();
    let (mut bx0, mut by0, mut bx1, mut by1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in &pts {
        (bx0, by0, bx1, by1) = (bx0.min(x), by0.min(y), bx1.max(x), by1.max(y));
    }
    let x0 = (bx0 - reach).floor().max(-reach);
    let y0 = (by0 - reach).floor().max(-reach);
    let x1 = (bx1 + reach).ceil().min(w as f64 + reach);
    let y1 = (by1 + reach).ceil().min(h as f64 + reach);
    if !(x1 > x0 && y1 > y0) {
        return;
    }
    let (rw, rh) = ((x1 - x0) as usize, (y1 - y0) as usize);
    if rw == 0 || rh == 0 || rw.saturating_mul(rh) > (w + 2 * reach as usize).saturating_mul(h + 2 * reach as usize) {
        return;
    }
    let inside = fill_nonzero(&pts, x0, y0, rw, rh);
    // squared distance from each pixel to the nearest pixel of the other side
    let to_in = edt(&inside, rw, rh, true);
    let to_out_side = edt(&inside, rw, rh, false);
    let (ox, oy) = (x0 as isize, y0 as isize);
    for_rows(&mut out.data, w, |y, row| {
        let ry = y as isize - oy;
        if ry < 0 || ry >= rh as isize {
            return;
        }
        let base = ry as usize * rw;
        for (x, v) in row.iter_mut().enumerate() {
            let rx = x as isize - ox;
            if rx < 0 || rx >= rw as isize {
                continue;
            }
            let i = base + rx as usize;
            let (Some(&ins), Some(&di), Some(&dout)) = (inside.get(i), to_in.get(i), to_out_side.get(i)) else { continue };
            let sd = if ins { dout.sqrt() - 0.5 } else { 0.5 - di.sqrt() };
            *v = smooth(-half, half, sd + g) * density;
        }
    });
}

/// The polyline (closed) cut so no piece is longer than `step`, within [`MAX_PATH_POLYLINE`] points.
fn densify(poly: &[Point], step: f64) -> Vec<Point> {
    let n = poly.len();
    let mut out = Vec::with_capacity(n.saturating_mul(2).min(MAX_PATH_POLYLINE));
    for (i, a) in poly.iter().enumerate() {
        let Some(b) = poly.get((i + 1) % n) else { break };
        out.push(*a);
        let len = (b.x - a.x).hypot(b.y - a.y);
        let k = (len / step).ceil();
        if !k.is_finite() || k < 2.0 {
            continue;
        }
        let room = MAX_PATH_POLYLINE.saturating_sub(out.len() + (n - i));
        let k = (k as usize).min(room / n.max(1) + 1).max(1);
        for j in 1..k {
            let t = j as f64 / k as f64;
            out.push(Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t));
        }
    }
    out
}

/// Output pixels per long-edge unit near the path's anchors (the mean of a step along x and along y from their
/// centre); `None` when the frame gives no finite, positive scale there.
fn pixels_per_long(frame: &Frame, poly: &[Point], w: usize, h: usize) -> Option<f64> {
    let n = poly.len() as f64;
    let c = poly.iter().fold(Point::new(0.0, 0.0), |s, p| Point::new(s.x + p.x / n, s.y + p.y / n));
    let l = frame.ow.max(frame.oh);
    if !(l > 0.0 && frame.ow > 0.0 && frame.oh > 0.0) {
        return None;
    }
    let d = 1e-3;
    let to_out = frame.mask_to_out(w, h);
    let at = to_out(c)?;
    let ax = to_out(Point::new(c.x + d * l / frame.ow, c.y))?;
    let ay = to_out(Point::new(c.x, c.y + d * l / frame.oh))?;
    let s = ((ax.x - at.x).hypot(ax.y - at.y) + (ay.x - at.x).hypot(ay.y - at.y)) / (2.0 * d);
    (s.is_finite() && s > 0.0).then_some(s)
}

/// Which pixels of the `rw × rh` region whose corner is output pixel (`x0`, `y0`) lie inside `pts` (closed), by the
/// nonzero winding rule at pixel centres.
fn fill_nonzero(pts: &[(f64, f64)], x0: f64, y0: f64, rw: usize, rh: usize) -> Vec<bool> {
    // per row of the region, where edges cross its centre line and which way they go
    let mut rows: Vec<Vec<(f64, i32)>> = vec![Vec::new(); rh];
    let n = pts.len();
    for (i, &(ax, ay)) in pts.iter().enumerate() {
        let Some(&(bx, by)) = pts.get((i + 1) % n) else { break };
        if ay == by {
            continue;
        }
        let (dir, (lx, ly), (hx, hy)) = if ay < by { (1, (ax, ay), (bx, by)) } else { (-1, (bx, by), (ax, ay)) };
        // rows whose centre y0 + r + 0.5 is in [ly, hy)
        let r0 = (ly - y0 - 0.5).ceil().max(0.0);
        let r1 = (hy - y0 - 0.5).ceil().min(rh as f64);
        if r1.partial_cmp(&r0) != Some(std::cmp::Ordering::Greater) {
            continue;
        }
        for r in r0 as usize..r1 as usize {
            let cy = y0 + r as f64 + 0.5;
            let x = lx + (cy - ly) * (hx - lx) / (hy - ly);
            if let Some(row) = rows.get_mut(r) {
                row.push((x, dir));
            }
        }
    }
    let mut inside = vec![false; rw.saturating_mul(rh)];
    inside.par_chunks_mut(rw.max(1)).zip(rows.par_iter_mut()).for_each(|(line, xs)| {
        xs.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut wind = 0;
        for pair in xs.windows(2) {
            let (Some(a), Some(b)) = (pair.first(), pair.get(1)) else { continue };
            wind += a.1;
            if wind == 0 {
                continue;
            }
            // pixels whose centre x0 + c + 0.5 lies in [a, b)
            let c0 = (a.0 - x0 - 0.5).ceil().max(0.0);
            let c1 = (b.0 - x0 - 0.5).ceil().min(rw as f64);
            if c1 > c0 {
                for v in line.iter_mut().take(c1 as usize).skip(c0 as usize) {
                    *v = true;
                }
            }
        }
    });
    inside
}

/// Squared Euclidean distance (pixels) from each pixel of the `rw × rh` region to the nearest pixel whose `inside`
/// is `to`: 0 on those pixels, [`FAR`]-ish where there are none.
fn edt(inside: &[bool], rw: usize, rh: usize, to: bool) -> Vec<f32> {
    let mut d: Vec<f32> = inside.iter().map(|&v| if v == to { 0.0 } else { FAR }).collect();
    // columns: transpose, run along rows, transpose back (rows are contiguous, so this parallelizes)
    let mut t = transpose(&d, rw, rh);
    t.par_chunks_mut(rh.max(1)).for_each(edt_1d);
    d = transpose(&t, rh, rw);
    d.par_chunks_mut(rw.max(1)).for_each(edt_1d);
    d
}

fn transpose(src: &[f32], w: usize, h: usize) -> Vec<f32> {
    let mut out = vec![0.0; src.len()];
    out.par_chunks_mut(h.max(1)).enumerate().for_each(|(x, col)| {
        for (y, v) in col.iter_mut().enumerate() {
            if let Some(s) = src.get(y * w + x) {
                *v = *s;
            }
        }
    });
    out
}

/// One line of the squared distance transform in place: `f[q] ← min_p (f[p] + (q − p)²)`.
fn edt_1d(f: &mut [f32]) {
    let n = f.len();
    if n == 0 {
        return;
    }
    let src: Vec<f64> = f.iter().map(|&v| f64::from(v)).collect();
    let fv = |i: usize| src.get(i).copied().unwrap_or(f64::from(FAR));
    // the lower envelope: its parabolas' vertices `v[..=k]`, parabola j ruling from z[j] to z[j + 1]
    let mut v = vec![0usize; n];
    let mut z = vec![f64::INFINITY; n + 1];
    if let Some(z0) = z.first_mut() {
        *z0 = f64::NEG_INFINITY;
    }
    let mut k = 0usize;
    for q in 1..n {
        let mut s;
        loop {
            let p = v.get(k).copied().unwrap_or(0);
            s = ((fv(q) + (q * q) as f64) - (fv(p) + (p * p) as f64)) / (2.0 * (q as f64 - p as f64));
            // (z[0] is −∞, so this stops at k = 0)
            if k > 0 && s <= z.get(k).copied().unwrap_or(f64::NEG_INFINITY) {
                k -= 1;
            } else {
                break;
            }
        }
        if k == 0 && s <= z.first().copied().unwrap_or(f64::NEG_INFINITY) {
            continue;
        }
        k += 1;
        if let Some(x) = v.get_mut(k) {
            *x = q;
        }
        if let Some(x) = z.get_mut(k) {
            *x = s;
        }
        if let Some(x) = z.get_mut(k + 1) {
            *x = f64::INFINITY;
        }
    }
    k = 0;
    for (q, out) in f.iter_mut().enumerate() {
        while z.get(k + 1).is_some_and(|&b| b < q as f64) {
            k += 1;
        }
        let p = v.get(k).copied().unwrap_or(0);
        let dq = q as f64 - p as f64;
        *out = (dq * dq + fv(p)).min(f64::from(FAR)) as f32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_develop::DevelopSettings;

    fn square(x0: f64, y0: f64, x1: f64, y1: f64) -> Vec<PathNode> {
        [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].iter().map(|&(x, y)| PathNode::corner(Point::new(x, y))).collect()
    }

    fn render(nodes: &[PathNode], feather: f64, grow: f64, density: f64, w: usize, h: usize) -> Plane {
        let frame = Frame::new(w, h, &DevelopSettings::default(), false);
        let mut out = Plane::new(w, h);
        rasterize_path(nodes, feather, grow, density, &frame, w, h, &mut out);
        out
    }

    fn at(p: &Plane, x: usize, y: usize) -> f32 {
        p.data.get(y * p.width + x).copied().unwrap_or(f32::NAN)
    }

    #[test]
    fn a_path_selects_its_inside_and_nothing_outside() {
        let p = render(&square(0.25, 0.25, 0.75, 0.75), 0.0, 0.0, 100.0, 200, 100);
        assert_eq!(at(&p, 100, 50), 1.0);
        assert_eq!(at(&p, 10, 10), 0.0);
        assert_eq!(at(&p, 190, 50), 0.0);
        // half the frame is inside, give or take the edge pixels
        let sum: f32 = p.data.iter().sum();
        assert!((sum - 5000.0).abs() < 200.0, "{sum}");
    }

    #[test]
    fn feather_softens_the_edge_on_both_sides_and_keeps_the_middle() {
        let hard = render(&square(0.25, 0.25, 0.75, 0.75), 0.0, 0.0, 100.0, 400, 400);
        let soft = render(&square(0.25, 0.25, 0.75, 0.75), 100.0, 0.0, 100.0, 400, 400);
        // the band is 10 % of the long edge (40 px) centred on the outline at x = 100
        assert!(at(&soft, 85, 200) > 0.0 && at(&soft, 85, 200) < 0.5);
        assert!(at(&soft, 115, 200) > 0.5 && at(&soft, 115, 200) < 1.0);
        assert!((at(&soft, 100, 200) - 0.5).abs() < 0.1);
        assert_eq!(at(&soft, 200, 200), 1.0);
        assert_eq!(at(&hard, 85, 200), 0.0);
    }

    #[test]
    fn grow_moves_the_edge_out_or_in_and_density_scales_the_selection() {
        let out = render(&square(0.25, 0.25, 0.75, 0.75), 0.0, 100.0, 100.0, 400, 400);
        let inn = render(&square(0.25, 0.25, 0.75, 0.75), 0.0, -100.0, 100.0, 400, 400);
        // ±5 % of 400 px: 20 px
        assert_eq!(at(&out, 85, 200), 1.0);
        assert_eq!(at(&inn, 110, 200), 0.0);
        assert_eq!(at(&inn, 200, 200), 1.0);
        let half = render(&square(0.25, 0.25, 0.75, 0.75), 0.0, 0.0, 50.0, 100, 100);
        assert_eq!(at(&half, 50, 50), 0.5);
    }

    #[test]
    fn a_path_reaching_past_the_frame_stays_selected_to_the_border() {
        let p = render(&square(-0.5, -0.5, 0.5, 1.5), 100.0, 0.0, 100.0, 200, 200);
        assert_eq!(at(&p, 0, 100), 1.0);
        assert_eq!(at(&p, 50, 0), 1.0);
    }

    #[test]
    fn hostile_paths_never_panic_or_give_non_numbers() {
        let huge = PathNode { at: Point::new(1e300, -1e300), h_in: Point::new(f64::NAN, 1.0), h_out: Point::new(f64::INFINITY, 0.0) };
        let cases: Vec<Vec<PathNode>> = vec![
            vec![],
            square(0.5, 0.5, 0.5, 0.5),
            vec![huge; 5],
            square(-16.0, -16.0, 16.0, 16.0),
            (0..1000).map(|i| PathNode::smooth(Point::new((i % 7) as f64 / 7.0, (i % 11) as f64 / 11.0), Point::new(0.3, -0.2))).collect(),
        ];
        for nodes in &cases {
            for (f, g, d) in [(0.0, 0.0, 100.0), (f64::NAN, f64::INFINITY, f64::NAN), (1e9, -1e9, 1e9), (100.0, 100.0, 0.0)] {
                for (w, h) in [(0, 0), (1, 1), (64, 3), (120, 80)] {
                    let p = render(nodes, f, g, d, w, h);
                    assert!(p.data.iter().all(|v| v.is_finite() && (0.0..=1.0).contains(v)));
                }
            }
        }
    }

    #[test]
    fn the_1d_transform_is_the_squared_distance_to_the_nearest_zero() {
        let mut f = vec![FAR, FAR, 0.0, FAR, FAR, FAR, 0.0, FAR];
        edt_1d(&mut f);
        assert_eq!(f, vec![4.0, 1.0, 0.0, 1.0, 4.0, 1.0, 0.0, 1.0]);
        let mut none = vec![FAR; 5];
        edt_1d(&mut none);
        assert!(none.iter().all(|v| *v >= FAR * 0.5));
    }

    #[test]
    fn the_2d_transform_matches_brute_force() {
        let (w, h) = (23, 17);
        let inside: Vec<bool> = (0..w * h).map(|i| (i * 7919) % 13 == 0).collect();
        let d = edt(&inside, w, h, true);
        for y in 0..h {
            for x in 0..w {
                let mut best = f32::MAX;
                for (j, _) in inside.iter().enumerate().filter(|(_, v)| **v) {
                    let (dx, dy) = ((j % w) as f32 - x as f32, (j / w) as f32 - y as f32);
                    best = best.min(dx * dx + dy * dy);
                }
                assert_eq!(d[y * w + x], best, "at {x},{y}");
            }
        }
    }

    #[test]
    fn a_self_crossing_loop_fills_by_winding() {
        // a square traced twice the same way round: winding 2 inside, still selected
        let sq = [(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0)];
        let twice: Vec<(f64, f64)> = sq.iter().chain(sq.iter()).copied().collect();
        let m = fill_nonzero(&twice, 0.0, 0.0, 10, 10);
        assert!(m[5 * 10 + 5]);
        assert!(!m[0]);
        assert_eq!(m.iter().filter(|v| **v).count(), 36);
    }

    #[test]
    fn densify_bounds_its_pieces_and_its_size() {
        let p = vec![Point::new(0.0, 0.0), Point::new(1.0, 0.0), Point::new(1.0, 1.0)];
        let d = densify(&p, 0.1);
        assert!(d.len() >= 30);
        let big = vec![Point::new(0.0, 0.0), Point::new(1e9, 0.0), Point::new(1e9, 1e9)];
        assert!(densify(&big, 1e-9).len() <= MAX_PATH_POLYLINE);
    }
}
