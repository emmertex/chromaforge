//! Dead, hot and stuck sensor pixels: finding them in one raw mosaic and correcting them before demosaic.
//!
//! Works on the stored samples (any [`Cfa`] layout — Bayer, X-Trans — as well as monochrome and three-sample linear
//! data), in the coordinates of the full data (`RawImage::width × height`, masked borders included), inside the
//! active area. A defect is replaced by the median of its nearest same-colour neighbours that are not defects
//! themselves, so every later stage (binning, demosaic, highlight rebuild) sees the corrected mosaic.
//!
//! **Finding them in one photo** ([`detect`]) is deliberately conservative. On black-subtracted, white-normalised
//! values, for each sample with same-colour neighbours `N` (the up to 8 nearest of its colour):
//! - *hot*: it exceeds `max(N)` by more than `k` noise sigmas, by `ratio` × `median(N)` and by an absolute floor;
//! - *stuck*: hot at the clip level while its neighbours sit well below it (no `ratio` needed);
//! - *dead*: lit neighbours (`median(N)` above a floor) and the sample below `dead_ratio` × that median.
//!
//! The noise sigma per colour is measured on the photo itself (median absolute difference of same-colour samples
//! along rows, at row and column strides that visit every phase of the CFA), and the local spread of `N` raises it on
//! texture, so thresholds follow ISO and exposure.
//!
//! A real point of light — a star, a catchlight, a glint — is never a single sample: optics, the low-pass filter
//! and diffraction spread it onto the adjacent pixels (which are other colours on a CFA). The *isolation guard*
//! measures each of the 8 samples adjacent to the candidate against the background around it (per colour, the median
//! of the samples 3 and 4 pixels out). An adjacent sample is *lifted* when it stands above that background by more than
//! `LIFT_SHARE` (8 %) of the candidate's excess plus `LIFT_SIGMAS` (3) sigmas; the candidate is left alone when two
//! or more are lifted, when one is lifted but is not `STRONG_SHARE` of the candidate's excess, or when the mean lift of
//! the adjacent samples is more than a small share of it plus the noise it carries (`SPREAD_SHARE`, `SPREAD_SIGMAS`:
//! a faint sharp star lifts each neighbour by less than the noise, and all of them together by more). One adjacent
//! sample lifted by more than half the candidate's excess (`e > STRONG_SHARE × excess`) and no other is a second
//! defect (a pair), which both members accept.
//!
//! The *context guard* looks a little further: glints of sun on sand or water, glitter and sequins make fields of
//! single-pixel sparkles that pass the isolation guard one by one, so a candidate with another sample standing out
//! by a third of its excess within 16 pixels is left alone too. Defects are spread thinly over a sensor; a pixel the
//! camera body's map knows is corrected whatever its surroundings.
//!
//! No code from other raw processors was used; the method is the usual "isolated outlier among same-colour
//! neighbours" idea, with the guard and thresholds above.

use crate::cfa_offsets::{FlatOffsets, MIN_NEIGHBOURS};
use crate::robust::{median_mid_mean_sorted, median_upper, median_upper_sorted, sigma_of_median_abs_difference};
use crate::{Cfa, RawData, RawImage, Rect, SiteNorm};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// What is wrong with a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DefectKind {
    /// Brighter than it should be (dark current, a leaky photosite); grows with exposure time and heat.
    Hot,
    /// Always dark.
    Dead,
    /// At (or near) the clip level whatever the light.
    Stuck,
}

/// One defective sample: full-data coordinates and the sample index (`0` unless the data has 3 samples a pixel).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Defect {
    pub x: u32,
    pub y: u32,
    #[serde(default)]
    pub s: u8,
    pub kind: DefectKind,
    /// How far it sits from its neighbours (normalised, 1 = white).
    pub level: f32,
}

/// Detection thresholds (normalised values, 1 = white).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Thresholds {
    /// Noise sigmas a hot sample must exceed its brightest neighbour by.
    pub k: f32,
    /// ... and this fraction of its neighbours' median.
    pub ratio: f32,
    /// ... and this absolute amount.
    pub floor: f32,
    /// Dead: neighbours' median at least this, and the sample below `dead_ratio` of it.
    pub dead_min: f32,
    pub dead_ratio: f32,
    /// More than this many defects in one photo means the detector is reading the scene, not the sensor (a dense
    /// star field on a sensor without a low-pass filter): nothing is reported.
    pub max: usize,
}

impl Thresholds {
    /// What a photo's own render corrects: only clear, isolated outliers.
    pub const CORRECT: Thresholds = Thresholds { k: 12.0, ratio: 0.35, floor: 0.02, dead_min: 0.08, dead_ratio: 0.15, max: 20_000 };
    /// What is recorded for a camera body's map (confirmed only after several photos of different scenes agree).
    pub const LEARN: Thresholds = Thresholds { k: 7.0, ratio: 0.25, floor: 0.008, dead_min: 0.05, dead_ratio: 0.25, max: 50_000 };
}

/// What [`detect`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Detection {
    pub defects: Vec<Defect>,
    /// Noise sigma per colour (red, green, blue; normalised) the thresholds were scaled by.
    pub noise: [f32; 3],
    /// More candidates than [`Thresholds::max`] (strictly more: exactly `max` is kept): `defects` is empty.
    pub overflow: bool,
}

/// A sample to correct (full-data coordinates).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Fix {
    pub x: u32,
    pub y: u32,
    #[serde(default)]
    pub s: u8,
}

impl From<&Defect> for Fix {
    fn from(d: &Defect) -> Fix {
        Fix { x: d.x, y: d.y, s: d.s }
    }
}

/// What a merge's frame loader repairs on a decoded mosaic ([`RawImage::repair_for_merge`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MergeRepair {
    /// Correct the clear hot, dead and stuck pixels this frame shows ([`detect`] at [`Thresholds::CORRECT`]).
    pub defects: bool,
    /// Replace single outlier photosites ([`RawImage::suppress_hot_pixels`]).
    pub outliers: bool,
}

impl Default for MergeRepair {
    /// Both on: what a photo's plain development does with the app's default settings.
    fn default() -> Self {
        MergeRepair { defects: true, outliers: true }
    }
}

/// How many samples [`RawImage::repair_for_merge`] rewrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MergeRepaired {
    /// Defective samples corrected ([`correct`]'s count).
    pub defects: usize,
    /// Outlier photosites replaced.
    pub outliers: usize,
}

