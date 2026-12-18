//! Process V15 resamples geometry with a clamped Catmull-Rom filter ([`lcc_pipeline::geometry::WarpFilter`]); V1 to V14
//! keep the bilinear one (`warp_filter_golden`). What V15 does and does not touch.

use lcc_develop::{DevelopSettings, EmbeddedLens, EmbeddedWarp, Process, ProcessVersion};
use lcc_geom::{Point, Rect};
use lcc_pipeline::PixelWindow;
use lcc_pipeline::geometry::{Frame, WarpFilter};
use lcc_raster::{Plane, Rgb32f};

fn settings(process: Process, edit: impl Fn(&mut DevelopSettings)) -> DevelopSettings {
    let mut s = DevelopSettings { process: process.version(), ..DevelopSettings::default() };
    edit(&mut s);
    s
}

fn lens() -> EmbeddedLens {
    EmbeddedLens {
        warp: Some(EmbeddedWarp {
            planes: [[1.0, -0.03, 0.01, 0.0, 0.001, -0.002], [1.0, -0.0295, 0.01, 0.0, 0.001, -0.002], [1.0, -0.029, 0.01, 0.0, 0.001, -0.002]],
            center: Point::new(0.51, 0.49),
            radius: 0.6,
        }),
        vignette: None,
        stages: Default::default(),
    }
}

fn frame(process: Process, src: &Rgb32f, with_lens: bool, edit: impl Fn(&mut DevelopSettings)) -> Frame {
    let l = lens();
    Frame::with_lens(src.width, src.height, &settings(process, edit), true, with_lens.then_some(&l))
}

/// A picture of hard edges: a checkerboard of 7-pixel squares, black 0.02 and white 0.98, with a bright line.
fn hard() -> Rgb32f {
    Rgb32f::from_fn(240, 160, |x, y| {
        let v = if (x / 7 + y / 7) % 2 == 0 { 0.02 } else { 0.98 };
        [v, v * 0.5 + 0.01, if x == 100 { 1.0 } else { v }]
    })
}

#[test]
fn the_filter_follows_the_process() {
    for p in Process::ALL {
        let expect = if p >= Process::V15 { WarpFilter::CatmullRomClamped } else { WarpFilter::Bilinear };
        assert_eq!(WarpFilter::of(p), expect, "{p:?}");
        let src = hard();
        assert_eq!(frame(p, &src, false, |_| {}).filter, expect, "{p:?}");
    }
    // new settings take the latest process, so the new filter; settings of an old photo keep theirs
    assert_eq!(WarpFilter::of(DevelopSettings::default().process.process()), WarpFilter::CatmullRomClamped);
    assert_eq!(WarpFilter::of(ProcessVersion(14).process()), WarpFilter::Bilinear);
    // a number from a newer build renders with this build's latest
    assert_eq!(WarpFilter::of(ProcessVersion(99).process()), WarpFilter::CatmullRomClamped);
}

/// The frame's name in the render cache's keys (`geo` is made from its `Debug`) differs, so a V14 render is never
/// served for V15 or the other way round.
#[test]
fn the_filter_is_part_of_the_frames_cache_key() {
    let src = hard();
    let (a, b) = (frame(Process::V14, &src, true, |_| {}), frame(Process::V15, &src, true, |_| {}));
    assert_ne!(format!("{a:?}"), format!("{b:?}"));
    assert_eq!(format!("{:?}", frame(Process::V15, &src, true, |_| {})), format!("{b:?}"));
}

