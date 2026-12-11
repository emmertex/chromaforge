//! Path masks ([`crate::MaskShape::Path`]): a closed outline of anchors joined by straight edges or cubic Bézier
//! curves, drawn point by point or traced freehand (a lasso, smoothed into anchors here). Pure geometry: the
//! pipeline fills the outline ([`flatten`]) and softens its edge; the Masking tools edit the anchors.
//!
//! Coordinates are normalized to the uncropped oriented image, like every other mask shape. Original code.

use lcc_geom::Point;
use serde::{Deserialize, Serialize};

/// Anchors of one path.
pub const MAX_PATH_NODES: usize = 1_000;
/// Points of the polyline a path is filled as ([`flatten`]): enough for every anchor's curve at full detail.
pub const MAX_PATH_POLYLINE: usize = 64_000;
/// Line pieces each curved edge is drawn with by [`flatten`].
pub const CURVE_STEPS: usize = 24;
/// The widest Feather of a path (Feather 100), as a fraction of the photo's long edge: the soft band centred on the
/// outline is this wide.
pub const PATH_FEATHER_MAX: f64 = 0.10;
/// How far Grow ±100 moves a path's edge out (or in), as a fraction of the photo's long edge.
pub const PATH_GROW_MAX: f64 = 0.05;
/// Points of a freehand trace [`from_lasso`] reads: a longer trace is thinned evenly to this many first.
pub const MAX_LASSO_POINTS: usize = 8_000;

/// One anchor of a path: where it is and its two Bézier handles, each an offset from the anchor (zero: a corner on
/// that side). `h_in` shapes the edge arriving from the previous anchor, `h_out` the edge leaving for the next.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PathNode {
    pub at: Point,
    #[serde(skip_serializing_if = "is_origin")]
    pub h_in: Point,
    #[serde(skip_serializing_if = "is_origin")]
    pub h_out: Point,
}

fn is_origin(p: &Point) -> bool {
    p.x == 0.0 && p.y == 0.0
}

impl PathNode {
    /// A corner anchor (no handles).
    pub fn corner(at: Point) -> PathNode {
        PathNode { at, h_in: Point::default(), h_out: Point::default() }
    }

    /// A smooth anchor whose handles mirror each other: `h_out` leaving, its opposite arriving.
    pub fn smooth(at: Point, h_out: Point) -> PathNode {
        PathNode { at, h_in: Point::new(-h_out.x, -h_out.y), h_out }
    }

    /// Whether either handle bends an edge.
    pub fn is_curved(&self) -> bool {
        !is_origin(&self.h_in) || !is_origin(&self.h_out)
    }

    /// The arriving handle's end (absolute).
    pub fn in_handle(&self) -> Point {
        Point::new(self.at.x + self.h_in.x, self.at.y + self.h_in.y)
    }

    /// The leaving handle's end (absolute).
    pub fn out_handle(&self) -> Point {
        Point::new(self.at.x + self.h_out.x, self.at.y + self.h_out.y)
    }
}

fn lerp(a: Point, b: Point, t: f64) -> Point {
    Point::new(a.x + (b.x - a.x) * t, a.y + (b.y - a.y) * t)
}

fn cubic(p0: Point, p1: Point, p2: Point, p3: Point, t: f64) -> Point {
    let (a, b, c) = (lerp(p0, p1, t), lerp(p1, p2, t), lerp(p2, p3, t));
    lerp(lerp(a, b, t), lerp(b, c, t), t)
}

fn finite(p: Point) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

