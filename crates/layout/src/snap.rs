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

/// Most grid steps per axis [`SnapTargets::grid`] makes, so at most `MAX_GRID_LINES + 2` lines: the
/// first, one per step, and the far edge when it is not already a step (a 0.01 pt step on a
/// large page would otherwise be millions of lines).
pub const MAX_GRID_LINES: usize = 4_000;

impl SnapTargets {
    /// Grid lines every `step` points across the area inside the margins, counted from its
    /// top-left corner; its right and bottom edges are lines too. A step that isn't a positive
    /// finite number gives no lines; a step so fine it would exceed [`MAX_GRID_LINES`] steps per
    /// axis is coarsened to fit (so at most `MAX_GRID_LINES + 2` lines).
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

    /// A line within `tol` snaps, the boundary itself included; one `tol + ε` away does not; a
    /// negative tolerance snaps nothing (not even a rect already on a line); a resize never
    /// collapses a cell below 1 pt.
    #[test]
    fn snap_tolerance_is_inclusive_and_floors_are_pinned() {
        let t = SnapTargets { xs: vec![100.0], ys: vec![200.0] };
        let at = |dx: f32, tol: f32| snap_move(Rect::new(100.0 + dx, 10.0, 0.0, 0.0), &t, tol).0.x;
        assert_eq!(at(4.0, 4.0), 100.0, "exactly tol away snaps");
        assert_eq!(at(3.9, 4.0), 100.0, "just inside");
        assert_eq!(at(4.1, 4.0), 100.0 + 4.1, "just outside");
        assert_eq!(at(-4.0, 4.0), 100.0, "either side");
        assert_eq!(at(0.5, -4.0), 100.5, "a negative tolerance is none");
        // a negative tolerance is 0: a rect on the line stays on it and reports it, as with 0
        let on = Rect::new(100.0, 10.0, 0.0, 0.0);
        assert_eq!(snap_move(on, &t, -4.0), snap_move(on, &t, 0.0));
        assert_eq!(snap_move(on, &t, -4.0).1[0], Some(100.0));
        assert_eq!(at(0.0, 0.0), 100.0, "tol 0 still keeps a rect that is on the line");
        assert_eq!(at(0.5, 0.0), 100.5, "tol 0 snaps nothing off the line");
        let y = |dy: f32, tol: f32| snap_move(Rect::new(10.0, 200.0 + dy, 0.0, 0.0), &t, tol).0.y;
        assert_eq!((y(4.0, 4.0), y(4.1, 4.0)), (200.0, 200.0 + 4.1));
        // resize: the right/bottom edge at exactly tol snaps; the cell is never under 1 pt
        let r = snap_resize(Rect::new(0.0, 0.0, 96.0, 50.0), &t, 4.0);
        assert_eq!(r.right(), 100.0);
        assert!((snap_resize(Rect::new(0.0, 0.0, 96.1, 50.0), &t, 4.0).right() - 100.0).abs() < 1e-3);
        assert_eq!(snap_resize(Rect::new(0.0, 0.0, 95.9, 50.0), &t, 4.0).right(), 95.9);
        let small = snap_resize(Rect::new(99.5, 199.5, 0.2, 0.2), &SnapTargets { xs: vec![99.0], ys: vec![199.0] }, 4.0);
        assert_eq!((small.w, small.h), (1.0, 1.0));
        // the 1 pt floor: a cell of exactly 1 pt, and one just over it, shrink no further
        let far = SnapTargets { xs: vec![-50.0], ys: vec![-50.0] };
        for w in [1.0f32, 1.01, 1.5] {
            let r = snap_resize(Rect::new(0.0, 0.0, w, w), &far, 4.0);
            assert_eq!((r.w, r.h), (w, w), "{w}: far from every line");
        }
        let squeezed = snap_resize(Rect::new(10.0, 10.0, 1.01, 1.01), &SnapTargets { xs: vec![10.5], ys: vec![10.5] }, 4.0);
        assert_eq!((squeezed.w, squeezed.h), (1.0, 1.0), "snapped below 1 pt is 1 pt");
        assert_eq!(snap_resize(Rect::new(0.0, 0.0, 96.0, 50.0), &t, f32::NAN).w, 96.0);
    }

