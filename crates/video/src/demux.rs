//! Containers: MP4/MOV, Matroska/WebM, MPEG-TS/M2TS/MTS (and MPEG program/elementary streams),
//! MXF. Each is reduced to a [`Clip`]: stream facts, the codec to decode with, and a sample
//! [`Table`] in one shape, so seeking and decoding are container-independent.
//!
//! Matroska and TS/MXF video mapping follow `filmcraft-codecs` (MIT OR Apache-2.0) as of
//! storytold/filmcraft `156086dc87282026aeec33f8a220e4629bccbe31` (the revision pinned when the
//! mapping was added, commit `2fa7ceabd`, 2026-10-12); how much is literal was not recorded at
//! the time, so treat it as adapted code. Credit and licence text: `NOTICE`.

use std::path::Path;

use filmcraft_isobmff::CodecConfig;

use crate::colour::{self, Codes};
use crate::decode::{self, Codec};
use crate::source::FileSource;
use crate::{VideoError, VideoInfo};

/// Bound on open-GOP back-steps when looking for a decodable start (leading pictures).
const MAX_GOP_STEPS: usize = 8;

/// The video samples in decode order, with presentation times in units of `tb` seconds.
pub struct Table {
    /// Presentation time of each sample; samples that are never shown (leading pictures before
    /// the first random-access point) have a unique negative value below every shown one.
    pub pts: Vec<i64>,
    pub key: Vec<bool>,
    /// Shown samples sorted by presentation time.
    pub order: Vec<usize>,
    /// Seconds per pts unit, as (num, den).
    pub tb: (u64, u64),
}

impl Table {
    fn new(pts: Vec<i64>, key: Vec<bool>, tb: (u64, u64), shown: impl Fn(usize) -> bool) -> Self {
        let mut order: Vec<usize> = (0..pts.len()).filter(|&i| shown(i)).collect();
        order.sort_by_key(|&i| (pts.get(i).copied().unwrap_or(0), i));
        let tb = if tb.0 == 0 || tb.1 == 0 { (1, 30) } else { tb };
        Table { pts, key, order, tb }
    }

    pub fn seconds(&self, pts: i64) -> f64 {
        pts as f64 * self.tb.0 as f64 / self.tb.1 as f64
    }

    pub fn units(&self, t: f64) -> i64 {
        let u = (t * self.tb.1 as f64 / self.tb.0 as f64).round();
        if u.is_finite() { u.clamp(-(i64::MAX as f64) / 2.0, i64::MAX as f64 / 2.0) as i64 } else { 0 }
    }

    pub fn pts(&self, i: usize) -> Option<i64> {
        self.pts.get(i).copied()
    }

    /// The shown sample displayed at `u` (the last one starting at or before it; the first one
    /// for earlier times).
    pub fn sample_at(&self, u: i64) -> Option<usize> {
        let k = self.order.partition_point(|&i| self.pts.get(i).is_some_and(|&p| p <= u));
        self.order.get(k.saturating_sub(1)).copied()
    }

    /// The sample decoding must start from to reach sample `i`: the preceding sync sample, or an
    /// earlier one when `i` is a leading picture of an open GOP (shown before its sync sample).
    pub fn sync_before(&self, i: usize) -> usize {
        let mut i = i.min(self.key.len().saturating_sub(1));
        let target = self.pts(i);
        for _ in 0..MAX_GOP_STEPS {
            let key = (0..=i).rev().find(|&k| self.key.get(k).copied().unwrap_or(false)).unwrap_or(0);
            match (target, self.pts(key)) {
                (Some(t), Some(kp)) if key > 0 && t < kp => i = key - 1,
                _ => return key,
            }
        }
        (0..=i).rev().find(|&k| self.key.get(k).copied().unwrap_or(false)).unwrap_or(0)
    }

    pub fn len(&self) -> usize {
        self.pts.len()
    }
}

/// A track's time base (seconds per pts unit as num/den) from the file: a zero in it is a damaged
/// header, and an error rather than a stand-in (a clip read at a made-up 1/30 s per unit looks
/// fine and is wrong everywhere: durations, frame rate, seek times).
fn file_time_base(num: u64, den: u64) -> Result<(u64, u64), VideoError> {
    if num == 0 || den == 0 {
        return Err(VideoError::Invalid("the video track's time scale is zero".into()));
    }
    Ok((num, den))
}

pub enum Container {
    Mp4 {
        file: Box<filmcraft_isobmff::Mp4File>,
        track: usize,
    },
    Mkv {
        file: Box<filmcraft_matroska::MkvFile>,
        track: usize,
    },
    /// Each sample's stream units, one range per picture: consecutive access units without their
    /// own timestamp (a PAFF field pair, or the later pictures of one PES packet) are one sample.
    Ts {
        file: Box<filmcraft_mpegts::File>,
        stream: usize,
        units: Vec<std::ops::Range<usize>>,
    },
    /// MPEG-1/2 video elementary stream, read whole (capped) at open.
    Es {
        data: Vec<u8>,
        units: Vec<std::ops::Range<usize>>,
    },
    Mxf {
        file: Box<filmcraft_mxf::MxfFile>,
        track: usize,
    },
}

pub struct Clip {
    pub src: FileSource,
    pub container: Container,
    pub info: VideoInfo,
    /// The container's colour description, overriding the stream's.
    pub colr: Option<Codes>,
    /// None when the video can't be decoded; `unsupported` says why.
    pub codec: Option<Codec>,
    pub unsupported: Option<String>,
    pub table: Table,
}

impl Clip {
    pub fn read(&self, i: usize) -> Result<Vec<u8>, VideoError> {
        let invalid = |e: String| VideoError::Invalid(e);
        match &self.container {
            Container::Mp4 { file, track } => file.read_sample(&self.src, *track, i).map_err(demux_error),
            Container::Mkv { file, track } => file.read_sample(&self.src, *track, i).map_err(mkv_error),
            Container::Ts { file, stream, units } => {
                let r = units.get(i).ok_or_else(|| invalid("sample index".into()))?.clone();
                let mut out = Vec::new();
                for u in r {
                    let unit = file.read_unit(&self.src, *stream, u).map_err(ts_error)?;
                    if out.len().saturating_add(unit.len()) > MAX_SAMPLE_BYTES {
                        return Err(invalid(format!("MPEG-TS sample larger than {} MB", MAX_SAMPLE_BYTES >> 20)));
                    }
                    out.extend_from_slice(&unit);
                }
                Ok(out)
            }
            Container::Es { data, units } => {
                let r = units.get(i).ok_or_else(|| invalid("sample index".into()))?;
                data.get(r.clone()).map(<[u8]>::to_vec).ok_or_else(|| invalid("access unit out of range".into()))
            }
            Container::Mxf { file, track } => file.read_sample(&self.src, *track, i).map_err(mxf_error),
        }
    }
}

/// A demuxer's read error as ours: an I/O failure stays [`VideoError::Io`] (a truncated or vanished
/// file, an offline drive, a copy in progress: the caller may retry or say the file is unreadable),
/// whatever the container; the rest is a malformed file. Every container goes through one of
/// these four, so the same fault gives the same variant for MP4, Matroska, TS and MXF.
pub fn demux_error(e: filmcraft_isobmff::Error) -> VideoError {
    match e {
        filmcraft_isobmff::Error::Io(e) => VideoError::Io(e.to_string()),
        e => VideoError::Invalid(e.to_string()),
    }
}

pub fn mkv_error(e: filmcraft_matroska::Error) -> VideoError {
    match e {
        filmcraft_matroska::Error::Io(e) => VideoError::Io(e.to_string()),
        e => VideoError::Invalid(format!("Matroska: {e}")),
    }
}

pub fn ts_error(e: filmcraft_mpegts::Error) -> VideoError {
    match e {
        filmcraft_mpegts::Error::Io(e) => VideoError::Io(e.to_string()),
        filmcraft_mpegts::Error::NotMpeg => VideoError::Invalid("not an MPEG stream".into()),
        e => VideoError::Invalid(format!("MPEG-TS: {e}")),
    }
}

pub fn mxf_error(e: filmcraft_mxf::Error) -> VideoError {
    match e {
        filmcraft_mxf::Error::Io(e) => VideoError::Io(e.to_string()),
        filmcraft_mxf::Error::Unsupported(s) => VideoError::Unsupported(format!("MXF: {s}")),
        e => VideoError::Invalid(format!("MXF: {e}")),
    }
}

fn io(path: &Path, e: std::io::Error) -> VideoError {
    VideoError::Io(format!("{}: {e}", path.display()))
}

/// Largest MPEG video elementary stream read into memory (they have no index to seek with).
const MAX_ES_BYTES: u64 = 512 << 20;

pub fn open(path: &Path) -> Result<Clip, VideoError> {
    let src = FileSource::open(path).map_err(|e| io(path, e))?;
    let mut head = vec![0u8; src.len().min(64 << 10) as usize];
    src.read(0, &mut head).map_err(|e| io(path, e))?;
    let mut clip = open_container(src, &head)?;
    pixel_aspect(&mut clip);
    Ok(clip)
}

fn open_container(src: FileSource, head: &[u8]) -> Result<Clip, VideoError> {
    if head.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        open_mkv(src)
    } else if filmcraft_mxf::sniff(head) {
        open_mxf(src)
    } else if filmcraft_mpegts::sniff(head).is_some() {
        open_ts(src)
    } else if head.starts_with(&[0, 0, 1, 0xB3]) {
        open_es(src)
    } else {
        open_mp4(src)
    }
}

/// Reduce a pixel aspect ratio; None for 1:1, zero or absurd values (outside 1:8 .. 8:1).
pub fn reduce_par(n: u64, d: u64) -> Option<(u32, u32)> {
    if n == 0 || d == 0 || n == d || n > d.saturating_mul(8) || d > n.saturating_mul(8) {
        return None;
    }
    let g = gcd(n, d);
    Some((u32::try_from(n / g).ok()?, u32::try_from(d / g).ok()?))
}

