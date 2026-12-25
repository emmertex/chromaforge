//! Modified work (Apache License 2.0, §4(b)): ported by the project contributors in 2026 from

//! `models/eomt/modeling_eomt.py`), Copyright The HuggingFace Team, Meta Platforms, Inc. and the

use std::path::Path;
use std::sync::Arc;

use candle_core::{DType, Device, Module, Tensor};
use candle_nn::{LayerNorm, Linear, VarBuilder};

use rayon::prelude::*;

use crate::nn::ln;
use crate::weights::{Backend, Weights};
use crate::{Error, Result, WEIGHTS_FILE};

/// Largest `config.json` accepted (real ones are a few KB).
const MAX_CONFIG_BYTES: u64 = 4 << 20;

/// The model folder's `config.json`, or why it could not be used (not a plain file, too large, not JSON).
pub fn load_config(dir: &Path) -> Result<serde_json::Value> {
    let path = dir.join("config.json");
    let bytes = crate::plain_file::read_capped(&path, MAX_CONFIG_BYTES)?;
    serde_json::from_slice(&bytes).map_err(|e| Error::Model(format!("{}: {e}", path.display())))
}

pub fn read_config(dir: &Path) -> Option<serde_json::Value> {
    load_config(dir).ok()
}

pub fn is_model_dir(dir: &Path, model_type: &str) -> bool {
    dir.join(WEIGHTS_FILE).is_file() && read_config(dir).is_some_and(|c| c.get("model_type").and_then(|t| t.as_str()) == Some(model_type))
}

pub fn open_checkpoint<'a>(dir: &Path, what: &str, model_type: &str, device: &Device) -> Result<(VarBuilder<'a>, serde_json::Value)> {
    let missing = || Error::Message(format!("{what} model files not found in {} (expected model.safetensors and config.json)", dir.display()));
    if !dir.join(WEIGHTS_FILE).is_file() {
        return Err(missing());
    }
    if !dir.join("config.json").exists() {
        return Err(missing());
    }
    let config = named(what, load_config(dir))?;
    let found = config.get("model_type").and_then(|t| t.as_str()).unwrap_or("?");
    if found != model_type {
        return Err(Error::Message(format!("{} holds a `{found}` model, not {what} (`{model_type}`)", dir.display())));
    }
    let weights: Arc<Weights> = Weights::open(&dir.join(WEIGHTS_FILE)).map_err(|e| match e {
        Error::Model(m) => Error::Message(format!("{what} model: {m}")),
        other => other,
    })?;
    Ok((VarBuilder::from_backend(Box::new(Backend(weights)), DType::F32, device.clone()), config))
}

pub fn config_usize(config: &serde_json::Value, path: &[&str], what: &str) -> Result<usize> {
    let mut v = config;
    for p in path {
        v = v.get(p).ok_or_else(|| Error::Message(format!("{what} config.json: `{}` missing", path.join("."))))?;
    }
    v.as_u64().and_then(|n| usize::try_from(n).ok()).ok_or_else(|| Error::Message(format!("{what} config.json: `{}` is not a count", path.join("."))))
}

pub fn named<T>(what: &str, r: Result<T>) -> Result<T> {
    r.map_err(|e| match e {
        Error::Candle(c) => Error::Message(format!("{what} model: unexpected weights ({c})")),
        Error::Model(m) => Error::Message(format!("{what} model: {m}")),
        other => other,
    })
}

pub struct AttnNames {
    pub q: &'static str,
    pub k: &'static str,
    pub v: &'static str,
    pub o: &'static str,
}

pub const EOMT_ATTN: AttnNames = AttnNames { q: "attention.q_proj", k: "attention.k_proj", v: "attention.v_proj", o: "attention.out_proj" };

pub const DINOV2_ATTN: AttnNames =
    AttnNames { q: "attention.attention.query", k: "attention.attention.key", v: "attention.attention.value", o: "attention.output.dense" };

fn scaled_linear(i: usize, o: usize, scale: &Tensor, vb: VarBuilder) -> Result<Linear> {
    let w = vb.get((o, i), "weight")?.broadcast_mul(&scale.reshape((o, 1))?)?;
    let b = vb.get(o, "bias")?.mul(scale)?;
    Ok(Linear::new(w, Some(b)))
}

pub struct Block {
    norm1: LayerNorm,

    qkv: Linear,
    o: Linear,
    norm2: LayerNorm,
    fc1: Linear,
    fc2: Linear,
    heads: usize,
    hidden: usize,
}

impl Block {
    pub fn new(hidden: usize, heads: usize, eps: f64, names: &AttnNames, vb: VarBuilder) -> Result<Self> {
        if heads == 0 || !hidden.is_multiple_of(heads) {
            return Err(Error::Message(format!("{hidden} channels do not split into {heads} heads")));
        }
        let ls1 = vb.get(hidden, "layer_scale1.lambda1")?;
        let ls2 = vb.get(hidden, "layer_scale2.lambda1")?;
        let scale = ((hidden / heads) as f64).powf(-0.5);
        let (mut ws, mut bs) = (Vec::with_capacity(3), Vec::with_capacity(3));
        for (i, n) in [names.q, names.k, names.v].iter().enumerate() {
            let s = if i == 0 { scale } else { 1.0 };
            ws.push((vb.get((hidden, hidden), &format!("{n}.weight"))? * s)?);
            bs.push((vb.get(hidden, &format!("{n}.bias"))? * s)?);
        }
        let qkv = Linear::new(Tensor::cat(&ws, 0)?, Some(Tensor::cat(&bs, 0)?));
        let inter = hidden.saturating_mul(4);
        let mvb = vb.pp("mlp");
        Ok(Self {
            norm1: ln(hidden, eps, vb.pp("norm1"))?,
            qkv,
            o: scaled_linear(hidden, hidden, &ls1, vb.pp(names.o))?,
            norm2: ln(hidden, eps, vb.pp("norm2"))?,
            fc1: candle_nn::linear(hidden, inter, mvb.pp("fc1"))?,
            fc2: scaled_linear(inter, hidden, &ls2, mvb.pp("fc2"))?,
            heads,
            hidden,
        })
    }

