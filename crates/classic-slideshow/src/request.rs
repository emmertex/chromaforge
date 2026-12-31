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
use crate::export::{
    MAX_PHOTOS, MAX_VIDEO_EDGE, MAX_VIDEO_PIXELS, MIN_VIDEO_EDGE, Prepared, VideoFormat, backdrop, checked_name, default_name, render_box,
};
use crate::settings::{Settings, resolve_settings};
use crate::tokens::SlideInfo;

/// Long side of a slide when the request names no size.
pub const DEFAULT_SIDE: usize = 1920;
/// Long side of a slide `slideshow.renderSlide` makes when the request names no size.
pub const DEFAULT_SLIDE_SIDE: usize = 1280;
/// Shortest side (or long side) a request may name, in pixels.
pub const MIN_SIDE: u64 = 16;
/// JPEG quality when the request names none.
pub const DEFAULT_QUALITY: u64 = 90;
/// Frames a second of a movie when the request names none.
pub const DEFAULT_FPS: u64 = 30;
/// Most frames a second a request may name.
pub const MAX_FPS: u64 = 60;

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
                let short = ((side as f32 / r.max(1.0 / r)).round() as usize).clamp(MIN_SIDE as usize, MAX_EDGE);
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
    /// File name without extension (PDF / movie) or prefix (`<name>-001.jpg`), exactly as written
    /// ([`checked_name`] refused anything that would have had to change, `path`'s too); `None`: the
    /// caller's default, which [`default_name`] makes safe (a JPEG `path` folder's name too).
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

/// A request's parameters, read by name. In tests it records the names read, so a test can compare
/// them with the list of names the parser accepts ([`EXPORT_KEYS`], [`SLIDE_KEYS`]).
struct Args<'a> {
    v: &'a Value,
    #[cfg(test)]
    read: std::cell::RefCell<std::collections::BTreeSet<&'static str>>,
}

impl<'a> Args<'a> {
    fn new(v: &'a Value) -> Self {
        Args {
            v,
            #[cfg(test)]
            read: Default::default(),
        }
    }

    /// The parameter `k`: every read of a parameter goes through here.
    fn get(&self, k: &'static str) -> Option<&'a Value> {
        #[cfg(test)]
        if let Ok(mut r) = self.read.try_borrow_mut() {
            r.insert(k);
        }
        self.v.get(k)
    }
}

fn whole(p: &Args, k: &'static str, lo: u64, hi: u64) -> Result<Option<u64>, String> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if (lo..=hi).contains(&n) => Ok(Some(n)),
            _ => Err(format!("`{k}` must be a whole number from {lo} to {hi}, not {v}")),
        },
    }
}

fn string<'a>(p: &Args<'a>, k: &'static str) -> Result<Option<&'a str>, String> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.trim()).filter(|s| !s.is_empty())),
        Some(v) => Err(format!("`{k}` must be text, not {v}")),
    }
}

/// The photo ids a request names (`None`: the caller's photos).
pub fn ids_param(p: &Value) -> Result<Option<Vec<PhotoId>>, String> {
    ids_of(&Args::new(p))
}

fn ids_of(p: &Args) -> Result<Option<Vec<PhotoId>>, String> {
    match p.get("ids") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(a)) => {
            if a.len() > MAX_PHOTOS {
                return Err(format!("`ids`: at most {MAX_PHOTOS} photos"));
            }
            a.iter()
                .map(|v| v.as_u64().map(PhotoId).ok_or_else(|| format!("`ids` must hold photo ids, not {v}")))
                .collect::<Result<Vec<_>, _>>()
                .map(Some)
        }
        Some(v) => Err(format!("`ids` must be a list of photo ids, not {v}")),
    }
}

/// The size keys: `width` + `height`, or `size` (the long side), not both.
fn size_param(p: &Args) -> Result<Size, String> {
    let max = MAX_EDGE as u64;
    let (w, h, side) = (whole(p, "width", MIN_SIDE, max)?, whole(p, "height", MIN_SIDE, max)?, whole(p, "size", MIN_SIDE, max)?);
    Ok(match (w, h, side) {
        (Some(_), Some(_), Some(_)) => return Err("give `size` (the long side) or `width` + `height`, not both".into()),
        (Some(w), Some(h), None) => Size::Exact(w as usize, h as usize),
        (Some(_), None, _) | (None, Some(_), _) => return Err("give both `width` and `height`, or `size` (the long side)".into()),
        (None, None, Some(s)) => Size::Long(s as usize),
        (None, None, None) => Size::Long(DEFAULT_SIDE),
    })
}

/// The parameters `slideshow.export` takes: exactly the ones [`parse_export`] reads (a test sends a
/// request through the parser and compares the names it read with this list), and the ones
/// [`export_params_doc`] documents (a test compares those too).
pub const EXPORT_KEYS: &[&str] =
    &["format", "path", "dir", "name", "size", "width", "height", "quality", "fps", "codec", "container", "ids", "wait", "template", "settings"];
/// The parameters `slideshow.renderSlide` takes: exactly the ones [`parse_slide`] reads (tested like [`EXPORT_KEYS`]).
pub const SLIDE_KEYS: &[&str] = &["id", "title", "size", "width", "height", "path", "template", "settings"];

/// `Err` for a parameter of `p` that isn't in `known`: a misspelled `quailty` or `Wait` would
/// otherwise take its default (and a misspelled `wait` turn a blocking export into a background one).
fn known_keys(p: &Value, known: &[&str]) -> Result<(), String> {
    let Some(o) = p.as_object() else { return Ok(()) };
    if let Some(k) = o.keys().find(|k| !known.contains(&k.as_str())) {
        return Err(match k.as_str() {
            "fullScreen" | "fullscreen" => "`fullScreen` is no longer a setting: a slideshow PDF opens as an ordinary document".into(),
            "speed" => "`speed` is no longer a setting: AV1 slideshow movies are not made any more".into(),
            _ => format!("unknown parameter `{k}` (one of {})", known.join(", ")),
        });
    }
    Ok(())
}

