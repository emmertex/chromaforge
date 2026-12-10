//! Overlapping tile grid and smoothstep blend weights (partition of unity).

pub const MAX_TILE: usize = 2048;
pub const MIN_TILE: usize = 16;
pub fn overlap_fits(tile: usize, overlap: usize) -> bool {
    overlap < tile.div_ceil(2)
}
pub fn starts(n: usize, tile: usize, overlap: usize) -> Vec<usize> {
    if n <= tile || tile == 0 {
        return vec![0];
    }
    let step = tile.saturating_sub(overlap).max(1);
    let Some(k) = (n - tile).div_ceil(step).checked_add(1).filter(|&k| k <= 1_000_000) else { return Vec::new() };
    let last = n - tile;
    (0..k).map(|i| if k == 1 { 0 } else { ((i as u128 * last as u128 + (k - 1) as u128 / 2) / (k - 1) as u128) as usize }).collect()
}

/// Blend weight at `p` in `0..tile`, fading over `fade` cells only on edges with a neighbour.
pub fn weight(p: usize, tile: usize, fade: usize, has_before: bool, has_after: bool) -> f32 {
    let fade = fade.max(1) as f32;
    let ramp = |d: usize| {
        let t = ((d as f32 + 0.5) / fade).min(1.0);
        // Clamp > 0 so every cell remains covered.
        (t * t * (3.0 - 2.0 * t)).max(1e-3)
    };
    let before = if has_before { ramp(p) } else { 1.0 };
    let after = if has_after { ramp(tile.saturating_sub(1).saturating_sub(p)) } else { 1.0 };
    before.min(after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hostile_axes_have_bounded_tile_counts_and_checked_spacing() {
        assert!(starts(usize::MAX, 1, 0).is_empty());
        assert!(starts(usize::MAX, 2, usize::MAX).is_empty());
        let s = starts(usize::MAX, usize::MAX / 2, 0);
        assert_eq!(s.first(), Some(&0));
        assert_eq!(s.last(), Some(&(usize::MAX - usize::MAX / 2)));
        assert!(s.windows(2).all(|s| s[0] < s[1]));
    }

    #[test]
    fn one_tile_when_it_fits() {
        assert_eq!(starts(100, 512, 64), vec![0]);
        assert_eq!(starts(512, 512, 64), vec![0]);
        assert_eq!(starts(0, 512, 64), vec![0]);
        assert_eq!(starts(10, 0, 0), vec![0]);
    }

    #[test]
    fn tiles_cover_the_axis_and_overlap_enough() {
        for n in [513usize, 600, 900, 1000, 1024, 1500, 3024, 3600, 5000, 12345] {
            let s = starts(n, 512, 64);
            assert_eq!(s[0], 0, "n={n}");
            assert_eq!(*s.last().unwrap(), n - 512, "n={n}");
            for w in s.windows(2) {
                assert!(w[1] > w[0], "starts increase, n={n}");
                assert!(w[0] + 512 >= w[1] + 64, "at least 64 shared cells between {} and {}, n={n}", w[0], w[1]);
            }
        }
    }

    #[test]
    fn weights_fade_only_towards_neighbours() {
        let (t, f) = (512, 64);
        assert!((0..t).all(|p| weight(p, t, f, false, false) == 1.0));
        assert_eq!(weight(0, t, f, false, true), 1.0);
        assert!(weight(t - 1, t, f, false, true) < 0.01);
        assert!(weight(0, t, f, true, false) < 0.01);
        assert_eq!(weight(t - 1, t, f, true, false), 1.0);
        assert_eq!(weight(t / 2, t, f, true, true), 1.0);
        assert!((0..t).all(|p| weight(p, t, f, true, true) > 0.0));
    }

    #[test]
    fn two_overlapping_tiles_blend_to_a_partition_of_unity() {
        let (t, f) = (512usize, 64usize);
        let s = starts(900, t, 64);
        assert_eq!(s.len(), 2);
        for cell in s[1]..s[0] + t {
            let a = weight(cell - s[0], t, f, false, true);
            let b = weight(cell - s[1], t, f, true, false);
            let (na, nb) = (a / (a + b), b / (a + b));
            assert!((na + nb - 1.0).abs() < 1e-6 && na >= 0.0 && nb >= 0.0);
        }
    }
}
