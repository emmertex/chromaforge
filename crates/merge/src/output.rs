//! Merge results as linear DNGs (`PhotometricInterpretation = LinearRaw`, three samples per
//! pixel), written with the app's own TIFF/DNG writer.
//!
//! - Pixel values are scaled so the brightest pixel sits just below 1.0 (the white level); the
//!   scale is carried in `BaselineExposure`, so a default rendering looks like the reference frame.
//! - Raw sources: the reference frame's DNG colour tags (`ColorMatrix*`, `ForwardMatrix*`,
//!   `CameraCalibration*`, `AsShotNeutral`, illuminants) are carried over — the data is still camera
//!   RGB. A raw with its white balance only in vendor multipliers (CR2, NEF…) has none of its own: the
//!   result's `AsShotNeutral` comes from the frames' multipliers ([`FrameColor::set_as_shot_multipliers`]).
//! - Other sources: the "camera" is the file's linear RGB space; `ColorMatrix1` = XYZ(D65) → RGB,
//!   `ForwardMatrix1` = RGB → XYZ(D50), `AsShotNeutral` = (1, 1, 1).
//! - Lens corrections (an HDR merge's: the reference frame's, [`crate::Frame::lens`]) go in `OpcodeList3`, where the
//!   develop settings' profile corrections find them as they do in the sources.

use lcc_color::{D50, D65, Mat3, bradford};
use lcc_geom::Orientation;
use lcc_meta::Metadata;
use lcc_raster::Rgb32f;
use lcc_raw::linear_source::MergeMarker;
use lcc_raw::profile::PictureFraming;
use lcc_raw::{BlackLevel, ColorData, DngCompression, DngWriteOptions, Opcode, OpcodeLists, RawData, RawFormat, RawImage, Rect};
use rayon::prelude::*;

use crate::frame::FrameColor;
use crate::{MergeError, Result};

/// Sample encoding of the output DNG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DngSamples {
    /// 16-bit floating point, Deflate + floating-point predictor (HDR).
    Half,
    /// 32-bit floating point, Deflate + floating-point predictor.
    Float,
    /// 16-bit integer, Deflate + horizontal predictor (panoramas of normal-range photos).
    U16,
}

/// The DNG colour tags for frames of `color`. A source's gain table map is dropped: it is
/// positioned on that one capture's active area, which a merged image (aligned, oriented,
/// stitched, cropped) no longer shares. So is its white extension: the merged image has its own white level.
pub fn color_data(color: &FrameColor) -> ColorData {
    match color {
        FrameColor::Camera(c) => {
            let mut c = (**c).clone();
            c.profile = c.profile.for_picture(PictureFraming::Other);
            c.white_extension_ev = 0.0;
            // the merged picture is not a frame's mosaic: its noise model, green split and user crop do not describe it
            c.passthrough = Vec::new();
            c
        }
        FrameColor::Linear { to_xyz_d50 } => {
            let to_xyz_d65 = bradford(D50, D65).mul(to_xyz_d50);
            let cm = to_xyz_d65.inverse().unwrap_or(Mat3::IDENTITY);
            ColorData {
                illuminant: [21, 0],
                color_matrix: [Some(cm), None],
                forward_matrix: [Some(*to_xyz_d50), None],
                camera_calibration: [None, None],
                analog_balance: None,
                as_shot_neutral: Some([1.0, 1.0, 1.0]),
                as_shot_white_xy: None,
                baseline_exposure: 0.0,
                white_extension_ev: 0.0,
                raw_baseline_exposure: 0.0,
                dng_baseline_exposure: None,
                baseline_sharpness: None,
                profile: Default::default(),
                kelvin_presets: None,
                balanced_as_shot: None,
                passthrough: Vec::new(),
            }
        }
    }
}

/// Encode `img` (scene-linear, 1.0 = source white) as a LinearRaw DNG, with `lens` (lens corrections for `img`, not
/// yet turned by `orientation`) as its `OpcodeList3`. `unread_opcodes` is how many opcodes the reference photo's file
/// declared that could not be read ([`crate::Frame::unread_opcodes`]): the result would silently lack them, so any but 0 is
/// refused with [`MergeError::OpcodesUnread`] and nothing is written. A caller whose output carries no opcodes of a file's
/// (layers, a panorama, a synthetic image) passes 0.
pub fn write_linear_dng(
    img: &Rgb32f,
    color: &FrameColor,
    orientation: Orientation,
    metadata: &Metadata,
    baseline_exposure: f64,
    samples: DngSamples,
    lens: &[Opcode],
    unread_opcodes: usize,
) -> Result<Vec<u8>> {
    write_photo_merge_dng(img, color, orientation, metadata, baseline_exposure, samples, lens, unread_opcodes, None)
}

