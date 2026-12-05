//! Red eye and pet eye correction, in scene-linear light after white balance.
//!
//! The user draws an ellipse over the eye; inside it the pupil is found automatically on the
//! source image (resolution independent: a fixed grid of samples in normalized coordinates):
//!
//! - **red eye:** red-dominant pixels (`(R − max(G, B)) / (R + G + B)`) — flash light reflected by
//!   the retina;
//! - **pet eye:** the brightest pixels relative to the ellipse (the tapetum's glow, any colour).
//!
//! Their weighted centroid and area give the pupil disc, scaled by Pupil Size. Rendering (shared
//! by the CPU and the GPU kernel `redeye_k`): red eye neutralizes the red inside the disc (only
//! where it is red, so iris and catchlights stay) and darkens it; pet eye replaces the disc with a
//! dark pupil and can add a catchlight.

use lcc_develop::RedEye;
use lcc_geom::Point;
use lcc_raster::Rgb32f;

use crate::for_rows;
use crate::geometry::Frame;

/// `f32`s per eye in [`EyeK::words`] (the GPU parameter layout).
pub const EYE_WORDS: usize = 9;

/// The fitted numbers of [`eye_pixel`], shared with the GPU kernel `redeye_k` (the GPU's `constants()` writes them into
/// every kernel module, so the two cannot drift): `smoothstep` edges of the red disc, of the pet disc (both in pupil
/// radii) and of the red gate (how red a pixel must be to be neutralised).
pub const RED_DISC: [f32; 2] = [1.0, 1.35];
pub const PET_DISC: [f32; 2] = [0.95, 1.2];
pub const RED_GATE: [f32; 2] = [0.25, 0.5];
/// A pet pupil's black level (linear luminance, at most) and how much Darken takes of it (0..1 of the level).
pub const PET_BLACK: f32 = 0.04;
pub const PET_DARKEN: f32 = 0.85;
/// How much of the grey a neutralised red pupil keeps at full Darken is `1 - RED_DARKEN`.
pub const RED_DARKEN: f32 = 0.9;
/// The catchlight's `smoothstep` edges (in its radii) and the level it lifts to.
pub const CATCH_EDGE: [f32; 2] = [0.5, 1.0];
pub const CATCH_LEVEL: f32 = 0.9;

/// Samples per axis of the detection grid over the ellipse's bounding box.
const GRID: usize = 40;

/// One eye resolved for rendering, in output pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EyeK {
    pub cx: f32,
    pub cy: f32,
    /// Pupil radius.
    pub r: f32,
    /// Darken 0..1.
    pub darken: f32,
    pub pet: bool,
    /// Catchlight disc (centre, radius), pet eye only.
    pub catchlight: Option<(f32, f32, f32)>,
}

impl EyeK {
    pub fn words(&self) -> [f32; EYE_WORDS] {
        let (lx, ly, lr) = self.catchlight.unwrap_or((0.0, 0.0, 0.0));
        [self.cx, self.cy, self.r, self.darken, self.pet as u8 as f32, self.catchlight.is_some() as u8 as f32, lx, ly, lr]
    }
}

/// A detected pupil: centre (normalized coordinates) and radius (long-edge units).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pupil {
    pub center: Point,
    pub radius: f64,
    /// Whether anything was found (else: the ellipse centre and a default radius).
    pub found: bool,
}

use lcc_raster::smoothstep as smooth;

