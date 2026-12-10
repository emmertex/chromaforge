use std::f32::consts::FRAC_1_SQRT_2;

use candle_core::cpu::erf::erf_f32;
use candle_core::{CpuStorage, CustomOp1, CustomOp2, CustomOp3, D, IndexOp, Layout, Shape, Tensor, bail};
use candle_nn::{ConvTranspose2d, Linear};
use rayon::prelude::*;

use crate::{Error, Result};

#[derive(Clone, Copy, Debug)]
pub struct Grid {
    pub b: usize,
    pub h: usize,
    pub w: usize,
    pub win: usize,
    pub heads: usize,
    pub head_dim: usize,
}

impl Grid {

    fn window(&self) -> (usize, usize) {
        if self.win == 0 { (self.h, self.w) } else { (self.win, self.win) }
    }

    fn per_image(&self) -> (usize, usize) {
        let (wh, ww) = self.window();
        (self.h / wh, self.w / ww)
    }

    fn windows(&self) -> usize {
        let (nh, nw) = self.per_image();
        self.b * nh * nw
    }

    fn tokens(&self) -> usize {
        let (wh, ww) = self.window();
        wh * ww
    }

    fn channels(&self) -> usize {
        self.heads * self.head_dim
    }

    fn check(&self) -> candle_core::Result<()> {
        let (wh, ww) = self.window();
        if wh == 0 || ww == 0 || !self.h.is_multiple_of(wh) || !self.w.is_multiple_of(ww) || !self.head_dim.is_multiple_of(2) {
            bail!("grid {self:?}: windows must tile the grid");
        }
        Ok(())
    }

    fn row(&self, win: usize, t: usize) -> usize {
        let (wh, ww) = self.window();
        let (nh, nw) = self.per_image();
        let (b, i) = (win / (nh * nw), win % (nh * nw));
        let (y, x) = (i / nw * wh + t / ww, i % nw * ww + t % ww);
        (b * self.h + y) * self.w + x
    }

    fn window_of(&self, row: usize) -> (usize, usize) {
        let (wh, ww) = self.window();
        let (nh, nw) = self.per_image();
        let (b, i) = (row / (self.h * self.w), row % (self.h * self.w));
        let (y, x) = (i / self.w, i % self.w);
        ((b * nh + y / wh) * nw + x / ww, y % wh * ww + x % ww)
    }
}

fn values<'a>(s: &'a CpuStorage, l: &Layout) -> candle_core::Result<&'a [f32]> {
    match (s, l.contiguous_offsets()) {
        (CpuStorage::F32(v), Some((start, end))) => match v.get(start..end) {
            Some(v) => Ok(v),
            None => bail!("layout outside its storage"),
        },
        _ => bail!("fused kernels take contiguous f32 tensors"),
    }
}

fn product(x: &Tensor, l: &Linear) -> Result<Tensor> {
    let k = x.dim(D::Minus1)?;
    Ok(x.reshape(((), k))?.matmul(&l.weight().t()?)?)
}

fn bias(l: &Linear) -> Result<&Tensor> {
    l.bias().ok_or_else(|| Error::Model("fused linear without a bias".into()))
}

pub fn linear_act(x: &Tensor, l: &Linear, gelu: bool) -> Result<Tensor> {
    Ok(product(x, l)?.apply_op2_no_bwd(bias(l)?, &BiasAct { gelu })?)
}

pub fn linear_add(x: &Tensor, l: &Linear, residual: &Tensor) -> Result<Tensor> {
    Ok(product(x, l)?.apply_op3_no_bwd(bias(l)?, &residual.contiguous()?, &BiasAdd)?)
}

pub fn heads(x: &Tensor, l: &Linear, grid: Grid, rope: Option<(&[f32], &[f32])>, scale: f32) -> Result<Tensor> {
    Ok(product(x, l)?.apply_op2_no_bwd(bias(l)?, &Heads { grid, rope, scale })?)
}

const SCORE_TILE: usize = 1 << 16;

