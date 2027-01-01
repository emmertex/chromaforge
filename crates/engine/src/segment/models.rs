//! Every AI mask model as the session sees it (`ai.models.*`): SAM 3 and the Subject model keep
//! their own folders and downloads; the openly licensed models of [`lcc_segment::models`]
//! (SAM 2.1, EoMT, Depth Anything V2 Small) live in `<models folder>/<dir_name>/`.
//!
//! Which model computes Object clicks is the user's choice ([`ObjectModel`]): `auto` keeps
//! SAM 3 when it is installed (as before) and otherwise uses SAM 2.1 when that is installed.
//! Describe (text) uses SAM 3 when it is installed, else the OWLv2 object finder with SAM 2.1
//! ([`Segmenter::describe_model`]). Sky, Landscape and People masks keep the photo
//! analysis unless the user chose the EoMT scene model ([`SceneModel`]) and it is installed.
//!
//! Nothing is downloaded unless asked for (`ai.models.download {"id", "acknowledged": true}`);
//! each download is a row in the activity stack, can be cancelled, resumes, and every file is
//! checked against its pinned size and SHA-256.

use std::path::PathBuf;

use super::{DownloadStatus, Segmenter};

#[cfg(feature = "sam")]
use lcc_segment::models as reg;

/// Builds without AI masks know no openly licensed models.
#[cfg(not(feature = "sam"))]
mod reg {
    use std::path::Path;

    pub struct File {
        pub name: &'static str,
    }

    pub struct ModelInfo {
        pub key: &'static str,
        pub dir_name: &'static str,
        pub title: &'static str,
        pub purpose: &'static str,
        pub files: &'static [File],
        pub license_name: &'static str,
        pub license_url: &'static str,
        pub credit: &'static str,
        pub mirrors_env: &'static str,
        pub offered: bool,
    }

    impl ModelInfo {
        pub fn size(&self) -> u64 {
            0
        }
        pub fn installed_in(&self, _: &Path) -> bool {
            false
        }
        pub fn mirrors(&self, _: Option<&str>, _: Option<&Path>) -> Vec<String> {
            Vec::new()
        }
        pub fn mirrors_file_name(&self) -> String {
            String::new()
        }
    }

    pub const MODELS: &[&ModelInfo] = &[];

    /// (no files: the Content-Aware networks are not offered without AI masks)
    #[cfg(not(target_arch = "wasm32"))]
    pub const MIGAN_FILES: &[lcc_fetch::FileSpec<'static>] = &[];
    #[cfg(not(target_arch = "wasm32"))]
    pub const LAMA_FILES: &[lcc_fetch::FileSpec<'static>] = &[];

    pub fn by_key(_: &str) -> Option<&'static ModelInfo> {
        None
    }
}

/// Which model computes Object (click) selections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ObjectModel {
    /// The open SAM 2.1; SAM 3 only when it is installed (or a remote worker serves it).
    #[default]
    Auto,
    Sam3,
    Sam2,
}

impl ObjectModel {
    pub fn key(self) -> &'static str {
        match self {
            ObjectModel::Auto => "auto",
            ObjectModel::Sam3 => "sam3",
            ObjectModel::Sam2 => "sam2",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(ObjectModel::Auto),
            "sam3" => Some(ObjectModel::Sam3),
            "sam2" => Some(ObjectModel::Sam2),
            _ => None,
        }
    }
}

/// Which model computes the Sky, Landscape and People selections.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SceneModel {
    /// The photo analysis (no model), as before.
    #[default]
    Analysis,
    /// EoMT-S COCO panoptic, when installed (the photo analysis otherwise).
    Eomt,
}

impl SceneModel {
    pub fn key(self) -> &'static str {
        match self {
            SceneModel::Analysis => "analysis",
            SceneModel::Eomt => "eomt",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "analysis" => Some(SceneModel::Analysis),
            "eomt" => Some(SceneModel::Eomt),
            _ => None,
        }
    }
}

/// Which network fills Content-Aware spots in Remove.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FillModel {
    /// MI-GAN: small and fast; it comes with the app (fetched on first use).
    #[default]
    Migan,
    /// LaMa, when it is installed (a download in Settings); MI-GAN otherwise.
    Lama,
}

