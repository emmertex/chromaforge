//! Reads a raw file with [rawler](https://github.com/dnglab/dnglab), the decoder library of the dnglab project: its
//! unpacked mosaic, colour filter layout, black and white levels, as-shot multipliers and rawler's D65 camera
//! matrix. Nothing more: rawler's own processing (scaling, demosaic, colour) is never run, the app develops the mosaic
//! itself.
//!
//! rawler is pure Rust (LGPL-2.1, see `NOTICE`), so unlike LibRaw it needs nothing at build time; the engine uses this
//! crate only with its `dnglab` feature (the desktop app and the CLI). It is left out of the web build, where a panic
//! inside a decoder aborts the page instead of being caught.
//!
//! Everything rawler reports is read from an untrusted file and checked here ([`unpack`]): sizes, the pattern, the
//! levels and the matrix. A panic inside rawler is caught (rawler catches its own too) and becomes an error.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]
#![forbid(unsafe_code)]

use std::panic::{AssertUnwindSafe, catch_unwind};

use rawler::RawImage;
use rawler::decoders::RawDecodeParams;
use rawler::rawimage::{RawImageData, RawPhotometricInterpretation};
use rawler::rawsource::RawSource;

/// The rawler release this crate builds against (Cargo.toml pins the minor version).
pub const RAWLER_VERSION: &str = "0.8";

/// The decoder's name, as Settings and logs show it.
pub fn name() -> String {
    format!("dnglab (rawler {RAWLER_VERSION})")
}

/// A colour filter pattern: `width × height` colour indices (0 red, 1 green, 2 blue), row-major, anchored at the
/// data's sample (0, 0).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pattern {
    pub width: usize,
    pub height: usize,
    pub colors: Vec<u8>,
}

/// The black level as a `rows × cols` grid repeating from the image area's top-left sample.
#[derive(Clone, Debug, PartialEq)]
pub struct BlackGrid {
    pub rows: usize,
    pub cols: usize,
    pub values: Vec<f32>,
}

/// A raw file's mosaic as rawler unpacked it.
#[derive(Clone, Debug, PartialEq)]
pub struct Unpacked {
    /// The whole data, masked borders included.
    pub width: usize,
    pub height: usize,
    /// `width × height` samples.
    pub data: Vec<u16>,
    /// The image area: x, y, width, height.
    pub image_area: [usize; 4],
    /// The default crop within the image area (x, y, width, height), when rawler's camera data has one.
    pub crop: Option<[usize; 4]>,
    /// `None`: a monochrome sensor.
    pub pattern: Option<Pattern>,
    pub black: BlackGrid,
    pub white: f32,
    pub bits: u32,
    /// As-shot multipliers, green = 1.
    pub as_shot: Option<[f32; 3]>,
    /// XYZ (D65) → camera.
    pub xyz_to_camera: Option<[[f64; 3]; 3]>,
}

/// The most samples taken from rawler: 600 MP, above any sensor made.
pub const MAX_SAMPLES: usize = 600_000_000;
/// The largest repeat (rows or columns) of a pattern or black grid.
const MAX_REPEAT: usize = 16;

/// Unpack a raw file held in memory.
pub fn decode(bytes: &[u8]) -> Result<Unpacked, String> {
    let caught = catch_unwind(AssertUnwindSafe(|| {
        let source = RawSource::new_from_slice(bytes);
        rawler::decode(&source, &RawDecodeParams::default())
    }));
    match caught {
        Ok(Ok(raw)) => unpack(raw),
        Ok(Err(e)) => Err(format!("dnglab could not read the file: {e}")),
        Err(_) => Err("dnglab stopped on this file (an internal error, caught)".into()),
    }
}

