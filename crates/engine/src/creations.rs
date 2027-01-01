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

use lcc_catalog::{Album, AlbumId, Catalog, Creation, Op, Photo, PhotoId};
use lcc_layout::render::{PhotoSource, RenderOptions, Rendered, render_page};
use lcc_layout::tokens::{PhotoInfo, TextCodes};
use lcc_layout::{CellKind, CreationKind, Document, Page, Size, Template, builtin_templates};
use lcc_pipeline::{OutputDepth, OutputSpace};
use lcc_raster::Rgba8;
use serde_json::{Value, json};

use crate::cmd::{CommandSpec, always, bad, cmd};
use crate::export::{ExportFormat, ExportOptions, encode_image};
use crate::job_memory::{Claim, JobBudget, JobClass};
use crate::media::{RenderJob, SourceLevel};
use crate::pressure_watch::{Gate, Halt, Watch, checkpoint};
use crate::refusal::{Advice, Refusal};
use crate::{EngineError, Result, Session};
use lcc_print::review::{Review, ReviewInput, SelectionBasis};

/// Most distinct photos one render prepares.
pub const MAX_PHOTOS: usize = lcc_print::job::MAX_PHOTOS;
/// Longest side a photo is rendered at for a layout.
const MAX_SIDE: usize = 12_000;

/// `name` with every control character and Unicode line or paragraph separator turned into a space.
fn one_line(name: &str) -> String {
    name.chars().map(|c| if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') { ' ' } else { c }).collect()
}

/// `PhotoInfo` (token text) from a catalog photo: the one place a print, a book, a web gallery and a slideshow learn
/// what a token says. `{Seq}` is the photo's number in the job, which only the job knows ([`photo_info_at`]).
/// `codes` are the rules of the setting being filled: they say which keywords `{Keywords}` lists.
pub fn photo_info(catalog: &Catalog, p: &Photo, codes: TextCodes) -> PhotoInfo {
    let m = &p.meta;
    // a photo inside a private saved location (Map module) says nothing of where it was taken, as in an export
    let private = m.gps.is_some_and(|g| catalog.is_private_location(g));
    let place = |s: &str| if private { String::new() } else { one_line(s) };
    PhotoInfo {
        // a file or folder name is one line of caption text, whatever characters it holds (controls and the
        // Unicode line and paragraph separators)
        filename: one_line(&p.file_name),
        folder: one_line(&crate::rename::folder_name(p)),
        // a capture time somebody stated: the file-date guess import makes is not printed as if the camera said it
        date: p.captured_stated().unwrap_or_default().to_string(),
        title: m.title.clone(),
        caption: m.caption.clone(),
        headline: m.headline.clone(),
        creator: m.creator.clone(),
        copyright: m.copyright.clone(),
        camera: m.camera.clone(),
        lens: m.lens.clone(),
        serial: m.camera_serial.clone(),
        job_title: m.contact.job_title.clone(),
        category: m.category.clone(),
        location: place(&m.location),
        city: place(&m.city),
        state: place(&m.state),
        country: place(&m.country),
        alt_text: m.alt_text.clone(),
        extended_description: m.extended_description.clone(),
        description_writer: m.description_writer.clone(),
        iso: m.iso,
        shutter: m.shutter_seconds(),
        aperture: m.aperture.map(f64::from),
        focal: m.focal_mm.map(f64::from),
        rating: Some(p.rating).filter(|r| *r > 0),
        // what an exported file lists, so a keyword marked "don't include on export" stays off the page; text saved
        // before kept the photo's own list
        keywords: if codes.is_current() { catalog.export_keywords(&m.keywords).flat } else { m.keywords.clone() },
        dimensions: Some((p.width, p.height)).filter(|(w, h)| *w > 0 && *h > 0),
        ..PhotoInfo::default()
    }
}

/// [`photo_info`] for the photo that is number `seq` (from 1) of a job.
pub fn photo_info_at(catalog: &Catalog, p: &Photo, codes: TextCodes, seq: usize) -> PhotoInfo {
    PhotoInfo { seq, ..photo_info(catalog, p, codes) }
}

/// Each photo of `doc` and its number in the job (`{Seq}`): 1 for the first photo to appear, and so on; one that appears
/// again keeps its first number.
pub fn photo_numbers(doc: &Document) -> HashMap<&str, usize> {
    first_appearance(doc.photos())
}

/// Each distinct item and its number (from 1) by the order it first appears in: the rule for `{Seq}`, shared by the job
/// (over its document's photos) and the print preview (over the job's photo list), so that they number alike.
pub fn first_appearance<K: std::hash::Hash + Eq>(items: impl IntoIterator<Item = K>) -> HashMap<K, usize> {
    let mut numbers = HashMap::new();
    for item in items {
        let next = numbers.len() + 1;
        numbers.entry(item).or_insert(next);
    }
    numbers
}

/// Photos rendered ahead (the session isn't borrowed while pages are drawn).
pub struct PreparedPhotos {
    images: HashMap<String, Rgba8>,
    infos: HashMap<String, PhotoInfo>,
    /// 16-bit renders (16-bit print output).
    deep: HashMap<String, lcc_layout::render::Rgb16>,
    /// The memory the job was admitted with, held as long as the renders are.
    claim: Option<Claim>,
    warning: Option<String>,
    /// Where the renders are, when not in `images`.
    disk: Option<DiskPhotos>,
}

impl PreparedPhotos {
    /// What the output should say about these renders: photos smaller than the resolution asked for.
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// The claim, for a job whose output is held after its renders are dropped.
    pub fn take_claim(&mut self) -> Option<Claim> {
        self.claim.take()
    }
}

/// What is done to each render before it is drawn into a print: sharpening for the printed size, then Print
/// Adjustment and the printer profile (Print Job ▸ Color Management). The same for renders held in memory and on disk.
pub struct PrintFinish {
    pub sharpening: lcc_print::PrintSharpening,
    pub media: lcc_print::PrintMedia,
    pub color: lcc_print::color::ColorJob,
}

impl PrintFinish {
    fn amount(&self) -> Option<(crate::export::SharpenFor, crate::export::SharpenAmount)> {
        use crate::export::{SharpenAmount, SharpenFor};
        let amount = match self.sharpening {
            lcc_print::PrintSharpening::Off => return None,
            lcc_print::PrintSharpening::Low => SharpenAmount::Low,
            lcc_print::PrintSharpening::Standard => SharpenAmount::Standard,
            lcc_print::PrintSharpening::High => SharpenAmount::High,
        };
        let target = match self.media {
            lcc_print::PrintMedia::Glossy => SharpenFor::Glossy,
            lcc_print::PrintMedia::Matte => SharpenFor::Matte,
        };
        Some((target, amount))
    }

    fn apply8(&self, img: &mut Rgba8) {
        if let Some((target, amount)) = self.amount() {
            crate::export::output_sharpen(img, lcc_pipeline::OutputSpace::Srgb, target, amount);
        }
        self.color.apply8(img);
    }

    fn apply16(&self, d: &mut lcc_layout::render::Rgb16) {
        if let Some((target, amount)) = self.amount() {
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
        self.color.apply16(d);
    }
}

/// Renders kept in scratch files and read back one at a time.
struct DiskPhotos {
    scratch: crate::spill::Scratch,
    files: HashMap<String, crate::spill::Stored>,
    /// The photo last read (a layout repeating one photo asks for it cell after cell).
    last: std::sync::Mutex<Option<(String, Rgba8)>>,
    failed: std::sync::Mutex<Option<String>>,
}

impl DiskPhotos {
    fn image(&self, photo: &str) -> std::result::Result<Rgba8, String> {
        let mut last = self.last.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((id, image)) = last.as_ref()
            && id == photo
        {
            return Ok(image.clone());
        }
        let stored = self.files.get(photo).ok_or_else(|| format!("photo {photo} was not prepared"))?;
        match stored.load() {
            Ok(image) => {
                *last = Some((photo.to_string(), image.clone()));
                Ok(image)
            }
            Err(why) => {
                *self.failed.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(why.clone());
                Err(why)
            }
        }
    }
}

impl PhotoSource for PreparedPhotos {
    /// The render made ahead, whatever `long_side` asks for: [`photo_sizes`] has sized it for every cell of the
    /// document it was prepared for.
    fn image(&self, photo: &str, _long_side: usize) -> std::result::Result<Rgba8, String> {
        if let Some(disk) = &self.disk {
            return disk.image(photo);
        }
        self.images.get(photo).cloned().ok_or_else(|| format!("photo {photo} was not prepared"))
    }
    fn failure(&self) -> Option<String> {
        self.disk.as_ref().and_then(|d| d.failed.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone())
    }
    fn info(&self, photo: &str) -> PhotoInfo {
        self.infos.get(photo).cloned().unwrap_or_default()
    }
    fn image16(&self, photo: &str) -> Option<lcc_layout::render::Rgb16> {
        self.deep.get(photo).cloned()
    }
    fn image16_size(&self, photo: &str) -> Option<(usize, usize)> {
        self.deep.get(photo).filter(|d| d.is_valid()).map(|d| (d.width, d.height))
    }
}

/// The developed (cropped, turned) width and height of each photo a layout places: what says how large a photo that
/// fills its cell has to be rendered. A photo that is not here is sized by its cell alone.
pub type Shapes = HashMap<String, (f64, f64)>;

/// The [`Shapes`] of the library's photos that `doc` places.
pub fn photo_shapes(s: &Session, doc: &Document) -> Shapes {
    let mut shapes = Shapes::new();
    for id in doc.pages.iter().flat_map(|p| &p.cells).filter_map(|c| c.as_photo()?.photo.as_deref()) {
        if !shapes.contains_key(id)
            && let Some(photo) = id.parse::<u64>().ok().and_then(|n| s.catalog.photo(PhotoId(n)))
        {
            shapes.insert(id.to_string(), crate::export::developed_size(photo));
        }
    }
    shapes
}

/// The pixels on its long side that `p`'s picture needs to print at `k` pixels a point in a cell `w` by `h` points:
/// the cell's longer side, or, for a picture that fills the cell, the longer side of the picture as it is scaled to
/// cover it (longer than the cell's where their shapes differ).
fn wanted_side(p: &lcc_layout::PhotoCell, shape: Option<&(f64, f64)>, w: f64, h: f64, k: f64) -> usize {
    let by_cell = lcc_layout::render::cell_long_side(w.max(h), p.zoom, k);
    let Some(&(iw, ih)) = shape.filter(|_| p.fit == lcc_layout::Fit::Fill) else { return by_cell };
    // (a float to integer conversion saturates; a developed size is a whole number of pixels, at least 1)
    let turns = lcc_layout::render::quarter_turns(p, iw as usize, ih as usize, w, h);
    let (iw, ih) = if turns % 2 == 1 { (ih, iw) } else { (iw, ih) };
    let covering = (w / iw.max(1.0)).max(h / ih.max(1.0)) * iw.max(ih).max(1.0);
    by_cell.max(lcc_layout::render::cell_long_side(covering, p.zoom, k))
}

/// How one photo of a job is rendered.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RenderSize {
    /// The side of the square the render is fitted in: its longest side.
    side: usize,
    /// The pixels the job counts for it: its largest cell's side squared (a render is counted that size even from a
    /// smaller photo), or the render's own pixels where covering a cell of another shape makes it larger than that.
    pixels: u64,
}

/// How each photo `doc` places is rendered: the largest a cell needs at `dpi`.
fn photo_sizes(doc: &Document, dpi: f32, shapes: &Shapes) -> HashMap<String, RenderSize> {
    let k = f64::from(dpi / lcc_layout::PT_PER_INCH);
    let mut sizes: HashMap<String, RenderSize> = HashMap::new();
    for page in &doc.pages {
        for c in &page.cells {
            if let CellKind::Photo(p) = &c.kind
                && let Some(id) = &p.photo
            {
                let (w, h) = (f64::from(c.rect.w), f64::from(c.rect.h));
                let by_cell = lcc_layout::render::cell_long_side(w.max(h), p.zoom, k).clamp(16, MAX_SIDE) as u64;
                let side = wanted_side(p, shapes.get(id), w, h, k).clamp(16, MAX_SIDE);
                let e = sizes.entry(id.clone()).or_default();
                e.side = e.side.max(side);
                e.pixels = e.pixels.max(by_cell.saturating_mul(by_cell));
            }
        }
    }
    for (id, size) in &mut sizes {
        if let Some(&(w, h)) = shapes.get(id) {
            let aspect = (w.max(h) / w.min(h).max(1.0)).max(1.0);
            let side = size.side as f64;
            size.pixels = size.pixels.max((side * side / aspect).ceil() as u64);
        }
    }
    sizes
}

/// [`photo_sizes`]' sides for photos whose shapes are not known.
#[cfg(test)]
fn photo_sides(doc: &Document, dpi: f32) -> HashMap<String, usize> {
    photo_sizes(doc, dpi, &Shapes::new()).into_iter().map(|(id, size)| (id, size.side)).collect()
}

/// What a job writes, which decides what it holds in memory besides the renders.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JobOutput {
    /// A PDF (a file or a printer's job): every page's encoded pictures are held until it is written.
    Pdf,
    /// Pages drawn as pictures one at a time (at `dpi`, which a draft print's photos are below), the encoded pages
    /// held until the end: JPEG output, a book, and a printer, which may take pages as pictures.
    Paged { dpi: f32, bleed: bool },
    /// Every page bitmap held at once before the first is written (`print.render` to pictures).
    Raster { bleed: bool },
    /// A book export, which knows its own page pipeline: one page at a time takes `working` bytes (the page, the
    /// photo layer drawn into it, the encoder's input and output, from the book's page size and quality), and each
    /// page leaves `kept_per_page` bytes held until the end (a PDF keeps every encoded page, twice over while it is
    /// put together; JPEG pages are written as they are made and keep none).
    Book { working: u64, kept_per_page: u64 },
}

/// The bytes a job over `doc` holds at its peak: each distinct photo's render at its largest possible size (the
/// longest side squared, as a render is made that size even from a smaller photo, or more where a photo of another
/// shape fills its cell, [`photo_sizes`]; 4 bytes a pixel, 16 for 16-bit
/// output, which keeps a deep copy and the raw samples too, 22 where a PDF may embed a photo both ways up for Rotate
/// to Fit), and what `output` holds of the pages (encoded pages are an estimate: half a byte a page pixel), and the
/// working memory of one render being made ([`render_transient`], which a job is claimed for more of where its grant
/// has the room).
pub fn render_need(doc: &Document, shapes: &Shapes, dpi: f32, depth: OutputDepth, output: JobOutput) -> u64 {
    let turned = || doc.pages.iter().flat_map(|p| &p.cells).any(|c| matches!(&c.kind, CellKind::Photo(p) if p.rotate_to_fit));
    let pixel = match depth {
        OutputDepth::U16 if turned() => 22,
        OutputDepth::U16 => 16,
        _ => 4,
    };
    let renders = photo_sizes(doc, dpi, shapes).values().fold(0u64, |sum, size| sum.saturating_add(size.pixels.saturating_mul(pixel)));
    renders.saturating_add(page_need(doc, dpi, output)).saturating_add(render_transient(doc, shapes, dpi, depth))
}

/// What `output` holds of `doc`'s pages ([`render_need`]).
fn page_need(doc: &Document, dpi: f32, output: JobOutput) -> u64 {
    if let JobOutput::Book { working, kept_per_page } = output {
        return working.saturating_add((doc.pages.len() as u64).saturating_mul(kept_per_page));
    }
    let (bleed, page_dpi) = match output {
        JobOutput::Pdf | JobOutput::Book { .. } => (false, dpi),
        JobOutput::Paged { dpi, bleed } => (bleed, dpi),
        JobOutput::Raster { bleed } => (bleed, dpi),
    };
    let area = if bleed { doc.page.bleed_box() } else { doc.page.trim() };
    let k = page_dpi / lcc_layout::PT_PER_INCH;
    // (a float to integer conversion saturates, and takes NaN to nothing)
    let page = ((area.w * k).round().max(1.0) as u64).saturating_mul((area.h * k).round().max(1.0) as u64);
    let pages = doc.pages.len() as u64;
    let encoded = pages.saturating_mul(page / 2);
    match output {
        JobOutput::Pdf | JobOutput::Book { .. } => encoded,
        JobOutput::Paged { .. } => page.saturating_mul(4).saturating_add(encoded),
        JobOutput::Raster { .. } => pages.saturating_mul(page).saturating_mul(4),
    }
}

/// What a job holds in memory, and writes to disk, when its renders go to scratch files: the few renders being
/// made or read at once (each at its largest possible size), every photo's picture as a PDF keeps it (an estimate:
/// a byte and a half a pixel, twice that where Rotate to Fit may embed it both ways up) and the pages as in
/// [`render_need`], and the working memory of one render ([`render_transient`]); on disk, every render. 8-bit only: a
/// 16-bit PDF keeps its pictures' samples whole.
pub fn spill_need(doc: &Document, shapes: &Shapes, dpi: f32, output: JobOutput) -> (u64, u64) {
    let turned = doc.pages.iter().flat_map(|p| &p.cells).any(|c| matches!(&c.kind, CellKind::Photo(p) if p.rotate_to_fit));
    let areas: Vec<u64> = photo_sizes(doc, dpi, shapes).values().map(|size| size.pixels).collect();
    let all = areas.iter().fold(0u64, |sum, a| sum.saturating_add(*a));
    let largest = areas.iter().copied().max().unwrap_or(0);
    let pictures = all.saturating_mul(if turned { 6 } else { 3 }) / 2;
    let memory = largest
        .saturating_mul(4)
        .saturating_mul(SPILL_AT_ONCE)
        .saturating_add(pictures)
        .saturating_add(page_need(doc, dpi, output))
        .saturating_add(render_transient(doc, shapes, dpi, OutputDepth::U8));
    (memory, all.saturating_mul(4))
}

/// The renders a job on disk is counted as holding: the widest batch made at once on any computer (4), the one being
/// read back and its turned copy. Not this computer's own batch, so that a job's need is the same everywhere.
const SPILL_AT_ONCE: u64 = 6;

/// Bytes a pixel that one render in flight holds besides what the job keeps of it: the pipeline's working buffers at
/// the render's own size. Measured 2026-12-18 (lab repo `tools/x4-need`, CPU path, a demo library): jobs of 8-bit
/// renders at 12,000 px peaked at 20 to 23 bytes a pixel for each render at once and, with four photos made one at a
/// time, at 34 (7.4 GB against 7.2 claimed at 32); at 6,000 px 30; a 16-bit job, whose held figure already includes the
/// render's own buffer, at 14 for one render. Rounded up.
const RENDER_TRANSIENT_8: u64 = 36;
const RENDER_TRANSIENT_16: u64 = 16;

/// Bytes a pixel of the source that a render decodes whole (a render larger than a preview, [`SourceLevel::Preview`]):
/// from the Nikon Z 9 raws of the same measurement (45.7 MP, 8-bit job, one render: 2.3 GB beyond the demo-photo
/// figure, four at once at 6,000 px: 1.8 GB each), 40 to 51; rounded up.
const SOURCE_BYTES: u64 = 56;

/// The source size, in pixels, a render is counted as decoding: as many as it has itself, at most this (the catalog's
/// own sizes aren't known where a job is first checked, nor how far a photo's own crop is cut in). So a render from a
/// small photo is counted high, and one from a photo larger than this, or cropped tightly, short.
const SOURCE_MAX_PIXELS: u64 = 64_000_000;

/// What one render in flight holds besides what the job keeps ([`RENDER_TRANSIENT_8`]), at the largest side `doc`
/// places at `dpi`, and the decode of the source it comes from where that is more than a preview. A job is claimed for
/// one of these at least, and for as many more as its grant has room for, which is how many renders it makes at once.
pub fn render_transient(doc: &Document, shapes: &Shapes, dpi: f32, depth: OutputDepth) -> u64 {
    let sizes = photo_sizes(doc, dpi, shapes);
    let pixels = sizes.values().map(|size| size.pixels).max().unwrap_or(0);
    let long = sizes.values().map(|size| size.side as u64).max().unwrap_or(0);
    render_transient_px(pixels, long, depth)
}

/// [`render_transient`] for one render of `pixels` pixels whose longest side is `long_side` (a render that is not
/// square), the source's own size not known.
pub fn render_transient_px(pixels: u64, long_side: u64, depth: OutputDepth) -> u64 {
    render_transient_from(pixels, long_side, 0, depth)
}

/// Bytes a pixel of a source that a render up to a preview decodes: measured 2026-12-18 (lab repo `tools/x5-exporters`,
/// the CLI on the CPU path) on 45.7 MP Nikon Z 9 raws: a render of 1,600 to 1,920 px peaked 13.7 to 16 bytes above
/// the transient a pixel of the source (the high end with a gallery's two images a photo). Rounded up.
const SOURCE_BYTES_SMALL: u64 = 16;

/// Bytes a pixel of a source that a render beyond a preview decodes, where the source's size is known: a 4,096 px
/// gallery image from the same raws peaked 31 bytes above the transient, a 3,840 × 2,160 filled frame 34 to 35. Rounded up with room.
/// Where the render is as large as the source, [`SOURCE_BYTES`] covers it.
const SOURCE_BYTES_BINNED: u64 = 40;

/// [`render_transient_px`] where the largest source it comes from has `source_px` pixels (0: not known): what a
/// movie, a slideshow or a gallery counts for its render in flight. Sources over [`SOURCE_MAX_PIXELS`] count short.
pub fn render_transient_from(pixels: u64, long_side: u64, source_px: u64, depth: OutputDepth) -> u64 {
    let per_pixel = if depth == OutputDepth::U16 { RENDER_TRANSIENT_16 } else { RENDER_TRANSIENT_8 };
    let source = source_px.min(SOURCE_MAX_PIXELS);
    let decoded = if long_side > SourceLevel::Preview.max_edge() as u64 {
        pixels.min(SOURCE_MAX_PIXELS).saturating_mul(SOURCE_BYTES).max(source.saturating_mul(SOURCE_BYTES_BINNED))
    } else {
        source.saturating_mul(SOURCE_BYTES_SMALL)
    };
    pixels.saturating_mul(per_pixel).saturating_add(decoded)
}

/// Renders made at once.
fn render_width() -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    return crate::cmd::publish::render_width();
    #[cfg(target_arch = "wasm32")]
    1
}

/// Disk left free beside a job's scratch files.
const DISK_SPARE: u64 = 1 << 30;

/// Whether keeping a job's renders on disk would let this computer do it.
#[derive(Debug, PartialEq)]
enum Disk {
    /// It would: the scratch space needed and the space there is.
    Offer { scratch: u64, free: u64 },
    /// It would, but the disk hasn't the room.
    NoRoom { scratch: u64, free: u64 },
    /// It wouldn't (or there is nowhere to put the files).
    NoUse,
}

/// What the disk can do for a job that memory can't hold; `free_space` is [`lcc_sysmem::free_disk_space`].
fn disk_for(
    doc: &Document,
    shapes: &Shapes,
    dpi: f32,
    depth: OutputDepth,
    output: JobOutput,
    budget: &JobBudget,
    root: Option<&std::path::Path>,
    free_space: &dyn Fn(&std::path::Path) -> Option<u64>,
) -> Disk {
    if depth != OutputDepth::U8 || matches!(output, JobOutput::Raster { .. }) {
        return Disk::NoUse;
    }
    let Some(root) = root else { return Disk::NoUse };
    let (memory, scratch) = spill_need(doc, shapes, dpi, output);
    if memory >= render_need(doc, shapes, dpi, depth, output) || !budget.ledger.fits(JobClass::Render, memory, &budget.machine, budget.override_bytes)
    {
        return Disk::NoUse;
    }
    // what a job that was cut off left doesn't count against this one
    crate::spill::sweep(root);
    let Some(free) = free_space(root) else { return Disk::NoUse };
    if scratch.saturating_add(DISK_SPARE) <= free { Disk::Offer { scratch, free } } else { Disk::NoRoom { scratch, free } }
}

