//! The colour fitted from a camera JPEG that shows few colours (process V18, `standard_colour`), on synthetic raws.
use super::*;

/// A model the camera database has standard colour for, and no bundled profile fits.
const CAMERA: &str = "Canon EOS 1300D";

const SIZE: (usize, usize) = (192, 128);

/// Linear sRGB of a scene's pixel, before the camera.
type Scene = fn(usize, usize) -> [f64; 3];

/// The lips of [`few_colours`]: one pixel in 250.
const LIPS: (std::ops::Range<usize>, std::ops::Range<usize>) = (66..78, 88..96);

/// A photo of few colours: a white wall, navy cloth, two tones of skin and warm beige, each shaded from dark to light,
/// and red lips. Colours, shares and light are those of a real DSLR photo, rounded.
fn few_colours(x: usize, y: usize) -> [f64; 3] {
    let (colour, dark, light) = match x {
        _ if LIPS.0.contains(&x) && LIPS.1.contains(&y) => ([1.0, 0.34, 0.46], 0.12, 0.26),
        0..60 => ([0.89, 0.89, 1.0], 0.035, 0.44),
        60..97 => ([1.0, 0.33, 0.25], 0.14, 0.38),
        97..133 => ([1.0, 0.61, 0.64], 0.017, 0.45),
        133..164 => ([1.0, 0.43, 0.38], 0.053, 0.465),
        _ => ([0.42, 0.44, 1.0], 0.04, 0.06),
    };
    let level = dark + (light - dark) * y as f64 / (SIZE.1 - 1) as f64;
    let own = luma(srgb_to_2020().apply(colour));
    colour.map(|c| c * level / own)
}

/// A colour chart on a table: 16 colours with their shares of the picture and their light, measured on a real DSLR photo
/// and rounded.
fn many_colours(x: usize, y: usize) -> [f64; 3] {
    const MATERIALS: [(f64, [f64; 3], f64, f64); 16] = [
        (0.311, [1.0, 0.98, 1.0], 0.024, 0.116),
        (0.193, [0.76, 0.88, 1.0], 0.015, 0.232),
        (0.11, [1.0, 0.36, 0.26], 0.016, 0.123),
        (0.083, [1.0, 0.41, 0.34], 0.012, 0.2),
        (0.064, [1.0, 0.03, 0.13], 0.039, 0.11),
        (0.053, [0.49, 0.49, 1.0], 0.011, 0.144),
        (0.031, [0.26, 1.0, 0.16], 0.052, 0.212),
        (0.03, [1.0, 0.55, 0.56], 0.004, 0.044),
        (0.027, [1.0, 0.24, 0.19], 0.015, 0.074),
        (0.023, [1.0, 0.4, 0.01], 0.158, 0.343),
        (0.017, [0.01, 0.59, 1.0], 0.102, 0.143),
        (0.014, [1.0, 0.08, 0.45], 0.101, 0.133),
        (0.013, [0.01, 0.26, 1.0], 0.072, 0.087),
        (0.011, [0.85, 0.19, 1.0], 0.038, 0.043),
        (0.009, [0.01, 0.12, 1.0], 0.035, 0.039),
        (0.009, [1.0, 0.15, 0.01], 0.127, 0.139),
    ];
    // each colour fills its share of the columns, from its dark to its light end
    let mut at = (x * SIZE.1 + y) as f64 / (SIZE.0 * SIZE.1) as f64;
    let (share, colour, dark, light) = MATERIALS
        .into_iter()
        .find(|m| {
            if at < m.0 {
                true
            } else {
                at -= m.0;
                false
            }
        })
        .unwrap_or(MATERIALS[0]);
    let level = dark + (light - dark) * (at / share).min(1.0);
    let own = luma(srgb_to_2020().apply(colour));
    colour.map(|c| c * level / own)
}

