//! Print output: layout pages to PDF (photos as JPEG images, shaped vector text with embedded
//! subset fonts, graphics, crop marks) and to JPEG files (one raster per page).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use lcc_codecs::encode::{ChromaSubsampling, EncodeImage, EncodeMeta, Samples, encode_jpeg};
use lcc_layout::render::{PhotoSource, RenderOptions, cell_long_side, photo_placement, render_page, rotate_to_fit_adds_turn};
use lcc_layout::tokens::PhotoInfo;
use lcc_layout::{CellKind, Color, Document, Shape};
use lcc_pdf::{ColorSpace, Image, Paint, Path, Rect as PRect, Stroke as PStroke};
use lcc_raster::Rgba8;

use crate::color::{ColorJob, profile_channels};
use crate::text::ShapedText;
use crate::{PrintColor, PrintError, PrintSettings, Result};

/// Crop marks: gap between the trim edge and the mark, mark length, line width (points).
pub const MARK_OFFSET: f64 = 9.0;
pub const MARK_LENGTH: f64 = 18.0;
pub const MARK_WIDTH: f64 = 0.5;

pub use lcc_layout::render::MAX_PHOTO_PX;

/// Extra PDF options.
#[derive(Clone, Debug, Default)]
pub struct PdfOptions {
    pub metadata: lcc_pdf::Metadata,
    /// The printer/paper profile written as the document's OutputIntent.
    pub output_intent: Option<lcc_pdf::OutputIntent>,
    /// The ICC profile the photos are encoded in (the printer profile after
    /// [`crate::color::ColorJob`]); `None` = sRGB (untagged DeviceRGB).
    pub photo_profile: Option<Arc<Vec<u8>>>,
    /// The `{Page}` and `{Pages}` of each page, in page order, where they are not simply the page's place in the
    /// document (a book's covers are page 0 and only its interior pages count). Empty, or a page past its end:
    /// every page counts, from 1.
    pub page_counts: Vec<(usize, usize)>,
}

/// Called before each page (0-based) with the page count; return `false` to cancel.
pub use lcc_layout::render::Progress;

/// A finished output and anything that went wrong on the way (missing photos are drawn as grey
/// slots and reported here).
#[derive(Clone, Debug, Default)]
pub struct Output {
    pub files: Vec<Vec<u8>>,
    pub pages: usize,
    pub warnings: Vec<String>,
}

fn paint(c: Color) -> Paint {
    Paint::Rgb(f32::from(c[0]) / 255.0, f32::from(c[1]) / 255.0, f32::from(c[2]) / 255.0)
}

/// How opaque `c` is, as the raster blends it.
fn opacity(c: Color) -> f32 {
    f32::from(c[3]) / 255.0
}

/// The least JPEG quality of a photo inside a PDF, whatever the job's: it may be encoded again by the printer.
const PDF_PHOTO_QUALITY: u8 = 80;

fn prect(r: &lcc_layout::Rect, dx: f64, dy: f64) -> PRect {
    PRect::new(f64::from(r.x) + dx, f64::from(r.y) + dy, f64::from(r.w), f64::from(r.h))
}

/// RGB samples of `img` composited over white.
pub(crate) fn rgb_over_white(img: &Rgba8) -> Vec<u8> {
    let mut out = Vec::with_capacity(img.data.len().saturating_mul(3));
    for p in &img.data {
        let a = u32::from(p[3]);
        for c in &p[..3] {
            out.push(((u32::from(*c) * a + 255 * (255 - a) + 127) / 255) as u8);
        }
    }
    out
}

/// JPEG bytes of `img` (alpha composited over white).
pub fn jpeg(img: &Rgba8, quality: u8, ppi: Option<u16>) -> Result<Vec<u8>> {
    jpeg_icc(img, quality, ppi, None)
}

/// [`jpeg`] with an embedded ICC profile. A grey profile gives a one-channel JPEG.
pub fn jpeg_icc(img: &Rgba8, quality: u8, ppi: Option<u16>, icc: Option<&[u8]>) -> Result<Vec<u8>> {
    encode(img, quality, &EncodeMeta { ppi, icc, ..Default::default() }, icc.map_or(3, profile_channels))
}

