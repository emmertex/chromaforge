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
    /// Why that model doesn't load, told to the user.
    pub(crate) refusal: crate::notice::Refusal,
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
        self.refusal.clear();
        match &want {
            Some(dir) => install(dir, activity.clone(), self.refusal.clone()),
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
fn install(dir: &Path, activity: Activity, refusal: crate::notice::Refusal) {
    use std::sync::Arc;

    let folder = dir.to_path_buf();
    let runner = Arc::new(runner::Runner::new(dir.to_path_buf()));
    let run = move |rgb: &[u8], w: usize, h: usize| -> Option<lcc_raster::Plane> {
        let _task = activity.start("segment", "Finding the subject", crate::activity::Cancel::Drop("one model run inside a render; writes nothing"));
        let started = std::time::Instant::now();
        match runner.predict(rgb, w, h) {
            Ok(m) => {
                refusal.clear();
                log::info!("subject model: {w}×{h} in {:?} on {}", started.elapsed(), m.on);
                Some(lcc_raster::Plane { width: m.side, height: m.side, data: m.data })
            }
            Err(e) => {
                log::warn!("subject model: {e}");
                // (a model that loads and fails one run, out of memory say, is not refused)
                if let Some(why) = runner.load_error() {
                    refusal.set(crate::notice::RefusedModel::Subject, &why, &folder);
                }
                None
            }
        }
    };
    install_run(dir, lcc_segment::fetch::BIREFNET_FILES.iter().map(|f| f.name), Arc::new(run));
}

/// Install `run` as the pipeline's subject model, named for the render caches by the files of `files` in `dir` as they
/// are now (taken here, once: [`super::identity::model_identity`]). The one place the subject model is installed from
/// files, with or without the model code itself (the default build's tests call it with a stand-in).
#[cfg(any(feature = "sam", test))]
pub(crate) fn install_run<'a>(dir: &Path, files: impl IntoIterator<Item = &'a str>, run: std::sync::Arc<lcc_pipeline::auto_mask::SubjectModel>) {
    let identity = super::identity::model_identity(dir, files);
    lcc_pipeline::auto_mask::set_subject_model_identified(Some(run), identity);
}

