// Ported from RADcamProfiles (github.com/OneSlips/RADcamProfiles, commit dd8003f, crates/engine/src/linalg.rs),
// Copyright (c) 2026 RAD Films - Roman Alurkoff, MIT; relicensed MIT OR Apache-2.0 by its author.
// Modified by the porting contributors (2026): no panics on bad input, the app's frame type.
//! Small fixed-size linear algebra used throughout the colour pipeline.
//!
//! Only the shapes the engine actually needs are implemented: 3-vectors and
//! 3x3 matrices, plus a dense row-major matrix used by the spectral and
//! optimization code. Everything is plain `f64` and stack allocated, so the
//! hot loops stay allocation free.

use core::fmt;
use core::ops::{Add, AddAssign, Div, Index, IndexMut, Mul, Neg, Sub, SubAssign};

/// A three component vector: either a tristimulus value, a camera signal or a
/// chromaticity triple, depending on context.
#[derive(Clone, Copy, PartialEq, Default)]
pub struct Vec3 {
    /// Components.
    pub v: [f64; 3],
}

/// A 3x3 matrix, row major.
#[derive(Clone, Copy, PartialEq, Default)]
pub struct Mat3 {
    /// Rows, then columns.
    pub v: [[f64; 3]; 3],
}

impl Vec3 {
    /// Zero vector.
    pub const ZERO: Self = Self { v: [0.0; 3] };
    /// Ones vector.
    pub const ONE: Self = Self { v: [1.0; 3] };

    /// Build from components.
    #[inline]
    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { v: [x, y, z] }
    }

    /// Build from an array.
    #[inline]
    pub const fn from_array(v: [f64; 3]) -> Self {
        Self { v }
    }

    /// Largest component.
    #[inline]
    pub fn max(&self) -> f64 {
        let mut m = self.v[0];
        if self.v[1] > m {
            m = self.v[1];
        }
        if self.v[2] > m {
            m = self.v[2];
        }
        m
    }

    /// Smallest component.
    #[inline]
    pub fn min(&self) -> f64 {
        let mut m = self.v[0];
        if self.v[1] < m {
            m = self.v[1];
        }
        if self.v[2] < m {
            m = self.v[2];
        }
        m
    }

    /// Sum of all components.
    #[inline]
    pub fn sum(&self) -> f64 {
        self.v[0] + self.v[1] + self.v[2]
    }

    /// Arithmetic mean of all components.
    #[inline]
    pub fn avg(&self) -> f64 {
        self.sum() / 3.0
    }

    /// Component-wise absolute value.
    #[inline]
    pub fn abs(&self) -> Self {
        Self::new(self.v[0].abs(), self.v[1].abs(), self.v[2].abs())
    }

    /// Component-wise reciprocal.
    #[inline]
    pub fn recip(&self) -> Self {
        Self::new(1.0 / self.v[0], 1.0 / self.v[1], 1.0 / self.v[2])
    }

    /// True when every component is finite.
    #[inline]
    pub fn is_finite(&self) -> bool {
        self.v.iter().all(|c| c.is_finite())
    }

    /// True when every component is exactly zero.
    #[inline]
    pub fn is_zero(&self) -> bool {
        self.v == [0.0; 3]
    }

    /// True when any component is outside the unit range.
    #[inline]
    pub fn outside_unit_range(&self) -> bool {
        self.v.iter().any(|&c| !(0.0..=1.0).contains(&c))
    }

    /// Clamp every component into `[0, 1]`.
    #[inline]
    pub fn clamp01(&self) -> Self {
        Self::new(self.v[0].clamp(0.0, 1.0), self.v[1].clamp(0.0, 1.0), self.v[2].clamp(0.0, 1.0))
    }

    /// Flush negative components to zero.
    #[inline]
    pub fn clamp_low(&self) -> Self {
        Self::new(self.v[0].max(0.0), self.v[1].max(0.0), self.v[2].max(0.0))
    }

    /// Clamp only the upper bound.
    #[inline]
    pub fn clamp_high(&self) -> Self {
        Self::new(self.v[0].min(1.0), self.v[1].min(1.0), self.v[2].min(1.0))
    }

    /// Euclidean length.
    #[inline]
    pub fn length(&self) -> f64 {
        self.dot(self).sqrt()
    }

    /// Dot product.
    #[inline]
    pub fn dot(&self, o: &Self) -> f64 {
        self.v[0] * o.v[0] + self.v[1] * o.v[1] + self.v[2] * o.v[2]
    }

    /// Divide by the largest component so the vector peaks at 1.0.
    #[inline]
    pub fn normalized(&self) -> Self {
        let m = self.max();
        if m == 0.0 { *self } else { *self / m }
    }

    /// Euclidean distance to another vector.
    #[inline]
    pub fn distance(&self, o: &Self) -> f64 {
        (*self - *o).length()
    }

    /// Index of the smallest, middle and largest component.
    #[inline]
    pub fn min_mid_max(&self) -> (usize, usize, usize) {
        let mut mini = 0;
        let mut maxi = 2;
        if self.v[1] < self.v[0] {
            mini = 1;
        }
        if self.v[2] < self.v[mini] {
            mini = 2;
        }
        if self.v[0] > self.v[2] {
            maxi = 0;
        }
        if self.v[1] > self.v[maxi] {
            maxi = 1;
        }
        let midi = match (mini, maxi) {
            (0, 2) => 1,
            (0, _) => 2,
            (1, 2) => 0,
            (1, _) => 2,
            (_, 1) => 0,
            _ => 1,
        };
        (mini, midi, maxi)
    }

    /// Index of the largest component.
    #[inline]
    pub fn argmax(&self) -> usize {
        if self.v[0] >= self.v[1] && self.v[0] >= self.v[2] {
            0
        } else if self.v[1] >= self.v[2] {
            1
        } else {
            2
        }
    }
}

