//! Clean-room MIT CLIP ViT + Text transformer encoder on `candle-core`.
//!
//! Built from the CLIP paper (Radford et al., "Learning Transferable Visual Models From Natural Language Supervision",
//! ICML 2021) and the standard HuggingFace / OpenCLIP `model.safetensors` tensor layout.
//!
//! Supports both full checkpoints (`laion/CLIP-ViT-B-32-laion2B-s34B-b79K`) and compact synthetic checkpoints used by
//! automated tests ([`Clip::write_synthetic_dir`]).
//!
//! # The one architecture this loader reads
//!
//! The checkpoint's tensor shapes give the widths, depths and patch size; nothing in the checkpoint or the manifest
//! names the rest, so these are fixed, and a checkpoint trained otherwise loads without error and answers wrongly:
//! - attention heads are 64 wide (`heads = width / 64`; [`HEAD_DIM`]), as in every released OpenCLIP/OpenAI ViT-B and
//!   ViT-L. A width that is not a multiple of 64 is refused. (A width that is, but whose heads are not 64 wide, such as
//!   ViT-H's 1280 in 16 heads of 80, cannot be told apart from the checkpoint.)
//! - layer norms use an epsilon of 1e-5 ([`LAYER_NORM_EPS`]);
//! - the MLP activation is the exact (erf) GELU, the LAION-2B checkpoint's. OpenAI's original weights use `quick_gelu`
//!   and are not supported.
//!
//! Naming these in the manifest would change a persisted format, and is a decision for the owner (recorded in the
//! fix-pass notes), not something this loader may guess.

use std::path::Path;
use std::sync::{Arc, Mutex};

use candle_core::{D, Device as CandleDevice, Tensor};
use thiserror::Error;

use crate::accel::{AccelFactory, Accelerator, BlockWeights, TextTowerWeights, TowerWeights, VisionTowerWeights, agree};
use crate::encoder::{Encoder, RgbImage, preprocess_image};
use crate::manifest::{Commercial, InputSpec, Licence, MANIFEST_FILE, MANIFEST_VERSION, ModelFile, ModelManifest, Role, VerifyError, sha256_file};
use crate::queue::{Ctx, JobError};
use crate::store::l2_normalize;
use crate::tags::PHOTO_PROMPT_PREFIX;
use crate::tokenizer::{Tokenizer, TokenizerError};
use crate::weights::{SafetensorsFile, WeightsError, encode_f32_safetensors};

/// Layer-norm epsilon of the supported architecture (see the module docs).
const LAYER_NORM_EPS: f64 = 1e-5;

/// Width of one attention head in the supported architecture (see the module docs).
const HEAD_DIM: usize = 64;

/// The files a CLIP model directory is read from, by fixed name. The manifest must list every one, so each is size- and
/// hash-checked before it is read ([`ModelManifest::require_files`]).
pub const WEIGHTS_FILE: &str = crate::manifest::WEIGHTS_FILE;
pub const VOCAB_FILE: &str = "vocab.json";
pub const MERGES_FILE: &str = "merges.txt";
const REQUIRED_FILES: [&str; 3] = [WEIGHTS_FILE, VOCAB_FILE, MERGES_FILE];

/// The most text positions a checkpoint may have (CLIP's own is 77; long-context variants are a few hundred). The
/// causal mask and the attention maps are `context_len` squared, so a checkpoint cannot be allowed to name any number.
pub const MAX_CONTEXT_LEN: usize = 1024;

/// Texts shorter than this many positions are embedded as written; at or above it, search queries are wrapped in photo
/// prompts ([`prompt_variants`]).
const MIN_CONTEXT_FOR_PROMPT_VARIANTS: usize = 16;

/// The error for a tower that fails: the device's when the GPU ran it (the CPU takes the job over), else the job's own.
fn tower_error(on_gpu: bool, why: String) -> JobError {
    if on_gpu { JobError::Device(why) } else { JobError::Failed(why) }
}

