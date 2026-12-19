//! One decoder per codec, all producing [`VideoFrame`]s with the stream's colour description.
//!
//! The per-codec conversions follow `filmcraft-codecs` (MIT OR Apache-2.0), which can't be used
//! as a dependency (it pulls symphonia, MPL-2.0); here every plane access is bounds-checked.
//! The mapping of each decoder's picture to a [`VideoFrame`] (chroma layouts, bit depths, RGB
//! and 4:4:0 handling, mono planes) was written following `filmcraft-codecs` as of storytold/filmcraft `156086dc87282026aeec33f8a220e4629bccbe31`
//! (the revision this crate pinned when the mapping was added, commit `2fa7ceabd`, 2026-10-12);
//! how much of it is literal was not recorded at the time, so treat it as adapted code. The colour
//! code points are shared with every other codec through [`colour`]. Credit and
//! licence text: `NOTICE`.

use std::sync::Arc;

use filmcraft_color::{ColorInfo, Primaries, Range, Transfer};
use filmcraft_frame::{Chroma, PixelData, VideoFrame};

use crate::VideoError;
use crate::colour::{self, Codes};

/// What a decoder needs to start, from the container's codec configuration.
#[derive(Clone, Debug)]
pub enum Codec {
    /// `avcC` record, or None for Annex B byte streams with in-band parameter sets (TS, MXF).
    H264 {
        avcc: Option<Vec<u8>>,
    },
    Hevc {
        hvcc: Option<Vec<u8>>,
    },
    /// VP9 carries neither transfer nor primaries: they come from the container.
    Vp9,
    /// Configuration OBUs (sequence header) from `av1C`, fed before the first sample.
    Av1 {
        obus: Vec<u8>,
    },
    ProRes,
    Apv,
    Dnx,
    /// Sequence header (with extensions) to prime the decoder after a seek.
    Mpeg2 {
        header: Vec<u8>,
    },
}

/// A decoded picture with its pts (the value fed with its sample).
pub struct Pic {
    /// Interlaced picture (both fields woven into one frame): Some(top field first).
    pub field: Option<bool>,
    pub pts: i64,
    pub frame: VideoFrame,
}

pub enum Decoder {
    H264(Box<filmcraft_h264::Decoder>),
    Hevc(Box<filmcraft_hevc::Decoder>),
    Vp9(Box<filmcraft_vp9::Decoder>),
    Av1 { dec: Box<filmcraft_av1::Decoder>, obus: Vec<u8>, primed: bool },
    ProRes,
    Apv,
    Dnx,
    Mpeg2(Box<filmcraft_mpeg2v::Decoder>),
}

/// An H.264 "unsupported" error.
pub fn h264_unsupported(what: &str) -> VideoError {
    VideoError::Unsupported(format!("H.264: {what}"))
}

fn h264_error(e: filmcraft_h264::Error) -> VideoError {
    match e {
        filmcraft_h264::Error::Unsupported(w) => h264_unsupported(&w),
        e => VideoError::Decode(format!("H.264: {e}")),
    }
}

fn hevc_error(e: filmcraft_hevc::Error) -> VideoError {
    match e {
        filmcraft_hevc::Error::Unsupported(w) => VideoError::Unsupported(format!("HEVC: {w}")),
        e => VideoError::Decode(format!("HEVC: {e}")),
    }
}

fn decode_error(codec: &str, e: impl std::fmt::Display) -> VideoError {
    VideoError::Decode(format!("{codec}: {e}"))
}

/// Why an `avcC` stream can't be decoded (4:2:2, 10-bit…), from its first SPS.
pub fn h264_avcc_unsupported(avcc: &filmcraft_isobmff::AvcConfig) -> Option<VideoError> {
    let sps = avcc.sps.first()?;
    h264_sps_unsupported(sps)
}

/// Why an H.264 stream with this SPS NAL unit (header byte included) can't be decoded.
pub fn h264_sps_unsupported(nal: &[u8]) -> Option<VideoError> {
    let body = nal.get(1..)?;
    let sps = filmcraft_h264::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(body)).ok()?;
    // `check_decodable`, not `check_supported`: the latter also rejects interlaced coding (PAFF /
    // MBAFF), which the software decoder handles; only hardware paths need the stricter check.
    match sps.check_decodable() {
        Err(filmcraft_h264::Error::Unsupported(w)) => Some(h264_unsupported(&w)),
        _ => None,
    }
}

/// The first SPS of an Annex B access unit, with the (cropped) frame size it codes.
pub fn h264_annexb_sps(sample: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let nal = filmcraft_bitstream::annexb_nals(sample).into_iter().find(|n| n.first().is_some_and(|h| h & 0x1f == 7))?;
    let sps = filmcraft_h264::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(nal.get(1..)?)).ok()?;
    let (w, h) = match sps.frame_crop {
        Some((l, r, t, b)) => {
            let (cx, cy) = sps.crop_unit();
            let crop = |a: u32, b: u32, unit: u32| a.saturating_add(b).saturating_mul(unit);
            (sps.width().saturating_sub(crop(l, r, cx)), sps.height().saturating_sub(crop(t, b, cy)))
        }
        None => (sps.width(), sps.height()),
    };
    Some((nal.to_vec(), w, h))
}

/// Why an `hvcC` stream can't be decoded (4:2:2 / 4:4:4, over 12-bit, range extensions), from
/// its first SPS: the decoder rejects those at the first frame, so the probe says so up front.
pub fn hevc_hvcc_unsupported(hvcc: &filmcraft_isobmff::HevcConfig) -> Option<VideoError> {
    let nal = hvcc.arrays.iter().find(|a| a.nal_type == 33).and_then(|a| a.nalus.first())?;
    hevc_sps_unsupported(nal)
}

/// Why an HEVC stream with this SPS NAL unit (2 header bytes included) can't be decoded.
pub fn hevc_sps_unsupported(nal: &[u8]) -> Option<VideoError> {
    let sps = filmcraft_hevc::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(nal.get(2..)?)).ok()?;
    match sps.check_supported() {
        Err(filmcraft_hevc::Error::Unsupported(w)) => Some(VideoError::Unsupported(format!("HEVC: {w}"))),
        _ => None,
    }
}

/// The first SPS NAL unit of an HEVC Annex B access unit.
pub fn hevc_annexb_sps(sample: &[u8]) -> Option<Vec<u8>> {
    filmcraft_bitstream::annexb_nals(sample).into_iter().find(|n| n.first().is_some_and(|h| (h >> 1) & 0x3f == 33)).map(<[u8]>::to_vec)
}

impl Decoder {
    pub fn new(codec: &Codec) -> Result<Self, VideoError> {
        Ok(match codec {
            Codec::H264 { avcc: Some(a) } => Decoder::H264(Box::new(filmcraft_h264::Decoder::from_avcc(a).map_err(h264_error)?)),
            Codec::H264 { avcc: None } => Decoder::H264(Box::new(filmcraft_h264::Decoder::new())),
            Codec::Hevc { hvcc: Some(c) } => Decoder::Hevc(Box::new(filmcraft_hevc::Decoder::from_hvcc(c).map_err(hevc_error)?)),
            Codec::Hevc { hvcc: None } => Decoder::Hevc(Box::new(filmcraft_hevc::Decoder::new())),
            Codec::Vp9 => Decoder::Vp9(Box::new(filmcraft_vp9::Decoder::new())),
            Codec::Av1 { obus } => Decoder::Av1 { dec: Box::new(filmcraft_av1::Decoder::new()), obus: obus.clone(), primed: false },
            Codec::ProRes => Decoder::ProRes,
            Codec::Apv => Decoder::Apv,
            Codec::Dnx => Decoder::Dnx,
            Codec::Mpeg2 { header } => {
                let mut d = filmcraft_mpeg2v::Decoder::new();
                if !header.is_empty() {
                    // a header that doesn't parse leaves the decoder waiting for the stream's own
                    let _ = d.decode(header, 0);
                }
                Decoder::Mpeg2(Box::new(d))
            }
        })
    }

