//! Generative fill on this computer (issue #1865): FLUX.2 [klein] 4B (Black Forest Labs, Apache-2.0, with Alibaba's
//! Qwen3-4B text encoder, Apache-2.0) through ONNX Runtime ([`lcc_onnxrt`]), on the graphics card when it can.
//! Nothing leaves the computer and nothing is paid for.
//!
//! The files are the ONNX export `cgb/flux2-klein-4b-onnx-webgpu` (Apache-2.0, like the weights it was made from):
//! a 4-bit text encoder, an 8-bit transformer and the float VAE encoder and decoder, about 6.7 GB ([`FILES`]).
//!
//! How a fill is made (the arithmetic is in [`sampler`]):
//! 1. The prompt goes through the Qwen3 chat template ([`tokenizer`]), padded to 512 tokens, into the text encoder.
//! 2. The crop is encoded twice: as it is (the photo the fill must fit, `x₀`) and with the selection painted green
//!    (the reference image the model edits, as the app does with FLUX.2 [pro]: [`crate::cloud`]'s marked prompt).
//! 3. Four distilled flow-matching steps from noise, the reference's tokens beside the generated ones; after every
//!    step the tokens outside the selection are put back on the photo's own path, so only the selection is invented.
//! 4. The VAE decodes the result; the caller keeps only the selection's pixels (and matches colour and grain).

mod sampler;
pub mod tokenizer;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::SystemTime;

use lcc_onnxrt::{Input, Session, Tensor, Want};

use crate::cloud::{GenError, Image, Intent, Request, marked_prompt};
use crate::flux2_klein;
use sampler::{TOKEN_CHANNELS, TOKEN_PX};

/// Files of the model folder, as the export names them.
pub const TEXT_ENCODER: &str = "text_encoder_q4.onnx";
pub const TRANSFORMER: &str = "transformer_q8.onnx";
pub const VAE_ENCODER: &str = "vae_encoder.onnx";
pub const VAE_DECODER: &str = "vae_decoder.onnx";
pub const TOKENIZER: &str = "tokenizer.json";

/// Every file the model needs (the graphs and the weight files they name).
/// Text tokens the encoder sees (the prompt is padded to this; a longer one is refused, as cutting it would drop the
/// instructions that follow the person's words).
pub const TEXT_TOKENS: usize = 512;
/// Steps of the distilled model.
pub const STEPS: usize = 4;
/// Largest crop side generated at (about a megapixel, what the model was made for).
pub const MAX_SIDE: usize = 1024;
/// Smallest crop side (one token is 16 px).
const MIN_SIDE: usize = 64;
/// Largest mean difference (of 1) between a crop and its encode and decode.
const ROUND_TRIP_MAX: f64 = 0.08;
const NOT_INSTALLED: &str = "FLUX.2 klein is not installed: download it in Settings ▸ AI Models (about 6.7 GB)";

/// The model folder ([`set_model_dir`]): `None` until the engine says where AI models live.
static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
/// The loaded model, kept between fills (loading takes a while).
static LOADED: Kept<Model> = Kept::new();

/// Something loaded from files and kept until they change or [`Kept::unload`].
struct Kept<T> {
    slot: Mutex<Option<Loaded<T>>>,
    /// Raised by [`Kept::unload`]: what was loaded before the last raise is not used again.
    unloads: AtomicU64,
}

struct Loaded<T> {
    dir: PathBuf,
    /// The files as they were when loaded: replaced files are loaded again.
    stamp: Stamp,
    unloads: u64,
    value: Arc<T>,
}

impl<T> Kept<T> {
    const fn new() -> Self {
        Kept { slot: Mutex::new(None), unloads: AtomicU64::new(0) }
    }

    /// What is kept for `dir` as `stamp` found it, else what `load` makes.
    fn get(&self, dir: &Path, stamp: Stamp, load: impl FnOnce() -> Result<T, GenError>) -> Result<Arc<T>, GenError> {
        let value = self.held(dir, stamp, load);
        // unloaded while it was being looked up or loaded
        self.forget_stale();
        value
    }

