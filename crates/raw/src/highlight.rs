//! Clip-aware highlight handling on demosaiced camera RGB (before white balance, white level = 1.0).
//!
//! - [`clip_neutral`]: white-balance-aware clipping so that sensor-clipped areas render neutral instead of
//!   magenta/cyan (each channel limited to the smallest white-balanced clip level).
//! - [`reconstruct`] / [`reconstruct_with`]: where only some channels are clipped, rebuild them from the
//!   unclipped channels using the chromaticity of reliable unclipped content nearby (bright, away from edges and
//!   from the clipped pixels themselves; diffused into the clipped region coarse to fine) unless both the pixel's
//!   own channels and the clipped surface's colour just below its clip (the rim) contradict it. Where there is none
//!   within reach, the rim's colour stands in as far as the pixel's own channels agree with it, else neutral. Right
//!   past the rim, the rim's colour carries on. Fully clipped pixels become neutral at the brightest plausible
//!   level; partly clipped ones fade into it on their way from the first channel clipping to the last, pale ones
//!   from the start.
//! - [`reconstruct_masked`]: the same for a binned image, whose clipped channels a mask tells (block means with a
//!   clipped sample among them).
//! - [`reconstruct_mode`]: the photo's choice of method ([`Mode`]): the above, or one of two ported from darktable,
//!   inpaint opposed (`opposed`) and guided Laplacian (`laplacian`). The three modes (and [`clip_neutral`]) start
//!   from the same checked inputs and the same rule for which channels are clipped (`prepare`, `Prepared`), so a
//!   broken white balance, clip level or mask means the same thing in each.
//!
//! Why the care: the white-balance gains push clipped channels apart (green clips first, red and blue keep
//! rising), so whatever colour the rebuilt pixels carry is hidden at Neutral only by the tone map's roll-off to
//! white. Any darkening (Highlights, negative Exposure or Whites) brings it out. Three things used to leak colour
//! in: the chromaticity of whatever unclipped pixel happened to be nearest (dark foliage, purple and green
//! fringes along branches, pixels demosaiced from clipped neighbours); a colour model that does not render the
//! camera's white-balanced neutral as neutral (a look fitted to the camera's JPEG, a camera profile); and, in a
//! pale partly clipped sky, the colour of another reliable surface (bright foliage) and the sky's own faint
//! colour, which darkening and a camera profile turned teal.

use lcc_raster::{Rgb32f, smoothstep};
use rayon::prelude::*;

mod laplacian;
mod opposed;

/// How clipped highlights are rebuilt (the photo's `sensor.highlightMode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// [`reconstruct_with`]: chromaticity of reliable content nearby, diffused coarse to fine; where there is none,
    /// the colour just below the clip (the rim) as far as the pixel's own channels agree with it, else neutral.
    #[default]
    Rebuild,
    /// Inpaint opposed (darktable): a clipped channel from the mean of the two others plus the colour offset of the
    /// unclipped content around the clipped areas. Fast; good on small and large highlights alike.
    Opposed,
    /// Guided Laplacian (darktable): multi-scale wavelet inpainting guided by the channel with the most detail.
    /// Slowest; carries texture and colour gradients into larger clipped areas. It works on full-size buffers (about
    /// 80 bytes a pixel): a picture too large for that (past the budget of `laplacian`, or when the memory is
    /// not there) is rebuilt with [`Mode::Rebuild`] instead, never aborted on.
    Laplacian,
}

impl Mode {
    /// The mode of a `sensor.highlightMode` control value: 0 Rebuild, 1 Opposed, 2 Laplacian (rounded; anything
    /// else, NaN included, is Rebuild).
    pub fn from_control(v: f64) -> Mode {
        let r = v.round();
        if r == 1.0 {
            Mode::Opposed
        } else if r == 2.0 {
            Mode::Laplacian
        } else {
            Mode::Rebuild
        }
    }
}

/// Reconstruct with `mode`: [`reconstruct_with`] (or [`reconstruct_masked`] given a `mask`) for [`Mode::Rebuild`],
/// the ported methods for the others, with the same arguments and the same count returned: the number of pixels
/// with at least one clipped channel (a sample at or above `clip`, or a channel the `mask` marks), whichever the
/// mode. The count is 0, and `img` untouched, when there is nothing to do: no pixels, no clipped channel, or a `clip`
/// that is not finite and above 0. A multiplier of `wb` that is not finite and above 0 counts as 1, a `white` that
/// cannot be a colour model's white as the camera's neutral, a `mask` of another length than `img` as none.
pub fn reconstruct_mode(img: &mut Rgb32f, wb: [f32; 3], clip: f32, white: [f32; 3], mode: Mode, mask: Option<&[u8]>) -> usize {
    reconstruct_within(img, wb, clip, white, mode, mask, laplacian::MAX_WORKING_BYTES)
}

/// [`reconstruct_mode`] with the memory `budget` (bytes of working buffers) the Laplacian may use, so that its
/// fallback to [`Mode::Rebuild`] can be tried without a picture of that size.
fn reconstruct_within(img: &mut Rgb32f, wb: [f32; 3], clip: f32, white: [f32; 3], mode: Mode, mask: Option<&[u8]>, budget: usize) -> usize {
    let Some(prep) = prepare(img, wb, clip, white, mask) else { return 0 };
    let ported = match mode {
        Mode::Rebuild => None,
        Mode::Opposed => opposed::reconstruct(img, &prep),
        Mode::Laplacian => laplacian::reconstruct(img, &prep, budget),
    };
    // a ported mode that could not get its working memory leaves the picture alone and hands over to the default
    ported.unwrap_or_else(|| rebuild_clipped(img, &prep))
}

/// What every mode starts from: the inputs made safe once, and the one rule of which channels are clipped, so that
/// the modes cannot drift apart on either. Built by [`prepare`].
pub(super) struct Prepared<'a> {
    /// The white-balance multipliers, each finite and above 0.
    pub wb: [f32; 3],
    /// The clip level, finite and above 0.
    pub clip: f32,
    /// The colour model's white ([`sane_white`]).
    pub white: [f32; 3],
    /// Per pixel, bits [`CLIPPED_R`], [`CLIPPED_G`], [`CLIPPED_B`]; of the length of the image.
    mask: Option<&'a [u8]>,
}

impl Prepared<'_> {
    /// Which channels of pixel `i` (values `p`) are clipped: at or above the clip level by value (the clip level
    /// itself counts), or marked in the mask.
    #[inline]
    pub fn clipped(&self, i: usize, p: &[f32; 3]) -> [bool; 3] {
        let m = self.mask.and_then(|m| m.get(i)).copied().unwrap_or(0);
        let v = by_value(p, self.clip);
        [v[0] || m & CLIPPED_R != 0, v[1] || m & CLIPPED_G != 0, v[2] || m & CLIPPED_B != 0]
    }

    /// Whether any channel of a pixel is clipped (the pixels [`reconstruct_mode`] counts).
    #[inline]
    pub fn any(flags: [bool; 3]) -> bool {
        flags.iter().any(|&c| c)
    }

    /// The number of pixels of `img` with a clipped channel.
    fn count(&self, img: &Rgb32f) -> usize {
        img.data.par_iter().enumerate().filter(|(i, p)| Self::any(self.clipped(*i, p))).count()
    }

    /// The clipped channels of every pixel of `img`, or `None` when the buffer can't be had.
    pub fn flags(&self, img: &Rgb32f) -> Option<Vec<[bool; 3]>> {
        let mut flags = lcc_raster::try_vec(img.data.len(), [false; 3], img.width, img.height).ok()?;
        flags.par_iter_mut().zip(img.data.par_iter()).enumerate().for_each(|(i, (f, p))| *f = self.clipped(i, p));
        Some(flags)
    }
}

/// White-balance multipliers made safe: one that is not finite and above 0 counts as 1.
fn sane_wb(wb: [f32; 3]) -> [f32; 3] {
    wb.map(|m| if m.is_finite() && m > 0.0 { m } else { 1.0 })
}

/// A clip level that means something: finite and above 0.
fn valid_clip(clip: f32) -> bool {
    clip.is_finite() && clip > 0.0
}

/// The checked inputs of a reconstruction, or `None` when there is nothing to reconstruct: an image without pixels,
/// or a `clip` that is not finite and above 0. A `mask` of another length than the image is dropped (clipping is
/// then told by the values alone).
fn prepare<'a>(img: &Rgb32f, wb: [f32; 3], clip: f32, white: [f32; 3], mask: Option<&'a [u8]>) -> Option<Prepared<'a>> {
    if img.width == 0 || img.height == 0 || img.data.is_empty() || !valid_clip(clip) {
        return None;
    }
    let mask = mask.filter(|m| m.len() == img.data.len());
    Some(Prepared { wb: sane_wb(wb), clip, white: sane_white(white), mask })
}

/// `white` when it is a plausible colour model's white (finite, within 1/16..16 of the camera's neutral), else the
/// camera's neutral.
fn sane_white(white: [f32; 3]) -> [f32; 3] {
    let plausible = white.iter().all(|v| v.is_finite() && (1.0 / 16.0..=16.0).contains(v));
    if plausible { white } else { [1.0; 3] }
}

/// Clip every channel of `wb ⊙ img` at `min_c(wb_c) · clip` — i.e. at the lowest channel's clip level after WB —
/// then divide the multipliers back out. `clip` is the sensor clip in normalised units (≈ 1.0). A multiplier that
/// is not finite and above 0 counts as 1; a `clip` that is not finite and above 0 leaves `img` as it is. A sample
/// that is not a number reads as black (as the demosaic and `normalized()` read one), and so does minus infinity (one
/// that is, or a finite negative one whose product with its multiplier overflows); plus infinity is above the clip
/// level like any sample past it, and is clipped to it.
pub fn clip_neutral(img: &mut Rgb32f, wb: [f32; 3], clip: f32) {
    if !valid_clip(clip) {
        return;
    }
    let wb = sane_wb(wb);
    let limit = wb.iter().cloned().fold(f32::MAX, f32::min) * clip;
    if !limit.is_finite() {
        return;
    }
    for p in &mut img.data {
        for c in 0..3 {
            let x = p[c] * wb[c];
            // (`f32::min` returns the other number for a NaN: it would come out as the clip level)
            p[c] = if x.is_nan() {
                0.0
            } else {
                // (what is not finite here is minus infinity: `x` is at most `limit`, and the multiplier is positive and finite)
                let v = x.min(limit) / wb[c];
                if v.is_finite() { v } else { 0.0 }
            };
        }
    }
}