    pub fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let (b, n, _) = x.dims3()?;
        let head_dim = self.hidden / self.heads;
        let qkv = self.qkv.forward(&self.norm1.forward(x)?)?.reshape((b, n, 3, self.heads, head_dim))?.permute((2, 0, 3, 1, 4))?;
        let q = qkv.get(0)?.contiguous()?;
        let k = qkv.get(1)?.contiguous()?;
        let v = qkv.get(2)?.contiguous()?;
        let a = attention(&q, &k, &v)?;
        let x = (x + self.o.forward(&a)?)?;
        let y = self.fc2.forward(&gelu(&self.fc1.forward(&self.norm2.forward(&x)?)?)?)?;
        Ok((x + y)?)
    }
}

const QUERY_BLOCK: usize = 128;

pub fn attention(q: &Tensor, k: &Tensor, v: &Tensor) -> Result<Tensor> {
    let (b, h, n, d) = q.dims4()?;
    if !q.device().is_cpu() || b != 1 {
        let att = candle_nn::ops::softmax_last_dim(&q.matmul(&k.t()?)?)?;
        return Ok(att.matmul(v)?.transpose(1, 2)?.reshape((b, n, h * d))?);
    }
    let blocks = n.div_ceil(QUERY_BLOCK);
    let tasks: Vec<(usize, usize)> = (0..h).flat_map(|hh| (0..blocks).map(move |bi| (hh, bi * QUERY_BLOCK))).collect();
    let (q, k, v) = (q.get(0)?, k.get(0)?, v.get(0)?);
    let outs: Vec<Result<Vec<f32>>> = tasks
        .par_iter()
        .map(|&(hh, start)| {
            let len = QUERY_BLOCK.min(n - start);
            let s = q.get(hh)?.narrow(0, start, len)?.matmul(&k.get(hh)?.t()?)?;
            let mut sv = s.flatten_all()?.to_vec1::<f32>()?;
            sv.chunks_exact_mut(n).for_each(softmax_row);
            let p = Tensor::from_vec(sv, (len, n), &Device::Cpu)?;
            Ok(p.matmul(&v.get(hh)?)?.flatten_all()?.to_vec1::<f32>()?)
        })
        .collect();
    let mut out = vec![0f32; n * h * d];
    for (&(hh, start), o) in tasks.iter().zip(outs) {
        for (i, row) in o?.chunks_exact(d).enumerate() {
            let at = (start + i) * h * d + hh * d;
            if let Some(dst) = out.get_mut(at..at + d) {
                dst.copy_from_slice(row);
            }
        }
    }
    Ok(Tensor::from_vec(out, (1, n, h * d), q.device())?)
}

fn softmax_row(row: &mut [f32]) {
    let m = row.iter().fold(f32::NEG_INFINITY, |a, b| a.max(*b));
    row.iter_mut().for_each(|x| *x = exp_nonpositive(*x - m));
    let mut acc = [0f32; 8];
    let (chunks, rest) = row.as_chunks::<8>();
    for c in chunks {
        for (a, x) in acc.iter_mut().zip(c) {
            *a += x;
        }
    }
    let sum: f32 = acc.iter().sum::<f32>() + rest.iter().sum::<f32>();
    let inv = if sum > 0.0 { 1.0 / sum } else { 0.0 };
    row.iter_mut().for_each(|x| *x *= inv);
}

fn exp_nonpositive(x: f32) -> f32 {
    const LOG2E: f32 = std::f32::consts::LOG2_E;
    const LN2_HI: f32 = 0.693_145_75;
    const LN2_LO: f32 = 1.428_606_8e-6;

    const ROUND: f32 = 12_582_912.0;
    let x = x.clamp(-87.0, 0.0);
    let n = (x * LOG2E + ROUND) - ROUND;
    let r = x - n * LN2_HI - n * LN2_LO;
    let p = 1.0 + r * (1.0 + r * (0.5 + r * (1.0 / 6.0 + r * (1.0 / 24.0 + r * (1.0 / 120.0 + r * (1.0 / 720.0))))));

    p * f32::from_bits(((n as i32 + 127) as u32) << 23)
}

const CHUNK: usize = 1 << 14;

pub fn gelu(t: &Tensor) -> Result<Tensor> {
    if !t.device().is_cpu() {
        return Ok(t.gelu_erf()?);
    }
    let mut v = t.flatten_all()?.to_vec1::<f32>()?;
    v.par_chunks_mut(CHUNK).for_each(|c| c.iter_mut().for_each(|x| *x = gelu1(*x)));
    Ok(Tensor::from_vec(v, t.shape(), t.device())?)
}

