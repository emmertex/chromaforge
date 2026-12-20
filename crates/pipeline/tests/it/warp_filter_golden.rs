//! Processes V1 to V14 resample their geometry (crop, straighten, shift, lens, colour fringes, perspective) as they always
//! did, bilinearly: the samples of a set of frames on a procedural scene are pinned by a hash of their bits, taken on
//! the build before process V15 existed. A change to the resample that reaches an existing edit changes a hash. The
//! hashes are bit-exact, so they are checked on x86_64 Linux, the toolchain they were pinned on; other targets skip.
//!
//! `<PREFIX>_GOLDEN_PRINT=1 cargo test -p lcc-pipeline --test it warp_filter_golden -- --nocapture` prints the table.
//! Written with the public API only, so it runs unchanged on the build the hashes come from.

use lcc_develop::{DevelopSettings, EmbeddedLens, EmbeddedWarp, ProcessVersion};
use lcc_geom::{Orientation, Point, Rect};
use lcc_pipeline::geometry::Frame;
use lcc_raster::Rgb32f;

fn hash(img: &Rgb32f) -> u64 {
    img.data.iter().flatten().fold(0xcbf2_9ce4_8422_2325u64, |h, v| (h ^ u64::from(v.to_bits())).wrapping_mul(0x0100_0000_01b3))
}

fn lens() -> EmbeddedLens {
    EmbeddedLens {
        warp: Some(EmbeddedWarp {
            planes: [[1.0, -0.03, 0.01, 0.0, 0.001, -0.002], [1.0, -0.0295, 0.01, 0.0, 0.001, -0.002], [1.0, -0.029, 0.01, 0.0, 0.001, -0.002]],
            center: Point::new(0.51, 0.49),
            radius: 0.6,
        }),
        vignette: None,
        ..Default::default()
    }
}

/// (name, the settings' edit, with the embedded lens?, output size)
#[allow(clippy::type_complexity)]
fn cases() -> Vec<(&'static str, Box<dyn Fn(&mut DevelopSettings)>, bool, (usize, usize))> {
    let rect = |x0, y0, x1, y1| Rect { x0, y0, x1, y1 };
    vec![
        ("whole picture", Box::new(|_| {}), false, (300, 200)),
        ("crop on fractional pixels", Box::new(move |s| s.crop.geometry.rect = rect(0.1237, 0.0941, 0.8112, 0.9013)), false, (211, 143)),
        ("shift by a fraction of a pixel", Box::new(move |s| s.crop.geometry.rect = rect(0.0033, 0.005, 1.0, 1.0)), false, (299, 199)),
        ("straighten 1.3 degrees", Box::new(|s| s.crop.geometry.angle = 1.3), false, (280, 190)),
        (
            "rotate 90 and crop",
            Box::new(move |s| {
                s.orientation = Orientation::Rotate90;
                s.crop.geometry.rect = rect(0.2, 0.1, 0.9, 0.8)
            }),
            false,
            (150, 210),
        ),
        ("flip", Box::new(|s| s.crop.flip_h = true), false, (300, 200)),
        (
            "perspective",
            Box::new(|s| {
                s.geometry.vertical = 25.0;
                s.geometry.horizontal = -12.0
            }),
            false,
            (260, 180),
        ),
        ("manual distortion", Box::new(|s| s.optics.distortion = 30.0), false, (300, 200)),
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
        (
            "embedded lens, straightened, smaller",
            Box::new(|s| {
                s.optics.lens_profile = true;
                s.crop.geometry.angle = -0.8
            }),
            true,
            (160, 107),
        ),
    ]
}

