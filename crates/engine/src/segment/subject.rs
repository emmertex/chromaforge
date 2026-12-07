//! The Subject (and Background) AI mask model: BiRefNet_lite (`lcc_segment::birefnet`, MIT
//! code and weights).
//!
//! Downloaded only when asked for (`segment.subject.download`, 178 MB, pinned by size and
//! SHA-256, from the author's Hugging Face repository). Once its folder holds the weights, the
//! model is installed as the pipeline's subject model ([`lcc_pipeline::auto_mask::set_subject_model`]):
//! Subject and Background masks then use its selection, computed once per photo (cached) and shown
//! in the activity stack while it runs. Without it they keep the photo analysis of
//! `auto_mask.rs`. A failure to load or run the model is logged and falls back the same way.

use std::path::{Path, PathBuf};

use crate::activity::Activity;

/// Download size of the model.
pub const MODEL_BYTES: u64 = 177_634_392;
pub const LICENSE_NAME: &str = "MIT";
pub const LICENSE_URL: &str = "https://huggingface.co/ZhengPeng7/BiRefNet_lite";

/// The subject model's folder and download.
#[derive(Default)]
pub struct Subject {
    /// Where `model.safetensors` lives (`None`: no model).
    pub dir: Option<PathBuf>,
    #[cfg(feature = "sam")]
    download: super::download::Downloader,
    /// The folder the installed pipeline model was loaded from.
    installed_from: Option<PathBuf>,
}

impl Subject {
    /// Whether the weights are in place.
    pub fn installed(&self) -> bool {
        #[cfg(feature = "sam")]
        if let Some(d) = &self.dir {
            return lcc_segment::birefnet::is_model_dir(d);
        }
        false
    }

    /// Whether the pipeline uses the model now.
    pub fn active(&self) -> bool {
        self.installed_from.is_some() && lcc_pipeline::auto_mask::has_subject_model()
    }

    /// Install the model for the pipeline when its weights are present (idempotent), or remove
    /// it when they aren't. Inference runs hold an activity row (`segment`, "Finding the subject").
    pub fn sync(&mut self, activity: &Activity) {
        let want = self.installed().then(|| self.dir.clone()).flatten();
        if want == self.installed_from {
            return;
        }
        match &want {
            Some(dir) => install(dir, activity.clone()),
            None => lcc_pipeline::auto_mask::set_subject_model(None),
        }
        self.installed_from = want;
    }

    pub fn download_status(&self) -> super::DownloadStatus {
        #[cfg(feature = "sam")]
        {
            let s = self.download.status();
            super::DownloadStatus {
                running: s.running,
                done: s.done,
                total: s.total,
                file: s.file,
                error: s.error,
                finished: s.finished,
                cancelled: s.cancelled,
            }
        }
        #[cfg(not(feature = "sam"))]
        super::DownloadStatus::default()
    }

    /// Start the download in the background. `Ok(false)` when installed or already running.
    pub fn start_download(&self, activity: &Activity) -> Result<bool, String> {
        if !super::Segmenter::AVAILABLE {
            return Err("AI masks are not available in this build".into());
        }
        let dir = self.dir.clone().ok_or("no folder is set for the subject model")?;
        if self.installed() {
            return Ok(false);
        }
        #[cfg(feature = "sam")]
        {
            use lcc_segment::fetch;
            let env = lcc_brand::env(fetch::BIREFNET_MIRRORS_ENV);
            let mirrors = fetch::birefnet_mirrors(env.as_deref());
            self.download.start(fetch::BIREFNET_FILES, Vec::new(), mirrors, dir, fetch::Options::default(), activity, "BiRefNet")
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (dir, activity);
            Ok(false)
        }
    }

    pub fn cancel_download(&self) -> bool {
        #[cfg(feature = "sam")]
        return self.download.cancel();
        #[cfg(not(feature = "sam"))]
        false
    }
}

