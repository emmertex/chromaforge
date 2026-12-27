//! The loupe's filmstrip renders the photos it shows first ([`crate::film_queue`]). The raws here decode only once
//! the test opens their gate, so what waits in the queue stays there to be looked at.

use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use lcc_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::headless::Headless;
use crate::panels::detail::AHEAD_THUMB_PRIORITY;
use crate::panels::grid::SYNC_THUMB_PRIORITY;
use crate::render::Slot;
use crate::{LccApp, Services};

/// Only a hang reaches it: every wait below ends as soon as what it waits for is there.
const T: Duration = Duration::from_secs(180);

/// Raw decodes wait here until it opens; it opens when the test ends, however it ends.
struct Gate(Arc<(Mutex<bool>, Condvar)>);

impl Gate {
    fn open(&self) {
        *self.0.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.0.1.notify_all();
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        self.open();
    }
}

/// `n` imported raws without a thumbnail, photo `at` open in the loupe, every decode held at the gate.
/// (The gate first: it is dropped before the app, whose workers wait at it.)
fn loupe(n: u64, at: u64) -> (Gate, Headless) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let folder = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let gate = Gate(Arc::new((Mutex::new(false), Condvar::new())));
    let mut s = lcc_engine::Session::new();
    let held = gate.0.clone();
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        let mut open = held.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*open {
            open = held.1.wait(open).unwrap_or_else(|e| e.into_inner());
        }
        drop(open);
        Ok((lcc_raster::Rgb32f::new(24, 16), Default::default()))
    }));
    for id in 1..=n {
        let path = format!("film-queue{folder}/r{id:03}.cr3");
        let mut p = Photo::new(PhotoId(id), Source::File { path }, &format!("r{id:03}.cr3"), "CR3", 8192, 5464, "2026-10-24");
        p.kind = lcc_catalog::MediaKind::Raw;
        p.develop = Arc::new(p.camera_defaults());
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).expect("add a photo");
    }
    let mut app = LccApp::new(s, Services { png: None, ..Default::default() });
    app.renderer = crate::render::Renderer::with_worker_threads(2);
    let mut h = Headless::new(app, [1600.0, 900.0], 1.0);
    select(&mut h, &[at], at);
    let r = h.request("ui.set", json!({"view": "detail", "filmstrip": true}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    (gate, h)
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

/// Half a second of frames: the strip glides to a new active photo.
fn frames(h: &mut Headless) {
    for _ in 0..30 {
        h.step();
    }
}

fn select(h: &mut Headless, ids: &[u64], active: u64) {
    exec(h, "library.select", json!({"ids": ids, "active": active}));
    frames(h);
}

fn step_ahead(h: &mut Headless, n: usize) {
    for _ in 0..n {
        let r = h.request("ui.key", json!({"key": "ArrowRight"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
    }
    frames(h);
}

/// The photos whose cells are (partly) in view, left to right.
fn in_view(h: &Headless) -> Vec<u64> {
    let rect = |id: &str| h.app.widgets.iter().find(|(w, _)| w == id).map(|(_, r)| *r);
    let strip = rect("filmstrip").expect("the strip is drawn");
    let mut cells: Vec<(f32, u64)> = h
        .app
        .widgets
        .iter()
        .filter_map(|(w, r)| Some((r, w.strip_prefix("film:")?.parse::<u64>().ok()?)))
        .filter(|(r, _)| r.right() > strip.left() + 1.0 && r.left() < strip.right() - 1.0)
        .map(|(r, id)| (r.left(), id))
        .collect();
    cells.sort_by(|a, b| a.0.total_cmp(&b.0));
    cells.into_iter().map(|c| c.1).collect()
}

/// The place (priority, rank) of photo `id`'s waiting thumbnail render.
fn place(h: &Headless, id: u64) -> Option<(u32, u32)> {
    h.app.renderer.waiting_thumbs().into_iter().find(|w| w.0 == PhotoId(id)).map(|w| (w.1, w.2))
}

/// The cells drawn just outside the view on each side.
const NEAR: u64 = 5;

#[test]
fn after_stepping_the_cells_in_view_wait_before_every_photo_made_ahead() {
    let (_gate, mut h) = loupe(140, 40);
    step_ahead(&mut h, 20);
    let active = h.app.session.active().map(|p| p.0).expect("a photo is open");
    assert_eq!(active, 60, "twenty steps ahead");
    let view = in_view(&h);
    let (first, last) = (view[0], view[view.len() - 1]);
    assert!(first > 41 + NEAR && last > active, "the first photos are far out of view: {view:?}");
    let waiting: Vec<(u64, (u32, u32))> = h.app.renderer.waiting_thumbs().into_iter().map(|w| (w.0.0, (w.1, w.2))).collect();
    let shown: Vec<_> = waiting.iter().filter(|w| view.contains(&w.0)).collect();
    let made_ahead: Vec<_> = waiting.iter().filter(|w| w.0 > last && w.1.0 >= AHEAD_THUMB_PRIORITY).collect();
    assert!(shown.len() + 2 >= view.len(), "the cells in view wait: {shown:?} of {view:?}");
    assert!(made_ahead.len() > 5, "photos further ahead wait too: {waiting:?}");
    for s in &shown {
        assert!(made_ahead.iter().all(|a| s.1 > a.1), "cell {s:?} goes before {made_ahead:?}");
    }
    // the open photo, then the ones ahead, then the ones behind, the nearest first
    let mut order: Vec<_> = shown.iter().filter(|w| w.0 != active).map(|w| (std::cmp::Reverse(w.1), w.0)).collect();
    order.sort_unstable();
    let order: Vec<u64> = order.into_iter().map(|o| o.1).collect();
    let wanted: Vec<u64> = (active + 1..=last).chain((first..active).rev()).filter(|id| order.contains(id)).collect();
    assert_eq!(order, wanted, "the cells ahead, then the ones behind");
    // nothing else waits: neither in view, nor just outside it, nor made ahead
    let left: Vec<_> = waiting.iter().filter(|w| w.0 + NEAR < first).collect();
    assert!(left.is_empty(), "photos stepped past and out of view still wait: {left:?}");
}

#[test]
fn a_photo_that_left_the_queue_is_asked_for_again_when_its_cell_is_back() {
    let (gate, mut h) = loupe(140, 40);
    step_ahead(&mut h, 20);
    let first = in_view(&h)[0];
    let gone = (41..first - NEAR)
        .find(|id| !h.app.renderer.is_pending(Slot::Thumb(PhotoId(*id))) && !h.app.renderer.is_pending(Slot::ThumbQuick(PhotoId(*id))))
        .expect("a photo stepped past and out of view left the queue");
    assert!(h.app.renderer.thumb(PhotoId(gone)).is_none(), "it never got its picture");
    // back in view, three cells from the open photo (so the loupe itself does not ask for it)
    select(&mut h, &[gone + 3], gone + 3);
    assert!(in_view(&h).contains(&gone));
    assert!(place(&h, gone).is_some_and(|p| p.0 == AHEAD_THUMB_PRIORITY && p.1 > 0), "asked for again: {:?}", place(&h, gone));
    gate.open();
    assert!(h.step_until(T, |h| h.app.renderer.thumb(PhotoId(gone)).is_some()), "its cell gets its picture");
}

#[test]
fn an_auto_sync_render_goes_back_to_its_place_when_its_cell_is_out_of_view() {
    let (_gate, mut h) = loupe(140, 20);
    // (the size the grid asks at, which it sets when it is drawn)
    h.app.sync_thumb_px = 256;
    let ids: Vec<u64> = (20..30).collect();
    exec(&mut h, "develop.autoSync", json!({"on": true}));
    select(&mut h, &ids, 20);
    exec(&mut h, "develop.set", json!({"values": {"light.exposure": 0.5}}));
    let synced = PhotoId(27);
    assert!(h.step_until(T, |h| h.app.renderer.sync_asked.contains(&synced)), "Auto Sync asks for the other photos' thumbnails");
    // another photo alone is selected, far away: the render waits in Auto Sync's place
    select(&mut h, &[100], 100);
    assert_eq!(place(&h, 27), Some((SYNC_THUMB_PRIORITY, 0)));
    // its cell in view moves it up
    select(&mut h, &[31], 31);
    assert!(in_view(&h).contains(&27) && !h.app.session.selection.contains(synced));
    assert!(place(&h, 27).is_some_and(|p| p.0 == AHEAD_THUMB_PRIORITY && p.1 > 0), "{:?}", place(&h, 27));
    // and out of view again
    select(&mut h, &[100], 100);
    assert_eq!(place(&h, 27), Some((SYNC_THUMB_PRIORITY, 0)), "an Auto Sync render is never dropped");
}

#[test]
fn a_selected_photo_stays_in_the_queue_when_its_cell_is_out_of_view() {
    let (_gate, mut h) = loupe(140, 40);
    let ids = [40, 43, 44, 100];
    select(&mut h, &ids, 40);
    assert!(in_view(&h).contains(&43) && in_view(&h).contains(&45), "{:?}", in_view(&h));
    assert!(place(&h, 45).is_some(), "its neighbour waits too");
    assert!(place(&h, 43).is_some_and(|p| p.0 == AHEAD_THUMB_PRIORITY && p.1 > 0), "{:?}", place(&h, 43));
    select(&mut h, &ids, 100);
    assert!(!in_view(&h).contains(&43));
    assert_eq!(place(&h, 43), Some((SYNC_THUMB_PRIORITY, 0)), "a selected photo keeps its render");
    assert_eq!(place(&h, 45), None, "one that is not selected left the queue");
}

#[test]
fn leaving_the_loupe_puts_the_strips_renders_back_behind_the_grids() {
    let (_gate, mut h) = loupe(140, 40);
    step_ahead(&mut h, 20);
    let r = h.request("ui.set", json!({"view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    frames(&mut h);
    let above: Vec<_> = h.app.renderer.waiting_thumbs().into_iter().filter(|w| w.2 > 0 || w.1 > AHEAD_THUMB_PRIORITY).collect();
    assert!(above.is_empty(), "the strip's order outlives the loupe: {above:?}");
}
