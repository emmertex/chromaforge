//! Band-by-band filter execution over interleaved RGB `f32` buffers.

use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::manifest::ENCODING_PARAM;
use crate::runtime::{Deadline, Filter, Limits, guarded_run};
use crate::{Error, Result};

const CH: usize = 3;
/// `pc_filter` format: depth 32, colour mode 3 (RGB).
const FORMAT_RGB32: u32 = 32 | (3 << 16);
pub const MAX_MERGE: usize = 1024;
pub const MAX_MERGE_BYTES: usize = 16 * 1024 * 1024;

fn is_false(b: &bool) -> bool {
    !*b
}

/// Source decode provenance (`_image.source`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageSource {
    pub origin: String,
    #[serde(rename = "bitsPerSample")]
    pub bits_per_sample: u8,
    #[serde(default, skip_serializing_if = "is_false")]
    pub float: bool,
}

/// Buffer placement in the full image, plus draft and source provenance.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FrameInfo {
    pub x: u32,
    pub y: u32,
    pub full_w: u32,
    pub full_h: u32,
    pub draft: bool,
    pub draft_scale: Option<f32>,
    pub native_canvas_w: Option<u32>,
    pub native_canvas_h: Option<u32>,
    pub source: Option<ImageSource>,
}

impl FrameInfo {
    pub fn whole(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            full_w: width,
            full_h: height,
            draft: false,
            draft_scale: None,
            native_canvas_w: None,
            native_canvas_h: None,
            source: None,
        }
    }
}

/// The `_image` metadata object passed to `pc_filter` and `pc_analyze`.
#[allow(clippy::too_many_arguments)]
fn build_image_meta(
    x: i64,
    y: i64,
    width: usize,
    height: usize,
    overlap: usize,
    canvas_w: u32,
    canvas_h: u32,
    frame: &FrameInfo,
) -> serde_json::Map<String, Value> {
    let mut img_meta = serde_json::Map::new();
    img_meta.insert("x".into(), json!(x));
    img_meta.insert("y".into(), json!(y));
    img_meta.insert("width".into(), json!(width));
    img_meta.insert("height".into(), json!(height));
    img_meta.insert("overlap".into(), json!(overlap));
    img_meta.insert("canvasWidth".into(), json!(canvas_w));
    img_meta.insert("canvasHeight".into(), json!(canvas_h));
    img_meta.insert("mode".into(), json!("rgb"));
    img_meta.insert("depth".into(), json!(32));
    img_meta.insert("alpha".into(), json!(false));
    img_meta.insert("channels".into(), json!(CH));
    img_meta.insert("draft".into(), json!(frame.draft));
    if frame.draft {
        if let Some(scale) = frame.draft_scale.filter(|s| s.is_finite() && *s > 0.0) {
            img_meta.insert("draftScale".into(), json!(scale));
        }
        if let Some(nw) = frame.native_canvas_w {
            img_meta.insert("nativeCanvasWidth".into(), json!(nw));
        }
        if let Some(nh) = frame.native_canvas_h {
            img_meta.insert("nativeCanvasHeight".into(), json!(nh));
        }
    }
    if let Some(src) = &frame.source
        && let Ok(v) = serde_json::to_value(src)
    {
        img_meta.insert("source".into(), v);
    }
    img_meta
}

