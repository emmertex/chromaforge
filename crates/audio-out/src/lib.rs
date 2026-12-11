//! L0 audio output & monotonic device-driven [`AudioClock`].
//! Linux/BSD: native PulseAudio ([`pulse`]) first, cpal fallback (with `audio-out` feature). macOS/Windows: cpal.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd", target_os = "openbsd"))]
pub mod pulse;

/// Backend compiled in; runtime server/device still required.
pub const CAN_PLAY: bool = cfg!(any(
    feature = "audio-out",
    target_os = "macos",
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "netbsd",
    target_os = "openbsd"
));

/// Interleaved f32 output callback (audio thread).
pub type Fill = Box<dyn FnMut(&mut [f32]) + Send>;

/// Monotonic device-driven frame clock; clones share one counter.
#[derive(Clone, Debug)]
pub struct AudioClock {
    frames: Arc<AtomicU64>,
    rate: u32,
}

impl AudioClock {
    pub fn new(rate: u32) -> Self {
        Self { frames: Arc::new(AtomicU64::new(0)), rate: rate.max(1) }
    }

    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn advance(&self, frames: u64) {
        let _ = self.frames.try_update(Ordering::Relaxed, Ordering::Relaxed, |f| Some(f.saturating_add(frames)));
    }

    pub fn frames(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / f64::from(self.rate)
    }
}

pub fn default_rate() -> Option<u32> {
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd", target_os = "openbsd"))]
    if let Some(r) = pulse::default_rate() {
        return Some(r);
    }
    #[cfg(any(feature = "audio-out", target_os = "macos", target_os = "windows"))]
    {
        use cpal::traits::{DeviceTrait, HostTrait};
        let d = cpal::default_host().default_output_device()?;
        d.default_output_config().ok().map(|c| c.sample_rate().0)
    }
    #[cfg(not(any(feature = "audio-out", target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Active output stream; stops on drop.
pub struct Output {
    #[cfg(any(feature = "audio-out", target_os = "macos", target_os = "windows"))]
    _stream: Option<cpal::Stream>,
    #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd", target_os = "openbsd"))]
    _pulse: Option<pulse::PulseOut>,
    clock: AudioClock,
}

impl Output {
    /// Plays interleaved f32 at `rate` Hz, `channels` ch; `fill` should write silence when idle.
    pub fn start(rate: u32, channels: u16, fill: Fill) -> Result<Output, String> {
        if rate == 0 || channels == 0 {
            return Err(format!("audio output: invalid format ({rate} Hz, {channels} channels)"));
        }
        let clock = AudioClock::new(rate);
        #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd", target_os = "openbsd"))]
        let fill = {
            // PulseAudio first; recover `fill` for the cpal fallback.
            let shared = std::sync::Arc::new(std::sync::Mutex::new(Some(fill)));
            let s2 = shared.clone();
            let relay: Fill = Box::new(move |out: &mut [f32]| {
                if let Some(f) = s2.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut() {
                    f(out);
                }
            });
            match pulse::start(rate, channels, relay, clock.clone()) {
                Ok(p) => {
                    return Ok(Output {
                        #[cfg(any(feature = "audio-out", target_os = "macos", target_os = "windows"))]
                        _stream: None,
                        _pulse: Some(p),
                        clock,
                    });
                }
                Err(e) => {
                    log::info!("{e}");
                    let taken = shared.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
                    match taken {
                        Some(f) => f,
                        None => return Err(e),
                    }
                }
            }
        };
        #[cfg(any(feature = "audio-out", target_os = "macos", target_os = "windows"))]
        {
            use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
            let mut fill = fill;
            let device = cpal::default_host().default_output_device().ok_or("no audio output device")?;
            let config = cpal::StreamConfig { channels, sample_rate: cpal::SampleRate(rate), buffer_size: cpal::BufferSize::Default };
            let c = clock.clone();
            let n = u64::from(channels);
            let stream = device
                .build_output_stream(
                    &config,
                    move |out: &mut [f32], _| {
                        out.fill(0.0);
                        fill(out);
                        c.advance(out.len() as u64 / n);
                    },
                    |e| log::warn!("audio output: {e}"),
                    None,
                )
                .map_err(|e| format!("audio output: {e}"))?;
            stream.play().map_err(|e| format!("audio output: {e}"))?;
            Ok(Output {
                _stream: Some(stream),
                #[cfg(any(target_os = "linux", target_os = "freebsd", target_os = "dragonfly", target_os = "netbsd", target_os = "openbsd"))]
                _pulse: None,
                clock,
            })
        }
        #[cfg(not(any(feature = "audio-out", target_os = "macos", target_os = "windows")))]
        {
            let _ = (fill, clock);
            if CAN_PLAY {
                Err("audio output: no PulseAudio or PipeWire server to play through".into())
            } else {
                Err("this build plays without sound (no sound backend for this platform; build with the audio-out feature)".into())
            }
        }
    }

    pub fn clock(&self) -> AudioClock {
        self.clock.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_counts_frames_and_saturates() {
        let c = AudioClock::new(48_000);
        let d = c.clone();
        d.advance(24_000);
        assert!((c.seconds() - 0.5).abs() < 1e-12);
        c.advance(u64::MAX);
        assert_eq!(d.frames(), u64::MAX);
        assert_eq!(AudioClock::new(0).rate(), 1);
    }

    #[test]
    fn start_without_the_feature_or_with_a_bad_format_is_an_error() {
        assert!(Output::start(0, 2, Box::new(|_| {})).is_err());
        if !CAN_PLAY {
            assert!(Output::start(48_000, 2, Box::new(|_| {})).is_err());
            assert_eq!(default_rate(), None);
        }
    }
}
