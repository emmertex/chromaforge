//! Export a slideshow: a JPEG sequence (`<name>-001.jpg` … in show order) or one PDF
//! (`<name>.pdf`, page per slide at 96 px per inch, frames embedded via `lcc-pdf`); or a movie,
//! `<name>.mp4` (H.264 + AAC) / `<name>.mov` (ProRes 422 + PCM) — one pass of the show with
//! playback timing, transitions, pan/zoom and mixed music, via `lcc-video-export` (native only).
//! Rendering goes through the engine's export renderer; encoding through `lcc_engine::export`.
//! Sources: own design (frames sampled from [`Plan::frame_at`]).

use std::path::{Path, PathBuf};

use lcc_catalog::PhotoId;
use lcc_engine::bounded_read::{ReadError, read_bounded};
use lcc_engine::creations::PrepareError;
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
    /// The library's originals: no output file may land on one (checked before the run and again as the files are put in place).
    guard: OriginalGuard,
    /// The longest side of any photo's render.
    box_side: usize,
    /// Pixels of the largest photo.
    source_px: u64,
    /// What the export is counted for in the shared memory pool, until it is dropped.
    claim: Option<lcc_engine::job_memory::Claim>,
}

/// Bytes a pixel of a movie's frame is counted for: its composed copies, the writer's 12-byte copy and the encoder's.
/// Measured 2026-12-18 (lab repo `tools/x5-exporters`, six 45.7 MP raws as a 1,920 × 1,080 H.264 movie, CPU path): the
/// peak was 1.1 times a count of 60 (six 4-byte copies, 12 and 24); rounded up with room.
const MOVIE_FRAME_BYTES: u64 = 120;

/// What an export holds at its peak ([`Prepared::claim_memory`]): the render being made and, for a movie, the one
/// after it (4 bytes a pixel each) and what making one takes; the composed copies of a frame (4 bytes a pixel, 4 of
/// them for a still; a movie's [`MOVIE_FRAME_BYTES`]); the backdrop; a PDF's pages, encoded and then copied whole; a
/// still's encoded page; and a movie's music, which is copied once to pad it to the movie's length. Estimates, from
/// one machine and one set of photos.
fn export_need(p: &Prepared) -> u64 {
    let frame = (p.width as u64).saturating_mul(p.height as u64);
    let side = p.box_side as u64;
    let px = side.saturating_mul(side);
    let renders = if p.video.is_some() { 2 } else { 1 };
    let mut need = px
        .saturating_mul(4 * renders)
        .saturating_add(lcc_engine::creations::render_transient_from(px, side, p.source_px, OutputDepth::U8))
        .saturating_add((p.items.len() as u64).saturating_mul(1024))
        .saturating_add(p.background.as_ref().map_or(0, |b| (b.width as u64).saturating_mul(b.height as u64).saturating_mul(4)));
    need = need.saturating_add(match &p.video {
        Some(v) => {
            let music = v.music.as_ref().map_or(0, |m| (m.samples.len() as u64).saturating_mul(8));
            frame.saturating_mul(MOVIE_FRAME_BYTES).saturating_add(music)
        }
        None if p.pdf => frame.saturating_mul(16).saturating_add(frame.saturating_mul(p.items.len() as u64)),
        None => frame.saturating_mul(16).saturating_add(frame / 2),
    });
    need
}

/// What a refusal of an export calls it, and how it can need less ([`PrepareError::into_engine`]).
pub const MEMORY_WHAT: &str = "this slideshow export";
pub const MEMORY_SHRINK: &str = "choose fewer photos or a smaller size";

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

/// Bytes of the extension every output file has (`jpg`, `pdf`, `mp4`, `mov`).
const EXT_BYTES: usize = 3;

/// Most bytes of an export's file name (without the `-001.jpg` / `.pdf` / `.mp4` it gets): what
/// [`lcc_engine::rename::cap_stem_bytes`] leaves a stem of a three-letter extension, so a frame's
/// number, the hidden `.part` name it is written under and a sidecar all fit a file system's 255 bytes.
pub const MAX_NAME_BYTES: usize = lcc_engine::rename::MAX_NAME_BYTES - lcc_engine::rename::NAME_SPARE_BYTES - (EXT_BYTES + 1);

/// What a default export name falls back to when nothing usable is left.
const FALLBACK_NAME: &str = "Slideshow";

