use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use filmcraft_h264enc::{Encoder, EncoderConfig, PacketFormat, RateControl, YuvFrame};
use filmcraft_isobmff::{AvcConfig, Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use serde_json::{Value, json};

use crate::headless::Headless;
use crate::state::ViewMode;
use crate::{LccApp, Services};

const T: Duration = Duration::from_secs(30);

fn write_clip(path: &Path, w: u32, h: u32, frames: usize) {
    let mut cfg = EncoderConfig::new(w, h, 30, 1);
    cfg.format = PacketFormat::LengthPrefixed;
    cfg.bframes = 0;
    cfg.keyint = 30;
    cfg.scenecut = false;
    cfg.rate = RateControl::Crf(12.0);
    cfg.threads = 1;
    let mut enc = Encoder::new(cfg).unwrap();
    let (wu, hu) = (w as usize, h as usize);
    let mut packets = Vec::new();
    for k in 0..frames {
        let (y, u, v) = (vec![(16 + 3 * k).min(235) as u8; wu * hu], vec![128u8; wu * hu / 4], vec![128u8; wu * hu / 4]);
        let f = YuvFrame { y: &y, u: &u, v: &v, y_stride: wu, uv_stride: wu / 2 };
        packets.extend(enc.encode(&f, k as i64).unwrap());
    }
    packets.extend(enc.flush());
    let avcc = AvcConfig::parse(&enc.avcc()).unwrap();
    let mut mux = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
    let t = mux.add_track(TrackConfig::new(SampleEntry::avc(avcc, w as u16, h as u16), 30)).unwrap();
    for (k, p) in packets.iter().enumerate() {
        let off = (p.pts - k as i64) as i32;
        mux.write_sample(t, WriteSample { data: &p.data, duration: 1, composition_offset: off, is_sync: p.keyframe }).unwrap();
    }
    std::fs::write(path, mux.finish().unwrap().into_inner()).unwrap();
}

fn exec(h: &mut Headless, cmd: &str, params: Value) -> Value {
    let r = h.request("engine.execute", json!({"command": cmd, "params": params}), T);
    assert_eq!(r["ok"], true, "{cmd}: {r}");
    r["result"].clone()
}

#[test]
fn loupe_plays_pauses_trims_seeks_and_stops_at_the_trim_end() {
    let dir = lcc_testkit::TempDir::new("lcc-video-view");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("clip.mp4");
    write_clip(&clip, 128, 72, 60);
    let clock = Arc::new(Mutex::new(0.0f64));
    let mut session = lcc_engine::Session::new().with_fs();
    let c = clock.clone();
    session.video.clock = Box::new(move || *c.lock().unwrap());
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1000.0, 700.0], 1.0);
    let r = exec(&mut h, "library.import", json!({"paths": [clip.to_string_lossy()]}));
    let id = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    exec(&mut h, "library.select", json!({"ids": [id.0], "active": id.0}));
    h.app.ui.view = ViewMode::Detail;

    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| i.full)), "a still at the start");
    assert_eq!(h.app.loupe_shown.map(|s| s.1), Some("video-still"));

    exec(&mut h, "video.play", json!({}));
    let mut last = -1.0;
    for tick in 1..=5 {
        *clock.lock().unwrap() = tick as f64 * 0.2;
        let want = tick as f64 * 0.2 - 0.05;
        assert!(
            h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| !i.full && i.time >= want)),
            "tick {tick}: {:?}",
            h.app.video_view.info(id)
        );
        let i = h.app.video_view.info(id).unwrap();
        assert!(i.playing && i.time > last && i.time <= tick as f64 * 0.2 + 0.02, "{i:?}");
        last = i.time;
    }

    let st = exec(&mut h, "video.pause", json!({}));
    let at = st["current"].as_f64().unwrap();
    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| i.full && (i.time - at).abs() < 0.04)), "{:?}", h.app.video_view.info(id));

    let tex_before = h.app.video_view.texture_id(id);
    exec(&mut h, "develop.set", json!({"control": "light.exposure", "value": 1.0}));
    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| i.full) && h.app.video_view.texture_id(id) != tex_before));

    exec(&mut h, "video.seek", json!({"time": 1.5}));
    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| i.full && (i.time - 1.5).abs() < 0.04)));

    h.step();
    let rect = |h: &Headless, k: &str| h.app.widgets.iter().find(|(n, _)| n == k).map(|(_, r)| *r).unwrap();
    let (hin, track) = (rect(&h, "video:trimIn"), rect(&h, "video:track"));
    let undo = h.app.session.undo.len();
    let from = hin.center();
    let to = egui::pos2(track.left() + track.width() * 0.25, from.y);
    h.app.synthetic.push(egui::Event::PointerMoved(from));
    h.step();
    h.app.synthetic.push(egui::Event::PointerButton {
        pos: from,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: Default::default(),
    });
    h.step();
    for i in 1..=5 {
        h.app.synthetic.push(egui::Event::PointerMoved(from + (to - from) * (i as f32 / 5.0)));
        h.step();
    }
    h.app.synthetic.push(egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() });
    h.step();
    h.step();
    let st = exec(&mut h, "video.get", json!({}));
    assert!((st["trimIn"].as_f64().unwrap() - 0.5).abs() < 0.1, "{st}");
    assert_eq!(h.app.session.undo.len(), undo + 1, "one undo step per drag");

    exec(&mut h, "video.setTrim", json!({"in": 0.5, "out": 1.0}));
    exec(&mut h, "video.seek", json!({"time": 0.8}));
    exec(&mut h, "video.play", json!({}));
    let now = *clock.lock().unwrap();
    *clock.lock().unwrap() = now + 1.0;
    for _ in 0..3 {
        h.step();
    }
    let st = exec(&mut h, "video.get", json!({}));
    assert_eq!(st["playing"], false, "{st}");
    assert!((st["current"].as_f64().unwrap() - 1.0).abs() < 1e-6, "{st}");
    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| i.full && !i.playing)));
    let _ = std::fs::remove_dir_all(&dir);
}

