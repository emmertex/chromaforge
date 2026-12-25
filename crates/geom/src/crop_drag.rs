//! Interactive crop editing: what dragging a crop handle does.
//!
//! The crop rectangle lives in the straightened (rotated) frame and must stay inside the rotated image. A drag is a
//! *domain operation*, not UI detail: the handle decides anchored edges, an optional aspect lock the shape, the image
//! bounds the range. [`drag_crop`] answers all three so app, CLI, control channel and MCP agree.

use crate::{Affine, CropGeometry, Point, Rect, Vec2};

/// Smallest crop side, as a fraction of the image's shorter side.
pub const MIN_CROP_FRACTION: f64 = 0.02;

/// Most elongated locked crop shape (width:height or its inverse) the drag supports.
pub const MAX_RATIO: f64 = 20.0;

/// A grab point on the crop frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CropHandle {
    TopLeft,
    TopRight,
    BottomRight,
    BottomLeft,
    Top,
    Right,
    Bottom,
    Left,
    /// Drag the whole frame: moves by `pointer - grab` (pointer right of `grab` moves the frame right over the photo).
    /// A caller whose picture follows the pointer under a fixed box (loupe crop drag) swaps the two points; one moving
    /// the frame itself (arrow key) passes them as is.
    Move,
}

impl CropHandle {
    /// The overlay's numbering: 0..3 corners (clockwise from top-left), 4..7 edges (top, right, bottom, left), 8 move.
    pub fn from_index(i: u8) -> Option<CropHandle> {
        Some(match i {
            0 => CropHandle::TopLeft,
            1 => CropHandle::TopRight,
            2 => CropHandle::BottomRight,
            3 => CropHandle::BottomLeft,
            4 => CropHandle::Top,
            5 => CropHandle::Right,
            6 => CropHandle::Bottom,
            7 => CropHandle::Left,
            8 => CropHandle::Move,
            _ => return None,
        })
    }

    /// Parse a command-parameter name (`"topLeft"`, `"top"`, `"move"`, …).
    pub fn from_name(n: &str) -> Option<CropHandle> {
        Some(match n {
            "topLeft" => CropHandle::TopLeft,
            "topRight" => CropHandle::TopRight,
            "bottomRight" => CropHandle::BottomRight,
            "bottomLeft" => CropHandle::BottomLeft,
            "top" => CropHandle::Top,
            "right" => CropHandle::Right,
            "bottom" => CropHandle::Bottom,
            "left" => CropHandle::Left,
            "move" => CropHandle::Move,
            _ => return None,
        })
    }
}

/// Drag `handle` of `start` from `grab` to `pointer` (normalized, straightened frame) on a `w × h` image. `aspect` is
/// the locked width/height pixel ratio, if any.
///
/// Guarantees (finite numbers, non-empty `start` frame):
/// - the result lies inside the rotated image;
/// - edges opposite the handle stay put (a move keeps the size);
/// - with `aspect`, the frame keeps that shape on every handle (when `start` had it);
/// - the drag stops at the image edge instead of pushing the frame around, and slides along it.
///
/// Not a drag (non-finite number, non-positive `w`/`h`, empty `start`, `aspect` not a positive finite number) returns
/// `start` unchanged, even if it lies outside the image.
pub fn drag_crop(start: CropGeometry, handle: CropHandle, grab: Point, pointer: Point, w: f64, h: f64, aspect: Option<f64>) -> CropGeometry {
    drag(start, handle, grab, pointer, w, h, aspect, false)
}

/// [`drag_crop`] for a crop that may extend past the photo (Crop ▸ Extend Past the Edge, issue #861): the frame stays
/// inside [`CropGeometry::extended_bounds`] and keeps part of the photo. Other guarantees are [`drag_crop`]'s.
pub fn drag_crop_extended(start: CropGeometry, handle: CropHandle, grab: Point, pointer: Point, w: f64, h: f64, aspect: Option<f64>) -> CropGeometry {
    drag(start, handle, grab, pointer, w, h, aspect, true)
}

/// How far (degrees) a crop being drawn with a locked ratio must be pulled past the 45° diagonal before it turns between
/// landscape and portrait; it takes the same pull back again.
pub const DRAW_TURN_DELAY_DEG: f64 = 10.0;

/// Whether a locked crop being drawn stands upright, for a pointer `dx`, `dy` (any one unit) from where the drag
/// started. `was` is the answer for the drag so far; it changes only [`DRAW_TURN_DELAY_DEG`] past the diagonal.
pub fn draw_portrait(was: Option<bool>, dx: f64, dy: f64) -> bool {
    let steep = dy.abs().atan2(dx.abs()).to_degrees();
    let turn_at = match was {
        None => 45.0,
        Some(true) => 45.0 - DRAW_TURN_DELAY_DEG,
        Some(false) => 45.0 + DRAW_TURN_DELAY_DEG,
    };
    if steep.is_finite() { steep > turn_at } else { was.unwrap_or(false) }
}

/// How far past its short side, as a fraction of that side, a locked crop's corner must be pulled before the box turns.
pub const CORNER_TURN_MARGIN: f64 = 0.10;

/// What is enough instead of [`CORNER_TURN_MARGIN`], in screen points past the box's edge, when the allowed area ends
/// closer than that margin on that side.
pub const CORNER_TURN_EDGE_POINTS: f64 = 20.0;

/// Within this many screen points of the fixed corner a pulled corner turns nothing: the angle jitters there.
pub const CORNER_TURN_DEAD_POINTS: f64 = 20.0;

/// Whether `start` has less than [`CORNER_TURN_MARGIN`] of its short side left to the edge of the allowed area, on the
/// side where the corner `handle` would pull the box past that short side: below or above a landscape box, right or
/// left of a portrait one. `false` for a side or the move handle, and for non-finite numbers.
pub fn corner_turn_at_edge(start: CropGeometry, handle: CropHandle, w: f64, h: f64, extend: bool) -> bool {
    use CropHandle::{BottomLeft, BottomRight, TopLeft, TopRight};
    let r = start.rect;
    if !matches!(handle, TopLeft | TopRight | BottomRight | BottomLeft)
        || ![w, h, start.angle, r.x0, r.y0, r.x1, r.y1].iter().all(|v| v.is_finite())
        || w <= 0.0
        || h <= 0.0
    {
        return false;
    }
    let mut out = r;
    if r.height() * h > r.width() * w {
        let m = r.width() * CORNER_TURN_MARGIN;
        if matches!(handle, TopRight | BottomRight) { out.x1 += m } else { out.x0 -= m }
    } else {
        let m = r.height() * CORNER_TURN_MARGIN;
        if matches!(handle, BottomRight | BottomLeft) { out.y1 += m } else { out.y0 -= m }
    }
    if extend {
        let (room, o) = (start.extended_bounds(w, h), out.scale(w, h));
        o.x0 < room.x0 || o.y0 < room.y0 || o.x1 > room.x1 || o.y1 > room.y1
    } else {
        !CropGeometry { rect: out, angle: start.angle }.is_within_image(w, h)
    }
}

/// Whether a locked crop whose corner is being pulled stands upright.
///
/// `corner` is where the pulled corner has been taken, seen from the fixed (opposite) corner and positive towards the
/// box's side; `size` is the box as the drag started; both in screen points. `start` is whether the box stood upright
/// then, `was` the answer for the drag so far, `at_edge` is [`corner_turn_at_edge`].
///
/// The box turns once the corner is [`DRAW_TURN_DELAY_DEG`] past the 45° diagonal *and* past the box's short side by
/// [`CORNER_TURN_MARGIN`] (at the edge: by [`CORNER_TURN_EDGE_POINTS`]). It turns back as far past the diagonal the
/// other way, or once the corner is inside the starting box again. Near the fixed corner, or past it, nothing changes.
pub fn corner_portrait(start: bool, was: bool, corner: (f64, f64), size: (f64, f64), at_edge: bool) -> bool {
    let ((x, y), (w, h)) = (corner, size);
    if ![x, y, w, h].iter().all(|v| v.is_finite()) || x <= 0.0 || y <= 0.0 || x.hypot(y) < CORNER_TURN_DEAD_POINTS {
        return was;
    }
    let steep = draw_portrait(Some(was), x, y);
    if was == start {
        let (out, side) = if start { (x, w) } else { (y, h) };
        let need = side + if at_edge { CORNER_TURN_EDGE_POINTS } else { side * CORNER_TURN_MARGIN };
        if out > need { steep } else { was }
    } else if (x <= w && y <= h) || steep == start {
        start
    } else {
        was
    }
}