#[derive(Debug, Error)]
pub enum ClipError {
    #[error(transparent)]
    Verify(#[from] VerifyError),
    #[error(transparent)]
    Weights(#[from] WeightsError),
    #[error(transparent)]
    Tokenizer(#[from] TokenizerError),
    #[error("invalid CLIP architecture in checkpoint: {0}")]
    InvalidArchitecture(String),
}

struct Linear {
    weight_t: Tensor,
    bias: Option<Tensor>,
}

impl Linear {
    fn load(
        st: &mut SafetensorsFile,
        prefix: &str,
        out_dim: usize,
        in_dim: usize,
        has_bias: bool,
        device: &CandleDevice,
    ) -> Result<Self, WeightsError> {
        let w = st.load_tensor(&format!("{prefix}.weight"), &[out_dim, in_dim], device)?;
        let weight_t =
            w.t().and_then(|t| t.contiguous()).map_err(|e| WeightsError::Device { name: format!("{prefix}.weight"), message: e.to_string() })?;
        let bias = if has_bias { Some(st.load_tensor(&format!("{prefix}.bias"), &[out_dim], device)?) } else { None };
        Ok(Self { weight_t, bias })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor, candle_core::Error> {
        let dims = x.dims();
        let out_dim = self.weight_t.dims().get(1).copied().unwrap_or(0);
        let in_dim = self.weight_t.dims().first().copied().unwrap_or(0);
        let leading: usize = dims.get(..dims.len().saturating_sub(1)).unwrap_or(&[]).iter().product();
        let flat = x.reshape((leading, in_dim))?;
        let mut y = flat.matmul(&self.weight_t)?;
        if let Some(b) = &self.bias {
            y = y.broadcast_add(b)?;
        }
        let mut out_shape = dims.get(..dims.len().saturating_sub(1)).unwrap_or(&[]).to_vec();
        out_shape.push(out_dim);
        y.reshape(out_shape)
    }
}

struct LayerNorm {
    weight: Tensor,
    bias: Tensor,
}

impl LayerNorm {
    fn load(st: &mut SafetensorsFile, prefix: &str, dim: usize, device: &CandleDevice) -> Result<Self, WeightsError> {
        let weight = st.load_tensor(&format!("{prefix}.weight"), &[dim], device)?;
        let bias = st.load_tensor(&format!("{prefix}.bias"), &[dim], device)?;
        Ok(Self { weight, bias })
    }

    fn forward(&self, x: &Tensor) -> Result<Tensor, candle_core::Error> {
        let mean = x.mean_keepdim(D::Minus1)?;
        let centered = x.broadcast_sub(&mean)?;
        let var = centered.sqr()?.mean_keepdim(D::Minus1)?;
        let std = (var + LAYER_NORM_EPS)?.sqrt()?;
        let norm = centered.broadcast_div(&std)?;
        norm.broadcast_mul(&self.weight)?.broadcast_add(&self.bias)
    }
}

struct TransformerBlock {
    ln1: LayerNorm,
    q_proj: Linear,
    k_proj: Linear,
    v_proj: Linear,
    out_proj: Linear,
    ln2: LayerNorm,
    fc1: Linear,
    fc2: Linear,
    num_heads: usize,
    head_dim: usize,
}

impl TransformerBlock {
    fn load(
        st: &mut SafetensorsFile,
        prefix: &str,
        hidden: usize,
        intermediate: usize,
        num_heads: usize,
        device: &CandleDevice,
    ) -> Result<Self, WeightsError> {
        let head_dim = hidden / num_heads;
        Ok(Self {
            ln1: LayerNorm::load(st, &format!("{prefix}.layer_norm1"), hidden, device)?,
            q_proj: Linear::load(st, &format!("{prefix}.self_attn.q_proj"), hidden, hidden, true, device)?,
            k_proj: Linear::load(st, &format!("{prefix}.self_attn.k_proj"), hidden, hidden, true, device)?,
            v_proj: Linear::load(st, &format!("{prefix}.self_attn.v_proj"), hidden, hidden, true, device)?,
            out_proj: Linear::load(st, &format!("{prefix}.self_attn.out_proj"), hidden, hidden, true, device)?,
            ln2: LayerNorm::load(st, &format!("{prefix}.layer_norm2"), hidden, device)?,
            fc1: Linear::load(st, &format!("{prefix}.mlp.fc1"), intermediate, hidden, true, device)?,
            fc2: Linear::load(st, &format!("{prefix}.mlp.fc2"), hidden, intermediate, true, device)?,
            num_heads,
            head_dim,
        })
    }

    fn forward(&self, x: &Tensor, causal_mask: Option<&Tensor>) -> Result<Tensor, candle_core::Error> {
        let (b, seq, hidden) = x.dims3()?;
        let normed = self.ln1.forward(x)?;
        let q = self.q_proj.forward(&normed)?.reshape((b, seq, self.num_heads, self.head_dim))?.transpose(1, 2)?.contiguous()?;
        let k = self.k_proj.forward(&normed)?.reshape((b, seq, self.num_heads, self.head_dim))?.transpose(1, 2)?.contiguous()?;
        let v = self.v_proj.forward(&normed)?.reshape((b, seq, self.num_heads, self.head_dim))?.transpose(1, 2)?.contiguous()?;

        let scale = 1.0f64 / (self.head_dim as f64).sqrt();
        let kt = k.transpose(2, 3)?.contiguous()?;
        let mut attn = (q.matmul(&kt)? * scale)?;
        if let Some(mask) = causal_mask {
            attn = attn.broadcast_add(mask)?;
        }
        // Numerically stable softmax along last axis
        let max_logits = attn.max_keepdim(D::Minus1)?;
        let exp = attn.broadcast_sub(&max_logits)?.exp()?;
        let denom = exp.sum_keepdim(D::Minus1)?;
        let probs = exp.broadcast_div(&denom)?;

        let ctx = probs.matmul(&v)?.transpose(1, 2)?.contiguous()?.reshape((b, seq, hidden))?;
        let attn_out = self.out_proj.forward(&ctx)?;
        let x = (x + attn_out)?;

        let normed2 = self.ln2.forward(&x)?;
        let mlp_hidden = self.fc1.forward(&normed2)?.gelu_erf()?;
        let mlp_out = self.fc2.forward(&mlp_hidden)?;
        x + mlp_out
    }
}

struct VisionTower {
    device: CandleDevice,
    class_embedding: Tensor,
    patch_weight: Tensor,
    position_embedding: Tensor,
    pre_ln: LayerNorm,
    blocks: Vec<TransformerBlock>,
    post_ln: LayerNorm,
    projection: Linear,
    patch_size: usize,
    hidden: usize,
}

struct TextTower {
    device: CandleDevice,
    token_embedding: Tensor,
    position_embedding: Tensor,
    blocks: Vec<TransformerBlock>,
    final_ln: LayerNorm,
    projection: Linear,
    causal_mask: Tensor,
}

struct DeviceTowers {
    vision: VisionTower,
    text: TextTower,
}

#[derive(Debug, Clone, Copy)]
struct ArchSpec {
    embed_dim: usize,
    vision_hidden: usize,
    vision_intermediate: usize,
    vision_layers: usize,
    vision_heads: usize,
    patch_size: usize,
    num_positions: usize,
    vocab_size: usize,
    context_len: usize,
    text_hidden: usize,
    text_intermediate: usize,
    text_layers: usize,
    text_heads: usize,
}

/// The attention head count of a `tower` ("vision" or "text") `hidden` wide: [`HEAD_DIM`] per head. A width that is
/// not a multiple of it is refused, not guessed at: a wrong head count loads cleanly (no tensor shape involves it) and
/// gives wrong embeddings, on the CPU and the GPU alike, so no agreement check could catch it.
fn infer_heads(hidden: usize, tower: &str) -> Result<usize, ClipError> {
    if hidden == 0 || !hidden.is_multiple_of(HEAD_DIM) {
        return Err(ClipError::InvalidArchitecture(format!(
            "the {tower} tower is {hidden} wide, which is not a multiple of {HEAD_DIM}: this loader reads the attention head count as \
             width / {HEAD_DIM} (as every released CLIP ViT-B and ViT-L does) and cannot use a checkpoint built with another head size"
        )));
    }
    Ok(hidden / HEAD_DIM)
}

fn infer_arch(st: &SafetensorsFile, manifest: &ModelManifest) -> Result<ArchSpec, ClipError> {
    let vp = st.info("visual_projection.weight").ok_or_else(|| ClipError::Weights(WeightsError::MissingTensor("visual_projection.weight".into())))?;
    if vp.shape.len() != 2 {
        return Err(ClipError::InvalidArchitecture("visual_projection.weight must be rank 2".into()));
    }
    let embed_dim = vp.shape[0];
    let vision_hidden = vp.shape[1];
    if embed_dim != manifest.embed_dim as usize {
        return Err(ClipError::InvalidArchitecture(format!("visual_projection embed_dim {embed_dim} != manifest embed_dim {}", manifest.embed_dim)));
    }

    let patch = st
        .info("vision_model.embeddings.patch_embedding.weight")
        .ok_or_else(|| ClipError::Weights(WeightsError::MissingTensor("vision_model.embeddings.patch_embedding.weight".into())))?;
    if patch.shape.len() != 4 || patch.shape[0] != vision_hidden || patch.shape[1] != 3 || patch.shape[2] != patch.shape[3] {
        return Err(ClipError::InvalidArchitecture(format!("invalid patch_embedding shape {:?}", patch.shape)));
    }
    let patch_size = patch.shape[2];
    if patch_size == 0 || !(manifest.input.width as usize).is_multiple_of(patch_size) || !(manifest.input.height as usize).is_multiple_of(patch_size)
    {
        return Err(ClipError::InvalidArchitecture(format!(
            "input {}x{} is not divisible by patch_size {patch_size}",
            manifest.input.width, manifest.input.height
        )));
    }
    let grid_w = (manifest.input.width as usize) / patch_size;
    let grid_h = (manifest.input.height as usize) / patch_size;
    let num_positions = 1 + grid_w * grid_h;

    let mut vision_layers = 0usize;
    while st.contains(&format!("vision_model.encoder.layers.{vision_layers}.self_attn.q_proj.weight")) {
        vision_layers += 1;
    }
    if vision_layers == 0 {
        return Err(ClipError::InvalidArchitecture("no vision_model.encoder.layers found".into()));
    }
    let v_fc1 = st
        .info("vision_model.encoder.layers.0.mlp.fc1.weight")
        .ok_or_else(|| ClipError::Weights(WeightsError::MissingTensor("vision_model.encoder.layers.0.mlp.fc1.weight".into())))?;
    let vision_intermediate = v_fc1.shape.first().copied().unwrap_or(0);
    let vision_heads = infer_heads(vision_hidden, "vision")?;

    let tok_emb = st
        .info("text_model.embeddings.token_embedding.weight")
        .ok_or_else(|| ClipError::Weights(WeightsError::MissingTensor("text_model.embeddings.token_embedding.weight".into())))?;
    if tok_emb.shape.len() != 2 {
        return Err(ClipError::InvalidArchitecture("text_model.embeddings.token_embedding.weight must be rank 2".into()));
    }
    let vocab_size = tok_emb.shape[0];
    let text_hidden = tok_emb.shape[1];

    let pos_emb = st
        .info("text_model.embeddings.position_embedding.weight")
        .ok_or_else(|| ClipError::Weights(WeightsError::MissingTensor("text_model.embeddings.position_embedding.weight".into())))?;
    if pos_emb.shape.len() != 2 || pos_emb.shape[1] != text_hidden {
        return Err(ClipError::InvalidArchitecture("invalid text position_embedding shape".into()));
    }
    let context_len = pos_emb.shape[0];
    if context_len == 0 || context_len > MAX_CONTEXT_LEN {
        return Err(ClipError::InvalidArchitecture(format!("the text tower has {context_len} positions (expected 1..={MAX_CONTEXT_LEN})")));
    }

    let mut text_layers = 0usize;
    while st.contains(&format!("text_model.encoder.layers.{text_layers}.self_attn.q_proj.weight")) {
        text_layers += 1;
    }
    if text_layers == 0 {
        return Err(ClipError::InvalidArchitecture("no text_model.encoder.layers found".into()));
    }
    let t_fc1 = st
        .info("text_model.encoder.layers.0.mlp.fc1.weight")
        .ok_or_else(|| ClipError::Weights(WeightsError::MissingTensor("text_model.encoder.layers.0.mlp.fc1.weight".into())))?;
    let text_intermediate = t_fc1.shape.first().copied().unwrap_or(0);
    let text_heads = infer_heads(text_hidden, "text")?;

    Ok(ArchSpec {
        embed_dim,
        vision_hidden,
        vision_intermediate,
        vision_layers,
        vision_heads,
        patch_size,
        num_positions,
        vocab_size,
        context_len,
        text_hidden,
        text_intermediate,
        text_layers,
        text_heads,
    })
}

fn load_vision_tower(st: &mut SafetensorsFile, arch: ArchSpec, device: CandleDevice) -> Result<VisionTower, WeightsError> {
    let class_embedding = st.load_tensor("vision_model.embeddings.class_embedding", &[arch.vision_hidden], &device)?;
    let patch_weight =
        st.load_tensor("vision_model.embeddings.patch_embedding.weight", &[arch.vision_hidden, 3, arch.patch_size, arch.patch_size], &device)?;
    let position_embedding =
        st.load_tensor("vision_model.embeddings.position_embedding.weight", &[arch.num_positions, arch.vision_hidden], &device)?;
    let pre_ln = LayerNorm::load(st, "vision_model.pre_layrnorm", arch.vision_hidden, &device)?;
    let mut vision_blocks = Vec::with_capacity(arch.vision_layers);
    for i in 0..arch.vision_layers {
        vision_blocks.push(TransformerBlock::load(
            st,
            &format!("vision_model.encoder.layers.{i}"),
            arch.vision_hidden,
            arch.vision_intermediate,
            arch.vision_heads,
            &device,
        )?);
    }
    let post_ln = LayerNorm::load(st, "vision_model.post_layernorm", arch.vision_hidden, &device)?;
    let visual_projection = Linear::load(st, "visual_projection", arch.embed_dim, arch.vision_hidden, false, &device)?;

    Ok(VisionTower {
        device,
        class_embedding,
        patch_weight,
        position_embedding,
        pre_ln,
        blocks: vision_blocks,
        post_ln,
        projection: visual_projection,
        patch_size: arch.patch_size,
        hidden: arch.vision_hidden,
    })
}

fn load_text_tower(st: &mut SafetensorsFile, arch: ArchSpec, device: CandleDevice) -> Result<TextTower, WeightsError> {
    let token_embedding = st.load_tensor("text_model.embeddings.token_embedding.weight", &[arch.vocab_size, arch.text_hidden], &device)?;
    let text_position_embedding =
        st.load_tensor("text_model.embeddings.position_embedding.weight", &[arch.context_len, arch.text_hidden], &device)?;
    let mut text_blocks = Vec::with_capacity(arch.text_layers);
    for i in 0..arch.text_layers {
        text_blocks.push(TransformerBlock::load(
            st,
            &format!("text_model.encoder.layers.{i}"),
            arch.text_hidden,
            arch.text_intermediate,
            arch.text_heads,
            &device,
        )?);
    }
    let final_ln = LayerNorm::load(st, "text_model.final_layer_norm", arch.text_hidden, &device)?;
    let text_projection = Linear::load(st, "text_projection", arch.embed_dim, arch.text_hidden, false, &device)?;

    let cells = arch
        .context_len
        .checked_mul(arch.context_len)
        .ok_or_else(|| WeightsError::Device { name: "causal_mask".into(), message: "the text context is too long".into() })?;
    let mut mask_vals = vec![0.0f32; cells];
    for q in 0..arch.context_len {
        for k in (q + 1)..arch.context_len {
            if let Some(slot) = mask_vals.get_mut(q * arch.context_len + k) {
                *slot = -1.0e9;
            }
        }
    }
    let causal_mask = Tensor::from_vec(mask_vals, (1, 1, arch.context_len, arch.context_len), &device)
        .map_err(|e| WeightsError::Device { name: "causal_mask".into(), message: e.to_string() })?;

    Ok(TextTower {
        device,
        token_embedding,
        position_embedding: text_position_embedding,
        blocks: text_blocks,
        final_ln,
        projection: text_projection,
        causal_mask,
    })
}

fn load_towers(weights_path: &Path, arch: ArchSpec, device: CandleDevice) -> Result<DeviceTowers, WeightsError> {
    let mut st = SafetensorsFile::open(weights_path)?;
    let vision = load_vision_tower(&mut st, arch, device.clone())?;
    let text = load_text_tower(&mut st, arch, device)?;
    Ok(DeviceTowers { vision, text })
}

fn flat(t: &Tensor) -> Result<Vec<f32>, String> {
    t.flatten_all().and_then(|t| t.to_vec1::<f32>()).map_err(|e| e.to_string())
}

/// A linear layer's weight back in `[out, in]` order, and its bias (zeros when it has none).
fn linear_weights(l: &Linear) -> Result<(Vec<f32>, Vec<f32>), String> {
    let w = l.weight_t.t().and_then(|t| t.contiguous()).map_err(|e| e.to_string())?;
    let out = l.weight_t.dims().get(1).copied().unwrap_or(0);
    let b = match &l.bias {
        Some(b) => flat(b)?,
        None => vec![0.0; out],
    };
    Ok((flat(&w)?, b))
}

/// A tower's blocks as plain weights for an [`Accelerator`].
fn blocks_weights(blocks: &[TransformerBlock]) -> Result<Vec<BlockWeights>, String> {
    let mut out = Vec::with_capacity(blocks.len());
    for b in blocks {
        let (q_w, q_b) = linear_weights(&b.q_proj)?;
        let (k_w, k_b) = linear_weights(&b.k_proj)?;
        let (v_w, v_b) = linear_weights(&b.v_proj)?;
        let (o_w, o_b) = linear_weights(&b.out_proj)?;
        let (fc1_w, fc1_b) = linear_weights(&b.fc1)?;
        let (fc2_w, fc2_b) = linear_weights(&b.fc2)?;
        out.push(BlockWeights {
            ln1_w: flat(&b.ln1.weight)?,
            ln1_b: flat(&b.ln1.bias)?,
            q_w,
            q_b,
            k_w,
            k_b,
            v_w,
            v_b,
            o_w,
            o_b,
            ln2_w: flat(&b.ln2.weight)?,
            ln2_b: flat(&b.ln2.bias)?,
            fc1_w,
            fc1_b,
            fc2_w,
            fc2_b,
        });
    }
    Ok(out)
}

fn vision_tower_weights(v: &VisionTower, arch: ArchSpec, manifest: &ModelManifest) -> Result<VisionTowerWeights, String> {
    Ok(VisionTowerWeights {
        hidden: arch.vision_hidden,
        intermediate: arch.vision_intermediate,
        heads: arch.vision_heads,
        eps: LAYER_NORM_EPS as f32,
        embed_dim: arch.embed_dim,
        patch_size: arch.patch_size,
        num_positions: arch.num_positions,
        img_w: manifest.input.width as usize,
        img_h: manifest.input.height as usize,
        patch_weight: flat(&v.patch_weight)?,
        class_embedding: flat(&v.class_embedding)?,
        position_embedding: flat(&v.position_embedding)?,
        pre_ln_w: flat(&v.pre_ln.weight)?,
        pre_ln_b: flat(&v.pre_ln.bias)?,
        blocks: blocks_weights(&v.blocks)?,
        post_ln_w: flat(&v.post_ln.weight)?,
        post_ln_b: flat(&v.post_ln.bias)?,
        projection: linear_weights(&v.projection)?.0,
    })
}

fn text_tower_weights(t: &TextTower, arch: ArchSpec) -> Result<TextTowerWeights, String> {
    Ok(TextTowerWeights {
        hidden: arch.text_hidden,
        intermediate: arch.text_intermediate,
        heads: arch.text_heads,
        eps: LAYER_NORM_EPS as f32,
        embed_dim: arch.embed_dim,
        vocab_size: arch.vocab_size,
        context_len: arch.context_len,
        token_embedding: flat(&t.token_embedding)?,
        position_embedding: flat(&t.position_embedding)?,
        blocks: blocks_weights(&t.blocks)?,
        final_ln_w: flat(&t.final_ln.weight)?,
        final_ln_b: flat(&t.final_ln.bias)?,
        projection: linear_weights(&t.projection)?.0,
    })
}

fn run_cpu_vision(vision: &VisionTower, flat_chw: &[f32], b: usize, h: usize, w: usize, ctx: Option<&Ctx>) -> Result<Vec<f32>, JobError> {
    let map_err = |e: candle_core::Error| JobError::Failed(e.to_string());
    let x = Tensor::from_slice(flat_chw, (b, 3, h, w), &vision.device).map_err(map_err)?;
    let patches = x
        .conv2d(&vision.patch_weight, 0, vision.patch_size, 1, 1)
        .and_then(|t| t.flatten_from(2))
        .and_then(|t| t.transpose(1, 2))
        .and_then(|t| t.contiguous())
        .map_err(map_err)?;

    let cls = vision
        .class_embedding
        .reshape((1, 1, vision.hidden))
        .and_then(|t| t.broadcast_as((b, 1, vision.hidden)))
        .and_then(|t| t.contiguous())
        .map_err(map_err)?;

    let pos = vision.position_embedding.unsqueeze(0).map_err(map_err)?;
    let mut hidden =
        Tensor::cat(&[&cls, &patches], 1).and_then(|t| t.broadcast_add(&pos)).and_then(|t| vision.pre_ln.forward(&t)).map_err(map_err)?;

    for block in &vision.blocks {
        if let Some(c) = ctx {
            c.check()?;
        }
        hidden = block.forward(&hidden, None).map_err(map_err)?;
    }

    let projected = hidden
        .narrow(1, 0, 1)
        .and_then(|t| t.squeeze(1))
        .and_then(|t| vision.post_ln.forward(&t))
        .and_then(|t| vision.projection.forward(&t))
        .map_err(map_err)?;
    flat(&projected).map_err(JobError::Failed)
}

fn run_cpu_text(
    text_tower: &TextTower,
    flat_ids: &[u32],
    eot: &[u32],
    b: usize,
    seq: usize,
    hidden_dim: usize,
    ctx: Option<&Ctx>,
) -> Result<Vec<f32>, JobError> {
    let map_err = |e: candle_core::Error| JobError::Failed(e.to_string());
    let ids_tensor = Tensor::from_slice(flat_ids, (b * seq,), &text_tower.device).map_err(map_err)?;
    let tok_emb = text_tower.token_embedding.index_select(&ids_tensor, 0).and_then(|t| t.reshape((b, seq, hidden_dim))).map_err(map_err)?;
    let pos = text_tower.position_embedding.unsqueeze(0).map_err(map_err)?;
    let mut hidden = tok_emb.broadcast_add(&pos).map_err(map_err)?;

    for block in &text_tower.blocks {
        if let Some(c) = ctx {
            c.check()?;
        }
        hidden = block.forward(&hidden, Some(&text_tower.causal_mask)).map_err(map_err)?;
    }

    let normed = text_tower.final_ln.forward(&hidden).map_err(map_err)?;
    let mut rows = Vec::with_capacity(b);
    for (row, &eos_idx) in eot.iter().enumerate() {
        let r = normed.narrow(0, row, 1).and_then(|t| t.narrow(1, eos_idx as usize, 1)).and_then(|t| t.squeeze(1)).map_err(map_err)?;
        rows.push(r);
    }
    let pooled = Tensor::cat(&rows, 0).map_err(map_err)?;
    let projected = text_tower.projection.forward(&pooled).map_err(map_err)?;
    flat(&projected).map_err(JobError::Failed)
}

/// A runner from `factory` for `weights`, once it agrees with the CPU (`cpu`) on a test input.
fn check_accel(
    factory: &AccelFactory,
    weights: &TowerWeights,
    run_gpu: impl FnOnce(&dyn Accelerator) -> Result<Vec<f32>, String>,
    cpu: impl FnOnce() -> Result<Vec<f32>, String>,
) -> Result<Arc<dyn Accelerator>, String> {
    let acc =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| factory(weights))).unwrap_or_else(|_| Err("making the GPU runner failed".into()))?;
    let want = cpu()?;
    let got = run_gpu(&*acc)?;
    agree(&got, &want)?;
    log::info!("clip: full tower on {} (checked against the CPU)", acc.device());
    Ok(acc)
}

/// Every token id in `vocab.json` must name a row of the text tower's token embedding: the CPU refuses an id past the
/// end, but the GPU kernel reads one as a zero embedding, so a vocabulary that doesn't belong to the weights would give
/// different (and silently wrong) answers on the two.
fn check_vocab_fits(vocab_json: &[u8], rows: usize) -> Result<(), ClipError> {
    let vocab: std::collections::HashMap<String, u32> =
        serde_json::from_slice(vocab_json).map_err(|e| TokenizerError::InvalidVocab(e.to_string()))?;
    match vocab.values().copied().max() {
        Some(max) if !usize::try_from(max).is_ok_and(|m| m < rows) => Err(ClipError::InvalidArchitecture(format!(
            "{VOCAB_FILE} has token id {max}, but the text tower's token embedding has only {rows} rows: the vocabulary is not this model's"
        ))),
        _ => Ok(()),
    }
}

/// Loaded CLIP ViT + Text encoder ready for [`crate::Queue`] execution.
pub struct Clip {
    manifest: ModelManifest,
    weights_path: std::path::PathBuf,
    arch: ArchSpec,
    tokenizer: Tokenizer,
    cpu_vision: Mutex<Option<Arc<VisionTower>>>,
    cpu_text: Mutex<Option<Arc<TextTower>>>,
    /// Makes the GPU runner for a tower ([`Clip::with_accelerator`]).
    accel: Option<AccelFactory>,
    /// Each tower's GPU runner once made and checked. A failure is not kept: the queue asks for the GPU again after
    /// [`crate::Queue::set_preference`], and that has to be able to work.
    gpu_vision: Mutex<Option<Arc<dyn Accelerator>>>,
    gpu_text: Mutex<Option<Arc<dyn Accelerator>>>,
}

impl Clip {
    /// Verify `dir` against its `manifest.json` (checking file sizes and SHA-256 digests) and load the CLIP vision
    /// and text towers plus BPE tokenizer.
    pub fn load(dir: &Path) -> Result<Self, ClipError> {
        Self::open(dir, true)
    }

    /// Open an already-installed model directory (`manifest.json` + exact file sizes + `.safetensors` header + BPE
    /// tokenizer) without re-computing SHA-256 over multi-hundred-megabyte weights on the UI thread, deferring weight
    /// tensor loading to the worker thread on first `encode_images` / `encode_text`.
    pub fn load_lazy(dir: &Path) -> Result<Self, ClipError> {
        Self::open(dir, false)
    }

    /// `load` (`eager`: hash every file, load the CPU towers now) or `load_lazy` (sizes only, towers on first use).
    fn open(dir: &Path, eager: bool) -> Result<Self, ClipError> {
        let manifest = if eager { ModelManifest::verify_dir(dir)? } else { ModelManifest::verify_dir_sizes(dir)? };
        manifest.require_files(&REQUIRED_FILES).map_err(VerifyError::from)?;
        let weights_path = dir.join(WEIGHTS_FILE);
        let st = SafetensorsFile::open(&weights_path)?;
        let arch = infer_arch(&st, &manifest)?;
        drop(st);

        let vocab_bytes = crate::tokenizer::read_bounded(&dir.join(VOCAB_FILE))?;
        let merges_str = crate::tokenizer::read_bounded_text(&dir.join(MERGES_FILE))?;
        let tokenizer = Tokenizer::from_json_and_merges(&vocab_bytes, &merges_str, arch.context_len)?;
        check_vocab_fits(&vocab_bytes, arch.vocab_size)?;
        let (cpu_vision, cpu_text) = if eager {
            let cpu = load_towers(&weights_path, arch, CandleDevice::Cpu)?;
            (Some(Arc::new(cpu.vision)), Some(Arc::new(cpu.text)))
        } else {
            (None, None)
        };

        Ok(Self {
            manifest,
            weights_path,
            arch,
            tokenizer,
            cpu_vision: Mutex::new(cpu_vision),
            cpu_text: Mutex::new(cpu_text),
            accel: None,
            gpu_vision: Mutex::new(None),
            gpu_text: Mutex::new(None),
        })
    }

    /// Run the towers' transformer blocks with `factory`'s runner when a job is on the GPU. Without one, GPU jobs fail
    /// with [`JobError::Device`] and the queue moves them to the CPU, saying why.
    pub fn with_accelerator(mut self, factory: AccelFactory) -> Self {
        self.accel = Some(factory);
        self
    }

    /// The GPU runner for one tower, made (and checked against the CPU) on first use, and again on the next use after
    /// a failure.
    fn ensure_gpu(&self, text: bool) -> Result<Arc<dyn Accelerator>, JobError> {
        let slot = if text { &self.gpu_text } else { &self.gpu_vision };
        let mut guard = slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(acc) = guard.as_ref() {
            return Ok(Arc::clone(acc));
        }
        match self.make_gpu(text) {
            Ok(acc) => {
                *guard = Some(Arc::clone(&acc));
                Ok(acc)
            }
            Err(why) => {
                log::warn!("clip: the {} tower stays on the CPU: {why}", if text { "text" } else { "vision" });
                Err(JobError::Device(why))
            }
        }
    }

    fn make_gpu(&self, text: bool) -> Result<Arc<dyn Accelerator>, String> {
        let factory = self.accel.as_ref().ok_or("no GPU runner for CLIP in this build")?;
        let to_s = |e: JobError| match e {
            JobError::Device(s) | JobError::Failed(s) => s,
            JobError::Cancelled => "cancelled".into(),
        };
        // A full-tower test input through the CPU and GPU: two items (so batched indexing is covered too), checked before the runner is trusted.
        if text {
            let t = self.ensure_cpu_text().map_err(to_s)?;
            let w = TowerWeights::Text(text_tower_weights(&t, self.arch)?);
            let seq = self.arch.context_len;
            let vocab = self.arch.vocab_size.max(1);
            let ids: Vec<u32> = (0..2 * seq).map(|i| ((i * 7 + 1) % vocab) as u32).collect();
            let eot = [((seq / 2).min(seq.saturating_sub(1))) as u32, seq.saturating_sub(1) as u32];
            check_accel(
                factory,
                &w,
                |acc| acc.run_text(&ids, &eot, 2, seq),
                || run_cpu_text(&t, &ids, &eot, 2, seq, self.arch.text_hidden, None).map_err(to_s),
            )
        } else {
            let v = self.ensure_cpu_vision().map_err(to_s)?;
            let w = TowerWeights::Vision(vision_tower_weights(&v, self.arch, &self.manifest)?);
            let (h, img_w) = (self.manifest.input.height as usize, self.manifest.input.width as usize);
            let n = 3usize.checked_mul(h).and_then(|x| x.checked_mul(img_w)).ok_or("vision input too large")?;
            let img: Vec<f32> = (0..2 * n).map(|i| ((i as f32) * 0.618).sin()).collect();
            check_accel(factory, &w, |acc| acc.run_vision(&img, 2, h, img_w), || run_cpu_vision(&v, &img, 2, h, img_w, None).map_err(to_s))
        }
    }

    fn ensure_cpu_vision(&self) -> Result<Arc<VisionTower>, JobError> {
        let mut guard = self.cpu_vision.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(v) = guard.as_ref() {
            return Ok(Arc::clone(v));
        }
        let mut st = SafetensorsFile::open(&self.weights_path).map_err(|e| JobError::Failed(e.to_string()))?;
        let tower = Arc::new(load_vision_tower(&mut st, self.arch, CandleDevice::Cpu).map_err(|e| JobError::Failed(e.to_string()))?);
        *guard = Some(Arc::clone(&tower));
        Ok(tower)
    }

    fn ensure_cpu_text(&self) -> Result<Arc<TextTower>, JobError> {
        let mut guard = self.cpu_text.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(t) = guard.as_ref() {
            return Ok(Arc::clone(t));
        }
        let mut st = SafetensorsFile::open(&self.weights_path).map_err(|e| JobError::Failed(e.to_string()))?;
        let tower = Arc::new(load_text_tower(&mut st, self.arch, CandleDevice::Cpu).map_err(|e| JobError::Failed(e.to_string()))?);
        *guard = Some(Arc::clone(&tower));
        Ok(tower)
    }

    fn forward_images_on(&self, batch: &[RgbImage], ctx: &Ctx, gpu: Option<&dyn Accelerator>) -> Result<Vec<Vec<f32>>, JobError> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let b = batch.len();
        let h = self.manifest.input.height as usize;
        let w = self.manifest.input.width as usize;
        let plane = 3 * h * w;
        let mut flat = Vec::with_capacity(b * plane);
        for img in batch {
            ctx.check()?;
            let chw = preprocess_image(img, &self.manifest.input)?;
            flat.extend_from_slice(&chw);
        }

        let raw = if let Some(acc) = gpu {
            ctx.check()?;
            acc.run_vision(&flat, b, h, w).map_err(JobError::Device)?
        } else {
            let vision = self.ensure_cpu_vision()?;
            run_cpu_vision(&vision, &flat, b, h, w, Some(ctx))?
        };
        if raw.len() != b * self.arch.embed_dim {
            return Err(tower_error(gpu.is_some(), format!("vision encoder returned {} values, expected {}", raw.len(), b * self.arch.embed_dim)));
        }

        let mut out = Vec::with_capacity(b);
        for chunk in raw.chunks_exact(self.arch.embed_dim) {
            let mut vec = chunk.to_vec();
            if !l2_normalize(&mut vec) {
                // from the GPU it is the device's fault (a driver passing the check on its test input, then not on a
                // photo): the CPU takes over instead of the photo failing
                return Err(tower_error(gpu.is_some(), "vision encoder produced non-finite or zero-norm embedding".into()));
            }
            out.push(vec);
        }
        Ok(out)
    }

    fn forward_text_on(&self, text: &str, ctx: &Ctx, gpu: Option<&dyn Accelerator>) -> Result<Vec<f32>, JobError> {
        ctx.check()?;
        let seq = self.arch.context_len;
        let prompts = text_prompts(text, seq);
        let b = prompts.len().max(1);
        let mut flat_ids = Vec::with_capacity(b * seq);
        let mut eos_indices = Vec::with_capacity(b);
        for p in &prompts {
            let encoded = self.tokenizer.encode(p);
            eos_indices.push(encoded.eos_index.min(seq.saturating_sub(1)) as u32);
            flat_ids.extend_from_slice(&encoded.ids);
        }

        let raw = if let Some(acc) = gpu {
            ctx.check()?;
            acc.run_text(&flat_ids, &eos_indices, b, seq).map_err(JobError::Device)?
        } else {
            let text_tower = self.ensure_cpu_text()?;
            run_cpu_text(&text_tower, &flat_ids, &eos_indices, b, seq, self.arch.text_hidden, Some(ctx))?
        };
        if raw.len() != b * self.arch.embed_dim {
            return Err(tower_error(gpu.is_some(), format!("text encoder returned {} values, expected {}", raw.len(), b * self.arch.embed_dim)));
        }

        let mut sum = vec![0.0f32; self.arch.embed_dim];
        for chunk in raw.chunks_exact(self.arch.embed_dim) {
            let mut vec = chunk.to_vec();
            if !l2_normalize(&mut vec) {
                return Err(tower_error(gpu.is_some(), "text encoder produced non-finite or zero-norm embedding".into()));
            }
            for (s, &v) in sum.iter_mut().zip(vec.iter()) {
                *s += v;
            }
        }
        if !l2_normalize(&mut sum) {
            return Err(JobError::Failed("text encoder produced non-finite or zero-norm embedding".into()));
        }
        Ok(sum)
    }

    /// Write a tiny, deterministic CLIP checkpoint directory (`manifest.json`, `model.safetensors`, `vocab.json`,
    /// `merges.txt`) to `dir` for tests.
    ///
    /// The synthetic weights are constructed so that warm/red images and queries containing `"sunset"` or `"warm"`
    /// align along embedding axis 0 (`+1`), while cool/blue images and queries containing `"ocean"` or `"blue"` align
    /// along embedding axis 1 (`+1`).
    pub fn write_synthetic_dir(dir: &Path, model_id: &str) -> Result<ModelManifest, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        // One 64-wide head: the narrowest width the loader accepts ([`HEAD_DIM`]).
        let d = HEAD_DIM;
        let inter = 16usize;
        let embed_dim = 4usize;
        let patch = 8usize;
        let input_px = 16usize;
        let num_pos = 1 + (input_px / patch) * (input_px / patch);
        let vocab_size = 16usize;
        let ctx_len = 8usize;

        let zeros_d = vec![0.0f32; d];
        let ones_d = vec![1.0f32; d];
        let zeros_dd = vec![0.0f32; d * d];
        let zeros_inter_d = vec![0.0f32; inter * d];
        let zeros_d_inter = vec![0.0f32; d * inter];
        let zeros_inter = vec![0.0f32; inter];
        let zeros_pos = vec![0.0f32; num_pos * d];

        // Patch embedding `[d, 3, patch, patch]`:
        // Make attention V/out add patch channel averages into CLS token via uniform attention.
        // Specifically: channel 0 (R) maps to dim 0, channel 2 (B) maps to dim 1.
        let mut patch_w = vec![0.0f32; d * 3 * patch * patch];
        let scale = 1.0f32 / ((patch * patch) as f32);
        for p in 0..(patch * patch) {
            patch_w[p] = scale;
            patch_w[3 * patch * patch + 2 * patch * patch + p] = scale;
        }

        // In the transformer block, let `v_proj` and `out_proj` be identity on dims 0..2 so the uniform
        // attention over `[CLS, patch_0..patch_3]` averages the patch R/B signals into the CLS token.
        let mut v_proj_w = vec![0.0f32; d * d];
        let mut out_proj_w = vec![0.0f32; d * d];
        v_proj_w[0] = 1.0;
        v_proj_w[d + 1] = 1.0;
        out_proj_w[0] = 1.0;
        out_proj_w[d + 1] = 1.0;

        // Visual projection `[embed_dim, d]`: map dim 0 -> axis 0, dim 1 -> axis 1
        let mut vis_proj = vec![0.0f32; embed_dim * d];
        vis_proj[0] = 1.0;
        vis_proj[d + 1] = 1.0;

        let mut cls_emb = vec![0.0f32; d];
        cls_emb[2] = 0.1;
        cls_emb[3] = -0.1;

        let mut tok_emb = vec![0.0f32; vocab_size * d];
        for tok in 0..vocab_size {
            tok_emb[tok * d + 2] = 0.1;
            tok_emb[tok * d + 3] = -0.1;
        }
        // Token 1 = "sunset</w>", Token 2 = "warm</w>" -> strong +dim 0
        tok_emb[d] = 2.0;
        tok_emb[2 * d] = 2.0;
        // Token 3 = "ocean</w>", Token 4 = "blue</w>" -> strong +dim 1
        tok_emb[3 * d + 1] = 2.0;
        tok_emb[4 * d + 1] = 2.0;

        let zeros_tpos = vec![0.0f32; ctx_len * d];
        let mut text_proj = vec![0.0f32; embed_dim * d];
        text_proj[0] = 1.0;
        text_proj[d + 1] = 1.0;
        // Map dim 2 (carried by the SOT/EOT residual) to axis 2 so unknown queries still
        // normalize to a valid unit vector orthogonal to image axes 0 and 1.
        text_proj[2 * d + 2] = 0.2;

        let st_bytes = encode_f32_safetensors(&[
            ("vision_model.embeddings.class_embedding", &[d], &cls_emb),
            ("vision_model.embeddings.patch_embedding.weight", &[d, 3, patch, patch], &patch_w),
            ("vision_model.embeddings.position_embedding.weight", &[num_pos, d], &zeros_pos),
            ("vision_model.pre_layrnorm.weight", &[d], &ones_d),
            ("vision_model.pre_layrnorm.bias", &[d], &zeros_d),
            ("vision_model.encoder.layers.0.layer_norm1.weight", &[d], &ones_d),
            ("vision_model.encoder.layers.0.layer_norm1.bias", &[d], &zeros_d),
            ("vision_model.encoder.layers.0.self_attn.q_proj.weight", &[d, d], &zeros_dd),
            ("vision_model.encoder.layers.0.self_attn.q_proj.bias", &[d], &zeros_d),
            ("vision_model.encoder.layers.0.self_attn.k_proj.weight", &[d, d], &zeros_dd),
            ("vision_model.encoder.layers.0.self_attn.k_proj.bias", &[d], &zeros_d),
            ("vision_model.encoder.layers.0.self_attn.v_proj.weight", &[d, d], &v_proj_w),
            ("vision_model.encoder.layers.0.self_attn.v_proj.bias", &[d], &zeros_d),
            ("vision_model.encoder.layers.0.self_attn.out_proj.weight", &[d, d], &out_proj_w),
            ("vision_model.encoder.layers.0.self_attn.out_proj.bias", &[d], &zeros_d),
            ("vision_model.encoder.layers.0.layer_norm2.weight", &[d], &ones_d),
            ("vision_model.encoder.layers.0.layer_norm2.bias", &[d], &zeros_d),
            ("vision_model.encoder.layers.0.mlp.fc1.weight", &[inter, d], &zeros_inter_d),
            ("vision_model.encoder.layers.0.mlp.fc1.bias", &[inter], &zeros_inter),
            ("vision_model.encoder.layers.0.mlp.fc2.weight", &[d, inter], &zeros_d_inter),
            ("vision_model.encoder.layers.0.mlp.fc2.bias", &[d], &zeros_d),
            ("vision_model.post_layernorm.weight", &[d], &ones_d),
            ("vision_model.post_layernorm.bias", &[d], &zeros_d),
            ("visual_projection.weight", &[embed_dim, d], &vis_proj),
            ("text_model.embeddings.token_embedding.weight", &[vocab_size, d], &tok_emb),
            ("text_model.embeddings.position_embedding.weight", &[ctx_len, d], &zeros_tpos),
            ("text_model.encoder.layers.0.layer_norm1.weight", &[d], &ones_d),
            ("text_model.encoder.layers.0.layer_norm1.bias", &[d], &zeros_d),
            ("text_model.encoder.layers.0.self_attn.q_proj.weight", &[d, d], &zeros_dd),
            ("text_model.encoder.layers.0.self_attn.q_proj.bias", &[d], &zeros_d),
            ("text_model.encoder.layers.0.self_attn.k_proj.weight", &[d, d], &zeros_dd),
            ("text_model.encoder.layers.0.self_attn.k_proj.bias", &[d], &zeros_d),
            ("text_model.encoder.layers.0.self_attn.v_proj.weight", &[d, d], &v_proj_w),
            ("text_model.encoder.layers.0.self_attn.v_proj.bias", &[d], &zeros_d),
            ("text_model.encoder.layers.0.self_attn.out_proj.weight", &[d, d], &out_proj_w),
            ("text_model.encoder.layers.0.self_attn.out_proj.bias", &[d], &zeros_d),
            ("text_model.encoder.layers.0.layer_norm2.weight", &[d], &ones_d),
            ("text_model.encoder.layers.0.layer_norm2.bias", &[d], &zeros_d),
            ("text_model.encoder.layers.0.mlp.fc1.weight", &[inter, d], &zeros_inter_d),
            ("text_model.encoder.layers.0.mlp.fc1.bias", &[inter], &zeros_inter),
            ("text_model.encoder.layers.0.mlp.fc2.weight", &[d, inter], &zeros_d_inter),
            ("text_model.encoder.layers.0.mlp.fc2.bias", &[d], &zeros_d),
            ("text_model.final_layer_norm.weight", &[d], &ones_d),
            ("text_model.final_layer_norm.bias", &[d], &zeros_d),
            ("text_projection.weight", &[embed_dim, d], &text_proj),
        ]);

        let st_path = dir.join(WEIGHTS_FILE);
        std::fs::write(&st_path, &st_bytes).map_err(|e| e.to_string())?;
        let (st_size, st_sha) = sha256_file(&st_path, u64::MAX).map_err(|e| e.to_string())?;

        let vocab_json = br#"{
            "<|startoftext|>": 0,
            "sunset</w>": 1,
            "warm</w>": 2,
            "ocean</w>": 3,
            "blue</w>": 4,
            "<|endoftext|>": 5
        }"#;
        let vocab_path = dir.join(VOCAB_FILE);
        std::fs::write(&vocab_path, vocab_json).map_err(|e| e.to_string())?;
        let (vocab_size_bytes, vocab_sha) = sha256_file(&vocab_path, u64::MAX).map_err(|e| e.to_string())?;

