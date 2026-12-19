//! OpenEXR import: the files our export writes and other apps' flat RGB(A) EXRs — scene-linear
//! half or float samples kept linear ([`crate::Decoded::image`] is linear light in the file's
//! chromaticities, matched to a known space where it is one, the OpenEXR specification's default
//! otherwise). Deep data is not used, and of a mipmap the largest level: the first valid layer's
//! largest resolution level is all our export writes. Of the channels only R, G, B and A are read (a luminance, chroma,
//! depth or AOV channel is not, and a file without colour channels is refused), of the layers only the first valid one, and
//! of the attributes the chromaticities only: the data and display windows, the pixel aspect ratio, comments and custom
//! attributes are dropped, and a file carries no EXIF, XMP or ICC profile here (orientation 1). Read with the pure-Rust `exr` crate
//! (BSD-3-Clause, no unsafe code), as the encoder is.

use std::io::Cursor;

use exr::meta::MetaData;
use exr::meta::attribute::{Chromaticities, SampleType};
use exr::prelude::traits::*;
use lcc_raster::{Plane, Rgb32f};

use crate::convert::{check_budget, try_filled};
use crate::{DecodeOptions, Decoded, Error, Format, NamedSpace, Result, SourceSpace, SpaceOrigin, Trc};

const F: Format = Format::Exr;

/// The malformed-input error for this format.
fn malformed(e: impl std::fmt::Display) -> Error {
    Error::Malformed(F, e.to_string())
}

/// The first layer the decode reads, by the reader's own rule: of the headers, the first one the `exr` reader builds for (a
/// layer with deep data, or without exact `R`, `G` and `B` channels, is skipped, as `first_valid_layer` skips it). Asked of
/// the reader itself, so the layer the geometry, alpha, chromaticities and sample depth come from is always the layer the
/// pixels come from: a file whose first header is a depth or AOV part is read, and sized, from its beauty part.
fn first_valid_header(meta: &MetaData) -> Option<&exr::meta::header::Header> {
    let reader = exr::prelude::read().no_deep_data().largest_resolution_level().rgba_channels(|_, _| (), |_: &mut (), _, _: (f32, f32, f32, f32)| {});
    meta.headers.iter().find(|h| reader.create_channels_reader(h).is_ok())
}

/// (width, height, sample bits) of the first valid layer ([`first_valid_header`]), from the header alone.
pub(crate) fn header(bytes: &[u8]) -> Result<(u32, u32, u16)> {
    let meta = MetaData::read_from_buffered(&mut Cursor::new(bytes), true).map_err(malformed)?;
    let h = first_valid_header(&meta).ok_or_else(|| malformed("the file has no layer with R, G and B channels"))?;
    let (w, ht) = dims(h.layer_size.0, h.layer_size.1)?;
    Ok((w, ht, sample_bits(h)))
}

/// Bytes a pixel the decode holds at its peak, counted against [`DecodeOptions::max_bytes`]: the colour (`Rgb32f`, 12) and
/// the alpha plane (`f32`, 4) the reader fills directly. Nothing else is held beside them: no whole-image reader buffer
/// is made and then copied from (the first version did, a peak of about 32 B/px, twice what it counted), and a file without
/// alpha is still charged the 4 B/px (conservative, and the charge does not depend on a header attribute).
const EXR_PEAK_BYTES_PER_PIXEL: u64 = 16;

/// Decode a flat RGB(A) EXR: the first valid layer's largest resolution level, its samples
/// linear. The `exr` crate reads the header again before the pixels, so a hostile size is
/// refused before the storage is made, and the storage is allocated fallibly: when the machine
/// cannot give it, that is [`Error::TooLarge`], not an abort.
pub(crate) fn decode(bytes: &[u8], opts: &DecodeOptions) -> Result<Decoded> {
    decode_capped(bytes, opts, usize::MAX)
}