/// rawler's image in the app's terms, every number checked.
pub fn unpack(raw: RawImage) -> Result<Unpacked, String> {
    if raw.fuji_rotation_width.is_some() {
        return Err("dnglab reads this SuperCCD file in its rotated layout, which the app doesn't take from dnglab".into());
    }
    if raw.cpp != 1 {
        return Err(format!("dnglab read {} colours per pixel; the app takes only mosaic or monochrome data from it", raw.cpp));
    }
    let (width, height) = (raw.width, raw.height);
    let samples = width.checked_mul(height).ok_or("dnglab's image size overflows")?;
    if width == 0 || height == 0 || samples > MAX_SAMPLES {
        return Err(format!("dnglab's image is {width} x {height}, outside the sizes the app reads"));
    }
    let data = match raw.data {
        RawImageData::Integer(d) => d,
        RawImageData::Float(_) => return Err("dnglab read floating-point samples; the app reads those files itself".into()),
    };
    if data.len() != samples {
        return Err(format!("dnglab returned {} samples for {width} x {height}", data.len()));
    }

    let area = raw.active_area.unwrap_or_else(|| rawler::imgop::Rect::new(rawler::imgop::Point::zero(), rawler::imgop::Dim2::new(width, height)));
    let (ax, ay, aw, ah) = (area.p.x, area.p.y, area.d.w, area.d.h);
    let fits = aw > 0 && ah > 0 && ax.checked_add(aw).is_some_and(|r| r <= width) && ay.checked_add(ah).is_some_and(|b| b <= height);
    if !fits {
        return Err("dnglab's image area lies outside its data".into());
    }

    let pattern = match &raw.photometric {
        RawPhotometricInterpretation::Cfa(config) => Some(pattern(&config.cfa)?),
        RawPhotometricInterpretation::BlackIsZero | RawPhotometricInterpretation::LinearRaw => None,
    };
    let black = black_grid(&raw.blacklevel, ax, ay)?;
    // one clip level for every channel: the lowest, so no channel clips above it
    let white = raw.whitelevel.0.iter().copied().min().map(|w| w as f32).ok_or("dnglab reported no white level")?;
    let black_mean = black.values.iter().sum::<f32>() / black.values.len().max(1) as f32;
    if !white.is_finite() || white <= black_mean || white > 65535.0 {
        return Err(format!("dnglab reported unusable levels (black {black_mean}, white {white})"));
    }
    // rawler reports the container's 16 bits; the significant bits follow from the clip level
    let bits = bits_for(white);
    let crop = raw.crop_area.and_then(|c| {
        let (x, y) = (c.p.x.checked_sub(ax)?, c.p.y.checked_sub(ay)?);
        let fits = c.d.w > 0 && c.d.h > 0 && x.checked_add(c.d.w)? <= aw && y.checked_add(c.d.h)? <= ah;
        fits.then_some([x, y, c.d.w, c.d.h])
    });
    let as_shot = as_shot(raw.wb_coeffs);
    let xyz_to_camera = raw.color_matrix.get(&rawler::imgop::xyz::Illuminant::D65).and_then(|m| matrix3(m));

    Ok(Unpacked { width, height, data, image_area: [ax, ay, aw, ah], crop, pattern, black, white, bits, as_shot, xyz_to_camera })
}

/// The colour filter pattern, red, green and blue only (4-colour sensors are left to the app's own decoder).
fn pattern(cfa: &rawler::CFA) -> Result<Pattern, String> {
    let (w, h) = (cfa.width, cfa.height);
    if w == 0 || h == 0 || w > MAX_REPEAT || h > MAX_REPEAT {
        return Err(format!("dnglab reported a {w} x {h} colour filter pattern, which the app doesn't read"));
    }
    let mut colors = Vec::with_capacity(w * h);
    for row in 0..h {
        for col in 0..w {
            let c = cfa.color_at(row, col);
            let c = u8::try_from(c).ok().filter(|c| *c <= 2).ok_or("dnglab reported a colour filter beyond red, green and blue")?;
            colors.push(c);
        }
    }
    Ok(Pattern { width: w, height: h, colors })
}

/// rawler's black level (a grid anchored at the data's first sample) re-anchored at the image area.
fn black_grid(b: &rawler::rawimage::BlackLevel, ax: usize, ay: usize) -> Result<BlackGrid, String> {
    let bad = || "dnglab reported an unusable black level".to_string();
    let values: Vec<f32> = b.levels.iter().map(|r| if r.d == 0 { f32::NAN } else { r.n as f32 / r.d as f32 }).collect();
    if values.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return Err(bad());
    }
    if values.len() == 1 {
        return Ok(BlackGrid { rows: 1, cols: 1, values });
    }
    let (w, h, cpp) = (b.width, b.height, b.cpp);
    if cpp != 1 || w == 0 || h == 0 || w > MAX_REPEAT || h > MAX_REPEAT || w.checked_mul(h) != Some(values.len()) {
        return Err(bad());
    }
    let mut out = Vec::with_capacity(values.len());
    for row in 0..h {
        for col in 0..w {
            let v = values.get(((row + ay % h) % h) * w + (col + ax % w) % w).copied().ok_or_else(bad)?;
            out.push(v);
        }
    }
    Ok(BlackGrid { rows: h, cols: w, values: out })
}

/// The significant bits of a clip level.
fn bits_for(white: f32) -> u32 {
    let mut bits = 1;
    while bits < 16 && f64::from(white) >= f64::from(1u32 << bits) {
        bits += 1;
    }
    bits
}

/// rawler's as-shot coefficients (RGBE, NaN when the file has none) as multipliers with green = 1.
fn as_shot(c: [f32; 4]) -> Option<[f32; 3]> {
    let [r, g, b, _] = c;
    [r, g, b].iter().all(|v| v.is_finite() && *v > 0.0).then(|| [r / g, 1.0, b / g])
}

/// A 3 × 3 matrix from rawler's flat one (a 4-colour matrix is not taken), when finite and not all zero.
fn matrix3(m: &[f32]) -> Option<[[f64; 3]; 3]> {
    if m.len() != 9 || m.iter().any(|v| !v.is_finite()) || m.iter().all(|v| *v == 0.0) {
        return None;
    }
    let mut out = [[0.0; 3]; 3];
    for (i, v) in m.iter().enumerate() {
        *out.get_mut(i / 3)?.get_mut(i % 3)? = f64::from(*v);
    }
    Some(out)
}

#[cfg(test)]
mod tests;