        let merges_txt = concat!(
            "#version: 0.2\n",
            "s u\nsu n\nsun s\nsuns e\nsunse t</w>\n",
            "w a\nwa r\nwar m</w>\n",
            "o c\noc e\noce a\nocea n</w>\n",
            "b l\nbl u\nblu e</w>\n"
        );
        let merges_path = dir.join(MERGES_FILE);
        std::fs::write(&merges_path, merges_txt.as_bytes()).map_err(|e| e.to_string())?;
        let (merges_size_bytes, merges_sha) = sha256_file(&merges_path, u64::MAX).map_err(|e| e.to_string())?;

        let manifest = ModelManifest {
            version: MANIFEST_VERSION,
            id: model_id.to_string(),
            name: "Synthetic Test CLIP".into(),
            role: Role::Embedder,
            version_tag: "test-v1".into(),
            embed_dim: embed_dim as u32,
            input: InputSpec { width: input_px as u32, height: input_px as u32, mean: [0.5, 0.5, 0.5], std: [0.5, 0.5, 0.5] },
            files: vec![
                ModelFile { name: WEIGHTS_FILE.into(), sha256: st_sha, size_bytes: st_size },
                ModelFile { name: VOCAB_FILE.into(), sha256: vocab_sha, size_bytes: vocab_size_bytes },
                ModelFile { name: MERGES_FILE.into(), sha256: merges_sha, size_bytes: merges_size_bytes },
            ],
            licence: Licence {
                spdx: "MIT".into(),
                commercial: Commercial::Allowed,
                url: "https://example.invalid/synthetic-clip".into(),
                attribution: "Synthetic test weights (MIT)".into(),
            },
            notes: "Synthetic test encoder".into(),
        };

