//! The order in which the loupe's filmstrip gets its thumbnails: the photos it shows first.
//!
//! The loupe asks for the thumbnail of the photo it opens above everything else
//! ([`LOUPE_THUMB_PRIORITY`]), and of the photos ahead at [`AHEAD_THUMB_PRIORITY`]; the strip asks for its cells at
//! [`SYNC_THUMB_PRIORITY`]. After a fast run through the photos the renders of every photo passed, and of about 30
//! photos past the strip's end, all went before the cells in view, which showed dots until then.
//!
//! At the end of each frame that draws the loupe, [`settle`] puts the thumbnail renders still waiting in order: the
//! selected photo, the cells in view ahead of it, the cells in view behind it, then the photos made ahead. A photo the
//! user has stepped past and that is out of view leaves the queue (its cell asks for it again when it is back),
//! except one of the selection or one Auto Sync asked for: those go back to their own place. A render that has started
//! is never stopped.

use std::collections::HashSet;

use lcc_catalog::PhotoId;

use crate::LccApp;
use crate::panels::detail::{AHEAD_THUMB_PRIORITY, LOUPE_THUMB_PRIORITY};
use crate::panels::grid::{BACKGROUND_THUMB_PRIORITY, SYNC_THUMB_PRIORITY};

/// What the strip and the loupe say about the photos around the one on screen.
#[derive(Default)]
pub struct FilmQueue {
    /// The frame ([`crate::render::Renderer::frame`]) the strip was drawn in last, and what it drew then: the place of
    /// each cell in view, the cells drawn just outside the view, and the active photo's place.
    drawn: Option<u64>,
    cells: Vec<(usize, PhotoId)>,
    near: HashSet<PhotoId>,
    at: Option<usize>,
    /// The frame the loupe was drawn in last.
    loupe: Option<u64>,
    /// The last frame's queue was put in the loupe's order.
    ordered: bool,
    /// The photos the loupe's look-ahead asked for last.
    ahead: HashSet<PhotoId>,
}

impl FilmQueue {
    /// The strip starts to draw its cells in `frame`.
    pub fn strip(&mut self, frame: u64) {
        self.drawn = Some(frame);
        self.cells.clear();
        self.near.clear();
        self.at = None;
    }

    /// The active photo is the strip's `i`-th.
    pub fn active(&mut self, i: usize) {
        self.at = Some(i);
    }

    /// The strip's `i`-th cell is drawn: in view, or just outside it.
    pub fn cell(&mut self, i: usize, id: PhotoId, in_view: bool) {
        if in_view {
            self.cells.push((i, id));
        } else {
            self.near.insert(id);
        }
    }

    /// The loupe is drawn in `frame`.
    pub fn loupe(&mut self, frame: u64) {
        self.loupe = Some(frame);
    }

    /// The photos the loupe makes ahead now.
    pub fn look_ahead(&mut self, ids: &[PhotoId]) {
        self.ahead = ids.iter().copied().collect();
    }
}

/// The cells in view (their places in the strip) in the order they are rendered: the active photo at `at`, the ones
/// ahead in the direction of travel, then the ones behind, the nearest first.
fn in_order(cells: &[(usize, PhotoId)], at: Option<usize>, backward: bool) -> Vec<PhotoId> {
    let at = at.or_else(|| if backward { cells.last() } else { cells.first() }.map(|c| c.0)).unwrap_or(0);
    let mut cells = cells.to_vec();
    cells.sort_by_key(|&(i, _)| (if backward { i > at } else { i < at }, i.abs_diff(at)));
    cells.into_iter().map(|(_, id)| id).collect()
}

/// Put the waiting thumbnail renders in the strip's order (see the module's text), once a frame, after the views asked
/// for theirs.
pub fn settle(app: &mut LccApp, ctx: &egui::Context) {
    let frame = app.renderer.frame();
    let q = &app.film_queue;
    let loupe = q.loupe == Some(frame);
    // (the first frame after the loupe puts what it moved up back; no other view's queue is touched)
    if !loupe && !q.ordered {
        return;
    }
    let strip = q.drawn == Some(frame);
    let shown = if loupe && strip { in_order(&q.cells, q.at, app.prep_backward) } else { Vec::new() };
    let top = u32::try_from(shown.len()).unwrap_or(u32::MAX);
    let rank: std::collections::HashMap<PhotoId, u32> = shown.into_iter().zip((1..=top).rev()).collect();
    let near = |id: PhotoId| strip && (q.near.contains(&id) || (!loupe && q.cells.iter().any(|c| c.1 == id)));
    app.renderer.sync_asked_settle();
    let sync = std::mem::take(&mut app.renderer.sync_asked);
    let selection = &app.session.selection;
    let active = selection.active;
    let dropped = app.renderer.reorder_thumbs(|id, p, r| {
        let keep = Some((p, r));
        // (the photo in the loupe with no picture at all: before everything else; and a job of no concern here)
        if p == LOUPE_THUMB_PRIORITY && loupe && active == Some(id) {
            return keep;
        }
        if let Some(&r) = rank.get(&id)
            && p > BACKGROUND_THUMB_PRIORITY
            && (p <= AHEAD_THUMB_PRIORITY || p == LOUPE_THUMB_PRIORITY)
        {
            return Some((AHEAD_THUMB_PRIORITY, r));
        }
        let asked_by_strip = p == SYNC_THUMB_PRIORITY && loupe;
        let moved_up = p == LOUPE_THUMB_PRIORITY || (p == AHEAD_THUMB_PRIORITY && r > 0);
        if !asked_by_strip && !moved_up {
            return keep;
        }
        if sync.contains(&id) {
            Some((SYNC_THUMB_PRIORITY, 0))
        } else if loupe && moved_up && q.ahead.contains(&id) {
            Some((AHEAD_THUMB_PRIORITY, 0))
        } else if near(id) || selection.contains(id) || active == Some(id) {
            Some((SYNC_THUMB_PRIORITY, 0))
        } else {
            None
        }
    });
    app.renderer.sync_asked = sync;
    app.film_queue.ordered = loupe;
    // (another view's cell may have counted on a render that is gone now: it asks again)
    if !loupe && dropped {
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_ahead_come_before_the_ones_behind_nearest_first() {
        let cells: Vec<_> = (3..8).map(|i| (i, PhotoId(i as u64))).collect();
        let ids = |v: Vec<PhotoId>| v.into_iter().map(|p| p.0).collect::<Vec<_>>();
        assert_eq!(ids(in_order(&cells, Some(5), false)), [5, 6, 7, 4, 3]);
        assert_eq!(ids(in_order(&cells, Some(5), true)), [5, 4, 3, 6, 7]);
        // the strip scrolled away from the active photo
        assert_eq!(ids(in_order(&cells, Some(0), false)), [3, 4, 5, 6, 7]);
        assert_eq!(ids(in_order(&cells, Some(20), false)), [7, 6, 5, 4, 3]);
        assert_eq!(ids(in_order(&cells, None, false)), [3, 4, 5, 6, 7]);
        assert!(in_order(&[], Some(1), false).is_empty());
    }
}
