//! Snapping a moved or resized cell to page edges, margins, the centre lines, guides and the
//! other cells' edges ([`SnapTargets::for_page`]), or to a regular grid ([`SnapTargets::grid`]).

use crate::{Guide, Page, PageLayout, Rect};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SnapTargets {
    /// Vertical lines (x positions).
    pub xs: Vec<f32>,
    /// Horizontal lines (y positions).
    pub ys: Vec<f32>,
}

impl SnapTargets {
    /// Targets for moving cell `moving` on `layout`: trim edges, margins, centre lines, guides and
    /// the edges and centres of every other cell.
    pub fn for_page(page: &Page, layout: &PageLayout, moving: Option<usize>) -> SnapTargets {
        let mut t = SnapTargets::default();
        let mut add = |r: &Rect| {
            let (cx, cy) = r.center();
            t.xs.extend([r.x, cx, r.right()]);
            t.ys.extend([r.y, cy, r.bottom()]);
        };
        add(&page.trim());
        add(&page.content());
        for (i, c) in layout.cells.iter().enumerate() {
            if Some(i) != moving {
                add(&c.rect);
            }
        }
        for g in &layout.guides {
            match *g {
                Guide::Vertical(x) => t.xs.push(x),
                Guide::Horizontal(y) => t.ys.push(y),
            }
        }
        t.xs.retain(|v| v.is_finite());
        t.ys.retain(|v| v.is_finite());
        t
    }
}

/// Most grid lines per axis [`SnapTargets::grid`] makes (a 0.01 pt step on a large page would
/// otherwise be millions of lines).
pub const MAX_GRID_LINES: usize = 4_000;

impl SnapTargets {
    /// Grid lines every `step` points across the area inside the margins, counted from its
    /// top-left corner; its right and bottom edges are lines too. A step that isn't a positive
    /// finite number gives no lines; a step so fine it would exceed [`MAX_GRID_LINES`] per axis is
    /// coarsened to fit.
    pub fn grid(page: &Page, step: f32) -> SnapTargets {
        let area = page.content();
        let finite = [area.x, area.y, area.w, area.h].iter().all(|v| v.is_finite());
        if !(step.is_finite() && step > 0.0) || !finite {
            return SnapTargets::default();
        }
        let axis = |start: f32, len: f32| -> Vec<f32> {
            let len = len.max(0.0);
            let step = if len / step > MAX_GRID_LINES as f32 { len / MAX_GRID_LINES as f32 } else { step };
            let n = if step > 0.0 { ((len / step).floor() as usize).min(MAX_GRID_LINES) } else { 0 };
            let mut v: Vec<f32> = (0..=n).map(|k| start + k as f32 * step).collect();
            if v.last().is_none_or(|l| (start + len - l).abs() > 1e-3) {
                v.push(start + len);
            }
            v.retain(|x| x.is_finite());
            v
        };
        SnapTargets { xs: axis(area.x, area.w), ys: axis(area.y, area.h) }
    }
}

/// The smallest shift (|shift| ≤ `tol`) that brings one of `edges` onto one of `lines`.
fn best_shift(edges: [f32; 3], lines: &[f32], tol: f32) -> Option<f32> {
    let mut best: Option<f32> = None;
    for e in edges {
        for l in lines {
            let d = l - e;
            if d.abs() <= tol && best.is_none_or(|b| d.abs() < b.abs()) {
                best = Some(d);
            }
        }
    }
    best
}

/// `rect` moved so its nearest edge or centre lies on a target within `tol` points, per axis.
/// The second value says which axes snapped (for drawing the snap line).
pub fn snap_move(rect: Rect, targets: &SnapTargets, tol: f32) -> (Rect, [Option<f32>; 2]) {
    let tol = if tol.is_finite() { tol.max(0.0) } else { 0.0 };
    let (cx, cy) = rect.center();
    let dx = best_shift([rect.x, cx, rect.right()], &targets.xs, tol);
    let dy = best_shift([rect.y, cy, rect.bottom()], &targets.ys, tol);
    let out = Rect { x: rect.x + dx.unwrap_or(0.0), y: rect.y + dy.unwrap_or(0.0), ..rect };
    let (ox, oy) = out.center();
    let line =
        |d: Option<f32>, edges: [f32; 3], lines: &[f32]| d.and_then(|_| edges.into_iter().find(|e| lines.iter().any(|l| (l - e).abs() < 1e-3)));
    (out, [line(dx, [out.x, ox, out.right()], &targets.xs), line(dy, [out.y, oy, out.bottom()], &targets.ys)])
}

