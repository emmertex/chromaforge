//! Video commands against a mock backend (synthetic frames, scripted clock).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use lcc_catalog::{MediaKind, Op, Photo, PhotoId, Source};
use serde_json::{Value, json};

use super::{FrameImage, VideoBackend, VideoInfo};
use crate::Session;

struct Mock {
    frames: Mutex<Vec<f64>>,
    /// The session's activity stack, to see the task row while a frame decodes.
    activity: Mutex<Option<crate::activity::Activity>>,
    rows: Mutex<Vec<String>>,
}

impl VideoBackend for Mock {
    fn probe(&self, path: &Path) -> Result<VideoInfo, String> {
        if path.to_string_lossy().contains("broken") {
            return Err("not an MP4".into());
        }
        Ok(VideoInfo {
            duration: 10.0,
            fps_num: 25,
            fps_den: 1,
            width: 8,
            height: 6,
            codec: "h264".into(),
            has_audio: path.to_string_lossy().contains("sound"),
        })
    }
    fn can_play_audio(&self, path: &Path) -> bool {
        path.to_string_lossy().contains("sound")
    }
    /// A clip named `vfr` has frames at irregular times; any other is constant-rate (no list).
    fn frame_times(&self, path: &Path) -> Result<Arc<[f64]>, String> {
        if path.to_string_lossy().contains("vfr") { Ok(VFR_TIMES.into()) } else { Err("no frame list".into()) }
    }
    fn frame_at(&self, _: &Path, t: f64, _: Option<u32>) -> Result<FrameImage, String> {
        self.frames.lock().unwrap().push(t);
        if let Some(a) = self.activity.lock().unwrap().as_ref() {
            self.rows.lock().unwrap().extend(a.list().into_iter().map(|r| r.kind.to_string()));
        }
        let v = (t / 10.0) as f32;
        Ok(FrameImage::filled(8, 6, [v, 0.5, 1.0 - v]))
    }
}

/// The frames of the variable-rate test clip (`vfr.mp4`, 10 s, nominally 25 fps).
const VFR_TIMES: [f64; 6] = [0.0, 0.5, 0.6, 2.0, 2.04, 7.0];

/// A session with clip 900 (and photo 901) active, a mock backend and a clock the test sets (ms).
fn session(dir: &Path) -> (Session, Arc<AtomicU64>) {
    let mut s = Session::with_demo();
    let clip = dir.join("clip.mp4").to_string_lossy().to_string();
    // the mock never reads it, but the video commands refuse a clip that isn't on this device
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(&clip, []).unwrap();
    let mut p = Photo::new(PhotoId(900), Source::File { path: clip }, "clip.mp4", "MP4", 8, 6, "");
    p.kind = MediaKind::Video;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    let ph = Photo::new(PhotoId(901), Source::File { path: "still.jpg".into() }, "still.jpg", "JPEG", 8, 6, "");
    s.catalog.apply(Op::AddPhoto { photo: Box::new(ph) }).unwrap();
    let mock = Arc::new(Mock { frames: Mutex::new(Vec::new()), activity: Mutex::new(Some(s.activity.clone())), rows: Mutex::new(Vec::new()) });
    s.video.backend = Some(mock);
    let ms = Arc::new(AtomicU64::new(0));
    let m = ms.clone();
    s.video.clock = Box::new(move || m.load(Ordering::SeqCst) as f64 / 1000.0);
    select(&mut s, 900);
    // the tests look at the history of the clip's own changes, not at the selecting
    s.undo.clear();
    (s, ms)
}

fn select(s: &mut Session, id: u64) {
    s.execute("library.select", &json!({"ids": [id], "active": id})).unwrap();
}

/// The test's folder in Temp, removed when the returned guard is dropped: bind it for the whole test.
fn tmp(name: &str) -> lcc_testkit::TempDir {
    lcc_testkit::TempDir::new(&format!("lcc-video-{name}"))
}

fn run(s: &mut Session, id: &str, p: Value) -> Value {
    s.execute(id, &p).unwrap_or_else(|e| panic!("{id}: {e}"))
}