pub fn sdpa(q: &Tensor, k: &Tensor, v: &Tensor, bias: Option<&Tensor>, scale: f64) -> Result<Tensor> {
    let (b, h, lq, _) = q.dims4()?;
    let (lk, dv) = (k.dim(2)?, v.dim(3)?);
    let bias = match bias {
        Some(t) => Some((t, t.dims4()?)),
        None => None,
    };
    let rows = (SCORE_TILE / lk.max(1)).clamp(1, lq.max(1));
    let tasks: Vec<(usize, usize, usize)> = (0..b * h).flat_map(|i| (0..lq).step_by(rows).map(move |r| (i / h, i % h, r))).collect();
    let out = tasks
        .par_iter()
        .map(|&(bi, hi, r)| -> Result<Tensor> {
            let n = rows.min(lq - r);
            let mut att = q.i((bi, hi))?.narrow(0, r, n)?.matmul(&k.i((bi, hi))?.t()?)?;
            if scale != 1.0 {
                att = (att * scale)?;
            }
            if let Some((t, (tb, th, tq, _))) = bias {
                let t = t.i((if tb == 1 { 0 } else { bi }, if th == 1 { 0 } else { hi }))?;
                att = att.broadcast_add(&if tq == 1 { t } else { t.narrow(0, r, n)? })?;
            }
            Ok(candle_nn::ops::softmax_last_dim(&att)?.matmul(&v.i((bi, hi))?)?)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Tensor::cat(&out, 0)?.reshape((b, h, lq, dv))?)
}

pub fn attention(q: &Tensor, k: &Tensor, v: &Tensor, grid: Grid) -> Result<Tensor> {
    Ok(sdpa(q, k, v, None, 1.0)?.apply_op1_no_bwd(&Merge { grid })?)
}

pub fn upsample2(x: &Tensor, ct: &ConvTranspose2d, gelu: bool) -> Result<Tensor> {
    let (b, cin, h, w) = x.dims4()?;
    let (wi, cout, kh, kw) = ct.weight().dims4()?;
    let c = ct.config();
    if b != 1 || wi != cin || (kh, kw, c.stride, c.padding, c.output_padding, c.dilation) != (2, 2, 2, 0, 0, 1) {
        return Err(Error::Model(format!("upsample2: {:?} with a {:?} kernel", x.dims(), ct.weight().dims())));
    }
    let y = x.reshape((cin, h * w))?.t()?.matmul(&ct.weight().reshape((cin, cout * 4))?)?;
    let bias = match ct.bias() {
        Some(b) => b.clone(),
        None => Tensor::zeros(cout, candle_core::DType::F32, x.device())?,
    };
    Ok(y.apply_op2_no_bwd(&bias, &Unpatch { h, w, gelu })?)
}

pub fn group_norm_relu(x: &Tensor, weight: &Tensor, bias: &Tensor, groups: usize, eps: f64) -> Result<Tensor> {
    Ok(x.contiguous()?.apply_op3_no_bwd(weight, bias, &GroupNormRelu { groups, eps })?)
}

pub fn box_bias(ey: &Tensor, ex: &Tensor) -> Result<Tensor> {
    Ok(ey.contiguous()?.apply_op2_no_bwd(&ex.contiguous()?, &BoxBias)?)
}

fn rows(x: &[f32], b: &[f32]) -> candle_core::Result<usize> {
    if b.is_empty() || !x.len().is_multiple_of(b.len()) {
        bail!("bias of {} for {} values", b.len(), x.len());
    }
    Ok(b.len())
}

struct BiasAct {
    gelu: bool,
}

impl CustomOp2 for BiasAct {
    fn name(&self) -> &'static str {
        if self.gelu { "bias-gelu-erf" } else { "bias-relu" }
    }

    fn cpu_fwd(&self, s1: &CpuStorage, l1: &Layout, s2: &CpuStorage, l2: &Layout) -> candle_core::Result<(CpuStorage, Shape)> {
        let (x, b) = (values(s1, l1)?, values(s2, l2)?);
        let n = rows(x, b)?;
        let mut out = vec![0f32; x.len()];
        out.par_chunks_mut(n).zip(x.par_chunks(n)).for_each(|(o, x)| {
            for ((o, x), b) in o.iter_mut().zip(x).zip(b) {
                let v = x + b;

                *o = if self.gelu { (erf_f32(v * FRAC_1_SQRT_2) + 1.) * 0.5 * v } else { v.max(0f32) };
            }
        });
        Ok((CpuStorage::F32(out), l1.shape().clone()))
    }
}

struct BiasAdd;

impl CustomOp3 for BiasAdd {
    fn name(&self) -> &'static str {
        "bias-residual-add"
    }

    fn cpu_fwd(
        &self,
        s1: &CpuStorage,
        l1: &Layout,
        s2: &CpuStorage,
        l2: &Layout,
        s3: &CpuStorage,
        l3: &Layout,
    ) -> candle_core::Result<(CpuStorage, Shape)> {
        let (x, b, r) = (values(s1, l1)?, values(s2, l2)?, values(s3, l3)?);
        let n = rows(x, b)?;
        if r.len() != x.len() {
            bail!("residual of {} for {} values", r.len(), x.len());
        }
        let mut out = vec![0f32; x.len()];
        out.par_chunks_mut(n).zip(x.par_chunks(n)).zip(r.par_chunks(n)).for_each(|((o, x), r)| {
            for (((o, x), b), r) in o.iter_mut().zip(x).zip(b).zip(r) {
                *o = r + (x + b);
            }
        });
        Ok((CpuStorage::F32(out), l3.shape().clone()))
    }
}