/// [`precheck_job`] for a job that can keep its renders on disk: `Ok(true)` to do so (`asked`, and it helps),
/// `Ok(false)` to hold them; a refusal offers the disk where it would do, and where it was asked for without the
/// room says what is missing.
#[allow(clippy::too_many_arguments)]
pub fn precheck_print(
    doc: &Document,
    shapes: &Shapes,
    dpi: f32,
    depth: OutputDepth,
    output: JobOutput,
    budget: &JobBudget,
    root: Option<&std::path::Path>,
    asked: bool,
) -> std::result::Result<bool, PrepareError> {
    precheck_print_with(doc, shapes, dpi, depth, output, budget, root, asked, &lcc_sysmem::free_disk_space)
}

#[allow(clippy::too_many_arguments)]
fn precheck_print_with(
    doc: &Document,
    shapes: &Shapes,
    dpi: f32,
    depth: OutputDepth,
    output: JobOutput,
    budget: &JobBudget,
    root: Option<&std::path::Path>,
    asked: bool,
    free_space: &dyn Fn(&std::path::Path) -> Option<u64>,
) -> std::result::Result<bool, PrepareError> {
    match precheck_job(doc, shapes, dpi, depth, output, budget) {
        Ok(()) => Ok(false),
        Err(PrepareError::Refusal(mut refusal)) => {
            match disk_for(doc, shapes, dpi, depth, output, budget, root, free_space) {
                Disk::Offer { .. } if asked => return Ok(true),
                Disk::Offer { scratch, free } => refusal.advice.push(Advice::UseDisk { scratch_bytes: scratch, free_bytes: free }),
                Disk::NoRoom { scratch, free } if asked => {
                    refusal.advice.push(Advice::FreeDiskSpace { needed_bytes: scratch.saturating_add(DISK_SPARE), free_bytes: free });
                }
                Disk::NoRoom { .. } | Disk::NoUse => {}
            }
            Err(PrepareError::Refusal(refusal))
        }
        Err(e) => Err(e),
    }
}

/// Whether the call asks to keep its renders on disk (`spill`).
pub fn spill_asked(p: &Value) -> Result<bool> {
    match p.get("spill") {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| EngineError::Other("`spill` must be true or false".into())),
    }
}

/// How many photos would have to be rendered larger than one can be, so print below `dpi`.
fn below_resolution(doc: &Document, shapes: &Shapes, dpi: f32) -> u64 {
    let k = f64::from(dpi / lcc_layout::PT_PER_INCH);
    let mut over: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for c in doc.pages.iter().flat_map(|p| &p.cells) {
        if let CellKind::Photo(p) = &c.kind
            && let Some(id) = &p.photo
            && wanted_side(p, shapes.get(id), f64::from(c.rect.w), f64::from(c.rect.h), k) > MAX_SIDE
        {
            over.insert(id);
        }
    }
    over.len() as u64
}

fn below_resolution_warning(doc: &Document, shapes: &Shapes, dpi: f32) -> Option<String> {
    let n = below_resolution(doc, shapes, dpi);
    (n > 0).then(|| format!("{n} photo(s) print below the resolution asked for: a photo is rendered at most {MAX_SIDE} pixels on its long side"))
}

/// Render jobs admitted against the memory pool, ready to run.
pub struct Prepared {
    jobs: Vec<(String, RenderJob)>,
    infos: HashMap<String, PhotoInfo>,
    claim: Claim,
    warning: Option<String>,
    finish: Option<PrintFinish>,
    scratch: Option<crate::spill::Scratch>,
    /// Renders made at once: as many as the claim has room for, up to this computer's own width.
    width: usize,
    /// What the claim holds, in bytes.
    held: u64,
}

impl Prepared {
    /// Has each render finished for print as it is made.
    pub fn set_finish(&mut self, finish: PrintFinish) {
        self.finish = Some(finish);
    }

    /// Distinct photos to render.
    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// What the output should say about these renders ([`PreparedPhotos::warning`]).
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }
}

/// Why a job's renders were not prepared.
#[derive(Debug)]
pub enum PrepareError {
    /// The computer can't hold it.
    Refusal(Refusal),
    Failed(String),
}

impl PrepareError {
    /// As the engine's error: a refusal is [`EngineError::ResourceLimit`], saying what `what` needs and how it can
    /// need less (`shrink`); anything else is [`EngineError::Other`] with its message.
    pub fn into_engine(self, what: &str, shrink: &str) -> EngineError {
        match self {
            Self::Refusal(refusal) => {
                let msg = crate::job_memory::refusal_message(what, shrink, &refusal);
                EngineError::ResourceLimit { refusal, msg }
            }
            Self::Failed(msg) => EngineError::Other(msg),
        }
    }

    /// As a message for a caller that has only text: a refusal says what `what` needs and how it can need less.
    pub fn into_message(self, what: &str, shrink: &str) -> String {
        match self {
            Self::Refusal(refusal) => crate::job_memory::refusal_message(what, shrink, &refusal),
            Self::Failed(msg) => msg,
        }
    }
}

/// Why renders stopped before the end.
#[derive(Debug, PartialEq, Eq)]
pub enum RenderStop {
    Cancelled,
    /// The system ran critically short of memory and the stop is on ([`crate::pressure_watch::CRITICAL_STOPS_JOB`]):
    /// nothing was written. The refusal says what the job held.
    Pressure(Refusal),
    Failed(String),
}

impl std::fmt::Display for RenderStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("cancelled before every photo was rendered"),
            Self::Pressure(_) => f.write_str("stopped because the computer ran short of memory; nothing was written"),
            Self::Failed(why) => f.write_str(why),
        }
    }
}

impl std::fmt::Display for PrepareError {
    /// A refusal as the figures it holds, without a job's name (a caller that names the job uses
    /// [`PrepareError::into_message`]).
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refusal(r) => write!(
                f,
                "the computer cannot hold this job: it needs about {} MB and can give it {} MB",
                crate::job_memory::needed_mb(r.needed),
                r.granted >> 20
            ),
            Self::Failed(msg) => f.write_str(msg),
        }
    }
}

impl From<String> for PrepareError {
    fn from(msg: String) -> Self {
        Self::Failed(msg)
    }
}

impl From<&str> for PrepareError {
    fn from(msg: &str) -> Self {
        Self::Failed(msg.to_string())
    }
}

impl From<RenderStop> for PrepareError {
    /// A stop for memory is the refusal it carries; anything else is a failure with its message.
    fn from(stop: RenderStop) -> Self {
        match stop {
            RenderStop::Pressure(refusal) => Self::Refusal(refusal),
            other => Self::Failed(other.to_string()),
        }
    }
}

/// The refusal of a job stopped for memory part way, which held `held` bytes.
fn pressure_stop(held: u64) -> Refusal {
    Refusal {
        needed: held,
        granted: held,
        basis: crate::refusal::Basis::PressureStop,
        holder: Some(crate::refusal::Holder::Pressure),
        advice: vec![Advice::CloseOtherApps],
    }
}

/// Refuses a job this computer can't hold, without reserving anything: asked before the person is asked about the job
/// or about a file name.
pub fn precheck_job(
    doc: &Document,
    shapes: &Shapes,
    dpi: f32,
    depth: OutputDepth,
    output: JobOutput,
    budget: &JobBudget,
) -> std::result::Result<(), PrepareError> {
    let need = render_need(doc, shapes, dpi, depth, output);
    budget.ledger.precheck(JobClass::Render, need, &budget.machine, budget.override_bytes).map_err(PrepareError::Refusal)
}

/// The review a print of `doc` at `dpi` is confirmed with, or `None` for one small enough to run unasked.
pub fn review_of(
    s: &Session,
    doc: &Document,
    dpi: f32,
    destination: lcc_print::job::Destination,
    copies: u32,
    basis: SelectionBasis,
) -> Option<Review> {
    let photos: std::collections::HashSet<&str> = doc
        .pages
        .iter()
        .flat_map(|p| &p.cells)
        .filter_map(|c| match &c.kind {
            CellKind::Photo(p) => p.photo.as_deref(),
            _ => None,
        })
        .collect();
    lcc_print::review::review(&ReviewInput {
        destination,
        copies,
        page_size: doc.page.size,
        photos: photos.len() as u64,
        pages: doc.pages.len() as u64,
        library_size: s.catalog.photos().count() as u64,
        basis,
        reduced: below_resolution(doc, &photo_shapes(s, doc), dpi),
        area_limit_mm2: s.print_confirm_area_mm2,
    })
}

/// Lets a job through that needs no confirmation, or whose call carries the review it was shown
/// (`confirmReview`, the whole of it: a figure that changed since asks again, and a bare yes is refused).
pub fn confirmed(p: &Value, review: Option<Review>) -> Result<()> {
    let Some(review) = review else { return Ok(()) };
    if let Some(given) = p.get("confirmReview").filter(|v| !v.is_null()) {
        let given: Review = serde_json::from_value(given.clone())
            .map_err(|_| EngineError::Other("`confirmReview` must be the whole review the refusal carried (errorData), not a yes".into()))?;
        if review.answered_by(&given) {
            return Ok(());
        }
    }
    let area = if review.paper_area_mm2 > 0 { format!(", {:.1} m² of paper", review.paper_area_mm2 as f64 / 1e6) } else { String::new() };
    let msg = format!(
        "this job is large and waits for a yes: {} photos on {} pages, {} sheets{area}; run it again with `confirmReview` set to the review (errorData)",
        review.photos, review.pages, review.sheets
    );
    Err(EngineError::NeedsConfirmation { question: crate::import_question::Question::Print(review), msg })
}

/// Render jobs for every photo `doc` places, each at the largest size a cell needs at `dpi`, once the memory the job
/// will hold ([`render_need`]) is claimed from `budget` for `owner`.
pub fn prepare_jobs(
    s: &mut Session,
    doc: &Document,
    dpi: f32,
    output: JobOutput,
    budget: &JobBudget,
    owner: &'static str,
) -> std::result::Result<Prepared, PrepareError> {
    prepare_jobs_depth(s, doc, dpi, OutputDepth::U8, output, budget, owner)
}

/// [`prepare_jobs`] at `depth` ([`OutputDepth::U16`] keeps a 16-bit render of each photo too).
pub fn prepare_jobs_depth(
    s: &mut Session,
    doc: &Document,
    dpi: f32,
    depth: OutputDepth,
    output: JobOutput,
    budget: &JobBudget,
    owner: &'static str,
) -> std::result::Result<Prepared, PrepareError> {
    prepare(s, doc, dpi, depth, output, budget, owner, None)
}

/// [`prepare_jobs`] for a job whose renders go to scratch files under `root` ([`precheck_print`] said to).
pub fn prepare_jobs_on_disk(
    s: &mut Session,
    doc: &Document,
    dpi: f32,
    output: JobOutput,
    budget: &JobBudget,
    owner: &'static str,
    root: &std::path::Path,
) -> std::result::Result<Prepared, PrepareError> {
    prepare(s, doc, dpi, OutputDepth::U8, output, budget, owner, Some(root))
}

/// [`prepare_jobs_depth`], or [`prepare_jobs_on_disk`] under the session's scratch folder when `spill` is true (the answer
/// of [`precheck_print`]) and the session has one: the one place a print, a page render to PDF and a contact sheet choose
/// how their renders are held (a JPEG or PNG page render and a book export hold theirs in memory, by design).
///
/// `spill` is only ever offered for 8-bit output ([`precheck_print`] says `NoUse` otherwise), and renders kept on disk are
/// 8-bit: `depth` is not used when they are. A `spill` with no scratch folder to spill to is a job held in memory (the
/// precheck is what refuses a job the computer cannot hold in memory).
#[allow(clippy::too_many_arguments)]
pub fn prepare_jobs_spilling(
    s: &mut Session,
    doc: &Document,
    dpi: f32,
    depth: OutputDepth,
    output: JobOutput,
    budget: &JobBudget,
    owner: &'static str,
    spill: bool,
) -> std::result::Result<Prepared, PrepareError> {
    match s.scratch_dir.clone().filter(|_| spill) {
        Some(root) => prepare_jobs_on_disk(s, doc, dpi, output, budget, owner, &root),
        None => prepare_jobs_depth(s, doc, dpi, depth, output, budget, owner),
    }
}

#[allow(clippy::too_many_arguments)]
fn prepare(
    s: &mut Session,
    doc: &Document,
    dpi: f32,
    depth: OutputDepth,
    output: JobOutput,
    budget: &JobBudget,
    owner: &'static str,
    spill: Option<&std::path::Path>,
) -> std::result::Result<Prepared, PrepareError> {
    let shapes = photo_shapes(s, doc);
    let sizes = photo_sizes(doc, dpi, &shapes);
    if sizes.len() > MAX_PHOTOS {
        return Err(PrepareError::Failed(format!("a layout renders at most {MAX_PHOTOS} photos")));
    }
    let need = match spill {
        Some(_) => spill_need(doc, &shapes, dpi, output).0,
        None => render_need(doc, &shapes, dpi, depth, output),
    };
    let at_once = sizes.len().min(render_width()).max(1);
    let each = render_transient(doc, &shapes, dpi, if spill.is_some() { OutputDepth::U8 } else { depth });
    let (claim, more) = budget
        .ledger
        .try_claim_up_to(JobClass::Render, need, each, (at_once - 1) as u64, owner, &budget.machine, budget.override_bytes)
        .map_err(PrepareError::Refusal)?;
    let width = usize::try_from(more).unwrap_or(usize::MAX).saturating_add(1);
    let held = need.saturating_add(more.saturating_mul(each));
    let scratch = spill.map(crate::spill::Scratch::create).transpose().map_err(PrepareError::Failed)?;
    let mut jobs = Vec::with_capacity(sizes.len());
    let mut infos = HashMap::new();
    let numbers = photo_numbers(doc);
    for (key, size) in sizes {
        let id = PhotoId(key.parse::<u64>().map_err(|_| PrepareError::Failed(format!("{key:?} is not a photo id")))?);
        let photo = s.catalog.photo(id).ok_or_else(|| PrepareError::Failed(format!("no photo {key}")))?;
        infos.insert(key.clone(), photo_info_at(&s.catalog, photo, doc.text_codes, numbers.get(key.as_str()).copied().unwrap_or(0)));
        let name = photo.file_name.clone();
        let job = s
            .export_job(id, size.side, size.side, OutputSpace::Srgb, depth)
            .map_err(|why| PrepareError::Failed(crate::export::per_file(&name, &why)))?;
        jobs.push((key, job));
    }
    Ok(Prepared { jobs, infos, claim, warning: below_resolution_warning(doc, &shapes, dpi), finish: None, scratch, width, held })
}

/// Runs the jobs from [`prepare_jobs`].
pub fn run_jobs(prepared: Prepared) -> std::result::Result<PreparedPhotos, RenderStop> {
    run_jobs_until(prepared, &|| false)
}

/// [`run_jobs`] that stops between its batches of renders once `stopped()` says so (a print's
/// row cancelled).
pub fn run_jobs_until(prepared: Prepared, stopped: &(dyn Fn() -> bool + Sync)) -> std::result::Result<PreparedPhotos, RenderStop> {
    run_jobs_counted(prepared, &|_| !stopped())
}

/// [`run_jobs`] that calls `go(done)` with the photos rendered so far before each batch of
/// renders and once at the end; a `false` stops it. It never pauses for memory ([`Watch::sync`]).
pub fn run_jobs_counted(prepared: Prepared, go: &(dyn Fn(usize) -> bool + Sync)) -> std::result::Result<PreparedPhotos, RenderStop> {
    run_jobs_watched(prepared, go, &Watch::sync())
}

/// [`run_jobs_watched`] for a run that shows itself on an activity row: it goes on until `watch.cancelled` says stop, and
/// when the renders are done it clears the note the last look at memory may have left on the row (it is stale then). A
/// contact sheet's own run ([`ContactSheetWork::run_watched`]) goes on to make the PDF before the note is stale, and
/// clears it itself ([`Watch::clear`]).
pub fn run_jobs_on_row(prepared: Prepared, watch: &Watch<'_>) -> std::result::Result<PreparedPhotos, RenderStop> {
    let photos = run_jobs_watched(prepared, &|_| !(watch.cancelled)(), watch)?;
    watch.clear();
    Ok(photos)
}

/// [`run_jobs_counted`] that also looks at the system's memory pressure before each batch ([`crate::pressure_watch`]):
/// it can pause, say so through `watch`, and stop with nothing written.
pub fn run_jobs_watched(
    prepared: Prepared,
    go: &(dyn Fn(usize) -> bool + Sync),
    watch: &Watch<'_>,
) -> std::result::Result<PreparedPhotos, RenderStop> {
    let Prepared { jobs, infos, claim, warning, finish, scratch, width, held } = prepared;
    let mut gate = Gate::new(watch.policy);
    let mut disk = scratch.map(|scratch| {
        scratch.sweep_others();
        DiskPhotos { scratch, files: HashMap::new(), last: Default::default(), failed: Default::default() }
    });
    let mut count = 0usize;
    let stopped = |done: usize| !go(done);
    // a few renders at once (P6.1: a contact sheet's 20 photos one by one took 8 s)
    let width = width.clamp(1, render_width());
    let mut images = HashMap::new();
    let mut deep = HashMap::new();
    let mut jobs = jobs.into_iter().peekable();
    type Done = std::result::Result<(Rgba8, Option<lcc_pipeline::DeepImage>), String>;
    let run = |j: RenderJob| -> Done { j.run().rendered.map(|r| (r.image, r.deep)) };
    while jobs.peek().is_some() {
        if stopped(count) {
            return Err(RenderStop::Cancelled);
        }
        checkpoint(&mut gate, watch).map_err(|halt| match halt {
            Halt::Cancelled => RenderStop::Cancelled,
            Halt::Pressure => RenderStop::Pressure(pressure_stop(held)),
        })?;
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
            let (mut image, d) = image.map_err(|why| {
                // the file name, which a person can look for, rather than the library's number for the photo
                let name = infos.get(&key).map_or(key.as_str(), |i| i.filename.as_str());
                RenderStop::Failed(crate::export::per_file(&name, &why))
            })?;
            if let Some(finish) = &finish {
                finish.apply8(&mut image);
            }
            count = count.saturating_add(1);
            if let Some(disk) = &mut disk {
                disk.files.insert(key, disk.scratch.store(&image).map_err(RenderStop::Failed)?);
                continue;
            }
            if let Some(d) = d
                && let lcc_pipeline::DeepSamples::U16(data) = d.samples
            {
                let mut rgb = lcc_layout::render::Rgb16 { width: d.width, height: d.height, data };
                if rgb.is_valid() {
                    if let Some(finish) = &finish {
                        finish.apply16(&mut rgb);
                    }
                    deep.insert(key.clone(), rgb);
                }
            }
            images.insert(key, image);
        }
    }
    if stopped(count) {
        return Err(RenderStop::Cancelled);
    }
    Ok(PreparedPhotos { images, infos, deep, claim: Some(claim), warning, disk })
}

/// Renders every page of `doc` with catalog photos.
pub fn render_document(
    s: &mut Session,
    doc: &Document,
    opt: &RenderOptions,
    budget: &JobBudget,
) -> std::result::Result<(Vec<Rendered>, Option<String>, Option<Claim>), PrepareError> {
    render_counted(s, doc, &page_counts(doc), opt, budget)
}

/// [`render_document`] with each page's `{Page}` and `{Pages}` given ([`page_counts`]).
fn render_counted(
    s: &mut Session,
    doc: &Document,
    counts: &[(usize, usize)],
    opt: &RenderOptions,
    budget: &JobBudget,
) -> std::result::Result<(Vec<Rendered>, Option<String>, Option<Claim>), PrepareError> {
    let failed = |e: String| PrepareError::Failed(e);
    doc.validate().map_err(|e| failed(e.to_string()))?;
    let output = JobOutput::Raster { bleed: opt.include_bleed };
    let prepared = prepare_jobs(s, doc, opt.dpi, output, budget, "page render")?;
    let mut photos = run_jobs(prepared).map_err(PrepareError::from)?;
    let text = shaped_text(doc.kind);
    let pages = doc
        .pages
        .iter()
        .zip(counts)
        .map(|(p, &(page, pages))| {
            render_page(&doc.page, p, &photos, &text, &RenderOptions { page, pages, text_codes: doc.text_codes, ..*opt })
                .map_err(|e| failed(e.to_string()))
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    // (the claim goes with the page bitmaps, which the caller still holds)
    Ok((pages, photos.warning().map(str::to_string), photos.take_claim()))
}

/// The type engine a render of a `kind` layout uses. A book names its fonts and is drawn with the installed ones, as
/// its preview and export are (a family the computer lacks falls back in all three alike); a print is drawn with the
/// bundled fonts only, the same everywhere. The web has no installed fonts to ask.
fn shaped_text(kind: CreationKind) -> lcc_print::text::ShapedText {
    #[cfg(not(target_arch = "wasm32"))]
    if kind == CreationKind::Book {
        return lcc_print::text::ShapedText::with_system_fonts();
    }
    let _ = kind;
    lcc_print::text::ShapedText::new()
}

/// The `{Page}` and `{Pages}` of each page of a render of `doc`, which the tokens in its text cells name. A print
/// counts every page. A book counts its interior pages only, as its export does: a cover is page 0, the first
/// interior page 1, and the count is the interior pages (a book whose layout cannot be read back as one is counted
/// like a print).
pub fn page_counts(doc: &Document) -> Vec<(usize, usize)> {
    let n = doc.pages.len();
    let plain = || (1..=n).map(|i| (i, n)).collect();
    if doc.kind != CreationKind::Book {
        return plain();
    }
    let Ok(restored) = lcc_book::layoutdoc::restore(doc, "") else { return plain() };
    let book = restored.book;
    (0..n)
        .map(|i| match lcc_book::layoutdoc::page_of(&book, i) {
            Some(lcc_book::PageRef::Page(p)) => (p.saturating_add(1), book.pages.len()),
            _ => (0, book.pages.len()),
        })
        .collect()
}

/// What `print.render` and `book.render` answer when their renders are not admitted or prepared.
fn render_refused(command: &str, e: PrepareError) -> EngineError {
    match e.into_engine("this render", "use a lower dpi, or fewer pages or photos") {
        EngineError::Other(msg) => bad(command, msg),
        e => e,
    }
}

/// Every creation kind.
const KINDS: [CreationKind; 4] = [CreationKind::Print, CreationKind::Book, CreationKind::Slideshow, CreationKind::Web];

/// The catalog name of a creation kind (`Creation::kind`): the one table of the names, which [`kind_of`] reads back.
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

/// The Print module's built-in template of this name: the one set of print templates, for scripts as for the module.
fn print_template(name: &str) -> Option<lcc_print::PrintSettings> {
    lcc_print::job::builtin_templates().into_iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, s)| s)
}

/// Every built-in template: the print ones laid out with no photo, then the other kinds'.
fn all_templates() -> Vec<Template> {
    let print = lcc_print::job::builtin_templates();
    let print = print.into_iter().filter_map(|(name, s)| Some(Template { name, builtin: true, document: s.build(&[]).ok()? }));
    print.chain(builtin_templates()).collect()
}

