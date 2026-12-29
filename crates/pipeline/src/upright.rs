//! Upright: automatic perspective correction.
//!
//! 1. **Line segments** — our own gradient-based detector: pixels with a strong luminance gradient are grown into
//!    regions of consistent level-line orientation (seeded from the strongest gradients), and each elongated region
//!    is fitted with a segment (weighted principal axis).
//! 2. **Vanishing points** — near-vertical and near-horizontal segments are grouped; for each family a RANSAC over
//!    segment pairs finds the point (possibly at infinity) most segments point at, refined by weighted least squares
//!    (smallest eigenvector of `Σ w·l·lᵀ` over the inlier lines).
//! 3. **Correction** — a virtual camera rotation `K·R·K⁻¹` that sends the vertical vanishing direction to the image
//!    y axis (and, for Full, the horizontal one to the x axis, with the focal length estimated from their
//!    orthogonality when possible); Level is a pure rotation.
//!
//! Guided Upright solves the same problem from up to four user-drawn guides.
//!
//! Coordinates: centred, `(p − centre) / (long edge / 2)` of the lens-corrected image, so results are independent
//! of the analysis resolution. Results map lens-corrected → transformed coordinates.

use std::borrow::Cow;
use std::sync::Mutex;

use lcc_develop::{Crop, DevelopSettings, Geometry, Upright};
use lcc_geom::{Homography, Point};
use lcc_raster::{Plane, Rgb32f};

use crate::SourceInfo;

use crate::transform::{DEFAULT_FOCAL, Mat3, recentre, rotation_homography};

/// A detected (or user-drawn) line segment in centred coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Segment {
    pub a: Point,
    pub b: Point,
}

impl Segment {
    pub fn len(&self) -> f64 {
        self.a.dist(self.b)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0.0
    }
    fn mid(&self) -> Point {
        self.a.lerp(self.b, 0.5)
    }
    /// Homogeneous line through the endpoints, normalized so (a, b) is a unit normal.
    fn line(&self) -> [f64; 3] {
        let l = cross([self.a.x, self.a.y, 1.0], [self.b.x, self.b.y, 1.0]);
        let n = l[0].hypot(l[1]).max(1e-12);
        [l[0] / n, l[1] / n, l[2] / n]
    }
    /// Angle from vertical in degrees (0 = vertical), folded to 0..90.
    fn tilt_from_vertical(&self) -> f64 {
        let (dx, dy) = (self.b.x - self.a.x, self.b.y - self.a.y);
        dx.abs().atan2(dy.abs()).to_degrees()
    }
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn norm(a: [f64; 3]) -> [f64; 3] {
    let n = dot(a, a).sqrt().max(1e-300);
    [a[0] / n, a[1] / n, a[2] / n]
}

// ------------------------------------------------------------------------------------------ segments

/// Detect line segments in a luminance plane (any scale; values roughly 0..1, perceptual). Returns segments in
/// centred coordinates of the plane.
pub fn detect_segments(lum: &Plane) -> Vec<Segment> {
    let (w, h) = (lum.width, lum.height);
    if w < 16 || h < 16 {
        return Vec::new();
    }
    let img = lcc_raster::blur::gaussian(lum, 0.8);
    let at = |x: usize, y: usize| img.data[y * w + x];
    let n = w * h;
    let mut mag = vec![0.0f32; n];
    let mut ang = vec![0.0f32; n]; // level-line angle (gradient + 90°), radians, mod π
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let gx = (at(x + 1, y - 1) + 2.0 * at(x + 1, y) + at(x + 1, y + 1)) - (at(x - 1, y - 1) + 2.0 * at(x - 1, y) + at(x - 1, y + 1));
            let gy = (at(x - 1, y + 1) + 2.0 * at(x, y + 1) + at(x + 1, y + 1)) - (at(x - 1, y - 1) + 2.0 * at(x, y - 1) + at(x + 1, y - 1));
            let m = gx.hypot(gy) / 8.0;
            mag[y * w + x] = m;
            ang[y * w + x] = (gy.atan2(gx) + std::f32::consts::FRAC_PI_2).rem_euclid(std::f32::consts::PI);
        }
    }
    // adaptive threshold: strong edges relative to the image's own contrast
    let mut sorted: Vec<f32> = mag.iter().copied().filter(|m| *m > 1e-4).collect();
    if sorted.len() < 32 {
        return Vec::new();
    }
    sorted.sort_by(f32::total_cmp);
    let p90 = sorted[sorted.len() * 9 / 10];
    // a quarter of the 90th percentile: a post's edge against foliage stays in
    let thr = (p90 * 0.25).max(0.008);
    let mut order: Vec<u32> = (0..n as u32).filter(|&i| mag[i as usize] > thr).collect();
    order.sort_by(|&a, &b| mag[b as usize].total_cmp(&mag[a as usize]));
    let mut used = vec![false; n];
    let tol = 22.5f32.to_radians();
    let min_len = 0.04 * w.max(h) as f64;
    let half_long = w.max(h) as f64 / 2.0;
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let mut out = Vec::new();
    let mut stack: Vec<usize> = Vec::new();
    let mut region: Vec<usize> = Vec::new();
    for &seed in &order {
        let seed = seed as usize;
        if used[seed] {
            continue;
        }
        used[seed] = true;
        region.clear();
        region.push(seed);
        stack.clear();
        stack.push(seed);
        // region angle via doubled-angle mean
        let (mut sc, mut ss) = ((2.0 * ang[seed]).cos(), (2.0 * ang[seed]).sin());
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            let ra = ss.atan2(sc) / 2.0;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if nx < 1 || ny < 1 || nx >= w as i32 - 1 || ny >= h as i32 - 1 {
                        continue;
                    }
                    let j = ny as usize * w + nx as usize;
                    if used[j] || mag[j] <= thr {
                        continue;
                    }
                    let mut d = (ang[j] - ra).abs() % std::f32::consts::PI;
                    if d > std::f32::consts::FRAC_PI_2 {
                        d = std::f32::consts::PI - d;
                    }
                    if d > tol {
                        continue;
                    }
                    used[j] = true;
                    region.push(j);
                    stack.push(j);
                    sc += (2.0 * ang[j]).cos();
                    ss += (2.0 * ang[j]).sin();
                }
            }
        }
        if region.len() < 12 {
            continue;
        }
        // weighted principal axis
        let (mut sw, mut mx, mut my) = (0.0f64, 0.0f64, 0.0f64);
        for &i in &region {
            let wt = mag[i] as f64;
            sw += wt;
            mx += wt * (i % w) as f64;
            my += wt * (i / w) as f64;
        }
        mx /= sw;
        my /= sw;
        let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
        for &i in &region {
            let wt = mag[i] as f64;
            let (dx, dy) = ((i % w) as f64 - mx, (i / w) as f64 - my);
            sxx += wt * dx * dx;
            syy += wt * dy * dy;
            sxy += wt * dx * dy;
        }
        let theta = 0.5 * (2.0 * sxy).atan2(sxx - syy);
        let (ux, uy) = (theta.cos(), theta.sin());
        let (mut lo, mut hi, mut wlo, mut whi) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        for &i in &region {
            let (dx, dy) = ((i % w) as f64 - mx, (i / w) as f64 - my);
            let t = dx * ux + dy * uy;
            let s = -dx * uy + dy * ux;
            lo = lo.min(t);
            hi = hi.max(t);
            wlo = wlo.min(s);
            whi = whi.max(s);
        }
        let (len, width) = (hi - lo, (whi - wlo).max(1.0));
        if len < min_len || len / width < 5.0 {
            continue;
        }
        let a = Point::new((mx + 0.5 + ux * lo - cx) / half_long, (my + 0.5 + uy * lo - cy) / half_long);
        let b = Point::new((mx + 0.5 + ux * hi - cx) / half_long, (my + 0.5 + uy * hi - cy) / half_long);
        out.push(Segment { a, b });
    }
    out
}