    /// Feed one sample (decode order); pictures come out in presentation order.
    pub fn decode(&mut self, data: &[u8], pts: i64, colr: Option<Codes>) -> Result<Vec<Pic>, VideoError> {
        let pics = match self {
            Decoder::H264(d) => d.decode(data, pts).map_err(h264_error)?.into_iter().map(h264_pic).collect(),
            Decoder::Hevc(d) => d.decode(data, pts).map_err(hevc_error)?.into_iter().map(hevc_pic).collect(),
            Decoder::Vp9(d) => d.decode(data, pts).map_err(|e| decode_error("VP9", e))?.into_iter().filter_map(vp9_pic).collect(),
            Decoder::Av1 { dec, obus, primed } => {
                if !*primed {
                    *primed = true;
                    if !obus.is_empty() {
                        dec.decode(obus).map_err(|e| decode_error("AV1", e))?;
                    }
                }
                dec.decode_pts(data, pts).map_err(|e| decode_error("AV1", e))?.into_iter().map(av1_pic).collect()
            }
            Decoder::ProRes => {
                let f = filmcraft_prores::decode_frame(data).map_err(|e| decode_error("ProRes", e))?;
                vec![Pic { field: prores_field(f.interlace), pts, frame: prores_frame(f) }]
            }
            Decoder::Apv => vec![Pic { field: None, pts, frame: apv_frame(filmcraft_apv::decode_frame(data).map_err(|e| decode_error("APV", e))?) }],
            Decoder::Dnx => {
                let f = filmcraft_dnx::decode_frame(data).map_err(|e| decode_error("DNxHD", e))?;
                vec![Pic { field: dnx_field(f.interlace), pts, frame: dnx_frame(f) }]
            }
            Decoder::Mpeg2(d) => d.decode(data, pts).map_err(|e| decode_error("MPEG-2", e))?.into_iter().map(mpeg2_pic).collect(),
        };
        Ok(with_container_colour(pics, colr))
    }

    /// Drain pictures held for reordering.
    pub fn flush(&mut self, colr: Option<Codes>) -> Vec<Pic> {
        let pics = match self {
            Decoder::H264(d) => d.flush().into_iter().map(h264_pic).collect(),
            Decoder::Hevc(d) => d.flush().into_iter().map(hevc_pic).collect(),
            Decoder::Vp9(d) => d.flush().into_iter().filter_map(vp9_pic).collect(),
            Decoder::Av1 { dec, .. } => dec.flush().into_iter().map(av1_pic).collect(),
            Decoder::Mpeg2(d) => d.flush().into_iter().map(mpeg2_pic).collect(),
            Decoder::ProRes | Decoder::Apv | Decoder::Dnx => Vec::new(),
        };
        with_container_colour(pics, colr)
    }
}

/// The container's colour description (`colr`, Matroska `Colour`, `vpcC`) overrides the stream's.
fn with_container_colour(mut pics: Vec<Pic>, colr: Option<Codes>) -> Vec<Pic> {
    if let Some(c) = colr {
        for p in &mut pics {
            colour::apply(&mut p.frame.color, c);
        }
    }
    pics
}

pub fn tight<T: Copy>(plane: &[T], stride: usize, w: usize, h: usize) -> Vec<T> {
    if stride == w && plane.len() >= w.saturating_mul(h) {
        return plane.get(..w * h).map(<[T]>::to_vec).unwrap_or_default();
    }
    // never reserve more than the plane could fill: a hostile size must not be an allocation
    let mut out = Vec::with_capacity(w.saturating_mul(h).min(plane.len()));
    for y in 0..h {
        let start = y.saturating_mul(stride);
        match plane.get(start..start.saturating_add(w)) {
            Some(row) => out.extend_from_slice(row),
            None => break,
        }
    }
    out
}

fn frame(width: u32, height: u32, data: PixelData, color: ColorInfo) -> VideoFrame {
    VideoFrame { width, height, data, color, par: (1, 1), pts: filmcraft_time::Tick::ZERO }
}

fn vui(primaries: u8, transfer: u8, matrix: u8, full_range: bool) -> Codes {
    Codes { primaries: primaries.into(), transfer: transfer.into(), matrix: matrix.into(), full_range: Some(full_range) }
}

/// Size-based defaults overridden by in-stream H.273 code points.
fn coded_colour(width: u32, height: u32, codes: Codes) -> ColorInfo {
    colour::resolve(width, height, Some(codes), None)
}

fn to8(p: Vec<u16>) -> Arc<Vec<u8>> {
    Arc::new(p.into_iter().map(|v| v.min(255) as u8).collect())
}

fn h264_pic(p: filmcraft_h264::Picture) -> Pic {
    let (w, h, cw, ch) = (p.width as usize, p.height as usize, p.chroma_width as usize, p.chroma_height as usize);
    let c = p.color;
    let color = coded_colour(p.width, p.height, vui(c.primaries, c.transfer, c.matrix, c.full_range));
    let planes = [tight(&p.y, p.y_stride, w, h), tight(&p.u, p.uv_stride, cw, ch), tight(&p.v, p.uv_stride, cw, ch)].map(Arc::new);
    // interlaced pictures come out woven, top field on even lines; the deinterlacer keeps the top field
    let field = p.interlaced.then_some(true);
    Pic { field, pts: p.pts, frame: frame(p.width, p.height, PixelData::Yuv8 { planes, chroma: Chroma::C420, alpha: None }, color) }
}

fn hevc_pic(p: filmcraft_hevc::Picture) -> Pic {
    use filmcraft_hevc::Plane;
    let (w, h, cw, ch) = (p.width as usize, p.height as usize, p.chroma_width as usize, p.chroma_height as usize);
    let c = p.color;
    let color = coded_colour(p.width, p.height, vui(c.primaries, c.transfer, c.matrix, c.full_range));
    let (ys, uvs) = (p.y_stride, p.uv_stride);
    let wide = |pl: &Plane| -> Vec<u16> {
        match pl {
            Plane::U16(v) => v.clone(),
            Plane::U8(v) => v.iter().map(|&b| u16::from(b)).collect(),
        }
    };
    let data = match (&p.y, &p.u, &p.v) {
        (Plane::U8(y), Plane::U8(u), Plane::U8(v)) => PixelData::Yuv8 {
            planes: [tight(y, ys, w, h), tight(u, uvs, cw, ch), tight(v, uvs, cw, ch)].map(Arc::new),
            chroma: Chroma::C420,
            alpha: None,
        },
        (y, u, v) => PixelData::Yuv16 {
            planes: [tight(&wide(y), ys, w, h), tight(&wide(u), uvs, cw, ch), tight(&wide(v), uvs, cw, ch)].map(Arc::new),
            chroma: Chroma::C420,
            bits: p.bit_depth,
            alpha: None,
        },
    };
    Pic { field: None, pts: p.pts, frame: frame(p.width, p.height, data, color) }
}