impl RawImage {
    /// The repair a frame of a merge gets before anything reads its samples, by itself (no camera body's map is read
    /// or written): its clear defects ([`detect`] at [`Thresholds::CORRECT`], then [`correct`]), then its single
    /// outlier photosites. Without it, one defective photosite in every one of 16 Pixel Shift frames becomes a 4 × 4
    /// block of identical outliers in the merged image, and in an HDR or panorama a hot dot in every frame; neither
    /// can be told apart from the scene afterwards. Callers that know the photo's own settings and body map (the app's
    /// loaders) repair with those instead and hand the result to the merge already repaired; this is what a merge
    /// frame loaded on its own gets.
    pub fn repair_for_merge(&mut self, what: MergeRepair) -> MergeRepaired {
        let mut done = MergeRepaired::default();
        if what.defects {
            let found = detect(self, &Thresholds::CORRECT);
            let fixes: Vec<Fix> = found.defects.iter().map(Fix::from).collect();
            done.defects = correct(self, &fixes);
        }
        if what.outliers {
            done.outliers = self.suppress_hot_pixels();
        }
        done
    }
}

/// The margin (pixels) inside the active area left alone: neighbours reach this far.
const MARGIN: usize = 3;
/// How far around a candidate the context guard looks (pixels).
const CONTEXT: usize = 16;
/// A normalised value this close to white counts as clipped. (The dark frame's stuck/hot split uses it too.)
pub(crate) const CLIP: f32 = 0.97;
/// A clipped sample is *stuck* (rather than hot) while the brightest of its neighbours is below this: a stuck pixel
/// is at the clip level whatever the light, so its surroundings are far from it.
pub(crate) const STUCK_NEIGHBOURS_BELOW: f32 = 0.6;
/// The smallest excess (normalised, 1 = white) that counts as a lit sample on its own, whatever the noise: the floor of
/// the dark frame's hot list and of the halo grow accepts around a seed.
pub(crate) const MIN_LIT_EXCESS: f32 = 0.004;
/// Half: a dead sample's darkest neighbour must exceed it by this share of the neighbours' median (`lo − v > 0.5 ×
/// median`), and, in stored counts, the quick test and [`Prefilter`] keep a sample below this share of its brightest
/// neighbour's level above black. One constant for the three, so they cannot drift apart from [`View::judge`].
const DEAD_HALF: f32 = 0.5;
/// The range of a sample's same-colour neighbours (8 noisy samples span about 3 sigmas) that counts as local noise: a
/// quarter of it is under one sigma on a smooth area and grows on texture.
const NEIGHBOUR_RANGE_SIGMA: f32 = 0.25;
/// The fewest same-colour neighbours [`View::new`] accepts for any position of the layout (the checks read their median
/// and extremes). The fast loop wants [`MIN_NEIGHBOURS`] and falls back to the general loop for a position with fewer.
const MIN_VIEW_NEIGHBOURS: usize = 3;
/// The sigma assumed for a colour the noise table has no entry for (not reachable for colours 0..=2).
const FALLBACK_SIGMA: f32 = 1e-4;
/// The isolation guard's background ring: the samples whose Chebyshev distance from the candidate is in this range.
const RING_INNER: isize = 3;
const RING_OUTER: isize = 4;
/// An adjacent sample lifted by more than this share of the candidate's excess is as bright as a second defect.
const STRONG_SHARE: f32 = 0.5;
/// An adjacent sample is lifted when it stands above the background by more than this share of the candidate's
/// excess plus [`LIFT_SIGMAS`] noise sigmas.
const LIFT_SHARE: f32 = 0.08;
const LIFT_SIGMAS: f32 = 3.0;
/// The adjacent samples' mean lift is a spread (a blob, a faint sharp star) when it exceeds this share of the excess plus
/// [`SPREAD_SIGMAS`] sigmas of the mean's own noise.
const SPREAD_SHARE: f32 = 0.05;
const SPREAD_SIGMAS: f32 = 2.0;
/// The context guard's bar: another sample within [`CONTEXT`] pixels standing out by `excess / CONTEXT_EXCESS_DIV`.
const CONTEXT_EXCESS_DIV: f32 = 3.0;
/// How many steps out from a seed [`grow`] follows a cluster.
const GROW_STEPS: usize = 2;
/// A grown sample must stand out by this share of its own neighbours' level, by `1 / GROW_EXCESS_DIV` of the seed's excess,
/// by [`GROW_SIGMAS`] sigmas and by [`MIN_LIT_EXCESS`].
const GROW_LEVEL_SHARE: f32 = 0.3;
const GROW_EXCESS_DIV: f32 = 100.0;
const GROW_SIGMAS: f32 = 8.0;
/// [`grow`] stops after a step once it holds more than `GROW_CAP_PER_SEED × seeds + GROW_CAP_BASE` samples.
const GROW_CAP_PER_SEED: usize = 4;
const GROW_CAP_BASE: usize = 64;
/// [`View::noise`] visits about this many rows (at a stride coprime to the CFA's height), and every this many columns
/// (raised to the next stride coprime to the CFA's width).
const NOISE_ROWS: usize = 120;
const NOISE_COLUMN_STRIDE: usize = 3;

/// Read-only view of a raw's samples with the geometry the checks need.
pub(crate) struct View<'a> {
    raw: &'a RawImage,
    w: usize,
    pub(crate) cpp: usize,
    pub(crate) area: Rect,
    /// The white level per sample (`RawImage::white_at`).
    white: Vec<f32>,
    /// 1 / (white − the mean black level) per sample: the conversion between normalised values and stored counts that the
    /// quick test and the pre-filter of [`detect`] work with (they compare counts, see [`BlackSlack`]). NOT how a sample is
    /// normalised: [`View::val`] reads each site against its own black level ([`SiteNorm`], the rule of `normalized()`).
    pub(crate) scale: Vec<f32>,
    /// Same-colour neighbour offsets per CFA position (nearest first, at most 8); one entry without a CFA.
    table: Vec<Vec<(isize, isize)>>,
    cfa: Option<&'a Cfa>,
}

