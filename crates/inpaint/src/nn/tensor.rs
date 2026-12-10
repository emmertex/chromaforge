//! The tensors the runner computes with: a shape and either floats or integers (shape arithmetic).
//! Every size is checked and capped, because shapes come from a model file.

use std::fmt;

/// Most elements one tensor may have (1 GiB of floats).
pub const MAX_ELEMS: usize = 1 << 28;
/// Most dimensions a tensor may have.
pub const MAX_RANK: usize = 8;

/// Why a model could not be read or run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NnError(pub String);

impl fmt::Display for NnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NnError {}

pub type Result<T> = std::result::Result<T, NnError>;

pub fn err<T>(why: impl Into<String>) -> Result<T> {
    Err(NnError(why.into()))
}

/// The elements of `shape`, or `None` past [`MAX_ELEMS`] or [`MAX_RANK`].
pub fn numel(shape: &[usize]) -> Option<usize> {
    if shape.len() > MAX_RANK {
        return None;
    }
    shape.iter().try_fold(1usize, |a, &d| a.checked_mul(d)).filter(|&n| n <= MAX_ELEMS)
}

#[derive(Clone, Debug, PartialEq)]
pub enum Data {
    F(Vec<f32>),
    I(Vec<i64>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tensor {
    pub shape: Vec<usize>,
    pub data: Data,
}

impl Tensor {
    pub fn f(shape: Vec<usize>, data: Vec<f32>) -> Result<Self> {
        match numel(&shape) {
            Some(n) if n == data.len() => Ok(Self { shape, data: Data::F(data) }),
            _ => err(format!("a tensor of shape {shape:?} cannot hold {} values", data.len())),
        }
    }

    pub fn i(shape: Vec<usize>, data: Vec<i64>) -> Result<Self> {
        match numel(&shape) {
            Some(n) if n == data.len() => Ok(Self { shape, data: Data::I(data) }),
            _ => err(format!("a tensor of shape {shape:?} cannot hold {} values", data.len())),
        }
    }

    pub fn scalar_f(v: f32) -> Self {
        Self { shape: Vec::new(), data: Data::F(vec![v]) }
    }

    pub fn len(&self) -> usize {
        match &self.data {
            Data::F(v) => v.len(),
            Data::I(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn as_f(&self) -> Result<&[f32]> {
        match &self.data {
            Data::F(v) => Ok(v),
            Data::I(_) => err("expected a float tensor"),
        }
    }

    pub fn as_i(&self) -> Result<&[i64]> {
        match &self.data {
            Data::I(v) => Ok(v),
            Data::F(_) => err("expected an integer tensor"),
        }
    }

    /// The values as integers (floats are truncated): shapes, axes and pads may arrive either way.
    pub fn ints(&self) -> Result<Vec<i64>> {
        Ok(match &self.data {
            Data::I(v) => v.clone(),
            Data::F(v) => v.iter().map(|&x| x as i64).collect(),
        })
    }

    pub fn is_float(&self) -> bool {
        matches!(self.data, Data::F(_))
    }

    pub fn into_f(self) -> Result<Vec<f32>> {
        match self.data {
            Data::F(v) => Ok(v),
            Data::I(_) => err("expected a float tensor"),
        }
    }
}

/// Row-major strides of `shape`.
pub fn strides(shape: &[usize]) -> Vec<usize> {
    let mut s = vec![1usize; shape.len()];
    for i in (0..shape.len().saturating_sub(1)).rev() {
        s[i] = s[i + 1].saturating_mul(shape.get(i + 1).copied().unwrap_or(1));
    }
    s
}