/// The document a call describes: `document` (layout JSON object), or `template` (a built-in's
/// name) filled with the call's photos (`ids`, else the selection).
fn document_from(s: &Session, c: &str, p: &Value, kind: Option<CreationKind>) -> Result<Document> {
    let doc = if let Some(d) = p.get("document") {
        let text = serde_json::to_string(d).map_err(|e| bad(c, e.to_string()))?;
        let mut doc = Document::from_json(&text).map_err(|e| bad(c, e.to_string()))?;
        // a book's layout carries the book, whose rules its codes follow; a print's settings say theirs, also when
        // the script gives its own pages beside them
        let of_print = || {
            let settings = doc.settings.as_ref().filter(|_| doc.kind == CreationKind::Print)?;
            serde_json::from_value::<TextCodes>(settings.get("textCodes")?.clone()).ok()
        };
        if let Some(codes) = lcc_book::layoutdoc::carried_text_codes(&doc).or_else(of_print) {
            doc.text_codes = codes;
        }
        doc
    } else {
        let name = p.get("template").and_then(Value::as_str).ok_or_else(|| bad(c, "give a `template` name or a `document`"))?;
        let repeat = flag_param(c, p, "repeatOne")?;
        if let Some(mut settings) = print_template(name) {
            settings.image.repeat_one |= repeat;
            let settings = serde_json::to_value(&settings).map_err(|e| bad(c, e.to_string()))?;
            print_document(c, &settings, &s.targets(p)?)?
        } else {
            let t = find_template(name).ok_or_else(|| bad(c, format!("no template named {name:?} (see layout.templates)")))?;
            let ids: Vec<String> = s.targets(p)?.into_iter().map(|id| id.0.to_string()).collect();
            t.instantiate(&ids, repeat).map_err(|e| bad(c, e.to_string()))?
        }
    };
    if let Some(k) = kind
        && doc.kind != k
    {
        return Err(bad(c, format!("this is a {} layout, not a {}", kind_name(doc.kind), kind_name(k))));
    }
    // a saved print's document is its settings: its pages are built from them and the photos asked for
    if doc.kind == CreationKind::Print
        && doc.pages.is_empty()
        && let Some(settings) = &doc.settings
    {
        if p.get("ids").is_some_and(|v| !v.is_null()) {
            return print_document(c, settings, &s.targets(p)?);
        }
        // never the selection in their place: only a Custom Package with every cell filled needs none
        let built = print_document(c, settings, &[])?;
        if built.pages.iter().flat_map(|page| page.photo_cells()).any(|cell| cell.photo.is_none()) {
            return Err(bad(c, "this saved print's document names no photos: give `ids` (`creation.get` returns them as `photos`)"));
        }
        return Ok(built);
    }
    Ok(doc)
}

fn templates(_: &mut Session, p: &Value) -> Result<Value> {
    let kind = kind_param("layout.templates", p)?;
    let list: Vec<Value> = all_templates()
        .into_iter()
        .filter(|t| kind.is_none_or(|k| t.document.kind == k))
        .map(|t| {
            let slots: usize = t.document.pages.iter().map(|p| p.photo_cells().count()).sum();
            json!({"name": t.name, "kind": kind_name(t.document.kind), "builtin": t.builtin, "pages": t.document.pages.len(), "photoCells": slots, "page": {"w": t.document.page.size.w, "h": t.document.page.size.h}})
        })
        .collect();
    Ok(json!({"templates": list}))
}

/// What a page render writes, told by the end of its path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PageFile {
    Pdf,
    Png,
    Jpeg,
}

/// The [`PageFile`] `path` names: `.pdf`, `.png`, `.jpg` / `.jpeg` / `.jpe` (in any case) or no extension, which is
/// JPEG. Any other extension is refused: JPEG bytes under a `.tif` name are a file nothing reads as what it says.
fn page_file(path: &str) -> std::result::Result<PageFile, String> {
    let ext = crate::export::split_file_name(path).2.map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("pdf") => Ok(PageFile::Pdf),
        Some("png") => Ok(PageFile::Png),
        None | Some("" | "jpg" | "jpeg" | "jpe") => Ok(PageFile::Jpeg),
        Some(other) => Err(format!("a \".{other}\" file can't be written: give a path ending in .jpg, .png or .pdf")),
    }
}

/// The layout a render of `doc` draws from. A saved book whose cells are still the ones its carried book produces is
/// drawn where the book's own pages and export put things (bleed and empty slots included); what a layout cannot say is
/// named in the second value. Any other layout is drawn as it is.
fn as_drawn(doc: Document, bleed: bool, guides: bool) -> (Document, Option<String>) {
    if doc.kind != CreationKind::Book {
        return (doc, None);
    }
    match lcc_book::layoutdoc::restore(&doc, "") {
        Ok(r) if r.fidelity == lcc_book::layoutdoc::Fidelity::Exact => {
            let left = lcc_book::layoutdoc::not_in_layout(&r.book).map(|what| format!("not drawn here (book.export draws them): {what}"));
            (lcc_book::layoutdoc::render_layout(&r.book, bleed, guides), left)
        }
        _ => (doc, None),
    }
}

fn render_cmd(s: &mut Session, p: &Value, c: &str, kind: CreationKind) -> Result<Value> {
    let doc = document_from(s, c, p, Some(kind))?;
    let path = p.get("path").and_then(Value::as_str).filter(|v| !v.trim().is_empty()).ok_or_else(|| bad(c, "missing path"))?;
    let dpi = match p.get("dpi") {
        None | Some(Value::Null) => 150.0,
        Some(v) => v.as_f64().ok_or_else(|| bad(c, "dpi must be a number"))? as f32,
    };
    if !(dpi.is_finite() && dpi > 0.0) {
        return Err(bad(c, "dpi must be a positive number"));
    }
    let file = page_file(path).map_err(|e| bad(c, e))?;
    let opt = RenderOptions { dpi, include_bleed: flag_param(c, p, "bleed")?, show_guides: flag_param(c, p, "guides")?, ..RenderOptions::default() };
    let crop_marks = flag_param(c, p, "cropMarks")?;
    let as_bad = |e: EngineError| match e {
        EngineError::Other(msg) => bad(c, msg),
        e => e,
    };
    // (only a print to PDF uses it, but a wrong value is an error everywhere)
    let asked = spill_asked(p).map_err(as_bad)?;
    // (on the document as given: its cell numbers are the caller's)
    check_photos(s, &doc).map_err(|e| bad(c, e))?;
    // the pages are numbered from the document as given too
    let counts = page_counts(&doc);
    // (a PDF page always has its bleed)
    let (doc, not_drawn) = as_drawn(doc, opt.include_bleed || file == PageFile::Pdf, opt.show_guides);
    // one reading of the machine, for the check and the claim
    let budget = JobBudget::here(s.job_memory_override, None);
    // a large print is asked about, once the computer is known to hold it (books have their own page limit)
    let mut spill = false;
    if kind == CreationKind::Print {
        let pdf = file == PageFile::Pdf;
        let (at, output) = if pdf {
            (dpi.clamp(lcc_print::job::MIN_DPI, lcc_print::job::MAX_DPI), JobOutput::Pdf)
        } else {
            (dpi, JobOutput::Raster { bleed: opt.include_bleed })
        };
        let destination = if pdf { lcc_print::job::Destination::Pdf } else { lcc_print::job::Destination::Jpeg };
        let named = p.get("ids").is_some() || p.get("document").is_some() || !s.selection.ids.is_empty();
        let basis = if named { SelectionBasis::Selection } else { SelectionBasis::AllVisible };
        let review = review_of(s, &doc, at, destination, 1, basis);
        let shapes = photo_shapes(s, &doc);
        if pdf {
            spill = precheck_print(&doc, &shapes, at, OutputDepth::U8, output, &budget, s.scratch_dir.as_deref(), asked)
                .map_err(|e| render_refused(c, e))?;
        } else if review.is_some() {
            precheck_job(&doc, &shapes, at, OutputDepth::U8, output, &budget).map_err(|e| render_refused(c, e))?;
        }
        confirmed(p, review).map_err(as_bad)?;
    }
    if file == PageFile::Pdf {
        // vector PDF: photos at `dpi` (36–1200), shaped text with embedded fonts, optional crop marks.
        // The call has no print settings, so its page is a Single Image: `cropMarks` always applies.
        s.check_write_target(path).map_err(|e| bad(c, e))?;
        let mut settings = lcc_print::PrintSettings::default();
        settings.job.dpi = dpi.clamp(lcc_print::job::MIN_DPI, lcc_print::job::MAX_DPI);
        settings.options.crop_marks = crop_marks;
        let prepared = prepare_jobs_spilling(s, &doc, settings.job.dpi, OutputDepth::U8, JobOutput::Pdf, &budget, "page render", spill)
            .map_err(|e| render_refused(c, e))?;
        let photos = run_jobs(prepared).map_err(|e| render_refused(c, e.into()))?;
        let mut out = lcc_print::output::to_pdf(
            &doc,
            &settings,
            &photos,
            &shaped_text(doc.kind),
            &lcc_print::output::PdfOptions { page_counts: counts, ..Default::default() },
            &mut |_, _| true,
        )
        .map_err(|e| bad(c, e.to_string()))?;
        out.warnings.extend(photos.warning().map(str::to_string));
        out.warnings.extend(not_drawn);
        let bytes = out.files.into_iter().next().ok_or_else(|| bad(c, "the PDF was not written"))?;
        // checked again: the render took a while
        s.check_write_target(path).map_err(|e| bad(c, e))?;
        crate::export::write_file(path, &bytes).map_err(|e| bad(c, e))?;
        return Ok(json!({"pages": [{"path": path, "pages": out.pages, "bytes": bytes.len()}], "warnings": out.warnings}));
    }
    // refused here, before any photo is rendered (`render_page` checks it after them)
    if dpi > lcc_layout::render::MAX_DPI {
        return Err(bad(c, format!("dpi must be at most {} for JPEG and PNG pages", lcc_layout::render::MAX_DPI)));
    }
    let format = if file == PageFile::Png { ExportFormat::Png } else { ExportFormat::Jpeg };
    let (pages, warning, _claim) = render_counted(s, &doc, &counts, &opt, &budget).map_err(|e| render_refused(c, e))?;
    // every file is checked before the first is written: a page numbered onto an original leaves no partial set
    let targets = page_paths(path, pages.len(), 3, None);
    for target in &targets {
        s.check_write_target(target).map_err(|e| bad(c, e))?;
    }
    let mut written = Vec::new();
    let mut warnings: Vec<String> = warning.into_iter().chain(not_drawn).collect();
    for (page, target) in pages.iter().zip(targets) {
        let bytes = encode_image(&page.image, &ExportOptions { format, quality: 92, ..Default::default() }).map_err(|e| bad(c, e))?;
        crate::export::write_file(&target, &bytes).map_err(|e| bad(c, e))?;
        warnings.extend(page.warnings.iter().cloned());
        written.push(json!({"path": target, "width": page.image.width, "height": page.image.height}));
    }
    Ok(json!({"pages": written, "warnings": warnings}))
}

/// The file of page `page` (1-based) of a numbered set: `path` with `-NN` before its extension,
/// the number padded with zeros to `width` digits. The one rule for every page file the app
/// writes (`print.render`, the Print module's JPEG destination):
/// - the extension is what follows the last dot of the file name (the part after the last `/` or
///   `\`), so a dot in a folder name is not an extension (`/a.b/out` → `/a.b/out-001`);
/// - a leading dot is part of the name, not an extension (`.hidden` → `.hidden-001`, `.jpg` →
///   `.jpg-001`), and a name with no dot or none after the folder (`out`, `dir/`) has none;
/// - the extension keeps its case (`x.JPG` → `x-002.JPG`) and only its last part counts
///   (`a.tar.gz` → `a.tar-005.gz`);
/// - a name ending in a dot has an empty extension: it becomes `default_ext` when given
///   (`Print.` → `Print-1.jpg`), else stays empty (`x.` → `x-001.`);
/// - a name without an extension gets `default_ext` when given, else none.
pub fn numbered_page_path(path: &str, page: usize, width: usize, default_ext: Option<&str>) -> String {
    // the split is the library's own (`split_file_name`: the folder, then `safe_file::split_extension`)
    let (folder, stem, ext) = crate::export::split_file_name(path);
    let ext = match (ext, default_ext) {
        (Some(""), Some(d)) | (None, Some(d)) => Some(d),
        (e, _) => e,
    };
    match ext {
        Some(e) => format!("{folder}{stem}-{page:0width$}.{e}"),
        None => format!("{folder}{stem}-{page:0width$}"),
    }
}

/// The files `pages` pages are written to: `path` itself for one page, else
/// [`numbered_page_path`] of each page (1 to `pages`).
pub fn page_paths(path: &str, pages: usize, width: usize, default_ext: Option<&str>) -> Vec<String> {
    if pages == 1 {
        return vec![path.to_string()];
    }
    (1..=pages).map(|n| numbered_page_path(path, n, width, default_ext)).collect()
}

/// A call's `kind` parameter: `None` when absent or null; anything but the name of a kind is an error.
fn kind_param(c: &str, p: &Value) -> Result<Option<CreationKind>> {
    match p.get("kind") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_str().and_then(kind_of).map(Some).ok_or_else(|| bad(c, format!("unknown kind {v} (print, book, slideshow or web)"))),
    }
}

/// The kind `creation.save` makes: `kind`, else the one its `document` or `template` is. Never assumed: a call that
/// says nothing about it is refused, not saved as a print.
fn creation_kind(c: &str, p: &Value) -> Result<CreationKind> {
    if let Some(k) = kind_param(c, p)? {
        return Ok(k);
    }
    let of_document = || p.get("document")?.get("kind")?.as_str().and_then(kind_of);
    let of_template = || {
        let name = p.get("template")?.as_str()?;
        print_template(name).map(|_| CreationKind::Print).or_else(|| find_template(name).map(|t| t.document.kind))
    };
    of_document().or_else(of_template).ok_or_else(|| bad(c, "missing kind (print, book, slideshow or web)"))
}

/// A yes-or-no parameter: false when absent or null, an error for anything that is not `true` or `false`.
fn flag_param(c: &str, p: &Value, key: &str) -> Result<bool> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(false),
        Some(v) => v.as_bool().ok_or_else(|| bad(c, format!("`{key}` must be true or false, not {v}"))),
    }
}

fn save(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "creation.save";
    let kind = creation_kind(c, p)?;
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or_else(|| bad(c, "missing name"))?;
    if settings_kind(kind) && p.get("document").is_none() && p.get("template").is_none() {
        let settings = with_text_codes(p.get("settings").cloned().unwrap_or_else(|| json!({})), None);
        let (photos, missing) = in_library(s, s.targets(p)?);
        let id = save_settings(s, kind, name, settings, photos)?;
        return Ok(with_missing(json!({"id": id.0, "kind": kind_name(kind), "pages": 0}), missing));
    }
    let (mut doc, missing) = match p.get("settings") {
        // a saved print from the module's settings, as `creation.save` of a slideshow is from its own
        Some(settings) if kind == CreationKind::Print && p.get("document").is_none() && p.get("template").is_none() => {
            let (ids, missing) = in_library(s, s.targets(p)?);
            (print_document(c, &with_text_codes(settings.clone(), None), &ids)?, missing)
        }
        _ => {
            refuse_both_copies(c, p, kind)?;
            (document_from(s, c, p, Some(kind))?, 0)
        }
    };
    if settings_kind(kind) && doc.settings.is_none() {
        return Err(bad(c, format!("the document has no settings: a {} is its settings", kind_name(kind))));
    }
    let photos = placed_photos(s, c, &doc)?;
    let pages = doc.pages.len();
    keep_one_copy(&mut doc);
    let document = doc.to_json().map_err(|e| bad(c, e.to_string()))?;
    let id = s.catalog.alloc_album_id();
    let album = Album { photos, creation: Some(Creation { kind: kind_name(kind).into(), document }), ..Album::new(id, name) };
    s.commit(&format!("Save {}", kind.label()), Op::AddAlbum { album })?;
    Ok(with_missing(json!({"id": id.0, "kind": kind_name(kind), "pages": pages}), missing))
}

/// The settings stored with creation `id` (`null` for none).
fn held_settings(s: &Session, id: AlbumId) -> Value {
    creations_of(s, None).into_iter().find(|c| c.id == id).map(|c| c.settings).unwrap_or_default()
}

/// Settings a caller gave without the number of their text-code rules: a new creation's take the current rules; what
/// replaces a saved one's (`held`) keeps the rules that one had, the earlier ones if it recorded none.
fn with_text_codes(mut settings: Value, held: Option<&Value>) -> Value {
    const KEY: &str = "textCodes";
    if let Value::Object(o) = &mut settings
        && !o.contains_key(KEY)
    {
        let codes = match held {
            Some(h) => h.get(KEY).cloned().unwrap_or_else(|| json!(TextCodes::EARLIER)),
            None => json!(TextCodes::CURRENT),
        };
        o.insert(KEY.into(), codes);
    }
    settings
}

/// The pages the Print module's `settings` make of `ids`, with those settings.
fn print_document(c: &str, settings: &Value, ids: &[PhotoId]) -> Result<Document> {
    let parsed = lcc_print::PrintSettings::from_json(&settings.to_string()).map_err(|e| bad(c, e.to_string()))?;
    // (read leniently from a file, but a caller's misspelling must not become a default that replaces a layout)
    if let Some(key) = parsed.dropped_key(settings) {
        return Err(bad(c, format!("there is no print setting {key}")));
    }
    let ids: Vec<String> = ids.iter().map(|id| id.0.to_string()).collect();
    let mut doc = parsed.build(&ids).map_err(|e| bad(c, e.to_string()))?;
    doc.settings = Some(serde_json::to_value(&parsed).map_err(|e| bad(c, e.to_string()))?);
    Ok(doc)
}

/// A saved print made from settings is those settings: its pages are built from them, never stored beside them
/// (two copies drift apart, and only the settings are ever opened). A print without settings is its pages.
fn keep_one_copy(doc: &mut Document) {
    if doc.kind == CreationKind::Print && doc.settings.is_some() {
        doc.pages.clear();
    }
}

/// A print's layout JSON as it is stored ([`keep_one_copy`]), for the importers that write creations themselves.
pub(crate) fn stored_print(document: &str) -> std::result::Result<String, String> {
    let mut doc = Document::from_json(document).map_err(|e| e.to_string())?;
    keep_one_copy(&mut doc);
    doc.to_json().map_err(|e| e.to_string())
}

/// Refuses a print `document` that brings both copies, so that an edit to the pages is never silently lost.
fn refuse_both_copies(c: &str, p: &Value, kind: CreationKind) -> Result<()> {
    let both = p
        .get("document")
        .is_some_and(|d| d.get("settings").is_some_and(|v| !v.is_null()) && d.get("pages").and_then(Value::as_array).is_some_and(|a| !a.is_empty()));
    if kind == CreationKind::Print && both {
        return Err(bad(c, "a saved print with `settings` is built from them: leave `pages` out, or leave `settings` out to save a layout"));
    }
    Ok(())
}

/// The library's photos that `doc` places, once each in placement order: what a saved creation's collection holds.
/// The one rule for `creation.save` and `creation.update`: a photo that has since left the library stays in the
/// layout (a book shows its slot empty, and a render says which photo is missing) but is not in the collection, so
/// a creation that lost a photo can still be saved; an id that is not a number names no photo and is refused,
/// naming the page and cell that place it.
fn placed_photos(s: &Session, c: &str, doc: &Document) -> Result<Vec<PhotoId>> {
    let mut photos: Vec<PhotoId> = Vec::new();
    for (page, p) in doc.pages.iter().enumerate() {
        for (cell, cl) in p.cells.iter().enumerate() {
            let CellKind::Photo(pc) = &cl.kind else { continue };
            let Some(key) = &pc.photo else { continue };
            let id = PhotoId(key.parse::<u64>().map_err(|_| bad(c, format!("page {}, cell {}: {key:?} is not a photo id", page + 1, cell + 1)))?);
            if s.catalog.photo(id).is_some() && !photos.contains(&id) {
                photos.push(id);
            }
        }
    }
    Ok(photos)
}

fn album_id(c: &str, p: &Value) -> Result<AlbumId> {
    p.get("id").and_then(Value::as_u64).map(AlbumId).ok_or_else(|| bad(c, "missing id"))
}

fn get(s: &mut Session, p: &Value) -> Result<Value> {
    let c = "creation.get";
    let id = album_id(c, p)?;
    let a = s.catalog.album(id).ok_or_else(|| bad(c, "no such collection"))?;
    let cr = a.creation.as_ref().ok_or_else(|| bad(c, "not a saved creation"))?;
    let mut doc: Value = serde_json::from_str(&cr.document).map_err(|e| bad(c, format!("the stored layout is damaged: {e}")))?;
    // (a print saved by an earlier version holds its pages too: its settings are the print)
    if cr.kind == kind_name(CreationKind::Print)
        && doc.get("settings").is_some_and(|v| !v.is_null())
        && let Some(o) = doc.as_object_mut()
    {
        o.insert("pages".into(), json!([]));
    }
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
        let settings = with_text_codes(settings, Some(&held_settings(s, id)));
        let (photos, missing) = ids_param(s, c, p)?;
        update_settings(s, id, kind, settings, photos)?;
        return Ok(with_missing(json!({"id": id.0, "pages": 0}), missing));
    }
    if kind == CreationKind::Print {
        refuse_both_copies(c, p, kind)?;
        let settings = match p.get("document") {
            Some(d) => {
                let doc = Document::from_json(&d.to_string()).map_err(|e| bad(c, e.to_string()))?;
                if doc.kind != kind {
                    return Err(bad(c, "the document's kind differs from the creation's"));
                }
                doc.settings
            }
            None => p.get("settings").filter(|v| !v.is_null()).cloned(),
        };
        if let Some(settings) = settings {
            // they replace the stored ones, so a part of them would put the rest back to the defaults
            if settings.get("layout").is_none() || settings.get("page").is_none() {
                return Err(bad(c, "give the whole `settings`, as `creation.get` returns them"));
            }
            return update_print(s, c, id, &settings, p);
        }
        let has_settings = s
            .catalog
            .album(id)
            .and_then(|a| a.creation.as_ref())
            .is_some_and(|cr| serde_json::from_str::<Value>(&cr.document).is_ok_and(|d| d.get("settings").is_some_and(|v| !v.is_null())));
        if has_settings {
            return Err(bad(c, "this saved print is built from its settings: give `settings` (its pages can't be edited)"));
        }
    }
    let d = p.get("document").ok_or_else(|| bad(c, "missing document"))?;
    let mut doc = Document::from_json(&serde_json::to_string(d).map_err(|e| bad(c, e.to_string()))?).map_err(|e| bad(c, e.to_string()))?;
    if doc.kind != kind {
        return Err(bad(c, "the document's kind differs from the creation's"));
    }
    // a settings creation given as a whole document must bring its settings: none would erase the stored ones
    if settings_kind(kind) && doc.settings.is_none() {
        return Err(bad(c, "the document has no settings; give `settings`, or a document that has them"));
    }
    if settings_kind(kind) {
        let held = held_settings(s, id);
        doc.settings = doc.settings.take().map(|v| with_text_codes(v, Some(&held)));
    }
    if doc.pages.is_empty() && settings_kind(kind) {
        // the photos stay unless `ids` are given
        let settings = doc.settings.clone().unwrap_or_else(|| json!({}));
        let (photos, missing) = ids_param(s, c, p)?;
        update_settings(s, id, kind, settings, photos)?;
        return Ok(with_missing(json!({"id": id.0, "pages": 0}), missing));
    }
    let photos = placed_photos(s, c, &doc)?;
    let document = doc.to_json().map_err(|e| bad(c, e.to_string()))?;
    let ops =
        vec![Op::SetAlbumCreation { id, creation: Some(Creation { kind: kind_name(kind).into(), document }) }, Op::SetAlbumPhotos { id, photos }];
    s.commit(&format!("Edit {}", kind.label()), Op::Batch { ops })?;
    Ok(json!({"id": id.0, "pages": doc.pages.len()}))
}

/// Replaces a saved print's settings. Its photos become those the new pages place: of `ids`, else of its own.
fn update_print(s: &mut Session, c: &str, id: AlbumId, settings: &Value, p: &Value) -> Result<Value> {
    let (given, missing) = ids_param(s, c, p)?;
    let held = s.catalog.album_photo_order(id);
    let asked = given.is_some();
    let settings = with_text_codes(settings.clone(), Some(&held_settings(s, id)));
    let mut doc = print_document(c, &settings, &given.unwrap_or_else(|| held.clone()))?;
    let photos = placed_photos(s, c, &doc)?;
    let pages = doc.pages.len();
    keep_one_copy(&mut doc);
    let document = doc.to_json().map_err(|e| bad(c, e.to_string()))?;
    let kind = kind_name(CreationKind::Print).into();
    let mut ops = vec![Op::SetAlbumCreation { id, creation: Some(Creation { kind, document }) }];
    // (the same photos keep the order they are in)
    let same = |a: &[PhotoId], b: &[PhotoId]| a.iter().collect::<std::collections::HashSet<_>>() == b.iter().collect();
    if asked || !same(&photos, &held) {
        ops.push(Op::SetAlbumPhotos { id, photos });
    }
    s.commit(&format!("Edit {}", CreationKind::Print.label()), Op::Batch { ops })?;
    Ok(with_missing(json!({"id": id.0, "pages": pages}), missing))
}