impl FillModel {
    pub fn key(self) -> &'static str {
        match self {
            FillModel::Migan => "migan",
            FillModel::Lama => "lama",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "migan" => Some(FillModel::Migan),
            "lama" => Some(FillModel::Lama),
            _ => None,
        }
    }
}

/// The persisted choices (`<models folder>/ai-models.json`).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Prefs {
    object_model: ObjectModel,
    scene_model: SceneModel,
    fill_model: FillModel,
}

/// One model, for `ai.models.status` and the model dialog.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelStatus {
    /// The command key (`"sam3"`, `"subject"`, `"sam2"`, `"depth"`).
    pub id: String,
    pub title: String,
    /// What it is for.
    pub purpose: String,
    pub installed: bool,
    pub dir: Option<String>,
    pub size_bytes: u64,
    pub license: String,
    pub license_url: String,
    /// Credit for its training data, shown with the licence (`None`: none needed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit: Option<String>,
    /// Shown in the model dialog (others are downloadable by command only).
    pub offered: bool,
    pub download: DownloadStatus,
    /// Why the installed files didn't load at the last try.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[cfg(feature = "sam")]
fn status_of(s: super::download::Status) -> DownloadStatus {
    DownloadStatus { running: s.running, done: s.done, total: s.total, file: s.file, error: s.error, cancelled: s.cancelled, finished: s.finished }
}

impl Segmenter {
    /// Where the openly licensed models live: next to SAM 3's folder unless set.
    fn open_root(&self) -> Option<PathBuf> {
        self.models_root.clone().or_else(|| self.dir.as_ref().and_then(|d| d.parent().map(PathBuf::from)))
    }

    /// The folder of openly licensed model `key` (`None`: unknown, or no models folder).
    pub fn open_model_dir(&self, key: &str) -> Option<PathBuf> {
        let m = reg::by_key(key)?;
        self.open_root().map(|r| r.join(m.dir_name))
    }

    /// The faces model's folder when MediaPipe's people and faces models are both installed
    /// (People masks run on them; otherwise on the pipeline's heuristic).
    pub fn people_models(&self) -> Option<PathBuf> {
        (self.open_model_installed("people") && self.open_model_installed("face")).then(|| self.open_model_dir("face")).flatten()
    }

    /// Whether openly licensed model `key` is installed.
    pub fn open_model_installed(&self, key: &str) -> bool {
        match (reg::by_key(key), self.open_model_dir(key)) {
            // The FLUX tokenizer comes from a different folder. A failed last file must leave Download available.
            #[cfg(feature = "sam")]
            (Some(m), Some(dir)) if key == "flux2-klein" => m.installed_in(&dir) && m.missing_companions(&dir).is_empty(),
            (Some(m), Some(dir)) => m.installed_in(&dir),
            _ => false,
        }
    }

    fn open_mirrors(&self, m: &reg::ModelInfo) -> Vec<String> {
        let env = lcc_brand::env(m.mirrors_env);
        let file = self.open_root().map(|r| r.join(m.mirrors_file_name()));
        m.mirrors(env.as_deref(), file.as_deref())
    }

    /// The user's choice of Object model.
    pub fn object_model(&self) -> ObjectModel {
        self.object_model
    }

    /// Set (and, when the session has a models folder, save) the Object model.
    pub fn set_object_model(&mut self, m: ObjectModel) -> Result<(), String> {
        self.object_model = m;
        self.save_prefs()
    }

    /// The user's choice of scene model (Sky, Landscape, People).
    pub fn scene_model(&self) -> SceneModel {
        self.scene_model
    }

    /// Set (and save) the scene model; [`Segmenter::scene_sync`] puts it to use.
    pub fn set_scene_model(&mut self, m: SceneModel) -> Result<(), String> {
        self.scene_model = m;
        self.save_prefs()
    }