// ------------------------------------------------------------------------------------------ vanishing points

/// Angular error (radians) between a segment and the direction from its midpoint to the (homogeneous) point `v`.
fn vp_error(s: &Segment, v: [f64; 3]) -> f64 {
    let m = s.mid();
    let (dx, dy) = (v[0] - m.x * v[2], v[1] - m.y * v[2]);
    let (sx, sy) = (s.b.x - s.a.x, s.b.y - s.a.y);
    let d = dx.hypot(dy);
    if d < 1e-12 {
        return 0.0;
    }
    let c = ((dx * sx + dy * sy) / (d * sx.hypot(sy).max(1e-12))).abs().min(1.0);
    c.acos()
}

/// Smallest eigenvector of a symmetric 3×3 matrix (Jacobi rotations).
fn smallest_eigvec(m: Mat3) -> [f64; 3] {
    let mut a = m;
    let mut v = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..50 {
        let (mut p, mut q, mut big) = (0, 1, 0.0);
        for i in 0..3 {
            for j in i + 1..3 {
                if a[i][j].abs() > big {
                    big = a[i][j].abs();
                    p = i;
                    q = j;
                }
            }
        }
        if big < 1e-15 {
            break;
        }
        let theta = (a[q][q] - a[p][p]) / (2.0 * a[p][q]);
        let t = theta.signum() / (theta.abs() + (theta * theta + 1.0).sqrt());
        let t = if theta == 0.0 { 1.0 } else { t };
        let c = 1.0 / (t * t + 1.0).sqrt();
        let s = t * c;
        for k in 0..3 {
            let (akp, akq) = (a[k][p], a[k][q]);
            a[k][p] = c * akp - s * akq;
            a[k][q] = s * akp + c * akq;
        }
        for k in 0..3 {
            let (apk, aqk) = (a[p][k], a[q][k]);
            a[p][k] = c * apk - s * aqk;
            a[q][k] = s * apk + c * aqk;
        }
        for row in v.iter_mut() {
            let (vp, vq) = (row[p], row[q]);
            row[p] = c * vp - s * vq;
            row[q] = s * vp + c * vq;
        }
    }
    let i = (0..3).min_by(|&i, &j| a[i][i].total_cmp(&a[j][j])).unwrap_or(0);
    norm([v[0][i], v[1][i], v[2][i]])
}

/// Least-squares vanishing point of `segs` (weights = lengths).
fn refine_vp(segs: &[&Segment]) -> [f64; 3] {
    let mut m = [[0.0; 3]; 3];
    for s in segs {
        let l = s.line();
        let w = s.len();
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] += w * l[i] * l[j];
            }
        }
    }
    smallest_eigvec(m)
}

/// The dominant vanishing point of a segment family: RANSAC over pairs, then least squares on the inliers.
/// Returns the point and the total inlier length, or None with fewer than two consistent segments.
pub fn vanishing_point(segs: &[Segment]) -> Option<([f64; 3], f64)> {
    vanishing_point_where(segs, |_| true)
}

/// [`vanishing_point`] among the candidate points `ok` accepts.
fn vanishing_point_where(segs: &[Segment], ok: impl Fn([f64; 3]) -> bool) -> Option<([f64; 3], f64)> {
    if segs.len() < 2 {
        return None;
    }
    let thr = 1.5f64.to_radians();
    let score = |v: [f64; 3]| -> f64 { segs.iter().map(|s| if vp_error(s, v) < thr { s.len() } else { 0.0 }).sum() };
    // deterministic pair sampling, longest segments first
    let mut idx: Vec<usize> = (0..segs.len()).collect();
    idx.sort_by(|&a, &b| segs[b].len().total_cmp(&segs[a].len()));
    idx.truncate(60);
    let mut best: Option<([f64; 3], f64)> = None;
    for (k, &i) in idx.iter().enumerate() {
        for &j in &idx[k + 1..] {
            let v = cross(segs[i].line(), segs[j].line());
            if dot(v, v) < 1e-24 {
                continue;
            }
            let v = norm(v);
            if !ok(v) {
                continue;
            }
            let sc = score(v);
            if best.is_none_or(|b| sc > b.1) {
                best = Some((v, sc));
            }
        }
    }
    let (v, _) = best?;
    let inl: Vec<&Segment> = segs.iter().filter(|s| vp_error(s, v) < thr * 2.0).collect();
    if inl.len() < 2 {
        return None;
    }
    let v = refine_vp(&inl);
    let total: f64 = segs.iter().filter(|s| vp_error(s, v) < thr * 2.0).map(|s| s.len()).sum();
    let count = segs.iter().filter(|s| vp_error(s, v) < thr * 2.0).count();
    (count >= 2).then_some((v, total))
}

// ------------------------------------------------------------------------------------------ solving

/// Direction (camera frame) of a vanishing point for focal length `f`.
fn direction(v: [f64; 3], f: f64) -> [f64; 3] {
    norm([v[0] / f, v[1] / f, v[2]])
}

/// The rotation (rows) taking unit vector `a` to unit vector `b` (Rodrigues; minimal angle).
fn rotation_between(a: [f64; 3], b: [f64; 3]) -> Mat3 {
    let axis = cross(a, b);
    let s = dot(axis, axis).sqrt();
    let c = dot(a, b);
    if s < 1e-12 {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }
    let k = [axis[0] / s, axis[1] / s, axis[2] / s];
    let kx = [[0.0, -k[2], k[1]], [k[2], 0.0, -k[0]], [-k[1], k[0], 0.0]];
    let mut r = [[0.0; 3]; 3];
    for i in 0..3 {
        for j in 0..3 {
            let kk: f64 = (0..3).map(|m| kx[i][m] * kx[m][j]).sum();
            r[i][j] = if i == j { 1.0 } else { 0.0 } + s * kx[i][j] + (1.0 - c) * kk;
        }
    }
    r
}

fn rotation_angle(r: &Mat3) -> f64 {
    ((r[0][0] + r[1][1] + r[2][2] - 1.0) / 2.0).clamp(-1.0, 1.0).acos()
}

/// Vertical correction: send the vertical vanishing direction to the image y axis.
fn solve_vertical(v: [f64; 3], f: f64) -> Mat3 {
    let mut d = direction(v, f);
    if d[1] < 0.0 {
        d = [-d[0], -d[1], -d[2]];
    }
    rotation_between(d, [0.0, 1.0, 0.0])
}

/// Full correction: vertical direction → y, horizontal direction → x (Gram–Schmidt).
fn solve_full(v: [f64; 3], hz: [f64; 3], f: f64) -> Mat3 {
    let mut dv = direction(v, f);
    if dv[1] < 0.0 {
        dv = [-dv[0], -dv[1], -dv[2]];
    }
    let mut dh = direction(hz, f);
    if dh[0] < 0.0 {
        dh = [-dh[0], -dh[1], -dh[2]];
    }
    let p = dot(dh, dv);
    let r1 = norm([dh[0] - p * dv[0], dh[1] - p * dv[1], dh[2] - p * dv[2]]);
    let r3 = cross(r1, dv);
    [r1, dv, r3]
}

/// Focal length (centred units) that makes two finite vanishing points orthogonal, when plausible.
fn focal_from_vps(v: [f64; 3], h: [f64; 3]) -> Option<f64> {
    if v[2].abs() < 1e-9 || h[2].abs() < 1e-9 {
        return None;
    }
    let (vx, vy, hx, hy) = (v[0] / v[2], v[1] / v[2], h[0] / h[2], h[1] / h[2]);
    let f2 = -(vx * hx + vy * hy);
    (f2 > 0.0).then(|| f2.sqrt()).filter(|f| (0.5..=6.0).contains(f))
}