/// A video container name (`mp4`, `mov`, …) as its format; WebM is refused with its reason.
fn container_format(c: &str) -> Result<VideoFormat, String> {
    if c.eq_ignore_ascii_case("webm") {
        return Err("WebM (AV1) slideshow movies are no longer made: use \"mp4\" (H.264 with sound) or \"mov\" (ProRes)".into());
    }
    VideoFormat::parse(c)
}

fn extension(path: &Path) -> String {
    path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

/// Check a `slideshow.export` request: `{format: "pdf"|"jpeg"|"video", path | dir (+ name), size?
/// | width? + height?, quality?, fps?, codec?: "h264"|"prores", ids?, wait?, template?, settings?}`.
/// `size` is the long side in pixels (the other from the slide's aspect), for a movie too; a
/// parameter that isn't one of these is an error.
pub fn parse_export(p: &Value) -> Result<ExportRequest, String> {
    parse_export_args(&Args::new(p))
}

fn parse_export_args(p: &Args) -> Result<ExportRequest, String> {
    if !p.v.is_object() {
        return Err("parameters must be an object".into());
    }
    known_keys(p.v, EXPORT_KEYS)?;
    let format = string(p, "format")?.ok_or("missing `format` (\"pdf\", \"jpeg\" or \"video\")")?;
    let codec = match (string(p, "codec")?.map(VideoFormat::parse).transpose()?, string(p, "container")?.map(container_format).transpose()?) {
        (Some(a), Some(b)) if a != b => return Err("`codec` and `container` name different movies: give one".into()),
        (Some(a), _) | (None, Some(a)) => Some(a),
        (None, None) => None,
    };
    let path = string(p, "path")?.map(PathBuf::from);
    let dir = string(p, "dir")?.map(PathBuf::from);
    let mut name = string(p, "name")?.map(checked_name).transpose()?;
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
    if codec.is_some() && !matches!(kind, Kind::Video(_)) {
        return Err("`codec` and `container` are for video exports only".into());
    }
    let dir = match (kind, path, dir) {
        (_, Some(_), Some(_)) => return Err("give `path` or `dir`, not both".into()),
        (_, None, None) => return Err("missing `path` (the file, or for jpeg the folder) or `dir`".into()),
        (_, None, Some(d)) => d,
        // JPEG slides: the folder (the files are named after it unless `name` says otherwise)
        (Kind::Jpeg, Some(folder), None) => {
            let ext = extension(&folder);
            if matches!(ext.as_str(), "jpg" | "jpeg" | "pdf" | "mp4" | "mov") {
                return Err(format!(
                    "for a jpeg export `path` is the folder the slides go into, not a .{ext} file (`dir` + `name` choose the folder and the file names)"
                ));
            }
            if name.is_none() {
                // only a default prefix: a folder's own name may hold characters a prefix can't
                name = folder.file_name().map(|n| default_name(&n.to_string_lossy()));
            }
            folder
        }
        (k, Some(file), None) => {
            let want = match k {
                Kind::Pdf => "pdf",
                Kind::Video(v) => v.extension(),
                Kind::Jpeg => "jpg",
            };
            // exactly: a `.PDF` would be written as `.pdf`, another file on a case-sensitive volume
            if file.extension().is_none_or(|e| e != want) {
                return Err(format!("`path` must end in .{want} (in lower case) for this export"));
            }
            if name.is_some() {
                return Err("`path` already names the file: give `dir` with `name`, or `path` alone".into());
            }
            // the file is written exactly where `path` says, or the export is refused: a stem that
            // [`checked_name`] would trim (blanks around it) is a different file than the one asked for
            name = match file.file_stem().map(|n| n.to_string_lossy().to_string()) {
                None => None,
                Some(stem) => {
                    let n = checked_name(&stem).map_err(|e| format!("`path`: {e}"))?;
                    if n != stem {
                        return Err(format!(
                            "`path`: the file name “{stem}” has blanks around it, so it would be written as “{n}”: give it without them"
                        ));
                    }
                    Some(n)
                }
            };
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
        quality: whole(p, "quality", 1, 100)?.unwrap_or(DEFAULT_QUALITY) as u8,
        fps: whole(p, "fps", 1, MAX_FPS)?.unwrap_or(DEFAULT_FPS) as u32,
        ids: ids_of(p)?,
        wait,
        template: string(p, "template")?.map(str::to_string),
        settings,
    })
}

impl ExportRequest {
    /// Render settings: `base`, or the named template from `templates`, with the request's
    /// changes ([`resolve_settings`]).
    pub fn settings(&self, base: &Settings, templates: &[crate::Template]) -> Result<Settings, String> {
        resolve_settings(base, templates, self.template.as_deref(), self.settings.as_ref())
    }

    /// Prepare the export of `ids` (on the calling thread: renders are set up, nothing drawn yet).
    pub fn prepare(
        &self,
        session: &mut Session,
        ids: &[PhotoId],
        settings: &Settings,
        plate: &str,
        default: &str,
    ) -> Result<Prepared, lcc_engine::creations::PrepareError> {
        let (w, h) = self.size.pixels(settings);
        // a name the request gave is used as it is (refused if it can't be); a default (a saved
        // slideshow's name) is made into one that can be, never refused
        let default = default_name(default);
        let name = self.name.as_deref().unwrap_or(&default);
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
        // what this run replaces, and the frames of an earlier longer sequence it leaves beside its own
        let (replaced, stale) = (job.replaced(), job.stale_frames());
        let total = self.total;
        // a panic in a renderer, an encoder or the host's `progress` ends the run with an error that is
        // recorded like any other: without that a dead worker leaves the run "running" for good, and
        // whoever waits for it (a busy flag, `slideshow.exportStatus`) never hears it ended
        let r = lcc_engine::guard::catch("The slideshow export", || {
            job.run(&mut |k, label| {
                self.done.store(k, Ordering::Relaxed);
                progress(k, total, label);
                !self.cancel.load(Ordering::Relaxed)
            })
        })
        .and_then(|r| r)
        .map(|files| json!({"format": self.format, "dir": self.dir, "frames": frames, "files": files, "replaced": replaced, "stale": stale, "warning": warning}));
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

impl SlideRequest {
    /// Render settings, as [`ExportRequest::settings`] makes them: `base`, or the named template
    /// from `templates`, with the request's changes ([`resolve_settings`]).
    pub fn settings(&self, base: &Settings, templates: &[crate::Template]) -> Result<Settings, String> {
        resolve_settings(base, templates, self.template.as_deref(), self.settings.as_ref())
    }
}

/// `{id? | title?: "intro"|"ending", size? | width? + height? (default 1280 long), path?, template?, settings?}`.
pub fn parse_slide(p: &Value) -> Result<SlideRequest, String> {
    parse_slide_args(&Args::new(p))
}

fn parse_slide_args(p: &Args) -> Result<SlideRequest, String> {
    if !p.v.is_object() {
        return Err("parameters must be an object".into());
    }
    known_keys(p.v, SLIDE_KEYS)?;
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
        Size::Long(DEFAULT_SIDE) if p.get("size").is_none_or(Value::is_null) => Size::Long(DEFAULT_SLIDE_SIDE),
        s => s,
    };
    let settings = match p.get("settings") {
        None | Some(Value::Null) => None,
        Some(v @ Value::Object(_)) => Some(v.clone()),
        Some(v) => return Err(format!("`settings` must be an object, not {v}")),
    };
    Ok(SlideRequest { id, title, size, path: string(p, "path")?.map(str::to_string), template: string(p, "template")?.map(str::to_string), settings })
}

/// `slideshow.renderSlide`'s whole answer, for every host: the request's checks that need the
/// session (a file it would write over), the slide composed ([`render_slide`]) and its PNG, as
/// `{width, height, id | title, path | png (base64)}`. `settings` is the request's resolved
/// ([`SlideRequest::settings`]), `active` the photo to show when the request names neither `id`
/// nor `title` (the app's selection; the headless host's), `plate` the identity plate's text.
pub fn render_slide_reply(
    session: &mut Session,
    req: &SlideRequest,
    settings: &Settings,
    active: Option<PhotoId>,
    plate: &str,
) -> Result<Value, String> {
    let what = match (req.title, req.id) {
        (Some(intro), _) => Err(intro),
        (None, Some(id)) => Ok(id),
        (None, None) => Ok(active.ok_or("no photo selected (select one or pass `id`)")?),
    };
    if let Some(path) = &req.path {
        session.check_write_target(path)?;
    }
    let img = render_slide(session, what, settings, req.size, plate)?;
    let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).map_err(|e| format!("PNG: {e}"))?;
    let mut out = json!({"width": img.width, "height": img.height});
    match what {
        Ok(id) => out["id"] = json!(id.0),
        Err(intro) => out["title"] = json!(if intro { "intro" } else { "ending" }),
    }
    match &req.path {
        Some(path) => {
            lcc_engine::export::write_file(path, &png)?;
            out["path"] = json!(path);
        }
        None => out["png"] = json!(lcc_engine::base64::encode(&png)),
    }
    Ok(out)
}

/// The words of a command listing that depend on the host: where its photos and templates come from
/// and how it runs an export. The rest of the listing ([`export_params_doc`], [`slide_params_doc`])
/// is the same in every host, made from the parsers' own limits.
#[derive(Clone, Copy, Debug)]
pub struct HostWords<'a> {
    /// What `ids` defaults to.
    pub ids: &'a str,
    /// What `template` may name.
    pub templates: &'a str,
    /// What `wait` does here.
    pub wait: &'a str,
    /// The `slideshow.export` reply, as `{field, ...}`.
    pub reply: &'a str,
}

