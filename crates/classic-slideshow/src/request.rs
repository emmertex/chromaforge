//! `slideshow.export` and `slideshow.renderSlide` as requests (#2065): the parameters an agent, the
//! command line or a script sends, checked into an [`ExportRequest`] / [`SlideRequest`], and the
//! shared state of a running export ([`ExportRun`], read by `slideshow.exportStatus`). The app and
//! the headless MCP server both start exports through here, so they read the same parameters.
//!
//! Sources: own design.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lcc_catalog::PhotoId;
use lcc_engine::Session;
use lcc_raster::Rgba8;
use serde_json::{Value, json};

use crate::compose::{MAX_EDGE, compose_slide, compose_title};
use crate::export::{Prepared, VideoFormat, load_background, render_box};
use crate::settings::Settings;
use crate::tokens::SlideInfo;

/// Long side of a slide when the request names no size.
pub const DEFAULT_SIDE: usize = 1920;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Jpeg,
    Pdf,
    Video(VideoFormat),
}

impl Kind {
    pub fn id(self) -> &'static str {
        match self {
            Kind::Jpeg => "jpeg",
            Kind::Pdf => "pdf",
            Kind::Video(_) => "video",
        }
    }
}

/// Slide size: both sides, or the long side (the other from the slide's aspect).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Exact(usize, usize),
    Long(usize),
}

impl Size {
    /// Pixels for `settings` (Screen aspect: 16:9).
    pub fn pixels(self, settings: &Settings) -> (usize, usize) {
        match self {
            Size::Exact(w, h) => (w, h),
            Size::Long(side) => {
                let r = settings.layout.aspect.ratio().unwrap_or(16.0 / 9.0).max(1e-3);
                let short = ((side as f32 / r.max(1.0 / r)).round() as usize).clamp(16, MAX_EDGE);
                if r >= 1.0 { (side, short) } else { (short, side) }
            }
        }
    }
}

/// A checked `slideshow.export` request.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportRequest {
    pub kind: Kind,
    /// The folder the files go into.
    pub dir: PathBuf,
    /// File name (PDF / movie) or prefix (`<name>-001.jpg`); `None`: the caller's default.
    pub name: Option<String>,
    pub size: Size,
    pub quality: u8,
    pub fps: u32,
    pub ids: Option<Vec<PhotoId>>,
    pub wait: bool,
    /// A template name to export with instead of the current settings.
    pub template: Option<String>,
    /// Settings changes on top (`slideshow.set`'s form).
    pub settings: Option<Value>,
}

fn whole(p: &Value, k: &str, lo: u64, hi: u64) -> Result<Option<u64>, String> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if (lo..=hi).contains(&n) => Ok(Some(n)),
            _ => Err(format!("`{k}` must be a whole number from {lo} to {hi}, not {v}")),
        },
    }
}

fn string<'a>(p: &'a Value, k: &str) -> Result<Option<&'a str>, String> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim()).filter(|s| !s.is_empty())),
        Some(v) => Err(format!("`{k}` must be text, not {v}")),
    }
}

/// The photo ids a request names (`None`: the caller's photos).
pub fn ids_param(p: &Value) -> Result<Option<Vec<PhotoId>>, String> {
    match p.get("ids") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => {
            if a.len() > crate::export::MAX_PHOTOS {
                return Err(format!("`ids`: at most {} photos", crate::export::MAX_PHOTOS));
            }
            a.iter()
                .map(|v| v.as_u64().map(PhotoId).ok_or_else(|| format!("`ids` must hold photo ids, not {v}")))
                .collect::<Result<Vec<_>, _>>()
                .map(Some)
        }
        Some(v) => Err(format!("`ids` must be a list of photo ids, not {v}")),
    }
}