/// Cloths of every hue, in three strengths, shaded from dark to light.
fn hue_wheel(x: usize, y: usize) -> [f64; 3] {
    let (hue, strength) = ((x / 16) as f64 * std::f64::consts::TAU / 12.0, [0.25, 0.5, 0.8][(y / 8) % 3]);
    let light = 0.08 + 0.35 * (y as f64 / SIZE.1 as f64);
    std::array::from_fn(|c| light * (1.0 + strength * (hue - c as f64 * std::f64::consts::TAU / 3.0).cos()))
}

fn srgb_to_2020() -> Mat3 {
    REC2020.from_xyz().mul(&lcc_color::SRGB.to_xyz())
}

/// How a camera draws its JPEG: a picture style's matrix, then a tone curve on each channel (both rounded from a DSLR's
/// own JPEG of a colour chart against its raw).
fn camera_jpeg(scene: [f64; 3]) -> [f64; 3] {
    const STYLE: Mat3 = Mat3([[1.05, -0.09, 0.04], [-0.06, 1.16, -0.10], [-0.15, -0.23, 1.38]]);
    const CURVE: [(f64, f64); 8] =
        [(1e-4, 1e-4), (0.0135, 0.0071), (0.0464, 0.0799), (0.1185, 0.2999), (0.2324, 0.5573), (0.3884, 0.7741), (0.5749, 0.9181), (1.0, 1.0)];
    STYLE.apply(scene).map(|v| {
        let v = v.clamp(1e-4, 1.0);
        let i = CURVE.windows(2).position(|w| v <= w[1].0).unwrap();
        let ((x0, y0), (x1, y1)) = (CURVE[i], CURVE[i + 1]);
        (y0.ln() + (v / x0).ln() / (x1 / x0).ln() * (y1 / y0).ln()).exp()
    })
}

/// A raw of `scene` by a camera of this `model` and its file bytes (a minimal TIFF holding the camera JPEG). The sensor
/// sees the scene as the camera database says a Canon EOS 1300D does.
fn raw_of(scene: Scene, model: &str) -> (RawImage, Vec<u8>) {
    use lcc_raw::{BlackLevel, OpcodeLists, Orientation, RawData, Rect};
    let (w, h) = SIZE;
    let wb = [2.1f32, 1.0, 1.6];
    let mut raw = RawImage {
        format: RawFormat::Cr2,
        width: w,
        height: h,
        cpp: 3,
        data: RawData::F32(Vec::new()),
        cfa: None,
        bits: 16,
        black: BlackLevel::uniform(0.0),
        white: vec![1.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::from_exif(1),
        color: Default::default(),
        wb_multipliers: Some(wb),
        linearized: true,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists::default(),
        metadata: lcc_meta::Metadata { make: Some("Canon".into()), model: Some(CAMERA.into()), ..Default::default() },
        lens_metadata: Default::default(),
    };
    let entry = colorimetric_camera(&raw).expect("the camera database has the model");
    let tags = lcc_raw::ColorData {
        illuminant: entry.illuminants,
        color_matrix: entry.color_matrix,
        forward_matrix: entry.forward_matrix,
        ..Default::default()
    };
    let t = lcc_raw::color::camera_transform_of(&tags, lcc_raw::color::as_shot_white_of(&tags, Some(wb)));
    let to_camera = t.matrix.inverse().unwrap().mul(&srgb_to_2020());
    // a little sensor noise, the same on every run
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut noise = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64 - 0.5
    };
    let at = |i: usize| scene(i % w, i / w);
    let mut data = Vec::with_capacity(w * h * 3);
    for i in 0..w * h {
        let camera = to_camera.apply(at(i));
        data.extend((0..3).map(|c| (camera[c] / f64::from(t.wb[c]) * (1.0 + 0.02 * noise())) as f32));
    }
    raw.data = RawData::F32(data);
    raw.metadata.model = Some(model.into());
    let pixels: Vec<u8> =
        (0..w * h).flat_map(|i| camera_jpeg(at(i)).map(|v| (lcc_color::transfer::linear_to_srgb(v as f32) * 255.0).round() as u8)).collect();
    let image = lcc_codecs::EncodeImage::new(w as u32, h as u32, 3, lcc_codecs::Samples::U8(&pixels));
    let jpeg = lcc_codecs::encode_jpeg(&image, 95, lcc_codecs::ChromaSubsampling::S444, &Default::default()).unwrap();
    // II*, IFD0 at 8 with JPEGInterchangeFormat (0x201) and its length (0x202), the JPEG after it
    let mut tiff = b"II*\0\x08\0\0\0\x02\0".to_vec();
    for (tag, value) in [(0x0201u16, 38u32), (0x0202, jpeg.len() as u32)] {
        tiff.extend(tag.to_le_bytes());
        tiff.extend(4u16.to_le_bytes());
        tiff.extend(1u32.to_le_bytes());
        tiff.extend(value.to_le_bytes());
    }
    tiff.extend(0u32.to_le_bytes());
    tiff.extend(jpeg);
    (raw, tiff)
}

