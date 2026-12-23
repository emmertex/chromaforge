//! Ported from OneSlips' fork of the upstream app (MIT), where it also serves its BiRefNet port; only what

use candle_core::{Device, Tensor};
use rayon::prelude::*;

use crate::{Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    None,
    Gelu,
}

pub fn bias_act(x: &mut [f32], cols: usize, bias: Option<&[f32]>, act: Act) {
    if cols == 0 || (bias.is_none() && act == Act::None) {
        return;
    }
    x.par_chunks_mut(cols * 64usize.div_ceil(cols).max(1)).for_each(|rows| {
        for row in rows.chunks_mut(cols) {
            if let Some(b) = bias {
                row.iter_mut().zip(b).for_each(|(v, b)| *v += b);
            }
            match act {
                Act::None => {}
                Act::Gelu => row.iter_mut().for_each(|v| *v = gelu(*v)),
            }
        }
    });
}

pub fn gelu(x: f32) -> f32 {
    let z = (x * std::f32::consts::FRAC_1_SQRT_2).abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * z);
    let poly = t * (0.254_829_6 + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152_1 + t * 1.061_405_4))));
    let erf = 1.0 - poly * (-z * z).exp();
    0.5 * x * (1.0 + if x < 0.0 { -erf } else { erf })
}

pub struct Dense {
    w: Tensor,
    b: Option<Vec<f32>>,
    pub inp: usize,
    pub out: usize,
}

impl Dense {
    pub fn from_out_in(w: &[f32], out: usize, inp: usize, b: Option<Vec<f32>>, dev: &Device) -> Result<Self> {
        if Some(w.len()) != out.checked_mul(inp) || b.as_ref().is_some_and(|b| b.len() != out) {
            return Err(Error::Model(format!("dense layer: {} weights for {out} × {inp}", w.len())));
        }
        let mut t = vec![0f32; w.len()];
        for o in 0..out {
            for i in 0..inp {
                if let (Some(d), Some(s)) = (t.get_mut(i * out + o), w.get(o * inp + i)) {
                    *d = *s;
                }
            }
        }
        Self::from_in_out(t, inp, out, b, dev)
    }

    pub fn from_in_out(w: Vec<f32>, inp: usize, out: usize, b: Option<Vec<f32>>, dev: &Device) -> Result<Self> {
        if Some(w.len()) != out.checked_mul(inp) || b.as_ref().is_some_and(|b| b.len() != out) {
            return Err(Error::Model(format!("dense layer: {} weights for {inp} × {out}", w.len())));
        }
        Ok(Self { w: Tensor::from_vec(w, (inp, out), dev)?, b, inp, out })
    }

    pub fn forward(&self, x: &[f32], act: Act) -> Result<Vec<f32>> {
        let mut y = matmul(x, self.inp, &self.w)?;
        bias_act(&mut y, self.out, self.b.as_deref(), act);
        Ok(y)
    }
}

pub fn matmul(a: &[f32], k: usize, w: &Tensor) -> Result<Vec<f32>> {
    if k == 0 || !a.len().is_multiple_of(k) {
        return Err(Error::Model(format!("matrix of {} values with rows of {k}", a.len())));
    }
    let rows = a.len() / k;
    if rows == 0 {
        return Ok(Vec::new());
    }
    let t = Tensor::from_slice(a, (rows, k), w.device())?;
    Ok(t.matmul(w)?.flatten_all()?.to_vec1::<f32>()?)
}

/// Normalises each row of `x` (rows of `gamma.len()` values) in place. The scale and shift must have the row's length and
/// `x` must hold whole rows: a trailing partial row or a short shift is an error, not a silently different layer.
pub fn layer_norm(x: &mut [f32], gamma: &[f32], beta: &[f32], eps: f32) -> Result<()> {
    let c = gamma.len();
    if beta.len() != c || (c == 0 && !x.is_empty()) || (c > 0 && !x.len().is_multiple_of(c)) {
        return Err(Error::Model(format!("layer norm of {} values with a scale of {c} and a shift of {}", x.len(), beta.len())));
    }
    if c == 0 {
        return Ok(());
    }
    x.par_chunks_mut(c * 16).for_each(|rows| {
        for row in rows.chunks_mut(c) {
            let mean = row.iter().map(|v| f64::from(*v)).sum::<f64>() / c as f64;
            let var = row.iter().map(|v| (f64::from(*v) - mean).powi(2)).sum::<f64>() / c as f64;
            let inv = 1.0 / (var + f64::from(eps)).sqrt();
            for ((v, g), b) in row.iter_mut().zip(gamma).zip(beta) {
                *v = ((f64::from(*v) - mean) * inv) as f32 * g + b;
            }
        }
    });
    Ok(())
}

pub struct Params<'a> {
    pub weights: &'a crate::weights::Weights,
    pub dev: Device,
}

