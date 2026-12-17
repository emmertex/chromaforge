//! Absolute quality of the Bayer methods on synthetic scenes with a known answer (F09).
use super::*;

const PATTERNS: [&str; 4] = ["RGGB", "BGGR", "GRBG", "GBRG"];
const METHODS: [(&str, Method); 5] =
    [("bilinear", Method::Bilinear), ("ppg", Method::Ppg), ("ahd", Method::Ahd), ("detail", Method::Detail), ("rcd", Method::Rcd)];

/// A luminance step across the line through the picture's centre with normal `(a, b)`, over a fixed tint.
fn step_edge(w: usize, h: usize, (a, b): (f32, f32)) -> Rgb32f {
    let (cx, cy) = (w as f32 / 2.0 - 0.37, h as f32 / 2.0 + 0.21);
    Rgb32f::from_fn(w, h, |x, y| {
        let lum = if a * (x as f32 + 0.5 - cx) + b * (y as f32 + 0.5 - cy) > 0.0 { 0.8 } else { 0.2 };
        [lum, lum * 0.85, lum * 0.6]
    })
}

/// Stripes two pixels wide, two apart, along rows (`horizontal`) or columns.
fn stripes(w: usize, h: usize, horizontal: bool) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, y| {
        let lum = if (if horizontal { y } else { x } / 2) % 2 == 0 { 0.8 } else { 0.2 };
        [lum, lum * 0.85, lum * 0.6]
    })
}

/// Two colours of similar brightness either side of a line with normal `(a, b)`.
fn colour_edge(w: usize, h: usize, (a, b): (f32, f32)) -> Rgb32f {
    let (cx, cy) = (w as f32 / 2.0 - 0.37, h as f32 / 2.0 + 0.21);
    Rgb32f::from_fn(w, h, |x, y| if a * (x as f32 + 0.5 - cx) + b * (y as f32 + 0.5 - cy) > 0.0 { [0.8, 0.3, 0.2] } else { [0.2, 0.3, 0.8] })
}

fn gradient(w: usize, h: usize) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, y| {
        let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
        [0.2 + 0.6 * fx * fy, 0.3 + 0.4 * fx + 0.2 * fy, 0.1 + 0.5 * (1.0 - fx) * (0.5 + 0.5 * fy)]
    })
}

fn scenes(w: usize, h: usize) -> Vec<(&'static str, Rgb32f)> {
    vec![
        ("gradient", gradient(w, h)),
        ("edge vertical", step_edge(w, h, (1.0, 0.0))),
        ("edge horizontal", step_edge(w, h, (0.0, 1.0))),
        ("edge 45", step_edge(w, h, (1.0, 1.0))),
        ("edge 135", step_edge(w, h, (1.0, -1.0))),
        ("edge 27", step_edge(w, h, (1.0, 2.0))),
        ("stripes horizontal", stripes(w, h, true)),
        ("stripes vertical", stripes(w, h, false)),
        ("colour edge vertical", colour_edge(w, h, (1.0, 0.0))),
        ("colour edge 45", colour_edge(w, h, (1.0, 1.0))),
    ]
}

/// PSNR (dB, border of 3 excluded) a method must reach on a scene whichever Bayer order it is mosaicked in: the worst of
/// the four orders measured on 2026-12-07, less 1.5 dB (a method that is "near exact", above 100 dB there, has a
/// floor of 100 dB or its measured value less 20: that far down the number is rounding). Order of the columns:
/// bilinear, PPG, AHD, Detail, RCD. A scene with an edge also has the dB AHD must hold over bilinear.
const FLOORS: [(&str, [f64; 5], Option<f64>); 10] = [
    ("gradient", [100.0, 58.5, 100.0, 73.7, 80.3], None),
    ("edge vertical", [29.5, 42.0, 42.0, 90.0, 46.0], Some(9.0)),
    ("edge horizontal", [28.0, 40.6, 40.6, 90.0, 44.8], Some(9.0)),
    ("edge 45", [27.5, 35.3, 33.9, 36.9, 33.6], Some(4.5)),
    ("edge 135", [27.5, 35.3, 33.9, 36.9, 33.6], Some(4.5)),
    ("edge 27", [27.0, 33.4, 33.4, 34.6, 32.2], Some(4.5)),
    ("stripes horizontal", [14.8, 27.4, 27.4, 27.4, 27.4], Some(9.0)),
    ("stripes vertical", [14.8, 27.4, 27.4, 27.4, 27.4], Some(9.0)),
    ("colour edge vertical", [28.3, 28.3, 28.3, 28.0, 28.3], None),
    ("colour edge 45", [27.3, 28.3, 27.3, 27.2, 28.3], None),
];