/// A band of output pixels: `[x0, x1) × [y0, y1)` in buffer coordinates.
#[derive(Clone, Copy, Debug)]
struct Band {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

/// Reads `band` grown by `ov`, repeating the buffer's edge pixels outside it.
fn read_padded(img: &[f32], w: usize, h: usize, b: Band, ov: usize) -> Vec<f32> {
    let (iw, ih) = (b.x1 - b.x0 + 2 * ov, b.y1 - b.y0 + 2 * ov);
    let mut out = vec![0.0f32; iw * ih * CH];
    for row in 0..ih {
        let sy = (b.y0 + row).saturating_sub(ov).min(h.saturating_sub(1));
        for col in 0..iw {
            let sx = (b.x0 + col).saturating_sub(ov).min(w.saturating_sub(1));
            let s = (sy * w + sx) * CH;
            let d = (row * iw + col) * CH;
            if let (Some(dst), Some(src)) = (out.get_mut(d..d + CH), img.get(s..s + CH)) {
                dst.copy_from_slice(src);
            }
        }
    }
    out
}

/// The most pixels a band may ever hold: half the memory cap (the module needs room of its own).
fn band_max_px(limits: &Limits) -> usize {
    limits.max_memory_bytes / 2 / (CH * 4)
}

/// How many pixels one padded band may hold: [`Limits::band_bytes`], raised for a wide overlap `ov` to a
/// square whose own pixels are twice the overlap on a side (less would leave nearly all the work in the
/// margins), and never more than half the memory cap (the module needs room of its own).
fn band_budget_px(limits: &Limits, ov: usize) -> usize {
    let room = limits.max_memory_bytes / 2;
    let side = ov.saturating_mul(4);
    let wide = side.saturating_mul(side).saturating_mul(CH * 4);
    limits.band_bytes.max(wide).min(room) / (CH * 4)
}

/// Splits `w × h` into bands whose padded input fits `budget_px` pixels: full-width rows, or with
/// `tiles` (and an overlap) near-square tiles, evened out so none is a sliver.
///
/// A rows filter may rely on seeing whole rows, so it gets them wherever one padded row band fits the
/// budget. Such a band is made tall enough to keep twice the overlap of its own, up to `max_px`: that
/// is under twice the budget, and without it nearly all the work is in the margins. Where even one row
/// band does not fit (a very wide image or overlap), the image is cut across too.
fn plan_bands(w: usize, h: usize, ov: usize, budget_px: usize, max_px: usize, tiles: bool) -> Result<Vec<Band>> {
    let too_big = || Error::Limit("memory budget (a band does not fit in the filter's memory)".into());
    let tall = 1 + 2 * ov;
    // the widest square band that fits
    let side = budget_px.isqrt().saturating_sub(2 * ov);
    // the height of its own a band should keep
    let own = (2 * ov).min(h).max(1);
    let want = own + 2 * ov;
    let rows = !(tiles && ov > 0);
    if rows && (w + 2 * ov).saturating_mul(tall) <= budget_px {
        let fits = (budget_px / (w + 2 * ov)).saturating_sub(2 * ov);
        let taller = if (w + 2 * ov).saturating_mul(want) <= max_px { own } else { 1 };
        let bh = fits.max(taller).clamp(1, h);
        return Ok((0..h).step_by(bh).map(|y0| Band { x0: 0, y0, x1: w, y1: (y0 + bh).min(h) }).collect());
    }
    let mut bw = if (w + 2 * ov).saturating_mul(want) <= budget_px { w } else { (budget_px / want).saturating_sub(2 * ov).max(side).clamp(1, w) };
    if tiles && ov > 0 {
        // widest square tile that fits, then the fewest columns, shared evenly
        let cols = w.div_ceil(side.clamp(1, w));
        bw = bw.min(w.div_ceil(cols));
    }
    if (bw + 2 * ov).saturating_mul(tall) > budget_px {
        return Err(too_big());
    }
    let mut bh = (budget_px / (bw + 2 * ov)).saturating_sub(2 * ov).clamp(1, h);
    if tiles && ov > 0 {
        bh = h.div_ceil(h.div_ceil(bh));
    }
    let mut bands = Vec::new();
    for y0 in (0..h).step_by(bh) {
        for x0 in (0..w).step_by(bw) {
            bands.push(Band { x0, y0, x1: (x0 + bw).min(w), y1: (y0 + bh).min(h) });
        }
    }
    Ok(bands)
}

impl Filter {
    /// Runs the filter in place on `img`, interleaved linear RGB `f32` (`width × height`, 3 channels).
    /// `params` are resolved against the manifest; `frame` places the buffer in the full image.
    ///
    /// The buffer is cut into bands of about [`crate::Limits::band_bytes`], each padded by the
    /// manifest's `overlap` (edge pixels repeated) and run in a fresh instance, in parallel on native
    /// and serially on wasm32. Non-finite output samples keep their original value; `cancel` stops the
    /// run with [`Error::Cancelled`], and on any error `img` is left unchanged.
    pub fn apply_rgb(&self, img: &mut [f32], width: u32, height: u32, frame: FrameInfo, params: &Value, cancel: &AtomicBool) -> Result<()> {
        self.apply_rgb_until(img, width, height, frame, params, &[cancel])
    }

