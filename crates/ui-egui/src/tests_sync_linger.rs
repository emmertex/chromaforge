//! Device sync's "Download full preview after" in the phone viewer (the Modern layout on a phone's screen): a photo
//! this device holds only the thumbnail of is asked for its preview once it has been on screen for the delay, or at
//! once when the viewer shows it zoomed in. Photos flicked past with one finger, as on the phone, are never asked for,
//! and neither are they after a pinch zoom that went back to the whole photo, nor with a zoom level that shows the
//! photo no bigger than the view.

use std::time::Duration;

use egui::{Event, Pos2, TouchPhase, vec2};
use lcc_catalog::PhotoId;
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::Zoom;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(20);
const SETTLE: Duration = Duration::from_secs(120);
/// The phone: a Samsung S23's screen (as `tests_phone_viewer_memory`).
const SCREEN_PX: [f32; 2] = [1080.0, 2340.0];
const PPP: f32 = 2.8125;
/// The photos' size: a camera's 4:3, well over the screen (so a pinch can zoom in on one).
const PHOTO_PX: [usize; 2] = [1600, 1200];
/// Frames a second the headless host draws (its clock moves 1/60 s a frame).
const FPS: f64 = 60.0;

fn exec(h: &mut Headless, command: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": command, "params": params}), T);
    h.settle(SETTLE);
    r
}

/// A catalogue holding only the thumbnails of `n` photos another device (online) has, in the phone viewer on the
/// first photo. Returns the photos (key, id) in the viewer's order.
fn phone(dir: &std::path::Path, n: usize) -> (Headless, Vec<(String, PhotoId)>) {
    // (not `region::set_screen_sized`: that switch is the whole test process's, and it would turn the viewer tests
    // running alongside into a phone's. This test is about when a preview is asked for, not how big the viewer renders)
    let (session, photos) = lcc_engine::device_sync::testing::thumbnail_only(dir, n, PHOTO_PX);
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [SCREEN_PX[0] / PPP, SCREEN_PX[1] / PPP], PPP);
    assert_eq!(exec(&mut h, "view.modernLayout", json!({"on": true}))["ok"], true);
    assert_eq!(h.app.ui.settings.sync_preview_after_s, 2, "the default delay");
    let order = h.app.session.visible_cloned();
    assert_eq!(order.len(), n, "every photo listed");
    let photos: Vec<(String, PhotoId)> = order.iter().map(|id| photos.iter().find(|(_, p)| p == id).cloned().expect("a synced photo")).collect();
    exec(&mut h, "library.select", json!({"ids": [photos[0].1.0]}));
    // (opening the viewer settles: the first photo has been on screen for the delay, and is asked for)
    exec(&mut h, "view.detail", json!({}));
    (h, photos)
}

fn forget_opened(h: &mut Headless) {
    lcc_engine::device_sync::testing::forget_opened(&mut h.app.session);
}

fn opened(h: &Headless) -> Vec<String> {
    lcc_engine::device_sync::testing::opened(&h.app.session)
}

fn fetching(h: &Headless, id: PhotoId) -> bool {
    h.app.session.sync_preview_state(id) == Some(lcc_engine::device_sync::PreviewFetch::Fetching)
}

fn touch(id: u64, phase: TouchPhase, pos: Pos2) -> Event {
    Event::Touch { device_id: egui::TouchDeviceId(0), id: egui::TouchId(id), phase, pos, force: None }
}

fn press(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() }
}

fn steps(h: &mut Headless, frames: usize) {
    for _ in 0..frames {
        h.step();
    }
}

fn canvas_mid(h: &Headless) -> Pos2 {
    h.app.canvas_rect.expect("the photo's pane").center()
}

/// A quick one-finger flick to the next photo, as on the phone: down, 240 points left in 5 frames, up, and the
/// photo's glide into place. About a quarter of a second in all.
fn flick(h: &mut Headless) {
    let start = canvas_mid(h) + vec2(110.0, 0.0);
    h.events.push(touch(1, TouchPhase::Start, start));
    h.events.push(Event::PointerMoved(start));
    h.events.push(press(start, true));
    h.step();
    let mut at = start;
    for i in 1..=5 {
        at = start - vec2(48.0 * i as f32, 0.0);
        h.events.push(touch(1, TouchPhase::Move, at));
        h.events.push(Event::PointerMoved(at));
        h.step();
    }
    h.events.push(touch(1, TouchPhase::End, at));
    h.events.push(press(at, false));
    h.events.push(Event::PointerGone);
    steps(h, 8);
}

/// Two fingers on the photo, `from` points either side of its middle, moved to `to` in 10 frames, then lifted.
fn pinch(h: &mut Headless, from: f32, to: f32) {
    let mid = canvas_mid(h);
    let at = |d: f32| (mid - vec2(d, 0.0), mid + vec2(d, 0.0));
    let (a, b) = at(from);
    h.events.push(touch(1, TouchPhase::Start, a));
    h.events.push(Event::PointerMoved(a));
    h.events.push(press(a, true));
    h.step();
    h.events.push(touch(2, TouchPhase::Start, b));
    h.step();
    let (mut pa, mut pb) = (a, b);
    for i in 1..=10 {
        (pa, pb) = at(from + (to - from) * i as f32 / 10.0);
        h.events.push(touch(1, TouchPhase::Move, pa));
        h.events.push(Event::PointerMoved(pa));
        h.events.push(touch(2, TouchPhase::Move, pb));
        h.step();
    }
    h.events.push(touch(2, TouchPhase::End, pb));
    h.events.push(touch(1, TouchPhase::End, pa));
    h.events.push(press(pa, false));
    h.events.push(Event::PointerGone);
    steps(h, 4);
}

