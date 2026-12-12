//! Print, Book, Slideshow and Web layouts on the engine: `lcc_layout` documents filled with
//! catalog photos, rendered with the export pipeline (so a print matches an export), and saved
//! creations (albums carrying a layout document, catalog format 7).
//!
//! Commands: `layout.templates`, `print.render` / `book.render` (headless page rendering to
//! JPEG/PNG/PDF), `creation.save`, `creation.get`, `creation.update`, `creation.list`.
//!
//! Print and Book creations store a page layout (their photos follow its cells). Slideshow and
//! Web Gallery creations store the module's settings (`Document::settings`, no pages) and keep
//! their photos as the collection's photos, as Classic's saved slideshows and web galleries do.
//!
//! Sources: own design.

use std::collections::HashMap;

use lcc_catalog::{Album, AlbumId, Creation, Op, Photo, PhotoId};
use lcc_layout::render::{PhotoSource, RenderOptions, Rendered, render_page};
use lcc_layout::tokens::PhotoInfo;
use lcc_layout::{CellKind, CreationKind, Document, Page, Size, Template, builtin_templates};
use lcc_pipeline::{OutputDepth, OutputSpace};
use lcc_raster::Rgba8;
use serde_json::{Value, json};

use crate::cmd::{CommandSpec, always, bad, cmd};
use crate::export::{ExportFormat, ExportOptions, encode_image};
use crate::media::RenderJob;
use crate::{Result, Session};

/// Most distinct photos one render prepares.
const MAX_PHOTOS: usize = 2_000;
/// Longest side a photo is rendered at for a layout.
const MAX_SIDE: usize = 12_000;

/// `PhotoInfo` (token text) from a catalog photo.
pub fn photo_info(p: &Photo) -> PhotoInfo {
    let m = &p.meta;
    PhotoInfo {
        filename: p.file_name.clone(),
        folder: String::new(),
        date: p.captured.clone().unwrap_or_default(),
        title: m.title.clone(),
        caption: m.caption.clone(),
        headline: String::new(),
        creator: m.creator.clone(),
        copyright: m.copyright.clone(),
        camera: m.camera.clone(),
        lens: m.lens.clone(),
        iso: m.iso,
        shutter: parse_shutter(&m.shutter),
        aperture: m.aperture.map(f64::from),
        focal: m.focal_mm.map(f64::from),
        rating: Some(p.rating).filter(|r| *r > 0),
        keywords: m.keywords.clone(),
        dimensions: Some((p.width, p.height)).filter(|(w, h)| *w > 0 && *h > 0),
        ..PhotoInfo::default()
    }
}

/// `1/250`, `1/250 s`, `0.5`, `2"` → seconds.
pub fn parse_shutter(s: &str) -> Option<f64> {
    let s = s.trim().trim_end_matches('s').trim_end_matches('"').trim();
    let v = match s.split_once('/') {
        Some((a, b)) => a.trim().parse::<f64>().ok()? / b.trim().parse::<f64>().ok()?,
        None => s.parse::<f64>().ok()?,
    };
    (v.is_finite() && v > 0.0).then_some(v)
}

/// Photos rendered ahead (the session isn't borrowed while pages are drawn).
pub struct PreparedPhotos {
    images: HashMap<String, Rgba8>,
    infos: HashMap<String, PhotoInfo>,
    /// 16-bit renders (16-bit print output).
    deep: HashMap<String, lcc_layout::render::Rgb16>,
}

impl PreparedPhotos {
    /// Print sharpening: an output unsharp mask on every photo, rendered at its printed size.
    pub fn sharpen_for_print(&mut self, level: lcc_print::PrintSharpening, media: lcc_print::PrintMedia) {
        use crate::export::{SharpenAmount, SharpenFor};
        let amount = match level {
            lcc_print::PrintSharpening::Off => return,
            lcc_print::PrintSharpening::Low => SharpenAmount::Low,
            lcc_print::PrintSharpening::Standard => SharpenAmount::Standard,
            lcc_print::PrintSharpening::High => SharpenAmount::High,
        };
        let target = match media {
            lcc_print::PrintMedia::Glossy => SharpenFor::Glossy,
            lcc_print::PrintMedia::Matte => SharpenFor::Matte,
        };
        for img in self.images.values_mut() {
            crate::export::output_sharpen(img, lcc_pipeline::OutputSpace::Srgb, target, amount);
        }
        for d in self.deep.values_mut() {
            let mut img = lcc_pipeline::DeepImage {
                width: d.width,
                height: d.height,
                space: OutputSpace::Srgb,
                samples: lcc_pipeline::DeepSamples::U16(std::mem::take(&mut d.data)),
            };
            crate::export::output_sharpen_deep(&mut img, target, amount);
            if let lcc_pipeline::DeepSamples::U16(v) = img.samples {
                d.data = v;
            }
        }
    }

    /// Print Adjustment and the printer profile (Print Job ▸ Color Management) on every photo.
    pub fn apply_print_color(&mut self, job: &lcc_print::color::ColorJob) {
        for img in self.images.values_mut() {
            job.apply8(img);
        }
        for d in self.deep.values_mut() {
            job.apply16(d);
        }
    }
}

impl PhotoSource for PreparedPhotos {
    fn image(&self, photo: &str, _long_side: usize) -> std::result::Result<Rgba8, String> {
        self.images.get(photo).cloned().ok_or_else(|| format!("photo {photo} was not prepared"))
    }
    fn info(&self, photo: &str) -> PhotoInfo {
        self.infos.get(photo).cloned().unwrap_or_default()
    }
    fn image16(&self, photo: &str) -> Option<lcc_layout::render::Rgb16> {
        self.deep.get(photo).cloned()
    }
}

/// The longest side each photo `doc` places is rendered at: the largest a cell needs at `dpi`.
fn photo_sides(doc: &Document, dpi: f32) -> HashMap<String, usize> {
    let k = dpi / lcc_layout::PT_PER_INCH;
    let mut sizes: HashMap<String, usize> = HashMap::new();
    for page in &doc.pages {
        for c in &page.cells {
            if let CellKind::Photo(p) = &c.kind
                && let Some(id) = &p.photo
            {
                let zoom = if p.zoom.is_finite() { p.zoom.clamp(1.0, 20.0) } else { 1.0 };
                let side = ((c.rect.w.max(c.rect.h) * k * zoom).ceil().max(16.0) as usize).min(MAX_SIDE);
                let e = sizes.entry(id.clone()).or_insert(0);
                *e = (*e).max(side);
            }
        }
    }
    sizes
}

/// Render jobs for every photo `doc` places, each at the largest size a cell needs at `dpi`.
pub fn prepare_jobs(
    s: &mut Session,
    doc: &Document,
    dpi: f32,
) -> std::result::Result<(Vec<(String, RenderJob)>, HashMap<String, PhotoInfo>), String> {
    prepare_jobs_depth(s, doc, dpi, OutputDepth::U8)
}

/// [`prepare_jobs`] at `depth` ([`OutputDepth::U16`] keeps a 16-bit render of each photo too).
pub fn prepare_jobs_depth(
    s: &mut Session,
    doc: &Document,
    dpi: f32,
    depth: OutputDepth,
) -> std::result::Result<(Vec<(String, RenderJob)>, HashMap<String, PhotoInfo>), String> {
    let sizes = photo_sides(doc, dpi);
    if sizes.len() > MAX_PHOTOS {
        return Err(format!("a layout renders at most {MAX_PHOTOS} photos"));
    }
    let mut jobs = Vec::with_capacity(sizes.len());
    let mut infos = HashMap::new();
    for (key, side) in sizes {
        let id = PhotoId(key.parse::<u64>().map_err(|_| format!("{key:?} is not a photo id"))?);
        let photo = s.catalog.photo(id).ok_or_else(|| format!("no photo {key}"))?;
        infos.insert(key.clone(), photo_info(photo));
        jobs.push((key, s.export_job(id, side, side, OutputSpace::Srgb, depth)?));
    }
    Ok((jobs, infos))
}

/// What [`run_jobs_until`] returns once stopped.
pub const RENDERS_STOPPED: &str = "cancelled before every photo was rendered";

/// Runs the jobs from [`prepare_jobs`].
pub fn run_jobs(jobs: Vec<(String, RenderJob)>, infos: HashMap<String, PhotoInfo>) -> std::result::Result<PreparedPhotos, String> {
    run_jobs_until(jobs, infos, &|| false)
}