        let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
        std::fs::write(dir.join(MANIFEST_FILE), manifest_bytes).map_err(|e| e.to_string())?;
        Ok(manifest)
    }
}

/// The texts the text tower embeds for `text` with a context of `context_len` positions: its [`prompt_variants`] when the
/// context is long enough for them (CLIP's own 77 is), else the text as written.
fn text_prompts(text: &str, context_len: usize) -> Vec<String> {
    if context_len >= MIN_CONTEXT_FOR_PROMPT_VARIANTS { prompt_variants(text) } else { vec![text.to_string()] }
}

/// Expand a user search query into zero-shot CLIP photo prompt variants (Radford et al., ICML 2021 §3.1.4).
///
/// CLIP text towers are trained on image captions (`"a photo of …"`); bare nouns (`"human"`, `"dog"`, `"car"`)
/// otherwise sit in a narrower similarity band and can align with text/signage in images. Wrapping bare queries in
/// `"a photo of …"` / `"a photo of a …"` and averaging their unit text embeddings boosts visual matches while
/// pushing unrelated photos well below the filter threshold. A text that already is a caption (it starts with
/// [`PHOTO_PROMPT_PREFIX`], "photo of", "an image of", …) is kept as written.
pub fn prompt_variants(text: &str) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return vec![String::new()];
    }
    let lower = trimmed.to_lowercase();
    for prefix in [PHOTO_PROMPT_PREFIX, "photo of ", "photos of ", "an image of ", "image of ", "a picture of ", "picture of "] {
        if lower.starts_with(prefix) {
            return vec![trimmed.to_string()];
        }
    }
    let has_determiner = ["a ", "an ", "the ", "some ", "two ", "three ", "four ", "many ", "several "].iter().any(|p| lower.starts_with(p));
    let last_word = lower.split_whitespace().last().unwrap_or("");
    let is_plural = matches!(last_word, "people" | "men" | "women" | "children")
        || (last_word.len() > 3 && last_word.ends_with('s') && !last_word.ends_with("ss") && !last_word.ends_with("us"));
    if has_determiner || is_plural {
        if last_word == "people" || last_word == "humans" {
            return vec![format!("{PHOTO_PROMPT_PREFIX}{trimmed}"), format!("{PHOTO_PROMPT_PREFIX}a person")];
        }
        return vec![format!("{PHOTO_PROMPT_PREFIX}{trimmed}")];
    }
    let article = if lower.chars().next().is_some_and(|c| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u')) { "an" } else { "a" };
    vec![format!("{PHOTO_PROMPT_PREFIX}{trimmed}"), format!("{PHOTO_PROMPT_PREFIX}{article} {trimmed}")]
}

