//! Modified work (Apache License 2.0, §4(b)): ported by the project contributors in 2026 from
//! the Python/PyTorch SAM 3 code of Hugging Face Transformers (`models/sam3/modeling_sam3.py`), Copyright The HuggingFace

use candle_core::{D, Device, IndexOp, Module, Tensor};
use candle_nn::{Conv2d, Conv2dConfig, LayerNorm, Linear, VarBuilder};

use crate::clip::TextEncoder;
use crate::neck::{FPN, Neck};
use crate::nn::{
    Attention, DecoderMlp, GroupNormRelu, Mlp, TORCH_LN_EPS, cxcywh_to_xyxy, expect_blocks, inverse_sigmoid, linear, ln, padding_bias, sine_grid,
    to_vec,
};
use crate::{Error, Prediction, Result, cpu};

const HIDDEN: usize = FPN;
const HEADS: usize = 8;
const QUERIES: usize = 200;
const LAYERS: usize = 6;

pub struct Features {
    levels: Vec<Tensor>,

    flat: Tensor,
    pos: Tensor,
    side: usize,
}

pub struct Output {
    pub masks: Tensor,

    pub logits: Vec<f32>,

    pub presence: f32,

    pub boxes: Vec<[f32; 4]>,

    pub text: Tensor,

    pub semantic: Vec<f32>,
}

struct EncoderLayer {
    ln1: LayerNorm,
    self_attn: Attention,
    ln2: LayerNorm,
    cross_attn: Attention,
    ln3: LayerNorm,
    mlp: Mlp,
}

struct DecoderLayer {
    self_attn: Attention,
    self_ln: LayerNorm,
    text_attn: Attention,
    text_ln: LayerNorm,
    vision_attn: Attention,
    vision_ln: LayerNorm,
    mlp: Mlp,
    mlp_ln: LayerNorm,
}

pub struct Detector {
    device: Device,
    neck: Neck,
    text: TextEncoder,
    text_proj: Linear,
    encoder: Vec<EncoderLayer>,
    decoder: Vec<DecoderLayer>,
    out_ln: LayerNorm,
    box_head: DecoderMlp,
    query_embed: Tensor,
    reference_points: Tensor,
    presence_token: Tensor,
    presence_head: DecoderMlp,
    presence_ln: LayerNorm,
    ref_point_head: DecoderMlp,
    rpb_x: DecoderMlp,
    rpb_y: DecoderMlp,

    score_text_mlp: DecoderMlp,
    score_text_ln: LayerNorm,
    score_text_proj: Linear,
    score_query_proj: Linear,

    prompt_attn: Attention,
    prompt_ln: LayerNorm,
    pixel_convs: Vec<Conv2d>,
    pixel_norms: Vec<GroupNormRelu>,
    instance_proj: Conv2d,
    semantic_proj: Conv2d,
    mask_embedder: Vec<Linear>,
}

