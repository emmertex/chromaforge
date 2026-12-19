//! The shared grid statistics: odd-reflection padding on every grid shape (one-point and two-point axes included, which
//! two of the three former copies handled differently), the median, the Gaussian and the trimmed mean's boundaries.

use super::*;

/// `a + b·c + d·r` over a `cols × rows` grid.
fn ramp(cols: usize, rows: usize, a: f64, b: f64, d: f64) -> Vec<f64> {
    (0..rows).flat_map(|r| (0..cols).map(move |c| a + b * c as f64 + d * r as f64)).collect()
}

fn close(a: &[f64], b: &[f64], why: &str) {
    assert_eq!(a.len(), b.len(), "{why}: length");
    for (i, (x, y)) in a.iter().zip(b).enumerate() {
        assert!((x - y).abs() < 1e-9, "{why}: [{i}] {x} vs {y}");
    }
}

#[test]
fn padding_continues_a_ramp_on_every_grid_from_two_points_a_side() {
    // (including kernels far wider than the grid: a 2-point axis under σ 4 reflects many times)
    for cols in 2..=9 {
        for rows in 2..=9 {
            let v = ramp(cols, rows, 0.3, 0.2, -0.15);
            close(&median3(&v, cols, rows), &v, &format!("median {cols}x{rows}"));
            for sigma in [0.5, 1.0, 4.0] {
                close(&gaussian(&v, cols, rows, sigma), &v, &format!("gaussian {cols}x{rows} σ{sigma}"));
            }
            // outside the grid the ramp goes on, corners included
            for (c, r) in [(-1, -1), (-3, 0), (cols as isize + 2, rows as isize + 5), (-7, rows as isize + 1)] {
                let want = 0.3 + 0.2 * c as f64 - 0.15 * r as f64;
                assert!((padded(&v, cols, rows, c, r) - want).abs() < 1e-9, "{cols}x{rows} at ({c}, {r})");
            }
        }
    }
}

#[test]
fn an_axis_of_one_point_stays_as_it_is_and_nothing_recurses_without_end() {
    // 1 × 1, 1 × n and n × 1: the one-point axis has no slope, so reading past it gives the edge value
    for (cols, rows) in [(1, 1), (1, 6), (6, 1), (1, 2), (2, 1)] {
        let v = ramp(cols, rows, 5.0, 0.0, 0.5);
        for (c, r) in [(-1, 0), (0, -1), (-9, -9), (cols as isize + 7, 0), (0, rows as isize + 7), (cols as isize + 3, rows as isize + 3)] {
            let (cc, rr) = (if cols == 1 { 0 } else { c }, if rows == 1 { 0 } else { r });
            assert_eq!(padded(&v, cols, rows, c, r), padded(&v, cols, rows, cc, rr), "{cols}x{rows} at ({c}, {r})");
        }
        // a run through the whole smoothing finishes, finite, and the one-point axis changes nothing along itself
        let smooth = smooth_levels(&v, cols, rows, 1.0);
        assert_eq!(smooth.len(), v.len());
        close(&smooth, &v, &format!("smooth {cols}x{rows}"));
        close(&gaussian(&v, cols, rows, 16.0), &v, &format!("wide gaussian {cols}x{rows}"));
    }
}

#[test]
fn an_empty_grid_or_a_short_slice_reads_zero_and_never_panics() {
    assert_eq!(padded(&[], 0, 0, 0, 0), 0.0);
    assert_eq!(padded(&[], 0, 5, -3, 2), 0.0);
    assert_eq!(padded(&[], 5, 0, 2, 9), 0.0);
    assert!(median3(&[], 0, 0).is_empty());
    assert!(gaussian(&[], 0, 0, 1.0).is_empty());
    assert!(smooth_levels(&[], 3, 0, 1.0).is_empty());
    // fewer values than the grid holds: the missing ones read 0
    assert_eq!(padded(&[1.0, 2.0], 2, 2, 0, 1), 0.0);
    assert_eq!(median3(&[1.0, 2.0], 2, 2).len(), 4);
}

#[test]
fn a_sigma_that_is_not_a_positive_finite_number_leaves_the_grid_alone() {
    let v = ramp(4, 3, 1.0, 0.7, 0.2);
    for sigma in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(gaussian(&v, 4, 3, sigma), v, "σ {sigma}");
    }
    // (the smallest σ that smooths at all moves a peak)
    let mut peak = vec![0.0; 25];
    peak[12] = 1.0;
    assert!(gaussian(&peak, 5, 5, 0.5)[12] < 1.0);
}

#[test]
fn the_median_drops_a_lone_spike_even_in_a_corner() {
    for spike in [0usize, 4, 12, 24] {
        let mut v = vec![1.0; 25];
        v[spike] = 90.0;
        let m = median3(&v, 5, 5);
        assert!(m.iter().all(|&x| (x - 1.0).abs() < 1e-12), "spike at {spike}: {m:?}");
    }
}

#[test]
fn a_smoothed_level_grid_keeps_the_mean_of_a_constant() {
    let v = vec![-1.25; 12 * 7];
    for sigma in [0.0, 1.0, 3.0] {
        close(&smooth_levels(&v, 12, 7, sigma), &v, &format!("σ {sigma}"));
    }
}