/// [`run_jobs`] that stops between its batches of renders once `stopped()` says so (a print's
/// row cancelled), with [`RENDERS_STOPPED`].
pub fn run_jobs_until(
    jobs: Vec<(String, RenderJob)>,
    infos: HashMap<String, PhotoInfo>,
    stopped: &(dyn Fn() -> bool + Sync),
) -> std::result::Result<PreparedPhotos, String> {
    run_jobs_counted(jobs, infos, &|_| !stopped())
}

/// [`run_jobs`] that calls `go(done)` with the photos rendered so far before each batch of
/// renders and once at the end; a `false` stops it with [`RENDERS_STOPPED`].
pub fn run_jobs_counted(
    jobs: Vec<(String, RenderJob)>,
    infos: HashMap<String, PhotoInfo>,
    go: &(dyn Fn(usize) -> bool + Sync),
) -> std::result::Result<PreparedPhotos, String> {
    let stopped = |done: usize| !go(done);
    // a few renders at once (P6.1: a contact sheet's 20 photos one by one took 8 s)
    #[cfg(not(target_arch = "wasm32"))]
    let width = crate::cmd::publish::render_width();
    #[cfg(target_arch = "wasm32")]
    let width = 1;
    let mut images = HashMap::with_capacity(jobs.len());
    let mut deep = HashMap::new();
    let mut jobs = jobs.into_iter().peekable();
    type Done = std::result::Result<(Rgba8, Option<lcc_pipeline::DeepImage>), String>;
    let run = |j: RenderJob| -> Done { j.run().rendered.map(|r| (r.image, r.deep)) };
    while jobs.peek().is_some() {
        if stopped(images.len()) {
            return Err(RENDERS_STOPPED.into());
        }
        let batch: Vec<(String, RenderJob)> = jobs.by_ref().take(width).collect();
        let done: Vec<(String, Done)> = if batch.len() <= 1 || cfg!(target_arch = "wasm32") {
            batch.into_iter().map(|(k, j)| (k, run(j))).collect()
        } else {
            std::thread::scope(|scope| {
                let handles: Vec<_> = batch.into_iter().map(|(k, j)| (k, scope.spawn(move || run(j)))).collect();
                handles.into_iter().map(|(k, h)| (k, h.join().unwrap_or_else(|_| Err("the render stopped unexpectedly".to_string())))).collect()
            })
        };
        for (key, image) in done {
            let (image, d) = image?;
            if let Some(d) = d
                && let lcc_pipeline::DeepSamples::U16(data) = d.samples
            {
                let rgb = lcc_layout::render::Rgb16 { width: d.width, height: d.height, data };
                if rgb.is_valid() {
                    deep.insert(key.clone(), rgb);
                }
            }
            images.insert(key, image);
        }
    }
    if stopped(images.len()) {
        return Err(RENDERS_STOPPED.into());
    }
    Ok(PreparedPhotos { images, infos, deep })
}

/// Renders every page of `doc` with catalog photos.
pub fn render_document(s: &mut Session, doc: &Document, opt: &RenderOptions) -> std::result::Result<Vec<Rendered>, String> {
    doc.validate().map_err(|e| e.to_string())?;
    let (jobs, infos) = prepare_jobs(s, doc, opt.dpi)?;
    let photos = run_jobs(jobs, infos)?;
    let n = doc.pages.len();
    let text = lcc_print::text::ShapedText::new();
    doc.pages
        .iter()
        .enumerate()
        .map(|(i, p)| render_page(&doc.page, p, &photos, &text, &RenderOptions { page: i + 1, pages: n, ..*opt }).map_err(|e| e.to_string()))
        .collect()
}

/// The catalog name of a creation kind (`Creation::kind`).
pub fn kind_name(k: CreationKind) -> &'static str {
    match k {
        CreationKind::Print => "print",
        CreationKind::Book => "book",
        CreationKind::Slideshow => "slideshow",
        CreationKind::Web => "web",
    }
}

fn find_template(name: &str) -> Option<Template> {
    builtin_templates().into_iter().find(|t| t.name.eq_ignore_ascii_case(name))
}

/// The document a call describes: `document` (layout JSON object), or `template` (a built-in's
/// name) filled with the call's photos (`ids`, else the selection).
fn document_from(s: &Session, c: &str, p: &Value, kind: Option<CreationKind>) -> Result<Document> {
    let doc = if let Some(d) = p.get("document") {
        let text = serde_json::to_string(d).map_err(|e| bad(c, e.to_string()))?;
        Document::from_json(&text).map_err(|e| bad(c, e.to_string()))?
    } else {
        let name = p.get("template").and_then(Value::as_str).ok_or_else(|| bad(c, "give a `template` name or a `document`"))?;
        let t = find_template(name).ok_or_else(|| bad(c, format!("no template named {name:?} (see layout.templates)")))?;
        let ids: Vec<String> = s.targets(p)?.into_iter().map(|id| id.0.to_string()).collect();
        let repeat = p.get("repeatOne").and_then(Value::as_bool).unwrap_or(false);
        t.instantiate(&ids, repeat).map_err(|e| bad(c, e.to_string()))?
    };
    if let Some(k) = kind
        && doc.kind != k
    {
        return Err(bad(c, format!("this is a {} layout, not a {}", kind_name(doc.kind), kind_name(k))));
    }
    Ok(doc)
}

fn templates(_: &mut Session, p: &Value) -> Result<Value> {
    let kind = p.get("kind").and_then(Value::as_str);
    let list: Vec<Value> = builtin_templates()
        .into_iter()
        .filter(|t| kind.is_none_or(|k| kind_name(t.document.kind) == k))
        .map(|t| {
            let slots: usize = t.document.pages.iter().map(|p| p.photo_cells().count()).sum();
            json!({"name": t.name, "kind": kind_name(t.document.kind), "builtin": t.builtin, "pages": t.document.pages.len(), "photoCells": slots, "page": {"w": t.document.page.size.w, "h": t.document.page.size.h}})
        })
        .collect();
    Ok(json!({"templates": list}))
}

fn render_cmd(s: &mut Session, p: &Value, c: &str, kind: CreationKind) -> Result<Value> {
    let doc = document_from(s, c, p, Some(kind))?;
    let path = p.get("path").and_then(Value::as_str).filter(|v| !v.trim().is_empty()).ok_or_else(|| bad(c, "missing path"))?;
    let dpi = p.get("dpi").and_then(Value::as_f64).unwrap_or(150.0) as f32;
    let opt = RenderOptions {
        dpi,
        include_bleed: p.get("bleed").and_then(Value::as_bool).unwrap_or(false),
        show_guides: p.get("guides").and_then(Value::as_bool).unwrap_or(false),
        ..RenderOptions::default()
    };
    if path.to_ascii_lowercase().ends_with(".pdf") {
        // vector PDF: photos at `dpi`, shaped text with embedded fonts, optional crop marks
        s.check_write_target(path).map_err(|e| bad(c, e))?;
        let mut settings = lcc_print::PrintSettings::default();
        settings.job.dpi = dpi.clamp(36.0, 1200.0);
        settings.options.crop_marks = p.get("cropMarks").and_then(Value::as_bool).unwrap_or(false);
        let (jobs, infos) = prepare_jobs(s, &doc, settings.job.dpi).map_err(|e| bad(c, e))?;
        let photos = run_jobs(jobs, infos).map_err(|e| bad(c, e))?;
        let out = lcc_print::output::to_pdf(&doc, &settings, &photos, &lcc_print::text::ShapedText::new(), &Default::default(), &mut |_, _| true)
            .map_err(|e| bad(c, e.to_string()))?;
        let bytes = out.files.into_iter().next().unwrap_or_default();
        crate::export::write_file(path, &bytes).map_err(|e| bad(c, e))?;
        return Ok(json!({"pages": [{"path": path, "pages": out.pages, "bytes": bytes.len()}], "warnings": out.warnings}));
    }
    let format = if path.to_ascii_lowercase().ends_with(".png") { ExportFormat::Png } else { ExportFormat::Jpeg };
    let pages = render_document(s, &doc, &opt).map_err(|e| bad(c, e))?;
    let mut written = Vec::new();
    let mut warnings = Vec::new();
    for (i, page) in pages.iter().enumerate() {
        let target = if pages.len() == 1 {
            path.to_string()
        } else {
            match path.rfind('.') {
                Some(dot) => format!("{}-{:03}{}", path.get(..dot).unwrap_or(path), i + 1, path.get(dot..).unwrap_or("")),
                None => format!("{path}-{:03}", i + 1),
            }
        };
        s.check_write_target(&target).map_err(|e| bad(c, e))?;
        let bytes = encode_image(&page.image, &ExportOptions { format, quality: 92, ..Default::default() }).map_err(|e| bad(c, e))?;
        crate::export::write_file(&target, &bytes).map_err(|e| bad(c, e))?;
        warnings.extend(page.warnings.iter().cloned());
        written.push(json!({"path": target, "width": page.image.width, "height": page.image.height}));
    }
    Ok(json!({"pages": written, "warnings": warnings}))
}