/// Kinds whose creations store module settings rather than a page layout.
pub fn settings_kind(k: CreationKind) -> bool {
    matches!(k, CreationKind::Slideshow | CreationKind::Web)
}

/// The kind a catalog `Creation::kind` names.
pub fn kind_of(name: &str) -> Option<CreationKind> {
    KINDS.into_iter().find(|k| kind_name(*k) == name)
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
            let Some(k) = kind_of(&cr.kind) else {
                log::warn!("saved creation {}: unknown kind {:?} (made by a newer version?); it is not listed", a.id.0, cr.kind);
                return None;
            };
            if kind.is_some_and(|want| want != k) {
                return None;
            }
            let stored = serde_json::from_str::<Value>(&cr.document)
                .inspect_err(|e| log::warn!("saved creation {}: the stored layout is damaged: {e}", a.id.0))
                .ok();
            let settings = stored.and_then(|d| d.get("settings").cloned()).unwrap_or(Value::Null);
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

/// The photos a call's `ids` replace a creation's with (`None` without `ids`), and how many of them are no longer in the
/// library. Anything but a list of photo ids is an error ([`Session::targets`]' rule), never a shorter list, and so is a
/// list of which no photo is left: it would empty the collection, which only an empty list asks for.
fn ids_param(s: &Session, c: &str, p: &Value) -> Result<(Option<Vec<PhotoId>>, usize)> {
    match p.get("ids") {
        None | Some(Value::Null) => Ok((None, 0)),
        Some(_) => {
            let asked = s.targets(p)?;
            let none_asked = asked.is_empty();
            let (photos, missing) = in_library(s, asked);
            if photos.is_empty() && !none_asked {
                return Err(bad(c, "none of those photos is in the library"));
            }
            Ok((Some(photos), missing))
        }
    }
}

/// `ids` without the photos that are not in the library, and how many those were.
fn in_library(s: &Session, mut ids: Vec<PhotoId>) -> (Vec<PhotoId>, usize) {
    let asked = ids.len();
    ids.retain(|i| s.catalog.photo(*i).is_some());
    let missing = asked - ids.len();
    (ids, missing)
}

/// `reply` saying how many of the photos asked for were left out, when some were.
fn with_missing(mut reply: Value, missing: usize) -> Value {
    if missing > 0
        && let Some(o) = reply.as_object_mut()
    {
        o.insert("missingPhotos".into(), json!(missing));
    }
    reply
}

fn list(s: &mut Session, p: &Value) -> Result<Value> {
    let kind = kind_param("creation.list", p)?;
    let v: Vec<Value> = creations_of(s, kind)
        .into_iter()
        .map(|c| json!({"id": c.id.0, "name": c.name, "kind": kind_name(c.kind), "photos": c.photos.len()}))
        .collect();
    Ok(json!({"creations": v}))
}

// ---- export.contactSheet ----------------------------------------------------------------------

/// The contact sheet's own setting (an environment variable, `<PREFIX>_CONTACT_SHEET_MEMORY`, in GiB) for the memory
/// its renders may take. [`crate::job_memory::RENDER_MEMORY_ENV`] and `app.jobMemoryOverride` come first.
pub const CONTACT_SHEET_MEMORY_ENV: &str = "CONTACT_SHEET_MEMORY";

/// Resolution the contact sheet's photos are placed at.
const CONTACT_SHEET_DPI: f32 = 150.0;
/// What `export.contactSheet` takes besides its settings.
const CONTACT_SHEET_TARGETS: [&str; 5] = ["path", "ids", "id", "confirmReview", "spill"];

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

/// A contact sheet ready to render off the session (see [`prepare_contact_sheet`]).
pub struct ContactSheetWork {
    doc: Document,
    settings: lcc_print::PrintSettings,
    prepared: Prepared,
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
    /// The memory the sheet was admitted with, held while its bytes are.
    _claim: Option<Claim>,
}

impl ContactSheetPdf {
    /// A finished sheet holding no memory claim.
    pub fn new(bytes: Vec<u8>, pages: usize, photos: usize, warnings: Vec<String>) -> Self {
        Self { bytes, pages, photos, warnings, _claim: None }
    }

    /// The `export.contactSheet` reply for the sheet written to `path`: the one place its keys
    /// are named (the command and the in-app export both send it).
    pub fn reply(&self, path: &str) -> Value {
        json!({"path": path, "pages": self.pages, "photos": self.photos, "bytes": self.bytes.len(), "warnings": self.warnings})
    }
}

/// The contact sheet an `export.contactSheet` call asks for: settings checked, photos (`ids`, else
/// the selection) laid out and their renders prepared with the current edits.
pub fn prepare_contact_sheet(s: &mut Session, p: &Value) -> Result<ContactSheetWork> {
    let budget = JobBudget::here(s.job_memory_override, Some(CONTACT_SHEET_MEMORY_ENV));
    prepare_contact_sheet_within(s, p, &budget)
}

/// [`prepare_contact_sheet`] admitted against `budget`: a sheet too large for it is a
/// [`EngineError::ResourceLimit`], any other refusal an [`EngineError::Other`] with its message.
fn prepare_contact_sheet_within(s: &mut Session, p: &Value, budget: &JobBudget) -> Result<ContactSheetWork> {
    let (doc, settings, photos, spill) = admit_contact_sheet(s, p, budget)?;
    let prepared = prepare_jobs_spilling(s, &doc, settings.job.dpi, OutputDepth::U8, JobOutput::Pdf, budget, "contact sheet", spill)
        .map_err(|e| e.into_engine("this contact sheet", "select fewer photos or use a bigger grid"))?;
    Ok(ContactSheetWork { doc, settings, prepared, photos })
}

/// Refuses a layout naming a photo the library doesn't have, before anything is asked about the job; the message
/// names the page and cell that place it.
fn check_photos(s: &Session, doc: &Document) -> std::result::Result<(), String> {
    for (page, p) in doc.pages.iter().enumerate() {
        for (cell, c) in p.cells.iter().enumerate() {
            if let CellKind::Photo(p) = &c.kind
                && let Some(key) = &p.photo
            {
                let at = format!("page {}, cell {}", page + 1, cell + 1);
                let id = key.parse::<u64>().map_err(|_| format!("{at}: {key:?} is not a photo id"))?;
                if s.catalog.photo(PhotoId(id)).is_none() {
                    return Err(format!("{at}: no photo {key} in the library (replace or remove it)"));
                }
            }
        }
    }
    Ok(())
}

/// Lays the sheet out, refuses it where the computer can't hold it, and asks about a large one. The last figure says
/// to keep its renders on disk.
fn admit_contact_sheet(s: &mut Session, p: &Value, budget: &JobBudget) -> Result<(Document, lcc_print::PrintSettings, usize, bool)> {
    let (doc, settings, photos) = lay_out_contact_sheet(s, p).map_err(EngineError::Other)?;
    check_photos(s, &doc).map_err(EngineError::Other)?;
    let root = s.scratch_dir.as_deref();
    let shapes = photo_shapes(s, &doc);
    let spill = precheck_print(&doc, &shapes, settings.job.dpi, OutputDepth::U8, JobOutput::Pdf, budget, root, spill_asked(p)?)
        .map_err(|e| e.into_engine("this contact sheet", "select fewer photos or use a bigger grid"))?;
    let basis =
        if p.get("ids").is_some() || p.get("id").is_some() || !s.selection.ids.is_empty() { SelectionBasis::Selection } else { SelectionBasis::One };
    confirmed(p, review_of(s, &doc, settings.job.dpi, lcc_print::job::Destination::Pdf, 1, basis))?;
    Ok((doc, settings, photos, spill))
}

/// Whether the sheet `p` asks for may be made: what the app checks before it asks for a file name.
pub fn contact_sheet_allowed(s: &mut Session, p: &Value) -> Result<()> {
    let budget = JobBudget::here(s.job_memory_override, Some(CONTACT_SHEET_MEMORY_ENV));
    admit_contact_sheet(s, p, &budget).map(|_| ())
}

/// The pages the call asks for, its settings and how many photos they hold.
fn lay_out_contact_sheet(s: &mut Session, p: &Value) -> std::result::Result<(Document, lcc_print::PrintSettings, usize), String> {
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
    if ids.is_empty() {
        return Err("select at least one photo".into());
    }
    let settings = options.settings()?;
    let keys: Vec<String> = ids.iter().map(|i| i.0.to_string()).collect();
    let doc = settings.build(&keys).map_err(|e| e.to_string())?;
    Ok((doc, settings, ids.len()))
}

impl ContactSheetWork {
    /// Distinct photos to render.
    pub fn len(&self) -> usize {
        self.prepared.len()
    }

    pub fn is_empty(&self) -> bool {
        self.prepared.is_empty()
    }

    /// Renders the photos and writes the PDF. `go(done)` is asked before each batch of renders
    /// (photos done so far) and before each page (`done` = [`Self::len`]); a `false` stops the run
    /// with an error and no document.
    pub fn run(self, go: &(dyn Fn(usize) -> bool + Sync)) -> std::result::Result<ContactSheetPdf, String> {
        self.run_watched(go, &Watch::sync())
    }

    /// [`Self::run`] that pauses for critical memory and says so through `watch` ([`run_jobs_watched`]).
    pub fn run_watched(self, go: &(dyn Fn(usize) -> bool + Sync), watch: &Watch<'_>) -> std::result::Result<ContactSheetPdf, String> {
        let total = self.len();
        let mut photos = run_jobs_watched(self.prepared, go, watch).map_err(|e| match e {
            RenderStop::Cancelled => "Contact sheet cancelled".to_string(),
            RenderStop::Pressure(_) => "Contact sheet stopped: the computer ran short of memory, and nothing was written".to_string(),
            RenderStop::Failed(why) => why,
        })?;
        let text = lcc_print::text::ShapedText::new();
        let mut opt = lcc_print::output::PdfOptions::default();
        opt.metadata.title = Some("Contact Sheet".into());
        opt.metadata.creator = Some(lcc_brand::DISPLAY_NAME.to_string());
        let out = lcc_print::output::to_pdf(&self.doc, &self.settings, &photos, &text, &opt, &mut |_, _| go(total)).map_err(|e| match e {
            lcc_print::PrintError::Cancelled => "Contact sheet cancelled".to_string(),
            e => e.to_string(),
        })?;
        let mut warnings = out.warnings;
        warnings.extend(photos.warning().map(str::to_string));
        for w in &warnings {
            log::warn!("contact sheet: {w}");
        }
        let bytes = out.files.into_iter().next().ok_or("the contact sheet PDF was not written")?;
        Ok(ContactSheetPdf { bytes, pages: out.pages, photos: self.photos, warnings, _claim: photos.take_claim() })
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
    let work = prepare_contact_sheet(s, p).map_err(|e| match e {
        EngineError::Other(msg) => bad(ID, msg),
        e => e,
    })?;
    let doc = work.run_with_row(&s.activity).map_err(|e| bad(ID, e))?;
    s.check_write_target(path).map_err(|e| bad(ID, e))?;
    crate::export::write_file(path, &doc.bytes).map_err(|e| bad(ID, e))?;
    Ok(doc.reply(path))
}

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(query "layout.templates", "Layout Templates", [], None, "{kind?: print|book|slideshow|web} → {templates: [{name, kind, builtin, pages, photoCells, page: {w, h} (points)}]}", always, templates),
        cmd!(query "print.render", "Render Print Pages", [], None,
            "{path (.jpg, .png or .pdf; no extension is JPEG, any other extension is refused; several pages get -001, -002… before the extension, all checked against the originals before any is written), template? (built-in name) + ids? (else the selection) + repeatOne?, or document? (layout JSON; a saved print's, which holds settings only, needs ids), dpi? (a positive number, default 150; JPEG/PNG: at most 2400, else an error; PDF: clamped to 36–1200; the photos and pages must fit the shared job memory, `app.jobMemory`, else `resourceLimit`), confirmReview? (print.render: a PDF or JPEG job of more than 200 pages or 1000 distinct photos is `needsConfirmation` until the review it carries is given back), spill? (print.render to PDF: keep the renders on disk, where a `resourceLimit` offered it), bleed? and guides? (JPEG/PNG only), cropMarks? (PDF only; the document's own cells are drawn on a Single Image page, so the page grows by the marks)} → {pages: [{path, width, height}] (a PDF: {path, pages, bytes}), warnings}",
            always, |s, p| render_cmd(s, p, "print.render", CreationKind::Print)),
        cmd!(query "book.render", "Render Book Pages", [], None,
            "as print.render, for book layouts: a saved book's pages as its export places them, without photo captions, page text and page numbers (the reply's warnings say so; book.export draws them)",
            always, |s, p| render_cmd(s, p, "book.render", CreationKind::Book)),
        cmd!(
            "creation.save",
            "Save Creation",
            [],
            None,
            "{kind? (print|book|slideshow|web; else the template's or document's), name, template + ids? or document; slideshow/web/print: settings + ids? (else the selection)} → {id, kind, pages, missingPhotos?}: a collection holding the photos and the layout or settings; a print with settings keeps those alone (no `pages` beside them)",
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
            "{id, document | settings (slideshow/web/print), ids?} → {id, pages, missingPhotos?}: replaces the layout (the photos follow it) or the settings (slideshow/web: the photos change only with ids; print: they are the ones its pages place, of ids, else of its own)",
            always,
            update
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info_from(p: &Photo) -> PhotoInfo {
        photo_info(&Catalog::default(), p, TextCodes::CURRENT)
    }
    use crate::job_memory::{MachineMemory, MemoryLedger};

    /// `{Folder}`, `{Headline}` and `{Date}` say what the catalog knows, and a capture time that is only the file-date
    /// guess import made is not printed as a capture time.
    #[test]
    fn photo_info_fills_folder_headline_and_the_stated_date() {
        let photo = |source: lcc_catalog::Source| Photo::new(PhotoId(1), source, "IMG_1.jpg", "jpg", 10, 10, "2026-10-01T00:00:00");
        let mut p = photo(lcc_catalog::Source::File { path: "/Photos/Trip 2026/IMG_1.jpg".into() });
        p.meta.headline = "A morning".into();
        p.captured = Some("2024-05-01T10:00:00".into());
        let info = info_from(&p);
        assert_eq!((info.folder.as_str(), info.headline.as_str(), info.date.as_str()), ("Trip 2026", "A morning", "2024-05-01T10:00:00"));
        // the file-date guess is no capture time
        p.captured_fallback = p.captured.clone();
        assert_eq!(info_from(&p).date, "");
        // a file with no folder, and a demo photo, have no folder name
        assert_eq!(info_from(&photo(lcc_catalog::Source::File { path: "IMG_1.jpg".into() })).folder, "");
        assert_eq!(info_from(&photo(lcc_catalog::Source::Demo { scene: 0 })).folder, "");
    }

    /// A script's settings for a new creation take the current text codes; replacing a saved creation's keeps its own.
    #[test]
    fn settings_given_without_a_text_code_number_take_the_right_one() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.visible().iter().take(2).map(|i| i.0).collect();
        for (kind, settings) in [("slideshow", json!({})), ("web", json!({})), ("print", json!({}))] {
            let id =
                s.execute("creation.save", &json!({"kind": kind, "name": kind, "settings": settings, "ids": ids})).unwrap()["id"].as_u64().unwrap();
            let codes = |s: &Session| held_settings(s, AlbumId(id))["textCodes"].clone();
            assert_eq!(codes(&s), 2, "{kind}: new");
            // the settings as a script has them that knows nothing of the number (a print's are given whole)
            let without = |s: &Session| {
                let mut held = held_settings(s, AlbumId(id));
                held.as_object_mut().unwrap().remove("textCodes");
                held
            };
            let settings = without(&s);
            s.execute("creation.update", &json!({"id": id, "settings": settings, "ids": ids})).unwrap();
            assert_eq!(codes(&s), 2, "{kind}: replaced");
            // one saved before the number was recorded
            let mut earlier = without(&s);
            earlier["textCodes"] = json!(1);
            s.execute("creation.update", &json!({"id": id, "settings": earlier, "ids": ids})).unwrap();
            let settings = without(&s);
            s.execute("creation.update", &json!({"id": id, "settings": settings, "ids": ids})).unwrap();
            assert_eq!(codes(&s), 1, "{kind}: an earlier one stays earlier");
            // the same through a document that carries settings
            if kind != "print" {
                let mut earlier = without(&s);
                earlier["textCodes"] = json!(2);
                s.execute("creation.update", &json!({"id": id, "settings": earlier, "ids": ids})).unwrap();
                let mut doc = Document::new(creation_kind("t", &json!({"kind": kind})).unwrap(), Page::new(Size { w: 960.0, h: 540.0 }));
                doc.settings = Some(json!({}));
                let doc: Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();
                s.execute("creation.update", &json!({"id": id, "document": doc, "ids": ids})).unwrap();
                assert_eq!(codes(&s), 2, "{kind}: replaced by a document");
            }
        }
    }

    /// A photo inside a private place says nothing of where it was taken, and `{Keywords}` lists what an export would;
    /// text saved before keeps the photo's own keywords.
    #[test]
    fn photo_info_keeps_private_places_and_unexported_keywords_off_the_page() {
        let mut s = Session::with_demo();
        let id = s.visible().first().copied().unwrap();
        s.execute(
            "photo.setMeta",
            &json!({"ids": [id.0], "gps": [48.8566, 2.3522], "location": "Attic", "city": "Paris", "state": "IdF", "country": "France"}),
        )
        .unwrap();
        s.catalog
            .apply(Op::SetKeyword {
                path: "draft".into(),
                info: Some(lcc_catalog::keywords::KeywordInfo { include_on_export: false, ..Default::default() }),
            })
            .unwrap();
        let mut p = Photo::clone(s.catalog.photo(id).unwrap());
        p.meta.keywords = vec!["travel|Italy".into(), "draft".into()];
        let places = |s: &Session, codes| {
            let i = photo_info(&s.catalog, &p, codes);
            [i.location, i.city, i.state, i.country]
        };
        assert_eq!(places(&s, TextCodes::CURRENT), ["Attic", "Paris", "IdF", "France"]);
        s.execute("map.saveLocation", &json!({"name": "Home", "lat": 48.8566, "lon": 2.3522, "radius": 2000, "private": true})).unwrap();
        assert_eq!(places(&s, TextCodes::CURRENT), ["", "", "", ""]);
        assert_eq!(photo_info(&s.catalog, &p, TextCodes::CURRENT).keywords, ["Italy", "travel"]);
        assert_eq!(photo_info(&s.catalog, &p, TextCodes::EARLIER).keywords, ["travel|Italy", "draft"]);
    }

    /// A library keeps the paths as the computer that imported them wrote them: the folder is the last one before the
    /// file whichever separator that computer used, and a folder's name is one line of caption like a file's.
    #[test]
    fn the_folder_name_reads_both_separators_and_is_one_line() {
        let folder = |path: &str| {
            let p = Photo::new(PhotoId(1), lcc_catalog::Source::File { path: path.into() }, "a.jpg", "jpg", 1, 1, "2026-10-01T00:00:00");
            info_from(&p).folder
        };
        assert_eq!(folder("C:\\Photos\\Trip\\a.jpg"), "Trip", "a Windows path read on any computer");
        assert_eq!(folder("/Photos/Trip/a.jpg"), "Trip");
        assert_eq!(folder("Photos/Trip\\a.jpg"), "Trip", "mixed separators");
        assert_eq!(folder("//server/share/a.jpg"), "share");
        assert_eq!(folder("/Photos/Trip//a.jpg"), "Trip", "a doubled separator");
        assert_eq!(folder("/Photos/Trip/./a.jpg"), "Trip", "a `.` is no folder");
        assert_eq!(folder("/Photos/../a.jpg"), "", "nor `..`");
        assert_eq!(folder("C:\\a.jpg"), "", "a drive is no folder");
        assert_eq!(folder("/a.jpg"), "", "a file in the root");
        assert_eq!(folder("a.jpg"), "");
        assert_eq!(folder(""), "");
        assert_eq!(folder("/Photos/Trip\n2026\u{2028}x/a.jpg"), "Trip 2026 x", "one line");
    }

    /// What a prepared job hands the pages: each photo's info carries its number in the job, in the order of the document.
    #[test]
    fn a_prepared_job_numbers_its_photos_in_document_order() {
        let mut s = Session::with_demo();
        let (doc, _) = sheet_of(&s, 4, false);
        let budget = JobBudget { ledger: MemoryLedger::new(), machine: MachineMemory::default(), override_bytes: Some(u64::MAX) };
        let prepared = prepare_jobs(&mut s, &doc, 40.0, JobOutput::Pdf, &budget, "t").unwrap();
        let numbers = photo_numbers(&doc);
        assert_eq!(numbers.len(), 4);
        for (id, n) in &numbers {
            assert_eq!(prepared.infos.get(*id).map(|i| i.seq), Some(*n), "photo {id}");
        }
    }

    /// A photo's number in the job is its first appearance in the document; one that appears again keeps it.
    #[test]
    fn photos_are_numbered_by_their_first_appearance() {
        let mut doc = square(0, 1.0);
        for id in ["7", "3", "7", "9", "3"] {
            let mut cell = lcc_layout::Cell::photo(lcc_layout::Rect::new(0.0, 0.0, 72.0, 72.0));
            if let Some(p) = cell.as_photo_mut() {
                p.photo = Some(id.into());
            }
            doc.pages.push(lcc_layout::PageLayout { cells: vec![cell], guides: Vec::new() });
        }
        let numbers = photo_numbers(&doc);
        assert_eq!((numbers["7"], numbers["3"], numbers["9"], numbers.len()), (1, 2, 3, 3));
        assert!(photo_numbers(&square(0, 1.0)).is_empty(), "no photos, no numbers");
        // the preview numbers the job's photo list by the same rule: a photo listed twice keeps its first number
        let listed: HashMap<u64, usize> = first_appearance([7u64, 7, 3, 9, 3]);
        assert_eq!((listed[&7], listed[&3], listed[&9], listed.len()), (1, 2, 3, 3));
        let info = photo_info_at(
            &Catalog::default(),
            &Photo::new(PhotoId(1), lcc_catalog::Source::Demo { scene: 0 }, "a.jpg", "jpg", 1, 1, "2026-10-01T00:00:00"),
            TextCodes::CURRENT,
            5,
        );
        assert_eq!(info.seq, 5);
    }

    /// The print preview numbers the job's photo list; the job numbers the photos of the document it built. Every layout
    /// the Print module offers places the list in order (a photo that is repeated, or placed on every page of a package,
    /// keeps its first number), so the two give each photo the same number.
    #[test]
    fn the_preview_numbers_a_photo_as_the_job_does_for_every_built_in_layout() {
        let ids: Vec<String> = (1..=9).map(|i| (i * 7).to_string()).collect();
        let mut seen = 0;
        for (name, settings) in lcc_print::job::builtin_templates() {
            // a template whose cells already name photos is numbered by its document: not a list in order
            if matches!(&settings.layout, lcc_print::job::LayoutStyle::CustomPackage { pages } if pages.iter().any(|p| p.photo_cells().any(|c| c.photo.is_some())))
            {
                continue;
            }
            let Ok(doc) = settings.build(&ids) else { continue };
            let by_job = photo_numbers(&doc);
            let by_preview: HashMap<&str, usize> = first_appearance(ids.iter().map(String::as_str));
            for (id, n) in &by_job {
                assert_eq!(by_preview.get(id), Some(n), "{name}: photo {id}");
            }
            assert!(by_job.keys().all(|id| by_preview.contains_key(id)), "{name}: a photo the list does not have");
            seen += by_job.len();
        }
        assert!(seen > 0, "no layout placed a photo: the test saw nothing");
    }

    /// `{Shutter}` and `{Filename}` come from the catalog's own parsing: every shutter spelling the
    /// catalog reads (capital S, ′ quotes, an exact exposure time) and one-line file names.
    #[test]
    fn photo_info_reads_shutter_and_file_name_like_the_catalog() {
        let info = |shutter: &str, exposure: Option<f64>, name: &str| {
            let mut p = Photo::new(PhotoId(1), lcc_catalog::Source::Demo { scene: 0 }, name, "JPG", 10, 10, "2026-10-01T00:00:00");
            p.meta.shutter = shutter.into();
            p.meta.exposure_time = exposure;
            info_from(&p)
        };
        for (text, want) in [
            ("1/250", Some(0.004)),
            ("1/250 s", Some(0.004)),
            ("1/250 S", Some(0.004)),
            ("2\"", Some(2.0)),
            ("2\u{2033}", Some(2.0)),
            ("30'", Some(30.0)),
            ("0.5", Some(0.5)),
        ] {
            assert_eq!(info(text, None, "a.jpg").shutter, want, "{text}");
        }
        for text in ["1/0", "0/250", "-1/250", "fast", "", "0", "1/-4"] {
            assert_eq!(info(text, None, "a.jpg").shutter, None, "{text:?}");
        }
        // the exact exposure time wins while the text still shows it (1/2.8 s is shown as 0.3571 s)
        let exact = info("0.3571", Some(1.0 / 2.8), "a.jpg").shutter.unwrap();
        assert!((exact - 1.0 / 2.8).abs() < 1e-12, "{exact}");
        // control characters in a file name become spaces
        assert_eq!(info("", None, "café\n.jpg").filename, "café .jpg");
        assert_eq!(info("", None, "tab\there\r\u{7}.jpg").filename, "tab here  .jpg");
        // the Unicode line and paragraph separators (not control characters) and NEL (a control one) too
        assert_eq!(info("", None, "a\u{2028}b\u{2029}c\u{85}d.jpg").filename, "a b c d.jpg");
        assert_eq!(info("", None, "写真 ünï.jpg").filename, "写真 ünï.jpg");
    }

    #[test]
    fn print_sharpening_raises_edge_contrast_and_off_leaves_photos_alone() {
        let edge = Rgba8::from_fn(32, 32, |x, _| if x < 16 { [80, 80, 80, 255] } else { [170, 170, 170, 255] });
        let finished = |sharpening| {
            let mut img = edge.clone();
            let color = lcc_print::color::ColorJob::load(&Default::default()).unwrap();
            PrintFinish { sharpening, media: lcc_print::PrintMedia::Matte, color }.apply8(&mut img);
            img
        };
        assert_eq!(finished(lcc_print::PrintSharpening::Off), edge);
        let high = finished(lcc_print::PrintSharpening::High);
        let (dark, light) = (high.get(15, 16)[0], high.get(16, 16)[0]);
        assert!(dark < 80 && light > 170, "unsharp mask overshoots at the edge: {dark} {light}");
    }

    /// A stopped render (a print's row cancelled) ends between batches, before the next photo is rendered.
    #[test]
    fn renders_stop_between_batches_once_stopped() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(4).map(|p| p.id.0).collect();
        let doc = document_from(&s, "print.render", &json!({"template": "2×2 Cells", "ids": ids}), Some(CreationKind::Print)).unwrap();
        let prepare = |s: &mut Session| prepare_jobs(s, &doc, 30.0, JobOutput::Pdf, &roomy(), "test").unwrap();
        let prepared = prepare(&mut s);
        assert!(!prepared.is_empty());
        assert_eq!(run_jobs_until(prepared, &|| true).err(), Some(RenderStop::Cancelled), "stopped before a render");
        let prepared = prepare(&mut s);
        let n = prepared.len();
        assert_eq!(run_jobs_until(prepared, &|| false).unwrap().images.len(), n, "not stopped: every photo");
    }

    /// A saved print made from settings holds those settings alone: its pages are built from them, so there is
    /// no second copy to drift. A print without settings is its pages, as before.
    #[test]
    fn a_saved_print_keeps_one_copy_of_its_layout() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.visible().iter().take(3).map(|p| p.0).collect();
        let stored = |s: &Session, id: u64| -> Value {
            serde_json::from_str(&s.catalog.album(AlbumId(id)).unwrap().creation.as_ref().unwrap().document).unwrap()
        };
        let held = |s: &Session, id: u64| -> Vec<u64> { s.catalog.album_photo_order(AlbumId(id)).iter().map(|p| p.0).collect() };
        let settings = serde_json::to_value(lcc_print::PrintSettings::default()).unwrap();

        let r = s.execute("creation.save", &json!({"kind": "print", "name": "One", "settings": settings, "ids": ids})).unwrap();
        let id = r["id"].as_u64().unwrap();
        assert!(r["pages"].as_u64().unwrap() >= 1, "{r}");
        assert_eq!(stored(&s, id)["pages"].as_array().map(Vec::len).unwrap_or(0), 0);
        assert_eq!(held(&s, id), ids);

        // a script's round trip: what `creation.get` gives can be edited and given back
        let mut doc = s.execute("creation.get", &json!({"id": id})).unwrap()["document"].clone();
        doc["settings"]["job"]["dpi"] = json!(200.0);
        s.execute("creation.update", &json!({"id": id, "document": doc, "ids": ids[..2]})).unwrap();
        assert_eq!(stored(&s, id)["settings"]["job"]["dpi"], 200.0);
        assert_eq!(held(&s, id), ids[..2]);
        s.execute("creation.update", &json!({"id": id, "settings": settings})).unwrap();
        assert_eq!(held(&s, id), ids[..2], "settings alone keep the photos");

        // pages beside settings, or in place of them, are refused rather than dropped
        let layout = lcc_layout::builtin_templates().remove(0).instantiate(&[ids[0].to_string()], false).unwrap();
        let mut both = serde_json::to_value(&layout).unwrap();
        both["settings"] = settings.clone();
        let pages_only = serde_json::to_value(&layout).unwrap();
        for (command, p) in [
            ("creation.save", json!({"kind": "print", "name": "Both", "document": both})),
            ("creation.update", json!({"id": id, "document": both})),
            ("creation.update", json!({"id": id, "document": pages_only})),
        ] {
            let before = stored(&s, id);
            assert!(s.execute(command, &p).is_err(), "{command} {p}");
            assert_eq!(stored(&s, id), before);
        }

        // an earlier version's print holds both: it reads as its settings, and saving it drops the pages
        let mut old = pages_only.clone();
        old["settings"] = settings.clone();
        let creation = Some(Creation { kind: "print".into(), document: old.to_string() });
        s.commit("test", Op::SetAlbumCreation { id: AlbumId(id), creation }).unwrap();
        assert_eq!(s.execute("creation.get", &json!({"id": id})).unwrap()["document"]["pages"], json!([]));
        assert!(!stored(&s, id)["pages"].as_array().unwrap().is_empty(), "reading writes nothing");
        s.execute("creation.update", &json!({"id": id, "settings": settings})).unwrap();
        assert_eq!(stored(&s, id)["pages"].as_array().map(Vec::len).unwrap_or(0), 0);

        // the document renders, its pages built from its settings and the photos given
        let doc = s.execute("creation.get", &json!({"id": id})).unwrap()["document"].clone();
        let dir = std::env::temp_dir().join(format!("app-one-copy-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("saved.jpg");
        // without `ids` it names no photos, and the selection is never used in their place
        let e = s.execute("print.render", &json!({"document": doc, "path": out.to_string_lossy(), "dpi": 36})).unwrap_err().to_string();
        assert!(e.contains("give `ids`") && !out.exists(), "{e}");
        assert!(s.execute("creation.save", &json!({"kind": "print", "name": "Copy", "document": doc})).is_err());
        s.execute("creation.save", &json!({"kind": "print", "name": "Copy", "document": doc, "ids": ids})).unwrap();

        // settings that would reset the rest, or that belong to something else, change nothing
        let slideshow = json!({"kind": "slideshow", "page": {"size": {"w": 960, "h": 540}}, "settings": settings});
        let mut misspelt = settings.clone();
        misspelt["jobb"] = json!({"dpi": 90});
        let before = stored(&s, id);
        for (p, said) in [
            (json!({"id": id, "settings": {"job": {"dpi": 90}}}), "whole"),
            (json!({"id": id, "settings": {}}), "whole"),
            (json!({"id": id, "settings": misspelt}), "jobb"),
            (json!({"id": id, "document": slideshow}), "kind"),
        ] {
            let e = s.execute("creation.update", &p).unwrap_err().to_string();
            assert!(e.contains(said), "{p}: {e}");
            assert_eq!(stored(&s, id), before, "{p}");
        }

        let r = s.execute("print.render", &json!({"document": doc, "ids": ids[..1], "path": out.to_string_lossy(), "dpi": 36})).unwrap();
        assert_eq!(r["pages"].as_array().map(Vec::len), Some(1), "{r}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Scripts and the Print module have one set of print templates: each of the module's is listed and lays out
    /// for a script as it does in the module, and the retired set's names are refused.
    #[test]
    fn scripts_use_the_print_modules_templates() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.visible().iter().take(3).map(|p| p.0).collect();
        let listed = s.execute("layout.templates", &json!({"kind": "print"})).unwrap();
        let names: Vec<&str> = listed["templates"].as_array().unwrap().iter().filter_map(|t| t["name"].as_str()).collect();
        let module: Vec<String> = lcc_print::job::builtin_templates().into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, module);
        for (name, settings) in lcc_print::job::builtin_templates() {
            let doc = document_from(&s, "print.render", &json!({"template": name, "ids": ids}), Some(CreationKind::Print)).unwrap();
            let ids: Vec<String> = ids.iter().map(u64::to_string).collect();
            assert_eq!(doc.pages, settings.build(&ids).unwrap().pages, "{name}");
        }
        for gone in ["1 Large, Letter", "2×2 Cells, A4"] {
            assert!(document_from(&s, "print.render", &json!({"template": gone, "ids": ids}), Some(CreationKind::Print)).is_err(), "{gone}");
        }
    }

    #[test]
    fn print_renders_demo_photos_and_saves_a_creation() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(4).map(|p| p.id.0).collect();
        let dir = std::env::temp_dir().join(format!("layout-render-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sheet.png");
        let out = s.execute("print.render", &json!({"template": "2×2 Cells", "ids": ids, "path": path.to_string_lossy(), "dpi": 30})).unwrap();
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
        let doc = print_template("2×2 Cells").unwrap().build(&ids.iter().map(u64::to_string).collect::<Vec<_>>()).unwrap();
        let img = &render_document(&mut s, &doc, &RenderOptions { dpi: 30.0, ..RenderOptions::default() }, &roomy()).unwrap().0[0].image;
        // a photo landed in the first cell: not the empty-slot grey, not paper white
        let px = img.get(img.width / 4, img.height / 4);
        assert_ne!(px, [255, 255, 255, 255]);
        assert_ne!(px, [200, 200, 200, 255]);
        // wrong kind, unknown template and missing photos are errors
        assert!(s.execute("book.render", &json!({"template": "2×2 Cells", "path": path.to_string_lossy()})).is_err());
        assert!(s.execute("print.render", &json!({"template": "nope", "path": path.to_string_lossy()})).is_err());

        let saved = s.execute("creation.save", &json!({"kind": "print", "name": "Sheet", "template": "4×5 Contact Sheet", "ids": ids})).unwrap();
        let id = saved["id"].as_u64().unwrap();
        let a = s.catalog.album(AlbumId(id)).unwrap();
        assert_eq!(a.photos.len(), 4);
        assert_eq!(a.creation.as_ref().unwrap().kind, "print");
        let got = s.execute("creation.get", &json!({"id": id})).unwrap();
        s.execute("creation.update", &json!({"id": id, "settings": got["document"]["settings"], "ids": []})).unwrap();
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
                .map_err(|e| e.to_string())
        };
        // no cap of its own: the same photo twice is two cells and one render; a large sheet is asked about
        assert_eq!(sheet(1, 8, 10), Ok((1, 1)));
        assert_eq!(sheet(1_001, 8, 10), Ok((1_001, 1)), "one distinct photo");
        assert!(sheet(0, 8, 10).is_err());
        assert_eq!(sheet(3, 3, 1), Ok((3, 1)), "duplicates are placed, not dropped");
        assert!(sheet(200, 1, 1).is_ok());
        let e = sheet(201, 1, 1).unwrap_err();
        assert!(e.contains("201 pages") && e.contains("confirmReview"), "{e}");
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
                assert!(r.err().is_some_and(|e| e.to_string().contains(".pdf")), "{path:?}");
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

    /// A machine with plenty of memory and a ledger of its own.
    fn roomy() -> JobBudget {
        JobBudget { ledger: MemoryLedger::new(), machine: MachineMemory { total: Some(64 << 30), ..Default::default() }, override_bytes: None }
    }

    /// A print or a book saved before text codes were numbered draws the codes it showed as typed as before, until its
    /// switch is on. Compared as pictures with the same text written out in escaped braces.
    #[test]
    fn a_print_or_book_saved_before_draws_its_codes_as_typed_until_switched() {
        const WRITTEN: &str = "{city}|{serial}|{date:%B}|{ title }|{Title}";
        const AS_TYPED: &str = "{{city}}|{{serial}}|%B|{{ title }}|{Title}";
        let mut s = Session::with_demo();
        let id = s.visible().first().copied().unwrap();
        s.execute("photo.setMeta", &json!({"ids": [id.0], "city": "Paris", "title": "Dawn"})).unwrap();
        fn draw(s: &mut Session, doc: Value, ids: &[u64]) -> Vec<[u8; 4]> {
            let doc = document_from(s, "print.render", &json!({"document": doc, "ids": ids}), None).unwrap();
            let opt = RenderOptions { dpi: 100.0, ..RenderOptions::default() };
            render_document(s, &doc, &opt, &roomy()).unwrap().0.remove(0).image.data
        }
        // a saved print: its settings, with or without the rules number
        let print = |info: &str, codes: Option<u32>| {
            let mut settings = serde_json::to_value(lcc_print::PrintSettings::default()).unwrap();
            settings["options"]["photoInfo"] = json!(info);
            settings.as_object_mut().unwrap().remove("textCodes");
            if let Some(n) = codes {
                settings["textCodes"] = json!(n);
            }
            let mut doc = Document::new(CreationKind::Print, Page::new(Size { w: 612.0, h: 792.0 }));
            doc.settings = Some(settings);
            serde_json::to_value(&doc).unwrap()
        };
        let typed = draw(&mut s, print(AS_TYPED, Some(2)), &[id.0]);
        assert!(draw(&mut s, print(WRITTEN, None), &[id.0]) == typed, "a print saved before");
        assert!(draw(&mut s, print(WRITTEN, Some(2)), &[id.0]) != typed, "switched on");

        // a print's own pages given beside its settings are filled under the settings' rules
        let pages = |text: &str, codes: Option<u32>| {
            let mut doc = print(text, codes);
            let mut own = Document::new(CreationKind::Print, Page::new(Size { w: 612.0, h: 792.0 }));
            let rect = lcc_layout::Rect::new(36.0, 36.0, 540.0, 72.0);
            let cell = lcc_layout::Cell::text(rect, text, lcc_layout::TextStyle { size: 18.0, ..Default::default() });
            own.pages.push(lcc_layout::PageLayout { cells: vec![cell], guides: Vec::new() });
            doc["pages"] = serde_json::to_value(&own.pages).unwrap();
            doc
        };
        let typed = draw(&mut s, pages(AS_TYPED, Some(2)), &[id.0]);
        assert!(draw(&mut s, pages(WRITTEN, None), &[id.0]) == typed, "own pages, settings saved before");
        assert!(draw(&mut s, pages(WRITTEN, Some(2)), &[id.0]) != typed, "own pages, switched on");

        // a saved book: the layout it is kept as, which carries the book
        let book = |text: &str, codes: Option<u32>| {
            let mut book = lcc_book::Book::default();
            book.settings.cover = lcc_book::CoverType::None;
            book.settings.size = lcc_book::BookSize::SmallSquare;
            let mut page = lcc_book::templates::page("1-caption").unwrap();
            for cell in &mut page.cells {
                match &mut cell.content {
                    lcc_book::CellContent::Photo { photo, .. } => *photo = Some(id.0.to_string()),
                    lcc_book::CellContent::Text { text: t, .. } => *t = text.into(),
                }
            }
            book.pages.push(page);
            let mut value = serde_json::to_value(&book).unwrap();
            value.as_object_mut().unwrap().remove("textCodes");
            if let Some(n) = codes {
                value["textCodes"] = json!(n);
            }
            let book = lcc_book::Book::from_json(&value.to_string()).unwrap();
            serde_json::to_value(lcc_book::layoutdoc::to_layout(&book)).unwrap()
        };
        let typed = draw(&mut s, book(AS_TYPED, Some(2)), &[id.0]);
        assert!(draw(&mut s, book(WRITTEN, None), &[id.0]) == typed, "a book saved before");
        assert!(draw(&mut s, book(WRITTEN, Some(2)), &[id.0]) != typed, "switched on");
    }

    /// A one-inch-square page at 100 dpi (10,000 page pixels) with one photo filling it.
    fn square(pages: usize, inches: f32) -> Document {
        let mut settings = lcc_print::PrintSettings::default();
        settings.set_paper(Size { w: inches * 72.0, h: inches * 72.0 }, false);
        settings.layout = lcc_print::LayoutStyle::SingleImage { grid: lcc_layout::grid::Grid::new(1, 1) };
        settings.page.margins = lcc_layout::Insets::all(0.0);
        let ids: Vec<String> = (0..pages).map(|i| i.to_string()).collect();
        settings.build(&ids).unwrap()
    }

    /// A one-photo print whose photo is rendered `side` pixels on its long side at 72 dpi (a point is a pixel).
    fn sided(side: f32) -> Document {
        let mut doc = Document::new(CreationKind::Print, Page::new(Size { w: side, h: side }));
        let mut cell = lcc_layout::Cell::photo(lcc_layout::Rect::new(0.0, 0.0, side, side));
        if let Some(p) = cell.as_photo_mut() {
            p.photo = Some("1".into());
        }
        doc.pages.push(lcc_layout::PageLayout { cells: vec![cell], guides: Vec::new() });
        doc
    }

    /// A two-cell print layout placing `photos` (ids as text, in order) on one page.
    fn two_photo_layout(photos: [&str; 2]) -> Value {
        let mut doc = print_template("2×2 Cells").unwrap().build(&["1".to_string(), "2".to_string()]).unwrap();
        let cells = doc.pages[0].cells.iter_mut().filter_map(|c| c.as_photo_mut());
        for (c, id) in cells.zip(photos) {
            c.photo = Some(id.to_string());
        }
        serde_json::from_str(&doc.to_json().unwrap()).unwrap()
    }

    /// A saved creation is held to one rule for the photos it places: a photo that has left the library stays in the
    /// layout and not in the collection, for the first save and every later one alike; an id that is no number is
    /// refused, naming where it is placed.
    #[test]
    fn save_and_update_treat_photos_that_left_the_library_alike() {
        let mut s = Session::with_demo();
        let real = s.catalog.photos().next().unwrap().id;
        let gone = "999999999";
        let doc = two_photo_layout([&real.0.to_string(), gone]);
        let saved = s.execute("creation.save", &json!({"kind": "print", "name": "Lost one", "document": doc})).unwrap();
        let id = saved["id"].as_u64().unwrap();
        assert_eq!(s.catalog.album(AlbumId(id)).unwrap().photos, vec![real], "the photo that is gone is not in the collection");
        let updated = s.execute("creation.update", &json!({"id": id, "document": doc})).unwrap();
        assert_eq!(updated["pages"], 1);
        assert_eq!(s.catalog.album(AlbumId(id)).unwrap().photos, vec![real]);
        // the layout keeps the placement
        let got = s.execute("creation.get", &json!({"id": id})).unwrap();
        assert!(got["document"].to_string().contains(gone));

        let bad = two_photo_layout([&real.0.to_string(), "not-a-number"]);
        for (command, params) in
            [("creation.save", json!({"kind": "print", "name": "Bad id", "document": bad})), ("creation.update", json!({"id": id, "document": bad}))]
        {
            let e = s.execute(command, &params).unwrap_err().to_string();
            assert!(e.contains("page 1, cell 2") && e.contains("not a photo id"), "{command}: {e}");
        }
        assert_eq!(s.catalog.album(AlbumId(id)).unwrap().photos, vec![real], "a refused update changed nothing");
    }

    /// A render refused for a missing photo says which page and cell place it.
    #[test]
    fn a_render_names_the_cell_that_places_a_missing_photo() {
        let mut s = Session::with_demo();
        let real = s.catalog.photos().next().unwrap().id;
        let doc = two_photo_layout([&real.0.to_string(), "999999999"]);
        let path = lcc_testkit::TempFile::new("cf-missing-photo", "page.jpg");
        let e = s.execute("print.render", &json!({"document": doc, "path": path.to_string_lossy()})).unwrap_err().to_string();
        assert!(e.contains("page 1, cell 2") && e.contains("no photo 999999999"), "{e}");
        assert!(!path.exists());
    }

    /// `{Page}` and `{Pages}` of a book render count as its export counts them: interior pages only.
    #[test]
    fn a_books_pages_are_counted_as_its_export_counts_them() {
        let mut book = lcc_book::Book::default();
        for _ in 0..2 {
            book.pages.push(lcc_book::templates::page("1-full").unwrap());
        }
        assert_eq!(book.settings.cover, lcc_book::CoverType::Hardcover);
        let doc = lcc_book::layoutdoc::to_layout(&book);
        // front cover, two interior pages, back cover
        assert_eq!(page_counts(&doc), vec![(0, 2), (1, 2), (2, 2), (0, 2)]);
        book.settings.cover = lcc_book::CoverType::None;
        assert_eq!(page_counts(&lcc_book::layoutdoc::to_layout(&book)), vec![(1, 2), (2, 2)]);
        // a print counts every page, from 1
        let print = square(3, 1.0);
        assert_eq!(page_counts(&print), vec![(1, 3), (2, 3), (3, 3)]);
        // a book layout that is not a book (no carried book, so the covers are guessed) still gets a count per page
        let mut plain = lcc_book::layoutdoc::to_layout(&book);
        plain.settings = None;
        assert_eq!(page_counts(&plain).len(), plain.pages.len());
    }

    /// `book.render` and the book export draw a page alike for what a layout can say (photos, text cells, the page
    /// colour and graphic); what only the book carries (captions, page text, page numbers) is the export's.
    #[test]
    fn book_render_and_book_export_draw_a_page_alike() {
        let mut s = Session::with_demo();
        let ids: Vec<String> = s.catalog.photos().take(2).map(|p| p.id.0.to_string()).collect();
        let mut book = lcc_book::Book::default();
        book.settings.cover = lcc_book::CoverType::None;
        book.settings.size = lcc_book::BookSize::SmallSquare;
        book.settings.bleed = 0.0;
        book.background.color = [240, 230, 210];
        book.background.graphic = lcc_book::Graphic::Frame;
        let mut page = lcc_book::templates::page("1-full").unwrap();
        if let lcc_book::CellContent::Photo { photo, fill, .. } = &mut page.cells[0].content {
            *photo = Some(ids[0].clone());
            *fill = true;
        }
        book.pages.push(page);
        let doc = lcc_book::layoutdoc::to_layout(&book);
        let dpi = 36.0;
        let rendered = render_document(&mut s, &doc, &RenderOptions { dpi, ..RenderOptions::default() }, &roomy()).unwrap().0;
        let prepared = prepare_jobs(&mut s, &doc, dpi, JobOutput::Raster { bleed: false }, &roomy(), "test").unwrap();
        let photos = run_jobs(prepared).unwrap();
        let mut engine = lcc_text::TextEngine::new();
        let opt = lcc_book::render::Options { dpi, ..Default::default() };
        let direct = lcc_book::render::render_page(&book, lcc_book::PageRef::Page(0), &photos, &mut engine, &opt).unwrap().image;
        let layout = &rendered[0].image;
        assert_eq!((layout.width, layout.height), (direct.width, direct.height));
        let diff: u64 = layout.data.iter().zip(&direct.data).map(|(a, b)| (0..3).map(|k| u64::from(a[k].abs_diff(b[k]))).sum::<u64>()).sum();
        let mean = diff as f64 / (3.0 * layout.data.len() as f64);
        assert!(mean < 2.0, "the two renderers drew different pages: mean difference {mean:.2} of 255");
        // and the page is not blank: the photo covers most of it, the page colour shows at the frame
        assert_ne!(layout.get(layout.width / 2, layout.height / 2), [240, 230, 210, 255]);
    }

    /// A one-photo print whose photo cell is `w` by `h` points.
    fn cell_of(w: f32, h: f32) -> Document {
        let mut doc = Document::new(CreationKind::Print, Page::new(Size { w: w.max(1.0), h: h.max(1.0) }));
        let mut cell = lcc_layout::Cell::photo(lcc_layout::Rect::new(0.0, 0.0, w, h));
        if let Some(p) = cell.as_photo_mut() {
            p.photo = Some("1".into());
        }
        doc.pages.push(lcc_layout::PageLayout { cells: vec![cell], guides: Vec::new() });
        doc
    }

    /// The size a job renders a photo at is the cell's LONGER side, a whole pixel count the layout's rule gives, not one
    /// pixel more for a product that is a whole number but for the arithmetic: a landscape and a portrait cell, a cell
    /// that is a whole number of pixels at the resolution (432 pt at 150 dpi is 900), and the biggest of a photo's cells.
    #[test]
    fn a_job_sizes_a_photo_for_the_longer_side_of_its_cell() {
        let sides = |w: f32, h: f32, dpi: f32| photo_sides(&cell_of(w, h), dpi)["1"];
        assert_eq!(sides(300.0, 100.0, 72.0), 300, "a landscape cell");
        assert_eq!(sides(100.0, 300.0, 72.0), 300, "a portrait cell");
        assert_eq!(sides(432.0, 100.0, 150.0), 900, "a whole number of pixels is not one more");
        assert_eq!(sides(100.0, 432.0, 150.0), 900);
        assert_eq!(sides(8640.0, 10.0, 100.0), 12_000, "at the most a render is, whole");
        let mut two = cell_of(100.0, 50.0);
        let mut big = lcc_layout::Cell::photo(lcc_layout::Rect::new(0.0, 0.0, 40.0, 400.0));
        if let Some(p) = big.as_photo_mut() {
            p.photo = Some("1".into());
        }
        two.pages[0].cells.push(big);
        assert_eq!(photo_sides(&two, 72.0)["1"], 400, "the largest of the photo's cells");
    }

    /// The warning that a photo prints below the resolution asked for says so for the longer side of a cell, not the
    /// shorter, and not for a cell that is exactly as big as a render can be.
    #[test]
    fn the_below_resolution_warning_is_about_the_longer_side_of_a_cell() {
        assert_eq!(below_resolution(&cell_of(12_001.0, 100.0), &Shapes::new(), 72.0), 1, "a wide cell past the limit");
        assert_eq!(below_resolution(&cell_of(100.0, 12_001.0), &Shapes::new(), 72.0), 1, "a tall one");
        assert_eq!(below_resolution(&cell_of(12_000.0, 100.0), &Shapes::new(), 72.0), 0, "at the limit");
        assert_eq!(below_resolution(&cell_of(100.0, 100.0), &Shapes::new(), 72.0), 0, "small");
        assert_eq!(below_resolution(&cell_of(8640.0, 10.0), &Shapes::new(), 100.0), 0, "12,000 whole pixels is not past 12,000");
    }

    /// Every route to a printer is held to the same number of copies: the print crate's (which is the spooler's) and the
    /// plug-in host's own (a plug-in crate cannot see the print crate).
    #[test]
    fn every_route_to_a_printer_has_the_same_copies_limit() {
        assert_eq!(u64::from(lcc_print::job::MAX_COPIES), lcc_plugins::print::MAX_COPIES);
    }

    /// What a job renders each photo at is the layout's size for the cell, kept between 16 and 12,000 pixels: at, one
    /// below and one above each edge, with a zoom and a resolution, and agreeing with the layout's own rule.
    #[test]
    fn a_photo_is_rendered_at_the_layouts_size_between_the_job_limits() {
        let side = |points: f32, zoom: f32, dpi: f32| {
            let mut doc = sided(points);
            if let Some(p) = doc.pages[0].cells[0].as_photo_mut() {
                p.zoom = zoom;
            }
            photo_sides(&doc, dpi)["1"]
        };
        assert_eq!([15.0, 16.0, 17.0].map(|p| side(p, 1.0, 72.0)), [16, 16, 17], "the least is 16");
        assert_eq!([11_999.0, 12_000.0, 12_001.0].map(|p| side(p, 1.0, 72.0)), [11_999, 12_000, 12_000], "the most is 12,000");
        assert_eq!(side(100.0, 2.0, 72.0), 200, "a zoomed photo");
        assert_eq!(side(100.0, 1.0, 144.0), 200, "a finer resolution");
        for (points, zoom, dpi) in [(72.0f32, 1.0f32, 300.0f32), (33.3, 1.5, 150.0), (500.0, 20.0, 72.0), (10.0, f32::NAN, 72.0)] {
            let layout = lcc_layout::render::cell_long_side(f64::from(points), zoom, f64::from(dpi / lcc_layout::PT_PER_INCH));
            assert_eq!(side(points, zoom, dpi), layout.clamp(16, MAX_SIDE), "{points} pt, zoom {zoom}, {dpi} dpi");
        }
    }

    /// A render larger than a preview decodes its source whole, counted as that many pixels up to a cap.
    #[test]
    fn a_render_beyond_a_preview_counts_the_decode_of_its_source() {
        let transient = |side: f32, depth| render_transient(&sided(side), &Shapes::new(), 72.0, depth);
        let px = |side: u64| side * side;
        // at a preview (2,560 px) and one pixel past it
        assert_eq!(transient(2560.0, OutputDepth::U8), px(2560) * 36, "decoded at preview size: nothing more");
        assert_eq!(transient(2561.0, OutputDepth::U8), px(2561) * (36 + 56));
        assert_eq!(transient(2561.0, OutputDepth::U16), px(2561) * (16 + 56), "the same source either way");
        // the cap: 8,000 px is 64 million pixels, one more is counted as 64 million
        assert_eq!(transient(8000.0, OutputDepth::U8), px(8000) * 36 + 64_000_000 * 56);
        assert_eq!(transient(8001.0, OutputDepth::U8), px(8001) * 36 + 64_000_000 * 56, "capped");
        assert_eq!(transient(12000.0, OutputDepth::U8), px(12000) * 36 + 64_000_000 * 56);
        assert_eq!(
            render_transient(&sided(1.0), &Shapes::new(), f32::NAN, OutputDepth::U8),
            px(16) * 36,
            "a NaN resolution is the smallest render, not a panic"
        );
    }

    #[test]
    fn a_jobs_need_counts_renders_and_what_the_output_holds() {
        let doc = square(3, 1.0);
        let need = |depth, output| render_need(&doc, &Shapes::new(), 100.0, depth, output);
        // one render in flight beside them: 100 × 100 pixels at 36 bytes (16 for a 16-bit job); not one for each photo
        let (flight8, flight16) = (10_000 * 36, 10_000 * 16);
        assert_eq!(
            (render_transient(&doc, &Shapes::new(), 100.0, OutputDepth::U8), render_transient(&doc, &Shapes::new(), 100.0, OutputDepth::U16)),
            (flight8, flight16)
        );
        // three renders of 100 × 100, three pages of 10,000 pixels at half a byte encoded
        assert_eq!(need(OutputDepth::U8, JobOutput::Pdf), 3 * 40_000 + 15_000 + flight8);
        assert_eq!(need(OutputDepth::U16, JobOutput::Pdf), 3 * 160_000 + 15_000 + flight16, "16 bytes a pixel");
        let paged = JobOutput::Paged { dpi: 100.0, bleed: false };
        assert_eq!(need(OutputDepth::U8, paged), 3 * 40_000 + 40_000 + 15_000 + flight8, "one page bitmap");
        // a draft print: photos at a lower resolution, pages at the full one
        let draft = JobOutput::Paged { dpi: 200.0, bleed: false };
        assert_eq!(need(OutputDepth::U8, draft), 3 * 40_000 + 160_000 + 60_000 + flight8);
        let mut turning = doc.clone();
        for c in turning.pages.iter_mut().flat_map(|p| &mut p.cells) {
            if let CellKind::Photo(p) = &mut c.kind {
                p.rotate_to_fit = true;
            }
        }
        assert_eq!(render_need(&turning, &Shapes::new(), 100.0, OutputDepth::U16, JobOutput::Pdf), 3 * 220_000 + 15_000 + flight16, "both ways up");
        assert_eq!(need(OutputDepth::U8, JobOutput::Raster { bleed: false }), 3 * 40_000 + 3 * 40_000 + flight8, "every page bitmap");
        // a book export states its own pipeline: its working set once, what each page leaves held for each page
        let book = JobOutput::Book { working: 1_000_000, kept_per_page: 7_000 };
        assert_eq!(need(OutputDepth::U8, book), 3 * 40_000 + 1_000_000 + 3 * 7_000 + flight8);
        assert_eq!(need(OutputDepth::U8, JobOutput::Book { working: 5, kept_per_page: u64::MAX }), u64::MAX, "saturates");
        assert_eq!(render_transient(&square(0, 1.0), &Shapes::new(), 100.0, OutputDepth::U8), 0, "no photo, no render");
        let huge = render_need(&doc, &Shapes::new(), f32::MAX, OutputDepth::U16, JobOutput::Raster { bleed: true });
        assert!(huge > 1 << 40, "saturates, no overflow: {huge}");
        assert!(render_need(&doc, &Shapes::new(), f32::NAN, OutputDepth::U8, JobOutput::Pdf) < 1 << 20);
    }

    /// Renders made at once follow the room the grant has: one more for each two `render_transient` it leaves (half of
    /// what is left is kept for another job), up to the photos there are and this computer's own width.
    #[test]
    fn renders_at_once_follow_the_room_the_grant_leaves() {
        let mut s = Session::with_demo();
        let (doc, _) = sheet_of(&s, 4, false);
        let (dpi, output) = (40.0, JobOutput::Pdf);
        let need = render_need(&doc, &Shapes::new(), dpi, OutputDepth::U8, output);
        let each = render_transient(&doc, &Shapes::new(), dpi, OutputDepth::U8);
        let width_with = |grant: u64, s: &mut Session| {
            let budget = JobBudget { ledger: MemoryLedger::new(), machine: MachineMemory::default(), override_bytes: Some(grant) };
            prepare_jobs(s, &doc, dpi, output, &budget, "t").map(|p| p.width)
        };
        assert!(width_with(need - 1, &mut s).is_err(), "the least it can run on");
        let most = 4.min(render_width());
        for extra in 0..most {
            let extra = extra as u64;
            assert_eq!(width_with(need + 2 * extra * each, &mut s).ok(), Some(extra as usize + 1), "room for {extra} more");
            if extra > 0 {
                assert_eq!(width_with(need + 2 * extra * each - 1, &mut s).ok(), Some(extra as usize), "one byte short of {extra} more");
            }
        }
        assert_eq!(width_with(u64::MAX, &mut s).ok(), Some(most), "never more than the computer makes at once or the photos there are");
    }

    /// Runs a four-photo job with `reading` as the system's pressure and `policy`, recording the row's notes.
    fn run_under(
        reading: Option<lcc_sysmem::PressureReading>,
        policy: crate::pressure_watch::PressurePolicy,
        cancel_after: Option<usize>,
    ) -> (std::result::Result<PreparedPhotos, RenderStop>, Vec<crate::pressure_watch::Note>, usize, JobBudget) {
        use std::sync::Mutex;
        let mut s = Session::with_demo();
        let (doc, _) = sheet_of(&s, 4, false);
        let budget = roomy();
        let prepared = prepare_jobs(&mut s, &doc, 40.0, JobOutput::Pdf, &budget, "t").unwrap();
        let notes = Mutex::new(Vec::new());
        let slept = Mutex::new(0usize);
        let (get, say) = (|| reading, |n| notes.lock().unwrap().push(n));
        let cancelled = || cancel_after.is_some_and(|n| *slept.lock().unwrap() >= n);
        let sleep = |_| *slept.lock().unwrap() += 1;
        let watch = Watch { policy, reading: &get, note: &say, cancelled: &cancelled, sleep: &sleep };
        let r = run_jobs_watched(prepared, &|_| true, &watch);
        let (notes, slept) = (notes.into_inner().unwrap(), slept.into_inner().unwrap());
        (r, notes, slept, budget)
    }

    /// A run on a row clears the row's memory note when the renders are done, goes on until the row is stopped, and a run
    /// that was stopped leaves the note as it was (nothing was done; the row is about to end).
    #[test]
    fn a_run_on_a_row_clears_its_memory_note_when_done_and_stops_when_the_row_does() {
        use crate::pressure_watch::{Note, PressurePolicy};
        use std::sync::Mutex;
        let run = |stopped_at_once: bool| {
            let mut s = Session::with_demo();
            let (doc, _) = sheet_of(&s, 4, false);
            let prepared = prepare_jobs(&mut s, &doc, 40.0, JobOutput::Pdf, &roomy(), "t").unwrap();
            let notes = Mutex::new(Vec::new());
            let (get, say) = (|| None, |n| notes.lock().unwrap().push(n));
            let cancelled = move || stopped_at_once;
            let sleep = |_| {};
            let watch = Watch { policy: PressurePolicy::here_sync(), reading: &get, note: &say, cancelled: &cancelled, sleep: &sleep };
            let r = run_jobs_on_row(prepared, &watch);
            (r, notes.into_inner().unwrap())
        };
        let (done, notes) = run(false);
        assert_eq!(done.unwrap().images.len(), 4);
        assert_eq!(notes, [Note::Clear], "one clear, after the renders");
        let (stopped, notes) = run(true);
        assert_eq!(stopped.err(), Some(RenderStop::Cancelled));
        assert!(notes.is_empty(), "a stopped run says nothing more: {notes:?}");
    }

    /// Renders are held on disk only when asked for, offered and a scratch folder exists; in every other combination they are
    /// held in memory (and a job asked to spill with nowhere to spill to is not an error here: the precheck decides that).
    #[test]
    fn a_job_is_held_on_disk_only_when_it_is_asked_to_and_has_a_folder() {
        let dir = lcc_testkit::TempDir::new("lc-spilling-choice");
        for (spill, folder, on_disk) in [(false, false, false), (false, true, false), (true, false, false), (true, true, true)] {
            let mut s = Session::with_demo();
            s.scratch_dir = folder.then(|| dir.join("scratch"));
            let (doc, _) = sheet_of(&s, 3, false);
            let prepared = prepare_jobs_spilling(&mut s, &doc, 40.0, OutputDepth::U8, JobOutput::Pdf, &roomy(), "t", spill).unwrap();
            assert_eq!(prepared.scratch.is_some(), on_disk, "spill {spill}, scratch folder {folder}");
            let photos = run_jobs(prepared).unwrap();
            assert_eq!(
                photos.images.len(),
                if on_disk { 0 } else { 3 },
                "memory holds the images unless they are on disk (spill {spill}, folder {folder})"
            );
        }
    }

    fn critical(trust: lcc_sysmem::Trust) -> Option<lcc_sysmem::PressureReading> {
        Some(lcc_sysmem::PressureReading { level: lcc_sysmem::Pressure::Critical, trust })
    }

    #[test]
    fn a_job_pauses_for_critical_memory_then_goes_on_and_a_stop_writes_nothing() {
        use crate::pressure_watch::{Note, PressurePolicy};
        use std::time::Duration;
        let policy = |stops_job| PressurePolicy { pause: Duration::from_millis(300), stops_job };
        // pause 300 ms in slices of 100, then on: every photo rendered, the claim kept with the photos
        let (r, notes, slept, budget) = run_under(critical(lcc_sysmem::Trust::Trusted), policy(false), None);
        let photos = r.unwrap();
        assert_eq!((photos.images.len(), slept), (4, 3), "paused once, in all");
        assert_eq!(notes, [Note::Paused, Note::Continuing]);
        assert_eq!(budget.ledger.claims().len(), 1, "held while the photos are");
        drop(photos);
        assert!(budget.ledger.claims().is_empty());

        // an advisory reading only says so
        let (r, notes, slept, _) = run_under(critical(lcc_sysmem::Trust::Advisory), policy(true), None);
        assert_eq!((r.unwrap().images.len(), slept, notes), (4, 0, vec![Note::Low]));

        // with the stop on, memory still critical when the pause is spent ends the job with what it held, and frees it
        let (r, notes, slept, budget) = run_under(critical(lcc_sysmem::Trust::Trusted), policy(true), None);
        let Err(RenderStop::Pressure(refusal)) = r else { panic!("{:?}", r.map(|p| p.images.len())) };
        assert_eq!((slept, notes), (3, vec![Note::Paused]));
        assert_eq!((refusal.basis, refusal.holder), (crate::refusal::Basis::PressureStop, Some(crate::refusal::Holder::Pressure)));
        assert!(refusal.needed > 0 && refusal.needed == refusal.granted);
        assert!(budget.ledger.claims().is_empty(), "nothing is held by a stopped job");

        // the stop reaches a caller as the typed error, with a message that says nothing was written
        let e = PrepareError::from(RenderStop::Pressure(refusal)).into_engine("this render", "use fewer photos");
        let EngineError::ResourceLimit { refusal, msg } = e else { panic!("{e:?}") };
        assert_eq!(refusal.basis, crate::refusal::Basis::PressureStop);
        assert!(msg.contains("stopped") && msg.contains("nothing was written") && msg.contains("close other apps"), "{msg}");

        // ✕ ends a pause within a slice
        let (r, _, slept, budget) = run_under(critical(lcc_sysmem::Trust::Trusted), policy(false), Some(1));
        assert_eq!((r.err(), slept), (Some(RenderStop::Cancelled), 1));
        assert!(budget.ledger.claims().is_empty());
    }

    #[test]
    fn a_synchronous_caller_never_pauses_for_memory() {
        use crate::pressure_watch::PressurePolicy;
        let (r, notes, slept, _) = run_under(critical(lcc_sysmem::Trust::Trusted), PressurePolicy::here_sync(), None);
        assert_eq!((r.is_ok(), slept), (!crate::pressure_watch::CRITICAL_STOPS_JOB, 0));
        assert!(notes.len() <= 1);
    }

    #[test]
    fn a_photo_over_the_render_limit_is_said() {
        // 120 in at 100 dpi is 12,000 px, the most one render is; a little more prints below the resolution
        assert_eq!(
            (below_resolution(&square(1, 120.0), &Shapes::new(), 100.0), below_resolution_warning(&square(1, 120.0), &Shapes::new(), 100.0)),
            (0, None)
        );
        assert_eq!(below_resolution(&square(2, 120.0), &Shapes::new(), 100.1), 2);
        let over = below_resolution_warning(&square(2, 120.0), &Shapes::new(), 100.1).unwrap();
        assert!(over.starts_with("2 photo(s)") && over.contains("12000"), "{over}");
    }

    /// A grid of `n` photos of the demo library, four to a page.
    fn sheet_of(s: &Session, n: usize, rotate: bool) -> (Document, lcc_print::PrintSettings) {
        let ids: Vec<String> = s.catalog.photos().take(n).map(|p| p.id.0.to_string()).collect();
        let mut settings = lcc_print::PrintSettings::default();
        settings.job.dpi = 40.0;
        settings.layout =
            lcc_print::job::LayoutStyle::SingleImage { grid: lcc_layout::grid::Grid { rows: 2, cols: 2, ..lcc_layout::grid::Grid::new(2, 2) } };
        settings.image.rotate_to_fit = rotate;
        settings.options.page_numbers = true;
        (settings.build(&ids).unwrap(), settings)
    }

    fn scratch_is_empty(root: &std::path::Path) -> bool {
        std::fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_none())
    }

    /// Renders kept on disk make the same file as renders held in memory, finish and all, and leave nothing behind.
    #[test]
    fn a_job_on_disk_prints_the_same_pages_as_one_in_memory() {
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lc-spill-parity");
        let root = dir.join("scratch");
        let (doc, mut settings) = sheet_of(&s, 12, true);
        settings.job.sharpening = lcc_print::PrintSharpening::High;
        let finish = || PrintFinish {
            sharpening: lcc_print::PrintSharpening::High,
            media: lcc_print::PrintMedia::Glossy,
            color: lcc_print::color::ColorJob::load(&lcc_print::job::PrintColor { adjust: true, brightness: 20.0, ..Default::default() }).unwrap(),
        };
        let text = lcc_print::text::ShapedText::new();
        settings.options.page_numbers = true;
        let mut made = Vec::new();
        for spill in [false, true] {
            let mut prepared = match spill {
                false => prepare_jobs(&mut s, &doc, 40.0, JobOutput::Pdf, &roomy(), "t"),
                true => prepare_jobs_on_disk(&mut s, &doc, 40.0, JobOutput::Pdf, &roomy(), "t", &root),
            }
            .unwrap();
            prepared.set_finish(finish());
            let photos = run_jobs(prepared).unwrap();
            assert_eq!(photos.disk.is_some(), spill);
            let pdf = lcc_print::output::to_pdf(&doc, &settings, &photos, &text, &Default::default(), &mut |_, _| true).unwrap();
            let jpeg = lcc_print::output::to_jpeg(&doc, &settings, &photos, &text, &mut |_, _| true).unwrap();
            assert!(pdf.warnings.is_empty() && jpeg.warnings.is_empty(), "{:?} {:?}", pdf.warnings, jpeg.warnings);
            made.push((pdf.files, jpeg.files));
        }
        assert_eq!(made[0], made[1]);
        assert!(scratch_is_empty(&root));
        // and the finish is in both: a job without one makes a different file
        let plain = run_jobs(prepare_jobs(&mut s, &doc, 40.0, JobOutput::Pdf, &roomy(), "t").unwrap()).unwrap();
        let pdf = lcc_print::output::to_pdf(&doc, &settings, &plain, &text, &Default::default(), &mut |_, _| true).unwrap();
        assert_ne!(pdf.files, made[0].0);
    }

    #[test]
    fn sixteen_bit_renders_are_finished_too() {
        let mut s = Session::with_demo();
        let (doc, _) = sheet_of(&s, 2, false);
        let mut run = |finish: Option<PrintFinish>| {
            let mut prepared = prepare_jobs_depth(&mut s, &doc, 40.0, OutputDepth::U16, JobOutput::Pdf, &roomy(), "t").unwrap();
            if let Some(finish) = finish {
                prepared.set_finish(finish);
            }
            run_jobs(prepared).unwrap().deep
        };
        let color = lcc_print::color::ColorJob::load(&lcc_print::job::PrintColor { adjust: true, brightness: 20.0, ..Default::default() }).unwrap();
        let finish = PrintFinish { sharpening: lcc_print::PrintSharpening::Off, media: lcc_print::PrintMedia::Matte, color };
        let (plain, finished) = (run(None), run(Some(finish)));
        assert!(!plain.is_empty());
        for (id, deep) in &plain {
            assert_ne!(deep.data, finished[id].data, "{id}");
        }
        // print sharpening alone reaches the deep renders too, and leaves their size
        let sharpen = PrintFinish { sharpening: lcc_print::PrintSharpening::High, media: lcc_print::PrintMedia::Matte, color: Default::default() };
        let sharpened = run(Some(sharpen));
        for (id, deep) in &plain {
            let got = &sharpened[id];
            assert_eq!((got.width, got.height, got.data.len()), (deep.width, deep.height, deep.data.len()), "{id}");
            assert_ne!(deep.data, got.data, "{id}");
        }
    }

    /// A render that can't be read back stops the job: it never becomes a grey box on paper.
    #[test]
    fn a_lost_scratch_file_stops_the_output() {
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lc-spill-lost");
        let root = dir.join("scratch");
        let (doc, settings) = sheet_of(&s, 3, true);
        let prepared = prepare_jobs_on_disk(&mut s, &doc, 40.0, JobOutput::Pdf, &roomy(), "t", &root).unwrap();
        let photos = run_jobs(prepared).unwrap();
        for job in std::fs::read_dir(&root).unwrap() {
            for file in std::fs::read_dir(job.unwrap().path()).unwrap() {
                let path = file.unwrap().path();
                if path.extension().is_some_and(|e| e == "rgba") {
                    std::fs::remove_file(path).unwrap();
                }
            }
        }
        let text = lcc_print::text::ShapedText::new();
        let pdf = lcc_print::output::to_pdf(&doc, &settings, &photos, &text, &Default::default(), &mut |_, _| true);
        assert!(pdf.is_err_and(|e| e.to_string().contains("scratch file")));
        assert!(lcc_print::output::to_jpeg(&doc, &settings, &photos, &text, &mut |_, _| true).is_err());
    }

    /// The disk is offered only where it lets this computer do what it otherwise can't.
    #[test]
    fn the_disk_is_offered_where_it_would_help() {
        let s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lc-spill-offer");
        let root = Some(dir.path());
        let (doc, _) = sheet_of(&s, 24, false);
        let need = render_need(&doc, &Shapes::new(), 40.0, OutputDepth::U8, JobOutput::Pdf);
        let (spilled, scratch) = spill_need(&doc, &Shapes::new(), 40.0, JobOutput::Pdf);
        assert!(spilled < need, "{spilled} {need}");
        assert!(scratch > 0);
        let budget = |bytes| JobBudget { override_bytes: Some(bytes), ..roomy() };
        let ask = |bytes, asked, depth, output, root| precheck_print(&doc, &Shapes::new(), 40.0, depth, output, &budget(bytes), root, asked);
        let offered = |r: std::result::Result<bool, PrepareError>| match r {
            Err(PrepareError::Refusal(refusal)) => Some(refusal.disk_offer()),
            _ => None,
        };
        let (u8_, pdf) = (OutputDepth::U8, JobOutput::Pdf);
        // it fits: held in memory, asked or not
        assert!(matches!(ask(need, true, u8_, pdf, root), Ok(false)));
        // one byte short: offered, and taken when asked for
        assert_eq!(offered(ask(need - 1, false, u8_, pdf, root)), Some(Some(scratch)));
        assert!(matches!(ask(need - 1, true, u8_, pdf, root), Ok(true)));
        assert!(matches!(ask(spilled, true, u8_, pdf, root), Ok(true)));
        // too small even on disk, 16-bit, pictures held all at once, no scratch folder: a plain refusal
        for refused in [
            ask(spilled - 1, true, u8_, pdf, root),
            ask(need - 1, true, OutputDepth::U16, pdf, root),
            ask(1, true, u8_, JobOutput::Raster { bleed: false }, root),
            ask(need - 1, true, u8_, pdf, None),
        ] {
            assert_eq!(offered(refused), Some(None));
        }
        // a single photo takes more on disk than in memory
        let (one, _) = sheet_of(&s, 1, false);
        let need_one = render_need(&one, &Shapes::new(), 40.0, u8_, pdf);
        let r = precheck_print(&one, &Shapes::new(), 40.0, u8_, pdf, &budget(need_one - 1), root, true);
        assert_eq!(offered(r), Some(None));
        // nor where Rotate to Fit has a PDF keep both ways up of every photo: nothing to gain
        let (turned, _) = sheet_of(&s, 12, true);
        assert!(spill_need(&turned, &Shapes::new(), 40.0, pdf).0 >= render_need(&turned, &Shapes::new(), 40.0, u8_, pdf));
    }

    /// The disk's room is the need and 1 GiB to spare; asked for without it, the reason is given.
    #[test]
    fn the_disk_needs_room_to_spare() {
        let s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lc-spill-room");
        let (doc, _) = sheet_of(&s, 24, false);
        let need = render_need(&doc, &Shapes::new(), 40.0, OutputDepth::U8, JobOutput::Pdf);
        let scratch = spill_need(&doc, &Shapes::new(), 40.0, JobOutput::Pdf).1;
        let budget = JobBudget { override_bytes: Some(need - 1), ..roomy() };
        let with = |free: u64| disk_for(&doc, &Shapes::new(), 40.0, OutputDepth::U8, JobOutput::Pdf, &budget, Some(dir.path()), &|_| Some(free));
        assert_eq!(with(scratch + DISK_SPARE), Disk::Offer { scratch, free: scratch + DISK_SPARE });
        assert_eq!(with(scratch + DISK_SPARE - 1), Disk::NoRoom { scratch, free: scratch + DISK_SPARE - 1 });
        let unknown = disk_for(&doc, &Shapes::new(), 40.0, OutputDepth::U8, JobOutput::Pdf, &budget, Some(dir.path()), &|_| None);
        assert_eq!(unknown, Disk::NoUse);
        // asked for without the room: still the refusal, with what is missing; not asked, nothing about the disk
        let advice = |asked: bool| match precheck_print_with(
            &doc,
            &Shapes::new(),
            40.0,
            OutputDepth::U8,
            JobOutput::Pdf,
            &budget,
            Some(dir.path()),
            asked,
            &|_| Some(scratch),
        ) {
            Err(PrepareError::Refusal(refusal)) => (refusal.disk_offer(), refusal.advice),
            other => panic!("{asked}: {:?}", other.map_err(|e| e.into_engine("x", "y").to_string())),
        };
        let missing = crate::refusal::Advice::FreeDiskSpace { needed_bytes: scratch + DISK_SPARE, free_bytes: scratch };
        let (offer, list) = advice(true);
        assert!(offer.is_none() && list.contains(&missing), "{list:?}");
        assert!(!advice(false).1.contains(&missing));
        // weighing the disk clears what a cut-off job left
        let left = dir.join("spill-1-0");
        std::fs::create_dir(&left).unwrap();
        std::fs::write(left.join("lock"), b"").unwrap();
        with(0);
        assert!(!left.exists());
    }

    /// Nothing is asked about a photo that isn't there, and a wrong `spill` is an error whatever is rendered.
    #[test]
    fn a_render_that_cannot_run_is_refused_before_it_is_asked_about() {
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lc-render-order");
        let gone = vec![u64::MAX; 201];
        for (command, name, params) in [
            ("export.contactSheet", "c.pdf", json!({"ids": gone, "columns": 1, "rows": 1})),
            ("print.render", "p.pdf", json!({"ids": gone, "template": "1 Large with Stroke"})),
            ("print.render", "p.jpg", json!({"ids": gone, "template": "1 Large with Stroke"})),
        ] {
            let mut p = params.clone();
            p["path"] = json!(dir.join(name).to_string_lossy());
            let e = s.execute(command, &p).unwrap_err();
            assert!(e.to_string().contains("no photo"), "{command} {name}: {e}");
        }
        let id = s.catalog.photos().next().unwrap().id.0;
        for name in ["p.pdf", "p.jpg"] {
            let p = json!({"ids": [id], "template": "1 Large with Stroke", "dpi": 40, "path": dir.join(name).to_string_lossy(), "spill": "yes"});
            let e = s.execute("print.render", &p).unwrap_err();
            assert!(e.to_string().contains("`spill`"), "{name}: {e}");
        }
    }

    /// The commands: a script is told of the disk in the refusal, takes it with `spill`, and nothing is left.
    #[test]
    fn a_script_takes_the_disk_it_is_offered() {
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lc-spill-commands");
        let root = dir.join("scratch");
        s.scratch_dir = Some(root.clone());
        let ids: Vec<_> = s.catalog.photos().take(24).map(|p| p.id.0).collect();
        for (command, name, params) in [
            ("export.contactSheet", "c.pdf", json!({"ids": ids, "columns": 2, "rows": 2})),
            ("print.render", "p.pdf", json!({"ids": ids, "template": "1 Large with Stroke", "dpi": 40})),
        ] {
            let path = dir.join(name);
            let mut p = params.clone();
            p["path"] = json!(path.to_string_lossy());
            s.job_memory_override = Some(1);
            let needed = s.execute(command, &p).unwrap_err().wire_data().unwrap()["needed"].as_u64().unwrap();
            s.job_memory_override = Some(needed - 1);
            let e = s.execute(command, &p).unwrap_err();
            assert_eq!(e.kind(), crate::ErrorKind::ResourceLimit, "{command}: {e}");
            let advice = e.wire_data().unwrap()["advice"].to_string();
            assert!(advice.contains("useDisk") && advice.contains("scratchBytes"), "{command}: {advice}");
            p["spill"] = json!("yes");
            assert!(s.execute(command, &p).is_err_and(|e| e.to_string().contains("`spill`")), "{command}");
            assert!(!path.exists(), "{command}");
            p["spill"] = json!(true);
            s.execute(command, &p).unwrap();
            assert!(path.exists() && scratch_is_empty(&root), "{command}");
        }
    }

    /// A render stopped part way leaves no scratch files.
    #[test]
    fn a_cancelled_job_on_disk_leaves_nothing() {
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lc-spill-cancel");
        let root = dir.join("scratch");
        let (doc, _) = sheet_of(&s, 12, true);
        let prepared = prepare_jobs_on_disk(&mut s, &doc, 40.0, JobOutput::Pdf, &roomy(), "t", &root).unwrap();
        assert!(!scratch_is_empty(&root));
        assert!(matches!(run_jobs_counted(prepared, &|done| done < 4), Err(RenderStop::Cancelled)));
        assert!(scratch_is_empty(&root));
    }

    /// A large job runs only once its whole review is echoed back; a stale or bare one asks again, and nothing is
    /// written without it.
    #[test]
    fn a_large_job_waits_for_its_review_to_be_echoed() {
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lc-print-confirm");
        let id = s.catalog.photos().next().unwrap().id.0;
        for (command, name, params) in [
            ("export.contactSheet", "c.pdf", json!({"ids": vec![id; 201], "columns": 1, "rows": 1, "captions": false})),
            ("print.render", "p.pdf", json!({"template": "1 Large with Stroke", "ids": vec![id; 201], "dpi": 40})),
        ] {
            let path = dir.join(name);
            let mut p = params.clone();
            p["path"] = json!(path.to_string_lossy());
            let e = s.execute(command, &p).unwrap_err();
            assert_eq!(e.kind(), crate::ErrorKind::NeedsConfirmation, "{command}: {e}");
            let review = e.wire_data().unwrap();
            assert_eq!((review["pages"].as_u64(), &review["triggers"]), (Some(201), &json!(["pages"])), "{command}");
            let mut stale = review.clone();
            stale["pages"] = json!(200);
            for given in [json!(true), stale] {
                p["confirmReview"] = given.clone();
                assert!(s.execute(command, &p).is_err(), "{command}: {given}");
                assert!(!path.exists(), "{command}: {given}");
            }
            p["confirmReview"] = review;
            s.execute(command, &p).unwrap();
            assert!(path.exists(), "{command}");
        }
    }

    #[test]
    fn the_paper_area_setting_is_set_and_refused_at_its_bounds() {
        let mut s = Session::new();
        let mut set = |p: Value| s.execute("app.printConfirmArea", &p).map(|r| r["m2"].as_f64().unwrap());
        assert_eq!(set(json!({})).unwrap(), 7.723144);
        for ok in [0.01, 1.5, 1000.0] {
            assert_eq!(set(json!({"m2": ok})).unwrap(), ok);
        }
        for bad in [json!(0.009), json!(1000.1), json!(0), json!(-1), json!("2")] {
            assert!(set(json!({"m2": bad})).is_err(), "{bad}");
        }
        assert_eq!(set(json!({})).unwrap(), 1000.0, "a refused figure changes nothing");
        assert_eq!(set(json!({"m2": null})).unwrap(), 7.723144);
    }

    /// Every command that renders a layout is admitted against the pool: refused with figures when it can't be held.
    #[test]
    fn every_render_command_is_held_to_the_memory_budget() {
        let mut s = Session::with_demo();
        s.job_memory_override = Some(1);
        let dir = lcc_testkit::TempDir::new("lc-render-budget");
        let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
        let cases = [
            ("print.render", "a.pdf", json!({"template": "2×2 Cells", "ids": ids})),
            ("print.render", "a.jpg", json!({"template": "2×2 Cells", "ids": ids})),
            ("export.contactSheet", "c.pdf", json!({"ids": ids})),
        ];
        for (command, name, mut params) in cases {
            let path = dir.join(name);
            params["path"] = json!(path.to_string_lossy());
            let e = s.execute(command, &params).unwrap_err();
            assert_eq!(e.kind(), crate::ErrorKind::ResourceLimit, "{command} {name}: {e}");
            assert!(!path.exists(), "{command} {name}");
        }
        s.job_memory_override = None;
        let path = dir.join("ok.jpg");
        let r = s.execute("print.render", &json!({"template": "2×2 Cells", "ids": ids, "dpi": 30, "path": path.to_string_lossy()}));
        assert_eq!(r.unwrap()["warnings"], json!([]));
    }

    /// The limit is applied by the command's own path: with a figure at what the sheet needs it is made, one byte
    /// under it is refused with the figures, and the claim lasts as long as the sheet does.
    #[test]
    fn contact_sheet_limit_is_applied_to_the_sheet() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(3).map(|p| p.id.0).collect();
        let p = json!({"ids": ids, "columns": 3, "rows": 4, "captions": false});
        let budget = |override_bytes| JobBudget {
            ledger: MemoryLedger::new(),
            machine: MachineMemory { total: Some(64 << 30), ..Default::default() },
            override_bytes,
        };
        let open = budget(None);
        let work = prepare_contact_sheet_within(&mut s, &p, &open).unwrap();
        let need = render_need(&work.doc, &Shapes::new(), work.settings.job.dpi, OutputDepth::U8, JobOutput::Pdf);
        assert!(need > 0 && work.len() == 3);
        // the least it can run on, and one more render at once for as many as this computer makes (at most two more)
        let each = render_transient(&work.doc, &Shapes::new(), work.settings.job.dpi, OutputDepth::U8);
        let claimed = open.ledger.claims().iter().map(|c| c.bytes).collect::<Vec<_>>();
        assert!(claimed.len() == 1 && claimed[0] >= need && claimed[0] <= need + 2 * each && (claimed[0] - need).is_multiple_of(each), "{claimed:?}");
        let doc = work.run(&|_| true).unwrap();
        assert!(!doc.bytes.is_empty());
        assert_eq!(open.ledger.claims().len(), 1, "held while the bytes are");
        drop(doc);
        assert!(open.ledger.claims().is_empty());

        assert!(prepare_contact_sheet_within(&mut s, &p, &budget(Some(need))).is_ok(), "at the figure");
        let e = prepare_contact_sheet_within(&mut s, &p, &budget(Some(need - 1))).err().unwrap();
        let text = e.to_string();
        assert!(text.contains("fewer photos") && text.contains("bigger grid") && text.contains("MB of memory") && text.contains("GiB"), "{text}");
        let EngineError::ResourceLimit { refusal, .. } = e else { panic!("{e:?}") };
        assert_eq!((refusal.needed, refusal.granted, refusal.basis), (need, need - 1, crate::refusal::Basis::Override));
        // two sheets prepared one after the other see each other: on a machine with room for one, the second is told
        // what holds the memory (a small machine, so that the floor is just under what a sheet needs)
        let shared = MemoryLedger::new();
        let small = || JobBudget {
            ledger: shared.clone(),
            machine: MachineMemory { total: Some(4 * need - 4), standing: need, ..Default::default() },
            override_bytes: None,
        };
        let first = prepare_contact_sheet_within(&mut s, &p, &small()).unwrap();
        let e = prepare_contact_sheet_within(&mut s, &p, &small()).err().unwrap();
        let EngineError::ResourceLimit { refusal, .. } = e else { panic!("{e:?}") };
        let held = shared.claims()[0].bytes;
        assert!(held >= need);
        assert_eq!(refusal.holder, Some(crate::refusal::Holder::Render { bytes: held }));
        drop(first);
        assert!(prepare_contact_sheet_within(&mut s, &p, &small()).is_ok(), "given back");

        // any other refusal stays a message
        let other = prepare_contact_sheet_within(&mut s, &json!({"ids": []}), &budget(None)).err().unwrap();
        assert_eq!(other.kind(), crate::ErrorKind::Other, "{other}");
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
        work.prepared.jobs.clear();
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

    /// Page numbers go before the extension of the file name, not of a folder. The same rule
    /// names the Print module's JPEG pages (width 1, `.jpg` by default) and `print.render`'s
    /// (width 3, no default).
    #[test]
    fn numbered_paths_keep_the_extension_last() {
        // (path, page) → print.render's names: three digits, an extension only when there is one
        for (path, page, want) in [
            ("out.jpg", 2, "out-002.jpg"),
            ("/tmp/a.b/out.png", 12, "/tmp/a.b/out-012.png"),
            ("/tmp/my.dir/out", 3, "/tmp/my.dir/out-003"),
            ("out", 1, "out-001"),
            ("no_ext", 2, "no_ext-002"),
            ("C:\\x.y\\out", 4, "C:\\x.y\\out-004"),
            ("C:\\x.y\\out.TIF", 4, "C:\\x.y\\out-004.TIF"),
            ("a.tar.gz", 5, "a.tar-005.gz"),
            ("x.JPG", 2, "x-002.JPG"),
            ("", 1, "-001"),
            ("dir/", 1, "dir/-001"),
            ("a.b/", 1, "a.b/-001"),
            ("é.写真/ü.jpg", 9, "é.写真/ü-009.jpg"),
            // a leading dot is part of the name, not an extension (the `dot > 0` boundary)
            (".hidden", 2, ".hidden-002"),
            ("/x/.hidden", 2, "/x/.hidden-002"),
            (".jpg", 2, ".jpg-002"),
            ("out/.jpg", 2, "out/.jpg-002"),
            ("C:\\x\\.jpg", 2, "C:\\x\\.jpg-002"),
            (".a.jpg", 2, ".a-002.jpg"),
            // a name ending in a dot has an empty extension
            ("x.", 2, "x-002."),
            ("/y.z/x.", 2, "/y.z/x-002."),
        ] {
            assert_eq!(numbered_page_path(path, page, 3, None), want, "{path:?} page {page}");
        }
        // the width pads with zeros and never cuts a number
        assert_eq!(numbered_page_path("out.jpg", 5, 1, None), "out-5.jpg");
        assert_eq!(numbered_page_path("out.jpg", 5, 0, None), "out-5.jpg");
        assert_eq!(numbered_page_path("out.jpg", 1000, 3, None), "out-1000.jpg");
        assert_eq!(numbered_page_path("out.jpg", 7, 5, None), "out-00007.jpg");
        // a default extension fills in a missing or empty one and never replaces a given one
        for (path, want) in [
            ("Print", "Print-2.jpg"),
            ("Print.", "Print-2.jpg"),
            ("Print.jpg", "Print-2.jpg"),
            ("Print.PNG", "Print-2.PNG"),
            ("dir.v2/Print", "dir.v2/Print-2.jpg"),
            ("dir/", "dir/-2.jpg"),
            (".jpg", ".jpg-2.jpg"),
            ("/x/.jpg", "/x/.jpg-2.jpg"),
            (".hidden", ".hidden-2.jpg"),
            ("a.tar.gz", "a.tar-2.gz"),
        ] {
            assert_eq!(numbered_page_path(path, 2, 1, Some("jpg")), want, "{path:?}");
        }
        // both callers split a name the same way: only the padding and the default differ
        for path in ["out.jpg", "a.b/out", "a.b/", "", ".jpg", "/x/.jpg", ".hidden", "x.", "x.JPG", "a.tar.gz", "C:\\a.b\\c"] {
            let engine = numbered_page_path(path, 1, 3, None);
            let module = numbered_page_path(path, 1, 1, None);
            assert_eq!(engine.replacen("-001", "-1", 1), module, "{path:?}");
        }
        // one page keeps its path whatever it is; several are numbered from 1; none are none
        assert_eq!(page_paths("any.thing/.x.", 1, 3, None), ["any.thing/.x."]);
        assert_eq!(page_paths("out.png", 3, 3, None), ["out-001.png", "out-002.png", "out-003.png"]);
        assert_eq!(page_paths("Print", 2, 1, Some("jpg")), ["Print-1.jpg", "Print-2.jpg"]);
        assert!(page_paths("out.png", 0, 3, None).is_empty());
    }

    /// A square print layout of `side` points holding one photo.
    fn square_doc(photo: u64, side: f32) -> Value {
        let mut doc = Document::new(CreationKind::Print, Page::new(Size { w: side, h: side }));
        let mut cell = lcc_layout::Cell::photo(lcc_layout::Rect::new(0.0, 0.0, side, side));
        if let Some(p) = cell.as_photo_mut() {
            p.photo = Some(photo.to_string());
        }
        doc.pages.push(lcc_layout::PageLayout { cells: vec![cell], guides: Vec::new() });
        serde_json::from_str(&doc.to_json().unwrap()).unwrap()
    }

    /// The text of a PDF file (its objects are written as plain text apart from the streams).
    fn pdf_text(path: &std::path::Path) -> String {
        String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned()
    }

    /// The numbers after `key` (`/Width `, `/MediaBox [0 0 `…) in a PDF's text.
    fn numbers_after(text: &str, key: &str) -> Vec<f64> {
        text.split(key).skip(1).filter_map(|t| t.split(|c: char| !(c.is_ascii_digit() || c == '.')).next()?.parse().ok()).collect()
    }

    #[test]
    fn print_render_takes_a_numeric_dpi_only() {
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("lcc-render-dpi");
        let path = dir.join("page.png");
        let mut call = |dpi: Value| s.execute("print.render", &json!({"template": "2×2 Cells", "path": path.to_string_lossy(), "dpi": dpi}));
        for bad in [json!("high"), json!(true), json!([150]), json!({})] {
            let e = call(bad.clone()).unwrap_err().to_string();
            assert!(e.contains("dpi must be a number"), "{bad}: {e}");
        }
        for out_of_range in [json!(f64::MAX), json!(0), json!(-5)] {
            let e = call(out_of_range.clone()).unwrap_err().to_string();
            assert!(e.contains("positive number"), "{out_of_range}: out-of-range dpi is an error, not a clamp: {e}");
        }
        assert!(call(json!(30)).is_ok());
        assert!(call(Value::Null).is_ok(), "null is the default");
    }

    /// JPEG and PNG pages refuse a dpi above 2400 before any photo is rendered (the layout's own
    /// check comes only after the renders, with another message); 2400 itself is accepted. PDF
    /// pages clamp the dpi to 36–1200 instead, as the Print module's resolution does.
    #[test]
    fn print_render_dpi_limits_differ_by_format_and_are_pinned() {
        let mut s = Session::with_demo();
        let photo = s.catalog.photos().next().unwrap().id.0;
        let dir = lcc_testkit::TempDir::new("lcc-render-dpi-limits");
        // 30 pt is 1000 px at 2400 ppi; 100 pt is 50 px at 36 ppi and 1667 px at 1200
        let (small, large) = (square_doc(photo, 30.0), square_doc(photo, 100.0));
        let mut render = |name: &str, dpi: f64| {
            let path = dir.join(name);
            let doc = if name.ends_with(".pdf") { &large } else { &small };
            s.execute("print.render", &json!({"document": doc, "path": path.to_string_lossy(), "dpi": dpi})).map(|_| path)
        };
        for name in ["a.png", "a.jpg"] {
            for dpi in [2401.0, 2400.5, 1e6] {
                let e = render(name, dpi).unwrap_err().to_string();
                assert!(e.contains("at most 2400"), "{name} at {dpi}: {e}");
            }
            let path = render(name, 2400.0).unwrap_or_else(|e| panic!("{name} at 2400: {e}"));
            assert!(path.exists(), "{name}");
            assert!(render(name, 0.5).is_ok(), "{name}: a low dpi is a small page, not an error");
        }
        // PDF: 5000 is 1200 and 10 is 36 (the photos are placed at that many pixels), 36 and 1200 are themselves
        let width = |path: &std::path::Path| numbers_after(&pdf_text(path), "/Width ").into_iter().fold(0.0, f64::max);
        let (w36, w1200) = (width(&render("p36.pdf", 36.0).unwrap()), width(&render("p1200.pdf", 1200.0).unwrap()));
        assert!(w36 > 16.0 && w1200 > 20.0 * w36, "100 pt at 36 and 1200 ppi: {w36} and {w1200} px");
        assert_eq!(width(&render("p10.pdf", 10.0).unwrap()), w36, "below 36 ppi is 36");
        assert_eq!(width(&render("p5000.pdf", 5000.0).unwrap()), w1200, "above 1200 ppi is 1200");
        assert!(render("p0.pdf", 0.0).is_err() && render("pn.pdf", f64::MAX).is_err());
    }

    /// `print.render` has no print settings, so a PDF is always a Single Image page and
    /// `cropMarks` always applies: the page grows by the marks (unlike a package page in the
    /// Print module, which ignores the flag).
    #[test]
    fn print_render_pdf_crop_marks_enlarge_the_page_by_the_marks() {
        let mut s = Session::with_demo();
        let photo = s.catalog.photos().next().unwrap().id.0;
        let dir = lcc_testkit::TempDir::new("lcc-render-marks");
        let doc = square_doc(photo, 100.0);
        let mut media = |name: &str, marks: Option<bool>| {
            let path = dir.join(name);
            let mut p = json!({"document": doc, "path": path.to_string_lossy(), "dpi": 36});
            if let Some(m) = marks {
                p["cropMarks"] = json!(m);
            }
            s.execute("print.render", &p).unwrap();
            numbers_after(&pdf_text(&path), "/MediaBox [0 0 ").first().copied().unwrap()
        };
        assert_eq!(media("none.pdf", None), 100.0, "marks are off unless asked for");
        assert_eq!(media("off.pdf", Some(false)), 100.0);
        let with = media("on.pdf", Some(true));
        assert!(with > 100.0 + 2.0 * 18.0, "room for marks on both sides: {with}");
    }

    /// Every page file is checked against the originals before the first is written: a page
    /// numbered onto an original leaves no partial set behind.
    #[test]
    fn print_render_checks_every_page_file_before_writing_any() {
        use lcc_catalog::Source;
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(5).map(|p| p.id.0).collect();
        let dir = lcc_testkit::TempDir::new("lcc-render-pages");
        // an original that page 2 of `sheet.png` would be written over
        let original = dir.join("sheet-002.png");
        let photo =
            Photo::new(PhotoId(99_001), Source::File { path: original.to_string_lossy().to_string() }, "sheet-002.png", "PNG", 10, 10, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let path = dir.join("sheet.png");
        let call = |s: &mut Session, p: &std::path::Path| {
            s.execute("print.render", &json!({"template": "2×2 Cells", "ids": ids, "path": p.to_string_lossy(), "dpi": 30}))
        };
        let e = call(&mut s, &path).unwrap_err().to_string();
        assert!(e.contains("original"), "{e}");
        assert!(!dir.join("sheet-001.png").exists() && !original.exists(), "nothing was written");
        // the same five photos to a free name are two pages, numbered from 001
        let free = call(&mut s, &dir.join("free.png")).unwrap();
        assert_eq!(free["pages"].as_array().map(Vec::len), Some(2), "{free}");
        assert!(dir.join("free-001.png").exists() && dir.join("free-002.png").exists());
        // a PDF over an original is refused as well
        let pdf = dir.join("sheet-002.pdf");
        let photo =
            Photo::new(PhotoId(99_002), Source::File { path: pdf.to_string_lossy().to_string() }, "sheet-002.pdf", "PDF", 10, 10, "2026-01-01");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(photo) }).unwrap();
        let e = s.execute("print.render", &json!({"template": "2×2 Cells", "ids": ids, "path": pdf.to_string_lossy(), "dpi": 36})).unwrap_err();
        assert!(e.to_string().contains("original"), "{e}");
        assert!(!pdf.exists());
    }

    /// The first demo photo and its developed width and height, a landscape.
    fn demo_photo(s: &Session) -> (u64, f64, f64) {
        let p = s.catalog.photos().next().unwrap();
        let (w, h) = crate::export::developed_size(p);
        assert!(w > h, "these tests want a landscape photo");
        (p.id.0, w, h)
    }

    fn one_cell(photo: u64, w: f32, h: f32, change: impl FnOnce(&mut lcc_layout::PhotoCell)) -> Document {
        let mut doc = cell_of(w, h);
        let p = doc.pages[0].cells[0].as_photo_mut().unwrap();
        p.photo = Some(photo.to_string());
        p.fit = lcc_layout::Fit::Fill;
        change(p);
        doc
    }

    /// A photo that fills a cell of another shape is scaled to cover it, past the cell's longer side: it is rendered that
    /// large, so it is not enlarged on the page. A photo that fits inside its cell, and one whose shape is not known, are
    /// rendered for the cell.
    #[test]
    fn a_photo_that_fills_a_cell_of_another_shape_is_rendered_to_cover_it() {
        let s = Session::with_demo();
        let (id, w, h) = demo_photo(&s);
        let key = id.to_string();
        let side = |doc: &Document| photo_sizes(doc, 72.0, &photo_shapes(&s, doc))[&key].side;
        let covering = |points: f64| lcc_layout::render::cell_long_side(points * w / h, 1.0, 1.0);
        let square = one_cell(id, 1000.0, 1000.0, |_| {});
        assert_eq!(side(&square), covering(1000.0), "a square cell: the photo's short side covers it");
        assert_eq!(photo_sides(&square, 72.0)[&key], 1000, "shape unknown: the cell's");
        assert_eq!(side(&one_cell(id, 1000.0, 1000.0, |p| p.fit = lcc_layout::Fit::Fit)), 1000);
        assert_eq!(side(&one_cell(id, w as f32, h as f32, |_| {})), w.max(h) as usize, "a cell of the photo's shape");
        assert_eq!(side(&one_cell(id, 1000.0, 1000.0, |p| p.zoom = 2.0)), 2 * covering(1000.0));
        // turned to the cell, the photo covers a tall cell with less
        let tall = |turn: bool| side(&one_cell(id, 1000.0, 1500.0, |p| p.rotate_to_fit = turn));
        assert_eq!(tall(false), covering(1500.0));
        assert_eq!(tall(true), lcc_layout::render::cell_long_side(1500.0f64.max(1000.0 * w / h), 1.0, 1.0));
        assert!(tall(true) < tall(false));
    }

    /// The render a fill cell gets through the whole job is as large as it is drawn.
    #[test]
    fn a_fill_cells_render_and_the_memory_counted_for_it_match() {
        let mut s = Session::with_demo();
        let (id, w, h) = demo_photo(&s);
        let doc = one_cell(id, 100.0, 100.0, |_| {});
        let want = lcc_layout::render::cell_long_side(100.0 * w / h, 1.0, 1.0);
        assert!(want > 100);
        let prepared = prepare_jobs(&mut s, &doc, 72.0, JobOutput::Pdf, &roomy(), "t").unwrap();
        let photos = run_jobs(prepared).unwrap();
        let image = photos.image(&id.to_string(), 100).unwrap();
        assert_eq!(image.width.max(image.height), want);
        assert!(image.width.min(image.height) >= 100, "{}×{} covers the cell", image.width, image.height);

        // the need counts the larger render (at most the pixels it can have), for one in flight too
        let shapes = photo_shapes(&s, &doc);
        let pixels = photo_sizes(&doc, 72.0, &shapes)[&id.to_string()].pixels;
        assert!(pixels >= (image.width * image.height) as u64 && pixels < (want * want) as u64, "{pixels}");
        let need = |shapes: &Shapes| render_need(&doc, shapes, 72.0, OutputDepth::U8, JobOutput::Pdf);
        assert_eq!(need(&shapes) - need(&Shapes::new()), (pixels - 10_000) * (4 + 36));
        assert_eq!(render_transient(&doc, &shapes, 72.0, OutputDepth::U8), pixels * 36);

        // past what a render can be, it says so; fitted inside the cell it would not be
        let large = one_cell(id, 10_000.0, 10_000.0, |_| {});
        assert_eq!(below_resolution(&large, &photo_shapes(&s, &large), 72.0), 1);
        assert_eq!(below_resolution(&large, &Shapes::new(), 72.0), 0);
    }

    #[test]
    fn creation_ids_are_a_list_of_photos_in_the_library_or_nothing_changes() {
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
        let saved = s.execute("creation.save", &json!({"kind": "web", "name": "Site", "ids": [ids[0], ids[1], 999_999_999u64]})).unwrap();
        assert_eq!(saved["missingPhotos"], 1);
        let id = saved["id"].as_u64().unwrap();
        let held = |s: &Session| s.catalog.album(AlbumId(id)).unwrap().photos.clone();
        assert_eq!(held(&s).len(), 2);
        for bad in [json!("1"), json!(1), json!({}), json!([ids[0], "2"]), json!([-1]), json!([1.5])] {
            for (command, params) in [
                ("creation.save", json!({"kind": "web", "name": "Other", "ids": bad})),
                ("creation.update", json!({"id": id, "settings": {"a": 1}, "ids": bad})),
            ] {
                assert!(s.execute(command, &params).is_err(), "{command} {bad}");
            }
        }
        // a list of photos that have all left the library would empty the collection
        assert!(s.execute("creation.update", &json!({"id": id, "settings": {"a": 1}, "ids": [999_999_999u64]})).is_err());
        assert_eq!(creations_of(&s, None).len(), 1);
        assert_eq!(held(&s).len(), 2, "a refused update changed nothing");
        let updated = s.execute("creation.update", &json!({"id": id, "settings": {}, "ids": [ids[1], 999_999_999u64]})).unwrap();
        assert_eq!(updated["missingPhotos"], 1);
        assert_eq!(held(&s), vec![PhotoId(ids[1])]);
        // an empty list empties it, as asked
        let emptied = s.execute("creation.update", &json!({"id": id, "settings": {}, "ids": []})).unwrap();
        assert!(emptied.get("missingPhotos").is_none() && held(&s).is_empty());
        // a new creation replaces nothing: it is saved (a saved slideshow whose photos are all gone still moves over)
        let new = s.execute("creation.save", &json!({"kind": "slideshow", "name": "Old", "settings": {}, "ids": [999_999_999u64]})).unwrap();
        assert_eq!(new["missingPhotos"], 1);
    }

    #[test]
    fn a_creations_kind_is_never_assumed() {
        for kind in KINDS {
            assert_eq!(kind_of(kind_name(kind)), Some(kind));
            assert_eq!(serde_json::to_value(kind).unwrap(), kind_name(kind), "the stored layout's name is the catalog's");
        }
        let mut s = Session::with_demo();
        let ids: Vec<u64> = s.catalog.photos().take(2).map(|p| p.id.0).collect();
        for kind in [json!(5), json!("poster"), json!(["print"])] {
            for command in ["creation.save", "creation.list", "layout.templates"] {
                let e = s.execute(command, &json!({"kind": kind, "name": "x", "template": "Triptych", "ids": ids})).unwrap_err().to_string();
                assert!(e.contains("unknown kind"), "{command} {kind}: {e}");
            }
        }
        let e = s.execute("creation.save", &json!({"name": "x", "ids": ids})).unwrap_err().to_string();
        assert!(e.contains("missing kind"), "{e}");
        let templated = s.execute("creation.save", &json!({"name": "From template", "template": "Triptych", "ids": ids})).unwrap();
        assert_eq!(templated["kind"], "print");
        let doc = lcc_book::layoutdoc::to_layout(&lcc_book::Book::default());
        let doc: Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();
        assert_eq!(s.execute("creation.save", &json!({"name": "A book", "document": doc})).unwrap()["kind"], "book");
        let all = s.execute("layout.templates", &json!({})).unwrap();
        let prints = s.execute("layout.templates", &json!({"kind": "print"})).unwrap();
        let count = |v: &Value| v["templates"].as_array().map_or(0, Vec::len);
        assert!(count(&prints) > 0 && count(&prints) < count(&all), "{} of {}", count(&prints), count(&all));
    }

    /// A slideshow or web creation is its settings: a document that brings none does not erase them.
    #[test]
    fn a_document_without_settings_does_not_erase_a_creations_settings() {
        let mut s = Session::with_demo();
        let saved = s.execute("creation.save", &json!({"kind": "slideshow", "name": "Trip", "settings": {"seconds": 3}})).unwrap();
        let id = saved["id"].as_u64().unwrap();
        let empty = Document::new(CreationKind::Slideshow, Page::new(Size { w: 960.0, h: 540.0 }));
        let mut paged = empty.clone();
        paged.pages.push(lcc_layout::PageLayout::default());
        for doc in [empty, paged] {
            let doc: Value = serde_json::from_str(&doc.to_json().unwrap()).unwrap();
            for (command, params) in [
                ("creation.update", json!({"id": id, "document": doc})),
                ("creation.save", json!({"kind": "slideshow", "name": "Two", "document": doc})),
            ] {
                let e = s.execute(command, &params).unwrap_err().to_string();
                assert!(e.contains("no settings"), "{command}: {e}");
            }
        }
        assert_eq!(creations_of(&s, None).len(), 1);
        assert_eq!(creations_of(&s, None)[0].settings, json!({"seconds": 3, "textCodes": 2}));
    }

    #[test]
    fn a_damaged_or_foreign_creation_is_refused_and_listed_as_it_can_be() {
        let mut s = Session::with_demo();
        let saved = s.execute("creation.save", &json!({"kind": "web", "name": "Site", "settings": {"a": 1}})).unwrap();
        let id = saved["id"].as_u64().unwrap();
        let store = |s: &mut Session, kind: &str, document: &str| {
            let creation = Some(Creation { kind: kind.into(), document: document.into() });
            s.commit("test", Op::SetAlbumCreation { id: AlbumId(id), creation }).unwrap();
        };
        // an update is for the kind the creation is
        let print = serde_json::from_str::<Value>(&square(1, 1.0).to_json().unwrap()).unwrap();
        assert!(s.execute("creation.update", &json!({"id": id, "document": print})).is_err());
        store(&mut s, "web", "{ not json");
        let e = s.execute("creation.get", &json!({"id": id})).unwrap_err().to_string();
        assert!(e.contains("damaged"), "{e}");
        assert_eq!(creations_of(&s, None)[0].settings, Value::Null);
        // (the catalog takes no kind it does not know, so a creation never carries one)
        assert!(
            s.commit("test", Op::SetAlbumCreation { id: AlbumId(id), creation: Some(Creation { kind: "hologram".into(), document: "{}".into() }) })
                .is_err()
        );
        // a plain album is no creation
        let album = s.catalog.alloc_album_id();
        s.commit("test", Op::AddAlbum { album: Album::new(album, "Plain") }).unwrap();
        for (command, params) in [("creation.get", json!({"id": album.0})), ("creation.update", json!({"id": album.0, "settings": {}}))] {
            let e = s.execute(command, &params).unwrap_err().to_string();
            assert!(e.contains("not a saved creation"), "{command}: {e}");
        }
    }

    #[test]
    fn a_page_file_is_told_by_its_extension_or_refused() {
        for (path, want) in [
            ("a.pdf", PageFile::Pdf),
            ("a.PDF", PageFile::Pdf),
            ("a.png", PageFile::Png),
            ("a.jpg", PageFile::Jpeg),
            ("a.JPEG", PageFile::Jpeg),
            ("a.jpe", PageFile::Jpeg),
            ("a", PageFile::Jpeg),
            ("a.", PageFile::Jpeg),
            ("v1.2/page", PageFile::Jpeg),
            ("v1.2\\page", PageFile::Jpeg),
        ] {
            assert_eq!(page_file(path), Ok(want), "{path}");
        }
        for path in ["a.tif", "a.tiff", "a.webp", "a.pdf.bak", "a.jp2"] {
            assert!(page_file(path).is_err(), "{path}");
        }
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("cf-page-ext");
        let path = dir.join("page.tif");
        let e = s.execute("print.render", &json!({"template": "2×2 Cells", "path": path.to_string_lossy()})).unwrap_err().to_string();
        assert!(e.contains(".tif"), "{e}");
        assert!(!path.exists());
    }

    #[test]
    fn yes_or_no_parameters_take_no_other_value() {
        let mut s = Session::with_demo();
        let dir = lcc_testkit::TempDir::new("cf-flags");
        let path = dir.join("page.png").to_string_lossy().into_owned();
        for key in ["bleed", "guides", "cropMarks"] {
            for bad in [json!("true"), json!(1), json!([])] {
                let mut params = json!({"template": "2×2 Cells", "path": path, "dpi": 30});
                params[key] = bad.clone();
                let e = s.execute("print.render", &params).unwrap_err().to_string();
                assert!(e.contains(key) && e.contains("true or false"), "{key} {bad}: {e}");
            }
        }
        let e = s.execute("creation.save", &json!({"name": "x", "template": "Triptych", "repeatOne": "yes"})).unwrap_err().to_string();
        assert!(e.contains("repeatOne"), "{e}");
        assert!(s.execute("print.render", &json!({"template": "2×2 Cells", "path": path, "dpi": 30, "bleed": null, "guides": false})).is_ok());
    }

    /// A photo whose file cannot be read is named, not only its error.
    #[test]
    fn a_render_that_fails_names_the_photo() {
        let dir = lcc_testkit::TempDir::new("cf-render-names");
        let file = dir.join("one.png");
        crate::tests_xmp::write_png(&file, 1);
        let mut s = Session::with_demo();
        let before: std::collections::HashSet<u64> = s.catalog.photos().map(|p| p.id.0).collect();
        s.execute("library.import", &json!({"paths": [file.to_string_lossy()]})).unwrap();
        let id = s.catalog.photos().map(|p| p.id.0).find(|i| !before.contains(i)).unwrap();
        std::fs::write(&file, b"not a picture any more").unwrap();
        let out = dir.join("page.jpg");
        let e = s.execute("print.render", &json!({"document": square_doc(id, 72.0), "path": out.to_string_lossy()})).unwrap_err().to_string();
        assert!(e.contains("one.png") && !e.contains(&format!("photo {id}")), "{e}");
        assert!(!out.exists());
    }

    /// A spot too large for memory is reported with the photo's file name, which a person can look for.
    #[test]
    fn a_print_names_the_photo_whose_spot_is_too_large() {
        let mut s = Session::with_demo();
        let id = s.visible_cloned()[0];
        let mut d = (*s.develop_of(id).expect("develop")).clone();
        d.spots = vec![lcc_develop::Spot {
            points: vec![lcc_geom::Point::new(0.43, 0.57)],
            size: 0.05,
            source_offset: Some(lcc_geom::Point::new(0.2, 0.0)),
            ..Default::default()
        }];
        s.set_develop(id, d, "Heal").expect("set");
        let name = s.catalog.photo(id).expect("photo").file_name.clone();
        let dir = lcc_testkit::TempDir::new("print-spot-names");
        let out = dir.join("page.jpg");
        lcc_pipeline::spot_memory::hold_notices_for_test();
        lcc_pipeline::spot_memory::limit_for_test(Some(1));
        let refused = s.execute("print.render", &json!({"document": square_doc(id.0, 72.0), "path": out.to_string_lossy()}));
        lcc_pipeline::spot_memory::limit_for_test(None);
        let e = refused.expect_err("the spot can't be healed").to_string();
        assert!(e.contains(&format!("{name}: ")) && e.contains("healing or fill spot"), "{e}");
        assert!(!e.contains(&format!("photo {}", id.0)), "{e}");
        assert!(!out.exists());
    }

    /// A job takes as many distinct photos as the print job's limit, not one more.
    #[test]
    fn a_job_takes_at_most_the_photo_limit() {
        let mut s = Session::with_demo();
        let mut refusal = |n: usize| {
            let mut doc = Document::new(CreationKind::Print, Page::new(Size { w: 72.0, h: 72.0 }));
            let cells = (0..n)
                .map(|i| {
                    let mut c = lcc_layout::Cell::photo(lcc_layout::Rect::new(0.0, 0.0, 1.0, 1.0));
                    if let Some(p) = c.as_photo_mut() {
                        p.photo = Some((1_000_000 + i).to_string());
                    }
                    c
                })
                .collect();
            doc.pages.push(lcc_layout::PageLayout { cells, guides: Vec::new() });
            match prepare_jobs(&mut s, &doc, 72.0, JobOutput::Pdf, &roomy(), "t") {
                Ok(_) => panic!("{n} photos that are not there rendered"),
                Err(e) => e.into_message("t", "t"),
            }
        };
        // at the limit the count is accepted: it is the first missing photo that stops the job
        assert!(refusal(MAX_PHOTOS).starts_with("no photo "));
        assert!(refusal(MAX_PHOTOS + 1).contains(&format!("at most {MAX_PHOTOS} photos")));
    }

    #[test]
    fn print_sharpening_and_media_pick_the_export_sharpening() {
        use crate::export::{SharpenAmount, SharpenFor};
        use lcc_print::{PrintMedia, PrintSharpening};
        let finish = |sharpening, media| PrintFinish { sharpening, media, color: Default::default() };
        for (media, target) in [(PrintMedia::Glossy, SharpenFor::Glossy), (PrintMedia::Matte, SharpenFor::Matte)] {
            for (sharpening, amount) in [
                (PrintSharpening::Low, SharpenAmount::Low),
                (PrintSharpening::Standard, SharpenAmount::Standard),
                (PrintSharpening::High, SharpenAmount::High),
            ] {
                assert_eq!(finish(sharpening, media).amount(), Some((target, amount)));
            }
            assert_eq!(finish(PrintSharpening::Off, media).amount(), None);
        }
    }

    /// The layout `book.render` draws from puts photos where the book's own pages do: into the bleed, with no grey slot
    /// for an empty cell, and it says what it leaves out.
    #[test]
    fn book_render_places_photos_as_the_book_does_and_says_what_it_leaves_out() {
        let mut s = Session::with_demo();
        let photo = s.catalog.photos().next().unwrap().id.0.to_string();
        let mut book = lcc_book::Book::default();
        book.settings.cover = lcc_book::CoverType::None;
        book.settings.size = lcc_book::BookSize::SmallSquare;
        book.settings.bleed = 9.0;
        let mut page = lcc_book::templates::page("1-full").unwrap();
        if let lcc_book::CellContent::Photo { photo: p, fill, text, .. } = &mut page.cells[0].content {
            *p = Some(photo);
            *fill = true;
            *text = Some(lcc_book::PhotoText { text: "A caption".into(), ..Default::default() });
        }
        // and an empty slot, over the middle of the page
        page.cells.push(lcc_book::BookCell::photo(lcc_book::NRect::new(0.4, 0.4, 0.2, 0.2)));
        book.pages.push(page);
        let doc: Value = serde_json::from_str(&lcc_book::layoutdoc::to_layout(&book).to_json().unwrap()).unwrap();
        let dir = lcc_testkit::TempDir::new("cf-book-render");
        let path = dir.join("page.png");
        let dpi = 72.0;
        let r = s.execute("book.render", &json!({"document": doc, "path": path.to_string_lossy(), "dpi": dpi, "bleed": true})).unwrap();
        let warnings = r["warnings"].to_string();
        assert!(warnings.contains("1 photo caption(s)") && warnings.contains("book.export"), "{warnings}");
        // the file read back as 8-bit sRGB
        let file = lcc_codecs::decode(&std::fs::read(&path).unwrap(), Default::default()).unwrap().image;
        let srgb = |l: f32| {
            let v = if l <= 0.003_130_8 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
            (v.clamp(0.0, 1.0) * 255.0).round() as u8
        };
        let drawn: Vec<[u8; 3]> = file.data.iter().map(|p| p.map(srgb)).collect();

        let mut plain = book.clone();
        plain.pages[0].cells.pop();
        let prepared = prepare_jobs(&mut s, &lcc_book::layoutdoc::to_layout(&plain), dpi, JobOutput::Raster { bleed: true }, &roomy(), "t").unwrap();
        let photos = run_jobs(prepared).unwrap();
        let mut engine = lcc_text::TextEngine::new();
        let opt = lcc_book::render::Options { dpi, bleed: true, text: false, ..Default::default() };
        let own = lcc_book::render::render_page(&plain, lcc_book::PageRef::Page(0), &photos, &mut engine, &opt).unwrap().image;
        assert_eq!((file.width, file.height), (own.width, own.height));
        let diff: u64 = drawn.iter().zip(&own.data).map(|(a, b)| (0..3).map(|k| u64::from(a[k].abs_diff(b[k]))).sum::<u64>()).sum();
        let mean = diff as f64 / (3.0 * own.data.len() as f64);
        assert!(mean < 2.0, "mean difference {mean:.2} of 255");
        // the corner is in the bleed: the photo, not the page's white
        assert_ne!(drawn[2 * file.width + 2], [255, 255, 255]);
    }
}
