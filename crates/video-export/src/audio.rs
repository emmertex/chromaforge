//! Clip audio for export: decode the trimmed range of the source's first audio track with
//! `lcc_video::AudioReader` (AAC, Opus, AC-3 / E-AC-3 in MP4/MOV, Matroska or MPEG-TS), fold to
//! mono or stereo, encode once per clip: AAC-LC for MP4 (resampled to 48 kHz off AAC rates),
//! 16-bit little-endian PCM (`sowt`) for ProRes MOV.
//!
//! Sync: reader block times are seconds from the clip's first video frame, so samples go at
//! `(block.time - start) * rate` relative to the first exported frame; a gap becomes silence,
//! an overlap is skipped. AAC encoder delay is hidden with an edit list (`media_start` =
//! priming samples); PCM needs none.
//!
//! The range is decoded, folded, rate-converted ([`lcc_video::StreamResampler`]) and encoded block
//! by block, so any length exports (the memory is the encoded sound, bounded by
//! [`MAX_ENCODED_BYTES`]) and a clip whose sound cannot be decoded is reported
//! ([`AudioNote`]), not written silent without a word.
//!
//! Sources: own design over FilmCraft's public crate APIs; stereo fold-down uses the usual
//! −3 dB centre/surround coefficients (ITU-R BS.775).

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use filmcraft_isobmff::{PcmConfig, SampleEntry, TrackConfig};
use lcc_video::{AudioReader, MAX_RANGE_SECONDS, StreamResampler};

use crate::native::{ClipFormat, ExportClipError};

/// AAC bitrate per channel.
const AAC_BPS_PER_CHANNEL: u32 = 96_000;
/// Output rate when the source rate is not an AAC rate.
const FALLBACK_RATE: u32 = 48_000;
/// Frames per written PCM chunk.
const PCM_CHUNK: usize = 4096;
/// −3 dB.
const MINUS_3DB: f32 = std::f32::consts::FRAC_1_SQRT_2;
/// Most encoded sound one clip holds in memory before it is written (2 GiB: about 12 hours of stereo AAC,
/// 3 of 48 kHz stereo PCM); a longer range is refused, not cut.
pub const MAX_ENCODED_BYTES: usize = 2 << 30;
/// Frames silence is made in (a gap or the padding to the end of the range is never one allocation).
const SILENCE_CHUNK: u64 = 1 << 16;

/// Why a movie has no sound although its clip has an audio track.
#[derive(Clone, Debug, PartialEq)]
pub enum AudioNote {
    /// The clip's audio is not decoded by this build (FLAC, ALAC, MP2, DTS, TrueHD, LATM AAC, …) or its track
    /// can't be opened: the movie is written without sound. `reason` is the decoder's own words, for a person.
    Undecodable { reason: String },
}