impl Params<'_> {
    pub fn has(&self, name: &str) -> bool {
        self.weights.contains(name)
    }

    fn shape_of(&self, name: &str) -> Result<&[usize]> {
        self.weights.shape(name).ok_or_else(|| Error::Model(format!("missing tensor `{name}`")))
    }

    /// The values of tensor `name`, which must have exactly the shape `shape`: a transposed or reshaped tensor of the
    /// right length is an error, and a wrong one is rejected from the header before its data is read.
    pub fn tensor(&self, name: &str, shape: &[usize]) -> Result<Vec<f32>> {
        let stored = self.shape_of(name)?;
        if stored != shape {
            return Err(Error::Model(format!("tensor `{name}` has shape {stored:?}, expected {shape:?}")));
        }
        Ok(self.weights.read(name)?.flatten_all()?.to_vec1::<f32>()?)
    }

    /// A one-dimensional tensor of `n` values.
    pub fn vec(&self, name: &str, n: usize) -> Result<Vec<f32>> {
        self.tensor(name, &[n])
    }

    pub fn linear(&self, name: &str) -> Result<Dense> {
        let wname = format!("{name}.weight");
        let &[out, inp] = self.shape_of(&wname)? else { return Err(Error::Model(format!("{name}: weight of shape {:?}", self.shape_of(&wname)?))) };
        let w = self.tensor(&wname, &[out, inp])?;
        let b = if self.has(&format!("{name}.bias")) { Some(self.vec(&format!("{name}.bias"), out)?) } else { None };
        Dense::from_out_in(&w, out, inp, b, &self.dev)
    }

    pub fn norm(&self, name: &str, n: usize) -> Result<(Vec<f32>, Vec<f32>)> {
        Ok((self.vec(&format!("{name}.weight"), n)?, self.vec(&format!("{name}.bias"), n)?))
    }
}

pub struct Profile {
    on: bool,
    what: &'static str,
    t: std::time::Instant,
}

impl Profile {
    pub fn new(what: &'static str) -> Self {
        Self { on: lcc_brand::env_is_set("PROFILE"), what, t: std::time::Instant::now() }
    }

    pub fn step(&mut self, stage: &str) {
        if self.on {
            eprintln!("{} {stage}: {:.1} ms", self.what, self.t.elapsed().as_secs_f64() * 1e3);
            self.t = std::time::Instant::now();
        }
    }
}