/// The container's pixel aspect ratio (MP4 `pasp`, Matroska display size, MXF aspect ratio).
fn container_par(clip: &Clip, coded: (u32, u32)) -> Option<(u32, u32)> {
    match &clip.container {
        Container::Mp4 { file, track } => {
            let e = file.tracks.get(*track)?.entries.first()?;
            let (h, v) = e.video.as_ref()?.pixel_aspect?;
            reduce_par(h.into(), v.into())
        }
        Container::Mkv { file, track } => {
            let (n, d) = file.tracks.get(*track)?.video.as_ref()?.pixel_aspect();
            reduce_par(n.into(), d.into())
        }
        Container::Mxf { file, track } => {
            let ar = file.tracks.get(*track)?.picture.as_ref()?.aspect_ratio;
            let (n, d) = (u64::try_from(ar.num).ok()?, u64::try_from(ar.den).ok()?);
            // display aspect → PAR = DAR · h / w
            reduce_par(n.checked_mul(coded.1.into())?, d.checked_mul(coded.0.into())?)
        }
        Container::Ts { .. } | Container::Es { .. } => None,
    }
}

/// What a clip's bitstream says about itself.
#[derive(Default)]
struct StreamFacts {
    /// Sample aspect ratio (H.264 / HEVC VUI, MPEG-2 sequence header).
    par: Option<(u32, u32)>,
    /// Interlaced sequence (MPEG-2, H.264, ProRes, DNxHD). Interlaced HEVC (field-coded, SEI
    /// `pic_struct`) is not told apart: the HEVC decoder hands out the fields as separate pictures.
    interlaced: bool,
    /// The VUI's colour description (H.264, HEVC), under the container's own.
    vui: Option<Codes>,
}

fn bitstream_facts(clip: &Clip) -> StreamFacts {
    let first = || clip.table.order.first().and_then(|&i| clip.read(i).ok()).or_else(|| clip.read(0).ok());
    let vui_sar = |sar: (u16, u16)| reduce_par(sar.0.into(), sar.1.into());
    let codes = |primaries: u8, transfer: u8, matrix: u8, full_range: bool| Codes {
        primaries: primaries.into(),
        transfer: transfer.into(),
        matrix: matrix.into(),
        full_range: Some(full_range),
    };
    // (SAR, interlaced: frame_mbs_only_flag 0, colour)
    let h264 = |nal: &[u8]| -> StreamFacts {
        let Some(sps) = nal.get(1..).and_then(|b| filmcraft_h264::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(b)).ok()) else {
            return StreamFacts::default();
        };
        let vui = sps.vui.as_ref();
        StreamFacts {
            par: vui.and_then(|v| vui_sar(v.sar)),
            interlaced: !sps.frame_mbs_only,
            vui: vui.map(|v| codes(v.colour_primaries, v.transfer_characteristics, v.matrix_coefficients, v.full_range)),
        }
    };
    let hevc = |nal: &[u8]| -> StreamFacts {
        let Some(sps) = nal.get(2..).and_then(|b| filmcraft_hevc::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(b)).ok()) else {
            return StreamFacts::default();
        };
        let vui = sps.vui.as_ref();
        StreamFacts {
            par: vui.and_then(|v| vui_sar(v.sar)),
            interlaced: false,
            vui: vui.map(|v| codes(v.colour_primaries, v.transfer_characteristics, v.matrix_coefficients, v.full_range)),
        }
    };
    match &clip.codec {
        Some(Codec::H264 { avcc: Some(a) }) => {
            filmcraft_isobmff::AvcConfig::parse(a).ok().and_then(|c| c.sps.first().map(|n| h264(n))).unwrap_or_default()
        }
        Some(Codec::H264 { avcc: None }) => {
            let sample = first().unwrap_or_default();
            let nal = filmcraft_bitstream::annexb_nals(&sample).into_iter().find(|n| n.first().is_some_and(|h| h & 0x1f == 7)).map(<[u8]>::to_vec);
            nal.map_or_else(StreamFacts::default, |n| h264(&n))
        }
        Some(Codec::Hevc { hvcc: Some(c) }) => {
            let cfg = filmcraft_isobmff::HevcConfig::parse(c).ok();
            let nal = cfg.and_then(|c| c.arrays.into_iter().find(|a| a.nal_type == 33).and_then(|a| a.nalus.into_iter().next()));
            nal.map_or_else(StreamFacts::default, |n| hevc(&n))
        }
        Some(Codec::Hevc { hvcc: None }) => {
            let sample = first().unwrap_or_default();
            let nal = decode::hevc_annexb_sps(&sample);
            nal.map_or_else(StreamFacts::default, |n| hevc(&n))
        }
        Some(Codec::Mpeg2 { header }) => {
            let seq = filmcraft_mpeg2v::probe(header).or_else(|| first().and_then(|s| filmcraft_mpeg2v::probe(&s)));
            match seq {
                Some(q) => StreamFacts { par: reduce_par(q.sar.0.into(), q.sar.1.into()), interlaced: q.mpeg2 && !q.progressive_sequence, vui: None },
                None => StreamFacts::default(),
            }
        }
        // intra codecs: the scan type is in every frame header
        Some(Codec::ProRes) => StreamFacts {
            interlaced: first()
                .and_then(|s| filmcraft_prores::probe(&s).ok())
                .is_some_and(|h| h.interlace != filmcraft_prores::Interlace::Progressive),
            ..StreamFacts::default()
        },
        Some(Codec::Dnx) => {
            StreamFacts { interlaced: first().and_then(|s| filmcraft_dnx::probe(&s).ok()).is_some_and(|h| h.interlaced), ..StreamFacts::default() }
        }
        _ => StreamFacts::default(),
    }
}

/// Display size of a `w × h` picture with pixel aspect `par`: the wider-than-square axis is
/// stretched (anamorphic 1440×1080 at 4:3 → 1920×1080; 720×480 at 10:11 → 720×528).
pub fn display_size(w: u32, h: u32, par: (u32, u32)) -> (u32, u32) {
    let (n, d) = (u64::from(par.0.max(1)), u64::from(par.1.max(1)));
    let scale = |v: u32, a: u64, b: u64| u32::try_from((u64::from(v) * a + b / 2) / b).unwrap_or(v).max(1);
    if n > d {
        (scale(w, n, d), h)
    } else if n < d {
        (w, scale(h, d, n))
    } else {
        (w, h)
    }
}

/// Fill `par_*`, `coded_*` and `interlaced` and apply the pixel aspect to the display size.
fn pixel_aspect(clip: &mut Clip) {
    let rot = clip.info.rotation % 2 == 1;
    let (w, h) = if rot { (clip.info.height, clip.info.width) } else { (clip.info.width, clip.info.height) };
    let StreamFacts { par: bits, interlaced, vui } = bitstream_facts(clip);
    // container wins, then bitstream
    let par = container_par(clip, (w, h)).or(bits).unwrap_or((1, 1));
    let (dw, dh) = display_size(w, h, par);
    let i = &mut clip.info;
    (i.par_num, i.par_den, i.interlaced) = (par.0, par.1, interlaced);
    // frames are tone-mapped from the stream's own colour too (the container's overrides it), so the
    // flag says HDR for an HLG / PQ stream whose container has no colour box
    i.hdr |= colour::is_hdr(&colour::resolve(w, h, vui, clip.colr));
    (i.coded_width, i.coded_height) = if rot { (h, w) } else { (w, h) };
    (i.width, i.height) = if rot { (dh, dw) } else { (dw, dh) };
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.max(1)
}

/// A frame rate as a reduced (num, den), never zero.
fn rate(num: u64, den: u64) -> (u32, u32) {
    if num == 0 || den == 0 {
        return (30, 1);
    }
    let g = gcd(num, den);
    let (n, d) = (num / g, den / g);
    match (u32::try_from(n), u32::try_from(d)) {
        (Ok(n), Ok(d)) => (n, d),
        _ => {
            let f = n as f64 / d as f64;
            (((f * 1000.0).round().clamp(1.0, u32::MAX as f64)) as u32, 1000)
        }
    }
}

/// The most common positive step between consecutive presentation times (frame duration).
fn common_step(pts: &[i64], order: &[usize]) -> Option<u64> {
    let mut steps: Vec<u64> =
        order.windows(2).filter_map(|w| pts.get(*w.get(1)?)?.checked_sub(*pts.get(*w.first()?)?)).filter(|&d| d > 0).map(|d| d as u64).collect();
    steps.sort_unstable();
    let mut best = (0u64, 0usize);
    let mut i = 0;
    while let Some(&d) = steps.get(i) {
        let run = steps.get(i..).map_or(0, |r| r.iter().take_while(|&&x| x == d).count()).max(1);
        if run > best.1 {
            best = (d, run);
        }
        i += run;
    }
    (best.0 > 0).then_some(best.0)
}

#[allow(clippy::too_many_arguments)]
fn info(
    duration: f64,
    fps: (u32, u32),
    (w, h): (u32, u32),
    rotation: u8,
    codec: String,
    has_audio: bool,
    created: Option<String>,
    gps: Option<(f64, f64)>,
    hdr: bool,
    decodable: bool,
) -> VideoInfo {
    let (width, height) = if rotation % 2 == 1 { (h, w) } else { (w, h) };
    let duration = if duration.is_finite() && duration > 0.0 { duration } else { 0.0 };
    VideoInfo {
        duration,
        fps_num: fps.0,
        fps_den: fps.1,
        width,
        height,
        codec,
        has_audio,
        created,
        gps,
        rotation,
        hdr,
        decodable,
        coded_width: width,
        coded_height: height,
        par_num: 1,
        par_den: 1,
        interlaced: false,
    }
}

fn hdr_of(w: u32, h: u32, colr: Option<Codes>) -> bool {
    colr.is_some_and(|c| colour::is_hdr(&colour::resolve(w, h, None, Some(c))))
}

fn mp4_codec(c: &CodecConfig, fourcc: [u8; 4]) -> (String, Result<Codec, String>) {
    match c {
        CodecConfig::Avc(a) => {
            let r = match decode::h264_avcc_unsupported(a) {
                Some(VideoError::Unsupported(w)) => Err(w),
                _ => Ok(Codec::H264 { avcc: Some(a.to_bytes()) }),
            };
            ("h264".into(), r)
        }
        CodecConfig::Hevc(c) => {
            let r = match decode::hevc_hvcc_unsupported(c) {
                Some(VideoError::Unsupported(w)) => Err(w),
                _ => Ok(Codec::Hevc { hvcc: Some(c.to_bytes()) }),
            };
            ("hevc".into(), r)
        }
        CodecConfig::Av1(c) => ("av1".into(), Ok(Codec::Av1 { obus: c.config_obus.clone() })),
        CodecConfig::Vp9(_) => ("vp9".into(), Ok(Codec::Vp9)),
        CodecConfig::ProRes { .. } => ("prores".into(), Ok(Codec::ProRes)),
        CodecConfig::Apv(_) => ("apv".into(), Ok(Codec::Apv)),
        CodecConfig::Dnx { .. } => ("dnxhd".into(), Ok(Codec::Dnx)),
        _ if is_mpeg2_fourcc(&fourcc) => ("mpeg2".into(), Ok(Codec::Mpeg2 { header: Vec::new() })),
        _ => {
            let name = String::from_utf8_lossy(&fourcc).trim().to_string();
            let why = format!("{name} video");
            (name, Err(why))
        }
    }
}

