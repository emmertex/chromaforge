// Ported from RADcamProfiles (github.com/OneSlips/RADcamProfiles, commit 4cb3c45, crates/engine/src/reference/uneven.rs),
// Copyright (c) 2026 RAD Films - Roman Alurkoff, MIT; relicensed MIT OR Apache-2.0 by its author.
// Modified by the porting contributors (2026): the app's half-resolution RGB frame.
//! Chart illumination correction: planar falloff across card gaps ([`falloff`]/[`flatten`]) and
//! uniform veiling glare on neutral patches ([`glare`]/[`remove_glare`]); [`even_out`] commits only
//! if neutral ramp linearity improves.

use crate::frame::RawFrame;
use crate::linalg::Vec3;
use crate::reference::{ChartCorners, ChartMeasurement, Layout};

/// Planar gain `c0 + cu*u + cv*v` over normalized grid `(u, v)` in `0..=1`, mean 1 at patch centers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Falloff {
    /// `[c0, cu, cv]`.
    pub coefficients: [f64; 3],
    pub samples: usize,
    /// `max_gain / min_gain` across grid corners.
    pub range: f64,
}

impl Falloff {
    pub fn gain(&self, u: f64, v: f64) -> f64 {
        let [c0, cu, cv] = self.coefficients;
        c0 + cu * u + cv * v
    }
}

/// Fit planar falloff from inter-patch card gaps (`layout` in frame coords via [`Layout::turned`]).
/// Returns `None` if <6 valid gap samples or any corner gain `<= 0.2`.
pub fn falloff(frame: &RawFrame, corners: &ChartCorners, layout: Layout) -> Option<Falloff> {
    let columns = layout.columns.max(1);
    let rows = layout.rows.max(1);
    let cell = corners.patch_extent(layout, 1.0);
    // 0.1 cell half-width stays inside inter-patch gaps.
    let half = [(cell[0] * 0.1).max(1.0), (cell[1] * 0.1).max(1.0)];
    let mut points: Vec<(f64, f64)> = Vec::new();
    for row in 0..rows {
        for column in 1..columns {
            points.push((column as f64 / columns as f64, (row as f64 + 0.5) / rows as f64));
        }
    }
    for row in 1..rows {
        for column in 0..columns {
            points.push(((column as f64 + 0.5) / columns as f64, row as f64 / rows as f64));
        }
    }
    let mut samples: Vec<(f64, f64, f64)> = Vec::with_capacity(points.len());
    for (u, v) in points {
        let [x, y] = corners.point(u, v);
        if !(x.is_finite() && y.is_finite()) {
            continue;
        }
        let Some(window) = frame.window([x, y], half) else { continue };
        let (values, _, _) = frame.block_means(1, window);
        if values.is_empty() {
            continue;
        }
        let sum: f64 = values.iter().map(|p| p.v[0] + p.v[1] + p.v[2]).sum::<f64>() / values.len() as f64;
        if sum.is_finite() && sum > 0.0 {
            samples.push((u, v, sum));
        }
    }
    if samples.len() < 6 {
        return None;
    }
    let mut c = fit_plane(&samples)?;
    // Single MAD outlier rejection pass.
    let residuals: Vec<f64> = samples.iter().map(|(u, v, s)| (s - (c[0] + c[1] * u + c[2] * v)).abs()).collect();
    let mad = median(&residuals)?;
    let limit = 3.0 * 1.4826 * mad + 1e-12;
    let kept: Vec<(f64, f64, f64)> = samples.iter().zip(&residuals).filter(|(_, r)| **r <= limit).map(|(s, _)| *s).collect();
    // how many points the plane rests on: all of them when too few would be left without the outliers
    let mut fitted = samples.len();
    if kept.len() >= 6 {
        c = fit_plane(&kept)?;
        fitted = kept.len();
    }
    let mut mean = 0.0;
    for row in 0..rows {
        for column in 0..columns {
            let u = (column as f64 + 0.5) / columns as f64;
            let v = (row as f64 + 0.5) / rows as f64;
            mean += c[0] + c[1] * u + c[2] * v;
        }
    }
    mean /= (rows * columns) as f64;
    if !(mean.is_finite() && mean > 0.0) {
        return None;
    }
    let coefficients = [c[0] / mean, c[1] / mean, c[2] / mean];
    let f = Falloff { coefficients, samples: fitted, range: 1.0 };
    let corner_gains = [f.gain(0.0, 0.0), f.gain(1.0, 0.0), f.gain(0.0, 1.0), f.gain(1.0, 1.0)];
    let lo = corner_gains.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = corner_gains.iter().copied().fold(0.0f64, f64::max);
    if !(lo.is_finite() && lo > 0.2 && hi.is_finite()) {
        return None;
    }
    Some(Falloff { range: hi / lo, ..f })
}

