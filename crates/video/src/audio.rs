//! Clip audio: decode the first audio track to interleaved f32 PCM at its own rate
//! ([`AudioReader`]), and convert rates for an output device or an encoder ([`resample`] for one buffer,
//! [`StreamResampler`] for a stream in blocks).
//!
//! Codecs: AAC-LC (MP4/MOV, Matroska, ADTS in MPEG-TS; the HE-AAC SBR band is not
//! reconstructed, so HE-AAC plays as its band-limited core at half rate), Opus (MP4, Matroska),
//! AC-3 / E-AC-3 (MP4, Matroska, MPEG-TS), all FilmCraft decoders (MIT OR Apache-2.0, no
//! symphonia); MP3 Layer III (MP4, Matroska, MPEG-TS/PS) through `puremp3`; PCM: QuickTime / ISO
//! `lpcm`-family FourCCs, Matroska `A_PCM/*`, Blu-ray and 16-bit DVD LPCM, MXF PCM / AES3.
//! FLAC, ALAC and elementary-stream audio are not read.
//!
//! Sources: ISO/IEC 14496-3 (AAC, ADTS), RFC 6716 / RFC 7845 (Opus), ATSC A/52 (AC-3, E-AC-3) as
//! implemented by FilmCraft; ISO/IEC 11172-3 (MP3) as implemented by `puremp3`; Apple QuickTime
//! File Format and Matroska codec-ID prose specs (PCM layouts); the Blu-ray LPCM header layout from
//! public format notes; packet selection, pre-roll, timing, PCM unpacking and the resampler are own design.

use std::path::Path;

use crate::VideoError;

/// Most channels a clip's audio may have (7.1).
pub const MAX_CHANNELS: usize = 8;
/// Most seconds [`AudioReader::read_range`] returns in one call.
pub const MAX_RANGE_SECONDS: f64 = 3600.0;

/// The decoded audio track's format.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioInfo {
    /// `aac`, `opus`, `ac3`, `eac3`, `mp3`, `pcm`.
    pub codec: String,
    /// Source rate in Hz (48 000 for Opus).
    pub sample_rate: u32,
    /// Interleaved channels per frame. AAC (with a standard channel configuration), Opus
    /// (mapping family 1) and AC-3 / E-AC-3 come out in WAV / SMPTE order (L R C LFE Ls Rs; 7.1
    /// L R C LFE Lb Rb Ls Rs), whatever order the codec codes them in; PCM and MP3 come as stored,
    /// and so does an AAC stream with a program config element or an unspecified Opus mapping.
    pub channels: usize,
}

/// Decoded audio: `samples` interleaved, starting at `time` seconds from the clip's first video frame.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioBlock {
    pub time: f64,
    pub samples: Vec<f32>,
}

/// Sequential audio decoding for one clip.
pub struct AudioReader {
    #[cfg(not(target_arch = "wasm32"))]
    inner: crate::audio_native::Reader,
    #[cfg(target_arch = "wasm32")]
    info: AudioInfo,
}

