//! The colour NR's noise model of V14 and earlier edits is what it was before process V15: the variances `joint_noise`
//! gives for chains of the resamplings a V14 frame has (`Frame::noise_steps`), and the steps themselves, pinned by a hash
//! of their bits taken on the build before V15. Public API only, so it runs unchanged on the build the hashes come from.
//!
//! `<PREFIX>_GOLDEN_PRINT=1 cargo test -p lcc-pipeline --test it noise_model_golden -- --nocapture` prints the table.

use lcc_develop::{DevelopSettings, EmbeddedLens, EmbeddedWarp, ProcessVersion};
use lcc_geom::{Point, Rect};
use lcc_pipeline::geometry::Frame;
use lcc_pipeline::sensor_noise::{Chain, Develop, Resample, SensorNoise, joint_noise};
use lcc_raster::resample::Filter;

const MATRIX: [[f32; 3]; 3] = [[1.62, -0.52, -0.10], [-0.16, 1.38, -0.22], [0.03, -0.41, 1.38]];
const MULTIPLIERS: [f32; 3] = [2.05, 1.0, 1.48];

fn fnv(h: u64, v: u32) -> u64 {
    (h ^ u64::from(v)).wrapping_mul(0x0100_0000_01b3)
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

/// The hash of a model's variances of Y, R−Y and B−Y at a spread of luminances, or `None` for no model.
fn model_hash(develop: Develop, steps: &[Resample]) -> Option<u64> {
    let noise = SensorNoise::new(1.7e-3, 1e-5)?;
    let model = joint_noise(noise, &Chain { develop, multipliers: MULTIPLIERS, matrix: MATRIX, resample: steps })?;
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for c in 0..3 {
        for y in [0.002f32, 0.01, 0.05, 0.2, 0.6, 1.0] {
            h = fnv(h, model.var(c, y).to_bits());
        }
    }
    Some(h)
}

/// (name, steps): the chains a V14 render makes, by hand and from real frames.
fn chains() -> Vec<(String, Vec<Resample>)> {
    let mut v = vec![
        ("none".to_string(), vec![]),
        ("a shift".to_string(), vec![Resample::Shift { x: 0.37, y: 0.61 }]),
        ("a varying phase".to_string(), vec![Resample::Bilinear]),
        (
            "resize then shift".to_string(),
            vec![Resample::Resize { from: (768, 512), to: (384, 256), filter: Filter::Lanczos3 }, Resample::Shift { x: 0.2, y: 0.9 }],
        ),
        (
            "resize then varying".to_string(),
            vec![Resample::Resize { from: (768, 512), to: (192, 128), filter: Filter::Mitchell }, Resample::Bilinear],
        ),
    ];
    let scene_size = (300usize, 200usize);
    let rect = |x0, y0, x1, y1| Rect { x0, y0, x1, y1 };
    #[allow(clippy::type_complexity)]
    let edits: Vec<(&str, Box<dyn Fn(&mut DevelopSettings)>, bool, (usize, usize))> = vec![
        ("frame: whole", Box::new(|_| {}), false, (300, 200)),
        ("frame: smaller", Box::new(|_| {}), false, (150, 100)),
        ("frame: fractional shift", Box::new(move |s| s.crop.geometry.rect = rect(0.0033, 0.005, 1.0, 1.0)), false, (299, 199)),
        ("frame: straighten", Box::new(|s| s.crop.geometry.angle = 1.3), false, (280, 190)),
        ("frame: lens", Box::new(|s| s.optics.lens_profile = true), true, (300, 200)),
        ("frame: lens, smaller", Box::new(|s| s.optics.lens_profile = true), true, (100, 67)),
    ];
    for (name, edit, with_lens, (w, h)) in edits {
        let mut s = DevelopSettings { process: ProcessVersion(14), ..DevelopSettings::default() };
        edit(&mut s);
        let l = lens();
        let frame = Frame::with_lens(scene_size.0, scene_size.1, &s, true, with_lens.then_some(&l));
        v.push((name.to_string(), frame.noise_steps(scene_size.0, scene_size.1, w, h)));
    }
    v
}

/// The pinned `(name, hash of the steps' Debug text, model hash for demosaic AHD, model hash for 2 x 2 binning)`, taken on staging 3fdb58a76.
const GOLDEN: &[(&str, u64, u64, u64)] = &[
    ("none", 0x09612b07b5ecb5a5, 0xa84b06bf32a86bb6, 0xf659f767d1008b98),
    ("a shift", 0x6d7db99660db65e5, 0x2591285ca9fababf, 0x78bf45eae5bccd2f),
    ("a varying phase", 0x18570684a2b5e469, 0xbd56490466d4a15b, 0xfa3195614be05ecb),
    ("resize then shift", 0x53bb3f8f79cb03ce, 0xbfb4055f505eff72, 0xa6263881fa977e8e),
    ("resize then varying", 0x8fcbeea2da4ec736, 0x5c6ad105117e2e26, 0x77a0304f9ea476b3),
    ("frame: whole", 0x09612b07b5ecb5a5, 0xa84b06bf32a86bb6, 0xf659f767d1008b98),
    ("frame: smaller", 0xcd8d5ff0696062a6, 0xb51b3cfc08dac4be, 0xa14abc9c1c0b930e),
    ("frame: fractional shift", 0x18570684a2b5e469, 0xbd56490466d4a15b, 0xfa3195614be05ecb),
    ("frame: straighten", 0x18570684a2b5e469, 0xbd56490466d4a15b, 0xfa3195614be05ecb),
    ("frame: lens", 0x18570684a2b5e469, 0xbd56490466d4a15b, 0xfa3195614be05ecb),
    ("frame: lens, smaller", 0x98e1e4e9d2f8a363, 0x5cd45b92ea2f0a72, 0xdf42aa7918c460d1),
];

#[test]
fn the_v14_noise_model_is_the_one_before_process_v15() {
    let print = lcc_brand::env_is_set("GOLDEN_PRINT");
    let mut seen = Vec::new();
    for (name, steps) in chains() {
        let text = format!("{steps:?}");
        let steps_hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| fnv(h, u32::from(b)));
        let ahd = model_hash(Develop::Demosaic(lcc_raw::Method::Ahd), &steps).unwrap_or(0);
        let binned = model_hash(Develop::Binned(2), &steps).unwrap_or(0);
        if print {
            println!("    (\"{name}\", 0x{steps_hash:016x}, 0x{ahd:016x}, 0x{binned:016x}),");
        }
        seen.push((name, steps_hash, ahd, binned));
    }
    if print {
        return;
    }
    assert_eq!(seen.len(), GOLDEN.len(), "the table of pinned hashes is empty or stale: print it on the build before V15");
    for (got, want) in seen.iter().zip(GOLDEN) {
        assert_eq!((got.0.as_str(), got.1, got.2, got.3), *want, "{}", got.0);
    }
}
