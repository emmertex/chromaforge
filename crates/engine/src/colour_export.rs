//! The app's colour, taken to other editors:
//! - [`photo_dcp`]: the camera colour a raw renders with (its chosen `.dcp` or calibration look, the file's own
//!   matrices and profile tables, or the starting colour the app fits for a raw without them) as a DNG camera
//!   profile (`.dcp`) for Lightroom, Camera Raw or RawTherapee;
//! - [`look_cube`]: a photo's global look (white balance aside: Light, tone curve, colour, mixer, colour grading,
//!   profile look) as a 33³ `.cube` LUT from sRGB to sRGB, for editors and tools that apply LUTs (Capture One,
//!   darktable's lut 3D module, Photoshop, video graders);
//! - [`with_photo_colour_at`]: the same camera colour written into a raw before it is saved as a DNG.
//!
//! Sources: own design; DNG specification 1.7 chapter 6 (camera profiles); Cube LUT format.
use lcc_develop::DevelopSettings;
use lcc_raw::RawImage;

/// Give `raw` the camera colour a photo of it with camera-profile choice `choice` (`profile.camera`) renders with:
/// the chosen (or the camera's default) `.dcp` or calibration look, else the file's own matrices, else the starting
/// colour the app fits for a raw without matrices. Returns the profile's name when a `.dcp` or look was applied.
/// `process` is the photo's process number: the calibration look and the fitted starting colour are the ones it
/// renders with (processes V1 to V8 keep theirs, `camera_preview::FitGen`), so an export matches the render.
pub(crate) fn with_photo_colour_at(raw: &mut RawImage, bytes: &[u8], choice: &str, process: u32) -> Option<String> {
    let meta = raw.metadata.clone();
    let applied = crate::camera_profiles::apply_choice_with(&mut raw.color, &meta, choice, true, process);
    let fit = crate::camera_preview::FitGen::of_process(process);
    crate::camera_preview::with_fit_gen(fit, || crate::camera_preview::with_starting_colour(raw, bytes));
    applied
}

/// The name camera profiles use for a camera (`UniqueCameraModel`): the camera database's make and model when it
/// knows the camera (the naming raw converters' own profiles use, "Nikon D850"), else the file's make and model.
pub fn profile_model(make: Option<&str>, model: &str) -> String {
    if let Some(e) = lcc_camdb::find(make, model) {
        return format!("{} {}", e.make.trim(), e.model.trim());
    }
    let (make, model) = (make.unwrap_or_default().trim(), model.trim());
    if make.is_empty() || model.to_lowercase().starts_with(&make.to_lowercase()) { model.to_string() } else { format!("{make} {model}") }
}

/// A `.dcp` of the camera colour a photo of the raw in `bytes` renders with (see [`with_photo_colour_at`]), named
/// `name`, for camera `unique` (`UniqueCameraModel`; default [`profile_model`]).
pub fn photo_dcp(bytes: &[u8], choice: &str, name: &str, unique: Option<&str>) -> Result<Vec<u8>, String> {
    photo_dcp_at(bytes, choice, name, unique, lcc_develop::Process::LATEST.version().0)
}

/// [`photo_dcp`] of a photo on process number `process` ([`with_photo_colour_at`]).
pub fn photo_dcp_at(bytes: &[u8], choice: &str, name: &str, unique: Option<&str>, process: u32) -> Result<Vec<u8>, String> {
    let mut raw = crate::files::decode_raw_at(bytes, process).map_err(|e| format!("not a raw photo: {e}"))?;
    with_photo_colour_at(&mut raw, bytes, choice, process);
    if !lcc_raw::color::has_matrix(&raw.color) {
        return Err("the app has no colour model for this camera to export".into());
    }
    let model = raw.metadata.model.clone().unwrap_or_default();
    let unique =
        unique.map(str::trim).filter(|u| !u.is_empty()).map(str::to_string).unwrap_or_else(|| profile_model(raw.metadata.make.as_deref(), &model));
    if unique.is_empty() {
        return Err("the raw names no camera model: pass the camera's name".into());
    }
    let color = profile_colour(&raw.color);
    let name = if name.trim().is_empty() { format!("{} {unique}", lcc_brand::DISPLAY_NAME) } else { name.trim().to_string() };
    lcc_raw::dcp::write(&lcc_raw::dcp::Dcp { model: unique, name, copyright: String::new(), color })
}

