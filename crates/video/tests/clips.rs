//! Synthetic H.264 MP4 clips generated in-test (filmcraft-h264enc + Mp4Writer): probe fields,
//! frame colour, seek accuracy, and malformed files that must never panic.
#![cfg(not(target_arch = "wasm32"))]

use std::io::Cursor;
use std::path::Path;

use filmcraft_h264enc::{ColorConfig, Encoder, EncoderConfig, PacketFormat, RateControl, YuvFrame};
use filmcraft_isobmff::{AvcConfig, Brand, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
use lcc_video::{FrameReader, VideoError, poster, probe};

mod common;
use common::clean;

struct Clip {
    w: u32,
    h: u32,
    frames: usize,
    fps: (u32, u32),
    bframes: u8,
    keyint: u32,
    color: ColorConfig,
    /// VUI sample aspect ratio.
    sar: (u16, u16),
    /// Frames the track's edit list cuts off the start (the clip is not re-encoded).
    skip: i64,
    /// The sample entry's `pasp` box (hSpacing, vSpacing).
    pasp: Option<(u32, u32)>,
}

impl Clip {
    fn new(w: u32, h: u32, frames: usize) -> Self {
        Clip { w, h, frames, fps: (30, 1), bframes: 0, keyint: 250, color: ColorConfig::default(), sar: (1, 1), skip: 0, pasp: None }
    }
}

/// The path of a file `name` in a Temp folder of its own, removed when the test ends.
fn scratch(name: &str) -> lcc_testkit::TempFile {
    lcc_testkit::TempFile::new(&format!("lcc-video-tests-{name}"), name)
}

/// Encode `clip`, frame k's planes given by `pic(k) -> (y, u, v)` (full planes), into an MP4.
fn write_clip(clip: &Clip, pic: impl Fn(usize) -> (Vec<u8>, Vec<u8>, Vec<u8>)) -> Vec<u8> {
    let mut cfg = EncoderConfig::new(clip.w, clip.h, clip.fps.0, clip.fps.1);
    cfg.format = PacketFormat::LengthPrefixed;
    cfg.bframes = clip.bframes;
    cfg.keyint = clip.keyint;
    cfg.scenecut = false;
    cfg.rate = RateControl::Crf(12.0);
    cfg.color = clip.color;
    cfg.threads = 1;
    cfg.sar = clip.sar;
    let mut enc = Encoder::new(cfg).expect("encoder");
    let den = clip.fps.1 as i64;
    let mut packets = Vec::new();
    for k in 0..clip.frames {
        let (y, u, v) = pic(k);
        let f = YuvFrame { y: &y, u: &u, v: &v, y_stride: clip.w as usize, uv_stride: clip.w as usize / 2 };
        packets.extend(enc.encode(&f, k as i64 * den).expect("encode"));
    }
    packets.extend(enc.flush());
    let avcc = AvcConfig::parse(&enc.avcc()).expect("avcC");
    let mut entry = SampleEntry::avc(avcc, clip.w as u16, clip.h as u16);
    if let (Some(pasp), Some(video)) = (clip.pasp, entry.video.as_mut()) {
        video.pixel_aspect = Some(pasp);
    }
    let mut mux = Mp4Writer::new(Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).expect("writer");
    let shift = clip.bframes as i64 * den;
    let mut tc = TrackConfig::new(entry, clip.fps.0);
    if shift > 0 || clip.skip > 0 {
        tc.media_start = Some(shift + clip.skip * den);
    }
    let t = mux.add_track(tc).expect("track");
    for (k, p) in packets.iter().enumerate() {
        let off = p.pts - k as i64 * den + shift;
        mux.write_sample(t, WriteSample { data: &p.data, duration: clip.fps.1, composition_offset: off as i32, is_sync: p.keyframe })
            .expect("sample");
    }
    mux.finish().expect("finish").into_inner()
}

fn flat(clip: &Clip, y: u8, u: u8, v: u8) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let (w, h) = (clip.w as usize, clip.h as usize);
    (vec![y; w * h], vec![u; w * h / 4], vec![v; w * h / 4])
}