/// QuickTime / MP4 sample entries carrying MPEG-1/2 video (XDCAM, IMX, HDV, generic).
fn is_mpeg2_fourcc(f: &[u8; 4]) -> bool {
    matches!(
        f,
        b"mp2v" | b"mpg2" | b"m2v1" | b"mpg1" | b"m1v " | b"m1v1" | b"mx3n" | b"mx4n" | b"mx5n" | b"mx3p" | b"mx4p" | b"mx5p" | b"xdhd" | b"xdh2"
    ) || matches!(f, [b'x', b'd', b'v' | b'5', _] | [b'h', b'd', b'v', _])
}

fn mp4_colr(c: &filmcraft_isobmff::ColorInfo) -> Option<Codes> {
    match *c {
        filmcraft_isobmff::ColorInfo::Nclx { primaries, transfer, matrix, full_range } => {
            Some(Codes { primaries, transfer, matrix, full_range: Some(full_range) })
        }
        filmcraft_isobmff::ColorInfo::Nclc { primaries, transfer, matrix } => Some(Codes { primaries, transfer, matrix, full_range: None }),
        filmcraft_isobmff::ColorInfo::Icc { .. } => None,
    }
}

fn open_mp4(src: FileSource) -> Result<Clip, VideoError> {
    use filmcraft_isobmff::TrackKind;
    let file = filmcraft_isobmff::open(&src).map_err(demux_error)?;
    let track = file.track_of_kind(TrackKind::Video).ok_or_else(|| VideoError::Invalid("no video track".into()))?;
    let t = file.tracks.get(track).ok_or_else(|| VideoError::Invalid("no video track".into()))?;
    let entry = t.entries.first().ok_or_else(|| VideoError::Invalid("video track without a sample description".into()))?;
    let (name, codec) = mp4_codec(&entry.codec, entry.format.0);
    let vp = entry.video.as_ref();
    // VP9 colour in vpcC; colr overrides
    let vpc = match &entry.codec {
        CodecConfig::Vp9(v) => Some(Codes {
            primaries: v.colour_primaries.into(),
            transfer: v.transfer_characteristics.into(),
            matrix: v.matrix_coefficients.into(),
            full_range: Some(v.full_range),
        }),
        _ => None,
    };
    let colr = vp.and_then(|v| v.color.as_ref()).and_then(mp4_colr).or(vpc);
    let (mut w, mut h) = vp.map_or((t.width, t.height), |v| (u32::from(v.width), u32::from(v.height)));
    if w == 0 || h == 0 {
        (w, h) = (t.width, t.height);
    }
    let rotation = t.display_rotation().unwrap_or(0);
    let pts: Vec<i64> = (0..t.samples.len()).map(|i| t.presentation_pts(i).or_else(|| t.samples.get(i).map(|s| s.pts)).unwrap_or(0)).collect();
    let key: Vec<bool> = t.samples.iter().map(|s| s.is_sync).collect();
    let shown = edit_shown(t, file.timescale);
    let table = Table::new(pts, key, file_time_base(1, u64::from(t.timescale))?, |i| shown.get(i).copied().unwrap_or(true));
    // the duration on the axis of the frame times (which count from the first shown frame): to the
    // end of the last shown frame, not the movie header's, which also spans a longer audio track
    // and the empty edit a late-starting video begins after
    let duration = mp4_frames_span(t, &table).unwrap_or_else(|| {
        if file.timescale > 0 && file.duration > 0 {
            file.duration as f64 / f64::from(file.timescale)
        } else if t.timescale > 0 {
            t.duration as f64 / f64::from(t.timescale)
        } else {
            0.0
        }
    });
    let fps = mp4_rate(t);
    let md = &file.metadata;
    let created =
        pick_created([md.get("com.apple.quicktime.creationdate"), md.get("©day"), md.get("date")], || header_created(&src, file.moov_offset));
    let gps = md.get("com.apple.quicktime.location.ISO6709").or_else(|| md.get("©xyz")).and_then(crate::parse_iso6709);
    let has_audio = file.track_of_kind(TrackKind::Audio).is_some();
    let (codec, unsupported) = split(codec, table.len());
    let info = info(duration, fps, (w, h), rotation, name, has_audio, created, gps, hdr_of(w, h, colr), codec.is_some());
    Ok(Clip { src, container: Container::Mp4 { file: Box::new(file), track }, info, colr, codec, unsupported, table })
}

/// Which samples the track's edit list shows. Samples wholly before the first non-empty edit's
/// `media_time` (the lead-in of a clip trimmed by edit list without re-encoding: mid-GOP starts,
/// QuickTime passthrough trims) are not shown, and neither are those starting at or after that
/// edit's end; they stay in the table as decoding references. Several non-empty edits (a spliced
/// track), no edit list or one that would hide every sample leave all samples shown.
fn edit_shown(t: &filmcraft_isobmff::Track, movie_timescale: u32) -> Vec<bool> {
    let all = vec![true; t.samples.len()];
    let mut edits = t.edits.iter().filter(|e| e.media_time >= 0);
    let (Some(edit), None) = (edits.next(), edits.next()) else { return all };
    let end = edit_end(edit.media_time, edit.segment_duration, t.timescale, movie_timescale);
    let shown: Vec<bool> =
        t.samples.iter().map(|s| s.pts.saturating_add(i64::from(s.duration)) > edit.media_time && end.is_none_or(|e| s.pts < e)).collect();
    if shown.iter().any(|&v| v) { shown } else { all }
}

/// Where an edit ends on the media's time axis: its start plus its length, which the file gives in the movie
/// timescale (1000 by default) and so rounded to it, converted to the media timescale and rounded to the
/// nearest tick: truncating it hid the last frame of a 24 fps clip written with a 1000 Hz movie timescale
/// (5 frames = 208 ms = 4.992 ticks, not 4), as of every length that is no whole number of milliseconds.
fn edit_end(media_time: i64, segment_duration: u64, media_timescale: u32, movie_timescale: u32) -> Option<i64> {
    if movie_timescale == 0 || segment_duration == 0 {
        return None;
    }
    let movie = i128::from(movie_timescale);
    let ticks = (i128::from(segment_duration) * i128::from(media_timescale) * 2 + movie) / (2 * movie);
    i64::try_from(i128::from(media_time).saturating_add(ticks)).ok()
}

/// Seconds from the first shown frame to the end of the last shown one (the later of their
/// ends, in presentation order), or None for a track without shown frames.
fn mp4_frames_span(t: &filmcraft_isobmff::Track, table: &Table) -> Option<f64> {
    let first = table.pts(*table.order.first()?)?;
    let end = table.order.iter().filter_map(|&i| Some(table.pts(i)?.saturating_add(i64::from(t.samples.get(i)?.duration)))).max()?;
    let span = table.seconds(end.saturating_sub(first));
    (span.is_finite() && span > 0.0).then_some(span)
}

/// A box header at `at`: (type, header length, box length); a length of 0 runs to `end`. The
/// header comes from FilmCraft's parser (32/64-bit sizes, `uuid` types, a size under the header
/// refused) rather than a copy of it.
fn box_header(src: &FileSource, at: u64, end: u64) -> Option<([u8; 4], u64, u64)> {
    let mut buf = [0u8; filmcraft_isobmff::boxes::BoxHeader::MAX_LEN];
    let n = usize::try_from(src.len().checked_sub(at)?).ok()?.min(buf.len());
    src.read(at, buf.get_mut(..n)?).ok()?;
    let h = filmcraft_isobmff::boxes::BoxHeader::parse(buf.get(..n)?).ok()?;
    let len = match h.size {
        Some(size) => size,
        None => end.checked_sub(at)?,
    };
    Some((h.kind.0, h.header_len, len))
}

/// The children of the `moov` box at `moov`: (first child, end).
fn moov_children(src: &FileSource, moov: u64) -> Option<(u64, u64)> {
    let (kind, head, len) = box_header(src, moov, src.len())?;
    if &kind != b"moov" {
        return None;
    }
    Some((moov.checked_add(head)?, moov.checked_add(len)?.min(src.len())))
}

/// The first `want` box among the boxes from `at` to `end`: (its payload, its end). Looks at no
/// more than 64 boxes; the boxes read here have a handful of children.
fn child_box(src: &FileSource, mut at: u64, end: u64, want: &[u8; 4]) -> Option<(u64, u64)> {
    for _ in 0..64 {
        let (kind, head, len) = box_header(src, at, end)?;
        let next = at.checked_add(len.max(head))?;
        if &kind == want {
            return Some((at.checked_add(head)?, next.min(end)));
        }
        at = next;
        if at >= end {
            return None;
        }
    }
    None
}

/// Whether a date tag names a day (`YYYY-MM-DD…`, `:` also accepted) and not just a year or junk.
fn names_a_day(s: &str) -> bool {
    let b = s.trim().as_bytes();
    let digits = |r: std::ops::Range<usize>| b.get(r).is_some_and(|d| d.iter().all(u8::is_ascii_digit));
    let sep = |i: usize| matches!(b.get(i), Some(b'-' | b':'));
    digits(0..4) && sep(4) && digits(5..7) && sep(7) && digits(8..10)
}

/// Whether a date tag is at least a year (`2026`, `2026-05…`).
fn names_a_year(s: &str) -> bool {
    let b = s.trim().as_bytes();
    b.get(..4).is_some_and(|d| d.iter().all(u8::is_ascii_digit)) && !b.get(4).is_some_and(u8::is_ascii_digit)
}

/// The clip's creation date from its date tags (`creationdate`, `©day`, `date`: in that order) and
/// the movie header (`header`, read only when no tag names a day): the first tag that names a day
/// wins; failing that the header's; a tag that is only a year is the last resort (it is no capture
/// time, but better than none); junk is dropped. A year-only or malformed tag used to win outright
/// and hide a good movie-header date.
fn pick_created(tags: [Option<&str>; 3], header: impl FnOnce() -> Option<String>) -> Option<String> {
    let tag = |ok: fn(&str) -> bool| tags.iter().flatten().find(|t| ok(t)).map(|t| (*t).to_string());
    tag(names_a_day).or_else(header).or_else(|| tag(names_a_year))
}