/// Unclipped pixels lend their chromaticity in proportion to how close they come to clipping (their largest
/// channel, relative to the clip level): from nothing below `SOURCE_LO` to fully above `SOURCE_HI`. Dark content
/// (foliage, branches, buildings against a clipped sky) says nothing about the sky's colour.
const SOURCE_LO: f32 = 0.25;
const SOURCE_HI: f32 = 0.6;
/// Sources on a strong edge (a 3 × 3 half-resolution neighbour brighter or darker by this many stops) are
/// left out, fading from `EDGE_LO` to `EDGE_HI`: edge pixels mix two surfaces and carry lens fringes.
const EDGE_LO: f32 = 0.15;
const EDGE_HI: f32 = 0.4;
/// Source cells within this many half-resolution cells of a clipped pixel are left out: their channels were
/// demosaiced partly from clipped samples. (At least 1: the same neighbourhood tells which cells clipped
/// pixels sample.)
const MARGIN: usize = 1;
/// Weight of the coarser estimate against a cell's own sources when the pyramid is pushed back down (in units
/// of source density: a cell half covered by full-weight sources counts 0.5).
const PRIOR: f32 = 0.01;
/// The rebuilt colour fades to neutral where reliable content covers less than `SUPPORT` of the surroundings at
/// every scale up to `REACH` of the long edge (so previews and exports agree), gradually, as the coverage of the
/// widest one falls: a clipped sky between bare branches is better white than the colour of a river far away.
const REACH: f32 = 1.0 / 4.0;
const SUPPORT: f32 = 0.05;
/// An unclipped channel above `FLOOR_LO` of its clip level counts more and more as the clip floor it is about to
/// become (see [`reconstruct_with`]).
const FLOOR_LO: f32 = 0.75;
/// A clipped pixel takes its estimated colour (reliable colour around, or the neutral guess) only as far as it is
/// brighter (or otherwise unlike) the unclipped pixels nearest its clip: the "rim", unclipped pixels above `RIM_LO`
/// of the clip level, weighted towards the clip, the clipped surface's own colour just below it. Up to `NEAR_RIM`
/// stops past the rim (the rim is an average, a little below the clip) it is rebuilt with the rim's colour, and
/// over the next `DEPTH` stops it goes over to the estimate, so a surface runs into clipping without a step
/// whatever its colour and whatever lent the estimate; well past it, or where the rim is another surface (its
/// colour differs; a clipped channel differs by at least as much as it lies above the rim's), the estimate applies.
const RIM_LO: f32 = 0.85;
const NEAR_RIM: f32 = 0.03;
const DEPTH: f32 = 0.2;
/// Reliable colour counts less and less as both the pixel's own channels (see [`contradiction`]) and the rim's
/// colour contradict it, by `AGREE.0` to `AGREE.1` stops: it is another surface's, like bright foliage below a pale
/// sky, whose green would turn the sky teal. (Either alone can be wrong: a pixel's own channels are noisy and
/// can't speak for the channels that clipped, and the rim can be another surface, like a white window frame
/// around a bright view.)
const AGREE: (f32, f32) = (0.15, 0.4);
/// On the way from the first channel clipping to the last, a partly clipped pixel's brightness goes over to the
/// clipped neutral's in the second half, and so does the colour of a strongly coloured one (saturation relative to
/// the white above `PALE.1`). A pale one's colour (below `PALE.0`) goes over from the start: the few per cent of
/// colour left in a pale sky once a channel clipped is as much the estimate's error as the sky's, and darkening
/// shows it.
const PALE: (f32, f32) = (0.2, 0.4);

/// One level of a pyramid, `w × h` cells of `N - 1` values and a weight. Pulled: per cell the weighted sums of
/// the values and the weight, as densities (per pixel of the cell). Pushed: the estimated values, and still the
/// weight. The chromaticity pyramid holds red and blue chromaticity, the rim pyramid white-balanced RGB.
struct Level<const N: usize> {
    w: usize,
    h: usize,
    cells: Vec<[f32; N]>,
}

/// Bilinear sample of a level at the centre of pixel `(x, y)` of a grid `scale` times finer.
#[inline]
fn sample<const N: usize>(l: &Level<N>, scale: f32, x: usize, y: usize) -> [f32; N] {
    bilinear(&l.cells, l.w, l.h, (x as f32 + 0.5) / scale - 0.5, (y as f32 + 0.5) / scale - 0.5)
}

/// Bilinear sample of a `w × h` grid of cells (row-major) at the continuous cell coordinates `(fx, fy)`, where a
/// cell's centre is at its integer coordinates; outside the grid the nearest edge cell counts. The one sampler of
/// the highlight modes ([`Level`] pyramids here, the Laplacian's enlargement), so that they agree at the edges. An
/// empty grid samples as zero.
#[inline]
pub(super) fn bilinear<const N: usize>(cells: &[[f32; N]], w: usize, h: usize, fx: f32, fy: f32) -> [f32; N] {
    let fx = fx.clamp(0.0, w.saturating_sub(1) as f32);
    let fy = fy.clamp(0.0, h.saturating_sub(1) as f32);
    let (x0, y0) = (fx.floor() as usize, fy.floor() as usize);
    let (x1, y1) = ((x0 + 1).min(w.saturating_sub(1)), (y0 + 1).min(h.saturating_sub(1)));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let g = |xx: usize, yy: usize| cells.get(yy * w + xx).copied().unwrap_or([0.0; N]);
    let (a, b, c, d) = (g(x0, y0), g(x1, y0), g(x0, y1), g(x1, y1));
    std::array::from_fn(|k| {
        let top = a[k] + (b[k] - a[k]) * tx;
        let bot = c[k] + (d[k] - c[k]) * tx;
        top + (bot - top) * ty
    })
}

/// The half-resolution source level of `img`: every `2 × 2` block's source-weighted chromaticity sums, with
/// blocks near clipped pixels or on strong edges left out. Also returns, per cell, whether a clipped pixel lies
/// in its row within [`MARGIN`] cells (the vertical half of that test is left to the readers).
fn sources(img: &Rgb32f, prep: &Prepared) -> (Level<3>, Vec<bool>) {
    let (wb, clip) = (prep.wb, prep.clip);
    let (w, h) = (img.width, img.height);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    // per cell: [red sum, blue sum, weight] densities, luminance, whether it holds a clipped pixel
    let mut cells = vec![[0f32; 3]; cw * ch];
    let mut lum = vec![0f32; cw * ch];
    let mut near = vec![false; cw * ch];
    cells.par_chunks_mut(cw).zip(lum.par_chunks_mut(cw)).zip(near.par_chunks_mut(cw)).enumerate().for_each(|(y, ((crow, lrow), nrow))| {
        let mut touched = vec![false; cw];
        let row = |r: usize| img.data.get(r * w..(r + 1) * w).unwrap_or(&[]);
        let (r0, r1) = (row(2 * y), row(2 * y + 1));
        let lo = SOURCE_LO * clip;
        for x in 0..cw {
            let (mut a, mut sum, mut n, mut hit) = ([0f32; 3], 0f32, 0usize, false);
            let span = 2 * x..(2 * x + 2).min(w);
            let (i0, i1) = (2 * y * w + 2 * x, (2 * y + 1) * w + 2 * x);
            let pixels = r0.get(span.clone()).unwrap_or(&[]).iter().zip(i0..).chain(r1.get(span).unwrap_or(&[]).iter().zip(i1..));
            for (p, i) in pixels {
                let q = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
                let s = q[0].max(0.0) + q[1].max(0.0) + q[2].max(0.0);
                sum += s;
                n += 1;
                let top = p[0].max(p[1]).max(p[2]);
                if Prepared::any(prep.clipped(i, p)) {
                    hit = true;
                    continue;
                }
                if top > lo && s > 1e-4 {
                    let b = smoothstep(SOURCE_LO, SOURCE_HI, top / clip) / s;
                    a[0] += b * q[0].max(0.0);
                    a[1] += b * q[2].max(0.0);
                    a[2] += b * s;
                }
            }
            let k = 1.0 / n.max(1) as f32;
            crow[x] = a.map(|v| v * k);
            lrow[x] = (sum * k).max(1e-6);
            touched[x] = hit;
        }
        for (x, nr) in nrow.iter_mut().enumerate() {
            *nr = touched.get(x.saturating_sub(MARGIN)..=(x + MARGIN).min(cw - 1)).is_some_and(|t| t.iter().any(|&t| t));
        }
    });
    // leave out cells near clipped pixels and on strong edges (luminance ratios to the neighbours)
    let (lum, near_ref) = (&lum, &near);
    let (edge_lo, edge_hi) = (EDGE_LO.exp2(), EDGE_HI.exp2());
    cells.par_chunks_mut(cw).enumerate().for_each(|(y, row)| {
        let (ya, yb) = (y.saturating_sub(MARGIN), (y + MARGIN).min(ch - 1));
        let (ea, eb) = (y.saturating_sub(1), (y + 1).min(ch - 1));
        for (x, cell) in row.iter_mut().enumerate() {
            if cell[2] <= 0.0 {
                continue;
            }
            if (ya..=yb).any(|yy| near_ref.get(yy * cw + x).copied().unwrap_or(false)) {
                *cell = [0.0; 3];
                continue;
            }
            let l = lum.get(y * cw + x).copied().unwrap_or(1.0);
            let (xa, xb) = (x.saturating_sub(1), (x + 1).min(cw - 1));
            let (mut lo, mut hi) = (l, l);
            for yy in ea..=eb {
                for &v in lum.get(yy * cw + xa..=yy * cw + xb).unwrap_or(&[]) {
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
            let keep = 1.0 - smoothstep(edge_lo, edge_hi, (hi / l).max(l / lo));
            *cell = cell.map(|v| v * keep);
        }
    });
    (Level { w: cw, h: ch, cells }, near)
}

/// The quarter-resolution rim level of `img`: every `4 × 4` block's white-balanced RGB of its unclipped pixels
/// above [`RIM_LO`] of the clip level, weighted (steeply) towards the clip, as densities. Pixels next to clipped
/// ones (`margin`, by half-resolution cell) are left out, like the colour sources: they were demosaiced partly from
/// clipped samples, and lens fringes along clipped content would pass for its colour.
fn rim(img: &Rgb32f, prep: &Prepared, margin: &(dyn Fn(usize, usize) -> bool + Sync)) -> Level<4> {
    let (wb, clip) = (prep.wb, prep.clip);
    let (w, h) = (img.width, img.height);
    let (cw, ch) = (w.div_ceil(4), h.div_ceil(4));
    let mut cells = vec![[0f32; 4]; cw * ch];
    cells.par_chunks_mut(cw).enumerate().for_each(|(y, row)| {
        for (x, cell) in row.iter_mut().enumerate() {
            let (mut a, mut n) = ([0f32; 4], 0usize);
            for sy in 4 * y..(4 * y + 4).min(h) {
                for (i, p) in img.data.get(sy * w + 4 * x..sy * w + (4 * x + 4).min(w)).unwrap_or(&[]).iter().enumerate() {
                    n += 1;
                    let top = p[0].max(p[1]).max(p[2]) / clip;
                    // (a sample that is not a number is no rim)
                    if !(RIM_LO..1.0).contains(&top)
                        || !p.iter().all(|v| v.is_finite())
                        || margin((4 * x + i) / 2, sy / 2)
                        || Prepared::any(prep.clipped(sy * w + 4 * x + i, p))
                    {
                        continue;
                    }
                    let k = ((top - RIM_LO) / (1.0 - RIM_LO)).powi(4);
                    for c in 0..3 {
                        a[c] += k * p[c] * wb[c];
                    }
                    a[3] += k;
                }
            }
            *cell = a.map(|v| v / n.max(1) as f32);
        }
    });
    Level { w: cw, h: ch, cells }
}

/// The next coarser level: each `2 × 2` block's mean densities.
fn pull<const N: usize>(l: &Level<N>) -> Level<N> {
    let (w, h) = (l.w.div_ceil(2), l.h.div_ceil(2));
    let mut cells = vec![[0f32; N]; w * h];
    cells.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, cell) in row.iter_mut().enumerate() {
            let (mut s, mut n) = ([0f32; N], 0usize);
            for (sx, sy) in [(2 * x, 2 * y), (2 * x + 1, 2 * y), (2 * x, 2 * y + 1), (2 * x + 1, 2 * y + 1)] {
                if let Some(c) = (sx < l.w && sy < l.h).then(|| l.cells.get(sy * l.w + sx)).flatten() {
                    for k in 0..N {
                        s[k] += c[k];
                    }
                    n += 1;
                }
            }
            *cell = s.map(|v| v / n.max(1) as f32);
        }
    });
    Level { w, h, cells }
}