/// JPEG bytes of `img` with `channels` (1 or 3) channels.
fn encode(img: &Rgba8, quality: u8, meta: &EncodeMeta, channels: u8) -> Result<Vec<u8>> {
    let mut samples = rgb_over_white(img);
    if channels == 1 {
        samples = samples.as_chunks::<3>().0.iter().map(|p| grey(p.map(u32::from)) as u8).collect();
    }
    let (w, h) = (u32::try_from(img.width).unwrap_or(u32::MAX), u32::try_from(img.height).unwrap_or(u32::MAX));
    encode_jpeg(&EncodeImage::new(w, h, channels, Samples::U8(&samples)), quality.clamp(1, 100), ChromaSubsampling::S444, meta)
        .map_err(|e| PrintError::Output(e.to_string()))
}

/// The luma of 8- or 16-bit RGB. Equal channels, as the printer transform gives for a grey profile,
/// come back unchanged; coloured page text and graphics get their lightness.
fn grey([r, g, b]: [u32; 3]) -> u32 {
    (77 * r + 150 * g + 29 * b) >> 8
}

/// Stops an output whose photo source lost something ([`PhotoSource::failure`]).
pub(crate) fn source_ok(photos: &dyn PhotoSource) -> Result<()> {
    match photos.failure() {
        Some(why) => Err(PrintError::Output(why)),
        None => Ok(()),
    }
}