impl fmt::Debug for Vec3 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{:.6}, {:.6}, {:.6}]", self.v[0], self.v[1], self.v[2])
    }
}

impl Index<usize> for Vec3 {
    type Output = f64;
    #[inline]
    fn index(&self, i: usize) -> &f64 {
        &self.v[i]
    }
}

impl IndexMut<usize> for Vec3 {
    #[inline]
    fn index_mut(&mut self, i: usize) -> &mut f64 {
        &mut self.v[i]
    }
}

impl From<[f64; 3]> for Vec3 {
    fn from(v: [f64; 3]) -> Self {
        Self { v }
    }
}

impl From<Vec3> for [f64; 3] {
    fn from(v: Vec3) -> Self {
        v.v
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, o: Self) -> Self {
        Self::new(self.v[0] + o.v[0], self.v[1] + o.v[1], self.v[2] + o.v[2])
    }
}

impl AddAssign for Vec3 {
    #[inline]
    fn add_assign(&mut self, o: Self) {
        *self = *self + o;
    }
}

impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.v[0] - o.v[0], self.v[1] - o.v[1], self.v[2] - o.v[2])
    }
}

impl SubAssign for Vec3 {
    #[inline]
    fn sub_assign(&mut self, o: Self) {
        *self = *self - o;
    }
}

impl Mul<f64> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, k: f64) -> Self {
        Self::new(self.v[0] * k, self.v[1] * k, self.v[2] * k)
    }
}

impl Mul<Vec3> for f64 {
    type Output = Vec3;
    #[inline]
    fn mul(self, v: Vec3) -> Vec3 {
        v * self
    }
}

impl Div<f64> for Vec3 {
    type Output = Self;
    #[inline]
    fn div(self, k: f64) -> Self {
        Self::new(self.v[0] / k, self.v[1] / k, self.v[2] / k)
    }
}

impl Div<Vec3> for Vec3 {
    type Output = Self;
    /// Component-wise division, used for channel balancing.
    #[inline]
    fn div(self, o: Self) -> Self {
        Self::new(self.v[0] / o.v[0], self.v[1] / o.v[1], self.v[2] / o.v[2])
    }
}

impl Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.v[0], -self.v[1], -self.v[2])
    }
}

/// How small a determinant may be, relative to the cube of the largest matrix
/// entry, before the matrix counts as singular. For entries of order one this
/// is the absolute bound the matrices here have always been judged by.
pub const SINGULAR_RELATIVE: f64 = 1.0e-14;