/// Pure rotation (degrees, clockwise +) that levels the dominant lines.
fn level_angle(vert: &[Segment], horiz: &[Segment]) -> Option<f64> {
    level_angle_within(vert, horiz, 90.0, 1)
}

/// [`level_angle`] that only answers for at most `max` degrees, backed by at least `min_lines`
/// agreeing segments.
fn level_angle_within(vert: &[Segment], horiz: &[Segment], max: f64, min_lines: usize) -> Option<f64> {
    let dev = |s: &Segment, vertical: bool| {
        let (dx, dy) = (s.b.x - s.a.x, s.b.y - s.a.y);
        // signed deviation in degrees of the segment from the axis
        let a = if vertical { dx.atan2(dy) } else { dy.atan2(dx) };
        let a = a.to_degrees();
        let a = if a > 90.0 {
            a - 180.0
        } else if a < -90.0 {
            a + 180.0
        } else {
            a
        };
        if vertical { -a } else { a }
    };
    let lh: f64 = horiz.iter().map(Segment::len).sum();
    let lv: f64 = vert.iter().map(Segment::len).sum();
    let (set, vertical) = if lh >= lv * 0.5 && lh > 0.0 { (horiz, false) } else { (vert, true) };
    if set.is_empty() {
        return None;
    }
    // length-weighted median
    let mut v: Vec<(f64, f64)> = set.iter().map(|s| (dev(s, vertical), s.len())).collect();
    v.sort_by(|a, b| a.0.total_cmp(&b.0));
    let total: f64 = v.iter().map(|x| x.1).sum();
    let mut acc = 0.0;
    let median = v.iter().find(|(_, l)| {
        acc += l;
        acc >= total / 2.0
    })?;
    // consensus: most of the line length must agree with the median within 2°, otherwise the "lines" are scene
    // texture (tree flanks, ridges) rather than a horizon or plumb lines
    let agreeing: Vec<_> = v.iter().filter(|(d, _)| (d - median.0).abs() <= 2.0).collect();
    let agree: f64 = agreeing.iter().map(|x| x.1).sum();
    (agree >= 0.5 * total && agreeing.len() >= min_lines && median.0.abs() <= max).then_some(-median.0)
}

fn rot_z_h(deg: f64) -> Homography {
    let (s, c) = deg.to_radians().sin_cos();
    Homography([c, -s, 0.0, s, c, 0.0, 0.0, 0.0, 1.0])
}

/// What an Upright analysis found.
#[derive(Clone, Debug, Default)]
pub struct Analysis {
    pub vertical: Vec<Segment>,
    pub horizontal: Vec<Segment>,
    pub vertical_vp: Option<[f64; 3]>,
    pub horizontal_vp: Option<[f64; 3]>,
    /// Why there is no vertical vanishing point (when there is none).
    pub vertical_why: Option<Reject>,
    /// Why there is no horizontal vanishing point (when there is none).
    pub horizontal_why: Option<Reject>,
}

/// Why a family of lines gives no perspective to correct.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reject {
    /// Fewer than two long lines of the family.
    TooFew,
    /// Too little of them: short lines only.
    TooShort,
    /// All on one object: not spread across the photo.
    OneObject,
    /// They point in different directions (trees, people, folds), not at one vanishing point.
    Disagree,
    /// They meet inside or near the photo: a scene feature (a road, rays), not a tilted camera.
    MeetInside,
    /// Correcting them would turn the camera too far to be a tilt (Auto leaves it to Vertical).
    TooSteep,
}

impl Reject {
    /// In words for the user: "No vertical correction: …".
    pub fn message(self) -> &'static str {
        match self {
            Reject::TooFew => "too few straight lines",
            Reject::TooShort => "the straight lines are too short",
            Reject::OneObject => "the straight lines are all on one object",
            Reject::Disagree => "the long lines lean different ways",
            Reject::MeetInside => "the lines meet inside the photo (a floor or a road, not a tilted camera)",
            Reject::TooSteep => "the lines lean too far to be a tilted camera (Vertical corrects them anyway)",
        }
    }
}

/// How far (degrees) the camera turns to send the vertical vanishing point `v` to the image's y axis.
fn tilt_degrees(v: [f64; 3]) -> f64 {
    let d = direction(v, DEFAULT_FOCAL);
    d[1].abs().clamp(0.0, 1.0).acos().to_degrees()
}

/// Whether a (homogeneous) vanishing point lies inside or near the photo (within twice the half long edge of
/// its centre): a scene feature rather than a camera tilt.
fn inside(v: [f64; 3]) -> bool {
    v[2].abs() > 1e-9 && (v[0] / v[2]).hypot(v[1] / v[2]) < 2.0
}

/// A long line (in half long edges: 7.5 % of the long edge), and how far apart (across the family) two of them
/// must be to vouch for a vanishing point. Tuned on a photographer's own Upright corrections.
const LONG_LINE: f64 = 0.15;
const LONG_APART: f64 = 0.25;
/// Camera turns (degrees) above which a vertical correction needs three long lines and half the long lines'
/// length agreeing, and above which it needs most of it.
const BIG_TILT: f64 = 10.0;
const HUGE_TILT: f64 = 20.0;