/// Draw a new crop from `from` (where the drag started) to `to` (normalized, straightened frame) on a `w × h` image.
/// `start` is the crop there was: its angle is kept, and it is returned when there is nothing to draw yet. `aspect` is
/// the locked width/height pixel ratio of the new crop, if any; `extend` lets it reach past the photo as in
/// [`drag_crop_extended`].
///
/// The crop has one corner at `from` (moved just as far as a smallest crop needs to fit, when `from` lies outside the
/// allowed area) and grows towards `to`, never past the allowed area and never under the smallest crop side. A locked
/// shape reaches `to` on one axis. Non-finite numbers, a non-positive `w`/`h` or a bad `aspect` return `start`.
#[allow(clippy::too_many_arguments)]
pub fn draw_crop(start: CropGeometry, from: Point, to: Point, w: f64, h: f64, aspect: Option<f64>, extend: bool) -> CropGeometry {
    if ![w, h, from.x, from.y, to.x, to.y, start.angle].iter().all(|v| v.is_finite())
        || w <= 0.0
        || h <= 0.0
        || aspect.is_some_and(|a| !(a.is_finite() && a > 0.0))
    {
        return start;
    }
    let angle = start.angle.clamp(-45.0, 45.0);
    let aspect = aspect.map(|a| a.clamp(1.0 / MAX_RATIO, MAX_RATIO));
    let bounds = CropGeometry { rect: Rect::UNIT, angle }.extended_bounds(w, h);
    let feasible = |r: Rect| {
        if extend {
            r.x0 >= bounds.x0 && r.y0 >= bounds.y0 && r.x1 <= bounds.x1 && r.y1 <= bounds.y1
        } else if angle == 0.0 {
            r.x0 >= 0.0 && r.y0 >= 0.0 && r.x1 <= w && r.y1 <= h
        } else {
            CropGeometry { rect: r.scale(1.0 / w, 1.0 / h), angle }.is_within_image(w, h)
        }
    };
    let reach = 2.0 * w.max(h);
    let px = |p: Point| Point::new((p.x * w).clamp(-reach, reach), (p.y * h).clamp(-reach, reach));
    let (press, pointer) = (px(from), px(to));
    let (sx, sy) = (if pointer.x < press.x { -1.0 } else { 1.0 }, if pointer.y < press.y { -1.0 } else { 1.0 });
    // the anchor: the press, brought to the photo (or to the room an extending crop has)
    let press = if extend {
        Point::new(press.x.clamp(bounds.x0, bounds.x1), press.y.clamp(bounds.y0, bounds.y1))
    } else {
        let c = Point::new(w / 2.0, h / 2.0);
        let q = Affine::rotate_about(-angle.to_radians(), c).apply(press);
        Affine::rotate_about(angle.to_radians(), c).apply(Point::new(q.x.clamp(0.0, w), q.y.clamp(0.0, h)))
    };
    let min_side = MIN_CROP_FRACTION * w.min(h);
    let (min_w, min_h) = match aspect {
        Some(a) => (min_side.max(min_side * a), min_side.max(min_side / a)),
        None => (min_side, min_side),
    };
    let from_corner = |p: Point, nw: f64, nh: f64| Rect::from_points(p, Point::new(p.x + sx * nw, p.y + sy * nh));
    // (for an extending crop the room is its bounds, upright in the straightened frame)
    let (room, turn) = if extend { (bounds, 0.0) } else { (Rect::new(0.0, 0.0, w, h), angle) };
    let mut smallest = from_corner(press, min_w, min_h);
    if !feasible(smallest) {
        smallest = moved_inside(smallest, room, turn, Point::new(w / 2.0, h / 2.0));
        if !feasible(smallest) {
            return start;
        }
    }
    let anchor = Point::new(if sx > 0.0 { smallest.x0 } else { smallest.x1 }, if sy > 0.0 { smallest.y0 } else { smallest.y1 });
    let (min_w, min_h) = (smallest.width(), smallest.height());
    let (want_w, want_h) = ((sx * (pointer.x - anchor.x)).max(min_w), (sy * (pointer.y - anchor.y)).max(min_h));
    let out = match aspect {
        Some(a) => {
            let at = |nw: f64| corner_rect(anchor.x, sx, anchor.y, sy, nw, a);
            let target = want_w.max(want_h * a).max(min_w);
            at(bisect_range(min_w, target, |nw| feasible(at(nw))))
        }
        None => {
            // both sides together as far as they go, then each on along the edge it met
            let grow = |cur: Rect, nw: f64, nh: f64| {
                let target = from_corner(anchor, nw, nh);
                let at = |t: f64| lerp_rect(cur, target, t);
                at(bisect_range(0.0, 1.0, |t| feasible(at(t))))
            };
            let both = grow(smallest, want_w, want_h);
            let wide = grow(both, want_w, both.height());
            grow(wide, wide.width(), want_h)
        }
    };
    // (a crop past the photo keeps part of it: until the box reaches the photo there is none to take)
    if extend && !overlaps_turned_photo(out, angle, w, h) {
        return start;
    }
    let rect = out.scale(1.0 / w, 1.0 / h);
    if [rect.x0, rect.y0, rect.x1, rect.y1].iter().all(|v| v.is_finite()) { CropGeometry { rect, angle } } else { start }
}

/// `r`, moved by its centre into `room` turned by `angle` degrees about `pivot` (all pixels). A frame too large for
/// the room ends up centred in that direction.
fn moved_inside(r: Rect, room: Rect, angle: f64, pivot: Point) -> Rect {
    let (sin, cos) = angle.to_radians().sin_cos();
    // half the frame's extent along the room's own sides
    let hx = (r.width() * cos.abs() + r.height() * sin.abs()) / 2.0;
    let hy = (r.width() * sin.abs() + r.height() * cos.abs()) / 2.0;
    // a hair inside, so rounding cannot leave it outside
    let slack = 1e-9 * room.width().max(room.height());
    let into = |v: f64, lo: f64, hi: f64| if lo + slack <= hi - slack { v.clamp(lo + slack, hi - slack) } else { (lo + hi) / 2.0 };
    let c = Affine::rotate_about(-angle.to_radians(), pivot).apply(r.center());
    let c = Point::new(into(c.x, room.x0 + hx, room.x1 - hx), into(c.y, room.y0 + hy, room.y1 - hy));
    Rect::from_center(Affine::rotate_about(angle.to_radians(), pivot).apply(c), r.width(), r.height())
}

#[allow(clippy::too_many_arguments)]
fn drag(start: CropGeometry, handle: CropHandle, grab: Point, pointer: Point, w: f64, h: f64, aspect: Option<f64>, extend: bool) -> CropGeometry {
    let sane = |v: f64| v.is_finite();
    let r0 = start.rect;
    if ![w, h, grab.x, grab.y, pointer.x, pointer.y, start.angle, r0.x0, r0.y0, r0.x1, r0.y1].iter().copied().all(sane)
        || w <= 0.0
        || h <= 0.0
        || r0.is_empty()
        || aspect.is_some_and(|a| !(a.is_finite() && a > 0.0))
    {
        return start;
    }
    // Start from a valid frame, then work in pixels of the straightened frame.
    let mut base = if extend { start.bounded_extended(w, h) } else { start.constrained(w, h) };
    // extending: the box the frame stays in (and it must keep part of the turned photo itself)
    let bounds = base.extended_bounds(w, h);
    if extend {
        let r = base.rect_px(w, h).intersect(&bounds);
        base.rect = r.scale(1.0 / w, 1.0 / h);
    } else if base.angle == 0.0 {
        // absorb the 1e-6 tolerance of `is_within_image` so the exact test below accepts the start
        let r = base.rect;
        base.rect = Rect::new(r.x0.clamp(0.0, 1.0), r.y0.clamp(0.0, 1.0), r.x1.clamp(0.0, 1.0), r.y1.clamp(0.0, 1.0));
    }
    let sr = base.rect_px(w, h);
    // Moving further than twice the image never matters; clamping keeps the searches well-conditioned.
    let (dx, dy) = (((pointer.x - grab.x) * w).clamp(-2.0 * w, 2.0 * w), ((pointer.y - grab.y) * h).clamp(-2.0 * h, 2.0 * h));
    // Ratios beyond 20:1 make even the minimum frame larger than the image; treat them as 20:1.
    let aspect = aspect.map(|a| a.clamp(1.0 / MAX_RATIO, MAX_RATIO));
    // Unrotated, the frame must be exactly inside (`is_within_image` tolerates 1e-6: a sliver past the edge and, after
    // any clamp, a shifted ratio).
    let feasible = |r: Rect| {
        if extend {
            r.x0 >= bounds.x0 && r.y0 >= bounds.y0 && r.x1 <= bounds.x1 && r.y1 <= bounds.y1 && overlaps_turned_photo(r, base.angle, w, h)
        } else if base.angle == 0.0 {
            r.x0 >= 0.0 && r.y0 >= 0.0 && r.x1 <= w && r.y1 <= h
        } else {
            CropGeometry { rect: r.scale(1.0 / w, 1.0 / h), angle: base.angle }.is_within_image(w, h)
        }
    };
    let min_side = MIN_CROP_FRACTION * w.min(h);

    let out = match (handle, aspect) {
        (CropHandle::Move, _) => {
            let slide = |cur: Rect, ax: f64, ay: f64| {
                let t = bisect_range(0.0, 1.0, |t| feasible(cur.translate(Vec2::new(ax * t, ay * t))));
                cur.translate(Vec2::new(ax * t, ay * t))
            };
            // straightened, go to the nearest place that fits, so the frame slides along tilted edges (#2299)
            let nearest = if base.angle != 0.0 && !extend {
                let from = |r: Rect| nearest_move(r, base.angle, w, h, Vec2::new(dx, dy)).map(|v| r.translate(v)).filter(|r| feasible(*r));
                // a frame at the tolerance's edge on opposite sides moves only once it is inside it
                from(sr).or_else(|| shrunk_inside(sr, base.angle, w, h).and_then(from))
            } else {
                None
            };
            match nearest {
                Some(r) => r,
                None => slide(slide(sr, dx, 0.0), 0.0, dy),
            }
        }
        (hd, None) => {
            let (mx0, mx1, my0, my1) = sides(hd);
            let grow = |cur: Rect, tx: f64, ty: f64| {
                // `tx`/`ty`: how far the moving edges would go; interpolate towards it (a frame already narrower than
                // the minimum keeps its width as floor: the drag may not enlarge it while the pointer moves the edge
                // the other way)
                let (floor_w, floor_h) = (min_side.min(cur.width()), min_side.min(cur.height()));
                let target = Rect::new(
                    if mx0 { (cur.x0 + tx).min(cur.x1 - floor_w) } else { cur.x0 },
                    if my0 { (cur.y0 + ty).min(cur.y1 - floor_h) } else { cur.y0 },
                    if mx1 { (cur.x1 + tx).max(cur.x0 + floor_w) } else { cur.x1 },
                    if my1 { (cur.y1 + ty).max(cur.y0 + floor_h) } else { cur.y1 },
                );
                let at = |t: f64| lerp_rect(cur, target, t);
                at(bisect_range(0.0, 1.0, |t| feasible(at(t))))
            };
            let cur = grow(sr, dx, 0.0);
            grow(cur, 0.0, dy)
        }
        (hd, Some(a)) => {
            let (mx0, _, my0, _) = sides(hd);
            let (min_w, min_h) = (min_side.max(min_side * a), min_side.max(min_side / a));
            // a frame already smaller than the minimum keeps its size as floor (as unlocked): a shrinking drag may not
            // enlarge it
            let (floor_w, floor_h) = (min_w.min(sr.width()), min_h.min(sr.height()));
            let c = sr.center();
            // Anchor: opposite corner / edge midpoint. `build(n, o)` = frame of width `n` keeping it, shifted by `o`
            // along the anchored edge (edge handles only).
            let (target_w, lowest_w, build): (f64, f64, Box<dyn Fn(f64, f64) -> Rect>) = match hd {
                CropHandle::Top | CropHandle::Bottom => {
                    let (ay, sy, edge) = if my0 { (sr.y1, -1.0, sr.y0) } else { (sr.y0, 1.0, sr.y1) };
                    let nh = (sy * (edge + dy - ay)).max(floor_h);
                    (nh * a, floor_h * a, Box::new(move |nw, o| vband(c.x + o, ay, sy, nw, a)))
                }
                CropHandle::Left | CropHandle::Right => {
                    let (ax, sx, edge) = if mx0 { (sr.x1, -1.0, sr.x0) } else { (sr.x0, 1.0, sr.x1) };
                    let nw = (sx * (edge + dx - ax)).max(floor_w);
                    (nw, floor_w, Box::new(move |nw, o| hband(ax, sx, c.y + o, nw, a)))
                }
                _ => {
                    let (ax, sx, ex) = if mx0 { (sr.x1, -1.0, sr.x0) } else { (sr.x0, 1.0, sr.x1) };
                    let (ay, sy, ey) = if my0 { (sr.y1, -1.0, sr.y0) } else { (sr.y0, 1.0, sr.y1) };
                    let (wx, wy) = (sx * (ex + dx - ax), sy * (ey + dy - ay));
                    let nw = ((wx + wy * a) / 2.0).max(floor_w);
                    (nw, floor_w, Box::new(move |nw, _| corner_rect(ax, sx, ay, sy, nw, a)))
                }
            };
            let target_w = target_w.min(2.0 * w.max(h * a));
            let slides = matches!(hd, CropHandle::Top | CropHandle::Bottom | CropHandle::Left | CropHandle::Right);
            let slides_x = matches!(hd, CropHandle::Top | CropHandle::Bottom);
            let extent = if slides_x { w } else { h };
            let along = if slides_x { Vec2::new(1.0, 0.0) } else { Vec2::new(0.0, 1.0) };
            // Frame of width `n`, centred on the anchored edge if it fits, else slid the least distance.
            let place = |n: f64| -> Option<Rect> {
                let at = |o: f64| build(n, o);
                if feasible(at(0.0)) {
                    return Some(at(0.0));
                }
                if !slides {
                    return None;
                }
                // Inside the image the fitting offsets form one interval, found exactly: take its point nearest zero.
                // (A stepped search could miss an interval narrower than its step: a locked edge drag stopped short of
                // the image edge.) Idea from upstream #5196 and #5252.
                if !extend {
                    let slid = slide_range(at(0.0), base.angle, w, h, along).map(|(lo, hi)| at(0.0_f64.clamp(lo, hi))).filter(|r| feasible(*r));
                    if slid.is_some() {
                        return slid;
                    }
                }
                const STEPS: u32 = 128;
                let step = extent / STEPS as f64;
                for k in 1..=STEPS {
                    for sign in [1.0, -1.0] {
                        let hi = sign * k as f64 * step;
                        if feasible(at(hi)) {
                            // closest feasible offset: bisect between the last infeasible and this one
                            let (mut bad, mut good) = (sign * (k - 1) as f64 * step, hi);
                            for _ in 0..40 {
                                let mid = (bad + good) / 2.0;
                                if feasible(at(mid)) {
                                    good = mid;
                                } else {
                                    bad = mid;
                                }
                            }
                            return Some(at(good));
                        }
                    }
                }
                None
            };
            if place(lowest_w).is_some() {
                let n = bisect_range(lowest_w, target_w.max(lowest_w), |n| place(n).is_some());
                place(n).unwrap_or(sr)
            } else {
                sr
            }
        }
    };
    let rect = out.scale(1.0 / w, 1.0 / h);
    if [rect.x0, rect.y0, rect.x1, rect.y1].iter().all(|v| v.is_finite()) { CropGeometry { rect, angle: base.angle } } else { start }
}