impl Detector {
    pub fn new(vb: VarBuilder) -> Result<Self> {
        let e = vb.pp("detr_encoder");
        expect_blocks(&e, "layers", LAYERS, "layer_norm1.weight", "SAM 3 detector encoder")?;
        let mut encoder = Vec::with_capacity(LAYERS);
        for i in 0..LAYERS {
            let l = e.pp(format!("layers.{i}"));
            encoder.push(EncoderLayer {
                ln1: ln(HIDDEN, TORCH_LN_EPS, l.pp("layer_norm1"))?,
                self_attn: Attention::new(HIDDEN, HIDDEN, HEADS, l.pp("self_attn"))?,
                ln2: ln(HIDDEN, TORCH_LN_EPS, l.pp("layer_norm2"))?,
                cross_attn: Attention::new(HIDDEN, HIDDEN, HEADS, l.pp("cross_attn"))?,
                ln3: ln(HIDDEN, TORCH_LN_EPS, l.pp("layer_norm3"))?,
                mlp: Mlp::new(HIDDEN, 2048, false, l.pp("mlp"))?,
            });
        }
        let d = vb.pp("detr_decoder");
        expect_blocks(&d, "layers", LAYERS, "self_attn_layer_norm.weight", "SAM 3 detector decoder")?;
        let mut decoder = Vec::with_capacity(LAYERS);
        for i in 0..LAYERS {
            let l = d.pp(format!("layers.{i}"));
            decoder.push(DecoderLayer {
                self_attn: Attention::new(HIDDEN, HIDDEN, HEADS, l.pp("self_attn"))?,
                self_ln: ln(HIDDEN, TORCH_LN_EPS, l.pp("self_attn_layer_norm"))?,
                text_attn: Attention::new(HIDDEN, HIDDEN, HEADS, l.pp("text_cross_attn"))?,
                text_ln: ln(HIDDEN, TORCH_LN_EPS, l.pp("text_cross_attn_layer_norm"))?,
                vision_attn: Attention::new(HIDDEN, HIDDEN, HEADS, l.pp("vision_cross_attn"))?,
                vision_ln: ln(HIDDEN, TORCH_LN_EPS, l.pp("vision_cross_attn_layer_norm"))?,
                mlp: Mlp::new(HIDDEN, 2048, false, l.pp("mlp"))?,
                mlp_ln: ln(HIDDEN, TORCH_LN_EPS, l.pp("mlp_layer_norm"))?,
            });
        }
        let s = vb.pp("dot_product_scoring");
        let m = vb.pp("mask_decoder");
        let p = m.pp("pixel_decoder");
        let conv3 = Conv2dConfig { padding: 1, ..Default::default() };
        Ok(Self {
            device: vb.device().clone(),
            neck: Neck::new(vb.pp("vision_encoder.neck"))?,
            text: TextEncoder::new(vb.pp("text_encoder.text_model"))?,
            text_proj: linear(1024, HIDDEN, vb.pp("text_projection"))?,
            encoder,
            decoder,
            out_ln: ln(HIDDEN, TORCH_LN_EPS, d.pp("output_layer_norm"))?,
            box_head: DecoderMlp::new(HIDDEN, HIDDEN, 4, 3, d.pp("box_head"))?,
            query_embed: d.get((QUERIES, HIDDEN), "query_embed.weight")?.unsqueeze(0)?,
            reference_points: d.get((QUERIES, 4), "reference_points.weight")?.unsqueeze(0)?,
            presence_token: d.get((1, HIDDEN), "presence_token.weight")?.unsqueeze(0)?,
            presence_head: DecoderMlp::new(HIDDEN, HIDDEN, 1, 3, d.pp("presence_head"))?,
            presence_ln: ln(HIDDEN, TORCH_LN_EPS, d.pp("presence_layer_norm"))?,
            ref_point_head: DecoderMlp::new(2 * HIDDEN, HIDDEN, HIDDEN, 2, d.pp("ref_point_head"))?,
            rpb_x: DecoderMlp::new(2, HIDDEN, HEADS, 2, d.pp("box_rpb_embed_x"))?,
            rpb_y: DecoderMlp::new(2, HIDDEN, HEADS, 2, d.pp("box_rpb_embed_y"))?,
            score_text_mlp: DecoderMlp::new(HIDDEN, 2048, HIDDEN, 2, s.pp("text_mlp"))?,
            score_text_ln: ln(HIDDEN, TORCH_LN_EPS, s.pp("text_mlp_out_norm"))?,
            score_text_proj: linear(HIDDEN, HIDDEN, s.pp("text_proj"))?,
            score_query_proj: linear(HIDDEN, HIDDEN, s.pp("query_proj"))?,
            prompt_attn: Attention::new(HIDDEN, HIDDEN, HEADS, m.pp("prompt_cross_attn"))?,
            prompt_ln: ln(HIDDEN, TORCH_LN_EPS, m.pp("prompt_cross_attn_norm"))?,
            pixel_convs: (0..3).map(|i| Ok(candle_nn::conv2d(HIDDEN, HIDDEN, 3, conv3, p.pp(format!("conv_layers.{i}")))?)).collect::<Result<_>>()?,
            pixel_norms: (0..3).map(|i| GroupNormRelu::new(8, HIDDEN, 1e-5, p.pp(format!("norms.{i}")))).collect::<Result<_>>()?,
            instance_proj: candle_nn::conv2d(HIDDEN, HIDDEN, 1, Conv2dConfig::default(), m.pp("instance_projection"))?,
            semantic_proj: candle_nn::conv2d(HIDDEN, 1, 1, Conv2dConfig::default(), m.pp("semantic_projection"))?,
            mask_embedder: (0..3).map(|i| linear(HIDDEN, HIDDEN, m.pp(format!("mask_embedder.layers.{i}")))).collect::<Result<_>>()?,
        })
    }