impl<'a> View<'a> {
    pub(crate) fn new(raw: &'a RawImage) -> Option<View<'a>> {
        raw.validate().ok()?;
        let area = raw.active_area;
        if area.width <= 2 * MARGIN + 1 || area.height <= 2 * MARGIN + 1 {
            return None;
        }
        let cfa = raw.cfa.as_ref().filter(|_| raw.cpp == 1);
        let white: Vec<f32> = (0..raw.cpp).map(|s| raw.white_at(s)).collect();
        let scale = white
            .iter()
            .map(|w| {
                let range = w - raw.black.mean();
                if range > 0.0 && range.is_finite() { 1.0 / range } else { 1.0 }
            })
            .collect();
        let table = match cfa {
            Some(c) => (0..c.height).flat_map(|py| (0..c.width).map(move |px| (px, py))).map(|(px, py)| same_colour_offsets(c, px, py)).collect(),
            None => vec![ring8()],
        };
        if table.iter().any(|t| t.len() < MIN_VIEW_NEIGHBOURS) {
            return None;
        }
        Some(View { raw, w: raw.width, cpp: raw.cpp, area, white, scale, table, cfa })
    }

    #[inline]
    fn class(&self, x: usize, y: usize) -> usize {
        match self.cfa {
            Some(c) => (y % c.height) * c.width + (x % c.width),
            None => 0,
        }
    }

    /// Colour (0 red, 1 green, 2 blue) of sample `s` at `(x, y)`.
    #[inline]
    pub(crate) fn colour(&self, x: usize, y: usize, s: usize) -> usize {
        match self.cfa {
            Some(c) => c.color_at(x, y).min(2) as usize,
            None if self.cpp >= 3 => s.min(2),
            None => 1,
        }
    }

    #[inline]
    pub(crate) fn raw_at(&self, x: usize, y: usize, s: usize) -> f32 {
        let Some(i) = self.index(x, y, s) else { return 0.0 };
        match &self.raw.data {
            RawData::U16(v) => v.get(i).map_or(0.0, |&v| f32::from(v)),
            RawData::F32(v) => v.get(i).copied().filter(|v| v.is_finite()).unwrap_or(0.0),
        }
    }

    /// The data index of sample `s` at `(x, y)` (checked: positions come from files and maps).
    #[inline]
    fn index(&self, x: usize, y: usize, s: usize) -> Option<usize> {
        y.checked_mul(self.w)?.checked_add(x)?.checked_mul(self.cpp)?.checked_add(s)
    }

    /// `(x, y)` moved by `(dx, dy)`, if that lands inside the active area (neighbours outside it are skipped).
    #[inline]
    fn step(&self, x: usize, y: usize, dx: isize, dy: isize) -> Option<(usize, usize)> {
        let (nx, ny) = (x.checked_add_signed(dx)?, y.checked_add_signed(dy)?);
        let a = self.area;
        (nx.checked_sub(a.x)? < a.width && ny.checked_sub(a.y)? < a.height).then_some((nx, ny))
    }

    #[inline]
    fn black(&self, x: usize, y: usize, s: usize) -> f32 {
        self.raw.black.at(x.saturating_sub(self.area.x), y.saturating_sub(self.area.y), s, self.cpp)
    }

    /// How sample `s` at `(x, y)` is normalised: against its own black level, so that a sample at the white level reads
    /// exactly 1.0 whatever the black spread, as in `normalized()`, the three-sample develop and the binned develop
    /// ([`SiteNorm`] is the one rule). A site whose range (white − black) is not a finite number reads unscaled.
    #[inline]
    fn site(&self, x: usize, y: usize, s: usize) -> SiteNorm {
        let black = self.black(x, y, s);
        let white = self.white.get(s).copied().unwrap_or(65535.0);
        SiteNorm::new(if (white - black).is_finite() { white } else { f32::NAN }, black)
    }

    /// Black-subtracted, white-normalised value ([`View::site`]). An overflowing float sample stays non-finite (`judge`
    /// refuses it), unlike `normalized()`, which reads it as black.
    #[inline]
    pub(crate) fn val(&self, x: usize, y: usize, s: usize) -> f32 {
        self.site(x, y, s).scaled(self.raw_at(x, y, s))
    }

    fn offsets(&self, x: usize, y: usize) -> &[(isize, isize)] {
        self.table.get(self.class(x, y)).map_or(&[], Vec::as_slice)
    }

    /// The pattern's period `(columns, rows)`: `(1, 1)` without a CFA.
    pub(crate) fn cfa_period(&self) -> (usize, usize) {
        self.cfa.map_or((1, 1), |c| (c.width.max(1), c.height.max(1)))
    }

    /// The smallest `white − mean black level` over the samples: the range [`View::scale`] is the reciprocal of, 0 when any is
    /// not a positive finite number (the scale then falls back to 1, and the stored-count tests let everything through).
    pub(crate) fn mean_range(&self) -> f32 {
        let mean = self.raw.black.mean();
        let r = self.white.iter().map(|w| w - mean).fold(f32::INFINITY, f32::min);
        if r > 0.0 && r.is_finite() { r } else { 0.0 }
    }

    /// The part of the active area the checks and the correction reach: [`MARGIN`] pixels in from each edge. Exactly the
    /// positions [`View::inner`] accepts.
    pub(crate) fn inner_area(&self) -> Rect {
        let a = self.area;
        Rect::new(a.x + MARGIN, a.y + MARGIN, a.width.saturating_sub(2 * MARGIN), a.height.saturating_sub(2 * MARGIN))
    }

    /// Inside the area the checks may read around.
    #[inline]
    pub(crate) fn inner(&self, x: usize, y: usize) -> bool {
        let a = self.area;
        let within = |p: usize, o: usize, len: usize| p.checked_sub(o).is_some_and(|d| d >= MARGIN && d < len.saturating_sub(MARGIN));
        within(x, a.x, a.width) && within(y, a.y, a.height)
    }

    /// Values of the same-colour neighbours of sample `s` at `(x, y)` inside the active area, sorted ascending, into
    /// `buf`: the one gathering of "what the neighbours say", for the checks (`known` is `None`: every neighbour), for
    /// [`grow`] and for [`correct`] (`known`: the samples listed as defects, which do not count as neighbours).
    fn neighbours_except(&self, x: usize, y: usize, s: usize, known: Option<&Known>, buf: &mut Vec<f32>) {
        buf.clear();
        for &(dx, dy) in self.offsets(x, y) {
            let Some((nx, ny)) = self.step(x, y, dx, dy) else { continue };
            if known.is_some_and(|k| k.contains(&Fix { x: nx as u32, y: ny as u32, s: s as u8 })) {
                continue;
            }
            buf.push(self.val(nx, ny, s));
        }
        buf.sort_by(f32::total_cmp);
    }

    /// Values of the same-colour neighbours, sorted ascending, into `buf`.
    fn neighbours(&self, x: usize, y: usize, s: usize, buf: &mut Vec<f32>) {
        self.neighbours_except(x, y, s, None, buf);
    }

    /// Robust noise sigma per colour: the median absolute difference of same-colour samples along sampled rows, as a
    /// sigma ([`sigma_of_median_abs_difference`]). Rows and columns are visited at strides coprime to the CFA's period,
    /// so every phase (every colour) is sampled whatever the image size: a stride sharing a factor with the pattern (an
    /// even row stride on a 2 × 2 Bayer) would see only some of its phases and leave a colour with no measurement.
    /// A colour with no samples at all (none on that layout) takes the others' level.
    pub(crate) fn noise(&self) -> [f32; 3] {
        let a = self.area;
        let mut diffs: [Vec<f32>; 3] = Default::default();
        let (period_x, period_y) = self.cfa_period();
        let step_y = coprime_stride((a.height / NOISE_ROWS).max(1), period_y);
        let step_x = coprime_stride(NOISE_COLUMN_STRIDE, period_x);
        let mut y = a.y + MARGIN;
        while y + MARGIN < a.y + a.height {
            let mut x = a.x + MARGIN;
            while x + MARGIN < a.x + a.width {
                // the nearest same-colour neighbour on the same row, to the right
                let right = self.offsets(x, y).iter().filter(|o| o.1 == 0 && o.0 > 0).map(|o| o.0).min();
                if let Some(dx) = right {
                    let nx = x + dx as usize;
                    if nx + MARGIN < a.x + a.width {
                        for s in 0..self.cpp {
                            let c = self.colour(x, y, s);
                            if let Some(d) = diffs.get_mut(c) {
                                d.push((self.val(x, y, s) - self.val(nx, y, s)).abs());
                            }
                        }
                    }
                }
                x += step_x;
            }
            y += step_y;
        }
        let mut out = [0.0f32; 3];
        for (o, d) in out.iter_mut().zip(diffs.iter_mut()) {
            // (the upper-middle median: the convention of every detection threshold, see `crate::robust`)
            if let Some(m) = median_upper(d) {
                *o = sigma_of_median_abs_difference(m);
            }
        }
        // a colour with no samples (none on that layout) takes the others' level
        let known = out.iter().copied().filter(|v| *v > 0.0).fold(0.0f32, f32::max);
        out.map(|v| if v > 0.0 { v } else { known.max(1e-5) })
    }

    /// The defect at sample `(x, y, s)`, if it is one.
    fn judge(&self, x: usize, y: usize, s: usize, t: &Thresholds, noise: &[f32; 3], buf: &mut Vec<f32>) -> Option<Defect> {
        self.neighbours(x, y, s, buf);
        let (&lo, &hi) = (buf.first()?, buf.last()?);
        // (`buf` is sorted: the upper-middle median, the one convention of the detection thresholds; `correct` repairs with
        // the mean of the middle pair instead, which lies between the two and never beyond `hi` or `lo`, see `crate::robust`)
        let med = median_upper_sorted(buf)?;
        let v = self.val(x, y, s);
        let c = self.colour(x, y, s);
        let sigma = noise.get(c).copied().unwrap_or(FALLBACK_SIGMA).max((hi - lo) * NEIGHBOUR_RANGE_SIGMA);
        let (kind, excess) = if v > hi {
            let excess = v - hi;
            let stuck = v >= CLIP && hi < STUCK_NEIGHBOURS_BELOW;
            let need = if stuck { (t.k * sigma).max(t.floor) } else { (t.k * sigma).max(t.ratio * med.max(0.0)).max(t.floor) };
            if excess <= need {
                return None;
            }
            (if stuck { DefectKind::Stuck } else { DefectKind::Hot }, excess)
        } else if med > t.dead_min && v < t.dead_ratio * med && lo - v > (t.k * sigma).max(DEAD_HALF * med) {
            (DefectKind::Dead, med - v)
        } else {
            return None;
        };
        // extreme (corrupt or crafted) float samples can overflow the difference; such a level would poison the
        // stored sensor map (#1417)
        if !excess.is_finite() {
            return None;
        }
        let dark = kind == DefectKind::Dead;
        (self.isolated(x, y, s, excess, dark, noise, buf) && self.alone(x, y, s, excess, dark)).then_some(Defect {
            x: x as u32,
            y: y as u32,
            s: s as u8,
            kind,
            level: excess,
        })
    }

    /// The context guard: no other sample within [`CONTEXT`] pixels stands out from its nearest same-colour samples by
    /// a third of this one's excess. Glints — sun on sand or water, glitter, sequins, frost — come in fields of
    /// single-pixel sparkles; a hot pixel is alone (defects are spread thinly over a sensor).
    fn alone(&self, x: usize, y: usize, s: usize, excess: f32, dark: bool) -> bool {
        let a = self.area;
        let (x0, x1) = (x.saturating_sub(CONTEXT).max(a.x + MARGIN), (x + CONTEXT + 1).min(a.x + a.width - MARGIN));
        let (y0, y1) = (y.saturating_sub(CONTEXT).max(a.y + MARGIN), (y + CONTEXT + 1).min(a.y + a.height - MARGIN));
        let bar = excess / CONTEXT_EXCESS_DIV;
        for ny in y0..y1 {
            for nx in x0..x1 {
                // (the candidate and its own 3 × 3: a defect pair, or the guard above's business)
                if nx.abs_diff(x) <= 1 && ny.abs_diff(y) <= 1 {
                    continue;
                }
                let near = self.offsets(nx, ny);
                let v = self.val(nx, ny, s);
                let mut edge = if dark { f32::MAX } else { f32::MIN };
                for &(dx, dy) in near.iter().take(MIN_NEIGHBOURS) {
                    let Some((mx, my)) = self.step(nx, ny, dx, dy) else { continue };
                    let n = self.val(mx, my, s);
                    edge = if dark { edge.min(n) } else { edge.max(n) };
                }
                let stands_out = if dark { edge - v } else { v - edge };
                if stands_out > bar {
                    return false;
                }
            }
        }
        true
    }

    /// The isolation guard (see the module documentation): the 8 adjacent samples against the background around
    /// the candidate (per colour, the median of the samples 3 and 4 pixels away). A point of light lifts them —
    /// even a blob a few pixels wide, whose samples all stand out from that background — a hot pixel does not.
    #[allow(clippy::too_many_arguments)]
    fn isolated(&self, x: usize, y: usize, s: usize, excess: f32, dark: bool, noise: &[f32; 3], buf: &mut Vec<f32>) -> bool {
        // background per colour (three-sample data: per channel)
        let mut ring: [Vec<f32>; 3] = Default::default();
        for dy in -RING_OUTER..=RING_OUTER {
            for dx in -RING_OUTER..=RING_OUTER {
                if dx.abs().max(dy.abs()) < RING_INNER {
                    continue;
                }
                let Some((nx, ny)) = self.step(x, y, dx, dy) else { continue };
                for ns in 0..self.cpp {
                    if let Some(r) = ring.get_mut(self.colour(nx, ny, ns)) {
                        r.push(self.val(nx, ny, ns));
                    }
                }
            }
        }
        let bg: [Option<f32>; 3] = std::array::from_fn(|c| median_upper(ring.get_mut(c)?));
        buf.clear();
        let (mut lifted, mut strong) = (0u32, 0u32);
        // the mean lift of the adjacent samples that aren't defects themselves, and their noise level: a faint
        // sharp star lifts each of them by less than the noise, but all of them together by more
        let (mut sum, mut n, mut sig) = (0.0f32, 0u32, 0.0f32);
        let mut check = |nx: usize, ny: usize, ns: usize| {
            let c = self.colour(nx, ny, ns);
            let Some(Some(b)) = bg.get(c) else { return };
            let e = self.val(nx, ny, ns) - b;
            let e = if dark { -e } else { e };
            let sigma = noise.get(c).copied().unwrap_or(FALLBACK_SIGMA);
            if e > STRONG_SHARE * excess {
                strong += 1;
                lifted += 1;
                return;
            }
            if e > LIFT_SHARE * excess + LIFT_SIGMAS * sigma {
                lifted += 1;
            }
            sum += e;
            n += 1;
            sig += sigma;
        };
        for dy in -1isize..=1 {
            for dx in -1isize..=1 {
                let Some((nx, ny)) = self.step(x, y, dx, dy) else { continue };
                for ns in 0..self.cpp {
                    // the candidate itself, and (three-sample data) the same channel of the adjacent pixels: those are
                    // its neighbours already
                    if ns == s && ((dx, dy) == (0, 0) || self.cpp >= 3) {
                        continue;
                    }
                    check(nx, ny, ns);
                }
            }
        }
        // (the mean of n adjacent lifts has about sigma / sqrt(n) of noise)
        let spread = n > 0 && sum / n as f32 > SPREAD_SHARE * excess + SPREAD_SIGMAS * (sig / n as f32) / (n as f32).sqrt();
        !spread && (lifted == 0 || (lifted == 1 && strong == 1))
    }
}

/// The smallest stride of at least `min` (and at least 1) that shares no factor with `period`, so that stepping by it
/// visits every residue modulo `period` (every phase of a pattern that repeats every `period` photosites).
pub(crate) fn coprime_stride(min: usize, period: usize) -> usize {
    let gcd = |mut a: usize, mut b: usize| {
        while b != 0 {
            (a, b) = (b, a % b);
        }
        a
    };
    let period = period.max(1);
    // (some number in any `period` consecutive ones is 1 modulo `period`, so the search ends within `period` steps)
    (min.max(1)..).take(period + 1).find(|&n| gcd(n, period) == 1).unwrap_or(1)
}

/// The samples known to be defects: what [`grow`] and [`correct`] leave out of a neighbourhood. Keyed by position and
/// sample (the one key type of both), not by data index: a listed sample outside the frame must not alias a real one.
type Known = std::collections::HashSet<Fix>;

/// The 8 pixels around one.
fn ring8() -> Vec<(isize, isize)> {
    let mut v: Vec<(isize, isize)> = (-1..=1).flat_map(|dy| (-1..=1).map(move |dx| (dx, dy))).filter(|&o| o != (0, 0)).collect();
    v.sort_by_key(|&(dx, dy)| dx * dx + dy * dy);
    v
}

/// The same-colour neighbours of CFA position `(px, py)` within [`MARGIN`] pixels, nearest first, at most 8: the shared
/// finder ([`crate::cfa_offsets::same_colour_offsets`]) at this module's radius.
pub fn same_colour_offsets(cfa: &Cfa, px: usize, py: usize) -> Vec<(isize, isize)> {
    crate::cfa_offsets::same_colour_offsets(cfa, px, py, MARGIN)
}

/// The quick test of [`detect`] on one sample, from the stored values: `v` brighter than `mx`, the brightest of its (up to)
/// [`MIN_NEIGHBOURS`] nearest same-colour neighbours, by the floor `fr` (in counts), or darker than [`DEAD_HALF`] of `mn`,
/// the darkest of them, above `black` (the full check follows only then).
///
/// `black` is the mean black level, and `judge` reads each sample against the black level of its own site
/// ([`SiteNorm`]: `(count − black_site) / (white − black_site)`), so the stored counts are not the normalised values it
/// works with. `slack` ([`BlackSlack`]) widens each test by what the black levels can move it, in two ways:
/// - the black levels themselves: the bright test by the black *spread* (`v` and a neighbour differ in black by at most
///   that), the dark one by the black *deviation* from the mean (each of the two black-subtractions here is off by up to
///   that: `v` counts in full, the neighbour `DEAD_HALF` of it);
/// - the range each site is divided by, `white − black_site`, which is not the mean one: a normalised value is off by at
///   most the share `rel` ([`BlackSlack::rel`]) of its size, `|count − black|` (plus the deviation), whichever way.
///
/// With a uniform black all three are 0 and this is the plain comparison. The same slack the [`Prefilter`] takes, so the two
/// tests drop nothing `judge` takes on a per-site black.
#[inline]
fn quick_test(v: f32, mx: f32, mn: f32, fr: f32, black: f32, slack: &BlackSlack) -> bool {
    let bright = v > mx + fr - slack.widen(v, mx, black);
    let by_range = slack.by_range((v - black).abs() + DEAD_HALF * (mn - black).abs() + (1.0 + DEAD_HALF) * slack.deviation);
    let dark = v - black < DEAD_HALF * (mn - black) + (1.0 + DEAD_HALF) * slack.deviation + by_range && mn - black + slack.deviation > 0.0;
    bright || dark
}

/// What per-site black levels can move the stored-count tests of [`detect`] by (see [`quick_test`] and [`Prefilter`]), over
/// the positions of an area (stored counts). Each bound runs over the entries [`crate::BlackLevel::at`] can read there (the
/// first `area.width` of `delta_h`, the first `area.height` of `delta_v`), a missing entry counting as the 0.0 `at` adds
/// for it. All are infinite when any entry of the three tables isn't a finite number (`f32::min`/`max` would swallow a
/// NaN), a bound that lets everything through, and all are 0 for a uniform black.
#[derive(Clone, Copy, Debug, PartialEq)]
struct BlackSlack {
    /// The most two positions' black levels differ by: the ranges of the repeat pattern and of the row and column deltas,
    /// added.
    spread: f32,
    /// The most any position's black level differs from the mean black level (`BlackLevel::mean`, the repeat pattern's
    /// mean): the farthest repeat entry from it, plus the largest delta in magnitude (columns and rows).
    deviation: f32,
    /// How far a site's own range (`white − black_site`) is from the mean-black one (`white − mean`), as a share of its own:
    /// at most `deviation / (range − deviation)`, so a normalised value `n` of one reading is within `rel × |n|` of the
    /// other's. 0 for a uniform black; infinite when the deviation reaches the range (or there is no range: the scale falls
    /// back to 1 and nothing can be said about the sites that don't).
    rel: f32,
}

impl BlackSlack {
    /// The most the range can move a quantity whose magnitude (in stored counts) is at most `mag`.
    #[inline]
    fn by_range(&self, mag: f32) -> f32 {
        if self.rel == 0.0 {
            0.0
        } else if self.rel.is_finite() {
            self.rel * mag
        } else {
            f32::INFINITY
        }
    }