/// One entry of a listing: the parameters it covers and its text.
pub type DocRow = (&'static [&'static str], String);

/// `slideshow.export`'s parameters as listing rows: [`EXPORT_KEYS`] exactly (a test compares the
/// keys the rows cover with the list the parser reads), with every limit and default taken from the
/// constants the parser uses.
pub fn export_doc_rows(host: &HostWords<'_>) -> Vec<DocRow> {
    let (min, max) = (MIN_SIDE, MAX_EDGE);
    let movie_w = MAX_VIDEO_EDGE;
    let movie_h = MAX_VIDEO_PIXELS / MAX_VIDEO_EDGE;
    vec![
        (&["format"], "format: \"pdf\"|\"jpeg\"|\"video\"".into()),
        (&["path", "dir", "name"], "path: the .pdf / .mp4 / .mov file, or for jpeg the folder | dir + name?".into()),
        (
            &["size", "width", "height"],
            format!(
                "size?: long side in pixels ({min}\u{2013}{max}, default {DEFAULT_SIDE}; a video's {MIN_VIDEO_EDGE}\u{2013}{MAX_VIDEO_EDGE} and at most {movie_w}\u{d7}{movie_h} pixels, rounded down to even; the other side from the slide aspect, 16:9 for Screen) | width? + height?"
            ),
        ),
        (&["quality"], format!("quality?: 1\u{2013}100 (default {DEFAULT_QUALITY})")),
        (&["fps"], format!("fps?: 1\u{2013}{MAX_FPS} (video, default {DEFAULT_FPS})")),
        (
            &["codec", "container"],
            "codec?: \"h264\" (MP4 with the music as AAC, default) | \"prores\" (MOV with PCM sound), container?: \"mp4\"|\"mov\" (the codec by its file type)".into(),
        ),
        (&["ids"], format!("ids?: photo ids (at most {MAX_PHOTOS}; default {})", host.ids)),
        (&["template"], format!("template?: a template name ({})", host.templates)),
        (&["settings"], "settings?: changes in slideshow.set's form (playback, layout, options, overlays, backdrop, titles, music)".into()),
        (&["wait"], format!("wait?: {}", host.wait)),
    ]
}