fn creation_kind(c: &str, p: &Value) -> Result<CreationKind> {
    match p.get("kind").and_then(Value::as_str).unwrap_or("print") {
        "print" => Ok(CreationKind::Print),
        "book" => Ok(CreationKind::Book),
        "slideshow" => Ok(CreationKind::Slideshow),
        "web" => Ok(CreationKind::Web),
        k => Err(bad(c, format!("unknown kind {k:?} (print, book, slideshow or web)"))),
    }
}

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "creation.save";
    let kind = creation_kind(c, p)?;
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(c, "missing name"))?;
    if settings_kind(kind) && p.get("document").is_none() && p.get("template").is_none() {
        let settings = p.get("settings").cloned().unwrap_or_else(|| json!({}));
        let photos = s.targets(p)?.into_iter().filter(|i| s.catalog.photo(*i).is_some()).collect();
        let id = save_settings(s, kind, name, settings, photos)?;
        return Ok(json!({"id": id.0, "kind": kind_name(kind), "pages": 0}));
    }
    let doc = document_from(s, c, p, Some(kind))?;
    let mut photos: Vec<PhotoId> = Vec::new();
    for key in doc.photos() {
        let id = PhotoId(key.parse::<u64>().map_err(|_| bad(c, format!("{key:?} is not a photo id")))?);
        if s.catalog.photo(id).is_none() {
            return Err(bad(c, format!("no photo {key}")));
        }
        if !photos.contains(&id) {
            photos.push(id);
        }
    }
    let document = doc.to_json().map_err(|e| bad(c, e.to_string()))?;
    let id = s.catalog.alloc_album_id();
    let album = Album { photos, creation: Some(Creation { kind: kind_name(kind).into(), document }), ..Album::new(id, name) };
    s.commit(&format!("Save {}", kind.label()), Op::AddAlbum { album })?;
    Ok(json!({"id": id.0, "kind": kind_name(kind), "pages": doc.pages.len()}))
}

fn album_id(c: &str, p: &Value) -> Result<AlbumId> {
    p.get("id").and_then(Value::as_u64).map(AlbumId).ok_or_else(|| bad(c, "missing id"))
}

fn get(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "creation.get";
    let id = album_id(c, p)?;
    let a = s.catalog.album(id).ok_or_else(|| bad(c, "no such collection"))?;
    let cr = a.creation.as_ref().ok_or_else(|| bad(c, "not a saved creation"))?;
    let doc: Value = serde_json::from_str(&cr.document).map_err(|e| bad(c, format!("the stored layout is damaged: {e}")))?;
    // in the collection's Custom Order (the order photos were added until one is set)
    let photos: Vec<u64> = s.catalog.album_photo_order(id).iter().map(|p| p.0).collect();
    Ok(json!({"id": id.0, "name": a.name, "kind": cr.kind, "document": doc, "photos": photos}))
}

fn update(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "creation.update";
    let id = album_id(c, p)?;
    let kind = {
        let a = s.catalog.album(id).ok_or_else(|| bad(c, "no such collection"))?;
        let cr = a.creation.as_ref().ok_or_else(|| bad(c, "not a saved creation"))?;
        creation_kind(c, &json!({"kind": cr.kind}))?
    };
    if p.get("document").is_none() && settings_kind(kind) {
        let settings = p.get("settings").cloned().ok_or_else(|| bad(c, "missing document or settings"))?;
        let photos = ids_param(s, p);
        update_settings(s, id, kind, settings, photos)?;
        return Ok(json!({"id": id.0, "pages": 0}));
    }
    let d = p.get("document").ok_or_else(|| bad(c, "missing document"))?;
    let doc = Document::from_json(&serde_json::to_string(d).map_err(|e| bad(c, e.to_string()))?).map_err(|e| bad(c, e.to_string()))?;
    if doc.kind != kind {
        return Err(bad(c, "the document's kind differs from the creation's"));
    }
    if doc.pages.is_empty() && settings_kind(kind) {
        // a settings creation given as a whole document: the photos stay unless `ids` are given
        let settings = doc.settings.clone().unwrap_or_else(|| json!({}));
        let photos = ids_param(s, p);
        update_settings(s, id, kind, settings, photos)?;
        return Ok(json!({"id": id.0, "pages": 0}));
    }
    let mut photos: Vec<PhotoId> = Vec::new();
    for key in doc.photos() {
        let pid = PhotoId(key.parse::<u64>().map_err(|_| bad(c, format!("{key:?} is not a photo id")))?);
        if !photos.contains(&pid) && s.catalog.photo(pid).is_some() {
            photos.push(pid);
        }
    }
    let document = doc.to_json().map_err(|e| bad(c, e.to_string()))?;
    let ops =
        vec![Op::SetAlbumCreation { id, creation: Some(Creation { kind: kind_name(kind).into(), document }) }, Op::SetAlbumPhotos { id, photos }];
    s.commit(&format!("Edit {}", kind.label()), Op::Batch { ops })?;
    Ok(json!({"id": id.0, "pages": doc.pages.len()}))
}

/// Kinds whose creations store module settings rather than a page layout.
pub fn settings_kind(k: CreationKind) -> bool {
    matches!(k, CreationKind::Slideshow | CreationKind::Web)
}

/// The kind a catalog `Creation::kind` names.
pub fn kind_of(name: &str) -> Option<CreationKind> {
    match name {
        "print" => Some(CreationKind::Print),
        "book" => Some(CreationKind::Book),
        "slideshow" => Some(CreationKind::Slideshow),
        "web" => Some(CreationKind::Web),
        _ => None,
    }
}

fn settings_document(kind: CreationKind, settings: Value) -> Result<String> {
    let mut d = Document::new(kind, Page::new(Size { w: 960.0, h: 540.0 }));
    d.settings = Some(settings);
    d.to_json().map_err(|e| bad("creation.save", e.to_string()))
}

/// A saved creation, as listed by [`creations_of`].
#[derive(Clone, Debug)]
pub struct SavedCreation {
    pub id: AlbumId,
    pub name: String,
    pub kind: CreationKind,
    /// The module settings of a slideshow / web creation (`null` when missing or damaged).
    pub settings: Value,
    pub photos: Vec<PhotoId>,
}

/// Every saved creation (of `kind`, when given), in catalog order.
pub fn creations_of(s: &Session, kind: Option<CreationKind>) -> Vec<SavedCreation> {
    s.catalog
        .albums()
        .filter_map(|a| {
            let cr = a.creation.as_ref()?;
            let k = kind_of(&cr.kind)?;
            if kind.is_some_and(|want| want != k) {
                return None;
            }
            let settings = serde_json::from_str::<Value>(&cr.document).ok().and_then(|d| d.get("settings").cloned()).unwrap_or(Value::Null);
            Some(SavedCreation { id: a.id, name: a.name.clone(), kind: k, settings, photos: s.catalog.album_photo_order(a.id) })
        })
        .collect()
}

/// The saved creation of `kind` named `name` (case-insensitive), if any.
pub fn find_creation(s: &Session, kind: CreationKind, name: &str) -> Option<SavedCreation> {
    let name = name.trim();
    creations_of(s, Some(kind)).into_iter().find(|c| c.name.eq_ignore_ascii_case(name))
}

/// Saves a slideshow / web creation: a new collection holding `photos` and the settings.
pub fn save_settings(s: &mut Session, kind: CreationKind, name: &str, settings: Value, photos: Vec<PhotoId>) -> Result<AlbumId> {
    let document = settings_document(kind, settings)?;
    let id = s.catalog.alloc_album_id();
    let album = Album { photos, creation: Some(Creation { kind: kind_name(kind).into(), document }), ..Album::new(id, name.trim()) };
    s.commit(&format!("Save {}", kind.label()), Op::AddAlbum { album })?;
    Ok(id)
}

/// Replaces a slideshow / web creation's settings (and its photos, when given).
pub fn update_settings(s: &mut Session, id: AlbumId, kind: CreationKind, settings: Value, photos: Option<Vec<PhotoId>>) -> Result<()> {
    let document = settings_document(kind, settings)?;
    let mut ops = vec![Op::SetAlbumCreation { id, creation: Some(Creation { kind: kind_name(kind).into(), document }) }];
    if let Some(photos) = photos {
        ops.push(Op::SetAlbumPhotos { id, photos });
    }
    s.commit(&format!("Edit {}", kind.label()), Op::Batch { ops })
}

