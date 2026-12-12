//! Export a slideshow: a JPEG sequence (`<name>-001.jpg` … in show order) or one PDF
//! (`<name>.pdf`, page per slide at 96 px per inch, frames embedded via `lcc-pdf`); or a movie,
//! `<name>.mp4` (H.264 + AAC) / `<name>.mov` (ProRes 422 + PCM) — one pass of the show with
//! playback timing, transitions, pan/zoom and mixed music, via `lcc-video-export` (native only).
//! Rendering goes through the engine's export renderer; encoding through `lcc_engine::export`.
//! Sources: own design (frames sampled from [`Plan::frame_at`]).

use std::path::{Path, PathBuf};

use lcc_catalog::PhotoId;
use lcc_engine::bounded_read::{ReadError, read_bounded};
use lcc_engine::export::{ExportFormat, ExportOptions, encode_image, write_file};
use lcc_engine::originals::OriginalGuard;
use lcc_engine::{RenderJob, Session};
use lcc_pipeline::{OutputDepth, OutputSpace};
use lcc_raster::Rgba8;

use crate::compose::{MAX_EDGE, compose_slide, compose_title, geometry};
use crate::settings::Settings;
use crate::timeline::{Plan, Segment};
use crate::tokens::SlideInfo;

pub const MAX_PHOTOS: usize = 5000;

/// Most bytes of a backdrop image that are read.
pub const MAX_BACKDROP_BYTES: u64 = 256 * 1024 * 1024;

/// Decode a backdrop image (any format the app reads), fitted within 4096 px. Only a regular file
/// of at most [`MAX_BACKDROP_BYTES`] is read: a FIFO or a device (`/dev/zero`) reports no length
/// and would be read until memory ran out.
pub fn load_background(path: &str) -> Result<Rgba8, String> {
    load_background_capped(path, MAX_BACKDROP_BYTES)
}

fn load_background_capped(path: &str, max: u64) -> Result<Rgba8, String> {
    if path.trim().is_empty() {
        return Err("no backdrop image".into());
    }
    let bytes = read_bounded(Path::new(path), max).map_err(|e| match e {
        ReadError::TooLarge(_) => format!("{path}: larger than {max} bytes"),
        e => format!("{path}: {e}"),
    })?;
    lcc_codecs::decode_thumbnail(&bytes, 4096).map(|t| t.image).map_err(|e| format!("{path}: not a usable image: {e}"))
}

/// The backdrop picture `settings` name (`None`: no picture). A picture that can't be read is an
/// error, for an export and for a slide preview alike (a preview that left it out would show a
/// slide the export refuses).
pub fn backdrop(settings: &Settings) -> Result<Option<Rgba8>, String> {
    if settings.backdrop.image.trim().is_empty() { Ok(None) } else { load_background(&settings.backdrop.image).map(Some) }
}

/// Render size a photo needs in a `w × h` slide: its drawn rectangle (larger when filling).
pub fn render_box(w: usize, h: usize, pw: u32, ph: u32, s: &Settings) -> (usize, usize) {
    let g = geometry(w, h, pw as usize, ph as usize, s);
    let zoom = if s.playback.pan_zoom { 1.0 + 0.3 * s.playback.pan_zoom_amount } else { 1.0 };
    // orientation may swap sides → a square box of the long edge
    let side = (g.photo.w().max(g.photo.h()) * zoom).ceil().clamp(16.0, MAX_EDGE as f32) as usize;
    (side, side)
}

struct Item {
    info: SlideInfo,
    job: RenderJob,
}

/// An export ready to run off the UI thread.
pub struct Prepared {
    settings: Settings,
    width: usize,
    height: usize,
    quality: u8,
    dir: PathBuf,
    name: String,
    plate: String,
    segments: Vec<Segment>,
    items: Vec<Item>,
    background: Option<Rgba8>,
    /// One PDF instead of a JPEG sequence.
    pdf: bool,
    /// A movie instead of a JPEG sequence.
    video: Option<VideoSpec>,
    /// Hold/fade seconds per segment (movies).
    timing: (f64, f64),
    /// The library's originals: no output file may land on one (checked before and at every write).
    guard: OriginalGuard,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoFormat {
    /// H.264 + AAC in MP4.
    H264,
    /// ProRes 422 + 16-bit PCM in MOV.
    ProRes,
}

impl VideoFormat {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "h264" | "mp4" => Ok(Self::H264),
            "prores" | "mov" => Ok(Self::ProRes),
            other => Err(format!("unknown video format “{other}” (h264 or prores)")),
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::H264 => "mp4",
            Self::ProRes => "mov",
        }
    }
}

#[derive(Clone, Debug)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
struct VideoSpec {
    format: VideoFormat,
    fps: u32,
    /// Mixed music (interleaved stereo), when the show has music.
    music: Option<crate::music::Audio>,
    /// Why the music was left out.
    warning: Option<String>,
}

