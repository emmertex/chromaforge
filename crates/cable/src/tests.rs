use super::*;

/// A tiny deterministic generator (the tests need noise, not quality).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 40) as f32 / (1u64 << 24) as f32
    }
    fn noise(&mut self, s: f32) -> f32 {
        (self.next() + self.next() + self.next() - 1.5) * s * 2.0
    }
}

const W: usize = 640;
const H: usize = 320;

/// A sky: a gradient with sensor noise (linear light).
fn sky(seed: u64, noise: f32) -> Vec<f32> {
    let mut r = Rng(seed);
    (0..W * H).map(|i| (0.35 + 0.25 * (i / W) as f32 / H as f32 + r.noise(noise)).max(0.0)).collect()
}

/// Draw a dark line of `half` pixels along `pts` into a luma buffer, `depth` darker (linear light).
fn draw(luma: &mut [f32], pts: &[(f32, f32)], half: f32, depth: f32) {
    for p in resample(pts, 0.4) {
        let ri = (half + 1.0).ceil() as isize;
        for dy in -ri..=ri {
            for dx in -ri..=ri {
                let (x, y) = (p.0 as isize + dx, p.1 as isize + dy);
                if x < 0 || y < 0 || x >= W as isize || y >= H as isize {
                    continue;
                }
                let d = ((x as f32 + 0.5 - p.0).powi(2) + (y as f32 + 0.5 - p.1).powi(2)).sqrt();
                let a = (half + 0.5 - d).clamp(0.0, 1.0);
                if let Some(v) = luma.get_mut(y as usize * W + x as usize) {
                    *v = *v * (1.0 - a) + (*v - depth) * a;
                }
            }
        }
    }
}

/// A sagging cable from the left edge to the right.
fn catenary() -> Vec<(f32, f32)> {
    (0..=W).step_by(4).map(|x| (x as f32, 120.0 + 0.0009 * (x as f32 - 320.0).powi(2) - 30.0 + 60.0 * (x as f32 / W as f32) * 0.2)).collect()
}

fn mean_distance(found: &[(f32, f32)], truth: &[(f32, f32)]) -> f32 {
    let t = resample(truth, 1.0);
    found.iter().map(|p| t.iter().map(|q| dist(*p, *q)).fold(f32::MAX, f32::min)).sum::<f32>() / found.len().max(1) as f32
}

#[test]
fn a_sagging_cable_over_noisy_sky_is_found_whole() {
    let mut luma = sky(5, 0.006);
    let truth = catenary();
    draw(&mut luma, &truth, 1.0, 0.07);
    let found = detect(W, H, &luma, &Params::default());
    let c = found.first().expect("a cable");
    assert!(c.length() > 0.85 * W as f32, "found {} of {}", c.length(), W);
    assert!(mean_distance(&c.points, &truth) < 1.5, "off by {}", mean_distance(&c.points, &truth));
    assert!(found.len() <= 2, "{} lines for one cable", found.len());
}

#[test]
fn a_bright_cable_is_found_too_and_a_curled_cord_keeps_its_curls() {
    // bright line on a dark floor with texture: a cord laid in S-curves with tight bends
    let mut r = Rng(9);
    let mut luma: Vec<f32> = (0..W * H).map(|_| (0.12 + r.noise(0.01)).max(0.0)).collect();
    let cord: Vec<(f32, f32)> = (0..400)
        .map(|k| {
            let t = k as f32 / 400.0 * 6.5;
            (90.0 + t * 50.0 + 55.0 * (t * 1.6).sin(), 160.0 + 70.0 * (t * 1.6).cos())
        })
        .collect();
    draw(&mut luma, &cord, 2.0, -0.2);
    let found = detect(W, H, &luma, &Params::default());
    // how much of the cord lies within 3 px of something found
    let all: Vec<(f32, f32)> = found.iter().flat_map(|c| resample(&c.points, 1.0)).collect();
    let truth = resample(&cord, 2.0);
    let covered = truth.iter().filter(|p| all.iter().any(|q| dist(**p, *q) < 3.0)).count() as f32 / truth.len() as f32;
    assert!(covered > 0.8, "covered {covered} with {} cables of {:?}", found.len(), found.iter().map(Cable::length).collect::<Vec<_>>());
    for c in &found {
        assert!(mean_distance(&c.points, &cord) < 2.5);
    }
}

#[test]
fn texture_and_a_plain_sky_hold_no_cables() {
    let sky = sky(3, 0.006);
    assert!(detect(W, H, &sky, &Params::default()).is_empty());
    // grass: many short random strokes
    let mut r = Rng(11);
    let mut grass = sky.clone();
    for _ in 0..900 {
        let (x, y) = (r.next() * W as f32, r.next() * H as f32);
        let a = r.next() * std::f32::consts::TAU;
        let l = 6.0 + r.next() * 14.0;
        draw(&mut grass, &[(x, y), (x + a.cos() * l, y + a.sin() * l)], 0.8, 0.06);
    }
    let found = detect(W, H, &grass, &Params::default());
    assert!(found.iter().map(Cable::length).sum::<f32>() < 0.5 * W as f32, "grass read as {} cables", found.len());
}

#[test]
fn a_stroke_beside_a_cable_snaps_to_it_and_a_stroke_over_nothing_does_not() {
    let mut luma = sky(5, 0.006);
    let truth = catenary();
    draw(&mut luma, &truth, 1.0, 0.07);
    // a rough stroke 5 px off, over part of the cable
    let stroke: Vec<(f32, f32)> = truth.iter().filter(|p| (100.0..400.0).contains(&p.0)).map(|p| (p.0, p.1 + 5.0)).collect();
    let c = snap(W, H, &luma, &stroke, 12.0).expect("snapped");
    assert!(mean_distance(&c.points, &truth) < 1.2, "{}", mean_distance(&c.points, &truth));
    let empty = sky(8, 0.006);
    assert!(snap(W, H, &empty, &stroke, 12.0).is_none());
}

