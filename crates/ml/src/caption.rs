//! AI captions (issue #1945): a sentence or two describing a photo, written by Florence-2 (Microsoft, MIT licence)
//! through ONNX Runtime on this machine.
//!
//! Florence-2 is a vision encoder (DaViT) and a BART-style text encoder-decoder. The ONNX export
//! (`onnx-community/Florence-2-base-ft`) comes as four graphs, run here in turn:
//!
//! 1. `vision_encoder`: the photo, stretched to 768 × 768 and normalised with the ImageNet mean and deviation, gives
//!    577 image tokens;
//! 2. `embed_tokens`: the task prompt's token ids (["Describe in detail what is shown in the image."](Detail)) become
//!    embeddings, appended after the image tokens;
//! 3. `encoder_model`: the joint sequence is encoded once;
//! 4. `decoder_model`: the caption is written one token at a time, greedily (the most likely next token), without
//!    repeating any three-token run, until `</s>` or the length cap. The decoder without a key-value cache is used:
//!    captions are short, and it keeps the runner simple.
//!
//! Read as references: the Florence-2 paper (Xiao et al., CVPR 2024) and the model card's task prompts and
//! pre-processing settings. Written from them; no code was copied.
//!
//! ONNX Runtime only exists in desktop builds (`lcc_onnxrt`, feature `ort`); everywhere else [`Florence2::load`] says
//! the runtime is unavailable.

use std::path::Path;

use lcc_onnxrt::{Input, Session, Tensor, Want};

use crate::bart::BartTokenizer;
use crate::encoder::{MAX_IMAGE_DIM, RgbImage};
use crate::queue::{Ctx, JobError};

/// The model id in the models folder.
pub const FLORENCE2_ID: &str = "florence2-base-ft";
/// The square input Florence-2 takes.
pub const INPUT_EDGE: usize = 768;
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];
/// The ONNX files, in the order they run.
pub const FILES: [&str; 4] = ["vision_encoder.onnx", "embed_tokens.onnx", "encoder_model.onnx", "decoder_model.onnx"];
/// A three-token run is never written twice (Florence-2's own generation setting).
const NO_REPEAT_NGRAM: usize = 3;
/// Longest caption, in tokens, whatever is asked.
pub const MAX_NEW_TOKENS: usize = 256;

/// The pinned upstream revision of `onnx-community/Florence-2-base-ft` (MIT).
pub const REVISION: &str = "e88a44eaf3791a35eae0c5a47b3dbcd36e67eb6f";
const BASE_URL: &str = "https://huggingface.co/onnx-community/Florence-2-base-ft/resolve/e88a44eaf3791a35eae0c5a47b3dbcd36e67eb6f/";
/// Where the model card and licence are.
pub const CARD_URL: &str = "https://huggingface.co/onnx-community/Florence-2-base-ft";
pub const LICENCE: &str = "MIT";
pub const ATTRIBUTION: &str = "Florence-2-base-ft (Microsoft, MIT licence; Xiao et al., CVPR 2024), ONNX export by onnx-community";

/// One file of the download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadFile {
    /// The name it is saved as.
    pub name: &'static str,
    /// Its path upstream, under [`REVISION`].
    pub upstream: &'static str,
    /// Pinned SHA-256 (the weights). The two small tokenizer files are not LFS files upstream, so the host publishes
    /// only a Git SHA-1 for them: they are pinned by size and revision, and their SHA-256 is recorded on download.
    pub sha256: Option<&'static str>,
    pub size_bytes: u64,
}

impl DownloadFile {
    pub fn url(&self) -> String {
        format!("{BASE_URL}{}", self.upstream)
    }
}