/// A file name made from `name` for a default (a saved slideshow's name, a folder's): every
/// character that isn't a letter, digit, `-`, `_` or space becomes `_`, cut to 80 characters;
/// empty gives "Slideshow". For a name the caller asked for, [`checked_name`] refuses instead.
pub(crate) fn safe_name(name: &str) -> String {
    let n: String = name.chars().map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' { c } else { '_' }).collect();
    let n = n.trim().to_string();
    if n.is_empty() { "Slideshow".into() } else { n.chars().take(80).collect() }
}

/// Most characters / bytes of an export's file name (the `-001.jpg` or `.pdf` goes on top of
/// these, inside a file system's 255 bytes).
pub const MAX_NAME_CHARS: usize = 120;
const MAX_NAME_BYTES: usize = 200;

/// `name` as the file name (without extension) an export writes, exactly as asked: it is trimmed,
/// and refused, never rewritten, when it is empty, too long, holds a control or separator or
/// reserved character (`/ \ : * ? " < > |`), is `.` / `..`, ends in a dot, or is a Windows device
/// name. A name that was quietly changed would be written somewhere the caller isn't looking.
pub fn checked_name(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("the file name is empty".into());
    }
    if n.chars().count() > MAX_NAME_CHARS || n.len() > MAX_NAME_BYTES {
        return Err(format!("the file name is too long (at most {MAX_NAME_CHARS} characters)"));
    }
    if let Some(c) = n.chars().find(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')) {
        return Err(format!("the file name “{n}” can't hold {}", if c.is_control() { "a control character".to_string() } else { format!("“{c}”") }));
    }
    if n.ends_with('.') || n.chars().all(|c| c == '.') {
        return Err(format!("“{n}” isn't a usable file name (it ends in a dot)"));
    }
    let device = n.split('.').next().unwrap_or(n).trim_end().to_ascii_uppercase();
    let numbered = |p: &str| device.strip_prefix(p).is_some_and(|d| d.len() == 1 && d.chars().all(|c| ('1'..='9').contains(&c)));
    if matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT") {
        return Err(format!("“{n}” is a reserved file name on Windows"));
    }
    Ok(n.to_string())
}

/// Prepare a JPEG-sequence export of `ids` at `width × height` into `dir`.
pub fn prepare(
    session: &mut Session,
    ids: &[PhotoId],
    settings: &Settings,
    width: usize,
    height: usize,
    quality: u8,
    dir: &Path,
    name: &str,
    plate: &str,
) -> Result<Prepared, String> {
    if ids.is_empty() {
        return Err("no photos in the slideshow".into());
    }
    if ids.len() > MAX_PHOTOS {
        return Err(format!("a slideshow export takes at most {MAX_PHOTOS} photos"));
    }
    if width < 16 || height < 16 || width > MAX_EDGE || height > MAX_EDGE {
        return Err(format!("slide size must be 16…{MAX_EDGE} px a side"));
    }
    let name = checked_name(name)?;
    let settings = settings.clone().sanitized();
    // no timing, but the order and the title screens apply
    let mut ordered = settings.clone();
    ordered.music.fit_to_music = false;
    let plan = Plan::new(ids.len(), &ordered, 0x5eed, None);
    let mut items = Vec::with_capacity(ids.len());
    for (seq, id) in ids.iter().enumerate() {
        let p = session.catalog.photo(*id).ok_or("no such photo")?;
        let info = SlideInfo::from_photo(p, seq + 1, ids.len());
        let (bw, bh) = render_box(width, height, p.width, p.height, &settings);
        let job = session.export_job(*id, bw, bh, OutputSpace::Srgb, OutputDepth::U8)?;
        items.push(Item { info, job });
    }
    let background = backdrop(&settings)?;
    Ok(Prepared {
        settings,
        width,
        height,
        quality: quality.clamp(1, 100),
        dir: dir.to_path_buf(),
        name,
        plate: plate.to_string(),
        segments: plan.segments,
        items,
        background,
        pdf: false,
        video: None,
        timing: (plan.hold, plan.fade),
        guard: session.original_guard(),
    })
}

/// Longest side of a movie frame (4K). Every frame is held as 32-bit float RGB (12 bytes a pixel)
/// beside its composed copies, so a frame of the slide limit (8192 × 8192) took ~0.8 GB.
pub const MAX_VIDEO_EDGE: usize = 4096;
/// Shortest side of a movie frame.
pub const MIN_VIDEO_EDGE: usize = 64;
/// Most pixels of a movie frame (4096 × 2304: 4K UHD and DCI 4K fit).
pub const MAX_VIDEO_PIXELS: usize = 4096 * 2304;

pub const MAX_VIDEO_SECONDS: f64 = 3.0 * 60.0 * 60.0;