    /// The scene model Sky, Landscape and People masks use now: `"eomt"` when chosen and
    /// installed, else `"analysis"`.
    pub fn scene_model_in_use(&self) -> &'static str {
        if self.scene_model == SceneModel::Eomt && self.open_model_installed("scene") { "eomt" } else { "analysis" }
    }

    /// The scene model's folder when it is chosen and installed (Retouch's Clothes uses it too).
    pub fn scene_dir_in_use(&self) -> Option<PathBuf> {
        (self.scene_model_in_use() == "eomt").then(|| self.open_model_dir("scene")).flatten()
    }

    /// Install the chosen scene model for the pipeline when its files are in place, or go back
    /// to the photo analysis (idempotent); the depth model too, when installed.
    pub fn scene_sync(&mut self, activity: &crate::activity::Activity) {
        let want = self.scene_dir_in_use();
        self.scene.sync(want, activity);
        // (the depth model, behind Depth Range masks, is used whenever it is installed)
        let depth = self.open_model_installed("depth").then(|| self.open_model_dir("depth")).flatten();
        self.depth.sync(depth, activity);
    }

    /// Depth Range masks need the Depth Anything model installed; otherwise
    /// [`crate::EngineError::ModelMissing`] ([`crate::AiModel::Depth`]) says how to get it.
    pub fn require_depth_model(&self) -> crate::Result<PathBuf> {
        self.require_open_model("depth", crate::AiModel::Depth)
    }

    /// The user's choice of Content-Aware network.
    pub fn fill_model(&self) -> FillModel {
        self.fill_model
    }

    /// Set (and save) the Content-Aware network, and put it to use.
    pub fn set_fill_model(&mut self, m: FillModel) -> Result<(), String> {
        self.fill_model = m;
        self.fill_sync();
        self.save_prefs()
    }

    /// The network Content-Aware uses now: `"lama"` when chosen and installed, `"migan"` when it is installed, else
    /// `"smooth"` (neither is there yet: spots are filled smoothly until MI-GAN is fetched).
    pub fn fill_model_in_use(&self) -> &'static str {
        let lama = self.fill_model == FillModel::Lama && self.open_model_installed("lama");
        match (lama, self.open_model_installed("migan"), self.open_model_installed("lama")) {
            (true, ..) => "lama",
            (false, true, _) => "migan",
            (false, false, true) => "lama",
            _ => "smooth",
        }
    }

    /// Tell the pipeline where the Content-Aware networks are and which one is chosen (idempotent, cheap; the files
    /// are looked for when a fill runs, so a download that finishes later needs no call).
    pub fn fill_sync(&self) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            use lcc_inpaint::ai;
            let file = |key: &str, name: &str, size: u64| self.open_model_dir(key).map(|d| (d.join(name), size));
            ai::set_model_file(ai::Kind::MiGan, file("migan", "migan.onnx", pinned_size(reg::MIGAN_FILES)));
            ai::set_model_file(ai::Kind::Lama, file("lama", "lama_fp32.onnx", pinned_size(reg::LAMA_FILES)));
            ai::set_choice(if self.fill_model == FillModel::Lama { ai::Choice::Lama } else { ai::Choice::MiGan });
            // Generative Fill on this computer (FLUX.2 klein) reads its folder when a fill runs
            lcc_genfill::local::set_model_dir(self.open_model_dir("flux2-klein"));
        }
    }

    /// A Content-Aware fill asked for a network while none was installed ([`lcc_inpaint::ai::take_wanted`]): fetch
    /// MI-GAN, once per run, as an activity row. `Ok(false)` when nothing was started.
    pub fn fetch_fill_model_if_wanted(&mut self, activity: &crate::activity::Activity) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if !lcc_inpaint::ai::take_wanted() || self.fill_fetch_tried || self.open_model_installed("migan") || self.open_model_installed("lama") {
                return false;
            }
            self.fill_fetch_tried = true;
            self.start_model_download("migan", activity).unwrap_or_else(|e| {
                log::warn!("MI-GAN could not be fetched: {e}");
                false
            })
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = activity;
            false
        }
    }

    fn save_prefs(&self) -> Result<(), String> {
        let Some(root) = self.open_root() else { return Ok(()) };
        let text =
            serde_json::to_string_pretty(&Prefs { object_model: self.object_model, scene_model: self.scene_model, fill_model: self.fill_model })
                .map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&root).map_err(|e| format!("couldn't save the AI model choice: {e}"))?;
        std::fs::write(root.join(PREFS_FILE), text).map_err(|e| format!("couldn't save the AI model choice: {e}"))
    }

    /// Read the saved Object model choice (a missing or damaged file keeps the default).
    pub fn load_prefs(&mut self) {
        let Some(path) = self.open_root().map(|r| r.join(PREFS_FILE)) else { return };
        let Ok(meta) = std::fs::metadata(&path) else { return };
        if meta.len() > 64 * 1024 {
            return;
        }
        if let Some(p) = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Prefs>(&t).ok()) {
            self.object_model = p.object_model;
            self.scene_model = p.scene_model;
            self.fill_model = p.fill_model;
        }
        self.fill_sync();
    }

    /// The model Object clicks use now: `"sam3"` or `"sam2"`. Automatic is the open SAM 2.1, whose download is the one
    /// offered; it takes SAM 3 only when the user has put that in place (installed here, or served by a remote worker).
    /// Without a folder for the open models only SAM 3 can be offered, as for Describe.
    pub fn object_model_in_use(&self) -> &'static str {
        match self.object_model {
            ObjectModel::Sam3 => "sam3",
            ObjectModel::Sam2 => "sam2",
            ObjectModel::Auto if self.installed() || self.remote_endpoint().is_some() || self.open_root().is_none() => "sam3",
            ObjectModel::Auto => "sam2",
        }
    }

    /// The folder of the model Object clicks use, when it is installed; otherwise
    /// [`crate::EngineError::ModelMissing`] saying how to get it.
    pub fn require_object_model(&self) -> crate::Result<PathBuf> {
        if self.object_model_in_use() != "sam2" {
            return self.require_model();
        }
        self.require_sam2()
    }

    /// Landscape classes beyond sky, water and vegetation need the EoMT scene model chosen
    /// (`ai.models.setSceneModel`) and installed; otherwise [`crate::EngineError::ModelMissing`]
    /// ([`crate::AiModel::Scene`]) says how to get it.
    pub fn require_scene_model(&self) -> crate::Result<()> {
        self.require_open_model("scene", crate::AiModel::Scene)?;
        if self.scene_model != SceneModel::Eomt {
            return Err(crate::EngineError::ModelMissing {
                model: crate::AiModel::Scene,
                msg: "Mountains, architecture and ground need the EoMT scene model: choose it with `ai.models.setSceneModel {\"model\": \"eomt\"}` (Settings > AI Models).".into(),
            });
        }
        Ok(())
    }

    /// SAM 2.1's folder, when it is installed (remembered objects always run on it); otherwise
    /// [`crate::EngineError::ModelMissing`] saying how to get it.
    pub fn require_sam2(&self) -> crate::Result<PathBuf> {
        self.require_open_model("sam2", crate::AiModel::Sam2)
    }

    /// The folder of openly licensed model `key` when it is installed; otherwise
    /// [`crate::EngineError::ModelMissing`] (`model`) saying how to get it.
    pub fn require_open_model(&self, key: &str, model: crate::AiModel) -> crate::Result<PathBuf> {
        if !Self::AVAILABLE {
            return Err(crate::EngineError::Other("AI masks are not available in this build".into()));
        }
        let m = reg::by_key(key).ok_or_else(|| crate::EngineError::Other("AI masks are not available in this build".into()))?;
        let dir = self.open_model_dir(m.key).ok_or_else(|| crate::EngineError::Other("no folder is set for AI models".into()))?;
        if m.installed_in(&dir) {
            return Ok(dir);
        }
        let d = self.open_download_status(m.key);
        let msg = if d.running {
            let pct = d.done.saturating_mul(100).checked_div(d.total).unwrap_or(0);
            format!("The {} model is not installed yet: it is downloading ({pct} %).", m.title)
        } else {
            format!(
                "The {} model is not installed. Download it (about {:.0} MB, {}) with `ai.models.download {{\"id\": \"{}\", \"acknowledged\": true}}`, or put {} in {}.",
                m.title,
                m.size() as f64 / 1e6,
                m.license_name,
                m.key,
                m.files.iter().map(|f| f.name).collect::<Vec<_>>().join(", "),
                dir.display()
            )
        };
        Err(crate::EngineError::ModelMissing { model, msg })
    }

    /// The models Describe (text) masks run on: SAM 3 when it is installed (or a remote worker
    /// serves it), else the open pair, the OWLv2 object finder (`describe`) and SAM 2.1 (`sam2`)
    /// segmenting its boxes. Without a folder for the open models only SAM 3 can be offered (its
    /// [`crate::EngineError::ModelMissing`]); otherwise the error names the first open model
    /// missing ([`crate::AiModel::Describe`]: its download is offered).
    pub fn describe_model(&self) -> crate::Result<DescribeModel> {
        if !Self::AVAILABLE {
            return Err(crate::EngineError::Other("AI masks are not available in this build".into()));
        }
        if self.installed() || self.remote_endpoint().is_some() || self.models_root.is_none() {
            return self.require_model().map(DescribeModel::Sam3);
        }
        let detector = self.require_open_model("describe", crate::AiModel::Describe)?;
        let sam2 = self.require_open_model("sam2", crate::AiModel::Describe)?;
        Ok(DescribeModel::Open { detector, sam2 })
    }

    /// The open models Describe still needs (keys for `ai.models.download`, in the order to get
    /// them); empty when it is ready, or SAM 3 serves it.
    pub fn describe_needs(&self) -> Vec<&'static str> {
        if !Self::AVAILABLE || self.installed() || self.remote_endpoint().is_some() || self.models_root.is_none() {
            return Vec::new();
        }
        ["describe", "sam2"].into_iter().filter(|k| !self.open_model_installed(k)).collect()
    }

    /// [`Segmenter::describe_model`] as text.
    pub fn describe_dir(&self) -> Result<DescribeModel, String> {
        self.describe_model().map_err(|e| e.to_string())
    }

    /// [`Segmenter::require_object_model`] as text.
    pub fn object_dir(&self) -> Result<PathBuf, String> {
        self.require_object_model().map_err(|e| e.to_string())
    }

    fn open_download_status(&self, key: &str) -> DownloadStatus {
        #[cfg(feature = "sam")]
        if let Some(d) = self.model_downloads.get(key) {
            return status_of(d.status());
        }
        let _ = key;
        DownloadStatus::default()
    }

    /// Every model, with its state.
    pub fn model_status(&self) -> Vec<ModelStatus> {
        let mut out = vec![
            ModelStatus {
                id: "sam3".into(),
                title: "SAM 3".into(),
                purpose: lcc_brand::msgid("Object and Describe masks (Meta's gated model)").into(),
                installed: self.installed(),
                dir: self.dir.as_ref().map(|d| d.display().to_string()),
                size_bytes: super::MODEL_BYTES,
                license: super::LICENSE_NAME.into(),
                license_url: super::LICENSE_URL.into(),
                credit: None,
                offered: true,
                download: self.download_status(),
                // (SAM 3's click and Describe masks say why themselves, when used)
                problem: None,
            },
            ModelStatus {
                id: "subject".into(),
                title: "BiRefNet_lite".into(),
                purpose: lcc_brand::msgid("Subject and Background masks").into(),
                installed: self.subject.installed(),
                dir: self.subject.dir.as_ref().map(|d| d.display().to_string()),
                size_bytes: super::subject::MODEL_BYTES,
                license: super::subject::LICENSE_NAME.into(),
                license_url: super::subject::LICENSE_URL.into(),
                credit: None,
                offered: true,
                download: self.subject.download_status(),
                problem: self.subject.refusal.why(),
            },
        ];
        out.extend(reg::MODELS.iter().map(|m| ModelStatus {
            id: m.key.into(),
            title: m.title.into(),
            purpose: m.purpose.into(),
            installed: self.open_model_installed(m.key),
            dir: self.open_model_dir(m.key).map(|d| d.display().to_string()),
            size_bytes: m.size(),
            license: m.license_name.into(),
            license_url: m.license_url.into(),
            credit: (!m.credit.is_empty()).then(|| m.credit.to_string()),
            offered: m.offered,
            download: self.open_download_status(m.key),
            problem: match m.key {
                "depth" => self.depth.refusal.why(),
                "scene" => self.scene.refusal.why(),
                _ => None,
            },
        }));
        out
    }

    /// Start downloading model `key` in the background. `Ok(false)` when it is installed or
    /// downloading already.
    pub fn start_model_download(&mut self, key: &str, activity: &crate::activity::Activity) -> Result<bool, String> {
        match key {
            "sam3" => return self.start_download(activity),
            "subject" => return self.subject.start_download(activity),
            _ => {}
        }
        if !Self::AVAILABLE {
            return Err("AI masks are not available in this build".into());
        }
        let m = reg::by_key(key).ok_or_else(|| format!("unknown AI model `{key}`"))?;
        let dir = self.open_model_dir(key).ok_or("no folder is set for AI models")?;
        #[cfg(feature = "sam")]
        let companions: Vec<_> = m.missing_companions(&dir).into_iter().map(|c| (&c.file, c.base)).collect();
        #[cfg(not(feature = "sam"))]
        let companions: Vec<()> = Vec::new();
        if m.installed_in(&dir) && companions.is_empty() {
            return Ok(false);
        }
        let mirrors = self.open_mirrors(m);
        if mirrors.is_empty() {
            return Err(format!("no download location is configured for {}", m.title));
        }
        #[cfg(feature = "sam")]
        {
            self.model_downloads.entry(m.key).or_default().start(
                m.files,
                companions,
                mirrors,
                dir,
                lcc_segment::fetch::Options::default(),
                activity,
                m.title,
            )
        }
        #[cfg(not(feature = "sam"))]
        {
            let _ = (dir, activity, companions);
            Ok(false)
        }
    }

    /// Stop model `key`'s download (it resumes next time). False when none runs.
    pub fn cancel_model_download(&self, key: &str) -> bool {
        match key {
            "sam3" => self.cancel_download(),
            "subject" => self.subject.cancel_download(),
            #[cfg(feature = "sam")]
            _ => self.model_downloads.get(key).is_some_and(|d| d.cancel()),
            #[cfg(not(feature = "sam"))]
            _ => false,
        }
    }
}