    pub fn features(&self, backbone: &Tensor) -> Result<Features> {
        let levels = self.neck.forward(backbone, 3)?;
        let last = levels.last().ok_or_else(|| Error::Model("detector neck".into()))?;
        let (_, _, side, _) = last.dims4()?;
        let flat = last.flatten_from(2)?.transpose(1, 2)?.contiguous()?;
        let pos = sine_grid(side, side, HIDDEN / 2, &self.device)?.flatten_from(2)?.transpose(1, 2)?.contiguous()?;
        Ok(Features { levels, flat, pos, side })
    }

    fn rpb(&self, boxes: &Tensor, side: usize) -> Result<Tensor> {
        let xyxy = cxcywh_to_xyxy(boxes)?.squeeze(0)?;
        let coords = Tensor::arange(0u32, side as u32, &self.device)?.to_dtype(candle_core::DType::F32)?.affine(1.0 / side as f64, 0.0)?;
        let coords = coords.reshape((1, side, 1))?;
        let log_scale = |d: Tensor| -> Result<Tensor> {
            let d = (d * 8.0)?;
            Ok(d.sign()?.mul(&((d.abs()? + 1.0)?.log()? / (8f64.ln()))?)?)
        };
        let pick = |a: usize, b: usize| -> Result<Tensor> { Ok(Tensor::cat(&[xyxy.narrow(1, a, 1)?, xyxy.narrow(1, b, 1)?], 1)?.unsqueeze(1)?) };
        let dy = log_scale(coords.broadcast_sub(&pick(1, 3)?)?)?;
        let dx = log_scale(coords.broadcast_sub(&pick(0, 2)?)?)?;
        let ey = self.rpb_y.forward(&dy)?;
        let ex = self.rpb_x.forward(&dx)?;
        if self.device.is_cpu() {
            return cpu::box_bias(&ey, &ex);
        }
        let m = ey.unsqueeze(2)?.broadcast_add(&ex.unsqueeze(1)?)?;
        let m = m.reshape((QUERIES, side * side, HEADS))?.permute((2, 0, 1))?;
        let m = m.pad_with_zeros(1, 1, 0)?;
        Ok(m.unsqueeze(0)?.contiguous()?)
    }

    fn box_sine(&self, boxes: &Tensor) -> Result<Tensor> {
        let feats = HIDDEN / 2;
        let dim_t: Vec<f32> = (0..feats).map(|i| 10000f64.powf(2.0 * (i / 2) as f64 / feats as f64) as f32).collect();
        let dim_t = Tensor::from_vec(dim_t, (1, 1, feats), &self.device)?;
        let even: Vec<f32> = (0..feats).map(|i| if i % 2 == 0 { 1.0 } else { 0.0 }).collect();
        let even = Tensor::from_vec(even, (1, 1, feats), &self.device)?;
        let one = |i: usize| -> Result<Tensor> {
            let p = (boxes.narrow(D::Minus1, i, 1)? * (2.0 * std::f64::consts::PI))?.broadcast_div(&dim_t)?;
            Ok((p.sin()?.broadcast_mul(&even)? + p.cos()?.broadcast_mul(&(1.0 - &even)?)?)?)
        };
        Ok(Tensor::cat(&[one(1)?, one(0)?, one(2)?, one(3)?], D::Minus1)?)
    }

