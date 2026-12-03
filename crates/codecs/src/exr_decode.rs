//! OpenEXR import: the files our export writes and other apps' flat RGB(A) EXRs — scene-linear
//! half or float samples kept linear ([`crate::Decoded::image`] is linear light in the file's
//! chromaticities, matched to a known space where it is one, the OpenEXR specification's default
//! otherwise). Deep data is not used, and of a mipmap the largest level: the first valid layer's
//! largest resolution level is all our export writes. Read with the pure-Rust `exr` crate
//! (BSD-3-Clause, no unsafe code), as the encoder is.

use std::io::Cursor;

use exr::meta::MetaData;
use exr::meta::attribute::{Chromaticities, SampleType};
use exr::prelude::traits::*;
use lcc_raster::{Plane, Rgb32f};

use crate::convert::{check_budget, check_size};
use crate::{DecodeOptions, Decoded, Error, Format, NamedSpace, Result, SourceSpace, SpaceOrigin, Trc};

const F: Format = Format::Exr;

/// The malformed-input error for this format.
fn malformed(e: impl std::fmt::Display) -> Error {
    Error::Malformed(F, e.to_string())
}

/// (width, height, sample bits) of the first layer, from the header alone.
pub(crate) fn header(bytes: &[u8]) -> Result<(u32, u32, u16)> {
    let meta = MetaData::read_from_buffered(&mut Cursor::new(bytes), true).map_err(malformed)?;
    let h = meta.headers.first().ok_or_else(|| malformed("the file has no layer"))?;
    let (w, h) = dims(h.layer_size.0, h.layer_size.1)?;
    Ok((w, h, sample_bits(&meta)))
}

/// Bytes a pixel the EXR reader's buffer holds (R, G, B and A as `f32`), counted against [`DecodeOptions::max_bytes`].
const EXR_READ_BYTES_PER_PIXEL: u64 = 16;

/// Decode a flat RGB(A) EXR: the first valid layer's largest resolution level, its samples
/// linear. The `exr` crate reads the header again before the pixels, so a hostile size is
/// refused before the storage is made.
pub(crate) fn decode(bytes: &[u8], opts: &DecodeOptions) -> Result<Decoded> {
    let meta = MetaData::read_from_buffered(&mut Cursor::new(bytes), true).map_err(malformed)?;
    let hdr = meta.headers.first().ok_or_else(|| malformed("the file has no layer"))?;
    let (w, h) = dims(hdr.layer_size.0, hdr.layer_size.1)?;
    // (the reader's own buffer: four f32 samples a pixel, allocated whole from the header's size, before the copies below)
    check_budget(F, u64::from(w), u64::from(h), EXR_READ_BYTES_PER_PIXEL, opts)?;
    let bits = sample_bits(&meta);
    let has_alpha = hdr.channels.list.iter().any(|c| c.name.to_string().eq_ignore_ascii_case("a"));
    let space = space_of(hdr.shared_attributes.chromaticities);

    let total = (w as usize).saturating_mul(h as usize);
    let stride = w as usize;
    let image = exr::prelude::read()
        .no_deep_data()
        .largest_resolution_level()
        .rgba_channels(
            move |_, _| vec![0.0f32; total.saturating_mul(4)],
            move |px: &mut Vec<f32>, at: exr::math::Vec2<usize>, c: (f32, f32, f32, f32)| {
                if let Some(slot) = px.get_mut((at.1 * stride + at.0) * 4..(at.1 * stride + at.0) * 4 + 4) {
                    slot.copy_from_slice(&[c.0, c.1, c.2, c.3]);
                }
            },
        )
        .first_valid_layer()
        .all_attributes()
        .from_buffered(Cursor::new(bytes))
        .map_err(malformed)?;
    let px = image.layer_data.channel_data.pixels;
    if px.len() < total.saturating_mul(4) {
        return Err(malformed("the image data is short"));
    }

    // the reader hands straight (unassociated) alpha in the fourth sample
    let alpha = has_alpha.then(|| Plane { width: w as usize, height: h as usize, data: px.as_chunks::<4>().0.iter().map(|c| c[3]).collect() });
    let rgb = px.as_chunks::<4>().0.iter().map(|c| [c[0], c[1], c[2]]).collect();
    Ok(Decoded {
        format: F,
        image: Rgb32f { width: w as usize, height: h as usize, data: rgb },
        alpha,
        infrared: None,
        space,
        bit_depth: bits as u8,
        float: true,
        has_alpha,
        grayscale: false,
        cmyk: false,
        orientation: 1,
        exif: None,
        xmp: None,
        icc: None,
        width: w,
        height: h,
        source_width: w,
        source_height: h,
    })
}

/// The data window's size, sane.
fn dims(w: usize, h: usize) -> Result<(u32, u32)> {
    u32::try_from(w).ok().zip(u32::try_from(h).ok()).ok_or_else(|| malformed("the image is too large"))
}

/// The file's sample format (half or float; a u32 channel is read as float either way).
fn sample_bits(meta: &MetaData) -> u16 {
    let half = meta.headers.iter().any(|h| h.channels.list.iter().any(|c| c.sample_type == SampleType::F16));
    if half { 16 } else { 32 }
}