    /// [`Self::apply_rgb`], stopped with [`Error::Cancelled`] when any of `cancel` is set.
    pub fn apply_rgb_until(&self, img: &mut [f32], width: u32, height: u32, frame: FrameInfo, params: &Value, cancel: &[&AtomicBool]) -> Result<()> {
        let resolved = self.host_params(params)?;
        let (w, h) = (width as usize, height as usize);
        let samples = w.checked_mul(h).and_then(|n| n.checked_mul(CH)).ok_or_else(|| Error::Params("image size overflows".into()))?;
        if img.len() != samples {
            return Err(Error::Params(format!("buffer has {} samples, expected {width}×{height}×3 = {samples}", img.len())));
        }
        if samples == 0 {
            return Ok(());
        }
        let ov = self.manifest().overlap as usize;
        let budget_px = band_budget_px(self.limits(), ov);
        let tiles = self.manifest().bands == crate::Bands::Tiles;
        let bands = plan_bands(w, h, ov, budget_px, band_max_px(self.limits()), tiles)?;
        let deadline = Deadline::new(self.limits(), cancel);
        let base = Value::Object(resolved);
        let src: &[f32] = img;
        let run = |b: &Band| {
            let r = self.run_band(src, w, h, *b, ov, &frame, &base, &deadline);
            if let Err(error) = &r {
                deadline.abort(error.clone());
            }
            r
        };
        #[cfg(not(target_arch = "wasm32"))]
        let results: Vec<Result<Vec<f32>>> = {
            use rayon::prelude::*;
            bands.par_iter().map(run).collect()
        };
        #[cfg(target_arch = "wasm32")]
        let results: Vec<Result<Vec<f32>>> = bands.iter().map(run).collect();
        let mut outs = Vec::with_capacity(results.len());
        for r in results {
            outs.push(r?);
        }
        deadline.check()?;
        for (b, data) in bands.iter().zip(outs) {
            let bw = b.x1 - b.x0;
            for (row, y) in (b.y0..b.y1).enumerate() {
                let d = (y * w + b.x0) * CH;
                if let (Some(dst), Some(s)) = (img.get_mut(d..d + bw * CH), data.get(row * bw * CH..(row + 1) * bw * CH)) {
                    dst.copy_from_slice(s);
                }
            }
        }
        Ok(())
    }

    /// `params` resolved against the manifest, plus the host's own keys: `encoding` (`"linear"` /
    /// `"srgb"`) and keys starting with `_` (e.g. `_analysis`; `_image` is set per band).
    fn host_params(&self, params: &Value) -> Result<serde_json::Map<String, Value>> {
        let mut resolved = self.manifest().resolve_params(params)?;
        if let Value::Object(given) = params {
            for (k, v) in given {
                if (k == ENCODING_PARAM || k.starts_with('_')) && k != "_image" {
                    resolved.insert(k.clone(), v.clone());
                }
            }
        }
        Ok(resolved)
    }

    /// Runs the module's optional `pc_analyze` once on the whole `img` (`f32` RGB, typically a
    /// downsampled frame) with `params` as [`Self::apply_rgb`] passes them; `None` when nothing is
    /// measured. An error when the module has no `pc_analyze` ([`Self::has_analyze`]).
    pub fn analyze_rgb(&self, img: &[f32], width: u32, height: u32, params: &Value, cancel: &AtomicBool) -> Result<Option<Value>> {
        self.analyze_rgb_with_source(img, width, height, None, params, cancel)
    }

    /// [`Self::analyze_rgb`], with `_image.source` when `source` is `Some`.
    pub fn analyze_rgb_with_source(
        &self,
        img: &[f32],
        width: u32,
        height: u32,
        source: Option<&ImageSource>,
        params: &Value,
        cancel: &AtomicBool,
    ) -> Result<Option<Value>> {
        let mut base = self.host_params(params)?;
        let (w, h) = (width as usize, height as usize);
        let samples = w.checked_mul(h).and_then(|n| n.checked_mul(CH)).ok_or_else(|| Error::Params("image size overflows".into()))?;
        if img.len() != samples || samples == 0 {
            return Err(Error::Params(format!("buffer has {} samples, expected {width}×{height}×3", img.len())));
        }
        let mut frame = FrameInfo::whole(width, height);
        frame.source = source.cloned();
        base.insert("_image".into(), Value::Object(build_image_meta(0, 0, w, h, 0, width, height, &frame)));
        let pbytes = serde_json::to_vec(&Value::Object(base)).map_err(|e| Error::Params(e.to_string()))?;
        let cancels = [cancel];
        let deadline = Deadline::new(self.limits(), &cancels);
        guarded_run(|| self.analyze_buffer(img, width, height, CH as u32, FORMAT_RGB32, &pbytes, &deadline))
    }