    /// The most the black levels and the ranges together can move the difference of two stored counts `a` and `b` (one
    /// of them a sample, the other a neighbour) from the difference of their normalised values, in counts.
    #[inline]
    fn widen(&self, a: f32, b: f32, black: f32) -> f32 {
        self.spread + self.by_range((a - black).abs() + (b - black).abs() + 2.0 * self.deviation)
    }
}

/// The [`BlackSlack`] of `b` over `area`: the entries `BlackLevel::at` can read there, a missing delta entry counting as
/// the 0.0 `at` adds for it. `range` is [`View::mean_range`].
fn black_slack(b: &crate::BlackLevel, area: Rect, range: f32) -> BlackSlack {
    if !b.values.iter().chain(&b.delta_h).chain(&b.delta_v).all(|v| v.is_finite()) {
        return BlackSlack { spread: f32::INFINITY, deviation: f32::INFINITY, rel: f32::INFINITY };
    }
    // the smallest and largest of the first `len` entries of `v`, the ones past its end reading as 0.0; None if it reads none
    let extent = |v: &[f32], len: usize| {
        let (mut lo, mut hi) = v.iter().take(len).fold((f32::INFINITY, f32::NEG_INFINITY), |(l, h), &x| (l.min(x), h.max(x)));
        if v.len() < len {
            (lo, hi) = (lo.min(0.0), hi.max(0.0));
        }
        (lo <= hi).then_some((lo, hi))
    };
    let range_of = |e: Option<(f32, f32)>| e.map_or(0.0, |(lo, hi)| hi - lo);
    let reach = |e: Option<(f32, f32)>, centre: f32| e.map_or(0.0, |(lo, hi)| (hi - centre).max(centre - lo).max(0.0));
    let (values, dh, dv) = (extent(&b.values, b.values.len()), extent(&b.delta_h, area.width), extent(&b.delta_v, area.height));
    let finite = |x: f32| if x.is_finite() { x } else { f32::INFINITY };
    let spread = finite(range_of(values) + range_of(dh) + range_of(dv));
    let deviation = finite(reach(values, b.mean()) + reach(dh, 0.0) + reach(dv, 0.0));
    // (every site's range is at least `range − deviation`; a deviation of 0 leaves every site on the mean black)
    let rel = if deviation == 0.0 {
        0.0
    } else if range > deviation {
        finite(deviation / (range - deviation))
    } else {
        f32::INFINITY
    };
    BlackSlack { spread, deviation, rel }
}

/// The most any position's black level in `area` differs from the mean black level ([`BlackSlack::deviation`]): 0 for a
/// black level that is the same everywhere (what the hot-pixel pass takes as nothing to equalise), infinite for a
/// non-finite entry.
pub(crate) fn black_deviation(b: &crate::BlackLevel, area: Rect) -> f32 {
    black_slack(b, area, 0.0).deviation
}

/// The second, tighter test of the fast loop in `detect`: a necessary condition of [`View::judge`] in stored counts, so
/// that a sample that can't be a defect never reaches `judge`. It may let a non-defect through; it must never drop one
/// `judge` takes (`detect_plain` in the tests is the oracle, and the boundary tests pin each term).
///
/// What `judge` needs, in black-subtracted, white-normalised values (`scale` = 1 / (white − mean black), `hi` and `lo` the
/// brightest and darkest of ALL the neighbours):
/// - hot or stuck: `v − hi > need` with `need = max(k·σ, [ratio·median,] floor) >= floor`, so `v − hi > floor`;
/// - dead: `median > dead_min` and `lo − v > max(k·σ, DEAD_HALF·median)`, so `lo − v > DEAD_HALF·dead_min`.
///
/// In stored counts that is `v − hi > floor / scale` and `lo − v > DEAD_HALF·dead_min / scale`, give or take the black levels
/// of the two positions, which differ by at most `spread`, and the ranges the two are divided by, which move each
/// normalised value by at most the share `rel` of its size ([`BlackSlack`], the same slack [`quick_test`] takes; both come
/// together in [`BlackSlack::widen`]). 0.999 keeps rounding in `scale` and the f32 sums from ever dropping a sample exactly
/// on a bound. The constants of `judge` this mirrors are `floor`, `dead_min` and [`DEAD_HALF`]; if `judge` changes, change this.
struct Prefilter {
    bright_over: f32,
    dark_under: f32,
    /// The mean black level (what `slack` is measured from).
    black: f32,
    slack: BlackSlack,
}

impl Prefilter {
    fn new(floor_raw: f32, dead_min: f32, scale: f32, black: f32, slack: BlackSlack) -> Prefilter {
        Prefilter { bright_over: floor_raw * 0.999, dark_under: DEAD_HALF * dead_min / scale * 0.999, black, slack }
    }