/// Where the mapping lands on whole pixels, V15 gives the same pixels as V14, bit for bit (a flip, the whole picture, a
/// crop on whole pixels); where it moves the picture by a fraction of a pixel, it gives something else.
#[test]
fn v15_changes_only_what_a_fraction_of_a_pixel_moves() {
    let src = lcc_scenes::demo_library()[2].render(300, 200);
    let same: [(&str, Box<dyn Fn(&mut DevelopSettings)>, (usize, usize)); 3] = [
        ("whole picture", Box::new(|_| {}), (300, 200)),
        ("flip", Box::new(|s| s.crop.flip_h = true), (300, 200)),
        ("crop on whole pixels", Box::new(|s| s.crop.geometry.rect = Rect { x0: 0.1, y0: 0.25, x1: 0.7, y1: 0.75 }), (180, 100)),
    ];
    for (name, edit, (w, h)) in same {
        let (a, b) = (frame(Process::V14, &src, false, &edit).sample(&src, w, h), frame(Process::V15, &src, false, &edit).sample(&src, w, h));
        assert_eq!(a.data, b.data, "{name}");
    }
    let moved: [(&str, Box<dyn Fn(&mut DevelopSettings)>, bool, (usize, usize)); 5] = [
        ("shift by a fraction", Box::new(|s| s.crop.geometry.rect = Rect { x0: 0.0033, y0: 0.005, x1: 1.0, y1: 1.0 }), false, (299, 199)),
        ("straighten", Box::new(|s| s.crop.geometry.angle = 1.3), false, (280, 190)),
        ("perspective", Box::new(|s| s.geometry.vertical = 25.0), false, (260, 180)),
        ("embedded lens", Box::new(|s| s.optics.lens_profile = true), true, (300, 200)),
        (
            "embedded lens and colour fringes",
            Box::new(|s| {
                s.optics.lens_profile = true;
                s.optics.ca_red = 40.0;
                s.optics.ca_blue = -30.0
            }),
            true,
            (300, 200),
        ),
    ];
    for (name, edit, with_lens, (w, h)) in moved {
        let (a, b) = (frame(Process::V14, &src, with_lens, &edit).sample(&src, w, h), frame(Process::V15, &src, with_lens, &edit).sample(&src, w, h));
        assert_ne!(a.data, b.data, "{name}: V15 resamples differently");
        let mean = a.data.iter().zip(&b.data).map(|(p, q)| (0..3).map(|c| f64::from((p[c] - q[c]).abs())).sum::<f64>() / 3.0).sum::<f64>()
            / a.data.len() as f64;
        assert!(mean < 0.02, "{name}: the two differ by {mean} on average: a filter, not another picture");
    }
}

/// A picture of hard edges through the warps: no value of the output leaves the range of the source (no halo), and the
/// colour-fringe correction's separate red and blue samples keep to it too.
#[test]
fn v15_gives_hard_edges_no_halo_through_every_warp() {
    let src = hard();
    let (lo, hi) = src.data.iter().flatten().fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(*v), h.max(*v)));
    let warps: [(&str, Box<dyn Fn(&mut DevelopSettings)>, bool); 4] = [
        ("straighten", Box::new(|s| s.crop.geometry.angle = 2.1), false),
        (
            "perspective",
            Box::new(|s| {
                s.geometry.vertical = 30.0;
                s.geometry.horizontal = 10.0
            }),
            false,
        ),
        ("lens", Box::new(|s| s.optics.lens_profile = true), true),
        (
            "lens and colour fringes",
            Box::new(|s| {
                s.optics.lens_profile = true;
                s.optics.ca_red = 80.0;
                s.optics.ca_blue = -80.0
            }),
            true,
        ),
    ];
    for (name, edit, with_lens) in warps {
        let out = frame(Process::V15, &src, with_lens, &edit).sample(&src, 230, 150);
        // (outside the photo the warp shows its blank canvas, which is not a sample)
        let blank = lcc_pipeline::geometry::BLANK;
        for (i, v) in out.data.iter().enumerate() {
            if *v == blank {
                continue;
            }
            for c in 0..3 {
                assert!(v[c] >= lo - 1e-6 && v[c] <= hi + 1e-6, "{name}: pixel {i} channel {c} = {} outside [{lo}, {hi}]", v[c]);
            }
        }
    }
}

/// The reason for V15: a fine texture moved by a fraction of a pixel keeps its detail. High-pass energy of the output
/// against the picture left where it was.
#[test]
fn v15_keeps_the_fine_detail_a_fractional_shift_loses() {
    let f = 0.2f32;
    let src = Rgb32f::from_fn(128, 96, |x, y| [0.5 + 0.3 * (x as f32 * f * std::f32::consts::TAU).sin() * (y as f32 * 0.11).cos(); 3]);
    let energy = |img: &Rgb32f, margin: usize| {
        let (w, h) = (img.width, img.height);
        let mut s = 0.0f64;
        for y in margin..h - margin {
            for x in margin..w - margin {
                let v = |dx: isize| f64::from(img.get((x as isize + dx) as usize, y)[1]);
                s += (2.0 * v(0) - v(-1) - v(1)).powi(2);
            }
        }
        s
    };
    // half a pixel to the right and down: x0 = 0.5 / 128, y0 = 0.5 / 96, the same size minus one pixel
    let edit = |s: &mut DevelopSettings| s.crop.geometry.rect = Rect { x0: 0.5 / 128.0, y0: 0.5 / 96.0, x1: 1.0, y1: 1.0 };
    let (w, h) = (127, 95);
    let reference = Rgb32f::from_fn(w, h, |x, y| src.get(x, y));
    let e0 = energy(&reference, 6);
    let v14 = frame(Process::V14, &src, false, edit).sample(&src, w, h);
    let v15 = frame(Process::V15, &src, false, edit).sample(&src, w, h);
    let (e14, e15) = (energy(&v14, 6), energy(&v15, 6));
    assert!(e14 < 0.85 * e0, "V14 loses detail: {}", e14 / e0);
    assert!(e15 > 0.95 * e0, "V15 keeps it: {}", e15 / e0);
    assert!(e15 > 1.2 * e14, "{} against {}", e15 / e0, e14 / e0);
}