/// The capture time from the movie's header boxes when it has no date tag: a Nikon body's own
/// tags, else the movie header's.
fn header_created(src: &FileSource, moov: u64) -> Option<String> {
    nikon_created(src, moov).or_else(|| mvhd_created(src, moov))
}

/// The movie header's creation time (`mvhd`, seconds since 1904 in UTC; what exiftool calls
/// CreateDate) in this computer's time zone as RFC 3339, the only date many phones' MP4s carry.
/// `None` when unset (0), unreadable or outside 1970..=9999.
fn mvhd_created(src: &FileSource, moov: u64) -> Option<String> {
    let (at, end) = moov_children(src, moov)?;
    let (payload, _) = child_box(src, at, end, b"mvhd")?;
    let mut p = [0u8; 12];
    src.read(payload, p.get_mut(..1)?).ok()?;
    let wide = p.first() == Some(&1);
    src.read(payload, p.get_mut(..if wide { 12 } else { 8 })?).ok()?;
    let [_, _, _, _, a, b, c, d, e, f, g, h] = p;
    let secs = if wide { u64::from_be_bytes([a, b, c, d, e, f, g, h]) } else { u64::from(u32::from_be_bytes([a, b, c, d])) };
    if secs == 0 {
        return None;
    }
    local_rfc3339(i64::try_from(secs).ok()?.checked_sub(2_082_844_800)?)
}

/// A UTC instant (Unix seconds) as RFC 3339 in this computer's time zone, the one rule for every
/// container's UTC header time (MP4 `mvhd`, Matroska `DateUTC`): photos sort by clock time, and
/// phones, Canon and Nikon Z write UTC while the catalog's photo times are the camera's local
/// clock. Older Nikons write clock time as if UTC (hence their own tags first), old Sony shifts
/// by the zone offset. `None` outside 1970..=9999 (chrono's local zone lookup panics far outside
/// camera years).
fn local_rfc3339(unix: i64) -> Option<String> {
    if !(0..=253_402_300_799).contains(&unix) {
        return None;
    }
    let local = chrono::DateTime::from_timestamp(unix, 0)?.with_timezone(&chrono::Local);
    Some(local.to_rfc3339_opts(chrono::SecondsFormat::Secs, false))
}

/// The camera's clock time from a Nikon clip's own tags (`moov/udta/NCDT/NCTG`, CreateDate 0x11)
/// with its zone, as RFC 3339, or without a zone when the clip has none. Z bodies write the zone
/// as text (0x19, `-05:00`); older ones only in the World Time maker note (0x2000024: minutes
/// east of UTC, then 1 when daylight saving time is on).
fn nikon_created(src: &FileSource, moov: u64) -> Option<String> {
    use chrono::Datelike;
    let (at, end) = moov_children(src, moov)?;
    let (at, end) = child_box(src, at, end, b"udta")?;
    let (at, end) = child_box(src, at, end, b"NCDT")?;
    let (at, end) = child_box(src, at, end, b"NCTG")?;
    // ~1 KB in the clips seen; dates first
    let mut tags = vec![0u8; usize::try_from(end.checked_sub(at)?.min(64 * 1024)).ok()?];
    src.read(at, &mut tags).ok()?;
    let (mut created, mut zone, mut world) = (None, None, None);
    // entries: tag u32, type u16, count u16, values; big-endian, unpadded
    let mut rest = tags.as_slice();
    while let [t0, t1, t2, t3, y0, y1, n0, n1, data @ ..] = rest {
        let size = match u16::from_be_bytes([*y0, *y1]) {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 | 11 => 4,
            5 | 10 | 12 => 8,
            _ => break, // nothing after it can be found
        };
        let len = size * usize::from(u16::from_be_bytes([*n0, *n1]));
        let Some(value) = data.get(..len) else { break };
        match u32::from_be_bytes([*t0, *t1, *t2, *t3]) {
            0x11 => created = Some(value),
            0x19 => zone = Some(value),
            0x0200_0024 => world = Some(value),
            _ => {}
        }
        rest = data.get(len..).unwrap_or_default();
    }
    let text = |v: &[u8]| std::str::from_utf8(v).ok().map(|s| s.trim_end_matches('\0').trim().to_string());
    let clock = chrono::NaiveDateTime::parse_from_str(&text(created?)?, "%Y:%m:%d %H:%M:%S").ok()?;
    // the catalog's dates have four-digit years
    if !(0..=9999).contains(&clock.year()) {
        return None;
    }
    let minutes = zone.and_then(text).and_then(|z| z.parse::<chrono::FixedOffset>().ok()).map(|z| z.local_minus_utc() / 60).or_else(|| {
        let [a, b, dst, ..] = *world? else { return None };
        Some(i32::from(i16::from_be_bytes([a, b])) + if dst == 1 { 60 } else { 0 })
    });
    match minutes.filter(|m| m.abs() <= 14 * 60).and_then(|m| chrono::FixedOffset::east_opt(m * 60)) {
        Some(zone) => Some(clock.and_local_timezone(zone).single()?.to_rfc3339_opts(chrono::SecondsFormat::Secs, false)),
        None => Some(clock.format("%Y-%m-%dT%H:%M:%S").to_string()),
    }
}

/// Frame rate from the track timescale and the most common sample duration.
fn mp4_rate(t: &filmcraft_isobmff::Track) -> (u32, u32) {
    let durs: Vec<i64> = t.samples.iter().map(|s| i64::from(s.duration)).collect();
    // reuse the step histogram: cumulative durations are steps
    let mut acc = 0i64;
    let mut pts = Vec::with_capacity(durs.len() + 1);
    pts.push(0);
    for d in durs {
        acc = acc.saturating_add(d);
        pts.push(acc);
    }
    let order: Vec<usize> = (0..pts.len()).collect();
    match common_step(&pts, &order) {
        Some(step) => rate(u64::from(t.timescale), step),
        None => (30, 1),
    }
}

/// A codec with no samples to decode is unsupported too.
fn split(codec: Result<Codec, String>, samples: usize) -> (Option<Codec>, Option<String>) {
    match codec {
        Ok(_) if samples == 0 => (None, Some("the video track has no samples".into())),
        Ok(c) => (Some(c), None),
        Err(why) => (None, Some(why)),
    }
}

fn mkv_codec(c: &filmcraft_matroska::Codec, private: &[u8]) -> (String, Result<Codec, String>) {
    use filmcraft_matroska::Codec as M;
    match c {
        M::Avc { avcc } => {
            let r = match filmcraft_isobmff::AvcConfig::parse(avcc) {
                Ok(a) => match decode::h264_avcc_unsupported(&a) {
                    Some(VideoError::Unsupported(w)) => Err(w),
                    _ => Ok(Codec::H264 { avcc: Some(avcc.clone()) }),
                },
                Err(e) => Err(format!("H.264 configuration: {e}")),
            };
            ("h264".into(), r)
        }
        M::Hevc { hvcc } => {
            let r = match filmcraft_isobmff::HevcConfig::parse(hvcc).ok().as_ref().and_then(decode::hevc_hvcc_unsupported) {
                Some(VideoError::Unsupported(w)) => Err(w),
                _ => Ok(Codec::Hevc { hvcc: Some(hvcc.clone()) }),
            };
            ("hevc".into(), r)
        }
        M::Vp9 { .. } => ("vp9".into(), Ok(Codec::Vp9)),
        M::Av1 { av1c } => {
            let obus = filmcraft_isobmff::Av1Config::parse(av1c).map(|c| c.config_obus).unwrap_or_default();
            ("av1".into(), Ok(Codec::Av1 { obus }))
        }
        M::Apv { .. } => ("apv".into(), Ok(Codec::Apv)),
        M::ProRes { .. } => ("prores".into(), Ok(Codec::ProRes)),
        M::Other(id) if id == "V_MPEG2" || id == "V_MPEG1" => {
            ("mpeg2".into(), Ok(Codec::Mpeg2 { header: mpeg2_sequence_header(private).unwrap_or_default() }))
        }
        M::Vp8 => ("vp8".into(), Err("VP8 video".into())),
        M::Mjpeg => ("mjpeg".into(), Err("Motion JPEG video".into())),
        other => {
            let name = other.name().to_string();
            let why = format!("{name} video");
            (name, Err(why))
        }
    }
}

/// The track's `Colour` element as H.273 code points (unset fields are "unspecified").
fn mkv_colr(v: Option<&filmcraft_matroska::VideoInfo>) -> Option<Codes> {
    let col = v?.color.as_ref()?;
    let code = |c: Option<u64>| c.and_then(|c| u16::try_from(c).ok()).unwrap_or(2);
    let full_range = match col.range {
        Some(1) => Some(false),
        Some(2) => Some(true),
        _ => None,
    };
    Some(Codes { primaries: code(col.primaries), transfer: code(col.transfer_characteristics), matrix: code(col.matrix_coefficients), full_range })
}

/// RFC 3339 in this computer's time zone for a Matroska `DateUTC` (nanoseconds since
/// 2001-01-01T00:00:00Z), like the MP4 movie header's ([`local_rfc3339`]).
fn mkv_date(ns: i64) -> Option<String> {
    local_rfc3339(ns.div_euclid(1_000_000_000).checked_add(978_307_200)?)
}