    /// Might `judge` take the sample of stored value `v` among neighbours of stored values `lo..=hi`?
    #[inline(always)]
    fn passes(&self, v: f32, hi: u16, lo: u16) -> bool {
        let (hi, lo) = (f32::from(hi), f32::from(lo));
        v > hi + (self.bright_over - self.slack.widen(v, hi, self.black)) || v < lo - (self.dark_under - self.slack.widen(v, lo, self.black))
    }
}

/// Find the defective samples of one photo with thresholds `t`.
///
/// Every sample of the active area goes through the quick test, so that loop is the cost of the pass; the checks
/// that follow it (`judge`) run on a few hundred samples. For the common layout (one `u16` sample per photosite on a
/// CFA) the quick test is written for speed: photosites are visited phase by phase along a row, so the 4 neighbour
/// offsets are the same for all of them, and are read as flat offsets into the data. Same defects in the same order
/// as the general per-sample loop (`detect_plain` in the tests).
pub fn detect(raw: &RawImage, t: &Thresholds) -> Detection {
    let Some(view) = View::new(raw) else { return Detection::default() };
    let noise = view.noise();
    let a = view.area;
    let (y0, y1) = (a.y + MARGIN, a.y + a.height - MARGIN);
    let (x0, x1) = (a.x + MARGIN, a.x + a.width - MARGIN);
    let black = raw.black.mean();
    let slack = black_slack(&raw.black, a, view.mean_range());
    let floor_raw: Vec<f32> = view.scale.iter().map(|s| t.floor / s).collect();
    let fast = match (&raw.data, view.cpp, view.cfa) {
        (RawData::U16(d), 1, Some(c)) if c.width > 0 && c.height > 0 => Some((d.as_slice(), c.width, c.height)),
        _ => None,
    };
    // per CFA position: the flat data offsets of its (up to 8) same-colour neighbours, nearest first and how many there
    // are (all within MARGIN, so inside the area for every sample the loops visit), when there are at least MIN_NEIGHBOURS
    let flat: Vec<Option<FlatOffsets>> = view
        .table
        .iter()
        .map(|offs| {
            let f = FlatOffsets::new(offs, view.w);
            (f.n >= MIN_NEIGHBOURS).then_some(f)
        })
        .collect();
    // the second, tighter test of the fast loop (see [`Prefilter`])
    let pre = Prefilter::new(floor_raw.first().copied().unwrap_or(0.0), t.dead_min, view.scale.first().copied().unwrap_or(1.0), black, slack);
    let found: Vec<Defect> = (y0..y1)
        .into_par_iter()
        .flat_map_iter(|y| {
            let mut buf = Vec::with_capacity(8);
            let mut out = Vec::new();
            // the general loop: any layout, any sample count, every neighbour step checked
            let general = |x: usize, buf: &mut Vec<f32>, out: &mut Vec<Defect>| {
                let near = view.offsets(x, y);
                for s in 0..view.cpp {
                    let v = view.raw_at(x, y, s);
                    let (mut mx, mut mn) = (f32::MIN, f32::MAX);
                    for &(dx, dy) in near.iter().take(MIN_NEIGHBOURS) {
                        let Some((nx, ny)) = view.step(x, y, dx, dy) else { continue };
                        let n = view.raw_at(nx, ny, s);
                        mx = mx.max(n);
                        mn = mn.min(n);
                    }
                    let fr = floor_raw.get(s).copied().unwrap_or(0.0);
                    if quick_test(v, mx, mn, fr, black, &slack)
                        && let Some(d) = view.judge(x, y, s, t, &noise, buf)
                    {
                        out.push(d);
                    }
                }
            };
            match fast {
                Some((d, cw, ch)) => {
                    let row = y * view.w;
                    let fr = floor_raw.first().copied().unwrap_or(0.0);
                    for c in 0..cw {
                        let start = x0 + c;
                        let class = (y % ch) * cw + start % cw;
                        match flat.get(class).copied().flatten() {
                            Some(f) if start < x1 && f.row_inside(row, start, x1, d.len()) => {
                                let o = f.off;
                                for x in (start..x1).step_by(cw) {
                                    let idx = (row + x) as isize;
                                    let v = f32::from(d[idx as usize]);
                                    let nb: [u16; MIN_NEIGHBOURS] = std::array::from_fn(|k| d[(idx + o[k]) as usize]);
                                    let mx = f32::from(nb.iter().copied().max().unwrap_or(0));
                                    let mn = f32::from(nb.iter().copied().min().unwrap_or(0));
                                    if !quick_test(v, mx, mn, fr, black, &slack) {
                                        continue;
                                    }
                                    // the tighter test, against all the neighbours
                                    let (mut hi, mut lo) = (0u16, u16::MAX);
                                    for &off in f.offsets() {
                                        let nv = d[(idx + off) as usize];
                                        hi = hi.max(nv);
                                        lo = lo.min(nv);
                                    }
                                    if !pre.passes(v, hi, lo) {
                                        continue;
                                    }
                                    if let Some(df) = view.judge(x, y, 0, t, &noise, &mut buf) {
                                        out.push(df);
                                    }
                                }
                            }
                            _ => {
                                for x in (start..x1).step_by(cw) {
                                    general(x, &mut buf, &mut out);
                                }
                            }
                        }
                    }
                    out.sort_by_key(|d| d.x);
                }
                None => {
                    for x in x0..x1 {
                        general(x, &mut buf, &mut out);
                    }
                }
            }
            out
        })
        .collect();
    if found.len() > t.max {
        return Detection { defects: Vec::new(), noise, overflow: true };
    }
    Detection { defects: found, noise, overflow: false }
}

/// The defects of `found` (from [`detect`] with looser thresholds) that also pass `t`: one detection pass serves
/// both what a photo corrects and what a camera body's map learns.
pub fn refine(raw: &RawImage, found: &Detection, t: &Thresholds) -> Vec<Defect> {
    let Some(view) = View::new(raw) else { return Vec::new() };
    let mut buf = Vec::with_capacity(8);
    let out: Vec<Defect> = found
        .defects
        .iter()
        .filter_map(|d| {
            let (x, y, s) = (d.x as usize, d.y as usize, d.s as usize);
            (s < view.cpp && view.inner(x, y)).then(|| view.judge(x, y, s, t, &found.noise, &mut buf)).flatten()
        })
        .collect();
    if out.len() > t.max { Vec::new() } else { out }
}

/// What [`grow`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Grown {
    /// The cluster mates found (not the seeds), in the order they were found.
    pub fixes: Vec<Fix>,
    /// The growth stopped at its size cap ([`GROW_CAP_PER_SEED`] × seeds + [`GROW_CAP_BASE`] found) while the last step
    /// was still finding more: a very large known cluster is only partly listed, and its outer samples are left alone.
    pub truncated: bool,
}