/// A file name (without extension) for a default (a saved slideshow's name, a folder's) made from
/// `name`: the app's one file-name rule ([`lcc_engine::rename::portable_name`]: separators,
/// `: * ? " < > |` and control characters become `_`, no leading or trailing dot or space, a Windows
/// device name gets a `_`) and its one length rule (cut to [`MAX_NAME_BYTES`] bytes at a character
/// boundary), `Slideshow` when nothing is left. It always passes [`checked_name`]: a default is made
/// safe, never refused. For a name the caller asked for, [`checked_name`] refuses instead.
pub fn default_name(name: &str) -> String {
    let (n, _) = lcc_engine::rename::cap_stem_bytes(lcc_engine::rename::portable_name(name, '_'), EXT_BYTES);
    // (the rule is checked, not trusted: whatever is left that the check refuses is the fallback)
    checked_name(&n).unwrap_or_else(|_| FALLBACK_NAME.into())
}

/// `name` as the file name (without extension) an export writes, exactly as asked: it is trimmed,
/// and refused, never rewritten, when it is empty, longer than [`MAX_NAME_BYTES`] bytes, or the app's
/// file-name rule ([`lcc_engine::rename::portable_name`], the one rule for every name the app makes)
/// would change it: a path separator, `: * ? " < > |` or a control character, a leading or trailing
/// dot, a Windows device name (`CON`, `NUL`, `COM1`…). A name that was quietly changed would be
/// written somewhere the caller isn't looking.
pub fn checked_name(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("the file name is empty".into());
    }
    let usable = lcc_engine::rename::portable_name(n, '_');
    if usable != n {
        return Err(format!(
            "“{n}” can't be used as a file name as it is: a file name can't hold / \\ : * ? \" < > | or a control character, start or end with a dot, or be a Windows device name (CON, NUL, COM1…)"
        ));
    }
    if lcc_engine::rename::cap_stem_bytes(n.to_string(), EXT_BYTES).1 {
        return Err(format!("the file name is too long (at most {MAX_NAME_BYTES} bytes)"));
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
) -> Result<Prepared, PrepareError> {
    let mut p = prepare_unclaimed(session, ids, settings, width, height, quality, dir, name, plate)?;
    p.claim_memory(session)?;
    Ok(p)
}

/// [`prepare`] before the export is counted in the memory pool, for the others to finish setting up.
#[allow(clippy::too_many_arguments)]
fn prepare_unclaimed(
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
    let mut box_side = 0;
    let mut source_px = 0u64;
    for (seq, id) in ids.iter().enumerate() {
        let p = session.catalog.photo(*id).ok_or("no such photo")?;
        let info = SlideInfo::from_photo(&session.catalog, p, settings.text_codes, seq + 1, ids.len());
        let (bw, bh) = render_box(width, height, p.width, p.height, &settings);
        box_side = box_side.max(bw.max(bh));
        // (a photo of no known size is counted as large as its render)
        let known = u64::from(p.width).saturating_mul(u64::from(p.height));
        source_px = source_px.max(if known == 0 { (bw as u64).saturating_mul(bh as u64) } else { known });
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
        box_side,
        source_px,
        claim: None,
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
) -> Result<Prepared, PrepareError> {
    if !(1..=60).contains(&fps) {
        return Err("frame rate must be 1…60".into());
    }
    let (width, height) = (width & !1, height & !1);
    if width < MIN_VIDEO_EDGE || height < MIN_VIDEO_EDGE || width > MAX_VIDEO_EDGE || height > MAX_VIDEO_EDGE || width * height > MAX_VIDEO_PIXELS {
        return Err(format!(
            "a movie frame is {MIN_VIDEO_EDGE}…{MAX_VIDEO_EDGE} px a side and at most {MAX_VIDEO_PIXELS} pixels (4096 × 2304), not {width} × {height}"
        )
        .into());
    }
    let mut p = prepare_unclaimed(session, ids, settings, width, height, quality, dir, name, plate)?;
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
        return Err(format!("a slideshow movie runs at most {} hours", MAX_VIDEO_SECONDS / 3600.0).into());
    }
    p.segments = plan.segments;
    p.timing = (plan.hold, plan.fade);
    p.video = Some(VideoSpec { format, fps, music, warning });
    p.claim_memory(session)?;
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
) -> Result<Prepared, PrepareError> {
    let mut p = prepare_unclaimed(session, ids, settings, width, height, quality, dir, name, plate)?;
    p.pdf = true;
    p.claim_memory(session)?;
    Ok(p)
}

/// Points per pixel of a PDF slide (96 px per inch).
const PT_PER_PX: f64 = 0.75;

impl Prepared {
    /// Count the export in the shared memory pool until it is dropped; refused, with what it needs and what it can
    /// have, when the computer can't hold it.
    fn claim_memory(&mut self, session: &Session) -> Result<(), PrepareError> {
        let claim =
            lcc_engine::job_memory::claim_here(session.job_memory_override, export_need(self), "slideshow export").map_err(PrepareError::Refusal)?;
        self.claim = Some(claim);
        Ok(())
    }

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