fn open_mkv(src: FileSource) -> Result<Clip, VideoError> {
    use filmcraft_matroska::TrackKind;
    let file = filmcraft_matroska::open(&src).map_err(mkv_error)?;
    let track = file
        .tracks
        .iter()
        .position(|t| t.kind == TrackKind::Video && !t.samples.is_empty())
        .or_else(|| file.track_of_kind(TrackKind::Video))
        .ok_or_else(|| VideoError::Invalid("no video track".into()))?;
    let t = file.tracks.get(track).ok_or_else(|| VideoError::Invalid("no video track".into()))?;
    let v = t.video.as_ref();
    let (w, h) = v.map_or((0, 0), |v| (v.pixel_width, v.pixel_height));
    let rotation = v.and_then(|v| v.display_rotation()).unwrap_or(0);
    let (name, codec) = mkv_codec(&t.codec, &t.codec_private);
    let colr = mkv_colr(v);
    let (n, d) = file_time_base(t.timebase.0, t.timebase.1)?;
    let pts: Vec<i64> = t.samples.iter().map(|s| s.pts).collect();
    let key: Vec<bool> = t.samples.iter().map(|s| s.keyframe).collect();
    let table = Table::new(pts, key, (n, d), |_| true);
    let fps = match t.default_duration_ns {
        Some(ns) if ns > 0 => rate(1_000_000_000, ns),
        _ => match common_step(&table.pts, &table.order) {
            // step × n/d seconds per frame
            Some(step) => rate(d, step.saturating_mul(n)),
            None => (30, 1),
        },
    };
    let first = table.order.first().and_then(|&i| table.pts(i)).unwrap_or(0);
    let last = table.order.last().and_then(|&i| table.pts(i)).unwrap_or(0);
    let frame = f64::from(fps.1) / f64::from(fps.0.max(1));
    let duration = match file.duration_ns() {
        Some(ns) => ns as f64 / 1e9 - table.seconds(first),
        None => table.seconds(last.saturating_sub(first)) + frame,
    };
    let has_audio = file.tracks.iter().any(|t| t.kind == TrackKind::Audio && !t.samples.is_empty());
    let created = file.info.date_utc.and_then(mkv_date);
    let (codec, unsupported) = split(codec, table.len());
    let info = info(duration, fps, (w, h), rotation, name, has_audio, created, None, hdr_of(w, h, colr), codec.is_some());
    Ok(Clip { src, container: Container::Mkv { file: Box::new(file), track }, info, colr, codec, unsupported, table })
}

/// The sequence header with its extensions at the start of an MPEG video sample.
pub fn mpeg2_sequence_header(sample: &[u8]) -> Option<Vec<u8>> {
    let codes = filmcraft_mpeg2v::start_codes(sample);
    let (start, _) = *codes.iter().find(|c| c.1 == 0xB3)?;
    let end = codes.iter().find(|c| c.0 > start && matches!(c.1, 0x00 | 0xB8 | 0x01..=0xAF)).map_or(sample.len(), |c| c.0);
    sample.get(start..end).map(<[u8]>::to_vec)
}

/// Display positions for samples in decode order from `keys` (decode order, from a
/// random-access unit): samples shown before the first (open-GOP leading pictures) get unique
/// negative positions.
fn positions(keys: &[i64]) -> Vec<i64> {
    let k0 = keys.first().copied().unwrap_or(0);
    let mut idx: Vec<usize> = (0..keys.len()).filter(|&i| keys.get(i).is_some_and(|&k| k >= k0)).collect();
    idx.sort_by_key(|&i| (keys.get(i).copied().unwrap_or(0), i));
    let mut pts: Vec<i64> = (0..keys.len()).map(|i| -(i as i64) - 1).collect();
    for (d, &i) in idx.iter().enumerate() {
        if let Some(p) = pts.get_mut(i) {
            *p = d as i64;
        }
    }
    pts
}

/// The MPEG video units as a table with display positions at `fps` (TS / PS / ES).
fn mpeg_table(keys: &[i64], key: Vec<bool>, fps: (u32, u32)) -> Table {
    let pts = positions(keys);
    let shown: Vec<bool> = pts.iter().map(|&p| p >= 0).collect();
    Table::new(pts, key, (u64::from(fps.1), u64::from(fps.0)), |i| shown.get(i).copied().unwrap_or(false))
}

/// Most access units merged into one sample (a PAFF field pair is 2; the later pictures of one
/// PES packet a handful), so a stream whose PES packets carry no timestamps cannot collapse into
/// one sample the size of the stream.
const MAX_SAMPLE_UNITS: usize = 64;
/// Most bytes one TS sample may take (the demuxer caps a single unit at 128 MiB; a group of them
/// is read into one allocation).
const MAX_SAMPLE_BYTES: usize = 256 << 20;

/// Group consecutive access units into samples: with `merge` (H.264 / HEVC), a unit without a
/// timestamp joins the previous one, up to [`MAX_SAMPLE_UNITS`] units; otherwise (MPEG video) each
/// unit is a sample. `has_pts[i]` says whether unit `i` has its own timestamp; the ranges cover
/// `0..has_pts.len()` in order.
fn group_units(has_pts: &[bool], merge: bool) -> Vec<std::ops::Range<usize>> {
    let mut groups: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, &stamped) in has_pts.iter().enumerate() {
        match groups.last_mut() {
            Some(last) if merge && !stamped && last.len() < MAX_SAMPLE_UNITS => last.end = i + 1,
            _ => groups.push(i..i + 1),
        }
    }
    groups
}

fn open_ts(src: FileSource) -> Result<Clip, VideoError> {
    use filmcraft_mpegts::{Codec as T, Kind};
    let file = filmcraft_mpegts::open(&src).map_err(ts_error)?;
    let has_audio = file.streams.iter().any(|s| s.kind() == Kind::Audio && !s.units.is_empty());
    let stream = file
        .find(Kind::Video, |c| matches!(c, T::Mpeg1Video | T::Mpeg2Video | T::H264 | T::Hevc))
        .or_else(|| file.find(Kind::Video, |_| true))
        .ok_or_else(|| VideoError::Invalid(format!("{}: no video stream", file.format.name())))?;
    let st = file.streams.get(stream).ok_or_else(|| VideoError::Invalid("no video stream".into()))?;
    let first_key = st.units.iter().position(|u| u.key);
    let sel = first_key.and_then(|k| st.units.get(k..)).unwrap_or(&[]);
    let mpeg = matches!(st.codec, T::Mpeg1Video | T::Mpeg2Video);
    // One sample per picture: only the first AU of a PES keeps its PTS, so PAFF field pairs and
    // later pictures of one PES arrive as PTS-less follow-up units; group each with its
    // predecessor to get one sample per frame with the muxed timestamps.
    let nal = matches!(st.codec, T::H264 | T::Hevc);
    let first_unit = first_key.unwrap_or(0);
    let has_pts: Vec<bool> = sel.iter().map(|u| u.pts.is_some()).collect();
    let groups: Vec<std::ops::Range<usize>> =
        group_units(&has_pts, nal).into_iter().map(|g| first_unit.saturating_add(g.start)..first_unit.saturating_add(g.end)).collect();
    let heads: Vec<&filmcraft_mpegts::Unit> = groups.iter().filter_map(|g| st.units.get(g.start)).collect();
    // display keys: PTS when every sample has one, else (MPEG video) GOP start + temporal reference
    let keys: Vec<i64> = if heads.iter().all(|u| u.pts.is_some()) {
        heads.iter().map(|u| u.pts.unwrap_or(0)).collect()
    } else if mpeg {
        let mut base = 0i64;
        sel.iter()
            .enumerate()
            .map(|(i, u)| {
                if let Some(p) = u.picture
                    && (p.gop || i == 0)
                {
                    base = i as i64;
                }
                (base + u.picture.map_or(0, |p| i64::from(p.temporal_reference))) * 4
            })
            .collect()
    } else {
        (0..groups.len() as i64).collect()
    };
    let key: Vec<bool> = groups.iter().map(|g| st.units[g.clone()].iter().any(|u| u.key)).collect();
    let units = groups;
    let mut clip_codec: Result<Codec, String>;
    let name: String;
    let (mut w, mut h) = (0, 0);
    let mut coded_rate = None;
    let first = match first_key {
        Some(k) => file.read_unit(&src, stream, k).ok(),
        None => None,
    };
    match st.codec {
        T::Mpeg1Video | T::Mpeg2Video => {
            name = "mpeg2".into();
            let info = first.as_deref().and_then(filmcraft_mpeg2v::probe);
            if let Some(i) = &info {
                (w, h) = (i.width, i.height);
                coded_rate = i.frame_rate;
            }
            let header = first.as_deref().and_then(mpeg2_sequence_header).unwrap_or_default();
            clip_codec = Ok(Codec::Mpeg2 { header });
        }
        T::H264 => {
            name = "h264".into();
            clip_codec = Ok(Codec::H264 { avcc: None });
            if let Some((nal, sw, sh)) = first.as_deref().and_then(decode::h264_annexb_sps) {
                (w, h) = (sw, sh);
                if let Some(VideoError::Unsupported(why)) = decode::h264_sps_unsupported(&nal) {
                    clip_codec = Err(why);
                }
            }
        }
        T::Hevc => {
            name = "hevc".into();
            clip_codec = Ok(Codec::Hevc { hvcc: None });
            if let Some(VideoError::Unsupported(why)) =
                first.as_deref().and_then(decode::hevc_annexb_sps).and_then(|n| decode::hevc_sps_unsupported(&n))
            {
                clip_codec = Err(why);
            }
        }
        ref other => {
            name = other.name().to_lowercase();
            clip_codec = Err(format!("{} video in {}", other.name(), file.format.name()));
        }
    }
    if first_key.is_none() && clip_codec.is_ok() {
        clip_codec = Err("no random-access picture in the video stream".into());
    }
    // rate: the coded one unless the timestamps say otherwise (3:2 pulldown, field-rate coding)
    let pts_rate = {
        let mut shown: Vec<i64> = heads.iter().filter_map(|u| u.pts).collect();
        shown.sort_unstable();
        match (shown.first(), shown.last()) {
            (Some(&a), Some(&b)) if shown.len() >= 2 && b > a && shown.len() == heads.len() => {
                Some((shown.len() - 1) as f64 * 90_000.0 / (b - a) as f64)
            }
            _ => None,
        }
    };
    let fps = match (coded_rate, pts_rate) {
        (Some((n, d)), Some(p)) if d > 0 && ((f64::from(n) / f64::from(d)) - p).abs() / p > 0.01 => rate((p * 1000.0).round() as u64, 1000),
        (Some((n, d)), _) => rate(n.into(), d.into()),
        (None, Some(p)) => rate((p * 1000.0).round() as u64, 1000),
        (None, None) => (25, 1),
    };
    let table = mpeg_table(&keys, key, fps);
    let duration = table.order.len() as f64 * f64::from(fps.1) / f64::from(fps.0.max(1));
    let mut clip = Clip {
        src,
        container: Container::Ts { file: Box::new(file), stream, units },
        info: info(duration, fps, (w, h), 0, name, has_audio, None, None, false, false),
        colr: None,
        codec: None,
        unsupported: None,
        table,
    };
    (clip.codec, clip.unsupported) = split(clip_codec, clip.table.len());
    clip.info.decodable = clip.codec.is_some();
    if clip.info.width == 0 && clip.codec.is_some() {
        size_from_first_picture(&mut clip);
    }
    Ok(clip)
}

