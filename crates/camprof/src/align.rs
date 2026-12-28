// Ported from RADcamProfiles (github.com/OneSlips/RADcamProfiles, commit dd8003f, crates/engine/src/align.rs),
// Copyright (c) 2026 RAD Films - Roman Alurkoff, MIT; relicensed MIT OR Apache-2.0 by its author.
// Modified by the porting contributors (2026): no panics on bad input, the app's frame type.
//! Refine chart placement by minimising within-patch spread; resolve 180-deg ambiguity via matrix fit error.

use crate::frame::RawFrame;
use crate::profile::{self, FitOptions};
use crate::reference::{self, Chart, ChartCorners, ChartMeasurement};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    /// Patch-grid corners in half-resolution frame pixels.
    pub corners: ChartCorners,
    /// Clockwise quarter turns (0..4).
    pub quarter_turns: u8,
    /// Mean within-patch relative spread (`< ~0.05` on aligned clean frames).
    pub variation: f64,
}

/// Mean within-patch relative spread; `INFINITY` if any patch is non-finite/empty.
pub fn mean_variation(measurement: &ChartMeasurement) -> f64 {
    let finite: Vec<f64> = measurement.variation.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() {
        return f64::INFINITY;
    }
    if finite.len() != measurement.variation.len() {
        return f64::INFINITY;
    }
    finite.iter().sum::<f64>() / finite.len() as f64
}

/// Luma coefficient of variation over the patches: how much the grid's cells differ from each other.
fn contrast(measurement: &ChartMeasurement) -> f64 {
    let [wr, wg, wb] = lcc_color::LUMA_709.map(f64::from);
    let levels: Vec<f64> = measurement.camera_rgb.iter().map(|v| wr * v.v[0] + wg * v.v[1] + wb * v.v[2]).filter(|v| v.is_finite()).collect();
    if levels.len() < 2 {
        return 0.0;
    }
    let mean = levels.iter().sum::<f64>() / levels.len() as f64;
    if mean <= 1e-9 {
        return 0.0;
    }
    (levels.iter().map(|l| (l - mean).powi(2)).sum::<f64>() / levels.len() as f64).sqrt() / mean
}

/// Within-patch spread below this is not told apart: every such grid has its samples inside the patches, and the
/// search must leave one where it is rather than follow rounding or noise.
const EVEN_SPREAD: f64 = 0.005;

/// Within-patch spread / inter-patch luma CV (floored at 0.02 so flat regions score poorly).
fn shape_score(measurement: &ChartMeasurement) -> f64 {
    if !mean_variation(measurement).is_finite() {
        return f64::INFINITY;
    }
    // (floored patch by patch: one patch running onto the card must still count against the grid)
    let spread = measurement.variation.iter().map(|v| v.max(EVEN_SPREAD)).sum::<f64>() / measurement.variation.len() as f64;
    spread / contrast(measurement).max(0.02)
}

/// Least [`contrast`] of a grid that lies on a chart (a chart runs from white to black, so it is far above this;
/// plain ground and noise are far below).
const MIN_CONTRAST: f64 = 0.15;

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    ((b[0] - a[0]).powi(2) + (b[1] - a[1]).powi(2)).sqrt()
}

fn from_points([top_left, top_right, bottom_right, bottom_left]: [[f64; 2]; 4]) -> ChartCorners {
    ChartCorners { top_left, top_right, bottom_right, bottom_left }
}