/// `slideshow.export`'s listing text (`engine.commands`).
pub fn export_params_doc(host: &HostWords<'_>) -> String {
    let rows: Vec<String> = export_doc_rows(host).into_iter().map(|(_, t)| t).collect();
    format!("{{{}}}: the photos' slides with intro/ending screens, fades, pan and zoom and the mixed music \u{2192} {}", rows.join(", "), host.reply)
}

/// `slideshow.renderSlide`'s parameters as listing rows: [`SLIDE_KEYS`] exactly.
pub fn slide_doc_rows(host: &HostWords<'_>) -> Vec<DocRow> {
    vec![
        (&["id"], "id?: photo (default the active one)".into()),
        (&["title"], "title?: \"intro\"|\"ending\" (instead of id)".into()),
        (&["size", "width", "height"], format!("size? | width? + height? (default {DEFAULT_SLIDE_SIDE} long)")),
        (&["template"], format!("template?: a template name ({})", host.templates)),
        (&["settings"], "settings?: changes in slideshow.set's form".into()),
        (&["path"], "path?: write the PNG here".into()),
    ]
}

/// `slideshow.renderSlide`'s listing text.
pub fn slide_params_doc(host: &HostWords<'_>) -> String {
    let rows: Vec<String> = slide_doc_rows(host).into_iter().map(|(_, t)| t).collect();
    format!("{{{}}}: one slide composed as export composes it \u{2192} {{id | title, width, height, path | png (base64)}}", rows.join(", "))
}