/// Flicks from the photo on screen through the next `count`, each on screen well under the delay, checking none of
/// the photos is asked for or shows Fetching preview.
fn flick_through(h: &mut Headless, photos: &[(String, PhotoId)], count: usize, what: &str) {
    for _ in 0..count {
        let before = h.app.session.active();
        let t0 = h.time();
        flick(h);
        assert_ne!(h.app.session.active(), before, "{what}: the flick moved on");
        assert!(h.time() - t0 < 0.5, "{what}: well under the 2 s delay a photo");
        for (key, id) in photos {
            assert!(!opened(h).contains(key), "{what}: {id:?} was asked for (opened {:?}, zoom {:?})", opened(h), h.app.ui.zoom);
            assert!(!fetching(h, *id), "{what}: {id:?} shows Fetching preview");
        }
    }
}

/// Photos flicked past are never asked for; the one lingered on for the delay is, and it alone. A pinch zoom asks at
/// once for the photo zoomed in on; back at the whole photo, the ones flicked past after it are not asked for. A zoom
/// level that shows a photo no bigger than the view (left by another photo) doesn't count as zoomed in.
#[test]
fn photos_flicked_past_in_the_phone_viewer_are_not_asked_for() {
    let dir = lcc_testkit::TempDir::new("lcc-ui-sync-linger");
    let (mut h, photos) = phone(&dir, 10);
    let key_of = |id: PhotoId| photos.iter().find(|(_, p)| *p == id).map(|(k, _)| k.clone()).unwrap();
    assert_eq!(h.app.ui.zoom, Zoom::Fit);

    // flicked through quickly from the first photo (on screen while the viewer opened): none asked for
    let others: Vec<(String, PhotoId)> = photos[1..].to_vec();
    flick_through(&mut h, &others, 3, "flicking");
    forget_opened(&mut h);
    // lingered on for the delay: asked for, alone
    let here = h.app.session.active().unwrap();
    steps(&mut h, (2.2 * FPS) as usize);
    assert_eq!(opened(&h), vec![key_of(here)], "only the photo lingered on");
    assert!(fetching(&h, here), "it shows Fetching preview");

    // a pinch zoom in on the next photo asks for it at once
    flick(&mut h);
    let zoomed = h.app.session.active().unwrap();
    pinch(&mut h, 30.0, 110.0);
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "the pinch zoomed in: {:?}", h.app.ui.zoom);
    assert!(opened(&h).contains(&key_of(zoomed)), "zoomed in: asked for at once");
    // pinched back to the whole photo, then flicked on: those flicked past are not asked for
    pinch(&mut h, 110.0, 10.0);
    assert_eq!(h.app.ui.zoom, Zoom::Fit, "pinched back to the whole photo");
    let rest: Vec<(String, PhotoId)> = photos.iter().filter(|(_, id)| *id != photos[0].1 && *id != here && *id != zoomed).cloned().collect();
    flick_through(&mut h, &rest, 2, "after a pinch and back");

    // pinched in again, and back to about the whole photo but not quite (as a hand does): the zoom level stays a
    // percentage, the photo is drawn a little over its fit size but no bigger than the view, so a flick still moves on,
    // and the zoom level carries over to the photos flicked to. None of them is zoomed in on: none is asked for
    let fit = h.app.image_rect.expect("drawn");
    let fit_pct = fit.width() * PPP * 100.0 / PHOTO_PX[0] as f32;
    pinch(&mut h, 30.0, 60.0);
    let Zoom::Percent(z) = h.app.ui.zoom else { panic!("the pinch zoomed in: {:?}", h.app.ui.zoom) };
    let back = 60.0 * 1.06 * fit_pct / z;
    forget_opened(&mut h);
    pinch(&mut h, 60.0, back);
    let Zoom::Percent(z) = h.app.ui.zoom else { panic!("not quite back to fit: {:?} (fit {fit_pct}%)", h.app.ui.zoom) };
    let shown = h.app.image_rect.unwrap();
    assert!(z > fit_pct && shown.width() > fit.width() + 1.0, "a little over the fit size: {z}% (fit {fit_pct}%)");
    assert!(!crate::panels::detail::zoomed(shown, h.app.canvas_rect.unwrap()), "drawn within the view: {shown:?} at {z}%");
    let here = h.app.session.active().unwrap();
    let rest: Vec<(String, PhotoId)> = photos.iter().filter(|(_, id)| *id != here).cloned().collect();
    flick_through(&mut h, &rest, 2, "pinched back to a little over fit");
    assert!(matches!(h.app.ui.zoom, Zoom::Percent(_)), "the zoom level carried over");

    // a zoom level that shows the photo smaller than the view (what another photo was zoomed to) isn't zoomed in
    // (from here: the photo pinched on was asked for while it was zoomed in. A step, not a settle: a settle may run for
    // longer than the delay on a busy machine)
    forget_opened(&mut h);
    h.app.ui.zoom = Zoom::Percent(fit_pct * 0.8);
    h.step();
    let shown = h.app.session.active().unwrap();
    assert!(!crate::panels::detail::zoomed(h.app.image_rect.unwrap(), h.app.canvas_rect.unwrap()), "drawn within the view");
    assert!(opened(&h).is_empty() && !fetching(&h, shown), "a photo shown whole is not zoomed in: {:?}", opened(&h));
    flick_through(&mut h, &photos, 1, "a zoom level no bigger than the view");
}
