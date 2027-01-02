//! Video playback, trim, poster frame, and frame capture. Host installs a [`VideoBackend`]
//! in [`VideoState::backend`]; without one, commands fail with [`UNAVAILABLE`].

pub mod adapter;
mod audio_feed;
#[cfg(not(target_arch = "wasm32"))]
pub mod native;
pub mod playback;
pub mod player;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;

pub use lcc_catalog::VideoMeta;
pub use player::Player;

pub const UNAVAILABLE: &str = "video playback isn't available in this build";

/// What playback, trim, the poster frame and Capture Frame answer for a synced clip whose file was never sent here.
pub const NOT_ON_DEVICE: &str = "This video isn't on this device";
/// And for a clip of this device's own whose file is gone or on a drive that is away.
pub const FILE_GONE: &str = "File not found";

/// Linear-light sRGB-primaries RGB frame.
pub type FrameImage = lcc_raster::Rgb32f;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoInfo {
    pub duration: f64,
    pub fps_num: u32,
    pub fps_den: u32,
    pub width: u32,
    pub height: u32,
    pub codec: String,
    pub has_audio: bool,
}

impl VideoInfo {
    /// A clip's facts as the engine takes them from the decoder's probe: the single rule for what the
    /// catalog records (import) and what a first-use probe accepts ([`adapter::meta`]) -- a clip
    /// lcc-video cannot decode, or one without a positive duration and a frame rate, is no playable
    /// video, and neither route gives it a [`VideoMeta`].
    ///
    /// Every field of [`lcc_video::VideoInfo`] has a disposition here. Extracted: duration, frame rate,
    /// display size, codec, audio. Gate: `decodable`. Read by import beside this (files.rs
    /// `apply_video_info`), not stored in [`VideoMeta`]: `created`, `gps`. Dropped, because the catalog keeps
    /// only what the engine's commands read and the decoder applies them itself while decoding:
    /// `rotation`, the pixel aspect ratio and the coded size (already folded into the display size),
    /// `hdr` (tone-mapped to SDR in the frame) and `interlaced` (deinterlaced in the frame).
    pub fn from_probe(i: &lcc_video::VideoInfo) -> std::result::Result<VideoInfo, String> {
        if !i.decodable {
            return Err(format!("unsupported video: {} can't be decoded", i.codec));
        }
        let info = VideoInfo {
            duration: i.duration,
            fps_num: i.fps_num,
            fps_den: i.fps_den,
            width: i.width,
            height: i.height,
            codec: i.codec.clone(),
            has_audio: i.has_audio,
        };
        info.check()?;
        Ok(info)
    }

    /// Whether the facts describe a playable clip: a positive finite duration and a frame rate.
    pub fn check(&self) -> std::result::Result<(), String> {
        if !(self.duration.is_finite() && self.duration > 0.0) || self.fps_num == 0 || self.fps_den == 0 {
            return Err("no duration or frame rate".into());
        }
        Ok(())
    }

    pub fn to_meta(&self) -> VideoMeta {
        VideoMeta {
            duration: self.duration,
            fps_num: self.fps_num,
            fps_den: self.fps_den,
            width: self.width,
            height: self.height,
            codec: self.codec.clone(),
            has_audio: self.has_audio,
            trim_in: 0.0,
            trim_out: None,
            poster_time: None,
        }
    }
}

/// Host-provided video decoder. Errors are user-facing.
pub trait VideoBackend: Send + Sync {
    fn probe(&self, path: &Path) -> Result<VideoInfo, String>;
    /// Frame at `t` seconds, scaled to `max_side` on its longer side (`None` = full size).
    fn frame_at(&self, path: &Path, t: f64, max_side: Option<u32>) -> Result<FrameImage, String>;
    /// Sequential frames in presentation order starting at `t` until clip end.
    fn frames_from(&self, path: &Path, t: f64, max_side: Option<u32>) -> Result<FrameIter, String> {
        let _ = (path, t, max_side);
        Err("sequential decoding isn't available in this build".into())
    }
    /// The start of every frame of the clip, ascending: what frame stepping and snapping follow, so a clip of
    /// variable frame rate (phone footage, Matroska, TS) steps by its real frames and not by `n / fps`.
    /// A backend without it (or a clip it cannot list) is stepped at the clip's constant rate.
    fn frame_times(&self, path: &Path) -> Result<Arc<[f64]>, String> {
        let _ = path;
        Err("frame times aren't available in this build".into())
    }
    /// True if audio-out is enabled and the clip has a decodable audio track.
    fn can_play_audio(&self, _path: &Path) -> bool {
        false
    }
}

pub type FrameIter = Box<dyn Iterator<Item = Result<(f64, FrameImage), String>> + Send>;

/// Monotonic clock in seconds (injectable for tests).
pub type Clock = Box<dyn Fn() -> f64 + Send>;

pub struct VideoState {
    pub backend: Option<Arc<dyn VideoBackend>>,
    pub player: Player,
    pub clock: Clock,
}

impl Default for VideoState {
    fn default() -> Self {
        Self { backend: default_backend(), player: Player::default(), clock: default_clock() }
    }
}

impl VideoState {
    /// Syncs playback clock to audio device without jumping position.
    pub fn follow_audio_clock(&mut self, audio: lcc_audio_out::AudioClock) {
        let offset = (self.clock)() - audio.seconds();
        self.clock = Box::new(move || offset + audio.seconds());
    }

    /// Switches back to system clock without jumping position.
    pub fn follow_system_clock(&mut self) {
        let offset = (self.clock)();
        let system = default_clock();
        let start = system();
        self.clock = Box::new(move || offset + system() - start);
    }
}

impl std::fmt::Debug for VideoState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoState").field("backend", &self.backend.is_some()).field("player", &self.player).finish()
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn default_backend() -> Option<Arc<dyn VideoBackend>> {
    Some(Arc::new(native::LccVideo::default()))
}

#[cfg(target_arch = "wasm32")]
fn default_backend() -> Option<Arc<dyn VideoBackend>> {
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn default_clock() -> Clock {
    let start = std::time::Instant::now();
    Box::new(move || start.elapsed().as_secs_f64())
}

#[cfg(target_arch = "wasm32")]
fn default_clock() -> Clock {
    Box::new(|| 0.0)
}