/// The camera look a decode under `fit` gives, and the transform it goes on top of.
fn look_of(raw: &RawImage, bytes: &[u8], fit: FitGen) -> (CameraTransform, CameraLook) {
    let (_, t, look) = with_fit_gen(fit, || starting_colour(&mut raw.clone(), bytes, None, None, CameraColour::Auto, false));
    assert!(t.matrix_is_fallback, "the colour is the look's");
    (t, look.expect("a look fitted to the camera JPEG"))
}

/// The colour (linear Rec. 2020) `look` draws the raw's pixel (`x`, `y`) in.
fn drawn(raw: &RawImage, (t, look): &(CameraTransform, CameraLook), (x, y): (usize, usize)) -> [f64; 3] {
    let lcc_raw::RawData::F32(data) = &raw.data else { panic!("float samples") };
    let i = (y * raw.width + x) * 3;
    let p = look.matrix.apply(t.matrix.apply(std::array::from_fn(|c| f64::from(data[i + c] * t.wb[c]))));
    let p = match look.hue_sat.as_ref().and_then(HueSat::new) {
        Some(table) => table.apply(p.map(|v| v as f32)).map(f64::from),
        None => p,
    };
    displayed(p, &ToneMap::camera(&look.tone, 0.0, 0.0, 0.0))
}

/// The colour difference (CIEDE2000) of two linear Rec. 2020 colours.
fn de2000(a: [f64; 3], b: [f64; 3]) -> f64 {
    let xyz = |c| lcc_camprof::Vec3 { v: REC2020.to_xyz().apply(c) };
    lcc_camprof::color::ciede2000(xyz(a), xyz(b), lcc_camprof::Vec3 { v: REC2020.white.to_xyz() })
}

/// Degrees between the L*a*b* hues of two linear Rec. 2020 colours.
fn hue_off(a: [f64; 3], b: [f64; 3]) -> f64 {
    let hue = |c: [f64; 3]| {
        let [_, a, b] = lcc_color::lab::linear_to_lab(c, &REC2020);
        b.atan2(a).to_degrees()
    };
    (hue(a) - hue(b) + 180.0).rem_euclid(360.0) - 180.0
}

/// The hue of the lips, in degrees off the camera JPEG's.
fn lips_off(raw: &RawImage, look: &(CameraTransform, CameraLook)) -> f64 {
    let at = (LIPS.0.start + 5, LIPS.1.start + 4);
    hue_off(drawn(raw, look, at), srgb_to_2020().apply(camera_jpeg(few_colours(at.0, at.1))))
}