/// BT.709 limited-range Y'CbCr of an sRGB-encoded colour (0..1).
fn ycbcr709(r: f32, g: f32, b: f32) -> (u8, u8, u8) {
    let (kr, kb) = (0.2126f32, 0.0722f32);
    let y = kr * r + (1.0 - kr - kb) * g + kb * b;
    let cb = (b - y) / (2.0 * (1.0 - kb));
    let cr = (r - y) / (2.0 * (1.0 - kr));
    let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    (q(16.0 + 219.0 * y), q(128.0 + 224.0 * cb), q(128.0 + 224.0 * cr))
}

fn srgb_to_linear(v: f32) -> f32 {
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn mean(img: &lcc_raster::Rgb32f) -> [f32; 3] {
    let n = img.data.len().max(1) as f32;
    let s = img.data.iter().fold([0f32; 3], |a, p| [a[0] + p[0], a[1] + p[1], a[2] + p[2]]);
    s.map(|v| v / n)
}

fn save(name: &str, bytes: &[u8]) -> lcc_testkit::TempFile {
    let p = scratch(name);
    std::fs::write(&p, bytes).expect("write clip");
    p
}

#[test]
fn probe_reports_the_stream() {
    let clip = Clip { fps: (30000, 1001), ..Clip::new(160, 96, 12) };
    let path = save("probe.mp4", &write_clip(&clip, |_| flat(&clip, 120, 128, 128)));
    let info = probe(&path).expect("probe");
    assert_eq!((info.width, info.height), (160, 96));
    assert_eq!((info.fps_num, info.fps_den), (30000, 1001));
    assert_eq!(info.codec, "h264");
    assert!(!info.has_audio);
    assert!(info.decodable && !info.hdr);
    assert_eq!(info.rotation, 0);
    let expect = 12.0 * 1001.0 / 30000.0;
    assert!((info.duration - expect).abs() < 1e-3, "{}", info.duration);
}

#[test]
fn flat_colours_decode_to_their_linear_values() {
    let colours = [(0.8f32, 0.2f32, 0.1f32), (0.1, 0.6, 0.3), (0.5, 0.5, 0.5), (0.2, 0.3, 0.9)];
    let clip = Clip { keyint: 1, ..Clip::new(64, 64, colours.len()) };
    let path = save(
        "flat.mp4",
        &write_clip(&clip, |k| {
            let (r, g, b) = colours[k];
            let (y, u, v) = ycbcr709(r, g, b);
            flat(&clip, y, u, v)
        }),
    );
    let mut rd = FrameReader::open(&path).expect("open");
    for (k, &(r, g, b)) in colours.iter().enumerate() {
        let f = rd.frame_at(k as f64 / 30.0, None).expect("frame");
        assert_eq!((f.image.width, f.image.height), (64, 64));
        let m = mean(&f.image);
        let want = [r, g, b].map(srgb_to_linear);
        for c in 0..3 {
            assert!((m[c] - want[c]).abs() < 0.02, "frame {k} channel {c}: {} vs {}", m[c], want[c]);
        }
    }
}

#[test]
fn gradient_is_monotonic_and_scaled_decode_bounds_the_side() {
    let clip = Clip::new(256, 128, 3);
    let path = save(
        "ramp.mp4",
        &write_clip(&clip, |_| {
            let (w, h) = (clip.w as usize, clip.h as usize);
            let y: Vec<u8> = (0..w * h).map(|i| (16 + (i % w) * 219 / (w - 1)) as u8).collect();
            (y, vec![128; w * h / 4], vec![128; w * h / 4])
        }),
    );
    let mut rd = FrameReader::open(&path).expect("open");
    let f = rd.frame_at(0.0, None).expect("frame");
    let row: Vec<f32> = (0..256).step_by(16).map(|x| f.image.data[64 * 256 + x][1]).collect();
    assert!(row.windows(2).all(|p| p[1] >= p[0] - 0.005), "{row:?}");
    assert!(row[0] < 0.01 && *row.last().expect("row") > 0.8, "{row:?}");
    let small = rd.frame_at(0.0, Some(64)).expect("draft");
    assert!(small.image.width <= 64 && small.image.height <= 64);
    assert_eq!(small.image.width, 64);
    let p = poster(&path, None, 32).expect("poster");
    assert!(p.image.width <= 32);
}

/// A clip trimmed by edit list without re-encoding: the samples before the edit's start stay in
/// the file as decoding references but are not shown. Frame times, the first frame, the
/// duration and seeking all start at the edit.
#[test]
fn edit_list_trim_hides_the_lead_in() {
    for (bframes, keyint) in [(0u8, 10u32), (2, 10), (2, 250)] {
        let clip = Clip { bframes, keyint, skip: 3, ..Clip::new(64, 48, 30) };
        let path = save(&format!("edit{bframes}-{keyint}.mp4"), &write_clip(&clip, |k| flat(&clip, 30 + 6 * k as u8, 128, 128)));
        let info = probe(&path).expect("probe");
        // duration on the axis of the frame times: 27 frames shown
        assert!((info.duration - 27.0 / 30.0).abs() < 1e-6, "bframes {bframes}: duration {}", info.duration);
        let mut rd = FrameReader::open(&path).expect("open");
        let times = rd.frame_times();
        assert_eq!(times.len(), 27, "bframes {bframes}");
        assert!(times[0].abs() < 1e-9 && (times[26] - 26.0 / 30.0).abs() < 1e-6, "{times:?}");
        // the first shown frame is the 4th coded one; the last frame ends exactly at the duration
        assert_eq!(which(&rd.frame_at(0.0, None).expect("first").image), 3, "bframes {bframes}");
        assert_eq!(which(&rd.frame_at(-1.0, None).expect("before").image), 3);
        assert_eq!(which(&rd.frame_at(26.0 / 30.0 + 0.01, None).expect("last").image), 29);
        assert!((times[26] + 1.0 / 30.0 - info.duration).abs() < 1e-6);
        // playback from the start walks the 27 shown frames in order
        let got: Vec<usize> = rd.frames_from(0.0, Some(32)).map(|f| which(&f.expect("frame").image)).collect();
        assert_eq!(got, (3..30).collect::<Vec<_>>(), "bframes {bframes}");
        // a mid-clip seek counts from the edit start too
        assert_eq!(which(&rd.frame_at(10.0 / 30.0 + 0.01, None).expect("mid").image), 13);
    }
    // no edit: untouched
    let clip = Clip::new(64, 48, 30);
    let path = save("edit-none.mp4", &write_clip(&clip, |k| flat(&clip, 30 + 6 * k as u8, 128, 128)));
    assert!((probe(&path).expect("probe").duration - 1.0).abs() < 1e-6);
    assert_eq!(FrameReader::open(&path).expect("open").frame_times().len(), 30);
}

/// `max_side` is where the frame ends up, not just an upper bound: 256 px at 192 used to come back
/// at 128 (decimated by 2, then upscaled by every caller that wanted 192).
#[test]
fn scaled_decode_lands_on_max_side() {
    let clip = Clip::new(256, 128, 2);
    let path = save("sides.mp4", &write_clip(&clip, |_| flat(&clip, 120, 128, 128)));
    let mut rd = FrameReader::open(&path).expect("open");
    let size = |rd: &mut FrameReader, m: Option<u32>| {
        let f = rd.frame_at(0.0, m).expect("frame");
        (f.image.width, f.image.height)
    };
    // at, just below and just above whole decimation factors (256 / 64 = 4, 256 / 100 = 2.56)
    assert_eq!(size(&mut rd, Some(64)), (64, 32));
    assert_eq!(size(&mut rd, Some(100)), (100, 50));
    assert_eq!(size(&mut rd, Some(192)), (192, 96));
    assert_eq!(size(&mut rd, Some(255)), (255, 128));
    // at or above the clip's size, or unlimited: untouched, never scaled up
    assert_eq!(size(&mut rd, Some(256)), (256, 128));
    assert_eq!(size(&mut rd, Some(4096)), (256, 128));
    assert_eq!(size(&mut rd, None), (256, 128));
    // the content survives the scaling: a flat frame stays flat
    let f = rd.frame_at(0.0, Some(192)).expect("frame");
    let m = mean(&f.image);
    let full = mean(&rd.frame_at(0.0, None).expect("frame").image);
    for c in 0..3 {
        assert!((m[c] - full[c]).abs() < 0.01, "channel {c}");
    }
}

/// Each frame k has luma 30 + 6k: the decoded mean identifies which frame came back.
fn which(img: &lcc_raster::Rgb32f) -> usize {
    let g = mean(img)[1];
    // invert the sRGB curve and the limited-range mapping
    let v = if g <= 0.0031308 { g * 12.92 } else { 1.055 * g.powf(1.0 / 2.4) - 0.055 };
    let y = 16.0 + 219.0 * v;
    ((y - 30.0) / 6.0).round().max(0.0) as usize
}

fn seek_clip(bframes: u8, name: &str) -> lcc_testkit::TempFile {
    let clip = Clip { bframes, keyint: 10, ..Clip::new(64, 48, 30) };
    save(name, &write_clip(&clip, |k| flat(&clip, 30 + 6 * k as u8, 128, 128)))
}

#[test]
fn seeking_returns_the_frame_at_the_time() {
    for bframes in [0u8, 2] {
        let path = seek_clip(bframes, &format!("seek{bframes}.mp4"));
        let mut rd = FrameReader::open(&path).expect("open");
        assert_eq!(rd.frame_times().len(), 30);
        // random order, backwards, across GOPs, mid-frame times
        for k in [17usize, 3, 29, 0, 10, 9, 11, 25, 24, 5] {
            let t = k as f64 / 30.0 + 0.01;
            let f = rd.frame_at(t, None).expect("frame");
            assert_eq!(which(&f.image), k, "bframes {bframes}, t {t}");
            assert!((f.time - k as f64 / 30.0).abs() < 1e-6, "time {}", f.time);
        }
        // sequential playback reuses the decoder
        for k in 0..30 {
            let f = rd.frame_at(k as f64 / 30.0, Some(32)).expect("play");
            assert_eq!(which(&f.image), k, "bframes {bframes} play");
        }
        // next_frame continues after frame_at without re-seeking, across GOPs, in order
        rd.frame_at(7.0 / 30.0, None).expect("frame 7");
        for k in 8..30 {
            let f = rd.next_frame(Some(32)).expect("next").expect("a frame");
            assert_eq!(which(&f.image), k, "bframes {bframes} next");
        }
        assert!(rd.next_frame(None).expect("end").is_none());
        // seek + frames_from: backwards and forwards
        let got: Vec<usize> = rd.frames_from(12.0 / 30.0 + 0.01, Some(16)).map(|f| which(&f.expect("frame").image)).collect();
        assert_eq!(got, (12..30).collect::<Vec<_>>(), "bframes {bframes}");
        rd.seek(2.0 / 30.0);
        assert_eq!(which(&rd.next_frame(None).expect("2").expect("frame").image), 2);
        rd.seek(f64::NAN);
        assert_eq!(which(&rd.next_frame(None).expect("0").expect("frame").image), 0);
        // out of range times clamp
        assert_eq!(which(&rd.frame_at(99.0, None).expect("end").image), 29);
        assert_eq!(which(&rd.frame_at(-5.0, None).expect("start").image), 0);
        assert_eq!(which(&rd.frame_at(f64::NAN, None).expect("nan").image), 0);
    }
}

/// Every call returns a value or a clean error; a decoder that panicked (caught as `Internal`)
/// fails.
fn no_panic(path: &Path) {
    clean("probe", probe(path));
    if let Some(mut r) = clean("open", FrameReader::open(path)) {
        clean("frame 0", r.frame_at(0.0, Some(32)));
        clean("frame 0.5", r.frame_at(0.5, None));
    }
    clean("poster", poster(path, Some(0.2), 16));
}

/// Offset of the first `kind` box's start in an MP4, searched at box boundaries.
fn find_box(b: &[u8], kind: &[u8; 4]) -> usize {
    b.windows(4).position(|w| w == kind).expect("box present") - 4
}

/// `bytes` (an MP4 with one track) with its `tkhd` display matrix set to rotate by `quarter_turns`
/// clockwise: 16.16 fixed point `[a, b, c, d]` in the matrix's first four places.
fn rotated_by(bytes: &[u8], quarter_turns: u8) -> Vec<u8> {
    let mut b = bytes.to_vec();
    let tkhd = find_box(&b, b"tkhd");
    assert_eq!(b[tkhd + 8], 0, "version 0 box");
    // size, type, version+flags, creation, modification, track id, reserved, duration, reserved (8),
    // layer, group, volume, reserved: the matrix follows
    let m = tkhd + 48;
    let one = 0x1_0000i32;
    let abcd: [i32; 4] = match quarter_turns {
        0 => [one, 0, 0, one],
        1 => [0, one, -one, 0],
        2 => [-one, 0, 0, -one],
        _ => [0, -one, one, 0],
    };
    for (slot, v) in [(0, abcd[0]), (1, abcd[1]), (3, abcd[2]), (4, abcd[3])] {
        b[m + slot * 4..m + slot * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    b
}

/// A clip with bright top and dark bottom, rotated by its container: the quarter-turn swaps the
/// display size, the pixels turn the way the matrix says, and the pixel aspect turns with them.
#[test]
fn container_rotation_turns_size_pixels_and_pixel_aspect() {
    let clip = Clip::new(64, 32, 2);
    let (w, h) = (64usize, 32usize);
    let top_bright = |_k: usize| {
        let y: Vec<u8> = (0..w * h).map(|i| if i / w < h / 2 { 200 } else { 40 }).collect();
        (y, vec![128u8; w * h / 4], vec![128u8; w * h / 4])
    };
    let base = write_clip(&clip, top_bright);
    // mean green of the four quadrants of a decoded frame: (top, bottom, left, right)
    let halves = |img: &lcc_raster::Rgb32f| {
        let (iw, ih) = (img.width, img.height);
        let avg = |x0: usize, x1: usize, y0: usize, y1: usize| {
            let mut s = 0.0;
            for y in y0..y1 {
                for x in x0..x1 {
                    s += img.data[y * iw + x][1];
                }
            }
            s / ((x1 - x0) * (y1 - y0)) as f32
        };
        (avg(0, iw, 0, ih / 2), avg(0, iw, ih / 2, ih), avg(0, iw / 2, 0, ih), avg(iw / 2, iw, 0, ih))
    };
    for turns in 0..4u8 {
        let path = save(&format!("rot{turns}.mp4"), &rotated_by(&base, turns));
        let info = probe(&path).expect("probe");
        let odd = turns % 2 == 1;
        assert_eq!(info.rotation, turns, "rotation");
        assert_eq!((info.width, info.height), if odd { (32, 64) } else { (64, 32) }, "turns {turns}");
        assert_eq!((info.coded_width, info.coded_height), (info.width, info.height));
        let f = FrameReader::open(&path).expect("open").frame_at(0.0, None).expect("frame");
        assert_eq!((f.image.width as u32, f.image.height as u32), (info.width, info.height), "turns {turns}");
        let (top, bottom, left, right) = halves(&f.image);
        // the bright half of the picture (the source's top) ends up where a clockwise turn puts it
        match turns {
            0 => assert!(top > bottom + 0.3, "{top} {bottom}"),
            1 => assert!(right > left + 0.3, "{left} {right}"),
            2 => assert!(bottom > top + 0.3, "{top} {bottom}"),
            _ => assert!(left > right + 0.3, "{left} {right}"),
        }
    }
    // 4:3 pixels on a quarter turn: the stretched axis turns with the picture (96x64 shown 128x64
    // unrotated, 64x128 rotated), in the probe and in the frame
    let anamorphic = Clip { sar: (4, 3), ..Clip::new(96, 64, 2) };
    let wide = write_clip(&anamorphic, |_| flat(&anamorphic, 120, 128, 128));
    for (turns, shown) in [(0u8, (128u32, 64u32)), (1, (64, 128)), (2, (128, 64)), (3, (64, 128))] {
        let path = save(&format!("rot-sar{turns}.mp4"), &rotated_by(&wide, turns));
        let info = probe(&path).expect("probe");
        assert_eq!((info.width, info.height), shown, "turns {turns}");
        assert_eq!((info.par_num, info.par_den), (4, 3));
        let f = FrameReader::open(&path).expect("open").frame_at(0.0, None).expect("frame");
        assert_eq!((f.image.width as u32, f.image.height as u32), shown, "turns {turns}");
    }
}

/// An HLG clip (colour in the stream's VUI): HLG reference white (75 % signal, Y' 16 + 0.75 * 219
/// in limited range) is tone-mapped to a bit under SDR white, and the clip says it is HDR.
#[test]
fn hlg_vui_clip_is_reported_and_tone_mapped() {
    let color = ColorConfig { primaries: 9, transfer: 18, matrix: 9, full_range: false };
    let clip = Clip { color, ..Clip::new(64, 64, 2) };
    let white = (16.0 + 0.75 * 219.0f32).round() as u8;
    let path = save("hlg.mp4", &write_clip(&clip, |_| flat(&clip, white, 128, 128)));
    let info = probe(&path).expect("probe");
    let f = FrameReader::open(&path).expect("open").frame_at(0.0, None).expect("frame");
    let g = mean(&f.image)[1];
    assert!((0.70..=0.85).contains(&g), "HLG reference white decodes to {g}");
    assert!(info.hdr, "frames are tone-mapped, so the clip is HDR");
}

/// Two sources of one pixel aspect ratio: the container's `pasp` box wins over the stream's VUI
/// (4:3 pixels in the VUI, 16:11 in `pasp`: 16:11), and each stands alone. A container saying 1:1
/// is "square" and lets the stream's value through: pinned as it is, not as it might be.
#[test]
fn container_pixel_aspect_beats_the_stream_vui() {
    let par = |name: &str, sar: (u16, u16), pasp: Option<(u32, u32)>| {
        let clip = Clip { sar, pasp, ..Clip::new(96, 64, 2) };
        let info = probe(&save(name, &write_clip(&clip, |_| flat(&clip, 120, 128, 128)))).expect("probe");
        (info.par_num, info.par_den, info.width, info.height)
    };
    assert_eq!(par("par-both.mp4", (4, 3), Some((16, 11))), (16, 11, 140, 64));
    assert_eq!(par("par-pasp.mp4", (1, 1), Some((16, 11))), (16, 11, 140, 64));
    assert_eq!(par("par-vui.mp4", (4, 3), None), (4, 3, 128, 64));
    assert_eq!(par("par-none.mp4", (1, 1), None), (1, 1, 96, 64));
    // pasp 1:1 reads as "no ratio", so the stream's still applies
    assert_eq!(par("par-square.mp4", (4, 3), Some((1, 1))), (4, 3, 128, 64));
    // out-of-range container ratios are ignored the same way (see reduce_par's edge test): the VUI's stays
    assert_eq!(par("par-absurd.mp4", (4, 3), Some((9, 1))), (4, 3, 128, 64));
    // 8:1 is the widest accepted
    assert_eq!(par("par-edge.mp4", (1, 1), Some((8, 1))), (8, 1, 768, 64));
}

/// A clip whose video timescale or sample durations are zero is an error, not a made-up 30 fps
/// (`Table` used to swap a zero time base for 1/30 s and `rate` for 30 fps).
#[test]
fn zero_timescale_is_an_error_not_a_made_up_rate() {
    let clip = Clip::new(64, 48, 10);
    let good = write_clip(&clip, |_| flat(&clip, 120, 128, 128));
    assert!(probe(&save("ts-good.mp4", &good)).is_ok());
    // mdhd (version 0): size, type, version+flags, creation, modification, then the timescale
    let mdhd = find_box(&good, b"mdhd");
    assert_eq!(&good[mdhd + 8..mdhd + 12], &[0, 0, 0, 0], "version 0 box");
    let mut zero_scale = good.clone();
    zero_scale[mdhd + 20..mdhd + 24].copy_from_slice(&0u32.to_be_bytes());
    let path = save("ts-zero.mp4", &zero_scale);
    assert!(matches!(probe(&path), Err(VideoError::Invalid(_) | VideoError::Unsupported(_))), "{:?}", probe(&path));
    assert!(FrameReader::open(&path).is_err());
    // a single sample has no frame step to measure: the 30 fps default is documented, and the frame still decodes
    let one = Clip::new(64, 48, 1);
    let path = save("ts-one.mp4", &write_clip(&one, |_| flat(&one, 120, 128, 128)));
    let info = probe(&path).expect("probe");
    assert_eq!((info.fps_num, info.fps_den), (30, 1));
    assert!(FrameReader::open(&path).expect("open").frame_at(0.0, None).is_ok());
}

/// The never-crash tests fail on a caught decoder panic (`Internal`), not only on a real one.
#[test]
fn a_caught_decoder_panic_fails_the_never_crash_tests() {
    assert!(std::panic::catch_unwind(|| clean("x", Err::<(), _>(VideoError::Internal("boom".into())))).is_err());
    assert!(clean("x", Err::<(), _>(VideoError::Decode("bad".into()))).is_none());
    assert_eq!(clean("x", Ok::<_, VideoError>(3)), Some(3));
}

#[test]
fn truncated_and_garbage_files_never_panic() {
    let good =
        write_clip(&Clip { keyint: 5, ..Clip::new(64, 48, 10) }, |k| (vec![40 + k as u8 * 10; 64 * 48], vec![128; 64 * 12], vec![100; 64 * 12]));
    let p = scratch("fuzz.mp4");
    // truncations across the whole file (the fuzz harness below covers the head)
    let mut cuts: Vec<usize> = (0..good.len()).step_by(97).collect();
    cuts.extend([0, 1, 7, 8, 16, good.len() - 1]);
    for n in cuts {
        std::fs::write(&p, &good[..n]).expect("write");
        no_panic(&p);
    }
    // structured mutation (sizes, counts and magic values included), with a hang watchdog
    common::fuzz_clip("clips.mp4", &good, 200, no_panic);
    // pure garbage and empty files
    let mut rng = lcc_fuzzkit::Rng::new(0x9e37_79b9);
    for len in [0usize, 4, 64, 4096] {
        let b: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
        std::fs::write(&p, &b).expect("write");
        assert!(probe(&p).is_err());
        no_panic(&p);
    }
    // a missing file is an I/O error
    assert!(matches!(probe(&scratch("missing.mp4")), Err(VideoError::Io(_))));
}

#[test]
fn anamorphic_vui_sar_is_shown_at_display_aspect() {
    // 4:3 pixels (HDV-style 1440 → 1920): 96×64 stored, 128×64 shown
    let clip = Clip { sar: (4, 3), ..Clip::new(96, 64, 3) };
    let path = save("sar.mp4", &write_clip(&clip, |_| flat(&clip, 120, 128, 128)));
    let info = probe(&path).expect("probe");
    assert_eq!((info.par_num, info.par_den), (4, 3));
    assert_eq!((info.coded_width, info.coded_height), (96, 64));
    assert_eq!((info.width, info.height), (128, 64));
    assert!(!info.interlaced);
    let mut rd = FrameReader::open(&path).expect("open");
    let f = rd.frame_at(0.0, None).expect("frame");
    assert_eq!((f.image.width, f.image.height), (128, 64));
    let f = rd.frame_at(0.0, Some(64)).expect("small");
    assert_eq!((f.image.width, f.image.height), (64, 32));
    // square pixels are untouched
    let sq = Clip::new(96, 64, 2);
    let path = save("square.mp4", &write_clip(&sq, |_| flat(&sq, 120, 128, 128)));
    let info = probe(&path).expect("probe");
    assert_eq!((info.par_num, info.par_den, info.width, info.coded_width), (1, 1, 96, 96));
}
