//! Thumbnail size changes in the Photo Grid and Square Grid: Ctrl + wheel and the slider go through fixed steps,
//! a held photo stays where it is (the one under the pointer for the wheel; the active or middle one for the
//! slider and the keys), and the photos glide to their new places.
//!
//! The held photo keeps its height on screen everywhere. It also keeps its place sideways, by where the rows
//! break ([`super::grid::layout_held`]), except in a Square Grid with group headings: there that would leave
//! blank cells before a group's first photo.

use std::collections::HashMap;
use std::sync::Arc;

use egui::{Rect, pos2, vec2};
use lcc_catalog::PhotoId;

use super::grid::{GridAnchor, GridLayout, pinch_offset, pinch_pick, rows_between, thumb_max, thumb_min};
use crate::LccApp;
use crate::state::ViewMode;

/// How long the photos take to their new places, in seconds.
const GLIDE: f64 = 0.15;
/// The Photo Grid's step: each size this much larger than the one before.
const STEP: f32 = 1.2;
/// The pointer may shake this much (points) during one turn of the wheel.
const STILL: f32 = 6.0;
/// After a pause this long (seconds) the wheel looks again for the photo under the pointer.
const PAUSE: f64 = 0.5;
/// A thumbnail that needs its original read waits until the size has been left alone this long (milliseconds), so
/// the sizes a zoom only passes through read no raws.
const REST_MS: f64 = 300.0;

/// What changed the size.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum By {
    Wheel,
    Slider,
    Keys,
}

/// The sizes the wheel and the slider go through, ascending. Photo Grid: [`STEP`] apart from the smallest,
/// ending on the largest. Square Grid: one size per column count.
pub(crate) struct Steps(Vec<f32>);

impl Steps {
    /// `None` outside the two library grids, and before the grid has drawn.
    pub(crate) fn of(app: &LccApp) -> Option<Steps> {
        let (min, max) = (thumb_min(app), thumb_max(app).max(thumb_min(app)));
        let mut sizes = Vec::new();
        match app.ui.view {
            ViewMode::PhotoGrid => {
                let mut s = min;
                // (no step just under the largest: it would hardly differ)
                while s < max * 0.97 && sizes.len() < 64 {
                    sizes.push(s);
                    s *= STEP;
                }
                sizes.push(max);
            }
            ViewMode::SquareGrid => {
                let (w, gap) = columns(app)?;
                let most = (w / (min + gap)).floor().max(1.0) as u32;
                let least = (w / (max + gap)).floor().max(1.0) as u32;
                sizes.extend((least..=most).rev().map(|c| (w / c as f32 - gap - 0.25).clamp(min, max)));
            }
            _ => return None,
        }
        (sizes.len() > 1).then_some(Steps(sizes))
    }

    /// Where `size` sits on a slider over the steps (0 to 1): at the nearest of them.
    pub(crate) fn share(&self, size: f32) -> f32 {
        let nearest = self.0.iter().enumerate().min_by(|a, b| (a.1 - size).abs().total_cmp(&(b.1 - size).abs()));
        nearest.map_or(0, |(i, _)| i) as f32 / (self.0.len() - 1) as f32
    }

    /// The step a slider position stands for.
    pub(crate) fn at(&self, share: f32) -> f32 {
        let i = (share.clamp(0.0, 1.0) * (self.0.len() - 1) as f32).round() as usize;
        self.0.get(i).copied().unwrap_or(crate::state::THUMB_SIZE_MIN)
    }
}

/// Square Grid: the width the cells and their gaps share, and the gap.
fn columns(app: &LccApp) -> Option<(f32, f32)> {
    let step = app.caches.grid.step.as_ref()?;
    let gap = if step.footer > 0.0 { 4.0 } else { 1.0 };
    Some((step.avail_w + gap, gap))
}

/// The size one notch from the current one; `None` at a limit.
fn next_size(app: &LccApp, up: bool) -> Option<f32> {
    let Steps(sizes) = Steps::of(app)?;
    let current = app.ui.thumb_size.min(thumb_max(app));
    let further: Box<dyn Fn(f32) -> bool> = match app.ui.view {
        // by column count, so that every notch changes it
        ViewMode::SquareGrid => {
            let (w, gap) = columns(app)?;
            let cols = move |s: f32| (w / (s + gap)).floor().max(1.0);
            let here = cols(current);
            Box::new(move |s| if up { cols(s) < here } else { cols(s) > here })
        }
        _ => Box::new(move |s| if up { s > current + 0.01 } else { s < current - 0.01 }),
    };
    if up { sizes.into_iter().find(|s| further(*s)) } else { sizes.into_iter().rev().find(|s| further(*s)) }
}

