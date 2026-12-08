//! Hostile inputs of the demosaic entry points: inconsistent sizes, bad patterns, samples that are not finite,
//! stripe patterns that are not Bayer, near-black noise, gradients past the float range.
use super::*;

const METHODS: [Method; 5] = [Method::Bilinear, Method::Ppg, Method::Ahd, Method::Detail, Method::Rcd];
const PATTERNS: [&str; 4] = ["RGGB", "BGGR", "GRBG", "GBRG"];

fn lcg(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*seed >> 8) as f32 / (1u32 << 24) as f32
}

/// Luminance structure (a disc, stripes, a diagonal edge, texture) over a slow tint: photo-like, with edges.
fn scene(w: usize, h: usize) -> Rgb32f {
    Rgb32f::from_fn(w, h, |x, y| {
        let (fx, fy) = (x as f32, y as f32);
        let d = ((fx - w as f32 * 0.35).powi(2) + (fy - h as f32 * 0.4).powi(2)).sqrt();
        let lum = if d < w as f32 * 0.18 {
            0.85
        } else if x > w * 2 / 3 && (y / 3) % 2 == 0 {
            0.15
        } else if fx + fy * 0.5 > w as f32 * 1.1 {
            0.7
        } else {
            0.35 + 0.1 * ((fx * 0.7).sin() * (fy * 0.9).cos())
        };
        [lum * (0.9 + 0.1 * fx / w as f32), lum * 0.8, lum * (0.55 + 0.3 * fy / h as f32)]
    })
}

fn bayer(pat: &str, w: usize, h: usize) -> Normalized {
    mosaic_from_rgb(&scene(w, h), &Cfa::bayer(pat).unwrap())
}

fn all_finite(out: &Rgb32f) -> bool {
    out.data.iter().all(|p| p.iter().all(|v| v.is_finite()))
}