/// A raw MPEG-1/2 video elementary stream (no timestamps: GOP / temporal reference order).
fn open_es(src: FileSource) -> Result<Clip, VideoError> {
    let len = src.len();
    if len > MAX_ES_BYTES {
        return Err(VideoError::Unsupported(format!("MPEG video elementary stream larger than {} MB", MAX_ES_BYTES >> 20)));
    }
    let mut data = vec![0u8; len as usize];
    src.read(0, &mut data).map_err(|e| VideoError::Io(e.to_string()))?;
    let aus = filmcraft_mpeg2v::access_units(&data);
    let infos: Vec<filmcraft_mpeg2v::AccessUnitInfo> =
        aus.iter().map(|r| filmcraft_mpeg2v::scan_access_unit(data.get(r.clone()).unwrap_or(&[]))).collect();
    let first_key = infos.iter().position(|a| a.is_intra()).ok_or_else(|| VideoError::Invalid("no I picture in the stream".into()))?;
    let sel = infos.get(first_key..).unwrap_or(&[]);
    let mut keys = Vec::with_capacity(sel.len());
    let mut base = 0i64;
    for (k, a) in sel.iter().enumerate() {
        if a.gop.is_some() || k == 0 {
            base = k as i64;
        }
        keys.push((base + a.pictures.first().map_or(0, |p| i64::from(p.0.temporal_reference))) * 4);
    }
    let first = aus.get(first_key).and_then(|r| data.get(r.clone())).unwrap_or(&[]);
    let seq = filmcraft_mpeg2v::probe(first).ok_or_else(|| VideoError::Invalid("no MPEG video sequence header at the first I picture".into()))?;
    let header = mpeg2_sequence_header(first).unwrap_or_default();
    let fps = seq.frame_rate.map_or((25, 1), |(n, d)| rate(n.into(), d.into()));
    let table = mpeg_table(&keys, sel.iter().map(|a| a.is_intra()).collect(), fps);
    let units: Vec<std::ops::Range<usize>> = aus.get(first_key..).map(<[_]>::to_vec).unwrap_or_default();
    let duration = table.order.len() as f64 * f64::from(fps.1) / f64::from(fps.0.max(1));
    let (codec, unsupported) = split(Ok(Codec::Mpeg2 { header }), table.len());
    let info = info(duration, fps, (seq.width, seq.height), 0, "mpeg2".into(), false, None, None, false, codec.is_some());
    Ok(Clip { src, container: Container::Es { data, units }, info, colr: None, codec, unsupported, table })
}

/// Size (and HDR) of streams that only say so in their pictures (HEVC in TS): decode the first.
fn size_from_first_picture(clip: &mut Clip) {
    let Some(codec) = clip.codec.clone() else { return };
    let Ok(mut dec) = decode::Decoder::new(&codec) else { return };
    for i in 0..clip.table.len().min(32) {
        let Ok(data) = clip.read(i) else { return };
        let pics = match dec.decode(&data, i as i64, clip.colr) {
            Ok(p) => p,
            Err(VideoError::Unsupported(why)) => {
                clip.codec = None;
                clip.unsupported = Some(why);
                clip.info.decodable = false;
                return;
            }
            Err(_) => continue,
        };
        if let Some(p) = pics.first() {
            clip.info.width = p.frame.width;
            clip.info.height = p.frame.height;
            clip.info.hdr = colour::is_hdr(&p.frame.color);
            return;
        }
    }
}

