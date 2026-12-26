// Ported from RADcamProfiles (github.com/OneSlips/RADcamProfiles, commit dd8003f, crates/engine/src/reference/mod.rs),
// Copyright (c) 2026 RAD Films - Roman Alurkoff, MIT; relicensed MIT OR Apache-2.0 by its author.
// Modified by the porting contributors (2026): the ColorChecker 24 (before Nov 2014) only, the app's frame type.
//! Built-in chart definitions (D50 CIELAB), patch-grid geometry ([`ChartCorners`]), and un-demosaiced raw measurement.
//! External charts are loaded via [`file`].

use std::borrow::Cow;

use crate::color;
use crate::frame::RawFrame;
use crate::linalg::Vec3;
use crate::profile::CLIP_LEVEL;
use crate::target::{Patch, PatchSet};
use lcc_geom::{Homography, Point};

/// How much longer than it should be the short way of a grid may look (perspective) before the quarter turn is taken
/// to be wrong: the charts are 1.5 to 1.
pub const SHAPE_SLACK: f64 = 1.2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub columns: usize,
    pub rows: usize,
}

impl Layout {
    pub fn patches(self) -> usize {
        self.columns * self.rows
    }

    /// The grid as it lies in the frame after `turns` quarter turns: an odd number swaps columns and rows.
    pub fn turned(self, turns: u8) -> Layout {
        if turns % 2 == 1 { Layout { columns: self.rows, rows: self.columns } } else { self }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChartPatch {
    pub id: Cow<'static, str>,
    pub name: Cow<'static, str>,
    /// Reference CIELAB under D50.
    pub lab: [f64; 3],
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chart {
    pub key: Cow<'static, str>,
    pub name: Cow<'static, str>,
    pub source: Cow<'static, str>,
    pub layout: Layout,
    /// Row-major from top-left.
    pub patches: Cow<'static, [ChartPatch]>,
    /// False if reference file has ambiguous row/col axis; triggers transposed search.
    pub reading_known: bool,
}

impl Chart {
    /// Neutral patch IDs (`|a*|, |b*| < 4`, `L*` in `25..=85`).
    pub fn mid_grey_ids(&self) -> Vec<&str> {
        self.patches
            .iter()
            .filter(|p| p.lab[1].abs() < 4.0 && p.lab[2].abs() < 4.0 && (25.0..=85.0).contains(&p.lab[0]))
            .map(|p| p.id.as_ref())
            .collect()
    }

    /// Swap rows and columns.
    pub fn transposed(&self) -> Chart {
        let Layout { columns, rows } = self.layout;
        let mut patches = Vec::with_capacity(self.patches.len());
        for row in 0..columns {
            for column in 0..rows {
                if let Some(patch) = self.patches.get(column * columns + row) {
                    patches.push(patch.clone());
                }
            }
        }
        Chart {
            key: Cow::Owned(format!("{}-transposed", self.key)),
            name: self.name.clone(),
            source: self.source.clone(),
            layout: Layout { columns: rows, rows: columns },
            patches: Cow::Owned(patches),
            reading_known: self.reading_known,
        }
    }
}

macro_rules! patch {
    ($id:literal, $name:literal, $l:expr, $a:expr, $b:expr) => {
        ChartPatch { id: Cow::Borrowed($id), name: Cow::Borrowed($name), lab: [$l, $a, $b] }
    };
}

/// X-Rite ColorChecker 24 (pre-Nov 2014); GretagMacbeth/ArgyllCMS `ColorChecker.cie` D50 values.
pub static COLORCHECKER_CLASSIC: Chart = Chart {
    key: Cow::Borrowed("cc24"),
    name: Cow::Borrowed("ColorChecker 24, made before Nov 2014"),
    source: Cow::Borrowed("X-Rite's published values for the ColorChecker Classic, Mini and Passport made before November 2014"),
    layout: Layout { columns: 6, rows: 4 },
    patches: Cow::Borrowed(&[
        patch!("A01", "Dark Skin", 37.99, 13.56, 14.06),
        patch!("A02", "Light Skin", 65.71, 18.13, 17.81),
        patch!("A03", "Blue Sky", 49.93, -4.88, -21.93),
        patch!("A04", "Foliage", 43.14, -13.10, 21.91),
        patch!("A05", "Blue Flower", 55.11, 8.84, -25.40),
        patch!("A06", "Bluish Green", 70.72, -33.40, -0.20),
        patch!("B01", "Orange", 62.66, 36.07, 57.10),
        patch!("B02", "Purplish Blue", 40.02, 10.41, -45.96),
        patch!("B03", "Moderate Red", 51.12, 48.24, 16.25),
        patch!("B04", "Purple", 30.33, 22.98, -21.59),
        patch!("B05", "Yellow Green", 72.53, -23.71, 57.26),
        patch!("B06", "Orange Yellow", 71.94, 19.36, 67.86),
        patch!("C01", "Blue", 28.78, 14.18, -50.30),
        patch!("C02", "Green", 55.26, -38.34, 31.37),
        patch!("C03", "Red", 42.10, 53.38, 28.19),
        patch!("C04", "Yellow", 81.73, 4.04, 79.82),
        patch!("C05", "Magenta", 51.94, 49.99, -14.57),
        patch!("C06", "Cyan", 51.04, -28.63, -28.64),
        patch!("D01", "White", 96.54, -0.43, 1.19),
        patch!("D02", "Neutral 8", 81.26, -0.64, -0.34),
        patch!("D03", "Neutral 6.5", 66.77, -0.73, -0.50),
        patch!("D04", "Neutral 5", 50.87, -0.15, -0.27),
        patch!("D05", "Neutral 3.5", 35.66, -0.42, -1.23),
        patch!("D06", "Black", 20.46, -0.08, -0.97),
    ]),
    reading_known: true,
};

/// Datacolor SpyderCHECKR 24 (cols E..H of SpyderCHECKR 48); Datacolor published values (D50 assumed).
pub static SPYDERCHECKR_24: Chart = Chart {
    key: Cow::Borrowed("spyder24"),
    name: Cow::Borrowed("SpyderCHECKR 24"),
    source: Cow::Borrowed("Datacolor's published values for the SpyderCHECKR 24 (columns E to H of the SpyderCHECKR 48), D50 assumed"),
    layout: Layout { columns: 4, rows: 6 },
    patches: Cow::Borrowed(&[
        patch!("1E", "Card White", 96.04, 2.16, 2.60),
        patch!("1F", "Primary Cyan", 47.12, -32.50, -28.75),
        patch!("1G", "Primary Orange", 60.94, 38.21, 61.31),
        patch!("1H", "Aqua", 70.19, -31.90, 1.98),
        patch!("2E", "20% Gray", 80.44, 1.17, 2.05),
        patch!("2F", "Primary Magenta", 50.49, 53.45, -13.55),
        patch!("2G", "Blueprint", 37.80, 7.30, -43.04),
        patch!("2H", "Lavender", 54.38, 8.84, -25.71),
        patch!("3E", "40% Gray", 65.52, 0.69, 1.86),
        patch!("3F", "Primary Yellow", 83.61, 3.36, 87.02),
        patch!("3G", "Pink", 49.81, 48.50, 15.76),
        patch!("3H", "Evergreen", 42.03, -15.80, 22.93),
        patch!("4E", "60% Gray", 49.62, 0.58, 1.56),
        patch!("4F", "Primary Red", 41.05, 60.75, 31.17),
        patch!("4G", "Violet", 28.88, 19.36, -24.48),
        patch!("4H", "Steel Blue", 48.82, -5.11, -23.08),
        patch!("5E", "80% Gray", 33.55, 0.35, 1.40),
        patch!("5F", "Primary Green", 54.14, -40.80, 34.75),
        patch!("5G", "Apple Green", 72.45, -23.60, 60.47),
        patch!("5H", "Classic Light Skin", 65.10, 18.14, 18.68),
        patch!("6E", "Card Black", 16.91, 1.43, -0.81),
        patch!("6F", "Primary Blue", 24.75, 13.78, -49.48),
        patch!("6G", "Sunflower", 71.65, 23.74, 72.28),
        patch!("6H", "Classic Dark Skin", 36.13, 14.15, 15.78),
    ]),
    reading_known: true,
};

pub static CHARTS: &[&Chart] = &[&COLORCHECKER_CLASSIC, &SPYDERCHECKR_24];

pub fn by_key(key: &str) -> Option<&'static Chart> {
    CHARTS.iter().copied().find(|chart| chart.key == key)
}

fn d50() -> Vec3 {
    crate::color::D50
}

/// Outer corners of the patch grid (not card border) in frame pixels, clockwise from top-left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChartCorners {
    pub top_left: [f64; 2],
    pub top_right: [f64; 2],
    pub bottom_right: [f64; 2],
    pub bottom_left: [f64; 2],
}

impl ChartCorners {
    pub fn from_rect(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { top_left: [x, y], top_right: [x + width, y], bottom_right: [x + width, y + height], bottom_left: [x, y + height] }
    }