/// The size keys: `width` + `height`, or `size` (the long side).
fn size_param(p: &Value) -> Result<Size, String> {
    let max = MAX_EDGE as u64;
    let (w, h, side) = (whole(p, "width", 16, max)?, whole(p, "height", 16, max)?, whole(p, "size", 16, max)?);
    Ok(match (w, h, side) {
        (Some(w), Some(h), _) => Size::Exact(w as usize, h as usize),
        (Some(_), None, _) | (None, Some(_), _) => return Err("give both `width` and `height`, or `size` (the long side)".into()),
        (None, None, Some(s)) => Size::Long(s as usize),
        (None, None, None) => Size::Long(DEFAULT_SIDE),
    })
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Check a `slideshow.export` request: `{format: "pdf"|"jpeg"|"video", path | dir (+ name), size?
/// | width? + height?, quality?, fps?, codec?: "h264"|"prores", ids?, wait?, template?, settings?}`.
pub fn parse_export(p: &Value) -> Result<ExportRequest, String> {
    if !p.is_object() {
        return Err("parameters must be an object".into());
    }
    let format = string(p, "format")?.ok_or("missing `format` (\"pdf\", \"jpeg\" or \"video\")")?;
    let codec = match (string(p, "codec")?, string(p, "container")?) {
        (Some(c), _) => Some(VideoFormat::parse(c)?),
        (None, Some(c)) if c.eq_ignore_ascii_case("webm") => {
            return Err("WebM (AV1) slideshow movies are no longer made: use \"mp4\" (H.264 with sound) or \"mov\" (ProRes)".into());
        }
        (None, Some(c)) => Some(VideoFormat::parse(c)?),
        (None, None) => None,
    };
    let path = string(p, "path")?.map(PathBuf::from);
    let dir = string(p, "dir")?.map(PathBuf::from);
    let mut name = string(p, "name")?.map(str::to_string);
    let kind = match format.to_ascii_lowercase().as_str() {
        "jpeg" | "jpg" => Kind::Jpeg,
        "pdf" => Kind::Pdf,
        "video" | "movie" => {
            let from_path = path.as_deref().map(extension).filter(|e| !e.is_empty());
            let f = match (codec, from_path.as_deref()) {
                (Some(c), _) => c,
                (None, Some("webm")) => {
                    return Err("WebM (AV1) slideshow movies are no longer made: use a .mp4 (H.264 with sound) or .mov (ProRes) file".into());
                }
                (None, Some(e)) => VideoFormat::parse(e)?,
                (None, None) => VideoFormat::H264,
            };
            Kind::Video(f)
        }
        other => return Err(format!("unknown format \"{other}\" (pdf, jpeg or video)")),
    };
    let dir = match (kind, path, dir) {
        (_, Some(_), Some(_)) => return Err("give `path` or `dir`, not both".into()),
        (_, None, None) => return Err("missing `path` (the file, or for jpeg the folder) or `dir`".into()),
        (_, None, Some(d)) => d,
        // JPEG slides: the folder (the files are named after it unless `name` says otherwise)
        (Kind::Jpeg, Some(folder), None) => {
            if name.is_none() {
                name = folder.file_name().map(|n| n.to_string_lossy().to_string());
            }
            folder
        }
        (k, Some(file), None) => {
            let want = match k {
                Kind::Pdf => "pdf",
                Kind::Video(v) => v.extension(),
                Kind::Jpeg => "jpg",
            };
            if extension(&file) != want {
                return Err(format!("`path` must end in .{want} for this export"));
            }
            if name.is_none() {
                name = file.file_stem().map(|n| n.to_string_lossy().to_string());
            }
            file.parent().map(Path::to_path_buf).filter(|d| !d.as_os_str().is_empty()).unwrap_or_else(|| PathBuf::from("."))
        }
    };
    let wait = match p.get("wait") {
        None | Some(Value::Null) => false,
        Some(v) => v.as_bool().ok_or_else(|| format!("`wait` must be true or false, not {v}"))?,
    };
    let settings = match p.get("settings") {
        None | Some(Value::Null) => None,
        Some(v @ Value::Object(_)) => Some(v.clone()),
        Some(v) => return Err(format!("`settings` must be an object (slideshow.set's form), not {v}")),
    };
    Ok(ExportRequest {
        kind,
        dir,
        name,
        size: size_param(p)?,
        quality: whole(p, "quality", 1, 100)?.unwrap_or(90) as u8,
        fps: whole(p, "fps", 1, 60)?.unwrap_or(30) as u32,
        ids: ids_param(p)?,
        wait,
        template: string(p, "template")?.map(str::to_string),
        settings,
    })
}

impl ExportRequest {
    /// Render settings: `base`, or the named template from `templates`, with the request's changes.
    pub fn settings(&self, base: &Settings, templates: &[crate::Template]) -> Result<Settings, String> {
        let s = match &self.template {
            Some(n) => templates
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(n))
                .map(|t| t.settings.clone())
                .ok_or_else(|| format!("no template named {n}"))?,
            None => base.clone(),
        };
        match &self.settings {
            Some(patch) => s.patched(patch),
            None => Ok(s.sanitized()),
        }
    }

    /// Prepare the export of `ids` (on the calling thread: renders are set up, nothing drawn yet).
    pub fn prepare(&self, session: &mut Session, ids: &[PhotoId], settings: &Settings, plate: &str, default_name: &str) -> Result<Prepared, String> {
        let (w, h) = self.size.pixels(settings);
        let name = self.name.as_deref().unwrap_or(default_name);
        match self.kind {
            Kind::Jpeg => crate::export::prepare(session, ids, settings, w, h, self.quality, &self.dir, name, plate),
            Kind::Pdf => crate::export::prepare_pdf(session, ids, settings, w, h, self.quality, &self.dir, name, plate),
            Kind::Video(f) => crate::export::prepare_video(session, ids, settings, w, h, self.quality, self.fps, f, &self.dir, name, plate),
        }
    }
}