/// Decode and join the show's tracks (all at the first one's rate), mixed with volume and balance;
/// `Err` names why there is no music track.
pub fn mixed_music(s: &Settings) -> Result<Option<crate::music::Audio>, String> {
    let m = &s.music;
    if !m.enabled || m.tracks.is_empty() {
        return Ok(None);
    }
    crate::music::check_total(&m.tracks)?;
    let mut all = crate::music::Audio::default();
    for t in &m.tracks {
        let a = crate::music::decode(Path::new(t))?;
        if all.rate != 0 && a.rate != all.rate {
            return Err(format!("{t}: a different sample rate than the first track"));
        }
        all.rate = a.rate;
        all.samples.extend(a.samples);
    }
    crate::music::mix(&mut all.samples, m.volume, m.balance);
    Ok(Some(all))
}

/// [`prepare`] for a movie of one pass at `fps` (size rounded down to even). Music is decoded
/// here; music that can't be read leaves the movie silent, and [`Prepared::warning`] says why.
#[allow(clippy::too_many_arguments)]
pub fn prepare_video(
    session: &mut Session,
    ids: &[PhotoId],
    settings: &Settings,
    width: usize,
    height: usize,
    quality: u8,
    fps: u32,
    format: VideoFormat,
    dir: &Path,
    name: &str,
    plate: &str,
) -> Result<Prepared, String> {
    if !(1..=60).contains(&fps) {
        return Err("frame rate must be 1…60".into());
    }
    let (width, height) = (width & !1, height & !1);
    if width < MIN_VIDEO_EDGE || height < MIN_VIDEO_EDGE || width > MAX_VIDEO_EDGE || height > MAX_VIDEO_EDGE || width * height > MAX_VIDEO_PIXELS {
        return Err(format!(
            "a movie frame is {MIN_VIDEO_EDGE}…{MAX_VIDEO_EDGE} px a side and at most {MAX_VIDEO_PIXELS} pixels (4096 × 2304), not {width} × {height}"
        ));
    }
    let mut p = prepare(session, ids, settings, width, height, quality, dir, name, plate)?;
    let (music, warning) = match mixed_music(&p.settings) {
        Ok(m) => (m, None),
        Err(e) => (None, Some(e)),
    };
    // one pass, timed like playback (fit to music included)
    let mut once = p.settings.clone();
    once.playback.repeat = false;
    let secs = music.as_ref().map(crate::music::Audio::seconds);
    let plan = Plan::new(ids.len(), &once, 0x5eed, secs);
    if plan.duration() > MAX_VIDEO_SECONDS {
        return Err(format!("a slideshow movie runs at most {} hours", MAX_VIDEO_SECONDS / 3600.0));
    }
    p.segments = plan.segments;
    p.timing = (plan.hold, plan.fade);
    p.video = Some(VideoSpec { format, fps, music, warning });
    Ok(p)
}

/// A composed slide as R'G'B' 0..=1 (the movie writer's input).
#[cfg(not(target_arch = "wasm32"))]
fn to_rgb32f(img: &Rgba8) -> lcc_raster::Rgb32f {
    lcc_raster::Rgb32f::from_fn(img.width, img.height, |x, y| {
        let p = img.data.get(y * img.width + x).copied().unwrap_or([0; 4]);
        [f32::from(p[0]) / 255.0, f32::from(p[1]) / 255.0, f32::from(p[2]) / 255.0]
    })
}

/// [`prepare`] for a PDF: one page per frame, `<dir>/<name>.pdf`.
#[allow(clippy::too_many_arguments)]
pub fn prepare_pdf(
    session: &mut Session,
    ids: &[PhotoId],
    settings: &Settings,
    width: usize,
    height: usize,
    quality: u8,
    dir: &Path,
    name: &str,
    plate: &str,
) -> Result<Prepared, String> {
    let mut p = prepare(session, ids, settings, width, height, quality, dir, name, plate)?;
    p.pdf = true;
    Ok(p)
}

/// Points per pixel of a PDF slide (96 px per inch).
const PT_PER_PX: f64 = 0.75;

impl Prepared {
    /// Frames to write (slides plus title screens).
    pub fn len(&self) -> usize {
        self.segments.len()
    }

    pub fn is_empty(&self) -> bool {
        self.segments.is_empty()
    }

    /// Why a movie has no sound although the show has music.
    pub fn warning(&self) -> Option<&str> {
        self.video.as_ref().and_then(|v| v.warning.as_deref())
    }

    /// The movie's timeline: one pass, not repeating.
    fn plan(&self) -> Plan {
        Plan { segments: self.segments.clone(), hold: self.timing.0, fade: self.timing.1, repeat: false }
    }

    /// Frames a movie export writes (0 for stills).
    pub fn video_frames(&self) -> u64 {
        self.video.as_ref().map_or(0, |v| (self.plan().duration() * f64::from(v.fps)).ceil().max(1.0) as u64)
    }