#[test]
fn the_bars_of_a_grille_are_not_cables_but_a_cord_on_its_own_is() {
    let mut luma = sky(13, 0.006);
    // a window grille: eight upright bars side by side
    for k in 0..8 {
        let x = 400.0 + k as f32 * 9.0;
        draw(&mut luma, &[(x, 80.0), (x, 230.0)], 1.2, 0.2);
    }
    // a cord hanging by itself, the same length as a bar
    let cord: Vec<(f32, f32)> = (0..=150).map(|y| (150.0 + 12.0 * (y as f32 / 150.0 * 3.0).sin(), 80.0 + y as f32)).collect();
    draw(&mut luma, &cord, 1.2, 0.2);
    let found = detect(W, H, &luma, &Params::default());
    assert!(found.iter().any(|c| mean_distance(&c.points, &cord) < 2.0), "the cord was missed");
    // the outermost bars have neighbours on one side only; every bar inside the grille stays
    for c in &found {
        let inner = c.points.iter().filter(|p| (413.0..450.0).contains(&p.0)).count();
        assert!(inner * 2 < c.points.len(), "a bar of the grille was taken for a cable: {:?}", c.points.first());
    }
}

#[test]
fn a_stroke_along_one_edge_of_a_thick_cable_removes_all_of_it() {
    let clean = sky(17, 0.006);
    let mut luma = clean.clone();
    let truth = catenary();
    draw(&mut luma, &truth, 3.5, 0.25);
    let stroke: Vec<(f32, f32)> = truth
        .iter()
        .enumerate()
        .filter(|(_, p)| (100.0..500.0).contains(&p.0))
        .map(|(i, p)| (p.0, p.1 + if i % 2 == 0 { 7.0 } else { 1.0 }))
        .collect();
    let c = snap(W, H, &luma, &stroke, 14.0).expect("snapped");
    assert!(mean_distance(&c.points, &truth) < 1.2, "off centre by {}", mean_distance(&c.points, &truth));
    let rgb: Vec<f32> = luma.iter().flat_map(|v| [*v, *v, *v]).collect();
    let hole = hole_mask(W, H, std::slice::from_ref(&c), 2.5);
    let out = fill(W, H, &rgb, &hole, 1);
    // along the brushed stretch no dark trace of the cable is left
    for q in resample(&truth, 1.0).iter().filter(|p| (120.0..480.0).contains(&p.0)) {
        for dy in -4..=4 {
            let i = (q.1 as isize + dy) as usize * W + q.0 as usize;
            assert!(clean[i] - out[i * 3] < 0.06, "a trace at {:?}: {} under {}", q, out[i * 3], clean[i]);
        }
    }
}

#[test]
fn the_filled_line_is_gone_and_keeps_the_skys_noise() {
    let clean = sky(21, 0.01);
    let mut luma = clean.clone();
    let truth = catenary();
    draw(&mut luma, &truth, 1.0, 0.07);
    let found = detect(W, H, &luma, &Params::default());
    let hole = hole_mask(W, H, &found, 1.5);
    assert!(hole.iter().filter(|b| **b).count() > 500);
    let rgb: Vec<f32> = luma.iter().flat_map(|v| [*v, *v, *v]).collect();
    let out = fill(W, H, &rgb, &hole, 1);
    // inside the hole the result is near the clean sky, not the dark line
    let (mut err_line, mut err_fill, mut n) = (0.0f32, 0.0f32, 0.0f32);
    let (mut sum, mut sum2) = (0.0f32, 0.0f32);
    for i in 0..W * H {
        if hole[i] {
            err_line += (luma[i] - clean[i]).abs();
            err_fill += (out[i * 3] - clean[i]).abs();
            sum += out[i * 3] - clean[i];
            sum2 += (out[i * 3] - clean[i]).powi(2);
            n += 1.0;
        }
    }
    assert!(err_fill < 0.55 * err_line, "fill error {} vs line {}", err_fill / n, err_line / n);
    // the filled pixels are noisy like the sky (their deviation from the clean sky is of the sky's noise size, not zero
    // and not a flat band)
    let std = ((sum2 / n) - (sum / n).powi(2)).max(0.0).sqrt();
    assert!(std > 0.004 && std < 0.03, "grain {std}");
    // outside the hole nothing changed
    for i in 0..W * H {
        if !hole[i] {
            assert_eq!(out[i * 3], luma[i]);
        }
    }
}

#[test]
fn hostile_input_returns_nothing() {
    assert!(detect(0, 0, &[], &Params::default()).is_empty());
    assert!(detect(10, 10, &[0.0; 5], &Params::default()).is_empty());
    assert!(detect(16, 16, &vec![f32::NAN; 256], &Params::default()).is_empty());
    assert!(snap(16, 16, &[0.0; 256], &[(1.0, 1.0)], 5.0).is_none());
    assert!(snap(16, 16, &[0.0; 256], &[(f32::NAN, 1.0), (2.0, 2.0)], 5.0).is_none());
    assert_eq!(fill(4, 4, &[0.1; 10], &[true; 16], 0), vec![0.1; 10]);
    assert!(hole_mask(0, 0, &[], 1.0).is_empty());
}
