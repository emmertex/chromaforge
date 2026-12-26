//! The scene model for Sky, Landscape and People masks: EoMT-S COCO panoptic
//! (`lcc_segment::scene`, MIT weights, trained on COCO), an on-request download of
//! [`lcc_segment::models::SCENE`].
//!
//! It is the user's choice ([`super::models::SceneModel`], `ai.models.setSceneModel`): by
//! default those masks keep the photo analysis of `auto_mask.rs`, as before. Once EoMT is
//! chosen and its files are in place, it is installed as the pipeline's scene model
//! ([`lcc_pipeline::scene_model::set_scene_model`]): Sky, Landscape (water, vegetation) and
//! People then use its selections, computed once per photo (cached) with an activity row while
//! it runs. A failure to load or run it is logged and the photo analysis stands in.

use std::path::{Path, PathBuf};

use crate::activity::Activity;

/// Which folder the installed pipeline model was loaded from.
#[derive(Default)]
pub struct SceneMasks {
    installed_from: Option<PathBuf>,
    /// Why that model doesn't load, told to the user.
    pub(crate) refusal: crate::notice::Refusal,
}

impl SceneMasks {
    /// Install the model from `want` (idempotent), or remove it with `None`.
    pub fn sync(&mut self, want: Option<PathBuf>, activity: &Activity) {
        if want == self.installed_from {
            return;
        }
        self.refusal.clear();
        match &want {
            Some(dir) => install(dir, activity.clone(), self.refusal.clone()),
            None => lcc_pipeline::scene_model::set_scene_model(None),
        }
        self.installed_from = want;
    }

    /// Whether the pipeline uses the scene model now.
    pub fn active(&self) -> bool {
        self.installed_from.is_some() && lcc_pipeline::scene_model::has_scene_model()
    }
}

/// The COCO panoptic classes each selection sums.
#[cfg(feature = "sam")]
fn is_sky(l: &str) -> bool {
    l.starts_with("sky")
}
#[cfg(feature = "sam")]
fn is_water(l: &str) -> bool {
    matches!(l, "sea" | "river" | "water-other")
}
#[cfg(feature = "sam")]
fn is_vegetation(l: &str) -> bool {
    matches!(l, "tree-merged" | "grass-merged" | "flower" | "pottedplant")
}
#[cfg(feature = "sam")]
fn is_mountains(l: &str) -> bool {
    matches!(l, "mountain-merged" | "rock-merged")
}
#[cfg(feature = "sam")]
fn is_architecture(l: &str) -> bool {
    matches!(
        l,
        "building-other-merged"
            | "house"
            | "roof"
            | "bridge"
            | "tent"
            | "fence-merged"
            | "wall-brick"
            | "wall-stone"
            | "wall-tile"
            | "wall-wood"
            | "wall-other-merged"
            | "window-other"
    )
}
#[cfg(feature = "sam")]
fn is_natural_ground(l: &str) -> bool {
    matches!(l, "dirt-merged" | "sand" | "snow" | "gravel")
}
#[cfg(feature = "sam")]
fn is_artificial_ground(l: &str) -> bool {
    matches!(l, "road" | "pavement-merged" | "railroad" | "platform" | "playingfield" | "stairs")
}

/// A scene segmentation as the pipeline's selections.
#[cfg(feature = "sam")]
pub(crate) fn selection(s: &lcc_segment::scene::Scene) -> lcc_pipeline::scene_model::SceneSelection {
    use lcc_segment::scene::class_ids;
    let plane = |pred: fn(&str) -> bool| lcc_raster::Plane { width: s.width, height: s.height, data: s.class_probability(&class_ids(pred)) };
    lcc_pipeline::scene_model::SceneSelection {
        sky: plane(is_sky),
        water: plane(is_water),
        vegetation: plane(is_vegetation),
        person: plane(|l| l == "person"),
        terrain: vec![
            ("mountains", plane(is_mountains)),
            ("architecture", plane(is_architecture)),
            ("natural ground", plane(is_natural_ground)),
            ("artificial ground", plane(is_artificial_ground)),
        ],
    }
}

/// Install the model in `dir` as the pipeline's scene model (loaded on first use).
#[cfg(feature = "sam")]
fn install(dir: &Path, activity: Activity, refusal: crate::notice::Refusal) {
    use std::sync::Arc;

    let folder = dir.to_path_buf();
    let runner = Arc::new(runner::SceneRunner::new(dir.to_path_buf()));
    let run = move |rgb: &[u8], w: usize, h: usize| -> Option<lcc_pipeline::scene_model::SceneSelection> {
        let _task = activity.start(
            "segment",
            "Finding sky, water, plants and people",
            crate::activity::Cancel::Drop("one model run inside a render; writes nothing"),
        );
        let started = std::time::Instant::now();
        match runner.segment(rgb, w, h) {
            Ok((s, on)) => {
                refusal.clear();
                log::info!("scene model: {w}×{h} in {:?} on {on}", started.elapsed());
                Some(selection(&s))
            }
            Err(e) => {
                log::warn!("scene model: {e}");
                if let Some(why) = runner.load_error() {
                    refusal.set(crate::notice::RefusedModel::Scene, &why, &folder);
                }
                None
            }
        }
    };
    install_run(dir, lcc_segment::models::SCENE_FILES.iter().map(|f| f.name), Arc::new(run));
}

