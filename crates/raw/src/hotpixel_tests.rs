//! Boundary, guard and hostile-input tests of the hot-pixel pass (the review's surviving mutants and coverage gaps),
//! next to the pass's own `tests` module. A child module of `hotpixel`, so it reads the pass's private items.
//!
//! Most fixtures are NOISE-FREE: every photosite of a colour has exactly the same value, so the noise model measures no
//! deviation at all and σ is [`Noise::SIGMA_FLOOR`] (1 count) everywhere. The thresholds are then plain counts
//! (`K_HOT` σ = 5 counts above the brightest neighbour, `K_SPOT` σ = 4 counts for a lit neighbour) and a boundary can be
//! hit exactly, without depending on a random draw.

use super::*;
use crate::{BlackLevel, ColorData, Metadata, OpcodeLists, Orientation, RawFormat, Rect};

const BLACK: u16 = 512;
/// The flat level (above black) of the single-level fixtures.
const LEVEL: u16 = 2000;
/// A neighbour this many counts above its surroundings is lit when σ is the floor of 1: just above `K_SPOT` σ ...
const LIT: u16 = 5;
/// ... and this many is exactly at `K_SPOT` σ, which is NOT lit (the comparison is strict).
const NOT_LIT: u16 = 4;
/// A hot photosite: far above its neighbours.
const HOT: u16 = 7000;
/// The 8 direct neighbours of a photosite.
const RING: [(isize, isize); 8] = [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)];

fn image(w: usize, h: usize, cfa: Cfa, level_of: impl Fn(u8) -> u16) -> RawImage {
    let data = (0..w * h).map(|i| BLACK + level_of(cfa.color_at(i % w, i / w))).collect();
    RawImage {
        format: RawFormat::Arw,
        width: w,
        height: h,
        cpp: 1,
        data: RawData::U16(data),
        cfa: Some(cfa),
        bits: 14,
        black: BlackLevel::uniform(f32::from(BLACK)),
        white: vec![16383.0],
        active_area: Rect::new(0, 0, w, h),
        crop: Rect::new(0, 0, w, h),
        orientation: Orientation::Normal,
        color: ColorData::default(),
        wb_multipliers: None,
        linearized: false,
        opcodes: OpcodeLists::default(),
        metadata: Metadata::default(),
        pixel_aspect: 1.0,
        lens_metadata: Default::default(),
    }
}

/// A noise-free RGGB mosaic, one level for every colour.
fn flat(w: usize, h: usize) -> RawImage {
    image(w, h, Cfa::bayer("RGGB").expect("RGGB"), |_| LEVEL)
}

fn samples(r: &RawImage) -> &[u16] {
    match &r.data {
        RawData::U16(d) => d,
        RawData::F32(_) => &[],
    }
}

fn px(r: &RawImage, x: usize, y: usize) -> u16 {
    samples(r)[y * r.width + x]
}

fn bump(r: &mut RawImage, x: usize, y: usize, by: u16) {
    let w = r.width;
    if let RawData::U16(d) = &mut r.data {
        d[y * w + x] += by;
    }
}

fn bump_at(r: &mut RawImage, x: usize, y: usize, (dx, dy): (isize, isize), by: u16) {
    bump(r, (x as isize + dx) as usize, (y as isize + dy) as usize, by);
}

/// The k-th of the isolated spots the grid fixtures use: 7 apart, from (8, 8), 14 to a row. A 3 × 3 star at one of them
/// touches no other, and no spot is in the window of another.
fn spot(k: usize) -> (usize, usize) {
    (8 + 7 * (k % 14), 8 + 7 * (k / 14))
}

fn star(r: &mut RawImage, (x, y): (usize, usize)) {
    bump(r, x, y, HOT);
    for d in RING {
        bump_at(r, x, y, d, LIT);
    }
}

// ---------------------------------------------------------------------------------------------------------------
// F06: MIN_LIT and K_SPOT

/// A hot pair has one lit neighbour and is repaired; a star has two or more and is kept. Every one of the 256 subsets of
/// the 8 direct neighbours is lit in turn. The numbers are literal on purpose (a test that derived them from `MIN_LIT`
/// would follow a changed constant): one lit neighbour is repaired, two are kept.
#[test]
fn a_candidate_with_two_lit_neighbours_is_kept_and_with_one_is_replaced() {
    // (the lit neighbours must not be candidates themselves: that needs K_SPOT < K_HOT and the counts to sit between)
    assert!(f32::from(LIT) <= K_HOT * Noise::SIGMA_FLOOR && f32::from(LIT) > K_SPOT * Noise::SIGMA_FLOOR);
    for mask in 0u32..256 {
        let mut r = flat(64, 64);
        bump(&mut r, 32, 32, HOT);
        for (k, &d) in RING.iter().enumerate() {
            if (mask >> k) & 1 == 1 {
                bump_at(&mut r, 32, 32, d, LIT);
            }
        }
        let lit = mask.count_ones();
        let n = r.suppress_hot_pixels();
        let (want_n, want_centre) = if lit <= 1 { (1, BLACK + LEVEL) } else { (0, BLACK + LEVEL + HOT) };
        assert_eq!((n, px(&r, 32, 32)), (want_n, want_centre), "mask {mask:08b} ({lit} lit)");
        // the lit neighbours themselves (not candidates) are never touched
        for (k, &(dx, dy)) in RING.iter().enumerate() {
            let want = BLACK + LEVEL + if (mask >> k) & 1 == 1 { LIT } else { 0 };
            assert_eq!(px(&r, (32 + dx) as usize, (32 + dy) as usize), want, "mask {mask:08b}, neighbour {k}");
        }
    }
}