/// Divide planar `falloff` out of each patch; `layout` is the frame grid.
pub fn flatten(measurement: &mut ChartMeasurement, falloff: &Falloff, layout: Layout) {
    let columns = layout.columns.max(1);
    let rows = layout.rows.max(1);
    for (index, rgb) in measurement.camera_rgb.iter_mut().enumerate() {
        let u = ((index % columns) as f64 + 0.5) / columns as f64;
        let v = ((index / columns) as f64 + 0.5) / rows as f64;
        let gain = falloff.gain(u, v);
        if gain.is_finite() && gain > 0.0 {
            *rgb = Vec3::new(rgb.v[0] / gain, rgb.v[1] / gain, rgb.v[2] / gain);
        }
    }
}

/// Whether a patch of reference colour `lab` is one of the chart's greys (`|a*|, |b*| < 4`).
fn is_grey(lab: Vec3) -> bool {
    lab.v[1].abs() < 4.0 && lab.v[2].abs() < 4.0
}

/// Whether one or more of the chart's greys are too bright to read ([`ChartMeasurement::clipped`]).
fn grey_is_blown(measurement: &ChartMeasurement) -> bool {
    (0..measurement.camera_rgb.len()).any(|i| measurement.is_clipped(i) && is_grey(measurement.reference_lab(i)))
}

/// The greys both corrections and their check are judged on, chosen on the patches as read: unclipped neutrals
/// (`|a*|, |b*| < 4`, `0 < rgb < 0.95`, not [`ChartMeasurement::clipped`]) with their reference luminance. One set
/// for the measurement and for its corrected copy, where the same test would pick different patches.
fn greys(measurement: &ChartMeasurement) -> Vec<(usize, f64)> {
    (0..measurement.camera_rgb.len())
        .filter(|&i| !measurement.is_clipped(i) && is_grey(measurement.reference_lab(i)))
        .filter(|&i| measurement.camera_rgb.get(i).is_some_and(|rgb| rgb.v.iter().all(|c| c.is_finite() && *c < 0.95 && *c > 0.0)))
        .map(|i| (i, crate::color::lab_f_inv((measurement.reference_lab(i).v[0] + 16.0) / 116.0)))
        .collect()
}

/// Per-channel glare offset via `slope * Y + offset` fit on the unclipped neutrals.
/// Negative offsets clamp to `0.0`; returns `None` if `< 4` neutrals or singular.
pub fn glare(measurement: &ChartMeasurement) -> Option<Vec3> {
    glare_on(measurement, &greys(measurement))
}

fn glare_on(measurement: &ChartMeasurement, greys: &[(usize, f64)]) -> Option<Vec3> {
    let points: Vec<(f64, [f64; 3])> = greys.iter().filter_map(|&(i, y)| Some((y, measurement.camera_rgb.get(i)?.v))).collect();
    if points.len() < 4 {
        return None;
    }
    let n = points.len() as f64;
    let sy: f64 = points.iter().map(|p| p.0).sum();
    let syy: f64 = points.iter().map(|p| p.0 * p.0).sum();
    let det = n * syy - sy * sy;
    if !(det.is_finite() && det.abs() > 1e-12) {
        return None;
    }
    let mut offset = [0.0f64; 3];
    for (c, o) in offset.iter_mut().enumerate() {
        let sc: f64 = points.iter().map(|p| p.1[c]).sum();
        let syc: f64 = points.iter().map(|p| p.0 * p.1[c]).sum();
        let value = (syy * sc - sy * syc) / det;
        *o = if value.is_finite() { value.max(0.0) } else { 0.0 };
    }
    Some(Vec3::new(offset[0], offset[1], offset[2]))
}