    pub fn whole_frame(frame: &RawFrame) -> Self {
        let pw = frame.width as f64;
        let ph = frame.height as f64;
        Self::from_rect(0.0, 0.0, pw, ph)
    }

    /// Relabel corner ring `turns` quarter turns CW (geometry unchanged).
    pub fn rotated_quarter(self, turns: u8) -> Self {
        let mut corners = self;
        for _ in 0..(turns % 4) {
            corners = Self {
                top_left: corners.bottom_left,
                top_right: corners.top_left,
                bottom_right: corners.top_right,
                bottom_left: corners.bottom_right,
            };
        }
        corners
    }

    /// True when mean vertical side > mean horizontal side.
    pub fn is_portrait(&self) -> bool {
        let width = (distance(self.top_left, self.top_right) + distance(self.bottom_left, self.bottom_right)) / 2.0;
        let height = (distance(self.top_left, self.bottom_left) + distance(self.top_right, self.bottom_right)) / 2.0;
        height > width
    }

    /// Quarter-turn candidates matching aspect parity (`[0, 2]` or `[1, 3]`).
    pub fn plausible_turns(&self, chart: &Chart) -> [u8; 2] {
        let chart_portrait = chart.layout.rows > chart.layout.columns;
        if self.is_portrait() != chart_portrait { [1, 3] } else { [0, 2] }
    }

