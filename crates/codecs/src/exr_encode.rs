//! OpenEXR export (scene-linear RGB(A), f16/f32, lossless ZIP, `chromaticities` header) via `exr`, with the photo's
//! metadata as OpenEXR's standard header attributes ([`ExrMetadata`], #1806).

use crate::{Error, Result, checked_samples};
use exr::meta::attribute::Chromaticities;
use exr::prelude::{Encoding, Image, ImageAttributes, Layer, LayerAttributes, SpecificChannels, Text, Vec2, WritableImage, f16};
use lcc_color::{RgbSpace, Xy};

/// ACES AP1 primaries + ACES white point (SMPTE ST 2065-1 / Academy S-2014-004): ACEScg.
pub const ACESCG: RgbSpace =
    RgbSpace { name: "ACEScg", r: Xy::new(0.713, 0.293), g: Xy::new(0.165, 0.830), b: Xy::new(0.128, 0.044), white: Xy::new(0.32168, 0.33767) };

#[derive(Clone, Copy, Debug)]
pub struct ExrOptions {
    pub half: bool,
    /// Primaries and white point written to `chromaticities`.
    pub primaries: RgbSpace,
}

/// Maps NaN → 0 and clamps half-float inputs to ±65504 to avoid inf.
fn sanitize(v: f32, half: bool) -> f32 {
    if v.is_nan() {
        0.0
    } else if half {
        v.clamp(-65504.0, 65504.0)
    } else {
        v.clamp(f32::MIN, f32::MAX)
    }
}

/// Encodes interleaved linear RGB(A) (premultiplied alpha) as OpenEXR, with no metadata.
pub fn encode_exr(width: u32, height: u32, channels: usize, data: &[f32], opts: &ExrOptions) -> Result<Vec<u8>> {
    encode_exr_with_metadata(width, height, channels, data, opts, None)
}

/// A photo's metadata as OpenEXR's standard header attributes (#1806); what goes here is picked by the caller
/// (`lcc_meta::exr_carries`), every field is written as given.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExrMetadata {
    /// `owner`.
    pub owner: Option<String>,
    /// `comments`.
    pub comments: Option<String>,
    /// `capDate`: local time, `YYYY:MM:DD hh:mm:ss`.
    pub capture_date: Option<String>,
    /// `utcOffset`: seconds, UTC = local time + offset.
    pub utc_offset: Option<f32>,
    pub latitude: Option<f32>,
    pub longitude: Option<f32>,
    pub altitude: Option<f32>,
    /// `expTime`, seconds.
    pub exposure: Option<f32>,
    /// `aperture`, f-number.
    pub aperture: Option<f32>,
    /// `isoSpeed`.
    pub iso_speed: Option<f32>,
}

fn header_metadata(attrs: &mut LayerAttributes, m: &ExrMetadata) {
    // OpenEXR string attributes are UTF-8 (the `exr` crate's own constructor takes Latin-1 only)
    let text = |s: &Option<String>| s.as_deref().map(|s| Text::from_slice_unchecked(s.as_bytes()));
    let finite = |v: Option<f32>| v.filter(|v| v.is_finite());
    attrs.owner = text(&m.owner);
    attrs.comments = text(&m.comments);
    attrs.capture_date = text(&m.capture_date);
    attrs.utc_offset = finite(m.utc_offset);
    attrs.latitude = finite(m.latitude);
    attrs.longitude = finite(m.longitude);
    attrs.altitude = finite(m.altitude);
    attrs.exposure = finite(m.exposure);
    attrs.aperture = finite(m.aperture);
    attrs.iso_speed = finite(m.iso_speed);
}

/// [`encode_exr`] with the photo's metadata in the header ([`header_metadata`]); `None` writes none.
pub fn encode_exr_with_metadata(
    width: u32,
    height: u32,
    channels: usize,
    data: &[f32],
    opts: &ExrOptions,
    meta: Option<&ExrMetadata>,
) -> Result<Vec<u8>> {
    encode_exr_named(width, height, channels, data, opts, meta, false)
}

/// [`encode_exr_with_metadata`] without the `software` attribute (the app's name), which that writes also without
/// metadata.
pub fn encode_exr_anonymous(
    width: u32,
    height: u32,
    channels: usize,
    data: &[f32],
    opts: &ExrOptions,
    meta: Option<&ExrMetadata>,
) -> Result<Vec<u8>> {
    encode_exr_named(width, height, channels, data, opts, meta, true)
}

