//! Modified work (Apache License 2.0, §4(b)): ported by the project contributors in 2026 from
//! the Python/PyTorch SAM 3 code of Hugging Face Transformers (`models/sam3/modeling_sam3.py`, `models/sam3_tracker`), Copyright The HuggingFace

use candle_core::{D, DType, Device, Module, Tensor};
use candle_nn::{LayerNorm, Linear, VarBuilder};

use crate::{Result, cpu};

pub const TORCH_LN_EPS: f64 = 1e-5;

pub fn ln(d: usize, eps: f64, vb: VarBuilder) -> Result<LayerNorm> {
    Ok(candle_nn::layer_norm(d, eps, vb)?)
}

pub fn linear(i: usize, o: usize, vb: VarBuilder) -> Result<Linear> {
    Ok(candle_nn::linear(i, o, vb)?)
}

const SCORE_BLOCK: usize = 64 << 20;

pub fn sdpa(q: &Tensor, k: &Tensor, v: &Tensor, bias: Option<&Tensor>, scale: f64) -> Result<Tensor> {
    if q.device().is_cpu() && bias.is_none_or(|t| t.rank() == 4) {
        return cpu::sdpa(q, k, v, bias, scale);
    }
    sdpa_tensors(q, k, v, bias, scale)
}

pub fn sdpa_tensors(q: &Tensor, k: &Tensor, v: &Tensor, bias: Option<&Tensor>, scale: f64) -> Result<Tensor> {
    sdpa_in_blocks(q, k, v, bias, scale, SCORE_BLOCK)
}

/// `sdpa_tensors` with heads handled in groups whose score matrices hold at most `block` values (at least one head per group).
fn sdpa_in_blocks(q: &Tensor, k: &Tensor, v: &Tensor, bias: Option<&Tensor>, scale: f64, block: usize) -> Result<Tensor> {
    let (b, h, lq, _) = q.dims4()?;
    let lk = k.dim(2)?;
    let per_head = b.saturating_mul(lq).saturating_mul(lk).max(1);
    let group = (block / per_head).clamp(1, h);
    let bias_heads = match bias {
        Some(t) => t.dim(1)?,
        None => 1,
    };
    let mut outs = Vec::with_capacity(h.div_ceil(group));
    let mut start = 0;
    while start < h {
        let n = group.min(h - start);
        // a slice of heads of a batch larger than one is strided, which the matmul refuses
        let qs = q.narrow(1, start, n)?.contiguous()?;
        let ks = k.narrow(1, start, n)?.contiguous()?;
        let vs = v.narrow(1, start, n)?.contiguous()?;
        let mut att = (qs.matmul(&ks.t()?)? * scale)?;
        if let Some(bias) = bias {
            let bs = if bias_heads > 1 { bias.narrow(1, start, n)? } else { bias.clone() };
            att = att.broadcast_add(&bs)?;
        }
        let att = candle_nn::ops::softmax_last_dim(&att)?;
        outs.push(att.matmul(&vs)?);
        start += n;
    }
    Ok(Tensor::cat(&outs, 1)?)
}

/// Refuses a checkpoint that holds more repeated blocks than the code builds: `vb.pp("{prefix}.{count}")` must not hold `probe`.
/// Without it a deeper model loads, runs its first `count` blocks and returns plausible but wrong output.
pub fn expect_blocks(vb: &VarBuilder, prefix: &str, count: usize, probe: &str, what: &str) -> Result<()> {
    if vb.pp(format!("{prefix}.{count}")).contains_tensor(probe) {
        return Err(crate::Error::Message(format!("{what}: the checkpoint has more than the {count} blocks of {prefix} this build supports")));
    }
    Ok(())
}

pub struct Attention {
    q: Linear,
    k: Linear,
    v: Linear,
    o: Linear,
    heads: usize,
    head_dim: usize,
}

impl Attention {
    pub fn new(hidden: usize, internal: usize, heads: usize, vb: VarBuilder) -> Result<Self> {
        Self::named(hidden, internal, heads, "o_proj", vb)
    }

    pub fn named(hidden: usize, internal: usize, heads: usize, out: &str, vb: VarBuilder) -> Result<Self> {
        Ok(Self {
            q: linear(hidden, internal, vb.pp("q_proj"))?,
            k: linear(hidden, internal, vb.pp("k_proj"))?,
            v: linear(hidden, internal, vb.pp("v_proj"))?,
            o: linear(internal, hidden, vb.pp(out))?,
            heads,
            head_dim: internal / heads,
        })
    }

