//! Geometry / optics tests on synthetic images with known distortions.

use lcc_develop::{DevelopSettings, EmbeddedLens, EmbeddedVignette, EmbeddedWarp};
use lcc_geom::Point;
use lcc_raster::resample::{Filter, resize};
use lcc_raster::{Rgb32f, Rgba8};

use crate::{RenderRequest, SourceInfo, render};

/// A light grid: dark lines every `step` px (soft, ~3 px wide) on a light background.
pub(crate) fn grid_value(p: Point, step: f64) -> f32 {
    let d = |v: f64| {
        let m = v.rem_euclid(step);
        m.min(step - m)
    };
    let dist = d(p.x).min(d(p.y));
    (0.05 + 0.75 * ((dist - 1.0) / 1.5).clamp(0.0, 1.0)) as f32
}

/// Render a source of `w × h` where each pixel shows `pattern` at `undistort(pixel centre)`.
pub(crate) fn synth(w: usize, h: usize, undistort: impl Fn(Point) -> Point + Sync, pattern: impl Fn(Point) -> [f32; 3] + Sync) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, y| pattern(undistort(Point::new(x as f64 + 0.5, y as f64 + 0.5))))
}

#[test]
fn profile_corrections_use_embedded_lens_only_when_enabled() {
    let (w, h) = (300usize, 200usize);
    let src = synth(w, h, |p| p, |p| [grid_value(p, 30.0); 3]);
    let lens = EmbeddedLens {
        warp: Some(EmbeddedWarp { planes: [[1.0, -0.08, 0.0, 0.0, 0.0, 0.0]; 3], center: Point::new(0.5, 0.5), radius: 0.6 }),
        vignette: Some(EmbeddedVignette { k: [0.5, 0.0, 0.0, 0.0, 0.0], center: Point::new(0.5, 0.5), radius: 0.6 }),
        ..Default::default()
    };
    let info = SourceInfo { lens: Some(lens), ..SourceInfo::default() };
    let mut s = DevelopSettings::default();
    let off = render(&src, &info, &s, &RenderRequest::fit(w, h)).image;
    let plain = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(w, h)).image;
    assert_eq!(off.data, plain.data, "profile corrections off: embedded data ignored");
    s.optics.lens_profile = true;
    let on = render(&src, &info, &s, &RenderRequest::fit(w, h)).image;
    assert_ne!(on.data, off.data);
    // corners brightened by the embedded vignette correction
    assert!(on.get(2, 2)[1] as i32 >= off.get(2, 2)[1] as i32);
    s.optics.profile_distortion = 0.0;
    s.optics.profile_vignetting = 0.0;
    let zero = render(&src, &info, &s, &RenderRequest::fit(w, h)).image;
    assert_eq!(zero.data, off.data, "0 % = no correction");
}

fn mean_abs_diff_downscaled(small: &Rgba8, big: &Rgba8) -> f32 {
    let down = resize(&big.to_linear(), small.width, small.height, Filter::Box).to_srgb8();
    small.data.iter().zip(&down.data).map(|(a, b)| (0..3).map(|i| (a[i] as f32 - b[i] as f32).abs()).sum::<f32>() / 3.0).sum::<f32>()
        / small.len() as f32
}

#[test]
fn optics_preview_matches_export() {
    let src = lcc_scenes::demo_library()[2].render(960, 640);
    let mut s = DevelopSettings::default();
    s.optics.distortion = 40.0;
    s.optics.vignetting = 60.0;
    s.optics.vignetting_midpoint = 30.0;
    s.optics.ca_red = 30.0;
    s.optics.defringe_purple_amount = 8.0;
    let small = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(240, 240)).image;
    let big = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(960, 960)).image;
    let err = mean_abs_diff_downscaled(&small, &big);
    assert!(err < 4.0, "mean abs error {err}");
}

// ------------------------------------------------------------------------------------------ M4.3 transforms

/// Source whose content is a straight grid after the forward transform `h` (centred coordinates of a `w × h`
/// image): each source pixel shows the grid at its transformed position.
fn keystoned_grid(w: usize, h: usize, fwd: lcc_geom::Homography, step: f64) -> Rgb32f {
    let l = w.max(h) as f64 / 2.0;
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    synth(
        w,
        h,
        move |p| {
            let q = fwd.apply(Point::new((p.x - cx) / l, (p.y - cy) / l));
            Point::new(cx + q.x * l, cy + q.y * l)
        },
        move |p| [grid_value(p, step); 3],
    )
}

fn blank_fraction(img: &Rgba8) -> f64 {
    let blank =
        crate::render(&Rgb32f::filled(4, 4, crate::geometry::BLANK), &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(4, 4))
            .image
            .get(1, 1);
    img.data.iter().filter(|p| (0..3).all(|i| (p[i] as i32 - blank[i] as i32).abs() <= 1)).count() as f64 / img.len() as f64
}

#[test]
fn constrain_crop_removes_blank_areas() {
    let src = Rgb32f::from_fn(300, 200, |x, y| [0.05 + 0.002 * x as f32, 0.1 + 0.002 * y as f32, 0.3]);
    let mut s = DevelopSettings::default();
    s.geometry.vertical = -60.0;
    s.geometry.rotate = 4.0;
    let free = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(300, 300)).image;
    assert!(blank_fraction(&free) > 0.03, "keystone leaves blank corners: {}", blank_fraction(&free));
    s.geometry.constrain_crop = true;
    let c = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(300, 300)).image;
    assert_eq!((c.width, c.height), (free.width, free.height), "constrain keeps the aspect");
    assert!(blank_fraction(&c) < 0.002, "constrained: {}", blank_fraction(&c));
}

/// Issue #245: lens corrections never show the blank past the photo's edge, with or without
/// Constrain Crop, in every colour plane; perspective alone still needs Constrain Crop.
#[test]
fn lens_corrections_leave_no_blank_corners() {
    let src = Rgb32f::from_fn(300, 200, |x, y| [0.05 + 0.002 * x as f32, 0.1 + 0.002 * y as f32, 0.3]);
    for (distortion, ca) in [(-80.0, 0.0), (80.0, 0.0), (-40.0, 100.0), (0.0, -100.0)] {
        let mut s = DevelopSettings::default();
        s.optics.distortion = distortion;
        s.optics.ca_red = ca;
        s.optics.ca_blue = -ca;
        let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(300, 300)).image;
        assert!(blank_fraction(&r) < 0.002, "distortion {distortion}, CA {ca}: {}", blank_fraction(&r));
    }
    let mut s = DevelopSettings::default();
    s.optics.distortion = -60.0;
    s.geometry.vertical = -60.0;
    let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(300, 300)).image;
    assert!(blank_fraction(&r) > 0.03, "the keystone keeps its corners: {}", blank_fraction(&r));
}