    fn held(&self, dir: &Path, stamp: Stamp, load: impl FnOnce() -> Result<T, GenError>) -> Result<Arc<T>, GenError> {
        let mut slot = self.slot.lock().unwrap_or_else(PoisonError::into_inner);
        let unloads = self.unloads.load(Ordering::SeqCst);
        if let Some(l) = slot.as_ref()
            && (l.dir.as_path(), &l.stamp, l.unloads) == (dir, &stamp, unloads)
        {
            return Ok(l.value.clone());
        }
        // (the old one is freed first: two of them may not fit)
        *slot = None;
        let value = Arc::new(load()?);
        *slot = Some(Loaded { dir: dir.to_path_buf(), stamp, unloads, value: value.clone() });
        Ok(value)
    }

    /// Let go of what is kept, without waiting: whoever still holds it keeps it, and what is being loaded right now is
    /// not kept.
    fn unload(&self) {
        self.unloads.fetch_add(1, Ordering::SeqCst);
        self.forget_stale();
    }

    fn forget_stale(&self) {
        let mut slot = match self.slot.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::Poisoned(p)) => p.into_inner(),
            // (the load that holds it looks again when it is done)
            Err(TryLockError::WouldBlock) => return,
        };
        if slot.as_ref().is_some_and(|l| l.unloads != self.unloads.load(Ordering::SeqCst)) {
            *slot = None;
        }
    }
}

/// Length and change time of each of the model's files.
type Stamp = Vec<(u64, Option<SystemTime>)>;

/// Where the model's files are (or would be downloaded to). Forgets a model loaded from elsewhere.
pub fn set_model_dir(dir: Option<PathBuf>) {
    let mut d = DIR.lock().unwrap_or_else(PoisonError::into_inner);
    let changed = *d != dir;
    *d = dir;
    drop(d);
    if changed {
        unload();
    }
}