/// The estimated values of the cells of `levels[0]` that `needed` marks (all of them when `None`), and of every
/// cell of the coarser levels: each level's own sources blended with the next coarser estimate. The top level is
/// its own sources' weighted mean (normalised: however sparse they are in a large empty picture, the empty part
/// never pulls the estimate anywhere), and `empty` (at zero weight) when it has none at all.
fn push<const N: usize>(levels: &mut [Level<N>], empty: [f32; N], needed: Option<&(dyn Fn(usize, usize) -> bool + Sync)>) {
    let estimate = |cell: [f32; N], prior: [f32; N]| -> [f32; N] {
        let weight = cell[N - 1];
        let d = weight + PRIOR;
        std::array::from_fn(|k| if k + 1 == N { weight } else { (cell[k] + PRIOR * prior[k]) / d })
    };
    let Some(last) = levels.last_mut() else { return };
    last.cells.iter_mut().for_each(|c| {
        let weight = c[N - 1];
        *c = if weight > 0.0 { std::array::from_fn(|k| if k + 1 == N { weight } else { c[k] / weight }) } else { empty };
    });
    for i in (0..levels.len().saturating_sub(1)).rev() {
        let (fine, coarse) = levels.split_at_mut(i + 1);
        let (Some(fine), Some(coarse)) = (fine.last_mut(), coarse.first()) else { continue };
        let w = fine.w;
        let needed = needed.filter(|_| i == 0);
        fine.cells.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for (x, cell) in row.iter_mut().enumerate() {
                if needed.is_some_and(|f| !f(x, y)) {
                    continue;
                }
                *cell = estimate(*cell, sample(coarse, 2.0, x, y));
            }
        });
    }
}

/// How many stops two chromaticities differ by in any channel ratio.
fn unlike(a: [f32; 3], b: [f32; 3]) -> f32 {
    let ratio = |i: usize, j: usize| (a[i].max(1e-6) * b[j].max(1e-6)) / (a[j].max(1e-6) * b[i].max(1e-6));
    [(0, 1), (0, 2), (1, 2)].iter().map(|&(i, j)| ratio(i, j).log2().abs()).fold(0.0f32, f32::max)
}

/// How far channel `c` of a pixel (sensor values `p`, clipped channels `cl`) only bounds its true value from below:
/// fully once clipped, and increasingly from `FLOOR_LO` of the clip on, so that nothing compared with it jumps where
/// it clips.
fn bound(p: [f32; 3], cl: [bool; 3], clip: f32, c: usize) -> f32 {
    if cl[c] { 1.0 } else { smoothstep(FLOOR_LO, 1.0, p[c] / clip) }
}

/// How many stops the channels of a partly clipped pixel (sensor values `p`, white-balanced `q`, clipped channels
/// `cl`) contradict chromaticity `r`: how far the levels they imply spread, where a clipped channel's only bounds the
/// level from below (see [`bound`]). 0 for the pixel's own colour, whatever its level.
fn contradiction(p: [f32; 3], q: [f32; 3], cl: [bool; 3], r: [f32; 3], clip: f32) -> f32 {
    let (mut lo, mut hi) = (f32::INFINITY, 0f32);
    for c in 0..3 {
        let level = q[c] / r[c].max(1e-3);
        hi = hi.max(level);
        let w = bound(p, cl, clip, c);
        if r[c] > 1e-3 && w < 1.0 {
            lo = lo.min(level / (1.0 - w));
        }
    }
    if hi > 0.0 && lo > 0.0 && lo.is_finite() { (hi / lo).log2().max(0.0) } else { 0.0 }
}

/// The white-balanced colour of a partly clipped pixel (sensor values `p`, white-balanced `q`, clipped channels
/// `cl`) whose colour is estimated at chromaticity `r`: clipped channels rebuilt, unclipped ones kept. `None`
/// when no unclipped channel can tell the level.
fn rebuild(p: [f32; 3], q: [f32; 3], cl: [bool; 3], r: [f32; 3], clip: f32, max_level: f32) -> Option<[f32; 3]> {
    // The white-balanced channel sum the unclipped channels imply: their mean, except that a channel about to clip
    // counts more and more as the floor it is about to become (continuous with the neighbours where it has).
    let (mut sum, mut near_clip, mut k) = (0f32, 0f32, 0usize);
    for c in 0..3 {
        if !cl[c] && r[c] > 1e-3 {
            let s = q[c] / r[c];
            sum += s;
            near_clip = near_clip.max(s * smoothstep(FLOOR_LO, 1.0, p[c] / clip));
            k += 1;
        }
    }
    if k == 0 {
        return None;
    }
    // Two clipped channels must not be left at their clip levels: those differ by the white-balance gains (green
    // clips first), and the pair would show as magenta or red. They keep the estimate's ratio instead, at the level
    // that lifts each to its clip (no channel above the clipped neutral), and so does a channel about to clip (the
    // same floor, so nothing jumps where it clips).
    let floor = (0..3).filter(|&c| cl[c]).map(|c| q[c] / r[c].max(1e-3)).fold(0.0f32, f32::max);
    let top = r[0].max(r[1]).max(r[2]).max(1e-3);
    let sum = (sum / k as f32).max(near_clip.max(floor).min(max_level / top));
    Some(std::array::from_fn(|c| if cl[c] { q[c].max(sum * r[c]) } else { q[c] }))
}

/// Reconstruct partially clipped channels, with a neutral that is neutral in camera RGB. See
/// [`reconstruct_with`].
pub fn reconstruct(img: &mut Rgb32f, wb: [f32; 3], clip: f32) -> usize {
    reconstruct_with(img, wb, clip, [1.0; 3])
}

/// Reconstruct partially clipped channels. `clip` is the sensor clip level in normalised units (use slightly
/// below 1.0, e.g. 0.99), `wb` the white-balance multipliers that will be applied afterwards, `white` the
/// white-balanced camera RGB that the colour model applied afterwards renders neutral (`[1, 1, 1]` for a model
/// that maps the white-balanced neutral to neutral), scaled to the brightness that `[1, 1, 1]` renders at.
/// Fully clipped pixels become `white` times the brightest plausible level; partly clipped ones take the
/// chromaticity of reliable unclipped content nearby, and failing that the rim's colour as far as the pixel's own
/// channels agree with it, else that of `white`.
/// Returns the number of pixels that had at least one clipped channel; the others are left exactly as they were.
/// Inputs that cannot be used are made safe as in [`reconstruct_mode`] (which this is, for [`Mode::Rebuild`]
/// without a mask).
pub fn reconstruct_with(img: &mut Rgb32f, wb: [f32; 3], clip: f32, white: [f32; 3]) -> usize {
    reconstruct_mode(img, wb, clip, white, Mode::Rebuild, None)
}

/// Bits of a [`reconstruct_masked`] mask entry: which channels of the pixel had a clipped sample.
pub const CLIPPED_R: u8 = 1;
pub const CLIPPED_G: u8 = 2;
pub const CLIPPED_B: u8 = 4;

/// [`reconstruct_with`] for a binned image ([`crate::RawImage::develop_binned_masked`]): its values are block
/// means, and `mask` (one entry per pixel, bits [`CLIPPED_R`], [`CLIPPED_G`], [`CLIPPED_B`]) says which colours
/// had a clipped sample in the block. Those channels count as clipped with their mean as the lower bound of their
/// true value, so one clipped specular sample among many unclipped ones neither escapes reconstruction nor
/// (as the block's maximum would) lifts the channel to the clip level, which reads as a coloured speckle (#548).
/// The other modes of [`reconstruct_mode`] read a mask the same way. A mask of the wrong length is ignored
/// (clipping is then told by the values alone).
pub fn reconstruct_masked(img: &mut Rgb32f, wb: [f32; 3], clip: f32, white: [f32; 3], mask: &[u8]) -> usize {
    reconstruct_mode(img, wb, clip, white, Mode::Rebuild, Some(mask))
}

#[inline]
fn by_value(p: &[f32; 3], clip: f32) -> [bool; 3] {
    [p[0] >= clip, p[1] >= clip, p[2] >= clip]
}