    pub fn predict(&self, f: &Features, ids: &[u32], valid: &[bool]) -> Result<Output> {
        let text = self.text_proj.forward(&self.text.forward(ids, valid)?)?;
        let text_bias = padding_bias(valid, &self.device)?;

        let mut x = f.flat.clone();
        for l in &self.encoder {
            let h = l.ln1.forward(&x)?;
            let hp = (&h + &f.pos)?;
            x = (&x + l.self_attn.forward(&hp, &hp, &h, None)?)?;
            let h = l.ln2.forward(&x)?;
            x = (&x + l.cross_attn.forward(&h, &text, &text, Some(&text_bias))?)?;
            let h = l.ln3.forward(&x)?;
            x = l.mlp.forward_add(&h, &x)?;
        }
        let memory = x;

        let mut boxes = candle_nn::ops::sigmoid(&self.reference_points)?;
        let mut h = Tensor::cat(&[self.presence_token.clone(), self.query_embed.clone()], 1)?;
        let key_pos = (&memory + &f.pos)?;
        let mut queries = None;
        let mut presence = None;
        for l in &self.decoder {
            let qpos = self.ref_point_head.forward(&self.box_sine(&boxes)?)?.pad_with_zeros(1, 1, 0)?;
            let bias = self.rpb(&boxes, f.side)?;
            let q = (&h + &qpos)?;
            h = l.self_ln.forward(&(&h + l.self_attn.forward(&q, &q, &h, None)?)?)?;
            let q = (&h + &qpos)?;
            h = l.text_ln.forward(&(&h + l.text_attn.forward(&q, &text, &text, Some(&text_bias))?)?)?;
            let q = (&h + &qpos)?;
            h = l.vision_ln.forward(&(&h + l.vision_attn.forward(&q, &key_pos, &memory, Some(&bias))?)?)?;
            h = l.mlp_ln.forward(&l.mlp.forward_add(&h, &h)?)?;
            let qh = self.out_ln.forward(&h.narrow(1, 1, QUERIES)?)?;
            boxes = candle_nn::ops::sigmoid(&(self.box_head.forward(&qh)? + inverse_sigmoid(&boxes)?)?)?;
            let p = self.presence_head.forward(&self.presence_ln.forward(&h.narrow(1, 0, 1)?)?)?;
            presence = Some(p.clamp(-10f32, 10f32)?);
            queries = Some(qh);
        }
        let (Some(queries), Some(presence)) = (queries, presence) else { return Err(Error::Model("decoder has no layers".into())) };

        let t = self.score_text_ln.forward(&(self.score_text_mlp.forward(&text)? + &text)?)?;
        let w: Vec<f32> = valid.iter().map(|v| if *v { 1.0 } else { 0.0 }).collect();
        let count = w.iter().sum::<f32>().max(1.0);
        let w = Tensor::from_vec(w, (1, valid.len(), 1), &self.device)?;
        let pooled = (t.broadcast_mul(&w)?.sum(1)? / f64::from(count))?;
        let pt = self.score_text_proj.forward(&pooled)?;
        let pq = self.score_query_proj.forward(&queries)?;
        let logits = (pq.matmul(&pt.unsqueeze(2)?)? / (HIDDEN as f64).sqrt())?.clamp(-12f32, 12f32)?;

        let mem = (&memory + self.prompt_attn.forward(&self.prompt_ln.forward(&memory)?, &text, &text, Some(&text_bias))?)?;
        let [l0, l1, _] = &f.levels[..] else { return Err(Error::Model("detector levels".into())) };
        let mut prev = mem.transpose(1, 2)?.reshape((1, HIDDEN, f.side, f.side))?;
        for (i, skip) in [l1, l0].into_iter().enumerate() {
            let (_, _, sh, sw) = skip.dims4()?;
            prev = (prev.upsample_nearest2d(sh, sw)? + skip)?;
            let (Some(conv), Some(norm)) = (self.pixel_convs.get(i), self.pixel_norms.get(i)) else {
                return Err(Error::Model("pixel decoder".into()));
            };
            prev = norm.forward(&conv.forward(&prev)?)?;
        }
        let inst = self.instance_proj.forward(&prev)?;
        let semantic = to_vec(&self.semantic_proj.forward(&prev)?)?;
        let (_, c, mh, mw) = inst.dims4()?;
        let mut e = queries.clone();
        for (i, l) in self.mask_embedder.iter().enumerate() {
            e = l.forward(&e)?;
            if i + 1 < self.mask_embedder.len() {
                e = e.relu()?;
            }
        }
        let masks = e.matmul(&inst.reshape((1, c, mh * mw))?)?.reshape((QUERIES, mh, mw))?;
        let boxes = cxcywh_to_xyxy(&boxes)?;
        let bv = to_vec(&boxes)?;
        Ok(Output {
            masks,
            logits: to_vec(&logits)?,
            presence: to_vec(&presence)?.first().copied().unwrap_or(-10.0),
            boxes: bv.as_chunks::<4>().0.to_vec(),
            text,
            semantic,
        })
    }
}

