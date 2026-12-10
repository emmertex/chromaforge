//! The "Filling spots" row's cancel: a fill stops, is left out of the picture, and is not started again by the next render.
//! Its own test binary: the cancel flag is process-wide.

use lcc_develop::{DevelopSettings, Spot, SpotMode};
use lcc_geom::Point;
use lcc_pipeline::{geometry::Frame, spots};
use lcc_raster::Rgb32f;
use std::sync::atomic::Ordering;

fn photo(w: usize, h: usize) -> Rgb32f {
    let mut img = Rgb32f::from_fn(w, h, |x, _| if (x / 8) % 2 == 0 { [0.2; 3] } else { [0.7; 3] });
    for y in 70..90 {
        for x in 90..110 {
            img.set(x, y, [0.0; 3]);
        }
    }
    img
}

fn fill(size: f64) -> Spot {
    Spot { mode: SpotMode::Fill, points: vec![Point::new(0.5, 0.5)], size, feather: 0.0, ..Default::default() }
}

#[test]
fn a_cancelled_fill_leaves_the_photo_alone_and_is_not_restarted() {
    let (w, h) = (200, 160);
    let frame = Frame::new(w, h, &DevelopSettings::default(), true);
    let ppl = frame.px_per_long(w);
    let before = photo(w, h);

    // cancelled before it can finish: the photo comes back as it was
    spots::fill_cancel().store(true, Ordering::Relaxed);
    let mut img = photo(w, h);
    spots::apply(&mut img, &[fill(0.06)], &frame, ppl);
    assert_eq!(img.data, before.data, "a cancelled fill changed the photo");

    // the next render of the same fill does not start it again, even with the flag cleared
    spots::fill_cancel().store(false, Ordering::Relaxed);
    let mut again = photo(w, h);
    spots::apply(&mut again, &[fill(0.06)], &frame, ppl);
    assert_eq!(again.data, before.data, "a cancelled fill was started again");

    // edit the spot and it fills
    let mut edited = photo(w, h);
    spots::apply(&mut edited, &[fill(0.07)], &frame, ppl);
    assert_ne!(edited.data, before.data, "an edited spot did not fill");
}