/// VP9 `color_space` (§7.2.2: 1 BT.601, 2 BT.709, 3 SMPTE-170, 4 SMPTE-240, 5 BT.2020, 7 sRGB) as
/// H.273 code points; VP9 carries no transfer, and primaries only for BT.2020, so the rest stay
/// unspecified (the container's colour description overrides them).
fn vp9_codes(color_space: u8, full_range: bool) -> Codes {
    let (primaries, matrix) = match color_space {
        1 | 3 => (2, 6),
        2 | 4 => (2, 1),
        5 => (9, 9),
        _ => (2, 2),
    };
    Codes { primaries, transfer: 2, matrix, full_range: full_range.then_some(true) }
}

fn vp9_color(width: u32, height: u32, color_space: u8, full_range: bool) -> ColorInfo {
    colour::resolve(width, height, Some(vp9_codes(color_space, full_range)), None)
}

/// Sample `i` of a VP9 plane, 0 past its end (the crate's own `Plane::get` indexes unchecked).
fn vp9_sample(plane: &filmcraft_vp9::Plane, i: usize) -> u16 {
    match plane {
        filmcraft_vp9::Plane::U8(v) => v.get(i).copied().map_or(0, u16::from),
        filmcraft_vp9::Plane::U16(v) => v.get(i).copied().unwrap_or(0),
    }
}

fn vp9_pic(p: filmcraft_vp9::Picture) -> Option<Pic> {
    use filmcraft_vp9::Plane;
    let (w, h) = (p.width as usize, p.height as usize);
    let (cw, ch) = (p.chroma_width as usize, p.chroma_height as usize);
    let color = vp9_color(p.width, p.height, p.color.color_space, p.color.full_range);
    if p.color.color_space == 7 {
        // RGB (profiles 1 / 3, 4:4:4): the planes carry G, B, R
        let shift = p.bit_depth.saturating_sub(8);
        let mut rgba = Vec::with_capacity(w.saturating_mul(h).saturating_mul(4));
        for y in 0..h {
            for x in 0..w {
                let i = y.saturating_mul(p.y_stride).saturating_add(x);
                let j = y.saturating_mul(p.uv_stride).saturating_add(x);
                let s = |v: u16| (v >> shift).min(255) as u8;
                rgba.extend_from_slice(&[s(vp9_sample(&p.v, j)), s(vp9_sample(&p.y, i)), s(vp9_sample(&p.u, j)), 255]);
            }
        }
        let mut f = VideoFrame::rgba8(p.width, p.height, rgba);
        f.color = ColorInfo { range: Range::Full, transfer: Transfer::Srgb, ..color };
        return Some(Pic { field: None, pts: p.pts, frame: f });
    }
    // 4:4:0 has no frame format of its own: chroma rows are repeated to 4:4:4
    let (chroma, rows_440) = match (p.subsampling_x, p.subsampling_y) {
        (true, true) => (Chroma::C420, false),
        (true, false) => (Chroma::C422, false),
        (false, false) => (Chroma::C444, false),
        (false, true) => (Chroma::C444, true),
    };
    let uvs = p.uv_stride;
    fn expand<T: Copy>(v: &[T], stride: usize, cw: usize, ch: usize, h: usize, rows_440: bool) -> Vec<T> {
        let t = tight(v, stride, cw, ch);
        if !rows_440 {
            return t;
        }
        let mut out = Vec::with_capacity(cw.saturating_mul(h).min(t.len().saturating_mul(2)));
        for y in 0..h {
            let s = (y >> 1).saturating_mul(cw);
            match t.get(s..s.saturating_add(cw)) {
                Some(row) => out.extend_from_slice(row),
                None => break,
            }
        }
        out
    }
    let data = match (&p.y, &p.u, &p.v) {
        (Plane::U8(y), Plane::U8(u), Plane::U8(v)) => PixelData::Yuv8 {
            planes: [tight(y, p.y_stride, w, h), expand(u, uvs, cw, ch, h, rows_440), expand(v, uvs, cw, ch, h, rows_440)].map(Arc::new),
            chroma,
            alpha: None,
        },
        (Plane::U16(y), Plane::U16(u), Plane::U16(v)) => PixelData::Yuv16 {
            planes: [tight(y, p.y_stride, w, h), expand(u, uvs, cw, ch, h, rows_440), expand(v, uvs, cw, ch, h, rows_440)].map(Arc::new),
            chroma,
            bits: p.bit_depth,
            alpha: None,
        },
        _ => return None,
    };
    Some(Pic { field: None, pts: p.pts, frame: frame(p.width, p.height, data, color) })
}

/// The colour of an AV1 picture: its in-stream H.273 code points through the shared table.
fn av1_color(width: u32, height: u32, primaries: u8, transfer: u8, matrix: u8, full_range: bool) -> ColorInfo {
    coded_colour(width, height, vui(primaries, transfer, matrix, full_range))
}

fn av1_pic(p: filmcraft_av1::Picture) -> Pic {
    let (w, h) = (p.width as usize, p.height as usize);
    let color = av1_color(p.width, p.height, p.color_primaries, p.transfer_characteristics, p.matrix_coefficients, p.full_range);
    let (sx, sy) = (usize::from(p.subsampling_x.min(1)), usize::from(p.subsampling_y.min(1)));
    let chroma = match (sx, sy) {
        (1, 1) => Chroma::C420,
        (1, 0) => Chroma::C422,
        _ => Chroma::C444,
    };
    let cw = (w + sx) >> sx;
    let ch = (h + sy) >> sy;
    let [y, mut u, mut v] = p.planes;
    if p.mono_chrome {
        u = vec![1u16 << p.bit_depth.clamp(1, 16).saturating_sub(1); cw.saturating_mul(ch)];
        v = u.clone();
    }
    let data = if p.bit_depth <= 8 {
        PixelData::Yuv8 { planes: [to8(y), to8(u), to8(v)], chroma, alpha: None }
    } else {
        PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(u), Arc::new(v)], chroma, bits: u32::from(p.bit_depth), alpha: None }
    };
    Pic { field: None, pts: p.pts, frame: frame(p.width, p.height, data, color) }
}

/// Field order of a ProRes frame: its fields come out woven, the first coded one on even
/// (top) or odd (bottom) lines.
fn prores_field(i: filmcraft_prores::Interlace) -> Option<bool> {
    match i {
        filmcraft_prores::Interlace::Progressive => None,
        filmcraft_prores::Interlace::TopFieldFirst => Some(true),
        filmcraft_prores::Interlace::BottomFieldFirst => Some(false),
    }
}

/// Field order of a DNxHD / DNxHR frame (fields are always woven, top first).
fn dnx_field(i: filmcraft_dnx::Interlace) -> Option<bool> {
    match i {
        filmcraft_dnx::Interlace::Progressive => None,
        filmcraft_dnx::Interlace::TopFieldFirst => Some(true),
    }
}

fn prores_frame(f: filmcraft_prores::Frame) -> VideoFrame {
    let chroma = match f.chroma {
        filmcraft_prores::ChromaFormat::Yuv422 => Chroma::C422,
        filmcraft_prores::ChromaFormat::Yuv444 => Chroma::C444,
    };
    // 0 is "unspecified" in ProRes (H.273 uses 2): both keep the size-based default
    let code = |c: u8| if c == 0 { 2 } else { c };
    let codes = Codes {
        primaries: code(f.color.primaries).into(),
        transfer: code(f.color.transfer).into(),
        matrix: code(f.color.matrix).into(),
        full_range: None,
    };
    let color = coded_colour(f.width, f.height, codes);
    let data = PixelData::Yuv16 { planes: [Arc::new(f.y), Arc::new(f.cb), Arc::new(f.cr)], chroma, bits: u32::from(f.bit_depth), alpha: None };
    frame(f.width, f.height, data, color)
}