/// Writes `doc` as a PDF. Photos are requested at `settings.job.dpi`.
pub fn to_pdf(
    doc: &Document,
    settings: &PrintSettings,
    photos: &dyn PhotoSource,
    text: &ShapedText,
    opt: &PdfOptions,
    progress: Progress,
) -> Result<Output> {
    doc.validate()?;
    let dpi = f64::from(settings.job.dpi.clamp(crate::job::MIN_DPI, crate::job::MAX_DPI));
    let page = &doc.page;
    let bleed = f64::from(page.bleed.max(0.0));
    // marks start outside the bleed, so the page grows with it to keep them on the paper
    let crop_marks = settings.page_crop_marks();
    let pad = if crop_marks { MARK_OFFSET.max(bleed) + MARK_LENGTH + 4.0 } else { 0.0 };
    let margin = pad.max(bleed);
    let (pw, ph) = (f64::from(page.size.w) + 2.0 * margin, f64::from(page.size.h) + 2.0 * margin);
    let mut pdf = lcc_pdf::Document::new();
    pdf.metadata = opt.metadata.clone();
    pdf.output_intent = opt.output_intent.clone();
    let mut warnings: Vec<String> = settings.caption_warning(doc).into_iter().collect();
    let mut images: HashMap<(String, usize, u8), (lcc_pdf::ImageId, usize, usize)> = HashMap::new();
    let mut deep_sizes: HashMap<String, Option<usize>> = HashMap::new();
    let mut shallow: HashSet<String> = HashSet::new();
    // photos already converted into the printer profile are tagged with it
    let cs = opt.photo_profile.clone().map_or(ColorSpace::Rgb, |profile| {
        let components = profile_channels(&profile);
        ColorSpace::Icc { profile, components }
    });
    let converted = opt.photo_profile.as_deref().map(|icc| in_printer_space(doc, icc, &settings.job.color)).transpose()?;
    let doc = converted.as_ref().unwrap_or(doc);
    let page = &doc.page;
    let n = doc.pages.len();
    for (pi, layout) in doc.pages.iter().enumerate() {
        if !progress(pi, n) {
            return Err(PrintError::Cancelled);
        }
        let mut out = lcc_pdf::Page::new(pw, ph);
        let trim = PRect::new(margin, margin, f64::from(page.size.w), f64::from(page.size.h));
        out.trim = Some(trim);
        if bleed > 0.0 {
            out.bleed = Some(trim.inset(-bleed));
        }
        let bg = if bleed > 0.0 { trim.inset(-bleed) } else { trim };
        if page.background != lcc_layout::WHITE {
            out.fill_alpha(Path::rect(bg), paint(page.background), opacity(page.background));
        }
        let (num, total) = opt.page_counts.get(pi).copied().unwrap_or((pi + 1, n));
        let infos = lcc_layout::tokens::page_infos(layout, &|id| photos.info(id), num, total);
        for (ci, cell) in layout.cells.iter().enumerate() {
            let r = prect(&cell.rect, margin, margin);
            match &cell.kind {
                CellKind::Photo(p) => {
                    let Some(id) = p.photo.as_deref() else {
                        out.fill(Path::rect(r), Paint::Gray(0.8));
                        continue;
                    };
                    let long = cell_long_side(r.w.max(r.h), p.zoom, dpi / 72.0);
                    let mut turns = p.rotate % 4;
                    let long = if settings.job.color.bit16 { deep_long(photos, id, long, &mut deep_sizes) } else { long };
                    let key = (id.to_string(), long, turns);
                    let found = match images.get(&key) {
                        Some(v) => Some(*v),
                        None => match add_photo(&mut pdf, photos, id, long, turns, settings, &cs, &mut shallow)? {
                            Ok(v) => {
                                images.insert(key, v);
                                Some(v)
                            }
                            Err(w) => {
                                warnings.push(format!("photo {id}: {w}"));
                                None
                            }
                        },
                    };
                    let Some((iid, mut iw, mut ih)) = found else {
                        out.fill(Path::rect(r), Paint::Gray(0.8));
                        continue;
                    };
                    // rotate to fit: a quarter turn more when orientations disagree
                    let mut iid = iid;
                    if rotate_to_fit_adds_turn(p.rotate_to_fit, iw, ih, r.w, r.h) {
                        turns = (turns + 1) % 4;
                        let k2 = (id.to_string(), long, turns);
                        if let Some(v) = images.get(&k2) {
                            (iid, iw, ih) = *v;
                        } else {
                            match add_photo(&mut pdf, photos, id, long, turns, settings, &cs, &mut shallow)? {
                                Ok(v) => {
                                    (iid, iw, ih) = v;
                                    images.insert(k2, v);
                                }
                                Err(w) => warnings.push(format!("photo {id}: not turned to fit: {w}")),
                            }
                        }
                    }
                    let cell_pt = lcc_layout::Rect::new(r.x as f32, r.y as f32, r.w as f32, r.h as f32);
                    let (s, ox, oy) = photo_placement(cell_pt, iw as f32, ih as f32, p);
                    if !(s.is_finite() && s > 0.0) {
                        warnings.push(format!("page {} cell {ci}: photo {id} has no room", pi + 1));
                        continue;
                    }
                    let shown = PRect::new(f64::from(ox), f64::from(oy), iw as f64 * f64::from(s), ih as f64 * f64::from(s));
                    out.save();
                    out.clip(Path::rect(r));
                    out.image(iid, shown);
                    out.restore();
                    if let Some(st) = p.stroke.filter(|s| s.width > 0.0 && s.width.is_finite()) {
                        let x0 = r.x.max(shown.x);
                        let y0 = r.y.max(shown.y);
                        let x1 = (r.x + r.w).min(shown.x + shown.w);
                        let y1 = (r.y + r.h).min(shown.y + shown.h);
                        let w = f64::from(st.width);
                        if x1 - x0 > w && y1 - y0 > w {
                            let path = Path::rect(PRect::new(x0, y0, x1 - x0, y1 - y0).inset(w / 2.0));
                            out.stroke_alpha(path, PStroke::solid(paint(st.color), w), opacity(st.color));
                        }
                    }
                }
                CellKind::Graphic(g) => {
                    let path = |r: PRect| match g.shape {
                        Shape::Rect => Path::rect(r),
                        Shape::Ellipse => Path::ellipse(r),
                    };
                    if let Some(f) = g.fill {
                        out.fill_alpha(path(r), paint(f), opacity(f));
                    }
                    if let Some(st) = g.stroke.filter(|s| s.width > 0.0 && s.width.is_finite()) {
                        let w = f64::from(st.width);
                        out.stroke_alpha(path(r.inset(w / 2.0)), PStroke::solid(paint(st.color), w), opacity(st.color));
                    }
                }
                CellKind::Text(t) => {
                    let s = lcc_layout::tokens::text_of(t, &infos, num, total, doc.text_codes);
                    if s.is_empty() || cell.rect.w <= 0.0 || cell.rect.h <= 0.0 {
                        continue;
                    }
                    let l = text.layout_pt(&s, &t.style, cell.rect.w, cell.rect.h);
                    if l.glyphs.is_empty() && !s.trim().is_empty() {
                        warnings.push(format!("page {} cell {ci}: no glyphs for text", pi + 1));
                    }
                    out.text(&l, &s, (r.x, r.y), 1.0);
                }
            }
        }
        if crop_marks {
            out.crop_marks(trim, MARK_OFFSET.max(bleed), MARK_LENGTH, MARK_WIDTH);
        }
        source_ok(photos)?;
        pdf.push_page(out).map_err(|e| PrintError::Output(e.to_string()))?;
    }
    if !shallow.is_empty() {
        warnings.push(format!("{} of the photos had no 16-bit render and are 8-bit", shallow.len()));
    }
    let bytes = pdf.to_bytes().map_err(|e| PrintError::Output(e.to_string()))?;
    Ok(Output { files: vec![bytes], pages: n, warnings })
}