/// Subtract `offset` per channel, floored at `0.01 * value` to keep channels positive.
pub fn remove_glare(measurement: &mut ChartMeasurement, offset: Vec3) {
    for rgb in measurement.camera_rgb.iter_mut() {
        let floor = |value: f64, o: f64| (value - o).max(value * 0.01);
        *rgb = Vec3::new(floor(rgb.v[0], offset.v[0]), floor(rgb.v[1], offset.v[1]), floor(rgb.v[2], offset.v[2]));
    }
}

/// `max(G / Y) / min(G / Y)` over the unclipped neutrals; `1.0` = linear, `None` if `< 4`.
pub fn ramp_spread(measurement: &ChartMeasurement) -> Option<f64> {
    spread_on(measurement, &greys(measurement))
}

fn spread_on(measurement: &ChartMeasurement, greys: &[(usize, f64)]) -> Option<f64> {
    let mut lo = f64::INFINITY;
    let mut hi = 0.0f64;
    let mut n = 0;
    for &(i, y) in greys {
        let Some(rgb) = measurement.camera_rgb.get(i) else { continue };
        let r = rgb.v[1] / y;
        lo = lo.min(r);
        hi = hi.max(r);
        n += 1;
    }
    (n >= 4 && lo > 0.0 && hi.is_finite()).then_some(hi / lo)
}

/// Max post-correction [`ramp_spread`] accepted by [`even_out`].
pub const KEEP_SPREAD: f64 = 1.5;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EvenOut {
    pub falloff: Option<Falloff>,
    /// Glare offset (fraction of white level).
    pub glare: Option<Vec3>,
    pub before: Option<f64>,
    pub after: Option<f64>,
    pub kept: bool,
    /// One or more greys are too bright to read: the rest can't tell whether a correction helps, so none is applied.
    pub grey_blown: bool,
}

impl EvenOut {
    pub fn describe(&self) -> Vec<String> {
        let mut lines = Vec::new();
        lines.push(match &self.falloff {
            Some(f) => format!("light over the chart varies {:.0}% (from {} points of the card)", (f.range - 1.0) * 100.0, f.samples),
            None => "falloff: the card between the patches could not be measured".into(),
        });
        lines.push(match &self.glare {
            Some(g) => format!("glare: {:.4} {:.4} {:.4} of the white level", g.v[0], g.v[1], g.v[2]),
            None => "glare: too few unclipped neutral patches".into(),
        });
        let show = |v: Option<f64>| v.map_or("?".into(), |v| format!("{v:.2}"));
        lines.push(if self.grey_blown {
            "the light across the chart was left as it is, because the brightest grey patches could not be read".into()
        } else if self.kept {
            format!("neutral ramp {} -> {} of linear: correction kept", show(self.before), show(self.after))
        } else {
            format!(
                "neutral ramp {} -> {}: evening the light out would not make it near enough to linear, so it is left as it is",
                show(self.before),
                show(self.after)
            )
        });
        lines
    }
}

/// Apply [`falloff`]+[`flatten`] then [`glare`]+[`remove_glare`]; commits only if `after < before && after <= KEEP_SPREAD`
/// and no grey is too bright to read: the darker greys alone accept corrections that make the profile worse.
pub fn even_out(frame: &RawFrame, corners: &ChartCorners, layout: Layout, measurement: &mut ChartMeasurement) -> EvenOut {
    let greys = greys(measurement);
    let before = spread_on(measurement, &greys);
    let mut corrected = measurement.clone();
    let falloff = falloff(frame, corners, layout);
    if let Some(f) = &falloff {
        flatten(&mut corrected, f, layout);
    }
    let glare = glare_on(&corrected, &greys);
    if let Some(g) = glare {
        remove_glare(&mut corrected, g);
    }
    let after = spread_on(&corrected, &greys);
    let grey_blown = grey_is_blown(measurement);
    let kept = !grey_blown && worth_keeping(before, after);
    if kept {
        *measurement = corrected;
    }
    EvenOut { falloff, glare, before, after, kept, grey_blown }
}

/// Whether a correction that takes the grey ramp's spread from `before` to `after` is applied.
fn worth_keeping(before: Option<f64>, after: Option<f64>) -> bool {
    matches!((before, after), (Some(b), Some(a)) if a < b && a <= KEEP_SPREAD)
}