/// Every way a `Normalized` can disagree with itself, on every method: refused with the reason, and a 0 × 0 picture
/// from `demosaic_with`, never a panic, a partial picture or a read past the data.
#[test]
fn inconsistent_normalized_is_refused_not_trusted() {
    let rggb = || Cfa::bayer("RGGB").unwrap();
    let ok = |cpp: usize, w: usize, h: usize, cfa: Option<Cfa>| Normalized { width: w, height: h, cpp, data: vec![0.5; w * h * cpp], cfa };
    let cases: Vec<(&str, Normalized, DemosaicError)> = {
        let count = |w, h, cpp, got| DemosaicError::SampleCount { width: w, height: h, cpp, got };
        let mut short = ok(1, 8, 6, Some(rggb()));
        short.data.pop();
        let mut long = ok(1, 8, 6, Some(rggb()));
        long.data.push(0.5);
        let mut short3 = ok(3, 4, 4, None);
        short3.data.truncate(3 * 16 - 1);
        let mut long2 = ok(2, 4, 4, None);
        long2.data.extend([0.1, 0.2]);
        let mut zero_w_data = ok(1, 0, 6, Some(rggb()));
        zero_w_data.data.push(0.5);
        let huge = |w, h| Normalized { width: w, height: h, cpp: 1, data: vec![0.5; 16], cfa: Some(rggb()) };
        let bad_cfa = |width, height, pattern: Vec<u8>| Normalized { cfa: Some(Cfa { width, height, pattern }), ..ok(1, 8, 6, None) };
        let cfa_err = DemosaicError::BadCfa("valid pattern of red, green and blue sites");
        vec![
            ("one sample short", short, count(8, 6, 1, 47)),
            ("one sample long", long, count(8, 6, 1, 49)),
            ("cpp 3 short of a pixel", short3, count(4, 4, 3, 47)),
            ("cpp 2 with a stray pair", long2, count(4, 4, 2, 34)),
            ("a zero side with data", zero_w_data, count(0, 6, 1, 1)),
            ("width × height overflows", huge(usize::MAX, 2), count(usize::MAX, 2, 1, 16)),
            ("width × height fits, × cpp does not", Normalized { cpp: 4, ..huge(usize::MAX / 2, 1) }, count(usize::MAX / 2, 1, 4, 16)),
            ("width squared overflows", huge(1 << 33, 1 << 33), count(1 << 33, 1 << 33, 1, 16)),
            ("cpp 0", Normalized { cpp: 0, ..ok(1, 4, 4, None) }, DemosaicError::NoSamples),
            ("a 0 × 0 pattern", bad_cfa(0, 0, vec![]), cfa_err.clone()),
            ("a pattern one entry short", bad_cfa(2, 2, vec![0, 1, 1]), cfa_err.clone()),
            ("a pattern one entry long", bad_cfa(2, 2, vec![0, 1, 1, 2, 0]), cfa_err.clone()),
            ("a zero-width pattern with entries", bad_cfa(0, 2, vec![0, 1]), cfa_err.clone()),
            ("a pattern wider than 16", bad_cfa(17, 1, vec![1; 17]), cfa_err.clone()),
            ("a fourth colour", bad_cfa(2, 2, vec![0, 1, 1, 3]), cfa_err),
        ]
    };
    for (what, n, why) in cases {
        for m in METHODS {
            assert_eq!(try_demosaic_with(&n, m, Options::default()), Err(why.clone()), "{what} {m:?}");
            let out = demosaic_with(&n, m, Options::default());
            assert_eq!((out.width, out.height, out.data.len()), (0, 0, 0), "{what} {m:?}");
            assert_eq!(demosaic(&n, m).data.len(), 0, "{what} {m:?}");
        }
    }
    // consistent ones are not refused: an empty picture of the size it names, the odd sample counts per pixel, and a
    // pattern that is wrong only when nobody reads it (three samples a pixel are demosaiced already)
    for m in METHODS {
        for (w, h) in [(0usize, 5usize), (5, 0), (0, 0), (0, usize::MAX)] {
            let n = Normalized { width: w, height: h, cpp: 1, data: vec![], cfa: Some(rggb()) };
            let out = try_demosaic_with(&n, m, Options::default()).unwrap();
            assert_eq!((out.width, out.height, out.data.len()), (w, h, 0), "{w}×{h} {m:?}");
        }
        let two = Normalized { data: vec![0.1, 0.2, 0.3, 0.4], ..ok(2, 2, 1, None) };
        assert_eq!(demosaic(&two, m).data, vec![[0.1, 0.2, 0.2], [0.3, 0.4, 0.4]], "{m:?}");
        let four = Normalized { data: (0..8).map(|i| i as f32).collect(), ..ok(4, 2, 1, None) };
        assert_eq!(demosaic(&four, m).data, vec![[0.0, 1.0, 2.0], [4.0, 5.0, 6.0]], "{m:?}");
        let three = Normalized { cfa: Some(Cfa { width: 0, height: 0, pattern: vec![] }), ..ok(3, 3, 2, None) };
        assert_eq!(demosaic(&three, m).data.len(), 6, "{m:?}");
    }
}