/// Whether a family's vanishing point is backed by real structure rather than one object: at least three
/// inlier segments, a total inlier length of a quarter of the long edge, and inliers spread across at least a
/// fifth of the long edge perpendicular to the family, and most of the family's long lines agreeing (the
/// mirrored flanks of conical trees or peaks converge somewhere but say nothing about the camera), or at least
/// the lines that disagree not gathering at a rival point (two posts flanking a crowd).
fn reliable(segs: &[Segment], v: [f64; 3], vertical: bool) -> Result<(), Reject> {
    let thr = 3f64.to_radians();
    let inl: Vec<&Segment> = segs.iter().filter(|s| vp_error(s, v) < thr).collect();
    let total: f64 = inl.iter().map(|s| s.len()).sum();
    let across = |s: &&Segment| if vertical { s.mid().x } else { s.mid().y };
    let (lo, hi) = inl.iter().map(across).fold((f64::MAX, f64::MIN), |(lo, hi), x| (lo.min(x), hi.max(x)));
    // a camera-tilt vanishing point lies far outside the frame; one inside or near it is a scene feature
    // (sun rays, a road to the horizon), not perspective to correct
    if inside(v) {
        return Err(Reject::MeetInside);
    }
    if inl.len() < 3 {
        return Err(Reject::TooFew);
    }
    if total < 0.5 {
        return Err(Reject::TooShort);
    }
    if hi - lo < 0.4 {
        return Err(Reject::OneObject);
    }
    // real structure has long straight edges: at least two long lines, apart, agree (folds of a dress, hair
    // and foliage are short pieces that agree by chance)
    let long: Vec<f64> = inl.iter().filter(|s| s.len() >= LONG_LINE).map(across).collect();
    let spread = long.iter().fold((f64::MAX, f64::MIN), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
    if long.len() < 2 || spread.1 - spread.0 < LONG_APART {
        return Err(Reject::TooShort);
    }
    // a big correction needs more than a few lines: three long lines and half the long lines'
    // length agreeing (the folds of a gown spreading to the floor point at a far point too)
    let tilt = if vertical { tilt_degrees(v) } else { 0.0 };
    // consensus: real structure agrees; mirrored flanks (trees, peaks) split the family in two halves that each
    // converge somewhere. Most of the family agreeing settles it; else the lines that disagree must not gather at
    // a rival point of their own nearly as strongly (people, folds and foliage point every which way, so a few
    // long posts among them still decide)
    let mut family: f64 = segs.iter().map(Segment::len).sum();
    // (judged on the long lines: a gown's many short folds don't outvote the posts around it)
    let long_family: f64 = segs.iter().filter(|s| s.len() >= LONG_LINE).map(Segment::len).sum();
    let long_total: f64 = inl.iter().filter(|s| s.len() >= LONG_LINE).map(|s| s.len()).sum();
    let share = if tilt > HUGE_TILT { 0.6 } else { 0.5 };
    if tilt > BIG_TILT && (long.len() < 3 || long_total < share * long_family) {
        return Err(Reject::Disagree);
    }
    if total >= 0.6 * family {
        return Ok(());
    }
    // Lines that meet inside or near the photo are scene features (floorboards running to the horizon, the
    // apex of a drape, rays), never a camera tilt: they neither vote against the posts nor make a rival
    // (the posts of a gazebo were outvoted by its deck and its curtains).
    let mut rest: Vec<Segment> = segs.iter().copied().filter(|s| vp_error(s, v) >= thr).collect();
    let mut rival = 0.0;
    for _ in 0..4 {
        let Some((r, support)) = vanishing_point(&rest) else { break };
        if !inside(r) {
            rival = support;
            break;
        }
        let (scene, other): (Vec<Segment>, Vec<Segment>) = rest.iter().partition(|s| vp_error(s, r) < thr);
        if scene.is_empty() {
            break;
        }
        family -= scene.iter().map(Segment::len).sum::<f64>();
        rest = other;
    }
    if total >= 0.6 * family {
        return Ok(());
    }
    if total >= 0.3 * family && total >= 2.0 * rival {
        return Ok(());
    }
    // most of the long lines agreeing settles it too (posts round a gown and its folds)
    if long_total >= 0.6 * long_family {
        return Ok(());
    }
    Err(Reject::Disagree)
}

/// Join the pieces of one straight edge (a post's side broken by a person in front of it, a branch, a
/// highlight) into one line, so a long structural edge counts as long: pieces on the same line (within 1.5°
/// and about 3 px at the analysis size) with a gap of at most a quarter of the half long edge between them.
fn merge_collinear(mut segs: Vec<Segment>) -> Vec<Segment> {
    segs.sort_by(|a, b| b.len().total_cmp(&a.len()));
    // each line: its first (longest) piece as the reference, and every piece joined to it
    let mut lines: Vec<(Segment, Vec<Segment>)> = Vec::with_capacity(segs.len());
    for s in segs {
        let joined = lines.iter_mut().find(|(l, _)| collinear(l, &s));
        match joined {
            Some((l, pieces)) => {
                pieces.push(s);
                *l = fit_line(pieces).unwrap_or(*l);
            }
            None => lines.push((s, vec![s])),
        }
    }
    lines.into_iter().map(|(l, _)| l).collect()
}

/// Whether piece `s` lies on line `l` (within 1.5° and about 3 px at the analysis size) with a gap of at most a
/// quarter of the half long edge between them.
fn collinear(l: &Segment, s: &Segment) -> bool {
    let (dx, dy) = (l.b.x - l.a.x, l.b.y - l.a.y);
    let n = dx.hypot(dy);
    if n < 1e-9 {
        return false;
    }
    let (ux, uy) = (dx / n, dy / n);
    let (sx, sy) = (s.b.x - s.a.x, s.b.y - s.a.y);
    let sn = sx.hypot(sy).max(1e-12);
    if ((ux * sx + uy * sy) / sn).abs() < 1.5f64.to_radians().cos() {
        return false;
    }
    let off = |p: Point| (p.x - l.a.x) * -uy + (p.y - l.a.y) * ux;
    if off(s.a).abs() > 0.006 || off(s.b).abs() > 0.006 {
        return false;
    }
    let t = |p: Point| (p.x - l.a.x) * ux + (p.y - l.a.y) * uy;
    let (t0, t1) = (t(s.a).min(t(s.b)), t(s.a).max(t(s.b)));
    (t0 - n).max(-t1).max(0.0) <= 0.25
}

/// The line through pieces (their endpoints weighted by the piece's length, principal axis), from end to end.
fn fit_line(pieces: &[Segment]) -> Option<Segment> {
    let (mut sw, mut mx, mut my) = (0.0, 0.0, 0.0);
    for s in pieces {
        let w = s.len();
        for p in [s.a, s.b] {
            sw += w;
            mx += w * p.x;
            my += w * p.y;
        }
    }
    if sw <= 0.0 {
        return None;
    }
    let (mx, my) = (mx / sw, my / sw);
    let (mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0);
    for s in pieces {
        let w = s.len();
        for p in [s.a, s.b] {
            let (dx, dy) = (p.x - mx, p.y - my);
            sxx += w * dx * dx;
            syy += w * dy * dy;
            sxy += w * dx * dy;
        }
    }
    let th = 0.5 * (2.0 * sxy).atan2(sxx - syy);
    let (ux, uy) = (th.cos(), th.sin());
    let t = |p: Point| (p.x - mx) * ux + (p.y - my) * uy;
    let (lo, hi) = pieces.iter().flat_map(|s| [t(s.a), t(s.b)]).fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
    Some(Segment { a: Point::new(mx + ux * lo, my + uy * lo), b: Point::new(mx + ux * hi, my + uy * hi) })
}

/// One family's vanishing point, if [`reliable`], else why not.
fn family_vp(segs: &[Segment], vertical: bool) -> (Option<[f64; 3]>, Option<Reject>) {
    // a camera tilt puts the point outside the photo: look there first, so lines meeting inside it (a deck
    // running to the horizon) can't take the place of the posts
    let found = vanishing_point_where(segs, |v| !inside(v)).or_else(|| vanishing_point(segs));
    match found {
        None => (None, Some(Reject::TooFew)),
        Some((v, _)) => match reliable(segs, v, vertical) {
            Ok(()) => (Some(v), None),
            Err(why) => (None, Some(why)),
        },
    }
}

/// Group segments into near-vertical / near-horizontal families and find their vanishing points (only reliable
/// ones; see [`reliable`]).
pub fn analyze(segs: &[Segment]) -> Analysis {
    let vertical = merge_collinear(segs.iter().copied().filter(|s| s.tilt_from_vertical() < 30.0).collect());
    let horizontal = merge_collinear(segs.iter().copied().filter(|s| s.tilt_from_vertical() > 60.0).collect());
    let (vertical_vp, vertical_why) = family_vp(&vertical, true);
    let (horizontal_vp, horizontal_why) = family_vp(&horizontal, false);
    Analysis { vertical, horizontal, vertical_vp, horizontal_vp, vertical_why, horizontal_why }
}

/// Why `mode` corrects less than it asks for on this analysis: `None` when it does what it says (or it is Off,
/// Guided or Auto with nothing to fix). In words for the user, after "No vertical correction: ".
pub fn shortfall(mode: Upright, a: &Analysis) -> Option<&'static str> {
    match mode {
        Upright::Vertical | Upright::Full if a.vertical_vp.is_none() => Some(a.vertical_why.unwrap_or(Reject::TooFew).message()),
        Upright::Full if a.horizontal_vp.is_none() => Some(a.horizontal_why.unwrap_or(Reject::TooFew).message()),
        Upright::Level if level_angle(&a.vertical, &a.horizontal).is_none() => {
            let why = if a.vertical.is_empty() && a.horizontal.is_empty() { Reject::TooFew } else { Reject::Disagree };
            Some(why.message())
        }
        Upright::Auto => auto(a).err().map(Reject::message),
        _ => None,
    }
}