/// The closed outline of `nodes` as a polyline (the first point is not repeated at the end): each edge from an anchor
/// to the next, the last back to the first; straight when neither end has a handle on that side, otherwise a cubic
/// Bézier in [`CURVE_STEPS`] pieces. Anchors that are not numbers are left out, and the polyline stops at
/// [`MAX_PATH_POLYLINE`] points. Fewer than three anchors outline nothing (empty).
pub fn flatten(nodes: &[PathNode]) -> Vec<Point> {
    let nodes: Vec<&PathNode> = nodes.iter().filter(|n| finite(n.at)).take(MAX_PATH_NODES).collect();
    if nodes.len() < 3 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(nodes.len().saturating_mul(4).min(MAX_PATH_POLYLINE));
    for (i, a) in nodes.iter().enumerate() {
        let Some(b) = nodes.get((i + 1) % nodes.len()) else { break };
        out.push(a.at);
        let (c1, c2) = (a.out_handle(), b.in_handle());
        if is_origin(&a.h_out) && is_origin(&b.h_in) || !finite(c1) || !finite(c2) {
            continue;
        }
        for k in 1..CURVE_STEPS {
            if out.len() >= MAX_PATH_POLYLINE {
                return out;
            }
            out.push(cubic(a.at, c1, c2, b.at, k as f64 / CURVE_STEPS as f64));
        }
        if out.len() >= MAX_PATH_POLYLINE {
            break;
        }
    }
    out.truncate(MAX_PATH_POLYLINE);
    out
}

/// Every anchor made a corner (handles removed): the path's edges become straight lines (Straighten).
pub fn straighten(nodes: &mut [PathNode]) {
    for n in nodes {
        n.h_in = Point::default();
        n.h_out = Point::default();
    }
}

/// Square distance from `p` to the segment `a`–`b`.
fn seg_dist2(p: Point, a: Point, b: Point) -> f64 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 { (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
    let (qx, qy) = (a.x + dx * t - p.x, a.y + dy * t - p.y);
    qx * qx + qy * qy
}

/// The points of `pts` that keep its shape within `tol` (Ramer–Douglas–Peucker, iterative so a long trace cannot
/// overflow the stack). The first and last points always stay.
pub fn simplify(pts: &[Point], tol: f64) -> Vec<Point> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let tol2 = if tol.is_finite() { tol * tol } else { 0.0 };
    let mut keep = vec![false; pts.len()];
    let last = pts.len() - 1;
    if let Some(k) = keep.first_mut() {
        *k = true;
    }
    if let Some(k) = keep.get_mut(last) {
        *k = true;
    }
    let mut stack = vec![(0usize, last)];
    while let Some((s, e)) = stack.pop() {
        let (Some(&a), Some(&b)) = (pts.get(s), pts.get(e)) else { continue };
        let mut far = (0.0, 0usize);
        for (i, p) in pts.iter().enumerate().take(e).skip(s + 1) {
            let d = seg_dist2(*p, a, b);
            if d > far.0 {
                far = (d, i);
            }
        }
        if far.0 > tol2 && far.1 > s {
            if let Some(k) = keep.get_mut(far.1) {
                *k = true;
            }
            stack.push((s, far.1));
            stack.push((far.1, e));
        }
    }
    pts.iter().zip(&keep).filter(|(_, k)| **k).map(|(p, _)| *p).collect()
}