/// Offsets `o` for which `r` moved by `o · along` (straightened frame) lies inside a `w × h` image turned by `angle`
/// degrees, as a closed interval; `None` if none fit. Each frame corner moves along one line in image space, so every
/// image edge bounds `o` on one side.
fn slide_range(r: Rect, angle: f64, w: f64, h: f64, along: Vec2) -> Option<(f64, f64)> {
    let back = Affine::rotate_about(-angle.to_radians(), Point::new(w / 2.0, h / 2.0));
    let d = back.apply_vec(along);
    let (mut lo, mut hi) = (f64::NEG_INFINITY, f64::INFINITY);
    for c in r.corners() {
        let q = back.apply(c);
        for (at, step, size) in [(q.x, d.x, w), (q.y, d.y, h)] {
            if step.abs() < 1e-12 {
                if !(0.0..=size).contains(&at) {
                    return None;
                }
                continue;
            }
            let (a, b) = (-at / step, (size - at) / step);
            lo = lo.max(a.min(b));
            hi = hi.min(a.max(b));
        }
    }
    (lo <= hi && lo.is_finite() && hi.is_finite()).then_some((lo, hi))
}

/// Translation (pixels) nearest `want` keeping frame `r` inside a `w × h` image turned by `angle` degrees.
fn nearest_move(r: Rect, angle: f64, w: f64, h: f64, want: Vec2) -> Option<Vec2> {
    let back = Affine::rotate_about(-angle.to_radians(), Point::new(w / 2.0, h / 2.0));
    let (ex, ey) = (back.apply_vec(Vec2::new(1.0, 0.0)), back.apply_vec(Vec2::new(0.0, 1.0)));
    let (nx, ny) = (Vec2::new(ex.x, ey.x), Vec2::new(ex.y, ey.y));
    // never tighter than where the frame is, plus a slack so a zero-width strip survives rounding
    let (sx, sy) = (1e-9 * w, 1e-9 * h);
    let mut planes = Vec::with_capacity(16);
    for c in r.corners() {
        let q = back.apply(c);
        for (n, b, s) in [(nx, w - q.x, sx), (-nx, q.x, sx), (ny, h - q.y, sy), (-ny, q.y, sy)] {
            planes.push((n, b.max(0.0) + s));
        }
    }
    if planes.iter().all(|(n, b)| n.dot(want) <= *b) {
        return Some(want);
    }
    let lim = 4.0 * w.max(h);
    let mut poly = vec![Vec2::new(-lim, -lim), Vec2::new(lim, -lim), Vec2::new(lim, lim), Vec2::new(-lim, lim)];
    for (n, b) in &planes {
        poly = clip_half_plane(&poly, *n, *b);
    }
    poly.iter()
        .zip(poly.iter().cycle().skip(1))
        .map(|(a, b)| {
            let ab = *b - *a;
            let l2 = ab.dot(ab);
            let t = if l2 > 0.0 { ((want - *a).dot(ab) / l2).clamp(0.0, 1.0) } else { 0.0 };
            *a + ab * t
        })
        .filter(|v| v.x.is_finite() && v.y.is_finite())
        .min_by(|a, b| (*a - want).len().total_cmp(&(*b - want).len()))
}

/// `r` scaled about its centre by the largest factor down to `1 - 1e-5` that puts it inside a `w × h` image turned by
/// `angle` degrees.
fn shrunk_inside(r: Rect, angle: f64, w: f64, h: f64) -> Option<Rect> {
    let back = Affine::rotate_about(-angle.to_radians(), Point::new(w / 2.0, h / 2.0));
    let scaled = |k: f64| Rect::from_center(r.center(), r.width() * k, r.height() * k);
    let inside = |k: f64| {
        scaled(k).corners().iter().all(|c| {
            let q = back.apply(*c);
            q.x >= 0.0 && q.y >= 0.0 && q.x <= w && q.y <= h
        })
    };
    let lo = 1.0 - 1e-5;
    inside(lo).then(|| scaled(bisect_range(lo, 1.0, inside)))
}

/// The part of the convex polygon `poly` where `n · v <= b`.
fn clip_half_plane(poly: &[Vec2], n: Vec2, b: f64) -> Vec<Vec2> {
    let mut out = Vec::with_capacity(poly.len() + 1);
    for (p, q) in poly.iter().zip(poly.iter().cycle().skip(1)) {
        let (dp, dq) = (n.dot(*p) - b, n.dot(*q) - b);
        if dp <= 0.0 {
            out.push(*p);
        }
        if (dp <= 0.0) != (dq <= 0.0) {
            out.push(*p + (*q - *p) * (dp / (dp - dq)));
        }
    }
    out
}

/// Which sides a handle moves: (left, right, top, bottom).
fn sides(h: CropHandle) -> (bool, bool, bool, bool) {
    use CropHandle::*;
    (
        matches!(h, TopLeft | BottomLeft | Left),
        matches!(h, TopRight | BottomRight | Right),
        matches!(h, TopLeft | TopRight | Top),
        matches!(h, BottomLeft | BottomRight | Bottom),
    )
}

fn lerp_rect(a: Rect, b: Rect, t: f64) -> Rect {
    let l = |p: f64, q: f64| p + (q - p) * t;
    Rect::new(l(a.x0, b.x0), l(a.y0, b.y0), l(a.x1, b.x1), l(a.y1, b.y1))
}