const NEAR: f32 = 4.0;

pub fn share(instances: &mut [Vec<f32>], semantic: &[f32]) {
    let n = semantic.len();
    if instances.is_empty() || instances.iter().any(|l| l.len() != n) {
        return;
    }
    for (i, s) in semantic.iter().enumerate() {
        let Some((k, best)) = instances.iter().enumerate().map(|(k, l)| (k, l[i])).max_by(|a, b| a.1.total_cmp(&b.1)) else { return };
        if best > -NEAR {
            let l = &mut instances[k][i];
            *l = if *l > 0.0 { l.max(*s) } else { *s };
        }
    }
}

/// The detections above `threshold` merged into one mask: `Ok(None)` when nothing is found, an error
/// when a mask that was found cannot be read back (which is not the same as finding nothing).
pub fn try_merge(out: &Output, threshold: f32) -> Result<Option<Prediction>> {
    let s = |x: f32| 1.0 / (1.0 + (-x).exp());
    let presence = s(out.presence);
    let keep: Vec<(usize, f32)> = out.logits.iter().enumerate().map(|(i, l)| (i, s(*l) * presence)).filter(|(_, p)| *p > threshold).collect();
    let best = keep.iter().map(|k| k.1).fold(0f32, f32::max);
    let mut masks: Vec<Vec<f32>> = keep.iter().map(|(i, _)| to_vec(&out.masks.i(*i)?)).collect::<Result<_>>()?;
    share(&mut masks, &out.semantic);
    let merged = masks.into_iter().reduce(|acc, m| acc.iter().zip(&m).map(|(a, b)| a.max(*b)).collect());
    Ok(merged.map(|logits| Prediction { logits, score: best }))
}