/// Runs the subject model on the graphics cards — one model per card, each photo on the card that would finish it
/// first by the cards' own measured run times, so a batch keeps both busy — and on the processor (candle: Metal on
/// macOS) when no card can. On macOS the candle model on Metal goes first, the cards only if it fails
/// ([`runner::first_backend`]): the wgpu runner is 3 to 4 times slower on Apple GPUs.
#[cfg(feature = "sam")]
pub mod runner {
    use std::path::PathBuf;
    use std::sync::{Arc, Condvar, Mutex, PoisonError};
    use std::time::{Duration, Instant};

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
        /// How long a run took on this card lately (a moving average of the model's own run, loading left out); `None`
        /// until one ran.
        took: Option<Duration>,
        /// When the run on the card now started.
        since: Option<Instant>,
    }

    impl<M> Default for Slot<M> {
        fn default() -> Self {
            Self { model: None, busy: false, dead: false, took: None, since: None }
        }
    }

    impl<M> Slot<M> {
        /// When this card would have a photo's run done, counted from `now`: its own run time, after what is left of
        /// the run it does now. A run past its usual time is taken to need as long again, so a card that stalls
        /// loses its photos to the other one. A card not measured yet counts as instant, so each card is tried.
        fn done_after(&self, now: Instant) -> Duration {
            let took = self.took.unwrap_or(Duration::ZERO);
            let left = match (self.busy, self.since) {
                (true, Some(t)) => {
                    let ran = now.saturating_duration_since(t);
                    if ran < took { took - ran } else { ran }
                }
                _ => Duration::ZERO,
            };
            took.saturating_add(left)
        }
    }

    /// One model per graphics card, both at once for a batch. Each photo goes to the card that would finish it first,
    /// by the run times measured on each card (a card that also renders the export runs the model slower); on a tie,
    /// the second card, so the card for editing stays with the photo on screen.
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
                let mut ran = None;
                match model.and_then(|m| {
                    let started = Instant::now();
                    let r = f(&m);
                    ran = Some(started.elapsed());
                    r.map(|r| (m, r))
                }) {
                    Ok((m, r)) => {
                        self.release(i, Some(m), false, ran);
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
                        self.release(i, None, !passing, None);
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

        /// The card that would finish a photo first ([`Slot::done_after`]); waits while that card is busy and still
        /// the first to finish.
        fn acquire(&self) -> Option<(usize, Option<Arc<M>>)> {
            let mut s = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                let now = Instant::now();
                let (i, done) = s.iter().enumerate().filter(|(_, x)| !x.dead).map(|(i, x)| (i, x.done_after(now))).min_by_key(|&(i, d)| (d, i))?;
                let slot = s.get_mut(i)?;
                if !slot.busy {
                    slot.busy = true;
                    slot.since = Some(now);
                    return Some((i, slot.model.clone()));
                }
                // woken when a card frees; else once the busy card's run should be over, to choose again
                let left = done.saturating_sub(slot.took.unwrap_or(Duration::ZERO));
                s = self
                    .freed
                    .wait_timeout(s, left.clamp(Duration::from_millis(1), Duration::from_millis(500)))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
        }

        /// Free card `i`, with how long the model ran on it (`ran`, for its moving average) when it did.
        fn release(&self, i: usize, model: Option<Arc<M>>, dead: bool, ran: Option<Duration>) {
            let mut s = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(slot) = s.get_mut(i) {
                slot.busy = false;
                slot.since = None;
                if let Some(ran) = ran {
                    slot.took = Some(match slot.took {
                        Some(t) => t.mul_f64(0.75).saturating_add(ran.mul_f64(0.25)),
                        None => ran,
                    });
                }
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

    /// Which implementation takes a photo first.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Backend {
        /// The wgpu runner on the graphics cards ([`Cards`]); the candle model when no card can.
        Cards,
        /// The candle model (Metal on macOS, else the CPU); the cards only when it fails.
        Candle,
    }

    /// The backend a photo goes to first. On macOS it is the candle model on Metal: measured on 2026-12-14 with this
    /// model on an M4 (10-core GPU) 4.0 s a photo against 13.8 s on the wgpu runner, and on an M4 Max (40-core GPU)
    /// 1.2 to 1.5 s against 4.4 s, 3 to 4 times faster on both. The runner's kernels are plain f32 tiles written
    /// for desktop Vulkan and DX12 (where it takes 2.2 s against 14 s on the CPU), with no Apple-specific path. Elsewhere
    /// the runner leads. `<PREFIX>_SUBJECT_BACKEND` = `wgpu` or `candle` overrides it (for benchmarks); any other value
    /// is ignored with a warning, as is an empty one.
    pub(crate) fn first_backend(macos: bool, over: Option<&str>) -> Backend {
        let default = if macos { Backend::Candle } else { Backend::Cards };
        match over.map(str::trim) {
            None | Some("") => default,
            Some(v) if v.eq_ignore_ascii_case("wgpu") => Backend::Cards,
            Some(v) if v.eq_ignore_ascii_case("candle") => Backend::Candle,
            Some(v) => {
                log::warn!("subject model: ignoring the backend `{v}` (use `wgpu` or `candle`)");
                default
            }
        }
    }

    pub struct Runner {
        dir: PathBuf,
        cards: Cards<gpu::Subject>,
        checkpoint: Mutex<Option<Arc<Ck>>>,
        cpu: Mutex<Option<BiRefNet>>,
        first: Backend,
        /// Why the candle model last failed to load (`None` once it has loaded).
        refused: Mutex<Option<String>>,
    }

    impl Runner {
        pub fn new(dir: PathBuf) -> Self {
            let first = first_backend(cfg!(target_os = "macos"), lcc_brand::env("SUBJECT_BACKEND").as_deref());
            Self { dir, cards: Cards::new(), checkpoint: Mutex::new(None), cpu: Mutex::new(None), first, refused: Mutex::new(None) }
        }

        fn load(&self, card: Card) -> Result<gpu::Subject, String> {
            let ck = checkpoint(&self.checkpoint, &self.dir.join(cpu::WEIGHTS_FILE))?;
            let started = std::time::Instant::now();
            let m = gpu::load(card, &*ck)?;
            log::info!("subject model: loaded on {} in {:?}, {} MiB of weights", m.device(), started.elapsed(), m.memory().0 >> 20);
            Ok(m)
        }

        /// The matte of an RGB image (8-bit, row-major, `w × h`): by the first backend ([`first_backend`]), and by the
        /// other when that one can't.
        pub fn predict(&self, rgb: &[u8], w: usize, h: usize) -> Result<Matte, String> {
            let side = cpu::DEFAULT_INPUT;
            let planar = cpu::preprocess(rgb, w, h, side).map_err(|e| e.to_string())?;
            let on_cards = || self.cards.run("subject model", |c| self.load(c), |m| Ok(Matte { side, data: m.run(&planar, side)?, on: m.device() }));
            match self.first {
                Backend::Cards => match on_cards() {
                    Some(m) => Ok(m),
                    None => self.on_cpu(rgb, w, h),
                },
                Backend::Candle => self.on_cpu(rgb, w, h).or_else(|e| {
                    log::warn!("subject model on candle: {e}; trying the graphics cards");
                    on_cards().ok_or(e)
                }),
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

        /// Why the model's files couldn't be loaded at the last try; `None` when they could.
        pub fn load_error(&self) -> Option<String> {
            self.refused.lock().unwrap_or_else(PoisonError::into_inner).clone()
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
                    .map_err(|e| e.to_string());
                *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = b.as_ref().err().cloned();
                *m = Some(b?);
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

        /// Mac: candle first; elsewhere: the cards first; the override wins either way, in any case and with
        /// spaces around it. An empty or unknown value changes nothing (the unknown one is logged).
        #[test]
        fn the_first_backend_follows_the_platform_unless_overridden() {
            assert_eq!(first_backend(true, None), Backend::Candle);
            assert_eq!(first_backend(false, None), Backend::Cards);
            for macos in [true, false] {
                assert_eq!(first_backend(macos, Some("wgpu")), Backend::Cards);
                assert_eq!(first_backend(macos, Some("candle")), Backend::Candle);
                assert_eq!(first_backend(macos, Some(" WGPU ")), Backend::Cards, "case and spaces");
                assert_eq!(first_backend(macos, Some("Candle\n")), Backend::Candle, "case and a newline");
                let default = first_backend(macos, None);
                for odd in ["", "   ", "gpu", "metal", "wgpu,candle", "0", "candles"] {
                    assert_eq!(first_backend(macos, Some(odd)), default, "`{odd}` is ignored (macos {macos})");
                }
            }
        }

        /// A model that takes `ms(card)` milliseconds a run and says which card it ran on.
        fn timed(cards: &Cards<Card>, ms: impl Fn(Card) -> u64) -> Card {
            cards
                .run("test model", Ok, |c: &Card| {
                    std::thread::sleep(Duration::from_millis(ms(*c)));
                    Ok(*c)
                })
                .expect("a card ran it")
        }

        /// Each card runs a photo once, then every photo of a one-at-a-time batch goes to the card that runs the model
        /// faster (it used to go to the second card whatever the speed: the editing card three times faster sat idle).
        #[test]
        fn each_photo_goes_to_the_card_that_runs_the_model_faster() {
            let cards = Cards::new();
            let ms = |c: Card| if c == Card::Second { 60 } else { 5 };
            let on: Vec<Card> = (0..8).map(|_| timed(&cards, ms)).collect();
            assert_eq!(on[..2], [Card::Second, Card::Editing], "each card is tried once: {on:?}");
            assert!(on[2..].iter().all(|c| *c == Card::Editing), "the slower card took a photo: {on:?}");
            // the other way round: the second card the faster one
            let cards = Cards::new();
            let on: Vec<Card> = (0..8).map(|_| timed(&cards, |c| ms(c.other()))).collect();
            assert!(on[2..].iter().all(|c| *c == Card::Second), "{on:?}");
        }

        /// Two photos at once on cards of the same speed: one on each card (a card that is busy would finish the
        /// second photo later than the free one).
        #[test]
        fn two_photos_at_once_run_on_both_cards() {
            let cards = Cards::new();
            let ms = |_| 80;
            timed(&cards, ms);
            timed(&cards, ms);
            let mut on = std::thread::scope(|t| {
                let a = t.spawn(|| timed(&cards, ms));
                let b = t.spawn(|| timed(&cards, ms));
                [a.join().unwrap(), b.join().unwrap()]
            });
            on.sort_by_key(|c| *c == Card::Editing);
            assert_eq!(on, [Card::Second, Card::Editing]);
        }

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
fn install(_: &Path, _: Activity, _: crate::notice::Refusal) {}
