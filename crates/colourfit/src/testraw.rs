//! Synthetic DNGs for tests that need a real decode.
use lcc_color::Mat3;
use lcc_raw::{BlackLevel, Cfa, ColorData, DngWriteOptions, Opcode, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect};

pub const MAKE: &str = "TESTCAM";
pub const MODEL: &str = "Synthetic 1";

/// A 512 × 384 RGGB DNG: dim grey with a bright square at `square` (`[x0, y0, x1, y1]`, fractions), and `list3`.
pub fn dng(square: [f64; 4], list3: Vec<Opcode>) -> Vec<u8> {
    let (w, h) = (512usize, 384usize);
    let cfa = Cfa::bayer("RGGB").expect("a Bayer pattern");
    let mut data = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f64 / w as f64, y as f64 / h as f64);
            let lit = fx >= square[0] && fx < square[2] && fy >= square[1] && fy < square[3];
            data.push(if lit { 9000 } else { 1800 });
        }
    }
    let cm = Mat3([[0.9, -0.3, -0.05], [-0.45, 1.3, 0.12], [-0.08, 0.25, 0.65]]);
    let mut raw = RawImage {
        format: RawFormat::Dng,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(cfa),
        bits: 14,
        black: BlackLevel::uniform(512.0),
        white: vec![16000.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData { illuminant: [17, 21], color_matrix: [Some(cm), Some(cm)], as_shot_neutral: Some([0.5, 1.0, 0.65]), ..Default::default() },
        wb_multipliers: None,
        linearized: false,
        pixel_aspect: 1.0,
        opcodes: OpcodeLists { list3, ..Default::default() },
        metadata: Default::default(),
        lens_metadata: Default::default(),
    };
    raw.metadata.make = Some(MAKE.into());
    raw.metadata.model = Some(MODEL.into());
    lcc_raw::write_dng(&raw, &DngWriteOptions::default()).expect("a DNG")
}

/// A barrel correction strong enough to move an off-centre square by several percent.
pub fn warp() -> Opcode {
    Opcode::WarpRectilinear { planes: vec![[1.0, -0.3, 0.0, 0.0, 0.0, 0.0]], center: [0.5, 0.5], header: Default::default() }
}

/// The centre (fractions) of the bright part of a `w × h` plane.
pub fn bright_centre(w: usize, h: usize, at: impl Fn(usize) -> f64) -> [f64; 2] {
    let (lo, hi) = (0..w * h).map(&at).fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let cut = lo + 0.5 * (hi - lo);
    let (mut x, mut y, mut n) = (0.0, 0.0, 0.0);
    for i in 0..w * h {
        if at(i) > cut {
            x += ((i % w) as f64 + 0.5) / w as f64;
            y += ((i / w) as f64 + 0.5) / h as f64;
            n += 1.0;
        }
    }
    [x / n, y / n]
}
