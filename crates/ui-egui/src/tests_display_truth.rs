//! What the photographer sees is always their edit. A photo with
//! edits never shows the camera's JPEG (unedited and uncropped) in the loupe or a cell, not while a
//! slider moves, not when the user comes back to it, not after a sync; its last rendered picture
//! (any size, scaled) or a render with its settings comes first. An imported photo never shows the camera JPEG,
//! edited or not (its own small render comes first); only a browsed raw without edits uses the camera JPEG as its
//! cheap first picture.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lcc_catalog::{Op, Photo, PhotoId, Source};
use serde_json::json;

use crate::headless::Headless;
use crate::render::Slot;
use crate::{LccApp, Services};

/// How long a wait for something that must come (a render, a picture) may take before the test
/// gives up. Not a budget: every wait below ends as soon as what it waits for is there, and a
/// render takes seconds on a loaded 4-core machine running the suite in parallel. Only a hang
/// reaches it.
const T: Duration = Duration::from_secs(180);

/// A headless app with `n` raws (camera JPEG instant, raw decodes taking `decode` each).
fn raws(n: u64, decode: Duration) -> Headless {
    raws_where(n, decode, false)
}

/// [`raws`], browsed (`local`: in the Import tab, not imported) or imported.
fn raws_where(n: u64, decode: Duration, local: bool) -> Headless {
    // each fixture its own folder: the decode share is process-wide and keyed by path (issue #1068), and these
    // photos' first pictures are raw decodes, not camera JPEGs
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let folder = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut s = lcc_engine::Session::new();
    s.media.preview_loader = Some(Arc::new(|_: &str, edge: usize| {
        let w = edge.clamp(1, 96);
        let h = (w * 2 / 3).max(1);
        Some(lcc_raster::Rgba8 { width: w, height: h, data: vec![[255, 0, 255, 255]; w * h] })
    }));
    s.media.file_loader = Some(Arc::new(move |_, _, _| {
        std::thread::sleep(decode);
        Ok((lcc_raster::Rgb32f::new(24, 16), Default::default()))
    }));
    for id in 1..=n {
        let mut p = Photo::new(
            PhotoId(id),
            Source::File { path: format!("shoot{folder}/r{id}.cr3") },
            &format!("r{id}.cr3"),
            "CR3",
            8192,
            5464,
            "2026-10-24",
        );
        p.kind = lcc_catalog::MediaKind::Raw;
        // as imported: the camera's defaults, no edits
        p.develop = Arc::new(p.camera_defaults());
        if local {
            p.local = true;
            p.set_local_baseline();
        }
        s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let app = LccApp::new(s, Services { png: None, ..Default::default() });
    Headless::new(app, [1400.0, 900.0], 1.0)
}

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

/// Step frames until `done`, at most `max`; every frame's loupe picture goes to `seen`.
fn frames(h: &mut Headless, max: Duration, seen: &mut Vec<(PhotoId, &'static str)>, done: impl Fn(&Headless) -> bool) -> bool {
    let t0 = Instant::now();
    while t0.elapsed() < max {
        h.step();
        seen.extend(h.app.loupe_shown);
        if done(h) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(8));
    }
    false
}

fn rendered(h: &Headless, id: PhotoId) -> bool {
    h.app.loupe_shown == Some((id, "render")) && !h.app.renderer.is_pending(Slot::Main)
}

/// Open photo `id` in the loupe, edited (exposure and a crop), and wait for its render.
fn edited_on_screen(h: &mut Headless, id: u64) {
    exec(h, "library.select", json!({"ids": [id]}));
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    exec(h, "develop.set", json!({"values": {"light.exposure": 1.0}}));
    let p = h.app.session.catalog.photo(PhotoId(id)).unwrap();
    let mut d = (*p.develop).clone();
    d.crop.geometry.rect = lcc_geom::Rect { x0: 0.2, y0: 0.2, x1: 0.8, y1: 0.8 };
    h.app.session.set_develop(PhotoId(id), d, "Crop").unwrap();
    let mut seen = Vec::new();
    assert!(frames(h, T, &mut seen, |h| rendered(h, PhotoId(id))), "the edit is rendered: {:?}", h.app.loupe_shown);
}

/// Moving a slider on an edited, cropped photo kept flipping the loupe to the camera JPEG.
#[test]
fn a_slider_drag_on_an_edited_photo_never_shows_the_camera_jpeg() {
    let mut h = raws(6, Duration::from_millis(300));
    edited_on_screen(&mut h, 3);
    let id = PhotoId(3);
    let mut seen = Vec::new();
    h.app.run("develop.beginInteraction", json!({"label": "Exposure"})).unwrap();
    for i in 0..12 {
        exec(&mut h, "develop.set", json!({"values": {"light.exposure": 1.0 + f64::from(i) * 0.1}}));
        // whatever lets the loupe's own texture go mid-drag (a lost GPU texture, a display change,
        // a cache reset): what stands in must still be the edit
        if i == 5 {
            h.app.renderer.release(Slot::Main);
        }
        frames(&mut h, Duration::from_millis(120), &mut seen, |_| false);
    }
    h.app.run("develop.endInteraction", json!({})).unwrap();
    assert!(frames(&mut h, T, &mut seen, |h| rendered(h, id)), "the last value is rendered");
    let camera: Vec<_> = seen.iter().filter(|(p, s)| *p == id && *s == "embedded").collect();
    assert!(camera.is_empty(), "frames that showed the unedited camera JPEG: {} of {}", camera.len(), seen.len());
    // (the frame the texture went, and the next while its stand-in is fetched from memory)
    let blank = seen.iter().filter(|(p, s)| *p == id && *s == "none").count();
    assert!(blank <= 3, "{blank} frames without a picture");
}

/// One session, several steps; each step was a test of its own and says what it checks.
#[test]
fn coming_back_to_an_edited_or_synced_photo_shows_its_edit_not_the_camera_jpeg() {
    let mut h = raws(6, Duration::from_millis(400));
    // coming back to an edited photo shows its edit first
    // "Land on any photo that I just edited and you see the camera JPG".
    {
        edited_on_screen(&mut h, 3);
        let id = PhotoId(3);
        // away to an unedited photo (its camera JPEG is fine there), and back
        exec(&mut h, "library.next", json!({}));
        let mut seen = Vec::new();
        assert!(frames(&mut h, T, &mut seen, |h| h.app.loupe_shown.is_some_and(|(p, s)| p == PhotoId(4) && s != "none")), "away on photo 4");
        exec(&mut h, "library.previous", json!({}));
        seen.clear();
        assert!(frames(&mut h, T, &mut seen, |h| rendered(h, id) || h.app.loupe_shown == Some((id, "cached"))));
        let first = seen.iter().find(|(p, _)| *p == id).copied();
        assert!(matches!(first, Some((_, "cached" | "render" | "last"))), "the first picture of the edited photo: {first:?}");
        let camera: Vec<_> = seen.iter().filter(|(p, s)| *p == id && *s == "embedded").collect();
        assert!(camera.is_empty(), "the camera JPEG stood in for the edit: {camera:?}");
    }
    // a photo synced while away shows its last render not the camera jpeg
    // The photo's settings changed while it wasn't on screen (Auto Sync, Sync,
    // a preset on the selection): its preview for the new settings isn't there yet, and stepping to it
    // showed the camera JPEG. Its last rendered picture comes first, then the render.
    {
        edited_on_screen(&mut h, 3);
        let id = PhotoId(3);
        exec(&mut h, "library.next", json!({}));
        let mut seen = Vec::new();
        assert!(frames(&mut h, T, &mut seen, |h| h.app.loupe_shown.is_some_and(|(p, s)| p == PhotoId(4) && s != "none")), "away on photo 4");
        // synced from photo 4: another exposure for photo 3
        let mut d = (*h.app.session.catalog.photo(id).unwrap().develop).clone();
        d.light.exposure = -0.7;
        h.app.session.set_develop(id, d, "Sync").unwrap();
        exec(&mut h, "library.previous", json!({}));
        seen.clear();
        assert!(frames(&mut h, T, &mut seen, |h| rendered(h, id)), "its render comes");
        let first = seen.iter().find(|(p, s)| *p == id && *s != "none").copied();
        // (its grid thumbnail too, when the background re-render made it first: the loupe draws a
        // thumbnail only when it shows an edit, never the camera JPEG; or the fast draft with the new
        // settings when that comes first)
        assert!(matches!(first, Some((_, "last" | "draft" | "render" | "cached" | "thumb"))), "the first picture of the synced photo: {first:?}");
        let blank = seen.iter().take_while(|(p, s)| *p != id || *s == "none").count();
        assert!(blank <= 4, "{blank} frames before its first picture: {seen:?}");
        let camera: Vec<_> = seen.iter().filter(|(p, s)| *p == id && *s == "embedded").collect();
        assert!(camera.is_empty(), "the camera JPEG stood in for the edit: {camera:?}");
    }
}

/// An imported raw is shown as Lightroom Classic shows it (#1907): never the camera's JPEG,
/// a small render of its own first, then the sharp render of the same look, and once it has a picture, never an
/// empty frame on the way to the sharp one.
#[test]
fn an_imported_raw_shows_only_its_renders_small_first() {
    let mut h = raws(4, Duration::from_millis(400));
    exec(&mut h, "library.select", json!({"ids": [2]}));
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let mut seen = Vec::new();
    let ok = frames(&mut h, T, &mut seen, |h| rendered(h, PhotoId(2)));
    assert!(
        ok,
        "its render comes: main failed {:?}, main pending {}, preview failed {:?}, last {:?}",
        h.app.renderer.failure(Slot::Main),
        h.app.renderer.is_pending(Slot::Main),
        h.app.renderer.failure(Slot::Preview),
        seen.last()
    );
    let mine: Vec<&str> = seen.iter().filter(|(p, _)| *p == PhotoId(2)).map(|(_, s)| *s).collect();
    assert!(!mine.contains(&"embedded") && !mine.contains(&"draft"), "the camera JPEG stood in for the render: {mine:?}");
    let first = mine.iter().position(|s| *s != "none").unwrap_or(mine.len());
    assert!(mine.iter().skip(first).all(|s| *s != "none"), "an empty frame after the first picture: {mine:?}");
    for id in 1..=4 {
        if let Some(t) = h.app.renderer.thumb(PhotoId(id)) {
            assert_ne!(t.quick, Some(lcc_engine::media::QuickSource::Embedded), "photo {id}'s cell");
        }
    }
}

/// A browsed raw (Import tab, not imported) is shown like an imported one: never its camera JPEG (in-camera lens
/// correction frames it tighter, and its colour and tone differ from the render), only renders of its own, the small
/// one first, then the sharp one, and once it has a picture, never an empty frame. Its filmstrip cells too.
#[test]
fn a_browsed_raw_never_shows_its_camera_jpeg() {
    let mut h = raws_where(4, Duration::from_millis(400), true);
    assert!(h.app.session.catalog.photo(PhotoId(2)).is_some_and(|p| p.local), "browsed, not imported");
    exec(&mut h, "library.select", json!({"ids": [2]}));
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let mut seen = Vec::new();
    assert!(frames(&mut h, T, &mut seen, |h| rendered(h, PhotoId(2))), "its render comes: {seen:?}");
    let mine: Vec<&str> = seen.iter().filter(|(p, _)| *p == PhotoId(2)).map(|(_, s)| *s).collect();
    assert!(!mine.contains(&"embedded") && !mine.contains(&"draft"), "the camera JPEG stood in for the render: {mine:?}");
    let first = mine.iter().position(|s| *s != "none").unwrap_or(mine.len());
    assert!(mine.iter().skip(first).all(|s| *s != "none"), "an empty frame after the first picture: {mine:?}");
    // its neighbours' cells, asked for as the Import grid and the filmstrip ask (the library's filmstrip leaves browsed
    // photos out, so ask here)
    let t0 = Instant::now();
    while !(1..=4).all(|id| h.app.renderer.thumb(PhotoId(id)).is_some()) {
        assert!(t0.elapsed() < T, "cells empty");
        for id in 1..=4 {
            crate::panels::grid::request_thumb(&mut h.app, PhotoId(id), 192, 10);
        }
        h.step();
        std::thread::sleep(Duration::from_millis(5));
    }
    for id in 1..=4 {
        if let Some(t) = h.app.renderer.thumb(PhotoId(id)) {
            assert_ne!(t.quick, Some(lcc_engine::media::QuickSource::Embedded), "photo {id}'s cell");
        }
    }
}

/// An edited raw that was never rendered (edited by a preset at import, synced before it was ever
/// seen): its first picture is a render of its own (its small one, then the sharp one), in the loupe and the
/// grid, never the camera JPEG nor a draft made from the camera JPEG (whose colour and framing the render then
/// changes), while the raw is decoded.
#[test]
fn an_edited_raw_never_rendered_shows_only_its_renders() {
    let mut h = raws(6, Duration::from_millis(400));
    for id in 1..=6 {
        let mut d = (*h.app.session.catalog.photo(PhotoId(id)).unwrap().develop).clone();
        d.light.exposure = 0.8;
        d.crop.geometry.rect = lcc_geom::Rect { x0: 0.25, y0: 0.0, x1: 0.75, y1: 1.0 };
        h.app.session.set_develop(PhotoId(id), d, "Preset").unwrap();
    }
    exec(&mut h, "library.select", json!({"ids": [2]}));
    let r = h.request("ui.set", json!({"view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let mut seen = Vec::new();
    assert!(frames(&mut h, T, &mut seen, |h| rendered(h, PhotoId(2))), "its render comes: {seen:?}");
    assert!(!seen.iter().any(|(_, s)| matches!(*s, "embedded" | "draft")), "the camera JPEG or a draft from it: {seen:?}");
    // the filmstrip cells too: renders, no camera JPEG (as long as the loupe's wait: on a cold test binary the cells
    // come after the device set-up and the import's thumbnail work, which a busy machine stretches)
    let film = frames(&mut h, T, &mut seen, |h| (1..=6).all(|id| h.app.renderer.thumb(PhotoId(id)).is_some()));
    assert!(film, "filmstrip cells empty");
    for id in 1..=6 {
        if let Some(t) = h.app.renderer.thumb(PhotoId(id)) {
            assert_ne!(t.quick, Some(lcc_engine::media::QuickSource::Embedded), "photo {id}'s cell");
        }
    }
}

/// A loupe photo with no picture at all has its thumbnail made ahead of the queue: just after a folder is opened
/// every cell's thumbnail is queued, and the loupe's own waited behind them, empty for seconds.
#[test]
fn a_loupe_photo_with_no_picture_has_its_thumbnail_made_first() {
    for local in [true, false] {
        // slow decodes: every worker is still busy when the loupe jumps, so the new photo's thumbnail waits in the queue
        let mut h = raws_where(40, Duration::from_millis(1500), local);
        exec(&mut h, "library.select", json!({"ids": [2]}));
        let r = h.request("ui.set", json!({"view": "detail"}), T);
        assert_eq!(r["ok"], true, "{r}");
        h.step();
        exec(&mut h, "library.select", json!({"ids": [36]}));
        h.step();
        let slot = crate::render::Slot::Thumb(PhotoId(36));
        assert_eq!(h.app.renderer.pending_priority(slot), Some(crate::panels::detail::LOUPE_THUMB_PRIORITY), "browsed: {local}");
    }
}