fn fit_plane(samples: &[(f64, f64, f64)]) -> Option<[f64; 3]> {
    let mut a = [[0.0f64; 3]; 3];
    let mut b = [0.0f64; 3];
    for (u, v, s) in samples {
        let x = [1.0, *u, *v];
        for i in 0..3 {
            for j in 0..3 {
                a[i][j] += x[i] * x[j];
            }
            b[i] += x[i] * s;
        }
    }
    let det = det3(&a);
    if !(det.is_finite() && det.abs() > 1e-12) {
        return None;
    }
    let mut out = [0.0f64; 3];
    for (k, o) in out.iter_mut().enumerate() {
        let mut m = a;
        for (row, value) in m.iter_mut().zip(b) {
            row[k] = value;
        }
        *o = det3(&m) / det;
    }
    out.iter().all(|c| c.is_finite()).then_some(out)
}

fn det3(m: &[[f64; 3]; 3]) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1]) - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

fn median(values: &[f64]) -> Option<f64> {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v.get(v.len() / 2).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::color;
    use crate::reference::{self, Chart};

    fn lit_frame(corners: &ChartCorners, chart: &Chart, falloff: f64, glare: f64) -> RawFrame {
        let max_x = corners.points().iter().map(|p| p[0]).fold(0.0f64, f64::max);
        let max_y = corners.points().iter().map(|p| p[1]).fold(0.0f64, f64::max);
        let (width, height) = ((max_x + 40.0).ceil() as usize, (max_y + 40.0).ceil() as usize);
        let left = corners.top_left[0];
        let span = corners.top_right[0] - left;
        let gain = |x: usize| 1.0 - falloff * ((x as f64 - left) / span).clamp(0.0, 1.0);
        let mut data = vec![[0.0f32; 3]; width * height];
        for y in 0..height {
            for x in 0..width {
                data[y * width + x] = [(0.08 * gain(x)) as f32; 3];
            }
        }
        let layout = chart.layout;
        let extent = corners.patch_extent(layout, 0.8);
        for index in 0..layout.patches() {
            let lab = chart.patches[index].lab;
            let y_ref = color::lab_to_xyz(Vec3::new(lab[0], lab[1], lab[2]), Vec3::new(0.96422, 1.0, 0.82521)).v[1];
            let centre = corners.patch_centre(layout, index);
            let x0 = (centre[0] - extent[0]) as usize;
            let x1 = (centre[0] + extent[0]) as usize;
            let y0 = (centre[1] - extent[1]) as usize;
            let y1 = (centre[1] + extent[1]) as usize;
            for y in y0..y1 {
                for x in x0..x1 {
                    data[y * width + x] = [((0.45 * y_ref + glare) * gain(x)) as f32; 3];
                }
            }
        }
        RawFrame::from_rgb(width, height, data).expect("the painted frame is well formed")
    }

    fn blank() -> RawFrame {
        RawFrame::from_rgb(400, 450, vec![[0.0f32; 3]; 400 * 450]).expect("well formed")
    }

    fn ramp_spread(m: &ChartMeasurement) -> f64 {
        let ratios: Vec<f64> = (0..m.ids.len())
            .filter(|i| {
                let lab = m.reference_lab(*i);
                lab.v[1].abs() < 4.0 && lab.v[2].abs() < 4.0
            })
            .map(|i| m.camera_rgb[i].v[1] / ((m.reference_lab(i).v[0] + 16.0) / 116.0).powi(3))
            .collect();
        let hi = ratios.iter().copied().fold(0.0f64, f64::max);
        let lo = ratios.iter().copied().fold(f64::INFINITY, f64::min);
        hi / lo
    }

    #[test]
    fn falloff_and_glare_are_measured_and_removed() {
        let chart = &reference::SPYDERCHECKR_24;
        let corners = ChartCorners::from_rect(60.0, 40.0, 240.0, 360.0);
        let frame = lit_frame(&corners, chart, 0.2, 0.015);
        let mut m = reference::measure_rotated(&frame, chart, &corners, 0.56, 0);
        assert!(ramp_spread(&m) > 1.5, "the painted chart should be uneven");
        let layout = chart.layout.turned(0);
        let f = falloff(&frame, &corners, layout).expect("the card's surface is sampled");
        assert!((f.range - 1.0 / 0.8).abs() < 0.05, "range {}", f.range);
        flatten(&mut m, &f, layout);
        let g = glare(&m).expect("the neutral patches give the glare");
        for c in 0..3 {
            assert!((g.v[c] - 0.015 * 0.9).abs() < 0.003, "glare {:?}", g.v);
        }
        remove_glare(&mut m, g);
        assert!(ramp_spread(&m) < 1.04, "after correction the ramp is linear, spread {}", ramp_spread(&m));
    }

    #[test]
    fn the_ramp_spread_shows_whether_a_correction_helped() {
        let chart = &reference::SPYDERCHECKR_24;
        let corners = ChartCorners::from_rect(60.0, 40.0, 240.0, 360.0);
        let even = lit_frame(&corners, chart, 0.0, 0.0);
        let m = reference::measure_rotated(&even, chart, &corners, 0.56, 0);
        let s = super::ramp_spread(&m).expect("neutrals");
        assert!(s < 1.03, "an even chart is linear, got {s}");
        let uneven = lit_frame(&corners, chart, 0.2, 0.015);
        let m = reference::measure_rotated(&uneven, chart, &corners, 0.56, 0);
        assert!(super::ramp_spread(&m).expect("neutrals") > 1.5);
    }

    #[test]
    fn even_out_keeps_a_correction_that_helps_and_drops_one_that_does_not() {
        let chart = &reference::SPYDERCHECKR_24;
        let corners = ChartCorners::from_rect(60.0, 40.0, 240.0, 360.0);
        let layout = chart.layout.turned(0);
        let uneven = lit_frame(&corners, chart, 0.2, 0.015);
        let mut m = reference::measure_rotated(&uneven, chart, &corners, 0.56, 0);
        let out = even_out(&uneven, &corners, layout, &mut m);
        assert!(out.kept, "{:?}", out.describe());
        assert!(super::ramp_spread(&m).expect("neutrals") < 1.1);
        let blank = blank();
        let mut m = reference::measure_rotated(&blank, chart, &corners, 0.56, 0);
        let copy = m.clone();
        let out = even_out(&blank, &corners, layout, &mut m);
        assert!(!out.kept);
        assert_eq!(m.camera_rgb.len(), copy.camera_rgb.len());
        assert_eq!(out.describe().len(), 3);
    }

    /// `frame` with patch `index` too bright to read.
    fn with_blown(frame: &RawFrame, corners: &ChartCorners, layout: Layout, index: usize) -> RawFrame {
        let (centre, half) = (corners.patch_centre(layout, index), corners.patch_extent(layout, 0.8));
        let mut data = frame.pixels().to_vec();
        for y in (centre[1] - half[1]) as usize..(centre[1] + half[1]) as usize {
            for x in (centre[0] - half[0]) as usize..(centre[0] + half[0]) as usize {
                data[y * frame.width + x] = [1.08; 3];
            }
        }
        RawFrame::from_rgb(frame.width, frame.height, data).expect("well formed")
    }

    #[test]
    fn the_light_is_left_as_it_is_when_a_grey_patch_is_blown() {
        let chart = &reference::SPYDERCHECKR_24;
        let corners = ChartCorners::from_rect(60.0, 40.0, 240.0, 360.0);
        let layout = chart.layout.turned(0);
        let uneven = lit_frame(&corners, chart, 0.2, 0.015);
        let brightest = |grey: bool| {
            let lab = |i: usize| chart.patches[i].lab;
            let of_kind = |i: &usize| is_grey(Vec3::new(lab(*i)[0], lab(*i)[1], lab(*i)[2])) == grey;
            (0..chart.patches.len()).filter(of_kind).max_by(|a, b| lab(*a)[0].total_cmp(&lab(*b)[0])).expect("a patch")
        };
        let evened = |frame: &RawFrame| {
            let read = reference::measure_rotated(frame, chart, &corners, 0.56, 0);
            let mut m = read.clone();
            let out = even_out(frame, &corners, layout, &mut m);
            (read, m, out)
        };
        let left = "the light across the chart was left as it is, because the brightest grey patches could not be read";

        let (read, m, out) = evened(&with_blown(&uneven, &corners, layout, brightest(true)));
        assert!(matches!((out.before, out.after), (Some(b), Some(a)) if a < b && a <= KEEP_SPREAD), "the greys left would accept it: {out:?}");
        assert!(out.grey_blown && !out.kept, "{out:?}");
        assert!(m.camera_rgb.iter().zip(&read.camera_rgb).all(|(a, b)| a.v == b.v), "every patch as it was read");
        assert!(out.describe().iter().any(|l| l == left), "{:?}", out.describe());

        // without the blown patch, and with a blown colour, the light is evened out as ever
        for frame in [uneven.clone(), with_blown(&uneven, &corners, layout, brightest(false))] {
            let (read, m, out) = evened(&frame);
            assert!(out.kept && !out.grey_blown, "{out:?}");
            assert!(m.camera_rgb.iter().zip(&read.camera_rgb).any(|(a, b)| a.v != b.v));
            assert!(!out.describe().iter().any(|l| l == left));
        }
    }

    /// A grey that reads near white in the picture is left out of the glare fit and out of both ramp figures, also
    /// when the correction takes it below the limit.
    #[test]
    fn a_grey_near_white_takes_no_part_before_or_after() {
        let chart = &reference::SPYDERCHECKR_24;
        let corners = ChartCorners::from_rect(60.0, 40.0, 240.0, 360.0);
        let layout = chart.layout.turned(0);
        let frame = lit_frame(&corners, chart, 0.2, 0.015);
        let mut read = reference::measure_rotated(&frame, chart, &corners, 0.56, 0);
        // the grey on the brightest side, where evening out divides by more than 1
        let odd = (0..read.camera_rgb.len())
            .filter(|i| is_grey(read.reference_lab(*i)))
            .min_by(|a, b| corners.patch_centre(layout, *a)[0].total_cmp(&corners.patch_centre(layout, *b)[0]))
            .expect("a grey");
        read.camera_rgb[odd] = Vec3::new(0.955, 0.955, 0.955);
        let mut m = read.clone();
        let out = even_out(&frame, &corners, layout, &mut m);
        assert!(out.kept, "{:?}", out.describe());
        assert!(out.after.is_some_and(|a| a < 1.1), "{:?}", out.describe());
    }

    #[test]
    fn a_falloff_that_would_take_a_corner_near_nothing_is_not_believed() {
        let chart = &reference::SPYDERCHECKR_24;
        let corners = ChartCorners::from_rect(60.0, 40.0, 240.0, 360.0);
        // the fitted corner gains are about 0.33 and 0.18 of the mean, either side of the floor of 0.2
        for (ramp, believed) in [(0.8, true), (0.9, false)] {
            let frame = lit_frame(&corners, chart, ramp, 0.0);
            assert_eq!(falloff(&frame, &corners, chart.layout.turned(0)).is_some(), believed, "{ramp}");
        }
    }

    #[test]
    fn a_correction_is_kept_only_if_it_helps_and_leaves_the_ramp_near_linear() {
        for (before, after, kept) in [
            (Some(2.5), Some(1.8), false),
            (Some(2.5), Some(KEEP_SPREAD + 1e-9), false),
            (Some(2.5), Some(KEEP_SPREAD), true),
            (Some(1.2), Some(1.2), false),
            (Some(1.2), Some(1.1999), true),
            (None, Some(1.0), false),
            (Some(2.0), None, false),
        ] {
            assert_eq!(worth_keeping(before, after), kept, "{before:?} {after:?}");
        }
    }

    #[test]
    fn an_even_chart_without_glare_is_left_alone() {
        let chart = &reference::SPYDERCHECKR_24;
        let corners = ChartCorners::from_rect(60.0, 40.0, 240.0, 360.0);
        let frame = lit_frame(&corners, chart, 0.0, 0.0);
        let m = reference::measure_rotated(&frame, chart, &corners, 0.56, 0);
        let f = falloff(&frame, &corners, chart.layout.turned(0)).expect("sampled");
        assert!((f.range - 1.0).abs() < 0.01, "range {}", f.range);
        let g = glare(&m).expect("neutrals");
        assert!(g.v.iter().all(|c| *c < 0.002), "glare {:?}", g.v);
    }

    #[test]
    fn a_frame_without_a_chart_gives_no_falloff_rather_than_a_panic() {
        let chart = &reference::SPYDERCHECKR_24;
        let corners = ChartCorners::from_rect(60.0, 40.0, 240.0, 360.0);
        let frame = blank();
        assert!(falloff(&frame, &corners, chart.layout).is_none());
        let m = reference::measure_rotated(&frame, chart, &corners, 0.56, 0);
        assert!(glare(&m).is_none());
    }
}