/// Masks and alpha planes follow the pixels' positions but sample bilinearly in every process: a matte must not ring.
#[test]
fn alpha_planes_keep_the_bilinear_sample_in_v15() {
    let src = hard();
    let alpha = Plane::from_fn(240, 160, |x, y| if (x / 9 + y / 9) % 2 == 0 { 0.0 } else { 1.0 });
    for (name, edit, with_lens) in [
        ("lens", Box::new(|s: &mut DevelopSettings| s.optics.lens_profile = true) as Box<dyn Fn(&mut DevelopSettings)>, true),
        ("straighten", Box::new(|s: &mut DevelopSettings| s.crop.geometry.angle = 1.7), false),
    ] {
        let (a, b) = (
            frame(Process::V14, &src, with_lens, &edit).sample_alpha(&alpha, 200, 130),
            frame(Process::V15, &src, with_lens, &edit).sample_alpha(&alpha, 200, 130),
        );
        assert_eq!(a.data, b.data, "{name}");
        assert!(b.data.iter().all(|v| (0.0..=1.0).contains(v)), "{name}");
    }
}

/// A window of the frame (the loupe's tiles) is the same pixels as that part of the whole sample.
#[test]
fn v15_windows_are_the_same_pixels_as_the_whole() {
    let src = lcc_scenes::demo_library()[2].render(300, 200);
    let f = frame(Process::V15, &src, true, |s| {
        s.optics.lens_profile = true;
        s.crop.geometry.angle = 0.6
    });
    let (w, h) = (280usize, 186usize);
    let whole = f.sample(&src, w, h);
    let wins = [PixelWindow { x: 30, y: 20, w: 90, h: 70 }, PixelWindow { x: 150, y: 100, w: 100, h: 80 }];
    for (win, got) in wins.iter().zip(f.sample_windows(&src, w, h, &wins)) {
        for y in 0..win.h {
            for x in 0..win.w {
                let (a, b) = (got.get(x, y), whole.get(win.x + x, win.y + y));
                for c in 0..3 {
                    assert!((a[c] - b[c]).abs() < 1e-4, "window {win:?} at ({x}, {y}): {a:?} against {b:?}");
                }
            }
        }
    }
}

/// Where the filter matters: a mapping that reads between pixels. (The GPU, which has only the bilinear sample until its
/// kernels have the new one, leaves every other frame where it is.)
#[test]
fn moves_between_pixels_says_where_the_filter_decides() {
    let src = lcc_scenes::demo_library()[2].render(300, 200);
    let cases: [(&str, Box<dyn Fn(&mut DevelopSettings)>, bool, (usize, usize), bool); 8] = [
        ("whole picture", Box::new(|_| {}), false, (300, 200), false),
        ("flip", Box::new(|s| s.crop.flip_h = true), false, (300, 200), false),
        ("crop on whole pixels", Box::new(|s| s.crop.geometry.rect = Rect { x0: 0.1, y0: 0.25, x1: 0.7, y1: 0.75 }), false, (180, 100), false),
        // (a smaller output is brought to size by the area prefilter, and the sample after it is a copy)
        ("a smaller output", Box::new(|_| {}), false, (150, 100), false),
        ("shift by a fraction", Box::new(|s| s.crop.geometry.rect = Rect { x0: 0.0033, y0: 0.005, x1: 1.0, y1: 1.0 }), false, (299, 199), true),
        ("straighten", Box::new(|s| s.crop.geometry.angle = 1.3), false, (280, 190), true),
        ("perspective", Box::new(|s| s.geometry.vertical = 25.0), false, (260, 180), true),
        ("embedded lens", Box::new(|s| s.optics.lens_profile = true), true, (300, 200), true),
    ];
    for (name, edit, with_lens, (w, h), moves) in cases {
        let f = frame(Process::V15, &src, with_lens, edit);
        assert_eq!(f.moves_between_pixels(src.width, src.height, w, h), moves, "{name}");
    }
}
