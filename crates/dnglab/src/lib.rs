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
// the web build has no reader (see `read`), so the checks it uses go unused there
#![cfg_attr(target_arch = "wasm32", allow(dead_code))]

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

#[cfg(not(target_arch = "wasm32"))]
mod read;
#[cfg(not(target_arch = "wasm32"))]
pub use read::{decode, unpack};

/// Unpack a raw file held in memory: never on the web, where rawler is not built.
#[cfg(target_arch = "wasm32")]
pub fn decode(_bytes: &[u8]) -> Result<Unpacked, String> {
    Err("dnglab is not part of the web version".into())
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
    [r, g, b].iter().all(|v| v.is_finite() && *v > 0.0).then_some([r / g, 1.0, b / g])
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

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