/// Whole notches of Ctrl (Cmd) + wheel over `area` this frame, positive = larger. Read from the events: egui's
/// own zoom value spreads one notch over several frames.
fn notches(app: &mut LccApp, ui: &egui::Ui, area: Rect) -> i32 {
    if !ui.rect_contains_pointer(area) {
        app.grid_zoom.wheel = 0.0;
        return 0;
    }
    let turned: f32 = ui.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                egui::Event::MouseWheel { unit, delta, modifiers, .. } if modifiers.command && !modifiers.shift && !modifiers.alt => {
                    Some(match unit {
                        egui::MouseWheelUnit::Point => delta.y / crate::theme::WHEEL_LINE_POINTS,
                        _ => delta.y,
                    })
                }
                _ => None,
            })
            .filter(|d| d.is_finite())
            .sum()
    });
    let rest = &mut app.grid_zoom.wheel;
    if turned * *rest < 0.0 {
        *rest = 0.0;
    }
    *rest += turned;
    let whole = rest.trunc();
    *rest -= whole;
    (whole as i32).clamp(-40, 40)
}

/// What the rows depend on apart from the thumbnail size. A held arrangement ends when any of it changes.
#[derive(Clone, Default)]
struct View {
    avail_w: u32,
    square: bool,
    compact: bool,
    source: lcc_engine::LibrarySource,
    filter: lcc_catalog::Filter,
    sort: lcc_catalog::Sort,
}

impl View {
    fn is(&self, app: &LccApp, avail_w: f32) -> bool {
        self.avail_w == avail_w.to_bits()
            && self.square == (app.ui.view == ViewMode::SquareGrid)
            && self.compact == app.compact()
            && self.source == app.session.source
            && self.filter == app.session.filter
            && self.sort == app.session.sort
    }

    fn now(app: &LccApp, avail_w: f32) -> View {
        View {
            avail_w: avail_w.to_bits(),
            square: app.ui.view == ViewMode::SquareGrid,
            compact: app.compact(),
            source: app.session.source,
            filter: app.session.filter.clone(),
            sort: app.session.sort,
        }
    }
}

/// Where the held photo goes sideways: the point `fx` across it lands as near to `px` (layout x) as the rows
/// allow.
#[derive(Clone, Copy)]
struct Anchor {
    photo: PhotoId,
    px: f32,
    fx: f32,
}

/// The photo a size change holds: the point `fx`, `fy` across it, at layout x `px` and `view_dy` below the view's
/// top.
#[derive(Clone, Copy)]
struct Hold {
    photo: PhotoId,
    fx: f32,
    fy: f32,
    px: f32,
    view_dy: f32,
}

/// One continuous turn of the wheel, drag of the slider, or run of key presses.
struct Turn {
    by: By,
    hold: Hold,
    active: Option<PhotoId>,
    last: f64,
    pointer: egui::Pos2,
    /// The scroll offset the last step asked for: anything else means the user scrolled.
    top: f32,
    /// The arrangement each size had, so that going back to it gives the same one.
    sizes: HashMap<u32, Option<Anchor>>,
}

/// The grid as drawn last.
#[derive(Default)]
struct Drawn {
    frame: u64,
    size: f32,
    view: View,
    runs: usize,
}

struct Glide {
    start: f64,
    /// Where each photo (by index) started, relative to the view's top.
    from: HashMap<usize, Rect>,
    /// Where each group heading (by group) started, relative to the view's top.
    heads: HashMap<usize, f32>,
    layout: usize,
    /// How far along (0 to 1, eased).
    at: f32,
    /// A button is down on the grid: the photos wait where they are seen.
    frozen: bool,
}

/// The size change of this frame, between laying out the old size and the new one.
pub(crate) struct Change {
    old: Arc<GridLayout>,
    old_runs: usize,
    old_top: f32,
    hold: Hold,
    keep_top: bool,
}

#[derive(Default)]
pub struct GridZoom {
    /// The part of a wheel notch not used yet.
    wheel: f32,
    /// The slider or a key has just changed the size.
    asked: Option<By>,
    turn: Option<Turn>,
    /// The arrangement this frame's step wants (`Some(None)`: the usual one).
    pending: Option<Option<Anchor>>,
    /// The held arrangement on screen, for this view and size.
    kept: Option<(View, u32, Anchor)>,
    drawn: Drawn,
    glide: Option<Glide>,
    /// When the size last changed ([`crate::now_ms`]).
    resized: Option<f64>,
    /// The thumbnails (photo, size) waiting for the zoom to rest, so they are not asked about every frame.
    pub(crate) deferred: std::collections::HashSet<(PhotoId, usize)>,
}

