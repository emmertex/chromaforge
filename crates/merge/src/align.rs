//! Frame alignment for HDR brackets (handheld, small motion): features on exposure-normalised,
//! gamma-encoded luminance at ≤ 1200 px, matched to the reference frame, then a RANSAC homography
//! (falling back to similarity, then translation, then identity when the scene gives too little).

use lcc_geom::{Homography, Point};
use lcc_raster::resample::{Filter, fit};
use lcc_raster::{Plane, Rgb32f};

use crate::features::{self, Features};
use crate::ransac::{self, Model};

/// Long edge of the images features are detected on.
pub const WORK_EDGE: usize = 1200;

/// The luminance merges align and weigh by (camera or linear RGB; not a colorimetric one).
#[inline]
pub(crate) fn luma(c: [f32; 3]) -> f32 {
    0.25 * c[0] + 0.6 * c[1] + 0.15 * c[2]
}

/// [`luma`] in double precision, for sums that feed a solve.
#[inline]
pub(crate) fn luma64(c: [f32; 3]) -> f64 {
    0.25 * f64::from(c[0]) + 0.6 * f64::from(c[1]) + 0.15 * f64::from(c[2])
}

/// The motion models a fit chooses among, simplest first: (model, name, fewest inliers).
pub type Models = [(Model, &'static str, usize)];

/// Of `models` fitted by RANSAC to `a` → `b` (`thresh` px; at least `share` of the points and each
/// model's minimum as inliers; plausible for a `w × h` frame), the simplest that explains (almost) as
/// many points as the one explaining the most: extra degrees of freedom fitted to clustered points
/// extrapolate badly.
pub(crate) fn choose_model(
    models: &Models,
    a: &[Point],
    b: &[Point],
    thresh: f64,
    share: f64,
    (w, h): (f64, f64),
    seed: u64,
) -> Option<(&'static str, ransac::Fit)> {
    let mut fits: Vec<(&'static str, ransac::Fit)> = Vec::new();
    for &(model, name, min) in models {
        let need = ((a.len() as f64 * share).ceil() as usize).max(min);
        if let Some(f) = ransac::ransac(model, a, b, thresh, need, seed)
            && plausible(&f.h, w, h, 0.12)
        {
            fits.push((name, f));
        }
    }
    let most = fits.iter().map(|(_, f)| f.inliers.len()).max()?;
    // the fit with `most` inliers always qualifies
    fits.into_iter().find(|(_, f)| f.inliers.len() as f64 >= most as f64 * 0.97)
}

/// A grey, perceptually encoded work image: `(luminance · gain)^(1/2.2)`, clamped to 0..1, and
/// the scale from full-resolution pixels to work pixels.
pub fn work_image(img: &Rgb32f, gain: f32, max_edge: usize) -> (Plane, f64) {
    let small = if img.width.max(img.height) > max_edge { fit(img, max_edge, max_edge, Filter::Box) } else { img.clone() };
    let scale = small.width as f64 / img.width as f64;
    let p = small.map(|c| {
        let y = luma(c) * gain;
        y.clamp(0.0, 1.0).powf(1.0 / 2.2)
    });
    (p, scale)
}

/// Median luminance of the (unsaturated, non-black) pixels: a brightness estimate for frames
/// without EXIF.
pub fn median_luma(img: &Rgb32f, clip: f32) -> f32 {
    median_luma_of(img.data.len(), |i| img.data.get(i).copied().unwrap_or_default(), clip)
}

/// [`median_luma`] of `len` pixels read through `get` (an image held at another precision), the one
/// definition of which pixels count and how the middle is taken.
pub(crate) fn median_luma_of(len: usize, get: impl Fn(usize) -> [f32; 3], clip: f32) -> f32 {
    let step = (len / 100_000).max(1);
    let mut v: Vec<f32> = (0..len).step_by(step).map(get).filter(|p| p[0].max(p[1]).max(p[2]) < clip * 0.98).map(luma).collect();
    if v.is_empty() {
        return clip;
    }
    v.retain(|y| *y > 0.0);
    v.sort_by(|a, b| a.total_cmp(b));
    // (nothing left: a black frame)
    v.get(v.len() / 2).copied().unwrap_or(0.0).max(1e-6)
}

/// The values [`Alignment::model`] takes: one definition, so a producer and the code that branches on it cannot
/// drift apart. [`model_name::IDENTITY`] means "no motion was found" and is the one the merges act on.
pub mod model_name {
    /// No fit: the frame is taken as it lies (also the starting value of every alignment).
    pub const IDENTITY: &str = "identity";
    pub const TRANSLATION: &str = "translation";
    pub const SIMILARITY: &str = "similarity";
    pub const HOMOGRAPHY: &str = "homography";
    /// The frame everything is aligned to ([`crate::focus`]).
    pub const REFERENCE: &str = "reference";
    /// Auto Align was off ([`crate::focus`]).
    pub const NONE: &str = "none";
    /// A frame left out because it could not be aligned ([`crate::focus`]).
    pub const FAILED: &str = "failed";
}

#[derive(Clone, Debug)]
pub struct Alignment {
    /// Maps reference pixel coordinates to this frame's coordinates (full resolution).
    pub h: Homography,
    /// One of [`model_name`].
    pub model: &'static str,
    pub inliers: usize,
    pub rms: f64,
}

impl Alignment {
    pub fn identity() -> Alignment {
        Alignment { h: Homography::IDENTITY, model: model_name::IDENTITY, inliers: 0, rms: 0.0 }
    }

    /// Whether no motion was found (the frame was left as it lies).
    pub fn is_identity(&self) -> bool {
        self.model == model_name::IDENTITY
    }
}

/// Conjugate a work-resolution homography to full resolution: S⁻¹ · H · S with S = diag(s, s, 1).
pub fn scale_homography(h: &Homography, s: f64) -> Homography {
    let m = h.0;
    Homography([m[0], m[1], m[2] / s, m[3], m[4], m[5] / s, m[6] * s, m[7] * s, m[8]])
}

/// The area a simple polygon encloses (the shoelace formula).
pub(crate) fn polygon_area(p: &[Point]) -> f64 {
    let twice: f64 = p.iter().zip(p.iter().cycle().skip(1)).map(|(a, b)| a.x * b.y - b.x * a.y).sum();
    twice.abs() / 2.0
}

/// Whether `h` is a plausible handheld motion for a `w × h` frame: corners move less than
/// `max_frac` of the diagonal and the area stays between 0.8 and 1.25 times the frame's.
pub fn plausible(h: &Homography, w: f64, ht: f64, max_frac: f64) -> bool {
    let diag = (w * w + ht * ht).sqrt();
    let corners = [Point::new(0.0, 0.0), Point::new(w, 0.0), Point::new(w, ht), Point::new(0.0, ht)];
    let moved: Vec<Point> = corners.iter().map(|&c| h.apply(c)).collect();
    if corners.iter().zip(&moved).any(|(a, b)| a.dist(*b) > max_frac * diag || !b.x.is_finite() || !b.y.is_finite()) {
        return false;
    }
    let r = polygon_area(&moved) / (w * ht);
    (0.8..1.25).contains(&r)
}

/// Align `frame` to `reference` (both as work images with features already detected).
pub fn align_pair(ref_feat: &Features, feat: &Features, scale: f64, full_w: usize, full_h: usize, seed: u64) -> Alignment {
    align_pair_with(
        &[
            (Model::Translation, model_name::TRANSLATION, 5),
            (Model::Similarity, model_name::SIMILARITY, 8),
            (Model::Homography, model_name::HOMOGRAPHY, 16),
        ],
        ref_feat,
        feat,
        scale,
        full_w,
        full_h,
        seed,
    )
}

/// [`align_pair`] choosing among `models` (simplest first: model, name, minimum inliers).
pub fn align_pair_with(
    models: &[(Model, &'static str, usize)],
    ref_feat: &Features,
    feat: &Features,
    scale: f64,
    full_w: usize,
    full_h: usize,
    seed: u64,
) -> Alignment {
    let m = features::match_features(ref_feat, feat, 0.8);
    let a: Vec<Point> = m.iter().map(|(i, _)| Point::new(ref_feat.points[*i].x as f64, ref_feat.points[*i].y as f64)).collect();
    let b: Vec<Point> = m.iter().map(|(_, j)| Point::new(feat.points[*j].x as f64, feat.points[*j].y as f64)).collect();
    let (ww, wh) = (full_w as f64 * scale, full_h as f64 * scale);
    let Some((name, f)) = choose_model(models, &a, &b, 1.5, 0.0, (ww, wh), seed) else { return Alignment::identity() };
    Alignment { h: scale_homography(&f.h, scale), model: name, inliers: f.inliers.len(), rms: f.rms / scale }
}

/// Resample `img` into the reference geometry: `out(p) = img(h(p))` (Lanczos-3). Returns the warped
/// image and a validity mask (false where `h(p)` falls outside `img`).
pub fn warp(img: &Rgb32f, h: &Homography) -> (Rgb32f, Vec<bool>) {
    if *h == Homography::IDENTITY {
        return (img.clone(), vec![true; img.width * img.height]);
    }
    crate::flow::warp(img, h, &crate::flow::Flow::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A night sky or a black backdrop is mostly zeros: the middle of what is there is the brightness, not the black.
    #[test]
    fn black_pixels_do_not_count_towards_the_median() {
        let mut img = Rgb32f::new(10, 10);
        img.data[..20].fill([0.2; 3]);
        assert!((median_luma(&img, 1.0) - 0.2).abs() < 1e-6, "{}", median_luma(&img, 1.0));
        assert_eq!(median_luma(&Rgb32f::new(4, 4), 1.0), 1e-6, "a black frame");
        let mut white = Rgb32f::new(4, 4);
        white.data.fill([1.0; 3]);
        assert_eq!(median_luma(&white, 1.0), 1.0, "a blown frame");
    }

    #[test]
    fn a_motion_is_plausible_within_four_fifths_to_five_quarters_of_the_area() {
        let scaled = |s: f64| Homography([s, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);
        for (s, ok) in [(0.79, false), (0.81, true), (1.24, true), (1.26, false), (1.0, true)] {
            assert_eq!(plausible(&scaled(s), 400.0, 300.0, 1.0), ok, "{s}");
        }
    }

    #[test]
    fn homography_scaling_conjugates() {
        let h = Homography([1.01, 0.02, 5.0, -0.01, 0.99, -3.0, 1e-5, 2e-5, 1.0]);
        let s = 0.25;
        let full = scale_homography(&h, s);
        let p = Point::new(400.0, 300.0);
        let w = h.apply(Point::new(p.x * s, p.y * s));
        let f = full.apply(p);
        assert!((f.x * s - w.x).abs() < 1e-9 && (f.y * s - w.y).abs() < 1e-9);
        assert!(plausible(&Homography::IDENTITY, 100.0, 100.0, 0.1));
        assert!(!plausible(&Homography([1.0, 0.0, 50.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]), 100.0, 100.0, 0.1));
    }

    #[test]
    fn a_pair_with_nothing_to_match_is_the_identity_the_merges_skip_refining_on() {
        // hdr.rs recovers (searches wider) and then skips resampling for exactly this answer; if the
        // producer's name and the consumers' test ever disagree, every unmatched frame is warped by it.
        let none = Features::default();
        let a = align_pair(&none, &none, 0.5, 100, 100, 1);
        assert!(a.is_identity());
        assert_eq!(a.h, Homography::IDENTITY);
        let found = Alignment { model: model_name::SIMILARITY, ..Alignment::identity() };
        assert!(!found.is_identity());
        // every other name a fit can carry is "not the identity", including focus's left-as-is ones
        for name in [model_name::TRANSLATION, model_name::HOMOGRAPHY, model_name::REFERENCE, model_name::NONE, model_name::FAILED] {
            assert!(!Alignment { model: name, ..Alignment::identity() }.is_identity(), "{name}");
        }
    }
}