struct FakeGpu {
    calls: Arc<Mutex<usize>>,
    fail: Arc<Mutex<bool>>,
}

impl crate::VideoGpu for FakeGpu {
    fn grade(&mut self, img: &lcc_raster::Rgb32f, _: u64, _: &lcc_pipeline::grade::GradeLut) -> Result<(egui::TextureId, [usize; 2]), String> {
        *self.calls.lock().unwrap() += 1;
        if *self.fail.lock().unwrap() {
            return Err("device lost".into());
        }
        Ok((egui::TextureId::User(77), [img.width, img.height]))
    }
}

#[test]
fn playing_frames_go_to_the_gpu_grade_and_fall_back_to_the_cpu() {
    let dir = lcc_testkit::TempDir::new("lcc-video-gpu");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let clip = dir.join("clip.mp4");
    write_clip(&clip, 128, 72, 60);
    let clock = Arc::new(Mutex::new(0.0f64));
    let mut session = lcc_engine::Session::new().with_fs();
    let c = clock.clone();
    session.video.clock = Box::new(move || *c.lock().unwrap());
    let (calls, fail) = (Arc::new(Mutex::new(0)), Arc::new(Mutex::new(false)));
    let gpu = FakeGpu { calls: calls.clone(), fail: fail.clone() };
    let app = LccApp::new(session, Services { png: None, video_gpu: Some(Box::new(gpu)), ..Default::default() });
    let mut h = Headless::new(app, [1000.0, 700.0], 1.0);
    h.app.ui.settings.gpu = true;
    let r = exec(&mut h, "library.import", json!({"paths": [clip.to_string_lossy()]}));
    let id = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    exec(&mut h, "library.select", json!({"ids": [id.0], "active": id.0}));
    h.app.ui.view = ViewMode::Detail;
    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| i.full)), "a still at the start");
    assert_eq!(*calls.lock().unwrap(), 0, "paused stills stay on the CPU pipeline");
    exec(&mut h, "video.play", json!({}));
    *clock.lock().unwrap() = 0.3;
    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| !i.full && i.gpu)), "{:?}", h.app.video_view.info(id));
    assert_eq!(h.app.video_view.texture_id(id), Some(egui::TextureId::User(77)));

    *fail.lock().unwrap() = true;
    *clock.lock().unwrap() = 0.8;
    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| !i.full && !i.gpu && i.time > 0.6)), "{:?}", h.app.video_view.info(id));
    let n = *calls.lock().unwrap();
    *clock.lock().unwrap() = 1.4;
    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| !i.gpu && i.time > 1.2)));
    assert_eq!(*calls.lock().unwrap(), n, "not tried again after a failure");
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------------ the clip's keys (who holds them)