/// Issue #211: the blank border a transform leaves is shown, but the histogram counts only the photo,
/// at every output size. A white photo stays white data.
#[test]
fn histogram_leaves_the_blank_border_out() {
    let src = Rgb32f::from_fn(300, 200, |x, y| [0.05 + 0.002 * x as f32, 0.1 + 0.002 * y as f32, 0.3]);
    let mut s = DevelopSettings::default();
    let plain = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(300, 300));
    assert!(plain.coverage.is_none(), "no transform: every pixel is the photo");
    assert_eq!(plain.histogram.total as usize, plain.image.len());
    s.geometry.vertical = -60.0;
    s.geometry.rotate = 4.0;
    for edge in [120, 300, 640] {
        let r = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(edge, edge));
        let blank = blank_fraction(&r.image);
        assert!(blank > 0.03, "{edge}: the keystone leaves blank corners ({blank})");
        let cov = r.coverage.as_deref().expect("a blank border");
        assert_eq!((cov.width(), cov.height()), (r.image.width, r.image.height));
        let counted = r.histogram.total as f64 / r.image.len() as f64;
        assert!((counted - (1.0 - blank)).abs() < 0.02, "{edge}: counted {counted}, blank {blank}");
    }
    let white = Rgb32f::filled(300, 200, [4.0; 3]);
    let r = render(&white, &SourceInfo::default(), &s, &RenderRequest::fit(300, 300));
    assert!((r.histogram.total as usize) < r.image.len(), "the border is left out");
    assert_eq!(r.histogram.luma[255], r.histogram.total, "and the photo's white is all there");
    let hdr = render(&src, &SourceInfo::default(), &s, &RenderRequest { depth: crate::OutputDepth::F32Hdr, ..RenderRequest::fit(300, 300) });
    assert!(hdr.coverage.is_some() && (hdr.histogram.total as usize) < hdr.image.len(), "high-bit-depth renders too");
}

#[test]
fn transforms_preview_matches_export() {
    let src = lcc_scenes::demo_library()[4].render(960, 640);
    let mut s = DevelopSettings::default();
    s.geometry.vertical = -30.0;
    s.geometry.horizontal = 15.0;
    s.geometry.rotate = 2.5;
    s.geometry.scale = 105.0;
    s.geometry.constrain_crop = true;
    let small = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(240, 240)).image;
    let big = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(960, 960)).image;
    assert_eq!(small.width * 4, big.width);
    let err = mean_abs_diff_downscaled(&small, &big);
    assert!(err < 4.0, "mean abs error {err}");
}

// ------------------------------------------------------------------------------------------ M4.4 Upright

use lcc_develop::Upright;

#[test]
fn upright_analysis_is_resolution_independent() {
    let shot = lcc_develop::Geometry { vertical: 30.0, rotate: 1.5, ..Default::default() };
    let fwd = crate::transform::manual(&shot);
    let big = keystoned_grid(1200, 800, fwd, 80.0);
    let small = keystoned_grid(600, 400, fwd, 40.0);
    let s = DevelopSettings::default();
    let a = crate::upright::auto_transform(&big, &SourceInfo::default(), &s, Upright::Vertical);
    let b = crate::upright::auto_transform(&small, &SourceInfo::default(), &s, Upright::Vertical);
    for p in [Point::new(-1.0, -0.66), Point::new(1.0, -0.66), Point::new(1.0, 0.66), Point::new(-1.0, 0.66)] {
        assert!(a.apply(p).dist(b.apply(p)) < 0.006, "{:?} vs {:?}", a.apply(p), b.apply(p));
    }
    // a setting that names the mode without a stored transform renders like the stored one
    let mut s1 = DevelopSettings::default();
    s1.geometry.upright = Upright::Vertical;
    let lazy = render(&small, &SourceInfo::default(), &s1, &RenderRequest::fit(300, 300)).image;
    s1.geometry.upright_transform = Some(b);
    let stored = render(&small, &SourceInfo::default(), &s1, &RenderRequest::fit(300, 300)).image;
    assert_eq!(lazy.data, stored.data);
}

/// Sign convention for Auto straighten: a horizon descending 6° to the right needs crop angle −6°,
/// which `level_degrees` must report (the crop panel uses it as the crop angle directly).
#[test]
fn level_degrees_sign_matches_crop_angle() {
    let (w, h) = (900usize, 600usize);
    let t = 6f32.to_radians().tan();
    let src = Rgb32f::from_fn(w, h, |x, y| {
        let yh = h as f32 / 2.0 + (x as f32 - w as f32 / 2.0) * t;
        if (y as f32) < yh {
            [0.6, 0.7, 0.9]
        } else if (((y as f32 - yh) / 30.0) as i32) % 2 == 0 {
            [0.05, 0.1, 0.2]
        } else {
            [0.1, 0.2, 0.3]
        }
    });
    let deg = crate::upright::level_degrees(&src, &SourceInfo::default(), &DevelopSettings::default()).expect("lines found");
    assert!((deg + 6.0).abs() < 0.5, "{deg}");
}

/// A "horizon" of `deg` degrees: sky above, below it bands of `band` px (0: one edge only).
fn tilted_scene(deg: f32, band: f32) -> Rgb32f {
    let (w, h) = (900usize, 600usize);
    let t = deg.to_radians().tan();
    Rgb32f::from_fn(w, h, |x, y| {
        let yh = h as f32 / 2.0 + (x as f32 - w as f32 / 2.0) * t;
        if (y as f32) < yh {
            [0.6, 0.7, 0.9]
        } else if band > 0.0 && (((y as f32 - yh) / band) as i32) % 2 == 1 {
            [0.1, 0.2, 0.3]
        } else {
            [0.05, 0.1, 0.2]
        }
    })
}

/// Auto straighten acts on several agreeing lines only: one edge (the frame of a window, a branch)
/// turned straight photos in a measurement on real ones, so it is left alone.
#[test]
fn auto_straighten_needs_more_than_one_line() {
    let level = |src: &Rgb32f| crate::upright::level_degrees(src, &SourceInfo::default(), &DevelopSettings::default());
    assert_eq!(level(&tilted_scene(4.0, 0.0)), None, "one edge");
    let deg = level(&tilted_scene(4.0, 30.0)).expect("a horizon and the bands below it");
    assert!((deg + 4.0).abs() < 0.5, "{deg}");
}

