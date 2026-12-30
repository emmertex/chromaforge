//! PSD/PSB merged-composite reader (8/16/32-bit gray, RGB, CMYK, indexed, duotone-as-gray;
//! raw or PackBits RLE; ICC 1039, EXIF 1058, XMP 1060; merged transparency as
//! [`lcc_psd::file::merged_alpha_in_section`] finds it)
//! and flat-file writer ([`encode`], 8/16-bit gray/RGB).

use crate::convert::{Buf, Meta, Model, Raw, VISIBLE_ALPHA, check_size, finish};
use crate::encode::{EncodeImage, EncodeMeta, Samples};
use crate::{DecodeOptions, Decoded, Error, Format, Result};

const F: Format = Format::Psd;

fn err(s: &str) -> Error {
    Error::Malformed(F, s.to_string())
}

struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.p.checked_add(n).filter(|&e| e <= self.b.len()).ok_or_else(|| err("truncated"))?;
        let s = &self.b[self.p..end];
        self.p = end;
        Ok(s)
    }
    fn u16(&mut self) -> Result<u16> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32> {
        let s = self.take(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn u64(&mut self) -> Result<u64> {
        let s = self.take(8)?;
        Ok(u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
    }
}

pub(crate) fn decode(bytes: &[u8], opts: &DecodeOptions) -> Result<Decoded> {
    let mut r = Rd { b: bytes, p: 0 };
    if r.take(4)? != b"8BPS" {
        return Err(err("bad signature"));
    }
    let version = r.u16()?;
    let psb = match version {
        1 => false,
        2 => true,
        _ => return Err(err("bad version")),
    };
    r.take(6)?;
    let channels = r.u16()? as usize;
    let height = r.u32()? as usize;
    let width = r.u32()? as usize;
    let depth = r.u16()?;
    let mode = r.u16()?;
    check_size(F, width as u64, height as u64, opts)?;
    if channels == 0 || channels > 56 {
        return Err(err("bad channel count"));
    }

    let cm_len = r.u32()? as usize;
    let color_mode_data = r.take(cm_len)?;

    let res_len = r.u32()? as usize;
    let res = r.take(res_len)?;
    let (icc, exif, xmp, named_channels) = resources(res);

    let lm_len = if psb { r.u64()? } else { u64::from(r.u32()?) };
    let lm = r.take(usize::try_from(lm_len).map_err(|_| err("truncated"))?)?;
    let ps_version = if psb { lcc_psd::Version::Psb } else { lcc_psd::Version::Psd };
    let ps_header = lcc_psd::Header::new(ps_version, width as u32, height as u32, channels as u16, depth, lcc_psd::ColorMode::from_u16(mode));
    let merged_transparency = lcc_psd::file::merged_alpha_in_section(&ps_header, lm, named_channels);

    let compression = r.u16()?;
    let bpc = match depth {
        8 => 1usize,
        16 => 2,
        32 => 4,
        1 => return Err(Error::Unsupported(F, "1-bit bitmap PSD")),
        _ => return Err(err("bad depth")),
    };
    let (model, n_color) = match mode {
        1 | 8 => (Model::Gray, 1),
        2 => (Model::Rgb, 1),
        3 => (Model::Rgb, 3),
        4 => (Model::Cmyk, 4),
        7 => (Model::Gray, 1),
        9 => return Err(Error::Unsupported(F, "Lab PSD")),
        _ => return Err(err("unknown colour mode")),
    };
    if channels < n_color {
        return Err(err("too few channels"));
    }
    let alpha = merged_transparency && channels > n_color && mode != 2;
    // Decode colour (+ alpha) planes only; skip trailing spot/mask channels.
    let used = n_color + alpha as usize;
    let too_large = || Error::TooLarge(width as u64, height as u64);
    let n = width.checked_mul(height).ok_or_else(too_large)?;
    let row_bytes = width.checked_mul(bpc).ok_or_else(too_large)?;
    let plane = n.checked_mul(bpc).ok_or_else(too_large)?;
    let mut planes: Vec<Vec<u8>> = Vec::with_capacity(used);
    match compression {
        0 => {
            // Raw planes are borrowed from the input, so their size is bounded by the file.
            for _ in 0..used {
                planes.push(r.take(plane)?.to_vec());
            }
        }
        1 => {
            // Row byte-count table: one entry per row per channel (all channels, since the data
            // follows it). Taken from the input before anything is allocated from it.
            let entry = if psb { 4 } else { 2 };
            let table_len = channels.checked_mul(height).and_then(|c| c.checked_mul(entry)).ok_or_else(|| err("truncated"))?;
            let table = r.take(table_len)?;
            let count = |i: usize| -> usize {
                let at = i.saturating_mul(entry);
                match table.get(at..at.saturating_add(entry)) {
                    Some(&[a, b]) => usize::from(u16::from_be_bytes([a, b])),
                    Some(&[a, b, c, d]) => u32::from_be_bytes([a, b, c, d]) as usize,
                    _ => 0,
                }
            };
            // PackBits expands <=64x (2-byte run -> 128 bytes); validate min_row and total data_len
            // before allocating to bound decoded planes by file size.
            let min_row = row_bytes.div_ceil(128).saturating_mul(2);
            let mut data_len = 0usize;
            for i in 0..used.saturating_mul(height) {
                let c = count(i);
                if c < min_row {
                    return Err(err("RLE row too short for its width"));
                }
                data_len = data_len.saturating_add(c);
            }
            if data_len > bytes.len().saturating_sub(r.p) {
                return Err(err("truncated"));
            }
            for c in 0..used {
                let mut out = zeroed::<u8>(plane, too_large)?;
                for (y, row) in out.chunks_exact_mut(row_bytes).enumerate() {
                    let src = r.take(count(c * height + y))?;
                    unpackbits(src, row)?;
                }
                planes.push(out);
            }
        }
        _ => return Err(Error::Unsupported(F, "ZIP-compressed merged image data")),
    }
    let samples = n.checked_mul(used).ok_or_else(too_large)?;

    // Interleave to device samples.
    let buf = if mode == 2 {
        // Indexed → 8-bit RGB via the 768-byte palette.
        let (Some(pal), true) = (color_mode_data.get(..768), depth == 8) else {
            return Err(err("bad indexed palette"));
        };
        let idx = planes.first().ok_or_else(|| err("missing plane"))?;
        let mut v = zeroed::<u8>(n.checked_mul(3).ok_or_else(too_large)?, too_large)?;
        for (o, &i) in v.as_chunks_mut::<3>().0.iter_mut().zip(idx) {
            let i = i as usize;
            *o = [pal[i], pal[256 + i], pal[512 + i]];
        }
        Buf::U8(v)
    } else {
        let cmyk = model == Model::Cmyk;
        match bpc {
            1 => {
                let mut v = zeroed::<u8>(samples, too_large)?;
                for (c, p) in planes.iter().enumerate() {
                    for (o, &x) in v.iter_mut().skip(c).step_by(used).zip(p) {
                        // PSD CMYK stores 255 = no ink; our CMYK convention is 0 = no ink.
                        *o = if cmyk && c < 4 { 255 - x } else { x };
                    }
                }
                Buf::U8(v)
            }
            2 => {
                let mut v = zeroed::<u16>(samples, too_large)?;
                for (c, p) in planes.iter().enumerate() {
                    for (o, s) in v.iter_mut().skip(c).step_by(used).zip(p.as_chunks::<2>().0) {
                        let x = u16::from_be_bytes(*s);
                        *o = if cmyk && c < 4 { 65535 - x } else { x };
                    }
                }
                Buf::U16(v)
            }
            _ => {
                let mut v = zeroed::<f32>(samples, too_large)?;
                for (c, p) in planes.iter().enumerate() {
                    for (o, s) in v.iter_mut().skip(c).step_by(used).zip(p.as_chunks::<4>().0) {
                        let x = f32::from_be_bytes(*s);
                        *o = if cmyk && c < 4 { 1.0 - x } else { x };
                    }
                }
                Buf::F32(v)
            }
        }
    };
    // A transparent RGB merged image is stored matted against white (gray and CMYK are read as
    // stored, as `lcc_psd`'s composite reader does): the matte comes off, or flattening the result
    // onto white would whiten it a second time.
    let mut buf = buf;
    if alpha && mode == 3 {
        unmatte(&mut buf);
    }
    let raw = Raw { width, height, model, alpha, premultiplied: false, buf, bit_depth: depth as u8 };
    finish(F, raw, Meta { icc, exif, xmp, ..Default::default() }, (width as u32, height as u32), opts)
}

/// Take the white matte off interleaved RGBA samples, leaving straight colour.
fn unmatte(buf: &mut Buf) {
    fn each<T: Copy + PartialEq>(v: &mut [T], opaque: T, f: impl Fn(T, T) -> T) {
        for [r, g, b, a] in v.as_chunks_mut::<4>().0 {
            if *a != opaque {
                (*r, *g, *b) = (f(*r, *a), f(*g, *a), f(*b, *a));
            }
        }
    }
    match buf {
        Buf::U8(v) => each(v, u8::MAX, lcc_psd::pixels::unmatte_u8),
        Buf::U16(v) => each(v, u16::MAX, lcc_psd::pixels::unmatte_u16),
        // (next to no alpha, a float sample is left as stored rather than divided into a huge number)
        Buf::F32(v) => each(v, 1.0, |c, a| if a >= VISIBLE_ALPHA { lcc_psd::pixels::unmatte_f32(c, a) } else { c }),
    }
}

/// The largest side a PSD (version 1) may have; larger documents need PSB.
pub const MAX_SIDE: u32 = 30_000;

/// Write a flat PSD: header, the image resources for `meta` (resolution 1005, ICC 1039, EXIF
/// 1058, XMP 1060), an empty layer section and the merged image. 8-bit planes are PackBits
/// compressed, 16-bit ones stored raw (PackBits saves little on 16-bit photos). Gray or RGB;
/// alpha is dropped (the render is opaque). Float samples are refused.
pub(crate) fn encode(img: &EncodeImage, meta: &EncodeMeta) -> Result<Vec<u8>> {
    img.validate()?;
    let (w, h) = (img.width, img.height);
    if w > MAX_SIDE || h > MAX_SIDE {
        return Err(Error::Encode(format!("{w} × {h} is larger than a PSD can hold ({MAX_SIDE} px a side): use TIFF")));
    }
    let ch = usize::from(img.channels);
    let color = if ch <= 2 { 1 } else { 3 };
    let (depth, bpc) = match img.samples {
        Samples::U8(_) => (8u16, 1usize),
        Samples::U16(_) => (16, 2),
        Samples::F32(_) => return Err(Error::Encode("32-bit float PSD is not supported: use TIFF".into())),
    };
    let (wu, hu) = (w as usize, h as usize);
    let mut b = Vec::new();
    b.extend_from_slice(b"8BPS");
    b.extend_from_slice(&1u16.to_be_bytes());
    b.extend_from_slice(&[0; 6]);
    b.extend_from_slice(&(color as u16).to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&depth.to_be_bytes());
    b.extend_from_slice(&(if color == 1 { 1u16 } else { 3 }).to_be_bytes());
    b.extend_from_slice(&0u32.to_be_bytes()); // colour mode data
    let res = resource_section(meta)?;
    b.extend_from_slice(&u32::try_from(res.len()).map_err(|_| Error::Encode("metadata too large for PSD".into()))?.to_be_bytes());
    b.extend_from_slice(&res);
    b.extend_from_slice(&0u32.to_be_bytes()); // layer and mask information: none
    // planar samples, one plane per colour channel (big-endian)
    let plane = |c: usize| -> Vec<u8> {
        let mut p = Vec::with_capacity(wu * hu * bpc);
        match img.samples {
            Samples::U8(s) => p.extend(s.iter().skip(c).step_by(ch).take(wu * hu)),
            Samples::U16(s) => s.iter().skip(c).step_by(ch).take(wu * hu).for_each(|v| p.extend_from_slice(&v.to_be_bytes())),
            Samples::F32(_) => {}
        }
        p
    };
    if bpc == 1 {
        b.extend_from_slice(&1u16.to_be_bytes());
        let mut counts = Vec::with_capacity(color * hu * 2);
        let mut data = Vec::new();
        for c in 0..color {
            for row in plane(c).chunks_exact(wu) {
                let start = data.len();
                packbits(row, &mut data);
                let n = u16::try_from(data.len() - start).map_err(|_| Error::Encode("PSD row too long".into()))?;
                counts.extend_from_slice(&n.to_be_bytes());
            }
        }
        b.extend_from_slice(&counts);
        b.extend_from_slice(&data);
    } else {
        b.extend_from_slice(&0u16.to_be_bytes());
        for c in 0..color {
            b.extend_from_slice(&plane(c));
        }
    }
    Ok(b)
}

/// The image resources section for `meta`.
fn resource_section(meta: &EncodeMeta) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut add = |id: u16, data: &[u8]| -> Result<()> {
        let len = resource_len(data.len())?;
        out.extend_from_slice(b"8BIM");
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&[0, 0]); // empty Pascal name, padded to even
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        Ok(())
    };
    if let Some(ppi) = meta.ppi.filter(|p| *p > 0) {
        // ResolutionInfo: 16.16 fixed pixels per inch, unit 1 (ppi), display unit 1 (inches), twice
        let fixed = (u32::from(ppi) << 16).to_be_bytes();
        let one = 1u16.to_be_bytes();
        add(1005, &[&fixed[..], &one, &one, &fixed, &one, &one].concat())?;
    }
    if let Some(icc) = meta.icc {
        add(1039, icc)?;
    }
    if let Some(exif) = meta.exif {
        add(1058, exif)?;
    }
    if let Some(xmp) = meta.xmp {
        add(1060, xmp.as_bytes())?;
    }
    Ok(out)
}