/// Find the pupil inside `eye`'s ellipse on `src` (the EXIF-oriented source). The ellipse and the pupil found are on
/// the transformed image (normalized, as spots are); the pixels are read where `frame` puts each of its points on the
/// source: through the lens and perspective warp and the user orientation ([`Frame::transformed_to_source`]).
pub fn detect(src: &Rgb32f, frame: &Frame, eye: &RedEye) -> Pupil {
    let (ow, oh) = (frame.ow, frame.oh);
    let long = ow.max(oh);
    let (rx, ry) = (eye.rx.max(1e-4), eye.ry.max(1e-4));
    let fallback = Pupil { center: eye.center, radius: 0.5 * rx.min(ry), found: false };
    if src.width == 0 || src.height == 0 {
        return fallback;
    }
    // samples inside the ellipse: (normalized point, colour)
    let mut samples = Vec::with_capacity(GRID * GRID);
    for j in 0..GRID {
        for i in 0..GRID {
            let (dx, dy) = ((i as f64 + 0.5) / GRID as f64 * 2.0 - 1.0, (j as f64 + 0.5) / GRID as f64 * 2.0 - 1.0);
            if dx * dx + dy * dy > 1.0 {
                continue;
            }
            let n = Point::new(eye.center.x + dx * rx * long / ow, eye.center.y + dy * ry * long / oh);
            if !(0.0..1.0).contains(&n.x) || !(0.0..1.0).contains(&n.y) {
                continue;
            }
            // (a point the warp puts past the photo's edge has no pixel: blank canvas)
            let s = frame.transformed_to_source(n);
            if !(0.0..1.0).contains(&s.x) || !(0.0..1.0).contains(&s.y) {
                continue;
            }
            let (px, py) = ((s.x * src.width as f64) as usize, (s.y * src.height as f64) as usize);
            samples.push((n, src.data[py.min(src.height - 1) * src.width + px.min(src.width - 1)]));
        }
    }
    if samples.is_empty() {
        return fallback;
    }
    let lum = |c: [f32; 3]| lcc_color::luminance_2020(c);
    let weights: Vec<f32> = if eye.pet {
        let ymax = samples.iter().map(|(_, c)| lum(*c)).fold(0.0f32, f32::max);
        let mean = samples.iter().map(|(_, c)| lum(*c)).sum::<f32>() / samples.len() as f32;
        if ymax <= 1e-6 || ymax < 1.5 * mean {
            return fallback;
        }
        samples.iter().map(|(_, c)| smooth(0.5, 0.8, lum(*c) / ymax)).collect()
    } else {
        samples
            .iter()
            .map(|(_, c)| {
                let s = (c[0] - c[1].max(c[2])) / (c[0] + c[1] + c[2] + 1e-6);
                if c[0] > 1e-3 { smooth(0.22, 0.42, s) } else { 0.0 }
            })
            .collect()
    };
    let total: f32 = weights.iter().sum();
    // (a NaN pixel in the ellipse makes the total NaN, for which `total < 3.0` is false: it is no pupil either)
    if !(total >= 3.0 && total.is_finite()) {
        return fallback;
    }
    let (mut x, mut y) = (0.0, 0.0);
    for ((n, _), w) in samples.iter().zip(&weights) {
        x += n.x * *w as f64;
        y += n.y * *w as f64;
    }
    let frac = total as f64 / samples.len() as f64;
    Pupil { center: Point::new(x / total as f64, y / total as f64), radius: (frac * rx * ry).sqrt(), found: true }
}

/// Resolve the eyes for a `w × h` render of `frame` (`ppl` = output pixels per long-edge unit).
pub fn resolve(src: &Rgb32f, eyes: &[RedEye], frame: &Frame, w: usize, h: usize, ppl: f64) -> Vec<EyeK> {
    if eyes.is_empty() {
        return Vec::new();
    }
    let to_out = frame.norm_to_out(w, h);
    eyes.iter()
        .take(lcc_develop::MAX_RED_EYES)
        .map(|e| {
            let p = detect(src, frame, e);
            let r = (p.radius * (0.5 + e.pupil_size.clamp(0.0, 100.0) / 100.0)).min(e.rx.max(e.ry) * 1.1);
            let c = to_out.apply(p.center);
            let r_px = (r * ppl) as f32;
            let catchlight =
                e.catchlight.filter(|_| e.pet).map(|off| ((c.x + off.x * r * ppl) as f32, (c.y + off.y * r * ppl) as f32, (0.22 * r_px).max(0.5)));
            EyeK { cx: c.x as f32, cy: c.y as f32, r: r_px.max(0.5), darken: (e.darken.clamp(0.0, 100.0) / 100.0) as f32, pet: e.pet, catchlight }
        })
        .collect()
}