/// Snap the `start` grid (half-res px) onto the chart: moves, scales and then nudges of single corners, so a tilt or
/// perspective in `start` is kept. `None` when `start` is unusable or leaves the frame, when a corner would have to go
/// more than one patch from where it was placed, or when what the grid lands on does not differ like a chart.
pub fn align(frame: &RawFrame, chart: &Chart, start: &ChartCorners, sample_fraction: f64) -> Option<Placement> {
    let turns = start.plausible_turns(chart)[0];
    let (columns, rows) = (chart.layout.columns.max(1) as f64, chart.layout.rows.max(1) as f64);
    let (across, down) = if turns % 2 == 1 { (rows, columns) } else { (columns, rows) };

    // Reject out-of-frame candidates (sampling nothing yields 0 spread).
    let extent = [frame.width as f64, frame.height as f64];
    let inside = |corners: &ChartCorners| {
        corners.is_usable() && corners.points().iter().all(|p| p[0] >= 0.0 && p[1] >= 0.0 && p[0] <= extent[0] && p[1] <= extent[1])
    };
    if !inside(start) {
        return None;
    }
    let placed = start.points();
    // one patch, the shorter way
    let reach = ((distance(placed[0], placed[1]) + distance(placed[3], placed[2])) / 2.0 / across)
        .min((distance(placed[0], placed[3]) + distance(placed[1], placed[2])) / 2.0 / down);
    let width = (distance(placed[0], placed[1]) + distance(placed[3], placed[2])) / 2.0;

    let score = |corners: &ChartCorners| shape_score(&reference::measure_rotated(frame, chart, corners, sample_fraction, turns));
    let mut best_corners = *start;
    let mut best = score(start);

    // Takes `candidate` when it is allowed and reads better.
    let try_grid = |candidate: ChartCorners, best: &mut f64, best_corners: &mut ChartCorners| {
        if !inside(&candidate) || candidate.points().iter().zip(placed).any(|(p, q)| distance(*p, q) > reach) {
            return false;
        }
        let value = score(&candidate);
        let better = value < *best * (1.0 - 1e-6);
        if better {
            *best = value;
            *best_corners = candidate;
        }
        better
    };

    let mut step = (width * 0.06).max(1.0);
    let mut scale_step = 0.05f64;
    for _ in 0..60 {
        let mut improved = false;
        for (dx, dy) in [(-step, 0.0), (step, 0.0), (0.0, -step), (0.0, step), (step, step), (-step, -step)] {
            let moved = from_points(best_corners.points().map(|p| [p[0] + dx, p[1] + dy]));
            improved |= try_grid(moved, &mut best, &mut best_corners);
        }
        for factor in [1.0 - scale_step, 1.0 + scale_step] {
            let points = best_corners.points();
            let centre = [points.iter().map(|p| p[0]).sum::<f64>() / 4.0, points.iter().map(|p| p[1]).sum::<f64>() / 4.0];
            let scaled = from_points(points.map(|p| [centre[0] + (p[0] - centre[0]) * factor, centre[1] + (p[1] - centre[1]) * factor]));
            improved |= try_grid(scaled, &mut best, &mut best_corners);
        }
        // single corners only once the grid as a whole can't do better at this step (they cost the most)
        if !improved {
            for corner in 0..4 {
                for (dx, dy) in [(-step, 0.0), (step, 0.0), (0.0, -step), (0.0, step)] {
                    let mut points = best_corners.points();
                    if let Some(p) = points.get_mut(corner) {
                        *p = [p[0] + dx, p[1] + dy];
                    }
                    improved |= try_grid(from_points(points), &mut best, &mut best_corners);
                }
            }
        }
        if !improved {
            step *= 0.5;
            scale_step *= 0.5;
            if step < 0.15 {
                break;
            }
        }
    }

    let measurement = reference::measure_rotated(frame, chart, &best_corners, sample_fraction, turns);
    if !best.is_finite() || contrast(&measurement) < MIN_CONTRAST {
        return None;
    }
    Some(Placement { corners: best_corners, quarter_turns: turns, variation: mean_variation(&measurement) })
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrientedPlacement {
    pub placement: Placement,
    /// Mean matrix CIEDE2000 for quarter-turns `0..4`.
    pub errors: [Option<f64>; 4],
}

/// Pick orientation with lowest `matrix_mean_de` (LUTs can mask scrambled patches).
pub fn resolve_orientation(frame: &RawFrame, chart: &Chart, placement: &Placement, options: &FitOptions, sample_fraction: f64) -> OrientedPlacement {
    let candidates = placement.corners.plausible_turns(chart);

    let mut errors: [Option<f64>; 4] = [None; 4];
    let mut best_turns = placement.quarter_turns;
    let mut best_error = f64::INFINITY;
    // The fit needs a named light (a chart measurement carries none). The reference values are D50,
    // so that is the light when the caller names none.
    let light = options.illuminant_name.clone().unwrap_or_else(|| "D50".into());
    let white = crate::illuminants::white_point_by_name(&options.observer_name, &light).unwrap_or(crate::color::D50);
    let options = FitOptions { make_lut: false, illuminant_name: Some(light), ..options.clone() };

    for turns in candidates {
        let measurement = reference::measure_rotated(frame, chart, &placement.corners, sample_fraction, turns);
        let target = measurement.to_patch_set(white);
        match profile::fit(&target, &options, &mut |_| {}) {
            Ok((_, report)) => {
                let error = report.matrix_mean_de;
                errors[turns as usize] = Some(error);
                if error < best_error {
                    best_error = error;
                    best_turns = turns;
                }
            }
            Err(_) => continue,
        }
    }

    OrientedPlacement { placement: Placement { quarter_turns: best_turns, ..*placement }, errors }
}

/// Locate chart, refine placement, and resolve orientation; local edge fallback may pick wrong target when multiple charts exist.
pub fn locate(frame: &RawFrame, chart: &Chart, options: &FitOptions, sample_fraction: f64) -> Option<OrientedPlacement> {
    if let Some(found) = crate::detect::find_by_pattern(frame, chart) {
        let measurement = reference::measure_rotated(frame, chart, &found.corners, sample_fraction, found.quarter_turns);
        return Some(OrientedPlacement {
            placement: Placement { corners: found.corners, quarter_turns: found.quarter_turns, variation: mean_variation(&measurement) },
            errors: [None; 4],
        });
    }
    if crate::detect::find_by_pattern_possible(chart) {
        return None;
    }
    let guess = crate::detect::detect_in_frame(frame, chart)?;
    // Detector returns 700px preview coords; convert to half-res frame coords.
    let half_width = frame.width as f64;
    let preview_width = 700.0;
    let scale = half_width / preview_width;
    let scale_point = |p: [f64; 2]| [p[0] * scale, p[1] * scale];
    let start = ChartCorners {
        top_left: scale_point(guess.corners.top_left),
        top_right: scale_point(guess.corners.top_right),
        bottom_right: scale_point(guess.corners.bottom_right),
        bottom_left: scale_point(guess.corners.bottom_left),
    };
    let placement = align(frame, chart, &start, sample_fraction)?;
    Some(resolve_orientation(frame, chart, &placement, options, sample_fraction))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::linalg::Vec3;

    /// Synthetic chart frame; `corners` in half-res px.
    fn painted_frame(corners: &ChartCorners, chart: &Chart) -> RawFrame {
        let max_x = corners.points().iter().map(|p| p[0]).fold(0.0f64, f64::max);
        let max_y = corners.points().iter().map(|p| p[1]).fold(0.0f64, f64::max);
        let half_width = (max_x + 40.0).ceil() as usize;
        let half_height = (max_y + 40.0).ceil() as usize;
        let width = half_width * 2;
        let height = half_height * 2;

        let mut samples = vec![0u16; width * height];
        for s in samples.iter_mut() {
            *s = 1000;
        }
        let layout = chart.layout;
        for index in 0..layout.patches() {
            let centre = corners.patch_centre(layout, index);
            let extent = corners.patch_extent(layout, 0.86);
            let level = 1200 + (index as u16 * 97) % 14000;
            let x0 = ((centre[0] - extent[0]) * 2.0).max(0.0) as usize;
            let x1 = (((centre[0] + extent[0]) * 2.0) as usize).min(width);
            let y0 = ((centre[1] - extent[1]) * 2.0).max(0.0) as usize;
            let y1 = (((centre[1] + extent[1]) * 2.0) as usize).min(height);
            for y in y0..y1 {
                for x in x0..x1 {
                    samples[y * width + x] = level;
                }
            }
        }
        crate::frame::rggb_test_frame(width, height, &samples, 16383.0)
    }
    #[test]
    fn a_well_placed_grid_has_little_variation() {
        let chart = &reference::COLORCHECKER_CLASSIC;
        let truth = ChartCorners::from_rect(60.0, 40.0, 240.0, 160.0);
        let frame = painted_frame(&truth, chart);
        let measurement = reference::measure_rotated(&frame, chart, &truth, 0.6, 0);
        assert!(mean_variation(&measurement) < 0.02, "a grid on the patches should be even, got {}", mean_variation(&measurement));
    }

    #[test]
    fn a_shifted_grid_has_more_variation_than_an_aligned_one() {
        let chart = &reference::COLORCHECKER_CLASSIC;
        let truth = ChartCorners::from_rect(60.0, 40.0, 240.0, 160.0);
        let frame = painted_frame(&truth, chart);
        let aligned = mean_variation(&reference::measure_rotated(&frame, chart, &truth, 0.6, 0));
        let shifted_corners = ChartCorners::from_rect(60.0 + 20.0, 40.0 + 13.3, 240.0, 160.0);
        let shifted = mean_variation(&reference::measure_rotated(&frame, chart, &shifted_corners, 0.6, 0));
        assert!(shifted > aligned * 3.0, "shifted {shifted} should be much worse than aligned {aligned}");
    }

    #[test]
    fn aligning_recovers_a_shifted_grid() {
        let chart = &reference::COLORCHECKER_CLASSIC;
        let truth = ChartCorners::from_rect(60.0, 40.0, 240.0, 160.0);
        let frame = painted_frame(&truth, chart);
        let start = ChartCorners::from_rect(74.0, 50.0, 240.0, 160.0);
        let found = align(&frame, chart, &start, 0.6).expect("alignment should succeed");
        assert!(found.variation < 0.05, "alignment left variation at {}", found.variation);
        for (a, b) in found.corners.points().iter().zip(truth.points().iter()) {
            let d = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt();
            assert!(d < 12.0, "corner {a:?} is {d:.1} from the truth {b:?}");
        }
    }

    #[test]
    fn aligning_keeps_the_charts_aspect_ratio() {
        let chart = &reference::COLORCHECKER_CLASSIC;
        let truth = ChartCorners::from_rect(60.0, 40.0, 240.0, 160.0);
        let frame = painted_frame(&truth, chart);
        let start = ChartCorners::from_rect(60.0, 40.0, 240.0, 160.0);
        let found = align(&frame, chart, &start, 0.6).unwrap();
        let width = found.corners.top_right[0] - found.corners.top_left[0];
        let height = found.corners.bottom_left[1] - found.corners.top_left[1];
        let aspect = height / width;
        let expected = chart.layout.rows as f64 / chart.layout.columns as f64;
        assert!((aspect - expected).abs() < 0.02, "aspect {aspect:.3} should stay near {expected:.3}");
    }

    /// A grid turned a little and seen at an angle: no upright rectangle fits it.
    fn leaning() -> ChartCorners {
        ChartCorners { top_left: [80.0, 40.0], top_right: [316.0, 72.0], bottom_right: [296.0, 240.0], bottom_left: [48.0, 196.0] }
    }

    fn worst_corner(a: &ChartCorners, b: &ChartCorners) -> f64 {
        a.points().iter().zip(b.points()).map(|(p, q)| ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2)).sqrt()).fold(0.0, f64::max)
    }

    #[test]
    fn a_well_placed_leaning_grid_stays_as_it_was_placed() {
        let chart = &reference::COLORCHECKER_CLASSIC;
        let truth = leaning();
        let frame = painted_frame(&truth, chart);
        let found = align(&frame, chart, &truth, 0.6).expect("on the chart");
        assert!(worst_corner(&found.corners, &truth) < 3.0, "{:?}", found.corners);
        // and a nudged one is brought back without losing its shape
        let nudged = ChartCorners {
            top_left: [truth.top_left[0] + 11.0, truth.top_left[1] + 8.0],
            top_right: [truth.top_right[0] + 11.0, truth.top_right[1] + 8.0],
            bottom_right: [truth.bottom_right[0] + 11.0, truth.bottom_right[1] + 8.0],
            bottom_left: [truth.bottom_left[0] + 11.0, truth.bottom_left[1] + 8.0],
        };
        let found = align(&frame, chart, &nudged, 0.6).expect("close to the chart");
        assert!(worst_corner(&found.corners, &truth) < 9.0, "{:?}", found.corners);
        assert!(found.variation < 0.05, "{}", found.variation);
    }

    #[test]
    fn a_grid_on_plain_ground_is_not_aligned() {
        let chart = &reference::COLORCHECKER_CLASSIC;
        let flat = RawFrame::from_rgb(400, 300, vec![[0.2; 3]; 120_000]).unwrap();
        assert!(align(&flat, chart, &ChartCorners::from_rect(60.0, 40.0, 240.0, 160.0), 0.6).is_none());
        // the chart is elsewhere in the picture, out of reach
        let mut data = painted_frame(&ChartCorners::from_rect(20.0, 20.0, 120.0, 80.0), chart).pixels().to_vec();
        let (width, height) = (180usize, 140usize);
        assert_eq!(data.len(), width * height);
        data.resize(width * 600, [0.06; 3]);
        let tall = RawFrame::from_rgb(width, 600, data).unwrap();
        assert!(align(&tall, chart, &ChartCorners::from_rect(30.0, 400.0, 120.0, 80.0), 0.6).is_none());
    }

    #[test]
    fn a_degenerate_start_is_rejected() {
        let chart = &reference::COLORCHECKER_CLASSIC;
        let frame = painted_frame(&ChartCorners::from_rect(60.0, 40.0, 240.0, 160.0), chart);
        let tiny = ChartCorners::from_rect(100.0, 100.0, 2.0, 1.0);
        assert!(align(&frame, chart, &tiny, 0.6).is_none());
    }

    #[test]
    fn the_painted_frame_is_not_uniform() {
        let chart = &reference::COLORCHECKER_CLASSIC;
        let truth = ChartCorners::from_rect(60.0, 40.0, 240.0, 160.0);
        let frame = painted_frame(&truth, chart);
        let levels: std::collections::HashSet<u32> = frame.pixels().iter().map(|p| p[0].to_bits()).collect();
        assert!(levels.len() > 20, "only {} levels painted", levels.len());
        let measurement = reference::measure_rotated(&frame, chart, &truth, 0.6, 0);
        let first = measurement.camera_rgb[0];
        let others: Vec<Vec3> = measurement.camera_rgb[1..].to_vec();
        assert!(others.iter().any(|p| (p.v[0] - first.v[0]).abs() > 0.01), "all patches read the same");
    }
}