    /// Every file this export writes, in order: `<name>-001.jpg` …, `<name>.pdf` or `<name>.mp4` / `.mov`.
    fn targets(&self) -> Vec<PathBuf> {
        if let Some(v) = &self.video {
            vec![self.dir.join(format!("{}.{}", self.name, v.format.extension()))]
        } else if self.pdf {
            vec![self.dir.join(format!("{}.pdf", self.name))]
        } else {
            (1..=self.segments.len()).map(|k| self.dir.join(format!("{}-{k:03}.jpg", self.name))).collect()
        }
    }

    /// `Err` when writing any of [`Self::targets`] would replace a library original or create one's
    /// sidecar. The one place every output file is checked: the run checks all of them before it
    /// renders anything, and [`write_checked`] checks each again as it writes.
    fn check_targets(&self) -> Result<(), String> {
        self.targets().iter().try_for_each(|t| self.guard.check(t))
    }

    /// Write the movie: frames sampled from the show's timeline, music muxed in.
    #[cfg(not(target_arch = "wasm32"))]
    fn run_video(mut self, spec: VideoSpec, progress: &mut dyn FnMut(usize, &str) -> bool) -> Result<Vec<String>, String> {
        use lcc_video_export::{ClipFormat, SequenceWriter, encode_pcm_track};
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let format = match spec.format {
            VideoFormat::H264 => ClipFormat::H264Mp4,
            VideoFormat::ProRes => ClipFormat::ProResMov,
        };
        let plan = self.plan();
        let total = (plan.duration() * f64::from(spec.fps)).ceil().max(1.0) as u64;
        let secs = total as f64 / f64::from(spec.fps);
        let never = std::sync::atomic::AtomicBool::new(false);
        let audio = match &spec.music {
            Some(m) if m.rate > 0 && !m.samples.is_empty() => {
                // cut or pad the music with silence to the movie's length
                let n = ((secs * f64::from(m.rate)).round() as usize).saturating_mul(2);
                let mut pcm = m.samples.clone();
                pcm.resize(n, 0.0);
                Some(encode_pcm_track(&pcm, 2, m.rate, format, &never).map_err(|e| e.to_string())?)
            }
            _ => None,
        };
        let out = self.dir.join(format!("{}.{}", self.name, spec.format.extension()));
        self.guard.check(&out)?;
        let mut writer = SequenceWriter::create_with_audio(&out, format, self.quality, self.width as u32, self.height as u32, spec.fps, 1, audio)
            .map_err(|e| e.to_string())?;
        let items = std::mem::take(&mut self.items);
        let infos: Vec<SlideInfo> = items.iter().map(|x| x.info.clone()).collect();
        let mut jobs: Vec<Option<RenderJob>> = items.into_iter().map(|x| Some(x.job)).collect();
        // rendered photos of the on-screen segments; composed stills while nothing moves
        let mut rendered: Vec<(usize, Rgba8)> = Vec::new();
        let mut still: Vec<(usize, Rgba8)> = Vec::new();
        let moving = self.settings.playback.pan_zoom;
        let mut last_seg = usize::MAX;
        for f in 0..total {
            let Some(fr) = plan.frame_at(f as f64 / f64::from(spec.fps)) else { break };
            if fr.index != last_seg {
                last_seg = fr.index;
                let label = match fr.current {
                    Segment::Intro => "Intro".to_string(),
                    Segment::Ending => "Ending".to_string(),
                    Segment::Slide(i) => infos.get(i).map(|x| x.filename.clone()).unwrap_or_default(),
                };
                if !progress(fr.index, &label) {
                    return Err("Slideshow export cancelled".into());
                }
                let keep: Vec<usize> = [fr.index, fr.index + 1]
                    .into_iter()
                    .filter_map(|k| match self.segments.get(k) {
                        Some(Segment::Slide(i)) => Some(*i),
                        _ => None,
                    })
                    .collect();
                rendered.retain(|(i, _)| keep.contains(i));
                still.retain(|(k, _)| *k >= fr.index);
            }
            let mut frame_of = |k: usize, at: f32| -> Result<Rgba8, String> {
                if !moving && let Some((_, img)) = still.iter().find(|(j, _)| *j == k) {
                    return Ok(img.clone());
                }
                let img = match self.segments.get(k).copied().ok_or("segment out of range")? {
                    Segment::Intro => compose_title(self.width, self.height, &self.settings.titles.intro, &self.plate)?,
                    Segment::Ending => compose_title(self.width, self.height, &self.settings.titles.ending, &self.plate)?,
                    Segment::Slide(i) => {
                        if !rendered.iter().any(|(j, _)| *j == i) {
                            let job = jobs.get_mut(i).and_then(Option::take).ok_or("slide out of range")?;
                            let name = infos.get(i).map(|x| x.filename.as_str()).unwrap_or_default();
                            rendered.push((i, job.run().rendered.map_err(|e| format!("{name}: {e}"))?.image));
                        }
                        let photo = rendered.iter().find(|(j, _)| *j == i).map(|(_, p)| p);
                        let info = infos.get(i).cloned().unwrap_or_default();
                        let s = &self.settings;
                        let view = if s.playback.pan_zoom { crate::timeline::pan_zoom(k, at, s.playback.pan_zoom_amount) } else { (1.0, 0.5, 0.5) };
                        compose_slide(self.width, self.height, photo, &info, s, view, self.background.as_ref(), &self.plate)?
                    }
                };
                if !moving {
                    still.push((k, img.clone()));
                }
                Ok(img)
            };
            let a = frame_of(fr.index, fr.progress)?;
            let img = match fr.next {
                Some((_, mix)) if fr.index + 1 < self.segments.len() => {
                    let b = frame_of(fr.index + 1, 0.0)?;
                    crate::compose::transition(&a, &b, mix, &self.settings)
                }
                _ => a,
            };
            writer.push_encoded(&to_rgb32f(&img)).map_err(|e| e.to_string())?;
        }
        let rep = writer.finish().map_err(|e| e.to_string())?;
        progress(self.segments.len(), "");
        Ok(vec![rep.path.display().to_string()])
    }