fn lerp_rect(a: Rect, b: Rect, t: f32) -> Rect {
    Rect::from_min_max(a.min + (b.min - a.min) * t, a.max + (b.max - a.max) * t)
}

impl GridZoom {
    /// The size changed less than [`REST_MS`] ago.
    pub(crate) fn zooming(&self) -> bool {
        self.resized.is_some_and(|at| crate::now_ms() - at < REST_MS)
    }

    /// As if the zoom had been left alone long enough.
    #[cfg(test)]
    pub(crate) fn rest_now(&mut self) {
        self.resized = None;
    }

    /// The size has just changed.
    pub(crate) fn resize_now(&mut self) {
        self.resized = Some(crate::now_ms());
        self.deferred.clear();
    }

    /// The slider or a key changed the size: hold a photo and glide.
    pub(crate) fn follow(&mut self, by: By) {
        self.asked = Some(by);
    }

    /// Where photo `index`, whose place is `cell`, is drawn now (layout coordinates; `top`: the view's top).
    pub(crate) fn place(&self, index: usize, cell: Rect, top: f32) -> Rect {
        match self.glide.as_ref().and_then(|g| Some((g.from.get(&index)?, g.at))) {
            Some((from, at)) => lerp_rect(from.translate(vec2(0.0, top)), cell, at),
            None => cell,
        }
    }

    /// The same for a group heading.
    pub(crate) fn heading(&self, group: usize, header: Rect, top: f32) -> Rect {
        match self.glide.as_ref().and_then(|g| Some((g.heads.get(&group)?, g.at))) {
            Some((y, at)) => header.translate(vec2(0.0, (y + top - header.top()) * (1.0 - at))),
            None => header,
        }
    }

    /// The photos still on their way, in order.
    pub(crate) fn gliding(&self) -> Vec<usize> {
        let mut v: Vec<usize> = self.glide.as_ref().map(|g| g.from.keys().copied().collect()).unwrap_or_default();
        v.sort_unstable();
        v
    }
}

/// The photo to hold: under the pointer for the wheel; the active one if on screen, else the middle one, for the
/// slider and the keys (the grid's usual rule, [`GridAnchor`]).
fn pick(app: &LccApp, ui: &egui::Ui, area: Rect, ids: &[PhotoId], lay: &GridLayout, top: f32, by: By) -> Option<Hold> {
    let pointer = ui.input(|i| i.pointer.hover_pos()).map(|p| pos2(p.x - area.left(), p.y - area.top() + top));
    let i = match by {
        By::Wheel => pinch_pick(&lay.cells, pointer?)?,
        By::Slider | By::Keys => {
            let view = Rect::from_min_size(pos2(0.0, top), area.size());
            GridAnchor::follow(None, (0, 0, 0), ids, lay, view, app.session.selection.active)?.idx
        }
    };
    let cell = *lay.cells.get(i)?;
    let (fx, fy) = match pointer {
        Some(p) if by == By::Wheel => {
            (((p.x - cell.left()) / cell.width().max(1.0)).clamp(0.0, 1.0), ((p.y - cell.top()) / cell.height().max(1.0)).clamp(0.0, 1.0))
        }
        _ => (0.5, 0.5),
    };
    let px = cell.left() + fx * cell.width();
    let view_dy = cell.top() + fy * cell.height() - top;
    Some(Hold { photo: *ids.get(i)?, fx, fy, px, view_dy })
}