impl Mat3 {
    /// Identity matrix.
    pub const IDENTITY: Self = Self { v: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] };
    /// Zero matrix.
    pub const ZERO: Self = Self { v: [[0.0; 3]; 3] };

    /// Build from row-major rows.
    #[inline]
    pub const fn from_rows(r0: [f64; 3], r1: [f64; 3], r2: [f64; 3]) -> Self {
        Self { v: [r0, r1, r2] }
    }

    /// Build from a nested array.
    #[inline]
    pub const fn from_array(v: [[f64; 3]; 3]) -> Self {
        Self { v }
    }

    /// Diagonal matrix from a vector.
    #[inline]
    pub fn from_diagonal(d: Vec3) -> Self {
        Self::from_rows([d.v[0], 0.0, 0.0], [0.0, d.v[1], 0.0], [0.0, 0.0, d.v[2]])
    }

    /// The row at `i`.
    #[inline]
    pub fn row(&self, i: usize) -> Vec3 {
        Vec3::from_array(self.v[i])
    }

    /// The column at `j`.
    #[inline]
    pub fn col(&self, j: usize) -> Vec3 {
        Vec3::new(self.v[0][j], self.v[1][j], self.v[2][j])
    }

    /// Sum of every row, i.e. the result of transforming white.
    #[inline]
    pub fn row_sums(&self) -> Vec3 {
        Vec3::new(self.v[0][0] + self.v[0][1] + self.v[0][2], self.v[1][0] + self.v[1][1] + self.v[1][2], self.v[2][0] + self.v[2][1] + self.v[2][2])
    }

    /// Transpose.
    #[inline]
    pub fn transposed(&self) -> Self {
        Self::from_rows(self.col(0).v, self.col(1).v, self.col(2).v)
    }

    /// Determinant.
    #[inline]
    pub fn determinant(&self) -> f64 {
        let a = &self.v;
        a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
            + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0])
    }

    /// Largest absolute entry, the matrix's overall scale.
    fn scale(&self) -> f64 {
        self.v.iter().flatten().fold(0.0_f64, |m, c| m.max(c.abs()))
    }

    /// Inverse. Returns `None` for a singular matrix or one with a
    /// non-finite entry.
    ///
    /// "Singular" is judged against the matrix's own scale: the determinant
    /// must exceed [`SINGULAR_RELATIVE`] times the cube of the largest entry,
    /// so a well-conditioned matrix of tiny entries (a colour matrix in
    /// unusual units) inverts, and a rank-deficient one of large entries does
    /// not.
    pub fn inverted(&self) -> Option<Self> {
        if !self.is_finite() {
            return None;
        }
        let det = self.determinant();
        let scale = self.scale();
        // (a zero determinant is singular even at scale 0, where the bound is 0 too)
        if !det.is_finite() || det == 0.0 || det.abs() < SINGULAR_RELATIVE * scale * scale * scale {
            return None;
        }
        let a = &self.v;
        let inv_det = 1.0 / det;
        Some(Self::from_rows(
            [
                (a[1][1] * a[2][2] - a[1][2] * a[2][1]) * inv_det,
                (a[0][2] * a[2][1] - a[0][1] * a[2][2]) * inv_det,
                (a[0][1] * a[1][2] - a[0][2] * a[1][1]) * inv_det,
            ],
            [
                (a[1][2] * a[2][0] - a[1][0] * a[2][2]) * inv_det,
                (a[0][0] * a[2][2] - a[0][2] * a[2][0]) * inv_det,
                (a[0][2] * a[1][0] - a[0][0] * a[1][2]) * inv_det,
            ],
            [
                (a[1][0] * a[2][1] - a[1][1] * a[2][0]) * inv_det,
                (a[0][1] * a[2][0] - a[0][0] * a[2][1]) * inv_det,
                (a[0][0] * a[1][1] - a[0][1] * a[1][0]) * inv_det,
            ],
        ))
    }

    /// Inverse, falling back to the identity when singular. Used on paths
    /// where a degenerate target should degrade instead of aborting.
    pub fn inverted_or_identity(&self) -> Self {
        self.inverted().unwrap_or(Self::IDENTITY)
    }

    /// Largest absolute difference against another matrix.
    pub fn max_abs_diff(&self, o: &Self) -> f64 {
        let mut m: f64 = 0.0;
        for i in 0..3 {
            for j in 0..3 {
                let d = (self.v[i][j] - o.v[i][j]).abs();
                if d > m {
                    m = d;
                }
            }
        }
        m
    }

    /// True when the two matrices agree to `eps` in every entry.
    pub fn approx_eq(&self, o: &Self, eps: f64) -> bool {
        self.max_abs_diff(o) <= eps
    }

    /// True when the two matrices are bit-for-bit equal.
    pub fn exact_eq(&self, o: &Self) -> bool {
        self.v == o.v
    }

    /// True when every entry is finite.
    pub fn is_finite(&self) -> bool {
        self.v.iter().flatten().all(|c| c.is_finite())
    }

    /// Scale every entry.
    #[inline]
    pub fn scaled(&self, k: f64) -> Self {
        let mut m = *self;
        for row in &mut m.v {
            for c in row {
                *c *= k;
            }
        }
        m
    }

    /// Scale so that row 1 (the luminance row) sums to one.
    pub fn normalize_luminance_row(&self) -> Self {
        let s = self.row(1).sum();
        let row_scale = self.row(1).v.iter().fold(0.0_f64, |m, c| m.max(c.abs()));
        // relative to the row's own size, and a non-finite sum leaves the matrix alone
        if !s.is_finite() || s == 0.0 || s.abs() < 1.0e-14 * row_scale { *self } else { self.scaled(1.0 / s) }
    }
}

