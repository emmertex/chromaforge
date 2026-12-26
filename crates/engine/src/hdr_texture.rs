//! An HDR view's texture for an HDR display: the linear float render of an HDR edit (SDR white
//! = 1) as `Rgba16Float` texels, sRGB-encoded and continued above 1, as the frontend's shader
//! decodes them before scaling to the display's paper white.

/// sRGB's encoding curve, continued above 1 (egui's shader decodes it the same way).
fn srgb_encode(v: f32) -> f32 {
    if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

/// One linear-light pixel (SDR white = 1) for the loupe's HDR texture: non-numbers to 0, negatives
/// kept (a wide-gamut view's colours outside sRGB), brighter than `headroom` scaled down to it keeping its hue, then sRGB-encoded (the
/// shader decodes it and scales it to the display's paper white).
pub fn encode_pixel(rgb: [f32; 3], headroom: f32) -> [f32; 4] {
    let h = if headroom.is_finite() { headroom.max(1.0) } else { 1.0 };
    let c = rgb.map(|v| if v.is_finite() { v } else { 0.0 });
    let m = c[0].max(c[1]).max(c[2]);
    let k = if m > h { h / m } else { 1.0 };
    let [r, g, b] = c.map(|v| srgb_encode(v * k));
    [r, g, b, 1.0]
}

/// The largest HDR texture side accepted (the loupe's whole-frame render is far smaller).
const MAX_SIDE: usize = 16_384;

/// `rgb` (3 linear floats per pixel, `width × height`) as `Rgba16Float` texels (the bits of each half float).
pub fn encode_rgba16f(rgb: &[f32], width: usize, height: usize, headroom: f32) -> Result<Vec<u16>, String> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err(format!("HDR texture size {width}×{height} is out of range"));
    }
    let n = width.checked_mul(height).ok_or("HDR texture too large")?;
    let px = rgb.as_chunks::<3>().0;
    let px = px.get(..n).ok_or("HDR render has fewer pixels than its size")?;
    let mut texels = vec![[0u16; 4]; n];
    // Full-quality previews contain millions of pixels. Reuse the raster worker pool
    // instead of evaluating three transfer curves per pixel serially on the UI thread.
    // Each pixel uses the same encoder, including display headroom and hostile inputs.
    lcc_raster::par_rows(&mut texels, width, |y, row| {
        for (out, rgb) in row.iter_mut().zip(px.get(y * width..).unwrap_or_default()) {
            *out = encode_pixel(*rgb, headroom).map(|v| half::f16::from_f32(v).to_bits());
        }
    });
    Ok(texels.into_flattened())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_go_above_sdr_white_up_to_the_headroom_keeping_their_hue() {
        // 2× SDR white with 4× headroom: encoded above 1, decodes back to 2
        let [r, ..] = encode_pixel([2.0; 3], 4.0);
        assert!(r > 1.0);
        let decoded = ((r + 0.055) / 1.055).powf(2.4);
        assert!((decoded - 2.0).abs() < 1e-4);
        // past the headroom: scaled down to it, channel ratios kept
        let [r, g, ..] = encode_pixel([8.0, 4.0, 0.0], 2.0);
        let dec = |v: f32| ((v + 0.055) / 1.055).powf(2.4);
        assert!((dec(r) - 2.0).abs() < 1e-4 && (dec(g) - 1.0).abs() < 1e-4);
        // hostile values: no NaN
        let p = encode_pixel([f32::NAN, -3.0, f32::INFINITY], f32::NAN);
        assert!(p.iter().all(|v| v.is_finite()));
        // a colour outside sRGB keeps its negative channel
        let [r, g, ..] = encode_pixel([1.2, -0.04, 0.0], 4.0);
        assert!(r > 1.0 && (g + 0.04 * 12.92).abs() < 1e-6);
    }

    #[test]
    fn texture_encoding_rejects_bad_sizes() {
        assert!(encode_rgba16f(&[0.5; 12], 2, 2, 4.0).is_ok_and(|t| t.len() == 16));
        assert!(encode_rgba16f(&[0.5; 9], 2, 2, 4.0).is_err(), "short buffer");
        assert!(encode_rgba16f(&[], 0, 0, 4.0).is_err());
        assert!(encode_rgba16f(&[], usize::MAX, 2, 4.0).is_err());
    }

    #[test]
    fn parallel_texture_encoding_matches_the_scalar_encoder_exactly() {
        let rgb: Vec<f32> = (0..257 * 129 * 3)
            .map(|i| match i % 29 {
                0 => f32::NAN,
                1 => f32::INFINITY,
                2 => -1.0,
                _ => (i % 8192) as f32 / 512.0,
            })
            .collect();
        for headroom in [1.0, 2.5, 8.0, f32::NAN] {
            let expected: Vec<u16> =
                rgb.as_chunks::<3>().0.iter().flat_map(|p| encode_pixel(*p, headroom).map(|v| half::f16::from_f32(v).to_bits())).collect();
            assert_eq!(encode_rgba16f(&rgb, 257, 129, headroom).unwrap(), expected);
        }
    }

    /// The HDR texture the GPU makes from its render (`lcc_gpu::try_render_hdr_texels`) is the one
    /// this encoder makes from that render's floats, to the last bits of a half float (`pow` and
    /// the half rounding are the GPU's own), with the same 8-bit image and histogram
    #[test]
    fn the_gpus_hdr_texels_match_the_cpu_encoder() {
        if !lcc_gpu::available() {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        let src = std::sync::Arc::new(lcc_scenes::demo_library()[1].render(640, 427));
        let info = lcc_pipeline::SourceInfo::default();
        let mut s = lcc_develop::DevelopSettings::default();
        s.hdr.enabled = true;
        s.light.exposure = 1.5;
        s.light.highlights = -20.0;
        let req = lcc_pipeline::RenderRequest { depth: lcc_pipeline::OutputDepth::F32Hdr, ..lcc_pipeline::RenderRequest::fit(640, 640) };
        let floats = lcc_gpu::try_render(&src, &info, &s, &req, None).expect("gpu render");
        let deep = floats.deep.as_ref().expect("float samples");
        let lcc_pipeline::DeepSamples::F32(rgb) = &deep.samples else { panic!("float samples") };
        for headroom in [1.0, 3.4, 8.0] {
            let (r, texels) = lcc_gpu::try_render_hdr_texels(&src, &info, &s, &req, None, headroom).expect("gpu texels");
            assert!(r.deep.is_none(), "no floats come back");
            assert_eq!((r.image.width, r.image.height), (deep.width, deep.height));
            assert_eq!(r.image.data, floats.image.data, "the same 8-bit image");
            assert_eq!(r.histogram.luma, floats.histogram.luma);
            let want = encode_rgba16f(rgb, deep.width, deep.height, headroom).unwrap();
            assert_eq!(texels.len(), want.len());
            let half = |b: u16| half::f16::from_bits(b).to_f32();
            let worst = texels.iter().zip(&want).map(|(a, b)| (half(*a) - half(*b)).abs() / half(*b).abs().max(1e-3)).fold(0.0f32, f32::max);
            assert!(worst < 2e-3, "headroom {headroom}: relative difference {worst}");
            assert!(texels.iter().any(|t| half(*t) > 1.0) || headroom <= 1.0, "highlights above SDR white");
        }
    }

    /// An HDR edit of one flat colour (linear Rec.2020), its HDR view's linear floats for a window that shows
    /// sRGB (`monitor` `None`) or a monitor's range.
    fn flat_view(colour: [f32; 3], monitor: Option<lcc_pipeline::DisplaySpace>) -> [f32; 3] {
        let src = lcc_raster::Rgb32f { width: 16, height: 16, data: vec![colour; 256] };
        let mut s = lcc_develop::DevelopSettings::default();
        s.hdr.enabled = true;
        let req =
            lcc_pipeline::RenderRequest { depth: lcc_pipeline::OutputDepth::F32Hdr, display: monitor, ..lcc_pipeline::RenderRequest::fit(16, 16) };
        let out = lcc_pipeline::render(&src, &lcc_pipeline::SourceInfo::default(), &s, &req);
        let lcc_pipeline::DeepSamples::F32(rgb) = out.deep.expect("float samples").samples else { panic!("float samples") };
        rgb.as_chunks::<3>().0[8 * 16 + 8]
    }

    fn p3() -> Option<lcc_pipeline::DisplaySpace> {
        lcc_pipeline::DisplaySpace::of(lcc_pipeline::OutputSpace::DisplayP3, 3)
    }

    /// `rgb` of `from` in `to`, linear.
    fn convert(from: &lcc_color::RgbSpace, to: &lcc_color::RgbSpace, rgb: [f32; 3]) -> [f32; 3] {
        let m = from.to_space(to).to_f32();
        m.map(|row| row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2])
    }

    fn close(a: [f32; 3], b: [f32; 3], tolerance: f32) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < tolerance)
    }

    #[test]
    fn a_wide_colour_survives_on_a_wide_monitor_and_an_srgb_one_stays() {
        use lcc_color::{DISPLAY_P3, REC2020, SRGB};
        // a P3 red outside sRGB: negative green and blue in the window's sRGB values
        let red = convert(&DISPLAY_P3, &REC2020, [0.45, 0.004, 0.004]);
        let (wide, narrow) = (flat_view(red, p3()), flat_view(red, None));
        assert!(wide[1] < -0.003 && wide[2] < -0.001, "{wide:?}");
        assert!(narrow.iter().all(|&v| v >= 0.0), "{narrow:?}");
        assert!(wide[0] > narrow[0] + 0.02, "{wide:?} {narrow:?}");
        // a colour inside sRGB is the same either way
        let inside = convert(&SRGB, &REC2020, [0.30, 0.22, 0.15]);
        assert!(close(flat_view(inside, p3()), flat_view(inside, None), 2e-3), "{:?} {:?}", flat_view(inside, p3()), flat_view(inside, None));
    }

    #[test]
    fn a_colour_beyond_the_monitors_range_is_fitted_not_clipped() {
        use lcc_color::{DISPLAY_P3, REC2020, SRGB};
        let green = [0.02, 0.45, 0.02];
        let shown = convert(&SRGB, &DISPLAY_P3, flat_view(green, p3()));
        assert!(shown.iter().all(|&v| v > -2e-3), "inside the monitor's range: {shown:?}");
        let luma = |space: &lcc_color::RgbSpace, c: [f32; 3]| {
            convert(space, &REC2020, c).iter().zip([0.2627, 0.6780, 0.0593]).map(|(v, w)| v * w).sum::<f32>()
        };
        // clipping each channel would make it brighter: the fit keeps the lightness
        let clipped = convert(&REC2020, &DISPLAY_P3, green).map(|v| v.max(0.0));
        let source = green[0] * 0.2627 + green[1] * 0.6780 + green[2] * 0.0593;
        assert!(luma(&DISPLAY_P3, clipped) > source * 1.03, "the case needs a colour outside P3");
        assert!((luma(&DISPLAY_P3, shown) - source).abs() < source * 0.02, "{shown:?}");
    }

    /// The same for the GPU's render and texels, with a monitor's range.
    #[test]
    fn the_gpu_fits_an_hdr_view_to_the_monitor_like_the_cpu() {
        if !lcc_gpu::available() {
            lcc_testkit::skip!(Gpu, "no GPU adapter");
            return;
        }
        let src = std::sync::Arc::new(lcc_scenes::demo_library()[1].render(640, 427));
        let info = lcc_pipeline::SourceInfo::default();
        let mut s = lcc_develop::DevelopSettings::default();
        s.hdr.enabled = true;
        s.light.exposure = 1.5;
        s.color.saturation = 60.0;
        let req =
            lcc_pipeline::RenderRequest { depth: lcc_pipeline::OutputDepth::F32Hdr, display: p3(), ..lcc_pipeline::RenderRequest::fit(640, 640) };
        let cpu = lcc_pipeline::render(&src, &info, &s, &req);
        let gpu = lcc_gpu::try_render(&src, &info, &s, &req, None).expect("gpu render");
        let samples = |r: &lcc_pipeline::Rendered| match &r.deep.as_ref().expect("float samples").samples {
            lcc_pipeline::DeepSamples::F32(v) => v.clone(),
            lcc_pipeline::DeepSamples::U16(_) => panic!("float samples"),
        };
        let (a, b) = (samples(&cpu), samples(&gpu));
        assert_eq!(a.len(), b.len());
        assert!(a.iter().any(|&v| v < -0.005), "colours outside sRGB");
        let worst = a.iter().zip(&b).map(|(a, b)| (a - b).abs() / a.abs().max(0.05)).fold(0.0f32, f32::max);
        assert!(worst < 0.03, "relative difference {worst}");
        let (_, texels) = lcc_gpu::try_render_hdr_texels(&src, &info, &s, &req, None, 3.4).expect("gpu texels");
        let want = encode_rgba16f(&b, gpu.image.width, gpu.image.height, 3.4).unwrap();
        let half = |b: u16| half::f16::from_bits(b).to_f32();
        let worst = texels.iter().zip(&want).map(|(a, b)| (half(*a) - half(*b)).abs() / half(*b).abs().max(1e-2)).fold(0.0f32, f32::max);
        assert!(worst < 3e-3, "texels: relative difference {worst}");
    }
}