/// Before the grid is laid out in `area`: Ctrl + wheel changes the size, and a change by the wheel, the slider or
/// a key notes what to hold.
pub(crate) fn before_layout(app: &mut LccApp, ui: &egui::Ui, area: Rect, ids: &[PhotoId], avail_w: f32) -> Option<Change> {
    let n = notches(app, ui, area);
    let mut wheeled = false;
    for _ in 0..n.abs() {
        let Some(size) = next_size(app, n > 0) else { break };
        app.ui.thumb_size = size;
        wheeled = true;
    }
    let seen = app.grid_zoom.drawn.size;
    if app.session.stored_thumbs() && seen > 0.0 && seen != app.ui.thumb_size {
        app.grid_zoom.resize_now();
        // (the renders still waiting are for the size before: their cells ask again)
        let off_screen = crate::panels::grid::SYNC_THUMB_PRIORITY;
        // (but Auto Sync's, which are asked for once)
        app.renderer.sync_asked_settle();
        let sync = std::mem::take(&mut app.renderer.sync_asked);
        app.renderer.reorder_thumbs(|id, priority, rank| (priority == off_screen || sync.contains(&id)).then_some((priority, rank)));
        app.renderer.sync_asked = sync;
    }
    if let Some(at) = app.grid_zoom.resized.filter(|_| app.grid_zoom.zooming()) {
        // (a frame when the zoom has come to rest, for what waits for it)
        let left = (at + REST_MS - crate::now_ms()).clamp(0.0, REST_MS);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(left as u64 + 1));
    }
    let asked = app.grid_zoom.asked.take();
    if !ui.input(|i| i.pointer.any_down()) && app.grid_zoom.turn.as_ref().is_some_and(|t| t.by == By::Slider) {
        app.grid_zoom.turn = None;
    }
    let by = if wheeled { By::Wheel } else { asked? };
    // only from a grid on screen a frame ago, with everything but the size as it was
    let drawn = &app.grid_zoom.drawn;
    if drawn.frame + 1 < ui.ctx().cumulative_frame_nr() || !drawn.view.is(app, avail_w) || (!wheeled && drawn.size == app.ui.thumb_size) {
        return None;
    }
    let (old_size, old_runs) = (drawn.size, drawn.runs);
    let old = app.caches.grid.layout.as_ref()?.1.clone();
    let old_top = app.grid_scroll?;
    let now = ui.input(|i| i.time);
    let pointer = ui.input(|i| i.pointer.hover_pos()).unwrap_or_default();
    let active = app.session.selection.active;

    // the same turn goes on unless the view was scrolled, the mouse moved (wheel) or another photo became active
    // (keys); after a pause the wheel looks again, and goes on if the same photo is under the pointer
    let turn = app.grid_zoom.turn.as_ref().filter(|t| {
        t.by == by
            && (t.top - old_top).abs() <= 2.0
            && ids.contains(&t.hold.photo)
            && match by {
                By::Wheel => t.pointer.distance(pointer) <= STILL,
                By::Keys => t.active == active,
                By::Slider => true,
            }
    });
    let paused = by == By::Wheel && turn.is_some_and(|t| now - t.last > PAUSE);
    let picked = if turn.is_some() && !paused { None } else { pick(app, ui, area, ids, &old, old_top, by) };
    let goes_on = turn.is_some_and(|t| picked.is_none_or(|h| h.photo == t.hold.photo));
    if !goes_on {
        let was = app.grid_zoom.kept.as_ref().map(|k| k.2);
        let sizes = HashMap::from([(old_size.to_bits(), was)]);
        app.grid_zoom.turn = Some(Turn { by, hold: picked?, active, last: now, pointer, top: old_top, sizes });
    }
    let size = app.ui.thumb_size.to_bits();
    let turn = app.grid_zoom.turn.as_mut()?;
    turn.last = now;
    let hold = turn.hold;
    app.grid_zoom.pending = Some(*turn.sizes.entry(size).or_insert(Some(Anchor { photo: hold.photo, px: hold.px, fx: hold.fx })));
    // the slider and the keys keep a view at the very top there, unless the active photo is what they hold
    let keep_top = by != By::Wheel && old_top <= 0.5 && active != Some(hold.photo);
    Some(Change { old, old_runs, old_top, hold, keep_top })
}

/// What the layout at `size` holds sideways: (photo index, layout x, fraction across it). `headed`: group headings
/// are shown.
pub(crate) fn anchor(app: &mut LccApp, ids: &[PhotoId], avail_w: f32, size: f32, headed: bool) -> Option<(usize, f32, f32)> {
    let pending = app.grid_zoom.pending.take();
    let held = match pending {
        Some(a) => a,
        None => app.grid_zoom.kept.as_ref().filter(|(v, s, _)| *s == size.to_bits() && v.is(app, avail_w)).map(|k| k.2),
    };
    let held = held.filter(|_| !(headed && app.ui.view == ViewMode::SquareGrid));
    let found = held.and_then(|a| Some((ids.iter().position(|p| *p == a.photo)?, a.px, a.fx)));
    app.grid_zoom.kept = match held {
        Some(a) if found.is_some() => Some((View::now(app, avail_w), size.to_bits(), a)),
        _ => None,
    };
    found
}