/// The Upright correction for `mode` from an analysis (lens-corrected → transformed, centred coordinates).
pub fn solve(mode: Upright, a: &Analysis) -> Homography {
    let level = || level_angle(&a.vertical, &a.horizontal).map(rot_z_h).unwrap_or(Homography::IDENTITY);
    let vertical = || a.vertical_vp.map(|v| solve_vertical(v, DEFAULT_FOCAL));
    let full = || {
        let (v, h) = (a.vertical_vp?, a.horizontal_vp?);
        let f = focal_from_vps(v, h).unwrap_or(DEFAULT_FOCAL);
        Some((solve_full(v, h, f), f))
    };
    match mode {
        Upright::Off | Upright::Guided => Homography::IDENTITY,
        Upright::Level => level(),
        Upright::Vertical => vertical().map(|r| recentre(&rotation_homography(&r, DEFAULT_FOCAL))).unwrap_or_else(level),
        Upright::Full => match full() {
            Some((r, f)) => recentre(&rotation_homography(&r, f)),
            None => vertical().map(|r| recentre(&rotation_homography(&r, DEFAULT_FOCAL))).unwrap_or_else(level),
        },
        Upright::Auto => auto(a).unwrap_or(Homography::IDENTITY),
    }
}

/// What Auto does with an analysis: the correction it applies, or why it applies none. [`solve`] and
/// [`shortfall`] both ask it, so the note always matches the correction.
fn auto(a: &Analysis) -> Result<Homography, Reject> {
    // A vertical family that implies a camera roll must be confirmed by the horizontals (a real roll tilts
    // both); otherwise it is scene structure (e.g. the same-side flanks of many conical trees).
    if let Some(v) = a.vertical_vp {
        let (x, y) = if v[1] < 0.0 { (-v[0], -v[1]) } else { (v[0], v[1]) };
        let roll = x.atan2(y).to_degrees();
        let confirmed = roll.abs() <= 3.0 || level_angle(&[], &a.horizontal).is_some_and(|h| (h - roll).abs() <= 3.0);
        if !confirmed {
            let weaker = Analysis { vertical_vp: None, horizontal_vp: None, vertical_why: Some(Reject::Disagree), ..a.clone() };
            return auto(&weaker);
        }
    }
    // balanced: full correction only when it is moderate, else vertical, else level
    if let Some((v, h)) = a.vertical_vp.zip(a.horizontal_vp) {
        let f = focal_from_vps(v, h).unwrap_or(DEFAULT_FOCAL);
        let r = solve_full(v, h, f);
        if rotation_angle(&r) < 20f64.to_radians() {
            return Ok(recentre(&rotation_homography(&r, f)));
        }
    }
    let vertical = a.vertical_vp.map(|v| solve_vertical(v, DEFAULT_FOCAL));
    if let Some(r) = vertical.filter(|r| rotation_angle(r) < 25f64.to_radians()) {
        return Ok(recentre(&rotation_homography(&r, DEFAULT_FOCAL)));
    }
    // conservative: only small horizon fixes; bigger tilts are usually intentional or scene lines
    match level_angle(&a.vertical, &a.horizontal) {
        Some(d) if d.abs() <= 5.0 => Ok(rot_z_h(d)),
        _ if vertical.is_some() => Err(Reject::TooSteep),
        _ => Err(a.vertical_why.unwrap_or(Reject::TooFew)),
    }
}

/// Guided Upright from user guides (centred coordinates of the lens-corrected image). Guides closer to vertical
/// define the vertical vanishing point, the others the horizontal one; one guide of a kind only levels.
pub fn solve_guided(guides: &[Segment]) -> Homography {
    let guides: Vec<Segment> = guides.iter().copied().filter(|g| g.len() > 1e-6).take(4).collect();
    let vert: Vec<Segment> = guides.iter().copied().filter(|g| g.tilt_from_vertical() <= 45.0).collect();
    let horiz: Vec<Segment> = guides.iter().copied().filter(|g| g.tilt_from_vertical() > 45.0).collect();
    let vp = |s: &[Segment]| -> Option<[f64; 3]> {
        if s.len() < 2 {
            return None;
        }
        let refs: Vec<&Segment> = s.iter().collect();
        Some(refine_vp(&refs))
    };
    let (v, h) = (vp(&vert), vp(&horiz));
    match (v, h) {
        (Some(v), Some(h)) => {
            let f = focal_from_vps(v, h).unwrap_or(DEFAULT_FOCAL);
            recentre(&rotation_homography(&solve_full(v, h, f), f))
        }
        (Some(v), None) => recentre(&rotation_homography(&solve_vertical(v, DEFAULT_FOCAL), DEFAULT_FOCAL)),
        (None, Some(_)) => {
            // two horizontal guides: make them parallel and horizontal (rotate the problem by 90°)
            let swap = |p: Point| Point::new(p.y, -p.x);
            let hs: Vec<Segment> = horiz.iter().map(|s| Segment { a: swap(s.a), b: swap(s.b) }).collect();
            let refs: Vec<&Segment> = hs.iter().collect();
            let r = solve_vertical(refine_vp(&refs), DEFAULT_FOCAL);
            let inner = rotation_homography(&r, DEFAULT_FOCAL);
            let to = Homography([0.0, 1.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 1.0]); // (x, y) → (y, −x)
            let back = to.inverse().unwrap_or(Homography::IDENTITY);
            recentre(&back.mul(&inner).mul(&to))
        }
        (None, None) => level_angle(&vert, &horiz).map(rot_z_h).unwrap_or(Homography::IDENTITY),
    }
}

// ------------------------------------------------------------------------------------------ sources

/// Long edge of the analysis image.
const ANALYSIS_LONG: usize = 1024;