impl fmt::Debug for Mat3 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "[{:+.6} {:+.6} {:+.6}]", self.v[0][0], self.v[0][1], self.v[0][2])?;
        writeln!(f, "[{:+.6} {:+.6} {:+.6}]", self.v[1][0], self.v[1][1], self.v[1][2])?;
        write!(f, "[{:+.6} {:+.6} {:+.6}]", self.v[2][0], self.v[2][1], self.v[2][2])
    }
}

impl Index<usize> for Mat3 {
    type Output = [f64; 3];
    #[inline]
    fn index(&self, i: usize) -> &[f64; 3] {
        &self.v[i]
    }
}

impl IndexMut<usize> for Mat3 {
    #[inline]
    fn index_mut(&mut self, i: usize) -> &mut [f64; 3] {
        &mut self.v[i]
    }
}

impl Mul<Mat3> for Mat3 {
    type Output = Mat3;
    #[inline]
    fn mul(self, o: Mat3) -> Mat3 {
        let mut m = Mat3::ZERO;
        for i in 0..3 {
            for k in 0..3 {
                let a = self.v[i][k];
                if a == 0.0 {
                    continue;
                }
                for j in 0..3 {
                    m.v[i][j] += a * o.v[k][j];
                }
            }
        }
        m
    }
}

impl Mul<Vec3> for Mat3 {
    type Output = Vec3;
    #[inline]
    fn mul(self, v: Vec3) -> Vec3 {
        Vec3::new(
            self.v[0][0] * v.v[0] + self.v[0][1] * v.v[1] + self.v[0][2] * v.v[2],
            self.v[1][0] * v.v[0] + self.v[1][1] * v.v[1] + self.v[1][2] * v.v[2],
            self.v[2][0] * v.v[0] + self.v[2][1] * v.v[1] + self.v[2][2] * v.v[2],
        )
    }
}

impl Mul<f64> for Mat3 {
    type Output = Mat3;
    #[inline]
    fn mul(self, k: f64) -> Mat3 {
        self.scaled(k)
    }
}

impl Add for Mat3 {
    type Output = Mat3;
    #[inline]
    fn add(self, o: Mat3) -> Mat3 {
        let mut m = self;
        for i in 0..3 {
            for j in 0..3 {
                m.v[i][j] += o.v[i][j];
            }
        }
        m
    }
}

/// A dense row-major matrix of dynamic size.
///
/// Used where the problem size is only known at runtime: the thin-plate
/// spline solve in the correction table. Nothing here panics: an index outside
/// the matrix reads as NaN (which [`solve_linear`] refuses) and a size whose
/// element count overflows gives no matrix from [`DynMatrix::try_zeros`].
#[derive(Clone, Debug, PartialEq)]
pub struct DynMatrix {
    rows: usize,
    cols: usize,
    data: Vec<f64>,
}

impl DynMatrix {
    /// The most elements a matrix may hold (512 MiB of `f64`): the systems here are a few dozen
    /// wide, so a bigger request is a mistake, not a problem to solve.
    pub const MAX_ELEMENTS: usize = 1 << 26;