/// The `ids` a call gives (photos not in the catalog dropped); `None` without `ids`.
fn ids_param(s: &Session, p: &Value) -> Option<Vec<PhotoId>> {
    let a = p.get("ids")?.as_array()?;
    Some(a.iter().filter_map(Value::as_u64).map(PhotoId).filter(|i| s.catalog.photo(*i).is_some()).collect())
}

fn list(s: &mut Session, p: &Value) -> Result<Value> {
    let kind = match p.get("kind").and_then(Value::as_str) {
        Some(k) => Some(kind_of(k).ok_or_else(|| bad("creation.list", format!("unknown kind {k:?} (print, book, slideshow or web)")))?),
        None => None,
    };
    let v: Vec<Value> = creations_of(s, kind)
        .into_iter()
        .map(|c| json!({"id": c.id.0, "name": c.name, "kind": kind_name(c.kind), "photos": c.photos.len()}))
        .collect();
    Ok(json!({"creations": v}))
}

// ---- export.contactSheet ----------------------------------------------------------------------

/// Most photos and pages in one `export.contactSheet`.
pub const CONTACT_SHEET_MAX_PHOTOS: usize = 1_000;
pub const CONTACT_SHEET_MAX_PAGES: usize = 100;
/// The least memory the renders of one contact sheet may take, on any machine.
const CONTACT_SHEET_MIN_RENDER_BYTES: u64 = 512 << 20;
/// What they may take when the platform says nothing about its memory.
const CONTACT_SHEET_UNKNOWN_RENDER_BYTES: u64 = 2 << 30;
/// The setting (an environment variable, `<PREFIX>_CONTACT_SHEET_MEMORY`, in GiB) that sets the memory the renders
/// of a contact sheet may take, above or below [`contact_sheet_render_budget`]'s choice.
pub const CONTACT_SHEET_MEMORY_ENV: &str = "CONTACT_SHEET_MEMORY";

/// The memory the renders of one contact sheet may take (bytes): every distinct photo is kept as an 8-bit RGBA image
/// until the PDF is written, and is counted at its largest possible size (the longest side squared, four bytes a
/// pixel; a 3:2 photo really takes two thirds of that). Half of what is free now (`free_memory`), or a quarter of the
/// machine (`total_memory`) when that isn't known, and never less than [`CONTACT_SHEET_MIN_RENDER_BYTES`], so a fixed
/// figure does not refuse sheets a large machine handles or exhaust a small one. `override_gib` (from
/// [`CONTACT_SHEET_MEMORY_ENV`]) replaces it. The size of the PDF written is not limited: it is made from these
/// renders, so it is bounded by them.
pub(crate) fn contact_sheet_render_budget(total_memory: Option<u64>, free_memory: Option<u64>, override_gib: Option<f64>) -> u64 {
    if let Some(gib) = override_gib.filter(|g| g.is_finite() && *g > 0.0) {
        // saturating float to int: a huge figure is "all of it"
        return (gib * f64::from(1u32 << 30)) as u64;
    }
    let bytes = match (free_memory, total_memory) {
        (Some(free), _) => free / 2,
        (None, Some(total)) => total / 4,
        (None, None) => CONTACT_SHEET_UNKNOWN_RENDER_BYTES,
    };
    bytes.max(CONTACT_SHEET_MIN_RENDER_BYTES)
}

/// [`contact_sheet_render_budget`] on this machine, now, with the [`CONTACT_SHEET_MEMORY_ENV`] override.
fn contact_sheet_render_budget_here() -> u64 {
    let total = crate::memory::total_ram().map(|m| m as u64);
    let override_gib = lcc_brand::env(CONTACT_SHEET_MEMORY_ENV).and_then(|v| v.trim().parse::<f64>().ok());
    contact_sheet_render_budget(total, lcc_sysmem::available(), override_gib)
}

/// The memory limit of one contact sheet. [`prepare_contact_sheet`] works it out for this machine; tests give
/// smaller ones to reach the refusal without rendering gigabytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactSheetLimits {
    /// Most bytes the renders may take, as [`check_render_budget`] counts them.
    pub render_bytes: u64,
}

impl ContactSheetLimits {
    /// The limit on this machine now.
    pub fn here() -> Self {
        Self { render_bytes: contact_sheet_render_budget_here() }
    }
}
/// Resolution the contact sheet's photos are placed at.
const CONTACT_SHEET_DPI: f32 = 150.0;
/// What `export.contactSheet` takes besides its settings.
const CONTACT_SHEET_TARGETS: [&str; 3] = ["path", "ids", "id"];

/// `export.contactSheet`'s settings. The sheet is the Print module's Single Image / Contact Sheet
/// layout ([`lcc_print::PrintSettings`]) on the given paper: photos fitted in a grid of
/// `columns` × `rows` cells with 9 pt gutters inside 0.5 in margins, file names under them,
/// written as a vector PDF like `print.render` and the module's Print to File.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct ContactSheetOptions {
    /// A Print module paper ([`lcc_print::job::PAPERS`] key or customary name).
    pub paper: String,
    pub landscape: bool,
    /// 1 to 8.
    pub columns: usize,
    /// 1 to 10.
    pub rows: usize,
    /// The file name under each photo.
    pub captions: bool,
}

impl Default for ContactSheetOptions {
    fn default() -> Self {
        Self { paper: "a4".into(), landscape: false, columns: 3, rows: 4, captions: true }
    }
}

impl ContactSheetOptions {
    /// The settings in `p` (an `export.contactSheet` call: its `path`, `ids` and `id` are skipped).
    pub fn parse(p: &Value) -> std::result::Result<Self, String> {
        let mut o = p.as_object().cloned().ok_or("params must be an object")?;
        for k in CONTACT_SHEET_TARGETS {
            o.remove(k);
        }
        let opt: Self = serde_json::from_value(Value::Object(o)).map_err(|e| {
            format!("{e} (a contact sheet takes path, ids, paper, landscape, columns, rows and captions; for anything else lay the sheet out in the Print module)")
        })?;
        opt.settings()?;
        Ok(opt)
    }

    /// The print these settings describe.
    pub fn settings(&self) -> std::result::Result<lcc_print::PrintSettings, String> {
        if !(1..=8).contains(&self.columns) || !(1..=10).contains(&self.rows) {
            return Err("columns must be 1–8 and rows 1–10".into());
        }
        let paper = lcc_print::job::paper(&self.paper).ok_or_else(|| {
            let known: Vec<&str> = lcc_print::job::PAPERS.iter().map(|p| p.key).collect();
            format!("unknown paper {:?} (one of {})", self.paper, known.join(", "))
        })?;
        let mut s = lcc_print::PrintSettings::default();
        s.set_paper(paper.size, self.landscape);
        // grid sizes are bounded above, so these conversions can't fail
        let (rows, cols) = (u32::try_from(self.rows).unwrap_or(1), u32::try_from(self.columns).unwrap_or(1));
        s.layout = lcc_print::LayoutStyle::SingleImage { grid: lcc_layout::grid::Grid::new(rows, cols).with_gutter(9.0) };
        s.image.rotate_to_fit = false;
        s.options.photo_info = self.captions.then(|| "{Filename}".to_string());
        s.job.dpi = CONTACT_SHEET_DPI;
        s.validate().map_err(|e| e.to_string())?;
        Ok(s)
    }
}

/// An error when rendering `sides` (see `photo_sides`) would hold more than `cap` bytes.
fn check_render_budget(sides: &HashMap<String, usize>, cap: u64) -> std::result::Result<(), String> {
    let bytes = sides.values().fold(0u64, |sum, s| sum.saturating_add((*s as u64).saturating_mul(*s as u64).saturating_mul(4)));
    if bytes > cap {
        return Err(format!(
            "this contact sheet needs about {} MB of renders (the limit on this computer is {} MB): select fewer photos or use a bigger grid, \
             close other apps, or set {}=<GiB> to allow more",
            bytes >> 20,
            cap >> 20,
            lcc_brand::env_var(CONTACT_SHEET_MEMORY_ENV)
        ));
    }
    Ok(())
}

/// A contact sheet ready to render off the session (see [`prepare_contact_sheet`]).
pub struct ContactSheetWork {
    doc: Document,
    settings: lcc_print::PrintSettings,
    jobs: Vec<(String, RenderJob)>,
    infos: HashMap<String, PhotoInfo>,
    photos: usize,
}