/// A photo turned `turns` quarter turns, added to `pdf`: 16-bit samples when the job asks for them
/// and `photos` has them, else JPEG (the photo is then noted in `shallow`). The inner error is a warning (the photo
/// is drawn as a slot).
#[allow(clippy::too_many_arguments)]
fn add_photo(
    pdf: &mut lcc_pdf::Document,
    photos: &dyn PhotoSource,
    id: &str,
    long: usize,
    turns: u8,
    settings: &PrintSettings,
    cs: &ColorSpace,
    shallow: &mut HashSet<String>,
) -> Result<std::result::Result<(lcc_pdf::ImageId, usize, usize), String>> {
    if settings.job.color.bit16
        && let Some(deep) = photos.image16(id).filter(lcc_layout::render::Rgb16::is_valid)
    {
        let d = downscale16(&deep, long).rotated(turns);
        let (w, h) = (u32::try_from(d.width).unwrap_or(u32::MAX), u32::try_from(d.height).unwrap_or(u32::MAX));
        let greys: Vec<u16>;
        let samples = if cs.components() == 1 {
            greys = d.data.as_chunks::<3>().0.iter().map(|p| grey(p.map(u32::from)) as u16).collect();
            &greys
        } else {
            &d.data
        };
        let iid = pdf.add_image(Image::samples16(w, h, cs.clone(), samples)).map_err(|e| PrintError::Output(e.to_string()))?;
        return Ok(Ok((iid, d.width, d.height)));
    }
    let img = match photos.image(id, long) {
        Ok(img) if img.width > 0 && img.height > 0 && img.data.len() == img.width.saturating_mul(img.height) => img,
        Ok(_) => return Ok(Err("empty image".into())),
        Err(e) => return Ok(Err(e)),
    };
    if settings.job.color.bit16 {
        shallow.insert(id.to_string());
    }
    let img = lcc_layout::render::turned(img, turns);
    let channels = if cs.components() == 1 { 1 } else { 3 };
    let bytes = encode(&img, settings.job.jpeg_quality.max(PDF_PHOTO_QUALITY), &EncodeMeta::default(), channels)?;
    let iid = pdf.add_image(Image::jpeg(Arc::new(bytes), cs.clone())).map_err(|e| PrintError::Output(e.to_string()))?;
    Ok(Ok((iid, img.width, img.height)))
}

/// The size key for a 16-bit photo: the source is never upscaled, so every request at or above
/// its native size maps to one key (and one embedded image).
fn deep_long(photos: &dyn PhotoSource, id: &str, long: usize, cache: &mut HashMap<String, Option<usize>>) -> usize {
    let native = *cache.entry(id.to_string()).or_insert_with(|| photos.image16_size(id).map(|(w, h)| w.max(h)));
    native.map_or(long, |n| long.min(n))
}