/// What the grid laid out this frame, for [`after_layout`].
pub(crate) struct Laid<'a> {
    pub(crate) lay: &'a Arc<GridLayout>,
    pub(crate) ids: &'a [PhotoId],
    /// Identifies the group runs: headings glide only while these stay.
    pub(crate) runs: usize,
    pub(crate) avail_w: f32,
    /// The grid's area on screen, and the height of its content.
    pub(crate) area: Rect,
    pub(crate) total_h: f32,
}

/// After the new layout: the scroll offset that keeps the held photo where it was, and the glide's next frame.
pub(crate) fn after_layout(app: &mut LccApp, ui: &egui::Ui, change: Option<Change>, laid: Laid<'_>) -> Option<f32> {
    let Laid { lay, ids, runs, avail_w, area, total_h } = laid;
    let view = if app.grid_zoom.drawn.view.is(app, avail_w) {
        std::mem::take(&mut app.grid_zoom.drawn.view)
    } else {
        // (another grid, grouping or width: what a turn held and remembered means nothing there)
        app.grid_zoom.turn = None;
        View::now(app, avail_w)
    };
    app.grid_zoom.drawn = Drawn { frame: ui.ctx().cumulative_frame_nr(), size: app.ui.thumb_size, view, runs };
    let held_to = change.and_then(|c| {
        let cell = *lay.cells.get(ids.iter().position(|p| *p == c.hold.photo)?)?;
        let top = if c.keep_top { 0.0 } else { pinch_offset(cell, c.hold.fy, c.hold.view_dy).min((total_h - area.height()).max(0.0)) };
        if let Some(turn) = app.grid_zoom.turn.as_mut() {
            turn.top = top;
        }
        start_glide(app, ui, &c, lay, runs, top, area.height());
        Some(top)
    });
    tick(app, ui, area, lay);
    held_to
}

/// Photos on screen before or after the change start from where they are seen now.
fn start_glide(app: &mut LccApp, ui: &egui::Ui, c: &Change, lay: &Arc<GridLayout>, runs: usize, top: f32, view_h: f32) {
    let previous = app.grid_zoom.glide.take();
    if crate::motion::reduced(ui.ctx()) {
        return;
    }
    let on_screen = |l: &GridLayout, at: f32| rows_between(&l.rows, at, at + view_h).iter().flat_map(|r| r.start..r.end).collect::<Vec<_>>();
    let mut from = HashMap::new();
    for i in on_screen(&c.old, c.old_top).into_iter().chain(on_screen(lay, top)) {
        let Some(old) = c.old.cells.get(i) else { continue };
        let mut start = old.translate(vec2(0.0, -c.old_top));
        if let Some(g) = &previous
            && let Some(f) = g.from.get(&i)
        {
            start = lerp_rect(*f, start, g.at);
        }
        from.insert(i, start);
    }
    let mut heads = HashMap::new();
    if runs == c.old_runs {
        for (g, h) in c.old.headers.iter().enumerate() {
            if h.bottom() < c.old_top - view_h || h.top() > c.old_top + 2.0 * view_h {
                continue;
            }
            let mut y = h.top() - c.old_top;
            if let Some(p) = &previous
                && let Some(f) = p.heads.get(&g)
            {
                y = f + (y - f) * p.at;
            }
            heads.insert(g, y);
        }
    }
    let start = ui.input(|i| i.time);
    app.grid_zoom.glide = Some(Glide { start, from, heads, layout: Arc::as_ptr(lay) as usize, at: 0.0, frozen: false });
}

/// Advance the glide. A press on the grid holds the photos where they are seen, so the click lands on that photo;
/// once it is over they are at their places.
fn tick(app: &mut LccApp, ui: &egui::Ui, area: Rect, lay: &Arc<GridLayout>) {
    let Some(g) = app.grid_zoom.glide.as_mut() else { return };
    let (now, pressed, released) = ui.input(|i| {
        let inside = |p: Option<egui::Pos2>| p.is_some_and(|p| area.contains(p));
        (i.time, i.pointer.any_down() && inside(i.pointer.press_origin()), i.pointer.any_released() && inside(i.pointer.latest_pos()))
    });
    let done = if g.layout != Arc::as_ptr(lay) as usize {
        true
    } else if pressed || released {
        g.frozen = true;
        false
    } else {
        // (a frame ahead, so the first frame already moves)
        let x = ((now - g.start + 1.0 / 60.0) / GLIDE).clamp(0.0, 1.0) as f32;
        g.at = 1.0 - (1.0 - x).powi(3);
        g.frozen || x >= 1.0
    };
    if done {
        app.grid_zoom.glide = None;
    } else {
        ui.ctx().request_repaint();
    }
}