    fn split(&self, x: &Tensor) -> Result<Tensor> {
        let (b, l, _) = x.dims3()?;
        Ok(x.reshape((b, l, self.heads, self.head_dim))?.transpose(1, 2)?.contiguous()?)
    }

    pub fn qkv(&self, x: &Tensor) -> Result<(Tensor, Tensor, Tensor)> {
        Ok((self.q.forward(x)?, self.k.forward(x)?, self.v.forward(x)?))
    }

    pub fn out(&self, x: &Tensor) -> Result<Tensor> {
        Ok(self.o.forward(x)?)
    }

    pub fn projections(&self) -> [&Linear; 4] {
        [&self.q, &self.k, &self.v, &self.o]
    }

    pub fn forward(&self, q: &Tensor, k: &Tensor, v: &Tensor, bias: Option<&Tensor>) -> Result<Tensor> {
        let (b, lq, _) = q.dims3()?;
        let q = self.split(&self.q.forward(q)?)?;
        let k = self.split(&self.k.forward(k)?)?;
        let v = self.split(&self.v.forward(v)?)?;
        let o = sdpa(&q, &k, &v, bias, (self.head_dim as f64).powf(-0.5))?;
        let o = o.transpose(1, 2)?.reshape((b, lq, self.heads * self.head_dim))?;
        Ok(self.o.forward(&o)?)
    }
}

pub fn padding_bias(valid: &[bool], device: &Device) -> Result<Tensor> {
    let v: Vec<f32> = valid.iter().map(|&ok| if ok { 0.0 } else { f32::MIN }).collect();
    Ok(Tensor::from_vec(v, (1, 1, 1, valid.len()), device)?)
}

pub struct Mlp {
    fc1: Linear,
    fc2: Linear,
    gelu: bool,
}

impl Mlp {
    pub fn new(hidden: usize, inter: usize, gelu: bool, vb: VarBuilder) -> Result<Self> {
        Ok(Self { fc1: linear(hidden, inter, vb.pp("fc1"))?, fc2: linear(inter, hidden, vb.pp("fc2"))?, gelu })
    }

    pub fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let x = self.fc1.forward(x)?;
        let x = if self.gelu { x.gelu_erf()? } else { x.relu()? };
        Ok(self.fc2.forward(&x)?)
    }

    pub fn forward_add(&self, x: &Tensor, residual: &Tensor) -> Result<Tensor> {
        if !x.device().is_cpu() {
            return Ok((residual + self.forward(x)?)?);
        }
        cpu::linear_add(&cpu::linear_act(x, &self.fc1, self.gelu)?, &self.fc2, residual)
    }
}

pub struct DecoderMlp {
    layers: Vec<Linear>,
}

impl DecoderMlp {
    pub fn new(input: usize, hidden: usize, output: usize, n: usize, vb: VarBuilder) -> Result<Self> {
        let mut layers = Vec::with_capacity(n);
        for i in 0..n {
            let (a, b) = (if i == 0 { input } else { hidden }, if i + 1 == n { output } else { hidden });
            layers.push(linear(a, b, vb.pp(format!("layer{}", i + 1)))?);
        }
        Ok(Self { layers })
    }

    pub fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let mut x = x.clone();
        for (i, l) in self.layers.iter().enumerate() {
            x = l.forward(&x)?;
            if i + 1 < self.layers.len() {
                x = x.relu()?;
            }
        }
        Ok(x)
    }
}

pub struct FeedForward {
    proj_in: Linear,
    layers: Vec<Linear>,
    proj_out: Linear,
    sigmoid: bool,
}

impl FeedForward {
    pub fn new(input: usize, hidden: usize, output: usize, n: usize, sigmoid: bool, vb: VarBuilder) -> Result<Self> {
        let mut layers = Vec::new();
        for i in 0..n.saturating_sub(2) {
            layers.push(linear(hidden, hidden, vb.pp(format!("layers.{i}")))?);
        }
        Ok(Self { proj_in: linear(input, hidden, vb.pp("proj_in"))?, layers, proj_out: linear(hidden, output, vb.pp("proj_out"))?, sigmoid })
    }

