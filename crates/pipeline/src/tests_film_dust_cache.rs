//! Film dust through the stage cache: the cached resample must stay the plain one, so turning Film Dust off (or
//! changing it) after a render with it on shows the picture the settings describe, as an uncached render does.

use std::sync::Arc;

use lcc_develop::DevelopSettings;
use lcc_raster::{Plane, Rgb32f};

use crate::{RenderRequest, SourceInfo, StageCache, render, render_cached};

const W: usize = 320;
const H: usize = 240;
/// A speck of dust: dark in the photo and dark in the scanner's infrared pass (as in the engine's film dust test).
const SPECK: (i64, i64) = (80, 60);

fn on_speck(x: usize, y: usize) -> bool {
    (x as i64 - SPECK.0).pow(2) + (y as i64 - SPECK.1).pow(2) <= 4
}

fn scene() -> (Arc<Rgb32f>, SourceInfo) {
    let src = Rgb32f::from_fn(W, H, |x, y| if on_speck(x, y) { [0.02, 0.02, 0.02] } else { [0.4, 0.4, 0.4] });
    let ir = Plane::from_fn(W, H, |x, y| if on_speck(x, y) { 0.05 } else { 1.0 });
    (Arc::new(src), SourceInfo { infrared: Some(Arc::new(ir)), ..SourceInfo::default() })
}

fn settings(remove: f64, expand: f64) -> DevelopSettings {
    let mut s = DevelopSettings::default();
    s.film_dust.remove = remove;
    s.film_dust.expand = expand;
    s
}

/// The speck's centre pixel (red).
fn speck(r: &crate::Rendered) -> u8 {
    r.image.data[SPECK.1 as usize * r.image.width + SPECK.0 as usize][0]
}

fn req() -> RenderRequest {
    RenderRequest::fit(W, H)
}

#[test]
fn film_dust_fills_the_speck_and_the_speck_comes_back_when_it_is_turned_off() {
    let (src, info) = scene();
    let (on, off) = (settings(1.0, 1.0), settings(0.0, 1.0));
    let dark = speck(&render(&src, &info, &off, &req()));
    let filled = speck(&render(&src, &info, &on, &req()));
    assert!(filled > dark + 40, "the infrared speck is filled in: {dark} -> {filled}");

    // one cache, as the loupe has it: on, off, on again, off again, each as the uncached render of the same settings
    let cache = StageCache::default();
    for (name, s, expected) in [("on", &on, filled), ("off", &off, dark), ("on again", &on, filled), ("off again", &off, dark)] {
        let got = speck(&render_cached(&src, &info, s, &req(), &cache));
        assert_eq!(got, expected, "film dust {name}: the cached render shows {got}, the uncached one {expected}");
    }
}
