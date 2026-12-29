//! Decode-ahead playback worker ([`Playback`]) and paused still-frame renderer ([`spawn_still`]).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_develop::DevelopSettings;
use lcc_pipeline::Quality;
use lcc_pipeline::grade::{GradeLut, grade_frame, video_settings};
use lcc_raster::{Rgb32f, Rgba8};

use super::VideoBackend;
use super::audio_feed::{Feeder, Piece};

pub const QUEUE: usize = 8;
pub const PLAY_MAX_SIDE: u32 = 960;

#[derive(Clone, Debug)]
pub enum FramePixels {
    Graded(Arc<Rgba8>),
    /// Ungraded linear RGB + LUT (`key` identifies the baked LUT).
    Linear {
        image: Arc<Rgb32f>,
        lut: Arc<GradeLut>,
        key: u64,
    },
}

impl FramePixels {
    pub fn graded(&self) -> Arc<Rgba8> {
        match self {
            FramePixels::Graded(g) => g.clone(),
            FramePixels::Linear { image, lut, .. } => Arc::new(lut.apply(image, Quality::Full)),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ShownFrame {
    pub time: f64,
    pub pixels: FramePixels,
    /// True when rendered by the full pipeline (paused) rather than playback LUT.
    pub full: bool,
}

enum Msg {
    Frame(ShownFrame),
    End,
    Error(String),
}

#[derive(Debug, Default)]
pub struct Poll {
    pub frame: Option<ShownFrame>,
    pub ended: bool,
    pub error: Option<String>,
}

struct Shared {
    settings: Mutex<(u64, DevelopSettings)>,
    target: Mutex<f64>,
    stop: AtomicBool,
}

/// Decode-ahead worker; dropping stops it.
pub struct Playback {
    rx: Receiver<Msg>,
    shared: Arc<Shared>,
    ahead: Option<ShownFrame>,
    pub start: f64,
    pub path: PathBuf,
    ended: bool,
    pub linear: bool,
}

impl std::fmt::Debug for Playback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Playback").field("path", &self.path).field("start", &self.start).finish()
    }
}

fn settings_key(d: &DevelopSettings) -> u64 {
    video_settings(d).hash64()
}

impl Playback {
    pub fn start(backend: Arc<dyn VideoBackend>, path: PathBuf, start: f64, max_side: u32, develop: &DevelopSettings) -> Result<Playback, String> {
        Playback::start_mode(backend, path, start, max_side, develop, false)
    }

    /// Like [`Playback::start`], but emits [`FramePixels::Linear`] for GPU grading.
    pub fn start_linear(
        backend: Arc<dyn VideoBackend>,
        path: PathBuf,
        start: f64,
        max_side: u32,
        develop: &DevelopSettings,
    ) -> Result<Playback, String> {
        Playback::start_mode(backend, path, start, max_side, develop, true)
    }

    fn start_mode(
        backend: Arc<dyn VideoBackend>,
        path: PathBuf,
        start: f64,
        max_side: u32,
        develop: &DevelopSettings,
        linear: bool,
    ) -> Result<Playback, String> {
        let shared = Arc::new(Shared {
            settings: Mutex::new((settings_key(develop), develop.clone())),
            target: Mutex::new(start),
            stop: AtomicBool::new(false),
        });
        let (tx, rx) = sync_channel(QUEUE);
        let (sh, p) = (shared.clone(), path.clone());
        let side = max_side.clamp(16, PLAY_MAX_SIDE);
        std::thread::Builder::new()
            .name("video-playback".into())
            .spawn(move || worker(backend, p, start, side, linear, sh, tx))
            .map_err(|e| format!("can't start video playback: {e}"))?;
        Ok(Playback { rx, shared, ahead: None, start, path, ended: false, linear })
    }

    pub fn set_settings(&self, develop: &DevelopSettings) {
        let key = settings_key(develop);
        let mut g = self.shared.settings.lock().unwrap_or_else(PoisonError::into_inner);
        if g.0 != key {
            *g = (key, develop.clone());
        }
    }

    /// Playhead hint: frames further behind than one interval are skipped before grading.
    pub fn set_target(&self, t: f64) {
        *self.shared.target.lock().unwrap_or_else(PoisonError::into_inner) = t;
    }