/// [`Mode::Rebuild`] on prepared inputs.
fn rebuild_clipped(img: &mut Rgb32f, prep: &Prepared) -> usize {
    let (w, h) = (img.width, img.height);
    let count = prep.count(img);
    if count == 0 {
        return 0;
    }
    let (wb, clip, white) = (prep.wb, prep.clip, prep.white);
    let total = white[0] + white[1] + white[2];
    let neutral = [white[0] / total, white[1] / total, white[2] / total];
    // A clipped pixel is never a source, so its chromaticity is always the bilinear sample of the
    // half-resolution estimate: the pyramid starts there, straight from the image.
    let (first, near) = sources(img, prep);
    let mut levels = vec![first];
    while let Some(l) = levels.last().filter(|l| l.w > 1 || l.h > 1) {
        let next = pull(l);
        levels.push(next);
    }
    // a clipped pixel samples the cells within one of its own, which are within one of a clipped cell
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let needed = |x: usize, y: usize| (y.saturating_sub(1)..=(y + 1).min(ch - 1)).any(|yy| near.get(yy * cw + x).copied().unwrap_or(false));
    push(&mut levels, [neutral[0], neutral[2], 0.0], Some(&needed));
    // How much reliable content lies around each needed cell: its density at any scale up to [`REACH`] (level
    // i's cells span 2^i cells of level 0). Near reliable content some fine level is dense with it; far from it
    // only the widest one may still hold a little, and the trust fades with that. Kept in the third entry of the
    // level 0 estimates, which clipped pixels sample with their colour.
    let reach = REACH * w.max(h) as f32 / 2.0;
    let widest = (0..levels.len()).find(|&i| (1u64 << i.min(62)) as f32 >= reach).unwrap_or(levels.len().saturating_sub(1));
    if let Some((first, coarser)) = levels.split_first_mut() {
        let support: Vec<(&Level<3>, f32)> = coarser.iter().take(widest).enumerate().map(|(i, l)| (l, (1u64 << (i + 1).min(62)) as f32)).collect();
        let fw = first.w;
        first.cells.par_chunks_mut(fw).enumerate().for_each(|(y, row)| {
            for (x, cell) in row.iter_mut().enumerate() {
                if !needed(x, y) {
                    continue;
                }
                let mut t = 0f32;
                for &(l, scale) in &support {
                    t = t.max(smoothstep(0.0, SUPPORT, sample(l, scale, x, y)[2]));
                    if t >= 1.0 {
                        break;
                    }
                }
                cell[2] = t;
            }
        });
    }
    let Some(field) = levels.first() else { return count };
    // the rim (level 0 of its pyramid holds the estimate), if there is one anywhere at all
    let rims = {
        let mut levels = vec![rim(img, prep, &needed)];
        while let Some(l) = levels.last().filter(|l| l.w > 1 || l.h > 1) {
            let next = pull(l);
            levels.push(next);
        }
        push(&mut levels, [0.0; 4], None);
        Some(levels).filter(|levels| levels.last().is_some_and(|top| top.cells.iter().any(|c| c[3] > 0.0)))
    };
    let rim_field = rims.as_ref().and_then(|l| l.first());
    let max_level = wb.iter().cloned().fold(0.0f32, f32::max) * clip;
    img.data.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
        for (x, px) in row.iter_mut().enumerate() {
            let p = *px;
            let cl = prep.clipped(y * w + x, &p);
            if !Prepared::any(cl) {
                continue;
            }
            // a sample that is not a number (it may be flagged only by the mask) is taken at the clip level
            let p = p.map(|v| if v.is_finite() { v } else { clip });
            let q = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
            // rebuilt with the colour of the reliable content around, and with neutral, blended by how much of it
            // there is and how well the pixel agrees with it (blending the results, not the colours, keeps the
            // estimate consistent with the pixel's own unclipped channels all the way)
            let e = sample(field, 2.0, x, y);
            let borrowed = [e[0], 1.0 - e[0] - e[1], e[1]];
            let edge = rim_field.map(|rim| sample(rim, 4.0, x, y));
            let mut trust = e[2].clamp(0.0, 1.0);
            if trust > 0.0 {
                let mut off = contradiction(p, q, cl, borrowed, clip);
                if off > AGREE.0 {
                    off = off.min(edge.map_or(0.0, |edge| {
                        let s = edge[0] + edge[1] + edge[2];
                        if s > 1e-6 { unlike([edge[0] / s, edge[1] / s, edge[2] / s], borrowed) } else { 0.0 }
                    }));
                }
                trust *= 1.0 - smoothstep(AGREE.0, AGREE.1, off);
            }
            // either applies only as far as the pixel lies past the rim nearest its clip (in any channel); nearer, the
            // pixel is rebuilt with the rim's colour
            let at_rim = edge.and_then(|edge| {
                // stops between pixel and rim in each channel; a clipped channel's true value lies at least as far
                // above the rim's as its clip, and no further below (see [`bound`])
                let ratio = (0..3)
                    .map(|c| {
                        let (a, b) = (q[c].max(1e-12), edge[c].max(1e-12));
                        if a >= b {
                            return a / b;
                        }
                        match bound(p, cl, clip, c) {
                            w if w <= 0.0 => b / a,
                            w if w >= 1.0 => 1.0,
                            w => (b / a).powf(1.0 - w),
                        }
                    })
                    .fold(1.0f32, f32::max);
                let past = ratio.log2().min(64.0);
                let k = smoothstep(NEAR_RIM, NEAR_RIM + DEPTH, past);
                let s = edge[0] + edge[1] + edge[2];
                (k < 1.0 && s > 1e-6).then(|| rebuild(p, q, cl, [edge[0] / s, edge[1] / s, edge[2] / s], clip, max_level)).flatten().map(|a| (a, k))
            });
            let past_rim = |b: [f32; 3]| -> [f32; 3] {
                let Some((a, k)) = at_rim else { return b };
                std::array::from_fn(|c| a[c] + (b[c] - a[c]) * k)
            };
            let local = (trust > 0.0).then(|| rebuild(p, q, cl, borrowed, clip, max_level)).flatten().map(past_rim);
            // Without reliable colour around, the guess is the clipped surface's own colour just below its clip (the
            // rim) as far as the pixel's own channels agree with it, else neutral. Neutral alone turned a large partly
            // clipped blue sky (green and blue clipped, red not) cyan: red is kept, so the neutral estimate can only
            // lift green to blue's level, a hue that is neither the sky's nor white (issue #1487).
            let plain = (trust < 1.0)
                .then(|| {
                    let neutral_guess = rebuild(p, q, cl, neutral, clip, max_level);
                    let own = edge.and_then(|edge| {
                        let s = edge[0] + edge[1] + edge[2];
                        (s > 1e-6).then(|| [edge[0] / s, edge[1] / s, edge[2] / s])
                    });
                    let Some(own) = own else { return neutral_guess };
                    let agree = 1.0 - smoothstep(AGREE.0, AGREE.1, contradiction(p, q, cl, own, clip));
                    match (rebuild(p, q, cl, own, clip, max_level), neutral_guess) {
                        (Some(a), Some(b)) => Some(std::array::from_fn(|c| b[c] + (a[c] - b[c]) * agree)),
                        (a, b) => b.or(a),
                    }
                })
                .flatten()
                .map(past_rim);
            let mut out = match (local, plain) {
                (Some(a), Some(b)) => std::array::from_fn(|c| b[c] + (a[c] - b[c]) * trust),
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => {
                    let v = q.iter().cloned().fold(0.0f32, f32::max).max(max_level);
                    white.map(|c| c * v)
                }
            };
            // Fade into the fully clipped neutral on the way from the first channel clipping (no change: continuous
            // with the unclipped neighbours) to the last one clipping (all of it: continuous with the fully clipped
            // ones). The way is measured in stops: how far the rebuilt clipped channels lie above their clip,
            // against how far the lowest unclipped channel still lies below its own.
            let above = (0..3).filter(|&c| cl[c]).map(|c| (out[c] / q[c].max(1e-9)).max(1.0).log2()).fold(0.0f32, f32::max);
            let lowest = (0..3).filter(|&c| !cl[c]).map(|c| p[c]).fold(f32::MAX, f32::min);
            let below = (clip / lowest.max(1e-6)).log2().max(0.0);
            let way = if above > 0.0 && lowest < clip { above / (above + below) } else { 0.0 };
            // The brightness goes over in the second half of the way, and so does the colour of a strongly coloured
            // pixel; a pale one's goes over from the start ([`PALE`]).
            let u = [out[0] / white[0], out[1] / white[1], out[2] / white[2]];
            let (lo, hi) = (u[0].min(u[1]).min(u[2]), u[0].max(u[1]).max(u[2]));
            let saturation = if hi > 0.0 && hi.is_finite() { 1.0 - lo.max(0.0) / hi } else { 1.0 };
            let start = 0.5 * smoothstep(PALE.0, PALE.1, saturation);
            let (t_level, t_colour) = (smoothstep(0.5, 1.0, way), smoothstep(start, start + 0.5, way));
            if t_colour > 0.0 {
                let level = (out[0] + out[1] + out[2]) / total;
                let full = q.iter().cloned().fold(0.0f32, f32::max).max(max_level);
                let v = level + (full - level) * t_level;
                out = std::array::from_fn(|c| out[c] + (white[c] * v - out[c]) * t_colour);
            }
            *px = std::array::from_fn(|c| {
                let v = out[c] / wb[c];
                if v.is_finite() { v } else { clip }
            });
        }
    });
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Daylight-like multipliers: green clips first, red and blue keep rising.
    const WB: [f32; 3] = [2.5, 1.0, 1.6];

    fn balanced(p: [f32; 3]) -> [f32; 3] {
        [p[0] * WB[0], p[1] * WB[1], p[2] * WB[2]]
    }

    fn sensor(q: [f32; 3]) -> [f32; 3] {
        [q[0] / WB[0], q[1] / WB[1], q[2] / WB[2]].map(|v| v.min(1.0))
    }

    fn chroma(q: [f32; 3]) -> [f32; 3] {
        let s = q[0] + q[1] + q[2];
        q.map(|v| v / s)
    }

    /// A pale blue sky whose green channel clipped, an unclipped strip of the same sky along the top, and a dark
    /// branch with purple fringes on both sides standing in the clipped part (white-balanced sky colour returned).
    fn branch_scene() -> (Rgb32f, [f32; 3]) {
        let sky = [1.10, 1.25, 1.45];
        let img = Rgb32f::from_fn(192, 128, |x, y| {
            sensor(if y < 24 {
                sky.map(|v| v * 0.7)
            } else if (90..100).contains(&x) && y >= 40 {
                [0.06, 0.05, 0.03]
            } else if (x == 89 || x == 100) && y >= 40 {
                [0.75, 0.25, 0.96]
            } else {
                sky
            })
        });
        (img, sky)
    }

    /// How far chromaticity `got` lies off the way from `from` to neutral (largest channel difference to the
    /// nearest point of that way).
    fn off_the_way_to_neutral(got: [f32; 3], from: [f32; 3]) -> f32 {
        let d: [f32; 3] = std::array::from_fn(|c| 1.0 / 3.0 - from[c]);
        let len = d.iter().map(|v| v * v).sum::<f32>();
        let t = if len > 0.0 { ((0..3).map(|c| (got[c] - from[c]) * d[c]).sum::<f32>() / len).clamp(0.0, 1.0) } else { 0.0 };
        (0..3).map(|c| (got[c] - (from[c] + d[c] * t)).abs()).fold(0.0, f32::max)
    }

    /// Issue #523: the clipped sky beside a branch took the colour of the branch's fringes and of the branch
    /// itself (magenta, green), which any darkening of the highlights then showed. Beside the branch it is now the
    /// clipped sky away from it: the sky's colour, on its way to neutral.
    #[test]
    fn fringes_and_dark_branches_do_not_tint_a_clipped_sky() {
        let (mut img, sky) = branch_scene();
        assert!(reconstruct(&mut img, WB, 0.99) > 0);
        let mut worst = 0f32;
        for y in 40..128 {
            let away = chroma(balanced(img.get(30, y)));
            assert!(away == chroma(balanced(img.get(170, y))), "row {y}");
            let off = off_the_way_to_neutral(away, chroma(sky));
            assert!(off < 0.005, "row {y}: the clipped sky {away:?} is not the sky's colour on its way to neutral ({off})");
            for x in [84, 86, 88, 101, 103, 105] {
                let got = chroma(balanced(img.get(x, y)));
                worst = worst.max((0..3).map(|c| (got[c] - away[c]).abs()).fold(0.0, f32::max));
            }
        }
        assert!(worst < 0.01, "clipped sky beside the branch is off the sky away from it by {worst}");
    }

    /// A warm light with red and green clipped: left at their clip levels the pair reads red-magenta (the white
    /// balance multiplies red's clip level by 2.5, green's by 1).
    #[test]
    fn two_clipped_channels_are_not_left_at_their_clip_levels() {
        let light = [3.5, 2.6, 0.8];
        let mut img = Rgb32f::from_fn(64, 64, |x, y| {
            let d = ((x as f32 - 32.0).powi(2) + (y as f32 - 32.0).powi(2)).sqrt();
            if d < 20.0 { sensor(light) } else { [0.02; 3] }
        });
        reconstruct(&mut img, WB, 0.99);
        let q = balanced(img.get(32, 32));
        assert!((q[2] - 0.8).abs() < 0.1, "the unclipped channel is about kept: {q:?}");
        let ratio = q[1] / q[0];
        assert!((0.6..=1.05).contains(&ratio), "green / red {ratio} ({q:?}): not a warm white");
    }

    #[test]
    fn fully_clipped_pixels_follow_the_colour_model_white() {
        let white = [1.03, 0.98, 1.06];
        let mut img = Rgb32f::filled(8, 8, [1.0; 3]);
        img.data[0] = [0.3, 0.6, 0.4];
        reconstruct_with(&mut img, WB, 0.99, white);
        let q = balanced(img.get(4, 4));
        let k = q[1] / white[1];
        assert!((0..3).all(|c| (q[c] - white[c] * k).abs() < 1e-4 * k), "{q:?} is not along {white:?}");
        assert!(k >= 2.5 * 0.99 - 1e-4, "clipped neutral at least as bright as the highest clip level: {k}");
        assert_eq!(img.data[0], [0.3, 0.6, 0.4]);
        // a white that cannot be right falls back to camera neutral, and nothing overflows
        for bad in [[f32::NAN, 1.0, 1.0], [2.5e38, 0.74, 0.74], [1.0, 0.0, 1.0], [40.0, 1.0, 1.0]] {
            let mut img = Rgb32f::filled(4, 4, [1.0; 3]);
            img.data[0] = [1.0, 1.0, 0.5];
            reconstruct_with(&mut img, WB, 0.99, bad);
            let q = balanced(img.get(1, 1));
            assert!((q[0] - q[1]).abs() < 1e-4 && (q[2] - q[1]).abs() < 1e-4, "{bad:?}: {q:?}");
            assert!(img.data.iter().flatten().all(|v| v.is_finite()), "{bad:?}");
        }
    }

    /// Red rises through its clip level across a sky whose green and blue clipped: the rebuilt colour changes
    /// smoothly (no edge where red clips too) and arrives at the clipped neutral.
    #[test]
    fn rebuilt_colour_is_continuous_as_more_channels_clip() {
        let blue = [1.0, 1.3, 1.9];
        let img0 = Rgb32f::from_fn(240, 40, |x, y| {
            if y < 8 {
                return sensor(blue.map(|v| v * 0.5)); // unclipped sky: the source of colour
            }
            let level = 0.6 + 2.2 * x as f32 / 239.0; // red at 0.24 to 1.12 of its clip level
            sensor([level * WB[0] * 0.4, 1.6, 2.0])
        });
        let mut img = img0.clone();
        reconstruct(&mut img, WB, 0.99);
        let row: Vec<[f32; 3]> = (0..240).map(|x| chroma(balanced(img.get(x, 30)))).collect();
        let step = row.windows(2).map(|w| (0..3).map(|c| (w[1][c] - w[0][c]).abs()).fold(0.0, f32::max)).fold(0.0, f32::max);
        assert!(step < 0.01, "largest chromaticity step between neighbours {step}");
        let end = row[239];
        assert!(end.iter().all(|v| (v - 1.0 / 3.0).abs() < 1e-3), "fully clipped end {end:?}");
    }

    /// A smooth pink ramp (`[0.9k, k, 0.8k]`, k from 0.8 to 1.35) whose green clips first, then red, then blue,
    /// in `rows` of a `h`-row picture that is otherwise near black: the rebuilt middle row, and where green first
    /// clips on it.
    fn rebuilt_ramp(rows: std::ops::Range<usize>, h: usize) -> (Vec<[f32; 3]>, usize) {
        let (w, k0, k1) = (1600usize, 0.8f32, 1.35f32);
        let k = |x: usize| k0 + (k1 - k0) * x as f32 / (w - 1) as f32;
        let img0 = Rgb32f::from_fn(w, h, |x, y| if rows.contains(&y) { [0.9 * k(x), k(x), 0.8 * k(x)].map(|v| v.min(1.0)) } else { [0.01; 3] });
        let mut img = img0.clone();
        reconstruct(&mut img, WB, 0.99);
        let y = (rows.start + rows.end) / 2;
        let row: Vec<[f32; 3]> = (0..w).map(|x| balanced(img.get(x, y))).collect();
        (row, (0..w).find(|&x| img0.get(x, y)[1] >= 0.99).unwrap_or(0))
    }

    /// No channel changes by more than `at_clip` (relative) where green first clips, nor by 3 % anywhere.
    fn assert_continuous(row: &[[f32; 3]], first: usize, at_clip: f32, case: &str) {
        // across the first clip the colour carries on as it was (the sensor's own colour, not a fade)
        let (a, b) = (row[first - 1], row[first]);
        assert!((0..3).all(|c| (b[c] / a[c] - 1.0).abs() < at_clip), "{case}, first clip: {a:?} then {b:?}");
        let worst = row.windows(2).map(|p| (0..3).map(|c| (p[1][c] / p[0][c] - 1.0).abs()).fold(0.0, f32::max)).fold(0.0, f32::max);
        // (a smooth ramp moves 0.04 % per pixel here; the rebuilt colour turns faster where it leaves the colour of
        // the unclipped part for neutral, but never by a step)
        assert!(worst < 0.03, "{case}: largest relative step between neighbours {worst}");
    }

    /// The rebuilt colour has no step anywhere along the ramp: not where green first clips (the neutral fade starts
    /// from nothing there), nor where red does, nor where the last channel clips (the fade ends at the fully
    /// clipped neutral).
    #[test]
    fn rebuilt_ramp_is_continuous_from_the_first_clip_to_the_last() {
        let (row, first) = rebuilt_ramp(0..32, 32);
        assert_continuous(&row, first, 0.002, "full ramp");
    }

    /// The same ramp as a thin line on near black has no reliable colour around (every pixel of it is on a strong
    /// edge), so its clipped part falls back to the neutral guess. That guess only applies as far as the line runs
    /// past its own unclipped part: no step where it first clips, however thin the line and however much dark
    /// background surrounds it.
    #[test]
    fn thin_line_without_reliable_colour_is_continuous_where_it_clips() {
        for height in [32usize, 512, 1024] {
            for width in [1usize, 4, 16] {
                let top = (height - width) / 2;
                let (row, first) = rebuilt_ramp(top..top + width, height);
                assert_continuous(&row, first, 0.002, &format!("{width} rows of {height}"));
                // and well past the first clip the neutral guess has taken over (green as high as red and blue imply)
                let far = row[1500];
                assert!(far[1] > 0.95 * far[2], "{width} rows of {height}: {far:?}");
            }
        }
    }

    /// Issue #523 (a river photo darkened by Highlights -75): a pale cyan-blue sky (`[1, 1.07, 1.2]` white-balanced)
    /// brightening from left to right through the point where green clips (and later blue), above bright
    /// yellow-green foliage, with thin dark branches standing in its lower half. Its rebuilt colour used to lean
    /// green to teal: the foliage lent its colour to the sky (green rebuilt from it), with a step where green first
    /// clips, and the sky kept its own pale colour where Lightroom shows white.
    #[test]
    fn pale_sky_by_dark_branches_and_foliage_is_not_tinted() {
        let sky = [1.0, 1.07, 1.2];
        let (w, h) = (320usize, 96usize);
        let k = |x: usize| 0.7 * (1.2 * x as f32 / (w - 1) as f32).exp2();
        let branches = [150usize, 200, 250];
        let on_branch = |x: usize| branches.iter().any(|&b| (b.saturating_sub(1)..=b + 2).contains(&x));
        let img0 = Rgb32f::from_fn(w, h, |x, y| {
            sensor(if y >= 72 {
                [0.5, 0.6, 0.22]
            } else if y >= 40 && branches.iter().any(|&b| x == b || x == b + 1) {
                [0.1, 0.09, 0.04]
            } else {
                sky.map(|v| v * k(x))
            })
        });
        let mut img = img0.clone();
        reconstruct(&mut img, WB, 0.99);
        let at = |x: usize, y: usize| chroma(balanced(img.get(x, y)));
        let first = (0..w).find(|&x| img0.get(x, 20)[1] >= 0.99).unwrap_or(0);
        assert!(first > 0 && first < 150);
        let diff = |a: [f32; 3], b: [f32; 3]| (0..3).map(|c| (a[c] - b[c]).abs()).fold(0.0, f32::max);
        for y in [20, 50] {
            // no step where green clips
            let step = diff(at(first - 1, y), at(first, y));
            assert!(step < 0.001, "row {y}: step of {step} where green clips");
            for x in first..w {
                // nothing but the sky's colour on its way to neutral (no green from the foliage)...
                let off = off_the_way_to_neutral(at(x, y), chroma(sky));
                assert!(on_branch(x) || off < 0.005, "row {y}, x {x}: {:?} is off the sky's way to neutral by {off}", at(x, y));
                // ... the same beside the branches as above them ...
                let beside = diff(at(x, y), at(x, 20));
                assert!(on_branch(x) || beside < 0.005, "row {y}, x {x}: {:?} beside a branch, {:?} above", at(x, y), at(x, 20));
            }
            // ... and neutral well before the last channel clips (the sky is 0.7 stops past green's clip there)
            let end = at(w - 1, y);
            assert!(end.iter().all(|v| (v - 1.0 / 3.0).abs() < 0.002), "row {y}: {end:?} at the end");
        }
    }

    #[test]
    fn unclipped_pixels_are_left_exactly() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 40) as f32 / (1u64 << 24) as f32
        };
        for (w, h) in [(1, 1), (3, 1), (7, 5), (64, 48), (129, 77)] {
            let noise: Vec<f32> = (0..w * h).map(|_| rnd()).collect();
            let img = Rgb32f::from_fn(w, h, |x, y| {
                let t = ((x as f32 * 0.21).sin() + (y as f32 * 0.17).cos()) * 0.5;
                let base = [0.5 + 0.4 * t, 0.45 - 0.2 * t, 0.3 + 0.1 * t];
                match noise[y * w + x] {
                    r if r < 0.1 => [1.0; 3],
                    r if r < 0.4 => [1.0, base[1] * 1.6, base[2]],
                    r if r > 0.995 => [0.0, 0.0, 0.00001],
                    _ => base,
                }
            });
            let mut out = img.clone();
            let n = reconstruct_with(&mut out, [2.1, 1.0, 1.6], 0.99, [1.02, 0.99, 1.05]);
            let clipped = img.data.iter().filter(|p| p.iter().any(|&v| v >= 0.99)).count();
            assert_eq!(n, clipped);
            for (a, b) in img.data.iter().zip(&out.data) {
                if a.iter().all(|&v| v < 0.99) {
                    assert_eq!(a, b, "{w}×{h}");
                } else {
                    assert!(b.iter().all(|v| v.is_finite() && *v >= 0.0), "{w}×{h}: {b:?}");
                }
            }
        }
    }

    #[test]
    fn clip_neutral_makes_clipped_white_neutral() {
        let wb = [2.0, 1.0, 1.5];
        let mut img = Rgb32f::filled(2, 1, [1.0, 1.0, 1.0]);
        img.data[1] = [0.2, 0.3, 0.4];
        clip_neutral(&mut img, wb, 1.0);
        let p = img.data[0];
        let q = [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]];
        assert!((q[0] - q[1]).abs() < 1e-6 && (q[1] - q[2]).abs() < 1e-6);
        assert_eq!(img.data[1], [0.2, 0.3, 0.4]);
    }

    #[test]
    fn reconstruct_restores_clipped_channel() {
        // a warm gradient whose red channel clips at its bright end
        let truth = Rgb32f::from_fn(256, 16, |x, _| {
            let v = 0.3 + 1.0 * x as f32 / 255.0;
            [v * 1.0, v * 0.6, v * 0.35]
        });
        let mut img = truth.map(|p| p.map(|v| v.min(1.0)));
        let first = (0..256).find(|&x| img.get(x, 8)[0] >= 0.999).unwrap();
        // near the unclipped gradient (within the reach of its colour) red is rebuilt from it
        let err = |img: &Rgb32f| -> f32 { (first..first + 12).map(|x| (img.get(x, 8)[0] - truth.get(x, 8)[0]).abs()).sum() };
        let before = err(&img);
        let n = reconstruct(&mut img, [1.0, 1.0, 1.0], 0.999);
        assert!(n > 0);
        let after = err(&img);
        assert!(after < before * 0.2, "before {before} after {after}");
        // unclipped pixels untouched
        assert_eq!(img.get(0, 0), truth.get(0, 0));
        assert_eq!(img.get(first - 1, 8), truth.get(first - 1, 8));
    }

    #[test]
    fn fully_clipped_and_no_clipping() {
        let mut img = Rgb32f::filled(4, 4, [1.0; 3]);
        assert_eq!(reconstruct(&mut img, [2.0, 1.0, 1.5], 0.99), 16);
        let p = img.data[0];
        assert!((p[0] * 2.0 - p[1]).abs() < 1e-5 && (p[2] * 1.5 - p[1]).abs() < 1e-5);
        let mut img = Rgb32f::filled(4, 4, [0.5; 3]);
        assert_eq!(reconstruct(&mut img, [2.0, 1.0, 1.5], 0.99), 0);
        let mut empty = Rgb32f::new(0, 0);
        assert_eq!(reconstruct(&mut empty, [1.0; 3], 0.99), 0);
    }

    /// A mask decides which channels are clipped (their values are lower bounds), whatever their values; the
    /// unmarked pixels are left as they were; a mask of another size leaves clipping to the values.
    #[test]
    fn a_mask_marks_the_clipped_channels() {
        let base = Rgb32f::from_fn(32, 32, |x, _| if x >= 16 { [0.2, 0.5, 0.25] } else { [0.5, 0.5, 0.5] });
        let mask: Vec<u8> = (0..32 * 32).map(|i| if i % 32 >= 16 { CLIPPED_R } else { 0 }).collect();
        let mut img = base.clone();
        assert_eq!(reconstruct_masked(&mut img, [1.0; 3], 0.99, [1.0; 3], &mask), 512);
        for (p, b) in img.data.iter().zip(&base.data) {
            assert!(p.iter().all(|v| v.is_finite()), "{p:?}");
            if b[0] == 0.5 {
                assert_eq!(p, b);
            } else {
                // red rebuilt from at least its mean, the others kept
                assert!(p[0] >= 0.2 && p[1] == 0.5 && p[2] == 0.25, "{p:?}");
            }
        }
        // red is rebuilt above its mean, towards the neighbours' neutral (as far as the pixel's own blue agrees)
        assert!(img.get(24, 16)[0] > 0.3, "{:?}", img.get(24, 16));
        // the values alone see nothing clipped here, nor does a mask of another size
        let mut plain = base.clone();
        assert_eq!(reconstruct(&mut plain, [1.0; 3], 0.99), 0);
        assert_eq!(reconstruct_masked(&mut plain, [1.0; 3], 0.99, [1.0; 3], &mask[1..]), 0);
        assert!(plain.data == base.data);
    }

    const PORTED: [Mode; 2] = [Mode::Opposed, Mode::Laplacian];

    /// Hostile sizes and values: empty, one pixel, one row or column, odd sizes; NaN, infinities, negatives, a
    /// mask of the wrong length; and broken multipliers or white. No panic, the clipped pixels come out finite and
    /// not negative, and the count is that of the pixels with a clipped channel.
    #[test]
    fn ported_modes_survive_hostile_input() {
        let vals = [0.2, 1.0, f32::NAN, f32::INFINITY, -3.0, 0.995, f32::NEG_INFINITY, 1e30, 0.0];
        for mode in PORTED {
            for (w, h) in [(0, 0), (0, 5), (1, 1), (1, 7), (7, 1), (2, 3), (5, 5), (13, 4), (40, 3)] {
                for (wb, white) in [(WB, [1.0; 3]), ([0.0, f32::NAN, -1.0], [f32::INFINITY, 0.0, 1.0]), ([1e30, 1.0, 1e-30], [2.0, 1.0, 0.5])] {
                    let img = Rgb32f::from_fn(w, h, |x, y| std::array::from_fn(|c| vals[(x * 3 + y * 5 + c * 7) % vals.len()]));
                    let clipped = img.data.iter().filter(|p| p.iter().any(|&v| v >= 0.99)).count();
                    for mask in [None, Some(vec![CLIPPED_G; img.data.len()]), Some(vec![7u8; 3])] {
                        let mut out = img.clone();
                        let n = reconstruct_mode(&mut out, wb, 0.99, white, mode, mask.as_deref());
                        let marked = mask.as_ref().is_some_and(|m| m.len() == img.data.len());
                        if !marked {
                            assert_eq!(n, clipped, "{mode:?} {w}×{h}");
                        }
                        for (a, b) in img.data.iter().zip(&out.data) {
                            if a.iter().any(|&v| v >= 0.99) || marked {
                                assert!(b.iter().all(|v| v.is_finite() && *v >= 0.0), "{mode:?} {w}×{h}: {a:?} → {b:?}");
                            }
                        }
                    }
                }
            }
            let mut huge = Rgb32f::filled(3000, 1, [1.0; 3]);
            assert_eq!(reconstruct_mode(&mut huge, WB, 0.99, [1.0; 3], mode, None), 3000);
        }
    }

    /// A warm surface lit by a round highlight whose red (then green) channel clips: both ported modes leave the
    /// unclipped pixels alone (the Laplacian blends over two pixels around the clipped ones) and rebuild red closer
    /// to the truth than the clipped values, with the surface's hue carried into the rebuilt rim.
    #[test]
    fn ported_modes_rebuild_a_clipped_highlight_with_its_hue() {
        let (w, h) = (160, 120);
        let colour = [1.0f32, 0.6, 0.35];
        let truth = Rgb32f::from_fn(w, h, |x, y| {
            let d = ((x as f32 - 80.0).powi(2) + (y as f32 - 60.0).powi(2)).sqrt();
            let v = 0.25 + 1.2 * (-d * d / 900.0).exp();
            colour.map(|c| c * v)
        });
        let clipped = truth.map(|p| p.map(|v| v.min(1.0)));
        let is_clipped = |p: &[f32; 3]| p.iter().any(|&v| v >= 0.999);
        let near_clip = |x: usize, y: usize| {
            (y.saturating_sub(2)..=(y + 2).min(h - 1)).any(|yy| (x.saturating_sub(2)..=(x + 2).min(w - 1)).any(|xx| is_clipped(&clipped.get(xx, yy))))
        };
        // the rim: pixels with only red clipped
        let rim: Vec<(usize, usize)> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| clipped.get(x, y)[0] >= 0.999 && clipped.get(x, y)[1] < 0.999)
            .collect();
        assert!(rim.len() > 50);
        let err = |img: &Rgb32f| -> f32 { rim.iter().map(|&(x, y)| (img.get(x, y)[0] - truth.get(x, y)[0]).abs()).sum::<f32>() / rim.len() as f32 };
        for mode in PORTED {
            let mut img = clipped.clone();
            let n = reconstruct_mode(&mut img, [1.0; 3], 0.999, [1.0; 3], mode, None);
            assert_eq!(n, clipped.data.iter().filter(|p| is_clipped(p)).count());
            for y in 0..h {
                for x in 0..w {
                    let untouched = match mode {
                        Mode::Laplacian => !near_clip(x, y),
                        _ => !is_clipped(&clipped.get(x, y)),
                    };
                    if untouched {
                        assert_eq!(img.get(x, y), clipped.get(x, y), "{mode:?} ({x}, {y})");
                    }
                }
            }
            // the opposed mean rebuilds red's level; the Laplacian keeps each pixel's norm and fixes its hue
            let (before, after) = (err(&clipped), err(&img));
            assert!(after < before, "{mode:?}: red error {before} → {after}");
            // hue continuity: the rebuilt rim's red over green moves towards the surface's (1 / 0.6)
            let ratio = |img: &Rgb32f| rim.iter().map(|&(x, y)| img.get(x, y)[0] / img.get(x, y)[1]).sum::<f32>() / rim.len() as f32;
            let (was, now) = (ratio(&clipped), ratio(&img));
            let want = colour[0] / colour[1];
            // (both move it only part of the way on a picture this small: one offset for the whole picture, one
            // wavelet scale)
            assert!((now - want).abs() < (was - want).abs(), "{mode:?}: rim red/green {was} → {now}, surface {want}");
            // clipped channels are never lowered below what was recorded
            for (a, b) in clipped.data.iter().zip(&img.data) {
                for c in 0..3 {
                    if a[c] >= 0.999 {
                        assert!(b[c] >= a[c] - 1e-6, "{mode:?}: {a:?} → {b:?}");
                    }
                }
            }
        }
    }

    /// Fully clipped pixels become the colour model's white, so a blown area stays neutral when darkened (#523).
    #[test]
    fn ported_modes_keep_fully_blown_areas_neutral() {
        let white = [1.05, 1.0, 0.97];
        for mode in PORTED {
            let mut img = Rgb32f::filled(64, 48, [1.0; 3]);
            reconstruct_mode(&mut img, WB, 0.99, white, mode, None);
            let p = img.get(32, 24);
            let q: [f32; 3] = std::array::from_fn(|c| p[c] * WB[c] / white[c]);
            assert!((q[0] - q[1]).abs() < 1e-3 * q[1] && (q[2] - q[1]).abs() < 1e-3 * q[1], "{mode:?}: {p:?}");
        }
    }

    #[test]
    fn mode_from_control_value() {
        assert_eq!(Mode::from_control(0.0), Mode::Rebuild);
        assert_eq!(Mode::from_control(1.2), Mode::Opposed);
        assert_eq!(Mode::from_control(2.0), Mode::Laplacian);
        for v in [f64::NAN, -1.0, 3.0, f64::INFINITY] {
            assert_eq!(Mode::from_control(v), Mode::Rebuild);
        }
    }

    /// Rebuild with or without a mask is exactly the original functions.
    #[test]
    fn rebuild_mode_is_the_default_reconstruction() {
        let base = Rgb32f::from_fn(32, 16, |x, _| [0.5 + x as f32 / 20.0, 0.6, 0.4].map(|v| v.min(1.0)));
        let (mut a, mut b) = (base.clone(), base.clone());
        assert_eq!(reconstruct_mode(&mut a, WB, 0.99, [1.0; 3], Mode::default(), None), reconstruct_with(&mut b, WB, 0.99, [1.0; 3]));
        assert!(a.data == b.data);
    }

    fn hue(q: [f32; 3]) -> f32 {
        let (r, g, b) = (q[0], q[1], q[2]);
        let mx = r.max(g).max(b);
        let mn = r.min(g).min(b);
        let d = mx - mn;
        if d <= 0.0 {
            return f32::NAN;
        }
        let h = if mx == r {
            60.0 * (((g - b) / d) % 6.0)
        } else if mx == g {
            60.0 * ((b - r) / d + 2.0)
        } else {
            60.0 * ((r - g) / d + 4.0)
        };
        if h < 0.0 { h + 360.0 } else { h }
    }

    /// Issue #1487: a blue sky brightening until green and blue clip, red not, with and without an unclipped strip of
    /// the same sky above it. Far from reliable colour the neutral guess kept red and lifted green to blue's level, a
    /// pure cyan (hue 180° where the sky is 220°) that Exposure or Highlights then showed. The rebuilt sky now keeps
    /// the hue of its own colour just below the clip.
    #[test]
    fn partly_clipped_blue_sky_keeps_its_hue() {
        let sky = [0.55f32, 1.0, 1.9];
        let truth = hue(sky);
        for unclipped_rows in [8usize, 0] {
            let (w, h) = (400usize, 200usize);
            let k = |x: usize| 0.4 + 1.8 * x as f32 / (w - 1) as f32;
            let img0 = Rgb32f::from_fn(w, h, |x, y| sensor(sky.map(|v| v * if y < unclipped_rows { 0.5 } else { k(x) })));
            let mut img = img0.clone();
            reconstruct(&mut img, WB, 0.99);
            for x in 0..w {
                let cl = by_value(&img0.get(x, 100), 0.99);
                if !(cl[1] && cl[2] && !cl[0]) {
                    continue;
                }
                let got = hue(balanced(img.get(x, 100)));
                assert!((got - truth).abs() < 3.0, "{unclipped_rows} unclipped rows, x {x}: hue {got} where the sky's is {truth}");
            }
        }
    }

    const MODES: [Mode; 3] = [Mode::Rebuild, Mode::Opposed, Mode::Laplacian];

    /// The `f32` just below / above `v` (positive `v`).
    fn below(v: f32) -> f32 {
        f32::from_bits(v.to_bits() - 1)
    }
    fn above(v: f32) -> f32 {
        f32::from_bits(v.to_bits() + 1)
    }

    /// A sample is clipped from the clip level itself up (`>=`: the strictness is contract), in every channel and in
    /// every mode (they share the rule), and one just below it is not (F30: `>` survived).
    #[test]
    fn clipping_by_value_starts_at_the_clip_level() {
        for clip in [0.99f32, 0.5, 1.0] {
            for (x, want) in [(below(clip), false), (clip, true), (above(clip), true)] {
                for c in 0..3 {
                    let mut p = [0.2f32; 3];
                    p[c] = x;
                    let mut flags = [false; 3];
                    flags[c] = want;
                    assert_eq!(by_value(&p, clip), flags, "clip {clip}, channel {c}, sample {x}");
                    for mode in MODES {
                        let mut img = Rgb32f::filled(8, 8, [0.2; 3]);
                        img.data[27] = p;
                        let n = reconstruct_mode(&mut img, [1.0; 3], clip, [1.0; 3], mode, None);
                        assert_eq!(n, usize::from(want), "{mode:?}: clip {clip}, channel {c}, sample {x}");
                    }
                }
            }
        }
    }

    #[test]
    fn sane_white_keeps_only_plausible_whites() {
        let (lo, hi) = (1.0f32 / 16.0, 16.0f32);
        for c in 0..3 {
            let cases = [
                (lo, true),
                (below(lo), false),
                (above(lo), true),
                (hi, true),
                (below(hi), true),
                (above(hi), false),
                (0.0, false),
                (-1.0, false),
                (f32::NAN, false),
                (f32::INFINITY, false),
            ];
            for (v, keep) in cases {
                let mut white = [1.0, 1.2, 0.9];
                white[c] = v;
                let got = sane_white(white);
                assert_eq!(got, if keep { white } else { [1.0; 3] }, "channel {c}, {v}");
            }
        }
    }

    /// The control value is rounded half away from zero (`f64::round`): 0.5 is Opposed, 1.5 Laplacian, 2.5 is 3, out of
    /// range.
    #[test]
    fn mode_from_control_rounds_half_away_from_zero() {
        for (v, want) in [
            (0.0, Mode::Rebuild),
            (0.49, Mode::Rebuild),
            (0.5, Mode::Opposed),
            (1.0, Mode::Opposed),
            (1.49, Mode::Opposed),
            (1.5, Mode::Laplacian),
            (2.0, Mode::Laplacian),
            (2.49, Mode::Laplacian),
            (2.5, Mode::Rebuild),
            (-0.49, Mode::Rebuild),
            (-0.5, Mode::Rebuild),
            (-1.0, Mode::Rebuild),
            (f64::NAN, Mode::Rebuild),
            (f64::INFINITY, Mode::Rebuild),
            (f64::NEG_INFINITY, Mode::Rebuild),
        ] {
            assert_eq!(Mode::from_control(v), want, "{v}");
        }
    }

    /// The pixels `reconstruct_mode` must count: a sample at or above `clip` or a channel the mask marks, none for a
    /// `clip` that is not finite and above 0 (a mask of another length is ignored).
    fn expected_count(img: &Rgb32f, clip: f32, mask: Option<&[u8]>) -> usize {
        if !(clip.is_finite() && clip > 0.0) {
            return 0;
        }
        let mask = mask.filter(|m| m.len() == img.data.len());
        img.data.iter().enumerate().filter(|(i, p)| p.iter().any(|&v| v >= clip) || mask.is_some_and(|m| m[*i] & 7 != 0)).count()
    }

    /// Every mode (the default Rebuild included) takes hostile sizes, values, multipliers, whites, clip levels and
    /// masks without a panic, leaves the image alone (and counts 0) for a clip level that is not finite and above 0,
    /// returns the same count (the pixels with a clipped channel, by value or mask), and turns every clipped pixel
    /// into finite numbers.
    #[test]
    fn every_mode_survives_hostile_input_and_counts_alike() {
        let vals = [0.2, 1.0, f32::NAN, f32::INFINITY, -3.0, 0.995, f32::NEG_INFINITY, 1e30, 0.0];
        let wbs = [WB, [0.0, f32::NAN, -1.0], [f32::INFINITY, 1.0, 1.0], [1e30, 1.0, 1e-30], [-2.0, -2.0, -2.0]];
        let clips = [0.99, 0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX, f32::MIN_POSITIVE];
        for mode in MODES {
            for (w, h) in [(0, 0), (0, 5), (1, 1), (1, 7), (7, 1), (2, 3), (5, 5), (13, 4), (40, 3)] {
                let img = Rgb32f::from_fn(w, h, |x, y| std::array::from_fn(|c| vals[(x * 3 + y * 5 + c * 7) % vals.len()]));
                for wb in wbs {
                    for white in [[1.0; 3], [f32::INFINITY, 0.0, 1.0], [2.0, 1.0, 0.5]] {
                        for clip in clips {
                            for mask in [None, Some(vec![CLIPPED_G; img.data.len()]), Some(vec![7u8; 3])] {
                                let mut out = img.clone();
                                let n = reconstruct_mode(&mut out, wb, clip, white, mode, mask.as_deref());
                                let case = format!("{mode:?} {w}x{h} wb {wb:?} white {white:?} clip {clip}");
                                let want = expected_count(&img, clip, mask.as_deref());
                                assert_eq!(n, want, "{case}");
                                let marked = mask.as_ref().filter(|m| m.len() == img.data.len());
                                for (i, (a, b)) in img.data.iter().zip(&out.data).enumerate() {
                                    let flagged = want > 0 && (a.iter().any(|&v| v >= clip) || marked.is_some());
                                    if flagged {
                                        assert!(b.iter().all(|v| v.is_finite()), "{case}: {a:?} -> {b:?}");
                                    } else if want == 0 || mode != Mode::Laplacian {
                                        // (the Laplacian blends into the neighbours of the clipped pixels)
                                        assert!(a.map(f32::to_bits) == b.map(f32::to_bits), "{case}, pixel {i}: {a:?} -> {b:?}");
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// `clip_neutral` with hostile numbers: no panic; a clip level that is not finite and above 0 leaves the image as
    /// it is; otherwise every sample comes out finite, and a broken multiplier counts as 1.
    #[test]
    fn clip_neutral_survives_hostile_input() {
        let vals = [0.2, 1.0, f32::NAN, f32::INFINITY, -3.0, 0.995, f32::NEG_INFINITY, 1e30, -1e30, 0.0];
        let wbs = [WB, [0.0, f32::NAN, -1.0], [f32::INFINITY, 1.0, 1.0], [1e30, 1.0, 1e-30], [1e-30; 3], [f32::MAX; 3]];
        for (w, h) in [(0, 0), (0, 5), (1, 1), (1, 7), (7, 1), (5, 5), (13, 4)] {
            let img = Rgb32f::from_fn(w, h, |x, y| std::array::from_fn(|c| vals[(x * 3 + y * 5 + c * 7) % vals.len()]));
            for wb in wbs {
                for clip in [1.0, 0.99, 0.0, -1.0, f32::NAN, f32::INFINITY, f32::MAX, f32::MIN_POSITIVE] {
                    let mut out = img.clone();
                    clip_neutral(&mut out, wb, clip);
                    let case = format!("{w}x{h} wb {wb:?} clip {clip}");
                    if clip.is_finite() && clip > 0.0 && wb.iter().cloned().fold(f32::MAX, f32::min) * clip < f32::INFINITY {
                        assert!(out.data.iter().flatten().all(|v| v.is_finite()), "{case}");
                    } else if !(clip.is_finite() && clip > 0.0) {
                        assert!(out.data.iter().zip(&img.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "{case}");
                    }
                }
            }
        }
        // a broken multiplier is a multiplier of 1
        let base = Rgb32f::from_fn(4, 2, |x, y| [0.2 + 0.2 * x as f32, 1.0, 0.1 + 0.4 * y as f32]);
        let (mut a, mut b) = (base.clone(), base.clone());
        clip_neutral(&mut a, [0.0, f32::NAN, -1.0], 0.9);
        clip_neutral(&mut b, [1.0; 3], 0.9);
        assert!(a.data == b.data);
        let (mut a, mut b) = (base.clone(), base.clone());
        clip_neutral(&mut a, [2.0, f32::INFINITY, 1.5], 0.9);
        clip_neutral(&mut b, [2.0, 1.0, 1.5], 0.9);
        assert!(a.data == b.data);
    }

    /// F22: a sample that is not finite after the multipliers: not a number and minus infinity read as black, plus infinity
    /// is clipped to the clip level; finite samples are as before (clipped above the lowest channel's clip level, negative ones
    /// left); and it holds for every multiplier, a tiny positive one included. Samples whose product with a multiplier
    /// overflows are the same.
    #[test]
    fn clip_neutral_reads_non_finite_samples_by_their_direction() {
        let clip = 0.9f32;
        for wb in [[1.0f32; 3], WB, [2.0, 1.0, 1.5], [1e-30, 1.0, 1.0]] {
            let limit = wb.iter().cloned().fold(f32::MAX, f32::min) * clip;
            let mut img = Rgb32f::from_fn(6, 1, |x, _| match x {
                0 => [f32::INFINITY, f32::NEG_INFINITY, f32::NAN],
                1 => [f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
                2 => [f32::NEG_INFINITY, f32::NAN, f32::INFINITY],
                3 => [0.2, -0.5, 5.0],
                4 => [1e38, -1e38, 0.0],
                _ => [-3.0e38, 3.0e38, 0.5],
            });
            clip_neutral(&mut img, wb, clip);
            for c in 0..3 {
                let top = limit / wb[c];
                let at = |x: usize| img.get(x, 0)[c];
                // (the first three pixels hold plus infinity, minus infinity and NaN, each once in every channel)
                assert_eq!(at(0), [top, 0.0, 0.0][c], "wb {wb:?} pixel 0 channel {c}");
                assert_eq!(at(1), [0.0, top, 0.0][c], "wb {wb:?} pixel 1 channel {c}");
                assert_eq!(at(2), [0.0, 0.0, top][c], "wb {wb:?} pixel 2 channel {c}");
            }
            assert!(img.data.iter().flatten().all(|v| v.is_finite()), "wb {wb:?}");
            // finite samples: clipped at the lowest clip level, divided back; a negative one stays
            assert!((img.get(3, 0)[0] - 0.2f32.min(limit / wb[0])).abs() < 1e-6, "wb {wb:?}");
            assert!((img.get(3, 0)[1] - -0.5).abs() < 1e-6, "wb {wb:?}");
            assert!((img.get(3, 0)[2] - 5.0f32.min(limit / wb[2])).abs() < 1e-6 * 5.0, "wb {wb:?}");
            assert_eq!(img.get(4, 0)[0], limit / wb[0]);
            assert_eq!(img.get(4, 0)[2], 0.0);
        }
    }

    /// The same count from every mode on the same input, with and without a mask.
    #[test]
    fn every_mode_counts_the_same_pixels() {
        let img = Rgb32f::from_fn(40, 30, |x, y| if (x * 7 + y * 3) % 11 == 0 { [1.0, 0.4, 0.5] } else { [0.5, 0.45, 0.4 + 0.01 * (x % 5) as f32] });
        let mask: Vec<u8> = (0..img.data.len()).map(|i| if i % 17 == 0 { CLIPPED_B } else { 0 }).collect();
        for mask in [None, Some(&mask[..])] {
            let want = expected_count(&img, 0.99, mask);
            assert!(want > 0);
            for mode in MODES {
                let mut out = img.clone();
                assert_eq!(reconstruct_mode(&mut out, WB, 0.99, [1.0; 3], mode, mask), want, "{mode:?}");
            }
        }
    }

    /// A smooth warm scene with a round clipped (by value) disc in green near the top left, and single pixels the
    /// clip mask marks green elsewhere, as in a binned preview where one specular sample clipped (#548): their
    /// values are the block means, far below the clip level.
    fn speckle_scene() -> (Rgb32f, Vec<u8>, Vec<(usize, usize)>, (usize, usize)) {
        let (w, h) = (64usize, 64usize);
        let disc = (14usize, 14usize);
        let img = Rgb32f::from_fn(w, h, |x, y| {
            let d = ((x as f32 - disc.0 as f32).powi(2) + (y as f32 - disc.1 as f32).powi(2)).sqrt();
            let base = [0.30 + 0.1 * x as f32 / 63.0, 0.5, 0.40 + 0.1 * y as f32 / 63.0];
            if d < 5.0 { [base[0], 1.0, base[2]] } else { base }
        });
        let speckles = vec![(32usize, 32usize), (45, 20), (20, 50), (50, 50)];
        let mut mask = vec![0u8; w * h];
        for &(x, y) in &speckles {
            mask[y * w + x] = CLIPPED_G;
        }
        (img, mask, speckles, disc)
    }

    /// Binned previews pass a mask whose marked channels hold block MEANS (a lower bound). Every mode reads a marked
    /// channel that way: it comes out at least its mean, and not lifted to the clip level for being marked, which
    /// read as a coloured speckle (#548; Opposed and Laplacian forced it to the clip level), within reach of what
    /// the default mode gives. A channel clipped by value still comes out at the clip level or above.
    #[test]
    fn a_marked_channel_is_a_lower_bound_in_every_mode() {
        let (img, mask, speckles, disc) = speckle_scene();
        let mut rebuilt = vec![];
        for mode in MODES {
            let mut out = img.clone();
            let n = reconstruct_mode(&mut out, WB, 0.99, [1.0; 3], mode, Some(&mask));
            assert!(n >= speckles.len() + 50, "{mode:?}: {n}");
            for &(x, y) in &speckles {
                let (before, after) = (img.get(x, y)[1], out.get(x, y)[1]);
                assert!(after >= before - 1e-6, "{mode:?} ({x}, {y}): the mean {before} fell to {after}");
                // (the clip level is 0.99 of green's white level 1.0 here)
                assert!(after < 0.7, "{mode:?} ({x}, {y}): the marked channel was lifted to {after} (mean {before})");
            }
            // the clipped disc is rebuilt at or above its clip level
            for (x, y) in [disc, (disc.0 + 2, disc.1), (disc.0, disc.1 - 3)] {
                assert!(out.get(x, y)[1] >= 0.99, "{mode:?} ({x}, {y}): {:?}", out.get(x, y));
            }
            rebuilt.push(out);
        }
        // the ported modes stay within reach of the default mode at the marked pixels
        for (m, out) in rebuilt.iter().enumerate().skip(1) {
            for &(x, y) in &speckles {
                let (a, b) = (out.get(x, y)[1], rebuilt[0].get(x, y)[1]);
                assert!((a - b).abs() < 0.15, "{:?} ({x}, {y}): {a} against the default mode's {b}", MODES[m]);
            }
        }
        // a pixel whose three channels are all marked is a clipped neutral at the clip level or above, in every mode
        // (the default mode's way: the brightest plausible level)
        for mode in MODES {
            let mut out = Rgb32f::filled(32, 32, [0.5; 3]);
            let mut mask = vec![0u8; 32 * 32];
            mask[16 * 32 + 16] = CLIPPED_R | CLIPPED_G | CLIPPED_B;
            assert_eq!(reconstruct_mode(&mut out, [1.0; 3], 0.99, [1.0; 3], mode, Some(&mask)), 1, "{mode:?}");
            assert!(out.get(16, 16).iter().all(|&v| v >= 0.99 - 1e-4), "{mode:?}: {:?}", out.get(16, 16));
        }
    }

    /// The mask rule of [`prepare`]: a mask the length of the image's samples (3 a pixel) is used; one a sample shorter or
    /// longer, or twice as long, is dropped and clipping is told by the values alone.
    #[test]
    fn a_mask_is_used_only_at_exactly_the_images_length() {
        let base = Rgb32f::from_fn(32, 32, |x, _| if x >= 16 { [0.2, 0.5, 0.25] } else { [0.5, 0.5, 0.5] });
        let n = base.data.len();
        let marks = |len: usize| -> Vec<u8> { (0..len).map(|i| if i % 32 >= 16 { CLIPPED_R } else { 0 }).collect() };
        let pixel = [0.2f32, 0.5, 0.25];
        for (len, used) in [(n - 1, false), (n, true), (n + 1, false), (2 * n, false), (n + 32 * 32, false), (0, false)] {
            let mask = marks(len);
            let p = prepare(&base, [1.0; 3], 0.99, [1.0; 3], Some(&mask)).expect("a picture with pixels");
            // (pixel 16 of row 0 is marked in red by the mask when it is used)
            assert_eq!(p.clipped(16, &pixel)[0], used, "a mask of {len} for {n} pixels");
            let mut img = base.clone();
            let counted = reconstruct_masked(&mut img, [1.0; 3], 0.99, [1.0; 3], &mask);
            assert_eq!(counted, if used { 512 } else { 0 }, "a mask of {len} for {n} pixels");
            if !used {
                assert!(img.data == base.data, "a mask of {len} changed the picture");
            }
        }
    }

    /// The Laplacian declines a picture that needs more working memory than its budget, and the default mode then
    /// does the work: the same pixels and count as asking for Rebuild; at exactly the budget it is the Laplacian.
    #[test]
    fn laplacian_falls_back_to_rebuild_past_its_memory_budget() {
        let (w, h) = (96usize, 72usize);
        let clipped = Rgb32f::from_fn(w, h, |x, y| {
            let d = ((x as f32 - 48.0).powi(2) + (y as f32 - 36.0).powi(2)).sqrt();
            let v = 0.25 + 1.2 * (-d * d / 300.0).exp();
            [1.0f32, 0.6, 0.35].map(|c| (c * v).min(1.0))
        });
        let need = laplacian::working_bytes(w, h).unwrap();
        let run = |mode: Mode, budget: usize| {
            let mut img = clipped.clone();
            let n = reconstruct_within(&mut img, [1.0; 3], 0.999, [1.0; 3], mode, None, budget);
            (img, n)
        };
        let (rebuild, n_rebuild) = run(Mode::Rebuild, need);
        let (laplacian, n_laplacian) = run(Mode::Laplacian, need);
        assert!(n_rebuild > 0 && n_laplacian == n_rebuild);
        assert!(laplacian.data != rebuild.data, "the Laplacian is not the default mode");
        for budget in [need - 1, need / 2, 0] {
            let (fallen_back, n) = run(Mode::Laplacian, budget);
            assert_eq!(n, n_rebuild, "budget {budget}");
            assert!(fallen_back.data == rebuild.data, "budget {budget}: not the default mode's pixels");
        }
        // a picture without clipped pixels counts 0 and stays as it is, whatever the budget
        for budget in [0, need] {
            let mut calm = Rgb32f::filled(w, h, [0.3; 3]);
            assert_eq!(reconstruct_within(&mut calm, [1.0; 3], 0.999, [1.0; 3], Mode::Laplacian, None, budget), 0);
            assert!(calm.data.iter().all(|p| *p == [0.3; 3]));
        }
    }

    /// The bilinear sampler: exact on a ramp, the nearest edge cell outside the grid, zero for an empty grid, for any
    /// number of values a cell.
    #[test]
    fn bilinear_sampling_is_exact_on_a_ramp_and_clamps_at_the_edges() {
        let ramp: Vec<[f32; 2]> = (0..4).map(|i| [i as f32, 10.0 - 2.0 * i as f32]).collect();
        for (fx, want) in [(0.0, [0.0, 10.0]), (1.0, [1.0, 8.0]), (1.5, [1.5, 7.0]), (2.25, [2.25, 5.5]), (3.0, [3.0, 4.0])] {
            assert_eq!(bilinear(&ramp, 4, 1, fx, 0.0), want, "{fx}");
        }
        for fx in [-0.5f32, -1e9, f32::NEG_INFINITY] {
            assert_eq!(bilinear(&ramp, 4, 1, fx, 0.0), [0.0, 10.0], "{fx}");
        }
        for fx in [3.5f32, 1e9, f32::INFINITY] {
            assert_eq!(bilinear(&ramp, 4, 1, fx, 7.0), [3.0, 4.0], "{fx}");
        }
        // two dimensions: z = x + 10 y
        let plane: Vec<[f32; 1]> = (0..12).map(|i| [(i % 4) as f32 + 10.0 * (i / 4) as f32]).collect();
        assert_eq!(bilinear(&plane, 4, 3, 1.5, 0.5), [6.5]);
        assert_eq!(bilinear(&plane, 4, 3, 3.0, 2.0), [23.0]);
        for (w, h) in [(0, 0), (0, 3), (3, 0)] {
            assert_eq!(bilinear::<4>(&[], w, h, 0.5, 0.5), [0.0; 4]);
        }
        // pyramid levels sample at pixel centres of the finer grid
        let level = Level { w: 4, h: 1, cells: ramp.iter().map(|v| [v[0]]).collect() };
        assert_eq!(sample(&level, 2.0, 3, 0), [1.25]);
        assert_eq!(sample(&level, 2.0, 0, 0), [0.0]);
        assert_eq!(sample(&level, 2.0, 7, 0), [3.0]);
    }
}
