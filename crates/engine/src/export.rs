//! Export: encode a rendered image to JPEG / PNG / TIFF / WebP / AVIF / JPEG XL (or copy the original / write a
//! DNG, each with the edits in XMP) in sRGB, Display P3, Adobe RGB
//! (1998) compatible, ProPhoto RGB or Rec. 2020 with an embedded ICC profile we generate from the
//! published primaries and curves, optional output sharpening and a JPEG file-size limit. Pure (bytes in, bytes out) so the desktop
//! app, CLI, MCP and the web build share it; writing the file is the caller's job.

use lcc_codecs::{ChromaSubsampling, EncodeImage, EncodeMeta, JxlColour, JxlOptions, NamedSpace, Samples, encode, icc};
pub use lcc_codecs::{JxlEffort, TiffCompression};
use lcc_meta::{DateTime, Metadata};
pub use lcc_pipeline::{DeepImage, DeepSamples, OutputDepth, OutputSpace};
use lcc_raster::{MIN_SHARPEN_SIGMA, Plane, Rgba8, SharpenMedium, SharpenStrength};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

/// Under `<PREFIX>_PROFILE`: print how long the step since the last lap took (`t` restarts),
/// with the thread and the time since the first lap (photos side by side overlap or queue).
/// The stage meter ([`lcc_pipeline::meter`]) records each lap as stage `export <what>`.
fn lap(what: &str, t: &mut Option<web_time::Instant>) {
    static EPOCH: std::sync::OnceLock<web_time::Instant> = std::sync::OnceLock::new();
    if let Some(t) = t {
        let now = web_time::Instant::now();
        let took = now.saturating_duration_since(*t);
        if lcc_pipeline::meter::on() {
            lcc_pipeline::meter::add(&format!("export {what}"), took);
        }
        if lcc_pipeline::profiling() {
            let at = now.duration_since(*EPOCH.get_or_init(|| *t)).as_secs_f64();
            let thread = std::thread::current();
            eprintln!("  export {what}: {:.1} ms [{} at {at:.1} s]", took.as_secs_f64() * 1e3, thread.name().unwrap_or("main"));
        }
        *t = now;
    }
}

/// The error of a photo whose export was cancelled before it was done ([`PreparedExport::run_until`]).
pub const CANCELLED: &str = "export cancelled";

/// How much of an Original's (or a DNG export's) file is read between two cancel checks.
const SOURCE_READ_CHUNK: u64 = 8 << 20;

/// An Original export of a file this large or larger is copied file to file when it is written ([`Exported::copy_of`])
/// rather than read into memory, when nothing in the file has to be checked first (#1662).
/// (Tests use a smaller size so they don't write hundreds of megabytes; [`SOURCE_READ_CHUNK`]'s tests stay below it.)
const ORIGINAL_COPY_FROM: u64 = if cfg!(test) { 32 << 20 } else { 256 << 20 };

/// Why an export of a file as it is must read the file to check the location it holds: the one list of reasons.
/// [`location_reasons`] decides which apply, and the Original branch of a run ([`PreparedExport::run`]) walks what it
/// returns and does what each reason says, so a reason is never one the file is read for and then not checked. (A test
/// walks [`LocationReason::ALL`] with a file too large to be copied unread.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LocationReason {
    /// The file must not carry a location: Remove Location, or a photo inside a private place.
    Removed,
    /// The library has private places its own position could be in.
    PrivatePlaces,
    /// The position was cleared in the library: the copy must not bring it back.
    Cleared,
}

impl LocationReason {
    /// Every reason, in the order the Original branch checks them (the stricter first).
    pub(crate) const ALL: [Self; 3] = [Self::Removed, Self::PrivatePlaces, Self::Cleared];
}

/// The reasons an export of a file as it is must read it: one that must not carry a location, private places its own
/// position could be in, a position cleared in the library.
pub(crate) fn location_reasons(remove_location: bool, gps_cleared: bool, private_places: &[lcc_geo::SavedLocation]) -> Vec<LocationReason> {
    LocationReason::ALL
        .into_iter()
        .filter(|reason| match reason {
            LocationReason::Removed => remove_location,
            LocationReason::PrivatePlaces => !private_places.is_empty(),
            LocationReason::Cleared => gps_cleared,
        })
        .collect()
}

/// Whether an export of a file as it is must read it ([`location_reasons`] has one).
fn reads_for_location(remove_location: bool, gps_cleared: bool, private_places: &[lcc_geo::SavedLocation]) -> bool {
    !location_reasons(remove_location, gps_cleared, private_places).is_empty()
}

/// Whether an Original export of `path` is copied file to file ([`ORIGINAL_COPY_FROM`]): from this computer's disk, as
/// it is (not re-encoded as DNG), with no location check that reads the file ([`reads_for_location`]).
fn copies_original(path: &str, read_by_host: bool, dng: bool, location_checked: bool) -> bool {
    !read_by_host && !dng && !location_checked && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() >= ORIGINAL_COPY_FROM)
}

/// The whole file at `path` (the source of an Original or DNG export), read in
/// [`SOURCE_READ_CHUNK`] pieces with `check` before each, so a cancelled export stops within a
/// large file (a movie) rather than after it. Its buffer is reserved for the file's size
/// fallibly ([`source_buffer`]): a file larger than memory allows is an error, not an abort.
pub(crate) fn read_source_file(path: &str, check: &dyn Fn() -> Result<(), String>) -> Result<Vec<u8>, String> {
    use std::io::Read;
    // a plain file only: a pipe would be waited on for ever
    let (mut f, len) = lcc_readcap::open_read(std::path::Path::new(path), lcc_readcap::Follow::Links).map_err(|e| format!("{path}: {e}"))?;
    let mut bytes = source_buffer(path, len)?;
    loop {
        check()?;
        let n = (&mut f).take(SOURCE_READ_CHUNK).read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
        if let Some(why) = size_changed(len, bytes.len() as u64, n == 0) {
            return Err(per_file(&path, &why));
        }
        if n == 0 {
            return Ok(bytes);
        }
    }
}

/// Why a source of `len` bytes, of which `got` have been read (all there is, when `at_end`), can't be exported: another
/// program is writing it, and what was read is not the file.
fn size_changed(len: u64, got: u64, at_end: bool) -> Option<&'static str> {
    if got > len {
        Some(lcc_brand::msgid("the file grew while it was being exported; export it again"))
    } else if at_end && got < len {
        Some(lcc_brand::msgid("the file got shorter while it was being exported; export it again"))
    } else {
        None
    }
}

/// An export's reason `why` about the photo, file or parameter `name`, kept so that a frontend can show the reason translated.
fn per_file(name: &dyn std::fmt::Display, why: &dyn std::fmt::Display) -> String {
    crate::said::message("{name}: {why}", &[("name", name), ("why", why)])
}

/// A render's reason `why` with the photo's file `name` before it, unless the reason already starts with that name (as
/// Denoise's and the export's size refusals do).
pub(crate) fn naming(name: &str, why: String) -> String {
    match why.strip_prefix(name) {
        Some(rest) if rest.starts_with(": ") => why,
        _ => per_file(&name, &why),
    }
}

/// The folder of `path`, made (with its parents) if it is not there: the one place a writer makes the folder of a file
/// it is about to write. A path with no folder part (a bare file name, the root) needs none. A folder that can't be
/// made (a file stands where a folder should, no permission) is an error naming the folder.
pub(crate) fn ensure_parent(path: &std::path::Path) -> Result<(), String> {
    match path.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(dir) => std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display())),
        None => Ok(()),
    }
}

/// Copy the `len`-byte file `src` to `dest` (its folder made if needed) as the byte writers write ([`write_file`], or
/// with `new` [`write_file_new`]), for a file too large to hold in memory (a large Original, a movie from another
/// volume). It is staged under a temp name nothing else has, so a failure leaves `dest` as it was; a link at `dest` is
/// written through and a replaced file keeps its permissions and tags; the copy takes none of the source's. `stop()` is
/// asked before each [`SOURCE_READ_CHUNK`]: a cancelled copy is [`CANCELLED`] and leaves nothing. A source that is not
/// `len` bytes ([`size_changed`]) is an error. `Ok(false)`: `new`, and the name is taken.
pub(crate) fn copy_file(src: &std::path::Path, len: u64, dest: &str, new: bool, stop: &dyn Fn() -> bool) -> Result<bool, String> {
    use lcc_catalog::safe_file::{write_atomic_nosync_with, write_new_nosync_with};
    let d = std::path::Path::new(dest);
    ensure_parent(d)?;
    let mut fill = |w: &mut dyn std::io::Write| pour(src, len, w, stop);
    let done = if new { write_new_nosync_with(d, &mut fill) } else { write_atomic_nosync_with(d, &mut fill) };
    match done {
        Ok(()) => Ok(true),
        Err(e) if new && e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        // (the bare word when nothing else went wrong: the batch then ends as cancelled)
        Err(e) if e.to_string() == CANCELLED => Err(CANCELLED.to_string()),
        Err(e) => Err(per_file(&dest, &e)),
    }
}

/// [`copy_file`]'s bytes: `src` into `w`, a chunk at a time by the engine's one chunked copy
/// ([`crate::import_move::copy_in_chunks_checked`]: also what an import and a rename copy with, and the one that tells
/// the I/O scheduler how far a copy is). `stop()` is asked before each chunk; a source that grows past `len` ends the
/// copy at the next chunk, and one that ends short of it is an error ([`size_changed`]).
fn pour(src: &std::path::Path, len: u64, w: &mut dyn std::io::Write, stop: &dyn Fn() -> bool) -> std::io::Result<()> {
    use std::io::{Error, Read};
    /// A source whose read errors name it.
    struct Named<'a, R>(R, &'a std::path::Display<'a>);
    impl<R: Read> Read for Named<'_, R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            self.0.read(buf).map_err(|e| Error::new(e.kind(), format!("{}: {e}", self.1)))
        }
    }
    let name = src.display();
    let (f, _) = lcc_readcap::open_read(src, lcc_readcap::Follow::Links).map_err(|e| Error::other(format!("{name}: {e}")))?;
    let got = crate::import_move::copy_in_chunks_checked(&mut Named(f, &name), w, &mut |got| {
        if stop() {
            return Err(Error::other(CANCELLED));
        }
        match size_changed(len, got, false) {
            Some(why) => Err(Error::other(per_file(&name, &why))),
            None => Ok(()),
        }
    })?;
    match size_changed(len, got, true) {
        Some(why) => Err(Error::other(per_file(&name, &why))),
        None => Ok(()),
    }
}

/// An empty buffer with room for a `len`-byte file at `path`, or an error saying the file is too
/// large to export from memory, when that room can't be had.
fn source_buffer(path: &str, len: u64) -> Result<Vec<u8>, String> {
    let too_large = || {
        crate::said::message(
            lcc_brand::msgid("{path}: the file ({size} GB) is too large to export from memory here"),
            &[("path", &path), ("size", &format!("{:.1}", len as f64 / 1e9))],
        )
    };
    let n = usize::try_from(len).map_err(|_| too_large())?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(n).map_err(|_| too_large())?;
    Ok(bytes)
}

/// A clock for [`lap`] when profiling or metering (never read otherwise: `Instant::now` panics on wasm32).
fn lap_clock() -> Option<web_time::Instant> {
    (lcc_pipeline::profiling() || lcc_pipeline::meter::on()).then(web_time::Instant::now)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    #[default]
    Jpeg,
    Png,
    Tiff,
    /// A flat PSD (8/16-bit, no layers): what an image editor such as PhotoCraft saves back to.
    Psd,
    Webp,
    Avif,
    /// JPEG XL: lossy (VarDCT) or lossless, 8/16-bit, HDR as Rec. 2020 PQ.
    Jxl,
    /// The original file, unchanged, with an XMP sidecar holding the edits.
    Original,
    /// A DNG of the raw data (raw photos only), the edits embedded as XMP.
    Dng,
    /// Render to DNG: a linear DNG (16-bit float) of the rendered photo, the edit baked in.
    RenderedDng,
    /// OpenEXR: scene-linear half or float, linear Rec. 2020 or ACEScg primaries ([`ExrPrimaries`]).
    Exr,
}

const NAMES_OF_ALL: [&str; 11] = {
    let mut out = [""; 11];
    let mut i = 0;
    while i < ExportFormat::ALL.len() {
        out[i] = ExportFormat::ALL[i].name();
        i += 1;
    }
    out
};

/// What the extension of an export's file name picks: a still format, or (`.mp4`, `.mov`) a movie format for a video
/// clip. The one reading of "the extension names the format" for the command line's `render -o` and the headless
/// `export` with a `path`, so they agree on what each extension means and on refusing one that means nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExtensionPick {
    Still(ExportFormat),
    Movie(crate::export_video::VideoFormat),
}

impl ExtensionPick {
    /// What the extension of `path` names (any case; the dots of a folder name are not an extension); `None` for no
    /// extension or one that names nothing exported.
    pub fn of(path: &str) -> Option<Self> {
        let ext = std::path::Path::new(path).extension()?.to_str()?;
        match (ExportFormat::parse(ext), crate::export_video::VideoFormat::parse(ext)) {
            (Some(f), _) => Some(Self::Still(f)),
            (None, Some(v)) => Some(Self::Movie(v)),
            (None, None) => None,
        }
    }

    /// The refusal for a `path` whose extension picks nothing, naming every extension that does (built from the
    /// formats, so a new one is listed) and `or_name_it`: how the caller can name the format instead.
    pub fn refusal(path: &str, or_name_it: &str) -> String {
        let mut exts: Vec<&str> = Vec::new();
        for ext in ExportFormat::ALL
            .iter()
            .map(|f| f.extension())
            .chain([crate::export_video::VideoFormat::H264, crate::export_video::VideoFormat::ProRes].map(|v| v.extension()))
        {
            if !ext.is_empty() && !exts.contains(&ext) {
                exts.push(ext);
            }
        }
        let list = exts.iter().map(|e| format!(".{e}")).collect::<Vec<_>>().join(" ");
        format!("{path}: unknown extension (use {list} or {or_name_it})")
    }
}

/// The primaries of an OpenEXR export (the samples are always linear).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExrPrimaries {
    /// Linear Rec. 2020 (D65), the pipeline's working primaries.
    #[default]
    Rec2020,
    /// ACEScg (ACES AP1 primaries, ACES white), the VFX working space.
    #[serde(rename = "acescg")]
    AcesCg,
}

impl ExrPrimaries {
    pub const NAMES: &[&str] = &["rec2020", "acescg"];
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "rec2020" | "rec.2020" | "bt2020" => Some(Self::Rec2020),
            "acescg" | "ap1" => Some(Self::AcesCg),
            _ => None,
        }
    }
    pub fn rgb_space(self) -> lcc_color::RgbSpace {
        match self {
            Self::Rec2020 => lcc_color::REC2020,
            Self::AcesCg => lcc_codecs::ACESCG,
        }
    }
}

impl ExportFormat {
    /// Every format, in the order messages and schemas list them. The one list: [`Self::NAMES`] is built from it, and a
    /// test checks it holds every variant, each name [`Self::parse`] reads back, and the spelling serde writes.
    pub const ALL: [ExportFormat; 11] =
        [Self::Jpeg, Self::Png, Self::Tiff, Self::Psd, Self::Webp, Self::Avif, Self::Jxl, Self::Exr, Self::Dng, Self::RenderedDng, Self::Original];

    /// The name of each format of [`Self::ALL`], as `to_json` writes it and a message or schema lists it (every one
    /// [`Self::parse`] reads under its own name, in any case).
    pub const NAMES: &'static [&'static str] = &NAMES_OF_ALL;

    /// This format's own name (what serde writes into a preset or `app.export` params).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
            Self::Tiff => "tiff",
            Self::Psd => "psd",
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Jxl => "jxl",
            Self::Original => "original",
            Self::Dng => "dng",
            Self::RenderedDng => "rendereddng",
            Self::Exr => "exr",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s.to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => Self::Jpeg,
            "png" => Self::Png,
            "tiff" | "tif" => Self::Tiff,
            "psd" => Self::Psd,
            "webp" => Self::Webp,
            "avif" => Self::Avif,
            "jxl" | "jpegxl" | "jpeg-xl" | "jpeg_xl" => Self::Jxl,
            "original" => Self::Original,
            "dng" => Self::Dng,
            "rendereddng" | "renderdng" | "render-dng" | "lineardng" => Self::RenderedDng,
            "exr" | "openexr" => Self::Exr,
            _ => return None,
        })
    }
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Tiff => "tif",
            Self::Psd => "psd",
            Self::Webp => "webp",
            Self::Avif => "avif",
            Self::Jxl => "jxl",
            // the original keeps its own extension (see `ExportOptions::file_name_for`)
            Self::Original => "",
            Self::Dng | Self::RenderedDng => "dng",
            Self::Exr => "exr",
        }
    }

    /// Formats that render pixels (everything but `Original` and `Dng`).
    pub fn is_rendered(self) -> bool {
        !matches!(self, Self::Original | Self::Dng)
    }

    /// Formats whose exports keep a transparent source's alpha (straight in PNG and WebP,
    /// associated in TIFF); the others composite it onto white (issue #2976).
    pub fn keeps_alpha(self) -> bool {
        self.caps().keeps_alpha
    }

    /// What the format does with bit depth, alpha and HDR: the one table every question about it is answered from
    /// ([`ExportOptions::effective_depth`], [`ExportOptions::bit_depths`], [`ExportOptions::hdr_output`],
    /// [`ExportOptions::gain_map`], [`ExportOptions::effective_space`], [`ExportFormat::keeps_alpha`], the stored
    /// `bitDepth` a format lacks, the encoders' alpha) (FX-236).
    fn caps(self) -> FormatCaps {
        use OutputDepth::{F32Linear, U8, U16};
        const D8: &[(u8, &str)] = &[(8, "8-bit")];
        match self {
            Self::Jpeg => FormatCaps { depths: D8, samples: |_| U8, keeps_alpha: false, hdr: HdrKind::GainMap, hdr_rec2020: false },
            Self::Webp => FormatCaps { depths: D8, samples: |_| U8, keeps_alpha: true, hdr: HdrKind::None, hdr_rec2020: false },
            Self::Original | Self::Dng => FormatCaps { depths: D8, samples: |_| U8, keeps_alpha: false, hdr: HdrKind::None, hdr_rec2020: false },
            Self::Png => FormatCaps {
                depths: &[(8, "8-bit"), (16, "16-bit")],
                samples: |d| if matches!(d, Some(16 | 32)) { U16 } else { U8 },
                keeps_alpha: true,
                hdr: HdrKind::Float,
                hdr_rec2020: true,
            },
            Self::Tiff => FormatCaps {
                depths: &[(16, "16-bit"), (8, "8-bit"), (32, "32-bit float")],
                samples: |d| match d {
                    Some(8) => U8,
                    Some(32) => F32Linear,
                    _ => U16,
                },
                keeps_alpha: true,
                hdr: HdrKind::FloatAt32,
                hdr_rec2020: false,
            },
            Self::Psd => FormatCaps {
                depths: &[(16, "16-bit"), (8, "8-bit")],
                samples: |d| if d == Some(8) { U8 } else { U16 },
                keeps_alpha: false,
                hdr: HdrKind::None,
                hdr_rec2020: false,
            },
            Self::RenderedDng => {
                FormatCaps { depths: &[(16, "16-bit float")], samples: |_| F32Linear, keeps_alpha: false, hdr: HdrKind::Float, hdr_rec2020: false }
            }
            Self::Exr => FormatCaps {
                depths: &[(16, "16-bit half float"), (32, "32-bit float")],
                samples: |_| F32Linear,
                keeps_alpha: false,
                hdr: HdrKind::Float,
                hdr_rec2020: false,
            },
            Self::Avif => FormatCaps {
                depths: &[(8, "8-bit"), (10, "10-bit")],
                samples: |d| if matches!(d, Some(10 | 16 | 32)) { U16 } else { U8 },
                keeps_alpha: false,
                hdr: HdrKind::GainMapOrFloat,
                hdr_rec2020: true,
            },
            Self::Jxl => FormatCaps {
                depths: &[(8, "8-bit"), (16, "16-bit")],
                samples: |d| if matches!(d, Some(10 | 16 | 32)) { U16 } else { U8 },
                keeps_alpha: false,
                hdr: HdrKind::GainMapOrFloat,
                hdr_rec2020: true,
            },
        }
    }
}

/// One row of [`ExportFormat::caps`].
struct FormatCaps {
    /// The bit depths the format offers (value, label); the first is its default.
    depths: &'static [(u8, &'static str)],
    /// The sample format a bit depth request is written with when the file is not HDR (a request the format doesn't
    /// offer falls back to the closest it writes).
    samples: fn(Option<u8>) -> OutputDepth,
    /// Whether the export keeps a transparent source's alpha.
    keeps_alpha: bool,
    /// How the format writes HDR, when asked.
    hdr: HdrKind,
    /// Whether an HDR file is written in Rec. 2020 (single layer; a gain map's base image stays in the ordinary space).
    hdr_rec2020: bool,
}

/// How a format writes HDR ([`FormatCaps::hdr`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum HdrKind {
    /// No HDR output: `hdr` is ignored.
    None,
    /// An SDR base image with a gain map, always (JPEG).
    GainMap,
    /// A float HDR render (PNG as PQ, OpenEXR, Render to DNG).
    Float,
    /// A float HDR render at 32 bits only (TIFF).
    FloatAt32,
    /// A gain map or a single HDR image, as [`ExportOptions::hdr_mode`] says (AVIF, JPEG XL).
    GainMapOrFloat,
}

/// How the output size is chosen (see [`Resize`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResizeMode {
    /// `value` = long edge in pixels.
    #[default]
    LongEdge,
    /// `value` = short edge in pixels.
    ShortEdge,
    /// `value` = width in pixels.
    Width,
    /// `value` = height in pixels.
    Height,
    /// Fit inside `value` wide × `height` tall as the photo stands: width ≤ `value`, height ≤
    /// `height` (Lightroom's "Width & Height").
    WidthHeight,
    /// Fit inside `value × height` pixels, whichever way round the photo is (long edge ≤ the
    /// larger; Lightroom's "Dimensions").
    Dimensions,
    /// `value` = megapixels.
    Megapixels,
    /// `value` = percent of the full size.
    Percent,
}

impl ResizeMode {
    /// Whether `value` is a number of pixels (else of megapixels or percent).
    fn counts_pixels(self) -> bool {
        !matches!(self, Self::Megapixels | Self::Percent)
    }

    /// Whether the size is a box: `value` by [`Resize::height`].
    fn is_box(self) -> bool {
        matches!(self, Self::WidthHeight | Self::Dimensions)
    }
}

/// Output size: a mode, its value(s) and whether smaller photos are left at their own size.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Resize {
    pub mode: ResizeMode,
    pub value: f32,
    pub height: u32,
    /// Never upscale past the photo's own (cropped) size.
    pub dont_enlarge: bool,
}

impl Default for Resize {
    fn default() -> Self {
        Self { mode: ResizeMode::LongEdge, value: 2048.0, height: 2048, dont_enlarge: true }
    }
}

/// The most pixels an export enlarged past its photo's own size can have: 512 megapixels, also
/// Lightroom's ceiling. A full-size or smaller export is never held to it.
/// It is the develop pipeline's own ceiling, one constant ([`lcc_pipeline::geometry::MAX_RENDER_PIXELS`]): an export that
/// asked for more or fewer pixels than the render allows would have its size scaled down silently by the render.
pub const MAX_ENLARGED_PIXELS: f64 = lcc_pipeline::geometry::MAX_RENDER_PIXELS;

/// Below this many bits per pixel a JPEG file-size limit can force a quality low enough to break
/// smooth areas such as skies into flat blocks: baseline JPEG degrades sharply between about 0.5
/// and 0.25 bits per pixel, where each 8×8 block keeps little more than its average. 1 MB is about
/// 0.2 over a 40 MP photo, and about 3 over 2048 px on the long edge. A caller *estimates* with
/// [`size_limit_is_tight`] before anything is encoded; an export *reports* the quality the limit
/// settled on ([`Exported::limit_quality`]).
pub const TIGHT_LIMIT_BITS_PER_PIXEL: f64 = 0.5;

/// Whether `limit_kb` leaves an output of `pixels` fewer than [`TIGHT_LIMIT_BITS_PER_PIXEL`].
pub fn size_limit_is_tight(limit_kb: u32, pixels: usize) -> bool {
    let px = pixels as f64;
    px > 0.0 && f64::from(limit_kb) * 8192.0 / px < TIGHT_LIMIT_BITS_PER_PIXEL
}

impl Resize {
    pub fn long_edge(px: u32) -> Self {
        Self { value: px as f32, ..Default::default() }
    }

    /// The scale the settings ask for, before the limits of [`Self::scale`].
    fn asked_scale(&self, w: f64, h: f64) -> f64 {
        let (w, h) = (w.max(1.0), h.max(1.0));
        let (long, short) = (w.max(h), w.min(h));
        let v = (self.value as f64).max(0.0);
        let k = match self.mode {
            ResizeMode::LongEdge => v / long,
            ResizeMode::ShortEdge => v / short,
            ResizeMode::Width => v / w,
            ResizeMode::Height => v / h,
            ResizeMode::WidthHeight => (v / w).min(self.height as f64 / h),
            ResizeMode::Dimensions => {
                let (a, b) = (v, self.height as f64);
                (a.max(b) / long).min(a.min(b) / short)
            }
            ResizeMode::Megapixels => (v * 1e6 / (w * h)).sqrt(),
            ResizeMode::Percent => v / 100.0,
        };
        if self.dont_enlarge { k.min(1.0) } else { k }
    }

    /// Whether a limit makes the output of a `w × h` photo smaller than the settings ask for (an export that says so).
    pub fn cut_by_limits(&self, w: f64, h: f64) -> bool {
        // (a size right on a limit computes to within rounding of it)
        self.asked_scale(w, h) > self.scale(w, h) * (1.0 + 1e-9)
    }

    /// Scale factor from a `w × h` (cropped, full-resolution) photo to the output.
    pub fn scale(&self, w: f64, h: f64) -> f64 {
        let (w, h) = (w.max(1.0), h.max(1.0));
        let (long, short) = (w.max(h), w.min(h));
        let k = self.asked_scale(w, h);
        // an enlargement stops at 512 megapixels (Lightroom's ceiling too): 20000 typed for 2000
        // with Don't Enlarge off asked for gigapixels, more memory than a computer has
        let k = k.min((MAX_ENLARGED_PIXELS / (w * h)).sqrt().max(1.0));
        // at least one pixel, at most the encoders' 65535 limit; the limit wins for a photo more
        // than 65535 times as long as it is short (where `clamp` would panic: min above max)
        k.max(1.0 / short).min(65_535.0 / long)
    }

    /// Whether only Don't Enlarge keeps a `w × h` (cropped, full-resolution, whole-pixel) photo at its own size:
    /// without it the file would be larger. A photo exactly the size asked for is not held back.
    pub fn held_back(&self, w: f64, h: f64) -> bool {
        let free = Resize { dont_enlarge: false, ..*self }.apply(w, h);
        self.dont_enlarge && (free.0 as f64 > w || free.1 as f64 > h)
    }

    /// Output size for a `w × h` (cropped, full-resolution) photo.
    pub fn apply(&self, w: f64, h: f64) -> (usize, usize) {
        let k = self.scale(w, h);
        (((w * k).round() as usize).max(1), ((h * k).round() as usize).max(1))
    }
}

/// What happens when an output file already exists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Conflict {
    /// Add `-2`, `-3`, … to the name.
    #[default]
    Unique,
    /// Replace a file from before the export; a name the export itself wrote gets a number.
    Overwrite,
    /// Leave the existing file and skip the photo; a name the export itself wrote gets a number (and is skipped
    /// when a file from before has that one).
    Skip,
}

/// Where a batch's files go (Lightroom Classic's Export To).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DestinationMode {
    /// One folder for the whole batch ([`Destination::dir`]).
    #[default]
    SpecificFolder,
    /// Each photo's own folder: the folder its original is in. A photo without one on disk (a
    /// demo photo, a photo in the browser's storage) or whose folder is gone gets an error.
    SameAsOriginal,
    /// Lightroom Classic's "Choose folder later": the app asks for the folder when the export
    /// starts (handy for presets). Once a folder is given it is one folder for the batch, as
    /// [`SpecificFolder`](Self::SpecificFolder); a host with no folder dialog needs `dir`.
    ChooseLater,
}

impl DestinationMode {
    /// `specificFolder` / `sameAsOriginal` / `chooseLater` (any case).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "specificfolder" => Some(Self::SpecificFolder),
            "sameasoriginal" => Some(Self::SameAsOriginal),
            "chooselater" => Some(Self::ChooseLater),
            _ => None,
        }
    }
}

/// `tiffCompression`: `none` / `lzw` / `zip` (also `deflate`) / `packBits` (any case), every
/// [`TiffCompression`] the encoder writes, so options written by [`ExportOptions::to_json`] read back.
pub fn tiff_compression(s: &str) -> Option<TiffCompression> {
    match s.trim().to_ascii_lowercase().as_str() {
        "none" => Some(TiffCompression::None),
        "lzw" => Some(TiffCompression::Lzw),
        "zip" | "deflate" => Some(TiffCompression::Deflate),
        "packbits" => Some(TiffCompression::PackBits),
        _ => None,
    }
}

/// `fit` with `width` + `height`: `dimensions` (either orientation fits the box: `false`) or
/// `widthHeight` (the width limited to `width`, the height to `height`: `true`), any case.
fn fit_bounds_each_edge(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "dimensions" => Some(false),
        "widthheight" => Some(true),
        _ => None,
    }
}

/// Why `name` can't be an export subfolder: it must be one plain folder name, created inside the
/// destination folder, never a path out of it (no `..`, no absolute path, no separator).
pub fn subfolder_problem(name: &str) -> Option<&'static str> {
    let t = name.trim();
    if t.is_empty() {
        return None;
    }
    if t.chars().any(|c| matches!(c, '/' | '\\' | ':') || c.is_control()) {
        return Some(lcc_brand::msgid("the subfolder must be one folder name, without `/`, `\\`, `:` or control characters"));
    }
    if t.chars().all(|c| c == '.') {
        return Some(lcc_brand::msgid("the subfolder can't be `.` or `..`"));
    }
    if t.len() > crate::rename::MAX_NAME_BYTES {
        return Some(lcc_brand::msgid("the subfolder name is longer than a file system takes (255 bytes)"));
    }
    // a name every file system takes: no character Windows refuses (`* ? " < > |`), no leading or trailing dot or space, and no
    // device name Windows reserves (`CON`, `NUL`, `COM1`…, also before a dot), as for a file name
    if portable_stem(t) != t {
        return Some(lcc_brand::msgid(
            "the subfolder can't hold `* ? \" < > |`, start or end with a dot or space, or be a reserved Windows name such as `CON` or `NUL`",
        ));
    }
    None
}

impl Conflict {
    /// `unique` / `overwrite` / `skip` (any case).
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "unique" => Some(Self::Unique),
            "overwrite" => Some(Self::Overwrite),
            "skip" => Some(Self::Skip),
            _ => None,
        }
    }
}

/// A named set of `app.export` params.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ExportPreset {
    pub name: String,
    pub params: serde_json::Value,
    /// Settings from an imported preset (e.g. Lightroom Classic `.lrtemplate`) that have no
    /// counterpart here and need to be configured manually.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmapped: Vec<String>,
    /// The group the preset sits in (empty: My presets). Built-in presets are grouped by
    /// [`builtin_group`]. Files written before groups existed have none and load into My presets.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group: String,
}

/// The group a built-in preset sits in.
pub fn builtin_group(name: &str) -> &'static str {
    match name {
        "JPEG (Large)" | "Full Resolution Master" => lcc_brand::msgid("Full size"),
        "Original + Settings" | "DNG" => lcc_brand::msgid("Originals"),
        _ => lcc_brand::msgid("Web and social"),
    }
}

/// The built-in groups, in the order shown.
pub const BUILTIN_GROUPS: [&str; 3] = [lcc_brand::msgid("Full size"), lcc_brand::msgid("Web and social"), lcc_brand::msgid("Originals")];

/// The built-in export presets (File → Export with Preset).
pub fn builtin_presets() -> Vec<ExportPreset> {
    let p = |name: &str, params: serde_json::Value| ExportPreset { name: name.into(), params, ..Default::default() };
    vec![
        p(lcc_brand::msgid("JPEG (Small)"), serde_json::json!({"format": "jpeg", "quality": 85, "longEdge": 2048, "colorSpace": "srgb"})),
        p(lcc_brand::msgid("JPEG (Large)"), serde_json::json!({"format": "jpeg", "quality": 92, "longEdge": 0, "colorSpace": "srgb"})),
        p(lcc_brand::msgid("Original + Settings"), serde_json::json!({"format": "original"})),
        p("DNG", serde_json::json!({"format": "dng"})),
        p(
            lcc_brand::msgid("Instagram Feed"),
            serde_json::json!({"format": "jpeg", "quality": 85, "longEdge": 1080, "colorSpace": "srgb", "sharpen": "screen"}),
        ),
        p(
            lcc_brand::msgid("Instagram Story / Reel"),
            serde_json::json!({"format": "jpeg", "quality": 85, "longEdge": 1920, "colorSpace": "srgb", "sharpen": "screen"}),
        ),
        p(
            lcc_brand::msgid("Web / Portfolio"),
            serde_json::json!({"format": "jpeg", "quality": 85, "longEdge": 2048, "colorSpace": "srgb", "metadata": "copyright"}),
        ),
        p(lcc_brand::msgid("Full Resolution Master"), serde_json::json!({"format": "jpeg", "quality": 95, "longEdge": 0, "colorSpace": "displayP3"})),
    ]
}

/// Output sharpening target (applied after resizing, in display-encoded values).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SharpenFor {
    #[default]
    None,
    Screen,
    Matte,
    Glossy,
}

impl SharpenFor {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "screen" => Some(Self::Screen),
            "matte" => Some(Self::Matte),
            "glossy" => Some(Self::Glossy),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SharpenAmount {
    Low,
    #[default]
    Standard,
    High,
}

impl SharpenAmount {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "low" => Some(Self::Low),
            "standard" => Some(Self::Standard),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// Where a watermark sits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Anchor {
    TopLeft,
    Top,
    TopRight,
    Left,
    Center,
    Right,
    BottomLeft,
    Bottom,
    #[default]
    BottomRight,
}

/// A text watermark, sized relative to the image so every export size looks the same.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Watermark {
    pub text: String,
    /// Basic Japanese vertical lettering: upright glyphs in columns from right to left.
    pub vertical: bool,
    /// Text height as a fraction of the image's short edge.
    pub size: f32,
    /// 0..1.
    pub opacity: f32,
    pub anchor: Anchor,
    /// Margin from the left or right edge, as a fraction of the short edge (unused when the anchor
    /// is centred across: top, center, bottom).
    pub inset_x: f32,
    /// Margin from the top or bottom edge, as a fraction of the short edge (unused when the anchor
    /// is centred down: left, center, right).
    pub inset_y: f32,
    /// Degrees clockwise: 0, 90, 180 or 270 (anything else draws unrotated). The watermark is
    /// sized before it is turned, and the insets are measured to the turned watermark.
    pub rotation: u16,
    /// sRGB colour.
    pub color: [u8; 3],
    /// Soft dark drop shadow for legibility on bright areas.
    pub shadow: bool,
    /// A graphic (PNG with transparency, JPEG, …) drawn instead of the text (empty = text).
    pub image: String,
    /// The graphic's width as a fraction of the photo's width.
    pub image_width: f32,
    /// The colour space the photo is in (set by the encoder; the graphic is converted into it).
    #[serde(skip)]
    pub target: Option<OutputSpace>,
    /// The graphic as an export read it when it was prepared ([`check_watermark_graphic`]): drawn instead of reading
    /// [`Self::image`] again, so a file moved, ejected or being saved again during a batch can't leave the later files
    /// without the mark. `None` outside an export (a preview of the watermark, a slideshow).
    #[serde(skip)]
    pub logo: Option<std::sync::Arc<Rgba8>>,
}

impl Default for Watermark {
    fn default() -> Self {
        Self {
            text: String::new(),
            vertical: false,
            size: 0.035,
            opacity: 0.7,
            anchor: Anchor::BottomRight,
            inset_x: 0.025,
            inset_y: 0.025,
            rotation: 0,
            color: [255; 3],
            shadow: true,
            image: String::new(),
            image_width: 0.2,
            target: None,
            logo: None,
        }
    }
}

impl Watermark {
    fn quarter_turns(&self) -> u8 {
        match self.rotation {
            90 => 1,
            180 => 2,
            270 => 3,
            _ => 0,
        }
    }
}

/// Where the point `(x, y)` of a `w × h` box lands when the box is turned `turns` quarter turns
/// clockwise (for pixel coordinates: the turned box is `h × w` for odd turns).
fn turn(turns: u8, x: f32, y: f32, w: f32, h: f32) -> (f32, f32) {
    match turns {
        1 => (h - 1.0 - y, x),
        2 => (w - 1.0 - x, h - 1.0 - y),
        3 => (y, w - 1.0 - x),
        _ => (x, y),
    }
}

#[cfg(test)]
use crate::text::{TEXT_FONT as WATERMARK_FONT, cell_glyphs as watermark_cell_glyphs, faces as watermark_fonts};

/// Draw `wm` onto `img` (straight alpha blending of the encoded values).
pub fn draw_watermark(img: &mut Rgba8, wm: &Watermark) {
    blend_watermark(img, wm, 1.0);
}

/// Draw `wm` onto `img`, a preview of an export whose short edge is `export_short_edge` pixels.
/// The smallest text size and shadow offset scale with the preview, so it looks like the file.
pub fn draw_watermark_preview(img: &mut Rgba8, wm: &Watermark, export_short_edge: usize) {
    let short = img.width.min(img.height);
    let scale = if export_short_edge == 0 { 1.0 } else { short as f32 / export_short_edge as f32 };
    blend_watermark(img, wm, scale);
}

fn blend_watermark(img: &mut Rgba8, wm: &Watermark, floor_scale: f32) {
    let width = img.width;
    watermark_coverage(img.width, img.height, wm, crate::fonts::craft_fonts(), floor_scale, |x, y, k, col| {
        let p = &mut img.data[y * width + x];
        if p[3] == 255 {
            for c in 0..3 {
                p[c] = (p[c] as f32 + (col[c] as f32 - p[c] as f32) * k).round() as u8;
            }
            return;
        }
        // over a transparent pixel (an export that keeps transparency): the mark composites over
        // it and raises its alpha, so it shows where the photo is transparent
        let a = p[3] as f32 / 255.0;
        let out = k + a * (1.0 - k);
        if out <= 0.0 {
            return;
        }
        for c in 0..3 {
            p[c] = ((col[c] as f32 * k + p[c] as f32 * a * (1.0 - k)) / out).round().clamp(0.0, 255.0) as u8;
        }
        p[3] = (out * 255.0).round().clamp(0.0, 255.0) as u8;
    });
}

/// Draw `wm` into the `w × h` area of `img` whose top-left corner is (`x0`, `y0`), sized and
/// anchored as on an image of that size (a slideshow slide's photo). The area is clipped to `img`.
pub fn draw_watermark_in(img: &mut Rgba8, wm: &Watermark, x0: usize, y0: usize, w: usize, h: usize) {
    let (width, height) = (img.width, img.height);
    watermark_coverage(w, h, wm, crate::fonts::craft_fonts(), 1.0, |x, y, k, col| {
        let (px, py) = (x0.saturating_add(x), y0.saturating_add(y));
        if px >= width || py >= height {
            return;
        }
        if let Some(p) = img.data.get_mut(py * width + px) {
            for c in 0..3 {
                p[c] = (p[c] as f32 + (col[c] as f32 - p[c] as f32) * k).round() as u8;
            }
        }
    });
}

/// Draw `wm` onto a high-bit-depth image (`wm.color` is in the image's space, 8-bit encoded; float
/// images are linear and blend in linear light).
pub fn draw_watermark_deep(img: &mut DeepImage, wm: &Watermark) {
    draw_watermark_deep_over(img, None, wm, 1.0);
}

/// [`draw_watermark_deep`] onto an image with straight alpha `alpha` (its size): the mark
/// composites over transparent pixels and raises their alpha, as [`draw_watermark`] does.
fn draw_watermark_deep_over(img: &mut DeepImage, mut alpha: Option<&mut Plane>, wm: &Watermark, floor_scale: f32) {
    let (width, trc) = (img.width, img.space.trc());
    // over a transparent pixel `i`: the weights of the mark and of the pixel, its alpha raised
    // (`None`: an opaque pixel, blended as without alpha)
    let mut over = move |i: usize, k: f32| -> Option<(f32, f32)> {
        let a = alpha.as_deref_mut().and_then(|a| a.data.get_mut(i))?;
        let before = if a.is_finite() { a.clamp(0.0, 1.0) } else { 1.0 };
        if before >= 1.0 {
            return None;
        }
        let out = k + before * (1.0 - k);
        *a = out;
        Some(if out <= 0.0 { (0.0, 1.0) } else { (k / out, before * (1.0 - k) / out) })
    };
    match &mut img.samples {
        DeepSamples::U16(v) => watermark_coverage(img.width, img.height, wm, crate::fonts::craft_fonts(), floor_scale, |x, y, k, col| {
            let w = over(y * width + x, k);
            // a sample buffer shorter than `width × height × 3` (a hand-built image) is clipped, not indexed past
            let i = y.saturating_mul(width).saturating_add(x).saturating_mul(3);
            let Some(px) = v.get_mut(i..i.saturating_add(3)) else { return };
            for (p, &col) in px.iter_mut().zip(&col) {
                let before = *p as f32;
                let t = col as f32 * 257.0;
                let blended = match w {
                    Some((wk, wp)) => before * wp + t * wk,
                    None => before + (t - before) * k,
                };
                *p = blended.round().clamp(0.0, 65535.0) as u16;
            }
        }),
        DeepSamples::F32(v) => watermark_coverage(img.width, img.height, wm, crate::fonts::craft_fonts(), floor_scale, |x, y, k, col| {
            let w = over(y * width + x, k);
            let i = y.saturating_mul(width).saturating_add(x).saturating_mul(3);
            let Some(px) = v.get_mut(i..i.saturating_add(3)) else { return };
            for (p, &col) in px.iter_mut().zip(&col) {
                let target = trc.decode(col as f32 / 255.0);
                *p = match w {
                    Some((wk, wp)) => *p * wp + target * wk,
                    None => *p + (target - *p) * k,
                };
            }
        }),
    }
}

/// Lay out `wm` on a `width × height` image and call `blend(x, y, coverage × opacity, colour)` for
/// every covered pixel (shadow pass first). `craft` is [`crate::fonts::craft_fonts()`] (a parameter
/// so tests can render without it). `floor_scale` is this image's size over the exported file's
/// (1 when drawing the file itself): the 6 px minimum text size is a minimum in the file.
fn watermark_coverage(
    width: usize,
    height: usize,
    wm: &Watermark,
    craft: &'static [crate::fonts::CraftFont],
    floor_scale: f32,
    mut blend_px: impl FnMut(usize, usize, f32, [u8; 3]),
) {
    if !wm.image.trim().is_empty() {
        logo_coverage(width, height, wm, blend_px);
        return;
    }
    let text = wm.text.trim();
    if text.is_empty() || width == 0 || height == 0 {
        return;
    }
    let short = width.min(height) as f32;
    let px = (wm.size.clamp(0.005, 0.5) * short).max(6.0 * floor_scale);
    let Some(layout) = crate::text::TextLayout::new(text, px, wm.vertical, craft) else { return };
    let (tw, th) = (layout.width, layout.height);
    // laid out unturned in a tw × th box, placed by the box it becomes
    let turns = wm.quarter_turns();
    let (bw, bh) = if turns % 2 == 1 { (th, tw) } else { (tw, th) };
    let (ix, iy) = (wm.inset_x.clamp(0.0, 0.4) * short, wm.inset_y.clamp(0.0, 0.4) * short);
    let (w, h) = (width as f32, height as f32);
    use Anchor::*;
    let ox = match wm.anchor {
        TopLeft | Left | BottomLeft => ix,
        Top | Center | Bottom => (w - bw) / 2.0,
        TopRight | Right | BottomRight => w - ix - bw,
    };
    let oy = match wm.anchor {
        TopLeft | Top | TopRight => iy,
        Left | Center | Right => (h - bh) / 2.0,
        BottomLeft | Bottom | BottomRight => h - iy - bh,
    };
    let alpha = wm.opacity.clamp(0.0, 1.0);
    let passes: &[(f32, [u8; 3], f32)] =
        if wm.shadow { &[((px * 0.05).max(floor_scale), [0, 0, 0], 0.45), (0.0, wm.color, 1.0)] } else { &[(0.0, wm.color, 1.0)] };
    for &(off, col, a) in passes {
        let mut put = |gx: i32, gy: i32, cov: f32| {
            if gx < 0 || gy < 0 || gx >= width as i32 || gy >= height as i32 {
                return;
            }
            blend_px(gx as usize, gy as usize, (cov * a * alpha).clamp(0.0, 1.0), col);
        };
        if turns == 0 {
            layout.draw_in(ox + off, oy + off, w, h, &mut put);
        } else {
            // turned with the box; the shadow still falls down and to the right
            layout.draw_points(|x, y, cov| {
                let (x, y) = turn(turns, x, y, tw, th);
                put((ox + off + x) as i32, (oy + off + y) as i32, cov);
            });
        }
    }
}

/// A watermark graphic, decoded once per file (and again when the file changes).
pub(crate) fn watermark_logo(path: &str) -> Option<std::sync::Arc<Rgba8>> {
    read_watermark_logo(path).ok()
}

/// [`watermark_logo`], or why the graphic can't be read or decoded.
fn read_watermark_logo(path: &str) -> Result<std::sync::Arc<Rgba8>, String> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    static CACHE: Mutex<Option<HashMap<String, (std::time::SystemTime, Arc<Rgba8>)>>> = Mutex::new(None);
    let modified = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .map_err(|e| crate::said::message(lcc_brand::msgid("can't read {path}: {error}"), &[("path", &path), ("error", &e)]))?;
    let mut c = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    let map = c.get_or_insert_with(HashMap::new);
    if let Some((m, img)) = map.get(path)
        && *m == modified
    {
        return Ok(img.clone());
    }
    let img = Arc::new(read_graphic(path)?);
    map.insert(path.to_string(), (modified, img.clone()));
    Ok(img)
}

/// The graphic of `o`'s watermark (`None`: no watermark, or a text one). An export whose graphic can't be read is
/// refused before anything is rendered or written: the files would otherwise go out without the watermark the user
/// chose (a logo moved or renamed, a preset made on another computer, an imported `.lcexport` naming a path that isn't
/// here). The export draws the graphic returned here ([`Watermark::logo`]) and never reads the file again.
pub(crate) fn check_watermark_graphic(o: &ExportOptions) -> Result<Option<std::sync::Arc<Rgba8>>, String> {
    let Some(path) = o.watermark.as_ref().map(|w| w.image.trim()).filter(|p| !p.is_empty()) else { return Ok(None) };
    read_watermark_logo(path).map(Some).map_err(|why| {
        crate::said::message(
            lcc_brand::msgid(
                "the watermark graphic can't be used ({why}); choose it again in the watermark settings, or turn the watermark off, and export again",
            ),
            &[("why", &why)],
        )
    })
}

/// A graphic file (a PNG with transparency, typically) as 8-bit sRGB with its alpha: the
/// watermark logo, the loupe's layout image. Applies EXIF orientation before either consumer sizes it.
/// The error says why it couldn't be read or decoded.
pub fn read_graphic(path: &str) -> Result<Rgba8, String> {
    read_graphic_within(path, GRAPHIC_MAX_PIXELS, GRAPHIC_MAX_BYTES)
}

/// Most pixels a graphic (logo, layout image; not a photo) may have: 8192 x 8192, not the general gigapixel cap.
const GRAPHIC_MAX_PIXELS: u64 = 1 << 26;

/// Most storage the decoder may take for its first output buffer, in the file's own sample layout:
/// [`GRAPHIC_MAX_PIXELS`] at 8 bytes/pixel (RGBA 16-bit), so every 8- or 16-bit PNG or TIFF within the pixel limit
/// reads (a 32-bit float TIFF takes 12 or 16 bytes/pixel, so it reads up to two thirds of the limit as RGB and half as
/// RGBA) and a header asking for more (a few-KB file making the decoder allocate gigabytes: the general 4 GiB default) is refused
/// first. EXR is counted at 16 bytes/pixel, so held to half the pixels (2^25, ~33 MP; larger EXRs were read before this
/// limit and are refused now).
///
/// Bounds that one buffer, not the whole decode: the float colour/alpha and the 8-bit copy come on top, so the peak at
/// the pixel limit is a few times this (over a gigabyte for a 16-bit RGBA PNG, transient, in the reading thread).
const GRAPHIC_MAX_BYTES: u64 = GRAPHIC_MAX_PIXELS * 8;

/// Largest graphic file read (its own size, before any decode).
const GRAPHIC_MAX_FILE_BYTES: u64 = 256 << 20;

/// [`read_graphic`] with its two limits given.
fn read_graphic_within(path: &str, max_pixels: u64, max_bytes: u64) -> Result<Rgba8, String> {
    let bytes = crate::bounded_read::read_bounded(std::path::Path::new(path), GRAPHIC_MAX_FILE_BYTES).map_err(|e| match e {
        // the limit is named, so the person can tell why a file that opens elsewhere is refused
        crate::bounded_read::ReadError::TooLarge(n) => crate::said::message(
            lcc_brand::msgid("can't read {path}: {bytes} bytes is over the {max} MB limit for a graphic"),
            &[("path", &path), ("bytes", &n), ("max", &(GRAPHIC_MAX_FILE_BYTES >> 20))],
        ),
        e => crate::said::message(lcc_brand::msgid("can't read {path}: {error}"), &[("path", &path), ("error", &e)]),
    })?;
    let opts = lcc_codecs::DecodeOptions { max_pixels, max_bytes, ..Default::default() };
    guarded_decode(path, || {
        let decoded = lcc_codecs::decode(&bytes, opts)
            .map_err(|e| crate::said::message(lcc_brand::msgid("can't decode {path}: {error}"), &[("path", &path), ("error", &e)]))?;
        Ok(decoded.to_srgb8().into_oriented(lcc_geom::Orientation::from_exif(decoded.orientation)))
    })
}

/// Runs a graphic's decode so a decoder that panics on a hostile file is an error for the asker (layout image,
/// watermark logo: both via [`read_graphic`]), not an unwind. Where panics abort (web build) there is nothing to catch.
fn guarded_decode<T>(path: &str, decode: impl FnOnce() -> Result<T, String> + std::panic::UnwindSafe) -> Result<T, String> {
    // (the guard logs the panic and keeps its message in the error)
    crate::guard::catch(&format!("can't decode {path}: the decoder"), decode).and_then(|r| r)
}

/// The scaled logos [`scaled_logo`] keeps: the most it holds, and the most pixels one of them may have (16 MB each, 64 MB in all).
const SCALED_LOGOS_KEPT: usize = 4;
const SCALED_LOGO_KEEP_PX: usize = 1 << 20;

/// A logo's premultiplied pixels resized to `lw` × `lh` (Mitchell), as [`logo_coverage`] blends them. A batch puts the
/// same logo on every photo of a size, so the last few are kept (FX-233): premultiplying the whole logo (16 bytes a pixel,
/// a gigabyte at the largest logo a watermark may use) and resizing it is then done once for those photos, not for each.
/// A logo is kept only while it is the one `watermark_logo` still holds (a changed file is a new logo), and a scaled copy
/// over [`SCALED_LOGO_KEEP_PX`] pixels is made for the one photo and dropped.
fn scaled_logo(logo: &std::sync::Arc<Rgba8>, lw: usize, lh: usize) -> std::sync::Arc<lcc_raster::Image<[f32; 4]>> {
    use std::sync::{Arc, Mutex, Weak};
    type Kept = Vec<(Weak<Rgba8>, (usize, usize), Arc<lcc_raster::Image<[f32; 4]>>)>;
    static KEPT: Mutex<Kept> = Mutex::new(Vec::new());
    let make = || {
        let pre: lcc_raster::Image<[f32; 4]> = lcc_raster::Image::from_fn(logo.width, logo.height, |x, y| {
            let p = logo.get(x, y);
            let a = p[3] as f32 / 255.0;
            [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, a]
        });
        Arc::new(lcc_raster::resample::resize(&pre, lw, lh, lcc_raster::resample::Filter::Mitchell))
    };
    if lw.saturating_mul(lh) > SCALED_LOGO_KEEP_PX {
        return make();
    }
    // (held while the copy is made: lanes that need the same one wait for it rather than each make it)
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.retain(|(w, ..)| w.strong_count() > 0);
    let mine = Arc::downgrade(logo);
    if let Some((.., img)) = kept.iter().find(|(w, size, _)| *size == (lw, lh) && Weak::ptr_eq(w, &mine)) {
        return img.clone();
    }
    let img = make();
    if kept.len() >= SCALED_LOGOS_KEPT {
        kept.remove(0);
    }
    kept.push((mine, (lw, lh), img.clone()));
    img
}

/// The graphic watermark: scaled (premultiplied, so transparent edges stay clean) to
/// `image_width` of the photo, placed like the text, blended with its alpha × opacity.
fn logo_coverage(width: usize, height: usize, wm: &Watermark, mut blend_px: impl FnMut(usize, usize, f32, [u8; 3])) {
    let Some(logo) = wm.logo.clone().or_else(|| watermark_logo(wm.image.trim())) else {
        log::warn!("watermark: can't read {}", wm.image);
        return;
    };
    if width == 0 || height == 0 || logo.width == 0 || logo.height == 0 {
        return;
    }
    let turns = wm.quarter_turns();
    // Reserve the inset on anchored axes before fitting the turned box. Centered axes
    // ignore insets, just as placement below does. One scale preserves the graphic's shape.
    let short = width.min(height) as f32;
    let (ix, iy) = (wm.inset_x.clamp(0.0, 0.4) * short, wm.inset_y.clamp(0.0, 0.4) * short);
    use Anchor::*;
    let available_w = width as f64 - if matches!(wm.anchor, Top | Center | Bottom) { 0.0 } else { ix as f64 };
    let available_h = height as f64 - if matches!(wm.anchor, Left | Center | Right) { 0.0 } else { iy as f64 };
    let (max_w, max_h) = if turns % 2 == 1 { (available_h, available_w) } else { (available_w, available_h) };
    let scale =
        (wm.image_width.clamp(0.01, 1.0) as f64 * width as f64 / logo.width as f64).min(max_w / logo.width as f64).min(max_h / logo.height as f64);
    let lw = (logo.width as f64 * scale).round().max(1.0) as usize;
    let lh = (logo.height as f64 * scale).round().max(1.0) as usize;
    let scaled = scaled_logo(&logo, lw, lh);
    let (bw, bh) = if turns % 2 == 1 { (lh, lw) } else { (lw, lh) };
    let (w, h, lwf, lhf) = (width as f32, height as f32, bw as f32, bh as f32);
    let ox = match wm.anchor {
        TopLeft | Left | BottomLeft => ix,
        Top | Center | Bottom => (w - lwf) / 2.0,
        TopRight | Right | BottomRight => w - ix - lwf,
    }
    .max(0.0) as usize;
    let oy = match wm.anchor {
        TopLeft | Top | TopRight => iy,
        Left | Center | Right => (h - lhf) / 2.0,
        BottomLeft | Bottom | BottomRight => h - iy - lhf,
    }
    .max(0.0) as usize;
    let in_space = srgb8_converter(wm.target.unwrap_or(OutputSpace::Srgb));
    let op = wm.opacity.clamp(0.0, 1.0);
    for y in 0..lh {
        for x in 0..lw {
            let [r, g, b, a] = scaled.get(x, y);
            let a = a.clamp(0.0, 1.0);
            let (tx, ty) = turn(turns, x as f32, y as f32, lw as f32, lh as f32);
            let (px, py) = (ox + tx as usize, oy + ty as usize);
            if a <= 1e-4 || px >= width || py >= height {
                continue;
            }
            let c = [r, g, b].map(|v| (v / a).round().clamp(0.0, 255.0) as u8);
            blend_px(px, py, a * op, in_space(c));
        }
    }
}

/// Which metadata is embedded in exported files.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MetadataPolicy {
    /// Everything we know: camera, capture settings, lens, location, title, caption, keywords, copyright.
    #[default]
    All,
    /// Everything except camera/lens make, model and capture settings.
    AllExceptCamera,
    /// Copyright and creator only.
    Copyright,
    /// Copyright, creator and the creator's contact details and job title.
    CopyrightContact,
    /// Nothing (the sRGB profile is still embedded).
    None,
    /// The groups in [`ExportOptions::metadata_fields`], nothing else ([`custom_metadata`]). Not for Original: its file
    /// is copied unchanged.
    Custom,
}

impl MetadataPolicy {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "all" => Some(Self::All),
            "allexceptcamera" => Some(Self::AllExceptCamera),
            "copyright" => Some(Self::Copyright),
            "copyrightcontact" => Some(Self::CopyrightContact),
            "none" => Some(Self::None),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

/// One group of a custom metadata selection ([`MetadataPolicy::Custom`]). The keys are stored in export settings
/// (`metadataFields`) and never change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MetadataGroup {
    /// The copyright notice, its status, the usage terms and the copyright info URL.
    Copyright,
    /// The creator's name.
    Creator,
    /// The creator's contact details and job title.
    CreatorContact,
    /// The GPS position.
    Gps,
    /// Sublocation, city, state, country and country code.
    PlaceNames,
    /// Title, headline, caption, the caption writer, alt text and extended description.
    TitleCaption,
    /// Category, supplemental categories and subject codes.
    Categories,
    /// The keywords not marked as a person.
    Keywords,
    /// The keywords marked as a person.
    PersonKeywords,
    /// The capture date and time.
    CaptureTime,
    /// Camera and lens make and model.
    Camera,
    /// Exposure time, f-number, ISO and focal length.
    Exposure,
    /// The rating (and in a DNG's packet the colour label and pick flag).
    Rating,
    /// The app's name: Exif `Software`, `xmp:CreatorTool`, the XMP toolkit, OpenEXR `software` and a DNG's `Software`.
    Software,
    /// A DNG's develop settings (`lc:settings` and the pixel-filter stack).
    DevelopSettings,
}

impl MetadataGroup {
    /// Every group with its stored key.
    pub const ALL: [(Self, &'static str); 15] = [
        (Self::Copyright, "copyright"),
        (Self::Creator, "creator"),
        (Self::CreatorContact, "creatorContact"),
        (Self::Gps, "gps"),
        (Self::PlaceNames, "placeNames"),
        (Self::TitleCaption, "titleCaption"),
        (Self::Categories, "categories"),
        (Self::Keywords, "keywords"),
        (Self::PersonKeywords, "personKeywords"),
        (Self::CaptureTime, "captureTime"),
        (Self::Camera, "camera"),
        (Self::Exposure, "exposure"),
        (Self::Rating, "rating"),
        (Self::Software, "software"),
        (Self::DevelopSettings, "developSettings"),
    ];

    pub fn key(self) -> &'static str {
        Self::ALL.iter().find(|(g, _)| *g == self).map_or("", |(_, k)| k)
    }

    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, k)| *k == key).map(|(g, _)| *g)
    }

    /// The groups one of the five other choices `m` writes to a file of `format`, with Remove Location `location`
    /// and Remove Person Info `person` (as the baseline tests check them field by field): what the Export dialog
    /// ticks when a custom selection starts from that choice. Develop settings only in a DNG of the raw data,
    /// whose packet carries them under every choice.
    pub fn of_choice(m: MetadataPolicy, format: ExportFormat, location: bool, person: bool) -> std::collections::BTreeSet<Self> {
        use MetadataPolicy as M;
        let mut g = std::collections::BTreeSet::new();
        if !matches!(m, M::None | M::Custom) {
            g.extend([Self::Copyright, Self::Creator, Self::Software]);
        }
        if matches!(m, M::CopyrightContact | M::All | M::AllExceptCamera) {
            g.insert(Self::CreatorContact);
        }
        if matches!(m, M::All | M::AllExceptCamera) {
            g.extend([Self::TitleCaption, Self::Categories, Self::Keywords, Self::CaptureTime, Self::Rating]);
            if !person {
                g.insert(Self::PersonKeywords);
            }
            if !location {
                g.extend([Self::Gps, Self::PlaceNames]);
            }
        }
        if m == M::All {
            g.extend([Self::Camera, Self::Exposure]);
        }
        if format == ExportFormat::Dng && m != M::Custom {
            g.insert(Self::DevelopSettings);
        }
        g
    }

    /// Whether a file of `format` can hold any of this group: AVIF only what Exif holds, OpenEXR only its standard
    /// attributes (the creator as `owner`, when no copyright notice takes it: [`lcc_meta::exr_carries`]), the develop
    /// settings only a DNG of the raw data. An Original holds none (it refuses a selection).
    pub fn held_by(self, format: ExportFormat) -> bool {
        use ExportFormat as F;
        match (self, format) {
            (_, F::Original) => false,
            (Self::DevelopSettings, f) => f == F::Dng,
            (Self::CreatorContact | Self::PlaceNames | Self::Categories | Self::Keywords | Self::PersonKeywords | Self::Rating, F::Avif | F::Exr) => {
                false
            }
            (Self::Camera, F::Exr) => false,
            _ => true,
        }
    }
}

/// Why a custom metadata selection is refused for an Original.
pub const ORIGINAL_CUSTOM: &str = lcc_brand::msgid(
    "custom metadata isn't available for Original: the file is copied unchanged; export as JPEG, TIFF or DNG to choose the metadata",
);

/// The neutral `UniqueCameraModel` of a Render to DNG under a custom selection that doesn't name the camera (or whose
/// source names none): no camera, and not the app.
pub const NEUTRAL_CAMERA_MODEL: &str = "Rendered DNG";

/// The most keys a `metadataFields` list may hold, and the longest of them in bytes.
const MAX_METADATA_FIELDS: usize = 64;
const MAX_METADATA_FIELD_BYTES: usize = 64;

/// The groups of a custom metadata selection, and the keys a newer version wrote that this one doesn't know: those are
/// kept (a preset opened and saved here keeps them) and never exported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetadataFields {
    pub groups: std::collections::BTreeSet<MetadataGroup>,
    pub unknown: Vec<String>,
}

impl MetadataFields {
    pub fn of(groups: &[MetadataGroup]) -> Self {
        Self { groups: groups.iter().copied().collect(), unknown: Vec::new() }
    }

    pub fn has(&self, g: MetadataGroup) -> bool {
        self.groups.contains(&g)
    }

    /// Read leniently (stored settings): a list of keys; anything else is no group, an item that is not a string is
    /// dropped, an unknown key is kept as it is, within the limits [`ExportOptions::validate`] holds a caller to
    /// ([`MAX_METADATA_FIELDS`] keys of up to [`MAX_METADATA_FIELD_BYTES`] bytes; what is past them is dropped).
    pub fn from_json(v: Option<&serde_json::Value>) -> Self {
        let mut out = Self::default();
        for key in v.and_then(serde_json::Value::as_array).into_iter().flatten().filter_map(serde_json::Value::as_str) {
            match MetadataGroup::parse(key) {
                Some(g) => drop(out.groups.insert(g)),
                None if out.unknown.len() < MAX_METADATA_FIELDS
                    && !key.is_empty()
                    && key.len() <= MAX_METADATA_FIELD_BYTES
                    && !out.unknown.iter().any(|u| u == key) =>
                {
                    out.unknown.push(key.to_string())
                }
                None => {}
            }
        }
        out
    }

    /// The stored list: the known keys in their fixed order, then the unknown ones as read.
    pub fn to_json(&self) -> serde_json::Value {
        let known = MetadataGroup::ALL.iter().filter(|(g, _)| self.has(*g)).map(|(_, k)| serde_json::Value::from(*k));
        serde_json::Value::Array(known.chain(self.unknown.iter().map(|u| serde_json::Value::from(u.as_str()))).collect())
    }
}

/// Transfer curve of an HDR AVIF export (`hdrTransfer`): PQ (absolute, SDR white at 203 cd/m²) or
/// HLG (relative to the display; BT.2100 with SDR white at signal 0.75).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HdrCurve {
    #[default]
    Pq,
    Hlg,
}

impl HdrCurve {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "pq" => Some(Self::Pq),
            "hlg" => Some(Self::Hlg),
            _ => None,
        }
    }
    fn codec(self) -> lcc_codecs::HdrTransfer {
        match self {
            Self::Pq => lcc_codecs::HdrTransfer::Pq,
            Self::Hlg => lcc_codecs::HdrTransfer::Hlg,
        }
    }
}

/// How an HDR export stores its dynamic range (`hdrMode`), for the formats that can do both,
/// AVIF and JPEG XL. JPEG always writes a gain map; PNG, TIFF and DNG always one HDR image.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum HdrMode {
    /// One HDR image: AVIF and JPEG XL as 10- or 16-bit Rec. 2020 PQ (or HLG). The default, and
    /// what earlier versions wrote. Viewers without HDR support show it washed out.
    #[default]
    #[serde(rename = "hdr")]
    SingleLayer,
    /// An SDR image plus an ISO 21496-1 gain map, as gain map JPEGs (Ultra HDR) do: the file
    /// looks right everywhere and shows HDR on viewers that read gain maps (Android, Chrome,
    /// Safari, recent Photos and image editors). The gain map is measured against the base as
    /// written, so previews match exports.
    #[serde(rename = "gainMap")]
    GainMap,
}

impl HdrMode {
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "hdr" => Some(Self::SingleLayer),
            "gainmap" => Some(Self::GainMap),
            _ => None,
        }
    }

    fn is_default(&self) -> bool {
        *self == Self::SingleLayer
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ExportOptions {
    pub format: ExportFormat,
    /// 1–100 (JPEG, AVIF, lossy JPEG XL).
    pub quality: u8,
    /// Output size (`None` = full size).
    pub resize: Option<Resize>,
    /// Print resolution written into the file (pixels per inch).
    pub ppi: u16,
    /// JPEG only: largest quality whose file fits in this many KB.
    pub limit_kb: Option<u32>,
    pub sharpen: SharpenFor,
    pub sharpen_amount: SharpenAmount,
    /// File name template with the batch-rename tokens ([`crate::rename::expand_tokens`]): `{name}`
    /// (original stem), `{seq}` (zero-padded to 3, counting from `start_number`; `{seq:N}` for N
    /// digits), `{date}` (capture date, YYYYMMDD; `{date:%Y-%m-%d}`…), `{num}`, `{folder}`,
    /// `{camera}`, `{lens}`, `{iso}`, `{rating}`, `{title}`, `{creator}`, `{ext}`; the output
    /// extension is appended.
    pub naming: String,
    /// First `{seq}` value.
    pub start_number: u32,
    /// The text of the `{custom}` naming token (Lightroom's Custom Text, as in "Custom Name -
    /// Sequence"); characters not allowed in file names are replaced.
    pub custom_text: String,
    /// What the naming's `{text:Label}` tags become, by label: typed at export, so a naming preset
    /// stays fixed (the couple's initials). Never kept in an export preset.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub texts: std::collections::BTreeMap<String, String>,
    /// A specific folder for the whole batch, or each photo's own folder.
    pub destination_mode: DestinationMode,
    /// Created inside the destination folder (empty = none).
    pub subfolder: String,
    /// When a file of the same name exists in the destination folder.
    pub conflict: Conflict,
    pub tiff_compression: TiffCompression,
    /// DNG export: how the raw data is stored.
    pub dng_compression: DngCompression,
    pub metadata: MetadataPolicy,
    /// Strip GPS / location even when the policy would include it.
    pub remove_location: bool,
    /// Leave out keywords marked as a person (Lightroom's Remove Person Info; FX-142).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub remove_person_info: bool,
    /// The groups of [`MetadataPolicy::Custom`] (`metadataFields`); [`ExportOptions::to_json`] writes them with that
    /// choice only, so settings with one of the other choices read and write exactly as before.
    #[serde(skip)]
    pub metadata_fields: MetadataFields,
    /// Text watermark (none when absent or the text is empty).
    pub watermark: Option<Watermark>,
    /// Output colour space (AVIF is always sRGB: its muxer cannot embed a profile; lossy JPEG XL
    /// writes Adobe RGB and ProPhoto as Rec. 2020, see [`ExportOptions::effective_space`]).
    pub color_space: OutputSpace,
    /// Bits per channel: 8, 16 (PNG, TIFF, JPEG XL), 32 (TIFF: float, linear) or 10 (AVIF); `None` = the
    /// format's default (TIFF 16, everything else 8). See [`ExportOptions::effective_depth`].
    pub bit_depth: Option<u8>,
    /// HDR output for photos edited in HDR: JPEG as an ISO 21496-1 gain map JPEG (the SDR
    /// rendition plus a gain map, so the file looks right everywhere; `limit_kb` includes both
    /// images and their metadata), AVIF as 10-bit Rec. 2020 PQ, PNG as 16-bit Rec. 2020 PQ (`cICP`; viewers
    /// without cICP support show it as sRGB, washed out), JPEG XL as 16-bit Rec. 2020 PQ, 32-bit float
    /// TIFF with the highlights above SDR white kept. Other formats, and photos without an HDR
    /// edit, are SDR.
    pub hdr: bool,
    /// AVIF and JPEG XL only: one HDR image (`hdr`, the default) or an SDR image with a gain map
    /// (`gainMap`, see [`HdrMode`]). See [`ExportOptions::gain_map`].
    #[serde(skip_serializing_if = "HdrMode::is_default")]
    pub hdr_mode: HdrMode,
    /// The curve of an HDR AVIF: PQ (default) or HLG.
    pub hdr_transfer: HdrCurve,
    /// JPEG XL: mathematically lossless instead of lossy (`quality` is then unused).
    pub jxl_lossless: bool,
    /// WebP: lossless instead of lossy at `quality` (#1482). Builds without lossy WebP ([`lcc_codecs::WEBP_LOSSY`]:
    /// the web, Android) always write lossless.
    pub webp_lossless: bool,
    /// JPEG XL: encoder effort (time spent for a smaller file).
    pub jxl_effort: JxlEffort,
    /// JPEG XL: progressive file (a coarse image first, refined as it loads).
    pub jxl_progressive: bool,
    /// After the export, add the files written to Apple Photos (macOS only; see [`AfterExport`]).
    pub add_to_photos: bool,
    /// The Photos album they go into, made when missing (empty = none).
    pub photos_album: String,
    /// Video clips in the batch (rendered formats only): the movie format.
    pub video_format: crate::export_video::VideoFormat,
    /// Video quality 1–100 (H.264 CRF 40…14, or the ProRes flavour).
    pub video_quality: u8,
    /// Video: longest output side in pixels (`None` = the clip's size; never upscales).
    pub video_max_side: Option<u32>,
    /// OpenEXR: the primaries of the linear samples.
    #[serde(default)]
    pub exr_primaries: ExrPrimaries,
    /// `resize` is [`DEFAULT_EXPORT_LONG_EDGE`] ([`ExportOptions::apply_default_size`]), not a size the caller asked for:
    /// a video clip, which a movie is sized by `video_max_side` alone, does not report it as a choice it was written
    /// without ([`movie_ignored_note`]). Never stored or read back.
    #[serde(skip)]
    pub size_is_default: bool,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            format: ExportFormat::Jpeg,
            quality: 90,
            resize: None,
            ppi: 240,
            limit_kb: None,
            sharpen: SharpenFor::None,
            sharpen_amount: SharpenAmount::Standard,
            naming: "{name}".into(),
            start_number: 1,
            custom_text: String::new(),
            texts: std::collections::BTreeMap::new(),
            destination_mode: DestinationMode::SpecificFolder,
            subfolder: String::new(),
            conflict: Conflict::Unique,
            tiff_compression: TiffCompression::Deflate,
            dng_compression: DngCompression::Lossless,
            metadata: MetadataPolicy::All,
            remove_location: false,
            remove_person_info: false,
            metadata_fields: MetadataFields::default(),
            watermark: None,
            color_space: OutputSpace::Srgb,
            bit_depth: None,
            hdr: false,
            hdr_mode: HdrMode::SingleLayer,
            hdr_transfer: HdrCurve::Pq,
            jxl_lossless: false,
            webp_lossless: false,
            jxl_effort: JxlEffort::Normal,
            jxl_progressive: false,
            add_to_photos: false,
            photos_album: String::new(),
            video_format: crate::export_video::VideoFormat::H264,
            video_quality: 80,
            video_max_side: None,
            exr_primaries: ExrPrimaries::Rec2020,
            size_is_default: false,
        }
    }
}

/// The long edge an export that names no size is written at when it comes through the MCP `export` tool or the
/// headless backend (the desktop app's own `app.export` with no size writes full size: [`ExportOptions::default_size`]).
pub const DEFAULT_EXPORT_LONG_EDGE: u32 = 3000;

/// The refusal of a command that runs a whole export on the calling thread while another export is in flight: the
/// desktop app's own exports run on workers and hold a row of kind `export`, and a second job writing to the same
/// folders at once would only race the first (the same rule as the front end's `an export is already running`).
pub fn ensure_none_running(activity: &crate::activity::Activity) -> Result<(), String> {
    if activity.is_running("export") {
        Err(lcc_brand::msgid("an export is already running: wait for it to finish, or stop it (activity.cancel)").into())
    } else {
        Ok(())
    }
}

/// The `app.export` params that are not export options: which photos, where to, a preset to start
/// from, and the desktop app's background flag.
pub const TARGET_PARAMS: &[&str] = &["id", "ids", "path", "dir", "preset", "background", "pluginDestination"];

/// Whether `v` is a well-formed `pluginDestination`: `{plugin, destination, args?: object}`, a plug-in export
/// destination run after the files are written (by `app.export` and `export.runPresets`).
pub fn is_plugin_destination(v: &serde_json::Value) -> bool {
    v.get("plugin").is_some_and(serde_json::Value::is_string)
        && v.get("destination").is_some_and(serde_json::Value::is_string)
        && v.get("args").is_none_or(|a| a.is_object() || a.is_null())
}

/// The key of the one size params can give as an object (`{mode, value, height?, dontEnlarge?}`).
const SIZE_OBJECT_KEY: &str = "resize";
/// The two keys that name a box (`width` by `height`) or one edge of it.
const SIZE_BOX_KEYS: [&str; 2] = ["width", "height"];
/// The size params that give one number, with the mode each means, in the order [`ExportOptions::from_json`] prefers
/// them when a caller gives more than one. The one table the size reading, the validation of each number and the
/// key lists below all come from: a size key is added here, nowhere else (a test feeds every key to each reader).
const SIZE_SINGLE_KEYS: [(&str, ResizeMode); 4] = [
    ("longEdge", ResizeMode::LongEdge),
    ("shortEdge", ResizeMode::ShortEdge),
    ("megapixels", ResizeMode::Megapixels),
    ("percent", ResizeMode::Percent),
];

/// Whether the size param `key` is a number of pixels (`Some(true)`), of megapixels or percent (`Some(false)`), or
/// not a single-number size key at all (`None`): [`SIZE_BOX_KEYS`] and [`SIZE_SINGLE_KEYS`] answer.
fn size_key_counts_pixels(key: &str) -> Option<bool> {
    if SIZE_BOX_KEYS.contains(&key) {
        return Some(true);
    }
    SIZE_SINGLE_KEYS.iter().find(|(k, _)| *k == key).map(|(_, mode)| mode.counts_pixels())
}

/// Every size key, built from the pieces above at compile time.
const SIZE_PARAMS_ARRAY: [&str; 7] = {
    let mut out = [SIZE_OBJECT_KEY; 7];
    out[1] = SIZE_BOX_KEYS[0];
    out[2] = SIZE_BOX_KEYS[1];
    let mut i = 0;
    while i < SIZE_SINGLE_KEYS.len() {
        out[3 + i] = SIZE_SINGLE_KEYS[i].0;
        i += 1;
    }
    out
};

/// The params that name an output size ([`ExportOptions::from_json`] reads one form of them, a `resize` object before
/// `width`/`height` before the rest): a caller who gives any replaces a preset's size, whichever form each used.
/// (`fit` and `dontEnlarge` qualify a size; they name none.) Derived from the one size table, so it is the keys
/// `from_json`, `validate` and [`OPTION_PARAMS`] read.
pub const SIZE_PARAMS: &[&str] = &SIZE_PARAMS_ARRAY;

/// The options before the size keys in [`OPTION_PARAMS`].
const OPTION_PARAMS_BEFORE_SIZE: &[&str] = &["format", "quality"];
/// The options after them that describe the picture or the file written (not where, or under what name).
const OPTION_PARAMS_AFTER_SIZE: &[&str] = &[
    "fit",
    "dontEnlarge",
    "ppi",
    "limitKb",
    "sharpen",
    "sharpenAmount",
    "conflict",
    "tiffCompression",
    "dngCompression",
    "metadata",
    "removeLocation",
    "removePersonInfo",
    "metadataFields",
    "watermark",
    "colorSpace",
    "bitDepth",
    "hdr",
    "hdrMode",
    "hdrTransfer",
    "jxlLossless",
    "webpLossless",
    "jxlEffort",
    "jxlProgressive",
    "addToPhotos",
    "photosAlbum",
    "videoFormat",
    "videoQuality",
    "videoMaxSide",
    "exrPrimaries",
];

/// The options that choose a batch's folder and file names. An export to one exact `path` (the command line's
/// `render -o OUT`) names its file itself, so it has no use for them and refuses them rather than ignoring them. Every
/// option is in this list or the picture's: an option is added to [`OPTION_PARAMS`] by choosing one, so the command
/// line takes or refuses it by rule, not by a second list.
pub const PLACEMENT_PARAMS: &[&str] = &["naming", "startNumber", "customText", "texts", "subfolder", "destinationMode"];

/// `parts` end to end (the length `N` is checked when this is evaluated at compile time).
const fn concat_params<const N: usize>(parts: &[&[&'static str]]) -> [&'static str; N] {
    let mut out = [""; N];
    let mut n = 0;
    let mut p = 0;
    while p < parts.len() {
        let mut i = 0;
        while i < parts[p].len() {
            out[n] = parts[p][i];
            n += 1;
            i += 1;
        }
        p += 1;
    }
    assert!(n == N, "the option key count is out of date");
    out
}

const OPTION_PARAMS_ARRAY: [&str; 44] = concat_params(&[OPTION_PARAMS_BEFORE_SIZE, &SIZE_PARAMS_ARRAY, OPTION_PARAMS_AFTER_SIZE, PLACEMENT_PARAMS]);

/// The export option params [`ExportOptions::from_json`] reads (and [`ExportOptions::to_json`] writes): the size keys
/// ([`SIZE_PARAMS`]) and the [`PLACEMENT_PARAMS`] are part of it by construction.
pub const OPTION_PARAMS: &[&str] = &OPTION_PARAMS_ARRAY;

/// Why an export can't add its files to Apple Photos on this platform (`None`: it can, when the
/// session has the runner; see [`crate::Session::after_export`]).
pub fn apple_photos_unsupported() -> Option<&'static str> {
    (!cfg!(target_os = "macos")).then_some(lcc_brand::msgid("Apple Photos is only available on macOS"))
}

/// The keys of a `watermark` object ([`Watermark`], camelCase). `inset` sets `insetX` and `insetY`
/// together (what versions before the two margins wrote); either of those, when given, wins.
pub const WATERMARK_PARAMS: &[&str] =
    &["text", "vertical", "size", "opacity", "anchor", "insetX", "insetY", "inset", "rotation", "color", "shadow", "image", "imageWidth"];

/// Text height as a fraction of the short edge: the range the renderer draws without clamping.
pub const WATERMARK_SIZE_RANGE: (f32, f32) = (0.005, 0.5);
/// Margin as a fraction of the short edge.
pub const WATERMARK_INSET_RANGE: (f32, f32) = (0.0, 0.4);
/// A graphic's width as a fraction of the photo's width.
pub const WATERMARK_IMAGE_WIDTH_RANGE: (f32, f32) = (0.01, 1.0);

/// First `{seq}` value ([`ExportOptions::start_number`]): `0` is accepted (the Lightroom importer passes it) and names
/// from 1 like `1` does. The accepted ranges of the numeric options are one set for [`ExportOptions::validate`],
/// [`ExportOptions::from_json`], the Lightroom preset importer and the Export dialog (whose sliders stay inside them;
/// a test checks), as the watermark's are (FX-238).
pub const START_NUMBER_RANGE: (u32, u32) = (0, 999_999);
/// Resolution written into the file (pixels per inch); the file's own field is 16 bits.
pub const PPI_RANGE: (u32, u32) = (1, u16::MAX as u32);
/// JPEG file-size limit in KB; `0` is no limit.
pub const LIMIT_KB_RANGE: (u32, u32) = (0, u32::MAX);
/// An output size value (`longEdge`, `shortEdge`, `width`, `height`, `megapixels`, `percent`): the size an export
/// actually gets is bounded by [`Resize::scale`] (65,535 px an edge, 512 megapixels).
pub const RESIZE_VALUE_RANGE: (f64, f64) = (0.0, 1.0e9);

/// Levenshtein distance, for "did you mean" on a misspelled key (both inputs are short).
fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev.get(j).copied().unwrap_or(0) + usize::from(ca != cb);
            let del = prev.get(j + 1).copied().unwrap_or(0) + 1;
            let ins = cur.get(j).copied().unwrap_or(0) + 1;
            if let Some(c) = cur.get_mut(j + 1) {
                *c = sub.min(del).min(ins);
            }
        }
        prev = cur;
    }
    prev.last().copied().unwrap_or(0)
}

/// `unknown parameter \`k\``, naming the closest known key when one is near.
fn unknown_key(what: &str, k: &str, known: &[&str]) -> String {
    let near = known.iter().map(|n| (edit_distance(&k.to_ascii_lowercase(), &n.to_ascii_lowercase()), *n)).filter(|(d, _)| *d <= 2).min();
    match near {
        Some((_, n)) => format!("unknown {what} `{k}` (did you mean `{n}`?)"),
        None => format!("unknown {what} `{k}` (one of {})", known.join(", ")),
    }
}

/// A JSON integer (`92`; never `92.5` or `"92"`), as [`ExportOptions::from_json`] reads them.
fn whole(v: &serde_json::Value) -> Option<i64> {
    v.as_i64()
}

/// A privacy switch read leniently: absent or null is `default`, a boolean is itself, anything else is on (FX-184).
fn fail_closed_bool(v: Option<&serde_json::Value>, default: bool) -> bool {
    match v {
        None | Some(serde_json::Value::Null) => default,
        Some(v) => v.as_bool().unwrap_or(true),
    }
}

/// A `watermark` object as a [`Watermark`]; a legacy `inset` fills whichever of `insetX` and
/// `insetY` is missing.
fn watermark_from_json(v: &serde_json::Value) -> serde_json::Result<Watermark> {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut()
        && let Some(inset) = o.remove("inset")
    {
        o.entry("insetX").or_insert_with(|| inset.clone());
        o.entry("insetY").or_insert(inset);
    }
    serde_json::from_value(v)
}

/// Whether this build can write lossy WebP ([`lcc_codecs::WEBP_LOSSY`]; never the web or Android build), for the UI,
/// which doesn't link the codecs on every target.
pub const WEBP_LOSSY: bool = lcc_codecs::WEBP_LOSSY;

impl ExportOptions {
    /// Whether a WebP export is lossy: asked for, and this build has the encoder ([`lcc_codecs::WEBP_LOSSY`]).
    pub fn webp_lossy(&self) -> bool {
        !self.webp_lossless && lcc_codecs::WEBP_LOSSY
    }

    /// Stored export settings (a saved preset, `prefs.json ▸ lastExport`) with the keys an older or
    /// newer version may have written and this one doesn't know dropped, also inside `watermark`.
    /// [`ExportOptions::validate`] is strict about what a caller types; settings saved on disk are
    /// not the caller's typo, and refusing them would make a preset or Export with Previous fail
    /// for good after an update. A `bitDepth` the stored format doesn't have (written at the
    /// format's own depth before issue #1952) is dropped too.
    pub fn known_keys_only(p: &serde_json::Value) -> serde_json::Value {
        let mut p = Self::known_keys(p);
        Self::drop_unfit_depth(&mut p, ExportFormat::default());
        p
    }

    /// Stored export settings of a Choose folder later export, replayed (Export with Previous) or
    /// saved as a preset: without the folder that export was given. The folder is the answer to one
    /// question; with it kept, `app.export` found a `dir` and never asked again (FX-192), so the
    /// mode stays and the folder goes. Any other mode keeps its `dir`, a setting as in Lightroom's
    /// presets.
    pub fn without_chosen_folder(mut p: serde_json::Value) -> serde_json::Value {
        let choose_later = Self::from_json(&p).destination_mode == DestinationMode::ChooseLater;
        if let Some(o) = p.as_object_mut().filter(|_| choose_later) {
            o.remove("dir");
        }
        p
    }

    /// [`ExportOptions::known_keys_only`] keeping `bitDepth`, for a preset whose format may only be
    /// known once the call's own params (`path`) are merged in.
    pub(crate) fn known_keys(p: &serde_json::Value) -> serde_json::Value {
        let mut p = p.clone();
        if let Some(o) = p.as_object_mut() {
            o.retain(|k, _| OPTION_PARAMS.contains(&k.as_str()) || TARGET_PARAMS.contains(&k.as_str()));
            if let Some(w) = o.get_mut("watermark").and_then(serde_json::Value::as_object_mut) {
                w.retain(|k, _| WATERMARK_PARAMS.contains(&k.as_str()));
            }
        }
        p
    }

    /// Drop a stored `bitDepth` the format `p` exports ([`ExportOptions::export_format`] with
    /// `fallback`) doesn't have: it was written at the format's own depth before issue #1952.
    pub(crate) fn drop_unfit_depth(p: &mut serde_json::Value, fallback: ExportFormat) {
        let format = Self::export_format(p, fallback);
        if let Some(o) = p.as_object_mut()
            && let Some(depth) = o.get("bitDepth").and_then(whole)
            && !Self::bit_depths(format).iter().any(|d| i64::from(d.0) == depth)
        {
            o.remove("bitDepth");
        }
    }

    /// Strict [`ExportOptions::from_json`] for a command that is about to export (issue #181): an
    /// unknown parameter or a value that cannot be read as what it is for is an error, never a
    /// silent default. `app.export` targets (`id`, `ids`, `path`, `dir`, `preset`, `background`)
    /// are accepted and left to the caller.
    pub fn from_params(p: &serde_json::Value) -> crate::Result<Self> {
        Self::from_params_or(p, ExportFormat::default())
    }

    /// [`ExportOptions::from_params`] for a caller that writes `fallback` to a `path` naming no
    /// format; the format returned is [`ExportOptions::export_format`], the one written.
    pub fn from_params_or(p: &serde_json::Value, fallback: ExportFormat) -> crate::Result<Self> {
        let format = Self::export_format(p, fallback);
        Self::validate_as("app.export", p, Some(format))?;
        let o = Self { format, ..Self::from_json(p) };
        // every `{text:…}` of the naming needs its text (asked in the dialog)
        crate::rename::texts_param(&o.naming, p.get("texts")).map_err(|e| crate::EngineError::BadParams { cmd: "app.export".into(), msg: e })?;
        Ok(o)
    }

    /// The extension of `path` when it names a format other than `format` (FX-191): a file with
    /// that name would hold the bytes of one format under the name of another. `None` for a path
    /// naming no format (or none: `output`), the same format under another spelling (`jpg`,
    /// `jpeg`; `dng` for either DNG), and for `Original`, which takes the source's own extension
    /// that a path can't know.
    pub(crate) fn extension_naming_another_format(path: &str, format: ExportFormat) -> Option<String> {
        let ext = std::path::Path::new(path).extension().and_then(|e| e.to_str())?;
        let named = ExportFormat::parse(ext)?;
        let same = matches!(named, ExportFormat::Original) || matches!(format, ExportFormat::Original) || named.extension() == format.extension();
        (!same).then(|| ext.to_string())
    }

    /// The format `app.export` writes: `format` (`null`: the default), else the one the extension of
    /// `path` names, else `fallback` for a path that names none (the desktop app writes JPEG there,
    /// the headless backend PNG), else the default.
    pub fn export_format(p: &serde_json::Value, fallback: ExportFormat) -> ExportFormat {
        use serde_json::Value;
        match (p.get("format"), p.get("path").and_then(Value::as_str)) {
            (Some(f), _) => f.as_str().and_then(ExportFormat::parse).unwrap_or_default(),
            (None, Some(path)) => match ExtensionPick::of(path) {
                Some(ExtensionPick::Still(format)) => format,
                // a movie name or one that names nothing: the caller's fallback (a clip's format is its `videoFormat`)
                Some(ExtensionPick::Movie(_)) | None => fallback,
            },
            (None, None) => ExportFormat::default(),
        }
    }

    /// Check `app.export` params for `cmd` (the command named in the error): every key must be an
    /// export option ([`OPTION_PARAMS`]) or a target ([`TARGET_PARAMS`]), every value must be the
    /// kind of thing its key takes, and a `watermark` object must hold only [`WATERMARK_PARAMS`]
    /// with its sizes in range (issue #183). `null` means "not given", as a dropped key does.
    pub fn validate(cmd: &str, p: &serde_json::Value) -> crate::Result<()> {
        Self::validate_as(cmd, p, Some(Self::export_format(p, ExportFormat::default())))
    }

    /// [`ExportOptions::validate`] with `bitDepth` checked against `format`, the one exported
    /// (`None`: not known yet, as for a preset without `format`).
    pub(crate) fn validate_as(cmd: &str, p: &serde_json::Value, format: Option<ExportFormat>) -> crate::Result<()> {
        use serde_json::Value;
        let bad = |msg: String| crate::cmd::bad(cmd, msg);
        let Some(obj) = p.as_object() else { return Err(bad("params must be an object".into())) };
        let known: Vec<&str> = OPTION_PARAMS.iter().chain(TARGET_PARAMS).copied().collect();
        let int = |k: &str, v: &Value, lo: i64, hi: i64| -> crate::Result<i64> {
            whole(v).filter(|i| (lo..=hi).contains(i)).ok_or_else(|| bad(format!("`{k}` must be an integer {lo}..{hi}")))
        };
        let num = |k: &str, v: &Value, lo: f64, hi: f64| -> crate::Result<f64> {
            v.as_f64().filter(|f| f.is_finite() && (lo..=hi).contains(f)).ok_or_else(|| bad(format!("`{k}` must be a number {lo}..{hi}")))
        };
        fn string<'a>(cmd: &str, k: &str, v: &'a Value) -> crate::Result<&'a str> {
            v.as_str().ok_or_else(|| crate::cmd::bad(cmd, format!("`{k}` must be a string")))
        }
        let boolean = |k: &str, v: &Value| -> crate::Result<bool> { v.as_bool().ok_or_else(|| bad(format!("`{k}` must be true or false"))) };
        // a choice `from_json` reads with the same `parse`, so what passes here is what gets exported
        let parses = |k: &str, v: &Value, parse: fn(&str) -> bool, options: &[&str]| -> crate::Result<()> {
            if parse(string(cmd, k, v)?) { Ok(()) } else { Err(bad(format!("`{k}` must be one of {}", options.join("|")))) }
        };
        for (k, v) in obj {
            if v.is_null() {
                continue;
            }
            match k.as_str() {
                "format" => {
                    if ExportFormat::parse(string(cmd, k, v)?).is_none() {
                        return Err(bad(format!("`{k}` must be one of {}", ExportFormat::NAMES.join("|"))));
                    }
                }
                "quality" | "videoQuality" => {
                    int(k, v, 1, 100)?;
                }
                "videoFormat" => parses(k, v, |s| crate::export_video::VideoFormat::parse(s).is_some(), crate::export_video::VideoFormat::NAMES)?,
                "videoMaxSide" => {
                    let (lo, hi) = crate::export_video::VIDEO_MAX_SIDE_RANGE;
                    if !whole(v).is_some_and(|i| i == 0 || (i64::from(lo)..=i64::from(hi)).contains(&i)) {
                        return Err(bad(format!("`{k}` must be 0 (the clip's size) or an integer {lo}..{hi}")));
                    }
                }
                "ppi" => {
                    int(k, v, i64::from(PPI_RANGE.0), i64::from(PPI_RANGE.1))?;
                }
                "limitKb" => {
                    int(k, v, i64::from(LIMIT_KB_RANGE.0), i64::from(LIMIT_KB_RANGE.1))?;
                }
                "startNumber" => {
                    int(k, v, i64::from(START_NUMBER_RANGE.0), i64::from(START_NUMBER_RANGE.1))?;
                }
                "bitDepth" => {
                    if !matches!(whole(v), Some(8 | 10 | 16 | 32)) {
                        return Err(bad(format!("`{k}` must be 8, 10, 16 or 32")));
                    }
                }
                // a size number: the keys come from the one size table ([`SIZE_SINGLE_KEYS`], [`SIZE_BOX_KEYS`])
                size if size_key_counts_pixels(size).is_some() => {
                    let n = num(k, v, RESIZE_VALUE_RANGE.0, RESIZE_VALUE_RANGE.1)?;
                    // under a pixel would be rounded to a 1 px file (or a box 0 px high)
                    if size_key_counts_pixels(size) == Some(true) && n > 0.0 && n < 1.0 {
                        return Err(bad(format!("`{k}` must be 0 (full size) or at least 1 pixel")));
                    }
                }
                "fit" => parses(k, v, |s| fit_bounds_each_edge(s).is_some(), &["dimensions", "widthHeight"])?,
                SIZE_OBJECT_KEY => {
                    let Some(r) = v.as_object() else { return Err(bad(format!("`{k}` must be an object {{mode, value, height?, dontEnlarge?}}"))) };
                    if let Some(x) = r.keys().find(|x| !matches!(x.as_str(), "mode" | "value" | "height" | "dontEnlarge")) {
                        return Err(bad(unknown_key("resize key", x, &["mode", "value", "height", "dontEnlarge"])));
                    }
                    let size = serde_json::from_value::<Resize>(v.clone()).map_err(|e| bad(format!("`{k}`: {e}")))?;
                    // a key left out takes `Resize`'s default, 2048 whatever the mode: not what was asked
                    let Some(value) = r.get("value") else { return Err(bad(format!("`{k}` needs `value` (0 = full size)"))) };
                    let value = num("resize.value", value, RESIZE_VALUE_RANGE.0, RESIZE_VALUE_RANGE.1)?;
                    if size.mode.counts_pixels() && value > 0.0 && value < 1.0 {
                        return Err(bad("`resize.value` must be 0 (full size) or at least 1 pixel".into()));
                    }
                    if size.mode.is_box() && value > 0.0 && (!r.contains_key("height") || size.height < 1) {
                        return Err(bad("`resize` of a width by height needs `height`, at least 1 pixel".into()));
                    }
                }
                "dontEnlarge" | "removeLocation" | "removePersonInfo" | "background" | "hdr" | "jxlLossless" | "webpLossless" | "jxlProgressive" => {
                    boolean(k, v)?;
                }
                "addToPhotos" => {
                    if boolean(k, v)?
                        && let Some(why) = apple_photos_unsupported()
                    {
                        return Err(bad(per_file(&format!("`{k}`"), &why)));
                    }
                }
                "photosAlbum" => {
                    if string(cmd, k, v)?.contains('\0') {
                        return Err(bad(format!("`{k}` can't contain a NUL character")));
                    }
                }
                "subfolder" => {
                    if let Some(why) = subfolder_problem(string(cmd, k, v)?) {
                        return Err(bad(per_file(&format!("`{k}`"), &why)));
                    }
                }
                "naming" | "customText" | "path" | "dir" | "preset" => {
                    string(cmd, k, v)?;
                }
                "texts" => {
                    let Some(o) = v.as_object() else { return Err(bad(format!("`{k}` must be an object of label: text"))) };
                    if o.values().any(|t| !t.is_string()) {
                        return Err(bad(format!("`{k}`: each text must be a string")));
                    }
                }
                "sharpen" => parses(k, v, |s| SharpenFor::parse(s).is_some(), &["none", "screen", "matte", "glossy"])?,
                "sharpenAmount" => parses(k, v, |s| SharpenAmount::parse(s).is_some(), &["low", "standard", "high"])?,
                "hdrMode" => parses(k, v, |s| HdrMode::parse(s).is_some(), &["hdr", "gainMap"])?,
                "hdrTransfer" => parses(k, v, |s| HdrCurve::parse(s).is_some(), &["pq", "hlg"])?,
                "conflict" => parses(k, v, |s| Conflict::parse(s).is_some(), &["unique", "overwrite", "skip"])?,
                "destinationMode" => parses(k, v, |s| DestinationMode::parse(s).is_some(), &["specificFolder", "sameAsOriginal", "chooseLater"])?,
                "tiffCompression" => parses(k, v, |s| tiff_compression(s).is_some(), &["none", "lzw", "zip", "packBits"])?,
                "jxlEffort" => parses(k, v, |s| JxlEffort::parse(s).is_some(), &["fast", "normal"])?,
                "exrPrimaries" => parses(k, v, |s| ExrPrimaries::parse(s).is_some(), ExrPrimaries::NAMES)?,
                "dngCompression" => {
                    serde_json::from_value::<DngCompression>(v.clone())
                        .map_err(|_| bad(format!("`{k}` must be one of lossless|deflate|uncompressed|lossy")))?;
                }
                "metadata" => parses(
                    k,
                    v,
                    |s| MetadataPolicy::parse(s).is_some(),
                    &["all", "allExceptCamera", "copyright", "copyrightContact", "none", "custom"],
                )?,
                "metadataFields" => {
                    // keys this version doesn't know are kept and never exported (a newer version's, or misspelt: the export says so)
                    let ok = v.as_array().is_some_and(|a| {
                        a.len() <= MAX_METADATA_FIELDS
                            && a.iter().all(|s| s.as_str().is_some_and(|s| !s.is_empty() && s.len() <= MAX_METADATA_FIELD_BYTES))
                    });
                    if !ok {
                        return Err(bad(format!("`{k}` must be a list of metadata groups (up to {MAX_METADATA_FIELDS} names)")));
                    }
                }
                "colorSpace" => {
                    if OutputSpace::parse(string(cmd, k, v)?).is_none() {
                        return Err(bad(format!("`{k}` must be one of srgb|displayP3|adobeRgb|proPhoto|rec2020")));
                    }
                }
                "watermark" => Self::validate_watermark(cmd, v)?,
                "pluginDestination" => {
                    // {plugin, destination, args?}: a plug-in export destination run after the files are written
                    if !is_plugin_destination(v) {
                        return Err(bad(format!("`{k}` must be {{plugin, destination, args?: object}}")));
                    }
                }
                "id" => {
                    int(k, v, 0, i64::MAX)?;
                }
                "ids" => {
                    let Some(a) = v.as_array() else {
                        return Err(bad(format!("`{k}` must be an array of photo ids")));
                    };
                    if let Some(e) = crate::bad_ids_entry(a) {
                        return Err(bad(e));
                    }
                }
                _ => return Err(bad(unknown_key("parameter", k, &known))),
            }
        }
        // a gain map needs a format that can carry one, and an SDR base image to carry it in
        if obj.get("hdr").and_then(Value::as_bool) == Some(true)
            && obj.get("hdrMode").and_then(Value::as_str).and_then(HdrMode::parse) == Some(HdrMode::GainMap)
            && let Some(format) = format
        {
            let name = serde_json::to_value(format).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
            let why = match format {
                ExportFormat::Jpeg => None,
                ExportFormat::Avif | ExportFormat::Jxl => {
                    obj.get("bitDepth").and_then(whole).filter(|d| *d != 8).map(|_| "the base image of a gain map is 8-bit: drop `bitDepth`")
                }
                _ => Some("only JPEG, AVIF and JPEG XL can carry a gain map (`hdrMode: \"gainMap\"`)"),
            };
            if let Some(why) = why {
                return Err(bad(format!("`hdrMode`: {why} for {name}")));
            }
        }
        // a custom metadata selection names its groups, and only it does; an Original's file is copied unchanged
        let custom = obj.get("metadata").and_then(Value::as_str).and_then(MetadataPolicy::parse) == Some(MetadataPolicy::Custom);
        let fields = obj.get("metadataFields").is_some_and(|v| !v.is_null());
        if custom && !fields {
            return Err(bad("`metadata: \"custom\"` needs `metadataFields`: the groups to export".into()));
        }
        if fields && !custom {
            return Err(bad("`metadataFields` only goes with `metadata: \"custom\"`".into()));
        }
        if custom && format == Some(ExportFormat::Original) {
            return Err(bad(ORIGINAL_CUSTOM.into()));
        }
        // issue #1952: a depth the format doesn't have would be written at the format's own depth
        if let (Some(format), Some(depth)) = (format, obj.get("bitDepth").and_then(whole)) {
            let mut depths: Vec<u8> = Self::bit_depths(format).iter().map(|d| d.0).collect();
            if !depths.iter().any(|d| i64::from(*d) == depth) {
                depths.sort_unstable();
                let mut list: Vec<String> = depths.iter().map(u8::to_string).collect();
                let last = list.pop().unwrap_or_default();
                let list = if list.is_empty() { last } else { format!("{} or {last}", list.join(", ")) };
                let name = serde_json::to_value(format).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
                return Err(bad(format!("`bitDepth` must be {list} for {name}")));
            }
        }
        Ok(())
    }

    /// A `watermark` value: text, or an object of [`WATERMARK_PARAMS`] (issue #183).
    pub(crate) fn validate_watermark(cmd: &str, v: &serde_json::Value) -> crate::Result<()> {
        use serde_json::Value;
        let bad = |msg: String| crate::cmd::bad(cmd, msg);
        let obj = match v {
            Value::String(_) => return Ok(()),
            Value::Object(o) => o,
            _ => {
                return Err(bad(
                    "`watermark` must be text or an object {text, vertical, size, opacity, anchor, insetX, insetY, inset, rotation, color, shadow, image, imageWidth}".into(),
                ));
            }
        };
        let frac = |k: &str, v: &Value, (lo, hi): (f32, f32), unit: &str| -> crate::Result<()> {
            match v.as_f64() {
                Some(f) if f.is_finite() && (f64::from(lo)..=f64::from(hi)).contains(&f) => Ok(()),
                _ => Err(bad(format!("`watermark.{k}` must be a number {lo}..{hi} ({unit})"))),
            }
        };
        for (k, v) in obj {
            if v.is_null() {
                continue;
            }
            match k.as_str() {
                "text" | "image" => {
                    v.as_str().ok_or_else(|| bad(format!("`watermark.{k}` must be a string")))?;
                }
                "vertical" | "shadow" => {
                    v.as_bool().ok_or_else(|| bad(format!("`watermark.{k}` must be true or false")))?;
                }
                "size" => frac(k, v, WATERMARK_SIZE_RANGE, "fraction of the short edge")?,
                "opacity" => frac(k, v, (0.0, 1.0), "0 = invisible, 1 = solid")?,
                "insetX" | "insetY" | "inset" => frac(k, v, WATERMARK_INSET_RANGE, "fraction of the short edge")?,
                "imageWidth" => frac(k, v, WATERMARK_IMAGE_WIDTH_RANGE, "fraction of the photo's width")?,
                "rotation" => {
                    if !matches!(whole(v), Some(0 | 90 | 180 | 270)) {
                        return Err(bad("`watermark.rotation` must be 0, 90, 180 or 270 (degrees clockwise)".into()));
                    }
                }
                "anchor" => {
                    serde_json::from_value::<Anchor>(v.clone()).map_err(|_| {
                        bad("`watermark.anchor` must be one of topLeft|top|topRight|left|center|right|bottomLeft|bottom|bottomRight".into())
                    })?;
                }
                "color" => {
                    let ok = v.as_array().is_some_and(|a| a.len() == 3 && a.iter().all(|c| matches!(whole(c), Some(0..=255))));
                    if !ok {
                        return Err(bad("`watermark.color` must be [r, g, b] with 0..255 each (sRGB)".into()));
                    }
                }
                _ => return Err(bad(unknown_key("watermark key", k, WATERMARK_PARAMS))),
            }
        }
        watermark_from_json(v).map(|_| ()).map_err(|e| bad(format!("`watermark`: {e}")))
    }

    /// Read options from command params (`format`, `quality`, `limitKb`, `sharpen`, `sharpenAmount`,
    /// `naming`, `metadata`, `removeLocation`, `removePersonInfo`, `watermark`, `colorSpace`, `bitDepth`, `ppi`,
    /// `addToPhotos`, `photosAlbum`) and the
    /// size: one of `longEdge`, `shortEdge`, `width`, `height` (both = fit inside W × H),
    /// `megapixels`, `percent` (absent or 0 = full size), or a [`Resize`] object as `resize`; plus
    /// `dontEnlarge` (default true).
    ///
    /// Lenient: anything unknown or unreadable falls back to the default, which suits stored
    /// prefs and dialog prefill, except the privacy keys (`metadata`, `removeLocation`,
    /// `removePersonInfo`), which fall back to embedding nothing and removing. A command that is
    /// about to export uses [`ExportOptions::from_params`], which validates first.
    pub fn from_json(p: &serde_json::Value) -> Self {
        use serde_json::Value;
        let d = Self::default();
        let s = |k: &str| p.get(k).and_then(Value::as_str);
        let u = |k: &str| p.get(k).and_then(Value::as_u64);
        fn enm<T: serde::de::DeserializeOwned>(p: &Value, k: &str) -> Option<T> {
            p.get(k).cloned().and_then(|v| serde_json::from_value(v).ok())
        }
        Self {
            format: s("format").and_then(ExportFormat::parse).unwrap_or(d.format),
            quality: u("quality").map_or(d.quality, |q| q.clamp(1, 100) as u8),
            resize: Self::resize_from_json(p),
            ppi: u("ppi").filter(|v| *v > 0).map_or(d.ppi, |v| v.min(u64::from(PPI_RANGE.1)) as u16),
            limit_kb: u("limitKb").filter(|v| *v > 0).map(|v| v.min(u64::from(LIMIT_KB_RANGE.1)) as u32),
            sharpen: s("sharpen").and_then(SharpenFor::parse).unwrap_or(d.sharpen),
            sharpen_amount: s("sharpenAmount").and_then(SharpenAmount::parse).unwrap_or(d.sharpen_amount),
            naming: s("naming").map_or(d.naming, str::to_string),
            start_number: u("startNumber").map_or(d.start_number, |v| v.min(u64::from(START_NUMBER_RANGE.1)) as u32),
            custom_text: s("customText").map_or(d.custom_text, str::to_string),
            texts: p
                .get("texts")
                .and_then(serde_json::Value::as_object)
                .map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).take(64).collect())
                .unwrap_or_default(),
            destination_mode: s("destinationMode").and_then(DestinationMode::parse).unwrap_or(d.destination_mode),
            // stored prefs are read leniently: a subfolder that is a path becomes one folder name
            subfolder: s("subfolder").map_or(d.subfolder, |v| {
                let v = crate::rename::one_path_segment(v.trim(), '_');
                if subfolder_problem(&v).is_some() { String::new() } else { v }
            }),
            conflict: s("conflict").and_then(Conflict::parse).unwrap_or(d.conflict),
            tiff_compression: s("tiffCompression").and_then(tiff_compression).unwrap_or(d.tiff_compression),
            dng_compression: enm(p, "dngCompression").unwrap_or(d.dng_compression),
            // the privacy keys fail closed: a value that is there but can't be read (a newer build's, one edited by
            // hand) embeds nothing and removes, rather than falling back to everything (FX-184); absent or null
            // keeps the default
            metadata: match p.get("metadata").filter(|v| !v.is_null()) {
                None => d.metadata,
                Some(v) => v.as_str().and_then(MetadataPolicy::parse).unwrap_or(MetadataPolicy::None),
            },
            remove_location: fail_closed_bool(p.get("removeLocation"), d.remove_location),
            remove_person_info: fail_closed_bool(p.get("removePersonInfo"), d.remove_person_info),
            // the groups of a custom selection: missing or unreadable is no group (it never exports more than ticked);
            // beside one of the other choices they are ignored
            metadata_fields: match p.get("metadata").and_then(Value::as_str).and_then(MetadataPolicy::parse) {
                Some(MetadataPolicy::Custom) => MetadataFields::from_json(p.get("metadataFields")),
                _ => MetadataFields::default(),
            },
            watermark: match p.get("watermark") {
                Some(Value::String(t)) => Some(Watermark { text: t.clone(), ..Default::default() }),
                Some(v @ Value::Object(_)) => watermark_from_json(v).ok(),
                _ => None,
            }
            .filter(|w: &Watermark| !w.text.trim().is_empty() || !w.image.trim().is_empty()),
            color_space: s("colorSpace").and_then(OutputSpace::parse).unwrap_or(d.color_space),
            bit_depth: u("bitDepth").filter(|b| matches!(b, 8 | 10 | 16 | 32)).map(|b| b as u8),
            hdr: p.get("hdr").and_then(Value::as_bool).unwrap_or(d.hdr),
            hdr_mode: s("hdrMode").and_then(HdrMode::parse).unwrap_or(d.hdr_mode),
            hdr_transfer: s("hdrTransfer").and_then(HdrCurve::parse).unwrap_or(d.hdr_transfer),
            jxl_lossless: p.get("jxlLossless").and_then(Value::as_bool).unwrap_or(d.jxl_lossless),
            webp_lossless: p.get("webpLossless").and_then(Value::as_bool).unwrap_or(d.webp_lossless),
            jxl_effort: s("jxlEffort").and_then(JxlEffort::parse).unwrap_or(d.jxl_effort),
            jxl_progressive: p.get("jxlProgressive").and_then(Value::as_bool).unwrap_or(d.jxl_progressive),
            add_to_photos: p.get("addToPhotos").and_then(Value::as_bool).unwrap_or(d.add_to_photos),
            photos_album: s("photosAlbum").map_or(d.photos_album, |a| a.trim().to_string()),
            video_format: s("videoFormat").and_then(crate::export_video::VideoFormat::parse).unwrap_or(d.video_format),
            video_quality: u("videoQuality").map_or(d.video_quality, |q| q.clamp(1, 100) as u8),
            video_max_side: u("videoMaxSide").filter(|v| *v > 0).map(|v| {
                v.clamp(u64::from(crate::export_video::VIDEO_MAX_SIDE_RANGE.0), u64::from(crate::export_video::VIDEO_MAX_SIDE_RANGE.1)) as u32
            }),
            exr_primaries: s("exrPrimaries").and_then(ExrPrimaries::parse).unwrap_or(d.exr_primaries),
            size_is_default: false,
        }
    }

    fn resize_from_json(p: &serde_json::Value) -> Option<Resize> {
        use serde_json::Value;
        let f = |k: &str| p.get(k).and_then(Value::as_f64).filter(|v| *v > 0.0);
        let [width_key, height_key] = SIZE_BOX_KEYS;
        let dont_enlarge = p.get("dontEnlarge").and_then(Value::as_bool).unwrap_or(true);
        if let Some(r) = p.get(SIZE_OBJECT_KEY).filter(|v| v.is_object()) {
            let r: Resize = serde_json::from_value(r.clone()).ok()?;
            return (r.value > 0.0).then_some(Resize { dont_enlarge: p.get("dontEnlarge").and_then(Value::as_bool).unwrap_or(r.dont_enlarge), ..r });
        }
        let r = |mode, value: f64| Resize { mode, value: value.min(65_535.0) as f32, height: 0, dont_enlarge };
        // `fit: widthHeight` binds each edge to its own number; the default fits either orientation
        let bound = p.get("fit").and_then(Value::as_str).and_then(fit_bounds_each_edge) == Some(true);
        Some(match (f(width_key), f(height_key)) {
            (Some(w), Some(h)) => {
                Resize { height: h.min(65_535.0) as u32, ..r(if bound { ResizeMode::WidthHeight } else { ResizeMode::Dimensions }, w) }
            }
            (Some(w), None) => r(ResizeMode::Width, w),
            (None, Some(h)) => r(ResizeMode::Height, h),
            (None, None) => {
                // the first single-number key given, in the table's order
                let (mode, v) = SIZE_SINGLE_KEYS.iter().find_map(|(key, mode)| f(key).map(|v| (*mode, v)))?;
                r(mode, v)
            }
        })
    }

    /// These options as `app.export` params ([`ExportOptions::from_json`] reads them back
    /// unchanged; full size is written as `longEdge: 0`).
    pub fn to_json(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or_default();
        if let Some(o) = v.as_object_mut() {
            o.remove("resize");
            if let Some(sz) = Self::resize_json(self.resize.as_ref()).as_object() {
                o.extend(sz.clone());
            }
            if self.resize.is_none() {
                o.insert("longEdge".into(), 0.into());
            }
            if self.metadata == MetadataPolicy::Custom {
                o.insert("metadataFields".into(), self.metadata_fields.to_json());
            }
            o.retain(|_, v| !v.is_null());
        }
        v
    }

    /// The size an export gets when it names none, for the MCP `export` tool and the headless backend (the one place
    /// that decides, so the tool, which forwards the size to a backend that has no default of its own, and the headless
    /// backend, which applies it itself, agree): [`DEFAULT_EXPORT_LONG_EDGE`] for a rendered picture, and `None` when
    ///
    /// - any of `layers` (the call's params, and its preset's params when it names one) names a size (even 0 = full size),
    /// - the format is not a rendered one: a copy of the original, or a DNG, is written as it is unless a size is asked for,
    /// - a `path` names a movie (`.mp4`, `.mov`): the file is a clip's movie, which a still's size never applies to.
    ///
    /// `format` is the format the export is written in, when the caller has resolved it; `None` reads it from the
    /// layers (`format`, else the extension of `path`), as the tool does before the backend has.
    /// A video clip exported to a folder in a rendered format is a movie too: [`ExportOptions::apply_default_size`] marks
    /// the size as the default, so the clip does not report it as ignored.
    pub fn default_size(layers: &[&serde_json::Value], format: Option<ExportFormat>) -> Option<Resize> {
        if layers.iter().any(|l| Self::has_size_param(l)) {
            return None;
        }
        let path = layers.iter().find_map(|l| l.get("path").and_then(serde_json::Value::as_str));
        if matches!(path.and_then(ExtensionPick::of), Some(ExtensionPick::Movie(_))) {
            return None;
        }
        let format = format.or_else(|| {
            let named = layers.iter().find_map(|l| l.get("format").and_then(serde_json::Value::as_str));
            match named {
                Some(name) => ExportFormat::parse(name),
                None => match path.and_then(ExtensionPick::of) {
                    Some(ExtensionPick::Still(f)) => Some(f),
                    _ => None,
                },
            }
        });
        if format.is_some_and(|f| !f.is_rendered()) {
            return None;
        }
        Some(Resize::long_edge(DEFAULT_EXPORT_LONG_EDGE))
    }

    /// Give these options [`ExportOptions::default_size`] of `p` (the call's resolved params), marked as the default.
    /// Whether it applied.
    pub fn apply_default_size(&mut self, p: &serde_json::Value) -> bool {
        match Self::default_size(&[p], Some(self.format)) {
            Some(resize) => {
                self.resize = Some(resize);
                self.size_is_default = true;
                true
            }
            None => false,
        }
    }

    /// Whether `p` names an output size (any of [`SIZE_PARAMS`], even 0 = full size; `null` is "not given").
    pub fn has_size_param(p: &serde_json::Value) -> bool {
        SIZE_PARAMS.iter().any(|k| p.get(k).is_some_and(|v| !v.is_null()))
    }

    /// The size params of [`ExportOptions::from_json`] for `resize` (`{}` = full size).
    pub fn resize_json(resize: Option<&Resize>) -> serde_json::Value {
        match resize {
            None => serde_json::json!({}),
            Some(r) => serde_json::json!({"resize": r, "dontEnlarge": r.dont_enlarge}),
        }
    }

    /// The sample format the file is written with (unsupported requests fall back to the closest).
    pub fn effective_depth(&self) -> OutputDepth {
        if self.gain_map() {
            OutputDepth::U8
        } else if self.hdr_output() {
            OutputDepth::F32Hdr
        } else {
            (self.format.caps().samples)(self.bit_depth)
        }
    }

    /// The bit depths `format` offers (value, label); the first is its default.
    pub fn bit_depths(format: ExportFormat) -> &'static [(u8, &'static str)] {
        format.caps().depths
    }

    /// Whether these options write HDR files (for photos edited in HDR): JPEG (gain map), AVIF,
    /// PNG or JPEG XL (PQ), OpenEXR, Render to DNG, or 32-bit float TIFF with [`ExportOptions::hdr`].
    pub fn hdr_output(&self) -> bool {
        self.hdr
            && match self.format.caps().hdr {
                HdrKind::None => false,
                HdrKind::FloatAt32 => self.bit_depth == Some(32),
                HdrKind::GainMap | HdrKind::Float | HdrKind::GainMapOrFloat => true,
            }
    }

    /// Whether these options write an SDR base image with an ISO 21496-1 gain map: JPEG with
    /// [`ExportOptions::hdr`], AVIF and JPEG XL with [`HdrMode::GainMap`] (which needs
    /// [`ExportOptions::hdr`], as every HDR output does).
    pub fn gain_map(&self) -> bool {
        self.hdr
            && match self.format.caps().hdr {
                HdrKind::GainMap => true,
                HdrKind::GainMapOrFloat => self.hdr_mode == HdrMode::GainMap,
                HdrKind::None | HdrKind::Float | HdrKind::FloatAt32 => false,
            }
    }

    /// The colour space the file is actually written in (AVIF: sRGB; AVIF, PNG and JPEG XL HDR:
    /// Rec. 2020; lossy JPEG XL: Adobe RGB and ProPhoto as Rec. 2020, the widest space its encoder
    /// can declare without a profile). A gain map file's base image is an SDR image in the
    /// format's ordinary space.
    pub fn effective_space(&self) -> OutputSpace {
        match self.format {
            f if f.caps().hdr_rec2020 && self.hdr && !self.gain_map() => OutputSpace::Rec2020,
            // rendered in the working primaries; ACEScg is converted to when the file is written
            ExportFormat::Exr => OutputSpace::Rec2020,
            ExportFormat::Avif => OutputSpace::Srgb,
            ExportFormat::Jxl if !self.jxl_lossless && matches!(self.color_space, OutputSpace::AdobeRgb | OutputSpace::ProPhoto) => {
                OutputSpace::Rec2020
            }
            _ => self.color_space,
        }
    }

    /// The JPEG XL encoder settings for these options, writing samples in `space`.
    fn jxl(&self, space: OutputSpace, hdr: bool) -> JxlOptions {
        let colour = match space {
            _ if hdr => JxlColour::Rec2020Pq,
            OutputSpace::DisplayP3 => JxlColour::DisplayP3,
            OutputSpace::Rec2020 => JxlColour::Rec2020,
            // lossless files carry the ICC profile; lossy ones never get here (`effective_space`)
            OutputSpace::Srgb | OutputSpace::AdobeRgb | OutputSpace::ProPhoto => JxlColour::Srgb,
        };
        JxlOptions { quality: self.quality, lossless: self.jxl_lossless, effort: self.jxl_effort, progressive: self.jxl_progressive, colour }
    }

    /// Whether these settings put the camera's make and model in the file.
    fn writes_camera(&self) -> bool {
        match self.metadata {
            MetadataPolicy::All => true,
            MetadataPolicy::Custom => self.metadata_fields.has(MetadataGroup::Camera),
            MetadataPolicy::AllExceptCamera | MetadataPolicy::None | MetadataPolicy::Copyright | MetadataPolicy::CopyrightContact => false,
        }
    }

    /// Whether a file these settings write may name this app (the software tag, the XMP toolkit, a DNG's or OpenEXR's
    /// writer): not under a custom selection without the Software group. Every writer asks here.
    pub(crate) fn names_the_app(&self) -> bool {
        self.metadata != MetadataPolicy::Custom || self.metadata_fields.has(MetadataGroup::Software)
    }

    /// The naming tags of `p`'s file name that hold a value and give nothing, because these settings leave it out of
    /// the file ([`name_tag_override`]).
    fn withheld_name_tags(&self, p: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog) -> Vec<String> {
        let kept = name_fields(p, catalog, self);
        let mut out: Vec<String> = Vec::new();
        for tag in crate::rename::template_tags(&self.naming) {
            let token = tag.trim_start_matches('{').trim_end_matches('}');
            let name = token.split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
            if name_tag_override(&name, &kept).is_some_and(|v| v.is_empty())
                && !crate::rename::expand_tokens(tag, p, 1, 1).is_empty()
                && !out.iter().any(|t| t == tag)
            {
                out.push(tag.to_string());
            }
        }
        out
    }

    /// Output file name for photo `p` of `catalog` at 1-based position `seq` in a batch (the original's
    /// extension is kept for [`ExportFormat::Original`]). A naming tag never puts into the name what these
    /// settings keep out of the file ([`name_tag_override`]).
    pub fn file_name_for(&self, p: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, seq: usize) -> String {
        self.file_name_and_cut(p, catalog, seq).0
    }

    /// [`Self::file_name_for`], and whether the name had to be cut to fit a file system's name length
    /// ([`crate::rename::MAX_NAME_BYTES`], less what is added after naming): a long `{title}`, `{creator}`
    /// or `{folder}` would otherwise fail at write time with a bare "File name too long" (FX-224).
    pub fn file_name_and_cut(&self, p: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, seq: usize) -> (String, bool) {
        let base = if self.naming.trim().is_empty() { "{name}" } else { self.naming.as_str() };
        let n = seq + self.start_number.max(1) as usize - 1;
        let base = crate::rename::fill_texts(base, &|l| self.texts.get(l).cloned());
        // `{custom}` is one of the expansion's tokens, so its text counts toward the expansion's cap
        // however often the template repeats it; like a `{text:…}` text, it is at most `MAX_TEXT` characters
        let custom = crate::rename::custom_token(&self.custom_text);
        let kept = name_fields(p, catalog, self);
        // a leading tag the settings left empty would leave its separator in front, and a name starting "-" reads as an
        // option to command-line tools: the template's own front (the withheld tags and the separators after them) is
        // left out, decided by what the template put there, never by trimming the expanded text, which would also eat
        // a leading `_` or `-` of the photo's own name (a template that itself starts with a separator keeps it)
        let template = base.get(leading_withheld_len(&base, &self.withheld_name_tags(p, catalog))..).unwrap_or(&base);
        let name = crate::rename::expand_tokens_with(template, p, n, 3, &|token, arg, tag| {
            custom(token, arg, tag).or_else(|| name_tag_override(token, &kept))
        });
        let mut name = portable_stem(&name);
        let (stem, ext) = p.file_name.rsplit_once('.').unwrap_or((&p.file_name, ""));
        // the catalog's own file name is cleaned like the expansion: a supplied catalog may hold separators
        let ext = crate::rename::one_path_segment(ext, '_');
        let ext = ext.as_str();
        if name.trim().is_empty() {
            // every token came out empty (no title, no capture time…): keep the original name
            name = portable_stem(stem);
        }
        if name.is_empty() {
            // nothing of that name is left either (`..jpg`): never a hidden `.jpg`
            name = crate::rename::FALLBACK_STEM.into();
        }
        let out_ext = if self.format == ExportFormat::Original { ext } else { self.format.extension() };
        let (name, cut) = crate::rename::cap_stem_bytes(name, out_ext.len());
        if self.format == ExportFormat::Original {
            let base = name.trim_end_matches('.');
            (if ext.is_empty() { base.to_string() } else { format!("{base}.{ext}") }, cut)
        } else {
            (format!("{name}.{}", self.format.extension()), cut)
        }
    }
}

/// The length in bytes of the front of `template` that withheld tags leave behind: the tags of `withheld` (as the template
/// writes them, braces included) and, once one has been left out, the `-`, `_` and spaces after it. A separator before
/// the first withheld tag is the template's own and stays; so does everything from the first other tag or text on.
fn leading_withheld_len(template: &str, withheld: &[String]) -> usize {
    let mut at = 0;
    let mut left_out = false;
    while let Some(rest) = template.get(at..) {
        if rest.starts_with('{') {
            let Some(tag) = rest.find('}').and_then(|end| rest.get(..=end)) else { break };
            if !withheld.iter().any(|w| w == tag) {
                break;
            }
            left_out = true;
            at += tag.len();
        } else if left_out && rest.starts_with(['-', '_', ' ']) {
            at += 1;
        } else {
            break;
        }
    }
    at
}

/// A file name stem every file system takes ([`crate::rename::portable_name`], forbidden characters
/// becoming `_`).
pub(crate) fn portable_stem(name: &str) -> String {
    crate::rename::portable_name(name, '_')
}

/// Output sharpening of an 8-bit image encoded in `space`: an unsharp mask on its luma ([`unsharp`]).
pub fn output_sharpen(img: &mut Rgba8, space: OutputSpace, target: SharpenFor, amount: SharpenAmount) {
    output_sharpen_at(img, space, target, amount, 1.0);
}

/// [`output_sharpen`] of a picture made at `scale` times the size of the file it previews ([`unsharp`]).
fn output_sharpen_at(img: &mut Rgba8, space: OutputSpace, target: SharpenFor, amount: SharpenAmount, scale: f32) {
    if !sharpens(img.width, img.height, target) {
        return;
    }
    let src: Vec<[f32; 3]> = img.data.iter().map(|p| [p[0] as f32, p[1] as f32, p[2] as f32]).collect();
    if let Some(out) = unsharp(img.width, img.height, &src, space.luma(), target, amount, scale) {
        for (p, v) in img.data.iter_mut().zip(out) {
            for c in 0..3 {
                p[c] = v[c].round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// [`output_sharpen`] on a high-bit-depth image. Float images hold scene-linear values; they are
/// sharpened on the sRGB curve's (perceptual) axis, extended past 1.0, so a float export gets the
/// same sharpening as an 8- or 16-bit one rather than more in the shadows and less in the highlights.
pub fn output_sharpen_deep(img: &mut DeepImage, target: SharpenFor, amount: SharpenAmount) {
    output_sharpen_deep_at(img, target, amount, 1.0);
}

/// [`output_sharpen_deep`] of a picture made at `scale` times the size of the file it previews ([`unsharp`]).
fn output_sharpen_deep_at(img: &mut DeepImage, target: SharpenFor, amount: SharpenAmount, scale: f32) {
    let (w, h) = (img.width, img.height);
    let weights = img.space.luma();
    if !sharpens(w, h, target) {
        return;
    }
    match &mut img.samples {
        DeepSamples::U16(v) => {
            let src: Vec<[f32; 3]> = v.as_chunks::<3>().0.iter().map(|c| [c[0] as f32, c[1] as f32, c[2] as f32]).collect();
            if let Some(out) = unsharp(w, h, &src, weights, target, amount, scale) {
                for (d, s) in v.iter_mut().zip(out.as_flattened()) {
                    *d = s.round().clamp(0.0, 65535.0) as u16;
                }
            }
        }
        DeepSamples::F32(v) => {
            // A NaN or infinite sample would poison its neighbours' blur and local range; treat it as black.
            let encode = |x: f32| if x.is_finite() { lcc_color::transfer::linear_to_srgb(x.max(0.0)) } else { 0.0 };
            let src: Vec<[f32; 3]> = v.as_chunks::<3>().0.iter().map(|c| [c[0], c[1], c[2]].map(encode)).collect();
            if let Some(out) = unsharp(w, h, &src, weights, target, amount, scale) {
                for (d, s) in v.iter_mut().zip(out.as_flattened()) {
                    *d = lcc_color::transfer::srgb_to_linear(s.max(0.0));
                }
            }
        }
    }
}

/// Whether output sharpening for `target` changes a `w × h` image ([`unsharp`] returns `None` otherwise):
/// without it the float copy of the image is never made.
fn sharpens(w: usize, h: usize, target: SharpenFor) -> bool {
    target != SharpenFor::None && w >= 3 && h >= 3
}

/// The radius, in a picture's own pixels, of a mask of `sigma` file pixels when the picture is `scale` times the
/// file's size (a preview made smaller): `sigma × scale`, but never below [`MIN_SHARPEN_SIGMA`]. A mask under a
/// pixel across blurs nothing, so a preview far smaller than its file shows little of the file's sharpening, as the
/// file shown at that size would. A `scale` outside 0 to 1 (or not a number) is the file's own, 1.
fn sharpen_sigma(sigma: f32, scale: f32) -> f32 {
    let scale = if scale.is_finite() { scale.clamp(0.0, 1.0) } else { 1.0 };
    (sigma * scale).max(MIN_SHARPEN_SIGMA)
}

/// The sharpened values of `src` (`w × h`), or `None` when nothing is to be done ([`lcc_raster::unsharp_luma`]):
/// the output sharpening kernel (luma only, no colour fringes, overshoot limited) at the output's own pixel scale,
/// with the radius and amount of the `target` medium and `amount` strength ([`lcc_raster::SharpenMedium`],
/// [`lcc_raster::SharpenStrength`]: print media blur more than a screen and get a wider, stronger mask). `weights`
/// are the luminance weights of the values' RGB primaries. `scale` is `src`'s size over the file's when `src` is a
/// preview made smaller than the file (1 for the file): the radius is in the file's pixels, so it shrinks with it
/// ([`sharpen_sigma`]).
fn unsharp(w: usize, h: usize, src: &[[f32; 3]], weights: [f32; 3], target: SharpenFor, amount: SharpenAmount, scale: f32) -> Option<Vec<[f32; 3]>> {
    let medium = match target {
        SharpenFor::None => return None,
        SharpenFor::Screen => SharpenMedium::Screen,
        SharpenFor::Glossy => SharpenMedium::Glossy,
        SharpenFor::Matte => SharpenMedium::Matte,
    };
    let strength = match amount {
        SharpenAmount::Low => SharpenStrength::Low,
        SharpenAmount::Standard => SharpenStrength::Standard,
        SharpenAmount::High => SharpenStrength::High,
    };
    let (sigma, base) = medium.params();
    lcc_raster::unsharp_luma(w, h, src, weights, sharpen_sigma(sigma, scale), base * strength.factor())
}

/// Encode a rendered display-referred image according to `o` (its pixels must already be in
/// `o.effective_space()`). Resizing to `long_edge` is the
/// caller's job (render at that size); sharpening is applied here.
pub fn encode_image(img: &Rgba8, o: &ExportOptions) -> Result<Vec<u8>, String> {
    encode_with_metadata(img, o, None)
}

/// Like [`encode_image`], embedding `meta` (already filtered by the policy) as EXIF + XMP.
pub fn encode_with_metadata(img: &Rgba8, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    encode_8bit(Cow::Borrowed(img), o, meta, &never_cancelled).map(|(bytes, _)| bytes)
}

/// The cancel check of an encode nobody can cancel (the public encoders: a caller that has a cancel passes its own).
fn never_cancelled() -> Result<(), String> {
    Ok(())
}

/// [`encode_with_metadata`], with the JPEG quality a file-size limit settled on (None without one).
///
/// `check` is polled between the stages (sharpening and watermark, the repack, each full-size encode of a file-size fit)
/// and answers [`CANCELLED`] once the export is: an encoder call itself is never interrupted (FX-219).
///
/// An owned `img` is consumed: sharpening and the watermark are drawn on it, and an opaque PNG, TIFF or WebP packs its
/// RGB in its own allocation, where a borrowed one is copied for each (FX-234; a copy is ~100 MB at 24 MP).
fn encode_8bit(
    img: Cow<'_, Rgba8>,
    o: &ExportOptions,
    meta: Option<&Metadata>,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(Vec<u8>, Option<u8>), String> {
    note_encode();
    let img = finish_8bit(img, o);
    check()?;
    let space = o.effective_space();
    let embedded = Embedded::of_export(space, None, meta, o)?;
    let meta = embedded.encode_meta();
    if o.format == ExportFormat::Jpeg {
        // 4:4:4 normally; 4:2:0 when targeting a file size (much smaller at equal visual quality).
        let sub = if o.limit_kb.is_some() { ChromaSubsampling::S420 } else { ChromaSubsampling::S444 };
        let fixed = embedded.len();
        let e = EncodeImage::rgba8(&img);
        // (a JPEG polls before each of its encodes)
        return encode_jpeg_with_limit(o, &img, sub, fixed, &mut |q| {
            check()?;
            encode::encode_jpeg(&e, q, sub, &meta).map_err(|e| e.to_string())
        });
    }
    // Opaque photo exports need no alpha channel (#1670). Keep real transparency for
    // callers of this encoder, and leave unrelated formats on their existing path.
    let (width, height) = (img.width as u32, img.height as u32);
    let opaque = o.format.keeps_alpha() && img.data.iter().all(|p| p.last() == Some(&255));
    let packed;
    let e = if opaque {
        packed = rgb_of(img);
        EncodeImage::new(width, height, 3, Samples::U8(&packed))
    } else {
        EncodeImage::rgba8(&img)
    };
    check()?;
    let r = match o.format {
        ExportFormat::Jpeg => return Err("a JPEG is encoded before the repack".into()),
        ExportFormat::Png => encode::encode_png(&e, &meta),
        ExportFormat::Tiff => encode::encode_tiff_associated(&e, o.tiff_compression, &meta),
        ExportFormat::Psd => encode::encode_psd(&e, &meta),
        ExportFormat::Webp if o.webp_lossy() => encode::encode_webp_lossy(&e, o.quality, &meta),
        ExportFormat::Webp => encode::encode_webp_lossless(&e, &meta),
        ExportFormat::Avif => encode::encode_avif(&e, o.quality, 8, &meta),
        ExportFormat::Jxl => lcc_codecs::encode_jxl(&e, &o.jxl(space, false), &meta),
        f @ (ExportFormat::Original | ExportFormat::Dng) => return Err(format!("{f:?} export does not encode pixels")),
        ExportFormat::RenderedDng => return Err("Render to DNG needs a float render".into()),
        ExportFormat::Exr => return Err("OpenEXR export needs a float render".into()),
    };
    r.map(|bytes| (bytes, None)).map_err(|e| e.to_string())
}

/// The pixels of `img` as packed RGB bytes, dropping its alpha. An owned image is packed in its own allocation (so the
/// pixels exist once, not twice), a borrowed one is copied.
fn rgb_of(img: Cow<'_, Rgba8>) -> Vec<u8> {
    match img {
        Cow::Borrowed(img) => img.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect(),
        Cow::Owned(img) => {
            let mut bytes = img.data.into_flattened();
            // (in order, one pixel's alpha out of every four bytes)
            let mut keep = [true, true, true, false].into_iter().cycle();
            bytes.retain(|_| keep.next() == Some(true));
            bytes
        }
    }
}

/// The Exif block of `meta` for an encoder, or the export's error when it can't be serialised: a file is never written
/// with an empty block in its place (FX-189).
pub(crate) fn exif_block(meta: Option<&Metadata>) -> Result<Option<Vec<u8>>, String> {
    meta.map(lcc_meta::write_exif).transpose().map_err(|e| {
        crate::said::message(
            lcc_brand::msgid("the photo's Exif metadata could not be written ({error}); export with Metadata set to None to leave it out"),
            &[("error", &e)],
        )
    })
}

/// What a file embeds beside its pixels: the colour profile, the Exif block and the XMP packet, and the print
/// resolution. The one place the three are put together for every encoder of the export and of Edit In, so a rule on
/// what goes into a file (a strip, a size limit) is written once (FX-237). Owned: [`Embedded::encode_meta`] borrows it
/// for an encoder, [`Embedded::len`] measures it for a file-size limit.
pub(crate) struct Embedded {
    profile: Vec<u8>,
    exif: Option<Vec<u8>>,
    xmp: Option<String>,
    ppi: Option<u16>,
}

impl Embedded {
    /// The profile `icc` when the render has one of its own, else the named profile of `space`, with the Exif block
    /// and XMP packet already built.
    pub(crate) fn new(space: OutputSpace, icc: Option<Vec<u8>>, exif: Option<Vec<u8>>, xmp: Option<String>, ppi: Option<u16>) -> Self {
        Self { profile: icc.unwrap_or_else(|| icc::write_named(named_space(space))), exif, xmp, ppi }
    }

    /// [`Embedded::new`] with the Exif block and XMP packet of `meta` (none of either when `meta` is none); the
    /// export's error when the Exif block can't be serialised ([`exif_block`]).
    pub(crate) fn of_metadata(space: OutputSpace, icc: Option<Vec<u8>>, meta: Option<&Metadata>, ppi: u16) -> Result<Self, String> {
        let exif = exif_block(meta)?;
        let xmp = meta.map(|m| lcc_meta::write_xmp(m, None));
        Ok(Self::new(space, icc, exif, xmp, Some(ppi)))
    }

    /// [`Embedded::of_metadata`] for an export under `o`. A custom selection ([`MetadataPolicy::Custom`]) writes no Exif
    /// block and no XMP packet that holds nothing of the photo (an empty record's), and no XMP toolkit name unless the
    /// software group is ticked; the other choices write exactly what [`Embedded::of_metadata`] does.
    pub(crate) fn of_export(space: OutputSpace, icc: Option<Vec<u8>>, meta: Option<&Metadata>, o: &ExportOptions) -> Result<Self, String> {
        if o.metadata != MetadataPolicy::Custom {
            return Self::of_metadata(space, icc, meta, o.ppi);
        }
        let empty = Metadata::default();
        let exif = exif_block(meta)?.filter(|b| exif_block(Some(&empty)).ok().flatten().as_ref() != Some(b));
        let write = |m: &Metadata| match o.names_the_app() {
            true => lcc_meta::write_xmp(m, None),
            false => lcc_meta::write_xmp_anonymous(m, &[], &[]),
        };
        let xmp = meta.map(write).filter(|x| *x != write(&empty));
        Ok(Self::new(space, icc, exif, xmp, Some(o.ppi)))
    }

    /// The embedded parts as the codecs take them.
    pub(crate) fn encode_meta(&self) -> EncodeMeta<'_> {
        EncodeMeta { icc: Some(&self.profile), exif: self.exif.as_deref(), xmp: self.xmp.as_deref(), ppi: self.ppi }
    }

    pub(crate) fn xmp(&self) -> Option<&str> {
        self.xmp.as_deref()
    }

    /// The bytes of the profile, Exif block and XMP packet: what a file-size limit can't shrink.
    pub(crate) fn len(&self) -> usize {
        self.profile.len() + self.exif.as_ref().map_or(0, Vec::len) + self.xmp.as_ref().map_or(0, String::len)
    }
}

/// The warning for a file `name` written without metadata the policy included (`meta`), for the formats that can't hold
/// all of it: AVIF embeds Exif only, so what only XMP holds ([`lcc_meta::exif_leaves_out`]) is not in the file;
/// OpenEXR holds only its standard header attributes ([`lcc_meta::exr_leaves_out`], #1806). `None` for other formats,
/// or when nothing was left out.
fn metadata_left_out(o: &ExportOptions, meta: Option<&Metadata>, name: &str) -> Option<String> {
    let meta = meta?;
    let (left, format, keep) = match o.format {
        ExportFormat::Avif => (lcc_meta::exif_leaves_out(meta), "AVIF files hold no XMP metadata", "JPEG, TIFF, PNG, WebP or JPEG XL"),
        ExportFormat::Exr => (
            lcc_meta::exr_leaves_out(meta),
            "OpenEXR files hold only owner, caption, capture date, GPS position and exposure",
            "a 32-bit float TIFF (which keeps the HDR values)",
        ),
        _ => return None,
    };
    (!left.is_empty()).then(|| format!("{name}: {format}, so it was written without its {}; export as {keep} to keep them", left.join(", ")))
}

/// Apply the same file-size policy to ordinary JPEGs and complete HDR gain map JPEGs: `encode(q)`
/// is the whole file of `img` at quality q, `fixed` of its bytes (metadata, profile, a gain map)
/// don't change with q. Returns the file and, with a limit, the quality it was written at.
fn encode_jpeg_with_limit(
    o: &ExportOptions,
    img: &Rgba8,
    sub: ChromaSubsampling,
    fixed: usize,
    encode: &mut dyn FnMut(u8) -> Result<Vec<u8>, String>,
) -> Result<(Vec<u8>, Option<u8>), String> {
    match o.limit_kb {
        Some(kb) => fit_jpeg(img, o.quality, kb, sub, fixed, encode).map(|(bytes, q)| (bytes, Some(q))),
        None => encode(o.quality).map(|bytes| (bytes, None)),
    }
}

#[cfg(test)]
thread_local! {
    /// Full-size JPEG encodes [`fit_jpeg`] made on this thread so far (tests: at most two per photo).
    pub(crate) static FIT_ENCODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The JPEG of `img` at the highest quality up to `quality` whose file fits within `kb` KB, in
/// two full-size encodes (a binary search made seven or eight of a 6000 px photo).
///
/// The first is at `quality`; when it is too big, how the size falls with the quality is measured
/// on a small mosaic of the photo's own blocks (a sixteenth of it), scaled to the first encode's
/// size, and the second encode is at the quality that curve says fits, with a margin. Should the
/// photo still not fit (the mosaic misjudged it), the curve is corrected by that encode and a
/// lower quality tried, until quality 1. Returns the file and the quality it was written at.
fn fit_jpeg(
    img: &Rgba8,
    quality: u8,
    kb: u32,
    sub: ChromaSubsampling,
    fixed: usize,
    encode: &mut dyn FnMut(u8) -> Result<Vec<u8>, String>,
) -> Result<(Vec<u8>, u8), String> {
    let limit = (kb as usize).saturating_mul(1024);
    let mut full = |q: u8| {
        #[cfg(test)]
        FIT_ENCODES.with(|c| c.set(c.get() + 1));
        encode(q)
    };
    let quality = quality.clamp(1, 100);
    let first = full(quality)?;
    if first.len() <= limit {
        return Ok((first, quality));
    }
    let mosaic = sample_mosaic(img);
    let me = EncodeImage::rgba8(&mosaic);
    let none = EncodeMeta::default();
    let small = |q: u8| encode::encode_jpeg(&me, q, sub, &none).map(|b| b.len()).map_err(|e| e.to_string());
    let (mut q_at, mut file_at) = (quality, first.len());
    let mut m_at = small(q_at)?.max(1);
    // (an 8×8 encode's size: the headers every encode has)
    let headers = encode::encode_jpeg(&EncodeImage::rgba8(&Rgba8 { width: 8, height: 8, data: vec![[128, 128, 128, 255]; 64] }), quality, sub, &none)
        .map(|b| b.len())
        .unwrap_or(600);
    let mut margin = 0.96;
    loop {
        // file(q) ≈ fixed + k × (mosaic(q) − headers): `fixed` doesn't shrink with the quality
        let pixel_bytes = |m: usize| m.saturating_sub(headers).max(1) as f64;
        let k = file_at.saturating_sub(fixed) as f64 / pixel_bytes(m_at);
        let target = limit as f64 * margin;
        // highest quality below q_at predicted to fit (binary search on the mosaic)
        let (mut lo, mut hi) = (1u8, q_at.saturating_sub(1).max(1));
        let mut pick = 1u8;
        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            let predicted = fixed as f64 + k * pixel_bytes(small(mid)?);
            if predicted <= target {
                pick = mid;
                lo = mid + 1;
            } else if mid == 1 {
                break;
            } else {
                hi = mid - 1;
            }
        }
        let b = full(pick)?;
        if b.len() <= limit {
            return Ok((b, pick));
        }
        if pick <= 1 {
            return Err(crate::said::message(lcc_brand::msgid("cannot fit within {kb} KB"), &[("kb", &kb)]));
        }
        // the mosaic misjudged this photo: correct the curve with what this encode gave
        (q_at, file_at) = (pick, b.len());
        m_at = small(q_at)?.max(1);
        margin *= 0.97;
    }
}

/// A sixteenth of `img`: its 32 px blocks at every fourth row and column of blocks, side by side
/// (whole JPEG MCUs, so the mosaic's blocks code as the photo's do). Small photos are used whole.
fn sample_mosaic(img: &Rgba8) -> Rgba8 {
    const T: usize = 32;
    const STEP: usize = 4;
    let (w, h) = (img.width, img.height);
    let (cols, rows) = (w / T / STEP, h / T / STEP);
    if cols == 0 || rows == 0 {
        return img.clone();
    }
    let (mw, mh) = (cols * T, rows * T);
    let mut data = vec![[0u8; 4]; mw * mh];
    for r in 0..rows {
        for c in 0..cols {
            let (sx, sy) = (c * T * STEP + T * (STEP / 2), r * T * STEP + T * (STEP / 2));
            for y in 0..T {
                let (src_y, dst_y) = (sy + y, r * T + y);
                let src = img.data.get(src_y * w + sx..src_y * w + sx + T);
                let dst = data.get_mut(dst_y * mw + c * T..dst_y * mw + c * T + T);
                if let (Some(src), Some(dst)) = (src, dst) {
                    dst.copy_from_slice(src);
                }
            }
        }
    }
    Rgba8 { width: mw, height: mh, data }
}

/// Output sharpening and the watermark on an 8-bit render in `o.effective_space()`: the render itself when
/// there is neither (a copy is ~100 MB at 24 MP).
///
/// An owned `img` is drawn on in place; only a borrowed one is copied first (FX-234).
fn finish_8bit<'a>(img: Cow<'a, Rgba8>, o: &ExportOptions) -> Cow<'a, Rgba8> {
    finish_8bit_at(img, o, 1.0)
}

/// [`finish_8bit`] of a preview made at `scale` times the file's size: the sharpening and the watermark's smallest
/// size, which are in the file's pixels, are scaled to it ([`unsharp`], [`blend_watermark`]).
fn finish_8bit_at<'a>(img: Cow<'a, Rgba8>, o: &ExportOptions, scale: f32) -> Cow<'a, Rgba8> {
    if o.watermark.is_none() && !sharpens(img.width, img.height, o.sharpen) {
        return img;
    }
    let mut img = img.into_owned();
    let space = o.effective_space();
    output_sharpen_at(&mut img, space, o.sharpen, o.sharpen_amount, scale);
    if let Some(wm) = &o.watermark {
        let wm = Watermark { color: srgb8_in(space, wm.color), target: Some(space), ..wm.clone() };
        blend_watermark(&mut img, &wm, scale);
    }
    Cow::Owned(img)
}

/// Output sharpening and the watermark on a high-bit-depth render (the render itself when there is neither).
fn finish_deep<'a>(img: &'a DeepImage, o: &ExportOptions) -> std::borrow::Cow<'a, DeepImage> {
    finish_deep_over(img, None, o)
}

/// [`finish_deep`] of an image with straight alpha `alpha`, which the watermark raises.
fn finish_deep_over<'a>(img: &'a DeepImage, alpha: Option<&mut Plane>, o: &ExportOptions) -> std::borrow::Cow<'a, DeepImage> {
    finish_deep_over_at(img, alpha, o, 1.0)
}

/// [`finish_deep_over`] of a preview made at `scale` times the file's size ([`finish_8bit_at`]).
fn finish_deep_over_at<'a>(img: &'a DeepImage, alpha: Option<&mut Plane>, o: &ExportOptions, scale: f32) -> std::borrow::Cow<'a, DeepImage> {
    if o.watermark.is_none() && !sharpens(img.width, img.height, o.sharpen) {
        return std::borrow::Cow::Borrowed(img);
    }
    let mut img = img.clone();
    output_sharpen_deep_at(&mut img, o.sharpen, o.sharpen_amount, scale);
    if let Some(wm) = &o.watermark {
        let wm = Watermark { color: srgb8_in(img.space, wm.color), target: Some(img.space), ..wm.clone() };
        draw_watermark_deep_over(&mut img, alpha, &wm, scale);
    }
    std::borrow::Cow::Owned(img)
}

/// The 8-bit picture `img` of colour space `space` as sRGB, colours outside it cut off.
pub fn to_srgb8(img: &mut Rgba8, space: OutputSpace) {
    if space == OutputSpace::Srgb {
        return;
    }
    let trc = space.trc();
    let m = lcc_color::RgbSpace::to_space(&space.rgb_space(), &lcc_color::SRGB).to_f32();
    let lut: [f32; 256] = std::array::from_fn(|v| trc.decode(v as f32 / 255.0));
    lcc_raster::par_rows(&mut img.data, img.width.max(1), |_, row| {
        for p in row {
            let lin = [0, 1, 2].map(|c| lut.get(usize::from(p[c])).copied().unwrap_or(0.0));
            let out = [0, 1, 2].map(|i| {
                let v = (0..3).map(|k| m[i][k] * lin[k]).sum::<f32>();
                lcc_color::transfer::linear_to_srgb(if v.is_finite() { v.max(0.0) } else { 0.0 })
            });
            let v: [u8; 3] = out.map(|v| (v * 255.0 + 0.5) as u8);
            *p = [v[0], v[1], v[2], p[3]];
        }
    });
}

/// Encode a gain map file of `o.format` (JPEG, AVIF or JPEG XL; see [`ExportOptions::gain_map`])
/// from an SDR and an HDR rendition: the JPEG path with its file-size limit, or the single encode
/// of AVIF and JPEG XL (their gain map is written once, with the base).
fn encode_gain_map_file(
    sdr: Cow<'_, Rgba8>,
    hdr: &DeepImage,
    o: &ExportOptions,
    meta: Option<&Metadata>,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(Vec<u8>, Option<u8>), String> {
    match o.format {
        ExportFormat::Jpeg => encode_gain_map_with_quality(sdr, hdr, o, meta, check),
        ExportFormat::Avif | ExportFormat::Jxl => {
            note_encode();
            let mut t = lap_clock();
            let base = finish_8bit(sdr, o);
            let hdr = finish_deep(hdr, o);
            lap("gain map: output sharpening and watermark", &mut t);
            let (map, gm) = gain_map_of(&base, &hdr, o, check)?;
            lap("gain map: compute", &mut t);
            check()?;
            let space = o.effective_space();
            let embedded = Embedded::of_export(space, None, meta, o)?;
            let em = embedded.encode_meta();
            let e = EncodeImage::rgba8(&base);
            // AVIF is always sRGB (`effective_space`), so the map measured in the output space fits
            let bytes = match o.format {
                ExportFormat::Avif => lcc_codecs::encode_avif_gain_map(&e, &map, &gm, o.quality, 8, &em),
                _ => lcc_codecs::encode_jxl_gain_map(&e, &map, &gm, &o.jxl(space, false), &em),
            };
            let bytes = bytes.map_err(|e| e.to_string())?;
            lap("gain map: encode", &mut t);
            Ok((bytes, None))
        }
        f => Err(format!("{f:?} cannot carry a gain map")),
    }
}

/// The gain map that turns `base` (the finished SDR picture, 8-bit in `o`'s output space) into `hdr` (the finished
/// float HDR rendition, same space and size): what every gain map file holds, and what a preview of one rebuilds its
/// HDR picture from. Every setting of the map is made here.
pub(crate) fn gain_map_of(
    base: &Rgba8,
    hdr: &DeepImage,
    o: &ExportOptions,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(lcc_codecs::gainmap::GainImage, lcc_codecs::gainmap::GainMapMeta), String> {
    use lcc_codecs::gainmap;
    check()?;
    let DeepSamples::F32(hv) = &hdr.samples else {
        return Err("HDR export needs a float HDR render".into());
    };
    let (w, h) = (base.width, base.height);
    if (hdr.width, hdr.height) != (w, h) || hv.len() < w * h * 3 {
        return Err("HDR and SDR renders differ in size".into());
    }
    let space = o.effective_space();
    // the map is measured against the base as written (decoded from its 8-bit codes)
    let sdr_lin = linear_of_8bit(base, space.trc());
    let hdr_lin: &[[f32; 3]] = hv.as_chunks::<3>().0;
    check()?;
    // JPEG: one gain per colour, at half resolution, so a bright saturated colour keeps its colour. The AVIF and
    // JPEG XL writers take a single channel
    let jpeg = o.format == ExportFormat::Jpeg;
    let options = gainmap::GainMapOptions { multichannel: jpeg, ..Default::default() };
    let (map, mut gm) = gainmap::compute(&sdr_lin, hdr_lin, w, h, space.luma(), &options).map_err(|e| e.to_string())?;
    if jpeg {
        // the headroom is what a screen needs to show the picture: no more than the HDR render reaches, however
        // large a gain is (a channel that is black in the SDR picture only has a large one)
        let peak = hdr_peak(hdr_lin.get(..w * h).unwrap_or(hdr_lin), w);
        gm.alternate_headroom = gm.alternate_headroom.min(peak.log2()).max(1e-3);
    }
    Ok((map, gm))
}

/// Encode an ISO 21496-1 gain map JPEG from the SDR rendition `sdr` (8-bit, in the output space)
/// and the HDR rendition `hdr` (float linear, same space and size). The gain map is measured
/// against the base as written, so its 8-bit rounding is handed back by the map.
pub fn encode_gain_map_jpeg(sdr: &Rgba8, hdr: &DeepImage, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    encode_gain_map_with_quality(Cow::Borrowed(sdr), hdr, o, meta, &never_cancelled).map(|(bytes, _)| bytes)
}

/// The highest JPEG quality of a gain map in a file with a size limit. Measured on generated pictures with limits of
/// 1400 to 250 KB: the picture then settles on a quality no lower than with a one-channel map at quality 92, and the
/// colours rebuilt from the map stay close to those of a map at quality 92.
const LIMITED_GAIN_MAP_QUALITY: u8 = 70;

/// [`encode_gain_map_jpeg`], with the JPEG quality a file-size limit settled on (None without one).
fn encode_gain_map_with_quality(
    sdr: Cow<'_, Rgba8>,
    hdr: &DeepImage,
    o: &ExportOptions,
    meta: Option<&Metadata>,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(Vec<u8>, Option<u8>), String> {
    note_encode();
    use lcc_codecs::gainmap;
    let mut t = lap_clock();
    let base = finish_8bit(sdr, o);
    let hdr = finish_deep(hdr, o);
    lap("gain map: output sharpening and watermark", &mut t);
    let (map, gm) = gain_map_of(&base, &hdr, o, check)?;
    lap("gain map: compute", &mut t);
    check()?;
    let space = o.effective_space();
    let embedded = Embedded::of_export(space, None, meta, o)?;
    let em = embedded.encode_meta();
    let sub = if o.limit_kb.is_some() { ChromaSubsampling::S420 } else { ChromaSubsampling::S444 };
    // the gain map is encoded once; a file size limit only encodes the primary image again
    // (with a limit set the map is compressed more, or its three channels would take the room from the picture)
    let map_quality = if o.limit_kb.is_some() { o.quality.min(LIMITED_GAIN_MAP_QUALITY) } else { o.quality };
    let gain_jpeg = gainmap::encode_gain(&map, &gm, map_quality).map_err(|e| e.to_string())?;
    let e = EncodeImage::rgba8(&base);
    let fixed = gain_jpeg.len() + embedded.len();
    check()?;
    let r = encode_jpeg_with_limit(o, &base, sub, fixed, &mut |q| {
        check()?;
        gainmap::encode_with_gain(&e, &gain_jpeg, q, sub, &em).map_err(|e| e.to_string())
    });
    lap("gain map: JPEG encode", &mut t);
    r
}

/// The highest value any colour channel of `hdr` (linear, SDR white = 1, `width` pixels a row) reaches, at
/// least 1; rows in parallel.
fn hdr_peak(hdr: &[[f32; 3]], width: usize) -> f32 {
    let width = width.max(1);
    let mut rows = vec![1.0f32; hdr.len().div_ceil(width)];
    lcc_raster::par_rows(&mut rows, 1, |y, peak| {
        if let (Some(row), Some(peak)) = (hdr.chunks(width).nth(y), peak.first_mut()) {
            *peak = row.iter().flatten().fold(*peak, |a, &v| a.max(v));
        }
    });
    rows.into_iter().fold(1.0, f32::max)
}

/// The linear values of an 8-bit image encoded with `trc` (a table of the 256 levels: the same
/// values as decoding each sample, in a fraction of the time), rows in parallel.
fn linear_of_8bit(img: &Rgba8, trc: lcc_pipeline::OutputTrc) -> Vec<[f32; 3]> {
    let lut: [f32; 256] = std::array::from_fn(|v| trc.decode(v as f32 / 255.0));
    let at = |v: u8| lut.get(v as usize).copied().unwrap_or(0.0);
    let mut out = vec![[0f32; 3]; img.data.len()];
    let w = img.width.max(1);
    lcc_raster::par_rows(&mut out, w, |y, row| {
        let src = img.data.get(y.saturating_mul(w)..).unwrap_or(&[]);
        for (o, p) in row.iter_mut().zip(src) {
            *o = [at(p[0]), at(p[1]), at(p[2])];
        }
    });
    out
}

/// The codecs' name of an output space (for its ICC profile).
pub fn named_space(s: OutputSpace) -> NamedSpace {
    match s {
        OutputSpace::Srgb => NamedSpace::Srgb,
        OutputSpace::DisplayP3 => NamedSpace::DisplayP3,
        OutputSpace::AdobeRgb => NamedSpace::AdobeRgb,
        OutputSpace::ProPhoto => NamedSpace::ProPhoto,
        OutputSpace::Rec2020 => NamedSpace::Rec2020,
    }
}

/// An 8-bit sRGB colour expressed in `space` (encoded with its curve).
pub fn srgb8_in(space: OutputSpace, c: [u8; 3]) -> [u8; 3] {
    srgb8_converter(space)(c)
}

/// [`srgb8_in`] for many colours: the matrix into `space` is built once, not for each colour (FX-233).
fn srgb8_converter(space: OutputSpace) -> impl Fn([u8; 3]) -> [u8; 3] {
    let m = (space != OutputSpace::Srgb).then(|| lcc_color::SRGB.to_space(&space.rgb_space()).to_f32());
    let t = space.trc();
    move |c| {
        let Some(m) = &m else { return c };
        let lin = c.map(lcc_color::transfer::decode_srgb8);
        std::array::from_fn(|i| {
            let v = m[i][0] * lin[0] + m[i][1] * lin[1] + m[i][2] * lin[2];
            (t.encode(v) * 255.0 + 0.5) as u8
        })
    }
}

/// Encode a render according to `o`: its high-bit-depth samples when it has them (16-bit PNG/TIFF,
/// 10-bit AVIF, 32-bit float linear TIFF), else its 8-bit image.
///
/// A render with alpha ([`lcc_pipeline::Rendered::alpha`]) keeps it in the formats that
/// can ([`ExportFormat::keeps_alpha`]) when it is not opaque everywhere (issue #2976).
pub fn encode_rendered(r: &lcc_pipeline::Rendered, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    encode_rendered_with_quality(Cow::Borrowed(&r.image), r.deep.as_ref(), r.alpha.as_ref(), o, meta, &never_cancelled).map(|(bytes, _)| bytes)
}

/// [`encode_rendered`], with the JPEG quality a file-size limit settled on (None without one).
///
/// The parts of a [`lcc_pipeline::Rendered`]: an owned `image` is consumed by the encode (FX-234, see [`encode_8bit`]).
fn encode_rendered_with_quality(
    image: Cow<'_, Rgba8>,
    deep: Option<&DeepImage>,
    alpha: Option<&Plane>,
    o: &ExportOptions,
    meta: Option<&Metadata>,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<(Vec<u8>, Option<u8>), String> {
    let alpha = alpha.filter(|_| o.format.keeps_alpha());
    match deep {
        Some(d) if o.effective_depth() != OutputDepth::U8 => encode_deep_with_alpha(d, alpha, o, meta, check).map(|bytes| (bytes, None)),
        _ => match alpha {
            Some(a) => encode_8bit(Cow::Owned(with_alpha(image, a)?), o, meta, check),
            None => encode_8bit(image, o, meta, check),
        },
    }
}

/// `img` with straight alpha `a` (its size) in its fourth channel (an owned `img` is not copied).
fn with_alpha(img: Cow<'_, Rgba8>, a: &Plane) -> Result<Rgba8, String> {
    if (a.width, a.height) != (img.width, img.height) || a.data.len() != img.data.len() {
        return Err("export: the transparency does not match the rendered image".into());
    }
    let mut out = img.into_owned();
    for (p, &av) in out.data.iter_mut().zip(&a.data) {
        p[3] = if av.is_finite() { (av.clamp(0.0, 1.0) * 255.0).round() as u8 } else { 255 };
    }
    Ok(out)
}

/// Encode a high-bit-depth image (see [`encode_rendered`]).
pub fn encode_deep(img: &DeepImage, o: &ExportOptions, meta: Option<&Metadata>) -> Result<Vec<u8>, String> {
    encode_deep_with_alpha(img, None, o, meta, &never_cancelled)
}

/// [`encode_deep`] keeping straight alpha `alpha` (the image's size) in PNG and TIFF when it is
/// not opaque everywhere (associated in TIFF).
///
/// `check` is polled after the sharpening and watermark and before the encode itself, which is never interrupted (FX-219).
fn encode_deep_with_alpha(
    img: &DeepImage,
    alpha: Option<&Plane>,
    o: &ExportOptions,
    meta: Option<&Metadata>,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<Vec<u8>, String> {
    let meta_src = meta;
    let mut alpha = match alpha {
        Some(a) if (a.width, a.height) != (img.width, img.height) => return Err("export: the transparency does not match the rendered image".into()),
        a => a.cloned(),
    };
    let img = finish_deep_over(img, alpha.as_mut(), o);
    check()?;
    let alpha = alpha.filter(|a| match img.samples {
        DeepSamples::U16(_) => a.data.iter().any(|&v| (v.clamp(0.0, 1.0) * 65535.0).round() < 65535.0),
        DeepSamples::F32(_) => a.data.iter().any(|&v| v < 1.0),
    });
    // float samples are linear light: the matrix profile of the render's primaries; 16-bit ones the named profile
    let linear = match img.samples {
        DeepSamples::F32(_) => Some(icc::write_matrix_trc(&img.space.rgb_space(), &lcc_codecs::Trc::Linear)),
        DeepSamples::U16(_) => None,
    };
    let embedded = Embedded::of_export(img.space, linear, meta, o)?;
    let meta = embedded.encode_meta();
    let (w, h) = (img.width as u32, img.height as u32);
    // RGB plus the alpha as a fourth sample
    fn rgba<T: Copy>(v: &[T], a: &Plane, alpha: impl Fn(f32) -> T) -> Vec<T> {
        v.as_chunks::<3>()
            .0
            .iter()
            .zip(&a.data)
            .flat_map(|(p, &av)| [p[0], p[1], p[2], alpha(if av.is_finite() { av.clamp(0.0, 1.0) } else { 1.0 })])
            .collect()
    }
    let (rgba16, rgba32);
    let e = match (&img.samples, alpha.as_ref().filter(|_| o.format.keeps_alpha())) {
        (DeepSamples::U16(v), Some(a)) => {
            rgba16 = rgba(v, a, |av| (av * 65535.0).round() as u16);
            EncodeImage::new(w, h, 4, Samples::U16(&rgba16))
        }
        (DeepSamples::F32(v), Some(a)) => {
            rgba32 = rgba(v, a, |av| av);
            EncodeImage::new(w, h, 4, Samples::F32(&rgba32))
        }
        (DeepSamples::U16(v), None) => EncodeImage::new(w, h, 3, Samples::U16(v)),
        (DeepSamples::F32(v), None) => EncodeImage::new(w, h, 3, Samples::F32(v)),
    };
    check()?;
    let r = match (o.format, &img.samples) {
        (ExportFormat::Png, DeepSamples::F32(v)) if img.space == OutputSpace::Rec2020 => lcc_codecs::encode_png_pq(w, h, v, &meta),
        (ExportFormat::Png, _) => encode::encode_png(&e, &meta),
        (ExportFormat::Tiff, _) => encode::encode_tiff_associated(&e, o.tiff_compression, &meta),
        (ExportFormat::Psd, _) => encode::encode_psd(&e, &meta),
        (ExportFormat::RenderedDng, DeepSamples::F32(v)) => {
            let m = meta_src.cloned().unwrap_or_default();
            let xmp = embedded.xmp().map(str::to_string);
            if o.metadata == MetadataPolicy::Custom {
                // the camera's name only when it is ticked and the photo has one; the app's name only with the software group
                let camera = m.make.is_some() || m.model.is_some();
                let unique_camera_model = (!camera).then(|| NEUTRAL_CAMERA_MODEL.to_string());
                let anonymous = !o.names_the_app();
                let opts = lcc_raw::DngWriteOptions { xmp, unique_camera_model, ..Default::default() };
                return lcc_raw::write_rendered_dng_with(img.width, img.height, v, &img.space.rgb_space(), &m, opts, anonymous)
                    .map_err(|e| e.to_string());
            }
            return lcc_raw::write_rendered_dng(img.width, img.height, v, &img.space.rgb_space(), &m, xmp).map_err(|e| e.to_string());
        }
        (ExportFormat::Exr, DeepSamples::F32(v)) => {
            let primaries = o.exr_primaries.rgb_space();
            let m = img.space.rgb_space().to_space(&primaries).to_f32();
            let lin: Vec<f32> =
                v.as_chunks::<3>().0.iter().flat_map(|p| [0, 1, 2].map(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2])).collect();
            let opts = lcc_codecs::ExrOptions { half: o.bit_depth != Some(32), primaries };
            // (no app is named also when nothing else is written)
            let anonymous = !o.names_the_app();
            let header = meta_src.map(exr_metadata);
            let encode = if anonymous { lcc_codecs::encode_exr_anonymous } else { lcc_codecs::encode_exr_with_metadata };
            return encode(w, h, 3, &lin, &opts, header.as_ref()).map_err(|e| e.to_string());
        }
        (ExportFormat::Avif, DeepSamples::F32(v)) if img.space == OutputSpace::Rec2020 => {
            lcc_codecs::encode_avif_hdr(w, h, v, o.quality, 8, &meta, o.hdr_transfer.codec())
        }
        (ExportFormat::Avif, _) => encode::encode_avif(&e, o.quality, 8, &meta),
        (ExportFormat::Jxl, DeepSamples::F32(_)) if img.space == OutputSpace::Rec2020 => lcc_codecs::encode_jxl(&e, &o.jxl(img.space, true), &meta),
        (ExportFormat::Jxl, DeepSamples::U16(_)) => lcc_codecs::encode_jxl(&e, &o.jxl(img.space, false), &meta),
        (f, _) => return Err(format!("{f:?} export is 8-bit only")),
    };
    r.map_err(|e| e.to_string())
}

/// The OpenEXR header attributes for `meta`: the part [`lcc_meta::exr_carries`] picks (#1806), the copyright notice
/// (or the creator) as `owner`, the caption as `comments`, the capture time as local `capDate` and `utcOffset`
/// (seconds, UTC = local + offset), the position, and the exposure time, f-number and ISO.
fn exr_metadata(meta: &Metadata) -> lcc_codecs::ExrMetadata {
    let m = lcc_meta::exr_carries(meta);
    let date = m.capture_time.map(|t| t.to_exif());
    lcc_codecs::ExrMetadata {
        owner: m.copyright.or(m.artist),
        comments: m.caption,
        capture_date: date,
        utc_offset: m.capture_time.and_then(|t| t.offset_minutes).map(|o| -(f32::from(o) * 60.0)),
        latitude: m.gps.map(|g| g.latitude as f32),
        longitude: m.gps.map(|g| g.longitude as f32),
        altitude: m.gps.and_then(|g| g.altitude).map(|a| a as f32),
        exposure: m.exposure_time.map(|v| v as f32),
        aperture: m.f_number.map(|v| v as f32),
        iso_speed: m.iso.map(|v| v as f32),
    }
}

/// Whether the export of `photo` under `o` leaves out its location (GPS and place names).
/// (`photo` and `catalog` let library-level privacy rules add to the export option.)
pub fn removes_location(photo: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, o: &ExportOptions) -> bool {
    // a photo inside a private saved location (Map module) is exported without its location
    o.remove_location || photo.meta.gps.is_some_and(|g| catalog.is_private_location(g))
}

/// The keywords an export under `o` writes for a photo carrying `keywords`: the keyword list's
/// options ([`lcc_catalog::Catalog::export_keywords_with`]), without people under Remove Person
/// Info. Every file an export writes takes its keywords from here.
pub fn export_keywords(keywords: &[String], catalog: &lcc_catalog::Catalog, o: &ExportOptions) -> lcc_catalog::keywords::ExportKeywords {
    catalog.export_keywords_with(keywords, o.remove_person_info)
}

/// What the file name of an export takes of a photo's information: the record the export writes ([`export_metadata`]),
/// and the same asked of a copy of the photo with every value filled in.
struct NameRecords {
    /// What the export writes for the photo itself: the source of the text a naming tag gives.
    record: Metadata,
    /// What it writes for a copy of the photo holding every value ([`NameValue::Formatted`]'s `fill`), so that a field
    /// that comes out empty is one the settings take out, never one the photo merely lacks (the date of a photo with no
    /// capture time is its import time, as the record has none).
    probe: Metadata,
}

/// How a naming tag takes its value in an export's file name.
enum NameValue {
    /// Nothing a metadata setting can leave out of a file: the file's own name, a number, the folder, the extension,
    /// a text typed for the export. The rename tokens answer.
    Own,
    /// The text the exported record holds for it (empty when the record has none): the name has exactly what the file
    /// has, from the same field.
    Text(fn(&Metadata) -> Option<&str>),
    /// A value the rename tokens format (a date, a shutter speed, the camera's label): the photo's own, when the
    /// record holds it. `fill` gives the probe copy a value for it, and `held` says whether the probe's record has one.
    Formatted { fill: fn(&mut lcc_catalog::Photo), held: fn(&Metadata) -> bool },
    /// The keywords the record writes (the keyword list's options and Remove Person Info decide which).
    Keywords,
}

/// One naming tag (and its other spellings) of an export's file name.
struct NameTag {
    tokens: &'static [&'static str],
    value: NameValue,
}

/// Every naming tag, once: the single table both file names ([`name_tag_override`], [`name_fields`]) and the
/// exported metadata (through [`NameRecords`]) go by, so a tag can't be given one field in the name and another in the
/// file. A tag the rename tokens know that isn't here gives nothing (`name_tag_override`), and a test walks the rename
/// tokens and every metadata choice against it. (The camera's serial number is never written into a file; in a name it
/// goes with the camera's make and model.)
const NAME_TAGS: &[NameTag] = &[
    NameTag { tokens: &["name", "filename", "num", "seq", "n", "folder", "ext", "text", "custom"], value: NameValue::Own },
    NameTag {
        tokens: &["date"],
        value: NameValue::Formatted {
            fill: |p| {
                p.captured = Some("2000-01-02T03:04:05".into());
                p.captured_fallback = None;
            },
            held: |m| m.capture_time.is_some(),
        },
    },
    NameTag {
        tokens: &["camera", "serial"],
        value: NameValue::Formatted {
            fill: |p| {
                for field in [&mut p.meta.camera, &mut p.meta.camera_make, &mut p.meta.camera_model] {
                    *field = "x".into();
                }
            },
            held: |m| m.make.is_some() || m.model.is_some(),
        },
    },
    NameTag { tokens: &["lens"], value: NameValue::Formatted { fill: |p| p.meta.lens = "x".into(), held: |m| m.lens_model.is_some() } },
    NameTag { tokens: &["iso"], value: NameValue::Formatted { fill: |p| p.meta.iso = Some(1), held: |m| m.iso.is_some() } },
    NameTag { tokens: &["aperture"], value: NameValue::Formatted { fill: |p| p.meta.aperture = Some(1.0), held: |m| m.f_number.is_some() } },
    NameTag { tokens: &["shutter"], value: NameValue::Formatted { fill: |p| p.meta.shutter = "1".into(), held: |m| m.exposure_time.is_some() } },
    NameTag { tokens: &["focal"], value: NameValue::Formatted { fill: |p| p.meta.focal_mm = Some(1.0), held: |m| m.focal_length.is_some() } },
    NameTag { tokens: &["rating"], value: NameValue::Formatted { fill: |p| p.rating = 1, held: |m| m.rating.is_some() } },
    NameTag { tokens: &["title"], value: NameValue::Text(|m| m.title.as_deref()) },
    NameTag { tokens: &["headline"], value: NameValue::Text(|m| m.headline.as_deref()) },
    NameTag { tokens: &["caption"], value: NameValue::Text(|m| m.caption.as_deref()) },
    NameTag { tokens: &["description_writer"], value: NameValue::Text(|m| m.description_writer.as_deref()) },
    NameTag { tokens: &["category"], value: NameValue::Text(|m| m.category.as_deref()) },
    NameTag { tokens: &["alt_text"], value: NameValue::Text(|m| m.alt_text.as_deref()) },
    NameTag { tokens: &["extended_description"], value: NameValue::Text(|m| m.extended_description.as_deref()) },
    NameTag { tokens: &["copyright"], value: NameValue::Text(|m| m.copyright.as_deref()) },
    NameTag { tokens: &["creator"], value: NameValue::Text(|m| m.artist.as_deref()) },
    NameTag { tokens: &["job_title"], value: NameValue::Text(|m| Some(m.contact.job_title.as_str()).filter(|s| !s.is_empty())) },
    NameTag { tokens: &["location"], value: NameValue::Text(|m| m.sublocation.as_deref()) },
    NameTag { tokens: &["city"], value: NameValue::Text(|m| m.city.as_deref()) },
    NameTag { tokens: &["state"], value: NameValue::Text(|m| m.state.as_deref()) },
    NameTag { tokens: &["country"], value: NameValue::Text(|m| m.country.as_deref()) },
    NameTag { tokens: &["keywords"], value: NameValue::Keywords },
];

/// What `o` lets out of the values naming tags hold: [`export_metadata`] itself, for the photo and for a copy of it with
/// every value a [`NameValue::Formatted`] tag formats filled in. The position and keywords stay the photo's own: a
/// private place and the keyword list's options decide by them.
fn name_fields(p: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, o: &ExportOptions) -> NameRecords {
    let mut probe = p.clone();
    for tag in NAME_TAGS {
        if let NameValue::Formatted { fill, .. } = &tag.value {
            fill(&mut probe);
        }
    }
    NameRecords { record: export_metadata(p, catalog, o).unwrap_or_default(), probe: export_metadata(&probe, catalog, o).unwrap_or_default() }
}

/// Whether the rename tokens give `token` a value of their own (the photo's), rather than leaving it as typed.
fn rename_gives_a_value(token: &str) -> bool {
    let tag = format!("{{{token}}}");
    crate::rename::expand_tokens(&tag, &crate::rename::sample_photo(), 1, 1) != tag
}

/// What naming tag `token` gives in an export's file name when the export decides it: what the exported record holds
/// ([`NAME_TAGS`]), so nothing for a value the export leaves out of the file. `None` leaves the tag to the rename tokens
/// (the photo's own value): for the tags that aren't information about the photo, and for a tag nothing knows, which
/// stays as typed. A tag the rename tokens know but the table doesn't gives nothing: a new rename token can't put the
/// photo's value into a name before it is given its field.
fn name_tag_override(token: &str, kept: &NameRecords) -> Option<String> {
    name_tag_in(NAME_TAGS, token, kept)
}

/// [`name_tag_override`] by `table` (a test's table can lack a tag the rename tokens know).
fn name_tag_in(table: &[NameTag], token: &str, kept: &NameRecords) -> Option<String> {
    let Some(tag) = table.iter().find(|t| t.tokens.contains(&token)) else {
        return rename_gives_a_value(token).then(String::new);
    };
    match &tag.value {
        NameValue::Own => None,
        NameValue::Text(get) => Some(get(&kept.record).unwrap_or_default().to_string()),
        NameValue::Formatted { held, .. } => (!held(&kept.probe)).then(String::new),
        NameValue::Keywords => Some(kept.record.hierarchical_keywords.join(" ")),
    }
}

/// The metadata to embed for `photo` under `o.metadata` / `o.remove_location`. `None` = embed nothing.
/// Keywords follow the catalog's keyword list ([`export_keywords`]).
pub fn export_metadata(photo: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, o: &ExportOptions) -> Option<Metadata> {
    let m = &photo.meta;
    let text = |s: &str| (!s.trim().is_empty()).then(|| s.to_string());
    // copyright info (also under "copyright only"): notice, creator, status, usage terms, info URL
    let mut out = Metadata {
        copyright: text(&m.copyright),
        copyright_marked: m.copyright_status.marked(),
        usage_terms: text(&m.usage_terms),
        copyright_url: text(&m.copyright_url),
        artist: text(&m.creator),
        software: Some(lcc_brand::DISPLAY_NAME.into()),
        ..Default::default()
    };
    match o.metadata {
        MetadataPolicy::Custom => return Some(custom_metadata(photo, catalog, o)),
        MetadataPolicy::None => return None,
        MetadataPolicy::Copyright => return Some(out),
        MetadataPolicy::CopyrightContact => {
            out.contact = m.contact.clone();
            return Some(out);
        }
        MetadataPolicy::All | MetadataPolicy::AllExceptCamera => {}
    }
    out.contact = m.contact.clone();
    out.title = text(&m.title);
    out.headline = text(&m.headline);
    out.caption = text(&m.caption);
    out.description_writer = text(&m.description_writer);
    out.category = text(&m.category);
    out.supplemental_categories = m.supplemental_categories.clone();
    out.subject_code = m.subject_code.clone();
    out.alt_text = text(&m.alt_text);
    out.extended_description = text(&m.extended_description);
    m.write_location(&mut out);
    let keywords = export_keywords(&m.keywords, catalog, o);
    out.keywords = keywords.flat;
    out.hierarchical_keywords = keywords.hierarchical;
    // a capture time guessed from the file's date at import is the library's stand-in, never written as the photo's
    // (as the sidecar writer does)
    out.capture_time = photo.captured_stated().and_then(DateTime::parse_iso);
    out.rating = (photo.rating > 0).then(|| crate::sidecar::file_rating(photo.rating));
    // Pixels are exported upright: orientation is baked in.
    out.orientation = Some(lcc_meta::Orientation::Normal);
    if removes_location(photo, catalog, o) {
        // the one definition of a location, shared with the sidecar and the Original check (FX-138)
        out.clear_location();
    }
    if o.writes_camera() {
        // Make and Model as read (issue #1618); catalogs from before they were kept separately
        // only have the label, which stands in for the Model.
        let (make, model) = if m.camera_make.is_empty() && m.camera_model.is_empty() {
            (None, text(&m.camera))
        } else {
            (text(&m.camera_make), text(&m.camera_model))
        };
        out.make = make;
        out.model = model;
        out.lens_make = text(&m.lens_make);
        out.lens_model = text(&m.lens);
        out.focal_length = m.focal_mm.map(f64::from);
        out.f_number = m.aperture.map(f64::from);
        out.exposure_time = m.shutter_seconds();
        out.iso = m.iso;
    }
    Some(out)
}

/// The metadata a custom selection ([`MetadataPolicy::Custom`]) embeds for `photo`: what "All" writes, each field kept
/// only when its group is ticked; keywords by kind (people, the others); never an orientation (pixels are exported
/// upright). Remove Location (or a private place) and Remove Person Info still take their fields out. The record is
/// taken apart field by field: a field added to [`Metadata`] doesn't build until it is given a group here.
pub fn custom_metadata(photo: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, o: &ExportOptions) -> Metadata {
    use MetadataGroup as G;
    let all = ExportOptions { metadata: MetadataPolicy::All, remove_location: false, remove_person_info: false, ..o.clone() };
    let full = export_metadata(photo, catalog, &all).unwrap_or_default();
    let has = |g: G| o.metadata_fields.has(g);
    fn keep<T>(on: bool, v: T) -> T
    where
        T: Default,
    {
        if on { v } else { T::default() }
    }
    let kw = catalog.export_keyword_kinds(&photo.meta.keywords, has(G::Keywords), has(G::PersonKeywords) && !o.remove_person_info);
    let Metadata {
        make,
        model,
        serial_number: _,
        software,
        lens_make,
        lens_model,
        lens_serial_number: _,
        lens_spec: _,
        stabilization: _,
        capture_time,
        exposure_time,
        f_number,
        iso,
        focal_length,
        focal_length_35mm: _,
        flash: _,
        exposure_bias: _,
        exposure_program: _,
        metering_mode: _,
        white_balance: _,
        orientation: _,
        gps,
        width: _,
        height: _,
        artist,
        copyright,
        copyright_marked,
        usage_terms,
        copyright_url,
        title,
        headline,
        caption,
        description_writer,
        category,
        alt_text,
        extended_description,
        sublocation,
        city,
        state,
        country,
        country_code,
        contact,
        keywords: _,
        supplemental_categories,
        subject_code,
        hierarchical_keywords: _,
        rating,
        label: _,
        regions: _,
        focus: _,
        fuji_recipe: _,
        image_number: _,
        mechanical_shutter_count: _,
        maker_note_serial: _,
        maker_note_lens: _,
        maker_note_iso: _,
        camera_notes: _,
    } = full;
    let mut m = Metadata {
        make: keep(has(G::Camera), make),
        model: keep(has(G::Camera), model),
        lens_make: keep(has(G::Camera), lens_make),
        lens_model: keep(has(G::Camera), lens_model),
        software: keep(has(G::Software), software),
        capture_time: keep(has(G::CaptureTime), capture_time),
        exposure_time: keep(has(G::Exposure), exposure_time),
        f_number: keep(has(G::Exposure), f_number),
        iso: keep(has(G::Exposure), iso),
        focal_length: keep(has(G::Exposure), focal_length),
        gps: keep(has(G::Gps), gps),
        artist: keep(has(G::Creator), artist),
        copyright: keep(has(G::Copyright), copyright),
        copyright_marked: keep(has(G::Copyright), copyright_marked),
        usage_terms: keep(has(G::Copyright), usage_terms),
        copyright_url: keep(has(G::Copyright), copyright_url),
        title: keep(has(G::TitleCaption), title),
        headline: keep(has(G::TitleCaption), headline),
        caption: keep(has(G::TitleCaption), caption),
        description_writer: keep(has(G::TitleCaption), description_writer),
        alt_text: keep(has(G::TitleCaption), alt_text),
        extended_description: keep(has(G::TitleCaption), extended_description),
        category: keep(has(G::Categories), category),
        supplemental_categories: keep(has(G::Categories), supplemental_categories),
        subject_code: keep(has(G::Categories), subject_code),
        sublocation: keep(has(G::PlaceNames), sublocation),
        city: keep(has(G::PlaceNames), city),
        state: keep(has(G::PlaceNames), state),
        country: keep(has(G::PlaceNames), country),
        country_code: keep(has(G::PlaceNames), country_code),
        contact: keep(has(G::CreatorContact), contact),
        keywords: kw.flat,
        hierarchical_keywords: kw.hierarchical,
        rating: keep(has(G::Rating), rating),
        // never exported by any choice
        serial_number: None,
        lens_serial_number: None,
        lens_spec: None,
        stabilization: None,
        focal_length_35mm: None,
        flash: None,
        exposure_bias: None,
        exposure_program: None,
        metering_mode: None,
        white_balance: None,
        orientation: None,
        width: None,
        height: None,
        label: None,
        regions: Vec::new(),
        focus: None,
        fuji_recipe: None,
        image_number: None,
        mechanical_shutter_count: None,
        maker_note_serial: None,
        maker_note_lens: None,
        maker_note_iso: None,
        camera_notes: None,
    };
    if removes_location(photo, catalog, o) {
        m.clear_location();
    }
    m
}

/// What a custom selection's export of `photo` (named `label`) did not write of what was ticked, beyond what the format
/// can't hold ([`metadata_left_out`]): the position and place names of a photo inside a private place, what Remove
/// Location and Remove Person Info took out, and keys this version doesn't know. Nothing for the other choices.
pub fn custom_notes(photo: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, o: &ExportOptions, label: &str) -> Vec<String> {
    use MetadataGroup as G;
    if o.metadata != MetadataPolicy::Custom {
        return Vec::new();
    }
    let has = |g: G| o.metadata_fields.has(g);
    let mut out = Vec::new();
    let mut location = Metadata::default();
    photo.meta.write_location(&mut location);
    let located = location.has_location();
    if (has(G::Gps) || has(G::PlaceNames)) && located {
        if o.remove_location {
            out.push(format!("{label}: Remove Location Info is on, so its ticked GPS position and place names were not exported"));
        } else if photo.meta.gps.is_some_and(|g| catalog.is_private_location(g)) {
            out.push(format!("{label}: it lies in a private location, so its GPS position and place names were not exported"));
        }
    }
    if has(G::PersonKeywords) && o.remove_person_info {
        out.push(format!("{label}: Remove Person Info is on, so its person keywords were not exported"));
    }
    if !o.metadata_fields.unknown.is_empty() {
        out.push(format!("{label}: metadata groups this version doesn't know were not exported: {}", o.metadata_fields.unknown.join(", ")));
    }
    out
}

/// Recognized raw XMP location properties make an Original unsafe to copy even when malformed or held
/// in an ordinary packet not projected into `Metadata` (port of upstream PR 3054). Every ordinary JPEG
/// packet and the extended one are parsed; a packet or chunk stream that can't be fully inspected
/// fails closed. The Exif GPS IFD's coordinates count too, readable as a position or not.
///
/// `is_location` picks the properties that count: [`lcc_meta::is_location_property`], or
/// [`lcc_meta::is_gps_property`] for a position cleared in the library.
fn original_embeds_xmp_location(bytes: &[u8], label: &str, is_location: fn(&str) -> bool) -> Result<bool, String> {
    // (a PSD's packet too: its metadata was already read strictly, but the raw properties a
    // projection drops, such as a malformed position or an IPTC Extension location, only show here)
    let (embedded, ordinary_packets) = if bytes.starts_with(&[0xff, 0xd8]) {
        lcc_meta::jpeg_segments_with_all_xmp(bytes)
    } else {
        let embedded = lcc_meta::embedded(bytes);
        let packets = embedded.xmp.iter().cloned().collect();
        (embedded, packets)
    };
    let mut found = false;
    for packet in ordinary_packets.iter().map(String::as_str).chain(embedded.xmp_extended.as_deref()) {
        let xmp = lcc_meta::parse_xmp(packet).map_err(|e| {
            crate::said::message(
                lcc_brand::msgid("{name}: can't verify location metadata in this original file: {why}"),
                &[("name", &label), ("why", &crate::said::message(lcc_brand::msgid("malformed embedded XMP: {error}"), &[("error", &e)]))],
            )
        })?;
        if xmp.properties_truncated {
            return Err(crate::said::message(
                lcc_brand::msgid("{name}: can't verify location metadata in this original file: {why}"),
                &[("name", &label), ("why", &lcc_brand::msgid("embedded XMP property limit was exceeded"))],
            ));
        }
        found |= xmp.states(is_location);
    }
    if embedded.chunk_walk_incomplete {
        return Err(crate::said::message(
            lcc_brand::msgid("{name}: can't verify location metadata in this original file: {why}"),
            &[("name", &label), ("why", &lcc_brand::msgid("embedded PNG/WebP chunk stream is incomplete"))],
        ));
    }
    // Exif GPS coordinates count as the `exif:GPS…` properties do, also when a missing hemisphere
    // ref keeps them from reading as a position
    if is_location("exif:GPSLatitude") && embedded.exif.as_deref().is_some_and(lcc_meta::exif_has_gps_coordinates) {
        found = true;
    }
    Ok(found)
}

pub struct Exported {
    pub file_name: String,
    /// The file itself, and where it is.
    pub body: ExportedBody,
    pub width: usize,
    pub height: usize,
    /// Files written next to it, named like it with another extension: `(extension, bytes)` (the
    /// XMP sidecar of an `Original` export).
    pub sidecars: Vec<(&'static str, Vec<u8>)>,
    /// Set when the render was tried on the GPU and fell back to the CPU: why (see
    /// `docs/gpu-pipeline.md`). The file holds the CPU render either way.
    pub gpu_fallback: Option<String>,
    /// The JPEG quality a file-size limit (`limitKb`) settled on: the highest up to the requested
    /// quality whose file fits. None without a limit (and for formats other than JPEG).
    pub limit_quality: Option<u8>,
    /// What the render reported without failing (e.g. a plug-in filter that was skipped).
    pub warnings: Vec<String>,
}

/// Where an export's file is until it is written. Only a render's (and a DNG's, or a small Original's) is in memory:
/// [`Exported::contents`] is the one way to its bytes whichever it is.
pub enum ExportedBody {
    /// The encoded file.
    Bytes(Vec<u8>),
    /// A video clip's movie of `len` bytes, in a temporary file: moved into place rather than written.
    Movie { file: crate::export_video::TempFile, len: u64 },
    /// A large Original export of the `len`-byte file `src`: copied into place, never read into memory
    /// ([`ORIGINAL_COPY_FROM`]).
    Copy { src: String, len: u64 },
}

impl Exported {
    /// Write the export to `path` with its sidecars (named like the Placer names them, [`sidecar_path`]), replacing
    /// earlier files of those names: a writer for an export to a single path outside a batch (the CLI's `render` goes
    /// through the batch writer instead, with [`Destination::exact_refuses_another_files_sidecar`], which refuses
    /// with the same text). `guard` is asked about every file first, so nothing is written over a catalogued original or its
    /// sidecar, however it is spelled; nor over a sidecar that is another file's ([`another_files_sidecar`]); and a
    /// failure writes nothing the caller didn't see ([`write_group_replacing`]). Returns the sidecars written.
    pub fn save(&self, path: &str, guard: &crate::originals::OriginalGuard) -> Result<Vec<String>, String> {
        let files = group_files(self, path);
        check_targets(guard, &files, &|_| false)?;
        if let Some(theirs) = another_files_sidecar(&files, &|p| std::path::Path::new(p).exists()) {
            return Err(another_files_sidecar_refusal(path, theirs));
        }
        write_group_replacing(&mut write_file, self, &files, true, &|| false).map_err(|f| f.error)
    }

    /// The exported file's size in bytes.
    pub fn len(&self) -> u64 {
        match &self.body {
            ExportedBody::Bytes(b) => b.len() as u64,
            ExportedBody::Movie { len, .. } | ExportedBody::Copy { len, .. } => *len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The exported file's contents: the bytes, or a movie or large Original read from its file (at most
    /// [`MAX_MOVIE_IN_MEMORY`]: a longer one is an error saying so, never a cut or empty file). For consumers that
    /// take the file as bytes (publish services); writing to disk is [`Self::save`].
    pub fn contents(&self) -> Result<std::borrow::Cow<'_, [u8]>, String> {
        let (file, what): (&std::path::Path, &str) = match &self.body {
            ExportedBody::Bytes(b) => return Ok(std::borrow::Cow::Borrowed(b)),
            ExportedBody::Movie { file, .. } => (&file.0, "movie"),
            ExportedBody::Copy { src, .. } => (std::path::Path::new(src), "file"),
        };
        match crate::bounded_read::read_bounded(file, MAX_MOVIE_IN_MEMORY) {
            Ok(b) => Ok(std::borrow::Cow::Owned(b)),
            Err(crate::bounded_read::ReadError::TooLarge(n)) => {
                let template = if what == "movie" {
                    lcc_brand::msgid(
                        "{name}: the movie is {size} MB, more than the {max} MB that can be sent in one piece; export it to a folder instead",
                    )
                } else {
                    lcc_brand::msgid(
                        "{name}: the file is {size} MB, more than the {max} MB that can be sent in one piece; export it to a folder instead",
                    )
                };
                Err(crate::said::message(template, &[("name", &self.file_name), ("size", &(n >> 20)), ("max", &(MAX_MOVIE_IN_MEMORY >> 20))]))
            }
            Err(e) => Err(format!("{}: {e}", self.file_name)),
        }
    }

    /// [`Self::contents`], taken: the bytes held in memory are not copied.
    pub fn into_contents(self) -> Result<Vec<u8>, String> {
        match self.body {
            ExportedBody::Bytes(b) => Ok(b),
            _ => self.contents().map(std::borrow::Cow::into_owned),
        }
    }
}

/// The largest movie or large Original [`Exported::contents`] reads into memory (a publish upload holds the whole file).
pub const MAX_MOVIE_IN_MEMORY: u64 = 2 << 30;

/// Photo `p` as developed (cropped) at full resolution, in whole pixels: a crop's float noise (5999.999… for 6000)
/// must not decide a half-pixel tie.
pub(crate) fn developed_size(p: &lcc_catalog::Photo) -> (f64, f64) {
    let (w, h) = lcc_pipeline::native_output_size(p.width.max(1) as usize, p.height.max(1) as usize, &p.develop, crate::media::render_lens(p));
    (w.round().max(1.0), h.round().max(1.0))
}

/// The long edge a lossy DNG of `p` is scaled to under `resize`. The DNG holds the whole frame (the crop travels in its
/// XMP), so the frame is scaled by what the size asks of the cropped picture: the crop then comes out at that size.
fn lossy_long_edge(p: &lcc_catalog::Photo, resize: &Resize) -> u32 {
    let (w, h) = developed_size(p);
    let frame = f64::from(p.width.max(p.height).max(1));
    // (saturating: a float cast clamps at the ends, and the scale is finite)
    ((frame * resize.scale(w, h)).round() as u32).max(1)
}

/// Output size of photo `p` under `o` (its cropped full size when `o.resize` is `None`).
pub fn output_size(p: &lcc_catalog::Photo, o: &ExportOptions) -> (usize, usize) {
    let (w, h) = developed_size(p);
    match &o.resize {
        Some(r) => r.apply(w, h),
        None => (w as usize, h as usize),
    }
}

/// The size in pixels of the file an export of `p` under `o` writes: a rendered file's [`output_size`], a movie's (even
/// sides), a lossy DNG's scaled frame, else the original's own (an Original, and a DNG that keeps the raw data).
pub fn written_size(p: &lcc_catalog::Photo, o: &ExportOptions) -> (usize, usize) {
    let own = (p.width as usize, p.height as usize);
    if !o.format.is_rendered() {
        let lossy = o.format == ExportFormat::Dng && o.dng_compression == DngCompression::Lossy;
        let Some(resize) = o.resize.as_ref().filter(|_| lossy) else { return own };
        let (long, edge) = (own.0.max(own.1), lossy_long_edge(p, resize) as usize);
        if long <= edge {
            return own;
        }
        let k = edge as f64 / long as f64;
        let side = |v: usize| ((v as f64 * k).round() as usize).max(1);
        return (side(own.0), side(own.1));
    }
    if is_video_clip(p) {
        let movie = ExportOptions { resize: o.video_max_side.map(Resize::long_edge), ..o.clone() };
        let (w, h) = output_size(p, &movie);
        return ((w & !1).max(2), (h & !1).max(2));
    }
    output_size(p, o)
}

/// Bytes a full-size preview holds per pixel of its picture beside the decoded source ([`full_preview_bytes`]), on the
/// processor and on the GPU: fitted to renders of 45 MP photos (the processor's checked at 81 MP too).
const PREVIEW_CPU_BYTES_PER_PX: usize = 70;
const PREVIEW_GPU_BYTES_PER_PX: usize = 185;

/// How a preview at the file's full size can be made ([`full_preview`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FullPreview {
    /// On the device the export uses.
    AsExported,
    /// On the processor ([`PreparedExport::on_processor`]): it would not fit on the GPU.
    OnProcessor,
    /// Not at all: show a smaller version.
    TooLarge,
}

/// The working memory a full-size preview of `p` under `o` is estimated to take: the decoded original (12 B per pixel)
/// and the pipeline's planes, per pixel of the picture.
pub fn full_preview_bytes(p: &lcc_catalog::Photo, o: &ExportOptions, gpu: bool) -> usize {
    let (w, h) = output_size(p, o);
    let per_px = if gpu { PREVIEW_GPU_BYTES_PER_PX } else { PREVIEW_CPU_BYTES_PER_PX };
    let source = (p.width as usize).saturating_mul(p.height as usize).saturating_mul(12);
    source.saturating_add(w.saturating_mul(h).saturating_mul(per_px))
}

/// The most a full-size preview may take: a quarter of the computer's memory, or the budget of the caches ("Memory for
/// caches") when that is lower. A higher budget does not raise it: the caches may hold that memory at the same time.
pub fn full_preview_limit() -> usize {
    let budget = crate::memory::budget();
    crate::memory::installed_ram().map_or(budget, |ram| (ram / 4).min(budget))
}

/// How to preview `p` under `o` at full size within `limit` bytes ([`full_preview_limit`]).
pub fn full_preview(p: &lcc_catalog::Photo, o: &ExportOptions, limit: usize) -> FullPreview {
    full_preview_on(p, o, limit, export_gpu() && lcc_gpu::enabled())
}

fn full_preview_on(p: &lcc_catalog::Photo, o: &ExportOptions, limit: usize, gpu: bool) -> FullPreview {
    if full_preview_bytes(p, o, gpu) <= limit {
        FullPreview::AsExported
    } else if gpu && full_preview_bytes(p, o, false) <= limit {
        FullPreview::OnProcessor
    } else {
        FullPreview::TooLarge
    }
}

/// [`full_preview`] for a preview that also shows HDR ([`crate::export_hdr_preview`]): the plan, and whether HDR is
/// part of it at full size. When only the SDR picture fits, the plan is the SDR one and HDR is shown from a smaller
/// render.
pub fn full_preview_with_hdr(p: &lcc_catalog::Photo, o: &ExportOptions, limit: usize) -> (FullPreview, bool) {
    let (w, h) = output_size(p, o);
    let both = full_preview(p, o, limit.saturating_sub(w.saturating_mul(h).saturating_mul(GAIN_MAP_BYTES_PER_PX)));
    if both != FullPreview::TooLarge { (both, true) } else { (full_preview(p, o, limit), false) }
}

/// Hold `bytes` of the export's memory while a preview renders, so that it and a running export don't add up. `None`:
/// `stop()` said so while it waited.
pub fn hold_preview_memory(bytes: usize, stop: &dyn Fn() -> bool) -> Option<impl Sized> {
    crate::memory::export_gate().acquire_until(bytes, stop)
}

/// Render photo `id` at the requested size and encode it (or copy / convert its original for
/// [`ExportFormat::Original`] / [`ExportFormat::Dng`]).
pub fn export_photo(session: &mut crate::Session, id: lcc_catalog::PhotoId, o: &ExportOptions, seq: usize) -> Result<Exported, String> {
    prepare_export(session, id, o, seq)?.run()
}

/// One photo's export, set up from the session ([`prepare_export`]). [`PreparedExport::run`] does
/// the heavy part (read, decode, render, encode) without the session, so it can run on another
/// thread.
pub struct PreparedExport {
    pub photo: lcc_catalog::PhotoId,
    pub file_name: String,
    /// The folder of the photo's original on disk ([`DestinationMode::SameAsOriginal`]); `None`
    /// for a demo photo or one in the browser's storage.
    pub source_dir: Option<String>,
    work: Work,
    /// The library's originals, which [`run_batch`] never writes over (shared by a batch).
    guard: std::sync::Arc<crate::originals::OriginalGuard>,
    /// Estimated working memory of [`Self::run`] (bytes), held from [`crate::memory::export_gate`]
    /// while it runs beside other photos of a batch.
    weight: usize,
    /// When the GPU is busy with other photos it renders on the processor instead of waiting
    /// ([`export_mix`] when it was prepared).
    mix: bool,
    /// Its renders may use the GPU ([`export_gpu`] when it was prepared).
    gpu: bool,
    /// [`Self::preview_until`] also renders an HDR file's HDR rendition ([`Self::keep_hdr`]).
    want_hdr: bool,
    /// Said in the result's warnings: what was changed from what was asked before any work (a file name cut to fit a
    /// file system, FX-224; a size past the largest written).
    notes: Vec<String>,
    /// What a custom metadata selection did not write of what was ticked ([`custom_notes`]): said in the warnings.
    metadata_notes: Vec<String>,
    /// What is said about [`Self::file_name`] ([`export_name`]).
    name_notes: Vec<String>,
    /// The settings and batch position the file was named with, to name it again when a waiting export starts
    /// ([`Self::refresh_privacy`]).
    named: Box<(ExportOptions, usize)>,
}

struct RenderWork {
    job: crate::media::RenderJob,
    /// The HDR rendition of a gain map JPEG (`job` renders its SDR base).
    hdr_job: Option<crate::media::RenderJob>,
    /// An HDR file's SDR rendition for a preview ([`prepare_preview`]); `None` for an export.
    sdr_job: Option<crate::media::RenderJob>,
    meta: Option<Metadata>,
    opts: ExportOptions,
    /// Source pixels the render reads (its GPU memory, for a gain map's turn at the device).
    src_px: usize,
    /// A preview's render size over the file's, below 1 when the preview is made smaller than the file
    /// ([`prepare_preview`]); 1 for an export. [`PreparedExport::preview_until`] scales the output sharpening and the
    /// watermark's smallest size by it.
    preview_scale: f32,
}

enum Work {
    Render(Box<RenderWork>),
    /// A video clip exported as a movie ([`crate::export_video`]).
    Video(Box<crate::export_video::VideoWork>),
    /// [`ExportFormat::Original`] (the file's bytes + an XMP sidecar) or [`ExportFormat::Dng`] (the
    /// raw data re-encoded as a lossless DNG with the edits in its XMP).
    File {
        path: String,
        read: Option<crate::merge::ByteReader>,
        packet: String,
        dng: Option<DngCompression>,
        /// Lossy DNG: JPEG quality and the long edge to scale to (`None`: full size).
        quality: u8,
        lossy_edge: Option<u32>,
        /// The original must not carry a location ([`removes_location`]).
        remove_location: bool,
        /// The photo's GPS position was cleared in the library ([`lcc_catalog::Meta::gps_removed`]): the
        /// original must not carry one.
        gps_cleared: bool,
        /// The library's private places (Map module): an original whose own position is inside one
        /// must not carry a location, wherever the library places the photo now.
        private_places: Vec<lcc_geo::SavedLocation>,
        label: String,
        size: (usize, usize),
        /// The photo's camera-profile choice (`profile.camera`): a DNG carries the colour the photo renders with.
        camera: String,
        /// The photo's process number: V1 to V14 keep their camera-look fit and raw levels in a DNG too.
        process: u32,
        /// The options it was prepared with, to take the privacy decisions again when a waiting export starts
        /// ([`PreparedExport::refresh_privacy`]).
        opts: Box<ExportOptions>,
        /// Why it can no longer be written (set by [`PreparedExport::refresh_privacy`]): reported when it runs.
        refusal: Option<String>,
    },
}

impl Work {
    /// The working memory of a file export (an Original or DNG) of a photo whose file is `file_size` bytes: the file,
    /// when it is read ([`copies_original`]: a large original copied file to file is not), and a DNG's samples. `None`
    /// for a render or a movie. Taken again with the privacy decisions, which say whether the file is read
    /// ([`PreparedExport::refresh_privacy`]).
    fn file_weight(&self, file_size: u64) -> Option<usize> {
        let Work::File { path, read, dng, remove_location, gps_cleared, private_places, size, .. } = self else { return None };
        let checked = reads_for_location(*remove_location, *gps_cleared, private_places);
        let held = if copies_original(path, read.is_some(), dng.is_some(), checked) { 0 } else { file_size as usize };
        Some(held.saturating_add(if dng.is_some() { size.0.saturating_mul(size.1).saturating_mul(6) } else { 0 }))
    }
}

/// Set up the export of photo `id` at 1-based position `seq` of a batch. (For a whole batch use
/// [`prepare_batch`]: it looks at the library's originals once.)
pub fn prepare_export(session: &mut crate::Session, id: lcc_catalog::PhotoId, o: &ExportOptions, seq: usize) -> Result<PreparedExport, String> {
    let guard = std::sync::Arc::new(session.original_guard());
    prepare_guarded(session, id, o, seq, guard)
}

/// [`prepare_export`] for each of `ids` in order (`{seq}` = position, from 1).
pub fn prepare_batch(session: &mut crate::Session, ids: &[lcc_catalog::PhotoId], o: &ExportOptions) -> Result<Vec<PreparedExport>, String> {
    let guard = std::sync::Arc::new(session.original_guard());
    prepare_batch_guarded(session, ids, o, &guard)
}

/// [`prepare_batch`] of still images: a video clip gives its poster frame ([`prepare_still`]), not a movie (Email Photo's
/// attachments, #1800).
pub fn prepare_batch_stills(session: &mut crate::Session, ids: &[lcc_catalog::PhotoId], o: &ExportOptions) -> Result<Vec<PreparedExport>, String> {
    let guard = std::sync::Arc::new(session.original_guard());
    ids.iter().enumerate().map(|(i, id)| prepare_as(session, *id, o, i + 1, guard.clone(), false)).collect()
}

/// [`prepare_batch`] against a `guard` the caller shares with other batches (a run of several presets prepares one batch
/// per preset).
pub(crate) fn prepare_batch_guarded(
    session: &mut crate::Session,
    ids: &[lcc_catalog::PhotoId],
    o: &ExportOptions,
    guard: &std::sync::Arc<crate::originals::OriginalGuard>,
) -> Result<Vec<PreparedExport>, String> {
    ids.iter().enumerate().map(|(i, id)| prepare_guarded(session, *id, o, i + 1, guard.clone())).collect()
}

/// [`prepare_export`] against a `guard` the caller built once for all its photos: building one walks the whole library,
/// so a caller that prepares many photos one by one (a publish, issue #1375) shares it, as [`prepare_batch`] does.
pub(crate) fn prepare_guarded(
    session: &mut crate::Session,
    id: lcc_catalog::PhotoId,
    o: &ExportOptions,
    seq: usize,
    guard: std::sync::Arc<crate::originals::OriginalGuard>,
) -> Result<PreparedExport, String> {
    prepare_as(session, id, o, seq, guard, true)
}

/// [`prepare_export`] of a still image: a video clip gives its poster frame rendered with its edits, in `o`'s format,
/// not a movie (a web gallery's images, which its pages show as pictures).
pub fn prepare_still(session: &mut crate::Session, id: lcc_catalog::PhotoId, o: &ExportOptions, seq: usize) -> Result<PreparedExport, String> {
    let guard = std::sync::Arc::new(session.original_guard());
    prepare_as(session, id, o, seq, guard, false)
}

/// [`prepare_guarded`]; `movie`: a video clip in a rendered format is exported as a movie (else as a still).
fn prepare_as(
    session: &mut crate::Session,
    id: lcc_catalog::PhotoId,
    o: &ExportOptions,
    seq: usize,
    guard: std::sync::Arc<crate::originals::OriginalGuard>,
    movie: bool,
) -> Result<PreparedExport, String> {
    let p = session.catalog.photo(id).ok_or("no such photo")?;
    let as_movie = movie && is_video_clip(p) && o.format.is_rendered();
    if as_movie && let Some(why) = unprobed_clip_refusal(p) {
        return Err(why);
    }
    let (file_name, name_notes) = export_name(o, p, &session.catalog, seq, as_movie);
    let named = Box::new((o.clone(), seq));
    // (also for stored settings, a publish service and saved presets, which skip the check of `app.export`)
    if o.format == ExportFormat::Original && o.metadata == MetadataPolicy::Custom {
        return Err(per_file(&p.file_name, &ORIGINAL_CUSTOM));
    }
    let mut notes: Vec<String> = Vec::new();
    // an Original is the file itself: names of people stored inside it can't be taken out of it
    if o.format == ExportFormat::Original && o.remove_person_info {
        notes.push(person_info_kept_warning(&p.file_name));
    }
    let source_dir = original_folder(&p.source);
    if let Some(v) = p.video.as_ref().filter(|_| movie && o.format.is_rendered()) {
        let lcc_catalog::Source::File { path } = &p.source else {
            return Err(crate::said::message(lcc_brand::msgid("{name}: a video clip without a file"), &[("name", &p.file_name)]));
        };
        let px = (v.width as usize).saturating_mul(v.height as usize);
        let work = crate::export_video::VideoWork {
            src: std::path::PathBuf::from(path),
            trim: (v.trim_in, v.trim_out),
            settings: (*p.develop).clone(),
            format: o.video_format,
            quality: o.video_quality,
            max_side: o.video_max_side,
            file_name: file_name.clone(),
            hooks: Default::default(),
        };
        // a movie takes neither these choices nor any photo metadata: said, or a batch writes unmarked, bare movies
        // beside marked stills and reports success (with the privacy choices, so said again when a waiting export starts)
        let metadata_notes = movie_notes(o, p, &session.catalog, &file_name);
        // a decoded frame, its graded copy and the pipeline's planes, plus the encoder's frames
        let weight = px.saturating_mul(96);
        return Ok(PreparedExport {
            photo: id,
            file_name,
            source_dir,
            work: Work::Video(Box::new(work)),
            guard,
            weight,
            mix: false,
            gpu: export_gpu(),
            want_hdr: true,
            notes,
            metadata_notes,
            name_notes,
            named,
        });
    }
    // HDR output only for photos edited in HDR; the rest of the batch exports as usual
    let sdr_opts;
    let o = if o.hdr && !p.develop.hdr.enabled {
        sdr_opts = ExportOptions { hdr: false, ..o.clone() };
        &sdr_opts
    } else {
        o
    };
    let (full_px, long) = ((p.width as usize).saturating_mul(p.height as usize), p.width.max(p.height) as usize);
    let (work, weight) = if o.format.is_rendered() {
        let logo = check_watermark_graphic(o)?;
        let (w, h) = output_size(p, o);
        let (nw, nh) = developed_size(p);
        let native_px = (nw * nh) as usize;
        let label = p.file_name.clone();
        if o.resize.as_ref().is_some_and(|r| r.cut_by_limits(nw, nh)) {
            notes.push(size_cut_warning(&label, (w, h)));
        }
        // a side past the format's limit fails after the whole render: refuse before it (FX-226)
        if let Some(why) = side_limit_refusal(o, (w, h)) {
            return Err(per_file(&label, &why));
        }
        let meta = export_metadata(p, &session.catalog, o);
        let gain_map = o.gain_map();
        // (HDR files are written without alpha: their transparent areas stay on white)
        let alpha = o.format.keeps_alpha() && !o.hdr_output();
        let mut job = session.export_job_with_alpha(id, w, h, o.effective_space(), o.effective_depth(), alpha)?;
        job.request.exact_size = true;
        job.key ^= EXACT_SIZE_KEY;
        let weight = render_weight(full_px, long, job.level, w.saturating_mul(h));
        if let Some(why) = too_big_for_memory((w, h), native_px, weight, crate::memory::total_ram()) {
            return Err(per_file(&label, &why));
        }
        let hdr_job = if gain_map {
            let mut hdr = session.export_job(id, w, h, o.effective_space(), OutputDepth::F32Hdr)?;
            hdr.request.exact_size = true;
            hdr.key ^= EXACT_SIZE_KEY;
            Some(hdr)
        } else {
            None
        };
        // a gain map also holds the HDR rendition (float), the SDR one in linear light and the
        // stages the two renders share
        let weight = if gain_map { weight.saturating_add(w.saturating_mul(h).saturating_mul(GAIN_MAP_BYTES_PER_PX)) } else { weight };
        let src_px = source_px(full_px, long, job.level);
        let mut opts = o.clone();
        if let Some(wm) = &mut opts.watermark {
            wm.logo = logo;
        }
        (Work::Render(Box::new(RenderWork { job, hdr_job, sdr_job: None, meta, opts, src_px, preview_scale: 1.0 })), weight)
    } else {
        let lcc_catalog::Source::File { path } = &p.source else {
            return Err(crate::said::message(
                lcc_brand::msgid("{name} is a generated demo photo: it has no original file to export"),
                &[("name", &p.file_name)],
            ));
        };
        // a movie's location can sit in places no reader here checks in full (QuickTime and
        // Matroska tags, a camera's GPS track): its file is never copied when it must not carry one
        if let Some(why) = video_location_refusal(p, &session.catalog, o) {
            return Err(why);
        }
        let dng = (o.format == ExportFormat::Dng).then_some(o.dng_compression);
        // the file's bytes; a DNG also decodes the raw data (16-bit samples) and writes it again
        let read = session.media.file_bytes.clone();
        let work = Work::File {
            camera: p.develop.profile.camera.clone(),
            process: p.develop.process.process().version().0,
            path: path.clone(),
            read,
            // the edits, and the metadata the export's choices let out (as a rendered file's, FX-137)
            packet: crate::sidecar::export_packet(p, &session.catalog, o),
            dng,
            quality: o.quality,
            lossy_edge: o.resize.as_ref().map(|r| lossy_long_edge(p, r)),
            remove_location: removes_location(p, &session.catalog, o),
            gps_cleared: p.meta.gps_removed.is_some(),
            private_places: session.catalog.saved_locations().filter(|l| l.private).cloned().collect(),
            label: p.file_name.clone(),
            size: (p.width as usize, p.height as usize),
            opts: Box::new(o.clone()),
            refusal: None,
        };
        let weight = work.file_weight(p.file_size).unwrap_or_default();
        (work, weight)
    };
    Ok(PreparedExport {
        photo: id,
        file_name,
        source_dir,
        work,
        guard,
        weight,
        mix: export_mix(),
        gpu: export_gpu(),
        want_hdr: true,
        notes,
        metadata_notes: session.catalog.photo(id).map(|p| custom_notes(p, &session.catalog, o, &p.file_name)).unwrap_or_default(),
        name_notes,
        named,
    })
}

/// The name `o` gives photo `p`'s export (`movie`: a video clip written as a new movie, which has the movie format's
/// extension) and what is said about it: a name cut to fit (FX-224), and naming tags left empty because the export
/// leaves their information out.
fn export_name(o: &ExportOptions, p: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, seq: usize, movie: bool) -> (String, Vec<String>) {
    let (mut name, cut) = o.file_name_and_cut(p, catalog, seq);
    let mut notes: Vec<String> = cut.then(|| name_cut_warning(&p.file_name, &name)).into_iter().collect();
    let withheld = o.withheld_name_tags(p, catalog);
    if !withheld.is_empty() {
        notes.push(format!(
            "{}: the file name tags {} were left empty, as this export's metadata settings leave that information out of the file",
            p.file_name,
            withheld.join(", ")
        ));
    }
    if movie {
        let stem = name.strip_suffix(o.format.extension()).unwrap_or(&name).trim_end_matches('.');
        name = format!("{stem}.{}", o.video_format.extension());
    }
    (name, notes)
}

/// What is said of the movie `name` of clip `p` under `o`: the choices it was written without
/// ([`movie_ignored_note`]) and the photo metadata it holds none of ([`movie_metadata_note`], which depends on the
/// privacy choices, and both name the file). Taken again when a waiting export starts ([`PreparedExport::refresh_privacy`]).
fn movie_notes(o: &ExportOptions, p: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, name: &str) -> Vec<String> {
    movie_ignored_note(o, p, name).into_iter().chain(movie_metadata_note(o, p, catalog, name)).collect()
}

/// The warning for the choices of `o` that the movie `name` of clip `p` was written without: the movie is graded and
/// framed like the clip and sized by `videoMaxSide` alone. A size counts when it isn't the one the movie has.
fn movie_ignored_note(o: &ExportOptions, p: &lcc_catalog::Photo, name: &str) -> Option<String> {
    let mut ignored: Vec<&str> = Vec::new();
    if o.watermark.is_some() {
        ignored.push("watermark");
    }
    if o.sharpen != SharpenFor::None {
        ignored.push("output sharpening");
    }
    // (the default size is nobody's choice: it is never said to have been left out)
    if o.resize.is_some() && !o.size_is_default {
        let (w, h) = developed_size(p);
        let movie = o.video_max_side.map_or(w.max(h), |m| w.max(h).min(f64::from(m)));
        let (sw, sh) = output_size(p, o);
        if sw.max(sh) as f64 != movie {
            ignored.push("image size (a movie's is set under Video)");
        }
    }
    (!ignored.is_empty()).then(|| format!("{name}: a video clip is exported as a movie, so it was written without the {}", ignored.join(", ")))
}

/// The warning for the photo metadata `o` would have written that the movie `name` of clip `p` holds none of.
fn movie_metadata_note(o: &ExportOptions, p: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, name: &str) -> Option<String> {
    let left = lcc_meta::metadata_fields(&export_metadata(p, catalog, o)?);
    (!left.is_empty()).then(|| {
        format!(
            "{name}: movies are written without photo metadata, so it was written without its {}; export the clip as Original files to keep them in its XMP sidecar",
            left.join(", ")
        )
    })
}

/// The warning for an Original export under Remove Person Info: its own embedded data is not touched.
fn person_info_kept_warning(name: &str) -> String {
    format!(
        "{name}: Remove Person Info does not change an original file, so any names of people stored inside it (keywords, face regions) were copied as they are; export as JPEG or TIFF to leave them out"
    )
}

/// Whether `p` is a video clip, for every decision an export makes about one: its media kind, or the facts of a clip
/// that was probed ([`lcc_catalog::Photo::video`]). A clip that couldn't be probed is a clip all the same (its file is
/// as much a movie as any, so its original is never copied when it must not carry a location); it just can't be
/// decoded here, so it has no movie or poster to write ([`unprobed_clip_refusal`]).
pub fn is_video_clip(p: &lcc_catalog::Photo) -> bool {
    p.kind == lcc_catalog::MediaKind::Video || p.video.is_some()
}

/// Why a video clip that couldn't be probed (it has no [`lcc_catalog::Photo::video`]) can't be exported as a picture or a
/// movie: nothing can decode it here, so its poster frame would be a placeholder and no movie can be written from it.
fn unprobed_clip_refusal(p: &lcc_catalog::Photo) -> Option<String> {
    (is_video_clip(p) && p.video.is_none()).then(|| {
        crate::said::message(lcc_brand::msgid("{name}: this video clip can't be decoded here (no size or length could be read from it), so it can't be exported as a picture or a movie; export it as Original files to copy the file"), &[("name", &p.file_name)])
    })
}

/// Why video clip `p`'s original file can't be copied under `o`: a movie's location can sit in places no reader here
/// checks in full (QuickTime and Matroska tags, a camera's GPS track), so its file is never copied when it must not
/// carry one: Remove Location, a position cleared or private in the library, or any private place at all, as the clip's
/// own position can't be shown to lie outside it. Decided by the media kind: a clip that couldn't be probed has no
/// [`lcc_catalog::Photo::video`] and is as much a movie.
fn video_location_refusal(p: &lcc_catalog::Photo, catalog: &lcc_catalog::Catalog, o: &ExportOptions) -> Option<String> {
    if !is_video_clip(p) {
        return None;
    }
    let why = if removes_location(p, catalog, o) || p.meta.gps_removed.is_some() {
        lcc_brand::msgid("can't remove the location from a video clip's original file")
    } else if catalog.saved_locations().any(|l| l.private) {
        lcc_brand::msgid("can't check that a video clip's original file holds no position inside your private places")
    } else {
        return None;
    };
    let instead = if p.video.is_some() {
        lcc_brand::msgid("export it in another format instead, which writes a new movie")
    } else {
        lcc_brand::msgid("and this clip can't be decoded here to write a new movie from it")
    };
    Some(crate::said::message(
        "{name}: {why}; {instead}",
        &[("name", &p.file_name), ("why", &crate::said::message(why, &[])), ("instead", &crate::said::message(instead, &[]))],
    ))
}

/// The warning for a resize that asked for more than is written ([`Resize::cut_by_limits`]).
fn size_cut_warning(name: &str, (w, h): (usize, usize)) -> String {
    format!(
        "{name}: the size asked for is larger than can be written (an enlargement stops at {} megapixels, a side at 65535 px), so it was written at {w} × {h}",
        (MAX_ENLARGED_PIXELS / 1e6) as u64
    )
}

/// The warning for a file name cut to fit the file system's name length (FX-224).
fn name_cut_warning(original: &str, written: &str) -> String {
    format!(
        "{original}: the file name from the naming template was longer than a file system takes ({} bytes), so it was cut to {written}; shorten the template or the title, creator or folder it uses",
        crate::rename::MAX_NAME_BYTES
    )
}

/// The folder a photo's original is in, for [`DestinationMode::SameAsOriginal`]. None for a demo
/// photo, and on the web, where an original lives in the browser's storage, not in a folder.
fn original_folder(source: &lcc_catalog::Source) -> Option<String> {
    let lcc_catalog::Source::File { path } = source else { return None };
    if cfg!(target_arch = "wasm32") {
        return None;
    }
    let dir = std::path::Path::new(path).parent()?.to_string_lossy().to_string();
    (!dir.is_empty()).then_some(dir)
}

/// Why an export (`o`) of `out` pixels can't be written, if it can't: a side past the format's limit (16,383 px for
/// lossy WebP, 16,384 for lossless, 30,000 for PSD). The other formats take any size an export can be.
fn side_limit_refusal(o: &ExportOptions, out: (usize, usize)) -> Option<String> {
    let (format, max) = match o.format {
        ExportFormat::Webp => ("WebP", lcc_codecs::webp_max_side(o.webp_lossy())),
        ExportFormat::Psd => ("PSD", lcc_codecs::PSD_MAX_SIDE),
        _ => return None,
    };
    (out.0.max(out.1) > max as usize).then(|| {
        crate::said::message(lcc_brand::msgid("{format} files are at most {max} pixels a side and this export would be {width} × {height}; choose a smaller size (Resize to) or another format"), &[("format", &format), ("max", &max), ("width", &out.0), ("height", &out.1)])
    })
}

/// Why an export of `out` pixels (`w`, `h`), from a photo of `native_px` pixels at its own size,
/// can't be made on a computer with `ram` bytes, given its working memory `weight`: an export
/// enlarged past the photo's size that needs more memory than the computer has would fail to
/// allocate, which ends the process rather than the export. Full-size and smaller exports, and
/// computers whose memory isn't known, are never refused.
fn too_big_for_memory(out: (usize, usize), native_px: usize, weight: usize, ram: Option<usize>) -> Option<String> {
    let ram = ram?;
    if out.0.saturating_mul(out.1) <= native_px || weight <= ram {
        return None;
    }
    let gb = |b: usize| b as f64 / (1u64 << 30) as f64;
    Some(crate::said::message(
        lcc_brand::msgid(
            "exporting at {width} × {height} needs about {need} GB of memory, more than this computer has ({ram} GB); choose a smaller size",
        ),
        &[("width", &out.0), ("height", &out.1), ("need", &format!("{:.0}", gb(weight).ceil())), ("ram", &format!("{:.0}", gb(ram)))],
    ))
}

/// Working memory of rendering a photo of `full_px` pixels (long edge `long`) from source level
/// `level` into `out_px` output pixels: the decoded source (linear RGB f32, 12 B/px) plus the
/// pipeline's planes and the encoded output (~36 B per output pixel). Measured: a 24 MP export
/// peaks at ~1.2 GB, one at 2048 px from the 2560 px preview at ~150 MB.
fn render_weight(full_px: usize, long: usize, level: crate::media::SourceLevel, out_px: usize) -> usize {
    source_px(full_px, long, level).saturating_mul(12).saturating_add(out_px.saturating_mul(36))
}

/// Pixels of the source a render of a photo of `full_px` pixels (long edge `long`) reads from
/// source level `level`.
fn source_px(full_px: usize, long: usize, level: crate::media::SourceLevel) -> usize {
    let edge = level.max_edge().min(long.max(1));
    let scale = edge as f64 / long.max(1) as f64;
    (full_px as f64 * scale * scale).min(usize::MAX as f64 / 64.0) as usize
}

/// Steps 1 and 2 of a rendered export ([`PreparedExport::run_until`]): decode the original, then the
/// SDR rendition, and a gain map JPEG's HDR one (`hdr_job`); on the GPU behind a turn of its own.
/// `t` times the steps for `<PREFIX>_PROFILE`.
#[allow(clippy::too_many_arguments)]
fn render_pair(
    job: crate::media::RenderJob,
    hdr_job: Option<crate::media::RenderJob>,
    src_px: usize,
    mix: bool,
    gpu: bool,
    check: &dyn Fn() -> Result<(), String>,
    t: &mut Option<web_time::Instant>,
) -> Result<(lcc_pipeline::Rendered, Option<DeepImage>, Option<String>), String> {
    let mut job = job;
    let mut hdr_job = hdr_job;
    let out_px = job.request.max_w.saturating_mul(job.request.max_h);
    // 1. The original is decoded before the photo's turn at the GPU, on this lane's
    // thread: other photos render on the GPU meanwhile (the turn used to cover
    // the decode and the encode too, so photos side by side took turns at an idle card).
    if needs_source(&job) {
        // (for the photo's file content, as every render job's decode is: an export never takes a still-held decode of
        // the file as it was before a Reload)
        let src = job.source.load_source()?;
        if let Some(hj) = &mut hdr_job {
            hj.source = crate::media::SourceRef::Loaded(Box::new(src.clone()));
        }
        job.source = crate::media::SourceRef::Loaded(Box::new(src));
        lap("decode", t);
    }
    // 2. The renders (the GPU's part): the SDR rendition, and a gain map's HDR one. A
    // gain map's HDR rendition starts from the SDR render's decoded original and its
    // stages instead of redoing them; the two take one turn at the GPU (the memory the
    // SDR render leaves for the HDR one is never another export's to take meanwhile).
    let one_turn = hdr_job.is_some();
    let renders = || -> Result<(lcc_pipeline::Rendered, Option<DeepImage>, Option<String>), String> {
        // (with two cards the wait is inside the render, after its plan: counted as "render")
        lap("waiting for the GPU", t);
        // (cancelled while it waited for its turn: give the turn back at once)
        check()?;
        let _mark = TurnMark::enter();
        let stages = hdr_job.as_ref().map(|_| std::sync::Arc::new(lcc_pipeline::StageCache::default()));
        if let Some(st) = &stages {
            job.stages = Some(st.clone());
        }
        let mut result = job.run();
        lap("render", t);
        let loaded = result.loaded.take();
        let r = result.rendered?;
        let gpu_fallback = result.gpu_fallback;
        let hdr = match hdr_job {
            Some(mut hj) => {
                check()?;
                if let Some(src) = loaded {
                    hj.source = crate::media::SourceRef::Loaded(Box::new(src));
                }
                if let Some(st) = stages {
                    hj.stages = Some(st);
                }
                let hr = hj.run().rendered?;
                lap("HDR render", t);
                Some(hr.deep.ok_or("the HDR render has no float samples")?)
            }
            None => None,
        };
        Ok((r, hdr, gpu_fallback))
    };
    if mix {
        // the GPU and the processor at once: this photo takes the GPU when it is free,
        // else it renders on the processor rather than wait
        match card_turn_now(src_px, out_px) {
            Some(_turn) => renders(),
            None => {
                if lcc_pipeline::profiling() {
                    eprintln!("  export: the GPU is busy: rendering on the processor");
                }
                lcc_gpu::on_cpu(renders)
            }
        }
    } else if gpu && two_cards() {
        // two cards: each render, once planned, waits for whichever has room and would
        // finish it soonest (the plan is the processor's work: a card taken before it sat
        // idle through it). A gain map's two renditions keep the first one's card.
        lcc_gpu::card_after_plan(cards_now, one_turn, renders)
    } else if one_turn {
        lcc_gpu::in_one_turn(src_px, out_px, renders)
    } else {
        renders()
    }
}

/// What an export writes, before it is encoded ([`PreparedExport::preview_until`]): what a preview
/// of the export shows.
#[derive(Clone, Debug, PartialEq)]
pub struct ExportPreview {
    /// The SDR rendition, 8-bit in the options' output space ([`ExportOptions::effective_space`]),
    /// with the output sharpening and the watermark as the file has them. For an HDR file it is
    /// what SDR viewers show (a gain map JPEG's base image; the tone-mapped rendition otherwise).
    pub sdr: Rgba8,
    /// The HDR rendition of an HDR file ([`ExportOptions::hdr_output`]): linear float in the output
    /// space, SDR white = 1, highlights above it, sharpened and watermarked like the file.
    pub hdr: Option<DeepImage>,
    pub space: OutputSpace,
    /// What went wrong without failing the render (skipped plug-in filters and the like).
    pub warnings: Vec<String>,
}

impl ExportPreview {
    /// The preview for a screen: the SDR rendition as sRGB, and the HDR one as linear-light sRGB
    /// (SDR white = 1, highlights above it: what an HDR output takes). With an output space other
    /// than sRGB both are converted with the same matrix the pipeline uses.
    pub fn to_display(&self) -> (Rgba8, Option<(usize, usize, Vec<[f32; 3]>)>) {
        let to_srgb = |space: OutputSpace| lcc_color::RgbSpace::to_space(&space.rgb_space(), &lcc_color::SRGB).to_f32();
        let mut sdr = self.sdr.clone();
        to_srgb8(&mut sdr, self.space);
        let hdr = self.hdr.as_ref().map(|h| {
            let m = to_srgb(h.space);
            let v = match &h.samples {
                DeepSamples::F32(v) => v.clone(),
                // (a 16-bit rendition has no highlights above white: linear light, SDR white = 1)
                DeepSamples::U16(v) => v.iter().map(|&x| h.space.trc().decode(f32::from(x) / 65535.0)).collect::<Vec<f32>>(),
            };
            let v: Vec<[f32; 3]> = v
                .as_chunks::<3>()
                .0
                .iter()
                .map(|c| {
                    [0, 1, 2].map(|i| {
                        let x = (0..3).map(|k| m[i][k] * c[k]).sum::<f32>();
                        if x.is_finite() { x.max(0.0) } else { 0.0 }
                    })
                })
                .collect();
            (h.width, h.height, v)
        });
        (sdr, hdr)
    }
}

/// Take the privacy decisions again for every item of a run that prepared its items before it starts (FX-243): the one
/// call every such path makes as its run begins, with the session as it is then, so a place marked private, a position
/// cleared or a keyword set not to export while the run waited stays out of the files, their names and their warnings
/// ([`PreparedExport::refresh_privacy`]). The paths: the app's export queue, a publish ([`crate::cmd::publish::Plan`]), a
/// web gallery ([`crate::cmd::web::WebJob`]) and a run of several presets ([`crate::run_presets::Prepared`]).
pub fn refresh_privacy_all<'a>(items: impl IntoIterator<Item = &'a mut PreparedExport>, session: &crate::Session) {
    for item in items {
        item.refresh_privacy(session);
    }
}

/// The long edge of the largest render a preview makes ([`prepare_preview`]).
pub const PREVIEW_LONG_EDGE: u32 = 4096;

/// The export of photo `id` for a preview of what it writes ([`PreparedExport::preview_until`]),
/// through the export's own rendering: where the format has no render of its own ([`ExportFormat::Original`],
/// [`ExportFormat::Dng`], a video clip), the photo as developed, as a JPEG would be. A clip's is a still of its poster
/// frame without what a movie doesn't take ([`movie_ignored_note`]), sized as the movie is.
pub fn prepare_preview(session: &mut crate::Session, id: lcc_catalog::PhotoId, o: &ExportOptions) -> Result<PreparedExport, String> {
    prepare_preview_at(session, id, o, PREVIEW_LONG_EDGE)
}

/// [`prepare_preview`] with no render longer than `max_edge` pixels on its long edge: a larger file is previewed at that
/// size, sharpened and watermarked to match.
pub fn prepare_preview_at(
    session: &mut crate::Session,
    id: lcc_catalog::PhotoId,
    o: &ExportOptions,
    max_edge: u32,
) -> Result<PreparedExport, String> {
    let developed;
    let capped;
    // the preview's size over the file's: 1 unless the preview is made smaller than the file (FX-228)
    let mut preview_scale = 1.0f32;
    let movie_still;
    if o.format.is_rendered()
        && let Some(why) = session.catalog.photo(id).and_then(|p| unprobed_clip_refusal(p))
    {
        // (as the export itself refuses it)
        return Err(why);
    }
    let o = if o.format.is_rendered() && session.catalog.photo(id).is_some_and(|p| is_video_clip(p)) {
        movie_still = ExportOptions {
            format: ExportFormat::Jpeg,
            hdr: false,
            color_space: OutputSpace::Srgb,
            watermark: None,
            sharpen: SharpenFor::None,
            resize: o.video_max_side.map(Resize::long_edge),
            ..o.clone()
        };
        &movie_still
    } else {
        o
    };
    let edge = usize::try_from(max_edge).unwrap_or(usize::MAX);
    let too_big =
        if o.format.is_rendered() { session.catalog.photo(id).map(|p| output_size(p, o)).filter(|(w, h)| (*w).max(*h) > edge) } else { None };
    let o = if !o.format.is_rendered() {
        developed = ExportOptions { format: ExportFormat::Jpeg, hdr: false, ..o.clone() };
        &developed
    } else if let Some((w, h)) = too_big {
        // a full-size export of a large photo is previewed at a smaller size (a preview needn't hold a 50 MP float
        // image): with the export's own resize, so its resampling is the same. Its output sharpening and the
        // watermark's smallest size are in the file's pixels, so they are scaled to the preview's (`preview_until`).
        preview_scale = max_edge as f32 / w.max(h) as f32;
        capped = ExportOptions { resize: Some(Resize::long_edge(max_edge)), ..o.clone() };
        &capped
    } else {
        o
    };
    // (a preview writes nothing: it takes no guard over the library's originals, which the UI thread would build for
    // every refresh, FX-231)
    let mut prepared = prepare_as(session, id, o, 1, std::sync::Arc::new(crate::originals::OriginalGuard::default()), false)?;
    prepared.set_preview_scale(preview_scale);
    // a PQ or float HDR file renders in HDR only: its SDR rendition is a render of its own
    if let Work::Render(w) = &mut prepared.work
        && w.opts.hdr_output()
        && w.hdr_job.is_none()
    {
        let (w_, h_) = (w.job.request.max_w, w.job.request.max_h);
        let mut job = session.export_job(id, w_, h_, w.opts.effective_space(), OutputDepth::U8)?;
        job.request.exact_size = true;
        w.sdr_job = Some(job);
    }
    Ok(prepared)
}

/// `img` with its straight alpha `a` (its size) flattened on white.
fn over_white(img: &Rgba8, a: &lcc_raster::Plane) -> Result<Vec<[u8; 4]>, String> {
    if (a.width, a.height) != (img.width, img.height) || a.data.len() != img.data.len() {
        return Err("export: the transparency does not match the rendered image".into());
    }
    Ok(img
        .data
        .iter()
        .zip(&a.data)
        .map(|(p, &av)| {
            let k = if av.is_finite() { av.clamp(0.0, 1.0) } else { 1.0 };
            let v = [0, 1, 2].map(|c| (f32::from(p[c]) * k + 255.0 * (1.0 - k) + 0.5) as u8);
            [v[0], v[1], v[2], 255]
        })
        .collect())
}

/// Give the clips among `items` the batch's cancel flag and progress callback.
pub fn set_video_hooks(items: &mut [PreparedExport], hooks: &crate::export_video::VideoHooks) {
    for i in items {
        if let Work::Video(w) = &mut i.work {
            w.hooks = hooks.clone();
        }
    }
}

impl PreparedExport {
    /// A preview's render size over the file's ([`prepare_preview`]); 1 for an export or a video.
    #[cfg(test)]
    pub(crate) fn preview_scale(&self) -> f32 {
        match &self.work {
            Work::Render(w) => w.preview_scale,
            _ => 1.0,
        }
    }

    /// The file name it will be written under, and everything it will say besides what the run reports.
    #[cfg(test)]
    pub(crate) fn name_and_notes(&self) -> (String, Vec<String>) {
        (self.file_name.clone(), self.metadata_notes.iter().chain(&self.name_notes).chain(&self.notes).cloned().collect())
    }

    /// The metadata a render will write.
    #[cfg(test)]
    pub(crate) fn render_metadata(&self) -> Option<&Metadata> {
        match &self.work {
            Work::Render(r) => r.meta.as_ref(),
            _ => None,
        }
    }

    /// How many originals the guard it checks against protects.
    #[cfg(test)]
    pub(crate) fn guarded_originals(&self) -> usize {
        self.guard.originals_len()
    }

    fn set_preview_scale(&mut self, scale: f32) {
        if let Work::Render(w) = &mut self.work {
            w.preview_scale = scale;
        }
    }

    /// Check what it writes against `guard`, built now, instead of the library as it was when it was prepared: an
    /// export that waited its turn (issue #2965) may write after more photos were catalogued, and must not write
    /// over their originals either.
    pub fn use_guard(&mut self, guard: std::sync::Arc<crate::originals::OriginalGuard>) {
        self.guard = guard;
    }

    /// Take the privacy decisions again from the library as it is now (FX-243): an export that waited its turn
    /// writes what the library says when it starts, not when it was queued. A location marked private, a position
    /// cleared, or a keyword set not to export meanwhile stays out: a render's metadata, and an Original's or DNG's
    /// packet, location removal, cleared position and private places, are made again. A photo no longer in the
    /// library keeps what it was prepared with.
    pub fn refresh_privacy(&mut self, session: &crate::Session) {
        let Some(p) = session.catalog.photo(self.photo) else { return };
        // the name too: a tag may hold what is private now
        let (name_opts, seq) = &*self.named;
        (self.file_name, self.name_notes) = export_name(name_opts, p, &session.catalog, *seq, self.is_video());
        // what is said of the metadata too: a custom selection's notes, a movie's (which name the file as it is now)
        self.metadata_notes = match &self.work {
            Work::Render(r) => custom_notes(p, &session.catalog, &r.opts, &p.file_name),
            Work::File { opts, .. } => custom_notes(p, &session.catalog, opts, &p.file_name),
            Work::Video(_) => movie_notes(name_opts, p, &session.catalog, &self.file_name),
        };
        match &mut self.work {
            Work::Render(r) => r.meta = export_metadata(p, &session.catalog, &r.opts),
            Work::Video(w) => w.file_name = self.file_name.clone(),
            Work::File { packet, remove_location, gps_cleared, private_places, opts, refusal, .. } => {
                *packet = crate::sidecar::export_packet(p, &session.catalog, opts);
                *remove_location = removes_location(p, &session.catalog, opts);
                *gps_cleared = p.meta.gps_removed.is_some();
                *private_places = session.catalog.saved_locations().filter(|l| l.private).cloned().collect();
                *refusal = video_location_refusal(p, &session.catalog, opts);
            }
        }
        if let Some(weight) = self.work.file_weight(p.file_size) {
            self.weight = weight;
        }
    }

    /// The working memory its run holds from the export memory gate.
    #[cfg(test)]
    pub(crate) fn weight(&self) -> usize {
        self.weight
    }

    /// Whether this item and `other` check what they write against the same snapshot of the library's originals.
    #[cfg(test)]
    pub(crate) fn shares_guard(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.guard, &other.guard)
    }

    /// Decode the source of each rendered export in `items` (one photo's exports with different
    /// options, [`crate::run_presets`]) once per source level and hand that decode to every render
    /// of the items that reads the same pixels: several presets then cost one decode of the photo,
    /// not one each. A source that fails to decode is left alone (each export reports the error
    /// itself); stops with [`CANCELLED`] once `stop()` says so. Returns how many decodes it made.
    ///
    /// Each decode holds its export's working memory from [`crate::memory::export_gate`] and runs under the panic
    /// guard, as the export itself does ([`run_gated`]): a decoder that panics leaves that source undecoded, so
    /// each export of the photo that reads it fails with the panic as its own error, and the run goes on (FX-220).
    pub fn share_decodes(items: &mut [PreparedExport], stop: &dyn Fn() -> bool) -> Result<usize, String> {
        use crate::media::{DecodedSource, SourceLevel, SourceRef};
        let mut done: Vec<(SourceLevel, Option<lcc_preview::Hash128>, Option<DecodedSource>)> = Vec::new();
        let mut decodes = 0;
        for it in items.iter_mut() {
            let Work::Render(w) = &mut it.work else { continue };
            let (weight, what) = (it.weight, format!("decoding {}", it.file_name));
            let RenderWork { job, hdr_job, .. } = &mut **w;
            for job in std::iter::once(job).chain(hdr_job.as_mut()) {
                if matches!(job.source, SourceRef::Loaded(_)) {
                    continue;
                }
                let shared = match done.iter().find(|(l, k, _)| *l == job.level && *k == job.source_key()) {
                    Some((_, _, d)) => d.clone(),
                    None => {
                        if stop() {
                            return Err(CANCELLED.to_string());
                        }
                        // (a cancel ends the wait for memory too)
                        let Some(held) = crate::memory::export_gate().acquire_until(weight, stop) else {
                            return Err(CANCELLED.to_string());
                        };
                        let d = crate::guard::catch(&what, || job.source.load_source()).and_then(|r| r).ok();
                        drop(held);
                        decodes += usize::from(d.is_some());
                        done.push((job.level, job.source_key(), d.clone()));
                        d
                    }
                };
                if let Some(d) = shared {
                    job.source = SourceRef::Loaded(Box::new(d));
                }
            }
        }
        Ok(decodes)
    }

    /// Whether this item is a video clip exported as a movie.
    pub fn is_video(&self) -> bool {
        matches!(self.work, Work::Video(_))
    }

    pub fn run(self) -> Result<Exported, String> {
        self.run_until(&|| false)
    }

    /// [`Self::run`], giving up ([`CANCELLED`]) between its steps (decode, renders, encode) once
    /// `stop()` says so: a cancelled export stops within a step, not after the photo.
    pub fn run_until(mut self, stop: &dyn Fn() -> bool) -> Result<Exported, String> {
        let notes = std::mem::take(&mut self.notes);
        let metadata_notes = std::mem::take(&mut self.metadata_notes);
        let name_notes = std::mem::take(&mut self.name_notes);
        let mut done = self.run_named(stop)?;
        done.warnings.extend(metadata_notes);
        done.warnings.extend(name_notes);
        done.warnings.extend(notes);
        Ok(done)
    }

    fn run_named(self, stop: &dyn Fn() -> bool) -> Result<Exported, String> {
        let check = || if stop() { Err(CANCELLED.to_string()) } else { Ok(()) };
        let file_name = self.file_name;
        let mix = self.mix;
        let gpu = self.gpu;
        match self.work {
            Work::Video(w) => {
                let out = crate::export_video::run(*w)?;
                let len = std::fs::metadata(&out.file.0)
                    .map_err(|e| {
                        crate::said::message(
                            lcc_brand::msgid("{name}: the movie that was written can't be read ({error})"),
                            &[("name", &file_name), ("error", &e)],
                        )
                    })?
                    .len();
                Ok(Exported {
                    file_name,
                    body: ExportedBody::Movie { file: out.file, len },
                    width: out.width,
                    height: out.height,
                    sidecars: Vec::new(),
                    gpu_fallback: None,
                    limit_quality: None,
                    warnings: out.warnings,
                })
            }
            Work::Render(w) => {
                let RenderWork { job, hdr_job, meta, opts, src_px, sdr_job: _, preview_scale: _ } = *w;
                let mut t = lap_clock();
                check()?;
                let (r, hdr, gpu_fallback) = render_pair(job, hdr_job, src_px, mix, gpu, &check, &mut t)?;
                // 3. The encode, on this lane's thread after its turn (the next photo renders meanwhile)
                check()?;
                // a JPEG holds one Exif and one XMP segment: text too long for them is left out and named, not a
                // failed export (FX-215); a gain map JPEG's packet also takes its container description
                let xmp_reserve = if hdr.is_some() { lcc_codecs::gainmap::XMP_RESERVE } else { 0 };
                let (meta, too_long) = crate::export_jpeg_meta::fit_for_export(meta, &opts, xmp_reserve, &file_name);
                // (the encode takes the render's pixels: they are not held beside its own copies)
                let (width, height) = (r.image.width, r.image.height);
                let lcc_pipeline::Rendered { image, deep, alpha, mut warnings, .. } = r;
                let (bytes, limit_quality) = match &hdr {
                    Some(hdr) => encode_gain_map_file(Cow::Owned(image), hdr, &opts, meta.as_ref(), &check)?,
                    None => encode_rendered_with_quality(Cow::Owned(image), deep.as_ref(), alpha.as_ref(), &opts, meta.as_ref(), &check)?,
                };
                lap("encode", &mut t);
                warnings.extend(too_long);
                warnings.extend(metadata_left_out(&opts, meta.as_ref(), &file_name));
                Ok(Exported {
                    file_name,
                    body: ExportedBody::Bytes(bytes),
                    width,
                    height,
                    sidecars: Vec::new(),
                    gpu_fallback,
                    limit_quality,
                    warnings,
                })
            }

            Work::File {
                path,
                read,
                packet,
                dng,
                quality,
                lossy_edge,
                label,
                size,
                remove_location,
                gps_cleared,
                private_places,
                camera,
                refusal,
                opts,
                process,
                ..
            } => {
                if let Some(why) = refusal {
                    return Err(why);
                }
                let reasons = location_reasons(remove_location, gps_cleared, &private_places);
                let location_checked = !reasons.is_empty();
                if copies_original(&path, read.is_some(), dng.is_some(), location_checked) {
                    // copied file to file when written: a long movie is never held in memory, and nothing reads it here
                    let len = std::fs::metadata(&path).map_err(|e| format!("{path}: {e}"))?.len();
                    return Ok(Exported {
                        file_name,
                        body: ExportedBody::Copy { src: path, len },
                        width: size.0,
                        height: size.1,
                        sidecars: vec![("xmp", packet.into_bytes())],
                        gpu_fallback: None,
                        limit_quality: None,
                        warnings: Vec::new(),
                    });
                }
                let bytes = match &read {
                    Some(r) => r(&path)?,
                    None => read_source_file(&path, &check)?,
                };
                // (each step below can take seconds on a large file: a cancel is seen between them, FX-219)
                check()?;
                let Some(dng) = dng else {
                    // the file is copied byte for byte: refuse rather than leak a location it embeds.
                    // What decides is the file's own location, not the library's (FX-140): the
                    // library's may have been moved out of a private place, or cleared.
                    // DNG only for what the DNG export below takes
                    let instead = || {
                        let formats =
                            if lcc_raw::probe(&bytes).is_some() { lcc_brand::msgid("JPEG, TIFF or DNG") } else { lcc_brand::msgid("JPEG or TIFF") };
                        crate::said::message(formats, &[])
                    };
                    // The file refused for any location it holds (fail closed: a PSD whose metadata can't be read
                    // might hide one); `in_private_place`: it is refused whatever else it holds.
                    let refuse_any_location = |in_private_place: bool| -> Result<(), String> {
                        let metadata = lcc_meta::try_extract(&bytes).map_err(|e| {
                            crate::said::message(
                                lcc_brand::msgid("{name}: can't verify location metadata in this original file: {why}"),
                                &[("name", &label), ("why", &e)],
                            )
                        })?;
                        check()?;
                        let embeds_xmp_location = original_embeds_xmp_location(&bytes, &label, lcc_meta::is_location_property)?;
                        check()?;
                        if in_private_place || metadata.has_location() || embeds_xmp_location || lcc_meta::embeds_location(&bytes) {
                            return Err(crate::said::message(
                                lcc_brand::msgid(
                                    "{name}: can't remove the location from this original file: it contains GPS or place names, or its location metadata could not be fully checked; export as {format} instead",
                                ),
                                &[("name", &label), ("format", &instead())],
                            ));
                        }
                        Ok(())
                    };
                    // each reason the file was read for is checked here: the list is `location_reasons`'s, and the
                    // match has no arm left out
                    for reason in &reasons {
                        match reason {
                            LocationReason::Removed => refuse_any_location(false)?,
                            // (Remove Location refuses any location, a private place's included)
                            LocationReason::PrivatePlaces if reasons.contains(&LocationReason::Removed) => {}
                            LocationReason::PrivatePlaces => {
                                // (every position the file states, in any packet or item: one that can't be read as
                                // coordinates could be inside a private place)
                                let in_private_place = lcc_meta::stated_positions(&bytes)
                                    .map_err(|e| {
                                        crate::said::message(lcc_brand::msgid("{name}: can't verify that this original file's position is outside your private places: {error}; export as {format} instead"), &[("name", &label), ("error", &e), ("format", &instead())])
                                    })?
                                    .iter()
                                    .any(|g| private_places.iter().any(|l| l.contains(lcc_geo::LatLon::new(g.latitude, g.longitude))));
                                check()?;
                                if in_private_place {
                                    refuse_any_location(true)?;
                                }
                            }
                            LocationReason::Cleared => {
                                // the position was cleared in the library: the copy must not bring it back
                                let metadata = lcc_meta::try_extract(&bytes).map_err(|e| {
                                    crate::said::message(
                                        lcc_brand::msgid("{name}: can't verify location metadata in this original file: {why}"),
                                        &[("name", &label), ("why", &e)],
                                    )
                                })?;
                                check()?;
                                // (the last one reads the positions inside the IPTC Extension's location structures, as the
                                // private-places check does; after the other so that its errors say what is wrong with the file)
                                if metadata.gps.is_some()
                                    || original_embeds_xmp_location(&bytes, &label, lcc_meta::is_gps_property)?
                                    || !lcc_meta::stated_positions(&bytes)
                                        .map_err(|e| {
                                            crate::said::message(lcc_brand::msgid("{name}: can't verify that this original file holds no GPS position: {error}; export as {format} instead"), &[("name", &label), ("error", &e), ("format", &instead())])
                                        })?
                                        .is_empty()
                                {
                                    return Err(crate::said::message(lcc_brand::msgid("{name}: its GPS position was cleared in the library, but this original file still holds one; export as {format} instead"), &[("name", &label), ("format", &instead())]));
                                }
                            }
                        }
                        check()?;
                    }
                    return Ok(Exported {
                        file_name,
                        body: ExportedBody::Bytes(bytes),
                        width: size.0,
                        height: size.1,
                        sidecars: vec![("xmp", packet.into_bytes())],
                        gpu_fallback: None,
                        limit_quality: None,
                        warnings: Vec::new(),
                    });
                };
                if lcc_raw::probe(&bytes).is_none() {
                    return Err(crate::said::message(lcc_brand::msgid("{name}: DNG export needs a raw photo"), &[("name", &label)]));
                }
                // read by the camera's chosen decoder, as every other raw read is, so the DNG holds the mosaic the photo shows (FX-194)
                check()?;
                let mut raw = crate::files::decode_raw_at(&bytes, process).map_err(|e| format!("{label}: {e}"))?;
                check()?;
                // the colour the photo renders with: its chosen .dcp or calibration look, else the starting colour
                crate::colour_export::with_photo_colour_at(&mut raw, &bytes, &camera, process);
                drop(bytes);
                check()?;
                let compression = match dng {
                    DngCompression::Lossless => lcc_raw::DngCompression::Lj92 { tile: 256 },
                    DngCompression::Deflate => lcc_raw::DngCompression::Deflate { tile: 256, half: false },
                    DngCompression::Uncompressed => lcc_raw::DngCompression::Uncompressed,
                    DngCompression::Lossy => lcc_raw::DngCompression::LossyJpeg { tile: 256, quality: quality.clamp(1, 100), long_edge: lossy_edge },
                };
                // the raw's own geometry is written as it is, so the look (a gain table map included) goes with it whole:
                // `write_dng` takes it through `for_picture(ActiveArea)`; the lossy compression frames its own picture
                // (every compression but the lossy one refuses a raw whose opcode lists were not read whole)
                // a choice without the camera: no make and model (the UniqueCameraModel always, which the colour depends on)
                let mut unique_camera_model = None;
                if !opts.writes_camera() {
                    let (make, model) = (raw.metadata.make.take().unwrap_or_default(), raw.metadata.model.take().unwrap_or_default());
                    let name = lcc_raw::dngwrite::unique_camera_model(make.trim(), model.trim());
                    unique_camera_model = Some(if name.trim().is_empty() { NEUTRAL_CAMERA_MODEL.to_string() } else { name });
                }
                // a custom selection: no packet when nothing is left, the app's name only with the software group
                let custom = opts.metadata == MetadataPolicy::Custom;
                let o = lcc_raw::DngWriteOptions {
                    xmp: (!custom || !packet.is_empty()).then_some(packet),
                    compression,
                    unique_camera_model,
                    ..Default::default()
                };
                let dng = match opts.names_the_app() {
                    true => lcc_raw::write_dng(&raw, &o),
                    false => lcc_raw::write_dng_anonymous(&raw, &o),
                }
                .map_err(|e| format!("{label}: {e}"))?;
                // a lossy DNG is developed, cropped and scaled as it is written: its size is the file's own
                let (width, height) = match compression {
                    lcc_raw::DngCompression::LossyJpeg { .. } => {
                        let written = lcc_raw::probe_info(&dng).map_err(|e| {
                            crate::said::message(
                                lcc_brand::msgid("{name}: the DNG that was made can't be read back: {error}"),
                                &[("name", &label), ("error", &e)],
                            )
                        })?;
                        (written.width, written.height)
                    }
                    _ => (raw.width, raw.height),
                };
                Ok(Exported {
                    file_name,
                    body: ExportedBody::Bytes(dng),
                    width,
                    height,
                    sidecars: Vec::new(),
                    gpu_fallback: None,
                    limit_quality: None,
                    warnings: Vec::new(),
                })
            }
        }
    }

    /// [`Self::preview_until`] without an HDR file's HDR rendition (a preview that shows its SDR
    /// rendition alone: half the rendering).
    pub fn keep_hdr(mut self, want: bool) -> Self {
        self.want_hdr = want;
        self
    }

    /// Render on the processor, whatever the export would use ([`FullPreview::OnProcessor`]).
    pub fn on_processor(mut self) -> Self {
        self.gpu = false;
        self
    }

    /// [`Self::preview_until`] on the device the file itself is rendered on: the GPU, or the processor when the GPU is
    /// turned off for exports ([`set_export_gpu`]), taking turns behind the window's own renders as an export does.
    pub fn preview_as_exported_until(self, stop: &dyn Fn() -> bool) -> Result<ExportPreview, String> {
        let gpu = self.gpu;
        let render = || lcc_gpu::as_batch(|| self.preview_until(stop));
        if gpu { render() } else { lcc_gpu::on_cpu(render) }
    }

    /// The export's picture without encoding it ([`ExportPreview`]), giving up once `stop()` says
    /// so. An export that copies a file or writes a movie has none: an error saying so.
    pub fn preview_until(self, stop: &dyn Fn() -> bool) -> Result<ExportPreview, String> {
        let check = || if stop() { Err(CANCELLED.to_string()) } else { Ok(()) };
        let RenderWork { job, hdr_job, sdr_job, opts, src_px, preview_scale, .. } = match self.work {
            Work::Render(w) => *w,
            _ => return Err("this export copies its file unchanged or writes a movie: there is no picture to preview".into()),
        };
        let mut t = lap_clock();
        let hdr_job = hdr_job.filter(|_| self.want_hdr);
        let (r, hdr, _) = render_pair(job, hdr_job, src_px, self.mix, self.gpu, &check, &mut t)?;
        // a PQ or float file's render is its HDR one: its SDR rendition is a render of its own
        let sdr = match sdr_job {
            Some(sj) => {
                check()?;
                sj.run().rendered?.image
            }
            None => r.image,
        };
        // (transparent areas are shown on white, as the file has them when it is HDR)
        let sdr = match r.alpha {
            Some(ref a) => lcc_raster::Rgba8 { width: sdr.width, height: sdr.height, data: over_white(&sdr, a)? },
            None => sdr,
        };
        let sdr = finish_8bit_at(Cow::Owned(sdr), &opts, preview_scale).into_owned();
        let hdr = match hdr.filter(|_| opts.hdr_output()) {
            Some(h) => Some(h),
            None if opts.hdr_output() && opts.effective_depth() == OutputDepth::F32Hdr => r.deep,
            None => None,
        };
        let hdr = hdr.map(|h| finish_deep_over_at(&h, None, &opts, preview_scale).into_owned());
        Ok(ExportPreview { space: opts.effective_space(), sdr, hdr, warnings: r.warnings })
    }
}

/// How an exported DNG stores its raw data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum DngCompression {
    /// Lossless JPEG (the usual DNG compression).
    #[default]
    Lossless,
    /// Deflate (zip) tiles with prediction.
    Deflate,
    Uncompressed,
    /// Lossy DNG: demosaiced linear data as JPEG tiles at the export quality, scaled to the resize
    /// setting when there is one (Lightroom's "Use Lossy Compression").
    Lossy,
}

/// The destination of a batch: a folder (with `ExportOptions::subfolder` and the conflict policy
/// applied to each file together with its sidecars; with [`DestinationMode::SameAsOriginal`] each
/// photo's own folder instead of `dir`), or one explicit file path (single photo). Both apply the
/// conflict policy to the file and its sidecars; Unique may change the requested basename. A
/// catalogued original (or its sidecar) is never written over: see [`crate::originals`].
#[derive(Clone, Debug, Default)]
pub struct Destination {
    pub dir: String,
    pub exact: Option<String>,
    /// How to write a file that must not replace one: [`write_file_new`] for a folder on disk
    /// ([`Destination::on_disk`]). Unique and Skip write through it, so a file that appears
    /// during the export (another export into the folder, a sync client) is never replaced.
    /// `None` for a sink with no folder of its own (the browser's downloads, measurements):
    /// the batch's own writer then writes what an export holds in memory. A movie and a large
    /// Original ([`ExportedBody`]) don't go through it: they are moved or copied to their path on disk.
    pub write_new: Option<NewFileWrite>,
    /// Missing originals this export writes again on purpose: Edit In restoring its own `-Edit` copy whose file is
    /// gone, which the import then relinks. The originals guard lets exactly these paths through (FX-185 refuses any
    /// other missing original's path). Empty for every other export.
    pub restores: Vec<String>,
    /// With `exact` under Overwrite: a file name whose sidecar is another file's ([`another_files_sidecar`]) is
    /// refused, naming that file, where a batch takes the next number. For a caller whose one file name is the
    /// whole request (the CLI's `render ... -o OUT`): writing `OUT-2` and saying nothing would be a different file.
    pub exact_refuses_another_files_sidecar: bool,
}

/// Writes a new file ([`write_file_new`]): `Ok(false)` when the name is taken.
pub type NewFileWrite = fn(&str, &[u8]) -> Result<bool, String>;

impl Destination {
    /// A destination on this computer's disk: folder `dir`, or the file `exact`, with
    /// [`write_file_new`] for the files that must be new.
    pub fn on_disk(dir: String, exact: Option<String>) -> Self {
        Destination { dir, exact, write_new: Some(write_file_new), restores: Vec::new(), exact_refuses_another_files_sidecar: false }
    }
}

/// What happens after an export has written its files (Lightroom's Post-Processing): nothing, or
/// adding them to Apple Photos ([`ExportOptions::add_to_photos`]). Made by
/// [`crate::Session::after_export`] before the export starts, so an export asking for something
/// this session can't do fails before writing anything; for Photos it holds the import slot
/// (a [`crate::apple_photos::Reservation`]) until the files are handed over, and frees it when
/// dropped unused (the export failed or never ran). `Send`: a background export takes it to its
/// worker.
#[derive(Default)]
pub struct AfterExport {
    #[cfg(not(target_arch = "wasm32"))]
    apple_photos: Option<crate::apple_photos::Reservation>,
}

impl AfterExport {
    /// Add the files to Apple Photos with `runner`, into `album` when it isn't blank, reserving
    /// the import slot of `imports` now. (Front ends get this from
    /// [`crate::Session::after_export`], which checks the platform first.)
    #[cfg(not(target_arch = "wasm32"))]
    pub fn apple_photos(runner: crate::apple_photos::Runner, album: &str, imports: &crate::apple_photos::Imports) -> Result<Self, String> {
        Ok(Self { apple_photos: Some(imports.reserve(runner, album)?) })
    }

    /// Nothing to do.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn is_none(&self) -> bool {
        self.apple_photos.is_none()
    }

    /// Nothing to do.
    #[cfg(target_arch = "wasm32")]
    pub fn is_none(&self) -> bool {
        true
    }

    /// Do it now for an export's per-photo results ([`run_batch`]'s: only the files written
    /// count), waiting for Photos: for a worker thread (the app's background export) or a caller
    /// without a window (MCP, lcc-cli). `None` when there was nothing to do, else the
    /// outcome to report as the export's `applePhotos`: the finished job (`{job, running: false,
    /// requested, album}` with `{imported, ids, warning?}`, `{error}`, or `{skipped}` when the
    /// export was cancelled or wrote nothing). Never fails the export: its files are written
    /// either way.
    pub fn run(self, files: &[serde_json::Value], cancelled: bool) -> Option<serde_json::Value> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(r) = self.apple_photos {
            return Some(r.run(files, cancelled));
        }
        let _ = (files, cancelled);
        None
    }

    /// Like [`AfterExport::run`], without waiting: Photos works on a worker thread and the
    /// outcome is the running job (`{job, running: true, requested, album}`; its result comes
    /// from `export.photosImports`, and the desktop app announces it). For a caller on the UI
    /// thread, which must not wait minutes for Photos.
    pub fn start(self, files: &[serde_json::Value]) -> Option<serde_json::Value> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(r) = self.apple_photos {
            return Some(r.start(files));
        }
        let _ = files;
        None
    }

    /// [`AfterExport::start`] where the session answers on a UI thread
    /// ([`crate::Session::apple_photos_background`]), else [`AfterExport::run`].
    pub fn finish(self, s: &crate::Session, files: &[serde_json::Value]) -> Option<serde_json::Value> {
        #[cfg(not(target_arch = "wasm32"))]
        if s.apple_photos_background {
            return self.start(files);
        }
        let _ = s;
        self.run(files, false)
    }
}

impl crate::Session {
    /// What an export with `o` does after writing its files; an error, before anything is written,
    /// when it asks for Apple Photos and this platform or session has no way to reach it, or
    /// another import is reserved or running. For Photos the import slot is reserved from now on.
    pub fn after_export(&self, o: &ExportOptions) -> Result<AfterExport, String> {
        if !o.add_to_photos {
            return Ok(AfterExport::default());
        }
        if let Some(why) = apple_photos_unsupported() {
            return Err(why.into());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let runner = self.apple_photos.clone().ok_or_else(|| crate::apple_photos::unavailable().to_string())?;
            let mut after = AfterExport::apple_photos(runner, &o.photos_album, &self.apple_photos_imports)?;
            after.apple_photos = after.apple_photos.map(|r| r.shown_in(self.activity.clone()));
            Ok(after)
        }
        #[cfg(target_arch = "wasm32")]
        Err(lcc_brand::msgid("Apple Photos is only available on macOS").into())
    }
}

/// Export `ids` in order ([`prepare_batch`] + [`run_batch`]), stopping at the first error. The error drops the
/// results of the photos written before it: a caller that reports what was written uses [`export_batch_outcome`].
pub fn export_batch(
    session: &mut crate::Session,
    ids: &[lcc_catalog::PhotoId],
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
) -> Result<Vec<serde_json::Value>, String> {
    export_batch_outcome(session, ids, o, to, write, exists)?.into_result()
}

/// [`export_batch`], telling what it did however it ended: the results of the photos it got to and, when it
/// stopped at a failed photo, [`BatchStop::Failed`] (FX-187). `Err` only when the batch couldn't be set up, before
/// anything was written.
pub fn export_batch_outcome(
    session: &mut crate::Session,
    ids: &[lcc_catalog::PhotoId],
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
) -> Result<BatchOutcome, String> {
    let items = prepare_batch(session, ids, o)?;
    Ok(run_batch_outcome(items, o, to, write, exists, true, &mut |_, _| true))
}

/// Why an export batch ended before its last photo ([`BatchOutcome::stopped`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BatchStop {
    /// Cancelled (`progress` said stop, or the cancel flag was set): the photos it hadn't got to were not exported.
    Cancelled,
    /// A photo failed in a batch that stops at the first failure (`stop_on_error`): its error, which its
    /// `{photo, file, error}` entry holds too; the photos after it were not exported.
    Failed(String),
}

impl BatchStop {
    /// Its name in an export's JSON result (`stopped`): `cancelled` or `failed`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::Failed(_) => "failed",
        }
    }
}

/// What an export batch did, however it ended: one result per photo it got to, in batch order (as [`run_batch`]
/// describes them; the files they name are on disk whether or not the batch ran to the end), and why it ended
/// early, if it did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BatchOutcome {
    pub files: Vec<serde_json::Value>,
    pub stopped: Option<BatchStop>,
}

impl BatchOutcome {
    /// The results as a `Result`: the error that stopped the batch at a failed photo (the results before it are
    /// dropped), else the results (a cancelled batch: the ones until then).
    pub fn into_result(self) -> Result<Vec<serde_json::Value>, String> {
        match self.stopped {
            Some(BatchStop::Failed(e)) => Err(e),
            Some(BatchStop::Cancelled) | None => Ok(self.files),
        }
    }

    /// Whether the batch wrote any photo's file.
    pub fn wrote_any(&self) -> bool {
        self.files.iter().any(|f| FileOutcome::written_path(f).is_some())
    }
}

/// What one entry of an export's per-photo results (`files`) says happened to its photo: the one
/// reading of an entry that every consumer matches on (the library's Exported date, Export with
/// Several Presets' count, Apple Photos, plug-in export hooks, Render DNG, Email Photo, the
/// desktop's summary). An entry with an `error` failed, whatever else it holds (a file it names may
/// be incomplete); otherwise one with `skipped` was skipped (a file already had its name); otherwise
/// one with a `path` text was written. `photo` is absent from results that aren't one photo's (a
/// contact sheet, a timelapse).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileOutcome<'a> {
    Written {
        photo: Option<lcc_catalog::PhotoId>,
        path: &'a str,
    },
    Failed {
        photo: Option<lcc_catalog::PhotoId>,
        error: &'a str,
    },
    Skipped {
        photo: Option<lcc_catalog::PhotoId>,
        path: &'a str,
    },
    /// None of these: not an export result.
    Unknown,
}

impl<'a> FileOutcome<'a> {
    pub fn of(entry: &'a serde_json::Value) -> Self {
        use serde_json::Value;
        let photo = entry.get("photo").and_then(Value::as_u64).map(lcc_catalog::PhotoId);
        if let Some(error) = entry.get("error").filter(|e| !e.is_null()) {
            return Self::Failed { photo, error: error.as_str().unwrap_or_default() };
        }
        if let Some(path) = entry.get("skipped").and_then(Value::as_str) {
            return Self::Skipped { photo, path };
        }
        match entry.get("path").and_then(Value::as_str) {
            Some(path) => Self::Written { photo, path },
            None => Self::Unknown,
        }
    }

    /// The file `entry` says was written, if it was.
    pub fn written_path(entry: &'a serde_json::Value) -> Option<&'a str> {
        match Self::of(entry) {
            Self::Written { path, .. } => Some(path),
            _ => None,
        }
    }
}

/// Record that the photos `files` (the per-photo results of an export batch) wrote a file were exported now
/// ([`lcc_catalog::Photo::exported`]; saved with the library, not an undo step). Failures, skipped files and results that
/// name no photo (a contact sheet, a timelapse) leave their photos alone. Returns how many photos were marked.
pub fn mark_exported(session: &mut crate::Session, files: &[serde_json::Value]) -> usize {
    let now = (session.clock)();
    let mut marked = 0;
    for f in files {
        let FileOutcome::Written { photo: Some(id), .. } = FileOutcome::of(f) else { continue };
        if session.catalog.photo(id).is_none() {
            continue;
        }
        if session.apply_system(lcc_catalog::Op::SetExported { id, exported: Some(now.clone()) }).is_ok() {
            marked += 1;
        }
    }
    marked
}

/// [`export_batch`] with `lanes` photos side by side, on the GPU or not, the files thrown away
/// (a benchmark: [`crate::machine_test`]). Changes nothing process-wide. Only renders are exported: their files are
/// bytes, which the discarding sink drops; a movie or a copied Original would be written to disk past it.
pub(crate) fn export_batch_tuned(
    session: &mut crate::Session,
    ids: &[lcc_catalog::PhotoId],
    o: &ExportOptions,
    lanes: usize,
    gpu: bool,
    mix: bool,
) -> Result<Vec<serde_json::Value>, String> {
    let mut items = prepare_batch(session, ids, o)?;
    items.retain(|it| matches!(it.work, Work::Render(_)));
    for it in &mut items {
        it.gpu = gpu;
        it.mix = gpu && mix;
    }
    let lanes = lanes.clamp(1, MAX_EXPORT_LANES).min(items.len().max(1));
    let to = Destination::default();
    let mut sink = |_: &str, _: &[u8]| Ok(());
    run_batch_with(items, &mut Placer::new(o, &to, &mut sink, &|_| false, true), &mut |_, _| true, lanes, None).into_result()
}

/// Write an exported or rendered file on disk: its folder is created if needed, and the file is
/// replaced atomically ([`lcc_catalog::safe_file::write_atomic_nosync`]: a temp file
/// renamed into place), so a failure part-way leaves any previous file intact and no truncated
/// one. Not synced to disk (issue #134): an export can always be made again from the original.
/// The native writer behind exports, renders and screenshots (app, CLI, MCP). It writes the path it is given and asks
/// nothing about it: an export's files go through the Placer or [`Exported::save`], which refuse a catalogued original
/// and name the sidecars (FX-216).
pub fn write_file(path: &str, bytes: &[u8]) -> Result<(), String> {
    write_with(path, bytes, false)
}

/// [`write_file`], synced to disk: for a written file that becomes a library photo (Edit a Copy)
/// and so can't simply be exported again once the catalog points at it.
pub fn write_file_durable(path: &str, bytes: &[u8]) -> Result<(), String> {
    write_with(path, bytes, true)
}

/// [`write_file_new`], synced to disk and read back ([`lcc_catalog::safe_file::write_new`]): for a new file that becomes
/// a library photo (Render to DNG, Edit a Copy).
pub fn write_file_new_durable(path: &str, bytes: &[u8]) -> Result<bool, String> {
    write_new_with(path, bytes, lcc_catalog::safe_file::write_new)
}

/// [`write_file`] for a file that must be new (Unique and Skip): never replaces a file, also not
/// one that appeared after the caller looked ([`lcc_catalog::safe_file::write_new_nosync`]: a
/// temp file given the name only while it is free). `Ok(false)` when the name is taken; the file
/// there is left as it is.
pub fn write_file_new(path: &str, bytes: &[u8]) -> Result<bool, String> {
    write_new_with(path, bytes, lcc_catalog::safe_file::write_new_nosync)
}

fn write_new_with(path: &str, bytes: &[u8], write: fn(&std::path::Path, &[u8]) -> std::io::Result<()>) -> Result<bool, String> {
    let p = std::path::Path::new(path);
    ensure_parent(p)?;
    match write(p, bytes) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

fn write_with(path: &str, bytes: &[u8], durable: bool) -> Result<(), String> {
    use lcc_catalog::safe_file::{write_atomic, write_atomic_nosync};
    let p = std::path::Path::new(path);
    ensure_parent(p)?;
    if durable { write_atomic(p, bytes) } else { write_atomic_nosync(p, bytes) }.map_err(|e| format!("{path}: {e}"))
}

/// The sidecar among `files` (an export's main file first) that another file owns: it is there beside another file of
/// its stem (another program's `IMG_1.NEF` and its `IMG_1.xmp`), whether or not the exported main file's own name is
/// taken (a camera's `IMG_1.JPG` beside the `IMG_1.NEF` and the `IMG_1.xmp` that is the raw's). An earlier export of
/// this one would not have left it beside another file of that stem, so replacing files never replaces it (FX-183). A
/// sidecar with no other file of its stem beside it is replaced, as asked (issue #93), also when the main file is
/// there: it is the main file's own.
pub(crate) fn another_files_sidecar<'a>(files: &'a [String], exists: &dyn Fn(&str) -> bool) -> Option<&'a String> {
    let (main, sidecars) = files.split_first()?;
    sidecars.iter().find(|p| exists(p)).filter(|_| another_file_of_its_stem(main))
}

/// The refusal for the file name `path` whose sidecar `theirs` belongs to another file: the one text of every caller that
/// refuses rather than numbers ([`Exported::save`], a [`Destination`] with `exact_refuses_another_files_sidecar`).
fn another_files_sidecar_refusal(path: &str, theirs: &str) -> String {
    crate::said::message(
        lcc_brand::msgid(
            "{path}: not written: {theirs} belongs to another file of that name in the folder and would be replaced; choose another file name",
        ),
        &[("path", &path), ("theirs", &theirs)],
    )
}

/// Whether the folder of the exported file `main` holds another file of its stem (compared as the volume compares names,
/// [`crate::sidecar_owner::fold`]; the rule the rename planner asks too, [`crate::sidecar_owner::stem_user_beside`]):
/// `IMG_1.NEF` beside `IMG_1.jpg`. A folder that can't be listed (not a local one) answers no.
fn another_file_of_its_stem(main: &str) -> bool {
    let (folder, _, _) = split_file_name(main);
    let Some(names) = crate::sidecar_owner::list(std::path::Path::new(if folder.is_empty() { "." } else { folder })) else { return false };
    crate::sidecar_owner::stem_user_beside(&main[folder.len()..], &names).is_some()
}

/// The path of the sidecar with extension `ext` of the exported file `main`.
fn sidecar_path(main: &str, ext: &str) -> String {
    let (folder, stem, _) = split_file_name(main);
    format!("{folder}{stem}.{ext}")
}

/// `path` as folder (with its trailing separator), stem and extension. Both `/` and `\` separate
/// folders, so a file and its sidecars get the same stem on every platform; a leading dot (a
/// hidden file's) starts no extension (upstream #1415).
pub(crate) fn split_file_name(path: &str) -> (&str, &str, Option<&str>) {
    let (folder, name) = path.split_at(path.rfind(['/', '\\']).map_or(0, |i| i + 1));
    let (stem, ext) = lcc_catalog::safe_file::split_extension(name);
    (folder, stem, ext)
}

#[cfg(test)]
pub(crate) fn sidecar_path_for_tests(main: &str, ext: &str) -> String {
    sidecar_path(main, ext)
}

#[cfg(test)]
pub(crate) fn split_file_name_for_tests(path: &str) -> (String, String, Option<String>) {
    let (a, b, c) = split_file_name(path);
    (a.to_string(), b.to_string(), c.map(str::to_string))
}

/// Why an explicitly requested export path can't be used, whatever the conflict policy: it names
/// a folder, or a catalogued original. (Its sidecars only collide, so they follow the policy.)
fn exact_target_refusal(requested: &str, guard: &crate::originals::OriginalGuard) -> Result<(), String> {
    if requested.ends_with(['/', '\\']) || std::path::Path::new(requested).is_dir() {
        return Err(format!("{requested}: is a folder; give the file's own name (or `dir` for a folder export)"));
    }
    guard.check(std::path::Path::new(requested))
}

/// Run prepared exports in order: pick each one's path, and hand the bytes (and sidecars) to
/// `write`. `exists` tells whether a path is taken. The conflict policy applies to a file and its
/// sidecars as one: with Unique both get the same free name, with Skip the photo is skipped when
/// either is taken by a file from before the export (a name the batch itself wrote is numbered, as
/// under Overwrite). A path that is a catalogued original (or its sidecar) is refused whatever the
/// policy. `progress(done, next file)` is called before each photo; returning false cancels the
/// rest. Returns one JSON object per photo: `{path, width, height, bytes, sidecars}`,
/// `{skipped: path}` or `{photo, file, error}`; with `stop_on_error` the first failure ends the batch and is
/// returned as its error instead ([`run_batch_outcome`] keeps the results before it).
///
/// Several photos render side by side ([`export_parallelism`], within the memory of
/// [`crate::memory::export_gate`]), so one photo's decode, encode or GPU wait overlaps another's
/// render (issue #496). Paths, writes, results and `progress` still follow the batch order, and the
/// files are the same as one at a time.
pub fn run_batch(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
) -> Result<Vec<serde_json::Value>, String> {
    run_batch_outcome(items, o, to, write, exists, stop_on_error, progress).into_result()
}

/// [`run_batch`], telling what it did however it ended ([`BatchOutcome`]): a batch stopped at a failed photo
/// still lists the photos written before it, and the failed photo's entry (FX-187).
pub fn run_batch_outcome(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
) -> BatchOutcome {
    run_batch_sharing(items, o, to, write, exists, stop_on_error, progress, None, &mut TakenNames::default())
}

/// [`run_batch`] that also stops within about a second once `cancel` is set (a cancelled export
/// stayed "cancelling" for minutes while the photos in flight finished). The photos then in
/// flight are dropped (their lanes stop at their next step and give their memory back); the files
/// already written stay. Returns the files placed until then.
#[allow(clippy::too_many_arguments)]
pub fn run_batch_cancellable(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Result<Vec<serde_json::Value>, String> {
    run_batch_sharing(items, o, to, write, exists, stop_on_error, progress, cancel, &mut TakenNames::default()).into_result()
}

/// [`run_batch_cancellable`] as one part of a larger run whose files are `taken` (an export with several presets runs
/// photo by photo and preset by preset): the files written are added to it, and a file the run already wrote is never
/// replaced, as within one batch. Tells what it did however it ended ([`BatchOutcome`]).
#[allow(clippy::too_many_arguments)]
pub fn run_batch_sharing(
    items: Vec<PreparedExport>,
    o: &ExportOptions,
    to: &Destination,
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &dyn Fn(&str) -> bool,
    stop_on_error: bool,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    taken: &mut TakenNames,
) -> BatchOutcome {
    let lanes = export_parallelism(items.len());
    let mut placer = Placer::new(o, to, write, exists, stop_on_error);
    placer.taken = std::mem::take(taken);
    let r = run_batch_with(items, &mut placer, progress, lanes, cancel);
    *taken = std::mem::take(&mut placer.taken);
    r
}

/// [`export_batch`] with `lanes` photos side by side and nothing written (measurements, tests).
#[cfg(test)]
pub(crate) fn export_batch_lanes(
    session: &mut crate::Session,
    ids: &[lcc_catalog::PhotoId],
    o: &ExportOptions,
    lanes: usize,
    mix: bool,
) -> Result<Vec<serde_json::Value>, String> {
    let mut items = prepare_batch(session, ids, o)?;
    for it in &mut items {
        it.mix = mix;
    }
    let to = Destination::default();
    let mut write = |_: &str, _: &[u8]| Ok(());
    let lanes = lanes.clamp(1, MAX_EXPORT_LANES).min(items.len().max(1));
    run_batch_with(items, &mut Placer::new(o, &to, &mut write, &|_| false, true), &mut |_, _| true, lanes, None).into_result()
}

/// How many photos of a batch of `n` render side by side. Each render already spreads its rows
/// over every core, but parts of it (decode, Smooth Skin, encode) run on one thread, so on a big
/// machine more lanes keep the cores busy: half the cores, up to 12 (14 saturated a 12 GB GPU;
/// memory still caps them through [`crate::memory::export_gate`]). One on wasm32 (no threads).
pub fn export_parallelism(n: usize) -> usize {
    if cfg!(target_arch = "wasm32") {
        return 1;
    }
    let env = lcc_brand::env("EXPORT_LANES").and_then(|v| v.trim().parse::<usize>().ok()).filter(|n| *n > 0);
    let set = Some(LANES.load(std::sync::atomic::Ordering::Relaxed)).filter(|n| *n > 0);
    let jobs = match export_cards() {
        _ if !two_cards() => (0, 0),
        // (the card for editing alone: as on one card)
        ExportCards::Editing => (0, 0),
        _ => lcc_gpu::batch_jobs_per_card(),
    };
    let lanes = env.or(set.map(|l| lanes_for_two_cards(l, jobs))).unwrap_or_else(|| {
        let cores = std::thread::available_parallelism().map_or(1, |c| c.get());
        auto_lanes(cores, jobs.1)
    });
    lanes.clamp(1, MAX_EXPORT_LANES).min(n.max(1))
}

/// The lanes for `set` lanes chosen on one card ([`set_export_lanes`], from Test my machine) when
/// two cards work: at least the turns both cards give out at once plus one, so a small setting
/// doesn't keep every photo on the second card (`<PREFIX>_EXPORT_LANES` still means exactly that).
fn lanes_for_two_cards(set: usize, jobs: (usize, usize)) -> usize {
    if jobs.1 == 0 { set } else { set.max(jobs.0.saturating_add(jobs.1).saturating_add(1)) }
}

/// The automatic lanes on a computer with `cores` threads whose second graphics card takes
/// `helper_jobs` renders at once: half the cores, up to 12, plus the second card's, so it has
/// photos to take while the others decode and encode (memory still caps them).
fn auto_lanes(cores: usize, helper_jobs: usize) -> usize {
    (cores / 2).clamp(1, 12).saturating_add(helper_jobs).min(MAX_EXPORT_LANES)
}

/// Exports use two graphics cards now: GPU export is on and the second card is ready.
fn two_cards() -> bool {
    export_gpu() && lcc_gpu::batch_cards() >= 2
}

/// The most photos an export renders side by side, whatever is asked.
pub const MAX_EXPORT_LANES: usize = 64;

/// The graphics cards exports use when the computer has a second one (Settings ▸ Performance ▸
/// Graphics cards for exports; [`set_export_cards`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportCards {
    /// Both cards, each photo on the one that would finish it soonest (the default).
    #[default]
    Both,
    /// The card for editing only: the second card is left alone.
    Editing,
    /// The second card only, while it works (to measure it; the card for editing takes over when
    /// it isn't ready or stops).
    Second,
}

impl ExportCards {
    /// `both`, `editing` or `second` (and a benchmark's `on`, `off`, `only`).
    pub fn parse(s: &str) -> Option<ExportCards> {
        match s.trim() {
            "both" | "on" => Some(ExportCards::Both),
            "editing" | "off" => Some(ExportCards::Editing),
            "second" | "only" | "helper" => Some(ExportCards::Second),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            ExportCards::Both => "both",
            ExportCards::Editing => "editing",
            ExportCards::Second => "second",
        }
    }
}

static EXPORT_CARDS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Use `cards` for exports from now on (Settings, benchmarks).
pub fn set_export_cards(cards: ExportCards) {
    let v = match cards {
        ExportCards::Both => 0,
        ExportCards::Editing => 1,
        ExportCards::Second => 2,
    };
    EXPORT_CARDS.store(v, std::sync::atomic::Ordering::Relaxed);
}

/// The cards exports use ([`set_export_cards`]).
pub fn export_cards() -> ExportCards {
    match EXPORT_CARDS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => ExportCards::Editing,
        2 => ExportCards::Second,
        _ => ExportCards::Both,
    }
}

/// Which card a photo of an export under `cards` may take a turn on now, in order (`true`: the
/// second card), when the second card is `helper_ready`; empty: either, whichever would finish it
/// soonest ([`lcc_gpu::batch_turn_any`]).
fn cards_for(cards: ExportCards, helper_ready: bool) -> &'static [bool] {
    match cards {
        ExportCards::Both => &[],
        ExportCards::Editing => &[false],
        ExportCards::Second if helper_ready => &[true],
        // (no second card ready: the card for editing, so the export isn't stuck)
        ExportCards::Second => &[false],
    }
}

/// A photo's turn on a card with room now ([`export_cards`]); `None`: busy (or no GPU), the photo
/// renders on the processor.
fn card_turn_now(src_px: usize, out_px: usize) -> Option<lcc_gpu::BatchTurn> {
    match cards_now() {
        [] => lcc_gpu::try_batch_turn(src_px, out_px),
        only => only.iter().find_map(|h| lcc_gpu::try_batch_turn_on(*h, src_px, out_px)),
    }
}

/// The cards a photo of the export may take now ([`export_cards`], [`lcc_gpu::card_after_plan`]).
fn cards_now() -> &'static [bool] {
    cards_for(export_cards(), lcc_gpu::helper_ready())
}

static LANES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Render `lanes` photos side by side in exports from now on (`None`: the automatic number). The
/// environment's `<PREFIX>_EXPORT_LANES` still wins (for measurements).
pub fn set_export_lanes(lanes: Option<usize>) {
    LANES.store(lanes.unwrap_or(0).min(MAX_EXPORT_LANES), std::sync::atomic::Ordering::Relaxed);
}

/// The lanes asked for: `<PREFIX>_EXPORT_LANES`, else [`set_export_lanes`]'s; `None`: automatic.
pub fn export_lanes_override() -> Option<usize> {
    let env = lcc_brand::env("EXPORT_LANES").and_then(|v| v.trim().parse::<usize>().ok()).filter(|n| *n > 0);
    env.or(Some(LANES.load(std::sync::atomic::Ordering::Relaxed)).filter(|n| *n > 0))
}

/// Whether an export's render job decodes its original when it runs (no cached picture stands in
/// for it): [`PreparedExport::run`] then decodes it first, outside the photo's turn at the GPU.
fn needs_source(job: &crate::media::RenderJob) -> bool {
    job.cache.is_none() && job.view_cache.is_none() && job.preview_cut.is_none() && !matches!(job.source, crate::media::SourceRef::Loaded(_))
}

thread_local! {
    /// This thread is inside a photo's renders ([`TurnMark`]): what holds its turn at the GPU.
    static IN_RENDERS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Marks the renders of one photo (what may hold its turn at the GPU) on this thread.
struct TurnMark;

impl TurnMark {
    fn enter() -> Self {
        let _ = IN_RENDERS.try_with(|c| c.set(c.get().saturating_add(1)));
        TurnMark
    }
}

impl Drop for TurnMark {
    fn drop(&mut self) {
        let _ = IN_RENDERS.try_with(|c| c.set(c.get().saturating_sub(1)));
    }
}

/// Encodes that ran inside a photo's renders (tests: an encode must never hold the GPU turn).
#[cfg(test)]
pub(crate) static ENCODES_IN_TURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Count an encode that runs inside a photo's renders (tests).
fn note_encode() {
    #[cfg(test)]
    if IN_RENDERS.try_with(|c| c.get() > 0).unwrap_or(false) {
        ENCODES_IN_TURN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Exports render on the processor too while the GPU is busy with other photos. Off by default;
/// "Test my machine" turns it on where it measured it faster.
static EXPORT_MIX: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Let photos of an export render on the processor while the GPU renders others ([`export_mix`]).
pub fn set_export_mix(on: bool) {
    EXPORT_MIX.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether exports use the processor and the GPU at once ([`set_export_mix`], or
/// `<PREFIX>_EXPORT_MIX=1` for measurements).
pub fn export_mix() -> bool {
    EXPORT_MIX.load(std::sync::atomic::Ordering::Relaxed) || lcc_brand::env("EXPORT_MIX").is_some_and(|v| v.trim() == "1")
}

/// Working memory a gain map JPEG adds per output pixel ([`encode_gain_map_jpeg`]): the float HDR
/// rendition (12 B), the SDR one in linear light (12 B) and the stages its two renders share.
pub const GAIN_MAP_BYTES_PER_PX: usize = 48;
/// Mixed into an export job's key: its exact-size request renders differently from a fitted one.
const EXACT_SIZE_KEY: u64 = 0x86e2_fadc_0917_b435;

/// [`run_batch`] with `lanes` photos in flight. Without `cancel` the calling thread is one of the
/// lanes; with it the lanes are threads of their own and this one only places the files, looking
/// at `cancel` while it waits, so it can leave at once: lanes still in flight then stop at their
/// next step on their own.
/// Exports render on the GPU when there is one (`false`: on the processor; the install settings,
/// when "Test my machine" found the processor alone faster).
static EXPORT_GPU: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Let exports use the GPU or not (views and the rest of the app keep it either way).
pub fn set_export_gpu(on: bool) {
    EXPORT_GPU.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Whether exports use the GPU ([`set_export_gpu`]).
pub fn export_gpu() -> bool {
    EXPORT_GPU.load(std::sync::atomic::Ordering::Relaxed)
}

fn run_batch_with(
    items: Vec<PreparedExport>,
    placer: &mut Placer<'_>,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    lanes: usize,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> BatchOutcome {
    // the lanes keep the memory each photo frees for the next one and give it back once at the end (#1416)
    crate::memory::holding_freed_memory(|| run_batch_holding(items, placer, progress, lanes, cancel))
}

/// [`run_batch_with`] with this thread holding its freed memory: the results placed and why it ended early, on
/// every way out (FX-187).
fn run_batch_holding(
    items: Vec<PreparedExport>,
    placer: &mut Placer<'_>,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    lanes: usize,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> BatchOutcome {
    let stopped = run_batch_placing(items, placer, progress, lanes, cancel);
    BatchOutcome { files: std::mem::take(&mut placer.out), stopped }
}

/// [`run_batch_holding`]'s work: place the photos with `placer`, which keeps their results. Why the batch ended
/// before its last photo, if it did.
fn run_batch_placing(
    items: Vec<PreparedExport>,
    placer: &mut Placer<'_>,
    progress: &mut dyn FnMut(usize, &str) -> bool,
    lanes: usize,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> Option<BatchStop> {
    placer.single = items.len() == 1;
    let cancelled = || cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed));
    if cfg!(target_arch = "wasm32") || (cancel.is_none() && (lanes <= 1 || items.len() <= 1)) {
        for (i, item) in items.into_iter().enumerate() {
            if !progress(i, &item.file_name) || cancelled() {
                return Some(BatchStop::Cancelled);
            }
            let (photo, name, guard, source_dir) = (item.photo, item.file_name.clone(), item.guard.clone(), item.source_dir.clone());
            let r = run_gated(item, &cancelled);
            if cancelled() {
                return Some(BatchStop::Cancelled);
            }
            if let Err(why) = placer.place(photo, name, source_dir.as_deref(), &guard, r, &cancelled) {
                return Some(why);
            }
        }
        return None;
    }
    let heads: Vec<_> = items.iter().map(|i| (i.photo, i.file_name.clone(), i.guard.clone(), i.source_dir.clone())).collect();
    let lanes = lanes.max(1);
    // lanes chosen by hand are kept as they are; the automatic ones follow the GPU's share of the work (#1377)
    let adaptive = export_lanes_override().is_none() && lanes > MIN_ADAPTIVE_LANES;
    let queue = std::sync::Arc::new(Queue {
        lane: std::sync::Mutex::new(Lane {
            items: items.into_iter().map(Some).collect(),
            next: 0,
            placed: 0,
            running: 0,
            stop: false,
            done: Default::default(),
        }),
        cv: std::sync::Condvar::new(),
        ahead: lanes,
        cancel: cancel.clone(),
        lanes: std::sync::atomic::AtomicUsize::new(0),
        split: adaptive.then(|| std::sync::Mutex::new(Split::new(lanes))),
    });
    // stops the lanes however this thread leaves: an error, a cancel, a panic in `progress` or the
    // placer (lanes still in flight then stop at their next step on their own)
    let _stop = StopOnDrop(queue.clone());
    // (without a cancel flag the calling thread is a lane too: one thread fewer)
    let threads = if cancel.is_some() { lanes } else { lanes - 1 };
    for k in 0..threads {
        let q = queue.clone();
        // a lane that can't start leaves its photos to the others (and to this thread)
        // (below normal priority, as the render workers run: the window and the photo being edited come first)
        let lane = move || {
            lcc_sysmem::lower_thread_priority();
            crate::memory::holding_freed_memory(|| q.work())
        };
        if std::thread::Builder::new().name(format!("export-{}", k + 1)).spawn(lane).is_err() {
            break;
        }
        queue.lanes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    for (i, (photo, name, guard, source_dir)) in heads.into_iter().enumerate() {
        if !progress(i, &name) || queue.cancelled() {
            return Some(BatchStop::Cancelled);
        }
        let Some(e) = queue.result(i) else { return Some(BatchStop::Cancelled) };
        if let Err(why) = placer.place(photo, name, source_dir.as_deref(), &guard, e, &cancelled) {
            return Some(why);
        }
    }
    None
}

/// Stops a [`Queue`] when dropped, also while unwinding from a panic.
struct StopOnDrop(std::sync::Arc<Queue>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Run one photo's export holding its working memory from [`crate::memory::export_gate`]; a panic
/// becomes that photo's error, not the batch's end. `stop()`: the batch was cancelled.
fn run_gated(item: PreparedExport, stop: &dyn Fn() -> bool) -> Result<Exported, String> {
    if stop() {
        return Err(CANCELLED.into());
    }
    let _held = crate::memory::export_gate().acquire(item.weight);
    let what = format!("exporting {}", item.file_name);
    // (its GPU renders take turns with the other photos' and stay behind the window's: `lcc_gpu::as_batch`)
    // (on the processor when the GPU is turned off for exports: `set_export_gpu`)
    let gpu = item.gpu;
    let render = || lcc_gpu::as_batch(|| item.run_until(stop));
    crate::guard::catch(&what, || if gpu { render() } else { lcc_gpu::on_cpu(render) }).and_then(|r| r)
}

/// The photos of a batch shared by its lanes: each lane takes the next one, at most
/// [`Queue::ahead`] past the last placed. That bounds the finished files waiting in memory for
/// their turn too (their working memory is given back to the gate as soon as they are encoded).
struct Queue {
    lane: std::sync::Mutex<Lane>,
    cv: std::sync::Condvar,
    ahead: usize,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    /// Lane threads started.
    lanes: std::sync::atomic::AtomicUsize,
    /// How many photos run at once, from the GPU's measured share of the work; `None`: every lane runs (lanes set
    /// by hand, or too few to adapt).
    split: Option<std::sync::Mutex<Split>>,
}

struct Lane {
    items: Vec<Option<PreparedExport>>,
    next: usize,
    /// Photos handed to the placer so far.
    placed: usize,
    /// Photos started and not finished.
    running: usize,
    stop: bool,
    done: std::collections::HashMap<usize, Result<Exported, String>>,
}

impl Lane {
    fn take_next(&mut self) -> Option<(usize, PreparedExport)> {
        let i = self.next;
        let item = self.items.get_mut(i)?.take()?;
        self.next += 1;
        self.running += 1;
        Some((i, item))
    }
}

/// The fewest photos an adaptive batch runs at once: one decoding and encoding on the processor while another
/// renders on the GPU.
const MIN_ADAPTIVE_LANES: usize = 2;
/// The GPU's share of a stretch of the batch at or above which it is the bottleneck: photos beyond those it keeps
/// busy only wait for it, holding their decoded originals in memory.
const GPU_SATURATED: f64 = 0.9;
/// The share below which it waits for the processor: a photo more keeps it fed (up to the automatic lanes).
const GPU_STARVED: f64 = 0.7;

/// The split between the processor's and the GPU's work in an export batch, measured as it runs (#1377): the time
/// the GPU had work, against the time that passed, over each stretch of photos. The batch runs as many photos at
/// once as keep the GPU fed without photos queueing for it: fewer when it is saturated (each waiting photo holds a
/// decoded 45 MP original), more again when it waits, never more than the automatic lanes nor fewer than
/// [`MIN_ADAPTIVE_LANES`]. Without a GPU (its share 0) every lane runs, as before.
struct Split {
    /// Photos that may run at once now.
    limit: usize,
    max: usize,
    /// The stretch being measured: when it started, the GPU's busy time then, photos finished in it.
    since: web_time::Instant,
    busy: std::time::Duration,
    finished: usize,
    _meter: lcc_gpu::BusyHold,
}

impl Split {
    fn new(lanes: usize) -> Split {
        let meter = lcc_gpu::hold_busy_meter();
        Split { limit: lanes, max: lanes, since: web_time::Instant::now(), busy: lcc_gpu::busy_time(), finished: 0, _meter: meter }
    }

    /// A photo finished: at the end of a stretch (twice the photos running, so the first photos' decodes and the
    /// last ones' encodes don't decide it), size the lanes from the GPU's share of it.
    fn finished(&mut self) {
        self.finished += 1;
        if self.finished < self.limit.saturating_mul(2).max(4) {
            return;
        }
        let (now, busy) = (web_time::Instant::now(), lcc_gpu::busy_time());
        let wall = now.saturating_duration_since(self.since).as_secs_f64();
        let share = if wall > 0.0 { busy.saturating_sub(self.busy).as_secs_f64() / wall } else { 0.0 };
        let next = next_lane_limit(self.limit, self.max, share);
        if next != self.limit && lcc_pipeline::profiling() {
            eprintln!("[profile] export: GPU busy {:.0} % of the last {} photos: {} photos at once", share * 100.0, self.finished, next);
        }
        *self = Split { limit: next, max: self.max, since: now, busy, finished: 0, _meter: lcc_gpu::hold_busy_meter() };
    }
}

/// Photos at once after a stretch in which the GPU had work `share` of the time (0 to 1), running `limit` of at most
/// `max`: one fewer when it was saturated, one more when it waited, else the same.
fn next_lane_limit(limit: usize, max: usize, share: f64) -> usize {
    let lo = MIN_ADAPTIVE_LANES.min(max);
    if !share.is_finite() {
        return limit.clamp(lo, max.max(lo));
    }
    let next = if share >= GPU_SATURATED {
        limit.saturating_sub(1)
    } else if share < GPU_STARVED {
        limit.saturating_add(1)
    } else {
        limit
    };
    next.clamp(lo, max.max(lo))
}

/// How often the placer looks at the cancel flag while it waits for a photo.
const CANCEL_POLL: std::time::Duration = std::time::Duration::from_millis(100);

impl Queue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Lane> {
        self.lane.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn wait<'a>(&self, g: std::sync::MutexGuard<'a, Lane>) -> std::sync::MutexGuard<'a, Lane> {
        self.cv.wait_timeout(g, CANCEL_POLL).map(|(g, _)| g).unwrap_or_else(|e| e.into_inner().0)
    }

    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Stopped: cancelled, or the batch ended early.
    fn stopping(&self) -> bool {
        self.cancelled() || self.lock().stop
    }

    /// Photos that may run at once now ([`Split`]).
    fn limit(&self) -> usize {
        self.split.as_ref().map_or(usize::MAX, |s| s.lock().unwrap_or_else(std::sync::PoisonError::into_inner).limit)
    }

    fn finish(&self, i: usize, r: Result<Exported, String>) {
        if let Some(s) = &self.split {
            s.lock().unwrap_or_else(std::sync::PoisonError::into_inner).finished();
        }
        let mut l = self.lock();
        l.running = l.running.saturating_sub(1);
        // (a cancelled or ended batch keeps no results nobody will collect)
        if !l.stop && !self.cancelled() {
            l.done.insert(i, r);
        }
        drop(l);
        self.cv.notify_all();
    }

    /// A lane thread: run photos until none is left or the batch stops.
    fn work(&self) {
        loop {
            let mut l = self.lock();
            let (i, item) = loop {
                if l.stop || self.cancelled() || l.next >= l.items.len() {
                    return;
                }
                if l.next < l.placed.saturating_add(self.ahead) && l.running < self.limit() {
                    match l.take_next() {
                        Some(t) => break t,
                        None => return,
                    }
                }
                l = self.wait(l);
            };
            drop(l);
            let r = run_gated(item, &|| self.stopping());
            self.finish(i, r);
        }
    }

    /// Photo `i`'s result, waiting for it; run here when no lane has started it yet (and this
    /// thread is a lane, or no lane could start). `None`: the batch was cancelled meanwhile.
    fn result(&self, i: usize) -> Option<Result<Exported, String>> {
        let mut l = self.lock();
        loop {
            if self.cancelled() {
                return None;
            }
            if let Some(r) = l.done.remove(&i) {
                l.placed = i + 1;
                drop(l);
                self.cv.notify_all();
                return Some(r);
            }
            let runs_here = self.cancel.is_none() || self.lanes.load(std::sync::atomic::Ordering::Relaxed) == 0;
            if l.next == i && runs_here {
                let Some((_, item)) = l.take_next() else {
                    return Some(Err("export: photo missing from the batch".into()));
                };
                drop(l);
                let r = run_gated(item, &|| self.cancelled());
                self.finish(i, r);
                l = self.lock();
                continue;
            }
            l = self.wait(l);
        }
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.cv.notify_all();
    }
}

/// Where a batch's files go: each photo's path (destination folder, subfolder, conflict policy,
/// sidecars, never an original) and its write, in batch order.
/// The files an export run has written (main files and sidecars), compared as the volumes most photos land on compare
/// names: ignoring case and Unicode form (APFS, HFS+, NTFS, exFAT and SMB shares all do), so `Harbour.jpg` and
/// `harbour.jpg`, or an `é` composed and decomposed, are one file. A run never writes a second file over one it
/// wrote: under Overwrite the second gets the next free name. On a case-sensitive volume that renames a file
/// that could have kept its name; nothing is lost.
#[derive(Default)]
pub struct TakenNames(std::collections::HashSet<String>);

impl TakenNames {
    /// Whether the run wrote `path` (or a name the volume may take for the same file).
    pub fn contains(&self, path: &str) -> bool {
        self.0.contains(&Self::key(path))
    }

    pub fn extend(&mut self, paths: impl IntoIterator<Item = String>) {
        self.0.extend(paths.into_iter().map(|p| Self::key(&p)));
    }

    /// `path` as a case- and normalisation-insensitive volume compares it ([`crate::sidecar_owner::path_key`], the one
    /// way the engine compares paths: export and rename planning both use it).
    fn key(path: &str) -> String {
        crate::sidecar_owner::path_key(path)
    }
}

struct Placer<'a> {
    o: &'a ExportOptions,
    to: &'a Destination,
    single: bool,
    taken: TakenNames,
    out: Vec<serde_json::Value>,
    write: &'a mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    exists: &'a dyn Fn(&str) -> bool,
    stop_on_error: bool,
}

enum Placed {
    /// Its file (path), the file and its sidecars' paths, and the sidecars written.
    Written(String, Vec<String>, Vec<String>),
    /// Skipped (Skip): a file appeared under its name while it was being written.
    Skipped(String),
}

/// How many names Unique tries for one photo when files keep appearing under the free names it
/// picks (each try is a name `exists` said was free a moment before).
const NEW_NAME_TRIES: usize = 100;

/// Write `e`'s file and sidecars as the new files `files` (main first) with `write_new`. `None`
/// when any of the names was taken by then: the files this call wrote are removed again, and
/// what is at that name is left as it is. Otherwise the sidecars written. A file this call wrote
/// and then could not remove again is added to `left`, whatever is returned.
fn write_group_new(
    write_new: NewFileWrite,
    e: &Exported,
    files: &[String],
    stop: &dyn Fn() -> bool,
    left: &mut Vec<String>,
) -> Result<Option<Vec<String>>, String> {
    let Some(main) = files.first() else { return Err("no file name to write".into()) };
    let wrote = match &e.body {
        ExportedBody::Movie { file, .. } => file.move_new_to(main, stop)?,
        ExportedBody::Copy { src, len } => copy_file(std::path::Path::new(src), *len, main, true, stop)?,
        ExportedBody::Bytes(bytes) => write_new(main, bytes)?,
    };
    if !wrote {
        return Ok(None);
    }
    let mut sidecars = Vec::new();
    for ((_, bytes), sc) in e.sidecars.iter().zip(files.iter().skip(1)) {
        let wrote = match write_new(sc, bytes) {
            Ok(wrote) => wrote,
            Err(err) => {
                left.extend(remove_own(main, &sidecars));
                return Err(err);
            }
        };
        if !wrote {
            left.extend(remove_own(main, &sidecars));
            return Ok(None);
        }
        sidecars.push(sc.clone());
    }
    Ok(Some(sidecars))
}

/// Remove the files [`write_group_new`] just created for one photo (`main` and `sidecars`): a
/// photo is placed with all its files or none. Returns those that are still there.
fn remove_own(main: &str, sidecars: &[String]) -> Vec<String> {
    std::iter::once(main)
        .chain(sidecars.iter().map(String::as_str))
        // (only the files this export created a moment ago)
        .filter(|f| std::fs::remove_file(f).is_err_and(|e| e.kind() != std::io::ErrorKind::NotFound))
        .map(str::to_string)
        .collect()
}

/// The files of one exported photo named `main`: it first, then its sidecars, named like it ([`sidecar_path`]). The one
/// place an export's file names are made, for a batch and for [`Exported::save`].
fn group_files(e: &Exported, main: &str) -> Vec<String> {
    std::iter::once(main.to_string()).chain(e.sidecars.iter().map(|(x, _)| sidecar_path(main, x))).collect()
}

/// Whether an export may write `files` (main first). Never over an original: `guard` refuses a catalogued original or
/// its sidecar among them, however it is spelled; `restored` names the files let through (a missing original an export
/// puts back on purpose, [`Destination::restores`]). And never a sidecar over its own file: an export to a path ending
/// in `.xmp` would replace the copy with its edits.
fn check_targets(guard: &crate::originals::OriginalGuard, files: &[String], restored: &dyn Fn(&str) -> bool) -> Result<(), String> {
    for f in files {
        if !restored(f) {
            guard.check(std::path::Path::new(f))?;
        }
    }
    if let Some((main, sidecars)) = files.split_first()
        && sidecars.iter().any(|f| TakenNames::key(f) == TakenNames::key(main))
    {
        return Err(crate::said::message(
            lcc_brand::msgid(
                "{path}: the photo's edits are written beside the file as an .xmp, which would be this same file; choose a name that doesn't end in .xmp",
            ),
            &[("path", &main)],
        ));
    }
    Ok(())
}

/// A photo's files that could not all be written: why, and which of them are on disk anyway.
struct GroupFailed {
    error: String,
    kept: Vec<String>,
}

/// Write `e`'s file and sidecars as `files` (main first), replacing files of those names. The main file is written
/// first, each file atomically, so a failing write leaves the file it was to replace as it was. When a later file
/// fails, a photo is still not left half written where it can be helped: files this call created (`remove_new`, a
/// folder on disk: the ones that were not there before) are removed again, so the photo has all its files or none.
/// Files this call *replaced* can't be put back, so they stay: the error names the file that failed and says which
/// ones stay ([`GroupFailed::kept`]), never reporting a photo that has a new main file beside an old sidecar as
/// written (FX-214). Returns the sidecars written.
fn write_group_replacing(
    write: &mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
    e: &Exported,
    files: &[String],
    remove_new: bool,
    stop: &dyn Fn() -> bool,
) -> Result<Vec<String>, GroupFailed> {
    let Some(main) = files.first() else { return Err(GroupFailed { error: "no file name to write".into(), kept: Vec::new() }) };
    // (a name that is a link counts as there: it is replaced through, not created)
    let was_there: Vec<bool> = files.iter().map(|f| std::fs::symlink_metadata(f).is_ok()).collect();
    let first = match &e.body {
        ExportedBody::Movie { file, .. } => file.move_to(main, stop),
        ExportedBody::Copy { src, len } => copy_file(std::path::Path::new(src), *len, main, false, stop).map(|_| ()),
        ExportedBody::Bytes(bytes) => write(main, bytes),
    };
    first.map_err(|error| GroupFailed { error, kept: Vec::new() })?;
    let mut written = vec![main.clone()];
    for ((_, bytes), sc) in e.sidecars.iter().zip(files.iter().skip(1)) {
        if let Err(err) = write(sc, bytes) {
            let (mut kept, mut removed) = (Vec::new(), Vec::new());
            // (`written[i]` is `files[i]`)
            for (i, f) in written.into_iter().enumerate() {
                let new = was_there.get(i).is_some_and(|there| !there);
                if remove_new && new && std::fs::remove_file(&f).is_ok() {
                    removed.push(f);
                } else {
                    kept.push(f);
                }
            }
            let list = |v: &[String]| v.join(", ");
            let error = match (kept.is_empty(), removed.is_empty()) {
                (_, true) => format!("{err} (written and kept: {})", list(&kept)),
                (true, false) => format!("{err} ({} removed again: a photo is written with its sidecars or not at all)", list(&removed)),
                (false, false) => format!("{err} (written and kept: {}; removed again: {})", list(&kept), list(&removed)),
            };
            return Err(GroupFailed { error, kept });
        }
        written.push(sc.clone());
    }
    Ok(written.split_off(1))
}

fn join_path(a: &str, b: &str) -> String {
    if a.is_empty() { b.to_string() } else { format!("{}/{b}", a.trim_end_matches('/')) }
}

impl<'a> Placer<'a> {
    fn new(
        o: &'a ExportOptions,
        to: &'a Destination,
        write: &'a mut dyn FnMut(&str, &[u8]) -> Result<(), String>,
        exists: &'a dyn Fn(&str) -> bool,
        stop_on_error: bool,
    ) -> Placer<'a> {
        Placer { o, to, single: false, taken: Default::default(), out: Vec::new(), write, exists, stop_on_error }
    }

    /// The folder photo `name` (its original in `source_dir`) is written to: the batch's folder or
    /// the photo's own ([`DestinationMode`]), plus the subfolder. An error for a photo with no
    /// folder of its own, whose folder is gone, or a subfolder that would leave the folder: never
    /// a file written somewhere else instead.
    fn folder_for(&self, name: &str, source_dir: Option<&str>) -> Result<String, String> {
        if let Some(why) = subfolder_problem(&self.o.subfolder) {
            return Err(per_file(&name, &why));
        }
        let base = match self.o.destination_mode {
            DestinationMode::SpecificFolder | DestinationMode::ChooseLater => self.to.dir.clone(),
            DestinationMode::SameAsOriginal => {
                let Some(d) = source_dir else {
                    return Err(crate::said::message(
                        lcc_brand::msgid(
                            "{name}: the photo has no folder on disk (a demo photo or one in the browser's storage), so it can't be exported to the same folder as its original; choose a specific folder",
                        ),
                        &[("name", &name)],
                    ));
                };
                if !(self.exists)(d) {
                    return Err(crate::said::message(
                        lcc_brand::msgid("{name}: the original's folder is missing ({folder}); reconnect it or choose a specific folder"),
                        &[("name", &name), ("folder", &d)],
                    ));
                }
                d.to_string()
            }
        };
        let sub = self.o.subfolder.trim();
        Ok(if sub.is_empty() { base } else { join_path(&base, sub) })
    }

    /// Place photo `photo`'s export result (file `name`, its original in `source_dir`): write it
    /// and record the outcome, a failure too. `Err` when the batch ends here: the photo failed and `stop_on_error`
    /// is set, or `stop()` ended the copy of a large file (nothing of it is written, and it has no entry).
    fn place(
        &mut self,
        photo: lcc_catalog::PhotoId,
        name: String,
        source_dir: Option<&str>,
        guard: &crate::originals::OriginalGuard,
        e: Result<Exported, String>,
        stop: &dyn Fn() -> bool,
    ) -> Result<(), BatchStop> {
        use serde_json::json;
        // an exact file path (one photo) needs no folder
        let exact = self.to.exact.as_deref().filter(|_| self.single);
        let dir = if exact.is_some() { Ok(String::new()) } else { self.folder_for(&name, source_dir) };
        let (o, exists) = (self.o, self.exists);
        let (dir, e) = match dir.and_then(|dir| e.map(|e| (dir, e))) {
            Ok(v) => v,
            Err(err) => {
                self.out.push(json!({"photo": photo.0, "file": name, "error": &err}));
                return if self.stop_on_error { Err(BatchStop::Failed(err)) } else { Ok(()) };
            }
        };
        let dir = dir.as_str();
        // the exported file and its sidecars
        let group = |main: &str| group_files(&e, main);
        let requested = exact.map_or_else(|| join_path(dir, &e.file_name), str::to_string);
        // An explicitly requested folder or original is an error, not a candidate for renaming or skipping.
        let refused = if exact.is_some() { exact_target_refusal(&requested, guard) } else { Ok(()) };
        let taken = &self.taken;
        // names found taken only when this photo was written to them (a file that appeared after
        // `exists` looked): never replaced under Unique and Skip, see `write_new` below
        let appeared = std::cell::RefCell::new(std::collections::HashSet::<String>::new());
        // (a name the guard would refuse, a missing original's or its sidecar's, is taken too: FX-185)
        // a missing original this export restores on purpose is not the guard's (Destination::restores)
        let restores = &self.to.restores;
        let claimed = |p: &str| !restores.iter().any(|r| r == p) && guard.claims(std::path::Path::new(p));
        let busy = |main: &str| group(main).iter().any(|p| taken.contains(p) || appeared.borrow().contains(p) || exists(p) || claimed(p));
        // the requested name numbered `-2`, `-3`, …, keeping its folder and basename, split as the sidecars' names are
        let (folder, stem, ext) = split_file_name(&requested);
        let folder_and_stem = format!("{folder}{stem}");
        // the first numbered name that `ok` accepts (one rule and one limit with every other place that numbers a clash)
        let first_numbered = |ok: &dyn Fn(&str) -> bool| lcc_catalog::safe_file::first_free_numbered(&folder_and_stem, ext, 2, ok);
        let next_name = |ok: &dyn Fn(&str) -> bool| {
            first_numbered(ok).ok_or_else(|| crate::said::message(lcc_brand::msgid("{name}: no free file name"), &[("name", &requested)]))
        };
        let unique = || next_name(&|p| !busy(p));
        // a file this run wrote has the name (or a sidecar's)
        let ours = |main: &str| group(main).iter().any(|p| taken.contains(p));
        // Overwrite replaces an earlier export, never a sidecar that is another file's ([`another_files_sidecar`])
        let replaceable = |main: &str| {
            let files = group(main);
            another_files_sidecar(&files, exists).is_none()
                && !files.iter().any(|p| taken.contains(p) || appeared.borrow().contains(p) || guard.claims(std::path::Path::new(p)))
        };
        // (looked up only for a caller that asked to be told: it lists the folder)
        let theirs_in_the_way =
            || exact.filter(|_| self.to.exact_refuses_another_files_sidecar).and_then(|_| another_files_sidecar(&group(&requested), exists).cloned());
        let path = if let Err(err) = refused {
            Err(err)
        } else if !busy(&requested) {
            Ok(requested.clone())
        } else {
            match o.conflict {
                // Overwrite replaces files from earlier runs, never another photo of this
                // same batch: a name already written by this batch gets the next free one
                Conflict::Overwrite if ours(&requested) => unique(),
                // a caller whose one file name is the request is told, not given `-2` ([`Destination`])
                Conflict::Overwrite if let Some(theirs) = theirs_in_the_way() => Err(another_files_sidecar_refusal(&requested, &theirs)),
                Conflict::Overwrite if !replaceable(&requested) && !group(&requested).iter().any(|p| guard.claims(std::path::Path::new(p))) => {
                    next_name(&replaceable)
                }
                Conflict::Overwrite => Ok(requested.clone()),
                // Skip skips for a file from before the export, never for one this run wrote: the photo takes
                // the first number the run hasn't written either, and is skipped only when a file from before
                // has that name, so running the export again skips it there (FX-190)
                Conflict::Skip if ours(&requested) => match first_numbered(&|p| !ours(p)) {
                    Some(p) if busy(&p) => {
                        self.out.push(json!({"photo": photo.0, "skipped": p}));
                        return Ok(());
                    }
                    Some(p) => Ok(p),
                    None => Err(crate::said::message(lcc_brand::msgid("{name}: no free file name"), &[("name", &requested)])),
                },
                Conflict::Skip => {
                    self.out.push(json!({"photo": photo.0, "skipped": requested}));
                    return Ok(());
                }
                Conflict::Unique => unique(),
            }
        };
        let file = path.clone().unwrap_or_else(|_| exact.map_or_else(|| name.clone(), str::to_string));
        let write = &mut *self.write;
        // files an Overwrite wrote that stay although the photo failed (a sidecar that could not be written)
        let kept = std::cell::RefCell::new(Vec::<String>::new());
        // a folder on this computer's disk: files this export created may be removed again
        let on_disk = self.to.write_new.is_some();
        // Unique and Skip promise never to replace a file: `busy` looked a moment ago, so on disk
        // the file and its sidecars are written as new ones, and a name taken meanwhile (another
        // export into the folder, a sync client) is the next free name (Unique) or a skip (FX-143)
        let write_new = self.to.write_new.filter(|_| matches!(o.conflict, Conflict::Unique | Conflict::Skip));
        let written = path.and_then(|mut path| {
            for _ in 0..NEW_NAME_TRIES {
                let files = group(&path);
                // never over an original, whatever the conflict policy or the exact path said
                // (rechecked for the selected main file too: collision probes can outlive its early validation)
                check_targets(guard, &files, &|f| restores.iter().any(|r| r == f) && !exists(f))?;
                let Some(write_new) = write_new else {
                    // Overwrite, and a sink with no folder of its own: the files replace earlier ones, all or none of
                    // what this call created (FX-214)
                    return match write_group_replacing(&mut *write, &e, &files, on_disk, stop) {
                        Ok(sidecars) => Ok(Placed::Written(path, files, sidecars)),
                        Err(failed) => {
                            *kept.borrow_mut() = failed.kept;
                            Err(failed.error)
                        }
                    };
                };
                let mut left = Vec::new();
                let wrote = write_group_new(write_new, &e, &files, stop, &mut left);
                if !left.is_empty() {
                    // (no other name is tried: a success there would leave the stray copy unsaid)
                    let why = wrote.err().unwrap_or_else(|| format!("{path}: a file appeared under one of its names"));
                    let error = format!("{why} (written and not removed: {})", left.join(", "));
                    *kept.borrow_mut() = left;
                    return Err(error);
                }
                if let Some(sidecars) = wrote? {
                    return Ok(Placed::Written(path, files, sidecars));
                }
                appeared.borrow_mut().extend(files);
                if o.conflict == Conflict::Skip {
                    return Ok(Placed::Skipped(path));
                }
                path = unique()?;
            }
            Err(crate::said::message(
                lcc_brand::msgid("{name}: no free file name (other files kept appearing under the names tried)"),
                &[("name", &requested)],
            ))
        });
        match written {
            Ok(Placed::Skipped(path)) => self.out.push(json!({"photo": photo.0, "skipped": path})),
            Ok(Placed::Written(path, files, sidecars)) => {
                self.taken.extend(files);
                let mut entry = json!({"photo": photo.0, "path": path, "width": e.width, "height": e.height, "bytes": e.len(), "sidecars": sidecars});
                if matches!(e.body, ExportedBody::Movie { .. }) {
                    entry["video"] = json!(true);
                }
                if let Some(why) = &e.gpu_fallback {
                    entry["gpuFallback"] = json!(why);
                }
                if let Some(q) = e.limit_quality {
                    entry["quality"] = json!(q);
                }
                crate::export_warnings::put_warnings(&mut entry, &e.warnings);
                self.out.push(entry);
            }
            Err(err) => {
                let kept = kept.into_inner();
                if err == CANCELLED && kept.is_empty() {
                    return Err(BatchStop::Cancelled);
                }
                let mut entry = json!({"photo": photo.0, "file": file, "error": &err});
                if !kept.is_empty() {
                    // (the photo failed, but these files are on disk: a later photo of this batch never takes their names)
                    entry["kept"] = json!(kept);
                    self.taken.extend(kept);
                }
                self.out.push(entry);
                if self.stop_on_error {
                    return Err(BatchStop::Failed(err));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests_two_cards {
    // With a second card, the automatic lanes grow by the renders it takes at once (one card: as
    // before), and a lanes setting made on one card is raised so both cards get photos
    #[test]
    fn each_export_choice_takes_its_own_cards() {
        use super::{ExportCards, cards_for};
        assert_eq!(cards_for(ExportCards::Both, true), &[] as &[bool], "both: whichever would finish soonest");
        assert_eq!(cards_for(ExportCards::Editing, true), &[false], "the card for editing only");
        assert_eq!(cards_for(ExportCards::Second, true), &[true], "the second card only");
        assert_eq!(cards_for(ExportCards::Second, false), &[false], "no second card: the card for editing");
        // (the process-wide choice is left alone: other exports run beside this test)
        for c in [ExportCards::Both, ExportCards::Editing, ExportCards::Second] {
            assert_eq!(ExportCards::parse(c.name()), Some(c));
        }
        assert_eq!(
            (ExportCards::parse("off"), ExportCards::parse("only"), ExportCards::parse("x")),
            (Some(ExportCards::Editing), Some(ExportCards::Second), None)
        );
        let saved: ExportCards = serde_json::from_value(serde_json::json!("second")).unwrap();
        assert_eq!(saved, ExportCards::Second);
    }

    /// #1377: the automatic lanes follow the GPU's measured share: one fewer while it is saturated, one more while it
    /// waits, never past the automatic count nor under two; without a GPU (share 0) every lane runs.
    #[test]
    fn lanes_follow_the_gpus_share_of_the_work() {
        // saturated: down one step at a time, to two
        let mut l = 8;
        for _ in 0..10 {
            l = super::next_lane_limit(l, 8, 0.97);
        }
        assert_eq!(l, 2);
        // waiting for the processor: back up, to the automatic lanes
        for _ in 0..10 {
            l = super::next_lane_limit(l, 8, 0.4);
        }
        assert_eq!(l, 8);
        // in between: kept
        assert_eq!(super::next_lane_limit(5, 8, 0.8), 5);
        // no GPU: every lane
        assert_eq!(super::next_lane_limit(8, 8, 0.0), 8);
        // a reading that isn't a number changes nothing; one lane stays one
        assert_eq!(super::next_lane_limit(5, 8, f64::NAN), 5);
        assert_eq!(super::next_lane_limit(1, 1, 0.99), 1);
    }

    #[test]
    fn a_second_card_gets_lanes_of_its_own() {
        assert_eq!(super::auto_lanes(16, 0), 8);
        assert_eq!(super::auto_lanes(16, 4), 12);
        assert_eq!(super::auto_lanes(1, 0), 1);
        assert!(super::auto_lanes(usize::MAX, usize::MAX) <= super::MAX_EXPORT_LANES);
        assert_eq!(super::lanes_for_two_cards(2, (4, 0)), 2, "one card: the setting as it is");
        assert_eq!(super::lanes_for_two_cards(2, (1, 4)), 6, "both cards' turns plus one");
        assert_eq!(super::lanes_for_two_cards(10, (1, 4)), 10, "never fewer than set");
        assert_eq!(super::lanes_for_two_cards(usize::MAX, (usize::MAX, usize::MAX)), usize::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lcc_catalog::Catalog;
    use serde_json::json;

    /// The tokens of the rename language, with their spellings and the export's own: each is in the table the file name
    /// is made by, and the table has nothing else.
    #[test]
    fn the_naming_table_lists_every_rename_token_and_nothing_else() {
        let rename = crate::rename::TemplateKind::Export.tokens();
        let mut wanted: Vec<String> = Vec::new();
        for t in &rename {
            for tag in std::iter::once(&t.tag).chain(t.aliases) {
                let name = tag.trim_start_matches('{').trim_end_matches('}').split(':').next().unwrap_or_default().trim().to_ascii_lowercase();
                if !wanted.contains(&name) {
                    wanted.push(name);
                }
            }
        }
        let listed: Vec<&str> = NAME_TAGS.iter().flat_map(|t| t.tokens.iter().copied()).collect();
        for name in &wanted {
            assert_eq!(listed.iter().filter(|l| *l == name).count(), 1, "{{{name}}} is in the naming table once");
        }
        for name in &listed {
            assert!(wanted.iter().any(|w| w == name), "{{{name}}} is a token of the rename language");
        }
    }

    /// A tag the rename tokens give the photo's value to that the table doesn't list gives nothing, whatever the export
    /// leaves out; a tag nothing knows stays as typed, and a listed one answers as its entry says.
    #[test]
    fn a_naming_tag_missing_from_the_table_gives_nothing() {
        let records = NameRecords { record: Metadata { title: Some("kept".into()), ..Default::default() }, probe: Metadata::default() };
        let without_title: Vec<NameTag> = vec![NameTag { tokens: &["name"], value: NameValue::Own }];
        assert_eq!(name_tag_in(&without_title, "title", &records), Some(String::new()), "known to rename, not to the table: nothing");
        assert_eq!(name_tag_in(&without_title, "typo", &records), None, "known to no one: left as typed");
        assert_eq!(name_tag_in(&without_title, "name", &records), None, "not information: the rename token's");
        assert_eq!(name_tag_override("title", &records), Some("kept".into()), "listed: what the record holds");
        assert_eq!(name_tag_override("city", &records), Some(String::new()), "listed: the record has none");
        assert_eq!(name_tag_override("typo", &records), None);
    }

    fn test_image() -> Rgba8 {
        let mut img = Rgba8::new(96, 64);
        for (i, p) in img.data.iter_mut().enumerate() {
            let (x, y) = (i % 96, i / 96);
            *p = [(x * 2) as u8, (y * 3) as u8, ((x * y) % 255) as u8, 255];
        }
        img
    }

    /// A detailed photo-like image (gradients, texture, edges) of `w × h`.
    fn detailed(w: usize, h: usize) -> Rgba8 {
        let mut img = Rgba8::new(w, h);
        let mut seed = 12345u32;
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                let n = (seed >> 24) as i32 - 128;
                let base = ((x * 255 / w) as i32 + ((y / 40) % 2) as i32 * 60 + (((x as f32 / 9.0).sin() * 30.0) as i32)).clamp(0, 255);
                let c = |o: i32| (base + o + n / 3).clamp(0, 255) as u8;
                img.data[y * w + x] = [c(0), c(-20), c(25), 255];
            }
        }
        img
    }

    /// "Limit file size" made a full encode per step of a binary search (7-8 of a 6000 px
    /// photo). Now at most two: the quality is predicted from the first encode's size.
    #[test]
    fn a_file_size_limit_takes_at_most_two_encodes() {
        let img = detailed(1600, 1100);
        let full = encode_image(&img, &ExportOptions { quality: 90, limit_kb: None, ..Default::default() }).unwrap();
        for share in [0.8, 0.5, 0.3, 0.15] {
            let kb = ((full.len() as f64 * share) / 1024.0) as u32;
            FIT_ENCODES.with(|c| c.set(0));
            let b = encode_image(&img, &ExportOptions { quality: 90, limit_kb: Some(kb), ..Default::default() }).unwrap();
            let n = FIT_ENCODES.with(|c| c.get());
            assert!(b.len() <= kb as usize * 1024, "{} bytes over {kb} KB", b.len());
            assert!(n <= 2, "{n} encodes for {share} of the size");
            // and not much smaller than it may be: the quality is close to the best that fits
            assert!(b.len() as f64 >= kb as f64 * 1024.0 * 0.6, "{} bytes for {kb} KB", b.len());
        }
        // one encode when it fits already
        FIT_ENCODES.with(|c| c.set(0));
        encode_image(&img, &ExportOptions { quality: 90, limit_kb: Some(100_000), ..Default::default() }).unwrap();
        assert_eq!(FIT_ENCODES.with(|c| c.get()), 1);
    }

    /// The old per-call work of a graphic watermark, kept to pin the cached one against: the logo premultiplied (a pixel's
    /// colour times its alpha) and resized.
    fn scaled_logo_the_old_way(logo: &Rgba8, lw: usize, lh: usize) -> lcc_raster::Image<[f32; 4]> {
        let pre: lcc_raster::Image<[f32; 4]> = lcc_raster::Image::from_fn(logo.width, logo.height, |x, y| {
            let p = logo.get(x, y);
            let a = p[3] as f32 / 255.0;
            [p[0] as f32 * a, p[1] as f32 * a, p[2] as f32 * a, a]
        });
        lcc_raster::resample::resize(&pre, lw, lh, lcc_raster::resample::Filter::Mitchell)
    }

    /// [`srgb8_in`] as it was: the matrix built for each colour.
    fn srgb8_in_the_old_way(space: OutputSpace, c: [u8; 3]) -> [u8; 3] {
        if space == OutputSpace::Srgb {
            return c;
        }
        let lin = c.map(lcc_color::transfer::decode_srgb8);
        let m = lcc_color::SRGB.to_space(&space.rgb_space()).to_f32();
        let t = space.trc();
        std::array::from_fn(|i| {
            let v = m[i][0] * lin[0] + m[i][1] * lin[1] + m[i][2] * lin[2];
            (t.encode(v) * 255.0 + 0.5) as u8
        })
    }

    /// A watermark graphic is blended from the same pixels whether its scaled copy is made for the photo or kept from an
    /// earlier one of the size, and a colour converted once for many pixels is the colour converted for each (FX-233).
    #[test]
    fn a_kept_scaled_logo_and_a_converter_made_once_give_what_each_call_made() {
        use std::sync::Arc;
        let dir = lcc_testkit::TempDir::new("wm-scaled-logo");
        let logo = Rgba8::from_fn(97, 61, |x, y| [(x * 2) as u8, (y * 4) as u8, 90, ((x * 5 + y * 3) % 256) as u8]);
        let path = dir.path().join("logo.png").to_string_lossy().into_owned();
        std::fs::write(&path, encode_image(&logo, &ExportOptions { format: ExportFormat::Png, ..Default::default() }).unwrap()).unwrap();
        let held = watermark_logo(&path).expect("the logo reads");
        // sizes: smaller, equal, larger than the logo, and thin (each twice: made, then kept)
        for (lw, lh) in [(31, 20), (97, 61), (200, 126), (7, 1), (1, 9)] {
            let old = scaled_logo_the_old_way(&held, lw, lh);
            let (first, again) = (scaled_logo(&held, lw, lh), scaled_logo(&held, lw, lh));
            assert!(Arc::ptr_eq(&first, &again), "{lw}x{lh}: the second photo of the size has the kept copy");
            for img in [&first, &again] {
                assert_eq!((img.width, img.height), (lw, lh));
                let same = img.data.iter().zip(&old.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits));
                assert!(same && img.data.len() == old.data.len(), "{lw}x{lh}: the kept copy differs from the one made for the photo");
            }
        }
        // another graphic alive at the same time, scaled to a size the first was: its own copy
        let other = Rgba8::from_fn(97, 61, |x, y| [200, (x * 3) as u8, (y * 2) as u8, 255 - ((x + y) % 200) as u8]);
        let other_path = dir.path().join("other.png").to_string_lossy().into_owned();
        std::fs::write(&other_path, encode_image(&other, &ExportOptions { format: ExportFormat::Png, ..Default::default() }).unwrap()).unwrap();
        let other_held = watermark_logo(&other_path).expect("the other logo reads");
        let (mine, theirs) = (scaled_logo(&held, 31, 20), scaled_logo(&other_held, 31, 20));
        let want = scaled_logo_the_old_way(&other_held, 31, 20);
        assert!(!Arc::ptr_eq(&mine, &theirs));
        assert!(theirs.data.iter().zip(&want.data).all(|(a, b)| a.map(f32::to_bits) == b.map(f32::to_bits)), "the other graphic's own pixels");
        // a copy over the kept size is made each time and is the same pixels
        let big = (SCALED_LOGO_KEEP_PX / 2, 3);
        let (a, b) = (scaled_logo(&held, big.0, big.1), scaled_logo(&held, big.0, big.1));
        assert!(!Arc::ptr_eq(&a, &b), "a large copy is not kept");
        assert!(a.data.iter().zip(&b.data).all(|(x, y)| x.map(f32::to_bits) == y.map(f32::to_bits)));
        // the converter: every output space, grey ramp in full and a grid of the cube with its corners
        let spaces = [OutputSpace::Srgb, OutputSpace::DisplayP3, OutputSpace::AdobeRgb, OutputSpace::ProPhoto, OutputSpace::Rec2020];
        for space in spaces {
            let convert = srgb8_converter(space);
            let mut colours: Vec<[u8; 3]> = (0..=255u8).map(|v| [v, v, v]).collect();
            for r in (0..=255u8).step_by(15) {
                for g in (0..=255u8).step_by(15) {
                    for b in (0..=255u8).step_by(15) {
                        colours.push([r, g, b]);
                    }
                }
            }
            colours.extend([[255, 255, 255], [0, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255], [1, 254, 128]]);
            for c in colours {
                let old = srgb8_in_the_old_way(space, c);
                assert_eq!(convert(c), old, "{space:?} {c:?}");
                assert_eq!(srgb8_in(space, c), old, "{space:?} {c:?}");
            }
        }
    }

    /// A watermark graphic that changes on disk is drawn as the new one, not as the scaled copy kept of the old (FX-233),
    /// and the same graphic at two sizes of photo is drawn at each size.
    #[test]
    fn a_changed_watermark_graphic_is_not_drawn_from_the_copy_kept_of_the_old_one() {
        let dir = lcc_testkit::TempDir::new("wm-changed-logo");
        let write = |name: &str, tint: u8, at: u64| {
            let logo = Rgba8::from_fn(40, 30, |x, y| [tint, (x * 6) as u8, (y * 8) as u8, 200]);
            let path = dir.path().join(name);
            std::fs::write(&path, encode_image(&logo, &ExportOptions { format: ExportFormat::Png, ..Default::default() }).unwrap()).unwrap();
            // (the file cache tells a changed file by its time: set it, as a coarse clock might not)
            let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
            file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000 + at)).unwrap();
            path.to_string_lossy().into_owned()
        };
        let drawn = |path: &str, w: usize, h: usize| {
            let wm = Watermark { image: path.into(), image_width: 0.3, opacity: 0.9, target: Some(OutputSpace::DisplayP3), ..Default::default() };
            let mut img = Rgba8::from_fn(w, h, |x, y| [(x % 200) as u8, (y % 190) as u8, 30, 255]);
            draw_watermark(&mut img, &wm);
            img
        };
        let live = write("live.png", 10, 1);
        let before = drawn(&live, 400, 300);
        assert!(before == drawn(&live, 400, 300), "the same graphic at the same size draws the same twice");
        // the file changes (a new tint, a new time): the next photo shows the new graphic
        write("live.png", 240, 2);
        let after = drawn(&live, 400, 300);
        let fresh = drawn(&write("fresh.png", 240, 3), 400, 300);
        assert!(after != before, "the changed graphic shows");
        assert!(after == fresh, "as a graphic that was never kept would draw it");
        // another size of photo draws at its own size
        let small = drawn(&live, 200, 150);
        assert!(small == drawn(&write("fresh2.png", 240, 4), 200, 150));
    }

    /// An 8-bit render the encoder owns is sharpened, watermarked and packed in its own allocation, not copied for each
    /// (FX-234): the pixels are where they were, and what is written is what the borrowed render gives.
    #[test]
    fn an_owned_render_is_finished_and_packed_where_it_is() {
        let marked = ExportOptions { watermark: Some(Watermark { text: "W".into(), size: 0.3, ..Default::default() }), ..Default::default() };
        let sharpened = ExportOptions { sharpen: SharpenFor::Screen, ..Default::default() };
        let canvas = |w: usize, h: usize| Rgba8::from_fn(w, h, |x, y| [(x * 9 % 251) as u8, (y * 13 % 241) as u8, ((x ^ y) * 5 % 255) as u8, 255]);
        for o in [&marked, &sharpened] {
            let img = canvas(40, 30);
            let before = img.data.as_ptr();
            let Cow::Owned(done) = finish_8bit(Cow::Owned(img.clone()), o) else { panic!("finishing makes an owned image") };
            let owned_in = canvas(40, 30);
            let at = owned_in.data.as_ptr();
            let Cow::Owned(done_in_place) = finish_8bit(Cow::Owned(owned_in), o) else { panic!("finishing makes an owned image") };
            assert_eq!(done_in_place.data.as_ptr(), at, "an owned render is drawn on where it is");
            assert!(done_in_place == done, "the same pixels as a copy of the render finished");
            // a borrowed render is left as it was, and the finished copy is another allocation
            let Cow::Owned(copy) = finish_8bit(Cow::Borrowed(&img), o) else { panic!("finishing makes an owned image") };
            assert!(img == canvas(40, 30) && copy != img && copy.data.as_ptr() != before);
            assert!(copy == done);
        }
        // packing RGB: the same bytes owned or borrowed, from the same allocation when owned
        for (w, h) in [(0, 0), (1, 1), (3, 1), (1, 5), (7, 3)] {
            let img = canvas(w, h);
            let want: Vec<u8> = img.data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            assert_eq!(rgb_of(Cow::Borrowed(&img)), want, "{w}x{h} borrowed");
            let at = img.data.as_ptr();
            let packed = rgb_of(Cow::Owned(img));
            assert_eq!(packed, want, "{w}x{h} owned");
            assert!(w * h == 0 || std::ptr::eq(packed.as_ptr(), at.cast::<u8>()), "{w}x{h}: packed in the render's allocation");
        }
    }

    /// Every file an 8-bit render makes is the same bytes whether the encoder borrows the render or owns it (FX-234), for
    /// opaque and transparent renders, with and without sharpening and a watermark.
    #[test]
    fn an_owned_render_encodes_to_the_file_a_borrowed_one_does() {
        let canvas = |opaque: bool| {
            Rgba8::from_fn(53, 29, |x, y| {
                [(x * 9 % 251) as u8, (y * 13 % 241) as u8, ((x ^ y) * 5 % 255) as u8, if opaque || (x + y) % 3 != 0 { 255 } else { 90 }]
            })
        };
        let marks = [None, Some(Watermark { text: "W".into(), size: 0.3, ..Default::default() })];
        for format in [ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp, ExportFormat::Jpeg, ExportFormat::Psd] {
            for (webp_lossless, opaque, watermark, sharpen) in [
                (true, true, None, SharpenFor::None),
                (false, true, marks[1].clone(), SharpenFor::None),
                (true, false, None, SharpenFor::Screen),
                (false, false, marks[1].clone(), SharpenFor::Matte),
                (true, true, marks[1].clone(), SharpenFor::Glossy),
            ] {
                let o = ExportOptions { format, webp_lossless, watermark, sharpen, ..Default::default() };
                let img = canvas(opaque);
                let borrowed = encode_8bit(Cow::Borrowed(&img), &o, None, &never_cancelled).unwrap();
                let owned = encode_8bit(Cow::Owned(img.clone()), &o, None, &never_cancelled).unwrap();
                assert!(borrowed == owned, "{format:?} lossless={webp_lossless} opaque={opaque} mark={} {sharpen:?}", o.watermark.is_some());
                assert!(!borrowed.0.is_empty());
                assert!(img == canvas(opaque), "the borrowed render is untouched");
            }
        }
    }

    /// A cancel made while a file-size fit encodes ends the photo before its next full-size encode, not after it (FX-219):
    /// the fit makes up to two encodes of a large photo, each a long call that can't itself be interrupted.
    #[test]
    fn a_cancel_between_the_encodes_of_a_file_size_fit_stops_the_photo() {
        let img = detailed(1600, 1100);
        let full = encode_image(&img, &ExportOptions { quality: 90, limit_kb: None, ..Default::default() }).unwrap();
        // a limit the first encode misses, so that a second one follows
        let o = ExportOptions { quality: 90, limit_kb: Some((full.len() as f64 * 0.3 / 1024.0) as u32), ..Default::default() };
        FIT_ENCODES.with(|c| c.set(0));
        encode_8bit(Cow::Borrowed(&img), &o, None, &never_cancelled).unwrap();
        assert_eq!(FIT_ENCODES.with(|c| c.get()), 2, "not cancelled: the fit needs its second encode");
        // the cancel arrives while the first encode runs (the check sees the count the encode made)
        FIT_ENCODES.with(|c| c.set(0));
        let seen = || if FIT_ENCODES.with(|c| c.get()) >= 1 { Err(CANCELLED.to_string()) } else { Ok(()) };
        assert_eq!(encode_8bit(Cow::Borrowed(&img), &o, None, &seen).map(|(b, _)| b.len()), Err(CANCELLED.to_string()));
        assert_eq!(FIT_ENCODES.with(|c| c.get()), 1, "no second encode after the cancel");
    }

    /// The limit holds for a gain map JPEG too (it used to only switch to 4:2:0), in at most two
    /// encodes of the primary image and one of the gain map.
    #[test]
    fn a_gain_map_jpeg_fits_the_file_size_limit() {
        let sdr = detailed(1200, 800);
        let hdr = DeepImage {
            width: 1200,
            height: 800,
            space: OutputSpace::Srgb,
            samples: DeepSamples::F32(
                sdr.data
                    .iter()
                    .flat_map(|p| {
                        let l = |v: u8| lcc_pipeline::OutputTrc::Srgb.decode(v as f32 / 255.0);
                        let g = if p[0] > 200 { 3.0 } else { 1.0 };
                        [l(p[0]) * g, l(p[1]) * g, l(p[2]) * g]
                    })
                    .collect(),
            ),
        };
        let o = ExportOptions { quality: 90, hdr: true, ..Default::default() };
        let free = encode_gain_map_jpeg(&sdr, &hdr, &o, None).unwrap();
        let kb = (free.len() as f64 * 0.5 / 1024.0) as u32;
        FIT_ENCODES.with(|c| c.set(0));
        let b = encode_gain_map_jpeg(&sdr, &hdr, &ExportOptions { limit_kb: Some(kb), ..o }, None).unwrap();
        assert!(b.len() <= kb as usize * 1024, "{} bytes over {kb} KB", b.len());
        assert!(FIT_ENCODES.with(|c| c.get()) <= 2);
        assert!(lcc_codecs::gainmap::read_jpeg(&b).is_some(), "still a gain map JPEG");
    }

    /// The gain map's linear SDR (a table of the 256 levels) is each sample decoded on its own.
    #[test]
    fn the_linear_sdr_table_is_exact() {
        let img = Rgba8::from_fn(23, 11, |x, y| [(x * 11) as u8, (y * 23) as u8, ((x + y) * 7) as u8, 255]);
        for space in [OutputSpace::Srgb, OutputSpace::AdobeRgb, OutputSpace::ProPhoto, OutputSpace::Rec2020] {
            let trc = space.trc();
            let lin = linear_of_8bit(&img, trc);
            assert_eq!(lin.len(), img.data.len());
            for (p, l) in img.data.iter().zip(&lin) {
                for c in 0..3 {
                    assert_eq!(l[c].to_bits(), trc.decode(p[c] as f32 / 255.0).to_bits(), "{space:?}");
                }
            }
        }
    }

    /// A batch's lanes come from the setting (the environment's override aside), never more than
    /// the batch has photos.
    #[test]
    fn export_lanes_follow_the_setting() {
        if lcc_brand::env("EXPORT_LANES").is_some() {
            return;
        }
        set_export_lanes(Some(3));
        assert_eq!(export_lanes_override(), Some(3));
        assert_eq!(export_parallelism(10), 3);
        assert_eq!(export_parallelism(2), 2);
        set_export_lanes(Some(10_000));
        assert_eq!(export_parallelism(1000), MAX_EXPORT_LANES);
        set_export_lanes(None);
        assert_eq!(export_lanes_override(), None);
        assert!(export_parallelism(1000) >= 1);
    }

    /// Issue #1670: removing a redundant alpha channel preserves samples and metadata.
    #[test]
    fn opaque_eight_bit_exports_are_rgb() {
        let img = test_image();
        let metadata = Metadata { copyright: Some("Synthetic export test".into()), ..Default::default() };
        for format in [ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp] {
            for compression in [TiffCompression::None, TiffCompression::Lzw, TiffCompression::Deflate, TiffCompression::PackBits] {
                let options = ExportOptions { format, tiff_compression: compression, webp_lossless: true, ..Default::default() };
                let bytes = encode_with_metadata(&img, &options, Some(&metadata)).unwrap();
                let decoded = lcc_codecs::decode(&bytes, Default::default()).unwrap();
                assert!(!decoded.has_alpha, "{format:?}/{compression:?} must be RGB");
                assert_eq!((decoded.width, decoded.height, decoded.bit_depth), (96, 64, 8));
                assert_eq!(decoded.to_srgb8().data, img.data, "{format:?}/{compression:?} pixels");
                assert_eq!(decoded.icc.as_deref(), Some(icc::write_named(NamedSpace::Srgb).as_slice()));
                assert!(decoded.xmp.as_deref().unwrap_or_default().contains("Synthetic export test"));
                if format == ExportFormat::Png {
                    assert_eq!(bytes[25], 2, "PNG IHDR declares RGB");
                }
                if format != ExportFormat::Tiff {
                    break;
                }
            }
        }
    }

    #[test]
    fn eight_bit_exports_preserve_real_alpha() {
        let mut img = test_image();
        img.data[0][3] = 128;
        for format in [ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp] {
            let bytes = encode_image(&img, &ExportOptions { format, webp_lossless: true, ..Default::default() }).unwrap();
            let decoded = lcc_codecs::decode(&bytes, Default::default()).unwrap();
            assert!(decoded.has_alpha, "{format:?} must retain real alpha");
            assert_eq!(decoded.to_srgb8().data, img.data, "{format:?} samples");
        }
    }

    /// WebP is lossy at the export quality unless Lossless is on (#1482): smaller than the lossless file, close to
    /// the picture, with its profile and transparency; a build without the encoder writes lossless.
    #[test]
    fn webp_exports_lossy_at_the_quality_or_lossless() {
        let mut img = test_image();
        let lossless = encode_image(&img, &ExportOptions { format: ExportFormat::Webp, webp_lossless: true, ..Default::default() }).unwrap();
        let o = ExportOptions { format: ExportFormat::Webp, quality: 80, ..Default::default() };
        assert_eq!(o.webp_lossy(), lcc_codecs::WEBP_LOSSY);
        let lossy = encode_image(&img, &o).unwrap();
        let d = lcc_codecs::decode(&lossy, Default::default()).unwrap();
        assert_eq!((d.width, d.height), (96, 64));
        assert_eq!(d.icc.as_deref(), Some(icc::write_named(NamedSpace::Srgb).as_slice()));
        if lcc_codecs::WEBP_LOSSY {
            assert!(lossy.len() < lossless.len(), "{} vs {}", lossy.len(), lossless.len());
            let got = d.to_srgb8();
            let err = got.data.iter().zip(&img.data).map(|(a, b)| (a[0] as i32 - b[0] as i32).abs()).sum::<i32>() as f64 / got.data.len() as f64;
            assert!(err < 8.0, "mean error {err}");
        } else {
            assert_eq!(d.to_srgb8().data, img.data, "lossless without the encoder");
        }
        img.data[0][3] = 128;
        let d = lcc_codecs::decode(&encode_image(&img, &o).unwrap(), Default::default()).unwrap();
        assert!(d.has_alpha, "transparency kept");
    }

    /// Issue #2976: on a transparent area of an export that keeps alpha, the watermark composites
    /// over it and raises the alpha, so it shows; opaque pixels blend as before.
    #[test]
    fn watermark_shows_over_transparency() {
        let wm = Watermark { text: "LC".into(), size: 0.3, opacity: 1.0, shadow: false, color: [255, 255, 255], ..Default::default() };
        let mut clear = Rgba8::from_fn(200, 100, |_, _| [0, 0, 0, 0]);
        draw_watermark(&mut clear, &wm);
        let marked: Vec<&[u8; 4]> = clear.data.iter().filter(|p| p[3] > 0).collect();
        assert!(!marked.is_empty(), "the mark raises the alpha");
        assert!(marked.iter().all(|p| p[0] == 255 && p[1] == 255 && p[2] == 255), "in its own colour, not faded towards black");
        assert!(marked.iter().any(|p| p[3] == 255));
        let mut opaque = Rgba8::from_fn(200, 100, |_, _| [0, 0, 0, 255]);
        draw_watermark(&mut opaque, &wm);
        assert!(opaque.data.iter().all(|p| p[3] == 255));
        let lit = |i: &Rgba8| i.data.iter().filter(|p| p[0] > 128).count();
        assert!(lit(&opaque) > 0);
        // straight-alpha deep images: the plane is raised the same way
        let mut deep = DeepImage { width: 200, height: 100, space: OutputSpace::Srgb, samples: DeepSamples::U16(vec![0; 200 * 100 * 3]) };
        let mut alpha = Plane::new(200, 100);
        draw_watermark_deep_over(&mut deep, Some(&mut alpha), &wm, 1.0);
        assert!(alpha.data.iter().any(|&a| a > 0.99) && alpha.data.contains(&0.0));
    }

    /// The deep watermark path is clipped to the samples it has: a buffer shorter than `width × height × 3` (empty,
    /// cut mid-pixel, or one sample short) is marked as far as it goes, never indexed past its end; a full buffer
    /// is still marked.
    #[test]
    fn deep_watermark_survives_a_sample_buffer_shorter_than_its_size() {
        let wm = Watermark { text: "LC".into(), size: 0.3, opacity: 1.0, shadow: false, color: [255, 255, 255], ..Default::default() };
        let (w, h) = (200usize, 100usize);
        let full = w * h * 3;
        for len in [0, 1, 2, 3, full / 2, full / 2 + 1, full - 2, full - 1, full] {
            let mut u16s = DeepImage { width: w, height: h, space: OutputSpace::Srgb, samples: DeepSamples::U16(vec![0; len]) };
            draw_watermark_deep(&mut u16s, &wm);
            let mut f32s = DeepImage { width: w, height: h, space: OutputSpace::Srgb, samples: DeepSamples::F32(vec![0.0; len]) };
            draw_watermark_deep(&mut f32s, &wm);
            let (len16, marked16) = match &u16s.samples {
                DeepSamples::U16(v) => (v.len(), v.iter().any(|&s| s > 0)),
                DeepSamples::F32(v) => (v.len(), false),
            };
            let (len32, marked32) = match &f32s.samples {
                DeepSamples::F32(v) => (v.len(), v.iter().any(|&s| s > 0.0)),
                DeepSamples::U16(v) => (v.len(), false),
            };
            assert_eq!((len16, len32), (len, len), "the buffers keep their length");
            if len == full {
                assert!(marked16 && marked32, "a full buffer is marked");
            }
        }
        // a transparent area too (the alpha plane is a separate buffer)
        let mut short = DeepImage { width: w, height: h, space: OutputSpace::Srgb, samples: DeepSamples::U16(vec![0; full / 3]) };
        let mut alpha = Plane::new(w, h);
        draw_watermark_deep_over(&mut short, Some(&mut alpha), &wm, 1.0);
    }

    /// A size limit can cut the quality far below the requested one, so each file says what it
    /// settled on; without a limit the file is written at the requested quality and says nothing.
    #[test]
    fn a_size_limit_reports_the_quality_it_settled_on() {
        let img = test_image();
        let full = encode_image(&img, &ExportOptions { quality: 90, ..Default::default() }).unwrap();
        let kb = (full.len() / 1024 / 3).max(2) as u32;
        let (bytes, q) =
            encode_8bit(Cow::Borrowed(&img), &ExportOptions { quality: 90, limit_kb: Some(kb), ..Default::default() }, None, &never_cancelled)
                .unwrap();
        assert!(bytes.len() <= kb as usize * 1024);
        assert!(q.is_some_and(|q| (1..90).contains(&q)), "{q:?}");
        let (_, roomy) =
            encode_8bit(Cow::Borrowed(&img), &ExportOptions { quality: 90, limit_kb: Some(u32::MAX), ..Default::default() }, None, &never_cancelled)
                .unwrap();
        assert_eq!(roomy, Some(90), "a limit that changed nothing keeps the requested quality");
        let (_, plain) = encode_8bit(Cow::Borrowed(&img), &ExportOptions { quality: 90, ..Default::default() }, None, &never_cancelled).unwrap();
        assert_eq!(plain, None);
        let (_, png) = encode_8bit(
            Cow::Borrowed(&img),
            &ExportOptions { format: ExportFormat::Png, limit_kb: Some(kb), ..Default::default() },
            None,
            &never_cancelled,
        )
        .unwrap();
        assert_eq!(png, None, "only JPEG has a quality to report");
    }

    #[test]
    fn a_size_limit_is_tight_below_half_a_bit_per_pixel() {
        assert!(size_limit_is_tight(1024, 5152 * 7728), "1 MB over 40 MP is about 0.2 bits per pixel");
        assert!(!size_limit_is_tight(1024, 1365 * 2048), "about 3 bits per pixel");
        assert!(!size_limit_is_tight(1024, 0));
        assert!(size_limit_is_tight(0, 1000));
    }

    #[test]
    fn hdr_jpeg_size_limit_respected() {
        let img = Rgba8::from_fn(256, 192, |x, y| {
            let n = (x as u32).wrapping_mul(73856093) ^ (y as u32).wrapping_mul(19349663);
            [n as u8, (n >> 8) as u8, (n >> 16) as u8, 255]
        });
        let hdr = DeepImage {
            width: img.width,
            height: img.height,
            space: OutputSpace::Srgb,
            samples: DeepSamples::F32(img.data.iter().flat_map(|p| p[..3].iter().map(|v| lcc_color::transfer::decode_srgb8(*v) * 4.0)).collect()),
        };
        let opts = ExportOptions { hdr: true, quality: 100, limit_kb: Some(u32::MAX), ..Default::default() };
        let full = encode_gain_map_jpeg(&img, &hdr, &opts, None).unwrap();
        let kb = (full.len() / 2048) as u32;
        let (limited, q) =
            encode_gain_map_with_quality(Cow::Borrowed(&img), &hdr, &ExportOptions { limit_kb: Some(kb), ..opts.clone() }, None, &never_cancelled)
                .unwrap();
        assert!(limited.len() <= kb as usize * 1024, "{} bytes exceeds {kb} KB", limited.len());
        assert!(q.is_some_and(|q| q < 100), "the limit lowered the quality: {q:?}");
        let decoded = lcc_codecs::gainmap::read_jpeg(&limited).unwrap();
        assert!(decoded.meta.alternate_headroom > 1.0, "the gain map must survive size limiting");
        let impossible = encode_gain_map_jpeg(&img, &hdr, &ExportOptions { limit_kb: Some(1), ..opts }, None);
        assert!(impossible.is_err_and(|e| e.contains("cannot fit within 1 KB")));
    }

    /// A `w` x `h` HDR JPEG of one flat picture with a patch in the middle: `sdr` (8-bit codes) and `hdr` (linear) are
    /// (surround, patch), in the output space `space`.
    fn patch_jpeg(space: OutputSpace, sdr: ([u8; 3], [u8; 3]), hdr: ([f32; 3], [f32; 3])) -> Vec<u8> {
        let inside = |x: usize, y: usize| (24..40).contains(&x) && (24..40).contains(&y);
        let img = Rgba8::from_fn(64, 64, |x, y| {
            let [r, g, b] = if inside(x, y) { sdr.1 } else { sdr.0 };
            [r, g, b, 255]
        });
        let samples = (0..64 * 64).flat_map(|i| if inside(i % 64, i / 64) { hdr.1 } else { hdr.0 }).collect();
        let deep = DeepImage { width: 64, height: 64, space, samples: DeepSamples::F32(samples) };
        let o = ExportOptions { hdr: true, quality: 95, color_space: space, ..Default::default() };
        encode_gain_map_jpeg(&img, &deep, &o, None).unwrap()
    }

    /// A highlight that is nearly white in the SDR picture and strongly red in HDR stays red: the map holds one gain
    /// per colour (a single brightness gain brings it back pale pink).
    #[test]
    fn an_hdr_jpeg_keeps_the_colour_of_a_saturated_highlight() {
        use lcc_codecs::gainmap;
        for space in [OutputSpace::Srgb, OutputSpace::DisplayP3] {
            let red = [4.0, 0.2, 0.15];
            let bytes = patch_jpeg(space, ([128, 128, 128], [255, 232, 232]), ([0.216, 0.216, 0.216], red));
            let gm = gainmap::read_jpeg(&bytes).unwrap();
            assert_eq!((gm.gain.channels, gm.gain.width, gm.gain.height), (3, 32, 32), "{space:?}");
            let d = lcc_codecs::decode(&bytes, lcc_codecs::DecodeOptions::default()).unwrap();
            let mut lin = d.image.data.clone();
            gainmap::apply(&mut lin, 64, 64, &gm.gain, &gm.meta, 1.0).unwrap();
            let got = lin[32 * 64 + 32];
            for c in 0..3 {
                assert!((got[c] - red[c]).abs() <= 0.05 + 0.05 * red[c], "{space:?}: {got:?}, not {red:?}");
            }
        }
    }

    /// A channel that is black in SDR but not in HDR has a gain of about five stops, in a picture that reaches
    /// twice SDR white (one stop): the headroom says one stop, or screens with less than five show it too dark.
    #[test]
    fn an_hdr_jpegs_headroom_never_exceeds_the_hdr_peak() {
        let bytes = patch_jpeg(OutputSpace::Srgb, ([188, 0, 0], [255, 255, 255]), ([0.5, 0.5, 0.0], [2.0, 2.0, 2.0]));
        let gm = lcc_codecs::gainmap::read_jpeg(&bytes).unwrap();
        assert!(gm.meta.max[1] > 4.0, "the case has a large gain: {:?}", gm.meta.max);
        assert!((gm.meta.alternate_headroom - 1.0).abs() < 1e-3, "headroom {}", gm.meta.alternate_headroom);
    }

    /// With a file size limit the gain map is compressed more, so the picture keeps the room: the map is smaller than
    /// without a limit even when the limit is generous, and a saturated highlight still comes back in its colour.
    #[test]
    fn a_file_size_limit_compresses_the_gain_map_more() {
        use lcc_codecs::gainmap;
        // noise in both renditions (a flat map compresses to nothing at any quality), with a red patch in the middle
        let noise = |i: usize| (i as u32).wrapping_mul(2_654_435_761) >> 24;
        let inside = |i: usize| (48..80).contains(&(i % 128)) && (48..80).contains(&(i / 128));
        let red = [4.0, 0.2, 0.15];
        let img = Rgba8::from_fn(128, 128, |x, y| if inside(y * 128 + x) { [255, 232, 232, 255] } else { [128, 128, 128, 255] });
        let samples = (0..128 * 128).flat_map(|i| if inside(i) { red } else { [0, 1, 2].map(|c| 0.2 + noise(i * 3 + c) as f32 / 255.0) }).collect();
        let deep = DeepImage { width: 128, height: 128, space: OutputSpace::Srgb, samples: DeepSamples::F32(samples) };
        let free = ExportOptions { hdr: true, quality: 92, ..Default::default() };
        let limited = ExportOptions { limit_kb: Some(10_000), ..free.clone() };
        let [a, b] = [free, limited].map(|o| encode_gain_map_jpeg(&img, &deep, &o, None).unwrap());
        // the gain map is the file's last picture
        let map_len = |f: &[u8]| f.len() - f.windows(3).rposition(|w| w == [0xFF, 0xD8, 0xFF]).unwrap();
        assert!(map_len(&b) * 5 < map_len(&a) * 4, "map of {} bytes with a limit, {} without", map_len(&b), map_len(&a));
        let gm = gainmap::read_jpeg(&b).unwrap();
        let mut lin = lcc_codecs::decode(&b, lcc_codecs::DecodeOptions::default()).unwrap().image.data;
        gainmap::apply(&mut lin, 128, 128, &gm.gain, &gm.meta, 1.0).unwrap();
        let got = lin[64 * 128 + 64];
        for c in 0..3 {
            assert!((got[c] - red[c]).abs() <= 0.1 + 0.1 * red[c], "{got:?}, not {red:?}");
        }
    }

    fn gain_map_pair(w: usize, h: usize) -> (Rgba8, DeepImage) {
        // a grey ramp with a bright patch that is 4 × as bright in HDR
        let img = Rgba8::from_fn(w, h, |x, _| {
            let v = if x > w * 3 / 4 { 230 } else { (x * 200 / w) as u8 };
            [v, v, v, 255]
        });
        let hdr = DeepImage {
            width: img.width,
            height: img.height,
            space: OutputSpace::Srgb,
            samples: DeepSamples::F32(
                img.data
                    .iter()
                    .flat_map(|p| {
                        let g = if p[0] > 200 { 4.0 } else { 1.0 };
                        [0; 3].map(|i| lcc_color::transfer::decode_srgb8(p[i]) * g)
                    })
                    .collect(),
            ),
        };
        (img, hdr)
    }

    /// `hdrMode: gainMap` writes an SDR base with an ISO 21496-1 gain map for AVIF and JPEG XL;
    /// the gain map rebuilds the HDR rendition from the base as written.
    #[test]
    fn gain_map_avif_and_jxl_carry_the_hdr_rendition() {
        use lcc_codecs::gainmap::{self, FileGainMap};
        let (img, hdr) = gain_map_pair(96, 64);
        let readers: [(ExportFormat, fn(&[u8]) -> Option<FileGainMap>); 2] =
            [(ExportFormat::Avif, gainmap::read_avif), (ExportFormat::Jxl, gainmap::read_jxl)];
        for (format, read) in readers {
            let o = ExportOptions { format, hdr: true, hdr_mode: HdrMode::GainMap, quality: 95, ..Default::default() };
            assert!(o.gain_map() && o.hdr_output(), "{format:?}");
            assert_eq!((o.effective_depth(), o.effective_space()), (OutputDepth::U8, OutputSpace::Srgb));
            let (bytes, limit_quality) = encode_gain_map_file(Cow::Borrowed(&img), &hdr, &o, None, &never_cancelled).unwrap();
            assert!(limit_quality.is_none(), "no file size limit for {format:?}");
            // an ordinary SDR image of the format to every reader
            let d = lcc_codecs::decode(&bytes, lcc_codecs::DecodeOptions::default()).unwrap();
            let want = if format == ExportFormat::Avif { lcc_codecs::Format::Avif } else { lcc_codecs::Format::Jxl };
            assert_eq!(d.format, want);
            let shown: Vec<u8> = d.to_srgb8().data.iter().flat_map(|p| [p[0], p[1], p[2]]).collect();
            let diff: f64 =
                shown.iter().zip(img.data.iter().flat_map(|p| p[..3].iter())).map(|(&a, &b)| (f64::from(a) - f64::from(b)).abs()).sum::<f64>()
                    / shown.len() as f64;
            assert!(diff < 4.0, "{format:?}: base mean difference {diff}");
            // applied to the decoded base, the map brings the highlight back to 4 × white
            let gm = read(&bytes).unwrap_or_else(|| panic!("{format:?}: the gain map is found"));
            assert!(gm.meta.alternate_headroom > 1.9, "{format:?}: {}", gm.meta.alternate_headroom);
            let mut lin: Vec<[f32; 3]> = d.image.data.iter().map(|p| [p[0], p[1], p[2]]).collect();
            gainmap::apply(&mut lin, img.width, img.height, &gm.gain, &gm.meta, 1.0).unwrap();
            let at = |x: usize| lin[x][1];
            assert!(
                (at(img.width * 7 / 8) / lcc_color::transfer::decode_srgb8(230) / 4.0 - 1.0).abs() < 0.12,
                "{format:?}: highlight {}",
                at(img.width * 7 / 8)
            );
            let mid = (img.width / 4 * 200 / img.width) as u8;
            assert!((at(img.width / 4) / lcc_color::transfer::decode_srgb8(mid) - 1.0).abs() < 0.08, "{format:?}: midtone {}", at(img.width / 4));
            // the default stays one HDR image
            let single = ExportOptions { format, hdr: true, ..Default::default() };
            assert!(!single.gain_map() && single.hdr_output());
            assert_eq!((single.effective_depth(), single.effective_space()), (OutputDepth::F32Hdr, OutputSpace::Rec2020));
        }
    }

    /// Every writer asks the one rule whether it may name this app.
    #[test]
    fn only_a_custom_selection_without_software_names_no_app() {
        let with = |metadata, groups: &[MetadataGroup]| ExportOptions { metadata, metadata_fields: MetadataFields::of(groups), ..Default::default() };
        for policy in [MetadataPolicy::All, MetadataPolicy::AllExceptCamera, MetadataPolicy::Copyright, MetadataPolicy::None] {
            assert!(with(policy, &[]).names_the_app(), "{policy:?}");
        }
        assert!(!with(MetadataPolicy::Custom, &[]).names_the_app());
        assert!(!with(MetadataPolicy::Custom, &[MetadataGroup::Camera]).names_the_app());
        assert!(with(MetadataPolicy::Custom, &[MetadataGroup::Software]).names_the_app());
    }

    /// Names a case- and normalisation-insensitive volume takes for one compare as one, and others don't.
    #[test]
    fn taken_names_fold_as_a_volume_does() {
        for (a, b) in [
            ("a/Stra\u{df}e.jpg", "a/STRASSE.jpg"),
            ("STRA\u{1e9e}E", "strasse"),
            ("\u{3bf}\u{3b4}\u{3cc}\u{3c2}", "\u{39f}\u{394}\u{38c}\u{3a3}"),
            ("\u{17f}un", "Sun"),
            ("\u{c9}t\u{e9}", "e\u{301}te\u{301}"),
        ] {
            assert_eq!(TakenNames::key(a), TakenNames::key(b), "{a} and {b}");
        }
        assert_ne!(TakenNames::key("Strase"), TakenNames::key("Stra\u{df}e"));
        assert_ne!(TakenNames::key("ete"), TakenNames::key("\u{e9}t\u{e9}"));
    }

    /// The size a file is copied from instead of read: at it and above it, not one byte below.
    #[test]
    fn an_original_is_copied_from_the_threshold_up() {
        let dir = lcc_testkit::TempDir::new("copies-original");
        let file = dir.path().join("o.bin");
        let path = file.to_string_lossy().into_owned();
        for (len, copied) in [(ORIGINAL_COPY_FROM - 1, false), (ORIGINAL_COPY_FROM, true), (ORIGINAL_COPY_FROM + 1, true)] {
            std::fs::File::create(&file).unwrap().set_len(len).unwrap();
            assert_eq!(copies_original(&path, false, false, false), copied, "{len}");
            // never when the host reads it, when it becomes a DNG or when its location is checked
            assert!(!copies_original(&path, true, false, false) && !copies_original(&path, false, true, false));
            assert!(!copies_original(&path, false, false, true));
        }
    }

    /// A source that changes size while it is being read is refused, shorter as well as longer.
    #[test]
    fn a_source_that_changes_size_while_read_is_refused() {
        let dir = lcc_testkit::TempDir::new("source-changes");
        let file = dir.path().join("o.bin");
        let path = file.to_string_lossy().into_owned();
        let len = 3 * SOURCE_READ_CHUNK;
        for (now, why) in [(SOURCE_READ_CHUNK + 1, "got shorter"), (len + 1, "grew")] {
            std::fs::File::create(&file).unwrap().set_len(len).unwrap();
            let chunks = std::cell::Cell::new(0);
            let got = read_source_file(&path, &|| {
                chunks.set(chunks.get() + 1);
                if chunks.get() == 2 {
                    std::fs::OpenOptions::new().write(true).open(&file).unwrap().set_len(now).unwrap();
                }
                Ok(())
            });
            let err = got.map(|b| b.len()).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
        std::fs::File::create(&file).unwrap().set_len(len).unwrap();
        assert_eq!(read_source_file(&path, &|| Ok(())).map(|b| b.len() as u64), Ok(len));
    }

    /// A FIFO in place of the photo of an Original export is refused, not waited on.
    #[cfg(unix)]
    #[test]
    fn a_fifo_as_the_source_of_an_original_export_is_refused() {
        let dir = lcc_testkit::TempDir::new("lc-fifo-source");
        let fifo = dir.join("pipe.nef");
        if !lcc_testkit::make_fifo(&fifo) {
            lcc_testkit::skip!(System, "mkfifo is not available");
            return;
        }
        let path = fifo.to_string_lossy().into_owned();
        let e = lcc_testkit::within(20, move || read_source_file(&path, &|| Ok(())).map(|b| b.len())).expect("a FIFO must not be opened");
        assert!(e.unwrap_err().contains("not a regular file"));
    }

    /// A movie or a large Original longer than what is sent in one piece is an error that says which it is, never a cut
    /// file. (A sparse file: it is refused on its length, before anything is read.)
    #[test]
    fn contents_longer_than_the_limit_are_refused() {
        let dir = lcc_testkit::TempDir::new("contents-limit");
        let file = dir.path().join("big.bin");
        std::fs::File::create(&file).unwrap().set_len(MAX_MOVIE_IN_MEMORY + 1).unwrap();
        let of = |body| Exported {
            file_name: "big.bin".into(),
            body,
            width: 1,
            height: 1,
            sidecars: Vec::new(),
            gpu_fallback: None,
            limit_quality: None,
            warnings: Vec::new(),
        };
        let len = MAX_MOVIE_IN_MEMORY + 1;
        let copy = of(ExportedBody::Copy { src: file.to_string_lossy().into_owned(), len });
        let err = copy.contents().map(|b| b.len()).unwrap_err();
        assert!(err.contains("the file is 2048 MB"), "{err}");
        // (the movie's temporary file is removed when this is dropped)
        let movie = of(ExportedBody::Movie { file: crate::export_video::TempFile(file), len });
        let err = movie.contents().map(|b| b.len()).unwrap_err();
        assert!(err.contains("the movie is 2048 MB"), "{err}");
    }

    /// Each choice option in the table is checked by the `parse` its reader uses, so a value the check takes is
    /// read as that value (never the default instead), and what the check refuses the reader would
    /// not have read either; the held values of the same options survive `to_json`, the check and
    /// `from_json`.
    #[test]
    fn every_choice_option_is_checked_by_its_readers_parse() {
        use serde_json::json;
        let check = |p: &serde_json::Value| ExportOptions::validate_as("app.export", p, None);
        let read = |k: &str, v: &str| {
            let p = if k == "fit" { json!({"width": 100, "height": 50, k: v}) } else { json!({k: v}) };
            let o = ExportOptions::from_json(&p);
            match k {
                "destinationMode" => format!("{:?}", o.destination_mode),
                "tiffCompression" => format!("{:?}", o.tiff_compression),
                "hdrMode" => format!("{:?}", o.hdr_mode),
                "hdrTransfer" => format!("{:?}", o.hdr_transfer),
                "jxlEffort" => format!("{:?}", o.jxl_effort),
                "videoFormat" => format!("{:?}", o.video_format),
                _ => format!("{:?}", o.resize.map(|r| r.mode)),
            }
        };
        // (key, value, what the reader reads it as; None: refused)
        let table: &[(&str, &str, Option<&str>)] = &[
            ("destinationMode", "specificFolder", Some("SpecificFolder")),
            ("destinationMode", " SameAsOriginal ", Some("SameAsOriginal")),
            ("destinationMode", "chooseLater", Some("ChooseLater")),
            ("destinationMode", "later", None),
            ("tiffCompression", "none", Some("None")),
            ("tiffCompression", "LZW", Some("Lzw")),
            ("tiffCompression", "zip", Some("Deflate")),
            ("tiffCompression", "deflate", Some("Deflate")),
            ("tiffCompression", "PackBits", Some("PackBits")),
            ("tiffCompression", "jpeg", None),
            ("hdrMode", "hdr", Some("SingleLayer")),
            ("hdrMode", "gainmap", Some("GainMap")),
            ("hdrMode", "hdr10", None),
            ("hdrTransfer", "pq", Some("Pq")),
            ("hdrTransfer", "HLG", Some("Hlg")),
            ("hdrTransfer", "sdr", None),
            ("jxlEffort", "fast", Some("Fast")),
            ("jxlEffort", "Normal", Some("Normal")),
            ("jxlEffort", "slow", None),
            ("videoFormat", "h264", Some("H264")),
            ("videoFormat", "mp4", Some("H264")),
            ("videoFormat", "ProRes", Some("ProRes")),
            ("videoFormat", "mov", Some("ProRes")),
            ("videoFormat", "webm", None),
            ("fit", "dimensions", Some("Some(Dimensions)")),
            ("fit", "WidthHeight", Some("Some(WidthHeight)")),
            ("fit", "width", None),
        ];
        for (k, v, want) in table {
            let checked = check(&json!({*k: *v}));
            match want {
                Some(want) => {
                    assert!(checked.is_ok(), "`{k}: {v}` refused: {checked:?}");
                    assert_eq!(read(k, v), *want, "`{k}: {v}`");
                }
                None => assert!(checked.is_err(), "`{k}: {v}` taken, but the reader doesn't know it"),
            }
        }
        let mut held = Vec::new();
        for m in [DestinationMode::SpecificFolder, DestinationMode::SameAsOriginal, DestinationMode::ChooseLater] {
            held.push(ExportOptions { destination_mode: m, ..Default::default() });
        }
        for c in [TiffCompression::None, TiffCompression::Lzw, TiffCompression::Deflate, TiffCompression::PackBits] {
            held.push(ExportOptions { format: ExportFormat::Tiff, tiff_compression: c, ..Default::default() });
        }
        for (m, t) in [(HdrMode::SingleLayer, HdrCurve::Hlg), (HdrMode::GainMap, HdrCurve::Pq)] {
            held.push(ExportOptions { format: ExportFormat::Jxl, hdr: true, hdr_mode: m, hdr_transfer: t, ..Default::default() });
        }
        for e in [JxlEffort::Fast, JxlEffort::Normal] {
            held.push(ExportOptions { format: ExportFormat::Jxl, jxl_effort: e, ..Default::default() });
        }
        for f in [crate::export_video::VideoFormat::H264, crate::export_video::VideoFormat::ProRes] {
            held.push(ExportOptions { video_format: f, ..Default::default() });
        }
        for o in held {
            let p = o.to_json();
            assert!(check(&p).is_ok(), "{p} refused: {:?}", check(&p));
            assert_eq!(ExportOptions::from_json(&p), o, "{p}");
        }
    }

    /// `hdrMode` is validated per format, round-trips through params, and older params (without
    /// it) and the default serialisation keep their meaning.
    #[test]
    fn hdr_mode_params() {
        let o = |v: serde_json::Value| ExportOptions::from_params(&v);
        let avif = |extra: serde_json::Value| {
            let mut v = serde_json::json!({ "format": "avif", "hdr": true, "hdrMode": "gainMap" });
            v.as_object_mut().unwrap().extend(extra.as_object().cloned().unwrap_or_default());
            v
        };
        let g = o(avif(serde_json::json!({}))).unwrap();
        assert_eq!((g.hdr_mode, g.gain_map()), (HdrMode::GainMap, true));
        assert_eq!(
            o(serde_json::json!({ "format": "jxl", "hdrMode": "gainmap" })).unwrap().hdr_mode,
            HdrMode::GainMap,
            "case-insensitive, and without `hdr`"
        );
        // no gain map in these formats
        for format in ["png", "tif", "psd", "original", "dng", "webp"] {
            let e = o(serde_json::json!({ "format": format, "hdr": true, "hdrMode": "gainMap" })).unwrap_err();
            assert!(e.to_string().contains("`hdrMode`") && e.to_string().contains("gain map"), "{format}: {e}");
        }
        // JPEG has no other HDR form
        assert!(o(serde_json::json!({ "format": "jpeg", "hdr": true, "hdrMode": "gainMap" })).is_ok());
        // the base of a gain map is 8-bit
        for (format, depth) in [("avif", 10), ("jxl", 16)] {
            let e = o(avif(serde_json::json!({ "format": format, "bitDepth": depth }))).unwrap_err();
            assert!(e.to_string().contains("8-bit"), "{format}: {e}");
            // 8-bit (said or not) is the base of a gain map
            o(avif(serde_json::json!({ "format": format, "bitDepth": 8 }))).unwrap();
        }
        // unknown values
        assert!(o(serde_json::json!({ "hdrMode": "hdr10" })).is_err());
        assert!(o(serde_json::json!({ "hdrMode": true })).is_err());
        // without `hdr`, a gain map for a format that has one is accepted (it applies once HDR is asked for)
        assert!(o(serde_json::json!({ "format": "avif", "hdrMode": "gainMap" })).is_ok());
        // round trip: the default is not written (older params and stored presets read the same)
        let d = ExportOptions::default();
        assert!(d.to_json().get("hdrMode").is_none());
        assert_eq!(ExportOptions::from_json(&serde_json::json!({ "format": "avif" })).hdr_mode, HdrMode::SingleLayer);
        let on = ExportOptions { hdr: true, hdr_mode: HdrMode::GainMap, format: ExportFormat::Avif, ..Default::default() };
        assert_eq!(on.to_json().get("hdrMode"), Some(&serde_json::json!("gainMap")));
        assert_eq!(ExportOptions::from_json(&on.to_json()), on);
        assert_eq!(serde_json::to_value(HdrMode::SingleLayer).unwrap(), serde_json::json!("hdr"));
        ExportOptions::validate("app.export", &on.to_json()).unwrap();
        ExportOptions::validate("app.export", &serde_json::json!({ "hdrMode": "gainMap" })).unwrap();
    }

    #[test]
    fn graphic_watermark_honours_exif_orientation() {
        let dir = std::env::temp_dir().join(format!("lc-wm-orientation-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let logo = Rgba8::from_fn(40, 20, |x, _| if x < 20 { [255, 0, 0, 255] } else { [0, 0, 255, 255] });
        for orientation in [2, 6] {
            let meta = Metadata { orientation: Some(lcc_geom::Orientation::from_exif(orientation)), ..Default::default() };
            let exif = lcc_meta::write_exif(&meta).unwrap();
            let bytes = lcc_codecs::encode_jpeg(
                &EncodeImage::rgba8(&logo),
                100,
                ChromaSubsampling::S444,
                &EncodeMeta { exif: Some(&exif), ..Default::default() },
            )
            .unwrap();
            let path = dir.join(format!("oriented-{orientation}.jpg"));
            std::fs::write(&path, bytes).unwrap();
            let wm = Watermark {
                image: path.to_string_lossy().into(),
                image_width: if orientation == 6 { 0.25 } else { 0.5 },
                opacity: 1.0,
                inset_x: 0.0,
                inset_y: 0.0,
                ..Default::default()
            };
            let mut img = Rgba8::from_fn(80, 80, |_, _| [0, 0, 0, 255]);
            draw_watermark(&mut img, &wm);
            if orientation == 6 {
                assert!(img.get(70, 45)[0] > 240 && img.get(70, 75)[2] > 240, "EXIF 6: red above blue");
            } else {
                assert!(img.get(45, 70)[2] > 240 && img.get(75, 70)[0] > 240, "EXIF 2: blue left of red");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn graphic_watermark_keeps_aspect_when_fitted_and_rotated() {
        let dir = std::env::temp_dir().join(format!("lc-wm-aspect-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tall.png");
        let logo = Rgba8::from_fn(40, 160, |_, _| [255, 0, 0, 255]);
        std::fs::write(&path, lcc_codecs::encode_png(&EncodeImage::rgba8(&logo), &EncodeMeta::default()).unwrap()).unwrap();
        for (rotation, expected) in [(0, (20, 80)), (90, (120, 30)), (180, (20, 80)), (270, (120, 30))] {
            let wm = Watermark {
                image: path.to_string_lossy().into(),
                image_width: 0.5,
                opacity: 1.0,
                inset_x: 0.0,
                inset_y: 0.0,
                rotation,
                ..Default::default()
            };
            let mut img = Rgba8::from_fn(120, 80, |_, _| [0, 0, 0, 255]);
            draw_watermark(&mut img, &wm);
            let lit: Vec<_> = img.data.iter().enumerate().filter(|(_, p)| p[0] > 200).map(|(i, _)| (i % 120, i / 120)).collect();
            let bounds = (
                lit.iter().map(|p| p.0).max().unwrap() - lit.iter().map(|p| p.0).min().unwrap() + 1,
                lit.iter().map(|p| p.1).max().unwrap() - lit.iter().map(|p| p.1).min().unwrap() + 1,
            );
            assert_eq!(bounds, expected, "{rotation} degrees: fitting must preserve the logo's aspect ratio");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn graphic_watermark_fit_preserves_anchor_insets() {
        let dir = std::env::temp_dir().join(format!("lc-wm-insets-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tall.png");
        let logo = Rgba8::from_fn(40, 160, |_, _| [255, 0, 0, 255]);
        std::fs::write(&path, lcc_codecs::encode_png(&EncodeImage::rgba8(&logo), &EncodeMeta::default()).unwrap()).unwrap();
        use Anchor::*;
        for (anchor, rotation, expected) in [
            (BottomRight, 90, (0, 44, 111, 71)),
            (TopLeft, 270, (8, 8, 119, 35)),
            (Right, 90, (0, 26, 111, 53)),
            (BottomRight, 0, (94, 0, 111, 71)),
            (TopLeft, 180, (8, 8, 25, 79)),
            (Bottom, 0, (51, 0, 68, 71)),
            // Centered axes ignore their inset rather than shrinking the image unnecessarily.
            (Center, 90, (0, 25, 119, 54)),
            (Top, 90, (0, 8, 119, 37)),
        ] {
            let wm = Watermark {
                image: path.to_string_lossy().into(),
                image_width: 0.5,
                opacity: 1.0,
                inset_x: 0.1,
                inset_y: 0.1,
                rotation,
                anchor,
                ..Default::default()
            };
            let mut img = Rgba8::from_fn(120, 80, |_, _| [0, 0, 0, 255]);
            draw_watermark(&mut img, &wm);
            let lit: Vec<_> = img.data.iter().enumerate().filter(|(_, p)| p[0] > 200).map(|(i, _)| (i % 120, i / 120)).collect();
            let bounds = (
                lit.iter().map(|p| p.0).min().unwrap(),
                lit.iter().map(|p| p.1).min().unwrap(),
                lit.iter().map(|p| p.0).max().unwrap(),
                lit.iter().map(|p| p.1).max().unwrap(),
            );
            assert_eq!(bounds, expected, "{anchor:?}, {rotation} degrees");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// With no output sharpening and no watermark an export encodes the render itself (no ~100 MB
    /// copy at 24 MP), and the image is left as it is; either one still gets its own copy.
    #[test]
    fn an_unsharpened_unwatermarked_render_is_not_copied() {
        let img = test_image();
        let plain = ExportOptions { sharpen: SharpenFor::None, watermark: None, ..ExportOptions::default() };
        assert!(matches!(finish_8bit(Cow::Borrowed(&img), &plain), Cow::Borrowed(_)));
        let mut same = test_image();
        output_sharpen(&mut same, OutputSpace::Srgb, SharpenFor::None, SharpenAmount::High);
        assert_eq!(same.data, img.data);
        let sharpened = ExportOptions { sharpen: SharpenFor::Screen, ..plain };
        assert!(matches!(finish_8bit(Cow::Borrowed(&img), &sharpened), Cow::Owned(_)));
    }

    #[test]
    fn sharpen_increases_edge_contrast() {
        let mut img = Rgba8::new(8, 8);
        for (i, p) in img.data.iter_mut().enumerate() {
            let v = if i % 8 < 4 { 80 } else { 170 };
            *p = [v, v, v, 255];
        }
        output_sharpen(&mut img, OutputSpace::Srgb, SharpenFor::Matte, SharpenAmount::High);
        assert!(img.data[3][0] < 80 && img.data[4][0] > 170);
    }

    /// Output sharpening (#2970): each step crisper than the one before, Screen / Standard roughly a
    /// typical web export's, and no wide light or dark rim along a strong edge (overshoot stays
    /// within a tenth of the edge's contrast). Colour is left alone: a grey edge stays grey.
    #[test]
    fn sharpen_steps_are_crisper_without_halos() {
        let edge = || {
            let mut img = Rgba8::new(32, 8);
            for (i, p) in img.data.iter_mut().enumerate() {
                let v = if i % 32 < 16 { 40 } else { 220 };
                *p = [v, v, v, 255];
            }
            img
        };
        let mut last = 0u8;
        for amount in [SharpenAmount::Low, SharpenAmount::Standard, SharpenAmount::High] {
            let mut img = edge();
            output_sharpen(&mut img, OutputSpace::Srgb, SharpenFor::Screen, amount);
            let (dark, light) = (img.data[15], img.data[16]);
            let spread = (40 - dark[0]).max(light[0] - 220);
            assert!(spread >= last && spread > 0, "{amount:?}: {dark:?} {light:?}");
            assert!(dark[0] >= 40 - 18 && light[0] <= 220 + 18, "{amount:?}: {dark:?} {light:?}");
            assert!(dark[0] == dark[1] && dark[1] == dark[2] && light[0] == light[2], "grey stays grey");
            assert_eq!(img.data[0][0], 40, "{amount:?}: flat areas untouched");
            last = spread;
        }
        let mut none = edge();
        output_sharpen(&mut none, OutputSpace::Srgb, SharpenFor::None, SharpenAmount::High);
        assert_eq!(none.data, edge().data);
    }

    /// A float export (scene-linear values) of an edge gets about the same sharpening as an 8-bit
    /// one, measured on the encoded (sRGB) axis: it used to be sharpened in linear light.
    #[test]
    fn float_and_8bit_exports_sharpen_alike() {
        let (dark, light) = (60u8, 200u8);
        let mut img8 = Rgba8::new(32, 8);
        for (i, p) in img8.data.iter_mut().enumerate() {
            let v = if i % 32 < 16 { dark } else { light };
            *p = [v, v, v, 255];
        }
        let lin = |v: u8| lcc_color::transfer::srgb_to_linear(v as f32 / 255.0);
        let samples: Vec<f32> = img8.data.iter().flat_map(|p| [lin(p[0]); 3]).collect();
        let mut deep = DeepImage { width: 32, height: 8, space: OutputSpace::Srgb, samples: DeepSamples::F32(samples) };
        output_sharpen(&mut img8, OutputSpace::Srgb, SharpenFor::Screen, SharpenAmount::High);
        output_sharpen_deep(&mut deep, SharpenFor::Screen, SharpenAmount::High);
        let DeepSamples::F32(out) = &deep.samples else { panic!("expected F32 samples") };
        for x in [15usize, 16] {
            let base = if x < 16 { dark } else { light } as f32;
            let d8 = img8.data[x][0] as f32 - base;
            let df = lcc_color::transfer::linear_to_srgb(out[x * 3]) * 255.0 - base;
            assert!(d8.abs() > 2.0, "the edge is sharpened: {d8}");
            assert!((d8 - df).abs() <= 1.5, "x={x}: 8-bit {d8}, float {df}");
        }
    }

    /// Output sharpening of a float image with NaN and infinite samples does not panic (#2970 review):
    /// they are sharpened as black and every result is finite.
    #[test]
    fn sharpen_deep_survives_non_finite_samples() {
        let (nan, inf) = (f32::NAN, f32::INFINITY);
        let mut samples = vec![0.5f32; 27];
        samples[..9].copy_from_slice(&[nan, nan, nan, inf, inf, inf, -inf, nan, inf]);
        samples[12] = nan;
        samples[20] = inf;
        for target in [SharpenFor::Screen, SharpenFor::Glossy, SharpenFor::Matte] {
            let mut img = DeepImage { width: 3, height: 3, space: OutputSpace::Srgb, samples: DeepSamples::F32(samples.clone()) };
            output_sharpen_deep(&mut img, target, SharpenAmount::High);
            let DeepSamples::F32(out) = &img.samples else { panic!("expected F32 samples") };
            assert!(out.iter().all(|v| v.is_finite() && *v >= 0.0), "{target:?}: {out:?}");
        }
        let mut all_nan = DeepImage { width: 3, height: 3, space: OutputSpace::Srgb, samples: DeepSamples::F32(vec![nan; 27]) };
        output_sharpen_deep(&mut all_nan, SharpenFor::Screen, SharpenAmount::Standard);
    }

    /// Exported files carry keywords as Lightroom Classic writes them: names flat in `dc:subject`
    /// (with the keywords containing them), full paths in `lr:hierarchicalSubject`, and nothing of
    /// a keyword left out of export. They used to carry the `a|b` paths in `dc:subject`.
    #[test]
    fn exported_keywords_follow_their_options() {
        use lcc_catalog::{Catalog, Op, Photo, PhotoId, Source, keywords::KeywordInfo};
        let mut c = Catalog::new();
        c.apply(Op::SetKeyword { path: "Places".into(), info: Some(KeywordInfo { include_on_export: false, ..KeywordInfo::default() }) }).unwrap();
        c.apply(Op::SetKeyword { path: "draft".into(), info: Some(KeywordInfo { include_on_export: false, ..KeywordInfo::default() }) }).unwrap();
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
        p.meta.keywords = vec!["Places|Lisbon".into(), "travel|Italy".into(), "draft".into()];
        let m = export_metadata(&p, &c, &ExportOptions::default()).unwrap();
        assert_eq!(m.keywords, ["Lisbon", "Italy", "travel"]);
        // `Places` is left out of export: it isn't a level of `Lisbon`'s path either (#1783)
        assert_eq!(m.hierarchical_keywords, ["Lisbon", "travel|Italy"]);
        let jpg = encode_with_metadata(&test_image(), &ExportOptions::default(), Some(&m)).unwrap();
        let back = lcc_meta::extract(&jpg);
        assert_eq!((back.keywords, back.hierarchical_keywords), (m.keywords.clone(), m.hierarchical_keywords.clone()));
    }

    /// A year or a month alone (`1983-04`, a scanned print's date) is exported in the XMP's
    /// `photoshop:DateCreated` as stated, and in neither Exif date nor `exif:DateTimeOriginal`, whose
    /// form can't say it; a full time still goes in all of them.
    #[test]
    fn a_partial_capture_time_is_exported_as_stated() {
        use lcc_catalog::{Catalog, Photo, PhotoId, Source};
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
        for (captured, full) in [("1983", false), ("1983-04", false), ("2024-01-16T12:34:56", true)] {
            p.captured = Some(captured.into());
            let m = export_metadata(&p, &Catalog::new(), &ExportOptions::default()).unwrap();
            let xmp = lcc_meta::write_xmp(&m, None);
            let props = lcc_meta::parse_xmp(&xmp).unwrap().properties;
            assert_eq!(props.get("photoshop:DateCreated"), Some(&vec![captured.to_string()]), "{xmp}");
            assert_eq!(props.contains_key("exif:DateTimeOriginal"), full, "{xmp}");
            let exif = lcc_meta::read_exif(&lcc_meta::write_exif(&m).unwrap());
            assert_eq!(exif.capture_time.is_some(), full, "{captured}: Exif dates");
            let jpg = encode_with_metadata(&test_image(), &ExportOptions::default(), Some(&m)).unwrap();
            assert_eq!(lcc_meta::extract(&jpg).capture_time.map(|d| d.to_iso()).as_deref(), Some(captured), "the exported file reads back as stated");
        }
    }

    /// A stored rating above 5 (a catalog from elsewhere, a plug-in) is written as five stars, in the exported file
    /// and in the sidecar packet alike; narrowed with a bare `as i8` it went negative from 128 up, which a sidecar
    /// reader takes for Reject. At 0 nothing is written to a file; 1 to 5 are kept; 6, 127, 128, 200 and 255 are five.
    #[test]
    fn a_rating_above_five_is_written_as_five_stars() {
        use lcc_catalog::{Catalog, Photo, PhotoId, Source};
        let cat = Catalog::new();
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
        for (stored, written) in
            [(0u8, None), (1, Some(1i8)), (4, Some(4)), (5, Some(5)), (6, Some(5)), (127, Some(5)), (128, Some(5)), (200, Some(5)), (255, Some(5))]
        {
            p.rating = stored;
            let m = export_metadata(&p, &cat, &ExportOptions::default()).unwrap();
            assert_eq!(m.rating, written, "rating {stored}");
            // the sidecar packet the export writes says the same, and the reader gets the rating back, not a Reject
            let packet = crate::sidecar::export_packet(&p, &cat, &ExportOptions::default());
            let back = crate::sidecar::parse_sidecar(&packet, crate::crs::Target::Rendered).unwrap();
            assert_eq!(back.rating, Some(stored.min(5)), "rating {stored} in the packet");
            assert_ne!(back.flag, Some(lcc_catalog::Flag::Reject), "rating {stored} is not read back as a reject");
            if let Some(w) = written {
                let xmp = lcc_meta::write_xmp(&m, None);
                let props = lcc_meta::parse_xmp(&xmp).unwrap().properties;
                assert_eq!(props.get("xmp:Rating"), Some(&vec![w.to_string()]), "{xmp}");
            }
        }
    }

    #[test]
    fn metadata_policies() {
        use lcc_catalog::{Catalog, Photo, PhotoId, Source};
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-09-30T00:00:00");
        p.meta.camera = "Synthetic X2".into();
        p.meta.copyright = "(c) Me".into();
        p.meta.copyright_status = lcc_catalog::CopyrightStatus::Copyrighted;
        p.meta.usage_terms = "Editorial use only".into();
        p.meta.copyright_url = "https://example.com/rights".into();
        p.meta.shutter = "1/250".into();
        p.meta.gps = Some((43.0, -110.0));
        let all = export_metadata(&p, &Catalog::new(), &ExportOptions::default()).unwrap();
        assert_eq!(all.model.as_deref(), Some("Synthetic X2"));
        assert!((all.exposure_time.unwrap() - 0.004).abs() < 1e-9);
        assert!(all.gps.is_some());
        let o = ExportOptions { metadata: MetadataPolicy::AllExceptCamera, remove_location: true, ..Default::default() };
        let m = export_metadata(&p, &Catalog::new(), &o).unwrap();
        assert!(m.model.is_none() && m.gps.is_none() && m.copyright.is_some());
        let c = export_metadata(&p, &Catalog::new(), &ExportOptions { metadata: MetadataPolicy::Copyright, ..Default::default() }).unwrap();
        assert!(c.model.is_none() && c.gps.is_none() && c.copyright.as_deref() == Some("(c) Me"));
        // "copyright only" keeps all the copyright info: status, usage terms, info URL
        assert_eq!(
            (c.copyright_marked, c.usage_terms.as_deref(), c.copyright_url.as_deref()),
            (Some(true), Some("Editorial use only"), Some("https://example.com/rights"))
        );
        assert!(export_metadata(&p, &Catalog::new(), &ExportOptions { metadata: MetadataPolicy::None, ..Default::default() }).is_none());
        // embedded and readable back from the JPEG
        let jpg = encode_with_metadata(&test_image(), &ExportOptions::default(), Some(&all)).unwrap();
        let back = lcc_meta::extract(&jpg);
        assert_eq!(back.model.as_deref(), Some("Synthetic X2"));
        assert_eq!(back.copyright.as_deref(), Some("(c) Me"));
        assert_eq!((back.copyright_marked, back.usage_terms.as_deref()), (Some(true), Some("Editorial use only")));
        assert_eq!(back.copyright_url.as_deref(), Some("https://example.com/rights"));
        assert!(back.gps.is_some());
    }

    /// Exports write EXIF Make and Model as read, not the label (#1618); a catalog from before the
    /// parts were kept separately falls back to the label for the Model.
    #[test]
    fn export_writes_camera_make_and_model() {
        use lcc_catalog::{Catalog, Photo, PhotoId, Source};
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-10-06T00:00:00");
        p.meta.camera = "Canon IXUS 185".into();
        p.meta.camera_make = "Canon".into();
        p.meta.camera_model = "Canon IXUS 185".into();
        let m = export_metadata(&p, &Catalog::new(), &ExportOptions::default()).unwrap();
        assert_eq!((m.make.as_deref(), m.model.as_deref()), (Some("Canon"), Some("Canon IXUS 185")));
        // embedded and readable back from the JPEG
        let jpg = encode_with_metadata(&test_image(), &ExportOptions::default(), Some(&m)).unwrap();
        let back = lcc_meta::extract(&jpg);
        assert_eq!((back.make.as_deref(), back.model.as_deref()), (Some("Canon"), Some("Canon IXUS 185")));
        // a catalog from before the parts were kept: the label stands in for the Model
        let mut old = Photo::new(PhotoId(2), Source::Demo { scene: 0 }, "b.jpg", "jpeg", 10, 10, "2026-10-06T00:00:00");
        old.meta.camera = "Canon Canon IXUS 185".into();
        let m = export_metadata(&old, &Catalog::new(), &ExportOptions::default()).unwrap();
        assert_eq!((m.make.as_deref(), m.model.as_deref()), (None, Some("Canon Canon IXUS 185")));
    }

    /// The lens maker (Exif LensMake, upstream #3828) is exported with metadata "All" and reads back from the JPEG.
    #[test]
    fn export_writes_lens_make() {
        use lcc_catalog::{Catalog, Photo, PhotoId, Source};
        let mut p = Photo::new(PhotoId(1), Source::Demo { scene: 0 }, "a.jpg", "jpeg", 10, 10, "2026-10-06T00:00:00");
        p.meta.lens = "RF 24-105mm f/4L IS USM".into();
        p.meta.lens_make = "Canon".into();
        let m = export_metadata(&p, &Catalog::new(), &ExportOptions::default()).unwrap();
        assert_eq!(m.lens_make.as_deref(), Some("Canon"));
        let jpg = encode_with_metadata(&test_image(), &ExportOptions::default(), Some(&m)).unwrap();
        assert_eq!(lcc_meta::extract(&jpg).lens_make.as_deref(), Some("Canon"));
        p.meta.lens_make.clear();
        let m = export_metadata(&p, &Catalog::new(), &ExportOptions::default()).unwrap();
        assert_eq!(m.lens_make, None);
    }

    #[test]
    fn watermark_draws_in_the_anchored_corner_only() {
        let mut img = Rgba8::new(400, 300);
        for p in img.data.iter_mut() {
            *p = [0, 0, 0, 255];
        }
        let o = ExportOptions::from_json(&serde_json::json!({"watermark": {"text": "The app", "size": 0.08, "opacity": 1.0, "shadow": false}}));
        let wm = o.watermark.clone().unwrap();
        draw_watermark(&mut img, &wm);
        let lit = |x0: usize, x1: usize, y0: usize, y1: usize| {
            (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 128).count()
        };
        assert!(lit(200, 400, 225, 300) > 100, "bottom-right has text");
        assert!(lit(0, 200, 0, 150) == 0, "top-left untouched");
        // string shorthand
        assert_eq!(ExportOptions::from_json(&serde_json::json!({"watermark": "© Me"})).watermark.unwrap().text, "© Me");
        assert!(ExportOptions::from_json(&serde_json::json!({"watermark": ""})).watermark.is_none());
    }

    /// Horizontal and vertical margins move a text watermark separately; settings saved with one
    /// `inset` (before the two margins) read as both, and either new key overrides it.
    #[test]
    fn watermark_insets_are_horizontal_and_vertical() {
        // gaps between the drawn text and the right and bottom edges of a 400 × 300 image
        let gaps = |wm: &Watermark| {
            let mut img = Rgba8::new(400, 300);
            draw_watermark(&mut img, wm);
            let lit: Vec<(usize, usize)> = (0..300).flat_map(|y| (0..400).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 128).collect();
            let right = lit.iter().map(|p| p.0).max().unwrap();
            let bottom = lit.iter().map(|p| p.1).max().unwrap();
            (399 - right as i64, 299 - bottom as i64)
        };
        let base = Watermark { text: "LC".into(), size: 0.1, opacity: 1.0, shadow: false, inset_x: 0.0, inset_y: 0.0, ..Default::default() };
        let (r0, b0) = gaps(&base);
        // 0.2 and 0.1 of the 300 px short edge
        let (r1, b1) = gaps(&Watermark { inset_x: 0.2, ..base.clone() });
        assert!((r1 - r0 - 60).abs() <= 1 && (b1 - b0).abs() <= 1, "horizontal: {r0},{b0} → {r1},{b1}");
        let (r2, b2) = gaps(&Watermark { inset_y: 0.1, ..base.clone() });
        assert!((r2 - r0).abs() <= 1 && (b2 - b0 - 30).abs() <= 1, "vertical: {r0},{b0} → {r2},{b2}");
        // the old single margin
        let wm = |w: serde_json::Value| ExportOptions::from_json(&json!({"watermark": w})).watermark.unwrap();
        let old = wm(json!({"text": "LC", "inset": 0.1}));
        assert_eq!((old.inset_x, old.inset_y), (0.1, 0.1));
        let mixed = wm(json!({"text": "LC", "inset": 0.1, "insetY": 0.3}));
        assert_eq!((mixed.inset_x, mixed.inset_y), (0.1, 0.3));
        let strict = ExportOptions::from_params(&json!({"watermark": {"text": "LC", "inset": 0.1}})).unwrap();
        assert_eq!(strict.watermark.map(|w| (w.inset_x, w.inset_y)), Some((0.1, 0.1)));
        // saved and read back as the two margins
        let o = ExportOptions { watermark: Some(Watermark { inset_x: 0.05, inset_y: 0.15, ..base }), ..Default::default() };
        let saved = o.to_json();
        assert!(saved["watermark"].get("inset").is_none(), "{saved}");
        assert_eq!(ExportOptions::from_json(&saved).watermark.map(|w| (w.inset_x, w.inset_y)), Some((0.05, 0.15)));
    }

    /// A turned text watermark is placed by its turned box: taller than wide at 90° and 270°, the
    /// same corner and insets, and an unknown angle draws it unturned.
    #[test]
    fn watermark_rotation_turns_the_text_in_its_corner() {
        let lit = |wm: &Watermark| {
            let mut img = Rgba8::new(400, 300);
            draw_watermark(&mut img, wm);
            let on: Vec<(usize, usize)> = (0..300).flat_map(|y| (0..400).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 128).collect();
            let (x0, x1) = (on.iter().map(|p| p.0).min().unwrap(), on.iter().map(|p| p.0).max().unwrap());
            let (y0, y1) = (on.iter().map(|p| p.1).min().unwrap(), on.iter().map(|p| p.1).max().unwrap());
            (x0, x1, y0, y1, img)
        };
        let base = Watermark { text: "Watermark".into(), size: 0.08, opacity: 1.0, shadow: false, inset_x: 0.0, inset_y: 0.0, ..Default::default() };
        let (a0, a1, b0, b1, flat) = lit(&base);
        assert!(a1 - a0 > 2 * (b1 - b0), "unturned text is wide");
        for rotation in [90, 270] {
            let (x0, x1, y0, y1, _) = lit(&Watermark { rotation, ..base.clone() });
            assert!(y1 - y0 > 2 * (x1 - x0), "{rotation}°: tall");
            assert!(x1 >= 390 && y1 >= 290, "{rotation}°: still in the bottom-right corner ({x1}, {y1})");
            // 0.1 × 300 px further from the right edge
            let (_, moved, ..) = lit(&Watermark { rotation, inset_x: 0.1, ..base.clone() });
            assert!((x1 as i64 - moved as i64 - 30).abs() <= 1, "{rotation}°: {x1} → {moved}");
        }
        let (x0, x1, y0, y1, _) = lit(&Watermark { rotation: 180, ..base.clone() });
        assert!(((x1 - x0) as i64 - (a1 - a0) as i64).abs() <= 2 && ((y1 - y0) as i64 - (b1 - b0) as i64).abs() <= 2, "180°: same size");
        assert!(x1 >= 390 && y1 >= 290, "180°: same corner");
        let (.., odd) = lit(&Watermark { rotation: 45, ..base.clone() });
        assert_eq!(odd.data, flat.data, "an angle that isn't a quarter turn draws unturned");
        // saved and read back; older settings have none
        let o = ExportOptions { watermark: Some(Watermark { rotation: 270, ..base }), ..Default::default() };
        assert_eq!(ExportOptions::from_json(&o.to_json()).watermark.map(|w| w.rotation), Some(270));
        assert_eq!(ExportOptions::from_json(&json!({"watermark": {"text": "x"}})).watermark.map(|w| w.rotation), Some(0));
    }

    /// A preview keeps the export's 6 px minimum text size as a share of the photo: a watermark
    /// clamped to 6 px in a 150 px export covers the same share of a 600 px preview.
    #[test]
    fn watermark_preview_scales_the_minimum_text_size() {
        let wm = Watermark { text: "Watermark".into(), size: 0.01, opacity: 1.0, shadow: false, ..Default::default() };
        let rows = |img: &Rgba8| (0..img.height).filter(|&y| (0..img.width).any(|x| img.get(x, y)[0] > 64)).count() as f32;
        let mut export = Rgba8::new(200, 150);
        draw_watermark(&mut export, &wm);
        let mut preview = Rgba8::new(800, 600);
        draw_watermark_preview(&mut preview, &wm, 150);
        let mut unscaled = Rgba8::new(800, 600);
        draw_watermark(&mut unscaled, &wm);
        let (export_share, preview_share) = (rows(&export) / 150.0, rows(&preview) / 600.0);
        assert!((preview_share - export_share).abs() < 0.02, "export {export_share}, preview {preview_share}");
        assert!(rows(&unscaled) < rows(&preview) / 2.0, "the unscaled 6 px floor would draw it too small");
        // drawn at the export's own size, the preview is the export
        let mut same = Rgba8::new(200, 150);
        draw_watermark_preview(&mut same, &wm, 150);
        assert_eq!(same.data, export.data);
    }

    /// The preview of a file larger than the preview is made smaller than the file (FX-228): the file's smallest
    /// text size and the shadow's offset are in its own pixels, so they shrink with the picture, as the finished
    /// file shown at that size would have them: the same share of the picture, at 8 bits and in float.
    #[test]
    fn a_preview_smaller_than_its_file_keeps_the_watermark_floor_as_a_share() {
        let wm = Watermark { text: "Watermark".into(), size: 0.01, opacity: 1.0, shadow: false, ..Default::default() };
        let o = ExportOptions { watermark: Some(wm), ..Default::default() };
        let rows = |img: &Rgba8| (0..img.height).filter(|&y| (0..img.width).any(|x| img.get(x, y)[0] > 64)).count() as f32;
        let (big, small) = (Rgba8::new(200, 150), Rgba8::new(100, 75));
        let file = finish_8bit(Cow::Borrowed(&big), &o);
        let preview = finish_8bit_at(Cow::Borrowed(&small), &o, 0.5);
        let unscaled = finish_8bit(Cow::Borrowed(&small), &o);
        let (file_share, preview_share) = (rows(&file) / 150.0, rows(&preview) / 75.0);
        assert!((preview_share - file_share).abs() < 0.03, "file {file_share}, preview {preview_share}");
        assert!(
            rows(&unscaled) > rows(&preview),
            "the file's own 6 px floor would draw it too large on the preview: {} against {}",
            rows(&unscaled),
            rows(&preview)
        );
        // a scale of 1 is the file's own
        assert_eq!(finish_8bit_at(Cow::Borrowed(&big), &o, 1.0).data, file.data);
        // the float rendition of an HDR file the same
        let lit = |scale: f32| {
            let deep = DeepImage { width: 100, height: 75, space: OutputSpace::Srgb, samples: DeepSamples::U16(vec![0; 100 * 75 * 3]) };
            let DeepSamples::U16(v) = &finish_deep_over_at(&deep, None, &o, scale).samples else { panic!("kept as 16-bit") };
            v.iter().filter(|s| **s > 0).count()
        };
        assert!(lit(0.5) * 3 < lit(1.0) * 2, "the float watermark's floor scales too: {} against {}", lit(0.5), lit(1.0));
    }

    /// The preview of a file larger than the preview is sharpened with the file's radius scaled to its own size
    /// ([`sharpen_sigma`], FX-228): a mask of 0.7 file pixels is under a pixel across at half the size and does less,
    /// and none at a small enough share, never more than the file's own.
    #[test]
    fn a_smaller_preview_is_sharpened_with_the_files_radius_scaled_to_it() {
        // the radius at, below and above the file's size; a scale that is not a share is the file's own
        let sigma = |scale: f32| sharpen_sigma(0.7, scale);
        assert_eq!(sigma(1.0), 0.7);
        assert_eq!(sigma(0.5), 0.35);
        assert_eq!(sigma(1.5), 0.7, "never wider than the file's");
        assert_eq!(sigma(f32::NAN), 0.7);
        assert_eq!(sigma(f32::INFINITY), 0.7);
        assert_eq!(sigma(0.0), MIN_SHARPEN_SIGMA, "never zero: that would divide by it");
        assert_eq!(sigma(-1.0), MIN_SHARPEN_SIGMA);
        let edge = || {
            let mut img = Rgba8::new(32, 8);
            for (i, p) in img.data.iter_mut().enumerate() {
                let v = if i % 32 < 16 { 40 } else { 220 };
                *p = [v, v, v, 255];
            }
            img
        };
        let change = |scale: f32| {
            let mut img = edge();
            output_sharpen_at(&mut img, OutputSpace::Srgb, SharpenFor::Screen, SharpenAmount::High, scale);
            img.data.iter().zip(edge().data).map(|(a, b)| a[0].abs_diff(b[0]) as u32).sum::<u32>()
        };
        let mut file = edge();
        output_sharpen(&mut file, OutputSpace::Srgb, SharpenFor::Screen, SharpenAmount::High);
        let mut at_one = edge();
        output_sharpen_at(&mut at_one, OutputSpace::Srgb, SharpenFor::Screen, SharpenAmount::High, 1.0);
        assert_eq!(at_one.data, file.data, "a scale of 1 is the file's sharpening");
        assert!(change(1.0) > change(0.5) && change(0.5) > 0, "{} / {}", change(1.0), change(0.5));
        assert_eq!(change(0.1), 0, "a mask far under a pixel across changes nothing");
        // the float rendition is scaled the same way
        let deep_change = |scale: f32| {
            let samples: Vec<f32> = (0..32 * 8).flat_map(|i| [if i % 32 < 16 { 0.05f32 } else { 0.7 }; 3]).collect();
            let mut deep = DeepImage { width: 32, height: 8, space: OutputSpace::Srgb, samples: DeepSamples::F32(samples.clone()) };
            output_sharpen_deep_at(&mut deep, SharpenFor::Screen, SharpenAmount::High, scale);
            let DeepSamples::F32(v) = deep.samples else { panic!("kept as float") };
            v.iter().zip(&samples).map(|(a, b)| (a - b).abs()).sum::<f32>()
        };
        assert!(deep_change(1.0) > deep_change(0.5) && deep_change(0.5) > 0.0);
        // (a float image goes through the sRGB curve and back: a hair of rounding is no sharpening)
        assert!(deep_change(0.1) < deep_change(1.0) * 1e-3, "{} against {}", deep_change(0.1), deep_change(1.0));
    }

    /// The book (a crate below the engine) sharpens with the kernel's own sRGB weights, so they must be the engine's.
    #[test]
    fn the_kernels_srgb_luma_weights_are_the_output_spaces() {
        assert_eq!(lcc_raster::SRGB_LUMA, OutputSpace::Srgb.luma());
    }

    fn vertical_japanese() -> Watermark {
        let options =
            ExportOptions::from_json(&json!({"watermark": {"text": "日本語", "vertical": true, "size": 0.1, "shadow": false, "opacity": 1.0}}));
        options.watermark.unwrap()
    }

    #[test]
    fn japanese_watermark_options_and_legacy_defaults() {
        let old = ExportOptions::from_json(&json!({"watermark": {"text": "日本語"}}));
        assert!(!old.watermark.unwrap().vertical);
        let wm = vertical_japanese();
        assert!(wm.vertical);
        let round: Watermark = serde_json::from_value(serde_json::to_value(&wm).unwrap()).unwrap();
        assert!(round.vertical);
    }

    /// Built without craft-fonts, a Japanese watermark still lays out and draws (Inter's
    /// missing-glyph boxes), and Latin text is unaffected.
    #[test]
    fn watermarks_work_without_craft_fonts() {
        assert_eq!(watermark_fonts(&[]).len(), 1, "Inter only");
        for wm in [vertical_japanese(), Watermark { text: "The app 日本語".into(), ..Watermark::default() }] {
            let mut covered = 0usize;
            watermark_coverage(400, 300, &wm, &[], 1.0, |_, _, k, _| covered += usize::from(k > 0.0));
            assert!(covered > 0, "{:?} draws something", wm.text);
        }
    }

    #[test]
    fn biz_ud_vertical_watermarks_place_punctuation_at_the_top_right() {
        use ab_glyph::Font;
        let Some(entry) = crate::fonts::craft_fonts().iter().find(|f| f.family == "BIZ UDMincho") else {
            lcc_testkit::skip!(Fonts, "built without BIZ UDMincho from craft-fonts");
            return;
        };
        let font = ab_glyph::FontRef::try_from_slice(entry.bytes).unwrap();
        // BIZ UDMincho has no Unicode presentation-form characters: the old fallback drew 、。.
        assert_eq!(font.glyph_id('︑').0, 0);
        assert_eq!(font.glyph_id('︒').0, 0);
        let data = harfrust::ShaperData::new(&harfrust::FontRef::new(entry.bytes).unwrap());
        for ch in ['、', '。'] {
            let glyph = watermark_cell_glyphs(&font, &data, &ch.to_string(), true, 100.0, 0.0, 0.0).unwrap().remove(0);
            assert_ne!(glyph.id, font.glyph_id(ch), "the font's vertical alternate for {ch}");
            let rect = font.outline_glyph(glyph).unwrap().px_bounds();
            assert!(rect.min.x > 50.0 && rect.max.y < 50.0, "{ch} in the upper right: {rect:?}");
        }
        let craft = Box::leak(
            vec![crate::fonts::CraftFont { family: entry.family, style: entry.style, scripts: entry.scripts, bytes: entry.bytes }].into_boxed_slice(),
        );
        let wm = Watermark {
            text: "、。".into(),
            vertical: true,
            size: 0.1,
            anchor: Anchor::TopLeft,
            inset_x: 0.0,
            inset_y: 0.0,
            shadow: false,
            opacity: 1.0,
            ..Default::default()
        };
        let mut pixels = Vec::new();
        watermark_coverage(400, 300, &wm, craft, 1.0, |x, y, k, _| {
            if k > 0.5 {
                pixels.push((x, y));
            }
        });
        assert!(!pixels.is_empty());
        for (x, y) in pixels {
            assert!(x > 15 && y % 30 < 15, "actual export coverage at the upper right of the 30 px cell: {x}, {y}");
        }
    }

    #[test]
    fn vertical_watermarks_keep_combining_marks_in_one_cell() {
        let coverage = |text: &str, craft| {
            let wm = Watermark {
                text: text.into(),
                vertical: true,
                size: 0.1,
                anchor: Anchor::Center,
                inset_x: 0.0,
                inset_y: 0.0,
                shadow: false,
                opacity: 1.0,
                ..Default::default()
            };
            let mut pixels = vec![0.0f32; 400 * 300];
            watermark_coverage(400, 300, &wm, craft, 1.0, |x, y, k, _| pixels[y * 400 + x] = k);
            assert!(pixels.iter().any(|&k| k > 0.0));
            pixels
        };
        let compare = |a: &str, b: &str, craft| {
            let (a_pixels, b_pixels) = (coverage(a, craft), coverage(b, craft));
            let difference = a_pixels.iter().zip(&b_pixels).position(|(a, b)| a != b);
            assert!(difference.is_none(), "{a:?} vs {b:?}: first differing pixel {difference:?}");
        };
        for (composed, decomposed) in [("éA", "e\u{301}A"), ("Å\nA", "A\u{30a}\nA"), ("A\nB", "A\r\nB"), ("日A", "日\u{e0100}A")] {
            compare(composed, decomposed, &[]);
        }
        if crate::fonts::craft_fonts().iter().any(|f| f.family == "BIZ UDMincho") {
            for (composed, decomposed) in [("が日", "か\u{3099}日"), ("ぱ\n日", "は\u{309a}\n日")] {
                compare(composed, decomposed, crate::fonts::craft_fonts());
            }
        } else {
            lcc_testkit::skip!(Fonts, "Japanese comparisons: built without BIZ UDMincho from craft-fonts");
        }
    }

    #[test]
    fn upright_watermark_cell_retains_multiple_glyphs() {
        use ab_glyph::{Font, ScaleFont};
        let font = ab_glyph::FontRef::try_from_slice(WATERMARK_FONT).unwrap();
        let data = harfrust::ShaperData::new(&harfrust::FontRef::new(WATERMARK_FONT).unwrap());
        // There is no precomposed A with a combining long solidus overlay.
        let glyphs = watermark_cell_glyphs(&font, &data, "A\u{338}", false, 30.0, 0.0, 0.0).unwrap();
        assert_eq!(glyphs.len(), 2, "retain the base and the separately positioned combining glyph");
        let baseline = font.as_scaled(30.0).ascent();
        for glyph in glyphs {
            assert!((glyph.position.y - baseline).abs() < 1.0, "no extra vertical cell for the mark");
            assert!(font.outline_glyph(glyph).is_some(), "both glyphs have ink");
        }
    }

    #[test]
    fn japanese_watermarks_support_vertical_columns() {
        use ab_glyph::Font;
        let fonts = watermark_fonts(crate::fonts::craft_fonts());
        if fonts.len() < 2 {
            lcc_testkit::skip!(Fonts, "built without CRAFT_FONTS_DIR, so there is no Japanese watermark face");
            return;
        }
        for c in "日本語の文字".chars() {
            assert!(fonts[1..].iter().any(|f| f.glyph_id(c).0 != 0), "a craft-fonts face has {c}");
        }
        let wm = vertical_japanese();
        let mut img = Rgba8::new(400, 300);
        img.data.fill([0, 0, 0, 255]);
        draw_watermark(&mut img, &wm);
        let lit: Vec<_> = (0..300).flat_map(|y| (0..400).map(move |x| (x, y))).filter(|&(x, y)| img.get(x, y)[0] > 64).collect();
        assert!(lit.len() > 100);
        let w = lit.iter().map(|p| p.0).max().unwrap() - lit.iter().map(|p| p.0).min().unwrap();
        let h = lit.iter().map(|p| p.1).max().unwrap() - lit.iter().map(|p| p.1).min().unwrap();
        assert!(h > w * 2, "vertical Japanese must extend down the column");
        let two = Watermark { text: "日\n本".into(), anchor: Anchor::TopLeft, inset_x: 0.0, inset_y: 0.0, ..wm };
        img.data.fill([0, 0, 0, 255]);
        draw_watermark(&mut img, &two);
        for (text, dx) in [("本", 0), ("日", 30)] {
            let mut single = Rgba8::new(400, 300);
            single.data.fill([0, 0, 0, 255]);
            draw_watermark(&mut single, &Watermark { text: text.into(), ..two.clone() });
            for y in 0..30 {
                for x in 0..30 {
                    assert_eq!(img.get(x + dx, y), single.get(x, y), "newlines move columns left");
                }
            }
        }
    }

    #[test]
    fn graphic_watermark_is_placed_scaled_and_blended() {
        let dir = std::env::temp_dir().join(format!("lc-wm-logo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let logo_path = dir.join("logo.png");
        // 40×20: left half opaque red, right half fully transparent
        let logo = Rgba8::from_fn(40, 20, |x, _| if x < 20 { [255, 0, 0, 255] } else { [0, 255, 0, 0] });
        let png = lcc_codecs::encode_png(&EncodeImage::rgba8(&logo), &EncodeMeta::default()).unwrap();
        std::fs::write(&logo_path, png).unwrap();
        let mut img = Rgba8::new(400, 300);
        img.data.iter_mut().for_each(|p| *p = [0, 0, 0, 255]);
        let wm = Watermark {
            image: logo_path.to_string_lossy().into(),
            image_width: 0.25,
            opacity: 1.0,
            inset_x: 0.0,
            inset_y: 0.0,
            ..Default::default()
        };
        draw_watermark(&mut img, &wm);
        // 100 px wide × 50 px high in the bottom-right corner
        assert!(img.get(310, 280)[0] > 200, "opaque half: {:?}", img.get(310, 280));
        assert_eq!(img.get(390, 280), [0, 0, 0, 255], "transparent half leaves the photo");
        assert_eq!(img.get(310, 240), [0, 0, 0, 255], "above the logo");
        assert_eq!(img.get(10, 10), [0, 0, 0, 255]);
        // 30 px from the right edge and 15 px from the bottom: x 270..370, y 235..285
        let mut img = Rgba8::new(400, 300);
        img.data.iter_mut().for_each(|p| *p = [0, 0, 0, 255]);
        draw_watermark(&mut img, &Watermark { inset_x: 0.1, inset_y: 0.05, ..wm.clone() });
        assert!(img.get(272, 283)[0] > 200, "inside the moved logo: {:?}", img.get(272, 283));
        assert_eq!(img.get(267, 283), [0, 0, 0, 255], "left of the logo");
        assert_eq!(img.get(272, 288), [0, 0, 0, 255], "below the logo");
        // turned: 180° puts the opaque half on the right; 90° clockwise puts it on top of a 50 × 100 box
        let turned = |rotation: u16| {
            let mut img = Rgba8::new(400, 300);
            img.data.iter_mut().for_each(|p| *p = [0, 0, 0, 255]);
            draw_watermark(&mut img, &Watermark { rotation, ..wm.clone() });
            img
        };
        let half = turned(180);
        assert!(half.get(390, 280)[0] > 200 && half.get(310, 280) == [0, 0, 0, 255]);
        let quarter = turned(90);
        assert!(quarter.get(375, 220)[0] > 200, "top half of the turned logo: {:?}", quarter.get(375, 220));
        assert_eq!(quarter.get(375, 280), [0, 0, 0, 255], "its transparent half below");
        assert_eq!(quarter.get(340, 220), [0, 0, 0, 255], "left of the 50 px wide box");
        assert!(quarter.get(352, 202)[0] > 200 && quarter.get(398, 248)[0] > 200, "the whole box is covered");
        // three quarter turns: the opaque half at the bottom
        let three = turned(270);
        assert!(three.get(375, 280)[0] > 200 && three.get(375, 220) == [0, 0, 0, 255]);
        // an image-only watermark survives the params (no text needed)
        let o = ExportOptions::from_json(&json!({"watermark": {"image": logo_path.to_string_lossy(), "imageWidth": 0.1}}));
        assert_eq!(o.watermark.as_ref().map(|w| w.image_width), Some(0.1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An Original's source is read whole, in chunks with a cancel check before each, for every
    /// size around the chunk boundary; a size no buffer can hold is an error, never an abort.
    #[test]
    fn a_source_file_is_read_in_chunks_with_a_check_before_each() {
        let dir = lcc_testkit::TempDir::new("export-source-read");
        let chunk = SOURCE_READ_CHUNK as usize;
        for len in [0, 1, chunk - 1, chunk, chunk + 1, 2 * chunk, 2 * chunk + 3] {
            let path = dir.path().join(format!("f{len}.bin"));
            let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            std::fs::write(&path, &data).unwrap();
            let checks = std::cell::Cell::new(0usize);
            let read = read_source_file(&path.to_string_lossy(), &|| {
                checks.set(checks.get() + 1);
                Ok(())
            })
            .unwrap();
            assert!(read == data, "{len} bytes read back differently");
            // one check per chunk read, and one before the read that finds the end
            assert_eq!(checks.get(), len.div_ceil(chunk) + 1, "{len} bytes");
            let cancelled = read_source_file(&path.to_string_lossy(), &|| Err(CANCELLED.to_string()));
            assert_eq!(cancelled, Err(CANCELLED.to_string()), "{len} bytes");
        }
        for len in [u64::MAX, isize::MAX as u64 + 1, isize::MAX as u64] {
            let e = source_buffer("big.mov", len).unwrap_err();
            assert!(e.contains("big.mov") && e.contains("too large"), "{len}: {e}");
        }
        assert!(read_source_file(&dir.path().join("missing.mov").to_string_lossy(), &|| Ok(())).is_err(), "a missing file is an error");
    }

    #[test]
    fn naming_and_params() {
        let o = ExportOptions::from_json(&serde_json::json!({"format": "jpg", "quality": 150, "longEdge": 2048, "naming": "{name}-{seq}"}));
        assert_eq!(o.format, ExportFormat::Jpeg);
        assert_eq!(o.quality, 100);
        assert_eq!(o.resize, Some(Resize { dont_enlarge: true, height: 0, ..Resize::long_edge(2048) }));
        assert_eq!(o.file_name_for(&named("IMG/1.png"), &Catalog::new(), 7), "IMG_1-007.jpg");
        assert_eq!(o.ppi, 240);
        let orig = ExportOptions { format: ExportFormat::Original, naming: "{name}-{seq}".into(), ..Default::default() };
        assert_eq!(orig.file_name_for(&named("DSC_1.NEF"), &Catalog::new(), 2), "DSC_1-002.NEF");
        assert_eq!(orig.file_name_for(&named("noext"), &Catalog::new(), 1), "noext-001");
        assert_eq!(ExportOptions { format: ExportFormat::Dng, ..Default::default() }.file_name_for(&named("a.cr2"), &Catalog::new(), 1), "a.dng");
    }

    /// Titles become file names Windows can create: no forbidden or control characters, no trailing
    /// dot, no reserved device name (issue #2140).
    #[test]
    fn export_names_are_valid_on_windows() {
        let mut p = named("IMG_1.jpg");
        let o = ExportOptions { naming: "{title}".into(), ..Default::default() };
        for (title, want) in [
            ("What?", "What_.jpg"),
            ("\"Best\" <of> a|b*c", "_Best_ _of_ a_b_c.jpg"),
            ("tab\there", "tab_here.jpg"),
            ("ends with dots...", "ends with dots.jpg"),
            ("CON", "CON_.jpg"),
            ("nul.tar", "nul_.tar.jpg"),
            ("com7", "com7_.jpg"),
            ("COM0", "COM0.jpg"),
            ("Console", "Console.jpg"),
        ] {
            p.meta.title = title.into();
            assert_eq!(o.file_name_for(&p, &Catalog::new(), 1), want, "{title:?}");
        }
    }

    fn named(file_name: &str) -> lcc_catalog::Photo {
        use lcc_catalog::{Photo, PhotoId, Source};
        Photo::new(PhotoId(1), Source::Demo { scene: 0 }, file_name, "", 1, 1, "2026-01-01T00:00:00")
    }

    /// Export naming takes the same tokens as Rename Photos and import renaming.
    #[test]
    fn naming_uses_the_rename_tokens() {
        let mut p = named("DSC_0815.NEF");
        p.captured = Some("2026-09-30T14:05:09".into());
        p.meta.camera = "Model X/2".into();
        p.meta.title = "Harbour".into();
        p.rating = 5;
        let o = |naming: &str| ExportOptions { naming: naming.into(), start_number: 9, ..Default::default() };
        assert_eq!(o("{date:%Y-%m-%d}_{title}_{seq:2}").file_name_for(&p, &Catalog::new(), 1), "2026-09-30_Harbour_09.jpg");
        assert_eq!(o("{camera}-{num}-{rating}").file_name_for(&p, &Catalog::new(), 1), "Model X_2-0815-5.jpg", "path separators become _");
        assert_eq!(o("{name}-{seq}").file_name_for(&p, &Catalog::new(), 3), "DSC_0815-011.jpg", "a bare {{seq}} keeps its 3 digits");
        assert_eq!(o("{ext}_{name}").file_name_for(&p, &Catalog::new(), 1), "NEF_DSC_0815.jpg");
        // nothing left after expanding: the original name
        p.meta.title.clear();
        assert_eq!(o("{title}").file_name_for(&p, &Catalog::new(), 1), "DSC_0815.jpg");
    }

    /// A template's custom text counts toward the expansion's length cap however often the
    /// template repeats `{custom}`, and is at most `MAX_TEXT` characters, used as typed (its own
    /// braces aren't expanded again). Hostile texts and templates give a name, never a panic.
    #[test]
    fn custom_text_stays_within_the_name_length_cap() {
        use crate::rename::{MAX_EXPANDED_BYTES, MAX_TEXT};
        let p = named("a.jpg");
        let o = |naming: String, custom_text: String| ExportOptions { naming, custom_text, ..Default::default() };
        let name = o("{custom}".repeat(1000), "x".repeat(4096)).file_name_for(&p, &Catalog::new(), 1);
        assert!(name.len() <= MAX_EXPANDED_BYTES + ".jpg".len(), "a name of {} bytes (cap {MAX_EXPANDED_BYTES})", name.len());
        assert_eq!(o("{custom}-{seq}".into(), "y".repeat(500)).file_name_for(&p, &Catalog::new(), 1), format!("{}-001.jpg", "y".repeat(MAX_TEXT)));
        assert_eq!(o("{custom}".into(), "  Trip {name} ".into()).file_name_for(&p, &Catalog::new(), 1), "Trip {name}.jpg");
        assert_eq!(o("{Custom}_{name}".into(), "Trip".into()).file_name_for(&p, &Catalog::new(), 1), "Trip_a.jpg", "tokens ignore case");
        for (naming, custom) in [
            ("{custom}".repeat(200_000), "é".repeat(MAX_TEXT * 4)),
            ("{custom}{".repeat(10_000), "{custom}".repeat(500)),
            ("{custom}".into(), "\0/\\:*?\"<>|\u{7}".repeat(300)),
            ("{custom}".into(), String::new()),
            ("{custom}".into(), " ".repeat(10_000)),
            ("{custom:5}{text:{custom}}".into(), "z".into()),
        ] {
            let name = o(naming.clone(), custom).file_name_for(&p, &Catalog::new(), 1);
            assert!(name.len() <= MAX_EXPANDED_BYTES + ".jpg".len() && !name.contains(['/', '\\', '\0']), "{} bytes", name.len());
        }
    }

    /// A name built from a long `{title}` is cut at a character boundary so that the file fits the
    /// 255 bytes a file system takes, with room left for a collision number and a sidecar; the cut is
    /// reported (FX-224). Boundary: the longest stem that fits, one byte less, one byte more, and a
    /// multi-byte character straddling the cut.
    #[test]
    fn a_long_title_is_cut_to_the_file_system_name_length() {
        use crate::rename::{MAX_NAME_BYTES, NAME_SPARE_BYTES};
        let mut p = named("a.jpg");
        let o = ExportOptions { naming: "{title}".into(), ..Default::default() };
        let room = MAX_NAME_BYTES - NAME_SPARE_BYTES - ".jpg".len();
        let mut at = |title: String| {
            p.meta.title = title;
            o.file_name_and_cut(&p, &Catalog::new(), 1)
        };
        let (name, cut) = at("x".repeat(room));
        assert_eq!((name.len(), cut), (room + 4, false), "exactly the room: kept whole");
        let (name, cut) = at("x".repeat(room - 1));
        assert_eq!((name.len(), cut), (room + 3, false), "one byte below: kept whole");
        let (name, cut) = at("x".repeat(room + 1));
        assert_eq!((name, cut), (format!("{}.jpg", "x".repeat(room)), true), "one byte above: cut to the room");
        // a two-byte character that starts at the last byte of the room goes whole or not at all
        let (name, cut) = at(format!("{}é", "x".repeat(room - 1)));
        assert_eq!((name, cut), (format!("{}.jpg", "x".repeat(room - 1)), true), "é straddles the cut: dropped");
        let (name, cut) = at(format!("{}é", "x".repeat(room - 2)));
        assert_eq!((name.len(), cut), (room + 4, false), "é ends at the cut: kept");
        // a cut that leaves a dot or space at the end drops it (a name can't end in one)
        let (name, cut) = at(format!("{}. . y", "x".repeat(room - 1)));
        assert_eq!((name, cut), (format!("{}.jpg", "x".repeat(room - 1)), true), "trailing dot dropped");
        // every format: the whole name, extension included, fits with the spare
        for format in [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Original] {
            let o = ExportOptions { naming: "{title}{creator}{folder}".into(), format, ..Default::default() };
            let mut p = named("DSC_1.NEF");
            p.meta.title = "t".repeat(1 << 20);
            p.meta.creator = "ü".repeat(1 << 19);
            let (name, cut) = o.file_name_and_cut(&p, &Catalog::new(), 1);
            assert!(cut && name.len() <= MAX_NAME_BYTES - NAME_SPARE_BYTES, "{format:?}: {} bytes", name.len());
            assert_eq!(o.file_name_for(&p, &Catalog::new(), 1), name);
        }
        // a name that never reaches the limit is not reported
        assert!(!ExportOptions::default().file_name_and_cut(&named("a.jpg"), &Catalog::new(), 1).1);
    }

    /// A subfolder name is refused past the 255 bytes a file system takes (FX-224): at, below and above the limit, and a
    /// multi-byte character straddling it.
    #[test]
    fn a_subfolder_name_is_at_most_the_file_system_length() {
        let max = crate::rename::MAX_NAME_BYTES;
        assert_eq!(subfolder_problem(&"a".repeat(max)), None, "exactly 255 bytes");
        assert_eq!(subfolder_problem(&"a".repeat(max - 1)), None);
        assert!(subfolder_problem(&"a".repeat(max + 1)).is_some_and(|w| w.contains("255")), "one byte over");
        assert!(subfolder_problem(&format!("{}é", "a".repeat(max - 1))).is_some(), "é straddles the limit: 256 bytes");
        assert_eq!(subfolder_problem(&format!("{}é", "a".repeat(max - 2))), None, "é ends at the limit");
    }

    /// A WebP export past the format's side limit is refused before anything is rendered (FX-226): at the limit,
    /// one pixel below, one above, on either side, for lossy (16,383) and lossless (16,384) files, and never for
    /// another format.
    #[test]
    fn a_webp_past_its_side_limit_is_refused_before_rendering() {
        let o = |format, webp_lossless| ExportOptions { format, webp_lossless, ..Default::default() };
        for (lossless, max) in [(true, 16_384usize), (false, if lcc_codecs::WEBP_LOSSY { 16_383 } else { 16_384 })] {
            let webp = o(ExportFormat::Webp, lossless);
            assert_eq!(side_limit_refusal(&webp, (max, 100)), None, "lossless {lossless}: at the limit");
            assert_eq!(side_limit_refusal(&webp, (max - 1, max - 1)), None, "one below");
            for size in [(max + 1, 100), (100, max + 1), (max + 1, max + 1)] {
                let why = side_limit_refusal(&webp, size).unwrap_or_default();
                assert!(why.contains(&max.to_string()) && why.contains(&format!("{} × {}", size.0, size.1)), "{size:?}: {why:?}");
            }
        }
        assert_eq!(lcc_codecs::webp_max_side(true), 16_383);
        assert_eq!(lcc_codecs::webp_max_side(false), 16_384);
        for format in [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Original] {
            assert_eq!(side_limit_refusal(&o(format, false), (60_000, 60_000)), None, "{format:?}");
        }
    }

    /// The accepted ranges of the numeric options are one set: `validate` takes each end and refuses one past it,
    /// `from_json` clamps to it, and a start number of 0 names from 1 like 1 does (the Lightroom importer passes it)
    /// (FX-238). Pinned at, below and above each end.
    #[test]
    fn the_numeric_export_options_share_their_accepted_ranges() {
        let ok = |p: serde_json::Value| ExportOptions::validate("app.export", &p).is_ok();
        for (key, (lo, hi)) in [("startNumber", START_NUMBER_RANGE), ("ppi", PPI_RANGE), ("limitKb", LIMIT_KB_RANGE)] {
            assert!(ok(json!({ key: lo })) && ok(json!({ key: hi })), "{key}: the ends");
            assert!(ok(json!({ key: lo + 1 })) && ok(json!({ key: hi - 1 })), "{key}: just inside");
            assert!(!ok(json!({ key: u64::from(hi) + 1 })), "{key}: above");
            assert!(!ok(json!({ key: i64::from(lo) - 1 })), "{key}: below");
        }
        assert_eq!(START_NUMBER_RANGE, (0, 999_999));
        assert_eq!(ExportOptions::from_json(&json!({"startNumber": 5_000_000})).start_number, START_NUMBER_RANGE.1);
        assert_eq!(ExportOptions::from_json(&json!({"ppi": 70_000})).ppi, PPI_RANGE.1 as u16);
        assert_eq!(ExportOptions::from_json(&json!({"limitKb": 1u64 << 40})).limit_kb, Some(LIMIT_KB_RANGE.1));
        let size = |v: f64| ok(json!({ "longEdge": v }));
        assert!(size(RESIZE_VALUE_RANGE.0) && size(RESIZE_VALUE_RANGE.1) && !size(RESIZE_VALUE_RANGE.1 * 2.0) && !size(-1.0));
        // start number 0 is accepted and names like 1: the first and second files get the same names as with 1
        let p = named("a.jpg");
        let o = |start_number| ExportOptions { naming: "{seq}".into(), start_number, ..Default::default() };
        for seq in [1, 2, 3] {
            assert_eq!(o(0).file_name_for(&p, &Catalog::new(), seq), o(1).file_name_for(&p, &Catalog::new(), seq), "seq {seq}");
        }
        assert_eq!(
            (o(0).file_name_for(&p, &Catalog::new(), 1), o(0).file_name_for(&p, &Catalog::new(), 2), o(2).file_name_for(&p, &Catalog::new(), 1)),
            ("001.jpg".into(), "002.jpg".into(), "002.jpg".into())
        );
    }

    /// What the Export dialog's naming help says is what an export does (FX-225): its examples are the names it writes,
    /// forbidden characters become `_`, the format's extension is added, and a title that contains the text `{custom}` is
    /// not replaced by the Custom text.
    #[test]
    fn the_export_naming_help_describes_what_export_writes() {
        use crate::rename::{TemplateKind, sample_photo};
        let p = sample_photo();
        let name = |naming: &str, custom: &str| {
            ExportOptions { naming: naming.into(), custom_text: custom.into(), ..Default::default() }.file_name_for(&p, &Catalog::new(), 1)
        };
        for tag in ["{seq}", "{seq:2}", "{custom}", "{name}", "{date}", "{title}", "{ext}"] {
            assert_eq!(name(tag, "Gallery"), format!("{}.jpg", TemplateKind::Export.example(tag)), "{tag}");
        }
        assert_eq!(name("{camera}:{seq}", ""), "Canon EOS R5_001.jpg", "a forbidden character becomes _, a file gets the format's extension");
        let mut titled = sample_photo();
        titled.meta.title = "About {custom} {Custom}".into();
        let o = ExportOptions { naming: "{title}-{custom}".into(), custom_text: "Trip".into(), ..Default::default() };
        assert_eq!(o.file_name_for(&titled, &Catalog::new(), 1), "About {custom} {Custom}-Trip.jpg", "the literal text in a title stays");
    }

    #[test]
    fn params_round_trip() {
        let o = ExportOptions {
            format: ExportFormat::Tiff,
            quality: 70,
            resize: Some(Resize { mode: ResizeMode::Megapixels, value: 12.5, height: 0, dont_enlarge: false }),
            ppi: 300,
            limit_kb: Some(500),
            sharpen: SharpenFor::Glossy,
            naming: "{date}-{name}-{seq}".into(),
            start_number: 42,
            subfolder: "Client".into(),
            conflict: Conflict::Skip,
            tiff_compression: TiffCompression::Lzw,
            metadata: MetadataPolicy::Copyright,
            remove_location: true,
            watermark: Some(Watermark { text: "© LC".into(), ..Default::default() }),
            color_space: OutputSpace::ProPhoto,
            bit_depth: Some(16),
            ..Default::default()
        };
        assert_eq!(ExportOptions::from_json(&o.to_json()), o);
        let full = ExportOptions::default();
        assert_eq!(ExportOptions::from_json(&full.to_json()), full);
        assert!(ExportOptions::has_size_param(&full.to_json()), "full size is explicit");
        let mut p = named("IMG.png");
        p.captured = Some("2026-09-30T10:00:00".into());
        // (Copyright Only writes no capture date, so the name holds none either)
        assert_eq!(o.file_name_for(&p, &Catalog::new(), 2), "IMG-043.tif");
        let all = ExportOptions { metadata: MetadataPolicy::All, remove_location: false, ..o };
        assert_eq!(all.file_name_for(&p, &Catalog::new(), 2), "20260930-IMG-043.tif");
    }

    /// The format list is one list: it holds every variant once, each name reads back as its own format and is the
    /// spelling serde writes (what `to_json` and a preset hold, what the MCP schema offers), the refusal names every
    /// format, and an extension picks its format whatever the case.
    #[test]
    fn the_format_list_holds_every_format_and_agrees_with_parse_and_serde() {
        // an exhaustive match: a variant added to the enum stops this compiling until it has an index here, and
        // `ALL` must then hold it at that index
        fn index(f: ExportFormat) -> usize {
            match f {
                ExportFormat::Jpeg => 0,
                ExportFormat::Png => 1,
                ExportFormat::Tiff => 2,
                ExportFormat::Psd => 3,
                ExportFormat::Webp => 4,
                ExportFormat::Avif => 5,
                ExportFormat::Jxl => 6,
                ExportFormat::Exr => 7,
                ExportFormat::Dng => 8,
                ExportFormat::RenderedDng => 9,
                ExportFormat::Original => 10,
            }
        }
        let mut seen = vec![false; ExportFormat::ALL.len()];
        for f in ExportFormat::ALL {
            assert!(!std::mem::replace(&mut seen[index(f)], true), "{f:?} is listed twice");
            assert_eq!(ExportFormat::parse(f.name()), Some(f), "{}", f.name());
            assert_eq!(ExportFormat::parse(&f.name().to_ascii_uppercase()), Some(f));
            assert_eq!(serde_json::to_value(f).ok(), Some(json!(f.name())), "serde spells {f:?} differently from its name");
        }
        assert!(seen.iter().all(|s| *s), "a format is missing from ExportFormat::ALL: {seen:?}");
        assert_eq!(ExportFormat::NAMES, ExportFormat::ALL.map(ExportFormat::name));
        assert_eq!(ExportFormat::NAMES.len(), 11);
    }

    /// An extension picks a still format or a movie format, in any case; one that names nothing is refused with the
    /// extensions that do work.
    #[test]
    fn an_extension_picks_a_format_or_is_refused_with_the_extensions_that_work() {
        use crate::export_video::VideoFormat;
        for (path, pick) in [
            ("a.jpg", Some(ExtensionPick::Still(ExportFormat::Jpeg))),
            ("/x.png/a.TIF", Some(ExtensionPick::Still(ExportFormat::Tiff))),
            ("a.dng", Some(ExtensionPick::Still(ExportFormat::Dng))),
            ("a.mp4", Some(ExtensionPick::Movie(VideoFormat::H264))),
            ("a.MOV", Some(ExtensionPick::Movie(VideoFormat::ProRes))),
            ("a.xyz", None),
            ("a", None),
            ("a.", None),
            ("/x.png/a", None),
        ] {
            assert_eq!(ExtensionPick::of(path), pick, "{path}");
        }
        let why = ExtensionPick::refusal("a.bin", "name the format");
        assert!(why.starts_with("a.bin: unknown extension") && why.ends_with("or name the format)"), "{why}");
        for f in ExportFormat::ALL.iter().filter(|f| **f != ExportFormat::Original) {
            assert!(why.contains(&format!(".{}", f.extension())), "{f:?}: {why}");
        }
        assert!(why.contains(".mp4") && why.contains(".mov"), "{why}");
    }

    /// A format refusal names every format that is accepted.
    #[test]
    fn the_format_refusal_names_every_format() {
        let why = ExportOptions::from_params(&json!({"format": "gif"})).err().map(|e| e.to_string()).unwrap_or_default();
        for name in ExportFormat::NAMES {
            assert!(why.contains(name), "{name}: {why}");
        }
    }

    /// A pixel size under one pixel, a `resize` without its value or a box without its height is refused: each used to
    /// write a 1 px file, or 2048 px whatever was asked. At one pixel, and at 0 (full size), they are read.
    #[test]
    fn a_size_that_would_be_read_as_something_else_is_refused() {
        let err = |p: serde_json::Value| ExportOptions::from_params(&p).err().map(|e| e.to_string());
        for key in ["longEdge", "shortEdge", "width", "height"] {
            assert!(err(json!({ key: 0.5 })).is_some_and(|e| e.contains("at least 1 pixel")), "{key}");
            assert!(err(json!({ key: 0.999 })).is_some(), "{key}");
            for ok in [json!(0), json!(1), json!(1.5)] {
                assert_eq!(err(json!({ key: ok })), None, "{key} {ok}");
            }
        }
        assert!(err(json!({"width": 1000, "height": 0.5})).is_some());
        assert_eq!(err(json!({"megapixels": 0.5})), None, "megapixels and percent are not pixels");
        assert_eq!(err(json!({"percent": 0.5})), None);
        let resize = |r: serde_json::Value| err(json!({ "resize": r }));
        for mode in ["longEdge", "shortEdge", "width", "height"] {
            assert!(resize(json!({"mode": mode})).is_some_and(|e| e.contains("needs `value`")), "{mode}");
            assert!(resize(json!({"mode": mode, "value": 0.5})).is_some(), "{mode}");
            assert!(resize(json!({"mode": mode, "value": -1})).is_some(), "{mode}");
            // the height only matters to a box
            for v in [0, 1] {
                assert_eq!(resize(json!({"mode": mode, "value": v, "height": 0})), None, "{mode} {v}");
            }
        }
        for mode in ["widthHeight", "dimensions"] {
            assert!(resize(json!({"mode": mode, "value": 1000, "height": 0})).is_some_and(|e| e.contains("needs `height`")), "{mode}");
            assert!(resize(json!({"mode": mode, "value": 1000})).is_some(), "{mode}: a height left out");
            assert!(resize(json!({"mode": mode, "value": 1000, "height": 0.5})).is_some(), "{mode}");
            assert_eq!(resize(json!({"mode": mode, "value": 1000, "height": 1})), None, "{mode}");
            assert_eq!(resize(json!({"mode": mode, "value": 0, "height": 0})), None, "{mode}: full size");
        }
        for mode in ["megapixels", "percent"] {
            assert_eq!(resize(json!({"mode": mode, "value": 0.5})), None, "{mode}");
            assert!(resize(json!({"mode": mode})).is_some(), "{mode}");
        }
        assert!(resize(json!({"value": 1.0e10})).is_some(), "past the range");
    }

    /// Stored metadata field lists are held to the limits a caller's are: keys past them are dropped, not collected.
    #[test]
    fn stored_unknown_metadata_fields_are_bounded() {
        let read = |keys: Vec<String>| MetadataFields::from_json(Some(&json!(keys))).unknown.len();
        let numbered = |n: usize| (0..n).map(|i| format!("k{i}")).collect::<Vec<_>>();
        assert_eq!((read(numbered(63)), read(numbered(64)), read(numbered(65))), (63, 64, 64));
        assert_eq!((read(vec!["k".repeat(63)]), read(vec!["k".repeat(64)]), read(vec!["k".repeat(65)])), (1, 1, 0));
        assert_eq!(read(vec![String::new()]), 0);
        // a known group after the limit is still read
        let mut keys = numbered(80);
        keys.push("copyright".into());
        assert!(MetadataFields::from_json(Some(&json!(keys))).has(MetadataGroup::Copyright));
    }

    /// A photo whose name cleans to nothing (only dots and spaces before the extension) gives a visible file.
    #[test]
    fn a_name_that_cleans_to_nothing_is_not_a_hidden_file() {
        let catalog = Catalog::new();
        let jpeg = ExportOptions { naming: "{title}".into(), ..Default::default() };
        assert_eq!(jpeg.file_name_for(&named("..jpg"), &catalog, 1), "photo.jpg");
        assert_eq!(jpeg.file_name_for(&named(" . .jpg"), &catalog, 1), "photo.jpg");
        let original = ExportOptions { format: ExportFormat::Original, ..jpeg };
        assert_eq!(original.file_name_for(&named("..jpg"), &catalog, 1), "photo.jpg");
    }

    /// The size keys are one definition: every key in `SIZE_PARAMS` is an option, is read by `from_json` as a size, is
    /// accepted by `validate` with a good value and refused with a bad one; every option `from_json` reads as a size
    /// is in `SIZE_PARAMS`; and every key `to_json` writes for a size is in it. A size key added to one reader and not
    /// the others (a preset's old size would then beat the caller's) fails here.
    #[test]
    fn every_size_key_is_listed_read_and_checked_alike() {
        let good = |key: &str| if key == "resize" { json!({"mode": "longEdge", "value": 1000}) } else { json!(1000) };
        for key in SIZE_PARAMS {
            assert!(OPTION_PARAMS.contains(key), "{key} is not in OPTION_PARAMS");
            let p = json!({ *key: good(key) });
            assert!(ExportOptions::from_json(&p).resize.is_some(), "from_json does not read {key} as a size");
            assert!(ExportOptions::validate("t", &p).is_ok(), "validate refuses a good {key}");
            let bad = if *key == "resize" { json!(5) } else { json!(-1) };
            assert!(ExportOptions::validate("t", &json!({ *key: bad })).is_err(), "validate accepts a bad {key}");
        }
        for key in OPTION_PARAMS {
            let read_as_size = ExportOptions::from_json(&json!({ *key: 1000 })).resize.is_some()
                || ExportOptions::from_json(&json!({ *key: {"mode": "longEdge", "value": 1000} })).resize.is_some();
            assert_eq!(read_as_size, SIZE_PARAMS.contains(key), "{key}: read as a size by from_json vs listed in SIZE_PARAMS");
        }
        // what the writer gives back is inside the list, for every way of sizing
        for resize in [None, Some(Resize { mode: ResizeMode::LongEdge, value: 1000.0, height: 0, dont_enlarge: true })] {
            let written = ExportOptions { resize, ..Default::default() }.to_json();
            let o = written.as_object().expect("an object");
            for key in o.keys().filter(|k| ["resize", "longEdge", "shortEdge", "width", "height", "megapixels", "percent"].contains(&k.as_str())) {
                assert!(SIZE_PARAMS.contains(&key.as_str()), "{key} is written as a size but is not in SIZE_PARAMS");
            }
        }
    }

    /// The option list has no key twice and shares none with the targets, and holds what it held before it was built
    /// from parts (an option dropped from it would be refused as unknown).
    #[test]
    fn the_option_list_is_whole_and_apart_from_the_targets() {
        let mut seen = std::collections::HashSet::new();
        for key in OPTION_PARAMS {
            assert!(seen.insert(*key), "{key} is listed twice");
            assert!(!TARGET_PARAMS.contains(key), "{key} is both an option and a target");
        }
        for key in PLACEMENT_PARAMS.iter().chain(SIZE_PARAMS) {
            assert!(OPTION_PARAMS.contains(key), "{key}");
        }
        // every key `to_json` writes for the default options is an option
        for key in ExportOptions::default().to_json().as_object().into_iter().flat_map(|o| o.keys()) {
            assert!(OPTION_PARAMS.contains(&key.as_str()), "to_json writes {key}, which is not in OPTION_PARAMS");
        }
        assert_eq!(OPTION_PARAMS.len(), 44);
    }

    #[test]
    fn a_null_size_is_not_a_size() {
        for key in SIZE_PARAMS {
            assert!(!ExportOptions::has_size_param(&json!({ *key: null })), "{key}");
            assert!(ExportOptions::has_size_param(&json!({ *key: 0 })), "{key}");
        }
    }

    /// The default size, for the MCP tool and the headless backend alike: a picture's, never a copy's or a movie's, and
    /// never over a size any layer (the call or its preset) names.
    #[test]
    fn the_default_size_applies_to_a_rendered_picture_with_no_size_and_no_movie_path() {
        let default = Some(Resize::long_edge(DEFAULT_EXPORT_LONG_EDGE));
        let on = |layers: &[serde_json::Value], format: Option<ExportFormat>| {
            let refs: Vec<&serde_json::Value> = layers.iter().collect();
            ExportOptions::default_size(&refs, format)
        };
        assert_eq!(on(&[json!({})], None), default, "a call that names nothing");
        assert_eq!(on(&[json!({"path": "a.png"})], None), default);
        assert_eq!(on(&[json!({"longEdge": null})], None), default, "null is not given");
        // a size in any layer: the call's, or its preset's (a size of 0 is full size, named)
        for size in SIZE_PARAMS {
            assert_eq!(on(&[json!({ *size: 5 })], None), None, "{size}");
            assert_eq!(on(&[json!({}), json!({ *size: 0 })], None), None, "a preset's {size}");
        }
        // a copy of the original, or a DNG, is written as it is; the format may be the call's, the preset's, or its path's
        assert_eq!(on(&[json!({"format": "original"})], None), None);
        assert_eq!(on(&[json!({}), json!({"format": "dng"})], None), None);
        assert_eq!(on(&[json!({"path": "a.DNG"})], None), None);
        assert_eq!(on(&[json!({"format": "jpeg"}), json!({"format": "dng"})], None), default, "the call's format wins over its preset's");
        assert_eq!(on(&[json!({"format": "png", "path": "a.dng"})], None), default, "a format named beats the extension");
        assert_eq!(on(&[json!({"path": "a.xyz"})], None), default, "an extension that names nothing leaves the format to the export");
        // a format the caller resolved is the one that counts
        assert_eq!(on(&[json!({})], Some(ExportFormat::Original)), None);
        assert_eq!(on(&[json!({})], Some(ExportFormat::Png)), default);
        // a path that names a movie is a clip's movie, whatever else is said (the extension's case does not matter)
        for path in ["a.mp4", "a.MOV", "dir.d/a.mp4"] {
            assert_eq!(on(&[json!({ "path": path })], None), None, "{path}");
            assert_eq!(on(&[json!({ "path": path, "format": "png" })], Some(ExportFormat::Png)), None, "{path}");
        }
        assert_eq!(on(&[json!({"path": "dir.mp4/a.png"})], None), default, "the dots of a folder name are not an extension");
        // applying it marks the size as nobody's choice
        let mut o = ExportOptions::default();
        assert!(o.apply_default_size(&json!({})) && o.size_is_default && o.resize == default);
        let mut o = ExportOptions::default();
        assert!(!o.apply_default_size(&json!({"longEdge": 0})) && !o.size_is_default && o.resize.is_none());
    }

    #[test]
    fn resize_modes() {
        let size = |p: serde_json::Value, w: f64, h: f64| ExportOptions::from_json(&p).resize.map(|r| r.apply(w, h));
        // a 6000 × 4000 landscape and a 4000 × 6000 portrait
        assert_eq!(size(json!({"longEdge": 1500}), 6000.0, 4000.0), Some((1500, 1000)));
        assert_eq!(size(json!({"longEdge": 1500}), 4000.0, 6000.0), Some((1000, 1500)));
        assert_eq!(size(json!({"shortEdge": 1080}), 6000.0, 4000.0), Some((1620, 1080)));
        assert_eq!(size(json!({"width": 3000}), 4000.0, 6000.0), Some((3000, 4500)));
        assert_eq!(size(json!({"height": 1000}), 6000.0, 4000.0), Some((1500, 1000)));
        // W × H fits either orientation: the long edge gets the larger number
        assert_eq!(size(json!({"width": 1000, "height": 800}), 6000.0, 4000.0), Some((1000, 667)));
        assert_eq!(size(json!({"width": 1000, "height": 800}), 4000.0, 6000.0), Some((667, 1000)));
        assert_eq!(size(json!({"width": 1000, "height": 500}), 6000.0, 4000.0), Some((750, 500)));
        assert_eq!(size(json!({"width": 270, "height": 337, "fit": "dimensions"}), 480.0, 320.0), Some((337, 225)));
        // Width & Height (`fit: widthHeight`) binds each edge to its own number: W limits the width, H the height (#1620)
        assert_eq!(size(json!({"width": 270, "height": 337, "fit": "widthHeight"}), 480.0, 320.0), Some((270, 180)));
        assert_eq!(size(json!({"width": 270, "height": 337, "fit": "widthHeight"}), 320.0, 480.0), Some((225, 337)));
        assert_eq!(size(json!({"width": 240, "height": 300, "fit": "widthHeight"}), 480.0, 320.0), Some((240, 160)));
        // `fit` only matters with both numbers
        assert_eq!(size(json!({"width": 1000, "fit": "widthHeight"}), 6000.0, 4000.0), Some((1000, 667)));
        let (w, h) = size(json!({"megapixels": 6}), 6000.0, 4000.0).unwrap();
        assert!(((w * h) as f64 - 6e6).abs() < 6e6 * 0.002, "{w}×{h}");
        assert_eq!(size(json!({"percent": 25}), 6000.0, 4000.0), Some((1500, 1000)));
        // don't enlarge (default) vs enlarge
        assert_eq!(size(json!({"longEdge": 8000}), 6000.0, 4000.0), Some((6000, 4000)));
        assert_eq!(size(json!({"longEdge": 9000, "dontEnlarge": false}), 6000.0, 4000.0), Some((9000, 6000)));
        // full size / absent
        assert_eq!(size(json!({"longEdge": 0}), 6000.0, 4000.0), None);
        assert_eq!(size(json!({}), 6000.0, 4000.0), None);
        assert!(ExportOptions::has_size_param(&json!({"longEdge": 0})) && !ExportOptions::has_size_param(&json!({"quality": 3})));
        // the `resize` object form round-trips (what the dialog and prefs store)
        let r = Resize { mode: ResizeMode::ShortEdge, value: 720.0, height: 0, dont_enlarge: false };
        let back = ExportOptions::from_json(&ExportOptions::resize_json(Some(&r))).resize;
        assert_eq!(back, Some(r));
        let r = Resize { mode: ResizeMode::WidthHeight, value: 270.0, height: 337, dont_enlarge: true };
        assert_eq!(ExportOptions::from_json(&ExportOptions::resize_json(Some(&r))).resize, Some(r));
        assert_eq!(ExportOptions::from_json(&ExportOptions::resize_json(None)).resize, None);
        assert_eq!(ExportOptions::from_json(&json!({"ppi": 300})).ppi, 300);
        // never larger than the encoders' limit, never empty
        assert_eq!(size(json!({"percent": 10000, "dontEnlarge": false}), 6000.0, 4000.0), Some((27713, 18475)), "512 MP at most");
        assert_eq!(size(json!({"width": 70000, "dontEnlarge": false}), 60000.0, 100.0), Some((65535, 109)), "65535 px an edge");
        assert_eq!(size(json!({"width": 1}), 6000.0, 40.0).map(|s| s.1), Some(1));
    }

    /// Typing 20000 for 2000 (or percent 10000) with Don't Enlarge off asked for gigapixels: the
    /// render's first plane alone (34 GB at 65535 × 43690) failed to allocate, which aborts the
    /// process. An enlargement stops at 512 megapixels; full-size and smaller exports of photos
    /// larger than that are untouched.
    #[test]
    fn enlargements_stop_at_512_megapixels() {
        let size = |p: serde_json::Value, w: f64, h: f64| ExportOptions::from_json(&p).resize.map(|r| r.apply(w, h)).unwrap();
        for p in [json!({"longEdge": 60000, "dontEnlarge": false}), json!({"megapixels": 5000}), json!({"percent": 10000, "dontEnlarge": false})] {
            let (w, h) = size(p.clone(), 6000.0, 4000.0);
            assert!((w * h) as f64 <= MAX_ENLARGED_PIXELS * 1.001, "{p}: {w}×{h}");
            assert!((w as f64 / h as f64 - 1.5).abs() < 0.001, "{p}: keeps the shape");
        }
        // below the ceiling an enlargement is as asked
        assert_eq!(size(json!({"longEdge": 12000, "dontEnlarge": false}), 6000.0, 4000.0), (12000, 8000));
        // a 600 MP panorama exports at full size, and smaller, as before; it is never enlarged
        assert_eq!(size(json!({"percent": 100, "dontEnlarge": false}), 30000.0, 20000.0), (30000, 20000));
        assert_eq!(size(json!({"percent": 50}), 30000.0, 20000.0), (15000, 10000));
        assert_eq!(size(json!({"percent": 200, "dontEnlarge": false}), 30000.0, 20000.0), (30000, 20000));
    }

    /// An enlarged export that needs more memory than the computer has is refused with a message,
    /// before it starts; everything else goes ahead.
    #[test]
    fn enlarged_exports_must_fit_the_computers_memory() {
        let gb = 1usize << 30;
        let why = too_big_for_memory((27713, 18475), 24_000_000, 20 * gb, Some(16 * gb)).unwrap();
        assert!(why.contains("27713 × 18475") && why.contains("20 GB") && why.contains("16 GB") && why.contains("smaller size"), "{why}");
        assert_eq!(too_big_for_memory((27713, 18475), 24_000_000, 20 * gb, Some(32 * gb)), None, "fits");
        assert_eq!(too_big_for_memory((27713, 18475), 24_000_000, 20 * gb, Some(20 * gb)), None, "exactly the memory there is");
        assert!(too_big_for_memory((27713, 18475), 24_000_000, 20 * gb, Some(20 * gb - 1)).is_some(), "one byte more than there is");
        assert_eq!(too_big_for_memory((6000, 4000), 24_000_000, 20 * gb, Some(gb)), None, "full size is never refused");
        assert_eq!(too_big_for_memory((3000, 2000), 24_000_000, 20 * gb, Some(gb)), None, "nor a smaller export");
        assert_eq!(too_big_for_memory((27713, 18475), 24_000_000, 20 * gb, None), None, "unknown memory");
    }

    #[test]
    fn resize_size_survives_the_render() {
        // the render fits the photo into the size `apply` gives; that must not cost a pixel (#1312)
        let cropped = |r: Resize, w: u32, h: u32, x1: f64| {
            let mut p = named("IMG.ARW");
            (p.width, p.height) = (w, h);
            std::sync::Arc::make_mut(&mut p.develop).crop.geometry.rect = lcc_geom::Rect::new(0.0, 0.0, x1, 1.0);
            let (bw, bh) = output_size(&p, &ExportOptions { resize: Some(r), ..Default::default() });
            lcc_pipeline::output_size(w as usize, h as usize, &p.develop, crate::media::render_lens(&p), &lcc_pipeline::RenderRequest::fit(bw, bh))
        };
        let rendered = |r: Resize, w: u32, h: u32| cropped(r, w, h, 1.0);
        let mode = |mode: ResizeMode, value: f32, height: u32| Resize { mode, value, height, dont_enlarge: true };
        // a frame a hair narrower than 3:2 (a raw's default crop in floats) puts 1333 × 1.5 just under 1999.5
        let hair = 1.0 - 1e-9;
        assert_eq!(cropped(Resize::long_edge(2000), 6000, 4000, hair), (2000, 1333));
        assert_eq!(cropped(Resize::long_edge(2048), 6000, 4000, hair), (2048, 1365));
        assert_eq!(cropped(mode(ResizeMode::Width, 2000.0, 0), 6000, 4000, hair), (2000, 1333));
        assert_eq!(cropped(mode(ResizeMode::ShortEdge, 1333.0, 0), 6000, 4000, hair), (2000, 1333));
        assert_eq!(cropped(mode(ResizeMode::Height, 1333.0, 0), 6000, 4000, hair), (2000, 1333));
        assert_eq!(rendered(Resize::long_edge(2000), 4000, 6000), (1333, 2000));
        // 3:2, 4:3, 16:9, 1:1 and their portraits, every mode: the render keeps what `apply` says
        for (w, h) in [(6000u32, 4000u32), (6240, 4160), (4032, 3024), (5184, 3888), (3840, 2160), (6000, 3375), (4000, 4000)] {
            for (w, h) in [(w, h), (h, w)] {
                for value in [1000.0, 1080.0, 1333.0, 2000.0, 2048.0, 2500.0, 3000.0] {
                    for r in [
                        Resize::long_edge(value as u32),
                        mode(ResizeMode::ShortEdge, value, 0),
                        mode(ResizeMode::Width, value, 0),
                        mode(ResizeMode::Height, value, 0),
                        mode(ResizeMode::Dimensions, value, 1365),
                        mode(ResizeMode::WidthHeight, value, 1365),
                        mode(ResizeMode::Megapixels, value / 1000.0, 0),
                        mode(ResizeMode::Percent, value / 100.0, 0),
                    ] {
                        let want = r.apply(w.into(), h.into());
                        assert_eq!(rendered(r, w, h), want, "{r:?} on {w}×{h}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_resize_past_a_limit_is_said_and_one_within_it_is_not() {
        let enlarge = |value: f32| Resize { mode: ResizeMode::Percent, value, dont_enlarge: false, ..Default::default() };
        // 1000 × 1000 reaches 512 megapixels at about 2262.7 %
        let at = ((MAX_ENLARGED_PIXELS / 1e6).sqrt() * 100.0) as f32;
        assert!(!enlarge(at - 1.0).cut_by_limits(1000.0, 1000.0));
        assert!(enlarge(at + 1.0).cut_by_limits(1000.0, 1000.0));
        // the encoders' longest side, at and past it
        let long = |px: u32| Resize { dont_enlarge: false, ..Resize::long_edge(px) };
        assert!(!long(65_535).cut_by_limits(6000.0, 4.0));
        assert!(long(65_536).cut_by_limits(6000.0, 4.0));
        // Don't Enlarge is what was asked for, not a limit
        assert!(!Resize { dont_enlarge: true, ..enlarge(9000.0) }.cut_by_limits(1000.0, 1000.0));
        // and the export of such a photo says it in its warnings
        let mut s = crate::Session::with_demo();
        let id = s.visible_cloned()[0];
        let job = prepare_export(&mut s, id, &ExportOptions::default(), 1).unwrap();
        assert!(job.notes.is_empty(), "{:?}", job.notes);
        // preparing the enlarged one is refused on a computer with less memory than the job needs
        // (`too_big_for_memory`, "about 18 GB")
        const NEEDS_GIB: usize = 18;
        if let Some(ram) = crate::memory::total_ram().map(|ram| ram >> 30).filter(|ram| *ram < NEEDS_GIB) {
            lcc_testkit::skip!(Memory, "the enlarged export needs {NEEDS_GIB} GiB, this computer has {ram}");
            return;
        }
        let o = ExportOptions { resize: Some(enlarge(10_000.0)), ..Default::default() };
        let job = prepare_export(&mut s, id, &o, 1).unwrap();
        assert!(job.notes.iter().any(|n| n.contains("larger than can be written") && n.contains("512 megapixels")), "{:?}", job.notes);
    }

    #[test]
    fn a_reason_is_named_once_and_stays_translatable() {
        let named = super::naming("a.jpg", "a.jpg: no model".to_string());
        assert_eq!(named, "a.jpg: no model", "already named");
        for why in ["no model", "a.jpg is unreadable", "a.jpg.bak: gone", "b.jpg: gone"] {
            let named = super::naming("a.jpg", why.to_string());
            assert_eq!(named, format!("a.jpg: {why}"));
            let said = crate::said::recall(&named).expect("kept for the frontend to translate");
            assert_eq!(said.template, "{name}: {why}");
        }
    }

    /// A saved spot with no room for its buffers fails the output, rather than be left out of it: nothing is written, a
    /// file already there stays as it is, and the same export writes it once there is room. The preview on screen still
    /// renders without the spot.
    #[test]
    fn a_saved_spot_too_large_for_memory_fails_the_export_and_writes_nothing() {
        let mut s = crate::Session::with_demo();
        let id = s.visible_cloned()[0];
        let mut d = (*s.develop_of(id).expect("develop")).clone();
        d.spots = vec![lcc_develop::Spot {
            points: vec![lcc_geom::Point::new(0.43, 0.57)],
            size: 0.05,
            source_offset: Some(lcc_geom::Point::new(0.2, 0.0)),
            ..Default::default()
        }];
        s.set_develop(id, d, "Heal").expect("set");
        let dir = lcc_testkit::TempDir::new("spot-too-large");
        let to = Destination::on_disk(dir.path().to_str().expect("a UTF-8 path").to_string(), None);
        let export = |s: &mut crate::Session, conflict: Conflict| {
            let o = ExportOptions { resize: Some(Resize::long_edge(200)), conflict, ..Default::default() };
            export_batch(s, &[id], &o, &to, &mut |path, bytes| write_file(path, bytes), &|path| std::path::Path::new(path).exists())
        };
        let files = || {
            let mut files: Vec<_> = std::fs::read_dir(dir.path()).expect("list").map(|e| e.expect("entry").path()).collect();
            files.sort();
            files
        };
        lcc_pipeline::spot_memory::hold_notices_for_test();
        lcc_pipeline::spot_memory::limit_for_test(Some(1));
        let refused = export(&mut s, Conflict::Unique);
        lcc_pipeline::spot_memory::limit_for_test(None);
        assert!(format!("{refused:?}").contains("healing or fill spot"), "{refused:?}");
        assert!(files().is_empty(), "nothing is written: {:?}", files());

        export(&mut s, Conflict::Unique).expect("with room for the spot the photo exports");
        let written = files();
        assert_eq!(written.len(), 1, "{written:?}");
        std::fs::write(&written[0], b"the file already there").expect("replace");
        lcc_pipeline::spot_memory::limit_for_test(Some(1));
        let refused = export(&mut s, Conflict::Overwrite);
        // the render on screen goes on without the spot
        let screen = s.render_now(id, 200, 200);
        // a print, a contact sheet or a book renders its photos the same way
        let printed = s.render_export(id, 200, 200, lcc_pipeline::OutputSpace::Srgb, OutputDepth::U8);
        lcc_pipeline::spot_memory::limit_for_test(None);
        assert!(format!("{refused:?}").contains("healing or fill spot"), "{refused:?}");
        assert_eq!(files(), written, "no other file appears");
        assert_eq!(std::fs::read(&written[0]).expect("read"), b"the file already there", "the file there is left as it was");
        assert!(screen.is_ok(), "{:?}", screen.err());
        assert!(printed.err().is_some_and(|e| e.contains("healing or fill spot")));
        let name = s.catalog.photo(id).map(|p| p.file_name.clone());
        assert!(s.take_notices().contains(&crate::notice::Notice::SpotTooLarge { photos: name }));
    }

    /// A photo more than 65535 times as long as it is short (a 70000 × 1 strip) made `scale`
    /// clamp with its lower bound above its upper one, which panics, in the export and in the
    /// Export dialog's preview on the UI thread. The encoders' limit wins, the short edge keeps a
    /// pixel.
    #[test]
    fn resize_survives_photos_too_long_for_the_encoders() {
        let modes = [
            json!({"longEdge": 2000}),
            json!({"shortEdge": 1}),
            json!({"width": 500, "height": 500}),
            json!({"megapixels": 1}),
            json!({"percent": 50}),
            json!({"percent": 1000, "dontEnlarge": false}),
        ];
        for p in modes {
            for (w, h) in [(70_000.0, 1.0), (1.0, 70_000.0), (1e9, 3.0), (65_536.0, 1.0)] {
                let r = ExportOptions::from_json(&p).resize.unwrap();
                let (ow, oh) = r.apply(w, h);
                assert!((1..=65_535).contains(&ow) && (1..=65_535).contains(&oh), "{p} on {w}×{h}: {ow}×{oh}");
                assert!(r.scale(w, h).is_finite());
            }
        }
        // (a short edge under a pixel would be scaled up to one, which the limit then caps)
        assert_eq!(Resize::long_edge(2000).apply(70_000.0, 1.0), (65_535, 1));
        assert_eq!(Resize::long_edge(2000).apply(1.0, 70_000.0), (1, 65_535));
    }

    /// A flat field of a saturated green inside Display P3 but outside sRGB, rendered into `space`.
    fn p3_green(space: OutputSpace) -> Rgba8 {
        use lcc_color::{DISPLAY_P3, REC2020};
        let c = DISPLAY_P3.to_space(&REC2020).apply_f32([0.04, 0.45, 0.04]);
        let src = lcc_raster::Rgb32f::filled(16, 16, c);
        let req = lcc_pipeline::RenderRequest { space, ..lcc_pipeline::RenderRequest::fit(16, 16) };
        lcc_pipeline::render(&src, &Default::default(), &Default::default(), &req).image
    }

    /// Decode `bytes` and return the centre pixel in linear sRGB primaries (unclamped), plus the
    /// recognised space of the embedded profile.
    fn decoded_in_srgb(bytes: &[u8]) -> ([f32; 3], Option<NamedSpace>) {
        let d = lcc_codecs::decode(bytes, Default::default()).expect("decodes");
        let m = d.space.to_space(&lcc_color::SRGB);
        (m.apply_f32(d.image.get(8, 8)), d.space.named)
    }

    #[test]
    fn p3_colour_survives_a_p3_export_and_is_clipped_in_srgb() {
        let o = |space| ExportOptions { format: ExportFormat::Png, color_space: space, ..Default::default() };
        let (p3, named) = decoded_in_srgb(&encode_image(&p3_green(OutputSpace::DisplayP3), &o(OutputSpace::DisplayP3)).unwrap());
        assert_eq!(named, Some(NamedSpace::DisplayP3));
        assert!(p3[0] < -0.03 || p3[2] < -0.03, "outside sRGB after a P3 round trip: {p3:?}");
        let (s, named) = decoded_in_srgb(&encode_image(&p3_green(OutputSpace::Srgb), &o(OutputSpace::Srgb)).unwrap());
        assert_eq!(named, Some(NamedSpace::Srgb));
        assert!(s.iter().all(|v| *v > -0.002), "{s:?}");
        // the green itself is about the same brightness either way
        assert!((p3[1] - s[1]).abs() < 0.15, "{p3:?} {s:?}");
    }

    #[test]
    fn every_space_embeds_its_own_profile_and_round_trips() {
        let grey = {
            let src = lcc_raster::Rgb32f::filled(16, 16, [0.18; 3]);
            let base = lcc_pipeline::RenderRequest::fit(16, 16);
            move |space| lcc_pipeline::render(&src, &Default::default(), &Default::default(), &lcc_pipeline::RenderRequest { space, ..base }).image
        };
        let reference =
            decoded_in_srgb(&encode_image(&grey(OutputSpace::Srgb), &ExportOptions { format: ExportFormat::Tiff, ..Default::default() }).unwrap()).0;
        for space in OutputSpace::ALL {
            for format in [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp] {
                let o = ExportOptions { format, color_space: space, ..Default::default() };
                let bytes = encode_image(&grey(space), &o).unwrap();
                let (px, named) = decoded_in_srgb(&bytes);
                assert_eq!(named, Some(named_space(space)), "{space:?} {format:?}");
                // a neutral grey decodes to the same linear value whatever the output space
                for c in 0..3 {
                    assert!((px[c] - reference[c]).abs() < 0.01, "{space:?} {format:?}: {px:?} vs {reference:?}");
                }
            }
            let icc = icc::write_named(named_space(space));
            let info = icc::parse(&icc).expect("our profile parses");
            assert_eq!(info.named, Some(named_space(space)));
            assert!(info.description.as_deref().is_some_and(|d| !d.is_empty()));
        }
        let o = ExportOptions { format: ExportFormat::Avif, color_space: OutputSpace::ProPhoto, ..Default::default() };
        assert_eq!(o.effective_space(), OutputSpace::Srgb);
        let o = ExportOptions::from_json(&serde_json::json!({"colorSpace": "displayP3"}));
        assert_eq!(o.color_space, OutputSpace::DisplayP3);
        assert_eq!(ExportOptions::from_json(&serde_json::json!({"colorSpace": "Adobe RGB (1998) compatible"})).color_space, OutputSpace::AdobeRgb);
    }

    #[test]
    fn srgb_watermark_colour_is_converted() {
        assert_eq!(srgb8_in(OutputSpace::Srgb, [10, 200, 30]), [10, 200, 30]);
        for s in OutputSpace::ALL {
            assert_eq!(srgb8_in(s, [255, 255, 255]), [255, 255, 255], "{s:?}");
            assert_eq!(srgb8_in(s, [0, 0, 0]), [0, 0, 0], "{s:?}");
        }
        let p3 = srgb8_in(OutputSpace::DisplayP3, [255, 0, 0]);
        assert!(p3[0] < 255 && p3[1] > 0, "{p3:?}");
    }

    /// A shallow horizontal grey ramp (few 8-bit levels), rendered at `depth`.
    fn ramp(depth: OutputDepth, space: OutputSpace) -> lcc_pipeline::Rendered {
        let src = lcc_raster::Rgb32f::from_fn(1024, 4, |x, _| [0.10 + 0.03 * x as f32 / 1023.0; 3]);
        let req = lcc_pipeline::RenderRequest { depth, space, ..lcc_pipeline::RenderRequest::fit(1024, 4) };
        lcc_pipeline::render(&src, &Default::default(), &Default::default(), &req)
    }

    fn distinct_levels(bytes: &[u8]) -> (usize, lcc_codecs::Decoded) {
        let d = lcc_codecs::decode(bytes, Default::default()).expect("decodes");
        let mut v: Vec<u32> = (0..d.image.width).map(|x| d.image.get(x, 1)[1].to_bits()).collect();
        // sorted first: 8-bit output is dithered (process V8), so equal levels aren't all side by side
        v.sort_unstable();
        v.dedup();
        (v.len(), d)
    }

    #[test]
    fn sixteen_bit_tiff_and_png_have_no_banding() {
        let tiff = |bit_depth| ExportOptions { format: ExportFormat::Tiff, bit_depth, ..Default::default() };
        assert_eq!(tiff(None).effective_depth(), OutputDepth::U16, "TIFF defaults to 16-bit");
        let r16 = ramp(OutputDepth::U16, OutputSpace::Srgb);
        assert!(matches!(r16.deep.as_ref().unwrap().samples, DeepSamples::U16(_)));
        let (levels16, d16) = distinct_levels(&encode_rendered(&r16, &tiff(None), None).unwrap());
        let r8 = ramp(OutputDepth::U8, OutputSpace::Srgb);
        let (levels8, _) = distinct_levels(&encode_rendered(&r8, &tiff(Some(8)), None).unwrap());
        eprintln!("gradient levels: 16-bit TIFF {levels16}, 8-bit TIFF {levels8}");
        assert!(levels8 < 40, "{levels8}");
        assert!(levels16 > 10 * levels8, "16-bit: {levels16} levels vs 8-bit: {levels8}");
        assert_eq!(d16.space.named, Some(NamedSpace::Srgb));
        // the 8-bit preview of a deep render matches the 8-bit render
        for (a, b) in r16.image.data.iter().zip(&r8.image.data) {
            assert!(a[1].abs_diff(b[1]) <= 1, "{a:?} {b:?}");
        }
        let png = ExportOptions { format: ExportFormat::Png, bit_depth: Some(16), color_space: OutputSpace::DisplayP3, ..Default::default() };
        let rp = ramp(OutputDepth::U16, OutputSpace::DisplayP3);
        let bytes = encode_rendered(&rp, &png, None).unwrap();
        assert_eq!(bytes[24], 16, "PNG IHDR bit depth");
        let (levels, d) = distinct_levels(&bytes);
        assert!(levels > 10 * levels8, "{levels}");
        assert_eq!(d.space.named, Some(NamedSpace::DisplayP3));
        // sharpening and watermarking work on deep images too
        let o = ExportOptions {
            sharpen: SharpenFor::Matte,
            watermark: Some(Watermark { text: "LC".into(), size: 0.5, ..Default::default() }),
            ..tiff(None)
        };
        assert!(encode_rendered(&r16, &o, None).is_ok());
    }

    #[test]
    fn float_tiff_is_linear_with_a_linear_profile() {
        let o = ExportOptions { format: ExportFormat::Tiff, bit_depth: Some(32), color_space: OutputSpace::ProPhoto, ..Default::default() };
        assert_eq!(o.effective_depth(), OutputDepth::F32Linear);
        let rf = ramp(OutputDepth::F32Linear, OutputSpace::ProPhoto);
        let (levels, df) = distinct_levels(&encode_rendered(&rf, &o, None).unwrap());
        assert!(levels > 500, "{levels}");
        assert_eq!(df.space.named, Some(NamedSpace::ProPhoto));
        assert!(df.space.trc.as_ref().is_some_and(|t| t[0].is_linear()), "{:?}", df.space.trc);
        // decodes to the same light as the 16-bit gamma-encoded export
        let o16 = ExportOptions { bit_depth: Some(16), ..o.clone() };
        let (_, d16) = distinct_levels(&encode_rendered(&ramp(OutputDepth::U16, OutputSpace::ProPhoto), &o16, None).unwrap());
        for x in [0, 300, 700, 1023] {
            let (a, b) = (df.image.get(x, 1)[1], d16.image.get(x, 1)[1]);
            assert!((a - b).abs() < 2e-4, "{x}: {a} vs {b}");
        }
    }

    #[test]
    fn jxl_options() {
        assert_eq!(ExportFormat::parse("JPEG-XL"), Some(ExportFormat::Jxl));
        let o = ExportOptions::from_params(&json!({"format": "jxl", "jxlLossless": true, "jxlEffort": "fast", "jxlProgressive": true})).unwrap();
        assert_eq!((o.format, o.jxl_lossless, o.jxl_effort, o.jxl_progressive), (ExportFormat::Jxl, true, JxlEffort::Fast, true));
        assert_eq!(ExportOptions::from_json(&o.to_json()), o, "saved presets keep the JPEG XL settings");
        assert!(ExportOptions::from_params(&json!({"jxlEffort": "best"})).is_err());
        assert!(ExportOptions::from_params(&json!({"jxlLossless": "yes"})).is_err());
        let space = |lossless, color_space, hdr| {
            ExportOptions { format: ExportFormat::Jxl, jxl_lossless: lossless, color_space, hdr, ..Default::default() }.effective_space()
        };
        assert_eq!(space(false, OutputSpace::DisplayP3, false), OutputSpace::DisplayP3);
        assert_eq!(space(false, OutputSpace::ProPhoto, false), OutputSpace::Rec2020, "lossy has no ProPhoto enum");
        assert_eq!(space(true, OutputSpace::ProPhoto, false), OutputSpace::ProPhoto, "lossless keeps the profile");
        assert_eq!(space(true, OutputSpace::Srgb, true), OutputSpace::Rec2020);
        let o = ExportOptions { format: ExportFormat::Jxl, hdr: true, ..Default::default() };
        assert!(o.hdr_output());
        assert_eq!(o.effective_depth(), OutputDepth::F32Hdr);
        assert_eq!(ExportFormat::Jxl.extension(), "jxl");
    }

    #[test]
    fn jxl_every_space_round_trips() {
        // wide-gamut green stays outside sRGB in P3, Rec. 2020 and (lossless) ProPhoto files
        for (lossless, space) in [
            (false, OutputSpace::Srgb),
            (false, OutputSpace::DisplayP3),
            (false, OutputSpace::Rec2020),
            (true, OutputSpace::DisplayP3),
            (true, OutputSpace::AdobeRgb),
            (true, OutputSpace::ProPhoto),
        ] {
            let o = ExportOptions { format: ExportFormat::Jxl, color_space: space, jxl_lossless: lossless, quality: 95, ..Default::default() };
            let png = ExportOptions { format: ExportFormat::Png, color_space: space, ..Default::default() };
            let img = p3_green(space);
            let bytes = encode_image(&img, &o).unwrap();
            assert_eq!(lcc_codecs::sniff(&bytes), Some(lcc_codecs::Format::Jxl));
            let (got, _) = decoded_in_srgb(&bytes);
            let (want, _) = decoded_in_srgb(&encode_image(&img, &png).unwrap());
            for c in 0..3 {
                assert!((got[c] - want[c]).abs() < 0.01, "{space:?} lossless={lossless}: {got:?} vs PNG {want:?}");
            }
            if space != OutputSpace::Srgb {
                assert!(got[0] < -0.03 || got[2] < -0.03, "{space:?}: outside sRGB after the round trip: {got:?}");
            }
        }
    }

    #[test]
    fn jxl_sixteen_bit() {
        let o = ExportOptions {
            format: ExportFormat::Jxl,
            bit_depth: Some(16),
            jxl_lossless: true,
            color_space: OutputSpace::DisplayP3,
            ..Default::default()
        };
        assert_eq!(o.effective_depth(), OutputDepth::U16);
        let (levels8, _) = distinct_levels(
            &encode_rendered(&ramp(OutputDepth::U8, OutputSpace::DisplayP3), &ExportOptions { bit_depth: Some(8), ..o.clone() }, None).unwrap(),
        );
        let (levels, d) = distinct_levels(&encode_rendered(&ramp(OutputDepth::U16, OutputSpace::DisplayP3), &o, None).unwrap());
        assert_eq!(d.bit_depth, 16);
        assert!(levels > 10 * levels8, "{levels} vs {levels8}");
        // lossy 16-bit encodes too
        let lossy = ExportOptions { jxl_lossless: false, ..o };
        assert!(encode_rendered(&ramp(OutputDepth::U16, OutputSpace::DisplayP3), &lossy, None).is_ok());
    }

    /// What a JPEG, PNG, TIFF or gain map JPEG export embeds beside the pixels (FX-237; the other formats have their own
    /// tests or none): each of these paths puts in the colour profile of the space it wrote (the named profile of the output space; for float samples the linear matrix profile), the
    /// EXIF block and the XMP packet of the metadata it was given, and nothing when it was given none.
    #[test]
    fn every_encode_path_embeds_the_profile_of_the_space_it_wrote_and_the_metadata_it_was_given() {
        let meta = Metadata { copyright: Some("Synthetic export test".into()), make: Some("Make".into()), ..Default::default() };
        let spaces = [OutputSpace::Srgb, OutputSpace::AdobeRgb, OutputSpace::DisplayP3, OutputSpace::ProPhoto, OutputSpace::Rec2020];
        let named = |s: OutputSpace| icc::write_named(named_space(s));
        // what a decoder finds in `bytes`: (profile, has EXIF, has XMP)
        let found = |bytes: &[u8]| {
            let d = lcc_codecs::decode(bytes, Default::default()).expect("decodes");
            (d.icc, d.exif.is_some(), d.xmp.is_some())
        };
        for space in spaces {
            for with in [Some(&meta), None] {
                let want = |profile: Vec<u8>, exif: bool| (Some(profile), exif && with.is_some(), with.is_some());
                // 8-bit: JPEG and PNG carry EXIF beside the packet (a TIFF's EXIF is its own structure)
                for format in [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff] {
                    let o = ExportOptions { format, color_space: space, bit_depth: Some(8), ..Default::default() };
                    let bytes = encode_rendered(&ramp(OutputDepth::U8, o.effective_space()), &o, with).unwrap();
                    let (icc, exif, xmp) = found(&bytes);
                    let (wicc, wexif, wxmp) = want(named(o.effective_space()), format != ExportFormat::Tiff);
                    assert!(icc == wicc, "{format:?} 8-bit in {space:?}: the profile");
                    assert_eq!((exif, xmp), (wexif, wxmp), "{format:?} 8-bit in {space:?}");
                }
                // 16-bit: the same named profile
                for format in [ExportFormat::Png, ExportFormat::Tiff] {
                    let o = ExportOptions { format, color_space: space, bit_depth: Some(16), ..Default::default() };
                    let bytes = encode_rendered(&ramp(OutputDepth::U16, o.effective_space()), &o, with).unwrap();
                    let (icc, exif, xmp) = found(&bytes);
                    let (wicc, wexif, wxmp) = want(named(o.effective_space()), format != ExportFormat::Tiff);
                    assert!(icc == wicc, "{format:?} 16-bit in {space:?}: the profile");
                    assert_eq!((exif, xmp), (wexif, wxmp), "{format:?} 16-bit in {space:?}");
                }
                // float TIFF: linear light, so the matrix profile with a linear curve, of the space the render has
                let o = ExportOptions { format: ExportFormat::Tiff, color_space: space, bit_depth: Some(32), ..Default::default() };
                let r = ramp(OutputDepth::F32Linear, o.effective_space());
                let linear = icc::write_matrix_trc(&r.deep.as_ref().unwrap().space.rgb_space(), &lcc_codecs::Trc::Linear);
                let bytes = encode_rendered(&r, &o, with).unwrap();
                let (icc, _, xmp) = found(&bytes);
                assert!(icc == Some(linear), "float TIFF in {space:?}: the profile");
                assert_eq!(xmp, with.is_some(), "float TIFF in {space:?}");
                // a gain map JPEG: the base image's space, as the SDR JPEG has it
                let o = ExportOptions { format: ExportFormat::Jpeg, color_space: space, hdr: true, ..Default::default() };
                assert!(o.gain_map());
                let sdr = ramp(OutputDepth::U8, o.effective_space());
                let hdr = ramp(OutputDepth::F32Hdr, o.effective_space());
                let bytes = encode_gain_map_jpeg(&sdr.image, hdr.deep.as_ref().unwrap(), &o, with).unwrap();
                let (icc, exif, xmp) = found(&bytes);
                let (wicc, wexif, _) = want(named(o.effective_space()), true);
                // (the XMP is there either way: a gain map file carries its own packet)
                assert!(icc == wicc, "gain map JPEG in {space:?}: the profile");
                assert_eq!((exif, xmp), (wexif, true), "gain map JPEG in {space:?}");
            }
        }
        // the pixel density goes into the file the same way: JPEG's JFIF header holds it
        let o = ExportOptions { format: ExportFormat::Jpeg, ppi: 123, ..Default::default() };
        let bytes = encode_rendered(&ramp(OutputDepth::U8, OutputSpace::Srgb), &o, None).unwrap();
        let jfif = bytes.windows(5).position(|w| w == b"JFIF\0").expect("a JFIF header");
        assert_eq!(u16::from_be_bytes([bytes[jfif + 8], bytes[jfif + 9]]), 123, "x density");
    }

    /// The embedded parts as the encoders take them, and the bytes a file-size limit can't shrink (FX-237).
    #[test]
    fn embedded_parts_are_what_the_encoders_get_and_what_a_size_limit_counts() {
        let meta = Metadata { copyright: Some("c".into()), ..Default::default() };
        let named = icc::write_named(named_space(OutputSpace::DisplayP3));
        // the named profile of the space, the metadata's Exif and XMP, the density
        let e = Embedded::of_metadata(OutputSpace::DisplayP3, None, Some(&meta), 300).unwrap();
        let m = e.encode_meta();
        assert_eq!((m.icc, m.ppi), (Some(named.as_slice()), Some(300)));
        let (exif, xmp) = (lcc_meta::write_exif(&meta).unwrap(), lcc_meta::write_xmp(&meta, None));
        assert_eq!((m.exif, m.xmp), (Some(exif.as_slice()), Some(xmp.as_str())));
        assert_eq!(e.len(), named.len() + exif.len() + xmp.len());
        assert_eq!(e.xmp(), Some(xmp.as_str()));
        // no metadata: the profile alone; a render's own profile replaces the named one; given parts are kept as they are
        let e = Embedded::of_metadata(OutputSpace::Srgb, Some(vec![1, 2, 3]), None, 240).unwrap();
        let m = e.encode_meta();
        assert_eq!((m.icc, m.exif, m.xmp, e.len()), (Some([1u8, 2, 3].as_slice()), None, None, 3));
        let e = Embedded::new(OutputSpace::Srgb, None, Some(vec![9]), Some("<x/>".into()), None);
        let m = e.encode_meta();
        assert_eq!((m.exif, m.xmp, m.ppi), (Some([9u8].as_slice()), Some("<x/>"), None));
        assert_eq!(e.len(), icc::write_named(named_space(OutputSpace::Srgb)).len() + 1 + 4);
    }

    #[test]
    fn bit_depth_options_per_format() {
        let d = |format, bit_depth| ExportOptions { format, bit_depth, ..Default::default() }.effective_depth();
        assert_eq!(d(ExportFormat::Jpeg, Some(16)), OutputDepth::U8);
        assert_eq!(d(ExportFormat::Webp, None), OutputDepth::U8);
        assert_eq!(d(ExportFormat::Png, None), OutputDepth::U8);
        assert_eq!(d(ExportFormat::Png, Some(16)), OutputDepth::U16);
        assert_eq!(d(ExportFormat::Avif, Some(10)), OutputDepth::U16);
        assert_eq!(ExportOptions::from_json(&serde_json::json!({"bitDepth": 16})).bit_depth, Some(16));
        assert_eq!(ExportOptions::from_json(&serde_json::json!({"bitDepth": 12})).bit_depth, None);
        assert_eq!(d(ExportFormat::Jxl, Some(16)), OutputDepth::U16);
        assert_eq!(d(ExportFormat::Jxl, None), OutputDepth::U8);
        for f in [ExportFormat::Jpeg, ExportFormat::Png, ExportFormat::Tiff, ExportFormat::Webp, ExportFormat::Avif, ExportFormat::Jxl] {
            let first = ExportOptions::bit_depths(f)[0].0;
            let def = d(f, None);
            assert_eq!(d(f, Some(first)), def, "{f:?}: the first choice is the default");
        }
    }

    /// Every format x requested bit depth x HDR setting answers one table ([`ExportFormat::caps`]): the depth written,
    /// whether HDR is written, whether it is a gain map and the output space, and the depths and alpha it offers
    /// (FX-236). The requests are `None`, 0, 8, 10, 12, 16, 32 and 255 (what the Export dialog offers, what `from_json`
    /// admits, and what no format has), in that order; per request a letter or digit in each string. The three
    /// settings: HDR off, HDR on as a single layer, HDR on as a gain map. Depth letters: `b` 8-bit, `s` 16-bit, `l` float
    /// linear, `h` float HDR; space letters: `S` sRGB, `R` Rec. 2020.
    #[test]
    fn every_format_answers_depth_hdr_alpha_and_space_from_one_table() {
        use ExportFormat as F;
        type Setting = (&'static str, &'static str, &'static str, &'static str);
        #[rustfmt::skip]
        let table: &[(F, &[u8], bool, [Setting; 3])] = &[
        (ExportFormat::Jpeg, &[8], false, [("bbbbbbbb", "00000000", "00000000", "SSSSSSSS"), ("bbbbbbbb", "11111111", "11111111", "SSSSSSSS"), ("bbbbbbbb", "11111111", "11111111", "SSSSSSSS")]),
        (ExportFormat::Png, &[8,16], true, [("bbbbbssb", "00000000", "00000000", "SSSSSSSS"), ("hhhhhhhh", "11111111", "00000000", "RRRRRRRR"), ("hhhhhhhh", "11111111", "00000000", "RRRRRRRR")]),
        (ExportFormat::Tiff, &[16,8,32], true, [("ssbsssls", "00000000", "00000000", "SSSSSSSS"), ("ssbssshs", "00000010", "00000000", "SSSSSSSS"), ("ssbssshs", "00000010", "00000000", "SSSSSSSS")]),
        (ExportFormat::Psd, &[16,8], false, [("ssbsssss", "00000000", "00000000", "SSSSSSSS"), ("ssbsssss", "00000000", "00000000", "SSSSSSSS"), ("ssbsssss", "00000000", "00000000", "SSSSSSSS")]),
        (ExportFormat::Webp, &[8], true, [("bbbbbbbb", "00000000", "00000000", "SSSSSSSS"), ("bbbbbbbb", "00000000", "00000000", "SSSSSSSS"), ("bbbbbbbb", "00000000", "00000000", "SSSSSSSS")]),
        (ExportFormat::Avif, &[8,10], false, [("bbbsbssb", "00000000", "00000000", "SSSSSSSS"), ("hhhhhhhh", "11111111", "00000000", "RRRRRRRR"), ("bbbbbbbb", "11111111", "11111111", "SSSSSSSS")]),
        (ExportFormat::Jxl, &[8,16], false, [("bbbsbssb", "00000000", "00000000", "SSSSSSSS"), ("hhhhhhhh", "11111111", "00000000", "RRRRRRRR"), ("bbbbbbbb", "11111111", "11111111", "SSSSSSSS")]),
        (ExportFormat::Original, &[8], false, [("bbbbbbbb", "00000000", "00000000", "SSSSSSSS"), ("bbbbbbbb", "00000000", "00000000", "SSSSSSSS"), ("bbbbbbbb", "00000000", "00000000", "SSSSSSSS")]),
        (ExportFormat::Dng, &[8], false, [("bbbbbbbb", "00000000", "00000000", "SSSSSSSS"), ("bbbbbbbb", "00000000", "00000000", "SSSSSSSS"), ("bbbbbbbb", "00000000", "00000000", "SSSSSSSS")]),
        (ExportFormat::RenderedDng, &[16], false, [("llllllll", "00000000", "00000000", "SSSSSSSS"), ("hhhhhhhh", "11111111", "00000000", "SSSSSSSS"), ("hhhhhhhh", "11111111", "00000000", "SSSSSSSS")]),
        (ExportFormat::Exr, &[16,32], false, [("llllllll", "00000000", "00000000", "RRRRRRRR"), ("hhhhhhhh", "11111111", "00000000", "RRRRRRRR"), ("hhhhhhhh", "11111111", "00000000", "RRRRRRRR")]),
        ];
        let reqs: [Option<u8>; 8] = [None, Some(0), Some(8), Some(10), Some(12), Some(16), Some(32), Some(255)];
        let settings = [(false, HdrMode::SingleLayer), (true, HdrMode::SingleLayer), (true, HdrMode::GainMap)];
        let letter = |d: OutputDepth| match d {
            OutputDepth::U8 => 'b',
            OutputDepth::U16 => 's',
            OutputDepth::F32Linear => 'l',
            OutputDepth::F32Hdr => 'h',
        };
        let bit = |b: bool| if b { '1' } else { '0' };
        let space = |s: OutputSpace| match s {
            OutputSpace::Srgb => 'S',
            OutputSpace::Rec2020 => 'R',
            _ => '?',
        };
        assert_eq!(table.len(), 11, "every format has a row");
        for (f, depths, alpha, expected) in table {
            assert_eq!(&ExportOptions::bit_depths(*f).iter().map(|d| d.0).collect::<Vec<_>>(), depths, "{f:?}: offered depths");
            assert_eq!(f.keeps_alpha(), *alpha, "{f:?}: keeps alpha");
            for ((hdr, mode), want) in settings.iter().zip(expected) {
                let os: Vec<ExportOptions> =
                    reqs.iter().map(|r| ExportOptions { format: *f, bit_depth: *r, hdr: *hdr, hdr_mode: *mode, ..Default::default() }).collect();
                let got = (
                    os.iter().map(|o| letter(o.effective_depth())).collect::<String>(),
                    os.iter().map(|o| bit(o.hdr_output())).collect::<String>(),
                    os.iter().map(|o| bit(o.gain_map())).collect::<String>(),
                    os.iter().map(|o| space(o.effective_space())).collect::<String>(),
                );
                assert_eq!(
                    (got.0.as_str(), got.1.as_str(), got.2.as_str(), got.3.as_str()),
                    *want,
                    "{f:?} hdr={hdr} {mode:?}: depth, hdr output, gain map, space"
                );
            }
        }
        // the formats whose HDR file `effective_depth` writes as float are the ones `hdr_output` says write HDR, bar
        // gain maps (an 8-bit base image) and TIFF below 32 bits: a Render to DNG with HDR on is one (FX-236)
        let dng = ExportOptions { format: F::RenderedDng, hdr: true, ..Default::default() };
        assert!(dng.hdr_output() && dng.effective_depth() == OutputDepth::F32Hdr);
        for f in table.iter().map(|r| r.0) {
            for r in reqs {
                let o = ExportOptions { format: f, bit_depth: r, hdr: true, ..Default::default() };
                assert_eq!(
                    o.effective_depth() == OutputDepth::F32Hdr,
                    o.hdr_output() && !o.gain_map(),
                    "{f:?} {r:?}: float HDR depth <=> HDR output without a gain map"
                );
            }
        }
        // a depth the format offers is written as that depth: 8 is 8-bit wherever it is offered, 16 is 16-bit
        for f in table.iter().map(|r| r.0) {
            for &(d, _) in ExportOptions::bit_depths(f) {
                let o = ExportOptions { format: f, bit_depth: Some(d), ..Default::default() };
                let got = o.effective_depth();
                match (f, d) {
                    (F::Exr | F::RenderedDng, _) => assert_eq!(got, OutputDepth::F32Linear, "{f:?} {d}"),
                    (F::Tiff, 32) => assert_eq!(got, OutputDepth::F32Linear, "{f:?} {d}"),
                    (_, 8) => assert_eq!(got, OutputDepth::U8, "{f:?} {d}"),
                    (_, _) => assert_eq!(got, OutputDepth::U16, "{f:?} {d}"),
                }
            }
        }
        // Edit In offers a format's depths as Export does
        use crate::cmd::edit_in::Format as E;
        for (e, f) in [(E::Tiff, F::Tiff), (E::Psd, F::Psd), (E::Png, F::Png), (E::Exr, F::Exr)] {
            assert_eq!(e.bit_depths(), ExportOptions::bit_depths(f).iter().map(|d| d.0).collect::<Vec<_>>().as_slice(), "{e:?}: Edit In's depths");
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn avif_ten_bit() {
        let o = ExportOptions { format: ExportFormat::Avif, bit_depth: Some(10), quality: 60, ..Default::default() };
        let r = ramp(OutputDepth::U16, OutputSpace::Srgb);
        match encode_rendered(&r, &o, None) {
            Ok(b) => assert_eq!(&b[4..8], b"ftyp"),
            Err(e) => assert!(e.contains("not available"), "{e}"),
        }
    }

    /// Issue #181: a command about to export refuses what `from_json` would silently default —
    /// unknown keys (naming the nearest known one) and values of the wrong kind or range.
    #[test]
    fn export_params_are_validated() {
        use serde_json::json;
        let err = |p: serde_json::Value| ExportOptions::from_params(&p).err().map(|e| e.to_string()).unwrap_or_default();
        let e = err(json!({"longEdgee": 400}));
        assert!(e.starts_with("invalid parameters for `app.export`: unknown parameter `longEdgee` (did you mean `longEdge`?)"), "{e}");
        assert!(err(json!({"qualty": 5})).contains("did you mean `quality`"));
        assert!(err(json!({"longEdge": "banana"})).contains("`longEdge` must be a number"));
        assert!(err(json!({"quality": 0})).contains("`quality` must be an integer 1..100"));
        assert!(err(json!({"quality": "5"})).contains("`quality` must be an integer"));
        assert!(err(json!({"quality": 92.5})).contains("`quality` must be an integer"));
        assert!(err(json!({"sharpen": "lots"})).contains("`sharpen` must be one of none|screen|matte|glossy"));
        assert!(err(json!({"format": "bmp"})).contains("`format` must be one of"));
        assert!(err(json!({"bitDepth": 12})).contains("`bitDepth` must be 8, 10, 16 or 32"));
        assert!(err(json!({"colorSpace": "cmyk"})).contains("`colorSpace` must be one of"));
        assert!(err(json!({"dontEnlarge": "no"})).contains("`dontEnlarge` must be true or false"));
        assert!(err(json!({"fit": "sideways"})).contains("`fit` must be one of dimensions|widthHeight"));
        assert!(err(json!({"resize": {"mode": "longEdge", "valeu": 10}})).contains("did you mean `value`"));
        assert!(err(json!({"resize": {"mode": "diagonal", "value": 10}})).contains("`resize`:"));
        assert!(err(json!({"ids": [1, "x"]})).contains("`ids[1]` is \"x\""));
        assert!(err(json!("jpeg")).contains("params must be an object"));
        assert!(
            ExportOptions::validate("export.savePreset", &json!({"qualty": 5}))
                .unwrap_err()
                .to_string()
                .starts_with("invalid parameters for `export.savePreset`")
        );
        // everything the presets, the dialog, Export with Previous and `render --opt` send passes
        for p in builtin_presets() {
            ExportOptions::from_params(&p.params).unwrap_or_else(|e| panic!("{}: {e}", p.name));
        }
        let full = ExportOptions {
            resize: Some(Resize::default()),
            limit_kb: Some(500),
            watermark: Some(Watermark { text: "©".into(), ..Default::default() }),
            format: ExportFormat::Png,
            bit_depth: Some(16),
            ..Default::default()
        };
        let mut j = full.to_json();
        for (k, v) in [
            ("dir", json!("/tmp/out")),
            ("background", json!(true)),
            ("preset", json!("x")),
            ("ids", json!([1, 2])),
            ("id", json!(1)),
            ("path", json!("a.jpg")),
        ] {
            j[k] = v;
        }
        assert_eq!(ExportOptions::from_params(&j).unwrap(), full);
        // Add to Apple Photos (issue #236): a switch and an album name; on only where Photos is
        assert!(err(json!({"addToPhotos": "yes"})).contains("`addToPhotos` must be true or false"));
        assert!(err(json!({"photosAlbum": 3})).contains("`photosAlbum` must be a string"));
        assert!(err(json!({"photosAlbum": "a\0b"})).contains("NUL"));
        assert!(err(json!({"photosAlbm": "x"})).contains("did you mean `photosAlbum`"));
        let album = ExportOptions { photos_album: "Trip “2026” \\ \"x\"".into(), ..Default::default() };
        assert_eq!(ExportOptions::from_params(&album.to_json()).unwrap(), album);
        let on = ExportOptions { add_to_photos: true, ..album };
        if cfg!(target_os = "macos") {
            assert_eq!(ExportOptions::from_params(&on.to_json()).unwrap(), on);
        } else {
            assert!(err(on.to_json()).contains("Apple Photos is only available on macOS"));
            // stored settings (a preset or Export with Previous made on a Mac) still read
            assert!(ExportOptions::from_json(&on.to_json()).add_to_photos);
        }
        assert_eq!(ExportOptions::from_json(&json!({"photosAlbum": "  Trip  "})).photos_album, "Trip");
        assert_eq!(ExportOptions::from_params(&ExportOptions::default().to_json()).unwrap(), ExportOptions::default());
        // null is "not given", as a dropped key is
        ExportOptions::from_params(&json!({"quality": 92, "longEdge": null, "watermark": null})).unwrap();
    }

    /// Issue #1952: a `bitDepth` the format doesn't have is refused (the Export dialog never offers
    /// it), not written at the format's own depth; the error names the depths the format takes.
    #[test]
    fn bit_depth_must_suit_the_format() {
        use serde_json::json;
        let err = |p: serde_json::Value| ExportOptions::from_params(&p).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err(json!({"format": "jpeg", "bitDepth": 16})).contains("`bitDepth` must be 8 for jpeg"));
        assert!(err(json!({"format": "png", "bitDepth": 10})).contains("`bitDepth` must be 8 or 16 for png"));
        assert!(err(json!({"format": "tiff", "bitDepth": 10})).contains("`bitDepth` must be 8, 16 or 32 for tiff"));
        // no `format`: the one `path` names, else the default (JPEG)
        assert!(err(json!({"path": "/out/a.png", "bitDepth": 32})).contains("for png"));
        assert!(err(json!({"bitDepth": 16})).contains("for jpeg"));
        assert!(ExportOptions::from_params(&json!({"path": "/out/a.tif", "bitDepth": 32})).is_ok());
        // a path naming no format, or a `null` format, exports the default too
        assert!(err(json!({"path": "/out/output", "bitDepth": 10})).contains("for jpeg"));
        assert!(err(json!({"path": "/out/output.xyz", "bitDepth": 10})).contains("for jpeg"));
        assert!(err(json!({"format": null, "path": "/out/a.png", "bitDepth": 16})).contains("for jpeg"));
        // or the caller's own format for such a path, which is the one returned
        let png = |p: serde_json::Value| ExportOptions::from_params_or(&p, ExportFormat::Png);
        assert!(png(json!({"path": "/out/output", "bitDepth": 10})).unwrap_err().to_string().contains("for png"));
        assert_eq!(png(json!({"path": "/out/output.xyz", "bitDepth": 16})).unwrap().format, ExportFormat::Png);
        assert_eq!(png(json!({"path": "/out/a.tif", "bitDepth": 32})).unwrap().format, ExportFormat::Tiff);
        // stored settings (a preset, Export with Previous) lose such a depth instead of failing
        let stored = ExportOptions::known_keys_only(&json!({"format": "jpeg", "bitDepth": 16}));
        assert_eq!(stored.get("bitDepth"), None);
        assert_eq!(ExportOptions::known_keys_only(&json!({"format": "tiff", "bitDepth": 32}))["bitDepth"], 32);
        for f in [
            ExportFormat::Jpeg,
            ExportFormat::Png,
            ExportFormat::Tiff,
            ExportFormat::Psd,
            ExportFormat::Webp,
            ExportFormat::Avif,
            ExportFormat::Jxl,
            ExportFormat::Original,
            ExportFormat::Dng,
            ExportFormat::RenderedDng,
            ExportFormat::Exr,
        ] {
            for &(b, _) in ExportOptions::bit_depths(f) {
                let o = ExportOptions { format: f, bit_depth: Some(b), ..Default::default() };
                assert_eq!(ExportOptions::from_params(&o.to_json()).ok(), Some(o), "{f:?} {b}");
            }
        }
    }

    /// Read an exported OpenEXR back: (width, height, RGB samples, chromaticities, written as half?).
    fn read_exr(bytes: &[u8]) -> (usize, usize, Vec<[f32; 3]>, Option<exr::meta::attribute::Chromaticities>, bool) {
        use exr::prelude::*;
        let img = read()
            .no_deep_data()
            .largest_resolution_level()
            .rgb_channels(
                |res, ch: &RgbChannels| (res.width(), vec![[0.0f32; 3]; res.area()], ch.0.sample_type == SampleType::F16),
                |(w, v, _), p, (r, g, b): (f32, f32, f32)| v[p.y() * *w + p.x()] = [r, g, b],
            )
            .first_valid_layer()
            .all_attributes()
            .from_buffered(std::io::Cursor::new(bytes))
            .expect("a readable EXR");
        let (_, px, half) = img.layer_data.channel_data.pixels;
        (img.layer_data.size.width(), img.layer_data.size.height(), px, img.attributes.chromaticities, half)
    }

    /// Item 7.5: OpenEXR export writes the float render scene-linear, in half (default) or float,
    /// in linear Rec. 2020 or converted to ACEScg, the primaries in the `chromaticities` header;
    /// values above white (an HDR render) survive.
    #[test]
    fn exr_export_round_trips_scene_linear() {
        use serde_json::json;
        let samples: Vec<f32> = (0..4 * 3 * 3).map(|i| i as f32 * 0.11).collect(); // up to 3.85: past white
        let img = DeepImage { width: 4, height: 3, space: OutputSpace::Rec2020, samples: DeepSamples::F32(samples.clone()) };
        for (params, half, aces) in [
            (json!({"format": "exr"}), true, false),
            (json!({"format": "exr", "bitDepth": 32}), false, false),
            (json!({"format": "openexr", "bitDepth": 32, "exrPrimaries": "acescg"}), false, true),
            (json!({"path": "/out/a.exr", "exrPrimaries": "ACEScg"}), true, true),
        ] {
            let o = ExportOptions::from_params(&params).unwrap();
            assert_eq!(o.format, ExportFormat::Exr);
            assert_eq!(o.effective_space(), OutputSpace::Rec2020, "rendered in the working primaries");
            assert!(matches!(o.effective_depth(), OutputDepth::F32Linear | OutputDepth::F32Hdr));
            let bytes = encode_deep(&img, &o, None).unwrap();
            let (w, h, px, chroma, was_half) = read_exr(&bytes);
            assert_eq!((w, h, was_half), (4, 3, half), "{params}");
            let space = if aces { lcc_codecs::ACESCG } else { lcc_color::REC2020 };
            let c = chroma.expect("chromaticities");
            assert!((c.red.x() - space.r.x as f32).abs() < 1e-6 && (c.white.x() - space.white.x as f32).abs() < 1e-6, "{params}");
            // converting back to Rec. 2020 gives the render again
            let back = space.to_space(&lcc_color::REC2020).to_f32();
            for (i, p) in px.iter().enumerate() {
                let v = [0, 1, 2].map(|r| back[r][0] * p[0] + back[r][1] * p[1] + back[r][2] * p[2]);
                for (c, got) in v.iter().enumerate() {
                    let want = samples[i * 3 + c];
                    assert!((got - want).abs() <= want.abs() * 3e-3 + 2e-3, "{params} px {i}.{c}: {got} vs {want}");
                }
            }
            assert!(px.iter().flatten().any(|&v| v > 1.0), "values above white are kept");
        }
        // ACEScg differs from Rec. 2020 for a saturated colour (it is a real conversion)
        let red = DeepImage { width: 1, height: 1, space: OutputSpace::Rec2020, samples: DeepSamples::F32(vec![1.0, 0.0, 0.0]) };
        let aces = ExportOptions { format: ExportFormat::Exr, exr_primaries: ExrPrimaries::AcesCg, ..Default::default() };
        let (_, _, px, _, _) = read_exr(&encode_deep(&red, &aces, None).unwrap());
        assert!(px[0][1] > 1e-3 && px[0][0] < 0.99, "{:?}", px[0]);
        assert_eq!(ExportFormat::Exr.extension(), "exr");
        assert!(ExportOptions { format: ExportFormat::Exr, hdr: true, ..Default::default() }.hdr_output());
    }

    /// Item 7.5: hostile EXR settings are errors or fall back; hostile samples are written finite.
    #[test]
    fn exr_export_hostile_settings() {
        use serde_json::json;
        let err = |p: serde_json::Value| ExportOptions::from_params(&p).map_or_else(|e| e.to_string(), |_| format!("accepted {p}"));
        assert!(err(json!({"format": "exr", "exrPrimaries": "xyz"})).contains("exrPrimaries"));
        assert!(err(json!({"format": "exr", "exrPrimaries": 3})).contains("exrPrimaries"));
        assert!(err(json!({"format": "exr", "bitDepth": 8})).contains("bitDepth"));
        assert!(err(json!({"format": "exr", "bitDepth": 1e300})).contains("bitDepth"));
        // stored settings read leniently
        let o = ExportOptions::from_json(&json!({"format": "exr", "exrPrimaries": "nonsense", "bitDepth": 7}));
        assert_eq!((o.format, o.exr_primaries, o.bit_depth), (ExportFormat::Exr, ExrPrimaries::Rec2020, None));
        // the 8-bit path refuses instead of writing nonsense
        assert!(encode_image(&Rgba8::new(2, 2), &ExportOptions { format: ExportFormat::Exr, ..Default::default() }).is_err());
        // NaN / inf / huge samples, an empty image and a 16-bit render: errors or finite files, never a panic
        let nasty = vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, -1e30, f32::MIN_POSITIVE];
        for exr_primaries in [ExrPrimaries::Rec2020, ExrPrimaries::AcesCg] {
            for bit_depth in [None, Some(32)] {
                let o = ExportOptions { format: ExportFormat::Exr, exr_primaries, bit_depth, ..Default::default() };
                let img = DeepImage { width: 2, height: 1, space: OutputSpace::Rec2020, samples: DeepSamples::F32(nasty.clone()) };
                if let Ok(bytes) = encode_deep(&img, &o, None) {
                    let (_, _, px, _, _) = read_exr(&bytes);
                    assert!(px.iter().flatten().all(|v| v.is_finite()), "{px:?}");
                }
                let empty = DeepImage { width: 0, height: 0, space: OutputSpace::Rec2020, samples: DeepSamples::F32(vec![]) };
                assert!(encode_deep(&empty, &o, None).is_err());
                let short = DeepImage { width: 5, height: 5, space: OutputSpace::Rec2020, samples: DeepSamples::F32(vec![0.5; 7]) };
                assert!(encode_deep(&short, &o, None).is_err());
                let deep16 = DeepImage { width: 1, height: 1, space: OutputSpace::Rec2020, samples: DeepSamples::U16(vec![1, 2, 3]) };
                assert!(encode_deep(&deep16, &o, None).is_err());
            }
        }
    }

    /// Issue #956: `destinationMode` picks a specific folder (the default) or each photo's own
    /// folder; it is checked like the other params and kept in presets and Export with Previous.
    #[test]
    fn destination_mode_param() {
        use serde_json::json;
        assert_eq!(ExportOptions::default().destination_mode, DestinationMode::SpecificFolder);
        for (v, want) in [
            ("sameAsOriginal", DestinationMode::SameAsOriginal),
            ("SameAsOriginal", DestinationMode::SameAsOriginal),
            ("specificFolder", DestinationMode::SpecificFolder),
            ("chooseLater", DestinationMode::ChooseLater),
        ] {
            assert_eq!(ExportOptions::from_params(&json!({"destinationMode": v})).unwrap().destination_mode, want, "{v}");
        }
        let e = ExportOptions::from_params(&json!({"destinationMode": "nextToIt"})).unwrap_err().to_string();
        assert!(e.contains("`destinationMode` must be one of specificFolder|sameAsOriginal|chooseLater"), "{e}");
        assert!(ExportOptions::from_params(&json!({"destinationMode": 1})).is_err());
        assert!(
            ExportOptions::from_params(&json!({"destinationMod": "sameAsOriginal"}))
                .unwrap_err()
                .to_string()
                .contains("did you mean `destinationMode`")
        );
        // saved (a preset, `lastExport`) and read back
        let o = ExportOptions { destination_mode: DestinationMode::SameAsOriginal, subfolder: "Exports".into(), ..Default::default() };
        let j = o.to_json();
        assert_eq!(j["destinationMode"], "sameAsOriginal");
        assert_eq!(ExportOptions::from_params(&ExportOptions::known_keys_only(&j)).unwrap(), o);
    }

    /// A choice the validation accepts is the one exported: `metadata: "NONE"` passed the
    /// case-insensitive check, then failed the exact-case read and fell back to `all`, so GPS and
    /// camera data went out in a file meant to carry none. `sharpen`, `sharpenAmount` and
    /// `conflict` had the same gap.
    #[test]
    fn accepted_choices_are_the_ones_exported() {
        use serde_json::json;
        let read = |k: &str, v: &str| ExportOptions::from_params(&json!({ k: v })).map_err(|e| e.to_string());
        let metadata = [
            ("all", MetadataPolicy::All),
            ("allExceptCamera", MetadataPolicy::AllExceptCamera),
            ("copyright", MetadataPolicy::Copyright),
            ("copyrightContact", MetadataPolicy::CopyrightContact),
            ("none", MetadataPolicy::None),
        ];
        for (name, want) in metadata {
            for v in [name.to_string(), name.to_ascii_uppercase(), name.to_ascii_lowercase()] {
                assert_eq!(read("metadata", &v).unwrap().metadata, want, "metadata: {v}");
            }
        }
        for (name, want) in [("none", SharpenFor::None), ("screen", SharpenFor::Screen), ("matte", SharpenFor::Matte), ("glossy", SharpenFor::Glossy)]
        {
            assert_eq!(read("sharpen", &name.to_ascii_uppercase()).unwrap().sharpen, want);
        }
        for (name, want) in [("low", SharpenAmount::Low), ("standard", SharpenAmount::Standard), ("high", SharpenAmount::High)] {
            assert_eq!(read("sharpenAmount", &name.to_ascii_uppercase()).unwrap().sharpen_amount, want);
        }
        for (name, want) in [("unique", Conflict::Unique), ("overwrite", Conflict::Overwrite), ("skip", Conflict::Skip)] {
            assert_eq!(read("conflict", &name.to_ascii_uppercase()).unwrap().conflict, want);
        }
        // an explicit value nothing reads as is an error, never the permissive default
        for v in ["", " none", "nothing", "all-except-camera"] {
            let e = read("metadata", v).unwrap_err();
            assert!(e.contains("`metadata` must be one of all|allExceptCamera|copyright|copyrightContact|none"), "{v:?}: {e}");
        }
        assert!(read("sharpenAmount", "max").unwrap_err().contains("`sharpenAmount` must be one of low|standard|high"));
        assert!(read("conflict", "replace").unwrap_err().contains("`conflict` must be one of unique|overwrite|skip"));
        // absent (or null) keeps the defaults
        let d = ExportOptions::from_params(&json!({"metadata": null})).unwrap();
        assert_eq!(
            (d.metadata, d.sharpen, d.sharpen_amount, d.conflict),
            (MetadataPolicy::All, SharpenFor::None, SharpenAmount::Standard, Conflict::Unique)
        );
        // `removeLocation` stays independent of the policy's spelling
        let o = ExportOptions::from_params(&json!({"metadata": "AllExceptCamera", "removeLocation": true})).unwrap();
        assert_eq!((o.metadata, o.remove_location), (MetadataPolicy::AllExceptCamera, true));
        // stored settings (lenient `from_json`) read the same spellings
        assert_eq!(ExportOptions::from_json(&json!({"metadata": "None"})).metadata, MetadataPolicy::None);
        // and `to_json` still writes what the MCP schema lists
        let j = ExportOptions { metadata: MetadataPolicy::AllExceptCamera, conflict: Conflict::Skip, ..Default::default() }.to_json();
        assert_eq!((j["metadata"].as_str(), j["conflict"].as_str()), (Some("allExceptCamera"), Some("skip")));
    }

    /// Issue #183: the `watermark` object's keys, kinds and ranges are checked (and documented in
    /// the `app.export` param string), instead of unknown keys passing and sizes clamping silently.
    #[test]
    fn watermark_params_are_validated() {
        use serde_json::json;
        let err = |w: serde_json::Value| ExportOptions::from_params(&json!({"watermark": w})).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(err(json!(5)).contains(
            "`watermark` must be text or an object {text, vertical, size, opacity, anchor, insetX, insetY, inset, rotation, color, shadow, image, imageWidth}"
        ));
        assert!(err(json!({"text": "x", "bogus": 1})).contains(
            "unknown watermark key `bogus` (one of text, vertical, size, opacity, anchor, insetX, insetY, inset, rotation, color, shadow, image, imageWidth)"
        ));
        assert!(err(json!({"text": "x", "sizee": 0.1})).contains("did you mean `size`"));
        for size in [json!(3), json!(0.5001), json!(0), json!("big")] {
            let e = err(json!({"text": "x", "size": size}));
            assert!(e.contains("`watermark.size` must be a number 0.005..0.5 (fraction of the short edge)"), "{size}: {e}");
        }
        assert!(err(json!({"text": "x", "opacity": 1.5})).contains("`watermark.opacity` must be a number 0..1"));
        assert!(err(json!({"text": "x", "inset": -0.1})).contains("`watermark.inset` must be a number 0..0.4"));
        assert!(err(json!({"text": "x", "insetX": 0.5})).contains("`watermark.insetX` must be a number 0..0.4"));
        assert!(err(json!({"text": "x", "insetY": "far"})).contains("`watermark.insetY` must be a number 0..0.4"));
        for rotation in [json!(45), json!(-90), json!(360), json!("90"), json!(90.5)] {
            let e = err(json!({"text": "x", "rotation": rotation}));
            assert!(e.contains("`watermark.rotation` must be 0, 90, 180 or 270 (degrees clockwise)"), "{rotation}: {e}");
        }
        let rotated = ExportOptions::from_params(&json!({"watermark": {"text": "x", "rotation": 270}})).unwrap();
        assert_eq!(rotated.watermark.map(|w| w.rotation), Some(270));
        assert!(err(json!({"image": "logo.png", "imageWidth": 2})).contains("`watermark.imageWidth` must be a number 0.01..1"));
        assert!(err(json!({"text": "x", "anchor": "middle"})).contains("`watermark.anchor` must be one of"));
        assert!(err(json!({"text": "x", "color": [255, 255]})).contains("`watermark.color` must be [r, g, b]"));
        assert!(err(json!({"text": "x", "color": [255, 255, 256]})).contains("`watermark.color`"));
        assert!(err(json!({"text": "x", "vertical": "yes"})).contains("`watermark.vertical` must be true or false"));
        assert!(err(json!({"text": 7})).contains("`watermark.text` must be a string"));
        // the documented shapes pass and read as before
        let o = ExportOptions::from_params(&json!({"watermark": "© me"})).unwrap();
        assert_eq!(o.watermark.map(|w| w.text).as_deref(), Some("© me"));
        let w = json!({"text": "日本語", "vertical": true, "size": 0.1, "opacity": 0.5, "anchor": "topLeft", "inset": 0.05, "color": [0, 0, 0], "shadow": false, "image": "", "imageWidth": 0.3});
        let wm = ExportOptions::from_params(&json!({"watermark": w})).unwrap().watermark.unwrap();
        assert!((wm.size - 0.1).abs() < 1e-6 && wm.vertical && wm.anchor == Anchor::TopLeft && wm.color == [0, 0, 0] && !wm.shadow);
        assert_eq!(ExportOptions::from_params(&json!({"watermark": {"text": "x", "size": 0.5}})).unwrap().watermark.map(|w| w.size), Some(0.5));
        // the Export dialog's sliders (1–15 % size, 5–100 % opacity, 2–100 % width) stay inside the accepted ranges
        assert!(WATERMARK_SIZE_RANGE.0 <= 0.01 && WATERMARK_SIZE_RANGE.1 >= 0.15);
        assert!(WATERMARK_IMAGE_WIDTH_RANGE.0 <= 0.02 && WATERMARK_IMAGE_WIDTH_RANGE.1 >= 1.0);
    }

    /// A batch with `lanes` photos in flight into a fake folder `out` (nothing exists there):
    /// results, writes (path, bytes) and progress calls; `progress` returns false at `cancel_at`.
    #[allow(clippy::type_complexity)]
    fn lanes_batch(
        s: &mut crate::Session,
        ids: &[lcc_catalog::PhotoId],
        o: &ExportOptions,
        lanes: usize,
        stop_on_error: bool,
        cancel_at: usize,
    ) -> (Result<Vec<serde_json::Value>, String>, Vec<(String, Vec<u8>)>, Vec<(usize, String)>) {
        let (outcome, written, seen) = lanes_outcome(s, ids, o, lanes, stop_on_error, cancel_at, None);
        (outcome.into_result(), written, seen)
    }

    /// [`lanes_batch`] as the batch's [`BatchOutcome`]; with `flag`, a cancel flag the batch watches, which
    /// `progress` sets (and keeps returning true) at `cancel_at`.
    #[allow(clippy::type_complexity)]
    fn lanes_outcome(
        s: &mut crate::Session,
        ids: &[lcc_catalog::PhotoId],
        o: &ExportOptions,
        lanes: usize,
        stop_on_error: bool,
        cancel_at: usize,
        flag: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    ) -> (BatchOutcome, Vec<(String, Vec<u8>)>, Vec<(usize, String)>) {
        let items = prepare_batch(s, ids, o).unwrap();
        let to = Destination { dir: "out".into(), exact: None, ..Default::default() };
        let mut written = Vec::new();
        let mut write = |p: &str, b: &[u8]| {
            written.push((p.to_string(), b.to_vec()));
            Ok(())
        };
        let mut seen = Vec::new();
        let watched = flag.clone();
        let mut progress = |i: usize, name: &str| {
            seen.push((i, name.to_string()));
            match &watched {
                Some(f) => {
                    if i >= cancel_at {
                        f.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    true
                }
                None => i < cancel_at,
            }
        };
        let outcome = run_batch_with(items, &mut Placer::new(o, &to, &mut write, &|_| false, stop_on_error), &mut progress, lanes, flag);
        (outcome, written, seen)
    }

    /// The files of a batch without their byte counts: a GPU render (when another test turns the
    /// GPU off mid-run) may differ from a CPU one by an LSB, never in name, size or order.
    fn shape(files: &[serde_json::Value]) -> Vec<serde_json::Value> {
        files.iter().map(|f| json!({"path": f["path"], "width": f["width"], "height": f["height"], "error": f["error"]})).collect()
    }

    /// Issue #675: a batch reports a render that fell back from the GPU to the CPU on that file's
    /// entry (`gpuFallback`, the render's own reason) and says nothing on the others.
    #[test]
    fn a_batch_reports_a_gpu_fallback_on_the_file_it_hit() {
        if !lcc_gpu::available() {
            lcc_testkit::skip!(Gpu, "no GPU adapter ({})", lcc_gpu::unavailable_reason().unwrap_or_default());
            return;
        }
        let mut s = crate::Session::with_demo();
        let ids: Vec<_> = s.visible().iter().copied().take(2).collect();
        let o = ExportOptions::from_json(&json!({"format": "png", "width": 64}));
        // one lane: both photos render on this thread, and the fault hits the first render here
        lcc_gpu::inject_fault(lcc_gpu::Fault::Limit(1 << 10));
        let (files, _, _) = lanes_batch(&mut s, &ids, &o, 1, true, usize::MAX);
        let files = files.unwrap();
        assert_eq!(files.len(), 2, "{files:?}");
        let why: Vec<_> = files.iter().filter_map(|f| f.get("gpuFallback").and_then(serde_json::Value::as_str)).collect();
        assert_eq!(why.len(), 1, "exactly one file fell back: {files:?}");
        assert!(why[0].contains("limit"), "{files:?}");
        assert!(files[1].get("gpuFallback").is_none(), "the second render was fine: {files:?}");
        assert!(lcc_gpu::available(), "a limit is no device failure");
    }

    // Issue #496: photos rendered side by side give the same files, names, order and progress as
    // Render to DNG: the rendered photo as a linear float DNG that reads back as the same picture
    #[test]
    fn rendered_dng_matches_the_rendered_tiff() {
        let mut s = crate::Session::with_demo();
        let id = s.visible()[0];
        let dng = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "rendereddng", "width": 64})), 1).unwrap();
        assert!(dng.file_name.ends_with(".dng"), "{}", dng.file_name);
        let png = export_photo(&mut s, id, &ExportOptions::from_json(&json!({"format": "png", "width": 64})), 1).unwrap();
        let raw = lcc_raw::decode(&dng.contents().unwrap()).unwrap();
        assert_eq!((raw.width, raw.height, raw.cpp), (dng.width, dng.height, 3));
        assert!(raw.color.profile.tone_curve.is_some(), "identity tone curve keeps converters from adding one");
        let back = raw.develop(lcc_raw::Method::Bilinear).unwrap();
        let reference = lcc_codecs::decode_thumbnail(&png.contents().unwrap(), 4096).unwrap().image;
        assert_eq!((reference.width, reference.height), (back.width, back.height));
        // mean brightness: the PNG holds 8-bit sRGB, the DNG linear sRGB
        let mean_dng: f32 = back.data.iter().map(|p| lcc_color::transfer::linear_to_srgb(p[1].min(1.0))).sum::<f32>() / back.data.len() as f32;
        let mean_tif: f32 = reference.data.iter().map(|p| p[1] as f32 / 255.0).sum::<f32>() / reference.data.len() as f32;
        assert!((mean_dng - mean_tif).abs() < 0.02, "{mean_dng} vs {mean_tif}");
    }

    // one at a time, and a cancel stops at the same photo
    #[test]
    fn side_by_side_batches_match_one_at_a_time() {
        let mut s = crate::Session::with_demo();
        // the newest demo photos come in different shapes
        s.execute("library.sort", &json!({"ascending": false})).unwrap();
        let ids: Vec<_> = s.visible().iter().copied().take(5).collect();
        // one name for all: the Unique numbering follows the order the files are placed in
        let o = ExportOptions::from_json(&json!({"format": "png", "width": 40, "naming": "same"}));
        let (files, written, seen) = lanes_batch(&mut s, &ids, &o, 1, true, usize::MAX);
        let files = files.unwrap();
        let paths: Vec<_> = written.iter().map(|(p, _)| p.clone()).collect();
        assert_eq!(paths, ["out/same.png", "out/same-2.png", "out/same-3.png", "out/same-4.png", "out/same-5.png"]);
        let heights: std::collections::HashSet<_> = files.iter().map(|f| f["height"].as_u64()).collect();
        assert!(heights.len() > 1, "photos of different shapes show the order: {files:?}");
        for lanes in [2, 3, 8] {
            let (f, w, sn) = lanes_batch(&mut s, &ids, &o, lanes, true, usize::MAX);
            assert_eq!(shape(&f.unwrap()), shape(&files), "{lanes} lanes");
            assert_eq!(w.iter().map(|(p, _)| p.clone()).collect::<Vec<_>>(), paths, "{lanes} lanes");
            assert_eq!(sn, seen, "{lanes} lanes");
        }
        let (f, w, sn) = lanes_batch(&mut s, &ids, &o, 3, true, 2);
        assert_eq!(shape(&f.unwrap()), shape(&files[..2]));
        assert_eq!((w.len(), sn.len()), (2, 3), "photos past the cancel are never written");
    }

    // A panic in `progress` while lanes run must end the batch (the lanes stop waiting), not hang it
    #[test]
    fn a_panic_in_progress_does_not_hang_the_lanes() {
        let mut s = crate::Session::with_demo();
        let ids: Vec<_> = s.visible().iter().copied().take(5).collect();
        let o = ExportOptions::from_json(&json!({"format": "png", "width": 40}));
        let items = prepare_batch(&mut s, &ids, &o).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let to = Destination { dir: "out".into(), exact: None, ..Default::default() };
            let mut write = |_: &str, _: &[u8]| Ok(());
            let mut calls = 0;
            let mut progress = |_: usize, _: &str| {
                calls += 1;
                assert!(calls < 2, "progress panics on its second call");
                true
            };
            let r = crate::guard::catch("test batch", || {
                run_batch_with(items, &mut Placer::new(&o, &to, &mut write, &|_| false, true), &mut progress, 2, None).into_result()
            });
            tx.send(r.and_then(|r| r)).ok();
        });
        let r = rx.recv_timeout(std::time::Duration::from_secs(60));
        assert!(matches!(r, Ok(Err(_))), "the batch returns an error instead of hanging: {r:?}");
    }

    /// FX-220: a panic inside one photo's export (here its decoder) is that photo's error, in its place in the results,
    /// while the other photos are exported, whether the photos run one at a time or side by side. The panic guard of
    /// [`run_gated`] is what turns it into an error: without it the batch ends in the panic, or never ends.
    #[test]
    fn a_panic_inside_one_photos_export_is_that_photos_error() {
        for lanes in [1, 3] {
            let o = ExportOptions::from_json(&json!({"format": "jpeg", "longEdge": 32}));
            let (mut s, ids, _dir) = crate::tests_export::library_of_jpegs("export-panic", 3);
            crate::tests_export::decoder_panics_on(&mut s, "IMG_2.jpg", |_| {});
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let (files, written, _) = lanes_batch(&mut s, &ids, &o, lanes, false, usize::MAX);
                tx.send((files, written.len(), ids)).ok();
            });
            let r = rx.recv_timeout(std::time::Duration::from_secs(60));
            let Ok((files, written, ids)) = r else { panic!("{lanes} lanes: the batch neither ends nor fails: {r:?}") };
            let files = files.unwrap_or_else(|e| panic!("{lanes} lanes: the batch ended in {e}"));
            assert_eq!(files.len(), 3, "{lanes} lanes: {files:?}");
            assert_eq!((files[1]["photo"].as_u64(), files[1]["file"].as_str()), (Some(ids[1].0), Some("IMG_2.jpg")), "{files:?}");
            let why = files[1]["error"].as_str().unwrap_or_default();
            assert!(why.contains("failed unexpectedly") && why.contains("decoder bug"), "{lanes} lanes: {files:?}");
            assert!([0, 2].iter().all(|&i| files[i]["path"].is_string() && files[i].get("error").is_none()), "{lanes} lanes: {files:?}");
            assert_eq!(written, 2, "{lanes} lanes: the other photos are written");
        }
    }

    // A photo that fails is reported in its place while the others are exported; with
    // stop_on_error the batch ends there and nothing after it is written
    #[test]
    fn side_by_side_batches_report_failures_in_order() {
        use lcc_catalog::{Op, Photo, PhotoId, Source};
        let mut s = crate::Session::with_demo();
        let mut ids: Vec<_> = s.visible().iter().copied().take(3).collect();
        let gone =
            Photo::new(PhotoId(9_496), Source::File { path: "no/such/dir/gone.jpg".into() }, "gone.jpg", "JPEG", 600, 400, "2026-10-09T00:00:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(gone) }).unwrap();
        ids.insert(1, PhotoId(9_496));
        let o = ExportOptions::from_json(&json!({"format": "jpeg", "width": 40}));
        let (files, written, _) = lanes_batch(&mut s, &ids, &o, 3, false, usize::MAX);
        let files = files.unwrap();
        assert_eq!(files.len(), 4);
        assert_eq!((files[1]["photo"].as_u64(), files[1]["file"].as_str()), (Some(9_496), Some("gone.jpg")), "{files:?}");
        assert!(files[1]["error"].is_string());
        assert!([0, 2, 3].iter().all(|&i| files[i]["path"].is_string()), "{files:?}");
        assert_eq!(written.len(), 3);
        let one = lanes_batch(&mut s, &ids, &o, 1, false, usize::MAX).0.unwrap();
        assert_eq!(shape(&files), shape(&one));

        let (r, written, _) = lanes_batch(&mut s, &ids, &o, 3, true, usize::MAX);
        assert!(r.is_err());
        assert_eq!(written.len(), 1, "only the photo before the failure");
    }

    /// FX-187: a batch that ends early still tells what it wrote, however it ends. Stopped at a failed photo
    /// (`stop_on_error`): the photo written before it and the failed photo's entry, `Failed` with its error.
    /// Cancelled (by `progress` or the cancel flag): the photos placed until then, `Cancelled`; a cancel asked
    /// before the last photo stops it, one asked after the last photo leaves the batch complete. One lane and several.
    #[test]
    fn a_batch_cut_short_still_reports_what_it_wrote() {
        use lcc_catalog::{Op, Photo, PhotoId, Source};
        let mut s = crate::Session::with_demo();
        let mut ids: Vec<_> = s.visible().iter().copied().take(3).collect();
        let gone =
            Photo::new(PhotoId(9_187), Source::File { path: "no/such/dir/gone.jpg".into() }, "gone.jpg", "JPEG", 600, 400, "2026-12-01T00:00:00");
        s.catalog.apply(Op::AddPhoto { photo: Box::new(gone) }).unwrap();
        ids.insert(1, PhotoId(9_187));
        let n = ids.len();
        let o = ExportOptions::from_json(&json!({"format": "jpeg", "width": 40}));
        for lanes in [1, 3] {
            // stopped at the failed photo: what was written before it is still there, and the failure is typed
            let (out, written, _) = lanes_outcome(&mut s, &ids, &o, lanes, true, usize::MAX, None);
            assert_eq!(out.files.len(), 2, "{lanes} lanes: {out:?}");
            assert_eq!(out.files[0]["path"].as_str(), written.first().map(|(p, _)| p.as_str()), "{lanes} lanes: {out:?}");
            assert_eq!(out.files[1]["photo"].as_u64(), Some(9_187), "{lanes} lanes: {out:?}");
            let error = out.files[1]["error"].as_str().unwrap().to_string();
            assert_eq!(out.stopped, Some(BatchStop::Failed(error.clone())), "{lanes} lanes");
            assert!(out.wrote_any());
            assert_eq!(written.len(), 1, "{lanes} lanes: nothing after the failure is written");
            assert_eq!(out.into_result(), Err(error), "the older shape is unchanged");
            for flag in [false, true] {
                let watch = || flag.then(|| std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)));
                // cancelled before the last photo: the photos placed until then (the failed one is an entry)
                let (out, written, _) = lanes_outcome(&mut s, &ids, &o, lanes, false, n - 1, watch());
                assert_eq!(out.stopped, Some(BatchStop::Cancelled), "{lanes} lanes, flag {flag}: {out:?}");
                assert_eq!(out.files.len(), n - 1, "{lanes} lanes, flag {flag}: {out:?}");
                assert_eq!(written.len(), n - 2, "{lanes} lanes, flag {flag}");
                // a cancel at the first photo: nothing placed, still `Cancelled`
                let (out, written, _) = lanes_outcome(&mut s, &ids, &o, lanes, false, 0, watch());
                assert_eq!((out.files.len(), written.len(), out.stopped.clone()), (0, 0, Some(BatchStop::Cancelled)), "{lanes} lanes, flag {flag}");
                assert!(!out.wrote_any());
                // asked only once every photo is placed: complete
                let (out, written, _) = lanes_outcome(&mut s, &ids, &o, lanes, false, n, watch());
                assert_eq!((out.files.len(), written.len(), out.stopped), (n, n - 1, None), "{lanes} lanes, flag {flag}");
            }
        }
        assert_eq!((BatchStop::Cancelled.name(), BatchStop::Failed(String::new()).name()), ("cancelled", "failed"));
    }

    #[test]
    fn export_weights_follow_the_source_and_output_sizes() {
        use crate::media::SourceLevel;
        let mb = |b: usize| b >> 20;
        // a full-size 24 MP export (measured peak ~1.2 GB)
        assert_eq!(mb(render_weight(6000 * 4000, 6000, SourceLevel::Full, 6000 * 4000)), 1098);
        // 2048 px from the 2560 px preview (measured ~150 MB)
        assert_eq!(mb(render_weight(6000 * 4000, 6000, SourceLevel::Preview, 2048 * 1365)), 145);
        // a photo smaller than the preview level is its own source
        assert_eq!(render_weight(1000 * 500, 1000, SourceLevel::Preview, 0), 1000 * 500 * 12);
        assert_eq!(render_weight(0, 0, SourceLevel::Full, 0), 0);
        assert!(render_weight(usize::MAX, 1, SourceLevel::Full, usize::MAX) > 0, "no overflow");
    }
}

#[cfg(test)]
mod graphic_limit_tests {
    use super::*;

    /// A graphic's decode has its own byte limit: a file needing more is refused (reads at the limit, not one byte
    /// under), and the production limit keeps every graphic within the pixel limit readable.
    #[test]
    fn a_graphic_is_held_to_its_own_decode_byte_limit() {
        // an EXR counts 16 bytes a pixel in the decode, whatever the file holds
        let (w, h) = (20u32, 10u32);
        let data = vec![0.5f32; (w * h * 4) as usize];
        let exr = lcc_codecs::encode_exr(w, h, 4, &data, &lcc_codecs::ExrOptions { half: false, primaries: lcc_codecs::ACESCG })
            .unwrap_or_else(|e| panic!("{e}"));
        let dir = lcc_testkit::TempDir::new("graphic-byte-limit");
        let path = dir.path().join("g.exr");
        std::fs::write(&path, exr).unwrap_or_else(|e| panic!("{e}"));
        let path = path.to_string_lossy().to_string();
        let need = u64::from(w * h) * 16;
        let at = read_graphic_within(&path, 1 << 26, need);
        assert!(at.is_ok(), "{at:?}");
        let under = read_graphic_within(&path, 1 << 26, need - 1);
        assert!(under.is_err(), "one byte under the need is refused");
        // production limit vs pixel limit at the widest PNG layout (16-bit RGBA, 8 bytes/pixel): a real PNG of that
        // layout reads at exactly its share and is refused one byte under it
        let per_pixel = GRAPHIC_MAX_BYTES / GRAPHIC_MAX_PIXELS;
        let (pw, ph) = (64usize, 32usize);
        let samples = vec![0x1234u16; pw * ph * 4];
        let png = lcc_codecs::encode_png(
            &lcc_codecs::EncodeImage::new(pw as u32, ph as u32, 4, lcc_codecs::Samples::U16(&samples)),
            &lcc_codecs::EncodeMeta::default(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let png_path = dir.path().join("g16.png");
        std::fs::write(&png_path, png).unwrap_or_else(|e| panic!("{e}"));
        let png_path = png_path.to_string_lossy().to_string();
        let share = (pw * ph) as u64 * per_pixel;
        assert!(read_graphic_within(&png_path, 1 << 26, share).is_ok(), "a 16-bit RGBA PNG fits its share of the limit");
        assert!(read_graphic_within(&png_path, 1 << 26, share - 1).is_err(), "one byte under its share is refused");
        // and the production limit is well under the general default it replaced
        const { assert!(GRAPHIC_MAX_BYTES < lcc_codecs::DEFAULT_MAX_BYTES) };
        assert!(read_graphic(&path).is_ok(), "a small graphic reads");
    }

    /// A panicking decoder on a hostile file is the error the caller shows, path named; a decode that answers (either
    /// way) passes through untouched.
    #[test]
    fn a_decoder_that_panics_is_an_error_naming_the_file() {
        let why = guarded_decode::<()>("/x/hostile.png", || panic!("the decoder broke")).err().unwrap_or_default();
        assert!(why.contains("/x/hostile.png") && why.contains("decoder failed"), "{why}");
        assert!(why.contains("the decoder broke"), "the panic's own message is kept: {why}");
        assert_eq!(guarded_decode("p", || Ok(7)), Ok(7));
        assert_eq!(guarded_decode::<u8>("p", || Err("no".into())), Err("no".into()));
    }

    /// A graphic file over the file limit is refused with the limit named (a sparse file stands in for a huge one: size
    /// is checked before reading); at the limit size is no longer the reason.
    #[test]
    fn a_graphic_file_over_the_size_limit_names_the_limit() {
        let dir = lcc_testkit::TempDir::new("graphic-file-limit");
        let path = dir.path().join("big.png");
        let f = std::fs::File::create(&path).unwrap_or_else(|e| panic!("{e}"));
        f.set_len(GRAPHIC_MAX_FILE_BYTES + 1).unwrap_or_else(|e| panic!("{e}"));
        let why = read_graphic(&path.to_string_lossy()).err().unwrap_or_default();
        assert!(why.contains("can't read") && why.contains("256 MB limit"), "{why}");
        // at the limit the file is read (and is then not a picture, which is a decode error, not a size one)
        f.set_len(GRAPHIC_MAX_FILE_BYTES).unwrap_or_else(|e| panic!("{e}"));
        let why = read_graphic(&path.to_string_lossy()).err().unwrap_or_default();
        assert!(!why.contains("MB limit for a graphic"), "{why}");
    }
}

#[cfg(test)]
mod source_key_tests {
    use super::*;
    use crate::tests_source_key::{assert_decodes_for_the_photos_content, probe_session};

    /// An export decodes for the photo's file content (review 6439, F05): the decode a render of the same content
    /// holds is the one it takes, and after a Reload it is never a still-held decode of the file as it was.
    #[test]
    fn an_export_decodes_a_photo_for_its_file_content() {
        let (mut s, probe) = probe_session();
        let id = probe.id;
        let o = ExportOptions::default();
        assert_decodes_for_the_photos_content(
            "export",
            &mut s,
            &probe,
            |s| match prepare_batch(s, &[id], &o).unwrap().remove(0).work {
                Work::Render(w) => w.job.source.clone(),
                _ => panic!("a still photo exports through a render"),
            },
            |s| {
                prepare_batch(s, &[id], &o).unwrap().remove(0).run_until(&|| false).unwrap();
            },
        );
    }
}