/// Install the model in `dir` as the pipeline's subject model (loaded on first use).
#[cfg(feature = "sam")]
fn install(dir: &Path, activity: Activity) {
    use std::sync::Arc;

    let runner = Arc::new(runner::Runner::new(dir.to_path_buf()));
    let run = move |rgb: &[u8], w: usize, h: usize| -> Option<lcc_raster::Plane> {
        let _task = activity.start("segment", "Finding the subject", crate::activity::Cancel::Drop("one model run inside a render; writes nothing"));
        let started = std::time::Instant::now();
        match runner.predict(rgb, w, h) {
            Ok(m) => {
                log::info!("subject model: {w}×{h} in {:?} on {}", started.elapsed(), m.on);
                Some(lcc_raster::Plane { width: m.side, height: m.side, data: m.data })
            }
            Err(e) => {
                log::warn!("subject model: {e}");
                None
            }
        }
    };
    lcc_pipeline::auto_mask::set_subject_model(Some(Arc::new(run)));
}

/// Runs the subject model on the graphics cards — one model per card, the second card first so the card for
/// editing stays with the photo on screen, so a batch keeps both busy — and on the processor (candle: Metal on macOS)
/// when no card can.
#[cfg(feature = "sam")]
pub mod runner {
    use std::path::PathBuf;
    use std::sync::{Arc, Condvar, Mutex, PoisonError};

    use lcc_gpu::birefnet::{self as gpu, Card};
    use lcc_segment::birefnet::{self as cpu, BiRefNet};

    /// A checkpoint's tensors for the GPU runner.
    pub(crate) struct Ck(pub(crate) cpu::Checkpoint);

    impl gpu::Checkpoint for Ck {
        fn shape(&self, name: &str) -> Option<Vec<usize>> {
            self.0.shape(name)
        }

        fn read(&self, name: &str) -> Result<Vec<f32>, String> {
            self.0.read(name).map_err(|e| e.to_string())
        }
    }

    /// The checkpoint at `path`, opened once and kept for loading on the other card.
    pub(crate) fn checkpoint(cache: &Mutex<Option<Arc<Ck>>>, path: &std::path::Path) -> Result<Arc<Ck>, String> {
        let mut c = cache.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(ck) = &*c {
            return Ok(ck.clone());
        }
        let ck = Arc::new(Ck(cpu::Checkpoint::open(path).map_err(|e| e.to_string())?));
        *c = Some(ck.clone());
        Ok(ck)
    }

    struct Slot<M> {
        model: Option<Arc<M>>,
        busy: bool,
        /// The card can't run the model (none there, a device error): the other card and the CPU carry on.
        dead: bool,
    }

    impl<M> Default for Slot<M> {
        fn default() -> Self {
            Self { model: None, busy: false, dead: false }
        }
    }

    /// One model per graphics card, the second card first (so the card for editing stays with the photo on screen) and
    /// both at once for a batch.
    pub(crate) struct Cards<M> {
        /// One per card, in [`gpu::CARDS`] order.
        slots: Mutex<[Slot<M>; 2]>,
        freed: Condvar,
    }

    impl<M> Cards<M> {
        pub(crate) fn new() -> Self {
            Self { slots: Mutex::new([Slot::default(), Slot::default()]), freed: Condvar::new() }
        }

        /// `f` on a free card's model (made with `load` on first use); waits while every usable card is busy. `None`
        /// when no card can run it (the caller falls back to the CPU).
        pub(crate) fn run<R>(&self, what: &str, load: impl Fn(Card) -> Result<M, String>, f: impl Fn(&M) -> Result<R, String>) -> Option<R> {
            while let Some((i, model)) = self.acquire() {
                let card = gpu::CARDS.get(i).copied().unwrap_or(Card::Editing);
                let model = match model {
                    Some(m) => Ok(m),
                    None => load(card).map(Arc::new),
                };
                match model.and_then(|m| f(&m).map(|r| (m, r))) {
                    Ok((m, r)) => {
                        self.release(i, Some(m), false);
                        return Some(r);
                    }
                    Err(e) => {
                        // out of memory on a busy card is passing: this photo goes elsewhere, the card stays
                        let passing = e.contains("out of memory");
                        log::warn!(
                            "{what} on the {} graphics card: {e}; {}",
                            card.id(),
                            if passing { "this photo goes elsewhere" } else { "not using it again" }
                        );
                        self.release(i, None, !passing);
                        if passing {
                            break;
                        }
                    }
                }
            }
            None
        }