/// Absolute quality: every method keeps the PSNR it has now (less a margin) on smooth, edge, stripe and colour-edge
/// scenes in all four Bayer orders, and AHD, the default, stays well above bilinear on every edge. Comparing a method
/// with another can only say "no worse than"; these floors fail when AHD degrades by itself (a homogeneity choice
/// swapped, a candidate dropped) however the others fare.
#[test]
fn every_method_keeps_its_quality_on_synthetic_scenes() {
    let scenes = scenes(64, 48);
    assert_eq!(scenes.len(), FLOORS.len());
    for ((name, img), (fname, floors, over_bilinear)) in scenes.iter().zip(FLOORS) {
        assert_eq!(*name, fname);
        for pat in PATTERNS {
            let cfa = Cfa::bayer(pat).unwrap();
            let n = mosaic_from_rgb(img, &cfa);
            let db: Vec<f64> = METHODS.iter().map(|&(_, m)| psnr(&demosaic(&n, m), img, 3)).collect();
            for (i, (mname, _)) in METHODS.iter().enumerate() {
                assert!(db[i] >= floors[i], "{name} {pat} {mname}: {:.2} dB under the floor {:.1}", db[i], floors[i]);
            }
            if let Some(margin) = over_bilinear {
                assert!(
                    db[2] >= db[0] + margin,
                    "{name} {pat}: AHD {:.2} dB against bilinear {:.2} dB, which it must beat by {margin}",
                    db[2],
                    db[0]
                );
            }
        }
    }
}

/// Mean |green error| at red and blue sites within 3 pixels of a vertical (`vertical`) or horizontal edge.
fn edge_green_error(out: &Rgb32f, truth: &Rgb32f, cfa: &Cfa, vertical: bool) -> f64 {
    let (w, h) = (truth.width, truth.height);
    let (mut s, mut n) = (0.0f64, 0usize);
    for y in 4..h - 4 {
        for x in 4..w - 4 {
            let (along, centre) = if vertical { (x, w / 2) } else { (y, h / 2) };
            if along.abs_diff(centre) > 3 || cfa.color_at(x, y) == 1 {
                continue;
            }
            s += f64::from((out.get(x, y)[1] - truth.get(x, y)[1]).abs());
            n += 1;
        }
    }
    s / n as f64
}

/// Along a straight edge the green at a red or blue site is the mean of the two greens on the edge's side of it, not
/// of the two across it: on an axis-aligned edge every direction-aware method is exact (a swap of the horizontal and
/// vertical candidates, or of the homogeneity counts that choose between them, reads across the edge and misses by
/// a fifth of the step), while bilinear, which has no direction, is off by 0.036 on average over the band.
#[test]
fn green_next_to_an_axis_aligned_edge_is_interpolated_along_it() {
    for vertical in [true, false] {
        let img = step_edge(64, 48, if vertical { (1.0, 0.0) } else { (0.0, 1.0) });
        for pat in PATTERNS {
            let cfa = Cfa::bayer(pat).unwrap();
            let n = mosaic_from_rgb(&img, &cfa);
            for (name, m) in METHODS {
                let err = edge_green_error(&demosaic(&n, m), &img, &cfa, vertical);
                if m == Method::Bilinear {
                    assert!(err > 0.02, "{pat} vertical={vertical}: bilinear {err}: the band is too easy to tell directions apart");
                } else {
                    assert!(err < 1e-4, "{pat} vertical={vertical} {name}: mean green error {err} beside the edge");
                }
            }
        }
    }
}
