//! Cable remover: wires/cables of any kind (power lines, floor cords, indoor cables).
//!
//! * [`detect`]: multi-scale thin-line (ridge) detector on luma (dark or bright, any curvature); traces and filters
//!   ([`Cable`]).
//! * [`snap`]: brush stroke -> the cable's own path (least-cost path through the ridge response, kept in a corridor).
//! * [`fill`]: smooth membrane across the line, then grain from the photo's own pixels beside it (donors chosen
//!   where the smooth tone matches, so bokeh/sky keep texture).
//!
//! No model/weights: own detector (no licence to carry). Deterministic; hostile sizes/values return nothing.
//!
//! Buffers: luma is `w × h` linear-light floats; colour is interleaved `w × h × 3`.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod detect;
mod fill;
mod snap;

pub use detect::{Params, detect, ridge_response};
pub use fill::{fill, hole_mask};
pub use snap::snap;

/// A detected cable: centre line in pixel coordinates (of the source buffer) and half width.
#[derive(Clone, Debug, PartialEq)]
pub struct Cable {
    pub points: Vec<(f32, f32)>,
    /// Half the line's width in pixels (the hole drawn for it adds a margin).
    pub half_width: f32,
    /// Mean ridge response along the line, in contrast units (square-root-of-linear luma).
    pub strength: f32,
}

impl Cable {
    /// Length of the centre line in pixels.
    pub fn length(&self) -> f32 {
        self.points.windows(2).map(|p| dist(p[0], p[1])).sum()
    }
}

pub(crate) fn dist(a: (f32, f32), b: (f32, f32)) -> f32 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

/// `w × h` is workable: at least 8×8, no overflow, matches `len`, at most 2^28 px.
pub(crate) fn size_ok(w: usize, h: usize, len: usize) -> bool {
    w >= 8 && h >= 8 && w.checked_mul(h) == Some(len) && len <= (1 << 28)
}

/// Resample `pts` at ~`step` px spacing (end points kept).
pub fn resample(pts: &[(f32, f32)], step: f32) -> Vec<(f32, f32)> {
    let step = step.max(0.05);
    let Some(&first) = pts.first() else { return Vec::new() };
    let mut out = vec![first];
    let mut carry = 0.0f32;
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let d = dist(a, b);
        if d <= 0.0 || !d.is_finite() {
            continue;
        }
        let mut t = step - carry;
        while t <= d {
            let k = t / d;
            out.push((a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k));
            t += step;
        }
        carry = d - (t - step);
    }
    if let (Some(&last), Some(&end)) = (out.last(), pts.last())
        && dist(last, end) > step * 0.25
    {
        out.push(end);
    }
    out
}

#[cfg(test)]
mod tests;