/// [`write_linear_dng`] with a Photo Merge result's `marker` in its XMP: what merge it is, for readers that need its noise's
/// structure ([`lcc_raw::linear_source`]).
pub fn write_photo_merge_dng(
    img: &Rgb32f,
    color: &FrameColor,
    orientation: Orientation,
    metadata: &Metadata,
    baseline_exposure: f64,
    samples: DngSamples,
    lens: &[Opcode],
    unread_opcodes: usize,
    marker: Option<&MergeMarker>,
) -> Result<Vec<u8>> {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 {
        return Err(MergeError::Output("empty image".into()));
    }
    let peak = img.data.par_iter().flat_map_iter(|p| p.iter()).copied().filter(|v| v.is_finite()).reduce(|| 0.0f32, f32::max);
    let target = 0.95f32;
    // never brighten: values ≤ 1 keep their scale (so a plain panorama keeps its white level)
    let scale = if peak > target { target / peak } else { 1.0 };
    let mut cd = color_data(color);
    cd.baseline_exposure = baseline_exposure + (1.0 / scale as f64).log2();
    // a sample that is not finite is 0, not the shared rule's +infinity = 65504 ([`lcc_raster::finite_sample`]): the scale above
    // is set from the finite peak, so a 65504 would not fit it (it would be white at 65504 x scale, clipped everywhere a
    // reader holds to 1). The frames a merge reads are already cleaned by that rule (`frame.rs`); a non-finite sample here
    // is an overflow of the merge's own arithmetic, a hole that is better black than a blown pixel.
    let clean = |v: f32| if v.is_finite() { (v * scale).max(0.0) } else { 0.0 };
    let (data, bits, white) = match samples {
        DngSamples::Half | DngSamples::Float => {
            (RawData::F32(img.data.par_iter().flat_map_iter(|p| p.map(clean)).collect()), if samples == DngSamples::Half { 16 } else { 32 }, 1.0)
        }
        DngSamples::U16 => {
            (RawData::U16(img.data.par_iter().flat_map_iter(|p| p.map(|v| (clean(v) * 65535.0).round().min(65535.0) as u16)).collect()), 16, 65535.0)
        }
    };
    let mut meta = metadata.clone();
    meta.width = Some(w as u32);
    meta.height = Some(h as u32);
    meta.orientation = Some(orientation);
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 3,
        data,
        cfa: None,
        bits,
        black: BlackLevel::uniform(0.0),
        white: vec![white],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation,
        color: cd,
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists { list3: lens.to_vec(), unread: unread_opcodes, ..Default::default() },
        metadata: meta,
        lens_metadata: Default::default(),
    };
    let compression = DngCompression::Deflate { tile: 256, half: samples == DngSamples::Half };
    let xmp = marker.map(|m| m.add_to_packet(&lcc_meta::write_xmp(&raw.metadata, None)));
    lcc_raw::write_dng(&raw, &DngWriteOptions { compression, xmp, ..Default::default() }).map_err(MergeError::from_dng_write)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A DNG that would silently lack opcodes its reference photo's file declared (`unread_opcodes` above 0) is refused with
    /// the typed error carrying the count, whatever the samples; 0 writes. The refusal is the raw writer's, mapped once
    /// ([`MergeError::from_dng_write`]), not a message that callers match.
    #[test]
    fn a_result_that_would_lack_the_reference_files_opcodes_is_refused_with_their_count() {
        let img = Rgb32f::from_fn(8, 8, |x, y| [x as f32 / 8.0, y as f32 / 8.0, 0.3]);
        let color = FrameColor::Linear { to_xyz_d50: bradford(D65, D50).mul(&lcc_color::SRGB.to_xyz()) };
        for samples in [DngSamples::Half, DngSamples::Float, DngSamples::U16] {
            let write = |unread| write_linear_dng(&img, &color, Orientation::Normal, &Metadata::default(), 0.0, samples, &[], unread);
            assert!(write(0).is_ok(), "{samples:?}");
            for unread in [1usize, 2, 4097, usize::MAX] {
                assert_eq!(write(unread), Err(MergeError::OpcodesUnread(unread)), "{samples:?}");
            }
        }
        let said = MergeError::OpcodesUnread(3).to_string();
        assert!(said.contains("3 of its opcodes could not be read") && said.contains("original file is untouched"), "{said}");
    }

    #[test]
    fn linear_dng_round_trips_through_the_raw_decoder() {
        let img = Rgb32f::from_fn(80, 60, |x, y| [x as f32 / 20.0, y as f32 / 30.0, 0.3]);
        let color = FrameColor::Linear { to_xyz_d50: bradford(D65, D50).mul(&lcc_color::SRGB.to_xyz()) };
        let bytes = write_linear_dng(&img, &color, Orientation::Normal, &Metadata::default(), 0.0, DngSamples::Half, &[], 0).unwrap();
        let raw = lcc_raw::decode(&bytes).unwrap();
        assert_eq!((raw.width, raw.height, raw.cpp), (80, 60, 3));
        let gain = 2f32.powf(raw.color.baseline_exposure as f32);
        let back = raw.develop(lcc_raw::Method::Bilinear).unwrap();
        for (a, b) in img.data.iter().zip(&back.data) {
            for c in 0..3 {
                assert!((a[c] - b[c] * gain).abs() <= a[c] * 2e-3 + 1e-5, "{a:?} {b:?}");
            }
        }
        // the colour model maps the source white to neutral (no white-balance shift)
        let xy = lcc_raw::color::as_shot_white_xy(&raw);
        assert!((xy.x - D65.x).abs() < 2e-3 && (xy.y - D65.y).abs() < 2e-3, "{xy:?}");
        let t = lcc_raw::color::camera_transform(&raw, xy);
        let white = t.matrix.apply([t.wb[0] as f64, t.wb[1] as f64, t.wb[2] as f64]);
        assert!(white.iter().all(|v| (v - white[0]).abs() < 1e-3), "{white:?}");
        // sRGB red maps to the Rec.2020 coordinates of sRGB red
        let red = t.matrix.apply([t.wb[0] as f64, 0.0, 0.0]);
        let want = lcc_color::SRGB.to_space(&lcc_color::REC2020).apply([1.0, 0.0, 0.0]);
        let k = white[0];
        for c in 0..3 {
            assert!((red[c] / k - want[c]).abs() < 5e-3, "{red:?} vs {want:?}");
        }
        let u16 = write_linear_dng(&img, &color, Orientation::Normal, &Metadata::default(), 0.0, DngSamples::U16, &[], 0).unwrap();
        assert!(lcc_raw::decode(&u16).is_ok());
    }

    /// A sample that is not finite is written as 0 and takes no part in the output scale (which is set from the finite peak):
    /// a +infinity as 65504 would have made the brightest pixel the scale's reference and darkened the whole picture. The
    /// rule differs from the frames' (`finite_sample`: +infinity is 65504) on purpose, documented in the `lcc_codecs` table.
    #[test]
    fn a_sample_that_is_not_finite_is_black_and_does_not_set_the_scale() {
        let img = Rgb32f::from_fn(4, 4, |x, y| match (x, y) {
            (0, 0) => [f32::INFINITY, f32::NAN, f32::NEG_INFINITY],
            (1, 0) => [2.0, 1.0, 0.5],
            _ => [0.1, 0.1, 0.1],
        });
        let color = FrameColor::Linear { to_xyz_d50: bradford(D65, D50).mul(&lcc_color::SRGB.to_xyz()) };
        for samples in [DngSamples::Float, DngSamples::Half] {
            let bytes = write_linear_dng(&img, &color, Orientation::Normal, &Metadata::default(), 0.0, samples, &[], 0).unwrap();
            let raw = lcc_raw::decode(&bytes).unwrap();
            let RawData::F32(data) = &raw.data else { panic!("a float DNG reads back as floats: {samples:?}") };
            assert!(data.iter().all(|v| v.is_finite()), "{samples:?}");
            assert_eq!(&data[..3], &[0.0, 0.0, 0.0], "{samples:?}: the non-finite pixel is black");
            // the finite peak 2.0 is scaled to 0.95: the scale is 0.475, not 0.95 / 65504
            assert!((data[3] - 0.95).abs() < 1e-3 && (data[4] - 0.475).abs() < 1e-3, "{samples:?}: {:?}", &data[3..6]);
        }
    }

    /// A merged picture is aligned, oriented, stitched and cropped: a source's gain table map is positioned on that one
    /// capture's active area and is not written (the rest of the camera's look is).
    #[test]
    fn a_merged_dng_does_not_carry_the_sources_gain_table_map() {
        let mut camera = lcc_raw::ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(Mat3([[0.8, -0.2, -0.05], [-0.45, 1.3, 0.15], [-0.08, 0.22, 0.62]])), None],
            as_shot_neutral: Some([0.5, 1.0, 0.7]),
            ..Default::default()
        };
        camera.profile.tone_curve = Some(lcc_raw::profile::ToneCurve { points: vec![[0.0, 0.0], [0.5, 0.6], [1.0, 1.0]] });
        camera.profile.gain_table_map = Some(lcc_raw::gaintable::GainTableMap {
            points_v: 1,
            points_h: 1,
            points_n: 2,
            spacing_v: 1.0,
            spacing_h: 1.0,
            origin_v: 0.0,
            origin_h: 0.0,
            weights: [0.0, 1.0, 0.0, 0.0, 0.0],
            gamma: 1.0,
            gains: vec![1.0, 2.0],
        });
        let color = FrameColor::Camera(Box::new(camera));
        assert!(color_data(&color).profile.gain_table_map.is_none());
        let img = Rgb32f::from_fn(16, 12, |x, y| [x as f32 / 16.0, y as f32 / 12.0, 0.3]);
        let bytes = write_linear_dng(&img, &color, Orientation::Normal, &Metadata::default(), 0.0, DngSamples::U16, &[], 0).unwrap();
        let back = lcc_raw::decode(&bytes).unwrap();
        assert!(back.color.profile.gain_table_map.is_none(), "the file has no map");
        assert!(back.color.profile.tone_curve.is_some(), "the rest of the look is kept");
    }
}