/// Auto straighten turns by at most `STRAIGHTEN_MAX_DEGREES`: larger "levels" came from texture
/// (planks, a bird's wing) on photos that were straight.
#[test]
fn auto_straighten_leaves_steep_lines_alone() {
    let level = |src: &Rgb32f| crate::upright::level_degrees(src, &SourceInfo::default(), &DevelopSettings::default());
    assert_eq!(level(&tilted_scene(20.0, 30.0)), None, "20° is not a horizon to level");
    let deg = level(&tilted_scene(8.0, 30.0)).expect("8° is");
    assert!((deg + 8.0).abs() < 0.5, "{deg}");
}

/// A ceremony aisle under a pavilion, shot from below and slightly rolled. Two thick white posts,
/// left and right, clipped by the frame's top and bottom, converge; a level hedge line; in the middle, people and
/// a dress whose edges are near-vertical but point nowhere in common; tree texture behind. Upright Vertical / Auto
/// did nothing on such a photo.
fn pavilion(w: usize, h: usize, fwd: lcc_geom::Homography) -> Rgb32f {
    let l = w.max(h) as f64 / 2.0;
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    // cheap deterministic noise
    let noise = |x: f64, y: f64| {
        let n = ((x * 12.9898 + y * 78.233).sin() * 43758.5453).fract().abs();
        n as f32
    };
    synth(
        w,
        h,
        move |p| {
            let q = fwd.apply(Point::new((p.x - cx) / l, (p.y - cy) / l));
            Point::new(q.x, q.y)
        },
        move |q| {
            let (x, y) = (q.x, q.y);
            // posts: thick, bright, the whole height
            for px in [-0.78, 0.8] {
                if (x - px).abs() < 0.045 {
                    return [0.95; 3];
                }
            }
            // people in the middle: tilted shapes (a dress, suits), near-vertical edges in every direction
            let people: [(f64, f64, f64, f64, f32); 6] = [
                (-0.32, 0.25, 0.09, 9.0, 0.08),
                (-0.12, 0.2, 0.13, -11.0, 0.92),
                (0.05, 0.22, 0.08, 14.0, 0.1),
                (0.22, 0.28, 0.07, -7.0, 0.85),
                (0.38, 0.3, 0.06, 18.0, 0.15),
                (-0.5, 0.33, 0.05, -16.0, 0.12),
            ];
            for (px, py, half_w, tilt, v) in people {
                let (s, c) = tilt.to_radians().sin_cos();
                let (dx, dy) = (x - px, y - py);
                let (u, t) = (dx * c - dy * s, dx * s + dy * c);
                // a body from py − 0.35 (head) to py + 0.35, wider at the bottom (a dress)
                if t.abs() < 0.35 && u.abs() < half_w * (1.0 + 0.8 * (t + 0.35)) {
                    return [v; 3];
                }
            }
            if y < -0.12 {
                // sky (bright, but not as bright as the white posts)
                [0.62 - 0.05 * y.abs() as f32; 3]
            } else if y < 0.08 {
                // trees: dark, textured
                [0.18 + 0.12 * noise((x * 90.0).floor(), (y * 90.0).floor()); 3]
            } else {
                // lawn, below a level hedge line
                [0.42 + 0.06 * noise((x * 140.0).floor(), (y * 140.0).floor()); 3]
            }
        },
    )
}

fn upright_render(src: &Rgb32f, mode: Upright) -> Rgba8 {
    let mut s = DevelopSettings::default();
    s.geometry.upright = mode;
    s.geometry.upright_transform = Some(crate::upright::auto_transform(src, &SourceInfo::default(), &s, mode));
    render(src, &SourceInfo::default(), &s, &RenderRequest::fit(src.width, src.height)).image
}

#[test]
fn upright_corrects_converging_posts_among_people() {
    let (w, h) = (900usize, 600usize);
    let shot = lcc_develop::Geometry { vertical: 30.0, rotate: -1.5, ..Default::default() };
    let src = pavilion(w, h, crate::transform::manual(&shot));
    let a = crate::upright::analyze_source(&src, &SourceInfo::default(), &DevelopSettings::default());
    assert!(a.vertical_vp.is_some(), "the posts give a vertical vanishing point: {:?}", a.vertical_why);
    // the middle of the bright post in a quarter of the frame, on a row (centroid of the white pixels)
    let post_x = |img: &Rgba8, y: usize, right: bool| {
        let (a, b) = if right { (img.width * 3 / 4, img.width) } else { (0, img.width / 4) };
        let (mut s, mut n) = (0.0f64, 0.0f64);
        for x in a..b {
            if img.get(x, y)[1] > 225 {
                s += x as f64;
                n += 1.0;
            }
        }
        s / n.max(1.0)
    };
    let lean = |img: &Rgba8, right: bool| post_x(img, img.height / 6, right) - post_x(img, img.height * 5 / 6, right);
    let raw = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(w, h)).image;
    assert!(lean(&raw, false).abs() > 8.0 && lean(&raw, true).abs() > 8.0, "the posts lean in the photo: {} {}", lean(&raw, false), lean(&raw, true));
    for mode in [Upright::Vertical, Upright::Auto] {
        let img = upright_render(&src, mode);
        for right in [false, true] {
            assert!(
                lean(&img, right).abs() < 2.5,
                "{mode:?}: the {} post still leans {} px",
                if right { "right" } else { "left" },
                lean(&img, right)
            );
        }
    }
}

/// A ceremony under a white gazebo, shot level with a long lens but rolled 1.6°
/// (portrait). Two white posts stand up the whole frame; the deck's boards run away to the horizon (they meet
/// inside the photo); two drapes hang diagonally from the roof; a couple stands between the posts. Upright
/// Vertical said "the straight lines point in different directions" and did nothing.
fn gazebo(w: usize, h: usize, fwd: lcc_geom::Homography) -> Rgb32f {
    let l = w.max(h) as f64 / 2.0;
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    synth(
        w,
        h,
        move |p| fwd.apply(Point::new((p.x - cx) / l, (p.y - cy) / l)),
        move |q| {
            let (x, y) = (q.x, q.y);
            for px in [-0.47, 0.47] {
                if (x - px).abs() < 0.035 {
                    return [0.95; 3];
                }
            }
            // drapes from the roof's middle out and down, thin bright bands
            for (x0, x1) in [(-0.05, -0.3), (0.05, 0.3)] {
                let (y0, y1) = (-1.0, 0.25);
                if y > y0 && y < y1 {
                    let t = (y - y0) / (y1 - y0);
                    if (x - (x0 + (x1 - x0) * t)).abs() < 0.02 {
                        return [0.7; 3];
                    }
                }
            }
            // the couple: a dark suit and a white gown, a little tilted
            for (px, half_w, tilt, v) in [(-0.1, 0.07, 6.0f64, 0.85f32), (0.1, 0.06, -5.0, 0.08)] {
                let (s, c) = tilt.to_radians().sin_cos();
                let (dx, dy) = (x - px, y - 0.25);
                let (u, t) = (dx * c - dy * s, dx * s + dy * c);
                if t.abs() < 0.4 && u.abs() < half_w * (1.0 + 0.8 * (t + 0.4)) {
                    return [v; 3];
                }
            }
            if y > 0.3 {
                // deck boards running to a point on the horizon (inside the photo)
                let a = x.atan2(y + 0.1);
                if (a * 14.0).rem_euclid(1.0) < 0.12 {
                    return [0.15; 3];
                }
                return [0.55; 3];
            }
            // sky, a railing line
            if (y - 0.05).abs() < 0.01 { [0.3; 3] } else { [0.62; 3] }
        },
    )
}