/// `d` box-filtered down so its longest side is at most `long` (capped at [`MAX_PHOTO_PX`]);
/// unchanged when already small enough.
pub(crate) fn downscale16(d: &lcc_layout::render::Rgb16, long: usize) -> lcc_layout::render::Rgb16 {
    let long = long.clamp(1, MAX_PHOTO_PX);
    let side = d.width.max(d.height);
    if side <= long {
        return d.clone();
    }
    let k = long as f64 / side as f64;
    let w = ((d.width as f64 * k).round() as usize).max(1);
    let h = ((d.height as f64 * k).round() as usize).max(1);
    let mut data = Vec::with_capacity(w * h * 3);
    for y in 0..h {
        let y0 = y * d.height / h;
        let y1 = ((y + 1) * d.height / h).max(y0 + 1);
        for x in 0..w {
            let x0 = x * d.width / w;
            let x1 = ((x + 1) * d.width / w).max(x0 + 1);
            let mut sum = [0u64; 3];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let i = (sy * d.width + sx) * 3;
                    for (c, s) in sum.iter_mut().enumerate() {
                        *s += u64::from(d.data[i + c]);
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u64;
            data.extend(sum.iter().map(|s| ((s + n / 2) / n) as u16));
        }
    }
    lcc_layout::render::Rgb16 { width: w, height: h, data }
}

/// Renders every page of `doc` to a JPEG at `settings.job.dpi`.
pub fn to_jpeg(doc: &Document, settings: &PrintSettings, photos: &dyn PhotoSource, text: &ShapedText, progress: Progress) -> Result<Output> {
    to_jpeg_icc(doc, settings, photos, text, None, progress)
}

/// `doc` with what is drawn around the photos converted as they were: the whole page is read as being in the
/// printer profile (a tagged JPEG page, a PDF's output intent, a spooler's bitmap).
pub(crate) fn in_printer_space(doc: &Document, icc: &[u8], color: &PrintColor) -> Result<Document> {
    let convert = ColorJob::new(&PrintColor { adjust: false, ..color.clone() }, Some(icc.to_vec()))?;
    let to = |c: &mut Color| {
        let mut one = Rgba8::filled(1, 1, *c);
        convert.apply8(&mut one);
        if let Some(out) = one.data.first() {
            *c = *out;
        }
    };
    let mut doc = doc.clone();
    to(&mut doc.page.background);
    for cell in doc.pages.iter_mut().flat_map(|p| &mut p.cells) {
        match &mut cell.kind {
            CellKind::Photo(p) => p.stroke.iter_mut().for_each(|s| to(&mut s.color)),
            CellKind::Graphic(g) => {
                g.fill.iter_mut().for_each(to);
                g.stroke.iter_mut().for_each(|s| to(&mut s.color));
            }
            CellKind::Text(t) => to(&mut t.style.color),
        }
    }
    Ok(doc)
}

/// [`to_jpeg`] with `icc` (the profile the photos were converted into) embedded in every page.
/// JPEG holds 8 bits: a 16-bit job prints 8-bit pages and says so.
pub fn to_jpeg_icc(
    doc: &Document,
    settings: &PrintSettings,
    photos: &dyn PhotoSource,
    text: &ShapedText,
    icc: Option<&[u8]>,
    progress: Progress,
) -> Result<Output> {
    doc.validate()?;
    let converted = icc.map(|icc| in_printer_space(doc, icc, &settings.job.color)).transpose()?;
    let doc = converted.as_ref().unwrap_or(doc);
    let n = doc.pages.len();
    let mut out = Output { pages: n, ..Output::default() };
    out.warnings.extend(settings.caption_warning(doc));
    if settings.job.color.bit16 {
        out.warnings.push("JPEG output is 8-bit; 16-bit output needs PDF".into());
    }
    if settings.page_crop_marks() {
        out.warnings.push("crop marks are drawn in PDF files only".into());
    }
    let ppi = settings.job.dpi.round().clamp(1.0, 65_535.0) as u16;
    for (i, p) in doc.pages.iter().enumerate() {
        if !progress(i, n) {
            return Err(PrintError::Cancelled);
        }
        let opt =
            RenderOptions { dpi: settings.job.dpi, include_bleed: false, show_guides: false, page: i + 1, pages: n, text_codes: doc.text_codes };
        let r = render_page(&doc.page, p, photos, text, &opt)?;
        source_ok(photos)?;
        out.warnings.extend(r.warnings.into_iter().map(|w| format!("page {}: {w}", i + 1)));
        out.files.push(jpeg_icc(&r.image, settings.job.jpeg_quality, Some(ppi), icc)?);
    }
    Ok(out)
}

/// A photo source over images already rendered (e.g. by the engine on a worker thread).
#[derive(Default)]
pub struct MapSource {
    pub images: HashMap<String, Rgba8>,
    pub infos: HashMap<String, PhotoInfo>,
}

impl PhotoSource for MapSource {
    fn image(&self, photo: &str, _long_side: usize) -> std::result::Result<Rgba8, String> {
        self.images.get(photo).cloned().ok_or_else(|| "not rendered".to_string())
    }
    fn info(&self, photo: &str) -> PhotoInfo {
        self.infos.get(photo).cloned().unwrap_or_default()
    }
}