/// One image resource's length field (a `u32`); a block too large for it is refused, never truncated.
fn resource_len(len: usize) -> Result<u32> {
    u32::try_from(len).map_err(|_| Error::Encode("metadata block too large for PSD (4 GiB limit): drop it or use TIFF".into()))
}

/// PackBits: append one encoded row of `src` to `out` (runs of 2+ equal bytes as repeats, the
/// rest as literals of at most 128 bytes).
fn packbits(src: &[u8], out: &mut Vec<u8>) {
    let mut rest = src;
    while let Some(&b) = rest.first() {
        // a run of 2 to 128 equal bytes
        let run = rest.iter().take(128).take_while(|&&x| x == b).count();
        if run >= 2 {
            // 1 - run in 2..=128: -1..=-127, as a signed byte
            out.push((1 - run as i16) as i8 as u8);
            out.push(b);
            rest = rest.get(run..).unwrap_or_default();
            continue;
        }
        // a literal of 1 to 128 bytes: up to the next pair of equal bytes, or the end of the row
        let unpaired = rest.windows(2).take(128).take_while(|w| w.first() != w.get(1)).count();
        let len = if unpaired.saturating_add(1) == rest.len() { rest.len() } else { unpaired };
        let (lit, tail) = rest.split_at_checked(len.clamp(1, 128)).unwrap_or((rest, &[][..]));
        out.push(lit.len().saturating_sub(1) as u8);
        out.extend_from_slice(lit);
        rest = tail;
    }
}