fn apv_frame(f: filmcraft_apv::Frame) -> VideoFrame {
    use filmcraft_apv::ChromaFormat as C;
    let chroma = match f.chroma {
        C::Yuv422 => Chroma::C422,
        C::Monochrome | C::Yuv444 | C::Yuv4444 => Chroma::C444,
    };
    let c = f.color;
    let color = coded_colour(f.width, f.height, vui(c.primaries, c.transfer, c.matrix, c.full_range));
    let neutral = 1u16 << u32::from(f.bit_depth).clamp(1, 16).saturating_sub(1);
    let (cb, cr) = if f.chroma == C::Monochrome {
        let u = vec![neutral; (f.width as usize).saturating_mul(f.height as usize)];
        (u.clone(), u)
    } else {
        (f.cb, f.cr)
    };
    let data = if f.bit_depth <= 8 {
        PixelData::Yuv8 { planes: [to8(f.y), to8(cb), to8(cr)], chroma, alpha: None }
    } else {
        PixelData::Yuv16 { planes: [Arc::new(f.y), Arc::new(cb), Arc::new(cr)], chroma, bits: u32::from(f.bit_depth), alpha: None }
    };
    frame(f.width, f.height, data, color)
}

fn dnx_frame(f: filmcraft_dnx::Frame) -> VideoFrame {
    let chroma = match f.chroma {
        filmcraft_dnx::ChromaFormat::Yuv420 => Chroma::C420,
        filmcraft_dnx::ChromaFormat::Yuv422 => Chroma::C422,
        filmcraft_dnx::ChromaFormat::Yuv444 => Chroma::C444,
    };
    let mut color = ColorInfo::REC709;
    if matches!(f.color_volume, filmcraft_dnx::ColorVolume::Bt2020Ncl | filmcraft_dnx::ColorVolume::Bt2020Cl) {
        colour::apply(&mut color, Codes { primaries: 9, transfer: 2, matrix: 9, full_range: None });
    }
    let bits = u32::from(f.bit_depth).clamp(8, 16);
    let (mut y, mut cb, mut cr) = (f.y, f.cb, f.cr);
    if f.rgb {
        // planes hold G, B, R (video range): derive Y'CbCr with the stream's matrix
        let (kr, kb) = color.matrix.kr_kb();
        let kg = 1.0 - kr - kb;
        let s = (1u32 << (bits - 8)) as f32;
        let max = ((1u32 << bits) - 1) as f32;
        let c = 224.0 / 219.0;
        for ((yy, u), v) in y.iter_mut().zip(cb.iter_mut()).zip(cr.iter_mut()) {
            let (g, b, r) = (f32::from(*yy), f32::from(*u), f32::from(*v));
            let l = kr * r + kg * g + kb * b;
            let pb = (b - l) / (2.0 * (1.0 - kb)) * c + 128.0 * s;
            let pr = (r - l) / (2.0 * (1.0 - kr)) * c + 128.0 * s;
            *yy = (l + 0.5).clamp(0.0, max) as u16;
            *u = (pb + 0.5).clamp(0.0, max) as u16;
            *v = (pr + 0.5).clamp(0.0, max) as u16;
        }
    }
    let data = if bits == 8 {
        PixelData::Yuv8 { planes: [to8(y), to8(cb), to8(cr)], chroma, alpha: None }
    } else {
        PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(cb), Arc::new(cr)], chroma, bits, alpha: None }
    };
    frame(f.width, f.height, data, color)
}

fn mpeg2_pic(p: filmcraft_mpeg2v::Picture) -> Pic {
    let info = &p.info;
    let mut color = ColorInfo { matrix: filmcraft_frame::default_matrix(p.width, p.height), ..ColorInfo::REC709 };
    if info.width <= 1024 && info.height <= 576 {
        color.primaries = if info.height == 576 || info.height == 608 { Primaries::Bt601_625 } else { Primaries::Bt601_525 };
    }
    if let Some((prim, transfer, matrix)) = info.colour {
        colour::apply(&mut color, Codes { primaries: prim.into(), transfer: transfer.into(), matrix: matrix.into(), full_range: None });
    }
    let chroma = match p.chroma {
        filmcraft_mpeg2v::ChromaFormat::Yuv420 => Chroma::C420,
        filmcraft_mpeg2v::ChromaFormat::Yuv422 => Chroma::C422,
        filmcraft_mpeg2v::ChromaFormat::Yuv444 => Chroma::C444,
    };
    let field = (!p.progressive_frame).then_some(p.top_field_first);
    let data = PixelData::Yuv8 { planes: [Arc::new(p.y), Arc::new(p.cb), Arc::new(p.cr)], chroma, alpha: None };
    Pic { field, pts: p.pts, frame: frame(p.width, p.height, data, color) }
}

/// Linear (bob) deinterlace of a woven 8- or 16-bit frame in place: the first field's rows are
/// kept, the other field's rows are rebuilt from the rows above and below. Each plane is treated
/// alike (4:2:0 interlaced chroma alternates fields row by row too). Other pixel formats and
/// planes shorter than the frame says are left as is.
pub fn deinterlace(f: &mut VideoFrame, top_first: bool) {
    let (w, h) = (f.width as usize, f.height as usize);
    let dims = |chroma: &Chroma, k: usize| match (k, chroma) {
        (0, _) | (_, Chroma::C444) => (w, h),
        (_, Chroma::C420) => (w.div_ceil(2), h.div_ceil(2)),
        (_, Chroma::C422) => (w.div_ceil(2), h),
    };
    match &mut f.data {
        PixelData::Yuv8 { planes, chroma, .. } => {
            for (k, plane) in planes.iter_mut().enumerate() {
                let (pw, ph) = dims(chroma, k);
                if pw != 0 && ph >= 2 && plane.len() >= pw.saturating_mul(ph) {
                    bob(Arc::make_mut(plane).as_mut_slice(), pw, ph, top_first, |a, b| (u16::from(a) + u16::from(b)).div_ceil(2) as u8);
                }
            }
        }
        PixelData::Yuv16 { planes, chroma, .. } => {
            for (k, plane) in planes.iter_mut().enumerate() {
                let (pw, ph) = dims(chroma, k);
                if pw != 0 && ph >= 2 && plane.len() >= pw.saturating_mul(ph) {
                    bob(Arc::make_mut(plane).as_mut_slice(), pw, ph, top_first, |a, b| (u32::from(a) + u32::from(b)).div_ceil(2) as u16);
                }
            }
        }
        _ => {}
    }
}

/// Rebuild the rows of the field that is not kept from their neighbours (`p` is `pw × ph`).
fn bob<T: Copy>(p: &mut [T], pw: usize, ph: usize, top_first: bool, avg: impl Fn(T, T) -> T) {
    let skip = usize::from(top_first);
    for y in (skip..ph).step_by(2) {
        let above = y.checked_sub(1);
        let below = (y + 1 < ph).then_some(y + 1);
        let (a, b) = match (above, below) {
            (Some(a), Some(b)) => (a, b),
            (Some(a), None) => (a, a),
            (None, Some(b)) => (b, b),
            (None, None) => continue,
        };
        for x in 0..pw {
            let (Some(&va), Some(&vb)) = (p.get(a * pw + x), p.get(b * pw + x)) else { continue };
            if let Some(o) = p.get_mut(y * pw + x) {
                *o = avg(va, vb);
            }
        }
    }
}