/// The most [`grow`] lists after a step before it stops (it stops once it holds *more* than this).
fn grow_cap(seeds: usize) -> usize {
    seeds.saturating_mul(GROW_CAP_PER_SEED).saturating_add(GROW_CAP_BASE)
}

/// Defects often come in small clusters (two or three photosites side by side, on older sensors especially), whose
/// members fail the isolation guard one by one. Around each trusted `seed` (a camera body's confirmed pixel), the
/// adjacent samples that stand out from their own same-colour neighbours — by 30 % of their level, by a hundredth of
/// the seed's excess and by the noise (a saturated defect blooms into its neighbours) — are defects too: returned, up
/// to [`GROW_STEPS`] (two) steps out from the seeds, and while the list stays within `4 × seeds + 64` samples; past that
/// the next step is not taken and [`Grown::truncated`] says so (a very large cluster is more likely a smear than a cluster).
///
/// `found` is the [`detect`] of this same `raw`: its measured noise is the one the thresholds above are scaled by (the photo's
/// noise is measured once, not again here).
pub fn grow(raw: &RawImage, seeds: &[Fix], found: &Detection) -> Grown {
    let Some(view) = View::new(raw) else { return Grown::default() };
    let noise = found.noise;
    let mut have: Known = seeds.iter().copied().collect();
    let mut out = Vec::new();
    let mut truncated = false;
    let mut buf = Vec::with_capacity(8);
    // (the median of a sample's same-colour neighbours that aren't known defects)
    let base = |x: usize, y: usize, s: usize, have: &Known, buf: &mut Vec<f32>| {
        view.neighbours_except(x, y, s, Some(have), buf);
        median_upper_sorted(buf)
    };
    let mut frontier: Vec<(Fix, f32)> = Vec::new();
    for f in seeds {
        let (x, y, s) = (f.x as usize, f.y as usize, f.s as usize);
        if s < view.cpp
            && view.inner(x, y)
            && let Some(m) = base(x, y, s, &have, &mut buf)
        {
            frontier.push((*f, (view.val(x, y, s) - m).abs()));
        }
    }
    for step in 0..GROW_STEPS {
        let mut next = Vec::new();
        for (f, excess) in &frontier {
            for dy in -1isize..=1 {
                for dx in -1isize..=1 {
                    let Some((nx, ny)) = view.step(f.x as usize, f.y as usize, dx, dy).filter(|&(nx, ny)| view.inner(nx, ny)) else {
                        continue;
                    };
                    for ns in 0..view.cpp {
                        let fix = Fix { x: nx as u32, y: ny as u32, s: ns as u8 };
                        if have.contains(&fix) {
                            continue;
                        }
                        let Some(m) = base(nx, ny, ns, &have, &mut buf) else { continue };
                        let sigma = noise.get(view.colour(nx, ny, ns)).copied().unwrap_or(FALLBACK_SIGMA);
                        let e = view.val(nx, ny, ns) - m;
                        // (a saturated defect blooms into its neighbours: a halo far fainter than itself, still a
                        // bright ring on a dark exposure)
                        if e > (excess / GROW_EXCESS_DIV).max(GROW_SIGMAS * sigma).max(MIN_LIT_EXCESS) && e > GROW_LEVEL_SHARE * m.max(0.0) {
                            have.insert(fix);
                            out.push(fix);
                            next.push((fix, e));
                        }
                    }
                }
            }
        }
        if next.is_empty() {
            break;
        }
        if out.len() > grow_cap(seeds.len()) {
            // (still finding more, and a step left to take: that is what the cap cut short)
            truncated = step + 1 < GROW_STEPS;
            break;
        }
        frontier = next;
    }
    Grown { fixes: out, truncated }
}