struct Heads<'a> {
    grid: Grid,
    rope: Option<(&'a [f32], &'a [f32])>,
    scale: f32,
}

impl CustomOp2 for Heads<'_> {
    fn name(&self) -> &'static str {
        "split-heads-rope"
    }

    fn cpu_fwd(&self, s1: &CpuStorage, l1: &Layout, s2: &CpuStorage, l2: &Layout) -> candle_core::Result<(CpuStorage, Shape)> {
        let g = self.grid;
        g.check()?;
        let (x, bias) = (values(s1, l1)?, values(s2, l2)?);
        let (c, d, n) = (g.channels(), g.head_dim, g.tokens());
        if bias.len() != c || x.len() != g.b * g.h * g.w * c {
            bail!("heads: {} values with a bias of {} for {g:?}", x.len(), bias.len());
        }
        if let Some((cos, sin)) = self.rope
            && (cos.len() != n * d || sin.len() != n * d)
        {
            bail!("rotary tables of {} and {} for {n} tokens", cos.len(), sin.len());
        }
        let mut out = vec![0f32; x.len()];
        out.par_chunks_mut(n * d).enumerate().for_each(|(i, o)| {
            let (win, head) = (i / g.heads, i % g.heads);
            let bias = &bias[head * d..][..d];
            for (t, o) in o.chunks_exact_mut(d).enumerate() {
                let x = &x[g.row(win, t) * c + head * d..][..d];
                for ((o, x), b) in o.iter_mut().zip(x).zip(bias) {
                    *o = x + b;
                }
                if let Some((cos, sin)) = self.rope {

                    let (cos, sin) = (&cos[t * d..][..d], &sin[t * d..][..d]);
                    for ((o, cos), sin) in o.as_chunks_mut::<2>().0.iter_mut().zip(cos.as_chunks::<2>().0).zip(sin.as_chunks::<2>().0) {
                        let [a, b] = *o;
                        *o = [a * cos[0] + -b * sin[0], b * cos[1] + a * sin[1]];
                    }
                }
                for o in o.iter_mut() {
                    *o *= self.scale;
                }
            }
        });
        let shape = Shape::from((g.windows(), g.heads, n, d));
        Ok((CpuStorage::F32(out), shape))
    }
}

struct GroupNormRelu {
    groups: usize,
    eps: f64,
}

impl CustomOp3 for GroupNormRelu {
    fn name(&self) -> &'static str {
        "group-norm-relu"
    }

    fn cpu_fwd(
        &self,
        s1: &CpuStorage,
        l1: &Layout,
        s2: &CpuStorage,
        l2: &Layout,
        s3: &CpuStorage,
        l3: &Layout,
    ) -> candle_core::Result<(CpuStorage, Shape)> {
        let (x, w, b) = (values(s1, l1)?, values(s2, l2)?, values(s3, l3)?);
        let dims = l1.shape().dims();
        let (batch, c) = match dims {
            [batch, c, _, ..] => (*batch, *c),
            _ => bail!("group norm of {dims:?}"),
        };
        if c == 0 || self.groups == 0 || !c.is_multiple_of(self.groups) || w.len() != c || b.len() != c || x.is_empty() {
            bail!("group norm: {dims:?} in {} groups, {} weights", self.groups, w.len());
        }
        let hw = x.len() / (batch * c);
        let per = c / self.groups * hw;

        let n = (1.0 / per as f64) as f32;
        let stats: Vec<(f32, f32)> = x
            .par_chunks(per)
            .map(|g| {
                let mean = g.iter().fold(0f32, |s, v| s + v) * n;
                let var = g.iter().fold(0f32, |s, v| s + (v - mean) * (v - mean)) * n;
                (mean, (var + self.eps as f32).sqrt())
            })
            .collect();
        let mut out = vec![0f32; x.len()];
        out.par_chunks_mut(hw).zip(x.par_chunks(hw)).enumerate().for_each(|(row, (o, x))| {
            let ch = row % c;
            let (mean, sd) = stats[row / c * self.groups + ch / (c / self.groups)];
            for (o, x) in o.iter_mut().zip(x) {
                *o = ((x - mean) / sd * w[ch] + b[ch]).max(0f32);
            }
        });
        Ok((CpuStorage::F32(out), l1.shape().clone()))
    }
}