/// The contract of the module docs: samples that are not finite (a damaged float raw), and huge ones, give finite
/// pixels, never a panic; and only the pixels around a bad sample change.
#[test]
fn bad_samples_give_finite_pixels_and_only_change_their_surroundings() {
    // a reach far past what any method reads around a pixel (AHD 6, RCD 4, Detail about 6)
    const REACH: usize = 12;
    let (w, h) = (150usize, 40usize);
    // scattered sites, away from each other, on every phase of the pattern and one past the AHD tile edge (128)
    let sites = [(20usize, 10usize), (21, 30), (60, 20), (128, 12), (127, 33), (140, 5)];
    for pat in PATTERNS {
        let clean = bayer(pat, w, h);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, -1e30, -0.5] {
            let mut n = clean.clone();
            for &(x, y) in &sites {
                n.data[y * w + x] = bad;
            }
            for m in METHODS {
                let want = demosaic(&clean, m);
                let out = demosaic(&n, m);
                assert!(all_finite(&out), "{pat} {m:?} with {bad}");
                assert_eq!((out.width, out.height), (w, h));
                let mut far = 0;
                for y in 0..h {
                    for x in 0..w {
                        if sites.iter().any(|&(sx, sy)| sx.abs_diff(x) < REACH && sy.abs_diff(y) < REACH) {
                            continue;
                        }
                        far += 1;
                        let (a, b) = (out.get(x, y), want.get(x, y));
                        assert!(
                            a.iter().zip(&b).all(|(p, q)| p.to_bits() == q.to_bits()),
                            "{pat} {m:?} with {bad}: ({x}, {y}) is {a:?}, not the clean {b:?}"
                        );
                    }
                }
                assert!(far > w * h / 4, "{far} of {} pixels compared", w * h);
            }
        }
    }
    // a mosaic of nothing but bad samples, and sizes below the 4 × 4 the Bayer methods need
    for (w, h) in [(9usize, 7usize), (3, 3), (1, 1), (2, 5)] {
        let n = Normalized { width: w, height: h, cpp: 1, data: vec![f32::NAN; w * h], cfa: Cfa::bayer("GBRG") };
        for m in METHODS {
            let out = demosaic(&n, m);
            assert!(all_finite(&out) && out.data.len() == w * h, "{w}×{h} {m:?}");
        }
    }
}

/// A 2 × 2 cell with its greens in a column or a row is not Bayer (a checkerboard of greens is what every Bayer demosaic
/// reads): it is dispatched like any other non-Bayer pattern, to code that reads the colour of each site, and the
/// picture has no maze. Read as Bayer, the same mosaic loses about 9 dB (PPG, the one that shows it plainly).
#[test]
fn stripe_patterns_take_the_non_bayer_path_and_show_no_maze() {
    let stripes = [[0u8, 1, 2, 1], [2, 1, 0, 1], [0, 2, 1, 1], [1, 1, 2, 0]];
    let (w, h) = (48usize, 40usize);
    let smooth = Rgb32f::from_fn(w, h, |x, y| {
        let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
        [0.2 + 0.6 * fx * fy, 0.3 + 0.4 * fx + 0.2 * fy, 0.1 + 0.5 * (1.0 - fx) * (0.5 + 0.5 * fy)]
    });
    for p in stripes {
        let cfa = Cfa { width: 2, height: 2, pattern: p.to_vec() };
        assert!(!cfa.is_bayer());
        let n = mosaic_from_rgb(&smooth, &cfa);
        for m in METHODS {
            let out = demosaic(&n, m);
            assert_eq!((out.width, out.height), (w, h), "{p:?} {m:?}");
            assert!(all_finite(&out));
            // the sample a site carries is kept, and a smooth picture comes back as one
            for y in 0..h {
                for x in 0..w {
                    let c = cfa.color_at(x, y) as usize;
                    assert!((out.get(x, y)[c] - smooth.get(x, y)[c]).abs() < 1e-5, "{p:?} {m:?} ({x}, {y})");
                }
            }
            let db = psnr(&out, &smooth, 3);
            assert!(db > 40.0, "{p:?} {m:?}: {db:.1} dB");
        }
        // a constant colour is reproduced
        let flat = demosaic(&mosaic_from_rgb(&Rgb32f::filled(w, h, [0.3, 0.55, 0.8]), &cfa), Method::Ahd);
        assert!(flat.data.iter().all(|q| (q[0] - 0.3).abs() < 1e-5 && (q[1] - 0.55).abs() < 1e-5 && (q[2] - 0.8).abs() < 1e-5), "{p:?}");
        // the Bayer kernels on that pattern are what the dispatch spares: a maze (greens read as a checkerboard)
        let m = Mosaic { w, h, data: &n.data, cfa: &cfa };
        let maze = psnr(&ppg::ppg(&m), &smooth, 3);
        assert!(maze < psnr(&demosaic(&n, Method::Ppg), &smooth, 3) - 8.0, "{p:?}: PPG read as Bayer {maze:.1} dB");
    }
}