/// One pixel (pixel centre `(x, y)` in output pixels) through every eye.
#[inline]
pub fn eye_pixel(c: [f32; 3], x: f32, y: f32, eyes: &[EyeK]) -> [f32; 3] {
    let mut c = c;
    for e in eyes {
        let d = ((x - e.cx) * (x - e.cx) + (y - e.cy) * (y - e.cy)).sqrt() / e.r;
        // red: generous disc (the red gate protects the iris); pet: the disc itself is replaced
        let m = if e.pet { 1.0 - smooth(PET_DISC[0], PET_DISC[1], d) } else { 1.0 - smooth(RED_DISC[0], RED_DISC[1], d) };
        if m > 0.0 {
            if e.pet {
                let k = lcc_color::luminance_2020(c).min(PET_BLACK) * (1.0 - PET_DARKEN * e.darken);
                c = c.map(|v| v + (k - v) * m);
            } else {
                let red = (c[0] - c[1].max(c[2])) / c[0].max(1e-6);
                let a = m * smooth(RED_GATE[0], RED_GATE[1], red);
                let n = 0.5 * (c[1] + c[2]) * (1.0 - RED_DARKEN * e.darken);
                c = c.map(|v| v + (n - v) * a);
            }
        }
        if let Some((lx, ly, lr)) = e.catchlight {
            let dc = ((x - lx) * (x - lx) + (y - ly) * (y - ly)).sqrt() / lr;
            let mc = 1.0 - smooth(CATCH_EDGE[0], CATCH_EDGE[1], dc);
            if mc > 0.0 {
                c = c.map(|v| v + (CATCH_LEVEL - v) * mc);
            }
        }
    }
    c
}