    pub fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let mut x = self.proj_in.forward(x)?.relu()?;
        for l in &self.layers {
            x = l.forward(&x)?.relu()?;
        }
        let x = self.proj_out.forward(&x)?;
        Ok(if self.sigmoid { candle_nn::ops::sigmoid(&x)? } else { x })
    }
}

pub struct GroupNormRelu {
    norm: candle_nn::GroupNorm,
    weight: Tensor,
    bias: Tensor,
    groups: usize,
    eps: f64,
}

impl GroupNormRelu {
    pub fn new(groups: usize, channels: usize, eps: f64, vb: VarBuilder) -> Result<Self> {
        let (weight, bias) = (vb.get(channels, "weight")?, vb.get(channels, "bias")?);
        let norm = candle_nn::GroupNorm::new(weight.clone(), bias.clone(), channels, groups, eps)?;
        Ok(Self { norm, weight, bias, groups, eps })
    }

    pub fn forward(&self, x: &Tensor) -> Result<Tensor> {
        if x.device().is_cpu() {
            return cpu::group_norm_relu(x, &self.weight, &self.bias, self.groups, self.eps);
        }
        Ok(self.norm.forward(x)?.relu()?)
    }
}

pub fn ln_channels(x: &Tensor, norm: &LayerNorm) -> Result<Tensor> {
    let x = x.permute((0, 2, 3, 1))?;
    Ok(norm.forward(&x)?.permute((0, 3, 1, 2))?.contiguous()?)
}

pub fn sine_grid(h: usize, w: usize, feats: usize, device: &Device) -> Result<Tensor> {
    let scale = 2.0 * std::f64::consts::PI;
    let dim_t: Vec<f64> = (0..feats).map(|i| 10000f64.powf(2.0 * (i / 2) as f64 / feats as f64)).collect();
    let mut out = vec![0f32; 2 * feats * h * w];
    for y in 0..h {
        let ye = (y + 1) as f64 / (h as f64 + 1e-6) * scale;
        for x in 0..w {
            let xe = (x + 1) as f64 / (w as f64 + 1e-6) * scale;
            for (i, d) in dim_t.iter().enumerate() {
                let (py, px) = (ye / d, xe / d);
                let (vy, vx) = if i % 2 == 0 { (py.sin(), px.sin()) } else { (py.cos(), px.cos()) };
                if let Some(v) = out.get_mut((i * h + y) * w + x) {
                    *v = vy as f32;
                }
                if let Some(v) = out.get_mut(((feats + i) * h + y) * w + x) {
                    *v = vx as f32;
                }
            }
        }
    }
    Ok(Tensor::from_vec(out, (1, 2 * feats, h, w), device)?)
}

pub fn inverse_sigmoid(x: &Tensor) -> Result<Tensor> {
    let x = x.clamp(0f32, 1f32)?;
    let x1 = x.clamp(1e-3f32, f32::MAX)?;
    let x2 = (1.0 - &x)?.clamp(1e-3f32, f32::MAX)?;
    Ok((x1 / x2)?.log()?)
}

pub fn cxcywh_to_xyxy(b: &Tensor) -> Result<Tensor> {
    let cx = b.narrow(D::Minus1, 0, 1)?;
    let cy = b.narrow(D::Minus1, 1, 1)?;
    let w = (b.narrow(D::Minus1, 2, 1)? * 0.5)?;
    let h = (b.narrow(D::Minus1, 3, 1)? * 0.5)?;
    Ok(Tensor::cat(&[(&cx - &w)?, (&cy - &h)?, (&cx + &w)?, (&cy + &h)?], D::Minus1)?)
}

