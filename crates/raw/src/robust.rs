//! Robust statistics shared by the defect, dark-frame and hot-pixel code: the median of a handful of samples and the
//! sigma a median absolute deviation stands for.
//!
//! "The median" of an even number of samples has two usual definitions, and the callers of this module use both on
//! purpose, so each has its own name and none is called plain `median`:
//!
//! - **upper middle** ([`median_upper`], [`median_upper_sorted`]): the element at index `n / 2` of the ascending order.
//!   For 8 neighbours that is the 5th smallest. Detection (`defects::View::judge`, `isolated`, `grow`, the dark frame's
//!   centre) uses it: a threshold a defect must clear is a function of a value that is one of the samples, and a pair
//!   of lookups into the same sorted buffer (`buf[len / 2]`) is what the fast and plain loops are compared on.
//! - **mean of the middle pair** ([`median_mid_mean`], [`median_mid_mean_sorted`]): for even `n`, the mean of the
//!   elements at `n / 2 - 1` and `n / 2`. Repair (`defects::correct`, the hot-pixel pass) uses it: a replacement value
//!   should sit in the middle of the neighbours, not on the upper one.
//!
//! Both are the same for odd `n`. The two never disagree by more than the gap between the two middle samples, and the
//! mean of the pair lies between the lower middle and the upper middle, so a repaired value is never above the brightest
//! neighbour nor below the darkest (a hot pixel replaced by it no longer exceeds the neighbours, and a dead pixel is no
//! longer under them).
//!
//! Inputs are assumed NaN-free (every call site reads finite normalised values or counts). NaNs are not rejected:
//! ordering is [`f32::total_cmp`], so they sort past the largest finite value (positive NaN) or before the smallest
//! (negative NaN) and a median taken among them is whichever sample lands in the middle, never a panic.
//!
//! Empty input has no median: every function here returns `None` for it, and callers choose their own fallback
//! (a missing neighbour set is "no verdict", not a value). A single sample is its own median; two samples have the
//! upper one ([`median_upper`]) or their mean ([`median_mid_mean`]).

/// How many standard deviations of a normal distribution one median absolute deviation (MAD) stands for:
/// `sigma = MAD_TO_SIGMA × MAD` (1 / the 0.75 quantile of the standard normal, 1.4826 rounded).
pub(crate) const MAD_TO_SIGMA: f32 = 1.4826;

/// The upper middle (index `n / 2`) of an ascending `sorted` slice; `None` when empty.
#[inline]
pub(crate) fn median_upper_sorted(sorted: &[f32]) -> Option<f32> {
    sorted.get(sorted.len() / 2).copied()
}

/// The mean of the middle pair of an ascending `sorted` slice (the middle sample when `n` is odd); `None` when empty.
#[inline]
pub(crate) fn median_mid_mean_sorted(sorted: &[f32]) -> Option<f32> {
    let m = sorted.len();
    if m % 2 == 1 {
        sorted.get(m / 2).copied()
    } else {
        // (m == 0 reads nothing: the subtraction below is only reached for m >= 2, and `get` is None for 0)
        let lower = sorted.get((m / 2).checked_sub(1)?).copied()?;
        let upper = sorted.get(m / 2).copied()?;
        Some((lower + upper) * 0.5)
    }
}

/// The upper middle of `v` in any order (`v` is reordered); `None` when empty.
pub(crate) fn median_upper(v: &mut [f32]) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    let mid = v.len() / 2;
    Some(*v.select_nth_unstable_by(mid, f32::total_cmp).1)
}

/// The mean of the middle pair of `v` in any order (`v` is reordered); `None` when empty. Odd `n`: the middle sample.
// consumed by hotpixel.rs (the next batch replaces its own `median` with it); defects use the sorted form
#[allow(dead_code)]
pub(crate) fn median_mid_mean(v: &mut [f32]) -> Option<f32> {
    if v.is_empty() {
        return None;
    }
    let n = v.len();
    let (lower, middle, _) = v.select_nth_unstable_by(n / 2, f32::total_cmp);
    let upper = *middle;
    if n % 2 == 1 {
        return Some(upper);
    }
    // n is even and non-zero, so `lower` (the n / 2 samples ordered before the middle one) is not empty
    let below = lower.iter().copied().max_by(f32::total_cmp).unwrap_or(upper);
    Some((below + upper) * 0.5)
}