    /// Clockwise from `top_left`.
    pub fn points(&self) -> [[f64; 2]; 4] {
        [self.top_left, self.top_right, self.bottom_right, self.bottom_left]
    }

    /// True if the grid's shape says `turns` is a quarter turn out: it is clearly (by more than [`SHAPE_SLACK`])
    /// wider than tall where the chart so turned is taller than wide, or the other way round.
    pub fn contradicts_turns(&self, chart: &Chart, turns: u8) -> bool {
        let width = (distance(self.top_left, self.top_right) + distance(self.bottom_left, self.bottom_right)) / 2.0;
        let height = (distance(self.top_left, self.bottom_left) + distance(self.top_right, self.bottom_right)) / 2.0;
        let layout = chart.layout.turned(turns);
        if layout.rows > layout.columns { width > height * SHAPE_SLACK } else { height > width * SHAPE_SLACK }
    }

    /// True if all edges >= 8 px, the quadrilateral is strictly convex (non-self-intersecting) and its corners go
    /// round clockwise on screen (the other way round is a mirrored grid, which no chart is).
    pub fn is_usable(&self) -> bool {
        let p = self.points();
        for i in 0..4 {
            let a = p[i];
            let b = p[(i + 1) % 4];
            let length = ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt();
            if length < 8.0 {
                return false;
            }
        }
        let cross = |o: [f64; 2], a: [f64; 2], b: [f64; 2]| (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0]);
        (0..4).all(|i| cross(p[i], p[(i + 1) % 4], p[(i + 2) % 4]) > 0.0)
    }

