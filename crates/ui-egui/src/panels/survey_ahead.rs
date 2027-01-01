//! Originals decoded ahead of a zoom in Survey, so that zooming in only has to render.
//!
//! One at a time and behind everything else, once every photo is drawn at Fit: the active photo
//! first, then the others in display order. As many as fit the engine's caches ([`originals_room`])
//! while the computer has memory to spare; the rest are decoded when they are zoomed, as is every
//! photo where nothing can be decoded ahead. Nothing already decoded is pushed out for it.

use std::collections::HashSet;

use lcc_catalog::{MediaKind, PhotoId};
use lcc_engine::SourceLevel;
use lcc_engine::pipeline::PixelWindow;

use crate::LccApp;
use crate::panels::survey_zoom::{original_bytes, originals_room};
use crate::render::{HDR_COMPARE, Slot};

/// How long Survey must have stood still, every photo drawn, before anything is decoded ahead:
/// stepping through groups decodes nothing.
const DWELL_S: f64 = 0.5;
/// Below every picture that is asked for.
const PRIORITY: u32 = 0;

#[derive(Default)]
pub(crate) struct Ahead {
    /// The photo being decoded.
    loading: Option<PhotoId>,
    /// Since when every photo is drawn at Fit.
    still_since: Option<f64>,
    /// Photos whose original couldn't be decoded or kept: not tried again for this group.
    failed: HashSet<PhotoId>,
    /// Memory ran short: nothing more is decoded ahead for this group.
    halted: bool,
}

/// The originals Survey holds on to, the most wanted first, as far as they fit `room` bytes: the
/// zoomed photos', then those already decoded (they are never given up for one still to come), then
/// the active photo's and the others in display order.
fn wanted(
    photos: &[(PhotoId, u64)],
    active: Option<PhotoId>,
    zoomed: impl Fn(PhotoId) -> bool,
    held: impl Fn(PhotoId) -> bool,
    room: u64,
) -> Vec<PhotoId> {
    let mut order = photos.to_vec();
    order.sort_by_key(|&(id, _)| (!zoomed(id), !held(id), Some(id) != active));
    let mut left = room;
    order
        .into_iter()
        .map_while(|(id, bytes)| {
            left = left.checked_sub(bytes)?;
            Some(id)
        })
        .collect()
}

/// Whether there is memory to spare for one more original of `bytes`: the original itself, as much
/// again for decoding it, and `reserve` for other programs. An unknown `free` says nothing against it.
fn spare(free: Option<u64>, bytes: u64, reserve: u64) -> bool {
    free.is_none_or(|free| free >= reserve.saturating_add(bytes.saturating_mul(2)))
}

/// Whether a zoom into `id` would decode an original that can be decoded ahead.
fn needs_original(app: &LccApp, id: PhotoId) -> bool {
    app.session.catalog.photo(id).is_some_and(|p| p.kind != MediaKind::Video && p.width.max(p.height) as usize > SourceLevel::Preview.max_edge())
        && !app.session.full_source_capped(id)
}

/// Drop what is still being decoded (leaving Survey).
pub(crate) fn stop(app: &mut LccApp) {
    if app.survey_zoom.ahead.loading.take().is_some() || app.renderer.loading_original() {
        app.renderer.cancel_original();
    }
    app.survey_zoom.ahead = Ahead::default();
    app.session.media.set_kept_originals(Vec::new());
}