impl AudioReader {
    /// Open the clip's first decodable audio track. [`VideoError::Unsupported`] when it has none.
    pub fn open(path: &Path) -> Result<Self, VideoError> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Ok(Self { inner: crate::audio_native::Reader::open(path)? })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = path;
            Err(VideoError::Unsupported("video is not available in the web build".into()))
        }
    }

    pub fn info(&self) -> &AudioInfo {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inner.info()
        }
        #[cfg(target_arch = "wasm32")]
        {
            &self.info
        }
    }

    /// Position so the next block starts at `t` seconds.
    pub fn seek(&mut self, t: f64) {
        #[cfg(not(target_arch = "wasm32"))]
        self.inner.seek(t);
        #[cfg(target_arch = "wasm32")]
        let _ = t;
    }

    /// The next decoded block; None at the end of the track. Undecodable packets are skipped
    /// (a long run of them is an error).
    pub fn next_block(&mut self) -> Result<Option<AudioBlock>, VideoError> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.inner.next_block()
        }
        #[cfg(target_arch = "wasm32")]
        {
            Ok(None)
        }
    }

    /// Blocks from `t` seconds on, to the end of the track.
    pub fn samples_from(&mut self, t: f64) -> impl Iterator<Item = Result<AudioBlock, VideoError>> + '_ {
        self.seek(t);
        let mut done = false;
        std::iter::from_fn(move || {
            if done {
                return None;
            }
            let r = self.next_block().transpose();
            done = !matches!(r, Some(Ok(_)));
            r
        })
    }

    /// Interleaved samples of `[start, end)` seconds (a trimmed range; `end` None = to the end of the
    /// track, at most [`MAX_RANGE_SECONDS`]). Gaps in the track are not filled: the result is
    /// the decoded samples from `start` on.
    pub fn read_range(&mut self, start: f64, end: Option<f64>) -> Result<Vec<f32>, VideoError> {
        let start = if start.is_finite() { start.max(0.0) } else { 0.0 };
        let end = end.filter(|e| e.is_finite()).unwrap_or(f64::INFINITY).min(start + MAX_RANGE_SECONDS);
        if end <= start {
            return Ok(Vec::new());
        }
        let (rate, ch) = (f64::from(self.info().sample_rate), self.info().channels.max(1));
        let frames = ((end - start) * rate).round();
        let want = if frames.is_finite() && frames > 0.0 { (frames as usize).saturating_mul(ch) } else { 0 };
        let mut out = Vec::with_capacity(want.min(1 << 24));
        for b in self.samples_from(start) {
            let b = b?;
            let room = want.saturating_sub(out.len());
            out.extend(b.samples.iter().take(room));
            if out.len() >= want {
                break;
            }
        }
        Ok(out)
    }
}

/// Convert interleaved `input` at `from` Hz to `to` Hz (linear interpolation; enough for preview
/// playback). Returns `input` unchanged when the rates match or are invalid.
pub fn resample(input: &[f32], channels: usize, from: u32, to: u32) -> Vec<f32> {
    if channels == 0 || from == 0 || to == 0 || from == to {
        return input.to_vec();
    }
    let frames = input.len() / channels;
    if frames == 0 {
        return Vec::new();
    }
    let out_frames = ((frames as u128 * u128::from(to)) / u128::from(from)).min(1 << 31) as usize;
    let step = f64::from(from) / f64::from(to);
    let mut out = Vec::with_capacity(out_frames.saturating_mul(channels));
    for k in 0..out_frames {
        let pos = k as f64 * step;
        let i = pos as usize;
        let f = (pos - i as f64) as f32;
        let j = (i + 1).min(frames - 1);
        for c in 0..channels {
            let a = input.get(i * channels + c).copied().unwrap_or(0.0);
            let b = input.get(j * channels + c).copied().unwrap_or(a);
            out.push(a + (b - a) * f);
        }
    }
    out
}

/// Linear-interpolation sample-rate converter fed block by block (a decoder's blocks, a playback queue): the
/// same samples as [`resample`] makes of the blocks joined, whatever their sizes. [`resample`] is for one
/// buffer: called once per block it drops the fractional output frame and restarts the phase every time (44.1 to
/// 48 kHz in 1024-frame blocks comes out 0.05 % short, a second and a half an hour), which is what this is for.
/// Converting down it may end with a frame or two more than [`resample`] of the whole stream, which
/// cannot know the stream goes on. The caller bounds the rates: the output is `to / from` frames per input frame.
#[derive(Debug)]
pub struct StreamResampler {
    channels: usize,
    from: u32,
    to: u32,
    /// Output frames made so far; the position of the next one is `k * from / to` input frames.
    k: u64,
    /// Input frames before the block being converted.
    base: u64,
    /// The last frame of the previous block (empty before the first): the neighbour the first output
    /// frames of the next block interpolate with.
    last: Vec<f32>,
}