fn gelu1(x: f32) -> f32 {
    (candle_core::cpu::erf::erf_f32(x * std::f32::consts::FRAC_1_SQRT_2) + 1.0) * 0.5 * x
}

pub struct Profile {
    on: bool,
    what: &'static str,
    last: std::time::Instant,
}

impl Profile {
    pub fn new(what: &'static str) -> Self {
        Self { on: lcc_brand::env_os("PROFILE").is_some(), what, last: std::time::Instant::now() }
    }

    pub fn mark(&mut self, stage: &str, t: &Tensor) {
        if self.on {
            let _ = t.device().synchronize();
            let now = std::time::Instant::now();
            eprintln!("[{}] {stage}: {:.1} ms", self.what, now.duration_since(self.last).as_secs_f64() * 1e3);
            self.last = now;
        }
    }
}

fn cubic_weights(t: f64) -> [f64; 4] {
    let a = -0.75;
    let far = |x: f64| ((a * x - 5.0 * a) * x + 8.0 * a) * x - 4.0 * a;
    let near = |x: f64| ((a + 2.0) * x - (a + 3.0)) * x * x + 1.0;
    [far(t + 1.0), near(t), near(1.0 - t), far(2.0 - t)]
}

fn bicubic_taps(src: usize, dst: usize) -> Vec<([usize; 4], [f64; 4])> {
    let scale = src as f64 / dst.max(1) as f64;
    let last = src.saturating_sub(1) as i64;
    (0..dst)
        .map(|o| {
            let x = (o as f64 + 0.5) * scale - 0.5;
            let i = x.floor();
            let w = cubic_weights(x - i);
            let i = i as i64;
            let idx = [i - 1, i, i + 1, i + 2].map(|j| j.clamp(0, last) as usize);
            (idx, w)
        })
        .collect()
}

/// The most `f32` elements `interpolate_table` allocates for its output (1 GiB): far above the 146 × 146 grids of a
/// 2048 px image.
const MAX_INTERPOLATED_ELEMENTS: usize = 1 << 28;

/// `oh * ow * c`, or `None` when it overflows or exceeds [`MAX_INTERPOLATED_ELEMENTS`] (exactly the cap is allowed).
fn interpolated_len(oh: usize, ow: usize, c: usize) -> Option<usize> {
    oh.checked_mul(ow).and_then(|n| n.checked_mul(c)).filter(|n| *n <= MAX_INTERPOLATED_ELEMENTS)
}

pub fn interpolate_table(table: &[f32], side: usize, c: usize, oh: usize, ow: usize) -> Result<Vec<f32>> {
    let out_len = interpolated_len(oh, ow, c);
    if side == 0 || table.len() != side.saturating_mul(side).saturating_mul(c) || oh > 4096 || ow > 4096 {
        return Err(Error::Message(format!("cannot interpolate a {side}² table to {oh} × {ow}")));
    }
    let Some(out_len) = out_len else {
        return Err(Error::Message(format!("cannot interpolate a {side}² table of {c} channels to {oh} × {ow}: too large")));
    };
    let (ty, tx) = (bicubic_taps(side, oh), bicubic_taps(side, ow));
    let mut out = vec![0f32; out_len];
    for (oy, (iy, wy)) in ty.iter().enumerate() {
        for (ox, (ix, wx)) in tx.iter().enumerate() {
            let Some(dst) = out.get_mut((oy * ow + ox) * c..(oy * ow + ox + 1) * c) else { continue };
            let mut acc = vec![0f64; c];
            for (yy, wyy) in iy.iter().zip(wy) {
                for (xx, wxx) in ix.iter().zip(wx) {
                    let wt = wyy * wxx;
                    let Some(src) = table.get((yy * side + xx) * c..(yy * side + xx + 1) * c) else { continue };
                    for (a, s) in acc.iter_mut().zip(src) {
                        *a += wt * f64::from(*s);
                    }
                }
            }
            for (d, a) in dst.iter_mut().zip(&acc) {
                *d = *a as f32;
            }
        }
    }
    Ok(out)
}

pub fn conv_transpose_patches(x: &Tensor, weight: &Tensor, bias: &Tensor, then_gelu: bool) -> Result<Tensor> {
    let (b, cin, h, w) = x.dims4()?;
    let (wcin, cout, k, k2) = weight.dims4()?;
    if b != 1 || wcin != cin || k != k2 || k == 0 {
        return Err(Error::Message(format!("transposed convolution of {:?} with {:?}", x.dims(), weight.dims())));
    }
    let xt = x.reshape((cin, h * w))?.t()?.contiguous()?;
    let y = xt.matmul(&weight.reshape((cin, cout * k * k))?)?;
    if !x.device().is_cpu() {
        let y = y.reshape((h, w, cout, k, k))?.permute((2, 0, 3, 1, 4))?.reshape((1, cout, h * k, w * k))?;
        let y = y.broadcast_add(&bias.reshape((1, cout, 1, 1))?)?;
        return if then_gelu { gelu(&y) } else { Ok(y) };
    }

    let yv = y.flatten_all()?.to_vec1::<f32>()?;
    let bv = bias.flatten_all()?.to_vec1::<f32>()?;
    let (oh, ow, kk) = (h * k, w * k, k * k);
    let mut out = vec![0f32; cout * oh * ow];
    out.par_chunks_mut(oh * ow).enumerate().for_each(|(c, plane)| {
        let bc = bv.get(c).copied().unwrap_or(0.0);
        for (oy, row) in plane.chunks_exact_mut(ow).enumerate() {
            let (i, di) = (oy / k, oy % k);
            for (ox, o) in row.iter_mut().enumerate() {
                let (j, dj) = (ox / k, ox % k);
                let v = yv.get((i * w + j) * cout * kk + c * kk + di * k + dj).copied().unwrap_or(0.0) + bc;
                *o = if then_gelu { gelu1(v) } else { v };
            }
        }
    });
    Ok(Tensor::from_vec(out, (1, cout, oh, ow), x.device())?)
}