    #[test]
    fn grid_coarsening_keeps_lines_spread_over_the_whole_area() {
        let page = Page::new(Size::new(612.0, 792.0));
        let spread = |v: &[f32], len: f32| {
            assert!(v.len() <= MAX_GRID_LINES + 2, "{}", v.len());
            assert!(v.len() >= MAX_GRID_LINES, "coarsened to the cap, not dropped: {}", v.len());
            assert!(v.windows(2).all(|w| w[1] - w[0] > 1e-3), "strictly increasing, no duplicate line");
            assert_eq!((v.first().copied(), v.last().copied()), (Some(0.0), Some(len)));
            // the lines cover the area: no gap larger than a few coarsened steps
            let gap = v.windows(2).map(|w| w[1] - w[0]).fold(0.0f32, f32::max);
            assert!(gap <= 2.0 * len / MAX_GRID_LINES as f32, "gap {gap}");
        };
        // far finer than the cap, just over it (one step more than 4000 fit) and exactly at it
        for step in [1e-6, 612.0 / 4001.0, 612.0 / 4000.0] {
            let g = SnapTargets::grid(&page, step);
            spread(&g.xs, 612.0);
            spread(&g.ys, 792.0);
        }
        // just under the cap: the step is kept
        let g = SnapTargets::grid(&page, 612.0 / 3999.0);
        assert!((g.xs[1] - 612.0 / 3999.0).abs() < 1e-4, "{}", g.xs[1]);
        // an exact multiple has no duplicate far-edge line: 540 / 18 = 30 steps = 31 lines
        let p = Page::new(Size::new(612.0, 792.0)).with_margins(Insets::all(36.0));
        let g = SnapTargets::grid(&p, 18.0);
        assert_eq!(g.xs.len(), 31);
        assert!(g.xs.windows(2).all(|w| w[1] > w[0]));
        // and a remainder adds exactly one: 21 steps of 25 = 22 lines, then the far edge
        assert_eq!(SnapTargets::grid(&p, 25.0).xs.len(), 23);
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
        // margins wider than the page leave no area: a single finite line, never a panic
        let squeezed = Page::new(Size::new(100.0, 100.0)).with_margins(Insets::all(60.0));
        for step in [1.0, 18.0, 1e-6] {
            let g = SnapTargets::grid(&squeezed, step);
            assert!(!g.xs.is_empty() && g.xs.len() <= 2 && g.ys.len() <= 2, "{step}: {g:?}");
            assert!(g.xs.iter().chain(&g.ys).all(|v| v.is_finite()), "{step}: {g:?}");
        }
    }

    /// Of two lines, or two edges, equally near, the first stays: the lines in their order, the edges as
    /// left (top), centre, right (bottom).
    #[test]
    fn the_nearest_line_wins_and_a_tie_goes_to_the_first() {
        let x = |xs: Vec<f32>| snap_move(Rect::new(100.0, 0.0, 20.0, 1.0), &SnapTargets { xs, ys: Vec::new() }, 5.0).0.x;
        assert_eq!(x(vec![97.0, 103.0]), 97.0);
        assert_eq!(x(vec![103.0, 97.0]), 103.0);
        assert_eq!(x(vec![96.0, 102.0]), 102.0, "the nearer of the two");
        // left edge 2 past 98, right edge 2 short of 122: the left edge's
        assert_eq!(x(vec![122.0, 98.0]), 98.0);
        // centre (110) and right edge (120) equally near: the centre's
        assert_eq!(x(vec![122.0, 108.0]), 98.0);
    }

    #[test]
    fn a_tolerance_that_is_not_a_number_snaps_nothing() {
        let t = SnapTargets { xs: vec![500.0], ys: vec![600.0] };
        let r = Rect::new(10.0, 20.0, 5.0, 5.0);
        for tol in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            assert_eq!(snap_move(r, &t, tol), (r, [None, None]), "{tol}");
            assert_eq!(snap_resize(r, &t, tol), r, "{tol}");
        }
    }

    #[test]
    fn page_targets_are_trim_margins_centres_guides_and_the_other_cells() {
        let page = Page::new(Size::new(600.0, 800.0)).with_margins(Insets { top: 10.0, right: 20.0, bottom: 30.0, left: 40.0 });
        let layout = PageLayout {
            cells: vec![Cell::photo(Rect::new(100.0, 110.0, 10.0, 12.0)), Cell::photo(Rect::new(200.0, 210.0, 20.0, 22.0))],
            guides: vec![Guide::Vertical(77.0), Guide::Horizontal(88.0)],
        };
        let t = SnapTargets::for_page(&page, &layout, None);
        // trim (edges and centre), margins, both cells, then the guide
        assert_eq!(t.xs, [0.0, 300.0, 600.0, 40.0, 310.0, 580.0, 100.0, 105.0, 110.0, 200.0, 210.0, 220.0, 77.0]);
        assert_eq!(t.ys, [0.0, 400.0, 800.0, 10.0, 390.0, 770.0, 110.0, 116.0, 122.0, 210.0, 221.0, 232.0, 88.0]);
        let moving = SnapTargets::for_page(&page, &layout, Some(0));
        assert!(!moving.xs.contains(&105.0) && moving.xs.contains(&210.0), "not the cell being moved");
        assert_eq!(SnapTargets::for_page(&page, &layout, Some(2)), t, "no such cell: every cell");
        let damaged = PageLayout {
            cells: vec![Cell::photo(Rect::new(f32::NAN, f32::INFINITY, 1.0, 1.0))],
            guides: vec![Guide::Vertical(f32::NAN), Guide::Horizontal(f32::INFINITY)],
        };
        let t = SnapTargets::for_page(&page, &damaged, None);
        assert!(t.xs.iter().chain(&t.ys).all(|v| v.is_finite()), "{t:?}");
    }

    #[test]
    fn a_grid_on_a_page_that_is_all_margin_is_the_one_line_each_way() {
        let page = Page::new(Size::new(100.0, 100.0)).with_margins(Insets::all(50.0));
        let t = SnapTargets::grid(&page, 10.0);
        assert_eq!((t.xs, t.ys), (vec![50.0], vec![50.0]));
    }
}
