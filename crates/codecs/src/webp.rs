//! WebP decode via `image-webp` (lossy/lossless, alpha, ICCP/EXIF/XMP, first animation frame).

use crate::convert::{Buf, Meta, Model, Raw, check_size, finish, try_filled};
use crate::{DecodeOptions, Decoded, Error, Format, Result};

const F: Format = Format::WebP;

fn err(e: impl std::fmt::Display) -> Error {
    Error::Malformed(F, e.to_string())
}

pub(crate) fn decode(bytes: &[u8], opts: &DecodeOptions) -> Result<Decoded> {
    let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).map_err(err)?;
    // RIFF chunk lengths are untrusted; cap metadata allocation to input size.
    d.set_memory_limit(bytes.len());
    let (w, h) = d.dimensions();
    check_size(F, w as u64, h as u64, opts)?;
    let alpha = d.has_alpha();
    let size = d.output_buffer_size().ok_or_else(|| err("buffer size overflow"))?;
    if size as u64 > opts.max_bytes {
        return Err(Error::TooLarge(w.into(), h.into()));
    }
    let mut buf = try_filled(size, 0u8, (w as usize, h as usize))?;
    d.read_image(&mut buf).map_err(err)?;
    // a profile that is declared but can't be read is unusable, not absent
    let (icc, icc_invalid) = match d.icc_profile() {
        Ok(icc) => (icc, false),
        Err(_) => (None, true),
    };
    let exif = d.exif_metadata().ok().flatten().map(|e| if e.starts_with(b"Exif\0\0") { e[6..].to_vec() } else { e });
    let xmp = d.xmp_metadata().ok().flatten().map(|x| String::from_utf8_lossy(&x).trim_end_matches('\0').to_string());
    let raw = Raw { width: w as usize, height: h as usize, model: Model::Rgb, alpha, premultiplied: false, buf: Buf::U8(buf), bit_depth: 8 };
    finish(F, raw, Meta { icc, icc_invalid, exif, xmp, ..Default::default() }, (w, h), opts)
}

/// Returns `(width, height, orientation)` from RIFF chunks and bitstream header without decoding pixels.
pub(crate) fn header(bytes: &[u8]) -> Result<(u32, u32, u16)> {
    let mut p = 12usize;
    loop {
        let Some(h) = bytes.get(p..p.saturating_add(8)) else { return Err(err("no image data")) };
        let size = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
        let end = p.saturating_add(8).saturating_add(size);
        if matches!(&h[0..4], b"VP8 " | b"VP8L" | b"ANMF") {
            if end > bytes.len() {
                return Err(err("truncated image data"));
            }
            break;
        }
        p = end.saturating_add(size & 1);
    }
    let mut d = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes)).map_err(err)?;
    d.set_memory_limit(bytes.len());
    let (w, h) = d.dimensions();
    check_size(F, w as u64, h as u64, &DecodeOptions::default())?;
    let exif = d.exif_metadata().ok().flatten();
    let exif = exif.as_deref().map(|e| e.strip_prefix(b"Exif\0\0").unwrap_or(e));
    Ok((w, h, exif.map(crate::exif::summarize).unwrap_or_default().orientation.unwrap_or(1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SpaceOrigin;

    /// A 4 x 4 WebP whose `ICCP` chunk follows the image data and claims `extra` bytes more than the file holds.
    fn cut_profile(extra: u32) -> Vec<u8> {
        let mut good = Vec::new();
        let mut enc = image_webp::WebPEncoder::new(&mut good);
        enc.set_icc_profile(vec![7; 64]);
        enc.encode(&[128; 48], 4, 4, image_webp::ColorType::Rgb8).unwrap();
        let (mut head, mut icc, mut at) = (good[..12].to_vec(), Vec::new(), 12);
        while at + 8 <= good.len() {
            let size = u32::from_le_bytes(good[at + 4..at + 8].try_into().unwrap()) as usize;
            let chunk = &good[at..at + 8 + size + (size & 1)];
            if &chunk[..4] == b"ICCP" {
                icc = chunk.to_vec();
            } else {
                head.extend_from_slice(chunk);
            }
            at += chunk.len();
        }
        icc[4..8].copy_from_slice(&(64 + extra).to_le_bytes());
        head.extend(icc);
        let riff = u32::try_from(head.len() - 8).unwrap() + extra;
        head[4..8].copy_from_slice(&riff.to_le_bytes());
        head
    }

    /// A profile the file declares but that can't be read is reported like any other unusable profile.
    #[test]
    fn an_unreadable_profile_chunk_is_not_an_untagged_file() {
        for extra in [2, 1 << 20] {
            let d = crate::decode(&cut_profile(extra), DecodeOptions::default()).unwrap();
            assert_eq!(d.space.origin, SpaceOrigin::IccUnsupported, "{extra}");
        }
    }

    #[test]
    fn the_output_buffer_is_held_to_the_byte_budget() {
        let mut file = Vec::new();
        image_webp::WebPEncoder::new(&mut file).encode(&[128; 48], 4, 4, image_webp::ColorType::Rgb8).unwrap();
        assert!(matches!(crate::decode(&file, DecodeOptions { max_bytes: 40, ..DecodeOptions::default() }), Err(Error::TooLarge(4, 4))));
    }
}