pub fn add_assign(a: &mut [f32], b: &[f32]) {
    a.par_chunks_mut(4096).zip(b.par_chunks(4096)).for_each(|(x, y)| x.iter_mut().zip(y).for_each(|(x, y)| *x += y));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sigmoid;
    use crate::weights::Weights;
    use std::collections::HashMap;

    /// The exact (erf) GELU the reference models use, from candle's own kernel.
    fn exact_gelu(xs: &[f32]) -> Vec<f32> {
        Tensor::from_slice(xs, xs.len(), &Device::Cpu).unwrap().gelu_erf().unwrap().to_vec1::<f32>().unwrap()
    }

    #[test]
    fn gelu_follows_the_exact_erf_gelu_on_both_sides_of_zero() {
        assert!((gelu(1.0) - 0.841_344_7).abs() < 1e-6);
        assert!(gelu(-10.0).abs() < 1e-6);
        let xs: Vec<f32> = (-120..=120).map(|i| i as f32 * 0.05).collect();
        for (x, want) in xs.iter().zip(exact_gelu(&xs)) {
            assert!((gelu(*x) - want).abs() < 2e-6, "gelu({x}) = {} vs {want}", gelu(*x));
        }
    }

    #[test]
    fn bias_then_gelu_is_applied_per_row_and_none_leaves_values_alone() {
        let cols = 3;
        let x: Vec<f32> = (0..7 * cols).map(|i| i as f32 * 0.4 - 4.0).collect();
        let bias = [0.5, -1.0, 2.0];

        let mut y = x.clone();
        bias_act(&mut y, cols, Some(&bias), Act::Gelu);
        let pre: Vec<f32> = x.iter().enumerate().map(|(i, v)| v + bias[i % cols]).collect();
        for (got, want) in y.iter().zip(exact_gelu(&pre)) {
            assert!((got - want).abs() < 2e-6, "{got} vs {want}");
        }

        let mut y = x.clone();
        bias_act(&mut y, cols, Some(&bias), Act::None);
        assert_eq!(y, pre);
        let mut y = x.clone();
        bias_act(&mut y, cols, None, Act::None);
        assert_eq!(y, x);
        let mut y = x.clone();
        bias_act(&mut y, 0, Some(&bias), Act::Gelu);
        assert_eq!(y, x, "zero columns is a no-op, not a division by zero");
    }

    #[test]
    fn layer_norm_uses_its_epsilon_and_rejects_ragged_input() {
        let mut x = vec![1.0, 2.0, 3.0, 4.0];
        layer_norm(&mut x, &[1.0, 1.0], &[0.0, 0.5], 1e-5).unwrap();
        assert!((x[0] + 1.0).abs() < 1e-3 && (x[1] - 1.5).abs() < 1e-3);

        // variance 2.5e-5 is comparable to the epsilon, so the epsilon decides the result
        for eps in [1e-5f32, 1e-4] {
            let mut x = vec![0.0, 0.01];
            layer_norm(&mut x, &[1.0, 1.0], &[0.0, 0.0], eps).unwrap();
            let want = (-0.005 / (2.5e-5 + f64::from(eps)).sqrt()) as f32;
            assert!((x[0] - want).abs() < 1e-4, "eps {eps}: {} vs {want}", x[0]);
        }

        let mut x = vec![1.0, 2.0, 3.0];
        assert!(layer_norm(&mut x, &[1.0, 1.0], &[0.0, 0.0], 1e-5).is_err(), "a trailing partial row");
        assert!(layer_norm(&mut [1.0, 2.0], &[1.0, 1.0], &[0.0], 1e-5).is_err(), "a short shift");
        assert!(layer_norm(&mut [1.0, 2.0], &[1.0, 1.0], &[0.0, 0.0, 0.0], 1e-5).is_err(), "a long shift");
        assert!(layer_norm(&mut [1.0], &[], &[], 1e-5).is_err());
        assert!(layer_norm(&mut [], &[], &[], 1e-5).is_ok());
        assert!(layer_norm(&mut [], &[1.0, 1.0], &[0.0, 0.0], 1e-5).is_ok());
    }

    #[test]
    fn dense_multiplies_adds_the_bias_and_rejects_bad_sizes() {
        let d = Dense::from_out_in(&[1.0, 2.0, 3.0, 4.0], 2, 2, Some(vec![10.0, 20.0]), &Device::Cpu).unwrap();
        assert_eq!(d.forward(&[1.0, 1.0], Act::None).unwrap(), vec![13.0, 27.0]);
        let g = d.forward(&[1.0, 1.0], Act::Gelu).unwrap();
        assert!((g[0] - 13.0).abs() < 1e-4 && (g[1] - 27.0).abs() < 1e-4);
        assert!(Dense::from_out_in(&[1.0], 2, 2, None, &Device::Cpu).is_err());
        assert!(d.forward(&[1.0, 1.0, 1.0], Act::None).is_err());
        let mut a = vec![1.0; 5];
        add_assign(&mut a, &[1.0; 5]);
        assert_eq!(a, vec![2.0; 5]);
        assert!((sigmoid(0.0) - 0.5).abs() < 1e-7);
    }

    fn params_file(name: &str, tensors: &[(&str, &[usize], f32)]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("lc-feat-{name}-{}.safetensors", std::process::id()));
        let map: HashMap<String, Tensor> = tensors
            .iter()
            .map(|(n, shape, fill)| {
                ((*n).to_string(), (Tensor::ones(*shape, candle_core::DType::F32, &Device::Cpu).unwrap() * f64::from(*fill)).unwrap())
            })
            .collect();
        candle_core::safetensors::save(&map, &path).unwrap();
        path
    }

    #[test]
    fn parameters_are_checked_by_shape_not_just_by_element_count() {
        let path = params_file(
            "shapes",
            &[
                ("m", &[2, 3], 1.0),
                ("v", &[6], 1.0),
                ("l.weight", &[2, 3], 1.0),
                ("l.bias", &[2], 0.5),
                ("bad.weight", &[2, 3], 1.0),
                ("bad.bias", &[3], 1.0),
            ],
        );
        let weights = Weights::open(&path).unwrap();
        let p = Params { weights: &weights, dev: Device::Cpu };
        assert_eq!(p.tensor("m", &[2, 3]).unwrap().len(), 6);
        assert!(p.tensor("m", &[3, 2]).is_err(), "a transposed tensor of the right length");
        assert!(p.tensor("m", &[6]).is_err(), "a matrix is not a vector");
        assert_eq!(p.vec("v", 6).unwrap().len(), 6);
        assert!(p.vec("m", 6).is_err(), "`vec` wants a one-dimensional tensor");
        assert!(p.vec("v", 5).is_err());
        assert!(p.vec("absent", 1).is_err());

        let l = p.linear("l").unwrap();
        assert_eq!((l.inp, l.out), (3, 2));
        assert_eq!(l.forward(&[1.0, 1.0, 1.0], Act::None).unwrap(), vec![3.5, 3.5]);
        assert!(p.linear("bad").is_err(), "a bias that is not `out` long");
        assert!(p.linear("v").is_err(), "no `.weight` suffix");
        assert!(p.norm("l", 2).is_err() && p.norm("v", 6).is_err());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn a_wrong_shape_is_rejected_before_the_data_is_read() {
        let path = crate::weights::tests::write("feat-header-first", r#"{"m":{"dtype":"F32","shape":[2,3],"data_offsets":[0,24]}}"#, 24);
        let weights = Weights::open(&path).unwrap();
        // cut the data off after opening: reading it would now fail with an I/O error instead
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(8).unwrap();
        let p = Params { weights: &weights, dev: Device::Cpu };
        assert!(p.tensor("m", &[2, 3]).is_err());
        let e = p.tensor("m", &[3, 2]).unwrap_err().to_string();
        assert!(e.contains("shape"), "{e}");
        let _ = std::fs::remove_file(path);
    }
}