/// Apply the eyes to `img` (output resolution), in place.
pub fn apply(img: &mut Rgb32f, eyes: &[EyeK]) {
    if eyes.is_empty() {
        return;
    }
    let w = img.width;
    for_rows(&mut img.data, w, |y, row| {
        for (x, px) in row.iter_mut().enumerate() {
            *px = eye_pixel(*px, x as f32 + 0.5, y as f32 + 0.5, eyes);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The detector reads a whole-image frame without flips or warp (the plain case).
    fn plain(w: usize, h: usize) -> Frame {
        Frame::new(w, h, &lcc_develop::DevelopSettings::default(), false)
    }

    /// A skin-coloured patch with a red pupil of radius `pr` at (cx, cy) (pixels).
    fn eye_image(w: usize, h: usize, cx: f32, cy: f32, pr: f32, pupil: [f32; 3]) -> Rgb32f {
        Rgb32f::from_fn(w, h, |x, y| {
            let d = ((x as f32 + 0.5 - cx).powi(2) + (y as f32 + 0.5 - cy).powi(2)).sqrt();
            if d < pr {
                pupil
            } else if d < pr * 2.0 {
                [0.12, 0.1, 0.08] // iris
            } else {
                [0.45, 0.3, 0.22]
            }
        })
    }

    #[test]
    fn at_most_max_red_eyes_render() {
        // a sidecar, preset or agent can hold any number; each one costs a pass over every pixel
        let src = eye_image(40, 20, 18.0, 10.0, 2.0, [0.5, 0.04, 0.04]);
        let s = lcc_develop::DevelopSettings { red_eye: vec![RedEye::default(); 10_000], ..Default::default() };
        let frame = Frame::new(40, 20, &s, true);
        let eyes = resolve(&src, &s.red_eye, &frame, 40, 20, 40.0);
        assert_eq!(eyes.len(), lcc_develop::MAX_RED_EYES);
    }

    #[test]
    fn renders_fix_the_red_pupil_at_any_size() {
        use crate::{RenderRequest, SourceInfo, render};
        let src = eye_image(400, 200, 180.0, 104.0, 12.0, [0.5, 0.04, 0.04]);
        let mut s = lcc_develop::DevelopSettings::default();
        s.red_eye.push(RedEye { center: Point::new(0.47, 0.5), rx: 0.1, ry: 0.08, ..Default::default() });
        let info = SourceInfo::default();
        for size in [400, 160] {
            let img = render(&src, &info, &s, &RenderRequest::fit(size, size)).image;
            let (x, y) = ((0.45 * img.width as f64) as usize, (0.52 * img.height as f64) as usize);
            let p = img.data[y * img.width + x];
            assert!(p[0] < 90 && p[0].abs_diff(p[1]) < 12, "size {size}: pupil {p:?}");
            // skin outside the ellipse is untouched
            let q = img.data[(img.height / 2) * img.width + img.width / 10];
            let plain = render(&src, &info, &Default::default(), &RenderRequest::fit(size, size)).image;
            assert_eq!(q, plain.data[(img.height / 2) * img.width + img.width / 10]);
        }
    }

    const RED: [f32; 3] = [0.5, 0.04, 0.04];

    /// The default ellipse (centre (0.45, 0.52), 0.1 x 0.08 of the long edge) over a 400 x 200 image.
    fn ellipse() -> RedEye {
        RedEye { center: Point::new(0.45, 0.52), rx: 0.1, ry: 0.08, ..Default::default() }
    }

    /// Detection finds a red pupil's centre and size, and says so when it finds nothing: no red in the ellipse, a pupil
    /// smaller than the detection grid can see, an ellipse off the image or an empty image all give the ellipse's own
    /// centre and `found: false` (never a NaN centre).
    #[test]
    fn detection_finds_a_red_pupil_and_falls_back_when_there_is_nothing_to_find() {
        let (w, h) = (400, 200);
        let eye = ellipse();
        // a pupil of radius 6 px at (180, 104)
        let found = detect(&eye_image(w, h, 180.0, 104.0, 6.0, RED), &plain(w, h), &eye);
        assert!(found.found);
        assert!((found.center.x * w as f64 - 180.0).abs() < 2.0 && (found.center.y * h as f64 - 104.0).abs() < 2.0, "{found:?}");
        let radius_px = found.radius * w as f64;
        assert!((4.5..8.5).contains(&radius_px), "radius {radius_px} px for a 6 px pupil");
        // no red anywhere: nothing found, the ellipse centre, half its smaller radius
        let skin = Rgb32f::from_fn(w, h, |_, _| [0.45, 0.3, 0.22]);
        let none = detect(&skin, &plain(w, h), &eye);
        assert!(!none.found);
        assert_eq!(none.center, eye.center);
        assert!((none.radius - 0.04).abs() < 1e-12, "{none:?}");
        // a speck under half a pixel is under what the grid (a sample every 2 px here) can see: not a pupil
        let speck = detect(&eye_image(w, h, 180.0, 104.0, 0.5, RED), &plain(w, h), &eye);
        assert!(!speck.found && speck.center.x.is_finite() && speck.center.y.is_finite(), "{speck:?}");
        // an ellipse wholly off the image has no samples
        let off = RedEye { center: Point::new(1.6, 0.5), ..eye };
        assert!(!detect(&eye_image(w, h, 180.0, 104.0, 6.0, RED), &plain(w, h), &off).found);
        // an image with no pixels
        let empty = detect(&Rgb32f::new(0, 0), &plain(w, h), &eye);
        assert!(!empty.found && empty.center == eye.center);
    }

    /// Detection counts only the samples that lie on the image: an ellipse hanging over the right edge, with red along
    /// the last columns, finds a centre on the image (the samples past the edge would read the last column again and
    /// pull the centre out past it).
    #[test]
    fn detection_ignores_samples_beyond_the_image_edge() {
        let (w, h) = (400, 200);
        let src = Rgb32f::from_fn(w, h, |x, _| if x >= w - 6 { RED } else { [0.45, 0.3, 0.22] });
        let eye = RedEye { center: Point::new(0.995, 0.5), rx: 0.1, ry: 0.08, ..Default::default() };
        let p = detect(&src, &plain(w, h), &eye);
        assert!(p.found);
        assert!(p.center.x < 1.0 && p.center.x > 0.97, "the centre {:?} is on the image, over the red strip", p.center);
    }

    /// A pet eye is the glow that stands out in the ellipse: a bright patch among darker pixels is found, a flat
    /// ellipse (no glow to speak of) is not, whatever its brightness.
    #[test]
    fn pet_detection_needs_a_glow_that_stands_out() {
        let (w, h) = (400, 200);
        let eye = RedEye { pet: true, ..ellipse() };
        // a green-white tapetum glow (any colour) of radius 6 px in a dark iris
        let glow = eye_image(w, h, 182.0, 100.0, 6.0, [0.9, 1.0, 0.8]);
        let p = detect(&glow, &plain(w, h), &eye);
        assert!(p.found, "{p:?}");
        assert!((p.center.x * w as f64 - 182.0).abs() < 2.0 && (p.center.y * h as f64 - 100.0).abs() < 2.0, "{p:?}");
        // a flat bright ellipse has no glow in it
        let flat = Rgb32f::from_fn(w, h, |_, _| [0.8, 0.8, 0.8]);
        assert!(!detect(&flat, &plain(w, h), &eye).found);
        // nor does a black one
        let black = Rgb32f::from_fn(w, h, |_, _| [0.0; 3]);
        assert!(!detect(&black, &plain(w, h), &eye).found);
    }

    /// The pupil that is drawn is at most 1.1 times the ellipse's longer radius, however large Pupil Size makes it, and
    /// a catchlight (pet eyes only) sits where it was asked for with a fifth of the pupil's radius.
    #[test]
    fn resolving_caps_the_pupil_and_places_the_catchlight() {
        let (w, h) = (400usize, 200usize);
        let s = lcc_develop::DevelopSettings::default();
        let frame = Frame::new(w, h, &s, true);
        let ppl = frame.px_per_long(w);
        // red all over: the detected pupil fills the ellipse, and 100 % Pupil Size would make it half as large again
        let all_red = Rgb32f::from_fn(w, h, |_, _| RED);
        let big = RedEye { pupil_size: 100.0, ..ellipse() };
        let e = resolve(&all_red, &[big], &frame, w, h, ppl)[0];
        let cap = 1.1 * 0.1 * ppl as f32;
        assert!(e.r <= cap * 1.001 && e.r >= cap * 0.99, "{} px against the cap of {cap}", e.r);
        // the detected size at 50 % is kept, under the cap
        let kept = resolve(&all_red, &[RedEye { pupil_size: 50.0, ..ellipse() }], &frame, w, h, ppl)[0];
        assert!(kept.r < cap && kept.r > 0.5 * cap, "{} against {cap}", kept.r);
        // a catchlight on a pet eye: 0.4 pupil radii to the right, 0.22 of its radius
        let glow = eye_image(w, h, 182.0, 100.0, 6.0, [0.9, 1.0, 0.8]);
        let pet = RedEye { pet: true, catchlight: Some(Point::new(0.4, -0.3)), ..ellipse() };
        let p = resolve(&glow, &[pet], &frame, w, h, ppl)[0];
        let (lx, ly, lr) = p.catchlight.expect("a pet eye with a catchlight has one");
        assert!((lx - (p.cx + 0.4 * p.r)).abs() < 0.01 && (ly - (p.cy - 0.3 * p.r)).abs() < 0.01, "{lx},{ly} against {p:?}");
        assert!((lr - 0.22 * p.r).abs() < 0.01 || lr == 0.5, "{lr}");
        // a red eye has none, whatever was asked
        let red = resolve(&glow, &[RedEye { pet: false, ..pet }], &frame, w, h, ppl)[0];
        assert!(red.catchlight.is_none());
    }

    /// The pet eye path: the pupil is replaced by a dark one (Darken lowers it, never raises it, and a bright pixel is
    /// held to the black level), the catchlight lifts the pixel it covers, and pixels past the disc are untouched.
    #[test]
    fn a_pet_pupil_is_darkened_and_the_catchlight_lifts_its_pixel() {
        let eye = |darken: f32, catchlight| EyeK { cx: 50.5, cy: 50.5, r: 10.0, darken, pet: true, catchlight };
        let glow = [0.9f32, 0.95, 0.7];
        let lum = |c: [f32; 3]| lcc_color::luminance_2020(c);
        let at = |darken| eye_pixel(glow, 50.5, 50.5, &[eye(darken, None)]);
        let (plain, full) = (lum(at(0.0)), lum(at(1.0)));
        assert!(plain > 0.03 && plain <= 0.04 + 1e-6, "no darken holds the pupil to the black level: {plain}");
        assert!(full < 0.25 * plain, "full darken is much darker: {full} against {plain}");
        // a dim pixel is not lifted to the level
        assert!(lum(eye_pixel([0.01; 3], 50.5, 50.5, &[eye(0.0, None)])) <= 0.0101);
        // outside the disc (1.2 radii and past) nothing changes
        assert_eq!(eye_pixel(glow, 50.5 + 12.5, 50.5, &[eye(1.0, None)]), glow);
        // the catchlight: its centre is lifted to the catchlight level, a pixel two of its radii away is not
        let with = eye(0.0, Some((55.5, 45.5, 3.0)));
        let c = eye_pixel(glow, 55.5, 45.5, &[with]);
        assert!(c.iter().all(|v| (v - 0.9).abs() < 1e-5), "{c:?}");
        let far = eye_pixel(glow, 50.5, 50.5, &[with]);
        assert_eq!(far, eye_pixel(glow, 50.5, 50.5, &[eye(0.0, None)]));
    }

    /// The red eye path: only the red inside the disc is neutralised (the iris stays), and Darken takes
    /// the pupil down.
    #[test]
    fn a_red_pupil_is_neutralised_where_it_is_red_and_darkened() {
        let eye = |darken: f32| EyeK { cx: 50.5, cy: 50.5, r: 10.0, darken, pet: false, catchlight: None };
        let red = eye_pixel(RED, 50.5, 50.5, &[eye(0.0)]);
        assert!(red[0] < 0.1 && (red[0] - red[1]).abs() < 0.03, "the red is gone: {red:?}");
        let dark = eye_pixel(RED, 50.5, 50.5, &[eye(1.0)]);
        assert!(dark[0] < 0.25 * red[0], "darkened: {dark:?} against {red:?}");
        // the iris (a brownish dark) is under the red gate: left as it is inside the disc
        let iris = [0.12, 0.1, 0.08];
        assert_eq!(eye_pixel(iris, 50.5, 50.5, &[eye(0.5)]), iris, "the iris is not red enough to change");
        assert_eq!(eye_pixel(RED, 50.5 + 14.0, 50.5, &[eye(0.5)]), RED, "past 1.35 radii nothing changes");
    }

    /// A pixel that is not a number in the ellipse is no pupil: the fallback, with a finite centre (the total weight was
    /// NaN, which `total < 3.0` let through as a found pupil at a NaN centre).
    #[test]
    fn a_nan_pixel_in_the_ellipse_gives_the_fallback_not_a_nan_centre() {
        let (w, h) = (400, 200);
        let mut src = eye_image(w, h, 180.0, 104.0, 6.0, RED);
        // (a block of them: the detection grid takes a sample every two pixels or so)
        for y in 96..112 {
            for x in 150..166 {
                src.set(x, y, [0.5, f32::NAN, f32::NAN]);
            }
        }
        for pet in [false, true] {
            let eye = RedEye { pet, ..ellipse() };
            let p = detect(&src, &plain(w, h), &eye);
            assert!(!p.found && p.center == eye.center && p.radius.is_finite(), "pet {pet}: {p:?}");
        }
    }

    /// The settings of the warped cases below: a lens, a keystone, and a quarter turn with a lens.
    fn warped_cases() -> [(&'static str, lcc_develop::DevelopSettings); 4] {
        use lcc_develop::DevelopSettings;
        let mut lens = DevelopSettings::default();
        lens.optics.distortion = 100.0;
        let mut keystone = DevelopSettings::default();
        keystone.geometry.vertical = 70.0;
        keystone.geometry.rotate = 8.0;
        let mut turned = lens.clone();
        turned.orientation = lcc_geom::Orientation::Rotate90;
        let mut flipped = keystone.clone();
        flipped.crop.flip_h = true;
        flipped.orientation = lcc_geom::Orientation::Rotate270;
        [("lens", lens), ("keystone", keystone), ("lens, turned", turned), ("keystone, flipped, turned", flipped)]
    }

    /// The ellipse is on the transformed image and the pupil is on the photo, so with a lens correction, a keystone or a
    /// turn the pixels the detector reads are the warped ones: an eye away from the centre, drawn round the pupil as
    /// the render shows it, finds that pupil (it read the unwarped photo, where the pupil is a displaced distance away,
    /// and found nothing: the ellipse's own centre).
    #[test]
    fn detection_follows_the_warp_to_a_pupil_away_from_the_centre() {
        let (w, h) = (400usize, 200usize);
        for (name, s) in warped_cases() {
            // the pupil on the photo (EXIF-oriented source pixels), off-centre
            let (px, py) = (340.0f32, 40.0f32);
            let src = eye_image(w, h, px, py, 6.0, RED);
            let frame = Frame::new(w, h, &s, false);
            let source = Point::new(f64::from(px) / w as f64, f64::from(py) / h as f64);
            let at = frame.source_to_transformed(source).expect("the pupil is on the photo");
            // (the warp moves it, in source pixels, further than the ellipse (8 px) and the pupil (6 px) reach together:
            // read unwarped, the ellipse would not hold the pupil)
            let naive = frame.photo_to_source(at);
            let moved = ((naive.x - source.x) * w as f64).hypot((naive.y - source.y) * h as f64);
            assert!(moved > 16.0, "{name}: the warp moves the pupil only {moved} px");
            let eye = RedEye { center: at, rx: 0.02, ry: 0.02, ..Default::default() };
            let p = detect(&src, &frame, &eye);
            assert!(p.found, "{name}: no pupil found at {at:?}");
            assert!((p.center.x - at.x).abs() < 0.004 && (p.center.y - at.y).abs() < 0.004, "{name}: pupil at {:?}, expected {at:?}", p.center);
        }
    }

    /// The same through a render: the red of an off-centre pupil is gone where the render shows it, on a lens-corrected,
    /// keystoned, turned or flipped photo (the ellipse is smaller than the fallback disc would need to be, so a pupil
    /// the detector missed stays red at its rim).
    #[test]
    fn a_render_corrects_an_off_centre_pupil_on_a_warped_photo() {
        use crate::{RenderRequest, SourceInfo, render};
        let (w, h) = (400usize, 200usize);
        let src = eye_image(w, h, 340.0, 40.0, 6.0, RED);
        let info = SourceInfo::default();
        let redness = |p: [u8; 4]| i32::from(p[0]) - i32::from(p[1]);
        for (name, s) in warped_cases() {
            let req = RenderRequest::fit(w, w);
            let plain = render(&src, &info, &s, &req).image;
            // where the render shows the pupil: the centroid of its red
            let (mut n, mut sx, mut sy) = (0.0f64, 0.0f64, 0.0f64);
            for (i, p) in plain.data.iter().enumerate() {
                if redness(*p) > 80 {
                    n += 1.0;
                    sx += (i % plain.width) as f64 + 0.5;
                    sy += (i / plain.width) as f64 + 0.5;
                }
            }
            assert!(n > 20.0, "{name}: the pupil is visible in the render ({n} red pixels)");
            // (the render's flips are on the output: its position on the transformed image is `out_to_norm` of it)
            let centre = Frame::new(w, h, &s, true).out_to_norm(plain.width, plain.height).apply(Point::new(sx / n, sy / n));
            let mut fixed = s.clone();
            fixed.red_eye.push(RedEye { center: centre, rx: 0.025, ry: 0.025, ..Default::default() });
            let out = render(&src, &info, &fixed, &req).image;
            let left = out.data.iter().filter(|p| redness(**p) > 80).count();
            assert!((left as f64) < 0.25 * n, "{name}: {left} of {n} red pixels left");
        }
    }

    /// Up to `MAX_RED_EYES` eyes render and no more: 63 and 64 are all kept, 65 and a flood are cut at 64.
    #[test]
    fn the_red_eye_cap_is_sixty_four() {
        assert_eq!(lcc_develop::MAX_RED_EYES, 64);
        let src = eye_image(40, 20, 18.0, 10.0, 2.0, RED);
        let frame = Frame::new(40, 20, &lcc_develop::DevelopSettings::default(), true);
        let at = |n: usize| resolve(&src, &vec![RedEye::default(); n], &frame, 40, 20, 40.0).len();
        assert_eq!((at(0), at(1), at(63), at(64), at(65), at(5_000)), (0, 1, 63, 64, 64, 64));
    }

    /// The ellipse is on the transformed image, and a keystone puts the transformed image's corners past the photo's edge:
    /// those points are blank canvas and have no pixel. An eye drawn in such a corner counts only the samples that lie on
    /// the photo (the others would read the photo's edge pixels again, here a red frame round the photo, as a red pupil).
    #[test]
    fn detection_ignores_samples_the_warp_puts_past_the_photo() {
        let (w, h) = (400usize, 200usize);
        let mut s = lcc_develop::DevelopSettings::default();
        s.geometry.vertical = 70.0;
        s.geometry.rotate = 8.0;
        let frame = Frame::new(w, h, &s, false);
        // a red frame one pixel wide round the photo, skin inside
        let src = Rgb32f::from_fn(w, h, |x, y| if x == 0 || y == 0 || x == w - 1 || y == h - 1 { RED } else { [0.45, 0.3, 0.22] });
        let eye = RedEye { center: Point::new(0.03, 0.03), rx: 0.03, ry: 0.015, ..Default::default() };
        // the precondition: most of the ellipse is past the photo's edge, on the transformed image
        let past = (0..40)
            .flat_map(|j| {
                (0..40).map(move |i| Point::new(0.03 + 0.03 * ((f64::from(i) + 0.5) / 20.0 - 1.0), 0.03 + 0.03 * ((f64::from(j) + 0.5) / 20.0 - 1.0)))
            })
            .filter(|n| (0.0..1.0).contains(&n.x) && (0.0..1.0).contains(&n.y))
            .filter(|n| {
                let q = frame.transformed_to_source(*n);
                !(0.0..1.0).contains(&q.x) || !(0.0..1.0).contains(&q.y)
            })
            .count();
        assert!(past > 400, "only {past} of the samples are past the photo's edge");
        let p = detect(&src, &frame, &eye);
        assert!(!p.found && p.center == eye.center, "the blank canvas is no pupil: {p:?}");
    }

    /// How red a pixel must be to be neutralised: a pixel whose red leads its green and blue by over half of the red
    /// (a flash-lit retina is far redder) is neutralised completely, not partly (a pupil whose redness sits just past the
    /// gate kept a red rim), one under a quarter is left alone (skin, an iris), and in between it is partly neutralised,
    /// the more the redder.
    #[test]
    fn the_red_gate_neutralises_a_clearly_red_pixel_completely_and_leaves_a_brownish_one() {
        let eye = EyeK { cx: 50.5, cy: 50.5, r: 10.0, darken: 0.0, pet: false, catchlight: None };
        // a pixel of red 0.5 whose green and blue are `g`: redness (R - G) / R = 1 - 2g
        let at = |redness: f32| {
            let g = 0.5 * (1.0 - redness);
            let c = [0.5, g, g];
            (c, eye_pixel(c, 50.5, 50.5, &[eye]))
        };
        let (c, out) = at(0.55);
        assert!((out[0] - c[1]).abs() < 1e-4 && out[1] == c[1], "a pixel at redness 0.55 is fully neutralised: {out:?} from {c:?}");
        let (c, out) = at(0.2);
        assert_eq!(out, c, "a pixel at redness 0.2 is left as it is");
        // between the two it is partly neutralised, the more the redder
        let share = |redness: f32| {
            let (c, out) = at(redness);
            (c[0] - out[0]) / (c[0] - c[1])
        };
        let shares: Vec<f32> = [0.3, 0.35, 0.4, 0.45].iter().map(|r| share(*r)).collect();
        assert!(shares.iter().all(|a| *a > 0.0 && *a < 1.0) && shares.windows(2).all(|w| w[0] < w[1]), "{shares:?}");
    }
}