fn encode_exr_named(
    width: u32,
    height: u32,
    channels: usize,
    data: &[f32],
    opts: &ExrOptions,
    meta: Option<&ExrMetadata>,
    anonymous: bool,
) -> Result<Vec<u8>> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Err(Error::Encode(format!("EXR: empty image ({width}×{height})")));
    }
    if !matches!(channels, 3 | 4) {
        return Err(Error::Encode(format!("EXR: {channels} channels (needs 3 or 4)")));
    }
    // EXR data windows are i32 bounds
    if width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(Error::TooLarge(u64::from(width), u64::from(height)));
    }
    if checked_samples(w, h, channels)? != data.len() {
        return Err(Error::Encode(format!("EXR: {} samples for a {width}×{height}×{channels} image", data.len())));
    }
    let px = move |p: Vec2<usize>| -> [f32; 4] {
        let i = p.y().saturating_mul(w).saturating_add(p.x()).saturating_mul(channels);
        let s = |c: usize| data.get(i.saturating_add(c)).copied().map_or(0.0, |v| sanitize(v, opts.half));
        [s(0), s(1), s(2), if channels == 4 { s(3).clamp(0.0, 1.0) } else { 1.0 }]
    };
    let p = &opts.primaries;
    let xy = |c: Xy| Vec2(c.x as f32, c.y as f32);
    let chroma = Chromaticities { red: xy(p.r), green: xy(p.g), blue: xy(p.b), white: xy(p.white) };
    let mut attrs = ImageAttributes::new(exr::prelude::IntegerBounds::from_dimensions((w, h)));
    attrs.chromaticities = Some(chroma);
    let software = (!anonymous).then(|| Text::from(lcc_brand::DISPLAY_NAME));
    let mut layer_attrs = LayerAttributes { software_name: software, ..Default::default() };
    if let Some(meta) = meta {
        header_metadata(&mut layer_attrs, meta);
    }
    let mut out = std::io::Cursor::new(Vec::new());
    let write = |e: exr::error::Error| Error::Encode(format!("EXR: {e}"));
    macro_rules! write_with {
        ($channels:expr) => {{
            let layer = Layer::new((w, h), layer_attrs, Encoding::SMALL_LOSSLESS, $channels);
            let mut image = Image::from_layer(layer);
            image.attributes = attrs;
            image.write().non_parallel().to_buffered(&mut out).map_err(write)?;
        }};
    }
    match (opts.half, channels == 4) {
        (true, true) => write_with!(SpecificChannels::rgba(|p| {
            let v = px(p);
            (f16::from_f32(v[0]), f16::from_f32(v[1]), f16::from_f32(v[2]), f16::from_f32(v[3]))
        })),
        (true, false) => write_with!(SpecificChannels::rgb(|p| {
            let v = px(p);
            (f16::from_f32(v[0]), f16::from_f32(v[1]), f16::from_f32(v[2]))
        })),
        (false, true) => write_with!(SpecificChannels::rgba(|p| {
            let v = px(p);
            (v[0], v[1], v[2], v[3])
        })),
        (false, false) => write_with!(SpecificChannels::rgb(|p| {
            let v = px(p);
            (v[0], v[1], v[2])
        })),
    }
    Ok(out.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(bytes: &[u8]) -> (usize, usize, Vec<[f32; 4]>, Option<Chromaticities>, bool) {
        use exr::prelude::*;
        let img = read()
            .no_deep_data()
            .largest_resolution_level()
            .rgba_channels(
                |res, ch: &RgbaChannels| (res.width(), vec![[0.0f32; 4]; res.area()], ch.0.sample_type == SampleType::F16),
                |(w, v, _), p, (r, g, b, a): (f32, f32, f32, f32)| v[p.y() * *w + p.x()] = [r, g, b, a],
            )
            .first_valid_layer()
            .all_attributes()
            .from_buffered(std::io::Cursor::new(bytes))
            .expect("readable EXR");
        let size = img.layer_data.size;
        let (_, px, half) = img.layer_data.channel_data.pixels;
        (size.width(), size.height(), px, img.attributes.chromaticities, half)
    }

    fn gradient(w: usize, h: usize, c: usize) -> Vec<f32> {
        (0..w * h * c).map(|i| (i % 97) as f32 / 13.0).collect()
    }

    #[test]
    fn round_trips_float_and_half_with_chromaticities() {
        for (half, channels, prim) in [(false, 3, lcc_color::REC2020), (true, 3, ACESCG), (true, 4, lcc_color::REC2020), (false, 4, ACESCG)] {
            let (w, h) = (37, 11);
            let mut data = gradient(w, h, channels);
            if channels == 4 {
                data.chunks_mut(4).for_each(|p| p[3] = 0.5);
            }
            let bytes = encode_exr(w as u32, h as u32, channels, &data, &ExrOptions { half, primaries: prim }).unwrap();
            assert_eq!(&bytes[..4], &[0x76, 0x2f, 0x31, 0x01], "the OpenEXR magic number");
            let (rw, rh, px, chroma, was_half) = read(&bytes);
            assert_eq!((rw, rh, was_half), (w, h, half));
            for (i, p) in px.iter().enumerate() {
                for c in 0..3 {
                    let want = data[i * channels + c];
                    let tol = if half { want.abs() * 1e-3 + 1e-4 } else { 0.0 };
                    assert!((p[c] - want).abs() <= tol, "pixel {i} channel {c}: {} vs {want}", p[c]);
                }
                assert!((p[3] - if channels == 4 { 0.5 } else { 1.0 }).abs() < 1e-6);
            }
            let chroma = chroma.expect("chromaticities written");
            assert!((chroma.red.x() - prim.r.x as f32).abs() < 1e-6 && (chroma.white.y() - prim.white.y as f32).abs() < 1e-6);
        }
    }

    #[test]
    fn values_above_one_survive_scene_linear() {
        let data = vec![12.5f32, 0.0, 3000.0];
        let (_, _, px, _, _) = read(&encode_exr(1, 1, 3, &data, &ExrOptions { half: false, primaries: ACESCG }).unwrap());
        assert_eq!([px[0][0], px[0][2]], [12.5, 3000.0]);
    }

    /// #1806: the photo's metadata lands in OpenEXR's standard attributes; no metadata writes none of them.
    #[test]
    fn metadata_round_trips_as_standard_attributes() {
        use exr::prelude::*;
        let meta = ExrMetadata {
            owner: Some("© 2026 Me — 写真".into()),
            comments: Some("A caption".into()),
            capture_date: Some("2026:11:28 10:05:09".into()),
            utc_offset: Some(-36000.0),
            latitude: Some(-27.5),
            longitude: Some(153.0),
            altitude: Some(12.0),
            exposure: Some(0.004),
            aperture: Some(2.8),
            iso_speed: Some(200.0),
        };
        let o = ExrOptions { half: true, primaries: ACESCG };
        let read_attrs = |bytes: &[u8]| {
            read()
                .no_deep_data()
                .largest_resolution_level()
                .all_channels()
                .first_valid_layer()
                .all_attributes()
                .from_buffered(std::io::Cursor::new(bytes))
                .expect("readable EXR")
                .layer_data
                .attributes
        };
        let a = read_attrs(&encode_exr_with_metadata(2, 2, 3, &[0.5; 12], &o, Some(&meta)).unwrap());
        let s = |t: &Option<Text>| t.as_ref().map(|t| String::from_utf8(t.as_slice().to_vec()).unwrap());
        assert_eq!(s(&a.owner).as_deref(), Some("© 2026 Me — 写真"));
        assert_eq!(s(&a.comments).as_deref(), Some("A caption"));
        assert_eq!(s(&a.capture_date).as_deref(), Some("2026:11:28 10:05:09"));
        assert_eq!(a.utc_offset, Some(-36000.0), "UTC = local + utcOffset");
        assert_eq!((a.latitude, a.longitude, a.altitude), (Some(-27.5), Some(153.0), Some(12.0)));
        assert_eq!((a.exposure, a.aperture, a.iso_speed), (Some(0.004), Some(2.8), Some(200.0)));
        let none = read_attrs(&encode_exr(2, 2, 3, &[0.5; 12], &o).unwrap());
        assert!(none.owner.is_none() && none.capture_date.is_none() && none.latitude.is_none() && none.iso_speed.is_none());
    }

    #[test]
    fn hostile_inputs_are_errors_or_sanitized_never_panics() {
        let o = ExrOptions { half: true, primaries: lcc_color::REC2020 };
        assert!(encode_exr(0, 5, 3, &[], &o).is_err());
        assert!(encode_exr(5, 0, 3, &[], &o).is_err());
        assert!(encode_exr(2, 2, 2, &[0.0; 8], &o).is_err());
        assert!(encode_exr(2, 2, 5, &[0.0; 20], &o).is_err());
        assert!(encode_exr(2, 2, 3, &[0.0; 11], &o).is_err(), "too few samples");
        assert!(encode_exr(2, 2, 3, &[0.0; 13], &o).is_err(), "too many samples");
        assert!(encode_exr(u32::MAX, u32::MAX, 3, &[0.0; 3], &o).is_err());
        // NaN → 0, ±inf and huge values clamp to the largest finite half
        let data = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0e9, -1.0e9, f32::MIN_POSITIVE];
        let (_, _, px, _, _) = read(&encode_exr(2, 1, 3, &data, &o).unwrap());
        let flat: Vec<f32> = px.iter().flat_map(|p| p[..3].to_vec()).collect();
        assert!(flat.iter().all(|v| v.is_finite()), "{flat:?}");
        assert_eq!(flat[0], 0.0);
        assert_eq!(flat[1], 65504.0);
        assert_eq!(flat[2], -65504.0);
        // degenerate primaries still write (the attribute is just numbers)
        let flat_space = RgbSpace { name: "x", r: Xy::new(0.0, 0.0), g: Xy::new(0.0, 0.0), b: Xy::new(0.0, 0.0), white: Xy::new(0.0, 0.0) };
        assert!(encode_exr(1, 1, 3, &[0.1, 0.2, 0.3], &ExrOptions { half: false, primaries: flat_space }).is_ok());
    }
}