    /// Every file this export writes, in order: `<name>-001.jpg` …, `<name>.pdf` or `<name>.mp4` /
    /// `.mov`. The one place the output names are made: the originals check, the writers and the
    /// report of what is replaced all read this list.
    fn targets(&self) -> Vec<PathBuf> {
        if let Some(v) = &self.video {
            vec![self.dir.join(format!("{}.{}", self.name, v.format.extension()))]
        } else if self.pdf {
            vec![self.dir.join(format!("{}.pdf", self.name))]
        } else {
            (1..=self.segments.len()).map(|k| self.dir.join(format!("{}-{k:03}.jpg", self.name))).collect()
        }
    }

    /// The files this export would replace: the ones of [`Self::targets`] that are already there.
    /// (Never one of the library's originals: the run refuses those.) A host can say so before it
    /// starts, and [`crate::request::ExportRun::run`] reports it as `replaced`.
    pub fn replaced(&self) -> Vec<String> {
        self.targets().into_iter().filter(|t| std::fs::symlink_metadata(t).is_ok()).map(|t| t.display().to_string()).collect()
    }

    /// Frames of an earlier, longer JPEG sequence of the same name that this export leaves beside
    /// its own: `<name>-004.jpg` when this one has three frames. A movie or PDF has none.
    pub fn stale_frames(&self) -> Vec<String> {
        if self.video.is_some() || self.pdf {
            return Vec::new();
        }
        let prefix = format!("{}-", self.name);
        let Ok(listing) = std::fs::read_dir(&self.dir) else { return Vec::new() };
        let mut found: Vec<String> = listing
            .flatten()
            .filter(|e| {
                let file = e.file_name().to_string_lossy().to_string();
                let number = file.strip_prefix(&prefix).and_then(|r| r.strip_suffix(".jpg")).unwrap_or_default();
                number.len() >= 3 && number.bytes().all(|b| b.is_ascii_digit()) && number.parse::<usize>().map_or(true, |k| k > self.segments.len())
            })
            .map(|e| e.path().display().to_string())
            .collect();
        found.sort();
        found
    }

    /// Write the movie: frames sampled from the show's timeline, music muxed in.
    #[cfg(not(target_arch = "wasm32"))]
    fn run_video(
        mut self,
        spec: VideoSpec,
        targets: &[PathBuf],
        stage: &mut Stage,
        progress: &mut dyn FnMut(usize, &str) -> bool,
    ) -> Result<(), String> {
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
        // (the writer makes the movie under its own `.partial` name beside this one, and renames it here)
        let out = stage.staging(targets.first().ok_or("no movie to write")?);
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
        writer.finish().map_err(|e| e.to_string())?;
        progress(self.segments.len(), "");
        Ok(())
    }

    #[cfg(target_arch = "wasm32")]
    fn run_video(
        self,
        _spec: VideoSpec,
        _targets: &[PathBuf],
        _stage: &mut Stage,
        _progress: &mut dyn FnMut(usize, &str) -> bool,
    ) -> Result<(), String> {
        Err("slideshow video export is not available in the web build".into())
    }

    /// Write the export. Every output file is checked against the library's originals first, before
    /// anything is rendered (an original is never replaced). The files are written under hidden
    /// `.<file>.part` names and put in place together once all of them are done, each checked again
    /// as it goes: a run that fails or is stopped part way removes what it wrote and leaves every file
    /// that was already there as it was, so no partial set is left and a good earlier export is not lost.
    /// A file of the same name that was there is replaced ([`Self::replaced`] lists them).
    pub fn run(mut self, progress: &mut dyn FnMut(usize, &str) -> bool) -> Result<Vec<String>, String> {
        let targets = self.targets();
        check_targets(&self.guard, &targets)?;
        let mut stage = Stage { guard: std::mem::take(&mut self.guard), staged: Vec::new() };
        let r = match self.video.take() {
            Some(spec) => self.run_video(spec, &targets, &mut stage, progress),
            None => self.run_stills(&targets, &mut stage, progress),
        };
        match r {
            Ok(()) => stage.commit(),
            Err(e) => match stage.discard().as_slice() {
                [] => Err(e),
                left => Err(format!("{e} (and could not remove {})", left.join(", "))),
            },
        }
    }

    fn run_stills(self, targets: &[PathBuf], stage: &mut Stage, progress: &mut dyn FnMut(usize, &str) -> bool) -> Result<(), String> {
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
            stage.put(targets.get(k).ok_or("frame out of range")?, &bytes)?;
        }
        if let Some(d) = doc {
            let bytes = d.to_bytes().map_err(|e| format!("PDF: {e}"))?;
            stage.put(targets.first().ok_or("no PDF to write")?, &bytes)?;
        }
        progress(self.segments.len(), "");
        Ok(())
    }
}

