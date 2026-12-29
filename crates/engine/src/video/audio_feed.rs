//! What playback hands the sound device: a clip's decoded audio blocks, placed on the clip's own
//! timeline and converted to the device's rate without drift.
//!
//! Two properties the picture depends on (the video clock follows the device's sample clock):
//!
//! - **Rate conversion carries its state across blocks** ([`StreamResampler`]). The one-shot
//!   [`lcc_video::resample`] truncates its output length and restarts its interpolation phase at 0
//!   on every call, so calling it once per decoder block (1024 frames of AAC) made 44.1 kHz sound on a
//!   48 kHz device about 0.05 % short: the clip ran fast, the clock with it, and the picture drifted
//!   from the sound by seconds an hour.
//! - **Blocks are placed by their time** ([`Feeder`]), as export places them
//!   (`lcc-video-export`'s audio): a gap in the track (the reader re-anchors on a jump of
//!   more than 1/50 s) is silence of its length, an overlap is not played twice, and a first block
//!   that starts after the playhead starts after it.
//!
//! The callers bound the sample rates (see `playback::AudioPlayback::start`).

use lcc_video::{AudioBlock, StreamResampler};

/// A jump in a track's block times below this (seconds) is the decoder's rounding, not a gap or overlap:
/// the reader's own re-anchoring threshold.
const TOLERANCE_SECONDS: f64 = 1.0 / 50.0;

/// The longest silence (seconds) a block's time may ask for. A real track's gap is a dropped packet or a lead-in of
/// moments; a longer one is a corrupt time stamp, and queueing it would hold the sound back for that long (or for
/// good), so a block that claims one is taken as continuing the track, as a time that is not a number is.
const MAX_GAP_SECONDS: f64 = 3600.0;

/// What to queue for the device.
#[derive(Debug, PartialEq)]
pub enum Piece {
    /// This many frames of silence (at the device rate): a gap in the track, or lead-in before its first block.
    /// A count, not samples: the player queues it as fast as the device plays it.
    Silence(u64),
    /// Interleaved samples at the device rate, `channels` per frame as the clip has them.
    Pcm(Vec<f32>),
}

/// Places a clip's audio blocks on the timeline starting at the playhead `t` and converts them to the
/// device rate.
#[derive(Debug)]
pub struct Feeder {
    t: f64,
    channels: usize,
    src_rate: u32,
    rate: u32,
    resampler: StreamResampler,
    /// Frames queued so far, at the device rate, silence included: where the next block belongs if the
    /// track is continuous.
    queued: u64,
    first: bool,
}

impl Feeder {
    pub fn new(t: f64, channels: usize, src_rate: u32, rate: u32) -> Self {
        let channels = channels.max(1);
        let t = if t.is_finite() { t } else { 0.0 };
        Self { t, channels, src_rate, rate, resampler: StreamResampler::new(channels, src_rate, rate), queued: 0, first: true }
    }

    /// The pieces to queue for the next decoded `block`, in order.
    pub fn feed(&mut self, block: &AudioBlock) -> Vec<Piece> {
        let mut pieces = Vec::new();
        let rate = f64::from(self.rate);
        let queued = i64::try_from(self.queued).unwrap_or(i64::MAX);
        // where the block belongs on the device's timeline (frames from the playhead); a time that is not
        // a number is taken as continuing the track
        let at = (block.time - self.t) * rate;
        let at = if at.is_finite() && at - (queued as f64) <= MAX_GAP_SECONDS * rate { at.round() as i64 } else { queued };
        // the first block is placed exactly, later ones only past the reader's own rounding
        let tolerance = if self.first { 0 } else { (rate * TOLERANCE_SECONDS) as i64 };
        let diff = at.saturating_sub(queued);
        self.first = false;
        let mut src = block.samples.as_slice();
        if diff > tolerance {
            // a gap (or the first block starting after the playhead): silence for it, and the block starts afresh
            let gap = diff as u64;
            pieces.push(Piece::Silence(gap));
            self.queued = self.queued.saturating_add(gap);
            self.resampler.reset();
        } else if diff < -tolerance {
            // an overlap (or the first block starting before the playhead): the part already played is dropped
            let skip_frames = (diff.unsigned_abs() as f64 * f64::from(self.src_rate) / rate.max(1.0)).round();
            let skip = if skip_frames < usize::MAX as f64 { (skip_frames as usize).saturating_mul(self.channels) } else { usize::MAX };
            src = src.get(skip.min(src.len())..).unwrap_or(&[]);
        }
        let mut pcm = Vec::new();
        self.resampler.push(src, &mut pcm);
        if !pcm.is_empty() {
            self.queued = self.queued.saturating_add((pcm.len() / self.channels) as u64);
            pieces.push(Piece::Pcm(pcm));
        }
        pieces
    }