    /// A zeroed matrix, or `None` when `rows * cols` overflows, passes
    /// [`DynMatrix::MAX_ELEMENTS`] or cannot be allocated.
    pub fn try_zeros(rows: usize, cols: usize) -> Option<Self> {
        let len = rows.checked_mul(cols).filter(|n| *n <= Self::MAX_ELEMENTS)?;
        let mut data = Vec::new();
        data.try_reserve_exact(len).ok()?;
        data.resize(len, 0.0);
        Some(Self { rows, cols, data })
    }

    /// Allocate a zeroed matrix. A size that cannot be allocated gives an
    /// empty 0 x 0 matrix; use [`DynMatrix::try_zeros`] where that matters.
    pub fn zeros(rows: usize, cols: usize) -> Self {
        Self::try_zeros(rows, cols).unwrap_or(Self { rows: 0, cols: 0, data: Vec::new() })
    }

    /// A matrix whose element `(r, c)` is `f(r, c)`; `None` as for
    /// [`DynMatrix::try_zeros`].
    pub fn from_fn(rows: usize, cols: usize, f: impl Fn(usize, usize) -> f64) -> Option<Self> {
        let mut m = Self::try_zeros(rows, cols)?;
        for r in 0..rows {
            for c in 0..cols {
                m.put(r, c, f(r, c));
            }
        }
        Some(m)
    }

    /// Row count.
    #[inline]
    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Column count.
    #[inline]
    pub fn cols(&self) -> usize {
        self.cols
    }

    /// Element access; `None` outside the matrix (a column past the last one
    /// does not wrap into the next row).
    #[inline]
    pub fn get(&self, r: usize, c: usize) -> Option<f64> {
        if r >= self.rows || c >= self.cols {
            return None;
        }
        self.data.get(r * self.cols + c).copied()
    }

    /// Element access; NaN outside the matrix.
    #[inline]
    pub fn at(&self, r: usize, c: usize) -> f64 {
        self.get(r, c).unwrap_or(f64::NAN)
    }

    /// Set an element; false (and nothing changed) outside the matrix.
    #[must_use]
    pub fn set(&mut self, r: usize, c: usize, v: f64) -> bool {
        if r >= self.rows || c >= self.cols {
            return false;
        }
        match self.data.get_mut(r * self.cols + c) {
            Some(slot) => {
                *slot = v;
                true
            }
            None => false,
        }
    }

    /// Set an element of a matrix the caller just sized: the loops that call
    /// this stay inside it, so there is no outcome to report.
    fn put(&mut self, r: usize, c: usize, v: f64) {
        if let Some(slot) = (r < self.rows && c < self.cols).then(|| self.data.get_mut(r * self.cols + c)).flatten() {
            *slot = v;
        }
    }

    /// Raw row-major storage.
    #[inline]
    pub fn as_slice(&self) -> &[f64] {
        &self.data
    }

    /// Raw mutable row-major storage.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [f64] {
        &mut self.data
    }

    /// Copy one row out; empty for a row outside the matrix.
    pub fn row_vec(&self, r: usize) -> Vec<f64> {
        if r >= self.rows {
            return Vec::new();
        }
        self.data.get(r * self.cols..(r + 1) * self.cols).map(<[f64]>::to_vec).unwrap_or_default()
    }

    /// Copy one column out; empty for a column outside the matrix.
    pub fn col_vec(&self, c: usize) -> Vec<f64> {
        if c >= self.cols {
            return Vec::new();
        }
        (0..self.rows).map(|r| self.at(r, c)).collect()
    }

    /// Matrix product.
    pub fn mul(&self, o: &Self) -> Self {
        // (a shape mismatch multiplies the overlap: no caller makes one)
        let inner = self.cols.min(o.rows);
        let mut out = Self::zeros(self.rows, o.cols);
        for i in 0..out.rows {
            for k in 0..inner {
                let a = self.at(i, k);
                if a == 0.0 {
                    continue;
                }
                for j in 0..out.cols {
                    let v = out.at(i, j) + a * o.at(k, j);
                    out.put(i, j, v);
                }
            }
        }
        out
    }

    /// Transpose.
    pub fn transposed(&self) -> Self {
        let mut out = Self::zeros(self.cols, self.rows);
        for i in 0..self.rows {
            for j in 0..self.cols {
                out.put(j, i, self.at(i, j));
            }
        }
        out
    }

    /// Matrix times column vector.
    pub fn mul_vec(&self, v: &[f64]) -> Vec<f64> {
        (0..self.rows).map(|r| v.iter().take(self.cols).enumerate().map(|(c, x)| self.at(r, c) * x).sum()).collect()
    }
}

