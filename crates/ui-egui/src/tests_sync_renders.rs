//! Auto Sync and the other photos' pictures: dragging a slider with several photos selected changes all of them at
//! once, but only the photo on screen renders live. The others keep the picture they have while the edits go on and
//! render once, with the final settings, when the slider is released or the edits pause.

use std::time::Duration;

use lcc_catalog::PhotoId;
use serde_json::json;

use crate::headless::Headless;
use crate::render::Slot;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
const PHOTOS: usize = 10;
const TICKS: usize = 20;

fn exec(h: &mut Headless, command: &str, params: serde_json::Value) {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    assert_eq!(r["ok"], true, "{command}: {r}");
}

/// The grid with `PHOTOS` photos selected (the first active), Auto Sync on, every thumbnail rendered.
fn synced_grid() -> (Headless, Vec<PhotoId>) {
    let app = LccApp::new(lcc_engine::Session::with_demo(), Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1600.0, 1000.0], 1.0);
    let r = h.request("ui.set", json!({"module": "library", "view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let ids: Vec<PhotoId> = h.app.session.visible_cloned().into_iter().take(PHOTOS).collect();
    assert!(ids.len() >= 6, "the demo library has photos enough to sync");
    exec(&mut h, "library.select", json!({"ids": ids.iter().map(|i| i.0).collect::<Vec<_>>(), "active": ids[0].0}));
    exec(&mut h, "develop.autoSync", json!({"on": true}));
    h.settle(SETTLE);
    for id in &ids {
        assert!(h.app.renderer.thumb(*id).is_some(), "{id:?} has its thumbnail before the edits");
    }
    (h, ids)
}

fn keys(h: &Headless, ids: &[PhotoId]) -> Vec<Option<u64>> {
    ids.iter().map(|id| h.app.renderer.thumb(*id).map(|t| t.key)).collect()
}

fn others_pending(h: &Headless, ids: &[PhotoId]) -> usize {
    ids.iter().skip(1).filter(|id| h.app.renderer.is_pending(Slot::Thumb(**id)) || h.app.renderer.is_pending(Slot::ThumbQuick(**id))).count()
}

/// 20 ticks of one slider with 10 photos selected: no render job for any of the other photos (so never more than one
/// each), whatever the grid shows, on screen or in the rows drawn ahead; their pictures stay as they were.
#[test]
fn twenty_slider_ticks_on_ten_synced_photos_queue_no_jobs_for_the_others() {
    let (mut h, ids) = synced_grid();
    let before = keys(&h, &ids);
    exec(&mut h, "develop.beginInteraction", json!({"label": "Exposure"}));
    for k in 1..=TICKS {
        exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": k as f64 * 0.05}));
        h.step();
        assert_eq!(others_pending(&h, &ids), 0, "tick {k}: a render for another photo is queued");
    }
    assert_eq!(keys(&h, &ids)[1..], before[1..], "the other photos keep their pictures while the slider moves");
    // the settings themselves went to every photo at once, as the same absolute value
    for id in &ids {
        let d = h.app.session.develop_of(*id).unwrap();
        let v = lcc_develop::controls::get(&d, "light.exposure").unwrap_or(0.0);
        assert!((v - TICKS as f64 * 0.05).abs() < 1e-9, "{id:?} carries the value: {v}");
    }
    exec(&mut h, "develop.endInteraction", json!({}));
}

/// The pictures follow once the slider is released: one render each with the final settings.
#[test]
fn the_synced_photos_thumbnails_follow_once_the_slider_is_released() {
    let (mut h, ids) = synced_grid();
    let before = keys(&h, &ids);
    exec(&mut h, "develop.beginInteraction", json!({"label": "Exposure"}));
    for k in 1..=TICKS {
        exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": k as f64 * 0.05}));
        h.step();
    }
    let built = h.app.renderer.thumb_jobs_built;
    exec(&mut h, "develop.endInteraction", json!({}));
    h.settle(SETTLE);
    let after = keys(&h, &ids);
    for (i, id) in ids.iter().enumerate() {
        assert!(after[i].is_some() && after[i] != before[i], "{id:?}: the thumbnail follows the release");
    }
    // one render for each of the photos on screen, not one per tick
    assert!(h.app.renderer.thumb_jobs_built - built <= 2 * ids.len(), "{} jobs after the release", h.app.renderer.thumb_jobs_built - built);
}

/// An edit outside a drag (a click on the slider track, a typed value, a key step) holds the other photos' pictures
/// for a moment too, and they render once the edits pause.
#[test]
fn click_style_edits_wait_for_a_pause() {
    let (mut h, ids) = synced_grid();
    let before = keys(&h, &ids);
    for k in 1..=TICKS {
        exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": k as f64 * 0.05}));
        h.step();
        assert_eq!(others_pending(&h, &ids), 0, "tick {k}: a render for another photo is queued");
    }
    assert_eq!(keys(&h, &ids)[1..], before[1..], "the other photos keep their pictures while the edits go on");
    for _ in 0..90 {
        h.step();
    }
    h.settle(SETTLE);
    let after = keys(&h, &ids);
    for (i, id) in ids.iter().enumerate() {
        assert!(after[i].is_some() && after[i] != before[i], "{id:?}: the thumbnail follows the pause");
    }
}

/// Only the other selected photos wait; the photo being edited, and photos outside the selection, are asked as usual.
#[test]
fn only_the_other_selected_photos_wait() {
    let (mut h, ids) = synced_grid();
    exec(&mut h, "develop.beginInteraction", json!({"label": "Exposure"}));
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": 0.5}));
    h.step();
    assert!(h.app.sync_hold, "an Auto Sync drag holds");
    assert!(!crate::panels::grid::synced_hold(&h.app, ids[0]), "the active photo renders live");
    assert!(crate::panels::grid::synced_hold(&h.app, ids[1]), "another selected photo waits");
    let outside = h.app.session.visible_cloned().into_iter().find(|id| !ids.contains(id));
    if let Some(outside) = outside {
        assert!(!crate::panels::grid::synced_hold(&h.app, outside), "a photo outside the selection is not held");
    }
    exec(&mut h, "develop.endInteraction", json!({}));
    h.step();
    assert!(!h.app.sync_hold, "the release ends the hold");
}