/// After a frame of Survey has asked for its pictures: hold on to the wanted originals and start
/// the next decode when it is time.
pub(crate) fn step(app: &mut LccApp, ctx: &egui::Context, photos: &[PhotoId]) {
    let gesturing = app.survey_zoom.gesturing;
    let sized: Vec<(PhotoId, u64)> = photos.iter().copied().filter(|id| needs_original(app, *id)).map(|id| (id, original_bytes(app, id))).collect();
    let active = app.session.selection.active;
    let keep = wanted(
        &sized,
        active,
        |id| app.survey_zoom.zoomed(id),
        |id| app.session.media.has_source(id, SourceLevel::Full),
        originals_room(app.session.media.budget()),
    );
    app.session.media.set_kept_originals(keep.clone());

    let pending = app.renderer.loading_original();
    if !pending
        && let Some(id) = app.survey_zoom.ahead.loading.take()
        && !app.session.media.has_source(id, SourceLevel::Full)
    {
        app.survey_zoom.ahead.failed.insert(id);
    }
    if pending && app.survey_zoom.ahead.loading.is_none_or(|id| !photos.contains(&id)) {
        app.renderer.cancel_original();
        app.survey_zoom.ahead.loading = None;
    }

    // Zoomed photos come first: while one still waits for its pixels, only the other zoomed ones
    // are decoded ahead, and only once the active one is sharp. Otherwise the Fit view comes first.
    let waiting: Vec<PhotoId> = app.survey_zoom.unready().collect();
    let drawn = (0..photos.len()).all(|i| {
        let i = u8::try_from(i).unwrap_or(u8::MAX);
        !app.renderer.is_pending(Slot::Compare(i)) && !app.renderer.is_pending(Slot::HdrView(HDR_COMPARE.saturating_add(i)))
    });
    let now = ctx.input(|i| i.time);
    let still_since = if drawn && !gesturing { Some(app.survey_zoom.ahead.still_since.unwrap_or(now)) } else { None };
    app.survey_zoom.ahead.still_since = still_since;

    if app.survey_zoom.ahead.loading.is_some() || app.survey_zoom.ahead.halted || gesturing {
        return;
    }
    if !waiting.is_empty() && active.is_some_and(|a| waiting.contains(&a)) {
        return;
    }
    let turn = app.survey_zoom.turn();
    let Some(next) = keep.iter().copied().find(|id| {
        !app.session.media.has_source(*id, SourceLevel::Full)
            && !app.survey_zoom.ahead.failed.contains(id)
            && (waiting.is_empty() || (waiting.contains(id) && turn != Some(*id)))
    }) else {
        return;
    };
    if waiting.is_empty() {
        let Some(since) = still_since else { return };
        if now - since < DWELL_S {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64((DWELL_S - (now - since)).max(0.05)));
            return;
        }
    }
    let free = app.survey_zoom.free_memory.map_or_else(lcc_engine::memory::free_memory, |read| read());
    let pressed = app.survey_zoom.under_pressure.map_or_else(lcc_engine::memory::under_pressure, |read| read());
    if pressed || !spare(free, original_bytes(app, next), lcc_engine::memory::reserve_for_others()) {
        app.survey_zoom.ahead.halted = true;
        return;
    }
    let Some((w, h)) = app.session.catalog.photo(next).map(|p| (p.width as usize, p.height as usize)) else { return };
    let job = app.session.region_job(next, w, h, PixelWindow { x: 0, y: 0, w: 1, h: 1 }, true);
    if job.is_some_and(|job| app.renderer.load_original(job, PRIORITY)) {
        app.survey_zoom.ahead.loading = Some(next);
        ctx.request_repaint();
    } else {
        app.survey_zoom.ahead.failed.insert(next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn id(n: u64) -> PhotoId {
        PhotoId(n)
    }

    #[test]
    fn zoomed_then_decoded_then_active_then_display_order() {
        let photos = [(id(1), 10), (id(2), 10), (id(3), 10), (id(4), 10), (id(5), 10)];
        let none = |_| false;
        assert_eq!(wanted(&photos, Some(id(3)), none, none, 1000), [3, 1, 2, 4, 5].map(id));
        assert_eq!(wanted(&photos, Some(id(3)), |p| p == id(5), |p| p == id(4), 1000), [5, 4, 3, 1, 2].map(id));
    }

    #[test]
    fn no_more_than_fit_and_never_one_that_pushes_a_decoded_one_out() {
        let photos = [(id(1), 10), (id(2), 10), (id(3), 10), (id(4), 10)];
        let none = |_| false;
        assert_eq!(wanted(&photos, Some(id(1)), none, none, 25), [1, 2].map(id));
        assert_eq!(wanted(&photos, Some(id(1)), none, none, 9), []);
        // the active photo moves to one not decoded: what is decoded stays, and nothing more fits
        assert_eq!(wanted(&photos, Some(id(4)), none, |p| p == id(1) || p == id(2), 20), [1, 2].map(id));
    }

    #[test]
    fn memory_is_left_for_other_programs() {
        let gb = 1 << 30;
        assert!(spare(None, gb, 4 * gb));
        assert!(spare(Some(6 * gb), gb, 4 * gb));
        assert!(!spare(Some(6 * gb - 1), gb, 4 * gb));
        assert!(!spare(Some(0), u64::MAX, u64::MAX));
    }
}