/// Solve a small dense system with Gaussian elimination and partial pivoting.
/// Returns `None` when it is singular, not square, sized differently from
/// `b`, or holds a non-finite number (in the matrix, `b` or the answer).
///
/// "Singular" is judged against the matrix's own scale: a pivot must exceed
/// 1e-14 times its largest entry, so a uniformly small system solves exactly
/// as its scaled-up copy does.
pub fn solve_linear(a: &DynMatrix, b: &[f64]) -> Option<Vec<f64>> {
    let n = a.rows();
    if n == 0 || a.cols() != n || b.len() != n {
        return None;
    }
    if !a.as_slice().iter().chain(b).all(|v| v.is_finite()) {
        return None;
    }
    let scale = a.as_slice().iter().fold(0.0_f64, |m, v| m.max(v.abs()));
    let mut m = a.clone();
    let mut x = b.to_vec();
    for col in 0..n {
        let mut pivot = col;
        let mut best = m.at(col, col).abs();
        for r in (col + 1)..n {
            let v = m.at(r, col).abs();
            if v > best {
                best = v;
                pivot = r;
            }
        }
        // (an all-zero column is singular even at scale 0, where the bound is 0 too)
        if best == 0.0 || best < 1.0e-14 * scale {
            return None;
        }
        if pivot != col {
            for c in 0..n {
                let t = m.at(col, c);
                m.put(col, c, m.at(pivot, c));
                m.put(pivot, c, t);
            }
            x.swap(col, pivot);
        }
        let d = m.at(col, col);
        for r in (col + 1)..n {
            let f = m.at(r, col) / d;
            if f == 0.0 {
                continue;
            }
            for c in col..n {
                let v = m.at(r, c) - f * m.at(col, c);
                m.put(r, c, v);
            }
            x[r] -= f * x[col];
        }
    }
    for col in (0..n).rev() {
        let mut s = x[col];
        for c in (col + 1)..n {
            s -= m.at(col, c) * x[c];
        }
        x[col] = s / m.at(col, col);
    }
    x.iter().all(|v| v.is_finite()).then_some(x)
}