/// `Err` when writing any of `targets` would replace a library original or create one's sidecar.
fn check_targets(guard: &OriginalGuard, targets: &[PathBuf]) -> Result<(), String> {
    targets.iter().try_for_each(|t| guard.check(t))
}

/// The files of one run, written under hidden `.<file>.part` names beside their final ones and put
/// in place together by [`Stage::commit`]: until then nothing that was already there is touched, so
/// a run that fails or is stopped leaves it all as it was ([`Stage::discard`]).
struct Stage {
    guard: OriginalGuard,
    /// (the name it is written under, the file it becomes), in order.
    staged: Vec<(PathBuf, PathBuf)>,
}

impl Stage {
    /// The name `target` is written under until the run is done, noted for [`Self::commit`] /
    /// [`Self::discard`].
    fn staging(&mut self, target: &Path) -> PathBuf {
        let file = target.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let part = target.with_file_name(format!(".{file}.part"));
        self.staged.push((part.clone(), target.to_path_buf()));
        part
    }

    /// Write `bytes` as the staged `target`, unless that name is one of the library's originals (or
    /// a sidecar of one): the only way an export writes a file.
    fn put(&mut self, target: &Path, bytes: &[u8]) -> Result<(), String> {
        let part = self.staging(target);
        self.guard.check(&part)?;
        write_file(&part.display().to_string(), bytes)
    }

    /// Put every staged file in place of its target and return the targets, in order. Each is
    /// checked against the originals again first (the first check was before the run, which can
    /// take minutes: a target may have become a link to an original since), all before the first is
    /// replaced. A failure part way removes what is left staged and says how many files were
    /// already in place.
    fn commit(self) -> Result<Vec<String>, String> {
        let checked = self.staged.iter().try_for_each(|(_, target)| self.guard.check(target));
        let mut placed = 0usize;
        let r = checked.and_then(|()| {
            self.staged.iter().try_for_each(|(part, target)| {
                replace(&self.guard, part, target)?;
                placed += 1;
                Ok(())
            })
        });
        match r {
            Ok(()) => Ok(self.staged.iter().map(|(_, t)| t.display().to_string()).collect()),
            Err(e) => {
                let left = self.discard();
                let mut msg = e;
                if placed > 0 {
                    msg.push_str(&format!(" ({placed} of the files were already in place)"));
                }
                if !left.is_empty() {
                    msg.push_str(&format!(" (and could not remove {})", left.join(", ")));
                }
                Err(msg)
            }
        }
    }

    /// Remove what is still staged; the ones that could not be removed (a file that is not there is
    /// removed already).
    fn discard(self) -> Vec<String> {
        self.staged
            .iter()
            .filter_map(|(part, _)| match std::fs::remove_file(part) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Some(format!("{}: {e}", part.display())),
                _ => None,
            })
            .collect()
    }
}

/// Move the staged `part` onto `target`, replacing what is there; a target that is a symbolic link
/// is replaced through the link, as an export has always written through one, also when the link
/// leads to another disk or share (where a rename can't go: [`move_across`]).
fn replace(guard: &OriginalGuard, part: &Path, target: &Path) -> Result<(), String> {
    let through = match std::fs::symlink_metadata(target) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(target).ok(),
        _ => None,
    };
    let Some(dest) = through.as_deref() else {
        return std::fs::rename(part, target).map_err(|e| format!("{}: {e}", target.display()));
    };
    if std::fs::rename(part, dest).is_ok() {
        return Ok(());
    }
    move_across(guard, part, dest).map_err(|e| format!("{}: {e}", target.display()))
}