#[test]
fn upright_vertical_follows_the_posts_not_the_deck_or_the_drapes() {
    let (w, h) = (600usize, 900usize);
    let shot = lcc_develop::Geometry { rotate: 1.6, ..Default::default() };
    let src = gazebo(w, h, crate::transform::manual(&shot));
    let a = crate::upright::analyze_source(&src, &SourceInfo::default(), &DevelopSettings::default());
    assert!(a.vertical_vp.is_some(), "the posts give a vertical vanishing point: {:?}", a.vertical_why);
    let post_x = |img: &Rgba8, y: usize, right: bool| {
        let (a, b) = if right { (img.width * 3 / 4, img.width) } else { (0, img.width / 4) };
        let (mut s, mut n) = (0.0f64, 0.0f64);
        for x in a..b {
            if img.get(x, y)[1] > 235 {
                s += x as f64;
                n += 1.0;
            }
        }
        s / n.max(1.0)
    };
    let lean = |img: &Rgba8, right: bool| post_x(img, img.height / 8, right) - post_x(img, img.height * 5 / 8, right);
    let raw = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(w, h)).image;
    assert!(lean(&raw, false).abs() > 6.0 && lean(&raw, true).abs() > 6.0, "the posts lean: {} {}", lean(&raw, false), lean(&raw, true));
    for mode in [Upright::Vertical, Upright::Auto] {
        let img = upright_render(&src, mode);
        for right in [false, true] {
            // (the measure counts the columns brighter than a threshold, so it moves in half pixels: process V14 gives
            // 1.5 and 1, V15's sharper edge one more half pixel; the raw render leans more than 6)
            assert!(
                lean(&img, right).abs() < 2.5,
                "{mode:?}: the {} post still leans {} px",
                if right { "right" } else { "left" },
                lean(&img, right)
            );
        }
    }
}

/// Do no harm: a gown's folds spreading to the floor point at a far point too, but they are short and there is
/// no post, wall or door among them: Upright Vertical leaves such a photo alone.
#[test]
fn upright_vertical_leaves_a_gown_without_structure_alone() {
    let (w, h) = (600usize, 900usize);
    let l = 450.0;
    let src = synth(
        w,
        h,
        |p| Point::new((p.x - 300.0) / l, (p.y - 450.0) / l),
        |q| {
            let (x, y) = (q.x, q.y);
            // the gown: from the waist (y = −0.1) to the floor (y = 0.9), widening
            if y > -0.1 && y < 0.9 && x.abs() < 0.08 + 0.45 * (y + 0.1) {
                // folds: soft, wavy dark lines that all aim at a point far below (y = 3)
                let a = x.atan2(3.0 - y) + 0.012 * (y * 23.0).sin();
                let band = (a * 40.0).rem_euclid(1.0) < 0.15;
                let piece = ((y * 9.0).floor() as i64 + (a * 40.0).floor() as i64).rem_euclid(3) == 0;
                return if band && piece { [0.55; 3] } else { [0.92; 3] };
            }
            // a plain, soft background
            [0.35 + 0.05 * (x as f32); 3]
        },
    );
    let a = crate::upright::analyze_source(&src, &SourceInfo::default(), &DevelopSettings::default());
    assert!(a.vertical_vp.is_none(), "folds are not structure: {:?}", a.vertical_vp);
    assert!(crate::upright::shortfall(Upright::Vertical, &a).is_some(), "and it says why");
}

/// Auto's note follows what Auto did: a tilted horizon it won't fix (over 5°) and a vertical correction too steep
/// to make both say why, while a level horizon it accepts says nothing.
#[test]
fn upright_auto_says_why_whenever_it_leaves_the_photo_alone() {
    use crate::upright::{Analysis, Reject, Segment, shortfall, solve};
    use lcc_develop::Upright;
    use lcc_geom::Homography;
    let line = |deg: f64, y: f64| {
        let (s, c) = deg.to_radians().sin_cos();
        Segment { a: Point::new(-0.4 * c, y - 0.4 * s), b: Point::new(0.4 * c, y + 0.4 * s) }
    };
    // a level horizon: Auto accepts a zero-degree correction, so it has nothing to explain
    let level = Analysis { horizontal: vec![line(0.0, -0.2), line(0.0, 0.2)], ..Analysis::default() };
    assert_eq!(shortfall(Upright::Auto, &level), None);
    // a horizon 10° off: Auto leaves it alone, and says so
    let tilted = Analysis { horizontal: vec![line(10.0, -0.2), line(10.0, 0.2)], ..Analysis::default() };
    assert_eq!(solve(Upright::Auto, &tilted), Homography::IDENTITY);
    assert_eq!(shortfall(Upright::Auto, &tilted), Some(Reject::TooFew.message()));
    // lines meeting just below the photo: too steep for Auto, which says so; Vertical still corrects them
    let steep = Analysis { vertical_vp: Some([0.0, 0.3, 1.0]), ..Analysis::default() };
    assert_eq!(solve(Upright::Auto, &steep), Homography::IDENTITY);
    assert_eq!(shortfall(Upright::Auto, &steep), Some(Reject::TooSteep.message()));
    assert_ne!(solve(Upright::Vertical, &steep), Homography::IDENTITY);
    // Level with no lines at all says there are too few, not that they disagree
    assert_eq!(shortfall(Upright::Level, &Analysis::default()), Some(Reject::TooFew.message()));
}