/// The files of Florence-2-base-ft: the int8 ONNX graphs (about 275 MB, which run on the CPU and the graphics card)
/// and the tokenizer.
pub fn download_files() -> Vec<DownloadFile> {
    vec![
        DownloadFile {
            name: "vision_encoder.onnx",
            upstream: "onnx/vision_encoder_quantized.onnx",
            sha256: Some("3b79d54f23f666f731549db23cb070c35a979ce19cbd9720e90e67a78dc9768c"),
            size_bytes: 93_746_540,
        },
        DownloadFile {
            name: "embed_tokens.onnx",
            upstream: "onnx/embed_tokens_quantized.onnx",
            sha256: Some("6b2258db1c8ee9b160576ccde3cd3814d83a2edaed0dd1c6ca9ff3c38fa62214"),
            size_bytes: 39_390_433,
        },
        DownloadFile {
            name: "encoder_model.onnx",
            upstream: "onnx/encoder_model_quantized.onnx",
            sha256: Some("f4ad7a68f1fb875d3bcf735ea14a7021b7ba7e83baf7cf10289881b4ed6d9b85"),
            size_bytes: 43_651_493,
        },
        DownloadFile {
            name: "decoder_model.onnx",
            upstream: "onnx/decoder_model_quantized.onnx",
            sha256: Some("c529b26bafce2ee76f886f3a0e374bb646b07a6d8b7640fd8a50d7a48843dd67"),
            size_bytes: 97_760_937,
        },
        DownloadFile { name: "vocab.json", upstream: "vocab.json", sha256: None, size_bytes: 1_099_884 },
        DownloadFile { name: "merges.txt", upstream: "merges.txt", sha256: None, size_bytes: 456_318 },
    ]
}

/// Whether `dir` holds every file of the download at its pinned size.
pub fn installed(dir: &Path) -> bool {
    download_files().iter().all(|f| std::fs::metadata(dir.join(f.name)).is_ok_and(|m| m.is_file() && m.len() == f.size_bytes))
}

/// How much the caption says: Florence-2's three captioning tasks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Detail {
    /// One short sentence (`<CAPTION>`).
    Short,
    /// A sentence or two (`<DETAILED_CAPTION>`).
    #[default]
    Detailed,
    /// A paragraph (`<MORE_DETAILED_CAPTION>`).
    Paragraph,
}

impl Detail {
    pub fn parse(s: &str) -> Option<Detail> {
        match s {
            "short" => Some(Detail::Short),
            "detailed" => Some(Detail::Detailed),
            "paragraph" => Some(Detail::Paragraph),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Detail::Short => "short",
            Detail::Detailed => "detailed",
            Detail::Paragraph => "paragraph",
        }
    }

    /// The text prompt Florence-2 was trained with for the task.
    pub fn prompt(self) -> &'static str {
        match self {
            Detail::Short => "What does the image describe?",
            Detail::Detailed => "Describe in detail what is shown in the image.",
            Detail::Paragraph => "Describe with a paragraph what is shown in the image.",
        }
    }

    fn max_tokens(self) -> usize {
        match self {
            Detail::Short => 40,
            Detail::Detailed => 96,
            Detail::Paragraph => MAX_NEW_TOKENS,
        }
    }
}

/// Florence-2 loaded into ONNX Runtime.
pub struct Florence2 {
    vision: Session,
    embed: Session,
    encoder: Session,
    decoder: Session,
    tokenizer: BartTokenizer,
}

impl std::fmt::Debug for Florence2 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Florence2").field("device", &self.describe()).finish()
    }
}

impl Florence2 {
    /// Load the four graphs and the tokenizer from `dir` (the files of [`FILES`], `vocab.json`, `merges.txt`).
    pub fn load(dir: &Path, want: Want) -> Result<Florence2, String> {
        let tokenizer = BartTokenizer::load(dir).map_err(|e| e.to_string())?;
        let load = |name: &str| Session::load(&dir.join(name), want).map_err(|e| format!("{name}: {e}"));
        let [v, e, n, d] = FILES;
        Ok(Florence2 { vision: load(v)?, embed: load(e)?, encoder: load(n)?, decoder: load(d)?, tokenizer })
    }

    /// Where it runs ("ONNX Runtime 1.24.0 (WebGPU)").
    pub fn describe(&self) -> String {
        self.decoder.describe()
    }