/// The frame, or the error for a picture that cannot be converted: no pixels, or planes shorter
/// than its size and chroma format say (a decoder bug or damaged stream must not index past them).
pub fn require_complete(f: &VideoFrame) -> Result<(), VideoError> {
    if f.width == 0 || f.height == 0 || !complete(f) {
        return Err(VideoError::Decode("decoder returned an incomplete picture".into()));
    }
    Ok(())
}

/// Whether a frame's planes hold as many samples as its size and chroma format say (the
/// converter indexes them unchecked).
pub fn complete(f: &VideoFrame) -> bool {
    let (w, h) = (f.width as usize, f.height as usize);
    let sizes = |chroma: &Chroma| -> (usize, usize) {
        match chroma {
            Chroma::C420 => (w.div_ceil(2), h.div_ceil(2)),
            Chroma::C422 => (w.div_ceil(2), h),
            Chroma::C444 => (w, h),
        }
    };
    let n = w.saturating_mul(h);
    match &f.data {
        PixelData::Yuv8 { planes, chroma, alpha } => {
            let (cw, ch) = sizes(chroma);
            let c = cw.saturating_mul(ch);
            planes[0].len() >= n && planes[1].len() >= c && planes[2].len() >= c && alpha.as_ref().is_none_or(|a| a.len() >= n)
        }
        PixelData::Yuv16 { planes, chroma, alpha, .. } => {
            let (cw, ch) = sizes(chroma);
            let c = cw.saturating_mul(ch);
            planes[0].len() >= n && planes[1].len() >= c && planes[2].len() >= c && alpha.as_ref().is_none_or(|a| a.len() >= n)
        }
        _ => true,
    }
}

/// A 64x64 HEVC SPS NAL unit (type 33) with the given chroma format and bit depths.
#[cfg(test)]
pub(crate) fn test_hevc_sps(chroma_format_idc: u32, bit_depth: u32, range_extension: bool) -> Vec<u8> {
    struct Bits(Vec<bool>);
    impl Bits {
        fn put(&mut self, v: u64, n: u32) {
            (0..n).rev().for_each(|i| self.0.push(v >> i & 1 == 1));
        }
        fn ue(&mut self, v: u32) {
            let x = u64::from(v) + 1;
            let n = 63 - x.leading_zeros();
            self.put(0, n);
            self.put(x, n + 1);
        }
    }
    let mut b = Bits(Vec::new());
    b.put(0, 4); // vps id
    b.put(0, 3); // max_sub_layers_minus1
    b.put(1, 1); // temporal id nesting
    b.put(0, 2); // profile space
    b.put(0, 1); // tier
    b.put(if chroma_format_idc == 1 && bit_depth == 8 { 1 } else { 4 }, 5); // profile idc
    b.put(0, 32); // compatibility flags
    b.put(0b1001, 4); // progressive, interlaced, non-packed, frame-only
    b.put(0, 43);
    b.put(0, 1);
    b.put(93, 8); // level idc
    b.ue(0); // sps id
    b.ue(chroma_format_idc);
    if chroma_format_idc == 3 {
        b.put(0, 1);
    }
    b.ue(64);
    b.ue(64);
    b.put(0, 1); // conformance window
    b.ue(bit_depth - 8);
    b.ue(bit_depth - 8);
    b.ue(4); // log2_max_poc_lsb_minus4
    b.put(1, 1); // sub-layer ordering info for every layer
    b.ue(0);
    b.ue(0);
    b.ue(0);
    b.ue(0); // min CB 8
    b.ue(1); // CTB 16
    b.ue(0); // min TB 4
    b.ue(2); // max TB 16
    b.ue(0);
    b.ue(0);
    b.put(0, 4); // scaling list, AMP, SAO, PCM
    b.ue(0); // short-term ref pic sets
    b.put(0, 4); // long-term refs, temporal MVP, strong intra smoothing, VUI
    b.put(u64::from(range_extension), 1); // sps_extension_present
    if range_extension {
        b.put(0x80, 8);
        b.put(1, 9); // one range extension tool on
    }
    b.put(1, 1); // rbsp stop bit
    while !b.0.len().is_multiple_of(8) {
        b.0.push(false);
    }
    let rbsp: Vec<u8> = b.0.chunks(8).map(|c| c.iter().fold(0u8, |a, &x| a << 1 | u8::from(x))).collect();
    // emulation prevention
    let mut nal = vec![0x42, 0x01];
    let mut zeros = 0;
    for &x in &rbsp {
        if zeros >= 2 && x <= 3 {
            nal.push(3);
            zeros = 0;
        }
        nal.push(x);
        zeros = if x == 0 { zeros + 1 } else { 0 };
    }
    nal
}

#[cfg(test)]
mod tests {
    use filmcraft_color::Matrix;

    use super::*;

    /// One H.273 table serves every codec: AV1 signalling primaries 7 (SMPTE 170M) or 11 (DCI-P3)
    /// is no longer decoded as Rec.709 while H.264 / HEVC / APV get another answer.
    #[test]
    fn av1_reads_the_shared_h273_table() {
        let primaries = |code: u8| av1_color(1920, 1080, code, 1, 1, false).primaries;
        assert_eq!(primaries(1), Primaries::Bt709);
        assert_eq!(primaries(5), Primaries::Bt601_625);
        assert_eq!(primaries(6), Primaries::Bt601_525);
        assert_eq!(primaries(7), Primaries::Bt601_525);
        assert_eq!(primaries(9), Primaries::Bt2020);
        assert_eq!(primaries(11), Primaries::P3D65);
        assert_eq!(primaries(12), Primaries::P3D65);
        // unspecified (2) and reserved codes keep Rec.709
        assert_eq!((primaries(2), primaries(200)), (Primaries::Bt709, Primaries::Bt709));
        // and the AV1 path equals what the same code points give an H.264 / HEVC / APV stream
        for code in 0..=255u8 {
            assert_eq!(primaries(code), coded_colour(1920, 1080, vui(code, 1, 1, false)).primaries, "code {code}");
        }
        // matrix: the size default when unspecified, as for the other codecs; range from the flag
        let c = av1_color(640, 480, 1, 1, 2, true);
        assert_eq!((c.matrix, c.range), (Matrix::Bt601, Range::Full));
        assert_eq!(av1_color(1920, 1080, 1, 1, 2, false).matrix, Matrix::Bt709);
    }

    fn yuv8(w: u32, h: u32, chroma: Chroma, y: usize, c: usize, alpha: Option<usize>) -> VideoFrame {
        let data = PixelData::Yuv8 {
            planes: [Arc::new(vec![9u8; y]), Arc::new(vec![9u8; c]), Arc::new(vec![9u8; c])],
            chroma,
            alpha: alpha.map(|n| Arc::new(vec![255u8; n])),
        };
        frame(w, h, data, ColorInfo::REC709)
    }