fn bilinear_taps(src: usize, dst: usize, align_corners: bool) -> Vec<(usize, usize, f32)> {
    let last = src.saturating_sub(1);
    (0..dst)
        .map(|o| {
            let f = if align_corners {
                if dst > 1 { o as f32 * (last as f32 / (dst - 1) as f32) } else { 0.0 }
            } else {
                ((o as f32 + 0.5) * (src as f32 / dst.max(1) as f32) - 0.5).max(0.0)
            };
            let i0 = (f.floor() as usize).min(last);
            (i0, (i0 + 1).min(last), f - i0 as f32)
        })
        .collect()
}

pub fn upsample_bilinear(x: &Tensor, oh: usize, ow: usize, align_corners: bool) -> Result<Tensor> {
    let (b, c, h, w) = x.dims4()?;
    if !x.device().is_cpu() || b != 1 || h == 0 || w == 0 || oh == 0 || ow == 0 {
        return Ok(x.upsample_bilinear2d(oh, ow, align_corners)?);
    }
    let (ty, tx) = (bilinear_taps(h, oh, align_corners), bilinear_taps(w, ow, align_corners));
    let xv = x.flatten_all()?.to_vec1::<f32>()?;
    let mut out = vec![0f32; c * oh * ow];
    out.par_chunks_mut(oh * ow).zip(xv.par_chunks(h * w)).for_each(|(o, src)| {
        for (row, &(y0, y1, fy)) in o.chunks_exact_mut(ow).zip(&ty) {
            let (r0, r1) = (src.get(y0 * w..(y0 + 1) * w).unwrap_or(&[]), src.get(y1 * w..(y1 + 1) * w).unwrap_or(&[]));
            for (v, &(x0, x1, fx)) in row.iter_mut().zip(&tx) {
                let at = |r: &[f32], i: usize| r.get(i).copied().unwrap_or(0.0);
                let top = at(r0, x0) * (1.0 - fx) + at(r0, x1) * fx;
                let bot = at(r1, x0) * (1.0 - fx) + at(r1, x1) * fx;
                *v = top * (1.0 - fy) + bot * fy;
            }
        }
    });
    Ok(Tensor::from_vec(out, (1, c, oh, ow), x.device())?)
}

pub struct Pointwise {
    w: Tensor,
    b: Tensor,
}

impl Pointwise {
    pub fn new(cin: usize, cout: usize, vb: VarBuilder) -> Result<Self> {
        Ok(Self { w: vb.get((cout, cin, 1, 1), "weight")?.reshape((cout, cin))?, b: vb.get(cout, "bias")?.reshape((1, cout, 1, 1))? })
    }

    pub fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let (b, cin, h, w) = x.dims4()?;
        let cout = self.w.dim(0)?;
        let y = self.w.matmul(&x.reshape((b * cin, h * w))?)?.reshape((1, cout, h, w))?;
        Ok(y.broadcast_add(&self.b)?)
    }
}

pub struct Conv3x3 {
    w: Tensor,
    b: Option<Tensor>,
    conv: candle_nn::Conv2d,
}

const BAND: usize = 2048;

impl Conv3x3 {
    pub fn new(cin: usize, cout: usize, bias: bool, vb: VarBuilder) -> Result<Self> {
        let cfg = candle_nn::Conv2dConfig { padding: 1, ..Default::default() };
        let conv = if bias { candle_nn::conv2d(cin, cout, 3, cfg, vb)? } else { candle_nn::conv2d_no_bias(cin, cout, 3, cfg, vb)? };
        let w = conv.weight().reshape((cout, cin * 9))?;
        let b = conv.bias().cloned();
        Ok(Self { w, b, conv })
    }