struct Unpatch {
    h: usize,
    w: usize,
    gelu: bool,
}

impl CustomOp2 for Unpatch {
    fn name(&self) -> &'static str {
        "unpatch-2x2"
    }

    fn cpu_fwd(&self, s1: &CpuStorage, l1: &Layout, s2: &CpuStorage, l2: &Layout) -> candle_core::Result<(CpuStorage, Shape)> {
        let (y, bias) = (values(s1, l1)?, values(s2, l2)?);
        let (h, w, cout) = (self.h, self.w, bias.len());
        if y.len() != h * w * cout * 4 {
            bail!("unpatch: {} values for {h} × {w} × {cout} × 4", y.len());
        }
        let mut out = vec![0f32; y.len()];

        out.par_chunks_mut(2 * w).enumerate().for_each(|(row, o)| {
            let (c, r, i) = (row / (2 * h), row % (2 * h) / 2, row % 2);
            for (x, o) in o.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let p = &y[(r * w + x) * cout * 4 + c * 4 + i * 2..][..2];
                for (o, p) in o.iter_mut().zip(p) {
                    let v = p + bias[c];
                    *o = if self.gelu { (erf_f32(v * FRAC_1_SQRT_2) + 1.) * 0.5 * v } else { v };
                }
            }
        });
        Ok((CpuStorage::F32(out), Shape::from((1, cout, 2 * h, 2 * w))))
    }
}

struct BoxBias;

impl CustomOp2 for BoxBias {
    fn name(&self) -> &'static str {
        "box-relative-position-bias"
    }

    fn cpu_fwd(&self, s1: &CpuStorage, l1: &Layout, s2: &CpuStorage, l2: &Layout) -> candle_core::Result<(CpuStorage, Shape)> {
        let (ey, ex) = (values(s1, l1)?, values(s2, l2)?);
        let (q, side, heads) = l1.shape().dims3()?;
        if l2.shape() != l1.shape() {
            bail!("box bias terms {:?} and {:?}", l1.shape(), l2.shape());
        }
        let n = side * side;
        let mut out = vec![0f32; heads * (q + 1) * n];

        out.par_chunks_mut(n).enumerate().filter(|(i, _)| i % (q + 1) != 0).for_each(|(i, o)| {
            let (h, q) = (i / (q + 1), i % (q + 1) - 1);
            for (y, o) in o.chunks_exact_mut(side).enumerate() {
                let ey = ey[(q * side + y) * heads + h];
                for (x, o) in o.iter_mut().enumerate() {
                    *o = ey + ex[(q * side + x) * heads + h];
                }
            }
        });
        Ok((CpuStorage::F32(out), Shape::from((1, heads, q + 1, n))))
    }
}

struct Merge {
    grid: Grid,
}

impl CustomOp1 for Merge {
    fn name(&self) -> &'static str {
        "merge-heads"
    }

    fn cpu_fwd(&self, s: &CpuStorage, l: &Layout) -> candle_core::Result<(CpuStorage, Shape)> {
        let g = self.grid;
        g.check()?;
        let x = values(s, l)?;
        let (c, d, n) = (g.channels(), g.head_dim, g.tokens());
        if x.len() != g.windows() * g.heads * n * d {
            bail!("merge: {} values for {g:?}", x.len());
        }
        let mut out = vec![0f32; x.len()];
        out.par_chunks_mut(c).enumerate().for_each(|(row, o)| {
            let (win, t) = g.window_of(row);
            for (head, o) in o.chunks_exact_mut(d).enumerate() {
                o.copy_from_slice(&x[((win * g.heads + head) * n + t) * d..][..d]);
            }
        });
        Ok((CpuStorage::F32(out), Shape::from((g.b, g.h, g.w, c))))
    }
}

#[cfg(test)]
mod tests {
    use candle_core::Device;
    use candle_nn::{ConvTranspose2dConfig, Module};

    use super::*;

    fn randn(shape: &[usize]) -> Tensor {
        Tensor::randn(0f32, 1.0, shape, &Device::Cpu).unwrap()
    }