    /// Runs the module's optional `pc_merge` on `analyses` (what its `pc_analyze` measured on several
    /// photos, e.g. a roll of film) and returns the one measurement it makes (`None`: nothing). An
    /// error when the module has no `pc_merge` ([`Self::has_merge`]), or the list is empty or longer
    /// than [`MAX_MERGE`].
    pub fn merge_analyses(&self, analyses: &[Value], params: &Value, cancel: &AtomicBool) -> Result<Option<Value>> {
        if analyses.is_empty() || analyses.len() > MAX_MERGE {
            return Err(Error::Params(format!("`pc_merge` takes 1..={MAX_MERGE} measurements, not {}", analyses.len())));
        }
        let base = self.host_params(params)?;
        let text = serde_json::to_vec(&Value::Array(analyses.to_vec())).map_err(|e| Error::Params(e.to_string()))?;
        if text.len() > MAX_MERGE_BYTES {
            return Err(Error::Params(format!("the measurements are {} bytes (limit {MAX_MERGE_BYTES})", text.len())));
        }
        let pbytes = serde_json::to_vec(&Value::Object(base)).map_err(|e| Error::Params(e.to_string()))?;
        let cancels = [cancel];
        let deadline = Deadline::new(self.limits(), &cancels);
        let count = u32::try_from(analyses.len()).map_err(|_| Error::Params("too many measurements".into()))?;
        guarded_run(|| self.merge_buffer(&text, count, &pbytes, &deadline))
    }