    pub fn forward(&self, x: &Tensor) -> Result<Tensor> {
        let (bn, cin, h, w) = x.dims4()?;
        let (cout, k) = self.w.dims2()?;
        if !x.device().is_cpu() || bn != 1 || k != cin * 9 || h == 0 || w == 0 {
            return Ok(self.conv.forward(x)?);
        }
        let xv = x.flatten_all()?.to_vec1::<f32>()?;
        let rows = (BAND / w).clamp(1, h);
        let bands: Vec<usize> = (0..h).step_by(rows).collect();
        let outs: Vec<Result<Vec<f32>>> = bands
            .par_iter()
            .map(|&r0| {
                let nr = rows.min(h - r0);
                let t = nr * w;

                let mut col = vec![0f32; k * t];
                for (kk, dst) in col.chunks_exact_mut(t).enumerate() {
                    let (ci, dy, dx) = (kk / 9, kk % 9 / 3, kk % 3);
                    let Some(plane) = xv.get(ci * h * w..(ci + 1) * h * w) else { continue };
                    for (r, drow) in dst.chunks_exact_mut(w).enumerate() {
                        let Some(sy) = (r0 + r + dy).checked_sub(1).filter(|v| *v < h) else { continue };
                        let Some(src) = plane.get(sy * w..(sy + 1) * w) else { continue };

                        match dx {
                            0 => {
                                if let (Some(d), Some(s)) = (drow.get_mut(1..), src.get(..w - 1)) {
                                    d.copy_from_slice(s);
                                }
                            }
                            1 => drow.copy_from_slice(src),
                            _ => {
                                if let (Some(d), Some(s)) = (drow.get_mut(..w - 1), src.get(1..)) {
                                    d.copy_from_slice(s);
                                }
                            }
                        }
                    }
                }
                let col = Tensor::from_vec(col, (k, t), &Device::Cpu)?;
                Ok(self.w.matmul(&col)?.flatten_all()?.to_vec1::<f32>()?)
            })
            .collect();
        let outs = outs.into_iter().collect::<Result<Vec<_>>>()?;
        let bias = match &self.b {
            Some(b) => b.to_vec1::<f32>()?,
            None => vec![0f32; cout],
        };
        let mut out = vec![0f32; cout * h * w];
        out.par_chunks_mut(h * w).enumerate().for_each(|(c, plane)| {
            let bc = bias.get(c).copied().unwrap_or(0.0);
            for (&r0, o) in bands.iter().zip(&outs) {
                let t = rows.min(h - r0) * w;
                if let (Some(dst), Some(src)) = (plane.get_mut(r0 * w..r0 * w + t), o.get(c * t..(c + 1) * t)) {
                    dst.iter_mut().zip(src).for_each(|(d, s)| *d = s + bc);
                }
            }
        });
        Ok(Tensor::from_vec(out, (1, cout, h, w), x.device())?)
    }
}

pub fn depthwise3x3(x: &Tensor, weight: &Tensor) -> Result<Tensor> {
    let (b, c, h, w) = x.dims4()?;
    if b != 1 || weight.dims() != [c, 1, 3, 3] {
        return Err(Error::Message(format!("depthwise convolution of {:?} with {:?}", x.dims(), weight.dims())));
    }
    if h == 0 || w == 0 {
        // nothing to convolve (and candle's own conv underflows on it)
        return Ok(x.clone());
    }
    if !x.device().is_cpu() {
        return Ok(x.conv2d(weight, 1, 1, 1, c)?);
    }
    let xv = x.flatten_all()?.to_vec1::<f32>()?;
    let wv = weight.flatten_all()?.to_vec1::<f32>()?;
    let mut out = vec![0f32; c * h * w];
    out.par_chunks_mut(h * w).zip(xv.par_chunks(h * w)).zip(wv.par_chunks(9)).for_each(|((o, src), k)| {
        for y in 0..h {
            for x in 0..w {
                let mut acc = 0f32;
                for dy in 0..3 {
                    let Some(sy) = (y + dy).checked_sub(1).filter(|v| *v < h) else { continue };
                    for dx in 0..3 {
                        let Some(sx) = (x + dx).checked_sub(1).filter(|v| *v < w) else { continue };
                        acc += src.get(sy * w + sx).copied().unwrap_or(0.0) * k.get(dy * 3 + dx).copied().unwrap_or(0.0);
                    }
                }
                if let Some(v) = o.get_mut(y * w + x) {
                    *v = acc;
                }
            }
        }
    });
    Ok(Tensor::from_vec(out, (1, c, h, w), x.device())?)
}

