//! Synthetic DNGs for tests that need a real decode.
use lcc_color::Mat3;
use lcc_raw::{BlackLevel, Cfa, ColorData, DngWriteOptions, Opcode, OpcodeLists, Orientation, RawData, RawFormat, RawImage, Rect};

pub const MAKE: &str = "TESTCAM";
pub const MODEL: &str = "Synthetic 1";

/// A 512 × 384 RGGB DNG: dim grey with a bright square at `square` (`[x0, y0, x1, y1]`, fractions), and `list3`.
pub fn dng(square: [f64; 4], list3: Vec<Opcode>) -> Vec<u8> {
    let (w, h) = (512usize, 384usize);
    mosaic(w, h, list3, None, |x, y, _| {
        let (fx, fy) = (x as f64 / w as f64, y as f64 / h as f64);
        let lit = fx >= square[0] && fx < square[2] && fy >= square[1] && fy < square[3];
        if lit { 9000 } else { 1800 }
    })
}

/// The centres of the corner patches of [`chart`] (dark skin, bluish green, black, white), as fractions.
pub const CHART_CORNERS: [[f64; 2]; 4] =
    [[72.0 / 640.0, 72.0 / 448.0], [552.0 / 640.0, 72.0 / 448.0], [552.0 / 640.0, 360.0 / 448.0], [72.0 / 640.0, 360.0 / 448.0]];

/// A 640 × 448 DNG of a 6 × 4 chart whose patches read `camera` (black-subtracted, 1 = white level).
pub fn chart(camera: &[[f64; 3]; 24], list3: Vec<Opcode>) -> Vec<u8> {
    chart_balanced(camera, list3, None)
}

/// [`chart`] in a file that says its samples hold `analog_balance` already (DNG `AnalogBalance`).
pub fn chart_balanced(camera: &[[f64; 3]; 24], list3: Vec<Opcode>, analog_balance: Option<[f64; 3]>) -> Vec<u8> {
    mosaic(640, 448, list3, analog_balance, |x, y, c| {
        let (px, py) = (x.saturating_sub(32), y.saturating_sub(32));
        let inside = x >= 32 && y >= 32 && px / 96 < 6 && py / 96 < 4 && px % 96 < 80 && py % 96 < 80;
        let v = if inside { camera[(py / 96) * 6 + px / 96][c] } else { 0.02 };
        // a little noise: a flat patch near white reads as the sensor's own clip point, and the decode lifts it
        let noise = ((x * 37 + y * 101) % 97) as f64 - 48.0;
        (512.0 + v.clamp(0.0, 1.0) * (16000.0 - 512.0) + noise).round() as u16
    })
}

/// A `w × h` RGGB DNG; `value(x, y, channel)` is each photosite's raw value (black 512, white 16000).
fn mosaic(w: usize, h: usize, list3: Vec<Opcode>, analog_balance: Option<[f64; 3]>, value: impl Fn(usize, usize, usize) -> u16) -> Vec<u8> {
    let cfa = Cfa::bayer("RGGB").expect("a Bayer pattern");
    let mut data = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            data.push(value(x, y, cfa.color_at(x, y) as usize));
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
        color: ColorData {
            illuminant: [17, 21],
            color_matrix: [Some(cm), Some(cm)],
            as_shot_neutral: Some([0.5, 1.0, 0.65]),
            analog_balance,
            ..Default::default()
        },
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