/// A finished contact sheet PDF.
pub struct ContactSheetPdf {
    pub bytes: Vec<u8>,
    pub pages: usize,
    pub photos: usize,
    /// What went wrong without stopping the sheet: a photo that couldn't be added to the PDF is a
    /// grey slot. (A photo that can't be rendered stops the sheet with an error instead.)
    pub warnings: Vec<String>,
}

impl ContactSheetPdf {
    /// The `export.contactSheet` reply for the sheet written to `path`: the one place its keys
    /// are named (the command and the in-app export both send it).
    pub fn reply(&self, path: &str) -> Value {
        json!({"path": path, "pages": self.pages, "photos": self.photos, "bytes": self.bytes.len(), "warnings": self.warnings})
    }
}

/// The contact sheet an `export.contactSheet` call asks for: settings checked, photos (`ids`, else
/// the selection) laid out and their renders prepared with the current edits.
pub fn prepare_contact_sheet(s: &mut Session, p: &Value) -> std::result::Result<ContactSheetWork, String> {
    prepare_contact_sheet_within(s, p, ContactSheetLimits::here())
}

/// [`prepare_contact_sheet`] under `limits`.
fn prepare_contact_sheet_within(s: &mut Session, p: &Value, limits: ContactSheetLimits) -> std::result::Result<ContactSheetWork, String> {
    let options = ContactSheetOptions::parse(p)?;
    // the sheet is a PDF whatever the path says: a script still asking for the old `.jpg` is told.
    // The path is not trimmed: the file is written under the path as given.
    if let Some(path) = p.get("path").and_then(Value::as_str)
        && !path.to_ascii_lowercase().ends_with(".pdf")
    {
        return Err("a contact sheet is a PDF: give a path ending in .pdf".into());
    }
    if let Some(ids) = p.get("ids") {
        let a = ids.as_array().ok_or("ids must be an array of photo ids")?;
        if let Some(e) = crate::bad_ids_entry(a) {
            return Err(e);
        }
    }
    if p.get("id").is_some_and(|v| v.as_u64().is_none()) {
        return Err("id must be a photo id".into());
    }
    let ids = s.targets(p).map_err(|e| e.to_string())?;
    if ids.is_empty() || ids.len() > CONTACT_SHEET_MAX_PHOTOS {
        return Err(format!("select between 1 and {CONTACT_SHEET_MAX_PHOTOS} photos"));
    }
    if ids.len().div_ceil(options.columns.saturating_mul(options.rows).max(1)) > CONTACT_SHEET_MAX_PAGES {
        return Err(format!("contact sheets are limited to {CONTACT_SHEET_MAX_PAGES} pages; increase the grid size or select fewer photos"));
    }
    let settings = options.settings()?;
    let keys: Vec<String> = ids.iter().map(|i| i.0.to_string()).collect();
    let doc = settings.build(&keys).map_err(|e| e.to_string())?;
    check_render_budget(&photo_sides(&doc, settings.job.dpi), limits.render_bytes)?;
    let (jobs, infos) = prepare_jobs(s, &doc, settings.job.dpi)?;
    Ok(ContactSheetWork { doc, settings, jobs, infos, photos: ids.len() })
}

impl ContactSheetWork {
    /// Distinct photos to render.
    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// Renders the photos and writes the PDF. `go(done)` is asked before each batch of renders
    /// (photos done so far) and before each page (`done` = [`Self::len`]); a `false` stops the run
    /// with an error and no document.
    pub fn run(self, go: &(dyn Fn(usize) -> bool + Sync)) -> std::result::Result<ContactSheetPdf, String> {
        let total = self.jobs.len();
        let photos =
            run_jobs_counted(self.jobs, self.infos, go).map_err(|e| if e == RENDERS_STOPPED { "Contact sheet cancelled".to_string() } else { e })?;
        let text = lcc_print::text::ShapedText::new();
        let mut opt = lcc_print::output::PdfOptions::default();
        opt.metadata.title = Some("Contact Sheet".into());
        opt.metadata.creator = Some(lcc_brand::DISPLAY_NAME.to_string());
        let out = lcc_print::output::to_pdf(&self.doc, &self.settings, &photos, &text, &opt, &mut |_, _| go(total)).map_err(|e| match e {
            lcc_print::PrintError::Cancelled => "Contact sheet cancelled".to_string(),
            e => e.to_string(),
        })?;
        for w in &out.warnings {
            log::warn!("contact sheet: {w}");
        }
        let bytes = out.files.into_iter().next().ok_or("the contact sheet PDF was not written")?;
        Ok(ContactSheetPdf { bytes, pages: out.pages, photos: self.photos, warnings: out.warnings })
    }

    /// [`Self::run`] on the calling thread with one activity row (✕, `activity.cancel`) counting
    /// the photos rendered; a cancelled sheet is an error and no document. The row ends with the run.
    pub fn run_with_row(self, activity: &crate::activity::Activity) -> std::result::Result<ContactSheetPdf, String> {
        self.run_with_row_observed(activity, &|_| {})
    }

    /// [`Self::run_with_row`] that calls `observe(done)` from the run each time it is asked
    /// whether to go on, before the row's cancel flag is read (a test cancels the row from
    /// there, at a fixed point of the run).
    fn run_with_row_observed(
        self,
        activity: &crate::activity::Activity,
        observe: &(dyn Fn(usize) + Sync),
    ) -> std::result::Result<ContactSheetPdf, String> {
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let row = activity.start("export", "Exporting contact sheet", crate::activity::Cancel::Flag(cancel.clone()));
        let total = self.len() as u64;
        row.progress(0, total);
        self.run(&|done| {
            observe(done);
            row.progress(done as u64, total);
            !cancel.load(std::sync::atomic::Ordering::Relaxed)
        })
    }
}