    /// The caption of `img`. Checks `ctx` between tokens, so a cancelled job stops within one decoder step.
    pub fn caption(&self, img: &RgbImage, detail: Detail, ctx: &Ctx) -> Result<String, JobError> {
        let fail = |e: lcc_onnxrt::Error| JobError::Failed(e.to_string());
        let pixels = pixel_values(img)?;
        ctx.check()?;
        let image = run_named(&self.vision, &[("pixel_values", Input::F32(Tensor::new(vec![1, 3, INPUT_EDGE, INPUT_EDGE], pixels).map_err(fail)?))])
            .map_err(fail)?;
        let image = first(image)?;
        let prompt_ids: Vec<i64> = self.tokenizer.encode(detail.prompt()).into_iter().map(i64::from).collect();
        let prompt = self.embed_ids(&prompt_ids)?;
        let joined = concat_seq(&image, &prompt)?;
        let seq = *joined.shape.get(1).ok_or_else(|| JobError::Failed("the image tokens have no length".into()))?;
        let mask = Input::i64(vec![1, seq], vec![1; seq]).map_err(fail)?;
        ctx.check()?;
        let encoded = first(run_named(&self.encoder, &[("inputs_embeds", Input::F32(joined)), ("attention_mask", mask.clone())]).map_err(fail)?)?;

        let start = [self.tokenizer.eos_id, self.tokenizer.bos_id];
        let ids = generate(&start, self.tokenizer.eos_id, detail.max_tokens(), |ids| {
            ctx.check()?;
            let tokens: Vec<i64> = ids.iter().map(|&i| i64::from(i)).collect();
            let embeds = self.embed_ids(&tokens)?;
            let out = run_named(
                &self.decoder,
                &[
                    ("inputs_embeds", Input::F32(embeds)),
                    ("encoder_hidden_states", Input::F32(encoded.clone())),
                    ("encoder_attention_mask", mask.clone()),
                ],
            )
            .map_err(fail)?;
            last_logits(&first(out)?)
        })?;
        Ok(tidy(&self.tokenizer.decode(&ids)))
    }

    fn embed_ids(&self, ids: &[i64]) -> Result<Tensor, JobError> {
        let fail = |e: lcc_onnxrt::Error| JobError::Failed(e.to_string());
        let t = Input::i64(vec![1, ids.len()], ids.to_vec()).map_err(fail)?;
        first(run_named(&self.embed, &[("input_ids", t)]).map_err(fail)?)
    }
}

/// Runs `s` with inputs given by name, in whatever order the model lists them. A name the model doesn't have is
/// ignored; one it needs and isn't given is an error.
fn run_named(s: &Session, named: &[(&str, Input)]) -> Result<Vec<Tensor>, lcc_onnxrt::Error> {
    let mut inputs = Vec::with_capacity(s.inputs().len());
    for name in s.inputs() {
        let v = named
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
            .ok_or_else(|| lcc_onnxrt::Error::Input(format!("the model asks for `{name}`, which this runner does not give")))?;
        inputs.push(v);
    }
    s.run_inputs(&inputs)
}

fn first(v: Vec<Tensor>) -> Result<Tensor, JobError> {
    v.into_iter().next().ok_or_else(|| JobError::Failed("the model gave no output".into()))
}

/// `[1, a, d]` and `[1, b, d]` → `[1, a + b, d]`.
fn concat_seq(a: &Tensor, b: &Tensor) -> Result<Tensor, JobError> {
    match (a.shape.as_slice(), b.shape.as_slice()) {
        ([1, la, da], [1, lb, db]) if da == db => {
            let mut data = Vec::new();
            data.try_reserve_exact(a.data.len().saturating_add(b.data.len())).map_err(|_| JobError::Failed("not enough memory".into()))?;
            data.extend_from_slice(&a.data);
            data.extend_from_slice(&b.data);
            let len = la.checked_add(*lb).ok_or_else(|| JobError::Failed("sequence too long".into()))?;
            Tensor::new(vec![1, len, *da], data).map_err(|e| JobError::Failed(e.to_string()))
        }
        (sa, sb) => Err(JobError::Failed(format!("image and prompt tokens don't fit together ({sa:?}, {sb:?})"))),
    }
}