/// Issue #2976: an alpha plane resamples exactly as the pixels do (here: a grey copy of the same
/// plane), for plain, cropped / straightened / flipped / resized and warped frames; areas the warp
/// brings in from outside the source are transparent.
#[test]
fn alpha_follows_the_pixels_through_every_frame() {
    use crate::geometry::Frame;
    use lcc_geom::Orientation;
    use lcc_geom::Rect;
    use lcc_raster::Plane;
    let (w, h) = (240, 160);
    let plane = Plane::from_fn(w, h, |x, y| grid_value(Point::new(x as f64 + 0.5, y as f64 + 0.5), 24.0));
    let grey = Rgb32f::from_fn(w, h, |x, y| [plane.get(x, y); 3]);
    let mut cropped = DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
    cropped.crop.geometry.rect = Rect::new(0.1, 0.2, 0.9, 0.7);
    cropped.crop.geometry.angle = 3.0;
    cropped.crop.flip_h = true;
    let mut lens = DevelopSettings::default();
    lens.optics.distortion = 40.0;
    lens.geometry.vertical = -30.0;
    for (name, s, out) in [("plain", DevelopSettings::default(), (w, h)), ("cropped", cropped, (90, 70)), ("warped", lens, (180, 120))] {
        let f = Frame::new(w, h, &s, true);
        let (ow, oh) = out;
        let a = f.sample_alpha(&plane, ow, oh);
        // (an alpha plane samples bilinearly in every process, so it is held to the pixels sampled bilinearly: where
        // process V15's filter puts a pixel's value is not the alpha's business, where it reads is)
        let c = Frame { filter: crate::geometry::WarpFilter::Bilinear, ..f.clone() }.sample(&grey, ow, oh);
        assert_eq!((a.width, a.height), (ow, oh), "{name}");
        let mut outside = 0;
        for (i, (&av, px)) in a.data.iter().zip(&c.data).enumerate() {
            if px[1] == crate::geometry::BLANK[1] && px[0] == crate::geometry::BLANK[0] {
                assert_eq!(av, 0.0, "{name}: outside the source at {i}");
                outside += 1;
                continue;
            }
            assert!((av - px[1].clamp(0.0, 1.0)).abs() < 1e-4, "{name} at {i}: alpha {av} vs pixel {}", px[1]);
        }
        if name == "warped" {
            assert!(outside > 0, "the warp brings in area from outside the source");
        }
    }
}

// ------------------------------------------------------------------------------- Lightroom's stored Upright

/// Lightroom's Auto Upright matrix for a reception-room photo (8 Nov 2026, 8192 × 5464), as its XMP stores it.
const LRC_AUTO: [f64; 9] = [0.957894731, -0.045975785, 0.001016560, -0.051529458, 0.923672939, -0.020471191, -0.035187515, -0.133181893, 1.0];
/// That edit's crop (left, top, right, bottom).
const LRC_CROP: [f64; 4] = [0.031074, 0.0, 0.921448, 0.890374];
/// Measured independently: the homography from Lightroom's export of that edit (`u, v` in 0..1) to the uncropped,
/// uncorrected render of the same raw (`x / width, y / height`), fitted by image correlation (NCC 0.986).
const MEASURED_EXPORT_TO_SOURCE: [f64; 9] = [0.92756, 0.04614, 0.03257, 0.05262, 0.96491, 0.02404, 0.0393, 0.12998, 1.0];

fn lrc_auto_settings() -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.geometry.upright = Upright::Auto;
    s.geometry.lrc_upright = Some(lcc_geom::Homography(LRC_AUTO));
    let [l, t, r, b] = LRC_CROP;
    s.crop.geometry.rect = lcc_geom::Rect::new(l, t, r, b);
    s
}

/// Where an export pixel `(u, v)` of Lightroom's edit comes from in the source (`x / width, y / height`), by the
/// independent measurement.
fn measured_source_of(u: f64, v: f64) -> Point {
    lcc_geom::Homography(MEASURED_EXPORT_TO_SOURCE).apply(Point::new(u, v))
}

#[test]
fn lightrooms_stored_upright_matrix_maps_like_lightroom() {
    let (w, h) = (8192.0, 5464.0);
    let s = lrc_auto_settings();
    let hm = crate::upright::homography(&s.geometry, w, h).inverse().expect("invertible");
    let l = w.max(h) / 2.0;
    let [cl, ct, cr, cb] = LRC_CROP;
    for (u, v) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.5, 0.5)] {
        // export → Lightroom's corrected frame (the crop is in it) → centred → source
        let r = Point::new(cl + (cr - cl) * u, ct + (cb - ct) * v);
        let c = hm.apply(Point::new((r.x * w - w / 2.0) / l, (r.y * h - h / 2.0) / l));
        let got = Point::new((c.x * l + w / 2.0) / w, (c.y * l + h / 2.0) / h);
        let want = measured_source_of(u, v);
        assert!(got.dist(want) < 2e-3, "({u}, {v}): {got:?} vs measured {want:?}");
    }
}

#[test]
fn a_render_with_lightrooms_matrix_shows_lightrooms_frame() {
    // a grid source, 3:2 like the photo; the output is Lightroom's cropped, corrected frame
    let (w, h) = (600usize, 400usize);
    let pattern = |p: Point| grid_value(p, 24.0);
    let src = synth(w, h, |p| p, |p| [pattern(p); 3]);
    let s = lrc_auto_settings();
    let rendered = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(w, h));
    let out = &rendered.image;
    // what Lightroom shows at each output pixel: the grid at the measured source point
    let (ow, oh) = (out.width, out.height);
    let (mut got, mut want) = (Vec::new(), Vec::new());
    for y in (0..oh).step_by(2) {
        for x in (0..ow).step_by(2) {
            let q = measured_source_of((x as f64 + 0.5) / ow as f64, (y as f64 + 0.5) / oh as f64);
            want.push(f64::from(pattern(Point::new(q.x * w as f64, q.y * h as f64))));
            let px = out.get(x, y);
            got.push(f64::from(px[1]));
        }
    }
    // the share of the frame the render shows as blank canvas: what the render reports as not the photo. (The blank canvas is an
    // opaque light grey, so it is neither an alpha under 255 nor a black pixel, and a pixel of the grid can have its value:
    // a count by colour read 0.5 % of this render as blank when none of it is.)
    let blank_share = |r: &crate::Rendered| {
        r.coverage.as_deref().map_or(0.0, |c| {
            let (w, h) = (r.image.width, r.image.height);
            (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).filter(|&(x, y)| !c.covers(x, y)).count() as f64 / (w * h) as f64
        })
    };
    let ncc = {
        let (mg, mw) = (got.iter().sum::<f64>() / got.len() as f64, want.iter().sum::<f64>() / want.len() as f64);
        let (mut sgw, mut sgg, mut sww) = (0.0, 0.0, 0.0);
        for (g, v) in got.iter().zip(&want) {
            sgw += (g - mg) * (v - mw);
            sgg += (g - mg) * (g - mg);
            sww += (v - mw) * (v - mw);
        }
        sgw / (sgg * sww).sqrt().max(1e-12)
    };
    assert!(ncc > 0.8, "the render follows Lightroom's stored correction: NCC {ncc:.3}");
    assert_eq!(blank_share(&rendered), 0.0, "Lightroom's crop shows no blank corner");
    // the count is live: a strong keystone leaves blank corners, and it counts the same share as the pixels' own colour does on
    // a source without that grey in it (a smooth gradient)
    let mut keystoned = DevelopSettings::default();
    keystoned.geometry.vertical = -60.0;
    keystoned.geometry.rotate = 4.0;
    let gradient = Rgb32f::from_fn(w, h, |x, y| [0.05 + 0.0005 * x as f32, 0.1 + 0.0005 * y as f32, 0.3]);
    let bent = render(&gradient, &SourceInfo::default(), &keystoned, &RenderRequest::fit(w, h));
    let (share, by_colour) = (blank_share(&bent), blank_fraction(&bent.image));
    assert!(share > 0.03 && (share - by_colour).abs() < 0.005, "a keystone leaves blank corners: {share} by coverage, {by_colour} by colour");
}