/// Replace each sample in `fixes` with the median of its same-colour neighbours that aren't in `fixes` themselves
/// (the mean of the middle pair for an even count, see [`crate::robust`]; it lies between the neighbours' extremes, so
/// the replacement is never a defect by the detector's own measure). Samples outside the active area's inner part
/// (3 pixels in from its edge), with an index or sample number outside the data, or with no usable neighbour, are left.
/// A sample listed twice is written once. Returns how many distinct samples were written (a replacement equal to the
/// old value counts: the samples *rewritten*, not the ones that changed).
pub fn correct(raw: &mut RawImage, fixes: &[Fix]) -> usize {
    if fixes.is_empty() {
        return 0;
    }
    let new: Vec<(usize, f32)> = {
        let Some(view) = View::new(raw) else { return 0 };
        let known: Known = fixes.iter().copied().collect();
        let mut written: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let mut buf = Vec::with_capacity(8);
        fixes
            .iter()
            .filter_map(|f| {
                let (x, y, s) = (f.x as usize, f.y as usize, f.s as usize);
                if s >= view.cpp || !view.inner(x, y) {
                    return None;
                }
                view.neighbours_except(x, y, s, Some(&known), &mut buf);
                // (None for no usable neighbour: the sample is left as it is)
                let med = median_mid_mean_sorted(&buf)?;
                let i = view.index(x, y, s)?;
                // (a sample listed twice gets the same value both times: write it once)
                written.insert(i).then_some((i, view.site(x, y, s).raw_of(med)))
            })
            .collect()
    };
    let mut n = 0;
    match &mut raw.data {
        RawData::U16(v) => {
            for (i, val) in new {
                if let Some(d) = v.get_mut(i) {
                    *d = val.round().clamp(0.0, 65535.0) as u16;
                    n += 1;
                }
            }
        }
        RawData::F32(v) => {
            for (i, val) in new {
                if let Some(d) = v.get_mut(i) {
                    *d = val;
                    n += 1;
                }
            }
        }
    }
    n
}