fn approx(a: &Value, b: f64) -> bool {
    (a.as_f64().unwrap() - b).abs() < 1e-9
}

#[test]
fn without_a_backend_video_commands_are_unavailable() {
    let dir = tmp("none");
    let (mut s, _) = session(&dir);
    s.video.backend = None;
    let e = s.execute("video.play", &json!({})).unwrap_err().to_string();
    assert!(e.contains("isn't available in this build"), "{e}");
}

#[test]
fn photos_that_arent_videos_are_refused() {
    let dir = tmp("photo");
    let (mut s, _) = session(&dir);
    select(&mut s, 901);
    for id in ["video.get", "video.play", "video.seek", "video.setTrim", "video.captureFrame"] {
        let e = s.execute(id, &json!({"time": 1, "in": 0, "out": 1})).unwrap_err().to_string();
        assert!(e.contains("isn't a video"), "{id}: {e}");
    }
}

#[test]
fn unreadable_clip_is_an_error() {
    let d = tmp("broken");
    let (mut s, _) = session(&d.join("broken"));
    let e = s.execute("video.get", &json!({})).unwrap_err().to_string();
    assert!(e.contains("can't read the video"), "{e}");
}

#[test]
fn play_pause_follow_the_clock_and_stop_at_the_end() {
    let dir = tmp("play");
    let (mut s, ms) = session(&dir);
    let g = run(&mut s, "video.get", json!({}));
    assert_eq!(g["playing"], false);
    assert!(approx(&g["current"], 0.0) && approx(&g["duration"], 10.0) && approx(&g["poster"], 1.0));
    run(&mut s, "video.play", json!({}));
    ms.store(2500, Ordering::SeqCst);
    let g = run(&mut s, "video.get", json!({}));
    assert!(g["playing"].as_bool().unwrap() && approx(&g["current"], 2.5), "{g}");
    let g = run(&mut s, "video.togglePlay", json!({}));
    assert_eq!(g["playing"], false);
    ms.store(4000, Ordering::SeqCst);
    assert!(approx(&run(&mut s, "video.get", json!({}))["current"], 2.5), "paused time doesn't move");
    run(&mut s, "video.togglePlay", json!({}));
    ms.store(60_000, Ordering::SeqCst);
    let g = run(&mut s, "video.get", json!({}));
    assert!(!g["playing"].as_bool().unwrap() && approx(&g["current"], 10.0), "stops at the end: {g}");
    // playing again at the end starts over
    run(&mut s, "video.play", json!({}));
    ms.store(61_000, Ordering::SeqCst);
    assert!(approx(&run(&mut s, "video.get", json!({}))["current"], 1.0));
}

#[test]
fn can_play_audio_needs_the_backend_and_a_sound_track() {
    let dir = tmp("mute");
    let (mut s, _) = session(&dir);
    assert_eq!(run(&mut s, "video.get", json!({}))["canPlayAudio"], false);
    let dir = tmp("sound");
    let (mut s, _) = session(&dir);
    let g = run(&mut s, "video.get", json!({}));
    assert_eq!((g["hasAudio"].clone(), g["canPlayAudio"].clone()), (json!(true), json!(true)));
}

#[test]
fn playback_can_follow_an_audio_device_clock() {
    let dir = tmp("audioclock");
    let (mut s, ms) = session(&dir);
    ms.store(3000, Ordering::SeqCst);
    run(&mut s, "video.play", json!({}));
    let audio = lcc_audio_out::AudioClock::new(48_000);
    s.video.follow_audio_clock(audio.clone());
    // the system clock no longer drives the position; the device's frames do, without a jump
    ms.store(9000, Ordering::SeqCst);
    assert!(approx(&run(&mut s, "video.get", json!({}))["current"], 0.0));
    audio.advance(72_000);
    assert!(approx(&run(&mut s, "video.get", json!({}))["current"], 1.5));
    s.video.follow_system_clock();
    let c = run(&mut s, "video.get", json!({}))["current"].as_f64().unwrap();
    assert!((c - 1.5).abs() < 0.05, "{c}");
}