/// Decoding keeps negative channels (upstream #2278); Upright's line finding still sees the source clipped at zero.
#[test]
fn upright_analysis_clips_negative_channels_first() {
    let mut img = keystoned_grid(300, 200, lcc_geom::Homography::IDENTITY, 20.0);
    for (i, p) in img.data.iter_mut().enumerate() {
        if i % 7 == 0 {
            p[0] = -0.2;
        }
    }
    let clipped = img.map(|p| p.map(|v| v.max(0.0)));
    let s = DevelopSettings::default();
    let a = crate::upright::analysis_luminance(&img, &SourceInfo::default(), &s, 200);
    let b = crate::upright::analysis_luminance(&clipped, &SourceInfo::default(), &s, 200);
    assert!(a.data == b.data, "negative channels changed the analysis plane");
}

/// Issue #861: a crop extended past the photo shows blank canvas there (never the edge pixels drawn out), reports
/// it as not the photo, and a fill of it placed past the photo's edge covers it.
#[test]
fn an_extended_crop_shows_blank_canvas_and_its_fill() {
    use std::sync::Arc;
    let (w, h) = (200usize, 100usize);
    let src = Rgb32f::from_fn(w, h, |x, _| [0.1 + 0.6 * x as f32 / w as f32, 0.3, 0.2]);
    let mut s = DevelopSettings::default();
    s.crop.extend = true;
    s.crop.geometry.rect = lcc_geom::Rect::new(-0.25, 0.0, 1.0, 1.0);
    let frame = crate::geometry::Frame::new(w, h, &s, true);
    let out = frame.sample(&src, 250, 100);
    assert_eq!(out.data[50 * 250 + 10], crate::geometry::BLANK, "blank past the photo");
    assert_ne!(out.data[50 * 250 + 200], crate::geometry::BLANK, "the photo on it");
    let cov = frame.coverage(w, h, 250, 100).expect("some pixels are not the photo");
    assert!(!cov.covers(10, 50) && cov.covers(200, 50));
    // without Extend the same rect stays on the photo
    let mut off = s.clone();
    off.crop.extend = false;
    assert!(crate::geometry::Frame::new(w, h, &off, true).crop.rect.x0 >= 0.0);
    // a fill past the left edge (normalized source x −0.25..0) covers the canvas, in the render as in its coverage
    struct One(Arc<lcc_genfill::PatchLayer>);
    impl crate::genpatch::PatchSource for One {
        fn patch(&self, _: &str, _: u32) -> Option<Arc<lcc_genfill::PatchLayer>> {
            Some(self.0.clone())
        }
    }
    let (pw, ph) = (75usize, 30usize);
    let rgb = Rgb32f::from_fn(pw, ph, |_, _| [0.05, 0.05, 0.6]);
    let alpha = lcc_raster::Plane::from_fn(pw, ph, |x, _| if x < 50 { 1.0 } else { 0.0 });
    let info = lcc_genfill::patch::PatchInfo { rect: [-0.25, 0.0, 0.125, 1.0], source_w: w as u32, source_h: h as u32, ..Default::default() };
    let layer = Arc::new(lcc_genfill::PatchLayer::new(info, rgb, alpha).unwrap());
    let id = "0123456789abcdef".to_string();
    s.edge_fill = Some(lcc_develop::EdgeFill {
        kind: lcc_develop::EdgeFillKind::ContentAware,
        fill: lcc_develop::GenFill { id, variants: 1, ..Default::default() },
        rect: [-0.25, 0.0, 0.125, 1.0],
    });
    let blank = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(250, 100));
    let filled_info = SourceInfo { generated: Some(crate::genpatch::GenStore(Arc::new(One(layer)))), ..SourceInfo::default() };
    let filled = render(&src, &filled_info, &s, &RenderRequest::fit(250, 100));
    assert!(blank.coverage.is_some() && filled.coverage.is_none());
    let (b, f) = (blank.image.data[50 * 250 + 10], filled.image.data[50 * 250 + 10]);
    assert!(f[2] > f[0] + 60 && f != b, "the fill shows past the photo: {f:?} (blank {b:?})");
    // on the photo the fill's weight is 0: the photo as it was
    assert_eq!(blank.image.data[50 * 250 + 200], filled.image.data[50 * 250 + 200]);
}

/// The size queries (`output_size`, `native_output_size`: what an export's width and height, its size limit
/// and its memory check are worked out from) draw the frame the render draws, embedded lens included. Without the
/// lens they gave the unshrunk crop's size, and the render, which shrinks the crop inside the corrected photo,
/// did not fill the size the export asked for.
#[test]
fn the_size_queries_see_the_embedded_lens_the_render_uses() {
    let (w, h) = (300usize, 200usize);
    let src = Rgb32f::from_fn(w, h, |x, y| [0.05 + 0.002 * x as f32, 0.1 + 0.002 * y as f32, 0.3]);
    let lens_with = |k: f64| EmbeddedLens {
        warp: Some(EmbeddedWarp { planes: [[1.0, k, 0.0, 0.0, 0.0, 0.0]; 3], center: Point::new(0.5, 0.5), radius: 0.6 }),
        ..Default::default()
    };
    let mut s = DevelopSettings::default();
    s.optics.lens_profile = true;
    let mut shrunk_cases = 0;
    for k in [-0.08, 0.08] {
        let info = SourceInfo { lens: Some(lens_with(k)), ..SourceInfo::default() };
        let render_frame = crate::frame_for(&src, &info, &s, true);
        let native = crate::native_output_size(w, h, &s, info.lens.as_ref());
        assert_eq!(native, render_frame.native_size(), "k {k}: the size query is the render's frame");
        let unlensed = crate::native_output_size(w, h, &s, None);
        assert_eq!(unlensed, (w as f64, h as f64));
        if native.0 < unlensed.0 - 1.0 {
            shrunk_cases += 1;
            // the crop is pulled in about its centre: same aspect, fewer source pixels
            assert!(((native.0 / native.1) - (w as f64 / h as f64)).abs() < 0.01, "k {k}: {native:?}");
            // a full-size export asks for the native size: the query and the render agree on it, and the render needs no
            // enlargement of the corrected area to fill it
            let exact = (native.0.round() as usize, native.1.round() as usize);
            let req = RenderRequest { exact_size: true, ..RenderRequest::fit(exact.0, exact.1) };
            assert_eq!(crate::output_size(w, h, &s, info.lens.as_ref(), &req), exact, "k {k}");
            let full = render(&src, &info, &s, &req).image;
            assert_eq!((full.width, full.height), exact, "k {k}");
            let crop = render_frame.crop.rect_px(render_frame.ow, render_frame.oh);
            assert!((crop.width() - exact.0 as f64).abs() < 1.0, "k {k}: the render's crop is {} px wide, the export {}", crop.width(), exact.0);
        }
    }
    assert!(shrunk_cases >= 1, "one sign of the correction pulls the crop in");
}