    /// Returns the newest frame due at or before `now + slack`.
    pub fn poll(&mut self, now: f64, slack: f64) -> Poll {
        let mut out = Poll::default();
        loop {
            if let Some(f) = self.ahead.take() {
                if f.time <= now + slack {
                    out.frame = Some(f);
                } else {
                    self.ahead = Some(f);
                    break;
                }
            }
            match self.rx.try_recv() {
                Ok(Msg::Frame(f)) => self.ahead = Some(f),
                Ok(Msg::End) => {
                    self.ended = true;
                }
                Ok(Msg::Error(e)) => {
                    out.error = Some(e);
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.ended {
                        out.error = Some("video playback stopped unexpectedly".into());
                        self.ended = true;
                    }
                    break;
                }
            }
        }
        out.ended = self.ended && self.ahead.is_none();
        out
    }

    pub fn next_time(&self) -> Option<f64> {
        self.ahead.as_ref().map(|f| f.time)
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
    }
}

fn worker(backend: Arc<dyn VideoBackend>, path: PathBuf, start: f64, side: u32, linear: bool, sh: Arc<Shared>, tx: SyncSender<Msg>) {
    let fail = |tx: &SyncSender<Msg>, e: String| {
        log::warn!("video playback of {}: {e}", path.display());
        let _ = tx.send(Msg::Error(e));
    };
    let frames = match backend.frames_from(&path, start, Some(side)) {
        Ok(f) => f,
        Err(e) => return fail(&tx, e),
    };
    let mut baked: Option<(u64, Arc<GradeLut>)> = None;
    let mut last: Option<f64> = None;
    for item in frames {
        if sh.stop.load(Ordering::Relaxed) {
            return;
        }
        let (time, img) = match item {
            Ok(f) => f,
            Err(e) => return fail(&tx, e),
        };
        // late: a frame further behind the playhead than one frame interval isn't worth grading
        let target = *sh.target.lock().unwrap_or_else(PoisonError::into_inner);
        let interval = last.map(|l| (time - l).abs()).filter(|d| *d > 0.0).unwrap_or(1.0 / 30.0);
        last = Some(time);
        if time + interval < target {
            continue;
        }
        let (key, develop) = sh.settings.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if baked.as_ref().is_none_or(|(k, _)| *k != key) {
            match GradeLut::bake(&video_settings(&develop)) {
                Ok(l) => baked = Some((key, Arc::new(l))),
                Err(e) => return fail(&tx, format!("can't grade the clip: {e}")),
            }
        }
        let Some((key, lut)) = baked.as_ref() else { return };
        let pixels = if linear {
            FramePixels::Linear { image: Arc::new(img), lut: lut.clone(), key: *key }
        } else {
            FramePixels::Graded(Arc::new(lut.apply(&img, Quality::Full)))
        };
        if tx.send(Msg::Frame(ShownFrame { time, pixels, full: false })).is_err() {
            return;
        }
    }
    let _ = tx.send(Msg::End);
}

/// Renders a single full-quality graded frame at `t` on a background thread.
pub fn spawn_still(
    backend: Arc<dyn VideoBackend>,
    path: PathBuf,
    t: f64,
    max_side: u32,
    develop: &DevelopSettings,
) -> Receiver<Result<ShownFrame, String>> {
    let (tx, rx) = sync_channel(1);
    let develop = develop.clone();
    let tx2 = tx.clone();
    let spawned = std::thread::Builder::new().name("video-still".into()).spawn(move || {
        let r = backend.frame_at(&path, t, Some(max_side.max(16))).map(|img| ShownFrame {
            time: t,
            pixels: FramePixels::Graded(Arc::new(grade_frame(&img, &video_settings(&develop), Quality::Full))),
            full: true,
        });
        if let Err(e) = &r {
            log::warn!("video frame of {} at {t:.3} s: {e}", path.display());
        }
        let _ = tx.send(r);
    });
    if let Err(e) = spawned {
        let _ = tx2.send(Err(format!("can't render the video frame: {e}")));
    }
    rx
}

const AUDIO_AHEAD_SECS: usize = 1;
/// The source sample rates playback converts (Hz): a clip header claiming another is not played.
const MIN_SOURCE_RATE: u32 = 1_000;
const MAX_SOURCE_RATE: u32 = 768_000;

/// Streams decoded, resampled stereo audio from `t`; dropping stops playback.
pub struct AudioPlayback {
    _out: lcc_audio_out::Output,
    stop: Arc<AtomicBool>,
}

impl std::fmt::Debug for AudioPlayback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AudioPlayback")
    }
}

