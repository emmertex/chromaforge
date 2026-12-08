//! Dark frames: a raw shot with the lens cap on (or the body cap), at the settings a photographer uses. It shows
//! the sensor alone: its black offset, read noise, row/column banding, and every hot or stuck pixel at that
//! exposure and ISO, at once — no photos of different scenes are needed to tell them from detail.
//!
//! [`analyze`] measures one frame into a [`DarkFrame`], a small JSON-serialisable record (format
//! [`FORMAT_VERSION`], documented in `docs/sensor-defects.md`). Camera bodies' pixel maps take its `hot` list as
//! confirmed defects; dark-frame noise calibration (for denoise) can take the noise figures from the same record.
//! Values are normalised: 0 = the file's black level, 1 = its white level.
//!
//! Whether a frame is dark is judged on a grid of about 200 000 samples over the active area, at strides that share no factor
//! with the CFA's period (so every column parity and every colour is read), in every channel of a three-sample raw. The
//! hot list covers the part of the active area `defects::correct` reaches, and its numbers (clip level, 0.004 floor) are
//! the detector's own (`defects::{CLIP, MIN_LIT_EXCESS}`).

use crate::RawImage;
use crate::defects::{CLIP, Defect, DefectKind, MIN_LIT_EXCESS, View, coprime_stride};
use crate::robust::median_and_mad_sigma;
use serde::{Deserialize, Serialize};

/// Version of the [`DarkFrame`] record.
pub const FORMAT_VERSION: u32 = 1;
/// At most this many hot pixels are listed (strongest first); a frame with more is not dark.
pub const MAX_HOT: usize = 100_000;
/// A frame is dark when its median sample is below this (normalised, above the file's black level) ...
const DARK_MEDIAN_BELOW: f32 = 0.01;
/// ... and its 99th percentile is below this: at most one sample in a hundred is lit.
const DARK_P99_BELOW: f32 = 0.03;
/// About this many samples are looked at to decide ([`is_dark`]): a grid over the active area.
const DARK_PROBES: usize = 200_000;
/// A sample is hot when it exceeds its colour's median by this many sigmas (and by [`MIN_LIT_EXCESS`]).
const HOT_SIGMAS: f32 = 10.0;

/// What one dark frame says about its sensor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DarkFrame {
    pub version: u32,
    pub make: Option<String>,
    pub model: Option<String>,
    /// Body serial number, when the file has one.
    pub serial: Option<String>,
    /// Full data size (the hot list's coordinates are in it) and the active area `[x, y, width, height]`.
    pub sensor: [usize; 2],
    pub active: [usize; 4],
    /// CFA layout name (`RGGB`, …; 36 letters for X-Trans), `None` for linear or monochrome data.
    pub cfa: Option<String>,
    pub iso: Option<u32>,
    /// Seconds.
    pub exposure: Option<f64>,
    /// ISO 8601.
    pub captured: Option<String>,
    /// White − black in stored units, to turn the normalised figures back into raw numbers.
    pub range: f32,
    /// Median level per colour (red, green, blue) above the file's black level (its true black offset).
    pub offset: [f32; 3],
    /// Read noise sigma per colour.
    pub noise: [f32; 3],
    /// Sigma of the row means and of the column means (green samples): horizontal and vertical banding.
    pub row_noise: f32,
    pub column_noise: f32,
    /// Hot and stuck pixels: above `offset + max(10 sigma, 0.004)` of their colour, in the part of the active area
    /// the correction reaches (3 pixels in from its edge: `defects::correct` leaves the margin alone, so a pixel
    /// there would be listed and never repaired). Stuck from the clip level up, hot below it.
    pub hot: Vec<Defect>,
}

fn std_dev(v: &[f32]) -> f32 {
    if v.len() < 2 {
        return 0.0;
    }
    let m = v.iter().sum::<f32>() / v.len() as f32;
    (v.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / (v.len() - 1) as f32).sqrt()
}

/// The strides of the grid [`is_dark`] reads: about [`DARK_PROBES`] samples over `area`, at strides coprime to the CFA's
/// period (`period` columns × rows), so that every column parity and every phase of the pattern is visited whatever
/// the frame's size. (A single linear stride shares a factor with the width on common sensor sizes and sees one column
/// parity, or one colour, only.)
fn probe_strides(area: crate::Rect, period: (usize, usize)) -> (usize, usize) {
    let samples = area.width.saturating_mul(area.height);
    // the smallest whole stride whose square-grid count does not exceed the budget
    let mut base = 1usize;
    while base.saturating_mul(base).saturating_mul(DARK_PROBES) < samples {
        base += 1;
    }
    (coprime_stride(base, period.0.max(1)), coprime_stride(base, period.1.max(1)))
}

/// Whether `raw` looks like a dark frame: its typical sample sits at the black level and almost nothing is lit.
/// Every sample of a pixel is judged (a linear raw with three samples a pixel must be dark in each channel: a frame lit in
/// one channel only is not a dark frame).
pub fn is_dark(raw: &RawImage) -> bool {
    View::new(raw).is_some_and(|view| looks_dark(&view))
}

