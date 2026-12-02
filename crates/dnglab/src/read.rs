//! The reading itself, through rawler (not on the web: rawler doesn't build for wasm32, and a panic there aborts).

use super::{BlackGrid, MAX_REPEAT, MAX_SAMPLES, Pattern, Unpacked, as_shot, bits_for, matrix3};

use rawler::RawImage;
use rawler::decoders::RawDecodeParams;
use rawler::rawimage::{RawImageData, RawPhotometricInterpretation};
use rawler::rawsource::RawSource;
use std::panic::{AssertUnwindSafe, catch_unwind};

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
pub(crate) fn pattern(cfa: &rawler::CFA) -> Result<Pattern, String> {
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
pub(crate) fn black_grid(b: &rawler::rawimage::BlackLevel, ax: usize, ay: usize) -> Result<BlackGrid, String> {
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