    /// The end of the track: the frames the converter held back.
    pub fn finish(&mut self) -> Option<Piece> {
        let mut pcm = Vec::new();
        self.resampler.finish(&mut pcm);
        (!pcm.is_empty()).then_some(Piece::Pcm(pcm))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(time: f64, frames: usize) -> AudioBlock {
        AudioBlock { time, samples: vec![0.25; frames * 2] }
    }

    fn pcm_frames(pieces: &[Piece]) -> usize {
        pieces.iter().map(|p| if let Piece::Pcm(v) = p { v.len() / 2 } else { 0 }).sum()
    }

    #[test]
    fn a_gap_in_the_track_is_silence_and_an_overlap_is_not_played_twice() {
        // the same rate on both sides, so frames and milliseconds are one: 1000 Hz, a playhead at 1 s
        let mut f = Feeder::new(1.0, 2, 1000, 1000);
        // continuous: 500 frames from 1.0 s, then 500 from 1.5 s
        assert_eq!(f.feed(&block(1.0, 500)), [Piece::Pcm(vec![0.25; 1000])]);
        assert_eq!(f.feed(&block(1.5, 500)), [Piece::Pcm(vec![0.25; 1000])]);
        // a gap: the track resumes at 2.5 s, 500 frames after the 2.0 s the blocks reached
        assert_eq!(f.feed(&block(2.5, 100)), [Piece::Silence(500), Piece::Pcm(vec![0.25; 200])]);
        assert_eq!(f.queued, 1600);
        // an overlap: the next block claims 2.55 s, 50 frames before the 2.6 s queued
        let p = f.feed(&block(2.55, 100));
        assert_eq!(pcm_frames(&p), 50, "{p:?}");
        // within the reader's rounding (under 1/50 s early) nothing is dropped or inserted
        let q = f.queued as f64;
        assert_eq!(f.feed(&block(1.0 + (q - 10.0) / 1000.0, 10)), [Piece::Pcm(vec![0.25; 20])]);
        // and just past it (21 ms early) the early part goes
        let q = f.queued as f64;
        assert_eq!(pcm_frames(&f.feed(&block(1.0 + (q - 21.0) / 1000.0, 100))), 79);
    }

    #[test]
    fn a_continuous_track_on_another_rate_needs_no_correction() {
        // 44.1 kHz AAC-sized blocks on a 48 kHz device, back to back for ten minutes: the sound follows
        // the blocks' own times to the frame, so no silence is ever inserted and no sound dropped
        // (converting each block alone drifted by a frame per block and made the feeder correct for it)
        let (src, rate, block) = (44_100u32, 48_000u32, 1024usize);
        let mut f = Feeder::new(0.0, 2, src, rate);
        let mut frames = 0u64;
        for i in 0..(src as usize * 600 / block) {
            for piece in f.feed(&AudioBlock { time: (i * block) as f64 / f64::from(src), samples: vec![0.1; block * 2] }) {
                match piece {
                    Piece::Silence(n) => panic!("block {i}: {n} frames of silence in a continuous track"),
                    Piece::Pcm(p) => frames += (p.len() / 2) as u64,
                }
            }
        }
        let want = (src as usize * 600 / block * block) as u64 * u64::from(rate) / u64::from(src);
        assert!(frames.abs_diff(want) <= 2, "{frames} frames for {want}");
    }

    #[test]
    fn the_first_block_is_placed_against_the_playhead() {
        // starting after the playhead: lead-in silence, so the sound meets the picture
        let mut f = Feeder::new(2.0, 2, 1000, 1000);
        assert_eq!(f.feed(&block(2.1, 10)), [Piece::Silence(100), Piece::Pcm(vec![0.25; 20])]);
        // starting before it (a seek lands in a packet): the part before it is dropped, to the frame
        let mut f = Feeder::new(2.0, 2, 1000, 1000);
        assert_eq!(f.feed(&block(1.99, 50)), [Piece::Pcm(vec![0.25; 80])]);
        // across rates: 10 ms of 24 kHz is 240 source frames of the 480
        let mut f = Feeder::new(2.0, 2, 24_000, 48_000);
        let frames = pcm_frames(&f.feed(&block(1.99, 480)));
        assert!((470..=480).contains(&frames), "{frames}");
    }

    #[test]
    fn a_corrupt_time_stamp_does_not_queue_a_silence_of_hours() {
        let mut f = Feeder::new(0.0, 2, 1000, 1000);
        // a day ahead of the playhead: taken as continuing the track, so no silence at all
        assert_eq!(f.feed(&block(86_400.0, 10)), [Piece::Pcm(vec![0.25; 20])]);
        // an hour is the longest gap that is believed (to the frame), a second more is not
        let mut f = Feeder::new(0.0, 2, 1000, 1000);
        assert_eq!(f.feed(&block(3600.0, 10)), [Piece::Silence(3_600_000), Piece::Pcm(vec![0.25; 20])]);
        let mut f = Feeder::new(0.0, 2, 1000, 1000);
        assert_eq!(f.feed(&block(3601.0, 10)), [Piece::Pcm(vec![0.25; 20])]);
    }

    #[test]
    fn hostile_block_times_stay_bounded() {
        let mut f = Feeder::new(0.0, 2, 48_000, 48_000);
        for t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300, 1e18, f64::MAX, f64::MIN, 0.0] {
            for piece in f.feed(&block(t, 4)) {
                // silence is a count, never samples; the samples are the block's at most
                if let Piece::Pcm(v) = piece {
                    assert!(v.len() <= 8, "{t}: {}", v.len());
                }
            }
        }
        let mut f = Feeder::new(f64::NAN, 0, 0, 0);
        let _ = f.feed(&block(0.0, 4));
        let _ = f.finish();
    }
}