/// Install `run` as the pipeline's scene model, named for the render caches by the files of `files` in `dir` as they are
/// now (taken here, once: [`super::identity::model_identity`]). See [`super::subject::install_run`].
#[cfg(any(feature = "sam", test))]
pub(crate) fn install_run<'a>(dir: &Path, files: impl IntoIterator<Item = &'a str>, run: std::sync::Arc<lcc_pipeline::scene_model::SceneModel>) {
    let identity = super::identity::model_identity(dir, files);
    lcc_pipeline::scene_model::set_scene_model_identified(Some(run), identity);
}

/// Runs the scene model on the graphics cards (one per card, each photo on the card that would finish it first, like the subject model) and on
/// the processor (candle: Metal on macOS) when no card can.
#[cfg(feature = "sam")]
pub mod runner {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex, PoisonError};

    use lcc_gpu::birefnet::{self as gpu, Card};
    use lcc_segment::scene::{self as cpu, Scene, SceneModel};

    use crate::segment::subject::runner::{Cards, Ck, checkpoint};

    pub struct SceneRunner {
        dir: PathBuf,
        cards: Cards<gpu::Scene>,
        checkpoint: Mutex<Option<Arc<Ck>>>,
        cpu: Mutex<Option<SceneModel>>,
        /// Why the candle model last failed to load (`None` once it has loaded).
        refused: Mutex<Option<String>>,
    }

    impl SceneRunner {
        pub fn new(dir: PathBuf) -> Self {
            Self { dir, cards: Cards::new(), checkpoint: Mutex::new(None), cpu: Mutex::new(None), refused: Mutex::new(None) }
        }

        fn load(&self, card: Card) -> Result<gpu::Scene, String> {
            let ck = checkpoint(&self.checkpoint, &self.dir.join(lcc_segment::WEIGHTS_FILE))?;
            let started = std::time::Instant::now();
            let m = gpu::load_scene(card, &*ck)?;
            log::info!("scene model: loaded on {} in {:?}, {} MiB of weights", m.device(), started.elapsed(), m.memory().0 >> 20);
            Ok(m)
        }

        /// The scene of an RGB image (8-bit, row-major, `w × h`) and where it ran: on a graphics card, else the CPU.
        pub fn segment(&self, rgb: &[u8], w: usize, h: usize) -> Result<(Scene, String), String> {
            let (planar, iw, ih) = SceneModel::preprocess(rgb, w, h).map_err(|e| e.to_string())?;
            let ran = self.cards.run("scene model", |c| self.load(c), |m| Ok((m.run(&planar)?, m.device())));
            match ran {
                Some((raw, on)) => {
                    Ok((cpu::postprocess_values(raw.mask_logits, raw.class_logits, raw.queries, iw, ih).map_err(|e| e.to_string())?, on))
                }
                None => Ok((self.on_cpu(rgb, w, h)?, "the CPU".into())),
            }
        }

        /// Device memory of the model on `card` (benchmarks), loaded if need be: see `Runner::memory_on`.
        pub fn memory_on(&self, card: Card) -> Result<(u64, u64), String> {
            Ok(self.cards.model_on(card, |c| self.load(c))?.memory())
        }

        /// Only the model on `card` (tests and benchmarks), loaded if need be.
        pub fn segment_on(&self, card: Card, rgb: &[u8], w: usize, h: usize) -> Result<Scene, String> {
            let (planar, iw, ih) = SceneModel::preprocess(rgb, w, h).map_err(|e| e.to_string())?;
            let m = self.cards.model_on(card, |c| self.load(c))?;
            let raw = m.run(&planar)?;
            cpu::postprocess_values(raw.mask_logits, raw.class_logits, raw.queries, iw, ih).map_err(|e| e.to_string())
        }

        /// Why the model's files couldn't be loaded at the last try; `None` when they could.
        pub fn load_error(&self) -> Option<String> {
            self.refused.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }

        /// The candle model: Metal on macOS (when a GPU is there), else the CPU.
        pub fn on_cpu(&self, rgb: &[u8], w: usize, h: usize) -> Result<Scene, String> {
            let mut m = self.cpu.lock().unwrap_or_else(PoisonError::into_inner);
            if m.is_none() {
                let s = SceneModel::load(&self.dir)
                    .or_else(|e| {
                        log::warn!("scene model on the GPU: {e}; using the CPU");
                        SceneModel::load_cpu(&self.dir)
                    })
                    .map_err(|e| e.to_string());
                *self.refused.lock().unwrap_or_else(PoisonError::into_inner) = s.as_ref().err().cloned();
                *m = Some(s?);
            }
            m.as_ref().ok_or("no model")?.segment(rgb, w, h).map_err(|e| e.to_string())
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The scene model on each graphics card gives the CPU's raw outputs (the full EoMT-S layout, random weights).
        #[test]
        fn the_scene_model_on_a_graphics_card_matches_the_cpu() {
            let dir = std::env::temp_dir().join(format!("lcc-scene-gpu-{}", std::process::id()));
            cpu::write_random_checkpoint(&dir).unwrap();
            let (w, h) = (120, 90);
            let rgb: Vec<u8> = (0..w * h * 3).map(|i| ((i * 37 + (i / (w * 3)) * 11) % 251) as u8).collect();
            let reference = SceneModel::load_cpu(&dir).unwrap();
            let (want_masks, want_classes) = reference.raw_values(&rgb, w, h).unwrap();
            let ck = Ck(lcc_segment::birefnet::Checkpoint::open(&dir.join(lcc_segment::WEIGHTS_FILE)).unwrap());
            let (planar, _, _) = SceneModel::preprocess(&rgb, w, h).unwrap();
            let rel = |a: &[f32], b: &[f32]| {
                let scale = b.iter().fold(0f32, |m, v| m.max(v.abs())).max(1e-6);
                a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max) / scale
            };
            let mut ran = 0;
            for card in gpu::CARDS {
                let m = match gpu::load_scene(card, &ck) {
                    Ok(m) => m,
                    Err(e) => {
                        eprintln!("{}: {e}", card.id());
                        continue;
                    }
                };
                for big in [false, true] {
                    gpu::big_tiles_always(big);
                    let raw = m.run(&planar);
                    gpu::big_tiles_always(false);
                    let raw = raw.unwrap();
                    assert_eq!((raw.mask_logits.len(), raw.class_logits.len()), (want_masks.len(), want_classes.len()));
                    let (em, ec) = (rel(&raw.mask_logits, &want_masks), rel(&raw.class_logits, &want_classes));
                    assert!(em < 2e-3 && ec < 2e-3, "{} (large tiles {big}): masks differ by {em}, classes by {ec} (relative)", m.device());
                }
                ran += 1;
            }
            let _ = std::fs::remove_dir_all(&dir);
            if ran == 0 {
                lcc_testkit::skip!(Gpu, "no graphics card for the scene model");
            }
        }
    }
}