/// What [`encode_audio_range`] makes of a clip's sound.
#[derive(Clone, Debug, Default)]
pub struct ClipAudio {
    /// The encoded sound; `None` when the movie has none.
    pub track: Option<EncodedAudioTrack>,
    /// Set when `track` is `None` although the clip has an audio track.
    pub note: Option<AudioNote>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioCodecOut {
    /// AAC-LC (MP4).
    Aac,
    /// Signed 16-bit little-endian PCM (QuickTime `sowt`).
    PcmS16,
}

/// One encoded packet: `duration` in the track timescale (the sample rate).
#[derive(Clone, Debug, PartialEq)]
pub struct AudioPacket {
    pub data: Vec<u8>,
    pub duration: u32,
}

#[derive(Clone, Debug)]
pub struct EncodedAudioTrack {
    pub codec: AudioCodecOut,
    pub sample_rate: u32,
    pub channels: usize,
    /// Samples the edit list hides (AAC priming); 0 for PCM.
    pub priming: u32,
    /// AAC AudioSpecificConfig; empty for PCM.
    pub asc: Vec<u8>,
    pub packets: Vec<AudioPacket>,
}

impl EncodedAudioTrack {
    pub fn track_config(&self) -> TrackConfig {
        match self.codec {
            AudioCodecOut::Aac => {
                let entry = SampleEntry::aac(self.asc.clone(), self.channels as u32, self.sample_rate);
                let mut t = TrackConfig::new(entry, self.sample_rate);
                t.media_start = Some(i64::from(self.priming));
                t
            }
            AudioCodecOut::PcmS16 => {
                let cfg = PcmConfig {
                    bits: 16,
                    float: false,
                    big_endian: false,
                    signed: true,
                    channels: self.channels as u32,
                    sample_rate: f64::from(self.sample_rate),
                };
                TrackConfig::new(SampleEntry::pcm(cfg), self.sample_rate)
            }
        }
    }
}

/// Decode `[start, end)` seconds of `src`'s audio and encode it for `format`. No track (and no note) when the
/// clip has no audio track or nothing of it lies in the range; a track the clip has but this build cannot
/// decode is a [`ClipAudio::note`].
pub fn encode_audio_range(src: &Path, start: f64, end: f64, format: ClipFormat, cancel: &AtomicBool) -> Result<ClipAudio, ExportClipError> {
    let mut reader = match AudioReader::open(src) {
        Ok(r) => r,
        Err(lcc_video::VideoError::Io(e)) => return Err(ExportClipError::Io(e)),
        // no audio track: nothing to write; one the decoder doesn't read: say so
        Err(e) => return Ok(unreadable(src, e.to_string())),
    };
    let (sr, ch) = (reader.info().sample_rate, reader.info().channels);
    if !(8_000..=192_000).contains(&sr) || ch == 0 {
        return Ok(unreadable(src, format!("{ch} audio channels at {sr} Hz")));
    }
    if !start.is_finite() || !end.is_finite() || end <= start {
        return Ok(ClipAudio::default());
    }
    let out_ch = ch.min(2);
    let total = ((end - start) * f64::from(sr)).round().max(0.0) as u64;
    let codec = match format {
        ClipFormat::H264Mp4 => AudioCodecOut::Aac,
        ClipFormat::ProResMov => AudioCodecOut::PcmS16,
    };
    let rate = match codec {
        AudioCodecOut::Aac if filmcraft_aac::sample_rate_index(sr).is_none() => FALLBACK_RATE,
        _ => sr,
    };
    let mut pipe = Pipe::new(codec, out_ch, sr, rate)?;
    let mut have = 0u64; // frames queued, at the source rate
    let mut got_any = false;
    let mut folded: Vec<f32> = Vec::new();
    for b in reader.samples_from(start) {
        if cancel.load(Ordering::Relaxed) {
            return Err(ExportClipError::Cancelled);
        }
        let b = b.map_err(|e| ExportClipError::Decode(format!("audio: {e}")))?;
        let frames = b.samples.len() / ch;
        if frames == 0 {
            continue;
        }
        got_any = true;
        let pos = ((b.time - start) * f64::from(sr)).round();
        let pos = if pos.is_finite() { pos.clamp(-1e12, 1e12) as i64 } else { i64::try_from(have).unwrap_or(i64::MAX) };
        // gap → silence (bounded by the range); overlap → skip
        let gap = u64::try_from(pos.saturating_sub(i64::try_from(have).unwrap_or(i64::MAX))).unwrap_or(0).min(total.saturating_sub(have));
        pipe.silence(gap, cancel)?;
        have += gap;
        let skip = usize::try_from(i64::try_from(have).unwrap_or(i64::MAX).saturating_sub(pos)).unwrap_or(0);
        let room = usize::try_from(total.saturating_sub(have)).unwrap_or(usize::MAX);
        folded.clear();
        for f in b.samples.chunks_exact(ch).skip(skip).take(room) {
            fold(f, out_ch, &mut folded);
        }
        have += (folded.len() / out_ch) as u64;
        pipe.push(&folded, cancel)?;
        if have >= total {
            break;
        }
    }
    if !got_any {
        return Ok(ClipAudio::default());
    }
    // the sound is as long as the picture it goes with
    pipe.silence(total.saturating_sub(have), cancel)?;
    Ok(ClipAudio { track: Some(pipe.finish(cancel)?), note: None })
}

/// A clip with an audio track this build can't read: noted. A clip without one: nothing to say.
fn unreadable(src: &Path, reason: String) -> ClipAudio {
    match lcc_video::probe(src) {
        Ok(info) if info.has_audio => ClipAudio { track: None, note: Some(AudioNote::Undecodable { reason }) },
        _ => ClipAudio::default(),
    }
}

/// Folded source-rate frames in, encoded packets out: rate conversion (when the encoder's rate differs) and the
/// encoder, block by block.
struct Pipe {
    out_ch: usize,
    resampler: StreamResampler,
    coder: Coder,
    converted: Vec<f32>,
}

impl Pipe {
    fn new(codec: AudioCodecOut, out_ch: usize, src_rate: u32, rate: u32) -> Result<Self, ExportClipError> {
        let coder = match codec {
            AudioCodecOut::Aac => Coder::Aac(Box::new(AacStream::new(rate, out_ch)?)),
            AudioCodecOut::PcmS16 => Coder::Pcm(PcmStream::new(rate, out_ch)),
        };
        Ok(Self { out_ch, resampler: StreamResampler::new(out_ch, src_rate, rate), coder, converted: Vec::new() })
    }