/// [`try_merge`] with a read error reported as "nothing found".
pub fn merge(out: &Output, threshold: f32) -> Option<Prediction> {
    try_merge(out, threshold).ok().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_share_the_semantic_mask() {
        let a = vec![2.0, 2.5, 1.0, -0.5, -3.0, -5.0, -6.0, -3.5, -9.0, -9.0];
        let b = vec![-6.0, -5.0, -3.0, -1.0, 1.0, 2.5, 2.0, -3.0, -9.0, -9.0];
        let mut inst = vec![a, b];
        let semantic = [5.0, 6.0, 5.0, 4.0, 5.0, 6.0, 5.0, -7.0, 5.0, -8.0];
        share(&mut inst, &semantic);
        assert_eq!(inst[0][..4], [5.0, 6.0, 5.0, 4.0], "a's share, the seam included (a is the stronger there)");
        assert_eq!(inst[1][4..7], [5.0, 6.0, 5.0], "b's share");
        assert_eq!(inst[0][4..7], [-3.0, -5.0, -6.0], "a stays out of b");
        assert_eq!(inst[1][7], -7.0, "the floor near b is surely background");
        assert_eq!([inst[0][8], inst[1][8]], [-9.0, -9.0], "someone neither instance is near joins neither");

        let mut sure = vec![vec![9.0, 1.0]];
        share(&mut sure, &[5.0, 5.0]);
        assert_eq!(sure[0], [9.0, 5.0]);

        let mut none = vec![vec![1.0, 2.0]];
        share(&mut none, &[]);
        assert_eq!(none[0], [1.0, 2.0]);
    }

    #[test]
    fn the_near_band_and_the_sign_split_are_pinned() {
        // the instance's own logit decides who is near: more than -NEAR joins, exactly -NEAR does not
        for (own, joins) in [(-NEAR + 0.01, true), (-NEAR, false), (-NEAR - 0.01, false), (-3.0, true), (-3.5, true)] {
            let mut inst = vec![vec![own]];
            share(&mut inst, &[7.0]);
            assert_eq!(inst[0][0] == 7.0, joins, "own logit {own}");
        }
        // a positive logit keeps the larger of the two, anything else takes the semantic value: pin 0.0 itself
        for (own, semantic, want) in [(0.0, 3.0, 3.0), (0.0, -3.0, -3.0), (0.01, -3.0, 0.01), (0.01, 3.0, 3.0), (-1.0, -3.0, -3.0)] {
            let mut inst = vec![vec![own]];
            share(&mut inst, &[semantic]);
            assert_eq!(inst[0][0], want, "own {own} semantic {semantic}");
        }
    }

    #[test]
    fn an_unreadable_mask_is_an_error_not_nothing_found() {
        let out = Output {
            masks: Tensor::from_vec(vec![1.0f32; 5], (1, 1, 5), &Device::Cpu).unwrap(),
            logits: vec![4.0, 4.0],
            presence: 8.0,
            boxes: vec![[0.0; 4]; 2],
            text: Tensor::zeros(1, candle_core::DType::F32, &Device::Cpu).unwrap(),
            semantic: vec![],
        };
        assert!(try_merge(&out, 0.5).is_err(), "detection 1 has no mask row");
        assert!(merge(&out, 0.5).is_none());
        assert!(try_merge(&out, 0.999).unwrap().is_none(), "nothing above the threshold is not an error");
    }

    #[test]
    fn a_deeper_checkpoint_is_refused_before_any_weight_is_read() {
        let mut t = std::collections::HashMap::new();
        t.insert("detr_encoder.layers.6.layer_norm1.weight".to_string(), Tensor::zeros(2, candle_core::DType::F32, &Device::Cpu).unwrap());
        let vb = VarBuilder::from_tensors(t, candle_core::DType::F32, &Device::Cpu);
        let e = Detector::new(vb).err().unwrap().to_string();
        assert!(e.contains("more than the 6 blocks") && e.contains("encoder"), "{e}");
    }

    #[test]
    fn describe_merges_the_shares_of_what_it_found() {
        let masks = [[2.0f32, 1.0, -0.5, -3.0, -6.0], [-6.0, -3.0, -1.0, 1.0, 2.0], [-9.0, -9.0, -9.0, -9.0, 3.0]];
        let output = |logits: [f32; 3], semantic: &[f32]| Output {
            masks: Tensor::from_vec(masks.concat(), (3, 1, 5), &Device::Cpu).unwrap(),
            logits: logits.to_vec(),
            presence: 8.0,
            boxes: vec![[0.0; 4]; 3],
            text: Tensor::zeros(1, candle_core::DType::F32, &Device::Cpu).unwrap(),
            semantic: semantic.to_vec(),
        };
        let semantic = [5.0, 6.0, 4.0, 6.0, 5.0];
        let merged = merge(&output([4.0, 4.0, -6.0], &semantic), 0.5).unwrap();
        assert_eq!(merged.logits, semantic, "sure inside both and across where they touch");

        let plain = merge(&output([4.0, 4.0, -6.0], &[]), 0.5).unwrap();
        assert_eq!(plain.logits, [2.0, 1.0, -0.5, 1.0, 2.0]);
        assert!(merge(&output([-6.0; 3], &semantic), 0.5).is_none(), "nothing found");
    }
}