/// Least-squares solution of `a * x = b` via the normal equations.
///
/// Not used by the profile fits today; kept for the small, reasonably
/// conditioned systems the normal-equation route suits.
pub fn least_squares(a: &DynMatrix, b: &[f64]) -> Option<Vec<f64>> {
    let at = a.transposed();
    let ata = at.mul(a);
    let atb = at.mul_vec(b);
    solve_linear(&ata, &atb)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(a: [[f64; 3]; 3]) -> Mat3 {
        Mat3::from_array(a)
    }

    fn square<const N: usize>(rows: &[[f64; N]; N]) -> DynMatrix {
        DynMatrix::from_fn(N, N, |i, j| rows[i][j]).expect("small")
    }

    /// A well-conditioned matrix, to be scaled.
    const WELL: [[f64; 3]; 3] = [[2.0, -1.0, 0.5], [0.25, 3.0, -0.75], [1.0, 0.0, 1.0]];

    #[test]
    fn matrix_inverse_roundtrip() {
        let a = m([[2.0, -1.0, 0.5], [0.25, 3.0, -0.75], [1.0, 0.0, 1.0]]);
        let inv = a.inverted().expect("invertible");
        let round = a * inv;
        assert!(round.approx_eq(&Mat3::IDENTITY, 1.0e-12), "{round:?}");
    }

    #[test]
    fn singular_matrix_has_no_inverse() {
        let a = m([[1.0, 2.0, 3.0], [2.0, 4.0, 6.0], [0.0, 1.0, 1.0]]);
        assert!(a.inverted().is_none());
        // solve linear detects singular
        {
            let a = square(&[[1.0, 2.0], [2.0, 4.0]]);
            assert!(solve_linear(&a, &[1.0, 2.0]).is_none());
        }
    }

    #[test]
    fn min_mid_max_ordering() {
        assert_eq!(Vec3::new(0.2, 0.9, 0.5).min_mid_max(), (0, 2, 1));
        assert_eq!(Vec3::new(0.9, 0.2, 0.5).min_mid_max(), (1, 2, 0));
        assert_eq!(Vec3::new(0.5, 0.9, 0.2).min_mid_max(), (2, 0, 1));
    }

    #[test]
    fn least_squares_recovers_exact_solution() {
        // Overdetermined but consistent system.
        let rows = [[1.0, 0.0], [1.0, 1.0], [1.0, 2.0], [1.0, 3.0]];
        let a = DynMatrix::from_fn(4, 2, |i, j| rows[i][j]).expect("small");
        let b = [2.0, 4.0, 6.0, 8.0];
        let x = least_squares(&a, &b).expect("solvable");
        assert!((x[0] - 2.0).abs() < 1.0e-10, "{x:?}");
        assert!((x[1] - 2.0).abs() < 1.0e-10, "{x:?}");
    }

    #[test]
    fn a_well_conditioned_matrix_inverts_at_any_scale() {
        // Entries ~1e-5 have a determinant ~1e-14 times the unit matrix's: the old absolute bound
        // called them singular, and `inverted_or_identity` then returned the identity.
        for scale in [1.0e-8, 1.0e-5, 1.0, 1.0e5, 1.0e8] {
            let a = m(WELL).scaled(scale);
            let inv = a.inverted().unwrap_or_else(|| panic!("scale {scale} should invert"));
            assert!((a * inv).approx_eq(&Mat3::IDENTITY, 1.0e-9), "scale {scale}");
            assert!(a.inverted_or_identity().approx_eq(&inv, 1.0e-9 * inv.max_abs_diff(&Mat3::ZERO)), "scale {scale}");
        }
    }

    #[test]
    fn singularity_is_judged_against_the_matrix_scale_at_below_and_above_the_bound() {
        // diag(1, 1, e): the determinant relative to the cube of the largest entry is e.
        let diag = |e: f64| m([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, e]]);
        assert!(diag(1.0e-13).inverted().is_some(), "just above the bound");
        assert!(diag(1.0e-15).inverted().is_none(), "just below the bound");
        // the same shape at a different scale gives the same verdict
        for scale in [1.0e-6, 1.0e6] {
            assert!(diag(1.0e-13).scaled(scale).inverted().is_some(), "above at scale {scale}");
            assert!(diag(1.0e-15).scaled(scale).inverted().is_none(), "below at scale {scale}");
        }
    }

    #[test]
    fn degenerate_matrices_have_no_inverse() {
        assert!(Mat3::ZERO.inverted().is_none());
        let mut nan = m(WELL);
        nan[1][1] = f64::NAN;
        assert!(nan.inverted().is_none());
        let mut inf = m(WELL);
        inf[0][0] = f64::INFINITY;
        assert!(inf.inverted().is_none());
        // a huge rank-deficient matrix: its determinant is rounding noise next to the entries
        let big = m([[1.0e9, 2.0e9, 3.0e9], [2.0e9, 4.0e9, 6.0e9], [0.0, 1.0e9, 1.0e9]]);
        assert!(big.inverted().is_none());
    }

    #[test]
    fn solve_linear_is_scale_free_and_refuses_what_cannot_be_solved() {
        let rows = [[4.0, 1.0, 0.0], [1.0, 3.0, 1.0], [0.0, 1.0, 2.0]];
        let b = [1.0, 2.0, 3.0];
        let reference = solve_linear(&square(&rows), &b).expect("solvable");
        for scale in [1.0e-12, 1.0e-6, 1.0e6] {
            let scaled = DynMatrix::from_fn(3, 3, |i, j| rows[i][j] * scale).expect("small");
            let bs: Vec<f64> = b.iter().map(|v| v * scale).collect();
            let x = solve_linear(&scaled, &bs).unwrap_or_else(|| panic!("scale {scale} should solve"));
            for (p, q) in x.iter().zip(&reference) {
                assert!((p - q).abs() < 1.0e-9, "scale {scale}: {x:?} vs {reference:?}");
            }
        }
        // NaN or infinity anywhere is a refusal, not Some(NaN)
        let mut nan_matrix = square(&rows);
        assert!(nan_matrix.set(1, 1, f64::NAN));
        assert!(solve_linear(&nan_matrix, &b).is_none());
        assert!(solve_linear(&square(&rows), &[1.0, f64::NAN, 3.0]).is_none());
        assert!(solve_linear(&square(&rows), &[1.0, f64::INFINITY, 3.0]).is_none());
        // shape guards
        assert!(solve_linear(&DynMatrix::zeros(0, 0), &[]).is_none());
        assert!(solve_linear(&DynMatrix::zeros(2, 3), &[1.0, 2.0]).is_none());
        assert!(solve_linear(&square(&rows), &[1.0, 2.0]).is_none());
        // an all-zero system
        assert!(solve_linear(&DynMatrix::zeros(2, 2), &[0.0, 0.0]).is_none());
    }

    #[test]
    fn dyn_matrix_indexing_never_panics_and_never_wraps() {
        let mut a = DynMatrix::from_fn(2, 3, |i, j| (i * 3 + j) as f64).expect("small");
        // column 3 of row 0 is not element (1, 0), which shares its flat index
        assert!(a.at(0, 3).is_nan());
        assert_eq!(a.get(0, 3), None);
        assert_eq!(a.get(1, 0), Some(3.0));
        assert!(a.at(2, 0).is_nan() && a.at(usize::MAX, usize::MAX).is_nan());
        assert!(!a.set(0, 3, 9.0) && !a.set(5, 0, 9.0));
        assert_eq!(a.as_slice(), &[0.0, 1.0, 2.0, 3.0, 4.0, 5.0], "a refused write changes nothing");
        assert!(a.row_vec(2).is_empty() && a.col_vec(3).is_empty());
        assert_eq!(a.row_vec(1), vec![3.0, 4.0, 5.0]);
        assert_eq!(a.col_vec(2), vec![2.0, 5.0]);
    }

    #[test]
    fn dyn_matrix_sizes_that_overflow_give_no_matrix() {
        assert!(DynMatrix::try_zeros(usize::MAX, 2).is_none());
        assert!(DynMatrix::try_zeros(usize::MAX / 2, 3).is_none());
        assert!(DynMatrix::try_zeros(1 << 20, 1 << 20).is_none(), "fits in usize but is far too big");
        assert!(DynMatrix::try_zeros(DynMatrix::MAX_ELEMENTS + 1, 1).is_none(), "one past the cap");
        assert!(DynMatrix::from_fn(usize::MAX, usize::MAX, |_, _| 0.0).is_none());
        let empty = DynMatrix::zeros(usize::MAX, 2);
        assert_eq!((empty.rows(), empty.cols()), (0, 0));
    }

    #[test]
    fn normalize_luminance_row_sums_to_one_and_leaves_degenerate_rows_alone() {
        let a = m([[2.0, 0.0, 0.0], [1.0, 2.0, 1.0], [0.0, 0.0, 4.0]]);
        let n = a.normalize_luminance_row();
        assert!((n.row(1).sum() - 1.0).abs() < 1.0e-15);
        // relative to the row's size: a tiny but healthy row is scaled, a zero or NaN row is not
        let tiny = m([[1.0, 0.0, 0.0], [1.0e-15, 2.0e-15, 1.0e-15], [0.0, 0.0, 1.0]]);
        assert!((tiny.normalize_luminance_row().row(1).sum() - 1.0).abs() < 1.0e-9);
        let zero = m([[1.0, 0.0, 0.0], [0.0; 3], [0.0, 0.0, 1.0]]);
        assert_eq!(zero.normalize_luminance_row(), zero);
        let mut nan = a;
        nan[1][0] = f64::NAN;
        assert!(nan.normalize_luminance_row().v.iter().flatten().zip(nan.v.iter().flatten()).all(|(p, q)| p.to_bits() == q.to_bits()));
    }

    #[test]
    fn dyn_matrix_transpose_roundtrip() {
        let a = DynMatrix::from_fn(2, 3, |i, j| (i * 3 + j) as f64).expect("small");
        let t = a.transposed();
        assert_eq!(t.rows(), 3);
        assert_eq!(t.cols(), 2);
        for i in 0..2 {
            for j in 0..3 {
                assert_eq!(t.at(j, i), a.at(i, j));
            }
        }
    }
}