/// A clip between two photos in the loupe (Develop, Edit panel), paused at the start, player clock held still (a
/// playing clip doesn't advance). Space and click zoom go straight to the ratio.
struct Keys {
    dir: lcc_testkit::TempDir,
    h: Headless,
    clip: lcc_catalog::PhotoId,
}

impl Drop for Keys {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn clip_between_photos(name: &str) -> Keys {
    let dir = lcc_testkit::TempDir::new(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("clip.mp4");
    write_clip(&path, 128, 72, 60);
    let mut session = lcc_engine::Session::new().with_fs();
    session.video.clock = Box::new(|| 0.0);
    // a photo before and after the clip (by file name): ← and → both have a target
    for (id, name) in [(9_000_001, "a-still.jpg"), (9_000_100, "z-still.jpg")] {
        let p = lcc_catalog::Photo::new(lcc_catalog::PhotoId(id), lcc_catalog::Source::Demo { scene: 0 }, name, "JPEG", 64, 48, "");
        session.catalog.apply(lcc_catalog::Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }
    let mut app = LccApp::new(session, Services { png: None, ..Default::default() });
    app.ui.settings.gpu = false;
    app.ui.settings.zoom_to_focus = false;
    let mut h = Headless::new(app, [1200.0, 800.0], 1.0);
    let r = exec(&mut h, "library.import", json!({"paths": [path.to_string_lossy()]}));
    let clip = lcc_catalog::PhotoId(r["imported"][0].as_u64().unwrap());
    exec(&mut h, "library.sort", json!({"key": "fileName", "ascending": true}));
    let ids: Vec<u64> = h.app.session.visible_cloned().iter().map(|p| p.0).collect();
    assert_eq!(ids, [9_000_001, clip.0, 9_000_100], "the clip between the photos");
    let r = h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    let mut k = Keys { dir, h, clip };
    k.show_clip();
    k
}

impl Keys {
    fn show_clip(&mut self) {
        exec(&mut self.h, "library.select", json!({"ids": [self.clip.0], "active": self.clip.0}));
        let clip = self.clip;
        assert!(
            self.h.step_until(T, |h| h.app.video_view.info(clip).is_some() && h.app.widgets.iter().any(|(w, _)| w == "video:track")),
            "the clip shows"
        );
    }
    fn active(&self) -> Option<lcc_catalog::PhotoId> {
        self.h.app.session.active()
    }
    fn key(&mut self, key: &str) {
        let r = self.h.request("ui.key", json!({"key": key}), T);
        assert_eq!(r["ok"], true, "{key}: {r}");
        self.h.step();
        self.h.step();
    }
    fn video(&mut self) -> Value {
        exec(&mut self.h, "video.get", json!({"id": self.clip.0}))
    }
    fn playing(&mut self) -> bool {
        self.video()["playing"] == true
    }
    fn current(&mut self) -> f64 {
        self.video()["current"].as_f64().unwrap()
    }
    fn zoomed(&self) -> bool {
        !matches!(self.h.app.ui.zoom, crate::state::Zoom::Fit)
    }
    /// Control bar draws (and reports) its focus ring: the clip holds the keys.
    fn focused(&self) -> bool {
        self.h.app.widgets.iter().any(|(w, _)| w == "video:focus")
    }
    /// `n` clicks at a point of the clip's frame (normalized image coordinates).
    fn click_frame(&mut self, n: usize, x: f32, y: f32) {
        let events: Vec<Value> = (0..n).flat_map(|_| [json!({"kind": "down", "x": x, "y": y}), json!({"kind": "up", "x": x, "y": y})]).collect();
        let r = self.h.request("ui.pointer", json!({"events": events}), T);
        assert_eq!(r["ok"], true, "{r}");
        self.h.step();
        self.h.step();
    }
    fn click_widget(&mut self, id: &str, fx: f32) {
        let r = self.h.request("ui.clickWidget", json!({"id": id, "fx": fx}), T);
        assert_eq!(r["ok"], true, "{id}: {r}");
        self.h.step();
        self.h.step();
    }
    fn play(&mut self) {
        exec(&mut self.h, "video.play", json!({}));
        assert!(self.playing());
    }
    fn pause(&mut self) {
        exec(&mut self.h, "video.pause", json!({}));
    }
}

/// Without clip focus, a loupe clip takes keys as a photo does: → / ← change the photo (playing or not), Space zooms
/// instead of playing.
#[test]
fn without_focus_the_arrows_and_space_act_as_on_a_photo() {
    let mut k = clip_between_photos("lcc-video-keys-unfocused");
    for playing in [false, true] {
        for key in ["ArrowRight", "ArrowLeft"] {
            k.show_clip();
            if playing {
                k.play();
            }
            k.key(key);
            assert_ne!(k.active(), Some(k.clip), "{key} (clip playing: {playing}) moves to another photo, it doesn't step the clip");
            k.show_clip();
            k.pause();
        }
    }
    assert!(!k.zoomed());
    k.key("Space");
    assert!(k.zoomed(), "Space zooms the clip's frame, as on a photo");
    assert!(!k.playing(), "Space doesn't play the clip without its focus");
}

/// A click in the frame or on the scrubber gives the clip the keys, without zooming. While it has them, (double-)clicks
/// in the frame do nothing; a drag still pans a zoomed frame.
#[test]
fn a_click_in_the_frame_or_on_the_scrubber_gives_the_clip_the_keys() {
    let mut k = clip_between_photos("lcc-video-keys-click");
    assert!(!k.focused(), "a clip opens without the keys");
    k.click_frame(1, 0.5, 0.5);
    assert!(k.focused(), "a click in the frame gives the clip the keys");
    assert!(!k.zoomed(), "the click that gives the keys doesn't zoom");
    k.key("Space");
    assert!(k.playing(), "with the keys, Space plays the clip");
    assert!(!k.zoomed(), "…and doesn't zoom");
    k.key("Space");
    assert!(!k.playing(), "…and pauses it");
    // with the keys: clicks in the frame do nothing
    k.click_frame(1, 0.3, 0.3);
    assert!(!k.zoomed() && !k.playing() && k.focused(), "a click with the keys does nothing");
    k.click_frame(2, 0.6, 0.6);
    assert!(!k.zoomed() && !k.playing() && k.focused(), "a double-click with the keys does nothing");
    // a zoomed frame still pans under a drag
    // (small test clip: zoomed far enough to reach past the canvas)
    k.h.app.ui.zoom = crate::state::Zoom::Percent(1600.0);
    k.h.settle(T);
    assert!(crate::panels::detail::zoomed(k.h.app.image_rect.unwrap(), k.h.app.canvas_rect.unwrap()), "the frame reaches past the canvas");
    let pan = k.h.app.ui.pan;
    let r = k.h.request(
        "ui.pointer",
        json!({"events": [
            {"kind": "down", "x": 0.5, "y": 0.5}, {"kind": "drag", "x": 0.45, "y": 0.5},
            {"kind": "drag", "x": 0.4, "y": 0.5}, {"kind": "up", "x": 0.4, "y": 0.5}
        ]}),
        T,
    );
    assert_eq!(r["ok"], true, "{r}");
    k.h.step();
    assert_ne!(k.h.app.ui.pan, pan, "a drag pans the zoomed frame");
    assert!(k.zoomed() && k.focused(), "…and changes neither the zoom nor who has the keys");
    exec(&mut k.h, "view.zoomFit", json!({}));
    // scrubber: a click seeks and gives the keys
    k.key("Escape");
    assert!(!k.focused());
    k.click_widget("video:track", 0.5);
    assert!(k.focused(), "a click on the scrubber gives the clip the keys");
    assert!((k.current() - 1.0).abs() < 0.1, "…and seeks: {}", k.current());
}

/// Return gives and takes back the clip's keys; Esc takes them back and is consumed (loupe stays); a second Esc leaves
/// the loupe as before. With the Crop tool open, Return still commits the crop.
#[test]
fn return_toggles_the_clips_keys_and_esc_gives_them_back() {
    let mut k = clip_between_photos("lcc-video-keys-return");
    k.key("Enter");
    assert!(k.focused(), "Return gives the clip the keys");
    k.key("Enter");
    assert!(!k.focused(), "a second Return takes them back");
    k.key("Enter");
    k.key("Escape");
    assert!(!k.focused(), "Esc takes the keys back");
    assert_eq!(k.h.app.ui.view, ViewMode::Detail, "…and is used up: the loupe stays");
    k.key("Escape");
    assert_ne!(k.h.app.ui.view, ViewMode::Detail, "a second Esc leaves the loupe, as before");
    // the Crop tool on a clip: Return is its Done
    let r = k.h.request("ui.set", json!({"view": "detail", "right": "edit"}), T);
    assert_eq!(r["ok"], true, "{r}");
    k.show_clip();
    exec(&mut k.h, "panel.crop", json!({}));
    k.h.step();
    assert_eq!(k.h.app.ui.right, crate::state::RightPanel::Crop);
    k.key("Enter");
    assert_ne!(k.h.app.ui.right, crate::state::RightPanel::Crop, "Return commits the crop");
    assert!(!k.focused(), "…and doesn't give the clip the keys");
}

/// With the keys, Space plays/pauses and ← / → step a frame while paused (nothing while playing); never change the
/// photo.
#[test]
fn with_the_keys_the_arrows_step_frames_while_paused_and_never_change_the_photo() {
    let mut k = clip_between_photos("lcc-video-keys-focused");
    exec(&mut k.h, "video.seek", json!({"time": 1.0}));
    k.key("Enter");
    let t0 = k.current();
    k.key("ArrowRight");
    let t1 = k.current();
    assert!((t1 - t0 - 1.0 / 30.0).abs() < 0.01, "→ steps a frame: {t0} → {t1}");
    k.key("ArrowLeft");
    assert!((k.current() - t0).abs() < 0.01, "← steps back");
    assert_eq!(k.active(), Some(k.clip));
    k.key("Space");
    assert!(k.playing());
    let at = k.current();
    for key in ["ArrowRight", "ArrowLeft"] {
        k.key(key);
        assert_eq!(k.active(), Some(k.clip), "{key} while playing doesn't change the photo");
        assert!((k.current() - at).abs() < 1e-9, "{key} while playing doesn't step");
    }
    assert!(k.playing() && !k.zoomed());
}

/// The clip gives the keys back on a click outside frame and bar, and when another photo shows (a clip returns
/// without them).
#[test]
fn a_click_elsewhere_or_another_photo_takes_the_keys_back() {
    let mut k = clip_between_photos("lcc-video-keys-release");
    k.key("Enter");
    k.click_widget("slider:light.exposure", 0.5);
    assert!(!k.focused(), "a click on a slider takes the keys back");
    k.key("ArrowRight");
    assert_ne!(k.active(), Some(k.clip), "the next → changes the photo");
    // clip → photo → clip: the clip comes back without the keys
    k.show_clip();
    k.key("Enter");
    assert!(k.focused());
    let other = k.h.app.session.catalog.photo(lcc_catalog::PhotoId(9_000_001)).map(|p| p.id).unwrap();
    exec(&mut k.h, "library.select", json!({"ids": [other.0], "active": other.0}));
    k.h.step();
    k.show_clip();
    assert!(!k.focused(), "a clip shown again starts without the keys");
}

/// A selected Develop slider keeps ↑ / ↓; a later click in the clip's frame takes the keys from it (arrows and Space
/// reach the clip; ↑ no longer nudges the slider).
#[test]
fn the_last_click_wins_between_a_slider_and_the_clip() {
    let mut k = clip_between_photos("lcc-video-keys-slider");
    k.click_widget("slider:light.exposure", 0.75);
    assert!(crate::widgets::slider_has_focus(&k.h.view.ctx), "the click selects the slider");
    k.click_frame(1, 0.5, 0.5);
    assert!(k.focused(), "the frame's click gives the clip the keys");
    assert!(!crate::widgets::slider_has_focus(&k.h.view.ctx), "…and takes them off the slider");
    let exposure = |k: &Keys| k.h.app.session.develop_of(k.clip).map(|d| d.light.exposure).unwrap_or_default();
    let before = exposure(&k);
    k.key("ArrowUp");
    assert_eq!(exposure(&k), before, "↑ no longer nudges the slider");
    assert_eq!(k.active(), Some(k.clip), "…nor changes the photo");
    let t0 = k.current();
    k.key("ArrowRight");
    assert!(k.current() > t0, "→ steps the clip");
    k.key("Space");
    assert!(k.playing(), "Space plays the clip");
    // Return takes the keys off the slider as the click does
    k.pause();
    k.key("Escape");
    k.click_widget("slider:light.exposure", 0.75);
    assert!(crate::widgets::slider_has_focus(&k.h.view.ctx));
    k.key("Enter");
    assert!(k.focused(), "Return gives the clip the keys");
    assert!(!crate::widgets::slider_has_focus(&k.h.view.ctx), "…and takes them off the slider");
    let before = exposure(&k);
    k.key("ArrowUp");
    assert_eq!(exposure(&k), before, "↑ no longer nudges the slider");
    let t0 = k.current();
    k.key("ArrowRight");
    assert!(k.current() > t0, "→ steps the clip");
}

/// Slideshow, Print, Book and Web keep the originating module's Detail view: a clip left active there doesn't take
/// their keys (Return plays the slideshow).
#[test]
fn modules_over_the_loupe_keep_their_keys() {
    let mut k = clip_between_photos("lcc-video-keys-modules");
    for module in ["module.slideshow", "module.print", "module.book", "module.web"] {
        exec(&mut k.h, "library.select", json!({"ids": [k.clip.0], "active": k.clip.0}));
        exec(&mut k.h, module, json!({}));
        k.h.step();
        k.key("Enter");
        assert!(k.h.app.video_focus.clip.is_none(), "{module}: Return doesn't give a clip the keys");
        let r = k.h.request("engine.execute", json!({"command": "video.focus", "params": {"on": true}}), T);
        assert_eq!(r["ok"], false, "{module}: no clip in a loupe there: {r}");
        exec(&mut k.h, "module.develop", json!({}));
        k.h.step();
    }
}

/// `video.focus` sets the clip's focus (`on`) or toggles without it; answers `{on}`, refuses a bad `on` and where no
/// clip is in the loupe.
#[test]
fn video_focus_is_a_command() {
    let mut k = clip_between_photos("lcc-video-keys-command");
    let run = |k: &mut Keys, params: Value| k.h.request("engine.execute", json!({"command": "video.focus", "params": params}), T);
    let r = run(&mut k, json!({"on": true}));
    assert_eq!(r["result"], json!({"on": true}), "{r}");
    k.h.step();
    assert!(k.focused());
    let r = run(&mut k, json!({}));
    assert_eq!(r["result"], json!({"on": false}), "{r}");
    k.h.step();
    assert!(!k.focused());
    let r = run(&mut k, json!({"on": "yes"}));
    assert_eq!(r["ok"], false, "{r}");
    exec(&mut k.h, "library.select", json!({"ids": [9_000_001], "active": 9_000_001}));
    k.h.step();
    let r = run(&mut k, json!({"on": true}));
    assert_eq!(r["ok"], false, "no clip in the loupe: {r}");
}

/// A video device sync lists at Thumbnails: its cell waits without a "!" for the thumbnail, shows it when it comes,
/// opens with no error, and shows the video itself once the file is here.
#[test]
fn a_synced_video_shows_its_thumbnail_until_its_file_arrives() {
    let dir = lcc_testkit::TempDir::new("lcc-video-synced");
    let clip = dir.join("clip.mp4");
    write_clip(&clip, 128, 72, 30);
    let (session, photos, peer) = lcc_engine::device_sync::testing::listed_at_thumbnails(&dir, vec![clip.to_string_lossy().into_owned()]);
    let id = photos[0];
    let app = LccApp::new(session, Services { png: None, ..Default::default() });
    let mut h = Headless::new(app, [1000.0, 700.0], 1.0);
    let r = h.request("ui.set", json!({"module": "library", "view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.renderer.thumb_failure(id).is_some()), "nothing to render yet");
    h.step();
    let shows = |h: &Headless, w: String| h.app.widgets.iter().any(|(k, _)| *k == w);
    assert!(shows(&h, format!("badge:loading:{}", id.0)), "the cell waits like any loading one");

    let img = lcc_raster::Rgb32f::filled(64, 36, [0.6; 3]);
    let thumb = lcc_engine::smart::encode_as(&img, None, &lcc_engine::smart::THUMB).unwrap();
    lcc_engine::device_sync::testing::thumbnails_arrive(&mut h.app.session, &peer, &thumb);
    assert!(h.step_until(T, |h| h.app.renderer.thumb(id).is_some()), "the thumbnail is the poster: {:?}", h.app.renderer.thumb_failure(id));
    let standing_in = h.app.renderer.thumb(id).unwrap().key;

    exec(&mut h, "library.select", json!({"ids": [id.0], "active": id.0}));
    h.app.ui.view = ViewMode::Detail;
    assert!(h.step_until(T, |h| h.app.loupe_shown == Some((id, "render"))), "{:?}", h.app.loupe_shown);
    for _ in 0..30 {
        h.step();
    }
    assert_eq!(h.app.ui.status, "", "nothing about the missing file in the status line");
    assert!(h.app.ui.toast().is_none(), "no error notice: {:?}", h.app.ui.toasts);
    let e = h.request("engine.execute", json!({"command": "video.play", "params": {}}), T);
    assert_eq!(e["ok"], false, "{e}");
    assert!(e.to_string().contains("This video isn't on this device"), "{e}");

    lcc_engine::device_sync::testing::original_arrives(&mut h.app.session, id, &clip);
    assert!(h.step_until(T, |h| h.app.video_view.info(id).is_some_and(|i| i.full)), "the video's own frame");
    let r = h.request("ui.set", json!({"view": "photoGrid"}), T);
    assert_eq!(r["ok"], true, "{r}");
    assert!(h.step_until(T, |h| h.app.renderer.thumb(id).is_some_and(|t| t.key != standing_in)), "the cell's poster is the video's");
}
