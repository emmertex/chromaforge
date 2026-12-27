//! Lab, CIEDE2000 (`lcc-fidelity`'s) and the statistics of a set of differences.

/// Linear XYZ (D50, Y = 1 white) -> CIELAB.
pub fn lab(xyz: [f64; 3]) -> [f64; 3] {
    lcc_color::lab::xyz_d50_to_lab(xyz)
}

/// CIEDE2000 (kL = kC = kH = 1); infinity for a non-finite colour, which [`quantile`] leaves out.
pub fn de2000(a: [f64; 3], b: [f64; 3]) -> f64 {
    lcc_fidelity::delta_e2000(a, b)
}

/// `q` quantile (0..=1, nearest rank) of finite values; 0 if empty.
pub fn quantile(values: &[f64], q: f64) -> f64 {
    let mut v: Vec<f64> = values.iter().copied().filter(|x| x.is_finite()).collect();
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(f64::total_cmp);
    let i = ((v.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize;
    v.get(i).copied().unwrap_or(0.0)
}

pub fn median(values: &[f64]) -> f64 {
    quantile(values, 0.5)
}

pub fn p95(values: &[f64]) -> f64 {
    quantile(values, 0.95)
}

/// Median and p95 ΔE00, capped at 200 (calibration format bound).
pub fn summary(values: &[f64]) -> lcc_camdb::calibration::DeltaE {
    lcc_camdb::calibration::DeltaE { median: median(values).min(200.0) as f32, p95: p95(values).min(200.0) as f32 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deltae_matches_sharma_test_pairs() {
        // pairs 1, 7, 17, 25 and 31 of the published test data
        let pairs = [
            ([50.0, 2.6772, -79.7751], [50.0, 0.0, -82.7485], 2.0425),
            ([50.0, 0.0, 0.0], [50.0, -1.0, 2.0], 2.3669),
            ([50.0, 2.5, 0.0], [73.0, 25.0, -18.0], 27.1492),
            ([60.2574, -34.0099, 36.2677], [60.4626, -34.1751, 39.4387], 1.2644),
            ([90.8027, -2.0831, 1.4410], [91.1528, -1.6435, 0.0447], 1.4441),
        ];
        for (a, b, want) in pairs {
            assert!((de2000(a, b) - want).abs() < 1e-3, "{a:?} {b:?}: {} vs {want}", de2000(a, b));
            assert!((de2000(b, a) - want).abs() < 1e-3);
        }
    }

    #[test]
    fn a_colour_that_is_not_a_number_is_not_a_match() {
        assert!(!de2000([f64::NAN, 0.0, 0.0], [50.0, 0.0, 0.0]).is_finite());
        assert!(!de2000([50.0, 0.0, 0.0], [50.0, f64::INFINITY, 0.0]).is_finite());
    }

    #[test]
    fn deltae_quantiles_ignore_non_finite() {
        let v = [3.0, 1.0, f64::NAN, 2.0];
        assert_eq!(median(&v), 2.0);
        assert_eq!(quantile(&[], 0.5), 0.0);
    }
}
