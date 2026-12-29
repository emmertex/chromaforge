//! Audio export from a non-MP4 source: a 440 Hz stereo AAC tone in Matroska (FilmCraft has no
//! Opus/AC-3 encoder; the post-decode export path is codec-independent). Exports a trimmed range
//! to MP4 (AAC-LC) and ProRes MOV (16-bit PCM); checks length, pitch, A/V sync.
#![cfg(not(target_arch = "wasm32"))]

use std::f32::consts::TAU;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use lcc_video_export::{ClipExportOptions, ClipFormat, export_clip};

const W: u32 = 64;
const H: u32 = 48;
const FPS: u32 = 25;
const FRAMES: u32 = 50;
const SR: u32 = 48_000;
const HZ: f32 = 440.0;
const TRIM: (f64, f64) = (0.4, 1.6);

/// An empty Temp folder of the test's own, removed when the test ends.
fn scratch(name: &str) -> lcc_testkit::TempDir {
    lcc_testkit::TempDir::new(&format!("lcc-video-export-audio-{name}"))
}

fn tone(t: f64) -> f32 {
    (t as f32 * HZ * TAU).sin() * 0.5
}

/// 2 s of grey H.264 plus the stereo AAC tone, in Matroska (codec delay signalled).
fn mkv_clip(path: &Path) {
    use filmcraft_matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
    let mut cfg = filmcraft_h264enc::EncoderConfig::new(W, H, FPS, 1);
    cfg.format = filmcraft_h264enc::PacketFormat::LengthPrefixed;
    cfg.aud = false;
    cfg.keyint = 10;
    let mut enc = filmcraft_h264enc::Encoder::new(cfg).unwrap();
    let (y, c) = (vec![126u8; (W * H) as usize], vec![128u8; (W * H / 4) as usize]);
    let mut ps = Vec::new();
    for i in 0..FRAMES {
        let f = filmcraft_h264enc::YuvFrame { y: &y, u: &c, v: &c, y_stride: W as usize, uv_stride: (W / 2) as usize };
        ps.extend(enc.encode(&f, i64::from(i)).unwrap());
    }
    ps.extend(enc.flush());
    let mut a = filmcraft_aac::Encoder::new(filmcraft_aac::EncoderConfig::cbr(SR, 2, 160_000)).unwrap();
    let s: Vec<f32> = (0..(SR * FRAMES / FPS) as usize).map(|k| tone(k as f64 / f64::from(SR))).collect();
    let mut aus = Vec::new();
    for chunk in s.chunks(1024) {
        aus.extend(a.encode(&[chunk, chunk]));
    }
    aus.extend(a.flush());

    let frame_ns = 1_000_000_000 / u64::from(FPS);
    let mut v = TrackSpec::new(TrackKind::Video, "V_MPEG4/ISO/AVC");
    v.codec_private = enc.avcc();
    v.video_size = Some((W, H));
    v.default_duration_ns = Some(frame_ns);
    let mut at = TrackSpec::new(TrackKind::Audio, "A_AAC");
    at.codec_private = a.audio_specific_config();
    at.audio = Some((f64::from(SR), 2, None));
    let delay = u64::from(a.priming_samples()) * 1_000_000_000 / u64::from(SR);
    at.codec_delay_ns = delay;
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![v, at], MuxOptions::default()).unwrap();
    let au_ns = |k: usize| (k as u64 * 1024 * 1_000_000_000 / u64::from(SR)) as i64;
    let (mut vi, mut ai) = (0, 0);
    while vi < ps.len() || ai < aus.len() {
        let vt = ps.get(vi).map(|p| p.dts * frame_ns as i64);
        if vt.is_some_and(|t| ai >= aus.len() || t <= au_ns(ai)) {
            let p = &ps[vi];
            w.write_frame(0, p.pts * frame_ns as i64, p.keyframe, &p.data, Some(frame_ns)).unwrap();
            vi += 1;
        } else {
            w.write_frame(1, au_ns(ai) - delay as i64, true, &aus[ai], None).unwrap();
            ai += 1;
        }
    }
    std::fs::write(path, w.finish().unwrap().into_inner()).unwrap();
}

fn export(src: &Path, format: ClipFormat, dir: &Path) -> PathBuf {
    let out = dir.join(format!("out.{}", format.extension()));
    let opts = ClipExportOptions { format, quality: 60, max_side: None, out: out.clone() };
    let rep = export_clip(src, (TRIM.0, Some(TRIM.1)), &|_| {}, &opts, &AtomicBool::new(false), &|_| {}).unwrap();
    assert!(rep.has_audio);
    out
}