/// Stored dimensions and EXIF orientation (resource 1058) from the header and image resources,
/// without reading the merged image data. Refused, as a decode would refuse it: an unsupported
/// depth, colour mode or compression, or merged image data that runs past the end of the file
/// (truncated). The run-length data itself is not unpacked.
pub(crate) fn header(bytes: &[u8]) -> Result<(u32, u32, u16)> {
    let mut r = Rd { b: bytes, p: 0 };
    if r.take(4)? != b"8BPS" {
        return Err(err("bad signature"));
    }
    let psb = match r.u16()? {
        1 => false,
        2 => true,
        _ => return Err(err("bad version")),
    };
    r.take(6)?;
    let channels = r.u16()? as usize;
    let height = r.u32()? as usize;
    let width = r.u32()? as usize;
    let depth = r.u16()?;
    let mode = r.u16()?;
    check_size(F, width as u64, height as u64, &DecodeOptions::default())?;
    if channels == 0 || channels > 56 {
        return Err(err("bad channel count"));
    }
    let cm_len = r.u32()? as usize;
    let color_mode_data = r.take(cm_len)?;
    let res_len = r.u32()? as usize;
    let (_, exif, ..) = resources(r.take(res_len)?);
    let lm_len = if psb { r.u64()? as usize } else { r.u32()? as usize };
    r.take(lm_len)?;
    let compression = r.u16()?;
    let bpc = match depth {
        8 => 1usize,
        16 => 2,
        32 => 4,
        1 => return Err(Error::Unsupported(F, "1-bit bitmap PSD")),
        _ => return Err(err("bad depth")),
    };
    let n_color = match mode {
        1 | 8 | 7 | 2 => 1,
        3 => 3,
        4 => 4,
        9 => return Err(Error::Unsupported(F, "Lab PSD")),
        _ => return Err(err("unknown colour mode")),
    };
    if channels < n_color {
        return Err(err("too few channels"));
    }
    if mode == 2 && (color_mode_data.len() < 768 || depth != 8) {
        return Err(err("bad indexed palette"));
    }
    let rest = bytes.len().saturating_sub(r.p);
    let need = match compression {
        0 => width.checked_mul(height).and_then(|n| n.checked_mul(bpc)).and_then(|n| n.checked_mul(channels)),
        1 => {
            // the row byte counts, then the rows they count
            let rows = channels.checked_mul(height).ok_or_else(|| err("truncated"))?;
            let table = rows.checked_mul(if psb { 4 } else { 2 }).filter(|&t| t <= rest).ok_or_else(|| err("truncated"))?;
            let mut total = table;
            for _ in 0..rows {
                total = total.saturating_add(if psb { r.u32()? as usize } else { r.u16()? as usize });
            }
            Some(total)
        }
        _ => return Err(Error::Unsupported(F, "ZIP-compressed merged image data")),
    };
    if need.is_none_or(|n| n > rest) {
        return Err(err("truncated"));
    }
    let orientation = exif.as_deref().map(crate::exif::summarize).unwrap_or_default().orientation.unwrap_or(1);
    Ok((width as u32, height as u32, orientation))
}