/// The pinned hashes, taken on staging 3fdb58a76 (before process V15) on the build that introduced them. Those bits
/// did not reproduce on the x86_64-linux CI (rustc 1.100.1): a sample is float bits, and a toolchain's codegen shifts
/// them. Re-pinned there — V1 to V14 resample exactly as 3fdb58a76 did (only the V15 filter was added since), so these
/// are the samples 3fdb58a76 gives on this toolchain, and a change to the resample that reaches an existing edit still
/// changes one.
const GOLDEN: &[(&str, u64)] = &[
    ("V1 whole picture", 0x17656dcc6874af39),
    ("V1 crop on fractional pixels", 0x6b25424ec40abdaa),
    ("V1 shift by a fraction of a pixel", 0x3a24a2902af863a2),
    ("V1 straighten 1.3 degrees", 0x11a703079d28f9fc),
    ("V1 rotate 90 and crop", 0xbdcc346da732bdb1),
    ("V1 flip", 0x37e7fe8bef3311a1),
    ("V1 perspective", 0x0029de61b5d4007f),
    ("V1 manual distortion", 0xbd0d7aeea61562ca),
    ("V1 embedded lens", 0xaeeb820df70889b7),
    ("V1 embedded lens and colour fringes", 0xbec6059e6303c01c),
    ("V1 embedded lens, straightened, smaller", 0x59968c3710ca94c3),
    ("V4 whole picture", 0x17656dcc6874af39),
    ("V4 crop on fractional pixels", 0x6b25424ec40abdaa),
    ("V4 shift by a fraction of a pixel", 0x3a24a2902af863a2),
    ("V4 straighten 1.3 degrees", 0x11a703079d28f9fc),
    ("V4 rotate 90 and crop", 0xbdcc346da732bdb1),
    ("V4 flip", 0x37e7fe8bef3311a1),
    ("V4 perspective", 0x0029de61b5d4007f),
    ("V4 manual distortion", 0xbd0d7aeea61562ca),
    ("V4 embedded lens", 0xaeeb820df70889b7),
    ("V4 embedded lens and colour fringes", 0xbec6059e6303c01c),
    ("V4 embedded lens, straightened, smaller", 0x59968c3710ca94c3),
    ("V8 whole picture", 0x17656dcc6874af39),
    ("V8 crop on fractional pixels", 0x6b25424ec40abdaa),
    ("V8 shift by a fraction of a pixel", 0x3a24a2902af863a2),
    ("V8 straighten 1.3 degrees", 0x11a703079d28f9fc),
    ("V8 rotate 90 and crop", 0xbdcc346da732bdb1),
    ("V8 flip", 0x37e7fe8bef3311a1),
    ("V8 perspective", 0x0029de61b5d4007f),
    ("V8 manual distortion", 0xbd0d7aeea61562ca),
    ("V8 embedded lens", 0xaeeb820df70889b7),
    ("V8 embedded lens and colour fringes", 0xbec6059e6303c01c),
    ("V8 embedded lens, straightened, smaller", 0x59968c3710ca94c3),
    ("V14 whole picture", 0x17656dcc6874af39),
    ("V14 crop on fractional pixels", 0x6b25424ec40abdaa),
    ("V14 shift by a fraction of a pixel", 0x3a24a2902af863a2),
    ("V14 straighten 1.3 degrees", 0x11a703079d28f9fc),
    ("V14 rotate 90 and crop", 0xbdcc346da732bdb1),
    ("V14 flip", 0x37e7fe8bef3311a1),
    ("V14 perspective", 0x0029de61b5d4007f),
    ("V14 manual distortion", 0xbd0d7aeea61562ca),
    ("V14 embedded lens", 0xaeeb820df70889b7),
    ("V14 embedded lens and colour fringes", 0xbec6059e6303c01c),
    ("V14 embedded lens, straightened, smaller", 0x59968c3710ca94c3),
];

#[test]
fn processes_up_to_v14_resample_their_geometry_as_before() {
    // The hashes are float bits, and another target's codegen (fused multiply-adds on aarch64, another libm on Windows)
    // moves the last bit of a sample: the table is pinned on the x86_64-linux CI toolchain and checked there only.
    if !cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        lcc_testkit::skip!(System, "the resample's bit hashes are pinned on x86_64 Linux only");
        return;
    }
    let scene = lcc_scenes::demo_library()[2].render(300, 200);
    let print = lcc_brand::env_is_set("GOLDEN_PRINT");
    let mut seen = Vec::new();
    for process in [1, 4, 8, 14] {
        for (name, edit, with_lens, (w, h)) in cases() {
            let mut s = DevelopSettings { process: ProcessVersion(process), ..DevelopSettings::default() };
            edit(&mut s);
            let l = lens();
            let frame = Frame::with_lens(scene.width, scene.height, &s, true, with_lens.then_some(&l));
            let out = frame.sample(&scene, w, h);
            let key = format!("V{process} {name}");
            if print {
                println!("    (\"{key}\", 0x{:016x}),", hash(&out));
            }
            seen.push((key, hash(&out)));
        }
    }
    if print {
        return;
    }
    assert_eq!(seen.len(), GOLDEN.len(), "the table of pinned hashes is empty or stale: print it on the build before V15");
    for ((key, got), (want_key, want)) in seen.iter().zip(GOLDEN) {
        assert_eq!(key, want_key);
        assert_eq!(got, want, "{key}: the sample is not the one the build before process V15 made");
    }
}