    fn close(name: &str, got: &Tensor, want: &Tensor) {
        assert_eq!(got.dims(), want.dims(), "{name}: shape");
        let (got, want): (Vec<f32>, Vec<f32>) = (got.flatten_all().unwrap().to_vec1().unwrap(), want.flatten_all().unwrap().to_vec1().unwrap());
        let scale = want.iter().fold(1e-6f32, |m, v| m.max(v.abs()));
        let err = got.iter().zip(&want).fold(0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(err <= 1e-5 * scale, "{name}: max error {err} (scale {scale})");
    }

    #[test]
    fn sdpa_matches_the_tensor_ops() {

        let (q, k, v) = (randn(&[2, 3, 150, 8]), randn(&[2, 3, 1000, 8]), randn(&[2, 3, 1000, 5]));
        let biases =
            [None, Some(randn(&[1, 1, 1, 1000])), Some(randn(&[1, 3, 150, 1000])), Some(randn(&[2, 1, 150, 1000])), Some(randn(&[2, 3, 1, 1000]))];
        for (i, bias) in biases.iter().enumerate() {
            for scale in [0.35, 1.0] {
                let got = sdpa(&q, &k, &v, bias.as_ref(), scale).unwrap();
                let want = crate::nn::sdpa_tensors(&q, &k, &v, bias.as_ref(), scale).unwrap();
                close(&format!("bias {i}, scale {scale}"), &got, &want);
            }
        }
    }

    #[test]
    fn fused_linears_match_the_tensor_ops() {
        let x = randn(&[3, 5, 7]);
        let l = Linear::new(randn(&[6, 7]), Some(randn(&[6])));
        let y = l.forward(&x).unwrap().reshape((15, 6)).unwrap();
        close("gelu", &linear_act(&x, &l, true).unwrap(), &y.gelu_erf().unwrap());
        close("relu", &linear_act(&x, &l, false).unwrap(), &y.relu().unwrap());
        let r = randn(&[3, 5, 6]);
        close("residual", &linear_add(&x, &l, &r).unwrap(), &(&r + l.forward(&x).unwrap()).unwrap());
        assert!(linear_act(&x, &Linear::new(randn(&[6, 7]), None), true).is_err());
    }

    #[test]
    fn box_bias_matches_the_tensor_ops() {
        let (ey, ex) = (randn(&[4, 5, 3]), randn(&[4, 5, 3]));
        let want = ey.unsqueeze(2).unwrap().broadcast_add(&ex.unsqueeze(1).unwrap()).unwrap();
        let want = want.reshape((4, 25, 3)).unwrap().permute((2, 0, 1)).unwrap().pad_with_zeros(1, 1, 0).unwrap().unsqueeze(0).unwrap();
        close("box bias", &box_bias(&ey, &ex).unwrap(), &want);
    }

    #[test]
    fn upsampling_matches_the_transposed_convolution() {
        let x = randn(&[1, 6, 3, 4]);
        let cfg = ConvTranspose2dConfig { stride: 2, ..Default::default() };
        let ct = ConvTranspose2d::new(randn(&[6, 5, 2, 2]), Some(randn(&[5])), cfg);
        let want = ct.forward(&x).unwrap();
        close("upsample", &upsample2(&x, &ct, false).unwrap(), &want);
        close("upsample + gelu", &upsample2(&x, &ct, true).unwrap(), &want.gelu_erf().unwrap());
        let other = ConvTranspose2d::new(randn(&[6, 5, 2, 2]), None, ConvTranspose2dConfig::default());
        assert!(upsample2(&x, &other, false).is_err());
    }

    #[test]
    fn group_norm_matches_candle() {
        let x = randn(&[2, 6, 4, 5]);
        let (w, b) = (randn(&[6]), randn(&[6]));
        let want = candle_nn::GroupNorm::new(w.clone(), b.clone(), 6, 3, 1e-5).unwrap().forward(&x).unwrap().relu().unwrap();
        close("group norm", &group_norm_relu(&x, &w, &b, 3, 1e-5).unwrap(), &want);
        assert!(group_norm_relu(&x, &w, &b, 4, 1e-5).is_err());
    }

    #[test]
    fn window_indexing_round_trips() {
        for win in [0, 3] {
            let g = Grid { b: 2, h: 6, w: 9, win, heads: 1, head_dim: 2 };
            g.check().unwrap();
            let mut seen = vec![false; g.b * g.h * g.w];
            for w in 0..g.windows() {
                for t in 0..g.tokens() {
                    let row = g.row(w, t);
                    assert_eq!(g.window_of(row), (w, t));
                    seen[row] = true;
                }
            }
            assert!(seen.iter().all(|s| *s));
        }
        assert!(Grid { b: 1, h: 6, w: 9, win: 4, heads: 1, head_dim: 2 }.check().is_err());
    }
}