/// The logits of the last position of `[1, t, vocab]`.
fn last_logits(t: &Tensor) -> Result<Vec<f32>, JobError> {
    match t.shape.as_slice() {
        [1, len, vocab] if *len > 0 && *vocab > 0 => {
            let start = (len - 1).checked_mul(*vocab).ok_or_else(|| JobError::Failed("logits overflow".into()))?;
            let end = start.checked_add(*vocab).ok_or_else(|| JobError::Failed("logits overflow".into()))?;
            t.data.get(start..end).map(<[f32]>::to_vec).ok_or_else(|| JobError::Failed("short logits".into()))
        }
        s => Err(JobError::Failed(format!("the decoder's logits have the shape {s:?}"))),
    }
}

/// Greedy decoding from `start` until `eos` or `max_new` tokens: `step` gives the next-token logits for the ids so far.
/// A token that would repeat a [`NO_REPEAT_NGRAM`]-token run already written is never chosen, nor is a non-finite
/// logit. The answer leaves out `start` and `eos`.
pub fn generate(start: &[u32], eos: u32, max_new: usize, mut step: impl FnMut(&[u32]) -> Result<Vec<f32>, JobError>) -> Result<Vec<u32>, JobError> {
    let mut ids = start.to_vec();
    for _ in 0..max_new.min(MAX_NEW_TOKENS) {
        let logits = step(&ids)?;
        let banned = banned_next(&ids, NO_REPEAT_NGRAM);
        let next = logits
            .iter()
            .enumerate()
            .filter(|(i, l)| l.is_finite() && u32::try_from(*i).is_ok_and(|i| !banned.contains(&i)))
            .max_by(|a, b| a.1.total_cmp(b.1))
            .and_then(|(i, _)| u32::try_from(i).ok());
        let Some(next) = next else { break };
        if next == eos {
            break;
        }
        ids.push(next);
    }
    Ok(ids.split_off(start.len().min(ids.len())))
}

/// The tokens that would complete an `n`-token run already in `ids`.
fn banned_next(ids: &[u32], n: usize) -> Vec<u32> {
    if n < 2 || ids.len() < n {
        return Vec::new();
    }
    let tail = &ids[ids.len() - (n - 1)..];
    ids.windows(n).filter(|w| w.get(..n - 1) == Some(tail)).filter_map(|w| w.last().copied()).collect()
}