/// A freehand trace (a lasso: the pointer's positions while dragging, normalized) as an editable path: points that
/// are not numbers dropped, the trace simplified within `tol` (normalized units; about half a percent of the photo
/// suits a hand-drawn outline), and every anchor made smooth, its handles along the line through its neighbours
/// (Catmull–Rom), so the path follows the trace's curves with few anchors. At most [`MAX_PATH_NODES`] anchors (a
/// longer trace is simplified harder); fewer than three points give no path (empty).
pub fn from_lasso(trace: &[Point], tol: f64) -> Vec<PathNode> {
    let pts: Vec<Point> = trace.iter().copied().filter(|p| finite(*p)).collect();
    let step = pts.len().div_ceil(MAX_LASSO_POINTS).max(1);
    let pts: Vec<Point> = pts.into_iter().step_by(step).collect();
    if pts.len() < 3 {
        return Vec::new();
    }
    let mut tol = if tol.is_finite() && tol > 0.0 { tol } else { 0.005 };
    let mut kept = simplify(&pts, tol);
    // the trace's end returns to its start: one anchor there
    if kept.len() > 3 && kept.first().zip(kept.last()).is_some_and(|(a, b)| (a.x - b.x).hypot(a.y - b.y) < tol * 2.0) {
        kept.pop();
    }
    while kept.len() > MAX_PATH_NODES {
        tol *= 2.0;
        kept = simplify(&kept, tol);
    }
    if kept.len() < 3 {
        return Vec::new();
    }
    let n = kept.len();
    (0..n)
        .filter_map(|i| {
            let at = *kept.get(i)?;
            let prev = *kept.get((i + n - 1) % n)?;
            let next = *kept.get((i + 1) % n)?;
            Some(PathNode::smooth(at, Point::new((next.x - prev.x) / 6.0, (next.y - prev.y) / 6.0)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square() -> Vec<PathNode> {
        [(0.2, 0.2), (0.8, 0.2), (0.8, 0.8), (0.2, 0.8)].iter().map(|&(x, y)| PathNode::corner(Point::new(x, y))).collect()
    }

    #[test]
    fn a_corner_path_flattens_to_its_anchors() {
        let p = flatten(&square());
        assert_eq!(p.len(), 4);
    }

    #[test]
    fn curved_edges_pass_through_both_anchors_and_bend_between_them() {
        let mut nodes = square();
        if let Some(n) = nodes.first_mut() {
            *n = PathNode::smooth(n.at, Point::new(0.0, -0.2));
        }
        let p = flatten(&nodes);
        assert!(p.len() > 4);
        // the edge leaving the first anchor bulges above it
        assert!(p.iter().any(|q| q.y < 0.2));
    }

    #[test]
    fn too_few_or_hostile_anchors_outline_nothing() {
        assert!(flatten(&[]).is_empty());
        assert!(flatten(&square()[..2]).is_empty());
        let nan = PathNode::corner(Point::new(f64::NAN, 0.5));
        assert!(flatten(&[nan, nan, nan, nan]).is_empty());
        let huge = PathNode { at: Point::new(0.5, 0.5), h_in: Point::new(f64::INFINITY, 0.0), h_out: Point::new(1e308, -1e308) };
        let p = flatten(&[huge, huge, huge]);
        assert!(p.len() <= MAX_PATH_POLYLINE);
    }

    #[test]
    fn the_polyline_is_capped_for_any_number_of_anchors() {
        let n: Vec<PathNode> = (0..5000).map(|i| PathNode::smooth(Point::new(i as f64 * 1e-4, 0.5), Point::new(0.01, 0.01))).collect();
        assert!(flatten(&n).len() <= MAX_PATH_POLYLINE);
    }

    #[test]
    fn straighten_removes_every_handle() {
        let mut nodes = vec![PathNode::smooth(Point::new(0.1, 0.1), Point::new(0.1, 0.0)); 3];
        straighten(&mut nodes);
        assert!(nodes.iter().all(|n| !n.is_curved()));
    }

    #[test]
    fn a_lasso_circle_becomes_a_few_smooth_anchors_that_stay_on_it() {
        let trace: Vec<Point> = (0..=400)
            .map(|i| {
                let a = i as f64 / 400.0 * std::f64::consts::TAU;
                Point::new(0.5 + 0.3 * a.cos(), 0.5 + 0.3 * a.sin())
            })
            .collect();
        let nodes = from_lasso(&trace, 0.005);
        assert!((3..60).contains(&nodes.len()), "{} anchors", nodes.len());
        assert!(nodes.iter().all(|n| n.is_curved()));
        for p in flatten(&nodes) {
            let r = (p.x - 0.5).hypot(p.y - 0.5);
            assert!((r - 0.3).abs() < 0.02, "r = {r}");
        }
    }

    #[test]
    fn a_hostile_lasso_gives_no_path_or_a_capped_one() {
        assert!(from_lasso(&[], 0.01).is_empty());
        assert!(from_lasso(&[Point::new(f64::NAN, 1.0); 100], 0.01).is_empty());
        let zigzag: Vec<Point> = (0..200_000).map(|i| Point::new((i % 2) as f64, i as f64 * 1e-5)).collect();
        assert!(from_lasso(&zigzag, f64::NAN).len() <= MAX_PATH_NODES);
    }

    #[test]
    fn simplify_keeps_the_ends_and_drops_points_on_a_line() {
        let line: Vec<Point> = (0..100).map(|i| Point::new(i as f64 / 99.0, 0.5)).collect();
        assert_eq!(simplify(&line, 0.001).len(), 2);
    }
}