/// A zero-filled buffer whose allocation failure is an error, not an abort.
fn zeroed<T: Clone + Default>(len: usize, too_large: impl Fn() -> Error) -> Result<Vec<T>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| too_large())?;
    v.resize(len, T::default());
    Ok(v)
}

/// PackBits: decode one row into `row`. The run data must fill the row: data that ends early or runs
/// past the row is damage and refused, as the document reader (`lcc_psd::compression::packbits`)
/// refuses it. Bytes left once the row is full are ignored.
fn unpackbits(mut src: &[u8], row: &mut [u8]) -> Result<()> {
    let short = || err("RLE row ends before its width");
    let long = || err("RLE row overruns its width");
    let mut at = 0;
    while at < row.len() {
        let (&h, rest) = src.split_first().ok_or_else(short)?;
        src = rest;
        let h = h as i8;
        if h >= 0 {
            let n = h as usize + 1;
            let (lit, rest) = src.split_at_checked(n).ok_or_else(short)?;
            row.get_mut(at..at + n).ok_or_else(long)?.copy_from_slice(lit);
            at += n;
            src = rest;
        } else if h != -128 {
            let n = (1 - h as isize) as usize;
            let (&b, rest) = src.split_first().ok_or_else(short)?;
            src = rest;
            row.get_mut(at..at + n).ok_or_else(long)?.fill(b);
            at += n;
        }
    }
    Ok(())
}