    /// Where the grid's point `(u, v)` (each `0..=1`, from the top left) lies in the frame. A chart is flat, so
    /// the four corners fix a perspective view of it (the same mapping `lcc_geom` and the colour fit use); corners
    /// that fix none (three in a line) are interpolated.
    pub fn point(&self, u: f64, v: f64) -> [f64; 2] {
        let unit = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].map(|(x, y)| Point::new(x, y));
        let quad = self.points().map(|[x, y]| Point::new(x, y));
        match Homography::from_quads(&unit, &quad) {
            Some(h) => {
                let p = h.apply(Point::new(u, v));
                [p.x, p.y]
            }
            None => lerp(lerp(self.top_left, self.top_right, u), lerp(self.bottom_left, self.bottom_right, u), v),
        }
    }

    /// Centre of patch `index` in `layout`.
    pub fn patch_centre(&self, layout: Layout, index: usize) -> [f64; 2] {
        let columns = layout.columns.max(1);
        let rows = layout.rows.max(1);
        let column = (index % columns) as f64;
        let row = (index / columns) as f64;
        self.point((column + 0.5) / columns as f64, (row + 0.5) / rows as f64)
    }

    /// Half-extent `[hx, hy]` in frame pixels for `fraction` of a cell (`centre - extent .. centre + extent`).
    pub fn patch_extent(&self, layout: Layout, fraction: f64) -> [f64; 2] {
        let columns = layout.columns.max(1) as f64;
        let rows = layout.rows.max(1) as f64;
        let top_width = distance(self.top_left, self.top_right) / columns;
        let bottom_width = distance(self.bottom_left, self.bottom_right) / columns;
        let left_height = distance(self.top_left, self.bottom_left) / rows;
        let right_height = distance(self.top_right, self.bottom_right) / rows;
        let cell_width = top_width.max(bottom_width) * fraction;
        let cell_height = left_height.max(right_height) * fraction;
        [cell_width / 2.0, cell_height / 2.0]
    }
}

fn lerp(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
}

#[derive(Debug, Clone)]
pub struct ChartMeasurement {
    /// Camera-native mean RGB per patch (reading order).
    pub camera_rgb: Vec<Vec3>,
    /// Reference XYZ under fitting illuminant.
    pub reference_xyz: Vec<Vec3>,
    pub ids: Vec<String>,
    /// Max-over-channels relative std dev per patch; `INFINITY` if 0 samples or no channel has any signal.
    pub variation: Vec<f64>,
    pub sample_counts: Vec<usize>,
    /// Blown patches, from the pixels as read: the mean or at least [`CLIPPED_SHARE`] of the pixels reach
    /// [`CLIP_LEVEL`]. Light corrections leave it as it is.
    pub clipped: Vec<bool>,
}

/// The share of a patch's pixels at [`CLIP_LEVEL`] or above that makes the patch count as blown.
pub const CLIPPED_SHARE: f64 = 0.02;

impl ChartMeasurement {
    /// Convert to `PatchSet` Bradford-adapted from D50 to `illuminant_white`.
    pub fn to_patch_set(&self, illuminant_white: Vec3) -> PatchSet {
        let mut set = PatchSet::new();
        set.white_level_fractions = true;
        let adapt = color::white_map(color::Cat::Bradford, d50(), illuminant_white);
        for index in 0..self.ids.len() {
            let lab = self.reference_lab(index);
            let xyz_d50 = color::lab_to_xyz(lab, d50());
            let xyz = adapt * xyz_d50;
            let mut patch = Patch::new(self.ids[index].clone());
            patch.xyz = xyz;
            patch.cam = self.camera_rgb[index];
            patch.clipped = self.is_clipped(index);
            set.push(patch, None);
        }
        set
    }

    /// Whether patch `index` is blown.
    pub fn is_clipped(&self, index: usize) -> bool {
        self.clipped.get(index).copied().unwrap_or(false)
    }

    /// Recover D50 CIELAB from `reference_xyz`.
    pub fn reference_lab(&self, index: usize) -> Vec3 {
        let xyz = self.reference_xyz[index];
        let adapt = color::white_map(color::Cat::Bradford, xyz_white(), d50());
        color::xyz_to_lab(adapt * xyz, d50())
    }
}

fn xyz_white() -> Vec3 {
    d50()
}

/// Map `(frame_row, frame_column)` (in rotated grid) under `turns` CW quarter turns to `(chart_row, chart_column)` (pure rotation).
pub fn chart_cell(turns: u8, frame_row: usize, frame_column: usize, chart_rows: usize, chart_columns: usize) -> (usize, usize) {
    let last_row = chart_rows.saturating_sub(1);
    let last_column = chart_columns.saturating_sub(1);
    match turns % 4 {
        1 => (last_row.saturating_sub(frame_column), frame_row),
        2 => (last_row.saturating_sub(frame_row), last_column.saturating_sub(frame_column)),
        3 => (frame_column, last_column.saturating_sub(frame_row)),
        _ => (frame_row, frame_column),
    }
}