    /// A short plane (a decoder bug, a damaged stream) is an error, at and just under the size the
    /// frame promises, for every chroma layout, bit depth and the alpha plane.
    #[test]
    fn short_planes_are_incomplete_pictures() {
        // 5x3: 4:2:0 chroma is 3x2 = 6, 4:2:2 is 3x3 = 9, 4:4:4 is 5x3 = 15; luma 15
        for (chroma, c) in [(Chroma::C420, 6usize), (Chroma::C422, 9), (Chroma::C444, 15)] {
            assert!(complete(&yuv8(5, 3, chroma, 15, c, None)), "{chroma:?} exact");
            assert!(complete(&yuv8(5, 3, chroma, 16, c + 1, None)), "{chroma:?} longer is fine");
            assert!(!complete(&yuv8(5, 3, chroma, 14, c, None)), "{chroma:?} luma one short");
            assert!(!complete(&yuv8(5, 3, chroma, 15, c - 1, None)), "{chroma:?} chroma one short");
            assert!(require_complete(&yuv8(5, 3, chroma, 15, c, None)).is_ok());
            assert!(matches!(require_complete(&yuv8(5, 3, chroma, 15, c - 1, None)), Err(VideoError::Decode(m)) if m.contains("incomplete")));
        }
        // alpha is a full-size plane
        assert!(complete(&yuv8(5, 3, Chroma::C420, 15, 6, Some(15))));
        assert!(!complete(&yuv8(5, 3, Chroma::C420, 15, 6, Some(14))));
        // 16-bit planes are held to the same sizes
        let wide = |y: usize| {
            let data = PixelData::Yuv16 {
                planes: [Arc::new(vec![9u16; y]), Arc::new(vec![9u16; 6]), Arc::new(vec![9u16; 6])],
                chroma: Chroma::C420,
                bits: 10,
                alpha: None,
            };
            frame(5, 3, data, ColorInfo::REC709)
        };
        assert!(complete(&wide(15)) && !complete(&wide(14)));
        // no pixels at all
        assert!(matches!(require_complete(&yuv8(0, 3, Chroma::C444, 0, 0, None)), Err(VideoError::Decode(_))));
        assert!(matches!(require_complete(&yuv8(3, 0, Chroma::C444, 0, 0, None)), Err(VideoError::Decode(_))));
        // a frame so large its sample count overflows is incomplete, not a panic
        assert!(!complete(&yuv8(u32::MAX, u32::MAX, Chroma::C420, 15, 6, None)));
    }

    /// `tight` copies the visible rows out of strided planes and stops at a short plane.
    #[test]
    fn tight_copies_rows_and_survives_short_planes() {
        let plane: Vec<u8> = (0..24).collect();
        // exact, and stride = width: the first w*h samples
        assert_eq!(tight(&plane, 4, 4, 3), (0..12).collect::<Vec<u8>>());
        // a stride wider than the width drops the padding
        assert_eq!(tight(&plane, 6, 4, 3), [0, 1, 2, 3, 6, 7, 8, 9, 12, 13, 14, 15]);
        // the last row cut short (needs 5 + 4 = 9 of 8 samples): rows up to it only
        assert_eq!(tight(&plane[..8], 6, 4, 2), [0, 1, 2, 3]);
        // stride == width but too few samples: the rows that fit
        assert_eq!(tight(&plane[..10], 4, 4, 3), [0, 1, 2, 3, 4, 5, 6, 7]);
        // empty, zero-sized and absurd sizes
        assert!(tight::<u8>(&[], 4, 4, 3).is_empty());
        assert!(tight(&plane, 4, 4, 0).is_empty());
        assert!(tight(&plane, 4, 0, 3).is_empty());
        assert!(tight(&plane, usize::MAX, 4, 3).len() <= 4);
        assert!(tight(&plane, 4, usize::MAX, usize::MAX).len() <= plane.len());
    }

    /// A mid-grey frame in every codec's native layout converts to the same linear grey: the Y'CbCr
    /// (or RGB) planes of each format-conversion branch land where the plane sizes, bit depths and
    /// chroma layouts say, whatever the codec.
    fn assert_grey(name: &str, f: &VideoFrame, want: f32) {
        assert!(complete(f), "{name}: planes complete");
        let img = colour::to_rgb(f, 1);
        assert_eq!((img.width, img.height), (f.width as usize, f.height as usize), "{name}");
        for p in &img.data {
            for c in p {
                assert!((c - want).abs() < 0.01, "{name}: {p:?}, want {want}");
            }
        }
    }

    /// Linear value of a video-range grey given as an 8-bit luma code (the reader linearises
    /// BT.709 video with the sRGB curve, as an sRGB display shows it: see clips.rs's flat colours).
    fn video_grey(y8: f32) -> f32 {
        srgb_to_linear((y8 - 16.0) / 219.0)
    }

    fn srgb_to_linear(v: f32) -> f32 {
        if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    }

    #[test]
    fn av1_layouts_and_bit_depths_convert() {
        let pic = |w: usize, h: usize, bits: u8, (sx, sy): (u8, u8), mono: bool| {
            let (cw, ch) = ((w + usize::from(sx)) >> sx, (h + usize::from(sy)) >> sy);
            let (y, mid) = (126u16 << (bits - 8), 128u16 << (bits - 8));
            filmcraft_av1::Picture {
                width: w as u32,
                height: h as u32,
                bit_depth: bits,
                subsampling_x: sx,
                subsampling_y: sy,
                mono_chrome: mono,
                planes: [vec![y; w * h], if mono { vec![] } else { vec![mid; cw * ch] }, if mono { vec![] } else { vec![mid; cw * ch] }],
                color_primaries: 1,
                transfer_characteristics: 1,
                matrix_coefficients: 1,
                full_range: false,
                pts: 0,
                draft: false,
            }
        };
        let want = video_grey(126.0);
        for (name, p, chroma, wide) in [
            ("8-bit 4:2:0", pic(6, 4, 8, (1, 1), false), Chroma::C420, false),
            ("8-bit 4:2:2", pic(6, 4, 8, (1, 0), false), Chroma::C422, false),
            ("10-bit 4:4:4", pic(6, 4, 10, (0, 0), false), Chroma::C444, true),
            ("12-bit 4:2:0 odd size", pic(5, 3, 12, (1, 1), false), Chroma::C420, true),
            ("8-bit mono", pic(6, 4, 8, (1, 1), true), Chroma::C420, false),
            ("10-bit mono", pic(6, 4, 10, (1, 1), true), Chroma::C420, true),
        ] {
            let out = av1_pic(p);
            match (&out.frame.data, wide) {
                (PixelData::Yuv8 { chroma: c, .. }, false) | (PixelData::Yuv16 { chroma: c, .. }, true) => assert_eq!(*c, chroma, "{name}"),
                _ => panic!("{name}: wrong sample width"),
            }
            assert_eq!(out.field, None);
            assert_grey(name, &out.frame, want);
        }
    }