        /// The model on `card` alone (tests and benchmarks), made with `load` if need be.
        pub(crate) fn model_on(&self, card: Card, load: impl Fn(Card) -> Result<M, String>) -> Result<Arc<M>, String> {
            let i = gpu::CARDS.iter().position(|c| *c == card).ok_or("no such card")?;
            if let Some(m) = self.slots.lock().unwrap_or_else(PoisonError::into_inner).get(i).and_then(|s| s.model.clone()) {
                return Ok(m);
            }
            let m = Arc::new(load(card)?);
            if let Some(s) = self.slots.lock().unwrap_or_else(PoisonError::into_inner).get_mut(i) {
                s.model = Some(m.clone());
            }
            Ok(m)
        }

        fn acquire(&self) -> Option<(usize, Option<Arc<M>>)> {
            let mut s = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if s.iter().all(|x| x.dead) {
                    return None;
                }
                if let Some((i, slot)) = s.iter_mut().enumerate().find(|(_, x)| !x.dead && !x.busy) {
                    slot.busy = true;
                    return Some((i, slot.model.clone()));
                }
                s = self.freed.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        }

        fn release(&self, i: usize, model: Option<Arc<M>>, dead: bool) {
            let mut s = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(slot) = s.get_mut(i) {
                slot.busy = false;
                if dead {
                    slot.dead = true;
                    slot.model = None;
                } else if model.is_some() {
                    slot.model = model;
                }
            }
            drop(s);
            self.freed.notify_all();
        }
    }

    /// A predicted matte: `side²` probabilities over the square input the photo was stretched to.
    pub struct Matte {
        pub side: usize,
        pub data: Vec<f32>,
        /// Where it ran ("NVIDIA GeForce RTX 4070 SUPER (Vulkan)", "the CPU").
        pub on: String,
    }

    pub struct Runner {
        dir: PathBuf,
        cards: Cards<gpu::Subject>,
        checkpoint: Mutex<Option<Arc<Ck>>>,
        cpu: Mutex<Option<BiRefNet>>,
    }

    impl Runner {
        pub fn new(dir: PathBuf) -> Self {
            Self { dir, cards: Cards::new(), checkpoint: Mutex::new(None), cpu: Mutex::new(None) }
        }

        fn load(&self, card: Card) -> Result<gpu::Subject, String> {
            let ck = checkpoint(&self.checkpoint, &self.dir.join(cpu::WEIGHTS_FILE))?;
            let started = std::time::Instant::now();
            let m = gpu::load(card, &*ck)?;
            log::info!("subject model: loaded on {} in {:?}, {} MiB of weights", m.device(), started.elapsed(), m.memory().0 >> 20);
            Ok(m)
        }

        /// The matte of an RGB image (8-bit, row-major, `w × h`): on a graphics card, else the CPU.
        pub fn predict(&self, rgb: &[u8], w: usize, h: usize) -> Result<Matte, String> {
            let side = cpu::DEFAULT_INPUT;
            let planar = cpu::preprocess(rgb, w, h, side).map_err(|e| e.to_string())?;
            let ran = self.cards.run("subject model", |c| self.load(c), |m| Ok(Matte { side, data: m.run(&planar, side)?, on: m.device() }));
            match ran {
                Some(m) => Ok(m),
                None => self.on_cpu(rgb, w, h),
            }
        }

        /// Device memory of the model on `card` (benchmarks), loaded if need be: its weights, and the most one photo's run
        /// has held on that card so far, in bytes.
        pub fn memory_on(&self, card: Card) -> Result<(u64, u64), String> {
            Ok(self.cards.model_on(card, |c| self.load(c))?.memory())
        }

        /// Only the model on `card` (tests and benchmarks), loaded if need be.
        pub fn predict_on(&self, card: Card, rgb: &[u8], w: usize, h: usize) -> Result<Matte, String> {
            let side = cpu::DEFAULT_INPUT;
            let planar = cpu::preprocess(rgb, w, h, side).map_err(|e| e.to_string())?;
            let m = self.cards.model_on(card, |c| self.load(c))?;
            Ok(Matte { side, data: m.run(&planar, side)?, on: m.device() })
        }