fn looks_dark(view: &View) -> bool {
    let a = view.area;
    let period = view.cfa_period();
    let (sx, sy) = probe_strides(a, period);
    let mut channels: Vec<Vec<f32>> = vec![Vec::new(); view.cpp];
    for y in (a.y..a.y + a.height).step_by(sy) {
        for x in (a.x..a.x + a.width).step_by(sx) {
            for (s, v) in channels.iter_mut().enumerate() {
                v.push(view.val(x, y, s));
            }
        }
    }
    // (a CFA mosaic is one channel of every colour's photosites; three-sample data is three channels)
    !channels.is_empty()
        && channels.iter_mut().all(|v| {
            if v.is_empty() {
                return false;
            }
            v.sort_by(f32::total_cmp);
            let q = |p: f64| v.get(((v.len() - 1) as f64 * p) as usize).copied().unwrap_or(1.0);
            q(0.5) < DARK_MEDIAN_BELOW && q(0.99) < DARK_P99_BELOW
        })
}

/// Measure a dark frame. `Err` when the data can't be read or the frame isn't dark ([`is_dark`]).
pub fn analyze(raw: &RawImage) -> Result<DarkFrame, String> {
    let view = View::new(raw).ok_or("the raw data is too small or damaged")?;
    if !looks_dark(&view) {
        return Err("not a dark frame: shoot with the lens cap on (and the viewfinder covered)".into());
    }
    let a = view.area;
    // per colour: robust level and sigma from two rows in eight (both rows of a Bayer pair)
    let mut per: [Vec<f32>; 3] = Default::default();
    let (mut rows, mut cols) = (Vec::new(), vec![(0.0f64, 0usize); a.width]);
    for y in (a.y..a.y + a.height).filter(|y| y % 8 < 2) {
        let (mut sum, mut n) = (0.0f64, 0usize);
        for x in a.x..a.x + a.width {
            for s in 0..view.cpp {
                let c = view.colour(x, y, s);
                let v = view.val(x, y, s);
                if let Some(p) = per.get_mut(c) {
                    p.push(v);
                }
                if c == 1 {
                    sum += f64::from(v);
                    n += 1;
                    if let Some(col) = cols.get_mut(x - a.x) {
                        col.0 += f64::from(v);
                        col.1 += 1;
                    }
                }
            }
        }
        if n > 0 {
            rows.push((sum / n as f64) as f32);
        }
    }
    let mut offset = [0.0f32; 3];
    let mut noise = [0.0f32; 3];
    for (c, p) in per.iter_mut().enumerate() {
        // (the upper-middle median and 1.4826 x MAD: see `crate::robust`; nothing sampled reads 0)
        let (m, s) = median_and_mad_sigma(p).unwrap_or((0.0, 0.0));
        offset[c] = m;
        noise[c] = s;
    }
    let cols: Vec<f32> = cols.iter().filter(|c| c.1 > 0).map(|c| (c.0 / c.1 as f64) as f32).collect();
    let mut hot = Vec::new();
    // (only where `defects::correct` reaches: a pixel in its margin would be recorded and never repaired)
    let inner = view.inner_area();
    for y in inner.y..inner.y + inner.height {
        for x in inner.x..inner.x + inner.width {
            for s in 0..view.cpp {
                let c = view.colour(x, y, s);
                let v = view.val(x, y, s);
                let (o, n) = (offset.get(c).copied().unwrap_or(0.0), noise.get(c).copied().unwrap_or(0.0));
                if v > o + (HOT_SIGMAS * n).max(MIN_LIT_EXCESS) {
                    let kind = if v >= CLIP { DefectKind::Stuck } else { DefectKind::Hot };
                    hot.push(Defect { x: x as u32, y: y as u32, s: s as u8, kind, level: v - o });
                    if hot.len() > MAX_HOT {
                        return Err(format!("more than {MAX_HOT} lit pixels: not a dark frame"));
                    }
                }
            }
        }
    }
    hot.sort_by(|p, q| q.level.total_cmp(&p.level));
    let m = &raw.metadata;
    Ok(DarkFrame {
        version: FORMAT_VERSION,
        make: m.make.clone(),
        model: m.model.clone(),
        serial: m.serial_number.clone().filter(|s| !s.trim().is_empty()),
        sensor: [raw.width, raw.height],
        active: [a.x, a.y, a.width, a.height],
        cfa: raw.cfa.as_ref().map(|c| c.name()),
        iso: m.iso,
        exposure: m.exposure_time,
        captured: m.capture_time.map(|t| t.to_iso()),
        range: view.scale.first().map_or(1.0, |s| 1.0 / s),
        offset,
        noise,
        row_noise: std_dev(&rows),
        column_noise: std_dev(&cols),
        hot,
    })
}

#[cfg(test)]
mod tests;