    #[test]
    fn vp9_layouts_rgb_and_mixed_planes_convert() {
        use filmcraft_vp9::Plane;
        let pic = |w: usize, h: usize, (sx, sy): (bool, bool), color_space: u8, wide: bool, y: u16, c: u16| {
            let (cw, ch) = (if sx { w.div_ceil(2) } else { w }, if sy { h.div_ceil(2) } else { h });
            let plane = |n: usize, v: u16| if wide { Plane::U16(vec![v << 2; n]) } else { Plane::U8(vec![v as u8; n]) };
            filmcraft_vp9::Picture {
                width: w as u32,
                height: h as u32,
                chroma_width: cw as u32,
                chroma_height: ch as u32,
                bit_depth: if wide { 10 } else { 8 },
                subsampling_x: sx,
                subsampling_y: sy,
                y: plane(w * h, y),
                u: plane(cw * ch, c),
                v: plane(cw * ch, c),
                y_stride: w,
                uv_stride: cw,
                pts: 0,
                key: true,
                intra_only: false,
                color: filmcraft_vp9::ColorInfo { color_space, full_range: false },
                render_width: w as u32,
                render_height: h as u32,
                draft: false,
            }
        };
        let want = video_grey(126.0);
        for (name, p, chroma) in [
            ("8-bit 4:2:0", pic(6, 4, (true, true), 2, false, 126, 128), Chroma::C420),
            ("10-bit 4:2:2", pic(6, 4, (true, false), 2, true, 126, 128), Chroma::C422),
            ("8-bit 4:4:4", pic(6, 4, (false, false), 2, false, 126, 128), Chroma::C444),
            // 4:4:0 has no format of its own: its chroma rows are repeated up to 4:4:4
            ("8-bit 4:4:0", pic(6, 4, (false, true), 2, false, 126, 128), Chroma::C444),
            ("8-bit 4:4:0 odd height", pic(6, 5, (false, true), 2, false, 126, 128), Chroma::C444),
        ] {
            let out = vp9_pic(p).unwrap_or_else(|| panic!("{name}: no picture"));
            let (PixelData::Yuv8 { chroma: c, .. } | PixelData::Yuv16 { chroma: c, .. }) = &out.frame.data else { panic!("{name}: format") };
            assert_eq!(*c, chroma, "{name}");
            assert_grey(name, &out.frame, want);
        }
        // sRGB (profiles 1 / 3): the planes are G, B, R; mid-grey 128 of 255 through the sRGB curve
        let rgb = vp9_pic(pic(6, 4, (false, false), 7, false, 128, 128)).expect("rgb picture");
        assert!(matches!(rgb.frame.data, PixelData::Rgba8 { .. }));
        let srgb_grey = srgb_to_linear(128.0 / 255.0);
        assert_grey("rgb", &rgb.frame, srgb_grey);
        // 10-bit RGB is reduced to 8 bits
        let rgb10 = vp9_pic(pic(6, 4, (false, false), 7, true, 128, 128)).expect("rgb picture");
        assert_grey("rgb 10-bit", &rgb10.frame, srgb_grey);
        // planes of different sample widths are no picture
        let mut mixed = pic(6, 4, (true, true), 2, false, 126, 128);
        mixed.u = Plane::U16(vec![0; 6]);
        assert!(vp9_pic(mixed).is_none());
        // a plane shorter than the picture says is still converted without indexing past it
        let mut short = pic(6, 4, (false, false), 7, false, 128, 128);
        short.y = Plane::U8(vec![1; 3]);
        assert!(vp9_pic(short).is_some());
    }

    #[test]
    fn hevc_8_and_10_bit_convert() {
        use filmcraft_hevc::Plane;
        for (name, wide) in [("8-bit", false), ("10-bit", true)] {
            let plane = |n: usize, v: u16| if wide { Plane::U16(vec![v << 2; n]) } else { Plane::U8(vec![v as u8; n]) };
            let p = filmcraft_hevc::Picture {
                width: 6,
                height: 4,
                chroma_width: 3,
                chroma_height: 2,
                bit_depth: if wide { 10 } else { 8 },
                y: plane(24, 126),
                u: plane(6, 128),
                v: plane(6, 128),
                y_stride: 6,
                uv_stride: 3,
                pts: 7,
                poc: 0,
                key: true,
                color: filmcraft_hevc::ColorInfo { full_range: false, primaries: 1, transfer: 1, matrix: 1 },
                sar: (0, 0),
                draft: false,
            };
            let out = hevc_pic(p);
            assert_eq!((out.pts, out.field), (7, None));
            assert_eq!(matches!(out.frame.data, PixelData::Yuv16 { bits: 10, .. }), wide, "{name}");
            assert_grey(name, &out.frame, video_grey(126.0));
        }
    }

    #[test]
    fn apv_dnx_and_prores_layouts_convert() {
        let want = video_grey(126.0);
        // APV: 4:2:2 at 10 bits, 4:4:4 at 12, monochrome (no chroma planes: neutral ones are made)
        for (name, chroma, bits) in [
            ("apv 4:2:2 10-bit", filmcraft_apv::ChromaFormat::Yuv422, 10u8),
            ("apv 4:4:4 12-bit", filmcraft_apv::ChromaFormat::Yuv444, 12),
            ("apv mono 10-bit", filmcraft_apv::ChromaFormat::Monochrome, 10),
        ] {
            let mut f = filmcraft_apv::Frame::new(6, 4, chroma, bits, false);
            f.y.fill(126 << (bits - 8));
            let mono = chroma == filmcraft_apv::ChromaFormat::Monochrome;
            if mono {
                f.cb.clear();
                f.cr.clear();
            }
            assert_grey(name, &apv_frame(f), want);
        }
        // DNxHD / DNxHR: 4:2:0 8-bit, 4:4:4 10-bit, and RGB (planes G, B, R in video range)
        for (name, chroma, bits, rgb) in [
            ("dnx 4:2:0 8-bit", filmcraft_dnx::ChromaFormat::Yuv420, 8u8, false),
            ("dnx 4:4:4 10-bit", filmcraft_dnx::ChromaFormat::Yuv444, 10, false),
            ("dnx rgb 8-bit", filmcraft_dnx::ChromaFormat::Yuv444, 8, true),
            ("dnx rgb 12-bit", filmcraft_dnx::ChromaFormat::Yuv444, 12, true),
        ] {
            let mut f = filmcraft_dnx::Frame::new(6, 4, chroma, bits, false);
            f.rgb = rgb;
            let level = 126u16 << (bits - 8);
            f.y.fill(level);
            if rgb {
                f.cb.fill(level);
                f.cr.fill(level);
            }
            assert_grey(name, &dnx_frame(f), want);
        }
        // ProRes 4:4:4 and 4:2:2 at 10 bits
        for (name, chroma) in [("prores 4:4:4", filmcraft_prores::ChromaFormat::Yuv444), ("prores 4:2:2", filmcraft_prores::ChromaFormat::Yuv422)] {
            let mut f = filmcraft_prores::Frame::new(6, 4, chroma, 10, false);
            f.y.fill(126 << 2);
            assert_grey(name, &prores_frame(f), want);
        }
    }

    /// ProRes and DNxHD fields come out woven; their header's field order now reaches the
    /// deinterlacer, which used to see `None` and leave the combing in 10-bit frames.
    #[test]
    fn prores_and_dnx_report_their_field_order() {
        use filmcraft_prores::Interlace as P;
        assert_eq!(prores_field(P::Progressive), None);
        assert_eq!(prores_field(P::TopFieldFirst), Some(true));
        assert_eq!(prores_field(P::BottomFieldFirst), Some(false));
        assert_eq!(dnx_field(filmcraft_dnx::Interlace::Progressive), None);
        assert_eq!(dnx_field(filmcraft_dnx::Interlace::TopFieldFirst), Some(true));
    }

    #[test]
    fn deinterlace_handles_16_bit_422_and_leaves_short_planes() {
        // 2x4 luma woven from fields 400 (top) and 900 (bottom); 4:2:2 chroma 1x4
        let y = vec![400u16, 400, 900, 900, 400, 400, 900, 900];
        let c = vec![512u16, 100, 512, 100];
        let data = PixelData::Yuv16 { planes: [Arc::new(y), Arc::new(c.clone()), Arc::new(c)], chroma: Chroma::C422, bits: 10, alpha: None };
        let mut f = frame(2, 4, data.clone(), ColorInfo::REC709);
        deinterlace(&mut f, true);
        let PixelData::Yuv16 { planes, .. } = &f.data else { panic!("format") };
        assert_eq!(*planes[0], vec![400u16; 8]);
        assert_eq!(*planes[1], vec![512u16; 4]);
        let mut f = frame(2, 4, data, ColorInfo::REC709);
        deinterlace(&mut f, false);
        let PixelData::Yuv16 { planes, .. } = &f.data else { panic!("format") };
        assert_eq!(*planes[0], vec![900u16; 8]);
        assert_eq!(*planes[1], vec![100u16; 4]);
        // a short plane is skipped, the others are still processed
        let data = PixelData::Yuv16 {
            planes: [Arc::new(vec![1u16; 3]), Arc::new(vec![5u16, 9, 5, 9]), Arc::new(vec![5u16, 9, 5, 9])],
            chroma: Chroma::C422,
            bits: 10,
            alpha: None,
        };
        let mut f = frame(2, 4, data, ColorInfo::REC709);
        deinterlace(&mut f, true);
        let PixelData::Yuv16 { planes, .. } = &f.data else { panic!("format") };
        assert_eq!(*planes[0], vec![1u16; 3]);
        assert_eq!(*planes[1], vec![5u16; 4]);
    }