fn open_mxf(src: FileSource) -> Result<Clip, VideoError> {
    use filmcraft_mxf::{Codec as X, TrackKind};
    let file = filmcraft_mxf::open(&src).map_err(mxf_error)?;
    let track = file.track_of_kind(TrackKind::Picture).ok_or_else(|| VideoError::Invalid("MXF: no picture track".into()))?;
    let t = file.tracks.get(track).ok_or_else(|| VideoError::Invalid("MXF: no picture track".into()))?;
    let has_audio = file.tracks.iter().any(|t| t.kind == TrackKind::Sound && !t.chunks.is_empty());
    let p = t.picture.clone().unwrap_or_default();
    let first = file.read_sample(&src, track, 0).ok();
    let (mut w, mut h) = (p.frame_width(), p.frame_height());
    let (name, codec): (String, Result<Codec, String>) = match t.codec {
        X::Avc { .. } => {
            let mut c = Ok(Codec::H264 { avcc: None });
            if let Some((nal, sw, sh)) = first.as_deref().and_then(decode::h264_annexb_sps) {
                (w, h) = (sw, sh);
                if let Some(VideoError::Unsupported(why)) = decode::h264_sps_unsupported(&nal) {
                    c = Err(why);
                }
            }
            if t.needs_reorder {
                // B pictures without temporal offsets: display order needs slice headers
                c = c.and(Err("H.264 in MXF with B pictures and no index temporal offsets".into()));
            }
            ("h264".into(), c)
        }
        X::Vc3 => ("dnxhd".into(), Ok(Codec::Dnx)),
        X::ProRes { .. } => ("prores".into(), Ok(Codec::ProRes)),
        X::Mpeg2 => {
            if let Some(i) = first.as_deref().and_then(filmcraft_mpeg2v::probe) {
                (w, h) = (i.width, i.height);
            }
            ("mpeg2".into(), Ok(Codec::Mpeg2 { header: first.as_deref().and_then(mpeg2_sequence_header).unwrap_or_default() }))
        }
        ref other => (other.name().to_lowercase(), Err(format!("{} video in MXF", other.name()))),
    };
    let er = t.edit_rate;
    let fps = match (u64::try_from(er.num), u64::try_from(er.den)) {
        (Ok(n), Ok(d)) if n > 0 && d > 0 => rate(n, d),
        _ => (25, 1),
    };
    // display positions from the first edit unit, for the track's duration
    let vfirst = t.first_edit_unit().max(0);
    let avail = (t.display_order.len() as i64).saturating_sub(vfirst);
    let vcount = t.duration.map_or(avail, |d| d.min(avail)).max(0);
    let n = t.samples.len();
    let mut pts: Vec<i64> = (0..n).map(|i| -(i as i64) - 1).collect();
    for (pos, &s) in t.display_order.iter().enumerate() {
        let d = pos as i64 - vfirst;
        if (0..vcount).contains(&d)
            && let Some(p) = pts.get_mut(s)
        {
            *p = d;
        }
    }
    let shown: Vec<bool> = pts.iter().map(|&p| p >= 0).collect();
    let key: Vec<bool> = t.samples.iter().map(|s| s.key).collect();
    let table = Table::new(pts, key, (u64::from(fps.1), u64::from(fps.0)), |i| shown.get(i).copied().unwrap_or(false));
    let mut colr = None;
    if p.full_range() {
        colr = Some(Codes { primaries: 2, transfer: 2, matrix: 2, full_range: Some(true) });
    }
    let duration = vcount as f64 * f64::from(fps.1) / f64::from(fps.0.max(1));
    let (codec, unsupported) = split(codec, table.order.len());
    let info = info(duration, fps, (w, h), 0, name, has_audio, None, None, false, codec.is_some());
    Ok(Clip { src, container: Container::Mxf { file: Box::new(file), track }, info, colr, codec, unsupported, table })
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_edit_ends_on_the_nearest_media_tick() {
        use super::*;
        // 5 frames at 24 ticks/s are 208.33 ms, written as 208 in a 1000 Hz movie timescale: the end is
        // still 5 ticks after the edit's start (4.992 rounds up), so the fifth frame is shown
        assert_eq!(edit_end(1, 208, 24, 1000), Some(6));
        // 25 frames: 1041.67 ms written as 1042 (rounded up) or 1041 (down) both end 25 ticks on
        assert_eq!((edit_end(1, 1041, 24, 1000), edit_end(1, 1042, 24, 1000)), (Some(26), Some(26)));
        // exact lengths and a fine media timescale are unchanged
        assert_eq!(edit_end(0, 2500, 24, 1000), Some(60));
        assert_eq!(edit_end(3000, 1000, 30_000, 1000), Some(33_000));
        // no length (or no movie timescale) is no end: every sample from the start is shown
        assert_eq!((edit_end(0, 0, 24, 1000), edit_end(0, 5, 24, 0)), (None, None));
        // hostile numbers saturate instead of overflowing
        assert_eq!(edit_end(i64::MAX, u64::MAX, u32::MAX, 1), None);
    }

    #[test]
    fn pixel_aspect_and_display_size() {
        use super::*;
        assert_eq!(reduce_par(4, 3), Some((4, 3)));
        assert_eq!(reduce_par(16, 12), Some((4, 3)));
        assert_eq!(reduce_par(1, 1), None);
        assert_eq!(reduce_par(0, 3), None);
        assert_eq!(reduce_par(100, 1), None);
        // 8:1 and 1:8 are the widest ratios kept; just past them is dropped (boundary is inclusive)
        assert_eq!(reduce_par(8, 1), Some((8, 1)));
        assert_eq!(reduce_par(1, 8), Some((1, 8)));
        assert_eq!(reduce_par(9, 1), None);
        assert_eq!(reduce_par(1, 9), None);
        assert_eq!(reduce_par(16, 2), Some((8, 1)));
        assert_eq!(reduce_par(17, 2), None);
        assert_eq!(reduce_par(2, 17), None);
        // a ratio that does not fit 32 bits is dropped, not wrapped
        assert_eq!(reduce_par(u64::MAX, u64::MAX - 1), None);
        assert_eq!(display_size(1440, 1080, (4, 3)), (1920, 1080));
        assert_eq!(display_size(720, 480, (10, 11)), (720, 528));
        assert_eq!(display_size(1280, 1080, (3, 2)), (1920, 1080));
        assert_eq!(display_size(1920, 1080, (1, 1)), (1920, 1080));
        assert_eq!(display_size(u32::MAX, 1, (8, 1)), (u32::MAX, 1));
        assert_eq!(display_size(0, 0, (0, 0)), (0, 0));
    }

    use super::*;

    /// Matroska's `DateUTC` is given in this computer's zone like the MP4 movie header's, so clips
    /// of both containers (and photos) shot at the same moment sort together.
    #[test]
    fn matroska_dates() {
        let instant = |s: Option<String>| {
            let d = chrono::DateTime::parse_from_rfc3339(&s.unwrap()).unwrap();
            assert_eq!(d.offset(), d.with_timezone(&chrono::Local).offset());
            d.timestamp()
        };
        assert_eq!(instant(mkv_date(0)), 978_307_200);
        // 2024-02-29T12:34:56Z
        let secs = 1_709_210_096i64 - 978_307_200;
        assert_eq!(instant(mkv_date(secs * 1_000_000_000)), 1_709_210_096);
        // the same instant as the MP4 header gives for it (mvhd counts from 1904)
        assert_eq!(mkv_date(secs * 1_000_000_000), local_rfc3339(1_709_210_096));
        // i64::MAX ns is the year 2293; before 1970 and far past 9999 there is no date
        assert!(mkv_date(i64::MAX).is_some());
        assert_eq!(mkv_date(i64::MIN), None);
        assert_eq!(mkv_date(-978_307_201 * 1_000_000_000), None);
        assert!(mkv_date(-978_307_200 * 1_000_000_000).is_some());
    }

    #[test]
    fn date_tags_beat_the_header_only_when_they_name_a_day() {
        let header = || Some("2026-05-01T10:20:30+00:00".to_string());
        let pick = |tags: [Option<&str>; 3]| pick_created(tags, header);
        let day = Some("2024-04-18T22:15:27-0500");
        // the first tag that names a day wins, in order
        assert_eq!(pick([day, Some("2020-01-01"), None]).as_deref(), day);
        assert_eq!(pick([None, Some("2020-01-01"), day]).as_deref(), Some("2020-01-01"));
        assert_eq!(pick([Some("2024:04:18 22:15:27"), None, None]).as_deref(), Some("2024:04:18 22:15:27"));
        // a year-only or malformed tag no longer hides the header's date
        assert_eq!(pick([Some("2026"), None, None]).as_deref(), Some("2026-05-01T10:20:30+00:00"));
        assert_eq!(pick([Some("junk"), Some(""), Some("2024-13")]).as_deref(), Some("2026-05-01T10:20:30+00:00"));
        assert_eq!(pick([Some("2026"), day, None]).as_deref(), day);
        // boundaries of "names a day": one character short, and a fifth digit in the year
        assert_eq!(pick([Some("2024-04-1"), None, None]).as_deref(), Some("2026-05-01T10:20:30+00:00"));
        assert_eq!(pick([Some("2024-04-18"), None, None]).as_deref(), Some("2024-04-18"));
        assert_eq!(pick([Some("12024-04-18"), None, None]).as_deref(), Some("2026-05-01T10:20:30+00:00"));
        // no header: a bare year is the last resort, junk is dropped
        assert_eq!(pick_created([Some("2026"), None, None], || None).as_deref(), Some("2026"));
        assert_eq!(pick_created([Some("junk"), Some("20260"), None], || None), None);
        assert_eq!(pick_created([None; 3], || None), None);
        // the header is not read when a tag names a day
        assert_eq!(pick_created([day, None, None], unreachable_header).as_deref(), day);
    }

    fn unreachable_header() -> Option<String> {
        panic!("the movie header was read although a tag named a day")
    }

    #[test]
    fn movie_header_dates_and_hostile_boxes() {
        let path = std::env::temp_dir().join(format!("lcc-mvhd-{}.mp4", std::process::id()));
        let created = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            mvhd_created(&FileSource::open(&path).unwrap(), 0)
        };
        let moov = |children: &[u8]| [&(8 + children.len() as u32).to_be_bytes()[..], b"moov", children].concat();
        let mvhd = |version: u8, time: &[u8]| [&(12 + time.len() as u32).to_be_bytes()[..], b"mvhd", &[version, 0, 0, 0], time].concat();
        // the instant written, after checking it is given in this computer's zone
        let instant = |s: Option<String>| {
            let d = chrono::DateTime::parse_from_rfc3339(&s.unwrap()).unwrap();
            assert_eq!(d.offset(), d.with_timezone(&chrono::Local).offset());
            d.timestamp()
        };
        // 2026-05-01T10:20:30Z
        let may_1 = 1_777_630_830;
        let v0 = mvhd(0, &3_860_475_630u32.to_be_bytes());
        assert_eq!(instant(created(&moov(&v0))), may_1);
        let v1 = mvhd(1, &3_860_475_630u64.to_be_bytes());
        let skip = [&16u32.to_be_bytes()[..], b"free", &[0; 8]].concat();
        assert_eq!(instant(created(&moov(&[&skip[..], &v1].concat()))), may_1);
        // a 64-bit box length
        let large = [&1u32.to_be_bytes()[..], b"moov", &(16 + v0.len() as u64).to_be_bytes(), &v0].concat();
        assert_eq!(instant(created(&large)), may_1);
        // unset, truncated, out of range, zero-length children, a child past the end, no moov
        assert_eq!(created(&moov(&mvhd(0, &[0; 4]))), None);
        assert_eq!(created(&moov(&v0)[..18]), None);
        assert_eq!(created(&moov(&mvhd(0, &2_082_844_799u32.to_be_bytes()))), None);
        assert_eq!(created(&moov(&mvhd(1, &255_485_145_600u64.to_be_bytes()))), None);
        assert_eq!(created(&moov(&mvhd(1, &u64::MAX.to_be_bytes()))), None);
        assert_eq!(created(&moov(&[&0u32.to_be_bytes()[..], b"free"].concat())), None);
        assert_eq!(created(&moov(&[&u32::MAX.to_be_bytes()[..], b"free"].concat())), None);
        assert_eq!(created(&[&u64::MAX.to_be_bytes()[..], &v0].concat()), None);
        assert_eq!(created(b"moov"), None);
        let _ = std::fs::remove_file(&path);
    }

    /// Nikon clips are dated by the camera's own tags, with its zone, before the movie header,
    /// which D750 and D5300 bodies fill with their clock time as if it were UTC.
    #[test]
    fn nikon_tags_date_the_clip_before_the_movie_header() {
        let path = std::env::temp_dir().join(format!("lcc-nctg-{}.mov", std::process::id()));
        let created = |bytes: &[u8]| {
            std::fs::write(&path, bytes).unwrap();
            header_created(&FileSource::open(&path).unwrap(), 0)
        };
        let boxed = |kind: &[u8], children: &[u8]| [&(8 + children.len() as u32).to_be_bytes()[..], kind, children].concat();
        let tag = |id: u32, kind: u16, count: u16, value: &[u8]| [&id.to_be_bytes()[..], &kind.to_be_bytes(), &count.to_be_bytes(), value].concat();
        let date = tag(0x11, 2, 20, b"2024:04:18 22:15:27\0");
        let clip = |tags: &[u8]| {
            let nctg = boxed(b"NCTG", tags);
            let ncdt = boxed(b"NCDT", &[&boxed(b"NCHD", &[0; 10])[..], &nctg].concat());
            // the clock time again in mvhd, read as UTC
            let mvhd = boxed(b"mvhd", &[&[0u8; 4][..], &3_796_323_327u32.to_be_bytes()].concat());
            boxed(b"moov", &[&mvhd[..], &boxed(b"trak", &[]), &boxed(b"udta", &ncdt)].concat())
        };
        let make = tag(1, 2, 18, b"NIKON CORPORATION\0");
        let rate = tag(0x16, 5, 1, &[0, 0, 0xea, 0x60, 0, 0, 3, 0xe9]);
        let world = |minutes: i16, dst: u8| tag(0x0200_0024, 7, 4, &[&minutes.to_be_bytes()[..], &[dst, 0]].concat());
        // Z 6II: the zone as text, which wins over World Time
        let z = [&make[..], &date, &tag(0x19, 2, 7, b"-05:00\0"), &world(-420, 0)].concat();
        assert_eq!(created(&clip(&z)).as_deref(), Some("2024-04-18T22:15:27-05:00"));
        // D750: World Time only, daylight saving on and off
        let d750 = |dst| [&make[..], &date, &rate, &world(-360, dst)].concat();
        assert_eq!(created(&clip(&d750(1))).as_deref(), Some("2024-04-18T22:15:27-05:00"));
        assert_eq!(created(&clip(&d750(0))).as_deref(), Some("2024-04-18T22:15:27-06:00"));
        assert_eq!(created(&clip(&[&date[..], &world(330, 0)].concat())).as_deref(), Some("2024-04-18T22:15:27+05:30"));
        // no zone, or one that can't be: the clock time alone
        assert_eq!(created(&clip(&date)).as_deref(), Some("2024-04-18T22:15:27"));
        let odd = [&date[..], &tag(0x19, 2, 5, b"junk\0"), &world(i16::MAX, 0)].concat();
        assert_eq!(created(&clip(&odd)).as_deref(), Some("2024-04-18T22:15:27"));
        assert_eq!(created(&clip(&[&date[..], &tag(0x0200_0024, 7, 2, &[0xfe, 0x98])].concat())).as_deref(), Some("2024-04-18T22:15:27"));
        // no usable date: the movie header's (2024-04-18T22:15:27Z), in this computer's zone
        let mvhd_only = |tags: &[u8]| {
            let d = chrono::DateTime::parse_from_rfc3339(&created(&clip(tags)).unwrap()).unwrap();
            assert_eq!(d.offset(), d.with_timezone(&chrono::Local).offset());
            d.timestamp()
        };
        let mvhd_time = 1_713_478_527;
        assert_eq!(mvhd_only(&make), mvhd_time);
        assert_eq!(mvhd_only(&tag(0x11, 2, 20, b"0000:00:00 00:00:00\0")), mvhd_time);
        assert_eq!(mvhd_only(&tag(0x11, 2, 20, &[0xff; 20])), mvhd_time);
        // an entry of an unknown type, one cut short, a count past the end
        assert_eq!(mvhd_only(&[&tag(5, 99, 1, &[0])[..], &date].concat()), mvhd_time);
        assert_eq!(mvhd_only(&date[..20]), mvhd_time);
        assert_eq!(mvhd_only(&tag(0x11, 2, u16::MAX, b"2024:04:18 22:15:27\0")), mvhd_time);
        assert_eq!(mvhd_only(&[0; 7]), mvhd_time);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn table_lookup_and_open_gops() {
        // decode order: I0(pts 2) B(0) B(1) P(5) B(3) B(4) | I(8) B(6) B(7)
        let pts = vec![2, 0, 1, 5, 3, 4, 8, 6, 7];
        let key = vec![true, false, false, false, false, false, true, false, false];
        let t = Table::new(pts, key, (1, 30), |_| true);
        assert_eq!(t.sample_at(0), Some(1));
        assert_eq!(t.sample_at(-10), Some(1));
        assert_eq!(t.sample_at(5), Some(3));
        assert_eq!(t.sample_at(99), Some(6));
        // the B pictures after the second I are shown before it: start from the first GOP
        assert_eq!(t.sync_before(7), 0);
        assert_eq!(t.sync_before(6), 6);
        assert_eq!(t.sync_before(4), 0);
        assert_eq!(t.units(1.0), 30);
        assert_eq!(t.units(f64::NAN), 0);
        assert!((t.seconds(15) - 0.5).abs() < 1e-12);
    }

    /// The box walker's headers are FilmCraft's: 32- and 64-bit sizes, a size of 0 to the end, a
    /// `uuid` box's 16-byte type counted in the header (the local copy missed it), and a size
    /// under the header refused.
    #[test]
    fn box_headers_follow_filmcraft() {
        let path = std::env::temp_dir().join(format!("lcc-boxhdr-{}.bin", std::process::id()));
        let header = |bytes: &[u8], end: u64| {
            std::fs::write(&path, bytes).unwrap();
            box_header(&FileSource::open(&path).unwrap(), 0, end)
        };
        assert_eq!(header(&[&24u32.to_be_bytes()[..], b"free", &[0; 16]].concat(), 24), Some((*b"free", 8, 24)));
        assert_eq!(header(&[&1u32.to_be_bytes()[..], b"moov", &40u64.to_be_bytes()].concat(), 40), Some((*b"moov", 16, 40)));
        // size 0: to `end`; end before the box is none
        assert_eq!(header(&[&0u32.to_be_bytes()[..], b"mdat"].concat(), 100), Some((*b"mdat", 8, 100)));
        assert_eq!(header(&[&0u32.to_be_bytes()[..], b"mdat"].concat(), 0), Some((*b"mdat", 8, 0)));
        // uuid: 8 + 16 bytes of header
        assert_eq!(header(&[&40u32.to_be_bytes()[..], b"uuid", &[7; 16]].concat(), 40), Some((*b"uuid", 24, 40)));
        // a size smaller than the header, and a cut-off header
        assert_eq!(header(&[&4u32.to_be_bytes()[..], b"free"].concat(), 8), None);
        assert_eq!(header(&[0, 0, 0], 3), None);
        assert_eq!(header(&[], 0), None);
        let _ = std::fs::remove_file(&path);
    }

    /// A read failure is an I/O error whatever the container: a truncated or vanished file used to
    /// be a "malformed video" for Matroska, TS and MXF while MP4 said Io (and consumers branch on it).
    #[test]
    fn io_errors_keep_their_variant_in_every_container() {
        let io = || std::io::Error::from(std::io::ErrorKind::UnexpectedEof);
        assert!(matches!(demux_error(filmcraft_isobmff::Error::Io(io())), VideoError::Io(_)));
        assert!(matches!(mkv_error(filmcraft_matroska::Error::Io(io())), VideoError::Io(_)));
        assert!(matches!(ts_error(filmcraft_mpegts::Error::Io(io())), VideoError::Io(_)));
        assert!(matches!(mxf_error(filmcraft_mxf::Error::Io(io())), VideoError::Io(_)));
        // everything else is a malformed (or, for MXF, unsupported) file
        assert!(matches!(mkv_error(filmcraft_matroska::Error::Invalid("x".into())), VideoError::Invalid(_)));
        assert!(matches!(ts_error(filmcraft_mpegts::Error::NotMpeg), VideoError::Invalid(_)));
        assert!(matches!(ts_error(filmcraft_mpegts::Error::Invalid("x".into())), VideoError::Invalid(_)));
        assert!(matches!(mxf_error(filmcraft_mxf::Error::Invalid("x".into())), VideoError::Invalid(_)));
        assert!(matches!(mxf_error(filmcraft_mxf::Error::Unsupported("x".into())), VideoError::Unsupported(_)));
    }

    /// Access units without a timestamp join their predecessor, but a stream of them cannot become
    /// one sample the size of the stream.
    #[test]
    fn untimed_access_units_group_up_to_a_bound() {
        // PAFF field pairs and a picture with a trailing untimed one
        assert_eq!(group_units(&[true, false, true, true, false], true), [0..2, 2..3, 3..5]);
        // MPEG video: one unit per sample
        assert_eq!(group_units(&[true, false, false], false), [0..1, 1..2, 2..3]);
        assert!(group_units(&[], true).is_empty());
        // a stamped first unit and MAX-1 untimed ones are exactly one sample; one more starts a new one
        let mut units = vec![true];
        units.extend(std::iter::repeat_n(false, MAX_SAMPLE_UNITS - 1));
        assert_eq!(group_units(&units, true).len(), 1);
        assert_eq!(group_units(&units, true).first().map(|r| r.len()), Some(MAX_SAMPLE_UNITS));
        units.push(false);
        assert_eq!(group_units(&units, true), [0..MAX_SAMPLE_UNITS, MAX_SAMPLE_UNITS..MAX_SAMPLE_UNITS + 1]);
        // a stream with no timestamps at all: bounded samples that tile it
        let none = vec![false; 10_000];
        let g = group_units(&none, true);
        assert!(g.iter().all(|r| !r.is_empty() && r.len() <= MAX_SAMPLE_UNITS));
        assert_eq!(g.first().map(|r| r.start), Some(0));
        assert!(g.windows(2).all(|w| w[0].end == w[1].start));
        assert_eq!(g.last().map(|r| r.end), Some(10_000));
    }

    /// An MP4 whose video track is HEVC with the given SPS, one dummy sample.
    fn hevc_mp4(name: &str, sps: Vec<u8>) -> std::path::PathBuf {
        use filmcraft_isobmff::{Brand, HevcConfig, HevcNalArray, Mp4Writer, SampleEntry, TrackConfig, WriteSample, WriterOptions};
        let cfg =
            HevcConfig { length_size: 4, arrays: vec![HevcNalArray { completeness: true, nal_type: 33, nalus: vec![sps] }], ..Default::default() };
        let mut mux = Mp4Writer::new(std::io::Cursor::new(Vec::new()), WriterOptions::new(Brand::Mp4)).unwrap();
        let t = mux.add_track(TrackConfig::new(SampleEntry::hevc(cfg, 64, 64), 30)).unwrap();
        mux.write_sample(t, WriteSample { data: &[0, 0, 0, 2, 0x26, 0x01], duration: 1, composition_offset: 0, is_sync: true }).unwrap();
        let path = std::env::temp_dir().join(format!("lcc-hevc-{name}-{}.mp4", std::process::id()));
        std::fs::write(&path, mux.finish().unwrap().into_inner()).unwrap();
        path
    }

    /// `decodable` is "FrameReader can decode this clip", for HEVC as it already was for H.264: the
    /// 10-bit 4:2:2 HEVC of Canon / Sony / Nikon bodies is reported at import, not at the first frame.
    #[test]
    fn hevc_422_is_not_decodable_and_420_is() {
        let ok = hevc_mp4("420", crate::decode::test_hevc_sps(1, 10, false));
        let clip = open(&ok).unwrap();
        assert_eq!(clip.info.codec, "hevc");
        assert!(clip.info.decodable && clip.codec.is_some() && clip.unsupported.is_none());
        let no = hevc_mp4("422", crate::decode::test_hevc_sps(2, 10, false));
        let clip = open(&no).unwrap();
        assert_eq!(clip.info.codec, "hevc");
        assert!(!clip.info.decodable && clip.codec.is_none());
        assert!(clip.unsupported.as_deref().is_some_and(|w| w.contains("chroma_format_idc 2")), "{:?}", clip.unsupported);
        assert!(matches!(crate::native::Reader::open(&no), Err(VideoError::Unsupported(_))));
        let _ = std::fs::remove_file(ok);
        let _ = std::fs::remove_file(no);
    }

    /// Sample entries that carry MPEG-1/2 video (the table is hand-typed: pin it at both ends).
    #[test]
    fn mpeg2_fourccs() {
        for f in [b"mp2v", b"mpg2", b"m2v1", b"mpg1", b"m1v ", b"m1v1", b"mx3n", b"mx5p", b"xdhd", b"xdh2", b"xdv1", b"xd5c", b"hdv1", b"hdv3"] {
            assert!(is_mpeg2_fourcc(f), "{}", String::from_utf8_lossy(f));
        }
        for f in [b"avc1", b"hvc1", b"hev1", b"ap4h", b"apch", b"av01", b"vp09", b"mp4v", b"xdcd", b"hdw1", b"    "] {
            assert!(!is_mpeg2_fourcc(f), "{}", String::from_utf8_lossy(f));
        }
    }

    /// `VideoInfo.hdr` comes from the container's colour description: PQ (16) and HLG (18) only.
    #[test]
    fn container_hdr_flag_follows_the_transfer() {
        let codes = |transfer: u16| Some(Codes { primaries: 9, transfer, matrix: 9, full_range: Some(false) });
        assert!(hdr_of(1920, 1080, codes(16)));
        assert!(hdr_of(1920, 1080, codes(18)));
        for sdr in [1, 6, 13, 14, 15, 2, 0, 17] {
            assert!(!hdr_of(1920, 1080, codes(sdr)), "transfer {sdr}");
        }
        assert!(!hdr_of(1920, 1080, None));
    }

    #[test]
    fn a_zero_time_base_is_refused() {
        assert_eq!(file_time_base(1, 30).unwrap_or_default(), (1, 30));
        assert_eq!(file_time_base(1_000_000, 1_000_000_000).unwrap_or_default(), (1_000_000, 1_000_000_000));
        assert!(matches!(file_time_base(0, 30), Err(VideoError::Invalid(_))));
        assert!(matches!(file_time_base(1, 0), Err(VideoError::Invalid(_))));
        assert!(matches!(file_time_base(0, 0), Err(VideoError::Invalid(_))));
    }

    #[test]
    fn rates_reduce() {
        assert_eq!(rate(30000, 1001), (30000, 1001));
        assert_eq!(rate(90000, 3003), (30000, 1001));
        assert_eq!(rate(0, 5), (30, 1));
        assert_eq!(rate(1_000_000_000, 41_708_333), (1_000_000_000, 41_708_333));
        assert_eq!(rate(u64::MAX, 3), (u32::MAX, 1000));
        assert_eq!(positions(&[8, 0, 4, 12]), vec![0, -2, -3, 1]);
    }
}
