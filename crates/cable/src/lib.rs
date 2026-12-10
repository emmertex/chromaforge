//! Cable remover: wires and cables of any kind (power lines against the sky, a cord curled on a floor, a cord
//! hanging from a nightstand, cables indoors).
//!
//! * [`detect`]: a multi-scale thin-line (ridge) detector on the photo's luma, so it finds dark and bright lines
//!   of any curvature, not only straight ones, then traces and filters them ([`Cable`]).
//! * [`snap`]: a brush stroke along a cable becomes the cable's own path (a least-cost path through the ridge
//!   response, kept inside a corridor around the stroke).
//! * [`fill`]: removes the line: a smooth membrane across it, then grain taken from the photo's own pixels beside
//!   the line, chosen where the smooth tone matches, so bokeh and sky keep their texture.
//!
//! No model and no weights: the detector is our own code (no licence to carry). Everything is deterministic, and
//! hostile sizes or values return nothing instead of panicking.
//!
//! Buffers: luma is `w × h` floats in linear light; colour is interleaved `w × h × 3`.

#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

mod detect;
mod fill;
mod snap;

pub use detect::{Params, detect, ridge_response};
pub use fill::{fill, hole_mask};
pub use snap::snap;

/// A detected cable: its centre line in pixel coordinates (of the buffer it was found in) and its half width.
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

/// `true` when `w × h` is a size the detector will work on (non-zero, no overflow, a sane number of pixels).
pub(crate) fn size_ok(w: usize, h: usize, len: usize) -> bool {
    w >= 8 && h >= 8 && w.checked_mul(h) == Some(len) && len <= (1 << 28)
}

/// Resample `pts` at about `step` pixel spacing (the end points kept).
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