    #[cfg(target_arch = "wasm32")]
    fn run_video(self, _spec: VideoSpec, _progress: &mut dyn FnMut(usize, &str) -> bool) -> Result<Vec<String>, String> {
        Err("slideshow video export is not available in the web build".into())
    }

    /// Write the export. Every output file is checked against the library's originals first (an
    /// original is never replaced), and a run that fails or is stopped part way removes the frames
    /// it wrote: no partial set is left.
    pub fn run(mut self, progress: &mut dyn FnMut(usize, &str) -> bool) -> Result<Vec<String>, String> {
        self.check_targets()?;
        if let Some(spec) = self.video.take() {
            return self.run_video(spec, progress);
        }
        let mut written: Vec<String> = Vec::with_capacity(self.segments.len());
        let r = self.run_stills(progress, &mut written);
        if r.is_err() {
            for f in &written {
                let _ = std::fs::remove_file(f);
            }
        }
        r
    }

    fn run_stills(self, progress: &mut dyn FnMut(usize, &str) -> bool, written: &mut Vec<String>) -> Result<Vec<String>, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let o = ExportOptions { format: ExportFormat::Jpeg, quality: self.quality, ..Default::default() };
        let mut items: Vec<Option<Item>> = self.items.into_iter().map(Some).collect();
        let mut doc = self.pdf.then(|| {
            let mut d = lcc_pdf::Document::new();
            d.metadata.title = Some(self.name.clone());
            d.metadata.creator = Some(lcc_brand::DISPLAY_NAME.to_string());
            d
        });
        let page_size = (
            (self.width as f64 * PT_PER_PX).clamp(lcc_pdf::MIN_SIDE, lcc_pdf::MAX_SIDE),
            (self.height as f64 * PT_PER_PX).clamp(lcc_pdf::MIN_SIDE, lcc_pdf::MAX_SIDE),
        );
        for (k, seg) in self.segments.iter().enumerate() {
            let label = match seg {
                Segment::Intro => "Intro".to_string(),
                Segment::Ending => "Ending".to_string(),
                Segment::Slide(i) => items.get(*i).and_then(|x| x.as_ref()).map(|x| x.info.filename.clone()).unwrap_or_default(),
            };
            if !progress(k, &label) {
                return Err("Slideshow export cancelled".into());
            }
            let img = match seg {
                Segment::Intro => compose_title(self.width, self.height, &self.settings.titles.intro, &self.plate)?,
                Segment::Ending => compose_title(self.width, self.height, &self.settings.titles.ending, &self.plate)?,
                Segment::Slide(i) => {
                    let item = items.get_mut(*i).and_then(Option::take).ok_or("slide out of range")?;
                    let photo = item.job.run().rendered.map_err(|e| format!("{}: {e}", item.info.filename))?.image;
                    compose_slide(
                        self.width,
                        self.height,
                        Some(&photo),
                        &item.info,
                        &self.settings,
                        (1.0, 0.5, 0.5),
                        self.background.as_ref(),
                        &self.plate,
                    )?
                }
            };
            let bytes = encode_image(&img, &o)?;
            if let Some(d) = doc.as_mut() {
                let image = d.add_image(lcc_pdf::Image::jpeg(bytes, lcc_pdf::ColorSpace::Rgb)).map_err(|e| format!("PDF: {e}"))?;
                let mut page = lcc_pdf::Page::new(page_size.0, page_size.1);
                page.image(image, lcc_pdf::Rect::new(0.0, 0.0, page_size.0, page_size.1));
                d.push_page(page).map_err(|e| format!("PDF: {e}"))?;
                continue;
            }
            let path = self.dir.join(format!("{}-{:03}.jpg", self.name, k + 1));
            write_checked(&self.guard, &path, &bytes)?;
            written.push(path.display().to_string());
        }
        if let Some(d) = doc {
            let bytes = d.to_bytes().map_err(|e| format!("PDF: {e}"))?;
            let path = self.dir.join(format!("{}.pdf", self.name));
            write_checked(&self.guard, &path, &bytes)?;
            written.push(path.display().to_string());
        }
        progress(self.segments.len(), "");
        Ok(std::mem::take(written))
    }
}

