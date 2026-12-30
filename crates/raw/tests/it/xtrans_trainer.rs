//! The X-Trans filter trainer (`examples/xtrans_bench`) classes pixels from its own first-pass green. The shipped
//! filters are only right if that pass is the demosaic's.

#[path = "../../examples/xtrans_bench/proto.rs"]
#[allow(dead_code)]
mod proto;

use lcc_raw::demosaic::mosaic_from_rgb;
use lcc_raw::demosaic::xtrans_fit::first_pass_green;
use lcc_raw::{Cfa, Rgb32f};

#[test]
fn the_trainers_first_pass_green_is_the_demosaics() {
    // wider and taller than one 160-pixel tile, with edges in several directions and fine texture
    let (w, h) = (200usize, 172usize);
    let scene = Rgb32f::from_fn(w, h, |x, y| {
        let (fx, fy) = (x as f32, y as f32);
        let edge = if fx + 0.5 * fy > 140.0 { 0.35 } else { 0.0 };
        let lines = if x > 120 && (y / 3) % 2 == 0 { 0.2 } else { 0.0 };
        let lum = 0.25 + edge + lines + 0.1 * ((fx * 0.7).sin() * (fy * 0.9).cos());
        [lum * 0.9, lum * 0.8, lum * 0.6]
    });
    let cfa = Cfa::xtrans();
    let n = mosaic_from_rgb(&scene, &cfa);
    let ours = first_pass_green(&n).unwrap();
    let trainer = proto::green_dir(&proto::M::new(&n, &cfa, [1.0; 3]), 1e-3);
    assert_eq!((ours.len(), trainer.len()), (w * h, w * h));
    // the two repeat samples differently beyond the border, which reaches 3 pixels in
    let mut interpolated = 0;
    for y in 4..h - 4 {
        for x in 4..w - 4 {
            let i = y * w + x;
            assert!((ours[i] - trainer[i]).abs() < 1e-5, "({x}, {y}): {} against {}", ours[i], trainer[i]);
            interpolated += usize::from((ours[i] - n.data[i]).abs() > 1e-3);
        }
    }
    assert!(interpolated > w * h / 10, "only {interpolated} pixels differ from their sample: nothing was compared");
}