    /// 4:2:2, 4:4:4, 12+ bit and range-extension HEVC is refused up front (the decoder rejects it at
    /// the first frame), as H.264 already was; plain 8- and 10-bit 4:2:0 is fine.
    #[test]
    fn hevc_the_decoder_cannot_do_is_reported_at_probe_time() {
        assert!(filmcraft_hevc::params::Sps::parse(&filmcraft_bitstream::unescape_rbsp(&test_hevc_sps(1, 8, false)[2..])).is_ok());
        assert!(hevc_sps_unsupported(&test_hevc_sps(1, 8, false)).is_none());
        assert!(hevc_sps_unsupported(&test_hevc_sps(1, 10, false)).is_none());
        assert!(hevc_sps_unsupported(&test_hevc_sps(1, 12, false)).is_none());
        for (chroma, depth, ext) in [(2, 10, false), (3, 8, false), (1, 14, false), (1, 8, true)] {
            let why = hevc_sps_unsupported(&test_hevc_sps(chroma, depth, ext));
            assert!(matches!(why, Some(VideoError::Unsupported(ref w)) if w.starts_with("HEVC: ")), "{chroma} {depth} {ext}: {why:?}");
        }
        // through an hvcC record, and the Annex B finder
        let record = |sps: Vec<u8>| filmcraft_isobmff::HevcConfig {
            arrays: vec![filmcraft_isobmff::HevcNalArray { completeness: true, nal_type: 33, nalus: vec![sps] }],
            ..Default::default()
        };
        assert!(hevc_hvcc_unsupported(&record(test_hevc_sps(2, 10, false))).is_some());
        assert!(hevc_hvcc_unsupported(&record(test_hevc_sps(1, 10, false))).is_none());
        // no SPS, a truncated or garbage one: no verdict (the decoder reports it if it matters)
        assert!(hevc_hvcc_unsupported(&filmcraft_isobmff::HevcConfig::default()).is_none());
        assert!(hevc_sps_unsupported(&[0x42, 0x01, 0xFF]).is_none());
        assert!(hevc_sps_unsupported(&[]).is_none());
        let mut annexb = vec![0, 0, 0, 1, 0x40, 0x01, 0xAA, 0, 0, 1];
        annexb.extend(test_hevc_sps(2, 10, false));
        assert!(hevc_annexb_sps(&annexb).is_some_and(|n| hevc_sps_unsupported(&n).is_some()));
    }

    /// VP9 has no transfer or primaries (BT.2020 aside); its `color_space` keeps its old meaning.
    #[test]
    fn vp9_color_space_through_the_shared_table() {
        let c = vp9_color(1920, 1080, 5, false);
        assert_eq!((c.matrix, c.primaries, c.range, c.transfer), (Matrix::Bt2020Ncl, Primaries::Bt2020, Range::Limited, Transfer::Bt709));
        assert_eq!(vp9_color(1920, 1080, 1, false).matrix, Matrix::Bt601);
        assert_eq!(vp9_color(1920, 1080, 3, false).matrix, Matrix::Bt601);
        assert_eq!(vp9_color(640, 480, 2, true).matrix, Matrix::Bt709);
        assert_eq!(vp9_color(640, 480, 2, true).range, Range::Full);
        // unknown colour space: the size default
        assert_eq!(vp9_color(640, 480, 0, false).matrix, Matrix::Bt601);
        assert_eq!(vp9_color(1920, 1080, 0, false).matrix, Matrix::Bt709);
    }

    #[test]
    fn deinterlace_rebuilds_the_second_field() {
        // 2×4 luma woven from fields 10 (top) and 200 (bottom); chroma 1×2
        let y = vec![10, 10, 200, 200, 10, 10, 200, 200];
        let data = PixelData::Yuv8 { planes: [Arc::new(y), Arc::new(vec![128, 60]), Arc::new(vec![128, 60])], chroma: Chroma::C420, alpha: None };
        let mut f = frame(2, 4, data.clone(), ColorInfo::REC709);
        deinterlace(&mut f, true);
        let PixelData::Yuv8 { planes, .. } = &f.data else { panic!("format") };
        assert_eq!(*planes[0], vec![10, 10, 10, 10, 10, 10, 10, 10]);
        assert_eq!(*planes[1], vec![128, 128]);
        let mut f = frame(2, 4, data, ColorInfo::REC709);
        deinterlace(&mut f, false);
        let PixelData::Yuv8 { planes, .. } = &f.data else { panic!("format") };
        assert_eq!(*planes[0], vec![200, 200, 200, 200, 200, 200, 200, 200]);
        // short planes are left alone
        let mut f = frame(
            4,
            4,
            PixelData::Yuv8 { planes: [Arc::new(vec![1]), Arc::new(vec![]), Arc::new(vec![])], chroma: Chroma::C420, alpha: None },
            ColorInfo::REC709,
        );
        deinterlace(&mut f, true);
        let PixelData::Yuv8 { planes, .. } = &f.data else { panic!("format") };
        assert_eq!((planes[0].to_vec(), planes[1].len(), planes[2].len()), (vec![1], 0, 0));
    }

    /// 4:4:4 and 4:2:2 chroma are woven row by row like luma; an odd height keeps its last row.
    #[test]
    fn deinterlace_other_layouts_and_odd_heights() {
        // 1x5 luma 10/200/10/200/10 (top field = rows 0, 2, 4), 4:4:4 chroma the same
        let col = vec![10u8, 200, 10, 200, 10];
        let data = PixelData::Yuv8 { planes: [Arc::new(col.clone()), Arc::new(col.clone()), Arc::new(col)], chroma: Chroma::C444, alpha: None };
        let mut f = frame(1, 5, data, ColorInfo::REC709);
        deinterlace(&mut f, true);
        let PixelData::Yuv8 { planes, .. } = &f.data else { panic!("format") };
        assert!(planes.iter().all(|p| **p == vec![10u8; 5]));
        // keeping the bottom field: row 0 has no row above and copies row 1
        let col = vec![10u8, 200, 10, 200, 10];
        let data = PixelData::Yuv8 { planes: [Arc::new(col), Arc::new(vec![0; 5]), Arc::new(vec![0; 5])], chroma: Chroma::C422, alpha: None };
        let mut f = frame(1, 5, data, ColorInfo::REC709);
        deinterlace(&mut f, false);
        let PixelData::Yuv8 { planes, .. } = &f.data else { panic!("format") };
        assert_eq!(*planes[0], vec![200u8; 5]);
        // a single row cannot be rebuilt: left alone
        let data = PixelData::Yuv8 { planes: [Arc::new(vec![7]), Arc::new(vec![7]), Arc::new(vec![7])], chroma: Chroma::C444, alpha: None };
        let mut f = frame(1, 1, data, ColorInfo::REC709);
        deinterlace(&mut f, true);
        let PixelData::Yuv8 { planes, .. } = &f.data else { panic!("format") };
        assert_eq!(*planes[0], vec![7u8]);
    }
}
