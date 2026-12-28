//! The system asking the app for memory (Android's `onTrimMemory`): what can be made again goes, and the views
//! make it again when they are drawn.

use std::time::Duration;

use serde_json::json;

use crate::headless::Headless;
use crate::render::{HIDDEN_THUMBS, Slot};
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);

fn open() -> Headless {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [900.0, 700.0], 1.0);
    let r = h.request("ui.set", json!({"module": "develop", "view": "detail"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let ready = |h: &Headless| h.app.renderer.textures.contains_key(&Slot::Main) && !h.app.renderer.is_pending(Slot::Main);
    assert!(h.step_until(Duration::from_secs(30), ready), "the photo renders");
    h.settle(Duration::from_secs(5));
    h
}

#[test]
fn trimming_drops_the_stage_caches_and_the_view_makes_them_again() {
    let mut h = open();
    let held = |h: &Headless| {
        let m = h.app.renderer.memory();
        m["stageCaches"]["cpuBytes"].as_u64().unwrap_or(0) + m["stageCaches"]["gpuBytes"].as_u64().unwrap_or(0)
    };
    // (the demo photo's render keeps its stages, on the CPU or the GPU)
    let before = held(&h);
    h.app.trim_memory(false);
    assert_eq!(held(&h), 0, "every stage cache is empty (it held {before} bytes)");
    assert!(h.app.renderer.tiles.is_empty());
    // the photo on screen stays while the app is in front, and is drawn again from its source
    assert!(h.app.renderer.textures.contains_key(&Slot::Main), "the loupe keeps its picture");
    h.app.trim_memory(true);
    assert!(h.app.session.active().is_some(), "the active photo is still the active photo");
    // an edit renders again (the stages were dropped, the photo is not)
    let r = h.request("engine.execute", json!({"command": "develop.set", "params": {"values": {"light.exposure": 0.7}}}), T);
    assert_eq!(r["ok"], true, "{r}");
    let again = |h: &Headless| {
        h.app.renderer.textures.get(&Slot::Main).is_some_and(|t| t.pixels.is_some() || t.size[0] > 0) && !h.app.renderer.is_pending(Slot::Main)
    };
    assert!(h.step_until(Duration::from_secs(30), again), "the view comes back after a trim");
}

/// The photo grid on `photos` photos (the demo library and virtual copies of it), every thumbnail made.
fn grid(photos: usize) -> Headless {
    let mut session = lcc_engine::Session::with_demo();
    let ids: Vec<u64> = session.catalog.photos().map(|p| p.id.0).collect();
    while session.catalog.photos().count() < photos {
        let more = ids.len().min(photos - session.catalog.photos().count());
        session.execute("photo.virtualCopy", &json!({"ids": &ids[..more]})).unwrap();
    }
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1200.0, 4000.0], 1.0);
    let r = h.request("ui.set", json!({"module": "library", "view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    // thumbnails are made on other threads: wait for them, not for a number of frames
    let made = |h: &Headless| h.app.renderer.thumb_textures() == photos && h.app.renderer.pending_thumbs() == 0;
    assert!(h.step_until(Duration::from_secs(60), made), "{photos} thumbnails: {}", h.app.renderer.thumb_textures());
    h
}

#[test]
fn going_to_the_background_cuts_the_grids_thumbnail_textures() {
    // up to HIDDEN_THUMBS are kept whole; with one more they go
    for photos in [HIDDEN_THUMBS, HIDDEN_THUMBS + 1] {
        let mut h = grid(photos);
        h.app.trim_memory(false);
        assert_eq!(h.app.renderer.thumb_textures(), photos, "in front, the thumbnails stay");
        h.app.trim_memory(true);
        let kept = h.app.renderer.thumb_textures();
        if photos > HIDDEN_THUMBS {
            assert!(kept <= HIDDEN_THUMBS, "in the background the textures go ({photos} → {kept})");
        } else {
            assert_eq!(kept, photos, "a few textures are kept whole");
        }
        // and the grid asks for them again
        let again = |h: &Headless| h.app.renderer.thumb_textures() == photos;
        assert!(h.step_until(Duration::from_secs(60), again), "back to {photos}: {}", h.app.renderer.thumb_textures());
    }
}
