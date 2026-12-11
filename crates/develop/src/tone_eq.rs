//! Tone Equalizer (beyond Lightroom): exposure per luminance band, 8 EV below middle grey to 0 EV,
//! via a smoothed luminance mask so detail keeps local contrast. Translated from darktable's
//! `src/iop/toneequal.c` (GPL-3.0-or-later, Aurélien Pierre and the darktable developers); names ours.

use serde::{Deserialize, Serialize};

use crate::clamp_finite;
pub const BANDS: usize = 9;
/// Darkest band centre, EV relative to middle grey; the rest follow one EV apart up to 0.
pub const FIRST_BAND_EV: f64 = -8.0;
/// Per-band exposure cap, EV.
pub const MAX_BAND_EV: f64 = 2.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ToneEq {
    /// Exposure change (EV, −2..+2) of the band 8 EV below middle grey.
    pub ev8: f64,
    pub ev7: f64,
    pub ev6: f64,
    pub ev5: f64,
    pub ev4: f64,
    pub ev3: f64,
    pub ev2: f64,
    pub ev1: f64,
    /// Middle grey's band.
    pub ev0: f64,
    /// −1..+1: curve smoothness between bands (0: darktable's default).
    pub smoothing: f64,
    /// 0..100: mask smoothing (detail preserved inside a band); 0 is a plain per-pixel curve.
    pub detail: f64,
    /// 0..100: smoothing size relative to the image's long edge (100: a tenth).
    pub size: f64,
    /// 0..100: edge adherence (higher keeps the change from bleeding across edges).
    pub edges: f64,
}

impl Default for ToneEq {
    fn default() -> Self {
        Self {
            ev8: 0.0,
            ev7: 0.0,
            ev6: 0.0,
            ev5: 0.0,
            ev4: 0.0,
            ev3: 0.0,
            ev2: 0.0,
            ev1: 0.0,
            ev0: 0.0,
            smoothing: 0.0,
            detail: 100.0,
            size: 50.0,
            edges: 25.0,
        }
    }
}

impl ToneEq {
    pub fn is_default(&self) -> bool {
        *self == ToneEq::default()
    }

    /// Band exposures, darkest first; each clamped to −2..+2, NaN and non-finite as 0.
    pub fn bands(&self) -> [f64; BANDS] {
        [self.ev8, self.ev7, self.ev6, self.ev5, self.ev4, self.ev3, self.ev2, self.ev1, self.ev0]
            .map(|v| clamp_finite(v, -MAX_BAND_EV, MAX_BAND_EV, 0.0))
    }

    pub fn active(&self) -> bool {
        self.bands().iter().any(|v| *v != 0.0)
    }

    /// In range: every value finite and within its control's range, `-0` as `0`.
    pub fn sanitized(&self) -> ToneEq {
        let d = ToneEq::default();
        let f = |v: f64, lo: f64, hi: f64, def: f64| clamp_finite(v, lo, hi, def);
        let [ev8, ev7, ev6, ev5, ev4, ev3, ev2, ev1, ev0] = self.bands().map(|v| v + 0.0);
        ToneEq {
            ev8,
            ev7,
            ev6,
            ev5,
            ev4,
            ev3,
            ev2,
            ev1,
            ev0,
            smoothing: f(self.smoothing, -1.0, 1.0, d.smoothing),
            detail: f(self.detail, 0.0, 100.0, d.detail),
            size: f(self.size, 0.0, 100.0, d.size),
            edges: f(self.edges, 0.0, 100.0, d.edges),
        }
    }
}