/// How many samples [`sample_fingerprint`] reads.
const FINGERPRINT_SAMPLES: usize = 64;

/// A cheap fingerprint of a photo's samples: 64 values spread over the active area, for telling shots apart. The area is
/// clipped to the frame first (a hostile one, wrapping or reaching past the data, reads what lies inside the frame, or
/// nothing), every position is formed with checked arithmetic, and a sample that can't be read counts as 0: the result
/// never panics, and two photos only collide when their sampled values do. The value for an active area inside the frame is
/// what it has always been (stored in the sensor maps).
pub fn sample_fingerprint(raw: &RawImage) -> u64 {
    let a = raw.active_area.clipped(raw.width, raw.height);
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for k in 0..FINGERPRINT_SAMPLES {
        // (the `% 64` and `/ 63` spread the 64 samples over the area's width and height: the first and last row and column included)
        let at = |origin: usize, extent: usize, step: usize| {
            extent.saturating_sub(1).checked_mul(step)?.checked_div(FINGERPRINT_SAMPLES - 1)?.checked_add(origin)
        };
        let i = at(a.x, a.width, (k * 37) % FINGERPRINT_SAMPLES)
            .zip(at(a.y, a.height, k))
            // (a position outside the frame, past the end of its row or below the last, reads nothing)
            .filter(|&(x, y)| x < raw.width && y < raw.height)
            .and_then(|(x, y)| y.checked_mul(raw.width)?.checked_add(x)?.checked_mul(raw.cpp));
        let v = match (&raw.data, i) {
            (RawData::U16(v), Some(i)) => v.get(i).map_or(0, |&v| u64::from(v)),
            (RawData::F32(v), Some(i)) => v.get(i).map_or(0, |v| u64::from(v.to_bits())),
            (_, None) => 0,
        };
        h = (h ^ v).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[cfg(test)]
pub(crate) mod tests;