#[cfg(not(feature = "sam"))]
fn install(_: &Path, _: Activity, _: crate::notice::Refusal) {}

#[cfg(all(test, feature = "sam"))]
mod tests {
    use super::*;
    use lcc_segment::scene::{CLASSES, Scene, class_ids};

    #[test]
    fn the_selections_sum_their_classes() {
        let (w, h) = (2usize, 1usize);
        let n = w * h;
        let mut probs = vec![0f32; CLASSES * n];
        let id = |name: &str| class_ids(|l| l == name)[0];
        probs[id("sky-other-merged") * n] = 0.9;
        probs[id("sea") * n + 1] = 0.5;
        probs[id("river") * n + 1] = 0.3;
        probs[id("tree-merged") * n + 1] = 0.4;
        probs[id("person") * n + 1] = 0.8;
        let sel = selection(&Scene { width: w, height: h, probs, instances: Vec::new() });
        assert_eq!((sel.sky.width, sel.sky.height), (w, h));
        assert!(sel.sky.data[0] > 0.89 && sel.sky.data[1] < 0.01);
        assert!((sel.water.data[1] - 0.8).abs() < 1e-6);
        assert!(sel.vegetation.data[1] > 0.39 && sel.vegetation.data[0] < 0.01);
        assert!(sel.person.data[1] > 0.79);
        // the rest of Landscape is there, as empty planes where the photo has none
        assert_eq!(sel.terrain.iter().map(|(k, _)| *k).collect::<Vec<_>>(), lcc_pipeline::auto_mask::LANDSCAPE_TERRAIN);
    }

    #[test]
    fn a_damaged_model_leaves_the_photo_analysis() {
        let dir = std::env::temp_dir().join(format!("lcc-scene-engine-damaged-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("config.json"), br#"{"model_type": "eomt"}"#).unwrap();
        std::fs::write(dir.join("model.safetensors"), b"not weights").unwrap();
        let activity = Activity::default();
        let mut s = SceneMasks::default();
        s.sync(Some(dir.clone()), &activity);
        assert!(s.active());
        let src = lcc_raster::Rgb32f::new(64, 48);
        let info = lcc_pipeline::SourceInfo::default();
        let set = lcc_develop::DevelopSettings::default();
        // the model fails to load: no panic, and the analysis gives People no person grid
        let a = lcc_pipeline::auto_mask::for_source(&src, &info, &set);
        assert!(a.person.is_none());
        s.sync(None, &activity);
        assert!(!s.active());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