/// The space the file's chromaticities name: a known one where they match one, else the matrix
/// they describe. Without the attribute, the specification's default (linear Rec. 709).
fn space_of(ch: Option<Chromaticities>) -> SourceSpace {
    let Some(ch) = ch else {
        return linear(NamedSpace::Srgb, SpaceOrigin::Untagged);
    };
    let to_xy = |v: exr::math::Vec2<f32>| lcc_color::Xy::new(f64::from(v.0), f64::from(v.1));
    let space = lcc_color::RgbSpace { name: "EXR", r: to_xy(ch.red), g: to_xy(ch.green), b: to_xy(ch.blue), white: to_xy(ch.white) };
    let m50 = crate::space::rgb_to_xyz_d50(&space);
    match NamedSpace::recognize(&m50) {
        Some(n) => linear(n, SpaceOrigin::Container),
        None => SourceSpace { named: None, to_xyz_d50: m50, trc: Some([Trc::Linear, Trc::Linear, Trc::Linear]), origin: SpaceOrigin::Container },
    }
}

/// A space with no encoding curve (EXR samples are linear light).
fn linear(n: NamedSpace, origin: SpaceOrigin) -> SourceSpace {
    let mut s = SourceSpace::named(n, origin);
    s.trc = Some([Trc::Linear, Trc::Linear, Trc::Linear]);
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Our own export reads back: the same pixels, linear, and the space is named again.
    #[test]
    fn our_export_round_trips() {
        let mut px: Vec<[f32; 3]> = Vec::new();
        for y in 0..3u32 {
            for x in 0..4u32 {
                px.push([x as f32 / 4.0, y as f32 / 3.0, 0.25]);
            }
        }
        let options = crate::ExrOptions { half: false, primaries: lcc_color::REC2020 };
        let bytes = crate::encode_exr(4, 3, 3, bytemuck::cast_slice(&px), &options).unwrap();
        let d = decode(&bytes, &DecodeOptions::fit(64, 64)).unwrap();
        assert_eq!((d.width, d.height, d.bit_depth, d.float), (4, 3, 32, true));
        assert!(d.space.named.is_some_and(|n| n == NamedSpace::Rec2020), "{:?}", d.space.named);
        let a = &d.image.data[4];
        assert!((a[0] - 0.0).abs() < 1e-5 && (a[1] - 1.0 / 3.0).abs() < 1e-5 && (a[2] - 0.25).abs() < 1e-5, "{a:?}");
        assert!(!d.has_alpha, "no A channel was written");
    }

    /// Half floats decode as 16 bits; an alpha channel comes back as a plane.
    #[test]
    fn half_and_alpha() {
        let px: Vec<[f32; 4]> = (0..12).map(|i| [i as f32 / 12.0, 0.5, 0.5, 0.75]).collect();
        let options = crate::ExrOptions { half: true, primaries: lcc_color::REC2020 };
        let bytes = crate::encode_exr(4, 3, 4, bytemuck::cast_slice(&px), &options).unwrap();
        let d = decode(&bytes, &DecodeOptions::fit(64, 64)).unwrap();
        assert_eq!((d.bit_depth, d.has_alpha), (16, true));
        let alpha = d.alpha.as_ref().unwrap();
        assert!((alpha.data[5] - 0.75).abs() < 1e-3, "half precision");
    }

    /// Hostile input: truncated and garbage files are errors, never a panic.
    #[test]
    fn hostile_bytes_are_errors() {
        let px: Vec<[f32; 3]> = vec![[0.1, 0.2, 0.3]; 9];
        let options = crate::ExrOptions { half: false, primaries: lcc_color::REC2020 };
        let good = crate::encode_exr(3, 3, 3, bytemuck::cast_slice(&px), &options).unwrap();
        for cut in [0, 4, 40, good.len() / 2, good.len() - 1] {
            assert!(decode(&good[..cut.min(good.len())], &DecodeOptions::fit(64, 64)).is_err(), "cut at {cut}");
            let _ = header(&good[..cut.min(good.len())]);
        }
        for garbage in [vec![0u8; 64], vec![0x76, 0x2f, 0x31, 0x01], {
            let mut v = vec![0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0];
            v.extend(std::iter::repeat_n(0xffu8, 512));
            v
        }] {
            let _ = decode(&garbage, &DecodeOptions::fit(64, 64));
            let _ = header(&garbage);
        }
        // a file larger than the decode budget allows is refused before the storage is made
        let over = DecodeOptions { max_pixels: 4, ..Default::default() };
        assert!(decode(&good, &over).is_err(), "over budget");
        let _ = header(&good);
    }

    /// The reader's buffer (four f32 a pixel, made whole from the header's size) is counted against `max_bytes` as a TIFF's
    /// is: a 3 x 3 file is read at exactly 9 x 16 bytes, refused one byte under.
    #[test]
    fn the_readers_buffer_is_held_to_max_bytes() {
        let px: Vec<[f32; 3]> = vec![[0.1, 0.2, 0.3]; 9];
        let options = crate::ExrOptions { half: false, primaries: lcc_color::REC2020 };
        let bytes = crate::encode_exr(3, 3, 3, bytemuck::cast_slice(&px), &options).unwrap();
        let exactly = 9 * EXR_READ_BYTES_PER_PIXEL;
        assert_eq!(EXR_READ_BYTES_PER_PIXEL, 16, "four f32 samples");
        assert!(decode(&bytes, &DecodeOptions { max_bytes: exactly, ..Default::default() }).is_ok(), "at the budget");
        assert!(decode(&bytes, &DecodeOptions { max_bytes: exactly + 1, ..Default::default() }).is_ok(), "above it");
        assert!(
            matches!(decode(&bytes, &DecodeOptions { max_bytes: exactly - 1, ..Default::default() }), Err(Error::TooLarge(3, 3))),
            "one byte under"
        );
    }
}
