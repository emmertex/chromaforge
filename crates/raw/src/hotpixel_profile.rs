//! Tuning diagnostics of the hot-pixel pass, behind the app's `PROFILE_HOT_PIXELS` environment variable (not its `PROFILE` one: these are
//! full-image passes that cost seconds a photo, and they print photosites of the user's photo). A child module of
//! `hotpixel`, so it reads the pass's private types; none of this runs unless the switch is set.
//!
//! [`report`] returns the text instead of printing it, so a test can read it.

use super::{Noise, View, lit_around, median};
use crate::Cfa;

/// Buckets of the histogram of how far (in σ) the photosites above their brightest neighbour stand over it; the last
/// one takes everything above.
const HISTOGRAM_BUCKETS: usize = 12;
/// A photosite this many counts above black is "very bright" ...
const BRIGHT_MIN_ABOVE_BLACK: f32 = 1500.0;
/// ... when its same-colour neighbours' median is no more than this many counts above black ("in dark surroundings").
const DARK_SURROUNDINGS_MAX: f32 = 300.0;
/// How many of those are shown with their neighbourhood, and how far out (photosites each way) the neighbourhood goes.
const BRIGHT_SHOWN: usize = 4;
const BRIGHT_SHOWN_RADIUS: isize = 3;
/// A candidate rejected as real light is shown when its excess is this many σ (a clear case, not a marginal one) ...
const REJECTED_MIN_SIGMA: f32 = 8.0;
/// ... for the first few, with their neighbourhood out to this radius.
const REJECTED_SHOWN: usize = 6;
const REJECTED_SHOWN_RADIUS: isize = 2;

/// What one run of the pass found, for the report.
pub(super) struct Run<'a> {
    pub(super) v: &'a View<'a>,
    pub(super) cfa: &'a Cfa,
    /// `(x0, x1, y0, y1)` of the photosites the pass examined.
    pub(super) bounds: (usize, usize, usize, usize),
    pub(super) black: f32,
    pub(super) range: f32,
    pub(super) noise: Noise,
    /// Photosites that passed the `K_HOT` test, and how many of them survived the real-light filter.
    pub(super) candidates: usize,
    pub(super) kept: usize,
}

/// The `(2 · radius + 1)`-square of values above black around `(x, y)`, one text line a row.
fn neighbourhood(v: &View<'_>, black: f32, (x, y): (usize, usize), radius: isize) -> Vec<String> {
    (-radius..=radius)
        .map(|dy| {
            let row: Vec<String> = (-radius..=radius).map(|dx| format!("{:6.0}", v.at(x as isize + dx, y as isize + dy) - black)).collect();
            format!("    {}", row.join(" "))
        })
        .collect()
}

/// The report: the fitted model and the verdict counts, the histogram of near-misses, the very bright photosites in
/// dark surroundings (whatever the verdict) and a few candidates that were rejected as real light.
pub(super) fn report(run: &Run<'_>) -> String {
    let Run { v, cfa, bounds: (x0, x1, y0, y1), black, range, noise, candidates, kept } = *run;
    let mut out = vec![format!(
        "  hot pixels: noise σ² = {:.3}·L + {:.1} (σ at 0: {:.1}, at 1 %: {:.1}), {candidates} candidates, {} real light",
        noise.a,
        noise.b,
        noise.sigma(0.0),
        noise.sigma(0.01 * range),
        candidates.saturating_sub(kept)
    )];
    // the strongest excesses below the threshold, to see how far the dots are
    let mut hist = [0usize; HISTOGRAM_BUCKETS];
    let mut buf = Vec::with_capacity(8);
    for y in y0..y1 {
        for x in x0..x1 {
            let s = v.at(x as isize, y as isize);
            let max = v.neighbours(x, y, &mut buf);
            if s <= max {
                continue;
            }
            let m = median(&mut buf);
            let k = ((s - max) / noise.sigma(m - black)) as usize;
            if let Some(bucket) = hist.get_mut(k.min(HISTOGRAM_BUCKETS - 1)) {
                *bucket += 1;
            }
        }
    }
    out.push(format!("  hot pixels: photosites by (s - max neighbour) / σ, 0..{}+: {hist:?}", HISTOGRAM_BUCKETS - 1));
    // very bright photosites in dark surroundings, whatever the verdict
    let mut bright = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let s = v.at(x as isize, y as isize) - black;
            if s < BRIGHT_MIN_ABOVE_BLACK {
                continue;
            }
            v.neighbours(x, y, &mut buf);
            let m = median(&mut buf) - black;
            if m > DARK_SURROUNDINGS_MAX {
                continue;
            }
            bright += 1;
            if bright <= BRIGHT_SHOWN {
                out.push(format!(
                    "  bright at ({x}, {y}), colour {}, s {s:.0}, median {m:.0}, lit {}:",
                    cfa.color_at(x, y),
                    lit_around(v, x, y, black, noise, &mut buf)
                ));
                out.extend(neighbourhood(v, black, (x, y), BRIGHT_SHOWN_RADIUS));
            }
        }
    }
    out.push(format!("  bright photosites in dark surroundings: {bright}"));
    // a few candidates rejected as real light: their neighbourhood above black
    let mut shown = 0;
    'rows: for y in y0..y1 {
        for x in x0..x1 {
            if shown >= REJECTED_SHOWN {
                break 'rows;
            }
            let s = v.at(x as isize, y as isize);
            let max = v.neighbours(x, y, &mut buf);
            if s <= max {
                continue;
            }
            let m = median(&mut buf);
            if s - max > REJECTED_MIN_SIGMA * noise.sigma(m - black) && lit_around(v, x, y, black, noise, &mut buf) {
                shown += 1;
                out.push(format!("  rejected at ({x}, {y}), colour {}:", cfa.color_at(x, y)));
                out.extend(neighbourhood(v, black, (x, y), REJECTED_SHOWN_RADIUS));
            }
        }
    }
    out.join("\n")
}