/// Write `bytes` to `path` unless that would replace one of the library's originals (or create a
/// sidecar of one): the only way an export writes a file.
fn write_checked(guard: &OriginalGuard, path: &Path, bytes: &[u8]) -> Result<(), String> {
    guard.check(path)?;
    write_file(&path.display().to_string(), bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe() {
        assert_eq!(safe_name("../../etc/passwd"), "______etc_passwd");
        assert_eq!(safe_name("  "), "Slideshow");
        assert_eq!(safe_name("Trip 2026"), "Trip 2026");
    }

    #[test]
    fn exports_a_demo_library_as_jpegs_and_refuses_bad_requests() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(2).map(|p| p.id).collect();
        assert_eq!(ids.len(), 2);
        let mut s = Settings::default();
        s.titles.intro.enabled = true;
        s.titles.intro.text = "Hello".into();
        s.overlays.rating = true;
        let dir = std::env::temp_dir().join(format!("lcc-slideshow-export-{}", std::process::id()));
        let p = prepare(&mut session, &ids, &s, 320, 180, 85, &dir, "Show", "Plate").unwrap();
        assert_eq!(p.len(), 3);
        let files = p.run(&mut |_, _| true).unwrap();
        assert_eq!(files.len(), 3);
        for f in &files {
            let b = std::fs::read(f).unwrap();
            assert_eq!(&b[..2], &[0xFF, 0xD8], "a JPEG");
        }
        assert!(files[0].ends_with("Show-001.jpg"));
        let _ = std::fs::remove_dir_all(dir);

        let s = Settings::default();
        let dir = std::env::temp_dir();
        assert!(prepare(&mut session, &[], &s, 320, 180, 85, &dir, "x", "").is_err(), "no photos");
        let id = ids[0];
        assert!(prepare(&mut session, &[id], &s, 1, 180, 85, &dir, "x", "").is_err(), "a 1 px slide");
        assert!(prepare(&mut session, &[PhotoId(u64::MAX)], &s, 320, 180, 85, &dir, "x", "").is_err(), "an unknown photo");
        let mut bad = s.clone();
        bad.backdrop.image = "/nonexistent/backdrop.png".into();
        assert!(prepare(&mut session, &[id], &bad, 320, 180, 85, &dir, "x", "").is_err(), "a missing backdrop");
    }

    /// A JPEG sequence stopped part way removes the frames it wrote: no partial set is left.
    #[test]
    fn a_stopped_jpeg_export_leaves_no_frames() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(3).map(|p| p.id).collect();
        let dir = std::env::temp_dir().join(format!("lcc-slideshow-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p = prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, "Show", "").unwrap();
        assert!(p.len() >= 3);
        // two frames written, then stopped before the third
        let e = p.run(&mut |done, _| done < 2).unwrap_err();
        assert!(e.contains("cancelled"), "{e}");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "{left:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn exports_a_movie_with_transitions_and_music() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(2).map(|p| p.id).collect();
        let dir = std::env::temp_dir().join(format!("lcc-slideshow-video-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("m.wav");
        let spec = hound::WavSpec { channels: 2, sample_rate: 44_100, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&wav, spec).unwrap();
        for i in 0..44_100 * 2 {
            w.write_sample(((i as f32 * 0.03).sin() * 8000.0) as i16).unwrap();
        }
        w.finalize().unwrap();
        let mut s = Settings::default();
        s.playback.slide_secs = 1.0;
        s.playback.fade_secs = 0.5;
        s.playback.pan_zoom = true;
        s.playback.repeat = true; // a movie is still one pass
        s.music.enabled = true;
        s.music.tracks = vec![wav.display().to_string()];
        for (format, ext, music) in [(VideoFormat::H264, "mp4", true), (VideoFormat::ProRes, "mov", false)] {
            let mut s = s.clone();
            s.music.enabled = music;
            // odd sizes round down to even
            let p = prepare_video(&mut session, &ids, &s, 161, 91, 70, 10, format, &dir, "Show", "Plate").unwrap();
            assert!(p.warning().is_none());
            // 2 × 1 s + one 0.5 s fade = 2.5 s at 10 fps
            assert_eq!(p.video_frames(), 25);
            let files = std::thread::spawn(move || p.run(&mut |_, _| true)).join().unwrap().unwrap();
            assert!(files[0].ends_with(&format!("Show.{ext}")), "{files:?}");
            let r = lcc_video::FrameReader::open(std::path::Path::new(&files[0])).unwrap();
            assert_eq!(r.frame_times().len(), 25);
            assert_eq!(lcc_video::AudioReader::open(std::path::Path::new(&files[0])).is_ok(), music, "{ext}");
        }
        let mut bad = s.clone();
        bad.music.tracks = vec![dir.join("missing.flac").display().to_string()];
        let p = prepare_video(&mut session, &ids, &bad, 160, 90, 70, 10, VideoFormat::H264, &dir, "Silent", "").unwrap();
        assert!(p.warning().is_some());
        assert!(prepare_video(&mut session, &ids, &s, 160, 90, 70, 0, VideoFormat::H264, &dir, "x", "").is_err());
        assert!(VideoFormat::parse("avi").is_err());
        assert_eq!(VideoFormat::parse("ProRes").unwrap(), VideoFormat::ProRes);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lcc-slideshow-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// Make `path` (a file there) the original of a new photo of the library.
    fn add_original(session: &mut Session, path: &Path, n: u64) {
        use lcc_catalog::{Op, Photo, Source};
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let p = Photo::new(PhotoId(900_000 + n), Source::File { path: path.display().to_string() }, &name, "JPEG", 10, 10, "2026-01-01");
        session.catalog.apply(Op::AddPhoto { photo: Box::new(p) }).unwrap();
    }

    /// An export names its files `<name>-NNN.jpg`, `<name>.pdf`, `<name>.mp4`: when one of those is
    /// a catalogued photo's own file, the run refuses (before it writes anything) and the original
    /// is as it was. The check is in the export, so the app, the command line and the MCP server
    /// all have it.
    #[test]
    fn an_export_never_replaces_a_library_original() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(2).map(|p| p.id).collect();
        let dir = temp("originals");
        let jpg = dir.join("Show-002.jpg");
        let pdf = dir.join("Show.pdf");
        let mp4 = dir.join("Show.mp4");
        for (n, f) in [&jpg, &pdf, &mp4].into_iter().enumerate() {
            std::fs::write(f, b"ORIGINAL").unwrap();
            add_original(&mut session, f, n as u64);
        }
        let s = Settings::default();
        let p = prepare(&mut session, &ids, &s, 160, 90, 85, &dir, "Show", "").unwrap();
        let e = p.run(&mut |_, _| true).unwrap_err();
        assert!(e.contains("original") && e.contains("Show-002.jpg"), "{e}");
        assert!(!dir.join("Show-001.jpg").exists(), "refused before the first frame was written");
        let p = prepare_pdf(&mut session, &ids, &s, 160, 90, 85, &dir, "Show", "").unwrap();
        let e = p.run(&mut |_, _| true).unwrap_err();
        assert!(e.contains("original") && e.contains("Show.pdf"), "{e}");
        let p = prepare_video(&mut session, &ids, &s, 128, 72, 70, 10, VideoFormat::H264, &dir, "Show", "").unwrap();
        let e = p.run(&mut |_, _| true).unwrap_err();
        assert!(e.contains("original") && e.contains("Show.mp4"), "{e}");
        for f in [&jpg, &pdf, &mp4] {
            assert_eq!(std::fs::read(f).unwrap(), b"ORIGINAL", "{}", f.display());
        }
        // a name that is free is written
        let p = prepare_pdf(&mut session, &ids, &s, 160, 90, 85, &dir, "Other", "").unwrap();
        assert!(p.run(&mut |_, _| true).is_ok());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A file name is used exactly as asked or refused, never rewritten to another file.
    #[test]
    fn a_name_is_written_exactly_or_refused() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(1).map(|p| p.id).collect();
        let dir = temp("names");
        let p = prepare_pdf(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, "Trip (2024).v2", "").unwrap();
        let files = p.run(&mut |_, _| true).unwrap();
        assert!(files[0].ends_with("Trip (2024).v2.pdf"), "{files:?}");
        assert!(dir.join("Trip (2024).v2.pdf").exists());
        for bad in ["", "  ", "a/b", "../x", "x:y"] {
            let e = prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, bad, "").map(|_| ()).unwrap_err();
            assert!(!e.is_empty(), "{bad}");
        }
        let _ = std::fs::remove_dir_all(dir);

        for ok in ["Trip 2026", "Trip (2024)", "a.b", "été", "COM0", "COM10", "console", "-x-"] {
            assert_eq!(checked_name(&format!("  {ok} ")).as_deref(), Ok(ok), "{ok}");
        }
        for bad in [
            "",
            "   ",
            "a/b",
            "a\\b",
            "x:y",
            "a*",
            "q?",
            "\"q\"",
            "<a>",
            "a|b",
            "..",
            ".",
            "a.",
            "tab\there",
            "nul\u{0}x",
            "CON",
            "con",
            "Nul.txt",
            "COM1",
            "lpt9.log",
        ] {
            assert!(checked_name(bad).is_err(), "{bad:?}");
        }
        // 120 characters and 200 bytes are the limits
        assert!(checked_name(&"x".repeat(120)).is_ok());
        assert!(checked_name(&"x".repeat(121)).unwrap_err().contains("too long"));
        assert!(checked_name(&"é".repeat(100)).is_ok(), "200 bytes");
        assert!(checked_name(&"é".repeat(101)).is_err(), "202 bytes");
    }

    /// A movie frame is 64…4096 px a side and at most 4096 × 2304 pixels (the slide limit of 8192
    /// would hold ~0.8 GB per frame); sizes are rounded down to even first.
    #[test]
    fn a_movie_frame_has_a_size_limit() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(1).map(|p| p.id).collect();
        let dir = std::env::temp_dir();
        let mut size_ok = |w: usize, h: usize| {
            let r = prepare_video(&mut session, &ids, &Settings::default(), w, h, 70, 10, VideoFormat::H264, &dir, "x", "");
            match r {
                Ok(_) => true,
                Err(e) => {
                    assert!(e.contains("movie frame"), "{w}×{h}: {e}");
                    false
                }
            }
        };
        assert!(size_ok(4096, 2304), "the limit");
        assert!(size_ok(3840, 2160));
        assert!(size_ok(64, 64), "the smallest");
        assert!(size_ok(4097, 2304), "rounded down to 4096");
        assert!(size_ok(65, 65), "rounded down to 64");
        assert!(!size_ok(4096, 2306), "above the pixel limit");
        assert!(!size_ok(4098, 100), "4098 is past a side's limit");
        assert!(!size_ok(63, 64), "62 after rounding");
        assert!(!size_ok(8192, 8192), "a slide, not a movie frame");
    }

    /// A backdrop picture is a regular file of at most the cap: a device, a FIFO or a folder is
    /// refused without being read (`/dev/zero` and a FIFO report no length and were read until
    /// memory ran out or forever), and the cap holds at, just below and just above its size.
    #[cfg(unix)]
    #[test]
    fn a_backdrop_is_a_regular_file_within_the_cap() {
        let dir = temp("backdrop");
        for not_a_file in [Path::new("/dev/null"), dir.as_path()] {
            let e = load_background(&not_a_file.display().to_string()).unwrap_err();
            assert!(e.contains("not a regular file"), "{e}");
        }
        let fifo = dir.join("pipe");
        if std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|s| s.success()) {
            // no writer: reading it would wait forever
            let e = load_background(&fifo.display().to_string()).unwrap_err();
            assert!(e.contains("not a regular file"), "{e}");
        }
        let f = dir.join("b.bin");
        for (len, too_large) in [(63usize, false), (64, false), (65, true)] {
            std::fs::write(&f, vec![7u8; len]).unwrap();
            let e = load_background_capped(&f.display().to_string(), 64).unwrap_err();
            assert_eq!(e.contains("larger than"), too_large, "{len} bytes: {e}");
            assert_eq!(e.contains("not a usable image"), !too_large, "{len} bytes: {e}");
        }
        assert!(load_background("/nonexistent/backdrop.png").is_err());
        assert!(load_background("  ").unwrap_err().contains("no backdrop"));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A photo that can't be rendered stops the export, the error names it, and the frames
    /// already written (of the photos before it) are removed: no partial set is left.
    #[test]
    fn an_unrenderable_photo_stops_the_export_names_it_and_leaves_no_frames() {
        let mut session = Session::with_demo();
        let mut ids: Vec<PhotoId> = session.catalog.photos().take(2).map(|p| p.id).collect();
        let dir = temp("unrenderable");
        let broken = dir.join("broken-photo.jpg");
        std::fs::write(&broken, b"not a picture at all").unwrap();
        add_original(&mut session, &broken, 1);
        ids.push(PhotoId(900_001));
        let out = dir.join("out");
        let p = match prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &out, "Show", "") {
            Ok(p) => p,
            Err(e) => panic!("the photo is only found unreadable when it is rendered: {e}"),
        };
        let e = p.run(&mut |_, _| true).unwrap_err();
        assert!(e.contains("broken-photo.jpg"), "names the photo: {e}");
        let left: Vec<_> = std::fs::read_dir(&out).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "the frames of the photos before it are removed: {left:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A slide is 16…8192 px a side: the limits hold, one past either is refused.
    #[test]
    fn a_slide_has_a_size_limit_at_each_side() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(1).map(|p| p.id).collect();
        let dir = std::env::temp_dir();
        let mut ok = |w: usize, h: usize| prepare(&mut session, &ids, &Settings::default(), w, h, 85, &dir, "x", "").is_ok();
        assert!(ok(16, 16) && ok(8192, 16) && ok(16, 8192));
        assert!(!ok(15, 16) && !ok(16, 15) && !ok(8193, 16) && !ok(16, 8193));
    }
}
