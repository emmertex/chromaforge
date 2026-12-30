//! The ARW6 companding curve: 12-bit tile code to output value in 2 × 14-bit DN (black 1024, white 32766).
//!
//! Piecewise linear through knots (c_k, 128 k): c_k = 128 k for k <= 11, else 356.89 + 655.646 ln(k - 6); each code's
//! value is the interpolation rounded half up. Our own measurement from the CC0 lossless / ARW6 pairs of the ILCE-7RM6,
//! not stored in the file; see docs/arw6-compression.md (*Output range*).

use std::sync::OnceLock;

/// Code of knot `k`, whose output value is 128 k.
fn knot(k: u32) -> f64 {
    if k <= 11 { f64::from(128 * k) } else { 356.89 + 655.646 * f64::from(k - 6).ln() }
}

fn table() -> &'static [u16; 4096] {
    static TABLE: OnceLock<[u16; 4096]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u16; 4096];
        let mut k = 0u32;
        for (code, v) in t.iter_mut().enumerate() {
            let c = code as f64;
            while knot(k + 1) < c {
                k += 1;
            }
            let (c0, c1, u0) = (knot(k), knot(k + 1), f64::from(128 * k));
            *v = (u0 + 128.0 * (c - c0) / (c1 - c0) + 0.5).floor() as u16;
        }
        t
    })
}

/// Companding curve: 12-bit code (clamped to 0..=4095) to output value.
pub(crate) fn curve(code12: i32) -> u16 {
    table().get(code12.clamp(0, 4095) as usize).copied().unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use super::curve;

    /// Literal (code, value) pairs, computed outside this crate from the formula in docs/arw6-compression.md: the
    /// identity part and its last knot (1408), codes where round-half-up differs from truncation (1450, 1533, 1800),
    /// the first log knot (1531.65), and both ends with their clamps.
    #[test]
    fn the_curve_has_these_values() {
        for (code, value) in [
            (i32::MIN, 0),
            (-1, 0),
            (0, 0),
            (1, 1),
            (1407, 1407),
            (1408, 1408),
            (1409, 1409),
            (1410, 1410),
            (1411, 1411),
            (1450, 1451),
            (1531, 1535),
            (1532, 1536),
            (1533, 1538),
            (1800, 1925),
            (2048, 2457),
            (3000, 7979),
            (4000, 33910),
            (4094, 39019),
            (4095, 39077),
            (4096, 39077),
            (i32::MAX, 39077),
        ] {
            assert_eq!(curve(code), value, "code {code}");
        }
    }

    /// Every code: the sum and the position-weighted sum of the 4096 values, from the same independent computation.
    #[test]
    fn the_whole_table_is_pinned() {
        let (mut sum, mut weighted) = (0u64, 0u64);
        for code in 0..4096 {
            let v = u64::from(curve(code));
            sum += v;
            weighted += (code as u64 + 1) * v;
        }
        assert_eq!((sum, weighted), (27_776_336, 92_792_980_288));
    }
}
