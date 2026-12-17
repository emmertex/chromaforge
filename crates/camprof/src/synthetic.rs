//! Synthetic ColorChecker camera model for tests/demos (no real-camera data). Applies [`TEST_CAMERA`] plus exposure-invariant nonlinear channel bleed so a pure matrix cannot fit it.

use crate::linalg::{Mat3, Vec3};
use crate::reference::{ChartCorners, Layout, chart_cell};

/// Synthetic scene-illuminant XYZ → camera-native RGB matrix (broad overlapping response, weak blue).
pub const TEST_CAMERA: [[f64; 3]; 3] = [[0.62, 0.42, -0.12], [-0.28, 1.12, 0.12], [0.06, -0.18, 0.62]];

/// Synthetic camera RGB for scene-illuminant `xyz`.
pub fn camera_signal(xyz: Vec3) -> Vec3 {
    let m = Mat3::from_rows(TEST_CAMERA[0], TEST_CAMERA[1], TEST_CAMERA[2]);
    let c = m * xyz;
    let (r, g, b) = (c[0].max(0.0), c[1].max(0.0), c[2].max(0.0));
    let sum = r + g + b;
    // degree-1 (exposure-invariant) saturation crosstalk
    let bleed = if sum > 0.0 { 0.12 * (r - b) * (r - b) / sum } else { 0.0 };
    Vec3::new(r, g + bleed, b + 0.4 * bleed)
}

/// Renders a `width × height` synthetic ColorChecker 24 frame under `illuminant_white` (XYZ, Y = 1) at `exposure` (white-patch Y), outer grid at `corners`, A01 rotated `turns` quarter-turns.
pub fn chart_frame(width: usize, height: usize, corners: &ChartCorners, turns: u8, illuminant_white: Vec3, exposure: f64) -> Vec<[f32; 3]> {
    chart_frame_of(crate::chart(), width, height, corners, turns, illuminant_white, exposure)
}

pub fn chart_frame_of(
    chart: &crate::reference::Chart,
    width: usize,
    height: usize,
    corners: &ChartCorners,
    turns: u8,
    illuminant_white: Vec3,
    exposure: f64,
) -> Vec<[f32; 3]> {
    let count = width.saturating_mul(height).min(crate::frame::MAX_PIXELS);
    let mut out = vec![[0.0f32; 3]; count];
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut noise = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    // 4×4 textured blocks for multi-scale detection edges
    let blob = 4;
    for by in (0..height).step_by(blob) {
        for bx in (0..width).step_by(blob) {
            let level = (0.04 + 0.2 * noise()) as f32;
            let tint = [(0.7 + 0.5 * noise()) as f32, 1.0, (0.6 + 0.4 * noise()) as f32];
            for y in by..(by + blob).min(height) {
                for x in bx..(bx + blob).min(width) {
                    if let Some(p) = out.get_mut(y * width + x) {
                        *p = [level * tint[0], level, level * tint[2]];
                    }
                }
            }
        }
    }
    let turns = turns % 4;
    let (rows, columns) = if turns.is_multiple_of(2) { (chart.layout.rows, chart.layout.columns) } else { (chart.layout.columns, chart.layout.rows) };
    let layout = Layout { columns, rows };
    // Diagonal XYZ scaling ("wrong von Kries") rather than Bradford, introducing illuminant-dependent mismatch.
    let d50 = crate::color::D50;
    let adapt =
        Mat3::from_rows([illuminant_white[0] / d50[0], 0.0, 0.0], [0.0, illuminant_white[1] / d50[1], 0.0], [0.0, 0.0, illuminant_white[2] / d50[2]]);
    let extent = corners.patch_extent(layout, 0.84);
    let pitch = corners.patch_extent(layout, 1.0);
    let points = corners.points();
    let (min_x, max_x) = points.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p[0]), b.max(p[0])));
    let (min_y, max_y) = points.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p[1]), b.max(p[1])));
    for y in (min_y - pitch[1] * 0.4).max(0.0) as usize..((max_y + pitch[1] * 0.4).max(0.0) as usize).min(height) {
        for x in (min_x - pitch[0] * 0.4).max(0.0) as usize..((max_x + pitch[0] * 0.4).max(0.0) as usize).min(width) {
            if let Some(p) = out.get_mut(y * width + x) {
                *p = [0.012, 0.012, 0.012];
            }
        }
    }
    for fr in 0..rows {
        for fc in 0..columns {
            let (r, c) = chart_cell(turns, fr, fc, chart.layout.rows, chart.layout.columns);
            let Some(patch) = chart.patches.get(r * chart.layout.columns + c) else { continue };
            let xyz = adapt * crate::color::lab_to_xyz(Vec3::new(patch.lab[0], patch.lab[1], patch.lab[2]), crate::color::D50);
            let cam = camera_signal(xyz * exposure);
            let centre = corners.patch_centre(layout, fr * columns + fc);
            let (y0, y1) = ((centre[1] - extent[1]).round().max(0.0) as usize, (centre[1] + extent[1]).round().max(0.0) as usize);
            let (x0, x1) = ((centre[0] - extent[0]).round().max(0.0) as usize, (centre[0] + extent[0]).round().max(0.0) as usize);
            for y in y0..y1.min(height) {
                for x in x0..x1.min(width) {
                    if let Some(p) = out.get_mut(y * width + x) {
                        *p = [cam[0] as f32, cam[1] as f32, cam[2] as f32];
                    }
                }
            }
        }
    }
    out
}