/// `export.contactSheet`: [`prepare_contact_sheet`], rendered here with a row, written to `path`.
pub fn contact_sheet_cmd(s: &mut Session, p: &Value) -> Result<Value> {
    const ID: &str = "export.contactSheet";
    let path = p.get("path").and_then(Value::as_str).filter(|v| !v.trim().is_empty()).ok_or_else(|| bad(ID, "missing path"))?;
    s.check_write_target(path).map_err(|e| bad(ID, e))?;
    crate::export::ensure_none_running(&s.activity).map_err(|e| bad(ID, e))?;
    let doc = prepare_contact_sheet(s, p).and_then(|work| work.run_with_row(&s.activity)).map_err(|e| bad(ID, e))?;
    s.check_write_target(path).map_err(|e| bad(ID, e))?;
    crate::export::write_file(path, &doc.bytes).map_err(|e| bad(ID, e))?;
    Ok(doc.reply(path))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "layout.templates", "Layout Templates", [], None, "{kind?: print|book|slideshow|web} → {templates: [{name, kind, builtin, pages, photoCells, page: {w, h} (points)}]}", always, templates),
        cmd!(query "print.render", "Render Print Pages", [], None,
            "{path (.jpg or .png; several pages get -001, -002…), template? (built-in name) + ids? (else the selection) + repeatOne?, or document? (layout JSON), dpi? (150), bleed?, guides?} → {pages: [{path, width, height}], warnings}",
            always, |s, p| render_cmd(s, p, "print.render", CreationKind::Print)),
        cmd!(query "book.render", "Render Book Pages", [], None,
            "as print.render, for book layouts",
            always, |s, p| render_cmd(s, p, "book.render", CreationKind::Book)),
        cmd!(
            "creation.save",
            "Save Creation",
            [],
            None,
            "{kind (print|book|slideshow|web), name, template + ids? or document; slideshow/web: settings + ids? (else the selection)} → {id, kind, pages}: a collection holding the photos and the layout or settings",
            always,
            save
        ),
        cmd!(query "creation.get", "Get Creation", [], None, "{id} → {id, name, kind, document, photos}", always, get),
        cmd!(query "creation.list", "Saved Creations", [], None, "{kind?: print|book|slideshow|web} → {creations: [{id, name, kind, photos}]}", always, list),
        cmd!(
            "creation.update",
            "Update Creation",
            [],
            None,
            "{id, document | settings (slideshow/web), ids?} → {id, pages}: replaces the layout (the photos follow it) or the settings (the photos change only with ids)",
            always,
            update
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shutter_strings_parse() {
        assert_eq!(parse_shutter("1/250"), Some(0.004));
        assert_eq!(parse_shutter("1/250 s"), Some(0.004));
        assert_eq!(parse_shutter("2\""), Some(2.0));
        assert_eq!(parse_shutter("1/0"), None);
        assert_eq!(parse_shutter("fast"), None);
    }

    #[test]
    fn print_sharpening_raises_edge_contrast_and_off_leaves_photos_alone() {
        let edge = Rgba8::from_fn(32, 32, |x, _| if x < 16 { [80, 80, 80, 255] } else { [170, 170, 170, 255] });
        let make = || PreparedPhotos { images: HashMap::from([("1".to_string(), edge.clone())]), infos: HashMap::new(), deep: HashMap::new() };
        let mut off = make();
        off.sharpen_for_print(lcc_print::PrintSharpening::Off, lcc_print::PrintMedia::Matte);
        assert_eq!(off.images["1"], edge);
        let mut high = make();
        high.sharpen_for_print(lcc_print::PrintSharpening::High, lcc_print::PrintMedia::Matte);
        let (dark, light) = (high.images["1"].get(15, 16)[0], high.images["1"].get(16, 16)[0]);
        assert!(dark < 80 && light > 170, "unsharp mask overshoots at the edge: {dark} {light}");
    }

    /// A stopped render (a print's row cancelled) ends between batches, before the next photo is rendered.
    #[test]
    fn renders_stop_between_batches_once_stopped() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(4).map(|p| p.id.0).collect();
        let doc = document_from(&s, "print.render", &json!({"template": "2×2 Cells, A4", "ids": ids}), Some(CreationKind::Print)).unwrap();
        let (jobs, infos) = prepare_jobs(&mut s, &doc, 30.0).unwrap();
        assert!(!jobs.is_empty());
        let r = run_jobs_until(jobs, infos, &|| true);
        assert_eq!(r.err().as_deref(), Some(RENDERS_STOPPED), "stopped before a render");
        let (jobs, infos) = prepare_jobs(&mut s, &doc, 30.0).unwrap();
        let n = jobs.len();
        assert_eq!(run_jobs_until(jobs, infos, &|| false).unwrap().images.len(), n, "not stopped: every photo");
    }

    #[test]
    fn print_renders_demo_photos_and_saves_a_creation() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(4).map(|p| p.id.0).collect();
        let dir = std::env::temp_dir().join(format!("layout-render-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sheet.png");
        let out = s.execute("print.render", &json!({"template": "2×2 Cells, A4", "ids": ids, "path": path.to_string_lossy(), "dpi": 30})).unwrap();
        assert_eq!(out["pages"].as_array().unwrap().len(), 1, "{out}");
        assert!(out["warnings"].as_array().unwrap().is_empty(), "{out}");
        assert!(std::fs::read(&path).unwrap().starts_with(b"\x89PNG"));
        let pdf = dir.join("sheet.pdf");
        let out = s
            .execute(
                "print.render",
                &json!({"template": "4×5 Contact Sheet", "ids": ids, "path": pdf.to_string_lossy(), "dpi": 40, "cropMarks": true}),
            )
            .unwrap();
        assert_eq!(out["pages"][0]["pages"], 1, "{out}");
        assert!(std::fs::read(&pdf).unwrap().starts_with(b"%PDF-"));
        let t = find_template("2×2 Cells, A4").unwrap();
        let doc = t.instantiate(&ids.iter().map(u64::to_string).collect::<Vec<_>>(), false).unwrap();
        let img = &render_document(&mut s, &doc, &RenderOptions { dpi: 30.0, ..RenderOptions::default() }).unwrap()[0].image;
        // a photo landed in the first cell: not the empty-slot grey, not paper white
        let px = img.get(img.width / 4, img.height / 4);
        assert_ne!(px, [255, 255, 255, 255]);
        assert_ne!(px, [200, 200, 200, 255]);
        // wrong kind, unknown template and missing photos are errors
        assert!(s.execute("book.render", &json!({"template": "2×2 Cells, A4", "path": path.to_string_lossy()})).is_err());
        assert!(s.execute("print.render", &json!({"template": "nope", "path": path.to_string_lossy()})).is_err());

        let saved = s.execute("creation.save", &json!({"kind": "print", "name": "Sheet", "template": "4×5 Contact Sheet", "ids": ids})).unwrap();
        let id = saved["id"].as_u64().unwrap();
        let a = s.catalog.album(AlbumId(id)).unwrap();
        assert_eq!(a.photos.len(), 4);
        assert_eq!(a.creation.as_ref().unwrap().kind, "print");
        let got = s.execute("creation.get", &json!({"id": id})).unwrap();
        let mut doc = got["document"].clone();
        doc["pages"][0]["cells"] = json!([]);
        s.execute("creation.update", &json!({"id": id, "document": doc})).unwrap();
        assert!(s.catalog.album(AlbumId(id)).unwrap().photos.is_empty());
        s.execute("edit.undo", &json!({})).unwrap();
        assert_eq!(s.catalog.album(AlbumId(id)).unwrap().photos.len(), 4);
        assert!(s.execute("creation.save", &json!({"kind": "poster", "name": "x", "template": "Triptych"})).is_err());
        assert!(s.execute("creation.get", &json!({"id": 999_999})).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn slideshow_and_web_creations_keep_settings_and_photos() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
        let saved =
            s.execute("creation.save", &json!({"kind": "slideshow", "name": "Trip", "settings": {"timing": {"slide": 3.0}}, "ids": ids})).unwrap();
        let id = saved["id"].as_u64().unwrap();
        assert_eq!(s.catalog.album(AlbumId(id)).unwrap().photos.len(), 3);
        let got = s.execute("creation.get", &json!({"id": id})).unwrap();
        assert_eq!(got["kind"], "slideshow");
        assert_eq!(got["document"]["settings"]["timing"]["slide"], 3.0);
        assert_eq!(got["photos"].as_array().unwrap().len(), 3);
        // new settings keep the photos; ids replace them
        s.execute("creation.update", &json!({"id": id, "settings": {"timing": {"slide": 5.0}}})).unwrap();
        assert_eq!(s.catalog.album(AlbumId(id)).unwrap().photos.len(), 3);
        s.execute("creation.update", &json!({"id": id, "settings": {}, "ids": [ids[0]]})).unwrap();
        assert_eq!(s.catalog.album(AlbumId(id)).unwrap().photos, vec![PhotoId(ids[0])]);
        s.execute("creation.save", &json!({"kind": "web", "name": "Site", "ids": ids})).unwrap();
        let all = s.execute("creation.list", &json!({})).unwrap();
        assert_eq!(all["creations"].as_array().unwrap().len(), 2, "{all}");
        let web = s.execute("creation.list", &json!({"kind": "web"})).unwrap();
        assert_eq!(web["creations"][0]["name"], "Site");
        assert_eq!(web["creations"][0]["photos"], 3);
        assert!(s.execute("creation.list", &json!({"kind": "poster"})).is_err());
        // a print creation still needs a layout
        assert!(s.execute("creation.update", &json!({"id": id})).is_err());
    }

    // ---- export.contactSheet ----

    #[test]
    fn contact_sheet_settings_and_selection_are_checked() {
        let mut s = Session::with_demo();
        let id = s.catalog.photos().next().unwrap().id.0;
        for p in [
            json!({"columns": 0}),
            json!({"columns": 9}),
            json!({"rows": 11}),
            json!({"paper": "poster"}),
            json!({"landscape": "yes"}),
            json!({"typo": 2}),
            json!({"zoomToFill": true}),
            json!({"ids": ["bad"]}),
            json!({"ids": []}),
            json!({"ids": [id, u64::MAX]}),
            json!({"ids": vec![id; 1001]}),
            json!({"ids": vec![id; 101], "columns": 1, "rows": 1}),
            json!({"id": "x"}),
            json!("not an object"),
        ] {
            assert!(prepare_contact_sheet(&mut s, &p).is_err(), "{p}");
        }
        let e = ContactSheetOptions::parse(&json!({"cropMarks": true})).unwrap_err();
        assert!(e.contains("Print module"), "{e}");
        // the papers the Print module knows, turned for landscape
        let a4 = ContactSheetOptions::default().settings().unwrap();
        let wide = ContactSheetOptions { landscape: true, ..Default::default() }.settings().unwrap();
        assert_eq!((a4.page.size.w, a4.page.size.h), (wide.page.size.h, wide.page.size.w));
        assert!(ContactSheetOptions { paper: "L判".into(), ..Default::default() }.settings().is_ok());
        let letter = ContactSheetOptions::parse(&json!({"paper": "letter", "path": "x.pdf", "ids": [1]})).unwrap().settings().unwrap();
        assert_eq!(letter.page.size.w, 612.0);
    }

    #[test]
    fn contact_sheets_paginate_through_the_print_layout_and_cancel() {
        let mut s = Session::with_demo();
        let ids: Vec<_> = s.catalog.photos().take(10).map(|p| p.id.0).collect();
        assert_eq!(ids.len(), 10, "the demo library has ten photos");
        let p = json!({"ids": ids, "columns": 3, "rows": 3, "captions": false});
        let seen = std::sync::Mutex::new(Vec::new());
        let doc = prepare_contact_sheet(&mut s, &p)
            .unwrap()
            .run(&|done| {
                seen.lock().unwrap().push(done);
                true
            })
            .unwrap();
        assert_eq!((doc.pages, doc.photos), (2, 10));
        assert!(doc.bytes.starts_with(b"%PDF"));
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.first(), Some(&0));
        assert!(seen.windows(2).all(|w| w[0] <= w[1]) && seen.last() == Some(&10), "{seen:?}");
        // a stop before any render: an error, no document
        let e = prepare_contact_sheet(&mut s, &p).unwrap().run(&|_| false).err().unwrap();
        assert!(e.contains("cancelled"), "{e}");
        // a stop once the photos are rendered (at the pages): still no document
        let e = prepare_contact_sheet(&mut s, &p).unwrap().run(&|done| done < 10).err().unwrap();
        assert!(e.contains("cancelled"), "{e}");
        // the command writes it with one row that ends with it, captions (file names) as text
        let dir = lcc_testkit::TempDir::new("lcc-contact-sheet");
        let path = dir.join("Sheet.pdf");
        let out = s.execute("export.contactSheet", &json!({"path": path.to_string_lossy(), "ids": ids, "columns": 4, "rows": 5})).unwrap();
        assert_eq!((out["pages"].as_u64(), out["photos"].as_u64()), (Some(1), Some(10)));
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(out["bytes"].as_u64(), Some(bytes.len() as u64));
        assert!(bytes.windows(9).any(|w| w == b"FontFile2" || w == b"FontFile3"), "captions are text");
        assert!(s.activity.list().is_empty(), "the row ends with the run");
        assert!(s.execute("export.contactSheet", &json!({"ids": ids})).is_err(), "missing path");
    }

    /// The limits of a contact sheet at their edges: grid 1–8 columns × 1–10 rows, 1–1000 photos,
    /// at most 100 pages (a partly filled last page counts), and the sheet's fixed layout.
    #[test]
    fn contact_sheet_limits_and_layout_are_pinned_at_their_edges() {
        let grid = |columns: usize, rows: usize| ContactSheetOptions { columns, rows, ..Default::default() }.settings().is_ok();
        for (c, r, ok) in [
            (1, 1, true),
            (8, 10, true),
            (8, 1, true),
            (1, 10, true),
            (0, 4, false),
            (9, 4, false),
            (3, 0, false),
            (3, 11, false),
            (usize::MAX, 4, false),
            (3, usize::MAX, false),
        ] {
            assert_eq!(grid(c, r), ok, "{c} × {r}");
        }
        let mut s = Session::with_demo();
        let id = s.catalog.photos().next().unwrap().id.0;
        let mut sheet = |n: usize, columns: usize, rows: usize| {
            prepare_contact_sheet(&mut s, &json!({"ids": vec![id; n], "columns": columns, "rows": rows, "captions": false}))
                .map(|w| (w.photos, w.len()))
        };
        // photos: 1 to 1000 (the same photo twice is two cells and one render)
        assert_eq!(sheet(1, 8, 10), Ok((1, 1)));
        assert_eq!(sheet(CONTACT_SHEET_MAX_PHOTOS, 8, 10), Ok((CONTACT_SHEET_MAX_PHOTOS, 1)));
        assert!(sheet(CONTACT_SHEET_MAX_PHOTOS + 1, 8, 10).is_err());
        assert!(sheet(0, 8, 10).is_err());
        assert_eq!(sheet(3, 3, 1), Ok((3, 1)), "duplicates are placed, not dropped");
        // pages: 100 one-photo pages are fine, 101 are not; the last page may be partly filled
        assert!(sheet(CONTACT_SHEET_MAX_PAGES, 1, 1).is_ok());
        let e = sheet(CONTACT_SHEET_MAX_PAGES + 1, 1, 1).unwrap_err();
        assert!(e.contains("100 pages"), "{e}");
        assert!(sheet(199, 2, 1).is_ok() && sheet(200, 2, 1).is_ok(), "99.5 and 100 pages");
        assert!(sheet(201, 2, 1).is_err(), "100.5 pages is 101");
        // the file is a PDF: any other extension (or none) is refused, whatever the case
        for (path, ok) in [
            ("a.pdf", true),
            ("A.PDF", true),
            // the file is written under the path as given, so padding that hides the extension is refused
            (" a.pdf", true),
            (" a.pdf ", false),
            ("a.pdf ", false),
            ("a.jpg", false),
            ("a.png", false),
            ("a", false),
            ("a.pdf.jpg", false),
            ("", false),
        ] {
            let r = prepare_contact_sheet(&mut s, &json!({"path": path, "ids": [id]}));
            assert_eq!(r.is_ok(), ok, "{path:?}");
            if !ok {
                assert!(r.err().is_some_and(|e| e.contains(".pdf")), "{path:?}");
            }
        }

        // the fixed layout: A4, 0.5 in margins, 9 pt gutters, 150 ppi, file names on
        let o = ContactSheetOptions::default();
        assert_eq!((o.paper.as_str(), o.landscape, o.columns, o.rows, o.captions), ("a4", false, 3, 4, true));
        let st = o.settings().unwrap();
        assert_eq!(((st.page.size.w * 150.0 / 72.0).round(), (st.page.size.h * 150.0 / 72.0).round()), (1240.0, 1754.0), "A4 at 150 ppi");
        assert_eq!(st.page.margins, lcc_layout::Insets::all(36.0));
        assert_eq!(st.job.dpi, 150.0);
        assert_eq!(st.options.photo_info.as_deref(), Some("{Filename}"));
        let lcc_print::LayoutStyle::SingleImage { grid } = &st.layout else { panic!("not a Single Image layout") };
        assert_eq!((grid.rows, grid.cols, grid.gutter_x, grid.gutter_y), (4, 3, 9.0, 9.0));
        // captions off: no text cell on any page
        let plain = ContactSheetOptions { captions: false, ..o }.settings().unwrap();
        assert_eq!(plain.options.photo_info, None);
        let doc = plain.build(&["1".to_string(), "2".to_string()]).unwrap();
        assert!(doc.pages.iter().all(|p| p.cells.iter().all(|c| !matches!(c.kind, CellKind::Text(_)))));
    }

    #[test]
    fn contact_sheet_render_memory_is_capped() {
        let sides = |n: usize, side: usize| (0..n).map(|i| (i.to_string(), side)).collect::<HashMap<_, _>>();
        // 1000 px squared × 4 bytes = 4,000,000 per photo
        assert!(check_render_budget(&sides(2, 1000), 8_000_000).is_ok(), "at the cap");
        let e = check_render_budget(&sides(2, 1000), 7_999_999).unwrap_err();
        assert!(e.contains("fewer photos") && e.contains("bigger grid"), "{e}");
        assert!(check_render_budget(&sides(0, 1000), 0).is_ok());
        assert!(check_render_budget(&sides(1, usize::MAX), u64::MAX - 1).is_err(), "no overflow");
        // a budget of 2 GiB (a machine with about 4 GiB free): a hundred A4 pages of one photo are inside it, a
        // hundred big-paper pages are not
        let sheet = |paper: &str, n: usize| {
            let st = ContactSheetOptions { paper: paper.into(), columns: 1, rows: 1, ..Default::default() }.settings().unwrap();
            let keys: Vec<String> = (0..n).map(|i| i.to_string()).collect();
            check_render_budget(&photo_sides(&st.build(&keys).unwrap(), st.job.dpi), 2 << 30)
        };
        assert!(sheet("a4", 100).is_ok() && sheet("letter", 100).is_ok());
        assert!(sheet("super-b", 100).is_err());
        assert!(sheet("super-b", 10).is_ok());
    }

    /// The limit is applied by the command's own path, not only by its helper: with the limit at what the
    /// sheet needs it is made, one byte under it is refused (deleting the check, or setting another limit, fails
    /// here). The PDF written has no size limit of its own.
    #[test]
    fn contact_sheet_limit_is_applied_to_the_sheet() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
        let p = json!({"ids": ids, "columns": 3, "rows": 4, "captions": false});
        let work = prepare_contact_sheet_within(&mut s, &p, ContactSheetLimits { render_bytes: u64::MAX }).unwrap();
        // renders: three distinct photos, each counted at its longest side squared × 4 bytes
        let need: u64 = photo_sides(&work.doc, work.settings.job.dpi).values().map(|side| (*side as u64) * (*side as u64) * 4).sum();
        assert!(need > 0 && work.len() == 3);
        let within = |s: &mut Session, render_bytes: u64| prepare_contact_sheet_within(s, &p, ContactSheetLimits { render_bytes }).map(|_| ());
        assert_eq!(within(&mut s, need), Ok(()), "at the budget");
        let e = within(&mut s, need - 1).unwrap_err();
        assert!(e.contains("fewer photos") && e.contains("renders") && e.contains("GiB"), "one byte over the budget: {e}");
        assert!(within(&mut s, 0).is_err() && within(&mut s, u64::MAX).is_ok());
        // the command works under the machine's own limit, and no cap is put on the PDF it writes
        let doc = prepare_contact_sheet(&mut s, &p).unwrap().run(&|_| true).unwrap();
        assert!(!doc.bytes.is_empty());
    }

    /// The budget follows the machine: half of what is free, a quarter of the machine when free memory is not
    /// known, a floor on small machines, the setting over all of it (a figure that is not a positive number
    /// is ignored).
    #[test]
    fn contact_sheet_render_budget_follows_the_machine() {
        const GIB: u64 = 1 << 30;
        let b = contact_sheet_render_budget;
        assert_eq!(b(Some(256 * GIB), Some(200 * GIB), None), 100 * GIB, "a large machine is not held to a fixed figure");
        assert_eq!(b(Some(8 * GIB), Some(4 * GIB), None), 2 * GIB);
        assert_eq!(b(Some(64 * GIB), None, None), 16 * GIB, "free memory unknown: a quarter of the machine");
        assert_eq!(b(None, None, None), CONTACT_SHEET_UNKNOWN_RENDER_BYTES);
        // the floor: at, just under and over it
        assert_eq!(b(None, Some(2 * CONTACT_SHEET_MIN_RENDER_BYTES), None), CONTACT_SHEET_MIN_RENDER_BYTES);
        assert_eq!(b(None, Some(2 * CONTACT_SHEET_MIN_RENDER_BYTES - 2), None), CONTACT_SHEET_MIN_RENDER_BYTES, "just under");
        assert_eq!(b(None, Some(2 * CONTACT_SHEET_MIN_RENDER_BYTES + 2), None), CONTACT_SHEET_MIN_RENDER_BYTES + 1, "just over");
        assert_eq!(b(Some(GIB), Some(0), None), CONTACT_SHEET_MIN_RENDER_BYTES, "nothing free still allows a small sheet");
        assert_eq!(b(Some(GIB), Some(0), Some(0.25)), GIB / 4, "the setting may go below the floor");
        assert_eq!(b(Some(256 * GIB), Some(200 * GIB), Some(3.0)), 3 * GIB);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(b(Some(8 * GIB), Some(4 * GIB), Some(bad)), 2 * GIB, "{bad} is ignored");
        }
        assert_eq!(b(None, None, Some(1e30)), u64::MAX, "a huge figure is all of it");
    }

    /// A photo the PDF can't draw is a grey slot and a warning, and the reply carries the warnings.
    #[test]
    fn contact_sheet_warnings_reach_the_reply() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
        let p = json!({"ids": ids, "columns": 3, "rows": 4, "captions": false});
        let ok = prepare_contact_sheet(&mut s, &p).unwrap().run(&|_| true).unwrap();
        assert!(ok.warnings.is_empty(), "{:?}", ok.warnings);
        // nothing rendered: every photo of the sheet is missing when the PDF is drawn
        let mut work = prepare_contact_sheet(&mut s, &p).unwrap();
        work.jobs.clear();
        let doc = work.run(&|_| true).unwrap();
        assert_eq!((doc.pages, doc.photos, doc.warnings.len()), (1, 3, 3), "{:?}", doc.warnings);
        for (w, id) in doc.warnings.iter().zip(&ids) {
            assert!(w.starts_with(&format!("photo {id}:")) && w.contains("not prepared"), "{w}");
        }
        let reply = doc.reply("out.pdf");
        assert_eq!(reply["warnings"], json!(doc.warnings), "{reply}");
        assert_eq!((reply["path"].as_str(), reply["pages"].as_u64(), reply["photos"].as_u64()), (Some("out.pdf"), Some(1), Some(3)));
        assert_eq!(reply["bytes"].as_u64(), Some(doc.bytes.len() as u64));
        let mut keys: Vec<&str> = reply.as_object().unwrap().keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["bytes", "pages", "path", "photos", "warnings"]);
    }

    #[test]
    fn contact_sheet_stops_at_once_and_ends_its_row_when_cancelled() {
        let mut s = Session::with_demo();
        let ids: Vec<_> = s.catalog.photos().take(10).map(|p| p.id.0).collect();
        let p = json!({"ids": ids, "columns": 3, "rows": 3, "captions": false});
        // stopped partway through the renders: nothing is asked after the stop, and there is no document
        let calls = std::sync::Mutex::new(Vec::new());
        let e = prepare_contact_sheet(&mut s, &p)
            .unwrap()
            .run(&|done| {
                calls.lock().unwrap().push(done);
                done < 3
            })
            .err()
            .unwrap();
        assert!(e.contains("cancelled"), "{e}");
        let calls = calls.into_inner().unwrap();
        assert!(calls.iter().filter(|d| **d >= 3).count() == 1 && calls.last().is_some_and(|d| *d >= 3), "{calls:?}");
        // the activity row: one export row, cancellable, named; ✕ stops the run, and the row ends with it.
        // The row is cancelled from inside the run, when it first asks whether to go on, so the
        // cancel never races the renders.
        let work = prepare_contact_sheet(&mut s, &p).unwrap();
        let seen = std::sync::Mutex::new(Vec::new());
        let activity = s.activity.clone();
        let e = work
            .run_with_row_observed(&s.activity, &|done| {
                let rows: Vec<_> = activity.list().into_iter().filter(|t| t.kind == "export").collect();
                if let Some(row) = rows.first() {
                    let ok = activity.cancel(row.id).is_ok();
                    seen.lock().unwrap().push((done, rows.len(), row.label.clone(), row.cancellable, ok));
                }
            })
            .err()
            .expect("cancelled");
        assert!(e.contains("cancelled"), "{e}");
        assert_eq!(seen.into_inner().unwrap(), [(0, 1, "Exporting contact sheet".to_string(), true, true)], "cancelled once, at the first question");
        assert!(s.activity.list().is_empty(), "the row ends after a cancel");
        // the row ends after a finished run too
        assert!(prepare_contact_sheet(&mut s, &p).unwrap().run_with_row(&s.activity).is_ok());
        assert!(s.activity.list().is_empty());
    }

    #[test]
    fn contact_sheet_command_waits_for_a_running_export() {
        let mut s = Session::with_demo();
        let id = s.catalog.photos().next().unwrap().id.0;
        let dir = lcc_testkit::TempDir::new("lcc-contact-busy");
        let path = dir.join("Busy.pdf");
        let p = json!({"path": path.to_string_lossy(), "ids": [id]});
        let busy = s.activity.start("export", "Exporting", crate::activity::Cancel::Yes);
        let e = s.execute("export.contactSheet", &p).unwrap_err().to_string();
        assert!(e.contains("already running"), "{e}");
        assert!(!path.exists());
        drop(busy);
        let out = s.execute("export.contactSheet", &p).unwrap();
        assert!(out["warnings"].as_array().is_some_and(Vec::is_empty), "{out}");
        assert!(path.exists());
    }

    fn first_jpeg(bytes: &[u8]) -> Rgba8 {
        let start = bytes.windows(2).position(|v| v == [0xff, 0xd8]).unwrap();
        let end = bytes[start..].windows(2).position(|v| v == [0xff, 0xd9]).unwrap() + start + 2;
        lcc_codecs::decode(&bytes[start..end], Default::default()).unwrap().to_srgb8()
    }

    #[test]
    fn contact_sheets_use_the_current_edits() {
        let mut s = Session::with_demo();
        let p = json!({"columns": 3, "rows": 3, "captions": false});
        let plain = first_jpeg(&prepare_contact_sheet(&mut s, &p).unwrap().run(&|_| true).unwrap().bytes);
        s.execute("develop.set", &json!({"control": "light.exposure", "value": 2.0})).unwrap();
        let bright = first_jpeg(&prepare_contact_sheet(&mut s, &p).unwrap().run(&|_| true).unwrap().bytes);
        let mean =
            |img: &Rgba8| img.data.iter().map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2])).sum::<u64>() / img.data.len().max(1) as u64;
        assert!(mean(&bright) > mean(&plain), "the sheet ignored the develop settings");
    }
}