/// The model folder, when set.
pub fn model_dir() -> Option<PathBuf> {
    DIR.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Every file of the model ([`crate::flux2_klein`]) with the size it must have.
fn expected() -> Vec<(&'static str, Option<u64>)> {
    flux2_klein::FILES.iter().chain([&flux2_klein::TOKENIZER]).map(|f| (f.name, pinned(f.size))).collect()
}

#[cfg(not(test))]
fn pinned(size: Option<u64>) -> Option<u64> {
    size
}

/// The tests' stand-in model is a few kilobytes: while one is in use, any size counts.
#[cfg(test)]
fn pinned(size: Option<u64>) -> Option<u64> {
    if tests::STAND_IN.load(Ordering::Relaxed) { None } else { size }
}

/// The [`Stamp`] of `files` in `dir`: `None` unless each is there, not empty and of its size.
fn stamp(dir: &Path, files: &[(&str, Option<u64>)]) -> Option<Stamp> {
    files
        .iter()
        .map(|(name, size)| {
            let m = std::fs::metadata(dir.join(name)).ok()?;
            let right = m.is_file() && m.len() > 0 && size.is_none_or(|s| m.len() == s);
            right.then(|| (m.len(), m.modified().ok()))
        })
        .collect()
}

/// Whether every file is in the folder at its pinned size (the download keeps a half-finished file under another name).
pub fn installed_in(dir: &Path) -> bool {
    stamp(dir, &expected()).is_some()
}

/// Whether the model is ready to use: installed, and this build can run it. A model whose files have gone is dropped.
pub fn available() -> bool {
    let installed = model_dir().is_some_and(|d| installed_in(&d));
    if !installed {
        unload();
    }
    lcc_onnxrt::compiled_in() && installed
}

/// Drop the loaded model (frees its memory; the next fill loads it again). It never waits: a fill that is running keeps
/// its model until it ends, and a model being loaded right now is not kept.
pub fn unload() {
    LOADED.unload();
}

/// The four ONNX Runtime sessions and the tokenizer.
pub struct Model {
    text: Session,
    transformer: Session,
    encoder: Session,
    decoder: Session,
    tokenizer: tokenizer::Tokenizer,
    /// Whether the encoder and decoder were checked to agree ([`check_round_trip`]).
    checked: AtomicBool,
    /// "ONNX Runtime 1.32.0 (WebGPU)", for the result's note.
    pub runs_on: String,
}

fn local(e: impl std::fmt::Display) -> GenError {
    GenError::Local(e.to_string())
}

/// Load a graph on the graphics card, else on the processor.
fn session(dir: &Path, name: &str, cpu_ok: &mut bool) -> Result<Session, GenError> {
    let path = dir.join(name);
    match Session::load_file(&path, Want::Gpu) {
        Ok(s) => Ok(s),
        Err(gpu) => {
            log::info!("FLUX.2 klein: {name} not on the graphics card ({gpu}); using the processor");
            *cpu_ok = false;
            Session::load_file(&path, Want::Cpu { threads: 0 }).map_err(|e| local(format!("could not load {name}: {e}")))
        }
    }
}

impl Model {
    pub fn load(dir: &Path) -> Result<Model, GenError> {
        if !installed_in(dir) {
            return Err(GenError::Local(NOT_INSTALLED.into()));
        }
        lcc_onnxrt::runtime().map_err(local)?;
        let text = lcc_readcap::read_text(&dir.join(TOKENIZER), tokenizer::MAX_FILE, lcc_readcap::Follow::Links).map_err(|e| match e {
            lcc_readcap::ReadError::TooLarge(_) => local("the tokenizer file is larger than expected"),
            e => local(e),
        })?;
        let tokenizer = tokenizer::Tokenizer::from_json(&text).map_err(local)?;
        let mut gpu = true;
        let text = session(dir, TEXT_ENCODER, &mut gpu)?;
        let transformer = session(dir, TRANSFORMER, &mut gpu)?;
        let encoder = session(dir, VAE_ENCODER, &mut gpu)?;
        let decoder = session(dir, VAE_DECODER, &mut gpu)?;
        let runs_on = transformer.describe();
        Ok(Model { text, transformer, encoder, decoder, tokenizer, checked: AtomicBool::new(false), runs_on })
    }
}

/// The model for the folder set with [`set_model_dir`], loaded once and again when its files change.
pub fn model() -> Result<Arc<Model>, GenError> {
    let dir = model_dir().ok_or_else(|| local("no folder is set for AI models"))?;
    let Some(stamp) = stamp(&dir, &expected()) else {
        unload();
        return Err(GenError::Local(NOT_INSTALLED.into()));
    };
    LOADED.get(&dir, stamp, || Model::load(&dir))
}

/// Inputs in `s`'s order, each found by a part of its name.
fn by_name(s: &Session, mut given: Vec<(&str, Input)>) -> Result<Vec<Input>, GenError> {
    let mut out = Vec::with_capacity(s.inputs().len());
    for name in s.inputs() {
        let i = given
            .iter()
            .position(|(k, _)| name == k)
            .or_else(|| given.iter().position(|(k, _)| name.contains(k)))
            .ok_or_else(|| local(format!("the model asks for an input `{name}` this app does not know")))?;
        out.push(given.swap_remove(i).1);
    }
    Ok(out)
}

fn first(out: Vec<Tensor>) -> Result<Tensor, GenError> {
    out.into_iter().next().ok_or_else(|| local("the model gave no answer"))
}

/// Token ids and attention mask of `prompt` in the Qwen3 chat template (thinking off), padded to [`TEXT_TOKENS`].
pub fn prompt_tokens(t: &tokenizer::Tokenizer, prompt: &str) -> Result<(Vec<i64>, Vec<i64>), GenError> {
    let text = format!("<|im_start|>user\n{prompt}<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n");
    let mut ids: Vec<i64> = t.encode(&text).map_err(local)?.into_iter().map(i64::from).collect();
    if ids.len() > TEXT_TOKENS {
        return Err(local(format!(
            "the prompt is too long for the model on this computer: with its instructions it comes to {} tokens and the model reads {TEXT_TOKENS}; shorten it",
            ids.len()
        )));
    }
    let pad = i64::from(t.added_id("<|endoftext|>").ok_or_else(|| local("the tokenizer has no padding token"))?);
    let mut mask = vec![1i64; ids.len()];
    ids.resize(TEXT_TOKENS, pad);
    mask.resize(TEXT_TOKENS, 0);
    Ok((ids, mask))
}

/// The working size for a `w × h` crop: at most [`MAX_SIDE`] a side, whole tokens.
pub fn work_size(w: usize, h: usize) -> Result<(usize, usize), GenError> {
    if w < MIN_SIDE || h < MIN_SIDE {
        return Err(local("the area is too small to generate"));
    }
    let k = (MAX_SIDE as f64 / w.max(h) as f64).min(1.0);
    let snap = |v: usize| (((v as f64 * k) / TOKEN_PX as f64).round() as usize).max(MIN_SIDE / TOKEN_PX) * TOKEN_PX;
    Ok((snap(w), snap(h)))
}

/// `rgb` (`w × h`, 8-bit) resized to `ww × wh` as a `[1, 3, wh, ww]` tensor in −1..1.
fn image_tensor(rgb: &[u8], w: usize, h: usize, ww: usize, wh: usize) -> Result<Tensor, GenError> {
    if w.checked_mul(h).and_then(|n| n.checked_mul(3)) != Some(rgb.len()) {
        return Err(local("the crop's pixels do not fill it"));
    }
    let img = lcc_raster::Rgb32f::from_fn(w, h, |x, y| {
        let i = (y * w + x) * 3;
        let c = |k: usize| f32::from(rgb.get(i + k).copied().unwrap_or(0)) / 255.0;
        [c(0), c(1), c(2)]
    });
    let img = if (w, h) == (ww, wh) { img } else { lcc_raster::resample::resize(&img, ww, wh, lcc_raster::resample::Filter::Mitchell) };
    let n = ww * wh;
    let mut data = vec![0.0f32; 3 * n];
    for (i, p) in img.data.iter().enumerate().take(n) {
        for (k, v) in p.iter().enumerate() {
            if let Some(d) = data.get_mut(k * n + i) {
                *d = v.clamp(0.0, 1.0) * 2.0 - 1.0;
            }
        }
    }
    Tensor::new(vec![1, 3, wh, ww], data).map_err(local)
}

/// An error when `who` answered with anything that is not a number: it would show as black or noise.
fn finite(data: &[f32], who: &str) -> Result<(), GenError> {
    if data.iter().all(|v| v.is_finite()) {
        Ok(())
    } else {
        Err(local(format!("the {who} answered with values that are not numbers, so nothing was made: try again, or download the model again")))
    }
}

/// The transformer's answer for the `n` generated tokens (an export may answer the reference image's too).
fn velocity(pred: &Tensor, n: usize) -> Result<&[f32], GenError> {
    let wrong = || local(format!("unexpected transformer output shape {:?}", pred.shape));
    if !matches!(pred.shape.as_slice(), [1, count, TOKEN_CHANNELS] if *count == n || *count == 2 * n) {
        return Err(wrong());
    }
    let vel = pred.data.get(..n * TOKEN_CHANNELS).ok_or_else(wrong)?;
    finite(vel, "model")?;
    Ok(vel)
}

/// The decoder's `[1, 3, h, w]` answer in −1..1 as 8-bit RGB.
fn to_rgb(t: &Tensor) -> Result<Image, GenError> {
    let [1, 3, h, w] = t.shape[..] else { return Err(local(format!("the image decoder answered {:?}", t.shape))) };
    finite(&t.data, "image decoder")?;
    let n = w * h;
    let mut rgb = vec![0u8; n * 3];
    for i in 0..n {
        for k in 0..3 {
            let v = t.data.get(k * n + i).copied().unwrap_or(0.0);
            let v = ((v + 1.0) * 0.5).clamp(0.0, 1.0);
            if let Some(o) = rgb.get_mut(i * 3 + k) {
                *o = (v * 255.0).round() as u8;
            }
        }
    }
    Ok(Image { width: w, height: h, rgb })
}

impl Model {
    /// The packed tokens `[n, 128]` of an image tensor: the encoder's answer as the transformer reads it. The export's
    /// encoder may answer the normalized patched latent (`[1, 128, h/16, w/16]`), the VAE's latent (`[1, 32, h/8, w/8]`,
    /// patched here) or its mean and spread (`[1, 64, …]`, the mean kept); [`check_round_trip`] catches an answer read
    /// wrongly.
    fn encode(&self, img: Tensor, tw: usize, th: usize) -> Result<Vec<f32>, GenError> {
        let name = self.encoder.inputs().first().cloned().unwrap_or_default();
        let out = first(self.encoder.run_inputs(&by_name(&self.encoder, vec![(name.as_str(), Input::F32(img))])?).map_err(local)?)?;
        let lat = match out.shape[..] {
            [1, c, h, w] if c == TOKEN_CHANNELS && (h, w) == (th, tw) => out.data,
            [1, c, h, w] if (c == sampler::VAE_CHANNELS || c == 2 * sampler::VAE_CHANNELS) && (h, w) == (th * 2, tw * 2) => {
                let mean = out.data.get(..sampler::VAE_CHANNELS * h * w).ok_or_else(|| local("the image encoder's answer is short"))?;
                sampler::patchify(mean, sampler::VAE_CHANNELS, h, w).ok_or_else(|| local("the image encoder's answer is the wrong size"))?
            }
            _ => return Err(local(format!("the image encoder answered {:?}, which this app does not read", out.shape))),
        };
        sampler::pack(&lat, TOKEN_CHANNELS, tw * th).ok_or_else(|| local("the image encoder's answer is the wrong size"))
    }

    /// Packed tokens `[n, 128]` decoded to 8-bit RGB.
    fn decode(&self, tokens: &[f32], tw: usize, th: usize) -> Result<Image, GenError> {
        let lat = sampler::unpack(tokens, TOKEN_CHANNELS, tw * th).ok_or_else(|| local("a latent of the wrong size"))?;
        let name = self.decoder.inputs().first().cloned().unwrap_or_default();
        let wants_vae = self.decoder.input_dims(&name).and_then(|d| d.get(1).copied()) == Some(sampler::VAE_CHANNELS as i64);
        let input = if wants_vae {
            let l = sampler::unpatchify(&lat, TOKEN_CHANNELS, th, tw).ok_or_else(|| local("a latent of the wrong size"))?;
            Tensor::new(vec![1, sampler::VAE_CHANNELS, th * 2, tw * 2], l)
        } else {
            Tensor::new(vec![1, TOKEN_CHANNELS, th, tw], lat)
        }
        .map_err(local)?;
        let image = first(self.decoder.run_inputs(&by_name(&self.decoder, vec![(name.as_str(), Input::F32(input))])?).map_err(local)?)?;
        if image.shape != [1, 3, th * TOKEN_PX, tw * TOKEN_PX] {
            return Err(local(format!("unexpected decoder image shape {:?}", image.shape)));
        }
        to_rgb(&image)
    }

    /// The prompt's `[1, 512, d]` embedding.
    fn embed(&self, prompt: &str) -> Result<Tensor, GenError> {
        let (ids, mask) = prompt_tokens(&self.tokenizer, prompt)?;
        let inputs = by_name(
            &self.text,
            vec![
                ("input_ids", Input::i64(vec![1, TEXT_TOKENS], ids).map_err(local)?),
                ("attention_mask", Input::i64(vec![1, TEXT_TOKENS], mask).map_err(local)?),
            ],
        )?;
        let e = first(self.text.run_inputs(&inputs).map_err(local)?)?;
        match e.shape[..] {
            [1, n, _] if n == TEXT_TOKENS => Ok(e),
            _ => Err(local(format!("the text encoder answered {:?}", e.shape))),
        }
    }
}

fn round_trip_agrees(mean_error: f64) -> bool {
    mean_error.is_finite() && mean_error <= ROUND_TRIP_MAX
}

/// Decode `x0` once and compare it with the crop it was encoded from: an export whose encoder and decoder disagree
/// (a latent read with the wrong scale or layout) would fill with noise, so it is refused in plain words.
fn check_round_trip(m: &Model, x0: &[f32], tw: usize, th: usize, img: &Tensor) -> Result<(), GenError> {
    if m.checked.load(Ordering::Relaxed) {
        return Ok(());
    }
    let back = m.decode(x0, tw, th)?;
    let n = back.width * back.height;
    if n * 3 != img.data.len() {
        return Err(local("the image decoder answered a different size than the encoder was given"));
    }
    let mut err = 0.0f64;
    for i in 0..n {
        for k in 0..3 {
            let want = (img.data.get(k * n + i).copied().unwrap_or(0.0) + 1.0) * 0.5;
            let got = f32::from(back.rgb.get(i * 3 + k).copied().unwrap_or(0)) / 255.0;
            err += f64::from((want - got).abs());
        }
    }
    let mean = err / (n * 3) as f64;
    if !round_trip_agrees(mean) {
        return Err(local(format!(
            "the model's image encoder and decoder do not agree (mean error {:.0} %): this download of FLUX.2 klein is not one this app can use",
            mean * 100.0
        )));
    }
    m.checked.store(true, Ordering::Relaxed);
    Ok(())
}

/// Generate `r.variations` fills of `r` on this computer. `progress(done, total)` after every step; `cancel` is looked
/// at between steps.
pub fn generate(r: &Request, cancel: &AtomicBool, progress: &dyn Fn(u32, u32)) -> Result<Vec<Image>, GenError> {
    if r.intent != Intent::Erase && r.prompt.trim().is_empty() {
        return Err(local("write what to generate"));
    }
    let pixels = r.width.checked_mul(r.height).filter(|&n| n <= 16_777_216).ok_or_else(|| local("the crop is too large"))?;
    if r.rgb.len() != pixels * 3 || r.mask.len() != pixels {
        return Err(local("the selection does not fit the crop"));
    }
    let (ww, wh) = work_size(r.width, r.height)?;
    let (tw, th) = (ww / TOKEN_PX, wh / TOKEN_PX);
    let n = tw * th;
    let variations = r.variations.clamp(1, 4) as usize;
    let total = (2 + STEPS * variations) as u32;
    let stop = || if cancel.load(Ordering::Relaxed) { Err(GenError::Cancelled) } else { Ok(()) };
    progress(0, total);
    stop()?;
    let m = model()?;
    stop()?;
    let text = m.embed(&marked_prompt(r.intent, &r.prompt))?;
    progress(1, total);
    stop()?;
    let photo = image_tensor(&r.rgb, r.width, r.height, ww, wh)?;
    let x0 = m.encode(photo.clone(), tw, th)?;
    check_round_trip(&m, &x0, tw, th, &photo)?;
    let marked = crate::cloud::mark_selection(&r.rgb, &r.mask);
    let reference = m.encode(image_tensor(&marked, r.width, r.height, ww, wh)?, tw, th)?;
    progress(2, total);
    let mask = {
        let mut img = lcc_raster::Plane { width: r.width, height: r.height, data: r.mask.iter().map(|&v| f32::from(v)).collect() };
        if (r.width, r.height) != (ww, wh) {
            img = lcc_raster::resample::resize(&img, ww, wh, lcc_raster::resample::Filter::Bilinear);
        }
        img.data.iter().map(|&v| if v >= 1.0 { 255 } else { 0 }).collect::<Vec<u8>>()
    };
    let keep = sampler::kept_tokens(&mask, ww, wh, tw, th);
    let sigmas = sampler::sigmas(STEPS, n);
    let mut ids = sampler::image_ids(th, tw, 0);
    ids.extend(sampler::image_ids(th, tw, sampler::REFERENCE_T));
    let txt_ids = sampler::text_ids(TEXT_TOKENS);
    let mut out = Vec::with_capacity(variations);
    for v in 0..variations {
        let eps = sampler::noise(r.seed.wrapping_add(v as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1, n * TOKEN_CHANNELS);
        let mut x = eps.clone();
        for (i, pair) in sigmas.windows(2).enumerate() {
            stop()?;
            let [sigma, next] = *pair else { continue };
            let mut hidden = x.clone();
            hidden.extend_from_slice(&reference);
            let inputs = by_name(
                &m.transformer,
                vec![
                    ("encoder_hidden_states", Input::F32(text.clone())),
                    ("hidden_states", Input::F32(Tensor::new(vec![1, 2 * n, TOKEN_CHANNELS], hidden).map_err(local)?)),
                    ("timestep", Input::F32(Tensor::new(vec![1], vec![sigma]).map_err(local)?)),
                    ("img_ids", Input::i64(vec![1, 2 * n, 4], ids.clone()).map_err(local)?),
                    ("txt_ids", Input::i64(vec![1, TEXT_TOKENS, 4], txt_ids.clone()).map_err(local)?),
                ],
            )?;
            let pred = first(m.transformer.run_inputs(&inputs).map_err(local)?)?;
            let vel = velocity(&pred, n)?;
            sampler::step(&mut x, vel, sigma, next, &keep, &x0, &eps, TOKEN_CHANNELS);
            progress((2 + v * STEPS + i + 1) as u32, total);
        }
        stop()?;
        out.push(m.decode(&x, tw, th)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