/// Analyse a source: the lens-corrected (optics applied, no perspective/crop) image at [`ANALYSIS_LONG`] px,
/// segment detection and vanishing points. Cached per source + optics settings.
pub fn analyze_source(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Analysis {
    static CACHE: Mutex<Vec<(u64, Analysis)>> = Mutex::new(Vec::new());
    let key = crate::optics::fingerprint(src) ^ analysis_basis(info, s).rotate_left(17);
    if let Ok(c) = CACHE.lock()
        && let Some((_, a)) = c.iter().find(|(k, _)| *k == key)
    {
        return a.clone();
    }
    let a = analyze(&detect_segments(&analysis_luminance(src, info, s, ANALYSIS_LONG)));
    if let Ok(mut c) = CACHE.lock() {
        c.push((key, a.clone()));
        if c.len() > 8 {
            c.remove(0);
        }
    }
    a
}

/// What an Upright analysis of a source depends on besides the source's pixels: the frame it looks at
/// ([`analysis_luminance`]: [`crate::frame_for`] of the settings with no crop or perspective) and the image the engine
/// hands it ([`crate::source_stage::aux_source`]). That is the orientation, the Optics settings and the Optics
/// section's eye (the only section `frame_for` reads), the file's embedded lens, the vignetting calibration's gain
/// ([`crate::vignetting_calibration::field_for`], by the map's content, not only the id the settings name), and the
/// Source filter stack with film dust ([`crate::source_stage::aux_key`]). Nothing else counts: another section's eye
/// or any other edit keeps the basis. Two settings with the same basis have the same analysis of the same pixels: it
/// keys the analysis cache ([`analyze_source`]), and a result worked out for one basis is not for a photo whose
/// settings have another (the engine's background worker lands a result only when the photo's basis is still the one
/// it was computed for). The estimated lateral CA is read from the pixels, which the cache key has: only the
/// `remove_ca` switch is here.
pub fn analysis_basis(info: &SourceInfo, s: &DevelopSettings) -> u64 {
    let framing = lcc_develop::DevelopSettings { optics: s.optics.clone(), orientation: s.orientation, ..Default::default() };
    let gain = crate::vignetting_calibration::field_for(info, s, s.orientation).map(|f| (f.key, f.amount.to_bits()));
    // (`on_by_default` is the record's default, not the frame's: a catalog's copy and the decode's may differ in it)
    let lens = info.lens.map(|l| lcc_develop::EmbeddedLens { on_by_default: false, ..l });
    crate::hash_of((framing.hash64(), s.section_enabled("optics"), format!("{lens:?}"), gain, crate::source_stage::aux_key(info, s)))
}

/// The most Auto straighten turns a photo (degrees). Measured on 68 photos straightened by hand
/// in Lightroom Classic and 300 left as shot: none was turned by more than 6°, while a larger
/// "level" came from texture (wooden planks, a branch, a bird's wing) and turned photos that were
/// straight.
pub const STRAIGHTEN_MAX_DEGREES: f64 = 10.0;

/// The fewest agreeing lines Auto straighten acts on: one line (the frame's edge, a branch) said
/// nothing about the horizon in that measurement.
pub const STRAIGHTEN_MIN_LINES: usize = 3;

/// The plane Upright looks for lines in: the lens-corrected photo (optics and orientation applied, no
/// perspective or crop) at `long` px on its long edge, as perceptual lightness normalized to its bright end.
pub fn analysis_luminance(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, long: usize) -> Plane {
    // Decoding keeps negative channels (upstream #2278); line finding sees the source clipped at zero, as before.
    let clipped;
    let src = if src.data.iter().any(|p| p.iter().any(|v| *v < 0.0)) {
        clipped = src.map(|p| p.map(|v| v.max(0.0)));
        &clipped
    } else {
        src
    };
    let mut base = s.clone();
    base.geometry = Geometry::default();
    base.crop = Crop::default();
    let frame = crate::frame_for(src, info, &base, false);
    let (w, h) = frame.fit(long, long);
    let img = frame.sample(src, w, h);
    let lum = img.luminance();
    let mut v: Vec<f32> = lum.data.iter().copied().filter(|x| x.is_finite()).collect();
    v.sort_by(f32::total_cmp);
    let white = v.get(v.len() * 99 / 100).copied().unwrap_or(1.0).max(1e-4);
    lum.map(|x| (x.max(0.0) / white).min(1.5).powf(1.0 / 2.4))
}

/// Analyse an [`analysis_luminance`] plane of any size (brought to the analysis size first).
pub fn analyze_plane(lum: &Plane) -> Analysis {
    analyze_plane_at(lum, ANALYSIS_LONG)
}

/// [`analyze_plane`] at `size` px on the long edge (at most the plane's own).
pub fn analyze_plane_at(lum: &Plane, size: usize) -> Analysis {
    let long = lum.width.max(lum.height);
    if long > size {
        let fit = lcc_raster::resample::fit(lum, size, size, lcc_raster::resample::Filter::Box);
        return analyze(&detect_segments(&fit));
    }
    analyze(&detect_segments(lum))
}

/// The rotation (degrees, clockwise +) that levels `src`'s dominant horizon/plumb lines, if they agree
/// (the consensus rule of Upright Level), within [`STRAIGHTEN_MAX_DEGREES`] and backed by at least
/// [`STRAIGHTEN_MIN_LINES`] lines. Used by the crop panel's Auto straighten.
pub fn level_degrees(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings) -> Option<f64> {
    let a = analyze_source(src, info, s);
    straighten_angle(&a)
}

/// [`level_degrees`] of an analysis.
pub fn straighten_angle(a: &Analysis) -> Option<f64> {
    level_angle_within(&a.vertical, &a.horizontal, STRAIGHTEN_MAX_DEGREES, STRAIGHTEN_MIN_LINES)
}

/// The automatic Upright correction for `mode` on `src` (identity for Off and Guided).
pub fn auto_transform(src: &Rgb32f, info: &SourceInfo, s: &DevelopSettings, mode: Upright) -> Homography {
    if matches!(mode, Upright::Off | Upright::Guided) {
        return Homography::IDENTITY;
    }
    solve(mode, &analyze_source(src, info, s))
}

/// Fill in a missing automatic Upright transform (settings from XMP/CLI that name a mode but carry no analysis).
pub fn resolve<'a>(src: &Rgb32f, info: &SourceInfo, s: &'a DevelopSettings) -> Cow<'a, DevelopSettings> {
    if !pending(s) {
        return Cow::Borrowed(s);
    }
    let g = &s.geometry;
    let mut e = s.clone();
    e.geometry.upright_transform = Some(auto_transform(src, info, s, g.upright));
    Cow::Owned(e)
}

/// Whether [`resolve`] has an automatic transform to solve (a mode without its stored analysis).
pub fn pending(s: &DevelopSettings) -> bool {
    let g = &s.geometry;
    !(matches!(g.upright, Upright::Off | Upright::Guided)
        || g.upright_transform.is_some()
        || g.lrc_upright.is_some()
        || !s.section_enabled("geometry"))
}

/// Lightroom's stored Upright matrix `m` (lens-corrected → transformed, in normalized coordinates `x / width`,
/// `y / height` of the `ow × oh` oriented image) in our centred coordinates (`(p − centre) / (long edge / 2)`):
/// `S · m · S⁻¹`. Measured on a Lightroom Classic export of an Auto Upright edit (8 Nov 2026): the export maps to
/// the source as `m⁻¹ · crop` within 0.0004. `None` for a size or matrix that gives no usable transform.
pub fn from_lrc(m: &Homography, ow: f64, oh: f64) -> Option<Homography> {
    if !(ow.is_finite() && oh.is_finite() && ow > 0.0 && oh > 0.0) {
        return None;
    }
    let l = ow.max(oh) / 2.0;
    let s = Homography([ow / l, 0.0, -ow / (2.0 * l), 0.0, oh / l, -oh / (2.0 * l), 0.0, 0.0, 1.0]);
    let c = s.mul(m).mul(&s.inverse()?);
    let z = c.0[8];
    (z.is_finite() && z.abs() > 1e-12 && c.inverse().is_some() && c.0.iter().all(|v| v.is_finite())).then(|| Homography(c.0.map(|v| v / z)))
}

