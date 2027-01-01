//! A focus stack whose photos have little in common: each is sharp only in a strip, and only a band of the scene has any
//! texture. With a coarse grid of patches, and each photo placed by the chain of small versions from the reference where too
//! few of them matched, the far end was 0.63 px off; on a dense grid, from one refined neighbour to the next, 0.15 px. (On a
//! real stack of 201 photos the difference was 20 px and doubled edges.)

use lcc_geom::{Homography, Point};
use lcc_merge::focus::{FocusOptions, Load, stack_focus};
use lcc_merge::frame::Frame;
use lcc_merge::{MergeError, no_progress};
use lcc_raster::blur::gaussian;
use lcc_raster::resample::{Filter, fit};
use lcc_raster::{Plane, Rgb32f};

mod common;
use common::{Rng, corner_error};

const W: usize = 1600;
const H: usize = 1066;
const N: usize = 8;
/// Blur (σ, px) per photo away from the focus.
const BLUR: f32 = 1.2;
/// Height (px) of the textured band, the rest of the scene is plain.
const BAND: usize = 300;

/// Noise smoothed by σ = `s` px, with mean 0 and standard deviation 1.
fn grain(seed: u64, s: f32) -> Plane {
    let mut rng = Rng(seed);
    let mut p = Plane::new(W, H);
    p.data.iter_mut().for_each(|v| *v = rng.gauss());
    let p = gaussian(&p, s);
    let sd = (p.data.iter().map(|v| v * v).sum::<f32>() / p.data.len() as f32).sqrt();
    p.map(|v| v / sd)
}

/// Scene → photo k: a little more magnified than the last, and wobbling on its tripod.
fn motion(k: usize) -> Homography {
    let mut rng = Rng(0x9e37_79b9 * (k as u64 + 1));
    let (s, turn) = (1.0 + 0.001 * k as f64, 5e-5 * f64::from(rng.gauss()));
    let (dx, dy) = (0.5 * f64::from(rng.gauss()), 0.5 * f64::from(rng.gauss()));
    let (c, n, cx, cy) = (s * turn.cos(), s * turn.sin(), W as f64 / 2.0, H as f64 / 2.0);
    Homography([c, -n, cx + dx - c * cx + n * cy, n, c, cy + dy - n * cx - c * cy, 0.0, 0.0, 1.0])
}

#[test]
fn photos_with_little_to_match_stay_in_line() {
    let (fine, mid, coarse) = (grain(1, 0.8), grain(2, 2.2), grain(3, 7.0));
    let scene = Plane::from_fn(W, H, |x, y| {
        let own = 0.5 * fine.get(x, y) + 0.6 * mid.get(x, y) + 0.6 * coarse.get(x, y);
        if y.abs_diff(H / 2) < BAND / 2 { 0.15 * (1.0 + 0.16 * own) } else { 0.15 }
    });
    // the scene at every blur, in steps of half a photo
    let blurred: Vec<Plane> = (0..2 * N).map(|b| gaussian(&scene, 0.6 + 0.5 * BLUR * b as f32)).collect();
    let frames: Vec<Rgb32f> = (0..N)
        .map(|k| {
            let back = motion(k).inverse().unwrap();
            let mut rng = Rng(k as u64 + 77);
            let mut img = Rgb32f::from_fn(W, H, |x, y| {
                let q = back.apply(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                // depth runs from left to right, through all the photos
                let away = ((q.x / W as f64) * (N - 1) as f64 - k as f64).abs() * 2.0;
                let p = &blurred[(away.round() as usize).min(2 * N - 1)];
                [lcc_merge::features::bilinear(p, q.x.clamp(0.0, W as f64) as f32, q.y.clamp(0.0, H as f64) as f32); 3]
            });
            for p in &mut img.data {
                *p = [(p[0] + (2e-5 * p[0] + 2e-8).sqrt() * rng.gauss()).max(0.0); 3];
            }
            img
        })
        .collect();
    // small versions as far below the frame as a 1200 px one is below a 45 MP raw
    let load = |i: usize, what: Load| -> Result<Frame, MergeError> {
        let small = W * 1200 / 8256;
        let img = if what == Load::Align { fit(&frames[i], small, small, Filter::Box) } else { frames[i].clone() };
        Ok(Frame::from_linear_rec2020(img, None))
    };
    let r = stack_focus(N, &load, &FocusOptions::default(), &no_progress).unwrap();
    assert!(r.skipped.is_empty(), "{:?}", r.skipped);
    let to_scene = motion(r.reference).inverse().unwrap();
    let errors: Vec<f64> = (0..N).map(|k| corner_error(&r.alignments[k].h, &motion(k).mul(&to_scene), W as f64, H as f64)).collect();
    eprintln!("corner errors {errors:.3?} px");
    assert!(errors.iter().all(|e| *e < 0.35), "corner errors {errors:.3?} px");
}