impl StreamResampler {
    pub fn new(channels: usize, from: u32, to: u32) -> Self {
        Self { channels, from, to, k: 0, base: 0, last: Vec::new() }
    }

    /// Whether input passes through untouched (equal or invalid rates: [`resample`]'s rule).
    fn passthrough(&self) -> bool {
        self.channels == 0 || self.from == 0 || self.to == 0 || self.from == self.to
    }

    /// Start again from the next block (after a gap): no carried frame, phase 0.
    pub fn reset(&mut self) {
        self.k = 0;
        self.base = 0;
        self.last.clear();
    }

    /// Convert the next `input` block (interleaved), appending to `out` every frame whose interpolation
    /// neighbours are known; the rest wait for the next block or [`StreamResampler::finish`].
    pub fn push(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.passthrough() {
            out.extend_from_slice(input);
            return;
        }
        let ch = self.channels;
        let n = (input.len() / ch) as u64;
        if n == 0 {
            return;
        }
        let step = f64::from(self.from) / f64::from(self.to);
        loop {
            let pos = self.k as f64 * step;
            let i = pos as u64;
            // the second neighbour must be in this block
            if i.saturating_add(1) >= self.base.saturating_add(n) {
                break;
            }
            let f = (pos - i as f64) as f32;
            for c in 0..ch {
                let a = self.sample(input, i, c);
                let b = self.sample(input, i + 1, c);
                out.push(a + (b - a) * f);
            }
            self.k += 1;
        }
        self.base = self.base.saturating_add(n);
        self.last.clear();
        let end = (n as usize).saturating_mul(ch);
        self.last.extend(input.get(end.saturating_sub(ch)..end).unwrap_or(&[]));
    }