/// Pitch, length and sync of the exported left channel (output time 0 = source time TRIM.0).
fn check(left: &[f32]) {
    let len = left.len() as f64 / f64::from(SR);
    assert!((len - (TRIM.1 - TRIM.0)).abs() < 1.0 / f64::from(FPS), "audio length {len}");
    // pitch: zero crossings over the middle second
    let mid = &left[SR as usize / 10..SR as usize * 11 / 10];
    let crossings = mid.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count();
    assert!((crossings as f32 - 2.0 * HZ).abs() <= 4.0, "{crossings} zero crossings in 1 s");
    // sync: best lag against the source tone at the in point, well under one frame (1920 samples)
    let corr = |lag: i32| {
        let (mut xy, mut xx, mut yy) = (0f32, 0f32, 0f32);
        for (k, &x) in mid.iter().enumerate() {
            let y = tone(TRIM.0 + (k as f64 + f64::from(SR / 10) + f64::from(lag)) / f64::from(SR));
            xy += x * y;
            xx += x * x;
            yy += y * y;
        }
        xy / (xx.sqrt() * yy.sqrt()).max(1e-9)
    };
    // the tone's period is ~109 samples, so search half a period around 0 (a 1 ms Matroska
    // timestamp rounding is within it)
    let (lag, c) = (-54..=54).map(|l| (l, corr(l))).fold((0, -1.0), |a, b| if b.1 > a.1 { b } else { a });
    assert!(c > 0.95, "correlation {c} at lag {lag}");
    assert!(lag.abs() <= 48, "audio is {lag} samples off");
}

#[test]
fn matroska_audio_exports_to_mp4_as_aac_in_sync() {
    let dir = scratch("mp4");
    let src = dir.join("in.mkv");
    mkv_clip(&src);
    let out = export(&src, ClipFormat::H264Mp4, &dir);
    let mut r = lcc_video::AudioReader::open(&out).unwrap();
    assert_eq!(r.info().codec, "aac");
    assert_eq!(r.info().channels, 2);
    let pcm = r.read_range(0.0, None).unwrap();
    let left: Vec<f32> = pcm.iter().step_by(2).copied().collect();
    check(&left);
}

#[test]
fn matroska_audio_exports_to_prores_mov_as_pcm_in_sync() {
    let dir = scratch("mov");
    let src = dir.join("in.mkv");
    mkv_clip(&src);
    let out = export(&src, ClipFormat::ProResMov, &dir);
    let f = std::fs::File::open(&out).unwrap();
    let file = filmcraft_isobmff::open(&f).unwrap();
    let ti = file.track_of_kind(filmcraft_isobmff::TrackKind::Audio).unwrap();
    let t = &file.tracks[ti];
    let Some(filmcraft_isobmff::CodecConfig::Pcm(p)) = t.codec() else { panic!("not PCM") };
    assert_eq!((p.bits, p.channels, p.sample_rate as u32), (16, 2, SR));
    assert_eq!(t.edit_offset, 0);
    let mut bytes = Vec::new();
    for i in 0..t.samples.len() {
        bytes.extend(file.read_sample(&f, ti, i).unwrap());
    }
    let left: Vec<f32> = bytes.as_chunks::<4>().0.iter().map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32768.0).collect();
    check(&left);
}

/// A Matroska clip of `secs` seconds of grey H.264 at 1 fps with the audio track `audio` (codec id, rate,
/// channels, bits, one `block` of bytes per second, as Matroska writes frames).
fn mkv_with_audio(path: &Path, secs: u32, audio: (&str, u32, u8, Option<u32>), block: &[u8]) {
    use filmcraft_matroska::{MkvWriter, MuxOptions, TrackKind, TrackSpec};
    let mut cfg = filmcraft_h264enc::EncoderConfig::new(W, H, 1, 1);
    cfg.format = filmcraft_h264enc::PacketFormat::LengthPrefixed;
    cfg.aud = false;
    cfg.keyint = 10;
    let mut enc = filmcraft_h264enc::Encoder::new(cfg).unwrap();
    let (y, c) = (vec![126u8; (W * H) as usize], vec![128u8; (W * H / 4) as usize]);
    let mut ps = Vec::new();
    for i in 0..secs {
        let f = filmcraft_h264enc::YuvFrame { y: &y, u: &c, v: &c, y_stride: W as usize, uv_stride: (W / 2) as usize };
        ps.extend(enc.encode(&f, i64::from(i)).unwrap());
    }
    ps.extend(enc.flush());
    let frame_ns = 1_000_000_000u64;
    let mut v = TrackSpec::new(TrackKind::Video, "V_MPEG4/ISO/AVC");
    v.codec_private = enc.avcc();
    v.video_size = Some((W, H));
    v.default_duration_ns = Some(frame_ns);
    let mut at = TrackSpec::new(TrackKind::Audio, audio.0);
    at.audio = Some((f64::from(audio.1), u64::from(audio.2), audio.3.map(u64::from)));
    let mut w = MkvWriter::new(Cursor::new(Vec::new()), vec![v, at], MuxOptions::default()).unwrap();
    for (i, p) in ps.iter().enumerate() {
        w.write_frame(0, p.pts * frame_ns as i64, p.keyframe, &p.data, Some(frame_ns)).unwrap();
        if (i as u32) < secs {
            w.write_frame(1, i as i64 * frame_ns as i64, true, block, None).unwrap();
        }
    }
    std::fs::write(path, w.finish().unwrap().into_inner()).unwrap();
}