/// Near-black noise: the black subtraction leaves samples of both signs. The low-pass of one red or blue site can
/// then nearly cancel that of its neighbour, and the ratio between them, unbounded, scales a green by millions: a bright
/// speckle. RCD reads negative samples as 0 (RawTherapee's `LIM01`), so the output stays within a few times the
/// noise.
#[test]
fn rcd_on_near_black_noise_has_no_speckle() {
    let (w, h) = (96usize, 80usize);
    let mut worst = 0.0f32;
    for pat in PATTERNS {
        for (amp, bias) in [(0.01f32, 0.5f32), (0.004, 0.5), (0.01, 0.35), (0.002, 0.2)] {
            let mut seed = 77;
            let data: Vec<f32> = (0..w * h).map(|_| (lcg(&mut seed) - bias) * amp).collect();
            let top = data.iter().fold(0.0f32, |a, v| a.max(v.abs()));
            let n = Normalized { width: w, height: h, cpp: 1, data, cfa: Cfa::bayer(pat) };
            let out = demosaic(&n, Method::Rcd);
            let peak = out.data.iter().flatten().fold(0.0f32, |a, v| a.max(v.abs()));
            assert!(all_finite(&out) && peak <= 4.0 * top, "{pat} amp {amp} bias {bias}: output peak {peak}, noise peak {top}");
            worst = worst.max(peak / top);
        }
    }
    assert!(worst > 0.5, "the noise gave an output of {worst} of its peak: the test has no power");
}

/// Gradients past about 1e19 square beyond the float range: both direction weights of the green blend vanish and
/// the 0 / 0 used to write a green of 0 under the neighbours' 1e20. The two estimates are averaged then.
#[test]
fn detail_green_survives_gradients_past_the_float_range() {
    let (w, h) = (40usize, 32usize);
    for pat in PATTERNS {
        let mut seed = 5;
        let data: Vec<f32> = (0..w * h).map(|_| 1e19 + lcg(&mut seed) * 9e19).collect();
        let cfa = Cfa::bayer(pat).unwrap();
        let n = Normalized { width: w, height: h, cpp: 1, data, cfa: Some(cfa.clone()) };
        let out = demosaic(&n, Method::Detail);
        let (mut sites, mut zero) = (0, 0);
        for y in 4..h - 4 {
            for x in 4..w - 4 {
                let g = out.get(x, y)[1];
                assert!(g.is_finite() && g.abs() < 3e20, "{pat} ({x}, {y}): green {g}");
                sites += usize::from(cfa.color_at(x, y) != 1);
                zero += usize::from(g == 0.0);
            }
        }
        assert!(sites > 100 && zero == 0, "{pat}: {zero} zero greens at {sites} sites");
        assert!(all_finite(&out));
    }
}

/// The mosaic `side` × `side` of a flat 0.5 with `spots` samples of `v` (a 3 × 3 cluster of them from the centre, row by row).
fn with_spots(pat: Option<Cfa>, side: usize, v: f32, spots: usize) -> Normalized {
    let mut data = vec![0.5f32; side * side];
    let c = side / 2;
    for k in 0..spots {
        data[(c + k % 3) * side + c + k / 3] = v;
    }
    Normalized { width: side, height: side, cpp: 1, data, cfa: pat }
}