    /// Interleaved `out_ch` frames at the source rate.
    fn push(&mut self, folded: &[f32], cancel: &AtomicBool) -> Result<(), ExportClipError> {
        self.converted.clear();
        self.resampler.push(folded, &mut self.converted);
        self.coder.push(&self.converted, cancel)
    }

    fn silence(&mut self, frames: u64, cancel: &AtomicBool) -> Result<(), ExportClipError> {
        let mut left = frames;
        while left > 0 {
            let n = left.min(SILENCE_CHUNK);
            let zeros = vec![0.0f32; (n as usize).saturating_mul(self.out_ch)];
            self.push(&zeros, cancel)?;
            left -= n;
        }
        Ok(())
    }

    fn finish(mut self, cancel: &AtomicBool) -> Result<EncodedAudioTrack, ExportClipError> {
        self.converted.clear();
        self.resampler.finish(&mut self.converted);
        self.coder.push(&self.converted, cancel)?;
        self.coder.finish()
    }
}

/// Encode caller-held interleaved PCM (`channels` 1–2, −1..1, e.g. slideshow music) for `format`:
/// AAC for MP4 (48 kHz fallback off AAC rates), 16-bit PCM for MOV.
pub fn encode_pcm_track(
    pcm: &[f32],
    channels: usize,
    rate: u32,
    format: ClipFormat,
    cancel: &AtomicBool,
) -> Result<EncodedAudioTrack, ExportClipError> {
    if !(1..=2).contains(&channels) || !(8_000..=192_000).contains(&rate) {
        return Err(ExportClipError::BadOptions(format!("audio {channels} channels at {rate} Hz is not supported")));
    }
    let frames = pcm.len() / channels;
    if frames as f64 > MAX_RANGE_SECONDS * f64::from(rate) {
        return Err(ExportClipError::BadOptions("the audio is too long".into()));
    }
    let clean: Vec<f32> =
        pcm.get(..frames * channels).unwrap_or_default().iter().map(|v| if v.is_finite() { v.clamp(-1.0, 1.0) } else { 0.0 }).collect();
    match format {
        ClipFormat::H264Mp4 => {
            let out = if filmcraft_aac::sample_rate_index(rate).is_none() { FALLBACK_RATE } else { rate };
            let pcm = if out == rate { clean } else { lcc_video::resample(&clean, channels, rate, out) };
            encode_aac(&pcm, channels, out, cancel)
        }
        ClipFormat::ProResMov => encode_pcm(&clean, channels, rate, cancel),
    }
}

/// Fold one frame to `out_ch` channels (WAV order beyond stereo: L R C LFE Ls Rs …).
fn fold(f: &[f32], out_ch: usize, out: &mut Vec<f32>) {
    let g = |i: usize| f.get(i).copied().filter(|v| v.is_finite()).unwrap_or(0.0);
    let (l, r) = match f.len() {
        0 => (0.0, 0.0),
        1 => (g(0), g(0)),
        2 => (g(0), g(1)),
        _ => {
            let (c, ls, rs) = (g(2), g(4), g(5));
            let norm = 1.0 / (1.0 + 2.0 * MINUS_3DB);
            ((g(0) + MINUS_3DB * (c + ls)) * norm * 1.5, (g(1) + MINUS_3DB * (c + rs)) * norm * 1.5)
        }
    };
    if out_ch == 1 {
        out.push(l);
    } else {
        out.push(l.clamp(-1.0, 1.0));
        out.push(r.clamp(-1.0, 1.0));
    }
}

/// The encoder side of a [`Pipe`].
enum Coder {
    Aac(Box<AacStream>),
    Pcm(PcmStream),
}

impl Coder {
    fn push(&mut self, pcm: &[f32], cancel: &AtomicBool) -> Result<(), ExportClipError> {
        match self {
            Coder::Aac(a) => a.push(pcm, cancel),
            Coder::Pcm(p) => p.push(pcm, cancel),
        }
    }