/// Sample un-demosaiced camera-native RGB for upright chart (`quarter_turns = 0`).
pub fn measure(frame: &RawFrame, chart: &Chart, corners: &ChartCorners, sample_fraction: f64) -> ChartMeasurement {
    measure_rotated(frame, chart, corners, sample_fraction, 0)
}

/// Sample un-demosaiced camera-native RGB with screen-order `corners` and `quarter_turns` CW (`0..4`; odd turns transpose `layout`).
pub fn measure_rotated(frame: &RawFrame, chart: &Chart, corners: &ChartCorners, sample_fraction: f64, quarter_turns: u8) -> ChartMeasurement {
    let turns = quarter_turns % 4;
    let layout = chart.layout.turned(turns);
    let count = layout.patches();

    let mut camera_rgb = Vec::with_capacity(count);
    let mut variation = Vec::with_capacity(count);
    let mut sample_counts = Vec::with_capacity(count);
    let mut clipped = Vec::with_capacity(count);
    let mut ids = Vec::with_capacity(count);
    let mut reference_xyz = Vec::with_capacity(count);

    let extent = corners.patch_extent(layout, sample_fraction);
    let chart_columns = chart.layout.columns.max(1);

    for index in 0..count {
        let frame_row = index / layout.columns.max(1);
        let frame_column = index % layout.columns.max(1);
        let chart_rows = chart.layout.rows;
        let (chart_row, chart_column) = chart_cell(turns, frame_row, frame_column, chart_rows, chart_columns);
        let chart_index = (chart_row * chart_columns + chart_column).min(count - 1);
        let centre = corners.patch_centre(layout, index);
        let values = match frame.window(centre, extent) {
            Some(window) => frame.block_means(1, window).0,
            None => Vec::new(),
        };
        let mut sums = [0.0f64; 3];
        let mut sums_sq = [0.0f64; 3];
        let n = values.len();
        let mut blown = 0usize;
        for value in &values {
            if value.max() >= CLIP_LEVEL {
                blown += 1;
            }
            for c in 0..3 {
                sums[c] += value.v[c];
                sums_sq[c] += value.v[c] * value.v[c];
            }
        }

        let mut mean = [0.0f64; 3];
        let mut spread = 0.0f64;
        // a patch with no signal at all has no evenness to speak of
        let mut signal = false;
        if n > 0 {
            for c in 0..3 {
                mean[c] = sums[c] / n as f64;
                let var = (sums_sq[c] / n as f64 - mean[c] * mean[c]).max(0.0);
                if mean[c] > 0.0 {
                    signal = true;
                    spread = spread.max(var.sqrt() / mean[c]);
                }
            }
        }
        if !signal {
            spread = f64::INFINITY;
        }

        camera_rgb.push(Vec3::new(mean[0], mean[1], mean[2]));
        variation.push(spread);
        sample_counts.push(n);
        clipped.push(mean.iter().any(|v| *v >= CLIP_LEVEL) || (n > 0 && blown as f64 >= CLIPPED_SHARE * n as f64));
        let patch = &chart.patches[chart_index];
        ids.push(patch.id.to_string());
        reference_xyz.push(color::lab_to_xyz(Vec3::new(patch.lab[0], patch.lab[1], patch.lab[2]), d50()));
    }

    ChartMeasurement { camera_rgb, reference_xyz, ids, variation, sample_counts, clipped }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_patch_with_no_signal_is_not_taken_for_an_even_one() {
        let black = crate::frame::RawFrame::from_rgb(120, 80, vec![[0.0; 3]; 9600]).unwrap();
        let measured = super::measure(&black, &super::COLORCHECKER_CLASSIC, &super::ChartCorners::from_rect(0.0, 0.0, 120.0, 80.0), 0.6);
        assert!(measured.variation.iter().all(|v| v.is_infinite()), "{:?}", measured.variation);
    }

    use super::*;

    #[test]
    fn the_classic_chart_has_its_patches() {
        assert_eq!(COLORCHECKER_CLASSIC.layout.patches(), 24);
        assert_eq!(COLORCHECKER_CLASSIC.patches.len(), 24);
        assert_eq!(COLORCHECKER_CLASSIC.patches[0].id, "A01");
        assert_eq!(COLORCHECKER_CLASSIC.patches[5].id, "A06");
        assert_eq!(COLORCHECKER_CLASSIC.patches[6].id, "B01");
        assert_eq!(COLORCHECKER_CLASSIC.patches[23].id, "D06");
        for patch in &COLORCHECKER_CLASSIC.patches[18..] {
            assert!(patch.lab[1].abs() < 1.5, "{} is not neutral", patch.id);
            assert!(patch.lab[2].abs() < 1.5, "{} is not neutral", patch.id);
        }
        for pair in COLORCHECKER_CLASSIC.patches[18..].windows(2) {
            assert!(pair[0].lab[0] > pair[1].lab[0], "{:?}", pair);
        }
    }

    #[test]
    fn every_rotation_visits_every_patch_once() {
        let chart = &COLORCHECKER_CLASSIC;
        let chart_columns = chart.layout.columns;
        let chart_rows = chart.layout.rows;
        for turns in 0..4u8 {
            let layout = if turns % 2 == 1 { Layout { columns: chart_rows, rows: chart_columns } } else { chart.layout };
            let mut seen = vec![false; chart.layout.patches()];
            for index in 0..layout.patches() {
                let frame_row = index / layout.columns;
                let frame_column = index % layout.columns;
                let (chart_row, chart_column) = chart_cell(turns, frame_row, frame_column, chart_rows, chart_columns);
                assert!(chart_row < chart_rows && chart_column < chart_columns, "turn {turns} cell {index} gave ({chart_row},{chart_column})");
                let chart_index = chart_row * chart_columns + chart_column;
                assert!(!seen[chart_index], "turn {turns}: patch {} visited twice", chart.patches[chart_index].id);
                seen[chart_index] = true;
            }
            assert!(seen.iter().all(|s| *s), "turn {turns} missed a patch");
        }
    }

    #[test]
    fn the_cell_mapping_inverts_a_true_rotation() {
        let (rows, columns) = (4usize, 6usize);
        for turns in 0..4u8 {
            for r in 0..rows {
                for c in 0..columns {
                    let (mut x, mut y) = (c as f64 + 0.5, r as f64 + 0.5);
                    let (mut w, mut h) = (columns as f64, rows as f64);
                    for _ in 0..turns {
                        let (nx, ny) = (h - y, x);
                        x = nx;
                        y = ny;
                        std::mem::swap(&mut w, &mut h);
                    }
                    let (frame_column, frame_row) = (x.floor() as usize, y.floor() as usize);
                    assert_eq!(
                        chart_cell(turns, frame_row, frame_column, rows, columns),
                        (r, c),
                        "turn {turns}: patch ({r},{c}) landed in frame cell ({frame_row},{frame_column})"
                    );
                }
            }
        }
        let a01 = |turns: u8| -> (usize, usize) {
            let (fr, fc) = if turns % 2 == 1 { (6, 4) } else { (4, 6) };
            for row in 0..fr {
                for col in 0..fc {
                    if chart_cell(turns, row, col, rows, columns) == (0, 0) {
                        return (row, col);
                    }
                }
            }
            panic!("A01 is nowhere")
        };
        assert_eq!(a01(0), (0, 0), "upright: top left");
        assert_eq!(a01(1), (0, 3), "clockwise: top right");
        assert_eq!(a01(2), (3, 5), "half turn: bottom right");
        assert_eq!(a01(3), (5, 0), "anticlockwise: bottom left");
    }

    #[test]
    fn the_pin_shape_decides_the_parity() {
        let landscape = ChartCorners::from_rect(0.0, 0.0, 600.0, 400.0);
        let portrait = ChartCorners::from_rect(0.0, 0.0, 400.0, 600.0);
        assert_eq!(landscape.plausible_turns(&COLORCHECKER_CLASSIC), [0, 2]);
        assert_eq!(portrait.plausible_turns(&COLORCHECKER_CLASSIC), [1, 3]);
    }

    #[test]
    fn rotating_the_corners_moves_the_same_points_round_the_ring() {
        let corners = ChartCorners::from_rect(0.0, 0.0, 60.0, 40.0);
        let once = corners.rotated_quarter(1);
        assert_eq!(once.top_right, corners.top_left);
        assert_eq!(once.top_left, corners.bottom_left);
        assert_eq!(once.bottom_left, corners.bottom_right);
        assert_eq!(corners.rotated_quarter(4), corners);
        assert_eq!(distance(once.top_left, once.top_right), distance(corners.top_left, corners.bottom_left));
        assert!(once.is_usable());
    }

    #[test]
    fn rotating_swaps_which_way_the_grid_is_read() {
        let layout = Layout { columns: 6, rows: 4 };
        let swapped = Layout { columns: 4, rows: 6 };
        let corners = ChartCorners::from_rect(0.0, 0.0, 120.0, 80.0);
        let rotated = corners.rotated_quarter(1);
        assert_eq!(rotated.top_right, corners.top_left);
        assert_eq!(rotated.top_left, corners.bottom_left);
        let first = rotated.patch_centre(swapped, 0);
        let second = rotated.patch_centre(swapped, 1);
        assert!((second[1] - first[1]).abs() > (second[0] - first[0]).abs(), "the turned grid should step along y: {first:?} then {second:?}");
        let first = corners.patch_centre(layout, 0);
        let second = corners.patch_centre(layout, 1);
        assert!((second[0] - first[0]).abs() > (second[1] - first[1]).abs(), "the unturned grid should step along x: {first:?} then {second:?}");
        for p in [corners.patch_centre(layout, 23), rotated.patch_centre(swapped, 23)] {
            assert!(p[0] >= 0.0 && p[0] <= 120.0, "{p:?}");
            assert!(p[1] >= 0.0 && p[1] <= 80.0, "{p:?}");
        }
    }

    #[test]
    fn charts_are_found_by_key() {
        assert!(by_key("cc24").is_some());
        assert!(by_key("nope").is_none());
        assert_eq!(by_key("cc24").unwrap().name, "ColorChecker 24, made before Nov 2014");
        for chart in CHARTS {
            assert_eq!(by_key(&chart.key), Some(*chart));
            assert_eq!(chart.patches.len(), chart.layout.patches(), "{}", chart.name);
            assert!(chart.reading_known);
        }
    }

    #[test]
    fn transposing_twice_is_the_identity_and_swaps_the_counts() {
        let turned = COLORCHECKER_CLASSIC.transposed();
        assert_eq!(turned.layout, Layout { columns: 4, rows: 6 });
        assert_eq!(turned.patches[1].id, "B01");
        assert_eq!(turned.patches[4].id, "A02");
        let back = turned.transposed();
        assert_eq!(back.patches, COLORCHECKER_CLASSIC.patches);
        assert_eq!(back.layout, COLORCHECKER_CLASSIC.layout);
    }

    #[test]
    fn a_grid_contradicts_a_quarter_turn_only_when_clearly_the_wrong_way_round() {
        let chart = &COLORCHECKER_CLASSIC;
        for (width, height, wrong_upright, wrong_turned) in [
            (300.0, 200.0, false, true),
            (200.0, 300.0, true, false),
            (100.0, 119.0, false, false),
            (100.0, 121.0, true, false),
            (119.0, 100.0, false, false),
            (121.0, 100.0, false, true),
        ] {
            let corners = ChartCorners::from_rect(0.0, 0.0, width, height);
            assert_eq!(corners.contradicts_turns(chart, 0), wrong_upright, "{width} x {height}");
            assert_eq!(corners.contradicts_turns(chart, 2), wrong_upright, "{width} x {height}");
            assert_eq!(corners.contradicts_turns(chart, 1), wrong_turned, "{width} x {height}");
            assert_eq!(corners.contradicts_turns(chart, 3), wrong_turned, "{width} x {height}");
        }
    }

    #[test]
    fn a_grid_seen_at_an_angle_is_placed_in_perspective() {
        // nearer side longer: the grid's middle is where the diagonals cross, not the corners' average (50, 50)
        let corners = ChartCorners { top_left: [0.0, 0.0], top_right: [100.0, 20.0], bottom_right: [100.0, 80.0], bottom_left: [0.0, 100.0] };
        let middle = corners.patch_centre(Layout { columns: 1, rows: 1 }, 0);
        assert!((middle[0] - 62.5).abs() < 1e-9 && (middle[1] - 50.0).abs() < 1e-9, "{middle:?}");
        for (point, (u, v)) in corners.points().iter().zip([(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]) {
            let got = corners.point(u, v);
            assert!((got[0] - point[0]).abs() < 1e-9 && (got[1] - point[1]).abs() < 1e-9, "{got:?} vs {point:?}");
        }
        // corners that fix no view are interpolated, and stay finite
        let line = ChartCorners { top_left: [0.0, 0.0], top_right: [10.0, 0.0], bottom_right: [20.0, 0.0], bottom_left: [30.0, 0.0] };
        assert!(line.point(0.5, 0.5).iter().all(|v| v.is_finite()));
    }

    #[test]
    fn a_rectangle_places_the_first_and_last_patch_centres() {
        let corners = ChartCorners::from_rect(0.0, 0.0, 600.0, 400.0);
        let first = corners.patch_centre(COLORCHECKER_CLASSIC.layout, 0);
        assert!((first[0] - 50.0).abs() < 1e-9, "{first:?}");
        assert!((first[1] - 50.0).abs() < 1e-9, "{first:?}");
        let sixth = corners.patch_centre(COLORCHECKER_CLASSIC.layout, 5);
        assert!((sixth[0] - 550.0).abs() < 1e-9, "{sixth:?}");
        let last = corners.patch_centre(COLORCHECKER_CLASSIC.layout, 23);
        assert!((last[0] - 550.0).abs() < 1e-9, "{last:?}");
        assert!((last[1] - 350.0).abs() < 1e-9, "{last:?}");
    }

    #[test]
    fn a_tilted_quadrilateral_still_places_patches_inside_itself() {
        let corners = ChartCorners { top_left: [100.0, 100.0], top_right: [500.0, 140.0], bottom_right: [470.0, 480.0], bottom_left: [120.0, 500.0] };
        assert!(corners.is_usable());
        for index in 0..24 {
            let p = corners.patch_centre(COLORCHECKER_CLASSIC.layout, index);
            assert!(p[0] > 100.0 && p[0] < 500.0, "patch {index} at {p:?}");
            assert!(p[1] > 100.0 && p[1] < 500.0, "patch {index} at {p:?}");
        }
        let a = corners.patch_centre(COLORCHECKER_CLASSIC.layout, 0);
        let b = corners.patch_centre(COLORCHECKER_CLASSIC.layout, 1);
        assert!(b[0] > a[0], "{a:?} then {b:?}");
    }

    #[test]
    fn a_collapsed_or_crossed_quadrilateral_is_rejected() {
        let collapsed = ChartCorners::from_rect(0.0, 0.0, 4.0, 400.0);
        assert!(!collapsed.is_usable());
        let crossed = ChartCorners { top_left: [0.0, 0.0], top_right: [100.0, 0.0], bottom_right: [0.0, 100.0], bottom_left: [100.0, 100.0] };
        assert!(!crossed.is_usable());
    }

    #[test]
    fn the_sample_extent_shrinks_with_the_fraction() {
        let corners = ChartCorners::from_rect(0.0, 0.0, 600.0, 400.0);
        let half = corners.patch_extent(COLORCHECKER_CLASSIC.layout, 0.5);
        assert!((half[0] - 25.0).abs() < 1e-9, "{half:?}");
        assert!((half[1] - 25.0).abs() < 1e-9, "{half:?}");
        let full = corners.patch_extent(COLORCHECKER_CLASSIC.layout, 1.0);
        assert!((full[0] - 50.0).abs() < 1e-9, "{full:?}");
        assert!((full[1] - 50.0).abs() < 1e-9, "{full:?}");
    }

    #[test]
    fn the_reference_values_convert_to_the_published_lab() {
        let xyz = color::lab_to_xyz(Vec3::new(96.54, -0.43, 1.19), d50());
        let back = color::xyz_to_lab(xyz, d50());
        assert!((back.v[0] - 96.54).abs() < 1e-9, "{back:?}");
        assert!((back.v[1] + 0.43).abs() < 1e-9, "{back:?}");
        assert!((back.v[2] - 1.19).abs() < 1e-9, "{back:?}");
    }
}