/// A neighbour exactly `K_SPOT` σ above its surroundings is not lit (strict), one count more is.
#[test]
fn a_neighbour_exactly_k_spot_sigma_up_is_not_lit_and_one_count_more_is() {
    for a in 0..8 {
        for b in 0..8 {
            if a == b {
                continue;
            }
            // one lit, one at the threshold: one lit neighbour, repaired
            let mut r = flat(64, 64);
            bump(&mut r, 32, 32, HOT);
            bump_at(&mut r, 32, 32, RING[a], LIT);
            bump_at(&mut r, 32, 32, RING[b], NOT_LIT);
            assert_eq!(r.suppress_hot_pixels(), 1, "lit {a}, at the threshold {b}");
            assert_eq!(px(&r, 32, 32), BLACK + LEVEL);
            // two lit: kept (a < b: each unordered pair once)
            if a < b {
                let mut r = flat(64, 64);
                bump(&mut r, 32, 32, HOT);
                bump_at(&mut r, 32, 32, RING[a], LIT);
                bump_at(&mut r, 32, 32, RING[b], LIT);
                assert_eq!(r.suppress_hot_pixels(), 0, "lit {a} and {b}");
            }
        }
    }
    // all 8 at the threshold: none is lit
    let mut r = flat(64, 64);
    bump(&mut r, 32, 32, HOT);
    for d in RING {
        bump_at(&mut r, 32, 32, d, NOT_LIT);
    }
    assert_eq!(r.suppress_hot_pixels(), 1);
}