    fn finish(self) -> Result<EncodedAudioTrack, ExportClipError> {
        match self {
            Coder::Aac(a) => a.finish(),
            Coder::Pcm(p) => Ok(p.finish()),
        }
    }
}

fn too_long() -> ExportClipError {
    ExportClipError::BadOptions(format!(
        "the clip's sound is too long to export in one movie (over {} MiB encoded): trim it",
        MAX_ENCODED_BYTES >> 20
    ))
}

/// AAC-LC encoding fed in any block size: whole 1024-frame blocks go to the encoder, the rest waits.
struct AacStream {
    enc: filmcraft_aac::Encoder,
    ch: usize,
    rate: u32,
    pending: Vec<f32>,
    aus: Vec<Vec<u8>>,
    bytes: usize,
}

impl AacStream {
    fn new(rate: u32, ch: usize) -> Result<Self, ExportClipError> {
        let cfg = filmcraft_aac::EncoderConfig::cbr(rate, ch, AAC_BPS_PER_CHANNEL * ch as u32);
        let enc = filmcraft_aac::Encoder::new(cfg).map_err(|e| ExportClipError::Encode(format!("audio: {e}")))?;
        Ok(Self { enc, ch, rate, pending: Vec::new(), aus: Vec::new(), bytes: 0 })
    }

    fn push(&mut self, pcm: &[f32], cancel: &AtomicBool) -> Result<(), ExportClipError> {
        self.pending.extend_from_slice(pcm);
        let block = 1024 * self.ch;
        let pending = std::mem::take(&mut self.pending);
        let mut taken = 0;
        while pending.len() - taken >= block {
            if cancel.load(Ordering::Relaxed) {
                return Err(ExportClipError::Cancelled);
            }
            self.encode(pending.get(taken..taken + block).unwrap_or(&[]))?;
            taken += block;
        }
        self.pending = pending.get(taken..).unwrap_or(&[]).to_vec();
        Ok(())
    }

    fn encode(&mut self, frames: &[f32]) -> Result<(), ExportClipError> {
        let mut planar: Vec<Vec<f32>> = vec![Vec::with_capacity(frames.len() / self.ch.max(1)); self.ch];
        for f in frames.chunks_exact(self.ch) {
            for (p, v) in planar.iter_mut().zip(f) {
                p.push(*v);
            }
        }
        let refs: Vec<&[f32]> = planar.iter().map(Vec::as_slice).collect();
        for au in self.enc.encode(&refs) {
            self.bytes = self.bytes.saturating_add(au.len());
            self.aus.push(au);
        }
        if self.bytes > MAX_ENCODED_BYTES {
            return Err(too_long());
        }
        Ok(())
    }

    fn finish(mut self) -> Result<EncodedAudioTrack, ExportClipError> {
        let rest = std::mem::take(&mut self.pending);
        if !rest.is_empty() {
            self.encode(&rest)?;
        }
        self.aus.extend(self.enc.flush());
        Ok(EncodedAudioTrack {
            codec: AudioCodecOut::Aac,
            sample_rate: self.rate,
            channels: self.ch,
            priming: self.enc.priming_samples(),
            asc: self.enc.audio_specific_config(),
            packets: self.aus.into_iter().map(|data| AudioPacket { data, duration: 1024 }).collect(),
        })
    }
}

/// 16-bit PCM packets of [`PCM_CHUNK`] frames fed in any block size.
struct PcmStream {
    rate: u32,
    ch: usize,
    pending: Vec<f32>,
    packets: Vec<AudioPacket>,
    bytes: usize,
}

impl PcmStream {
    fn new(rate: u32, ch: usize) -> Self {
        Self { rate, ch, pending: Vec::new(), packets: Vec::new(), bytes: 0 }
    }