/// Frame of width `nw` and ratio `a` extending from corner (`ax`, `ay`) in directions `sx`, `sy`.
fn corner_rect(ax: f64, sx: f64, ay: f64, sy: f64, nw: f64, a: f64) -> Rect {
    let nh = nw / a;
    Rect::from_points(Point::new(ax, ay), Point::new(ax + sx * nw, ay + sy * nh))
}

/// Frame whose top/bottom edge (at `ay`, growing in direction `sy`) is anchored, centred on `cx`.
fn vband(cx: f64, ay: f64, sy: f64, nw: f64, a: f64) -> Rect {
    let nh = nw / a;
    Rect::from_points(Point::new(cx - nw / 2.0, ay), Point::new(cx + nw / 2.0, ay + sy * nh))
}

/// Frame whose left/right edge (at `ax`, growing in direction `sx`) is anchored, centred on `cy`.
fn hband(ax: f64, sx: f64, cy: f64, nw: f64, a: f64) -> Rect {
    let nh = nw / a;
    Rect::from_points(Point::new(ax, cy - nh / 2.0), Point::new(ax + sx * nw, cy + nh / 2.0))
}

/// Largest `t` in `[lo, hi]` where `ok` holds, given it holds at `lo` and the good set is an interval (convex region).
fn bisect_range(lo: f64, hi: f64, ok: impl Fn(f64) -> bool) -> f64 {
    if ok(hi) {
        return hi;
    }
    let (mut good, mut bad) = (lo, hi);
    for _ in 0..48 {
        let mid = (good + bad) / 2.0;
        if ok(mid) {
            good = mid;
        } else {
            bad = mid;
        }
    }
    good
}