    #[allow(clippy::too_many_arguments)]
    fn run_band(
        &self,
        img: &[f32],
        w: usize,
        h: usize,
        b: Band,
        ov: usize,
        frame: &FrameInfo,
        base: &Value,
        deadline: &Deadline<'_>,
    ) -> Result<Vec<f32>> {
        // Cancellation and earlier failures are checked between bands.
        deadline.check()?;
        let mut data = read_padded(img, w, h, b, ov);
        let orig = data.clone();
        let (iw, ih) = (b.x1 - b.x0 + 2 * ov, b.y1 - b.y0 + 2 * ov);
        let mut params = base.clone();
        if let Value::Object(m) = &mut params {
            let x = i64::from(frame.x) + b.x0 as i64 - ov as i64;
            let y = i64::from(frame.y) + b.y0 as i64 - ov as i64;
            m.insert("_image".into(), Value::Object(build_image_meta(x, y, iw, ih, ov, frame.full_w, frame.full_h, frame)));
        }
        let pbytes = serde_json::to_vec(&params).map_err(|e| Error::Params(e.to_string()))?;
        let (iw32, ih32) = (u32::try_from(iw), u32::try_from(ih));
        let (Ok(iw32), Ok(ih32)) = (iw32, ih32) else {
            return Err(Error::Limit("band size".into()));
        };
        guarded_run(|| self.filter_buffer(&mut data, iw32, ih32, CH as u32, FORMAT_RGB32, &pbytes, deadline))?;
        // Keep the band (drop the overlap margins); non-finite samples keep the original.
        let bw = b.x1 - b.x0;
        let mut out = Vec::with_capacity(bw * (b.y1 - b.y0) * CH);
        for row in 0..(b.y1 - b.y0) {
            let s = ((row + ov) * iw + ov) * CH;
            for i in s..s + bw * CH {
                let o = orig.get(i).copied().unwrap_or(0.0);
                let v = data.get(i).copied().unwrap_or(o);
                out.push(if v.is_finite() { v } else { o });
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_cover_the_image_exactly_once() {
        let cases = [
            (100, 80, 0, 1000),
            (7, 300, 3, 200),
            (1, 1, 0, 10),
            (5000, 3, 2, 600),
            (2624, 3936, 16, 349_525),
            (601, 37, 5, 900),
            (6000, 90, 28, 349_525),
            (900, 700, 64, 65_536),
            (50, 3, 40, 9000),
        ];
        for ((w, h, ov, budget), tiles) in cases.into_iter().flat_map(|c| [(c, false), (c, true)]) {
            let bands = plan_bands(w, h, ov, budget, 2 * budget, tiles).unwrap();
            let mut seen = vec![0u8; w * h];
            for b in &bands {
                assert!((b.x1 - b.x0 + 2 * ov) * (b.y1 - b.y0 + 2 * ov) <= 2 * budget);
                for y in b.y0..b.y1 {
                    for x in b.x0..b.x1 {
                        seen[y * w + x] += 1;
                    }
                }
            }
            assert!(seen.iter().all(|c| *c == 1));
        }
        assert!(plan_bands(10, 10, 50, 100, 200, false).is_err());
        assert!(plan_bands(10, 10, 50, 100, 200, true).is_err());
    }

    /// The pixels the filter is given (overlap margins included) for each pixel of the image it keeps.
    fn work_ratio(w: usize, h: usize, ov: usize, tiles: bool) -> f64 {
        let limits = Limits::default();
        let bands = plan_bands(w, h, ov, band_budget_px(&limits, ov), band_max_px(&limits), tiles).unwrap();
        let padded: usize = bands.iter().map(|b| (b.x1 - b.x0 + 2 * ov) * (b.y1 - b.y0 + 2 * ov)).sum();
        padded as f64 / (w * h) as f64
    }

    #[test]
    fn a_wide_overlap_raises_the_band_only_within_the_memory_cap() {
        let limits = Limits::default();
        let base = limits.band_bytes / 12;
        for ov in [0, 1, 16, 64, 147] {
            assert_eq!(band_budget_px(&limits, ov), base, "overlap {ov} fits the usual band");
        }
        assert_eq!(band_budget_px(&limits, 256), 1024 * 1024);
        let small = Limits { max_memory_bytes: 1 << 20, ..Limits::default() };
        assert_eq!(band_budget_px(&small, 256), (1 << 19) / 12, "half the memory cap");
        assert_eq!(band_budget_px(&small, usize::MAX), (1 << 19) / 12);
    }

    #[test]
    fn a_wide_overlap_does_not_multiply_the_work() {
        // full-width rows left 1 px of each 57 px band to keep at overlap 28 on a 6000 px wide photo
        for ov in [28, 64, 128, 256] {
            for (w, h) in [(6000, 4000), (4000, 6000), (8256, 5504), (100_000, 600)] {
                for tiles in [false, true] {
                    let r = work_ratio(w, h, ov, tiles);
                    assert!(r <= 6.0, "{w}x{h} overlap {ov} tiles {tiles}: {r:.1}x the image");
                }
            }
        }
    }

    #[test]
    fn a_rows_filter_is_given_whole_rows_at_usual_photo_sizes() {
        let limits = Limits::default();
        let (budget, max) = (band_budget_px(&limits, 0), band_max_px(&limits));
        for (w, h, ov) in [(6000, 4000, 16), (6000, 4000, 28), (8256, 5504, 16), (4000, 6000, 28)] {
            let bands = plan_bands(w, h, ov, band_budget_px(&limits, ov), max, false).unwrap();
            assert!(bands.iter().all(|b| b.x0 == 0 && b.x1 == w), "{w}x{h} overlap {ov} is cut across");
            assert!(bands.iter().all(|b| (w + 2 * ov) * (b.y1 - b.y0 + 2 * ov) <= 2 * budget));
            assert!(work_ratio(w, h, ov, false) <= 3.0, "{w}x{h} overlap {ov}");
        }
        // a taller band never goes past the memory cap: thin whole rows instead
        let tight = plan_bands(6000, 4000, 28, budget, budget, false).unwrap();
        assert!(tight.iter().all(|b| b.x1 == 6000 && 6056 * (b.y1 - b.y0 + 56) <= budget));
    }

    #[test]
    fn tiles_repeat_less_of_the_image_than_rows() {
        // a 35 mm scan at 4000 dpi, in a 4 MiB band, with a 16 px overlap
        let (w, h, ov, budget) = (3936, 2624, 16, 349_525);
        let padded = |tiles| {
            plan_bands(w, h, ov, budget, 2 * budget, tiles).unwrap().iter().map(|b| (b.x1 - b.x0 + 2 * ov) * (b.y1 - b.y0 + 2 * ov)).sum::<usize>()
        };
        let (rows, tiles) = (padded(false), padded(true));
        assert!(tiles * 10 < rows * 9, "tiles {tiles} vs rows {rows}");
        let shape = plan_bands(w, h, ov, budget, 2 * budget, true).unwrap();
        assert!(shape.iter().all(|b| (b.x1 - b.x0).abs_diff(b.y1 - b.y0) * 4 < b.x1 - b.x0), "near-square tiles");
        // without an overlap there is nothing to save: rows as before
        let flat = |tiles| plan_bands(w, h, 0, budget, 2 * budget, tiles).unwrap().iter().map(|b| (b.x0, b.y0, b.x1, b.y1)).collect::<Vec<_>>();
        assert_eq!(flat(true), flat(false));
    }
}