pub fn to_vec(t: &Tensor) -> Result<Vec<f32>> {
    Ok(t.to_dtype(DType::F32)?.flatten_all()?.to_vec1::<f32>()?)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn randn(shape: &[usize]) -> Tensor {
        Tensor::randn(0f32, 1.0, shape, &Device::Cpu).unwrap()
    }

    fn worst(a: &Tensor, b: &Tensor) -> f32 {
        let (a, b) = (to_vec(&a.to_device(&Device::Cpu).unwrap()).unwrap(), to_vec(&b.to_device(&Device::Cpu).unwrap()).unwrap());
        assert_eq!(a.len(), b.len());
        a.iter().zip(&b).fold(0f32, |m, (x, y)| m.max((x - y).abs()))
    }

    #[test]
    fn head_groups_give_the_same_attention_as_one_group() {
        let (q, k, v) = (randn(&[2, 5, 7, 4]), randn(&[2, 5, 9, 4]), randn(&[2, 5, 9, 3]));
        let per_head = 2 * 7 * 9;
        let biases = [None, Some(randn(&[1, 1, 1, 9])), Some(randn(&[1, 5, 7, 9])), Some(randn(&[2, 1, 7, 9])), Some(randn(&[2, 5, 1, 9]))];
        for (i, bias) in biases.iter().enumerate() {
            let whole = sdpa_in_blocks(&q, &k, &v, bias.as_ref(), 0.4, usize::MAX).unwrap();
            let cpu = cpu::sdpa(&q, &k, &v, bias.as_ref(), 0.4).unwrap();
            assert!(worst(&whole, &cpu) < 1e-5, "bias {i}: the one-group path agrees with the CPU kernel");
            // 5 heads in groups of 2, 2, 1 (the remainder group), then one head at a time, then below one head's size
            for block in [per_head * 2, per_head * 2 + per_head - 1, per_head, 0, 1] {
                let got = sdpa_in_blocks(&q, &k, &v, bias.as_ref(), 0.4, block).unwrap();
                assert_eq!(got.dims(), whole.dims());
                assert!(worst(&got, &whole) < 1e-5, "bias {i}, block {block}: {}", worst(&got, &whole));
            }
        }
        assert!(sdpa_in_blocks(&q, &k, &v, Some(&randn(&[1, 3, 7, 9])), 0.4, per_head * 2).is_err(), "a bias with the wrong head count is an error");
    }

    #[test]
    fn the_device_path_matches_the_cpu_kernels() {
        let device = crate::best_device();
        if device.is_cpu() {
            lcc_testkit::skip!(Gpu, "no GPU device to compare against the CPU kernels");
            return;
        }
        let (q, k, v) = (randn(&[1, 4, 70, 8]), randn(&[1, 4, 90, 8]), randn(&[1, 4, 90, 8]));
        let bias = randn(&[1, 4, 70, 90]);
        let want = cpu::sdpa(&q, &k, &v, Some(&bias), 0.35).unwrap();
        let on = |t: &Tensor| t.to_device(&device).unwrap();
        let got = sdpa(&on(&q), &on(&k), &on(&v), Some(&on(&bias)), 0.35).unwrap();
        assert!(worst(&got, &want) < 2e-3, "sdpa: {}", worst(&got, &want));

        let mut t = HashMap::new();
        for (name, shape) in [("fc1.weight", vec![32, 8]), ("fc1.bias", vec![32]), ("fc2.weight", vec![8, 32]), ("fc2.bias", vec![8])] {
            t.insert(name.to_string(), randn(&shape));
        }
        let mlp = |d: &Device| Mlp::new(8, 32, true, VarBuilder::from_tensors(t.clone(), DType::F32, d)).unwrap();
        let (x, r) = (randn(&[2, 5, 8]), randn(&[2, 5, 8]));
        let want = mlp(&Device::Cpu).forward_add(&x, &r).unwrap();
        let got = mlp(&device).forward_add(&on(&x), &on(&r)).unwrap();
        assert!(worst(&got, &want) < 2e-3, "mlp: {}", worst(&got, &want));
    }

    #[test]
    fn a_deeper_checkpoint_than_the_code_is_refused() {
        let mut t = HashMap::new();
        for i in 0..3 {
            t.insert(format!("layers.{i}.norm.weight"), randn(&[2]));
        }
        let vb = VarBuilder::from_tensors(t, DType::F32, &Device::Cpu);
        assert!(expect_blocks(&vb, "layers", 3, "norm.weight", "test").is_ok(), "exactly the blocks the code builds");
        let e = expect_blocks(&vb, "layers", 2, "norm.weight", "test").unwrap_err().to_string();
        assert!(e.contains("more than the 2 blocks"), "{e}");
        assert!(expect_blocks(&vb, "layers", 4, "norm.weight", "test").is_ok(), "a shallower checkpoint fails later, at the missing tensor");
    }
}