/// Put the staged `part` in place of `dest` when a rename can't (another file system): copied to a
/// hidden `.<file>.part` beside `dest` (never one of the library's originals), which then takes
/// `dest`'s place in one step, so `dest` is whole or as it was; `part` is removed.
fn move_across(guard: &OriginalGuard, part: &Path, dest: &Path) -> Result<(), String> {
    let file = dest.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let near = dest.with_file_name(format!(".{file}.part"));
    guard.check(&near)?;
    if let Err(e) = std::fs::copy(part, &near).and_then(|_| std::fs::rename(&near, dest)) {
        let _ = std::fs::remove_file(&near);
        return Err(e.to_string());
    }
    std::fs::remove_file(part).map_err(|e| format!("the file is in place, but {} could not be removed: {e}", part.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A default name is made with the app's one file-name rule and length rule, and always passes
    /// the check an asked-for name gets; the two agree on every name (a name the check takes as it
    /// is, the default keeps as it is).
    #[test]
    fn a_default_name_is_made_safe_and_agrees_with_the_check() {
        for (raw, made) in [
            ("Trip 2026", "Trip 2026"),
            ("Trip (2024).v2", "Trip (2024).v2"),
            ("  Trip  ", "Trip"),
            ("  ", "Slideshow"),
            ("", "Slideshow"),
            ("...", "Slideshow"),
            ("a/b:c", "a_b_c"),
            ("tab\there", "tab_here"),
            (".hidden", "hidden"),
            ("trailing.", "trailing"),
            ("Con", "Con_"),
            ("nul.txt", "nul_.txt"),
            ("COM1", "COM1_"),
            ("lpt9", "lpt9_"),
            ("COM0", "COM0"),
            ("console", "console"),
            ("../../etc/passwd", "_.._etc_passwd"),
        ] {
            assert_eq!(default_name(raw), made, "{raw:?}");
        }
        let max = "x".repeat(MAX_NAME_BYTES);
        let long_cjk = "日".repeat(100); // 300 bytes
        let long_mixed = format!("{}é", "é".repeat(150));
        let mut corpus: Vec<String> = ["Show", "a b", "été", "-x-", "x.y.z", "CON ", " con", "Nul.", "aux.x.y", "a\u{7}b", "日本語", "\u{202e}rtl"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        corpus.extend([max.clone(), format!("{max}x"), long_cjk, long_mixed]);
        corpus.extend([
            "x".repeat(MAX_NAME_BYTES - 1),
            "é".repeat(MAX_NAME_BYTES / 2),
            "é".repeat(MAX_NAME_BYTES / 2 + 1),
            "é".repeat(MAX_NAME_BYTES),
        ]);
        for raw in &corpus {
            let made = default_name(raw);
            assert!(made.len() <= MAX_NAME_BYTES, "{raw:?}: {} bytes", made.len());
            assert_eq!(checked_name(&made).as_deref(), Ok(made.as_str()), "a default always passes the check: {raw:?} → {made:?}");
            if let Ok(exact) = checked_name(raw) {
                assert_eq!(made, exact, "a name the check takes is kept as it is: {raw:?}");
            }
        }
        // the byte limit: at, one below, one above; cut at a character boundary, never inside one
        assert_eq!(default_name(&max), max);
        assert_eq!(default_name(&format!("{max}x")), max, "one above is cut");
        assert_eq!(default_name(&"é".repeat(MAX_NAME_BYTES)).len(), MAX_NAME_BYTES - 1, "117 two-byte characters = 234 bytes");
        assert_eq!(default_name(&"日".repeat(100)).chars().count(), MAX_NAME_BYTES / 3);
    }

    /// The limit is the engine's own stem rule for a three-letter extension, not a second number.
    #[test]
    fn the_name_limit_is_the_engines_stem_rule() {
        assert_eq!(lcc_engine::rename::cap_stem_bytes("x".repeat(400), 3).0.len(), MAX_NAME_BYTES);
        assert_eq!(MAX_NAME_BYTES, 235);
    }

    /// An export is counted for its memory: a PDF (every page kept) and a movie (its copies of a frame) more than a
    /// JPEG sequence, refused one byte under its figure and accepted at it.
    #[test]
    fn an_export_is_held_to_the_memory_budget() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(3).map(|p| p.id).collect();
        let s = Settings::default();
        let dir = std::env::temp_dir().join("lcc-slideshow-memory-test");
        let stills = prepare(&mut session, &ids, &s, 640, 480, 85, &dir, "show", "").unwrap();
        let pdf = prepare_pdf(&mut session, &ids, &s, 640, 480, 85, &dir, "show", "").unwrap();
        let movie = prepare_video(&mut session, &ids, &s, 640, 480, 85, 24, VideoFormat::H264, &dir, "show", "").unwrap();
        let (a, b, c) = (export_need(&stills), export_need(&pdf), export_need(&movie));
        assert!(a > 0 && b > a && c > a, "stills {a}, pdf {b}, movie {c}");
        drop((stills, pdf, movie));
        session.job_memory_override = Some(a - 1);
        let e = prepare(&mut session, &ids, &s, 640, 480, 85, &dir, "show", "").err().unwrap();
        assert!(matches!(e, PrepareError::Refusal(_)), "{e:?}");
        let e = e.into_message(MEMORY_WHAT, MEMORY_SHRINK);
        assert!(e.contains("this slideshow export") && e.contains("choose fewer photos"), "{e}");
        session.job_memory_override = Some(a);
        assert!(prepare(&mut session, &ids, &s, 640, 480, 85, &dir, "show", "").is_ok(), "at the figure");
        session.job_memory_override = Some(b - 1);
        assert!(prepare_pdf(&mut session, &ids, &s, 640, 480, 85, &dir, "show", "").is_err(), "a PDF needs more than a sequence");
        session.job_memory_override = Some(b);
        assert!(prepare_pdf(&mut session, &ids, &s, 640, 480, 85, &dir, "show", "").is_ok(), "a PDF at its figure");
        session.job_memory_override = Some(c - 1);
        assert!(prepare_video(&mut session, &ids, &s, 640, 480, 85, 24, VideoFormat::H264, &dir, "show", "").is_err(), "a movie one byte under");
        session.job_memory_override = Some(c);
        assert!(prepare_video(&mut session, &ids, &s, 640, 480, 85, 24, VideoFormat::H264, &dir, "show", "").is_ok(), "a movie at its figure");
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
            assert!(!e.to_string().is_empty(), "{bad}");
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
        // the limit is in bytes: at it, one below it, one above it
        assert!(checked_name(&"x".repeat(MAX_NAME_BYTES - 1)).is_ok());
        assert!(checked_name(&"x".repeat(MAX_NAME_BYTES)).is_ok());
        assert!(checked_name(&"x".repeat(MAX_NAME_BYTES + 1)).unwrap_err().contains("too long"));
        assert!(checked_name(&format!("{}x", "é".repeat(MAX_NAME_BYTES / 2))).is_ok(), "235 bytes");
        assert!(checked_name(&"é".repeat(MAX_NAME_BYTES / 2 + 1)).unwrap_err().contains("too long"), "236 bytes");
        // a name the app's file-name rule would change is refused, including what the old copy let through
        for bad in [".hidden", "..x", " a.", "a. ", "x\u{7f}y"] {
            assert!(checked_name(bad).is_err(), "{bad:?}");
        }
        assert!(checked_name(".hidden").is_err(), "a leading dot hides the file on macOS and Linux");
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
                    assert!(e.to_string().contains("movie frame"), "{w}×{h}: {e}");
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
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("Show-001.jpg"), b"EARLIER").unwrap();
        let p = match prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &out, "Show", "") {
            Ok(p) => p,
            Err(e) => panic!("the photo is only found unreadable when it is rendered: {e}"),
        };
        let e = p.run(&mut |_, _| true).unwrap_err();
        assert!(e.contains("broken-photo.jpg"), "names the photo: {e}");
        assert_eq!(listing(&out), ["Show-001.jpg"], "the frames of the photos before it are removed, the file that was there is not");
        assert_eq!(std::fs::read(out.join("Show-001.jpg")).unwrap(), b"EARLIER");
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 1 photo, 160 × 90, into `dir`; the demo session's first photo id.
    fn one_photo(session: &mut Session) -> Vec<PhotoId> {
        session.catalog.photos().take(1).map(|p| p.id).collect()
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> =
            std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect()).unwrap_or_default();
        v.sort();
        v
    }

    /// A name at the limit exports (the frame number, the hidden `.part` name and the movie writer's
    /// own `.partial` all fit 255 bytes); one byte more is refused before anything is written.
    #[test]
    fn a_name_at_the_limit_exports_and_one_past_it_is_refused() {
        let mut session = Session::with_demo();
        let ids = one_photo(&mut session);
        let dir = temp("maxname");
        let name = "n".repeat(MAX_NAME_BYTES);
        let p = prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, &name, "").unwrap();
        let files = p.run(&mut |_, _| true).unwrap();
        assert_eq!(listing(&dir), vec![format!("{name}-001.jpg")], "{files:?}");
        let p = prepare_pdf(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, &name, "").unwrap();
        p.run(&mut |_, _| true).unwrap();
        assert!(listing(&dir).contains(&format!("{name}.pdf")));
        assert!(
            prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, &format!("{name}n"), "")
                .map(|_| ())
                .unwrap_err()
                .to_string()
                .contains("too long")
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Output names come from one function: the files a run reports, the files it writes and the
    /// ones it checks against the originals are the same list.
    #[test]
    fn the_targets_are_the_files_written() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(2).map(|p| p.id).collect();
        let mut s = Settings::default();
        s.titles.intro.enabled = true;
        s.titles.ending.enabled = true;
        let dir = temp("targets");
        let mut kinds = vec![
            prepare(&mut session, &ids, &s, 160, 90, 85, &dir, "A b", "").unwrap(),
            prepare_pdf(&mut session, &ids, &s, 160, 90, 85, &dir, "A b", "").unwrap(),
        ];
        kinds.push(prepare_video(&mut session, &ids, &s, 128, 72, 70, 5, VideoFormat::ProRes, &dir, "A b", "").unwrap());
        for p in kinds {
            let wanted: Vec<String> = p.targets().iter().map(|t| t.display().to_string()).collect();
            assert!(!wanted.is_empty());
            let files = p.run(&mut |_, _| true).unwrap();
            assert_eq!(files, wanted);
            for f in &files {
                assert!(Path::new(f).is_file(), "{f}");
            }
        }
        // nothing else is left: no `.part`, no `.partial`
        assert_eq!(listing(&dir), ["A b-001.jpg", "A b-002.jpg", "A b-003.jpg", "A b-004.jpg", "A b.mov", "A b.pdf"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A re-export that is stopped, or fails, leaves the earlier export as it was (the old frames
    /// were deleted along with the new ones), and a finished one replaces it and says so.
    #[test]
    fn a_failed_or_stopped_reexport_keeps_the_earlier_files_and_a_finished_one_replaces_them() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(3).map(|p| p.id).collect();
        let dir = temp("reexport");
        let first = prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, "Show", "").unwrap();
        assert!(first.replaced().is_empty() && first.stale_frames().is_empty(), "nothing there yet");
        first.run(&mut |_, _| true).unwrap();
        let before: Vec<Vec<u8>> = (1..=3).map(|k| std::fs::read(dir.join(format!("Show-00{k}.jpg"))).unwrap()).collect();
        // an earlier, longer set left a frame; a file of another name is not touched
        std::fs::write(dir.join("Show-004.jpg"), b"EARLIER").unwrap();
        std::fs::write(dir.join("Show-extra.jpg"), b"OTHER").unwrap();
        std::fs::write(dir.join("Show-12.jpg"), b"OTHER").unwrap();
        let mut other = Settings::default();
        other.backdrop.color = [200, 0, 0];

        // stopped after two frames
        let p = prepare(&mut session, &ids, &other, 160, 90, 85, &dir, "Show", "").unwrap();
        assert_eq!(p.replaced().len(), 3);
        let e = p.run(&mut |done, _| done < 2).unwrap_err();
        assert!(e.contains("cancelled"), "{e}");
        for (k, b) in before.iter().enumerate() {
            assert_eq!(&std::fs::read(dir.join(format!("Show-00{}.jpg", k + 1))).unwrap(), b, "frame {} is as it was", k + 1);
        }
        assert_eq!(
            listing(&dir),
            ["Show-001.jpg", "Show-002.jpg", "Show-003.jpg", "Show-004.jpg", "Show-12.jpg", "Show-extra.jpg"],
            "no .part is left"
        );

        // finished: replaced, and the longer set's tail is reported, not deleted
        let p = prepare(&mut session, &ids, &other, 160, 90, 85, &dir, "Show", "").unwrap();
        assert_eq!(p.replaced(), (1..=3).map(|k| dir.join(format!("Show-00{k}.jpg")).display().to_string()).collect::<Vec<_>>());
        assert_eq!(
            p.stale_frames(),
            vec![dir.join("Show-004.jpg").display().to_string()],
            "only a numbered frame past the end, not Show-12 or Show-extra"
        );
        p.run(&mut |_, _| true).unwrap();
        assert_ne!(std::fs::read(dir.join("Show-001.jpg")).unwrap(), before[0], "the new frame is there");
        assert_eq!(std::fs::read(dir.join("Show-004.jpg")).unwrap(), b"EARLIER");
        // a PDF and a movie have no tail and no frames to leave
        let p = prepare_pdf(&mut session, &ids, &other, 160, 90, 85, &dir, "Show", "").unwrap();
        assert!(p.stale_frames().is_empty() && p.replaced().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    /// The up-front check is the first thing a run does: with a later target being an original, the
    /// earlier file of the same set is untouched and nothing was rendered (no progress call), where
    /// the write of the frame before it used to happen first and be removed again.
    #[test]
    fn the_originals_are_checked_before_anything_is_rendered_or_replaced() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(2).map(|p| p.id).collect();
        let dir = temp("precheck");
        std::fs::write(dir.join("Show-001.jpg"), b"EARLIER").unwrap();
        let orig = dir.join("Show-002.jpg");
        std::fs::write(&orig, b"ORIGINAL").unwrap();
        add_original(&mut session, &orig, 7);
        let p = prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, "Show", "").unwrap();
        let mut calls = 0;
        let e = p
            .run(&mut |_, _| {
                calls += 1;
                true
            })
            .unwrap_err();
        assert!(e.contains("original") && e.contains("Show-002.jpg"), "{e}");
        assert_eq!(calls, 0, "nothing was rendered");
        assert_eq!(std::fs::read(dir.join("Show-001.jpg")).unwrap(), b"EARLIER");
        assert_eq!(listing(&dir), ["Show-001.jpg", "Show-002.jpg"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A target that becomes one of the library's originals while the export runs (a link made
    /// after the first check; a movie takes minutes) is caught when the files are put in place:
    /// nothing is replaced, the original is as it was, and no staged file is left. Without the second
    /// check the file would be written through the link onto the original.
    #[cfg(unix)]
    #[test]
    fn a_target_that_becomes_an_original_during_the_run_is_not_written() {
        let mut session = Session::with_demo();
        let ids: Vec<PhotoId> = session.catalog.photos().take(2).map(|p| p.id).collect();
        let dir = temp("swapped");
        let orig = dir.join("elsewhere.jpg");
        std::fs::write(&orig, b"ORIGINAL").unwrap();
        add_original(&mut session, &orig, 8);
        std::fs::write(dir.join("Show-001.jpg"), b"EARLIER").unwrap();

        let stills = prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, "Show", "").unwrap();
        let link = dir.join("Show-002.jpg");
        let target = orig.clone();
        let e = stills
            .run(&mut |done, _| {
                if done == 1 {
                    std::os::unix::fs::symlink(&target, &link).unwrap();
                }
                true
            })
            .unwrap_err();
        assert!(e.contains("original") && e.contains("Show-002.jpg"), "{e}");
        assert_eq!(std::fs::read(&orig).unwrap(), b"ORIGINAL");
        assert_eq!(std::fs::read(dir.join("Show-001.jpg")).unwrap(), b"EARLIER", "the first frame was not put in place either");
        assert_eq!(listing(&dir), ["Show-001.jpg", "Show-002.jpg", "elsewhere.jpg"]);

        // a movie: the same, for its one file
        let video = prepare_video(&mut session, &ids[..1], &Settings::default(), 64, 64, 70, 1, VideoFormat::H264, &dir, "Movie", "").unwrap();
        let link = dir.join("Movie.mp4");
        let e = video
            .run(&mut |_, _| {
                let _ = std::fs::remove_file(&link);
                std::os::unix::fs::symlink(&target, &link).unwrap();
                true
            })
            .unwrap_err();
        assert!(e.contains("original") && e.contains("Movie.mp4"), "{e}");
        assert_eq!(std::fs::read(&orig).unwrap(), b"ORIGINAL");
        assert_eq!(listing(&dir), ["Movie.mp4", "Show-001.jpg", "Show-002.jpg", "elsewhere.jpg"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A target that is a link to a file elsewhere (not an original) is written through the link:
    /// the link stays a link and the file it leads to gets the export.
    #[cfg(unix)]
    #[test]
    fn a_linked_target_is_replaced_through_the_link() {
        let mut session = Session::with_demo();
        let ids = one_photo(&mut session);
        let (dir, away) = (temp("linked"), temp("linked-away"));
        let real = away.join("real.jpg");
        std::fs::write(&real, b"EARLIER").unwrap();
        let link = dir.join("Show-001.jpg");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let p = prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, "Show", "").unwrap();
        p.run(&mut |_, _| true).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link is still a link");
        assert_ne!(std::fs::read(&real).unwrap(), b"EARLIER", "the file it leads to was replaced");
        assert_eq!((listing(&dir), listing(&away)), (vec!["Show-001.jpg".to_string()], vec!["real.jpg".to_string()]));
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(away);
    }

    /// Where a rename can't reach the link's file (another disk or share), the staged file is
    /// copied beside it and put in place there: the file is replaced whole, nothing staged is left
    /// in either folder, and a missing staged file leaves what was there as it was.
    #[test]
    fn a_staged_file_is_moved_across_to_a_file_a_rename_cannot_reach() {
        let (dir, away) = (temp("across"), temp("across-away"));
        let (part, dest) = (dir.join(".Show-001.jpg.part"), away.join("real.jpg"));
        std::fs::write(&part, b"NEW").unwrap();
        std::fs::write(&dest, b"EARLIER").unwrap();
        let guard = OriginalGuard::default();
        move_across(&guard, &part, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"NEW");
        assert_eq!((listing(&dir), listing(&away)), (Vec::<String>::new(), vec!["real.jpg".to_string()]));
        // nothing staged to copy: an error, and the file is as it was
        assert!(move_across(&guard, &part, &dest).is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"NEW");
        assert_eq!(listing(&away), ["real.jpg"]);
        let _ = std::fs::remove_dir_all(dir);
        let _ = std::fs::remove_dir_all(away);
    }

    /// A staged file that can't be removed after a failure is said, not dropped.
    #[cfg(unix)]
    #[test]
    fn a_staged_file_that_cannot_be_removed_is_named_in_the_error() {
        let mut session = Session::with_demo();
        let ids = one_photo(&mut session);
        let dir = temp("stuck");
        // a folder where the staged file goes: the write fails, and so does the removal
        std::fs::create_dir_all(dir.join(".Show-001.jpg.part").join("inner")).unwrap();
        let p = prepare(&mut session, &ids, &Settings::default(), 160, 90, 85, &dir, "Show", "").unwrap();
        let e = p.run(&mut |_, _| true).unwrap_err();
        assert!(e.contains("could not remove") && e.contains(".Show-001.jpg.part"), "{e}");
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