#[test]
fn sound_the_clip_has_but_cannot_be_decoded_is_reported_not_dropped_silently() {
    let dir = scratch("undecodable");
    let src = dir.join("flac.mkv");
    // FLAC is not decoded here (docs/video.md); the container has the track
    mkv_with_audio(&src, 4, ("A_FLAC", 48_000, 2, None), &[0u8; 64]);
    let no = AtomicBool::new(false);
    let a = lcc_video_export::encode_audio_range(&src, 0.0, 3.0, ClipFormat::H264Mp4, &no).unwrap();
    assert!(a.track.is_none());
    let Some(lcc_video_export::AudioNote::Undecodable { reason }) = a.note else { panic!("no note: {:?}", a.note) };
    assert!(!reason.is_empty());
    // the export itself still writes the movie, and the report says what it left out
    let out = dir.join("out.mp4");
    let opts = ClipExportOptions { format: ClipFormat::H264Mp4, quality: 60, max_side: None, out: out.clone() };
    let rep = export_clip(&src, (0.0, Some(3.0)), &|_| {}, &opts, &AtomicBool::new(false), &|_| {}).unwrap();
    assert!(!rep.has_audio && matches!(rep.audio_note, Some(lcc_video_export::AudioNote::Undecodable { .. })), "{rep:?}");
    assert!(out.exists());
    // sound with nothing of it in the range is not a loss: no note
    let silent = dir.join("silent.mp4");
    let opts = ClipExportOptions { out: silent, ..opts };
    let src = dir.join("grey.mkv");
    // (a PCM track whose blocks are empty: nothing of the sound lies in the range, and nothing was lost)
    mkv_with_audio(&src, 4, ("A_PCM/INT/LIT", 48_000, 2, Some(16)), &[]);
    let rep = export_clip(&src, (0.0, Some(3.0)), &|_| {}, &opts, &AtomicBool::new(false), &|_| {}).unwrap();
    assert_eq!(rep.audio_note, None, "{rep:?}");
}

#[test]
fn sound_longer_than_one_read_is_exported_whole() {
    // 3700 s of 8 kHz mono PCM (59 MB), past `MAX_RANGE_SECONDS` (3600 s), which the export used to cut the
    // sound at, with the picture going on and nothing said
    let secs = 3700u32;
    let dir = scratch("long");
    let src = dir.join("long.mkv");
    let block: Vec<u8> = (0..8000u32).flat_map(|k| (((k % 100) as i16 - 50) * 100).to_le_bytes()).collect();
    mkv_with_audio(&src, secs, ("A_PCM/INT/LIT", 8_000, 1, Some(16)), &block);
    let a = lcc_video_export::encode_audio_range(&src, 0.0, f64::from(secs), ClipFormat::ProResMov, &AtomicBool::new(false)).unwrap();
    let track = a.track.expect("sound");
    assert_eq!((track.sample_rate, track.channels), (8_000, 1));
    let frames: u64 = track.packets.iter().map(|p| u64::from(p.duration)).sum();
    assert_eq!(frames, u64::from(secs) * 8_000, "every second of the range, past the read limit");
    assert!(frames > (lcc_video::MAX_RANGE_SECONDS * 8_000.0) as u64);
    // a cancel is honoured while it runs
    let stop = AtomicBool::new(true);
    assert!(matches!(
        lcc_video_export::encode_audio_range(&src, 0.0, f64::from(secs), ClipFormat::ProResMov, &stop),
        Err(lcc_video_export::ExportClipError::Cancelled)
    ));
}
