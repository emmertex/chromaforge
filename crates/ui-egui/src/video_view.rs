use std::sync::mpsc::{Receiver, TryRecvError};

use lcc_catalog::PhotoId;
use lcc_engine::video::playback::{AudioPlayback, FramePixels, Playback, ShownFrame, spawn_still};
use serde_json::json;

use crate::LccApp;
use crate::video_ui::VideoUiState;

const RESYNC_SECS: f64 = 0.5;

#[derive(Default)]
pub struct VideoView {
    playback: Option<(PhotoId, Playback)>,

    audio: Option<AudioPlayback>,

    shown: Option<Shown>,

    still: Option<(StillKey, Receiver<Result<ShownFrame, String>>)>,

    failed: Option<StillKey>,

    gpu_failed: bool,
}

enum Tex {
    Egui(egui::TextureHandle),
    Gpu(egui::TextureId, [usize; 2]),
}

impl Tex {
    fn id(&self) -> egui::TextureId {
        match self {
            Tex::Egui(t) => t.id(),
            Tex::Gpu(id, _) => *id,
        }
    }
    fn size(&self) -> [usize; 2] {
        match self {
            Tex::Egui(t) => t.size(),
            Tex::Gpu(_, s) => *s,
        }
    }
}

struct Shown {
    photo: PhotoId,
    time: f64,
    full: bool,
    key: Option<StillKey>,
    tex: Tex,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct StillKey {
    photo: PhotoId,

    t_us: i64,
    look: u64,
    side: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoFrameInfo {
    pub time: f64,
    pub full: bool,
    pub playing: bool,

    pub gpu: bool,
}

impl VideoView {
    pub fn info(&self, id: PhotoId) -> Option<VideoFrameInfo> {
        let s = self.shown.as_ref().filter(|s| s.photo == id)?;
        Some(VideoFrameInfo {
            time: s.time,
            full: s.full,
            playing: self.playback.as_ref().is_some_and(|(p, _)| *p == id),
            gpu: matches!(s.tex, Tex::Gpu(..)),
        })
    }

    pub fn texture_id(&self, id: PhotoId) -> Option<egui::TextureId> {
        self.shown.as_ref().filter(|s| s.photo == id).map(|s| s.tex.id())
    }
}

pub fn stop(app: &mut LccApp) {
    app.video_view.playback = None;
    app.video_view.still = None;
    if app.video_view.audio.take().is_some() {
        app.session.video.follow_system_clock();
    }
}

fn upload(ctx: &egui::Context, f: &ShownFrame) -> Tex {
    Tex::Egui(ctx.load_texture("video-frame", crate::render::color_image(&f.pixels.graded()), egui::TextureOptions::LINEAR))
}

fn show(app: &mut LccApp, ctx: &egui::Context, f: &ShownFrame) -> Tex {
    if let FramePixels::Linear { image, lut, key } = &f.pixels
        && let Some(g) = app.services.video_gpu.as_mut()
        && !app.video_view.gpu_failed
    {
        match g.grade(image, *key, lut) {
            Ok((id, size)) => return Tex::Gpu(id, size),
            Err(e) => {
                log::warn!("video playback: GPU grade failed, grading on the CPU: {e}");
                app.video_view.gpu_failed = true;
            }
        }
    }
    upload(ctx, f)
}

pub fn update(app: &mut LccApp, ctx: &egui::Context, id: PhotoId, state: &VideoUiState, side: u32) -> Option<(egui::TextureId, [usize; 2])> {
    let develop = app.session.catalog.photo(id).map(|p| (*p.develop).clone()).unwrap_or_default();
    let look = lcc_pipeline::grade::video_settings(&develop).hash64();
    let backend = app.session.video.backend.clone();
    let path = lcc_engine::video::adapter::clip_path(&app.session, id).ok();
    let (Some(backend), Some(path)) = (backend, path) else {
        stop(app);
        return None;
    };
    // a clip that is not on this device keeps its poster: there is nothing to decode, and nothing to report
    if app.session.video_not_here(id) {
        stop(app);
        return None;
    }
    let fps = if state.fps > 0.0 { state.fps } else { 30.0 };
    let slack = 0.5 / fps;
    if state.playing {
        app.video_view.still = None;

        let shown_t = app.video_view.shown.as_ref().filter(|s| s.photo == id && !s.full).map(|s| s.time);
        let next_t = app.video_view.playback.as_ref().and_then(|(_, p)| p.next_time());
        let started = app.video_view.playback.as_ref().filter(|(p, _)| *p == id).map(|(_, p)| p.start);
        let off = |t: f64| state.current < t - RESYNC_SECS || state.current > t + RESYNC_SECS;
        let drifted = match (next_t, shown_t) {
            (Some(n), _) => state.current < n - RESYNC_SECS - 1.0 / fps || state.current > n + RESYNC_SECS,

            (None, Some(s)) => off(s) && started.is_none_or(off),
            (None, None) => false,
        };
        let gpu = app.services.video_gpu.is_some() && app.ui.settings.gpu && !app.video_view.gpu_failed;
        let same = app.video_view.playback.as_ref().is_some_and(|(p, pb)| *p == id && pb.path == path && pb.linear == gpu);
        if !same || drifted {
            app.video_view.playback = None;

            if app.video_view.audio.take().is_some() {
                app.session.video.follow_system_clock();
            }
            if backend.can_play_audio(&path) {
                match AudioPlayback::start(path.clone(), state.current) {
                    Ok((a, clock)) => {
                        app.session.video.follow_audio_clock(clock);
                        app.video_view.audio = Some(a);
                    }
                    Err(e) => log::warn!("video sound: {e}"),
                }
            }
            let max = side.min(lcc_engine::video::playback::PLAY_MAX_SIDE);
            let started = if gpu {
                Playback::start_linear(backend, path, state.current, max, &develop)
            } else {
                Playback::start(backend, path, state.current, max, &develop)
            };
            match started {
                Ok(p) => app.video_view.playback = Some((id, p)),
                Err(e) => return fail(app, ctx, e),
            }
        }
        let (_, pb) = app.video_view.playback.as_mut()?;
        pb.set_settings(&develop);
        pb.set_target(state.current);
        let polled = pb.poll(state.current, slack);
        if let Some(e) = polled.error {
            return fail(app, ctx, e);
        }
        if let Some(f) = polled.frame {
            let tex = show(app, ctx, &f);
            app.video_view.shown = Some(Shown { photo: id, time: f.time, full: false, key: None, tex });
        }

        ctx.request_repaint();
    } else {
        app.video_view.playback = None;
        if app.video_view.audio.take().is_some() {
            app.session.video.follow_system_clock();
        }
        let snapped = lcc_engine::video::player::snap(state.current, fps);
        let key = StillKey { photo: id, t_us: (snapped * 1e6).round() as i64, look, side: side.clamp(64, 3840) };
        let have = app.video_view.shown.as_ref().is_some_and(|s| s.key == Some(key));
        let pending = app.video_view.still.as_ref().is_some_and(|(k, _)| *k == key);
        if !have && !pending && app.video_view.failed != Some(key) {
            let rx = spawn_still(backend, path, snapped, key.side, &develop);
            app.video_view.still = Some((key, rx));
        }
        if let Some((k, rx)) = app.video_view.still.as_ref() {
            let k = *k;
            match rx.try_recv() {
                Ok(Ok(f)) => {
                    let tex = upload(ctx, &f);
                    app.video_view.shown = Some(Shown { photo: id, time: f.time, full: true, key: Some(k), tex });
                    app.video_view.still = None;
                }
                Ok(Err(e)) => {
                    app.video_view.still = None;
                    app.video_view.failed = Some(k);
                    // (a file not known to be missing when the still was asked for: the poster stays, without a notice)
                    if lcc_engine::video::adapter::clip_path(&app.session, id).is_ok_and(|p| !matches!(p.try_exists(), Ok(false))) {
                        app.toast_error(ctx, e);
                    }
                }
                Err(TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(15)),
                Err(TryRecvError::Disconnected) => app.video_view.still = None,
            }
        }
    }
    app.video_view.shown.as_ref().filter(|s| s.photo == id).map(|s| (s.tex.id(), s.tex.size()))
}

fn fail(app: &mut LccApp, ctx: &egui::Context, e: String) -> Option<(egui::TextureId, [usize; 2])> {
    log::warn!("video playback: {e}");
    app.video_view.playback = None;
    if app.video_view.audio.take().is_some() {
        app.session.video.follow_system_clock();
    }
    let _ = app.session.execute("video.pause", &json!({}));
    app.toast_error(ctx, format!("{}: {e}", crate::i18n::tr("Playback stopped")));
    app.video_view.shown.as_ref().map(|s| (s.tex.id(), s.tex.size()))
}

#[cfg(test)]
#[path = "tests_video_view.rs"]
mod tests;