/// White, navy and skin leave the fitted matrix free where red lies: V17 sends the lips toward purple, V18 holds the
/// matrix to the camera model's standard colour and they keep the JPEG's hue.
#[test]
fn red_lips_keep_their_hue_in_a_photo_of_few_colours() {
    let (raw, bytes) = raw_of(few_colours, CAMERA);
    let (v17, v18) = (look_of(&raw, &bytes, FitGen::V17), look_of(&raw, &bytes, FitGen::Current));
    let (off17, off18) = (lips_off(&raw, &v17), lips_off(&raw, &v18));
    assert!(v17.1.matrix != Mat3::IDENTITY && v18.1.matrix != Mat3::IDENTITY, "both fit the photo's colour");
    assert!(off17.abs() > 20.0, "V17 shows the fault: {off17:.1} degrees");
    assert!(off18.abs() < 10.0, "V18: {off18:.1} degrees");
}

/// A photo with many colours says itself what they look like: V18 draws this one (the colours and shares of a photo of
/// a colour chart) as V17 does, 0.48 dE2000 apart on average. The limit of 1 is this scene's, not a promise for every
/// photo: the evenly spread hues of [`hue_wheel`] move by 1.72, and 37 real photos of many cameras by 0.46 in the
/// median and 2.59 at most.
#[test]
fn a_photo_of_many_colours_keeps_its_fit() {
    let (raw, bytes) = raw_of(many_colours, CAMERA);
    let (v17, v18) = (look_of(&raw, &bytes, FitGen::V17), look_of(&raw, &bytes, FitGen::Current));
    let (mut sum, mut n) = (0.0, 0.0);
    for y in (2..SIZE.1).step_by(4) {
        for x in (0..SIZE.0).step_by(2) {
            sum += de2000(drawn(&raw, &v17, (x, y)), drawn(&raw, &v18, (x, y)));
            n += 1.0;
        }
    }
    let change = sum / n;
    assert!(change < 1.0, "mean dE2000 {change:.3}");
}

/// V17 (and the fit before it) keeps the matrix the build before V18 fitted, whose numbers these are.
#[test]
fn v17_keeps_its_matrix() {
    const BEFORE: [[f64; 3]; 3] = [
        [2.8981207971846086, -2.262577460959426, 0.3853453118616379],
        [-0.7801981556182014, 2.041642266533758, -0.2732990260984991],
        [0.5116022949210901, -1.8862454926812662, 2.417647997785439],
    ];
    let (raw, bytes) = raw_of(hue_wheel, CAMERA);
    for fit in [FitGen::V14, FitGen::V17] {
        let m = look_of(&raw, &bytes, fit).1.matrix;
        // (the tolerance is another platform's last digits; V18's pull moves this matrix by 0.4)
        let most = m.0.iter().flatten().zip(BEFORE.iter().flatten()).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        assert!(most < 1e-4, "{fit:?}: {:?}", m.0);
    }
}

/// A camera the database doesn't know has no standard colour: V18 fits its photo exactly as V17 does. Neither has one
/// whose numbers give no finite matrix.
#[test]
fn without_a_standard_colour_v18_is_v17() {
    for scene in [few_colours as Scene, many_colours] {
        let (raw, bytes) = raw_of(scene, "Canon EOS Unknown");
        let (v17, v18) = (look_of(&raw, &bytes, FitGen::V17), look_of(&raw, &bytes, FitGen::Current));
        assert!(standard_colour(&raw, &v18.0).is_none());
        assert_eq!(format!("{:?}", v17.1), format!("{:?}", v18.1));
    }
    let (raw, bytes) = raw_of(few_colours, CAMERA);
    let (t, _) = look_of(&raw, &bytes, FitGen::Current);
    assert!(standard_colour(&raw, &t).is_some());
    for bad in [
        CameraTransform { matrix: Mat3([[0.0; 3]; 3]), ..t },
        CameraTransform { matrix: Mat3([[f64::NAN; 3]; 3]), ..t },
        CameraTransform { wb: [0.0, 1.0, 1.0], ..t },
        CameraTransform { wb: [f32::NAN, 1.0, 1.0], ..t },
    ] {
        assert!(standard_colour(&raw, &bad).is_none(), "{bad:?}");
    }
}