/// F21: a finite sample of any size gives a finite picture, from every method on a Bayer and on an X-Trans mosaic (the
/// interpolation overflows on huge samples, and a pixel that overflowed reads 0), and the damage stays near the sample.
#[test]
fn a_finite_sample_of_any_size_gives_a_finite_picture_in_every_method() {
    let layouts = [
        ("RGGB", Cfa::bayer("RGGB"), 24usize),
        ("GRBG", Cfa::bayer("GRBG"), 24),
        ("X-Trans", Some(Cfa::xtrans()), 36),
        ("small X-Trans", Some(Cfa::xtrans()), 12),
    ];
    for (name, cfa, side) in layouts {
        for m in METHODS {
            for v in [1e30f32, 1e36, 1e37, 5e37, 1e38, 2e38, 3e38, 3.3e38, f32::MAX] {
                for sign in [1.0f32, -1.0] {
                    for spots in [1usize, 2, 9] {
                        let out = demosaic(&with_spots(cfa.clone(), side, sign * v, spots), m);
                        assert_eq!((out.width, out.height), (side, side), "{name} {m:?}");
                        assert!(all_finite(&out), "{name} {m:?} {} spots of {}", spots, sign * v);
                    }
                }
            }
            // the whole picture at the largest finite value
            let full = Normalized { width: side, height: side, cpp: 1, data: vec![f32::MAX; side * side], cfa: cfa.clone() };
            assert!(all_finite(&demosaic(&full, m)), "{name} {m:?} all at f32::MAX");
            let full = Normalized { data: vec![f32::MIN; side * side], ..full };
            assert!(all_finite(&demosaic(&full, m)), "{name} {m:?} all at f32::MIN");
        }
    }
    // (the same for the RGGB rebuild of a mosaic that is not Bayer)
    for v in [3e38f32, f32::MAX, -f32::MAX] {
        let re = remosaic_rggb(&with_spots(Some(Cfa::xtrans()), 36, v, 9)).expect("an X-Trans mosaic");
        assert!(re.data.iter().all(|x| x.is_finite()), "{v}");
        // (a sample that is not a number is a 0: the same rebuild as with the zero written in)
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let nan = remosaic_rggb(&with_spots(Some(Cfa::xtrans()), 36, bad, 9)).expect("an X-Trans mosaic");
            let zero = remosaic_rggb(&with_spots(Some(Cfa::xtrans()), 36, 0.0, 9)).expect("an X-Trans mosaic");
            assert!(nan.data.iter().all(|x| x.is_finite()));
            assert_eq!(nan.data.iter().map(|x| x.to_bits()).collect::<Vec<_>>(), zero.data.iter().map(|x| x.to_bits()).collect::<Vec<_>>(), "{bad}");
        }
    }
    // locality on a Bayer mosaic: a pixel 16 or more away from a huge sample is what it is without it
    let (side, c) = (48usize, 24usize);
    for m in METHODS {
        let clean = demosaic(&with_spots(Cfa::bayer("RGGB"), side, 0.5, 1), m);
        for v in [1e30f32, 3e38, f32::MAX] {
            let out = demosaic(&with_spots(Cfa::bayer("RGGB"), side, v, 1), m);
            let far = (0..side).flat_map(|y| (0..side).map(move |x| (x, y))).filter(|&(x, y)| x.abs_diff(c) >= 16 || y.abs_diff(c) >= 16);
            for (x, y) in far {
                assert_eq!(out.get(x, y).map(f32::to_bits), clean.get(x, y).map(f32::to_bits), "{m:?} {v}: ({x}, {y})");
            }
        }
    }
}

/// F21: the limits the module docs state. Without the final scan the interpolation does overflow: Detail from about 1e36 (it is
/// finite at 1e34), the other Bayer methods from about 2e38 (finite at 1e38, a sample being doubled by the Hamilton–Adams
/// estimate), and that is what the scan repairs (`demosaic` itself is finite on both sides).
#[test]
fn the_stated_overflow_limits_are_where_the_interpolation_gives_out() {
    let cfa = Cfa::bayer("RGGB").unwrap();
    for (m, below, above) in [(Method::Detail, 1e34f32, 1e37f32), (Method::Ahd, 1e38, 3e38), (Method::Rcd, 1e38, 3e38)] {
        for (v, overflows) in [(below, false), (above, true)] {
            let n = with_spots(Some(cfa.clone()), 24, v, 9);
            let raw = dispatch(&Mosaic { w: 24, h: 24, data: &n.data, cfa: &cfa }, m, Options::default());
            assert_eq!(!all_finite(&raw), overflows, "{m:?} at {v}");
            assert!(all_finite(&demosaic(&n, m)), "{m:?} at {v}");
        }
    }
}