#[test]
fn playback_respects_the_trim_and_loops() {
    let dir = tmp("trim");
    let (mut s, ms) = session(&dir);
    run(&mut s, "video.setTrim", json!({"in": 2, "out": 4}));
    let g = run(&mut s, "video.get", json!({}));
    assert!(approx(&g["current"], 2.0) && approx(&g["trimIn"], 2.0) && approx(&g["trimOut"], 4.0), "{g}");
    run(&mut s, "video.play", json!({}));
    ms.store(5000, Ordering::SeqCst);
    let g = run(&mut s, "video.get", json!({}));
    assert!(!g["playing"].as_bool().unwrap() && approx(&g["current"], 4.0), "{g}");
    run(&mut s, "video.play", json!({"loop": true}));
    ms.store(5000 + 2500, Ordering::SeqCst);
    let g = run(&mut s, "video.get", json!({}));
    assert!(g["playing"].as_bool().unwrap() && approx(&g["current"], 2.5), "loops: {g}");
    // seeks are clamped into the trim
    run(&mut s, "video.pause", json!({}));
    assert!(approx(&run(&mut s, "video.seek", json!({"time": 9}))["current"], 4.0));
    assert!(approx(&run(&mut s, "video.seek", json!({"time": -5}))["current"], 2.0));
}

#[test]
fn seek_snaps_and_steps_move_whole_frames() {
    let dir = tmp("step");
    let (mut s, _) = session(&dir);
    let g = run(&mut s, "video.seek", json!({"time": 1.019}));
    assert!(approx(&g["current"], 1.0) && g["frame"] == 25.0, "{g}");
    let g = run(&mut s, "video.stepFrame", json!({"delta": 3}));
    assert!(approx(&g["current"], 28.0 / 25.0) && g["frame"] == 28.0, "{g}");
    let g = run(&mut s, "video.stepFrame", json!({}));
    assert_eq!(g["frame"], 29.0);
    for _ in 0..29 {
        run(&mut s, "video.stepFrame", json!({"delta": -1}));
    }
    assert_eq!(run(&mut s, "video.get", json!({}))["frame"], 0.0);
    // stepping past either end stops at it
    assert!(approx(&run(&mut s, "video.stepFrame", json!({"delta": -5}))["current"], 0.0));
    assert!(approx(&run(&mut s, "video.stepFrame", json!({"delta": 1_000_000}))["current"], 10.0));
    // stepping pauses
    run(&mut s, "video.seek", json!({"time": 1}));
    run(&mut s, "video.play", json!({}));
    assert_eq!(run(&mut s, "video.stepFrame", json!({}))["playing"], false);
}

#[test]
fn hostile_params_are_errors_not_panics() {
    let dir = tmp("hostile");
    let (mut s, _) = session(&dir);
    for (id, p) in [
        ("video.seek", json!({})),
        ("video.seek", json!({"time": "soon"})),
        ("video.stepFrame", json!({"delta": 1.5})),
        ("video.stepFrame", json!({"delta": i64::MAX})),
        ("video.stepFrame", json!({"delta": i64::MIN})),
        ("video.setTrim", json!({"in": 5, "out": 5})),
        ("video.setTrim", json!({"in": 6, "out": 2})),
        ("video.setTrim", json!({"in": -1, "out": 2})),
        ("video.setTrim", json!({"in": 0, "out": 1e300})),
        ("video.setTrim", json!({"out": 3})),
        ("video.setPoster", json!({"time": 11})),
        ("video.setPoster", json!({})),
        ("video.captureFrame", json!({"time": -0.5})),
        ("video.captureFrame", json!({"time": 1e308})),
    ] {
        assert!(s.execute(id, &p).is_err(), "{id} {p}");
    }
    assert!(s.undo.is_empty(), "no failed call left a history step");
    // a huge seek is clamped, not refused
    assert!(approx(&run(&mut s, "video.seek", json!({"time": 1e308}))["current"], 10.0));
}