    fn push(&mut self, pcm: &[f32], cancel: &AtomicBool) -> Result<(), ExportClipError> {
        self.pending.extend_from_slice(pcm);
        let chunk = PCM_CHUNK * self.ch;
        let pending = std::mem::take(&mut self.pending);
        let mut taken = 0;
        while pending.len() - taken >= chunk {
            if cancel.load(Ordering::Relaxed) {
                return Err(ExportClipError::Cancelled);
            }
            self.packet(pending.get(taken..taken + chunk).unwrap_or(&[]));
            taken += chunk;
        }
        self.pending = pending.get(taken..).unwrap_or(&[]).to_vec();
        if self.bytes > MAX_ENCODED_BYTES { Err(too_long()) } else { Ok(()) }
    }

    fn packet(&mut self, c: &[f32]) {
        let data: Vec<u8> = c.iter().flat_map(|v| ((v.clamp(-1.0, 1.0) * 32767.0).round() as i16).to_le_bytes()).collect();
        self.bytes = self.bytes.saturating_add(data.len());
        self.packets.push(AudioPacket { data, duration: (c.len() / self.ch.max(1)) as u32 });
    }

    fn finish(mut self) -> EncodedAudioTrack {
        let rest = std::mem::take(&mut self.pending);
        if !rest.is_empty() {
            self.packet(&rest);
        }
        EncodedAudioTrack {
            codec: AudioCodecOut::PcmS16,
            sample_rate: self.rate,
            channels: self.ch,
            priming: 0,
            asc: Vec::new(),
            packets: self.packets,
        }
    }
}

fn encode_aac(pcm: &[f32], ch: usize, rate: u32, cancel: &AtomicBool) -> Result<EncodedAudioTrack, ExportClipError> {
    let mut s = AacStream::new(rate, ch)?;
    s.push(pcm, cancel)?;
    s.finish()
}

fn encode_pcm(pcm: &[f32], ch: usize, rate: u32, cancel: &AtomicBool) -> Result<EncodedAudioTrack, ExportClipError> {
    let mut s = PcmStream::new(rate, ch);
    s.push(pcm, cancel)?;
    Ok(s.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_downmixes_and_keeps_stereo() {
        let mut o = Vec::new();
        fold(&[0.5, -0.5], 2, &mut o);
        fold(&[0.25], 2, &mut o);
        fold(&[f32::NAN, 1.0, 0.0, 0.0, 0.0, 0.0], 2, &mut o);
        assert_eq!(&o[..4], &[0.5, -0.5, 0.25, 0.25]);
        assert_eq!(o[4], 0.0);
        assert!(o[5] > 0.5 && o[5] <= 1.0);
    }

    #[test]
    fn caller_pcm_encodes_and_bad_shapes_are_errors() {
        let no = AtomicBool::new(false);
        let pcm: Vec<f32> = (0..48_000 * 2).map(|i| (i as f32 * 0.01).sin() * 0.3).collect();
        let t = encode_pcm_track(&pcm, 2, 44_100, ClipFormat::H264Mp4, &no).unwrap();
        assert_eq!(t.codec, AudioCodecOut::Aac);
        assert!(!t.packets.is_empty());
        let t = encode_pcm_track(&[f32::NAN, 2.0], 2, 22_050, ClipFormat::ProResMov, &no).unwrap();
        assert_eq!(t.packets[0].data, vec![0, 0, 0xff, 0x7f]);
        assert!(encode_pcm_track(&pcm, 3, 48_000, ClipFormat::H264Mp4, &no).is_err());
        assert!(encode_pcm_track(&pcm, 2, 0, ClipFormat::H264Mp4, &no).is_err());
    }

    #[test]
    fn pcm_chunks_cover_every_frame() {
        let t = encode_pcm(&vec![0.5; 10_000 * 2], 2, 48_000, &AtomicBool::new(false)).unwrap();
        assert_eq!(t.packets.iter().map(|p| p.duration).sum::<u32>(), 10_000);
        assert_eq!(t.packets.iter().map(|p| p.data.len()).sum::<usize>(), 40_000);
    }

    #[test]
    fn cancel_stops_the_pcm_path_as_it_does_the_aac_path() {
        let yes = AtomicBool::new(true);
        let pcm = vec![0.5f32; 10_000 * 2];
        assert!(matches!(encode_pcm(&pcm, 2, 48_000, &yes), Err(ExportClipError::Cancelled)));
        assert!(matches!(encode_pcm_track(&pcm, 2, 48_000, ClipFormat::ProResMov, &yes), Err(ExportClipError::Cancelled)));
    }
}
