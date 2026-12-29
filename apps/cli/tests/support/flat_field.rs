//! Synthetic flat-field raws, for the tests that measure or apply a vignetting calibration.

/// A Bayer DNG of an even grey field seen through a lens's fall-off (about 1.3 EV to the corners), at `level` of
/// white in the centre: a flat-field reference, or a photo of the same setup.
pub fn diffuser_dng(level: f64, seed: u64) -> Vec<u8> {
    use lcc_raw::{BlackLevel, Cfa, ColorData, DngWriteOptions, OpcodeLists, RawData, RawFormat, RawImage, Rect};
    let (w, h) = (960usize, 640usize);
    let falloff = |x: f64, y: f64| {
        let (dx, dy) = (x / w as f64 - 0.5, (y / h as f64 - 0.5) * h as f64 / w as f64);
        let d2 = (dx * dx + dy * dy) / (0.25 + 0.25 * (h as f64 / w as f64).powi(2));
        1.1 * d2 * d2 + 0.25 * d2
    };
    let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    let data = (0..w * h)
        .map(|i| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let noise = ((state >> 40) as f64 / (1u64 << 24) as f64 - 0.5) * 0.004;
            let v = level * (-falloff((i % w) as f64 + 0.5, (i / w) as f64 + 0.5)).exp2() + noise;
            (v.clamp(0.0, 1.0) * 4000.0 + 64.0).min(4095.0) as u16
        })
        .collect();
    let raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Cfa::bayer("RGGB"),
        bits: 12,
        black: BlackLevel::uniform(64.0),
        white: vec![4095.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: lcc_geom::Orientation::Normal,
        color: ColorData {
            illuminant: [21, 0],
            color_matrix: [Some(lcc_color::Mat3::IDENTITY), None],
            as_shot_neutral: Some([1.0, 1.0, 1.0]),
            ..Default::default()
        },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: lcc_meta::Metadata { make: Some("Test".into()), model: Some("Flat Cam".into()), ..Default::default() },
        lens_metadata: Default::default(),
    };
    lcc_raw::write_dng(&raw, &DngWriteOptions::default()).unwrap()
}