#[test]
fn trim_and_poster_undo_and_redo() {
    let dir = tmp("undo");
    let (mut s, _) = session(&dir);
    run(&mut s, "video.setTrim", json!({"in": 1, "out": 9}));
    run(&mut s, "video.setPoster", json!({"time": 3.01}));
    let g = run(&mut s, "video.get", json!({}));
    assert!(approx(&g["poster"], 3.0) && g["posterSet"] == true && g["trimmed"] == true, "{g}");
    assert_eq!(s.undo.len(), 2);
    s.execute("edit.undo", &json!({})).unwrap();
    let g = run(&mut s, "video.get", json!({}));
    assert!(g["posterSet"] == false && approx(&g["poster"], 1.0) && approx(&g["trimIn"], 1.0), "{g}");
    s.execute("edit.undo", &json!({})).unwrap();
    let g = run(&mut s, "video.get", json!({}));
    assert!(approx(&g["trimIn"], 0.0) && approx(&g["trimOut"], 10.0) && g["trimmed"] == false, "{g}");
    s.execute("edit.redo", &json!({})).unwrap();
    s.execute("edit.redo", &json!({})).unwrap();
    let g = run(&mut s, "video.get", json!({}));
    assert!(approx(&g["trimIn"], 1.0) && approx(&g["trimOut"], 9.0) && approx(&g["poster"], 3.0), "{g}");
    // reset trim is one undoable step; resetting an untrimmed clip adds none
    run(&mut s, "video.resetTrim", json!({}));
    assert_eq!(run(&mut s, "video.get", json!({}))["trimmed"], false);
    let n = s.undo.len();
    run(&mut s, "video.resetTrim", json!({}));
    assert_eq!(s.undo.len(), n);
    s.execute("edit.undo", &json!({})).unwrap();
    assert!(approx(&run(&mut s, "video.get", json!({}))["trimIn"], 1.0));
}

#[test]
fn switching_clips_resets_the_player() {
    let dir = tmp("switch");
    let (mut s, _) = session(&dir);
    run(&mut s, "video.seek", json!({"time": 5}));
    select(&mut s, 901);
    select(&mut s, 900);
    // the same clip keeps its place
    assert!(approx(&run(&mut s, "video.get", json!({}))["current"], 5.0));
    s.video.player.photo = Some(PhotoId(12345));
    assert!(approx(&run(&mut s, "video.get", json!({}))["current"], 0.0));
}

#[test]
fn capture_frame_writes_a_jpeg_imports_and_stacks_it() {
    let d = tmp("capture");
    let (mut s, _) = session(&d);
    let mock = Arc::new(Mock { frames: Mutex::new(Vec::new()), activity: Mutex::new(Some(s.activity.clone())), rows: Mutex::new(Vec::new()) });
    s.video.backend = Some(mock.clone());
    let r = run(&mut s, "video.captureFrame", json!({"time": 2.0}));
    assert_eq!(*mock.rows.lock().unwrap(), ["video.captureFrame"], "the capture shows in the activity stack");
    assert_eq!(*mock.frames.lock().unwrap(), [2.0]);
    let path = r["path"].as_str().unwrap().to_string();
    assert!(path.ends_with("clip-0m02s000.jpg"), "{path}");
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "a JPEG");
    let id = PhotoId(r["id"].as_u64().unwrap());
    assert!(s.catalog.photo(id).is_some());
    let st = s.catalog.stack_of(id).expect("stacked");
    assert!(st.photos.contains(&PhotoId(900)) && st.top() == Some(PhotoId(900)));
    assert_eq!(s.undo.last().map(|e| e.label.as_str()), Some("Capture Frame"));
    assert!(s.activity.list().is_empty(), "the task row is gone when done");
    // a second capture at the same time never overwrites
    select(&mut s, 900);
    let r2 = run(&mut s, "video.captureFrame", json!({"time": 2.0}));
    assert_ne!(r2["path"], r["path"]);
    let _ = std::fs::remove_dir_all(&d);
}