    /// The end of the stream: the frames that waited for a neighbour that never came, holding the last
    /// input frame (as [`resample`] does), up to the length it gives for the whole input.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if self.passthrough() || self.base == 0 {
            return;
        }
        let total = (u128::from(self.base) * u128::from(self.to) / u128::from(self.from)).min(1 << 31) as u64;
        while self.k < total {
            out.extend_from_slice(&self.last);
            self.k += 1;
        }
    }

    /// Sample `c` of input frame `g` (counted from the stream's start): in `input`, or the carried frame
    /// just before it; 0 for anything older (never asked: the position only moves forward).
    fn sample(&self, input: &[f32], g: u64, c: usize) -> f32 {
        if g >= self.base {
            let idx = usize::try_from(g - self.base).ok().and_then(|f| f.checked_mul(self.channels)).and_then(|f| f.checked_add(c));
            idx.and_then(|i| input.get(i)).copied().unwrap_or(0.0)
        } else if g + 1 == self.base {
            self.last.get(c).copied().unwrap_or(0.0)
        } else {
            0.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_doubles_and_halves() {
        let x: Vec<f32> = (0..100).flat_map(|i| [i as f32, -(i as f32)]).collect();
        let up = resample(&x, 2, 24_000, 48_000);
        assert_eq!(up.len(), 400);
        assert!((up[2] - 0.5).abs() < 1e-6 && (up[3] + 0.5).abs() < 1e-6);
        let down = resample(&x, 2, 48_000, 24_000);
        assert_eq!(down.len(), 100);
        assert_eq!(down[2], 2.0);
        assert_eq!(resample(&x, 2, 48_000, 48_000), x);
        assert!(resample(&[], 2, 1, 2).is_empty());
        assert_eq!(resample(&x, 0, 1, 2), x);
        // odd tail and huge ratios don't panic
        assert!(resample(&[1.0, 2.0, 3.0], 2, 8_000, 192_000).len() >= 2);
    }

    /// A smooth stereo test signal of `frames` frames (distinct per channel).
    fn signal(frames: usize) -> Vec<f32> {
        (0..frames).flat_map(|i| [(i as f32 * 0.01).sin(), (i as f32 * 0.013).cos()]).collect()
    }

    fn chunked(x: &[f32], from: u32, to: u32, block_frames: usize) -> Vec<f32> {
        let mut r = StreamResampler::new(2, from, to);
        let mut out = Vec::new();
        for b in x.chunks(block_frames * 2) {
            r.push(b, &mut out);
        }
        r.finish(&mut out);
        out
    }

    #[test]
    fn blocks_convert_to_what_the_whole_stream_converts_to() {
        let x = signal(20_000);
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (22_050, 48_000), (48_000, 8_000), (8_000, 192_000), (48_000, 48_000)] {
            let whole = resample(&x, 2, from, to);
            // block sizes: the decoder's, a single frame, and an awkward odd one
            for block in [1024, 1, 977] {
                let got = chunked(&x, from, to, block);
                // the same length; converting down, the last frame or two the whole-stream conversion cuts
                // (it can't know the stream goes on) may be there as well
                let extra = got.len().saturating_sub(whole.len()) / 2;
                assert!(
                    got.len() >= whole.len() && extra <= (f64::from(from) / f64::from(to)).ceil() as usize,
                    "{from}->{to} in blocks of {block}: {} vs {}",
                    got.len(),
                    whole.len()
                );
                if from <= to {
                    assert_eq!(got.len(), whole.len(), "{from}->{to} in blocks of {block}");
                }
                let worst = got.iter().zip(&whole).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
                assert!(worst < 1e-5, "{from}->{to} in blocks of {block}: off by {worst}");
            }
        }
    }

    #[test]
    fn a_long_stream_does_not_drift() {
        // an hour of 44.1 kHz in AAC-sized blocks on a 48 kHz device: the per-block conversion this
        // replaces lost the fraction of a frame its truncation dropped in every block
        let (from, to, block) = (44_100u32, 48_000u32, 1024usize);
        let blocks = (44_100 * 3600 / block) as u64;
        let zeros = vec![0.0f32; block * 2];
        let mut r = StreamResampler::new(2, from, to);
        let mut frames = 0u64;
        let mut out = Vec::new();
        for _ in 0..blocks {
            out.clear();
            r.push(&zeros, &mut out);
            frames += (out.len() / 2) as u64;
        }
        out.clear();
        r.finish(&mut out);
        frames += (out.len() / 2) as u64;
        let ideal = blocks * block as u64 * u64::from(to) / u64::from(from);
        assert_eq!(frames, ideal, "exactly the length of the source at the new rate");
        // (the old way, for the size of the error this pins: 1114 of 1114.56 per block)
        let truncating = blocks * (block as u64 * u64::from(to) / u64::from(from));
        assert!((ideal - truncating) as f64 / f64::from(to) > 1.0, "the per-block conversion lost over a second an hour");
    }

    #[test]
    fn degenerate_input_does_not_panic() {
        let mut out = Vec::new();
        // invalid rates and channels pass through, as the one-shot rule says
        for (ch, from, to) in [(0, 1, 2), (2, 0, 2), (2, 2, 0), (2, 5, 5)] {
            let mut r = StreamResampler::new(ch, from, to);
            out.clear();
            r.push(&[1.0, 2.0, 3.0], &mut out);
            r.finish(&mut out);
            assert_eq!(out, [1.0, 2.0, 3.0], "{ch} {from} {to}");
        }
        let mut r = StreamResampler::new(2, 44_100, 48_000);
        out.clear();
        r.push(&[], &mut out);
        r.push(&[1.0], &mut out); // less than a frame
        r.finish(&mut out);
        assert!(out.is_empty());
        // a stray odd tail sample is not a frame
        r.push(&[1.0, 2.0, 3.0], &mut out);
        r.finish(&mut out);
        assert_eq!(out.len() % 2, 0);
    }
}