/// A grid of discs with lateral CA: the red plane magnified by `ar`, the blue by `ab` (about the centre).
/// `cell` is the grid's pitch as a fraction of the width.
pub(crate) fn ca_grid(w: usize, h: usize, ar: f64, ab: f64) -> Rgb32f {
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    // smooth-edged discs on a grid (edges in every direction); the edge is about a pixel and a quarter wide
    // at every size, so a bigger picture is the same scene drawn finer, not the same scene sharper
    let cell = w as f64 / 10.0;
    let soft = 1.2 * w as f64 / 600.0;
    let val = move |x: f64, y: f64| -> f32 {
        let (fx, fy) = ((x / cell).fract() - 0.5, (y / cell).fract() - 0.5);
        let d = fx.hypot(fy) * cell - cell * 0.28;
        (0.05 + 0.85 * (d / soft).clamp(-0.5, 0.5) + 0.425) as f32
    };
    Rgb32f::from_fn(w, h, |x, y| {
        let (x, y) = (x as f64 + 0.5, y as f64 + 0.5);
        let at = |a: f64| val(cx + (x - cx) / (1.0 + a), cy + (y - cy) / (1.0 + a));
        [at(ar), at(0.0), at(ab)]
    })
}

/// Issue #861 with Remove CA: Extend Past the Edge keeps its crop past the photo when the lateral CA is estimated
/// from the pixels, as it does when the CA is set by hand. (`frame_for` pulled the crop back inside every colour
/// plane after the estimate, undoing the extension and its fill.)
#[test]
fn an_extended_crop_keeps_its_extent_when_remove_ca_estimates_a_shift() {
    let src = ca_grid(600, 400, 0.004, -0.003);
    let mut s = DevelopSettings::default();
    s.optics.remove_ca = true;
    s.crop.extend = true;
    s.crop.geometry.rect = lcc_geom::Rect::new(-0.25, 0.0, 1.0, 1.0);
    let info = SourceInfo::default();
    let frame = crate::frame_for(&src, &info, &s, true);
    let est = frame.warp.as_ref().expect("a warp").ca;
    assert!(est[0] > 0.002 && est[2] < -0.001, "the test needs a CA estimate for the crop to react to: {est:?}");
    let by_hand = crate::geometry::Frame::with_lens(600, 400, &s, true, None);
    assert_eq!(frame.crop, by_hand.crop, "the extension survives the estimated CA");
    assert!(frame.crop.rect.x0 < -0.2);
    // and the render still shows blank canvas past the photo where the crop reaches beyond it
    let out = render(&src, &info, &s, &RenderRequest::fit(750, 400));
    assert!(out.coverage.is_some(), "the extension past the photo is still reported as not the photo");
    // without Extend the same estimate does pull the crop inside the photo's colour planes
    s.crop.extend = false;
    s.crop.geometry.rect = lcc_geom::Rect::UNIT;
    let shrunk = crate::frame_for(&src, &info, &s, true);
    assert!(shrunk.crop.rect.width() < 1.0 - 1e-4, "a cut crop is constrained: {:?}", shrunk.crop.rect);
}

/// The alpha plane is prefiltered like the pixels where that filter does not ring (Mitchell), and with
/// [`crate::geometry::ALPHA_PREFILTER`] where it does (Lanczos3, the Sharp / full-quality-shrink filter): the
/// matte's edge stays where the pixels' edge is, and a coverage plane gets no halo. Checked on a frame that shrinks
/// its source 3x, so the prefilter really runs.
#[test]
fn alpha_is_prefiltered_like_the_pixels_without_ringing() {
    use crate::geometry::{ALPHA_PREFILTER, Frame};
    use lcc_raster::Plane;
    let (w, h) = (300usize, 60usize);
    // a soft matte: 1 left of x = 150.3, 0 right of it, a one-pixel ramp between
    let edge = 150.3;
    let plane = Plane::from_fn(w, h, |x, _| (edge + 0.5 - (x as f64 + 0.5)).clamp(0.0, 1.0) as f32);
    let grey = Rgb32f::from_fn(w, h, |x, y| [plane.get(x, y); 3]);
    let (ow, oh) = (100usize, 20usize);
    // where the matte crosses one half along the middle row, sub-pixel, by linear interpolation
    let crossing = |row: &[f32]| {
        let i = row.windows(2).position(|p| p[0] >= 0.5 && p[1] < 0.5).expect("a crossing");
        i as f64 + 0.5 + f64::from((row[i] - 0.5) / (row[i] - row[i + 1]))
    };
    let mid = |p: &[f32]| p[(oh / 2) * ow..(oh / 2 + 1) * ow].to_vec();
    let mut by_filter = Vec::new();
    for filter in [Filter::Mitchell, Filter::Lanczos3] {
        let mut f = Frame::new(w, h, &DevelopSettings::default(), true);
        f.downscale = filter;
        assert!(f.sample_plan(w, h, ow, oh).prefilter.is_some(), "the frame shrinks its source");
        let alpha = f.sample_alpha(&plane, ow, oh);
        assert!(alpha.data.iter().all(|a| (0.0..=1.0).contains(a)));
        // the edge is where the pixels' edge is, to a fraction of an output pixel
        let pixels = f.sample(&grey, ow, oh);
        let pixel_row: Vec<f32> = (0..ow).map(|x| pixels.get(x, oh / 2)[1]).collect();
        let (ca, cp) = (crossing(&mid(&alpha.data)), crossing(&pixel_row));
        assert!((ca - cp).abs() < 0.1, "{filter:?}: alpha edge at {ca:.3}, pixels' at {cp:.3}");
        assert!((ca - edge / 3.0).abs() < 0.1, "{filter:?}: the edge is at {} not {ca:.3}", edge / 3.0);
        if filter == Filter::Mitchell {
            // Mitchell is the pixels' filter: the same numbers
            for (a, p) in mid(&alpha.data).iter().zip(&pixel_row) {
                assert!((a - p.clamp(0.0, 1.0)).abs() < 1e-5);
            }
        }
        by_filter.push(alpha.data);
    }
    // a Lanczos3 frame's alpha is the non-ringing filter's, exactly
    assert_eq!(by_filter[0], by_filter[1], "alpha takes {ALPHA_PREFILTER:?} when the pixels would ring");
}