// Feature: Capture Frame keeps the clip's crop, as the loupe and export show it.
#[test]
fn capture_frame_is_cropped() {
    let d = tmp("capture-crop");
    let (mut s, _) = session(&d);
    run(&mut s, "crop.set", json!({"rect": [0.0, 0.0, 0.5, 1.0]}));
    let r = run(&mut s, "video.captureFrame", json!({"time": 2.0}));
    let img = lcc_codecs::decode(&std::fs::read(r["path"].as_str().unwrap()).unwrap(), Default::default()).unwrap().to_srgb8();
    assert_eq!((img.width, img.height), (4, 6), "the left half of the 8×6 frame");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn capture_frame_bakes_the_clip_grade() {
    let mean = |path: &str| {
        let img = lcc_codecs::decode(&std::fs::read(path).unwrap(), Default::default()).unwrap().to_srgb8();
        img.data.iter().map(|p| p[..3].iter().map(|&c| c as f64).sum::<f64>()).sum::<f64>() / img.data.len() as f64
    };
    let d = tmp("capture-grade");
    let (mut s, _) = session(&d);
    let plain = run(&mut s, "video.captureFrame", json!({"time": 2.0}));
    let plain_mean = mean(plain["path"].as_str().unwrap());
    let mut dev = (*s.catalog.photo(PhotoId(900)).unwrap().develop).clone();
    dev.light.exposure = 1.0;
    s.catalog.apply(Op::SetDevelop { id: PhotoId(900), settings: std::sync::Arc::new(dev), label: "Exposure".into(), edited: None }).unwrap();
    select(&mut s, 900);
    let graded = run(&mut s, "video.captureFrame", json!({"time": 2.0}));
    let graded_mean = mean(graded["path"].as_str().unwrap());
    assert!(graded_mean > plain_mean + 10.0, "{graded_mean} vs {plain_mean}");
    let new = s.catalog.photo(PhotoId(graded["id"].as_u64().unwrap())).unwrap();
    assert!(!new.is_edited(), "the grade is baked, the still starts at defaults");
    let _ = std::fs::remove_dir_all(&d);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn the_native_backend_reports_a_garbage_clip_as_an_error() {
    let d = tmp("native");
    let (mut s, _) = session(&d);
    std::fs::write(d.join("clip.mp4"), b"not really a movie").unwrap();
    s.video = super::VideoState::default();
    assert!(s.video.backend.is_some(), "native builds decode with lcc-video");
    let e = s.execute("video.get", &json!({})).unwrap_err().to_string();
    assert!(e.contains("can't read the video"), "{e}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn photo_only_tools_are_disabled_for_a_clip() {
    let dir = tmp("gating");
    let (mut s, _) = session(&dir);
    for id in ["mask.add", "spot.add", "redeye.add", "denoise.queue"] {
        let info = crate::cmd::find_command(id).unwrap().info(&s);
        assert!(!info.enabled && info.disabled_reason.as_deref() == Some(crate::cmd::NOT_FOR_VIDEO), "{id}: {info:?}");
        let e = s.execute(id, &json!({})).unwrap_err().to_string();
        assert!(e.contains(crate::cmd::NOT_FOR_VIDEO), "{id}: {e}");
    }
    assert!(crate::cmd::find_command("develop.set").unwrap().info(&s).enabled);
    // a clip can be cropped
    assert!(crate::cmd::find_command("crop.set").unwrap().info(&s).enabled);
    select(&mut s, 901);
    assert!(crate::cmd::find_command("crop.set").unwrap().info(&s).disabled_reason.is_none_or(|r| r != crate::cmd::NOT_FOR_VIDEO));
}

#[test]
fn photo_only_tools_naming_a_clip_by_ids_are_refused_with_a_still_active() {
    let dir = tmp("gating-ids");
    let (mut s, _) = session(&dir);
    select(&mut s, 901);
    let e = s.execute("denoise.queue", &json!({"ids": [901, 900]})).unwrap_err().to_string();
    assert!(e.contains(crate::cmd::NOT_FOR_VIDEO) && e.contains("900"), "{e}");
    let ok = s.execute("denoise.queue", &json!({"ids": [901]}));
    assert!(ok.as_ref().err().is_none_or(|e| !e.to_string().contains(crate::cmd::NOT_FOR_VIDEO)), "{ok:?}");
    // a grading command still takes the clip
    assert!(s.execute("develop.set", &json!({"ids": [900], "values": {"light.exposure": 0.5}})).is_ok());
}

// Feature: a clip keeps its crop (posters, thumbnails and stored settings), unlike photo-only controls.
#[test]
fn a_clip_keeps_its_crop() {
    let dir = tmp("crop");
    let (mut s, _) = session(&dir);
    s.execute("crop.set", &json!({"rect": [0.1, 0.2, 0.7, 0.8]})).unwrap();
    let d = s.develop_of(PhotoId(900)).unwrap();
    assert!((d.crop.geometry.rect.x0 - 0.1).abs() < 1e-6, "{:?}", d.crop.geometry);
    assert!(lcc_pipeline::grade::video_is_framed(&d));
    assert_eq!(lcc_pipeline::grade::video_develop(&d).crop, d.crop);
    // the grade itself never sees the crop
    assert_eq!(lcc_pipeline::grade::video_settings(&d).crop, lcc_develop::DevelopSettings::default().crop);
}

// Feature (7.11): a clip takes lens corrections, Upright and Transform (stored, applied to every frame).
#[test]
fn a_clip_keeps_lens_corrections_upright_and_transform() {
    let dir = tmp("lens");
    let (mut s, _) = session(&dir);
    s.execute("develop.set", &json!({"values": {"optics.distortion": 20.0, "geometry.vertical": -15.0}})).unwrap();
    let d = s.develop_of(PhotoId(900)).unwrap();
    assert_eq!((d.optics.distortion, d.geometry.vertical), (20.0, -15.0), "kept on the clip");
    assert!(lcc_pipeline::grade::video_is_framed(&d));
    // Capture Frame carries the transform: still decodable and the frame's size
    let r = run(&mut s, "video.captureFrame", json!({"time": 2.0}));
    let img = lcc_codecs::decode(&std::fs::read(r["path"].as_str().unwrap()).unwrap(), Default::default()).unwrap().to_srgb8();
    assert!(img.width > 0 && img.height > 0);
}

#[test]
fn presets_paste_and_sync_keep_only_video_controls() {
    let dir = tmp("gating-preset");
    let (mut s, _) = session(&dir);
    let clip = PhotoId(900);
    let mut d = lcc_develop::DevelopSettings::default();
    d.light.exposure = 1.0;
    d.effects.clarity = 40.0;
    d.detail.sharpen_amount = 80.0;
    s.presets.push(lcc_develop::Preset::from_settings("user.t", "T", "User", &d, &lcc_develop::SettingsGroup::default_copy()));
    s.execute("preset.apply", &json!({"id": "user.t"})).unwrap();
    let got = s.develop_of(clip).unwrap();
    assert_eq!(got.light.exposure, 1.0);
    assert_eq!(got.effects.clarity, 0.0);
    // paste from a still and sync from it drop the photo-only controls the same way
    select(&mut s, 901);
    s.execute("develop.merge", &json!({"settings": {"light": {"contrast": 30.0}, "effects": {"clarity": 25.0}}})).unwrap();
    s.execute("develop.copy", &json!({})).unwrap();
    select(&mut s, 900);
    s.execute("develop.paste", &json!({})).unwrap();
    let got = s.develop_of(clip).unwrap();
    assert_eq!((got.light.contrast, got.effects.clarity), (30.0, 0.0));
    s.execute("library.select", &json!({"ids": [901, 900], "active": 901})).unwrap();
    s.execute("develop.sync", &json!({})).unwrap();
    assert_eq!(s.develop_of(clip).unwrap().effects.clarity, 0.0);
    assert_eq!(s.develop_of(PhotoId(901)).unwrap().effects.clarity, 25.0);
}

#[test]
fn a_variable_rate_clip_steps_and_snaps_by_its_own_frames() {
    let dir = tmp("variable-rate");
    let (mut s, _) = session(&dir);
    let clip = dir.join("vfr.mp4").to_string_lossy().to_string();
    std::fs::write(&clip, []).unwrap();
    let mut p = Photo::new(PhotoId(902), Source::File { path: clip }, "vfr.mp4", "MP4", 8, 6, "");
    p.kind = MediaKind::Video;
    s.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    select(&mut s, 902);
    let at = |v: &Value| v["current"].as_f64().unwrap();
    // a seek lands on the start of the frame shown there; at 25 fps 0.55 would be 0.52 and 2.03 would be 2.0
    for (ask, frame_at, index) in [(0.55, 0.5, 1.0), (0.6, 0.6, 2.0), (1.99, 0.6, 2.0), (2.03, 2.0, 3.0), (2.04, 2.04, 4.0), (9.0, 7.0, 5.0)] {
        let v = run(&mut s, "video.seek", json!({"time": ask}));
        assert!(approx(&v["current"], frame_at), "seek {ask}: {v}");
        assert_eq!(v["frame"].as_f64(), Some(index), "seek {ask}: {v}");
    }
    // stepping moves from frame to frame, over the gaps, and stops at both ends
    run(&mut s, "video.seek", json!({"time": 0.0}));
    let mut seen = vec![0.0];
    for _ in 0..7 {
        seen.push(at(&run(&mut s, "video.stepFrame", json!({}))));
    }
    assert_eq!(seen, [0.0, 0.5, 0.6, 2.0, 2.04, 7.0, 7.0, 7.0]);
    assert_eq!(at(&run(&mut s, "video.stepFrame", json!({"delta": -2}))), 2.0);
    assert_eq!(at(&run(&mut s, "video.stepFrame", json!({"delta": -100}))), 0.0);
    assert_eq!(at(&run(&mut s, "video.stepFrame", json!({"delta": 3}))), 2.0);
    // the poster snaps to a frame of the list too
    run(&mut s, "video.setPoster", json!({"time": 0.55}));
    assert_eq!(s.catalog.photo(PhotoId(902)).unwrap().video.as_ref().unwrap().poster_time, Some(0.5));
    // a clip without a list keeps stepping at its constant rate (900: 25 fps)
    select(&mut s, 900);
    run(&mut s, "video.seek", json!({"time": 0.55}));
    let v = run(&mut s, "video.stepFrame", json!({}));
    assert!(approx(&v["current"], 0.56), "{v}");
}

#[test]
fn frame_grids_are_total_over_hostile_input() {
    use super::player::Grid;
    let times: std::sync::Arc<[f64]> = std::sync::Arc::from(vec![0.5, 1.0]);
    for g in [
        Grid::Rate(25.0),
        Grid::Rate(0.0),
        Grid::Rate(f64::NAN),
        Grid::Rate(-1.0),
        Grid::Rate(f64::INFINITY),
        Grid::Times(times),
        Grid::Times(Vec::new().into()),
    ] {
        for t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0, 0.0, 0.7, 1e300, f64::MAX] {
            let _ = (g.snap(t), g.index(t), g.known());
        }
        for i in [i64::MIN, -1, 0, 1, 5, i64::MAX] {
            let _ = g.time_of(i);
        }
    }
    // before the first frame of a list nothing snaps; an empty list is the constant rate
    let g = Grid::new(Some(vec![0.5, 1.0].into()), 25.0);
    assert_eq!((g.snap(0.2), g.snap(0.5), g.snap(0.99), g.snap(5.0)), (0.2, 0.5, 0.5, 1.0));
    assert_eq!(Grid::new(Some(Vec::new().into()), 25.0), Grid::Rate(25.0));
    // the rate grid at its boundary: frame n at n / fps, a hair of tolerance below it
    let g = Grid::Rate(25.0);
    assert_eq!((g.index(0.04), g.index(0.04 - 1e-9), g.index(0.0399)), (1, 1, 0));
}

/// Looking at a clip while an import is not over records nothing on it: it would count as changed by the user.
#[test]
fn video_facts_are_not_recorded_while_an_import_is_not_finished() {
    let dir = tmp("import-unfinished");
    let (mut s, _) = session(&dir);
    let facts = |s: &Session| s.catalog.photo(PhotoId(900)).unwrap().video.clone();
    s.catalog.apply(Op::SetVideoMeta { id: PhotoId(900), meta: None }).unwrap();
    s.catalog.apply(crate::tests_import_ops::chunk()).unwrap();
    let read = crate::video::adapter::meta(&mut s, PhotoId(900)).unwrap();
    assert!(read.duration > 0.0, "the clip can be looked at");
    assert_eq!(facts(&s), None);
}