/// Robust centre and sigma of `v` (reordered): the upper-middle median, and [`MAD_TO_SIGMA`] × the upper-middle median
/// of the absolute deviations from it. `None` when empty. (The convention of the dark frame's per-colour statistics.)
pub(crate) fn median_and_mad_sigma(v: &mut [f32]) -> Option<(f32, f32)> {
    let med = median_upper(v)?;
    for x in v.iter_mut() {
        *x = (*x - med).abs();
    }
    let mad = median_upper(v)?;
    Some((med, mad * MAD_TO_SIGMA))
}

/// Sigma of a noise whose difference of two independent samples has median absolute value `m`: the difference has
/// `sqrt(2)` times the sigma, and a median absolute value is [`MAD_TO_SIGMA`]-scaled (the difference is centred on 0, so
/// the median of `|d|` is its MAD). The convention of `defects::View::noise`.
#[inline]
pub(crate) fn sigma_of_median_abs_difference(m: f32) -> f32 {
    m * MAD_TO_SIGMA / std::f32::consts::SQRT_2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(v: &[f32]) -> Vec<f32> {
        let mut s = v.to_vec();
        s.sort_by(f32::total_cmp);
        s
    }

    #[test]
    fn the_mad_constant_is_the_reciprocal_of_the_normal_quartile() {
        // 1 / 0.6744897... = 1.482602...
        assert!((MAD_TO_SIGMA - 1.0 / 0.674_489_75).abs() < 1e-4);
    }

    #[test]
    fn empty_input_has_no_median() {
        assert_eq!(median_upper_sorted(&[]), None);
        assert_eq!(median_mid_mean_sorted(&[]), None);
        assert_eq!(median_upper(&mut []), None);
        assert_eq!(median_mid_mean(&mut []), None);
        assert_eq!(median_and_mad_sigma(&mut []), None);
    }

    #[test]
    fn one_and_two_samples_are_pinned() {
        assert_eq!(median_upper_sorted(&[3.0]), Some(3.0));
        assert_eq!(median_mid_mean_sorted(&[3.0]), Some(3.0));
        assert_eq!(median_upper(&mut [3.0]), Some(3.0));
        assert_eq!(median_mid_mean(&mut [3.0]), Some(3.0));
        // two samples: the upper one, or their mean, whichever order they come in
        assert_eq!(median_upper_sorted(&[1.0, 5.0]), Some(5.0));
        assert_eq!(median_mid_mean_sorted(&[1.0, 5.0]), Some(3.0));
        assert_eq!(median_upper(&mut [5.0, 1.0]), Some(5.0));
        assert_eq!(median_mid_mean(&mut [5.0, 1.0]), Some(3.0));
        // one sample: no deviation at all
        assert_eq!(median_and_mad_sigma(&mut [4.0]), Some((4.0, 0.0)));
        assert_eq!(median_and_mad_sigma(&mut [4.0, 6.0]), Some((6.0, 2.0 * MAD_TO_SIGMA)));
    }

    #[test]
    fn odd_and_even_counts_use_their_own_convention() {
        let odd = [9.0f32, 1.0, 5.0, 3.0, 7.0];
        assert_eq!(median_upper(&mut odd.clone()), Some(5.0));
        assert_eq!(median_mid_mean(&mut odd.clone()), Some(5.0));
        assert_eq!(median_upper_sorted(&sorted(&odd)), Some(5.0));
        assert_eq!(median_mid_mean_sorted(&sorted(&odd)), Some(5.0));
        // 8 samples (the neighbour count of detection): the 5th smallest, or the mean of the 4th and 5th
        let even = [8.0f32, 1.0, 7.0, 2.0, 6.0, 3.0, 5.0, 4.0];
        assert_eq!(median_upper(&mut even.clone()), Some(5.0));
        assert_eq!(median_mid_mean(&mut even.clone()), Some(4.5));
        assert_eq!(median_upper_sorted(&sorted(&even)), Some(5.0));
        assert_eq!(median_mid_mean_sorted(&sorted(&even)), Some(4.5));
    }

    #[test]
    fn duplicates_in_the_middle_are_the_same_number() {
        let v = [2.0f32, 2.0, 2.0, 9.0, 2.0, 2.0];
        assert_eq!(median_upper(&mut v.clone()), Some(2.0));
        assert_eq!(median_mid_mean(&mut v.clone()), Some(2.0));
        // the pair straddles a run of duplicates and a different value
        let w = [1.0f32, 3.0, 3.0, 3.0, 3.0, 8.0];
        assert_eq!(median_mid_mean(&mut w.clone()), Some(3.0));
        let x = [1.0f32, 1.0, 5.0, 5.0];
        assert_eq!(median_upper(&mut x.clone()), Some(5.0));
        assert_eq!(median_mid_mean(&mut x.clone()), Some(3.0));
    }

    /// The unsorted and sorted forms agree, for every length up to past the size where a partition replaces a sort,
    /// and the mean of the pair lies between the two middles (never outside the samples' range).
    #[test]
    fn the_unsorted_forms_equal_the_sorted_forms_and_stay_in_range() {
        let mut state = 12345u32;
        let mut next = move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((state >> 8) % 1000) as f32 / 10.0 - 40.0
        };
        for n in 1..40usize {
            let v: Vec<f32> = (0..n).map(|_| next()).collect();
            let s = sorted(&v);
            assert_eq!(median_upper(&mut v.clone()), median_upper_sorted(&s), "n = {n}");
            assert_eq!(median_mid_mean(&mut v.clone()), median_mid_mean_sorted(&s), "n = {n}");
            let (lo, hi) = (s[0], s[n - 1]);
            let (up, mid) = (median_upper_sorted(&s).unwrap_or(f32::NAN), median_mid_mean_sorted(&s).unwrap_or(f32::NAN));
            assert!(mid >= lo && mid <= hi && mid <= up, "n = {n}: {mid} vs {lo}..{hi}, upper {up}");
            if n % 2 == 1 {
                assert_eq!(mid, up);
            }
        }
    }

    #[test]
    fn mad_sigma_of_a_known_sample() {
        // centre 10; deviations 0, 1, 1, 2, 2 -> upper middle 1
        let (m, s) = median_and_mad_sigma(&mut [10.0, 9.0, 11.0, 8.0, 12.0]).expect("non-empty");
        assert_eq!(m, 10.0);
        assert_eq!(s, MAD_TO_SIGMA);
        // an outlier does not move either
        let (m, s) = median_and_mad_sigma(&mut [10.0, 9.0, 11.0, 8.0, 1000.0]).expect("non-empty");
        assert_eq!(m, 10.0);
        assert_eq!(s, MAD_TO_SIGMA);
    }

    #[test]
    fn the_difference_sigma_is_the_mad_sigma_over_root_two() {
        assert_eq!(sigma_of_median_abs_difference(0.0), 0.0);
        let s = sigma_of_median_abs_difference(1.0);
        assert!((s - 1.0483).abs() < 1e-3, "{s}");
        assert!((s * std::f32::consts::SQRT_2 - MAD_TO_SIGMA).abs() < 1e-6);
    }

    /// NaN is documented as unsupported but must not panic: it sorts by `total_cmp` and a median among them is some sample.
    #[test]
    fn nan_input_does_not_panic() {
        let mut v = [1.0, f32::NAN, 3.0, f32::NAN, 2.0];
        let _ = median_upper(&mut v);
        let _ = median_mid_mean(&mut v);
        let _ = median_and_mad_sigma(&mut v);
        let _ = median_upper_sorted(&v);
        let _ = median_mid_mean_sorted(&v);
        let mut inf = [f32::INFINITY, f32::NEG_INFINITY, 1.0, 2.0];
        assert_eq!(median_upper(&mut inf), Some(2.0));
    }
}