pub fn layer_norm2d(x: &Tensor, weight: &Tensor, bias: &Tensor, eps: f64) -> Result<Tensor> {
    let (b, c, h, w) = x.dims4()?;
    if h == 0 || w == 0 {
        return Ok(x.clone());
    }
    if !x.device().is_cpu() || b != 1 || c == 0 {
        let norm = LayerNorm::new(weight.clone(), bias.clone(), eps);
        return crate::nn::ln_channels(x, &norm);
    }
    let n = h * w;
    let xv = x.flatten_all()?.to_vec1::<f32>()?;
    let wv = weight.flatten_all()?.to_vec1::<f32>()?;
    let bv = bias.flatten_all()?.to_vec1::<f32>()?;

    const PIX: usize = 1024;
    let mut stats = vec![(0f32, 0f32); n];
    stats.par_chunks_mut(PIX).enumerate().for_each(|(ci, st)| {
        let p0 = ci * PIX;
        let mut sum = vec![0f64; st.len()];
        for ch in 0..c {
            let Some(row) = xv.get(ch * n + p0..ch * n + p0 + st.len()) else { continue };
            sum.iter_mut().zip(row).for_each(|(s, v)| *s += f64::from(*v));
        }
        let mean: Vec<f64> = sum.iter().map(|s| s / c as f64).collect();
        let mut var = vec![0f64; st.len()];
        for ch in 0..c {
            let Some(row) = xv.get(ch * n + p0..ch * n + p0 + st.len()) else { continue };
            var.iter_mut().zip(row).zip(&mean).for_each(|((s, v), m)| *s += (f64::from(*v) - m).powi(2));
        }
        for ((s, m), v) in st.iter_mut().zip(&mean).zip(&var) {
            *s = (*m as f32, (1.0 / (v / c as f64 + eps).sqrt()) as f32);
        }
    });
    let mut out = vec![0f32; c * n];
    out.par_chunks_mut(n).zip(xv.par_chunks(n)).enumerate().for_each(|(ch, (o, src))| {
        let (g, bb) = (wv.get(ch).copied().unwrap_or(1.0), bv.get(ch).copied().unwrap_or(0.0));
        for ((o, v), (m, r)) in o.iter_mut().zip(src).zip(&stats) {
            *o = (v - m) * r * g + bb;
        }
    });
    Ok(Tensor::from_vec(out, (1, c, h, w), x.device())?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_interpolation_is_exact() {
        let t: Vec<f32> = (0..3 * 3 * 2).map(|i| i as f32).collect();
        let o = interpolate_table(&t, 3, 2, 3, 3).unwrap();
        for (a, b) in o.iter().zip(&t) {
            assert!((a - b).abs() < 1e-5);
        }
        assert!(interpolate_table(&t, 4, 2, 3, 3).is_err());
    }

    #[test]
    fn cubic_weights_sum_to_one() {
        for t in [0.0, 0.25, 0.5, 0.9] {
            let s: f64 = cubic_weights(t).iter().sum();
            assert!((s - 1.0).abs() < 1e-12);
        }
    }

    #[test]
    fn transposed_patches_match_candle() {
        let dev = Device::Cpu;
        let x = Tensor::rand(-1f32, 1f32, (1, 3, 4, 5), &dev).unwrap();
        let w = Tensor::rand(-1f32, 1f32, (3, 2, 2, 2), &dev).unwrap();
        let b = Tensor::new(&[0.5f32, -0.25], &dev).unwrap();
        let ours = conv_transpose_patches(&x, &w, &b, false).unwrap();
        let theirs = x.conv_transpose2d(&w, 0, 0, 2, 1).unwrap().broadcast_add(&b.reshape((1, 2, 1, 1)).unwrap()).unwrap();
        let d = (ours - theirs).unwrap().abs().unwrap().max_all().unwrap().to_scalar::<f32>().unwrap();
        assert!(d < 1e-5);
    }

    #[test]
    fn depthwise_matches_grouped_conv() {
        let dev = Device::Cpu;
        let x = Tensor::rand(-1f32, 1f32, (1, 4, 6, 5), &dev).unwrap();
        let w = Tensor::rand(-1f32, 1f32, (4, 1, 3, 3), &dev).unwrap();
        let ours = depthwise3x3(&x, &w).unwrap();
        let theirs = x.conv2d(&w, 1, 1, 1, 4).unwrap();
        let d = (ours - theirs).unwrap().abs().unwrap().max_all().unwrap().to_scalar::<f32>().unwrap();
        assert!(d < 1e-5);
    }

    #[test]
    fn layer_norm2d_matches_candle() {
        let dev = Device::Cpu;
        let x = Tensor::rand(-1f32, 3f32, (1, 5, 3, 4), &dev).unwrap();
        let g = Tensor::rand(0.5f32, 1.5f32, 5, &dev).unwrap();
        let b = Tensor::rand(-1f32, 1f32, 5, &dev).unwrap();
        let ours = layer_norm2d(&x, &g, &b, 1e-6).unwrap();
        let theirs = crate::nn::ln_channels(&x, &LayerNorm::new(g, b, 1e-6)).unwrap();
        let d = (ours - theirs).unwrap().abs().unwrap().max_all().unwrap().to_scalar::<f32>().unwrap();
        assert!(d < 1e-5);
    }

    #[test]
    fn attention_matches_the_definition() {
        let dev = Device::Cpu;
        let q = Tensor::rand(-2f32, 2f32, (1, 2, 300, 8), &dev).unwrap();
        let k = Tensor::rand(-2f32, 2f32, (1, 2, 300, 8), &dev).unwrap();
        let v = Tensor::rand(-1f32, 1f32, (1, 2, 300, 8), &dev).unwrap();
        let ours = attention(&q, &k, &v).unwrap();
        let att = candle_nn::ops::softmax_last_dim(&q.matmul(&k.t().unwrap()).unwrap()).unwrap();
        let theirs = att.matmul(&v).unwrap().transpose(1, 2).unwrap().reshape((1, 300, 16)).unwrap();
        let d = (ours - theirs).unwrap().abs().unwrap().max_all().unwrap().to_scalar::<f32>().unwrap();
        assert!(d < 1e-5, "{d}");
        for x in [0.0f32, -1e-3, -0.5, -1.0, -10.0, -80.0] {
            assert!((exp_nonpositive(x) - x.exp()).abs() <= 1e-6 * x.exp(), "{x}");
        }
        assert!(exp_nonpositive(-1000.0) < 1e-37);
    }

    #[test]
    fn bilinear_matches_candle() {
        let x = Tensor::rand(-1f32, 1f32, (1, 3, 5, 7), &Device::Cpu).unwrap();
        for (oh, ow) in [(10, 14), (9, 13), (5, 7)] {
            for ac in [false, true] {
                let ours = upsample_bilinear(&x, oh, ow, ac).unwrap();
                let theirs = x.upsample_bilinear2d(oh, ow, ac).unwrap();
                let d = (ours - theirs).unwrap().abs().unwrap().max_all().unwrap().to_scalar::<f32>().unwrap();
                assert!(d < 1e-5, "{oh}x{ow} {ac}: {d}");
            }
        }
    }

    #[test]
    fn conv3x3_matches_candle() {
        let dev = Device::Cpu;
        let mut map = std::collections::HashMap::new();
        map.insert("weight".to_string(), Tensor::rand(-1f32, 1f32, (4, 3, 3, 3), &dev).unwrap());
        map.insert("bias".to_string(), Tensor::rand(-1f32, 1f32, 4, &dev).unwrap());
        let vb = VarBuilder::from_tensors(map, DType::F32, &dev);
        let conv = Conv3x3::new(3, 4, true, vb).unwrap();
        for (h, w) in [(1, 1), (5, 7), (700, 9)] {
            let x = Tensor::rand(-1f32, 1f32, (1, 3, h, w), &dev).unwrap();
            let d =
                (conv.forward(&x).unwrap() - conv.conv.forward(&x).unwrap()).unwrap().abs().unwrap().max_all().unwrap().to_scalar::<f32>().unwrap();
            assert!(d < 1e-4, "{h}x{w}: {d}");
        }
    }

    #[test]
    fn gelu_matches_candle() {
        let x = Tensor::rand(-4f32, 4f32, 1000, &Device::Cpu).unwrap();
        let d = (gelu(&x).unwrap() - x.gelu_erf().unwrap()).unwrap().abs().unwrap().max_all().unwrap().to_scalar::<f32>().unwrap();
        assert!(d < 1e-6);
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("lc-dino-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn checkpoint_err(dir: &Path) -> String {
        open_checkpoint(dir, "Test", "dinov2", &Device::Cpu).err().map(|e| e.to_string()).unwrap_or_default()
    }

    #[test]
    fn a_config_that_exists_but_cannot_be_used_is_not_reported_as_missing() {
        let d = temp_dir("config");
        // no files at all, then weights only: the files are missing
        assert!(checkpoint_err(&d).contains("model files not found"), "{}", checkpoint_err(&d));
        let mut file = 2u64.to_le_bytes().to_vec();
        file.extend_from_slice(b"{}");
        std::fs::write(d.join(WEIGHTS_FILE), file).unwrap();
        assert!(checkpoint_err(&d).contains("model files not found"), "{}", checkpoint_err(&d));

        // present but damaged, over the cap, or a folder: the message names config.json and the cause
        std::fs::write(d.join("config.json"), "{ not json").unwrap();
        let err = checkpoint_err(&d);
        assert!(err.contains("config.json") && !err.contains("not found"), "{err}");
        assert!(load_config(&d).is_err() && read_config(&d).is_none() && !is_model_dir(&d, "dinov2"));

        let big = std::fs::File::create(d.join("config.json")).unwrap();
        big.set_len(MAX_CONFIG_BYTES + 1).unwrap();
        let err = checkpoint_err(&d);
        assert!(err.contains("byte limit") && !err.contains("not found"), "{err}");

        std::fs::remove_file(d.join("config.json")).unwrap();
        std::fs::create_dir(d.join("config.json")).unwrap();
        let err = checkpoint_err(&d);
        assert!(err.contains("not a regular file") && !err.contains("not found"), "{err}");
        std::fs::remove_dir(d.join("config.json")).unwrap();

        // a good config of another model type
        std::fs::write(d.join("config.json"), r#"{"model_type":"other"}"#).unwrap();
        assert!(checkpoint_err(&d).contains("holds a `other` model"), "{}", checkpoint_err(&d));
        assert!(!is_model_dir(&d, "dinov2") && read_config(&d).is_some());
        std::fs::write(d.join("config.json"), r#"{"model_type":"dinov2"}"#).unwrap();
        assert!(is_model_dir(&d, "dinov2"));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn empty_feature_maps_do_not_panic() {
        let dev = Device::Cpu;
        let x = Tensor::zeros((1, 2, 0, 5), DType::F32, &dev).unwrap();
        let w = Tensor::zeros((2, 1, 3, 3), DType::F32, &dev).unwrap();
        let _ = depthwise3x3(&x, &w);
        let _ = layer_norm2d(&x, &Tensor::ones(2, DType::F32, &dev).unwrap(), &Tensor::zeros(2, DType::F32, &dev).unwrap(), 1e-6);
        let x = Tensor::rand(-1f32, 1f32, (1, 2, 3, 3), &dev).unwrap();
        for (oh, ow) in [(0, 4), (4, 0), (0, 0)] {
            let _ = upsample_bilinear(&x, oh, ow, false);
            let _ = upsample_bilinear(&x, oh, ow, true);
        }
        assert!(interpolate_table(&[], 1, 0, 0, 0).is_ok());
        assert_eq!(interpolate_table(&[1.0], 1, 1, 0, 5).unwrap().len(), 0);
    }

    #[test]
    fn an_interpolation_too_large_to_hold_is_refused() {
        // 4096 x 4096 x 17 f32 is over the 2^28-element cap (and 1 GiB): refused before anything is allocated
        let table = vec![0.5f32; 17];
        let err = interpolate_table(&table, 1, 17, 4096, 4096).unwrap_err().to_string();
        assert!(err.contains("too large"), "{err}");
        assert!(interpolate_table(&table, 1, 17, 4097, 4).is_err());
        // a size well inside the cap is computed
        assert_eq!(interpolate_table(&table, 1, 17, 8, 8).unwrap().len(), 8 * 8 * 17);
    }

    /// The 2^28-element output cap: exactly at the cap is allowed, one channel-row over it is refused. Pure size
    /// arithmetic, so no gigabyte is allocated; `interpolate_table` refuses through the same function.
    #[test]
    fn the_interpolation_output_cap_is_pinned_at_below_and_above() {
        let cap = 1usize << 28;
        // at the cap: 4096 x 4096 x 16
        assert_eq!(interpolated_len(4096, 4096, 16), Some(cap));
        // just below: one row of 4096 x 16 fewer
        assert_eq!(interpolated_len(4095, 4096, 16), Some(cap - 4096 * 16));
        // just above: c = 17 (2^28 + 2^24), and a single extra channel on a 2^28 / 17-ish shape
        assert_eq!(interpolated_len(4096, 4096, 17), None);
        assert_eq!(interpolated_len(2048, 2048, 64), Some(cap));
        assert_eq!(interpolated_len(2048, 2048, 65), None);
        assert_eq!(interpolated_len(1, 1, cap), Some(cap));
        assert_eq!(interpolated_len(1, 1, cap + 1), None);
        assert_eq!(interpolated_len(usize::MAX, 2, 1), None);
        assert_eq!(interpolated_len(2, 2, usize::MAX), None);
        assert_eq!(interpolated_len(0, usize::MAX, 0), Some(0));

        // interpolate_table honours it end to end, from a 17-float table: a 4096 x 4096 x 17 output is over the cap, so
        // it is an error before anything is allocated (the table check passes: 1 x 1 x 17 floats)
        let err = interpolate_table(&[0.5f32; 17], 1, 17, 4096, 4096).unwrap_err().to_string();
        assert!(err.contains("too large"), "{err}");
        // a small grid at exactly its size is computed
        assert_eq!(interpolate_table(&[0.5f32; 4], 2, 1, 3, 3).unwrap().len(), 9);
    }

    /// `Block::new` folds 1/sqrt(head_dim) into the query weights, so `Block::forward` has to equal an attention
    /// block written with the scale applied to the scores.
    #[test]
    fn a_block_applies_the_attention_scale_once() {
        let dev = Device::Cpu;
        let (hidden, heads, n, eps) = (8usize, 2usize, 5usize, 1e-6);
        let mut map = std::collections::HashMap::new();
        let mut seed = 0u32;
        let mut put = |name: &str, dims: &[usize], lo: f32, hi: f32| {
            seed += 1;
            let t = Tensor::rand(lo, hi, dims, &dev).unwrap();
            map.insert(name.to_string(), t.clone());
            let _ = seed;
            t
        };
        let ls1 = put("layer_scale1.lambda1", &[hidden], 0.5, 1.5);
        let ls2 = put("layer_scale2.lambda1", &[hidden], 0.5, 1.5);
        let (n1w, n1b) = (put("norm1.weight", &[hidden], 0.5, 1.5), put("norm1.bias", &[hidden], -0.5, 0.5));
        let (n2w, n2b) = (put("norm2.weight", &[hidden], 0.5, 1.5), put("norm2.bias", &[hidden], -0.5, 0.5));
        let mut lin =
            |name: &str, o: usize, i: usize| (put(&format!("{name}.weight"), &[o, i], -1.0, 1.0), put(&format!("{name}.bias"), &[o], -0.5, 0.5));
        let (qw, qb) = lin(EOMT_ATTN.q, hidden, hidden);
        let (kw, kb) = lin(EOMT_ATTN.k, hidden, hidden);
        let (vw, vb_) = lin(EOMT_ATTN.v, hidden, hidden);
        let (ow, ob) = lin(EOMT_ATTN.o, hidden, hidden);
        let (f1w, f1b) = lin("mlp.fc1", 4 * hidden, hidden);
        let (f2w, f2b) = lin("mlp.fc2", hidden, 4 * hidden);
        let block = Block::new(hidden, heads, eps, &EOMT_ATTN, VarBuilder::from_tensors(map, DType::F32, &dev)).unwrap();

        let x = Tensor::rand(-1f32, 1f32, (1, n, hidden), &dev).unwrap();
        let head_dim = hidden / heads;
        let ln = |x: &Tensor, w: &Tensor, b: &Tensor| LayerNorm::new(w.clone(), b.clone(), eps).forward(x).unwrap();
        let linear = |x: &Tensor, w: &Tensor, b: &Tensor| x.broadcast_matmul(&w.t().unwrap()).unwrap().broadcast_add(b).unwrap();
        let h = ln(&x, &n1w, &n1b);
        let split = |t: Tensor| t.reshape((1, n, heads, head_dim)).unwrap().transpose(1, 2).unwrap().contiguous().unwrap();
        let (q, k, v) = (split(linear(&h, &qw, &qb)), split(linear(&h, &kw, &kb)), split(linear(&h, &vw, &vb_)));
        let scores = (q.matmul(&k.t().unwrap()).unwrap() * (head_dim as f64).powf(-0.5)).unwrap();
        let a = candle_nn::ops::softmax_last_dim(&scores).unwrap().matmul(&v).unwrap().transpose(1, 2).unwrap().reshape((1, n, hidden)).unwrap();
        let x1 = (&x + linear(&a, &ow, &ob).broadcast_mul(&ls1).unwrap()).unwrap();
        let y = linear(&gelu(&linear(&ln(&x1, &n2w, &n2b), &f1w, &f1b)).unwrap(), &f2w, &f2b).broadcast_mul(&ls2).unwrap();
        let want = (&x1 + y).unwrap();
        let d = (block.forward(&x).unwrap() - want).unwrap().abs().unwrap().max_all().unwrap().to_scalar::<f32>().unwrap();
        assert!(d < 1e-4, "{d}");
    }
}