impl Drop for AudioPlayback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl AudioPlayback {
    pub fn start(path: PathBuf, t: f64) -> Result<(AudioPlayback, lcc_audio_out::AudioClock), String> {
        let rate = lcc_audio_out::default_rate().ok_or("no audio output device")?;
        let mut reader = lcc_video::AudioReader::open(&path).map_err(|e| e.to_string())?;
        let info = reader.info().clone();
        // a header can say any rate; the converter makes `rate / source` frames per input frame
        if !(MIN_SOURCE_RATE..=MAX_SOURCE_RATE).contains(&info.sample_rate) {
            return Err(format!("the clip's sound has an unsupported sample rate ({} Hz)", info.sample_rate));
        }
        let channels = info.channels.max(1);
        let queue: Arc<Mutex<std::collections::VecDeque<f32>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let cap = (rate as usize).saturating_mul(2).saturating_mul(AUDIO_AHEAD_SECS);
        let (q, st) = (queue.clone(), stop.clone());
        reader.seek(t);
        std::thread::Builder::new()
            .name("video-audio".into())
            .spawn(move || {
                // the queue holds stereo frames at the device rate; `push` waits for room, so a long gap's silence
                // is made as fast as the device plays it
                let push = |piece: Piece| -> bool {
                    let mut left = match &piece {
                        Piece::Silence(n) => *n,
                        Piece::Pcm(p) => (p.len() / channels) as u64,
                    };
                    let mut at = 0usize;
                    while left > 0 {
                        if st.load(Ordering::Relaxed) {
                            return false;
                        }
                        let mut g = q.lock().unwrap_or_else(PoisonError::into_inner);
                        if g.len() > cap {
                            drop(g);
                            std::thread::sleep(std::time::Duration::from_millis(10));
                            continue;
                        }
                        let room = (cap.saturating_sub(g.len()) / 2).max(1) as u64;
                        let take = left.min(room);
                        match &piece {
                            Piece::Silence(_) => {
                                for _ in 0..take.saturating_mul(2) {
                                    g.push_back(0.0);
                                }
                            }
                            Piece::Pcm(p) => {
                                let frames = p.get(at..).unwrap_or(&[]).chunks(channels).take(take as usize);
                                for f in frames {
                                    let l = f.first().copied().unwrap_or(0.0);
                                    let r = f.get(1).copied().unwrap_or(l);
                                    g.push_back(l);
                                    g.push_back(r);
                                }
                                at = at.saturating_add((take as usize).saturating_mul(channels));
                            }
                        }
                        left -= take;
                    }
                    true
                };
                let mut feeder = Feeder::new(t, channels, info.sample_rate, rate);
                while !st.load(Ordering::Relaxed) {
                    let block = match reader.next_block() {
                        Ok(Some(b)) => b,
                        Ok(None) => {
                            if let Some(tail) = feeder.finish() {
                                push(tail);
                            }
                            return;
                        }
                        Err(e) => {
                            log::warn!("video sound of {}: {e}", path.display());
                            return;
                        }
                    };
                    for piece in feeder.feed(&block) {
                        if !push(piece) {
                            return;
                        }
                    }
                }
            })
            .map_err(|e| format!("can't start the clip's sound: {e}"))?;
        let fill: lcc_audio_out::Fill = Box::new(move |out: &mut [f32]| {
            let mut g = queue.lock().unwrap_or_else(PoisonError::into_inner);
            for s in out.iter_mut() {
                *s = g.pop_front().unwrap_or(0.0);
            }
        });
        let out = lcc_audio_out::Output::start(rate, 2, fill)?;
        let clock = out.clock();
        Ok((AudioPlayback { _out: out, stop }, clock))
    }
}
