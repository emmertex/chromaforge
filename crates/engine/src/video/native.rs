//! `lcc-video` backend. Caches the last clip's reader for scrubbing.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use super::{FrameImage, FrameIter, VideoBackend, VideoInfo};

#[derive(Default)]
pub struct LccVideo {
    reader: Mutex<Option<(PathBuf, lcc_video::FrameReader)>>,
    /// Cached `(path, can_play_audio)` to avoid repeated demux.
    audio: Mutex<Option<(PathBuf, bool)>>,
    /// The last clip's frame list, or that it has none (a clip that can't be opened is asked once, not on every
    /// poll of its state). Read through its own reader: a frame being decoded holds `reader` for its whole decode.
    times: Mutex<Option<(PathBuf, Option<Arc<[f64]>>)>>,
}

impl VideoBackend for LccVideo {
    fn probe(&self, path: &Path) -> Result<VideoInfo, String> {
        VideoInfo::from_probe(&lcc_video::probe(path).map_err(|e| e.to_string())?)
    }

    fn can_play_audio(&self, path: &Path) -> bool {
        if !lcc_audio_out::CAN_PLAY {
            return false;
        }
        let mut slot = self.audio.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((p, ok)) = slot.as_ref()
            && p == path
        {
            return *ok;
        }
        let ok = lcc_video::AudioReader::open(path).is_ok();
        *slot = Some((path.to_path_buf(), ok));
        ok
    }

    fn frame_times(&self, path: &Path) -> Result<Arc<[f64]>, String> {
        let mut slot = self.times.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((p, times)) = slot.as_ref()
            && p == path
        {
            return times.clone().ok_or_else(|| "the clip's frames can't be listed".into());
        }
        let times = match lcc_video::FrameReader::open(path) {
            Ok(r) => Some(Arc::<[f64]>::from(r.frame_times())).filter(|t| !t.is_empty()),
            // a clip that can't be read now (an offline drive, a copy in progress) is asked again next time
            Err(lcc_video::VideoError::Io(e)) => return Err(e),
            Err(_) => None,
        };
        *slot = Some((path.to_path_buf(), times.clone()));
        times.ok_or_else(|| "the clip's frames can't be listed".into())
    }

    fn frame_at(&self, path: &Path, t: f64, max_side: Option<u32>) -> Result<FrameImage, String> {
        let mut slot = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_none_or(|(p, _)| p != path) {
            *slot = None;
            let r = lcc_video::FrameReader::open(path).map_err(|e| e.to_string())?;
            *slot = Some((path.to_path_buf(), r));
        }
        let Some((_, reader)) = slot.as_mut() else { return Err("the video reader isn't open".into()) };
        match reader.frame_at(t, max_side) {
            Ok(f) => Ok(f.image),
            Err(e) => {
                // a failed decode may leave the reader mid-stream: open afresh next time
                *slot = None;
                Err(e.to_string())
            }
        }
    }

    fn frames_from(&self, path: &Path, t: f64, max_side: Option<u32>) -> Result<FrameIter, String> {
        let mut r = lcc_video::FrameReader::open(path).map_err(|e| e.to_string())?;
        r.seek(t);
        let mut failed = false;
        Ok(Box::new(std::iter::from_fn(move || {
            if failed {
                return None;
            }
            match r.next_frame(max_side) {
                Ok(Some(f)) => Some(Ok((f.time, f.image))),
                Ok(None) => None,
                Err(e) => {
                    failed = true;
                    Some(Err(e.to_string()))
                }
            }
        })))
    }
}