/// [`decode`], where the storage may hold at most `alloc_cap_px` pixels: past that the allocation is treated as failed
/// (production passes `usize::MAX`; a test passes a small cap to stand in for a machine that cannot give the memory).
fn decode_capped(bytes: &[u8], opts: &DecodeOptions, alloc_cap_px: usize) -> Result<Decoded> {
    let meta = MetaData::read_from_buffered(&mut Cursor::new(bytes), true).map_err(malformed)?;
    let hdr = first_valid_header(&meta).ok_or_else(|| malformed("the file has no layer with R, G and B channels"))?;
    let (w, h) = dims(hdr.layer_size.0, hdr.layer_size.1)?;
    check_budget(F, u64::from(w), u64::from(h), EXR_PEAK_BYTES_PER_PIXEL, opts)?;
    let bits = sample_bits(hdr);
    // the reader's own alpha: a channel named exactly `A` (a lower-case `a` is a channel it does not read)
    let has_alpha = hdr.channels.list.iter().any(|c| c.name.to_string() == "A");
    let space = space_of(hdr.shared_attributes.chromaticities);

    let total = (w as usize).saturating_mul(h as usize);
    let stride = w as usize;
    // the reader's creation closure cannot return an error: a failed allocation hands it empty storage (which its
    // writes skip) and sets this, and the error is raised once the read returns
    let alloc_failed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let failed = std::sync::Arc::clone(&alloc_failed);
    let image = exr::prelude::read()
        .no_deep_data()
        .largest_resolution_level()
        .rgba_channels(
            move |_, _| {
                let made = (total <= alloc_cap_px)
                    .then(|| {
                        let rgb = try_filled(total, [0.0f32; 3], (w as usize, h as usize)).ok()?;
                        let alpha = try_filled(if has_alpha { total } else { 0 }, 0.0f32, (w as usize, h as usize)).ok()?;
                        Some((rgb, alpha))
                    })
                    .flatten();
                made.unwrap_or_else(|| {
                    failed.store(true, std::sync::atomic::Ordering::Relaxed);
                    (Vec::new(), Vec::new())
                })
            },
            move |px: &mut (Vec<[f32; 3]>, Vec<f32>), at: exr::math::Vec2<usize>, c: (f32, f32, f32, f32)| {
                let i = at.1.saturating_mul(stride).saturating_add(at.0);
                if let Some(slot) = px.0.get_mut(i) {
                    *slot = [c.0, c.1, c.2];
                }
                // the reader hands straight (unassociated) alpha in the fourth sample
                if let Some(slot) = px.1.get_mut(i) {
                    *slot = c.3;
                }
            },
        )
        .first_valid_layer()
        .all_attributes()
        .from_buffered(Cursor::new(bytes))
        .map_err(malformed)?;
    if alloc_failed.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(Error::TooLarge(u64::from(w), u64::from(h)));
    }
    let (rgb, alpha) = image.layer_data.channel_data.pixels;
    if rgb.len() < total || (has_alpha && alpha.len() < total) {
        return Err(malformed("the image data is short"));
    }
    let alpha = has_alpha.then_some(Plane { width: w as usize, height: h as usize, data: alpha });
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