/// A running (or finished) export, shared by the worker and `slideshow.exportStatus`.
#[derive(Debug, Default)]
pub struct ExportRun {
    /// The activity row (set once the row exists).
    task_id: AtomicU64,
    pub format: String,
    pub dir: String,
    pub total: usize,
    pub done: AtomicUsize,
    pub cancel: Arc<AtomicBool>,
    result: Mutex<Option<Result<Value, String>>>,
}

impl ExportRun {
    pub fn new(task_id: u64, kind: Kind, dir: &Path, total: usize, cancel: Arc<AtomicBool>) -> ExportRun {
        ExportRun {
            task_id: AtomicU64::new(task_id),
            format: kind.id().into(),
            dir: dir.display().to_string(),
            total,
            cancel,
            ..ExportRun::default()
        }
    }

    pub fn task_id(&self) -> u64 {
        self.task_id.load(Ordering::Relaxed)
    }

    pub fn set_task_id(&self, id: u64) {
        self.task_id.store(id, Ordering::Relaxed);
    }

    pub fn running(&self) -> bool {
        self.result.lock().unwrap_or_else(PoisonError::into_inner).is_none()
    }

    pub fn result(&self) -> Option<Result<Value, String>> {
        self.result.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// `slideshow.exportStatus`'s reply.
    pub fn json(&self) -> Value {
        let mut v = json!({
            "taskId": self.task_id(),
            "format": self.format,
            "dir": self.dir,
            "running": self.running(),
            "done": self.done.load(Ordering::Relaxed),
            "total": self.total,
            "cancelled": self.cancel.load(Ordering::Relaxed),
        });
        match self.result() {
            Some(Ok(r)) => v["result"] = r,
            Some(Err(e)) => v["error"] = json!(e),
            None => {}
        }
        v
    }

    /// Run `job` to its end on this thread, recording progress and the outcome; `progress` sees
    /// each step (an activity row). Cancelled through [`Self::cancel`].
    pub fn run(&self, job: Prepared, progress: &dyn Fn(usize, usize, &str)) -> Result<Value, String> {
        let frames = job.len();
        let warning = job.warning().map(str::to_string);
        let total = self.total;
        let r = job
            .run(&mut |k, label| {
                self.done.store(k, Ordering::Relaxed);
                progress(k, total, label);
                !self.cancel.load(Ordering::Relaxed)
            })
            .map(|files| json!({"format": self.format, "dir": self.dir, "frames": frames, "files": files, "warning": warning}));
        *self.result.lock().unwrap_or_else(PoisonError::into_inner) = Some(r.clone());
        r
    }
}

/// A checked `slideshow.renderSlide` request: one slide, or a title screen, as a PNG.
#[derive(Clone, Debug, PartialEq)]
pub struct SlideRequest {
    /// A photo (`None`: the caller's active photo) …
    pub id: Option<PhotoId>,
    /// … or a title screen: `"intro"` / `"ending"`.
    pub title: Option<bool>,
    pub size: Size,
    pub path: Option<String>,
    pub template: Option<String>,
    pub settings: Option<Value>,
}

/// `{id? | title?: "intro"|"ending", size? | width? + height? (default 1280 long), path?, template?, settings?}`.
pub fn parse_slide(p: &Value) -> Result<SlideRequest, String> {
    if !p.is_object() {
        return Err("parameters must be an object".into());
    }
    let id = match p.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => Some(PhotoId(v.as_u64().ok_or_else(|| format!("`id` must be a photo id, not {v}"))?)),
    };
    let title = match string(p, "title")? {
        None => None,
        Some(t) if t.eq_ignore_ascii_case("intro") => Some(true),
        Some(t) if t.eq_ignore_ascii_case("ending") => Some(false),
        Some(t) => return Err(format!("`title` must be \"intro\" or \"ending\", not \"{t}\"")),
    };
    if id.is_some() && title.is_some() {
        return Err("give `id` or `title`, not both".into());
    }
    let size = match size_param(p)? {
        Size::Long(DEFAULT_SIDE) if p.get("size").is_none_or(Value::is_null) => Size::Long(1280),
        s => s,
    };
    let settings = match p.get("settings") {
        None | Some(Value::Null) => None,
        Some(v @ Value::Object(_)) => Some(v.clone()),
        Some(v) => return Err(format!("`settings` must be an object, not {v}")),
    };
    Ok(SlideRequest { id, title, size, path: string(p, "path")?.map(str::to_string), template: string(p, "template")?.map(str::to_string), settings })
}