/// The models a Describe selection runs on ([`Segmenter::describe_model`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DescribeModel {
    /// SAM 3's text prompt (its folder; empty with a remote worker).
    Sam3(PathBuf),
    /// OWLv2's boxes segmented by SAM 2.1 (their folders).
    Open { detector: PathBuf, sam2: PathBuf },
}

/// The pinned size of a registry model's file (the pipeline reads a Content-Aware file only when it has exactly this
/// size, so a half-finished download is never loaded).
#[cfg(not(target_arch = "wasm32"))]
fn pinned_size(files: &[lcc_fetch::FileSpec<'_>]) -> u64 {
    files.first().and_then(|f| f.size).unwrap_or(u64::MAX)
}

/// The choices file in the models folder.
const PREFS_FILE: &str = "ai-models.json";

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-ai-models-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    #[cfg(feature = "sam")] // needs a build with AI masks
    fn auto_is_the_open_sam2_and_takes_sam3_only_when_it_is_installed() {
        let root = tmp("auto");
        let mut g = Segmenter { models_root: Some(root.clone()), dir: Some(root.join("sam3")), ..Segmenter::default() };
        // nothing installed: Automatic is the open model, and the error that follows names it (its download is the one offered)
        assert_eq!(g.object_model_in_use(), "sam2");
        let e = g.require_object_model().unwrap_err();
        assert!(matches!(e, crate::EngineError::ModelMissing { model: crate::AiModel::Sam2, .. }), "{e}");
        // SAM 3 in place (the user's own choice of file): Automatic uses it
        std::fs::create_dir_all(root.join("sam3")).unwrap();
        for f in ["model.safetensors", "vocab.json", "merges.txt"] {
            std::fs::write(root.join("sam3").join(f), b"x").unwrap();
        }
        assert!(g.installed(), "the three SAM 3 files are what installed means");
        assert_eq!(g.object_model_in_use(), "sam3");
        g.object_model = ObjectModel::Sam2;
        assert_eq!(g.object_model_in_use(), "sam2");
        // SAM 2.1 chosen but not installed: a model-missing error that names it
        let e = g.require_object_model().unwrap_err();
        assert!(matches!(e, crate::EngineError::ModelMissing { model: crate::AiModel::Sam2, .. }), "{e}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_choice_is_saved_and_a_damaged_file_keeps_the_default() {
        let root = tmp("prefs");
        let mut g = Segmenter { models_root: Some(root.clone()), ..Segmenter::default() };
        g.set_object_model(ObjectModel::Sam2).unwrap();
        let mut h = Segmenter { models_root: Some(root.clone()), ..Segmenter::default() };
        h.load_prefs();
        assert_eq!(h.object_model(), ObjectModel::Sam2);
        std::fs::write(root.join(PREFS_FILE), b"{not json").unwrap();
        let mut k = Segmenter { models_root: Some(root.clone()), ..Segmenter::default() };
        k.load_prefs();
        assert_eq!(k.object_model(), ObjectModel::Auto);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_scene_model_is_the_analysis_unless_eomt_is_chosen_and_installed() {
        let root = tmp("scene");
        let mut g = Segmenter { models_root: Some(root.clone()), ..Segmenter::default() };
        assert_eq!((g.scene_model(), g.scene_model_in_use()), (SceneModel::Analysis, "analysis"));
        g.set_scene_model(SceneModel::Eomt).unwrap();
        assert_eq!(g.scene_model_in_use(), "analysis", "chosen but not installed");
        // both choices are saved side by side
        g.set_object_model(ObjectModel::Sam2).unwrap();
        let mut h = Segmenter { models_root: Some(root.clone()), ..Segmenter::default() };
        h.load_prefs();
        assert_eq!((h.object_model(), h.scene_model()), (ObjectModel::Sam2, SceneModel::Eomt));
        // a choices file from before the scene model keeps the analysis
        std::fs::write(root.join(PREFS_FILE), br#"{"object_model": "sam3"}"#).unwrap();
        let mut k = Segmenter { models_root: Some(root.clone()), ..Segmenter::default() };
        k.load_prefs();
        assert_eq!((k.object_model(), k.scene_model()), (ObjectModel::Sam3, SceneModel::Analysis));
        assert_eq!(SceneModel::parse("nope"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_content_aware_choice_is_saved_and_defaults_to_mi_gan() {
        let root = tmp("fill");
        let mut g = Segmenter { models_root: Some(root.clone()), ..Segmenter::default() };
        assert_eq!(g.fill_model(), FillModel::Migan);
        assert_eq!(g.fill_model_in_use(), "smooth", "nothing is installed yet");
        g.set_fill_model(FillModel::Lama).unwrap();
        let mut h = Segmenter { models_root: Some(root.clone()), ..Segmenter::default() };
        h.load_prefs();
        assert_eq!(h.fill_model(), FillModel::Lama);
        assert_eq!(h.fill_model_in_use(), "smooth", "LaMa is chosen but is not downloaded");
        // a choices file from before this setting keeps MI-GAN
        std::fs::write(root.join(PREFS_FILE), br#"{"object_model": "sam3"}"#).unwrap();
        let mut k = Segmenter { models_root: Some(root.clone()), ..Segmenter::default() };
        k.load_prefs();
        assert_eq!(k.fill_model(), FillModel::Migan);
        assert_eq!(FillModel::parse("nope"), None);
        assert_eq!(FillModel::parse(FillModel::Lama.key()), Some(FillModel::Lama));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The two networks are pinned downloads: a size and a checksum each, so a damaged file is never run.
    #[test]
    #[cfg(feature = "sam")] // the registry exists only in a build with AI masks
    fn both_content_aware_networks_are_pinned_downloads() {
        for (key, files) in [("migan", reg::MIGAN_FILES), ("lama", reg::LAMA_FILES)] {
            let m = reg::by_key(key).expect("registered");
            assert!(m.offered, "{key} is offered in Settings");
            assert!(pinned_size(files) < u64::MAX && pinned_size(files) > 1_000_000, "{key}");
            assert!(files.iter().all(|f| f.sha256.is_some_and(|h| h.len() == 64)), "{key}");
        }
    }

    #[test]
    #[cfg(feature = "sam")] // needs a build with AI masks
    fn status_lists_every_model_and_unknown_ids_are_errors() {
        let mut g = Segmenter::default();
        let ids: Vec<String> = g.model_status().into_iter().map(|m| m.id).collect();
        assert!(["sam3", "subject", "sam2", "scene", "depth"].iter().all(|k| ids.iter().any(|i| i == k)), "{ids:?}");
        let a = crate::activity::Activity::default();
        assert!(g.start_model_download("nope", &a).is_err());
        assert!(!g.cancel_model_download("nope"));
    }
}