impl Encoder for Clip {
    fn manifest(&self) -> &ModelManifest {
        &self.manifest
    }

    fn encode_images(&self, batch: &[RgbImage], ctx: &Ctx) -> Result<Vec<Vec<f32>>, JobError> {
        let gpu = if ctx.device().is_gpu() { Some(self.ensure_gpu(false)?) } else { None };
        self.forward_images_on(batch, ctx, gpu.as_deref())
    }

    fn encode_text(&self, text: &str, ctx: &Ctx) -> Result<Vec<f32>, JobError> {
        let gpu = if ctx.device().is_gpu() { Some(self.ensure_gpu(true)?) } else { None };
        self.forward_text_on(text, ctx, gpu.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::device::Preference;
    use crate::queue::{Config, Job, Outcome, Priority, Queue};
    use crate::store::cosine;

    fn wait_result<T: Send + 'static>(q: &Queue<T>, key: &str) -> T {
        let start = Instant::now();
        loop {
            for f in q.drain() {
                if f.key == key {
                    match f.outcome {
                        Outcome::Done(v) => return v,
                        other => panic!("unexpected job outcome for {key}: {:?}", other.map_unit()),
                    }
                }
            }
            assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {key}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    impl<T> Outcome<T> {
        fn map_unit(&self) -> Outcome<()> {
            match self {
                Outcome::Done(_) => Outcome::Done(()),
                Outcome::Failed(e) => Outcome::Failed(e.clone()),
                Outcome::Cancelled => Outcome::Cancelled,
            }
        }
    }

    #[test]
    fn loads_synthetic_clip_and_separates_warm_vs_cool_on_queue() {
        let dir = std::env::temp_dir().join(format!("lcc-ml-clip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let manifest = Clip::write_synthetic_dir(&dir, "clip-vit-b32-laion2b").unwrap();
        let clip = Arc::new(Clip::load(&dir).unwrap());
        assert_eq!(clip.manifest(), &manifest);

        let q = Queue::new(Config { preference: Preference::Cpu, ..Config::default() }, Box::new(|| Err("cpu test".into())), None);

        let mut red_rgb = Vec::with_capacity(16 * 16 * 3);
        let mut blue_rgb = Vec::with_capacity(16 * 16 * 3);
        for _ in 0..(16 * 16) {
            red_rgb.extend_from_slice(&[250, 30, 20]);
            blue_rgb.extend_from_slice(&[20, 40, 250]);
        }
        let red_img = RgbImage::new(16, 16, red_rgb).unwrap();
        let blue_img = RgbImage::new(16, 16, blue_rgb).unwrap();

        let clip_img = Arc::clone(&clip);
        q.submit(
            Job::new("embed-images", move |ctx| clip_img.encode_images(&[red_img.clone(), blue_img.clone()], ctx)).priority(Priority::Interactive),
        )
        .unwrap();
        let img_embs = wait_result(&q, "embed-images");
        assert_eq!(img_embs.len(), 2);

        let q_text = Queue::new(Config { preference: Preference::Cpu, ..Config::default() }, Box::new(|| Err("cpu test".into())), None);
        let clip_sunset = Arc::clone(&clip);
        q_text.submit(Job::new("embed-sunset", move |ctx| clip_sunset.encode_text("sunset", ctx)).priority(Priority::Interactive)).unwrap();
        let sunset_emb = wait_result(&q_text, "embed-sunset");

        let clip_ocean = Arc::clone(&clip);
        q_text.submit(Job::new("embed-ocean", move |ctx| clip_ocean.encode_text("ocean", ctx)).priority(Priority::Interactive)).unwrap();
        let ocean_emb = wait_result(&q_text, "embed-ocean");

        let sunset_red = cosine(&sunset_emb, &img_embs[0]);
        let sunset_blue = cosine(&sunset_emb, &img_embs[1]);
        let ocean_blue = cosine(&ocean_emb, &img_embs[1]);
        let ocean_red = cosine(&ocean_emb, &img_embs[0]);

        assert!(sunset_red > sunset_blue + 0.5, "expected sunset to match red ({sunset_red}) > blue ({sunset_blue})");
        assert!(ocean_blue > ocean_red + 0.5, "expected ocean to match blue ({ocean_blue}) > red ({ocean_red})");

        let lazy_clip = Arc::new(Clip::load_lazy(&dir).unwrap());
        let lazy_sunset = Arc::clone(&lazy_clip);
        q_text.submit(Job::new("lazy-sunset", move |ctx| lazy_sunset.encode_text("sunset", ctx)).priority(Priority::Interactive)).unwrap();
        let lazy_sunset_emb = wait_result(&q_text, "lazy-sunset");
        assert!((cosine(&sunset_emb, &lazy_sunset_emb) - 1.0).abs() < 1e-5);

        let weights_path = dir.join("model.safetensors");
        let mut bytes = std::fs::read(&weights_path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&weights_path, bytes).unwrap();
        assert!(matches!(Clip::load(&dir), Err(ClipError::Verify(VerifyError::HashMismatch { .. }))));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A GPU runner that disagrees with the CPU is never used: the job moves to the CPU, which says why.
    #[test]
    fn a_gpu_runner_that_disagrees_with_the_cpu_falls_back() {
        struct Identity;
        impl Accelerator for Identity {
            fn device(&self) -> String {
                "identity".into()
            }
            fn run_vision(&self, _: &[f32], batch: usize, _: usize, _: usize) -> Result<Vec<f32>, String> {
                Ok(vec![0.0; batch * 4])
            }
            fn run_text(&self, _: &[u32], _: &[u32], batch: usize, _: usize) -> Result<Vec<f32>, String> {
                Ok(vec![0.0; batch * 4])
            }
            fn run_blocks(&self, x: &[f32], _: usize, _: usize) -> Result<Vec<f32>, String> {
                Ok(x.to_vec())
            }
        }
        let dir = std::env::temp_dir().join(format!("lcc-ml-clip-accel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Clip::write_synthetic_dir(&dir, "clip-accel").unwrap();
        let clip =
            Arc::new(Clip::load_lazy(&dir).unwrap().with_accelerator(Arc::new(|_: &TowerWeights| Ok(Arc::new(Identity) as Arc<dyn Accelerator>))));
        let q = Queue::new(Config { preference: Preference::Auto, ..Config::default() }, Box::new(|| Ok("Test GPU".into())), None);
        let c = Arc::clone(&clip);
        q.submit(Job::new("text", move |ctx| c.encode_text("sunset", ctx)).priority(Priority::Interactive)).unwrap();
        let emb = wait_result(&q, "text");
        assert!(emb.iter().all(|v| v.is_finite()));
        let device = q.status().device.unwrap();
        assert!(!device.is_gpu());
        assert!(device.why_cpu.unwrap_or_default().contains("differs"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// CLIP trusts a runner only through `accel::agree`, the ml crate's one GPU-versus-CPU gate: the same inputs give the
    /// same verdicts from `check_accel` as from `agree`, including a non-finite value on either side.
    #[test]
    fn a_runner_is_trusted_only_through_the_shared_gate() {
        struct Fixed;
        impl Accelerator for Fixed {
            fn device(&self) -> String {
                "fixed".into()
            }
        }
        let factory: AccelFactory = Arc::new(|_: &TowerWeights| Ok(Arc::new(Fixed) as Arc<dyn Accelerator>));
        let weights = TowerWeights::Blocks { hidden: 0, intermediate: 0, heads: 0, causal: false, eps: 1e-5, blocks: Vec::new() };
        let tol = crate::accel::AGREEMENT_TOLERANCE;
        let just_over = f32::from_bits(tol.to_bits() + 1);
        let cases: [(Vec<f32>, Vec<f32>); 8] = [
            (vec![0.0, 1.0], vec![0.0, 1.0]),
            (vec![tol], vec![0.0]),
            (vec![just_over], vec![0.0]),
            (vec![f32::NAN], vec![0.0]),
            (vec![f32::INFINITY], vec![f32::INFINITY]),
            (vec![0.0], vec![f32::NAN]),
            (vec![0.0, 0.0], vec![0.0]),
            (vec![], vec![]),
        ];
        for (gpu, cpu) in cases {
            let (g, c) = (gpu.clone(), cpu.clone());
            let verdict = check_accel(&factory, &weights, move |_| Ok(g), move || Ok(c));
            assert_eq!(verdict.is_ok(), agree(&gpu, &cpu).is_ok(), "gpu {gpu:?} cpu {cpu:?}");
        }
        // A runner the factory cannot make, or one that errors, is not trusted either.
        let failing: AccelFactory = Arc::new(|_: &TowerWeights| Err("no device".into()));
        assert!(check_accel(&failing, &weights, |_| Ok(vec![0.0]), || Ok(vec![0.0])).is_err());
        assert!(check_accel(&factory, &weights, |_| Err("kernel failed".into()), || Ok(vec![0.0])).is_err());
    }

    /// A GPU that gives NaN for a photo (after passing its check on the test input) hands the photo to the CPU: the
    /// error is the device's, not the photo's, so the queue retries it there instead of failing it.
    #[test]
    fn a_non_finite_gpu_embedding_is_a_device_error() {
        struct Nan(usize);
        impl Accelerator for Nan {
            fn device(&self) -> String {
                "nan".into()
            }
            fn run_vision(&self, _: &[f32], batch: usize, _: usize, _: usize) -> Result<Vec<f32>, String> {
                Ok(vec![f32::NAN; batch * self.0])
            }
            fn run_text(&self, _: &[u32], _: &[u32], batch: usize, _: usize) -> Result<Vec<f32>, String> {
                Ok(vec![f32::NAN; batch * self.0])
            }
        }
        let dir = std::env::temp_dir().join(format!("lcc-ml-clip-nan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Clip::write_synthetic_dir(&dir, "clip-nan").unwrap();
        let clip = Clip::load(&dir).unwrap();
        let gpu = Nan(clip.arch.embed_dim);
        let img = RgbImage::new(16, 16, vec![128; 16 * 16 * 3]).unwrap();
        let q = Queue::new(Config { preference: Preference::Cpu, ..Config::default() }, Box::new(|| Err("cpu test".into())), None);
        let clip = Arc::new(clip);
        let c = Arc::clone(&clip);
        q.submit(
            Job::new("nan", move |ctx| {
                let image = c.forward_images_on(std::slice::from_ref(&img), ctx, Some(&gpu));
                let text = c.forward_text_on("sunset", ctx, Some(&gpu));
                Ok((matches!(image, Err(JobError::Device(_))), matches!(text, Err(JobError::Device(_)))))
            })
            .priority(Priority::Interactive),
        )
        .unwrap();
        assert_eq!(wait_result(&q, "nan"), (true, true));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_variants_wrap_bare_queries_and_keep_explicit_photo_prompts() {
        assert_eq!(prompt_variants("Human"), vec!["a photo of Human", "a photo of a Human"]);
        assert_eq!(prompt_variants("ocean"), vec!["a photo of ocean", "a photo of an ocean"]);
        assert_eq!(prompt_variants("dogs"), vec!["a photo of dogs"]);
        assert_eq!(prompt_variants("people"), vec!["a photo of people", "a photo of a person"]);
        assert_eq!(prompt_variants("a photo of a cat"), vec!["a photo of a cat"]);
    }

    /// One transformer block's tensors under `prefix`, in HuggingFace names and shapes.
    fn push_block(named: &mut Vec<(String, Vec<usize>, Vec<f32>)>, prefix: &str, d: usize, inter: usize, b: &BlockWeights) {
        for (name, shape, data) in [
            ("layer_norm1.weight", vec![d], &b.ln1_w),
            ("layer_norm1.bias", vec![d], &b.ln1_b),
            ("self_attn.q_proj.weight", vec![d, d], &b.q_w),
            ("self_attn.q_proj.bias", vec![d], &b.q_b),
            ("self_attn.k_proj.weight", vec![d, d], &b.k_w),
            ("self_attn.k_proj.bias", vec![d], &b.k_b),
            ("self_attn.v_proj.weight", vec![d, d], &b.v_w),
            ("self_attn.v_proj.bias", vec![d], &b.v_b),
            ("self_attn.out_proj.weight", vec![d, d], &b.o_w),
            ("self_attn.out_proj.bias", vec![d], &b.o_b),
            ("layer_norm2.weight", vec![d], &b.ln2_w),
            ("layer_norm2.bias", vec![d], &b.ln2_b),
            ("mlp.fc1.weight", vec![inter, d], &b.fc1_w),
            ("mlp.fc1.bias", vec![inter], &b.fc1_b),
            ("mlp.fc2.weight", vec![d, inter], &b.fc2_w),
            ("mlp.fc2.bias", vec![d], &b.fc2_b),
        ] {
            named.push((format!("{prefix}.{name}"), shape, data.clone()));
        }
    }

    /// `v` as a `.safetensors` checkpoint's vision half (HuggingFace names), loaded back as the CPU encoder's tower.
    fn cpu_tower_of(v: &VisionTowerWeights) -> (VisionTower, ArchSpec) {
        let d = v.hidden;
        let mut named: Vec<(String, Vec<usize>, Vec<f32>)> = vec![
            ("vision_model.embeddings.class_embedding".into(), vec![d], v.class_embedding.clone()),
            ("vision_model.embeddings.patch_embedding.weight".into(), vec![d, 3, v.patch_size, v.patch_size], v.patch_weight.clone()),
            ("vision_model.embeddings.position_embedding.weight".into(), vec![v.num_positions, d], v.position_embedding.clone()),
            ("vision_model.pre_layrnorm.weight".into(), vec![d], v.pre_ln_w.clone()),
            ("vision_model.pre_layrnorm.bias".into(), vec![d], v.pre_ln_b.clone()),
            ("vision_model.post_layernorm.weight".into(), vec![d], v.post_ln_w.clone()),
            ("vision_model.post_layernorm.bias".into(), vec![d], v.post_ln_b.clone()),
            ("visual_projection.weight".into(), vec![v.embed_dim, d], v.projection.clone()),
        ];
        for (i, b) in v.blocks.iter().enumerate() {
            push_block(&mut named, &format!("vision_model.encoder.layers.{i}"), d, v.intermediate, b);
        }
        let refs: Vec<(&str, &[usize], &[f32])> = named.iter().map(|(n, s, d)| (n.as_str(), s.as_slice(), d.as_slice())).collect();
        let dir = std::env::temp_dir().join(format!("lcc-ml-onnx-tower-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("model.safetensors");
        std::fs::write(&path, encode_f32_safetensors(&refs)).unwrap();
        let arch = ArchSpec {
            embed_dim: v.embed_dim,
            vision_hidden: d,
            vision_intermediate: v.intermediate,
            vision_layers: v.blocks.len(),
            vision_heads: v.heads,
            patch_size: v.patch_size,
            num_positions: v.num_positions,
            vocab_size: 0,
            context_len: 0,
            text_hidden: 0,
            text_intermediate: 0,
            text_layers: 0,
            text_heads: 0,
        };
        let mut st = SafetensorsFile::open(&path).unwrap();
        let tower = load_vision_tower(&mut st, arch, CandleDevice::Cpu).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        (tower, arch)
    }

    #[test]
    fn the_onnx_export_matches_the_cpu_encoder() {
        let v = crate::onnx::tests::random_tower();
        let (tower, _) = cpu_tower_of(&v);
        let (b, h, w) = (3usize, v.img_h, v.img_w);
        let img: Vec<f32> = (0..b * 3 * h * w).map(|i| ((i as f32) * 0.37).sin()).collect();
        let want = run_cpu_vision(&tower, &img, b, h, w, None).unwrap();
        assert_eq!(want.len(), b * v.embed_dim);
        let bytes = crate::onnx::vision_tower_onnx(&v).unwrap();
        if let Err(e) = lcc_onnxrt::runtime() {
            lcc_testkit::skip!(Model, "no ONNX Runtime library to check the export with ({e}); set {} to one", lcc_brand::env_var("ONNXRUNTIME"));
            return;
        }
        let session = lcc_onnxrt::Session::from_bytes(&bytes, lcc_onnxrt::Want::Cpu { threads: 1 }).unwrap();
        let got = session.run_one(lcc_onnxrt::Tensor::new(vec![b, 3, h, w], img.clone()).unwrap()).unwrap();
        assert_eq!(got.shape, vec![b, v.embed_dim]);
        agree(&got.data, &want).unwrap();
    }
    // ---- loading: what a checkpoint may name, and what its manifest must cover ----

    /// Rewrites `manifest.json` so every listed file's size and SHA-256 match what is on disk now, after `edit`.
    fn repin(dir: &Path, edit: impl FnOnce(&mut ModelManifest)) {
        let mut m = ModelManifest::read_dir(dir).unwrap();
        for f in &mut m.files {
            let (size, sha) = sha256_file(&dir.join(&f.name), u64::MAX).unwrap();
            f.size_bytes = size;
            f.sha256 = sha;
        }
        edit(&mut m);
        std::fs::write(dir.join(MANIFEST_FILE), serde_json::to_vec_pretty(&m).unwrap()).unwrap();
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("lcc-ml-clip-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Just the tensors `infer_arch` reads the shapes of, for a model with `ctx_len` text positions, a `vh`-wide vision
    /// tower and a `th`-wide text tower.
    fn probe_checkpoint(ctx_len: usize, vh: usize, th: usize) -> (std::path::PathBuf, ModelManifest) {
        let (patch, inter, embed, vocab) = (8usize, 4usize, 4usize, 16usize);
        let zeros = |n: usize| vec![0.0f32; n];
        let bytes = encode_f32_safetensors(&[
            ("visual_projection.weight", &[embed, vh], &zeros(embed * vh)),
            ("vision_model.embeddings.patch_embedding.weight", &[vh, 3, patch, patch], &zeros(vh * 3 * patch * patch)),
            ("vision_model.encoder.layers.0.self_attn.q_proj.weight", &[vh, vh], &zeros(vh * vh)),
            ("vision_model.encoder.layers.0.mlp.fc1.weight", &[inter, vh], &zeros(inter * vh)),
            ("text_model.embeddings.token_embedding.weight", &[vocab, th], &zeros(vocab * th)),
            ("text_model.embeddings.position_embedding.weight", &[ctx_len, th], &zeros(ctx_len * th)),
            ("text_model.encoder.layers.0.self_attn.q_proj.weight", &[th, th], &zeros(th * th)),
            ("text_model.encoder.layers.0.mlp.fc1.weight", &[inter, th], &zeros(inter * th)),
        ]);
        let dir = temp_dir(&format!("probe{ctx_len}-{vh}-{th}"));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(WEIGHTS_FILE);
        std::fs::write(&path, bytes).unwrap();
        let manifest = ModelManifest {
            version: MANIFEST_VERSION,
            id: "probe".into(),
            name: "Probe".into(),
            role: Role::Embedder,
            version_tag: "t".into(),
            embed_dim: embed as u32,
            input: InputSpec { width: 16, height: 16, mean: [0.0; 3], std: [1.0; 3] },
            files: vec![ModelFile { name: WEIGHTS_FILE.into(), sha256: "0".repeat(64), size_bytes: 1 }],
            licence: Licence { spdx: "MIT".into(), commercial: Commercial::Allowed, url: String::new(), attribution: String::new() },
            notes: String::new(),
        };
        (path, manifest)
    }

    fn arch_of(ctx_len: usize) -> Result<ArchSpec, ClipError> {
        arch_of_widths(ctx_len, HEAD_DIM, HEAD_DIM)
    }

    fn arch_of_widths(ctx_len: usize, vision_width: usize, text_width: usize) -> Result<ArchSpec, ClipError> {
        let (path, manifest) = probe_checkpoint(ctx_len, vision_width, text_width);
        let st = SafetensorsFile::open(&path).unwrap();
        let arch = infer_arch(&st, &manifest);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        arch
    }

    /// A checkpoint that names a huge text context is an error, not a ~40 GB attention mask: the longest context is
    /// accepted, one more is not, and so is none at all.
    #[test]
    fn the_text_context_a_checkpoint_may_name_is_capped() {
        assert_eq!(arch_of(MAX_CONTEXT_LEN).unwrap().context_len, MAX_CONTEXT_LEN);
        assert_eq!(arch_of(77).unwrap().context_len, 77);
        for ctx in [MAX_CONTEXT_LEN + 1, 100_000] {
            let why = arch_of(ctx).unwrap_err().to_string();
            assert!(why.contains(&ctx.to_string()) && why.contains("positions"), "{why}");
        }
        assert!(matches!(arch_of(0), Err(ClipError::InvalidArchitecture(_))));
    }

    /// The head count is the width over 64, for the widths of the shipped CLIP models; a width that is not a multiple of
    /// 64 is refused with a message naming the tower and the rule, not given 4 or 1 heads.
    #[test]
    fn attention_heads_are_the_width_over_64_and_other_widths_are_refused() {
        // ViT-B/32: 768-wide vision (12 heads), 512-wide text (8); ViT-L: 1024 (16); the narrowest: 64 (1).
        for (width, heads) in [(768, 12), (512, 8), (1024, 16), (64, 1)] {
            assert_eq!(infer_heads(width, "vision").unwrap(), heads, "{width}");
        }
        let arch = arch_of_widths(77, 768, 512).unwrap();
        assert_eq!((arch.vision_heads, arch.text_heads), (12, 8));
        // Just below, just above, a multiple of 4 (the old 4-head fallback), and zero.
        for width in [0, 1, 4, 8, 63, 65, 100, 767, 769] {
            let why = match infer_heads(width, "text") {
                Err(e) => e.to_string(),
                Ok(h) => panic!("width {width} gave {h} heads"),
            };
            assert!(why.contains("text tower") && why.contains(&format!("{width} wide")) && why.contains("multiple of 64"), "{width}: {why}");
        }
        // Through the checkpoint: either tower, and the error names the one that is wrong.
        let why = arch_of_widths(77, 96, 64).unwrap_err().to_string();
        assert!(why.contains("vision tower is 96 wide"), "{why}");
        let why = arch_of_widths(77, 64, 96).unwrap_err().to_string();
        assert!(why.contains("text tower is 96 wide"), "{why}");
    }

    /// The architecture this loader supports is the one it tells the accelerators about: a 1e-5 layer-norm epsilon and
    /// 64-wide heads on both towers (the exact-GELU MLP is pinned by the reference-tower tests below). A change to one
    /// of these is a change of supported architecture and should fail here, not only on a real checkpoint.
    #[test]
    fn the_supported_architecture_is_what_accelerators_are_given() {
        let dir = temp_dir("arch");
        Clip::write_synthetic_dir(&dir, "clip-arch").unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        let factory: AccelFactory = Arc::new(move |w: &TowerWeights| {
            let (hidden, heads, eps) = match w {
                TowerWeights::Vision(v) => (v.hidden, v.heads, v.eps),
                TowerWeights::Text(t) => (t.hidden, t.heads, t.eps),
                TowerWeights::Blocks { hidden, heads, eps, .. } => (*hidden, *heads, *eps),
            };
            record.lock().unwrap().push((hidden, heads, eps));
            Err("only looking".into())
        });
        let clip = Clip::load_lazy(&dir).unwrap().with_accelerator(factory);
        assert!(clip.ensure_gpu(false).is_err() && clip.ensure_gpu(true).is_err());
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);
        for (hidden, heads, eps) in seen {
            assert_eq!(hidden / heads, 64);
            assert_eq!(eps, 1e-5);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A manifest that does not list a file the model is read from would pass "verified" with that file unchecked.
    #[test]
    fn a_manifest_must_cover_every_file_the_model_is_read_from() {
        let dir = temp_dir("coverage");
        Clip::write_synthetic_dir(&dir, "clip-coverage").unwrap();
        for missing in REQUIRED_FILES {
            repin(&dir, |m| m.files.retain(|f| f.name != missing));
            for loaded in [Clip::load(&dir), Clip::load_lazy(&dir)] {
                let why = loaded.err().map(|e| e.to_string()).unwrap_or_default();
                assert!(why.contains(missing) && why.contains("does not list"), "{missing}: {why}");
            }
            Clip::write_synthetic_dir(&dir, "clip-coverage").unwrap();
        }
        assert!(Clip::load(&dir).is_ok() && Clip::load_lazy(&dir).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A vocabulary with a token id past the token embedding is refused at load (on the GPU it would read as zeros):
    /// the last row is fine, the next is not.
    #[test]
    fn every_vocabulary_id_must_name_a_token_embedding_row() {
        let dir = temp_dir("vocab");
        let manifest = Clip::write_synthetic_dir(&dir, "clip-vocab").unwrap();
        let rows = 16u32; // the synthetic text tower's token embedding rows
        let with_id = |id: u32| {
            let vocab = format!(r#"{{"<|startoftext|>": 0, "sunset</w>": 1, "<|endoftext|>": 5, "extra</w>": {id}}}"#);
            std::fs::write(dir.join(VOCAB_FILE), vocab).unwrap();
            repin(&dir, |_| {});
            (Clip::load(&dir), Clip::load_lazy(&dir))
        };
        let (eager, lazy) = with_id(rows - 1);
        assert!(eager.is_ok() && lazy.is_ok());
        for id in [rows, rows + 1, u32::MAX] {
            let (eager, lazy) = with_id(id);
            for loaded in [eager, lazy] {
                let why = loaded.err().map(|e| e.to_string()).unwrap_or_default();
                assert!(why.contains(&format!("token id {id}")) && why.contains("16 rows"), "{id}: {why}");
            }
        }
        assert_eq!(manifest.files.len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- the GPU runner ----

    /// A GPU runner that is the CPU tower itself, so it agrees with it exactly.
    struct CpuTwin {
        vision: Arc<VisionTower>,
        text: Arc<TextTower>,
        hidden: usize,
    }

    impl Accelerator for CpuTwin {
        fn device(&self) -> String {
            "cpu twin".into()
        }
        fn run_vision(&self, images: &[f32], batch: usize, h: usize, w: usize) -> Result<Vec<f32>, String> {
            run_cpu_vision(&self.vision, images, batch, h, w, None).map_err(|e| e.to_string())
        }
        fn run_text(&self, ids: &[u32], eot: &[u32], batch: usize, seq: usize) -> Result<Vec<f32>, String> {
            run_cpu_text(&self.text, ids, eot, batch, seq, self.hidden, None).map_err(|e| e.to_string())
        }
    }

    /// A GPU runner that could not be made once is made again on the next use (the queue asks for the GPU again after
    /// `set_preference`); one that was made is kept.
    #[test]
    fn a_gpu_runner_that_failed_is_tried_again_and_one_that_worked_is_kept() {
        let dir = temp_dir("retry");
        Clip::write_synthetic_dir(&dir, "clip-retry").unwrap();
        let base = Clip::load_lazy(&dir).unwrap();
        let (vision, text, hidden) = (base.ensure_cpu_vision().unwrap(), base.ensure_cpu_text().unwrap(), base.arch.text_hidden);
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let clip = base.with_accelerator(Arc::new(move |_: &TowerWeights| {
            if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                Err("the card was busy".to_string())
            } else {
                Ok(Arc::new(CpuTwin { vision: Arc::clone(&vision), text: Arc::clone(&text), hidden }) as Arc<dyn Accelerator>)
            }
        }));
        let first = clip.ensure_gpu(false);
        assert!(matches!(&first, Err(JobError::Device(why)) if why.contains("busy")));
        let second = clip.ensure_gpu(false).expect("the second try makes the runner");
        assert_eq!(second.device(), "cpu twin");
        let third = clip.ensure_gpu(false).expect("a runner that worked is kept");
        assert!(Arc::ptr_eq(&second, &third));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2, "no third attempt");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- prompts ----

    /// At 16 positions and above a query is wrapped in photo prompts; below it is embedded as written.
    #[test]
    fn query_prompts_need_a_context_of_sixteen_positions() {
        assert_eq!(text_prompts("ocean", MIN_CONTEXT_FOR_PROMPT_VARIANTS - 1), vec!["ocean"]);
        assert_eq!(text_prompts("ocean", MIN_CONTEXT_FOR_PROMPT_VARIANTS), prompt_variants("ocean"));
        assert_eq!(text_prompts("ocean", MIN_CONTEXT_FOR_PROMPT_VARIANTS + 1), prompt_variants("ocean"));
        assert_eq!(text_prompts("ocean", 77).len(), 2);
    }

    /// The wording is written once: a caption that starts with the prefix is never wrapped again, and every wrapped
    /// form starts with it.
    #[test]
    fn the_photo_prompt_prefix_is_the_one_the_wrapper_adds_and_respects() {
        for q in ["ocean", "an owl", "dogs", "people", "the beach"] {
            for p in prompt_variants(q) {
                assert!(p.starts_with(PHOTO_PROMPT_PREFIX), "{p}");
                assert_eq!(prompt_variants(&p), vec![p.clone()], "{p} is already a caption");
            }
        }
        let caption = format!("{PHOTO_PROMPT_PREFIX}a cat");
        assert_eq!(prompt_variants(&caption), vec![caption.clone()]);
        assert_eq!(prompt_variants(&caption.to_uppercase()), vec![caption.to_uppercase()], "the prefix is matched without case");
    }
    // ---- the CPU towers against an independent reference ----
    //
    // The synthetic checkpoint zeroes q and k, so its attention is uniform and its layer norms see round numbers: it
    // cannot tell a wrong attention scale, head split, layer-norm epsilon or GELU. These tests run the towers on random
    // weights and compare them with a plain `f64` forward pass written separately from the paper's equations.

    mod reference {
        use crate::accel::BlockWeights;

        /// erf by its Maclaurin series (exact to about 1e-9 for |x| <= 4; 1 beyond, where it is within 2e-8 of it).
        pub fn erf(x: f64) -> f64 {
            if x.abs() > 4.0 {
                return x.signum();
            }
            let (mut term, mut sum) = (x, x);
            for n in 1..200 {
                let n = f64::from(n);
                term *= -x * x / n;
                sum += term / (2.0 * n + 1.0);
            }
            sum * 2.0 / std::f64::consts::PI.sqrt()
        }

        pub fn layer_norm(x: &[f64], w: &[f32], b: &[f32], eps: f64) -> Vec<f64> {
            let n = x.len() as f64;
            let mean = x.iter().sum::<f64>() / n;
            let var = x.iter().map(|v| (v - mean) * (v - mean)).sum::<f64>() / n;
            let inv = 1.0 / (var + eps).sqrt();
            x.iter().zip(w.iter().zip(b)).map(|(v, (w, b))| (v - mean) * inv * f64::from(*w) + f64::from(*b)).collect()
        }

        /// `y = W x + b`, `W` stored `[out, in]`.
        pub fn linear(x: &[f64], w: &[f32], b: Option<&[f32]>, out: usize) -> Vec<f64> {
            let inp = x.len();
            (0..out)
                .map(|o| {
                    let row = &w[o * inp..(o + 1) * inp];
                    row.iter().zip(x).map(|(w, x)| f64::from(*w) * x).sum::<f64>() + b.map_or(0.0, |b| f64::from(b[o]))
                })
                .collect()
        }

        /// One pre-norm transformer block over `x` (`[seq][hidden]`), with the causal mask when `causal`.
        pub fn block(x: &mut [Vec<f64>], b: &BlockWeights, heads: usize, inter: usize, eps: f64, causal: bool) {
            let (n, d) = (x.len(), x[0].len());
            let hd = d / heads;
            let normed: Vec<Vec<f64>> = x.iter().map(|r| layer_norm(r, &b.ln1_w, &b.ln1_b, eps)).collect();
            let q: Vec<Vec<f64>> = normed.iter().map(|r| linear(r, &b.q_w, Some(&b.q_b), d)).collect();
            let k: Vec<Vec<f64>> = normed.iter().map(|r| linear(r, &b.k_w, Some(&b.k_b), d)).collect();
            let v: Vec<Vec<f64>> = normed.iter().map(|r| linear(r, &b.v_w, Some(&b.v_b), d)).collect();
            let mut ctx = vec![vec![0.0f64; d]; n];
            for h in 0..heads {
                let span = h * hd..(h + 1) * hd;
                for i in 0..n {
                    let last = if causal { i + 1 } else { n };
                    let scores: Vec<f64> = (0..last)
                        .map(|j| q[i][span.clone()].iter().zip(&k[j][span.clone()]).map(|(a, b)| a * b).sum::<f64>() / (hd as f64).sqrt())
                        .collect();
                    let top = scores.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
                    let exps: Vec<f64> = scores.iter().map(|s| (s - top).exp()).collect();
                    let total: f64 = exps.iter().sum();
                    for (j, e) in exps.iter().enumerate() {
                        for t in span.clone() {
                            ctx[i][t] += e / total * v[j][t];
                        }
                    }
                }
            }
            for (row, c) in x.iter_mut().zip(&ctx) {
                for (r, a) in row.iter_mut().zip(linear(c, &b.o_w, Some(&b.o_b), d)) {
                    *r += a;
                }
            }
            for row in x.iter_mut() {
                let h = linear(&layer_norm(row, &b.ln2_w, &b.ln2_b, eps), &b.fc1_w, Some(&b.fc1_b), inter);
                let g: Vec<f64> = h.iter().map(|x| 0.5 * x * (1.0 + erf(x / std::f64::consts::SQRT_2))).collect();
                for (r, m) in row.iter_mut().zip(linear(&g, &b.fc2_w, Some(&b.fc2_b), d)) {
                    *r += m;
                }
            }
        }
    }

    /// The largest `|got - want|`, in units of `1 + max|want|`.
    fn worst_gap(got: &[f32], want: &[f64]) -> f64 {
        assert_eq!(got.len(), want.len());
        let scale = want.iter().fold(0.0f64, |m, v| m.max(v.abs()));
        got.iter().zip(want).map(|(g, w)| (f64::from(*g) - w).abs()).fold(0.0, f64::max) / (1.0 + scale)
    }

    /// CLIP's vision tower on `images` (`[b, 3, h, w]` planar), from its equations.
    fn reference_vision(v: &VisionTowerWeights, images: &[f32], b: usize) -> Vec<f64> {
        let (p, d) = (v.patch_size, v.hidden);
        let (gw, gh) = (v.img_w / p, v.img_h / p);
        let mut out = Vec::new();
        for img in images.chunks_exact(3 * v.img_h * v.img_w).take(b) {
            let pixel = |c: usize, y: usize, x: usize| f64::from(img[(c * v.img_h + y) * v.img_w + x]);
            let mut x: Vec<Vec<f64>> = vec![v.class_embedding.iter().map(|e| f64::from(*e)).collect()];
            for (gy, gx) in (0..gh).flat_map(|gy| (0..gw).map(move |gx| (gy, gx))) {
                x.push(
                    (0..d)
                        .map(|o| {
                            let mut s = 0.0;
                            for c in 0..3 {
                                for ky in 0..p {
                                    for kx in 0..p {
                                        s += f64::from(v.patch_weight[((o * 3 + c) * p + ky) * p + kx]) * pixel(c, gy * p + ky, gx * p + kx);
                                    }
                                }
                            }
                            s
                        })
                        .collect(),
                );
            }
            for (t, row) in x.iter_mut().enumerate() {
                for (i, r) in row.iter_mut().enumerate() {
                    *r += f64::from(v.position_embedding[t * d + i]);
                }
            }
            let mut x: Vec<Vec<f64>> = x.iter().map(|r| reference::layer_norm(r, &v.pre_ln_w, &v.pre_ln_b, f64::from(v.eps))).collect();
            for blk in &v.blocks {
                reference::block(&mut x, blk, v.heads, v.intermediate, f64::from(v.eps), false);
            }
            let cls = reference::layer_norm(&x[0], &v.post_ln_w, &v.post_ln_b, f64::from(v.eps));
            let zero_bias = vec![0.0f32; v.embed_dim];
            out.extend(reference::linear(&cls, &v.projection, Some(&zero_bias), v.embed_dim));
        }
        out
    }

    fn vision_gap(input_scale: f32) -> f64 {
        let v = crate::onnx::tests::random_tower_scaled(input_scale);
        let (tower, _) = cpu_tower_of(&v);
        let (b, h, w) = (3usize, v.img_h, v.img_w);
        let img: Vec<f32> = (0..b * 3 * h * w).map(|i| ((i as f32) * 0.37).sin()).collect();
        let got = run_cpu_vision(&tower, &img, b, h, w, None).unwrap();
        worst_gap(&got, &reference_vision(&v, &img, b))
    }

    /// With the round-number activations of ordinary weights: the attention scale, the head split and the GELU.
    #[test]
    fn the_cpu_vision_tower_matches_the_reference_on_random_weights() {
        let gap = vision_gap(1.0);
        assert!(gap < 2e-5, "{gap}");
    }

    /// With activations as small as the layer norm's epsilon, so that a wrong epsilon changes the answer.
    #[test]
    fn the_cpu_vision_tower_matches_the_reference_where_layer_norm_epsilon_matters() {
        let gap = vision_gap(0.004);
        assert!(gap < 2e-5, "{gap}");
    }

    /// A random text tower (2 blocks, 2 heads, 8 positions) and its `.safetensors` names.
    fn random_text_tower() -> TextTowerWeights {
        let mut seed = 0x7f4a_7c15_u32;
        let mut r = |n: usize, s: f32| -> Vec<f32> {
            (0..n)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    ((seed as f32 / u32::MAX as f32) - 0.5) * 2.0 * s
                })
                .collect()
        };
        let (d, inter, vocab, ctx, e) = (16usize, 32usize, 20usize, 8usize, 6usize);
        let mut block = || BlockWeights {
            ln1_w: r(d, 0.1).iter().map(|v| 1.0 + v).collect(),
            ln1_b: r(d, 0.1),
            q_w: r(d * d, 0.4),
            q_b: r(d, 0.1),
            k_w: r(d * d, 0.4),
            k_b: r(d, 0.1),
            v_w: r(d * d, 0.3),
            v_b: r(d, 0.1),
            o_w: r(d * d, 0.3),
            o_b: r(d, 0.1),
            ln2_w: r(d, 0.1).iter().map(|v| 1.0 + v).collect(),
            ln2_b: r(d, 0.1),
            fc1_w: r(inter * d, 0.4),
            fc1_b: r(inter, 0.1),
            fc2_w: r(d * inter, 0.3),
            fc2_b: r(d, 0.1),
        };
        let blocks = vec![block(), block()];
        TextTowerWeights {
            hidden: d,
            intermediate: inter,
            heads: 2,
            eps: 1e-5,
            embed_dim: e,
            vocab_size: vocab,
            context_len: ctx,
            token_embedding: r(vocab * d, 0.6),
            position_embedding: r(ctx * d, 0.6),
            blocks,
            final_ln_w: r(d, 0.1).iter().map(|v| 1.0 + v).collect(),
            final_ln_b: r(d, 0.1),
            projection: r(e * d, 0.5),
        }
    }

    fn text_tower_of(t: &TextTowerWeights) -> TextTower {
        let d = t.hidden;
        let mut named: Vec<(String, Vec<usize>, Vec<f32>)> = vec![
            ("text_model.embeddings.token_embedding.weight".into(), vec![t.vocab_size, d], t.token_embedding.clone()),
            ("text_model.embeddings.position_embedding.weight".into(), vec![t.context_len, d], t.position_embedding.clone()),
            ("text_model.final_layer_norm.weight".into(), vec![d], t.final_ln_w.clone()),
            ("text_model.final_layer_norm.bias".into(), vec![d], t.final_ln_b.clone()),
            ("text_projection.weight".into(), vec![t.embed_dim, d], t.projection.clone()),
        ];
        for (i, b) in t.blocks.iter().enumerate() {
            push_block(&mut named, &format!("text_model.encoder.layers.{i}"), d, t.intermediate, b);
        }
        let refs: Vec<(&str, &[usize], &[f32])> = named.iter().map(|(n, s, d)| (n.as_str(), s.as_slice(), d.as_slice())).collect();
        let dir = std::env::temp_dir().join(format!("lcc-ml-text-tower-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(WEIGHTS_FILE);
        std::fs::write(&path, encode_f32_safetensors(&refs)).unwrap();
        let arch = ArchSpec {
            embed_dim: t.embed_dim,
            vision_hidden: 0,
            vision_intermediate: 0,
            vision_layers: 0,
            vision_heads: 0,
            patch_size: 0,
            num_positions: 0,
            vocab_size: t.vocab_size,
            context_len: t.context_len,
            text_hidden: d,
            text_intermediate: t.intermediate,
            text_layers: t.blocks.len(),
            text_heads: t.heads,
        };
        let mut st = SafetensorsFile::open(&path).unwrap();
        let tower = load_text_tower(&mut st, arch, CandleDevice::Cpu).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        tower
    }

    /// CLIP's text tower: the causal mask, the layer norm over every position, the pooled position, the projection.
    fn reference_text(t: &TextTowerWeights, ids: &[u32], eot: &[u32], b: usize) -> Vec<f64> {
        let (d, seq) = (t.hidden, t.context_len);
        let mut out = Vec::new();
        for (row, e) in ids.chunks_exact(seq).take(b).zip(eot) {
            let mut x: Vec<Vec<f64>> = row
                .iter()
                .enumerate()
                .map(|(pos, id)| {
                    (0..d).map(|i| f64::from(t.token_embedding[*id as usize * d + i]) + f64::from(t.position_embedding[pos * d + i])).collect()
                })
                .collect();
            for blk in &t.blocks {
                reference::block(&mut x, blk, t.heads, t.intermediate, f64::from(t.eps), true);
            }
            let pooled = reference::layer_norm(&x[*e as usize], &t.final_ln_w, &t.final_ln_b, f64::from(t.eps));
            out.extend(reference::linear(&pooled, &t.projection, None, t.embed_dim));
        }
        out
    }

    #[test]
    fn the_cpu_text_tower_matches_the_reference_on_random_weights() {
        let t = random_text_tower();
        let tower = text_tower_of(&t);
        let ids: Vec<u32> = (0..2 * t.context_len).map(|i| ((i * 7 + 3) % t.vocab_size) as u32).collect();
        // two texts that end at different positions
        let eot = [3u32, 7];
        let got = run_cpu_text(&tower, &ids, &eot, 2, t.context_len, t.hidden, None).unwrap();
        let gap = worst_gap(&got, &reference_text(&t, &ids, &eot, 2));
        assert!(gap < 2e-5, "{gap}");
        // the mask is what keeps later words out of an earlier position: changing the tokens after the pooled
        // position leaves that text's embedding alone
        let mut later = ids.clone();
        later[5] = (later[5] + 1) % t.vocab_size as u32;
        let again = run_cpu_text(&tower, &later, &eot, 2, t.context_len, t.hidden, None).unwrap();
        assert_eq!(got, again, "tokens after the pooled position leaked in");
        // while one before it does change it (and leaves the other text alone)
        let mut earlier = ids.clone();
        earlier[2] = (earlier[2] + 1) % t.vocab_size as u32;
        let changed = run_cpu_text(&tower, &earlier, &eot, 2, t.context_len, t.hidden, None).unwrap();
        assert_ne!(got[..t.embed_dim], changed[..t.embed_dim]);
        assert_eq!(got[t.embed_dim..], changed[t.embed_dim..]);
    }
}