/// The Upright homography in effect for settings (stored automatic transform, Lightroom's stored one, or
/// solved from guides). `ow × oh` is the oriented image size (guides are normalized to it).
pub fn homography(g: &Geometry, ow: f64, oh: f64) -> Homography {
    match g.upright {
        Upright::Off => Homography::IDENTITY,
        Upright::Guided => {
            let l = ow.max(oh) / 2.0;
            let c = |p: Point| Point::new((p.x * ow - ow / 2.0) / l, (p.y * oh - oh / 2.0) / l);
            let segs: Vec<Segment> = g.guides.iter().map(|(a, b)| Segment { a: c(*a), b: c(*b) }).collect();
            solve_guided(&segs)
        }
        _ => g.upright_transform.or_else(|| g.lrc_upright.as_ref().and_then(|m| from_lrc(m, ow, oh))).unwrap_or(Homography::IDENTITY),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A segment at `deg` degrees from the x axis through `(0, y)`, 1.6 long (half a long edge each way).
    fn horizontal_line(deg: f64, y: f64) -> Segment {
        let (s, c) = deg.to_radians().sin_cos();
        Segment { a: Point::new(-0.8 * c, y - 0.8 * s), b: Point::new(0.8 * c, y + 0.8 * s) }
    }

    fn horizontals(deg: f64, n: usize) -> Analysis {
        Analysis { horizontal: (0..n).map(|i| horizontal_line(deg, -0.3 + 0.15 * i as f64)).collect(), ..Analysis::default() }
    }

    /// Auto straighten answers for at most `STRAIGHTEN_MAX_DEGREES`, with at least `STRAIGHTEN_MIN_LINES` agreeing
    /// lines. At, below and above each: 9.9° is leveled (and with the sign the crop angle takes), 10.1° and 15.1° are
    /// left alone, and two lines are too few where three are enough.
    #[test]
    fn auto_straighten_acts_up_to_ten_degrees_and_from_three_lines() {
        for (deg, want) in
            [(0.0, Some(0.0)), (4.0, Some(-4.0)), (-9.9, Some(9.9)), (9.9, Some(-9.9)), (10.1, None), (-10.1, None), (15.1, None), (45.0, None)]
        {
            let got = straighten_angle(&horizontals(deg, 3));
            match (got, want) {
                (Some(g), Some(w)) => assert!((g - w).abs() < 1e-9, "{deg}°: {g}"),
                (g, w) => assert_eq!(g, w, "{deg}°"),
            }
        }
        assert_eq!(straighten_angle(&horizontals(4.0, 2)), None, "two lines are too few");
        assert_eq!(straighten_angle(&horizontals(4.0, 1)), None, "one is");
        assert!(straighten_angle(&horizontals(4.0, 3)).is_some() && straighten_angle(&horizontals(4.0, 5)).is_some());
        // lines that do not agree (a median 4° with the others 3°+ away) are texture, not a horizon
        let mixed =
            Analysis { horizontal: vec![horizontal_line(4.0, -0.3), horizontal_line(8.5, -0.1), horizontal_line(-0.6, 0.1)], ..Analysis::default() };
        assert_eq!(straighten_angle(&mixed), None);
    }

    /// Auto's own level: a horizon up to 5° is leveled, past it left alone (and says why), whatever it was elsewhere
    /// (Level, which takes any angle, still levels it).
    #[test]
    fn upright_auto_levels_a_horizon_up_to_five_degrees() {
        for (deg, acts) in [(0.0, true), (2.0, true), (4.9, true), (-4.9, true), (5.1, false), (-5.1, false), (9.0, false), (-9.0, false)] {
            let a = horizontals(deg, 2);
            let h = solve(Upright::Auto, &a);
            assert_eq!(shortfall(Upright::Auto, &a).is_none(), acts, "{deg}°: the note says what Auto did");
            if deg != 0.0 {
                assert_eq!(h != Homography::IDENTITY, acts, "{deg}°");
                // Level is not held to it
                assert_ne!(solve(Upright::Level, &a), Homography::IDENTITY, "{deg}°: Level still levels");
            }
            if acts && deg != 0.0 {
                // the rotation that levels it: the horizon's right end, at `deg`° from the axis, comes back to it
                let end = horizontal_line(deg, 0.0).b;
                assert!(h.apply(end).y.abs() < end.y.abs() * 0.05, "{deg}°: the end of the line is at {:?}", h.apply(end));
            }
        }
    }

    /// Two vanishing points of a camera pitched `pitch`° and yawed `yaw`° (the vertical one straight above the
    /// centre, so Auto's roll check passes), for the focal length the correction assumes.
    fn camera_vps(pitch: f64, yaw: f64) -> ([f64; 3], [f64; 3]) {
        let (sp, cp) = pitch.to_radians().sin_cos();
        let (sy, cy) = yaw.to_radians().sin_cos();
        let f = DEFAULT_FOCAL;
        // R = Rx(pitch) · Ry(yaw); its image of the vertical axis and of the horizontal one
        let (dv, dh) = ([0.0, cp, sp], [cy, sy * sp, -sy * cp]);
        ([f * dv[0], f * dv[1], dv[2]], [f * dh[0], f * dh[1], dh[2]])
    }

    /// The rotation angle (degrees) of the full correction for the camera of [`camera_vps`].
    fn full_angle(pitch: f64, yaw: f64) -> f64 {
        let (v, h) = camera_vps(pitch, yaw);
        let f = focal_from_vps(v, h).unwrap_or(DEFAULT_FOCAL);
        rotation_angle(&solve_full(v, h, f)).to_degrees()
    }

    /// A yaw (degrees) at which the full correction of a camera pitched `pitch`° turns by `target`°.
    fn yaw_for(pitch: f64, target: f64) -> f64 {
        let (mut lo, mut hi) = (0.0, 60.0);
        for _ in 0..60 {
            let mid = (lo + hi) / 2.0;
            if full_angle(pitch, mid) < target { lo = mid } else { hi = mid }
        }
        (lo + hi) / 2.0
    }

    /// Auto does the full correction only when it is moderate (< 20°), else only the vertical one: a correction that
    /// turns the camera 19° is the full one; at 21° it is the vertical one alone.
    #[test]
    fn upright_auto_does_the_full_correction_only_under_twenty_degrees() {
        let pitch = 12.0;
        for (target, full) in [(15.0, true), (19.0, true), (21.0, false), (28.0, false)] {
            let yaw = yaw_for(pitch, target);
            let (v, h) = camera_vps(pitch, yaw);
            let got = full_angle(pitch, yaw);
            assert!((got - target).abs() < 1e-6, "the test's camera turns {got}° (wanted {target}°)");
            let a = Analysis { vertical_vp: Some(v), horizontal_vp: Some(h), ..Analysis::default() };
            let f = focal_from_vps(v, h).unwrap_or(DEFAULT_FOCAL);
            let full_h = recentre(&rotation_homography(&solve_full(v, h, f), f));
            let vertical_h = recentre(&rotation_homography(&solve_vertical(v, DEFAULT_FOCAL), DEFAULT_FOCAL));
            assert!(full_h != vertical_h, "the two corrections differ for this camera");
            let got = solve(Upright::Auto, &a);
            assert_eq!(got, if full { full_h } else { vertical_h }, "{target}°: {}", if full { "the full correction" } else { "the vertical one" });
            assert_eq!(shortfall(Upright::Auto, &a), None);
        }
    }

    /// A vertical family backs a vanishing point with at least three inlier lines: two long, spread lines that agree
    /// are too few ("too few straight lines"), three are enough. (Lines leaning in toward a point far above the photo.)
    #[test]
    fn a_vertical_vanishing_point_needs_three_agreeing_lines() {
        // posts leaning together toward (0, −14.4): x = ±0.5 at y = 0.6, ±0.46 at y = −0.6, and the middle one straight
        let post = |x0: f64, x1: f64| Segment { a: Point::new(x0, 0.6), b: Point::new(x1, -0.6) };
        let (left, right, middle) = (post(-0.5, -0.46), post(0.5, 0.46), post(0.0, 0.0));
        let two = analyze(&[left, right]);
        assert!(two.vertical_vp.is_none(), "{:?}", two.vertical_vp);
        assert_eq!(two.vertical_why, Some(Reject::TooFew));
        let three = analyze(&[left, right, middle]);
        assert!(three.vertical_vp.is_some(), "{:?}", three.vertical_why);
        assert_eq!(three.vertical_why, None);
        // the vanishing point is where the posts meet: far above the photo, on the axis
        let v = three.vertical_vp.unwrap_or_default();
        assert!(v[0].abs() < 1e-6 * v[1].abs().max(1.0) && (v[1] / v[2] + 14.4).abs() < 0.5, "{v:?}");
    }

    fn barrel_lens() -> lcc_develop::EmbeddedLens {
        lcc_develop::EmbeddedLens {
            warp: Some(lcc_develop::EmbeddedWarp { planes: [[1.0, -0.12, 0.0, 0.0, 0.0, 0.0]; 3], center: Point::new(0.5, 0.5), radius: 0.6 }),
            ..Default::default()
        }
    }

    /// The basis of an analysis is what the lens-corrected frame depends on, no more: orientation, the Optics settings,
    /// the Optics section's switch and the embedded lens change it; the rest of an edit (exposure, crop, the Upright mode
    /// itself, Transform sliders) does not, so those edits keep their cached analysis.
    #[test]
    fn the_analysis_basis_is_what_the_lens_corrected_frame_depends_on() {
        let info = SourceInfo { lens: Some(barrel_lens()), ..Default::default() };
        let base = DevelopSettings::default();
        let b = analysis_basis(&info, &base);
        assert_eq!(analysis_basis(&info, &base.clone()), b, "deterministic");
        let marked = SourceInfo { lens: Some(lcc_develop::EmbeddedLens { on_by_default: true, ..barrel_lens() }), ..Default::default() };
        assert_eq!(analysis_basis(&marked, &base), b, "a record's default is not part of the frame");
        let changes = |edit: &dyn Fn(&mut DevelopSettings)| {
            let mut s = base.clone();
            edit(&mut s);
            analysis_basis(&info, &s) != b
        };
        assert!(changes(&|s| s.orientation = lcc_geom::Orientation::Rotate90), "orientation");
        assert!(changes(&|s| s.optics.distortion = 20.0), "manual distortion");
        assert!(changes(&|s| s.optics.lens_profile = true), "the profile switch");
        assert!(changes(&|s| s.optics.remove_ca = true), "Remove CA");
        assert!(changes(&|s| s.disabled_sections.push("optics".into())), "the Optics section's eye");
        assert!(analysis_basis(&SourceInfo::default(), &base) != b, "the embedded lens");
        let mut other = barrel_lens();
        if let Some(w) = other.warp.as_mut() {
            w.planes[0][1] = -0.05;
        }
        assert!(analysis_basis(&SourceInfo { lens: Some(other), ..Default::default() }, &base) != b, "another lens");
        assert!(!changes(&|s| s.light.exposure = 1.0), "exposure");
        assert!(!changes(&|s| s.crop.geometry.rect = lcc_geom::Rect::new(0.1, 0.1, 0.9, 0.9)), "the crop");
        assert!(!changes(&|s| s.geometry.upright = Upright::Auto), "the Upright mode");
        assert!(!changes(&|s| s.geometry.rotate = 3.0), "the Transform sliders");
    }

    /// The basis is what the analysis reads and nothing it does not (D12, I-A03, I-B07). Another section's eye keeps it;
    /// a Source filter that renders (the analysis reads the filtered source), the vignetting calibration's gain (the
    /// frame carries it), its amount and the map's arrival in the catalog's table change it. A filter that does not
    /// render (another stage, switched off, the Plug-in Filters section's eye off) does not. And it is sound against
    /// the analysis itself: whenever the plane Upright looks at differs, so does the basis.
    #[test]
    fn the_analysis_basis_follows_the_filters_and_the_calibration_and_not_the_other_sections() {
        use crate::tests_plugin_filters::{info as filter_info, with};
        use crate::vignetting_calibration::tests::{raw_scene, settings};
        let (img, map, raw_info) = raw_scene();
        let plugins = filter_info();
        let base = DevelopSettings::default();
        let b0 = analysis_basis(&plugins, &base);
        // sections whose eye the analysis does not read
        for section in ["light", "color", "curve", "detail", "geometry", "effects", "retouch", "calibration", "pluginFilters"] {
            let mut s = base.clone();
            s.disabled_sections.push(section.into());
            assert_eq!(analysis_basis(&plugins, &s), b0, "the {section} section's eye");
        }
        // Source filters
        let source = with(&[lcc_develop::FilterStage::Source], "t.invert");
        assert_ne!(analysis_basis(&plugins, &source), b0, "a Source filter that renders");
        let display = with(&[lcc_develop::FilterStage::Display], "t.invert");
        assert_eq!(analysis_basis(&plugins, &display), b0, "a Display filter is not read");
        let mut off = source.clone();
        off.plugin_filters[0].enabled = false;
        assert_eq!(analysis_basis(&plugins, &off), b0, "a filter switched off");
        let mut eye = source.clone();
        eye.disabled_sections.push("pluginFilters".into());
        assert_eq!(analysis_basis(&plugins, &eye), b0, "the Plug-in Filters section's eye off: no filter renders");
        // the calibration
        let (cal, cal_half) = (settings(Some(map.clone()), 100.0), settings(Some(map.clone()), 50.0));
        let raw_base = analysis_basis(&raw_info, &base);
        assert_ne!(analysis_basis(&raw_info, &cal), raw_base, "the calibration applies");
        assert_ne!(analysis_basis(&raw_info, &cal), analysis_basis(&raw_info, &cal_half), "its amount");
        let no_map = SourceInfo { vignetting_maps: None, ..raw_info.clone() };
        assert_ne!(analysis_basis(&no_map, &cal), analysis_basis(&raw_info, &cal), "the map arriving in the catalog's table (same settings)");
        let mut optics_off = cal.clone();
        optics_off.disabled_sections.push("optics".into());
        // sound against the plane the analysis looks at
        let look = |info: &SourceInfo, s: &DevelopSettings| {
            let aux = crate::source_stage::aux_source(&img, info, s);
            analysis_luminance(aux.as_deref().unwrap_or(&img), info, s, 128)
        };
        let raw_plugins = SourceInfo { filters: plugins.filters.clone(), ..raw_info.clone() };
        let mut cases: Vec<(&str, DevelopSettings)> = vec![("calibration", cal.clone()), ("half calibration", cal_half), ("source filter", source)];
        cases.push(("calibration and Optics eye off", optics_off));
        let mut turned = base.clone();
        turned.orientation = lcc_geom::Orientation::Rotate90;
        cases.push(("orientation", turned));
        let mut exposed = base.clone();
        exposed.light.exposure = 1.0;
        cases.push(("exposure", exposed));
        let mut hidden = cal.clone();
        hidden.disabled_sections.push("light".into());
        cases.push(("calibration and another eye", hidden));
        let reference = look(&raw_plugins, &base);
        for (what, s) in cases {
            let differs = look(&raw_plugins, &s) != reference;
            let rekeyed = analysis_basis(&raw_plugins, &s) != analysis_basis(&raw_plugins, &base);
            assert!(!differs || rekeyed, "{what}: the analysis plane changed but the basis did not");
        }
        assert!(look(&raw_plugins, &cal) != reference, "the calibration changes what the analysis sees (else this checks nothing)");
        assert!(look(&raw_plugins, &with(&[lcc_develop::FilterStage::Source], "t.invert")) != reference, "a Source filter does too");
    }

    /// The cached analysis is the analysis of the settings it is asked for: asking after another basis (the Optics section
    /// switched off, another lens) answers for the new one, not the old one's lines.
    #[test]
    fn the_cached_analysis_follows_the_optics_section_and_the_lens() {
        use crate::tests_geometry::{grid_value, synth};
        let (w, h) = (600usize, 400usize);
        // posts 37 px apart (a spacing no other test uses, so no other test shares the cache entry)
        let src = synth(w, h, |p| p, |p| [grid_value(p, 37.0); 3]);
        let lens = SourceInfo { lens: Some(barrel_lens()), ..Default::default() };
        let mut on = DevelopSettings::default();
        on.optics.lens_profile = true;
        let mut off = on.clone();
        off.disabled_sections.push("optics".into());
        let fresh = |info: &SourceInfo, s: &DevelopSettings| analyze(&detect_segments(&analysis_luminance(&src, info, s, ANALYSIS_LONG)));
        let (lines_on, lines_off) = (fresh(&lens, &on), fresh(&lens, &off));
        assert!(lines_on.vertical != lines_off.vertical, "the profile moves the lines (else this test sees nothing)");
        // cached: first with the profile on, then asked with the section off (same pixels, same optics settings)
        assert_eq!(analyze_source(&src, &lens, &on).vertical, lines_on.vertical);
        assert_eq!(analyze_source(&src, &lens, &off).vertical, lines_off.vertical, "the section switched off");
        // and without the file's lens at all
        let plain = SourceInfo::default();
        let lines_plain = fresh(&plain, &on);
        assert!(lines_plain.vertical != lines_on.vertical);
        assert_eq!(analyze_source(&src, &plain, &on).vertical, lines_plain.vertical, "no embedded lens");
    }
}