/// `sample`, `try_sample` and the windows of `sample_windows` are one resample: the same pixels through an
/// orientation, a crop, a prefilter and a warp. (The orient / plan / prefilter prologue is written once; a change
/// to it must move all of them together.)
#[test]
fn the_sampling_entry_points_give_the_same_pixels() {
    use crate::PixelWindow;
    use crate::geometry::Frame;
    use lcc_geom::{Orientation, Rect};
    let (w, h) = (240usize, 160usize);
    let src =
        Rgb32f::from_fn(w, h, |x, y| [grid_value(Point::new(x as f64 + 0.5, y as f64 + 0.5), 24.0), 0.2 + 0.003 * x as f32, 0.1 + 0.004 * y as f32]);
    let mut turned = DevelopSettings { orientation: Orientation::Rotate90, ..Default::default() };
    turned.crop.geometry.rect = Rect::new(0.1, 0.2, 0.9, 0.7);
    turned.crop.flip_h = true;
    let mut lens = DevelopSettings::default();
    lens.optics.distortion = 30.0;
    for (name, s) in [("plain", DevelopSettings::default()), ("turned and cropped", turned), ("lens", lens)] {
        for filter in [Filter::Mitchell, Filter::Lanczos3] {
            let mut f = Frame::new(w, h, &s, true);
            f.downscale = filter;
            for (ow, oh) in [(80usize, 56usize), (200, 130)] {
                let a = f.sample(&src, ow, oh);
                let b = f.try_sample(&src, ow, oh).expect("a small resample allocates");
                assert_eq!(a.data, b.data, "{name} {filter:?} {ow}×{oh}: try_sample");
                // the whole output as two windows (a split in x) gives the same pixels
                let half = ow / 2;
                let wins = [PixelWindow { x: 0, y: 0, w: half, h: oh }, PixelWindow { x: half, y: 0, w: ow - half, h: oh }];
                let parts = f.sample_windows(&src, ow, oh, &wins);
                for (win, part) in wins.iter().zip(&parts) {
                    for y in 0..oh {
                        for x in 0..win.w {
                            let (got, want) = (part.get(x, y), a.get(win.x + x, y));
                            assert!(
                                (0..3).all(|c| (got[c] - want[c]).abs() < 1e-3),
                                "{name} {filter:?} {ow}×{oh}: window pixel {x},{y}: {got:?} vs {want:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

/// The mean colour fringe of an image: how far the red and blue channels are from the green one.
fn fringe(img: &Rgba8) -> f64 {
    img.data.iter().map(|p| (f64::from(p[0]) - f64::from(p[1])).abs() + (f64::from(p[2]) - f64::from(p[1])).abs()).sum::<f64>() / img.len() as f64
}

/// Remove CA takes the colour fringes of a grid with lateral CA out, in the right direction (the test the cleanup of
/// 48a277e97 deleted): a render with it has under a third of the fringe the render without it has, and the manual
/// sliders at the same amounts do the same. A correction of the wrong sign would double the fringe instead.
#[test]
fn remove_ca_aligns_colour_planes() {
    let (w, h) = (640usize, 420usize);
    let (ar, ab) = (0.005, -0.004);
    let src = ca_grid(w, h, ar, ab);
    let before = render(&src, &SourceInfo::default(), &DevelopSettings::default(), &RenderRequest::fit(w, h)).image;
    let mut s = DevelopSettings::default();
    s.optics.remove_ca = true;
    let after = render(&src, &SourceInfo::default(), &s, &RenderRequest::fit(w, h)).image;
    let (fb, fa) = (fringe(&before), fringe(&after));
    assert!(fb > 4.0, "the grid has a fringe to take out: {fb:.2}");
    assert!(fa < fb * 0.35, "fringing {fb:.2} → {fa:.2}");
    // the manual sliders (±100 = ±0.003 of radial scale) at the same amounts do the same
    let mut m = DevelopSettings::default();
    m.optics.ca_red = ar / 0.003 * 100.0;
    m.optics.ca_blue = ab / 0.003 * 100.0;
    let manual = render(&src, &SourceInfo::default(), &m, &RenderRequest::fit(w, h)).image;
    assert!(fringe(&manual) < fb * 0.35, "manual {:.2}", fringe(&manual));
    // the estimate lands on the warp the sliders would make: red and blue scales, with the signs of the grid's
    let est = crate::frame_for(&src, &SourceInfo::default(), &s, true).warp.expect("a warp").ca;
    assert!(est[0] > 0.0 && est[2] < 0.0 && est[1] == 0.0, "{est:?}");
    assert!((est[0] - ar).abs() < 0.0008 && (est[2] - ab).abs() < 0.0008, "{est:?}");
}

/// An estimated CA adds to the manual one (red and blue each), it does not replace or subtract from it.
#[test]
fn the_estimated_ca_adds_to_the_manual_one() {
    let mut s = DevelopSettings::default();
    s.optics.ca_red = 30.0; // 0.0009
    s.optics.ca_blue = -10.0; // −0.0003
    let mut f = crate::geometry::Frame::new(300, 200, &s, true);
    let manual = f.warp.as_ref().expect("a manual CA warps").ca;
    f.add_lateral_ca([0.002, -0.001]);
    let ca = f.warp.as_ref().expect("a warp").ca;
    assert!((ca[0] - (manual[0] + 0.002)).abs() < 1e-12 && (ca[2] - (manual[2] - 0.001)).abs() < 1e-12, "{ca:?} on {manual:?}");
    assert_eq!(ca[1], 0.0, "green is the reference");
    // nothing estimated: the frame is as it was
    let before = f.clone();
    f.add_lateral_ca([0.0; 2]);
    assert_eq!(f, before);
    // an estimate on a frame with no warp makes one
    let mut plain = crate::geometry::Frame::new(300, 200, &DevelopSettings::default(), true);
    assert!(plain.warp.is_none());
    plain.add_lateral_ca([0.001, 0.0]);
    assert_eq!(plain.warp.as_ref().map(|w| w.ca), Some([0.001, 0.0, 0.0]));
}