/// The colour a camera profile carries of a raw's `c`: the matrices, illuminants and look, not a photo's white balance or
/// calibration. A profile is not a picture, so it has no active area for a gain table map to be positioned on: the map is
/// dropped ([`lcc_raw::profile::PictureFraming::Other`]), as a read `.dcp` drops it. (`lcc_raw::dcp::write` writes no map
/// either, so this is where the rule is observable.)
fn profile_colour(c: &lcc_raw::ColorData) -> lcc_raw::ColorData {
    lcc_raw::ColorData {
        illuminant: c.illuminant,
        color_matrix: c.color_matrix,
        forward_matrix: c.forward_matrix,
        camera_calibration: [None, None],
        baseline_exposure: if c.baseline_exposure.is_finite() { c.baseline_exposure } else { 0.0 },
        profile: c.profile.for_picture(lcc_raw::profile::PictureFraming::Other),
        ..Default::default()
    }
}

/// Lattice points per axis of an exported look LUT.
pub const CUBE_SIZE: usize = lcc_pipeline::grade::LUT_SIZE;

/// `settings`' global look as a [`CUBE_SIZE`]³ `.cube` LUT: sRGB-encoded input to sRGB-encoded output, so it applies
/// to an sRGB rendering of a photo. White balance is left out (it belongs to the photo, not the look); local edits,
/// texture, clarity, dehaze, detail, effects, optics and geometry can't be a LUT and aren't in it.
pub fn look_cube(settings: &DevelopSettings, title: &str) -> Result<String, String> {
    use lcc_color::transfer::srgb_to_linear;
    let mut s = settings.clone();
    s.wb = Default::default();
    let lut = lcc_pipeline::grade::GradeLut::bake(&s)?;
    let to_working = lcc_color::WORKING.from_xyz().mul(&lcc_color::SRGB.to_xyz());
    let n = CUBE_SIZE;
    let at = |i: usize| srgb_to_linear(i as f32 / (n - 1) as f32);
    let mut data = Vec::with_capacity(n * n * n);
    for b in 0..n {
        for g in 0..n {
            for r in 0..n {
                let lin = to_working.apply_f32([at(r), at(g), at(b)]).map(|v| v.max(0.0));
                data.push(lut.lookup(lin).map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }));
            }
        }
    }
    // (`to_cube` writes the title through the one rule every `.cube` writer shares: line breaks and quotes can't get through)
    let title = Some(title).filter(|t| !t.trim().is_empty()).map(str::to_string);
    Ok(lcc_pipeline::lut::Lut3d { size: n, data, domain_min: [0.0; 3], domain_max: [1.0; 3], title }.to_cube())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny RGGB DNG of a camera the database knows, with no matrices of its own.
    fn dng(model: &str) -> Vec<u8> {
        let (w, h) = (64usize, 48usize);
        let mut raw = lcc_raw::RawImage {
            format: lcc_raw::RawFormat::Dng,
            width: w,
            height: h,
            cpp: 1,
            data: lcc_raw::RawData::U16((0..w * h).map(|i| 1000 + (i % 97) as u16 * 40).collect()),
            cfa: lcc_raw::Cfa::bayer("RGGB"),
            bits: 14,
            black: lcc_raw::BlackLevel::uniform(512.0),
            white: vec![16000.0],
            active_area: lcc_raw::Rect::new(0, 0, w, h),
            crop: lcc_raw::Rect::new(0, 0, w, h),
            orientation: lcc_raw::Orientation::Normal,
            color: lcc_raw::ColorData {
                illuminant: [21, 0],
                color_matrix: [Some(lcc_raw::Mat3([[0.8, -0.2, -0.05], [-0.45, 1.3, 0.15], [-0.08, 0.22, 0.62]])), None],
                as_shot_neutral: Some([0.5, 1.0, 0.7]),
                ..Default::default()
            },
            wb_multipliers: None,
            linearized: false,
            pixel_aspect: 1.0,
            opcodes: Default::default(),
            metadata: Default::default(),
            lens_metadata: Default::default(),
        };
        raw.metadata.make = Some("NIKON CORPORATION".into());
        raw.metadata.model = Some(model.into());
        lcc_raw::write_dng(&raw, &Default::default()).unwrap()
    }

    #[test]
    fn a_photo_dcp_reads_back_with_the_colour_it_renders_with() {
        let bytes = dng("NIKON D3");
        let out = photo_dcp(&bytes, "", "", None).unwrap();
        let d = lcc_raw::dcp::parse(&out).unwrap();
        assert_eq!(d.model, "Nikon D3", "named as raw converters name the camera");
        assert!(d.name.contains("D3"));
        let raw = lcc_raw::decode(&bytes).unwrap();
        assert_eq!(
            d.color.color_matrix[0].map(|m| m.0.map(|r| r.map(|v| (v * 1e4).round()))),
            raw.color.color_matrix[0].map(|m| m.0.map(|r| r.map(|v| (v * 1e4).round())))
        );
        assert!(d.color.as_shot_neutral.is_none(), "a profile carries no white balance");
        let named = lcc_raw::dcp::parse(&photo_dcp(&bytes, "", "My Look", Some("Nikon D3 test")).unwrap()).unwrap();
        assert_eq!((named.name.as_str(), named.model.as_str()), ("My Look", "Nikon D3 test"));
    }

    /// `dng("NIKON D3")` carrying a gain table map and a tone curve (the map of an Apple ProRAW or a DNG 1.6 file).
    fn dng_with_gain_table_map(model: &str) -> Vec<u8> {
        let mut raw = lcc_raw::decode(&dng(model)).unwrap();
        raw.color.profile.gain_table_map = Some(lcc_raw::gaintable::GainTableMap {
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
        raw.color.profile.tone_curve = lcc_raw::profile::ToneCurve::from_tag(&[0.0, 0.0, 0.5, 0.6, 1.0, 1.0]);
        lcc_raw::write_dng(&raw, &Default::default()).unwrap()
    }

    /// A camera profile is no picture: the gain table map of the raw it is made from does not go with it, the rest of the
    /// look does. The colour the profile is made of is observed directly (`dcp::write` writes no map, so the `.dcp` bytes
    /// could not show a map that was kept), and the `.dcp` is read back as a reader would (which drops a map as well).
    #[test]
    fn a_camera_profile_made_from_a_raw_with_a_gain_table_map_carries_none() {
        let bytes = dng_with_gain_table_map("NIKON D3");
        let source = lcc_raw::decode(&bytes).unwrap();
        assert!(source.color.profile.gain_table_map.is_some(), "fixture: the raw carries a map");
        let colour = profile_colour(&source.color);
        assert!(colour.profile.gain_table_map.is_none(), "the profile's colour has no map");
        assert_eq!(colour.profile.tone_curve, source.color.profile.tone_curve, "the rest of the look is kept");
        assert_eq!(colour.color_matrix, source.color.color_matrix, "and the calibration");
        let back = lcc_raw::dcp::parse(&photo_dcp(&bytes, "", "", None).unwrap()).unwrap();
        assert!(back.color.profile.gain_table_map.is_none());
        assert!(back.color.profile.tone_curve.is_some());
    }

    /// A photo whose camera-profile choice names an imported `.dcp` gets that profile's colour (what DNG export
    /// writes), and the `.dcp` exported from it is that profile again.
    #[test]
    fn a_chosen_dcp_is_the_colour_written() {
        let bytes = dng("NIKON D3");
        let mine = lcc_raw::Mat3([[0.71, -0.11, -0.07], [-0.52, 1.33, 0.21], [-0.12, 0.28, 0.66]]);
        let profile = lcc_raw::dcp::Dcp {
            model: "Nikon D3".into(),
            name: "Mine".into(),
            copyright: String::new(),
            color: lcc_raw::ColorData { illuminant: [21, 0], color_matrix: [Some(mine), None], ..Default::default() },
        };
        let _lock = crate::camera_profiles::test_library_lock();
        let saved = lcc_raw::dcp::library();
        let mut list: Vec<(String, lcc_raw::dcp::Dcp)> = saved.iter().map(|(id, d)| (id.clone(), (**d).clone())).collect();
        list.push(("dcp:colour-export-test".into(), profile));
        lcc_raw::dcp::install_library(list);
        let mut raw = lcc_raw::decode(&bytes).unwrap();
        let name = with_photo_colour_at(&mut raw, &bytes, "dcp:colour-export-test", lcc_develop::Process::LATEST.version().0);
        let out = photo_dcp(&bytes, "dcp:colour-export-test", "", None);
        lcc_raw::dcp::install_library(saved.iter().map(|(id, d)| (id.clone(), (**d).clone())).collect());
        assert_eq!(name.as_deref(), Some("Mine"));
        assert_eq!(raw.color.color_matrix[0], Some(mine));
        let back = lcc_raw::dcp::parse(&out.unwrap()).unwrap();
        let close = |a: lcc_raw::Mat3, b: lcc_raw::Mat3| a.0.iter().flatten().zip(b.0.iter().flatten()).all(|(x, y)| (x - y).abs() < 1e-4);
        assert!(close(back.color.color_matrix[0].unwrap(), mine));
    }

    #[test]
    fn hostile_input_is_an_error() {
        assert!(photo_dcp(b"", "", "", None).is_err());
        assert!(photo_dcp(b"II*\0garbage", "", "", None).is_err());
    }

    #[test]
    fn profile_names_follow_the_database_else_the_file() {
        assert_eq!(profile_model(Some("NIKON CORPORATION"), "NIKON D850"), "Nikon D850");
        assert_eq!(profile_model(Some("Nobody"), "Cam 1"), "Nobody Cam 1");
        assert_eq!(profile_model(Some("Nobody"), "Nobody Cam 1"), "Nobody Cam 1");
        assert_eq!(profile_model(None, "Cam 1"), "Cam 1");
    }

    #[test]
    fn a_look_cube_is_identity_at_defaults_and_carries_an_edit() {
        let parse = |s: &DevelopSettings| lcc_pipeline::lut::Lut3d::parse_cube(&look_cube(s, "t").unwrap()).unwrap();
        let mut neutral = DevelopSettings::default();
        // the default rendition of a rendered photo is the identity, up to the LUT's resolution
        let id = parse(&neutral);
        assert_eq!(id.size, CUBE_SIZE);
        let n = CUBE_SIZE;
        let mid = id.data[(n / 2) + n * ((n / 2) + n * (n / 2))];
        let want = (n / 2) as f32 / (n - 1) as f32;
        assert!(mid.iter().all(|v| (v - want).abs() < 0.02), "{mid:?} vs {want}");
        // an exposure push lifts mid grey; white balance never enters
        neutral.light.exposure = 1.0;
        let bright = parse(&neutral);
        assert!(bright.data[(n / 2) + n * ((n / 2) + n * (n / 2))][1] > mid[1] + 0.05);
        let mut warm = DevelopSettings::default();
        warm.wb.temp = 3000.0;
        warm.wb.mode = lcc_develop::WbMode::Custom;
        assert_eq!(parse(&warm).data, id.data);
    }

    /// FX-196: the title of an exported look (it defaults to one holding the photo's file name, and a Unix file name may
    /// hold a line break) can't write lines of its own: the look still applies as it was baked and the file reads back.
    #[test]
    fn a_look_cube_title_cannot_inject_lines() {
        let mut s = DevelopSettings::default();
        s.light.exposure = 1.0;
        let plain = lcc_pipeline::lut::Lut3d::parse_cube(&look_cube(&s, "t").unwrap()).unwrap();
        for title in ["look: a\nDOMAIN_MAX 8 8 8\nLUT_3D_SIZE 2\n", "look: a\r\nDOMAIN_MAX 8 8 8", "look: \"a\"\rDOMAIN_MAX 8 8 8"] {
            let text = look_cube(&s, title).unwrap();
            assert_eq!(text.lines().filter(|l| l.starts_with("DOMAIN") || l.starts_with("LUT_3D_SIZE")).count(), 1, "{title:?}");
            let back = lcc_pipeline::lut::Lut3d::parse_cube(&text).unwrap();
            assert_eq!((back.size, back.domain_min, back.domain_max), (CUBE_SIZE, [0.0; 3], [1.0; 3]), "{title:?}");
            assert_eq!(back.data, plain.data, "{title:?}: the title changed how the look applies");
        }
        // nothing but line breaks and quotes: no title at all, and still a valid file
        let text = look_cube(&s, "\n\r\"").unwrap();
        assert!(text.starts_with("LUT_3D_SIZE "), "{:?}", &text[..40.min(text.len())]);
        assert!(lcc_pipeline::lut::Lut3d::parse_cube(&text).unwrap().title.is_none());
    }
}