        /// The candle model: Metal on macOS (when a GPU is there), else the CPU, one photo at a time.
        pub fn on_cpu(&self, rgb: &[u8], w: usize, h: usize) -> Result<Matte, String> {
            let mut m = self.cpu.lock().unwrap_or_else(PoisonError::into_inner);
            if m.is_none() {
                let b = BiRefNet::load(&self.dir)
                    .or_else(|e| {
                        log::warn!("subject model on the GPU: {e}; using the CPU");
                        BiRefNet::load_cpu(&self.dir)
                    })
                    .map_err(|e| e.to_string())?;
                *m = Some(b);
            }
            let model = m.as_ref().ok_or("no model")?;
            let mut result = model.predict(rgb, w, h);
            // a GPU (Metal) run that fails — an op the device lacks, a virtual GPU without room —
            // falls back to the CPU, which then keeps the model
            if let Err(e) = &result
                && !model.on_cpu()
            {
                log::warn!("subject model on the GPU: {e}; using the CPU");
                let b = BiRefNet::load_cpu(&self.dir).map_err(|e| e.to_string())?;
                result = b.predict(rgb, w, h);
                *m = Some(b);
            }
            let on = if m.as_ref().is_some_and(BiRefNet::on_cpu) { "the CPU" } else { "the GPU (candle)" };
            let p = result.map_err(|e| e.to_string())?;
            Ok(Matte { side: p.side, data: p.data, on: on.into() })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The model on each graphics card gives the CPU's matte (tiny random checkpoint, all of the network's parts:
        /// shifted windows, patch merging, multi-scale input, deformable ASPP, gates).
        #[test]
        fn the_subject_model_on_a_graphics_card_matches_the_cpu() {
            let dir = std::env::temp_dir().join(format!("lcc-subject-gpu-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join(cpu::WEIGHTS_FILE);
            cpu::write_tiny_checkpoint(&path, 4).unwrap();
            let side = 64;
            let (w, h) = (90, 70);
            let rgb: Vec<u8> = (0..w * h * 3).map(|i| ((i * 37 + (i / (w * 3)) * 11) % 251) as u8).collect();
            let mut reference = BiRefNet::load_cpu(&dir).unwrap();
            reference.set_input(side);
            let want = reference.predict(&rgb, w, h).unwrap();
            let ck = Ck(cpu::Checkpoint::open(&path).unwrap());
            let planar = cpu::preprocess(&rgb, w, h, side).unwrap();
            let mut ran = 0;
            for card in gpu::CARDS {
                let m = match gpu::load(card, &ck) {
                    Ok(m) => m,
                    Err(e) => {
                        eprintln!("{}: {e}", card.id());
                        continue;
                    }
                };
                // both matrix-product kernels (the large tiles only run at real sizes otherwise)
                for big in [false, true] {
                    gpu::big_tiles_always(big);
                    let got = m.run(&planar, side);
                    gpu::big_tiles_always(false);
                    let got = got.unwrap();
                    assert_eq!(got.len(), want.data.len());
                    let worst = got.iter().zip(&want.data).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
                    let spread = want.data.iter().fold(0f32, |a, v| a.max((v - 0.5).abs()));
                    assert!(
                        worst < 1e-4 + spread * 1e-2,
                        "{} (large tiles {big}): GPU differs from the CPU by {worst} (matte spread {spread})",
                        m.device()
                    );
                }
                // it counts its device memory: the weights, and the photo's tensors
                let (weights, run) = m.memory();
                assert!(weights > 0 && run > 0, "{}: memory {weights} + {run}", m.device());
                ran += 1;
            }
            let _ = std::fs::remove_dir_all(&dir);
            if ran == 0 {
                lcc_testkit::skip!(Gpu, "no graphics card for the subject model");
            }
        }
    }
}

#[cfg(not(feature = "sam"))]
fn install(_: &Path, _: Activity) {}