/// Resizing from the bottom-right corner: the right and bottom edges snap.
pub fn snap_resize(rect: Rect, targets: &SnapTargets, tol: f32) -> Rect {
    let tol = if tol.is_finite() { tol.max(0.0) } else { 0.0 };
    let r = rect.right();
    let b = rect.bottom();
    let dx = best_shift([r, r, r], &targets.xs, tol).unwrap_or(0.0);
    let dy = best_shift([b, b, b], &targets.ys, tol).unwrap_or(0.0);
    Rect { w: (rect.w + dx).max(1.0), h: (rect.h + dy).max(1.0), ..rect }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cell, Insets, Size};

    #[test]
    fn snaps_to_margin_guide_and_other_cell() {
        let page = Page::new(Size::new(600.0, 800.0)).with_margins(Insets::all(36.0));
        let layout = PageLayout {
            cells: vec![Cell::photo(Rect::new(300.0, 300.0, 100.0, 100.0)), Cell::photo(Rect::new(40.0, 500.0, 50.0, 50.0))],
            guides: vec![Guide::Horizontal(520.0)],
        };
        let t = SnapTargets::for_page(&page, &layout, Some(1));
        let (r, lines) = snap_move(layout.cells[1].rect, &t, 6.0);
        assert_eq!(r.x, 36.0); // left margin
        assert_eq!(r.y, 495.0); // its centre (525) onto the guide at 520
        assert_eq!(lines, [Some(36.0), Some(520.0)]);
        // far from everything: unchanged
        let (r2, l2) = snap_move(Rect::new(150.0, 150.0, 10.0, 10.0), &t, 2.0);
        assert_eq!(r2, Rect::new(150.0, 150.0, 10.0, 10.0));
        assert_eq!(l2, [None, None]);
        // the other cell's right edge
        let rs = snap_resize(Rect::new(250.0, 100.0, 148.0, 30.0), &t, 4.0);
        assert_eq!(rs.right(), 400.0);
        // hostile tolerance
        assert_eq!(snap_move(Rect::new(37.0, 37.0, 1.0, 1.0), &t, f32::NAN).0.x, 37.0);
    }

    #[test]
    fn grid_lines_start_at_the_margin_and_snap_both_ways() {
        let page = Page::new(Size::new(612.0, 792.0)).with_margins(Insets::all(36.0));
        let g = SnapTargets::grid(&page, 18.0);
        assert_eq!(g.xs.first(), Some(&36.0));
        assert_eq!(g.xs.last(), Some(&576.0));
        assert!(g.xs.contains(&54.0) && g.ys.contains(&72.0));
        // a cell dragged near a grid crossing lands on it
        let (r, _) = snap_move(Rect::new(55.0, 73.0, 108.0, 54.0), &g, 4.0);
        assert_eq!((r.x, r.y), (54.0, 72.0));
        // and its bottom-right corner snaps when resized
        let r = snap_resize(Rect::new(54.0, 72.0, 105.0, 52.0), &g, 4.0);
        assert_eq!((r.right(), r.bottom()), (162.0, 126.0));
        // the far margin is a line even off the grid
        let odd = SnapTargets::grid(&page, 100.0);
        assert_eq!(odd.xs, vec![36.0, 136.0, 236.0, 336.0, 436.0, 536.0, 576.0]);
    }

    #[test]
    fn hostile_grid_steps_give_no_or_bounded_lines() {
        let page = Page::new(Size::new(612.0, 792.0));
        for bad in [0.0, -5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(SnapTargets::grid(&page, bad), SnapTargets::default(), "{bad}");
        }
        let fine = SnapTargets::grid(&page, 1e-6);
        assert!(fine.xs.len() <= MAX_GRID_LINES + 2 && fine.ys.len() <= MAX_GRID_LINES + 2);
        assert!(fine.xs.iter().all(|v| v.is_finite() && (0.0..=612.0 + 1e-2).contains(v)));
        // a step larger than the page: its edges only
        assert_eq!(SnapTargets::grid(&page, 10_000.0).xs, vec![0.0, 612.0]);
    }
}