/// Compose one slide (the photo rendered with its edits) or a title screen, exactly as export does.
pub fn render_slide(session: &mut Session, what: Result<PhotoId, bool>, settings: &Settings, size: Size, plate: &str) -> Result<Rgba8, String> {
    let (w, h) = size.pixels(settings);
    let id = match what {
        Err(true) => return compose_title(w, h, &settings.titles.intro, plate),
        Err(false) => return compose_title(w, h, &settings.titles.ending, plate),
        Ok(id) => id,
    };
    let p = session.catalog.photo(id).ok_or_else(|| format!("no photo {}", id.0))?;
    let info = SlideInfo::from_photo(p, 1, 1);
    let (bw, bh) = render_box(w, h, p.width, p.height, settings);
    let job = session.export_job(id, bw, bh, lcc_pipeline::OutputSpace::Srgb, lcc_pipeline::OutputDepth::U8)?;
    let photo = job.run().rendered?.image;
    let background = if settings.backdrop.image.trim().is_empty() { None } else { load_background(&settings.backdrop.image).ok() };
    compose_slide(w, h, Some(&photo), &info, settings, (1.0, 0.5, 0.5), background.as_ref(), plate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn export_requests_are_checked() {
        let r = parse_export(&json!({"format": "pdf", "path": "/tmp/x/show.pdf", "size": 256, "wait": true})).unwrap();
        assert_eq!(
            (r.kind, r.dir.clone(), r.name.as_deref(), r.size, r.wait),
            (Kind::Pdf, PathBuf::from("/tmp/x"), Some("show"), Size::Long(256), true)
        );
        let r = parse_export(&json!({"format": "jpeg", "path": "/tmp/slides"})).unwrap();
        assert_eq!((r.dir.clone(), r.name.as_deref()), (PathBuf::from("/tmp/slides"), Some("slides")));
        let r = parse_export(&json!({"format": "video", "path": "/tmp/a.mov", "fps": 24})).unwrap();
        assert_eq!((r.kind, r.fps), (Kind::Video(VideoFormat::ProRes), 24));
        let r = parse_export(&json!({"format": "video", "dir": "/tmp", "name": "Trip", "width": 640, "height": 360, "ids": [1, 2]})).unwrap();
        assert_eq!((r.kind, r.size, r.ids.map(|v| v.len())), (Kind::Video(VideoFormat::H264), Size::Exact(640, 360), Some(2)));
        for bad in [
            json!({}),
            json!(null),
            json!({"format": "gif", "path": "/tmp/a.gif"}),
            json!({"format": "pdf"}),
            json!({"format": "pdf", "path": "/tmp/a.jpg"}),
            json!({"format": "pdf", "path": "/tmp/a.pdf", "dir": "/tmp"}),
            json!({"format": "pdf", "path": "/tmp/a.pdf", "size": -5}),
            json!({"format": "pdf", "path": "/tmp/a.pdf", "size": 1e9}),
            json!({"format": "pdf", "path": "/tmp/a.pdf", "width": 100}),
            json!({"format": "video", "path": "/tmp/a.webm"}),
            json!({"format": "video", "path": "/tmp/a.mp4", "container": "webm"}),
            json!({"format": "video", "path": "/tmp/a.mp4", "fps": 0}),
            json!({"format": "jpeg", "dir": "/tmp", "ids": "all"}),
            json!({"format": "jpeg", "dir": "/tmp", "ids": [-1]}),
            json!({"format": "jpeg", "dir": "/tmp", "wait": "yes"}),
            json!({"format": "jpeg", "dir": "/tmp", "settings": 3}),
        ] {
            assert!(parse_export(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sizes_follow_the_slide_aspect() {
        let mut s = Settings::default();
        assert_eq!(Size::Long(1920).pixels(&s), (1920, 1080));
        s.layout.aspect = crate::settings::Aspect::Classic4x3;
        assert_eq!(Size::Long(800).pixels(&s), (800, 600));
        assert_eq!(Size::Exact(300, 200).pixels(&s), (300, 200));
    }

    #[test]
    fn slide_requests_are_checked() {
        assert_eq!(parse_slide(&json!({})).unwrap().size, Size::Long(1280));
        assert_eq!(parse_slide(&json!({"title": "Ending"})).unwrap().title, Some(false));
        for bad in [json!({"title": "middle"}), json!({"id": 1, "title": "intro"}), json!({"id": "x"}), json!({"size": 3})] {
            assert!(parse_slide(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_slide_and_a_title_render_from_the_demo_library() {
        let mut session = Session::with_demo();
        let id = session.catalog.photos().next().map(|p| p.id).unwrap();
        let mut s = Settings::default();
        s.titles.intro.text = "Hello".into();
        let img = render_slide(&mut session, Ok(id), &s, Size::Exact(160, 90), "Plate").unwrap();
        assert_eq!((img.width, img.height), (160, 90));
        let t = render_slide(&mut session, Err(true), &s, Size::Long(64), "Plate").unwrap();
        assert_eq!((t.width, t.height), (64, 36));
        assert!(render_slide(&mut session, Ok(PhotoId(u64::MAX)), &s, Size::Long(64), "").is_err());
    }
}