/// Compose one slide (the photo rendered with its edits) or a title screen, exactly as export does:
/// a backdrop picture that can't be read is an error here too, as it is for the export.
pub fn render_slide(session: &mut Session, what: Result<PhotoId, bool>, settings: &Settings, size: Size, plate: &str) -> Result<Rgba8, String> {
    let (w, h) = size.pixels(settings);
    let id = match what {
        Err(true) => return compose_title(w, h, &settings.titles.intro, plate),
        Err(false) => return compose_title(w, h, &settings.titles.ending, plate),
        Ok(id) => id,
    };
    let p = session.catalog.photo(id).ok_or_else(|| format!("no photo {}", id.0))?;
    let info = SlideInfo::from_photo(&session.catalog, p, settings.text_codes, 1, 1);
    let (bw, bh) = render_box(w, h, p.width, p.height, settings);
    let job = session.export_job(id, bw, bh, lcc_pipeline::OutputSpace::Srgb, lcc_pipeline::OutputDepth::U8)?;
    let photo = job.run().rendered?.image;
    let background = backdrop(settings)?;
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
            json!({"format": "pdf", "path": "/tmp/a.pdf", "size": 8193}),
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

    fn host() -> HostWords<'static> {
        HostWords { ids: "the photos in view", templates: "built-in", wait: "bool", reply: "{frames}" }
    }

    /// The listing covers exactly the parameters the parsers read (no more, no fewer), and its numbers
    /// are the parsers' own constants.
    #[test]
    fn the_listing_covers_exactly_the_parameters_the_parsers_take_with_their_own_limits() {
        let keys = |rows: &[DocRow]| {
            let mut k: Vec<&str> = rows.iter().flat_map(|(k, _)| k.iter().copied()).collect();
            k.sort_unstable();
            k
        };
        let mut want: Vec<&str> = EXPORT_KEYS.to_vec();
        want.sort_unstable();
        assert_eq!(keys(&export_doc_rows(&host())), want);
        let mut want: Vec<&str> = SLIDE_KEYS.to_vec();
        want.sort_unstable();
        assert_eq!(keys(&slide_doc_rows(&host())), want);
        // a key is documented as itself, whole: "size?:" / "width?" / "dir +" (not found inside another word)
        let doc = export_params_doc(&host());
        for k in EXPORT_KEYS {
            let named = doc.split(|c: char| !c.is_ascii_alphanumeric()).any(|w| w == *k);
            assert!(named, "`{k}` is not named in the listing");
        }
        for n in [MAX_EDGE as u64, MIN_SIDE, DEFAULT_SIDE as u64, DEFAULT_QUALITY, DEFAULT_FPS, MAX_FPS, MIN_VIDEO_EDGE as u64, MAX_VIDEO_EDGE as u64]
        {
            assert!(doc.contains(&n.to_string()), "{n} is not in the listing: {doc}");
        }
        assert!(slide_params_doc(&host()).contains(&DEFAULT_SLIDE_SIDE.to_string()));
        // the parser really takes the documented extremes
        assert!(parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf", "size": MAX_EDGE, "fps": MAX_FPS})).is_ok());
        assert!(parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf", "size": MAX_EDGE + 1})).is_err());
        assert!(parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf", "size": MIN_SIDE - 1})).is_err());
        assert!(parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf", "fps": MAX_FPS + 1})).is_err());
        assert_eq!(
            parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf"})).map(|r| (r.quality as u64, r.fps as u64)),
            Ok((DEFAULT_QUALITY, DEFAULT_FPS))
        );
    }

    /// A worker that panics ends its run with an error the run records: it is not left "running", and
    /// `exportStatus` (`json`) says why.
    #[test]
    fn a_panic_in_a_run_is_recorded_as_its_error() {
        let dir = std::env::temp_dir().join(format!("lc-run-panics-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(2).map(|p| p.id).collect();
        let req = parse_export(&json!({"format": "pdf", "dir": dir.to_string_lossy(), "name": "Show", "size": 64})).unwrap();
        let job = req.prepare(&mut session, &ids, &Settings::default(), "Plate", "Slideshow").unwrap();
        let run = ExportRun::new(7, req.kind, &req.dir, job.len(), Default::default());
        let r = run.run(job, &|_, _, _| std::panic::resume_unwind(Box::new("the encoder fell over")));
        let e = r.unwrap_err();
        assert!(e.contains("failed unexpectedly") && e.contains("the encoder fell over"), "{e}");
        assert!(!run.running());
        assert_eq!(run.json()["error"], json!(e));
        assert!(!dir.join("Show.pdf").exists(), "nothing was put in place");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The reply of `renderSlide` is one function for every host: the photo or title it names, the PNG or
    /// the path it wrote, and the refusals before anything is drawn.
    #[test]
    fn the_slide_reply_names_what_it_drew_and_where_it_wrote_it() {
        let dir = std::env::temp_dir().join(format!("lc-slide-reply-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut session = Session::with_demo();
        let id = session.catalog.photos().next().map(|p| p.id).unwrap();
        let s = Settings::default();
        let req = |v: Value| parse_slide(&v).unwrap();
        let r = render_slide_reply(&mut session, &req(json!({"width": 64, "height": 48})), &s, Some(id), "P").unwrap();
        assert_eq!((r["id"].as_u64(), r["width"].as_u64(), r["png"].is_string()), (Some(id.0), Some(64), true), "{r}");
        let r = render_slide_reply(&mut session, &req(json!({"title": "ending", "size": 64})), &s, None, "P").unwrap();
        assert_eq!(r["title"], "ending");
        // no id, no title, nothing active
        let e = render_slide_reply(&mut session, &req(json!({"size": 64})), &s, None, "P").unwrap_err();
        assert!(e.contains("no photo selected"), "{e}");
        let file = dir.join("out.png");
        let r = render_slide_reply(&mut session, &req(json!({"id": id.0, "size": 64, "path": file.to_string_lossy()})), &s, None, "P").unwrap();
        assert_eq!(r["path"], json!(file.to_string_lossy()));
        assert!(r.get("png").is_none() && std::fs::read(&file).unwrap().starts_with(b"\x89PNG"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn err(p: Value) -> String {
        parse_export(&p).unwrap_err()
    }

    /// Every numeric key holds at its limits and is refused one past them, with the range in the
    /// message (an integer, so it is the range that refuses, not "not a whole number"); defaults.
    #[test]
    fn numbers_hold_at_their_bounds() {
        let at = |k: &str, v: u64| parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf", k: v}));
        for (k, lo, hi) in [("size", 16u64, 8192u64), ("width", 16, 8192), ("height", 16, 8192), ("quality", 1, 100), ("fps", 1, 60)] {
            let with_pair = |v: u64| {
                // a width alone is refused for another reason: give its partner
                match k {
                    "width" => parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf", "width": v, "height": 100})),
                    "height" => parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf", "height": v, "width": 100})),
                    _ => at(k, v),
                }
            };
            assert!(with_pair(lo).is_ok(), "{k} {lo}");
            assert!(with_pair(hi).is_ok(), "{k} {hi}");
            for out in [lo - 1, hi + 1] {
                let e = with_pair(out).unwrap_err();
                assert!(e.contains(&format!("`{k}` must be a whole number from {lo} to {hi}")), "{k} {out}: {e}");
            }
        }
        let r = parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf"})).unwrap();
        assert_eq!((r.quality, r.fps, r.size, r.wait), (90, 30, Size::Long(DEFAULT_SIDE), false));
        for ok in [5000usize, 0] {
            let ids: Vec<u64> = (0..ok as u64).collect();
            assert_eq!(parse_export(&json!({"format": "pdf", "path": "/tmp/a.pdf", "ids": ids})).unwrap().ids.map(|v| v.len()), Some(ok));
        }
        let ids: Vec<u64> = (0..5001).collect();
        assert!(err(json!({"format": "pdf", "path": "/tmp/a.pdf", "ids": ids})).contains("at most 5000"));
        // a float or a negative is refused as not a whole number
        assert!(err(json!({"format": "pdf", "path": "/tmp/a.pdf", "size": 1e9})).contains("whole number"));
        assert!(err(json!({"format": "pdf", "path": "/tmp/a.pdf", "size": -5})).contains("whole number"));
        // a slide: 16 holds, 15 is refused, and the default long side is 1280 only when `size` is absent
        assert_eq!(parse_slide(&json!({"size": 16})).unwrap().size, Size::Long(16));
        assert!(parse_slide(&json!({"size": 15})).unwrap_err().contains("16 to 8192"));
        assert_eq!(parse_slide(&json!({"size": DEFAULT_SIDE})).unwrap().size, Size::Long(DEFAULT_SIDE));
        assert_eq!(parse_slide(&json!({"size": null})).unwrap().size, Size::Long(1280));
    }

    /// A parameter that isn't one of the command's is refused, so a typo can't take a default (a
    /// misspelled `wait` would have made a blocking export a background one).
    #[test]
    fn unknown_parameters_are_refused() {
        let base = json!({"format": "pdf", "path": "/tmp/a.pdf"});
        for typo in ["quailty", "Wait", "sise", "fullcreen", "templat", "setings", "ids "] {
            let mut p = base.clone();
            p[typo] = json!(1);
            let e = err(p);
            assert!(e.contains(&format!("unknown parameter `{typo}`")) && e.contains("quality"), "{typo}: {e}");
        }
        assert!(err(json!({"format": "pdf", "path": "/tmp/a.pdf", "fullScreen": true})).contains("no longer"));
        assert!(err(json!({"format": "video", "path": "/tmp/a.mp4", "speed": 5})).contains("no longer"));
        assert!(parse_slide(&json!({"titel": "intro"})).unwrap_err().contains("unknown parameter `titel`"));
        assert!(parse_slide(&json!({"id": 1, "path": "/tmp/a.png", "template": "x", "settings": {}})).is_ok());
    }

    /// The file is written where `path` says, or the request is refused: no rewriting of the name.
    #[test]
    fn a_requested_file_name_is_kept_or_refused() {
        let r = parse_export(&json!({"format": "pdf", "path": "/x/Trip (2024).pdf"})).unwrap();
        assert_eq!((r.dir, r.name.as_deref()), (PathBuf::from("/x"), Some("Trip (2024)")));
        let r = parse_export(&json!({"format": "pdf", "path": "/x/a.b.pdf"})).unwrap();
        assert_eq!(r.name.as_deref(), Some("a.b"));
        let r = parse_export(&json!({"format": "jpeg", "dir": "/x", "name": "Trip (2024)"})).unwrap();
        assert_eq!(r.name.as_deref(), Some("Trip (2024)"));
        assert!(err(json!({"format": "pdf", "path": "/x/CON.pdf"})).contains("`path`: "), "a reserved stem");
        assert!(err(json!({"format": "pdf", "dir": "/x", "name": "a/b"})).contains("can't hold"));
        let max = crate::export::MAX_NAME_BYTES;
        assert!(parse_export(&json!({"format": "pdf", "dir": "/x", "name": "x".repeat(max)})).is_ok());
        assert!(err(json!({"format": "pdf", "dir": "/x", "name": "x".repeat(max + 1)})).contains("too long"));
        assert!(err(json!({"format": "pdf", "path": "/x/a.pdf", "name": "b"})).contains("already names the file"));
        // a JPEG folder's own name is only a default prefix: made safe, not refused
        let r = parse_export(&json!({"format": "jpeg", "path": "/x/Trip: 2024"})).unwrap();
        assert_eq!(r.name.as_deref(), Some("Trip_ 2024"));
        // … by the same rule an asked-for name is checked with: what that rule takes is kept
        let r = parse_export(&json!({"format": "jpeg", "path": "/x/Trip (2024).v2"})).unwrap();
        assert_eq!(r.name.as_deref(), Some("Trip (2024).v2"));
        assert_eq!(parse_export(&json!({"format": "jpeg", "path": "/x/Con"})).unwrap().name.as_deref(), Some("Con_"), "a device name gets a `_`");
    }

    /// `path` names the file exactly: what the name check would trim (blanks around the stem) or
    /// the writer would lowercase (the extension) would be another file than the one asked for, on a
    /// case-sensitive volume, so it is refused with the reason; surrounding blanks of the whole
    /// parameter are not part of the path (the parameter is trimmed, as every text one is).
    #[test]
    fn a_path_is_written_exactly_or_refused() {
        for (path, kind, ok) in [
            ("/d/Show.pdf", "pdf", true),
            ("/d/Show.PDF", "pdf", false),
            ("/d/Show.Pdf", "pdf", false),
            ("/d/Show .pdf", "pdf", false),
            ("/d/ Show.pdf", "pdf", false),
            ("/d/Show.pdf ", "pdf", true),
            (" /d/Show.pdf", "pdf", true),
            ("/d/X.MP4", "video", false),
            ("/d/X.mp4", "video", true),
            ("/d/X.mov", "video", true),
            ("/d/X.MOV", "video", false),
            ("/d/a.b.pdf", "pdf", true),
            ("Show.pdf", "pdf", true),
        ] {
            let r = parse_export(&json!({"format": kind, "path": path}));
            assert_eq!(r.is_ok(), ok, "{path:?}: {r:?}");
            if let Ok(r) = r {
                let stem = Path::new(path.trim()).file_stem().map(|s| s.to_string_lossy().to_string());
                assert_eq!(r.name, stem, "{path:?}");
            }
        }
        let e = err(json!({"format": "pdf", "path": "/d/Show .pdf"}));
        assert!(e.contains("`path`") && e.contains("blanks around") && e.contains("“Show ”"), "{e}");
        assert!(err(json!({"format": "pdf", "path": "/d/Show.PDF"})).contains("in lower case"));
        assert!(err(json!({"format": "video", "path": "/d/X.MP4"})).contains("in lower case"));
    }

    /// A default name (a saved slideshow's name, a JPEG folder's) is made safe, never refused: names
    /// the check would refuse (a device name, a slash, a long non-ASCII name, a leading dot) export
    /// under a safe name. Without the default being made safe, each of these is an error naming a
    /// limit the caller never passed.
    #[test]
    fn an_unsafe_default_name_exports_under_a_safe_one() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(1).map(|p| p.id).collect();
        let dir = std::env::temp_dir().join(format!("lcc-slideshow-defaults-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let req = parse_export(&json!({"format": "pdf", "dir": dir.display().to_string(), "size": 64})).unwrap();
        assert_eq!(req.name, None);
        for (default, file) in [
            ("Con", "Con_.pdf"),
            ("nul", "nul_.pdf"),
            ("a/b:c", "a_b_c.pdf"),
            (".hidden", "hidden.pdf"),
            ("  ", "Slideshow.pdf"),
            ("Trip (2024)", "Trip (2024).pdf"),
        ] {
            let job = req.prepare(&mut session, &ids, &Settings::default(), "", default).unwrap_or_else(|e| panic!("{default:?}: {e}"));
            let files = job.run(&mut |_, _| true).unwrap();
            assert_eq!(files, vec![dir.join(file).display().to_string()], "{default:?}");
            assert!(dir.join(file).is_file());
        }
        // 100 CJK characters are 300 bytes: cut to the limit, at a character, and exported
        let job = req.prepare(&mut session, &ids, &Settings::default(), "", &"日".repeat(100)).unwrap();
        let files = job.run(&mut |_, _| true).unwrap();
        let name = Path::new(&files[0]).file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        assert_eq!(name.chars().count(), crate::export::MAX_NAME_BYTES / 3);
        // a name the request asked for is not a default: it is refused when it can't be used
        let asked = parse_export(&json!({"format": "pdf", "dir": dir.display().to_string(), "name": "Con"}));
        assert!(asked.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The names a parser accepts are the names it reads: a valid request goes through the parser and
    /// the names it asked for are compared with [`EXPORT_KEYS`] / [`SLIDE_KEYS`], both ways (a key
    /// read but not listed would be refused as unknown; one listed but never read would be ignored).
    #[test]
    fn the_listed_parameters_are_the_ones_the_parsers_read() {
        let keys = |a: &Args| a.read.borrow().iter().map(|k| k.to_string()).collect::<Vec<_>>();
        let mut listed: Vec<String> = EXPORT_KEYS.iter().map(|k| k.to_string()).collect();
        listed.sort();
        for body in
            [json!({"format": "video", "dir": "/x"}), json!({"format": "video", "path": "/x/a.mp4", "codec": "h264", "ids": [1], "wait": true})]
        {
            let a = Args::new(&body);
            parse_export_args(&a).unwrap();
            assert_eq!(keys(&a), listed, "{body}");
        }
        let mut listed: Vec<String> = SLIDE_KEYS.iter().map(|k| k.to_string()).collect();
        listed.sort();
        for body in [json!({"id": 1}), json!({"title": "intro", "width": 64, "height": 64, "path": "/x.png", "template": "t", "settings": {}})] {
            let a = Args::new(&body);
            parse_slide_args(&a).unwrap();
            assert_eq!(keys(&a), listed, "{body}");
        }
        // every listed key is accepted by the public parsers, and a name next to them is not
        assert!(parse_export(&json!({"format": "pdf", "dir": "/x", "wait": false, "quality": 50, "fps": 30, "settings": {}})).is_ok());
        for k in EXPORT_KEYS {
            assert!(known_keys(&json!({ *k: 1 }), EXPORT_KEYS).is_ok(), "{k}");
        }
        assert!(known_keys(&json!({"exportKeyNobodyReads": 1}), EXPORT_KEYS).is_err());
    }

    /// Ambiguous requests, pinned: what each one means now (or that it is refused).
    #[test]
    fn ambiguous_requests_are_pinned() {
        // JPEG `path` is a folder: a file name there is refused, not made a folder named show.jpg
        assert!(err(json!({"format": "jpeg", "path": "/x/show.jpg"})).contains("is the folder"));
        assert!(err(json!({"format": "jpeg", "path": "/x/show.PDF"})).contains("is the folder"));
        assert_eq!(parse_export(&json!({"format": "jpeg", "path": "/x/show.2024"})).unwrap().name.as_deref(), Some("show.2024"));
        // size with width + height: refused, not the pair silently winning
        assert!(err(json!({"format": "pdf", "path": "/x/a.pdf", "size": 800, "width": 100, "height": 100})).contains("not both"));
        // codec / container
        assert!(err(json!({"format": "pdf", "path": "/x/a.pdf", "codec": "h264"})).contains("video exports only"));
        assert!(err(json!({"format": "jpeg", "dir": "/x", "container": "mp4"})).contains("video exports only"));
        assert!(err(json!({"format": "video", "path": "/x/a.mp4", "codec": "prores"})).contains("must end in .mov"), "codec against the extension");
        assert!(err(json!({"format": "video", "dir": "/x", "codec": "h264", "container": "mov"})).contains("different movies"));
        assert_eq!(parse_export(&json!({"format": "video", "dir": "/x", "container": "mov"})).unwrap().kind, Kind::Video(VideoFormat::ProRes));
        assert_eq!(parse_export(&json!({"format": "video", "dir": "/x", "container": "mp4"})).unwrap().kind, Kind::Video(VideoFormat::H264));
        assert_eq!(
            parse_export(&json!({"format": "video", "dir": "/x", "codec": "mp4", "container": "mp4"})).unwrap().kind,
            Kind::Video(VideoFormat::H264)
        );
        assert_eq!(parse_export(&json!({"format": "video", "dir": "/x"})).unwrap().kind, Kind::Video(VideoFormat::H264), "h264 unless said");
        // case and spaces of the format; an empty text is no text
        assert_eq!(parse_export(&json!({"format": " PDF ", "dir": "/x"})).unwrap().kind, Kind::Pdf);
        assert_eq!(parse_export(&json!({"format": "pdf", "dir": "/x", "name": ""})).unwrap().name, None);
        assert_eq!(parse_export(&json!({"format": "pdf", "dir": "/x", "template": "  "})).unwrap().template, None);
        // the sizes: `Long` keeps the slide's aspect, with a floor of 16 px on the short side
        let s = Settings::default();
        assert_eq!(Size::Long(16).pixels(&s), (16, 16));
        assert_eq!(Size::Long(8192).pixels(&s), (8192, 4608));
    }

    #[test]
    fn requests_resolve_templates_and_changes_the_same_way() {
        let templates = crate::builtin_templates();
        let base = Settings::default();
        let req =
            parse_export(&json!({"format": "pdf", "dir": "/x", "template": "caPtion AND rating", "settings": {"playback": {"slideSecs": 9.0}}}))
                .unwrap();
        let s = req.settings(&base, &templates).unwrap();
        assert!(s.overlays.rating && s.playback.slide_secs == 9.0, "template, then the changes");
        let slide = parse_slide(&json!({"template": "caption and rating", "settings": {"playback": {"slideSecs": 9.0}}})).unwrap();
        assert_eq!(slide.settings(&base, &templates).unwrap(), s, "a slide request resolves as an export does");
        let e = parse_export(&json!({"format": "pdf", "dir": "/x", "template": "Nope"})).unwrap().settings(&base, &templates).unwrap_err();
        assert!(e.contains("no template named Nope"), "{e}");
        let e = parse_export(&json!({"format": "pdf", "dir": "/x", "settings": {"playback": {"slideDuration": 3}}}))
            .unwrap()
            .settings(&base, &templates)
            .unwrap_err();
        assert!(e.contains("`playback.slideDuration`") && e.contains("slideSecs"), "{e}");
    }

    fn backdrop_png(dir: &Path) -> String {
        let mut img = Rgba8::new(8, 8);
        img.data.fill([200, 30, 30, 255]);
        let png = lcc_codecs::encode_png(&lcc_codecs::EncodeImage::rgba8(&img), &lcc_codecs::EncodeMeta::default()).unwrap();
        let f = dir.join("back.png");
        std::fs::write(&f, png).unwrap();
        f.display().to_string()
    }

    /// One `Settings`, one result for the preview and for the export: a backdrop picture that can't
    /// be read refuses both, and one that can is used by both.
    #[test]
    fn a_slide_preview_and_the_export_agree_about_the_backdrop() {
        let mut session = Session::with_demo();
        let id = session.catalog.photos().next().map(|p| p.id).unwrap();
        let dir = std::env::temp_dir().join(format!("lcc-slideshow-parity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let good = backdrop_png(&dir);
        let req = parse_export(&json!({"format": "jpeg", "dir": dir.display().to_string(), "size": 64})).unwrap();
        let mut plain = Settings::default();
        plain.layout.margins = [0.3; 4];
        let without = render_slide(&mut session, Ok(id), &plain, Size::Long(64), "").unwrap();
        for (image, ok) in
            [(good.as_str(), true), ("/nonexistent/b.png", false), ("/dev/null", false), (dir.to_str().unwrap_or("/"), false), ("", true)]
        {
            let mut s = plain.clone();
            s.backdrop.image = image.to_string();
            s.backdrop.image_opacity = 1.0;
            let shown = render_slide(&mut session, Ok(id), &s, Size::Long(64), "");
            let exported = req.prepare(&mut session, &[id], &s, "", "Show").map(|_| ());
            assert_eq!((shown.is_ok(), exported.is_ok()), (ok, ok), "{image}: {:?} {:?}", shown.as_ref().err(), exported.as_ref().err());
            if let (true, Ok(img)) = (!image.is_empty(), &shown) {
                assert_ne!(*img, without, "the picture is drawn");
            }
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// `ExportRun`: progress, the result and a stop through its flag, as the app and the headless
    /// server drive it. A stopped run writes no files and says it was stopped.
    #[test]
    fn an_export_run_records_progress_results_and_a_stop() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(3).map(|p| p.id).collect();
        let dir = std::env::temp_dir().join(format!("lcc-slideshow-run-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let req = parse_export(&json!({"format": "jpeg", "dir": dir.display().to_string(), "size": 64, "name": "Show"})).unwrap();
        let s = Settings::default();

        // stopped after the first frame
        let job = req.prepare(&mut session, &ids, &s, "", "x").unwrap();
        let cancel = Arc::new(AtomicBool::new(false));
        let run = ExportRun::new(7, Kind::Jpeg, &dir, job.len(), cancel.clone());
        assert!(run.running() && run.result().is_none());
        assert_eq!(run.json()["taskId"], 7);
        let steps = Mutex::new(Vec::new());
        let r = run.run(job, &|k, total, _| {
            steps.lock().unwrap_or_else(PoisonError::into_inner).push((k, total));
            if k == 1 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(r.as_ref().unwrap_err().contains("cancelled"), "{r:?}");
        assert_eq!(*steps.lock().unwrap_or_else(PoisonError::into_inner), [(0, 3), (1, 3)], "stopped at the second frame");
        let j = run.json();
        assert_eq!((j["running"].as_bool(), j["cancelled"].as_bool(), j["done"].as_u64()), (Some(false), Some(true), Some(1)), "{j}");
        assert!(j["error"].as_str().is_some_and(|e| e.contains("cancelled")) && j.get("result").is_none(), "{j}");
        assert!(!run.running());
        assert!(std::fs::read_dir(&dir).map(|d| d.count() == 0).unwrap_or(true), "no frames left");

        // run to its end
        let job = req.prepare(&mut session, &ids, &s, "", "x").unwrap();
        let run = ExportRun::new(8, Kind::Jpeg, &dir, job.len(), Arc::new(AtomicBool::new(false)));
        let v = run.run(job, &|_, _, _| {}).unwrap();
        assert_eq!(v["frames"], 3);
        assert_eq!(v["files"].as_array().map(Vec::len), Some(3));
        assert_eq!((v["replaced"].as_array().map(Vec::len), v["stale"].as_array().map(Vec::len)), (Some(0), Some(0)), "nothing was there");
        // again, over the files it made, from a shorter show: they are replaced, the longer set's tail is reported
        let job = req.prepare(&mut session, &ids[..2], &s, "", "x").unwrap();
        let run2 = ExportRun::new(9, Kind::Jpeg, &dir, job.len(), Arc::new(AtomicBool::new(false)));
        let again = run2.run(job, &|_, _, _| {}).unwrap();
        let names = |k: &str| -> Vec<String> {
            let files = again[k].as_array().cloned().unwrap_or_default();
            files.iter().filter_map(|f| f.as_str().and_then(|f| Path::new(f).file_name())).map(|n| n.to_string_lossy().to_string()).collect()
        };
        assert_eq!(names("replaced"), ["Show-001.jpg", "Show-002.jpg"]);
        assert_eq!(names("stale"), ["Show-003.jpg"]);
        let j = run.json();
        assert_eq!((j["running"].as_bool(), j["cancelled"].as_bool(), j["done"].as_u64()), (Some(false), Some(false), Some(3)), "{j}");
        assert_eq!(j["result"], v);
        assert_eq!(run.result(), Some(Ok(v)));
        let _ = std::fs::remove_dir_all(dir);
    }
}