/// ICC, EXIF and XMP (the first of each, as `lcc_psd::PsdFile::resource` answers), and whether a
/// resource names the extra channels. Blocks of every signature the document reader takes are walked.
fn resources(mut b: &[u8]) -> (Option<Vec<u8>>, Option<Vec<u8>>, Option<String>, bool) {
    let (mut icc, mut exif, mut xmp) = (None, None, None);
    let mut named = false;
    while b.len() >= 12 && b.first_chunk::<4>().is_some_and(|s| lcc_psd::resources::SIGNATURES.contains(s)) {
        let id = u16::from_be_bytes([b[4], b[5]]);
        let name_len = b[6] as usize;
        let name_total = (1 + name_len + 1) & !1;
        let p = 6 + name_total;
        if p + 4 > b.len() {
            break;
        }
        let size = u32::from_be_bytes([b[p], b[p + 1], b[p + 2], b[p + 3]]) as usize;
        let start = p + 4;
        let Some(data) = start.checked_add(size).and_then(|end| b.get(start..end)) else { break };
        match id {
            1039 if icc.is_none() => icc = Some(data.to_vec()),
            1058 if exif.is_none() => exif = Some(data.strip_prefix(b"Exif\0\0").unwrap_or(data).to_vec()),
            1060 if xmp.is_none() => xmp = Some(String::from_utf8_lossy(data).trim_end_matches('\0').to_string()),
            _ => named |= lcc_psd::resources::ids::ALPHA_CHANNEL_NAMES.contains(&id) && !data.is_empty(),
        }
        let next = start + ((size + 1) & !1);
        b = b.get(next..).unwrap_or(&[]);
    }
    (icc, exif, xmp, named)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A resource length at `u32::MAX` fits its field; one more is an error, never a truncated length.
    #[test]
    #[cfg(target_pointer_width = "64")]
    fn resource_length_is_checked_not_truncated() {
        assert_eq!(resource_len(0).unwrap(), 0);
        assert_eq!(resource_len(u32::MAX as usize).unwrap(), u32::MAX);
        for len in [u32::MAX as usize + 1, u32::MAX as usize + 2, usize::MAX] {
            let e = resource_len(len).unwrap_err();
            assert!(matches!(e, Error::Encode(ref m) if m.contains("too large")), "{len}: {e:?}");
        }
        // an ordinary section still carries its resources
        let icc = [1u8, 2, 3];
        let meta = EncodeMeta { icc: Some(&icc), ..Default::default() };
        let out = resource_section(&meta).unwrap();
        assert_eq!(&out[..4], b"8BIM");
        assert_eq!(out[8..12], 3u32.to_be_bytes());
    }

    #[test]
    fn packbits() {
        let mut out = [0u8; 6];
        unpackbits(&[0xFE, 0xAA, 0x02, 0x80, 0x00, 0x2A], &mut out).unwrap();
        assert_eq!(out, [0xAA, 0xAA, 0xAA, 0x80, 0x00, 0x2A]);
        // bytes after a full row are ignored
        let mut out = [0u8; 2];
        unpackbits(&[0x01, 7, 8, 0x05, 9], &mut out).unwrap();
        assert_eq!(out, [7, 8]);
    }

    /// Run data that does not fill its row is damage: no zero padding.
    #[test]
    fn packbits_short_data_is_an_error() {
        let mut out = [0u8; 4];
        // nothing at all, a run one byte short of the row, a literal cut off, a repeat without its byte
        for src in [&[][..], &[0x02, 1, 2, 3], &[0x03, 7, 8], &[0xFD], &[0x80]] {
            let e = unpackbits(src, &mut out).unwrap_err();
            assert!(matches!(e, Error::Malformed(_, ref m) if m.contains("ends before")), "{src:?}: {e:?}");
        }
        unpackbits(&[0x03, 1, 2, 3, 4], &mut out).unwrap();
        assert_eq!(out, [1, 2, 3, 4]);
    }

    /// The two PackBits decoders in the tree accept the same rows, with the same bytes.
    #[test]
    fn packbits_agrees_with_the_document_reader() {
        let alphabet = [0u8, 1, 2, 5, 0x7F, 0x80, 0x81, 0xFD, 0xFF];
        let mut inputs = vec![Vec::new()];
        let mut from = 0;
        for _ in 0..4 {
            let to = inputs.len();
            for i in from..to {
                for b in alphabet {
                    let mut next: Vec<u8> = inputs[i].clone();
                    next.push(b);
                    inputs.push(next);
                }
            }
            from = to;
        }
        for src in &inputs {
            for width in 0..6 {
                let mut row = vec![0u8; width];
                let flat = unpackbits(src, &mut row).ok().map(|()| row);
                assert_eq!(flat, lcc_psd::compression::packbits::decode(src, width).ok(), "{src:?} into {width}");
            }
        }
    }

    /// A damaged run-length file is refused, not imported with black runs.
    #[test]
    fn a_short_rle_row_refuses_the_file() {
        // 4 × 1 gray 8-bit: the row's counted bytes are a literal of 2
        let mut b = header(1, 4, 1, 8, 1, 1);
        b.extend_from_slice(&3u16.to_be_bytes());
        b.extend_from_slice(&[0x01, 9, 9]);
        let e = decode(&b, &DecodeOptions::default()).unwrap_err();
        assert!(matches!(e, Error::Malformed(_, ref m) if m.contains("ends before")), "{e:?}");
    }

    #[test]
    fn packbits_overrun_is_an_error() {
        // Repeat run of 128 into a 4-byte row.
        let mut out = [0u8; 4];
        assert!(unpackbits(&[0x81, 0xAA], &mut out).is_err());
        // Literal run of 6 into a 4-byte row.
        assert!(unpackbits(&[0x05, 1, 2, 3, 4, 5, 6], &mut out).is_err());
    }

    /// PSD header + empty colour-mode/resources/layer sections + compression id.
    fn header(channels: u16, w: u32, h: u32, depth: u16, mode: u16, compression: u16) -> Vec<u8> {
        let mut b = b"8BPS".to_vec();
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&[0; 6]);
        b.extend_from_slice(&channels.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&depth.to_be_bytes());
        b.extend_from_slice(&mode.to_be_bytes());
        b.extend_from_slice(&[0; 12]); // colour mode data, resources, layer & mask: all empty
        b.extend_from_slice(&compression.to_be_bytes());
        b
    }

    /// The 1 Gpx cap these tests were written against (the default is now 512 MP, which refuses
    /// their images before the checks they test).
    const GPX: DecodeOptions = DecodeOptions { max_size: None, max_pixels: 1 << 30, max_bytes: crate::DEFAULT_MAX_BYTES };

    #[test]
    fn huge_rle_with_truncated_count_table_is_rejected_before_allocating() {
        // 1 × 2^30 px, 56 channels: the row table alone would be 56 Gi entries; the file has 4 bytes.
        let mut b = header(56, 1, 1 << 30, 32, 3, 1);
        b.extend_from_slice(&[0, 0, 0, 0]);
        let e = decode(&b, &GPX).unwrap_err();
        assert!(matches!(e, Error::Malformed(_, ref m) if m == "truncated"), "{e:?}");
    }

    #[test]
    fn huge_rle_of_empty_rows_is_rejected_before_allocating() {
        // 2^30 × 1 px RGB at 32 bits: every row count is 0, which used to zero-pad 3 × 4 GiB.
        let mut b = header(3, 1 << 30, 1, 32, 3, 1);
        b.extend_from_slice(&[0; 6]);
        let e = decode(&b, &GPX).unwrap_err();
        assert!(matches!(e, Error::Malformed(_, ref m) if m.contains("too short")), "{e:?}");
        // 1 Gpx RGB 8-bit whose (plausible) row counts claim more data than the file holds.
        let mut b = header(3, 1 << 20, 1 << 10, 8, 3, 1);
        b.extend_from_slice(&[0xFF; 3 * 1024 * 2]);
        let e = decode(&b, &GPX).unwrap_err();
        assert!(matches!(e, Error::Malformed(_, ref m) if m == "truncated"), "{e:?}");
    }

    #[test]
    fn rle_repeat_run_past_row_width_is_an_error() {
        // 4 × 1 gray 8-bit; the single row is a 128-byte repeat run.
        let mut b = header(1, 4, 1, 8, 1, 1);
        b.extend_from_slice(&2u16.to_be_bytes());
        b.extend_from_slice(&[0x81, 0x55]);
        let e = decode(&b, &DecodeOptions::default()).unwrap_err();
        assert!(matches!(e, Error::Malformed(_, ref m) if m.contains("overruns")), "{e:?}");
    }

    #[test]
    fn rle_gray16_and_extra_channels_decode() {
        // 2 × 2 gray 16-bit with an extra (unused) channel whose data is absent: only the used
        // plane is decoded. Row: repeat run of 4 bytes 0x80 -> samples 0x8080.
        let mut b = header(2, 2, 2, 16, 1, 1);
        // the channel is named (resource 1006), as a saved selection is: unnamed it would be transparency
        let names = *b"8BIM\x03\xee\0\0\0\0\0\x02\x01a";
        b.splice(30..34, (names.len() as u32).to_be_bytes().into_iter().chain(names));
        for _ in 0..4 {
            b.extend_from_slice(&2u16.to_be_bytes());
        }
        b.extend_from_slice(&[0xFD, 0x80, 0xFD, 0x80]);
        let d = decode(&b, &DecodeOptions::default()).unwrap();
        assert_eq!((d.width, d.height), (2, 2));
        let p = d.image.get(1, 1);
        let q = d.image.get(0, 0);
        assert!(p[0] > 0.0 && (p[0] - q[0]).abs() < 1e-6, "{p:?}");
    }
    #[test]
    fn packbits_round_trips() {
        let rows: [&[u8]; 6] = [&[], &[7], &[1, 1], &[1, 2, 3, 3, 3, 4, 5, 5], &[9; 300], &(0..=255u8).cycle().take(700).collect::<Vec<_>>()];
        for row in rows {
            let mut enc = Vec::new();
            super::packbits(row, &mut enc);
            let mut out = vec![0u8; row.len()];
            unpackbits(&enc, &mut out).unwrap();
            assert_eq!(out, row);
        }
    }

    #[test]
    fn flat_psd_round_trips_8_and_16_bit() {
        let icc = crate::icc::write_named(crate::NamedSpace::AdobeRgb);
        let meta = EncodeMeta { icc: Some(&icc), xmp: Some("<x:xmpmeta/>"), ppi: Some(300), ..Default::default() };
        // 8-bit RGBA (alpha dropped), 5 × 3 with a flat run and a gradient
        let px: Vec<u8> = (0..15u8).flat_map(|i| [i * 10, if i < 8 { 200 } else { i }, 255 - i, 255]).collect();
        let b = encode(&EncodeImage::new(5, 3, 4, Samples::U8(&px)), &meta).unwrap();
        assert_eq!(super::header(&b).unwrap(), (5, 3, 1));
        let d = decode(&b, &DecodeOptions::default()).unwrap();
        assert_eq!((d.width, d.height), (5, 3));
        assert_eq!(d.icc.as_deref(), Some(&icc[..]), "the ICC profile is kept");
        assert_eq!(d.xmp.as_deref(), Some("<x:xmpmeta/>"));
        // 16-bit RGB, raw planes: the samples come back exactly
        let px16: Vec<u16> = (0..4 * 2 * 3).map(|i| (i as u16) * 2731).collect();
        let b = encode(&EncodeImage::new(4, 2, 3, Samples::U16(&px16)), &meta).unwrap();
        assert_eq!(&b[22..24], &16u16.to_be_bytes());
        let mut r = Rd { b: &b, p: 26 };
        let cm = r.u32().unwrap() as usize;
        r.take(cm).unwrap();
        let res = r.u32().unwrap() as usize;
        r.take(res).unwrap();
        assert_eq!(r.u32().unwrap(), 0, "no layers");
        assert_eq!(r.u16().unwrap(), 0, "16-bit planes are raw");
        let red: Vec<u16> = (0..8).map(|_| r.u16().unwrap()).collect();
        assert_eq!(red, px16.iter().step_by(3).copied().collect::<Vec<_>>());
        assert!(decode(&b, &DecodeOptions::default()).is_ok());
        // gray 16-bit
        let g = encode(&EncodeImage::new(2, 2, 1, Samples::U16(&[0, 1000, 40000, 65535])), &EncodeMeta::default()).unwrap();
        assert_eq!((&g[12..14], &g[24..26]), (&1u16.to_be_bytes()[..], &1u16.to_be_bytes()[..]), "one channel, grayscale mode");
        assert!(decode(&g, &DecodeOptions::default()).is_ok());
    }

    #[test]
    fn flat_psd_refuses_what_it_cannot_hold() {
        let e = encode(&EncodeImage::new(1, 1, 3, Samples::F32(&[0.5; 3])), &EncodeMeta::default()).unwrap_err();
        assert!(e.to_string().contains("float"), "{e}");
        let e = encode(&EncodeImage::new(MAX_SIDE + 1, 1, 1, Samples::U8(&vec![0; MAX_SIDE as usize + 1])), &EncodeMeta::default()).unwrap_err();
        assert!(e.to_string().contains("TIFF"), "{e}");
    }
}