/// Trim boundaries, with literal values: `⌊len · trim⌋` values go from each end, at most `(len − 1) / 2`.
#[test]
fn the_trimmed_mean_drops_floor_len_times_trim_from_each_end() {
    // 0.2 at 4, 5 and 6 values: ⌊0.8⌋ = 0, ⌊1.0⌋ = 1, ⌊1.2⌋ = 1
    assert_eq!(trimmed_mean(&mut [1.0f64, 2.0, 3.0, 100.0], 0.2, f64::NAN), 26.5, "4 values: none dropped");
    assert_eq!(trimmed_mean(&mut [-90.0f64, 2.0, 3.0, 4.0, 100.0], 0.2, f64::NAN), 3.0, "5 values: one from each end");
    assert_eq!(trimmed_mean(&mut [-90.0f64, 2.0, 3.0, 4.0, 5.0, 100.0], 0.2, f64::NAN), 3.5, "6 values: one from each end");
    // 0.1 (the flat-field fit's) needs 10 values for the first drop
    let mut nine: Vec<f64> = (1..=9).map(f64::from).collect();
    assert_eq!(trimmed_mean(&mut nine, 0.1, f64::NAN), 5.0, "9 values: none dropped");
    let mut ten: Vec<f64> = (2..=9).map(f64::from).collect();
    ten.extend([-1000.0, 1000.0]);
    assert_eq!(trimmed_mean(&mut ten, 0.1, f64::NAN), 5.5, "10 values: one from each end (2..=9)");
    // no trim: the plain mean
    assert_eq!(trimmed_mean(&mut [1.0f64, 2.0, 9.0], 0.0, f64::NAN), 4.0);
}

#[test]
fn the_trimmed_mean_always_keeps_a_value() {
    // 0.49 would drop ⌊3 · 0.49⌋ = 1 from each end of 3 (one left); of 2 values ⌊0.98⌋ = 0 go
    assert_eq!(trimmed_mean(&mut [1.0f64, 5.0, 9.0], 0.49, f64::NAN), 5.0);
    assert_eq!(trimmed_mean(&mut [2.0f64, 4.0], 0.49, f64::NAN), 3.0);
    // a trim past the cap (a caller that didn't validate) leaves the middle value, not nothing
    assert_eq!(trimmed_mean(&mut [1.0f64, 5.0, 9.0], 0.9, f64::NAN), 5.0);
    assert_eq!(trimmed_mean(&mut [1.0f64, 5.0, 9.0, 11.0], 5.0, f64::NAN), 7.0, "two middle values of four");
    assert_eq!(trimmed_mean(&mut [7.0f64], 0.2, f64::NAN), 7.0, "one value is its own mean");
}

#[test]
fn the_trimmed_mean_of_nothing_is_what_the_caller_says() {
    assert!(trimmed_mean::<f32>(&mut [], 0.2, f64::NAN).is_nan());
    assert_eq!(trimmed_mean::<f64>(&mut [], 0.2, 0.0), 0.0);
    assert_eq!(trimmed_mean::<f64>(&mut [], 0.2, -7.5), -7.5);
}

#[test]
fn the_trimmed_mean_ignores_dust_and_hot_pixels_and_does_not_choke_on_nan() {
    // 20 samples at 1.0, two dark and two hot: of 24 values ⌊24 · 0.2⌋ = 4 go from each end, leaving sixteen 1.0s
    let mut v: Vec<f32> = vec![1.0; 20];
    v.extend([0.1, 0.1, 9.0, 9.0]);
    assert_eq!(trimmed_mean(&mut v, 0.2, f64::NAN), 1.0);
    // a NaN sorts to an end and is dropped with the extremes
    let mut n: Vec<f32> = vec![1.0; 9];
    n.push(f32::NAN);
    assert_eq!(trimmed_mean(&mut n, 0.1, f64::NAN), 1.0);
    // nothing but NaN: the result is NaN (not the `empty` value, which is for no samples at all)
    let mut all_nan = vec![f32::NAN; 6];
    assert!(trimmed_mean(&mut all_nan, 0.2, 0.0).is_nan());
}

/// The kernel reaches `⌈3σ⌉` points each way and sums to 1: an impulse is spread over exactly that many and loses nothing.
#[test]
fn the_gaussian_kernel_reaches_three_sigma_and_sums_to_one() {
    for (sigma, radius) in [(0.5, 2usize), (1.0, 3), (1.4, 5), (2.0, 6)] {
        let n = 41;
        let mut v = vec![0.0; n * n];
        v[20 * n + 20] = 1.0;
        let g = gaussian(&v, n, n, sigma);
        assert!((g.iter().sum::<f64>() - 1.0).abs() < 1e-12, "σ {sigma}: the impulse's total changed");
        for d in 0..=radius + 1 {
            let (along, diag) = (g[20 * n + 20 + d], g[(20 + d) * n + 20 + d]);
            if d <= radius {
                assert!(along > 0.0 && diag > 0.0, "σ {sigma}: nothing at distance {d}");
            } else {
                assert_eq!((along, diag), (0.0, 0.0), "σ {sigma}: something at distance {d}, past the radius {radius}");
            }
        }
        // symmetric about the impulse
        assert!((g[20 * n + 20 + 2] - g[20 * n + 20 - 2]).abs() < 1e-15 && (g[20 * n + 22] - g[22 * n + 20]).abs() < 1e-15);
    }
}