/// The same boundary on `lit_around` itself, at a σ that is not the floor: `K_SPOT` σ is a real number of counts
/// (40 at σ = 10, about 126.5 at σ² = 0.5 · 2000), and the neighbour must be strictly above it.
#[test]
fn lit_around_compares_with_k_spot_sigma_strictly_at_a_real_sigma() {
    let cfa = Cfa::bayer("RGGB").expect("RGGB");
    let ph = phases(&cfa);
    // (noise model, black, level of the flat field in counts, the most counts that is NOT lit)
    for (noise, black, level, not_lit) in [(Noise { a: 0.0, b: 100.0 }, 0.0f32, 1000u16, 40u16), (Noise { a: 0.5, b: 0.0 }, 512.0, 2512, 126)] {
        let sigma = noise.sigma(f32::from(level) - black);
        assert!(f32::from(not_lit) <= K_SPOT * sigma && K_SPOT * sigma < f32::from(not_lit + 1), "{noise:?}: K_SPOT σ = {}", K_SPOT * sigma);
        let lit_pair = |first: u16, second: u16| {
            let mut d = vec![level; 40 * 40];
            // (19, 20) and (21, 20) are the green photosites left and right of the red one at (20, 20)
            d[20 * 40 + 19] += first;
            d[20 * 40 + 21] += second;
            let v = View { d: &d, w: 40, pw: cfa.width, ph: cfa.height, phases: &ph };
            lit_around(&v, 20, 20, black, noise, &mut Vec::new())
        };
        assert!(lit_pair(not_lit + 1, not_lit + 1), "{noise:?}: two just above");
        assert!(!lit_pair(not_lit + 1, not_lit), "{noise:?}: one at the threshold, one above");
        assert!(!lit_pair(not_lit, not_lit), "{noise:?}: two at the threshold");
        assert!(!lit_pair(not_lit - 1, not_lit + 1), "{noise:?}: one below, one above");
        assert!(!lit_pair(0, not_lit + 1), "{noise:?}: one above");
        assert!(!lit_pair(0, 0), "{noise:?}: none");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// F06/F38: MAX_SHARE

/// `n` isolated hot photosites on the grid.
fn with_hot_grid(mut r: RawImage, n: usize) -> RawImage {
    for k in 0..n {
        let (x, y) = spot(k);
        bump(&mut r, x, y, HOT);
    }
    r
}

/// 0.2 % of the photosites: at 100 × 100 examined sites exactly 20 candidates are still repaired and 21 discard the lot.
/// (`2e-3 * 10000.0` is exactly 20.0, so this pins `>` against `>=` as well as the constant.) The share, not the count:
/// the same 21 on a 200 × 200 window are repaired.
#[test]
fn the_discard_share_is_two_in_a_thousand_of_the_examined_photosites() {
    // 108 × 108 with the 4-photosite margin leaves 100 × 100 examined
    for (n, want) in [(1, 1), (19, 19), (20, 20), (21, 0), (22, 0), (100, 0)] {
        let mut r = with_hot_grid(flat(108, 108), n);
        let before = r.data.clone();
        assert_eq!(r.suppress_hot_pixels(), want, "{n} candidates in 100 × 100 sites");
        if want == 0 {
            assert_eq!(r.data, before, "{n} candidates: nothing changes");
        }
    }
    // 208 × 208: 200 × 200 = 40000 sites, a limit of 80
    for (n, want) in [(21, 21), (80, 80), (81, 0)] {
        let mut r = with_hot_grid(flat(208, 208), n);
        assert_eq!(r.suppress_hot_pixels(), want, "{n} candidates in 200 × 200 sites");
    }
}

/// F38: the share is of CANDIDATES, counted before the real-light filter. Stars are candidates until `lit_around`
/// clears them, so a star-rich frame is discarded whole, genuine hot pixel included (the conservative reading; the docs say so).
#[test]
fn a_star_field_whose_candidates_are_all_real_light_still_changes_nothing() {
    // 108 × 108: a limit of 20 candidates. The hot photosite is the last spot.
    let build = |stars: usize| {
        let mut r = flat(108, 108);
        for k in 0..stars {
            star(&mut r, spot(k));
        }
        bump(&mut r, spot(stars).0, spot(stars).1, HOT);
        r
    };
    // 19 stars and the hot photosite: 20 candidates, within the share: the hot one is repaired, every star kept
    let mut r = build(19);
    assert_eq!(r.suppress_hot_pixels(), 1);
    let (hx, hy) = spot(19);
    assert_eq!(px(&r, hx, hy), BLACK + LEVEL);
    for k in 0..19 {
        let (x, y) = spot(k);
        assert_eq!(px(&r, x, y), BLACK + LEVEL + HOT, "star {k}");
    }
    // 20 stars and the hot photosite: 21 candidates. Only ONE would be replaced, but the frame is discarded
    let mut r = build(20);
    let before = r.data.clone();
    assert_eq!(r.suppress_hot_pixels(), 0);
    assert_eq!(r.data, before);
    // a field of nothing but stars changes nothing either way
    let mut r = flat(108, 108);
    for k in 0..40 {
        star(&mut r, spot(k));
    }
    let before = r.data.clone();
    assert_eq!(r.suppress_hot_pixels(), 0);
    assert_eq!(r.data, before);
}

// ---------------------------------------------------------------------------------------------------------------
// F06/F26: the size guards of suppress_hot_pixels

/// A `w × h` image (a buffer of its own) whose active area is `area`, with one hot photosite at `hot`.
fn with_area(w: usize, h: usize, area: Rect, hot: (usize, usize)) -> RawImage {
    let mut r = flat(w, h);
    r.active_area = area;
    bump(&mut r, hot.0, hot.1, HOT);
    r
}

/// An active area of `4 * MARGIN - 1`, `4 * MARGIN` and `4 * MARGIN + 1` photosites each way: 15 is refused, 16 and 17
/// work. (A narrow strip needs enough rows for the noise model's 64 samples, hence the other side of 200.)
#[test]
fn the_smallest_active_area_is_four_margins_each_way() {
    let wide = 4 * MARGIN;
    for len in [wide - 1, wide, wide + 1] {
        let want = usize::from(len >= wide);
        // the whole buffer is the active area
        let mut r = with_area(len, 200, Rect::new(0, 0, len, 200), (len / 2, 100));
        assert_eq!(r.suppress_hot_pixels(), want, "{len} wide");
        let mut r = with_area(200, len, Rect::new(0, 0, 200, len), (100, len / 2));
        assert_eq!(r.suppress_hot_pixels(), want, "{len} high");
        // a strip inside a larger buffer, at an odd origin
        let mut r = with_area(len + 25, 230, Rect::new(11, 7, len, 200), (11 + len / 2, 107));
        assert_eq!(r.suppress_hot_pixels(), want, "{len} wide strip");
        let mut r = with_area(230, len + 25, Rect::new(7, 11, 200, len), (107, 11 + len / 2));
        assert_eq!(r.suppress_hot_pixels(), want, "{len} high strip");
        if want == 1 {
            assert_eq!(px(&r, 107, 11 + len / 2), BLACK + LEVEL);
        }
    }
}

/// Outside the active area and inside its `MARGIN` is left alone, however hot; inside, repaired.
#[test]
fn photosites_outside_the_active_area_and_in_its_margin_are_left_alone() {
    let area = Rect::new(11, 9, 150, 150);
    let mut r = flat(190, 190);
    r.active_area = area;
    // in: well inside. out: left of the area, right of it, above it; margin: 2 and MARGIN - 1 inside each edge, then MARGIN
    let inside = (80, 80);
    let cases = [
        ("left, outside", (5, 80), false),
        ("right, outside", (11 + 150 + 5, 120), false),
        ("above, outside", (60, 3), false),
        ("below, outside", (60, 9 + 150 + 6), false),
        ("left margin", (11 + 2, 40), false),
        ("left, last of the margin", (11 + MARGIN - 1, 100), false),
        ("left, first examined", (11 + MARGIN, 130), true),
        ("right, last examined", (11 + 150 - MARGIN - 1, 20), true),
        ("right, first of the margin", (11 + 150 - MARGIN, 30), false),
        ("top, first examined", (50, 9 + MARGIN), true),
        ("top, last of the margin", (60, 9 + MARGIN - 1), false),
        ("bottom, last examined", (100, 9 + 150 - MARGIN - 1), true),
        ("bottom, first of the margin", (120, 9 + 150 - MARGIN), false),
    ];
    bump(&mut r, inside.0, inside.1, HOT);
    for &(_, (x, y), _) in &cases {
        bump(&mut r, x, y, HOT);
    }
    let want = 1 + cases.iter().filter(|c| c.2).count();
    assert_eq!(r.suppress_hot_pixels(), want);
    assert_eq!(px(&r, inside.0, inside.1), BLACK + LEVEL);
    for (name, (x, y), replaced) in cases {
        assert_eq!(px(&r, x, y) == BLACK + LEVEL, replaced, "{name} ({x}, {y})");
    }
}

/// Origins of the active area other than (0, 0), odd ones included: the CFA is anchored at the buffer's (0, 0), not at
/// the area's corner, so a repaired photosite takes the value of its own colour wherever the area starts. Each colour has
/// its own level here, so a replacement drawn from another colour would show. All four Bayer orders.
#[test]
fn the_cfa_phase_follows_the_buffer_not_the_active_areas_origin() {
    let level = |c: u8| [3000u16, 2000, 1000][usize::from(c)];
    for name in ["RGGB", "BGGR", "GRBG", "GBRG"] {
        let cfa = Cfa::bayer(name).expect("Bayer");
        for (ox, oy) in [(0usize, 0usize), (1, 0), (0, 1), (1, 1), (3, 5), (6, 2)] {
            let mut r = image(170, 170, cfa.clone(), level);
            r.active_area = Rect::new(ox, oy, 140, 140);
            // four hot photosites 13 apart: each phase of the 2 × 2 pattern once
            let spots: Vec<(usize, usize)> = (0..4).map(|k| (ox + 16 + 13 * (k % 2), oy + 16 + 13 * (k / 2))).collect();
            for &(x, y) in &spots {
                bump(&mut r, x, y, HOT);
            }
            assert_eq!(r.suppress_hot_pixels(), 4, "{name} at ({ox}, {oy})");
            for (x, y) in spots {
                assert_eq!(px(&r, x, y), BLACK + level(cfa.color_at(x, y)), "{name} at ({ox}, {oy}), ({x}, {y})");
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// F26/F32: hostile input

/// A valid 7 × 7 pattern of seven colours in which a photosite has only 2 same-colour neighbours within 2 photosites
/// (colour `(x + 3 y) mod 7`: the others of its colour are 7 along a row, or (1, 2) and (-1, -2) away).
fn sparse_layout() -> Cfa {
    Cfa { width: 7, height: 7, pattern: (0..49).map(|i| ((i % 7 + 3 * (i / 7)) % 7) as u8).collect() }
}

fn base_with_hot() -> RawImage {
    let mut r = flat(64, 64);
    bump(&mut r, 32, 32, HOT);
    r
}

/// Every input the pass must refuse (or can't use) returns 0, leaves the data as it was, and doesn't panic in a build
/// with overflow checks (the tests') or without (release: the same checked arithmetic).
#[test]
fn hostile_and_degenerate_inputs_return_zero_and_change_nothing() {
    let max = usize::MAX;
    let mut cases: Vec<(String, RawImage)> = Vec::new();
    let mut add = |name: &str, edit: &dyn Fn(&mut RawImage)| {
        let mut r = base_with_hot();
        edit(&mut r);
        cases.push((name.to_string(), r));
    };
    // size and buffer
    add("zero size", &|r| {
        (r.width, r.height, r.data, r.active_area) = (0, 0, RawData::U16(Vec::new()), Rect::new(0, 0, 0, 0));
    });
    add("zero width, an area that doesn't fit", &|r| {
        (r.width, r.data) = (0, RawData::U16(Vec::new()));
    });
    add("zero height", &|r| {
        (r.height, r.data, r.active_area) = (0, RawData::U16(Vec::new()), Rect::new(0, 0, 64, 0));
    });
    add("1 x 1", &|r| {
        (r.width, r.height, r.data, r.active_area) = (1, 1, RawData::U16(vec![9]), Rect::new(0, 0, 1, 1));
    });
    add("1 x 4096", &|r| {
        (r.width, r.height, r.data, r.active_area) = (1, 4096, RawData::U16(vec![900; 4096]), Rect::new(0, 0, 1, 4096));
    });
    add("4096 x 1", &|r| {
        (r.width, r.height, r.data, r.active_area) = (4096, 1, RawData::U16(vec![900; 4096]), Rect::new(0, 0, 4096, 1));
    });
    add("17 x 65, too few samples for the model", &|r| {
        let mut f = flat(17, 65);
        bump(&mut f, 8, 32, HOT);
        (r.width, r.height, r.data, r.active_area) = (17, 65, f.data, Rect::new(0, 0, 17, 65));
    });
    add("short buffer", &|r| {
        if let RawData::U16(d) = &mut r.data {
            d.pop();
        }
    });
    add("long buffer", &|r| {
        if let RawData::U16(d) = &mut r.data {
            d.push(0);
        }
    });
    add("empty buffer", &|r| r.data = RawData::U16(Vec::new()));
    add("width that doesn't match the buffer", &|r| r.width = 65);
    add("dimensions whose product overflows", &|r| {
        (r.width, r.height, r.active_area) = (max, 2, Rect::new(0, 0, max, 2));
    });
    add("both dimensions huge", &|r| {
        (r.width, r.height, r.active_area) = (1 << 40, 1 << 40, Rect::new(0, 0, 1 << 40, 1 << 40));
    });
    // samples per photosite and sample type
    for cpp in [0usize, 2, 3, 4] {
        add(&format!("{cpp} samples a photosite"), &|r| r.cpp = cpp);
    }
    add("float data", &|r| r.data = RawData::F32(vec![0.5; 64 * 64]));
    add("three-sample float data", &|r| {
        r.cpp = 3;
        r.data = RawData::F32(vec![0.5; 3 * 64 * 64]);
    });
    // CFA
    add("no CFA", &|r| r.cfa = None);
    add("empty CFA", &|r| r.cfa = Some(Cfa { width: 0, height: 0, pattern: Vec::new() }));
    add("CFA whose pattern has the wrong length", &|r| r.cfa = Some(Cfa { width: 2, height: 2, pattern: vec![0, 1, 1] }));
    add("CFA wider than 16", &|r| r.cfa = Some(Cfa { width: 17, height: 1, pattern: vec![1; 17] }));
    add("a layout with too few same-colour neighbours in reach", &|r| r.cfa = Some(sparse_layout()));
    // black level
    for (name, black) in [("NaN", f32::NAN), ("+inf", f32::INFINITY), ("-inf", f32::NEG_INFINITY)] {
        add(&format!("{name} black level"), &|r| r.black = BlackLevel::uniform(black));
    }
    add("black level of opposite infinities", &|r| {
        r.black = BlackLevel { values: vec![f32::INFINITY, f32::NEG_INFINITY], ..BlackLevel::default() };
    });
    // active area: the far edge wraps, or lies past the image
    let area = |x, y, width, height| Rect { x, y, width, height };
    for (name, a) in [
        ("x near the maximum", area(max - 3, 0, 64, 64)),
        ("x at the maximum, width at the maximum", area(max, 0, max, 64)),
        ("width near the maximum", area(5, 0, max - 3, 64)),
        ("two halves of the range that wrap to zero", area(max / 2 + 1, 0, max / 2 + 1, 64)),
        ("y near the maximum", area(0, max - 3, 64, 64)),
        ("height near the maximum", area(0, 5, 64, max - 3)),
        ("y and height that wrap to zero", area(0, max / 2 + 1, 64, max / 2 + 1)),
        ("one photosite too far right", area(1, 0, 64, 64)),
        ("one photosite too far down", area(0, 1, 64, 64)),
        ("one photosite too wide", area(0, 0, 65, 64)),
        ("one photosite too high", area(0, 0, 64, 65)),
        ("an empty area", area(0, 0, 0, 0)),
        ("an area 4 * MARGIN - 1 wide", area(10, 10, 4 * MARGIN - 1, 40)),
        ("an area 4 * MARGIN - 1 high", area(10, 10, 40, 4 * MARGIN - 1)),
    ] {
        add(name, &|r| r.active_area = a);
    }
    // content: nothing to repair, whatever the size
    add("all clipped", &|r| {
        r.data = RawData::U16(vec![16383; 64 * 64]);
    });
    add("all below black", &|r| {
        r.data = RawData::U16(vec![0; 64 * 64]);
    });
    add("all zero with a zero black level", &|r| {
        r.data = RawData::U16(vec![0; 64 * 64]);
        r.black = BlackLevel::uniform(0.0);
    });
    add("all at the top of the range", &|r| {
        r.data = RawData::U16(vec![u16::MAX; 64 * 64]);
    });
    // (the control: the base image itself IS repaired, so every refusal above is the edit's doing)
    let mut control = base_with_hot();
    assert_eq!(control.suppress_hot_pixels(), 1, "control");
    assert_eq!(px(&control, 32, 32), BLACK + LEVEL);
    for (name, mut r) in cases {
        let before = r.data.clone();
        assert_eq!(r.suppress_hot_pixels(), 0, "{name}");
        assert_eq!(r.data, before, "{name}: the data changed");
    }
}

/// The white level only sizes the noise model's brightness bins: a missing, NaN, infinite or zero white level can't
/// panic or stop a flat field from being repaired.
#[test]
fn a_missing_or_odd_white_level_does_not_stop_the_repair() {
    for white in [vec![], vec![f32::NAN], vec![f32::INFINITY], vec![0.0], vec![-5.0], vec![16383.0, 100.0], vec![f32::NEG_INFINITY]] {
        let mut r = base_with_hot();
        r.white = white.clone();
        assert_eq!(r.suppress_hot_pixels(), 1, "white {white:?}");
        assert_eq!(px(&r, 32, 32), BLACK + LEVEL, "white {white:?}");
    }
}

/// A CFA that is valid but has positions with fewer than `MIN_NEIGHBOURS` same-colour photosites in reach makes the whole
/// photo unusable: the pass does nothing, and says so only through its return value.
#[test]
fn a_layout_the_window_cannot_serve_is_refused_not_misread() {
    let cfa = sparse_layout();
    assert!(!phases_usable(&phases(&cfa)));
    let mut r = image(64, 64, cfa, |_| LEVEL);
    bump(&mut r, 32, 32, HOT);
    let before = r.data.clone();
    assert_eq!(r.suppress_hot_pixels(), 0);
    assert_eq!(r.data, before);
}

// ---------------------------------------------------------------------------------------------------------------
// F26: every layout end to end

/// A planted hot photosite of every position of the pattern (every phase: 4 for Bayer, 36 for X-Trans) is replaced by
/// the median of its own colour's neighbours, and nothing else changes. Colours have levels of their own (3000, 2000
/// and 1000 above black), so a neighbour of another colour would show; X-Trans phases keep 5 to 8 neighbours.
#[test]
fn every_layout_repairs_a_hot_photosite_in_every_phase() {
    let level = |c: u8| [3000u16, 2000, 1000][usize::from(c)];
    let layouts: Vec<(&str, Cfa)> =
        ["RGGB", "BGGR", "GRBG", "GBRG"].into_iter().map(|n| (n, Cfa::bayer(n).expect("Bayer"))).chain([("X-Trans", Cfa::xtrans())]).collect();
    for (name, cfa) in layouts {
        assert!(phases_usable(&phases(&cfa)), "{name}");
        let clean = image(160, 160, cfa.clone(), level);
        let mut r = clean.clone();
        // phase (px, py) at (24 + 13 px, 24 + 13 py): the same phase as (px, py) in the pattern (24 and 13 are 0 and 1 mod 2 and 6)
        let spots: Vec<(usize, usize)> = (0..cfa.height).flat_map(|py| (0..cfa.width).map(move |px| (24 + 13 * px, 24 + 13 * py))).collect();
        for &(x, y) in &spots {
            bump(&mut r, x, y, HOT);
        }
        assert_eq!(r.suppress_hot_pixels(), spots.len(), "{name}");
        assert_eq!(r.data, clean.data, "{name}: every hot photosite back at its colour's level, nothing else touched");
    }
}

/// A star (a hot centre with lit neighbours) is kept on every layout, and a hot photosite next to it is not
/// mistaken for light. X-Trans has adjacent photosites of one colour, so the lit ring there has same-colour neighbours
/// inside the star itself.
#[test]
fn every_layout_keeps_a_star_and_repairs_a_hot_photosite_beside_it() {
    let level = |c: u8| [3000u16, 2000, 1000][usize::from(c)];
    let layouts: Vec<(&str, Cfa)> =
        ["RGGB", "BGGR", "GRBG", "GBRG"].into_iter().map(|n| (n, Cfa::bayer(n).expect("Bayer"))).chain([("X-Trans", Cfa::xtrans())]).collect();
    for (name, cfa) in layouts {
        for (sx, sy) in [(78usize, 78usize), (79, 78), (78, 79), (79, 79), (80, 80), (81, 80), (84, 85)] {
            let clean = image(160, 160, cfa.clone(), level);
            let mut r = clean.clone();
            let mut with_star = clean.clone();
            star(&mut with_star, (sx, sy));
            r.data = with_star.data.clone();
            bump(&mut r, 30, 30, HOT);
            let n = r.suppress_hot_pixels();
            let mut want = with_star.data.clone();
            if let RawData::U16(d) = &mut want {
                d[30 * 160 + 30] = BLACK + level(cfa.color_at(30, 30));
            }
            assert_eq!(n, 1, "{name}, star at ({sx}, {sy})");
            assert_eq!(r.data, want, "{name}, star at ({sx}, {sy})");
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// F26: the noise model

/// A tiny deterministic generator: ~N(0, 1) (the sum of four uniforms), from a seed.
struct Draw(u64);

impl Draw {
    fn uniform(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f32 / (1u64 << 53) as f32 - 0.5
    }
    fn normal(&mut self) -> f32 {
        (0..4).map(|_| self.uniform()).sum::<f32>() * 3.0f32.sqrt()
    }
}

/// Horizontal bands of `rows` rows at a `level` with noise of variance `var`: `(rows, level, var)` each.
fn banded(w: usize, bands: &[(usize, f32, f32)], seed: u64) -> (Vec<u16>, usize) {
    let mut draw = Draw(seed);
    let mut d = Vec::new();
    for &(rows, level, var) in bands {
        for _ in 0..rows * w {
            d.push((level + var.sqrt() * draw.normal()).round().clamp(0.0, 65535.0) as u16);
        }
    }
    let h = d.len() / w;
    (d, h)
}

/// The model fitted to `d` (RGGB, `w` wide) over the whole image less the margin, at black `black`.
fn fit(d: &[u16], w: usize, black: f32, range: f32) -> Option<Noise> {
    let h = d.len() / w;
    fit_in(d, w, (MARGIN, w - MARGIN, MARGIN, h - MARGIN), black, range)
}

fn fit_in(d: &[u16], w: usize, bounds: (usize, usize, usize, usize), black: f32, range: f32) -> Option<Noise> {
    let cfa = Cfa::bayer("RGGB").expect("RGGB");
    let ph = phases(&cfa);
    let v = View { d, w, pw: cfa.width, ph: cfa.height, phases: &ph };
    noise_model(&v, bounds, black, range)
}

/// A known σ² = a · level + b over a range of brightness comes back, within what the estimator is: it measures the
/// photosite against the median of eight neighbours, whose own noise adds about a fifth to the variance (so
/// 1.0 to 1.45 times the truth, not exactly the truth).
#[test]
fn the_model_recovers_a_known_noise_law_within_the_estimators_bias() {
    let (a, b) = (0.5f32, 400.0f32);
    let levels = [300.0f32, 1000.0, 2500.0, 5000.0, 8000.0, 12000.0];
    let bands: Vec<(usize, f32, f32)> = levels.iter().map(|&l| (40, l, a * l + b)).collect();
    let (d, _) = banded(250, &bands, 0x2545_f491_4f6c_dd1d);
    let m = fit(&d, 250, 0.0, 16000.0).expect("a model");
    for &l in &levels {
        let ratio = (m.a * l + m.b) / (a * l + b);
        assert!((1.0..1.45).contains(&ratio), "level {l}: fitted σ² {} against {}: ratio {ratio}", m.a * l + m.b, a * l + b);
    }
    assert!(m.a > 0.0 && m.b > 0.0, "{m:?}");
    // a slope read off the same law: within the same bias, and not a constant
    assert!((0.9 * a..1.6 * a).contains(&m.a), "a {} against {a}", m.a);
}

/// A flat image with no noise at all measures no deviation: σ² = 0 · level + 0, and σ is the floor.
#[test]
fn a_noise_free_flat_image_gives_a_zero_model_and_the_floor_sigma() {
    let d = vec![2512u16; 120 * 120];
    let m = fit(&d, 120, 512.0, 15871.0).expect("a model");
    assert_eq!((m.a, m.b), (0.0, 0.0));
    for level in [0.0, 100.0, 2000.0, 15871.0, -50.0] {
        assert_eq!(m.sigma(level), Noise::SIGMA_FLOOR, "level {level}");
    }
}

/// A noise-free gradient is not noise: every same-colour neighbourhood is symmetric about its photosite, so the median
/// of the neighbours is the photosite and nothing deviates. Horizontal and diagonal slopes, over several brightness bins.
#[test]
fn a_noise_free_ramp_is_not_mistaken_for_noise() {
    let (w, h) = (250usize, 100usize);
    let horizontal: Vec<u16> = (0..w * h).map(|i| 1000 + 3 * (i % w) as u16).collect();
    let diagonal: Vec<u16> = (0..w * h).map(|i| 1000 + 2 * ((i % w) + i / w) as u16).collect();
    for (name, d) in [("horizontal", horizontal), ("diagonal", diagonal)] {
        let m = fit(&d, w, 0.0, 16000.0).expect("a model");
        assert_eq!((m.a, m.b), (0.0, 0.0), "{name}");
    }
}

/// A frame that is all clipped, or all below black, has no noise to measure but still has a model (σ at the floor), and
/// the pass changes nothing on it.
#[test]
fn an_all_clipped_or_all_dark_frame_has_a_floor_model() {
    for (name, value, black) in [("clipped", 16383u16, 512.0f32), ("above range", 65535, 512.0), ("below black", 0, 512.0), ("zero black", 0, 0.0)] {
        let d = vec![value; 120 * 120];
        let m = fit(&d, 120, black, 15871.0).expect("a model");
        assert_eq!((m.a, m.b), (0.0, 0.0), "{name}");
    }
}

/// The fit keeps a and b at or above zero. Noise that falls with brightness is a slope below zero, read as none (all
/// the variance is the constant); noise that grows from nothing has a negative intercept, read as none.
#[test]
fn the_fit_never_goes_negative() {
    let levels = [500.0f32, 1500.0, 3500.0, 6500.0];
    // variance falling with brightness: 600, 300, 100, 0
    let falling: Vec<(usize, f32, f32)> = levels.iter().zip([600.0, 300.0, 100.0, 0.0]).map(|(&l, v)| (40, l, v)).collect();
    let (d, _) = banded(250, &falling, 0x1357_9bdf_2468_ace1);
    let m = fit(&d, 250, 0.0, 16000.0).expect("a model");
    assert_eq!(m.a, 0.0, "a falling slope is clamped: {m:?}");
    assert!(m.b > 0.0, "{m:?}");
    // variance 0.1 · (level - 500): the line through it has an intercept of about -50
    let rising: Vec<(usize, f32, f32)> = levels.iter().map(|&l| (40, l, 0.1 * (l - 500.0))).collect();
    let (d, _) = banded(250, &rising, 0x1357_9bdf_2468_ace1);
    let m = fit(&d, 250, 0.0, 16000.0).expect("a model");
    assert_eq!(m.b, 0.0, "a negative intercept is clamped: {m:?}");
    assert!(m.a > 0.0, "{m:?}");
}

/// A brightness bin needs `MIN_BIN_SAMPLES` samples: 63 give no model, 64 and 65 do. (The samples are every 5th row and
/// column of the examined window, so the window sizes below make 7 × 9, 8 × 8 and 5 × 13.)
#[test]
fn a_bin_needs_exactly_the_minimum_number_of_samples() {
    assert_eq!(MIN_BIN_SAMPLES, 64, "the sizes below are for 64");
    let d = vec![2512u16; 120 * 120];
    let sampled = |(x0, x1, y0, y1): (usize, usize, usize, usize)| (x1 - x0).div_ceil(SAMPLE_STEP) * (y1 - y0).div_ceil(SAMPLE_STEP);
    for (bounds, count) in [((4, 35, 4, 45), 63), ((4, 40, 4, 40), 64), ((4, 25, 4, 65), 65)] {
        assert_eq!(sampled(bounds), count, "{bounds:?}");
        assert_eq!(fit_in(&d, 120, bounds, 512.0, 15871.0).is_some(), count >= MIN_BIN_SAMPLES, "{count} samples");
    }
    // the same through the pass: a window that gives 63 samples refuses the photo
    let mut r = flat(120, 120);
    r.active_area = Rect::new(0, 0, 39, 49);
    bump(&mut r, 20, 25, HOT);
    assert_eq!(r.suppress_hot_pixels(), 0, "63 samples");
    let mut r = flat(120, 120);
    r.active_area = Rect::new(0, 0, 44, 44);
    bump(&mut r, 20, 25, HOT);
    assert_eq!(r.suppress_hot_pixels(), 1, "64 samples");
}

// ---------------------------------------------------------------------------------------------------------------
// F38b / F59: sigma floor and the median network

/// The floor is on σ, not on the variance it is the root of: a variance just under the floor squared reads as the
/// floor, the floor squared reads as the floor, and above it σ is its root.
#[test]
fn the_sigma_floor_is_applied_to_sigma() {
    let f = Noise::SIGMA_FLOOR;
    let at = |var: f32| Noise { a: 0.0, b: var }.sigma(0.0);
    assert_eq!(at(0.0), f);
    assert_eq!(at(f * f * 0.99), f);
    assert_eq!(at(f * f), f);
    let above = (1.5 * f) * (1.5 * f);
    assert!((at(above) - 1.5 * f).abs() < 1e-5, "{}", at(above));
    assert!(at(f * f * 1.01) > f);
    // through the level term too: a · level + b = (2 f)²
    assert!((Noise { a: 2.0, b: 0.0 }.sigma(2.0 * f * f) - 2.0 * f).abs() < 1e-5);
    // the early-out in `accept` rests on this: an excess of K_HOT * floor or less is never a candidate
    assert_eq!(accept(1000 + 5, &[1000; MAX_NEIGHBOURS], MAX_NEIGHBOURS, 0.0, Noise { a: 0.0, b: 0.0 }), None);
    assert_eq!(accept(1000 + 6, &[1000; MAX_NEIGHBOURS], MAX_NEIGHBOURS, 0.0, Noise { a: 0.0, b: 0.0 }), Some(1000));
}

/// Every order of 8 distinct values: the network leaves the smallest first, the largest last, and the sum of the middle
/// pair in `t[3] + t[4]` (the median is that sum halved). Values are powers of two, so the middle pair (8, 16) can't be
/// confused with any other pair's sum.
#[test]
fn the_median_of_eight_is_right_for_every_order_of_eight_distinct_values() {
    let mut items = [1.0f32, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0];
    let mut c = [0usize; 8];
    let (mut seen, mut not_partitioned) = (0usize, 0usize);
    let mut check = |p: &[f32; 8]| {
        seen += 1;
        let t = network8(*p);
        assert_eq!((t[0], t[7], t[3] + t[4]), (1.0, 128.0, 24.0), "{p:?} -> {t:?}");
        not_partitioned += usize::from(t[..4].iter().any(|&x| x > 8.0));
        assert_eq!(median(&mut p.to_vec()), 12.0, "{p:?}");
        assert_eq!(median(&mut p.to_vec()).to_bits(), 12.0f32.to_bits());
    };
    // Heap's algorithm
    check(&items);
    let mut i = 0;
    while i < 8 {
        if c[i] < i {
            items.swap(if i % 2 == 0 { 0 } else { c[i] }, i);
            check(&items);
            c[i] += 1;
            i = 0;
        } else {
            c[i] = 0;
            i += 1;
        }
    }
    assert_eq!(seen, 40320);
    // the module's note says the four smallest are NOT always in t[0..4]; if this is ever 0 the note can be simplified
    assert!(not_partitioned > 0);
}

/// Every input of 8 values drawn from 4 (ties everywhere, and the largest and smallest counts): the median is the mean of
/// the sorted middle pair, bit for bit.
#[test]
fn the_median_of_eight_is_right_with_ties() {
    let values = [0.0f32, 1.0, 5.0, 100.0];
    for code in 0..4usize.pow(8) {
        let v: Vec<f32> = (0..8).map(|i| values[(code >> (2 * i)) & 3]).collect();
        let mut sorted = v.clone();
        sorted.sort_by(f32::total_cmp);
        let want = 0.5 * (sorted[3] + sorted[4]);
        assert_eq!(median(&mut v.clone()).to_bits(), want.to_bits(), "{v:?}");
        let t = network8(v.clone().try_into().expect("8 values"));
        assert_eq!((t[0], t[7], t[3] + t[4]), (sorted[0], sorted[7], sorted[3] + sorted[4]), "{v:?} -> {t:?}");
    }
}

// ---------------------------------------------------------------------------------------------------------------
// F53: the diagnostics

/// The report of the tuning diagnostics (behind the environment switch, so never run by the pass in a test) is built from
/// the same pieces and says what it found.
#[test]
fn the_profile_report_counts_what_the_pass_found() {
    // dark surroundings (100 counts above black) with a star at (16, 16); then the same with a lone hot photosite at (32, 32)
    let mut s = flat(64, 64);
    s.data = RawData::U16(vec![BLACK + 100; 64 * 64]);
    star(&mut s, (16, 16));
    let quiet = samples(&s).to_vec();
    let mut hot = quiet.clone();
    hot[32 * 64 + 32] += 3000;
    let cfa = Cfa::bayer("RGGB").expect("RGGB");
    let ph = phases(&cfa);
    let run = |d: &[u16], candidates, kept| {
        let v = View { d, w: 64, pw: cfa.width, ph: cfa.height, phases: &ph };
        let noise = Noise { a: 0.0, b: 0.0 };
        profile::report(&profile::Run { v: &v, cfa: &cfa, bounds: (4, 60, 4, 60), black: f32::from(BLACK), range: 15871.0, noise, candidates, kept })
    };
    let text = run(&hot, 2, 1);
    assert!(text.contains("2 candidates, 1 real light"), "{text}");
    assert!(text.contains("bright photosites in dark surroundings: 2"), "{text}");
    assert!(text.contains("bright at (16, 16)") && text.contains("bright at (32, 32)"), "{text}");
    assert!(text.contains("rejected at (16, 16)"), "{text}");
    assert!(!text.contains("rejected at (32, 32)"), "{text}");
    // the histogram: the two far-off photosites are in the last bucket
    let line = text.lines().find(|l| l.contains("photosites by")).expect("a histogram line");
    assert!(line.contains("0..11+") && line.trim_end().ends_with("2]"), "{line}");
    // without the hot photosite only the star is bright
    let quiet_text = run(&quiet, 1, 0);
    assert!(quiet_text.contains("bright photosites in dark surroundings: 1"), "{quiet_text}");
    assert!(quiet_text.contains("1 candidates, 1 real light"), "{quiet_text}");
}

// ---------------------------------------------------------------------------------------------------------------
// F07: black levels that differ from site to site

/// A 256 × 256 RGGB mosaic of one normalised light (`LEVEL` counts above black at the mean black level, the same
/// fraction of each site's own range everywhere), plus a little noise (±4 counts), on the black level `black`.
fn lit_on(black: BlackLevel, seed: u64) -> RawImage {
    let mut r = flat(256, 256);
    let light = f32::from(LEVEL) / (16383.0 - f32::from(BLACK));
    let mut draw = Draw(seed);
    let w = r.width;
    r.data = RawData::U16(
        (0..w * 256)
            .map(|i| {
                let b = black.at(i % w, i / w, 0, 1);
                (b + light * (16383.0 - b) + 2.0 * draw.normal()).round().clamp(0.0, 65535.0) as u16
            })
            .collect(),
    );
    r.black = black;
    r
}

/// The 2 × 2 black pattern of a spread of `s` counts between the two greens, red and blue between them.
fn pattern(s: f32) -> BlackLevel {
    let b = f32::from(BLACK);
    BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![b, b + s, b, b + s / 2.0], delta_h: vec![], delta_v: vec![] }
}

/// Row and column offsets that differ at random, up to `s` counts: a same-colour neighbour is on another black level.
fn offsets(s: f32, seed: u64) -> BlackLevel {
    let mut draw = Draw(seed);
    let mut table = |n: usize| (0..n).map(|_| (draw.uniform() + 0.5) * s).collect::<Vec<f32>>();
    BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![f32::from(BLACK)], delta_h: table(256), delta_v: table(256) }
}

/// Hot photosites of every colour (red, both greens, blue) 1500 counts above their surroundings, far apart.
const SITES: [(usize, usize); 4] = [(100, 100), (141, 100), (100, 141), (141, 141)];

/// F07: a hot photosite is found, and replaced by what its surroundings say, whatever the spread of the black levels
/// (0, 5, 20 and 100 counts), on a 2 × 2 pattern and on random row and column offsets; and the same photo without it has
/// nothing to replace. With the black level of every site read as the mean one, a pattern of 20 counts or more makes the
/// greens of one phase look lit beside a red or blue hot photosite (it is taken for light and left), and random offsets make
/// so many photosites candidates that the whole pass discards its result.
#[test]
fn hot_photosites_are_found_whatever_the_spread_of_the_black_levels() {
    for s in [0.0f32, 5.0, 20.0, 100.0] {
        for (name, black) in [("pattern", pattern(s)), ("offsets", offsets(s, 17))] {
            let clean = lit_on(black.clone(), 5);
            let mut r = clean.clone();
            assert_eq!(r.suppress_hot_pixels(), 0, "{name} {s}: a clean photo has nothing to replace");
            assert_eq!(r.data, clean.data, "{name} {s}");
            let mut r = clean.clone();
            for &(x, y) in &SITES {
                bump(&mut r, x, y, 1500);
            }
            assert_eq!(r.suppress_hot_pixels(), SITES.len(), "{name} {s}");
            for &(x, y) in &SITES {
                // (back on its own site's black level: within the noise of what the clean photo has there)
                let (got, want) = (f32::from(px(&r, x, y)), f32::from(px(&clean, x, y)));
                assert!((got - want).abs() <= 12.0 + s * 0.01 * 2000.0 / 15000.0, "{name} {s} ({x}, {y}): {got} vs {want}");
            }
        }
    }
}

/// F07: the same black level for every site is read as it is: nothing is copied or rescaled (the result of a photo with the
/// pattern's four entries equal, or one value, is the same).
#[test]
fn one_black_level_for_every_site_is_not_equalised() {
    let a = lit_on(BlackLevel::uniform(f32::from(BLACK)), 9);
    let mut b = a.clone();
    b.black = pattern(0.0);
    let (mut a, mut b) = (a, b);
    for r in [&mut a, &mut b] {
        for &(x, y) in &SITES {
            bump(r, x, y, 1500);
        }
    }
    assert_eq!((a.suppress_hot_pixels(), b.suppress_hot_pixels()), (4, 4));
    assert_eq!(a.data, b.data);
    assert!(equalised(samples(&a), 256, Rect::new(0, 0, 256, 256), &BlackLevel::uniform(512.0), 16383.0) == Ok(None));
    assert!(equalised(samples(&a), 256, Rect::new(0, 0, 256, 256), &pattern(0.0), 16383.0) == Ok(None));
    assert!(matches!(equalised(samples(&a), 256, Rect::new(0, 0, 256, 256), &pattern(1.0), 16383.0), Ok(Some(_))));
}

/// F07: a black level entry that is not a finite number leaves the photo as it is (0 replaced), the pattern, the column
/// offsets and the row offsets alike.
#[test]
fn a_non_finite_black_level_entry_leaves_the_photo_alone() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for black in [
            BlackLevel { repeat_rows: 2, repeat_cols: 2, values: vec![512.0, 512.0, bad, 512.0], delta_h: vec![], delta_v: vec![] },
            BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![512.0], delta_h: vec![0.0, bad], delta_v: vec![] },
            BlackLevel { repeat_rows: 1, repeat_cols: 1, values: vec![512.0], delta_h: vec![], delta_v: vec![bad] },
        ] {
            let mut r = lit_on(BlackLevel::uniform(512.0), 3);
            bump(&mut r, 100, 100, 1500);
            r.black = black;
            let before = r.data.clone();
            assert_eq!(r.suppress_hot_pixels(), 0, "{bad}");
            assert_eq!(r.data, before, "{bad}");
        }
    }
}