/// Whether frame `r` (straightened-frame pixels) covers some of the photo itself: the `w × h` photo turned by `angle`
/// degrees about its centre, not its axis-aligned box (empty corners on a straightened photo). Overlap needs an area;
/// touching doesn't count.
fn overlaps_turned_photo(r: Rect, angle: f64, w: f64, h: f64) -> bool {
    let (sin, cos) = angle.to_radians().sin_cos();
    let turn = Affine::rotate_about(angle.to_radians(), Point::new(w / 2.0, h / 2.0));
    let photo = [Point::new(0.0, 0.0), Point::new(w, 0.0), Point::new(w, h), Point::new(0.0, h)].map(|c| turn.apply(c));
    let frame = r.corners();
    // separating axes of two convex quadrilaterals: the frame's two edge directions and the photo's
    [Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0), Vec2::new(cos, sin), Vec2::new(-sin, cos)].iter().all(|axis| {
        let span = |pts: &[Point]| {
            pts.iter().map(|p| p.x * axis.x + p.y * axis.y).fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| (lo.min(v), hi.max(v)))
        };
        let (a, b) = (span(&frame), span(&photo));
        a.0.max(b.0) < a.1.min(b.1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use CropHandle::*;

    const W: f64 = 600.0;
    const H: f64 = 400.0;
    const EPS: f64 = 1e-6;

    fn geo(x0: f64, y0: f64, x1: f64, y1: f64) -> CropGeometry {
        CropGeometry { rect: Rect::new(x0, y0, x1, y1), angle: 0.0 }
    }
    fn p(x: f64, y: f64) -> Point {
        Point::new(x, y)
    }
    fn drag(g: CropGeometry, hd: CropHandle, from: Point, to: Point, aspect: Option<f64>) -> CropGeometry {
        drag_crop(g, hd, from, to, W, H, aspect)
    }
    fn px_aspect(g: &CropGeometry) -> f64 {
        g.rect.width() * W / (g.rect.height() * H)
    }
    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < EPS
    }

    // Feature: dragging a crop handle
    //   Scenario: a free corner drag inside the image
    #[test]
    fn given_free_crop_when_corner_dragged_inside_then_corner_follows_and_opposite_corner_stays() {
        let g = drag(geo(0.2, 0.2, 0.8, 0.8), BottomRight, p(0.8, 0.8), p(0.9, 0.7), None);
        assert!(near(g.rect.x0, 0.2) && near(g.rect.y0, 0.2));
        assert!(near(g.rect.x1, 0.9) && near(g.rect.y1, 0.7));
    }

    //   Scenario: dragging past the right edge (the weird behaviour of issue 295)
    #[test]
    fn given_corner_dragged_past_image_edge_then_it_stops_at_the_edge_and_anchor_stays() {
        let g = drag(geo(0.2, 0.2, 0.8, 0.8), BottomRight, p(0.8, 0.8), p(1.3, 0.7), None);
        assert!(near(g.rect.x0, 0.2) && near(g.rect.y0, 0.2), "anchor moved: {:?}", g.rect);
        assert!(near(g.rect.x1, 1.0), "stops at the edge: {:?}", g.rect);
        assert!(near(g.rect.y1, 0.7), "other axis still follows the pointer: {:?}", g.rect);
    }

    #[test]
    fn given_locked_aspect_when_corner_dragged_past_edge_then_ratio_and_anchor_hold() {
        let a = 1.5;
        let g = drag(geo(0.2, 0.2, 0.8, 0.2 + 0.6 * W / H / a), BottomRight, p(0.8, 0.6), p(1.4, 0.9), Some(a));
        assert!(near(g.rect.x0, 0.2) && near(g.rect.y0, 0.2), "{:?}", g.rect);
        assert!(near(px_aspect(&g), a), "{}", px_aspect(&g));
        assert!(g.rect.x1 <= 1.0 + EPS && g.rect.y1 <= 1.0 + EPS);
        assert!(g.rect.x1 > 0.95 || g.rect.y1 > 0.95, "grows until it touches an edge: {:?}", g.rect);
    }

    #[test]
    fn given_locked_aspect_when_edge_dragged_then_ratio_holds_and_frame_grows_about_its_midline() {
        let a = 2.0;
        let start = geo(0.3, 0.3, 0.7, 0.3 + 0.4 * W / H / a);
        let g = drag(start, Bottom, p(0.5, start.rect.y1), p(0.5, start.rect.y1 + 0.1), Some(a));
        assert!(near(g.rect.y0, start.rect.y0), "opposite edge stays");
        assert!(near(g.rect.center().x, start.rect.center().x), "grows symmetrically sideways");
        assert!(near(px_aspect(&g), a));
        assert!(g.rect.height() > start.rect.height());
    }

    #[test]
    fn given_move_past_edge_then_size_is_kept_and_frame_slides_along_the_edge() {
        let start = geo(0.5, 0.25, 0.9, 0.65);
        let g = drag(start, Move, p(0.7, 0.45), p(1.3, 0.55), None);
        assert!(near(g.rect.width(), 0.4) && near(g.rect.height(), 0.4));
        assert!(near(g.rect.x1, 1.0), "flush with the right edge: {:?}", g.rect);
        assert!(near(g.rect.y0, 0.35), "still follows the pointer vertically: {:?}", g.rect);
    }

    #[test]
    fn given_edge_dragged_across_the_opposite_edge_then_crop_keeps_a_minimum_size() {
        let g = drag(geo(0.2, 0.2, 0.8, 0.8), Right, p(0.8, 0.5), p(-0.5, 0.5), None);
        assert!(g.rect.width() * W >= MIN_CROP_FRACTION * H - EPS && g.rect.x1 > g.rect.x0);
        assert!(near(g.rect.x0, 0.2));
    }

    #[test]
    fn given_straightened_image_when_dragged_outside_then_crop_stays_inside_the_rotated_image() {
        let start = crate::crop_fit_angle(W, H, 12.0, Some(1.5));
        let c = start.rect.center();
        for hd in [TopLeft, TopRight, BottomRight, BottomLeft, Top, Right, Bottom, Left, Move] {
            for aspect in [None, Some(1.5)] {
                let g = drag(start, hd, c, p(3.0, -3.0), aspect);
                assert!(g.is_within_image(W, H), "{hd:?} {aspect:?}: {:?}", g.rect);
                assert_eq!(g.angle, 12.0);
            }
        }
    }

    #[test]
    fn given_hostile_numbers_then_the_start_crop_is_returned_not_a_panic() {
        let s = geo(0.2, 0.2, 0.8, 0.8);
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(drag(s, BottomRight, p(0.8, 0.8), p(bad, 0.5), None), s);
        }
        assert_eq!(drag_crop(s, BottomRight, p(0.8, 0.8), p(0.9, 0.9), 0.0, 400.0, None), s);
        assert_eq!(drag(s, BottomRight, p(0.8, 0.8), p(0.9, 0.9), Some(f64::NAN)), s);
        assert_eq!(drag(s, BottomRight, p(0.8, 0.8), p(0.9, 0.9), Some(-1.0)), s);
    }

    //   Scenario: a locked edge drag when the frame already touches the image edge (review finding)
    #[test]
    fn given_locked_frame_flush_with_the_top_when_right_edge_dragged_out_then_it_grows_sliding_down() {
        let a = 1.5;
        let start = geo(0.2, 0.0, 0.5, 0.3 * W / H * 0.0 + 0.3 * W / (a * H));
        let g = drag(start, Right, p(0.5, 0.2), p(0.9, 0.2), Some(a));
        assert!(near(g.rect.x0, 0.2), "anchor edge stays: {:?}", g.rect);
        assert!(g.rect.width() > start.rect.width() + 0.05, "it must grow: {:?}", g.rect);
        assert!(near(px_aspect(&g), a));
        assert!(g.is_within_image(W, H));
    }

    //   Scenario: a locked edge drag that must slide sideways to reach the image edge
    #[test]
    fn given_off_centre_locked_square_when_bottom_dragged_to_the_edge_then_it_fills_a_square_image() {
        let side = 1000.0;
        // left of centre, so growing about its midline runs out the left side first and the frame has to slide
        let start = geo(0.13, 0.0, 0.63, 0.5);
        let x = start.rect.center().x;
        let g = drag_crop(start, Bottom, p(x, 0.5), p(x, 1.0), side, side, Some(1.0));
        let r = g.rect;
        assert!(near(r.x0, 0.0) && near(r.y0, 0.0) && near(r.x1, 1.0) && near(r.y1, 1.0), "fills the image: {r:?}");
    }

    #[test]
    fn given_straightened_photo_when_off_centre_locked_edge_dragged_out_then_it_grows_inside_the_image() {
        let small = crate::crop_fit_angle(W, H, 8.0, Some(1.5));
        let c = small.rect.center();
        // a third of the fitted frame, pushed towards the top-left
        let (hw, hh) = (small.rect.width() / 6.0, small.rect.height() / 6.0);
        let start = CropGeometry { rect: Rect::new(c.x - 3.0 * hw, c.y - 3.0 * hh, c.x - hw, c.y - hh), angle: 8.0 };
        assert!(start.is_within_image(W, H));
        let g = drag(start, Right, p(start.rect.x1, c.y), p(1.5, c.y), Some(1.5));
        assert!(g.is_within_image(W, H) && near(px_aspect(&g), 1.5), "{g:?}");
        assert!(near(g.rect.x0, start.rect.x0), "the anchored edge stays: {g:?}");
        assert!(g.rect.width() > 2.0 * start.rect.width(), "it grows well past where it started: {g:?}");
    }

    #[test]
    fn given_full_fit_straightened_crop_when_locked_edge_dragged_then_it_still_respects_the_image() {
        let start = crate::crop_fit_angle(W, H, 20.0, Some(1.5));
        let g = drag(start, Right, p(0.9, 0.5), p(1.5, 0.5), Some(1.5));
        assert!(g.is_within_image(W, H) && near(px_aspect(&g), 1.5));
    }

    //   Scenario: extreme or hostile magnitudes
    #[test]
    fn given_an_extreme_locked_ratio_then_the_frame_can_still_be_moved() {
        let start = geo(0.1, 0.4, 0.9, 0.4 + 0.8 * W / (60.0 * H));
        let g = drag(start, Move, p(0.5, 0.4), p(0.5, 0.7), Some(60.0));
        assert!(g.rect.y0 > 0.5, "moved: {:?}", g.rect);
    }

    #[test]
    fn given_a_huge_finite_pointer_then_a_locked_corner_still_grows_to_the_edge() {
        let a = 1.5;
        let start = geo(0.2, 0.2, 0.5, 0.2 + 0.3 * W / (a * H));
        let g = drag(start, BottomRight, p(0.5, 0.4), p(1e300, 1e300), Some(a));
        assert!(g.rect.x1 > 0.95 || g.rect.y1 > 0.95, "{:?}", g.rect);
        let g = drag(start, BottomRight, p(0.5, 0.4), p(1e300, 1e300), None);
        assert!(near(g.rect.x1, 1.0) && near(g.rect.y1, 1.0), "{:?}", g.rect);
    }

    #[test]
    fn given_an_unrotated_image_then_results_never_leave_the_unit_square() {
        let g = drag(geo(0.2, 0.2, 0.8, 0.8), BottomRight, p(0.8, 0.8), p(5.0, 5.0), None);
        assert!(g.rect.x1 <= 1.0 && g.rect.y1 <= 1.0 && g.rect.x0 >= 0.0 && g.rect.y0 >= 0.0, "{:?}", g.rect);
    }

    mod props {
        use super::*;
        use proptest::prelude::*;

        fn any_handle() -> impl Strategy<Value = CropHandle> {
            (0u8..9).prop_map(|i| CropHandle::from_index(i).unwrap_or(Move))
        }

        proptest! {
            /// Whatever the pointer does, the crop stays valid; the anchor and the ratio hold.
            #[test]
            fn drag_is_always_inside_anchored_and_shaped(
                angle in -45.0f64..45.0,
                ratio in prop::option::of(0.3f64..4.0),
                hd in any_handle(),
                tx in -4.0f64..5.0, ty in -4.0f64..5.0,
                shrink in 0.2f64..1.0,
            ) {
                let base = crate::crop_fit_angle(W, H, angle, ratio);
                // a smaller start crop so there is room to move
                let c = base.rect.center();
                let start = CropGeometry { rect: Rect::from_center(c, base.rect.width() * shrink, base.rect.height() * shrink), angle };
                prop_assume!(start.is_within_image(W, H));
                let g = drag_crop(start, hd, c, p(tx, ty), W, H, ratio);
                prop_assert!(g.is_within_image(W, H), "{:?} -> {:?}", start.rect, g.rect);
                prop_assert!(g.rect.width() > 0.0 && g.rect.height() > 0.0);
                let min = MIN_CROP_FRACTION * W.min(H) - 1e-6;
                prop_assert!(g.rect.width() * W >= min.min(start.rect.width() * W) && g.rect.height() * H >= min.min(start.rect.height() * H), "min size {:?}", g.rect);
                if let Some(a) = ratio {
                    prop_assert!((px_aspect(&g) - a).abs() < 1e-6 * a.max(1.0), "ratio {a}: {}", px_aspect(&g));
                }
                // anchors: edges opposite the handle do not move
                let (s, r) = (start.rect, g.rect);
                let keep_l = matches!(hd, TopRight | BottomRight | Right);
                let keep_r = matches!(hd, TopLeft | BottomLeft | Left);
                let keep_t = matches!(hd, BottomLeft | BottomRight | Bottom);
                let keep_b = matches!(hd, TopLeft | TopRight | Top);
                {
                    if keep_l { prop_assert!((r.x0 - s.x0).abs() < 1e-6, "x0"); }
                    if keep_r { prop_assert!((r.x1 - s.x1).abs() < 1e-6, "x1"); }
                    if keep_t { prop_assert!((r.y0 - s.y0).abs() < 1e-6, "y0"); }
                    if keep_b { prop_assert!((r.y1 - s.y1).abs() < 1e-6, "y1"); }
                }
                if hd == Move {
                    prop_assert!((r.width() - s.width()).abs() < 1e-9 && (r.height() - s.height()).abs() < 1e-9);
                }
            }

            #[test]
            fn drag_never_panics_on_arbitrary_numbers(
                x0 in -2.0f64..3.0, y0 in -2.0f64..3.0, x1 in -2.0f64..3.0, y1 in -2.0f64..3.0,
                angle in -90.0f64..90.0, tx in -1e9f64..1e9, ty in -1e9f64..1e9,
                ratio in prop::option::of(-1.0f64..10.0), hd in any_handle(),
            ) {
                let g = drag_crop(CropGeometry { rect: Rect::new(x0, y0, x1, y1), angle }, hd, p(0.5, 0.5), p(tx, ty), W, H, ratio);
                prop_assert!(g.rect.x0.is_finite() && g.rect.y1.is_finite());
            }
        }
    }

    //   Scenario: moving a frame that fills a straightened photo's height (issue #2299)
    #[test]
    fn given_largest_locked_frame_on_a_straightened_photo_when_moved_sideways_then_it_slides_along_the_tilt() {
        for angle in [3.0, -10.0] {
            let a = 2.0 / 3.0;
            let start = crate::crop_fit_angle(W, H, angle, Some(a));
            let c = start.rect.center();
            let g = drag(start, Move, c, p(c.x - 0.5, c.y), Some(a));
            assert!(g.is_within_image(W, H), "{angle}: {:?}", g.rect);
            assert!(near(g.rect.width(), start.rect.width()) && near(g.rect.height(), start.rect.height()), "a move keeps the size");
            assert!(g.rect.x0 < start.rect.x0 - 0.2, "{angle}: stuck at {:?} (from {:?})", g.rect, start.rect);
            let gc = g.rect.center();
            let further = drag(g, Move, gc, p(gc.x - 0.5, gc.y), Some(a));
            assert!((further.rect.x0 - g.rect.x0).abs() < 1e-4, "{angle}: not at the left side: {:?} → {:?}", g.rect, further.rect);
            let back = drag(g, Move, c, p(c.x + 0.5, c.y), Some(a));
            assert!(back.rect.x1 > start.rect.x1 + 0.2, "{angle}: {:?}", back.rect);
        }
    }

    //   Scenario: a straightened move that fits goes exactly where the pointer says
    #[test]
    fn given_straightened_photo_when_a_small_frame_is_moved_inside_then_it_follows_the_pointer() {
        let start = CropGeometry { rect: Rect::new(0.4, 0.4, 0.5, 0.5), angle: 8.0 };
        let g = drag(start, Move, p(0.45, 0.45), p(0.5, 0.42), None);
        assert!(near(g.rect.x0, 0.45) && near(g.rect.y0, 0.37), "{:?}", g.rect);
    }

    //   Scenario: a frame a handle drag left within the tolerance past a tilted edge (review of #2299)
    #[test]
    fn given_a_frame_just_past_a_tilted_edge_when_moved_then_it_still_slides_and_a_click_changes_nothing() {
        let a = 2.0 / 3.0;
        let fit = crate::crop_fit_angle(W, H, 3.0, Some(a));
        let k = 1.0 + 5e-7 / fit.rect.height();
        let start = CropGeometry { rect: Rect::from_center(fit.rect.center(), fit.rect.width() * k, fit.rect.height() * k), angle: 3.0 };
        assert!(start.is_within_image(W, H));
        let c = start.rect.center();
        let z = drag(start, Move, c, c, Some(a)).rect;
        let s = start.rect;
        assert!(near(z.x0, s.x0) && near(z.y0, s.y0) && near(z.x1, s.x1) && near(z.y1, s.y1), "a click inside the frame moves nothing: {z:?}");
        let g = drag(start, Move, c, p(c.x - 0.5, c.y), Some(a));
        assert!(g.rect.x0 < start.rect.x0 - 0.2, "stuck at {:?}", g.rect);
        assert!(g.is_within_image(W, H));
    }

    //   Scenario: a frame a handle drag enlarged to a tilted edge (review of #2299)
    #[test]
    fn given_a_frame_enlarged_to_a_tilted_edge_by_a_handle_when_moved_then_it_still_slides() {
        let a = 2.0 / 3.0;
        for angle in [3.0, 6.0, -10.0, 12.0] {
            let fit = crate::crop_fit_angle(W, H, angle, Some(a));
            let small = CropGeometry { rect: Rect::from_center(fit.rect.center(), fit.rect.width() * 0.6, fit.rect.height() * 0.6), angle };
            // the second fills the photo's height, at the tolerance's edge top and bottom
            let shrunk = drag(fit, BottomRight, p(0.5, 0.5), p(0.35, 0.35), Some(a));
            for start in [small, shrunk] {
                let big = drag(start, BottomRight, p(0.5, 0.5), p(1.5, 1.5), Some(a));
                let c = big.rect.center();
                let g = drag(big, Move, c, p(c.x - 0.5, c.y), Some(a));
                assert!(g.rect.x0 < big.rect.x0 - 0.2, "{angle}: stuck at {:?}", g.rect);
                assert!(
                    g.is_within_image(W, H)
                        && (g.rect.width() / big.rect.width() - 1.0).abs() < 1e-5
                        && (g.rect.height() / big.rect.height() - 1.0).abs() < 1e-5,
                    "{angle}: {:?}",
                    g.rect
                );
            }
        }
    }

    //   Scenario: a smaller frame pushed sideways past a tilted edge slides along it (#2299)
    #[test]
    fn given_a_small_frame_pushed_past_a_tilted_edge_then_it_stops_on_the_edge_and_slides_along_it() {
        let start = CropGeometry { rect: Rect::new(0.35, 0.35, 0.55, 0.65), angle: 6.0 };
        let c = start.rect.center();
        let g = drag(start, Move, c, p(c.x - 0.2, c.y), None);
        assert!(near(g.rect.x0, 0.15) && near(g.rect.y0, 0.35), "{:?}", g.rect);
        let (a, b) = (drag(start, Move, c, p(c.x - 0.6, c.y), None), drag(start, Move, c, p(c.x - 1.0, c.y), None));
        for g in [a, b] {
            assert!(g.is_within_image(W, H) && g.rect.x0 < 0.01, "{:?}", g.rect);
        }
        assert!(b.rect.y0 > a.rect.y0 + 0.01 && a.rect.y0 > start.rect.y0, "{:?} then {:?}", a.rect, b.rect);
    }

    /// Issue #861: with Extend Past the Edge the frame may leave the photo up to the extended bounds but never loses it
    /// altogether; without it the same drag stops at the edge.
    #[test]
    fn an_extending_drag_goes_past_the_edge_within_its_bounds() {
        let full = geo(0.0, 0.0, 1.0, 1.0);
        let out = drag_crop_extended(full, Right, p(1.0, 0.5), p(1.3, 0.5), W, H, None);
        assert!((out.rect.x1 - 1.3).abs() < 1e-6, "{:?}", out.rect);
        assert_eq!(drag(full, Right, p(1.0, 0.5), p(1.3, 0.5), None).rect, full.rect, "without it the edge holds");
        // far past the bounds: stops on them
        let far = drag_crop_extended(full, TopLeft, p(0.0, 0.0), p(-9.0, -9.0), W, H, None);
        let b = full.extended_bounds(W, H);
        assert!((far.rect.x0 * W - b.x0).abs() < 1e-6 && (far.rect.y0 * H - b.y0).abs() < 1e-6, "{:?} vs {b:?}", far.rect);
        // a locked aspect keeps its shape past the edge
        let wide = drag_crop_extended(full, BottomRight, p(1.0, 1.0), p(1.2, 1.2), W, H, Some(1.5));
        let r = wide.rect_px(W, H);
        assert!((r.width() / r.height() - 1.5).abs() < 1e-6 && r.x1 > W, "{r:?}");
        // moved off the photo: it keeps some of it
        let small = geo(0.4, 0.4, 0.6, 0.6);
        let moved = drag_crop_extended(small, Move, p(0.5, 0.5), p(5.0, 5.0), W, H, None);
        let m = moved.rect_px(W, H);
        assert!(m.x0 < W && m.y0 < H && m.width() > 0.0, "{m:?}");
        // turned: the bounds follow the turned photo
        let turned = CropGeometry { rect: Rect::UNIT, angle: 10.0 };
        let t = drag_crop_extended(turned, Left, p(0.0, 0.5), p(-0.2, 0.5), W, H, None);
        assert!(t.rect.x0 < -0.15 && t.angle == 10.0, "{:?}", t.rect);
    }

    /// Hostile numbers never panic and leave a finite frame inside the extended bounds.
    #[test]
    fn an_extending_drag_survives_hostile_numbers() {
        for v in [f64::NAN, f64::INFINITY, -1e308, 1e308] {
            for hd in [TopLeft, Right, Move] {
                let g = drag_crop_extended(geo(0.0, 0.0, 1.0, 1.0), hd, p(0.5, 0.5), p(v, 0.5), W, H, None);
                assert!([g.rect.x0, g.rect.y0, g.rect.x1, g.rect.y1].iter().all(|x| x.is_finite()), "{v} {hd:?}");
                // a start that isn't a frame comes back as it was, as with `drag_crop`
                let start = geo(v, 0.0, 1.0, 1.0);
                let s = drag_crop_extended(start, hd, p(0.5, 0.5), p(0.6, 0.5), W, H, Some(v));
                assert!(s.rect.x1 == start.rect.x1 || [s.rect.x0, s.rect.y0, s.rect.x1, s.rect.y1].iter().all(|x| x.is_finite()), "{v} {hd:?}");
            }
        }
        let b = CropGeometry { rect: Rect::new(-50.0, -50.0, 50.0, 50.0), angle: 0.0 }.bounded_extended(W, H);
        let r = b.rect_px(W, H);
        let bounds = b.extended_bounds(W, H);
        assert!(r.x0 >= bounds.x0 - 1e-6 && r.x1 <= bounds.x1 + 1e-6, "{r:?}");
    }

    /// The overlay's numbering: 0..3 corners clockwise from top-left, 4..7 top/right/bottom/left, 8 move; nothing else
    /// is a handle (also past `u8` range once narrowed), names exact (case, empty).
    #[test]
    fn the_handle_numbering_and_names_are_the_overlays() {
        let order = [TopLeft, TopRight, BottomRight, BottomLeft, Top, Right, Bottom, Left, Move];
        for (i, want) in order.iter().enumerate() {
            assert_eq!(CropHandle::from_index(i as u8), Some(*want), "index {i}");
        }
        for bad in [9u8, 10, 127, 255] {
            assert_eq!(CropHandle::from_index(bad), None, "{bad}");
        }
        assert_eq!(u8::try_from(300u64).ok().and_then(CropHandle::from_index), None, "a number past u8 narrows to no handle");
        for (name, want) in [
            ("topLeft", TopLeft),
            ("topRight", TopRight),
            ("bottomRight", BottomRight),
            ("bottomLeft", BottomLeft),
            ("top", Top),
            ("right", Right),
            ("bottom", Bottom),
            ("left", Left),
            ("move", Move),
        ] {
            assert_eq!(CropHandle::from_name(name), Some(want), "{name}");
        }
        for bad in ["", "TopLeft", "TOP", "topleft", " top", "top ", "sideways"] {
            assert_eq!(CropHandle::from_name(bad), None, "{bad:?}");
        }
    }

    /// Smallest side is `MIN_CROP_FRACTION` of the image's *shorter* side: an edge dragged across the frame stops
    /// exactly there; a request just under is raised to it, at or just over is honoured.
    #[test]
    fn an_over_dragged_edge_stops_at_exactly_the_minimum_side() {
        let min = MIN_CROP_FRACTION * W.min(H);
        assert!((min - 8.0).abs() < 1e-12, "the shorter side's share, not the longer's (12)");
        let start = geo(0.2, 0.2, 0.8, 0.8);
        let width_after = |to_x: f64| drag(start, Right, p(0.8, 0.5), p(to_x, 0.5), None).rect.width() * W;
        // the pointer leaves the frame this wide (px): below, at, just above the minimum
        for (want_px, expect) in [(min - 3.0, min), (min - 1e-3, min), (min, min), (min + 1e-3, min + 1e-3), (min + 3.0, min + 3.0)] {
            let got = width_after(0.2 + want_px / W);
            assert!((got - expect).abs() < 1e-6, "asked {want_px}: {got}, expected {expect}");
        }
        assert!((width_after(-0.5) - min).abs() < 1e-6, "dragged across the opposite edge");
        // the other axis: the same minimum, in pixels, so it is a different fraction of the height
        let h_after = drag(start, Bottom, p(0.5, 0.8), p(0.5, -0.5), None).rect.height() * H;
        assert!((h_after - min).abs() < 1e-6, "{h_after}");
        // a locked shape: the minimum frame has that shape and no side under the minimum
        for a in [1.5, 0.5] {
            let g = drag(start, BottomRight, p(0.8, 0.8), p(-0.5, -0.5), Some(a));
            let (gw, gh) = (g.rect.width() * W, g.rect.height() * H);
            assert!(near(gw / gh, a) && gw >= min - 1e-9 && gh >= min - 1e-9, "{a}: {gw} x {gh}");
            assert!((gw.min(gh) - min).abs() < 1e-6, "{a}: the smaller side is the minimum itself: {gw} x {gh}");
        }
    }

    /// A non-drag returns the start frame at each guard's boundary: width/height or aspect of zero or below, and an
    /// empty start frame.
    #[test]
    fn input_that_is_not_a_drag_returns_the_start_frame() {
        let s = geo(0.2, 0.2, 0.8, 0.8);
        let moved = |w: f64, h: f64, aspect: Option<f64>| drag_crop(s, BottomRight, p(0.8, 0.8), p(0.9, 0.9), w, h, aspect);
        assert_ne!(moved(W, H, None), s, "a real drag moves it");
        for (w, h) in [(0.0, H), (-1.0, H), (W, 0.0), (W, -1.0), (0.0, 0.0), (-0.0, H)] {
            assert_eq!(moved(w, h, None), s, "{w} x {h}");
        }
        assert_ne!(moved(1e-9, 1e-9, None), s, "a tiny positive size is still a size");
        for a in [0.0, -0.0, -1.0, -1e-300, f64::NAN, f64::INFINITY] {
            assert_eq!(moved(W, H, Some(a)), s, "aspect {a}");
        }
        assert_ne!(moved(W, H, Some(1e-300)), s, "a tiny positive aspect is clamped to the longest ratio, not refused");
        for empty in [geo(0.5, 0.5, 0.5, 0.5), geo(0.5, 0.2, 0.5, 0.8), geo(0.8, 0.8, 0.2, 0.2)] {
            assert_eq!(drag(empty, BottomRight, p(0.5, 0.5), p(0.9, 0.9), None), empty, "{empty:?}");
        }
        // and non-finite input hands the start back even when the start is nowhere near the image
        let outside = geo(5.0, 5.0, 6.0, 6.0);
        assert_eq!(drag(outside, Move, p(5.5, 5.5), p(f64::NAN, 0.0), None), outside);
    }

    /// A locked ratio is held to `MAX_RATIO` (20:1 either way): 20 kept, longer comes out 20, inverse likewise.
    #[test]
    fn a_locked_ratio_beyond_the_limit_is_held_to_it() {
        let start = geo(0.1, 0.1, 0.2, 0.2);
        let aspect_after = |hd: CropHandle, a: f64, to: Point| {
            let g = drag(start, hd, p(0.2, 0.2), to, Some(a));
            px_aspect(&g)
        };
        for (asked, got) in [
            (MAX_RATIO, MAX_RATIO),
            (MAX_RATIO + 0.01, MAX_RATIO),
            (60.0, MAX_RATIO),
            (1.0 / MAX_RATIO, 1.0 / MAX_RATIO),
            (1.0 / (MAX_RATIO + 0.01), 1.0 / MAX_RATIO),
            (1.0 / 60.0, 1.0 / MAX_RATIO),
        ] {
            let r = aspect_after(BottomRight, asked, p(0.6, 0.6));
            assert!((r - got).abs() < 1e-6 * got.max(1.0), "asked {asked}: got {r}, expected {got}");
        }
        // an edge drag holds it too
        let r = aspect_after(Right, 60.0, p(0.5, 0.2));
        assert!((r - MAX_RATIO).abs() < 1e-5, "{r}");
    }

    /// A start frame already below the minimum side can't be enlarged by shrinking: the edge pushed inward stays (the
    /// minimum is its floor); dragging outward still grows it.
    #[test]
    fn a_frame_under_the_minimum_is_not_enlarged_by_a_shrinking_drag() {
        let tiny = geo(0.5, 0.5, 0.5 + 3.0 / W, 0.5 + 3.0 / H); // 3 px, the minimum is 8
        let shrink = drag(tiny, Left, p(0.5, 0.5), p(0.5 + 1.0 / W, 0.5), None);
        assert!(near(shrink.rect.x0, tiny.rect.x0) && near(shrink.rect.x1, tiny.rect.x1), "{:?}", shrink.rect);
        let shrink_v = drag(tiny, Top, p(0.5, 0.5), p(0.5, 0.5 + 1.0 / H), None);
        assert!(near(shrink_v.rect.y0, tiny.rect.y0) && near(shrink_v.rect.y1, tiny.rect.y1), "{:?}", shrink_v.rect);
        let grow = drag(tiny, Left, p(0.5, 0.5), p(0.5 - 20.0 / W, 0.5), None);
        assert!(near(grow.rect.x0, 0.5 - 20.0 / W) && near(grow.rect.x1, tiny.rect.x1), "{:?}", grow.rect);
        // the same with the aspect locked (1:1: the 3 px frame already has it): edges and a corner
        let locked = Some(1.0);
        for (handle, to) in [(Left, p(0.5 + 1.0 / W, 0.5)), (Top, p(0.5, 0.5 + 1.0 / H)), (TopLeft, p(0.5 + 1.0 / W, 0.5 + 1.0 / H))] {
            let shrink = drag(tiny, handle, p(0.5, 0.5), to, locked);
            let (w_px, h_px) = ((shrink.rect.x1 - shrink.rect.x0) * W, (shrink.rect.y1 - shrink.rect.y0) * H);
            assert!(w_px <= 3.0 + 1e-6 && h_px <= 3.0 + 1e-6, "{handle:?}: a locked shrinking drag enlarged the frame to {w_px} x {h_px} px");
        }
        let grow = drag(tiny, Left, p(0.5, 0.5), p(0.5 - 20.0 / W, 0.5), locked);
        assert!(near(grow.rect.x0, 0.5 - 20.0 / W) && near(grow.rect.x1, tiny.rect.x1), "{:?}", grow.rect);
    }

    /// `is_within_image` forgives 1e-6 of the image's size (relative); the drag's "absorb the tolerance" steps are
    /// written for exactly that, so the two are pinned together: just inside passes, just outside doesn't.
    #[test]
    fn the_within_image_tolerance_this_module_relies_on_is_one_millionth() {
        let past = |k: f64| CropGeometry { rect: Rect::new(0.5, 0.5, 1.0 + k, 1.0), angle: 0.0 };
        assert!(past(0.5e-6).is_within_image(W, H));
        assert!(!past(2e-6).is_within_image(W, H));
        // and the drag never leaves such a sliver on an unrotated image: it clamps to the edge exactly
        let g = drag(past(0.5e-6), Move, p(0.7, 0.7), p(0.7, 0.7), None);
        assert!(g.rect.x1 <= 1.0, "{:?}", g.rect);
    }

    /// Extending past the edge keeps part of the *turned photo*, not just its axis-aligned box: on a straightened
    /// photo the box's corners are empty and a frame parked in one holds no photo.
    #[test]
    fn an_extending_drag_on_a_straightened_photo_keeps_part_of_the_photo_itself() {
        // does the frame cover any of the turned photo? (sampled, independent of the code under test)
        let covers_photo = |g: &CropGeometry| {
            let r = g.rect_px(W, H);
            let back = Affine::rotate_about(-g.angle.to_radians(), Point::new(W / 2.0, H / 2.0));
            (0..=40).any(|i| {
                (0..=40).any(|j| {
                    let q = back.apply(Point::new(r.x0 + r.width() * i as f64 / 40.0, r.y0 + r.height() * j as f64 / 40.0));
                    q.x > 0.0 && q.x < W && q.y > 0.0 && q.y < H
                })
            })
        };
        for angle in [30.0, -30.0, 45.0, 12.0] {
            let start = CropGeometry { rect: Rect::new(0.4, 0.4, 0.5, 0.5), angle };
            assert!(covers_photo(&start));
            for to in [p(-9.0, -9.0), p(9.0, -9.0), p(9.0, 9.0), p(-9.0, 9.0)] {
                let g = drag_crop_extended(start, Move, p(0.45, 0.45), to, W, H, None);
                assert!(covers_photo(&g), "angle {angle}, towards {to:?}: parked at {:?}, holding none of the photo", g.rect);
                assert_eq!(g.angle, angle);
                // an edge pulled out to the far corner keeps part of the photo too
                let e = drag_crop_extended(start, TopLeft, p(0.4, 0.4), to, W, H, None);
                assert!(covers_photo(&e), "angle {angle}, corner towards {to:?}: {:?}", e.rect);
            }
        }
        // unturned, the photo is its own box: the old rule and the new one agree
        let start = geo(0.4, 0.4, 0.5, 0.5);
        let g = drag_crop_extended(start, Move, p(0.45, 0.45), p(9.0, 9.0), W, H, None);
        assert!(g.rect.x0 < 1.0 && g.rect.y0 < 1.0 && g.rect.width() > 0.0, "{:?}", g.rect);
    }

    /// The overlap test is real: touching the turned photo's edge only doesn't keep part of it, a sliver overlap does,
    /// a frame in an empty corner of the box does not.
    #[test]
    fn overlap_with_the_turned_photo_needs_an_area() {
        // 600 x 400 turned 30 degrees: the box around it is about 720 x 646 about the centre (300, 200)
        let (a, c) = (30.0, Point::new(W / 2.0, H / 2.0));
        let corner_of_box = Rect::new(c.x - 359.0, c.y - 322.0, c.x - 340.0, c.y - 304.0);
        assert!(!overlaps_turned_photo(corner_of_box, a, W, H), "the box's top left corner is empty");
        assert!(overlaps_turned_photo(Rect::new(250.0, 150.0, 350.0, 250.0), a, W, H), "the centre is photo");
        assert!(overlaps_turned_photo(Rect::new(0.0, 0.0, W, H), 0.0, W, H));
        assert!(!overlaps_turned_photo(Rect::new(W, 0.0, W + 10.0, H), 0.0, W, H), "touching along an edge is not overlap");
        assert!(overlaps_turned_photo(Rect::new(W - 1e-3, 0.0, W + 10.0, H), 0.0, W, H), "a sliver is");
    }

    fn drawn(from: Point, to: Point, aspect: Option<f64>, angle: f64, extend: bool) -> CropGeometry {
        draw_crop(CropGeometry { angle, ..Default::default() }, from, to, W, H, aspect, extend)
    }

    #[test]
    fn a_drawn_crop_spans_from_the_press_to_the_pointer_in_every_direction() {
        for (to, want) in [
            (p(0.7, 0.8), geo(0.5, 0.5, 0.7, 0.8)),
            (p(0.3, 0.8), geo(0.3, 0.5, 0.5, 0.8)),
            (p(0.7, 0.2), geo(0.5, 0.2, 0.7, 0.5)),
            (p(0.3, 0.2), geo(0.3, 0.2, 0.5, 0.5)),
        ] {
            let g = drawn(p(0.5, 0.5), to, None, 0.0, false);
            assert!(near(g.rect.x0, want.rect.x0) && near(g.rect.y0, want.rect.y0), "{to:?}: {g:?}");
            assert!(near(g.rect.x1, want.rect.x1) && near(g.rect.y1, want.rect.y1), "{to:?}: {g:?}");
            let locked = drawn(p(0.5, 0.5), to, Some(1.5), 0.0, false);
            assert!(near(px_aspect(&locked), 1.5), "{to:?}: {locked:?}");
            assert_eq!(locked.rect.center().x < 0.5, to.x < 0.5);
            assert_eq!(locked.rect.center().y < 0.5, to.y < 0.5);
        }
    }

    #[test]
    fn a_drawn_crop_stops_at_the_edge_and_keeps_its_anchor() {
        let g = drawn(p(0.4, 0.4), p(3.0, 3.0), None, 0.0, false);
        assert!(near(g.rect.x0, 0.4) && near(g.rect.y0, 0.4) && near(g.rect.x1, 1.0) && near(g.rect.y1, 1.0), "{g:?}");
        let g = drawn(p(0.4, 0.4), p(3.0, 0.5), None, 0.0, false);
        assert!(near(g.rect.x1, 1.0) && near(g.rect.y1, 0.5), "one side at the edge, the other follows: {g:?}");
        let g = drawn(p(0.4, 0.4), p(3.0, 3.0), Some(1.0), 0.0, false);
        assert!(near(px_aspect(&g), 1.0) && near(g.rect.y1, 1.0) && near(g.rect.x0, 0.4), "{g:?}");
    }

    #[test]
    fn a_drawn_crop_is_at_least_the_smallest_side_and_a_press_off_the_photo_starts_at_its_edge() {
        let g = drawn(p(0.5, 0.5), p(0.5001, 0.5001), None, 0.0, false);
        assert!(near(g.rect.width() * W, MIN_CROP_FRACTION * H) && near(g.rect.height() * H, MIN_CROP_FRACTION * H), "{g:?}");
        let g = drawn(p(-0.3, -0.2), p(0.4, 0.4), None, 0.0, false);
        assert!(near(g.rect.x0, 0.0) && near(g.rect.y0, 0.0) && near(g.rect.x1, 0.4) && near(g.rect.y1, 0.4), "{g:?}");
        // off the photo and dragging further off: the smallest crop, inside
        let g = drawn(p(-0.3, 0.5), p(-0.5, 0.7), None, 0.0, false);
        assert!(g.is_within_image(W, H) && g.rect.width() > 0.0, "{g:?}");
    }

    #[test]
    fn a_drawn_crop_stays_on_a_straightened_photo() {
        for angle in [-45.0, -12.0, -0.5, 0.5, 8.0, 30.0, 45.0] {
            for from in [p(0.5, 0.5), p(0.1, 0.1), p(0.0, 0.0), p(-0.5, 0.5), p(1.4, 1.2), p(0.9, 0.2)] {
                for to in [p(0.9, 0.9), p(0.1, 0.1), p(2.0, -1.0), p(-1.0, 2.0), p(0.5, 0.5)] {
                    for aspect in [None, Some(1.5), Some(1.0 / 1.5), Some(1.0)] {
                        let g = drawn(from, to, aspect, angle, false);
                        let what = format!("{angle} {from:?} {to:?} {aspect:?}: {g:?}");
                        assert!(g.is_within_image(W, H), "{what}");
                        assert!(g.rect.width() > 0.0 && g.rect.height() > 0.0 && g.rect != Rect::UNIT, "{what}");
                        if let Some(a) = aspect {
                            assert!((px_aspect(&g) - a).abs() < 1e-3, "{what}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn an_extending_drawn_crop_reaches_past_the_photo_but_keeps_part_of_it() {
        let g = drawn(p(0.5, 0.5), p(1.3, 1.2), None, 0.0, true);
        assert!(g.rect.x1 > 1.0 && g.rect.y1 > 1.0 && near(g.rect.x0, 0.5), "{g:?}");
        let start = geo(0.2, 0.2, 0.8, 0.8);
        let none = draw_crop(start, p(1.2, 1.2), p(1.4, 1.4), W, H, None, true);
        assert_eq!(none, start, "a box that doesn't reach the photo yet changes nothing");
        let g = draw_crop(start, p(1.2, 1.2), p(0.8, 0.8), W, H, Some(1.5), true);
        assert!(near(px_aspect(&g), 1.5) && g.rect.x0 < 1.0 && g.rect.x1 > 1.0, "{g:?}");
    }

    #[test]
    fn drawing_returns_the_start_crop_for_input_that_is_not_a_drag() {
        let start = geo(0.1, 0.2, 0.6, 0.7);
        for bad in [f64::NAN, f64::INFINITY] {
            assert_eq!(draw_crop(start, p(bad, 0.5), p(0.6, 0.6), W, H, None, false), start);
            assert_eq!(draw_crop(start, p(0.5, 0.5), p(0.6, bad), W, H, None, false), start);
            assert_eq!(draw_crop(start, p(0.5, 0.5), p(0.6, 0.6), W, H, Some(bad), false), start);
        }
        assert_eq!(draw_crop(start, p(0.5, 0.5), p(0.6, 0.6), 0.0, H, None, false), start);
        let g = draw_crop(start, p(1e300, -1e300), p(-1e300, 1e300), W, H, None, false);
        assert!(g.is_within_image(W, H), "{g:?}");
    }

    #[test]
    fn a_drawn_crop_turns_only_past_the_delay() {
        let at = |was, degrees: f64| draw_portrait(was, degrees.to_radians().cos(), degrees.to_radians().sin());
        let d = DRAW_TURN_DELAY_DEG;
        assert!(!at(None, 44.0) && at(None, 46.0));
        assert!(!at(Some(false), 45.0 + d - 0.5) && at(Some(false), 45.0 + d + 0.5));
        assert!(at(Some(true), 45.0 - d + 0.5) && !at(Some(true), 45.0 - d - 0.5));
        // the same in every quadrant
        assert!(at(None, 180.0 - 60.0) && at(None, 240.0) && !at(None, 170.0) && !at(None, -20.0));
        assert!(draw_portrait(Some(true), f64::NAN, 1.0));
    }

    #[test]
    fn a_pulled_corner_turns_past_the_angle_and_the_short_side() {
        let size = (300.0, 200.0);
        let turn = |was, x: f64, y: f64| corner_portrait(false, was, (x, y), size, false);
        assert!(!turn(false, 100.0, 219.0) && turn(false, 100.0, 221.0), "10 % past the short side");
        assert!(!turn(false, 180.0, 250.0) && turn(false, 160.0, 250.0), "55° from the longer side");
        assert!(turn(true, 200.0, 250.0), "between the two lines it stays turned");
        assert!(!turn(true, 400.0, 250.0), "back below 35°");
        assert!(!turn(true, 250.0, 190.0), "back inside the starting box");
        // a portrait box is the same with the axes swapped
        let tall = |was, x: f64, y: f64| corner_portrait(true, was, (x, y), (200.0, 300.0), false);
        assert!(tall(true, 219.0, 100.0) && !tall(true, 221.0, 100.0) && !tall(false, 250.0, 200.0) && tall(false, 190.0, 250.0));
        // at the edge of the allowed area 20 points are enough
        assert!(!corner_portrait(false, false, (100.0, 219.0), size, true) && corner_portrait(false, false, (100.0, 221.0), size, true));
        let big = (900.0, 600.0);
        assert!(!corner_portrait(false, false, (100.0, 625.0), big, false) && corner_portrait(false, false, (100.0, 625.0), big, true));
    }

    #[test]
    fn near_or_past_the_fixed_corner_and_bad_numbers_turn_nothing() {
        for was in [false, true] {
            for corner in [(2.0, 19.0), (19.0, 2.0), (0.0, 900.0), (-5.0, 900.0), (900.0, -5.0), (f64::NAN, 1.0), (1.0, f64::INFINITY)] {
                assert_eq!(corner_portrait(false, was, corner, (300.0, 200.0), true), was, "{corner:?}");
            }
        }
    }

    #[test]
    fn the_edge_is_close_when_less_than_a_tenth_of_the_short_side_is_left() {
        let at = |r: CropGeometry, h: CropHandle, extend| corner_turn_at_edge(r, h, W, H, extend);
        let full = geo(0.0, 0.0, 1.0, 1.0);
        for hd in [TopLeft, TopRight, BottomRight, BottomLeft] {
            assert!(at(full, hd, false), "{hd:?}");
            assert!(!at(geo(0.3, 0.3, 0.7, 0.7), hd, false), "{hd:?}");
        }
        assert!(!at(full, Top, false) && !at(full, Move, false), "corners only");
        // only the side the box would grow past its short side on counts
        let low = geo(0.1, 0.5, 0.7, 0.98);
        assert!(at(low, BottomRight, false) && !at(low, TopRight, false));
        assert!(!at(low, BottomRight, true), "extending, there is room past the photo");
        let mut bad = full;
        bad.angle = f64::NAN;
        assert!(!at(bad, TopLeft, false) && !corner_turn_at_edge(full, TopLeft, 0.0, H, false));
    }

    /// A move takes the frame by `pointer - grab` (right/down positive); swapping the two moves it the opposite way by
    /// the same amount (loupe pointer drag swaps them; arrow keys don't).
    #[test]
    fn a_move_goes_the_way_from_grab_to_pointer() {
        let start = geo(0.4, 0.4, 0.6, 0.6);
        let (a, b) = (p(0.5, 0.5), p(0.55, 0.45));
        let fwd = drag(start, Move, a, b, None);
        assert!(near(fwd.rect.x0, 0.45) && near(fwd.rect.x1, 0.65), "right: {:?}", fwd.rect);
        assert!(near(fwd.rect.y0, 0.35) && near(fwd.rect.y1, 0.55), "up: {:?}", fwd.rect);
        let back = drag(start, Move, b, a, None);
        assert!(near(back.rect.x0, 0.35) && near(back.rect.y0, 0.45), "swapped, the other way: {:?}", back.rect);
    }
}