/// The sample format of the layer's colour and alpha channels (half or float; a u32 channel is read as float either way):
/// the channels the decode reads, not a depth or AOV channel beside them.
fn sample_bits(layer: &exr::meta::header::Header) -> u16 {
    let half = layer.channels.list.iter().any(|c| matches!(c.name.to_string().as_str(), "R" | "G" | "B" | "A") && c.sample_type == SampleType::F16);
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

    /// The decode holds the colour (12 B/px) and the alpha plane (4 B/px) and nothing else: a 3 x 3 file is read at exactly
    /// 9 x 16 = 144 bytes and refused one byte under, one over is read, and a file with alpha is charged the same.
    #[test]
    fn the_budget_is_the_peak_the_decode_holds() {
        let px: Vec<[f32; 3]> = vec![[0.1, 0.2, 0.3]; 9];
        let px4: Vec<[f32; 4]> = vec![[0.1, 0.2, 0.3, 0.5]; 9];
        let options = crate::ExrOptions { half: false, primaries: lcc_color::REC2020 };
        let rgb = crate::encode_exr(3, 3, 3, bytemuck::cast_slice(&px), &options).unwrap();
        let rgba = crate::encode_exr(3, 3, 4, bytemuck::cast_slice(&px4), &options).unwrap();
        for bytes in [&rgb, &rgba] {
            let at = |max_bytes| decode(bytes, &DecodeOptions { max_bytes, ..Default::default() });
            assert!(at(144).is_ok(), "at the budget");
            assert!(at(145).is_ok(), "above it");
            assert!(matches!(at(143), Err(Error::TooLarge(3, 3))), "one byte under");
        }
    }

    /// Storage the machine cannot give is an error, not an abort: the same file reads with room for its 9 pixels, and with
    /// room for 8 it is `TooLarge` (not a "short image" or a panic), with or without alpha.
    #[test]
    fn storage_that_cannot_be_allocated_is_an_error() {
        let px: Vec<[f32; 3]> = vec![[0.1, 0.2, 0.3]; 9];
        let px4: Vec<[f32; 4]> = vec![[0.1, 0.2, 0.3, 0.5]; 9];
        let options = crate::ExrOptions { half: false, primaries: lcc_color::REC2020 };
        let rgb = crate::encode_exr(3, 3, 3, bytemuck::cast_slice(&px), &options).unwrap();
        let rgba = crate::encode_exr(3, 3, 4, bytemuck::cast_slice(&px4), &options).unwrap();
        for bytes in [&rgb, &rgba] {
            let d = decode_capped(bytes, &DecodeOptions::default(), 9).unwrap();
            assert!((d.image.data[8][2] - 0.3).abs() < 1e-6, "the last pixel is in place");
            assert!(matches!(decode_capped(bytes, &DecodeOptions::default(), 8), Err(Error::TooLarge(3, 3))));
        }
        // and the allocator itself reports instead of aborting
        assert!(matches!(try_filled(usize::MAX / 2, [0.0f32; 3], (3, 3)), Err(Error::TooLarge(3, 3))));
    }

    /// The alpha plane is the file's A channel pixel for pixel, and a file without one has none (the reader fills a
    /// default alpha that is never kept).
    #[test]
    fn alpha_is_kept_pixel_for_pixel_and_absent_without_a_channel() {
        let px4: Vec<[f32; 4]> = (0..6).map(|i| [0.5, 0.5, 0.5, i as f32 / 8.0]).collect();
        let options = crate::ExrOptions { half: false, primaries: lcc_color::REC2020 };
        let bytes = crate::encode_exr(3, 2, 4, bytemuck::cast_slice(&px4), &options).unwrap();
        let d = decode(&bytes, &DecodeOptions::default()).unwrap();
        let a = d.alpha.unwrap();
        assert_eq!((a.width, a.height), (3, 2));
        for i in 0..6 {
            assert!((a.data[i] - i as f32 / 8.0).abs() < 1e-6, "pixel {i}");
        }
        let px3: Vec<[f32; 3]> = vec![[0.1, 0.2, 0.3]; 6];
        let bytes = crate::encode_exr(3, 2, 3, bytemuck::cast_slice(&px3), &options).unwrap();
        assert!(decode(&bytes, &DecodeOptions::default()).unwrap().alpha.is_none());
    }

    /// A multipart file whose first part is a depth (Z) part of another size and whose second is the half-float RGBA beauty
    /// part: the decode reads the beauty part and takes its size, its alpha and its sample depth from it, where the first
    /// header's were used (a 3 x 2 buffer for a 4 x 3 layer, no alpha, 32 bits). The header probe says the same.
    #[test]
    fn a_file_whose_first_part_is_not_colour_is_sized_from_the_part_it_reads() {
        use exr::prelude::*;
        let attrs = ImageAttributes::new(IntegerBounds::from_dimensions((4, 3)));
        let depth = Layer::new(
            (3, 2),
            LayerAttributes::named("depth"),
            Encoding::UNCOMPRESSED,
            AnyChannels::sort(SmallVec::from_vec(vec![AnyChannel::new("Z", FlatSamples::F32(vec![0.5; 6]))])),
        );
        let beauty = Layer::new(
            (4, 3),
            LayerAttributes::named("beauty"),
            Encoding::UNCOMPRESSED,
            SpecificChannels::rgba(|p: Vec2<usize>| {
                let v = (p.y() * 4 + p.x()) as f32 / 16.0;
                (f16::from_f32(v), f16::from_f32(0.25), f16::from_f32(0.5), f16::from_f32(0.75))
            }),
        );
        let mut image = Image::empty(attrs).with_layer(depth).with_layer(beauty);
        image.attributes.chromaticities = None;
        let mut out = Cursor::new(Vec::new());
        image.write().non_parallel().to_buffered(&mut out).unwrap();
        let bytes = out.into_inner();
        assert_eq!(header(&bytes).unwrap(), (4, 3, 16), "the probe reads the beauty part's header");
        let d = decode(&bytes, &DecodeOptions::default()).unwrap();
        assert_eq!((d.width, d.height, d.bit_depth, d.has_alpha), (4, 3, 16, true));
        let a = d.alpha.as_ref().expect("the beauty part's alpha");
        assert_eq!((a.width, a.height), (4, 3));
        assert!(a.data.iter().all(|v| (v - 0.75).abs() < 1e-3), "{:?}", a.data);
        assert!((d.image.data[5][0] - 5.0 / 16.0).abs() < 1e-3 && (d.image.data[5][1] - 0.25).abs() < 1e-3, "{:?}", d.image.data[5]);
        // a file with no colour part at all is refused, not read from its depth part
        let only_depth = Image::empty(ImageAttributes::new(IntegerBounds::from_dimensions((3, 2)))).with_layer(Layer::new(
            (3, 2),
            LayerAttributes::named("depth"),
            Encoding::UNCOMPRESSED,
            AnyChannels::sort(SmallVec::from_vec(vec![AnyChannel::new("Z", FlatSamples::F32(vec![0.5; 6]))])),
        ));
        let mut out = Cursor::new(Vec::new());
        only_depth.write().non_parallel().to_buffered(&mut out).unwrap();
        assert!(matches!(decode(&out.get_ref().clone(), &DecodeOptions::default()), Err(crate::Error::Malformed(..))));
        assert!(header(out.get_ref()).is_err());
    }
}