/// Florence-2's caption tidied for a caption field: whitespace collapsed, a leading "The image shows" kept (it reads
/// fine), first letter capitalised.
fn tidy(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// `img` stretched to [`INPUT_EDGE`]² (bilinear), scaled to 0..1 and normalised, planar RGB.
pub fn pixel_values(img: &RgbImage) -> Result<Vec<f32>, JobError> {
    let (w, h) = (img.width as usize, img.height as usize);
    if w == 0
        || h == 0
        || img.width > MAX_IMAGE_DIM
        || img.height > MAX_IMAGE_DIM
        || Some(img.rgb.len()) != w.checked_mul(h).and_then(|n| n.checked_mul(3))
    {
        return Err(JobError::Failed(format!("an image of {}×{} the captioner can't read", img.width, img.height)));
    }
    let n = INPUT_EDGE;
    let plane = n * n;
    let mut out = vec![0.0f32; plane * 3];
    let px = |x: usize, y: usize, c: usize| f32::from(*img.rgb.get((y * w + x) * 3 + c).unwrap_or(&0));
    for dy in 0..n {
        let sy = (((dy as f32 + 0.5) * h as f32 / n as f32) - 0.5).clamp(0.0, (h - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let fy = sy - y0 as f32;
        for dx in 0..n {
            let sx = (((dx as f32 + 0.5) * w as f32 / n as f32) - 0.5).clamp(0.0, (w - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let fx = sx - x0 as f32;
            for c in 0..3 {
                let top = px(x0, y0, c) + (px(x1, y0, c) - px(x0, y0, c)) * fx;
                let bot = px(x0, y1, c) + (px(x1, y1, c) - px(x0, y1, c)) * fx;
                let v = (top + (bot - top) * fy) / 255.0;
                if let Some(slot) = out.get_mut(c * plane + dy * n + dx) {
                    *slot = (v - MEAN[c]) / STD[c];
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greedy_decoding_stops_at_eos_and_never_repeats_a_trigram() {
        // a "model" that always prefers token 5, then 6, then 7, in a loop: without the trigram rule it would cycle
        let out = generate(&[2, 0], 2, 50, |ids| {
            let mut l = vec![0.0f32; 10];
            let last = *ids.last().unwrap();
            let want = match last {
                5 => 6,
                6 => 7,
                _ => 5,
            };
            l[want] = 5.0;
            l[2] = 1.0; // eos next best
            Ok(l)
        })
        .unwrap();
        assert_eq!(out, vec![5, 6, 7, 5, 6], "a run of three is not written twice; then eos wins");
        // the cap holds; NaN logits are never chosen
        let capped = generate(&[2], 2, 3, |_| Ok(vec![f32::NAN, 1.0, 0.0, 0.5])).unwrap();
        assert_eq!(capped.len(), 3);
        assert!(!capped.contains(&0));
        // an empty answer from the model ends it
        assert!(generate(&[2], 2, 10, |_| Ok(Vec::new())).unwrap().is_empty());
        // an error is passed on
        assert!(generate(&[2], 2, 10, |_| Err(JobError::Cancelled)).is_err());
    }

    /// However many tokens are asked for, a caption stops at the cap: the loop's own, and each detail's.
    #[test]
    fn a_caption_never_runs_past_the_cap() {
        // a "model" that always wants a token not written yet, and never the end
        let fresh = |ids: &[u32]| {
            let mut l = vec![0.0f32; 1000];
            l[ids.len() + 10] = 5.0;
            Ok(l)
        };
        assert_eq!(generate(&[2], 0, MAX_NEW_TOKENS, fresh).unwrap().len(), MAX_NEW_TOKENS, "exactly the cap");
        assert_eq!(generate(&[2], 0, MAX_NEW_TOKENS - 1, fresh).unwrap().len(), MAX_NEW_TOKENS - 1);
        assert_eq!(generate(&[2], 0, MAX_NEW_TOKENS + 1, fresh).unwrap().len(), MAX_NEW_TOKENS, "one past: still the cap");
        assert_eq!(generate(&[2], 0, usize::MAX, fresh).unwrap().len(), MAX_NEW_TOKENS);
        assert!(generate(&[2], 0, 0, fresh).unwrap().is_empty());
        // a short caption is allowed fewer tokens than a long one, and none more than the cap
        let (short, detailed, paragraph) = (Detail::Short.max_tokens(), Detail::Detailed.max_tokens(), Detail::Paragraph.max_tokens());
        assert!(0 < short && short < detailed && detailed < paragraph && paragraph <= MAX_NEW_TOKENS, "{short} {detailed} {paragraph}");
        assert_eq!(generate(&[2], 0, short, fresh).unwrap().len(), short);
    }

    #[test]
    fn pixels_are_stretched_and_normalised() {
        let img = RgbImage::new(2, 1, vec![255, 0, 0, 0, 0, 255]).unwrap();
        let p = pixel_values(&img).unwrap();
        assert_eq!(p.len(), 3 * INPUT_EDGE * INPUT_EDGE);
        let red_left = p[0];
        let red_right = p[INPUT_EDGE - 1];
        assert!((red_left - (1.0 - MEAN[0]) / STD[0]).abs() < 1e-3);
        assert!((red_right - (0.0 - MEAN[0]) / STD[0]).abs() < 1e-3);
        assert!(p.iter().all(|v| v.is_finite()));
        let bad = RgbImage { width: 3, height: 3, rgb: vec![0; 5] };
        assert!(pixel_values(&bad).is_err());
    }

    #[test]
    fn tensors_join_and_logits_are_read_safely() {
        assert!(last_logits(&Tensor { shape: vec![1, 2, usize::MAX], data: vec![] }).is_err());
        let a = Tensor::new(vec![1, 2, 2], vec![1.0, 2.0, 3.0, 4.0]).unwrap();
        let b = Tensor::new(vec![1, 1, 2], vec![5.0, 6.0]).unwrap();
        let j = concat_seq(&a, &b).unwrap();
        assert_eq!(j.shape, vec![1, 3, 2]);
        assert_eq!(j.data, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        assert!(concat_seq(&a, &Tensor::new(vec![1, 1, 3], vec![0.0; 3]).unwrap()).is_err());
        assert_eq!(last_logits(&j).unwrap(), vec![5.0, 6.0]);
        assert!(last_logits(&Tensor::new(vec![2, 3], vec![0.0; 6]).unwrap()).is_err());
    }

    #[test]
    fn captions_are_tidied_and_details_parse() {
        assert_eq!(tidy("  a dog   on a beach "), "A dog on a beach");
        assert_eq!(tidy(""), "");
        for d in [Detail::Short, Detail::Detailed, Detail::Paragraph] {
            assert_eq!(Detail::parse(d.as_str()), Some(d));
        }
        assert_eq!(Detail::parse("long"), None);
    }

    #[test]
    fn the_download_is_pinned() {
        let files = download_files();
        let names: Vec<&str> = files.iter().map(|f| f.name).collect();
        for f in FILES {
            assert!(names.contains(&f), "{f}");
        }
        for f in &files {
            assert!(f.url().starts_with("https://huggingface.co/onnx-community/Florence-2-base-ft/resolve/"));
            assert!(f.url().contains(REVISION));
            assert!(f.sha256.is_none_or(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit())));
            assert!(f.size_bytes > 0);
        }
        assert!(files.iter().filter(|f| f.name.ends_with(".onnx")).all(|f| f.sha256.is_some()), "every graph is hash-pinned");
    }

    /// A toy Florence-2 in the same four graphs and tokenizer files: the hidden size is the vocabulary's, every token
    /// embeds as its one-hot row, and the decoder maps the last token to the next by a fixed table, so the caption is
    /// "Hello world" whatever the photo.
    fn write_toy_model(dir: &Path) {
        use lcc_onnxrt::graph::{Attr, Dim, Graph};
        let enc = crate::tokenizer::build_byte_encoder();
        let mut vocab: Vec<String> = ["<s>", "<pad>", "</s>", "<unk>"].iter().map(|s| (*s).to_string()).collect();
        vocab.extend((0..=255u8).map(|b| enc[usize::from(b)].to_string()));
        vocab.extend(["He", "ll", "Hell", "Hello", "Ġw", "Ġwor", "Ġworld"].iter().map(|s| (*s).to_string()));
        let v = vocab.len();
        let id = |t: &str| vocab.iter().position(|x| x == t).unwrap();
        let map: std::collections::HashMap<&String, usize> = vocab.iter().enumerate().map(|(i, t)| (t, i)).collect();
        std::fs::write(dir.join("vocab.json"), serde_json::to_vec(&map).unwrap()).unwrap();
        std::fs::write(dir.join("merges.txt"), "#version: 0.2\nH e\nl l\nHe ll\nHell o\nĠ w\nĠw o\nĠwo r\nĠwor l\nĠworl d\n").unwrap();
        let n = |s: &'static str| Dim::Named(s);
        // vision: [1, 3, 768, 768] → [1, 1, v] of zeros (the image says nothing)
        let mut g = Graph::new();
        g.input("pixel_values", &[Dim::Fixed(1), Dim::Fixed(3), Dim::Fixed(768), Dim::Fixed(768)]);
        let pooled = g.node("GlobalAveragePool", &["pixel_values"], &[]);
        let shape = g.init_i64("shape", &[3], &[1, 1, 3]).unwrap();
        let flat = g.node("Reshape", &[&pooled, &shape], &[]);
        let w = g.init_f32("w", &[3, v], &vec![0.0; 3 * v]).unwrap();
        g.node_named("MatMul", &[&flat, &w], &[], "image_features");
        g.output("image_features", &[Dim::Fixed(1), Dim::Fixed(1), Dim::Fixed(v as u64)]);
        std::fs::write(dir.join("vision_encoder.onnx"), g.finish("vision", 17).unwrap()).unwrap();
        // embed: one-hot rows
        let mut g = Graph::new();
        g.input_i64("input_ids", &[Dim::Fixed(1), n("n")]);
        let mut eye = vec![0.0f32; v * v];
        for i in 0..v {
            eye[i * v + i] = 1.0;
        }
        let table = g.init_f32("table", &[v, v], &eye).unwrap();
        g.node_named("Gather", &[&table, "input_ids"], &[Attr::Int("axis", 0)], "inputs_embeds");
        g.output("inputs_embeds", &[Dim::Fixed(1), n("n"), Dim::Fixed(v as u64)]);
        std::fs::write(dir.join("embed_tokens.onnx"), g.finish("embed", 17).unwrap()).unwrap();
        // encoder: the joint sequence as it is
        let mut g = Graph::new();
        g.input("inputs_embeds", &[Dim::Fixed(1), n("s"), Dim::Fixed(v as u64)]);
        g.input_i64("attention_mask", &[Dim::Fixed(1), n("s")]);
        let mask = g.node("Cast", &["attention_mask"], &[Attr::Int("to", 1)]);
        let unsq = g.init_i64("axes", &[1], &[2]).unwrap();
        let m3 = g.node("Unsqueeze", &[&mask, &unsq], &[]);
        g.node_named("Mul", &["inputs_embeds", &m3], &[], "last_hidden_state");
        g.output("last_hidden_state", &[Dim::Fixed(1), n("s"), Dim::Fixed(v as u64)]);
        std::fs::write(dir.join("encoder_model.onnx"), g.finish("encoder", 17).unwrap()).unwrap();
        // decoder: <s> → Hello → Ġworld → </s>, by a transition matrix on the one-hot embeddings
        let mut next = vec![0.0f32; v * v];
        for (from, to) in [(id("<s>"), id("Hello")), (id("Hello"), id("Ġworld")), (id("Ġworld"), id("</s>"))] {
            next[from * v + to] = 10.0;
        }
        let mut g = Graph::new();
        g.input("inputs_embeds", &[Dim::Fixed(1), n("t"), Dim::Fixed(v as u64)]);
        g.input("encoder_hidden_states", &[Dim::Fixed(1), n("s"), Dim::Fixed(v as u64)]);
        g.input_i64("encoder_attention_mask", &[Dim::Fixed(1), n("s")]);
        let tm = g.init_f32("next", &[v, v], &next).unwrap();
        let logits = g.node("MatMul", &["inputs_embeds", &tm], &[]);
        // the encoder's answer and mask are read (summed to zero) so the runtime keeps them as inputs
        let red = g.node("ReduceSum", &["encoder_hidden_states"], &[Attr::Int("keepdims", 0)]);
        let zero = g.init_f32("zero", &[], &[0.0]).unwrap();
        let none = g.node("Mul", &[&red, &zero], &[]);
        let maskf = g.node("Cast", &["encoder_attention_mask"], &[Attr::Int("to", 1)]);
        let mred = g.node("ReduceSum", &[&maskf], &[Attr::Int("keepdims", 0)]);
        let mnone = g.node("Mul", &[&mred, &zero], &[]);
        let both = g.node("Add", &[&none, &mnone], &[]);
        g.node_named("Add", &[&logits, &both], &[], "logits");
        g.output("logits", &[Dim::Fixed(1), n("t"), Dim::Fixed(v as u64)]);
        std::fs::write(dir.join("decoder_model.onnx"), g.finish("decoder", 17).unwrap()).unwrap();
    }

    #[test]
    fn a_toy_model_in_the_real_layout_writes_its_caption() {
        if let Err(e) = lcc_onnxrt::runtime() {
            lcc_testkit::skip!(Model, "no ONNX Runtime library ({e}); set {} to one", lcc_brand::env_var("ONNXRUNTIME"));
            return;
        }
        let d = std::env::temp_dir().join(format!("lc-florence-toy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        write_toy_model(&d);
        let m = Florence2::load(&d, Want::Cpu { threads: 1 }).unwrap();
        let img = RgbImage::new(4, 3, vec![128; 36]).unwrap();
        let caption = crate::queue::with_test_ctx(|ctx| m.caption(&img, Detail::Detailed, ctx)).unwrap();
        assert_eq!(caption, "Hello world");
        assert!(m.describe().starts_with("ONNX Runtime"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn loading_from_an_empty_folder_says_why() {
        let d = std::env::temp_dir().join(format!("lc-florence-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        assert!(Florence2::load(&d, Want::Cpu { threads: 1 }).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
